// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cloud-session launcher of one host (`specs/3rd-Party-Agents/Claude-Code-Web.md`
//! § "`ah cloud launch` (CLD-AREQ7)").
//!
//! `claude --cloud` needs a pseudo-terminal and an already trusted working
//! directory, and prints three lines naming the session it created. This
//! module holds what the launch does on the host, apart from the registry:
//!
//! * [`admit`]: the host gate's decision (load threshold, spacing), pure;
//! * [`acquire_slot`]: at most `max-in-flight` launches at once on the host,
//!   by `flock` on `slot-<n>.lock` files (a crashed launcher releases its
//!   slot with its process);
//! * [`clone_dir_for`], [`prepare_clone`]: one shared clone per repository
//!   per host, at the launch's revision, under its own lock;
//! * [`seed_trust`]: the clone trusted in the account's own `.claude.json`
//!   (never the default `~/.claude.json`);
//! * [`run_in_pty`] and [`parse_launch_output`]: the pty run and its three
//!   lines.
//!
//! The child runs with `CLAUDE_CONFIG_DIR` set to the account's dir, and
//! the ambient token variables removed, so it can only use that account's
//! login. On a timeout the child's process group (its own session, created
//! by the pty) is killed, never anything else.

use std::fs::{File, OpenOptions};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use ah_process_output::ReliableOutput as _;
use fs2::FileExt as _;
use serde_json::{Map, Value};

use crate::repo_url::{redact_url, repo_identity};

/// The default spacing between two launches on one host.
pub const DEFAULT_MIN_SPACING_MS: i64 = 20_000;
/// The default number of launches in flight on one host.
pub const DEFAULT_MAX_IN_FLIGHT: u32 = 1;
/// The default bound of one `claude --cloud` run.
pub const DEFAULT_LAUNCH_TIMEOUT: Duration = Duration::from_secs(180);
/// The local branch the shared clone is put on for a launch.
pub const LAUNCH_BRANCH: &str = "ah-cloud/launch";
/// The pty's size.
pub const PTY_COLS: u16 = 200;
/// The pty's size.
pub const PTY_ROWS: u16 = 50;
/// Environment variables removed from the child, so it uses only the
/// account's config dir.
pub const REMOVED_ENV: [&str; 3] = [
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
];

/// The host gate's limits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostLimits {
    /// The least time between two launch starts on the host.
    pub min_spacing_ms: i64,
    /// Launches running at once on the host.
    pub max_in_flight: u32,
    /// The one-minute load average above which a launch is refused.
    pub max_load: f64,
    /// The bound of one `claude --cloud` run.
    pub launch_timeout: Duration,
}

impl HostLimits {
    /// The defaults: 20 s spacing, one in flight, the logical CPU count as
    /// the load threshold, three minutes per run.
    pub fn defaults(cpus: usize) -> Self {
        Self {
            min_spacing_ms: DEFAULT_MIN_SPACING_MS,
            max_in_flight: DEFAULT_MAX_IN_FLIGHT,
            max_load: cpus.max(1) as f64,
            launch_timeout: DEFAULT_LAUNCH_TIMEOUT,
        }
    }
}

/// The host gate's decision for a launch that holds a slot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Admission {
    /// Start now.
    Go,
    /// Wait this many milliseconds for the spacing.
    WaitSpacing(i64),
    /// The load average is above the threshold.
    Overloaded {
        /// The one-minute load average.
        load: f64,
        /// The threshold.
        max: f64,
    },
}

/// The decision at `now_ms`, given when the host's newest launch started and
/// its one-minute load average (spec § `ah cloud launch`, step 3).
pub fn admit(now_ms: i64, last_start_ms: Option<i64>, load: f64, limits: &HostLimits) -> Admission {
    if load > limits.max_load {
        return Admission::Overloaded {
            load,
            max: limits.max_load,
        };
    }
    match last_start_ms {
        Some(last) if now_ms < last + limits.min_spacing_ms => {
            Admission::WaitSpacing(last + limits.min_spacing_ms - now_ms)
        }
        _ => Admission::Go,
    }
}

/// The one-minute load average (`getloadavg`), `None` where it is unknown.
pub fn load_average() -> Option<f64> {
    #[cfg(unix)]
    {
        let mut loads = [0f64; 3];
        // SAFETY: `getloadavg` writes at most `nelem` doubles into the
        // buffer, which holds three.
        let n = unsafe { libc::getloadavg(loads.as_mut_ptr(), 3) };
        (n >= 1).then_some(loads[0])
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Why a launch failed on the host.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LaunchError {
    /// Every slot is taken and the caller would not wait.
    #[error("{max} launch(es) already in flight on this host")]
    InFlight {
        /// The slot count.
        max: u32,
    },
    /// A git command on the shared clone failed.
    #[error("git: {0}")]
    Git(String),
    /// The pty or the child could not be started, or a file of the launcher
    /// could not be written.
    #[error("{0}")]
    Io(String),
    /// `claude` asked whether to trust the working directory.
    #[error("claude asked whether to trust the working directory {0}")]
    UntrustedDirectory(String),
    /// `claude` showed a first-run (onboarding) screen: the account's config
    /// dir has not completed Claude Code's onboarding.
    #[error(
        "claude showed its first-run screens in {0} (the config dir has not completed \
         onboarding); the launcher seeds hasCompletedOnboarding, so another program reset it"
    )]
    OnboardingRequired(String),
    /// `claude --cloud` did not end in time; its process group was killed.
    #[error("claude --cloud did not end within {0} seconds")]
    Timeout(u64),
    /// `claude --cloud` ended without the three lines.
    #[error("claude --cloud created no session (exit {exit}): {last_line}")]
    Failed {
        /// The exit code, `-1` when unknown.
        exit: i32,
        /// The last non-empty line it printed, fitted.
        last_line: String,
    },
}

impl LaunchError {
    /// The stable code (spec § `ah cloud launch`, "Answer").
    pub fn code(&self) -> &'static str {
        match self {
            Self::InFlight { .. } => "in_flight",
            Self::Git(_) => "git_failed",
            Self::Io(_) => "launch_failed",
            Self::UntrustedDirectory(_) => "untrusted_directory",
            Self::OnboardingRequired(_) => "onboarding_required",
            Self::Timeout(_) => "launch_timeout",
            Self::Failed { .. } => "launch_failed",
        }
    }
}

fn io(context: &str, e: std::io::Error) -> LaunchError {
    LaunchError::Io(format!("{context}: {e}"))
}

/// A held launch slot; dropping it releases the slot.
#[derive(Debug)]
pub struct SlotGuard {
    _file: File,
    /// The slot's index.
    pub index: u32,
}

/// Takes one of the `max` slots under `dir` (`slot-<n>.lock`). With `wait`
/// it polls every `poll` until one is free; without, a full host is
/// [`LaunchError::InFlight`].
pub fn acquire_slot(
    dir: &Path,
    max: u32,
    wait: bool,
    poll: Duration,
) -> Result<SlotGuard, LaunchError> {
    std::fs::create_dir_all(dir).map_err(|e| io("create the launcher's lock dir", e))?;
    loop {
        for index in 0..max.max(1) {
            let path = dir.join(format!("slot-{index}.lock"));
            let file = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)
                .map_err(|e| io("open a launch slot", e))?;
            if file.try_lock_exclusive().is_ok() {
                return Ok(SlotGuard { _file: file, index });
            }
        }
        if !wait {
            return Err(LaunchError::InFlight { max: max.max(1) });
        }
        std::thread::sleep(poll);
    }
}

/// A held lock on one shared clone.
#[derive(Debug)]
pub struct CloneLock {
    _file: File,
}

/// Locks the shared clone at `clone` (its sibling `<name>.lock`), waiting
/// for another launch of the same repository to finish with it.
pub fn lock_clone(clone: &Path) -> Result<CloneLock, LaunchError> {
    let parent = clone
        .parent()
        .ok_or_else(|| LaunchError::Io("the clone has no parent".into()))?;
    std::fs::create_dir_all(parent).map_err(|e| io("create the clones dir", e))?;
    let name = clone.file_name().and_then(|n| n.to_str()).unwrap_or("clone");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(parent.join(format!("{name}.lock")))
        .map_err(|e| io("open the clone's lock", e))?;
    file.lock_exclusive().map_err(|e| io("lock the clone", e))?;
    Ok(CloneLock { _file: file })
}

/// The shared clone of `repo_url` under `clones_dir`:
/// `<clones_dir>/<host>/<owner>/<name>` from the URL's identity, and
/// `<clones_dir>/local/<path…>` for a local repository. `None` for a URL
/// whose identity has an unsafe or empty segment.
pub fn clone_dir_for(clones_dir: &Path, repo_url: &str) -> Option<PathBuf> {
    let identity = repo_identity(repo_url);
    let (base, rest) = match identity.strip_prefix('/') {
        Some(local) => (clones_dir.join("local"), local.to_owned()),
        None => (clones_dir.to_path_buf(), identity),
    };
    let segments: Vec<&str> = rest.split('/').collect();
    let safe = |s: &&str| {
        !s.is_empty()
            && *s != "."
            && *s != ".."
            && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    (segments.len() >= 2 && segments.iter().all(safe))
        .then(|| segments.iter().fold(base, |p, s| p.join(s)))
}

fn git(dir: &Path, args: &[&str]) -> Result<String, LaunchError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .reliable_output()
        .map_err(|e| LaunchError::Git(format!("git could not be run: {e}")))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let line = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        Err(LaunchError::Git(format!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            fit_line(&crate::repo_url::redact_urls_in(line))
        )))
    }
}

/// Brings the shared clone at `dir` to `revision` of `repo_url` (the
/// remote's default branch when `None`) and answers its commit: a
/// `--filter=blob:none` clone the first time, a fetch every time, then the
/// local branch [`LAUNCH_BRANCH`] at that commit. The caller holds
/// [`lock_clone`].
pub fn prepare_clone(
    dir: &Path,
    repo_url: &str,
    revision: Option<&str>,
) -> Result<String, LaunchError> {
    if !dir.join(".git").exists() {
        let parent =
            dir.parent().ok_or_else(|| LaunchError::Io("the clone has no parent".into()))?;
        std::fs::create_dir_all(parent).map_err(|e| io("create the clones dir", e))?;
        let output = Command::new("git")
            .args([
                "clone",
                "-q",
                "--filter=blob:none",
                "--no-checkout",
                "--",
                repo_url,
            ])
            .arg(dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .reliable_output()
            .map_err(|e| LaunchError::Git(format!("git could not be run: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let line = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
            return Err(LaunchError::Git(format!(
                "cloning {} failed: {}",
                redact_url(repo_url),
                fit_line(&crate::repo_url::redact_urls_in(line))
            )));
        }
    }
    git(dir, &["fetch", "-q", "--prune", "origin"])?;
    let target = match revision {
        Some(rev) => {
            if rev.starts_with('-') {
                return Err(LaunchError::Git(format!("{rev:?} is not a revision")));
            }
            let branch = format!("refs/remotes/origin/{rev}");
            if git(
                dir,
                &[
                    "rev-parse",
                    "-q",
                    "--verify",
                    &format!("{branch}^{{commit}}"),
                ],
            )
            .is_ok()
            {
                branch
            } else {
                rev.to_owned()
            }
        }
        None => {
            // `origin/HEAD` is set by the clone; refresh it in case the
            // remote's default branch changed.
            let _ = git(dir, &["remote", "set-head", "origin", "--auto"]);
            "refs/remotes/origin/HEAD".to_owned()
        }
    };
    let commit = git(
        dir,
        &["rev-parse", "--verify", &format!("{target}^{{commit}}")],
    )?;
    git(dir, &["checkout", "-q", "-f", "-B", LAUNCH_BRANCH, &commit])?;
    Ok(commit)
}

/// Reads the JSON object at `path` (a missing file is an empty object),
/// lets `edit` change it, and when it reports a change rewrites the file
/// atomically with mode 0600, keeping every key it did not touch. A file
/// that is not a JSON object is left alone and reported.
fn edit_json_object(
    config_dir: &Path,
    file: &str,
    edit: impl FnOnce(&mut Map<String, Value>) -> Result<bool, LaunchError>,
) -> Result<(), LaunchError> {
    let path = config_dir.join(file);
    let mut root: Map<String, Value> = match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => map,
            _ => {
                return Err(LaunchError::Io(format!(
                    "{} is not a JSON object; the launcher does not rewrite it",
                    path.display()
                )));
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(io(&format!("read the account's {file}"), e)),
    };
    if !edit(&mut root)? {
        return Ok(());
    }
    let text = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|e| LaunchError::Io(format!("serialize {file}: {e}")))?;
    std::fs::create_dir_all(config_dir).map_err(|e| io("create the config dir", e))?;
    let tmp = config_dir.join(format!("{file}.ah-launch-{}", std::process::id()));
    {
        let mut options = OpenOptions::new();
        options.create(true).truncate(true).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut out = options.open(&tmp).map_err(|e| io(&format!("write {file}"), e))?;
        std::io::Write::write_all(&mut out, text.as_bytes())
            .map_err(|e| io(&format!("write {file}"), e))?;
        out.sync_all().map_err(|e| io(&format!("write {file}"), e))?;
    }
    std::fs::rename(&tmp, &path).map_err(|e| io(&format!("replace {file}"), e))
}

/// Marks `clone` trusted in `<config_dir>/.claude.json`
/// (`projects["<clone>"].hasTrustDialogAccepted = true`), keeping every
/// other key; the file is rewritten atomically with mode 0600. A file that
/// is not a JSON object is left alone and reported.
pub fn seed_trust(config_dir: &Path, clone: &Path) -> Result<(), LaunchError> {
    let path = config_dir.join(crate::token::ACCOUNT_FILE);
    edit_json_object(config_dir, crate::token::ACCOUNT_FILE, |root| {
        let key = clone.to_string_lossy().into_owned();
        let projects = root.entry("projects").or_insert_with(|| Value::Object(Map::new()));
        let Value::Object(projects) = projects else {
            return Err(LaunchError::Io(format!(
                "{}: projects is not an object",
                path.display()
            )));
        };
        let project = projects.entry(key).or_insert_with(|| Value::Object(Map::new()));
        let Value::Object(project) = project else {
            return Err(LaunchError::Io(format!(
                "{}: a project is not an object",
                path.display()
            )));
        };
        if project.get("hasTrustDialogAccepted") == Some(&Value::Bool(true)) {
            return Ok(false);
        }
        project.insert("hasTrustDialogAccepted".to_owned(), Value::Bool(true));
        Ok(true)
    })
}

/// The theme seeded into an account's `.claude.json` when it has none, so
/// Claude Code's first-run theme picker never shows.
pub const SEEDED_THEME: &str = "dark";

/// Marks Claude Code's onboarding done in `<config_dir>/.claude.json`
/// (`hasCompletedOnboarding = true`, and `theme` when it has none), keeping
/// every other key (atomic, mode 0600). A fresh `CLAUDE_CONFIG_DIR` otherwise
/// stops `claude --cloud` at its first-run screens (the text-style picker,
/// then the login and security notes) under the launcher's pty; seen live on
/// 2026-12-10, where it ran into the launch timeout.
pub fn seed_onboarding(config_dir: &Path) -> Result<(), LaunchError> {
    edit_json_object(config_dir, crate::token::ACCOUNT_FILE, |root| {
        let mut changed = false;
        if root.get("hasCompletedOnboarding") != Some(&Value::Bool(true)) {
            root.insert("hasCompletedOnboarding".to_owned(), Value::Bool(true));
            changed = true;
        }
        if !root.get("theme").is_some_and(Value::is_string) {
            root.insert("theme".to_owned(), Value::String(SEEDED_THEME.to_owned()));
            changed = true;
        }
        Ok(changed)
    })
}

/// Claude Code's user settings file in its config dir.
pub const SETTINGS_FILE: &str = "settings.json";

/// Sets `remote.defaultEnvironmentId` to `environment_id` in
/// `<config_dir>/settings.json`, keeping every other key (atomic, mode 0600).
///
/// Claude Code 2.1.322 starts a `--cloud` session in the environment that
/// setting names when the account's environment list holds it, and otherwise
/// in the first `anthropic_cloud` environment of the list, the account's
/// `Default` (read from the binary on 2026-12-10: `remote.defaultEnvironmentId`,
/// "Default environment ID to use for cloud sessions", taken from the
/// policy, flag or user settings). The user settings of a `CLAUDE_CONFIG_DIR`
/// are this file.
pub fn seed_default_environment(
    config_dir: &Path,
    environment_id: &str,
) -> Result<(), LaunchError> {
    let path = config_dir.join(SETTINGS_FILE);
    edit_json_object(config_dir, SETTINGS_FILE, |root| {
        let remote = root.entry("remote").or_insert_with(|| Value::Object(Map::new()));
        let Value::Object(remote) = remote else {
            return Err(LaunchError::Io(format!(
                "{}: remote is not an object",
                path.display()
            )));
        };
        if remote.get("defaultEnvironmentId").and_then(Value::as_str) == Some(environment_id) {
            return Ok(false);
        }
        remote.insert(
            "defaultEnvironmentId".to_owned(),
            Value::String(environment_id.to_owned()),
        );
        Ok(true)
    })
}

/// The environment a launch runs in: `wanted` (`cloud.accounts.<label>.environment`
/// or `cloud.launch.environment`) is an environment id of `environments`, or
/// the name of exactly one of them. `Err` names why not, listing what the
/// account has.
pub fn resolve_environment(
    wanted: &str,
    environments: &[crate::client::CloudEnvironment],
) -> Result<String, String> {
    if let Some(env) = environments.iter().find(|e| e.id == wanted) {
        return Ok(env.id.clone());
    }
    let named: Vec<&crate::client::CloudEnvironment> =
        environments.iter().filter(|e| e.name == wanted).collect();
    let listing = || {
        environments
            .iter()
            .map(|e| format!("{} ({}, {})", e.name, e.id, e.kind))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match named.as_slice() {
        [one] => Ok(one.id.clone()),
        [] => Err(format!(
            "the account has no cloud environment named or with the id {wanted:?} (it has: {})",
            listing()
        )),
        many => Err(format!(
            "the account has {} cloud environments named {wanted:?}; name one by its id ({})",
            many.len(),
            many.iter().map(|e| e.id.as_str()).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// The three lines of a `claude --cloud` run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchedSession {
    /// `Created cloud session: <title>`.
    pub title: String,
    /// `View: <url>`.
    pub url: String,
    /// `Resume with: claude --teleport <id>`.
    pub session_id: String,
}

/// `text` without ANSI escape sequences (CSI, OSC and two-byte escapes) and
/// carriage returns.
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    // CSI: parameters and intermediates up to a final byte.
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    // OSC: up to BEL or ST.
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// The session `claude --cloud` printed, from its whole output (spec
/// § Verified programmatic surface). The id must be a session id and the URL
/// an `https://` URL.
pub fn parse_launch_output(output: &str) -> Option<LaunchedSession> {
    let clean = strip_ansi(output);
    let mut title = None;
    let mut url = None;
    let mut id = None;
    for line in clean.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("Created cloud session:") {
            title = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("View:") {
            url = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("Resume with:") {
            id = rest.trim().strip_prefix("claude --teleport").map(|s| s.trim().to_owned());
        }
    }
    let session_id = id.filter(|id| crate::client::validate_session_id(id).is_ok())?;
    let url = url.filter(|u| u.starts_with("https://") && !u.chars().any(char::is_whitespace))?;
    Some(LaunchedSession {
        title: title.unwrap_or_default(),
        url,
        session_id,
    })
}

/// Whether `output` shows one of Claude Code's first-run screens (2.1.322:
/// "Choose the text style that looks best with your terminal", "Select
/// login method", "Let's get started", the security notes).
pub fn shows_onboarding(output: &str) -> bool {
    let clean = strip_ansi(output).to_lowercase();
    [
        "choose the text style",
        "select login method",
        "let's get started",
        "security notes",
    ]
    .iter()
    .any(|marker| clean.contains(marker))
}

/// Whether `output` shows Claude Code's question to trust the folder.
pub fn asks_for_trust(output: &str) -> bool {
    let clean = strip_ansi(output).to_lowercase();
    clean.contains("trust this folder") || clean.contains("do you trust the files")
}

/// The last non-empty line of `output`, fitted to one bounded line.
pub fn last_line(output: &str) -> String {
    let clean = strip_ansi(output);
    fit_line(clean.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or(""))
}

fn fit_line(text: &str) -> String {
    let line: String =
        text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(300).collect();
    if ah_domain_types::secret_patterns::contains_secret(&line) {
        "(withheld: it looked like it held a secret)".to_owned()
    } else {
        line
    }
}

/// What a pty run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyRun {
    /// The child's exit code; `None` when it was killed.
    pub exit: Option<i32>,
    /// Everything it printed.
    pub output: String,
    /// It was killed at the deadline.
    pub timed_out: bool,
    /// It was killed because it asked to trust the directory.
    pub asked_for_trust: bool,
    /// It was killed because it showed a first-run screen.
    pub showed_onboarding: bool,
}

/// Runs `program args…` in a pty of [`PTY_COLS`] × [`PTY_ROWS`] in `cwd`,
/// with `CLAUDE_CONFIG_DIR=config_dir` and [`REMOVED_ENV`] removed, for at
/// most `timeout`. The trust question and a first-run screen end the run at
/// once. Blocking: call
/// it from a blocking thread.
pub fn run_in_pty(
    program: &Path,
    args: &[String],
    cwd: &Path,
    config_dir: &Path,
    timeout: Duration,
) -> Result<PtyRun, LaunchError> {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: PTY_ROWS,
            cols: PTY_COLS,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| LaunchError::Io(format!("open a pty: {e}")))?;
    let mut builder = CommandBuilder::new(program);
    builder.args(args);
    builder.cwd(cwd);
    builder.env("CLAUDE_CONFIG_DIR", config_dir);
    for name in REMOVED_ENV {
        builder.env_remove(name);
    }
    let mut child = pty
        .slave
        .spawn_command(builder)
        .map_err(|e| LaunchError::Io(format!("start {}: {e}", program.display())))?;
    drop(pty.slave);
    let pid = child.process_id();
    let mut reader = match pty.master.try_clone_reader() {
        Ok(reader) => reader,
        Err(e) => {
            kill_group(pid);
            let _ = child.wait();
            return Err(LaunchError::Io(format!("read the pty: {e}")));
        }
    };
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let reader_thread = std::thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buffer[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let deadline = Instant::now() + timeout;
    let mut bytes: Vec<u8> = Vec::new();
    let mut exit = None;
    let mut timed_out = false;
    let mut asked_for_trust = false;
    let mut showed_onboarding = false;
    loop {
        while let Ok(chunk) = rx.try_recv() {
            bytes.extend_from_slice(&chunk);
        }
        let seen = String::from_utf8_lossy(&bytes);
        if asks_for_trust(&seen) {
            asked_for_trust = true;
        } else if shows_onboarding(&seen) {
            showed_onboarding = true;
        }
        if asked_for_trust || showed_onboarding {
            kill_group(pid);
            let _ = child.wait();
            break;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                exit = Some(i32::try_from(status.exit_code()).unwrap_or(-1));
                break;
            }
            Ok(None) => {}
            Err(e) => {
                kill_group(pid);
                let _ = child.wait();
                return Err(LaunchError::Io(format!("wait for claude: {e}")));
            }
        }
        if Instant::now() >= deadline {
            timed_out = true;
            kill_group(pid);
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // The master is dropped so the reader sees the end; what is still
    // buffered is drained.
    drop(pty.master);
    let drain_until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < drain_until {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(chunk) => bytes.extend_from_slice(&chunk),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    // The thread ends when the pty closes; it is not joined past the drain.
    drop(reader_thread);
    Ok(PtyRun {
        exit,
        output: String::from_utf8_lossy(&bytes).into_owned(),
        timed_out,
        asked_for_trust,
        showed_onboarding,
    })
}

/// Kills the child's process group: the pty made the child a session leader,
/// so its group id is its pid. Never PID 1 or below.
fn kill_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid.and_then(|pid| i32::try_from(pid).ok()).filter(|pid| *pid > 1) {
        // SAFETY: `killpg` takes plain integers and has no memory effects; the
        // group is the one the pty created for this run's child.
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// One launch on the host: `claude --cloud <prompt>` in the pty, in `clone`,
/// as the account of `config_dir`, and its three lines.
pub fn launch_in_pty(
    claude: &Path,
    prompt: &str,
    clone: &Path,
    config_dir: &Path,
    timeout: Duration,
) -> Result<LaunchedSession, LaunchError> {
    let run = run_in_pty(
        claude,
        &["--cloud".to_owned(), prompt.to_owned()],
        clone,
        config_dir,
        timeout,
    )?;
    if run.asked_for_trust {
        return Err(LaunchError::UntrustedDirectory(clone.display().to_string()));
    }
    if run.showed_onboarding {
        return Err(LaunchError::OnboardingRequired(
            config_dir.display().to_string(),
        ));
    }
    if run.timed_out {
        return Err(LaunchError::Timeout(timeout.as_secs()));
    }
    match (run.exit, parse_launch_output(&run.output)) {
        (Some(0), Some(session)) => Ok(session),
        (exit, _) => Err(LaunchError::Failed {
            exit: exit.unwrap_or(-1),
            last_line: last_line(&run.output),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(id: &str, name: &str, kind: &str) -> crate::client::CloudEnvironment {
        crate::client::CloudEnvironment {
            id: id.into(),
            name: name.into(),
            kind: kind.into(),
        }
    }

    #[test]
    fn the_environment_is_named_by_id_or_by_one_name() {
        let envs = [
            env("env_01Default", "Default", "anthropic_cloud"),
            env("env_01AhCloud", "ah-cloud", "anthropic_cloud"),
            env("env_01Twin", "twin", "anthropic_cloud"),
            env("env_02Twin", "twin", "anthropic_cloud"),
        ];
        assert_eq!(
            resolve_environment("ah-cloud", &envs).unwrap(),
            "env_01AhCloud"
        );
        assert_eq!(
            resolve_environment("env_01AhCloud", &envs).unwrap(),
            "env_01AhCloud"
        );
        let missing = resolve_environment("ah-cloud-2", &envs).unwrap_err();
        assert!(
            missing.contains("no cloud environment") && missing.contains("Default (env_01Default"),
            "{missing}"
        );
        let twins = resolve_environment("twin", &envs).unwrap_err();
        assert!(
            twins.contains("env_01Twin") && twins.contains("env_02Twin"),
            "{twins}"
        );
        assert!(resolve_environment("ah-cloud", &[]).is_err());
    }

    #[test]
    fn the_default_environment_is_seeded_keeping_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(SETTINGS_FILE),
            r#"{"model":"opus","remote":{"other":1,"defaultEnvironmentId":"env_old"}}"#,
        )
        .unwrap();
        seed_default_environment(dir.path(), "env_01AhCloud").unwrap();
        let v: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join(SETTINGS_FILE)).unwrap())
                .unwrap();
        assert_eq!(v["remote"]["defaultEnvironmentId"], "env_01AhCloud");
        assert_eq!(v["remote"]["other"], 1);
        assert_eq!(v["model"], "opus");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode =
                std::fs::metadata(dir.path().join(SETTINGS_FILE)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // A file that is not an object is left alone.
        std::fs::write(dir.path().join(SETTINGS_FILE), "[]").unwrap();
        assert!(seed_default_environment(dir.path(), "env_x").is_err());
        assert_eq!(
            std::fs::read_to_string(dir.path().join(SETTINGS_FILE)).unwrap(),
            "[]"
        );
    }

    #[test]
    fn the_three_lines_are_read_through_ansi_and_carriage_returns() {
        let output = "\u{1b}[2K\u{1b}[1GCreated cloud session: Print date\r\n\
                      \u{1b}]0;title\u{7}View: https://claude.ai/code/session_01Ujy?from=cli&m=0\r\n\
                      Resume with: claude --teleport session_01Ujy\r\n";
        assert_eq!(
            parse_launch_output(output),
            Some(LaunchedSession {
                title: "Print date".into(),
                url: "https://claude.ai/code/session_01Ujy?from=cli&m=0".into(),
                session_id: "session_01Ujy".into(),
            })
        );
        assert_eq!(
            parse_launch_output("Error: --cloud requires an interactive terminal."),
            None
        );
        assert_eq!(
            parse_launch_output("View: https://x\nResume with: claude --teleport ../etc"),
            None,
            "an id that is not a session id is refused"
        );
        assert_eq!(
            last_line("a\n\u{1b}[31mError: boom\u{1b}[0m\n\n"),
            "Error: boom"
        );
    }

    #[test]
    fn the_gate_refuses_load_then_spaces_launches() {
        let limits = HostLimits::defaults(8);
        assert_eq!(admit(100_000, None, 1.0, &limits), Admission::Go);
        assert_eq!(
            admit(100_000, Some(90_000), 1.0, &limits),
            Admission::WaitSpacing(10_000)
        );
        assert_eq!(admit(110_000, Some(90_000), 1.0, &limits), Admission::Go);
        assert_eq!(
            admit(110_000, Some(90_000), 8.5, &limits),
            Admission::Overloaded {
                load: 8.5,
                max: 8.0
            }
        );
    }

    #[test]
    fn slots_bound_the_launches_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        let first = acquire_slot(dir.path(), 1, false, Duration::from_millis(10)).unwrap();
        assert_eq!(
            acquire_slot(dir.path(), 1, false, Duration::from_millis(10)).unwrap_err(),
            LaunchError::InFlight { max: 1 }
        );
        let second = acquire_slot(dir.path(), 2, false, Duration::from_millis(10)).unwrap();
        assert_eq!((first.index, second.index), (0, 1));
        drop(first);
        assert!(acquire_slot(dir.path(), 1, false, Duration::from_millis(10)).is_ok());
    }

    #[test]
    fn clone_dirs_follow_the_repository_identity() {
        let root = Path::new("/c");
        assert_eq!(
            clone_dir_for(root, "https://user@github.com/Org/Repo.git"),
            Some(PathBuf::from("/c/github.com/org/repo"))
        );
        assert_eq!(
            clone_dir_for(root, "git@github.com:org/repo"),
            Some(PathBuf::from("/c/github.com/org/repo"))
        );
        assert_eq!(clone_dir_for(root, "https://github.com/../x"), None);
        assert_eq!(
            clone_dir_for(root, "/srv/git/r.git"),
            Some(PathBuf::from("/c/local/srv/git/r"))
        );
    }

    #[test]
    fn trust_is_seeded_without_losing_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".claude.json");
        std::fs::write(
            &file,
            r#"{"oauthAccount": {"emailAddress": "a@b"}, "projects": {"/other": {"x": 1}}}"#,
        )
        .unwrap();
        seed_trust(dir.path(), Path::new("/clones/github.com/o/r")).unwrap();
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            value.pointer("/oauthAccount/emailAddress"),
            Some(&Value::from("a@b"))
        );
        assert_eq!(value.pointer("/projects/~1other/x"), Some(&Value::from(1)));
        assert_eq!(
            value["projects"]["/clones/github.com/o/r"]["hasTrustDialogAccepted"],
            Value::Bool(true)
        );
        std::fs::write(&file, "[1]").unwrap();
        assert!(seed_trust(dir.path(), Path::new("/c")).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[1]");
    }
}
