// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reusable daemon lifecycle helpers shared across `ah` daemonized
//! subcommands. Provides the accept-vs-idle `tokio::select!` loop, a
//! `SocketCleanup` Drop guard for the bound UDS, a `setsid()`-based
//! detached-spawn primitive, the PID-file shape and read/write helpers,
//! and the CLI-side discovery + on-demand spawn helper.

pub mod client;
pub mod lifecycle;
pub mod paths;
pub mod pidfile;
pub mod port;
pub mod recorder;
pub mod rpc;
pub mod spawn;
pub mod uploader;

pub use client::{EnsureDaemonOptions, ensure_daemon_running};
pub use port::{CurrentPortOptions, current_port, current_port_with_options};
