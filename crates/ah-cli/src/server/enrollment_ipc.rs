// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M10: per-enrollment IPC routing socket.
//!
//! This is the small Unix-domain socket the enrollment-daemon binds at
//! `$XDG_RUNTIME_DIR/agent-harbor/enrollment-router.sock` so local AHR
//! producers (recorder shim, follower agents) can hand off frames
//! tagged with `X-AH-Enrollment: <name>`. The router resolves the
//! header against the pool's [`super::enrollment_pool::SharedHandleMap`]
//! and reports the routing decision back to the caller.
//!
//! M10 intentionally stops at the routing decision. Forwarding the
//! handed-off bytes to the per-enrollment QUIC stream is QC1's
//! deliverable; the wire format defined here is a placeholder that
//! makes the routing assertion in
//! `routing_directs_records_to_named_enrollment` cheap to verify.
//!
//! ## Frame format
//!
//! Length-prefixed JSON, identical envelope to the M9 control socket:
//! 4 bytes big-endian length, then a JSON payload of one of:
//!
//! - [`RoutedRequest`] — `{ "enrollment": Option<String>, "frame_count": usize }`
//! - [`RoutedResponse`] — `{ "result": "routed" | "unknown" | "no_default", … }`

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Notify;
use tracing::{debug, warn};

use super::enrollment_pool::{IpcRouter, RouteOutcome};

const MAX_FRAME_LEN: u32 = 1 << 20; // 1 MiB; routing requests stay tiny.

/// Incoming request frame from a local AHR producer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutedRequest {
    /// The `X-AH-Enrollment` selector. `None` means "use the default".
    /// Empty strings are normalized to `None`.
    #[serde(default)]
    pub enrollment: Option<String>,
    /// How many AHR frames are in this batch. M10 doesn't carry the
    /// frames themselves — see the module doc — so the test client
    /// just reports the count.
    #[serde(default)]
    pub frame_count: usize,
}

/// Server's reply describing the routing decision.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum RoutedResponse {
    Routed { enrollment: String, accepted: usize },
    Unknown { enrollment: String, message: String },
    NoDefault { message: String },
}

/// Resolve the routing socket path. Sits next to the M9 control
/// socket so operators only have to whitelist one directory in
/// AppArmor / launchd profiles.
pub fn router_socket_path(control_socket: &Path) -> PathBuf {
    let parent = control_socket.parent().unwrap_or_else(|| Path::new("/"));
    parent.join("enrollment-router.sock")
}

/// Bind the routing socket. Same `0600` permission story as the
/// M9 control socket. M11's production startup uses
/// [`bind_router_socket_secure`] instead to widen the group to
/// `ah-enroll-client` per Executor-Enrollment.md §2.3.1.
pub fn bind_router_socket(path: &Path) -> Result<UnixListener> {
    let listener = bind_router_unix_listener(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(path, perms)
            .with_context(|| format!("chmod router socket {}", path.display()))?;
    }
    Ok(listener)
}

/// M11 production form: bind the router socket and chmod/chown it to
/// the §2.3.1 spec (`srw-rw---- ah-enroll:ah-enroll-client`).
#[cfg(unix)]
pub fn bind_router_socket_secure(
    path: &Path,
    backend: &dyn super::perm_setup::PermBackend,
    groups: &super::perm_setup::GroupIds,
) -> Result<UnixListener> {
    let listener = bind_router_unix_listener(path)?;
    super::perm_setup::apply_perm_spec(
        backend,
        path,
        super::perm_setup::PermTarget::ClientSocket,
        groups,
    )
    .with_context(|| format!("apply M11 perms to router socket {}", path.display()))?;
    Ok(listener)
}

fn bind_router_unix_listener(path: &Path) -> Result<UnixListener> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create runtime dir {}", parent.display()))?;
    }
    let _ = std::fs::remove_file(path);

    UnixListener::bind(path).with_context(|| format!("bind unix socket at {}", path.display()))
}

/// Accept-loop for the router socket. Exits when `shutdown` is
/// notified.
pub async fn serve(listener: UnixListener, router: Arc<IpcRouter>, shutdown: Arc<Notify>) {
    loop {
        tokio::select! {
            _ = shutdown.notified() => {
                debug!(component = "ah-enrollment-router", "serve loop exiting on shutdown");
                break;
            }
            accept = listener.accept() => {
                match accept {
                    Ok((stream, _)) => {
                        let router = router.clone();
                        tokio::spawn(async move {
                            if let Err(err) = handle_connection(stream, router).await {
                                warn!(
                                    component = "ah-enrollment-router",
                                    error = %err,
                                    "router connection failed"
                                );
                            }
                        });
                    }
                    Err(err) => {
                        warn!(component = "ah-enrollment-router", error = %err, "accept failed");
                    }
                }
            }
        }
    }
}

async fn handle_connection(mut stream: UnixStream, router: Arc<IpcRouter>) -> Result<()> {
    let request: RoutedRequest = read_frame(&mut stream).await?;
    let header = request.enrollment.as_deref().filter(|s| !s.is_empty());
    let response = match router.route(header).await {
        RouteOutcome::Routed { enrollment, .. } => RoutedResponse::Routed {
            enrollment,
            accepted: request.frame_count,
        },
        RouteOutcome::Unknown { enrollment } => RoutedResponse::Unknown {
            enrollment: enrollment.clone(),
            message: format!("enrollment '{enrollment}' is not registered"),
        },
        RouteOutcome::NoDefault => RoutedResponse::NoDefault {
            message: "no X-AH-Enrollment header and no default enrollment is configured"
                .to_string(),
        },
    };
    write_frame(&mut stream, &response).await?;
    Ok(())
}

/// Single-shot client used by tests. Sends one [`RoutedRequest`] and
/// reads back one [`RoutedResponse`].
pub async fn send_request(socket: &Path, request: &RoutedRequest) -> Result<RoutedResponse> {
    let mut stream = UnixStream::connect(socket)
        .await
        .with_context(|| format!("connect to router socket {}", socket.display()))?;
    write_frame(&mut stream, request).await?;
    let resp: RoutedResponse = read_frame(&mut stream).await?;
    Ok(resp)
}

async fn write_frame<T: Serialize>(stream: &mut UnixStream, msg: &T) -> Result<()> {
    let payload = serde_json::to_vec(msg).context("serialize router frame")?;
    let len = u32::try_from(payload.len()).context("router frame too large")?;
    if len > MAX_FRAME_LEN {
        bail!("router frame exceeds {} bytes", MAX_FRAME_LEN);
    }
    stream.write_all(&len.to_be_bytes()).await.context("write frame length")?;
    stream.write_all(&payload).await.context("write frame payload")?;
    stream.flush().await.context("flush frame")?;
    Ok(())
}

async fn read_frame<T: serde::de::DeserializeOwned>(stream: &mut UnixStream) -> Result<T> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await.context("read frame length")?;
    let len = u32::from_be_bytes(len_buf);
    if len > MAX_FRAME_LEN {
        bail!("incoming router frame exceeds {} bytes", MAX_FRAME_LEN);
    }
    let mut payload = vec![0u8; len as usize];
    stream.read_exact(&mut payload).await.context("read frame payload")?;
    let parsed = serde_json::from_slice(&payload).context("parse router frame")?;
    Ok(parsed)
}
