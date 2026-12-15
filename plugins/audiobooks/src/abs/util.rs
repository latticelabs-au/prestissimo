//! Small helpers: the server address, URL encoding, and the expiry time inside a token.

use super::error::AbsError;

/// The server address in the form every URL is built from: `scheme://host[:port][/base path]`,
/// with no trailing slash. An address without a scheme gets `https://`: plain `http://` must be
/// asked for, so a password is never sent unencrypted by accident.
pub fn normalize_server(input: &str) -> Result<String, AbsError> {
    let s = input.trim();
    if s.is_empty() {
        return Err(AbsError::BadAddress("no server address was given".into()));
    }
    let (scheme, rest) = match s.split_once("://") {
        Some((scheme, rest)) => (scheme.to_ascii_lowercase(), rest),
        None => ("https".to_string(), s),
    };
    if scheme != "https" && scheme != "http" {
        return Err(AbsError::BadAddress(format!("it must start with https:// or http://, not {scheme}://")));
    }
    let rest = rest.trim_end_matches('/');
    if rest.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(AbsError::BadAddress("it has spaces in it".into()));
    }
    if rest.contains(['?', '#', '@']) {
        return Err(AbsError::BadAddress("it must be just the server's address, with no ?, # or @ in it".into()));
    }
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() || host.starts_with(':') {
        return Err(AbsError::BadAddress("it has no host name".into()));
    }
    Ok(format!("{scheme}://{rest}"))
}

/// Percent-encodes one path segment or query value: everything but `A-Z a-z 0-9 - . _ ~`.
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The `iat` (issued at) and `exp` (expires) claims of a JSON Web Token, in seconds since 1970,
/// read without checking the signature: only to know when to renew. `None` for a claim that is
/// missing or a token that is not a JWT.
pub fn jwt_times(token: &str) -> (Option<u64>, Option<u64>) {
    let claims = (|| {
        let mut parts = token.split('.');
        let (_, payload, _) = (parts.next()?, parts.next()?, parts.next()?);
        serde_json::from_slice::<serde_json::Value>(&base64url_decode(payload)?).ok()
    })();
    let Some(claims) = claims else { return (None, None) };
    let secs = |name: &str| {
        let v = claims.get(name)?;
        v.as_u64().or_else(|| v.as_f64().filter(|v| *v >= 0.0).map(|v| v as u64))
    };
    (secs("iat"), secs("exp"))
}

/// The `exp` claim of a JSON Web Token (see [`jwt_times`]).
pub fn jwt_expiry(token: &str) -> Option<u64> {
    jwt_times(token).1
}

/// Decodes base64url, with or without padding.
fn base64url_decode(s: &str) -> Option<Vec<u8>> {
    fn value(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        } as u32)
    }
    let s = s.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in s {
        acc = (acc << 6) | value(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// The first `max` characters of `s`, on one line.
pub fn clip(s: &str, max: usize) -> String {
    let one_line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        one_line
    } else {
        let mut cut: String = one_line.chars().take(max).collect();
        cut.push_str("...");
        cut
    }
}

/// Seconds since 1970, now.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_addresses_are_normalized_and_bad_ones_refused() {
        assert_eq!(normalize_server("https://abs.example.com/").unwrap(), "https://abs.example.com");
        assert_eq!(normalize_server("  abs.example.com ").unwrap(), "https://abs.example.com");
        assert_eq!(normalize_server("HTTP://192.168.1.10:13378").unwrap(), "http://192.168.1.10:13378");
        assert_eq!(normalize_server("https://example.com/audiobookshelf//").unwrap(), "https://example.com/audiobookshelf");
        for bad in ["", "   ", "ftp://x", "https://", "https://:80", "https://a b", "https://x/?q=1", "https://u:p@x", "https://x/#y"] {
            assert!(matches!(normalize_server(bad), Err(AbsError::BadAddress(_))), "{bad:?} is refused");
        }
    }

    #[test]
    fn encoding_keeps_unreserved_characters_only() {
        assert_eq!(encode("li_8a1b-c.d~e"), "li_8a1b-c.d~e");
        assert_eq!(encode("a b/c?d&e=f"), "a%20b%2Fc%3Fd%26e%3Df");
        assert_eq!(encode("é"), "%C3%A9");
    }

    #[test]
    fn the_expiry_is_read_from_a_jwt() {
        // {"alg":"HS256","typ":"JWT"} . {"userId":"u1","type":"access","exp":1999999999} . sig
        let token = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJ1c2VySWQiOiJ1MSIsInR5cGUiOiJhY2Nlc3MiLCJleHAiOjE5OTk5OTk5OTl9.c2ln";
        assert_eq!(jwt_expiry(token), Some(1_999_999_999));
        assert_eq!(jwt_expiry("not-a-token"), None);
        assert_eq!(jwt_expiry("a.!!!.c"), None);
        // No exp claim: {"userId":"u1"}
        assert_eq!(jwt_expiry("eyJhbGciOiJIUzI1NiJ9.eyJ1c2VySWQiOiJ1MSJ9.c2ln"), None);
        // {"iat":1000,"exp":4600}
        assert_eq!(jwt_times("eyJhbGciOiJIUzI1NiJ9.eyJpYXQiOjEwMDAsImV4cCI6NDYwMH0.c2ln"), (Some(1000), Some(4600)));
    }

    #[test]
    fn clip_keeps_one_short_line() {
        assert_eq!(clip("Not\n Found", 50), "Not Found");
        assert_eq!(clip("abcdef", 3), "abc...");
    }
}
