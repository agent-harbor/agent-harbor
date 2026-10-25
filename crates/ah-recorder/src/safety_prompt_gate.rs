// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The gate: may Agent Harbor answer *Yes* to a third-party agent's safety
//! prompt for a destructive command?
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § "Auto-accepting safety prompts".
//!
//! > A safety prompt is accepted only when the session is veto-live and runs
//! > in a filesystem sandbox that keeps the host's root and home read-only.
//! > Otherwise Agent Harbor does not answer: the prompt parks as an
//! > Input-Required question and a Class 1 notification goes out, so the halt
//! > is visible instead of silent.
//!
//! This module is that sentence in code, and it is the only thing standing
//! between an accepted prompt and an unprotected `rm -rf /`. It is therefore
//! written so that **every** way of not knowing comes out as
//! [`GateDecision::Park`]: a missing record, an unreadable one, a stale one,
//! a trace server that stopped answering, a prompt whose accepting option the
//! recognizer could not identify, a deadline about to expire. There is no
//! path through [`SafetyPromptGate::evaluate`] that returns
//! [`GateDecision::Accept`] without positive evidence for all three
//! conditions.
//!
//! # The three conditions, and how each is really checked
//!
//! 1. **The category is enabled.** `--auto-answer safety-prompts`, named
//!    explicitly; `all` does not include it
//!    ([`ah_domain_types::safety_prompts_enabled`]).
//! 2. **The session is veto-live.** [`crate::enforcement_self_test::session_is_veto_live`]
//!    reads the
//!    enforcement self-test S2 recorded on the session: a canary the removal
//!    policy refuses, run through the agent's own shell, denied *and* still
//!    there afterwards. The gate additionally requires the record to be
//!    **fresh** ([`DEFAULT_MAX_RECORD_AGE`]) and, when it is given the
//!    session's veto endpoint, **re-asks the live server** for the same
//!    canary before answering. A self-test that passed an hour ago says
//!    nothing about a server that has since died, and a dead server is
//!    exactly the case in which answering would be worst: the prompt is the
//!    only check left.
//! 3. **The session is sandboxed.**
//!    [`crate::filesystem_sandbox::session_is_sandboxed`] reads the probe
//!    the sandbox itself launched: `/` and the host's home read-only in the
//!    agent's own mount namespace, a write into the host's home refused, and
//!    nothing written through. Not a configuration flag — see
//!    [`crate::filesystem_sandbox`].
//!
//! # Who may write the evidence
//!
//! Both records live in the session's state directory, and the party the gate
//! exists to constrain is the agent. So the directory must not be one the
//! agent can write: a session whose agent could forge "I am sandboxed" would
//! have no gate at all.
//!
//! Two things keep that true, and neither is a comment:
//!
//! * The **enforcement self-test's** verdict is passed to the gate in memory
//!   by whoever ran it ([`SafetyPromptGate::with_measured_veto`]). The
//!   recorder runs the canary itself, before the agent starts, so it never
//!   has to read its own measurement back off a disk the agent might share.
//!   Reading the record is the fallback for a *different process* asking the
//!   same question — the headless MCP permission-prompt tool — and that
//!   process is subject to the same directory rule.
//! * The **sandbox probe's** verdict is necessarily a record, because the
//!   party that can measure a sandbox from inside it is the launcher that
//!   built it, not the recorder. That launcher runs outside the sandbox, and
//!   the directory is handed to it in `AH_SESSION_STATE_DIR`, a name the
//!   Linux sandbox launch does not pass through: its environment is an
//!   allowlist (`ah_cli::agent::start`'s `sandbox_parent_env_is_allowed`,
//!   which admits `AH_CMDTRACE_*` and a fixed list, not `AH_SESSION_*`), so
//!   the sandboxed agent never learns the path. In a sealed (static-posture)
//!   sandbox the directory is outside the writable set as well — and that is
//!   the only posture whose probe can come back positive, so an agent that
//!   could write the record is in a posture whose honest probe would have
//!   said no. A launch with **no** sandbox does inherit the variable, and
//!   that costs nothing for the same reason: such a session has no positive
//!   probe to protect.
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
    /// No current, positive sandbox probe: the host's root and home are not
    /// known to be read-only for this session.
    NotSandboxed,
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
            Self::NotSandboxed => "not_sandboxed",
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

/// What the gate observed when it accepted — the evidence an acceptance is
/// logged with, so a reviewer can tell *why* Agent Harbor was allowed to say
/// yes and not merely that it did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateEvidence {
    /// One sentence naming both conditions and how they were established.
    pub reason: String,
    /// The canary the self-test aimed its removal at.
    pub canary_path: PathBuf,
    /// When the self-test ran (RFC 3339, as recorded).
    pub veto_checked_at: String,
    /// Whether the live veto was re-asked, and refused, at decision time.
    pub veto_rechecked: bool,
    /// When the sandbox probe ran (RFC 3339, as recorded).
    pub sandbox_checked_at: String,
    /// Options of the mount covering `/` inside the session.
    pub root_options: Option<String>,
    /// Options of the mount covering the host's home inside the session.
    pub home_options: Option<String>,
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
    /// `accepted` or `parked`.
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
        }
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
                "this session did not name `safety-prompts` in --auto-answer, so Agent Harbor \
                 does not answer the agent's destructive-command confirmations (`all` does not \
                 include the category)"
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

        let sandbox = match self.current_sandbox_record() {
            Ok(Some(sandbox)) => sandbox,
            Ok(None) => {
                return park(
                    GateRefusal::NotSandboxed,
                    format!(
                        "no current filesystem-sandbox probe is recorded for this session in \
                         {}, so the host's root and home are not known to be read-only for it",
                        self.session_state_dir.display()
                    ),
                );
            }
            Err(reason) => return park(GateRefusal::NotSandboxed, reason),
        };
        if !sandbox.sandboxed {
            return park(
                GateRefusal::NotSandboxed,
                format!(
                    "this session's filesystem-sandbox probe did not prove a read-only host \
                     view: {}",
                    sandbox.reason
                ),
            );
        }

        // Both records are positive and current. The last question is whether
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

        GateDecision::Accept {
            evidence: GateEvidence {
                reason: format!(
                    "the exec-time veto is in force ({}) and the session's sandbox keeps the \
                     host's root and home read-only ({})",
                    veto.reason, sandbox.reason
                ),
                canary_path: veto.canary_path.clone(),
                veto_checked_at: veto.checked_at.clone(),
                veto_rechecked,
                sandbox_checked_at: sandbox.checked_at.clone(),
                root_options: sandbox.root_options.clone(),
                home_options: sandbox.home_options.clone(),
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
        };
        if let Some(path) = &self.log_path {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut line = serde_json::to_vec(&record)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            line.push(b'\n');
            use std::io::Write as _;
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?
                .write_all(&line)?;
        }
        Ok(record)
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

    /// The session's sandbox probe, if one is recorded and current.
    fn current_sandbox_record(&self) -> Result<Option<SandboxProbeOutcome>, String> {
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
    /// live, without running anything.
    fn record_veto(state: &Path, live: bool) -> PathBuf {
        record_veto_at(state, live, &state.join("veto-canary"))
    }

    /// The same, for a caller that needs the canary path back rather than the
    /// record's path — the live re-ask asks about that path, so a test that
    /// asserts on the refusal sentence has to know it.
    fn record_veto_at(state: &Path, live: bool, canary: &Path) -> PathBuf {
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

    fn gate(state: &Path, enabled: bool) -> SafetyPromptGate {
        SafetyPromptGate::new(state, "sess-gate", enabled)
    }

    /// The four permutations of the two conditions, times the category
    /// switch.
    ///
    /// @tag safety-prompts
    /// @spec specs/Agent-Safety-Prompts.md § "Auto-accepting safety prompts" Exactly one combination accepts; everything else parks, and
    /// names which condition it could not establish.
    #[test]
    fn only_veto_live_and_sandboxed_and_enabled_accepts() {
        for enabled in [true, false] {
            for veto_live in [true, false] {
                for sandboxed in [true, false] {
                    let dir = tempfile::tempdir().expect("tempdir");
                    let state = dir.path().join("state");
                    std::fs::create_dir_all(&state).expect("state");
                    record_veto(&state, veto_live);
                    record_sandbox(&state, sandboxed);
                    let decision = gate(&state, enabled).evaluate(&facts());
                    let label =
                        format!("enabled={enabled} veto_live={veto_live} sandboxed={sandboxed}");
                    if enabled && veto_live && sandboxed {
                        assert!(decision.is_accept(), "{label}: {decision:?}");
                        let GateDecision::Accept { evidence } = &decision else {
                            unreachable!()
                        };
                        assert!(
                            !evidence.veto_rechecked,
                            "{label}: no endpoint was given, so nothing was re-asked"
                        );
                        continue;
                    }
                    assert!(!decision.is_accept(), "{label}: {decision:?}");
                    let expected = if !enabled {
                        GateRefusal::CategoryNotEnabled
                    } else if !veto_live {
                        GateRefusal::NotVetoLive
                    } else {
                        GateRefusal::NotSandboxed
                    };
                    assert_eq!(decision.refusal(), Some(expected), "{label}: {decision:?}");
                }
            }
        }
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
            Some(GateRefusal::NotSandboxed)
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
        let canary = record_veto_at(&state, true, &state.join("veto-canary"));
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
            refusal: GateRefusal::NotSandboxed,
            reason: "no probe".to_string(),
        };
        let record = gate.log_decision(None, &unknown, &parked).expect("log the park");
        assert_eq!(record.decision, "parked");
        assert_eq!(record.refusal, Some(GateRefusal::NotSandboxed));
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

    /// A gate with the category off never reads the session's records at all
    /// — the category is the outermost condition, so a session with no
    /// measurements and the category off still parks for the right reason.
    #[test]
    fn the_category_is_the_outermost_condition() {
        let dir = tempfile::tempdir().expect("tempdir");
        let decision = gate(&dir.path().join("nothing-here"), false).evaluate(&facts());
        assert_eq!(decision.refusal(), Some(GateRefusal::CategoryNotEnabled));
        assert!(
            decision.reason().contains("`all` does not include"),
            "{decision:?}"
        );
    }
}
