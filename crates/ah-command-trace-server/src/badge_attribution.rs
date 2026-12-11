// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Badge attribution from the session's command trace
//! (`specs/Public-Telemetry-Badges.md` § "Command Trace & Ref Observation").
//!
//! The command-trace shim reports every process the session's agent starts —
//! the session's process tree — as `CommandStart` / `CommandChunk` /
//! `CommandEnd` notifications. [`BadgeAttributionObserver`] watches them for
//! the two kinds of command whose effects a badge counts:
//!
//! - a Git command that creates commits (`git commit`, `merge`,
//!   `cherry-pick`, `revert`, `am`, `rebase`): when it exits successfully,
//!   the commits it created — `HEAD`'s first-parent chain back to the first
//!   commit committed before the command started — become
//!   `SessionGitCommitAttributed` events;
//! - a forge CLI request command (`gh pr create|merge|edit|ready|reopen`,
//!   `glab mr create|merge|update|reopen`): when it exits successfully, the
//!   request its output (or its command line) names becomes a
//!   `SessionPullRequestAttributed` event, followed by a
//!   `SessionPullRequestBaseBranch` event when the command line names the
//!   request's base (target) branch (`--base`, `--target-branch`).
//!
//! This complements the session's `start..end` range attribution at
//! finalization (`session_git`): it also sees commits in repositories that
//! joined the workspace during the session (a clone the agent made), whose
//! range is never attributed because their history predates the session.
//! Both may record the same commit; readers deduplicate on
//! `(repo_fingerprint, commit_sha)`.
//!
//! [`BadgeAttributionObserver::observe`] is cheap and never blocks: it only
//! keeps per-command state. Reading Git happens in the [`AttributionJob`] it
//! returns at a qualifying command's end, which the caller runs on a blocking
//! thread.

use ah_badge_attribution::forge::{self, ForgeCommand};
use ah_badge_attribution::{
    PullRequestAttribution, RepoFingerprints, RepoIdentity, commit_events, git,
    pull_request_base_branch_event, pull_request_event,
};
use ah_command_trace_proto::Request;
use ah_rest_api_contract::SessionEvent;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// How much of a forge command's output is kept to find the request it
/// reports. The URL or `#N` reference is printed in the first lines; the cap
/// bounds memory for a command that prints far more.
const MAX_CAPTURED_OUTPUT: usize = 64 * 1024;

/// The most started commands the observer keeps at once while they await
/// their end (agent-harbor #640).
///
/// The map is filled from the session's own trace, so without a bound a
/// session could grow it without end: a `CommandStart` for a `git commit`
/// under a new command id costs one frame, and a process that never sends its
/// `CommandEnd` (it was killed, or it lies) is never removed. A session runs
/// a handful of commit-creating or forge commands at a time, so 256 is far
/// above legitimate use. When the map is full, the command that started
/// first is dropped for the new one: it is the likeliest to have died without
/// an end, and a commit it made is still attributed by the session's
/// `start..end` range at finalization.
pub const MAX_TRACKED_COMMANDS: usize = 256;

/// The longest directory a tracked command is kept with: 64 KiB, far above
/// any path the platforms resolve (Linux's `PATH_MAX` is 4096 bytes, a
/// Windows long path 32,767 UTF-16 units). With [`MAX_CAPTURED_OUTPUT`] and
/// [`MAX_TRACKED_COMMANDS`], it bounds what the map holds at 256 x 128 KiB =
/// 32 MiB, whatever the trace says. A command started in a longer one is not
/// tracked.
pub const MAX_TRACKED_DIRECTORY_BYTES: usize = 64 * 1024;

/// The Git subcommands that create commits in the current repository.
const COMMIT_CREATING_SUBCOMMANDS: &[&str] =
    &["commit", "merge", "cherry-pick", "revert", "am", "rebase"];

/// What a tracked command is.
#[derive(Debug, Clone)]
enum TrackedKind {
    /// A commit-creating Git command, run in this repository directory.
    Git,
    /// A forge CLI request command.
    Forge(ForgeCommand),
}

#[derive(Debug)]
struct Tracked {
    kind: TrackedKind,
    cwd: PathBuf,
    start_secs: i64,
    output: Vec<u8>,
    /// The order the command was tracked in; the smallest is dropped first
    /// when the map is full.
    order: u64,
}

/// Watches one session's command trace for commit-creating Git commands and
/// forge request commands. See the module documentation.
pub struct BadgeAttributionObserver {
    session_id: String,
    workspace_root: Option<PathBuf>,
    commands: Mutex<HashMap<u64, Tracked>>,
    /// The next [`Tracked::order`].
    next_order: AtomicU64,
    /// `(repo_fingerprint, commit_sha)` / request keys already emitted, so a
    /// `git rebase` and the `git commit` it runs record a commit once.
    emitted: Arc<Mutex<HashSet<String>>>,
}

impl BadgeAttributionObserver {
    /// Observe the session `session_id`, whose workspace is `workspace_root`
    /// (the project whose fingerprint the commits carry; see
    /// [`RepoFingerprints::of`]).
    pub fn new(session_id: impl Into<String>, workspace_root: Option<PathBuf>) -> Self {
        Self {
            session_id: session_id.into(),
            workspace_root,
            commands: Mutex::new(HashMap::new()),
            next_order: AtomicU64::new(0),
            emitted: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    fn commands(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Tracked>> {
        self.commands.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Feed one trace notification. Returns the attribution work for a
    /// qualifying command that just exited successfully; the caller runs it
    /// with [`AttributionJob::run`] off the async runtime.
    pub fn observe(&self, request: &Request) -> Option<AttributionJob> {
        match request {
            Request::CommandStart(start) if start.command_id != 0 => {
                let args: Vec<String> = start
                    .args
                    .iter()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .collect();
                let cwd = PathBuf::from(String::from_utf8_lossy(&start.cwd).into_owned());
                let (kind, cwd) = classify(&args, &cwd)?;
                if cwd.as_os_str().len() > MAX_TRACKED_DIRECTORY_BYTES {
                    tracing::debug!(
                        bytes = cwd.as_os_str().len(),
                        "not tracking a command started in a directory longer than any path"
                    );
                    return None;
                }
                let start_secs = i64::try_from(start.start_time_ns / 1_000_000_000).ok()?;
                let order = self.next_order.fetch_add(1, Ordering::Relaxed);
                let mut commands = self.commands();
                if commands.len() >= MAX_TRACKED_COMMANDS
                    && !commands.contains_key(&start.command_id)
                {
                    let first = commands
                        .iter()
                        .min_by_key(|(_, tracked)| tracked.order)
                        .map(|(command_id, _)| *command_id);
                    if let Some(first) = first {
                        commands.remove(&first);
                        tracing::debug!(
                            dropped = first,
                            "badge attribution is tracking its limit of commands; dropped the oldest"
                        );
                    }
                }
                commands.insert(
                    start.command_id,
                    Tracked {
                        kind,
                        cwd,
                        start_secs,
                        output: Vec::new(),
                        order,
                    },
                );
                None
            }
            Request::CommandChunk(chunk) if chunk.command_id != 0 => {
                let mut commands = self.commands();
                if let Some(tracked) = commands.get_mut(&chunk.command_id) {
                    if matches!(tracked.kind, TrackedKind::Forge(_)) {
                        let room = MAX_CAPTURED_OUTPUT.saturating_sub(tracked.output.len());
                        tracked.output.extend_from_slice(&chunk.data[..chunk.data.len().min(room)]);
                    }
                }
                None
            }
            Request::CommandEnd(end) if end.command_id != 0 => {
                let tracked = self.commands().remove(&end.command_id)?;
                if end.exit_code != 0 || end.signal != 0 {
                    return None;
                }
                Some(AttributionJob {
                    session_id: self.session_id.clone(),
                    workspace_root: self.workspace_root.clone(),
                    kind: tracked.kind,
                    cwd: tracked.cwd,
                    start_secs: tracked.start_secs,
                    end_secs: end.end_time_ns / 1_000_000_000,
                    output: String::from_utf8_lossy(&tracked.output).into_owned(),
                    emitted: Arc::clone(&self.emitted),
                })
            }
            _ => None,
        }
    }

    /// How many started commands are still awaiting their end (diagnostics
    /// and tests).
    pub fn tracked_commands(&self) -> usize {
        self.commands().len()
    }
}

/// The file name of an argv[0], lowercased, without `.exe`.
fn program_name(program: &str) -> String {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program).to_ascii_lowercase();
    name.strip_suffix(".exe").map(str::to_string).unwrap_or(name)
}

/// Classify a started command, returning what it is and the directory it
/// acts in (`git -C <dir>` / `--work-tree=<dir>` move it).
fn classify(args: &[String], cwd: &Path) -> Option<(TrackedKind, PathBuf)> {
    if let Some(command) = forge::classify(args) {
        return Some((TrackedKind::Forge(command), cwd.to_path_buf()));
    }
    if program_name(args.first()?) != "git" {
        return None;
    }
    let mut dir = cwd.to_path_buf();
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "-C" => dir = dir.join(rest.next()?),
            "-c" | "--exec-path" | "--namespace" | "--config-env" => {
                rest.next()?;
            }
            "--git-dir" | "--work-tree" => {
                // A separate git dir / work tree: the work tree, when given,
                // is where `HEAD` is read; a bare git dir is not attributed.
                let value = rest.next()?;
                if arg == "--work-tree" {
                    dir = dir.join(value);
                }
            }
            flag if flag.starts_with("--work-tree=") => {
                dir = dir.join(&flag["--work-tree=".len()..]);
            }
            flag if flag.starts_with('-') => {}
            subcommand => {
                return COMMIT_CREATING_SUBCOMMANDS
                    .contains(&subcommand)
                    .then_some((TrackedKind::Git, dir));
            }
        }
    }
    None
}

/// The Git reads one qualifying command's end needs, and the events they
/// yield. Built by [`BadgeAttributionObserver::observe`].
#[derive(Debug)]
pub struct AttributionJob {
    session_id: String,
    workspace_root: Option<PathBuf>,
    kind: TrackedKind,
    cwd: PathBuf,
    start_secs: i64,
    end_secs: u64,
    output: String,
    emitted: Arc<Mutex<HashSet<String>>>,
}

impl AttributionJob {
    fn first_emission(&self, key: String) -> bool {
        self.emitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key)
    }

    /// Read the repository and build the command's attribution events.
    /// Blocking (runs `git`). A repository that cannot be read yields no
    /// events: attribution never guesses.
    pub fn run(self) -> Vec<SessionEvent> {
        match &self.kind {
            TrackedKind::Git => self.commits(),
            TrackedKind::Forge(command) => self.request(command),
        }
    }

    fn commits(&self) -> Vec<SessionEvent> {
        let Some(repo) = git::toplevel(&self.cwd) else {
            return Vec::new();
        };
        let Some(fingerprints) = RepoFingerprints::of(&repo, self.workspace_root.as_deref()) else {
            return Vec::new();
        };
        let commits = match git::commits_created_since(&repo, self.start_secs) {
            Ok(commits) => commits,
            Err(error) => {
                tracing::debug!(%error, "could not read the commits a traced git command created");
                return Vec::new();
            }
        };
        commits
            .iter()
            .filter(|commit| {
                self.first_emission(format!("commit:{}:{}", fingerprints.repo, commit.sha))
            })
            .flat_map(|commit| {
                commit_events(&self.session_id, &fingerprints, commit, self.end_secs)
            })
            .collect()
    }

    /// The request event of a forge command, and its base-branch event when
    /// the command line names the base. Nothing when the request's number or
    /// repository cannot be read.
    fn request(&self, command: &ForgeCommand) -> Vec<SessionEvent> {
        self.request_events(command).unwrap_or_default()
    }

    fn request_events(&self, command: &ForgeCommand) -> Option<Vec<SessionEvent>> {
        let reported = forge::parse_output_reference(command.forge_kind, &self.output);
        let number = reported.as_ref().map(|r| r.number).or(command.selector_number)?;
        let named_repo = reported
            .and_then(|r| r.canonical_repo)
            .or_else(|| command.selector_repo.clone());
        let checkout = git::toplevel(&self.cwd);
        let checkout_fingerprint = checkout
            .as_deref()
            .and_then(git::repository_identity)
            .map(|identity| identity.repo_fingerprint());
        let repo_fingerprint = match named_repo {
            Some(remote) => RepoIdentity::Remote(remote).repo_fingerprint(),
            None => checkout_fingerprint.clone()?,
        };
        // The checkout's HEAD is the request's head only when the command
        // acted on the current branch of that same repository.
        let head_sha = if command.targets_current_branch
            && checkout_fingerprint.as_deref() == Some(repo_fingerprint.as_str())
        {
            checkout.as_deref().and_then(git::head).unwrap_or_default()
        } else {
            String::new()
        };
        let attribution = PullRequestAttribution {
            repo_fingerprint,
            forge_kind: command.forge_kind,
            number,
            head_sha,
            state: command.state,
        };
        let key = format!(
            "request:{}:{}:{}:{}:{}",
            attribution.repo_fingerprint,
            attribution.forge_kind.as_str(),
            attribution.number,
            attribution.state.as_str(),
            attribution.head_sha
        );
        let mut events = Vec::new();
        if self.first_emission(key) {
            events.push(pull_request_event(
                &self.session_id,
                &attribution,
                self.end_secs,
            ));
        }
        // The base is recorded on every command that names it, never
        // deduplicated: the latest one is the request's base, so a base set
        // back to an earlier value (`--base a`, `--base b`, `--base a`) must
        // be recorded again even when the request event itself repeats.
        if let Some(base) = command.base_branch.as_deref() {
            events.extend(pull_request_base_branch_event(
                &self.session_id,
                &attribution,
                base,
                self.end_secs,
            ));
        }
        Some(events)
    }
}

#[cfg(test)]
mod tests {
    // cspell:ignore gitk
    use super::*;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn classifies_commit_creating_git_commands_and_their_directory() {
        let cwd = Path::new("/w");
        assert!(
            matches!(classify(&args("git commit -m x"), cwd), Some((TrackedKind::Git, d)) if d == cwd)
        );
        assert!(matches!(
            classify(&args("/usr/bin/git -C sub -c user.name=x cherry-pick abc"), cwd),
            Some((TrackedKind::Git, d)) if d == Path::new("/w/sub")
        ));
        assert!(matches!(
            classify(&args("git --work-tree=/other --no-pager merge topic"), cwd),
            Some((TrackedKind::Git, d)) if d == Path::new("/other")
        ));
        for line in [
            "git status",
            "git log",
            "git push",
            "git fetch",
            "git",
            "gitk commit",
        ] {
            assert!(classify(&args(line), cwd).is_none(), "{line}");
        }
        assert!(matches!(
            classify(&args("gh pr create"), cwd),
            Some((TrackedKind::Forge(_), _))
        ));
    }

    #[test]
    fn unattributed_and_failed_commands_yield_no_job() {
        use ah_command_trace_proto::{CommandEnd, CommandStart};
        let observer = BadgeAttributionObserver::new("ses", None);
        let start = |command_id| {
            Request::CommandStart(CommandStart {
                command_id,
                pid: 1,
                ppid: 0,
                cwd: b"/w".to_vec(),
                executable: b"/usr/bin/git".to_vec(),
                args: vec![b"git".to_vec(), b"commit".to_vec()],
                env: Vec::new(),
                start_time_ns: 1_700_000_000_000_000_000,
            })
        };
        let end = |command_id, exit_code| {
            Request::CommandEnd(CommandEnd {
                command_id,
                exit_code,
                signal: 0,
                end_time_ns: 1_700_000_001_000_000_000,
            })
        };
        assert!(observer.observe(&start(0)).is_none());
        assert_eq!(
            observer.tracked_commands(),
            0,
            "command id 0 is unattributed"
        );
        assert!(observer.observe(&start(7)).is_none());
        assert_eq!(observer.tracked_commands(), 1);
        assert!(
            observer.observe(&end(7, 1)).is_none(),
            "a failed commit creates nothing"
        );
        assert_eq!(observer.tracked_commands(), 0);
        assert!(observer.observe(&start(8)).is_none());
        assert!(observer.observe(&end(8, 0)).is_some());
    }

    /// The map of started commands is bounded (agent-harbor #640): a trace
    /// that starts more commit-creating commands than the limit and never
    /// ends them keeps the limit, the command that started first is the one
    /// dropped, and a command in a directory longer than any path is not
    /// kept at all.
    #[test]
    fn the_tracked_commands_are_bounded_and_the_oldest_is_dropped_first() {
        use ah_command_trace_proto::{CommandEnd, CommandStart};
        let observer = BadgeAttributionObserver::new("ses", None);
        let start = |command_id, cwd: Vec<u8>| {
            Request::CommandStart(CommandStart {
                command_id,
                pid: 1,
                ppid: 0,
                cwd,
                executable: b"/usr/bin/git".to_vec(),
                args: vec![b"git".to_vec(), b"commit".to_vec()],
                env: Vec::new(),
                start_time_ns: 1_700_000_000_000_000_000,
            })
        };
        let end = |command_id| {
            Request::CommandEnd(CommandEnd {
                command_id,
                exit_code: 0,
                signal: 0,
                end_time_ns: 1_700_000_001_000_000_000,
            })
        };
        let over = MAX_TRACKED_COMMANDS as u64 + 10;
        for command_id in 1..=over {
            assert!(observer.observe(&start(command_id, b"/w".to_vec())).is_none());
        }
        assert_eq!(observer.tracked_commands(), MAX_TRACKED_COMMANDS);
        assert!(
            observer.observe(&end(1)).is_none(),
            "the first command started should have been dropped for a later one"
        );
        assert!(
            observer.observe(&end(over)).is_some(),
            "the last command started should still be tracked"
        );

        let fresh = BadgeAttributionObserver::new("ses", None);
        let long = vec![b'd'; MAX_TRACKED_DIRECTORY_BYTES + 1];
        assert!(fresh.observe(&start(5, long)).is_none());
        assert_eq!(
            fresh.tracked_commands(),
            0,
            "a command in a directory longer than any path was kept"
        );
    }
}
