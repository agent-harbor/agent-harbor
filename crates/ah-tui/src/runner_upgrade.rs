// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The runner's half of an agent upgrade, up to the fence
//! (`specs/Live-Upgrades.md` § Stop and resume, steps 1 and 2).
//!
//! The daemon sends `PrepareUpgrade`. The runner then
//!
//! 1. waits for a safe checkpoint that has held for the quiet period
//!    ([`PrepareDriver`], over the activity record; an `eager` upgrade waits
//!    as long as it takes, OD-7, and `upgrades.wait-for-background` may hold
//!    it up further for watchers and background work, OD-15);
//! 2. at the checkpoint, [`begin`]s: marks the input gate
//!    ([`ah_recorder::input_gate`]), builds the restart capture and finds the
//!    native session the recording carries;
//! 3. [`Preparation::copy`]s the capture and the agent's native session files
//!    into the session's upgrade state directory, so a rollback can restore
//!    what the new executable may migrate;
//! 4. [`Prepared::fence`]s: if no input reached the agent since the mark, the
//!    fence rises and the caller records `session.upgrade.started`, tells
//!    every follower `RunnerReplacing` and answers the daemon; otherwise the
//!    transition aborts (`session.upgrade.aborted { reason: "input" }`), the
//!    input having been delivered, and the driver waits for the next
//!    checkpoint.
//!
//! Everything here is separate from the two recorders that host it
//! (`crate::record`), which differ in where the record, the followers and the
//! input come from; each calls these pieces from its own loop.
//!
//! **Not here (the next step of the milestone):** quitting the agent, the
//! hand-off file, the final manifest and the new runner. [`FencedUpgrade`] is
//! the seam: it carries everything the step after the fence needs. `ah
//! upgrade <agent> --now`, which interrupts the tool call in flight before
//! it waits, is also later.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use ah_agent_activity::{
    ActivityRecord, ActivityTracker, CAPTURE_EVENT, Observed, QuietPeriod, RestartCapture,
    RestartCause, is_safe_checkpoint,
};
use ah_agents::recorded_native_sessions::{RecordedNativeSessionEntry, RecordedNativeSessions};
use ah_core::task_manager_wire::{
    PrepareUpgradePayload, RunnerReplacingAbortedPayload, RunnerReplacingPayload,
    TaskManagerMessage, UpgradePreparedPayload,
};
use ah_recorder::input_gate::InputGate;
use ah_rest_api_contract::SessionEvent;
use serde::{Deserialize, Serialize};

/// The event written when the fence rises.
pub const UPGRADE_STARTED_EVENT: &str = "session.upgrade.started";
/// The event the new runner writes when the resume is confirmed.
pub const UPGRADE_COMPLETED_EVENT: &str = "session.upgrade.completed";
/// The event the old runner writes when the new runner does not confirm the
/// resume (the rollback of `specs/Live-Upgrades.md` § Failure and rollback
/// follows it).
pub const UPGRADE_FAILED_EVENT: &str = "session.upgrade.failed";
/// The event the rollback runner writes, in place of
/// [`UPGRADE_COMPLETED_EVENT`], when it has confirmed the resume of the
/// previous executable: the session is back on the version it left.
pub const UPGRADE_ROLLED_BACK_EVENT: &str = "session.upgrade.rolled_back";
/// The event the old runner writes when the rollback fails too and the session
/// ends `interrupted`: the reason, and the command that resumes the agent's
/// own session by hand.
pub const UPGRADE_ROLLBACK_FAILED_EVENT: &str = "session.upgrade.rollback_failed";
/// The event written when the transition aborts.
pub const UPGRADE_ABORTED_EVENT: &str = "session.upgrade.aborted";
/// The abort reason for input that reached the agent before the fence.
pub const ABORT_INPUT: &str = "input";
/// Abort reason: no native session of this recording is known, so there is
/// nothing to resume and nothing a rollback could restore.
pub const ABORT_NATIVE_SESSION_UNKNOWN: &str = "native-session-unknown";
/// Abort reason: the capture or the native session files could not be saved.
pub const ABORT_COPY_FAILED: &str = "copy-failed";

/// Abort reason: the agent's declaration names no quit, so it cannot be
/// stopped for an upgrade.
pub const ABORT_QUIT_UNKNOWN: &str = "quit-unknown";
/// Abort reason: the runner's command is not an `ah <agent> --no-record`
/// launch a resume argv can be derived from.
pub const ABORT_RESUME_UNSUPPORTED: &str = "resume-unsupported";
/// Abort reason: the recorder draws its viewer in its own process, so it is
/// the viewer and a viewer is not replaced.
pub const ABORT_EMBEDDED_VIEWER: &str = "embedded-viewer";
/// Abort reason: the recorder serves a session socket of its own because it
/// is nested in another recording; a successor could not take that over.
pub const ABORT_PRIVATE_SOCKET: &str = "private-session-socket";
/// Abort reason: the launch runs in a sandbox, which the new runner's launch
/// would provision again instead of adopting (`specs/Live-Upgrades.md` §
/// Stop and resume, step 4): no sandbox backend can be adopted yet, and a
/// fresh sandbox loses what only the old one held (an overlay's upper layer).
pub const ABORT_SANDBOX_NOT_ADOPTABLE: &str = "sandbox-not-adoptable";
/// The hand-off file could not be written, after the fence and before the agent
/// was quit.
pub const ABORT_HANDOFF_WRITE_FAILED: &str = "handoff-write-failed";
/// The agent's input line cannot be read whole (more than one row, a collapsed
/// paste), so it is not cleared: the keys could destroy text that was never
/// kept. Aborts before any key is typed.
pub const ABORT_DRAFT_UNREADABLE: &str = "draft-unreadable";
/// The agent's input line did not read empty after the runner cleared it, so
/// the quit would have been typed after text and submitted with it.
pub const ABORT_COMPOSER_NOT_CLEARED: &str = "composer-not-cleared";
/// The request's `target_runner` is not an executable file, so the new runner
/// could not be started once the agent had been quit.
pub const ABORT_TARGET_RUNNER_UNUSABLE: &str = "target-runner-unusable";

/// The version shown for one that is not known.
pub const UNKNOWN_VERSION: &str = "?";

/// What the daemon asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareRequest {
    pub target_agent: String,
    pub target_runner: String,
}

impl From<&PrepareUpgradePayload> for PrepareRequest {
    fn from(payload: &PrepareUpgradePayload) -> Self {
        Self {
            target_agent: payload.target_agent_text(),
            target_runner: payload.target_runner_text(),
        }
    }
}

/// Whether a request was taken up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    /// The runner now waits for a checkpoint.
    Started,
    /// A request is already being carried out: the daemon's repeat changes
    /// nothing.
    AlreadyPending,
    /// The viewers are fenced already.
    AlreadyFenced,
}

#[derive(Debug)]
enum Phase {
    Idle,
    Waiting {
        request: PrepareRequest,
        quiet: QuietPeriod,
        /// When the quiet period first completed with background work or
        /// watchers running, for `upgrades.wait-for-background`.
        background_since: Option<u64>,
    },
    /// The checkpoint held; the preparation runs.
    Preparing(PrepareRequest),
    Fenced,
}

/// Waits for the checkpoint of one requested upgrade. It owns no clock and no
/// I/O: callers feed it the record and the time.
#[derive(Debug)]
pub struct PrepareDriver {
    phase: Phase,
}

impl Default for PrepareDriver {
    fn default() -> Self {
        Self { phase: Phase::Idle }
    }
}

impl PrepareDriver {
    /// Take up `request` unless one is under way.
    pub fn request(&mut self, request: PrepareRequest) -> Admission {
        match self.phase {
            Phase::Idle => {
                self.phase = Phase::Waiting {
                    request,
                    quiet: QuietPeriod::default(),
                    background_since: None,
                };
                Admission::Started
            }
            Phase::Waiting { .. } | Phase::Preparing(_) => Admission::AlreadyPending,
            Phase::Fenced => Admission::AlreadyFenced,
        }
    }

    /// Whether a request is waiting for its checkpoint.
    pub fn is_waiting(&self) -> bool {
        matches!(self.phase, Phase::Waiting { .. })
    }

    /// Whether the viewers are fenced.
    pub fn is_fenced(&self) -> bool {
        matches!(self.phase, Phase::Fenced)
    }

    /// Look at the record at `now_ms`. Returns the request once the checkpoint
    /// has held for the quiet period (OD-19 (a)) and, when
    /// `wait_for_background_ms` is set, once background work and watchers have
    /// either ended or been waited for that long with the checkpoint still
    /// holding: the caller then [`begin`]s the preparation. A record that stops
    /// being a checkpoint starts both waits over.
    pub fn observe(
        &mut self,
        now_ms: u64,
        record: &ActivityRecord,
        wait_for_background_ms: u64,
    ) -> Option<PrepareRequest> {
        let Phase::Waiting {
            request,
            quiet,
            background_since,
        } = &mut self.phase
        else {
            return None;
        };
        let safe = is_safe_checkpoint(record);
        if !quiet.observe(now_ms, safe) {
            if !safe {
                *background_since = None;
            }
            return None;
        }
        if wait_for_background_ms > 0 && has_background_work(record) {
            let since = *background_since.get_or_insert(now_ms);
            if now_ms.saturating_sub(since) < wait_for_background_ms {
                return None;
            }
        }
        let request = request.clone();
        self.phase = Phase::Preparing(request.clone());
        Some(request)
    }

    /// The preparation ended in a fence.
    pub fn fenced(&mut self) {
        if matches!(self.phase, Phase::Preparing(_)) {
            self.phase = Phase::Fenced;
        }
    }

    /// The preparation aborted. Input before the fence leaves the request
    /// waiting for the next checkpoint (the spec's rule); any other reason
    /// ends it, and the daemon asks again when the pending change does.
    pub fn aborted(&mut self, retry: bool) {
        if let Phase::Preparing(request) = std::mem::replace(&mut self.phase, Phase::Idle) {
            if retry {
                self.phase = Phase::Waiting {
                    request,
                    quiet: QuietPeriod::default(),
                    background_since: None,
                };
            }
        }
    }

    /// The transition ended without replacing the runner: forget the fence.
    pub fn release(&mut self) {
        self.phase = Phase::Idle;
    }
}

/// Whether watchers or background work run (the classes a checkpoint
/// tolerates and `wait-for-background` may wait for).
fn has_background_work(record: &ActivityRecord) -> bool {
    [&record.watchers, &record.background]
        .into_iter()
        .any(|class| matches!(class, Observed::Known(items) if !items.is_empty()))
}

/// Why this runner cannot be replaced, known before it waits for anything
/// (`specs/Live-Upgrades.md` § Stop and resume, step 3 amendment): the
/// preparation aborts with `reason` before it fences, instead of leaving the
/// session behind a placeholder it can never lift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopRefusal {
    /// One of the `ABORT_*` reasons.
    pub reason: &'static str,
    /// More for the log.
    pub detail: String,
}

/// What the runner knows about itself and its recording.
#[derive(Debug, Clone)]
pub struct PrepareContext {
    pub session_id: String,
    /// Where the session's upgrade files go ([`upgrade_state_dir`]).
    pub state_dir: PathBuf,
    /// The recorded-native-sessions ledger, when this runner has one.
    pub ledger_path: Option<PathBuf>,
    /// The ledger's name for the agent (`claude-code`, ...), if it has one.
    pub ledger_agent: Option<String>,
    /// The agent as the declarations name it (`claude`, ...).
    pub software: String,
    pub agent_version: Option<String>,
    pub runner_generation: u64,
    /// The `target_runner` of the request: the build that starts next.
    pub target_runner: String,
    /// Why the runner cannot be stopped for an upgrade, if it cannot.
    pub stop_refusal: Option<StopRefusal>,
    pub now_ms: u64,
    pub now_rfc3339: String,
}

/// The upgrade state directory of the runner of `generation`:
/// `{id}.{generation}.upgrade` beside the runner manifest (`manifest_dir`, the
/// runners directory by default). It holds the restart capture, the copied
/// native session files and the draft. It is named for the generation that
/// prepares the upgrade, so the directory the old runner deletes once the new
/// one is confirmed is never the one the new runner's own next preparation
/// writes.
pub fn upgrade_state_dir(manifest_dir: &Path, session_id: &str, generation: u64) -> PathBuf {
    let name = ah_core::task_manager_wire::runner_manifest_file_name(session_id);
    let stem = name.strip_suffix(".json").unwrap_or(&name);
    manifest_dir.join(format!("{stem}.{generation}.upgrade"))
}

/// Why a preparation did not reach the fence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareAbort {
    /// One of the `ABORT_*` reasons.
    pub reason: &'static str,
    /// Whether the request goes back to waiting for a checkpoint.
    pub retry: bool,
    /// More for the log (never sent over the wire).
    pub detail: String,
}

/// The state at the checkpoint, before the files are saved.
#[derive(Debug)]
pub struct Preparation {
    ctx: PrepareContext,
    /// The input gate's count at the checkpoint.
    mark: u64,
    capture_json: String,
    native: RecordedNativeSessionEntry,
    /// The input line at the checkpoint, kept for the resume.
    draft: ah_agent_activity::Draft,
}

/// A preparation's files, saved; the fence is next.
#[derive(Debug)]
pub struct Prepared {
    ctx: PrepareContext,
    mark: u64,
    capture_json: String,
    native: SavedNativeSession,
    /// Whether a draft was saved for the new runner to type back.
    draft_saved: bool,
}

/// The native session files saved for a rollback, and where they came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedNativeSession {
    pub agent: String,
    pub native_session_id: String,
    /// `(original, copy)` for every file saved.
    pub files: Vec<SavedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedFile {
    pub original: PathBuf,
    pub copy: PathBuf,
}

/// The file in the state directory that lists [`SavedNativeSession`].
pub const NATIVE_COPY_MANIFEST: &str = "native-session.json";
/// The directory in the state directory that holds the draft
/// ([`ah_agent_activity::DraftStore`]).
pub const DRAFT_DIR: &str = "draft";
/// The file in the state directory that holds the restart capture.
pub const CAPTURE_FILE: &str = "restart-capture.json";

/// Step 1 at the checkpoint: mark the input gate, build the restart capture
/// from `tracker`, and find the native session the recording carries.
///
/// # Errors
///
/// An abort with [`ABORT_NATIVE_SESSION_UNKNOWN`] when the ledger lists no
/// native session of this recording for the agent.
pub fn begin(
    ctx: PrepareContext,
    tracker: &ActivityTracker,
    gate: &InputGate,
) -> Result<Preparation, PrepareAbort> {
    if let Some(refusal) = &ctx.stop_refusal {
        return Err(PrepareAbort {
            reason: refusal.reason,
            retry: false,
            detail: refusal.detail.clone(),
        });
    }
    if !ctx.target_runner.is_empty() && !is_executable_file(Path::new(&ctx.target_runner)) {
        return Err(PrepareAbort {
            reason: ABORT_TARGET_RUNNER_UNUSABLE,
            retry: false,
            detail: format!(
                "the target runner {} is not an executable file (a runtime root is a \
                 directory: the request names the build's `ah` launcher)",
                ctx.target_runner
            ),
        });
    }
    let mark = gate.mark();
    let version = ctx.agent_version.as_deref().unwrap_or(UNKNOWN_VERSION);
    let capture = RestartCapture::at_stop(
        tracker,
        RestartCause::Upgrade,
        &ctx.software,
        version,
        ctx.runner_generation,
        &ctx.now_rfc3339,
    );
    let capture_json = serde_json::to_string(&capture).map_err(|error| PrepareAbort {
        reason: ABORT_COPY_FAILED,
        retry: false,
        detail: format!("the restart capture could not be serialized: {error}"),
    })?;
    let native = find_native_session(&ctx)?;
    let draft = tracker.record().draft.clone();
    Ok(Preparation {
        ctx,
        mark,
        capture_json,
        native,
        draft,
    })
}

/// Whether `path` is a regular file the owner may execute (a link is followed:
/// a build's launcher may be a link out of its root).
fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn find_native_session(ctx: &PrepareContext) -> Result<RecordedNativeSessionEntry, PrepareAbort> {
    let unknown = |detail: String| PrepareAbort {
        reason: ABORT_NATIVE_SESSION_UNKNOWN,
        retry: false,
        detail,
    };
    let (Some(ledger), Some(agent)) = (&ctx.ledger_path, &ctx.ledger_agent) else {
        return Err(unknown(format!(
            "no ledger of recorded native sessions for agent {}",
            ctx.software
        )));
    };
    let listed = RecordedNativeSessions::load(ledger).map_err(|error| {
        unknown(format!(
            "the ledger {} is unreadable: {error}",
            ledger.display()
        ))
    })?;
    listed.native_session_of(&ctx.session_id, agent).cloned().ok_or_else(|| {
        unknown(format!(
            "the ledger lists no {agent} session of {}",
            ctx.session_id
        ))
    })
}

impl Preparation {
    /// The native session the recording carries.
    pub fn native_session_id(&self) -> &str {
        &self.native.native_session_id
    }

    /// Step 1, the files: write the capture and copy the agent's native
    /// session files into the state directory. Blocking; callers run it off
    /// their event loop.
    ///
    /// # Errors
    ///
    /// An abort with [`ABORT_COPY_FAILED`].
    pub fn copy(self) -> Result<Prepared, PrepareAbort> {
        let failed = |what: &str, error: io::Error| PrepareAbort {
            reason: ABORT_COPY_FAILED,
            retry: false,
            detail: format!("{what}: {error}"),
        };
        create_private_dir(&self.ctx.state_dir)
            .map_err(|error| failed("creating the upgrade state directory", error))?;
        ah_agents::agent_record::write_owner_only(
            &self.ctx.state_dir.join(CAPTURE_FILE),
            self.capture_json.as_bytes(),
        )
        .map_err(|error| failed("writing the restart capture", error))?;
        let saved = copy_native_session(&self.native, &self.ctx.state_dir)
            .map_err(|error| failed("copying the native session files", error))?;
        let manifest = serde_json::to_vec_pretty(&saved)
            .map_err(|error| failed("listing the copied files", io::Error::other(error)))?;
        ah_agents::agent_record::write_owner_only(
            &self.ctx.state_dir.join(NATIVE_COPY_MANIFEST),
            &manifest,
        )
        .map_err(|error| failed("listing the copied files", error))?;
        // The input line, if the screen showed it whole, for the new runner to
        // type back after the resume (OD-4). A line that was not readable is
        // not kept: the log says so, and it is never restored truncated.
        let draft_saved = match &self.draft {
            ah_agent_activity::Draft::Text(text) if !text.is_empty() => {
                ah_agent_activity::DraftStore::new(self.ctx.state_dir.join(DRAFT_DIR))
                    .write(&self.ctx.session_id, text)
                    .map_err(|error| failed("saving the draft", error))?;
                true
            }
            ah_agent_activity::Draft::Unreadable => {
                tracing::warn!(
                    session_id = %self.ctx.session_id,
                    "the input line at the checkpoint could not be read whole; it is not restored"
                );
                false
            }
            _ => false,
        };
        if !draft_saved {
            // A draft an earlier preparation of this session kept is not this
            // checkpoint's: with an empty (or unreadable) line now, the new
            // runner must not type the old line back.
            match ah_agent_activity::DraftStore::new(self.ctx.state_dir.join(DRAFT_DIR))
                .remove(&self.ctx.session_id)
            {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(failed("removing a stale draft", error)),
            }
        }
        Ok(Prepared {
            ctx: self.ctx,
            mark: self.mark,
            capture_json: self.capture_json,
            native: saved,
            draft_saved,
        })
    }
}

/// Put the native session files saved at step 1 back where they came from
/// (`specs/Live-Upgrades.md` § Failure and rollback, "Restore"): what the new
/// executable may have migrated is overwritten by the copy made before it ran.
/// Each file is written through a temporary file beside its original and
/// renamed over it, so a reader never sees half a file; an original that is a
/// link is refused (the store is the agent's to write, and a link planted in it
/// must not redirect the write); a copy that is not inside `state_dir` is
/// refused (the listing is read back from a file). Files the new executable
/// added are left. Returns how many files were restored.
///
/// # Errors
///
/// The listing cannot be read, a file in it is refused, or a write fails: the
/// files restored so far stay restored.
pub fn restore_native_session(state_dir: &Path) -> io::Result<usize> {
    let listing = fs::read(state_dir.join(NATIVE_COPY_MANIFEST))?;
    let saved: SavedNativeSession = serde_json::from_slice(&listing).map_err(|error| {
        io::Error::other(format!("the list of saved files is unreadable: {error}"))
    })?;
    let root = state_dir.join("native");
    let mut restored = 0;
    for file in &saved.files {
        if !file.copy.starts_with(&root) || file.copy.components().any(|c| c.as_os_str() == "..") {
            return Err(io::Error::other(format!(
                "the saved copy {} is not inside {}",
                file.copy.display(),
                root.display()
            )));
        }
        if !file.original.is_absolute() {
            return Err(io::Error::other(format!(
                "the original {} is not an absolute path",
                file.original.display()
            )));
        }
        let name = file
            .original
            .file_name()
            .ok_or_else(|| io::Error::other("an original has no file name"))?;
        let parent = file
            .original
            .parent()
            .ok_or_else(|| io::Error::other("an original has no directory"))?;
        let existing = fs::symlink_metadata(&file.original).ok();
        if existing.as_ref().is_some_and(|meta| !meta.is_file()) {
            return Err(io::Error::other(format!(
                "{} is not a regular file; it is not overwritten",
                file.original.display()
            )));
        }
        fs::create_dir_all(parent)?;
        let mut temporary = name.to_os_string();
        temporary.push(format!(".ah-restore-{}", std::process::id()));
        let temporary = parent.join(temporary);
        // Created exclusively: a link planted at the temporary name is never
        // followed (the store is the agent's to write), and a leftover of an
        // earlier attempt is replaced rather than reused.
        let _ = fs::remove_file(&temporary);
        let written = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .and_then(|mut out| {
                io::copy(&mut fs::File::open(&file.copy)?, &mut out)?;
                out.sync_all()
            })
            .and_then(|()| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let mode =
                        existing.as_ref().map_or(0o600, |meta| meta.permissions().mode() & 0o777);
                    fs::set_permissions(&temporary, fs::Permissions::from_mode(mode))?;
                }
                fs::rename(&temporary, &file.original)
            });
        if let Err(error) = written {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        restored += 1;
    }
    Ok(restored)
}

/// An owner-only directory (and its missing parents).
fn create_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// How deep the copy follows the directory Claude Code keeps beside a
/// transcript (sub-agent transcripts and tool results).
const MAX_COPY_DEPTH: usize = 8;

/// Copy the session file of `native`, and the directory of the same stem
/// beside it when there is one (Claude Code's `<id>/`), into `dest/native`.
/// Only regular files and directories are followed: a link in a store the
/// agent can write names nothing the copy trusts.
fn copy_native_session(
    native: &RecordedNativeSessionEntry,
    dest: &Path,
) -> io::Result<SavedNativeSession> {
    let root = dest.join("native");
    create_private_dir(&root)?;
    let mut files = Vec::new();
    // A store that is linked into place (Stow, a Nix profile) names the session
    // file through a link. The link is resolved here, once, and the file it
    // leads to is what is saved and what a rollback restores (a restore never
    // writes through a link, so it must be given the real file).
    let native_path = fs::canonicalize(&native.native_path)?;
    let file_name = native_path
        .file_name()
        .ok_or_else(|| io::Error::other("the native session path has no file name"))?;
    copy_regular(&native_path, &root.join(file_name), &mut files)?;
    if let Some(stem) = native_path.file_stem() {
        let beside = native_path.with_file_name(stem);
        if fs::symlink_metadata(&beside).is_ok_and(|meta| meta.is_dir()) {
            copy_tree(&beside, &root.join(stem), 0, &mut files)?;
        }
    }
    Ok(SavedNativeSession {
        agent: native.agent.clone(),
        native_session_id: native.native_session_id.clone(),
        files,
    })
}

fn copy_regular(from: &Path, to: &Path, files: &mut Vec<SavedFile>) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if !meta.is_file() {
        return Err(io::Error::other(format!(
            "{} is not a regular file",
            from.display()
        )));
    }
    fs::copy(from, to)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(to, fs::Permissions::from_mode(0o600))?;
    }
    files.push(SavedFile {
        original: from.to_path_buf(),
        copy: to.to_path_buf(),
    });
    Ok(())
}

fn copy_tree(from: &Path, to: &Path, depth: usize, files: &mut Vec<SavedFile>) -> io::Result<()> {
    if depth > MAX_COPY_DEPTH {
        // Not a quiet stop: a rollback restores from this copy, and a copy
        // that silently lacks the deeper files would restore a different
        // session than the one that was running.
        return Err(io::Error::other(format!(
            "{} is deeper than the {MAX_COPY_DEPTH} levels the copy follows",
            from.display()
        )));
    }
    create_private_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.is_dir() {
            copy_tree(&entry.path(), &to.join(entry.file_name()), depth + 1, files)?;
        } else if meta.is_file() {
            copy_regular(&entry.path(), &to.join(entry.file_name()), files)?;
        }
    }
    Ok(())
}

/// What the runner does once the fence stands: everything the step after it
/// needs to stop the agent and hand the session over.
#[derive(Debug)]
pub struct FencedUpgrade {
    /// The session events to record, in order: the capture, then
    /// `session.upgrade.started`.
    pub events: Vec<SessionEvent>,
    /// The frame for every follower.
    pub replacing: TaskManagerMessage,
    /// The answer to the daemon.
    pub reply: TaskManagerMessage,
    /// The native session files saved for a rollback.
    pub native_session: SavedNativeSession,
    /// The upgrade state directory.
    pub state_dir: PathBuf,
    /// The restart capture, as recorded.
    pub capture_json: String,
    /// The runner generation that is being replaced.
    pub generation: u64,
    pub from: String,
    pub to: String,
    /// The `target_runner` of the request: the program of the new runner and
    /// of the resume command. Empty when the request named none.
    pub target_runner: String,
    /// Whether the input line was readable and is kept for the new runner.
    pub draft_saved: bool,
}

/// A preparation that did not reach the fence, and what to do about it.
#[derive(Debug)]
pub struct AbortedUpgrade {
    pub abort: PrepareAbort,
    /// `session.upgrade.aborted`, to record.
    pub events: Vec<SessionEvent>,
    pub reply: TaskManagerMessage,
}

/// What a preparation came to.
#[derive(Debug)]
pub enum PrepareOutcome {
    Fenced(Box<FencedUpgrade>),
    Aborted(Box<AbortedUpgrade>),
}

/// The abort of `abort`, as events and a reply.
pub fn aborted_outcome(abort: PrepareAbort, now_ms: u64) -> PrepareOutcome {
    let payload = serde_json::json!({ "reason": abort.reason }).to_string();
    PrepareOutcome::Aborted(Box::new(AbortedUpgrade {
        events: vec![SessionEvent::session_activity_observation(
            UPGRADE_ABORTED_EVENT,
            payload,
            now_ms,
        )],
        reply: TaskManagerMessage::UpgradePrepared(UpgradePreparedPayload::aborted(abort.reason)),
        abort,
    }))
}

impl Prepared {
    /// Step 2, the fence: raise it unless input reached the agent since the
    /// checkpoint.
    pub fn fence(self, gate: &InputGate) -> PrepareOutcome {
        let now_ms = self.ctx.now_ms;
        if let Err(refused) = gate.fence(self.mark) {
            return aborted_outcome(
                PrepareAbort {
                    reason: ABORT_INPUT,
                    retry: true,
                    detail: format!(
                        "{} write(s) reached the agent after the checkpoint",
                        refused.writes
                    ),
                },
                now_ms,
            );
        }
        let from = self.ctx.agent_version.clone().unwrap_or_else(|| UNKNOWN_VERSION.to_string());
        let to = UNKNOWN_VERSION.to_string();
        let started = serde_json::json!({ "from": from, "to": to }).to_string();
        let events = vec![
            SessionEvent::session_activity_observation(
                CAPTURE_EVENT,
                self.capture_json.clone(),
                now_ms,
            ),
            SessionEvent::session_activity_observation(UPGRADE_STARTED_EVENT, started, now_ms),
        ];
        PrepareOutcome::Fenced(Box::new(FencedUpgrade {
            events,
            replacing: TaskManagerMessage::RunnerReplacing(RunnerReplacingPayload::upgrade(
                self.ctx.runner_generation,
                &from,
                &to,
            )),
            reply: TaskManagerMessage::UpgradePrepared(UpgradePreparedPayload::fenced()),
            native_session: self.native,
            state_dir: self.ctx.state_dir,
            capture_json: self.capture_json,
            generation: self.ctx.runner_generation,
            from,
            to,
            target_runner: self.ctx.target_runner,
            draft_saved: self.draft_saved,
        }))
    }
}

/// What the runner knows about itself, fixed for the preparation.
#[derive(Debug, Clone)]
pub struct RunnerIdentity {
    pub session_id: String,
    /// [`upgrade_state_dir`] of this session.
    pub state_dir: PathBuf,
    pub ledger_path: Option<PathBuf>,
    pub ledger_agent: Option<String>,
    /// The agent as the declarations name it.
    pub software: String,
    pub agent_version: Option<String>,
    pub runner_generation: u64,
    /// Why this runner cannot be stopped for an upgrade, if it cannot.
    pub stop_refusal: Option<StopRefusal>,
}

/// What the host recorder does after a step of the [`UpgradeRunner`].
#[derive(Debug, Default)]
pub struct Effects {
    /// Session events to record and send, in order.
    pub events: Vec<SessionEvent>,
    /// A frame for every connected follower of the session socket.
    pub followers: Option<TaskManagerMessage>,
    /// Frames for the daemon, over the recorder's control connection, in order.
    pub daemon: Vec<TaskManagerMessage>,
}

/// One session's upgrade preparation, as a recorder drives it: feed it the
/// daemon's requests ([`Self::request`]), look at the activity record about
/// once a second ([`Self::tick`]), and await [`Self::completed`] in the event
/// loop for the step that runs off the loop. Every step returns the
/// [`Effects`] the recorder applies with its own sinks.
pub struct UpgradeRunner {
    identity: RunnerIdentity,
    driver: PrepareDriver,
    gate: std::sync::Arc<InputGate>,
    wait_for_background_ms: u64,
    inflight: Option<tokio::task::JoinHandle<Result<Prepared, PrepareAbort>>>,
    fenced: Option<Box<FencedUpgrade>>,
}

impl UpgradeRunner {
    pub fn new(
        identity: RunnerIdentity,
        gate: std::sync::Arc<InputGate>,
        wait_for_background_ms: u64,
    ) -> Self {
        Self {
            identity,
            driver: PrepareDriver::default(),
            gate,
            wait_for_background_ms,
            inflight: None,
            fenced: None,
        }
    }

    /// The input gate the recorder's PTY writes count in.
    pub fn gate(&self) -> std::sync::Arc<InputGate> {
        std::sync::Arc::clone(&self.gate)
    }

    /// Whether a request is waiting for its checkpoint or being prepared: the
    /// recorder reads the screen for the record only then.
    pub fn is_active(&self) -> bool {
        self.driver.is_waiting() || self.inflight.is_some()
    }

    /// Whether the runner has time-driven work: a request waiting for its
    /// quiet period, a preparation under way, or a fence whose stop is yet to
    /// be taken. The recorder looks at the record about once a second while
    /// this holds, and only at its own deadlines otherwise.
    pub fn needs_ticks(&self) -> bool {
        self.is_active() || self.fenced.is_some() || self.driver.is_fenced()
    }

    /// The fenced upgrade, once the fence stands: what the step after it
    /// (stopping the agent and handing the session over) takes.
    pub fn take_fenced(&mut self) -> Option<Box<FencedUpgrade>> {
        self.fenced.take()
    }

    /// A failure after the fence and before the agent was quit
    /// (`specs/Live-Upgrades.md` § Stop and resume, step 3): the transition
    /// aborts. The input gate's fence is lifted, the runner is ready for a later
    /// request, and the effects record `session.upgrade.aborted { reason }` and
    /// answer the daemon `aborted` again (it was answered `fenced`). The
    /// caller deletes the hand-off and the state directory
    /// ([`crate::runner_handover::HandoverContext::discard_transition`]).
    pub fn abort_fenced(&mut self, reason: &'static str, detail: &str, now_ms: u64) -> Effects {
        tracing::warn!(
            reason,
            detail,
            "the fenced upgrade is aborted before the agent is quit"
        );
        self.fenced = None;
        self.driver.release();
        self.gate.lift();
        match aborted_outcome(
            PrepareAbort {
                reason,
                retry: false,
                detail: detail.to_string(),
            },
            now_ms,
        ) {
            PrepareOutcome::Aborted(aborted) => Effects {
                events: aborted.events,
                // The followers were sent `RunnerReplacing` at the fence and
                // hold the upgrade placeholder; this frame lifts it.
                followers: Some(TaskManagerMessage::RunnerReplacingAborted(
                    RunnerReplacingAbortedPayload::new(self.identity.runner_generation, reason),
                )),
                daemon: vec![aborted.reply],
            },
            PrepareOutcome::Fenced(_) => Effects::default(),
        }
    }

    /// The daemon asked. A repeat of a request under way changes nothing; one
    /// for a session already fenced is answered `fenced` again.
    pub fn request(&mut self, request: &PrepareUpgradePayload) -> Effects {
        match self.driver.request(PrepareRequest::from(request)) {
            Admission::Started | Admission::AlreadyPending => Effects::default(),
            Admission::AlreadyFenced => Effects {
                daemon: vec![TaskManagerMessage::UpgradePrepared(
                    UpgradePreparedPayload::fenced(),
                )],
                ..Effects::default()
            },
        }
    }

    fn context(&self, now_ms: u64, target_runner: String) -> PrepareContext {
        let identity = &self.identity;
        PrepareContext {
            session_id: identity.session_id.clone(),
            state_dir: identity.state_dir.clone(),
            ledger_path: identity.ledger_path.clone(),
            ledger_agent: identity.ledger_agent.clone(),
            software: identity.software.clone(),
            agent_version: identity.agent_version.clone(),
            runner_generation: identity.runner_generation,
            target_runner,
            stop_refusal: identity.stop_refusal.clone(),
            now_ms,
            now_rfc3339: chrono::DateTime::from_timestamp_millis(
                i64::try_from(now_ms).unwrap_or(0),
            )
            .unwrap_or_default()
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        }
    }

    /// Look at the activity record at `now_ms` (the runner's wall clock, in
    /// epoch milliseconds). At the checkpoint it begins the preparation and
    /// hands the file work to a blocking thread, so the recorder's loop keeps
    /// serving input meanwhile and the gate sees it. Needs a tokio runtime.
    pub fn tick(&mut self, tracker: &ActivityTracker, now_ms: u64) -> Effects {
        if self.inflight.is_some() {
            return Effects::default();
        }
        let Some(request) =
            self.driver.observe(now_ms, tracker.record(), self.wait_for_background_ms)
        else {
            return Effects::default();
        };
        match begin(
            self.context(now_ms, request.target_runner),
            tracker,
            &self.gate,
        ) {
            Ok(preparation) => {
                self.inflight = Some(tokio::task::spawn_blocking(move || preparation.copy()));
                Effects::default()
            }
            Err(abort) => self.settle(aborted_outcome(abort, now_ms)),
        }
    }

    /// Resolves when the preparation's file work ends, and fences or aborts;
    /// never resolves while there is none. Cancel-safe.
    pub async fn completed(&mut self) -> Effects {
        let Some(handle) = self.inflight.as_mut() else {
            return std::future::pending().await;
        };
        let joined = handle.await;
        self.inflight = None;
        let now_ms = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
        let outcome = match joined {
            Ok(Ok(prepared)) => prepared.fence(&self.gate),
            Ok(Err(abort)) => aborted_outcome(abort, now_ms),
            Err(error) => aborted_outcome(
                PrepareAbort {
                    reason: ABORT_COPY_FAILED,
                    retry: false,
                    detail: format!("the preparation task failed: {error}"),
                },
                now_ms,
            ),
        };
        self.settle(outcome)
    }

    fn settle(&mut self, outcome: PrepareOutcome) -> Effects {
        match outcome {
            PrepareOutcome::Fenced(fenced) => {
                self.driver.fenced();
                let effects = Effects {
                    events: fenced.events.clone(),
                    followers: Some(fenced.replacing.clone()),
                    daemon: vec![fenced.replacing.clone(), fenced.reply.clone()],
                };
                self.fenced = Some(fenced);
                effects
            }
            PrepareOutcome::Aborted(aborted) => {
                let AbortedUpgrade {
                    abort,
                    events,
                    reply,
                } = *aborted;
                tracing::info!(
                    reason = abort.reason,
                    retry = abort.retry,
                    detail = %abort.detail,
                    "the upgrade preparation did not reach the fence"
                );
                self.driver.aborted(abort.retry);
                Effects {
                    events,
                    followers: None,
                    daemon: vec![reply],
                }
            }
        }
    }
}

/// `upgrades.wait-for-background` of the configuration this process reads, in
/// milliseconds. A configuration that cannot be read, or holds an invalid
/// value, means the default (no wait): waiting is an option, and a runner
/// that cannot read its configuration still upgrades at the checkpoint.
pub fn configured_background_wait_ms() -> u64 {
    let paths = config_core::paths::discover_paths(None);
    let loaded = match config_core::load_all(&paths, None) {
        Ok(loaded) => loaded,
        Err(error) => {
            tracing::warn!(%error, "the configuration could not be read; no wait for background work");
            return 0;
        }
    };
    ah_config_types::upgrades::UpgradesConfig::from_resolved(&loaded.json)
        .and_then(|upgrades| upgrades.wait_for_background())
        .map(|wait| u64::try_from(wait.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "invalid [upgrades] configuration; no wait for background work");
            0
        })
}

#[cfg(test)]
mod tests;
