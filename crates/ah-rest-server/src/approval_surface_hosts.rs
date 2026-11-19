// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The browsers that host approval requests' surfaces, as the server drives
//! them: one DevTools connection over each browser's debugging pipe, held in
//! the daemon's memory and nowhere else (APR-AREQ6 of
//! `specs/Interactive-Login-Requests.md`: the surface browser "is owned by the
//! server that guards it and is driven over a pipe, never over a debugging
//! port another local process could open").
//!
//! The daemon creates the pipe when it provisions a surface
//! (`handlers::login::maybe_auto_provision_approval_surface`), passes the
//! browser's ends to `ah desktop login-session --approval-surface` on its file
//! descriptors 3 and 4, and registers its own ends here. The login-session
//! process starts the browser on those descriptors under its nested display;
//! it never reads or writes them itself. A test registers a browser it started
//! as the server's own child ([`ah_approval_surface::SurfaceBrowser`]).
//!
//! The page session is attached on first use ([`ApprovalSurfaceHosts::driver`])
//! because the browser starts after the display it is shown on. A connection
//! whose browser has gone (closed by the person, reaped, or a daemon restart
//! that dropped the pipe) answers "not ready", and the surface's heartbeat
//! provisions it again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_approval_surface::{CdpConnection, CdpPageDriver};

use crate::error::{ServerError, ServerResult};

/// How long the first action on a fresh surface waits for its browser to open
/// the page (the nested display and the browser start first).
pub const ATTACH_WAIT: Duration = Duration::from_secs(30);

struct Hosted {
    connection: Arc<CdpConnection>,
    driver: Arc<tokio::sync::OnceCell<CdpPageDriver>>,
}

/// The daemon's surface browsers, by approval request id.
#[derive(Default)]
pub struct ApprovalSurfaceHosts {
    hosts: Mutex<HashMap<String, Hosted>>,
}

impl std::fmt::Debug for ApprovalSurfaceHosts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalSurfaceHosts").finish_non_exhaustive()
    }
}

impl ApprovalSurfaceHosts {
    /// Drive request `request_id`'s surface over `connection`, replacing (and
    /// so closing) any earlier one.
    pub fn register(&self, request_id: &str, connection: Arc<CdpConnection>) {
        if let Ok(mut hosts) = self.hosts.lock() {
            hosts.insert(
                request_id.to_string(),
                Hosted {
                    connection,
                    driver: Arc::new(tokio::sync::OnceCell::new()),
                },
            );
        }
    }

    /// Forget request `request_id`'s surface; dropping the last reference to
    /// its connection closes the pipe, which ends the browser.
    pub fn remove(&self, request_id: &str) {
        if let Ok(mut hosts) = self.hosts.lock() {
            hosts.remove(request_id);
        }
    }

    /// Whether request `request_id` has a surface browser whose pipe is open.
    pub fn is_live(&self, request_id: &str) -> bool {
        self.hosts
            .lock()
            .ok()
            .and_then(|hosts| hosts.get(request_id).map(|h| !h.connection.is_closed()))
            .unwrap_or(false)
    }

    /// A driver for the page of request `request_id`'s surface, attached on
    /// first use. `503` while there is none or its browser has gone.
    pub async fn driver(&self, request_id: &str) -> ServerResult<CdpPageDriver> {
        let not_ready = || {
            ServerError::ServiceUnavailable(format!(
                "the surface of approval request {request_id} is not ready: its browser is not running"
            ))
        };
        let (connection, cell) = {
            let mut hosts = self.hosts.lock().map_err(|_| not_ready())?;
            let Some(hosted) = hosts.get(request_id) else {
                return Err(not_ready());
            };
            if hosted.connection.is_closed() {
                hosts.remove(request_id);
                return Err(not_ready());
            }
            (Arc::clone(&hosted.connection), Arc::clone(&hosted.driver))
        };
        // The channel is trusted only once the browser on its other end is
        // confirmed non-dumpable and untraced (APR-AREQ6,
        // `CdpConnection::confirm_browser_non_dumpable`): after the attach,
        // when the browser has answered and so its final image's preload
        // constructor has run. A browser that is not is dropped, which closes
        // the channel and so ends it.
        let attached = cell
            .get_or_try_init(|| async {
                let driver = CdpPageDriver::attach(Arc::clone(&connection), ATTACH_WAIT).await?;
                connection.confirm_browser_non_dumpable().await?;
                Ok::<_, ah_approval_surface::DriverError>(driver)
            })
            .await;
        let driver = match attached {
            Ok(driver) => driver,
            Err(error) => {
                if matches!(error, ah_approval_surface::DriverError::Exposed(_)) {
                    tracing::warn!(
                        target: "ah_audit",
                        event = "approval_surface_browser_refused",
                        request_id,
                        reason = %error,
                        "an approval surface browser was refused: it is not out of reach of the user's other processes"
                    );
                    self.remove(request_id);
                }
                return Err(ServerError::ServiceUnavailable(error.to_string()));
            }
        };
        if driver.is_closed() {
            self.remove(request_id);
            return Err(not_ready());
        }
        Ok(driver.clone())
    }
}
