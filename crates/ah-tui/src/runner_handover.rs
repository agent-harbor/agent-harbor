// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The runner's half of an agent upgrade after the fence
//! (`specs/Live-Upgrades.md` § Stop and resume, steps 3 to 6) and the new
//! runner's half of the resume.
//!
//! The old runner, once [`crate::runner_upgrade`] has fenced its viewers:
//!
//! 1. [`HandoverContext::plan_stop`] derives the resume argv, writes the
//!    hand-off file (before anything is stopped, so a runner that dies during
//!    the stop leaves what the daemon's recovery reads) and gives the quit the
//!    agent's declaration names;
//! 2. the host recorder types the quit, waits up to [`QUIT_WAIT`] for the
//!    agent to end and retires its tree if it does not; the agent's end is
//!    then the hand-over, not the session's ([`ah_recorder::handover`]);
//! 3. [`HandoverContext::finish_with`] writes the final manifest and starts
//!    the new runner, and [`wait_resumed`] watches the new runner's manifest
//!    for `resumed`.
//!
//! The new runner confirms the resume with [`ResumeConfirmer`], types the
//! draft back ([`restore_draft`]) and moves its manifest to `resumed`.
//!
//! When it does not, the old runner takes the session back
//! (`specs/Live-Upgrades.md` § Failure and rollback): [`stand_down_successor`]
//! stops the new runner, [`HandoverContext::plan_rollback`] restores the native
//! session files and rewrites the hand-off for the previous build and agent
//! executable, and [`HandoverContext::start_rollback`] starts that runner as
//! generation `+2`.
//!
//! The host recorders (`crate::record`) differ in where the PTY, the followers
//! and the events come from; everything that is not that is here, with no
//! terminal and no clock of its own, so it is tested against the real
//! filesystem.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_agent_activity::{
    ActivityRecord, Draft, DraftStore, QuietPeriod, bracketed_paste, declaration_for_software,
    is_resume_confirmed,
};
use ah_agents::agent_record::AgentRecord;
use ah_agents::runner_handoff::{
    AdoptedResources, AgentPin, HANDOFF_SCHEMA, Handoff, RecorderLaunch, finalize_manifest,
    handoff_file_name,
};

use crate::record::RecordArgs;
use crate::runner_upgrade::{
    ABORT_EMBEDDED_VIEWER, ABORT_HANDOFF_WRITE_FAILED, ABORT_PRIVATE_SOCKET, ABORT_QUIT_UNKNOWN,
    ABORT_RESUME_UNSUPPORTED, ABORT_SANDBOX_NOT_ADOPTABLE, DRAFT_DIR, FencedUpgrade, StopRefusal,
    UPGRADE_FAILED_EVENT, upgrade_state_dir,
};

/// How long the agent has to end after its quit is typed
/// (`specs/Live-Upgrades.md` § Stop and resume, step 3).
pub const QUIT_WAIT: Duration = Duration::from_secs(30);

/// How long the old runner waits for the new runner to say `resumed`
/// (step 6; the rollback of § Failure and rollback follows it).
pub const RESUME_DEADLINE: Duration = Duration::from_secs(120);

/// How long a new runner that is asked to stand down has to end before its
/// process group is killed (`specs/Live-Upgrades.md` § Failure and rollback).
pub const STAND_DOWN_GRACE: Duration = Duration::from_secs(10);

/// How far the rollback runner's frame numbering skips when the failed new
/// runner had to be killed and so could not say what numbers it used: far more
/// than a runner can emit in the 120 s it had.
pub const SEQUENCE_GAP_AFTER_KILL: u64 = 1_000_000;

/// The resume argv of a launch: its arguments without the initial prompt,
/// plus the agent's resume option and the native session id
/// (`ah_cli::resume_launch::resume_args`, handed down because the `ah <agent>`
/// definition lives above this crate).
pub type ResumeLaunchFn = fn(&[String], &str) -> Result<Vec<String>, String>;

/// The sandbox a launch runs its agent in: `Ok(Some(kind))` with the
/// launch's sandbox type (`local`, `devcontainer`, `vm`), `Ok(None)` for a
/// launch on the host, `Err` when the arguments cannot be read
/// (`ah_cli::resume_launch::launch_sandbox`, handed down for the same reason
/// as [`ResumeLaunchFn`]).
///
/// The sandbox is provisioned by the runner's command, the inner `ah <agent>`
/// launch, and dies with it; the resume argv runs that launch again, which
/// provisions a new one. Until a backend's sandbox can be adopted
/// (`specs/Live-Upgrades.md` § Open questions, "Sandboxed sessions"), a
/// sandboxed launch is not replaced.
pub type LaunchSandboxFn = fn(&[String]) -> Result<Option<String>, String>;

/// The native id the replacement check derives a resume with, before the
/// agent's real one is known: it only asks whether this launch can be resumed.
/// The resume recipes check an id's format before it reaches argv, so this is
/// a hyphenated UUID, which every format accepts (a UUID, and an opaque id that
/// is neither a reserved word nor all digits); a word such as `probe` is not,
/// and made every Claude Code runner refuse to be replaced.
pub const RESUME_PROBE_NATIVE_ID: &str = "00000000-0000-4000-8000-000000000000";

/// The exit status of a runner whose hand-over did not complete
/// (`EX_TEMPFAIL`, sysexits.h).
pub const EX_TEMPFAIL: i32 = 75;

/// A runner ends with this error when the new runner did not confirm the
/// resume: the process exits with [`Self::code`].
#[derive(Debug, thiserror::Error)]
#[error("the hand-over did not complete: {reason}")]
pub struct RunnerExit {
    pub code: i32,
    pub reason: String,
}

/// What the host recorder knows about itself that decides whether it can be
/// replaced at all.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostFacts {
    /// The recorder draws its viewer in its own process.
    pub embedded_viewer: bool,
    /// The recorder serves a session socket of its own, being nested in
    /// another recording.
    pub private_session_socket: bool,
}

/// Everything the old runner hands over, fixed when the recorder starts.
#[derive(Clone)]
pub struct HandoverContext {
    pub session_id: String,
    /// This runner's generation.
    pub generation: u64,
    /// This runner's manifest, which becomes the final manifest.
    pub manifest_path: PathBuf,
    /// The launch environment, as `KEY`/`VALUE` pairs, without the variables
    /// the next runner settles again.
    pub environment: Vec<(String, String)>,
    pub session_socket: PathBuf,
    pub recording: Option<PathBuf>,
    pub pty: (u16, u16),
    pub workspace: Option<PathBuf>,
    /// The runner's own command and arguments: `ah` and `claude --no-record …`.
    pub command: String,
    pub args: Vec<String>,
    /// The agent as the declarations name it.
    pub software: String,
    pub recorder: RecorderLaunch,
    pub resume_launch: Option<ResumeLaunchFn>,
    /// Says whether the launch runs in a sandbox ([`LaunchSandboxFn`]).
    pub launch_sandbox: Option<LaunchSandboxFn>,
    /// This executable, used when the request names no target runner.
    pub own_exe: Option<PathBuf>,
    /// This runner is the rollback of a failed upgrade: its predecessor is two
    /// generations back, and what it reads of the upgrade (the capture, the
    /// draft) is the old runner's, whose generation that is.
    pub rollback: bool,
}

/// The stop, planned: the hand-off is on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopPlan {
    /// The hand-off file ([`ah_agents::runner_handoff::handoff_file_name`]).
    pub handoff_file: PathBuf,
    /// What to type at the agent's idle prompt.
    pub quit: Vec<u8>,
    /// The keystrokes that empty the agent's input line first
    /// ([`ComposerClear`]).
    pub clear_input: Vec<u8>,
    /// The program of the new runner and of the resume command.
    pub program: String,
    /// The native session the new runner resumes.
    pub native_session_id: String,
    /// What the agent ran, as its agent file recorded it **before** the new
    /// runner's launch overwrites the file: the executable a rollback runs
    /// again. `None` when the file holds no record (nothing resolved, or it
    /// cannot be read).
    pub previous_agent: Option<AgentRecord>,
}

/// The new runner, started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Successor {
    pub pid: u32,
    /// Its generation manifest, which says `resumed` when it is confirmed.
    pub manifest: PathBuf,
}

/// Why the hand-over could not go on.
#[derive(Debug, thiserror::Error)]
pub enum HandoverError {
    #[error("{0}")]
    Unsupported(String),
    #[error("the hand-off could not be written: {0}")]
    Io(#[from] io::Error),
}

impl HandoverError {
    /// The `session.upgrade.aborted` reason this failure is recorded with.
    pub fn abort_reason(&self) -> &'static str {
        match self {
            Self::Unsupported(_) => ABORT_RESUME_UNSUPPORTED,
            Self::Io(_) => ABORT_HANDOFF_WRITE_FAILED,
        }
    }
}

impl HandoverContext {
    /// The context of the recorder `args` describe, or `None` for a recording
    /// that is no session's runner (no session id, or no session socket to
    /// hand over). `pty` is the terminal size at the start.
    pub fn from_args(args: &RecordArgs, pty: (u16, u16)) -> Option<Self> {
        let session_id = args.session_id.clone()?;
        let session_socket = PathBuf::from(args.session_socket.as_ref()?);
        let manifest_path = args.runner_manifest.clone()?;
        // A rollback runner's agent pin is its own: the next upgrade resolves
        // the agent afresh.
        let pin: Vec<String> = args
            .adoption
            .adopted
            .as_ref()
            .and_then(|adopted| adopted.agent_pin.as_ref())
            .map(AgentPin::assignments)
            .map(Vec::from)
            .unwrap_or_default();
        let environment = args
            .env_vars
            .iter()
            .filter(|entry| !pin.contains(entry))
            .filter_map(|entry| entry.split_once('='))
            .filter(|(key, _)| *key != ah_agents::agent_record::AGENT_FILE_ENV)
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        Some(Self {
            session_id,
            generation: args
                .adoption
                .adopted
                .as_ref()
                .map_or(1, |adopted| adopted.runner_generation),
            manifest_path,
            environment,
            session_socket,
            recording: args.out_file.clone(),
            pty,
            workspace: args
                .repo
                .as_deref()
                .map(PathBuf::from)
                .or_else(|| std::env::current_dir().ok()),
            command: args.command.clone(),
            args: args.args.clone(),
            software: args.agent_software.clone().unwrap_or_default(),
            recorder: recorder_launch(args),
            resume_launch: args.resume_launch,
            launch_sandbox: args.launch_sandbox,
            own_exe: std::env::current_exe().ok(),
            rollback: args
                .adoption
                .adopted
                .as_ref()
                .is_some_and(|adopted| adopted.rollback_reason.is_some()),
        })
    }

    /// The directory the manifests, the hand-off and the upgrade state go in.
    pub fn manifest_dir(&self) -> PathBuf {
        self.manifest_path.parent().map(Path::to_path_buf).unwrap_or_default()
    }

    /// Why this runner cannot be replaced, if it cannot: checked at the
    /// checkpoint, before anything is fenced.
    pub fn refusal(&self, host: &HostFacts) -> Option<StopRefusal> {
        let refuse = |reason: &'static str, detail: &str| {
            Some(StopRefusal {
                reason,
                detail: detail.to_string(),
            })
        };
        if host.embedded_viewer {
            return refuse(
                ABORT_EMBEDDED_VIEWER,
                "this recorder draws its viewer in its own process; a viewer is not replaced",
            );
        }
        if host.private_session_socket {
            return refuse(
                ABORT_PRIVATE_SOCKET,
                "this recorder is nested in another and serves a session socket of its own",
            );
        }
        if declaration_for_software(&self.software)
            .and_then(|declaration| declaration.quit)
            .is_none()
        {
            return refuse(
                ABORT_QUIT_UNKNOWN,
                &format!("the declaration of agent {:?} names no quit", self.software),
            );
        }
        let Some(resume) = self.resume_launch else {
            return refuse(
                ABORT_RESUME_UNSUPPORTED,
                "this recorder was given no resume derivation",
            );
        };
        if let Err(why) = resume(&self.args, RESUME_PROBE_NATIVE_ID) {
            return refuse(ABORT_RESUME_UNSUPPORTED, &why);
        }
        // The sandbox is the inner launch's, and dies with the agent; the
        // resume argv would provision a new one, so the hand-off could not
        // name it for adoption (step 4). Refused until a backend's sandbox
        // can be adopted, and when the launch's sandbox cannot be told.
        match self.launch_sandbox.map(|sandbox| sandbox(&self.args)) {
            None => {
                return refuse(
                    ABORT_SANDBOX_NOT_ADOPTABLE,
                    "this recorder was given no way to tell whether its launch runs in a \
                     sandbox",
                );
            }
            Some(Err(why)) => {
                return refuse(
                    ABORT_SANDBOX_NOT_ADOPTABLE,
                    &format!("whether the launch runs in a sandbox cannot be told: {why}"),
                );
            }
            Some(Ok(Some(kind))) => {
                return refuse(
                    ABORT_SANDBOX_NOT_ADOPTABLE,
                    &format!(
                        "the launch runs in a {kind:?} sandbox, which the new runner's launch \
                         would provision again instead of adopting"
                    ),
                );
            }
            Some(Ok(None)) => {}
        }
        None
    }

    /// The program of the new runner and of the resume command.
    fn successor_program(&self, target_runner: &str) -> String {
        if !target_runner.is_empty() {
            return target_runner.to_string();
        }
        self.own_exe.as_ref().map_or_else(
            || self.command.clone(),
            |exe| exe.to_string_lossy().into_owned(),
        )
    }

    /// The new runner's generation manifest.
    fn successor_manifest(&self) -> PathBuf {
        self.manifest_dir().join(
            ah_core::task_manager_wire::runner_generation_manifest_file_name(
                &self.session_id,
                self.generation + 1,
            ),
        )
    }

    /// Step 3, before the quit: derive the resume argv, write the hand-off
    /// file (owner-only) and name the quit.
    ///
    /// # Errors
    ///
    /// [`HandoverError::Unsupported`] when the agent declares no quit or the
    /// launch cannot be resumed (the checkpoint refuses those first, so this
    /// is the second line), [`HandoverError::Io`] when the file is not
    /// written.
    pub fn plan_stop(&self, fenced: &FencedUpgrade) -> Result<StopPlan, HandoverError> {
        let quit = declaration_for_software(&self.software)
            .and_then(|declaration| declaration.quit)
            .ok_or_else(|| {
                HandoverError::Unsupported(format!("agent {:?} declares no quit", self.software))
            })?;
        let resume = self
            .resume_launch
            .ok_or_else(|| HandoverError::Unsupported("no resume derivation".into()))?;
        let native_session_id = fenced.native_session.native_session_id.clone();
        let args = resume(&self.args, &native_session_id).map_err(HandoverError::Unsupported)?;
        let program = self.successor_program(&fenced.target_runner);
        let handoff = Handoff {
            schema: HANDOFF_SCHEMA.to_string(),
            session_id: self.session_id.clone(),
            runner_generation: self.generation + 1,
            predecessor_manifest: self.manifest_path.clone(),
            environment: self.environment.clone(),
            adopted: AdoptedResources {
                workspace: self.workspace.clone(),
                ..AdoptedResources::default()
            },
            session_socket: self.session_socket.clone(),
            recording: self.recording.clone(),
            pty_cols: self.pty.0,
            pty_rows: self.pty.1,
            command: program.clone(),
            args,
            recorder: self.recorder.clone(),
            runner_manifest: Some(self.successor_manifest()),
            rollback_reason: None,
            continue_after: None,
            agent_pin: None,
        };
        let handoff_file = self.manifest_dir().join(handoff_file_name(&self.session_id));
        // What the agent runs now, read before the new runner's launch records
        // its own executable in the same file.
        let previous_agent = AgentRecord::read(&ah_core::task_manager_wire::runner_agent_file(
            &self.session_id,
        ))
        .ok();
        // The runner's directory exists by now (this runner's manifest is in
        // it); one that does not is made owner-only: the hand-off carries the
        // launch environment, secrets included.
        if !self.manifest_dir().is_dir() {
            ah_agents::agent_record::create_owner_only_dir(&self.manifest_dir())?;
        }
        handoff.write(&handoff_file)?;
        Ok(StopPlan {
            handoff_file,
            quit: quit.keystrokes(),
            clear_input: quit.clear_input.to_vec(),
            program,
            native_session_id,
            previous_agent,
        })
    }

    /// The upgrade state directory of this session
    /// ([`upgrade_state_dir`]).
    pub fn upgrade_state_dir(&self) -> PathBuf {
        upgrade_state_dir(&self.manifest_dir(), &self.session_id, self.generation)
    }

    /// The upgrade state directory of the runner this one replaced (a runner
    /// that adopted a session reads the capture and the draft from it).
    pub fn predecessor_state_dir(&self) -> PathBuf {
        upgrade_state_dir(
            &self.manifest_dir(),
            &self.session_id,
            self.generation.saturating_sub(if self.rollback { 2 } else { 1 }),
        )
    }

    /// The transition ended without replacing this runner (it aborted after
    /// the fence, or a stop request cancelled it): the hand-off file and the
    /// upgrade state directory are of no use to anyone and go. Failures are
    /// logged: a leftover is a nuisance, and nothing can be done about it here.
    pub fn discard_transition(&self) {
        let handoff = self.manifest_dir().join(handoff_file_name(&self.session_id));
        remove_logged(&handoff, std::fs::remove_file(&handoff));
        let state = self.upgrade_state_dir();
        remove_logged(&state, std::fs::remove_dir_all(&state));
    }

    /// The transition ended without replacing this runner, and the draft the
    /// runner cleared from the input line could not be put back: everything
    /// but the draft goes, and `text` is written to the draft file (it may be
    /// newer than the one the checkpoint kept) so the person can recover it
    /// (`ah session restart-capture <id> --draft`).
    pub fn discard_transition_keeping_draft(&self, text: &str) {
        let handoff = self.manifest_dir().join(handoff_file_name(&self.session_id));
        remove_logged(&handoff, std::fs::remove_file(&handoff));
        let state = self.upgrade_state_dir();
        if let Ok(entries) = std::fs::read_dir(&state) {
            for entry in entries.flatten() {
                if entry.file_name() != DRAFT_DIR {
                    let path = entry.path();
                    let result = if path.is_dir() {
                        std::fs::remove_dir_all(&path)
                    } else {
                        std::fs::remove_file(&path)
                    };
                    remove_logged(&path, result);
                }
            }
        }
        match DraftStore::new(state.join(DRAFT_DIR)).write(&self.session_id, text) {
            Ok(path) => tracing::warn!(
                path = %path.display(),
                "the unsent input could not be put back; it is kept in this file"
            ),
            Err(error) => tracing::error!(
                %error,
                "the unsent input could not be put back and could not be kept"
            ),
        }
    }

    /// The new runner said `resumed`: delete what only a failed hand-over or
    /// the rollback of § Failure and rollback needs.
    /// The hand-off file goes; so does the upgrade state directory (the
    /// capture, the copied native session files and the draft); so do
    /// `leftovers`, the files of this runner's own generation that its
    /// successor does not read (its claim, the manifest of the generation
    /// before it). This runner's final manifest and the agent file stay: the
    /// successor reads the one and settles the other.
    pub fn cleanup_after_resume(&self, plan: &StopPlan, leftovers: &[PathBuf]) {
        remove_logged(&plan.handoff_file, std::fs::remove_file(&plan.handoff_file));
        let state = self.upgrade_state_dir();
        remove_logged(&state, std::fs::remove_dir_all(&state));
        for path in leftovers {
            remove_logged(path, std::fs::remove_file(path));
        }
    }

    /// Steps 4 and 5, after the agent has ended and the recording and the
    /// socket are released: write the final manifest, then start the new
    /// runner with `spawn` (given the argv of `ah agent record --adopt
    /// <file>`; it returns the new process's pid).
    ///
    /// # Errors
    ///
    /// The manifest cannot be written, or `spawn` fails.
    pub fn finish_with(
        &self,
        plan: &StopPlan,
        last_emitted_frame_seq: Option<u64>,
        spawn: impl FnOnce(Vec<OsString>) -> io::Result<u32>,
    ) -> Result<Successor, HandoverError> {
        let now_ms = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
        finalize_manifest(&self.manifest_path, last_emitted_frame_seq, now_ms)?;
        let argv = vec![
            OsString::from(&plan.program),
            OsString::from("agent"),
            OsString::from("record"),
            OsString::from("--adopt"),
            plan.handoff_file.clone().into_os_string(),
        ];
        let pid = spawn(argv)?;
        Ok(Successor {
            pid,
            manifest: self.successor_manifest(),
        })
    }
}

/// Why the rollback could not give the session back
/// (`session.upgrade.rollback_failed { reason }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollbackFailure {
    /// A saved native session file could not be put back (why).
    FilesNotRestored(String),
    /// The executable the agent ran is gone, or is not the file that ran
    /// (why).
    PreviousExecutableUnusable(String),
    /// The rollback runner could not be started (why).
    SpawnFailed(String),
    /// It ended before it said `resumed`.
    Exited,
    /// [`RESUME_DEADLINE`] passed without `resumed`.
    NotConfirmed,
    /// A process of the failed new runner's tree (its agent) could not be
    /// killed, so a second agent would run beside it, over the conversation
    /// (which pids).
    NewAgentStillRunning(String),
}

impl RollbackFailure {
    /// The reason code the event carries.
    pub fn code(&self) -> &'static str {
        match self {
            Self::FilesNotRestored(_) => "native-files-not-restored",
            Self::PreviousExecutableUnusable(_) => "previous-executable-unusable",
            Self::SpawnFailed(_) => "rollback-spawn-failed",
            Self::Exited => "rollback-exited",
            Self::NotConfirmed => "rollback-not-confirmed",
            Self::NewAgentStillRunning(_) => "new-agent-still-running",
        }
    }

    /// More for the log.
    pub fn detail(&self) -> String {
        match self {
            Self::FilesNotRestored(why) => {
                format!("the saved native session files could not be put back: {why}")
            }
            Self::PreviousExecutableUnusable(why) => {
                format!("the previous agent executable cannot be run again: {why}")
            }
            Self::SpawnFailed(why) => format!("the rollback runner could not be started: {why}"),
            Self::Exited => "the rollback runner ended before it confirmed the resume".into(),
            Self::NewAgentStillRunning(pids) => format!(
                "the failed new runner's agent could not be killed (processes {pids}), so the \
                 session files are not restored under it and no second agent is started"
            ),
            Self::NotConfirmed => format!(
                "the rollback runner did not confirm the resume within {} s",
                RESUME_DEADLINE.as_secs()
            ),
        }
    }
}

/// The rollback, planned: the native session files are restored and the
/// hand-off of the rollback runner is on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackPlan {
    /// The hand-off file, rewritten for the rollback runner.
    pub handoff_file: PathBuf,
    /// The previous build's runner.
    pub program: String,
    /// The rollback runner's generation (`+2`).
    pub generation: u64,
    /// Its generation manifest, which says `resumed` when it is confirmed.
    pub manifest: PathBuf,
}

/// The command that resumes the agent's own session by hand: what a person
/// runs when the rollback failed and the session ended `interrupted`
/// (`specs/Live-Upgrades.md` § Failure and rollback).
pub fn native_resume_command(software: &str, native_session_id: &str) -> String {
    match software {
        "claude" => format!("claude --resume {native_session_id}"),
        "codex" => format!("codex resume {native_session_id}"),
        other => format!(
            "the {other} agent's own resume command, for the native session {native_session_id}"
        ),
    }
}

impl HandoverContext {
    /// The rollback runner's generation manifest (`+2`).
    fn rollback_manifest(&self) -> PathBuf {
        self.manifest_dir().join(
            ah_core::task_manager_wire::runner_generation_manifest_file_name(
                &self.session_id,
                self.generation + 2,
            ),
        )
    }

    /// The claim file the failed new runner took for its generation.
    fn successor_claim(&self) -> PathBuf {
        let name = ah_core::task_manager_wire::runner_generation_manifest_file_name(
            &self.session_id,
            self.generation + 1,
        );
        ah_core::task_manager_wire::runner_manifests_dir()
            .join(format!("{}.claim", name.trim_end_matches(".json")))
    }

    /// What the failed new runner finalized as its last frame sequence, when it
    /// stood down and said so ([`Self::finish_stand_down`]).
    pub fn successor_last_emitted(&self) -> Option<u64> {
        let manifest =
            ah_agents::runner_handoff::read_predecessor(&self.successor_manifest()).ok()?;
        manifest.is_final().then_some(manifest.last_emitted_frame_seq).flatten()
    }

    /// The frame sequence the rollback runner continues after: past every
    /// number this runner has used (`own`) and the new runner used when it said
    /// so; when a new runner was started and could not say (it was killed), a
    /// block of [`SEQUENCE_GAP_AFTER_KILL`] is skipped.
    pub fn rollback_continue_after(
        &self,
        own: Option<u64>,
        successor_started: bool,
    ) -> Option<u64> {
        let theirs = match (self.successor_last_emitted(), successor_started) {
            (Some(last), _) => Some(last),
            (None, true) => Some(own.unwrap_or(0) + SEQUENCE_GAP_AFTER_KILL),
            (None, false) => None,
        };
        own.into_iter().chain(theirs).max()
    }

    /// Step one of the rollback: put the saved native session files back and
    /// rewrite the hand-off for the previous build (this runner's own
    /// executable) and the previous agent executable, as generation `+2`.
    ///
    /// # Errors
    ///
    /// [`RollbackFailure::FilesNotRestored`] and
    /// [`RollbackFailure::PreviousExecutableUnusable`]; the files restored
    /// before a failure stay restored, which is what a person resuming by hand
    /// needs.
    pub fn plan_rollback(
        &self,
        plan: &StopPlan,
        failure: &HandoverFailure,
        continue_after: Option<u64>,
    ) -> Result<RollbackPlan, RollbackFailure> {
        // A new runner that was never started never ran the new executable, so
        // nothing was migrated: there is nothing to put back.
        if matches!(failure, HandoverFailure::SpawnFailed(_)) {
            tracing::info!("the new runner never started; the native session files are untouched");
        } else {
            let restored = crate::runner_upgrade::restore_native_session(&self.upgrade_state_dir())
                .map_err(|error| RollbackFailure::FilesNotRestored(error.to_string()))?;
            tracing::info!(
                restored,
                "the native session files saved at the checkpoint are back"
            );
        }
        let pin = previous_executable_pin(plan.previous_agent.as_ref())?;
        let mut handoff = Handoff::read(&plan.handoff_file)
            .map_err(|error| RollbackFailure::SpawnFailed(error.to_string()))?;
        let program = self.successor_program("");
        let manifest = self.rollback_manifest();
        handoff.runner_generation = self.generation + 2;
        handoff.predecessor_manifest = self.manifest_path.clone();
        handoff.command = program.clone();
        handoff.runner_manifest = Some(manifest.clone());
        handoff.rollback_reason = Some(failure.code().to_string());
        handoff.continue_after = continue_after;
        handoff.agent_pin = Some(pin);
        handoff
            .write(&plan.handoff_file)
            .map_err(|error| RollbackFailure::SpawnFailed(error.to_string()))?;
        Ok(RollbackPlan {
            handoff_file: plan.handoff_file.clone(),
            program,
            generation: self.generation + 2,
            manifest,
        })
    }

    /// Step two: start the rollback runner with `spawn` (given the argv of `ah
    /// agent record --adopt <file>`; it returns the new process's pid).
    ///
    /// # Errors
    ///
    /// [`RollbackFailure::SpawnFailed`].
    pub fn start_rollback(
        &self,
        rollback: &RollbackPlan,
        spawn: impl FnOnce(Vec<OsString>) -> io::Result<u32>,
    ) -> Result<Successor, RollbackFailure> {
        let argv = vec![
            OsString::from(&rollback.program),
            OsString::from("agent"),
            OsString::from("record"),
            OsString::from("--adopt"),
            rollback.handoff_file.clone().into_os_string(),
        ];
        let pid = spawn(argv).map_err(|error| RollbackFailure::SpawnFailed(error.to_string()))?;
        Ok(Successor {
            pid,
            manifest: rollback.manifest.clone(),
        })
    }

    /// The rollback runner said `resumed`: as [`Self::cleanup_after_resume`],
    /// and the failed new runner's manifest and claim go too (nothing reads
    /// them any more).
    pub fn cleanup_after_rollback(&self, plan: &StopPlan, leftovers: &[PathBuf]) {
        self.cleanup_after_resume(plan, leftovers);
        let manifest = self.successor_manifest();
        remove_logged(&manifest, std::fs::remove_file(&manifest));
        let claim = self.successor_claim();
        remove_logged(&claim, std::fs::remove_file(&claim));
    }

    /// A new runner that stands down (it was asked to, or its agent ended
    /// before it confirmed the resume) writes its manifest `final` with the
    /// last frame sequence it used, for the rollback runner to continue after.
    ///
    /// # Errors
    ///
    /// The manifest cannot be rewritten.
    pub fn finish_stand_down(&self, last_emitted_frame_seq: Option<u64>) -> io::Result<()> {
        let now_ms = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
        finalize_manifest(&self.manifest_path, last_emitted_frame_seq, now_ms)
    }
}

/// The pin that makes a rollback run the executable the agent ran before: the
/// recorded canonical path, through the agent's launch override. It must still
/// be that file: an executable that is gone, or that an install overwrote in
/// place, is not the one that ran.
fn previous_executable_pin(record: Option<&AgentRecord>) -> Result<AgentPin, RollbackFailure> {
    let unusable = |why: String| Err(RollbackFailure::PreviousExecutableUnusable(why));
    let Some(record) = record else {
        return unusable("the agent file recorded no executable".into());
    };
    if record.resolution.override_env_var.is_empty() {
        return unusable("the agent file names no launch override variable to pin".into());
    }
    let canonical = &record.canonical_executable;
    let Ok(identity) = ah_agents::agent_record::FileIdentity::of(canonical) else {
        return unusable(format!("{} is gone", canonical.display()));
    };
    if !record.identity.same_file(canonical, &identity) {
        return unusable(format!(
            "{} is not the file that ran: it was replaced in place",
            canonical.display()
        ));
    }
    Ok(AgentPin {
        env_var: record.resolution.override_env_var.clone(),
        value: canonical.to_string_lossy().into_owned(),
        original: record.resolution.override_value.clone(),
    })
}

/// How the wait for the new runner ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeWait {
    /// The new runner's manifest says `resumed`.
    Resumed,
    /// [`RESUME_DEADLINE`] (or the caller's) passed first.
    Deadline,
    /// The new runner ended without saying `resumed`.
    SuccessorExited,
}

/// The new runner as the old one started it: what its manifest has to say
/// for the old runner to believe it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedSuccessor {
    pub session_id: String,
    pub generation: u64,
    /// The pid the old runner started. The manifest's pid is this one, or a
    /// descendant of it (a launcher that is a wrapper script and does not
    /// `exec` the runner).
    pub pid: u32,
}

/// Whether `manifest` is the expected new runner's and says `resumed`: its
/// `session_id`, `runner_generation` and `pid` are the expected ones and the
/// file is owned by the user this process runs as. A file anyone else could
/// have written, or that names another session or process, is not the new
/// runner's word.
pub fn successor_has_resumed(manifest: &Path, expected: &ExpectedSuccessor) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(manifest) else {
        return false;
    };
    if !meta.is_file() || !owned_by_this_user(&meta) {
        return false;
    }
    let Ok(bytes) = std::fs::read(manifest) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    value["state"].as_str() == Some(ah_agents::runner_handoff::MANIFEST_STATE_RESUMED)
        && value["session_id"].as_str() == Some(expected.session_id.as_str())
        && value["runner_generation"].as_u64() == Some(expected.generation)
        && value["pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok())
            .is_some_and(|pid| pid_is_or_descends_from(pid, expected.pid))
}

#[cfg(unix)]
fn owned_by_this_user(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    // SAFETY: geteuid has no preconditions and cannot fail.
    meta.uid() == unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn owned_by_this_user(_meta: &std::fs::Metadata) -> bool {
    true
}

/// Whether `pid` is `ancestor` or one of its descendants. Where the platform
/// has no process parentage to read, only equality counts.
fn pid_is_or_descends_from(pid: u32, ancestor: u32) -> bool {
    let mut current = pid;
    for _ in 0..16 {
        if current == ancestor {
            return true;
        }
        match parent_pid(current) {
            Some(parent) if parent > 1 && parent != current => current = parent,
            _ => return false,
        }
    }
    false
}

#[cfg(target_os = "linux")]
fn parent_pid(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Field 4, counted from the last `)` because the command name may hold
    // spaces and parentheses (proc(5)).
    stat[stat.rfind(')')? + 1..].split_whitespace().nth(1)?.parse().ok()
}

#[cfg(not(target_os = "linux"))]
fn parent_pid(_pid: u32) -> Option<u32> {
    None
}

/// Watch the new runner's manifest for `resumed` ([`successor_has_resumed`]),
/// every `poll`, until `deadline`; `successor_alive` says whether the new
/// runner still runs.
pub async fn wait_resumed(
    manifest: &Path,
    expected: &ExpectedSuccessor,
    deadline: Duration,
    poll: Duration,
    mut successor_alive: impl FnMut() -> bool,
) -> ResumeWait {
    let started = std::time::Instant::now();
    loop {
        if successor_has_resumed(manifest, expected) {
            return ResumeWait::Resumed;
        }
        if !successor_alive() {
            return ResumeWait::SuccessorExited;
        }
        if started.elapsed() >= deadline {
            return ResumeWait::Deadline;
        }
        tokio::time::sleep(poll).await;
    }
}

/// How long the new runner has to end after `SIGTERM` before it is killed.
pub const SUCCESSOR_STOP_GRACE: Duration = Duration::from_secs(10);

/// A process of the new runner's tree, as it was seen: the pid with its start
/// time (a pid another process now holds is not it) and its process group.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TreeMember {
    pid: u32,
    start_ticks: u64,
    pgid: u32,
}

/// What the old runner has seen of the new runner's tree of processes.
///
/// The new runner leads a process group of its own, but its **agent does not
/// stay in it**: the recorder starts the agent on a pseudo-terminal as the
/// leader of a session of its own (portable-pty's `setsid`), so signalling the
/// runner's group, even with `SIGKILL`, leaves a live agent behind, which would
/// hold the conversation while the rollback restores the files under it and
/// starts a second agent. The old runner therefore keeps the descendants of the
/// new runner it has seen ([`Self::tick`] while it waits, [`Self::refresh`]
/// before it signals), and after the runner is gone kills and checks every one
/// of them. Linux reads `/proc`; elsewhere nothing is known beyond the group.
#[derive(Debug)]
pub struct SuccessorTree {
    root: u32,
    /// The root's start time, when the root is not this process's child
    /// ([`Self::for_unit`]): its pid is then looked at only while it still
    /// names that process.
    root_start: Option<u64>,
    members: Vec<TreeMember>,
    ticks: u32,
}

/// How often [`SuccessorTree::tick`] looks: every this many calls.
const TREE_TICK_EVERY: u32 = 5;

impl SuccessorTree {
    /// The tree of the runner with pid `root`.
    pub fn new(root: u32) -> Self {
        Self {
            root,
            root_start: None,
            members: Vec::new(),
            ticks: 0,
        }
    }

    /// The tree of a runner that is a unit of its own. Its main process is the
    /// user manager's child, reaped as soon as it exits, so its pid may name
    /// another process later: the children of that one are not the runner's.
    pub fn for_unit(unit: &UnitSuccessor) -> Self {
        Self {
            root_start: Some(unit.start_ticks),
            ..Self::new(unit.pid)
        }
    }

    /// Look again every few calls, for the poll loops that wait on the runner.
    pub fn tick(&mut self) {
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks % TREE_TICK_EVERY == 1 {
            self.refresh();
        }
    }

    /// Add the processes now descending from the runner, or from a member
    /// already seen (the agent's own children outlive a runner that was killed).
    pub fn refresh(&mut self) {
        let mut roots: Vec<u32> = Vec::new();
        if self
            .root_start
            .is_none_or(|start| process_start_ticks(self.root) == Some(start))
        {
            roots.push(self.root);
        }
        roots.extend(self.members.iter().map(|member| member.pid));
        for found in descendants_of(&roots) {
            if !self
                .members
                .iter()
                .any(|m| m.pid == found.pid && m.start_ticks == found.start_ticks)
            {
                self.members.push(found);
            }
        }
    }

    /// The pids of members that still run (a zombie does not).
    pub fn alive(&self) -> Vec<u32> {
        self.members
            .iter()
            .filter(|member| process_start_ticks(member.pid) == Some(member.start_ticks))
            .map(|member| member.pid)
            .collect()
    }

    /// `SIGKILL` every member that still runs, and its process group when the
    /// group's leader is a member too (the agent leads its own).
    pub fn kill_all(&self) {
        #[cfg(unix)]
        for member in &self.members {
            if process_start_ticks(member.pid) != Some(member.start_ticks) {
                continue;
            }
            // SAFETY: signals a process this runner saw descend from the
            // runner it started, checked against its start time just above.
            unsafe { libc::kill(member.pid as i32, libc::SIGKILL) };
            if member.pgid == member.pid && member.pgid > 1 {
                // SAFETY: the group of a member that leads it.
                unsafe { libc::kill(-(member.pgid as i32), libc::SIGKILL) };
            }
        }
    }
}

/// The start time of `pid` (`/proc/<pid>/stat` field 22), `None` when it is
/// gone or a zombie, or where the platform has none to read.
#[cfg(target_os = "linux")]
fn process_start_ticks(pid: u32) -> Option<u64> {
    let stat = read_stat(pid)?;
    (stat.state != 'Z' && stat.state != 'X').then_some(stat.start_ticks)
}

#[cfg(not(target_os = "linux"))]
fn process_start_ticks(_pid: u32) -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
struct Stat {
    state: char,
    ppid: u32,
    pgid: u32,
    start_ticks: u64,
}

/// `/proc/<pid>/stat`, read from the last `)` because the command name may hold
/// spaces and parentheses (proc(5)).
#[cfg(target_os = "linux")]
fn read_stat(pid: u32) -> Option<Stat> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &text[text.rfind(')')? + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    Some(Stat {
        state: fields.first()?.chars().next()?,
        ppid: fields.get(1)?.parse().ok()?,
        pgid: fields.get(2)?.parse().ok()?,
        start_ticks: fields.get(19)?.parse().ok()?,
    })
}

#[cfg(target_os = "linux")]
fn descendants_of(roots: &[u32]) -> Vec<TreeMember> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let all: Vec<(u32, Stat)> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|pid| read_stat(pid).map(|stat| (pid, stat)))
        .collect();
    let mut known: Vec<u32> = roots.to_vec();
    let mut found = Vec::new();
    // A child is found when its parent has been: repeat until nothing is added.
    let mut grew = true;
    while grew {
        grew = false;
        for (pid, stat) in &all {
            if known.contains(&stat.ppid) && !known.contains(pid) && stat.state != 'Z' {
                known.push(*pid);
                found.push(TreeMember {
                    pid: *pid,
                    start_ticks: stat.start_ticks,
                    pgid: stat.pgid,
                });
                grew = true;
            }
        }
    }
    found
}

#[cfg(not(target_os = "linux"))]
fn descendants_of(_roots: &[u32]) -> Vec<TreeMember> {
    Vec::new()
}

/// How a stop of the new runner ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopEnd {
    /// The runner and everything seen of its tree are gone.
    Gone,
    /// The new runner confirmed its resume while it was being stopped (its
    /// manifest says `resumed`): nothing was killed, and the upgrade succeeded.
    Resumed,
    /// These processes of the new runner's tree could not be killed or are
    /// still there after the kill: an agent may still hold the conversation.
    Survivors(Vec<u32>),
}

/// How long the old runner gives the kill to take effect before it reports
/// what is left.
#[cfg(unix)] // Used only by the Unix stop paths.
const KILL_VERIFY: Duration = Duration::from_secs(3);

/// A runner started as a transient user service of its own (`record/
/// upgrade_stop.rs`, `spawn_successor`), identified so that what the old runner
/// signals is that unit and nothing else.
///
/// The unit's main process is the user manager's child, and the manager reaps
/// it as soon as it exits, so its pid can be handed to another process at once
/// (unlike a child of this runner, which stays a zombie until this runner
/// reaps it). The pid never stands for the runner alone: it is paired with the
/// process's start time, and signals go to the unit, by name, through the user
/// manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitSuccessor {
    /// The unit's name, without `.service`.
    pub unit: String,
    /// Its main process when it started.
    pub pid: u32,
    /// That process's start time (`/proc/<pid>/stat` field 22).
    pub start_ticks: u64,
    /// The unit's cgroup directory, whose `cgroup.events` says whether anything
    /// is left in it or below it; `None` where the unit's cgroup v2 path is not known.
    pub cgroup: Option<PathBuf>,
}

impl UnitSuccessor {
    /// Identify the main process `pid` of `unit` just after the unit started:
    /// `None` unless the process is alive and is in that unit's cgroup. The
    /// cgroup is read again after the start time, so a process that ended and
    /// whose pid was taken between the two reads is not mistaken for it.
    pub fn observe(unit: &str, pid: u32) -> Option<Self> {
        let cgroup = || std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok();
        let first = unit_cgroup(&cgroup()?, unit)?;
        let start_ticks = process_start_ticks(pid)?;
        unit_cgroup(&cgroup()?, unit)?;
        Some(Self {
            unit: unit.to_string(),
            pid,
            start_ticks,
            cgroup: first
                .v2_path
                .map(|path| Path::new("/sys/fs/cgroup").join(path.trim_start_matches('/'))),
        })
    }

    /// Whether the unit's main process is still the one that started.
    pub fn running(&self) -> bool {
        process_start_ticks(self.pid) == Some(self.start_ticks)
    }

    /// Whether any process is left in the unit, in its own cgroup or in one
    /// below it: a runner moves itself into a cgroup below its unit's
    /// ([`service_cgroup`]), so the unit's `cgroup.procs` says nothing
    /// (<https://docs.kernel.org/admin-guide/cgroup-v2.html#un-populated-notification>). A unit
    /// whose cgroup is not known is taken to be occupied while its main
    /// process runs.
    #[cfg(unix)]
    fn occupied(&self) -> bool {
        match &self.cgroup {
            Some(dir) => std::fs::read_to_string(dir.join("cgroup.events"))
                .is_ok_and(|events| events.lines().any(|line| line == "populated 1")),
            None => self.running(),
        }
    }

    /// Send `signal` (a name `systemctl kill --signal=` takes) to the unit's
    /// main process (`whom` = `main`) or to every process of it (`all`),
    /// through the user manager
    /// (<https://www.freedesktop.org/software/systemd/man/latest/systemctl.html#kill%20PATTERN%E2%80%A6>).
    /// The manager resolves the unit's processes itself, so a pid that now
    /// names another process is never signalled. A unit that is gone makes
    /// `systemctl` fail, which is ignored.
    #[cfg(unix)]
    fn signal(&self, whom: &str, signal: &str) {
        let _ = std::process::Command::new("systemctl")
            .args(["--user", "kill", "--quiet"])
            .arg(format!("--kill-whom={whom}"))
            .arg(format!("--signal={signal}"))
            .arg(format!("{}.service", self.unit))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// The cgroup path of the systemd unit that the process at the cgroup `path` is
/// in, when that unit is a service: `path` itself, or the nearest one above it.
/// A runner moves itself from its unit's cgroup into one below it, beside the
/// session cgroup its agent runs in (`ah_proc_contain::linux::delegation`), so
/// the last component of its path is not the unit's.
fn service_cgroup(path: &str) -> Option<&str> {
    let mut unit = path;
    while !unit.ends_with(".service") {
        if unit.ends_with(".scope") {
            return None;
        }
        unit = unit.rsplit_once('/')?.0;
    }
    Some(unit)
}

/// Where a unit's service cgroup is ([`unit_cgroup`]).
#[derive(Debug, PartialEq, Eq)]
struct UnitCgroup {
    /// Its cgroup v2 path (the `0::` line), when the v2 hierarchy names it.
    v2_path: Option<String>,
}

/// Whether a `/proc/<pid>/cgroup` listing puts the process in `unit`'s
/// service, and where that service is; `None` when it is not in the unit.
fn unit_cgroup(listing: &str, unit: &str) -> Option<UnitCgroup> {
    let leaf = format!("{unit}.service");
    let mut found = None;
    for line in listing.lines() {
        let mut fields = line.splitn(3, ':');
        let (Some(id), Some(_), Some(path)) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        let Some(path) = service_cgroup(path) else {
            continue;
        };
        if path.rsplit('/').next() != Some(leaf.as_str()) {
            continue;
        }
        if id == "0" {
            return Some(UnitCgroup {
                v2_path: Some(path.to_string()),
            });
        }
        found = Some(UnitCgroup { v2_path: None });
    }
    found
}

/// What the old runner signals to stop a runner it started.
#[derive(Debug, Clone)]
pub enum SuccessorTarget {
    /// A `setsid` child of this runner: its process group, whose id is its
    /// pid. The kernel does not give that number to another process while a
    /// member of the group, or the unreaped runner, still holds it; the runner
    /// is this process's child, so it holds it until `exited` reaps it, and
    /// the window in which the number could name another group is the few
    /// milliseconds between that reaping and the last signal.
    Group(u32),
    /// A transient user service of its own ([`UnitSuccessor`]): signalled
    /// through the user manager, never by pid or process group.
    Unit(UnitSuccessor),
}

#[cfg(unix)]
impl SuccessorTarget {
    /// Whether any process of it is left.
    fn exists(&self) -> bool {
        match self {
            Self::Group(pid) => i32::try_from(*pid).is_ok_and(|group| {
                // SAFETY: signal 0 only checks that the group can be signalled.
                unsafe { libc::kill(-group, 0) == 0 }
            }),
            Self::Unit(unit) => unit.occupied(),
        }
    }

    /// Ask the runner alone to stand down (`SIGUSR1`).
    fn ask_to_stand_down(&self) {
        match self {
            Self::Group(pid) => {
                if let Ok(runner) = i32::try_from(*pid) {
                    // SAFETY: signals the runner this process started (the
                    // group's leader); a runner that is gone is `ESRCH`.
                    unsafe { libc::kill(runner, libc::SIGUSR1) };
                }
            }
            Self::Unit(unit) => {
                if unit.running() {
                    unit.signal("main", "SIGUSR1");
                }
            }
        }
    }

    /// Send `signal` (`number` for a group, `name` for a unit) to all of it.
    fn signal_all(&self, number: i32, name: &str) {
        match self {
            Self::Group(pid) => {
                if let Ok(group) = i32::try_from(*pid) {
                    // SAFETY: the process group of the runner this process
                    // started; a group that is gone is `ESRCH`, which is ignored.
                    unsafe { libc::kill(-group, number) };
                }
            }
            Self::Unit(unit) => unit.signal("all", name),
        }
    }
}

/// Kill what is left of the new runner's tree and check that it is gone:
/// the runner's group or unit, then every member seen ([`SuccessorTree`]),
/// repeatedly until none runs or [`KILL_VERIFY`] has passed.
#[cfg(unix)] // Called only from the Unix stop paths.
async fn kill_and_verify(
    target: &SuccessorTarget,
    tree: &mut SuccessorTree,
    exited: &mut impl FnMut() -> bool,
) -> StopEnd {
    // Looked at once more while the runner may still be alive: its last
    // children are found before it is killed.
    tree.refresh();
    let started = std::time::Instant::now();
    loop {
        if target.exists() {
            target.signal_all(libc::SIGKILL, "SIGKILL");
        }
        tree.kill_all();
        // The runner's own end is observed (and so reaped, when it is this
        // process's child) before the group is looked at: an unreaped zombie
        // keeps its group "existing".
        let _ = exited();
        let left = tree.alive();
        if left.is_empty() && !target.exists() {
            return StopEnd::Gone;
        }
        if started.elapsed() >= KILL_VERIFY {
            return StopEnd::Survivors(left);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Stop the new runner this runner started, and its tree, because it ended
/// without confirming the resume: no agent of the session is to outlive it.
/// `SIGTERM` to its process group first, `SIGKILL` after `grace` for whatever
/// is left of the group **and of the tree seen** ([`SuccessorTree`]: the agent
/// is not in the group); `exited` says whether the new runner itself has ended.
/// The group is checked as a whole: a leader that obeys `SIGTERM` does not make
/// the members that ignore it safe to leave. [`stop_successor_target`] with
/// [`SuccessorTarget::Group`], whose doc says when the group id is safe to
/// signal.
pub async fn stop_successor(
    pid: u32,
    grace: Duration,
    exited: impl FnMut() -> bool,
    tree: &mut SuccessorTree,
) -> StopEnd {
    stop_successor_target(&SuccessorTarget::Group(pid), grace, exited, tree).await
}

/// [`stop_successor`] of a runner that is a group or a unit of its own.
pub async fn stop_successor_target(
    target: &SuccessorTarget,
    grace: Duration,
    mut exited: impl FnMut() -> bool,
    tree: &mut SuccessorTree,
) -> StopEnd {
    #[cfg(unix)]
    {
        tree.refresh();
        if !target.exists() && tree.alive().is_empty() {
            return StopEnd::Gone;
        }
        if target.exists() {
            target.signal_all(libc::SIGTERM, "SIGTERM");
        }
        let started = std::time::Instant::now();
        while (!exited() || target.exists() || !tree.alive().is_empty())
            && started.elapsed() < grace
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        kill_and_verify(target, tree, &mut exited).await
    }
    #[cfg(not(unix))]
    {
        let _ = (target, grace, &mut exited, tree);
        StopEnd::Gone
    }
}

/// Ask the new runner this runner started to stand down, and kill its tree when
/// it has not ended after `grace` (`specs/Live-Upgrades.md` § Failure and
/// rollback, "Stand down"). The request is `SIGUSR1` to the runner alone: a
/// runner reads `SIGTERM` as a request to end the session, which it reports to
/// the daemon, and a stand-down reports nothing. `exited` says whether the new
/// runner itself has ended; `resumed` re-reads its manifest. The new runner
/// retires its agent's tree itself; what is left after `grace` is killed, the
/// agent (which is in a session of its own, not the runner's group) included
/// ([`SuccessorTree`]). A runner whose manifest says `resumed` before the kill
/// is **not** killed: it confirmed in time, and the answer is
/// [`StopEnd::Resumed`].
pub async fn stand_down_successor(
    pid: u32,
    grace: Duration,
    exited: impl FnMut() -> bool,
    resumed: impl FnMut() -> bool,
    tree: &mut SuccessorTree,
) -> StopEnd {
    stand_down_successor_target(&SuccessorTarget::Group(pid), grace, exited, resumed, tree).await
}

/// [`stand_down_successor`] of a runner that is a group or a unit of its own.
pub async fn stand_down_successor_target(
    target: &SuccessorTarget,
    grace: Duration,
    mut exited: impl FnMut() -> bool,
    mut resumed: impl FnMut() -> bool,
    tree: &mut SuccessorTree,
) -> StopEnd {
    #[cfg(unix)]
    {
        tree.refresh();
        if resumed() {
            return StopEnd::Resumed;
        }
        if !target.exists() && tree.alive().is_empty() {
            return StopEnd::Gone;
        }
        if !exited() {
            target.ask_to_stand_down();
        }
        let started = std::time::Instant::now();
        let mut looks = 0u32;
        while (!exited() || target.exists() || !tree.alive().is_empty())
            && started.elapsed() < grace
        {
            if resumed() {
                return StopEnd::Resumed;
            }
            looks += 1;
            if looks.is_multiple_of(TREE_TICK_EVERY) && !exited() {
                tree.refresh();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // Checked again right before the kill: it may have confirmed during the
        // last of the grace.
        if resumed() {
            return StopEnd::Resumed;
        }
        kill_and_verify(target, tree, &mut exited).await
    }
    #[cfg(not(unix))]
    {
        let _ = (target, grace, &mut exited, &mut resumed, tree);
        StopEnd::Gone
    }
}

/// Why a hand-over failed after the agent had been stopped
/// (`session.upgrade.failed { reason }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoverFailure {
    /// The new runner could not be started (why).
    SpawnFailed(String),
    /// The new runner ended before it said `resumed`.
    SuccessorExited,
    /// [`RESUME_DEADLINE`] passed without `resumed`.
    ResumeNotConfirmed,
}

impl HandoverFailure {
    /// The reason code the event carries.
    pub fn code(&self) -> &'static str {
        match self {
            Self::SpawnFailed(_) => "successor-spawn-failed",
            Self::SuccessorExited => "successor-exited",
            Self::ResumeNotConfirmed => "resume-not-confirmed",
        }
    }

    /// More for the log and the exit message.
    pub fn detail(&self) -> String {
        match self {
            Self::SpawnFailed(why) => format!("the new runner could not be started: {why}"),
            Self::SuccessorExited => "the new runner ended before it confirmed the resume".into(),
            Self::ResumeNotConfirmed => format!(
                "the new runner did not confirm the resume within {} s",
                RESUME_DEADLINE.as_secs()
            ),
        }
    }

    /// `session.upgrade.failed { reason }`, with the code and not the detail.
    pub fn event(&self, now_ms: u64) -> ah_rest_api_contract::SessionEvent {
        ah_rest_api_contract::SessionEvent::session_activity_observation(
            UPGRADE_FAILED_EVENT,
            serde_json::json!({ "reason": self.code() }).to_string(),
            now_ms,
        )
    }
}

/// Log a failed removal of `path` other than "it is not there".
fn remove_logged(path: &Path, result: io::Result<()>) {
    if let Err(error) = result {
        if error.kind() != io::ErrorKind::NotFound {
            tracing::warn!(path = %path.display(), %error, "could not delete a hand-over file");
        }
    }
}

/// What the old runner's wait for a composer to empty came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClearStep {
    /// Write these keystrokes to the agent's terminal now.
    Write(Vec<u8>),
    /// The keystrokes are written; the line has not read empty yet.
    Wait,
    /// The input line reads empty: the quit may be typed.
    Cleared,
    /// It does not, in time: the transition aborts.
    Failed(String),
}

/// How long the input line has to keep reading empty before the quit is typed:
/// a redraw in progress is not an empty line.
pub const COMPOSER_STABLE_FOR: Duration = Duration::from_millis(200);

/// How long the input line has to read empty after the clear keystrokes.
pub const COMPOSER_CLEAR_WAIT: Duration = Duration::from_secs(3);

/// Empties the agent's input line before its quit is typed
/// (`specs/Live-Upgrades.md` § Stop and resume, step 3): the quit is a line
/// typed at the prompt, so text left in the composer would become part of it
/// and be submitted as a prompt. A state machine that owns no clock and no
/// terminal: the host reads the input line with the declaration's `draft`
/// method and calls [`Self::step`] with the reading until it says
/// [`ClearStep::Cleared`] or [`ClearStep::Failed`].
///
/// The keys are written only to a line read whole (one row of text): a line
/// that cannot be read is not cleared blind, as that could destroy text that
/// was never kept. The line must then read empty on two samples
/// [`COMPOSER_STABLE_FOR`] apart: a redraw in progress is not an empty line.
#[derive(Debug)]
pub struct ComposerClear {
    keys: Vec<u8>,
    written_at: Option<std::time::Instant>,
    /// When the line first read empty, in the run of empty readings that is
    /// under way.
    empty_since: Option<std::time::Instant>,
    /// The text the line held when the keys were written.
    cleared_text: Option<String>,
}

impl ComposerClear {
    pub fn new(keys: &[u8]) -> Self {
        Self {
            keys: keys.to_vec(),
            written_at: None,
            empty_since: None,
            cleared_text: None,
        }
    }

    /// Whether the keys were written: the line may have been altered.
    pub fn keys_written(&self) -> bool {
        self.written_at.is_some()
    }

    /// The text the line held when the keys were written.
    pub fn cleared_text(&self) -> Option<&str> {
        self.cleared_text.as_deref()
    }

    /// The next move, given the input line as read at `now`.
    pub fn step(&mut self, now: std::time::Instant, composer: &Draft) -> ClearStep {
        if matches!(composer, Draft::Empty) {
            let since = *self.empty_since.get_or_insert(now);
            return if now.duration_since(since) >= COMPOSER_STABLE_FOR {
                ClearStep::Cleared
            } else {
                ClearStep::Wait
            };
        }
        self.empty_since = None;
        match (self.written_at, composer) {
            (None, Draft::Text(text)) => {
                if self.keys.is_empty() {
                    return ClearStep::Failed(
                        "the input line holds text and the declaration names no keys to empty it"
                            .into(),
                    );
                }
                self.written_at = Some(now);
                self.cleared_text = Some(text.clone());
                ClearStep::Write(self.keys.clone())
            }
            (None, _) => ClearStep::Failed(
                "the input line cannot be read whole, so it is not cleared".into(),
            ),
            (Some(at), _) if now.duration_since(at) >= COMPOSER_CLEAR_WAIT => {
                ClearStep::Failed(format!(
                    "the input line did not read empty {} s after it was cleared (read {composer:?})",
                    COMPOSER_CLEAR_WAIT.as_secs()
                ))
            }
            (Some(_), _) => ClearStep::Wait,
        }
    }
}

/// What became of the text a clear touched, when the transition aborts after
/// the keys were written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftFate {
    /// The keys were not written, or the line still holds the text as it was.
    Untouched,
    /// The line was empty and the text was typed back as one bracketed paste.
    Restored,
    /// The line was altered or cannot be read: the text cannot be put back as
    /// it was and is kept in a file instead
    /// ([`HandoverContext::discard_transition_keeping_draft`]).
    Kept,
}

/// Put back the text `clear` cleared, as far as the line `reading` allows,
/// through `write` (which says whether the bytes were written). Typing the text
/// onto a line that is not empty would duplicate or interleave it, so only an
/// empty line is typed into.
pub fn settle_cleared_draft(
    clear: &ComposerClear,
    reading: &Draft,
    write: impl FnOnce(&[u8]) -> bool,
) -> DraftFate {
    let Some(original) = clear.cleared_text() else {
        return DraftFate::Untouched;
    };
    match reading {
        Draft::Text(text) if text == original => DraftFate::Untouched,
        Draft::Empty if write(&bracketed_paste(original)) => DraftFate::Restored,
        _ => DraftFate::Kept,
    }
}

/// The transient user service the runner of `generation` is started as by a
/// runner that is hosted as one: `ah-runner-<session id>-<generation>`
/// (`specs/Live-Upgrades.md` § Who starts the runner, rule 1). The generation
/// is in the name because the old and the new runner of one session run side
/// by side during the hand-over. [`unit_hosted_from_cgroup`] holds for it, so
/// the next hand-over starts its successor the same way.
pub fn successor_unit_name(session_id: &str, generation: u64) -> String {
    ah_core::task_manager_wire::runner_unit_name(session_id, generation)
}

/// Whether a `/proc/self/cgroup` listing is that of a runner that is a
/// transient `ah-runner-*` user service itself, whose successor is then started as a unit of
/// its own (see [`successor_unit_name`]).
pub fn unit_hosted_from_cgroup(cgroup: &str) -> bool {
    cgroup.lines().any(|line| {
        let path = line.rsplit(':').next().unwrap_or_default();
        // `runner` is where a runner moves itself in a unit of its own. In any
        // other unit, another session's runner's among them, it makes a cgroup
        // of its own name first (`ah_proc_contain::linux::delegation`).
        service_cgroup(path).is_some_and(|unit| {
            matches!(&path[unit.len()..], "" | "/runner")
                && unit.rsplit('/').next().is_some_and(|name| name.starts_with("ah-runner-"))
        })
    })
}

/// The recorder settings `args` carry that a successor repeats.
pub fn recorder_launch(args: &RecordArgs) -> RecorderLaunch {
    RecorderLaunch {
        passthrough: args.passthrough,
        headless: args.headless,
        task_manager_socket: args.task_manager_socket.clone(),
        agent_software: args.agent_software.clone(),
        agent_model: args.agent_model.clone(),
        no_monitoring: args.no_monitoring,
        non_interactive: args.non_interactive,
        hooks_available: args.hooks_available,
        process_timeouts_mode: args.process_timeouts_mode.clone(),
        brotli_q: Some(args.brotli_q),
        direct_events: crate::record::direct_events_requested(args),
    }
}

/// Confirms a resume (step 6): the activity record has shown a confirmed
/// resume ([`ah_agent_activity::is_resume_confirmed`]) for the quiet period.
#[derive(Debug, Default)]
pub struct ResumeConfirmer {
    quiet: QuietPeriod,
    starts_turn_itself: bool,
}

impl ResumeConfirmer {
    /// `starts_turn_itself`: the agent's `resume_behavior` says it starts a
    /// turn by itself after the stop.
    pub fn new(starts_turn_itself: bool) -> Self {
        Self {
            quiet: QuietPeriod::default(),
            starts_turn_itself,
        }
    }

    /// Look at the record at `now_ms`; `true` once the resume is confirmed.
    pub fn observe(&mut self, now_ms: u64, record: &ActivityRecord) -> bool {
        self.quiet.observe(now_ms, is_resume_confirmed(record, self.starts_turn_itself))
    }
}

/// What typing the draft back came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftRestore {
    /// The old runner kept no draft.
    NothingKept,
    /// The draft was typed back and its file deleted.
    Restored,
    /// The draft could not be typed back; its file is left.
    Failed(String),
}

/// Type the draft the old runner kept in `state_dir` back, as one bracketed
/// paste that does not submit it, through `write` (which says whether the
/// bytes were written), and delete the file.
pub fn restore_draft(
    state_dir: &Path,
    session_id: &str,
    write: impl FnOnce(&[u8]) -> bool,
) -> DraftRestore {
    let store = DraftStore::new(state_dir.join(DRAFT_DIR));
    let text = match store.read(session_id) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return DraftRestore::NothingKept,
        Err(error) => {
            return DraftRestore::Failed(format!("the kept draft is unreadable: {error}"));
        }
    };
    if text.is_empty() {
        let _ = store.remove(session_id);
        return DraftRestore::NothingKept;
    }
    if !write(&bracketed_paste(&text)) {
        return DraftRestore::Failed("the draft could not be typed into the terminal".into());
    }
    if let Err(error) = store.remove(session_id) {
        return DraftRestore::Failed(format!(
            "the restored draft's file could not be deleted: {error}"
        ));
    }
    DraftRestore::Restored
}

#[cfg(test)]
mod tests;
