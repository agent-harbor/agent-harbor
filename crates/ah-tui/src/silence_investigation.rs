// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The investigating agent session a silence incident starts
//! (HD-AREQ3/HD-AREQ4, `specs/Halt-Discovery.md` § "Investigation of silent
//! sessions").
//!
//! With `[anti_halting.proxy_silence] on_silence = "investigate"`, the proxy
//! carries that choice to the recorder with the incident, and the recorder —
//! this process — starts a second agent session whose task is to find out
//! why the recorded session stopped. It ends with one verdict, which is
//! written into the **stalled** session's AHR file and delivered with its
//! incident.
//!
//! # Why the recorder owns the launch
//!
//! Three facts live only here. The recorder is the process that holds the
//! session's AHR file open, so a verdict recorded anywhere else would have
//! to travel back. It runs for exactly one stalled session and for the whole
//! of its life, which is what makes `max_concurrent` and `cooldown` — both
//! "per stalled session" — enforceable at all. And it is unsandboxed by
//! construction (it spawns the agent's sandbox), so it may read the
//! evidence, start a process and write the recording, none of which the
//! investigator may do.
//!
//! # The read-only boundary
//!
//! `specs/Halt-Discovery.md` requires that the investigator "runs sandboxed
//! … cannot send input to the stalled session, resume it or end it". That is
//! enforced in three independent places, because a boundary asserted in one
//! is a boundary that moves:
//!
//! 1. **Here**, in [`investigator_argv`]: the argument vector is built by
//!    this module and never by a caller, and it carries neither
//!    `--no-sandbox` nor any native-bypass flag. There is no code path that
//!    launches an unsandboxed investigator, which is what
//!    `ah_core::recorder_control`'s threat model demands — an unsandboxed
//!    process running as the same user holds the user's whole authority, and
//!    no endpoint can refuse it.
//! 2. **At the session's steering endpoints**: a sandboxed peer is refused
//!    by `ah_core::recorder_control::authorize_steering` (the recorder's
//!    follower socket), by the daemon's control plane
//!    (`ah_server::rpc::server::authorize_session_steering`: `StopTask`,
//!    `ClearTask`, `SendPrompt`) and by the recorder's background-process
//!    control endpoint (`ah_background_proc::control`: `SendKeys`, `Kill`).
//!    The attestation is the kernel's — on Linux, whether the peer shares
//!    this process's PID namespace — so naming a socket, presenting bytes or
//!    writing a file proves nothing.
//! 3. **In the sandbox's filesystem policy**: the investigation runs
//!    `--sandbox-mode static`, which seals the mount tree read-only and
//!    re-opens only the carve-outs named here — its own scratch directory
//!    and, when one is configured, the issue repository. The stalled
//!    session's workspace is in neither, so it is readable and not writable.
//!
//! # What the investigator is given, and what it writes back
//!
//! Evidence is **read** through the ordinary tooling, at paths named in the
//! task prompt: the stalled session's AHR file (`ah agent replay`, including
//! `--print-llm-traffic` when capture is on and `--fast` for the screen the
//! session is sitting on), the hang-diagnosis evidence directory, the halt
//! mechanism catalogue and the repository's open issues. Nothing new is
//! opened into the live session: every path is a file that already exists.
//!
//! The verdict comes back as **one file**, `verdict.json` in the scratch
//! directory, with the shape [`VerdictReport`] describes
//! (`ah agent silence-verdict` writes it, and validates as it does). A file
//! rather than a socket because the investigator must not hold a channel
//! into the stalled session at all, and because a verdict that arrives after
//! the budget expires is still readable. Every field is checked against a
//! closed vocabulary before it reaches an AHR event: the verdict itself, the
//! mechanism id (against `specs/Halt-Mechanisms.md`), what an inconclusive
//! verdict was missing, and the issue **file name** — never a path, never
//! prose. The investigator's reasoning belongs in the issue file and in its
//! own recording.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_command_trace_server::anti_halting::InvestigatorSettings;
use ah_rest_api_contract::{
    INVESTIGATION_MISSING_EVIDENCE, INVESTIGATION_VERDICT_INCONCLUSIVE,
    INVESTIGATION_VERDICT_KNOWN, INVESTIGATION_VERDICTS,
};

/// The file an investigation writes its verdict to, inside its scratch
/// directory.
pub const VERDICT_FILE_NAME: &str = "verdict.json";

/// The verdict an investigation reached, as it is written to
/// [`VERDICT_FILE_NAME`] and as `ah agent silence-verdict` composes it.
///
/// `deny_unknown_fields`: a key this build does not know is a verdict
/// written against a different contract, and guessing at it is how a
/// closed vocabulary stops being closed.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerdictReport {
    /// One of `ah_rest_api_contract::INVESTIGATION_VERDICTS`.
    pub verdict: String,
    /// The catalogued mechanism id, required by `known` and refused
    /// otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mechanism: Option<String>,
    /// What an `inconclusive` verdict was missing: values of
    /// `ah_rest_api_contract::INVESTIGATION_MISSING_EVIDENCE`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_evidence: Vec<String>,
    /// The bare file name of the issue this investigation filed or appended
    /// an occurrence to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    /// The investigating session's own id, as `ah agent silence-verdict`
    /// read it from its `AH_SESSION_ID` — or as the agent wrote it, since it
    /// owns this file. Bounded by [`is_investigation_session_id`], not
    /// merely "a safe path component": the value is published on a channel
    /// labelled substrate-trusted, so it carries neither prose nor a
    /// control sequence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// A verdict that passed every vocabulary check: what may be recorded and
/// delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedVerdict {
    /// The verdict word.
    pub verdict: String,
    /// The catalogued mechanism, empty unless `known`.
    pub mechanism: String,
    /// The detector the **catalogue** names for that mechanism, read here
    /// rather than taken from the investigator, empty otherwise.
    pub detector: String,
    /// The missing-evidence values, comma-separated; empty otherwise.
    pub missing_evidence: String,
    /// The issue file name, empty when none was filed.
    pub issue: String,
    /// The investigating session's id, empty when it named none.
    pub session: String,
}

/// Why a verdict file was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VerdictError {
    /// No verdict file was written (the usual shape of a budget overrun).
    #[error("the investigation wrote no {VERDICT_FILE_NAME}")]
    Missing,
    /// The file is not the JSON this build reads.
    #[error("the verdict file is not a verdict report: {0}")]
    Malformed(String),
    /// A field held something outside its closed vocabulary.
    #[error("{0}")]
    Vocabulary(String),
}

/// The most bytes of `verdict.json` that are read.
///
/// A verdict is a verdict word, a catalogued mechanism id, up to nine
/// closed-vocabulary strings, a bare file name and a session id. 64 KiB is
/// orders of magnitude more than that needs and small enough that a runaway
/// agent cannot make the recorder of the session it is investigating read a
/// large file. Deliberately the same figure as
/// `ah_background_proc::control::MAX_REQUEST_BYTES`, which bounds the other
/// input an agent controls.
pub const MAX_VERDICT_BYTES: usize = 64 * 1024;

/// The longest issue file name accepted, in bytes.
///
/// Every value in a recorded verdict needs a bound, not only a charset: a
/// slug of 100 kB of lowercase words satisfies the shape, and this field is
/// recorded in the AHR and published over REST and SSE. 160 is generous
/// against the real names in `issues/` (the longest is well under half it)
/// and far below anything that costs a reader something.
pub const MAX_ISSUE_FILE_NAME: usize = 160;

/// The most `missing_evidence` entries one verdict may carry.
///
/// The vocabulary ([`INVESTIGATION_MISSING_EVIDENCE`]) has nine members and
/// the field is recorded as one joined string, so there is no reason for a
/// verdict to carry more entries than the vocabulary has distinct values.
/// Without a cap, a `Vec` of 200k repetitions of a valid value passes every
/// per-element check and becomes a megabyte-and-a-bit field in the AHR and
/// in the notification summary.
pub const MAX_MISSING_EVIDENCE: usize = INVESTIGATION_MISSING_EVIDENCE.len();

/// The longest `session` value accepted, in bytes. A session id this build
/// mints is a short slug; see [`is_investigation_session_id`].
pub const MAX_INVESTIGATION_SESSION_ID: usize = 128;

/// Whether `value` is a session id this build will record in a
/// `trust: substrate` field.
///
/// `ah_core::recorder_control::is_safe_session_id` answers a different
/// question — "is this one ordinary path component" — and so accepts
/// newlines, carriage returns, ESC sequences, spaces, arbitrary Unicode and
/// any length. That is the right check for opening a file and the wrong one
/// for a value an **agent** chooses (it owns the scratch directory and can
/// write `verdict.json` itself) that is then published on a channel labelled
/// substrate-trusted. So this is the shape, bounded: lower-case ASCII
/// alphanumerics, `-` and `_`, up to [`MAX_INVESTIGATION_SESSION_ID`] bytes,
/// which is what every session id this build mints looks like.
#[must_use]
pub fn is_investigation_session_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_INVESTIGATION_SESSION_ID
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        // Still a path component, which is what the recorder uses it as.
        && ah_core::recorder_control::is_safe_session_id(value)
}

/// Whether `name` is a bare issue file name in the shape
/// `ah-lib/specs/Issue-Files.md` fixes: `YYYY-MM-DD-<kebab-slug>.org` over
/// `[a-z0-9-]`, with no directory part and no `..`, and at most
/// [`MAX_ISSUE_FILE_NAME`] bytes.
///
/// Deliberately stricter than "a path that happens to exist": this value is
/// chosen by an agent and ends up in a recorded event, so the shape is the
/// guarantee, not the file system.
#[must_use]
pub fn is_issue_file_name(name: &str) -> bool {
    if name.len() > MAX_ISSUE_FILE_NAME {
        return false;
    }
    let Some(rest) = name.strip_suffix(".org") else {
        return false;
    };
    // ASCII first, and before `split_at`: a multi-byte character at byte 10
    // would panic on a char boundary, and the shape allows none anyway.
    if rest.len() < 12 || !rest.is_ascii() {
        return false;
    }
    let (date, slug) = rest.split_at(10);
    let mut date_chars = date.chars();
    let shaped = (0..10).all(|index| match (index, date_chars.next()) {
        (4 | 7, Some('-')) => true,
        (4 | 7, _) => false,
        (_, Some(c)) => c.is_ascii_digit(),
        (_, None) => false,
    });
    if !shaped {
        return false;
    }
    let Some(slug) = slug.strip_prefix('-') else {
        return false;
    };
    !slug.is_empty()
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--")
        && slug.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

impl VerdictReport {
    /// Check every field against its closed vocabulary.
    ///
    /// # Errors
    ///
    /// When the verdict word, the mechanism id, a missing-evidence value or
    /// the issue file name is outside the vocabulary, or when a field is
    /// present on a verdict that has no use for it — `mechanism` on
    /// anything but `known` is a verdict that does not mean what it says,
    /// not a harmless extra.
    pub fn validate(&self) -> Result<ValidatedVerdict, VerdictError> {
        let verdict = self.verdict.trim();
        if !INVESTIGATION_VERDICTS.contains(&verdict) {
            return Err(VerdictError::Vocabulary(format!(
                "{verdict:?} is not one of {}",
                INVESTIGATION_VERDICTS.join(", ")
            )));
        }
        let mechanism = self.mechanism.as_deref().map(str::trim).unwrap_or_default();
        let detector = match verdict {
            INVESTIGATION_VERDICT_KNOWN => {
                let Some(entry) = ah_hang_diag::halt_mechanisms::mechanism(mechanism) else {
                    // A `silence.*` id is the mistake worth naming: it is
                    // the investigation's input restated as its answer.
                    let hint = match mechanism.strip_prefix("silence.") {
                        Some(class)
                            if ah_hang_diag::halt_mechanisms::SILENCE_CLASSES.contains(&class) =>
                        {
                            "; a silence class is what the detector saw, not a halting mechanism"
                        }
                        _ => "",
                    };
                    return Err(VerdictError::Vocabulary(format!(
                        "a `known` verdict must name an entry of specs/Halt-Mechanisms.md, and \
                         {mechanism:?} is not one{hint}"
                    )));
                };
                entry.detector.to_string()
            }
            _ => {
                if !mechanism.is_empty() {
                    return Err(VerdictError::Vocabulary(format!(
                        "a {verdict:?} verdict names no mechanism, but this one names \
                         {mechanism:?}"
                    )));
                }
                String::new()
            }
        };
        // Deduplicated before it is counted: the field is a joined set of
        // closed values, so a repeated value carries nothing, and dropping
        // the repeats is what makes the cardinality cap a bound on content
        // rather than on how carelessly the agent wrote it. Order of first
        // appearance is kept so the recorded string is the agent's own
        // ordering.
        // The order of the three checks is the bound. Each element is
        // vocabulary-checked **before** it can enter `missing`, and the
        // membership scan that deduplicates is therefore over a list whose
        // length is capped by the vocabulary itself — nine. The cap is
        // checked as the list grows rather than after the loop, so the loop
        // cannot run long whatever the input length.
        //
        // Written the other way round it was quadratic in the *input*: a
        // 10^6-element array of distinct values is ~5x10^11 comparisons and
        // about a gigabyte resident, run synchronously in a task inside the
        // stalled production session's recorder. A runaway agent reaches
        // that as easily as a hostile one.
        let mut missing: Vec<&str> = Vec::new();
        for value in self.missing_evidence.iter().map(|value| value.trim()) {
            if !INVESTIGATION_MISSING_EVIDENCE.contains(&value) {
                return Err(VerdictError::Vocabulary(format!(
                    "{value:?} is not one of {}",
                    INVESTIGATION_MISSING_EVIDENCE.join(", ")
                )));
            }
            if missing.contains(&value) {
                continue;
            }
            if missing.len() == MAX_MISSING_EVIDENCE {
                // Unreachable while the cap equals the vocabulary's size
                // (every value is in the vocabulary and distinct values are
                // at most that many), and kept so narrowing the cap stays a
                // one-line change with a refusal already behind it.
                return Err(VerdictError::Vocabulary(format!(
                    "a verdict names at most {MAX_MISSING_EVIDENCE} distinct missing-evidence \
                     values"
                )));
            }
            missing.push(value);
        }
        if verdict != INVESTIGATION_VERDICT_INCONCLUSIVE && !missing.is_empty() {
            return Err(VerdictError::Vocabulary(format!(
                "only an `inconclusive` verdict says what evidence was missing, and this one is \
                 {verdict:?}"
            )));
        }
        let issue = self.issue.as_deref().map(str::trim).unwrap_or_default();
        if !issue.is_empty() && !is_issue_file_name(issue) {
            return Err(VerdictError::Vocabulary(format!(
                "{issue:?} is not a bare YYYY-MM-DD-<kebab-slug>.org issue file name"
            )));
        }
        let session = self.session.as_deref().map(str::trim).unwrap_or_default();
        if !session.is_empty() && !is_investigation_session_id(session) {
            return Err(VerdictError::Vocabulary(format!(
                "{session:?} is not a session id: at most {MAX_INVESTIGATION_SESSION_ID} bytes \
                 of lower-case ASCII, digits, `-` and `_`"
            )));
        }
        Ok(ValidatedVerdict {
            verdict: verdict.to_string(),
            mechanism: mechanism.to_string(),
            detector,
            missing_evidence: missing.join(","),
            issue: issue.to_string(),
            session: session.to_string(),
        })
    }
}

/// What one investigation produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvestigationOutcome {
    /// The verdict, after validation.
    pub verdict: ValidatedVerdict,
    /// How long the investigation ran.
    pub duration: Duration,
    /// Why the recorder had to supply the verdict itself, when the
    /// investigation did not leave a usable one. `None` when it did.
    pub substituted: Option<String>,
}

/// The verdict a recorder records when an investigation left none it can
/// use: `inconclusive`, saying which evidence was missing.
///
/// A silence that was investigated and produced nothing is still a fact
/// worth recording — the alternative is a standing incident with no answer,
/// which is what the investigation was started to avoid. `other` rather than
/// a more specific value because the recorder cannot know what the
/// investigation could not get; the reason is in the log and in the
/// investigation's own recording.
fn substituted_verdict() -> ValidatedVerdict {
    ValidatedVerdict {
        verdict: INVESTIGATION_VERDICT_INCONCLUSIVE.to_string(),
        mechanism: String::new(),
        detector: String::new(),
        missing_evidence: "other".to_string(),
        issue: String::new(),
        session: String::new(),
    }
}

/// Run one investigation to its verdict.
///
/// Creates `scratch`, launches the investigating agent with
/// [`investigator_argv`], waits at most `settings.time_budget`, and reads
/// the verdict it left. A budget overrun, a launch that fails and a verdict
/// that does not validate all end the same way: an `inconclusive` verdict
/// with the reason in [`InvestigationOutcome::substituted`], because an
/// investigated silence must reach an answer rather than leave the reader
/// with a standing incident and nothing else.
///
/// The child is killed on the budget, and its process group with it where
/// the platform has one: an agent that left a command running must not
/// outlive the investigation that started it.
///
/// # Errors
///
/// Only when `scratch` cannot be created — the one failure that makes the
/// launch pointless, since the verdict has nowhere to land.
pub async fn run_investigation(
    ah_bin: &Path,
    settings: &InvestigatorSettings,
    scratch: &Path,
    prompt: &str,
) -> std::io::Result<InvestigationOutcome> {
    std::fs::create_dir_all(scratch)?;
    // A verdict left by an earlier investigation of this incident is not
    // this one's answer.
    let _ = std::fs::remove_file(scratch.join(VERDICT_FILE_NAME));

    let started = Instant::now();
    let argv = investigator_argv(ah_bin, settings, scratch, prompt);
    let mut command = tokio::process::Command::new(&argv[0]);
    command.args(&argv[1..]).current_dir(scratch);
    #[cfg(unix)]
    command.process_group(0);
    // The investigation talks to nobody: its stdin is closed so a prompt it
    // somehow reaches cannot wait on a terminal the recorder owns.
    command.stdin(std::process::Stdio::null());

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return Ok(InvestigationOutcome {
                verdict: substituted_verdict(),
                duration: started.elapsed(),
                substituted: Some(format!(
                    "the investigating agent could not be started: {error}"
                )),
            });
        }
    };

    let overran = match tokio::time::timeout(settings.time_budget, child.wait()).await {
        Ok(Ok(_status)) => None,
        Ok(Err(error)) => Some(format!(
            "the investigating agent could not be waited on: {error}"
        )),
        Err(_elapsed) => {
            // The whole process group, not only the child: the launcher
            // starts an agent, which starts commands, and an investigation
            // that is over must not leave any of them running. The group is
            // this child's own (`process_group(0)` above), so nothing of the
            // recorder's is in it.
            #[cfg(unix)]
            if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
                // SAFETY: a negative pid signals the process group led by
                // `pid`, which this launch created and nothing else is in.
                unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
            let _ = child.start_kill();
            // Reaped so the child does not linger as a zombie; the kill has
            // already been sent, so this does not wait on the budget again.
            let _ = child.wait().await;
            Some(format!(
                "the investigation ran past its time_budget of {} s and was stopped",
                settings.time_budget.as_secs()
            ))
        }
    };

    // The verdict is read even after an overrun: an investigation that
    // reached one and then kept working has still answered.
    match read_verdict(scratch) {
        Ok(verdict) => Ok(InvestigationOutcome {
            verdict,
            duration: started.elapsed(),
            substituted: overran,
        }),
        Err(error) => Ok(InvestigationOutcome {
            verdict: substituted_verdict(),
            duration: started.elapsed(),
            substituted: Some(match overran {
                Some(overran) => format!("{overran}; {error}"),
                None => error.to_string(),
            }),
        }),
    }
}

/// Read and validate the verdict an investigation left in `scratch`.
///
/// # Errors
///
/// [`VerdictError::Missing`] when there is no file (what a budget overrun
/// usually looks like), and the other variants when there is one that
/// cannot be trusted.
pub fn read_verdict(scratch: &Path) -> Result<ValidatedVerdict, VerdictError> {
    let path = scratch.join(VERDICT_FILE_NAME);
    let file = std::fs::File::open(&path).map_err(|_| VerdictError::Missing)?;
    // Read at most the cap plus one byte, so a file at the cap is accepted
    // and the first byte over it is detected without reading the rest.
    //
    // The bound comes before the parse because the parse is the expensive
    // half and this file belongs to the agent: the scratch directory is its
    // cwd and its one `--mount-rw`, so it can write a gigabyte there as
    // easily by accident as on purpose, and the reader is a task inside the
    // *stalled production session's* recorder. `ah-background-proc`'s
    // control endpoint bounds its input for the same reason
    // (`MAX_REQUEST_BYTES`).
    use std::io::Read as _;
    let mut bytes = Vec::new();
    file.take(MAX_VERDICT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| VerdictError::Malformed(format!("read {VERDICT_FILE_NAME}: {error}")))?;
    if bytes.len() > MAX_VERDICT_BYTES {
        return Err(VerdictError::Malformed(format!(
            "{VERDICT_FILE_NAME} is larger than {MAX_VERDICT_BYTES} bytes; a verdict is a handful \
             of closed-vocabulary fields"
        )));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| VerdictError::Malformed(format!("{VERDICT_FILE_NAME} is not UTF-8")))?;
    let report: VerdictReport =
        serde_json::from_str(&text).map_err(|error| VerdictError::Malformed(error.to_string()))?;
    report.validate()
}

/// Why an incident did not start an investigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotInvestigated {
    /// `on_silence` is not `investigate`, so nothing was asked for.
    NotRequested,
    /// `max_concurrent` investigations of this session are already running.
    AlreadyRunning {
        /// How many.
        running: usize,
    },
    /// This session was investigated within `cooldown`.
    Cooling {
        /// How long is left of it.
        remaining: Duration,
    },
}

impl std::fmt::Display for NotInvestigated {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRequested => {
                f.write_str("[anti_halting.proxy_silence] on_silence is not \"investigate\"")
            }
            Self::AlreadyRunning { running } => write!(
                f,
                "{running} investigation(s) of this session are already running, which is its \
                 max_concurrent"
            ),
            Self::Cooling { remaining } => write!(
                f,
                "this session was investigated within its cooldown; {} s of it are left",
                remaining.as_secs()
            ),
        }
    }
}

/// The per-stalled-session budget: how many investigations of **this**
/// session may run, and how soon after one another.
///
/// Both limits are the stalled session's, which is what
/// `specs/Halt-Discovery.md` says of `cooldown` and what this process can
/// actually hold: a fleet-wide cap would need a registry Agent Harbor does
/// not keep, and a limit nothing enforces is worse than one whose scope is
/// written down.
#[derive(Debug)]
pub struct SilenceInvestigations {
    settings: InvestigatorSettings,
    running: usize,
    /// When the last investigation of this session **started**, measured on
    /// the monotonic clock so a wall-clock change cannot shorten a cooldown.
    /// From the start rather than the end, so a long investigation does not
    /// extend the quiet period beyond what was configured.
    last_started: Option<Instant>,
}

impl SilenceInvestigations {
    /// A budget for `settings`.
    #[must_use]
    pub fn new(settings: InvestigatorSettings) -> Self {
        Self {
            settings,
            running: 0,
            last_started: None,
        }
    }

    /// The settings this budget was built from.
    #[must_use]
    pub fn settings(&self) -> &InvestigatorSettings {
        &self.settings
    }

    /// Take a slot for an investigation starting at `now`, or say why not.
    ///
    /// # Errors
    ///
    /// [`NotInvestigated`] when the concurrency cap or the cooldown refuses
    /// it. A refusal takes no slot.
    pub fn admit(&mut self, now: Instant) -> Result<(), NotInvestigated> {
        if self.running >= self.settings.max_concurrent {
            return Err(NotInvestigated::AlreadyRunning {
                running: self.running,
            });
        }
        if let Some(started) = self.last_started {
            let since = now.saturating_duration_since(started);
            if since < self.settings.cooldown {
                return Err(NotInvestigated::Cooling {
                    remaining: self.settings.cooldown - since,
                });
            }
        }
        self.running += 1;
        self.last_started = Some(now);
        Ok(())
    }

    /// Release the slot an [`Self::admit`] took.
    pub fn finished(&mut self) {
        self.running = self.running.saturating_sub(1);
    }

    /// How many investigations of this session are running.
    #[must_use]
    pub fn running(&self) -> usize {
        self.running
    }
}

/// Where one investigation keeps its scratch: the only directory it may
/// write, and where its verdict is read from.
///
/// Under the runtime-state root rather than the workspace, so nothing an
/// investigation writes can be mistaken for the stalled session's work, and
/// so an `AH_HOME` that isolates a test isolates these too.
#[must_use]
pub fn investigation_scratch_dir(session_id: &str, incident_id: &str) -> Option<PathBuf> {
    // Both ids are path components, and an id that is not one resolves
    // nothing rather than escaping the runtime-state root. The same rule
    // `ah_core::recorder_control::is_safe_session_id` applies to a session
    // id, applied to the incident as well: it reaches this process over a
    // socket.
    let safe = |value: &str| ah_core::recorder_control::is_safe_session_id(value);
    if !safe(session_id) || !safe(incident_id) {
        return None;
    }
    Some(
        ah_domain_types::ah_run_dir()?
            .join("investigations")
            .join(session_id)
            .join(incident_id),
    )
}

/// The flags an investigation launch must never carry.
///
/// Each one would hand the investigating agent the user's own authority: an
/// unsandboxed process running as this user can `ah session prompt` the
/// stalled session, read every recording and debug the recorder itself
/// (`ah_core::recorder_control`, threat model). The list is matched as whole
/// arguments and as the `--flag=value` spelling.
pub const FORBIDDEN_INVESTIGATOR_FLAGS: &[&str] = &[
    "--no-sandbox",
    "--dangerously-skip-permissions",
    "--yolo",
    "--full-auto",
    "--bypass-permissions",
];

/// The `ah` subcommands an investigation may be launched as.
///
/// `settings.agent` becomes `argv[1]`, the subcommand. clap already refuses a
/// name that is not a subcommand, so an arbitrary value fails closed rather
/// than running something else — but "fails closed" is not the same as
/// "cannot be chosen", and the closed list is cheap. These are the direct
/// launchers of `AGENTS.md`'s command index, each of which is sandbox-on by
/// default; `ah agent start` is deliberately absent, because its default is
/// the opposite.
pub const INVESTIGATOR_AGENTS: &[&str] = &["claude", "codex", "goose", "grok", "muse", "opencode"];

/// The configured agent, or the spec's default when the configured value is
/// not one Agent Harbor launches this way ([`INVESTIGATOR_AGENTS`]).
fn investigator_agent(settings: &InvestigatorSettings) -> String {
    let configured = plain_value(&settings.agent);
    match configured {
        Some(agent) if INVESTIGATOR_AGENTS.contains(&agent) => agent.to_string(),
        _ => InvestigatorSettings::default().agent,
    }
}

/// The issue repository as a writable carve-out, or `None`.
///
/// Two rules, and both are about the same failure. The value reaches
/// `--mount-rw`, which is a path the sandbox re-opens for writing:
///
/// - A leading `~` is expanded here. This codebase expands tildes per-key
///   with `shellexpand::tilde`, and `specs/Configuration.md` prints
///   `issue_repository = "~/ah/dev/agent-harbor"`. Unexpanded, that is a
///   *relative* path against the scratch directory: the carve-out points at
///   somewhere that does not exist while the task tells the agent to file
///   into `~/...`, which its own shell does expand — into a read-only path.
///   A `novel` verdict then files nothing, with no diagnostic.
/// - A value that is still not absolute after expansion is refused. A
///   relative carve-out is never what was meant, and resolving it against
///   the scratch directory would silently mount the wrong tree.
fn issue_repository_mount(settings: &InvestigatorSettings) -> Option<String> {
    let configured = plain_value(&settings.issue_repository)?;
    let expanded = shellexpand::tilde(configured).into_owned();
    if !Path::new(&expanded).is_absolute() {
        tracing::warn!(
            configured,
            expanded,
            "[anti_halting.proxy_silence.investigator] issue_repository is not an absolute path, \
             so it is not opened for writing and no bug report is filed"
        );
        return None;
    }
    Some(expanded)
}

/// The command line that launches one investigation.
///
/// `ah_bin` is this recorder's own executable, so the investigation runs the
/// build that started it rather than whatever is on a `PATH` the stalled
/// session may have changed.
///
/// The shape is a **direct launcher** (`ah claude …`, `ah codex …`), which
/// is sandboxed unless told otherwise — the opposite default from
/// `ah agent start`, and the reason this is the launch used. Nothing here
/// emits any of [`FORBIDDEN_INVESTIGATOR_FLAGS`], and
/// `an_investigator_is_never_launched_unsandboxed` proves it over every
/// setting shape.
///
/// `--sandbox-mode static` seals the mount tree read-only, so the carve-outs
/// below are the complete writable set: the scratch directory, and the issue
/// repository when one is configured. The stalled session's workspace is in
/// neither.
#[must_use]
pub fn investigator_argv(
    ah_bin: &Path,
    settings: &InvestigatorSettings,
    scratch: &Path,
    prompt: &str,
) -> Vec<String> {
    let mut argv = vec![
        ah_bin.to_string_lossy().into_owned(),
        investigator_agent(settings),
        // The investigation has no terminal and no person: it runs its task
        // and ends.
        "--non-interactive".to_string(),
        // Static: the mount tree is sealed read-only and only the carve-outs
        // below are re-opened. The stalled session's workspace is in
        // neither, so it is readable and not writable.
        "--sandbox-mode".to_string(),
        "static".to_string(),
        // The investigation has no repository of its own to branch, and
        // nothing it does belongs in the stalled session's. Both are the
        // direct launchers' defaults today; passing them makes the launch
        // independent of a default changing under it.
        "--working-copy".to_string(),
        "in-place".to_string(),
        "--fs-snapshots".to_string(),
        "disable".to_string(),
        // Its own managed home, which is where "none of that session's
        // credentials" is actually enforced: the investigation is given a
        // home and a credential selection of its own and inherits none of
        // the stalled session's. (`--home-isolation isolated` is the
        // default; see the spec's coverage notes for what this does not
        // cover.)
        "--home-isolation".to_string(),
        "isolated".to_string(),
        "--cwd".to_string(),
        scratch.to_string_lossy().into_owned(),
        "--mount-rw".to_string(),
        scratch.to_string_lossy().into_owned(),
    ];
    if let Some(issue_repository) = issue_repository_mount(settings) {
        argv.push("--mount-rw".to_string());
        argv.push(issue_repository);
    }
    if let Some(model) = plain_value(&settings.model) {
        argv.push("--model".to_string());
        argv.push(model.to_string());
    }
    // End of options. The task is a positional, and it is the one argument
    // whose content this process does not choose — it carries paths, and a
    // future brief could carry a value that starts with `-`. With the
    // separator, clap cannot read any of it as a flag.
    argv.push("--".to_string());
    argv.push(prompt.to_string());
    argv
}

/// A configured value that may be passed as an argument, or `None`.
///
/// A value is a value: one that is empty, or that begins with `-`, is **not**
/// put on the command line. An agent name, a model or a repository path that
/// is shaped like an option is a misconfiguration, and the two ways it could
/// go wrong are both bad — clap takes the next token as the option's value
/// and the one after as a stray flag, or the flag the value spells is parsed
/// as itself. `an_investigator_is_never_launched_unsandboxed` drives exactly
/// that case, because this is the one place a configuration layer could try
/// to reach the launch's own arguments.
///
/// A dropped value degrades safely: no `--model` leaves the agent's default,
/// and no issue repository files no bug report, which is what an empty one
/// already means.
fn plain_value(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty() && !value.starts_with('-')).then_some(value)
}

/// Everything an investigation is told about the silence it is to explain.
///
/// Only substrate-computed facts and paths: the class and the detail come
/// from the proxy's closed vocabulary, and every path is one this process
/// resolved. The stalled session's own content is not quoted here — the
/// investigation reads it itself, from the files named, where it is plainly
/// the agent's words rather than the task's.
#[derive(Debug, Clone, Default)]
pub struct InvestigationBrief {
    /// The stalled session.
    pub session_id: String,
    /// The silence incident.
    pub incident_id: String,
    /// Its class: one of the four of `specs/Halt-Discovery.md`.
    pub class: String,
    /// The proxy's description of the last exchange.
    pub detail: String,
    /// How long the session had been silent.
    pub silent: Duration,
    /// The `interventionId` of an open Anti-Halting Monitor incident the
    /// silence was linked to, when there was one.
    pub linked_intervention_id: String,
    /// The stalled session's AHR recording, when it has one.
    pub ahr_path: Option<PathBuf>,
    /// Its hang-diagnosis evidence directory, when one is configured.
    pub evidence_dir: Option<PathBuf>,
    /// Its workspace, which the investigation may read and not write.
    pub workspace: Option<PathBuf>,
}

/// The most bytes `[anti_halting.proxy_silence.investigator] prompt_file`
/// may hold (HD-AREQ9, `specs/Halt-Discovery.md` § "The operator's prompt
/// file").
///
/// Instructions, not evidence: a fleet's filing rules fit in a page, and the
/// bound keeps a mis-pointed path (a log, a binary) from becoming the bulk of
/// an agent's task. The text also travels inside the task argument of the
/// investigation's command line, where a single argument is bounded by the
/// platform (128 KiB on Linux).
pub const OPERATOR_PROMPT_MAX_BYTES: usize = 32 * 1024;

/// The key [`read_operator_prompt`]'s refusals name.
const PROMPT_FILE_KEY: &str = "[anti_halting.proxy_silence.investigator] prompt_file";

/// The operator's instructions for an investigation, read from
/// `prompt_file` (HD-AREQ9), or `None` when no file is configured.
///
/// The **one** reader of the key: the launcher calls it at launch, to decide
/// whether the session is investigated at all, and the recorder calls it
/// for each investigation ([`investigation_task`]), so the two can never
/// disagree about what a usable file is.
///
/// # Errors
///
/// A reason that names the key, the configured value and what is wrong,
/// when the configured file cannot be used: a path that is not absolute
/// after `~` expansion (the same rule `issue_repository` follows, and for
/// the same reason — a relative path would resolve against whatever
/// directory the reader happens to run in), one that does not exist or is
/// not a regular file, one that cannot be read, text over
/// [`OPERATOR_PROMPT_MAX_BYTES`], bytes that are not UTF-8 or that hold a
/// NUL, or a file with nothing but whitespace in it. An empty file is
/// refused rather than read as "no instructions": a configured file that
/// says nothing is a mistake, and an investigation that quietly lacks the
/// fleet's filing rules is the failure the operator would not see.
pub fn read_operator_prompt(settings: &InvestigatorSettings) -> Result<Option<String>, String> {
    use std::io::Read as _;

    let configured = settings.prompt_file.trim();
    if configured.is_empty() {
        return Ok(None);
    }
    let refuse = |why: String| format!("{PROMPT_FILE_KEY} = {configured:?} {why}");
    let expanded = shellexpand::tilde(configured).into_owned();
    let path = Path::new(&expanded);
    if !path.is_absolute() {
        return Err(refuse("is not an absolute path".to_string()));
    }
    // Opened without blocking and judged by the handle it opened, not by a
    // look at the path beforehand: a FIFO opened for reading blocks until a
    // writer arrives, and a path checked and then opened can be swapped for
    // one in between. `O_NONBLOCK` makes that open return at once, and it
    // changes nothing for the regular file that is the only thing read.
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|error| refuse(format!("cannot be read: {error}")))?;
    let metadata = file.metadata().map_err(|error| refuse(format!("cannot be read: {error}")))?;
    if !metadata.is_file() {
        return Err(refuse("is not a regular file".to_string()));
    }
    // One byte past the bound is enough to know it is over, and a file that
    // grows while it is read cannot make this read more than that.
    let mut bytes = Vec::new();
    file.take(OPERATOR_PROMPT_MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| refuse(format!("cannot be read: {error}")))?;
    if bytes.len() > OPERATOR_PROMPT_MAX_BYTES {
        return Err(refuse(format!(
            "is larger than {} KiB",
            OPERATOR_PROMPT_MAX_BYTES / 1024
        )));
    }
    let text = String::from_utf8(bytes).map_err(|_| refuse("is not UTF-8 text".to_string()))?;
    // A NUL is valid UTF-8, but the task travels as a command-line argument,
    // which cannot carry one: the launch would fail after the budget had
    // admitted it. Refused here, where the reason can name the key.
    if text.contains('\0') {
        return Err(refuse("contains a NUL byte".to_string()));
    }
    if text.trim().is_empty() {
        return Err(refuse("is empty".to_string()));
    }
    Ok(Some(text))
}

/// The task for one investigation, with the operator's prompt file read
/// now (HD-AREQ9): what the recorder launches.
///
/// Read per investigation rather than once per recorder, so an edited file
/// reaches a session that is already running.
///
/// # Errors
///
/// [`read_operator_prompt`]'s, when the configured file cannot be used. The
/// caller then starts no investigation: one launched without the
/// instructions the operator configured would file somewhere they did not
/// mean, or not at all, and say nothing about it.
pub fn investigation_task(
    brief: &InvestigationBrief,
    settings: &InvestigatorSettings,
) -> Result<String, String> {
    let operator_prompt = read_operator_prompt(settings)?;
    Ok(investigation_prompt(
        brief,
        settings,
        operator_prompt.as_deref(),
    ))
}

/// The task an investigation is launched with.
///
/// It names the evidence and the two rules that make the verdict usable: it
/// is judged against the catalogue, and it is written as one file. The
/// operator's instructions (`operator_prompt`, HD-AREQ9) come **last**, after
/// all of that, under a heading that says they add to it and lift none of
/// it.
#[must_use]
pub fn investigation_prompt(
    brief: &InvestigationBrief,
    settings: &InvestigatorSettings,
    operator_prompt: Option<&str>,
) -> String {
    let mut task = String::new();
    task.push_str(
        "You are investigating why an Agent Harbor session stopped making LLM requests. \
         Work out why, and end by writing exactly one verdict.\n\n",
    );
    task.push_str("## What is known\n\n");
    task.push_str(&format!("- Stalled session: {}\n", brief.session_id));
    task.push_str(&format!("- Silence incident: {}\n", brief.incident_id));
    task.push_str(&format!(
        "- Silence class: {} (the last exchange: {})\n",
        brief.class, brief.detail
    ));
    task.push_str(&format!("- Silent for: {} s\n", brief.silent.as_secs()));
    if !brief.linked_intervention_id.is_empty() {
        task.push_str(&format!(
            // An Anti-Halting Monitor `interventionId`, or a provider
            // overload (`overload-resume:` / `overload-sequence:`).
            "- An open incident may already explain it: {}\n",
            brief.linked_intervention_id
        ));
    }
    task.push_str("\n## The evidence, all read-only\n\n");
    match &brief.ahr_path {
        Some(path) => {
            let path = path.display();
            task.push_str(&format!(
                "- The session's recording: `{path}`.\n  \
                 `ah agent replay {path} --fast` renders the screen it is sitting on.\n  \
                 `ah agent replay {path} --print-llm-traffic` prints its captured LLM traffic, \
                 when `[monitoring] record-llm-traffic-in-ahr` was on for it.\n"
            ));
        }
        None => task.push_str(
            "- The session has no recording, so neither its screen nor its LLM traffic can be \
             read. Say so with `--missing ahr` if that is what stops you.\n",
        ),
    }
    if let Some(dir) = &brief.evidence_dir {
        task.push_str(&format!(
            "- Hang diagnoses of its commands: `{}`. Read one with `ah agent evidence show \
             <bundle.json>`.\n",
            dir.display()
        ));
    }
    if let Some(workspace) = &brief.workspace {
        task.push_str(&format!(
            "- Its workspace: `{}`. You may read it. You cannot write it, and you must not try \
             to.\n",
            workspace.display()
        ));
    }
    task.push_str(
        "- The halt mechanism catalogue: `specs/Halt-Mechanisms.md` in the Agent Harbor \
         repository. It is the closed list your verdict is judged against.\n\
         - The repository's open issues: its `issues/` directory.\n\n",
    );
    task.push_str("## What you must not do\n\n");
    task.push_str(
        "You are a reader. Do not type into the stalled session, do not resume it, do not stop \
         it, and do not kill any of its processes. Those attempts are refused, and making them \
         wastes your budget.\n\n",
    );
    task.push_str("## The verdict\n\n");
    task.push_str(
        "End by running exactly one of these in this directory:\n\n\
         ```sh\n\
         ah agent silence-verdict --verdict known --mechanism <id-from-the-catalogue>\n\
         ah agent silence-verdict --verdict novel [--issue <YYYY-MM-DD-slug.org>]\n\
         ah agent silence-verdict --verdict not_a_stall\n\
         ah agent silence-verdict --verdict inconclusive --missing <what-you-could-not-get>\n\
         ```\n\n\
         `known` needs an id that is in the catalogue; nothing else is accepted. `novel` means \
         no catalogued mechanism explains the evidence.\n\n",
    );
    // The same resolution the carve-out uses, so the directory the task
    // names is the directory the sandbox opened for writing. Telling the
    // agent to file into a path that is not writable is worse than telling
    // it to file nothing.
    match issue_repository_mount(settings) {
        None => task.push_str(
            "No issue repository is configured, so file no bug report: record the verdict and \
             stop.\n",
        ),
        Some(repository) => task.push_str(&format!(
            "On `novel`, file a bug report in `{repository}` following its \
             `ah-lib/guides/Recording-Issues.md`: search `issues/` first, and when an open issue \
             already describes this mechanism append this occurrence to it as a dated section \
             after `* Related` instead of filing a second one. Validate what you write with \
             `ah lint issues/`, and pass its file name to `--issue`.\n"
        )),
    }
    task.push_str(&format!(
        "\nYou have {} minutes.\n",
        settings.time_budget.as_secs().div_ceil(60)
    ));
    // HD-AREQ9: last, after everything Agent Harbor's own task says, so the
    // operator's text cannot be mistaken for the evidence or the verdict
    // contract. Coming last also makes it the part an agent may read as the
    // final word, which is why its heading restates that it lifts none of
    // the task above — the verdict rule included.
    if let Some(instructions) = operator_prompt.map(str::trim_end).filter(|text| !text.is_empty()) {
        task.push_str(
            "\n## Instructions from your operator\n\n\
             These come from the operator's `prompt_file`. They add to the task above and do not \
             lift any of it: you can still write only where it says, you still read the stalled \
             session without acting on it, and you still end with exactly one \
             `ah agent silence-verdict`.\n\n",
        );
        task.push_str(instructions);
        task.push('\n');
    }
    task
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> InvestigatorSettings {
        InvestigatorSettings::default()
    }

    /// No shape of settings produces a launch that disables the sandbox or
    /// bypasses the agent's own permission prompts.
    ///
    /// This is the first of the three places the read-only boundary is
    /// enforced, and the only one that is a property of the launch rather
    /// than of an endpoint: an unsandboxed investigator would hold the
    /// user's own authority, and no endpoint could refuse it
    /// (`ah_core::recorder_control`, threat model).
    #[test]
    #[serial_test::parallel(env)]
    fn an_investigator_is_never_launched_unsandboxed() {
        let shapes = [
            InvestigatorSettings::default(),
            InvestigatorSettings {
                agent: "codex".into(),
                model: "gpt-5".into(),
                issue_repository: "/srv/agent-harbor".into(),
                ..InvestigatorSettings::default()
            },
            // Hostile settings: a configuration layer that tried to smuggle
            // a flag through a value is still only a value.
            InvestigatorSettings {
                agent: "claude --no-sandbox".into(),
                model: "--dangerously-skip-permissions".into(),
                issue_repository: "--no-sandbox".into(),
                ..InvestigatorSettings::default()
            },
        ];
        for shape in shapes {
            let argv = investigator_argv(
                Path::new("/usr/bin/ah"),
                &shape,
                Path::new("/run/investigations/ses/inc"),
                "find out why",
            );
            for forbidden in FORBIDDEN_INVESTIGATOR_FLAGS {
                assert!(
                    !argv
                        .iter()
                        .any(|arg| arg == forbidden || arg.starts_with(&format!("{forbidden}="))),
                    "{forbidden} must be unreachable, got {argv:?}"
                );
            }
            assert!(
                argv.windows(2).any(|pair| pair[0] == "--sandbox-mode" && pair[1] == "static"),
                "the mount tree must be sealed read-only, got {argv:?}"
            );
            // Every configured value is one argv element, or none. Each
            // value has its own rule, and the assertion is driven by the
            // production predicate rather than by a copy of it: the agent
            // must be on the closed list
            // ([`INVESTIGATOR_AGENTS`] — so `"claude --no-sandbox"` is not
            // an agent even though it does not *look* like a flag), the
            // model must not be shaped like an option, and the issue
            // repository must resolve to an absolute path.
            assert!(
                INVESTIGATOR_AGENTS.contains(&argv[1].as_str()),
                "the subcommand must be one of the sandbox-by-default launchers, got {:?}",
                argv[1]
            );
            assert_eq!(
                argv[1],
                investigator_agent(&shape),
                "and it is the one the allowlist resolves"
            );
            assert_eq!(
                argv.iter().filter(|arg| *arg == "--model").count(),
                usize::from(plain_value(&shape.model).is_some()),
                "a model shaped like an option is not passed"
            );
            assert_eq!(
                argv.iter().filter(|arg| *arg == "--mount-rw").count(),
                1 + usize::from(issue_repository_mount(&shape).is_some()),
                "an issue repository shaped like an option opens no writable path"
            );
        }
    }

    /// The writable carve-outs are exactly the scratch directory and, when
    /// configured, the issue repository — never the stalled workspace.
    #[test]
    #[serial_test::parallel(env)]
    fn the_writable_set_is_the_scratch_and_the_issue_repository() {
        let scratch = Path::new("/run/investigations/ses/inc");
        let without = investigator_argv(Path::new("/usr/bin/ah"), &settings(), scratch, "task");
        let writable = |argv: &[String]| -> Vec<String> {
            argv.windows(2)
                .filter(|pair| pair[0] == "--mount-rw")
                .map(|pair| pair[1].clone())
                .collect()
        };
        assert_eq!(
            writable(&without),
            vec![scratch.to_string_lossy().into_owned()],
            "with no issue repository the scratch directory is the only writable path"
        );

        let with = investigator_argv(
            Path::new("/usr/bin/ah"),
            &InvestigatorSettings {
                issue_repository: "/srv/agent-harbor".into(),
                ..settings()
            },
            scratch,
            "task",
        );
        assert_eq!(
            writable(&with),
            vec![
                scratch.to_string_lossy().into_owned(),
                "/srv/agent-harbor".to_string()
            ],
            "and with one, the two of them and nothing else"
        );
    }

    /// The agent name is an allowlist, not whatever the configuration says.
    ///
    /// `settings.agent` becomes `argv[1]`, the `ah` subcommand. clap already
    /// refuses a name that is not a subcommand, so this is defence in depth
    /// — but `ah agent start` *is* a subcommand, and it is the one launcher
    /// whose sandbox default is off, so "clap would reject it" is not the
    /// same as "it cannot be chosen".
    #[test]
    #[serial_test::parallel(env)]
    fn the_investigating_agent_comes_from_a_closed_list() {
        let subcommand = |agent: &str| {
            investigator_argv(
                Path::new("/usr/bin/ah"),
                &InvestigatorSettings {
                    agent: agent.into(),
                    ..settings()
                },
                Path::new("/run/inv"),
                "task",
            )[1]
            .clone()
        };
        let default = InvestigatorSettings::default().agent;
        for allowed in INVESTIGATOR_AGENTS {
            assert_eq!(&subcommand(allowed), allowed, "{allowed} is a launcher");
        }
        for refused in [
            // The sandbox-off launcher, and the reason the list exists.
            "agent",
            "agent start",
            // Anything else a configuration could name.
            "lint",
            "task",
            "../../bin/sh",
            "",
        ] {
            assert_eq!(
                subcommand(refused),
                default,
                "{refused:?} is not a launcher, so the spec's default is used"
            );
        }
    }

    /// The issue repository is tilde-expanded and must be absolute.
    ///
    /// `specs/Configuration.md` prints `issue_repository =
    /// "~/ah/dev/agent-harbor"`. Unexpanded, that is a *relative* path: the
    /// `--mount-rw` carve-out would point at nothing while the task told the
    /// agent to file into `~/...`, which its own shell does expand — into a
    /// path the static sandbox left read-only. A `novel` verdict would then
    /// file nothing and say nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn the_issue_repository_is_expanded_and_must_be_absolute() {
        let writable = |repository: &str| -> Vec<String> {
            let settings = InvestigatorSettings {
                issue_repository: repository.into(),
                ..settings()
            };
            investigator_argv(
                Path::new("/usr/bin/ah"),
                &settings,
                Path::new("/run/inv"),
                "task",
            )
            .windows(2)
            .filter(|pair| pair[0] == "--mount-rw")
            .map(|pair| pair[1].clone())
            .skip(1) // the scratch directory
            .collect()
        };
        let home = shellexpand::tilde("~").into_owned();
        assert_eq!(
            writable("~/ah/dev/agent-harbor"),
            vec![format!("{home}/ah/dev/agent-harbor")],
            "the `~` spelling the spec prints is expanded before it becomes a carve-out"
        );
        assert_eq!(
            writable("/srv/agent-harbor"),
            vec!["/srv/agent-harbor".to_string()],
            "an absolute path is passed through"
        );
        for relative in ["issues", "./issues", "../elsewhere"] {
            assert!(
                writable(relative).is_empty(),
                "{relative:?} is not absolute, so it is not opened for writing"
            );
        }
        // And the task agrees with the carve-out: telling the agent to file
        // into a path the sandbox did not open is worse than telling it to
        // file nothing.
        let task = investigation_prompt(
            &InvestigationBrief::default(),
            &InvestigatorSettings {
                issue_repository: "~/ah/dev/agent-harbor".into(),
                ..settings()
            },
            None,
        );
        assert!(
            task.contains(&format!("`{home}/ah/dev/agent-harbor`")),
            "the task names the expanded repository, not the `~` spelling: {task}"
        );
        let no_repository = investigation_prompt(
            &InvestigationBrief::default(),
            &InvestigatorSettings {
                issue_repository: "issues".into(),
                ..settings()
            },
            None,
        );
        assert!(
            no_repository.contains("No issue repository is configured"),
            "a repository that is not opened for writing is not one the task names: \
             {no_repository}"
        );
    }

    /// The task is passed after a `--` end-of-options separator.
    ///
    /// It is the one argument whose content this process does not choose: it
    /// carries paths, and a future brief could carry a value that starts
    /// with `-`. With the separator there is nothing for clap to read as a
    /// flag.
    #[test]
    #[serial_test::parallel(env)]
    fn the_task_is_passed_after_an_end_of_options_separator() {
        let argv = investigator_argv(
            Path::new("/usr/bin/ah"),
            &settings(),
            Path::new("/run/inv"),
            "task",
        );
        assert_eq!(
            argv.iter().rev().take(2).cloned().collect::<Vec<_>>(),
            vec!["task".to_string(), "--".to_string()],
            "the last two arguments are the separator and the task: {argv:?}"
        );
        assert_eq!(
            argv.iter().filter(|arg| arg.as_str() == "--").count(),
            1,
            "exactly one separator, and it is the last flag"
        );
    }

    /// Every agent-chosen string in a verdict is bounded, not only shaped.
    ///
    /// `issue` and `session` are written by the investigating agent (it owns
    /// the scratch directory and can write `verdict.json` itself) and are
    /// recorded in the AHR and published over REST and SSE on a channel
    /// labelled substrate-trusted. A charset check with no length bound, or
    /// a per-element vocabulary check with no cardinality bound, is not a
    /// bound.
    #[test]
    #[serial_test::parallel(env)]
    fn the_agent_chosen_fields_are_bounded_and_not_merely_shaped() {
        // The issue file name: the shape was already closed, the length was
        // not.
        let long_slug = "a-".repeat(MAX_ISSUE_FILE_NAME) + "b";
        assert!(
            !is_issue_file_name(&format!("2026-10-30-{long_slug}.org")),
            "a slug of unbounded length satisfies the charset and must still be refused"
        );
        assert!(
            is_issue_file_name("2026-10-30-a-session-halts-at-an-uncatalogued-screen.org"),
            "a real issue file name is well inside the bound"
        );

        // The session id: `is_safe_session_id` answers "is this one path
        // component", which accepts all of these.
        for hostile in [
            "ses with spaces",
            "ses\nnext-line",
            "ses\r",
            "ses\u{1b}[2J",
            "SES-UPPER",
            "ses-日本語",
            &"s".repeat(MAX_INVESTIGATION_SESSION_ID + 1),
        ] {
            assert!(
                !is_investigation_session_id(hostile),
                "{hostile:?} must not be recorded as a session id"
            );
        }
        assert!(
            is_investigation_session_id("ses-01hq_9z-abc"),
            "a session id this build mints is accepted"
        );
        let refused = VerdictReport {
            verdict: ah_rest_api_contract::INVESTIGATION_VERDICT_NOT_A_STALL.to_string(),
            session: Some("ses\u{1b}[2J".to_string()),
            ..VerdictReport::default()
        }
        .validate()
        .expect_err("a session id carrying a control sequence is refused");
        assert!(
            matches!(refused, VerdictError::Vocabulary(_)),
            "and refused as a vocabulary violation: {refused:?}"
        );

        // `missing_evidence`: each element is vocabulary-checked, so the
        // bound that was missing is cardinality.
        let flooded = VerdictReport {
            verdict: INVESTIGATION_VERDICT_INCONCLUSIVE.to_string(),
            missing_evidence: vec![
                INVESTIGATION_MISSING_EVIDENCE[0].to_string();
                MAX_MISSING_EVIDENCE * 1000
            ],
            ..VerdictReport::default()
        }
        .validate()
        .expect("repeats of one valid value are deduplicated, not refused");
        assert_eq!(
            flooded.missing_evidence, INVESTIGATION_MISSING_EVIDENCE[0],
            "a repeated value carries nothing, so it is recorded once"
        );
        // The whole vocabulary fits; one more distinct value cannot exist,
        // so an over-cardinality report is one carrying a value outside it —
        // which is refused for that reason first. The cap therefore binds
        // only after dedup, which is exactly where unbounded growth was.
        let whole_vocabulary = VerdictReport {
            verdict: INVESTIGATION_VERDICT_INCONCLUSIVE.to_string(),
            missing_evidence: INVESTIGATION_MISSING_EVIDENCE
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            ..VerdictReport::default()
        }
        .validate()
        .expect("the whole closed vocabulary is within the cap");
        assert_eq!(
            whole_vocabulary.missing_evidence.split(',').count(),
            MAX_MISSING_EVIDENCE
        );
    }

    /// The verdict file is bounded before it is parsed, and the
    /// missing-evidence pass cannot be made to run long.
    ///
    /// Both bounds are about the same thing: this file belongs to the agent
    /// (the scratch directory is its cwd and its only writable mount) and
    /// the reader is a task inside the *stalled production session's*
    /// recorder. A runaway agent reaches these as easily as a hostile one.
    #[test]
    #[serial_test::parallel(env)]
    fn the_verdict_file_is_bounded_before_it_is_parsed() {
        let scratch = tempfile::tempdir().expect("scratch");
        let verdict = scratch.path().join(VERDICT_FILE_NAME);

        // One byte over the cap is refused, and refused as malformed rather
        // than read: the padding below is inside a JSON string, so a reader
        // that parsed first would do the work before noticing the size.
        let padding = "x".repeat(MAX_VERDICT_BYTES);
        std::fs::write(
            &verdict,
            format!("{{\"verdict\":\"not_a_stall\",\"issue\":\"{padding}\"}}"),
        )
        .expect("write an oversized verdict");
        match read_verdict(scratch.path()) {
            Err(VerdictError::Malformed(reason)) => assert!(
                reason.contains("larger than"),
                "the refusal must name the size, got {reason:?}"
            ),
            other => panic!("an oversized verdict must be refused on size, got {other:?}"),
        }

        // A verdict at the cap is still read: the bound is a bound, not an
        // off-by-one that refuses the legitimate case.
        let head = "{\"verdict\":\"not_a_stall\",\"session\":\"";
        let tail = "\"}";
        let fill = MAX_VERDICT_BYTES - head.len() - tail.len();
        std::fs::write(&verdict, format!("{head}{}{tail}", "a".repeat(fill)))
            .expect("write a verdict exactly at the cap");
        assert_eq!(
            std::fs::metadata(&verdict).expect("stat").len() as usize,
            MAX_VERDICT_BYTES
        );
        // It is refused for its *session id*, not its size — which is the
        // proof that the size check let it through to validation.
        match read_verdict(scratch.path()) {
            Err(VerdictError::Vocabulary(reason)) => assert!(
                reason.contains("is not a session id"),
                "a verdict at the cap must reach validation, got {reason:?}"
            ),
            other => panic!("a verdict at the cap must be parsed, got {other:?}"),
        }

        // The missing-evidence pass refuses the first value outside the
        // vocabulary, so a long array cannot make the deduplicating scan
        // run: no element reaches it.
        let refused = VerdictReport {
            verdict: INVESTIGATION_VERDICT_INCONCLUSIVE.to_string(),
            missing_evidence: vec!["the vibes".to_string(); 10_000],
            ..VerdictReport::default()
        }
        .validate()
        .expect_err("a value outside the vocabulary is refused");
        assert!(
            refused.to_string().contains("is not one of"),
            "and refused on the vocabulary, before any deduplication: {refused}"
        );
    }

    /// Evidence named by a verdict that is not `inconclusive` is a
    /// contradiction, and the vocabulary is checked first.
    #[test]
    #[serial_test::parallel(env)]
    fn only_an_inconclusive_verdict_names_missing_evidence() {
        let refused = VerdictReport {
            verdict: ah_rest_api_contract::INVESTIGATION_VERDICT_NOT_A_STALL.to_string(),
            missing_evidence: vec![INVESTIGATION_MISSING_EVIDENCE[0].to_string()],
            ..VerdictReport::default()
        }
        .validate()
        .expect_err("a non-inconclusive verdict names no missing evidence");
        assert!(
            refused.to_string().contains("only an `inconclusive` verdict"),
            "got {refused}"
        );
    }

    /// `max_concurrent` and `cooldown` are enforced per stalled session, and
    /// a refusal takes no slot.
    #[test]
    #[serial_test::parallel(env)]
    fn the_budget_caps_concurrency_and_holds_a_cooldown() {
        let mut budget = SilenceInvestigations::new(InvestigatorSettings {
            max_concurrent: 1,
            cooldown: Duration::from_secs(600),
            ..settings()
        });
        let start = Instant::now();
        budget.admit(start).expect("the first investigation starts");
        assert_eq!(budget.running(), 1);

        // At the cap: refused, and the refusal does not take the slot it
        // was denied.
        assert_eq!(
            budget.admit(start + Duration::from_secs(1)),
            Err(NotInvestigated::AlreadyRunning { running: 1 })
        );
        assert_eq!(budget.running(), 1);

        budget.finished();
        assert_eq!(budget.running(), 0);

        // Free again, but inside the cooldown.
        match budget.admit(start + Duration::from_secs(60)) {
            Err(NotInvestigated::Cooling { remaining }) => {
                assert_eq!(remaining, Duration::from_secs(540));
            }
            other => panic!("expected a cooldown refusal, got {other:?}"),
        }
        assert_eq!(budget.running(), 0, "a cooling refusal takes no slot");

        // Past it.
        budget
            .admit(start + Duration::from_secs(601))
            .expect("the cooldown has elapsed");
        assert_eq!(budget.running(), 1);
    }

    /// `max_concurrent = 0` disables investigation rather than admitting
    /// one: a cap of none is a cap.
    #[test]
    #[serial_test::parallel(env)]
    fn a_zero_concurrency_cap_admits_nothing() {
        let mut budget = SilenceInvestigations::new(InvestigatorSettings {
            max_concurrent: 0,
            ..settings()
        });
        assert_eq!(
            budget.admit(Instant::now()),
            Err(NotInvestigated::AlreadyRunning { running: 0 })
        );
    }

    /// Every verdict shape the spec names validates, and the detector is
    /// read from the catalogue rather than from the investigator.
    #[test]
    #[serial_test::parallel(env)]
    fn the_four_verdicts_validate_and_carry_the_catalogue_s_detector() {
        let known = VerdictReport {
            verdict: "known".into(),
            mechanism: Some("prompt.password".into()),
            missing_evidence: Vec::new(),
            issue: None,
            session: None,
        }
        .validate()
        .expect("a catalogued mechanism");
        assert_eq!(known.mechanism, "prompt.password");
        assert_eq!(
            known.detector,
            ah_hang_diag::halt_mechanisms::mechanism("prompt.password")
                .expect("catalogued")
                .detector
        );

        for verdict in ["novel", "not_a_stall"] {
            let validated = VerdictReport {
                verdict: verdict.into(),
                mechanism: None,
                missing_evidence: Vec::new(),
                issue: None,
                session: None,
            }
            .validate()
            .unwrap_or_else(|error| panic!("{verdict} must validate: {error}"));
            assert_eq!(validated.verdict, verdict);
            assert!(validated.mechanism.is_empty() && validated.detector.is_empty());
        }

        let inconclusive = VerdictReport {
            verdict: "inconclusive".into(),
            mechanism: None,
            missing_evidence: vec!["screen".into(), "llm_traffic".into()],
            issue: None,
            session: None,
        }
        .validate()
        .expect("a closed missing-evidence vocabulary");
        assert_eq!(inconclusive.missing_evidence, "screen,llm_traffic");
    }

    /// A verdict cannot invent its own vocabulary, and the `silence.*`
    /// mistake is named rather than reported as an unknown id.
    #[test]
    #[serial_test::parallel(env)]
    fn a_verdict_outside_the_vocabulary_is_refused() {
        let refused =
            |report: VerdictReport| report.validate().expect_err("must be refused").to_string();
        assert!(
            refused(VerdictReport {
                verdict: "probably_fine".into(),
                mechanism: None,
                missing_evidence: Vec::new(),
                issue: None,
                session: None,
            })
            .contains("is not one of")
        );

        assert!(
            refused(VerdictReport {
                verdict: "known".into(),
                mechanism: Some("silence.turn_ended".into()),
                missing_evidence: Vec::new(),
                issue: None,
                session: None,
            })
            .contains("a silence class is what the detector saw"),
            "the silence-class mistake must be named"
        );

        assert!(
            refused(VerdictReport {
                verdict: "known".into(),
                mechanism: Some("prompt.invented".into()),
                missing_evidence: Vec::new(),
                issue: None,
                session: None,
            })
            .contains("specs/Halt-Mechanisms.md")
        );

        // A mechanism on a verdict that names none is a contradiction, not
        // a harmless extra.
        assert!(
            refused(VerdictReport {
                verdict: "novel".into(),
                mechanism: Some("prompt.password".into()),
                missing_evidence: Vec::new(),
                issue: None,
                session: None,
            })
            .contains("names no mechanism")
        );

        assert!(
            refused(VerdictReport {
                verdict: "inconclusive".into(),
                mechanism: None,
                missing_evidence: vec!["the vibes".into()],
                issue: None,
                session: None,
            })
            .contains("is not one of")
        );

        assert!(
            refused(VerdictReport {
                verdict: "known".into(),
                mechanism: Some("prompt.password".into()),
                missing_evidence: Vec::new(),
                issue: Some("../../etc/passwd".into()),
                session: None,
            })
            .contains("issue file name")
        );
    }

    /// The issue name check accepts the shape `ah-lib/specs/Issue-Files.md`
    /// fixes and nothing that could be a path or prose.
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_bare_issue_file_name_is_accepted() {
        for good in [
            "2026-10-30-a-session-halts-at-a-password-prompt.org",
            "2026-01-01-x.org",
        ] {
            assert!(is_issue_file_name(good), "{good} must be accepted");
        }
        for bad in [
            "",
            "2026-10-30.org",
            "2026-10-30-.org",
            "2026-10-30-a--b.org",
            "2026-10-30-a-b.md",
            "issues/2026-10-30-a-b.org",
            "../2026-10-30-a-b.org",
            "2026-10-30-A-B.org",
            "2026-1-30-a-b.org",
            "2026-10-30-a b.org",
            // A multi-byte character at the byte the date ends on: refused
            // rather than panicking on a char boundary.
            "2026-10-3é-a-b.org",
        ] {
            assert!(!is_issue_file_name(bad), "{bad:?} must be refused");
        }
    }

    /// An unknown key is a verdict written against another contract.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unknown_verdict_key_is_refused() {
        let error =
            serde_json::from_str::<VerdictReport>(r#"{"verdict":"novel","confidence":"high"}"#)
                .expect_err("deny_unknown_fields");
        assert!(error.to_string().contains("confidence"));
    }

    /// A missing verdict file reads as missing, not as an error the caller
    /// has to tell from a malformed one: it is what a budget overrun looks
    /// like, and the recorder turns it into `inconclusive`.
    #[test]
    #[serial_test::parallel(env)]
    fn an_absent_verdict_file_is_missing_rather_than_malformed() {
        let scratch = tempfile::tempdir().expect("tempdir");
        assert_eq!(read_verdict(scratch.path()), Err(VerdictError::Missing));

        std::fs::write(scratch.path().join(VERDICT_FILE_NAME), "{oh no")
            .expect("write a broken verdict");
        assert!(matches!(
            read_verdict(scratch.path()),
            Err(VerdictError::Malformed(_))
        ));
    }

    /// The task tells the investigation how to see the screen and refuses
    /// it the steering it must not attempt.
    #[test]
    #[serial_test::parallel(env)]
    fn the_task_names_the_evidence_and_the_boundary() {
        let brief = InvestigationBrief {
            session_id: "ses-stalled".into(),
            incident_id: "inc-1".into(),
            class: "awaiting_tool".into(),
            detail: "POST responses -> 200".into(),
            silent: Duration::from_secs(900),
            ahr_path: Some(PathBuf::from("/rec/ses-stalled/recording.ahr")),
            evidence_dir: Some(PathBuf::from("/work/.ah/diagnostics")),
            workspace: Some(PathBuf::from("/work")),
            ..InvestigationBrief::default()
        };
        let prompt = investigation_prompt(&brief, &settings(), None);
        // The operator's decision: the screen is rendered from the
        // recording, not asked of the live session.
        assert!(prompt.contains("ah agent replay /rec/ses-stalled/recording.ahr --fast"));
        assert!(!prompt.contains("pty-snapshot"));
        assert!(prompt.contains("--print-llm-traffic"));
        assert!(prompt.contains("ah agent evidence show"));
        assert!(prompt.contains("specs/Halt-Mechanisms.md"));
        assert!(prompt.contains("Do not type into the stalled session"));
        assert!(prompt.contains("ah agent silence-verdict --verdict known"));
        // No issue repository configured: it must say so rather than let
        // the investigation choose one.
        assert!(prompt.contains("No issue repository is configured"));

        let filing = investigation_prompt(
            &brief,
            &InvestigatorSettings {
                issue_repository: "/srv/agent-harbor".into(),
                ..settings()
            },
            None,
        );
        assert!(filing.contains("file a bug report in `/srv/agent-harbor`"));
        assert!(filing.contains("append this occurrence to it"));
        assert!(filing.contains("ah lint issues/"));
    }

    /// HD-AREQ9: `prompt_file` is read by one reader with one set of rules,
    /// and every refusal names the key, so the operator who set it can find
    /// it.
    #[test]
    #[serial_test::serial(env)]
    fn an_operator_prompt_file_is_read_or_refused_naming_the_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let with = |prompt_file: &str| InvestigatorSettings {
            prompt_file: prompt_file.into(),
            ..settings()
        };
        let write = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).expect("write prompt file");
            path.display().to_string()
        };

        // The negative control: no file configured is no instructions, not
        // an error.
        assert_eq!(read_operator_prompt(&settings()), Ok(None));
        assert_eq!(read_operator_prompt(&with("   ")), Ok(None));

        // The readable case returns the text exactly.
        let text = "File halts in ~/ah/dev/agent-harbor/issues.\nPush to `agents`.\n";
        let good = write("investigator.md", text.as_bytes());
        assert_eq!(
            read_operator_prompt(&with(&good)),
            Ok(Some(text.to_string()))
        );
        // At exactly the bound it is still read.
        let at_bound = write("at-bound.md", &vec![b'x'; OPERATOR_PROMPT_MAX_BYTES]);
        assert!(read_operator_prompt(&with(&at_bound)).is_ok_and(|text| text.is_some()));

        // `~` is expanded, as `issue_repository`'s is.
        let home = tempfile::tempdir().expect("home");
        std::fs::write(home.path().join("investigator.md"), "from home\n").expect("write");
        let saved_home = std::env::var_os("HOME");
        // SAFETY: the test is serialised on the environment.
        unsafe { std::env::set_var("HOME", home.path()) };
        let tilde = read_operator_prompt(&with("~/investigator.md"));
        // SAFETY: as above.
        unsafe {
            match &saved_home {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
        }
        assert_eq!(tilde, Ok(Some("from home\n".to_string())));

        // Every refusal names the key and says what is wrong.
        let refused = |prompt_file: &str, why: &str| {
            let reason = read_operator_prompt(&with(prompt_file))
                .expect_err(&format!("{prompt_file:?} must be refused ({why})"));
            assert!(
                reason.contains("prompt_file"),
                "{why}: the reason names the key: {reason}"
            );
            assert!(reason.contains(why), "{why}: {reason}");
        };
        refused("investigator.md", "not an absolute path");
        refused(
            &dir.path().join("missing.md").display().to_string(),
            "cannot be read",
        );
        refused(&dir.path().display().to_string(), "not a regular file");
        refused(&write("latin1.md", b"caf\xe9\n"), "not UTF-8");
        refused(&write("nul.md", b"rule\0\n"), "NUL byte");
        refused(&write("blank.md", b" \n\t\n"), "is empty");
        refused(
            &write("large.md", &vec![b'x'; OPERATOR_PROMPT_MAX_BYTES + 1]),
            "larger than 32 KiB",
        );
    }

    /// HD-AREQ9: the operator's instructions follow the task Agent Harbor
    /// writes; they never replace it, and never come before it.
    #[test]
    #[serial_test::parallel(env)]
    fn the_operator_prompt_follows_the_task_and_does_not_replace_it() {
        let brief = InvestigationBrief {
            session_id: "ses-stalled".into(),
            incident_id: "inc-1".into(),
            class: "awaiting_tool".into(),
            ahr_path: Some(PathBuf::from("/rec/ses-stalled/recording.ahr")),
            ..InvestigationBrief::default()
        };
        let filing = InvestigatorSettings {
            issue_repository: "/srv/agent-harbor".into(),
            ..settings()
        };
        let operator = "FLEET-RULE: sync issues/ to origin/agents before searching.";
        let task = investigation_prompt(&brief, &filing, Some(operator));

        // Everything Agent Harbor's own task carries is still there.
        for needle in [
            "ah agent replay /rec/ses-stalled/recording.ahr --fast",
            "Do not type into the stalled session",
            "ah agent silence-verdict --verdict known",
            "file a bug report in `/srv/agent-harbor`",
        ] {
            assert!(task.contains(needle), "{needle:?} is missing: {task}");
        }
        assert_eq!(
            task.matches(operator).count(),
            1,
            "the operator's text, once: {task}"
        );
        let heading = task
            .find("## Instructions from your operator")
            .expect("the operator's text is introduced by its heading");
        let text = task.find(operator).expect("the operator's text");
        let verdict = task.find("ah agent silence-verdict --verdict known").expect("verdict");
        let filing_rule = task.find("file a bug report in").expect("filing rule");
        assert!(
            verdict < heading && filing_rule < heading && heading < text,
            "the operator's instructions come after the verdict and filing rules: {task}"
        );
        assert!(
            task[heading..].contains("do not lift"),
            "the heading says they lift none of the task: {task}"
        );

        // The negative control: no instructions, no heading.
        let plain = investigation_prompt(&brief, &filing, None);
        assert!(
            !plain.contains("Instructions from your operator"),
            "{plain}"
        );
    }

    /// HD-AREQ9: the recorder's task reads the prompt file for each
    /// investigation, so an edit reaches a running session and a file that
    /// has since gone starts no investigation.
    #[test]
    #[serial_test::parallel(env)]
    fn the_recorder_s_task_reads_the_prompt_file_each_time() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("investigator.md");
        let settings = InvestigatorSettings {
            prompt_file: path.display().to_string(),
            ..settings()
        };
        let brief = InvestigationBrief::default();

        std::fs::write(&path, "FIRST-RULE\n").expect("write");
        let first = investigation_task(&brief, &settings).expect("a readable file");
        assert!(first.contains("FIRST-RULE"), "{first}");

        std::fs::write(&path, "SECOND-RULE\n").expect("rewrite");
        let second = investigation_task(&brief, &settings).expect("a readable file");
        assert!(
            second.contains("SECOND-RULE") && !second.contains("FIRST-RULE"),
            "the edited file is what the next investigation is told: {second}"
        );

        std::fs::remove_file(&path).expect("remove");
        let gone = investigation_task(&brief, &settings).expect_err("a missing file");
        assert!(gone.contains("prompt_file"), "{gone}");

        // The negative control: no file configured, a task all the same.
        assert!(investigation_task(&brief, &InvestigatorSettings::default()).is_ok());
    }

    /// A session with no recording is told so, rather than given a path
    /// that is not there.
    #[test]
    #[serial_test::parallel(env)]
    fn a_session_without_a_recording_is_told_what_is_missing() {
        let prompt = investigation_prompt(
            &InvestigationBrief {
                session_id: "ses".into(),
                incident_id: "inc".into(),
                class: "turn_ended".into(),
                ..InvestigationBrief::default()
            },
            &settings(),
            None,
        );
        assert!(prompt.contains("--missing ahr"));
    }

    /// A scratch directory is only ever one level per session and incident,
    /// and an id that is not a path component gets none.
    #[test]
    #[serial_test::serial(env)]
    fn a_hostile_id_resolves_no_scratch_directory() {
        let home = tempfile::tempdir().expect("tempdir");
        // SAFETY: the test is serialised on the environment.
        unsafe { std::env::set_var("AH_HOME", home.path()) };
        let good = investigation_scratch_dir("ses-1", "inc-1").expect("a run dir");
        assert!(good.starts_with(home.path()));
        assert!(good.ends_with("investigations/ses-1/inc-1"));
        for (session, incident) in [
            ("..", "inc"),
            ("ses", ".."),
            ("a/b", "inc"),
            ("ses", "a/b"),
            ("", "inc"),
            ("ses", ""),
        ] {
            assert_eq!(
                investigation_scratch_dir(session, incident),
                None,
                "{session:?}/{incident:?} must resolve nothing"
            );
        }
        // SAFETY: as above.
        unsafe { std::env::remove_var("AH_HOME") };
    }
}
