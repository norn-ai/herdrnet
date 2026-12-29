//! Only the service diagnostic belongs in a checkpoint or public event.
//! Keep native error details, model input and tool payloads out of both.
use super::*;
use regex::Regex;
use std::sync::LazyLock;

fn diagnostic(text: &str, category: Option<&str>) -> Option<Value> {
    static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"(?i)((?:api[_-]?key|token|secret|password|authorization)["']?\s*[:=]\s*)"#,
            r#"(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|(?:(?:bearer|basic)\s+)?[^\s,;"']+)"#,
            r"|(\b[a-z][a-z0-9+.-]*://[^\s/@:]+:)[^\s/@]+@",
        ))
        .expect("valid credential pattern")
    });
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let category = category
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 80
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        })
        .unwrap_or("unknown");
    let clean = CREDENTIAL.replace_all(text, |c: &regex::Captures<'_>| {
        if let Some(prefix) = c.get(1) {
            format!("{}[redacted]", prefix.as_str())
        } else {
            format!("{}[redacted]@", &c[2])
        }
    });
    let mut chars = clean.chars();
    let mut message: String = chars.by_ref().take(500).collect();
    if chars.next().is_some() {
        message.pop();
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

pub(super) fn agy(row: &Value) -> Option<(&str, Value)> {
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
    Some((text, diagnostic(text, code.as_deref())?))
}
