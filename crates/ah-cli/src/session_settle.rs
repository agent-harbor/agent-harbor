// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What Agent Harbor reads and checks when a session **settles**, beyond its
//! exit status (`specs/Sub-Session-Reporting.md` § "How the result reaches the
//! parent"):
//!
//! - the agent's own report, from `$AH_SESSION_REPORT_FILE`
//!   ([`read_report_file`]) — the file first, the final-message capture only
//!   when it is absent;
//! - the facts it can observe that qualify the agent's claim, which become the
//!   report's **Agent Harbor annotations** ([`ReportAnnotation`]): work left
//!   uncommitted in the session's working copy ([`check_working_copy`]), a
//!   report file that was asked for and never written, and a background job
//!   that outlived the session ([`surviving_session_processes`]);
//! - the cause of a failure when the agent's output names one — a provider
//!   usage limit and its reset time ([`usage_limit_cause`]).
//!
//! ## Everything here runs outside the sandbox, on what a sandboxed agent wrote
//!
//! The settlement is Agent Harbor's own process, unsandboxed, reading a file
//! and a working copy the agent controlled. Two confused-deputy paths follow,
//! and both are closed here rather than trusted away:
//!
//! - the report file could be a symbolic or hard link to a file the sandbox
//!   could not read; copying it into the report would hand that file to
//!   whoever reads the report. So only a regular file with one link, opened
//!   without following a final symlink, inside an artifacts directory that is
//!   not itself a symlink, is read.
//! - the working copy's `.git/config` could name an `fsmonitor` hook or a
//!   filter driver, which `git status` would execute outside the sandbox. So
//!   the check runs git with the hook and system/global configuration off, and
//!   declines (saying so) for a repository that configures a filter driver.

use ah_process_output::ReliableOutput;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

/// How many lines of an agent's report the stored report keeps.
pub const REPORT_LINES: usize = 200;

/// How many bytes of an agent's report the stored report keeps.
pub const REPORT_BYTES: usize = 16 * 1024;

/// What the settlement found at `$AH_SESSION_REPORT_FILE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReportFile {
    /// The agent wrote a report. `text` is inert and bounded to its first
    /// [`REPORT_LINES`] lines and [`REPORT_BYTES`] bytes; `truncated` says
    /// whether anything was cut.
    Written {
        /// The report, as stored.
        text: String,
        /// Whether the file held more than was kept.
        truncated: bool,
    },
    /// No file, or one holding only whitespace (the launcher may create it
    /// empty).
    Absent,
    /// A file is there and was deliberately not read; the reason is
    /// substrate-authored.
    Refused(String),
}

/// Read the agent's report out of `path`. See the module docs for why a link
/// is refused.
///
/// The **head** of a long report is kept, not its tail: the report's contract
/// puts the `outcome:` line first, and the spec's other sections follow it in
/// order (`specs/Sub-Session-Reporting.md` § "What the sub-session is told").
/// That differs on purpose from the final-message capture, which keeps the
/// tail of a free-form message because that is where an agent says what is
/// left.
#[must_use]
pub fn read_report_file(path: &Path) -> ReportFile {
    read_report_file_before_open(path, || {})
}

fn read_report_file_before_open(path: &Path, before_open: impl FnOnce()) -> ReportFile {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return ReportFile::Absent,
        Err(error) => {
            return ReportFile::Refused(format!(
                "the report file {} could not be inspected: {error}",
                path.display()
            ));
        }
    };
    if let Some(dir) = path.parent() {
        if std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return ReportFile::Refused(format!(
                "the artifacts directory {} is a symbolic link, so its report was not read",
                dir.display()
            ));
        }
    }
    if !metadata.file_type().is_file() {
        return ReportFile::Refused(format!(
            "the report file {} is not a regular file{}, so it was not read",
            path.display(),
            if metadata.file_type().is_symlink() {
                " (it is a symbolic link)"
            } else {
                ""
            }
        ));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // Between the `symlink_metadata` above and this open, the name could
        // be swapped for a link; `O_NOFOLLOW` refuses one at open time.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    before_open();
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) => {
            return ReportFile::Refused(format!(
                "the report file {} could not be opened: {error}",
                path.display()
            ));
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        match file.metadata() {
            Ok(opened) if !opened.is_file() => {
                return ReportFile::Refused(format!(
                    "the report file {} is not a regular file, so it was not read",
                    path.display()
                ));
            }
            Ok(opened) if opened.nlink() > 1 => {
                return ReportFile::Refused(format!(
                    "the report file {} has {} hard links, so it may be another file and was \
                     not read",
                    path.display(),
                    opened.nlink()
                ));
            }
            Ok(_) => {}
            Err(error) => {
                return ReportFile::Refused(format!(
                    "the report file {} could not be inspected: {error}",
                    path.display()
                ));
            }
        }
    }
    // One byte past the bound, so a file of exactly the bound is not reported
    // as truncated.
    let mut bytes = Vec::new();
    if let Err(error) = file.take(REPORT_BYTES as u64 + 1).read_to_end(&mut bytes) {
        return ReportFile::Refused(format!(
            "the report file {} could not be read: {error}",
            path.display()
        ));
    }
    let mut truncated = bytes.len() > REPORT_BYTES;
    bytes.truncate(REPORT_BYTES);
    let text = crate::session_report::inert_text(&String::from_utf8_lossy(&bytes));
    let lines: Vec<&str> = text.lines().collect();
    truncated |= lines.len() > REPORT_LINES;
    let text = lines[..lines.len().min(REPORT_LINES)].join("\n");
    let text = text.trim().to_string();
    if text.is_empty() {
        return ReportFile::Absent;
    }
    ReportFile::Written { text, truncated }
}

/// Where the stored report's agent-written section came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConclusionSource {
    /// `$AH_SESSION_REPORT_FILE`.
    ReportFile,
    /// The agent's final message, recovered from the detached log.
    FinalMessage,
}

/// One thing Agent Harbor observed at settle that qualifies the agent's
/// account. **Substrate-authored**: never the agent's words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportAnnotation {
    /// What kind of observation this is, e.g. `uncommitted-changes`.
    pub kind: String,
    /// The full sentence, for the report.
    pub text: String,
    /// A few words, for the one-line `session.finished` summary.
    pub label: String,
}

/// `uncommitted-changes`.
pub const ANNOTATION_UNCOMMITTED: &str = "uncommitted-changes";
/// `working-copy-unchecked`.
pub const ANNOTATION_WORKING_COPY_UNCHECKED: &str = "working-copy-unchecked";
/// An execution failure known to precede the agent.
pub const ANNOTATION_NOT_STARTED: &str = "agent-not-started";
/// `missing-report-file`.
pub const ANNOTATION_MISSING_REPORT: &str = "missing-report-file";
/// `report-file-refused`.
pub const ANNOTATION_REPORT_REFUSED: &str = "report-file-refused";
/// `background-job`.
pub const ANNOTATION_BACKGROUND_JOB: &str = "background-job";

/// The state of a working copy at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingCopyState {
    /// The repository's top level.
    pub repository: PathBuf,
    /// Every path `git status` lists — modified, staged, deleted, untracked —
    /// relative to `repository`.
    pub uncommitted: Vec<String>,
}

/// The most paths a launch-time baseline keeps.
pub const BASELINE_MAX_PATHS: usize = 2000;

/// `git` with nothing that could execute code from the repository's own
/// configuration, and with no inherited environment that could point it at
/// another repository.
fn hardened_git(dir: &Path) -> Command {
    let mut command = Command::new("git");
    for inherited in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_ATTR_SOURCE",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_EXTERNAL_DIFF",
    ] {
        command.env_remove(inherited);
    }
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.attributesFile=/dev/null",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.untrackedCache=false",
        ])
        .arg("-C")
        .arg(dir)
        .stdin(std::process::Stdio::null());
    command
}

/// Inspect a private copy of the index with no repository-local configuration
/// or info/attributes. GIT_ATTR_SOURCE alone does not disable info/attributes;
/// a process still running could install both a driver and that file after the
/// preflight check. Only object storage and the working tree are shared here.
fn isolated_status_command(
    path: &Path,
    root: &Path,
) -> Result<(Command, tempfile::TempDir), String> {
    let resolve = |args: &[&str]| -> Result<String, String> {
        let output = hardened_git(path)
            .args(args)
            .reliable_output()
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err("git could not resolve the working copy metadata".into());
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .trim_end_matches(['\r', '\n'])
            .to_string())
    };
    let index = resolve(&["rev-parse", "--path-format=absolute", "--git-path", "index"])?;
    let objects = resolve(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "objects",
    ])?;
    let exclude = resolve(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "info/exclude",
    ])?;
    let format = resolve(&["rev-parse", "--show-object-format"])?;
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let dir = tempfile::Builder::new()
        .prefix("git-inspection-")
        .tempdir_in(root)
        .map_err(|error| error.to_string())?;
    let prepare = || -> std::io::Result<()> {
        std::fs::create_dir(dir.path().join("refs"))?;
        std::fs::create_dir(dir.path().join("objects"))?;
        std::fs::create_dir(dir.path().join("info"))?;
        match std::fs::copy(&exclude, dir.path().join("info/exclude")) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let config = match format.as_str() {
            "sha1" => "[core]\nrepositoryformatversion = 0\nbare = false\n",
            "sha256" => {
                "[core]\nrepositoryformatversion = 1\nbare = false\n[extensions]\nobjectFormat = sha256\n"
            }
            _ => return Err(std::io::Error::other("unsupported git object format")),
        };
        std::fs::write(dir.path().join("config"), config)?;
        let head = resolve(&["rev-parse", "--verify", "HEAD"])
            .unwrap_or_else(|_| "ref: refs/heads/inspection".into());
        std::fs::write(dir.path().join("HEAD"), format!("{head}\n"))?;
        match std::fs::File::open(index) {
            Ok(mut source) => {
                // Git rechecks contents when cached file stat data is as new
                // as the index. A fresh copy timestamp would hide those edits.
                let modified = source.metadata()?.modified()?;
                let mut copied = std::fs::File::create(dir.path().join("index"))?;
                std::io::copy(&mut source, &mut copied)?;
                copied.set_times(std::fs::FileTimes::new().set_modified(modified))?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Ok(())
    };
    prepare().map_err(|error| format!("could not prepare safe git inspection: {error}"))?;
    let mut command = hardened_git(path);
    // Preserve status semantics, never executable configuration. In particular
    // fsmonitor, hooksPath, attributesFile, sshCommand and filter.* are absent.
    // Values are separate argv elements, not text interpolated into a config.
    for key in [
        "core.filemode",
        "core.ignorecase",
        "core.symlinks",
        "core.precomposeunicode",
        "core.autocrlf",
        "core.eol",
        "core.safecrlf",
        "core.checkstat",
        "core.trustctime",
        "core.ignorestat",
        "core.excludesfile",
    ] {
        let output = hardened_git(path)
            .args(["config", "--path", "--get", key])
            .reliable_output()
            .map_err(|error| error.to_string())?;
        if output.status.success() {
            let value = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
            command.arg("-c").arg(format!("{key}={}", value.trim_end_matches('\n')));
        } else if output.status.code() != Some(1) {
            return Err(format!("git could not read safe status setting {key}"));
        }
    }
    command
        .arg("--git-dir")
        .arg(dir.path())
        .env("GIT_WORK_TREE", path)
        .env("GIT_OBJECT_DIRECTORY", objects);
    Ok((command, dir))
}

/// What `git status` says is uncommitted in the working copy at `path`, or why
/// it was not checked (substrate-authored).
///
/// Submodules are compared by the commit they are at (`--ignore-submodules=dirty`):
/// a submodule moved to a new commit is listed, uncommitted edits inside one
/// are not, because reading them would run git inside each submodule with that
/// submodule's own configuration.
pub fn check_working_copy(path: &Path) -> Result<WorkingCopyState, String> {
    let root = crate::session_report::reports_dir().map_err(|error| error.to_string())?;
    check_working_copy_in(path, &root)
}

/// Inspect using a launch-resolved scratch directory, independent of environment.
pub fn check_working_copy_in(path: &Path, root: &Path) -> Result<WorkingCopyState, String> {
    check_working_copy_before_status(path, root, || {})
}

fn check_working_copy_before_status(
    path: &Path,
    root: &Path,
    before_status: impl FnOnce(),
) -> Result<WorkingCopyState, String> {
    if !path.is_dir() {
        return Err(format!(
            "the working copy {} no longer exists",
            path.display()
        ));
    }
    let run = |args: &[&str]| -> Result<std::process::Output, String> {
        hardened_git(path)
            .args(args)
            .reliable_output()
            .map_err(|error| format!("git could not be run in {}: {error}", path.display()))
    };
    let toplevel = run(&["rev-parse", "--show-toplevel"])?;
    if !toplevel.status.success() {
        return Err(format!("{} is not a git working copy", path.display()));
    }
    let repository =
        PathBuf::from(String::from_utf8_lossy(&toplevel.stdout).trim_end_matches(['\n', '\r']));
    // Reading configuration executes nothing. A filter driver is the one thing
    // `git status` would run from it that the flags above cannot switch off by
    // name, because its name is the repository's choice.
    let filters = run(&["config", "--get-regexp", r"^filter\."])?;
    if filters.status.success() && !filters.stdout.is_empty() {
        return Err(format!(
            "the repository {} configures a git filter driver, which Agent Harbor does not run \
             outside the sandbox, so its working copy was not checked",
            repository.display()
        ));
    }
    before_status();
    let (mut status_command, _inspection) = isolated_status_command(&repository, root)?;
    let status = status_command
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=dirty",
        ])
        .reliable_output()
        .map_err(|error| format!("git status could not run: {error}"))?;
    if !status.status.success() {
        return Err(format!(
            "git status failed in {}: {}",
            repository.display(),
            crate::session_report::inert_text(String::from_utf8_lossy(&status.stderr).trim())
        ));
    }
    Ok(WorkingCopyState {
        repository,
        uncommitted: parse_porcelain_z(&status.stdout),
    })
}

/// The paths of `git status --porcelain=v1 -z`: `XY path\0`, where a rename or
/// copy is followed by its original path as one more field.
fn parse_porcelain_z(output: &[u8]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut fields = output.split(|byte| *byte == 0).filter(|field| !field.is_empty());
    while let Some(entry) = fields.next() {
        if entry.len() < 4 {
            continue;
        }
        let (code, path) = entry.split_at(3);
        paths.push(String::from_utf8_lossy(path).into_owned());
        if matches!(code[0], b'R' | b'C') {
            fields.next();
        }
    }
    paths
}

/// A process that was still running when its session settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurvivingProcess {
    /// Its pid.
    pub pid: u32,
    /// Its kernel name (`comm`, at most 15 bytes), made inert.
    pub name: String,
}

/// Processes of the session `session_id` that are still running: every live,
/// non-zombie process whose environment carries `AH_SESSION_ID=<session_id>` —
/// the variable the recorder gives the agent, which everything the agent
/// starts inherits — other than this process, its ancestors, and any process
/// running a binary from the directory this one was installed in (a daemon,
/// monitor or proxy an `ah` command started is not the agent's job).
///
/// `None` where this cannot be observed: only Linux's `/proc` exposes another
/// process's environment. A process that cleared or replaced `AH_SESSION_ID`,
/// or that runs as another user, is not seen.
#[must_use]
pub fn surviving_session_processes(session_id: &str) -> Option<Vec<SurvivingProcess>> {
    #[cfg(target_os = "linux")]
    {
        Some(linux_surviving_session_processes(
            Path::new("/proc"),
            session_id,
        ))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = session_id;
        None
    }
}

#[cfg(target_os = "linux")]
fn linux_surviving_session_processes(proc_root: &Path, session_id: &str) -> Vec<SurvivingProcess> {
    let needle = format!("AH_SESSION_ID={session_id}");
    // Agent Harbor's own binaries are installed side by side; a process
    // running one of them (a daemon, a monitor, a proxy an `ah` command
    // started) is infrastructure, not the agent's job.
    let own_dir = std::fs::read_link(proc_root.join("self").join("exe"))
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let mut excluded = std::collections::BTreeSet::new();
    let mut pid = std::process::id();
    // This process and its ancestors: the recorder that ran the agent carries
    // the session's environment too.
    while pid > 1 && excluded.insert(pid) {
        match linux_parent_pid(proc_root, pid) {
            Some(parent) => pid = parent,
            None => break,
        }
    }
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        if excluded.contains(&pid) {
            continue;
        }
        let dir = entry.path();
        let Ok(environ) = std::fs::read(dir.join("environ")) else {
            continue;
        };
        if !environ.split(|byte| *byte == 0).any(|var| var == needle.as_bytes()) {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(dir.join("stat")) else {
            continue;
        };
        // `pid (comm) S ppid …`; the state follows the last `)`.
        if stat.rsplit_once(") ").is_some_and(|(_, rest)| rest.starts_with('Z')) {
            continue;
        }
        if let (Some(own_dir), Ok(exe)) = (own_dir.as_deref(), std::fs::read_link(dir.join("exe")))
        {
            if exe.parent() == Some(own_dir) {
                continue;
            }
        }
        let name = std::fs::read_to_string(dir.join("comm")).unwrap_or_default();
        found.push(SurvivingProcess {
            pid,
            name: crate::session_report::inert_text(name.trim()),
        });
    }
    found.sort_by_key(|process| process.pid);
    found
}

#[cfg(target_os = "linux")]
fn linux_parent_pid(proc_root: &Path, pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    stat.rsplit_once(") ")?.1.split_whitespace().nth(1)?.parse().ok()
}

/// Preserve AH's own observation before the recorder destroys the evidence.
/// This writes the existing AH report, outside the agent-writable artifacts
/// grant; final settlement merges this annotation, never agent-written files.
pub fn observe_before_teardown(dir: &Path, session_id: &str) {
    let Some(survivors) = surviving_session_processes(session_id) else {
        return;
    };
    if survivors.is_empty() {
        return;
    }
    preserve_annotations(
        dir,
        session_id,
        annotate(&SettleObservations {
            survivors: Some(&survivors),
            ..Default::default()
        }),
    );
}

/// Save a trusted exec failure before outer settlement loses its launch stage.
pub fn observe_agent_not_started(dir: &Path, session_id: &str) {
    preserve_annotations(
        dir,
        session_id,
        annotate(&SettleObservations {
            agent_never_started: true,
            ..Default::default()
        }),
    );
}

/// Persist observations from a trusted owner, outside the artifacts grant.
fn preserve_annotations(dir: &Path, session_id: &str, notes: Vec<ReportAnnotation>) {
    let result = (|| -> anyhow::Result<()> {
        let mut report = crate::session_report::load_report(dir, session_id)?;
        report.annotations.retain(|note| !notes.iter().any(|new| new.kind == note.kind));
        report.annotations.extend(notes);
        crate::session_report::store_report(dir, &report)?;
        Ok(())
    })();
    if let Err(error) = result {
        tracing::warn!(%error, session_id, "could not preserve pre-teardown process observation");
    }
}

/// The sandbox helper's private lifecycle pipe preserves observations before
/// namespace teardown. These PIDs are explicitly in the workload namespace.
#[cfg(target_os = "linux")]
pub(crate) fn sandbox_workload_observer(
    dir: PathBuf,
    session_id: String,
) -> (
    sandbox_core::process::workload_observation::WorkloadObserver,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use sandbox_core::process::workload_observation::WorkloadObservation;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };
    let started = Arc::new(AtomicBool::new(false));
    let seen_started = started.clone();
    let survivors = Mutex::new(Vec::new());
    let observer = Arc::new(move |event| match event {
        WorkloadObservation::Started => {
            seen_started.store(true, Ordering::SeqCst);
        }
        WorkloadObservation::NotStarted => observe_agent_not_started(&dir, &session_id),
        WorkloadObservation::Survivor { pid, name } => {
            if let Ok(mut survivors) = survivors.lock() {
                survivors.push(SurvivingProcess {
                    pid,
                    name: crate::session_report::inert_text(&name),
                });
            }
        }
        WorkloadObservation::ObservedExit => {
            if let Ok(survivors) = survivors.lock() {
                let mut notes = annotate(&SettleObservations {
                    survivors: Some(&survivors),
                    ..Default::default()
                });
                for note in &mut notes {
                    note.text.push_str(" (PIDs are in the workload namespace)");
                }
                preserve_annotations(&dir, &session_id, notes);
            }
        }
    });
    (observer, started)
}

/// A preflight failure is a substrate fact, not an inference from agent text.
/// Disarm when handing execution to a substrate that may run the agent. A
/// successful exec replaces the image and does not drop this guard.
pub(crate) struct LaunchPreparation {
    report: Option<(PathBuf, String)>,
    /// Raised at the handoff, for whoever settles the launch's session from
    /// its result (`crate::agent::connector_session::RunSettlement`).
    started: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl LaunchPreparation {
    pub(crate) fn new(dir: Option<PathBuf>, session_id: Option<String>) -> Self {
        Self {
            report: dir.zip(session_id),
            started: None,
        }
    }
    /// Also raise `started` at the handoff.
    pub(crate) fn raising_at_handoff(
        mut self,
        started: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        self.started = Some(started);
        self
    }
    pub(crate) fn handoff(&mut self) {
        self.report = None;
        if let Some(started) = &self.started {
            started.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

impl Drop for LaunchPreparation {
    fn drop(&mut self) {
        if let Some((dir, id)) = &self.report {
            observe_agent_not_started(dir, id);
        }
    }
}

/// The provider usage limit a failed session's terminal output names, as a
/// cause: `usage limit reached: <the provider's notice>`, or `None`.
///
/// The **last** such line of `log_tail` wins — it is the one closest to the
/// end of the run. A line must *begin* with the provider's notice (after the
/// `ERROR: ` / `Error: ` / `API Error: ` wrappers, see
/// `ah_agents::acp_session::usage_limit_text`) and mention a limit, usage or
/// credits, so a notice quoted inside prose — this repository's own tests
/// quote several — is not a cause. Only a run that already failed is
/// classified; this names its cause, it never fails a run.
#[must_use]
pub fn usage_limit_cause(log_tail: &str) -> Option<String> {
    log_tail.lines().rev().find_map(|line| {
        let line = crate::session_report::inert_text(line);
        let mut text = line.trim();
        for wrapper in ["Error: ", "ERROR: "] {
            text = text.strip_prefix(wrapper).unwrap_or(text);
        }
        let text = text.strip_prefix("Usage limit reached: ").unwrap_or(text);
        let notice = ah_agents::acp_session::usage_limit_text(text)?;
        let lower = notice.to_ascii_lowercase();
        (lower.contains("limit") || lower.contains("usage") || lower.contains("credits"))
            .then(|| format!("usage limit reached: {}", notice.trim()))
    })
}

/// What [`annotate`] is given.
#[derive(Debug, Default)]
pub struct SettleObservations<'a> {
    /// The outcome the agent's report states, if it states one.
    pub reported_outcome: Option<ah_notification_routing::ReportedOutcome>,
    /// The working copy now, or why it could not be checked. `None` when the
    /// session has no working copy to check.
    pub working_copy: Option<&'a Result<WorkingCopyState, String>>,
    /// The paths that were already uncommitted when the session started.
    pub baseline: &'a [String],
    /// Whether the session was asked to write a report file (a sub-session).
    pub report_expected: bool,
    /// A trusted launch observer saw exec fail before the agent ran.
    pub agent_never_started: bool,
    /// Where the report file is, for the annotation's wording.
    pub report_path: Option<&'a Path>,
    /// What was found there.
    pub report_file: Option<&'a ReportFile>,
    /// Processes of the session still running at settle; `None` where that
    /// cannot be observed.
    pub survivors: Option<&'a [SurvivingProcess]>,
    /// Whether the agent itself said it terminated background work when its
    /// turn ended (Claude Code's print-mode diagnostic).
    pub background_terminated: bool,
}

/// Agent Harbor's annotations for one settlement.
#[must_use]
pub fn annotate(observations: &SettleObservations<'_>) -> Vec<ReportAnnotation> {
    let mut annotations = Vec::new();
    match observations.working_copy {
        Some(Ok(state)) if !state.uncommitted.is_empty() => {
            let count = state.uncommitted.len();
            let new = state
                .uncommitted
                .iter()
                .filter(|path| !observations.baseline.contains(path))
                .count();
            let files = |n: usize| format!("{n} uncommitted file{}", if n == 1 { "" } else { "s" });
            let claim = observations
                .reported_outcome
                .map(|outcome| format!("outcome says {outcome}; "))
                .unwrap_or_default();
            let baseline = if new == count {
                String::new()
            } else {
                format!(
                    " ({} of them already uncommitted when the session started)",
                    count - new
                )
            };
            let shown: Vec<String> =
                state.uncommitted.iter().take(10).map(|path| format!("{path:?}")).collect();
            annotations.push(ReportAnnotation {
                kind: ANNOTATION_UNCOMMITTED.to_string(),
                text: format!(
                    "{claim}the working copy has {}{baseline} in the repository {}: agent-supplied path names: {}{}",
                    files(count),
                    state.repository.display(),
                    shown.join(", "),
                    if count > shown.len() {
                        format!(", and {} more", count - shown.len())
                    } else {
                        String::new()
                    },
                ),
                label: format!("{} in {}", files(count), state.repository.display()),
            });
        }
        Some(Err(reason)) => annotations.push(ReportAnnotation {
            kind: ANNOTATION_WORKING_COPY_UNCHECKED.to_string(),
            text: format!("uncommitted changes were not checked: {reason}"),
            label: "working copy not checked".to_string(),
        }),
        _ => {}
    }
    match observations.report_file {
        Some(ReportFile::Absent) | None if observations.agent_never_started => {
            annotations.push(ReportAnnotation {
                kind: ANNOTATION_NOT_STARTED.to_string(),
                text: "the agent never started, so no report file was expected from it".to_string(),
                label: "agent never started".to_string(),
            });
        }
        Some(ReportFile::Absent) | None if observations.report_expected => {
            annotations.push(ReportAnnotation {
                kind: ANNOTATION_MISSING_REPORT.to_string(),
                text: format!(
                    "the agent wrote no report file{}; what follows, if anything, is its final \
                     message as recovered from the log",
                    observations
                        .report_path
                        .map(|path| format!(" ({})", path.display()))
                        .unwrap_or_default()
                ),
                label: "no report file".to_string(),
            });
        }
        Some(ReportFile::Refused(reason)) => annotations.push(ReportAnnotation {
            kind: ANNOTATION_REPORT_REFUSED.to_string(),
            text: reason.clone(),
            label: "report file not read".to_string(),
        }),
        _ => {}
    }
    if let Some(survivors) = observations.survivors.filter(|survivors| !survivors.is_empty()) {
        let listed: Vec<String> = survivors
            .iter()
            .take(10)
            .map(|process| format!("{:?} (pid {})", process.name, process.pid))
            .collect();
        annotations.push(ReportAnnotation {
            kind: ANNOTATION_BACKGROUND_JOB.to_string(),
            text: format!(
                "the session ended while {} process{} it started {} still running: agent-supplied process names: {}{}",
                survivors.len(),
                if survivors.len() == 1 { "" } else { "es" },
                if survivors.len() == 1 { "was" } else { "were" },
                listed.join(", "),
                if survivors.len() > listed.len() {
                    format!(", and {} more", survivors.len() - listed.len())
                } else {
                    String::new()
                },
            ),
            label: "a background job outlived it".to_string(),
        });
    } else if observations.background_terminated {
        annotations.push(ReportAnnotation {
            kind: ANNOTATION_BACKGROUND_JOB.to_string(),
            text: "the agent's turn ended while background tasks it started were still running, \
                   and the agent terminated them"
                .to_string(),
            label: "background tasks were terminated".to_string(),
        });
    }
    annotations
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_notification_routing::ReportedOutcome;
    use ah_process_output::ReliableOutput;

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_fifo_swapped_in_before_open_does_not_block_settlement() {
        use std::os::unix::ffi::OsStrExt as _;
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ah-report/r4");
        std::fs::create_dir_all(&root).unwrap();
        let dir = tempfile::tempdir_in(&root).unwrap();
        let path = dir.path().join("report.md");
        std::fs::write(&path, "report").unwrap();
        let start = std::time::Instant::now();
        let mut release = None;
        let result = read_report_file_before_open(&path, || {
            std::fs::remove_file(&path).unwrap();
            let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
            // SAFETY: name is a valid NUL-terminated path in this test's directory.
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            let path = path.clone();
            release = Some(std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(500));
                // Open read/write so this cleanup cannot itself block if the
                // settler correctly refused the FIFO before we arrived.
                std::fs::OpenOptions::new().read(true).write(true).open(path).unwrap();
            }));
        });
        let elapsed = start.elapsed();
        release.unwrap().join().unwrap();
        let log = root.join(format!("fifo-race-{}.log", uuid::Uuid::new_v4()));
        std::fs::write(&log, format!("{result:?}; elapsed={elapsed:?}\n")).unwrap();
        assert!(
            matches!(result, ReportFile::Refused(_)),
            "{}",
            log.display()
        );
        assert!(
            elapsed < std::time::Duration::from_millis(400),
            "open blocked: {}; {elapsed:?}",
            log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn hardened_status_cannot_run_a_filter_added_after_inspection() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ah-report/r4");
        std::fs::create_dir_all(&root).unwrap();
        let dir = tempfile::tempdir_in(&root).unwrap();
        let git = |args: &[&str]| {
            let result = Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .reliable_output()
                .unwrap();
            assert!(result.status.success(), "{result:?}");
        };
        git(&["init", "--quiet"]);
        std::fs::write(dir.path().join("tracked"), "before").unwrap();
        git(&["add", "tracked"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-qm",
            "init",
        ]);
        let result = check_working_copy_before_status(dir.path(), &root, || {
            // A survivor adds these after the real preflight inspection, before
            // the real status command. This also pins production's use of the
            // isolated command, not just the safety of an unused helper.
            git(&["config", "filter.hostile.clean", "touch filter-ran; cat"]);
            std::fs::write(
                dir.path().join(".gitattributes"),
                "tracked filter=hostile\n",
            )
            .unwrap();
            std::fs::write(
                dir.path().join(".git/info/attributes"),
                "tracked filter=hostile\n",
            )
            .unwrap();
            std::fs::write(dir.path().join("tracked"), "AFTER!").unwrap();
        });
        let log = root.join(format!("filter-race-{}.log", uuid::Uuid::new_v4()));
        std::fs::write(&log, format!("{result:?}\n")).unwrap();
        assert!(result.is_ok(), "{}", log.display());
        assert!(
            !dir.path().join("filter-ran").exists(),
            "filter executed; {}",
            log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn porcelain_paths_include_renames_once_and_untracked_files() {
        let output = b" M src/lib.rs\0R  new.rs\0old.rs\0?? notes/a b.md\0A  added.rs\0";
        assert_eq!(
            parse_porcelain_z(output),
            vec!["src/lib.rs", "new.rs", "notes/a b.md", "added.rs"]
        );
    }

    /// The real 2026-10-12 failure: codex died at its usage limit and the
    /// settlement knew only "failed after 1h32m".
    #[test]
    #[serial_test::parallel(env)]
    fn a_codex_usage_limit_line_is_the_cause() {
        let tail = "\u{1b}[1mcodex\u{1b}[0m\r\nworking on it\r\n\u{1b}[31mERROR:\u{1b}[0m You've hit \
                    your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro) or try again \
                    at Oct 18th, 2026 6:58 AM.\r\n";
        assert_eq!(
            usage_limit_cause(tail).as_deref(),
            Some(
                "usage limit reached: You've hit your usage limit. Upgrade to Pro \
                 (https://chatgpt.com/explore/pro) or try again at Oct 18th, 2026 6:58 AM."
            )
        );
        // The ACP path's own reason, as `ah` prints it on exit.
        assert_eq!(
            usage_limit_cause(
                "Error: Usage limit reached: You've hit your session limit \u{b7} resets 3pm\n"
            )
            .as_deref(),
            Some("usage limit reached: You've hit your session limit \u{b7} resets 3pm")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_quoted_or_unrelated_line_is_not_a_usage_limit() {
        for tail in [
            "the test asserts \"You've hit your usage limit\"\n",
            "You've used 3 tools so far\n",
            "Error: Process exited with non-zero status: 1\n",
        ] {
            assert_eq!(usage_limit_cause(tail), None, "{tail:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn uncommitted_files_are_annotated_against_the_claim_and_the_baseline() {
        let state = Ok(WorkingCopyState {
            repository: PathBuf::from("/work/repo"),
            uncommitted: vec!["a.rs".into(), "b.rs".into(), "c.rs".into()],
        });
        let baseline = vec!["c.rs".to_string()];
        let annotations = annotate(&SettleObservations {
            reported_outcome: Some(ReportedOutcome::Done),
            working_copy: Some(&state),
            baseline: &baseline,
            ..Default::default()
        });
        assert_eq!(annotations.len(), 1, "{annotations:?}");
        assert_eq!(annotations[0].kind, ANNOTATION_UNCOMMITTED);
        assert_eq!(
            annotations[0].text,
            "outcome says done; the working copy has 3 uncommitted files (1 of them already \
             uncommitted when the session started) in the repository /work/repo: agent-supplied path names: \"a.rs\", \"b.rs\", \"c.rs\""
        );
        assert_eq!(annotations[0].label, "3 uncommitted files in /work/repo");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_missing_report_is_annotated_only_when_one_was_asked_for() {
        let absent = ReportFile::Absent;
        let observed = |expected| {
            annotate(&SettleObservations {
                report_expected: expected,
                report_file: Some(&absent),
                report_path: Some(Path::new("/r/s/artifacts/report.md")),
                ..Default::default()
            })
        };
        assert!(observed(false).is_empty());
        let annotations = observed(true);
        assert_eq!(annotations[0].kind, ANNOTATION_MISSING_REPORT);
        assert!(annotations[0].text.contains("/r/s/artifacts/report.md"));
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_linked_report_file_is_refused_and_a_long_one_keeps_its_head() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secret = dir.path().join("secret");
        std::fs::write(&secret, "outcome: done\nprivate key").expect("write");

        let symlink = dir.path().join("symlink.md");
        std::os::unix::fs::symlink(&secret, &symlink).expect("symlink");
        assert!(matches!(read_report_file(&symlink), ReportFile::Refused(_)));

        let hard = dir.path().join("hard.md");
        std::fs::hard_link(&secret, &hard).expect("hard link");
        assert!(matches!(read_report_file(&hard), ReportFile::Refused(_)));

        let empty = dir.path().join("empty.md");
        std::fs::write(&empty, " \n\t\n").expect("write");
        assert_eq!(read_report_file(&empty), ReportFile::Absent);
        assert_eq!(
            read_report_file(&dir.path().join("missing.md")),
            ReportFile::Absent
        );

        let long = dir.path().join("long.md");
        let text: String = std::iter::once("outcome: partial — half done".to_string())
            .chain((1..=300).map(|n| format!("line {n}")))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&long, text).expect("write");
        let ReportFile::Written { text, truncated } = read_report_file(&long) else {
            panic!("a regular file is read");
        };
        assert!(truncated);
        assert!(text.starts_with("outcome: partial"), "{text}");
        assert_eq!(text.lines().count(), REPORT_LINES);
    }
}
