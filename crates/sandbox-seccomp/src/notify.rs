// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Seccomp notification handler with ADDFD injection.
//!
//! This module implements the seccomp user notification mechanism for intercepting
//! filesystem syscalls and implementing a dynamic read allow-list. When a syscall is
//! approved, the supervisor opens the file and injects the file descriptor directly
//! into the target process using the `SECCOMP_IOCTL_NOTIF_ADDFD` ioctl.
//!
//! ## ADDFD Injection
//!
//! The ADDFD mechanism (available since Linux 5.9) allows the supervisor to:
//! 1. Open the requested file in its own process
//! 2. Inject the resulting file descriptor into the target process's fd table
//! 3. Return the new fd number as the syscall result
//!
//! This approach provides TOCTOU safety because:
//! - The supervisor opens the file, not the sandboxed process
//! - The fd is injected atomically with the notification response (via `SECCOMP_ADDFD_FLAG_SEND`)
//! - The sandboxed process never directly accesses the filesystem
//!
//! ## References
//! - [seccomp_unotify(2)](https://man7.org/linux/man-pages/man2/seccomp_unotify.2.html)
//! - [Linux kernel seccomp.h](https://github.com/torvalds/linux/blob/master/include/uapi/linux/seccomp.h)

use crate::Result;
use crate::error::Error;
use crate::filter::{FsSyscallKind, notified_syscall_kind};
use crate::path_resolver::PathResolver;
use async_trait::async_trait;
use libseccomp_sys::*;
use sandbox_proto::supervisor::SupervisorClient as ProtoSupervisorClient;
use sandbox_proto::{
    AuditEntry, DEFAULT_SUPERVISOR_TIMEOUT_MS, FilesystemRequest, FilesystemResponse, Message,
};
use std::os::unix::io::RawFd;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

// =============================================================================
// SECCOMP ADDFD IOCTL DEFINITIONS
// =============================================================================
//
// These constants are from linux/seccomp.h. The ioctl number is calculated as:
//   _IOW('!', 3, struct seccomp_notif_addfd)
//
// Where:
//   - '!' = 0x21 (SECCOMP_IOC_MAGIC)
//   - direction = _IOW = 1 (write from userspace to kernel)
//   - size = 24 bytes (sizeof seccomp_notif_addfd)
//   - number = 3
//
// Formula: (direction << 30) | (size << 16) | (magic << 8) | number
//        = (1 << 30) | (24 << 16) | (0x21 << 8) | 3
//        = 0x40182103

/// The ioctl command for SECCOMP_IOCTL_NOTIF_ADDFD.
///
/// This ioctl installs a file descriptor from the supervisor's fd table into
/// the target process's fd table. On success, returns the new fd number in
/// the target process.
///
/// See: https://man7.org/linux/man-pages/man2/seccomp_unotify.2.html
const SECCOMP_IOCTL_NOTIF_ADDFD: libc::c_ulong = 0x40182103;

/// Supervisor client for communicating filesystem access decisions
#[async_trait]
pub trait SupervisorClient: Send + Sync {
    /// Request permission for filesystem access
    async fn request_access(&self, request: FilesystemRequest) -> Result<FilesystemResponse>;

    /// Send audit entry
    async fn send_audit(&self, entry: AuditEntry) -> Result<()>;
}

/// Default supervisor client using the bidirectional protocol from sandbox-proto.
///
/// This client wraps the `ProtoSupervisorClient` from sandbox-proto and adapts it
/// to the `SupervisorClient` trait used by the notification handler. It also maintains
/// a separate channel for audit messages which don't require responses.
///
/// ## Request-Response Flow
///
/// When `request_access` is called:
/// 1. A `SupervisorRequest` is created with a unique ID
/// 2. The request is sent to the supervisor via the request channel
/// 3. The client waits for a `SupervisorResponse` with the matching ID
/// 4. If no response arrives within the timeout, access is denied
///
/// ## Timeout Behavior
///
/// By default, requests timeout after `DEFAULT_SUPERVISOR_TIMEOUT_MS` milliseconds.
/// This can be configured via `ChannelSupervisorClient::with_timeout`.
pub struct ChannelSupervisorClient {
    /// The protocol client for bidirectional request-response communication
    proto_client: ProtoSupervisorClient,
    /// Channel for sending audit entries (fire-and-forget, no response needed)
    audit_tx: mpsc::UnboundedSender<Message>,
    /// Timeout for supervisor requests
    timeout: Duration,
}

impl ChannelSupervisorClient {
    /// Creates a new supervisor client with the default timeout.
    ///
    /// ## Arguments
    ///
    /// * `proto_client` - The protocol client for request-response communication
    /// * `audit_tx` - Channel for sending audit entries
    pub fn new(
        proto_client: ProtoSupervisorClient,
        audit_tx: mpsc::UnboundedSender<Message>,
    ) -> Self {
        Self {
            proto_client,
            audit_tx,
            timeout: Duration::from_millis(DEFAULT_SUPERVISOR_TIMEOUT_MS),
        }
    }

    /// Creates a new supervisor client with a custom timeout.
    ///
    /// ## Arguments
    ///
    /// * `proto_client` - The protocol client for request-response communication
    /// * `audit_tx` - Channel for sending audit entries
    /// * `timeout` - Maximum time to wait for supervisor responses
    pub fn with_timeout(
        proto_client: ProtoSupervisorClient,
        audit_tx: mpsc::UnboundedSender<Message>,
        timeout: Duration,
    ) -> Self {
        Self {
            proto_client,
            audit_tx,
            timeout,
        }
    }

    /// Creates a legacy-compatible client that sends requests to a message channel
    /// but doesn't wait for responses (always denies).
    ///
    /// This is useful for backward compatibility with code that uses the old
    /// unidirectional message channel approach.
    ///
    /// ## Arguments
    ///
    /// * `tx` - Channel for sending messages (used for both requests and audit entries)
    ///
    /// ## Warning
    ///
    /// This client will always deny requests since there's no response channel.
    /// Use `new()` with a proper `ProtoSupervisorClient` for bidirectional communication.
    #[deprecated(
        since = "0.2.0",
        note = "Use new() with ProtoSupervisorClient for bidirectional communication"
    )]
    pub fn legacy(tx: mpsc::UnboundedSender<Message>) -> LegacyChannelSupervisorClient {
        LegacyChannelSupervisorClient { tx }
    }
}

impl Clone for ChannelSupervisorClient {
    fn clone(&self) -> Self {
        Self {
            proto_client: self.proto_client.clone(),
            audit_tx: self.audit_tx.clone(),
            timeout: self.timeout,
        }
    }
}

#[async_trait]
impl SupervisorClient for ChannelSupervisorClient {
    async fn request_access(&self, request: FilesystemRequest) -> Result<FilesystemResponse> {
        // Use the protocol client to send the request and wait for a response
        match self.proto_client.request_access(request.clone(), self.timeout).await {
            Ok(response) => Ok(response),
            Err(sandbox_proto::supervisor::SupervisorError::Timeout) => {
                warn!(
                    "Supervisor request timed out after {:?} for path: {}",
                    self.timeout, request.path
                );
                Ok(FilesystemResponse {
                    allow: false,
                    reason: Some(format!(
                        "Request timed out after {} seconds",
                        self.timeout.as_secs()
                    )),
                })
            }
            Err(sandbox_proto::supervisor::SupervisorError::RequestChannelClosed) => {
                warn!(
                    "Supervisor disconnected while processing request for: {}",
                    request.path
                );
                Ok(FilesystemResponse {
                    allow: false,
                    reason: Some("Supervisor disconnected".into()),
                })
            }
            Err(sandbox_proto::supervisor::SupervisorError::ResponseChannelClosed) => {
                warn!(
                    "Response channel closed while waiting for: {}",
                    request.path
                );
                Ok(FilesystemResponse {
                    allow: false,
                    reason: Some("Response channel closed".into()),
                })
            }
            Err(e) => {
                warn!("Supervisor protocol error for {}: {}", request.path, e);
                Ok(FilesystemResponse {
                    allow: false,
                    reason: Some(format!("Protocol error: {}", e)),
                })
            }
        }
    }

    async fn send_audit(&self, entry: AuditEntry) -> Result<()> {
        let message = Message::Audit(entry);
        self.audit_tx
            .send(message)
            .map_err(|e| Error::Notification(format!("Failed to send audit entry: {}", e)))?;
        Ok(())
    }
}

/// Legacy supervisor client for backward compatibility.
///
/// This client uses the old unidirectional message channel approach.
/// It sends requests but cannot receive responses, so it always denies.
///
/// ## Migration
///
/// To migrate to the bidirectional protocol:
///
/// ```rust,ignore
/// // Old code:
/// let client = ChannelSupervisorClient::legacy(tx);
///
/// // New code:
/// use sandbox_proto::supervisor::SupervisorChannel;
/// let (proto_client, server) = SupervisorChannel::new();
/// let client = ChannelSupervisorClient::new(proto_client, audit_tx);
/// // Spawn server to handle requests...
/// ```
pub struct LegacyChannelSupervisorClient {
    tx: mpsc::UnboundedSender<Message>,
}

#[async_trait]
impl SupervisorClient for LegacyChannelSupervisorClient {
    async fn request_access(&self, request: FilesystemRequest) -> Result<FilesystemResponse> {
        let message = Message::FilesystemRequest(request.clone());

        // Send request (fire-and-forget)
        self.tx.send(message).map_err(|e| {
            Error::Notification(format!("Failed to send filesystem request: {}", e))
        })?;

        // Cannot receive responses - always deny
        Ok(FilesystemResponse {
            allow: false,
            reason: Some("No supervisor configured (legacy client)".into()),
        })
    }

    async fn send_audit(&self, entry: AuditEntry) -> Result<()> {
        let message = Message::Audit(entry);
        self.tx
            .send(message)
            .map_err(|e| Error::Notification(format!("Failed to send audit entry: {}", e)))?;
        Ok(())
    }
}

/// Index in `seccomp_data.args` of the pathname a stat- or access-family
/// syscall names: the `*at` forms (`newfstatat`, `statx`, `faccessat`,
/// `faccessat2`) take a directory descriptor first, `stat`, `lstat` and
/// `access` take the pathname first.
fn stat_or_access_pathname_arg(syscall: i32) -> usize {
    match libc::c_long::from(syscall) {
        libc::SYS_newfstatat | libc::SYS_statx | libc::SYS_faccessat | libc::SYS_faccessat2 => 1,
        _ => 0,
    }
}

/// Seccomp notification handler
pub struct NotificationHandler {
    supervisor: Box<dyn SupervisorClient>,
    path_resolver: PathResolver,
    notify_fd: Option<RawFd>,
}

impl NotificationHandler {
    /// Create a new notification handler with a bidirectional supervisor client.
    ///
    /// ## Arguments
    ///
    /// * `supervisor_client` - The protocol client for request-response communication
    /// * `audit_tx` - Channel for sending audit entries (fire-and-forget)
    /// * `path_resolver` - Resolver for securely resolving filesystem paths
    pub fn new(
        supervisor_client: ProtoSupervisorClient,
        audit_tx: mpsc::UnboundedSender<Message>,
        path_resolver: PathResolver,
    ) -> Self {
        let supervisor = Box::new(ChannelSupervisorClient::new(supervisor_client, audit_tx));

        Self {
            supervisor,
            path_resolver,
            notify_fd: None,
        }
    }

    /// Create a new notification handler with a custom supervisor client implementation.
    ///
    /// This is useful for testing or for implementing custom supervisor policies.
    pub fn with_supervisor(
        supervisor: Box<dyn SupervisorClient>,
        path_resolver: PathResolver,
    ) -> Self {
        Self {
            supervisor,
            path_resolver,
            notify_fd: None,
        }
    }

    /// Create a new notification handler using the legacy unidirectional channel.
    ///
    /// ## Warning
    ///
    /// This method creates a client that always denies requests since there's
    /// no response channel. Use `new()` for production use.
    #[deprecated(
        since = "0.2.0",
        note = "Use new() with SupervisorChannel for bidirectional communication"
    )]
    #[allow(deprecated)]
    pub fn legacy(
        supervisor_tx: mpsc::UnboundedSender<Message>,
        path_resolver: PathResolver,
    ) -> Self {
        let supervisor = Box::new(ChannelSupervisorClient::legacy(supervisor_tx));

        Self {
            supervisor,
            path_resolver,
            notify_fd: None,
        }
    }

    /// Prepares the handler to answer notifications from a listener the
    /// caller owns ([`Self::handle_next`]): opens the path resolver's root.
    ///
    /// [`Self::run`] does this itself, on its own copy of the resolver.
    pub fn initialize(&mut self) -> Result<()> {
        self.path_resolver.initialize()
    }

    /// Receives one notification from `listener`, a seccomp listener
    /// (`SECCOMP_FILTER_FLAG_NEW_LISTENER`) the caller owns, and answers it.
    ///
    /// This is the step [`Self::run`] repeats on the listener it asks
    /// libseccomp for. It serves a caller that installs the filter and keeps
    /// the listener itself, such as a test that runs the filtered workload in
    /// a child process. Call [`Self::initialize`] first.
    pub async fn handle_next(&self, listener: RawFd) -> Result<()> {
        self.handle_notification(listener, &self.path_resolver).await
    }

    /// Answers `request`, a notification the caller received from
    /// `listener` itself (`SECCOMP_IOCTL_NOTIF_RECV`).
    ///
    /// [`Self::handle_next`] is this step after receiving the notification.
    /// Call [`Self::initialize`] first.
    pub async fn handle_received(&self, listener: RawFd, request: &seccomp_notif) -> Result<()> {
        self.answer_notification(listener, request, &self.path_resolver).await
    }

    /// Run the notification handler loop
    pub async fn run(mut self) -> Result<()> {
        info!("Starting seccomp notification handler");

        // Initialize path resolver
        let mut path_resolver = self.path_resolver.clone();
        path_resolver.initialize()?;

        // Get the notification file descriptor
        // Note: We need to pass NULL as context since we're using the global context
        let notify_fd = unsafe { seccomp_notify_fd(std::ptr::null()) };
        if notify_fd < 0 {
            return Err(Error::Notification(
                "Failed to get seccomp notify fd".into(),
            ));
        }
        self.notify_fd = Some(notify_fd);

        // Create epoll instance for monitoring the notify fd
        let epoll_fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
        if epoll_fd < 0 {
            return Err(Error::Notification(
                "Failed to create epoll instance".into(),
            ));
        }

        // Add notify fd to epoll
        let mut event = libc::epoll_event {
            events: (libc::EPOLLIN | libc::EPOLLERR | libc::EPOLLHUP) as u32,
            u64: notify_fd as u64,
        };

        if unsafe { libc::epoll_ctl(epoll_fd, libc::EPOLL_CTL_ADD, notify_fd, &mut event) } < 0 {
            unsafe { libc::close(epoll_fd) };
            return Err(Error::Notification(
                "Failed to add notify fd to epoll".into(),
            ));
        }

        let mut events = [libc::epoll_event { events: 0, u64: 0 }; 1];

        loop {
            // Wait for notifications
            let n = unsafe { libc::epoll_wait(epoll_fd, events.as_mut_ptr(), 1, -1) };
            if n < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                warn!("epoll_wait failed: {}", std::io::Error::last_os_error());
                break;
            }

            if n > 0 && (events[0].events & libc::EPOLLIN as u32) != 0 {
                if let Err(e) = self.handle_notification(notify_fd, &path_resolver).await {
                    warn!("Failed to handle notification: {}", e);
                }
            }
        }

        unsafe { libc::close(epoll_fd) };
        info!("Seccomp notification handler stopped");
        Ok(())
    }

    /// Handle a single seccomp notification.
    ///
    /// This is the main dispatch function that receives a notification from the kernel,
    /// determines the syscall type, and routes it to the appropriate handler.
    ///
    /// ## Response handling
    ///
    /// Most handlers return a `seccomp_notif_resp` which we send via `seccomp_notify_respond`.
    /// However, `handle_open_request` may use ADDFD with `SECCOMP_ADDFD_FLAG_SEND`, which
    /// atomically injects the fd AND completes the notification. In that case, it returns
    /// `None` to indicate no separate response should be sent.
    async fn handle_notification(
        &self,
        notify_fd: RawFd,
        path_resolver: &PathResolver,
    ) -> Result<()> {
        let mut req = seccomp_notif {
            id: 0,
            pid: 0,
            flags: 0,
            data: libseccomp_sys::seccomp_data {
                nr: 0,
                arch: 0,
                instruction_pointer: 0,
                args: [0; 6],
            },
        };

        // Receive the notification
        let ret = unsafe { seccomp_notify_receive(notify_fd, &mut req) };
        if ret != 0 {
            return Err(Error::Notification(format!(
                "Failed to receive seccomp notification: {}",
                ret
            )));
        }

        self.answer_notification(notify_fd, &req, path_resolver).await
    }

    /// Dispatches a received notification to its handler and sends the
    /// handler's response.
    async fn answer_notification(
        &self,
        notify_fd: RawFd,
        req: &seccomp_notif,
        path_resolver: &PathResolver,
    ) -> Result<()> {
        debug!(
            "Received seccomp notification: syscall={}, pid={}",
            req.data.nr, req.pid
        );

        // Process the notification based on syscall type. The filter's own
        // table (`crate::filter`) names the handler of every syscall it sends
        // here, so the filter and this dispatch cannot disagree on which
        // handler answers a syscall. Each handler still decides by itself
        // which argument holds the pathname (`stat_or_access_pathname_arg`
        // for the stat and access handlers).
        // `handle_open_request` returns `Option<seccomp_notif_resp>`:
        //   - `Some(resp)`: We need to send the response
        //   - `None`: Response was already sent via ADDFD with FLAG_SEND
        //
        // Other handlers always return `Some(resp)` wrapped in `Ok(Some(...))`.
        let maybe_response: Option<seccomp_notif_resp> =
            match notified_syscall_kind(libc::c_long::from(req.data.nr)) {
                Some(FsSyscallKind::Open) => {
                    self.handle_open_request(notify_fd, req, path_resolver).await?
                }
                Some(FsSyscallKind::Stat) => {
                    Some(self.handle_stat_request(req, path_resolver).await?)
                }
                Some(FsSyscallKind::Access) => {
                    Some(self.handle_access_request(req, path_resolver).await?)
                }
                Some(FsSyscallKind::Exec) => {
                    Some(self.handle_exec_request(req, path_resolver).await?)
                }
                None => {
                    // Unknown syscall - deny
                    warn!("Unknown syscall in notification: {}", req.data.nr);
                    Some(seccomp_notif_resp {
                        id: req.id,
                        val: -libc::EACCES as i64,
                        error: -libc::EACCES,
                        flags: 0,
                    })
                }
            };

        // Send the response if we have one.
        // If `maybe_response` is `None`, the notification was already completed
        // by `inject_fd_for_path` using ADDFD with SECCOMP_ADDFD_FLAG_SEND.
        if let Some(mut response) = maybe_response {
            let ret = unsafe { seccomp_notify_respond(notify_fd, &mut response) };
            if ret != 0 {
                return Err(Error::Notification(format!(
                    "Failed to send seccomp response: {}",
                    ret
                )));
            }
        }

        Ok(())
    }

    /// Handle open/openat syscalls.
    ///
    /// This function intercepts `open()` and `openat()` syscalls, resolves the requested
    /// path securely, asks the supervisor for permission, and if approved, opens the file
    /// and injects the resulting file descriptor into the target process using ADDFD.
    ///
    /// ## Return Value
    ///
    /// Returns `Ok(Some(response))` when the caller should send the response via
    /// `seccomp_notify_respond`. Returns `Ok(None)` when the notification was already
    /// completed via ADDFD with `SECCOMP_ADDFD_FLAG_SEND` (which atomically injects
    /// the fd and completes the notification).
    ///
    /// ## Syscall argument layouts
    ///
    /// - `open(pathname, flags, mode)`:
    ///   - arg0: pathname pointer
    ///   - arg1: flags (O_RDONLY, O_WRONLY, etc.)
    ///   - arg2: mode (only used with O_CREAT)
    ///
    /// - `openat(dirfd, pathname, flags, mode)`:
    ///   - arg0: dirfd (or AT_FDCWD)
    ///   - arg1: pathname pointer
    ///   - arg2: flags
    ///   - arg3: mode
    ///
    /// ## TOCTOU Safety
    ///
    /// When using `SECCOMP_ADDFD_FLAG_SEND`, the fd injection and notification response
    /// happen atomically. This prevents TOCTOU attacks where the target process could
    /// manipulate the path between the supervisor's permission check and the actual open.
    /// The supervisor is the one opening the file, not the sandboxed process.
    ///
    /// ## Remaining TOCTOU considerations
    ///
    /// - The path is read from the target's memory space, which could theoretically be
    ///   modified by another thread. However, seccomp notify provides the notification ID
    ///   which can be used with `SECCOMP_IOCTL_NOTIF_ID_VALID` to detect if the target
    ///   has exited or been signaled, invalidating the notification.
    /// - Symlink races are prevented by the path resolver using `openat2()` with
    ///   `RESOLVE_NO_MAGICLINKS` and `RESOLVE_NO_SYMLINKS` flags.
    async fn handle_open_request(
        &self,
        notify_fd: RawFd,
        req: &seccomp_notif,
        path_resolver: &PathResolver,
    ) -> Result<Option<seccomp_notif_resp>> {
        // Extract path and flags from syscall arguments based on syscall type
        let (pathname_ptr, open_flags, _mode) = if req.data.nr == libc::SYS_openat as i32 {
            // openat(dirfd, pathname, flags, mode)
            (
                req.data.args[1] as *const libc::c_char,
                req.data.args[2] as i32,
                req.data.args[3] as u32,
            )
        } else {
            // open(pathname, flags, mode)
            (
                req.data.args[0] as *const libc::c_char,
                req.data.args[1] as i32,
                req.data.args[2] as u32,
            )
        };

        // SAFETY: We're reading from the target process's memory. The path pointer
        // comes from the seccomp notification which snapshots the syscall arguments.
        // We should validate the notification ID is still valid before trusting this.
        let pathname = unsafe { std::ffi::CStr::from_ptr(pathname_ptr) }
            .to_str()
            .map_err(|_| Error::Notification("Invalid pathname in open syscall".into()))?;

        // Resolve the path securely using openat2 with path traversal protections
        let resolved_path = path_resolver.resolve_path(std::path::Path::new(pathname))?;

        // Determine the operation type based on flags
        let operation = if open_flags & libc::O_WRONLY != 0 || open_flags & libc::O_RDWR != 0 {
            "write"
        } else {
            "read"
        };

        // Create filesystem request for the supervisor
        let fs_request = FilesystemRequest {
            path: resolved_path.to_string_lossy().to_string(),
            operation: operation.to_string(),
            pid: req.pid,
        };

        // Ask supervisor for permission
        let response = self.supervisor.request_access(fs_request).await?;

        // Send audit entry
        let audit_entry = AuditEntry {
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
            event: "fs_access".to_string(),
            details: serde_json::json!({
                "path": pathname,
                "resolved_path": resolved_path.to_string_lossy(),
                "operation": "open",
                "flags": open_flags,
                "pid": req.pid,
                "allowed": response.allow
            }),
        };
        let _ = self.supervisor.send_audit(audit_entry).await;

        if response.allow {
            // Access approved - perform ADDFD injection
            // We use SECCOMP_ADDFD_FLAG_SEND to atomically inject the fd and respond
            // to the notification, preventing TOCTOU attacks.
            match self.inject_fd_for_path(notify_fd, req.id, &resolved_path, open_flags).await {
                Ok(injected_fd) => {
                    debug!(
                        "Successfully injected fd {} for path {:?} into pid {}",
                        injected_fd, resolved_path, req.pid
                    );
                    // When using SECCOMP_ADDFD_FLAG_SEND, the ioctl already responds
                    // to the notification atomically. Returning None tells the caller
                    // not to call seccomp_notify_respond (which would fail anyway since
                    // the notification is already complete).
                    Ok(None)
                }
                Err(e) => {
                    warn!(
                        "Failed to inject fd for path {:?}: {}, returning EACCES",
                        resolved_path, e
                    );
                    // If injection fails, we need to send a deny response manually.
                    // Note: If the injection failed because ADDFD partially succeeded
                    // (e.g., ENOENT because the notification became invalid), attempting
                    // to send a response here may also fail, but that's acceptable.
                    Ok(Some(seccomp_notif_resp {
                        id: req.id,
                        val: -libc::EACCES as i64,
                        error: -libc::EACCES,
                        flags: 0,
                    }))
                }
            }
        } else {
            // Deny access - return response for caller to send
            Ok(Some(seccomp_notif_resp {
                id: req.id,
                val: -libc::EACCES as i64,
                error: -libc::EACCES,
                flags: 0,
            }))
        }
    }

    /// Handle stat syscalls
    async fn handle_stat_request(
        &self,
        req: &seccomp_notif,
        path_resolver: &PathResolver,
    ) -> Result<seccomp_notif_resp> {
        // For stat operations, we allow them to proceed but log them
        let ptr = req.data.args[stat_or_access_pathname_arg(req.data.nr)] as *const libc::c_char;
        let pathname = unsafe { std::ffi::CStr::from_ptr(ptr) }
            .to_str()
            .map_err(|_| Error::Notification("Invalid pathname in stat syscall".into()))?;

        let _resolved_path = path_resolver.resolve_path(std::path::Path::new(pathname))?;

        // For now, allow stat operations but audit them
        let audit_entry = AuditEntry {
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
            event: "fs_access".to_string(),
            details: serde_json::json!({
                "path": pathname,
                "operation": "stat",
                "pid": req.pid,
                "allowed": true
            }),
        };
        let _ = self.supervisor.send_audit(audit_entry).await;

        Ok(seccomp_notif_resp {
            id: req.id,
            val: 0, // Allow
            error: 0,
            flags: 0,
        })
    }

    /// Handle access syscalls
    async fn handle_access_request(
        &self,
        req: &seccomp_notif,
        path_resolver: &PathResolver,
    ) -> Result<seccomp_notif_resp> {
        // Similar to stat, allow access operations but audit them
        let ptr = req.data.args[stat_or_access_pathname_arg(req.data.nr)] as *const libc::c_char;
        let pathname = unsafe { std::ffi::CStr::from_ptr(ptr) }
            .to_str()
            .map_err(|_| Error::Notification("Invalid pathname in access syscall".into()))?;

        let _resolved_path = path_resolver.resolve_path(std::path::Path::new(pathname))?;

        let audit_entry = AuditEntry {
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
            event: "fs_access".to_string(),
            details: serde_json::json!({
                "path": pathname,
                "operation": "access",
                "pid": req.pid,
                "allowed": true
            }),
        };
        let _ = self.supervisor.send_audit(audit_entry).await;

        Ok(seccomp_notif_resp {
            id: req.id,
            val: 0, // Allow
            error: 0,
            flags: 0,
        })
    }

    /// Handle exec syscalls
    async fn handle_exec_request(
        &self,
        req: &seccomp_notif,
        path_resolver: &PathResolver,
    ) -> Result<seccomp_notif_resp> {
        // Extract executable path
        let pathname = unsafe { std::ffi::CStr::from_ptr(req.data.args[0] as *const libc::c_char) }
            .to_str()
            .map_err(|_| Error::Notification("Invalid pathname in exec syscall".into()))?;

        let resolved_path = path_resolver.resolve_path(std::path::Path::new(pathname))?;

        // Create filesystem request for execution
        let fs_request = FilesystemRequest {
            path: resolved_path.to_string_lossy().to_string(),
            operation: "execute".to_string(),
            pid: req.pid,
        };

        let response = self.supervisor.request_access(fs_request).await?;

        let audit_entry = AuditEntry {
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
            event: "fs_access".to_string(),
            details: serde_json::json!({
                "path": pathname,
                "operation": "execute",
                "pid": req.pid,
                "allowed": response.allow
            }),
        };
        let _ = self.supervisor.send_audit(audit_entry).await;

        if response.allow {
            // For exec, we allow the syscall to proceed normally
            Ok(seccomp_notif_resp {
                id: req.id,
                val: 0,
                error: 0,
                flags: 0,
            })
        } else {
            Ok(seccomp_notif_resp {
                id: req.id,
                val: -libc::EACCES as i64,
                error: -libc::EACCES,
                flags: 0,
            })
        }
    }

    /// Inject a file descriptor for the given path into the target process.
    ///
    /// This function implements the ADDFD injection mechanism:
    /// 1. Opens the file in the supervisor process with the requested flags
    /// 2. Uses `SECCOMP_IOCTL_NOTIF_ADDFD` with `SECCOMP_ADDFD_FLAG_SEND` to atomically:
    ///    - Install the fd into the target process's fd table
    ///    - Complete the seccomp notification with the new fd as the return value
    ///
    /// ## Arguments
    ///
    /// - `notify_fd`: The seccomp listener the notification came from
    /// - `notif_id`: The seccomp notification ID from the intercepted syscall
    /// - `path`: The resolved filesystem path to open
    /// - `open_flags`: The open flags from the original syscall (O_RDONLY, O_WRONLY, etc.)
    ///
    /// ## Returns
    ///
    /// On success, returns the fd number that was injected into the target process.
    /// This is the value that the target's `open()` syscall will return.
    ///
    /// ## Errors
    ///
    /// - `Error::FdInjection`: If opening the file or the ADDFD ioctl fails
    /// - `Error::NotificationIdInvalid`: If the target process has exited or been signaled
    ///
    /// ## TOCTOU Safety
    ///
    /// By using `SECCOMP_ADDFD_FLAG_SEND`, the fd injection and notification completion
    /// happen atomically. The supervisor opens the file (not the target), so the target
    /// cannot manipulate the path after approval.
    ///
    /// ## Linux Version Requirements
    ///
    /// - `SECCOMP_IOCTL_NOTIF_ADDFD`: Linux 5.9+
    /// - `SECCOMP_ADDFD_FLAG_SEND`: Linux 5.9+
    async fn inject_fd_for_path(
        &self,
        notify_fd: RawFd,
        notif_id: u64,
        path: &std::path::Path,
        open_flags: i32,
    ) -> Result<i32> {
        // First, verify the notification is still valid. This helps detect if the
        // target process has exited or been signaled (e.g., by another thread calling exit()).
        // See: https://man7.org/linux/man-pages/man2/seccomp_unotify.2.html
        let id_valid_result = unsafe { seccomp_notify_id_valid(notify_fd, notif_id) };
        if id_valid_result != 0 {
            return Err(Error::NotificationIdInvalid);
        }

        // Sanitize the open flags for safety:
        // - Remove O_CREAT, O_EXCL, O_TRUNC which could create/modify files unexpectedly
        // - Keep access mode (O_RDONLY, O_WRONLY, O_RDWR)
        // - Keep useful flags like O_NONBLOCK, O_SYNC, O_NOFOLLOW, etc.
        //
        // Note: We're being conservative here. A production implementation might
        // want to be more permissive based on the supervisor's policy.
        let sanitized_flags = open_flags
            & (libc::O_ACCMODE    // O_RDONLY | O_WRONLY | O_RDWR
             | libc::O_APPEND
             | libc::O_NONBLOCK
             | libc::O_SYNC
             | libc::O_DSYNC
             | libc::O_RSYNC
             | libc::O_NOATIME
             | libc::O_LARGEFILE
             | libc::O_CLOEXEC
             | libc::O_NOCTTY
             | libc::O_NOFOLLOW
             | libc::O_DIRECTORY);

        // Open the file in the supervisor process
        let path_cstr =
            std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).map_err(|_| {
                Error::FdInjection(format!("Invalid path (contains null byte): {:?}", path))
            })?;

        // SAFETY: We're calling libc::open with a valid CString path.
        // The path has been resolved by the path_resolver which validates it.
        let supervisor_fd = unsafe { libc::open(path_cstr.as_ptr(), sanitized_flags) };
        if supervisor_fd < 0 {
            let errno = std::io::Error::last_os_error();
            return Err(Error::FdInjection(format!(
                "Failed to open {:?} with flags {}: {}",
                path, sanitized_flags, errno
            )));
        }

        // Create the ADDFD request structure
        // Using SECCOMP_ADDFD_FLAG_SEND to atomically inject the fd AND complete the notification
        //
        // From linux/seccomp.h:
        //   SECCOMP_ADDFD_FLAG_SETFD: Use newfd as the exact fd number in the target
        //   SECCOMP_ADDFD_FLAG_SEND:  Atomically add the fd and complete the notification
        //
        // We use FLAG_SEND to prevent TOCTOU between injection and notification completion.
        // We don't use FLAG_SETFD so the kernel picks the lowest available fd number.
        let addfd_req = seccomp_notif_addfd {
            id: notif_id,
            flags: SECCOMP_ADDFD_FLAG_SEND,
            srcfd: supervisor_fd as u32,
            newfd: 0,       // Ignored when FLAG_SETFD is not set
            newfd_flags: 0, // Could use O_CLOEXEC here if desired
        };

        // Perform the ADDFD ioctl
        // On success, returns the fd number in the target process (>= 0)
        // On failure, returns -1 and sets errno
        //
        // SAFETY: We're calling ioctl with a valid fd and properly initialized structure.
        // The structure is repr(C) and matches the kernel's expected layout.
        // Note: We cast the ioctl constant to `_` because:
        // - glibc ioctl expects `unsigned long` (c_ulong)
        // - musl ioctl expects `int` (c_int)
        let result = unsafe {
            libc::ioctl(
                notify_fd,
                SECCOMP_IOCTL_NOTIF_ADDFD as _,
                &addfd_req as *const _,
            )
        };

        // Close our copy of the fd - it's now been transferred to the target
        // SAFETY: supervisor_fd is a valid fd we opened above
        unsafe { libc::close(supervisor_fd) };

        if result < 0 {
            let errno = std::io::Error::last_os_error();
            // Check for common error cases
            if errno.raw_os_error() == Some(libc::ENOENT) {
                // The notification ID is no longer valid (target exited/signaled)
                return Err(Error::NotificationIdInvalid);
            }
            return Err(Error::FdInjection(format!(
                "ADDFD ioctl failed for {:?}: {} (errno={})",
                path,
                errno,
                errno.raw_os_error().unwrap_or(-1)
            )));
        }

        // The ioctl returns the fd number that was assigned in the target process
        let target_fd = result as i32;

        info!(
            "Injected fd {} for path {:?} (supervisor fd was {})",
            target_fd, path, supervisor_fd
        );

        Ok(target_fd)
    }
}

impl Drop for NotificationHandler {
    fn drop(&mut self) {
        if let Some(fd) = self.notify_fd {
            unsafe { libc::close(fd) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sandbox_proto::supervisor::SupervisorChannel;
    use std::sync::Arc;
    use tokio::sync::Mutex as TokioMutex;

    /// A mock supervisor client that always denies requests.
    /// Used for testing the denial flow and EACCES response.
    struct MockDenyingSupervisor {
        /// Records all requests received for verification
        requests: Arc<TokioMutex<Vec<FilesystemRequest>>>,
        /// The reason to include in deny responses
        deny_reason: String,
    }

    impl MockDenyingSupervisor {
        fn new(deny_reason: &str) -> Self {
            Self {
                requests: Arc::new(TokioMutex::new(Vec::new())),
                deny_reason: deny_reason.to_string(),
            }
        }

        async fn get_requests(&self) -> Vec<FilesystemRequest> {
            self.requests.lock().await.clone()
        }
    }

    #[async_trait]
    impl SupervisorClient for MockDenyingSupervisor {
        async fn request_access(&self, request: FilesystemRequest) -> Result<FilesystemResponse> {
            // Record the request
            self.requests.lock().await.push(request);

            // Always deny with the configured reason
            Ok(FilesystemResponse {
                allow: false,
                reason: Some(self.deny_reason.clone()),
            })
        }

        async fn send_audit(&self, _entry: AuditEntry) -> Result<()> {
            // Accept but don't do anything with audit entries in this mock
            Ok(())
        }
    }

    /// A mock supervisor client that always allows requests.
    struct MockAllowingSupervisor {
        requests: Arc<TokioMutex<Vec<FilesystemRequest>>>,
    }

    impl MockAllowingSupervisor {
        fn new() -> Self {
            Self {
                requests: Arc::new(TokioMutex::new(Vec::new())),
            }
        }
    }

    #[async_trait]
    impl SupervisorClient for MockAllowingSupervisor {
        async fn request_access(&self, request: FilesystemRequest) -> Result<FilesystemResponse> {
            self.requests.lock().await.push(request);
            Ok(FilesystemResponse {
                allow: true,
                reason: None,
            })
        }

        async fn send_audit(&self, _entry: AuditEntry) -> Result<()> {
            Ok(())
        }
    }

    /// Verifies that the denying supervisor returns EACCES-style response.
    /// This tests the protocol message flow for denied access.
    #[tokio::test]
    async fn test_denying_supervisor_returns_deny_response() {
        let supervisor = MockDenyingSupervisor::new("Access denied by policy");

        let request = FilesystemRequest {
            path: "/etc/passwd".to_string(),
            operation: "read".to_string(),
            pid: 12345,
        };

        let response = supervisor.request_access(request.clone()).await.unwrap();

        // Verify the response indicates denial
        assert!(
            !response.allow,
            "Denying supervisor should return allow=false"
        );
        assert_eq!(
            response.reason,
            Some("Access denied by policy".to_string()),
            "Deny reason should match configured reason"
        );

        // Verify the request was recorded
        let requests = supervisor.get_requests().await;
        assert_eq!(requests.len(), 1, "Should have recorded one request");
        assert_eq!(requests[0].path, "/etc/passwd");
        assert_eq!(requests[0].operation, "read");
        assert_eq!(requests[0].pid, 12345);
    }

    /// Verifies that the allowing supervisor returns allow response.
    #[tokio::test]
    async fn test_allowing_supervisor_returns_allow_response() {
        let supervisor = MockAllowingSupervisor::new();

        let request = FilesystemRequest {
            path: "/home/user/allowed.txt".to_string(),
            operation: "read".to_string(),
            pid: 54321,
        };

        let response = supervisor.request_access(request).await.unwrap();

        assert!(
            response.allow,
            "Allowing supervisor should return allow=true"
        );
        assert!(
            response.reason.is_none(),
            "Allow response should have no reason"
        );
    }

    // =========================================================================
    // BIDIRECTIONAL PROTOCOL TESTS
    // =========================================================================

    /// Verifies that ChannelSupervisorClient correctly receives allow responses
    /// from the supervisor via the bidirectional protocol.
    #[tokio::test]
    async fn test_channel_supervisor_client_receives_allow_response() {
        let (proto_client, server) = SupervisorChannel::new();
        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();
        let client = ChannelSupervisorClient::new(proto_client, audit_tx);

        // Spawn server task that allows all requests
        let server_handle = tokio::spawn(async move {
            let request = server.recv_request().await.unwrap();
            server.send_allow(request.request_id).await.unwrap();
        });

        let request = FilesystemRequest {
            path: "/etc/passwd".to_string(),
            operation: "read".to_string(),
            pid: 1234,
        };

        let response = client.request_access(request).await.unwrap();

        assert!(response.allow, "Response should allow access");
        assert!(
            response.reason.is_none(),
            "Allow response should have no reason"
        );

        server_handle.await.unwrap();
    }

    /// Verifies that ChannelSupervisorClient correctly receives deny responses
    /// from the supervisor via the bidirectional protocol.
    #[tokio::test]
    async fn test_channel_supervisor_client_receives_deny_response() {
        let (proto_client, server) = SupervisorChannel::new();
        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();
        let client = ChannelSupervisorClient::new(proto_client, audit_tx);

        // Spawn server task that denies all requests
        let server_handle = tokio::spawn(async move {
            let request = server.recv_request().await.unwrap();
            server
                .send_deny(request.request_id, Some("Policy violation".to_string()))
                .await
                .unwrap();
        });

        let request = FilesystemRequest {
            path: "/etc/shadow".to_string(),
            operation: "read".to_string(),
            pid: 1234,
        };

        let response = client.request_access(request).await.unwrap();

        assert!(!response.allow, "Response should deny access");
        assert_eq!(
            response.reason,
            Some("Policy violation".to_string()),
            "Deny reason should match"
        );

        server_handle.await.unwrap();
    }

    /// Verifies that ChannelSupervisorClient handles request timeouts correctly.
    #[tokio::test]
    async fn test_channel_supervisor_client_timeout() {
        let (proto_client, _server) = SupervisorChannel::new();
        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();

        // Create client with a short timeout
        let client = ChannelSupervisorClient::with_timeout(
            proto_client,
            audit_tx,
            Duration::from_millis(50),
        );

        // Don't respond to the request - it should timeout
        let request = FilesystemRequest {
            path: "/test".to_string(),
            operation: "read".to_string(),
            pid: 1,
        };

        let start = std::time::Instant::now();
        let response = client.request_access(request).await.unwrap();
        let elapsed = start.elapsed();

        // Should deny due to timeout
        assert!(!response.allow, "Timed out request should be denied");
        assert!(
            response.reason.as_ref().unwrap().contains("timed out"),
            "Reason should mention timeout: {:?}",
            response.reason
        );

        // Should have waited approximately the timeout duration
        assert!(
            elapsed >= Duration::from_millis(50),
            "Should wait at least the timeout"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "Should not wait much longer than timeout"
        );
    }

    /// Verifies that ChannelSupervisorClient handles supervisor disconnect gracefully.
    #[tokio::test]
    async fn test_channel_supervisor_client_handles_disconnect() {
        let (proto_client, server) = SupervisorChannel::new();
        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();
        let client =
            ChannelSupervisorClient::with_timeout(proto_client, audit_tx, Duration::from_secs(5));

        // Drop the server to simulate disconnect
        drop(server);

        let request = FilesystemRequest {
            path: "/test".to_string(),
            operation: "read".to_string(),
            pid: 1,
        };

        let response = client.request_access(request).await.unwrap();

        // Should deny due to disconnection
        assert!(!response.allow, "Disconnected request should be denied");
        assert!(
            response.reason.as_ref().unwrap().contains("disconnected")
                || response.reason.as_ref().unwrap().contains("channel"),
            "Reason should indicate disconnection: {:?}",
            response.reason
        );
    }

    /// Verifies that audit entries can be sent through the audit channel.
    #[tokio::test]
    async fn test_channel_supervisor_client_sends_audit() {
        let (proto_client, _server) = SupervisorChannel::new();
        let (audit_tx, mut audit_rx) = mpsc::unbounded_channel();
        let client = ChannelSupervisorClient::new(proto_client, audit_tx);

        let audit_entry = AuditEntry {
            timestamp: 1234567890,
            event: "fs_access".to_string(),
            details: serde_json::json!({
                "path": "/test/path",
                "operation": "read",
                "allowed": false
            }),
        };

        let result = client.send_audit(audit_entry.clone()).await;
        assert!(result.is_ok(), "send_audit should succeed");

        // Verify the audit was sent to the channel
        let received = audit_rx.recv().await;
        assert!(received.is_some(), "Audit should be sent to channel");
        match received.unwrap() {
            Message::Audit(entry) => {
                assert_eq!(entry.timestamp, 1234567890);
                assert_eq!(entry.event, "fs_access");
                assert!(entry.details.get("path").is_some());
            }
            _ => panic!("Expected Audit message"),
        }
    }

    /// Verifies that multiple concurrent requests work correctly with the bidirectional protocol.
    #[tokio::test]
    async fn test_channel_supervisor_client_concurrent_requests() {
        let (proto_client, server) = SupervisorChannel::new();
        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();
        let client = ChannelSupervisorClient::new(proto_client, audit_tx);

        // Spawn server task that handles multiple requests
        let server_handle = tokio::spawn(async move {
            for _ in 0..3 {
                let request = server.recv_request().await.unwrap();
                // Allow requests to /allowed, deny others
                if request.payload.path.contains("allowed") {
                    server.send_allow(request.request_id).await.unwrap();
                } else {
                    server.send_deny(request.request_id, None).await.unwrap();
                }
            }
        });

        // Send three concurrent requests
        let client1 = client.clone();
        let client2 = client.clone();
        let client3 = client.clone();

        let handle1 = tokio::spawn(async move {
            let req = FilesystemRequest {
                path: "/allowed/file1".to_string(),
                operation: "read".to_string(),
                pid: 1,
            };
            client1.request_access(req).await
        });

        let handle2 = tokio::spawn(async move {
            let req = FilesystemRequest {
                path: "/denied/file2".to_string(),
                operation: "read".to_string(),
                pid: 2,
            };
            client2.request_access(req).await
        });

        let handle3 = tokio::spawn(async move {
            let req = FilesystemRequest {
                path: "/allowed/file3".to_string(),
                operation: "read".to_string(),
                pid: 3,
            };
            client3.request_access(req).await
        });

        let (r1, r2, r3) = tokio::join!(handle1, handle2, handle3);

        assert!(r1.unwrap().unwrap().allow, "Request 1 should be allowed");
        assert!(!r2.unwrap().unwrap().allow, "Request 2 should be denied");
        assert!(r3.unwrap().unwrap().allow, "Request 3 should be allowed");

        server_handle.await.unwrap();
    }

    // =========================================================================
    // LEGACY CLIENT TESTS
    // =========================================================================

    /// Verifies that the legacy client always denies requests.
    #[tokio::test]
    #[allow(deprecated)]
    async fn test_legacy_channel_supervisor_client_denies_by_default() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let client = ChannelSupervisorClient::legacy(tx);

        let request = FilesystemRequest {
            path: "/some/path".to_string(),
            operation: "read".to_string(),
            pid: 1000,
        };

        let response = client.request_access(request.clone()).await.unwrap();

        // The legacy implementation always denies because there's no response mechanism
        assert!(
            !response.allow,
            "Legacy client should deny by default (no response mechanism)"
        );
        assert!(
            response.reason.is_some(),
            "Deny response should include a reason"
        );
        assert!(
            response.reason.as_ref().unwrap().contains("legacy"),
            "Reason should indicate legacy client: {:?}",
            response.reason
        );

        // Verify the request was sent to the channel
        let received = rx.recv().await;
        assert!(received.is_some(), "Request should be sent to channel");
        match received.unwrap() {
            Message::FilesystemRequest(req) => {
                assert_eq!(req.path, "/some/path");
                assert_eq!(req.operation, "read");
                assert_eq!(req.pid, 1000);
            }
            _ => panic!("Expected FilesystemRequest message"),
        }
    }

    /// Verifies that multiple requests can be sent and tracked.
    #[tokio::test]
    async fn test_denying_supervisor_tracks_multiple_requests() {
        let supervisor = MockDenyingSupervisor::new("Not allowed");

        // Send multiple requests
        for i in 0..5 {
            let request = FilesystemRequest {
                path: format!("/path/{}", i),
                operation: "read".to_string(),
                pid: 1000 + i,
            };
            let _ = supervisor.request_access(request).await;
        }

        let requests = supervisor.get_requests().await;
        assert_eq!(requests.len(), 5, "Should have recorded all 5 requests");

        for i in 0..5 {
            assert_eq!(requests[i as usize].path, format!("/path/{}", i));
            assert_eq!(requests[i as usize].pid, 1000 + i);
        }
    }

    /// Verifies that the EACCES error value is correctly formed.
    /// This tests the constant values used in seccomp responses.
    #[test]
    fn test_eacces_error_value() {
        // EACCES on Linux is typically 13
        assert_eq!(libc::EACCES, 13, "EACCES should be 13 on Linux");

        // The seccomp response uses negative EACCES
        let error_value = -libc::EACCES;
        assert_eq!(error_value, -13, "Negative EACCES should be -13");

        // When returned as i64 val field
        let val: i64 = -libc::EACCES as i64;
        assert_eq!(val, -13, "EACCES as i64 should be -13");
    }

    /// Verifies that NotificationHandler can be created with the new API.
    #[test]
    fn test_notification_handler_creation() {
        let (proto_client, _server) = SupervisorChannel::new();
        let (audit_tx, _audit_rx) = mpsc::unbounded_channel();
        let temp_dir = std::env::temp_dir();
        let path_resolver = PathResolver::new(temp_dir);

        let handler = NotificationHandler::new(proto_client, audit_tx, path_resolver);

        // Handler should be created successfully with no notify_fd yet
        assert!(
            handler.notify_fd.is_none(),
            "notify_fd should be None before run()"
        );
    }

    /// Verifies that NotificationHandler can be created with a custom supervisor.
    #[test]
    fn test_notification_handler_with_custom_supervisor() {
        let supervisor = Box::new(MockAllowingSupervisor::new());
        let temp_dir = std::env::temp_dir();
        let path_resolver = PathResolver::new(temp_dir);

        let handler = NotificationHandler::with_supervisor(supervisor, path_resolver);

        assert!(
            handler.notify_fd.is_none(),
            "notify_fd should be None before run()"
        );
    }

    // =========================================================================
    // ADDFD INJECTION TESTS
    // =========================================================================
    //
    // These tests verify the ADDFD injection mechanism. Since actual ADDFD
    // requires a real seccomp notify fd, most tests focus on:
    // - Struct layout verification
    // - Ioctl constant correctness
    // - Flag values
    // - Error handling logic

    /// Verifies the SECCOMP_IOCTL_NOTIF_ADDFD constant matches the expected value.
    ///
    /// The ioctl number is calculated as:
    ///   _IOW('!', 3, struct seccomp_notif_addfd)
    /// = (1 << 30) | (24 << 16) | (0x21 << 8) | 3
    /// = 0x40182103
    ///
    /// This test ensures we haven't made a calculation error in the constant.
    #[test]
    fn test_seccomp_ioctl_notif_addfd_constant() {
        // Expected value from linux/seccomp.h
        const EXPECTED_IOCTL: libc::c_ulong = 0x40182103;

        assert_eq!(
            SECCOMP_IOCTL_NOTIF_ADDFD, EXPECTED_IOCTL,
            "SECCOMP_IOCTL_NOTIF_ADDFD should be 0x40182103"
        );

        // Verify the ioctl components
        let direction = (SECCOMP_IOCTL_NOTIF_ADDFD >> 30) & 0x3;
        let size = (SECCOMP_IOCTL_NOTIF_ADDFD >> 16) & 0x3FFF;
        let magic = (SECCOMP_IOCTL_NOTIF_ADDFD >> 8) & 0xFF;
        let number = SECCOMP_IOCTL_NOTIF_ADDFD & 0xFF;

        assert_eq!(direction, 1, "Direction should be _IOW (1)");
        assert_eq!(
            size, 24,
            "Size should be 24 bytes (sizeof seccomp_notif_addfd)"
        );
        assert_eq!(magic, 0x21, "Magic should be '!' (0x21)");
        assert_eq!(number, 3, "Command number should be 3");
    }

    /// Verifies the seccomp_notif_addfd struct has the expected size.
    ///
    /// The struct layout must match the kernel's expectation for the ioctl to work:
    ///   - id: u64 (8 bytes)
    ///   - flags: u32 (4 bytes)
    ///   - srcfd: u32 (4 bytes)
    ///   - newfd: u32 (4 bytes)
    ///   - newfd_flags: u32 (4 bytes)
    ///
    /// Total: 24 bytes
    #[test]
    fn test_seccomp_notif_addfd_struct_size() {
        let expected_size = 24usize;
        let actual_size = std::mem::size_of::<seccomp_notif_addfd>();

        assert_eq!(
            actual_size, expected_size,
            "seccomp_notif_addfd should be 24 bytes, got {}",
            actual_size
        );
    }

    /// Verifies the seccomp_notif_addfd struct has the expected alignment.
    ///
    /// The struct should have 8-byte alignment due to the u64 id field.
    #[test]
    fn test_seccomp_notif_addfd_struct_alignment() {
        let expected_align = 8usize;
        let actual_align = std::mem::align_of::<seccomp_notif_addfd>();

        assert_eq!(
            actual_align, expected_align,
            "seccomp_notif_addfd should have 8-byte alignment, got {}",
            actual_align
        );
    }

    /// Verifies the ADDFD flag constants match the kernel values.
    ///
    /// From linux/seccomp.h:
    ///   SECCOMP_ADDFD_FLAG_SETFD = (1UL << 0) = 1
    ///   SECCOMP_ADDFD_FLAG_SEND  = (1UL << 1) = 2
    #[test]
    fn test_addfd_flag_constants() {
        // SECCOMP_ADDFD_FLAG_SETFD: Use newfd as exact fd number in target
        assert_eq!(
            SECCOMP_ADDFD_FLAG_SETFD, 1,
            "SECCOMP_ADDFD_FLAG_SETFD should be 1"
        );

        // SECCOMP_ADDFD_FLAG_SEND: Atomically add fd and complete notification
        assert_eq!(
            SECCOMP_ADDFD_FLAG_SEND, 2,
            "SECCOMP_ADDFD_FLAG_SEND should be 2"
        );

        // Verify flags can be combined
        let combined = SECCOMP_ADDFD_FLAG_SETFD | SECCOMP_ADDFD_FLAG_SEND;
        assert_eq!(combined, 3, "Combined flags should be 3");
    }

    /// Verifies that seccomp_notif_addfd can be properly initialized.
    #[test]
    fn test_seccomp_notif_addfd_initialization() {
        let addfd = seccomp_notif_addfd {
            id: 0x123456789ABCDEF0,
            flags: SECCOMP_ADDFD_FLAG_SEND,
            srcfd: 42,
            newfd: 0,
            newfd_flags: 0,
        };

        assert_eq!(addfd.id, 0x123456789ABCDEF0);
        assert_eq!(addfd.flags, SECCOMP_ADDFD_FLAG_SEND);
        assert_eq!(addfd.srcfd, 42);
        assert_eq!(addfd.newfd, 0);
        assert_eq!(addfd.newfd_flags, 0);
    }

    /// Verifies the FdInjection error variant can be created and formatted.
    #[test]
    fn test_fd_injection_error() {
        let error = Error::FdInjection("test error message".to_string());
        let error_string = format!("{}", error);

        assert!(
            error_string.contains("FD injection failed"),
            "Error message should contain 'FD injection failed': {}",
            error_string
        );
        assert!(
            error_string.contains("test error message"),
            "Error message should contain the detail: {}",
            error_string
        );
    }

    /// Verifies the NotificationIdInvalid error variant.
    #[test]
    fn test_notification_id_invalid_error() {
        let error = Error::NotificationIdInvalid;
        let error_string = format!("{}", error);

        assert!(
            error_string.contains("no longer valid") || error_string.contains("exited"),
            "Error message should indicate notification invalidity: {}",
            error_string
        );
    }

    /// Verifies that open flags are correctly identified as read or write operations.
    #[test]
    fn test_open_flags_operation_detection() {
        // Read-only flags
        let rdonly_flags = libc::O_RDONLY;
        let is_write = rdonly_flags & libc::O_WRONLY != 0 || rdonly_flags & libc::O_RDWR != 0;
        assert!(!is_write, "O_RDONLY should not be detected as write");

        // Write-only flags
        let wronly_flags = libc::O_WRONLY;
        let is_write = wronly_flags & libc::O_WRONLY != 0 || wronly_flags & libc::O_RDWR != 0;
        assert!(is_write, "O_WRONLY should be detected as write");

        // Read-write flags
        let rdwr_flags = libc::O_RDWR;
        let is_write = rdwr_flags & libc::O_WRONLY != 0 || rdwr_flags & libc::O_RDWR != 0;
        assert!(is_write, "O_RDWR should be detected as write");

        // Read-only with other flags
        let rdonly_with_flags = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC;
        let is_write =
            rdonly_with_flags & libc::O_WRONLY != 0 || rdonly_with_flags & libc::O_RDWR != 0;
        assert!(
            !is_write,
            "O_RDONLY with other flags should not be detected as write"
        );
    }

    /// Verifies the flag sanitization logic preserves safe flags and removes dangerous ones.
    #[test]
    fn test_open_flags_sanitization() {
        // Define the sanitization mask (same as in inject_fd_for_path)
        let sanitize_mask = libc::O_ACCMODE
            | libc::O_APPEND
            | libc::O_NONBLOCK
            | libc::O_SYNC
            | libc::O_DSYNC
            | libc::O_RSYNC
            | libc::O_NOATIME
            | libc::O_LARGEFILE
            | libc::O_CLOEXEC
            | libc::O_NOCTTY
            | libc::O_NOFOLLOW
            | libc::O_DIRECTORY;

        // Safe flags should be preserved
        let safe_flags = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC;
        let sanitized = safe_flags & sanitize_mask;
        assert_eq!(
            sanitized, safe_flags,
            "Safe flags should be fully preserved"
        );

        // Dangerous flags should be stripped
        let dangerous_flags = libc::O_CREAT | libc::O_EXCL | libc::O_TRUNC;
        let mixed_flags = libc::O_RDWR | dangerous_flags | libc::O_NONBLOCK;
        let sanitized = mixed_flags & sanitize_mask;

        assert!(sanitized & libc::O_CREAT == 0, "O_CREAT should be stripped");
        assert!(sanitized & libc::O_EXCL == 0, "O_EXCL should be stripped");
        assert!(sanitized & libc::O_TRUNC == 0, "O_TRUNC should be stripped");

        // Safe flags in the mix should still be preserved
        assert!(sanitized & libc::O_RDWR != 0, "O_RDWR should be preserved");
        assert!(
            sanitized & libc::O_NONBLOCK != 0,
            "O_NONBLOCK should be preserved"
        );
    }

    /// Verifies the seccomp_notif struct field offsets match kernel expectations.
    ///
    /// This is important because we construct this struct manually and the
    /// kernel reads it directly.
    #[test]
    fn test_seccomp_notif_struct_layout() {
        // seccomp_notif layout:
        //   id: u64 at offset 0
        //   pid: u32 at offset 8
        //   flags: u32 at offset 12
        //   data: seccomp_data at offset 16
        let notif = seccomp_notif {
            id: 0,
            pid: 0,
            flags: 0,
            data: libseccomp_sys::seccomp_data {
                nr: 0,
                arch: 0,
                instruction_pointer: 0,
                args: [0; 6],
            },
        };

        // Verify struct size - should be 8 + 4 + 4 + sizeof(seccomp_data)
        let expected_data_size = 4 + 4 + 8 + 6 * 8; // nr + arch + ip + args
        let expected_notif_size = 8 + 4 + 4 + expected_data_size;
        assert_eq!(
            std::mem::size_of_val(&notif),
            expected_notif_size,
            "seccomp_notif size mismatch"
        );
    }

    /// Verifies that the seccomp_notif_resp struct has the expected layout.
    #[test]
    fn test_seccomp_notif_resp_struct_layout() {
        // seccomp_notif_resp layout:
        //   id: u64 (8 bytes)
        //   val: i64 (8 bytes)
        //   error: i32 (4 bytes)
        //   flags: u32 (4 bytes)
        //   Total: 24 bytes
        let resp = seccomp_notif_resp {
            id: 0,
            val: 0,
            error: 0,
            flags: 0,
        };

        assert_eq!(
            std::mem::size_of_val(&resp),
            24,
            "seccomp_notif_resp should be 24 bytes"
        );
    }

    /// A syscall number as `seccomp_data.nr` carries it.
    fn notified_nr(syscall: libc::c_long) -> i32 {
        i32::try_from(syscall).expect("syscall numbers fit an int")
    }

    /// `statx` and `faccessat2` go to the handlers of their older forms,
    /// `newfstatat` and `faccessat`. `openat2` never reaches the supervisor
    /// (the filter fails it with `ENOSYS`); one that arrived anyway would be
    /// denied as unknown.
    #[test]
    fn dynamic_filter_dispatches_statx_and_faccessat2_like_their_older_forms() {
        for (newer, older) in [
            (libc::SYS_statx, libc::SYS_newfstatat),
            (libc::SYS_faccessat2, libc::SYS_faccessat),
        ] {
            assert!(
                notified_syscall_kind(older).is_some(),
                "control: syscall {older} has a handler"
            );
            assert_eq!(
                notified_syscall_kind(newer),
                notified_syscall_kind(older),
                "syscall {newer} must go to the handler of syscall {older}"
            );
        }
        assert_eq!(
            notified_syscall_kind(libc::SYS_openat2),
            None,
            "openat2 is answered by the filter, never by a handler"
        );
    }

    /// The stat and access handlers read the pathname of `statx` and
    /// `faccessat2` after the directory descriptor, as they do for
    /// `newfstatat` and `faccessat`.
    #[test]
    fn dynamic_filter_reads_statx_and_faccessat2_pathnames_after_the_dirfd() {
        for (newer, older) in [
            (libc::SYS_statx, libc::SYS_newfstatat),
            (libc::SYS_faccessat2, libc::SYS_faccessat),
        ] {
            assert_eq!(
                stat_or_access_pathname_arg(notified_nr(older)),
                1,
                "control: syscall {older} names its path in args[1]"
            );
            assert_eq!(
                stat_or_access_pathname_arg(notified_nr(newer)),
                1,
                "syscall {newer} names its path in args[1], after the dirfd"
            );
        }
        #[cfg(target_arch = "x86_64")]
        assert_eq!(
            stat_or_access_pathname_arg(notified_nr(libc::SYS_stat)),
            0,
            "control: stat names its path in args[0]"
        );
    }
}
