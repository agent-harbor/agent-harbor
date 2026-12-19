// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a launch's transparent-capture wrapper records limits with
//! (Account Limits Dashboard AL2b/AL2c): the recording a launch resolves for
//! its capture wrapper, and this device's id for the proxy's observations.
//!
//! `AgentStartArgs::run` calls these while it builds the launch; they live
//! here to keep `start.rs` within the repository's file-size limit.

use super::*;

impl AgentStartArgs {
    /// What this launch's transparent-capture wrapper records limits with
    /// (Account Limits Dashboard AL2b, spec § "Rank 1: passive recording in
    /// the proxy"): the daemon database this launch resolved, this device's
    /// id ([`Self::proxy_limit_device_id`], the one the base-URL path uses)
    /// and `projected_account`, the stored account whose registry credential
    /// [`Self::build_agent_config_projecting`] projected into the agent's
    /// home, for `agent_software`. An account picked by selection (no
    /// `--account`: a policy, the highest remaining limit, a continuation's
    /// re-binding) is projected, and so recorded, exactly as a named one.
    ///
    /// `None` — nothing is recorded — without a projected account: an
    /// environment-credential launch (a host-home launch on the host login
    /// included), and an implicit account whose unreadable credential fell
    /// back to the environment's or the host login, present a credential
    /// Agent Harbor cannot name. A
    /// launch that is not capture-wrapped never uses the recording, so its
    /// device id is not resolved either.
    ///
    /// A launch on the host records into the daemon database (sink (a)). A
    /// sandboxed launch runs its capture wrapper inside the sandbox, where
    /// every profile hides `daemon.sqlite` (`specs/Sensitive-Data-Sources.md`
    /// § "The sandbox removes every other path"), so on Linux and macOS it
    /// posts to the daemon's ingest route instead (sink (b), milestone AL2c)
    /// with a limit-ingest token the daemon mints for it; on Linux that token
    /// lives on a control connection this launch holds in
    /// `launch_affinity.account_limits_ingest_lease`, so it dies with the
    /// launch. A devcontainer or VM has no route to this host's session
    /// listener and records nothing, rather than writing behind a mask.
    pub(super) async fn account_limits_recording_for_launch(
        &mut self,
        agent_software: AgentSoftware,
        projected_account: Option<&str>,
    ) -> Option<crate::agent_launchers::AccountLimitsRecording> {
        if !self.request_capture_should_wrap_agent(agent_software) {
            return None;
        }
        match self.execution_target() {
            // Sink (a): the wrapper runs on the host and writes the daemon
            // database (milestone AL2b).
            ExecutionTarget::Host => {
                // RA-M1b S3: while a daemon answers it commits the proxy's
                // observations (the capability it mints); without one the
                // wrapper writes the database itself, as before.
                let session_id = self
                    .session_id
                    .clone()
                    .unwrap_or_else(|| format!("agent-start-{}", uuid::Uuid::new_v4()));
                let lease = std::sync::Mutex::new(None);
                let recording =
                    crate::agent_launchers::AccountLimitsRecording::for_launch_via_daemon(
                        agent_software,
                        projected_account,
                        self.launch_affinity.daemon_database.as_deref(),
                        |account| async {
                            match mint_limit_ingest_capability(
                                session_id,
                                account,
                                LIMIT_INGEST_BIND_TO_CONNECTION,
                            )
                            .await
                            {
                                LimitIngestMint::Minted(capability, connection) => {
                                    if let Ok(mut slot) = lease.lock() {
                                        *slot = connection;
                                    }
                                    crate::agent_launchers::CapabilityAnswer::Minted(capability)
                                }
                                LimitIngestMint::NotReached => {
                                    crate::agent_launchers::CapabilityAnswer::NotReached
                                }
                                LimitIngestMint::Refused => {
                                    crate::agent_launchers::CapabilityAnswer::Refused
                                }
                            }
                        },
                        Self::proxy_limit_device_id,
                    )
                    .await;
                // Held for as long as this launch runs; dropped with it.
                self.launch_affinity.account_limits_ingest_lease =
                    lease.into_inner().ok().flatten();
                // AL22: the wrapper on the host also reports breakage over the
                // daemon's outbox route, while reporting is on.
                if recording.is_some() {
                    self.launch_affinity.breakage_outbox_lease =
                        crate::breakage_reports_cmd::breakage_outbox_lease_for_launch().await;
                }
                recording
            }
            // Sink (b): the wrapper runs inside the sandbox, which hides
            // `daemon.sqlite` (SDS1), so it posts to the daemon's session
            // listener instead (milestone AL2c). The Linux arm carries the
            // listener across the sandbox as it carries the session's own
            // (SDS5), and the macOS arm passes the wrapper's environment
            // through unchanged.
            ExecutionTarget::LocalSandbox
                if cfg!(any(target_os = "linux", target_os = "macos")) =>
            {
                let session_id = self
                    .session_id
                    .clone()
                    .unwrap_or_else(|| format!("agent-start-{}", uuid::Uuid::new_v4()));
                let lease = std::sync::Mutex::new(None);
                let recording =
                    crate::agent_launchers::AccountLimitsRecording::for_session_listener(
                        agent_software,
                        projected_account,
                        |account| async {
                            let LimitIngestMint::Minted(capability, connection) =
                                mint_limit_ingest_capability(
                                    session_id,
                                    account,
                                    LIMIT_INGEST_BIND_TO_CONNECTION,
                                )
                                .await
                            else {
                                return None;
                            };
                            if let Ok(mut slot) = lease.lock() {
                                *slot = connection;
                            }
                            Some(capability)
                        },
                        Self::proxy_limit_device_id,
                    )
                    .await;
                // Held for as long as this launch runs; dropped with it.
                self.launch_affinity.account_limits_ingest_lease =
                    lease.into_inner().ok().flatten();
                recording
            }
            target => {
                // A devcontainer or VM runs the wrapper away from this host's
                // loopback session listener (and the Windows sandbox has no
                // route to it), so such a launch records nothing.
                tracing::debug!(
                    agent = %agent_software,
                    target = ?target,
                    "account limits: this launch's capture wrapper reaches neither the daemon \
                     database nor its session listener, so it records no limits"
                );
                None
            }
        }
    }

    /// Where this launch's capture wrapper records the organization refusal
    /// (`specs/Credentials-Management.md` § Accounts their organization
    /// refuses, rule 1), whatever happens to its limit recording: a wrapper
    /// on the host writes the device's credential store, a sandboxed one on
    /// Linux or macOS writes a marker in its capture directory, which the
    /// next launch imports. `None` without a capture wrapper, without a
    /// stored account (`projected_account`), without a resolvable store, or
    /// for a devcontainer or VM, whose wrapper's capture directory is not
    /// this host's. Resolved while the launch's environment still names the
    /// store (`AH_HOME`): it is scrubbed before the wrapper's command line is
    /// built.
    pub(super) fn account_health_for_launch(
        &self,
        agent_software: AgentSoftware,
        projected_account: Option<&str>,
    ) -> Option<crate::agent_launchers::LaunchAccountHealth> {
        if !self.request_capture_should_wrap_agent(agent_software) {
            return None;
        }
        let account = projected_account.map(str::trim).filter(|account| !account.is_empty())?;
        let credentials_dir = crate::agent_launchers::launch_credentials_dir()?;
        let target = match self.execution_target() {
            ExecutionTarget::Host => {
                crate::agent_launchers::LaunchHealthTarget::Store(credentials_dir)
            }
            ExecutionTarget::LocalSandbox
                if cfg!(any(target_os = "linux", target_os = "macos")) =>
            {
                crate::agent_launchers::LaunchHealthTarget::Marker { credentials_dir }
            }
            target => {
                tracing::debug!(
                    agent = %agent_software,
                    target = ?target,
                    "organization refusals: this launch's capture directory is not this host's, \
                     so its wrapper records none"
                );
                return None;
            }
        };
        Some(crate::agent_launchers::LaunchAccountHealth {
            agent: agent_software,
            account: account.to_string(),
            target,
        })
    }

    /// This device's id for the proxy's limit observations
    /// (`specs/Account-Limits-Dashboard.md` § Rank 1), or `None` when it
    /// cannot be resolved: the session then runs without passive limit
    /// recording, never without its proxy.
    pub(super) fn proxy_limit_device_id() -> Option<String> {
        let resolved = crate::config::load_config(None, None, None)
            .and_then(|config| crate::servers_proxy::this_device_id(&config));
        match resolved {
            Ok(device_id) => Some(device_id),
            Err(error) => {
                tracing::debug!(
                    error = %format!("{error:#}"),
                    "account limits: no device id, so the proxy records no limit headers"
                );
                None
            }
        }
    }
}
