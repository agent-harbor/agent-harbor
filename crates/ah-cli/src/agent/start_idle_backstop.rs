// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The idle backstop of a launch TUI injection does not serve
//! (`specs/Agent-Notification-Channel.md` ANC-AREQ7, "Every channel has an
//! idle backstop", milestone M16): whether the recorder gets one, and the
//! `[notifications] idle-backstop` grace it types after.
//!
//! `AgentStartArgs::run` attaches it to the TUI-injection decision it hands
//! the recorder; it lives here to keep `start.rs` within the repository's
//! file-size limit.

use super::*;

impl AgentStartArgs {
    /// Give `decision` its idle backstop, when the launch gets one
    /// ([`idle_backstop_for_launch`]), after the configured grace
    /// ([`configured_idle_backstop`]).
    pub(super) async fn attach_idle_backstop(
        &self,
        decision: &mut Option<ah_domain_types::tui_inject::TuiInjectDecision>,
        executor: &dyn AgentExecutor,
        interactive: bool,
        isolated_home: bool,
    ) -> anyhow::Result<()> {
        if let Some(decision) = decision.as_mut() {
            let grace = configured_idle_backstop(self.session_repo_root().as_deref())?;
            decision.idle_backstop =
                idle_backstop_for_launch(decision, executor, interactive, isolated_home, grace)
                    .await;
        }
        Ok(())
    }
}

/// The idle backstop for a launch that TUI injection does not serve
/// (`specs/Agent-Notification-Channel.md` ANC-AREQ7, "Every channel has an
/// idle backstop", approved 2026-12-10 by ZK): a session another channel
/// serves (`native-hook`, `proxy-inject`, `native-stream`) whose agent's TUI
/// contract is verified for this version gets a backstop at that contract's
/// boundary, after `grace`. `None` for a non-interactive launch (no prompt to
/// type at), an agent with no verified TUI row or outside its range, and a
/// next-turn agent whose turn hooks would go to the operator's own home,
/// where the recorder could never see a turn end.
pub(crate) async fn idle_backstop_for_launch(
    decision: &ah_domain_types::tui_inject::TuiInjectDecision,
    executor: &dyn AgentExecutor,
    interactive: bool,
    isolated_home: bool,
    grace: std::time::Duration,
) -> Option<ah_domain_types::tui_inject::IdleBackstopDecision> {
    use ah_agents::notification_capability::{
        TuiTurnSignal, VERIFIED_TUI_INJECTION, notification_capability_for_key, tui_injection_row,
    };
    if decision.boundary.is_some() || !interactive {
        return None;
    }
    let key = decision.agent.as_str();
    if !VERIFIED_TUI_INJECTION.iter().any(|row| row.agent == key) {
        return None;
    }
    let version = match &decision.agent_version {
        Some(version) => Some(version.clone()),
        None => probe_agent_version(executor, AGENT_VERSION_PROBE_TIMEOUT).await,
    };
    let boundary = notification_capability_for_key(key, version.as_deref()).verified_tui()?;
    if !isolated_home
        && matches!(
            tui_injection_row(key).map(|row| row.hooks),
            Some(TuiTurnSignal::Install(_))
        )
    {
        return None;
    }
    Some(ah_domain_types::tui_inject::IdleBackstopDecision {
        boundary,
        after_ms: u64::try_from(grace.as_millis()).unwrap_or(u64::MAX),
    })
}

/// `[notifications] idle-backstop`: set in the file layers only.
const IDLE_BACKSTOP_SETTING: crate::layered_setting::LayeredSetting =
    crate::layered_setting::LayeredSetting::file_only(
        ah_config_types::notifications::IDLE_BACKSTOP_KEY,
        "[notifications] idle-backstop",
        "a duration such as 10s, or a whole number of seconds",
    );

/// `[notifications] idle-backstop` through the merged configuration of the
/// session's repository, by the re-arm keys' rule
/// ([`configured_monitor_rearm_bounds`]): a malformed value in any layer is
/// an error naming the key and that layer, and a configuration that does not
/// load, or a scalar `notifications` toggle, keeps the default.
pub(super) fn configured_idle_backstop(
    repo_root: Option<&str>,
) -> anyhow::Result<std::time::Duration> {
    use ah_config_types::notifications::{DEFAULT_IDLE_BACKSTOP, IDLE_BACKSTOP_KEY, IdleBackstop};
    let config = match crate::config::load_config(repo_root, None, None) {
        Ok(config) => config,
        Err(error) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "tui_inject",
                "cannot load the configuration; the idle backstop keeps its default: {error:#}"
            );
            return Ok(DEFAULT_IDLE_BACKSTOP);
        }
    };
    for layer in &config.layer_errors {
        for fault in &layer.faults {
            if let config_core::LayerFault::Key { key, problem } = fault {
                if key == IDLE_BACKSTOP_KEY {
                    anyhow::bail!(
                        "invalid {} in {} ({}): {problem}; expected {}",
                        IDLE_BACKSTOP_SETTING.file_label,
                        IDLE_BACKSTOP_SETTING.layer_label(layer.scope),
                        layer.path.display(),
                        IDLE_BACKSTOP_SETTING.expected
                    );
                }
            }
        }
    }
    if !config
        .resolved_json
        .get("notifications")
        .is_some_and(serde_json::Value::is_object)
    {
        return Ok(DEFAULT_IDLE_BACKSTOP);
    }
    Ok(IDLE_BACKSTOP_SETTING
        .effective_count::<IdleBackstop>(&config.provenance)?
        .map_or(DEFAULT_IDLE_BACKSTOP, |(_, IdleBackstop(grace))| grace))
}
