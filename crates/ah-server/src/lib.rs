// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reusable daemon lifecycle helpers shared across `ah` daemonized
//! subcommands. Provides the accept-vs-idle `tokio::select!` loop, a
//! `SocketCleanup` Drop guard for the bound UDS, a `setsid()`-based
//! detached-spawn primitive, the PID-file shape and read/write helpers,
//! the CLI-side discovery + on-demand spawn helper, and (M14) the
//! [`vault_sync`] background credential-sync driver that runs
//! `ah-vault-sync-client`'s `run_interval` on the daemon's lifecycle.

pub mod adaptive_stream;
pub mod badge_delivery;
pub mod client;
pub mod current_build;
pub mod daemon_placement;
pub mod daemon_spawn_route;
pub mod dashboards;
pub mod desktop_input;
pub mod direct_upstream;
#[cfg(unix)]
pub mod exec_handover;
pub mod fleet_sessions;
pub mod fleet_tasks;
pub mod launchd_start;
pub mod lifecycle;
pub mod lifecycle_sync;
pub mod open_streams;
pub mod paths;
pub mod pidfile;
pub mod port;
pub mod primary_state_guard;
pub mod private_request;
pub mod producer_account_handoff;
pub mod queue_forwarder;
pub mod recorder;
mod recording_tail;
mod recordings_index_writer;
pub mod rpc;
pub mod server_pool;
pub mod session_adoption;
pub mod session_index;
pub mod session_router;
pub mod spawn;
pub mod supervised_launch;
#[cfg(feature = "test-support")]
pub mod test_support;
pub mod upgrade_frames;
pub mod upload_refusal;
pub mod upload_spool;
pub mod uploader;
pub mod upstream;
pub mod vault_sync;
pub mod version_transitions;

pub use client::{EnsureDaemonOptions, ensure_daemon_running};
pub use port::{CurrentPortOptions, current_port, current_port_with_options};
