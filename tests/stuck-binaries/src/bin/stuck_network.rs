// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: Network timeout simulation (TCP connect to non-routable IP).
//!
//! This binary attempts to connect to a non-routable IP address, causing the
//! TCP connection to hang indefinitely as SYN packets are never acknowledged.
//!
//! # Expected Classification
//!
//! This fixture should be classified as `BlockedCategory::Network`.
//!
//! # Expected Anti-Halting Behavior
//!
//! When detected:
//! 1. Process should be terminated after timeout
//! 2. Agent should receive feedback about network issues
//! 3. Recommendations should include:
//!    - Using timeouts on network operations
//!    - Checking network connectivity
//!    - Using async operations with cancellation
//!
//! # Real-World Context
//!
//! This simulates scenarios like:
//! - Connecting to a database server that's down
//! - API calls to unreachable endpoints
//! - Network partitions in distributed systems
//!
//! # Indicators
//!
//! - Process state: `S` (interruptible sleep)
//! - Syscall: `connect`
//! - Socket in SYN_SENT state
//! - File descriptor is a socket connected to unreachable IP

use ah_hang_diag_fixtures::signal_ready;
use std::net::TcpStream;

fn main() {
    // Signal ready before attempting the connection
    signal_ready();

    // Attempt to connect to a non-routable IP address.
    //
    // 10.255.255.1 is in the 10.0.0.0/8 private range but is typically not
    // configured on local networks. Since it's in the private range, it won't
    // be routed to the internet either, ensuring the connection hangs rather
    // than being immediately refused.
    //
    // The TCP stack will repeatedly send SYN packets and wait for SYN-ACK,
    // which will never arrive. This blocks the process in the connect syscall.
    let _ = TcpStream::connect("10.255.255.1:1234");
}
