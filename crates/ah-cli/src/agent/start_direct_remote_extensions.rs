// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Extension selection a Direct API `ah agent start` (one against a
//! server) delivers to that server, and the refusals that guard the
//! hand-off (platform TPWI § "Department SaaS connector hosts through the
//! out-of-uid broker", rule 11; Department SaaS Connectors M8 decisions D2
//! and D4).
//!
//! `AgentStartArgs::dispatch_direct_remote` calls these in a fixed order:
//! [`AgentStartArgs::refuse_direct_remote_under_third_party_grant`] before
//! anything else touches the server, then the request is built (its
//! `extensions` from [`AgentStartArgs::direct_remote_extensions_request`]),
//! then [`AgentStartArgs::cap_direct_remote_extensions`] before anything is
//! sent.
//!
//! This lives beside `start.rs` rather than in it to keep `start.rs` under
//! the repository's 1 MiB per-file limit (the `check-added-large-files`
//! pre-commit hook), as `start_host_home_projection.rs` and
//! `start_launch_transcript.rs` do.

use super::AgentStartArgs;

impl AgentStartArgs {
    /// The Extension selection a Direct API `agent start` sends the server as
    /// its task's `extensions`: `--with` (each a structured selector with its
    /// pinned version and per-task options), `--without`, and the per-role
    /// `--role-with` / `--role-without`. `None` when the launch names none.
    ///
    /// The selection is sent unresolved: the server resolves it at its own
    /// launch of the task, against its own Extension store, and refuses the
    /// task there when it cannot be honoured (platform TPWI § "Department SaaS
    /// connector hosts through the out-of-uid broker", rule 11, decision 13;
    /// `specs/REST-Service/API.md` "A task's Extensions are delivered or the
    /// task is refused"). A selector that does not parse refuses the launch
    /// here, before anything is sent, rather than being dropped.
    pub(crate) fn direct_remote_extensions_request(
        &self,
    ) -> anyhow::Result<Option<ah_rest_api_contract::ExtensionsRequest>> {
        use ah_rest_api_contract::{ExtensionsRequest, RoleExtensionsRequest};

        let refuse = |flag: &str, selector: &str, error: String| {
            anyhow::anyhow!(
                "refusing to start the task on the server: its {flag} selection '{selector}' \
                 cannot be delivered ({error}); the task is not started without it"
            )
        };
        let mut request = ExtensionsRequest::default();
        for selector in &self.with_extras {
            request.with.push(
                crate::task::rest_extensions_with_entry(selector)
                    .map_err(|error| refuse("--with", selector, error))?,
            );
        }
        for name in &self.without_extras {
            let name = name.trim();
            if !name.is_empty() {
                request.without.push(name.to_string());
            }
        }
        for selector in &self.role_with_extras {
            let (role, _) = ah_extensions::role::parse_role_with(selector)
                .map_err(|error| refuse("--role-with", selector, error))?;
            // `parse_role_with` keeps only the reference; the role's selector
            // (everything after the first `:`) is parsed again so its per-task
            // options are delivered too.
            let extra = selector.split_once(':').map(|(_, extra)| extra).unwrap_or_default();
            let entry = crate::task::rest_extensions_with_entry(extra)
                .map_err(|error| refuse("--role-with", selector, error))?;
            request
                .roles
                .entry(role)
                .or_insert_with(RoleExtensionsRequest::default)
                .with
                .push(entry);
        }
        for selector in &self.role_without_extras {
            let (role, extra) = ah_extensions::role::parse_role_without(selector)
                .map_err(|error| refuse("--role-without", selector, error))?;
            request
                .roles
                .entry(role)
                .or_insert_with(RoleExtensionsRequest::default)
                .without
                .push(extra);
        }
        Ok((request != ExtensionsRequest::default()).then_some(request))
    }

    /// Refuse a Direct API launch from a session under a third-party grant,
    /// naming the grant (decision 18), with or without `--executor`: the
    /// server is a remote REST target, and rule 11 names
    /// `ah agent start --executor` among the hand-offs that refuse.
    ///
    /// It reads the grant marker every launch-time refusal of a third-party
    /// session in this process reads
    /// (`refuse_third_party_connector_credentials_remotely`, the policy
    /// floor), and runs before anything else touches the server.
    pub(super) fn refuse_direct_remote_under_third_party_grant(
        base_url: &str,
    ) -> anyhow::Result<()> {
        ah_extensions::handoff::refuse_remote_rest_handoff_under_third_party_grant(
            ah_config_types::session_trust::third_party_grant_presence_from_env(),
            base_url,
        )?;
        Ok(())
    }

    /// Cap the launch's Extension selection, delivered as the task's
    /// `extensions`, at 1 MiB as serialized, before anything is sent
    /// (decision 20); a larger one refuses the launch.
    pub(super) fn cap_direct_remote_extensions(
        base_url: &str,
        request: &mut ah_rest_api_contract::CreateTaskRequest,
    ) -> anyhow::Result<()> {
        request.extensions = ah_extensions::handoff::remote_rest_handoff_extensions(
            base_url,
            request.extensions.as_ref(),
        )?;
        Ok(())
    }
}
