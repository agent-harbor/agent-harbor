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
//!     organization — resolved exactly as `ah agent monitor` and the M4 hook
//!     binding resolve them (`agent::monitor::session_database_path`,
//!     `agent::monitor::authenticated_org`), and published through the
//!     session-progress channel's class-1 producer
//!     (`session_progress::ProgressChannel::anti_halting_channel`). A stall in
//!     a command of the agent's **own** session is reported to that session.
//!
//! The monitor runs only for a session (there is no queue without one), and
//! `--no-monitoring` or `[anti_halting] enabled = false` disables it.

use std::path::{Path, PathBuf};

use ah_agents::LiveAntiHaltingSetup;
use ah_command_trace_server::anti_halting::AntiHaltingSettings;
use tracing::{debug, info, warn};

use crate::session_progress::ProgressChannel;

/// The configuration table the monitor reads, as the spec names it.
pub const ANTI_HALTING_KEY: &str = "anti_halting";

/// The same table spelled the way the configuration's own keys usually are
/// (and the way the `AH_*` environment overlay produces them).
const ANTI_HALTING_KEBAB_KEY: &str = "anti-halting";

/// The `[anti_halting]` settings in a merged configuration document.
///
/// Absent, the spec's defaults. Malformed, **also** the defaults — but said
/// loudly, naming the problem: refusing to record a session over a typo in
/// the monitor's tuning would be a worse trade than monitoring it with the
/// defaults, and silence would make the typo undiscoverable.
#[must_use]
pub fn settings_from_resolved(resolved: &serde_json::Value) -> AntiHaltingSettings {
    let Some(table) =
        resolved.get(ANTI_HALTING_KEY).or_else(|| resolved.get(ANTI_HALTING_KEBAB_KEY))
    else {
        return AntiHaltingSettings::default();
    };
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
/// about, whatever directory the recorder process runs in.
pub async fn setup_for_recording(
    session_id: Option<&str>,
    no_monitoring: bool,
    repo: Option<&Path>,
    settings: &AntiHaltingSettings,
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
    let mut setup = LiveAntiHaltingSetup::new(config, session_id);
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

/// The session's own notification channel: its queue in the database and
/// organization its `ah agent monitor` reads — none when the session's server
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

    /// The recorder's monitor follows the configuration: the spec's table
    /// (either spelling) is honoured, a malformed one falls back to the
    /// defaults rather than failing the recording, `enabled = false` and
    /// `--no-monitoring` disable it, a recording without a session has none,
    /// and a relative evidence directory lands in the session's working
    /// tree.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_live_monitor_setup_follows_configuration_and_flags() {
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
        let setup = setup_for_recording(Some("ses_cfg"), false, Some(repo.path()), &settings)
            .await
            .expect("a recorded session is monitored");
        assert_eq!(setup.session_id(), "ses_cfg");
        assert!(!setup.has_channel(), "no session database, no queue");
        assert_eq!(setup.config().initial_timeout, Duration::from_secs(45));
        assert_eq!(setup.config().evidence_dir, repo.path().join("diag"));

        assert!(
            setup_for_recording(Some("ses_cfg"), true, Some(repo.path()), &settings)
                .await
                .is_none(),
            "--no-monitoring disables the monitor"
        );
        assert!(
            setup_for_recording(Some("ses_cfg"), false, Some(repo.path()), &kebab)
                .await
                .is_none(),
            "[anti_halting] enabled = false disables the monitor"
        );
        assert!(
            setup_for_recording(None, false, Some(repo.path()), &settings).await.is_none(),
            "no session, no queue, no monitor"
        );
        assert!(
            setup_for_recording(Some("  "), false, Some(repo.path()), &settings)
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
        let with_queue = setup_for_recording(Some("ses_cfg"), false, Some(repo.path()), &settings)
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
            setup_for_recording(Some("ses_cfg"), false, Some(repo.path()), &settings).await;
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
}
