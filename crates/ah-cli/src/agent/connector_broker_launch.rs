// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session's **SaaS connector egress broker** at launch (Department SaaS
//! Connectors M7d; `specs/Department-SaaS-Connectors.md` § "Credential Vault
//! Acquisition and Egress Brokering").
//!
//! Operator decision F (2026-11-15) chose the launcher broker: `ah agent start`
//! runs one broker per session, in its own process, outside the sandbox and
//! under the launcher's uid. Decision G makes every connector credential
//! brokered. This module is the launch's half of that:
//!
//! 1. bind exactly the session's connector credentials, each under the vault
//!    service its manifest declares (decision H), from the unlocked vault
//!    (`broker_bridge::load_connector_relay`, a session's binding table, which
//!    binds no `[[executor_credentials]]`), refusing the launch if one is
//!    not sealed or its sealed hosts share none with the manifest's;
//! 2. start the M7c broker (`llm_api_proxy::connector_broker`) on a loopback
//!    port with a fresh per-session CA and proxy secret, refusing the launch if
//!    it cannot start;
//! 3. write the CA certificate (never its key) under the session's isolated
//!    home, and hand the launch the [`ConnectorBrokerAccess`] its connectors'
//!    servers are given;
//! 4. stop the broker, and remove the CA file, when the session ends (the
//!    [`SessionConnectorBroker`] is held by the session's teardown guard).
//!
//! All of it runs before anything of the launch is materialized, so a refusal
//! leaves nothing behind.
//!
//! **Who may reach the listener.** The listener is on the host's loopback.
//! Two things keep it to the session: a sandboxed session reaches the host's
//! loopback only through its uplink and only on the ports its launch names
//! (the broker's own port is named for this session alone, so another
//! session's sandbox cannot reach it), and every connection must present the
//! session's proxy secret (`ProxySecret`), which only the session's connector
//! servers are given, so a process of another uid on the host cannot use it
//! either.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use ah_vault::Vault;
use anyhow::{Context, Result};
use llm_api_proxy::connector_broker::{ConnectorBrokerConfig, ConnectorEgressBroker, RelayHandle};

use crate::agent::extensions_launch::{
    ConnectorBrokerAccess, ResolvedExtension, is_credentialed_connector,
};
use crate::credentials::service_credentials::broker_bridge::{
    BindingTable, ConnectorBindingSpec, connector_binding_specs, load_binding_table,
};

/// The directory under the session's isolated home that holds the broker's
/// CA certificate (`<home>/.ah/connector-broker/ca.pem`).
pub fn broker_ca_dir(home_dir: &Path) -> PathBuf {
    home_dir.join(".ah").join("connector-broker")
}

/// The session's running egress broker. Dropping it stops the broker (its
/// accept loop is aborted, and the relay thread ends with its last handle)
/// and removes the CA directory.
pub struct SessionConnectorBroker {
    task: tokio::task::JoinHandle<()>,
    port: u16,
    access: ConnectorBrokerAccess,
    ca_dir: PathBuf,
    relay: RelayHandle,
}

impl std::fmt::Debug for SessionConnectorBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionConnectorBroker")
            .field("port", &self.port)
            .field("ca_dir", &self.ca_dir)
            .finish_non_exhaustive()
    }
}

impl SessionConnectorBroker {
    /// What the connectors' servers are given.
    pub fn access(&self) -> &ConnectorBrokerAccess {
        &self.access
    }

    /// The listener's port on the host's loopback: the one host port a
    /// sandboxed session is let reach for it.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The relay's handle, for its counters (never a secret).
    pub fn relay(&self) -> RelayHandle {
        self.relay.clone()
    }
}

impl Drop for SessionConnectorBroker {
    fn drop(&mut self) {
        self.task.abort();
        match std::fs::remove_dir_all(&self.ca_dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                target: "ah::agent::extensions",
                dir = %self.ca_dir.display(),
                error = %error,
                "Failed to remove the connector broker's CA directory"
            ),
        }
        tracing::info!(target: "ah::agent::extensions", port = self.port, "Connector egress broker stopped");
    }
}

/// Start the session's egress broker for the credentialed connectors among
/// `resolved`, or return `None` (opening no vault) when there are none.
///
/// `open_vault` yields the unlocked vault the bindings are loaded from; the
/// broker keeps it to re-seal a refreshed OAuth token. `config` is the
/// broker's listener, per-session CA, proxy secret and upstream
/// ([`ConnectorBrokerConfig::for_session`] in production). The CA certificate
/// is written to `ca_dir`. `reach` is the address the session's processes
/// dial for the host's loopback (a sandbox's uplink host address), or `None`
/// for the listener's own address.
///
/// Every failure refuses the launch, naming the connector and credential when
/// one is at fault: a credential without a declared service or declared
/// twice, one not sealed in the vault, one whose sealed hosts share none with
/// the manifest's, and a broker that cannot start.
pub async fn start_session_connector_broker(
    resolved: &[ResolvedExtension],
    open_vault: impl FnOnce() -> Result<Vault>,
    config: ConnectorBrokerConfig,
    ca_dir: &Path,
    reach: Option<IpAddr>,
) -> Result<Option<SessionConnectorBroker>> {
    let connectors: Vec<&ResolvedExtension> = resolved
        .iter()
        .filter(|item| is_credentialed_connector(&item.extra.manifest))
        .collect();
    if connectors.is_empty() {
        return Ok(None);
    }
    let specs = connector_binding_specs(connectors.iter().map(|item| &item.extra.manifest))
        .context("refusing to launch: the connectors' credentials cannot be brokered")?;
    let names: Vec<&str> = connectors.iter().map(|item| item.extra.name()).collect();
    start_connector_broker(
        &specs,
        BindingTable::Session,
        &names,
        open_vault,
        config,
        ca_dir,
        reach,
    )
    .await
    .context("refusing to launch")
    .map(Some)
}

/// Start an egress broker serving exactly `specs` (bound from the vault
/// `open_vault` yields into a `table` broker, which refuses a spec of a kind it
/// does not bind), for the connectors `connectors` (named in the log),
/// with its CA certificate written to `ca_dir`. `reach` is the address its
/// clients dial for the host's loopback, or `None` for the listener's own.
///
/// The shared core of the session's broker
/// ([`start_session_connector_broker`]) and the broker the approved-call
/// executor starts for one call (`crate::extensions::connector_call`, Department
/// SaaS Connectors M7e), which differ only in which credentials they bind: a
/// session's `[[credentials]]` ([`BindingTable::Session`]), or a connector's
/// `[[executor_credentials]]` ([`BindingTable::ApprovedCall`]).
/// A credential that cannot be bound, or a broker that cannot start, is an
/// error naming the connector and credential.
pub async fn start_connector_broker(
    specs: &[ConnectorBindingSpec],
    table: BindingTable,
    connectors: &[&str],
    open_vault: impl FnOnce() -> Result<Vault>,
    config: ConnectorBrokerConfig,
    ca_dir: &Path,
    reach: Option<IpAddr>,
) -> Result<SessionConnectorBroker> {
    let vault = open_vault()?;
    let (relay, tokens) = load_binding_table(vault, specs, table)?;
    let broker = ConnectorEgressBroker::bind(config, relay, tokens)
        .await
        .context("the connector egress broker could not start")?;
    let addr = broker.local_addr()?;
    let ca_file = broker.write_ca_cert(ca_dir).with_context(|| {
        format!(
            "the connector egress broker's CA could not be written under {}",
            ca_dir.display()
        )
    })?;
    let access = ConnectorBrokerAccess {
        proxy_url: broker.proxy_url_via(reach.unwrap_or(addr.ip()), addr.port()),
        ca_file,
    };
    let relay = broker.relay();
    let task = tokio::spawn(async move {
        if let Err(error) = broker.run().await {
            tracing::warn!(
                target: "ah::agent::extensions",
                error = %format!("{error:#}"),
                "The connector egress broker stopped serving"
            );
        }
    });
    tracing::info!(
        target: "ah::agent::extensions",
        port = addr.port(),
        connectors = ?connectors,
        bindings = specs.len(),
        "Connector egress broker started"
    );
    Ok(SessionConnectorBroker {
        task,
        port: addr.port(),
        access,
        ca_dir: ca_dir.to_path_buf(),
        relay,
    })
}
