use serde::{Deserialize, Serialize};

use crate::agent_launch_options::AgentLaunchOptions;
use crate::agent_resume::PersistedAgentSession;
use crate::detect::Agent;

/// What the detection task of a pane read from the agent process in front of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProcessRead {
    pub agent: Agent,
    pub process_group_id: Option<u32>,
    /// `None` when the arguments of the process could not be read.
    pub options: Option<AgentLaunchOptions>,
}

/// The launch options to save with the agent session of a terminal.
///
/// They have to come from the process that runs the session: resumed with the
/// options of another one, a session could be allowed more than it was. The two
/// arrive separately. An integration reports a session, and the detection task
/// reads the process in front of the pane, which it looks at only from time to
/// time, so either can be ahead of the other when one agent replaces another.
/// Both are therefore kept with their process and compared when they are saved.
#[derive(Debug, Default)]
pub struct SessionLaunchOptions {
    /// The agent process that was read last.
    process: Option<AgentProcess>,
    session: Option<(PersistedAgentSession, SessionProcess)>,
}

#[derive(Debug)]
struct AgentProcess {
    agent: Agent,
    process_group_id: Option<u32>,
    /// `None` when its arguments could not be read so far.
    options: Option<AgentLaunchOptions>,
}

impl AgentProcess {
    /// Processes that are not known are never the same.
    fn is(&self, agent: Option<Agent>, process_group_id: Option<u32>) -> bool {
        agent == Some(self.agent)
            && process_group_id.is_some()
            && process_group_id == self.process_group_id
    }
}

/// The process that runs a session.
#[derive(Debug)]
enum SessionProcess {
    /// Keep the snapshot for another restart even when automatic resume is
    /// disabled or fails. Only a command we sent can explain an early report.
    Saved {
        options: AgentLaunchOptions,
        resume_pending: bool,
    },
    /// A managed launch explicitly named the session and supplied its options.
    Managed(AgentLaunchOptions),
    /// The one in front when the session was reported, if that was known.
    InFront {
        process_group_id: Option<u32>,
        /// What the session was expected to have. Holds until this process is
        /// read, or another one after it.
        until_read: Option<AgentLaunchOptions>,
    },
}

/// What a server tells the next one about the process that runs the session of a
/// pane. A server from before this says nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HandoffSessionProcess {
    Unknown,
    Group(u32),
}

impl SessionLaunchOptions {
    /// The options that `session` was started with, as far as they are known.
    pub fn of_session(&self, session: &PersistedAgentSession) -> AgentLaunchOptions {
        let options = match self.process_of(session) {
            Some(SessionProcess::Saved { options, .. } | SessionProcess::Managed(options)) => {
                Some(options)
            }
            Some(SessionProcess::InFront {
                process_group_id,
                until_read,
            }) => self
                .options_of_process(agent_of(session), *process_group_id)
                .or(until_read.as_ref()),
            None => None,
        };
        options.cloned().unwrap_or_default()
    }

    fn process_of(&self, session: &PersistedAgentSession) -> Option<&SessionProcess> {
        self.session
            .as_ref()
            .filter(|(known, _)| known == session)
            .map(|(_, process)| process)
    }

    /// The options of the `agent` in `process_group_id`, if that is the process
    /// that was read last.
    fn options_of_process(
        &self,
        agent: Option<Agent>,
        process_group_id: Option<u32>,
    ) -> Option<&AgentLaunchOptions> {
        self.process
            .as_ref()
            .filter(|process| process.is(agent, process_group_id))
            .and_then(|process| process.options.as_ref())
    }

    pub fn process_read(&mut self, read: AgentProcessRead) {
        let AgentProcessRead {
            agent,
            process_group_id,
            options,
        } = read;
        // A failed read says nothing about a process that was read before.
        let options = options.or_else(|| {
            self.options_of_process(Some(agent), process_group_id)
                .cloned()
        });
        let process = AgentProcess {
            agent,
            process_group_id,
            options,
        };
        // A replacement can arrive without a separate exit event. Once the
        // original process was read or replaced, only actual arguments count.
        if process.options.is_some()
            || process_group_id.is_none()
            || self
                .process
                .as_ref()
                .is_some_and(|previous| !previous.is(Some(agent), process_group_id))
        {
            self.cancel_pending_resume();
        }
        if let Some((
            session,
            SessionProcess::InFront {
                process_group_id,
                until_read,
            },
        )) = &mut self.session
        {
            let still_unread =
                process.is(agent_of(session), *process_group_id) && process.options.is_none();
            if !still_unread {
                *until_read = None;
            }
        }
        self.process = Some(process);
    }

    pub fn process_exited(&mut self, agent: Agent) {
        self.process.take_if(|process| process.agent == agent);
        if let Some((session, process)) = &mut self.session {
            if agent_of(session) == Some(agent) {
                match process {
                    SessionProcess::Saved { resume_pending, .. } => *resume_pending = false,
                    SessionProcess::InFront { until_read, .. } => *until_read = None,
                    SessionProcess::Managed(_) => self.session = None,
                }
            }
        }
    }

    pub fn session_saved(&mut self, session: PersistedAgentSession, options: AgentLaunchOptions) {
        self.session = Some((
            session,
            SessionProcess::Saved {
                options,
                resume_pending: false,
            },
        ));
    }

    pub fn has_unreported_snapshot(&self, session: &PersistedAgentSession) -> bool {
        matches!(self.process_of(session), Some(SessionProcess::Saved { .. }))
            && agent_of(session).is_some_and(AgentLaunchOptions::supports)
    }

    pub fn resume_sent(&mut self) {
        if let Some((_, SessionProcess::Saved { resume_pending, .. })) = &mut self.session {
            *resume_pending = true;
        }
    }

    pub fn cancel_pending_resume(&mut self) {
        if let Some((_, SessionProcess::Saved { resume_pending, .. })) = &mut self.session {
            *resume_pending = false;
        }
    }

    pub fn managed_session_started(
        &mut self,
        session: PersistedAgentSession,
        options: AgentLaunchOptions,
    ) {
        self.session = Some((session, SessionProcess::Managed(options)));
    }

    /// `session` was reported while `process_group_id` was in front.
    pub fn session_reported(
        &mut self,
        session: PersistedAgentSession,
        process_group_id: Option<u32>,
    ) {
        let awaiting_read = process_group_id.is_some()
            && self.process.as_ref().is_none_or(|process| {
                process.is(agent_of(&session), process_group_id) && process.options.is_none()
            });
        let until_read = self
            .session
            .take()
            .filter(|(known, _)| awaiting_read && *known == session)
            .and_then(|(_, process)| match process {
                SessionProcess::Saved {
                    options,
                    resume_pending,
                } => resume_pending.then_some(options),
                SessionProcess::Managed(options) => Some(options),
                SessionProcess::InFront {
                    process_group_id: before,
                    until_read,
                } => until_read.filter(|_| before == process_group_id),
            });
        let process = SessionProcess::InFront {
            process_group_id,
            until_read,
        };
        self.session = Some((session, process));
    }

    /// `session` keeps running. The server before this one saved `options` with
    /// it and said that it runs in `process`. For older servers only a verified
    /// owner can establish that the foreground agent runs this session.
    pub(crate) fn session_handed_over(
        &mut self,
        session: PersistedAgentSession,
        options: AgentLaunchOptions,
        process: Option<HandoffSessionProcess>,
        read_owner: impl FnOnce() -> Option<AgentProcessRead>,
    ) {
        let agent = agent_of(&session).filter(|agent| AgentLaunchOptions::supports(*agent));
        let read = match (agent, process) {
            (Some(agent), Some(HandoffSessionProcess::Group(process_group_id))) => {
                Some(AgentProcessRead {
                    agent,
                    process_group_id: Some(process_group_id),
                    options: Some(options.clone()),
                })
            }
            (Some(agent), None) => read_owner().filter(|read| read.agent == agent),
            (_, Some(HandoffSessionProcess::Unknown)) | (None, _) => None,
        };
        let saved = if process.is_some() {
            options
        } else {
            AgentLaunchOptions::default()
        };
        self.session_saved(session.clone(), saved);
        if let Some(read) = read.filter(|read| read.process_group_id.is_some()) {
            let process_group_id = read.process_group_id;
            self.process_read(read);
            self.session_reported(session, process_group_id);
        }
    }

    /// What to tell the next server about the process that runs `session`.
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) fn handoff_process(&self, session: &PersistedAgentSession) -> HandoffSessionProcess {
        match self.process_of(session) {
            Some(SessionProcess::InFront {
                process_group_id: Some(process_group_id),
                ..
            }) => HandoffSessionProcess::Group(*process_group_id),
            _ => HandoffSessionProcess::Unknown,
        }
    }
}

fn agent_of(session: &PersistedAgentSession) -> Option<Agent> {
    crate::detect::parse_agent_label(&session.agent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(args: &str) -> AgentLaunchOptions {
        let args: Vec<String> = args.split_whitespace().map(str::to_string).collect();
        AgentLaunchOptions::from_args(Agent::Codex, &args)
    }

    fn session(id: &str) -> PersistedAgentSession {
        PersistedAgentSession {
            source: "herdr:codex".into(),
            agent: "codex".into(),
            session_ref: crate::agent_resume::AgentSessionRef::id(id).unwrap(),
        }
    }

    fn read(process_group_id: u32, args: &str) -> AgentProcessRead {
        AgentProcessRead {
            agent: Agent::Codex,
            process_group_id: Some(process_group_id),
            options: Some(options(args)),
        }
    }

    fn unreadable(process_group_id: u32) -> AgentProcessRead {
        AgentProcessRead {
            options: None,
            ..read(process_group_id, "")
        }
    }

    /// The options saved with session `id`.
    fn saved(launch: &SessionLaunchOptions, id: &str) -> String {
        launch.of_session(&session(id)).to_args().join(" ")
    }

    #[test]
    fn a_session_has_the_options_of_the_process_that_reported_it() {
        let mut launch = SessionLaunchOptions::default();
        launch.process_read(read(10, "-a never"));
        launch.session_reported(session("a"), Some(10));
        assert_eq!(saved(&launch, "a"), "-a never");
        // The process goes on with another session.
        launch.session_reported(session("b"), Some(10));
        assert_eq!(saved(&launch, "b"), "-a never");
        assert_eq!(saved(&launch, "a"), "");

        // The report can also be first.
        let mut launch = SessionLaunchOptions::default();
        launch.session_reported(session("a"), Some(10));
        assert_eq!(saved(&launch, "a"), "");
        launch.process_read(read(10, "-a never"));
        assert_eq!(saved(&launch, "a"), "-a never");
    }

    #[test]
    fn a_session_does_not_get_the_options_of_another_process() {
        let mut launch = SessionLaunchOptions::default();
        launch.process_read(read(10, "-a never"));
        launch.session_reported(session("a"), Some(10));
        // Another codex is in front and was not read yet.
        launch.session_reported(session("b"), Some(11));
        assert_eq!(saved(&launch, "b"), "");
        launch.process_read(read(11, "-s read-only"));
        assert_eq!(saved(&launch, "b"), "-s read-only");

        // The other way round: the session of the process before is still there.
        launch.process_read(read(12, "-a never"));
        assert_eq!(saved(&launch, "b"), "");

        // Two unknown processes need not be the same.
        launch.process_read(AgentProcessRead {
            process_group_id: None,
            ..read(0, "-a never")
        });
        launch.session_reported(session("c"), None);
        assert_eq!(saved(&launch, "c"), "");

        // Another agent in the same process group.
        launch.process_read(AgentProcessRead {
            agent: Agent::Claude,
            ..read(13, "-a never")
        });
        launch.session_reported(session("d"), Some(13));
        assert_eq!(saved(&launch, "d"), "");
    }

    #[test]
    fn manual_resume_does_not_inherit_unsent_snapshot_permissions() {
        let mut launch = SessionLaunchOptions::default();
        launch.session_saved(session("a"), options("--yolo"));
        assert!(!saved(&launch, "a").is_empty());
        launch.session_reported(session("a"), Some(10));
        assert_eq!(saved(&launch, "a"), "");
        launch.process_read(read(10, "-s read-only"));
        assert_eq!(saved(&launch, "a"), "-s read-only");
    }

    #[test]
    fn manual_resume_after_exit_does_not_inherit_unread_permissions() {
        let mut launch = SessionLaunchOptions::default();
        launch.session_saved(session("a"), options("--yolo"));
        launch.resume_sent();
        launch.process_read(unreadable(10));
        launch.process_exited(Agent::Codex);
        assert!(!saved(&launch, "a").is_empty());
        launch.session_reported(session("a"), Some(11));
        assert_eq!(saved(&launch, "a"), "");
    }

    #[test]
    fn an_unreadable_replacement_cannot_claim_a_pending_resume() {
        let mut launch = SessionLaunchOptions::default();
        launch.session_saved(session("a"), options("--yolo"));
        launch.resume_sent();
        launch.process_read(unreadable(10));
        launch.process_read(unreadable(11));
        assert!(!saved(&launch, "a").is_empty());
        launch.session_reported(session("a"), Some(11));
        assert_eq!(saved(&launch, "a"), "");
    }

    #[test]
    fn a_restored_session_keeps_its_own_options_until_it_is_reported() {
        let mut launch = SessionLaunchOptions::default();
        launch.session_saved(session("a"), options("-s read-only"));
        assert_eq!(saved(&launch, "a"), "-s read-only");
        // This may be another codex, started by hand after the resume failed.
        launch.process_read(read(10, "-a never"));
        assert_eq!(saved(&launch, "a"), "-s read-only");
        launch.session_reported(session("a"), Some(10));
        assert_eq!(saved(&launch, "a"), "-a never");
    }

    #[test]
    fn a_restored_session_keeps_its_options_until_the_process_that_reports_it_is_read() {
        let restored = || {
            let mut launch = SessionLaunchOptions::default();
            launch.session_saved(session("a"), options("-s read-only"));
            launch.resume_sent();
            launch
        };
        for unreadable_first in [false, true] {
            let mut launch = restored();
            if unreadable_first {
                launch.process_read(unreadable(10));
            }
            // It can report more than once before it is read.
            for _ in 0..2 {
                launch.session_reported(session("a"), Some(10));
                assert_eq!(saved(&launch, "a"), "-s read-only");
            }
            launch.process_read(unreadable(10));
            assert_eq!(saved(&launch, "a"), "-s read-only");
            launch.process_read(read(10, ""));
            assert_eq!(saved(&launch, "a"), "");
            launch.session_reported(session("a"), Some(10));
            launch.process_read(unreadable(10));
            assert_eq!(saved(&launch, "a"), "");
        }

        // Another session has not been allowed the same.
        let mut launch = restored();
        launch.session_reported(session("b"), Some(10));
        assert_eq!(saved(&launch, "b"), "");
        let mut launch = restored();
        launch.session_reported(session("a"), Some(10));
        launch.session_reported(session("b"), Some(10));
        assert_eq!(saved(&launch, "b"), "");

        // Another process is in front now.
        for other in [read(11, "-a never"), unreadable(11)] {
            let mut launch = restored();
            launch.session_reported(session("a"), Some(10));
            launch.process_read(other);
            assert_eq!(saved(&launch, "a"), "");
        }
    }

    #[test]
    fn a_failed_read_keeps_only_the_options_of_the_same_process() {
        let mut launch = SessionLaunchOptions::default();
        launch.process_read(read(10, "-a never"));
        launch.session_reported(session("a"), Some(10));
        launch.process_read(unreadable(10));
        assert_eq!(saved(&launch, "a"), "-a never");
        // This one was read and has none.
        launch.process_read(read(10, ""));
        assert_eq!(saved(&launch, "a"), "");

        launch.process_read(read(10, "-a never"));
        launch.process_read(unreadable(11));
        launch.session_reported(session("a"), Some(11));
        assert_eq!(saved(&launch, "a"), "");
    }

    #[test]
    fn a_handoff_keeps_the_session_with_its_process() {
        let mut before = SessionLaunchOptions::default();
        before.process_read(read(10, "-a never"));
        before.session_reported(session("a"), Some(10));
        let process = before.handoff_process(&session("a"));
        assert_eq!(process, HandoffSessionProcess::Group(10));

        let hand_over = |reads: &[AgentProcessRead]| {
            let mut launch = SessionLaunchOptions::default();
            launch.session_handed_over(session("a"), options("-a never"), Some(process), || {
                panic!("the server before told the process")
            });
            assert_eq!(launch.handoff_process(&session("a")), process);
            for read in reads {
                launch.process_read(read.clone());
            }
            saved(&launch, "a")
        };
        assert_eq!(hand_over(&[]), "-a never");
        // The new server cannot read the process at first.
        assert_eq!(hand_over(&[unreadable(10)]), "-a never");
        assert_eq!(hand_over(&[unreadable(11)]), "");
        assert_eq!(
            hand_over(&[unreadable(10), read(10, "-a on-request")]),
            "-a on-request"
        );
        assert_eq!(hand_over(&[read(11, "-a never")]), "");
    }

    #[test]
    fn a_handoff_without_a_known_process_keeps_the_saved_options() {
        for before in [
            // Restored and not reported since.
            {
                let mut before = SessionLaunchOptions::default();
                before.session_saved(session("a"), options(""));
                before
            },
            // Reported while the process in front was not known.
            {
                let mut before = SessionLaunchOptions::default();
                before.session_reported(session("a"), None);
                before
            },
        ] {
            let process = before.handoff_process(&session("a"));
            assert_eq!(process, HandoffSessionProcess::Unknown);
            let mut launch = SessionLaunchOptions::default();
            launch.session_handed_over(session("a"), options(""), Some(process), || {
                panic!("the server before told that it does not know")
            });
            launch.process_read(read(10, "-a never"));
            assert_eq!(saved(&launch, "a"), "");
        }
    }

    #[test]
    fn a_handoff_from_an_older_server_takes_options_only_from_a_verified_owner() {
        let hand_over = |in_front: Option<AgentProcessRead>| {
            let mut launch = SessionLaunchOptions::default();
            launch.session_handed_over(session("a"), options("--yolo"), None, || in_front);
            launch
        };
        let launch = hand_over(Some(read(10, "-a never")));
        assert_eq!(saved(&launch, "a"), "-a never");
        assert_eq!(
            launch.handoff_process(&session("a")),
            HandoffSessionProcess::Group(10)
        );
        // Its arguments can be read only later.
        let mut launch = hand_over(Some(unreadable(10)));
        assert_eq!(saved(&launch, "a"), "");
        launch.process_read(read(10, "-a never"));
        assert_eq!(saved(&launch, "a"), "-a never");

        for in_front in [
            // No agent, or none that was recognized.
            None,
            Some(AgentProcessRead {
                agent: Agent::Claude,
                ..read(10, "-a never")
            }),
            Some(AgentProcessRead {
                process_group_id: None,
                ..read(10, "-a never")
            }),
        ] {
            let mut launch = hand_over(in_front);
            assert_eq!(
                launch.handoff_process(&session("a")),
                HandoffSessionProcess::Unknown
            );
            launch.process_read(read(10, "-a never"));
            assert_eq!(saved(&launch, "a"), "");
        }
    }

    #[test]
    fn the_handoff_format_names_the_process_group() {
        for (process, json) in [
            (HandoffSessionProcess::Unknown, "\"unknown\""),
            (HandoffSessionProcess::Group(10), "{\"group\":10}"),
        ] {
            assert_eq!(serde_json::to_string(&process).unwrap(), json);
            assert_eq!(
                serde_json::from_str::<HandoffSessionProcess>(json).unwrap(),
                process
            );
        }
    }
}
