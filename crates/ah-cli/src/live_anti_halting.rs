// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live Anti-Halting Monitor of a **recorded session**
//! (`specs/Agent-Anti-Halting.md`; Agent Notification Channel M10).
//!
//! `ah agent record` — run directly, by a direct launcher (`ah claude`, …) or
//! by the REST executor — hosts the session's command-trace bridge, and the
//! bridge runs one Anti-Halting Monitor per command the agent runs
//! (`ah_agents::command_trace_bridge::live_anti_halting`). What the recorder
//! cannot know, and this module resolves before it starts, is:
//!
//!   * **the configuration** — the `[anti_halting]` table of the merged
//!     configuration (`AntiHaltingSettings`, the spec's shape and defaults),
//!     with a relative evidence directory anchored at the session's working
//!     tree rather than at wherever the recorder process happens to run;
//!   * **whose queue** a conclusion goes to, and in which database and
//!     organization — resolved exactly as `ah agent notifications` and the M4 hook
//!     binding resolve them (`agent::monitor::session_database_path`,
//!     `agent::monitor::authenticated_org`), and published through the
//!     session-progress channel's class-1 producer
//!     (`session_progress::ProgressChannel::anti_halting_channel`). A stall in
//!     a command of the agent's **own** session is reported to that session;
//!   * **how a stall is delivered** (Agent Notification Channel M11) —
//!     `[anti_halting.process_timeouts]`, overridden by the
//!     `AH_ANTI_HALTING_PROCESS_TIMEOUTS_*` environment variables and by
//!     `ah agent record --process-timeouts-mode`, and, for `mode = "auto"`,
//!     what the capability record of the agent the session is recorded for
//!     (`--agent-software`) says about a foreground command. The record is
//!     looked up again per command for the agent and version the command
//!     itself reports (Claude Code's `AI_AGENT` tag), which names the running
//!     binary exactly; this is the answer for commands that report none.
//!
//! The monitor runs only for a session (there is no queue without one), and
//! `--no-monitoring` or `[anti_halting] enabled = false` disables it.

use std::path::{Path, PathBuf};

use ah_agents::LiveAntiHaltingSetup;
use ah_command_trace_server::anti_halting::{
    AntiHaltingSettings, ForegroundDeliveryCapability, ProcessTimeoutMode,
};
use ah_domain_types::AgentSoftware;
use tracing::{debug, info, warn};

use crate::session_progress::ProgressChannel;

/// The configuration table the monitor reads, as the spec names it.
pub const ANTI_HALTING_KEY: &str = "anti_halting";

/// The same table spelled the way the configuration's own keys usually are
/// (and the way the `AH_*` environment overlay produces them).
pub(crate) const ANTI_HALTING_KEBAB_KEY: &str = "anti-halting";

/// The environment variables that override `[anti_halting.process_timeouts]`
/// (`specs/Configuration.md` § "Mapping Rules": the dotted key, upper-cased,
/// `AH_`-prefixed), with the key each sets.
pub const PROCESS_TIMEOUT_ENV: &[(&str, &str)] = &[
    ("AH_ANTI_HALTING_PROCESS_TIMEOUTS_MODE", "mode"),
    (
        "AH_ANTI_HALTING_PROCESS_TIMEOUTS_INITIAL_TIMEOUT",
        "initial_timeout",
    ),
    (
        "AH_ANTI_HALTING_PROCESS_TIMEOUTS_BACKOFF_MULTIPLIER",
        "backoff_multiplier",
    ),
    (
        "AH_ANTI_HALTING_PROCESS_TIMEOUTS_MAX_NOTIFICATION_INTERVAL",
        "max_notification_interval",
    ),
];

/// The `[anti_halting]` settings in a merged configuration document, with the
/// process environment's `AH_ANTI_HALTING_PROCESS_TIMEOUTS_*` overrides
/// ([`PROCESS_TIMEOUT_ENV`]) applied over the file layers.
///
/// Absent, the spec's defaults. Malformed, **also** the defaults — but said
/// loudly, naming the problem: refusing to record a session over a typo in
/// the monitor's tuning would be a worse trade than monitoring it with the
/// defaults, and silence would make the typo undiscoverable.
#[must_use]
pub fn settings_from_resolved(resolved: &serde_json::Value) -> AntiHaltingSettings {
    let mut settings = file_settings(resolved);
    apply_process_timeout_overrides(
        &mut settings,
        PROCESS_TIMEOUT_ENV.iter().filter_map(|(variable, key)| {
            std::env::var(variable)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .map(|value| (*variable, *key, value))
        }),
    );
    settings
}

/// Which spelling of the `[anti_halting]` table this resolved document is
/// read through, or `None` when it carries neither.
///
/// The snake spelling wins outright when both are present — the whole other
/// table is dropped, not merged — so a consumer that re-reads any part of
/// this configuration from somewhere else (the policy floor reads the
/// `investigator` keys back out of the provenance) must read the **same**
/// spelling, or it can reintroduce a value the merged read discarded. The
/// one exception is `security_floor::floor_overload_resume`, whose keys have
/// no safe value to fall back to (SEC-1043).
#[must_use]
pub fn anti_halting_table_key(resolved: &serde_json::Value) -> Option<&'static str> {
    if resolved.get(ANTI_HALTING_KEY).is_some() {
        Some(ANTI_HALTING_KEY)
    } else if resolved.get(ANTI_HALTING_KEBAB_KEY).is_some() {
        Some(ANTI_HALTING_KEBAB_KEY)
    } else {
        None
    }
}

/// The `[anti_halting]` table of the configuration's file layers.
fn file_settings(resolved: &serde_json::Value) -> AntiHaltingSettings {
    let Some(table) = anti_halting_table_key(resolved).and_then(|key| resolved.get(key)) else {
        return AntiHaltingSettings::default();
    };
    // Only one spelling of the table is read, and the policy floors judge
    // that one too (SEC-923). A second table is said, not silently dropped.
    if resolved.get(ANTI_HALTING_KEY).is_some() && resolved.get(ANTI_HALTING_KEBAB_KEY).is_some() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            warn!(
                component = "ah-cli",
                operation = "live_anti_halting",
                "[anti-halting] is ignored: [anti_halting] is also set, and only one spelling of \
                 the table is read (the keys only a trusted scope may set excepted)"
            );
        });
    }
    report_notices(table);
    match serde_json::from_value::<AntiHaltingSettings>(table.clone()) {
        Ok(settings) => settings,
        Err(error) => {
            warn!(
                component = "ah-cli",
                operation = "live_anti_halting",
                "the [anti_halting] configuration is unusable, monitoring with the defaults: {error}"
            );
            AntiHaltingSettings::default()
        }
    }
}

/// Apply `(source, key, value)` overrides of `[anti_halting.process_timeouts]`
/// — environment variables, a command-line flag — in order. A value that does
/// not parse is said, naming its source, and leaves the key as it was; one
/// that parses but cannot be used is said with what replaces it.
fn apply_process_timeout_overrides<'a>(
    settings: &mut AntiHaltingSettings,
    overrides: impl IntoIterator<Item = (&'a str, &'a str, String)>,
) {
    let mut applied = false;
    for (source, key, value) in overrides {
        match settings.process_timeouts.apply_override(key, &value) {
            Ok(()) => {
                applied = true;
                debug!(
                    component = "ah-cli",
                    operation = "live_anti_halting",
                    source,
                    key,
                    "[anti_halting.process_timeouts] {key} overridden"
                );
            }
            Err(error) => warn!(
                component = "ah-cli",
                operation = "live_anti_halting",
                source,
                "{source} is ignored: {error}"
            ),
        }
    }
    if applied {
        for problem in settings.process_timeouts.validated().1 {
            warn!(
                component = "ah-cli",
                operation = "live_anti_halting",
                key = problem.key,
                "[anti_halting.process_timeouts] {} {}",
                problem.key,
                problem.message
            );
        }
    }
}

/// `settings` with `ah agent record --process-timeouts-mode` applied: the
/// flag outranks the environment and the file layers.
#[must_use]
pub fn with_process_timeouts_mode_flag(
    mut settings: AntiHaltingSettings,
    mode: Option<&str>,
) -> AntiHaltingSettings {
    if let Some(mode) = mode {
        apply_process_timeout_overrides(
            &mut settings,
            [("--process-timeouts-mode", "mode", mode.to_string())],
        );
    }
    settings
}

/// What `[anti_halting.process_timeouts] mode = "auto"` resolves a command
/// that reports no agent of its own against: the capability record of the
/// agent the session is recorded for (`agent_software`, the recorder's
/// `--agent-software`) at an unreported version.
///
/// The version is left to the commands: an agent whose stream tool the record
/// verifies reports it on every command (Claude Code's `AI_AGENT` tag, read by
/// the live monitor), so no `--version` probe is spawned. Without one, a
/// verified row degrades to "unverified" — assumed blocked by a foreground
/// command, which is also what every agent without a verified stream tool is.
#[must_use]
pub fn recorded_agent_capability(agent_software: Option<&str>) -> ForegroundDeliveryCapability {
    let Some(named) = agent_software.map(str::trim).filter(|name| !name.is_empty()) else {
        return ForegroundDeliveryCapability::unknown_agent(
            "the recording names no agent (--agent-software), so no capability record applies",
        );
    };
    let Some(agent_type) = named
        .parse::<AgentSoftware>()
        .ok()
        .and_then(crate::agent::start::notification_agent_type)
    else {
        return ForegroundDeliveryCapability::unknown_agent(format!(
            "no notification capability record is kept for the agent {named:?}"
        ));
    };
    ah_agents::notification_capability::notification_capability(&agent_type, None)
        .foreground_delivery()
}

/// The harness the takeover transport was verified against that the recorded
/// agent (`agent_software`, the recorder's `--agent-software`) runs its
/// commands through ([`ah_agents::command_trace_bridge::live_anti_halting::TAKEOVER_VERIFIED_HARNESSES`]),
/// if it is one.
#[must_use]
pub fn takeover_harness(agent_software: Option<&str>) -> Option<&'static str> {
    let named = agent_software.map(str::trim).filter(|name| !name.is_empty())?;
    match named.parse::<AgentSoftware>().ok()? {
        AgentSoftware::Claude => Some("claude_code"),
        AgentSoftware::Codex => Some("codex"),
        AgentSoftware::Gemini => Some("gemini_cli"),
        AgentSoftware::Opencode => Some("opencode"),
        AgentSoftware::Goose => Some("goose"),
        _ => None,
    }
}

/// Say once per process each `[anti_halting]` key that is set but not
/// honoured (or unusable), with the milestone that honours it or why it is
/// refused (`ah_command_trace_server::anti_halting::settings_notices`).
fn report_notices(table: &serde_json::Value) {
    static SAID: std::sync::Mutex<Option<std::collections::HashSet<String>>> =
        std::sync::Mutex::new(None);
    for notice in ah_command_trace_server::anti_halting::settings_notices(table) {
        let first = SAID
            .lock()
            .map(|mut said| {
                said.get_or_insert_with(Default::default)
                    .insert(format!("{}: {}", notice.key, notice.message))
            })
            .unwrap_or(true);
        if !first {
            continue;
        }
        match notice.level {
            ah_command_trace_server::anti_halting::NoticeLevel::Warn => warn!(
                component = "ah-cli",
                operation = "live_anti_halting",
                key = %notice.key,
                "[anti_halting] {} {}",
                notice.key,
                notice.message
            ),
            ah_command_trace_server::anti_halting::NoticeLevel::Debug => debug!(
                component = "ah-cli",
                operation = "live_anti_halting",
                key = %notice.key,
                "[anti_halting] {} {}",
                notice.key,
                notice.message
            ),
        }
    }
}

/// `[anti_halting.overload_resume]` (HD-AREQ6, `specs/Halt-Discovery.md` §
/// "Resuming after an overload the proxy could not absorb" → Configuration)
/// as the recorder's overload-resume rule takes it.
///
/// The settings are already validated: the table refuses a bare-number
/// duration, a zero `first_interval`, a `first_interval` past
/// `max_interval` and an empty `prompt` when it is read, and a refused
/// table leaves [`settings_from_resolved`] with the defaults, said loudly.
/// `max_attempts = 0` passes through as it is: the recorder then opens no
/// episode.
#[must_use]
pub fn overload_resume_config(
    settings: &AntiHaltingSettings,
) -> ah_recorder::overload_resume::OverloadResumeConfig {
    let resume = &settings.overload_resume;
    ah_recorder::overload_resume::OverloadResumeConfig {
        max_attempts: resume.max_attempts,
        first_interval: resume.first_interval,
        max_interval: resume.max_interval,
        prompt: resume.prompt.clone(),
        max_hold: resume.max_hold,
    }
}

/// [`overload_resume_config`] for the recorder of a launch whose
/// configuration is `resolved`, with `settings` read from it: `max_attempts`,
/// `prompt` and `max_hold` taken from trusted scopes only
/// ([`crate::security_floor::floor_overload_resume`]), so a repository's
/// `.agents/config.toml` can neither turn the resume off nor choose what is
/// typed into the session.
///
/// Both recorder launch paths (`ah agent record` and the direct launchers)
/// go through this, and nothing else should hand the recorder a config.
#[must_use]
pub fn floored_overload_resume_config(
    resolved: &crate::config::ConfigResult,
    settings: &AntiHaltingSettings,
) -> ah_recorder::overload_resume::OverloadResumeConfig {
    let mut settings = settings.clone();
    crate::security_floor::floor_overload_resume(
        &resolved.provenance,
        &resolved.resolved_json,
        &mut settings.overload_resume,
    );
    overload_resume_config(&settings)
}

/// [`settings_for`] and the recorder's [`floored_overload_resume_config`]
/// from the same configuration load.
#[must_use]
pub fn settings_and_overload_resume_for(
    repo: Option<&Path>,
) -> (
    AntiHaltingSettings,
    ah_recorder::overload_resume::OverloadResumeConfig,
) {
    let repo = repo.and_then(Path::to_str);
    match crate::config::load_config(repo, None, None) {
        Ok(resolved) => {
            let settings = settings_from_resolved(&resolved.resolved_json);
            let resume = floored_overload_resume_config(&resolved, &settings);
            (settings, resume)
        }
        Err(error) => {
            warn!(
                component = "ah-cli",
                operation = "live_anti_halting",
                "could not load the configuration, monitoring with the [anti_halting] \
                 defaults: {error:#}"
            );
            let settings = AntiHaltingSettings::default();
            let resume = overload_resume_config(&settings);
            (settings, resume)
        }
    }
}

/// The `[anti_halting]` settings of the configuration that applies in
/// `repo` (the standard chain: system, user, repository, environment).
#[must_use]
pub fn settings_for(repo: Option<&Path>) -> AntiHaltingSettings {
    let repo = repo.and_then(Path::to_str);
    match crate::config::load_config(repo, None, None) {
        Ok(resolved) => settings_from_resolved(&resolved.resolved_json),
        Err(error) => {
            warn!(
                component = "ah-cli",
                operation = "live_anti_halting",
                "could not load the configuration, monitoring with the [anti_halting] \
                 defaults: {error:#}"
            );
            AntiHaltingSettings::default()
        }
    }
}

/// The live monitor for a recording of `session_id` — the agent's own
/// session — under `settings`, or `None` when nothing is to be monitored:
/// `no_monitoring`, `[anti_halting] enabled = false`, or no session.
///
/// `repo` is the session's working tree: a relative evidence directory
/// (`.ah/diagnostics` by default) is placed there, next to the commands it is
/// about, whatever directory the recorder process runs in. `agent_software`
/// names the recorded agent ([`recorded_agent_capability`]).
pub async fn setup_for_recording(
    session_id: Option<&str>,
    no_monitoring: bool,
    repo: Option<&Path>,
    settings: &AntiHaltingSettings,
    agent_software: Option<&str>,
) -> Option<LiveAntiHaltingSetup> {
    if no_monitoring {
        return None;
    }
    let Some(session_id) = session_id.map(str::trim).filter(|id| !id.is_empty()) else {
        debug!(
            component = "ah-cli",
            operation = "live_anti_halting",
            "the recording names no session; its commands are not monitored for stalls"
        );
        return None;
    };
    if !settings.enabled {
        info!(
            component = "ah-cli",
            operation = "live_anti_halting",
            session_id,
            "[anti_halting] enabled = false; the session's commands are not monitored for stalls"
        );
        return None;
    }
    let mut config = settings.to_monitor_config();
    config.evidence_dir = anchored_evidence_dir(&config.evidence_dir, repo);
    let capability = recorded_agent_capability(agent_software);
    info!(
        component = "ah-cli",
        operation = "live_anti_halting",
        session_id,
        mode = %config.process_timeouts.mode,
        agent_capability = %capability.basis,
        "stalls in the session's commands are delivered per [anti_halting.process_timeouts]"
    );
    // A new session is one of the entry points the spec names for the
    // crash-recovery sweep: before this session starts taking commands over,
    // anything a crashed predecessor left running is reaped.
    #[cfg(unix)]
    reap_orphaned_processes(SESSION_START_REAP_BUDGET);
    let harness = takeover_harness(agent_software);
    let mut setup = LiveAntiHaltingSetup::new(config, session_id)
        .with_agent_capability(capability)
        .with_takeover_harness(harness);
    match setup.takeover_interposition() {
        Ok(harness) => debug!(
            component = "ah-cli",
            operation = "live_anti_halting",
            session_id,
            harness,
            "a hung foreground command of this session can be taken over (auto_background): \
             its commands run under ah-command-relay"
        ),
        Err(reason) => {
            let level_is_info =
                setup.config().process_timeouts.mode == ProcessTimeoutMode::AutoBackground;
            if level_is_info {
                info!(
                    component = "ah-cli",
                    operation = "live_anti_halting",
                    session_id,
                    "[anti_halting.process_timeouts] mode = \"auto_background\", but this \
                     session's hung commands cannot be taken over ({reason}); they are delivered \
                     on the session's queue"
                );
            } else {
                debug!(
                    component = "ah-cli",
                    operation = "live_anti_halting",
                    session_id,
                    "the session's commands are not interposed on: {reason}"
                );
            }
        }
    }
    match session_channel(session_id).await {
        Some(channel) => setup = setup.with_channel(channel.anti_halting_channel(session_id)),
        None => debug!(
            component = "ah-cli",
            operation = "live_anti_halting",
            session_id,
            "no session queue to publish to; concluded stalls are persisted and logged only"
        ),
    }
    Some(setup)
}

/// The Class 1 publisher `ah agent record` hands its recorder
/// ([`ah_tui::record::RecordArgs::proxy_silence_notifier`]): the session's
/// own notification channel, for the silence incidents it records
/// (HD-AREQ2) and the exhausted overload resumes it gives up on (HD-AREQ6,
/// `specs/Halt-Discovery.md` → Stop). `None` when the recording names no
/// session or the session has no queue, as for the monitor's stalls: the
/// AHR file then holds them alone.
pub async fn recording_notifier(
    session_id: Option<&str>,
) -> Option<ah_tui::record::ProxySilenceNotifierHandle> {
    let session_id = session_id.map(str::trim).filter(|id| !id.is_empty())?;
    let channel = session_channel(session_id).await?;
    Some(ah_tui::record::ProxySilenceNotifierHandle::new(
        std::sync::Arc::new(channel.proxy_silence_notifier(session_id)),
    ))
}

/// The session's own notification channel: its queue in the database and
/// organization its `ah agent notifications` reads — none when the session's server
/// said it keeps no queue
/// ([`ah_notification_routing::agent_session_anti_halting::NOTIFICATION_QUEUE_UNAVAILABLE_ENV`]):
/// the recorder never falls back to a default database then.
async fn session_channel(session_id: &str) -> Option<ProgressChannel> {
    if let Some(reason) = std::env::var(
        ah_notification_routing::agent_session_anti_halting::NOTIFICATION_QUEUE_UNAVAILABLE_ENV,
    )
    .ok()
    .filter(|reason| !reason.trim().is_empty())
    {
        warn!(
            component = "ah-cli",
            operation = "live_anti_halting",
            session_id,
            "the session's server keeps no agent notification queue ({reason}); concluded stalls \
             are persisted and recorded with the session but not delivered to the agent"
        );
        return None;
    }
    let database = match crate::agent::monitor::session_database_path() {
        Ok(database) => database,
        Err(error) => {
            warn!(
                component = "ah-cli",
                operation = "live_anti_halting",
                session_id,
                "could not resolve the session database; concluded stalls reach no queue: {error:#}"
            );
            return None;
        }
    };
    ProgressChannel::open(
        &database,
        &crate::agent::monitor::authenticated_org(),
        session_id,
    )
    .await
}

/// How long the sweep at `ah` startup may spend, when it is due
/// ([`reap_orphaned_processes_if_due`]). A user may be waiting on the `ah`
/// that runs it, so it is bounded to what a user cannot notice.
///
/// This is a **wall-clock** bound, not a start-work one: the sweep clamps
/// every wait inside it to what is left of the budget, so the worst case an
/// `ah` invocation pays after a crash is this plus the one step in flight
/// when the budget expires (`ah_background_proc::REAP_BUDGET_OVERRUN`) —
/// under a second in total. The ordinary case, where no Agent Harbor has
/// crashed and the lease directory is empty, costs one `read_dir`.
#[cfg(unix)]
pub const CLI_STARTUP_REAP_BUDGET: std::time::Duration = ah_background_proc::STARTUP_REAP_BUDGET;

/// How long the sweep at session initialization may spend. A session is about
/// to start processes of its own, and five seconds of its startup is worth
/// not leaving a crashed predecessor's tree running beside it; what the
/// budget does not finish, the next sweep does.
#[cfg(unix)]
pub const SESSION_START_REAP_BUDGET: std::time::Duration =
    ah_background_proc::SESSION_START_REAP_BUDGET;

/// Reap the processes a crashed Agent Harbor left behind, spending at most
/// `budget` (`ah_background_proc::reap_orphaned_leases`).
///
/// Called at session initialization, unconditionally; `ah` startup runs
/// [`reap_orphaned_processes_if_due`] and the daemon
/// [`spawn_daemon_lease_sweeper`] — the three entry points
/// `specs/Agent-Anti-Halting.md` § "Cleanup Safety Guarantees" item 3 names.
/// It is safe to
/// run concurrently from several `ah` processes: each lease is reaped under
/// an exclusive lock, and one already held is left to whoever holds it.
#[cfg(unix)]
pub fn reap_orphaned_processes(budget: std::time::Duration) {
    log_reap_report(&ah_background_proc::reap_orphaned_leases(budget));
}

/// The sweep at `ah` startup: [`reap_orphaned_processes`] with
/// [`CLI_STARTUP_REAP_BUDGET`], but only when nothing swept the lease
/// directory within [`ah_background_proc::SWEEP_INTERVAL`]
/// (`ah_background_proc::reap_orphaned_leases_if_due`). The per-user daemon
/// sweeps every [`ah_background_proc::DAEMON_SWEEP_PERIOD`]
/// ([`spawn_daemon_lease_sweeper`]), so while it runs this costs one `stat`;
/// without it, the processes of the host sweep at most once per interval
/// between them (`specs/Auto-Daemonization.md` R5).
#[cfg(unix)]
pub fn reap_orphaned_processes_if_due() {
    if let Some(report) = ah_background_proc::reap_orphaned_leases_if_due(
        ah_background_proc::SWEEP_INTERVAL,
        CLI_STARTUP_REAP_BUDGET,
    ) {
        log_reap_report(&report);
    }
}

/// How long one of the daemon's periodic sweeps may spend. It runs on the
/// daemon's blocking pool, where nobody waits on it, so it gets the
/// session-start budget: a backlog of crashed sessions is cleared in one
/// period rather than a quarter-second at a time.
#[cfg(unix)]
pub const DAEMON_REAP_BUDGET: std::time::Duration = ah_background_proc::SESSION_START_REAP_BUDGET;

/// The daemon's crash-recovery sweep: one at once, then one every
/// [`ah_background_proc::DAEMON_SWEEP_PERIOD`], each stamping the lease
/// directory so that no short-lived `ah` sweeps it again
/// ([`reap_orphaned_processes_if_due`]). The sweep is the spec's "daemon
/// startup" entry point (`specs/Agent-Anti-Halting.md` § "Cleanup Safety
/// Guarantees" item 3), now also periodic. The daemon descends from no
/// session, so it never has to leave a lease for another sweeper because
/// the lease's tree is its own ancestry.
#[cfg(unix)]
pub fn spawn_daemon_lease_sweeper() -> tokio::task::JoinHandle<()> {
    tokio::spawn(async {
        let mut tick = tokio::time::interval(ah_background_proc::DAEMON_SWEEP_PERIOD);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            match tokio::task::spawn_blocking(|| {
                ah_background_proc::reap_orphaned_leases_and_stamp(DAEMON_REAP_BUDGET)
            })
            .await
            {
                Ok(Some(report)) => log_reap_report(&report),
                // Another process is sweeping (and stamps), or there is no
                // lease directory yet.
                Ok(None) => {}
                Err(error) => warn!(
                    component = "ah-cli",
                    operation = "live_anti_halting",
                    "the daemon's crash-recovery sweep did not finish: {error}"
                ),
            }
        }
    })
}

/// Log what a sweep did, when it did anything.
#[cfg(unix)]
fn log_reap_report(report: &ah_background_proc::ReapReport) {
    if report.reaped == 0
        && report.processes_terminated == 0
        && report.owners_unreadable == 0
        && report.from_other_boot == 0
        && !report.budget_exhausted
    {
        return;
    }
    info!(
        component = "ah-cli",
        operation = "live_anti_halting",
        leases_seen = report.leases_seen,
        reaped = report.reaped,
        incomplete = report.incomplete,
        owners_unreadable = report.owners_unreadable,
        from_other_boot = report.from_other_boot,
        processes_terminated = report.processes_terminated,
        budget_exhausted = report.budget_exhausted,
        "swept the crash-recovery process leases of Agent Harbor instances that are no longer \
         running"
    );
}

/// `dir`, or — when relative — `dir` under the session's working tree (the
/// process's working directory when the recording names none).
fn anchored_evidence_dir(dir: &Path, repo: Option<&Path>) -> PathBuf {
    if dir.is_absolute() {
        return dir.to_path_buf();
    }
    let base = repo
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    base.join(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use ah_recorder::overload_resume::OverloadResumeConfig;

    /// `[anti_halting.overload_resume]` reaches the recorder as configured
    /// (HD-AREQ6): the configuration's defaults are the recorder's, every
    /// key is carried, `max_attempts = 0` arrives as a disabled rule, and a
    /// refused table (a bare-number duration) leaves the defaults rather
    /// than a half-read table.
    #[test]
    fn overload_resume_reaches_the_recorder_as_configured() {
        assert_eq!(
            overload_resume_config(&AntiHaltingSettings::default()),
            OverloadResumeConfig::default(),
            "the configuration's defaults and the recorder's are the same values"
        );
        let settings = settings_from_resolved(&serde_json::json!({
            "anti_halting": {
                "overload_resume": {
                    "max_attempts": 0,
                    "first_interval": "1s",
                    "max_interval": "4s",
                    "prompt": "Resume, please.",
                    "max_hold": "90s"
                }
            }
        }));
        let config = overload_resume_config(&settings);
        assert_eq!(
            config,
            OverloadResumeConfig {
                max_attempts: 0,
                first_interval: Duration::from_secs(1),
                max_interval: Duration::from_secs(4),
                prompt: "Resume, please.".to_string(),
                max_hold: Duration::from_secs(90),
            }
        );
        assert!(
            !config.enabled(),
            "max_attempts = 0 disables overload resume"
        );
        let kebab = settings_from_resolved(&serde_json::json!({
            "anti-halting": { "overload_resume": { "max_attempts": 2 } }
        }));
        assert_eq!(overload_resume_config(&kebab).max_attempts, 2);
        let refused = settings_from_resolved(&serde_json::json!({
            "anti_halting": {
                "overload_resume": { "max_attempts": 0, "first_interval": 120 }
            }
        }));
        assert_eq!(
            overload_resume_config(&refused),
            OverloadResumeConfig::default(),
            "a refused table is not read in part"
        );
    }

    /// The recorder's monitor follows the configuration: the spec's table
    /// (either spelling) is honoured, a malformed one falls back to the
    /// defaults rather than failing the recording, `enabled = false` and
    /// `--no-monitoring` disable it, a recording without a session has none,
    /// and a relative evidence directory lands in the session's working
    /// tree.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_live_monitor_setup_follows_configuration_and_flags() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Resolve the session database into a scratch directory, never the
        // operator's: the channel is opened only on a database that exists.
        let home = tempfile::tempdir().expect("scratch AH_HOME");
        let previous = std::env::var_os("AH_DAEMON_DB_PATH");
        // SAFETY (edition 2024 marks this unsafe): serialised with every other
        // environment-mutating test by `serial(env)`.
        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("AH_DAEMON_DB_PATH", home.path().join("absent.sqlite"));
        }
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                #[allow(unused_unsafe)]
                unsafe {
                    match self.0.take() {
                        Some(value) => std::env::set_var("AH_DAEMON_DB_PATH", value),
                        None => std::env::remove_var("AH_DAEMON_DB_PATH"),
                    }
                }
            }
        }
        let _restore = Restore(previous);

        let resolved = serde_json::json!({
            "anti_halting": {
                "timeouts": { "base_timeout": "45s" },
                "diagnostics": { "artifacts_dir": "diag" }
            }
        });
        let settings = settings_from_resolved(&resolved);
        assert_eq!(settings.timeouts.base_timeout, Duration::from_secs(45));
        let kebab =
            settings_from_resolved(&serde_json::json!({ "anti-halting": { "enabled": false } }));
        assert!(!kebab.enabled);
        let malformed = settings_from_resolved(
            &serde_json::json!({ "anti_halting": { "timeouts": { "base_timeout": 45 } } }),
        );
        assert_eq!(malformed, AntiHaltingSettings::default());
        assert_eq!(
            settings_from_resolved(&serde_json::json!({})),
            AntiHaltingSettings::default()
        );

        let repo = tempfile::tempdir().expect("repo");
        let setup = setup_for_recording(Some("ses_cfg"), false, Some(repo.path()), &settings, None)
            .await
            .expect("a recorded session is monitored");
        assert_eq!(setup.session_id(), "ses_cfg");
        assert!(!setup.has_channel(), "no session database, no queue");
        assert_eq!(setup.config().initial_timeout, Duration::from_secs(45));
        assert_eq!(setup.config().evidence_dir, repo.path().join("diag"));

        assert!(
            setup_for_recording(Some("ses_cfg"), true, Some(repo.path()), &settings, None)
                .await
                .is_none(),
            "--no-monitoring disables the monitor"
        );
        assert!(
            setup_for_recording(Some("ses_cfg"), false, Some(repo.path()), &kebab, None)
                .await
                .is_none(),
            "[anti_halting] enabled = false disables the monitor"
        );
        assert!(
            setup_for_recording(None, false, Some(repo.path()), &settings, None)
                .await
                .is_none(),
            "no session, no queue, no monitor"
        );
        assert!(
            setup_for_recording(Some("  "), false, Some(repo.path()), &settings, None)
                .await
                .is_none()
        );

        // A session database that exists: the queue is there…
        let database = home.path().join("daemon.sqlite");
        std::fs::write(&database, b"").expect("create the session database");
        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("AH_DAEMON_DB_PATH", &database);
        }
        let with_queue =
            setup_for_recording(Some("ses_cfg"), false, Some(repo.path()), &settings, None)
                .await
                .expect("monitored");
        assert!(
            with_queue.has_channel(),
            "the session database holds the queue"
        );
        // …unless the session's server said it keeps none (a PostgreSQL-backed
        // REST server): then nothing is published, to this or any database.
        let marker =
            ah_notification_routing::agent_session_anti_halting::NOTIFICATION_QUEUE_UNAVAILABLE_ENV;
        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var(marker, "PostgreSQL");
        }
        let without_queue =
            setup_for_recording(Some("ses_cfg"), false, Some(repo.path()), &settings, None).await;
        #[allow(unused_unsafe)]
        unsafe {
            std::env::remove_var(marker);
        }
        let without_queue = without_queue.expect("still monitored: evidence is still persisted");
        assert!(
            !without_queue.has_channel(),
            "no queue when the server keeps none"
        );
    }

    /// `[anti_halting.process_timeouts]` resolves through the standard chain
    /// (`specs/Configuration.md`): the file layers, then the
    /// `AH_ANTI_HALTING_PROCESS_TIMEOUTS_*` environment variables, then
    /// `--process-timeouts-mode`; an unusable override is ignored (the key
    /// keeps its lower layer's value). The recorded agent named with
    /// `--agent-software` supplies the capability `mode = "auto"` resolves
    /// against for commands that report none — Claude Code's, at no reported
    /// version, unverified and so blocked by a foreground command; an unknown
    /// or unnamed agent is treated the same way.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_process_timeouts_resolve_through_the_configuration_chain() {
        let _env = crate::test_env::EnvSnapshot::take();
        struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                for (name, value) in self.0.drain(..) {
                    #[allow(unused_unsafe)]
                    unsafe {
                        match value {
                            Some(value) => std::env::set_var(name, value),
                            None => std::env::remove_var(name),
                        }
                    }
                }
            }
        }
        let _restore = Restore(
            PROCESS_TIMEOUT_ENV
                .iter()
                .map(|(name, _)| (*name, std::env::var_os(name)))
                .collect(),
        );
        let set = |name: &str, value: Option<&str>| {
            // SAFETY (edition 2024 marks this unsafe): serialised with every
            // other environment-mutating test by `serial(env)`.
            #[allow(unused_unsafe)]
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        };
        for (name, _) in PROCESS_TIMEOUT_ENV {
            set(name, None);
        }

        let file = serde_json::json!({
            "anti_halting": { "process_timeouts": {
                "mode": "auto_background",
                "initial_timeout": "90s",
                "backoff_multiplier": 3.0,
                "max_notification_interval": "1h"
            } }
        });
        let from_file = settings_from_resolved(&file).to_monitor_config().process_timeouts;
        assert_eq!(from_file.mode, ProcessTimeoutMode::AutoBackground);
        assert_eq!(from_file.backoff.initial(), Duration::from_secs(90));

        // The environment outranks the file, key by key.
        set("AH_ANTI_HALTING_PROCESS_TIMEOUTS_MODE", Some("monitor"));
        set(
            "AH_ANTI_HALTING_PROCESS_TIMEOUTS_INITIAL_TIMEOUT",
            Some("2s"),
        );
        set(
            "AH_ANTI_HALTING_PROCESS_TIMEOUTS_BACKOFF_MULTIPLIER",
            Some("not a number"),
        );
        let from_env = settings_from_resolved(&file);
        let policy = from_env.to_monitor_config().process_timeouts;
        assert_eq!(policy.mode, ProcessTimeoutMode::Monitor);
        assert_eq!(policy.backoff.initial(), Duration::from_secs(2));
        assert_eq!(
            policy.backoff.multiplier(),
            3.0,
            "an unusable override leaves the file's value"
        );
        assert_eq!(policy.backoff.cap(), Duration::from_secs(3600));

        // The flag outranks both.
        let flagged = with_process_timeouts_mode_flag(from_env.clone(), Some("auto"));
        assert_eq!(
            flagged.to_monitor_config().process_timeouts.mode,
            ProcessTimeoutMode::Auto
        );
        assert_eq!(
            with_process_timeouts_mode_flag(from_env.clone(), None),
            from_env,
            "no flag, no change"
        );

        // The recorded agent's capability, for commands that report none.
        let claude = recorded_agent_capability(Some("claude"));
        assert!(!claude.acts_during_foreground_command);
        assert!(
            claude.basis.contains("claude_code reported no version"),
            "{}",
            claude.basis
        );
        for unknown in [None, Some(""), Some("frobnicator")] {
            assert!(!recorded_agent_capability(unknown).acts_during_foreground_command);
        }
        let codex = recorded_agent_capability(Some("codex"));
        assert!(!codex.acts_during_foreground_command);
        assert!(codex.basis.contains("polling"), "{}", codex.basis);

        let repo = tempfile::tempdir().expect("repo");
        let setup = setup_for_recording(
            Some("ses_cfg"),
            false,
            Some(repo.path()),
            &flagged,
            Some("claude"),
        )
        .await
        .expect("monitored");
        assert_eq!(
            setup.config().process_timeouts.mode,
            ProcessTimeoutMode::Auto
        );
        assert_eq!(setup.agent_capability(), &claude);
    }

    /// A session's commands run under the takeover transport's relay only
    /// when a stall can be taken over: a mode other than `monitor`,
    /// `[anti_halting.interactive_background]` enabled, and an agent whose
    /// harness the transport was verified against (never Copilot CLI, Cursor,
    /// an unnamed or unknown agent).
    #[test]
    #[serial_test::serial(env)]
    fn test_takeover_interposition_follows_the_mode_and_the_harness() {
        use ah_agents::command_trace_bridge::live_anti_halting::TAKEOVER_VERIFIED_HARNESSES;

        for (agent, harness) in [
            ("claude", "claude_code"),
            ("codex", "codex"),
            ("gemini", "gemini_cli"),
            ("opencode", "opencode"),
            ("goose", "goose"),
        ] {
            assert_eq!(takeover_harness(Some(agent)), Some(harness), "{agent}");
            assert!(TAKEOVER_VERIFIED_HARNESSES.contains(&harness), "{harness}");
        }
        for agent in [
            None,
            Some(""),
            Some("copilot"),
            Some("cursor"),
            Some("qwen"),
            Some("x"),
        ] {
            assert_eq!(takeover_harness(agent), None, "{agent:?}");
        }

        let setup = |settings: &str, agent: Option<&str>| {
            let table: serde_json::Value = toml::from_str::<toml::Value>(settings)
                .map_or(serde_json::Value::Null, |value| {
                    serde_json::to_value(value).unwrap_or_default()
                });
            let settings = settings_from_resolved(&serde_json::json!({ "anti_halting": table }));
            LiveAntiHaltingSetup::new(settings.to_monitor_config(), "ses_takeover")
                .with_takeover_harness(takeover_harness(agent))
        };
        // The takeover transport (`ah-command-relay`) exists only on Unix;
        // elsewhere every session is refused for that reason first.
        if !cfg!(unix) {
            assert_eq!(
                setup("", Some("claude")).takeover_interposition(),
                Err("the takeover transport is Unix-only".to_string())
            );
            return;
        }
        assert_eq!(
            setup("", Some("claude")).takeover_interposition(),
            Ok("claude_code")
        );
        assert_eq!(
            setup(
                "[process_timeouts]\nmode = \"auto_background\"\n",
                Some("gemini")
            )
            .takeover_interposition(),
            Ok("gemini_cli")
        );
        let refused = |setup: LiveAntiHaltingSetup, why: &str| {
            let reason = setup.takeover_interposition().expect_err("not interposed");
            assert!(reason.contains(why), "{reason}");
        };
        refused(
            setup("[process_timeouts]\nmode = \"monitor\"\n", Some("claude")),
            "monitor",
        );
        refused(
            setup(
                "[interactive_background]\nenabled = false\n",
                Some("claude"),
            ),
            "enabled = false",
        );
        refused(setup("", Some("copilot")), "not one the takeover transport");
        refused(setup("", None), "not one the takeover transport");
    }
}
