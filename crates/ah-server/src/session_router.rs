// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's session routing table (Federated-Remote-Daemon M3,
//! `specs/Remote-Mode.md` §3.5 "Transparent CLI Brokering").
//!
//! [`SessionRoutingTable`] answers where a session runs — on this machine
//! ([`Locality::Local`]) or on one of the daemon's connected servers
//! ([`Locality::Remote`]) — and carries a session operation there:
//!
//! 1. **Local first.** A session this daemon's own session store holds is
//!    local ([`LocalSessionLookup`]). The routing table does not run local
//!    operations itself: it answers [`SessionRouteReply::Local`] and the
//!    caller keeps using its local path (for the CLI, the daemon's loopback
//!    REST API), so local behaviour does not change.
//! 2. **The index of remote sessions.** Otherwise the M2 index
//!    ([`RemoteSessionIndex::server_of`], fed by the lifecycle feed) names the
//!    server.
//! 3. **A lookup on every online server.** A session the index does not list
//!    yet (created a moment ago, or on a server whose feed is unsupported) is
//!    asked for on each online server (`GET /api/v1/sessions/{id}`, in
//!    parallel, bounded by [`SessionRouterConfig::lookup_timeout`]) before the
//!    call fails; a hit is added to the index.
//!
//! A remote operation is proxied through the pooled client of the session's
//! server ([`ServerConnectionPool::client`]), taken per operation, so it is one
//! more HTTP/2 stream on the daemon's one connection to that server. A server
//! that is not online is never dialled for it: the reply is
//! [`SessionRouteReply::ServerOffline`] carrying the server's
//! `GetServerConnections` row. Replies and errors never carry a credential.

use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::{SessionControlRequest, SessionFileDiffQuery, SessionPromptRequest};
use ah_rest_client::{RestClient, RestClientError};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::server_pool::{
    ConnectionState, ServerConnectionStatus, WeakServerConnectionPool, describe_error,
};
use crate::session_index::{RemoteSessionEntry, RemoteSessionIndex};

/// The longest session id the routing table accepts.
const MAX_SESSION_ID_LEN: usize = 256;

/// Where a session runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "locality", content = "server", rename_all = "snake_case")]
pub enum Locality {
    /// This daemon holds it.
    Local,
    /// It runs on the connected server of this catalog name.
    Remote(String),
}

/// Whether this daemon holds a session (its own session store).
#[async_trait::async_trait]
pub trait LocalSessionLookup: Send + Sync {
    /// `Ok(true)` when the session is this daemon's. An error is logged and
    /// counts as "not local", so a broken store never hides a remote session.
    async fn contains(&self, session_id: &str) -> anyhow::Result<bool>;
}

/// [`LocalSessionLookup`] over the session store behind the daemon's REST API
/// — the store the CLI's local path reads, so "local" means the same thing
/// to both.
pub struct StoreSessionLookup(pub Arc<dyn ah_rest_server::models::SessionStore>);

#[async_trait::async_trait]
impl LocalSessionLookup for StoreSessionLookup {
    async fn contains(&self, session_id: &str) -> anyhow::Result<bool> {
        Ok(self.0.get_session(session_id).await?.is_some())
    }
}

/// Timeouts of the routing table.
#[derive(Debug, Clone)]
pub struct SessionRouterConfig {
    /// How long one server may take to answer the index-miss lookup.
    pub lookup_timeout: Duration,
    /// How long a proxied operation may take.
    pub request_timeout: Duration,
}

impl Default for SessionRouterConfig {
    fn default() -> Self {
        Self {
            lookup_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(60),
        }
    }
}

/// A session operation the routing table carries to the session's server.
#[derive(Debug, Clone)]
pub enum SessionOperation {
    /// `GET /api/v1/sessions/{id}`.
    Get,
    /// `POST /api/v1/sessions/{id}/stop`.
    Stop { reason: Option<String> },
    /// `POST /api/v1/sessions/{id}/prompt`.
    Prompt(SessionPromptRequest),
    /// `GET /api/v1/sessions/{id}/diff`, or `.../diff/{path}` with `query`.
    Diff {
        path: Option<String>,
        query: SessionFileDiffQuery,
    },
    /// `GET /api/v1/sessions/{id}/timeline`.
    Timeline,
}

impl SessionOperation {
    fn name(&self) -> &'static str {
        match self {
            Self::Get => "get",
            Self::Stop { .. } => "stop",
            Self::Prompt(_) => "prompt",
            Self::Diff { .. } => "diff",
            Self::Timeline => "timeline",
        }
    }
}

/// One routed request.
#[derive(Debug, Clone)]
pub struct SessionRequest {
    pub session_id: String,
    /// The catalog name of the session's server when the caller knows it;
    /// `None` lets the table decide.
    pub server: Option<String>,
    pub operation: SessionOperation,
}

/// What the routing table did with a [`SessionRequest`]; the JSON the
/// control socket's routed session replies carry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "route", rename_all = "snake_case")]
pub enum SessionRouteReply {
    /// The session is this daemon's: use the local path.
    Local,
    /// The session's server answered; `body` is its JSON answer (`null` for
    /// an empty one).
    Remote {
        server: String,
        body: serde_json::Value,
    },
    /// The session's server was reached and refused or failed the operation,
    /// or did not answer in time.
    RemoteFailed {
        server: String,
        /// The HTTP status, when the server answered.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<u16>,
        error: String,
    },
    /// The session's server is not online; it was not dialled. `connection`
    /// is its `GetServerConnections` row (`None` once it left the catalog).
    ServerOffline {
        server: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection: Option<ServerConnectionStatus>,
    },
    /// Neither this daemon nor any connected server knows the session.
    NotFound {
        session_id: String,
        /// The online servers that were asked and answered "not here".
        searched: Vec<String>,
        /// The servers that could not be asked, each with the reason.
        unreachable: Vec<String>,
    },
}

/// Where a request was resolved to. The client is boxed: it is large and a
/// local target carries nothing.
enum Target {
    Local,
    Remote {
        server: String,
        client: Box<RestClient>,
    },
}

/// The routing table. Cheap to clone; clones share everything.
#[derive(Clone)]
pub struct SessionRoutingTable {
    pool: WeakServerConnectionPool,
    index: RemoteSessionIndex,
    local: Option<Arc<dyn LocalSessionLookup>>,
    config: SessionRouterConfig,
}

impl std::fmt::Debug for SessionRoutingTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRoutingTable")
            .field("index", &self.index)
            .field("local", &self.local.is_some())
            .field("config", &self.config)
            .finish()
    }
}

impl SessionRoutingTable {
    /// A table over `pool` (held weakly: it never keeps connections alive),
    /// the index of remote sessions, and this daemon's own sessions (`None`:
    /// a daemon without a REST store, where nothing is local).
    pub fn new(
        pool: WeakServerConnectionPool,
        index: RemoteSessionIndex,
        local: Option<Arc<dyn LocalSessionLookup>>,
        config: SessionRouterConfig,
    ) -> Self {
        Self {
            pool,
            index,
            local,
            config,
        }
    }

    /// The same table answering local sessions from `local`.
    pub fn with_local_sessions(&self, local: Option<Arc<dyn LocalSessionLookup>>) -> Self {
        Self {
            local,
            ..self.clone()
        }
    }

    /// The lookup answering this daemon's own sessions, if any.
    pub fn local_sessions(&self) -> Option<Arc<dyn LocalSessionLookup>> {
        self.local.clone()
    }

    /// Where `session_id` runs, or `None` when nothing knows it. Runs the
    /// same resolution as [`Self::route`], including the lookup on every
    /// online server, without carrying an operation.
    pub async fn locality(&self, session_id: &str) -> Option<Locality> {
        validate_session_id(session_id).ok()?;
        match self.resolve(session_id, None).await {
            Ok(Target::Local) => Some(Locality::Local),
            Ok(Target::Remote { server, .. }) => Some(Locality::Remote(server)),
            Err(SessionRouteReply::ServerOffline { server, .. }) => Some(Locality::Remote(server)),
            Err(_) => None,
        }
    }

    /// Carry `request` to where its session runs. `Err` only for a request
    /// the table refuses outright (a malformed session id); everything that
    /// happened on the way is a [`SessionRouteReply`] — a server name the pool
    /// does not know is [`SessionRouteReply::ServerOffline`] with no
    /// connection row, and a daemon shutting down is
    /// [`SessionRouteReply::NotFound`] naming that as the reason.
    pub async fn route(&self, request: &SessionRequest) -> Result<SessionRouteReply, String> {
        validate_session_id(&request.session_id)?;
        let target = match self.resolve(&request.session_id, request.server.as_deref()).await {
            Ok(target) => target,
            Err(reply) => return Ok(reply),
        };
        let (server, client) = match target {
            Target::Local => return Ok(SessionRouteReply::Local),
            Target::Remote { server, client } => (server, client),
        };
        info!(
            session_id = %request.session_id,
            server = %server,
            operation = request.operation.name(),
            "proxying a session operation to its server over the pooled connection"
        );
        let call = proxy(&client, &request.session_id, &request.operation);
        let reply = match tokio::time::timeout(self.config.request_timeout, call).await {
            Ok(Ok(body)) => SessionRouteReply::Remote {
                server: server.clone(),
                body,
            },
            Ok(Err(error)) => {
                let (status, error) = describe_failure(&error);
                SessionRouteReply::RemoteFailed {
                    server: server.clone(),
                    status,
                    error,
                }
            }
            Err(_) => SessionRouteReply::RemoteFailed {
                server: server.clone(),
                status: None,
                error: format!(
                    "no answer within {}s; the {} may still have reached the session",
                    self.config.request_timeout.as_secs(),
                    request.operation.name()
                ),
            },
        };
        Ok(reply)
    }

    /// Where `session_id` runs, with its server's pooled client, for an
    /// operation the table does not carry itself: the terminal attach
    /// (Self-Hosted-Fleet M13, [`crate::upstream::TerminalOpener`]), which is
    /// a WebSocket rather than a request.
    ///
    /// The resolution is [`Self::route`]'s, in the same order. `Ok(Ok(..))`
    /// names a remote session's server and client; `Ok(Err(reply))` is
    /// everything else, as `route` would answer it (`local`,
    /// `server_offline`, `not_found`); `Err` is a malformed session id.
    pub async fn remote_target(
        &self,
        session_id: &str,
        server: Option<&str>,
    ) -> Result<Result<(String, RestClient), SessionRouteReply>, String> {
        validate_session_id(session_id)?;
        Ok(match self.resolve(session_id, server).await {
            Ok(Target::Local) => Err(SessionRouteReply::Local),
            Ok(Target::Remote { server, client }) => Ok((server, *client)),
            Err(reply) => Err(reply),
        })
    }

    /// Resolve `session_id` (or take `server` as given) to a target with the
    /// pooled client to use for this operation. `Err` carries the reply when
    /// there is nothing to proxy to.
    async fn resolve(
        &self,
        session_id: &str,
        server: Option<&str>,
    ) -> Result<Target, SessionRouteReply> {
        let pool = self.pool.upgrade().ok_or_else(|| SessionRouteReply::NotFound {
            session_id: session_id.to_string(),
            searched: Vec::new(),
            unreachable: vec!["the daemon is shutting down".to_string()],
        })?;
        if let Some(server) = server.filter(|server| !server.is_empty()) {
            return match pool.client(server) {
                Some(client) => Ok(Target::Remote {
                    server: server.to_string(),
                    client: Box::new(client),
                }),
                None => Err(SessionRouteReply::ServerOffline {
                    server: server.to_string(),
                    connection: pool.status_of(server),
                }),
            };
        }

        if self.is_local(session_id).await {
            debug!(session_id, "the session is this daemon's");
            return Ok(Target::Local);
        }

        if let Some(server) = self.index.server_of(session_id) {
            return match pool.client(&server) {
                Some(client) => Ok(Target::Remote {
                    server,
                    client: Box::new(client),
                }),
                // Offline: answer with its status row and do not dial it.
                None => {
                    let connection = pool.status_of(&server);
                    Err(SessionRouteReply::ServerOffline { server, connection })
                }
            };
        }

        // The index does not list it: ask every online server.
        let mut searched = Vec::new();
        let mut unreachable = Vec::new();
        let mut lookups = Vec::new();
        for row in pool.status() {
            match (row.state, pool.client(&row.name)) {
                (ConnectionState::Online, Some(client)) => lookups.push((row.name, client)),
                (state, _) => unreachable.push(format!(
                    "{}: {}",
                    row.name,
                    describe_unreachable(state, row.last_error.as_deref())
                )),
            }
        }
        let timeout = self.config.lookup_timeout;
        let answers = futures_util::future::join_all(lookups.into_iter().map(|(name, client)| {
            let session_id = session_id.to_string();
            async move {
                let answer = tokio::time::timeout(timeout, client.get_session(&session_id)).await;
                (name, client, answer)
            }
        }))
        .await;
        let mut found = None;
        for (name, client, answer) in answers {
            match answer {
                Ok(Ok(session)) => {
                    if found.is_none() {
                        found = Some((name, client, session));
                    }
                }
                Ok(Err(RestClientError::ServerError { status, .. })) if status.as_u16() == 404 => {
                    searched.push(name);
                }
                Ok(Err(error)) => {
                    unreachable.push(format!("{name}: {}", describe_error(&error)));
                }
                Err(_) => unreachable.push(format!(
                    "{name}: no answer within {}s",
                    timeout.as_secs_f32()
                )),
            }
        }
        match found {
            Some((server, client, session)) => {
                info!(
                    session_id,
                    server = %server,
                    "found a session the index did not list yet; adding it"
                );
                self.index
                    .insert_discovered(RemoteSessionEntry::from_session(&server, &session));
                Ok(Target::Remote {
                    server,
                    client: Box::new(client),
                })
            }
            None => Err(SessionRouteReply::NotFound {
                session_id: session_id.to_string(),
                searched,
                unreachable,
            }),
        }
    }

    async fn is_local(&self, session_id: &str) -> bool {
        let Some(local) = &self.local else {
            return false;
        };
        match local.contains(session_id).await {
            Ok(found) => found,
            Err(error) => {
                warn!(
                    session_id,
                    error = %format!("{error:#}"),
                    "the local session lookup failed; routing as if the session were not local"
                );
                false
            }
        }
    }
}

/// Send `operation` through the pooled `client`.
async fn proxy(
    client: &RestClient,
    session_id: &str,
    operation: &SessionOperation,
) -> Result<serde_json::Value, RestClientError> {
    let base = format!("/api/v1/sessions/{session_id}");
    match operation {
        SessionOperation::Get => client.get_json::<serde_json::Value>(&base).await,
        SessionOperation::Stop { reason } => {
            client
                .post_json::<serde_json::Value, _>(
                    &format!("{base}/stop"),
                    &SessionControlRequest {
                        reason: reason.clone(),
                    },
                )
                .await
        }
        SessionOperation::Prompt(prompt) => {
            client
                .post_json::<serde_json::Value, _>(&format!("{base}/prompt"), prompt)
                .await
        }
        SessionOperation::Diff { path: None, .. } => {
            to_value(client.diff_session(session_id).await?)
        }
        SessionOperation::Diff {
            path: Some(path),
            query,
        } => to_value(client.diff_session_file(session_id, path, Some(query)).await?),
        SessionOperation::Timeline => to_value(client.get_session_timeline(session_id).await?),
    }
}

fn to_value(value: impl Serialize) -> Result<serde_json::Value, RestClientError> {
    serde_json::to_value(value).map_err(RestClientError::from)
}

/// The HTTP status (when the server answered) and a credential-free message.
fn describe_failure(error: &RestClientError) -> (Option<u16>, String) {
    match error {
        RestClientError::ServerError { status, details } => {
            let message = if details.detail.trim().is_empty() {
                details.title.clone()
            } else {
                details.detail.clone()
            };
            // The server's own words may quote a credential (FOBS-AREQ4).
            (
                Some(status.as_u16()),
                ah_rest_api_contract::redaction::redact_secrets(&message),
            )
        }
        other => (None, describe_error(other)),
    }
}

fn describe_unreachable(state: ConnectionState, last_error: Option<&str>) -> String {
    let state = match state {
        ConnectionState::Connecting => "connecting",
        ConnectionState::Online => "online",
        ConnectionState::Offline => "offline",
        ConnectionState::LoginRequired => "login_required",
    };
    match last_error {
        Some(error) => format!("{state} ({error})"),
        None => state.to_string(),
    }
}

/// A session id is spliced into a URL path, so only the characters session
/// ids are made of are accepted (a UUID, optionally with a `.<suffix>`).
///
/// `pub(crate)` because the routed reads are not the only place a
/// caller-chosen session id reaches a URL: `SubscribeSessionEvents` splices
/// one into the elevation's event and PTY paths
/// (`crate::adaptive_stream::AdaptiveStreamManager::subscribe_on`), and that
/// path does not go through [`SessionRoutingTable::route`]. One predicate for
/// "an id the daemon will put in a URL", applied at every entry that does.
pub(crate) fn validate_session_id(session_id: &str) -> Result<(), String> {
    let well_formed = !session_id.is_empty()
        && session_id.len() <= MAX_SESSION_ID_LEN
        && session_id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:~".contains(&b))
        && session_id != "."
        && session_id != "..";
    if well_formed {
        Ok(())
    } else {
        Err(format!(
            "{session_id:?} is not a session id the daemon routes"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_path_safe_session_ids_are_routed() {
        for good in [
            "0b6f5f8e-3d0e-4a8e-9c55-1f2b3c4d5e6f",
            "0b6f5f8e-3d0e-4a8e-9c55-1f2b3c4d5e6f.2",
            "s-1",
        ] {
            assert!(validate_session_id(good).is_ok(), "{good}");
        }
        let long = "a".repeat(MAX_SESSION_ID_LEN + 1);
        for bad in [
            "", ".", "..", "a/b", "a?b", "a#b", "a%2Fb", "a b", "@name", &long,
        ] {
            assert!(validate_session_id(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn replies_serialize_with_a_route_tag() {
        let reply = SessionRouteReply::NotFound {
            session_id: "s-1".to_string(),
            searched: vec!["hub".to_string()],
            unreachable: vec!["lab: offline".to_string()],
        };
        let json = serde_json::to_value(&reply).unwrap();
        assert_eq!(json["route"], "not_found");
        assert_eq!(
            serde_json::from_value::<SessionRouteReply>(json).unwrap(),
            reply
        );
        let local = serde_json::to_value(SessionRouteReply::Local).unwrap();
        assert_eq!(local, serde_json::json!({"route": "local"}));
        assert_eq!(
            serde_json::to_value(Locality::Remote("hub".to_string())).unwrap(),
            serde_json::json!({"locality": "remote", "server": "hub"})
        );
    }

    #[test]
    fn a_server_error_reports_its_status_and_detail() {
        let error = RestClientError::ServerError {
            status: reqwest::StatusCode::CONFLICT,
            details: Box::new(ah_rest_api_contract::ProblemDetails {
                problem_type: "about:blank".to_string(),
                title: "Conflict".to_string(),
                status: Some(409),
                detail: "the session already ended".to_string(),
                errors: Default::default(),
            }),
        };
        assert_eq!(
            describe_failure(&error),
            (Some(409), "the session already ended".to_string())
        );
    }

    /// A server's explanation that quotes a credential reaches the caller
    /// scrubbed (specs/Fleet-Observability.md FOBS-AREQ4); the rest is kept.
    #[test]
    fn a_server_error_quoting_a_token_is_scrubbed() {
        let error = RestClientError::ServerError {
            status: reqwest::StatusCode::UNAUTHORIZED,
            details: Box::new(ah_rest_api_contract::ProblemDetails {
                problem_type: "about:blank".to_string(),
                title: "Unauthorized".to_string(),
                status: Some(401),
                detail: "credential ahpx_canary0123456789 is revoked".to_string(),
                errors: Default::default(),
            }),
        };
        let (status, message) = describe_failure(&error);
        assert_eq!(status, Some(401));
        assert!(
            message.starts_with("credential ") && message.ends_with(" is revoked"),
            "{message}"
        );
        assert!(!message.contains("ahpx_"), "{message}");
    }
}
