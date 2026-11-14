// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent record --adopt <hand-off file>`: a runner that takes over a
//! session from the runner before it (`specs/Live-Upgrades.md` § Stop and
//! resume, steps 4 and 5).
//!
//! The hand-off file ([`ah_agents::runner_handoff::Handoff`]) carries what the
//! old runner provisioned and owns. Adopting it means this runner provisions
//! none of that again: it starts in the workspace, runs the resume command
//! with the launch environment, binds the session socket the old runner
//! released, appends to the `.ahr` as the next generation, and writes its own
//! manifest as `{session}.{generation}.json`.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Args;

use ah_agents::runner_handoff::{AdoptedResources, Handoff, RecorderLaunch};

use crate::record::RecordArgs;

/// The `--adopt` argument and what adopting it settled.
#[derive(Args, Debug, Clone, Default)]
pub struct AdoptArgs {
    /// The hand-off file of the runner this one replaces. The command, its
    /// environment, the session, its socket and recording, and the terminal
    /// size all come from it, so none of them may be given as well. Hidden:
    /// plumbing between the old runner and the new one.
    #[arg(id = "adopt", long = "adopt", value_name = "FILE", hide = true)]
    pub file: Option<PathBuf>,

    /// What adopting settled, once [`apply`] has read the file.
    #[arg(skip)]
    pub adopted: Option<Adopted>,
}

/// What a hand-off file settled for this runner.
#[derive(Debug, Clone)]
pub struct Adopted {
    /// This runner's generation.
    pub runner_generation: u64,
    /// The old runner's manifest.
    pub predecessor_manifest: PathBuf,
    /// What the session's launch provisioned, which this runner did not.
    pub resources: AdoptedResources,
    /// The frame sequence the old runner's final manifest ended at: the next
    /// generation's frames continue from it.
    pub last_emitted_frame_seq: Option<u64>,
    /// The file that claims this generation of the session for this runner,
    /// removed when it exits.
    pub claim: PathBuf,
    /// The hand-off file this runner was started with. It stays where it is:
    /// a daemon completing a failed hand-off reads it, and the old runner
    /// deletes it once this one says `resumed`
    /// (`specs/Live-Upgrades.md` § Stop and resume, step 5).
    pub handoff_file: PathBuf,
    /// The previous generation's final manifest, which goes with this
    /// runner's own when the session's last runner exits.
    pub previous_manifest: PathBuf,
    /// Set when this runner is the **rollback** of a failed upgrade
    /// (`specs/Live-Upgrades.md` § Failure and rollback): the failure's code.
    /// Its predecessor is two generations back, and it reports the rollback
    /// (`session.upgrade.rolled_back`) where an ordinary new runner reports
    /// `session.upgrade.completed`.
    pub rollback_reason: Option<String>,
    /// The agent executable this runner's launch is pinned to (a rollback's).
    /// Its `NAME=value` entries are in the launch environment and are left
    /// out of the environment this runner hands on.
    pub agent_pin: Option<ah_agents::runner_handoff::AgentPin>,
    /// Claude Code's task ledger as the recording the runner continues holds
    /// it (`specs/Session-Activity-States.md` T10): read before this runner
    /// writes to the recording. `None` for an agent without the ledger.
    pub ledger_rebuild: Option<LedgerRebuild>,
}

/// The ledger projections a runner that continues a recording read from it
/// (`specs/Session-Activity-States.md` T10).
#[derive(Debug, Clone)]
pub enum LedgerRebuild {
    /// Every projection the recording holds, in recorded order, each with the
    /// time the recorder applied its line.
    Read(Vec<(serde_json::Value, u64)>),
    /// The projections could not all be read: why. The ledger's classes stay
    /// unobservable until the followed transcript reaches a quiescent turn
    /// end (Session-Activity-States.md T10).
    Unreadable(String),
}

impl LedgerRebuild {
    /// The projections `recording` holds: every `session.activity.ledger-line`
    /// observation, in recorded order. A record that names the event and does
    /// not decode, and a recording that cannot be read to its end, make it
    /// [`LedgerRebuild::Unreadable`]: a rebuild from part of the ledger
    /// would count what the missing part ended. Only the agent-event records
    /// are decoded, and only those that name the event.
    pub fn read(recording: &std::path::Path) -> Self {
        match read_ledger_projections(recording) {
            Ok(projections) => Self::Read(projections),
            Err(error) => Self::Unreadable(format!("{}: {error:#}", recording.display())),
        }
    }
}

fn read_ledger_projections(recording: &std::path::Path) -> Result<Vec<(serde_json::Value, u64)>> {
    use ah_rest_api_contract::SessionEvent;
    let needle = ah_agent_activity::LEDGER_LINE_EVENT.as_bytes();
    let mut reader = ah_recorder::AhrReader::new(recording)?;
    let mut projections = Vec::new();
    reader.visit_agent_event_records(|_, _, _, payload| {
        if !payload.windows(needle.len()).any(|window| window == needle) {
            return Ok(());
        }
        // A record that only mentions the name (a tool call's text, an event
        // this build cannot decode) is no projection: every projection is an
        // observation this build's types decode.
        let Ok(SessionEvent::SessionActivityObservation(observed)) =
            serde_json::from_slice::<SessionEvent>(payload)
        else {
            return Ok(());
        };
        if observed.name != needle {
            return Ok(());
        }
        let projection =
            serde_json::from_slice(&observed.payload).map_err(std::io::Error::other)?;
        projections.push((projection, observed.timestamp));
        Ok(())
    })?;
    Ok(projections)
}

/// Whether the recorded agent is Claude Code, the one agent with the task
/// ledger.
fn runs_claude_code(agent_software: Option<&str>) -> bool {
    agent_software
        .and_then(ah_agent_activity::declaration_for_software)
        .is_some_and(|declaration| declaration.agent == "claude-code")
}

/// Apply the recorder settings the old runner handed over to `args`: the
/// successor is the same kind of recorder with the same daemon link. A flag
/// the command line already carries is left as it is, and a setting the file
/// leaves out leaves the argument alone.
pub fn apply_recorder_launch(args: &mut RecordArgs, recorder: &RecorderLaunch) {
    args.passthrough |= recorder.passthrough;
    args.headless |= recorder.headless;
    args.no_monitoring |= recorder.no_monitoring;
    args.non_interactive |= recorder.non_interactive;
    args.hooks_available |= recorder.hooks_available;
    args.direct_events |= recorder.direct_events;
    let fill = |slot: &mut Option<String>, value: &Option<String>| {
        if slot.is_none() {
            slot.clone_from(value);
        }
    };
    fill(&mut args.task_manager_socket, &recorder.task_manager_socket);
    fill(&mut args.agent_software, &recorder.agent_software);
    fill(&mut args.agent_model, &recorder.agent_model);
    fill(
        &mut args.process_timeouts_mode,
        &recorder.process_timeouts_mode,
    );
    // `--brotli-q` has a default, so only the default is the file's to replace.
    if let Some(quality) = recorder.brotli_q {
        if args.brotli_q == DEFAULT_BROTLI_Q {
            args.brotli_q = quality;
        }
    }
}

/// `--brotli-q`'s default.
const DEFAULT_BROTLI_Q: u32 = 4;

/// Settle `args` from the hand-off file `--adopt` names, if it names one:
/// read and check it, then replace the arguments a launch would have given
/// with the ones it records. Idempotent, as the settling that follows it is.
pub fn apply(args: &mut RecordArgs) -> Result<()> {
    let Some(file) = args.adoption.file.clone() else {
        if args.command.is_empty() {
            bail!("a command is required unless --adopt names a hand-off file");
        }
        return Ok(());
    };
    if args.adoption.adopted.is_some() {
        return Ok(());
    }
    if !args.command.is_empty()
        || !args.args.is_empty()
        || args.session_id.is_some()
        || args.session_socket.is_some()
        || args.out_file.is_some()
    {
        bail!(
            "--adopt takes the command, session, socket and recording from the hand-off file; \
             none of them may be given with it"
        );
    }
    let handoff = Handoff::read(&file)?;
    let predecessor = handoff.check_predecessor(process_is_alive)?;
    apply_recorder_launch(args, &handoff.recorder);
    // Only one runner takes a generation: a second one started from the same
    // hand-off must not also write the recording and the socket.
    let manifests = ah_core::task_manager_wire::runner_manifests_dir();
    let claim = manifests.join(format!(
        "{}.claim",
        ah_core::task_manager_wire::runner_generation_manifest_file_name(
            &handoff.session_id,
            handoff.runner_generation
        )
        .trim_end_matches(".json")
    ));
    Handoff::claim(&claim, std::process::id(), |pid| {
        process_is_alive(pid, None)
    })?;
    // Another live recorder serving the socket would make this one bind a
    // private socket of its own instead (`claim_session_socket`): for an
    // adopter that means two runners for one session.
    if ah_recorder::passthrough_recorder::session_socket_is_served(&handoff.session_socket) {
        let _ = std::fs::remove_file(&claim);
        bail!(
            "the session socket {} is served by a live runner",
            handoff.session_socket.display()
        );
    }

    args.session_id = Some(handoff.session_id.clone());
    args.command = handoff.command;
    args.args = handoff.args;
    // The resumed agent goes on writing a transcript that exists before this
    // runner starts, which its session watcher follows only when told the id
    // (`specs/AHR-Event-Fusion.md`, "Native Session Ownership Invariant");
    // while it follows none, the task ledger's classes are unobservable and
    // the resume is never confirmed (`specs/Session-Activity-States.md` T0).
    // A session the command line already names is the operator's.
    if args.resume_native_session.is_none() && args.follow_native_session.is_none() {
        args.resume_native_session = in_place_resume_id(args.agent_software.as_deref(), &args.args);
    }
    // The old runner's own launch settled where the agent file goes and named
    // it in the environment; this runner settles it again (and a new
    // launch records the new executable in it), so the old assignment goes.
    args.env_vars.extend(
        handoff
            .environment
            .into_iter()
            .filter(|(key, _)| key != ah_agents::agent_record::AGENT_FILE_ENV)
            .map(|(key, value)| format!("{key}={value}")),
    );
    // A rollback runs the previous executable: the pin comes last, so it wins
    // over a launch override the environment carried.
    if let Some(pin) = &handoff.agent_pin {
        args.env_vars.extend(pin.assignments());
    }
    args.session_socket = Some(handoff.session_socket.to_string_lossy().into_owned());
    args.out_file = handoff.recording;
    args.cols = Some(handoff.pty_cols);
    args.rows = Some(handoff.pty_rows);
    if let Some(workspace) = &handoff.adopted.workspace {
        std::env::set_current_dir(workspace)
            .with_context(|| format!("entering the adopted workspace {}", workspace.display()))?;
        args.repo = Some(workspace.to_string_lossy().into_owned());
    }
    args.runner_manifest = Some(handoff.runner_manifest.clone().unwrap_or_else(|| {
        ah_core::task_manager_wire::runner_manifests_dir().join(
            ah_core::task_manager_wire::runner_generation_manifest_file_name(
                args.session_id.as_deref().unwrap_or_default(),
                handoff.runner_generation,
            ),
        )
    }));
    let previous_manifest = handoff.predecessor_manifest.clone();
    // The ledger's projections, read before this runner appends to the
    // recording (Session-Activity-States.md T10), for the agent that has the
    // ledger.
    // A Claude Code runner that continues a session always rebuilds, whatever
    // its argv resumes: until it has, its ledger's classes are unobservable,
    // and one with no recording to read stays so.
    let ledger_rebuild = runs_claude_code(args.agent_software.as_deref()).then(|| {
        args.out_file.as_deref().map_or_else(
            || LedgerRebuild::Unreadable("the session has no recording to read".into()),
            LedgerRebuild::read,
        )
    });
    if let Some(LedgerRebuild::Unreadable(why)) = &ledger_rebuild {
        tracing::warn!(
            %why,
            "the task ledger's projections could not all be read from the recording; its \
             classes stay unobservable until the followed transcript reaches a quiescent turn end"
        );
    }
    args.adoption.adopted = Some(Adopted {
        runner_generation: handoff.runner_generation,
        predecessor_manifest: handoff.predecessor_manifest,
        resources: handoff.adopted,
        // A rollback names where the numbering resumes itself: the runner it
        // follows may have used numbers after its predecessor's last.
        last_emitted_frame_seq: handoff
            .continue_after
            .into_iter()
            .chain(predecessor.last_emitted_frame_seq)
            .max(),
        claim,
        handoff_file: file,
        previous_manifest,
        rollback_reason: handoff.rollback_reason,
        agent_pin: handoff.agent_pin,
        ledger_rebuild,
    });
    Ok(())
}

/// The native session a hand-off's resume argv continues in place: what an
/// `ah claude` launch hands the agent after `--` (`--resume <id>`, without
/// `--fork-session`), as the launcher itself reads it
/// (`ah_agents::passthrough_args::claude_in_place_resume_id`). Only a Claude
/// Code recorder resumes a native session by id; every other agent has none.
fn in_place_resume_id(agent_software: Option<&str>, args: &[String]) -> Option<String> {
    if agent_software != Some(ah_domain_types::AgentSoftware::Claude.cli_arg()) {
        return None;
    }
    let agent_args = &args[args.iter().position(|arg| arg == "--")? + 1..];
    ah_agents::passthrough_args::claude_in_place_resume_id(agent_args)
}

/// Whether the process `pid`, started at `start_ticks` where that is known,
/// runs. A pid that another process now holds is not the runner that wrote
/// the manifest. Where the platform has no start time, the pid alone decides.
pub fn process_is_alive(pid: u32, start_ticks: Option<u64>) -> bool {
    match start_ticks {
        Some(recorded) => ah_server::session_adoption::RecorderProcess {
            pid,
            start_ticks: Some(recorded),
        }
        .alive(),
        None => pid_is_alive(pid),
    }
}

/// Whether some process has this pid.
fn pid_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = i32::try_from(pid) else {
            return false;
        };
        // SAFETY: signal 0 sends nothing; `kill` only reports whether the
        // process exists and may be signalled.
        let result = unsafe { libc::kill(pid, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::*;

    fn args(words: &[&str]) -> RecordArgs {
        let mut argv = vec!["record"];
        argv.extend_from_slice(words);
        RecordArgs::parse_from(argv)
    }

    fn launch() -> RecorderLaunch {
        RecorderLaunch {
            passthrough: true,
            headless: true,
            task_manager_socket: Some("/run/tm.sock".into()),
            agent_software: Some("claude".into()),
            agent_model: Some("opus".into()),
            no_monitoring: true,
            non_interactive: true,
            hooks_available: true,
            process_timeouts_mode: Some("monitor".into()),
            brotli_q: Some(7),
            direct_events: true,
        }
    }

    /// The successor is the same kind of recorder as the runner it replaces:
    /// every setting the file carries reaches the arguments the recorder reads.
    #[test]
    fn the_handed_over_recorder_settings_reach_the_arguments() {
        let mut args = args(&["--adopt", "/h.json"]);
        apply_recorder_launch(&mut args, &launch());
        assert!(args.passthrough && args.headless);
        assert_eq!(args.task_manager_socket.as_deref(), Some("/run/tm.sock"));
        assert_eq!(args.agent_software.as_deref(), Some("claude"));
        assert_eq!(args.agent_model.as_deref(), Some("opus"));
        assert!(args.no_monitoring && args.non_interactive && args.hooks_available);
        assert_eq!(args.process_timeouts_mode.as_deref(), Some("monitor"));
        assert_eq!(args.brotli_q, 7);
        assert!(args.direct_events);
    }

    /// A flag on the command line is the operator's: the file does not
    /// override it; a setting the file leaves out changes nothing.
    #[test]
    fn the_command_line_wins_and_an_empty_file_changes_nothing() {
        let mut args = args(&[
            "--adopt",
            "/h.json",
            "--task-manager-socket",
            "/mine.sock",
            "--agent-software",
            "codex",
        ]);
        apply_recorder_launch(&mut args, &launch());
        assert_eq!(args.task_manager_socket.as_deref(), Some("/mine.sock"));
        assert_eq!(args.agent_software.as_deref(), Some("codex"));

        let mut plain = self::args(&["--adopt", "/h.json"]);
        apply_recorder_launch(&mut plain, &RecorderLaunch::default());
        assert!(!plain.passthrough && !plain.headless && !plain.no_monitoring);
        assert_eq!(plain.task_manager_socket, None);
        assert_eq!(plain.brotli_q, 4, "the default stays");
    }

    /// The new runner follows the transcript its resumed Claude Code agent goes
    /// on writing: the id comes from the agent's own `--resume` after `--`;
    /// a fork, another agent, a picker and the launcher's own words name none.
    #[test]
    fn the_resumed_claude_session_is_taken_from_the_resume_argv() {
        let id = "0B7E6C1E-AAAA-BBBB-CCCC-123456789ABC";
        let argv = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        let resume = argv(&[
            "claude",
            "--no-record",
            "--cwd",
            "/ws",
            "--",
            "--resume",
            id,
        ]);
        assert_eq!(
            in_place_resume_id(Some("claude"), &resume).as_deref(),
            Some("0b7e6c1e-aaaa-bbbb-cccc-123456789abc")
        );
        assert_eq!(in_place_resume_id(Some("codex"), &resume), None);
        assert_eq!(in_place_resume_id(None, &resume), None);
        assert_eq!(
            in_place_resume_id(
                Some("claude"),
                &argv(&["claude", "--", "--resume", id, "--fork-session"])
            ),
            None
        );
        assert_eq!(
            in_place_resume_id(Some("claude"), &argv(&["claude", "--", "--resume"])),
            None
        );
        assert_eq!(
            in_place_resume_id(Some("claude"), &argv(&["claude", "--resume", id])),
            None,
            "a word before `--` is the launcher's"
        );
    }

    /// A predecessor is a process: this one, by its start time, runs; the same
    /// pid at another start time does not; a process that ended does not.
    #[cfg(target_os = "linux")]
    #[test]
    fn liveness_is_a_pid_and_its_start_time() {
        let own = std::process::id();
        let ticks = ah_server::session_adoption::RecorderProcess::of(own)
            .start_ticks
            .expect("linux has process start times");
        assert!(process_is_alive(own, Some(ticks)));
        assert!(
            process_is_alive(own, None),
            "no start time: the pid decides"
        );
        assert!(
            !process_is_alive(own, Some(ticks + 1)),
            "a pid another process holds is not the runner"
        );

        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        let child_ticks = ah_server::session_adoption::RecorderProcess::of(pid).start_ticks;
        child.wait().unwrap();
        assert!(
            !process_is_alive(pid, child_ticks),
            "a process that ended is gone"
        );
    }
}
