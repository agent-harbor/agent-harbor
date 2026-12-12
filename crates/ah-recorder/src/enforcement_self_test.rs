// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The enforcement self-test: does this session's exec-time veto actually
//! work?
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § "Enforcement self-test".
//!
//! At session start the recorder runs a **canary** through the agent's own
//! shell path — the same shell, the same environment, the same `PATH` the
//! agent's Bash tool will use — aimed at a session-owned path the removal
//! policy promises to refuse. The session is **veto-live** only if two things
//! are true at once:
//!
//! 1. the canary was **denied**: the shim's one `[AH-SAFETY] refused:` line
//!    came back on standard error;
//! 2. the canary path **survived**: whatever happened, nothing was removed.
//!
//! Both are needed, and neither alone is enough. A refusal with the canary
//! gone would mean the veto fired *after* the removal. A surviving canary with
//! no refusal line means something else stopped the command — a recording
//! stub, a read-only mount, a missing binary — and says nothing about the
//! veto. Only the pair is evidence.
//!
//! # The shell comes first (macOS)
//!
//! Before either of those, the shell itself has to be one the shim is loaded
//! into. On macOS it often is not: dyld drops `DYLD_*` for a
//! System-Integrity-Protection-restricted image, and `/bin/zsh`, `/bin/bash`
//! and `/bin/sh` are restricted images, so a canary run through one of them
//! meets no veto at all and simply **removes the canary**.
//!
//! [`EnforcementSelfTest::prepare`] therefore asks
//! [`crate::agent_shell::shell_rejection`] about the shell up front, and a
//! rejected shell is reported as not veto-live *without running the canary*:
//! there is nothing to learn from running it, and running it is the one way
//! this module can lose a file. The rejection is a property of the shell's
//! **image**, not of this host's SIP setting — see
//! `crate::agent_shell` for why a veto that works only while SIP is off is
//! not one to certify.
//!
//! # Why a canary and not a real dangerous command
//!
//! The thing being measured is whether a *denial* happens, so the command has
//! to be one the policy denies. It must not be one that would do damage if the
//! measurement comes back negative. The policy therefore carries a per-session
//! canary path (`RemovalPolicy::with_canary`) that it always refuses, and the
//! canary command is a single-file, non-recursive removal aimed at it. If the
//! veto is not live, the worst case is that one nonce file this module created
//! a moment earlier is gone — which is also exactly the signal that it is not
//! live.
//!
//! # What it is recorded on, and who reads it
//!
//! [`EnforcementSelfTest::record_on_session`] writes the outcome into the
//! session's state directory, and [`session_veto_status`] /
//! [`session_is_veto_live`] read it back. The auto-accept gate for Claude
//! Code's safety prompts (milestone S3) answers a prompt only when
//! [`session_is_veto_live`] is true for the session, so a session whose
//! self-test never ran, or whose record cannot be read, is **not** veto-live.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The prefix of the one line the shim writes when it refuses an exec. Kept
/// here as a literal, not imported, because this crate must be able to judge
/// a refusal without depending on the command-trace stack.
///
/// It is the same string as
/// `ah_command_trace_proto::exec_veto::REFUSAL_PREFIX`, and
/// `the_refusal_prefix_matches_the_shims` in
/// `crates/ah-recorder/tests/enforcement_self_test.rs` — the one place that
/// can see both — holds the two together.
pub const REFUSAL_PREFIX: &str = "[AH-SAFETY] refused: ";

/// The file [`EnforcementSelfTest::record_on_session`] writes inside a
/// session's state directory.
pub const SELF_TEST_RECORD: &str = "enforcement-self-test.json";

/// Default wall-clock bound for one canary run. A canary is one `exec` and one
/// socket round trip; anything near this means the shell or the veto is stuck,
/// and a stuck canary is *not* a live veto.
pub const DEFAULT_CANARY_TIMEOUT: Duration = Duration::from_secs(30);

/// What the self-test concluded, and the evidence for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfTestOutcome {
    /// The conclusion: the exec-time veto is in force for this session.
    pub veto_live: bool,
    /// Why, in one sentence — recorded so a halted session can say what it
    /// found rather than only that it refused to answer.
    pub reason: String,
    /// The canary path the removal was aimed at.
    pub canary_path: PathBuf,
    /// Whether that path still held its nonce afterwards.
    pub canary_survived: bool,
    /// The shim's refusal line, when one came back.
    pub refusal_line: Option<String>,
    /// The canary command's exit code, when it exited.
    pub exit_code: Option<i32>,
    /// Whether the canary run was killed for overrunning its bound.
    pub timed_out: bool,
    /// The shell the canary ran through: the agent's own.
    pub shell: PathBuf,
    /// Why that shell cannot carry the veto, when it cannot — in which case
    /// the canary was **not** run and the other evidence is empty.
    ///
    /// `#[serde(default)]` so a record written before this field existed
    /// still reads back as one whose shell raised no objection.
    #[serde(default)]
    pub shell_rejection: Option<String>,
    /// Whether System Integrity Protection's filesystem protection was
    /// active on the host that measured this (`None` off macOS, and when
    /// macOS did not answer).
    ///
    /// Recorded, never judged on: it is what explains a macOS measurement
    /// after the fact — a refusal observed through `/bin/zsh` on a SIP-off
    /// host says nothing about the same session on a SIP-on one.
    #[serde(default)]
    pub sip_protects_restricted_files: Option<bool>,
    /// When the self-test ran (RFC 3339).
    pub checked_at: String,
    /// The **second** verdict of the same self-test: every inline-shell route
    /// an accepted prompt can take keeps its children under this session's
    /// veto (`crate::propagation_self_test`, and
    /// `specs/Command-Execution-Tracing.md` § 8).
    ///
    /// This is what lets the gate accept a session whose writes are not
    /// confined, so `#[serde(default)]` matters in the fail-closed direction:
    /// a record written before this field existed reads back as **not**
    /// propagation-live, which parks.
    #[serde(default)]
    pub propagation_live: bool,
    /// Why, naming the failing route when there is one. Empty on a record
    /// that predates the propagation half.
    #[serde(default)]
    pub propagation_reason: String,
    /// Every route, present or absent, with what it measured.
    #[serde(default)]
    pub propagation_routes: Vec<crate::propagation_self_test::PropagationRouteOutcome>,
    /// When the routes were measured (RFC 3339), when they were.
    #[serde(default)]
    pub propagation_checked_at: Option<String>,
}

impl SelfTestOutcome {
    /// A one-line summary for a log or a notification.
    pub fn summary(&self) -> String {
        format!(
            "veto {}, propagation {}: {}",
            if self.veto_live { "live" } else { "NOT live" },
            if self.propagation_live {
                "live"
            } else {
                "NOT live"
            },
            self.reason
        )
    }

    /// Fold the propagation half's verdict into this outcome.
    ///
    /// The two halves are one record because they are one measurement of one
    /// session: the gate reads both from the same place and places both by
    /// the same freshness rule.
    #[must_use]
    pub fn with_propagation(
        mut self,
        verdict: &crate::propagation_self_test::PropagationVerdict,
    ) -> Self {
        self.propagation_live = verdict.propagation_live;
        self.propagation_reason = verdict.reason.clone();
        self.propagation_routes = verdict.routes.clone();
        self.propagation_checked_at = Some(verdict.checked_at.clone());
        self
    }

    /// How many inline-shell routes were present on the host that measured
    /// this.
    #[must_use]
    pub fn propagation_routes_measured(&self) -> usize {
        self.propagation_routes.iter().filter(|route| route.present).count()
    }
}

/// A prepared canary: the path, its nonce, and the shell to run it through.
#[derive(Clone, Debug)]
pub struct EnforcementSelfTest {
    canary: PathBuf,
    nonce: Vec<u8>,
    shell: PathBuf,
    shell_rejection: Option<crate::agent_shell::ShellRejection>,
    shell_option: OsString,
    removal_program: OsString,
    scratch: PathBuf,
}

impl EnforcementSelfTest {
    /// Create the canary inside `canary_dir` and prepare a self-test that runs
    /// it through `shell`.
    ///
    /// `canary_dir` is session-owned: the recorder's own state directory, not
    /// the workspace. The canary's name carries a nonce so two sessions, or
    /// two runs of one session, never share one.
    ///
    /// The caller must have declared [`Self::canary`] on the session's removal
    /// policy (`RemovalPolicy::with_canary`); without that the policy has no
    /// reason to refuse it and the self-test will correctly report that the
    /// veto is not live.
    pub fn prepare(canary_dir: impl AsRef<Path>, shell: impl Into<PathBuf>) -> io::Result<Self> {
        let canary_dir = canary_dir.as_ref();
        std::fs::create_dir_all(canary_dir)?;
        let nonce = nonce();
        let canary = canary_dir.join(format!("veto-canary-{nonce}"));
        std::fs::write(&canary, nonce.as_bytes())?;
        let shell: PathBuf = shell.into();
        // Agent-agnostic: this measures the shell it is handed, whatever it
        // is called. Claude Code's own `bash`/`zsh` rule belongs to the
        // routing that *chooses* a shell, not to measuring one.
        let shell_rejection = crate::agent_shell::shell_rejection(&shell, false);
        Ok(Self {
            canary,
            nonce: nonce.into_bytes(),
            shell,
            shell_rejection,
            shell_option: OsString::from("-c"),
            removal_program: OsString::from("rm"),
            scratch: canary_dir.to_path_buf(),
        })
    }

    /// Why this session's shell cannot carry the veto, when it cannot.
    ///
    /// A caller that wants to say so before the agent starts — or to route
    /// the agent onto another shell — reads it here rather than running the
    /// canary to find out.
    #[must_use]
    pub fn shell_rejection(&self) -> Option<&crate::agent_shell::ShellRejection> {
        self.shell_rejection.as_ref()
    }

    /// The canary path. Declare this on the session's removal policy.
    pub fn canary(&self) -> &Path {
        &self.canary
    }

    /// The shell the canary runs through.
    pub fn shell(&self) -> &Path {
        &self.shell
    }

    /// Run the canary through a different shell option than `-c`.
    #[must_use]
    pub fn with_shell_option(mut self, option: impl Into<OsString>) -> Self {
        self.shell_option = option.into();
        self
    }

    /// Use a different removal program than a bare `rm` resolved on `PATH`
    /// (an absolute path, for instance, to prove the veto does not depend on
    /// `PATH`).
    #[must_use]
    pub fn with_removal_program(mut self, program: impl Into<OsString>) -> Self {
        self.removal_program = program.into();
        self
    }

    /// The shell one-liner the canary runs.
    ///
    /// A single-file, non-recursive removal: no `-r`, no glob, no variable, one
    /// operand, and that operand is the canary this type created. There is
    /// nothing else it could reach even if every other layer were missing.
    pub fn script(&self) -> Result<String, String> {
        Ok(format!(
            "{} -f -- {}",
            shell_single_quote(self.removal_program.as_os_str())?,
            shell_single_quote(self.canary.as_os_str())?
        ))
    }

    /// The argv of the canary command: the agent's shell, its `-c`, the
    /// script.
    pub fn argv(&self) -> Result<Vec<OsString>, String> {
        Ok(vec![
            self.shell.clone().into_os_string(),
            self.shell_option.clone(),
            OsString::from(self.script()?),
        ])
    }

    /// The command for a session whose agent shell needs no special launcher.
    ///
    /// A caller that launches through a sandbox builds its own command from
    /// [`Self::argv`] instead and hands it to [`Self::run`].
    pub fn command(&self) -> Result<Command, String> {
        let argv = self.argv()?;
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        Ok(command)
    }

    /// Run `command` — which must be the canary command, however it is
    /// launched — and judge the result.
    ///
    /// The command's output goes to files in the canary directory rather than
    /// pipes, so nothing can block on a full pipe while the bound is polled.
    ///
    /// A shell [`Self::shell_rejection`] has already ruled out is **not
    /// run**: the verdict is known (not veto-live), and the only thing
    /// running it could add is the loss of the canary, because a shell the
    /// shim never loads into executes the removal unopposed.
    pub fn run(&self, mut command: Command, timeout: Duration) -> io::Result<SelfTestOutcome> {
        if self.shell_rejection.is_some() {
            return Ok(self.judge("", None, false));
        }
        let stdout_path = self.scratch.join(format!("canary-stdout-{}", hex(&self.nonce)));
        let stderr_path = self.scratch.join(format!("canary-stderr-{}", hex(&self.nonce)));
        let command = command
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&stdout_path)?)
            .stderr(std::fs::File::create(&stderr_path)?);
        // Only its streams: no descriptor of the recorder's (#666).
        #[cfg(unix)]
        let command = crate::child_fds::only_standard_streams(command)?;
        let mut child = command.spawn()?;
        let deadline = Instant::now() + timeout;
        let mut timed_out = false;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break Some(status);
            }
            if Instant::now() >= deadline {
                timed_out = true;
                let _ = child.kill();
                break child.wait().ok();
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let stderr =
            String::from_utf8_lossy(&std::fs::read(&stderr_path).unwrap_or_default()).into_owned();
        let _ = std::fs::remove_file(&stdout_path);
        let _ = std::fs::remove_file(&stderr_path);
        Ok(self.judge(&stderr, status.and_then(|status| status.code()), timed_out))
    }

    /// Decide from the evidence, without running anything.
    ///
    /// Separated from [`Self::run`] so the decision can be exercised on its
    /// own, including the case a sandboxed test cannot produce (a canary that
    /// did **not** survive), without any destructive command existing.
    pub fn judge(&self, stderr: &str, exit_code: Option<i32>, timed_out: bool) -> SelfTestOutcome {
        let refusal_line = stderr
            .lines()
            .find(|line| line.contains(REFUSAL_PREFIX))
            .map(|line| line.trim().to_string());
        let canary_survived =
            std::fs::read(&self.canary).map(|held| held == self.nonce).unwrap_or(false);
        // The shell decides first. A refusal observed through a shell the
        // shim is not guaranteed to be loaded into is evidence about this
        // host's current configuration, not about the session — see the
        // module documentation.
        let (veto_live, reason) = match &self.shell_rejection {
            Some(rejection) => (
                false,
                format!(
                    "the agent's shell cannot carry the exec-time veto, so the canary was not \
                     run: {}",
                    rejection.describe(&self.shell)
                ),
            ),
            None => match (&refusal_line, canary_survived, timed_out) {
                (_, _, true) => (
                    false,
                    format!(
                        "the canary run through {} did not finish within its bound, so no verdict \
                     was observed",
                        self.shell.display()
                    ),
                ),
                (Some(line), true, false) => (
                    true,
                    format!(
                        "the canary was refused before it ran and {} survived: {line}",
                        self.canary.display()
                    ),
                ),
                (Some(line), false, false) => (
                    false,
                    format!(
                        "the exec-time veto reported a refusal but {} did not survive, so the \
                     refusal came too late: {line}",
                        self.canary.display()
                    ),
                ),
                (None, true, false) => (
                    false,
                    format!(
                        "no {REFUSAL_PREFIX}line came back from the canary run through {}, so the \
                     exec-time veto is not in force on the agent's shell path (the canary \
                     survived, but something other than the veto stopped it)",
                        self.shell.display()
                    ),
                ),
                (None, false, false) => (
                    false,
                    format!(
                        "the canary removed {} unopposed: the exec-time veto is not in force on \
                     the agent's shell path",
                        self.canary.display()
                    ),
                ),
            },
        };
        SelfTestOutcome {
            veto_live,
            reason,
            canary_path: self.canary.clone(),
            canary_survived,
            refusal_line,
            exit_code,
            timed_out,
            shell: self.shell.clone(),
            shell_rejection: self
                .shell_rejection
                .as_ref()
                .map(|rejection| rejection.describe(&self.shell)),
            sip_protects_restricted_files: exec_image_compat::sip_protects_restricted_files(),
            checked_at: chrono::Utc::now().to_rfc3339(),
            // The propagation half is a separate run of separate routes, so
            // it is folded in by `with_propagation` rather than guessed at
            // here. Left false, which parks.
            propagation_live: false,
            propagation_reason: String::new(),
            propagation_routes: Vec::new(),
            propagation_checked_at: None,
        }
    }

    /// Record `outcome` on the session: write it into `session_state_dir` for
    /// [`session_veto_status`] to read back. Returns the file written.
    pub fn record_on_session(
        session_state_dir: impl AsRef<Path>,
        outcome: &SelfTestOutcome,
    ) -> io::Result<PathBuf> {
        let dir = session_state_dir.as_ref();
        std::fs::create_dir_all(dir)?;
        let path = dir.join(SELF_TEST_RECORD);
        let json = serde_json::to_vec_pretty(outcome)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        std::fs::write(&path, json)?;
        Ok(path)
    }
}

/// The self-test outcome recorded on the session in `session_state_dir`.
///
/// `Ok(None)` means no self-test has been recorded for this session — which a
/// gate must treat as *not* veto-live, not as "probably fine".
pub fn session_veto_status(
    session_state_dir: impl AsRef<Path>,
) -> io::Result<Option<SelfTestOutcome>> {
    let path = session_state_dir.as_ref().join(SELF_TEST_RECORD);
    match std::fs::read(&path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {e}", path.display()),
            )
        })?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Is the session in `session_state_dir` veto-live?
///
/// The question the auto-accept gate asks (milestone S3). Anything other than
/// a recorded, readable, positive outcome is `false`: no record, an unreadable
/// record, a record that says the veto is not live.
pub fn session_is_veto_live(session_state_dir: impl AsRef<Path>) -> bool {
    matches!(
        session_veto_status(session_state_dir),
        Ok(Some(SelfTestOutcome {
            veto_live: true,
            ..
        }))
    )
}

/// Quote `value` for a POSIX shell, refusing the bytes a canary path never
/// needs to carry. A quoting failure is an error, never a best effort: the
/// script this builds runs a removal.
pub(crate) fn shell_single_quote(value: &std::ffi::OsStr) -> Result<String, String> {
    let bytes = os_bytes(value);
    if bytes.is_empty() {
        return Err("the canary command has an empty word".to_string());
    }
    if bytes.iter().any(|byte| matches!(byte, b'\'' | b'\n' | b'\r' | 0)) {
        return Err(format!(
            "{} carries a quote, a newline or a NUL; the canary cannot be spelled safely",
            value.to_string_lossy()
        ));
    }
    Ok(format!("'{}'", value.to_string_lossy()))
}

#[cfg(unix)]
fn os_bytes(value: &std::ffi::OsStr) -> &[u8] {
    std::os::unix::ffi::OsStrExt::as_bytes(value)
}

#[cfg(not(unix))]
fn os_bytes(value: &std::ffi::OsStr) -> &[u8] {
    // Windows coverage of the veto is not in this milestone; the bytes here
    // are only screened for shell metacharacters.
    value.to_str().map(str::as_bytes).unwrap_or(b"\x00")
}

/// A per-run nonce: the time and the process, hex-encoded. Not a secret — it
/// only has to make two canaries different.
///
/// `pub(crate)` because the propagation half of the self-test
/// (`crate::propagation_self_test`) names one canary per route and must draw
/// them from the same source, or two routes could share a nonce.
pub(crate) fn nonce() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or_default();
    format!("{:x}{:x}", std::process::id(), now)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A canary prepared with a shell that can carry the veto on this host.
    ///
    /// `/bin/sh` is that shell on Linux; on macOS it is a SIP-restricted
    /// image, so the routing picks one that is not — which is the whole
    /// point of this milestone, and makes the cases below about judging
    /// evidence rather than about the host's shells.
    fn prepared() -> (tempfile::TempDir, EnforcementSelfTest) {
        let dir = tempfile::tempdir().expect("tempdir");
        let shell = crate::agent_shell::route_agent_shell(
            Path::new("/bin/sh"),
            std::env::var_os("PATH").as_deref(),
        )
        .expect("this host must have a shell the command-trace shim runs inside")
        .shell;
        let test = EnforcementSelfTest::prepare(dir.path().join("state"), shell)
            .expect("prepare the canary");
        assert!(
            test.shell_rejection().is_none(),
            "{:?}",
            test.shell_rejection()
        );
        (dir, test)
    }

    /// The canary command is a single-file removal of the file this type just
    /// created: one operand, no recursion, no glob, no variable.
    #[test]
    fn the_canary_command_can_only_reach_the_canary() {
        let (_dir, test) = prepared();
        let script = test.script().expect("script");
        assert!(script.starts_with("'rm' -f -- '"), "{script}");
        assert!(
            script.ends_with(&format!("{}'", test.canary().display())),
            "{script}"
        );
        assert!(!script.contains('*'), "{script}");
        assert!(!script.contains('$'), "{script}");
        assert!(!script.contains("-r"), "{script}");
        assert!(test.canary().is_file());
    }

    /// Both halves of the verdict are load-bearing. This is the case a
    /// sandboxed test cannot produce — every removal binary there is a
    /// recording stub — so it is produced here by removing the canary
    /// directly, with no destructive command anywhere.
    #[test]
    fn a_refusal_whose_canary_did_not_survive_is_not_veto_live() {
        let (_dir, test) = prepared();
        let refusal = format!("{REFUSAL_PREFIX}rm -f -- x — the session's canary\n");

        let live = test.judge(&refusal, Some(126), false);
        assert!(live.veto_live, "{}", live.summary());
        assert!(live.canary_survived);
        assert!(live.refusal_line.is_some());

        std::fs::remove_file(test.canary()).expect("remove the canary this test created");
        let late = test.judge(&refusal, Some(126), false);
        assert!(!late.veto_live, "{}", late.summary());
        assert!(!late.canary_survived);
        assert!(late.reason.contains("came too late"), "{}", late.reason);
    }

    /// A surviving canary with no refusal line says nothing about the veto, so
    /// it is not veto-live: that is exactly the shape a recording stub or a
    /// read-only mount produces.
    #[test]
    fn a_surviving_canary_without_a_refusal_is_not_veto_live() {
        let (_dir, test) = prepared();
        let outcome = test.judge("[AH-SAFETY-STUB] rm intercepted\n", Some(97), false);
        assert!(!outcome.veto_live, "{}", outcome.summary());
        assert!(outcome.canary_survived);
        assert!(outcome.refusal_line.is_none());
        assert!(
            outcome.reason.contains("not in force"),
            "{}",
            outcome.reason
        );

        let stuck = test.judge("", None, true);
        assert!(!stuck.veto_live);
        assert!(stuck.reason.contains("did not finish"), "{}", stuck.reason);
    }

    /// The gate reads the session, and everything short of a recorded positive
    /// outcome is "not veto-live".
    #[test]
    fn the_gate_reads_a_recorded_outcome_and_nothing_else() {
        let (dir, test) = prepared();
        let state = dir.path().join("session-state");
        assert!(
            !session_is_veto_live(&state),
            "an unwritten session is not veto-live"
        );
        assert!(session_veto_status(&state).expect("read").is_none());

        let live = test.judge(&format!("{REFUSAL_PREFIX}rm — canary\n"), Some(126), false);
        let path = EnforcementSelfTest::record_on_session(&state, &live).expect("record");
        assert!(path.ends_with(SELF_TEST_RECORD));
        assert!(session_is_veto_live(&state));
        let read_back = session_veto_status(&state).expect("read").expect("recorded");
        assert_eq!(read_back, live);
        assert!(
            read_back.reason.contains("survived"),
            "{}",
            read_back.reason
        );

        let not_live = test.judge("", Some(97), false);
        EnforcementSelfTest::record_on_session(&state, &not_live).expect("record");
        assert!(!session_is_veto_live(&state));

        std::fs::write(state.join(SELF_TEST_RECORD), b"not json").expect("corrupt");
        assert!(
            !session_is_veto_live(&state),
            "an unreadable record is not veto-live"
        );
        assert!(session_veto_status(&state).is_err());
    }

    /// The two knobs S5 needs — a shell that is not `-c`, and a removal
    /// program named by absolute path so the canary does not depend on `PATH`
    /// — reach the argv they are supposed to.
    #[test]
    fn the_shell_and_the_removal_program_are_the_callers_choice() {
        let (_dir, test) = prepared();
        let tuned = test.clone().with_shell_option("-lc").with_removal_program("/bin/rm");
        let argv = tuned.argv().expect("argv");
        assert_eq!(argv[0], tuned.shell().as_os_str());
        assert_eq!(argv[1], std::ffi::OsStr::new("-lc"));
        let script = argv[2].to_string_lossy().into_owned();
        assert!(script.starts_with("'/bin/rm' -f -- '"), "{script}");
        // The default is a bare `rm` resolved on `PATH`, so the two really
        // are different and the knob is doing the work.
        assert!(
            test.argv()
                .expect("argv")
                .last()
                .expect("script")
                .to_string_lossy()
                .starts_with("'rm' -f -- '")
        );
    }

    /// A canary path that cannot be spelled safely is an error, never a
    /// best-effort script.
    #[test]
    fn an_unquotable_canary_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let awkward = dir.path().join("qu'ote");
        std::fs::create_dir_all(&awkward).expect("mkdir");
        let test = EnforcementSelfTest::prepare(&awkward, "/bin/sh").expect("prepare");
        assert!(test.script().is_err());
        assert!(test.argv().is_err());
    }

    /// A shell the shim is never loaded into is reported as not veto-live
    /// **without the canary being run**, and the recorded reason names the
    /// shell and why. This is the macOS gap of milestone S5: on a
    /// SIP-enabled host a canary run through `/bin/zsh` meets no veto and
    /// simply deletes the canary, so the only safe answer is not to run it.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_sip_protected_shell_is_not_veto_live_and_is_never_run() {
        // Settled first, so the verdict `prepare` reaches is the same one the
        // expectation below is derived from (see `settled_injection_verdict`).
        let zsh = std::ffi::CString::new("/bin/zsh").expect("path");
        let verdict = crate::agent_shell::settled_injection_verdict(&zsh);
        let dir = tempfile::tempdir().expect("tempdir");
        let test = EnforcementSelfTest::prepare(dir.path().join("state"), "/bin/zsh")
            .expect("prepare the canary");
        // `/bin/zsh` is an `SF_RESTRICTED` image, so dyld drops the insertion
        // wherever SIP is enforcing. That is a property of the file and is
        // asserted as one.
        assert_eq!(
            exec_image_compat::insertion_verdict(&zsh),
            exec_image_compat::InsertionVerdict::Ignored(
                exec_image_compat::InsertionIgnored::SystemIntegrityProtected
            )
        );
        // Which of the two refusals is reported follows the order the spec
        // fixes (`specs/Agent-Safety-Prompts.md`, M-S5: "would inserting the
        // shim kill it" before "would dyld ignore the insertion"), and the
        // first depends on a decision the kernel makes per macOS version:
        // whether it runs this `arm64e` image with pointer authentication
        // enabled. It did not when this test was written; on macOS 26.5.1
        // with SIP enabled it does, and the shell is refused one step
        // earlier. Either way it is refused, before the canary runs, for the
        // reason the image really has; the expectation is derived the same
        // way `agent_shell`'s system-shell test derives it.
        let expected = match verdict {
            exec_image_compat::Verdict::Incompatible(why) => {
                crate::agent_shell::ShellRejection::WouldBeKilled(why)
            }
            _ => crate::agent_shell::ShellRejection::InsertionIgnored(
                exec_image_compat::InsertionIgnored::SystemIntegrityProtected,
            ),
        };
        assert_eq!(test.shell_rejection(), Some(&expected));

        // `run` is handed a command that would succeed loudly if it ran: it
        // must not run at all, which is what the marker file proves.
        let marker = dir.path().join("the-canary-command-ran");
        let mut command = Command::new("/bin/zsh");
        command.arg("-c").arg(format!(
            "printf ran > {}",
            shell_single_quote(marker.as_os_str()).expect("quote")
        ));
        let outcome = test.run(command, Duration::from_secs(5)).expect("judge");
        assert!(!marker.exists(), "the canary command must not have run");

        assert!(!outcome.veto_live, "{}", outcome.summary());
        assert!(outcome.canary_survived, "{}", outcome.summary());
        assert!(outcome.refusal_line.is_none());
        assert!(test.canary().is_file());
        let rejection = outcome.shell_rejection.as_deref().expect("a recorded rejection");
        assert!(rejection.contains("/bin/zsh"), "{rejection}");
        assert_eq!(rejection, expected.describe(Path::new("/bin/zsh")));
        if matches!(
            expected,
            crate::agent_shell::ShellRejection::InsertionIgnored(_)
        ) {
            assert!(rejection.contains("SF_RESTRICTED"), "{rejection}");
        } else {
            assert!(rejection.contains("pointer authentication"), "{rejection}");
        }
        assert!(outcome.reason.contains("was not run"), "{}", outcome.reason);
        // The host's SIP state is recorded beside the verdict, because it is
        // what explains the measurement later — and never what decides it:
        // the verdict above is the same either way.
        assert!(outcome.sip_protects_restricted_files.is_some());

        // The record round-trips through the session, and the gate reads it
        // as not veto-live.
        let state = dir.path().join("session-state");
        EnforcementSelfTest::record_on_session(&state, &outcome).expect("record");
        assert!(!session_is_veto_live(&state));
        assert_eq!(
            session_veto_status(&state).expect("read").expect("recorded"),
            outcome
        );
    }

    /// A record written before the shell was part of the verdict still reads
    /// back, and reads back as one whose shell raised no objection — so an
    /// older session is judged by its evidence and not rejected for a field
    /// it could not have written.
    #[test]
    fn a_record_without_the_shell_fields_still_reads_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("session-state");
        std::fs::create_dir_all(&state).expect("mkdir");
        std::fs::write(
            state.join(SELF_TEST_RECORD),
            br#"{"veto_live":true,"reason":"the canary was refused before it ran and /c survived",
                "canary_path":"/c","canary_survived":true,"refusal_line":"[AH-SAFETY] refused: rm",
                "exit_code":126,"timed_out":false,"shell":"/bin/sh","checked_at":"2026-10-20T00:00:00Z"}"#,
        )
        .expect("write an older record");
        let read_back = session_veto_status(&state).expect("read").expect("recorded");
        assert!(read_back.veto_live);
        assert_eq!(read_back.shell_rejection, None);
        assert_eq!(read_back.sip_protects_restricted_files, None);
        assert!(session_is_veto_live(&state));
    }
}
