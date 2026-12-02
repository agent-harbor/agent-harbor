// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's read of the `[supervision]` keys (Agent Session Supervision
//! §3.3; `specs/Configuration.md` § "`[supervision]` Section"): scope `host`,
//! so they come from the host's own layers and never from a workspace, a
//! repository or the directory the daemon was started in. Read once, when the
//! daemon starts; a change takes effect at the next daemon start. The values
//! reach each runner the daemon starts as its flags
//! (`ah_session_supervision::runner_settings`).

use ah_session_supervision::runner_settings::RunnerSupervisionSettings;
use tracing::warn;

/// The runner settings of this host's configuration. A configuration that
/// cannot be loaded, and each value that is malformed or out of bounds, is
/// logged and its default kept.
pub fn runner_supervision_settings() -> RunnerSupervisionSettings {
    let Some(config) = load() else {
        return RunnerSupervisionSettings::default();
    };
    settings_from(&config)
}

fn load() -> Option<serde_json::Value> {
    match crate::config::load_host_config() {
        Ok(config) => Some(config.resolved_json),
        Err(error) => {
            warn!(
                error = %format!("{error:#}"),
                "could not load the host configuration; the [supervision] keys take their defaults"
            );
            None
        }
    }
}

/// The settings `config` (a resolved host document) sets, each rejected value
/// logged by key.
fn settings_from(config: &serde_json::Value) -> RunnerSupervisionSettings {
    let (settings, warnings) = RunnerSupervisionSettings::from_host_config(config);
    for warning in warnings {
        warn!(key = warning.key, %warning, "a [supervision] value was not used");
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The daemon's reader takes the `[supervision]` section of the resolved
    /// host document, and a bad value leaves its default.
    #[test]
    fn the_daemon_reads_the_supervision_section() {
        let settings = settings_from(&serde_json::json!({
            "supervision": { "report-spool": true, "heartbeat-interval": "nope" }
        }));
        assert!(settings.report_spool);
        assert_eq!(
            settings.heartbeat_interval,
            RunnerSupervisionSettings::default().heartbeat_interval
        );
    }
}
