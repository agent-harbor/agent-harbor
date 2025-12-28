// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS Daemon executable - Production-ready filesystem daemon with interpose support

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::thread;
use tracing::{debug, error, info};

// AgentFS daemon library
use agentfs_daemon::{AgentFsDaemon, decode_ssz_message, encode_ssz_message, send_fd_response};

// Logging
use ah_logging::{CliLogLevel, CliLoggingArgs};

// CLI argument parsing
use clap::Parser;

// AgentFS proto imports
use agentfs_proto::*;

#[cfg(target_os = "macos")]
use agentfs_daemon::macos::interposition::create_remote_port;

// Import specific types that need explicit qualification
use agentfs_proto::messages::{
    DaemonStateFilesystemRequest, DaemonStateProcessesRequest, DaemonStateResponse,
    DaemonStateStatsRequest,
};

use agentfs_core::{BranchId, PID, SnapshotId};

// Use handshake types from the daemon crate
use agentfs_daemon::HandshakeMessage;

const COMPONENT: &str = "agentfs-daemon";

#[derive(Parser)]
#[command(name = "agentfs-daemon")]
#[command(about = "AgentFS Daemon - Production-ready filesystem daemon with interpose support")]
#[command(version, author, long_about = None)]
struct Cli {
    /// Unix socket path for client connections
    socket_path: String,

    /// Lower directory for overlay filesystem
    #[arg(long)]
    lower_dir: Option<String>,

    /// Upper directory for overlay filesystem
    #[arg(long)]
    upper_dir: Option<String>,

    /// Work directory for overlay filesystem
    #[arg(long)]
    work_dir: Option<String>,

    /// Backstore mode for data persistence
    #[arg(long, default_value = "InMemory")]
    backstore_mode: String,

    /// Root directory for HostFs backstore mode
    #[arg(long)]
    backstore_root: Option<String>,

    /// Size in MB for RamDisk backstore mode
    #[arg(long, default_value = "64")]
    backstore_size_mb: u64,

    /// Owner UID for filesystem operations
    #[arg(long)]
    owner_uid: Option<u32>,

    /// Owner GID for filesystem operations
    #[arg(long)]
    owner_gid: Option<u32>,

    #[command(flatten)]
    logging: CliLoggingArgs,
}

fn decode_string(bytes: &[u8]) -> Result<String, String> {
    std::str::from_utf8(bytes)
        .map(|s| s.to_string())
        .map_err(|err| format!("invalid UTF-8 sequence: {}", err))
}

fn branch_id_to_vec(id: BranchId) -> Vec<u8> {
    id.to_string().into_bytes()
}

fn parse_snapshot_id_bytes(bytes: &[u8]) -> Result<SnapshotId, String> {
    let id_str = decode_string(bytes)?;
    SnapshotId::from_str(&id_str).map_err(|err| format!("invalid snapshot id: {}", err))
}

fn parse_branch_id_bytes(bytes: &[u8]) -> Result<BranchId, String> {
    let id_str = decode_string(bytes)?;
    BranchId::from_str(&id_str).map_err(|err| format!("invalid branch id: {}", err))
}

fn get_client_pid_helper(daemon: &Arc<Mutex<AgentFsDaemon>>, client_pid: u32) -> PID {
    daemon
        .lock()
        .unwrap()
        .registered_pid(client_pid)
        .unwrap_or_else(|| PID::new(client_pid))
}

fn main() {
    let cli = Cli::parse();

    // Initialize logging
    if let Err(e) = cli.logging.init_with_default_level("agentfs-daemon", false, CliLogLevel::Info)
    {
        let _ = writeln!(std::io::stderr(), "Failed to initialize logging: {}", e);
        std::process::exit(1);
    }

    // Parse backstore mode and handle special options
    let backstore_mode = match cli.backstore_mode.as_str() {
        "InMemory" => agentfs_core::config::BackstoreMode::InMemory,
        "HostFs" => {
            let root = cli
                .backstore_root
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp/agentfs-backstore"));
            let prefer_native_snapshots = std::env::var("AGENTFS_BACKSTORE_PREFER_NATIVE_SNAPSHOTS")
                .ok()
                .map(|value| {
                    matches!(
                        value.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on"
                    )
                })
                .unwrap_or(false);
            agentfs_core::config::BackstoreMode::HostFs {
                root,
                prefer_native_snapshots,
            }
        }
        "RamDisk" => {
            let size_mb = cli.backstore_size_mb as u32;
            agentfs_core::config::BackstoreMode::RamDisk { size_mb }
        }
        _ => {
            error!(
                component = COMPONENT,
                "Invalid backstore mode: {}", cli.backstore_mode
            );
            std::process::exit(1);
        }
    };

    let socket_path = cli.socket_path.clone();

    // Clean up any existing socket
    let _ = std::fs::remove_file(&socket_path);

    let listener = UnixListener::bind(&socket_path).expect("failed to bind socket");
    info!(
        component = COMPONENT,
        "AgentFS Daemon: listening on {}", socket_path
    );

    // Create the daemon instance (this will use the library implementation)
    let daemon = match AgentFsDaemon::new_with_backstore(
        cli.lower_dir.as_ref().map(PathBuf::from),
        cli.upper_dir.as_ref().map(PathBuf::from),
        cli.work_dir.as_ref().map(PathBuf::from),
        backstore_mode,
        cli.owner_uid.zip(cli.owner_gid),
    ) {
        Ok(daemon) => Arc::new(Mutex::new(daemon)),
        Err(e) => {
            error!(
                component = COMPONENT,
                "Failed to create AgentFS daemon: {:?}", e
            );
            std::process::exit(1);
        }
    };

    info!(
        component = COMPONENT,
        "AgentFS Daemon: initialized successfully"
    );

    // Handle incoming connections
    for stream in listener.incoming() {
        match stream {
            Ok(mut stream) => {
                // Perform handshake to get session information
                let mut len_buf = [0u8; 4];
                if stream.read_exact(&mut len_buf).is_err() {
                    continue;
                }

                let msg_len = u32::from_le_bytes(len_buf) as usize;
                let mut msg_buf = vec![0u8; msg_len];

                if stream.read_exact(&mut msg_buf).is_err() {
                    continue;
                }

                let handshake = match decode_ssz_message::<HandshakeMessage>(&msg_buf) {
                    Ok(HandshakeMessage::Handshake(data)) => data,
                    _ => {
                        continue;
                    }
                };

                let client_pid = handshake.process.pid;
                let client_ppid = handshake.process.ppid;
                let client_uid = handshake.process.uid;
                let client_gid = handshake.process.gid;
                let session_id = String::from_utf8_lossy(&handshake.session_id).to_string();
                info!(
                    component = COMPONENT,
                    "SESSION_ID_LOGGING: agentfs-daemon received session_id={}", session_id
                );

                // TODO: Why are we returning a non-SSZ value here?
                // Send back a simple acknowledgment
                if stream.write_all(b"OK\n").is_err() {
                    continue;
                }
                if stream.flush().is_err() {
                    continue;
                }

                let daemon_clone = daemon.clone();
                thread::spawn(move || {
                    handle_client_after_handshake(
                        stream,
                        daemon_clone,
                        client_pid,
                        client_ppid,
                        client_uid,
                        client_gid,
                        session_id,
                    );
                });
            }
            Err(e) => {
                error!(component = COMPONENT, "AgentFS Daemon: accept error: {}", e);
                break;
            }
        }
    }

    info!(component = COMPONENT, "AgentFS Daemon: shutting down");
}

/// Handle a client connection with the daemon
/// This function is moved from the daemon.rs module to here as it's specific to the executable
fn handle_client_after_handshake(
    mut stream: UnixStream,
    daemon: Arc<Mutex<AgentFsDaemon>>,
    client_pid: u32,
    client_ppid: u32,
    client_uid: u32,
    client_gid: u32,
    session_id: String,
) {
    debug!(
        component = COMPONENT,
        session_id = %session_id,
        pid = client_pid,
        "handle_client_after_handshake: ENTERED handler thread"
    );

    // Register the process with the daemon now that we know its identity
    {
        debug!(
            component = COMPONENT,
            session_id = %session_id,
            pid = client_pid,
            "handle_client_after_handshake: acquiring daemon lock for registration"
        );
        let mut daemon = daemon.lock().unwrap();
        debug!(
            component = COMPONENT,
            session_id = %session_id,
            pid = client_pid,
            "handle_client_after_handshake: daemon lock acquired, registering process"
        );
        if let Err(err) = daemon.register_process(client_pid, client_ppid, client_uid, client_gid) {
            error!(
                component = COMPONENT,
                "AgentFS Daemon: register_process failed for pid {}: {}", client_pid, err
            );
            return;
        }
        debug!(
            component = COMPONENT,
            session_id = %session_id,
            pid = client_pid,
            "handle_client_after_handshake: process registered, cloning stream for connection"
        );
        daemon.register_connection(
            client_pid,
            stream.try_clone().expect("Failed to clone stream"),
        );
        debug!(
            component = COMPONENT,
            session_id = %session_id,
            pid = client_pid,
            "handle_client_after_handshake: connection registered, releasing daemon lock"
        );
    }

    debug!(
        component = COMPONENT,
        session_id = %session_id,
        pid = client_pid,
        "handle_client_after_handshake: entering request read loop"
    );

    // Ensure cleanup happens when function exits
    let daemon_clone = daemon.clone();
    let session_id_clone = session_id.clone();
    let cleanup = move || {
        let mut daemon = daemon_clone.lock().unwrap();
        daemon.unregister_connection(client_pid);
        daemon.cleanup_process_watches(client_pid, &session_id_clone);
    };

    loop {
        let mut len_buf = [0u8; 4];
        debug!(
            component = COMPONENT,
            session_id = %session_id,
            pid = client_pid,
            "handle_client_after_handshake: waiting for request length (blocking read)"
        );
        match stream.read_exact(&mut len_buf) {
            Ok(()) => {
                debug!(
                    component = COMPONENT,
                    session_id = %session_id,
                    pid = client_pid,
                    len = u32::from_le_bytes(len_buf),
                    "handle_client_after_handshake: received request length"
                );
            }
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => {
                debug!(
                    component = COMPONENT,
                    session_id = %session_id,
                    pid = client_pid,
                    "handle_client_after_handshake: client disconnected (EOF)"
                );
                break;
            }
            Err(err) => {
                debug!(
                    component = COMPONENT,
                    session_id = %session_id,
                    pid = client_pid,
                    error = %err,
                    "handle_client_after_handshake: read error, cleaning up"
                );
                cleanup();
                return;
            }
        }

        let msg_len = u32::from_le_bytes(len_buf) as usize;

        let mut msg_buf = vec![0u8; msg_len];
        if stream.read_exact(&mut msg_buf).is_err() {
            break;
        }

        // Try to decode as regular request
        match decode_ssz_message::<Request>(&msg_buf) {
            Ok(request) => {
                debug!(
                    component = COMPONENT,
                    session_id = %session_id,
                    "AgentFS Daemon (bin): received request: {:?}", request
                );
                match request {
                    Request::SnapshotExport((_, export_req)) => {
                        let snapshot_id = match parse_snapshot_id_bytes(&export_req.snapshot) {
                            Ok(id) => id,
                            Err(err) => {
                                let response = Response::error(
                                    format!("invalid snapshot id: {}", err),
                                    Some(22),
                                );
                                send_response(&mut stream, &response);
                                continue;
                            }
                        };

                        // Capture result before the match to release locks before send_response
                        // NOTE: handle_snapshot_export does blocking I/O (temp dir creation,
                        // snapshot materialization, permission changes) - this is unavoidable,
                        // but we at least release the lock before send_response
                        let result = daemon
                            .lock()
                            .unwrap()
                            .handle_snapshot_export(snapshot_id, Some(client_pid));
                        match result {
                            Ok((path, token)) => {
                                let response = Response::snapshot_export(
                                    path.to_string_lossy().to_string(),
                                    token,
                                );
                                send_response(&mut stream, &response);
                            }
                            Err(err) => {
                                debug!(
                                    component = COMPONENT,
                                    session_id = %session_id,
                                    "AgentFS Daemon: snapshot_export error: {}", err
                                );
                                let response = Response::error(err, Some(5));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::SnapshotExportRelease((_, release_req)) => {
                        let token = match decode_string(&release_req.cleanup_token) {
                            Ok(token) => token,
                            Err(err) => {
                                let response = Response::error(
                                    format!("invalid cleanup token: {}", err),
                                    Some(22),
                                );
                                send_response(&mut stream, &response);
                                continue;
                            }
                        };

                        // Capture result before the match to release locks before send_response
                        let result =
                            daemon.lock().unwrap().handle_snapshot_export_release(token.clone());
                        match result {
                            Ok(()) => {
                                let response = Response::snapshot_export_release(token);
                                send_response(&mut stream, &response);
                            }
                            Err(err) => {
                                debug!(
                                    component = COMPONENT,
                                    session_id = %session_id,
                                    "AgentFS Daemon: snapshot_export_release error: {}", err
                                );
                                let response = Response::error(err, Some(5));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::SnapshotCreate((_version, snapshot_req)) => {
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let name = match snapshot_req.name {
                            Some(name_bytes) => match decode_string(&name_bytes) {
                                Ok(s) => Some(s),
                                Err(err) => {
                                    let response = Response::error(
                                        format!("invalid snapshot name: {}", err),
                                        Some(22),
                                    );
                                    send_response(&mut stream, &response);
                                    return;
                                }
                            },
                            None => None,
                        };

                        // Capture result before the match to release locks before send_response
                        let result = daemon.lock().unwrap().handle_snapshot_create(
                            pid.as_u32(),
                            name,
                            &session_id,
                        );
                        match result {
                            Ok(snapshot_info) => {
                                let response = Response::snapshot_create(snapshot_info);
                                send_response(&mut stream, &response);
                            }
                            Err(err) => {
                                let response = Response::error(err, Some(5));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::SnapshotList(_version) => {
                        // Capture result before the match to release locks before send_response
                        let result = daemon.lock().unwrap().handle_snapshot_list();
                        match result {
                            Ok(snapshots) => {
                                let response = Response::snapshot_list(snapshots);
                                send_response(&mut stream, &response);
                            }
                            Err(err) => {
                                let response = Response::error(err, Some(5));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::BranchCreate((_version, branch_req)) => {
                        let snapshot_id = match parse_snapshot_id_bytes(&branch_req.from) {
                            Ok(id) => id,
                            Err(err) => {
                                let response = Response::error(err, Some(22));
                                send_response(&mut stream, &response);
                                return;
                            }
                        };

                        let name = match branch_req.name {
                            Some(name_bytes) => match decode_string(&name_bytes) {
                                Ok(s) => Some(s),
                                Err(err) => {
                                    let response = Response::error(
                                        format!("invalid branch name: {}", err),
                                        Some(22),
                                    );
                                    send_response(&mut stream, &response);
                                    return;
                                }
                            },
                            None => None,
                        };

                        // Capture result before the match to release locks before send_response
                        let result = daemon.lock().unwrap().handle_branch_create(
                            snapshot_id,
                            name,
                            &session_id,
                        );
                        match result {
                            Ok(branch_info) => {
                                let response = Response::branch_create(branch_info);
                                send_response(&mut stream, &response);
                            }
                            Err(err) => {
                                let response = Response::error(err, Some(5));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::BranchBind((_version, branch_req)) => {
                        let branch_id = match parse_branch_id_bytes(&branch_req.branch) {
                            Ok(id) => id,
                            Err(err) => {
                                let response = Response::error(err, Some(22));
                                send_response(&mut stream, &response);
                                return;
                            }
                        };

                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let target_pid = branch_req.pid.unwrap_or(pid.as_u32());

                        // Capture result before the match to release locks before send_response
                        let result =
                            daemon.lock().unwrap().handle_branch_bind(branch_id, target_pid);
                        match result {
                            Ok(()) => {
                                let response =
                                    Response::branch_bind(branch_id_to_vec(branch_id), target_pid);
                                send_response(&mut stream, &response);
                            }
                            Err(err) => {
                                let response = Response::error(err, Some(5));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::FdOpen((_version, fd_open_req)) => {
                        let path = String::from_utf8_lossy(&fd_open_req.path).to_string();
                        // Acquire lock, perform operation, release lock BEFORE send_response
                        // to avoid holding locks during potentially blocking I/O
                        let result = daemon.lock().unwrap().handle_fd_open(
                            path.clone(),
                            fd_open_req.flags,
                            fd_open_req.mode,
                            client_pid,
                            &session_id,
                        );
                        match result {
                            Ok(fd) => {
                                // Send fd to client via SCM_RIGHTS
                                let response = Response::fd_open(fd as u32);
                                if let Err(e) = send_fd_response(&stream, &response, fd) {
                                    error!(
                                        component = COMPONENT,
                                        session_id = %session_id,
                                        "fd_open: failed to send fd via SCM_RIGHTS: {}", e
                                    );
                                } else {
                                    debug!(
                                        component = COMPONENT,
                                        session_id = %session_id,
                                        "fd_open: sent fd {} via SCM_RIGHTS for path '{}'", fd, path
                                    );
                                }
                                // Close our copy of the fd after sending
                                unsafe {
                                    libc::close(fd);
                                }
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("fd_open failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::DirOpen((_version, dir_open_req)) => {
                        let path = String::from_utf8_lossy(&dir_open_req.path).to_string();
                        // Acquire lock, perform operation, release lock BEFORE send_response
                        // to avoid holding locks during potentially blocking I/O
                        let result =
                            daemon.lock().unwrap().handle_dir_open(path, client_pid, &session_id);
                        match result {
                            Ok(handle) => {
                                let response = Response::dir_open(handle);
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("dir_open failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::DaemonStateProcesses(DaemonStateProcessesRequest {
                        data: _version,
                    }) => {
                        // Acquire lock, perform operation, release lock BEFORE send_response
                        // to avoid holding locks during potentially blocking I/O
                        let result = daemon.lock().unwrap().get_daemon_state_processes();
                        match result {
                            Ok(response) => {
                                let response = Response::DaemonState(response);
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response = Response::error(
                                    format!("daemon_state_processes failed: {}", e),
                                    Some(4),
                                );
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::DaemonStateStats(DaemonStateStatsRequest { data: _version }) => {
                        // Acquire lock, perform operation, release lock BEFORE send_response
                        // to avoid holding locks during potentially blocking I/O
                        let result = daemon.lock().unwrap().get_daemon_state_stats();
                        match result {
                            Ok(response) => {
                                let response = Response::DaemonState(response);
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response = Response::error(
                                    format!("daemon_state_stats failed: {}", e),
                                    Some(4),
                                );
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Readlink((_version, readlink_req)) => {
                        let path = String::from_utf8_lossy(&readlink_req.path).to_string();
                        debug!(
                            component = COMPONENT,
                            session_id = %session_id,
                            "AgentFS Daemon: readlink({}, pid={})", path, client_pid
                        );
                        // Acquire lock, perform operation, release lock BEFORE send_response
                        // to avoid holding locks during potentially blocking I/O
                        let result =
                            daemon.lock().unwrap().handle_readlink(path, client_pid, &session_id);
                        match result {
                            Ok(target) => {
                                debug!(
                                    component = COMPONENT,
                                    session_id = %session_id,
                                    "AgentFS Daemon: readlink succeeded, target: {}", target
                                );
                                let response = Response::readlink(target);
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                debug!(
                                    component = COMPONENT,
                                    session_id = %session_id,
                                    "AgentFS Daemon: readlink failed: {}", e
                                );
                                let response =
                                    Response::error(format!("readlink failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::DirRead((_version, dir_read_req)) => {
                        let handle = dir_read_req.handle;
                        debug!(
                            component = COMPONENT,
                            "AgentFS Daemon: dir_read(handle={})", handle
                        );
                        // Acquire lock, perform operation, release lock BEFORE send_response
                        // to avoid holding locks during potentially blocking I/O
                        let result = daemon.lock().unwrap().handle_dir_read(handle, client_pid);
                        match result {
                            Ok(entries) => {
                                debug!(
                                    component = COMPONENT,
                                    "AgentFS Daemon: dir_read succeeded, {} entries",
                                    entries.len()
                                );
                                let response = Response::dir_read(entries);
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                debug!(
                                    component = COMPONENT,
                                    "AgentFS Daemon: dir_read failed: {}", e
                                );
                                let response =
                                    Response::error(format!("dir_read failed: {}", e), Some(3));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::DirClose((_version, dir_close_req)) => {
                        let handle = dir_close_req.handle;
                        debug!(
                            component = COMPONENT,
                            "AgentFS Daemon: dir_close(handle={})", handle
                        );
                        // Acquire lock, perform operation, release lock BEFORE send_response
                        // to avoid holding locks during potentially blocking I/O
                        let result = daemon.lock().unwrap().handle_dir_close(handle, client_pid);
                        match result {
                            Ok(()) => {
                                debug!(
                                    component = COMPONENT,
                                    "AgentFS Daemon: dir_close succeeded"
                                );
                                let response = Response::dir_close();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                debug!(
                                    component = COMPONENT,
                                    "AgentFS Daemon: dir_close failed: {}", e
                                );
                                let response =
                                    Response::error(format!("dir_close failed: {}", e), Some(3));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::FdDup((_version, fd_dup_req)) => {
                        let fd = fd_dup_req.fd;
                        debug!(component = COMPONENT, "AgentFS Daemon: fd_dup(fd={})", fd);
                        // Acquire lock, perform operation, release lock BEFORE send_response
                        // to avoid holding locks during potentially blocking I/O
                        let result = daemon.lock().unwrap().handle_fd_dup(fd, client_pid);
                        match result {
                            Ok(duped_fd) => {
                                debug!(
                                    component = COMPONENT,
                                    "AgentFS Daemon: fd_dup succeeded, new fd: {}", duped_fd
                                );
                                let response = Response::fd_dup(duped_fd);
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                debug!(
                                    component = COMPONENT,
                                    "AgentFS Daemon: fd_dup failed: {}", e
                                );
                                let response =
                                    Response::error(format!("fd_dup failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::PathOp((_version, path_op_req)) => {
                        let path = String::from_utf8_lossy(&path_op_req.path).to_string();
                        let operation = String::from_utf8_lossy(&path_op_req.operation).to_string();
                        debug!(
                            component = COMPONENT,
                            "AgentFS Daemon: path_op(path={}, op={})", path, operation
                        );
                        // Acquire lock, perform operation, release lock BEFORE send_response
                        // to avoid holding locks during potentially blocking I/O
                        let result = daemon.lock().unwrap().handle_path_op(
                            path,
                            operation,
                            path_op_req.args,
                            client_pid,
                        );
                        match result {
                            Ok(result) => {
                                debug!(component = COMPONENT, "AgentFS Daemon: path_op succeeded");
                                let response = Response::path_op(result);
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                debug!(
                                    component = COMPONENT,
                                    "AgentFS Daemon: path_op failed: {}", e
                                );
                                let response =
                                    Response::error(format!("path_op failed: {}", e), Some(4));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::DaemonStateFilesystem(DaemonStateFilesystemRequest { query }) => {
                        debug!(
                            component = COMPONENT,
                            "AgentFS Daemon: processing filesystem state query with max_depth={}, include_overlay={}, max_file_size={}",
                            query.max_depth,
                            query.include_overlay,
                            query.max_file_size
                        );
                        // Acquire lock, perform operation, release lock BEFORE send_response
                        // to avoid holding locks during potentially blocking I/O
                        let result = daemon.lock().unwrap().get_daemon_state_filesystem(&query);
                        match result {
                            Ok(response) => {
                                let entry_count = match &response.response {
                                    DaemonStateResponse::FilesystemState(filesystem_state) => {
                                        filesystem_state.entries.len()
                                    }
                                    _ => 0,
                                };
                                debug!(
                                    component = COMPONENT,
                                    "AgentFS Daemon: filesystem state query successful, {} entries",
                                    entry_count
                                );
                                let response = Response::DaemonState(response);
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                debug!(
                                    component = COMPONENT,
                                    "AgentFS Daemon: filesystem state query failed: {}", e
                                );
                                let response = Response::error(
                                    format!("daemon_state_filesystem failed: {}", e),
                                    Some(4),
                                );
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::WatchRegisterKqueue((_version, watch_reg_req)) => {
                        let daemon = daemon.lock().unwrap();
                        // TODO: Get path from FD mapping - for now use placeholder
                        let path = format!("/fd/{}", watch_reg_req.fd);
                        let registration_id = daemon.register_kqueue_watch(
                            watch_reg_req.pid,
                            watch_reg_req.kq_fd,
                            watch_reg_req.watch_id,
                            watch_reg_req.fd,
                            path,
                            watch_reg_req.fflags,
                        );
                        let response = Response::watch_register_kqueue(registration_id);
                        send_response(&mut stream, &response);
                    }
                    Request::WatchRegisterFSEvents((_version, watch_reg_req)) => {
                        let root_paths: Vec<String> = watch_reg_req
                            .root_paths
                            .iter()
                            .map(|p| String::from_utf8_lossy(p).to_string())
                            .collect();
                        let daemon = daemon.lock().unwrap();
                        let registration_id = daemon.register_fsevents_watch(
                            watch_reg_req.pid,
                            watch_reg_req.stream_id,
                            root_paths,
                            watch_reg_req.flags,
                            watch_reg_req.latency,
                        );
                        let response = Response::watch_register_fsevents(registration_id);
                        send_response(&mut stream, &response);
                    }
                    Request::WatchRegisterFSEventsPort((_version, port_reg_req)) => {
                        #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
                        let port_name =
                            String::from_utf8_lossy(&port_reg_req.port_name).to_string();

                        // Create CFMessagePort remote connection
                        #[cfg(target_os = "macos")]
                        {
                            if std::ffi::CString::new(port_name.as_str()).is_err() {
                                log::error!("Invalid port name encoding: {}", port_name);
                            } else {
                                match create_remote_port(&port_name) {
                                    Ok(port) => {
                                        daemon
                                            .lock()
                                            .unwrap()
                                            .register_fsevents_port(port_reg_req.pid, port);
                                        log::info!(
                                            "Registered FSEvents CFMessagePort for pid {}: {}",
                                            port_reg_req.pid,
                                            port_name
                                        );
                                    }
                                    Err(err) => {
                                        log::error!(
                                            "Failed to create CFMessagePort remote for pid {}: {}",
                                            port_reg_req.pid,
                                            err
                                        );
                                    }
                                }
                            }
                        }

                        let response = Response::watch_register_fsevents_port();
                        send_response(&mut stream, &response);
                    }
                    Request::WatchUnregister((_version, watch_unreg_req)) => {
                        let daemon = daemon.lock().unwrap();
                        daemon
                            .unregister_watch(watch_unreg_req.pid, watch_unreg_req.registration_id);
                        let response = Response::watch_unregister();
                        send_response(&mut stream, &response);
                    }
                    Request::WatchDoorbell((_version, doorbell_req)) => {
                        // Handle WatchDoorbell - the kqueue FD should be received via SCM_RIGHTS
                        // TODO: Implement proper SCM_RIGHTS reception to get the actual kqueue FD
                        // For now, just acknowledge and set the doorbell ident in watch service
                        let daemon = daemon.lock().unwrap();
                        daemon.watch_service().set_doorbell(
                            doorbell_req.pid,
                            doorbell_req.kq_fd,
                            doorbell_req.doorbell_ident,
                        );

                        // TODO: Receive the actual kqueue FD via SCM_RIGHTS and store it
                        // daemon.watch_service().store_kqueue_fd(doorbell_req.pid, doorbell_req.kq_fd, received_fd);

                        debug!(
                            component = COMPONENT,
                            "AgentFS Daemon: registered doorbell ident {:#x} for kqueue fd {} from pid {}",
                            doorbell_req.doorbell_ident,
                            doorbell_req.kq_fd,
                            doorbell_req.pid
                        );
                        let response = Response::watch_doorbell();
                        send_response(&mut stream, &response);
                    }
                    Request::UpdateDoorbellIdent((_version, update_req)) => {
                        let daemon = daemon.lock().unwrap();
                        // Find the kqueue fd for this pid
                        if let Some(kq_fd) =
                            daemon.watch_service().find_kqueue_fd_for_pid(update_req.pid)
                        {
                            daemon.watch_service().set_doorbell(
                                update_req.pid,
                                kq_fd,
                                update_req.new_ident,
                            );
                            debug!(
                                component = COMPONENT,
                                "AgentFS Daemon: updated doorbell ident from {:#x} to {:#x} for pid {} kq_fd {}",
                                update_req.old_ident,
                                update_req.new_ident,
                                update_req.pid,
                                kq_fd
                            );
                        } else {
                            debug!(
                                component = COMPONENT,
                                "AgentFS Daemon: warning - no kqueue found for pid {} when updating doorbell ident",
                                update_req.pid
                            );
                        }
                        let response = Response::update_doorbell_ident();
                        send_response(&mut stream, &response);
                    }
                    Request::QueryDoorbellIdent((_version, query_req)) => {
                        let daemon = daemon.lock().unwrap();
                        // Look up the current doorbell ident for this pid (legacy method for compatibility)
                        let current_ident =
                            daemon.watch_service().get_doorbell_ident_legacy(query_req.pid);
                        debug!(
                            component = COMPONENT,
                            "AgentFS Daemon: queried doorbell ident for pid {}: {:#x}",
                            query_req.pid,
                            current_ident
                        );
                        let response = Response::query_doorbell_ident(current_ident);
                        send_response(&mut stream, &response);
                    }
                    Request::FsEventBroadcast((_version, _event_broadcast_req)) => {
                        // Handle FsCore event broadcast to shim
                        // This would trigger the watch service to route events
                        // For now, just acknowledge
                        let response = Response::fs_event_broadcast();
                        send_response(&mut stream, &response);
                    }
                    Request::WatchDrainEvents((_version, drain_req)) => {
                        let daemon = daemon.lock().unwrap();
                        debug!(
                            component = COMPONENT,
                            "AgentFS Daemon: watch_drain_events(pid={}, kq_fd={}, max_events={})",
                            drain_req.pid,
                            drain_req.kq_fd,
                            drain_req.max_events
                        );

                        // Drain pending events for this kqueue
                        let events = daemon.watch_service().drain_events(
                            drain_req.pid,
                            drain_req.kq_fd,
                            drain_req.max_events as usize,
                        );

                        debug!(
                            component = COMPONENT,
                            "AgentFS Daemon: drained {} events for kqueue (pid={}, fd={})",
                            events.len(),
                            drain_req.pid,
                            drain_req.kq_fd
                        );

                        let response = Response::watch_drain_events_response(events);
                        send_response(&mut stream, &response);
                    }
                    Request::WatchUnregisterFd((_version, unregister_fd_req)) => {
                        let daemon = daemon.lock().unwrap();
                        debug!(
                            component = COMPONENT,
                            "AgentFS Daemon: watch_unregister_fd(pid={}, fd={})",
                            unregister_fd_req.pid,
                            unregister_fd_req.fd
                        );

                        // Remove all watches for this fd from all kqueues for this pid
                        daemon
                            .watch_service()
                            .unregister_watches_by_fd(unregister_fd_req.pid, unregister_fd_req.fd);

                        let response = Response::watch_unregister_fd();
                        send_response(&mut stream, &response);
                    }
                    Request::WatchUnregisterKqueue((_version, unregister_kq_req)) => {
                        let daemon = daemon.lock().unwrap();
                        debug!(
                            component = COMPONENT,
                            "AgentFS Daemon: watch_unregister_kqueue(pid={}, kq_fd={})",
                            unregister_kq_req.pid,
                            unregister_kq_req.kq_fd
                        );

                        // Remove all watches for this kqueue and clean up kqueue state
                        daemon.watch_service().unregister_watches_for_kqueue(
                            unregister_kq_req.pid,
                            unregister_kq_req.kq_fd,
                        );

                        let response = Response::watch_unregister_kqueue();
                        send_response(&mut stream, &response);
                    }
                    // Metadata operations
                    Request::Stat((_version, stat_req)) => {
                        let path = String::from_utf8_lossy(&stat_req.path).to_string();
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        // Acquire locks, perform operation, release locks BEFORE send_response
                        // to avoid holding locks during potentially blocking I/O
                        let result =
                            daemon.lock().unwrap().core().lock().unwrap().stat(&pid, path.as_ref());
                        match result {
                            Ok(stat_data) => {
                                let response = Response::stat(stat_data);
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("stat failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Lstat((_version, lstat_req)) => {
                        let path = String::from_utf8_lossy(&lstat_req.path).to_string();
                        debug!(
                            component = COMPONENT,
                            session_id = %session_id,
                            pid = client_pid,
                            path = %path,
                            "Lstat: starting, about to get client pid"
                        );
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        debug!(
                            component = COMPONENT,
                            session_id = %session_id,
                            pid = client_pid,
                            path = %path,
                            "Lstat: got pid, about to acquire daemon lock"
                        );
                        // Acquire locks, perform operation, release locks BEFORE send_response
                        // to avoid holding locks during potentially blocking I/O
                        let daemon_guard = daemon.lock().unwrap();
                        debug!(
                            component = COMPONENT,
                            session_id = %session_id,
                            pid = client_pid,
                            path = %path,
                            "Lstat: acquired daemon lock, about to acquire core lock"
                        );
                        let core_guard = daemon_guard.core().lock().unwrap();
                        debug!(
                            component = COMPONENT,
                            session_id = %session_id,
                            pid = client_pid,
                            path = %path,
                            "Lstat: acquired core lock, calling lstat"
                        );
                        let result = core_guard.lstat(&pid, path.as_ref());
                        debug!(
                            component = COMPONENT,
                            session_id = %session_id,
                            pid = client_pid,
                            path = %path,
                            success = result.is_ok(),
                            "Lstat: lstat returned, dropping locks"
                        );
                        drop(core_guard);
                        drop(daemon_guard);
                        debug!(
                            component = COMPONENT,
                            session_id = %session_id,
                            pid = client_pid,
                            path = %path,
                            "Lstat: locks dropped, sending response"
                        );
                        match result {
                            Ok(stat_data) => {
                                let response = Response::lstat(stat_data);
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("lstat failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                        debug!(
                            component = COMPONENT,
                            session_id = %session_id,
                            pid = client_pid,
                            path = %path,
                            "Lstat: response sent"
                        );
                    }
                    Request::Fstat((_version, fstat_req)) => {
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let handle_id = agentfs_core::HandleId(fstat_req.fd as u64);
                        // Acquire locks, perform operation, release locks BEFORE send_response
                        // to avoid holding locks during potentially blocking I/O
                        let result =
                            daemon.lock().unwrap().core().lock().unwrap().fstat(&pid, handle_id);
                        match result {
                            Ok(stat_data) => {
                                let response = Response::fstat(stat_data);
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("fstat failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Fstatat((_version, fstatat_req)) => {
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let path = String::from_utf8_lossy(&fstatat_req.path).to_string();
                        // Acquire locks, perform operation, release locks BEFORE send_response
                        // to avoid holding locks during potentially blocking I/O
                        let result = daemon.lock().unwrap().core().lock().unwrap().fstatat(
                            &pid,
                            path.as_ref(),
                            fstatat_req.flags,
                        );
                        match result {
                            Ok(stat_data) => {
                                let response = Response::fstatat(stat_data);
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("fstatat failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    // Metadata operations
                    Request::Chmod((_version, chmod_req)) => {
                        let path = String::from_utf8_lossy(&chmod_req.path).to_string();
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let result = daemon.lock().unwrap().core().lock().unwrap().set_mode(
                            &pid,
                            path.as_ref(),
                            chmod_req.mode,
                        );
                        match result {
                            Ok(()) => {
                                let response = Response::chmod();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("chmod failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Fchmod((_version, fchmod_req)) => {
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let handle_id = agentfs_core::HandleId(fchmod_req.fd as u64);
                        let result = daemon.lock().unwrap().core().lock().unwrap().fchmod(
                            &pid,
                            handle_id,
                            fchmod_req.mode,
                        );
                        match result {
                            Ok(()) => {
                                let response = Response::fchmod();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("fchmod failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    // Namespace operations
                    Request::Link((_version, link_req)) => {
                        let old_path = String::from_utf8_lossy(&link_req.old_path).to_string();
                        let new_path = String::from_utf8_lossy(&link_req.new_path).to_string();
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        // Use linkat with flags=0 for link() semantics
                        let result = daemon.lock().unwrap().core().lock().unwrap().linkat(
                            &pid,
                            old_path.as_ref(),
                            new_path.as_ref(),
                            0,
                        );
                        match result {
                            Ok(()) => {
                                let response = Response::link();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("link failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Linkat((_version, linkat_req)) => {
                        let old_path = String::from_utf8_lossy(&linkat_req.old_path).to_string();
                        let new_path = String::from_utf8_lossy(&linkat_req.new_path).to_string();
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let result = daemon.lock().unwrap().core().lock().unwrap().linkat(
                            &pid,
                            old_path.as_ref(),
                            new_path.as_ref(),
                            linkat_req.flags,
                        );
                        match result {
                            Ok(()) => {
                                let response = Response::linkat();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("linkat failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Symlink((_version, symlink_req)) => {
                        let target = String::from_utf8_lossy(&symlink_req.target).to_string();
                        let linkpath = String::from_utf8_lossy(&symlink_req.linkpath).to_string();
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let result = daemon.lock().unwrap().core().lock().unwrap().symlinkat(
                            &pid,
                            &target,
                            linkpath.as_ref(),
                        );
                        match result {
                            Ok(()) => {
                                let response = Response::symlink();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("symlink failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Unlink((_version, unlink_req)) => {
                        let path = String::from_utf8_lossy(&unlink_req.path).to_string();
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let result = daemon
                            .lock()
                            .unwrap()
                            .core()
                            .lock()
                            .unwrap()
                            .unlink(&pid, path.as_ref());
                        match result {
                            Ok(()) => {
                                let response = Response::unlink();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("unlink failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Unlinkat((_version, unlinkat_req)) => {
                        let path = String::from_utf8_lossy(&unlinkat_req.path).to_string();
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let result = daemon
                            .lock()
                            .unwrap()
                            .core()
                            .lock()
                            .unwrap()
                            .unlinkat(&pid, path.as_ref(), unlinkat_req.flags);
                        match result {
                            Ok(()) => {
                                let response = Response::unlinkat();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("unlinkat failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Remove((_version, remove_req)) => {
                        let path = String::from_utf8_lossy(&remove_req.path).to_string();
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let result = daemon
                            .lock()
                            .unwrap()
                            .core()
                            .lock()
                            .unwrap()
                            .remove(&pid, path.as_ref());
                        match result {
                            Ok(()) => {
                                let response = Response::remove();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("remove failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Rename((_version, rename_req)) => {
                        let old_path = String::from_utf8_lossy(&rename_req.old_path).to_string();
                        let new_path = String::from_utf8_lossy(&rename_req.new_path).to_string();
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let result = daemon.lock().unwrap().core().lock().unwrap().rename(
                            &pid,
                            old_path.as_ref(),
                            new_path.as_ref(),
                        );
                        match result {
                            Ok(()) => {
                                let response = Response::rename();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("rename failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Mkdir((_version, mkdir_req)) => {
                        let path = String::from_utf8_lossy(&mkdir_req.path).to_string();
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let result = daemon.lock().unwrap().core().lock().unwrap().mkdir(
                            &pid,
                            path.as_ref(),
                            mkdir_req.mode,
                        );
                        match result {
                            Ok(()) => {
                                let response = Response::mkdir();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("mkdir failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Mkdirat((_version, mkdirat_req)) => {
                        let path = String::from_utf8_lossy(&mkdirat_req.path).to_string();
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let result = daemon.lock().unwrap().core().lock().unwrap().mkdirat(
                            &pid,
                            path.as_ref(),
                            mkdirat_req.mode,
                        );
                        match result {
                            Ok(()) => {
                                let response = Response::mkdirat();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("mkdirat failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Copyfile((_version, copyfile_req)) => {
                        let src_path = String::from_utf8_lossy(&copyfile_req.src_path).to_string();
                        let dst_path = String::from_utf8_lossy(&copyfile_req.dst_path).to_string();
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let result = daemon.lock().unwrap().core().lock().unwrap().copyfile(
                            &pid,
                            src_path.as_ref(),
                            dst_path.as_ref(),
                            &copyfile_req.state,
                            copyfile_req.flags,
                        );
                        match result {
                            Ok(()) => {
                                let response = Response::copyfile();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("copyfile failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Fcopyfile((_version, fcopyfile_req)) => {
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let src_handle_id = agentfs_core::HandleId(fcopyfile_req.src_fd as u64);
                        let dst_handle_id = agentfs_core::HandleId(fcopyfile_req.dst_fd as u64);
                        let result = daemon.lock().unwrap().core().lock().unwrap().fcopyfile(
                            &pid,
                            src_handle_id,
                            dst_handle_id,
                            &fcopyfile_req.state,
                            fcopyfile_req.flags,
                        );
                        match result {
                            Ok(()) => {
                                let response = Response::fcopyfile();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("fcopyfile failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Clonefile((_version, clonefile_req)) => {
                        let src_path = String::from_utf8_lossy(&clonefile_req.src_path).to_string();
                        let dst_path = String::from_utf8_lossy(&clonefile_req.dst_path).to_string();
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let result = daemon.lock().unwrap().core().lock().unwrap().clonefile(
                            &pid,
                            src_path.as_ref(),
                            dst_path.as_ref(),
                            clonefile_req.flags,
                        );
                        match result {
                            Ok(()) => {
                                let response = Response::clonefile();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("clonefile failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Fclonefileat((_version, fclonefileat_req)) => {
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let src_dirfd = agentfs_core::HandleId(fclonefileat_req.src_dirfd as u64);
                        let dst_dirfd = agentfs_core::HandleId(fclonefileat_req.dst_dirfd as u64);
                        let src_path = String::from_utf8_lossy(&fclonefileat_req.src_path).to_string();
                        let dst_path = String::from_utf8_lossy(&fclonefileat_req.dst_path).to_string();
                        let result = daemon.lock().unwrap().core().lock().unwrap().fclonefileat(
                            &pid,
                            src_dirfd,
                            src_path.as_ref(),
                            dst_dirfd,
                            dst_path.as_ref(),
                            fclonefileat_req.flags,
                        );
                        match result {
                            Ok(()) => {
                                let response = Response::fclonefileat();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response = Response::error(
                                    format!("fclonefileat failed: {}", e),
                                    Some(2),
                                );
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Truncate((_version, truncate_req)) => {
                        let path = String::from_utf8_lossy(&truncate_req.path).to_string();
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        // For path-based truncate, we need to open the file first
                        let core_guard = daemon.lock().unwrap();
                        let core = core_guard.core().lock().unwrap();
                        // Use open() instead of create() since we're opening existing file
                        match core.open(
                            &pid,
                            path.as_ref(),
                            &agentfs_core::OpenOptions {
                                read: true,
                                write: true,
                                create: false,
                                truncate: false,
                                append: false,
                                share: vec![],
                                stream: None,
                            },
                        ) {
                            Ok(handle) => match core.ftruncate(&pid, handle, truncate_req.length) {
                                Ok(()) => {
                                    let _ = core.close(&pid, handle);
                                    drop(core);
                                    drop(core_guard);
                                    let response = Response::truncate();
                                    send_response(&mut stream, &response);
                                }
                                Err(e) => {
                                    let _ = core.close(&pid, handle);
                                    drop(core);
                                    drop(core_guard);
                                    let response =
                                        Response::error(format!("truncate failed: {}", e), Some(2));
                                    send_response(&mut stream, &response);
                                }
                            },
                            Err(e) => {
                                drop(core);
                                drop(core_guard);
                                let response =
                                    Response::error(format!("truncate failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Futimes((_version, futimes_req)) => {
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let handle_id = agentfs_core::HandleId(futimes_req.fd as u64);
                        let times = futimes_req.times.map(|t| (t.0, t.1));
                        let result = daemon
                            .lock()
                            .unwrap()
                            .core()
                            .lock()
                            .unwrap()
                            .futimes(&pid, handle_id, times);
                        match result {
                            Ok(()) => {
                                let response = Response::futimes();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("futimes failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Utimes((_version, utimes_req)) => {
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let path = String::from_utf8_lossy(&utimes_req.path).to_string();
                        // utimes is equivalent to utimensat with flags=0
                        let result = daemon.lock().unwrap().core().lock().unwrap().utimensat(
                            &pid,
                            path.as_ref(),
                            utimes_req.times,
                            0,
                        );
                        match result {
                            Ok(()) => {
                                let response = Response::utimes();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("utimes failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Utimensat((_version, utimensat_req)) => {
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let path = String::from_utf8_lossy(&utimensat_req.path).to_string();
                        let result = daemon.lock().unwrap().core().lock().unwrap().utimensat(
                            &pid,
                            path.as_ref(),
                            utimensat_req.times,
                            utimensat_req.flags,
                        );
                        match result {
                            Ok(()) => {
                                let response = Response::utimensat();
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("utimensat failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Fstatfs((_version, fstatfs_req)) => {
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let handle_id = agentfs_core::HandleId(fstatfs_req.fd as u64);
                        let result =
                            daemon.lock().unwrap().core().lock().unwrap().fstatfs(&pid, handle_id);
                        match result {
                            Ok(statfs_data) => {
                                let response = Response::fstatfs(statfs_data);
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("fstatfs failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    Request::Statfs((_version, statfs_req)) => {
                        let path = String::from_utf8_lossy(&statfs_req.path).to_string();
                        let pid = get_client_pid_helper(&daemon, client_pid);
                        let result = daemon
                            .lock()
                            .unwrap()
                            .core()
                            .lock()
                            .unwrap()
                            .statfs(&pid, path.as_ref());
                        match result {
                            Ok(statfs_data) => {
                                let response = Response::statfs(statfs_data);
                                send_response(&mut stream, &response);
                            }
                            Err(e) => {
                                let response =
                                    Response::error(format!("statfs failed: {}", e), Some(2));
                                send_response(&mut stream, &response);
                            }
                        }
                    }
                    // All other request types would be handled here...
                    _ => {
                        let response =
                            Response::error("unsupported request (bin)".to_string(), Some(3));
                        send_response(&mut stream, &response);
                    }
                }
            }
            Err(e) => {
                error!(
                    component = COMPONENT,
                    operation = "decode_request",
                    error = ?e,
                    "failed to decode request"
                );
                break;
            }
        }
    }

    // Cleanup: unregister the connection
    cleanup();
}

fn send_response(stream: &mut UnixStream, response: &Response) {
    let encoded = encode_ssz_message(&response);
    let len_bytes = (encoded.len() as u32).to_le_bytes();

    let _ = stream.write_all(&len_bytes);
    let _ = stream.write_all(&encoded);
    let _ = stream.flush();
}
