// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS Daemon executable — thin wrapper around the library daemon.
//!
//! Parses CLI arguments, creates the daemon instance, accepts connections,
//! and delegates all client handling (handshake + request dispatch) to
//! [`agentfs_daemon::handle_client_connection`].

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use tracing::{error, info};

#[cfg(unix)]
use std::os::unix::net::UnixListener;

use agentfs_daemon::AgentFsDaemon;
#[cfg(any(unix, windows))]
use agentfs_daemon::handle_client_connection;
use ah_logging::{CliLogLevel, CliLoggingArgs};
use clap::Parser;

const COMPONENT: &str = "agentfs-daemon";

#[derive(Parser)]
#[command(name = "agentfs-daemon")]
#[command(about = "AgentFS Daemon - Production-ready filesystem daemon with interpose support")]
#[command(version, author, long_about = None)]
struct Cli {
    /// IPC endpoint path (Unix socket on macOS/Linux, named pipe path on Windows)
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

    /// Prefer native snapshots for HostFs backstores when the backing filesystem supports them
    #[arg(long, default_value_t = false)]
    prefer_native_snapshots: bool,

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

fn main() {
    let cli = Cli::parse();

    // Initialize logging
    if let Err(e) = cli.logging.init_with_default_level("agentfs-daemon", false, CliLogLevel::Info)
    {
        let _ = writeln!(std::io::stderr(), "Failed to initialize logging: {}", e);
        std::process::exit(1);
    }

    // Parse backstore mode
    let backstore_mode = match cli.backstore_mode.as_str() {
        "InMemory" => agentfs_core::config::BackstoreMode::InMemory,
        "HostFs" => {
            let root = cli
                .backstore_root
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp/agentfs-backstore"));
            agentfs_core::config::BackstoreMode::HostFs {
                root,
                prefer_native_snapshots: cli.prefer_native_snapshots,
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

    // Create the daemon instance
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

    // Platform-specific listener setup and accept loop
    #[cfg(unix)]
    {
        // Clean up any existing socket file
        let _ = std::fs::remove_file(&socket_path);

        let listener = UnixListener::bind(&socket_path).expect("failed to bind socket");
        info!(
            component = COMPONENT,
            "AgentFS Daemon: listening on {}", socket_path
        );

        accept_loop(listener.incoming(), daemon);
    }

    #[cfg(windows)]
    {
        let pipe_name = ah_ipc::to_pipe_name(std::path::Path::new(&socket_path));
        let listener = agentfs_daemon::named_pipe::SyncNamedPipeListener::bind(&pipe_name)
            .expect("failed to bind named pipe");
        info!(
            component = COMPONENT,
            "AgentFS Daemon: listening on {}", pipe_name
        );

        accept_loop(listener.incoming(), daemon);
    }

    #[cfg(not(any(unix, windows)))]
    {
        error!(
            component = COMPONENT,
            "AgentFS Daemon is not supported on this platform"
        );
        std::process::exit(1);
    }

    info!(component = COMPONENT, "AgentFS Daemon: shutting down");
}

/// Accept loop for Unix domain sockets.
#[cfg(unix)]
fn accept_loop(
    incoming: impl Iterator<Item = std::io::Result<std::os::unix::net::UnixStream>>,
    daemon: Arc<Mutex<AgentFsDaemon>>,
) {
    for stream in incoming {
        match stream {
            Ok(stream) => {
                let daemon_clone = daemon.clone();
                thread::spawn(move || {
                    handle_client_connection(stream, daemon_clone);
                });
            }
            Err(e) => {
                error!(component = COMPONENT, "AgentFS Daemon: accept error: {}", e);
                break;
            }
        }
    }
}

/// Accept loop for Windows named pipes.
#[cfg(windows)]
fn accept_loop(
    incoming: impl Iterator<Item = std::io::Result<agentfs_daemon::named_pipe::SyncNamedPipeStream>>,
    daemon: Arc<Mutex<AgentFsDaemon>>,
) {
    for stream in incoming {
        match stream {
            Ok(stream) => {
                let daemon_clone = daemon.clone();
                thread::spawn(move || {
                    handle_client_connection(stream, daemon_clone);
                });
            }
            Err(e) => {
                error!(component = COMPONENT, "AgentFS Daemon: accept error: {}", e);
                break;
            }
        }
    }
}
