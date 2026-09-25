// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TCP connect probe: `connect_tester <ip:port>`.
//!
//! Exit codes: 0 = connected; 3 = `ENETUNREACH` (no route, as inside a fresh
//! network namespace that only has loopback); 1 = any other failure
//! (refused, timed out, ...). Distinguishing "no route" lets the orchestrator
//! prove *why* egress fails without needing internet access for a control.

use std::net::{SocketAddr, TcpStream};
use std::time::Duration;
use tracing::{error, info};

fn main() {
    tracing_subscriber::fmt::init();
    let Some(addr) = std::env::args().nth(1).and_then(|a| a.parse::<SocketAddr>().ok()) else {
        error!("usage: connect_tester <ip:port>");
        std::process::exit(64);
    };
    match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
        Ok(_) => {
            info!(%addr, "connected");
            std::process::exit(0);
        }
        Err(e) if e.raw_os_error() == Some(libc_enetunreach()) => {
            info!(%addr, error = %e, "no route");
            std::process::exit(3);
        }
        Err(e) => {
            info!(%addr, error = %e, "connect failed");
            std::process::exit(1);
        }
    }
}

/// `ENETUNREACH` on Linux (<asm-generic/errno.h>).
const fn libc_enetunreach() -> i32 {
    101
}
