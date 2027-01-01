//! Apple Music radio through the same protected pipeline as songs: live stations (Apple Music 1
//! and friends) and radio show episodes (see prestissimo_apple::radio and docs/radio.md).
//!
//! Both are HLS: a master playlist of AAC variants, each a media playlist of fragmented MP4
//! segment files under `cbcs` (AES-CBC). The PlayReady key comes with the playlist itself (an
//! `EXT-X-KEY` with `KEYFORMAT="com.microsoft.playready"` whose data URI is a PlayReady Object
//! holding a 4.3 header for an AES-CBC key) and is licensed at Apple's radio key server.
//!
//! An episode's playlist is finished (`EXT-X-ENDLIST`): it plays like a song, from any position,
//! seekable. A live station's playlist is a window that moves on: playback joins three target
//! durations behind its live edge ([`live_start`], as HLS asks), and the playlist is read again
//! every target duration (half of one when nothing was new) for the segments after the last one
//! played ([`live_new`], [`live_refresh`]). A live stream cannot seek and has no end; its sample
//! times count from when the broadcast began, so they are moved to start at 0:00 (`rebase`).

use crate::apple::radio::RadioStream;
use crate::apple::Client;
use crate::drm::{Drm, License};
use crate::fatal::{fatal_of, fresh_dev_token, with_fresh_dev_token, Call};
use crate::hls::{join, MediaPlaylist, Segment};
use crate::player::Prepared;
use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Licenses one of a stream's PlayReady keys (at Apple's radio key server).
pub type Relicense = Arc<dyn Fn(&StreamKey) -> Result<License> + Send + Sync>;

/// One variant of a master playlist.
#[derive(Clone, Debug, PartialEq)]
pub struct Variant {
    pub url: String,
    pub bandwidth: u64,
    pub codecs: String,
}

/// A file, or a byte range of one (`offset`, `len`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub url: String,
    pub range: Option<(u64, u64)>,
}

/// A PlayReady key of a stream: its `EXT-X-KEY` URI (what the license request names) and the
/// PlayReady Object in it (what the module builds the license request from).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamKey {
    pub uri: String,
    pub object: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StreamSegment {
    /// Its media sequence number.
    pub seq: u64,
    pub duration: f64,
    pub part: Part,
    /// The key it is encrypted under: an index into [`StreamPlaylist::keys`]; None when clear.
    pub key: Option<usize>,
    /// Its init segment: an index into [`StreamPlaylist::inits`].
    pub init: usize,
    /// `EXT-X-DISCONTINUITY` before it: its sample times start afresh (see [`rebase`]).
    pub discontinuity: bool,
}

/// A radio media playlist.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamPlaylist {
    pub inits: Vec<Part>,
    pub keys: Vec<StreamKey>,
    pub media_sequence: u64,
    pub target_duration: f64,
    pub segments: Vec<StreamSegment>,
    /// `EXT-X-ENDLIST`: an episode (or a live stream that went off the air).
    pub ended: bool,
}

/// What a live track needs to go on reading its stream.
pub struct Live {
    /// The media playlist read again as it goes.
    pub media_url: String,
    /// The next segment to play.
    pub next_seq: u64,
    /// The keys licensed so far.
    pub keys: Vec<LiveKey>,
    /// The init segment in force.
    pub init: Part,
    pub relicense: Relicense,
}

/// A key of a live stream that was licensed: its streamer renews the licence while the stream
/// names the key, and licenses it afresh should the stream come back to it after it ran out
/// (crate::player). Apple's licences run out 15 minutes after they are taken (issue #106).
pub struct LiveKey {
    /// Its `EXT-X-KEY` URI.
    pub uri: String,
    /// When its newest licence runs out.
    pub expires: Option<Instant>,
    /// What its renewals did so far.
    pub renewal: crate::machine::Renewal,
}

// ---- playlists -----------------------------------------------------------------------------------

/// An HLS attribute list (`A=1,B="x, y",C=0x1F`) as (name, value) pairs, quotes taken off.
fn attributes(list: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = list.trim();
    while !rest.is_empty() {
        let Some(eq) = rest.find('=') else { break };
        let name = rest[..eq].trim().trim_start_matches(',').trim().to_string();
        let after = &rest[eq + 1..];
        let (value, tail) = if let Some(q) = after.strip_prefix('"') {
            match q.find('"') {
                Some(end) => (q[..end].to_string(), &q[end + 1..]),
                None => (q.to_string(), ""),
            }
        } else {
            match after.find(',') {
                Some(end) => (after[..end].trim().to_string(), &after[end..]),
                None => (after.trim().to_string(), ""),
            }
        };
        out.push((name, value));
        rest = tail.trim_start_matches(',').trim_start();
    }
    out
}

fn attribute<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

/// A URI relative to the playlist at `base`: absolute as it is, `/...` on the playlist's host,
/// anything else next to the playlist.
fn resolve(base: &str, uri: &str) -> String {
    if uri.starts_with("https://") || uri.starts_with("http://") {
        return uri.to_string();
    }
    if let Some(path) = uri.strip_prefix('/') {
        let after_scheme = base.find("://").map_or(0, |i| i + 3);
        let host_end = base[after_scheme..].find('/').map_or(base.len(), |i| after_scheme + i);
        return format!("{}/{path}", &base[..host_end]);
    }
    join(base, uri)
}

/// The variants of a master playlist, in order (empty for a media playlist).
pub fn variants(master: &str, base: &str) -> Vec<Variant> {
    let mut out = Vec::new();
    let mut pending: Option<(u64, String)> = None;
    for line in master.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let a = attributes(rest);
            let bandwidth = attribute(&a, "BANDWIDTH").and_then(|b| b.parse().ok()).unwrap_or(0);
            pending = Some((bandwidth, attribute(&a, "CODECS").unwrap_or("").to_string()));
        } else if !line.is_empty() && !line.starts_with('#') {
            if let Some((bandwidth, codecs)) = pending.take() {
                out.push(Variant { url: resolve(base, line), bandwidth, codecs });
            }
        }
    }
    out
}

/// The variant to play: AAC-LC (`mp4a.40.2`, what the protected decoder takes best) of the most
/// bandwidth, else any AAC of the most, else the first.
pub fn pick(variants: &[Variant]) -> Option<&Variant> {
    let best = |f: &dyn Fn(&Variant) -> bool| variants.iter().filter(|v| f(v)).max_by_key(|v| v.bandwidth);
    best(&|v| v.codecs.contains("mp4a.40.2")).or_else(|| best(&|v| v.codecs.contains("mp4a"))).or_else(|| variants.first())
}

/// A PlayReady Object from an `EXT-X-KEY` data URI (`data:text/plain;...;base64,<object>`): the
/// object as it is, or a bare UTF-16 header wrapped in one.
fn playready_object(uri: &str) -> Result<Vec<u8>> {
    let data = uri.rsplit_once("base64,").map(|(_, b)| b).ok_or_else(|| anyhow!("the PlayReady key is not a data URI"))?;
    let raw = B64.decode(data.trim()).map_err(|_| anyhow!("the PlayReady key is not base64"))?;
    if raw.len() >= 10 && u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize == raw.len() {
        return Ok(raw);
    }
    if raw.len() >= 2 && raw[0] == b'<' && raw[1] == 0 && raw.len() % 2 == 0 && raw.len() <= u16::MAX as usize {
        let mut out = ((10 + raw.len()) as u32).to_le_bytes().to_vec();
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&(raw.len() as u16).to_le_bytes());
        out.extend_from_slice(&raw);
        return Ok(out);
    }
    bail!("the PlayReady key holds no PlayReady header")
}

/// "len@offset" or "len" (right after the previous range of the same file).
fn byterange(s: &str, previous_end: Option<u64>) -> Option<(u64, u64)> {
    match s.trim().split_once('@') {
        Some((len, off)) => Some((off.trim().parse().ok()?, len.trim().parse().ok()?)),
        None => Some((previous_end?, s.trim().parse().ok()?)),
    }
}

/// A radio media playlist. Its segments are encrypted with `SAMPLE-AES` under a PlayReady key
/// that comes with it (FairPlay's and Widevine's keys beside it are left alone); a stream with
/// keys but none of them PlayReady's, or encrypted another way, cannot play here and says so.
pub fn parse_stream(text: &str, url: &str) -> Result<StreamPlaylist> {
    let mut pl = StreamPlaylist { inits: Vec::new(), keys: Vec::new(), media_sequence: 0, target_duration: 0.0, segments: Vec::new(), ended: false };
    let (mut key, mut init, mut duration, mut range) = (None::<usize>, None::<usize>, None::<f64>, None::<String>);
    // The keys of the current EXT-X-KEY run (a run of tags names one key in several systems).
    let mut run_has_key = false;
    let mut other_systems = false;
    let mut last_end: Option<(String, u64)> = None;
    let mut discontinuity = false;
    for line in text.lines().map(str::trim) {
        if line == "#EXT-X-DISCONTINUITY" {
            discontinuity = true;
        } else if let Some(n) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            pl.media_sequence = n.trim().parse().context("bad EXT-X-MEDIA-SEQUENCE")?;
        } else if let Some(n) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            pl.target_duration = n.trim().parse().context("bad EXT-X-TARGETDURATION")?;
        } else if line == "#EXT-X-ENDLIST" {
            pl.ended = true;
        } else if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            let a = attributes(rest);
            let method = attribute(&a, "METHOD").unwrap_or("");
            if method.eq_ignore_ascii_case("NONE") {
                key = None;
                run_has_key = false;
                continue;
            }
            if !method.eq_ignore_ascii_case("SAMPLE-AES") && !method.eq_ignore_ascii_case("SAMPLE-AES-CTR") && !method.eq_ignore_ascii_case("ISO-23001-7") {
                bail!("the stream is encrypted as {method}, which Windows' PlayReady does not play");
            }
            let format = attribute(&a, "KEYFORMAT").unwrap_or("identity");
            if !format.eq_ignore_ascii_case("com.microsoft.playready") {
                other_systems = true;
                // A FairPlay or Widevine key alone starts a run with no PlayReady key in it.
                if !run_has_key {
                    key = None;
                }
                continue;
            }
            let uri = attribute(&a, "URI").ok_or_else(|| anyhow!("a PlayReady key without a URI"))?.to_string();
            let i = match pl.keys.iter().position(|k| k.uri == uri) {
                Some(i) => i,
                None => {
                    pl.keys.push(StreamKey { object: playready_object(&uri)?, uri });
                    pl.keys.len() - 1
                }
            };
            key = Some(i);
            run_has_key = true;
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            let a = attributes(rest);
            let uri = resolve(url, attribute(&a, "URI").ok_or_else(|| anyhow!("EXT-X-MAP without a URI"))?);
            let r = match attribute(&a, "BYTERANGE") {
                Some(b) => Some(byterange(b, None).ok_or_else(|| anyhow!("bad EXT-X-MAP BYTERANGE"))?),
                None => None,
            };
            let part = Part { url: uri, range: r };
            init = Some(match pl.inits.iter().position(|p| *p == part) {
                Some(i) => i,
                None => {
                    pl.inits.push(part);
                    pl.inits.len() - 1
                }
            });
        } else if let Some(rest) = line.strip_prefix("#EXTINF:") {
            duration = rest.split(',').next().and_then(|d| d.trim().parse().ok());
        } else if let Some(rest) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            range = Some(rest.to_string());
        } else if line.starts_with("#EXT-X-STREAM-INF") {
            bail!("a master playlist, not a media playlist");
        } else if !line.is_empty() && !line.starts_with('#') {
            // The next key tag starts a new run: one with no PlayReady key in it leaves the
            // segments after it without one.
            run_has_key = false;
            let seg_url = resolve(url, line);
            let r = match range.take() {
                Some(b) => {
                    let prev = last_end.as_ref().filter(|(u, _)| *u == seg_url).map(|(_, e)| *e);
                    Some(byterange(&b, prev).ok_or_else(|| anyhow!("bad EXT-X-BYTERANGE"))?)
                }
                None => None,
            };
            if let Some((off, len)) = r {
                last_end = Some((seg_url.clone(), off + len));
            }
            if key.is_none() && other_systems {
                bail!("this stream has keys for FairPlay and Widevine only, not for Windows' PlayReady");
            }
            let init = init.ok_or_else(|| anyhow!("a segment before any EXT-X-MAP"))?;
            let seq = pl.media_sequence + pl.segments.len() as u64;
            pl.segments.push(StreamSegment {
                seq,
                duration: duration.take().unwrap_or(0.0),
                part: Part { url: seg_url, range: r },
                key,
                init,
                discontinuity: std::mem::take(&mut discontinuity),
            });
        }
    }
    if pl.segments.is_empty() {
        bail!("the stream's playlist has no segments");
    }
    if pl.segments.iter().all(|s| s.key.is_none()) && other_systems {
        bail!("this stream has keys for FairPlay and Widevine only, not for Windows' PlayReady");
    }
    if pl.target_duration <= 0.0 {
        pl.target_duration = pl.segments.iter().map(|s| s.duration).fold(0.0, f64::max).max(1.0);
    }
    Ok(pl)
}

// ---- the live window -----------------------------------------------------------------------------

/// Where playback joins a live stream: the latest segment that starts at least three target
/// durations before the end of the playlist (HLS's rule), the oldest one when the playlist is
/// shorter than that.
pub fn live_start(pl: &StreamPlaylist) -> usize {
    let hold = 3.0 * pl.target_duration;
    let mut left = 0.0;
    for i in (0..pl.segments.len()).rev() {
        left += pl.segments[i].duration;
        if left >= hold {
            return i;
        }
    }
    0
}

/// The first segment of a refreshed live playlist to play after `next_seq` (the playlist's length
/// when nothing is new), and whether playback fell behind the window (the segments it should
/// have played next are gone: it goes on from the oldest one there is).
pub fn live_new(pl: &StreamPlaylist, next_seq: u64) -> (usize, bool) {
    if next_seq < pl.media_sequence {
        return (0, true);
    }
    let i = (next_seq - pl.media_sequence).min(pl.segments.len() as u64) as usize;
    (i, false)
}

/// Sample times further than this from where the last segment ended (100 ns units) start a new
/// timeline even without an `EXT-X-DISCONTINUITY`.
pub const TIME_JUMP: i64 = 2 * 10_000_000;

/// The base a live segment's sample times are moved by, given its first sample's own time
/// (`first`, as the stream has it) and the end of the last sample fed (`fed_until`, moved): the
/// base so far, unless the segment starts a new timeline (`new_timeline`: a discontinuity or a new
/// init segment, or its time jumps by more than [`TIME_JUMP`] either way). Then the base makes
/// its first sample start where the last one ended, so playback's clock runs on smoothly.
pub fn rebase(base: i64, first: i64, fed_until: Option<i64>, new_timeline: bool) -> i64 {
    let Some(until) = fed_until else { return base };
    let jump = (first.saturating_sub(base)).saturating_sub(until);
    if new_timeline || jump.abs() > TIME_JUMP {
        first.saturating_sub(until)
    } else {
        base
    }
}

/// How long until a live playlist is read again: one target duration after it brought new
/// segments, half of one when it did not (HLS's rule), within 1 to 30 s.
pub fn live_refresh(target_duration: f64, news: bool) -> Duration {
    let target = if target_duration.is_finite() { target_duration.clamp(1.0, 30.0) } else { 10.0 };
    Duration::from_secs_f64(if news { target } else { (target / 2.0).max(1.0) })
}

/// The keys of a live stream's playlist (`pl`, just read) whose licences its streamer renews now
/// (crate::player): each key the playlist names that was licensed (`held`) and whose licence has not
/// run out, once it comes within `margin` of its end ([`crate::machine::renew_due`], as for a
/// pipeline that plays: after a renewal that failed, once its next try is due). A key the playlist
/// no longer names is left to run out, and one whose licence ran out is licensed afresh as its next
/// segment comes.
pub fn keys_to_renew<'a>(pl: &'a StreamPlaylist, held: &[LiveKey], now: Instant, margin: Duration) -> Vec<&'a StreamKey> {
    let mut named: Vec<usize> = pl.segments.iter().filter_map(|s| s.key).collect();
    named.sort_unstable();
    named.dedup();
    named
        .into_iter()
        .filter_map(|i| pl.keys.get(i))
        .filter(|key| {
            held.iter().find(|k| k.uri == key.uri).is_some_and(|k| {
                k.expires.filter(|e| *e > now).and_then(|e| crate::machine::renew_due(e, margin, Some(&k.renewal), true)).is_some_and(|due| due <= now)
            })
        })
        .collect()
}

/// Whether a live station's streamer licenses `key` before it feeds the key's next segment: it holds
/// no licence of it (`held`) that has not run out by `now`. So a key the stream moves on to is
/// licensed, and one it comes back to after that key's licence ran out is licensed afresh.
pub fn needs_licence(key: &StreamKey, held: &[LiveKey], now: Instant) -> bool {
    !held.iter().any(|k| k.uri == key.uri && k.expires.is_none_or(|e| e > now))
}

/// What a live station's streamer does for the licences of its keys at each reading of its playlist
/// (`pl`, just read; crate::player): for each key [`keys_to_renew`] names (`margin` before its
/// licence runs out), it takes a fresh licence (`relicense`), notes when that runs out (`expires`),
/// and gives back those it took, for the track to keep. A renewal that fails is tried again at a
/// later reading (sooner at first, see [`crate::machine::Renewal`]), and the station plays on
/// meanwhile on the licence it has. One that fails for a cause no song can play past (a sign-in
/// Apple refuses, [`fatal_of`]) comes back as the error, at once.
pub fn renew_keys<L>(pl: &StreamPlaylist, held: &mut [LiveKey], margin: Duration, relicense: impl Fn(&StreamKey) -> Result<L>, expires: impl Fn(&L) -> Option<Instant>) -> Result<Vec<L>> {
    let mut fresh = Vec::new();
    for key in keys_to_renew(pl, held, Instant::now(), margin) {
        let Some(k) = held.iter_mut().find(|k| k.uri == key.uri) else { continue };
        let left = k.expires.map_or(0.0, |e| e.saturating_duration_since(Instant::now()).as_secs_f64());
        match relicense(key) {
            Ok(licence) => {
                k.renewal.answered(true, Instant::now());
                k.expires = expires(&licence);
                let lasts = k.expires.map_or(0.0, |e| e.saturating_duration_since(Instant::now()).as_secs_f64());
                eprintln!("renewed the licence of a key of the live stream ({left:.0} s were left): it runs out in {lasts:.0} s");
                fresh.push(licence);
            }
            Err(e) if fatal_of(&e).is_some() => return Err(e),
            Err(e) => {
                let failures = k.renewal.answered(false, Instant::now());
                eprintln!("renewing the licence of a key of the live stream failed ({failures} in a row, {left:.0} s left; tried again at a later reading): {e:#}");
            }
        }
    }
    Ok(fresh)
}

/// The segments from `from` on as the player's playlist (a file per segment).
pub fn media_playlist(pl: &StreamPlaylist, init: &Part) -> MediaPlaylist {
    let seg = |s: &StreamSegment| match s.part.range {
        Some((offset, len)) => Segment { duration: s.duration, offset, len },
        None => Segment { duration: s.duration, offset: 0, len: 0 },
    };
    let (offset, len) = init.range.unwrap_or((0, 0));
    MediaPlaylist {
        file: init.url.clone(),
        key_uri: String::new(),
        key_id: [0; 16],
        init: Segment { duration: 0.0, offset, len },
        segments: pl.segments.iter().map(seg).collect(),
        urls: pl.segments.iter().map(|s| s.part.url.clone()).collect(),
    }
}

/// A file or a range of one.
pub fn fetch_part(client: &Client, part: &Part) -> Result<Vec<u8>> {
    match part.range {
        Some((offset, len)) if len > 0 => client.get_range(&part.url, offset, offset + len - 1),
        _ => client.get_bytes(&part.url),
    }
}

// ---- preparing ---------------------------------------------------------------------------------

/// A station's or an episode's stream lookup, made by `lookup` (prestissimo-apple's
/// `Client::radio_stream`), and what its failure means (see crate::fatal): a 401 has `refresh` load a
/// fresh developer token ([`fresh_dev_token`]; an engine that stays up for days outlives the one it
/// took as it started) and the lookup is made once more; only a 401 after that, or a 403, is a
/// refused sign-in.
fn look_up(lookup: impl FnMut() -> Result<RadioStream>, refresh: impl FnOnce() -> bool) -> Result<RadioStream> {
    with_fresh_dev_token(Call::RadioStream, lookup, refresh)
}

/// A licence from a radio stream's key server, asked for by `post` (prestissimo-apple's
/// `Client::radio_license`), as [`look_up`] makes the lookup: once more with a fresh developer token
/// after a 401. The first licence of a station or an episode, the renewals of an episode's, and
/// those of a live station's keys all come this way.
fn license_key(post: impl FnMut() -> Result<Vec<u8>>, refresh: impl FnOnce() -> bool) -> Result<Vec<u8>> {
    with_fresh_dev_token(Call::RadioLicense, post, refresh)
}

/// Stream lookup, license and the first audio bytes of a live station or an episode (`id`, an
/// `ra.` id), starting at `position` seconds into an episode (a live station joins its live edge
/// whatever the position).
pub fn prepare(client: &Client, drm: &Arc<Drm>, id: &str, position: f64) -> Result<Prepared> {
    let t0 = Instant::now();
    let stream = look_up(|| client.radio_stream(id), || fresh_dev_token(client))?;
    let master = client.get_text(&stream.url)?;
    let media_url = match pick(&variants(&master, &stream.url)) {
        Some(v) => v.url.clone(),
        None => stream.url.clone(),
    };
    let text = if media_url == stream.url { master } else { client.get_text(&media_url)? };
    let pl = parse_stream(&text, &media_url)?;
    let lookup_ms = t0.elapsed().as_millis() as u64;
    let live = stream.live && !pl.ended;
    let start = if live { live_start(&pl) } else { media_playlist(&pl, &pl.inits[0]).segment_at(position.max(0.0)) };
    let seg = &pl.segments[start];
    let key = seg.key.map(|k| pl.keys[k].clone()).ok_or_else(|| anyhow!("the stream's first segment has no PlayReady key"))?;
    let init_part = pl.inits[seg.init].clone();

    let relicense: Relicense = {
        let (client, drm, stream): (Client, Arc<Drm>, RadioStream) = (client.clone(), drm.clone(), stream.clone());
        Arc::new(move |key: &StreamKey| {
            drm.license_for_object(&key.object, |challenge| license_key(|| client.radio_license(&stream, &key.uri, challenge), || fresh_dev_token(&client)))
        })
    };
    // First bytes on another thread while the key is licensed here.
    let bytes = {
        let (fetcher, init_part, first) = (client.clone(), init_part.clone(), seg.part.clone());
        std::thread::spawn(move || -> Result<(Vec<u8>, Vec<u8>, u64)> {
            let f2 = fetcher.clone();
            let init = std::thread::spawn(move || fetch_part(&f2, &init_part));
            let first = fetch_part(&fetcher, &first)?;
            let init = init.join().map_err(|_| anyhow!("init fetch panicked"))??;
            Ok((init, first, t0.elapsed().as_millis() as u64))
        })
    };
    let license = relicense(&key)?;
    let license_ms = t0.elapsed().as_millis() as u64;
    // An episode (one key, an hour or more) has its licence renewed by the engine's loop, as a song
    // does (see crate::drm). A live station's streamer renews the licences of every key its stream
    // names, this one included (crate::player), so the loop has none to renew.
    let renew: Option<crate::drm::Renew> = (!live).then(|| {
        let (relicense, key) = (relicense.clone(), key.clone());
        Arc::new(move || relicense(&key)) as crate::drm::Renew
    });
    let first_key = LiveKey { uri: key.uri.clone(), expires: license.expires, renewal: Default::default() };
    let (init, first, bytes_ms) = bytes.join().map_err(|_| anyhow!("first-bytes thread panicked"))??;
    let mut playlist = media_playlist(&pl, &init_part);
    playlist.key_uri = key.uri.clone();
    // Episodes' init segments name no key (an all-zero key id): the header names the real one.
    playlist.key_id = crate::drm::playready_kid(&key.object).unwrap_or([0; 16]);
    Ok(Prepared {
        catalog_id: id.to_string(),
        playlist,
        license,
        renew,
        init,
        start_segment: start,
        first,
        prepared_at: Instant::now(),
        lookup_ms,
        license_ms,
        bytes_ms,
        live: live.then(|| Live { media_url, next_seq: seg.seq + 1, keys: vec![first_key], init: init_part, relicense }),
        rebase: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PlayReady Object for a made-up header (UTF-16 XML), base64, as Apple's key URIs carry it.
    fn object_b64() -> (String, Vec<u8>) {
        let xml = "<WRMHEADER version=\"4.3.0.0\"><DATA><PROTECTINFO><KIDS><KID ALGID=\"AESCBC\" VALUE=\"AAAAAAAAAAAAAAAAAAAAAA==\"></KID></KIDS></PROTECTINFO></DATA></WRMHEADER>";
        let rec: Vec<u8> = xml.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut pro = ((10 + rec.len()) as u32).to_le_bytes().to_vec();
        pro.extend_from_slice(&1u16.to_le_bytes());
        pro.extend_from_slice(&1u16.to_le_bytes());
        pro.extend_from_slice(&(rec.len() as u16).to_le_bytes());
        pro.extend_from_slice(&rec);
        (B64.encode(&pro), pro)
    }

    fn keys(pr: &str, content: &str) -> String {
        format!(
            "#EXT-X-KEY:KEYFORMATVERSIONS=\"1\",METHOD=SAMPLE-AES,URI=\"data:text/plain;mt=UNKNOWN;contentId={content};charset=UTF-16;base64,{pr}\",IV=0x00112233445566778899AABBCCDDEEFF,KEYFORMAT=\"com.microsoft.playready\"\n\
             #EXT-X-KEY:KEYFORMATVERSIONS=\"1\",METHOD=SAMPLE-AES,URI=\"data:text/plain;contentId={content};base64,AAAA\",KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\"\n\
             #EXT-X-KEY:KEYFORMATVERSIONS=\"1\",METHOD=SAMPLE-AES,URI=\"skd://made-up\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n"
        )
    }

    const MASTER: &str = "#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-INDEPENDENT-SEGMENTS\n\
        #EXT-X-STREAM-INF:CODECS=\"mp4a.40.5\",AVERAGE-BANDWIDTH=70400,BANDWIDTH=70400,AUDIO=\"audio_1\"\nlow/prog.m3u8\n\
        #EXT-X-STREAM-INF:CODECS=\"mp4a.40.2\",AVERAGE-BANDWIDTH=200000,BANDWIDTH=281600,AUDIO=\"audio_0\"\nhigh/prog.m3u8\n\
        #EXT-X-STREAM-INF:CODECS=\"mp4a.40.2\",AVERAGE-BANDWIDTH=900000,BANDWIDTH=128000\n/abs/mid.m3u8\n";

    /// A live window: 10 segments of 16 s from sequence 3035605.
    fn live_playlist(first_seq: u64, n: usize) -> String {
        let (pr, _) = object_b64();
        let mut t = format!(
            "#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-INDEPENDENT-SEGMENTS\n#EXT-X-TARGETDURATION:16\n#EXT-X-MEDIA-SEQUENCE:{first_seq}\n#EXT-X-DISCONTINUITY-SEQUENCE:395\n{}#EXT-X-MAP:URI=\"init.mp4\"\n",
            keys(&pr, "a49728e5")
        );
        for i in 0..n {
            t.push_str(&format!("#EXT-X-PROGRAM-DATE-TIME:2026-12-13T04:00:{i:02}.000Z\n#EXTINF:16.0,\nseg{}.mp4\n", first_seq + i as u64));
        }
        t
    }

    #[test]
    fn the_master_playlists_aac_lc_variant_of_most_bandwidth_is_picked() {
        let v = variants(MASTER, "https://radio.test.apple.com/live/one/master.m3u8?x=1");
        assert_eq!(v.len(), 3);
        assert_eq!(v[0].url, "https://radio.test.apple.com/live/one/low/prog.m3u8");
        assert_eq!(v[2].url, "https://radio.test.apple.com/abs/mid.m3u8", "a path from the host's root");
        assert_eq!(v[1].bandwidth, 281_600, "BANDWIDTH, not AVERAGE-BANDWIDTH");
        assert_eq!(pick(&v).unwrap().url, "https://radio.test.apple.com/live/one/high/prog.m3u8");
        let he_only = vec![Variant { url: "a".into(), bandwidth: 1, codecs: "mp4a.40.5".into() }, Variant { url: "b".into(), bandwidth: 9, codecs: "mp4a.40.5".into() }];
        assert_eq!(pick(&he_only).unwrap().url, "b");
        assert!(pick(&[]).is_none());
        assert!(variants("#EXTM3U\n#EXTINF:1,\nx.mp4\n", "https://h/x.m3u8").is_empty());
    }

    #[test]
    fn attribute_lists_keep_quoted_commas_and_tell_names_apart() {
        let a = attributes("CODECS=\"mp4a.40.2,avc1\",AVERAGE-BANDWIDTH=5,BANDWIDTH=7,URI=\"data:x;a=b,c\",IV=0x01");
        assert_eq!(attribute(&a, "CODECS"), Some("mp4a.40.2,avc1"));
        assert_eq!(attribute(&a, "BANDWIDTH"), Some("7"));
        assert_eq!(attribute(&a, "URI"), Some("data:x;a=b,c"));
        assert_eq!(attribute(&a, "IV"), Some("0x01"));
        assert_eq!(attribute(&a, "KEYFORMAT"), None);
    }

    #[test]
    fn a_live_window_reads_its_playready_key_and_joins_three_targets_back() {
        let pl = parse_stream(&live_playlist(3_035_605, 10), "https://radio.test.apple.com/live/one/high/prog.m3u8").unwrap();
        assert!(!pl.ended);
        assert_eq!((pl.media_sequence, pl.target_duration, pl.segments.len()), (3_035_605, 16.0, 10));
        assert_eq!(pl.keys.len(), 1, "FairPlay's and Widevine's keys are left alone");
        let (_, pro) = object_b64();
        assert_eq!(pl.keys[0].object, pro);
        assert!(pl.keys[0].uri.starts_with("data:text/plain;mt=UNKNOWN;contentId=a49728e5;charset=UTF-16;base64,"));
        assert_eq!(pl.inits, [Part { url: "https://radio.test.apple.com/live/one/high/init.mp4".into(), range: None }]);
        assert!(pl.segments.iter().all(|s| s.key == Some(0) && s.init == 0));
        assert_eq!(pl.segments[9].seq, 3_035_614);
        assert_eq!(pl.segments[0].part.url, "https://radio.test.apple.com/live/one/high/seg3035605.mp4");
        // 3 x 16 s from the end: the third segment from the end.
        assert_eq!(live_start(&pl), 7);
        let short = parse_stream(&live_playlist(5, 2), "https://h/p.m3u8").unwrap();
        assert_eq!(live_start(&short), 0);
    }

    #[test]
    fn a_refreshed_window_gives_what_follows_and_notices_falling_behind() {
        let pl = parse_stream(&live_playlist(100, 10), "https://h/p.m3u8").unwrap();
        assert_eq!(live_new(&pl, 105), (5, false));
        assert_eq!(live_new(&pl, 110), (10, false), "nothing new yet");
        assert_eq!(live_new(&pl, 200), (10, false), "a stale copy of the playlist: nothing to play");
        assert_eq!(live_new(&pl, 40), (0, true), "fell behind: from the oldest there is");
        assert_eq!(live_refresh(16.0, true), Duration::from_secs(16));
        assert_eq!(live_refresh(16.0, false), Duration::from_secs(8));
        assert_eq!(live_refresh(0.2, false), Duration::from_secs(1));
        assert_eq!(live_refresh(600.0, true), Duration::from_secs(30));
        assert_eq!(live_refresh(f64::NAN, true), Duration::from_secs(10));
    }

    #[test]
    fn a_discontinuity_starts_a_new_timeline_that_playback_runs_on_through() {
        // The window of a live stream that changed programme: a discontinuity before seg 103.
        let mut t = live_playlist(100, 3);
        t.push_str("#EXT-X-DISCONTINUITY
#EXTINF:16.0,
seg103.mp4
#EXTINF:16.0,
seg104.mp4
");
        let pl = parse_stream(&t, "https://h/p.m3u8").unwrap();
        let marked: Vec<bool> = pl.segments.iter().map(|s| s.discontinuity).collect();
        assert_eq!(marked, [false, false, false, true, false], "the DISCONTINUITY-SEQUENCE tag is no discontinuity");
        assert!(!parse_stream(&live_playlist(1, 2), "https://h/p.m3u8").unwrap().segments.iter().any(|s| s.discontinuity));

        // The re-base: second = 10,000,000 units. Joined at stream time 5,000 s (base 5,000 s);
        // 48 s fed so far.
        let s = 10_000_000i64;
        let (base, fed) = (5_000 * s, Some(48 * s));
        // The next segment goes on where the last ended: the base stays.
        assert_eq!(rebase(base, 5_048 * s, fed, false), base);
        // A little drift is not a new timeline.
        assert_eq!(rebase(base, 5_048 * s + s, fed, false), base);
        // A discontinuity whose times reset to 0: the new base makes it start at 48 s.
        let after = rebase(base, 0, fed, true);
        assert_eq!(0 - after, 48 * s, "its first sample plays at 0:48, not at minus 5,000 s");
        // Marked or not, a jump either way starts a new timeline too.
        assert_eq!(9_000 * s - rebase(base, 9_000 * s, fed, false), 48 * s);
        assert_eq!(100 * s - rebase(base, 100 * s, fed, false), 48 * s);
        // Nothing fed yet: the base as it was.
        assert_eq!(rebase(base, 0, None, true), base);
    }

    /// A live window whose stream moves from one key to another: 3 segments under the first, then 2
    /// under the second.
    fn two_key_window() -> StreamPlaylist {
        let (pr, _) = object_b64();
        let mut t = live_playlist(100, 3);
        t.push_str(&keys(&pr, "next"));
        t.push_str("#EXTINF:16.0,\nseg103.mp4\n#EXTINF:16.0,\nseg104.mp4\n");
        parse_stream(&t, "https://h/p.m3u8").unwrap()
    }

    /// A key of a live stream that was licensed, and whose licence runs out at `expires`.
    fn held(key: &StreamKey, expires: Instant) -> LiveKey {
        LiveKey { uri: key.uri.clone(), expires: Some(expires), renewal: Default::default() }
    }

    /// The streamer renews a key's licence the margin before it runs out, while the playlist names the
    /// key: not one it no longer names, nor one never licensed or run out (those are licensed afresh as
    /// their next segment comes), and after a renewal that failed, once its next try is due.
    #[test]
    fn a_live_streams_keys_are_renewed_while_it_names_them_before_their_licences_run_out() {
        let pl = two_key_window();
        assert_eq!(pl.keys.len(), 2);
        let (first, second) = (&pl.keys[0], &pl.keys[1]);
        let now = Instant::now();
        let margin = Duration::from_secs(90);
        let secs = Duration::from_secs;
        let uris = |keys: Vec<&StreamKey>| keys.into_iter().map(|k| k.uri.clone()).collect::<Vec<_>>();
        // The first runs out within the margin, the second does not.
        let both = [held(first, now + secs(60)), held(second, now + secs(600))];
        assert_eq!(uris(keys_to_renew(&pl, &both, now, margin)), [first.uri.clone()]);
        // Neither within the margin yet.
        let fresh = [held(first, now + secs(100)), held(second, now + secs(600))];
        assert!(keys_to_renew(&pl, &fresh, now, margin).is_empty());
        // Run out, or never licensed: licensed afresh as their next segment comes, not renewed.
        let spent = [held(first, now - secs(1))];
        assert!(keys_to_renew(&pl, &spent, now, margin).is_empty());
        // A key the stream moved away from (the window no longer names it) is left to run out.
        let gone = parse_stream(&live_playlist(200, 3).replace("a49728e5", "later"), "https://h/p.m3u8").unwrap();
        assert!(keys_to_renew(&gone, &both, now, margin).is_empty());
        // A renewal failed a second ago: tried again half a second after it, so now; one that failed
        // just now waits for its next try.
        let mut failed = held(first, now + secs(60));
        failed.renewal.answered(false, now - secs(1));
        assert_eq!(keys_to_renew(&pl, std::slice::from_ref(&failed), now, margin).len(), 1);
        failed.renewal.answered(false, now);
        assert!(keys_to_renew(&pl, std::slice::from_ref(&failed), now, margin).is_empty());
    }

    /// The streamer licenses a key before its next segment when it holds no licence of it that has
    /// not run out: a key the stream moves on to, and one it comes back to after its licence ran out.
    #[test]
    fn a_live_stream_licenses_a_new_key_and_afresh_one_whose_licence_ran_out() {
        let pl = two_key_window();
        let (first, second) = (&pl.keys[0], &pl.keys[1]);
        let now = Instant::now();
        let secs = Duration::from_secs;
        let good = [held(first, now + secs(600))];
        assert!(!needs_licence(first, &good, now), "a licence still good");
        assert!(needs_licence(second, &good, now), "a key the stream moved on to");
        let spent = [held(first, now - secs(1)), held(second, now)];
        assert!(needs_licence(first, &spent, now), "a key whose licence ran out");
        assert!(needs_licence(second, &spent, now), "one that runs out right now");
    }

    /// At each reading of its playlist the streamer renews in place each key the stream names whose
    /// licence comes within the margin of its end (both, when both do), and hands the fresh licences
    /// on to be kept; the next reading then has nothing to renew. A renewal that fails leaves the
    /// key's licence as it is and waits for its next try (not the very next reading), and the
    /// station plays on. A sign-in Apple refuses comes back at once as the error, and nothing more
    /// is tried.
    #[test]
    fn each_reading_renews_the_live_keys_due_and_a_refused_sign_in_stops_it() {
        use std::cell::RefCell;
        let pl = two_key_window();
        let (first, second) = (&pl.keys[0], &pl.keys[1]);
        let now = Instant::now();
        let secs = Duration::from_secs;
        let margin = secs(90);
        let asked = RefCell::new(Vec::<String>::new());
        // A stand-in licence is when it runs out.
        let answer = |result: fn() -> Result<Instant>| {
            let asked = &asked;
            move |key: &StreamKey| -> Result<Instant> {
                asked.borrow_mut().push(key.uri.clone());
                result()
            }
        };
        let fresh: fn() -> Result<Instant> = || Ok(Instant::now() + Duration::from_secs(900));
        let fails: fn() -> Result<Instant> = || Err(anyhow!("no route to host"));
        let refused: fn() -> Result<Instant> = || Err(anyhow!("license: HTTP 403").context(crate::fatal::Fatal::TokenRefused { status: 403 }));

        // The first key runs out within the margin, the second does not: the first is renewed.
        let mut keys = vec![held(first, now + secs(60)), held(second, now + secs(600))];
        let got = renew_keys(&pl, &mut keys, margin, answer(fresh), |l| Some(*l)).unwrap();
        assert_eq!(got.len(), 1, "its fresh licence, to be kept");
        assert_eq!(*asked.borrow(), [first.uri.clone()]);
        assert!(keys[0].expires.is_some_and(|e| e > now + secs(800)), "it now runs out with the fresh licence");
        // The next reading: nothing is due.
        let got = renew_keys(&pl, &mut keys, margin, answer(fresh), |l| Some(*l)).unwrap();
        assert!(got.is_empty());
        assert_eq!(asked.borrow().len(), 1);

        // Both keys run out within the margin: both are renewed at the one reading, each with a fresh
        // licence of its own.
        asked.borrow_mut().clear();
        let mut keys = vec![held(first, now + secs(60)), held(second, now + secs(30))];
        let got = renew_keys(&pl, &mut keys, margin, answer(fresh), |l| Some(*l)).unwrap();
        assert_eq!(got.len(), 2, "two fresh licences, to be kept");
        assert!(got.iter().all(|l| *l > now + secs(800)));
        assert_eq!(*asked.borrow(), [first.uri.clone(), second.uri.clone()], "each key asked for once");
        assert!(keys[0].expires.is_some_and(|e| e > now + secs(800)), "the first now runs out with its fresh licence");
        assert!(keys[1].expires.is_some_and(|e| e > now + secs(800)), "and so does the second");

        // A renewal that fails: the station plays on with the licence it has, and the very next
        // reading does not try again (its next try is half a second on).
        asked.borrow_mut().clear();
        let mut keys = vec![held(first, now + secs(60))];
        let got = renew_keys(&pl, &mut keys, margin, answer(fails), |l| Some(*l)).unwrap();
        assert!(got.is_empty());
        assert_eq!(keys[0].expires, Some(now + secs(60)), "its licence as it was");
        let got = renew_keys(&pl, &mut keys, margin, answer(fresh), |l| Some(*l)).unwrap();
        assert!(got.is_empty(), "not tried again before its next try");
        assert_eq!(asked.borrow().len(), 1);

        // A sign-in Apple refuses: the error, at once, and the other key due is not tried.
        asked.borrow_mut().clear();
        let mut keys = vec![held(first, now + secs(60)), held(second, now + secs(60))];
        let e = renew_keys(&pl, &mut keys, margin, answer(refused), |l| Some(*l)).unwrap_err();
        assert_eq!(crate::fatal::fatal_of(&e), Some(&crate::fatal::Fatal::TokenRefused { status: 403 }));
        assert_eq!(asked.borrow().len(), 1, "nothing more tried");
    }

    #[test]
    fn an_episode_is_a_finished_playlist_of_segment_files_and_seeks_like_a_song() {
        let (pr, _) = object_b64();
        let mut t = format!("#EXTM3U\n#EXT-X-TARGETDURATION:16\n#EXT-X-VERSION:7\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n{}#EXT-X-MAP:URI=\"ep/init.mp4\"\n", keys(&pr, "show_ep22"));
        for i in 0..4 {
            t.push_str(&format!("#EXTINF:{},\n#EXT-X-BITRATE:67\nep/{i}.m4s\n", if i == 3 { "0.201" } else { "16.000" }));
        }
        t.push_str("#EXT-X-ENDLIST\n");
        let pl = parse_stream(&t, "https://radio.test.apple.com/vod/ep/prog.m3u8").unwrap();
        assert!(pl.ended);
        let mp = media_playlist(&pl, &pl.inits[0]);
        assert_eq!(mp.file, "https://radio.test.apple.com/vod/ep/ep/init.mp4");
        assert_eq!(mp.urls.len(), 4);
        assert_eq!(mp.urls[3], "https://radio.test.apple.com/vod/ep/ep/3.m4s");
        assert!((mp.duration() - 48.201).abs() < 1e-9);
        assert_eq!(mp.segment_at(20.0), 1);
        assert_eq!(mp.init, Segment { duration: 0.0, offset: 0, len: 0 }, "the whole init file");
    }

    #[test]
    fn byte_ranges_key_runs_and_streams_that_cannot_play_here() {
        let (pr, _) = object_b64();
        // Byte ranges, an init range, a clear run, a key change.
        let t = format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:10\n#EXT-X-MAP:URI=\"f.mp4\",BYTERANGE=\"100@0\"\n#EXTINF:10,\n#EXT-X-BYTERANGE:500@100\nf.mp4\n\
             #EXTINF:10,\n#EXT-X-BYTERANGE:400\nf.mp4\n#EXT-X-KEY:METHOD=NONE\n#EXTINF:10,\n#EXT-X-BYTERANGE:300@1000\nf.mp4\n{}#EXTINF:10,\nnext.mp4\n#EXT-X-ENDLIST\n",
            keys(&pr, "second")
        );
        let pl = parse_stream(&t, "https://h/a/p.m3u8").unwrap();
        assert_eq!(pl.inits[0].range, Some((0, 100)));
        assert_eq!(pl.segments[0].part.range, Some((100, 500)));
        assert_eq!(pl.segments[1].part.range, Some((600, 400)), "a range right after the previous one");
        assert_eq!(pl.segments[2].key, None, "clear");
        assert_eq!(pl.segments[3].key, Some(0));
        let mp = media_playlist(&pl, &pl.inits[0]);
        assert_eq!((mp.segments[0].offset, mp.segments[0].len), (100, 500));

        // FairPlay and Widevine only.
        let fp = "#EXTM3U\n#EXT-X-TARGETDURATION:10\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n#EXT-X-MAP:URI=\"i.mp4\"\n#EXTINF:10,\ns.mp4\n";
        assert!(parse_stream(fp, "https://h/p.m3u8").unwrap_err().to_string().contains("FairPlay and Widevine only"));
        let aes = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"https://k\"\n#EXT-X-MAP:URI=\"i.mp4\"\n#EXTINF:10,\ns.mp4\n";
        assert!(parse_stream(aes, "https://h/p.m3u8").unwrap_err().to_string().contains("AES-128"));
        assert!(parse_stream("#EXTM3U\n#EXT-X-ENDLIST\n", "https://h/p.m3u8").is_err());
        assert!(parse_stream(MASTER, "https://h/p.m3u8").is_err(), "a master playlist");
        let no_map = format!("#EXTM3U\n{}#EXTINF:10,\ns.mp4\n", keys(&pr, "x"));
        assert!(parse_stream(&no_map, "https://h/p.m3u8").is_err());
    }

    #[test]
    fn the_playready_object_is_taken_as_it_is_or_wrapped_from_a_bare_header() {
        let (b64, pro) = object_b64();
        assert_eq!(playready_object(&format!("data:text/plain;charset=UTF-16;base64,{b64}")).unwrap(), pro);
        let bare: Vec<u8> = "<WRMHEADER/>".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let wrapped = playready_object(&format!("data:;base64,{}", B64.encode(&bare))).unwrap();
        assert_eq!(u32::from_le_bytes(wrapped[0..4].try_into().unwrap()) as usize, wrapped.len());
        assert_eq!(&wrapped[10..], &bare[..]);
        assert!(playready_object("data:;base64,AAAA").is_err());
        assert!(playready_object("skd://x").is_err());
        assert!(playready_object("data:;base64,%%%").is_err());
    }

    #[test]
    fn budget_a_four_hour_episode_and_a_long_live_window_parse_quickly() {
        // Largest plausible input: a four-hour episode (900 segments of 16 s) and a live
        // window of an hour (225 segments), each read like Apple serves them.
        let (pr, _) = object_b64();
        let mut ep = format!("#EXTM3U\n#EXT-X-TARGETDURATION:16\n#EXT-X-PLAYLIST-TYPE:VOD\n{}#EXT-X-MAP:URI=\"init.mp4\"\n", keys(&pr, "long"));
        for i in 0..900 {
            ep.push_str(&format!("#EXTINF:16.000,\n#EXT-X-BITRATE:67\n{i}.m4s\n"));
        }
        ep.push_str("#EXT-X-ENDLIST\n");
        let live = live_playlist(9_000_000, 225);
        let t = Instant::now();
        let a = parse_stream(&ep, "https://h/p.m3u8").unwrap();
        let b = parse_stream(&live, "https://h/p.m3u8").unwrap();
        let took = t.elapsed();
        assert_eq!((a.segments.len(), b.segments.len()), (900, 225));
        assert!(took < Duration::from_millis(250), "{took:?}");
    }


    /// What a radio call did in a test: how many times it was made, and whether a fresh developer
    /// token was loaded.
    fn calls<T>(call: impl FnOnce(&mut dyn FnMut() -> Result<T>, &mut dyn FnMut() -> bool) -> Result<T>, answers: Vec<Result<T>>, loads: bool) -> (Result<T>, usize, usize) {
        let (mut made, mut loaded) = (0, 0);
        let mut answers = answers.into_iter();
        let r = call(
            &mut || {
                made += 1;
                answers.next().expect("asked no more than it was told")
            },
            &mut || {
                loaded += 1;
                loads
            },
        );
        (r, made, loaded)
    }

    fn stream() -> RadioStream {
        RadioStream { station_id: "ra.1578046585".into(), url: "https://h.apple.com/p.m3u8".into(), key_server: "https://k.apple.com/".into(), live: true }
    }

    /// A station's stream lookup that Apple answers 401 (the developer token expired in an engine
    /// that ran for days) is made once more with a fresh one, for either of its two requests, and
    /// only a 401 after that, or a 403, is a refused sign-in. Any other failure is about the station,
    /// with nothing loaded.
    #[test]
    fn a_radio_stream_lookup_refused_with_401_is_made_once_more_with_a_fresh_developer_token() {
        let look = |lookup: &mut dyn FnMut() -> Result<RadioStream>, refresh: &mut dyn FnMut() -> bool| look_up(lookup, refresh);
        for refused in ["GET /v1/catalog/us/stations/ra.1578046585: HTTP 401: ", "GET /v1/play/assets: HTTP 401: "] {
            let (r, made, loaded) = calls(look, vec![Err(anyhow!("{refused}")), Ok(stream())], true);
            assert_eq!((r.unwrap().station_id, made, loaded), ("ra.1578046585".to_string(), 2, 1), "{refused}");
            let (r, made, loaded) = calls(look, vec![Err(anyhow!("{refused}")), Err(anyhow!("{refused}"))], true);
            assert_eq!((fatal_of(&r.unwrap_err()).cloned(), made, loaded), (Some(crate::fatal::Fatal::TokenRefused { status: 401 }), 2, 1), "{refused}");
        }
        let (r, made, loaded) = calls(look, vec![Err(anyhow!("GET /v1/play/assets: HTTP 403: "))], true);
        assert_eq!((fatal_of(&r.unwrap_err()).cloned(), made, loaded), (Some(crate::fatal::Fatal::TokenRefused { status: 403 }), 1, 0));
        for other in ["Apple Music has no such station", "GET /v1/play/assets: HTTP 500: busy", "this station plays songs, not a stream"] {
            let (r, made, loaded) = calls(look, vec![Err(anyhow!("{other}"))], true);
            assert_eq!((fatal_of(&r.unwrap_err()).cloned(), made, loaded), (None, 1, 0), "{other}");
        }
    }

    /// A radio stream's key server that answers 401 is asked once more with a fresh developer token:
    /// the first licence of a station or an episode, an episode's renewals and a live station's keys'
    /// alike, so a live station does not stop once the token the engine started with expires. Only a
    /// 401 after that, or a 403, is a refused sign-in, which ends the engine (`renew_keys`).
    #[test]
    fn a_radio_license_refused_with_401_is_asked_once_more_with_a_fresh_developer_token() {
        let license = |post: &mut dyn FnMut() -> Result<Vec<u8>>, refresh: &mut dyn FnMut() -> bool| license_key(post, refresh);
        for refused in ["radio license HTTP 401: <html>", "radio license HTTP 401: Apple Music refused it (status -1)"] {
            let (r, made, loaded) = calls(license, vec![Err(anyhow!("{refused}")), Ok(vec![7])], true);
            assert_eq!((r.unwrap(), made, loaded), (vec![7], 2, 1), "{refused}");
            let (r, made, loaded) = calls(license, vec![Err(anyhow!("{refused}"))], false);
            assert_eq!((fatal_of(&r.unwrap_err()).cloned(), made, loaded), (Some(crate::fatal::Fatal::TokenRefused { status: 401 }), 1, 1), "none to load: {refused}");
        }
        for other in ["Apple Music is playing on too many devices right now", "radio license HTTP 500: busy", "radio license: the license is not base64"] {
            let (r, made, loaded) = calls(license, vec![Err(anyhow!("{other}"))], true);
            assert_eq!((fatal_of(&r.unwrap_err()).cloned(), made, loaded), (None, 1, 0), "{other}");
        }
        // A live station's key whose renewal Apple refuses for good ends the engine with the cause.
        let refused = anyhow!("radio license HTTP 403: Apple Music refused it (status -1)");
        let e = license_key(|| Err(anyhow!("{refused}")), || true).unwrap_err();
        assert_eq!(fatal_of(&e), Some(&crate::fatal::Fatal::TokenRefused { status: 403 }));
    }
}
