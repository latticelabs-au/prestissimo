//! Apple Music over HTTP: tokens, catalogue lookups, the web player's stream source
//! (`webPlayback`) and its license endpoint. Tokens are never printed or logged.

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

pub const ORIGIN: &str = "https://music.apple.com";
const API: &str = "https://amp-api.music.apple.com";
const WEB_PLAYBACK: &str = "https://play.itunes.apple.com/WebObjects/MZPlay.woa/wa/webPlayback";
const LICENSE: &str =
    "https://play.itunes.apple.com/WebObjects/MZPlay.woa/wa/acquireWebPlaybackLicense";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
                  (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";

/// One stream flavor of a track from `webPlayback` (e.g. `28:ctrp256`) and its playlist URL.
#[derive(Clone, Debug)]
pub struct Asset {
    pub flavor: String,
    pub url: String,
}

#[derive(Clone)]
pub struct Client {
    http: ureq::Agent,
    /// The web player's developer token, one for every clone of this client: a fresh one loaded
    /// into any of them ([`Client::refresh_dev_token`]) serves them all.
    dev: Arc<DevToken>,
    user: String,
    pub storefront: String,
    /// State every clone of this client shares (clones fetch pages on worker threads).
    pub(crate) shared: Arc<Shared>,
    /// Tests only: answers every API request in place of Apple (see [`Client::faked`]), so the
    /// network glue is tested on synthetic answers and nothing is ever sent.
    #[cfg(test)]
    pub(crate) fake: Option<Arc<FakeApi>>,
}

/// A made-up Apple Music for tests: `(method, path, query, body)` to `(status, body)`.
#[cfg(test)]
pub(crate) type FakeApi = dyn Fn(&str, &str, &[(&str, &str)], Option<&Value>) -> Result<(u16, String)> + Send + Sync;

/// Longest `Retry-After` honoured on HTTP 429, in seconds.
const MAX_RETRY_AFTER_SECS: u64 = 10;

/// A developer token loaded afresh this recently is taken as the fresh one by another request Apple
/// refused with it meanwhile ([`Client::refresh_dev_token`]): requests refused side by side load
/// one token, not one each.
const DEV_TOKEN_SHARED_FOR: Duration = Duration::from_secs(60);

/// The web player's developer token as the clones of one [`Client`] share it. Nothing prints it:
/// it has no Debug form.
pub(crate) struct DevToken {
    token: RwLock<String>,
    /// When a fresh one was last loaded ([`Client::refresh_dev_token`]); also what several
    /// refreshes at once take turns on.
    loaded: Mutex<Option<Instant>>,
}

impl DevToken {
    pub(crate) fn new(token: String) -> Arc<DevToken> {
        Arc::new(DevToken { token: RwLock::new(token), loaded: Mutex::new(None) })
    }

    fn get(&self) -> String {
        self.token.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// What the clones of one [`Client`] learn about the API together.
#[derive(Debug)]
pub(crate) struct Shared {
    epoch: Instant,
    /// Milliseconds after `epoch` before which no request starts: set by a throttled (429)
    /// request so the other page workers back off with it instead of hammering the API.
    pause_until_ms: AtomicU64,
    /// Set once `syncedLyrics` answered 400: this storefront does not serve it.
    pub(crate) no_synced_lyrics: AtomicBool,
}

impl Shared {
    pub(crate) fn new() -> Shared {
        Shared { epoch: Instant::now(), pause_until_ms: AtomicU64::new(0), no_synced_lyrics: AtomicBool::new(false) }
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    /// Holds every request back for `wait` from now (a longer pause already set is kept).
    pub(crate) fn pause_for(&self, wait: Duration) {
        self.pause_until_ms.fetch_max(self.now_ms() + wait.as_millis() as u64, Ordering::Relaxed);
    }

    /// Sleeps until no pause is in force (returns at once when none is).
    pub(crate) fn wait_out_pause(&self) {
        loop {
            let (until, now) = (self.pause_until_ms.load(Ordering::Relaxed), self.now_ms());
            if until <= now {
                return;
            }
            std::thread::sleep(Duration::from_millis(until - now));
        }
    }
}

/// How long to wait before retry number `attempt` (1-based) of a request that answered
/// `status` (None: a transport error), or None to give up. 429 waits for `Retry-After`
/// (1 to 10 s) or backs off 1, 2, 4 s; 5xx and transport errors retry after 0.5 s and 1 s.
pub(crate) fn retry_wait(status: Option<u16>, attempt: u32, retry_after: Option<u64>) -> Option<Duration> {
    match status {
        Some(429) if attempt <= 3 => Some(match retry_after {
            Some(secs) => Duration::from_secs(secs.clamp(1, MAX_RETRY_AFTER_SECS)),
            None => Duration::from_secs(1 << (attempt - 1)),
        }),
        Some(s) if s < 500 => None,
        _ if attempt <= 2 => Some(Duration::from_millis(250 << attempt)),
        _ => None,
    }
}

/// A `Retry-After` header in seconds; the HTTP-date form is not used by Apple and is ignored.
pub(crate) fn parse_retry_after(v: &str) -> Option<u64> {
    v.trim().parse().ok()
}

/// `%APPDATA%\prestissimo` (settings, the user token) and `%LOCALAPPDATA%\prestissimo` (caches).
pub fn config_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("prestissimo")
}
pub fn cache_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("prestissimo")
}

impl Client {
    /// Loads the user token, the developer token (cached until it expires) and the storefront.
    pub fn new() -> Result<Client> {
        let user = load_user_token()?.ok_or_else(|| {
            anyhow!(
                "no Apple Music user token: set PRESTISSIMO_USER_TOKEN or sign in with `prestissimo setup`, which saves it in {}",
                user_token_path().display()
            )
        })?;
        let http: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .user_agent(UA)
            .build()
            .into();
        let dev = DevToken::new(dev_token(&http)?);
        let mut c = Client {
            http,
            dev,
            user,
            storefront: String::new(),
            shared: Arc::new(Shared::new()),
            #[cfg(test)]
            fake: None,
        };
        c.storefront = c.api_get("/v1/me/storefront", &[])?["data"][0]["id"]
            .as_str()
            .ok_or_else(|| anyhow!("no storefront"))?
            .to_string();
        Ok(c)
    }

    /// The `Authorization` header's value: the developer token as it is now.
    fn bearer(&self) -> String {
        format!("Bearer {}", self.dev.get())
    }

    /// Loads a fresh developer token into this client and every clone of it, after Apple answered a
    /// request that carries it with HTTP 401, which is how it refuses one that expired (a refused
    /// user token is 403). A long-lived process needs it: the token is taken once, as the client is
    /// made. The cached one is dropped and the web player's current one fetched and cached, unless
    /// the cache holds another one still good for a day (another program fetched it): that one is
    /// loaded then. A token loaded within the last minute is taken as the fresh one, so requests
    /// refused side by side load one. Ok(false) when there is nothing to load:
    /// `PRESTISSIMO_DEV_TOKEN` names the token. Nothing here prints or logs the token.
    pub fn refresh_dev_token(&self) -> Result<bool> {
        if std::env::var("PRESTISSIMO_DEV_TOKEN").is_ok_and(|t| !t.trim().is_empty()) {
            return Ok(false);
        }
        self.refresh_dev_token_from(&cache_dir().join("dev-token.txt"), || scrape_dev_token(&self.http))
    }

    /// [`Client::refresh_dev_token`] with the cache file `cache`, and `fetch` for the web player's
    /// current token.
    pub(crate) fn refresh_dev_token_from(&self, cache: &Path, fetch: impl FnOnce() -> Result<String>) -> Result<bool> {
        let mut loaded = self.dev.loaded.lock().unwrap_or_else(|e| e.into_inner());
        if loaded.is_some_and(|at| at.elapsed() < DEV_TOKEN_SHARED_FOR) {
            return Ok(true);
        }
        let now_held = self.dev.get();
        let fresh = match cached_dev_token(cache).filter(|t| *t != now_held) {
            Some(t) => t,
            None => {
                let _ = std::fs::remove_file(cache);
                let t = fetch()?;
                if let Some(dir) = cache.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(cache, &t);
                t
            }
        };
        *self.dev.token.write().unwrap_or_else(|e| e.into_inner()) = fresh;
        *loaded = Some(Instant::now());
        Ok(true)
    }

    fn authed(&self, req: ureq::RequestBuilder<ureq::typestate::WithoutBody>) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
        req.header("Authorization", &self.bearer())
            .header("Media-User-Token", &self.user)
            .header("Origin", ORIGIN)
            .header("Referer", &format!("{ORIGIN}/"))
    }

    fn authed_post(&self, url: &str) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
        self.http
            .post(url)
            .header("Authorization", &self.bearer())
            .header("Media-User-Token", &self.user)
            .header("X-Apple-Music-User-Token", &self.user)
            .header("Origin", ORIGIN)
            .header("Referer", &format!("{ORIGIN}/"))
    }

    /// One authenticated API request of any method (`GET`, `POST`, `PUT`, `DELETE`), with an
    /// optional JSON body: the status, the body and the `Retry-After` seconds, if any. Query
    /// parameters made only of URL-safe characters (ids, `filter[featured]`, comma lists) are
    /// sent as they are, the way the web player sends them; anything else is percent-encoded.
    /// No retries here (see `Client::request` in browse).
    pub(crate) fn api_call(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<(u16, String, Option<u64>)> {
        fn add_query<B>(mut req: ureq::RequestBuilder<B>, query: &[(&str, &str)]) -> ureq::RequestBuilder<B> {
            for (k, v) in query {
                req = if url_safe(k) && url_safe(v) { req.query_raw(*k, *v) } else { req.query(*k, *v) };
            }
            req
        }
        #[cfg(test)]
        if let Some(api) = &self.fake {
            return api(method, path, query, body).map(|(status, body)| (status, body, None));
        }
        let url = format!("{API}{path}");
        let sent = match method {
            "GET" => add_query(self.authed(self.http.get(&url)), query).call(),
            "DELETE" => add_query(self.authed(self.http.delete(&url)), query).call(),
            "POST" | "PUT" => {
                let req = if method == "POST" { self.http.post(&url) } else { self.http.put(&url) };
                let req = add_query(
                    req.header("Authorization", &self.bearer())
                        .header("Media-User-Token", &self.user)
                        .header("Origin", ORIGIN)
                        .header("Referer", &format!("{ORIGIN}/")),
                    query,
                );
                match body {
                    Some(b) => req.send_json(b),
                    None => req.send_empty(),
                }
            }
            _ => bail!("unsupported HTTP method {method}"),
        };
        let mut resp = sent.with_context(|| format!("{method} {path}"))?;
        let status = resp.status().as_u16();
        let retry_after = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(parse_retry_after);
        let body = resp.body_mut().with_config().limit(64 << 20).read_to_string()?;
        Ok((status, body, retry_after))
    }

    pub fn api_get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let (status, body) = self.api_body(path, query)?;
        if status != 200 {
            bail!("GET {path}: HTTP {status}: {}", clip(&body, 200));
        }
        Ok(serde_json::from_str(&body)?)
    }

    /// One authenticated GET of an API path: the status and the body, whatever the status.
    pub(crate) fn api_body(&self, path: &str, query: &[(&str, &str)]) -> Result<(u16, String)> {
        self.api_reply(path, query).map(|(status, body, _)| (status, body))
    }

    /// One authenticated GET: the status, the body and the `Retry-After` seconds, if any.
    fn api_reply(&self, path: &str, query: &[(&str, &str)]) -> Result<(u16, String, Option<u64>)> {
        #[cfg(test)]
        if let Some(api) = &self.fake {
            return api("GET", path, query, None).map(|(status, body)| (status, body, None));
        }
        let mut req = self.authed(self.http.get(&format!("{API}{path}")));
        for (k, v) in query {
            req = req.query(*k, *v);
        }
        let mut resp = req.call().with_context(|| format!("GET {path}"))?;
        let status = resp.status().as_u16();
        let retry_after = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(parse_retry_after);
        let body = resp.body_mut().with_config().limit(64 << 20).read_to_string()?;
        Ok((status, body, retry_after))
    }

    /// GET with retries (see [`retry_wait`]) on transport errors, 429 and 5xx. A 429 pauses
    /// every clone of this client, so concurrent page workers back off together.
    /// `Ok(None)` for 404 and 204 (nothing there); an error for any other non-200 status.
    pub(crate) fn api_text(&self, path: &str, query: &[(&str, &str)]) -> Result<Option<String>> {
        let mut attempt = 0u32;
        loop {
            self.shared.wait_out_pause();
            let r = self.api_reply(path, query);
            attempt += 1;
            let (status, retry_after) = match &r {
                Ok((s, _, ra)) => (Some(*s), *ra),
                Err(_) => (None, None),
            };
            let Some(wait) = retry_wait(status, attempt, retry_after) else {
                let (status, body, _) = r?;
                return match status {
                    200 => Ok(Some(body)),
                    204 | 404 => Ok(None),
                    _ => bail!("GET {path}: HTTP {status}: {}", clip(&body, 200)),
                };
            };
            if status == Some(429) {
                self.shared.pause_for(wait);
            } else {
                std::thread::sleep(wait);
            }
        }
    }

    /// The first catalogue song for a search term: (id, "Artist - Title").
    pub fn search_song(&self, term: &str) -> Result<(String, String)> {
        let v = self.api_get(
            &format!("/v1/catalog/{}/search", self.storefront),
            &[("term", term), ("types", "songs"), ("limit", "1")],
        )?;
        let s = &v["results"]["songs"]["data"][0];
        let id = s["id"].as_str().ok_or_else(|| anyhow!("no song found for {term:?}"))?;
        Ok((id.to_string(), label(&s["attributes"])))
    }

    pub fn song_label(&self, id: &str) -> Result<String> {
        let v = self.api_get(&format!("/v1/catalog/{}/songs/{id}", self.storefront), &[])?;
        Ok(label(&v["data"][0]["attributes"]))
    }

    /// The web player's stream source for a catalogue song.
    pub fn web_playback(&self, adam_id: &str) -> Result<Vec<Asset>> {
        let mut resp = self
            .authed_post(WEB_PLAYBACK)
            .send_json(&json!({ "salableAdamId": adam_id }))
            .context("webPlayback")?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string()?;
        let v: Value = serde_json::from_str(&text)
            .with_context(|| format!("webPlayback HTTP {status}: {}", clip(&text, 200)))?;
        let assets = v["songList"][0]["assets"].as_array().ok_or_else(|| {
            anyhow!("webPlayback HTTP {status}: no assets (failureType {}, {})", v["failureType"], v["customerMessage"])
        })?;
        Ok(assets
            .iter()
            .filter_map(|a| Some(Asset { flavor: a["flavor"].as_str()?.into(), url: a["URL"].as_str()?.into() }))
            .collect())
    }

    /// An authenticated JSON POST to one of Apple's playback URLs outside the API (the radio key
    /// server): the status and the body, whatever the status. The caller checks the URL is
    /// Apple's (the user's token goes with it). No retries: a license request is not repeated.
    pub(crate) fn post_json(&self, url: &str, body: &Value) -> Result<(u16, String)> {
        #[cfg(test)]
        if let Some(api) = &self.fake {
            return api("POST", url, &[], Some(body));
        }
        let mut resp = self.authed_post(url).send_json(body).with_context(|| format!("POST {}", short(url)))?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string()?;
        Ok((status, text))
    }

    /// Posts a PlayReady SOAP challenge (base64) for one key; returns the license bytes.
    pub fn license(&self, adam_id: &str, key_uri: &str, challenge_b64: &str) -> Result<Vec<u8>> {
        let mut resp = self
            .authed_post(LICENSE)
            .send_json(&json!({
                "challenge": challenge_b64,
                "key-system": "com.microsoft.playready",
                "uri": key_uri,
                "adamId": adam_id,
                "isLibrary": false,
                "user-initiated": true,
            }))
            .context("license request")?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string()?;
        let v: Value = serde_json::from_str(&text)
            .with_context(|| format!("license HTTP {status}: {}", clip(&text, 200)))?;
        let lic = v["license"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| {
            anyhow!("license HTTP {status}: no license (status {}, errorCode {})", v["status"], v["errorCode"])
        })?;
        Ok(base64::engine::general_purpose::STANDARD.decode(lic)?)
    }

    pub fn get_text(&self, url: &str) -> Result<String> {
        let mut resp = self.http.get(url).call().with_context(|| format!("GET {}", short(url)))?;
        let status = resp.status().as_u16();
        let body = resp.body_mut().with_config().limit(16 << 20).read_to_string()?;
        if status != 200 {
            bail!("GET {}: HTTP {status}", short(url));
        }
        Ok(body)
    }

    /// The whole body of a URL (a radio stream's init segment, or one of its segments).
    pub fn get_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let mut resp = self.http.get(url).call().with_context(|| format!("GET {}", short(url)))?;
        let status = resp.status().as_u16();
        if status != 200 {
            bail!("GET {}: HTTP {status}", short(url));
        }
        Ok(resp.body_mut().with_config().limit(64 << 20).read_to_vec()?)
    }

    /// Bytes `start..=end` of a URL.
    pub fn get_range(&self, url: &str, start: u64, end: u64) -> Result<Vec<u8>> {
        let mut resp = self
            .http
            .get(url)
            .header("Range", &format!("bytes={start}-{end}"))
            .call()
            .with_context(|| format!("GET {} [{start}-{end}]", short(url)))?;
        let status = resp.status().as_u16();
        if status != 206 && status != 200 {
            bail!("GET {} [{start}-{end}]: HTTP {status}", short(url));
        }
        let body = resp.body_mut().with_config().limit(64 << 20).read_to_vec()?;
        // A server that ignored the range sent the whole file: cut the slice out ourselves.
        if status == 200 {
            let (s, e) = (start as usize, (end as usize + 1).min(body.len()));
            return Ok(body.get(s..e).unwrap_or_default().to_vec());
        }
        Ok(body)
    }
}

fn label(a: &Value) -> String {
    format!("{} - {}", a["artistName"].as_str().unwrap_or("?"), a["name"].as_str().unwrap_or("?"))
}

pub fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect::<String>().replace('\n', " ")
}

/// Whether a query key or value can go into a URL as it is: letters, digits and `-._~,[]:`
/// (no `+`, which a server reads as a space, no `&`, `=`, `#`, `%` or spaces).
pub(crate) fn url_safe(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~,[]:".contains(&b))
}

fn short(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

/// Whether a user token is set up (`PRESTISSIMO_USER_TOKEN`, or one saved for this Windows
/// account: see [`has_saved_user_token`]); says nothing about whether Apple still accepts it.
pub fn has_user_token() -> bool {
    std::env::var("PRESTISSIMO_USER_TOKEN").is_ok_and(|t| !t.trim().is_empty()) || has_saved_user_token(&user_token_path())
}

/// Whether a user token is saved in `file` for this Windows account: one it reads, or one it
/// cannot read just now (another program holding the file, Windows' data protection failing for a
/// moment), which is still there and needs no new sign-in. None, a blank one, one another account
/// or PC encrypted, and one this account may not open (a profile moved with another account's
/// access lists, say) are no token: the sign-in replaces them.
pub fn has_saved_user_token(file: &Path) -> bool {
    match saved_user_token(file) {
        Ok(token) => token.is_some(),
        Err(e) => e.downcast_ref::<prestissimo_secrets::Error>().is_some_and(prestissimo_secrets::Error::may_pass),
    }
}

/// `%APPDATA%\prestissimo\user-token.txt`, where `prestissimo setup` saves the user token, encrypted
/// to the Windows account (see prestissimo-secrets).
pub fn user_token_path() -> PathBuf {
    config_dir().join("user-token.txt")
}

/// `PRESTISSIMO_USER_TOKEN` when it is set (it wins), else the saved token.
fn load_user_token() -> Result<Option<String>> {
    user_token_from(std::env::var("PRESTISSIMO_USER_TOKEN").ok(), &user_token_path())
}

/// `env` (`PRESTISSIMO_USER_TOKEN`) trimmed when it is not blank, without looking at `file`;
/// else the token saved in `file`.
fn user_token_from(env: Option<String>, file: &Path) -> Result<Option<String>> {
    if let Some(t) = env.filter(|t| !t.trim().is_empty()) {
        return Ok(Some(t.trim().to_string()));
    }
    saved_user_token(file)
}

/// The user token saved in `file`, decrypted and trimmed; None when there is none. A plain file
/// from an earlier release is read too, and encrypted as it is read, whoever could open it
/// (prestissimo-secrets). The error for a token this Windows account cannot decrypt, or whose file
/// it may not open, says to sign in again; one that cannot be read just now holds its
/// [`prestissimo_secrets::Error`], whose [`may_pass`](prestissimo_secrets::Error::may_pass) is
/// true. No error holds the token.
pub fn saved_user_token(file: &Path) -> Result<Option<String>> {
    let secret = match prestissimo_secrets::read(file) {
        Ok(Some(secret)) => secret,
        Ok(None) => return Ok(None),
        Err(e) if !e.may_pass() => {
            bail!("the saved Apple Music user token cannot be used: {e}. Sign in again with `prestissimo setup`")
        }
        Err(e) => return Err(anyhow::Error::new(e).context("the saved Apple Music user token cannot be used")),
    };
    let text = secret.into_string().ok_or_else(|| anyhow!("{} does not hold an Apple Music user token. Sign in again with `prestissimo setup`", file.display()))?;
    Ok(Some(text.trim().to_string()).filter(|t| !t.is_empty()))
}

/// The web player's public developer token, cached in `%LOCALAPPDATA%\prestissimo` until a day
/// before it expires. `PRESTISSIMO_DEV_TOKEN` overrides it.
fn dev_token(http: &ureq::Agent) -> Result<String> {
    if let Some(t) = std::env::var("PRESTISSIMO_DEV_TOKEN").ok().filter(|t| !t.trim().is_empty()) {
        return Ok(t.trim().to_string());
    }
    let cache = cache_dir().join("dev-token.txt");
    if let Some(t) = cached_dev_token(&cache) {
        return Ok(t);
    }
    let t = scrape_dev_token(http)?;
    let _ = std::fs::create_dir_all(cache_dir());
    let _ = std::fs::write(&cache, &t);
    Ok(t)
}

/// The developer token cached in `cache`, when it is still good for more than a day.
fn cached_dev_token(cache: &Path) -> Option<String> {
    let t = std::fs::read_to_string(cache).ok()?.trim().to_string();
    expires_at(&t).is_some_and(|exp| exp > now_secs() + 86_400).then_some(t)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn claims(jwt: &str) -> Option<Value> {
    let payload = jwt.split('.').nth(1)?;
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?).ok()
}

fn expires_at(jwt: &str) -> Option<u64> {
    claims(jwt)?["exp"].as_u64()
}

/// music.apple.com ships its developer token (issuer `AMPWebPlay`) in the main JS bundle.
fn scrape_dev_token(http: &ureq::Agent) -> Result<String> {
    let get = |url: &str| -> Result<String> {
        let mut r = http.get(url).call().with_context(|| format!("GET {url}"))?;
        Ok(r.body_mut().with_config().limit(32 << 20).read_to_string()?)
    };
    let html = get(&format!("{ORIGIN}/us/browse"))?;
    for (i, _) in html.match_indices("/assets/index") {
        let rest = &html[i..];
        let Some(end) = rest.find(".js") else { continue };
        let js = get(&format!("{ORIGIN}{}", &rest[..end + 3]))?;
        let mut from = 0;
        while let Some(p) = js[from..].find("eyJ") {
            let start = from + p;
            let tok: String = js[start..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                .collect();
            from = start + tok.len().max(3);
            if tok.matches('.').count() == 2 && claims(&tok).is_some_and(|c| c["iss"] == "AMPWebPlay") {
                return Ok(tok);
            }
        }
    }
    bail!("no developer token found in the web player bundle; set PRESTISSIMO_DEV_TOKEN")
}

/// What Apple Music said about a user token (see [`Client::check_user_token`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenStatus {
    /// Apple accepted it. `storefront` is the account's storefront, for example `us`.
    Valid { storefront: String },
    /// Apple refused it (HTTP 401 or 403): the token is wrong or has expired.
    Refused { status: u16 },
}

impl Client {
    /// A client for an explicit user token, so `prestissimo setup` can check a token before saving it.
    /// The developer token comes from the same cache (or the web player) as in [`Client::new`];
    /// nothing is sent with the user token until [`Client::check_user_token`].
    pub fn with_user_token(user_token: &str) -> Result<Client> {
        let user = user_token.trim();
        if user.is_empty() {
            bail!("the Apple Music user token is empty");
        }
        let http: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .user_agent(UA)
            .build()
            .into();
        let dev = DevToken::new(dev_token(&http)?);
        Ok(Client {
            http,
            dev,
            user: user.to_string(),
            storefront: String::new(),
            shared: Arc::new(Shared::new()),
            #[cfg(test)]
            fake: None,
        })
    }

    /// Tests only: a client for `storefront` whose every API request `api` answers (no token,
    /// no network).
    #[cfg(test)]
    pub(crate) fn faked(
        storefront: &str,
        api: impl Fn(&str, &str, &[(&str, &str)], Option<&Value>) -> Result<(u16, String)> + Send + Sync + 'static,
    ) -> Client {
        Client {
            http: ureq::Agent::config_builder().build().into(),
            dev: DevToken::new(String::new()),
            user: String::new(),
            storefront: storefront.to_string(),
            shared: Arc::new(Shared::new()),
            fake: Some(Arc::new(api)),
        }
    }

    /// One cheap request (GET /v1/me/storefront, a few hundred bytes) that tells whether Apple
    /// accepts the user token. Network failures and unexpected answers are errors.
    pub fn check_user_token(&self) -> Result<TokenStatus> {
        let (status, body) = self.api_body("/v1/me/storefront", &[])?;
        token_status(status, &body)
    }
}

/// Reads the answer to GET /v1/me/storefront as a verdict on the user token.
pub(crate) fn token_status(status: u16, body: &str) -> Result<TokenStatus> {
    match status {
        200 => {
            let v: Value = serde_json::from_str(body).context("reading the storefront answer")?;
            let id = v["data"][0]["id"].as_str().filter(|s| !s.is_empty());
            let id = id.ok_or_else(|| anyhow!("Apple Music accepted the token but named no storefront"))?;
            Ok(TokenStatus::Valid { storefront: id.to_string() })
        }
        401 | 403 => Ok(TokenStatus::Refused { status }),
        _ => bail!("GET /v1/me/storefront: HTTP {status}: {}", clip(body, 200)),
    }
}

#[cfg(test)]
mod saved_token_tests {
    use super::{has_saved_user_token, saved_user_token, user_token_from};
    use std::path::{Path, PathBuf};

    const TOKEN: &str = "made-up-user-token-0123456789";

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("prestissimo-apple-token-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A token encrypted, but not for this account: on Windows a real blob that names a master key
    /// this account does not have, as another account's or another PC's does (16 bytes from byte
    /// 24); elsewhere DPAPI's header and bytes nothing here opens.
    fn someone_elses_token(file: &Path) -> Vec<u8> {
        #[cfg(windows)]
        let blob = {
            let mut blob = prestissimo_secrets::encrypt(TOKEN.as_bytes()).unwrap();
            for b in &mut blob[24..40] {
                *b ^= 0x5a;
            }
            blob
        };
        #[cfg(not(windows))]
        let blob = {
            let mut blob = prestissimo_secrets::HEADER.to_vec();
            blob.extend(std::iter::repeat_n(0x5a, 200));
            blob
        };
        std::fs::write(file, &blob).unwrap();
        blob
    }

    #[test]
    fn a_saved_token_is_read_trimmed_and_none_is_no_token() {
        let dir = folder("saved");
        let file = dir.join("user-token.txt");
        assert_eq!(saved_user_token(&file).unwrap(), None);
        assert!(!has_saved_user_token(&file));
        // A plain file from an earlier release, owner-only as `prestissimo setup` saved it.
        let mut f = prestissimo_secrets::owner_only::create_new(&file).unwrap();
        std::io::Write::write_all(&mut f, format!("{TOKEN}\r\n").as_bytes()).unwrap();
        drop(f);
        assert_eq!(saved_user_token(&file).unwrap().as_deref(), Some(TOKEN));
        // On Windows it is encrypted as it is read, and nobody else could have seen it.
        #[cfg(windows)]
        assert!(prestissimo_secrets::is_encrypted_file(&file).unwrap() && !prestissimo_secrets::may_have_been_seen(&file));
        assert_eq!(saved_user_token(&file).unwrap().as_deref(), Some(TOKEN), "and again");
        assert!(has_saved_user_token(&file));
        std::fs::write(&file, "  \n").unwrap();
        assert_eq!(saved_user_token(&file).unwrap(), None, "a blank file is no token");
        assert!(!has_saved_user_token(&file));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_plain_token_other_accounts_could_open_is_encrypted_after_one_read() {
        // Saved by hand, as an earlier version's error told people to, or restored from a backup:
        // the folder's access list, which other accounts are on.
        let dir = folder("shared");
        let file = dir.join("user-token.txt");
        std::fs::write(&file, format!("{TOKEN}\n")).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        assert!(!prestissimo_secrets::owner_only::is_owner_only(&file).unwrap());
        assert_eq!(saved_user_token(&file).unwrap().as_deref(), Some(TOKEN));
        #[cfg(windows)]
        {
            let on_disk = std::fs::read(&file).unwrap();
            assert!(prestissimo_secrets::is_encrypted(&on_disk), "no longer in plain text");
            assert!(!on_disk.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()));
            assert!(prestissimo_secrets::owner_only::is_owner_only(&file).unwrap());
            // Others could have read it before: `prestissimo setup --check` says so.
            assert!(prestissimo_secrets::may_have_been_seen(&file));
        }
        assert_eq!(saved_user_token(&file).unwrap().as_deref(), Some(TOKEN), "the same token next time");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_token_this_account_cannot_decrypt_is_refused_with_a_plain_message() {
        let dir = folder("other-account");
        let file = dir.join("user-token.txt");
        someone_elses_token(&file);
        let e = saved_user_token(&file).unwrap_err();
        let said = format!("{e:#}");
        assert!(said.starts_with("the saved Apple Music user token cannot be used:"), "{said}");
        assert!(said.contains(&file.display().to_string()), "{said}");
        assert!(!said.contains(TOKEN) && !said.contains("ZZZZ"), "the file's bytes are never shown: {said}");
        #[cfg(windows)]
        {
            assert!(said.contains("another Windows account or on another PC") && said.contains("prestissimo setup"), "{said}");
            assert!(!has_saved_user_token(&file), "no token here: the sign-in replaces it");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_token_that_cannot_be_read_just_now_is_still_a_token() {
        let dir = folder("unreadable");
        let file = dir.join("user-token.txt");
        // On Windows, a scanner or a backup holding the file and sharing it with nobody.
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            prestissimo_secrets::write(&file, TOKEN.as_bytes()).unwrap();
            std::fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap()
        };
        // Elsewhere nothing decrypts DPAPI's blob, a failure that stands in for one that passes.
        #[cfg(not(windows))]
        someone_elses_token(&file);
        let e = saved_user_token(&file).unwrap_err();
        let said = format!("{e:#}");
        assert!(said.starts_with("the saved Apple Music user token cannot be used: could not read"), "{said}");
        assert!(!said.contains("prestissimo setup"), "nothing to sign in again for: {said}");
        assert!(has_saved_user_token(&file), "nothing opens the sign-in for it");
        #[cfg(windows)]
        {
            drop(held);
            assert_eq!(saved_user_token(&file).unwrap().as_deref(), Some(TOKEN), "read once it is let go");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A token file this account may not open: on Windows an access list that names only SYSTEM,
    /// as a profile moved or restored with another account's access lists keeps; elsewhere mode
    /// 000. False where nothing is denied to this account (root, say).
    fn denied_token(file: &Path) -> bool {
        #[cfg(windows)]
        {
            let blob = prestissimo_secrets::encrypt(TOKEN.as_bytes()).unwrap();
            let mut f = prestissimo_secrets::owner_only::create_with_sddl(file, "D:P(A;;FA;;;SY)").unwrap();
            std::io::Write::write_all(&mut f, &blob).unwrap();
        }
        #[cfg(unix)]
        {
            std::fs::write(file, TOKEN).unwrap();
            std::fs::set_permissions(file, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
        }
        std::fs::File::open(file).is_err()
    }

    #[test]
    fn a_token_file_this_account_may_not_open_is_no_token_and_says_to_sign_in_again() {
        let dir = folder("denied");
        let file = dir.join("user-token.txt");
        if denied_token(&file) {
            let said = format!("{:#}", saved_user_token(&file).unwrap_err());
            assert!(said.starts_with(&format!("the saved Apple Music user token cannot be used: could not read {}: ", file.display())), "{said}");
            assert!(said.ends_with("Sign in again with `prestissimo setup`"), "{said}");
            assert!(!said.contains(TOKEN), "{said}");
            assert!(!has_saved_user_token(&file), "no token here: the sign-in opens");
            // And the sign-in's save goes over it.
            #[cfg(windows)]
            {
                prestissimo_secrets::write(&file, b"a-new-made-up-user-token").unwrap();
                assert_eq!(saved_user_token(&file).unwrap().as_deref(), Some("a-new-made-up-user-token"));
                assert!(has_saved_user_token(&file));
            }
        }
        // Nor is a folder where the file should be a token.
        let folder_there = dir.join("folder").join("user-token.txt");
        std::fs::create_dir_all(&folder_there).unwrap();
        assert!(format!("{:#}", saved_user_token(&folder_there).unwrap_err()).ends_with("Sign in again with `prestissimo setup`"));
        assert!(!has_saved_user_token(&folder_there));
        #[cfg(unix)]
        let _ = std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o600));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prestissimo_user_token_wins_over_the_saved_file() {
        let dir = folder("override");
        let file = dir.join("user-token.txt");
        someone_elses_token(&file);
        // Even a saved token that cannot be read is never looked at.
        assert_eq!(user_token_from(Some(format!(" {TOKEN}\n")), &file).unwrap().as_deref(), Some(TOKEN));
        assert!(user_token_from(Some("  ".into()), &file).is_err(), "a blank variable is not set");
        assert!(user_token_from(None, &file).is_err());
        std::fs::write(&file, "saved-token").unwrap();
        assert_eq!(user_token_from(None, &file).unwrap().as_deref(), Some("saved-token"));
        assert_eq!(user_token_from(Some(TOKEN.into()), &file).unwrap().as_deref(), Some(TOKEN));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod token_status_tests {
    use super::{token_status, TokenStatus};
    use std::time::Instant;

    #[test]
    fn a_storefront_answer_means_the_token_works() {
        let body = r#"{"data":[{"id":"au","type":"storefronts","attributes":{"name":"Australia"}}]}"#;
        assert_eq!(token_status(200, body).unwrap(), TokenStatus::Valid { storefront: "au".into() });
    }

    #[test]
    fn unauthorized_and_forbidden_mean_wrong_or_expired() {
        assert_eq!(token_status(401, "").unwrap(), TokenStatus::Refused { status: 401 });
        assert_eq!(token_status(403, "{\"errors\":[]}").unwrap(), TokenStatus::Refused { status: 403 });
    }

    #[test]
    fn other_answers_are_errors_not_verdicts() {
        assert!(token_status(500, "oops").is_err());
        assert!(token_status(429, "").is_err());
        assert!(token_status(200, "not json").is_err());
        assert!(token_status(200, r#"{"data":[]}"#).is_err());
        assert!(token_status(200, r#"{"data":[{"id":""}]}"#).is_err());
    }

    #[test]
    fn budget_a_64_mib_error_body_is_clipped_quickly() {
        // The largest body api_body reads (64 MiB): the error message stays short and fast.
        let body = "x".repeat(64 << 20);
        let t = Instant::now();
        let e = token_status(502, &body).unwrap_err().to_string();
        assert!(e.len() < 300, "{}", e.len());
        assert!(t.elapsed().as_millis() < 500, "{:?}", t.elapsed());
    }
}

#[cfg(test)]
mod dev_token_tests {
    use super::{now_secs, Client, DEV_TOKEN_SHARED_FOR};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use std::cell::Cell;
    use std::path::PathBuf;

    /// A made-up developer token that runs out `days` from now (only its `exp` is read).
    fn token(days: u64, mark: &str) -> String {
        let claims = format!(r#"{{"iss":"AMPWebPlay","exp":{},"mark":"{mark}"}}"#, now_secs() + days * 86_400);
        format!("eyJhbGciOiJFUzI1NiJ9.{}.c2ln", URL_SAFE_NO_PAD.encode(claims))
    }

    fn cache(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("prestissimo-apple-dev-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("dev-token.txt")
    }

    fn client_with(dev: &str) -> Client {
        let c = Client::faked("us", |_, _, _, _| unreachable!("no request is made"));
        *c.dev.token.write().unwrap() = dev.to_string();
        c
    }

    /// A token Apple refused is dropped from the cache and a fresh one fetched, cached and loaded
    /// into every clone of the client at once.
    #[test]
    fn a_refused_developer_token_is_fetched_afresh_for_every_clone() {
        let (old, new) = (token(3, "old"), token(60, "new"));
        let file = cache("fetched");
        std::fs::write(&file, &old).unwrap();
        let c = client_with(&old);
        let clone = c.clone();
        let fetched = Cell::new(0);
        let loaded = c.refresh_dev_token_from(&file, || {
            fetched.set(fetched.get() + 1);
            Ok(new.clone())
        });
        assert!(loaded.unwrap());
        assert_eq!(fetched.get(), 1);
        assert_eq!(clone.bearer(), format!("Bearer {new}"), "the clone has it too");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), new, "and it is cached");
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    /// A newer token another program cached is loaded as it is, with nothing fetched; one refused
    /// side by side with the first loads nothing more; and a fetch that fails leaves the token held
    /// as it was.
    #[test]
    fn a_newer_cached_token_is_loaded_and_refusals_side_by_side_load_one() {
        let (old, cached) = (token(3, "old"), token(60, "cached"));
        let file = cache("cached");
        std::fs::write(&file, &cached).unwrap();
        let c = client_with(&old);
        assert!(c.refresh_dev_token_from(&file, || panic!("the cached one is newer")).unwrap());
        assert_eq!(c.bearer(), format!("Bearer {cached}"));
        assert!(c.clone().refresh_dev_token_from(&file, || panic!("loaded a moment ago")).unwrap(), "taken as the fresh one");
        assert!(DEV_TOKEN_SHARED_FOR.as_secs() >= 30);

        let failing = client_with(&old);
        let _ = std::fs::remove_file(&file);
        assert!(failing.refresh_dev_token_from(&file, || anyhow::bail!("no network")).is_err());
        assert_eq!(failing.bearer(), format!("Bearer {old}"), "kept as it was");
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }
}
