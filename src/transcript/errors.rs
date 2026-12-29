//! Only the service diagnostic belongs in a checkpoint or public event.
//! Keep native error details, model input and tool payloads out of both.
use super::*;
use regex::Regex;
use std::sync::LazyLock;

// Accept a DNS name, IPv4 or bracketed IPv6, with an optional numeric
// port. Any ambiguity discards the entire non-whitespace token.
fn valid_host_port(value: &str) -> bool {
    let host = if value.ends_with(']') {
        value
    } else if let Some((host, port)) = value.rsplit_once(':') {
        if !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().is_err() {
            return false;
        }
        host
    } else {
        value
    };
    if let Some(ip) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return ip.parse::<std::net::Ipv6Addr>().is_ok();
    }
    let host = host.strip_suffix('.').unwrap_or(host);
    host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn diagnostic(text: &str, category: Option<&str>) -> Option<Value> {
    const LIMIT: usize = 500;
    // Never scan an unbounded diagnostic. A quoted value, header or URL
    // authority can end at this artificial boundary, before its delimiter.
    let end = text
        .char_indices()
        .nth(LIMIT)
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let truncated = end < text.len();
    let text = &text[..end];
    if text.trim().is_empty() {
        return None;
    }
    static URL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)[a-z][a-z0-9+.-]*://\S*"#).expect("valid URL pattern"));
    static HOME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)([/\\](?:home|users)[/\\])[^/\\\r\n"']+"#).expect("valid home pattern")
    });
    // Mask the entire line for a credential-like header. Cookie lists,
    // quoted values and arbitrary authorization schemes can contain spaces.
    static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"(?i)([\w.-]*(?:cookie|auth|key|token|secret|passw(?:or)?d|signature|credential|session|csrf|jwt|bearer)"#,
            r#"[\w.-]*["']?[ \t]*[:=][ \t]*|\b(?:bearer|basic)[ \t]+)[^\r\n]*"#,
        )).expect("valid credential pattern")
    });
    let urls = URL.replace_all(text, |c: &regex::Captures<'_>| {
        let url = c.get(0).unwrap();
        let (scheme, rest) = url.as_str().split_once("://").unwrap();
        let authority = rest.split(['/', '?', '#']).next().unwrap();
        // The cut can hide an @ and turn a credential into an apparent host.
        if truncated && url.end() == text.len() && authority == rest {
            return "[redacted]".to_owned();
        }
        let host = authority.rsplit('@').next().unwrap();
        if !valid_host_port(host) {
            return "[redacted]".to_owned();
        }
        let suffix = if authority == rest { "" } else { "…" };
        format!("{scheme}://{host}{suffix}")
    });
    let homes = HOME.replace_all(&urls, "${1}[redacted]");
    let clean = CREDENTIAL.replace_all(&homes, "${1}[redacted]");
    let category = category
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 80
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        })
        .unwrap_or("unknown");
    let mut chars = clean.trim().chars();
    let mut message: String = chars.by_ref().take(LIMIT).collect();
    if truncated || chars.next().is_some() {
        if message.chars().count() == LIMIT {
            message.pop();
        }
        message.push('…');
    }
    Some(json!({"message":message,"category":category}))
}

pub(super) fn codex(error: &Value) -> Option<Value> {
    // Codex serializes unit variants as strings and data variants as a single tagged object.
    let info = &error["codex_error_info"];
    let category = match info.as_object() {
        Some(tags) if tags.len() == 1 => tags.keys().next().map(String::as_str),
        _ => info.as_str(),
    };
    diagnostic(error["message"].as_str()?, category)
}

pub(super) fn claude(row: &Value) -> Option<Value> {
    let msg = &row["message"];
    if row["type"] != "assistant"
        || row["entrypoint"] != "cli"
        || row["madeBy"] != "model"
        || row["isApiErrorMessage"] != true
        || msg["model"] != "<synthetic>"
        || msg["type"] != "message"
        || msg["role"] != "assistant"
    {
        return None;
    }
    let [block] = msg["content"].as_array()?.as_slice() else {
        return None;
    };
    if block["type"] != "text" {
        return None;
    }
    diagnostic(block["text"].as_str()?, row["error"].as_str())
}

pub(super) fn agy(row: &Value) -> Option<Value> {
    match (
        row["source"].as_str()?,
        row["type"].as_str()?,
        row["status"].as_str()?,
    ) {
        ("MODEL", "PLANNER_RESPONSE" | "GENERIC", "ERROR")
        | ("SYSTEM", "ERROR_MESSAGE", "DONE") => {}
        _ => return None,
    }
    let text = row["error"].as_str()?;
    let code = row["error_code"].as_i64().map(|code| code.to_string());
    diagnostic(text, code.as_deref())
}

#[cfg(test)]
mod turn_errors {
    use super::*;
    #[test]
    fn keep_only_url_origins_and_mask_invalid_hosts() {
        for (source, expected) in [
            (
                "https://hidden:pw@demo.invalid:443/api",
                "https://demo.invalid:443…",
            ),
            (
                "访问https://demo.invalid/a?token='HIDDEN'，失败",
                "访问https://demo.invalid…",
            ),
            ("http://[::1]:80/path", "http://[::1]:80…"),
            ("https://hidden:pw@/path", "[redacted]"),
            ("http://hidden:badport/path", "[redacted]"),
            ("https://invalid%40secret?no", "[redacted]"),
            ("/home/hidden/project", "/home/[redacted]/project"),
            ("Cookie: session=hidden", "Cookie: [redacted]"),
            (
                "https://example.org/api?filter=(hidden)&id=hidden",
                "https://example.org…",
            ),
            (
                "https://example.org/api?key=hidden#hidden",
                "https://example.org…",
            ),
        ] {
            assert_eq!(diagnostic(source, None).unwrap()["message"], expected);
        }
    }
    #[test]
    fn remove_headers_queries_and_home_names() {
        for line in [
            "Cookie: sid=hidden; second=hidden",
            "Set-Cookie: sid=hidden; Secure",
            "X-Session-Credential: hidden",
            "X-Auth-Signature: hidden",
            "X-Access-Key-Id: hidden",
            "/data/home/hidden/log",
            "/Users/hidden/file",
            r"C:\Users\hidden\logs",
            "https://hidden:pw@example.org/path?anything=hidden&other=hidden#hidden",
        ] {
            let message = diagnostic(line, None).unwrap();
            assert!(!message.to_string().contains("hidden"), "{line}");
            if line.starts_with("https") {
                assert_eq!(message["message"], "https://example.org…");
            }
        }
    }
    #[test]
    fn bound_before_filtering_even_when_the_cut_splits_a_secret() {
        for prefix in [
            "Cookie: s=hidden",
            "password=\"hidden",
            "https://hidden",
            "https://example.org/path?q=hidden",
            "Authorization: Bearer hidden",
        ] {
            let text = format!("{prefix}{}@example.org\" AFTER", "a".repeat(1_000_000));
            let diagnostic = diagnostic(&text, None).unwrap();
            let msg = diagnostic["message"].as_str().unwrap();
            assert!(
                msg.ends_with('…')
                    && msg.chars().count() <= 500
                    && !msg.contains("hidden")
                    && !msg.contains("AFTER"),
                "{prefix}"
            );
        }
    }
}
