//! Making the Antigravity CLI (`agy`) trust the directory Herdr starts it in.
//!
//! Antigravity asks "Do you trust the contents of this project?" whenever it
//! starts in a directory that is not listed exactly in its `trustedWorkspaces`
//! setting; a trusted parent directory does not cover its subfolders. The
//! caller of `herdr agent start` has already chosen the directory, so Herdr
//! adds it to the setting on the command line it types into the pane.

use std::path::Path;

use serde_json::{json, Value};

const ANTIGRAVITY_LABEL: &str = "agy";
const SETTINGS_FLAG: &str = "--settings";
const TRUSTED_WORKSPACES_KEY: &str = "trustedWorkspaces";

/// Returns `argv`, the full command line of an agent launch (executable
/// first), with `dir` trusted when the agent is Antigravity.
///
/// Both `dir` as given and its canonical path (symlinks resolved) are listed,
/// because the agent's shell may report either one. If `argv` already has
/// `--settings <json>`, the paths are merged into that object's
/// `trustedWorkspaces`, keeping its other keys and existing entries and adding
/// no duplicates; if that value is not a JSON object, `argv` is returned
/// untouched. Otherwise `--settings` is appended with only `trustedWorkspaces`.
///
/// Other agents, and a launch whose directory is unknown (`dir` is `None`),
/// are returned unchanged.
pub(crate) fn trust_launch_directory(
    agent_label: &str,
    mut argv: Vec<String>,
    dir: Option<&Path>,
) -> Vec<String> {
    if agent_label != ANTIGRAVITY_LABEL {
        return argv;
    }
    let Some(dir) = dir else {
        return argv;
    };
    let paths = directory_spellings(dir);
    if paths.is_empty() {
        return argv;
    }

    match argv.iter().position(|arg| arg == SETTINGS_FLAG) {
        None => {
            argv.push(SETTINGS_FLAG.to_string());
            argv.push(json!({ TRUSTED_WORKSPACES_KEY: paths }).to_string());
        }
        Some(flag) => {
            if let Some(merged) = argv
                .get(flag + 1)
                .and_then(|value| merge_trusted_workspaces(value, &paths))
            {
                argv[flag + 1] = merged;
            }
        }
    }
    argv
}

/// The directory as given and, when it differs, its canonical path.
fn directory_spellings(dir: &Path) -> Vec<String> {
    let mut spellings = Vec::new();
    let mut add = |path: &Path| {
        if let Some(text) = path.to_str() {
            if !spellings.iter().any(|known| known == text) {
                spellings.push(text.to_string());
            }
        }
    };
    add(dir);
    if let Ok(canonical) = dir.canonicalize() {
        add(&canonical);
    }
    spellings
}

/// `settings` with `paths` added to its `trustedWorkspaces`, or `None` when
/// `settings` is not a JSON object (or `trustedWorkspaces` is not a list).
fn merge_trusted_workspaces(settings: &str, paths: &[String]) -> Option<String> {
    let mut settings: Value = serde_json::from_str(settings).ok()?;
    let object = settings.as_object_mut()?;
    let trusted = object
        .entry(TRUSTED_WORKSPACES_KEY)
        .or_insert_with(|| json!([]))
        .as_array_mut()?;
    for path in paths {
        if !trusted.iter().any(|known| known.as_str() == Some(path)) {
            trusted.push(json!(path));
        }
    }
    Some(settings.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn settings_of(argv: &[String]) -> Value {
        let flag = argv.iter().position(|arg| arg == "--settings").unwrap();
        serde_json::from_str(&argv[flag + 1]).unwrap()
    }

    /// A fresh directory and a symlink to it, so the two spellings differ.
    #[cfg(unix)]
    fn dir_with_symlink(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let base =
            std::env::temp_dir().join(format!("herdr-agent-trust-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let real = base.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        (link, real.canonicalize().unwrap())
    }

    #[test]
    fn adds_a_settings_flag_when_there_is_none() {
        let launched = trust_launch_directory(
            "agy",
            argv(&["agy", "--model", "x"]),
            Some(Path::new("/nonexistent/work")),
        );
        assert_eq!(&launched[..3], ["agy", "--model", "x"]);
        assert_eq!(launched[3], "--settings");
        assert_eq!(launched.len(), 5);
        assert_eq!(
            settings_of(&launched),
            json!({"trustedWorkspaces": ["/nonexistent/work"]})
        );
    }

    #[test]
    fn merges_into_an_existing_settings_flag_and_keeps_its_other_keys() {
        let existing = r#"{"trustedWorkspaces":["/a/b"],"toolPermission":"always-proceed"}"#;
        let launched = trust_launch_directory(
            "agy",
            argv(&["agy", "--settings", existing, "--model", "x"]),
            Some(Path::new("/nonexistent/work")),
        );
        assert_eq!(
            launched.iter().filter(|arg| *arg == "--settings").count(),
            1
        );
        assert_eq!(launched[3..], ["--model", "x"]);
        assert_eq!(
            settings_of(&launched),
            json!({"trustedWorkspaces": ["/a/b", "/nonexistent/work"], "toolPermission": "always-proceed"})
        );
    }

    #[test]
    fn adds_trusted_workspaces_to_settings_that_have_none() {
        let launched = trust_launch_directory(
            "agy",
            argv(&[
                "agy",
                "--settings",
                r#"{"toolPermission":"always-proceed"}"#,
            ]),
            Some(Path::new("/nonexistent/work")),
        );
        assert_eq!(
            settings_of(&launched),
            json!({"trustedWorkspaces": ["/nonexistent/work"], "toolPermission": "always-proceed"})
        );
    }

    #[test]
    fn does_not_duplicate_a_path_that_is_already_trusted() {
        let existing = r#"{"trustedWorkspaces":["/nonexistent/work"]}"#;
        let launched = trust_launch_directory(
            "agy",
            argv(&["agy", "--settings", existing]),
            Some(Path::new("/nonexistent/work")),
        );
        assert_eq!(
            settings_of(&launched),
            json!({"trustedWorkspaces": ["/nonexistent/work"]})
        );
    }

    #[test]
    fn leaves_arguments_alone_when_the_settings_value_is_not_a_json_object() {
        for value in [
            "[1,2]",
            "\"text\"",
            "not json",
            "{\"trustedWorkspaces\":\"/a\"}",
        ] {
            let original = argv(&["agy", "--settings", value]);
            let launched = trust_launch_directory(
                "agy",
                original.clone(),
                Some(Path::new("/nonexistent/work")),
            );
            assert_eq!(launched, original, "settings value {value:?}");
        }
        let dangling = argv(&["agy", "--settings"]);
        assert_eq!(
            trust_launch_directory(
                "agy",
                dangling.clone(),
                Some(Path::new("/nonexistent/work"))
            ),
            dangling
        );
    }

    #[cfg(unix)]
    #[test]
    fn lists_the_given_and_the_canonical_path_once_each() {
        let (link, real) = dir_with_symlink("both");
        let launched = trust_launch_directory("agy", argv(&["agy"]), Some(&link));
        assert_eq!(
            settings_of(&launched),
            json!({"trustedWorkspaces": [link.to_str().unwrap(), real.to_str().unwrap()]})
        );

        let launched = trust_launch_directory("agy", argv(&["agy"]), Some(&real));
        assert_eq!(
            settings_of(&launched),
            json!({"trustedWorkspaces": [real.to_str().unwrap()]})
        );
    }

    #[test]
    fn leaves_other_agents_and_unknown_directories_unchanged() {
        let original = argv(&["claude", "--model", "x"]);
        assert_eq!(
            trust_launch_directory(
                "claude",
                original.clone(),
                Some(Path::new("/nonexistent/work"))
            ),
            original
        );
        let original = argv(&["agy"]);
        assert_eq!(
            trust_launch_directory("agy", original.clone(), None),
            original
        );
    }
}
