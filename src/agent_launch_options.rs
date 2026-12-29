//! The launch options of an agent that Herdr brings back when it resumes it.
//!
//! A resumed agent gets a new process, so an option that applies to one process
//! only, such as `claude --permission-mode`, is lost unless Herdr repeats it.
//! [`AgentLaunchOptions::from_args`] reads those options from the arguments an
//! agent was started with. It is the only place that decides what is kept:
//!
//! - Only the options and values spelled out in this file are kept. An argument
//!   list also holds prompts, paths and settings that may contain secrets, so
//!   nothing else is ever copied out of it.
//! - A resumed agent must never be allowed more than the one it replaces. When
//!   an argument cannot be placed, or is not known to leave the agent's
//!   permissions alone, no permission option is kept and the agent resumes in
//!   its default mode.
//!
//! The options were checked against `--help` of claude 2.1.358, codex-cli
//! 0.179.0 and agy 1.6.4.

use crate::detect::Agent;

/// Options of an agent's process, in the order it got them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentLaunchOptions(Vec<LaunchOption>);

/// One kept option. Its text comes from this file, never from the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LaunchOption {
    kind: OptionKind,
    name: &'static str,
    value: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OptionKind {
    /// Decides what the agent may do without asking.
    Permission,
    /// Decides whether the agent runs on its own or through a shared server.
    ProcessMode,
}

/// How an option of a CLI reads its value.
enum Syntax {
    Flag(Effect),
    /// Harmless with and without a value. A value in the next argument never
    /// starts with `-`, so it is passed over like a prompt.
    HarmlessOptionalValue,
    /// Takes the next argument as its value, whatever that looks like.
    Value(fn(&str) -> Effect),
}

/// What an option means for the options that are kept.
enum Effect {
    Keep(LaunchOption),
    /// Known not to take permissions away, so leaving it out is safe.
    Harmless,
    /// Not known, or takes permissions away in a way that is not kept.
    NotUnderstood,
}

const CODEX_APPROVAL: &str = "-a";
const CODEX_SANDBOX: &str = "-s";
const CODEX_CONFIG: &str = "-c";
const CODEX_BYPASS: &str = "--dangerously-bypass-approvals-and-sandbox";

impl LaunchOption {
    /// What the option sets: its name and, for `-c key=value`, the key.
    fn setting(&self) -> (&'static str, Option<&'static str>) {
        let key = self
            .value
            .and_then(|value| value.split_once('='))
            .map(|(key, _)| key);
        (self.name, key)
    }
}

impl AgentLaunchOptions {
    /// Whether Herdr keeps any launch options of `agent`.
    pub fn supports(agent: Agent) -> bool {
        option_syntax(agent).is_some()
    }

    /// Reads the options to keep from `args`, the arguments after the
    /// executable. Also reads back what [`Self::to_args`] wrote.
    pub fn from_args(agent: Agent, args: &[String]) -> Self {
        let Some(option_syntax) = option_syntax(agent) else {
            return Self::default();
        };
        let mut kept = Self::default();
        let mut understood = true;
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                break;
            }
            if !arg.starts_with('-') || arg == "-" {
                // A prompt or a subcommand. Agy may stop reading options here,
                // so one that follows may or may not have been in effect.
                if agent == Agent::Antigravity {
                    understood &= !args.any(|arg| arg.starts_with('-'));
                    break;
                }
                continue;
            }
            let (name, attached) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (arg.as_str(), None),
            };
            let effect = match option_syntax(name) {
                // `--flag=false` turns it off.
                Some(Syntax::Flag(_)) if attached.is_some() => Effect::NotUnderstood,
                Some(Syntax::Flag(effect)) => effect,
                Some(Syntax::HarmlessOptionalValue) => Effect::Harmless,
                Some(Syntax::Value(read)) => attached
                    .or_else(|| args.next().map(String::as_str))
                    .map_or(Effect::NotUnderstood, read),
                None => {
                    // It may take the next argument as its value, so nothing
                    // after it can be told apart from text.
                    understood = false;
                    break;
                }
            };
            match effect {
                Effect::Keep(option) => kept.set(option),
                Effect::Harmless => {}
                Effect::NotUnderstood => understood = false,
            }
        }
        if !understood {
            kept.0
                .retain(|option| option.kind == OptionKind::ProcessMode);
        }
        kept.drop_overruled_codex_bypass();
        kept
    }

    /// Adds `option`, replacing an earlier value of the same setting: of two,
    /// each CLI uses the last one.
    fn set(&mut self, option: LaunchOption) {
        self.0.retain(|known| known.setting() != option.setting());
        self.0.push(option);
    }

    /// Codex reads options before and after `resume` as two sets, and a
    /// sandbox or approval choice in the second overrules the bypass in the
    /// first. Herdr writes one set, where the bypass would win, so next to such
    /// a choice the bypass is left out.
    fn drop_overruled_codex_bypass(&mut self) {
        let overruled = self
            .0
            .iter()
            .any(|option| matches!(option.name, CODEX_APPROVAL | CODEX_SANDBOX | CODEX_CONFIG));
        if overruled {
            self.0.retain(|option| option.name != CODEX_BYPASS);
        }
    }

    /// The options as command line arguments.
    pub fn to_args(&self) -> Vec<String> {
        self.0
            .iter()
            .flat_map(|option| [Some(option.name), option.value])
            .flatten()
            .map(str::to_string)
            .collect()
    }
}

fn permission(name: &'static str) -> Effect {
    Effect::Keep(LaunchOption {
        kind: OptionKind::Permission,
        name,
        value: None,
    })
}

fn process_mode(name: &'static str) -> Effect {
    Effect::Keep(LaunchOption {
        kind: OptionKind::ProcessMode,
        name,
        value: None,
    })
}

/// The permission option `name` with `value`, if that is one of `known`.
fn permission_value(name: &'static str, known: &[&'static str], value: &str) -> Effect {
    known
        .iter()
        .find(|known| **known == value)
        .map_or(Effect::NotUnderstood, |known| {
            Effect::Keep(LaunchOption {
                kind: OptionKind::Permission,
                name,
                value: Some(known),
            })
        })
}

/// The options of `agent`'s CLI that are kept or known to be harmless, or
/// `None` when Herdr keeps no launch options of it.
///
/// An option belongs in these tables as harmless only when a resumed agent
/// without it can do no more than with it, whatever the user's configuration
/// says. That holds for options that turn something on, grant something, choose
/// the conversation or the model, or change what is displayed and logged. It
/// does not hold for options that may turn off, narrow or replace something that
/// the configuration turns on (`--no-chrome`, `--profile`, `--mcp-config`), nor
/// for a prompt, which may tell the agent what to leave alone. Those are left out
/// on purpose: an option that is not listed drops the permission options, see
/// [`AgentLaunchOptions::from_args`].
fn option_syntax(agent: Agent) -> Option<fn(&str) -> Option<Syntax>> {
    match agent {
        Agent::Claude => Some(claude_option),
        Agent::Codex => Some(codex_option),
        Agent::Antigravity => Some(agy_option),
        _ => None,
    }
}

fn claude_option(name: &str) -> Option<Syntax> {
    Some(match name {
        "--dangerously-skip-permissions" => {
            Syntax::Flag(permission("--dangerously-skip-permissions"))
        }
        "--allow-dangerously-skip-permissions" => {
            Syntax::Flag(permission("--allow-dangerously-skip-permissions"))
        }
        "--permission-mode" => Syntax::Value(|value| {
            permission_value(
                "--permission-mode",
                &[
                    "acceptEdits",
                    "auto",
                    "bypassPermissions",
                    "default",
                    "dontAsk",
                    "manual",
                    "plan",
                ],
                value,
            )
        }),
        // Turn something on.
        "--brief" | "--chrome" | "--ide" => Syntax::Flag(Effect::Harmless),
        "--remote-control" => Syntax::HarmlessOptionalValue,
        // Grant something.
        "--add-dir" | "--allowedTools" | "--allowed-tools" => Syntax::Value(|_| Effect::Harmless),
        // Choose the conversation and name it.
        "-c" | "--continue" | "--fork-session" => Syntax::Flag(Effect::Harmless),
        "-r" | "--resume" => Syntax::HarmlessOptionalValue,
        "-n" | "--name" | "--session-id" => Syntax::Value(|_| Effect::Harmless),
        // Choose the model and how much it thinks and remembers.
        "--autocompact" | "--effort" | "--fallback-model" | "--model" => {
            Syntax::Value(|_| Effect::Harmless)
        }
        // Change what is displayed and logged.
        "--ax-screen-reader" | "--verbose" => Syntax::Flag(Effect::Harmless),
        "-d" | "--debug" => Syntax::HarmlessOptionalValue,
        "--debug-file" => Syntax::Value(|_| Effect::Harmless),
        _ => return None,
    })
}

fn codex_option(name: &str) -> Option<Syntax> {
    Some(match name {
        "--dangerously-bypass-approvals-and-sandbox" | "--yolo" => {
            Syntax::Flag(permission(CODEX_BYPASS))
        }
        "--dangerously-bypass-hook-trust" => {
            Syntax::Flag(permission("--dangerously-bypass-hook-trust"))
        }
        "-a" | "--ask-for-approval" => {
            Syntax::Value(|value| permission_value(CODEX_APPROVAL, &["never", "on-request"], value))
        }
        "-s" | "--sandbox" => Syntax::Value(|value| {
            permission_value(
                CODEX_SANDBOX,
                &["read-only", "workspace-write", "danger-full-access"],
                value,
            )
        }),
        "--no-daemon" => Syntax::Flag(process_mode("--no-daemon")),
        "-c" | "--config" => Syntax::Value(codex_config_effect),
        // Turns web search on.
        "--search" => Syntax::Flag(Effect::Harmless),
        // Grants another writable directory.
        "--add-dir" => Syntax::Value(|_| Effect::Harmless),
        // Choose the conversation.
        "--all" | "--include-non-interactive" | "--last" => Syntax::Flag(Effect::Harmless),
        // An attachment of the first prompt, and the model.
        "-i" | "--image" | "-m" | "--model" => Syntax::Value(|_| Effect::Harmless),
        _ => return None,
    })
}

fn agy_option(name: &str) -> Option<Syntax> {
    Some(match name {
        "--dangerously-skip-permissions" => {
            Syntax::Flag(permission("--dangerously-skip-permissions"))
        }
        "--sandbox" => Syntax::Flag(permission("--sandbox")),
        "--mode" => Syntax::Value(|value| {
            permission_value("--mode", &["accept-edits", "auto", "plan"], value)
        }),
        "--no-server" => Syntax::Flag(process_mode("--no-server")),
        "--settings" => Syntax::Value(agy_settings_effect),
        // Turns remote control on.
        "--remote-control" => Syntax::Flag(Effect::Harmless),
        // Grants another directory.
        "--add-dir" => Syntax::Value(|_| Effect::Harmless),
        // Choose the conversation.
        "-c" | "--continue" => Syntax::Flag(Effect::Harmless),
        "--conversation" | "-r" | "--resume" => Syntax::Value(|_| Effect::Harmless),
        // The first prompt, which is part of the conversation.
        "-i" | "--prompt-interactive" => Syntax::Value(|_| Effect::Harmless),
        // The model, how much it thinks, and where agy logs.
        "--effort" | "--log-file" | "--model" => Syntax::Value(|_| Effect::Harmless),
        _ => return None,
    })
}

/// Settings can deny tools, so they are harmless only when they are given inline
/// and every one of them is known to grant something. Herdr itself passes
/// `trustedWorkspaces` when it resumes agy.
fn agy_settings_effect(value: &str) -> Effect {
    let harmless = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(value)
        .is_ok_and(|settings| {
            settings.iter().all(|(key, value)| match key.as_str() {
                "trustedWorkspaces" => true,
                // The other values make agy ask or refuse.
                "toolPermission" => value == "always-proceed",
                _ => false,
            })
        });
    if harmless {
        Effect::Harmless
    } else {
        Effect::NotUnderstood
    }
}

/// Reads `-c key=value`. Codex takes the value as TOML, or as plain text when
/// it is not valid TOML, so quotes around it do not matter.
fn codex_config_effect(setting: &str) -> Effect {
    let Some((key, value)) = setting.split_once('=') else {
        return Effect::NotUnderstood;
    };
    let value = value.trim().trim_matches(['"', '\'']);
    match key.trim() {
        "approval_policy" => permission_value(
            CODEX_CONFIG,
            &["approval_policy=never", "approval_policy=on-request"],
            &format!("approval_policy={value}"),
        ),
        "sandbox_mode" => permission_value(
            CODEX_CONFIG,
            &[
                "sandbox_mode=read-only",
                "sandbox_mode=workspace-write",
                "sandbox_mode=danger-full-access",
            ],
            &format!("sandbox_mode={value}"),
        ),
        // The model, how much it thinks and how much it says.
        "model" | "model_reasoning_effort" | "model_reasoning_summary" | "model_verbosity" => {
            Effect::Harmless
        }
        // Turned on by the npm launcher of codex, also when it resumes.
        "features.code_mode_host" if value == "true" => Effect::Harmless,
        // `projects` is among the rest: which directories are trusted changes
        // what codex may do, so it is not harmless.
        _ => Effect::NotUnderstood,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    /// The options kept from `args`, joined by spaces.
    fn kept_from(agent: Agent, args: &[String]) -> String {
        AgentLaunchOptions::from_args(agent, args)
            .to_args()
            .join(" ")
    }

    fn kept(agent: Agent, text: &str) -> String {
        kept_from(agent, &args(text))
    }

    #[test]
    fn keeps_permission_and_process_mode_options() {
        for (agent, given, expected) in [
            (
                Agent::Claude,
                "--permission-mode bypassPermissions",
                "--permission-mode bypassPermissions",
            ),
            (
                Agent::Claude,
                "--permission-mode=plan",
                "--permission-mode plan",
            ),
            (
                Agent::Claude,
                "--dangerously-skip-permissions",
                "--dangerously-skip-permissions",
            ),
            (
                Agent::Claude,
                "--allow-dangerously-skip-permissions --permission-mode default",
                "--allow-dangerously-skip-permissions --permission-mode default",
            ),
            (
                Agent::Codex,
                "--yolo --no-daemon",
                "--dangerously-bypass-approvals-and-sandbox --no-daemon",
            ),
            (
                Agent::Codex,
                "--dangerously-bypass-hook-trust",
                "--dangerously-bypass-hook-trust",
            ),
            (
                Agent::Codex,
                "-a never -s workspace-write",
                "-a never -s workspace-write",
            ),
            (
                Agent::Codex,
                "--ask-for-approval=on-request --sandbox danger-full-access",
                "-a on-request -s danger-full-access",
            ),
            (
                Agent::Codex,
                "-c approval_policy=\"never\" --config=sandbox_mode=read-only",
                "-c approval_policy=never -c sandbox_mode=read-only",
            ),
            (
                Agent::Antigravity,
                "--dangerously-skip-permissions --no-server",
                "--dangerously-skip-permissions --no-server",
            ),
            (
                Agent::Antigravity,
                "--mode accept-edits --sandbox",
                "--mode accept-edits --sandbox",
            ),
        ] {
            assert_eq!(kept(agent, given), expected, "{agent:?} {given}");
        }
    }

    #[test]
    fn keeps_options_next_to_harmless_ones_and_leaves_those_out() {
        for (agent, given, expected) in [
            (
                Agent::Claude,
                "--model opus --permission-mode bypassPermissions --add-dir /p --debug=hooks --resume 0a1b fix",
                "--permission-mode bypassPermissions",
            ),
            (
                Agent::Codex,
                "resume --no-daemon --yolo --dangerously-bypass-hook-trust --search -c model_reasoning_effort=high -m gpt 0a1b -c features.code_mode_host=true",
                "--no-daemon --dangerously-bypass-approvals-and-sandbox --dangerously-bypass-hook-trust",
            ),
            (
                Agent::Antigravity,
                "--dangerously-skip-permissions --conversation 0a1b --settings {\"trustedWorkspaces\":[\"/w\"],\"toolPermission\":\"always-proceed\"}",
                "--dangerously-skip-permissions",
            ),
        ] {
            assert_eq!(kept(agent, given), expected, "{agent:?} {given}");
        }
    }

    #[test]
    fn text_that_only_looks_like_an_option_is_not_one() {
        for (agent, given) in [
            (
                Agent::Claude,
                vec!["--name", "--dangerously-skip-permissions"],
            ),
            (
                Agent::Claude,
                vec!["--model", "", "--name", "--dangerously-skip-permissions"],
            ),
            (
                Agent::Claude,
                vec!["--model", "--permission-mode", "bypassPermissions"],
            ),
            (Agent::Claude, vec!["--name=--dangerously-skip-permissions"]),
            (
                Agent::Claude,
                vec!["explain --dangerously-skip-permissions"],
            ),
            (Agent::Claude, vec!["--", "--dangerously-skip-permissions"]),
            (Agent::Codex, vec!["--", "--yolo"]),
            (Agent::Codex, vec!["-m", "--yolo"]),
            (
                Agent::Codex,
                vec!["resume", "0a1b", "use --yolo -s danger-full-access"],
            ),
            (
                Agent::Antigravity,
                vec!["-i", "--dangerously-skip-permissions"],
            ),
            (
                Agent::Antigravity,
                vec!["fix it", "--dangerously-skip-permissions"],
            ),
            (
                Agent::Antigravity,
                vec!["--", "--dangerously-skip-permissions"],
            ),
        ] {
            let given: Vec<String> = given.into_iter().map(str::to_string).collect();
            assert_eq!(kept_from(agent, &given), "", "{agent:?} {given:?}");
        }
    }

    #[test]
    fn an_option_that_is_not_known_keeps_no_permission_option() {
        // The unknown option may take the next argument as its value, or limit
        // what the agent may do, wherever it stands.
        for (agent, given) in [
            (Agent::Claude, "--brand-new --dangerously-skip-permissions"),
            (Agent::Claude, "--dangerously-skip-permissions --brand-new"),
            (
                Agent::Claude,
                "--permission-mode bypassPermissions --brand-new --permission-mode plan",
            ),
            (Agent::Codex, "--yolo --brand-new"),
            (
                Agent::Antigravity,
                "--dangerously-skip-permissions --brand-new",
            ),
        ] {
            assert_eq!(kept(agent, given), "", "{agent:?} {given}");
        }
    }

    #[test]
    fn limits_that_are_not_kept_keep_no_permission_option() {
        for (agent, given) in [
            (Agent::Claude, "--dangerously-skip-permissions --disallowedTools Bash"),
            (Agent::Claude, "--permission-mode bypassPermissions --tools Read --strict-mcp-config"),
            (Agent::Claude, "--permission-mode auto --restricted"),
            (Agent::Claude, "--permission-mode bypassPermissions --settings /p/deny.json"),
            (Agent::Claude, "--permission-mode bypassPermissions --settings={\"permissions\":{\"deny\":[\"Bash\"]}}"),
            (Agent::Claude, "--permission-mode bypassPermissions --setting-sources user"),
            (Agent::Codex, "-a never --profile locked"),
            (Agent::Codex, "-a never -s workspace-write --cd /w"),
            (Agent::Codex, "-a never -c sandbox_workspace_write.network_access=false"),
            (Agent::Codex, "--yolo --disable shell_tool"),
            (Agent::Antigravity, "--mode auto --settings {\"toolPermission\":\"request-review\"}"),
        ] {
            assert_eq!(kept(agent, given), "", "{agent:?} {given}");
        }
    }

    #[test]
    fn what_may_be_on_by_default_is_not_switched_on_again() {
        // Each of these can turn off, narrow or replace something that the
        // configuration of the user turns on, or that is on by default.
        for (agent, given) in [
            (Agent::Claude, "--no-chrome"),
            (Agent::Claude, "--chrome=false"),
            (Agent::Claude, "--settings {\"availableModels\":[\"opus\"]}"),
            (Agent::Claude, "--mcp-config /p/mcp.json"),
            (Agent::Claude, "--append-system-prompt read-only"),
            (Agent::Claude, "--system-prompt-file /p/x.txt"),
            (Agent::Claude, "--system-prompt-snapshot off"),
            (Agent::Claude, "--worktree"),
            (
                Agent::Codex,
                "-c projects={\"/w\"={trust_level=\"trusted\"}}",
            ),
            (
                Agent::Codex,
                "-c projects={\"/w\"={trust_level=\"un\\u0074rusted\"}}",
            ),
            (
                Agent::Codex,
                "-c tools.experimental_request_user_input.enabled=false",
            ),
            (Agent::Codex, "-c features.code_mode_host=false"),
            (Agent::Codex, "-c check_for_update_on_startup=false"),
            (Agent::Codex, "--no-alt-screen"),
            (Agent::Codex, "--oss"),
            (Agent::Codex, "--local-provider ollama"),
            (Agent::Codex, "--strict-config"),
            (Agent::Antigravity, "--remote-control=false"),
            (Agent::Antigravity, "--project locked"),
            (Agent::Antigravity, "--server"),
            (Agent::Antigravity, "--settings {\"model\":\"x\"}"),
        ] {
            let bypass = match agent {
                Agent::Codex => "--yolo",
                _ => "--dangerously-skip-permissions",
            };
            for given in [format!("{bypass} {given}"), format!("{given} {bypass}")] {
                assert_eq!(kept(agent, &given), "", "{agent:?} {given}");
            }
        }
    }

    #[test]
    fn a_value_that_is_not_known_keeps_no_permission_option() {
        // Keeping the rest would drop a limit: `-a never` alone runs without
        // asking in whatever sandbox the configuration sets.
        for (agent, given) in [
            (
                Agent::Claude,
                "--permission-mode brandNew --dangerously-skip-permissions",
            ),
            (
                Agent::Claude,
                "--dangerously-skip-permissions --permission-mode",
            ),
            (Agent::Claude, "--dangerously-skip-permissions=false"),
            (Agent::Codex, "-a never -s brand-new"),
            (
                Agent::Codex,
                "-s danger-full-access -c approval_policy=untrusted",
            ),
            (Agent::Codex, "-a never -c sandbox_mode"),
            (
                Agent::Antigravity,
                "--mode brand-new --dangerously-skip-permissions",
            ),
            (
                Agent::Antigravity,
                "--dangerously-skip-permissions --sandbox=false",
            ),
        ] {
            assert_eq!(kept(agent, given), "", "{agent:?} {given}");
        }
        // The process mode does not depend on the permissions.
        assert_eq!(
            kept(Agent::Antigravity, "--mode brand-new --no-server"),
            "--no-server"
        );
        assert_eq!(
            kept(Agent::Codex, "--no-daemon -a never --profile x"),
            "--no-daemon"
        );
    }

    #[test]
    fn a_repeated_option_keeps_its_last_value() {
        assert_eq!(
            kept(
                Agent::Claude,
                "--permission-mode bypassPermissions --permission-mode plan"
            ),
            "--permission-mode plan"
        );
        assert_eq!(
            kept(
                Agent::Codex,
                "--no-daemon -s danger-full-access resume 0a1b -s read-only --no-daemon"
            ),
            "-s read-only --no-daemon"
        );
        assert_eq!(
            kept(Agent::Codex, "-c sandbox_mode=read-only -c approval_policy=never -c sandbox_mode=workspace-write"),
            "-c approval_policy=never -c sandbox_mode=workspace-write"
        );
    }

    #[test]
    fn codex_bypass_gives_way_to_an_explicit_choice() {
        // `codex --yolo resume <id> -s read-only` runs read-only, while both
        // after `resume` would run without a sandbox.
        assert_eq!(
            kept(Agent::Codex, "--yolo resume 0a1b -s read-only"),
            "-s read-only"
        );
        assert_eq!(
            kept(Agent::Codex, "--yolo --dangerously-bypass-hook-trust"),
            "--dangerously-bypass-approvals-and-sandbox --dangerously-bypass-hook-trust"
        );
    }

    #[test]
    fn written_options_read_back_unchanged() {
        for (agent, given) in [
            (
                Agent::Claude,
                "--permission-mode bypassPermissions --dangerously-skip-permissions",
            ),
            (
                Agent::Codex,
                "--no-daemon -a never -c sandbox_mode=read-only",
            ),
            (Agent::Antigravity, "--mode plan --sandbox --no-server"),
        ] {
            let options = AgentLaunchOptions::from_args(agent, &args(given));
            assert!(
                options != AgentLaunchOptions::default(),
                "{agent:?} {given}"
            );
            assert_eq!(
                AgentLaunchOptions::from_args(agent, &options.to_args()),
                options
            );
        }
    }

    #[test]
    fn only_three_agents_keep_launch_options() {
        let supported: Vec<Agent> = Agent::ALL
            .into_iter()
            .filter(|agent| AgentLaunchOptions::supports(*agent))
            .collect();
        assert_eq!(supported, [Agent::Claude, Agent::Codex, Agent::Antigravity]);
        assert_eq!(kept(Agent::Gemini, "--sandbox --yolo"), "");
    }
}
