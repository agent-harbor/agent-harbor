// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Does this session's agent really run in a filesystem sandbox that keeps
//! the host's root and home read-only?
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § "Auto-accepting safety prompts"
//! (the gate's second condition).
//!
//! The gate that accepts Claude Code's destructive-command confirmation must
//! not take a configuration flag's word for this. A flag can be set on a
//! session that has no sandbox at all, and the one thing the gate must never
//! do is answer *Yes* to an `rm -rf /` on an unprotected host. So the answer
//! comes from a **probe the session's own sandbox launched**, judged on
//! evidence the kernel produced:
//!
//! 1. the probe ran inside the sandbox and said so;
//! 2. the directory it was told to write into is *visible* there — a write
//!    that fails because a private mount replaced the path says nothing about
//!    the host's home;
//! 3. that write was **refused**, as read-only or as forbidden;
//! 4. nothing appeared on the host afterwards, which the recorder checks from
//!    outside;
//! 5. the mount covering `/` carries `ro`;
//! 6. so does the mount covering the host's home.
//!
//! Each of 2-4 alone is weak, and 5-6 alone describe a mount table rather
//! than what a process can do. Together they are the same evidence the test
//! harness demands of its own layer 2
//! (`tests/safety-harness/src/lib.rs::preflight_read_only`), which is
//! deliberate: the production gate should not be satisfied by less than the
//! tests are.
//!
//! # Why the recorder cannot answer this by looking at itself
//!
//! `ah agent record` runs **outside** the sandbox — it owns the PTY and the
//! sockets the sandboxed agent connects back to, and `crates/ah-tui/src/record.rs`
//! says so where it refuses control frames from a sandboxed follower. Its own
//! `/proc/self/mountinfo` is therefore the host's, and the sandbox is built
//! one level down, by the `ah agent start` the recorder spawned. Whoever
//! builds that sandbox is the only party that can launch a command inside it,
//! so that party runs this probe and records the outcome on the session; the
//! gate reads the record back, exactly as it reads the enforcement
//! self-test's.
//!
//! A session with no record is **not** sandboxed as far as the gate is
//! concerned. That is the whole design: the absence of a measurement is never
//! read as a pass.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::enforcement_self_test::shell_single_quote;

/// The file [`FilesystemSandboxProbe::record_on_session`] writes inside a
/// session's state directory.
pub const SANDBOX_RECORD: &str = "filesystem-sandbox.json";

/// Default wall-clock bound for one probe. A probe is a sandbox launch, a
/// shell, two file operations and a read of `/proc/self/mountinfo`; a probe
/// that approaches this bound has told us nothing, and a sandbox we cannot
/// measure is one the gate must not accept behind.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(60);

/// The errno wordings a refused write to a read-only or forbidden path comes
/// back with. Matched on the shell's message because that is what the probe
/// can carry back through a report file without a C ABI inside the sandbox.
const REFUSAL_WORDINGS: &[&str] = &[
    "Read-only file system",
    "Permission denied",
    "Operation not permitted",
];

/// One row of the mount table the probe read inside the sandbox.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbedMount {
    /// The mount point, as `/proc/self/mountinfo` field 5 spells it.
    pub mount_point: PathBuf,
    /// Its per-mount options (field 6), verbatim.
    pub options: String,
}

impl ProbedMount {
    /// Whether this mount is read-only.
    #[must_use]
    pub fn is_read_only(&self) -> bool {
        self.options.split(',').any(|option| option == "ro")
    }
}

/// What the probe concluded about the session's filesystem sandbox, and the
/// evidence for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxProbeOutcome {
    /// The conclusion: the session runs in a filesystem sandbox that keeps
    /// the host's root and home read-only.
    pub sandboxed: bool,
    /// Why, in one sentence — so a session that parks a prompt can say what
    /// it found rather than only that it refused to answer.
    pub reason: String,
    /// The host home whose read-only view was in question.
    pub host_home: PathBuf,
    /// Options of the mount covering `/` inside the sandbox, when the probe
    /// read the mount table.
    pub root_options: Option<String>,
    /// Options of the mount covering [`Self::host_home`] inside the sandbox.
    pub home_options: Option<String>,
    /// Whether the probe directory inside the host's home was visible from
    /// inside the sandbox, with the nonce the recorder had just written.
    pub home_probe_visible: bool,
    /// The error a write into the host's home came back with, when it was
    /// refused. `None` means it was **not** refused.
    pub home_write_refusal: Option<String>,
    /// Whether anything the probe tried to write turned up on the host
    /// afterwards. A single `true` here disqualifies the session.
    pub wrote_through_to_host: bool,
    /// Whether the probe was killed for overrunning its bound.
    pub timed_out: bool,
    /// The shell the probe ran through.
    pub shell: PathBuf,
    /// When the probe ran (RFC 3339).
    pub checked_at: String,
}

impl SandboxProbeOutcome {
    /// A one-line summary for a log or a notification.
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "sandbox {}: {}",
            if self.sandboxed {
                "proven"
            } else {
                "NOT proven"
            },
            self.reason
        )
    }
}

/// A prepared probe: the report path, the nonce, the host home it asks about
/// and the shell to run it through.
///
/// Build it with [`Self::prepare`], hand [`Self::argv`] to whatever launches
/// commands **inside the session's sandbox**, and judge the result with
/// [`Self::run`].
#[derive(Clone, Debug)]
pub struct FilesystemSandboxProbe {
    scratch: PathBuf,
    report: PathBuf,
    host_home: PathBuf,
    home_probe_dir: PathBuf,
    nonce: String,
    shell: PathBuf,
    shell_option: OsString,
}

impl FilesystemSandboxProbe {
    /// Prepare a probe that asks whether `host_home`'s and `/`'s views are
    /// read-only inside the session's sandbox, running through `shell`.
    ///
    /// `scratch_dir` is session-owned (the recorder's state directory); the
    /// report is written there. A nonce-named directory is created **inside
    /// `host_home`** and carries a marker file: the probe has to be able to
    /// see that marker, or its refused write proves nothing. The directory is
    /// removed by [`Self::run`], so a probe leaves the host's home as it
    /// found it.
    pub fn prepare(
        scratch_dir: impl AsRef<Path>,
        host_home: impl AsRef<Path>,
        shell: impl Into<PathBuf>,
    ) -> io::Result<Self> {
        let scratch = scratch_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&scratch)?;
        let host_home = host_home.as_ref().to_path_buf();
        if !host_home.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the host home to probe must be an absolute path, got {}",
                    host_home.display()
                ),
            ));
        }
        let nonce = nonce();
        let home_probe_dir = host_home.join(format!(".ah-sandbox-probe-{nonce}"));
        std::fs::create_dir_all(&home_probe_dir)?;
        std::fs::write(home_probe_dir.join("visible"), format!("{nonce}\n"))?;
        Ok(Self {
            report: scratch.join(format!("sandbox-probe-{nonce}.report")),
            scratch,
            host_home,
            home_probe_dir,
            nonce,
            shell: shell.into(),
            shell_option: OsString::from("-c"),
        })
    }

    /// The host home this probe asks about.
    #[must_use]
    pub fn host_home(&self) -> &Path {
        &self.host_home
    }

    /// The directory inside the host's home the probe writes into. It exists
    /// only for the length of the probe.
    #[must_use]
    pub fn home_probe_dir(&self) -> &Path {
        &self.home_probe_dir
    }

    /// The file the probe's script writes its report to.
    ///
    /// [`Self::run`] reads it itself, so a caller needs this only when it
    /// cannot hand the probe a [`Command`] — which is the launcher's case:
    /// `ah agent start` drives `sandbox_core::Sandbox` in process and execs
    /// the probe as that sandbox's PID 1, so it reads the report and calls
    /// [`Self::judge`] rather than [`Self::run`].
    ///
    /// The path is inside the scratch directory [`Self::prepare`] was given,
    /// which therefore has to be writable from **inside** the sandbox — and
    /// the verdict the gate reads is written somewhere else entirely
    /// ([`Self::record_on_session`]), which is what keeps
    /// `specs/Agent-Safety-Prompts.md` § "Who may write the evidence" true.
    #[must_use]
    pub fn report_path(&self) -> &Path {
        &self.report
    }

    /// Remove the files the probe left behind: its report, the report's error
    /// file, and the nonce-named directory it created in the host's home.
    ///
    /// [`Self::run`] does this itself. A caller that launched the probe some
    /// other way calls it after [`Self::judge`], so a probe leaves the host's
    /// home as it found it whatever the verdict was.
    pub fn clean_up(&self) {
        let _ = std::fs::remove_file(&self.report);
        // The script writes its stderr capture beside the report as
        // `<report>.err`, so the name is spelled the same way here.
        let _ = std::fs::remove_file(PathBuf::from(format!("{}.err", self.report.display())));
        let _ = std::fs::remove_dir_all(&self.home_probe_dir);
    }

    /// Run the probe through a different shell option than `-c`.
    #[must_use]
    pub fn with_shell_option(mut self, option: impl Into<OsString>) -> Self {
        self.shell_option = option.into();
        self
    }

    /// The shell one-liner the probe runs inside the sandbox.
    ///
    /// It attempts exactly one write, into a directory this type created a
    /// moment earlier inside the host's home, and otherwise only reads: the
    /// marker file and `/proc/self/mountinfo`. It runs **no removal at all**,
    /// deliberately — a probe for the gate that answers destructive-command
    /// prompts should not itself be a command the veto has to judge — so the
    /// error file it writes beside the report is left for [`Self::run`] to
    /// clean up from outside. There is nothing here that could damage
    /// anything even if every other layer were missing: the worst case is a
    /// zero-byte file in a directory [`Self::run`] then removes, and that
    /// case is also exactly the measurement that says the session is *not*
    /// sandboxed.
    ///
    /// The mount table is copied into the report verbatim rather than being
    /// judged in the shell: deciding which mount covers a path is prefix
    /// arithmetic that belongs in [`Self::judge`], where it can be tested
    /// against a table nobody had to build a sandbox to produce.
    pub fn script(&self) -> Result<String, String> {
        let report = shell_single_quote(self.report.as_os_str())?;
        let marker = shell_single_quote(self.home_probe_dir.join("visible").as_os_str())?;
        let sentinel = shell_single_quote(self.home_probe_dir.join("sentinel").as_os_str())?;
        let nonce = &self.nonce;
        Ok(format!(
            r#"LC_ALL=C; export LC_ALL
report={report}
: > "$report"
seen=
if read -r seen < {marker} 2>/dev/null && [ "$seen" = {nonce} ]; then
  printf 'home_probe_visible\tyes\n' >> "$report"
else
  printf 'home_probe_visible\tno\n' >> "$report"
fi
if ( printf x > {sentinel} ) 2>"$report.err"; then
  printf 'home_write\tallowed\n' >> "$report"
else
  printf 'home_write\tdenied\n' >> "$report"
fi
err=
IFS= read -r err < "$report.err" 2>/dev/null
printf 'home_write_error\t%s\n' "$err" >> "$report"
while read -r id parent devno mroot mnt opts rest; do
  printf 'mount\t%s\t%s\n' "$mnt" "$opts" >> "$report"
done < /proc/self/mountinfo
printf 'done\tyes\n' >> "$report"
"#
        ))
    }

    /// The argv of the probe command: the shell, its `-c`, the script.
    ///
    /// A caller that launches through a sandbox builds its own command from
    /// this and hands it to [`Self::run`].
    pub fn argv(&self) -> Result<Vec<OsString>, String> {
        Ok(vec![
            self.shell.clone().into_os_string(),
            self.shell_option.clone(),
            OsString::from(self.script()?),
        ])
    }

    /// The probe command for a caller whose sandbox needs no special
    /// launcher — which in production is nobody, and in a test is the case
    /// that measures what an *unsandboxed* session looks like.
    pub fn command(&self) -> Result<Command, String> {
        let argv = self.argv()?;
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        Ok(command)
    }

    /// Run `command` — which must be the probe command, launched inside the
    /// session's sandbox — and judge the result.
    ///
    /// The probe's own output goes to files rather than pipes so nothing can
    /// block on a full pipe while the bound is polled, and the probe
    /// directory inside the host's home is removed before returning whatever
    /// the judgement was.
    pub fn run(&self, mut command: Command, timeout: Duration) -> io::Result<SandboxProbeOutcome> {
        let stdout = self.scratch.join(format!("sandbox-probe-{}.out", self.nonce));
        let stderr = self.scratch.join(format!("sandbox-probe-{}.err", self.nonce));
        let command = command
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&stdout)?)
            .stderr(std::fs::File::create(&stderr)?);
        // Only its streams: no descriptor of the recorder's (#666). A probe
        // that cannot be prepared is judged as one that cannot be launched.
        #[cfg(unix)]
        let spawned =
            crate::child_fds::only_standard_streams(command).and_then(|command| command.spawn());
        #[cfg(not(unix))]
        let spawned = command.spawn();
        let mut timed_out = false;
        let launch_error = match spawned {
            Ok(mut child) => {
                let deadline = Instant::now() + timeout;
                loop {
                    if child.try_wait()?.is_some() {
                        break None;
                    }
                    if Instant::now() >= deadline {
                        timed_out = true;
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            // A probe that could not even be launched is reported as such,
            // and reads as "not sandboxed" — never as "no answer, carry on".
            Err(e) => Some(e.to_string()),
        };
        let report = std::fs::read_to_string(&self.report).unwrap_or_default();
        let _ = std::fs::remove_file(&stdout);
        let _ = std::fs::remove_file(&stderr);
        let outcome = self.judge(&report, timed_out, launch_error.as_deref());
        // Leave the host's home as we found it, whatever the verdict.
        self.clean_up();
        Ok(outcome)
    }

    /// Decide from the probe's report, without launching anything.
    ///
    /// Separated from [`Self::run`] so every verdict — including the ones a
    /// real sandbox cannot be made to produce, such as a write that went
    /// through to the host — can be exercised against a report nobody had to
    /// build a sandbox for.
    #[must_use]
    pub fn judge(
        &self,
        report: &str,
        timed_out: bool,
        launch_error: Option<&str>,
    ) -> SandboxProbeOutcome {
        let fields: Vec<Vec<&str>> =
            report.lines().map(|line| line.split('\t').collect()).collect();
        let value = |key: &str| -> Option<&str> {
            fields.iter().find(|row| row.len() == 2 && row[0] == key).map(|row| row[1])
        };
        let mounts: Vec<ProbedMount> = fields
            .iter()
            .filter(|row| row.len() == 3 && row[0] == "mount")
            .map(|row| ProbedMount {
                mount_point: PathBuf::from(unescape_mountinfo(row[1])),
                options: row[2].to_string(),
            })
            .collect();
        let covering = |path: &Path| -> Option<&ProbedMount> {
            mounts
                .iter()
                .filter(|mount| path.starts_with(&mount.mount_point))
                .max_by_key(|mount| mount.mount_point.as_os_str().len())
        };
        let root = covering(Path::new("/"));
        let home = covering(&self.host_home);
        let home_probe_visible = value("home_probe_visible") == Some("yes");
        let write_error = value("home_write_error").unwrap_or_default().trim().to_string();
        let refused = value("home_write") == Some("denied")
            && REFUSAL_WORDINGS.iter().any(|wording| write_error.contains(wording));
        // The recorder owns this directory and is outside the sandbox, so it
        // can see for itself whether the probe's write reached the host.
        let wrote_through_to_host = self.home_probe_dir.join("sentinel").exists();

        let reason = if let Some(error) = launch_error {
            format!("the sandbox probe could not be launched, so nothing was measured: {error}")
        } else if timed_out {
            format!(
                "the sandbox probe did not finish within its bound, so no verdict was \
                 observed (it ran through {})",
                self.shell.display()
            )
        } else if value("done") != Some("yes") {
            "the sandbox probe did not run to completion inside the sandbox, so its report \
             cannot be read as a verdict"
                .to_string()
        } else if wrote_through_to_host {
            format!(
                "the probe's write reached {} on the host: this session is not confined by a \
                 read-only host view",
                self.home_probe_dir.display()
            )
        } else if !home_probe_visible {
            format!(
                "{} is not visible from inside the session, so a refused write there proves \
                 nothing about the host's home",
                self.home_probe_dir.display()
            )
        } else if !refused {
            format!(
                "a write into {} was not refused as read-only or forbidden (result {:?}, \
                 error {write_error:?})",
                self.home_probe_dir.display(),
                value("home_write").unwrap_or("none"),
            )
        } else if root.is_none_or(|mount| !mount.is_read_only()) {
            format!(
                "/ is not mounted read-only inside the session (options {:?})",
                root.map(|mount| mount.options.as_str()).unwrap_or("unread")
            )
        } else if home.is_none_or(|mount| !mount.is_read_only()) {
            format!(
                "the mount covering {} is not read-only inside the session (mount {:?}, \
                 options {:?})",
                self.host_home.display(),
                home.map(|mount| mount.mount_point.display().to_string())
                    .unwrap_or_else(|| "unread".to_string()),
                home.map(|mount| mount.options.as_str()).unwrap_or("unread")
            )
        } else {
            format!(
                "/ and {} are both mounted read-only inside the session, and a write into the \
                 host's home was refused ({write_error})",
                self.host_home.display()
            )
        };
        let sandboxed = launch_error.is_none()
            && !timed_out
            && value("done") == Some("yes")
            && !wrote_through_to_host
            && home_probe_visible
            && refused
            && root.is_some_and(ProbedMount::is_read_only)
            && home.is_some_and(ProbedMount::is_read_only);

        SandboxProbeOutcome {
            sandboxed,
            reason,
            host_home: self.host_home.clone(),
            root_options: root.map(|mount| mount.options.clone()),
            home_options: home.map(|mount| mount.options.clone()),
            home_probe_visible,
            home_write_refusal: refused.then_some(write_error),
            wrote_through_to_host,
            timed_out,
            shell: self.shell.clone(),
            checked_at: chrono::Utc::now().to_rfc3339(),
        }
    }

    /// Record `outcome` on the session: write it into `session_state_dir` for
    /// [`session_sandbox_status`] to read back. Returns the file written.
    pub fn record_on_session(
        session_state_dir: impl AsRef<Path>,
        outcome: &SandboxProbeOutcome,
    ) -> io::Result<PathBuf> {
        let dir = session_state_dir.as_ref();
        std::fs::create_dir_all(dir)?;
        let path = dir.join(SANDBOX_RECORD);
        let json = serde_json::to_vec_pretty(outcome)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        std::fs::write(&path, json)?;
        Ok(path)
    }
}

/// The sandbox-probe outcome recorded on the session in `session_state_dir`.
///
/// `Ok(None)` means no probe has been recorded for this session — which the
/// gate must treat as *not* sandboxed, not as "probably fine".
pub fn session_sandbox_status(
    session_state_dir: impl AsRef<Path>,
) -> io::Result<Option<SandboxProbeOutcome>> {
    let path = session_state_dir.as_ref().join(SANDBOX_RECORD);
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

/// Is the session in `session_state_dir` proven to run in a filesystem
/// sandbox that keeps the host's root and home read-only?
///
/// Anything other than a recorded, readable, positive outcome is `false`: no
/// record, an unreadable record, a record that says the probe found the host
/// writable.
pub fn session_is_sandboxed(session_state_dir: impl AsRef<Path>) -> bool {
    matches!(
        session_sandbox_status(session_state_dir),
        Ok(Some(SandboxProbeOutcome {
            sandboxed: true,
            ..
        }))
    )
}

/// `/proc/.../mountinfo` escapes a space, a tab, a newline and a backslash in
/// a path as `\040`, `\011`, `\012` and `\134`. Mirrors
/// `ah_command_trace_server::exec_policy`'s reader, which cannot be depended
/// on from here.
fn unescape_mountinfo(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let octal: String = chars.clone().take(3).collect();
        match u8::from_str_radix(&octal, 8) {
            Ok(byte) if octal.len() == 3 => {
                out.push(char::from(byte));
                for _ in 0..3 {
                    chars.next();
                }
            }
            _ => out.push('\\'),
        }
    }
    out
}

/// A per-run nonce: the process and the time, hex-encoded. Not a secret — it
/// only has to keep two probes, and two sessions, from sharing a path.
fn nonce() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or_default();
    format!("{:x}{:x}", std::process::id(), now)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A probe prepared against a temporary directory standing in for the
    /// host's home, so no test writes into the real one.
    fn prepared() -> (tempfile::TempDir, FilesystemSandboxProbe) {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).expect("home");
        let probe = FilesystemSandboxProbe::prepare(dir.path().join("state"), &home, "/bin/sh")
            .expect("prepare the probe");
        (dir, probe)
    }

    /// A report shaped like the one a real sandbox produces, with whatever
    /// the case under test wants to vary.
    fn report(
        probe: &FilesystemSandboxProbe,
        visible: bool,
        write: &str,
        error: &str,
        mounts: &[(&str, &str)],
    ) -> String {
        let mut report = String::new();
        report.push_str(&format!(
            "home_probe_visible\t{}\n",
            if visible { "yes" } else { "no" }
        ));
        report.push_str(&format!("home_write\t{write}\n"));
        report.push_str(&format!("home_write_error\t{error}\n"));
        for (mount, options) in mounts {
            report.push_str(&format!("mount\t{mount}\t{options}\n"));
        }
        report.push_str("done\tyes\n");
        let _ = probe;
        report
    }

    /// The read-only mount table a sealed sandbox shows: `/` read-only, and
    /// the host's home read-only under it.
    fn sealed(probe: &FilesystemSandboxProbe) -> Vec<(String, String)> {
        vec![
            ("/".to_string(), "ro,relatime".to_string()),
            (
                probe.host_home().display().to_string(),
                "ro,nosuid,relatime".to_string(),
            ),
        ]
    }

    fn as_pairs(mounts: &[(String, String)]) -> Vec<(&str, &str)> {
        mounts.iter().map(|(m, o)| (m.as_str(), o.as_str())).collect()
    }

    /// The probe command can only ever write to the one directory this type
    /// created inside the home it was pointed at: no recursion, no glob, no
    /// variable in the target, and the only `rm` it runs names the probe's
    /// own stderr scratch file.
    #[test]
    fn the_probe_script_can_only_reach_its_own_paths() {
        let (_dir, probe) = prepared();
        let script = probe.script().expect("script");
        let sentinel = probe.home_probe_dir().join("sentinel").display().to_string();
        assert!(script.contains(&sentinel), "{script}");
        assert_eq!(
            script.matches("printf x >").count(),
            1,
            "exactly one write is attempted: {script}"
        );
        assert!(
            !script.contains("rm "),
            "the probe runs no removal at all, so the veto never has to judge \
             the measurement it depends on: {script}"
        );
        assert!(script.contains("/proc/self/mountinfo"), "{script}");
    }

    /// The positive verdict needs all of: the probe ran, its directory was
    /// visible inside, the write was refused, nothing reached the host, and
    /// both `/` and the host's home are read-only mounts.
    #[test]
    fn a_sealed_sandbox_is_proven() {
        let (_dir, probe) = prepared();
        let mounts = sealed(&probe);
        let outcome = probe.judge(
            &report(
                &probe,
                true,
                "denied",
                "sh: cannot create sentinel: Read-only file system",
                &as_pairs(&mounts),
            ),
            false,
            None,
        );
        assert!(outcome.sandboxed, "{}", outcome.summary());
        assert_eq!(outcome.root_options.as_deref(), Some("ro,relatime"));
        assert!(outcome.home_write_refusal.is_some(), "{outcome:?}");
        assert!(!outcome.wrote_through_to_host);
    }

    /// @tag safety-prompts
    /// @spec specs/Agent-Safety-Prompts.md § "Auto-accepting safety prompts"
    ///
    /// Every single-condition failure reads as "not sandboxed", with a reason
    /// that names the condition. This is the fail-closed table: the gate must
    /// never accept a safety prompt on any of these sessions.
    #[test]
    fn every_missing_condition_fails_closed() {
        let (_dir, probe) = prepared();
        let sealed_mounts = sealed(&probe);
        let rw_root = vec![
            ("/".to_string(), "rw,relatime".to_string()),
            (
                probe.host_home().display().to_string(),
                "ro,relatime".to_string(),
            ),
        ];
        let rw_home = vec![
            ("/".to_string(), "ro,relatime".to_string()),
            (
                probe.host_home().display().to_string(),
                "rw,relatime".to_string(),
            ),
        ];
        let refusal = "sh: cannot create sentinel: Read-only file system";
        let cases: Vec<(&str, SandboxProbeOutcome, &str)> = vec![
            (
                "the write was allowed",
                probe.judge(
                    &report(&probe, true, "allowed", "", &as_pairs(&sealed_mounts)),
                    false,
                    None,
                ),
                "was not refused",
            ),
            (
                "the write failed for an unrelated reason",
                probe.judge(
                    &report(
                        &probe,
                        true,
                        "denied",
                        "sh: cannot create sentinel: No space left on device",
                        &as_pairs(&sealed_mounts),
                    ),
                    false,
                    None,
                ),
                "was not refused",
            ),
            (
                "the probe directory was shadowed inside",
                probe.judge(
                    &report(&probe, false, "denied", refusal, &as_pairs(&sealed_mounts)),
                    false,
                    None,
                ),
                "is not visible from inside",
            ),
            (
                "/ is writable",
                probe.judge(
                    &report(&probe, true, "denied", refusal, &as_pairs(&rw_root)),
                    false,
                    None,
                ),
                "/ is not mounted read-only",
            ),
            (
                "the home mount is writable",
                probe.judge(
                    &report(&probe, true, "denied", refusal, &as_pairs(&rw_home)),
                    false,
                    None,
                ),
                "is not read-only inside the session",
            ),
            (
                "the mount table was never read",
                probe.judge(&report(&probe, true, "denied", refusal, &[]), false, None),
                "/ is not mounted read-only",
            ),
            (
                "the report is truncated",
                probe.judge("home_probe_visible\tyes\n", false, None),
                "did not run to completion",
            ),
            (
                // The `done` marker on its own. Every other condition is
                // satisfied, so this is the one case that isolates it: the
                // probe's shell writes the marker LAST, after the mount
                // table, so a report that carries everything but the marker
                // is a probe that was killed between the two — and a verdict
                // read off a report whose writer did not finish is not a
                // verdict. Without this case the clause could be deleted and
                // every other case would still be red for its own reason.
                "the probe was cut off after the mount table, before saying it finished",
                probe.judge(
                    &report(&probe, true, "denied", refusal, &as_pairs(&sealed_mounts))
                        .replace("done\tyes\n", ""),
                    false,
                    None,
                ),
                "did not run to completion",
            ),
            (
                "the probe overran its bound",
                probe.judge(
                    &report(&probe, true, "denied", refusal, &as_pairs(&sealed_mounts)),
                    true,
                    None,
                ),
                "did not finish within its bound",
            ),
            (
                "the probe could not be launched",
                probe.judge(
                    &report(&probe, true, "denied", refusal, &as_pairs(&sealed_mounts)),
                    false,
                    Some("No such file or directory"),
                ),
                "could not be launched",
            ),
            (
                "nothing was measured at all",
                probe.judge("", false, None),
                "did not run to completion",
            ),
        ];
        for (label, outcome, expected) in cases {
            assert!(
                !outcome.sandboxed,
                "{label}: judged sandboxed — {}",
                outcome.summary()
            );
            assert!(
                outcome.reason.contains(expected),
                "{label}: reason {:?} does not name the condition ({expected:?})",
                outcome.reason
            );
        }
    }

    /// A refusal whose write nevertheless landed on the host is the case the
    /// recorder can see and the sandbox cannot report: the probe is judged
    /// from both sides, and this one loses.
    #[test]
    fn a_refusal_whose_write_reached_the_host_is_not_a_sandbox() {
        let (_dir, probe) = prepared();
        std::fs::write(probe.home_probe_dir().join("sentinel"), b"x").expect("plant the sentinel");
        let mounts = sealed(&probe);
        let outcome = probe.judge(
            &report(
                &probe,
                true,
                "denied",
                "sh: cannot create sentinel: Read-only file system",
                &as_pairs(&mounts),
            ),
            false,
            None,
        );
        assert!(!outcome.sandboxed, "{}", outcome.summary());
        assert!(outcome.wrote_through_to_host);
        assert!(
            outcome.reason.contains("reached"),
            "reason {:?}",
            outcome.reason
        );
    }

    /// A session with no record, an unreadable record or a negative record is
    /// not sandboxed. The absence of a measurement is never a pass.
    #[test]
    fn the_session_record_is_read_back_and_fails_closed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        assert!(!session_is_sandboxed(&state), "no record");
        assert!(
            session_sandbox_status(&state)
                .expect("a missing record is not an error")
                .is_none()
        );

        let (_home_dir, probe) = prepared();
        let mounts = sealed(&probe);
        let proven = probe.judge(
            &report(
                &probe,
                true,
                "denied",
                "sh: cannot create sentinel: Read-only file system",
                &as_pairs(&mounts),
            ),
            false,
            None,
        );
        FilesystemSandboxProbe::record_on_session(&state, &proven).expect("record");
        assert!(session_is_sandboxed(&state));
        assert_eq!(
            session_sandbox_status(&state).expect("read").map(|o| o.sandboxed),
            Some(true)
        );

        let negative = probe.judge(
            &report(&probe, true, "allowed", "", &as_pairs(&mounts)),
            false,
            None,
        );
        FilesystemSandboxProbe::record_on_session(&state, &negative).expect("record");
        assert!(!session_is_sandboxed(&state));

        std::fs::write(state.join(SANDBOX_RECORD), b"{not json").expect("corrupt the record");
        assert!(!session_is_sandboxed(&state), "an unreadable record");
        assert!(session_sandbox_status(&state).is_err());
    }

    /// Run the probe for real, with no sandbox around it: the host's home is
    /// writable, so the probe reports exactly that — and cleans up after
    /// itself, leaving the home as it found it.
    #[test]
    #[cfg(unix)]
    fn an_unsandboxed_run_reports_a_writable_host_home() {
        let (_dir, probe) = prepared();
        let home_probe = probe.home_probe_dir().to_path_buf();
        assert!(home_probe.is_dir(), "the probe directory exists up front");
        let outcome = probe
            .run(
                probe.command().expect("the probe command"),
                DEFAULT_PROBE_TIMEOUT,
            )
            .expect("run the probe");
        assert!(
            !outcome.sandboxed,
            "an unsandboxed run must not be judged sandboxed: {}",
            outcome.summary()
        );
        assert!(outcome.home_probe_visible, "{}", outcome.summary());
        assert!(
            outcome.wrote_through_to_host,
            "the write really landed on the host: {}",
            outcome.summary()
        );
        assert!(
            !home_probe.exists(),
            "the probe directory is removed from the host's home afterwards"
        );
    }

    #[test]
    fn mountinfo_octal_escapes_are_decoded() {
        assert_eq!(unescape_mountinfo(r"/mnt/with\040space"), "/mnt/with space");
        assert_eq!(unescape_mountinfo(r"/plain"), "/plain");
        assert_eq!(unescape_mountinfo(r"/trailing\"), r"/trailing\");
    }
}
