// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Requests for a daemon whose reverse stream another hub replica holds —
//! `specs/Durable-Execution-State-and-HA.md` § 4, "Requests for a connection
//! another hub replica holds", milestone FHA-M9 of
//! `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org` (gap G2).
//!
//! On a hub of several replicas a daemon's reverse stream ends on one of them.
//! This module makes the others reach it:
//!
//! - **Presence rows.** [`ReplicaPeers`] records each stream opened here in
//!   `daemon_channels` ([`ah_local_db::DaemonChannelStore`]), renews the rows
//!   of the streams it holds at the node lease's cadence, and deletes a row
//!   when its stream ends.
//! - **Forwarding.** A request for a daemon with no stream here goes to the
//!   replica the live row names, at the endpoint it registered in
//!   `server_nodes`, over mutual TLS ([`InternalTls`]); that replica serves it
//!   on its own stream ([`internal_router`]) and returns the daemon's answer.
//!   When the named replica no longer holds the stream, the row is read again
//!   and the request retried once.
//! - **Answers.** A daemon may post its answer to any replica. The request id
//!   names the replica awaiting it ([`crate::daemon_channel::request_node`]),
//!   and the answer is forwarded there with the device the posting request
//!   authenticated as; that replica accepts it only from the device the
//!   request was sent to.
//!
//! **What a replica trusts.** The internal routes are served only on the
//! internal listener, to a peer presenting a certificate the deployment's
//! internal CA signed; the public listener has none of them. A forwarded
//! request carries the organization and device it is for, which the serving
//! replica scopes exactly as a local request: it serves only its own stream of
//! that `(org_id, device_id)`, and a request about a session is served only
//! when the database says that session is that device's direct session.

use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{AnyPool, DaemonChannelStore, ServerNodeStore};
use ah_rest_api_contract::DaemonDiffAnswer;
use anyhow::{Context, Result};
use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::daemon_channel::{ChannelError, DaemonChannelRequest, DaemonChannels, PeerChannels};
use crate::state::AppState;

/// The path a peer forwards a daemon request to.
pub const FORWARD_REQUEST_PATH: &str = "/internal/v1/daemon-channel/request";
/// The path a peer forwards a daemon's answer to.
pub const FORWARD_ANSWER_PATH: &str = "/internal/v1/daemon-channel/answer";

/// How much longer than the daemon's own answer timeout a forwarded request
/// may take: the hop and the serving replica's bookkeeping.
const FORWARD_SLACK: Duration = Duration::from_secs(5);

/// The mutual-TLS material of a replica's internal endpoint: the server side
/// of its listener, which requires a client certificate the deployment's CA
/// signed, and the client it forwards with, which presents its own
/// certificate and trusts only that CA.
pub struct InternalTls {
    pub server: Arc<rustls::ServerConfig>,
    pub client: reqwest::Client,
}

impl InternalTls {
    /// Build both sides from PEM: this replica's certificate chain and key,
    /// and the deployment's internal CA.
    pub fn from_pem(cert_chain_pem: &[u8], key_pem: &[u8], ca_pem: &[u8]) -> Result<Self> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let certs = rustls_pemfile::certs(&mut &cert_chain_pem[..])
            .collect::<std::result::Result<Vec<_>, _>>()
            .context("parse the internal certificate chain")?;
        anyhow::ensure!(
            !certs.is_empty(),
            "the internal certificate file holds no certificate"
        );
        let key = rustls_pemfile::private_key(&mut &key_pem[..])
            .context("parse the internal key")?
            .context("the internal key file holds no private key")?;
        let mut roots = rustls::RootCertStore::empty();
        for ca in rustls_pemfile::certs(&mut &ca_pem[..]) {
            roots.add(ca.context("parse the internal CA")?).context("add the internal CA")?;
        }
        anyhow::ensure!(
            !roots.is_empty(),
            "the internal CA file holds no certificate"
        );
        let roots = Arc::new(roots);

        let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
            roots.clone(),
            provider.clone(),
        )
        .build()
        .context("build the internal client-certificate verifier")?;
        let mut server = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .context("internal TLS protocol versions")?
            .with_client_cert_verifier(verifier)
            .with_single_cert(certs.clone(), key.clone_key())
            .context("the internal certificate and key do not match")?;
        server.alpn_protocols = vec![b"http/1.1".to_vec()];

        let client_tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("internal TLS protocol versions")?
            .with_root_certificates(roots)
            .with_client_auth_cert(certs, key)
            .context("the internal certificate and key do not match")?;
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(client_tls)
            .build()
            .context("build the internal forwarding client")?;
        Ok(Self {
            server: Arc::new(server),
            client,
        })
    }
}

/// A request one replica forwards to the replica holding the daemon's stream.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForwardedRequest {
    pub org_id: String,
    pub device_id: String,
    pub request: DaemonChannelRequest,
}

/// How the serving replica answered a forwarded request.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "camelCase")]
pub enum ForwardOutcome {
    /// The daemon's answer.
    Answer { answer: DaemonDiffAnswer },
    /// The serving replica holds no stream of the daemon (it moved).
    NotHere,
    /// The daemon did not answer in time.
    NoAnswer,
    /// The daemon's answer could not be read.
    Malformed { reason: String },
    /// The request is not about that device's session.
    Refused,
}

/// A daemon's answer one replica forwards to the replica awaiting it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForwardedAnswer {
    pub org_id: String,
    pub device_id: String,
    pub request_id: String,
    pub answer: DaemonDiffAnswer,
}

/// Whether the awaiting replica took a forwarded answer.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerDelivery {
    pub delivered: bool,
}

/// This replica as one of several: the [`PeerChannels`] it installs in its
/// [`DaemonChannels`].
pub struct ReplicaPeers {
    node_id: String,
    pool: AnyPool,
    client: reqwest::Client,
    node_lease_ttl_secs: i64,
}

impl ReplicaPeers {
    pub fn new(
        node_id: String,
        pool: AnyPool,
        client: reqwest::Client,
        node_lease_ttl_secs: i64,
    ) -> Arc<Self> {
        Arc::new(Self {
            node_id,
            pool,
            client,
            node_lease_ttl_secs,
        })
    }

    /// Renew, every `interval`, the presence rows of the streams `channels`
    /// holds, for as long as the process runs.
    pub fn spawn_renewal(self: &Arc<Self>, channels: Arc<DaemonChannels>, interval: Duration) {
        let peers = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                let store = DaemonChannelStore::new(&peers.pool);
                for (org_id, device_id, generation) in channels.live_streams() {
                    match store
                        .renew(
                            &org_id,
                            &device_id,
                            &peers.node_id,
                            generation_column(generation),
                            peers.node_lease_ttl_secs,
                        )
                        .await
                    {
                        Ok(true) => {}
                        Ok(false) => info!(
                            component = "daemon-channel",
                            event = "daemon_channel_row_replaced",
                            origin_device_id = %device_id,
                            generation,
                            "a newer stream of this daemon holds its presence row"
                        ),
                        Err(error) => warn!(
                            component = "daemon-channel",
                            origin_device_id = %device_id,
                            %error,
                            "renewing a daemon stream's presence row failed"
                        ),
                    }
                }
            }
        });
    }

    /// The internal endpoint of the replica holding `device_id`'s stream,
    /// with that replica's id, when its row and its node lease are live and
    /// it is not this replica.
    async fn holder(&self, org_id: &str, device_id: &str) -> Result<Option<(String, String)>> {
        let Some(owner) = DaemonChannelStore::new(&self.pool)
            .live_owner(org_id, device_id)
            .await
            .context("read the daemon's presence row")?
        else {
            return Ok(None);
        };
        if owner.owner_node == self.node_id {
            // The row says here, but the stream is gone: it closed or this
            // process restarted, and the row has yet to expire.
            return Ok(None);
        }
        Ok(ServerNodeStore::new(&self.pool)
            .live_endpoint(&owner.owner_node, self.node_lease_ttl_secs)
            .await
            .context("read the holding replica's endpoint")?
            .map(|endpoint| (owner.owner_node, endpoint)))
    }

    async fn forward_once(
        &self,
        endpoint: &str,
        org_id: &str,
        device_id: &str,
        request: &DaemonChannelRequest,
    ) -> Result<ForwardOutcome, ChannelError> {
        let timeout = crate::daemon_channel::answer_timeout(request) + FORWARD_SLACK;
        let response = self
            .client
            .post(format!(
                "{}{FORWARD_REQUEST_PATH}",
                endpoint.trim_end_matches('/')
            ))
            .timeout(timeout)
            .json(&ForwardedRequest {
                org_id: org_id.to_string(),
                device_id: device_id.to_string(),
                request: request.clone(),
            })
            .send()
            .await
            .map_err(|error| {
                warn!(
                    component = "daemon-channel",
                    origin_device_id = %device_id,
                    %error,
                    "forwarding a daemon request to its replica failed"
                );
                ChannelError::OriginUnreachable
            })?;
        if !response.status().is_success() {
            warn!(
                component = "daemon-channel",
                origin_device_id = %device_id,
                status = %response.status(),
                "the holding replica refused a forwarded daemon request"
            );
            return Err(ChannelError::OriginUnreachable);
        }
        response.json::<ForwardOutcome>().await.map_err(|error| {
            ChannelError::Malformed(format!("the holding replica's answer: {error}"))
        })
    }
}

/// The `generation` column holds a replica's in-process stream counter.
fn generation_column(generation: u64) -> i64 {
    i64::try_from(generation).unwrap_or(i64::MAX)
}

#[async_trait::async_trait]
impl PeerChannels for ReplicaPeers {
    fn node_id(&self) -> &str {
        &self.node_id
    }

    async fn forward_json(
        &self,
        org_id: &str,
        device_id: &str,
        request: DaemonChannelRequest,
    ) -> Result<DaemonDiffAnswer, ChannelError> {
        let mut tried: Option<String> = None;
        // At most two tries: the second only when the stream moved to another
        // replica between the read of its row and the forward.
        for _ in 0..2 {
            let holder = self.holder(org_id, device_id).await.map_err(|error| {
                warn!(component = "daemon-channel", %error, "finding a daemon's replica failed");
                ChannelError::OriginUnreachable
            })?;
            let Some((node, endpoint)) = holder else {
                return Err(ChannelError::OriginUnreachable);
            };
            if tried.as_deref() == Some(node.as_str()) {
                return Err(ChannelError::OriginUnreachable);
            }
            match self.forward_once(&endpoint, org_id, device_id, &request).await? {
                ForwardOutcome::Answer { answer } => return Ok(answer),
                ForwardOutcome::NoAnswer => return Err(ChannelError::NoAnswer),
                ForwardOutcome::Malformed { reason } => {
                    return Err(ChannelError::Malformed(reason));
                }
                ForwardOutcome::Refused => return Err(ChannelError::OriginUnreachable),
                ForwardOutcome::NotHere => tried = Some(node),
            }
        }
        Err(ChannelError::OriginUnreachable)
    }

    async fn forward_answer(
        &self,
        node: &str,
        org_id: &str,
        device_id: &str,
        request_id: &str,
        answer: DaemonDiffAnswer,
    ) -> Result<bool, ChannelError> {
        let Some(endpoint) = ServerNodeStore::new(&self.pool)
            .live_endpoint(node, self.node_lease_ttl_secs)
            .await
            .map_err(|_| ChannelError::OriginUnreachable)?
        else {
            // The awaiting replica is gone, and its request with it.
            return Ok(false);
        };
        let response = self
            .client
            .post(format!(
                "{}{FORWARD_ANSWER_PATH}",
                endpoint.trim_end_matches('/')
            ))
            .timeout(Duration::from_secs(10))
            .json(&ForwardedAnswer {
                org_id: org_id.to_string(),
                device_id: device_id.to_string(),
                request_id: request_id.to_string(),
                answer,
            })
            .send()
            .await
            .map_err(|_| ChannelError::OriginUnreachable)?;
        if !response.status().is_success() {
            return Err(ChannelError::OriginUnreachable);
        }
        Ok(response
            .json::<AnswerDelivery>()
            .await
            .map(|delivery| delivery.delivered)
            .unwrap_or(false))
    }

    fn stream_opened(&self, org_id: &str, device_id: &str, generation: u64) {
        let store = DaemonChannelStore::new(&self.pool);
        let (org_id, device_id, node) = (
            org_id.to_string(),
            device_id.to_string(),
            self.node_id.clone(),
        );
        let ttl = self.node_lease_ttl_secs;
        tokio::spawn(async move {
            if let Err(error) = store
                .open(
                    &org_id,
                    &device_id,
                    &node,
                    generation_column(generation),
                    ttl,
                )
                .await
            {
                warn!(
                    component = "daemon-channel",
                    origin_device_id = %device_id,
                    %error,
                    "recording a daemon stream's presence row failed; peers cannot reach it \
                     until the next renewal"
                );
            }
        });
    }

    fn stream_closed(&self, org_id: &str, device_id: &str, generation: u64) {
        let store = DaemonChannelStore::new(&self.pool);
        let (org_id, device_id, node) = (
            org_id.to_string(),
            device_id.to_string(),
            self.node_id.clone(),
        );
        tokio::spawn(async move {
            if let Err(error) =
                store.close(&org_id, &device_id, &node, generation_column(generation)).await
            {
                warn!(
                    component = "daemon-channel",
                    origin_device_id = %device_id,
                    %error,
                    "deleting a daemon stream's presence row failed; it expires with its lease"
                );
            }
        });
    }
}

/// The routes a replica serves its peers on its internal listener only.
pub fn internal_router(state: AppState) -> Router {
    Router::new()
        .route(FORWARD_REQUEST_PATH, post(serve_forwarded_request))
        .route(FORWARD_ANSWER_PATH, post(serve_forwarded_answer))
        .with_state(state)
}

/// A peer's request for a daemon whose stream this replica holds.
async fn serve_forwarded_request(
    State(state): State<AppState>,
    Json(forwarded): Json<ForwardedRequest>,
) -> Json<ForwardOutcome> {
    let ForwardedRequest {
        org_id,
        device_id,
        request,
    } = forwarded;
    // Scoped as a local request: only a session the database says is this
    // device's direct session in this organization. A deletion notice is the
    // exception: the hub deleted the session's row already, and the daemon
    // itself deletes only a session it uploaded to this server
    // (specs/Auto-Daemonization.md § Daemon as local proxy, item 6), so a
    // notice can never delete another device's session.
    let checked_session = match &request {
        DaemonChannelRequest::SessionDeleted { .. } => None,
        other => other.session_id(),
    };
    if let Some(session_id) = checked_session {
        match crate::handlers::direct_sessions::direct_session_in_org(&state, &org_id, session_id)
            .await
        {
            Ok(Some(row)) if row.origin_device_id == device_id => {}
            Ok(_) => {
                warn!(
                    component = "daemon-channel",
                    origin_device_id = %device_id,
                    session_id,
                    "a forwarded request names a session that is not this device's; refused"
                );
                return Json(ForwardOutcome::Refused);
            }
            Err(error) => {
                warn!(component = "daemon-channel", %error, "checking a forwarded request failed");
                return Json(ForwardOutcome::Refused);
            }
        }
    }
    Json(
        match state.daemon_channels.request_json_here(&org_id, &device_id, request).await {
            Ok(answer) => ForwardOutcome::Answer { answer },
            Err(ChannelError::OriginUnreachable) => ForwardOutcome::NotHere,
            Err(ChannelError::NoAnswer) => ForwardOutcome::NoAnswer,
            Err(ChannelError::Malformed(reason)) => ForwardOutcome::Malformed { reason },
        },
    )
}

/// A daemon's answer a peer received for a request this replica awaits.
async fn serve_forwarded_answer(
    State(state): State<AppState>,
    Json(forwarded): Json<ForwardedAnswer>,
) -> Json<AnswerDelivery> {
    // `answer_json` accepts it only when this request id was issued to this
    // `(org_id, device_id)` and is still pending.
    let delivered = state.daemon_channels.answer_json(
        &forwarded.org_id,
        &forwarded.device_id,
        &forwarded.request_id,
        forwarded.answer,
    );
    if !delivered {
        warn!(
            component = "daemon-channel",
            origin_device_id = %forwarded.device_id,
            "a forwarded answer matches no request awaited from that device; refused"
        );
    }
    Json(AnswerDelivery { delivered })
}
