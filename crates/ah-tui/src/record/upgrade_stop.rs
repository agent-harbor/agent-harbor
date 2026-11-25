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
    /// Set when this runner is the rollback of a failed upgrade: the failure's
    /// code. The confirmed resume is then reported as
    /// `session.upgrade.rolled_back`, not `session.upgrade.completed`
    /// (`specs/Live-Upgrades.md` § Failure and rollback, "Confirm").
    pub(super) rollback_reason: Option<String>,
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
    screen: &ah_recorder::screen_snapshot::ScreenText,
    declaration: Option<&ah_agent_activity::LiveUpgradeDeclaration>,
    question_on_screen: bool,
) {
    let (idle_prompt, frame) = declaration
        .map_or(("", ah_agent_activity::PromptFrame::Bare), |d| {
            (d.idle_prompt, d.prompt_frame)
        });
    let ui =
        ah_agent_activity::classify_screen(&screen.plain, idle_prompt, frame, question_on_screen);
    let idle = ui == ah_agent_activity::Ui::IdlePrompt;
    tracker.apply(ah_agent_activity::Signal::Screen(ui));
    if let (true, Some(_)) = (idle, declaration) {
        tracker.apply(ah_agent_activity::Signal::Draft(composer_reading(
            declaration,
            Some(screen),
        )));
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
    let screen = driver.followers.as_ref().map(|feed| feed.screen_texts());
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
            // From here the agent's exit is the session's again.
            if let Some(handover) = &driver.handover {
                handover.signal.confirm();
            }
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
    // A rollback is no adoption: the daemon reads `completed` as the adoption
    // of the new runner, so the rollback runner says `rolled_back` instead.
    if let Some(reason) = &watch.rollback_reason {
        return vec![SessionEvent::session_activity_observation(
            crate::runner_upgrade::UPGRADE_ROLLED_BACK_EVENT,
            serde_json::json!({ "reason": reason }).to_string(),
            now_ms,
        )];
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

/// Listen for the old runner's request to stand down, which only a runner that
/// adopted a session reads, and only until its resume is confirmed
/// (`specs/Live-Upgrades.md` § Failure and rollback, "Stand down"): `SIGUSR1`
/// retires the agent's tree as part of a hand-over, so the session's end is
/// reported to no one, and the old runner takes the session back. Once the
/// resume is confirmed the request is ignored.
#[cfg(unix)]
pub(super) fn spawn_stand_down_listener(
    signal: std::sync::Arc<ah_recorder::handover::HandoverSignal>,
    shutdown: ah_recorder::passthrough_recorder::PassthroughRecorderShutdown,
) -> Result<()> {
    let mut usr1 = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1())
        .context("Failed to set up the stand-down (SIGUSR1) handler")?;
    tokio::spawn(async move {
        while usr1.recv().await.is_some() {
            if signal.is_unconfirmed() {
                info!("asked to stand down before the resume was confirmed; retiring the agent");
                shutdown.retire_for_handover();
            } else {
                debug!("a request to stand down arrived after the resume was confirmed; ignored");
            }
        }
    });
    Ok(())
}

/// The input line of the agent as the declaration reads it from `screen`; a
/// recorder with no declaration or no screen reads it as unreadable. The
/// screen's dim-blanked text goes with the plain one, so a dim suggestion in an
/// empty composer (Claude Code) is not read as a draft at the checkpoint, nor
/// as text left on the line after it is cleared for the quit
/// (`ah_agent_activity::read_draft_undimmed`).
pub(super) fn composer_reading(
    declaration: Option<&ah_agent_activity::LiveUpgradeDeclaration>,
    screen: Option<&ah_recorder::screen_snapshot::ScreenText>,
) -> ah_agent_activity::Draft {
    match (declaration, screen) {
        (Some(declaration), Some(screen)) => {
            let rows: Vec<&str> = screen.plain.lines().collect();
            let undimmed: Vec<&str> = screen.undimmed.lines().collect();
            ah_agent_activity::read_draft_undimmed(declaration, &rows, &undimmed)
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
    stand_down_cancelled: &mut bool,
) {
    // A runner that has not confirmed its resume ends the session normally too:
    // its agent's exit is no longer a stand-down.
    *stand_down_cancelled = true;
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
    let reading = composer_reading(declaration, Some(&session.visible_texts()));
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
        let screen = driver.followers.as_ref().map(|feed| feed.screen_texts());
        let reading = composer_reading(driver.declaration, screen.as_ref());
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

/// A runner this one started: the new runner of a hand-over, or a rollback
/// runner.
pub(super) enum StartedRunner {
    /// A `setsid` child of this runner.
    Child(ah_server::spawn::DetachedChild),
    /// A transient user service of its own, whose main process is the user
    /// manager's child: known by its unit and its main process's start time,
    /// since the manager reaps that process at once and its pid can be reused.
    Unit(crate::runner_handover::UnitSuccessor),
}

impl StartedRunner {
    fn pid(&self) -> u32 {
        match self {
            Self::Child(child) => child.id(),
            Self::Unit(unit) => unit.pid,
        }
    }

    /// Whether it is still running.
    fn running(&mut self) -> bool {
        match self {
            Self::Child(child) => matches!(child.try_wait(), Ok(None)),
            Self::Unit(unit) => unit.running(),
        }
    }

    /// What a stop of it signals: its group, or its unit.
    fn target(&self) -> crate::runner_handover::SuccessorTarget {
        match self {
            Self::Child(child) => crate::runner_handover::SuccessorTarget::Group(child.id()),
            Self::Unit(unit) => crate::runner_handover::SuccessorTarget::Unit(unit.clone()),
        }
    }

    /// Its tree, as the stop paths keep it.
    fn tree(&self) -> crate::runner_handover::SuccessorTree {
        match self {
            Self::Child(child) => crate::runner_handover::SuccessorTree::new(child.id()),
            Self::Unit(unit) => crate::runner_handover::SuccessorTree::for_unit(unit),
        }
    }
}

/// Start the runner of `generation` that takes the session over (the new
/// runner of a hand-over, or a rollback runner): `ah agent record --adopt
/// <file>` from `argv`, with its log in the run directory, in the parenting
/// model of `specs/Live-Upgrades.md` § Who starts the runner (§ Stop and
/// resume, step 4).
///
/// A runner hosted as its own transient user service starts it as a unit of
/// its own, `ah-runner-<session id>-<generation>` (rule 1 there). A child of
/// this runner would be in this runner's unit, and the user manager stops
/// everything in a unit when its main process exits, which this runner does
/// once the new one has resumed. Any other runner detaches it into a process
/// group of its own (`setsid`).
pub(super) fn spawn_successor(
    context: &crate::runner_handover::HandoverContext,
    generation: u64,
    argv: Vec<std::ffi::OsString>,
) -> Result<StartedRunner> {
    use anyhow::Context as _;
    let log = context.manifest_dir().join(format!(
        "{}.runner.log",
        ah_core::task_manager_wire::runner_manifest_file_name(&context.session_id)
            .trim_end_matches(".json")
    ));
    if super::runner_is_unit_hosted() {
        let unit = crate::runner_handover::successor_unit_name(&context.session_id, generation);
        let working_dir = std::env::current_dir()
            .context("could not read the directory the new runner starts in")?;
        let env_file = context.manifest_dir().join(format!("{unit}.env"));
        let pid = ah_server::spawn::spawn_in_user_unit(&ah_server::spawn::UserUnitSpawn {
            unit: &unit,
            args: argv,
            log: &log,
            working_dir: &working_dir,
            env_file: &env_file,
            environment: ah_server::spawn::UnitEnvironment::Inherited(&[]),
            properties: &[],
        })?;
        // A main process that is gone already, or is not in the unit, is not a
        // runner this one can wait for: the unit is stopped, so no runner is
        // left holding the session while a rollback starts another.
        return match crate::runner_handover::UnitSuccessor::observe(&unit, pid) {
            Some(started) => Ok(StartedRunner::Unit(started)),
            None => {
                ah_server::spawn::stop_user_unit(&unit);
                Err(anyhow::anyhow!(
                    "the new runner's unit `{unit}` has no running main process; its output is in {}",
                    log.display()
                ))
            }
        };
    }
    ah_server::spawn::spawn_detached_with_output(
        argv,
        Vec::new(),
        ah_server::spawn::DetachedOutput::SharedFile(log),
    )
    .map(StartedRunner::Child)
}

/// How the new runner's start came out.
pub(super) enum SuccessorOutcome {
    /// It confirmed the resume: this runner is done.
    Resumed,
    /// It did not, or could not be started: why, and the processes of its tree
    /// that are still there (an agent that could not be killed).
    Failed(crate::runner_handover::HandoverFailure, Vec<u32>),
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
        let started = spawn_successor(context, context.generation + 1, argv)
            .map_err(std::io::Error::other)?;
        let pid = started.pid();
        child = Some(started);
        Ok(pid)
    });
    let successor = match successor {
        Ok(successor) => successor,
        Err(error) => {
            return SuccessorOutcome::Failed(
                HandoverFailure::SpawnFailed(error.to_string()),
                Vec::new(),
            );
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
    let running =
        |child: &mut Option<StartedRunner>| child.as_mut().is_some_and(StartedRunner::running);
    // What descends from the new runner, kept while it is waited on: its agent
    // is in a session of its own, not in the runner's process group.
    let mut tree = child.as_ref().map_or_else(
        || crate::runner_handover::SuccessorTree::new(successor.pid),
        StartedRunner::tree,
    );
    let target = child.as_ref().map_or(
        crate::runner_handover::SuccessorTarget::Group(successor.pid),
        StartedRunner::target,
    );
    let waited = crate::runner_handover::wait_resumed(
        &successor.manifest,
        &expected,
        crate::runner_handover::RESUME_DEADLINE,
        Duration::from_millis(200),
        || {
            tree.tick();
            running(&mut child)
        },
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
                "the new runner did not confirm the resume in time; asking it to stand down"
            );
            let ended = crate::runner_handover::stand_down_successor_target(
                &target,
                crate::runner_handover::STAND_DOWN_GRACE,
                || !running(&mut child),
                || crate::runner_handover::successor_has_resumed(&successor.manifest, &expected),
                &mut tree,
            )
            .await;
            match ended {
                // It confirmed during the grace: nothing was killed.
                crate::runner_handover::StopEnd::Resumed => {
                    context.cleanup_after_resume(plan, leftovers);
                    info!(
                        "the new runner confirmed the resume during the stand-down; this runner is done"
                    );
                    SuccessorOutcome::Resumed
                }
                crate::runner_handover::StopEnd::Gone => {
                    SuccessorOutcome::Failed(HandoverFailure::ResumeNotConfirmed, Vec::new())
                }
                crate::runner_handover::StopEnd::Survivors(left) => {
                    SuccessorOutcome::Failed(HandoverFailure::ResumeNotConfirmed, left)
                }
            }
        }
        ResumeWait::SuccessorExited => {
            // The new runner started an agent in a session of its own, which
            // outlives it and holds the conversation.
            let left = match crate::runner_handover::stop_successor_target(
                &target,
                crate::runner_handover::SUCCESSOR_STOP_GRACE,
                || !running(&mut child),
                &mut tree,
            )
            .await
            {
                crate::runner_handover::StopEnd::Survivors(left) => left,
                _ => Vec::new(),
            };
            SuccessorOutcome::Failed(HandoverFailure::SuccessorExited, left)
        }
    }
}

/// The old runner's uplink to the daemon and the recording's event feed, in
/// whichever recorder it is, for the events it sends after the hand-over
/// failed.
pub(super) enum Uplink {
    /// The headless recorder's event forwarder.
    Headless(Option<PassthroughSessionEventForwarder>),
    /// The native recorder's daemon client, kept across the hand-over.
    Native(Option<DaemonEventForwarder>),
}

impl Uplink {
    async fn send(&mut self, event: SessionEvent, description: &str) {
        match self {
            Self::Headless(Some(forwarder)) => forwarder.send(event, description).await,
            Self::Native(Some(client)) => client.send(event),
            _ => {}
        }
    }

    /// Wait for what was sent to reach the daemon, then say the highest frame
    /// sequence this runner has used.
    async fn settle(&mut self) -> Option<u64> {
        match self {
            Self::Headless(Some(forwarder)) => {
                forwarder.drain().await;
                Some(forwarder.last_emitted_frame_seq())
            }
            Self::Native(Some(client)) => {
                client.drain().await;
                Some(client.emitted_counter().load(std::sync::atomic::Ordering::SeqCst))
            }
            _ => None,
        }
    }

    async fn close(self) {
        match self {
            Self::Headless(Some(forwarder)) => forwarder.finish().await,
            Self::Native(Some(client)) => {
                let _ = client.close().await;
            }
            _ => {}
        }
    }
}

/// The rollback of a failed hand-over (`specs/Live-Upgrades.md` § Failure and
/// rollback): restore the native session files, start the previous build's
/// runner with the previous agent executable as generation `+2`, and wait for
/// it to confirm the resume, as the wait for the new runner did. `own_last` is
/// the highest frame sequence this runner used, `failure` what failed.
pub(super) async fn roll_back(
    context: &crate::runner_handover::HandoverContext,
    plan: &crate::runner_handover::StopPlan,
    failure: &crate::runner_handover::HandoverFailure,
    own_last: Option<u64>,
    leftovers: &[PathBuf],
) -> Result<(), crate::runner_handover::RollbackFailure> {
    use crate::runner_handover::{HandoverFailure, ResumeWait, RollbackFailure};
    let successor_started = !matches!(failure, HandoverFailure::SpawnFailed(_));
    let continue_after = context.rollback_continue_after(own_last, successor_started);
    let rollback = context.plan_rollback(plan, failure, continue_after)?;
    let mut child = None;
    let started = context.start_rollback(&rollback, |argv| {
        let spawned =
            spawn_successor(context, rollback.generation, argv).map_err(std::io::Error::other)?;
        let pid = spawned.pid();
        child = Some(spawned);
        Ok(pid)
    })?;
    info!(
        pid = started.pid,
        generation = rollback.generation,
        "the rollback runner is started; waiting for it to confirm the resume"
    );
    let expected = crate::runner_handover::ExpectedSuccessor {
        session_id: context.session_id.clone(),
        generation: rollback.generation,
        pid: started.pid,
    };
    let running =
        |child: &mut Option<StartedRunner>| child.as_mut().is_some_and(StartedRunner::running);
    let mut tree = child.as_ref().map_or_else(
        || crate::runner_handover::SuccessorTree::new(started.pid),
        StartedRunner::tree,
    );
    let target = child.as_ref().map_or(
        crate::runner_handover::SuccessorTarget::Group(started.pid),
        StartedRunner::target,
    );
    let waited = crate::runner_handover::wait_resumed(
        &started.manifest,
        &expected,
        crate::runner_handover::RESUME_DEADLINE,
        Duration::from_millis(200),
        || {
            tree.tick();
            running(&mut child)
        },
    )
    .await;
    match waited {
        ResumeWait::Resumed => {
            context.cleanup_after_rollback(plan, leftovers);
            Ok(())
        }
        ResumeWait::Deadline => {
            match crate::runner_handover::stand_down_successor_target(
                &target,
                crate::runner_handover::STAND_DOWN_GRACE,
                || !running(&mut child),
                || crate::runner_handover::successor_has_resumed(&started.manifest, &expected),
                &mut tree,
            )
            .await
            {
                // It confirmed during the grace: the rollback succeeded.
                crate::runner_handover::StopEnd::Resumed => {
                    context.cleanup_after_rollback(plan, leftovers);
                    Ok(())
                }
                _ => Err(RollbackFailure::NotConfirmed),
            }
        }
        ResumeWait::SuccessorExited => {
            crate::runner_handover::stop_successor_target(
                &target,
                crate::runner_handover::SUCCESSOR_STOP_GRACE,
                || !running(&mut child),
                &mut tree,
            )
            .await;
            Err(RollbackFailure::Exited)
        }
    }
}

/// `session.upgrade.rollback_failed { reason, resume_command }`.
fn rollback_failed_event(
    why: &crate::runner_handover::RollbackFailure,
    resume_command: &str,
    now_ms: u64,
) -> SessionEvent {
    SessionEvent::session_activity_observation(
        crate::runner_upgrade::UPGRADE_ROLLBACK_FAILED_EVENT,
        serde_json::json!({ "reason": why.code(), "resume_command": resume_command }).to_string(),
        now_ms,
    )
}

/// The old runner's end of a hand-over that failed: it records the failure
/// (`session.upgrade.failed`), takes the session back ([`roll_back`]) and, when
/// that fails too, records why and ends the session `interrupted` with the
/// command that resumes the agent's own session by hand. The runner's own end
/// is the failure of the hand-over, as before the rollback existed
/// (`EX_TEMPFAIL`).
///
/// `terminal` is the slot the launch hosting this recorder settles from: a
/// rollback that a runner confirmed leaves the session running, so the launch
/// settles nothing ([`super::RecorderTerminalStatus::mark_handed_over`]); one
/// that failed ends the session `interrupted`, which the launch keeps.
pub(super) async fn conclude_failed_handover(
    context: &crate::runner_handover::HandoverContext,
    plan: &crate::runner_handover::StopPlan,
    failure: &crate::runner_handover::HandoverFailure,
    survivors: &[u32],
    leftovers: &[PathBuf],
    mut uplink: Uplink,
    terminal: Option<&super::RecorderTerminalStatus>,
) -> anyhow::Error {
    let now = || u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
    uplink.send(failure.event(now()), "upgrade failed event").await;
    let own_last = uplink.settle().await;
    // An agent of the failed new runner that could not be killed still holds the
    // conversation: the files are not restored under it and no second agent is
    // started.
    let rolled_back = if survivors.is_empty() {
        roll_back(context, plan, failure, own_last, leftovers).await
    } else {
        Err(crate::runner_handover::RollbackFailure::NewAgentStillRunning(format!("{survivors:?}")))
    };
    match rolled_back {
        Ok(()) => {
            if let Some(terminal) = terminal {
                terminal.mark_handed_over();
            }
            info!(
                code = failure.code(),
                "the upgrade was rolled back: the session runs on the version it left"
            );
        }
        Err(why) => {
            if let Some(terminal) = terminal {
                terminal.record(ah_rest_api_contract::SessionStatus::Interrupted);
            }
            let resume_command = crate::runner_handover::native_resume_command(
                &context.software,
                &plan.native_session_id,
            );
            error!(
                reason = why.code(),
                detail = %why.detail(),
                %resume_command,
                "the rollback failed too: the session ends interrupted; resume it by hand with the resume command"
            );
            uplink
                .send(
                    rollback_failed_event(&why, &resume_command, now()),
                    "rollback failed event",
                )
                .await;
            uplink
                .send(
                    SessionEvent::status(ah_rest_api_contract::SessionStatus::Interrupted, now()),
                    "interrupted status",
                )
                .await;
        }
    }
    uplink.close().await;
    handover_failure(failure)
}

/// The failure of a hand-over: the old runner reports and ends `EX_TEMPFAIL`.
/// (Whether a rolled-back upgrade should end 75 or 0 is the operator's choice,
/// not made here: the status is what it was before the rollback existed.)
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
/// on it when the hand-over failed (`session.upgrade.failed { reason }`) and
/// the session was taken back, or ended `interrupted`.
pub(super) async fn conclude_native_handover(
    context: &crate::runner_handover::HandoverContext,
    plan: &crate::runner_handover::StopPlan,
    leftovers: &[PathBuf],
    held_daemon_client: Option<DaemonEventForwarder>,
    outcome: SuccessorOutcome,
    terminal: Option<&super::RecorderTerminalStatus>,
) -> Result<()> {
    match outcome {
        SuccessorOutcome::Resumed => {
            if let Some(terminal) = terminal {
                terminal.mark_handed_over();
            }
            if let Some(client) = held_daemon_client {
                let _ = client.close().await;
            }
            Ok(())
        }
        SuccessorOutcome::Failed(failure, survivors) => Err(conclude_failed_handover(
            context,
            plan,
            &failure,
            &survivors,
            leftovers,
            Uplink::Native(held_daemon_client),
            terminal,
        )
        .await),
    }
}

/// The headless old runner's end of a hand-over.
pub(super) async fn complete_handover(
    context: Option<crate::runner_handover::HandoverContext>,
    slot: std::sync::Arc<std::sync::Mutex<Option<StopState>>>,
    signal: Option<std::sync::Arc<ah_recorder::handover::HandoverSignal>>,
    forwarder: Option<PassthroughSessionEventForwarder>,
    runner_files: Option<&mut RunnerFilesGuard>,
    terminal: Option<&super::RecorderTerminalStatus>,
) -> Result<()> {
    // The successor reads these files, and the daemon's recovery reads them if
    // this runner dies: they stay, but for the ones the successor does not
    // read, which this runner deletes once the successor is confirmed.
    let leftovers = runner_files.map(RunnerFilesGuard::hand_over).unwrap_or_default();
    let state = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    let Some(context) = context else {
        anyhow::bail!("the agent ended as a hand-over, but none was planned");
    };
    let Some(state) = state else {
        // No stop of this runner's own was planned, and the agent ended with the
        // hand-over armed: this runner adopted a session and has not confirmed
        // its resume, so the end is a failed resume (the agent died, or the old
        // runner asked this one to stand down).
        if signal
            .as_deref()
            .is_some_and(ah_recorder::handover::HandoverSignal::is_unconfirmed)
        {
            // The session goes back to the old runner: nothing to settle.
            if let Some(terminal) = terminal {
                terminal.mark_handed_over();
            }
            return stand_down(&context, forwarder).await;
        }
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
            if let Some(terminal) = terminal {
                terminal.mark_handed_over();
            }
            if let Some(forwarder) = forwarder {
                forwarder.finish().await;
            }
            Ok(())
        }
        SuccessorOutcome::Failed(failure, survivors) => Err(conclude_failed_handover(
            &context,
            &state.plan,
            &failure,
            &survivors,
            &leftovers,
            Uplink::Headless(forwarder),
            terminal,
        )
        .await),
    }
}

/// A runner that adopted a session ends without confirming its resume
/// (`specs/Live-Upgrades.md` § Failure and rollback, "Stand down"): it tells no
/// follower and no daemon the session ended, writes its manifest `final` with
/// the last frame sequence it used, and leaves the session to the old runner,
/// which takes it back.
pub(super) async fn stand_down(
    context: &crate::runner_handover::HandoverContext,
    forwarder: Option<PassthroughSessionEventForwarder>,
) -> Result<()> {
    let last_emitted = match &forwarder {
        Some(forwarder) => {
            forwarder.drain().await;
            Some(forwarder.last_emitted_frame_seq())
        }
        None => None,
    };
    if let Some(forwarder) = forwarder {
        forwarder.finish().await;
    }
    context
        .finish_stand_down(last_emitted)
        .context("writing the final manifest of a runner that stands down")?;
    warn!(
        generation = context.generation,
        "stood down: the resume was not confirmed, so the previous runner takes the session back"
    );
    Ok(())
}

/// The draft as the recorders read it from the terminal model fed real terminal
/// bytes (`specs/Live-Upgrades.md` § Safe checkpoint, "Capture", and § Stop and
/// resume, the composer-clearing step; issue
/// `2026-11-10-a-dim-suggestion-in-claudes-empty-composer-reads-as-a-draft`).
/// The bytes are modelled on a dim (SGR 2) suggestion, not captured from a real
/// Claude Code, whose suggestion's appearance is not measured. No mock: the
/// screen is the `vt100` model the recorders keep, and the reading is the one
/// the checkpoint and the clearing step make.
#[cfg(test)]
mod composer_draft_tests {
    use super::composer_reading;
    use ah_agent_activity::{Draft, declaration_for};
    use ah_recorder::screen_snapshot::ScreenText;

    const RULE: &str = "────────────────────────────────────────";

    /// The screen after `bytes`, as the recorders' terminal model reads it.
    fn modelled(bytes: &str) -> ScreenText {
        let mut parser = vt100::Parser::new(8, 60, 0);
        parser.process(bytes.as_bytes());
        ScreenText::of(parser.screen())
    }

    /// Claude Code's composer between its two rules, with `input` drawn after
    /// the prompt glyph. The rules are drawn dim too, so the frame is shown to
    /// be read from the plain text, not the dim-blanked one.
    fn claude_composer(input: &str) -> ScreenText {
        modelled(&format!(
            "\x1b[2J\x1b[Hearlier output\r\n\x1b[2m{RULE}\x1b[0m\r\n❯ {input}\x1b[0m\r\n\
             \x1b[2m{RULE}\x1b[0m\r\n  ? for shortcuts"
        ))
    }

    fn claude_reading(screen: &ScreenText) -> Draft {
        composer_reading(declaration_for("claude-code"), Some(screen))
    }

    #[test]
    fn a_dim_suggestion_in_claudes_empty_composer_is_an_empty_draft() {
        let screen = claude_composer("\x1b[2mTry \"fix the flaky test\"\x1b[0m");
        // The model shows the suggestion as text, which the plain reading took
        // for a draft.
        assert!(
            screen.plain.contains("❯ Try \"fix the flaky test\""),
            "{}",
            screen.plain
        );
        assert_eq!(claude_reading(&screen), Draft::Empty);
    }

    #[test]
    fn typed_text_in_claudes_composer_is_a_text_draft() {
        let screen = claude_composer("fix the flaky test");
        assert_eq!(
            claude_reading(&screen),
            Draft::Text("fix the flaky test".into())
        );
    }

    #[test]
    fn typed_text_before_a_dim_suggestion_tail_is_the_draft_alone() {
        let screen = claude_composer("fix the\x1b[2m flaky test in the parser\x1b[22m");
        assert_eq!(claude_reading(&screen), Draft::Text("fix the".into()));
    }

    /// codex's declaration says nothing of dim text: its placeholder, drawn dim
    /// here, is still matched by `EmptyOnly`, and its typed text still reads
    /// as unreadable.
    #[test]
    fn codex_keeps_its_empty_only_draft_rule() {
        let codex = declaration_for("codex");
        let idle = modelled(
            "\x1b[2J\x1b[H› \x1b[2mAsk Codex to do anything\x1b[0m\r\n\r\n  mock-model default · /work",
        );
        assert_eq!(composer_reading(codex, Some(&idle)), Draft::Empty);
        let typed =
            modelled("\x1b[2J\x1b[H› fix the flaky test\r\n\r\n  mock-model default · /work");
        assert_eq!(composer_reading(codex, Some(&typed)), Draft::Unreadable);
    }
}
