// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Commits made in a linked Git worktree come back from the home layer
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.3, "A linked Git
//! worktree").
//!
//! A linked worktree's metadata (`<common>/worktrees/<id>/`, the objects and
//! the refs) lies outside its workspace. When it lies in a home with a
//! layer, nothing of it is bound writable: the session commits into the
//! layer. When the session ends, the launcher takes back from the layer's
//! upper directories, never through a link:
//! - the objects the session's new tips need, each re-hashed by Git in a
//!   scratch repository, only those the host lacks, in a pack of their own
//!   (an object of the host is never replaced, nor taken from the layer);
//! - the one ref the worktree's `HEAD` named at the start (or the detached
//!   `HEAD`), only on a fast-forward of the value it had then, only while
//!   the host still has that value, and only together with an index the
//!   launcher builds from the new tip (`git read-tree`), never the
//!   session's own;
//! - a tip on another branch, or on a detached `HEAD`, where the session
//!   left the worktree: kept aside.
//!
//! A tip that does not move its ref is kept aside under
//! `refs/ah/kept/<launch>/...` and named with the command that takes it; the
//! launcher never force-moves a ref. Nothing else the session wrote there
//! (configuration, hooks, `info/`, other worktrees, other refs, the index)
//! comes back. A layer with commits that neither came back nor were kept
//! aside is never removed: a few launches try again, and the line names it.
//!
//! The Git calls on the scratch repositories run with no system or global
//! configuration and no hooks; those on the host's repository (reading a
//! ref or the index, updating a ref) run with its own configuration and
//! hooks off, never with anything from the layer. Every Git call runs in
//! `/`, with the `git` of an absolute `PATH` entry, and never fetches an
//! object a partial clone lacks.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use ah_process_output::{ReliableOutput as _, ReliableWaitWithOutput as _};
use nix::libc;
use tracing::{debug, info, warn};

use super::home_layer;

/// The record of a launch whose worktree's commits come back, in its launch
/// directory.
pub(crate) const RECORD_FILE: &str = "git-take-back";

/// The host index's entries at the start (`git ls-files -s -z`), in the
/// launch directory.
const INDEX_FILE: &str = "git-take-back-index";

/// One byte per attempt to take the commits back, in the launch directory.
const ATTEMPTS_FILE: &str = "git-take-back-attempts";

/// After this many attempts no launch tries again by itself, so that a
/// layer whose commits cannot come back does not slow every later launch.
const MAX_ATTEMPTS: u64 = 3;

/// The longest reason of Git's an end line quotes.
const REASON_CHARS: usize = 300;

/// The scratch repositories of a take-back, in the launch directory.
const SCRATCH_DIR: &str = "git-take-back.d";

/// Where a tip that does not move its ref is kept.
pub const KEPT_PREFIX: &str = "refs/ah/kept";

/// The longest `HEAD` or loose ref file read.
const SMALL_FILE: u64 = 4096;

/// The longest `packed-refs` file read.
const PACKED_REFS_MAX: u64 = 256 << 20;

/// The longest index entry list read back from the launch directory.
const INDEX_ENTRIES_MAX: u64 = 1 << 30;

/// A launch's linked worktree whose commits come back, as the launcher
/// finds it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorktreeTakeBack {
    /// The worktree's directory, which the end line's commands name.
    pub cwd: PathBuf,
    /// The worktree's own Git directory, `<common>/worktrees/<id>`.
    pub git_dir: PathBuf,
    /// The repository's common directory.
    pub common_dir: PathBuf,
    /// The metadata the launcher keeps read-only (`readonly_paths`) unless
    /// the commits come back; released from the seal when they do.
    pub read_only: Vec<PathBuf>,
}

/// What a launch recorded at its start.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    cwd: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
    /// `refs/heads/<name>`, or empty for a detached `HEAD`.
    branch: String,
    /// The ref's (or the detached `HEAD`'s) value at the start; empty when
    /// the branch had no commit yet.
    old: String,
    /// `sha1` or `sha256`.
    format: String,
}

const RECORD_KEYS: [&str; 6] = ["cwd", "git_dir", "common_dir", "branch", "old", "format"];

impl Record {
    fn to_bytes(&self) -> Vec<u8> {
        let values: [&[u8]; 6] = [
            self.cwd.as_os_str().as_bytes(),
            self.git_dir.as_os_str().as_bytes(),
            self.common_dir.as_os_str().as_bytes(),
            self.branch.as_bytes(),
            self.old.as_bytes(),
            self.format.as_bytes(),
        ];
        let mut bytes = Vec::new();
        for (key, value) in RECORD_KEYS.iter().zip(values) {
            bytes.extend_from_slice(key.as_bytes());
            bytes.push(0);
            bytes.extend_from_slice(value);
            bytes.push(0);
        }
        bytes
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let fields: Vec<&[u8]> = bytes.split(|byte| *byte == 0).collect();
        let mut values: Vec<Option<&[u8]>> = vec![None; RECORD_KEYS.len()];
        for pair in fields.chunks_exact(2) {
            if let Some(i) = RECORD_KEYS.iter().position(|key| key.as_bytes() == pair[0]) {
                values[i] = Some(pair[1]);
            }
        }
        let path = |i: usize| values[i].map(|v| PathBuf::from(OsStr::from_bytes(v)));
        let text = |i: usize| values[i].and_then(|v| std::str::from_utf8(v).ok()).map(String::from);
        let record = Self {
            cwd: path(0)?,
            git_dir: path(1)?,
            common_dir: path(2)?,
            branch: text(3)?,
            old: text(4)?,
            format: text(5)?,
        };
        let hex = hex_len(&record.format)?;
        let ok = record.cwd.is_absolute()
            && record.git_dir.is_absolute()
            && record.common_dir.is_absolute()
            && (record.branch.is_empty() || valid_branch(&record.branch))
            && (record.old.is_empty() || is_hex(&record.old, hex));
        ok.then_some(record)
    }

    fn hex_len(&self) -> usize {
        hex_len(&self.format).unwrap_or(40)
    }

    fn zero(&self) -> String {
        "0".repeat(self.hex_len())
    }

    /// `branch` (`refs/heads/<name>`, or empty for a detached `HEAD`) as the
    /// end line names it.
    fn name_of(&self, branch: &str) -> String {
        match branch.strip_prefix("refs/heads/") {
            Some(name) => format!("branch {name} of {}", self.cwd.display()),
            None => format!("the detached HEAD of {}", self.cwd.display()),
        }
    }

    /// The command prefix the end line prints: Git on this worktree, named
    /// by its Git directory (the session could retarget `<worktree>/.git`).
    fn command(&self) -> String {
        format!(
            "git --git-dir={} --work-tree={}",
            shell_word(&self.git_dir),
            shell_word(&self.cwd)
        )
    }
}

fn hex_len(format: &str) -> Option<usize> {
    match format {
        "sha1" => Some(40),
        "sha256" => Some(64),
        _ => None,
    }
}

fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A branch ref this takes back: `refs/heads/<name>`, with no empty
/// component, none that starts with `.` or `-` (a printed `branch -M ...`
/// would be an option), and no control character, space or `~^:?*[\`.
fn valid_branch(branch: &str) -> bool {
    let Some(name) = branch.strip_prefix("refs/heads/") else {
        return false;
    };
    !name.is_empty()
        && !name.ends_with(".lock")
        && name
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.starts_with('-'))
        && name.bytes().all(|b| b > b' ' && b != 0x7f && !b"~^:?*[\\".contains(&b))
}

/// `path` as one shell word: as it is when it holds only plain characters,
/// else in single quotes.
fn shell_word(path: &Path) -> String {
    let text = path.to_string_lossy();
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"/._+-:@,=".contains(&b);
    if !text.is_empty() && text.bytes().all(plain) {
        text.into_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// `text` as one shell word, like [`shell_word`]: a branch or ref name a
/// session chose may hold `$`, `(`, `;` or a quote, and a person pastes the
/// command it is printed in.
fn word(text: &str) -> String {
    shell_word(Path::new(text))
}

/// `text` with every control character (C0, DEL and C1) written as an
/// escape, so that a name a session chose reaches the terminal as text and
/// never as a terminal control sequence.
pub(crate) fn printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

/// The Git program and how this runs it.
struct Git {
    program: PathBuf,
    path: OsString,
    home: OsString,
}

impl Git {
    /// The first `git` in an absolute entry of the launcher's `PATH` (an
    /// empty or relative entry would name the launcher's working directory,
    /// which may be the workspace).
    fn find() -> Option<Self> {
        let path = std::env::var_os("PATH")?;
        let program = std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("git"))
            .find(|candidate| {
                std::fs::metadata(candidate)
                    .is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
            })?;
        let home = std::env::var_os("HOME").unwrap_or_else(|| OsString::from("/"));
        Some(Self {
            program,
            path,
            home,
        })
    }

    fn base(&self, git_dir: Option<&Path>, home: &OsStr, scratch: bool) -> Command {
        let mut command = Command::new(&self.program);
        command
            .current_dir("/")
            .env_clear()
            .env("PATH", &self.path)
            .env("LC_ALL", "C")
            .env("GIT_TERMINAL_PROMPT", "0")
            // A partial clone's missing objects are never fetched.
            .env("GIT_NO_LAZY_FETCH", "1");
        command.env("HOME", home);
        if scratch {
            // Nothing of the user's or the system's configuration.
            command.env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null");
        }
        for setting in [
            "core.hooksPath=/dev/null",
            "core.fsmonitor=false",
            "gc.auto=0",
            "maintenance.auto=false",
            "pack.writeReverseIndex=false",
        ] {
            command.arg("-c").arg(setting);
        }
        if let Some(git_dir) = git_dir {
            let mut dir = OsString::from("--git-dir=");
            dir.push(git_dir);
            command.arg(dir);
        }
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    }

    /// A command on a scratch repository of this take-back.
    fn scratch(&self, git_dir: &Path) -> Command {
        self.base(Some(git_dir), git_dir.as_os_str(), true)
    }

    /// `git init --bare` of the scratch repository `repo` (SHA-1 unless
    /// `format` says otherwise; an older Git knows no `--object-format`).
    fn init(&self, repo: &Path, format: &str) -> Command {
        let mut command = self.base(None, repo.as_os_str(), true);
        command.args(["init", "-q", "--bare"]);
        if format != "sha1" {
            command.arg(format!("--object-format={format}"));
        }
        command.arg(repo);
        command
    }

    /// A command on the host's repository (its own configuration).
    fn host(&self, git_dir: &Path) -> Command {
        self.base(Some(git_dir), &self.home, false)
    }

    /// `git update-ref` on the host's `git_dir`, the one host call here that
    /// can run a hook: with every configured hook switched off by its name.
    /// The names are read right before the call.
    fn update_ref(
        &self,
        record: &Record,
        git_dir: &Path,
        message: &str,
    ) -> Result<Command, String> {
        let hooks = self.configured_hooks(record)?;
        let mut command = self.host(git_dir);
        if !hooks.is_empty() {
            // Through the environment: a name may hold a `=`, where a
            // `-c <key>=<value>` would be split.
            command.env("GIT_CONFIG_COUNT", hooks.len().to_string());
            for (i, name) in hooks.iter().enumerate() {
                let mut key = OsString::from("hook.");
                key.push(name);
                key.push(".enabled");
                command
                    .env(format!("GIT_CONFIG_KEY_{i}"), key)
                    .env(format!("GIT_CONFIG_VALUE_{i}"), "false");
            }
        }
        command.args(["update-ref", "-m", message]);
        Ok(command)
    }

    /// The names of the hooks the host's configuration defines for the
    /// repository and the worktree (`hook.<name>.command`, Git 2.54;
    /// <https://git-scm.com/docs/git-hook>): `core.hooksPath` does not cover
    /// them. `Err` when the list cannot be read. An older Git runs no such
    /// hook and ignores the settings.
    fn configured_hooks(&self, record: &Record) -> Result<Vec<OsString>, String> {
        let mut git_dirs = vec![record.common_dir.as_path()];
        if std::fs::symlink_metadata(&record.git_dir).is_ok() {
            // It may have configuration of its own (`config.worktree`).
            git_dirs.push(&record.git_dir);
        }
        let mut names: Vec<OsString> = Vec::new();
        for git_dir in git_dirs {
            let mut command = self.host(git_dir);
            command.args(["config", "--includes", "-z", "--name-only"]);
            command.args(["--get-regexp", "^hook\\."]);
            let out = command.reliable_output().map_err(|e| format!("cannot run git: {e}"))?;
            match out.status.code() {
                Some(0) => {}
                // No such setting.
                Some(1) => continue,
                _ => {
                    return Err(format!(
                        "cannot list the configured hooks: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
            }
            for name in out.stdout.split(|byte| *byte == 0).filter_map(hook_name) {
                let name = OsStr::from_bytes(name).to_os_string();
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        Ok(names)
    }

    /// Whether Git accepts `name` as a ref's name (`git check-ref-format`).
    fn accepts_ref(&self, name: &str) -> Result<bool, String> {
        let mut command = self.base(None, OsStr::new("/"), true);
        command.args(["check-ref-format", name]);
        let out = command.reliable_output().map_err(|e| format!("cannot run git: {e}"))?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        }
    }
}

/// The hook a configuration key `hook.<name>.<variable>` belongs to; the
/// name may hold dots.
fn hook_name(key: &[u8]) -> Option<&[u8]> {
    let rest = key.strip_prefix(b"hook.")?;
    let end = rest.iter().rposition(|byte| *byte == b'.')?;
    Some(&rest[..end])
}

/// Run `command`; its trimmed stdout on success, else its stderr.
fn run(mut command: Command) -> Result<String, String> {
    let out = command.reliable_output().map_err(|e| format!("cannot run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Run `command` with `input` on its stdin; its stdout on success.
fn run_with_input(mut command: Command, input: Vec<u8>) -> Result<Vec<u8>, String> {
    let mut child = command
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("git has no stdin")?;
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.reliable_wait_with_output().map_err(|e| format!("git: {e}"))?;
    let written = writer.join().map_err(|_| "the writer to git panicked".to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    written.map_err(|e| format!("cannot write to git: {e}"))?;
    Ok(out.stdout)
}

/// The values of the host's refs.
fn host_refs(git: &Git, record: &Record) -> Result<HashSet<String>, String> {
    let mut command = git.host(&record.common_dir);
    command.args(["for-each-ref", "--format=%(objectname)"]);
    let listed = run(command).map_err(|e| format!("cannot list the repository's refs: {e}"))?;
    let hex = record.hex_len();
    Ok(listed.lines().filter(|id| is_hex(id, hex)).map(String::from).collect())
}

/// The value of `name` on the host, or empty when it does not exist.
fn host_value(git: &Git, git_dir: &Path, name: &str) -> Result<String, String> {
    let mut command = git.host(git_dir);
    command.args(["rev-parse", "-q", "--verify"]).arg(name);
    let out = command.reliable_output().map_err(|e| format!("cannot run git: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(String::from_utf8_lossy(&out.stdout).trim().to_string()),
        Some(1) => Ok(String::new()),
        _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
    }
}

/// The entries of the host worktree's index (`git ls-files -s -z`), or
/// nothing when it cannot be read. A refresh of its stat data leaves them
/// as they are; a `git add` or a checkout changes them.
fn index_entries(git: &Git, git_dir: &Path) -> Vec<u8> {
    let mut command = git.host(git_dir);
    command.args(["ls-files", "-s", "-z"]);
    run_with_input(command, Vec::new()).unwrap_or_default()
}

/// Whether every entry of the host worktree's index is a plain one: none
/// marked skip-worktree (a sparse checkout) or assume-unchanged, none
/// unmerged (`git ls-files -v`: each tagged `H`). An index built from the
/// tip alone would drop those marks.
fn index_is_plain(git: &Git, git_dir: &Path) -> bool {
    let mut command = git.host(git_dir);
    command.args(["ls-files", "-v", "-z"]);
    match run_with_input(command, Vec::new()) {
        Ok(out) => out
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
            .all(|entry| entry.starts_with(b"H ")),
        Err(_) => false,
    }
}

/// Record, at the start of a launch with a layer, that the commits of the
/// linked worktree `take_back` come back, in the launch directory `dir_fd`.
/// Refused (the metadata then stays read-only) when no `git` is found, when
/// the metadata does not lie in one of `homes` or lies in one of `grants`,
/// when the refs are in a reftable, or when `HEAD` names neither a branch
/// nor a commit.
pub(crate) fn arm(
    dir_fd: &OwnedFd,
    take_back: &WorktreeTakeBack,
    homes: &[PathBuf],
    grants: &[PathBuf],
) -> Result<(), String> {
    if take_back.git_dir.as_os_str().is_empty() || take_back.common_dir.as_os_str().is_empty() {
        return Err("it is not a linked worktree".to_string());
    }
    let git = Git::find().ok_or("no git program is on the launcher's PATH")?;
    let canonical = |path: &Path| {
        std::fs::canonicalize(path).map_err(|e| format!("cannot resolve {}: {e}", path.display()))
    };
    let git_dir = canonical(&take_back.git_dir)?;
    let common_dir = canonical(&take_back.common_dir)?;
    if git_dir.parent() != Some(common_dir.join("worktrees").as_path()) {
        return Err(format!(
            "{} is not a linked worktree's directory",
            git_dir.display()
        ));
    }
    // The worktree's top, as the host's `<git dir>/gitdir` names its `.git`
    // file. The launch's directory must lie in it (the launch may start
    // below it): the workspace's own `.git` file, which an earlier session
    // could rewrite, may name the Git directory of another worktree.
    let cwd = worktree_top(&git_dir)?;
    let launch = canonical(&take_back.cwd)?;
    if !launch.starts_with(&cwd) {
        return Err(format!(
            "{} names the Git directory of another worktree, {}",
            launch.display(),
            cwd.display()
        ));
    }
    let grants = home_layer::with_resolved(grants.to_vec());
    for dir in [&git_dir, &common_dir] {
        if !homes.iter().any(|home| dir.starts_with(home)) {
            return Err(format!(
                "{} does not lie in a home with a layer",
                dir.display()
            ));
        }
        if grants.iter().any(|grant| dir.starts_with(grant) || grant.starts_with(dir)) {
            return Err(format!("{} overlaps a writable grant", dir.display()));
        }
    }
    let objects = common_dir.join("objects");
    if !std::fs::symlink_metadata(&objects).is_ok_and(|meta| meta.is_dir()) {
        return Err(format!("{} is not a directory", objects.display()));
    }
    if std::fs::symlink_metadata(common_dir.join("reftable")).is_ok() {
        return Err("its refs are kept in a reftable".to_string());
    }
    let head = read_small(&git_dir.join("HEAD"))?;
    let format = run({
        let mut command = git.host(&common_dir);
        command.args(["rev-parse", "--show-object-format"]);
        command
    })
    .ok()
    .filter(|format| hex_len(format).is_some())
    .unwrap_or_else(|| (if head.len() == 64 { "sha256" } else { "sha1" }).to_string());
    let hex = hex_len(&format).unwrap_or(40);
    let (branch, old) = if let Some(branch) = head.strip_prefix("ref: ") {
        if !valid_branch(branch) || !git.accepts_ref(branch)? {
            return Err(format!("its HEAD names {branch}, which is not a branch"));
        }
        let old = host_value(&git, &common_dir, &format!("{branch}^{{commit}}"))?;
        (branch.to_string(), old)
    } else if is_hex(&head, hex) {
        (String::new(), head)
    } else {
        return Err("its HEAD names neither a branch nor a commit".to_string());
    };
    let entries = index_entries(&git, &git_dir);
    let record = Record {
        cwd,
        git_dir,
        common_dir,
        branch,
        old,
        format,
    };
    home_layer::write_launch_file(dir_fd, OsStr::new(INDEX_FILE), &entries)
        .and_then(|()| {
            home_layer::write_launch_file(dir_fd, OsStr::new(RECORD_FILE), &record.to_bytes())
        })
        .map_err(|e| format!("cannot record the worktree in the layer directory: {e}"))?;
    info!(
        ?record,
        "linked worktree: its commits come back at the end of the session"
    );
    Ok(())
}

/// The canonical top of the linked worktree whose Git directory is
/// `git_dir`, as the host's `<git_dir>/gitdir` names that worktree's `.git`
/// file: relative to the Git directory when written so (Git 2.48's relative
/// worktree paths), else absolute.
fn worktree_top(git_dir: &Path) -> Result<PathBuf, String> {
    let dot_git = read_small(&git_dir.join("gitdir"))?;
    let top = git_dir
        .join(dot_git)
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("{}/gitdir names no worktree", git_dir.display()))?;
    std::fs::canonicalize(&top).map_err(|e| format!("cannot resolve {}: {e}", top.display()))
}

/// Check a record read back from a launch directory as `arm` checked it
/// when it wrote it: a launch directory may have been put there by someone
/// else, so nothing in it is trusted. The paths must be canonical, the Git
/// directory one of the repository's linked worktrees, and, while that
/// worktree exists, the host must name the recorded directory as its top.
fn check_record(record: &Record) -> Result<(), String> {
    let canonical_as_is = |path: &Path| std::fs::canonicalize(path).is_ok_and(|real| real == path);
    if !canonical_as_is(&record.common_dir) {
        return Err(format!(
            "the recorded repository {} is not a canonical path",
            record.common_dir.display()
        ));
    }
    if record.git_dir.parent() != Some(record.common_dir.join("worktrees").as_path()) {
        return Err(format!(
            "the recorded {} is not a linked worktree's directory",
            record.git_dir.display()
        ));
    }
    if std::fs::symlink_metadata(&record.git_dir).is_ok() {
        if !canonical_as_is(&record.git_dir) {
            return Err(format!(
                "the recorded {} is not a canonical path",
                record.git_dir.display()
            ));
        }
        if worktree_top(&record.git_dir)? != record.cwd {
            return Err(format!(
                "the host does not name {} as the worktree of {}",
                record.cwd.display(),
                record.git_dir.display()
            ));
        }
    }
    Ok(())
}

/// A small text file of the host, trimmed.
fn read_small(path: &Path) -> Result<String, String> {
    let mut text = String::new();
    File::open(path)
        .and_then(|file| file.take(SMALL_FILE).read_to_string(&mut text))
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(text.trim().to_string())
}

/// What the layer's upper holds at a host path.
#[derive(Debug)]
enum Upper {
    /// Nothing: the path is as on the host.
    Absent,
    /// A whiteout: the session deleted it.
    Deleted,
    /// A regular file of at most the size asked for, with its content.
    File(Vec<u8>),
    /// A directory.
    Directory,
    /// Anything else (a link, a device, a file too big), or an entry that
    /// cannot be read.
    Other,
}

/// The layer's upper directories of a launch, by the mount points the setup
/// recorded.
struct Layers<'a> {
    dir_fd: &'a OwnedFd,
    parts: Vec<(OsString, PathBuf)>,
}

impl<'a> Layers<'a> {
    fn new(dir_fd: &'a OwnedFd) -> Result<Self, String> {
        let parts = home_layer::read_layer_parts(dir_fd)
            .map_err(|e| format!("cannot read which layers the session had: {e}"))?;
        Ok(Self { dir_fd, parts })
    }

    /// The slot and the path below its upper of the host path `path`: the
    /// part with the longest mount point holding it.
    fn locate(&self, path: &Path) -> Option<(&OsStr, Vec<OsString>)> {
        let (slot, point) = self
            .parts
            .iter()
            .filter(|(_, point)| path.starts_with(point))
            .max_by_key(|(_, point)| point.components().count())?;
        let mut names = Vec::new();
        for component in path.strip_prefix(point).ok()?.components() {
            match component {
                Component::Normal(name) => names.push(name.to_os_string()),
                _ => return None,
            }
        }
        Some((slot.as_os_str(), names))
    }

    /// Open the directory `names` below the slot's upper, never through a
    /// link; `Err(Upper)` says why not. The flag says that it is opaque or
    /// lies in an opaque directory: the host's entries do not show through
    /// there, so one missing from the upper is deleted.
    fn open_dir(&self, slot: &OsStr, names: &[OsString]) -> Result<(OwnedFd, bool), Upper> {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let mut fd = home_layer::open_at(self.dir_fd.as_raw_fd(), slot, flags)
            .and_then(|slot| home_layer::open_at(slot.as_raw_fd(), OsStr::new("upper"), flags))
            .map_err(|_| Upper::Other)?;
        let mut opaque = false;
        for name in names {
            match home_layer::stat_at(fd.as_raw_fd(), name) {
                Ok(stat) if stat.st_mode & libc::S_IFMT == libc::S_IFDIR => {}
                Ok(stat) if home_layer::is_whiteout(&stat) => return Err(Upper::Deleted),
                // A file in place of the directory: nothing lies below it.
                Ok(stat) if stat.st_mode & libc::S_IFMT == libc::S_IFREG => {
                    return Err(Upper::Deleted);
                }
                Ok(_) => return Err(Upper::Other),
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(Upper::Other),
                Err(_) if opaque => return Err(Upper::Deleted),
                Err(_) => return Err(Upper::Absent),
            }
            fd = home_layer::open_at(fd.as_raw_fd(), name, flags).map_err(|_| Upper::Other)?;
            opaque = opaque || is_opaque(&fd);
        }
        Ok((fd, opaque))
    }

    /// What the upper holds at the host path `path`, reading a regular file
    /// of at most `max` bytes.
    fn file(&self, path: &Path, max: u64) -> Upper {
        let Some((slot, mut names)) = self.locate(path) else {
            return Upper::Absent;
        };
        let Some(last) = names.pop() else {
            return Upper::Other;
        };
        let (dir, opaque) = match self.open_dir(slot, &names) {
            Ok(opened) => opened,
            Err(upper) => return upper,
        };
        match read_entry(&dir, &last, max) {
            Upper::Absent if opaque => Upper::Deleted,
            upper => upper,
        }
    }

    /// The entries of the directory at the host path `path` in the upper,
    /// opened never through a link.
    fn dir(&self, path: &Path) -> Option<(OwnedFd, Vec<OsString>)> {
        let (slot, names) = self.locate(path)?;
        let (fd, _) = self.open_dir(slot, &names).ok()?;
        let entries = home_layer::list_open(&fd).ok()?;
        Some((fd, entries))
    }
}

/// Whether the upper directory `dir` is opaque: made by the session in place
/// of a deleted one, so that nothing of the host's shows through it. The
/// layers are mounted with `userxattr`, which keeps the mark in
/// `user.overlay.opaque` (Documentation/filesystems/overlayfs.rst,
/// "whiteouts and opaque directories").
fn is_opaque(dir: &OwnedFd) -> bool {
    let mut value = [0u8; 1];
    // SAFETY: fgetxattr(2) with a NUL-terminated name, into a buffer of the
    // length given.
    let read = unsafe {
        libc::fgetxattr(
            dir.as_raw_fd(),
            c"user.overlay.opaque".as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    read == 1 && value[0] == b'y'
}

/// The entry `name` of `dir`: a regular file of at most `max` bytes is read.
fn read_entry(dir: &OwnedFd, name: &OsStr, max: u64) -> Upper {
    match home_layer::stat_at(dir.as_raw_fd(), name) {
        Ok(stat) if home_layer::is_whiteout(&stat) => return Upper::Deleted,
        Ok(stat) if stat.st_mode & libc::S_IFMT == libc::S_IFREG => {
            if u64::try_from(stat.st_size).unwrap_or(u64::MAX) > max {
                return Upper::Other;
            }
        }
        Ok(stat) if stat.st_mode & libc::S_IFMT == libc::S_IFDIR => return Upper::Directory,
        Ok(_) => return Upper::Other,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Upper::Absent,
        Err(_) => return Upper::Other,
    }
    let Ok(file) = open_entry(dir, name) else {
        return Upper::Other;
    };
    let mut bytes = Vec::new();
    match file.take(max + 1).read_to_end(&mut bytes) {
        Ok(_) if bytes.len() as u64 <= max => Upper::File(bytes),
        _ => Upper::Other,
    }
}

/// The regular file `name` of `dir`, opened never through a link.
fn open_entry(dir: &OwnedFd, name: &OsStr) -> std::io::Result<File> {
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let file = File::from(home_layer::open_at(dir.as_raw_fd(), name, flags)?);
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(file)
}

/// Copy the regular file `name` of `dir` (never through a link) to `to`.
fn copy_entry(dir: &OwnedFd, name: &OsStr, to: &Path) -> std::io::Result<()> {
    let mut from = open_entry(dir, name)?;
    let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(to)?;
    std::io::copy(&mut from, &mut out)?;
    Ok(())
}

/// The 40- or 64-digit id a ref file or a `HEAD` holds, if it holds one.
fn id_in(bytes: &[u8], hex: usize) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?.trim();
    is_hex(text, hex).then(|| text.to_string())
}

/// `branch`'s value in a `packed-refs` file.
fn packed_value(bytes: &[u8], branch: &str, hex: usize) -> Option<String> {
    // Another branch's name need not be UTF-8.
    let text = String::from_utf8_lossy(bytes);
    text.lines()
        .filter(|line| !line.starts_with('#') && !line.starts_with('^'))
        .filter_map(|line| line.split_once(' '))
        .find(|(_, name)| *name == branch)
        .and_then(|(id, _)| is_hex(id, hex).then(|| id.to_string()))
}

/// The value the session left on `branch`, when the layer holds one. A
/// loose ref wins over `packed-refs`, as in Git: when the upper has no loose
/// ref but the host has one, the host's shows through (no new value), and
/// the upper's `packed-refs` (rewritten when the session deleted another
/// packed ref) is not read for it. `Err` when the layer holds something
/// there that cannot be read: not the same as no new value.
fn branch_tip(
    layers: &Layers<'_>,
    record: &Record,
    branch: &str,
) -> Result<Option<String>, String> {
    let hex = record.hex_len();
    let loose = record.common_dir.join(branch);
    let packed = || match layers.file(&record.common_dir.join("packed-refs"), PACKED_REFS_MAX) {
        Upper::File(bytes) => Ok(packed_value(&bytes, branch, hex)),
        Upper::Absent | Upper::Deleted => Ok(None),
        _ => Err("the session's packed-refs cannot be read".to_string()),
    };
    let unreadable = || format!("the session's {branch} cannot be read");
    match layers.file(&loose, SMALL_FILE) {
        Upper::File(bytes) => id_in(&bytes, hex).map(Some).ok_or_else(unreadable),
        Upper::Absent if std::fs::symlink_metadata(&loose).is_ok() => Ok(None),
        // A directory there is no ref, as for Git.
        Upper::Absent | Upper::Deleted | Upper::Directory => packed(),
        Upper::Other => Err(unreadable()),
    }
}

/// What the session's `HEAD` names at the end.
#[derive(Debug)]
enum HeadAtEnd {
    /// What it named at the start (the recorded branch, or, for a detached
    /// record, the unchanged file).
    AsRecorded,
    /// Another branch than the recorded one.
    Branch(String),
    /// A commit (a detached `HEAD`).
    Detached(String),
    /// Nothing: the session deleted it.
    Gone,
    /// Something this cannot read, or a ref outside `refs/heads/`.
    Unreadable,
}

fn head_at_end(layers: &Layers<'_>, record: &Record) -> HeadAtEnd {
    let bytes = match layers.file(&record.git_dir.join("HEAD"), SMALL_FILE) {
        Upper::Absent => return HeadAtEnd::AsRecorded,
        Upper::Deleted => return HeadAtEnd::Gone,
        Upper::File(bytes) => bytes,
        _ => return HeadAtEnd::Unreadable,
    };
    let Ok(text) = std::str::from_utf8(&bytes).map(str::trim) else {
        return HeadAtEnd::Unreadable;
    };
    if let Some(branch) = text.strip_prefix("ref: ") {
        if branch == record.branch {
            HeadAtEnd::AsRecorded
        } else if valid_branch(branch) {
            HeadAtEnd::Branch(branch.to_string())
        } else {
            HeadAtEnd::Unreadable
        }
    } else if is_hex(text, record.hex_len()) {
        HeadAtEnd::Detached(text.to_string())
    } else {
        HeadAtEnd::Unreadable
    }
}

/// A new tip the session left.
#[derive(Debug)]
struct Candidate {
    /// `refs/heads/<name>`, or empty for a detached `HEAD`.
    branch: String,
    tip: String,
    /// The recorded ref (which may move), or where the session left `HEAD`
    /// (always kept aside).
    recorded: bool,
}

/// The new tips of the session: the recorded ref's, and the one where it
/// left `HEAD` when that is another branch or a detached `HEAD`. With them,
/// whether `HEAD` still names the recorded ref, and what in the layer cannot
/// be read (a commit may hang on it, so the layer must stay).
fn candidates(
    git: &Git,
    layers: &Layers<'_>,
    record: &Record,
) -> Result<(Vec<Candidate>, bool, Vec<String>), String> {
    let head = head_at_end(layers, record);
    let mut found = Vec::new();
    let mut unread = Vec::new();
    if matches!(head, HeadAtEnd::Unreadable) {
        unread.push("the session's HEAD cannot be read".to_string());
    }
    let mut tip_of = |branch: &str| {
        branch_tip(layers, record, branch).unwrap_or_else(|why| {
            unread.push(why);
            None
        })
    };
    let recorded_tip = if record.branch.is_empty() {
        match &head {
            HeadAtEnd::Detached(id) => Some(id.clone()),
            _ => None,
        }
    } else {
        tip_of(&record.branch)
    };
    if let Some(tip) = recorded_tip.filter(|tip| *tip != record.old) {
        found.push(Candidate {
            branch: record.branch.clone(),
            tip,
            recorded: true,
        });
    }
    let other = match &head {
        HeadAtEnd::Branch(branch) => match tip_of(branch) {
            // A name Git refuses is no branch: its tip is kept as a
            // detached `HEAD`'s.
            Some(tip) if !git.accepts_ref(branch)? => Some((String::new(), tip)),
            // New only when the host's branch of that name differs.
            Some(tip) => {
                let on_host = host_value(git, &record.common_dir, branch)?;
                (tip != on_host).then(|| (branch.clone(), tip))
            }
            None => None,
        },
        HeadAtEnd::Detached(id) if !record.branch.is_empty() => Some((String::new(), id.clone())),
        _ => None,
    };
    if let Some((branch, tip)) = other {
        if tip != record.old && !found.iter().any(|candidate| candidate.tip == tip) {
            found.push(Candidate {
                branch,
                tip,
                recorded: false,
            });
        }
    }
    // HEAD still names the recorded ref: its index may come back with it.
    let head_kept = matches!(head, HeadAtEnd::AsRecorded)
        || (record.branch.is_empty() && matches!(head, HeadAtEnd::Detached(_)));
    Ok((found, head_kept, unread))
}

/// The scratch repositories: `s` (the session's objects, re-hashed, with
/// the host's as alternates), `h` (the host's objects, and beside them the
/// packs that go to the host) and `q` (the session's loose objects as
/// copied, never trusted by name). Removed when dropped.
struct Scratch {
    top: PathBuf,
    s: PathBuf,
    h: PathBuf,
    q: PathBuf,
    /// The host's repository is a partial clone: it has promisor packs, and
    /// an object that one of their objects names may be missing.
    partial: bool,
    /// The objects of the promisor packs the session fetched.
    promised: HashSet<String>,
    /// The values of the host's refs: what they reach, the host has.
    known: Vec<String>,
    /// Why an object or a pack of the session's was left out.
    left_out: Vec<String>,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // A kept layer keeps the session's own files only.
        if let Err(e) = home_layer::remove_tree(&self.top) {
            debug!(dir = %self.top.display(), error = %e, "cannot remove the scratch repositories");
        }
    }
}

impl Scratch {
    fn new(git: &Git, dir: &Path, record: &Record) -> Result<Self, String> {
        let top = dir.join(SCRATCH_DIR);
        if std::fs::symlink_metadata(&top).is_ok() {
            home_layer::remove_tree(&top)
                .map_err(|e| format!("cannot clear {}: {e}", top.display()))?;
        }
        std::fs::create_dir(&top).map_err(|e| format!("cannot create {}: {e}", top.display()))?;
        let mut scratch = Self {
            s: top.join("s.git"),
            h: top.join("h.git"),
            q: top.join("q.git"),
            top,
            partial: false,
            promised: HashSet::new(),
            known: Vec::new(),
            left_out: Vec::new(),
        };
        let packs = record.common_dir.join("objects/pack");
        scratch.partial = std::fs::read_dir(&packs).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|entry| entry.file_name().as_bytes().ends_with(b".promisor"))
        });
        scratch.known = host_refs(git, record)?.into_iter().collect();
        let alternates = {
            let mut line = record.common_dir.join("objects").into_os_string().into_vec();
            line.push(b'\n');
            line
        };
        // A shallow host repository's boundary, from the host (never the
        // layer), so that a walk stops there as on the host.
        let shallow = std::fs::read(record.common_dir.join("shallow")).ok();
        for (repo, with_host) in [(&scratch.s, true), (&scratch.h, true), (&scratch.q, false)] {
            run(git.init(repo, &record.format)).map_err(|e| format!("git init: {e}"))?;
            if with_host {
                std::fs::write(repo.join("objects/info/alternates"), &alternates)
                    .map_err(|e| format!("cannot write alternates: {e}"))?;
                if let Some(shallow) = &shallow {
                    std::fs::write(repo.join("shallow"), shallow)
                        .map_err(|e| format!("cannot write shallow: {e}"))?;
                }
                if scratch.partial {
                    // Git heeds promisor packs only where a promisor remote
                    // is configured; this one has no address.
                    std::fs::OpenOptions::new()
                        .append(true)
                        .open(repo.join("config"))
                        .and_then(|mut config| {
                            config.write_all(b"[remote \"ah-take-back\"]\n\tpromisor = true\n")
                        })
                        .map_err(|e| format!("cannot write the configuration: {e}"))?;
                }
            }
        }
        Ok(scratch)
    }

    /// Bring the session's new objects into `s`, each re-hashed: the loose
    /// ones through a pack made from `q`, each pack through `index-pack`. An
    /// object the host has, and a pack file of a name the host has, are
    /// never taken from the layer (the session may have overwritten them).
    /// An object or a pack that cannot be read is left out (`left_out`); the
    /// checks of each tip decide then. Only the ids count here: a pack may
    /// also hold old objects of the host's that `git fsck` would refuse, so
    /// its rules are for the objects that go to the host
    /// ([`Self::export`]). `Err` is a failure to copy.
    fn import(&mut self, git: &Git, layers: &Layers<'_>, record: &Record) -> Result<(), String> {
        let hex = record.hex_len();
        let objects = record.common_dir.join("objects");
        let Some((objects_fd, fan_out)) = layers.dir(&objects) else {
            return Ok(());
        };
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // Every loose object the upper holds: its fan-out directory, its
        // entry name and its id.
        let mut found: Vec<(usize, OsString, String)> = Vec::new();
        let mut dirs: Vec<(OwnedFd, String)> = Vec::new();
        for prefix in &fan_out {
            let Some(prefix_text) = prefix.to_str().filter(|p| is_hex(p, 2)) else {
                continue;
            };
            let Ok(sub) = home_layer::open_at(objects_fd.as_raw_fd(), prefix, flags) else {
                continue;
            };
            let Ok(names) = home_layer::list_open(&sub) else {
                continue;
            };
            for name in names {
                if let Some(rest) = name.to_str().filter(|n| is_hex(n, hex - 2)) {
                    found.push((dirs.len(), name.clone(), format!("{prefix_text}{rest}")));
                }
            }
            dirs.push((sub, prefix_text.to_string()));
        }
        let ids: Vec<String> = found.iter().map(|(_, _, id)| id.clone()).collect();
        let new_ids: HashSet<String> = Self::missing(git, &self.h, &ids)?.into_iter().collect();
        let mut loose: Vec<String> = Vec::new();
        for (dir, name, id) in &found {
            if !new_ids.contains(id) {
                continue;
            }
            let (sub, prefix_text) = &dirs[*dir];
            let target = self.q.join("objects").join(prefix_text);
            std::fs::create_dir_all(&target)
                .map_err(|e| format!("cannot create {}: {e}", target.display()))?;
            if copy_entry(sub, name, &target.join(&id[2..])).is_ok() {
                loose.push(id.clone());
            }
        }
        if !loose.is_empty() && self.pack_loose(git, &loose)?.is_err() {
            // One damaged object must not cost the others: one at a time.
            for id in &loose {
                if let Err(why) = self.pack_loose(git, std::slice::from_ref(id))? {
                    warn!(id = %id, why = %why, "linked worktree: loose object left out");
                    self.left_out.push(format!("object {} is unreadable: {why}", short(id)));
                }
            }
        }
        let host_packs = objects.join("pack");
        if let Some((pack_fd, names)) = layers.dir(&host_packs) {
            for name in &names {
                if !name.as_bytes().ends_with(b".pack")
                    || std::fs::symlink_metadata(host_packs.join(name)).is_ok()
                {
                    continue;
                }
                let Ok(pack) = open_entry(&pack_fd, name) else {
                    continue;
                };
                let promisor = Path::new(name).with_extension("promisor").into_os_string();
                match self.index_pack(git, pack) {
                    Ok(hash) if self.partial && names.contains(&promisor) => {
                        self.mark_promised(git, &hash)?;
                    }
                    Ok(_) => {}
                    Err(why) => {
                        warn!(?name, why = %why, "linked worktree: a pack is left out");
                        // A name of the session's own choice is not quoted.
                        let shown = name
                            .to_str()
                            .filter(|name| {
                                name.strip_prefix("pack-")
                                    .and_then(|rest| rest.strip_suffix(".pack"))
                                    .is_some_and(|hash| is_hex(hash, record.hex_len()))
                            })
                            .unwrap_or("a pack");
                        self.left_out.push(format!("{shown} is unreadable: {why}"));
                    }
                }
            }
        }
        Ok(())
    }

    /// Pack the loose objects `ids` of `q` and index the pack into `s`. The
    /// inner `Err` is a damaged object; the outer one a failure to write.
    fn pack_loose(&self, git: &Git, ids: &[String]) -> Result<Result<(), String>, String> {
        let mut command = git.scratch(&self.q);
        command.args(["pack-objects", "-q", "--stdout"]);
        let bytes = match run_with_input(command, (ids.join("\n") + "\n").into_bytes()) {
            Ok(bytes) => bytes,
            Err(why) => return Ok(Err(why)),
        };
        let pack = self.top.join("loose.pack");
        std::fs::write(&pack, bytes).map_err(|e| format!("cannot write a pack: {e}"))?;
        let file = File::open(&pack).map_err(|e| format!("cannot open a pack: {e}"))?;
        Ok(self.index_pack(git, file).map(|_| ()))
    }

    /// `index-pack` the pack `pack` into `s`: every object's id is computed
    /// from its content. Returns the hash in the new pack's name.
    fn index_pack(&self, git: &Git, pack: File) -> Result<String, String> {
        let mut command = git.scratch(&self.s);
        command.args(["index-pack", "--stdin", "--fix-thin"]);
        command.stdin(pack);
        // `pack<TAB><hash>`.
        let printed = run(command)?;
        printed
            .split_whitespace()
            .last()
            .map(String::from)
            .ok_or_else(|| "git index-pack named no pack".to_string())
    }

    /// Mark the pack `hash` of `s` as a promisor pack, as the session's
    /// `git fetch` marked it, and note its objects.
    fn mark_promised(&mut self, git: &Git, hash: &str) -> Result<(), String> {
        let base = self.s.join("objects/pack").join(format!("pack-{hash}"));
        std::fs::write(base.with_extension("promisor"), "")
            .map_err(|e| format!("cannot mark a promisor pack: {e}"))?;
        let index = File::open(base.with_extension("idx"))
            .map_err(|e| format!("cannot open a pack's index: {e}"))?;
        let mut command = git.scratch(&self.s);
        command.arg("show-index").stdin(index);
        // `<offset> <id> (<crc>)` each.
        let listed = run(command)?;
        let ids = listed.lines().filter_map(|line| line.split_whitespace().nth(1));
        self.promised.extend(ids.map(String::from));
        Ok(())
    }

    /// Pack the objects `ids` (what `tip` needs and the host lacks) from `s`
    /// into `h`, as they go to the host: what the session fetched from a
    /// partial clone's remote in a promisor pack of its own, the rest in
    /// another. Each pack passes `git fsck`'s rules, and `tip` must then be
    /// complete in `h`. Returns the packs' hashes; on `Err`, `h` is as it
    /// was.
    fn export(
        &self,
        git: &Git,
        record: &Record,
        tip: &str,
        ids: &[String],
    ) -> Result<Vec<String>, String> {
        let (promised, own): (Vec<String>, Vec<String>) =
            ids.iter().cloned().partition(|id| self.promised.contains(id));
        let mut packs = Vec::new();
        let checked = [(promised, true), (own, false)]
            .into_iter()
            .filter(|(ids, _)| !ids.is_empty())
            .try_for_each(|(ids, promisor)| {
                self.export_pack(git, record, &ids, promisor, &mut packs)
            })
            .and_then(|()| needed_objects(git, self, &self.h, record, tip).map(|_| ()));
        if let Err(why) = checked {
            for hash in &packs {
                for extension in PACK_EXTENSIONS {
                    let _ = std::fs::remove_file(self.exported(hash, extension));
                }
            }
            return Err(why);
        }
        Ok(packs)
    }

    fn export_pack(
        &self,
        git: &Git,
        record: &Record,
        ids: &[String],
        promisor: bool,
        packs: &mut Vec<String>,
    ) -> Result<(), String> {
        let mut command = git.scratch(&self.s);
        command.args(["pack-objects", "-q"]).arg(self.h.join("objects/pack/pack"));
        let out = run_with_input(command, (ids.join("\n") + "\n").into_bytes())
            .map_err(|e| format!("cannot pack the session's objects: {e}"))?;
        let hash = String::from_utf8_lossy(&out).trim().to_string();
        if !is_hex(&hash, record.hex_len()) {
            return Err(format!("git pack-objects printed {hash:?}"));
        }
        packs.push(hash.clone());
        if promisor {
            std::fs::write(self.exported(&hash, "promisor"), "")
                .map_err(|e| format!("cannot mark a promisor pack: {e}"))?;
        }
        let mut command = git.scratch(&self.h);
        command.args(["index-pack", "--fsck-objects", "-o"]);
        command.arg(self.top.join("fsck.idx")).arg(self.exported(&hash, "pack"));
        run(command)
            .map(|_| ())
            .map_err(|e| format!("git fsck refuses one of its objects: {e}"))
    }

    /// The file `pack-<hash>.<extension>` of `h`.
    fn exported(&self, hash: &str, extension: &str) -> PathBuf {
        self.h.join("objects/pack").join(format!("pack-{hash}.{extension}"))
    }

    /// `why` a tip does not come back, with the first object or pack left
    /// out, as one short line.
    fn explain(&self, why: &str) -> String {
        let text = match self.left_out.first() {
            Some(left_out) => format!("{why} ({left_out})"),
            None => why.to_string(),
        };
        let line = text.lines().map(str::trim).collect::<Vec<_>>().join("; ");
        line.chars().take(REASON_CHARS).collect()
    }

    /// The ids of `ids` that `repo` does not have.
    fn missing(git: &Git, repo: &Path, ids: &[String]) -> Result<Vec<String>, String> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut command = git.scratch(repo);
        command.args(["cat-file", "--batch-check=%(objectname)"]);
        let out = run_with_input(command, (ids.join("\n") + "\n").into_bytes())?;
        Ok(String::from_utf8_lossy(&out)
            .lines()
            .filter_map(|line| line.strip_suffix(" missing"))
            .map(String::from)
            .collect())
    }
}

/// The files of an exported pack, in the order they reach the host: Git
/// uses a pack once its index is there.
const PACK_EXTENSIONS: [&str; 3] = ["pack", "promisor", "idx"];

/// The objects `tip` needs that neither the recorded value nor a ref of the
/// host reaches, all of them in `repo` (one of `scratch`'s). In a partial
/// clone, an object missing there is allowed only when an object of a
/// promisor pack names it: the host lacks those too, and fetches them when it
/// needs them. An object the session made is never one of these.
fn needed_objects(
    git: &Git,
    scratch: &Scratch,
    repo: &Path,
    record: &Record,
    tip: &str,
) -> Result<Vec<String>, String> {
    let incomplete = "objects its commits need are missing from the layer";
    let mut walk = git.scratch(repo);
    // `--ignore-missing`: a ref of the host whose own object is missing
    // there excludes nothing.
    walk.args(["rev-list", "--objects", "--ignore-missing"]);
    if scratch.partial {
        walk.arg("--missing=allow-promisor");
    }
    walk.arg("--stdin");
    let mut input = format!("{tip}\n");
    for id in scratch.known.iter().chain(Some(&record.old).filter(|old| !old.is_empty())) {
        input.push('^');
        input.push_str(id);
        input.push('\n');
    }
    let listed =
        run_with_input(walk, input.into_bytes()).map_err(|e| format!("{incomplete}: {e}"))?;
    let needed: Vec<String> = String::from_utf8_lossy(&listed)
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(String::from)
        .collect();
    // An older `rev-list` names a blob without looking for it.
    if !Scratch::missing(git, repo, &needed)?.is_empty() {
        return Err(incomplete.to_string());
    }
    Ok(needed)
}

/// Make `tip` ready for the host: check it in `s`, and export to `h` what the
/// host lacks of it. Returns the hashes of the packs to install; `Err` says
/// why the tip does not come back.
fn export_tip(
    git: &Git,
    scratch: &Scratch,
    record: &Record,
    tip: &str,
) -> Result<Vec<String>, String> {
    let kind = run({
        let mut command = git.scratch(&scratch.s);
        command.args(["cat-file", "-t", tip]);
        command
    });
    if kind.as_deref() != Ok("commit") {
        return Err(format!(
            "its tip {} is not a commit in the layer",
            short(tip)
        ));
    }
    let needed = needed_objects(git, scratch, &scratch.s, record, tip)?;
    let new = Scratch::missing(git, &scratch.h, &needed)?;
    scratch.export(git, record, tip, &new)
}

/// Whether `old` is an ancestor of `tip` in `s`.
fn is_ancestor(git: &Git, scratch: &Scratch, old: &str, tip: &str) -> Result<bool, String> {
    let mut command = git.scratch(&scratch.s);
    command.args(["merge-base", "--is-ancestor", old, tip]);
    let out = command.reliable_output().map_err(|e| format!("cannot run git: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
    }
}

/// Copy the pack `hash` (its index, and its promisor mark) from `h` into the
/// host's `objects/pack`, each under a temporary name and renamed into place.
fn install_pack(scratch: &Scratch, record: &Record, hash: &str) -> Result<(), String> {
    let target = record.common_dir.join("objects/pack");
    for extension in PACK_EXTENSIONS {
        let name = format!("pack-{hash}.{extension}");
        let from = scratch.exported(hash, extension);
        let to = target.join(&name);
        // No mark on a pack of the session's own objects.
        let unmarked = extension == "promisor" && !from.exists();
        if unmarked || std::fs::symlink_metadata(&to).is_ok() {
            continue;
        }
        let temporary = target.join(format!(".ah-take-back-{}-{name}", std::process::id()));
        let copied = std::fs::copy(from, &temporary)
            .and_then(|_| {
                std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o444))
            })
            .and_then(|()| File::open(&temporary).and_then(|file| file.sync_all()))
            .and_then(|()| std::fs::rename(&temporary, &to));
        if let Err(e) = copied {
            let _ = std::fs::remove_file(&temporary);
            return Err(format!("cannot add {} to {}: {e}", name, target.display()));
        }
    }
    Ok(())
}

/// What became of an attempt to move the recorded ref.
enum Moved {
    /// The ref moved; the note (empty, or `; ...`) goes on the end line.
    Yes(String),
    /// It did not, for this reason; the tip is kept aside.
    No(String),
    /// The ref no longer had the recorded value.
    ChangedOnHost,
    /// The worktree's `HEAD` on the host names something else now (a
    /// switch, or another worktree made at its path).
    HeadChanged,
    /// The worktree's index held staged changes at the start, which an
    /// index built from the tip would drop.
    StagedBefore,
}

/// Whether the index entries at the start (`expected`) differ from those
/// of the recorded commit's tree: changes were staged before the session.
/// Unknown counts as staged.
fn staged_before(
    git: &Git,
    scratch: &Scratch,
    record: &Record,
    expected: &[u8],
) -> Result<bool, String> {
    if record.old.is_empty() {
        return Ok(!expected.is_empty());
    }
    let at_old = scratch.top.join("index-old");
    let mut command = git.scratch(&scratch.s);
    command.env("GIT_INDEX_FILE", &at_old).args(["read-tree", record.old.as_str()]);
    if run(command).is_err() {
        return Ok(true);
    }
    let mut command = git.scratch(&scratch.s);
    command.env("GIT_INDEX_FILE", &at_old).args(["ls-files", "-s", "-z"]);
    // Unknown counts as staged, and the tip is kept aside.
    match run_with_input(command, Vec::new()) {
        Ok(entries) => Ok(entries != expected),
        Err(_) => Ok(true),
    }
}

/// Move the recorded ref to `tip` together with a new index built from it:
/// with Git's own `index.lock` held, only while the worktree's `HEAD` and
/// its index entries on the host are as they were at the start (`expected`),
/// and the ref has the recorded value as it is updated.
fn move_with_index(
    git: &Git,
    scratch: &Scratch,
    record: &Record,
    tip: &str,
    expected: Option<&[u8]>,
    message: &str,
) -> Result<Moved, String> {
    let Some(expected) = expected else {
        return Ok(Moved::No(
            "its index at the start was not recorded".to_string(),
        ));
    };
    if staged_before(git, scratch, record, expected)? {
        return Ok(Moved::StagedBefore);
    }
    let built = scratch.top.join("index");
    let mut command = git.scratch(&scratch.s);
    command.env("GIT_INDEX_FILE", &built).args(["read-tree", tip]);
    if let Err(e) = run(command) {
        return Ok(Moved::No(format!("its index cannot be built ({e})")));
    }
    let bytes = std::fs::read(&built).map_err(|e| format!("cannot read the built index: {e}"))?;
    let lock_path = record.git_dir.join("index.lock");
    let mut lock = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&lock_path)
    {
        Ok(lock) => lock,
        Err(e) => return Ok(Moved::No(format!("the worktree's index is locked ({e})"))),
    };
    let unlock = |why: String| {
        let _ = std::fs::remove_file(&lock_path);
        Ok(Moved::No(why))
    };
    let head_then = if record.branch.is_empty() {
        record.old.clone()
    } else {
        format!("ref: {}", record.branch)
    };
    if read_small(&record.git_dir.join("HEAD")).ok().as_deref() != Some(head_then.as_str()) {
        let _ = std::fs::remove_file(&lock_path);
        return Ok(Moved::HeadChanged);
    }
    if index_entries(git, &record.git_dir) != expected {
        return unlock("the worktree's index changed on the host".to_string());
    }
    if !index_is_plain(git, &record.git_dir) {
        return unlock(
            "the worktree's index has sparse, assume-unchanged or unmerged entries".to_string(),
        );
    }
    let (host_git_dir, host_ref) = if record.branch.is_empty() {
        (&record.git_dir, "HEAD")
    } else {
        (&record.common_dir, record.branch.as_str())
    };
    let old = if record.old.is_empty() {
        record.zero()
    } else {
        record.old.clone()
    };
    let mut command = match git.update_ref(record, host_git_dir, message) {
        Ok(command) => command,
        Err(e) => {
            let _ = std::fs::remove_file(&lock_path);
            return Err(e);
        }
    };
    if record.branch.is_empty() {
        command.arg("--no-deref");
    }
    command.args([host_ref, tip, old.as_str()]);
    if run(command).is_err() {
        let _ = std::fs::remove_file(&lock_path);
        return Ok(Moved::ChangedOnHost);
    }
    let written = lock
        .write_all(&bytes)
        .and_then(|()| lock.sync_all())
        .and_then(|()| std::fs::rename(&lock_path, record.git_dir.join("index")));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&lock_path);
        return Ok(Moved::Yes(format!(
            "; its index could not be written ({e}): {} reset -q rebuilds it",
            record.command()
        )));
    }
    Ok(Moved::Yes(String::new()))
}

/// Keep `candidate`'s tip as `refs/ah/kept/<launch>/<branch name>`
/// (`.../HEAD` for a detached `HEAD`): created, never moved.
fn keep(
    git: &Git,
    record: &Record,
    launch: &OsStr,
    candidate: &Candidate,
    message: &str,
) -> Result<String, String> {
    let tip = candidate.tip.as_str();
    let kept_name = candidate.branch.strip_prefix("refs/heads/").unwrap_or("HEAD");
    let kept = format!("{KEPT_PREFIX}/{}/{kept_name}", launch.to_string_lossy());
    let zero = record.zero();
    let mut command = git.update_ref(record, &record.common_dir, message)?;
    command.args([kept.as_str(), tip, zero.as_str()]);
    if let Err(e) = run(command) {
        if host_value(git, &record.common_dir, &kept)? != tip {
            return Err(format!("cannot keep the session's tip as {kept}: {e}"));
        }
    }
    Ok(kept)
}

/// What a take-back did.
#[derive(Debug, Default)]
pub(crate) struct Outcome {
    /// The end lines to print.
    pub(crate) lines: Vec<String>,
    /// The host paths whose writes it took back or kept aside, left out of
    /// the count of discarded files.
    pub(crate) settled: Vec<PathBuf>,
    /// The new tips that neither came back nor were kept aside, with the
    /// reason: only the layer holds them, so it must stay.
    left: Vec<String>,
}

/// How many attempts to take the commits back the launch directory `dir_fd`
/// counts.
fn attempts(dir_fd: &OwnedFd) -> u64 {
    match home_layer::stat_at(dir_fd.as_raw_fd(), OsStr::new(ATTEMPTS_FILE)) {
        Ok(stat) => u64::try_from(stat.st_size).unwrap_or(MAX_ATTEMPTS),
        Err(_) => 0,
    }
}

/// Take back the commits of the launch whose directory is `dir` (open at
/// `dir_fd`, named `launch` in the layer root), and say on standard error
/// what became of them. Returns the paths it settled
/// ([`Outcome::settled`]) when the layer may go, or `None` when the layer
/// still holds commits and must be kept.
pub(crate) fn take_back_and_report(
    dir_fd: &OwnedFd,
    dir: &Path,
    launch: &OsStr,
) -> Option<Vec<PathBuf>> {
    let why = match take_back(dir_fd, dir, launch) {
        Ok(outcome) => {
            for line in &outcome.lines {
                report(line);
            }
            if outcome.left.is_empty() {
                return Some(outcome.settled);
            }
            outcome.left.join("; ")
        }
        Err(why) => why,
    };
    report_kept(dir_fd, dir, &why);
    None
}

/// Take back the commits of the launch whose directory is `dir` (open at
/// `dir_fd`, named `launch` in the layer root), if it recorded a worktree.
/// `Err` means the take-back could not run, or ran [`MAX_ATTEMPTS`] times
/// already: the layer must be kept, as when [`Outcome::left`] names a tip.
fn take_back(dir_fd: &OwnedFd, dir: &Path, launch: &OsStr) -> Result<Outcome, String> {
    let bytes = match read_entry(dir_fd, OsStr::new(RECORD_FILE), SMALL_FILE * 16) {
        Upper::File(bytes) => bytes,
        Upper::Absent => return Ok(Outcome::default()),
        _ => return Err("the worktree record is not a regular file".to_string()),
    };
    let made = attempts(dir_fd);
    if made >= MAX_ATTEMPTS {
        return Err(format!("{made} attempts did not bring them back"));
    }
    // Counted first: an attempt that is killed, or never ends, counts too.
    home_layer::append_launch_file(dir_fd, OsStr::new(ATTEMPTS_FILE), b".")
        .map_err(|e| format!("cannot count the attempt in its layer directory: {e}"))?;
    let record = Record::parse(&bytes).ok_or("the worktree record cannot be read")?;
    let git = Git::find().ok_or("no git program is on the launcher's PATH")?;
    // A later launch's sweep may find the repository gone: the commits have
    // nowhere to go, and the layer is kept (each sweep says so).
    if !std::fs::symlink_metadata(record.common_dir.join("objects")).is_ok_and(|m| m.is_dir()) {
        return Err(format!(
            "its repository {} no longer exists",
            record.common_dir.display()
        ));
    }
    check_record(&record)?;
    // Or the worktree gone (`git worktree remove`): its tips are then kept
    // aside in the repository, and nothing moves.
    let worktree_gone = !std::fs::symlink_metadata(&record.git_dir).is_ok_and(|m| m.is_dir());
    // Nothing on the host changes when they cannot be listed.
    git.configured_hooks(&record)?;
    let layers = Layers::new(dir_fd)?;
    let (found, head_kept, unread) = candidates(&git, &layers, &record)?;
    let mut outcome = Outcome {
        left: unread,
        ..Outcome::default()
    };
    if found.is_empty() {
        debug!(?record, "linked worktree: no new commit to take back");
        return Ok(outcome);
    }
    let mut scratch = Scratch::new(&git, dir, &record)?;
    scratch.import(&git, &layers, &record)?;
    let mut packs: Vec<String> = Vec::new();
    let mut good: Vec<Candidate> = Vec::new();
    for candidate in found {
        match export_tip(&git, &scratch, &record, &candidate.tip) {
            Ok(exported) => {
                packs.extend(exported);
                good.push(candidate);
            }
            Err(why) => outcome.left.push(format!(
                "the session's commits on {} did not come back: {}",
                record.name_of(&candidate.branch),
                scratch.explain(&why)
            )),
        }
    }
    if good.is_empty() {
        return Ok(outcome);
    }
    for hash in &packs {
        install_pack(&scratch, &record, hash)?;
    }
    // What the end lines account for: the objects, the reflogs, the worktree's
    // HEAD and index, and each tip's ref.
    outcome.settled.extend([
        record.common_dir.join("objects"),
        record.common_dir.join("logs"),
        record.git_dir.join("logs"),
        record.git_dir.join("HEAD"),
        record.git_dir.join("index"),
        record.git_dir.join("ORIG_HEAD"),
        record.git_dir.join("COMMIT_EDITMSG"),
    ]);
    let expected = match read_entry(dir_fd, OsStr::new(INDEX_FILE), INDEX_ENTRIES_MAX) {
        Upper::File(bytes) => Some(bytes),
        _ => None,
    };
    let message = format!(
        "ah: commits of sandbox session {}",
        launch.to_string_lossy()
    );
    let command = if worktree_gone {
        format!("git --git-dir={}", shell_word(&record.common_dir))
    } else {
        record.command()
    };
    for candidate in good {
        let name = record.name_of(&candidate.branch);
        if !candidate.branch.is_empty() {
            outcome.settled.push(record.common_dir.join(&candidate.branch));
        }
        if worktree_gone {
            let kept = keep(&git, &record, launch, &candidate, &message)?;
            outcome.lines.push(format!(
                "ah: the worktree {} is gone, so the session's commits on {name} moved nothing; \
                 they are kept as {kept}. To look at them: {command} log {}",
                record.cwd.display(),
                word(&kept)
            ));
            continue;
        }
        if !candidate.recorded {
            let kept = keep(&git, &record, launch, &candidate, &message)?;
            // A branch the host lacks is made from the kept tip; any other
            // tip is only named.
            let on_host = host_value(&git, &record.common_dir, &candidate.branch)?;
            let take = match candidate.branch.strip_prefix("refs/heads/") {
                Some(branch) if on_host.is_empty() => {
                    format!(
                        "To take them: {command} branch {} {}",
                        word(branch),
                        word(&kept)
                    )
                }
                _ => format!("To look at them: {command} log {}", word(&kept)),
            };
            outcome.lines.push(format!(
                "ah: the session left the worktree on {name}, with commits of its own; they are \
                 kept as {kept}. {take}"
            ));
            continue;
        }
        let (host_git_dir, host_ref) = if record.branch.is_empty() {
            (record.git_dir.clone(), "HEAD".to_string())
        } else {
            (record.common_dir.clone(), record.branch.clone())
        };
        let on_host = host_value(&git, &host_git_dir, &host_ref)?;
        if on_host == candidate.tip {
            debug!(?record, "linked worktree: the commits came back already");
            continue;
        }
        let fast_forward =
            record.old.is_empty() || is_ancestor(&git, &scratch, &record.old, &candidate.tip)?;
        let moved_on_host = on_host != record.old;
        // How the end line says it, and the command that takes the tip.
        let mut look = false;
        let why = if !fast_forward {
            format!("they are not a fast-forward of it ({})", short(&record.old))
        } else if moved_on_host {
            String::new()
        } else if !head_kept {
            "the session switched the worktree to another branch".to_string()
        } else {
            let tip = candidate.tip.as_str();
            match move_with_index(&git, &scratch, &record, tip, expected.as_deref(), &message)? {
                Moved::Yes(note) => {
                    let was = if record.old.is_empty() {
                        "unborn".to_string()
                    } else {
                        short(&record.old)
                    };
                    outcome.lines.push(format!(
                        "ah: the session's commits came back: {name} is now {} (was {was}){note}",
                        short(tip)
                    ));
                    continue;
                }
                Moved::No(why) => why,
                Moved::ChangedOnHost => String::new(),
                Moved::HeadChanged => {
                    // A reset would move whatever the worktree is on now.
                    look = true;
                    "the worktree's HEAD changed on the host".to_string()
                }
                Moved::StagedBefore => {
                    // A reset would drop what was staged.
                    look = true;
                    "changes were staged in the worktree before the session".to_string()
                }
            }
        };
        let kept = keep(&git, &record, launch, &candidate, &message)?;
        let kept_word = word(&kept);
        outcome.lines.push(if look {
            format!(
                "ah: the session's commits did not move {name}: {why}; they are kept as {kept}. \
                 To look at them: {command} log {kept_word}"
            )
        } else if why.is_empty() {
            format!(
                "ah: {name} moved on the host during the session, so the session's commits did \
                 not move it; they are kept as {kept}. To take them: {command} merge {kept_word}"
            )
        } else {
            format!(
                "ah: the session's commits did not move {name}: {why}; they are kept as {kept}. \
                 To take them: {command} reset {kept_word}"
            )
        });
    }
    Ok(outcome)
}

fn short(id: &str) -> String {
    id.chars().take(12).collect()
}

/// Whether the launch directory `dir_fd` holds commits not taken back yet.
pub(crate) fn pending(dir_fd: &OwnedFd) -> bool {
    // One that cannot be read counts: its layer must not go unseen.
    !matches!(
        read_entry(dir_fd, OsStr::new(RECORD_FILE), SMALL_FILE * 16),
        Upper::Absent
    )
}

/// Say at the start what happens to the commits of the linked worktree
/// `take_back`: they come back when the session ends, or (`refused`, with
/// the reason) its metadata stays read-only and they fail.
pub(crate) fn report_worktree(take_back: &WorktreeTakeBack, refused: Option<&str>) {
    let mut stderr = std::io::stderr().lock();
    match refused {
        None => {
            let _ = writeln!(
                stderr,
                "ah: this worktree's Git metadata {} lies outside the workspace; the session's \
                 commits stay in its home layer and come back when it ends (a branch moves only \
                 on a fast-forward; other tips are kept under {KEPT_PREFIX}/)",
                printable(&take_back.common_dir.to_string_lossy())
            );
        }
        Some(why) => {
            for metadata in &take_back.read_only {
                let _ = writeln!(
                    stderr,
                    "ah: this workspace's Git metadata {} lies outside it and is read-only in the \
                     sandbox ({}), so commits fail; launch with --mount-rw {} to keep them",
                    printable(&metadata.to_string_lossy()),
                    printable(why),
                    printable(&shell_word(metadata))
                );
            }
        }
    }
}

/// Print `line`, an end line of the take-back.
fn report(line: &str) {
    let line = printable(line);
    let _ = writeln!(std::io::stderr().lock(), "{line}");
    info!(line, "linked worktree: take-back reported");
}

/// The new tips in the layer of the launch directory `dir` (open at `dir_fd`)
/// that no ref of the host has, each with the command that prints its commits
/// as patches: the host's repository with the layer's objects beside its own.
/// `None` when the record fails its check, the repository is gone or the
/// layer cannot be read.
fn left_behind(dir_fd: &OwnedFd, dir: &Path) -> Option<Vec<(String, String)>> {
    let Upper::File(bytes) = read_entry(dir_fd, OsStr::new(RECORD_FILE), SMALL_FILE * 16) else {
        return None;
    };
    let record = Record::parse(&bytes)?;
    // The command runs with that repository's configuration.
    check_record(&record).ok()?;
    let layers = Layers::new(dir_fd).ok()?;
    let mut tips: Vec<String> = Vec::new();
    if !record.branch.is_empty() {
        tips.extend(branch_tip(&layers, &record, &record.branch).ok().flatten());
    }
    match head_at_end(&layers, &record) {
        HeadAtEnd::Branch(branch) => {
            tips.extend(branch_tip(&layers, &record, &branch).ok().flatten());
        }
        HeadAtEnd::Detached(id) => tips.push(id),
        _ => {}
    }
    // Came back or kept aside. When the host's refs cannot be listed, every
    // new tip is named.
    let mut on_host = HashSet::new();
    if let Some(git) = Git::find() {
        on_host.extend(host_refs(&git, &record).unwrap_or_default());
        on_host.extend(host_value(&git, &record.git_dir, "HEAD").ok());
    }
    let (slot, names) = layers.locate(&record.common_dir.join("objects"))?;
    let mut objects = dir.join(slot).join("upper");
    objects.extend(names);
    let mut left: Vec<(String, String)> = Vec::new();
    for tip in tips {
        if tip == record.old || on_host.contains(&tip) || left.iter().any(|(id, _)| *id == tip) {
            continue;
        }
        let range = if record.old.is_empty() {
            format!("--root {tip}")
        } else {
            format!("{}..{tip}", record.old)
        };
        let command = format!(
            "GIT_ALTERNATE_OBJECT_DIRECTORIES={} git --git-dir={} format-patch --stdout {range}",
            shell_word(&objects),
            shell_word(&record.common_dir)
        );
        left.push((tip, command));
    }
    Some(left)
}

/// Say that the layer of the launch directory `dir` (open at `dir_fd`) is
/// kept because it still holds commits, whether a launch tries again, and how
/// a person reads or discards them. The reason may quote a name the session
/// chose: it has a line of its own, and so has each command.
fn report_kept(dir_fd: &OwnedFd, dir: &Path, why: &str) {
    // The full path, the one a person would remove.
    let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let dir = dir.as_path();
    let made = attempts(dir_fd);
    let again = if made < MAX_ATTEMPTS {
        format!(
            "the next launch with a home layer tries again ({made} of {MAX_ATTEMPTS} attempts made)"
        )
    } else {
        format!(
            "no launch tries again by itself (to have the next one try, remove {})",
            shell_word(&dir.join(ATTEMPTS_FILE))
        )
    };
    let mut lines = vec![
        format!(
            "ah: cannot take back all of the session's commits in its linked worktree; its layer \
             is kept, and {again}; to discard for good the commits only it holds, remove {}",
            shell_word(dir)
        ),
        format!("ah: the reason: {why}"),
    ];
    for (tip, command) in left_behind(dir_fd, dir).unwrap_or_default() {
        lines.push(format!(
            "ah: to read the commits up to {} as patches (merge commits are left out; `log -p -m` \
             in place of `format-patch --stdout` shows them too):",
            short(&tip)
        ));
        lines.push(format!("    {command}"));
    }
    let mut stderr = std::io::stderr().lock();
    for line in &lines {
        let _ = writeln!(stderr, "{}", printable(line));
    }
    drop(stderr);
    warn!(dir = %dir.display(), why, "linked worktree: take-back failed; layer kept");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Record {
        Record {
            cwd: PathBuf::from("/w/t"),
            git_dir: PathBuf::from("/h/r/.git/worktrees/t"),
            common_dir: PathBuf::from("/h/r/.git"),
            branch: "refs/heads/side".to_string(),
            old: "a".repeat(40),
            format: "sha1".to_string(),
        }
    }

    /// A record read back is checked as `arm` checked it: the host must
    /// name the recorded directory as the worktree of the recorded Git
    /// directory, so a record (or a rewritten `.git` file) that pairs one
    /// worktree's directory with another worktree's Git directory is refused.
    #[test]
    fn a_record_naming_another_worktree_is_refused() {
        let scratch = tempfile::Builder::new()
            .prefix("ah-take-back-unit-")
            .tempdir_in("/var/tmp")
            .expect("scratch dir");
        let base = std::fs::canonicalize(scratch.path()).unwrap();
        let common_dir = base.join("r/.git");
        let git_dir = common_dir.join("worktrees/t");
        let top = base.join("t");
        let other = base.join("other");
        for dir in [&git_dir, &top, &other] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(
            git_dir.join("gitdir"),
            format!("{}\n", top.join(".git").display()),
        )
        .unwrap();
        let good = Record {
            cwd: top.clone(),
            git_dir: git_dir.clone(),
            common_dir: common_dir.clone(),
            ..record()
        };
        assert_eq!(check_record(&good), Ok(()));
        assert_eq!(worktree_top(&git_dir), Ok(top.clone()));
        let other_worktree = Record {
            cwd: other.clone(),
            ..good.clone()
        };
        assert!(check_record(&other_worktree).is_err());
        let outside = Record {
            git_dir: base.join("r/.git/elsewhere/t"),
            ..good.clone()
        };
        assert!(check_record(&outside).is_err());
        // A relative `gitdir` (Git 2.48) names the same top.
        std::fs::write(git_dir.join("gitdir"), "../../../../t/.git\n").unwrap();
        assert_eq!(check_record(&good), Ok(()));
    }

    /// `arm` refuses a workspace whose `.git` file names the Git directory
    /// of another worktree (one an earlier session could have rewritten):
    /// the launch directory must lie in the top the host's `gitdir` names.
    /// Control: the same launch with its own worktree's Git directory arms,
    /// and writes its record. Skipped without a `git` on `PATH`.
    #[test]
    fn arm_refuses_a_workspace_naming_another_worktrees_git_dir() {
        use ah_process_output::ReliableOutput as _;
        let Some(_git) = Git::find() else {
            ci_skip_tracker::skip_void!("no git on PATH");
        };
        let scratch = tempfile::Builder::new()
            .prefix("ah-take-back-arm-")
            .tempdir_in("/var/tmp")
            .expect("scratch dir");
        let base = std::fs::canonicalize(scratch.path()).unwrap();
        let repo = base.join("repo");
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .env("HOME", &base)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .stdin(Stdio::null())
                .reliable_output()
                .expect("git runs");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        let repo_text = repo.to_string_lossy().to_string();
        git(&["init", "-q", "-b", "main", &repo_text]);
        git(&[
            "-C",
            &repo_text,
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ]);
        for name in ["wt", "other"] {
            let path = base.join(name).to_string_lossy().to_string();
            git(&["-C", &repo_text, "worktree", "add", "-q", "-b", name, &path]);
        }
        let common_dir = repo.join(".git");
        let launch = base.join("launch");
        std::fs::create_dir(&launch).unwrap();
        let dir_fd = OwnedFd::from(File::open(&launch).unwrap());
        let homes = vec![base.clone()];
        let take_back = |git_dir: &str| WorktreeTakeBack {
            cwd: base.join("wt"),
            git_dir: common_dir.join("worktrees").join(git_dir),
            common_dir: common_dir.clone(),
            read_only: Vec::new(),
        };
        let refused = arm(&dir_fd, &take_back("other"), &homes, &[]);
        assert!(
            refused.as_ref().is_err_and(|why| why.contains("another worktree")),
            "a workspace naming another worktree's Git directory armed: {refused:?}"
        );
        assert!(
            !launch.join(RECORD_FILE).exists(),
            "the refused launch wrote a record"
        );
        let armed = arm(&dir_fd, &take_back("wt"), &homes, &[]);
        assert_eq!(
            armed,
            Ok(()),
            "control: the worktree's own Git directory arms"
        );
        assert!(
            launch.join(RECORD_FILE).is_file(),
            "control: the record is written"
        );
    }

    #[test]
    fn a_record_reads_back_and_a_bad_one_is_refused() {
        let record = record();
        assert_eq!(Record::parse(&record.to_bytes()), Some(record.clone()));
        let detached = Record {
            branch: String::new(),
            ..record.clone()
        };
        assert_eq!(Record::parse(&detached.to_bytes()), Some(detached));
        for bad in [
            Record {
                branch: "refs/tags/v1".to_string(),
                ..record.clone()
            },
            Record {
                branch: "refs/heads/../x".to_string(),
                ..record.clone()
            },
            Record {
                old: "xyz".to_string(),
                ..record.clone()
            },
            Record {
                format: "md5".to_string(),
                ..record.clone()
            },
            Record {
                cwd: PathBuf::from("relative"),
                ..record.clone()
            },
            Record {
                common_dir: PathBuf::from("relative"),
                ..record
            },
        ] {
            assert_eq!(Record::parse(&bad.to_bytes()), None, "{bad:?}");
        }
    }

    #[test]
    fn refs_are_read_from_loose_files_and_packed_refs() {
        let id = "b".repeat(40);
        assert_eq!(id_in(format!("{id}\n").as_bytes(), 40), Some(id.clone()));
        assert_eq!(id_in(b"ref: refs/heads/x\n", 40), None);
        let packed = format!(
            "# pack-refs with: peeled fully-peeled sorted\n{} refs/heads/main\n{id} \
             refs/heads/side\n^{}\n",
            "c".repeat(40),
            "d".repeat(40)
        );
        assert_eq!(
            packed_value(packed.as_bytes(), "refs/heads/side", 40),
            Some(id)
        );
        assert_eq!(
            packed_value(packed.as_bytes(), "refs/heads/other", 40),
            None
        );
    }

    #[test]
    fn a_hook_is_named_by_its_configuration_key() {
        assert_eq!(hook_name(b"hook.lint.command"), Some(b"lint".as_slice()));
        assert_eq!(hook_name(b"hook.a=b.c.event"), Some(b"a=b.c".as_slice()));
        // No hook's own setting: `[hook] jobs = 2`.
        assert_eq!(hook_name(b"hook.jobs"), None);
        assert_eq!(hook_name(b""), None);
    }

    /// Git judges a ref's name: these pass the plain check of the record and
    /// Git refuses them all the same. Skipped without a `git` on `PATH`.
    #[test]
    fn git_judges_a_branch_name() {
        let Some(git) = Git::find() else {
            ci_skip_tracker::skip_void!("no git on PATH");
        };
        assert_eq!(git.accepts_ref("refs/heads/feature/x"), Ok(true));
        for refused in ["a..b", "x@{1}", "x.lock/y", "a."] {
            let name = format!("refs/heads/{refused}");
            assert_eq!(git.accepts_ref(&name), Ok(false), "{name}");
        }
    }

    #[test]
    fn only_plain_branches_are_taken_back() {
        assert!(valid_branch("refs/heads/feature/x"));
        assert!(!valid_branch("refs/heads/"));
        assert!(!valid_branch("refs/heads/a/../b"));
        assert!(!valid_branch("refs/heads/a b"));
        assert!(!valid_branch("refs/heads/x.lock"));
        assert!(!valid_branch("refs/heads/-M"));
        assert!(!valid_branch("refs/heads/a/-f"));
        assert!(!valid_branch("refs/heads/.hidden"));
        assert!(!valid_branch("refs/remotes/origin/main"));
    }

    #[test]
    fn printed_names_cannot_run_code_or_control_the_terminal() {
        // A branch a session may create: Git accepts `$`, `(`, `;` and `'`.
        let branch = "x$(sh${IFS}/w/p);y'z";
        assert_eq!(word(branch), "'x$(sh${IFS}/w/p);y'\\''z'");
        assert_eq!(word("refs/ah/kept/1-2-0/main"), "refs/ah/kept/1-2-0/main");
        assert_eq!(
            printable("a\u{1b}]0;t\u{7}b\u{9b}c"),
            "a\\u{1b}]0;t\\u{7}b\\u{9b}c"
        );
        assert_eq!(printable("plain é"), "plain é");
    }

    #[test]
    fn printed_paths_are_one_shell_word() {
        assert_eq!(shell_word(Path::new("/h/r/.git")), "/h/r/.git");
        assert_eq!(shell_word(Path::new("/h/a b")), "'/h/a b'");
        assert_eq!(shell_word(Path::new("/h/it's")), "'/h/it'\\''s'");
        let record = record();
        assert_eq!(
            record.command(),
            "git --git-dir=/h/r/.git/worktrees/t --work-tree=/w/t"
        );
        assert_eq!(record.name_of("refs/heads/side"), "branch side of /w/t");
        assert_eq!(record.name_of(""), "the detached HEAD of /w/t");
    }
}
