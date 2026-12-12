// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The version probe's contact with a real executable (Live-Upgrades.md
//! § Versions no declaration covers, OD-20): the executable's identity, the
//! `--version` check run for real, the per-host result store, and
//! [`ExecutableProbeRunner`], which joins them to a [`ScenarioDriver`].
//!
//! What this module can show on its own is whether the executable starts and
//! answers `--version` with the version it claims. Every other declared check
//! needs the scenario run (the scenario mock, the agent in a terminal, its
//! hooks, its process tree, a quit and a resume), which the lab's driver
//! performs; a host without one reports the probe as unavailable rather than
//! passing or failing a build it did not exercise.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::declaration::LiveUpgradeDeclaration;
use crate::probe::{ProbeCheck, ProbeObservation, ProbeOutcome, ProbeRunner, ProbeUnavailable};

/// The most of a `--version` answer that is read.
const MAX_VERSION_OUTPUT: u64 = 64 * 1024;

/// An executable by identity: its canonical file's size and modification time,
/// and on Unix its device and inode, so that an install that overwrites the same
/// path (`npm i -g` behind a stable `cli.js`) is told from the file a result was
/// recorded for (Live-Upgrades.md § Detecting a pending upgrade).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ExecutableIdentity(String);

impl ExecutableIdentity {
    /// The identity of the file `path` names, links resolved.
    pub fn of(path: &Path) -> io::Result<Self> {
        let canonical = std::fs::canonicalize(path)?;
        let metadata = std::fs::metadata(&canonical)?;
        let modified = metadata
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        // The change time is the part an installer cannot set: a tarball
        // normalises modification times, and a filesystem reuses an inode at
        // once, but replacing the file moves its change time.
        #[cfg(unix)]
        let file_id = {
            use std::os::unix::fs::MetadataExt;
            format!(
                "{}:{}:{}.{}",
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec()
            )
        };
        #[cfg(not(unix))]
        let file_id = String::from("-");
        Ok(Self(format!("{}:{modified}:{file_id}", metadata.len())))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Why the `--version` check did not pass.
#[derive(Debug)]
pub enum VersionError {
    Start(io::Error),
    TimedOut(Duration),
    Exited(Option<i32>),
    /// It ran but did not name the expected version.
    WrongVersion {
        expected: String,
        output: String,
    },
}

impl std::fmt::Display for VersionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VersionError::Start(error) => write!(f, "could not start: {error}"),
            VersionError::TimedOut(after) => write!(f, "timed out after {after:?}"),
            VersionError::Exited(code) => write!(f, "exited with status {code:?}"),
            VersionError::WrongVersion { expected, output } => write!(
                f,
                "did not report version {} (said: {})",
                echoed(expected),
                echoed(output.trim())
            ),
        }
    }
}

/// The most of a text a [`VersionError`] repeats, in characters of the
/// escaped text.
const ECHOED_CHARS: usize = 200;

/// `text` as an error message may repeat it: printable characters as they
/// are, and each control character (C0, ESC among them, DEL and C1) written
/// as `\xNN`, at most [`ECHOED_CHARS`] characters in all, never cutting an
/// escape in two.
///
/// The executable under probe wrote the text, and the message reaches
/// terminals and logs: a raw `ESC ] 0 ; … BEL` there would retitle the
/// terminal that shows it, and `ESC [ 2 J` would clear it.
fn echoed(text: &str) -> String {
    use std::fmt::Write as _;
    let mut echoed = String::new();
    let mut length = 0;
    for c in text.chars() {
        let width = if c.is_control() { 4 } else { 1 };
        if length + width > ECHOED_CHARS {
            break;
        }
        length += width;
        if c.is_control() {
            // Every control character is below U+00A0, so two hex digits name
            // it; writing to a `String` cannot fail.
            let _ = write!(echoed, "\\x{:02x}", u32::from(c));
        } else {
            echoed.push(c);
        }
    }
    echoed
}

impl std::error::Error for VersionError {}

/// Runs `executable --version` and checks that it names `expected`.
///
/// The executable runs in a scratch home with the environment dropped (only
/// `PATH`, so an interpreter is found), no input and its own process group, so
/// a probe never reads the host's configuration or credentials and a program
/// that never answers is ended, with what it started, at `timeout`.
pub fn run_version(
    executable: &Path,
    expected: &str,
    timeout: Duration,
) -> Result<String, VersionError> {
    let home = ScratchHome::create().map_err(VersionError::Start)?;
    let mut command = std::process::Command::new(executable);
    command
        .arg("--version")
        .env_clear()
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join(".config"))
        .env("XDG_DATA_HOME", home.path().join(".local/share"))
        .env("XDG_CACHE_HOME", home.path().join(".cache"))
        .env("LANG", "C")
        .env("TERM", "dumb")
        .env("NO_COLOR", "1")
        .current_dir(home.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(VersionError::Start)?;
    let stdout = child.stdout.take();
    let (sender, receiver) = std::sync::mpsc::channel();
    // The reader ends when every holder of the pipe has. It is not joined: a
    // descendant that left the process group could hold the pipe for good.
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(stdout) = stdout {
            let _ = stdout.take(MAX_VERSION_OUTPUT).read_to_end(&mut bytes);
        }
        let _ = sender.send(String::from_utf8_lossy(&bytes).into_owned());
    });

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= timeout => {
                end_group(&mut child);
                return Err(VersionError::TimedOut(timeout));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => {
                end_group(&mut child);
                return Err(VersionError::Start(error));
            }
        }
    };
    // Whatever the executable left running is ended with it, so a "successful"
    // run leaks nothing, and the pipe closes for the reader.
    signal_group(child.id());
    let output = receiver.recv_timeout(DRAIN_GRACE).unwrap_or_default();
    if !status.success() {
        return Err(VersionError::Exited(status.code()));
    }
    if mentions_version(&output, expected) {
        Ok(output)
    } else {
        Err(VersionError::WrongVersion {
            expected: expected.to_string(),
            output,
        })
    }
}

/// How long the output is waited for after the executable exited and its
/// group was ended.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// Whether `output` names `expected` as a whole version: not inside a longer
/// one (`2.1.4` is not in `12.1.40`, `2.1.40` or `2.1.4-beta`), allowing a `v`
/// before it and sentence punctuation after it. An empty `expected` names
/// nothing.
fn mentions_version(output: &str, expected: &str) -> bool {
    !expected.is_empty()
        && output.match_indices(expected).any(|(start, _)| {
            starts_a_version(&output[..start]) && ends_a_version(&output[start + expected.len()..])
        })
}

/// Whether text ending in `before` leaves a version free to start here.
fn starts_a_version(before: &str) -> bool {
    let mut previous = before.chars().rev();
    match previous.next() {
        None => true,
        // `v1.19.4`, but not the end of a word such as `dev1.19.4`.
        Some('v' | 'V') => previous.next().is_none_or(|c| !c.is_ascii_alphanumeric()),
        Some(c) => !(c.is_ascii_alphanumeric() || c == '.'),
    }
}

/// Whether text starting with `after` leaves a version free to end here.
fn ends_a_version(after: &str) -> bool {
    let mut next = after.chars();
    match next.next() {
        None => true,
        Some(c) if c.is_ascii_alphanumeric() => false,
        // `2.1.40` and `2.1.4.1` go on; a full stop closing a sentence does not.
        Some('.') => !next.next().is_some_and(|c| c.is_ascii_digit()),
        // `2.1.4-beta` is another version.
        Some('-') => !next.next().is_some_and(|c| c.is_ascii_alphanumeric()),
        Some(_) => true,
    }
}

/// Ends the child and everything it started in its process group, and reaps it.
fn end_group(child: &mut std::process::Child) {
    signal_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// Sends SIGKILL to the process group the probe created for the child with
/// `process_group(0)` (its group id is the child's pid).
///
/// The group is signalled right after the child was started, or just after it
/// was reaped: the kernel does not give a pid to a new process while a process
/// group of that id has members, and a group with none is a harmless `ESRCH`.
fn signal_group(pid: u32) {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(pid) {
        if pid > 1 {
            // SAFETY: `kill(2)` with a negative pid signals a process group;
            // this one is the group the probe made for its own child.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// A scratch home removed when dropped.
pub(crate) struct ScratchHome(PathBuf);

impl ScratchHome {
    /// Creates the directory, owner-only, and fails if the name is taken, so a
    /// directory (or a link) someone else planted is never used.
    pub(crate) fn create() -> io::Result<Self> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "probe-home-{}-{nanos}-{serial}",
            std::process::id()
        ));
        // Only the unix-only `mode` call below mutates it.
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path)?;
        Ok(Self(path))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What the scenario run showed, beyond the version (the fields of
/// [`ProbeObservation`] that need the agent running).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScenarioObservation {
    pub turn_end_fired: bool,
    pub tool_is_relay_child: bool,
    /// `None` when the scenario had no sub-agent to report.
    pub sub_agent_reported: Option<bool>,
    pub background_seen: bool,
    pub watcher_seen: bool,
    pub quit_exits: bool,
    pub resume_restores_history: bool,
    /// The checks this driver could not exercise for this agent (see
    /// [`ProbeObservation::unavailable`]). The readings above for them mean
    /// nothing.
    pub unavailable: Vec<ProbeUnavailable>,
}

/// Runs the new executable (which reports `version`) through the scenario files
/// against the scenario mock, in a scratch home and workspace, and reports what
/// the declared signals showed. The lab implements it (a terminal, the mock, the agent's hooks, its
/// process tree); an implementation that cannot run answers
/// [`ProbeUnavailable`].
pub trait ScenarioDriver {
    fn run(
        &self,
        executable: &Path,
        declaration: &LiveUpgradeDeclaration,
        version: &str,
    ) -> Result<ScenarioObservation, ProbeUnavailable>;
}

/// The probe's runner: the real `--version` check, then the scenario driver for
/// the rest. Without a driver a build that answers `--version` is
/// [`ProbeCheck::ScenarioRun`] unavailable.
pub struct ExecutableProbeRunner<D> {
    driver: Option<D>,
    version_timeout: Duration,
}

impl<D: ScenarioDriver> ExecutableProbeRunner<D> {
    pub fn with_driver(driver: D, version_timeout: Duration) -> Self {
        Self {
            driver: Some(driver),
            version_timeout,
        }
    }

    pub fn without_driver(version_timeout: Duration) -> Self {
        Self {
            driver: None,
            version_timeout,
        }
    }
}

impl<D: ScenarioDriver> ProbeRunner for ExecutableProbeRunner<D> {
    fn observe(
        &self,
        executable: &Path,
        declaration: &LiveUpgradeDeclaration,
        version: &str,
    ) -> Result<ProbeObservation, ProbeUnavailable> {
        match run_version(executable, version, self.version_timeout) {
            Ok(_) => {}
            // The host could not start it (no scratch space, no process slot, a
            // file that is not there yet): that says nothing about the
            // executable, so it is not a verdict and is not cached.
            Err(VersionError::Start(error)) => {
                return Err(ProbeUnavailable {
                    check: ProbeCheck::VersionAnswers,
                    reason: format!("could not run `--version`: {error}"),
                });
            }
            // It started and did not answer correctly or in time: the first
            // check failed, the rest is not exercised, and `evaluate` names it.
            Err(_) => {
                return Ok(ProbeObservation {
                    version_answers: false,
                    turn_end_fired: false,
                    tool_is_relay_child: false,
                    sub_agent_reported: None,
                    background_seen: false,
                    watcher_seen: false,
                    quit_exits: false,
                    resume_restores_history: false,
                    unavailable: Vec::new(),
                });
            }
        }
        let driver = self.driver.as_ref().ok_or_else(|| ProbeUnavailable {
            check: ProbeCheck::ScenarioRun,
            reason: "this host has no scenario driver to run the executable through".into(),
        })?;
        let shown = driver.run(executable, declaration, version)?;
        Ok(ProbeObservation {
            version_answers: true,
            turn_end_fired: shown.turn_end_fired,
            tool_is_relay_child: shown.tool_is_relay_child,
            sub_agent_reported: shown.sub_agent_reported,
            background_seen: shown.background_seen,
            watcher_seen: shown.watcher_seen,
            quit_exits: shown.quit_exits,
            resume_restores_history: shown.resume_restores_history,
            unavailable: shown.unavailable,
        })
    }
}

/// The host's probe results, one JSON file keyed by identity. A file that
/// cannot be read is an empty store. A write re-reads the file and adds to it, so
/// two processes keep each other's results (a result recorded twice is the same
/// result), and replaces it whole (written beside it, owner-only, then renamed),
/// so a crash never leaves half a file. Entries this build does not understand
/// (a newer build wrote them) are kept as they are.
#[derive(Debug)]
pub struct ProbeStore {
    path: PathBuf,
    results: BTreeMap<String, serde_json::Value>,
}

impl ProbeStore {
    /// The store in `path`; empty if it does not exist or does not parse.
    pub fn open(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            results: read_results(path),
        }
    }

    /// The recorded outcome for `identity`. An answer this build does not
    /// know is not one.
    pub fn get(&self, identity: &str) -> Option<ProbeOutcome> {
        self.results
            .get(identity)
            .and_then(serde_json::Value::as_str)
            .and_then(parse_outcome)
    }

    /// Records `outcome`. Only a verdict is recorded: an unavailable probe is
    /// not one. A failure to write loses the cache, never the result.
    pub fn put(&mut self, identity: &str, outcome: &ProbeOutcome) {
        let Some(text) = outcome_text(outcome) else {
            return;
        };
        // Add to what another process may have written since this one opened.
        let mut merged = read_results(&self.path);
        merged.insert(identity.to_string(), serde_json::Value::String(text));
        self.results = merged;
        // This crate has no logger, and a store that cannot be written only
        // loses its cache: the result is still returned to the caller.
        let _ = self.write();
    }

    fn write(&self) -> io::Result<()> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut name = self.path.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{}-{serial}.tmp", std::process::id()));
        let temporary = self.path.with_file_name(name);
        write_private(
            &temporary,
            serde_json::to_string_pretty(&self.results)?.as_bytes(),
        )?;
        std::fs::rename(&temporary, &self.path).inspect_err(|_| {
            let _ = std::fs::remove_file(&temporary);
        })
    }
}

fn read_results(path: &Path) -> BTreeMap<String, serde_json::Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn outcome_text(outcome: &ProbeOutcome) -> Option<String> {
    match outcome {
        ProbeOutcome::Tested => Some("tested".to_string()),
        ProbeOutcome::Probed => Some("probed".to_string()),
        ProbeOutcome::Failed { check } => Some(format!("failed:{}", check.name())),
        ProbeOutcome::Unavailable { .. } => None,
    }
}

fn parse_outcome(text: &str) -> Option<ProbeOutcome> {
    match text {
        "tested" => Some(ProbeOutcome::Tested),
        "probed" => Some(ProbeOutcome::Probed),
        _ => {
            let name = text.strip_prefix("failed:")?;
            ProbeCheck::ALL
                .iter()
                .find(|check| check.name() == name)
                .map(|&check| ProbeOutcome::Failed { check })
        }
    }
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    // `create_new` (O_EXCL) never follows a link someone planted at this name.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    std::fs::write(path, bytes)
}
