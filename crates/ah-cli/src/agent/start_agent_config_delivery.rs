// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared Agent Configuration's proxy delivery hand-over
//! (`specs/Shared-Agent-Configuration/Proxy-Delivery.md` § Start and
//! lifecycle, SAC-M16): whether a proxy that can carry the delivery relays
//! the agent's model traffic in this launch, and the `ProxyDeliverySpec`
//! the launch's capture wrapper is handed.
//!
//! `AgentStartArgs::run` and the agent-config planner call these; they live
//! here to keep `start.rs` within the repository's file-size limit.

use super::*;

impl AgentStartArgs {
    /// Whether a proxy that carries Shared Agent Configuration's proxy
    /// delivery relays `agent_software`'s model traffic in this launch
    /// (`specs/Shared-Agent-Configuration/Proxy-Delivery.md` § Start and
    /// lifecycle): [`Self::launch_is_proxied`], except that Antigravity CLI's
    /// Cloud Code calls (its `listExperiments` among them) pass only this
    /// launch's own transparent-capture wrapper, never a managed proxy, which
    /// serves the base-URL protocols (§ "Antigravity CLI's experiment flag",
    /// "Where the proxy is in the path").
    pub(crate) fn agent_config_proxy_in_path(&self, agent_software: AgentSoftware) -> bool {
        match agent_software {
            AgentSoftware::AntiGravity => {
                self.remote_llm_proxy.is_none()
                    && self.request_capture_should_wrap_agent(agent_software)
            }
            _ => self.launch_is_proxied(agent_software),
        }
    }

    /// The `ProxyDeliverySpec` the capture wrapper of this launch is handed
    /// (Proxy-Delivery.md § Start and lifecycle), for the capture session
    /// `session_id`; `None` when the plan asked the proxy for nothing. Its
    /// session events go to the session's task manager socket when the
    /// launch has a session there.
    pub(super) fn agent_config_delivery_spec(
        &self,
        session_id: &str,
    ) -> Option<ah_domain_types::agent_config_delivery::ProxyDeliverySpec> {
        use ah_domain_types::agent_config_delivery::{ExperimentFlagEdit, ProxyDeliverySpec};
        let values = self.agent_config_experiment_flag.get().filter(|values| !values.is_empty())?;
        let event_socket = self
            .session_id
            .as_ref()
            .and(self.task_manager_socket.as_deref())
            .and_then(|socket| std::path::absolute(socket).ok());
        Some(ProxyDeliverySpec {
            session_id: session_id.to_string(),
            ledger: None,
            event_socket,
            experiment_flag: Some(ExperimentFlagEdit {
                values: values.clone(),
            }),
        })
    }
}
