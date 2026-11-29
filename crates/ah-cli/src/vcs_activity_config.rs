// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[vcs-activity-metrics]` section of the user's own configuration, as
//! the per-user daemon and `ah server start` run the VCS activity metrics
//! consumer with it (`specs/Configuration.md` § "`[vcs-activity-metrics]`
//! Section"; `specs/VCS-Activity-Metrics.md` § "Configuration"; VAM-M1).
//!
//! The section is host scope, read as `[repository-fetcher]` and `[badges]`
//! are ([`crate::host_section_config`]): from the system, managed and user
//! files of the host configuration only; any other layer's value is ignored
//! with a warning naming its scope. A malformed or out-of-range value, or
//! one of those files not loading at all, turns the **consumer** off
//! (logged with the key or the file) and nothing else: counting on the
//! defaults would count repositories the user excluded.

use ah_config_types::vcs_activity_metrics::VcsActivityMetricsConfig;
use ah_vcs_activity::EngineSettings;

use crate::config::ConfigResult;

/// The consumer's settings under `config`: the built-in defaults (counting
/// off) with the section laid over them, or `None` (the consumer off) when
/// the section is refused. An ignored value is logged.
pub fn settings(config: &ConfigResult) -> Option<EngineSettings> {
    let resolved = match crate::host_section_config::resolve::<VcsActivityMetricsConfig>(config) {
        Ok(resolved) => resolved,
        Err(error) => return refused(&error),
    };
    crate::host_section_config::log_ignored::<VcsActivityMetricsConfig>(&resolved.ignored);
    let settings = EngineSettings::default().with_config(&resolved.settings);
    if let Err((key, message)) = settings.check_globs() {
        return refused(&anyhow::anyhow!("{key}: {message}"));
    }
    Some(settings)
}

/// [`settings`] of the host configuration loaded now
/// ([`crate::config::load_host_config`]). A configuration that does not load
/// turns the consumer off, as a refused value does.
pub fn configured_settings() -> Option<EngineSettings> {
    match crate::config::load_host_config() {
        Ok(config) => settings(&config),
        Err(error) => refused(&error),
    }
}

fn refused(error: &anyhow::Error) -> Option<EngineSettings> {
    tracing::error!(
        error = %format!("{error:#}"),
        "vcs activity metrics: the [vcs-activity-metrics] configuration is refused; counting is \
         off until it is corrected"
    );
    None
}
