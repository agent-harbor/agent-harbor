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
//! The host recorders (`crate::record`) differ in where the PTY, the followers
//! and the events come from; everything that is not that is here, with no
//! terminal and no clock of its own, so it is tested against the real
//! filesystem.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_agent_activity::{
    ActivityRecord, DraftStore, QuietPeriod, bracketed_paste, declaration_for_software,
    is_resume_confirmed,
};
use ah_agents::runner_handoff::{
    AdoptedResources, HANDOFF_SCHEMA, Handoff, RecorderLaunch, finalize_manifest,
    handoff_file_name, manifest_state,
};

use crate::record::RecordArgs;
use crate::runner_upgrade::{
    ABORT_EMBEDDED_VIEWER, ABORT_PRIVATE_SOCKET, ABORT_QUIT_UNKNOWN, ABORT_RESUME_UNSUPPORTED,
    ABORT_UNIT_HOSTED, DRAFT_DIR, FencedUpgrade, StopRefusal,
};

/// How long the agent has to end after its quit is typed
/// (`specs/Live-Upgrades.md` § Stop and resume, step 3).
pub const QUIT_WAIT: Duration = Duration::from_secs(30);

/// How long the old runner waits for the new runner to say `resumed`
/// (step 6; the rollback of § Failure and rollback follows it).
pub const RESUME_DEADLINE: Duration = Duration::from_secs(120);

/// The resume argv of a launch: its arguments without the initial prompt,
/// plus the agent's resume option and the native session id
/// (`ah_cli::resume_launch::resume_args`, handed down because the `ah <agent>`
/// definition lives above this crate).
pub type ResumeLaunchFn = fn(&[String], &str) -> Result<Vec<String>, String>;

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
    /// The runner is a transient `ah-runner-*` user service.
    pub unit_hosted: bool,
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
    /// This executable, used when the request names no target runner.
    pub own_exe: Option<PathBuf>,
}

/// The stop, planned: the hand-off is on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopPlan {
    /// The hand-off file ([`ah_agents::runner_handoff::handoff_file_name`]).
    pub handoff_file: PathBuf,
    /// What to type at the agent's idle prompt.
    pub quit: Vec<u8>,
    /// The program of the new runner and of the resume command.
    pub program: String,
    /// The native session the new runner resumes.
    pub native_session_id: String,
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

impl HandoverContext {
    /// The context of the recorder `args` describe, or `None` for a recording
    /// that is no session's runner (no session id, or no session socket to
    /// hand over). `pty` is the terminal size at the start.
    pub fn from_args(args: &RecordArgs, pty: (u16, u16)) -> Option<Self> {
        let session_id = args.session_id.clone()?;
        let session_socket = PathBuf::from(args.session_socket.as_ref()?);
        let manifest_path = args.runner_manifest.clone()?;
        let environment = args
            .env_vars
            .iter()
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
            own_exe: std::env::current_exe().ok(),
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
        if host.unit_hosted {
            return refuse(
                ABORT_UNIT_HOSTED,
                "this runner is a transient user service, which would stop its successor with it",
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
        if let Err(why) = resume(&self.args, "probe") {
            return refuse(ABORT_RESUME_UNSUPPORTED, &why);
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
        };
        let handoff_file = self.manifest_dir().join(handoff_file_name(&self.session_id));
        std::fs::create_dir_all(self.manifest_dir())?;
        handoff.write(&handoff_file)?;
        Ok(StopPlan {
            handoff_file,
            quit: quit.keystrokes(),
            program,
            native_session_id,
        })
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

/// Watch the new runner's manifest for `resumed`, every `poll`, until
/// `deadline`; `successor_alive` says whether the new runner still runs.
pub async fn wait_resumed(
    manifest: &Path,
    deadline: Duration,
    poll: Duration,
    mut successor_alive: impl FnMut() -> bool,
) -> ResumeWait {
    let started = std::time::Instant::now();
    loop {
        if manifest_state(manifest).as_deref()
            == Some(ah_agents::runner_handoff::MANIFEST_STATE_RESUMED)
        {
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

/// Whether a `/proc/self/cgroup` listing puts the process in a transient
/// `ah-runner-*` user service.
pub fn unit_hosted_from_cgroup(cgroup: &str) -> bool {
    cgroup.lines().any(|line| {
        let path = line.rsplit(':').next().unwrap_or_default();
        let unit = path.rsplit('/').next().unwrap_or_default();
        unit.starts_with("ah-runner-") && unit.ends_with(".service")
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
