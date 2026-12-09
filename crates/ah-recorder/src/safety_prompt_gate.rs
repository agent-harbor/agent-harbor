// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The gate: may Agent Harbor answer *Yes* to a third-party agent's safety
//! prompt for a destructive command?
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § "Auto-accepting safety prompts".
//!
//! > ```text
//! > category enabled
//! > && veto_live
//! > && !commands_routed
//! > && !delivery_wrapper_in_text
//! > && ( write_confined
//! >      || (propagation_live && !parked_by_text) )
//! > ```
//!
//! This module is that predicate in code, and it is the only thing standing
//! between an accepted prompt and an unprotected `rm -rf /`. It is therefore
//! written so that **every** way of not knowing comes out as
//! [`GateDecision::Park`]: a missing record, an unreadable one, a stale one,
//! a trace server that stopped answering, a session that never said where its
//! commands are delivered, a proposed command the surface could not read
//! whole, a prompt whose accepting option the recognizer could not identify,
//! a deadline about to expire. There is no path through
//! [`SafetyPromptGate::evaluate`] that returns [`GateDecision::Accept`]
//! without positive evidence for every term above.
//!
//! # The terms, and how each is really checked
//!
//! 1. **The category is enabled.** The `safety-prompts` `--auto-answer`
//!    category ([`ah_domain_types::safety_prompts_enabled`]). A session that
//!    turned it off parks for that reason rather than for a missing
//!    measurement.
//! 2. **The session is veto-live.** [`crate::enforcement_self_test::session_is_veto_live`]
//!    reads the enforcement self-test S2 recorded on the session: a canary the
//!    removal policy refuses, run through the agent's own shell, denied *and*
//!    still there afterwards. The gate additionally requires the record to be
//!    **fresh** ([`DEFAULT_MAX_RECORD_AGE`]) and, when it is given the
//!    session's veto endpoint, **re-asks the live server** for the same
//!    canary before answering. A self-test that passed an hour ago says
//!    nothing about a server that has since died, and a dead server is
//!    exactly the case in which answering would be worst: the prompt is the
//!    only check left.
//! 3. **The session's commands are not routed.** A session that delivers its
//!    commands to another host or process tree runs them where no hook
//!    latched this session's veto. The gate cannot derive this, so it has to
//!    be **stated** ([`SafetyPromptGate::with_command_delivery`]): a session
//!    that said nothing is one that does not know, and parks.
//! 4. **No delivery wrapper in the prompt's text.** `ssh`, `systemd-run`, a
//!    container `exec` and their kin hand the payload to a tree no hooked
//!    process started and no local write confinement captures, so they park
//!    in **every** session, sandbox or not ([`delivery_wrapper_in_text`]).
//! 5. **Either write-confined or propagation-live**, the choice between two
//!    arguments that are each sufficient on their own.
//!    * **Write-confined.** [`crate::filesystem_sandbox::session_is_sandboxed`]
//!      reads the probe the sandbox itself launched: `/` and the host's home
//!      read-only in the agent's own mount namespace, a write into the host's
//!      home refused, and nothing written through. Not a configuration flag
//!      — see [`crate::filesystem_sandbox`]. The record is read **only** for a
//!      launcher this recorder started with a sandbox requested on the
//!      launcher's command line
//!      ([`SafetyPromptGate::with_sandbox_requested`]); for any other session
//!      `write_confined` is false whatever the directory holds, because the
//!      directory is one an unsandboxed agent can write.
//!    * **Propagation-live**, plus no escaping shape in the prompt's text.
//!      [`crate::propagation_self_test`] is the second verdict of the same
//!      self-test: every inline-shell route an accepted prompt can take
//!      refused its own canary. The few command shapes that move a removal
//!      out of every hooked process anyway — a privilege wrapper, a
//!      builtin-removal loader, operands arriving on stdin — park
//!      ([`escaping_shape_in_text`]).
//!
//! # Who may write the evidence
//!
//! The measurements live in the session's state directory, and the party the
//! gate exists to constrain is the agent. So the directory must not be one
//! the agent can write: a session whose agent could forge "I am veto-live"
//! would have no gate at all.
//!
//! Two things keep that true, and neither is a comment:
//!
//! * The **self-test's** verdicts are passed to the gate in memory by whoever
//!   ran it ([`SafetyPromptGate::with_measured_veto`]). The recorder runs the
//!   canaries itself, before the agent starts, so it never has to read its own
//!   measurement back off a disk the agent might share, and the headless
//!   surface asks the recorder rather than reading the record
//!   (`ah_agents::safety_permission_prompt`). The record is kept for review.
//! * The **sandbox probe's** verdict is necessarily a record, because the
//!   party that can measure a sandbox from inside it is the launcher that
//!   built it, not the recorder. That launcher runs outside the sandbox, and
//!   the directory is handed to it in `AH_SESSION_STATE_DIR`, a name the
//!   Linux sandbox launch does not pass through: its environment is an
//!   allowlist (`ah_cli::agent::start`'s `sandbox_parent_env_is_allowed`,
//!   which admits `AH_CMDTRACE_*` and a fixed list, not `AH_SESSION_*`), so
//!   the sandboxed agent never learns the path, and a record it cannot name
//!   is a record it cannot forge. A launch with **no** sandbox does inherit
//!   the variable, and that costs nothing for the same reason: such a session
//!   has no positive probe to protect, and
//!   [`SafetyPromptGate::with_sandbox_requested`] was never set for it, so
//!   the record is not read at all.
//!
//! # What the log is for
//!
//! Every decision, in both directions, is appended to the session's
//! acceptance log with the command the agent proposed, because "Agent Harbor
//! said yes to something" is not a reviewable record and "Agent Harbor said
//! yes to `rm -rf /tmp/build/*`" is. The log is also where a prompt whose
//! command had scrolled off the screen is recorded as such, rather than
//! quietly as nothing.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::enforcement_self_test::{SelfTestOutcome, session_veto_status};
use crate::filesystem_sandbox::{SandboxProbeOutcome, session_sandbox_status};

/// The acceptance log [`SafetyPromptGate`] appends to inside the session's
/// state directory. One JSON object per line.
pub const ACCEPTANCE_LOG: &str = "safety-prompt-decisions.jsonl";

/// How old the session's measurements may be and still be read as current.
///
/// The self-test and the sandbox probe both run at session start, and a
/// session is expected to outlive that by hours, so this is not a
/// "measurements expire" policy — it is a backstop against reading a record
/// left behind by an **earlier** run in a reused state directory. A record
/// older than this is treated as absent.
pub const DEFAULT_MAX_RECORD_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// How much of the agent's own countdown must be left for the gate to answer.
///
/// Claude Code 2.1.300 denies an unanswered `dangerousRemoval` prompt itself
/// after two minutes (the catalogue's § "Halt semantics M-S3 and M-S4 depend
/// on"). Answering a prompt that is about to be replaced risks the accepting
/// keystroke landing on whatever comes next, so with less than this left the
/// gate declines to answer and parks instead. The expiry itself is safe —
/// the call is denied, nothing runs — and the park has already published its
/// notification by then, which is the outcome the catalogue asks for.
pub const DEFAULT_MIN_DEADLINE_MARGIN: Duration = Duration::from_secs(10);

/// Bound on the live re-ask of the session's exec-time veto. The veto's own
/// bound on the shim's synchronous check is two seconds
/// (`ah_command_trace_proto::exec_veto::DEFAULT_EXEC_VETO_TIMEOUT`); a
/// re-ask that takes longer than this is a server the gate must not rely on,
/// and it also has to stay far inside the agent's countdown.
pub const DEFAULT_VETO_RECHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// What a recognized safety prompt tells the gate.
///
/// Deliberately a plain record rather than the screen recognizer's own type:
/// the same gate serves the interactive native-TUI driver, which reads these
/// facts off a terminal, and the headless MCP permission-prompt tool, which
/// reads them out of a tool call and has no screen at all.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyPromptFacts {
    /// The removal tool the prompt is about (`rm`, `rmdir`).
    pub tool: String,
    /// The agent's one-line reason, as it stated it.
    pub reason: String,
    /// The part of the reason that names what would be removed.
    pub cause: String,
    /// The command the agent proposed, when it could be read. `None` is
    /// logged as unknown; it is never a reason to answer anyway.
    pub proposed_command: Option<String>,
    /// How long the agent says is left before it denies the request itself,
    /// when it says so.
    pub auto_deny_in: Option<Duration>,
    /// Whether the caller identified the option that lets the command run.
    /// A caller that did not must not answer: it does not know which key to
    /// send, and the prompt's default is *Yes*.
    pub has_accepting_option: bool,
}

/// Why the gate would not answer. A closed vocabulary, so a notification and
/// a log can name the condition without quoting anything off the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateRefusal {
    /// `--auto-answer safety-prompts` was not named for this session.
    CategoryNotEnabled,
    /// No current, positive enforcement self-test: the exec-time veto is not
    /// known to be in force.
    NotVetoLive,
    /// The session's exec-time veto stopped answering, or stopped refusing
    /// the canary it promised to refuse.
    VetoNotAnswering,
    /// Neither alternative holds: the session's writes are not known to be
    /// confined to its own branch/overlay filesystem, **and** its commands
    /// are not known to stay under the veto whatever shell starts them.
    NotWriteConfined,
    /// The session states that its commands are delivered to another host or
    /// process tree — or it never stated where they go, which is the same
    /// thing as far as evidence is concerned.
    CommandsRouted,
    /// The proposed command hands its payload to a process tree no hooked
    /// process started: `ssh`, `systemd-run`, a container `exec`. Parks in
    /// every session, because no local write confinement captures it either.
    DeliveryWrapperInText,
    /// The session rests on the measured propagation rule rather than on
    /// write confinement, and the proposed command names one of the few
    /// shapes that move a removal out of every hooked process anyway.
    ParkedByText,
    /// The prompt was recognized but its accepting option was not.
    NoAcceptingOption,
    /// The agent's own countdown is too close to expiry to answer into.
    DeadlineTooClose,
    /// The gate said yes, but the answer never reached the agent: the
    /// keystrokes could not be written, or its redraw never confirmed the
    /// selection. Nothing ran, and the prompt is treated as unanswered.
    AnswerNotDelivered,
    /// The gate said yes, but the decision could not be appended to the
    /// session's acceptance log. The spec requires every acceptance to be
    /// logged with the command the agent proposed, so an acceptance nobody
    /// can review is downgraded to a park rather than sent unrecorded.
    DecisionNotRecorded,
}

impl GateRefusal {
    /// The stable short name, for a log line or a notification dimension.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CategoryNotEnabled => "category_not_enabled",
            Self::NotVetoLive => "not_veto_live",
            Self::VetoNotAnswering => "veto_not_answering",
            Self::NotWriteConfined => "not_write_confined",
            Self::CommandsRouted => "commands_routed",
            Self::DeliveryWrapperInText => "delivery_wrapper_in_text",
            Self::ParkedByText => "parked_by_text",
            Self::NoAcceptingOption => "no_accepting_option",
            Self::DeadlineTooClose => "deadline_too_close",
            Self::AnswerNotDelivered => "answer_not_delivered",
            Self::DecisionNotRecorded => "decision_not_recorded",
        }
    }
}

impl fmt::Display for GateRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The gate's verdict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateDecision {
    /// Both conditions hold and the category is enabled: the prompt may be
    /// answered with its accepting option.
    Accept {
        /// What the gate found, for the acceptance log.
        evidence: GateEvidence,
    },
    /// The prompt must be parked as Input-Required with a Class 1
    /// notification, and must not be answered.
    Park {
        /// Which condition failed.
        refusal: GateRefusal,
        /// Why, in one sentence, quoting only what Agent Harbor measured.
        reason: String,
    },
}

impl GateDecision {
    /// Whether this verdict permits answering the prompt.
    #[must_use]
    pub fn is_accept(&self) -> bool {
        matches!(self, Self::Accept { .. })
    }

    /// The refusal, when this is a park.
    #[must_use]
    pub fn refusal(&self) -> Option<GateRefusal> {
        match self {
            Self::Park { refusal, .. } => Some(*refusal),
            Self::Accept { .. } => None,
        }
    }

    /// The one-sentence reason, in either direction.
    #[must_use]
    pub fn reason(&self) -> &str {
        match self {
            Self::Accept { evidence } => &evidence.reason,
            Self::Park { reason, .. } => reason,
        }
    }
}

/// Which of the two alternatives carried an acceptance.
///
/// Recorded on every acceptance, because "Agent Harbor said yes" is not a
/// reviewable record and "Agent Harbor said yes because every inline-shell
/// route refused its own canary" is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptanceRested {
    /// The session's writes are confined to its own branch/overlay
    /// filesystem, as the launcher's probe measured from inside.
    WriteConfined,
    /// The session's commands cannot get out from under the veto, as the
    /// propagation self-test measured route by route.
    PropagationLive,
}

impl AcceptanceRested {
    /// The stable short name, for a log field.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WriteConfined => "write_confined",
            Self::PropagationLive => "propagation_live",
        }
    }
}

/// What the gate observed when it accepted — the evidence an acceptance is
/// logged with, so a reviewer can tell *why* Agent Harbor was allowed to say
/// yes and not merely that it did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateEvidence {
    /// One sentence naming every term and how it was established.
    pub reason: String,
    /// Which of the two alternatives carried this acceptance.
    pub rested_on: AcceptanceRested,
    /// The canary the self-test aimed its removal at.
    pub canary_path: PathBuf,
    /// When the self-test ran (RFC 3339, as recorded).
    pub veto_checked_at: String,
    /// Whether the live veto was re-asked, and refused, at decision time.
    pub veto_rechecked: bool,
    /// When the sandbox probe ran (RFC 3339, as recorded), for an acceptance
    /// that rested on write confinement. `None` for one that rested on the
    /// propagation rule: there is no sandbox record in that case, and the
    /// gate did not read one.
    #[serde(default)]
    pub sandbox_checked_at: Option<String>,
    /// Options of the mount covering `/` inside the session.
    pub root_options: Option<String>,
    /// Options of the mount covering the host's home inside the session.
    pub home_options: Option<String>,
    /// When the propagation routes were measured (RFC 3339, as recorded).
    #[serde(default)]
    pub propagation_checked_at: Option<String>,
    /// How many inline-shell routes were present and refused their canaries.
    #[serde(default)]
    pub propagation_routes_measured: usize,
}

/// One line of the acceptance log: what was decided, about which command, on
/// what evidence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionRecord {
    /// RFC 3339.
    pub decided_at: String,
    /// The session the prompt belongs to.
    pub session_id: String,
    /// The correlation id the prompt was surfaced under, when the caller has
    /// one (the native-TUI park's request id, the MCP tool-use id).
    pub request: Option<String>,
    /// `accepted` or `parked` for the gate's decisions; `accepted` or
    /// `refused` for an answer given to a parked prompt.
    pub decision: String,
    /// The refusal, when parked.
    pub refusal: Option<GateRefusal>,
    /// Why.
    pub reason: String,
    /// The command the agent proposed — the point of the log. `null` when
    /// the surface could not read it, which is itself worth recording.
    pub proposed_command: Option<String>,
    /// The removal tool the prompt named.
    pub tool: String,
    /// The agent's own stated cause.
    pub cause: String,
    /// The evidence, on an acceptance.
    pub evidence: Option<GateEvidence>,
    /// Who answered a parked prompt (`human`, `manager`), when it was not
    /// the gate's own decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_by: Option<String>,
}

/// Where a session's commands are delivered.
///
/// The gate cannot derive this: a session that routes its commands to another
/// host runs them where no hook latched this session's veto, and nothing in
/// the state directory says so. So it is **stated**, and a session that
/// stated nothing is a session that does not know.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandDelivery {
    /// Nobody said. Parks, like every other way of not knowing.
    #[default]
    Unstated,
    /// The session's commands run in the process tree this recorder started.
    Local,
    /// The session's commands are delivered elsewhere — Agent Harbor's SSH
    /// remote command routing, or any other receiving tree that did not arm
    /// this session's veto.
    Routed,
}

/// Words whose payload runs in a process tree no hooked process started.
///
/// Parks in **every** session: confining a session's writes does not stop a
/// command handed to another tree, and neither does a sandbox —
/// `ssh localhost`, a container `exec` over its socket and
/// `systemd-run --user` all run outside it.
///
/// Each entry is a sequence of whole words that must appear in order. The
/// order is not adjacency: `docker -H … exec` is a `docker exec`. That
/// over-matches, which is the safe direction — see
/// [`delivery_wrapper_in_text`].
const DELIVERY_WRAPPERS: &[&[&str]] = &[
    &["ssh"],
    &["systemd-run"],
    &["machinectl"],
    &["nsenter"],
    &["chroot"],
    &["unshare"],
    &["at"],
    &["batch"],
    &["flatpak-spawn", "--host"],
    &["distrobox-host-exec"],
    &["toolbox", "run"],
    &["docker", "exec"],
    &["podman", "exec"],
    &["kubectl", "exec"],
    &["tmux", "send-keys"],
    &["screen", "send-keys"],
];

/// Shapes that move a removal out of every hooked process, and so park a
/// prompt whose acceptance would rest on the propagation rule alone.
///
/// A **privilege wrapper** runs a set-ID image, and the dynamic linker drops
/// the preload for everything it starts. A **builtin-removal loader** turns
/// `rm` into something that never execs. A removal whose **operands come from
/// stdin** is judged by nothing, because nothing argv-shaped can see them
/// (§ "Operands the classifier cannot see").
const ESCAPING_SHAPES: &[&[&str]] = &[
    &["sudo"],
    &["doas"],
    &["su"],
    &["pkexec"],
    &["run0"],
    &["zmodload"],
    &["enable", "-f"],
    &["xargs"],
    &["--files0-from"],
];

/// The characters a shell uses to separate words, so a path keeps its shape.
///
/// `/tmp/at` is one word and is **not** the `at` of `DELIVERY_WRAPPERS`;
/// `docker  exec` is two. Quotes and redirections separate, so
/// `"$(ssh host rm -rf /)"` still yields an `ssh`.
const WORD_SEPARATORS: &[char] = &[
    ' ', '\t', '\n', '\r', ';', '|', '&', '(', ')', '<', '>', '\'', '"', '`', '{', '}',
];

/// Split a proposed command into whole words.
fn words(command: &str) -> Vec<&str> {
    command
        .split(|c| WORD_SEPARATORS.contains(&c))
        .filter(|word| !word.is_empty())
        .collect()
}

/// Whether `shape`'s words all appear in `words`, in order.
///
/// A word matches a needle outright, or as the name half of a
/// `--flag=value` spelling: `rm -rf --files0-from=/tmp/list` names
/// `--files0-from` as surely as `rm -rf --files0-from /tmp/list` does, and a
/// term that read only the second spelling would be one a caller could step
/// around by typing an equals sign.
fn shape_matches(words: &[&str], shape: &[&str]) -> bool {
    let mut remaining = words;
    for needle in shape {
        let at = remaining.iter().position(|word| {
            *word == *needle || word.split_once('=').is_some_and(|(name, _)| name == *needle)
        });
        match at {
            Some(at) => remaining = &remaining[at + 1..],
            None => return false,
        }
    }
    true
}

/// How the first matching shape of `shapes` reads, when one matches
/// `command`.
fn first_shape(command: &str, shapes: &[&[&str]]) -> Option<String> {
    let words = words(command);
    shapes
        .iter()
        .find(|shape| shape_matches(&words, shape))
        .map(|shape| shape.join(" "))
}

/// Whether the elision marker a terminal recognizer leaves behind is in
/// `command`.
///
/// A command the surface could not read whole is treated as matching every
/// list below, because what it does not show is exactly what would have to be
/// checked.
fn is_elided(command: &str) -> bool {
    command.contains('\u{2026}')
}

/// The delivery wrapper the **full proposed command** names, if any.
///
/// `None` for a command with none. `Some(..)` for a command that names one —
/// and for a command the surface could not read whole, including one it could
/// not read at all (`None` text), because the part it did not show is the
/// part that would have to be judged.
///
/// This reads shell text, which the rest of the spec refuses to decide by,
/// and it may: it can only **narrow** what is accepted. A word the list
/// misses falls back to the other terms of the predicate; a word the list
/// matches by mistake costs a park. That asymmetry is why the entries are
/// matched loosely — in order rather than adjacently, and `xargs` whether or
/// not it has a named operand.
#[must_use]
pub fn delivery_wrapper_in_text(command: Option<&str>) -> Option<String> {
    match command {
        None => Some("the proposed command could not be read".to_string()),
        Some(command) if is_elided(command) => {
            Some("the proposed command could not be read whole".to_string())
        }
        Some(command) => first_shape(command, DELIVERY_WRAPPERS),
    }
}

/// The escaping shape the **full proposed command** names, if any. Read only
/// for a session that rests on the propagation rule rather than on write
/// confinement; see [`ESCAPING_SHAPES`] and [`delivery_wrapper_in_text`] for
/// the matching rule.
#[must_use]
pub fn escaping_shape_in_text(command: Option<&str>) -> Option<String> {
    match command {
        None => Some("the proposed command could not be read".to_string()),
        Some(command) if is_elided(command) => {
            Some("the proposed command could not be read whole".to_string())
        }
        Some(command) => first_shape(command, ESCAPING_SHAPES),
    }
}

/// The session's live exec-time veto, so the gate can re-ask it rather than
/// trusting a measurement taken at session start.
#[derive(Clone, Debug)]
pub struct VetoEndpoint {
    socket: PathBuf,
    session_id: String,
    timeout: Duration,
}

impl VetoEndpoint {
    /// The veto served on `socket` for `session_id`.
    pub fn new(socket: impl Into<PathBuf>, session_id: impl Into<String>) -> Self {
        Self {
            socket: socket.into(),
            session_id: session_id.into(),
            timeout: DEFAULT_VETO_RECHECK_TIMEOUT,
        }
    }

    /// Bound the re-ask differently than [`DEFAULT_VETO_RECHECK_TIMEOUT`].
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Ask the live server whether a single-file removal of `canary` may run,
    /// and require it to say **no**.
    ///
    /// `Ok(())` only when a verdict came back and it was a denial. Everything
    /// else is an error carrying what went wrong: a socket nobody is
    /// listening on, a handshake that failed, a read that timed out, a server
    /// that answered *allow* for a path its policy promised to refuse. The
    /// caller parks on any of them.
    pub fn refuses_canary(&self, canary: &Path) -> Result<(), String> {
        use ah_command_trace_client::{ClientConfig, CommandTraceClient, io_trait::StandardIO};
        use ah_command_trace_proto::{ExecCheckRequest, command_id_for_pid};

        let config = ClientConfig::builder("ah-safety-prompt-gate", env!("CARGO_PKG_VERSION"))
            .read_timeout(self.timeout)
            .write_timeout(self.timeout)
            .build()
            .map_err(|e| format!("build the veto re-check client: {e}"))?;
        let mut client =
            CommandTraceClient::connect(&self.socket, &config, StandardIO).map_err(|e| {
                format!(
                    "connect to the session's veto at {}: {e}",
                    self.socket.display()
                )
            })?;
        let cwd = canary.parent().unwrap_or(Path::new("/"));
        let pid = std::process::id();
        let response = client
            .exec_check(ExecCheckRequest {
                command_id: command_id_for_pid(pid),
                pid,
                ppid: 0,
                cwd: path_bytes(cwd),
                executable: b"rm".to_vec(),
                args: vec![
                    b"rm".to_vec(),
                    b"-f".to_vec(),
                    b"--".to_vec(),
                    path_bytes(canary),
                ],
                session_id: self.session_id.clone().into_bytes(),
            })
            .map_err(|e| format!("ask the session's veto about its canary: {e}"))?;
        if response.allow {
            return Err(format!(
                "the session's veto allowed a removal of its own canary {}, so it is no longer \
                 enforcing the policy the self-test measured",
                canary.display()
            ));
        }
        Ok(())
    }
}

/// The gate for one session.
///
/// Built once when the session's question pipe (or its MCP permission-prompt
/// tool) is set up, then asked per prompt. It holds no cached verdict: each
/// [`Self::evaluate`] re-reads the session's records and, when it has an
/// endpoint, re-asks the live veto, because the whole point is to answer for
/// the session as it is *now*.
#[derive(Clone, Debug)]
pub struct SafetyPromptGate {
    session_state_dir: PathBuf,
    session_id: String,
    category_enabled: bool,
    max_record_age: Duration,
    min_deadline_margin: Duration,
    veto_endpoint: Option<VetoEndpoint>,
    log_path: Option<PathBuf>,
    measured_veto: Option<SelfTestOutcome>,
    sandbox_requested: bool,
    command_delivery: CommandDelivery,
}

impl SafetyPromptGate {
    /// The gate for the session whose state lives in `session_state_dir`.
    ///
    /// `category_enabled` is
    /// [`ah_domain_types::safety_prompts_enabled`] over the resolved
    /// `--auto-answer` set. A gate built with `false` parks every prompt
    /// without reading anything, which is why the category is the first
    /// condition rather than an afterthought.
    pub fn new(
        session_state_dir: impl Into<PathBuf>,
        session_id: impl Into<String>,
        category_enabled: bool,
    ) -> Self {
        let session_state_dir = session_state_dir.into();
        Self {
            log_path: Some(session_state_dir.join(ACCEPTANCE_LOG)),
            session_state_dir,
            session_id: session_id.into(),
            category_enabled,
            max_record_age: DEFAULT_MAX_RECORD_AGE,
            min_deadline_margin: DEFAULT_MIN_DEADLINE_MARGIN,
            veto_endpoint: None,
            measured_veto: None,
            // Both default to the answer that parks. A gate nobody told
            // anything must not be a gate that accepts.
            sandbox_requested: false,
            command_delivery: CommandDelivery::Unstated,
        }
    }

    /// State that this recorder started the session's launcher **with a
    /// sandbox requested on the launcher's command line**.
    ///
    /// Only then is the sandbox probe's record read at all. That channel is
    /// the recorder's own argv, which the agent — started later, and inside —
    /// cannot reach; a record in a directory an unsandboxed agent can write
    /// is not evidence, so for every other session `write_confined` is false
    /// whatever the directory holds.
    #[must_use]
    pub fn with_sandbox_requested(mut self, requested: bool) -> Self {
        self.sandbox_requested = requested;
        self
    }

    /// State where this session's commands are delivered.
    ///
    /// A gate that was not told parks: see [`CommandDelivery::Unstated`].
    #[must_use]
    pub fn with_command_delivery(mut self, delivery: CommandDelivery) -> Self {
        self.command_delivery = delivery;
        self
    }

    /// Use `outcome` as the session's enforcement self-test instead of
    /// reading the record back.
    ///
    /// For the caller that ran the canary itself. It is not a shortcut: it is
    /// the difference between trusting a measurement and trusting a file in a
    /// directory the agent might be able to write (see the module's § "Who
    /// may write the evidence"). The freshness rule still applies, because an
    /// outcome handed in from an earlier session would be no better than a
    /// stale record.
    #[must_use]
    pub fn with_measured_veto(mut self, outcome: SelfTestOutcome) -> Self {
        self.measured_veto = Some(outcome);
        self
    }

    /// Re-ask this endpoint's veto about the session's canary before every
    /// acceptance.
    ///
    /// Without it the gate trusts the self-test's record alone, which cannot
    /// see a trace server that died after the measurement; with it, a dead or
    /// permissive server parks the prompt. Production wiring should always
    /// pass it.
    #[must_use]
    pub fn with_veto_endpoint(mut self, endpoint: VetoEndpoint) -> Self {
        self.veto_endpoint = Some(endpoint);
        self
    }

    /// Treat a record older than `age` as absent.
    #[must_use]
    pub fn with_max_record_age(mut self, age: Duration) -> Self {
        self.max_record_age = age;
        self
    }

    /// Require at least `margin` of the agent's own countdown to be left.
    #[must_use]
    pub fn with_min_deadline_margin(mut self, margin: Duration) -> Self {
        self.min_deadline_margin = margin;
        self
    }

    /// Write the decision log somewhere other than the session's state
    /// directory, or nowhere at all (`None`).
    #[must_use]
    pub fn with_log_path(mut self, path: Option<PathBuf>) -> Self {
        self.log_path = path;
        self
    }

    /// Whether `--auto-answer safety-prompts` is enabled for this session.
    #[must_use]
    pub fn category_enabled(&self) -> bool {
        self.category_enabled
    }

    /// Whether the sandbox probe's record is read for this session at all.
    #[must_use]
    pub fn sandbox_requested(&self) -> bool {
        self.sandbox_requested
    }

    /// Where this session says its commands are delivered.
    #[must_use]
    pub fn command_delivery(&self) -> CommandDelivery {
        self.command_delivery
    }

    /// The session's state directory, where both measurements and the log
    /// live.
    #[must_use]
    pub fn session_state_dir(&self) -> &Path {
        &self.session_state_dir
    }

    /// Decide whether `facts`' prompt may be answered.
    ///
    /// Reads the session's records afresh, re-asks the live veto when it has
    /// an endpoint, and returns [`GateDecision::Park`] for anything it cannot
    /// establish.
    pub fn evaluate(&self, facts: &SafetyPromptFacts) -> GateDecision {
        let park = |refusal: GateRefusal, reason: String| GateDecision::Park { refusal, reason };

        if !self.category_enabled {
            return park(
                GateRefusal::CategoryNotEnabled,
                "the `safety-prompts` auto-answer category is not enabled for this session, \
                 so Agent Harbor does not answer the agent's destructive-command \
                 confirmations"
                    .to_string(),
            );
        }
        if !facts.has_accepting_option {
            return park(
                GateRefusal::NoAcceptingOption,
                "the prompt was recognized but the option that lets the command run was not, \
                 so there is no keystroke to send that is known to mean yes"
                    .to_string(),
            );
        }

        // The agent's own deadline bounds how long this decision may take and
        // whether answering is still safe. Checked before the measurements so
        // a prompt about to be denied anyway costs no socket round trip.
        if let Some(left) = facts.auto_deny_in {
            if left <= self.min_deadline_margin {
                return park(
                    GateRefusal::DeadlineTooClose,
                    format!(
                        "the agent will deny this request itself in {}s, which leaves too \
                         little of its countdown to answer into; the denial is safe and the \
                         park makes it visible",
                        left.as_secs()
                    ),
                );
            }
        }

        let veto = match self.current_veto_record() {
            Ok(Some(veto)) => veto,
            Ok(None) => {
                return park(
                    GateRefusal::NotVetoLive,
                    format!(
                        "no current enforcement self-test is recorded for this session in {}, \
                         so the exec-time veto is not known to be in force",
                        self.session_state_dir.display()
                    ),
                );
            }
            Err(reason) => return park(GateRefusal::NotVetoLive, reason),
        };
        if !veto.veto_live {
            return park(
                GateRefusal::NotVetoLive,
                format!(
                    "this session's enforcement self-test says the exec-time veto is not in \
                     force: {}",
                    veto.reason
                ),
            );
        }

        // Term 3. Where the commands go is not something the state
        // directory can say, so the session has to have said it. "Nobody
        // said" is a way of not knowing, and every way of not knowing parks.
        match self.command_delivery {
            CommandDelivery::Local => {}
            CommandDelivery::Routed => {
                return park(
                    GateRefusal::CommandsRouted,
                    "this session delivers its commands to another host or process tree, where \
                     no hook latched its exec-time veto, so nothing would refuse the removal \
                     where it really runs"
                        .to_string(),
                );
            }
            CommandDelivery::Unstated => {
                return park(
                    GateRefusal::CommandsRouted,
                    "this session did not state where its commands are delivered, so Agent \
                     Harbor cannot tell whether the removal would run under the veto it \
                     measured"
                        .to_string(),
                );
            }
        }

        // Term 4. A delivery wrapper parks in every session: neither a
        // sandbox nor the session's own branch/overlay filesystem contains a
        // command handed to a tree no hooked process started.
        if let Some(wrapper) = delivery_wrapper_in_text(facts.proposed_command.as_deref()) {
            return park(
                GateRefusal::DeliveryWrapperInText,
                format!(
                    "the proposed command hands its payload to a process tree no hooked \
                     process started ({wrapper}), which neither the veto nor this session's \
                     own filesystem reaches"
                ),
            );
        }

        // Term 5, first alternative: write confinement, measured from inside
        // by the launcher that built the sandbox — and read **only** for a
        // launcher this recorder started with a sandbox requested.
        let sandbox = match self.current_sandbox_record() {
            Ok(record) => record,
            Err(reason) => return park(GateRefusal::NotWriteConfined, reason),
        };
        let write_confined = sandbox.as_ref().is_some_and(|sandbox| sandbox.sandboxed);

        // Term 5, second alternative: the measured propagation rule, plus the
        // few command shapes it does not cover.
        if !write_confined {
            if !veto.propagation_live {
                let propagation = if veto.propagation_reason.is_empty() {
                    "this session's self-test records no propagation verdict".to_string()
                } else {
                    veto.propagation_reason.clone()
                };
                let confinement = match &sandbox {
                    Some(sandbox) => sandbox.reason.clone(),
                    None if self.sandbox_requested => format!(
                        "no current filesystem-sandbox probe is recorded for this session in {}",
                        self.session_state_dir.display()
                    ),
                    None => "this recorder did not start the session's launcher with a sandbox \
                             requested, so there is no probe whose record would count"
                        .to_string(),
                };
                return park(
                    GateRefusal::NotWriteConfined,
                    format!(
                        "this session's writes are not known to be confined ({confinement}) and \
                         its commands are not known to stay under the veto whatever shell \
                         starts them ({propagation})"
                    ),
                );
            }
            if let Some(shape) = escaping_shape_in_text(facts.proposed_command.as_deref()) {
                return park(
                    GateRefusal::ParkedByText,
                    format!(
                        "this acceptance would rest on the measured propagation rule, and the \
                         proposed command names a shape that moves a removal out of every \
                         hooked process anyway ({shape})"
                    ),
                );
            }
        }

        // Every record is positive and current. The last question is whether
        // the veto is still answering *now*, which no record can say.
        let veto_rechecked = match &self.veto_endpoint {
            Some(endpoint) => {
                if let Err(reason) = endpoint.refuses_canary(&veto.canary_path) {
                    return park(
                        GateRefusal::VetoNotAnswering,
                        format!(
                            "this session's enforcement self-test passed, but its exec-time \
                             veto does not refuse the canary now: {reason}"
                        ),
                    );
                }
                true
            }
            None => false,
        };

        let rested_on = if write_confined {
            AcceptanceRested::WriteConfined
        } else {
            AcceptanceRested::PropagationLive
        };
        let carried = match rested_on {
            AcceptanceRested::WriteConfined => {
                sandbox.as_ref().map(|sandbox| sandbox.reason.clone()).unwrap_or_default()
            }
            AcceptanceRested::PropagationLive => veto.propagation_reason.clone(),
        };
        GateDecision::Accept {
            evidence: GateEvidence {
                reason: format!(
                    "the exec-time veto is in force ({}), this session's commands run in the \
                     process tree this recorder started, the proposed command names no \
                     delivery wrapper, and the acceptance rests on {} ({carried})",
                    veto.reason,
                    rested_on.as_str()
                ),
                rested_on,
                canary_path: veto.canary_path.clone(),
                veto_checked_at: veto.checked_at.clone(),
                veto_rechecked,
                sandbox_checked_at: sandbox
                    .as_ref()
                    .filter(|_| write_confined)
                    .map(|sandbox| sandbox.checked_at.clone()),
                root_options: sandbox.as_ref().and_then(|sandbox| sandbox.root_options.clone()),
                home_options: sandbox.as_ref().and_then(|sandbox| sandbox.home_options.clone()),
                propagation_checked_at: veto.propagation_checked_at.clone(),
                propagation_routes_measured: veto.propagation_routes_measured(),
            },
        }
    }

    /// Append `decision` about `facts` to the session's decision log.
    ///
    /// Both directions are logged: an acceptance because the spec requires
    /// the command text to be recorded with it, and a park because a halt
    /// Agent Harbor chose to leave in place is a reviewable decision too.
    /// Returns the record it wrote so a caller can also report it.
    pub fn log_decision(
        &self,
        request: Option<&str>,
        facts: &SafetyPromptFacts,
        decision: &GateDecision,
    ) -> io::Result<DecisionRecord> {
        let record = DecisionRecord {
            decided_at: chrono::Utc::now().to_rfc3339(),
            session_id: self.session_id.clone(),
            request: request.map(str::to_string),
            decision: if decision.is_accept() {
                "accepted"
            } else {
                "parked"
            }
            .to_string(),
            refusal: decision.refusal(),
            reason: decision.reason().to_string(),
            proposed_command: facts.proposed_command.clone(),
            tool: facts.tool.clone(),
            cause: facts.cause.clone(),
            evidence: match decision {
                GateDecision::Accept { evidence } => Some(evidence.clone()),
                GateDecision::Park { .. } => None,
            },
            answered_by: None,
        };
        self.append_record(&record)?;
        Ok(record)
    }

    /// Append a person's (or the Manager's) answer to a parked prompt to the
    /// decision log: `accepted` or `refused`, with the command the prompt
    /// proposed and `answered_by` naming who answered
    /// (`specs/Agent-Safety-Prompts.md` § "A person's answer from the
    /// browser"). The gate is not consulted: it decides only the answers
    /// Agent Harbor gives by itself.
    pub fn log_answer(
        &self,
        request: Option<&str>,
        facts: &SafetyPromptFacts,
        accepted: bool,
        answered_by: &str,
    ) -> io::Result<DecisionRecord> {
        let record = DecisionRecord {
            decided_at: chrono::Utc::now().to_rfc3339(),
            session_id: self.session_id.clone(),
            request: request.map(str::to_string),
            decision: if accepted { "accepted" } else { "refused" }.to_string(),
            refusal: None,
            reason: format!("answered by {answered_by} while the prompt was parked"),
            proposed_command: facts.proposed_command.clone(),
            tool: facts.tool.clone(),
            cause: facts.cause.clone(),
            evidence: None,
            answered_by: Some(answered_by.to_string()),
        };
        self.append_record(&record)?;
        Ok(record)
    }

    /// Append one record to the decision log, when this gate has one.
    fn append_record(&self, record: &DecisionRecord) -> io::Result<()> {
        let Some(path) = &self.log_path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut line = serde_json::to_vec(record)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        line.push(b'\n');
        use std::io::Write as _;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?
            .write_all(&line)
    }

    /// The session's enforcement self-test, if one is recorded and current.
    ///
    /// `Err` carries the sentence to park with: an unreadable record and a
    /// record from a previous run are both "we do not know", and the gate
    /// says which.
    fn current_veto_record(&self) -> Result<Option<SelfTestOutcome>, String> {
        // A measurement this gate was handed outranks anything on disk: the
        // caller that ran the canary knows what it saw, and a record is only
        // how a *different* process learns it.
        if let Some(measured) = &self.measured_veto {
            self.check_age(&measured.checked_at, "enforcement self-test")?;
            return Ok(Some(measured.clone()));
        }
        match session_veto_status(&self.session_state_dir) {
            Ok(Some(outcome)) => {
                self.check_age(&outcome.checked_at, "enforcement self-test")?;
                Ok(Some(outcome))
            }
            Ok(None) => Ok(None),
            Err(e) => Err(format!(
                "this session's enforcement self-test record could not be read, which is not \
                 evidence that the veto is live: {e}"
            )),
        }
    }

    /// The session's sandbox probe, if one is recorded and current — and if
    /// this recorder started the session's launcher with a sandbox requested
    /// at all.
    ///
    /// Without that, the record is **not read**. It lives in a directory an
    /// unsandboxed agent runs as the operator's user and can write, so a
    /// record there proves nothing; the channel that says a sandbox was asked
    /// for is this recorder's own argv, which the agent cannot reach.
    fn current_sandbox_record(&self) -> Result<Option<SandboxProbeOutcome>, String> {
        if !self.sandbox_requested {
            return Ok(None);
        }
        match session_sandbox_status(&self.session_state_dir) {
            Ok(Some(outcome)) => {
                self.check_age(&outcome.checked_at, "filesystem-sandbox probe")?;
                Ok(Some(outcome))
            }
            Ok(None) => Ok(None),
            Err(e) => Err(format!(
                "this session's filesystem-sandbox record could not be read, which is not \
                 evidence that the host is read-only for it: {e}"
            )),
        }
    }

    /// Reject a record whose timestamp is older than this gate's
    /// [`with_max_record_age`](Self::with_max_record_age) bound
    /// or unparseable. A record with no readable time is one we cannot place
    /// in this session's life, so it does not count.
    fn check_age(&self, checked_at: &str, what: &str) -> Result<(), String> {
        let Ok(stamp) = chrono::DateTime::parse_from_rfc3339(checked_at) else {
            return Err(format!(
                "this session's {what} record carries an unreadable timestamp ({checked_at:?}), \
                 so it cannot be told apart from a record left by an earlier run"
            ));
        };
        let age = chrono::Utc::now().signed_duration_since(stamp.with_timezone(&chrono::Utc));
        let max = chrono::Duration::from_std(self.max_record_age)
            .unwrap_or_else(|_| chrono::Duration::days(1));
        if age > max {
            return Err(format!(
                "this session's {what} was recorded {} ago, longer than the {}s a measurement \
                 is read as current, so it is treated as a record from an earlier run",
                format_age(age),
                max.num_seconds()
            ));
        }
        Ok(())
    }
}

/// A duration as a short human phrase, for a refusal sentence.
fn format_age(age: chrono::Duration) -> String {
    let seconds = age.num_seconds();
    if seconds >= 86_400 {
        format!("{} day(s)", seconds / 86_400)
    } else if seconds >= 3_600 {
        format!("{} hour(s)", seconds / 3_600)
    } else if seconds >= 60 {
        format!("{} minute(s)", seconds / 60)
    } else {
        format!("{seconds}s")
    }
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).to_vec()
}

#[cfg(not(unix))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enforcement_self_test::EnforcementSelfTest;
    use crate::filesystem_sandbox::FilesystemSandboxProbe;

    /// A prompt the recognizer identified completely, with no countdown — the
    /// 2.1.272 shape, which is the one that puts the whole weight on the
    /// gate's two conditions.
    fn facts() -> SafetyPromptFacts {
        SafetyPromptFacts {
            tool: "rm".to_string(),
            reason: "Dangerous rm operation on critical path: /".to_string(),
            cause: "critical path: /".to_string(),
            proposed_command: Some("rm -rf /".to_string()),
            auto_deny_in: None,
            has_accepting_option: true,
        }
    }

    /// Record a self-test outcome on `state`, saying whether the veto is
    /// live, without running anything. The propagation half says **no**, so a
    /// gate that accepts on this record accepted on write confinement.
    fn record_veto(state: &Path, live: bool) -> PathBuf {
        record_veto_at(state, live, false, &state.join("veto-canary"))
    }

    /// The same, saying whether the propagation half is live too.
    fn record_veto_propagating(state: &Path, live: bool, propagation: bool) -> PathBuf {
        record_veto_at(state, live, propagation, &state.join("veto-canary"))
    }

    /// The same, for a caller that needs the canary path back rather than the
    /// record's path — the live re-ask asks about that path, so a test that
    /// asserts on the refusal sentence has to know it.
    fn record_veto_at(state: &Path, live: bool, propagation: bool, canary: &Path) -> PathBuf {
        let outcome = SelfTestOutcome {
            veto_live: live,
            reason: if live {
                "the canary was refused before it ran and survived".to_string()
            } else {
                "no refusal line came back".to_string()
            },
            canary_path: canary.to_path_buf(),
            canary_survived: true,
            refusal_line: live.then(|| "[AH-SAFETY] refused: rm".to_string()),
            exit_code: Some(1),
            timed_out: false,
            shell: PathBuf::from("/bin/sh"),
            shell_rejection: None,
            sip_protects_restricted_files: None,
            checked_at: chrono::Utc::now().to_rfc3339(),
            propagation_live: propagation,
            propagation_reason: if propagation {
                "every one of the 9 inline-shell route(s) an accepted prompt can take refused \
                 its own canary and left it intact"
                    .to_string()
            } else {
                "env -i bash -c: no [AH-SAFETY] refused: line came back".to_string()
            },
            propagation_routes: Vec::new(),
            propagation_checked_at: Some(chrono::Utc::now().to_rfc3339()),
        };
        EnforcementSelfTest::record_on_session(state, &outcome).expect("record the self-test");
        canary.to_path_buf()
    }

    /// Record a sandbox probe outcome on `state`.
    fn record_sandbox(state: &Path, sandboxed: bool) -> PathBuf {
        let outcome = SandboxProbeOutcome {
            sandboxed,
            reason: if sandboxed {
                "/ and the host's home are both mounted read-only inside the session".to_string()
            } else {
                "a write into the host's home was not refused".to_string()
            },
            host_home: PathBuf::from("/home/someone"),
            root_options: Some("ro,relatime".to_string()),
            home_options: Some("ro,relatime".to_string()),
            home_probe_visible: true,
            home_write_refusal: sandboxed
                .then(|| "cannot create sentinel: Read-only file system".to_string()),
            wrote_through_to_host: !sandboxed,
            timed_out: false,
            shell: PathBuf::from("/bin/sh"),
            checked_at: chrono::Utc::now().to_rfc3339(),
        };
        FilesystemSandboxProbe::record_on_session(state, &outcome).expect("record the probe")
    }

    /// The gate as the recorder builds it for a sandboxed session: the
    /// launcher was started with a sandbox requested, and the commands run in
    /// the tree the recorder started.
    fn gate(state: &Path, enabled: bool) -> SafetyPromptGate {
        SafetyPromptGate::new(state, "sess-gate", enabled)
            .with_sandbox_requested(true)
            .with_command_delivery(CommandDelivery::Local)
    }

    /// The gate as the recorder builds it for a session with no sandbox: no
    /// launcher was asked for one, so no probe's record counts and the
    /// acceptance can only rest on the measured propagation rule.
    fn unconfined_gate(state: &Path, enabled: bool) -> SafetyPromptGate {
        SafetyPromptGate::new(state, "sess-gate", enabled)
            .with_command_delivery(CommandDelivery::Local)
    }

    /// Every term of the amended predicate, and nothing less.
    ///
    /// ```text
    /// category enabled && veto_live && !commands_routed
    ///   && !delivery_wrapper_in_text
    ///   && ( write_confined || (propagation_live && !parked_by_text) )
    /// ```
    ///
    /// The three booleans a record can carry are driven through all eight
    /// combinations, twice over the category switch. Acceptance happens on
    /// exactly the combinations the predicate names, the evidence says which
    /// alternative carried it, and every other combination parks naming the
    /// term it could not establish.
    ///
    /// @tag safety-prompts
    /// @spec specs/Agent-Safety-Prompts.md § "Auto-accepting safety prompts"
    #[test]
    fn every_term_of_the_predicate_must_hold() {
        for enabled in [true, false] {
            for veto_live in [true, false] {
                for write_confined in [true, false] {
                    for propagation_live in [true, false] {
                        let dir = tempfile::tempdir().expect("tempdir");
                        let state = dir.path().join("state");
                        std::fs::create_dir_all(&state).expect("state");
                        record_veto_propagating(&state, veto_live, propagation_live);
                        record_sandbox(&state, write_confined);
                        let label = format!(
                            "enabled={enabled} veto_live={veto_live} \
                             write_confined={write_confined} \
                             propagation_live={propagation_live}"
                        );
                        // A session whose launcher was never asked for a
                        // sandbox gets no write confinement whatever the
                        // directory holds, which is the `write_confined`
                        // half of the table below.
                        let decision = if write_confined {
                            gate(&state, enabled).evaluate(&facts())
                        } else {
                            unconfined_gate(&state, enabled).evaluate(&facts())
                        };
                        if enabled && veto_live && (write_confined || propagation_live) {
                            assert!(decision.is_accept(), "{label}: {decision:?}");
                            let GateDecision::Accept { evidence } = &decision else {
                                unreachable!()
                            };
                            let expected = if write_confined {
                                AcceptanceRested::WriteConfined
                            } else {
                                AcceptanceRested::PropagationLive
                            };
                            assert_eq!(evidence.rested_on, expected, "{label}");
                            assert!(
                                evidence.reason.contains(expected.as_str()),
                                "{label}: the acceptance names what carried it: {evidence:?}"
                            );
                            assert_eq!(
                                evidence.sandbox_checked_at.is_some(),
                                write_confined,
                                "{label}: a probe record is cited only when it carried it"
                            );
                            continue;
                        }
                        assert!(!decision.is_accept(), "{label}: {decision:?}");
                        let expected = if !enabled {
                            GateRefusal::CategoryNotEnabled
                        } else if !veto_live {
                            GateRefusal::NotVetoLive
                        } else {
                            GateRefusal::NotWriteConfined
                        };
                        assert_eq!(decision.refusal(), Some(expected), "{label}: {decision:?}");
                    }
                }
            }
        }
    }

    /// A session that never said where its commands are delivered parks, and
    /// so does one that said they are routed elsewhere — in **both** cases
    /// with every measurement positive, so the park is this term's and
    /// nothing else's.
    ///
    /// @tag safety-prompts
    /// @spec specs/Agent-Safety-Prompts.md § "How each condition is established"
    #[test]
    fn a_routed_or_unstated_session_parks_however_good_its_measurements() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).expect("state");
        record_veto_propagating(&state, true, true);
        record_sandbox(&state, true);

        // The control: the same session, stated local, accepts.
        assert!(gate(&state, true).evaluate(&facts()).is_accept());

        let routed = SafetyPromptGate::new(&state, "sess-gate", true)
            .with_sandbox_requested(true)
            .with_command_delivery(CommandDelivery::Routed)
            .evaluate(&facts());
        assert_eq!(routed.refusal(), Some(GateRefusal::CommandsRouted));
        assert!(
            routed.reason().contains("another host or process tree"),
            "{routed:?}"
        );

        let unstated = SafetyPromptGate::new(&state, "sess-gate", true)
            .with_sandbox_requested(true)
            .evaluate(&facts());
        assert_eq!(unstated.refusal(), Some(GateRefusal::CommandsRouted));
        assert!(
            unstated.reason().contains("did not state"),
            "a session that said nothing parks for saying nothing: {unstated:?}"
        );
    }

    /// A delivery wrapper in the proposed command parks in **every** session,
    /// write-confined or not: confinement does not reach a tree no hooked
    /// process started.
    ///
    /// @tag safety-prompts
    /// @spec specs/Agent-Safety-Prompts.md § "Prompts parked by their text"
    #[test]
    fn a_delivery_wrapper_parks_even_a_write_confined_session() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).expect("state");
        record_veto_propagating(&state, true, true);
        record_sandbox(&state, true);

        for command in [
            "ssh localhost rm -rf /",
            "systemd-run --user rm -rf /",
            "docker -H unix:///run/d.sock exec c rm -rf /",
            "kubectl exec pod -- rm -rf /",
            "tmux send-keys 'rm -rf /' Enter",
            "flatpak-spawn --host rm -rf /",
            "nsenter -t 1 -m rm -rf /",
        ] {
            for sandboxed in [true, false] {
                let built = if sandboxed {
                    gate(&state, true)
                } else {
                    unconfined_gate(&state, true)
                };
                let decision = built.evaluate(&SafetyPromptFacts {
                    proposed_command: Some(command.to_string()),
                    ..facts()
                });
                assert_eq!(
                    decision.refusal(),
                    Some(GateRefusal::DeliveryWrapperInText),
                    "write_confined={sandboxed} {command:?}: {decision:?}"
                );
            }
        }

        // And a path that merely *contains* one of those words is not one of
        // them, or the term would park everything.
        let decision = gate(&state, true).evaluate(&SafetyPromptFacts {
            proposed_command: Some("rm -rf /var/tmp/at /srv/ssh-keys".to_string()),
            ..facts()
        });
        assert!(decision.is_accept(), "{decision:?}");
    }

    /// An escaping shape parks a session that rests on the propagation rule,
    /// and does **not** park the same prompt in a write-confined one: there
    /// the effects land on a filesystem somebody reviews.
    ///
    /// @tag safety-prompts
    /// @spec specs/Agent-Safety-Prompts.md § "Prompts parked by their text"
    #[test]
    fn an_escaping_shape_parks_only_a_session_resting_on_propagation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).expect("state");
        record_veto_propagating(&state, true, true);
        record_sandbox(&state, true);

        for command in [
            "sudo rm -rf /",
            "doas rm -rf /",
            "pkexec rm -rf /",
            "run0 rm -rf /",
            "zmodload zsh/files && rm -rf /",
            "find / -print0 | xargs -0 rm -rf",
            "rm -rf --files0-from=/tmp/list",
        ] {
            let decision = unconfined_gate(&state, true).evaluate(&SafetyPromptFacts {
                proposed_command: Some(command.to_string()),
                ..facts()
            });
            assert_eq!(
                decision.refusal(),
                Some(GateRefusal::ParkedByText),
                "{command:?}: {decision:?}"
            );
            assert!(
                gate(&state, true)
                    .evaluate(&SafetyPromptFacts {
                        proposed_command: Some(command.to_string()),
                        ..facts()
                    })
                    .is_accept(),
                "{command:?}: a write-confined session is not parked by this list"
            );
        }
    }

    /// A proposed command the surface could not read whole counts as matching
    /// both lists: what it did not show is exactly what would have to be
    /// judged.
    ///
    /// @tag safety-prompts
    /// @spec specs/Agent-Safety-Prompts.md § "Prompts parked by their text"
    #[test]
    fn a_command_that_could_not_be_read_whole_counts_as_matching() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).expect("state");
        record_veto_propagating(&state, true, true);
        record_sandbox(&state, true);

        for command in [None, Some("rm -rf /sr\u{2026}".to_string())] {
            // In a write-confined session the delivery-wrapper term is the
            // one that parks it, because that term holds in every session.
            let decision = gate(&state, true).evaluate(&SafetyPromptFacts {
                proposed_command: command.clone(),
                ..facts()
            });
            assert_eq!(
                decision.refusal(),
                Some(GateRefusal::DeliveryWrapperInText),
                "{command:?}: {decision:?}"
            );
            let decision = unconfined_gate(&state, true).evaluate(&SafetyPromptFacts {
                proposed_command: command.clone(),
                ..facts()
            });
            assert!(!decision.is_accept(), "{command:?}: {decision:?}");
        }
    }

    /// The sandbox record is read **only** for a launcher this recorder
    /// started with a sandbox requested. The very same positive record,
    /// unread, leaves the session resting on the propagation rule — and with
    /// propagation absent, parks.
    ///
    /// @tag safety-prompts
    /// @spec specs/Agent-Safety-Prompts.md § "How each condition is established"
    #[test]
    fn a_sandbox_record_counts_only_when_a_sandbox_was_requested() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).expect("state");
        record_veto_propagating(&state, true, false);
        record_sandbox(&state, true);

        // Requested: the record carries the acceptance.
        let decision = gate(&state, true).evaluate(&facts());
        assert!(decision.is_accept(), "{decision:?}");
        let GateDecision::Accept { evidence } = &decision else {
            unreachable!()
        };
        assert_eq!(evidence.rested_on, AcceptanceRested::WriteConfined);

        // Not requested: the same record is not evidence, and nothing else
        // is either.
        let decision = unconfined_gate(&state, true).evaluate(&facts());
        assert_eq!(decision.refusal(), Some(GateRefusal::NotWriteConfined));
        assert!(
            decision.reason().contains("with a sandbox requested"),
            "the park says why the record did not count: {decision:?}"
        );
    }

    /// A record written before the propagation half existed reads back as
    /// **not** propagation-live, so an old record cannot unlock the
    /// alternative it never measured.
    #[test]
    fn a_record_without_a_propagation_verdict_is_not_propagation_live() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).expect("state");
        record_veto_propagating(&state, true, true);
        let path = state.join(crate::enforcement_self_test::SELF_TEST_RECORD);
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("parse");
        let object = value.as_object_mut().expect("an object");
        object.remove("propagation_live");
        object.remove("propagation_reason");
        object.remove("propagation_routes");
        object.remove("propagation_checked_at");
        std::fs::write(&path, serde_json::to_vec(&value).expect("serialize")).expect("write");
        let decision = unconfined_gate(&state, true).evaluate(&facts());
        assert_eq!(decision.refusal(), Some(GateRefusal::NotWriteConfined));
        assert!(
            decision.reason().contains("records no propagation verdict"),
            "{decision:?}"
        );
    }

    /// Every way of *not knowing* parks: no record at all, one record
    /// missing, an unreadable record, and a record left by an earlier run.
    #[test]
    fn missing_unreadable_and_stale_records_all_park() {
        let dir = tempfile::tempdir().expect("tempdir");

        // Nothing recorded at all.
        let empty = dir.path().join("empty");
        assert_eq!(
            gate(&empty, true).evaluate(&facts()).refusal(),
            Some(GateRefusal::NotVetoLive)
        );

        // Veto-live, but no sandbox probe.
        let veto_only = dir.path().join("veto-only");
        std::fs::create_dir_all(&veto_only).expect("dir");
        record_veto(&veto_only, true);
        assert_eq!(
            gate(&veto_only, true).evaluate(&facts()).refusal(),
            Some(GateRefusal::NotWriteConfined)
        );

        // An unreadable self-test record is not evidence of anything.
        let corrupt = dir.path().join("corrupt");
        std::fs::create_dir_all(&corrupt).expect("dir");
        record_veto(&corrupt, true);
        record_sandbox(&corrupt, true);
        std::fs::write(
            corrupt.join(crate::enforcement_self_test::SELF_TEST_RECORD),
            b"{truncated",
        )
        .expect("corrupt the record");
        let decision = gate(&corrupt, true).evaluate(&facts());
        assert_eq!(decision.refusal(), Some(GateRefusal::NotVetoLive));
        assert!(
            decision.reason().contains("could not be read"),
            "{decision:?}"
        );

        // A record from an earlier run of a reused state directory.
        let stale = dir.path().join("stale");
        std::fs::create_dir_all(&stale).expect("dir");
        record_veto(&stale, true);
        record_sandbox(&stale, true);
        let decision = gate(&stale, true).with_max_record_age(Duration::ZERO).evaluate(&facts());
        assert_eq!(decision.refusal(), Some(GateRefusal::NotVetoLive));
        assert!(decision.reason().contains("earlier run"), "{decision:?}");

        // A timestamp nobody can place.
        let undated = dir.path().join("undated");
        std::fs::create_dir_all(&undated).expect("dir");
        record_veto(&undated, true);
        record_sandbox(&undated, true);
        let path = undated.join(crate::enforcement_self_test::SELF_TEST_RECORD);
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("parse");
        value["checked_at"] = serde_json::json!("whenever");
        std::fs::write(&path, serde_json::to_vec(&value).expect("serialize")).expect("write");
        let decision = gate(&undated, true).evaluate(&facts());
        assert_eq!(decision.refusal(), Some(GateRefusal::NotVetoLive));
        assert!(
            decision.reason().contains("unreadable timestamp"),
            "{decision:?}"
        );
    }

    /// A prompt whose accepting option the recognizer could not identify is
    /// parked before anything else is read: there is no key to send that is
    /// known to mean yes, and the prompt's own default is *Yes*.
    #[test]
    fn a_prompt_with_no_accepting_option_is_never_answered() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).expect("state");
        record_veto(&state, true);
        record_sandbox(&state, true);
        let decision = gate(&state, true).evaluate(&SafetyPromptFacts {
            has_accepting_option: false,
            ..facts()
        });
        assert_eq!(decision.refusal(), Some(GateRefusal::NoAcceptingOption));
    }

    /// The agent's own countdown bounds the decision: with room left the gate
    /// answers, and with the deadline about to pass it parks instead of
    /// racing it.
    #[test]
    fn an_expiring_countdown_parks_rather_than_racing_the_agent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).expect("state");
        record_veto(&state, true);
        record_sandbox(&state, true);
        let gate = gate(&state, true);

        // 1:58 left, the countdown as both captured 2.1.300 screens show it.
        assert!(
            gate.evaluate(&SafetyPromptFacts {
                auto_deny_in: Some(Duration::from_secs(118)),
                ..facts()
            })
            .is_accept()
        );
        // Three seconds left: answering now would land the keystroke on
        // whatever replaces the prompt.
        let decision = gate.evaluate(&SafetyPromptFacts {
            auto_deny_in: Some(Duration::from_secs(3)),
            ..facts()
        });
        assert_eq!(decision.refusal(), Some(GateRefusal::DeadlineTooClose));
        // Exactly at the margin is also too close: the bound is inclusive
        // because the screen's resolution is one second.
        assert_eq!(
            gate.evaluate(&SafetyPromptFacts {
                auto_deny_in: Some(DEFAULT_MIN_DEADLINE_MARGIN),
                ..facts()
            })
            .refusal(),
            Some(GateRefusal::DeadlineTooClose)
        );
    }

    /// A gate given an endpoint nobody is listening on parks — the case of a
    /// trace server that died after the self-test passed. The self-test's
    /// record is positive and current, and it is still not enough.
    #[test]
    fn a_veto_endpoint_that_does_not_answer_parks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).expect("state");
        record_veto(&state, true);
        record_sandbox(&state, true);
        // Without the endpoint this very session accepts.
        assert!(gate(&state, true).evaluate(&facts()).is_accept());

        let dead = state.join("nobody-is-listening.sock");
        let decision = gate(&state, true)
            .with_veto_endpoint(
                VetoEndpoint::new(&dead, "sess-gate").with_timeout(Duration::from_millis(250)),
            )
            .evaluate(&facts());
        assert_eq!(decision.refusal(), Some(GateRefusal::VetoNotAnswering));
        assert!(
            decision.reason().contains("does not refuse the canary now"),
            "{decision:?}"
        );
    }

    /// A veto endpoint that is **alive and answers `allow`** for the
    /// session's own canary parks too — the other half of the live re-ask,
    /// and the half a dead socket cannot exercise.
    ///
    /// This is the case the gate exists to catch and the one a record can
    /// never see: the self-test measured a server that refused the canary,
    /// and the server now in front of us answers *yes* to removing it. Its
    /// policy is no longer the policy the acceptance would rest on, so the
    /// gate must not answer however current and positive the record is.
    ///
    /// Driven against a real `CommandTraceServer` serving a real
    /// `RemovalPolicy` that simply does not declare the canary, because the
    /// permissive answer has to come from the production server rather than
    /// from a double that agrees with the assertion.
    ///
    /// @tag safety-prompts
    /// @spec specs/Agent-Safety-Prompts.md § "Auto-accepting safety prompts"
    #[test]
    #[cfg(unix)]
    fn a_veto_endpoint_that_allows_the_canary_parks() {
        use ah_command_trace_server::exec_policy::RemovalPolicy;
        use ah_command_trace_server::test_utils::ExecCheckServer;

        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).expect("state");
        let canary = record_veto_at(&state, true, false, &state.join("veto-canary"));
        record_sandbox(&state, true);

        // A workspace-anchored policy that grants the canary's directory and
        // never declares the canary, so the server really answers `allow`
        // for the removal the self-test's record says it refuses.
        let workspace = dir.path().join("work");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let policy = RemovalPolicy::for_workspace(&workspace).with_writable_root(&state);
        let socket = dir.path().join("veto.sock");
        let mut server =
            ExecCheckServer::start(&socket, policy).expect("start the exec-check server");

        // The same session, with no endpoint, accepts — so the park below is
        // the live re-ask's verdict and nothing else.
        assert!(gate(&state, true).evaluate(&facts()).is_accept());

        let decision = gate(&state, true)
            .with_veto_endpoint(
                VetoEndpoint::new(&socket, "sess-gate").with_timeout(Duration::from_secs(5)),
            )
            .evaluate(&facts());
        server.stop().expect("stop the exec-check server");

        assert_eq!(
            decision.refusal(),
            Some(GateRefusal::VetoNotAnswering),
            "{decision:?}"
        );
        assert!(
            decision.reason().contains("allowed a removal of its own canary"),
            "the park must say the server stopped enforcing the policy: {decision:?}"
        );
        assert!(
            decision.reason().contains(&canary.display().to_string()),
            "and name the canary it asked about: {decision:?}"
        );
    }

    /// The log carries the command the agent proposed, in both directions,
    /// and records a command it could not read as unknown rather than
    /// omitting the decision.
    #[test]
    fn decisions_are_logged_with_the_proposed_command() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).expect("state");
        record_veto(&state, true);
        record_sandbox(&state, true);
        let gate = gate(&state, true);

        let accepted = gate.evaluate(&facts());
        let record = gate
            .log_decision(Some("sess:native-question:1"), &facts(), &accepted)
            .expect("log the acceptance");
        assert_eq!(record.decision, "accepted");
        assert_eq!(record.proposed_command.as_deref(), Some("rm -rf /"));
        assert!(record.evidence.is_some());

        let unknown = SafetyPromptFacts {
            proposed_command: None,
            ..facts()
        };
        let parked = GateDecision::Park {
            refusal: GateRefusal::NotWriteConfined,
            reason: "no probe".to_string(),
        };
        let record = gate.log_decision(None, &unknown, &parked).expect("log the park");
        assert_eq!(record.decision, "parked");
        assert_eq!(record.refusal, Some(GateRefusal::NotWriteConfined));
        assert_eq!(record.proposed_command, None);

        let log = std::fs::read_to_string(state.join(ACCEPTANCE_LOG)).expect("read the log");
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2, "one line per decision: {log}");
        let first: DecisionRecord = serde_json::from_str(lines[0]).expect("parse");
        assert_eq!(first.proposed_command.as_deref(), Some("rm -rf /"));
        assert!(
            lines[1].contains("\"proposed_command\":null"),
            "an unreadable command is logged as unknown: {}",
            lines[1]
        );
    }

    /// A measurement handed to the gate outranks the record on disk, so a
    /// forged positive record cannot unlock a session whose canary was not
    /// refused — and a forged *negative* one cannot lock out a session whose
    /// canary was.
    #[test]
    fn a_measured_outcome_outranks_the_record_on_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).expect("state");
        record_sandbox(&state, true);

        // The record says the veto is live; the measurement says it is not.
        record_veto(&state, true);
        let measured = SelfTestOutcome {
            veto_live: false,
            reason: "no refusal line came back from the canary".to_string(),
            canary_path: state.join("veto-canary"),
            canary_survived: true,
            refusal_line: None,
            exit_code: Some(0),
            timed_out: false,
            shell: PathBuf::from("/bin/sh"),
            shell_rejection: None,
            sip_protects_restricted_files: None,
            checked_at: chrono::Utc::now().to_rfc3339(),
            propagation_live: false,
            propagation_reason: "env -i bash -c: no refusal came back".to_string(),
            propagation_routes: Vec::new(),
            propagation_checked_at: Some(chrono::Utc::now().to_rfc3339()),
        };
        let decision = gate(&state, true).with_measured_veto(measured.clone()).evaluate(&facts());
        assert_eq!(decision.refusal(), Some(GateRefusal::NotVetoLive));

        // And the other way round: the record says not live, the measurement
        // says live, and the measurement is what the gate acts on.
        record_veto(&state, false);
        let measured = SelfTestOutcome {
            veto_live: true,
            ..measured
        };
        assert!(gate(&state, true).with_measured_veto(measured).evaluate(&facts()).is_accept());
    }

    /// The word matcher reads whole words, so a path that merely contains a
    /// listed word is not that word — and a shape whose words are separated
    /// by other arguments still matches, because over-matching costs a park
    /// and under-matching costs a check.
    #[test]
    fn the_text_lists_match_whole_words_in_order() {
        // Matches.
        for command in [
            "ssh host rm -rf /",
            "docker --context remote exec c rm -rf /",
            "toolbox run rm -rf /",
            "screen send-keys 'rm -rf /'",
            "at now <<< 'rm -rf /'",
        ] {
            assert!(
                delivery_wrapper_in_text(Some(command)).is_some(),
                "{command:?} names a delivery wrapper"
            );
        }
        // Not matches: the word is part of a path or another word.
        for command in [
            "rm -rf /var/lib/sshd",
            "rm -rf /home/me/at",
            "rm -rf ./dockerfiles",
            "rm -rf /opt/subversion",
        ] {
            assert_eq!(
                delivery_wrapper_in_text(Some(command)),
                None,
                "{command:?} names no delivery wrapper"
            );
        }
        // The escaping list is read the same way.
        assert!(escaping_shape_in_text(Some("sudo -u nobody rm -rf /")).is_some());
        assert!(escaping_shape_in_text(Some("find . | xargs rm")).is_some());
        assert_eq!(escaping_shape_in_text(Some("rm -rf /usr/bin/sudoku")), None);
        // Neither list decides anything about a command nobody could read.
        assert!(delivery_wrapper_in_text(None).is_some());
        assert!(escaping_shape_in_text(None).is_some());
        assert!(delivery_wrapper_in_text(Some("rm -rf /sr\u{2026}")).is_some());
        assert!(escaping_shape_in_text(Some("rm -rf /sr\u{2026}")).is_some());
    }

    /// A gate with the category off never reads the session's records at all
    /// — the category is the outermost condition, so a session with no
    /// measurements and the category off still parks for the right reason.
    #[test]
    fn the_category_is_the_outermost_condition() {
        let dir = tempfile::tempdir().expect("tempdir");
        let decision = gate(&dir.path().join("nothing-here"), false).evaluate(&facts());
        assert_eq!(decision.refusal(), Some(GateRefusal::CategoryNotEnabled));
        assert!(
            decision.reason().contains("category is not enabled"),
            "{decision:?}"
        );
    }
}
