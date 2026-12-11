// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The contract between the Manager host's launcher and the LLM API proxy for
//! the **proxy-fed baseline**'s journal-feed turns (`specs/Active-Proxy.md`
//! § "Journal-feed turns (Manager proxy-fed baseline)", `specs/Manager-Agent.md`
//! `FM-AREQ36`).
//!
//! A Manager baseline session is fed each journal entry as a turn, and the
//! session's capture proxy answers that turn itself, so the baseline's
//! conversation holds only the journal and fixed replies. Each event is a fork
//! of the baseline (`claude --resume <baseline> --fork-session`) whose
//! requests the proxy forwards.
//!
//! The stage is off unless the launcher hands the session's proxy one
//! [`ManagerFeedSpec`]. Which requests it answers is decided from the launch
//! (the spec's [`ManagerFeedRole`]) and from the conversation a request names
//! in its headers, never from the request's content: a fork carries the
//! baseline's feed turns in its history, and the operator's rule is that a
//! real turn is never answered by the proxy.
//!
//! A **long-lived host** (role [`ManagerFeedRole::Host`]) runs several
//! sessions in one agent process behind one proxy (claude-code-acp, whose
//! `session/new` and `session/fork` each give a session a random id the
//! client cannot choose). It names its sessions to the stage after it has
//! them, with [`register_host_session`]: one file per session under the
//! spec's state directory, which the stage reads per request
//! ([`read_host_session`]).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The fixed assistant text of every answered feed turn. Not empty: some
/// agents reject an empty model turn.
pub const FEED_REPLY_TEXT: &str = "Noted.";

/// Every message id the stage synthesizes starts with this (inside the
/// proxy's reserved `msg_agentharbor_` prefix), so a feed reply is never
/// indistinguishable from provider output.
pub const FEED_MESSAGE_ID_PREFIX: &str = "msg_agentharbor_feed_";

/// The `x-agent-harbor-synthesized` value of an answered feed turn.
pub const SYNTHESIZED_MANAGER_FEED: &str = "manager-feed";

/// Anthropic's cache lookback: a lookup at a breakpoint checks earlier block
/// boundaries only about this many blocks back for an earlier entry
/// (<https://platform.claude.com/docs/en/build-with-claude/prompt-caching>,
/// `specs/3rd-Party-Agents/Prompt-Caching.md`).
pub const ANTHROPIC_CACHE_LOOKBACK_BLOCKS: u32 = 20;

/// The default [`ManagerFeedSpec::fork_margin_blocks`]: the fixed reply that
/// follows a feed turn, and a fork's question, which Claude Code sends as a
/// user message of a few text blocks (the question and its reminders).
pub const DEFAULT_FORK_MARGIN_BLOCKS: u32 = 5;

/// Which part of the proxy-fed baseline a launch is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagerFeedRole {
    /// The baseline: its own conversation's turns are answered by the proxy.
    Baseline,
    /// A fork of the baseline: every request is forwarded; its first turn
    /// tells the stage how much of the baseline the provider has cached.
    Fork,
    /// A long-lived host's process: its sessions are baselines or forks as
    /// the host registers them ([`register_host_session`]), and a session it
    /// has not registered is forwarded. The spec names no conversation.
    Host,
}

/// One session's feed-stage configuration, resolved by the launcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagerFeedSpec {
    /// The launch's role.
    pub role: ManagerFeedRole,
    /// The baseline's agent conversation: the Claude Code session id the
    /// Manager host started the baseline with (`--session-id <uuid>`). For a
    /// fork, the conversation it forks. Empty for a host, whose
    /// conversations are registered ([`register_host_session`]).
    #[serde(default)]
    pub baseline_conversation: String,
    /// A fork's own conversation `F`, when the Manager host named one
    /// (`managerFeed.forkConversation`): the fork is started with
    /// `--session-id F` beside `--fork-session`, and the launcher refuses a
    /// fork whose Claude Code arguments do not. Only role `fork` names one;
    /// absent for every other launch and for a host that names none, so a
    /// spec without it reads as it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_conversation: Option<String>,
    /// The directory holding the per-baseline cache record that the
    /// baseline's and its forks' proxies share (one file per baseline). The
    /// Manager host chooses it; both roles of one baseline name the same one.
    pub state_dir: PathBuf,
    /// How many blocks a fork adds after the baseline's last feed turn: the
    /// stage warms a feed turn once the blocks the provider has not cached
    /// exceed [`ANTHROPIC_CACHE_LOOKBACK_BLOCKS`] minus this.
    #[serde(default = "default_fork_margin_blocks")]
    pub fork_margin_blocks: u32,
    /// Send no warm call at all (a host that forks often enough, or a test).
    #[serde(default)]
    pub never_warm: bool,
    /// The seed script the baseline plays before its forks are handed to the
    /// upstream model (`FM-AREQ36`, "The seeded start";
    /// [`crate::manager_seed`]). A baseline with a script answers its first
    /// turns with the script's steps, then its hand-off turn, and every later
    /// turn with [`FEED_REPLY_TEXT`], as a baseline without one does from the
    /// start. Only role `baseline` may carry one; absent otherwise, so a spec
    /// without it reads as it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<crate::manager_seed::SeedScript>,
}

fn default_fork_margin_blocks() -> u32 {
    DEFAULT_FORK_MARGIN_BLOCKS
}

/// Whether `dir` is an absolute path without `.` or `..` segments: the one
/// rule for a feed state directory, shared by [`ManagerFeedSpec::validated`]
/// and the Manager host's launch setting.
pub fn is_normal_state_dir(dir: &std::path::Path) -> bool {
    // `Path::components` drops an interior or trailing `.`, so the segments
    // are read from the text as well.
    let plain_segments = dir
        .to_string_lossy()
        .split(['/', '\\'])
        .all(|segment| segment != "." && segment != "..");
    dir.is_absolute()
        && plain_segments
        && dir.components().all(|component| {
            !matches!(
                component,
                std::path::Component::CurDir | std::path::Component::ParentDir
            )
        })
}

/// Why a [`ManagerFeedSpec`] is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidManagerFeedSpec {
    /// The baseline conversation is not a UUID (Claude Code's session ids are).
    #[error("the baseline conversation {0:?} is not a UUID")]
    Conversation(String),
    /// A host spec names a conversation: its sessions are registered instead.
    #[error("a host feed spec names no baseline conversation; its sessions are registered")]
    HostConversation,
    /// The fork's own conversation is not a UUID, is the baseline's, or is on
    /// a spec whose role is not `fork`.
    #[error(
        "the fork conversation {0:?} must be a UUID other than the baseline's, on a fork spec only"
    )]
    ForkConversation(String),
    /// The state directory is not an absolute, normal path.
    #[error("the feed state directory {0:?} is not an absolute path without `.` or `..`")]
    StateDir(PathBuf),
    /// A seed script on a spec whose role is not `baseline`, or one that is
    /// invalid.
    #[error("the seed script: {0}")]
    Seed(String),
    /// The margin leaves no room under the lookback.
    #[error(
        "the fork margin {0} leaves no room under the {ANTHROPIC_CACHE_LOOKBACK_BLOCKS}-block lookback"
    )]
    Margin(u32),
}

impl ManagerFeedSpec {
    /// Parse and validate a spec from its JSON text (the `--manager-feed`
    /// launcher option); the error says what is wrong, without echoing the
    /// text.
    pub fn from_json(raw: &str) -> Result<Self, String> {
        let spec: Self = serde_json::from_str(raw)
            .map_err(|error| format!("not a Manager feed spec: {error}"))?;
        spec.validated().map_err(|error| error.to_string())
    }

    /// Check the spec, and canonicalize the conversation (and a fork's own
    /// conversation) to the lowercase hyphenated spelling Claude Code sends in
    /// `X-Claude-Code-Session-Id`. A host's spec names no conversation.
    pub fn validated(mut self) -> Result<Self, InvalidManagerFeedSpec> {
        if self.role == ManagerFeedRole::Host {
            if !self.baseline_conversation.trim().is_empty() {
                return Err(InvalidManagerFeedSpec::HostConversation);
            }
            self.baseline_conversation.clear();
        } else {
            self.baseline_conversation = canonical_conversation(&self.baseline_conversation)
                .ok_or_else(|| {
                    InvalidManagerFeedSpec::Conversation(self.baseline_conversation.clone())
                })?;
        }
        if let Some(fork) = self.fork_conversation.take() {
            let canonical = canonical_conversation(&fork)
                .filter(|id| {
                    self.role == ManagerFeedRole::Fork && *id != self.baseline_conversation
                })
                .ok_or(InvalidManagerFeedSpec::ForkConversation(fork))?;
            self.fork_conversation = Some(canonical);
        }
        if !is_normal_state_dir(&self.state_dir) {
            return Err(InvalidManagerFeedSpec::StateDir(self.state_dir));
        }
        if self.fork_margin_blocks >= ANTHROPIC_CACHE_LOOKBACK_BLOCKS {
            return Err(InvalidManagerFeedSpec::Margin(self.fork_margin_blocks));
        }
        if let Some(seed) = &self.seed {
            if self.role != ManagerFeedRole::Baseline {
                return Err(InvalidManagerFeedSpec::Seed(
                    "only a baseline plays a seed script".into(),
                ));
            }
            let seed = seed
                .clone()
                .validated()
                .map_err(|error| InvalidManagerFeedSpec::Seed(error.to_string()))?;
            // Not played yet (FM20 v1): a fork's watches are the first-response
            // monitor bootstrap's. Refused, so a list is never dropped silently.
            if !seed.watches.is_empty() {
                return Err(InvalidManagerFeedSpec::Seed(
                    "watches are not played yet; arm them with the monitor bootstrap".into(),
                ));
            }
        }
        Ok(self)
    }

    /// The most blocks a baseline may hold beyond what the provider cached
    /// before its next fork would fall out of the lookback.
    pub fn uncached_budget_blocks(&self) -> u32 {
        ANTHROPIC_CACHE_LOOKBACK_BLOCKS.saturating_sub(self.fork_margin_blocks)
    }
}

/// `id` as a UUID in the lowercase hyphenated spelling Claude Code sends in
/// `X-Claude-Code-Session-Id`, or `None` when it is not a UUID.
pub fn canonical_conversation(id: &str) -> Option<String> {
    uuid::Uuid::parse_str(id.trim()).ok().map(|id| id.hyphenated().to_string())
}

/// One session of a long-lived host ([`ManagerFeedRole::Host`]), as the host
/// registers it ([`register_host_session`]) and the stage reads it
/// ([`read_host_session`]). Ids are agent conversation ids (UUIDs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostSession {
    /// A baseline: its own top-level Messages turns are answered.
    Baseline {
        /// The session's conversation id.
        conversation: String,
    },
    /// A fork of `baseline`: forwarded, and its first turn advances the
    /// baseline's cache record.
    Fork {
        /// The fork's own conversation id.
        conversation: String,
        /// The baseline it forks.
        baseline: String,
    },
}

impl HostSession {
    /// The session's own conversation id.
    pub fn conversation(&self) -> &str {
        match self {
            Self::Baseline { conversation } | Self::Fork { conversation, .. } => conversation,
        }
    }

    /// The registration with its ids canonical, or why it is refused: an id
    /// that is not a UUID, or a fork of itself.
    fn canonical(&self) -> std::io::Result<Self> {
        let canonical = |id: &str| {
            canonical_conversation(id).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("the conversation {id:?} is not a UUID"),
                )
            })
        };
        match self {
            Self::Baseline { conversation } => Ok(Self::Baseline {
                conversation: canonical(conversation)?,
            }),
            Self::Fork {
                conversation,
                baseline,
            } => {
                let (conversation, baseline) = (canonical(conversation)?, canonical(baseline)?);
                if conversation == baseline {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "a fork cannot be its own baseline",
                    ));
                }
                Ok(Self::Fork {
                    conversation,
                    baseline,
                })
            }
        }
    }
}

/// The directory under a host's state directory that holds its session
/// registrations.
pub const HOST_SESSIONS_DIR: &str = "sessions";

/// Where the registration of `conversation` (canonical) lives.
fn host_session_path(state_dir: &Path, conversation: &str) -> PathBuf {
    state_dir.join(HOST_SESSIONS_DIR).join(format!("{conversation}.json"))
}

/// Register one session of a long-lived host with its feed stage
/// (`specs/Active-Proxy.md` § "Journal-feed turns", long-lived host): after
/// `session/new` or `session/fork`, and before the session's first prompt.
/// `state_dir` is the host spec's. It writes
/// `<state_dir>/sessions/<conversation>.json` (the canonical lowercase UUID)
/// atomically, mode `0600`, so the stage reads the old or the new
/// registration, never part of one. Registering a session again replaces its
/// registration. The stage never removes one; the host may delete the file
/// when it closes the session.
///
/// Fails with `InvalidInput` for an id that is not a UUID, a fork of itself or
/// a state directory that is not absolute and normal; otherwise with the
/// filesystem's error.
pub fn register_host_session(state_dir: &Path, session: &HostSession) -> std::io::Result<()> {
    use std::io::Write as _;
    if !is_normal_state_dir(state_dir) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "the feed state directory {} is not an absolute path without `.` or `..`",
                state_dir.display()
            ),
        ));
    }
    let session = session.canonical()?;
    let path = host_session_path(state_dir, session.conversation());
    let dir = state_dir.join(HOST_SESSIONS_DIR);
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(&dir)?;
    let temporary = dir.join(format!(
        ".{}.{}.tmp",
        session.conversation(),
        uuid::Uuid::new_v4().simple()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let write = || -> std::io::Result<()> {
        let mut file = options.open(&temporary)?;
        file.write_all(&serde_json::to_vec(&session).map_err(std::io::Error::other)?)?;
        file.sync_all()?;
        std::fs::rename(&temporary, &path)
    };
    let result = write();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// The registration of the session `id` under a host's `state_dir`:
/// `Ok(None)` when the session is not registered (an id that is not a UUID,
/// or no file), and an error when a file exists but cannot be read, does not
/// parse or names another session. The stage refuses a request whose
/// registration errs rather than forward it: the session may be a baseline
/// whose feed turn must never reach the model.
pub fn read_host_session(state_dir: &Path, id: &str) -> std::io::Result<Option<HostSession>> {
    let Some(id) = canonical_conversation(id) else {
        return Ok(None);
    };
    let bytes = match std::fs::read(host_session_path(state_dir, &id)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let invalid = |reason: String| std::io::Error::new(std::io::ErrorKind::InvalidData, reason);
    let session = serde_json::from_slice::<HostSession>(&bytes)
        .map_err(|error| invalid(format!("the registration of {id} does not parse: {error}")))?
        .canonical()?;
    if session.conversation() != id {
        return Err(invalid(format!(
            "the registration of {id} names another session"
        )));
    }
    Ok(Some(session))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(conversation: &str, dir: &str) -> ManagerFeedSpec {
        ManagerFeedSpec {
            role: ManagerFeedRole::Baseline,
            baseline_conversation: conversation.into(),
            fork_conversation: None,
            state_dir: dir.into(),
            fork_margin_blocks: DEFAULT_FORK_MARGIN_BLOCKS,
            never_warm: false,
            seed: None,
        }
    }

    #[test]
    fn the_conversation_is_canonicalized_and_must_be_a_uuid() {
        let valid = spec("6F9A1C2E-1111-4222-8333-944455556666", "/tmp/feed")
            .validated()
            .expect("valid");
        assert_eq!(
            valid.baseline_conversation,
            "6f9a1c2e-1111-4222-8333-944455556666"
        );
        assert!(matches!(
            spec("baseline", "/tmp/feed").validated(),
            Err(InvalidManagerFeedSpec::Conversation(_))
        ));
    }

    #[test]
    fn the_state_dir_must_be_absolute_and_normal() {
        let id = "6f9a1c2e-1111-4222-8333-944455556666";
        assert!(spec(id, "feed").validated().is_err());
        assert!(spec(id, "/tmp/../etc").validated().is_err());
        assert!(spec(id, "/tmp/feed").validated().is_ok());
    }

    #[test]
    fn the_margin_must_leave_room_and_defaults_from_json() {
        let id = "6f9a1c2e-1111-4222-8333-944455556666";
        let mut wide = spec(id, "/tmp/feed");
        wide.fork_margin_blocks = ANTHROPIC_CACHE_LOOKBACK_BLOCKS;
        assert!(matches!(
            wide.validated(),
            Err(InvalidManagerFeedSpec::Margin(_))
        ));
        let parsed: ManagerFeedSpec = serde_json::from_str(&format!(
            r#"{{"role":"fork","baseline_conversation":"{id}","state_dir":"/tmp/feed"}}"#
        ))
        .expect("parses");
        assert_eq!(parsed.role, ManagerFeedRole::Fork);
        assert_eq!(parsed.fork_margin_blocks, DEFAULT_FORK_MARGIN_BLOCKS);
        assert_eq!(parsed.uncached_budget_blocks(), 15);
        assert!(!parsed.never_warm);
    }

    #[test]
    fn a_spec_arrives_as_json_validated_and_canonical() {
        let spec = ManagerFeedSpec::from_json(
            r#"{"role":"baseline","baseline_conversation":"6F9A1C2E-1111-4222-8333-944455556666","state_dir":"/tmp/feed"}"#,
        )
        .expect("valid");
        assert_eq!(
            spec.baseline_conversation,
            "6f9a1c2e-1111-4222-8333-944455556666"
        );
        assert!(ManagerFeedSpec::from_json("{").is_err());
        assert!(
            ManagerFeedSpec::from_json(
                r#"{"role":"fork","baseline_conversation":"x","state_dir":"/tmp/feed"}"#
            )
            .is_err()
        );
    }

    /// A fork spec names its own conversation, canonical, and round-trips
    /// through the JSON the launcher is handed; a spec without one has none
    /// and serializes without the field. Another role, a non-UUID or the
    /// baseline's own id is refused.
    #[test]
    fn a_fork_spec_may_name_its_own_conversation() {
        let baseline = "6f9a1c2e-1111-4222-8333-944455556666";
        let fork = "0e9d7c6b-5a49-4382-a170-ffeeddccbbaa";
        let named = ManagerFeedSpec::from_json(&format!(
            r#"{{"role":"fork","baseline_conversation":"{baseline}","fork_conversation":"{}","state_dir":"/tmp/feed"}}"#,
            fork.to_uppercase()
        ))
        .expect("a fork spec naming F");
        assert_eq!(named.fork_conversation.as_deref(), Some(fork));
        let again = ManagerFeedSpec::from_json(&serde_json::to_string(&named).expect("serializes"))
            .expect("round trip");
        assert_eq!(again, named);

        let unnamed = ManagerFeedSpec::from_json(&format!(
            r#"{{"role":"fork","baseline_conversation":"{baseline}","state_dir":"/tmp/feed"}}"#
        ))
        .expect("a fork spec naming none");
        assert_eq!(unnamed.fork_conversation, None);
        assert!(
            !serde_json::to_string(&unnamed).unwrap().contains("fork_conversation"),
            "absent, not null"
        );

        for (role, id) in [
            ("baseline", fork),
            ("fork", baseline),
            ("fork", "not-an-id"),
        ] {
            assert!(
                matches!(
                    ManagerFeedSpec::from_json(&format!(
                        r#"{{"role":"{role}","baseline_conversation":"{baseline}","fork_conversation":"{id}","state_dir":"/tmp/feed"}}"#
                    )),
                    Err(error) if error.contains("fork conversation")
                ),
                "{role} {id}"
            );
        }
    }

    #[test]
    fn a_host_spec_names_no_conversation() {
        let host = ManagerFeedSpec::from_json(r#"{"role":"host","state_dir":"/tmp/feed"}"#)
            .expect("a host spec");
        assert_eq!(host.role, ManagerFeedRole::Host);
        assert_eq!(host.baseline_conversation, "");
        assert!(
            ManagerFeedSpec::from_json(
                r#"{"role":"host","baseline_conversation":"6f9a1c2e-1111-4222-8333-944455556666","state_dir":"/tmp/feed"}"#
            )
            .is_err()
        );
        assert!(ManagerFeedSpec::from_json(r#"{"role":"host","state_dir":"feed"}"#).is_err());
        // The other roles still need their conversation.
        assert!(
            ManagerFeedSpec::from_json(r#"{"role":"baseline","state_dir":"/tmp/feed"}"#).is_err()
        );
        assert!(ManagerFeedSpec::from_json(r#"{"role":"fork","state_dir":"/tmp/feed"}"#).is_err());
    }

    /// A seed script rides on a baseline's spec only, validated with it;
    /// watches are refused until the stage plays them.
    #[test]
    fn a_seed_script_is_a_baselines_and_carries_no_watches_yet() {
        let id = "6f9a1c2e-1111-4222-8333-944455556666";
        let seed = r#"{"version":1,"agent":"claude","steps":[{"calls":[{"name":"Read","input":{"file_path":"/w/a.md"}}]}],"handoff":{"text":"Seeded."}}"#;
        let with = |role: &str, seed: &str| {
            ManagerFeedSpec::from_json(&format!(
                r#"{{"role":"{role}","baseline_conversation":"{id}","state_dir":"/tmp/feed","seed":{seed}}}"#
            ))
        };
        let seeded = with("baseline", seed).expect("a seeded baseline");
        assert_eq!(seeded.seed.as_ref().map(|seed| seed.steps.len()), Some(1));
        let again = ManagerFeedSpec::from_json(&serde_json::to_string(&seeded).unwrap()).unwrap();
        assert_eq!(again, seeded);
        assert!(with("fork", seed).is_err_and(|error| error.contains("seed")));
        let watched = seed.replace(
            r#""handoff""#,
            r#""watches":[{"name":"Bash","input":{"command":"ah agent notifications"}}],"handoff""#,
        );
        assert!(with("baseline", &watched).is_err_and(|error| error.contains("watches")));
        assert!(
            with(
                "baseline",
                &seed.replace(r#""version":1"#, r#""version":2"#)
            )
            .is_err()
        );
        assert!(
            !serde_json::to_string(&spec(id, "/tmp/feed")).unwrap().contains("seed"),
            "absent, not null"
        );
    }

    const FORK_ID: &str = "0e9d7c6b-5a49-4382-a170-ffeeddccbbaa";

    #[test]
    fn a_registration_is_written_canonical_and_read_back_by_its_own_id() {
        let dir = tempfile::tempdir().expect("tempdir");
        let id = "6f9a1c2e-1111-4222-8333-944455556666";
        register_host_session(
            dir.path(),
            &HostSession::Baseline {
                conversation: id.to_ascii_uppercase(),
            },
        )
        .expect("registered");
        let path = dir.path().join("sessions").join(format!("{id}.json"));
        assert!(path.is_file(), "named by the canonical id");
        let expected = HostSession::Baseline {
            conversation: id.into(),
        };
        assert_eq!(
            read_host_session(dir.path(), id).expect("read"),
            Some(expected.clone())
        );
        assert_eq!(
            read_host_session(dir.path(), &id.to_ascii_uppercase()).expect("read"),
            Some(expected)
        );
        assert_eq!(
            read_host_session(dir.path(), FORK_ID).expect("read"),
            None,
            "not registered"
        );
        assert_eq!(
            read_host_session(dir.path(), "../x").expect("read"),
            None,
            "not a UUID"
        );
        // A fork, registering over nothing; re-registration replaces.
        let fork = HostSession::Fork {
            conversation: FORK_ID.into(),
            baseline: id.into(),
        };
        register_host_session(dir.path(), &fork).expect("registered");
        assert_eq!(
            read_host_session(dir.path(), FORK_ID).expect("read"),
            Some(fork)
        );
        // A file naming another session, or one that does not parse, is an
        // error, not "unregistered": the stage refuses the request.
        std::fs::write(
            dir.path().join("sessions").join(format!("{FORK_ID}.json")),
            format!(r#"{{"role":"baseline","conversation":"{id}"}}"#),
        )
        .expect("write");
        assert!(read_host_session(dir.path(), FORK_ID).is_err());
        std::fs::write(
            dir.path().join("sessions").join(format!("{FORK_ID}.json")),
            b"{",
        )
        .expect("write");
        assert!(read_host_session(dir.path(), FORK_ID).is_err());
        let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("sessions"))
            .expect("dir")
            .map(|entry| entry.expect("entry").file_name())
            .filter(|name| name.to_string_lossy().starts_with('.'))
            .collect();
        assert!(leftovers.is_empty(), "no temporary left: {leftovers:?}");
    }

    #[test]
    fn a_bad_registration_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let id = "6f9a1c2e-1111-4222-8333-944455556666";
        let refused = |state_dir: &Path, session: HostSession| {
            register_host_session(state_dir, &session).expect_err("refused").kind()
        };
        assert_eq!(
            refused(
                dir.path(),
                HostSession::Baseline {
                    conversation: "baseline".into()
                }
            ),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            refused(
                dir.path(),
                HostSession::Fork {
                    conversation: id.into(),
                    baseline: id.to_ascii_uppercase()
                }
            ),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            refused(
                Path::new("feed"),
                HostSession::Baseline {
                    conversation: id.into()
                }
            ),
            std::io::ErrorKind::InvalidInput
        );
        assert!(!dir.path().join("sessions").exists(), "nothing written");
    }

    #[cfg(unix)]
    #[test]
    fn a_registration_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let id = "6f9a1c2e-1111-4222-8333-944455556666";
        register_host_session(
            dir.path(),
            &HostSession::Baseline {
                conversation: id.into(),
            },
        )
        .expect("registered");
        let mode =
            |path: &Path| std::fs::metadata(path).expect("stat").permissions().mode() & 0o777;
        assert_eq!(
            mode(&dir.path().join("sessions").join(format!("{id}.json"))),
            0o600
        );
        assert_eq!(mode(&dir.path().join("sessions")), 0o700);
    }

    #[test]
    fn the_state_dir_refuses_dot_segments_anywhere() {
        let id = "6f9a1c2e-1111-4222-8333-944455556666";
        for dir in [
            "/tmp/./feed",
            "/tmp/feed/.",
            "/./tmp",
            "/tmp/feed/..",
            "/tmp/../x",
        ] {
            assert!(spec(id, dir).validated().is_err(), "{dir}");
        }
        assert!(spec(id, "/tmp/feed.d/.hidden").validated().is_ok());
    }
}
