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

use ah_ipc::{BoxedIpcStream, IpcListener};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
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
    // M12: on Windows the control socket is an `ah-ipc` named pipe, and
    // `\\.\pipe` is a flat, machine-global namespace — it has no
    // per-instance directory for the router pipe to sit inside the way
    // `$XDG_RUNTIME_DIR/agent-harbor/` does on Unix. Joining a constant
    // name onto that "parent" gives every enrollment daemon on the host
    // the *same* `\\.\pipe\enrollment-router.sock`, so a second daemon
    // (an SCM-hosted service alongside a developer's foreground one, or
    // two service instances) fails to bind and exits. Derive the router
    // pipe from the control pipe's own name instead, which keeps the
    // two adjacent while making the pair unique per instance.
    #[cfg(windows)]
    if let Some(name) = control_socket.file_name().and_then(|n| n.to_str()) {
        let parent = control_socket.parent().unwrap_or_else(|| Path::new(r"\\.\pipe"));
        let stem = name.strip_suffix(".sock").unwrap_or(name);
        return parent.join(format!("{stem}.enrollment-router.sock"));
    }
    let parent = control_socket.parent().unwrap_or_else(|| Path::new("/"));
    parent.join("enrollment-router.sock")
}

/// Bind the routing socket. Same `0600` permission story as the
/// M9 control socket. M11's production startup uses
/// [`bind_router_socket_secure`] instead to widen the group to
/// `ah-enroll-client` per Executor-Enrollment.md §2.3.1.
pub fn bind_router_socket(path: &Path) -> Result<IpcListener> {
    let listener = bind_router_listener(path)?;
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
) -> Result<IpcListener> {
    let listener = bind_router_listener(path)?;
    super::perm_setup::apply_perm_spec(
        backend,
        path,
        super::perm_setup::PermTarget::ClientSocket,
        groups,
    )
    .with_context(|| format!("apply M11 perms to router socket {}", path.display()))?;
    Ok(listener)
}

fn bind_router_listener(path: &Path) -> Result<IpcListener> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create runtime dir {}", parent.display()))?;
    }
    let _ = std::fs::remove_file(path);

    IpcListener::bind(path).with_context(|| format!("bind IPC listener at {}", path.display()))
}

/// Accept-loop for the router socket. Exits when `shutdown` is
/// notified.
pub async fn serve(mut listener: IpcListener, router: Arc<IpcRouter>, shutdown: Arc<Notify>) {
    loop {
        tokio::select! {
            _ = shutdown.notified() => {
                debug!(component = "ah-enrollment-router", "serve loop exiting on shutdown");
                break;
            }
            accept = listener.accept() => {
                match accept {
                    Ok(stream) => {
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

async fn handle_connection(mut stream: BoxedIpcStream, router: Arc<IpcRouter>) -> Result<()> {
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
    let mut stream = ah_ipc::connect(socket)
        .await
        .with_context(|| format!("connect to router socket {}", socket.display()))?;
    write_frame(&mut stream, request).await?;
    let resp: RoutedResponse = read_frame(&mut stream).await?;
    Ok(resp)
}

async fn write_frame<T: Serialize>(stream: &mut BoxedIpcStream, msg: &T) -> Result<()> {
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

async fn read_frame<T: serde::de::DeserializeOwned>(stream: &mut BoxedIpcStream) -> Result<T> {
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

#[cfg(test)]
mod tests {
    use super::router_socket_path;
    use std::path::Path;

    /// Unix keeps the M10 layout: a constant sibling name inside the
    /// per-instance runtime directory.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn router_socket_is_a_constant_sibling_of_the_control_socket_on_unix() {
        assert_eq!(
            router_socket_path(Path::new("/run/agent-harbor/enrollment-daemon.ctl.sock")),
            Path::new("/run/agent-harbor/enrollment-router.sock")
        );
    }

    /// M12 regression: `\\.\pipe` is a flat machine-global namespace,
    /// so two daemons must not derive the same router pipe name.
    ///
    /// The literal `\\.\pipe\` prefix matters: Rust parses it as a
    /// `Prefix::DeviceNS` rather than as ordinary path components, so a
    /// test written against a lookalike such as `\.\pipe\…` would
    /// exercise a completely different `parent()` / `file_name()` split
    /// from the one the daemon actually hits.
    #[cfg(windows)]
    #[test]
    #[serial_test::parallel(env)]
    fn router_pipe_is_unique_per_control_pipe_on_windows() {
        let a = router_socket_path(Path::new(r"\\.\pipe\ah-a.ctl"));
        let b = router_socket_path(Path::new(r"\\.\pipe\ah-b.ctl"));
        assert_ne!(
            a, b,
            "two enrollment daemons must not fight over one router pipe"
        );
        assert_eq!(
            a,
            Path::new(r"\\.\pipe\ah-a.ctl.enrollment-router.sock").to_path_buf()
        );
        // The pre-M12 behaviour, pinned as the thing that must not come
        // back: joining a constant name onto the "parent" of a pipe
        // path yields one machine-global name for every daemon.
        let old = |p: &Path| p.parent().unwrap().join("enrollment-router.sock");
        assert_eq!(
            old(Path::new(r"\\.\pipe\ah-a.ctl")),
            old(Path::new(r"\\.\pipe\ah-b.ctl")),
            "if these ever differ the constant-sibling scheme was safe after all"
        );
    }

    /// The `.sock` suffix is stripped so the derived name does not read
    /// `x.sock.enrollment-router.sock`.
    #[cfg(windows)]
    #[test]
    #[serial_test::parallel(env)]
    fn router_pipe_strips_a_trailing_sock_suffix() {
        assert_eq!(
            router_socket_path(Path::new(r"\\.\pipe\enrollment-daemon.ctl.sock")),
            Path::new(r"\\.\pipe\enrollment-daemon.ctl.enrollment-router.sock").to_path_buf()
        );
    }

    /// `ah-ipc` maps *any* Windows path onto `\\.\pipe\<sanitized>`, so
    /// the default control socket is an ordinary filesystem path under a
    /// per-user runtime directory. Two daemons sharing that directory
    /// still collided under the constant-sibling scheme, so the derived
    /// name must be per-instance there too.
    #[cfg(windows)]
    #[test]
    #[serial_test::parallel(env)]
    fn router_name_is_per_instance_for_a_filesystem_control_socket_too() {
        let a = router_socket_path(Path::new(r"C:\Temp\agent-harbor-0\a.ctl.sock"));
        let b = router_socket_path(Path::new(r"C:\Temp\agent-harbor-0\b.ctl.sock"));
        assert_ne!(a, b, "{a:?} vs {b:?}");
        assert_eq!(
            a,
            Path::new(r"C:\Temp\agent-harbor-0\a.ctl.enrollment-router.sock").to_path_buf()
        );
    }
}
