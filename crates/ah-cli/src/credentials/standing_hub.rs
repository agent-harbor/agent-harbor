// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub this device shares its account standing records with
//! (`specs/Account-Onboarding.md` § Synchronised; the library side is
//! `ah_credentials::standing::share_standings`).
//!
//! The hub is the account-limits sync server: `credentials.account-limits.sync-server`
//! of the user configuration, a `[servers.<name>]` catalog entry, whose
//! credential (the device's account-limits client key) the custodian's limit
//! view already uses ([`crate::credentials::custodian_sync::write_view`]). The
//! exchange goes through that server's REST client, so the credential is
//! renewed after a `401` like every other REST call.

use ah_credentials::CredentialsConfig;
use ah_credentials::standing::{
    ACCOUNT_STANDINGS_PATH, AccountStandingsExchange, HubUnavailable, Sharing, StandingHub,
    share_standings,
};
use anyhow::{Context as _, Result};

use crate::config::ConfigResult;

/// [`StandingHub`] over the configured hub's REST client.
struct RestStandingHub {
    server: String,
    client: ah_rest_client::RestClient,
}

#[async_trait::async_trait]
impl StandingHub for RestStandingHub {
    async fn exchange(
        &self,
        outgoing: &AccountStandingsExchange,
    ) -> std::result::Result<AccountStandingsExchange, HubUnavailable> {
        let path = format!("/api/v1{ACCOUNT_STANDINGS_PATH}");
        let request = self.client.request_json_with_headers::<AccountStandingsExchange, _>(
            reqwest::Method::POST,
            &path,
            reqwest::header::HeaderMap::new(),
            Some(outgoing),
        );
        match tokio::time::timeout(ah_credentials::standing::HUB_EXCHANGE_TIMEOUT, request).await {
            Ok(Ok(answer)) => Ok(answer),
            // The client's error names the status and the server's problem
            // details, never the request's credential.
            Ok(Err(error)) => Err(HubUnavailable(format!("{}: {error}", self.server))),
            Err(_) => Err(HubUnavailable(format!("{} did not answer", self.server))),
        }
    }
}

/// Share the registry's standing records with the hub, and merge its answer
/// back. `Ok(None)` when the user configuration names no hub (the records
/// still travel between devices in the vault); a hub that cannot be reached
/// or whose access cannot be resolved is [`Sharing::NotYetShared`].
pub async fn share(cli: &ConfigResult, config: &CredentialsConfig) -> Result<Option<Sharing>> {
    let context = crate::server_access::ServerAccessContext::from_config_result(cli);
    let Some(server) =
        crate::daemon::account_limits_sync::configured_sync_server(&context.user_config_path)?
    else {
        return Ok(None);
    };
    let client = match crate::server_access::resolve_server_access(&server, &context)
        .and_then(|access| access.rest_client(ah_rest_client::AuthConfig::default()))
    {
        Ok(client) => client,
        Err(error) => {
            return Ok(Some(Sharing::NotYetShared {
                reason: format!("the hub {server} cannot be reached: {error:#}"),
            }));
        }
    };
    let hub = RestStandingHub { server, client };
    share_standings(config, &hub)
        .await
        .map(Some)
        .context("share the account standings with the hub")
}
