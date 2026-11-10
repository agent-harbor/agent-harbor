// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorders' side of an agent upgrade: the upgrade driver of the headless
//! and the native recorder, the old runner's stop of its agent (empty the
//! input line, type the quit, retire the tree), and its start of the new runner
//! with the wait for `resumed` (`specs/Live-Upgrades.md` § Stop and resume).
//! Split out of the recorder, which it reaches through `super`.

use super::*;

/// The recorder's upgrade driver (`specs/Live-Upgrades.md` § Stop and resume,
/// steps 1 and 2; [`crate::runner_upgrade`]), for a recording that has a
/// session id. The ledger and the agent are those the recording's native
/// session watcher lists its sessions under, so the driver finds the native
/// session of this recording.
pub(super) fn upgrade_runner_for(
    args: &RecordArgs,
    stop_refusal: Option<crate::runner_upgrade::StopRefusal>,
) -> Option<crate::runner_upgrade::UpgradeRunner> {
    let session_id = args.session_id.clone()?;
    let manifest_dir = args
        .runner_manifest
        .as_ref()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(ah_core::task_manager_wire::runner_manifests_dir);
    let software = args.agent_software.clone().unwrap_or_default();
    let ledger_agent = software
        .parse::<AgentSoftware>()
        .ok()
        .and_then(agent_software_to_watcher_agent_type)
        .and_then(|agent| ah_agents::recorded_native_sessions::ledger_agent_name(&agent))
        .map(str::to_string);
    let ledger_path =
        ah_agents::recorded_native_sessions::RecordedNativeSessionsLedger::for_session(
            session_id.clone(),
        )
        .map(|ledger| ledger.path().to_path_buf());
    let identity = crate::runner_upgrade::RunnerIdentity {
        stop_refusal,
        state_dir: crate::runner_upgrade::upgrade_state_dir(
            &manifest_dir,
            &session_id,
            args.adoption.adopted.as_ref().map_or(1, |a| a.runner_generation),
        ),
        session_id,
        ledger_path,
        ledger_agent,
        software,
        agent_version: args.agent_version.clone(),
        runner_generation: args.adoption.adopted.as_ref().map_or(1, |a| a.runner_generation),
    };
    Some(crate::runner_upgrade::UpgradeRunner::new(
        identity,
        ah_recorder::input_gate::InputGate::new(),
        crate::runner_upgrade::configured_background_wait_ms(),
    ))
}

/// Record the session events of an upgrade step, tell the followers and the
/// daemon (the interactive recorder: the followers are its session socket's,
/// the daemon is reached over its control link).
pub(super) async fn apply_upgrade_effects(
    effects: crate::runner_upgrade::Effects,
    session: &RecordingSession,
    agent_event_idx: &mut u32,
    sink: &mut impl SessionEventSink,
    followers: Option<&SessionSocket>,
    control_link: Option<&crate::recorder_control_link::RecorderControlLink>,
) {
    for event in effects.events {
        if let Err(error) =
            write_session_event_record(session, &event, *agent_event_idx, EVENT_TAG_SESSION_INFO)
        {
            warn!(%error, "Failed to record an upgrade event");
        }
        *agent_event_idx = agent_event_idx.saturating_add(1);
        sink.deliver(event);
    }
    if let (Some(frame), Some(socket)) = (effects.followers, followers) {
        // Not through the backlog: see `FollowerFeed::broadcast`.
        let _ = socket.tx.send(frame.to_length_prefixed_bytes());
    }
    if let Some(link) = control_link {
        for frame in effects.daemon {
            link.send_frame(frame).await;
        }
    }
}

/// What the headless recording's upgrade task owns.
pub(super) struct PassthroughUpgradeDriver {
    pub(super) runner: UpgradeRunner,
    pub(super) requests: mpsc::UnboundedReceiver<ah_core::task_manager_wire::PrepareUpgradePayload>,
    pub(super) daemon_frames: mpsc::UnboundedSender<TaskManagerMessage>,
    pub(super) activity: std::sync::Arc<std::sync::Mutex<ah_agent_activity::ActivityTracker>>,
    pub(super) followers: Option<ah_recorder::passthrough_recorder::FollowerFeed>,
    pub(super) feed: PassthroughFeed,
    pub(super) events: Option<mpsc::Sender<SessionEvent>>,
    pub(super) stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) declaration: Option<&'static ah_agent_activity::LiveUpgradeDeclaration>,
    /// What stopping the agent for the hand-over needs, once the fence stands.
    pub(super) handover: Option<HandoverParts>,
    /// The resume this runner is confirming, when it adopted a session.
    pub(super) resume: Option<ResumeWatch>,
    /// The agent's terminal, for typing the draft back.
    pub(super) resume_input: Option<mpsc::UnboundedSender<Vec<u8>>>,
}

/// What the old runner's stop step needs from the recorder.
pub(super) struct HandoverParts {
    pub(super) context: crate::runner_handover::HandoverContext,
    pub(super) signal: std::sync::Arc<ah_recorder::handover::HandoverSignal>,
    /// The agent's terminal, through the path followers' keystrokes take.
    pub(super) input: mpsc::UnboundedSender<Vec<u8>>,
    /// The upgrade's input gate, for the log of what arrived after the fence.
    pub(super) gate: std::sync::Arc<ah_recorder::input_gate::InputGate>,
    /// Retires the agent's tree when the quit is not obeyed in time.
    pub(super) shutdown: ah_recorder::passthrough_recorder::PassthroughRecorderShutdown,
    /// Where the stop step leaves what the end of the run needs.
    pub(super) slot: std::sync::Arc<std::sync::Mutex<Option<StopState>>>,
}

/// The stop, started: the plan, and the timer that retires the tree.
pub(super) struct StopState {
    pub(super) plan: crate::runner_handover::StopPlan,
    pub(super) timer: tokio::task::JoinHandle<()>,
}

/// A new runner's confirmation of its resumed agent.
pub(super) struct ResumeWatch {
    pub(super) confirmer: crate::runner_handover::ResumeConfirmer,
    /// This runner's generation manifest, moved to `resumed` on confirmation.
    pub(super) manifest: PathBuf,
    pub(super) state_dir: PathBuf,
    pub(super) session_id: String,
    /// The agent version before the upgrade, from the restart capture.
    pub(super) from: String,
}

/// The agent version the old runner's restart capture recorded, if it can be
/// read.
pub(super) fn captured_agent_version(state_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(state_dir.join(crate::runner_upgrade::CAPTURE_FILE)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value["agent"]["version"].as_str().map(str::to_string)
}

/// The screen as a generic signal of the record: its `ui`, and the input line.
pub(super) fn apply_screen_signals(
    tracker: &mut ah_agent_activity::ActivityTracker,
    screen: &str,
    declaration: Option<&ah_agent_activity::LiveUpgradeDeclaration>,
    question_on_screen: bool,
) {
    let (idle_prompt, frame) = declaration
        .map_or(("", ah_agent_activity::PromptFrame::Bare), |d| {
            (d.idle_prompt, d.prompt_frame)
        });
    let ui = ah_agent_activity::classify_screen(screen, idle_prompt, frame, question_on_screen);
    let idle = ui == ah_agent_activity::Ui::IdlePrompt;
    tracker.apply(ah_agent_activity::Signal::Screen(ui));
    if let (true, Some(declaration)) = (idle, declaration) {
        let rows: Vec<&str> = screen.lines().collect();
        tracker.apply(ah_agent_activity::Signal::Draft(
            ah_agent_activity::read_draft(declaration, &rows),
        ));
    }
}

/// One look of the headless upgrade task: while a request is active or a
/// resume is being confirmed, read the modelled screen into the activity record
/// (between turns only, as the foreground recorder's `checkpoint_look` does, so
/// a question a park recorded is not overwritten by a weaker reading), then
/// let the runner see the record. Synchronous, so the tracker's lock is never
/// held across an await.
pub(super) fn passthrough_upgrade_look(
    driver: &mut PassthroughUpgradeDriver,
) -> crate::runner_upgrade::Effects {
    let confirming = driver.resume.is_some();
    if !driver.runner.is_active() && !confirming {
        return crate::runner_upgrade::Effects::default();
    }
    let screen = driver.followers.as_ref().map(|feed| feed.screen_text());
    let now_ms = chrono::Utc::now().timestamp_millis() as u64;
    let mut tracker = driver.activity.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(screen) = screen {
        if tracker.record().turn != ah_agent_activity::Turn::Running {
            apply_screen_signals(&mut tracker, &screen, driver.declaration, false);
        }
    }
    let mut effects = if driver.runner.is_active() {
        driver.runner.tick(&tracker, now_ms)
    } else {
        crate::runner_upgrade::Effects::default()
    };
    if let Some(watch) = driver.resume.as_mut() {
        if watch.confirmer.observe(now_ms, tracker.record()) {
            let watch = driver.resume.take().expect("checked above");
            let input = driver.resume_input.clone();
            effects.events.extend(confirm_resume(&watch, now_ms, |bytes| {
                input.is_some_and(|input| input.send(bytes.to_vec()).is_ok())
            }));
        }
    }
    effects
}

/// The resume is confirmed: type the draft back, tell the old runner by moving
/// this manifest to `resumed`, and return the event to record
/// (`specs/Live-Upgrades.md` § Stop and resume, step 6).
pub(super) fn confirm_resume(
    watch: &ResumeWatch,
    now_ms: u64,
    write: impl FnOnce(&[u8]) -> bool,
) -> Vec<SessionEvent> {
    match crate::runner_handover::restore_draft(&watch.state_dir, &watch.session_id, write) {
        crate::runner_handover::DraftRestore::Failed(reason) => {
            warn!(session_id = %watch.session_id, %reason, "the draft was not restored");
        }
        crate::runner_handover::DraftRestore::Restored => {
            info!(session_id = %watch.session_id, "the draft was typed back");
        }
        crate::runner_handover::DraftRestore::NothingKept => {}
    }
    if let Err(error) = ah_agents::runner_handoff::mark_manifest_resumed(&watch.manifest, now_ms) {
        error!(%error, manifest = %watch.manifest.display(), "could not mark the resume confirmed");
    } else {
        info!(session_id = %watch.session_id, "the resumed agent is confirmed");
    }
    let payload =
        serde_json::json!({ "from": watch.from, "to": crate::runner_upgrade::UNKNOWN_VERSION })
            .to_string();
    vec![SessionEvent::session_activity_observation(
        crate::runner_upgrade::UPGRADE_COMPLETED_EVENT,
        payload,
        now_ms,
    )]
}

/// The input line of the agent as the declaration reads it from `screen`; a
/// recorder with no declaration or no screen reads it as unreadable.
pub(super) fn composer_reading(
    declaration: Option<&'static ah_agent_activity::LiveUpgradeDeclaration>,
    screen: Option<&str>,
) -> ah_agent_activity::Draft {
    match (declaration, screen) {
        (Some(declaration), Some(screen)) => {
            let rows: Vec<&str> = screen.lines().collect();
            ah_agent_activity::read_draft(declaration, &rows)
        }
        _ => ah_agent_activity::Draft::Unreadable,
    }
}

/// What the native recorder holds between the fence and the quit: the stop
/// planned and the input line being emptied.
pub(super) struct NativePendingStop {
    pub(super) plan: crate::runner_handover::StopPlan,
    pub(super) clear: crate::runner_handover::ComposerClear,
}

/// The transition aborts after the fence and before the quit: delete what was
/// prepared, release the fence, and say so (`session.upgrade.aborted`).
pub(super) fn abort_after_fence(
    runner: &mut UpgradeRunner,
    context: Option<&crate::runner_handover::HandoverContext>,
    reason: &'static str,
    detail: &str,
) -> crate::runner_upgrade::Effects {
    if let Some(context) = context {
        context.discard_transition();
    }
    runner.abort_fenced(
        reason,
        detail,
        u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0),
    )
}

/// The clear of the input line failed (or could not start): put back what it
/// touched as far as the line allows, keep what cannot be put back, and abort
/// the transition. With no key typed the reason is `draft-unreadable` (the
/// line was not cleared blind); after the keys it is `composer-not-cleared`.
/// `write` types bytes at the agent.
pub(super) fn abort_failed_clear(
    runner: &mut UpgradeRunner,
    context: Option<&crate::runner_handover::HandoverContext>,
    clear: &crate::runner_handover::ComposerClear,
    reading: &ah_agent_activity::Draft,
    why: &str,
    write: impl FnOnce(&[u8]) -> bool,
) -> crate::runner_upgrade::Effects {
    let reason = if clear.keys_written() {
        crate::runner_upgrade::ABORT_COMPOSER_NOT_CLEARED
    } else {
        crate::runner_upgrade::ABORT_DRAFT_UNREADABLE
    };
    let fate = crate::runner_handover::settle_cleared_draft(clear, reading, write);
    match (fate, context, clear.cleared_text()) {
        (crate::runner_handover::DraftFate::Kept, Some(context), Some(text)) => {
            context.discard_transition_keeping_draft(text);
            runner.abort_fenced(
                reason,
                &format!("{why}; the unsent input could not be put back and is kept in a file"),
                u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0),
            )
        }
        _ => abort_after_fence(runner, context, reason, why),
    }
}

/// A request to end the session reached the native runner (a Stop, a
/// termination signal, the viewer closing the session): a hand-over that was
/// under way is cancelled, so the agent's exit is the session's end and no new
/// runner is started (`specs/Live-Upgrades.md` § Stop and resume, step 3).
pub(super) fn native_cancel_handover(
    context: Option<&crate::runner_handover::HandoverContext>,
    pending: &mut Option<NativePendingStop>,
    stop: &mut Option<crate::runner_handover::StopPlan>,
    quit_deadline: &mut Option<tokio::time::Instant>,
) {
    if pending.is_none() && stop.is_none() {
        return;
    }
    info!("a request to end the session cancels the hand-over of the upgrade");
    *pending = None;
    *stop = None;
    *quit_deadline = None;
    if let Some(context) = context {
        context.discard_transition();
    }
}

/// The native recorder's stop step, at the fence and after it: write the
/// hand-off, empty the agent's input line (so the quit is not typed after text
/// and submitted with it), type the agent's quit into its terminal and start
/// the count to the tree's retirement
/// ([`crate::runner_handover::QUIT_WAIT`]). Nothing happens until the runner's
/// fence stands; called again at each look until the input line is empty. A
/// failure on the way aborts the transition and returns what to record and
/// tell the daemon.
pub(super) fn native_stop_step(
    runner: Option<&mut UpgradeRunner>,
    context: Option<&crate::runner_handover::HandoverContext>,
    declaration: Option<&'static ah_agent_activity::LiveUpgradeDeclaration>,
    session: &mut RecordingSession,
    pending: &mut Option<NativePendingStop>,
    stop: &mut Option<crate::runner_handover::StopPlan>,
    quit_deadline: &mut Option<tokio::time::Instant>,
) -> Option<crate::runner_upgrade::Effects> {
    let runner = runner?;
    if pending.is_none() && stop.is_none() {
        let fenced = runner.take_fenced()?;
        let Some(context) = context else {
            error!("the runner is fenced and has no way to hand the session over");
            return Some(abort_after_fence(
                runner,
                None,
                crate::runner_upgrade::ABORT_RESUME_UNSUPPORTED,
                "no hand-over context",
            ));
        };
        match context.plan_stop(&fenced) {
            Ok(plan) => {
                info!(
                    session_id = %context.session_id,
                    handoff = %plan.handoff_file.display(),
                    "stopping the agent for the hand-over"
                );
                *pending = Some(NativePendingStop {
                    clear: crate::runner_handover::ComposerClear::new(&plan.clear_input),
                    plan,
                });
            }
            Err(error) => {
                error!(%error, "the runner is fenced but cannot stop its agent for the hand-over");
                return Some(abort_after_fence(
                    runner,
                    Some(context),
                    error.abort_reason(),
                    &error.to_string(),
                ));
            }
        }
    }
    let waiting = pending.as_mut()?;
    let reading = composer_reading(declaration, Some(&session.visible_text()));
    match waiting.clear.step(std::time::Instant::now(), &reading) {
        crate::runner_handover::ClearStep::Wait => None,
        crate::runner_handover::ClearStep::Write(keys) => {
            if let Err(error) = session.write_input(&keys) {
                let effects = abort_after_fence(
                    runner,
                    context,
                    crate::runner_upgrade::ABORT_COMPOSER_NOT_CLEARED,
                    &format!(
                        "the keystrokes that empty the input line could not be typed: {error}"
                    ),
                );
                *pending = None;
                return Some(effects);
            }
            None
        }
        crate::runner_handover::ClearStep::Failed(why) => {
            let clear = pending.take()?.clear;
            Some(abort_failed_clear(
                runner,
                context,
                &clear,
                &reading,
                &why,
                |bytes| session.write_input(bytes).is_ok(),
            ))
        }
        crate::runner_handover::ClearStep::Cleared => {
            let plan = pending.take()?.plan;
            // The agent's exit from here is the hand-over, not the session's.
            *quit_deadline = Some(tokio::time::Instant::now() + crate::runner_handover::QUIT_WAIT);
            if let Err(error) = session.write_input(&plan.quit) {
                error!(%error, "the quit could not be typed; the tree is retired when the time is up");
                *quit_deadline = Some(tokio::time::Instant::now());
            }
            *stop = Some(plan);
            None
        }
    }
}

/// The stop step of the headless old runner, at the fence: write the hand-off,
/// empty the agent's input line, arm the hand-over, type the agent's quit, and
/// start the timer that retires the tree when the agent does not obey
/// ([`crate::runner_handover::QUIT_WAIT`]). `None` when the stop is under
/// way; the effects of the abort when it could not be started, after which the
/// session goes on and a later request may run.
pub(super) async fn begin_stop(
    driver: &mut PassthroughUpgradeDriver,
    fenced: &crate::runner_upgrade::FencedUpgrade,
) -> Option<crate::runner_upgrade::Effects> {
    let Some(parts) = driver.handover.as_ref() else {
        error!("the runner is fenced and has no way to hand the session over");
        return Some(abort_after_fence(
            &mut driver.runner,
            None,
            crate::runner_upgrade::ABORT_RESUME_UNSUPPORTED,
            "no hand-over context",
        ));
    };
    let plan = match parts.context.plan_stop(fenced) {
        Ok(plan) => plan,
        Err(error) => {
            error!(%error, "the runner is fenced but cannot stop its agent for the hand-over");
            return Some(abort_after_fence(
                &mut driver.runner,
                Some(&parts.context),
                error.abort_reason(),
                &error.to_string(),
            ));
        }
    };
    info!(
        session_id = %parts.context.session_id,
        handoff = %plan.handoff_file.display(),
        late_input = parts.gate.late_writes(),
        "stopping the agent for the hand-over"
    );
    // The quit is typed on an emptied input line, or not at all.
    let mut clear = crate::runner_handover::ComposerClear::new(&plan.clear_input);
    let not_cleared = loop {
        let screen = driver.followers.as_ref().map(|feed| feed.screen_text());
        let reading = composer_reading(driver.declaration, screen.as_deref());
        if driver.stop.load(std::sync::atomic::Ordering::SeqCst) {
            break Some(("the session is ending".to_string(), reading));
        }
        match clear.step(std::time::Instant::now(), &reading) {
            crate::runner_handover::ClearStep::Cleared => break None,
            crate::runner_handover::ClearStep::Failed(why) => break Some((why, reading)),
            crate::runner_handover::ClearStep::Wait => {}
            crate::runner_handover::ClearStep::Write(keys) => {
                if parts.input.send(keys).is_err() {
                    break Some(("the agent's terminal takes no input".to_string(), reading));
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    if let Some((why, reading)) = not_cleared {
        let input = parts.input.clone();
        return Some(abort_failed_clear(
            &mut driver.runner,
            Some(&parts.context),
            &clear,
            &reading,
            &why,
            move |bytes| input.send(bytes.to_vec()).is_ok(),
        ));
    }
    let shutdown = parts.shutdown.clone();
    let timer = tokio::spawn(async move {
        tokio::time::sleep(crate::runner_handover::QUIT_WAIT).await;
        warn!("the agent did not quit in time; retiring its tree");
        shutdown.retire_for_handover();
    });
    // The plan is in place before the quit is typed: the end of the run reads
    // it, and the agent may end at once.
    let quit = plan.quit.clone();
    *parts.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some(StopState { plan, timer });
    // The agent's exit from here is the hand-over, not the session's.
    parts.signal.arm();
    if parts.input.send(quit).is_err() {
        error!("the agent's terminal takes no input; the tree is retired instead");
        parts.shutdown.retire_for_handover();
    }
    None
}

/// Record, show and send what one step of the headless upgrade task came to.
pub(super) async fn apply_headless_effects(
    driver: &PassthroughUpgradeDriver,
    effects: crate::runner_upgrade::Effects,
) {
    for event in effects.events {
        if let Err(error) = forward_passthrough_session_event(
            &driver.feed,
            driver.events.as_ref(),
            event,
            EVENT_TAG_SESSION_INFO,
        )
        .await
        {
            warn!(%error, "Failed to record an upgrade event");
        }
    }
    if let (Some(frame), Some(feed)) = (effects.followers, driver.followers.as_ref()) {
        feed.broadcast(&frame);
    }
    for frame in effects.daemon {
        let _ = driver.daemon_frames.send(frame);
    }
}

/// Drive the upgrade preparation of a headless recording until its session
/// ends. The headless recorder keeps no screen look of its own, so while a
/// request is waiting for its checkpoint (or a resume for its confirmation)
/// this task reads the screen the session socket models into the activity
/// record, once a second, as the foreground recorder's `checkpoint_look` does
/// between turns.
pub(super) async fn run_passthrough_upgrade_driver(mut driver: PassthroughUpgradeDriver) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let effects = tokio::select! {
            _ = tick.tick() => {
                if driver.stop.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                passthrough_upgrade_look(&mut driver)
            }
            request = driver.requests.recv() => match request {
                Some(request) => driver.runner.request(&request),
                None => return,
            },
            effects = driver.runner.completed() => effects,
        };
        apply_headless_effects(&driver, effects).await;
        // The fence stands: stop the agent. When that starts, this task has
        // nothing more to do; when it cannot, the transition is aborted and
        // the task waits for the next request.
        if let Some(fenced) = driver.runner.take_fenced() {
            match begin_stop(&mut driver, &fenced).await {
                None => return,
                Some(aborted) => apply_headless_effects(&driver, aborted).await,
            }
        }
    }
}

/// Start the new runner of a hand-over: `ah agent record --adopt <file>`
/// from `argv`, detached into a process group of its own (`setsid`) with its
/// log in the run directory (`specs/Live-Upgrades.md` § Who starts the
/// runner).
pub(super) fn spawn_successor(
    context: &crate::runner_handover::HandoverContext,
    argv: Vec<std::ffi::OsString>,
) -> Result<ah_server::spawn::DetachedChild> {
    let log = context.manifest_dir().join(format!(
        "{}.runner.log",
        ah_core::task_manager_wire::runner_manifest_file_name(&context.session_id)
            .trim_end_matches(".json")
    ));
    ah_server::spawn::spawn_detached_with_output(
        argv,
        Vec::new(),
        ah_server::spawn::DetachedOutput::SharedFile(log),
    )
}

/// How the new runner's start came out.
pub(super) enum SuccessorOutcome {
    /// It confirmed the resume: this runner is done.
    Resumed,
    /// It did not, or could not be started: why.
    Failed(crate::runner_handover::HandoverFailure),
}

/// The old runner's steps 4 to 6 once the agent has ended and the recording
/// and the session socket are released: write the final manifest, start the
/// new runner, wait for it to say `resumed` (the deadline is
/// [`crate::runner_handover::RESUME_DEADLINE`]) and delete what only a failed
/// hand-over needs. At the deadline the new runner is stopped first, so no two
/// runners hold the session; rolling back is § Failure and rollback's.
pub(super) async fn run_successor(
    context: &crate::runner_handover::HandoverContext,
    plan: &crate::runner_handover::StopPlan,
    last_emitted: Option<u64>,
    leftovers: &[PathBuf],
) -> SuccessorOutcome {
    use crate::runner_handover::{HandoverFailure, ResumeWait};
    let mut child = None;
    let successor = context.finish_with(plan, last_emitted, |argv| {
        let started = spawn_successor(context, argv).map_err(std::io::Error::other)?;
        let pid = started.id();
        child = Some(started);
        Ok(pid)
    });
    let successor = match successor {
        Ok(successor) => successor,
        Err(error) => {
            return SuccessorOutcome::Failed(HandoverFailure::SpawnFailed(error.to_string()));
        }
    };
    info!(
        pid = successor.pid,
        "the new runner is started; waiting for it to confirm the resume"
    );
    let expected = crate::runner_handover::ExpectedSuccessor {
        session_id: context.session_id.clone(),
        generation: context.generation + 1,
        pid: successor.pid,
    };
    let running = |child: &mut Option<ah_server::spawn::DetachedChild>| {
        child.as_mut().is_some_and(|child| matches!(child.try_wait(), Ok(None)))
    };
    let waited = crate::runner_handover::wait_resumed(
        &successor.manifest,
        &expected,
        crate::runner_handover::RESUME_DEADLINE,
        Duration::from_millis(200),
        || running(&mut child),
    )
    .await;
    match waited {
        ResumeWait::Resumed => {
            context.cleanup_after_resume(plan, leftovers);
            info!("the new runner confirmed the resume; this runner is done");
            SuccessorOutcome::Resumed
        }
        ResumeWait::Deadline => {
            warn!(
                pid = successor.pid,
                "the new runner did not confirm the resume in time; stopping it"
            );
            crate::runner_handover::stop_successor(
                successor.pid,
                crate::runner_handover::SUCCESSOR_STOP_GRACE,
                || !running(&mut child),
            )
            .await;
            SuccessorOutcome::Failed(HandoverFailure::ResumeNotConfirmed)
        }
        ResumeWait::SuccessorExited => {
            // The new runner started an agent in its process group of its
            // own, which outlives it and holds the conversation.
            crate::runner_handover::stop_successor(
                successor.pid,
                crate::runner_handover::SUCCESSOR_STOP_GRACE,
                || !running(&mut child),
            )
            .await;
            SuccessorOutcome::Failed(HandoverFailure::SuccessorExited)
        }
    }
}

/// The failure of a hand-over: the old runner reports and ends `EX_TEMPFAIL`.
/// TODO(LU-M6 slice 3): the rollback of `specs/Live-Upgrades.md` § Failure and
/// rollback starts here; until it is built the old runner keeps its files.
pub(super) fn handover_failure(failure: &crate::runner_handover::HandoverFailure) -> anyhow::Error {
    let reason = failure.detail();
    error!(code = failure.code(), %reason, "the hand-over did not complete");
    crate::runner_handover::RunnerExit {
        code: crate::runner_handover::EX_TEMPFAIL,
        reason,
    }
    .into()
}

/// The native old runner's end of a hand-over, once the new runner's outcome is
/// known: the daemon connection it kept is closed, after the failure was sent
/// on it when the hand-over failed (`session.upgrade.failed { reason }`).
pub(super) async fn conclude_native_handover(
    held_daemon_client: Option<DaemonEventForwarder>,
    outcome: SuccessorOutcome,
) -> Result<()> {
    match outcome {
        SuccessorOutcome::Resumed => {
            if let Some(client) = held_daemon_client {
                let _ = client.close().await;
            }
            Ok(())
        }
        SuccessorOutcome::Failed(failure) => {
            if let Some(mut client) = held_daemon_client {
                client.send(
                    failure
                        .event(u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0)),
                );
                let _ = client.close().await;
            }
            Err(handover_failure(&failure))
        }
    }
}

/// The headless old runner's end of a hand-over.
pub(super) async fn complete_handover(
    context: Option<crate::runner_handover::HandoverContext>,
    slot: std::sync::Arc<std::sync::Mutex<Option<StopState>>>,
    forwarder: Option<PassthroughSessionEventForwarder>,
    runner_files: Option<&mut RunnerFilesGuard>,
) -> Result<()> {
    // The successor reads these files, and the daemon's recovery reads them if
    // this runner dies: they stay, but for the ones the successor does not
    // read, which this runner deletes once the successor is confirmed.
    let leftovers = runner_files.map(RunnerFilesGuard::hand_over).unwrap_or_default();
    let state = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    let (Some(context), Some(state)) = (context, state) else {
        anyhow::bail!("the agent ended as a hand-over, but none was planned");
    };
    state.timer.abort();
    if let Some(forwarder) = &forwarder {
        forwarder.drain().await;
    }
    let last_emitted =
        forwarder.as_ref().map(PassthroughSessionEventForwarder::last_emitted_frame_seq);
    match run_successor(&context, &state.plan, last_emitted, &leftovers).await {
        SuccessorOutcome::Resumed => {
            if let Some(forwarder) = forwarder {
                forwarder.finish().await;
            }
            Ok(())
        }
        SuccessorOutcome::Failed(failure) => {
            if let Some(forwarder) = forwarder {
                forwarder
                    .send(
                        failure.event(
                            u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0),
                        ),
                        "upgrade failed event",
                    )
                    .await;
                forwarder.finish().await;
            }
            Err(handover_failure(&failure))
        }
    }
}
