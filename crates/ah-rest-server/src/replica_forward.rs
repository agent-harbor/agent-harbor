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

use ah_connectivity::control_messages::{AttachSessionTerminal, ControlMessage};
use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use tokio::sync::{mpsc, oneshot};

use crate::daemon_channel::{
    AttachBody, AttachDelivery, AttachInput, AttachRefusal, ChannelError, DaemonChannelRequest,
    DaemonChannels, DirectAttachment, PeerChannels,
};
use crate::state::AppState;

/// The path a peer forwards a daemon request to.
pub const FORWARD_REQUEST_PATH: &str = "/internal/v1/daemon-channel/request";
/// The path a peer forwards a daemon's answer to.
pub const FORWARD_ANSWER_PATH: &str = "/internal/v1/daemon-channel/answer";

/// The path a peer forwards an attach to; the answer is the attachment's
/// stream, as the daemon sent it.
pub const FORWARD_ATTACH_PATH: &str = "/internal/v1/daemon-channel/attach";
/// The path a peer forwards an attached client's input to.
pub const FORWARD_ATTACH_INPUT_PATH: &str = "/internal/v1/daemon-channel/attach-input";
/// The path a peer forwards a daemon's streamed attach answer to.
pub const FORWARD_ATTACH_ANSWER_PATH: &str = "/internal/v1/daemon-channel/attach-answer";

/// How a forwarded attach went, on the attach response.
const ATTACH_OUTCOME_HEADER: &str = "x-ah-forward-outcome";
/// The daemon's id of a forwarded attachment, on the attach response.
const ATTACH_ID_HEADER: &str = "x-ah-attach-id";
/// The organization, device and request id of a forwarded attach answer.
const ORG_HEADER: &str = "x-ah-org-id";
const DEVICE_HEADER: &str = "x-ah-device-id";
const REQUEST_ID_HEADER: &str = "x-ah-request-id";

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

/// An attach one replica forwards to the replica holding the daemon's stream.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForwardedAttach {
    pub org_id: String,
    pub device_id: String,
    pub session_id: String,
    pub attach: AttachSessionTerminal,
}

/// An attached client's input, forwarded to the replica holding the
/// attachment.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForwardedAttachInput {
    pub org_id: String,
    pub device_id: String,
    pub id: String,
    /// Follower-protocol bytes, base64.
    pub data: String,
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

impl ReplicaPeers {
    async fn attach_once(
        &self,
        endpoint: &str,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        attach: &AttachSessionTerminal,
    ) -> Result<Option<DirectAttachment>, AttachRefusal> {
        let endpoint = endpoint.trim_end_matches('/').to_string();
        let response = self
            .client
            .post(format!("{endpoint}{FORWARD_ATTACH_PATH}"))
            .json(&ForwardedAttach {
                org_id: org_id.to_string(),
                device_id: device_id.to_string(),
                session_id: session_id.to_string(),
                attach: attach.clone(),
            })
            .send()
            .await
            .map_err(|error| {
                warn!(component = "daemon-channel", origin_device_id = %device_id, %error,
                    "forwarding an attach to its replica failed");
                AttachRefusal::Channel(ChannelError::OriginUnreachable)
            })?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string()
        };
        let (outcome, attach_id) = (header(ATTACH_OUTCOME_HEADER), header(ATTACH_ID_HEADER));
        match outcome.as_str() {
            "attached" | "refused" => {}
            "not-here" => return Ok(None),
            "no-answer" => return Err(AttachRefusal::Channel(ChannelError::NoAnswer)),
            other => {
                return Err(AttachRefusal::Channel(ChannelError::Malformed(format!(
                    "the holding replica's attach outcome {other:?}"
                ))));
            }
        }
        let mut body: AttachBody =
            Box::pin(response.bytes_stream().map(|chunk| chunk.map_err(|error| error.to_string())));
        let (message, leading) = crate::daemon_channel::read_attach_answer(&mut body)
            .await
            .map_err(|error| AttachRefusal::Channel(ChannelError::Malformed(error)))?;
        let ok = match message {
            ControlMessage::AttachOk(ok) if outcome == "attached" => ok,
            ControlMessage::AttachErr(err) => return Err(AttachRefusal::Refused(err)),
            _ => {
                return Err(AttachRefusal::Channel(ChannelError::Malformed(
                    "the holding replica's attach answer".to_string(),
                )));
            }
        };
        // The client's input goes to the holding replica in order, by one task;
        // it ends when the attachment here is dropped.
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let client = self.client.clone();
        let (org, device) = (org_id.to_string(), device_id.to_string());
        tokio::spawn(async move {
            use base64::Engine as _;
            while let Some(bytes) = rx.recv().await {
                let sent = client
                    .post(format!("{endpoint}{FORWARD_ATTACH_INPUT_PATH}"))
                    .timeout(Duration::from_secs(10))
                    .json(&ForwardedAttachInput {
                        org_id: org.clone(),
                        device_id: device.clone(),
                        id: attach_id.clone(),
                        data: base64::engine::general_purpose::STANDARD.encode(&bytes),
                    })
                    .send()
                    .await;
                if sent.is_err() {
                    warn!(component = "daemon-channel", origin_device_id = %device,
                        "forwarding attached input to its replica failed; dropping the rest");
                    break;
                }
            }
        });
        // Nothing on this replica holds a daemon's POST open for it.
        let (done, _) = oneshot::channel();
        Ok(Some(DirectAttachment {
            ok,
            leading,
            body,
            done,
            input: AttachInput::forwarded(tx),
        }))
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

    async fn forward_attach(
        &self,
        org_id: &str,
        device_id: &str,
        session_id: &str,
        attach: AttachSessionTerminal,
    ) -> Result<DirectAttachment, AttachRefusal> {
        let mut tried: Option<String> = None;
        // As for a JSON request: a second try only when the stream moved.
        for _ in 0..2 {
            let holder = self.holder(org_id, device_id).await.map_err(|error| {
                warn!(component = "daemon-channel", %error, "finding a daemon's replica failed");
                AttachRefusal::Channel(ChannelError::OriginUnreachable)
            })?;
            let Some((node, endpoint)) = holder else {
                break;
            };
            if tried.as_deref() == Some(node.as_str()) {
                break;
            }
            match self.attach_once(&endpoint, org_id, device_id, session_id, &attach).await? {
                Some(attachment) => return Ok(attachment),
                None => tried = Some(node),
            }
        }
        Err(AttachRefusal::Channel(ChannelError::OriginUnreachable))
    }

    async fn forward_attach_answer(
        &self,
        node: &str,
        org_id: &str,
        device_id: &str,
        request_id: &str,
        body: AttachBody,
    ) -> Result<bool, ChannelError> {
        // The target only ever comes from `server_nodes`, never from the id.
        let Some(endpoint) = ServerNodeStore::new(&self.pool)
            .live_endpoint(node, self.node_lease_ttl_secs)
            .await
            .map_err(|_| ChannelError::OriginUnreachable)?
        else {
            return Ok(false);
        };
        let body =
            reqwest::Body::wrap_stream(body.map(|chunk| chunk.map_err(std::io::Error::other)));
        let response = self
            .client
            .post(format!(
                "{}{FORWARD_ATTACH_ANSWER_PATH}",
                endpoint.trim_end_matches('/')
            ))
            .header(ORG_HEADER, org_id)
            .header(DEVICE_HEADER, device_id)
            .header(REQUEST_ID_HEADER, request_id)
            .body(body)
            .send()
            .await
            .map_err(|_| ChannelError::OriginUnreachable)?;
        match response.status() {
            status if status.is_success() => Ok(true),
            reqwest::StatusCode::NOT_FOUND => Ok(false),
            _ => Err(ChannelError::OriginUnreachable),
        }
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
        .route(FORWARD_ATTACH_PATH, post(serve_forwarded_attach))
        .route(
            FORWARD_ATTACH_INPUT_PATH,
            post(serve_forwarded_attach_input),
        )
        .route(
            FORWARD_ATTACH_ANSWER_PATH,
            post(serve_forwarded_attach_answer),
        )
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

/// Whether `session_id` is `device_id`'s direct session in `org_id`: a
/// forwarded request is scoped exactly as a local one.
async fn is_devices_session(
    state: &AppState,
    org_id: &str,
    device_id: &str,
    session_id: &str,
) -> bool {
    matches!(
        crate::handlers::direct_sessions::direct_session_in_org(state, org_id, session_id).await,
        Ok(Some(row)) if row.origin_device_id == device_id
    )
}

fn attach_outcome(outcome: &str) -> Response {
    (
        StatusCode::OK,
        [(ATTACH_OUTCOME_HEADER, outcome.to_string())],
    )
        .into_response()
}

/// A peer's attach to a session whose daemon's stream this replica holds:
/// opened on this replica's stream, and the daemon's attachment stream
/// returned as the daemon sent it, for as long as it lasts.
async fn serve_forwarded_attach(
    State(state): State<AppState>,
    Json(forwarded): Json<ForwardedAttach>,
) -> Response {
    let ForwardedAttach {
        org_id,
        device_id,
        session_id,
        attach,
    } = forwarded;
    if !is_devices_session(&state, &org_id, &device_id, &session_id).await {
        warn!(component = "daemon-channel", origin_device_id = %device_id, session_id,
            "a forwarded attach names a session that is not this device's; refused");
        return attach_outcome("not-this-device");
    }
    match state
        .daemon_channels
        .open_attach_here(&org_id, &device_id, &session_id, attach)
        .await
    {
        Ok(DirectAttachment {
            ok,
            leading,
            body,
            done,
            input,
        }) => {
            let id = input.attach_id().unwrap_or_default().to_string();
            let guard =
                state
                    .daemon_channels
                    .hold_forwarded_input(&org_id, &device_id, id.clone(), input);
            let mut head =
                crate::daemon_channel::frame_attach_answer(&ControlMessage::AttachOk(ok));
            head.extend_from_slice(&leading);
            // The guard and the daemon's POST signal live as long as the
            // stream: the peer dropping it ends the attachment here too.
            let keep = (guard, done);
            let stream =
                futures::stream::once(
                    async move { Ok::<_, String>(axum::body::Bytes::from(head)) },
                )
                .chain(body)
                .map(move |chunk| {
                    let _ = &keep;
                    chunk.map_err(std::io::Error::other)
                });
            (
                StatusCode::OK,
                [
                    (ATTACH_OUTCOME_HEADER, "attached".to_string()),
                    (ATTACH_ID_HEADER, id),
                ],
                Body::from_stream(stream),
            )
                .into_response()
        }
        Err(AttachRefusal::Refused(err)) => (
            StatusCode::OK,
            [(ATTACH_OUTCOME_HEADER, "refused".to_string())],
            crate::daemon_channel::frame_attach_answer(&ControlMessage::AttachErr(err)),
        )
            .into_response(),
        Err(AttachRefusal::Channel(ChannelError::OriginUnreachable)) => attach_outcome("not-here"),
        Err(AttachRefusal::Channel(ChannelError::NoAnswer)) => attach_outcome("no-answer"),
        Err(AttachRefusal::Channel(ChannelError::Malformed(_))) => attach_outcome("malformed"),
    }
}

/// A peer's attached client's input, for an attachment it opened here.
async fn serve_forwarded_attach_input(
    State(state): State<AppState>,
    Json(forwarded): Json<ForwardedAttachInput>,
) -> Json<AnswerDelivery> {
    use base64::Engine as _;
    let delivered = match base64::engine::general_purpose::STANDARD.decode(&forwarded.data) {
        Ok(bytes) => state.daemon_channels.send_forwarded_input(
            &forwarded.org_id,
            &forwarded.device_id,
            &forwarded.id,
            &bytes,
        ),
        Err(_) => false,
    };
    Json(AnswerDelivery { delivered })
}

/// A daemon's streamed attach answer a peer received for an attachment this
/// replica awaits: delivered as the daemon's own POST would be, and held open
/// until the attachment is done with it.
async fn serve_forwarded_attach_answer(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string()
    };
    let (org_id, device_id, request_id) = (
        header(ORG_HEADER),
        header(DEVICE_HEADER),
        header(REQUEST_ID_HEADER),
    );
    let (done, finished) = oneshot::channel();
    let body: AttachBody =
        Box::pin(body.into_data_stream().map(|chunk| chunk.map_err(|err| err.to_string())));
    // Accepted only when this request id was issued to this
    // `(org_id, device_id)` and still awaits its answer.
    if state
        .daemon_channels
        .answer_attach(
            &org_id,
            &device_id,
            &request_id,
            AttachDelivery { body, done },
        )
        .is_err()
    {
        warn!(component = "daemon-channel", origin_device_id = %device_id,
            "a forwarded attach answer matches no attachment awaited from that device; refused");
        return StatusCode::NOT_FOUND.into_response();
    }
    let _ = finished.await;
    StatusCode::OK.into_response()
}
