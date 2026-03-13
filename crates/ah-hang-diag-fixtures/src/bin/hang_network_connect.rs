// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: TCP connect to non-routable IP.
//!
//! This fixture attempts to connect to a non-routable IP address (10.255.255.1:1234),
//! which will cause the TCP connection to hang indefinitely as SYN packets are
//! never acknowledged.
//!
//! # Expected Classification
//!
//! This fixture should be classified as `BlockedCategory::Network`.
//!
//! # Indicators
//!
//! - Process state: `S` (interruptible sleep)
//! - Syscall: `connect`
//! - Socket in SYN_SENT state
//! - File descriptor is a socket connected to 10.255.255.1:1234
//!
//! # Note
//!
//! The non-routable IP 10.255.255.1 is in the 10.0.0.0/8 private range but
//! is typically not configured in local networks, ensuring the connection
//! will hang rather than be immediately refused.

use ah_hang_diag_fixtures::signal_ready;
use std::net::TcpStream;

fn main() {
    // Signal ready before attempting the connection
    signal_ready();

    // Attempt to connect to a non-routable IP address
    // This will block indefinitely as the SYN packet will never be acknowledged
    //
    // 10.255.255.1 is a private IP that is unlikely to exist on any local network,
    // and since it's in the private range, it won't be routed to the internet.
    // This ensures the connection attempt hangs rather than being refused.
    let _ = TcpStream::connect("10.255.255.1:1234");
}
