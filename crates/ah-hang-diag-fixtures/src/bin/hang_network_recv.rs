// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: recv on stalled socket.
//!
//! This fixture creates a TCP server that accepts connections but never sends
//! any data, then connects a client to it and blocks on recv. This simulates
//! waiting for data from a server that has stalled or is not responding.
//!
//! # Expected Classification
//!
//! This fixture should be classified as `BlockedCategory::Network`.
//!
//! # Indicators
//!
//! - Process state: `S` (interruptible sleep)
//! - Syscall: `read`, `recv`, or `recvfrom`
//! - Socket in ESTABLISHED state
//! - File descriptor is a connected socket

use ah_hang_diag_fixtures::signal_ready;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;

/// Write an error message to stderr without using eprintln! macro.
fn write_error(msg: &str) {
    let _ = std::io::stderr().write_all(msg.as_bytes());
    let _ = std::io::stderr().write_all(b"\n");
}

fn main() {
    // Bind to localhost on an ephemeral port
    // Using port 0 lets the OS assign an available port
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(e) => {
            // If we can't bind, exit with an error message to stderr
            write_error(&format!("Failed to bind listener: {e}"));
            std::process::exit(1);
        }
    };

    let addr = match listener.local_addr() {
        Ok(a) => a,
        Err(e) => {
            write_error(&format!("Failed to get local address: {e}"));
            std::process::exit(1);
        }
    };

    // Spawn a thread to accept the connection but never send any data
    // This thread acts as a "stalled server"
    thread::spawn(move || {
        // Accept one connection
        let (_stream, _peer_addr) = match listener.accept() {
            Ok(conn) => conn,
            Err(_) => return,
        };

        // Hold the connection open but never send data
        // Sleep forever to keep the connection alive
        loop {
            thread::sleep(std::time::Duration::from_secs(3600));
        }
    });

    // Connect to our local server
    let mut stream = match TcpStream::connect(addr) {
        Ok(s) => s,
        Err(e) => {
            write_error(&format!("Failed to connect: {e}"));
            std::process::exit(1);
        }
    };

    // Signal that we're about to block on recv
    signal_ready();

    // Block forever waiting for data that will never arrive
    let mut buffer = [0u8; 1024];
    let _ = stream.read(&mut buffer);
}
