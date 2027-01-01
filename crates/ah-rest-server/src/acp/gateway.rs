// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Gateway entry point that will expose Agent Harbor over ACP.
//!
//! The gateway will eventually multiplex WebSocket and stdio transports, reuse
//! the REST dependency injector, and feed ACP `session/update` notifications
//! from the existing task manager. For Milestone 0 we only scaffold the
//! lifecycle wiring so the feature flag and bind address are honored without
//! changing default REST behavior.

use crate::{auth::AuthConfig, config::AcpConfig, state::AppState};
use std::net::SocketAddr;
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use super::{AcpResult, transport};
use crate::acp::errors::AcpError;

/// Handle to an ACP gateway instance.
pub struct AcpGateway {
    _config: AcpConfig,
    state: AppState,
    listener: Option<TcpListener>,
    /// The hosted request pool a real-hosted deployment re-verifies live
    /// organization membership against ([`Self::with_hosted_request_pool`]).
    hosted_request_pool: Option<sqlx::AnyPool>,
}

/// Lightweight handle exposed to the HTTP server so tests can introspect the
/// bound address without consuming the listener.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GatewayHandle {
    addr: SocketAddr,
}

impl GatewayHandle {
    /// Return the socket address the gateway is bound to.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl AcpGateway {
    /// Build a gateway from configuration and shared app state.
    ///
    /// A gateway that listens, on its WebSocket or on a socket
    /// ([`AcpConfig::uds_path`]), starts only when every caller must sign in,
    /// on loopback too. Stdio needs no login: that pipe belongs to the program
    /// that started this one. It opens no socket beside it.
    ///
    /// # Errors
    ///
    /// [`AcpError::LoginRequired`] before anything is bound, or the bind's own
    /// error.
    pub async fn bind(config: AcpConfig, state: AppState) -> AcpResult<Self> {
        if !config.enabled {
            return Ok(Self {
                _config: config,
                state,
                listener: None,
                hosted_request_pool: None,
            });
        }

        let listens_on = if config.transport.uses_socket() {
            Some(format!("WebSocket {}", config.bind_addr))
        } else {
            config.uds_path.as_ref().map(|path| format!("socket {}", path.display()))
        };
        if let Some(listener) = listens_on {
            if !crate::auth::listener_auth::acp_requests_must_authenticate(
                config.auth_policy,
                &AuthConfig::from_server_config(&state.config),
            ) {
                return Err(AcpError::LoginRequired { listener });
            }
        }

        let listener = if config.transport.uses_socket() {
            Some(TcpListener::bind(config.bind_addr).await?)
        } else {
            None
        };

        Ok(Self {
            _config: config,
            state,
            listener,
            hosted_request_pool: None,
        })
    }

    /// Re-verify the authenticated identity's live organization membership on
    /// the hosted request pool, as the REST tenant middleware does on every
    /// request (`ah_platform_api::middleware::get_member_role`). A real-hosted
    /// deployment passes its cell's pool; elsewhere there is no membership
    /// authority beyond the signed token.
    pub fn with_hosted_request_pool(mut self, pool: Option<sqlx::AnyPool>) -> Self {
        self.hosted_request_pool = pool;
        self
    }

    /// Returns the address of the bound socket when running in WebSocket mode.
    pub fn handle(&self) -> Option<GatewayHandle> {
        self.listener
            .as_ref()
            .and_then(|listener| listener.local_addr().ok())
            .map(|addr| GatewayHandle { addr })
    }

    /// Run the gateway. In Milestone 0 this serves a stub route that returns a
    /// 501 to make the binding observable without changing behavior.
    pub async fn run(self) -> AcpResult<()> {
        let auth = AuthConfig::from_server_config(&self.state.config);
        let permits =
            std::sync::Arc::new(tokio::sync::Semaphore::new(self._config.connection_limit));
        let idle = std::time::Duration::from_secs(self._config.idle_timeout_secs);
        let transport_state = transport::AcpTransportState {
            auth,
            permits,
            idle_timeout: idle,
            config: self._config.clone(),
            app_state: self.state.clone(),
            hosted_request_pool: self.hosted_request_pool.clone(),
        };

        let mut tasks: JoinSet<AcpResult<()>> = JoinSet::new();

        if matches!(
            self._config.transport,
            crate::config::AcpTransportMode::Stdio
        ) {
            let state = transport_state.clone();
            tasks.spawn(async move { transport::run_stdio(state).await });
        }

        if matches!(
            self._config.transport,
            crate::config::AcpTransportMode::WebSocket
        ) {
            if let Some(listener) = self.listener {
                let state = transport_state.clone();
                // The gateway's listener refuses a host it does not answer
                // to and a browser request from another origin, as every
                // listener does (crate::host_guard). It is a plain listener,
                // so it first drops a client-supplied TLS marker, which the
                // Host check reads (crate::tls_serve::TLS_MARKER_HEADER): the
                // layer added last runs first.
                let app = crate::host_guard::guard(transport::router(state), &self.state.config)
                    .layer(axum::middleware::from_fn(
                        crate::tls_serve::strip_tls_marker,
                    ));
                tasks.spawn(async move {
                    // Small ACP frames go out without waiting for the
                    // previous one's acknowledgement, as on the REST
                    // listener (`Server::serve_with_shutdown`).
                    axum::serve(listener, app).tcp_nodelay(true).await.map_err(Into::into)
                });
            }
        }

        if let Some(path) = self._config.uds_path.clone() {
            let state = transport_state.clone();
            tasks.spawn(async move { transport::run_uds(state, path).await });
        }

        while let Some(res) = tasks.join_next().await {
            match res {
                Ok(inner) => inner?,
                Err(err) => return Err(AcpError::Internal(err.to_string())),
            }
        }

        Ok(())
    }
}
