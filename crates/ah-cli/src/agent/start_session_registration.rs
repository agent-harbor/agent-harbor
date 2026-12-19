// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The launcher's registration of its session's connector record with the
//! REST server that placed the session, before the agent starts (platform
//! `specs/Third-Party-Web-Integration.md` § "Department SaaS connector hosts
//! through the out-of-uid broker", rule 5 first bullet and decision 21;
//! Department SaaS Connectors M8 slice E2b).
//!
//! The record is the session's trust class, its third-party grant marker and
//! its frozen connector binding list: the session and executor credentials of
//! every connector of the launch's effective Extension set and of the
//! connectors a REST server's task launch handed over. The server keeps it
//! once and never changes it; an approved call of the session binds only from
//! it (rule 9).
//!
//! The server that placed the session minted the session's single-use
//! registration token and handed it to this process over the launch secrets
//! (`ah_proc_contain::launch_secrets::SessionRegistration`), never the
//! environment, the command line or a file. The token alone authenticates the
//! registration, and the server accepts it once.
//!
//! `AgentStartArgs::run` calls the two steps here at two points:
//!
//! 1. [`AgentStartArgs::refuse_unregistrable_third_party_launch`] right after
//!    the launch's other pure refusals, before any side effect: under a
//!    third-party grant a launch that holds no token, which includes an
//!    `ah agent start` a person runs directly, is refused there.
//! 2. [`AgentStartArgs::register_session_connector_record`] after every
//!    re-run of the launcher (the delegated cgroup scope, a branch view),
//!    which each receive the unspent token, and before the launch starts any
//!    process of the session: the token is taken out of this process and
//!    spent. Under a third-party grant a registration that fails (the server
//!    is unreachable or refuses) refuses the launch. Without a grant the
//!    launch goes on: such a session's approved calls on a trusted-local
//!    server are a trusted session's whether or not it is registered
//!    (decision 22).
//!
//! This lives beside `start.rs` rather than in it to keep `start.rs` under the
//! repository's 1 MiB per-file limit, as `start_direct_remote_extensions.rs`
//! does.

use std::time::Duration;

use ah_config_types::session_trust::{
    SessionTrustClass, ThirdPartyGrantPresence, third_party_grant_presence_from_env,
};
use ah_extensions::approved_call::{
    SessionConnectorRecord, SessionConnectorRecordRegistration, SessionTrustClassId,
    session_connector_record_route,
};
use ah_proc_contain::launch_secrets::{self, SessionRegistration};

use super::AgentStartArgs;

/// The refusal id of a launch under a third-party grant that holds no
/// registration token.
pub(crate) const REGISTRATION_TOKEN_MISSING: &str = "session_registration_token_missing";

/// The refusal id of a launch under a third-party grant whose registration
/// failed.
pub(crate) const REGISTRATION_FAILED: &str = "session_registration_failed";

/// How long the launcher waits for the server's answer.
const REGISTRATION_TIMEOUT: Duration = Duration::from_secs(30);

/// Whether this launch carries the third-party grant marker.
fn under_third_party_grant() -> bool {
    third_party_grant_presence_from_env() == ThirdPartyGrantPresence::Present
}

impl AgentStartArgs {
    /// Refuse, before any side effect, a launch under a third-party grant that
    /// holds no registration token: it could never register its record. A
    /// launch without a grant is not affected.
    pub(crate) fn refuse_unregistrable_third_party_launch(&self) -> anyhow::Result<()> {
        if under_third_party_grant() && !launch_secrets::holds_session_registration() {
            anyhow::bail!(
                "{REGISTRATION_TOKEN_MISSING}: refusing to launch under a third-party grant \
                 (AH_THIRD_PARTY_GRANT): this launch holds no session registration token, so it \
                 cannot register the session's connector record before the agent starts. A \
                 session under a third-party grant is started by an Agent Harbor server, which \
                 hands its launcher the token, never by running `ah agent start` directly \
                 (Third-Party-Web-Integration.md, connector hosts rule 5, decision 21)."
            );
        }
        Ok(())
    }

    /// Register the session's connector record with the server that minted
    /// this launch's registration token, spending the token. A launch that
    /// holds none registers nothing. Under a third-party grant a missing
    /// token or a failed registration refuses the launch; otherwise a failure
    /// is logged and the launch goes on.
    pub(crate) async fn register_session_connector_record(&self) -> anyhow::Result<()> {
        let grant = under_third_party_grant();
        let Some(registration) = launch_secrets::take_session_registration() else {
            // Checked before any side effect too; kept here so this step
            // never lets an unregistered third-party launch through on its own.
            return self.refuse_unregistrable_third_party_launch();
        };
        let outcome = match self.session_connector_record(grant) {
            Ok(record) => register(&registration, record).await,
            Err(error) => Err(error.context("computing the session's frozen binding list")),
        };
        match outcome {
            Ok(()) => {
                tracing::info!(
                    target: "ah_audit",
                    event = "session_connector_record_registered",
                    session_id = %registration.session_id,
                    third_party_grant = grant,
                    "registered the session's connector record before the agent starts"
                );
                Ok(())
            }
            Err(error) if grant => Err(anyhow::anyhow!(
                "{REGISTRATION_FAILED}: refusing to launch under a third-party grant \
                 (AH_THIRD_PARTY_GRANT): the session's connector record could not be registered \
                 with {} before the agent starts (Third-Party-Web-Integration.md, connector \
                 hosts rule 5, decision 21): {error:#}",
                registration.server_url
            )),
            Err(error) => {
                tracing::warn!(
                    session_id = %registration.session_id,
                    "the session's connector record was not registered; the session runs \
                     unregistered, as a trusted-local session: {error:#}"
                );
                Ok(())
            }
        }
    }

    /// The record this launch registers: its trust class and grant marker,
    /// and the frozen binding list of its effective connectors and of those a
    /// REST server's task launch handed over.
    fn session_connector_record(&self, grant: bool) -> anyhow::Result<SessionConnectorRecord> {
        use ah_extensions::connector_binding::{connector_binding_specs, executor_binding_specs};
        let resolved = self
            .resolve_effective_extras()?
            .map(|(_, _, resolved, _)| resolved)
            .unwrap_or_default();
        let handed_off = crate::agent::extensions_launch::handed_off_connectors()?;
        let manifests: Vec<_> = resolved
            .iter()
            .chain(handed_off.iter())
            .map(|item| &item.extra.manifest)
            .collect();
        let mut frozen_bindings = connector_binding_specs(manifests.iter().copied())?;
        frozen_bindings.extend(executor_binding_specs(manifests.iter().copied())?);
        let presence = if grant {
            ThirdPartyGrantPresence::Present
        } else {
            ThirdPartyGrantPresence::Absent
        };
        let trust_class = match SessionTrustClass::for_session(presence) {
            SessionTrustClass::TrustedLocal(_) => SessionTrustClassId::TrustedLocal,
            SessionTrustClass::ThirdPartyNoStore(_) => SessionTrustClassId::ThirdPartyNoStore,
        };
        Ok(SessionConnectorRecord {
            trust_class,
            third_party_grant: grant,
            frozen_bindings,
        })
    }
}

/// `POST {server}/sessions/{id}/connector-record` with the token and the
/// record. Only `201 Created` registers; anything else is the reason it did
/// not.
async fn register(
    registration: &SessionRegistration,
    record: SessionConnectorRecord,
) -> anyhow::Result<()> {
    let url = format!(
        "{}{}",
        registration.server_url.trim_end_matches('/'),
        session_connector_record_route(&registration.session_id)
    );
    let body = SessionConnectorRecordRegistration {
        registration_token: registration.token.clone(),
        record,
    };
    let client = reqwest::Client::builder().timeout(REGISTRATION_TIMEOUT).build()?;
    let response = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|error| anyhow::anyhow!("the server did not answer at {url}: {error}"))?;
    let status = response.status();
    if status == reqwest::StatusCode::CREATED {
        return Ok(());
    }
    let detail = response.text().await.unwrap_or_default();
    anyhow::bail!(
        "the server refused the registration ({status}): {}",
        detail.chars().take(512).collect::<String>()
    )
}
