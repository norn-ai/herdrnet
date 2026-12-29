//! Keep the journal's short labels consistent with the integration hooks.
//! Only the selected label may leave the transcript reader.
use serde_json::Value;
use std::borrow::Cow;

const MAX_TITLE_CHARS: usize = 120;

pub(super) fn one_line(value: &str) -> Option<String> {
    // A command can occupy most of a transcript record. Build only its visible prefix.
    let mut chars = value
        .split_whitespace()
        .enumerate()
        .flat_map(|(i, word)| (i != 0).then_some(' ').into_iter().chain(word.chars()));
    let mut title: String = chars.by_ref().take(MAX_TITLE_CHARS).collect();
    if chars.next().is_some() {
        title.pop();
        if title.ends_with(' ') {
            title.pop();
        }
        title.push('…');
    }
    (!title.is_empty()).then_some(title)
}

fn display_path<'a>(path: &'a str, cwd: Option<&str>) -> &'a str {
    let root = cwd.unwrap_or_default().trim_end_matches('/');
    if root.is_empty() {
        return path;
    }
    path.strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(path)
}

fn first_field<'a>(
    fields: &[&str],
    cwd: Option<&str>,
    get: impl Fn(&str) -> Option<Cow<'a, str>>,
) -> Option<String> {
    for &field in fields {
        let Some(value) = get(field).filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        return one_line(match field {
            "file_path" | "notebook_path" | "path" | "TargetFile" | "File" | "AbsolutePath" => {
                display_path(&value, cwd)
            }
            _ => &value,
        });
    }
    None
}

pub(super) fn claude(name: &str, input: &Value, cwd: Option<&str>) -> Option<String> {
    if let Some(tool) = name.strip_prefix("mcp__") {
        return one_line(&tool.replacen("__", "/", 1));
    }
    if name == "AskUserQuestion" {
        return one_line(input["questions"][0]["question"].as_str()?);
    }
    first_field(
        &[
            "description",
            "command",
            "file_path",
            "notebook_path",
            "pattern",
            "url",
            "query",
            "skill",
            "path",
            "prompt",
            "message",
        ],
        cwd,
        |field| input[field].as_str().map(Cow::Borrowed),
    )
}

pub(super) fn agy(args: &Value) -> Option<String> {
    // The transcript encodes individual arguments as JSON strings. Decode once
    // before checking for blank fields or comparing a path with its working directory.
    let argument = |field: &str| {
        let raw = args[field].as_str()?;
        let decoded = serde_json::from_str::<String>(raw);
        Some(decoded.map(Cow::Owned).unwrap_or(Cow::Borrowed(raw)))
    };
    first_field(
        &[
            "toolSummary",
            "CommandLine",
            "TargetFile",
            "File",
            "AbsolutePath",
            "Url",
            "Query",
        ],
        argument("Cwd").as_deref(),
        argument,
    )
}
