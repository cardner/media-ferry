//! HTTP for feeds and episodes: `http`/`https` only, redirects followed by
//! hand (a permanent move is worth saving), and errors that never show an
//! address, because a private feed's address is its password.

use std::time::Duration;

/// Names no person or computer.
pub const USER_AGENT: &str = concat!("MediaFerry/", env!("CARGO_PKG_VERSION"));
const MAX_REDIRECTS: usize = 10;

/// `https://example.com/…`: enough to recognise, without the parts that can
/// hold a secret (a user, the path, the query).
pub fn mask(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => format!("{}://{}/…", u.scheme(), u.host_str().unwrap_or("?")),
        Err(_) => "that address".into(),
    }
}

/// What someone typed or pasted, as a web address. Takes the podcast apps'
/// own schemes (`feed:`, `itpc:`, `pcast:`, `podcast:`) and a bare host.
pub fn clean_url(input: &str) -> Result<String, String> {
    let mut text = input.trim().to_string();
    let lower = text.to_ascii_lowercase();
    for scheme in ["feed:", "itpc:", "pcast:", "podcast:"] {
        if lower.starts_with(scheme) {
            let rest = text[scheme.len()..].trim_start_matches('/').to_string();
            text = rest;
            break;
        }
    }
    let lower = text.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        if text.contains("://") {
            return Err("the address must start with http:// or https://".into());
        }
        text = format!("https://{text}");
    }
    let url = url::Url::parse(&text).map_err(|_| "that is not a web address")?;
    // "history" alone parses as a host; a real one has a dot or is local
    let host = url.host_str().unwrap_or("");
    if !(host.contains('.') || host.contains(':') || host == "localhost") {
        return Err("that is not a web address".into());
    }
    Ok(url.into())
}

/// Two addresses for one feed: `http` or `https`, with or without a trailing
/// slash.
pub fn same_key(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.trim_end_matches('/').to_string()
}

pub struct Got {
    pub response: ureq::Response,
    /// Where the feed lives now, when every hop there was permanent.
    pub moved_to: Option<String>,
}

fn describe(err: &ureq::Transport) -> String {
    use ureq::ErrorKind::*;
    match err.kind() {
        Dns => "could not find the server (are you online?)".into(),
        ConnectionFailed => "could not connect".into(),
        Io => "the connection dropped or timed out".into(),
        kind => kind.to_string(),
    }
}

/// GETs `url`. `total` limits the whole exchange; without it only a stall
/// (30 s with nothing arriving) ends it, as an episode can take long.
/// 304 and 416 come back as responses; other failures as a message.
pub fn get(url: &str, headers: &[(&str, &str)], total: Option<Duration>) -> Result<Got, String> {
    let mut agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(30))
        .timeout_write(Duration::from_secs(30));
    if let Some(total) = total {
        agent = agent.timeout(total);
    }
    let agent = agent.build();
    let mut at = url::Url::parse(url).map_err(|_| "that is not a web address")?;
    let origin = at.origin();
    let mut permanent = true;
    let mut moved_to = None;
    for _ in 0..=MAX_REDIRECTS {
        if !matches!(at.scheme(), "http" | "https") {
            return Err("it leads to something that is not a web address".into());
        }
        let mut req = agent
            .get(at.as_str())
            .set("User-Agent", USER_AGENT)
            .set("Accept-Encoding", "identity");
        for (k, v) in headers {
            // a key is for the server it was meant for, not where that leads
            if at.origin() == origin || !k.contains("Auth") {
                req = req.set(k, v);
            }
        }
        let response = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::Status(416, r)) => r,
            Err(ureq::Error::Status(code, _)) => {
                return Err(match code {
                    401 | 403 => format!("the server refused (HTTP {code})"),
                    404 | 410 => format!("it is no longer there (HTTP {code})"),
                    429 => "the server asks to try again later (HTTP 429)".into(),
                    _ => format!("HTTP {code}"),
                })
            }
            Err(ureq::Error::Transport(t)) => return Err(describe(&t)),
        };
        let status = response.status();
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Ok(Got { response, moved_to });
        }
        let to = response
            .header("Location")
            .and_then(|l| at.join(l).ok())
            .ok_or("the server sent a broken redirect")?;
        permanent &= matches!(status, 301 | 308);
        if permanent {
            moved_to = Some(to.to_string());
        }
        at = to;
    }
    Err("too many redirects".into())
}

#[cfg(test)]
mod tests {
    use super::super::testserver::{response, serve};
    use super::*;

    #[test]
    fn cleans_what_people_paste() {
        assert_eq!(
            clean_url(" example.com/rss ").unwrap(),
            "https://example.com/rss"
        );
        assert_eq!(
            clean_url("feed://example.com/rss").unwrap(),
            "https://example.com/rss"
        );
        assert_eq!(
            clean_url("feed:https://a.org/x").unwrap(),
            "https://a.org/x"
        );
        assert_eq!(clean_url("HTTP://a.org/x").unwrap(), "http://a.org/x");
        assert!(clean_url("file:///etc/passwd").is_err());
        assert!(clean_url("history").is_err());
        assert!(clean_url("").is_err());
    }

    #[test]
    fn a_secret_never_shows() {
        let m = mask("https://me:pw@example.com/feed/s3cret?auth=t0ken");
        assert_eq!(m, "https://example.com/…");
        let err = get("http://127.0.0.1:1/s3cret?auth=t0ken", &[], None)
            .err()
            .unwrap();
        assert!(!err.contains("s3cret") && !err.contains("t0ken"), "{err}");
    }

    #[test]
    fn a_key_stays_with_its_own_server() {
        let (other, seen) = serve(|_, _| response("200 OK", &[], b""));
        let (base, _) = serve(move |_, _| response("302 Found", &[("Location", &other)], b""));
        let headers = [("X-Auth-Key", "k3y"), ("If-None-Match", "tag")];
        get(&base, &headers, None).unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(
            !seen[0].contains("k3y") && seen[0].contains("tag"),
            "{}",
            seen[0]
        );
    }

    #[test]
    fn only_a_permanent_move_is_remembered() {
        let (base, _) = serve(|path, _| match path {
            "/moved" => response("301 Moved", &[("Location", "/new")], b""),
            "/new" => response("200 OK", &[], b"hi"),
            "/tmp" => response("302 Found", &[("Location", "/moved")], b""),
            "/half" => response("301 Moved", &[("Location", "/tmp")], b""),
            "/out" => response("302 Found", &[("Location", "file:///etc/passwd")], b""),
            "/loop" => response("302 Found", &[("Location", "/loop")], b""),
            _ => response("404 Not Found", &[], b""),
        });
        let moved = |p: &str| get(&format!("{base}{p}"), &[], None).unwrap().moved_to;
        assert_eq!(moved("/moved"), Some(format!("{base}/new")));
        assert_eq!(moved("/tmp"), None);
        assert_eq!(moved("/half"), Some(format!("{base}/tmp")));
        for bad in ["/out", "/loop", "/gone"] {
            assert!(get(&format!("{base}{bad}"), &[], None).is_err(), "{bad}");
        }
    }
}
