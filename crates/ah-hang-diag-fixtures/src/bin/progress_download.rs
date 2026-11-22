// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: Simulated download - network activity simulation.
//!
//! This fixture simulates a download process that makes progress through
//! network activity. Unlike the hang_network_* fixtures, this one shows
//! actual data transfer and should be classified as "making progress".
//!
//! # Expected Classification
//!
//! This fixture should NOT be classified as any hang category. The progress
//! monitor should detect network I/O activity and determine that the process
//! is making progress.
//!
//! # Implementation
//!
//! Since we can't rely on external servers for a fixture, this simulates
//! network activity by:
//! 1. Creating a local TCP server that sends data
//! 2. Connecting to it and reading data in chunks
//! 3. Writing received data to a local file
//!
//! # Indicators
//!
//! - Network I/O (bytes received increasing)
//! - File writes (download destination file growing)
//! - Active syscalls (recv, write alternating)

use ah_hang_diag_fixtures::signal_ready;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

/// How many 4 KiB chunks the simulated server sends, 50 ms apart; read from
/// `AH_FIXTURE_DOWNLOAD_CHUNKS` when it parses.
///
/// The default 50 is 2.5 seconds of transfer, and that is also the entire
/// lifetime of this fixture's progress: the sender then closes the stream,
/// the download loop sees EOF, and the process exits 0.
/// `test_progress_download_completes` waits for exactly that, so the default
/// has to stay where it is.
///
/// A caller that must still be making progress when a *diagnosis* finally
/// samples it cannot fit inside 2.5 seconds on a loaded host.
/// `ah-command-trace-server`'s
/// `test_a_progressing_command_gets_its_deadline_extended` is that caller:
/// in run 44948279554 (job 136998688276) it confirmed two file writes, slept
/// 150 ms, and got `Kill` -- the bundle reads `recvfrom -> blocked on
/// network I/O`, `L0 overran its 200ms budget before this reading was taken
/// (host load)`, `degraded: true`, and a conclusion at L2 `stalled_for:
/// 6.136523537s`. Six seconds is past the end of a 2.5-second download, so
/// the engine was sampling a fixture whose work was over. Such a caller sets
/// this variable instead of racing it.
const CHUNKS_ENV: &str = "AH_FIXTURE_DOWNLOAD_CHUNKS";

/// The chunk count for this run.
fn total_chunks() -> usize {
    std::env::var(CHUNKS_ENV)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(50)
}

/// Write an error message to stderr without using eprintln! macro.
fn write_error(msg: &str) {
    let _ = std::io::stderr().write_all(msg.as_bytes());
    let _ = std::io::stderr().write_all(b"\n");
}

fn main() {
    // Create a temporary file for the "download"
    let temp_dir = std::env::temp_dir().join(format!("download_fixture_{}", std::process::id()));

    if let Err(e) = fs::create_dir_all(&temp_dir) {
        write_error(&format!("Failed to create temp directory: {e}"));
        std::process::exit(1);
    }

    let download_path = temp_dir.join("downloaded_file.bin");

    // Bind to localhost on an ephemeral port
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(e) => {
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

    // Spawn a "server" thread that sends data slowly (simulating download)
    let chunks = total_chunks();
    thread::spawn(move || {
        let (mut stream, _peer_addr) = match listener.accept() {
            Ok(conn) => conn,
            Err(_) => return,
        };

        // Send data in chunks, with delays to simulate network latency
        let chunk_size = 4096;
        let total_chunks = chunks; // 4 KiB each, 50 ms apart

        for chunk_num in 0..total_chunks {
            // Generate some data for this chunk
            let data: Vec<u8> =
                (0..chunk_size).map(|i| ((chunk_num * chunk_size + i) % 256) as u8).collect();

            if stream.write_all(&data).is_err() {
                return;
            }

            // Simulate network delay
            thread::sleep(Duration::from_millis(50));
        }

        // Send EOF by closing the stream
        drop(stream);
    });

    // Give the server a moment to start
    thread::sleep(Duration::from_millis(50));

    // Connect to our local server
    let mut stream = match TcpStream::connect(addr) {
        Ok(s) => s,
        Err(e) => {
            write_error(&format!("Failed to connect: {e}"));
            std::process::exit(1);
        }
    };

    // Signal that we're ready and starting the download
    signal_ready();

    // Open the download destination file
    let mut output_file = match File::create(&download_path) {
        Ok(f) => f,
        Err(e) => {
            write_error(&format!("Failed to create output file: {e}"));
            std::process::exit(1);
        }
    };

    // Read data from the network and write to file
    let mut buffer = [0u8; 1024];
    let mut total_bytes = 0u64;

    loop {
        match stream.read(&mut buffer) {
            Ok(0) => {
                // EOF - download complete
                break;
            }
            Ok(n) => {
                // Write to file
                if output_file.write_all(&buffer[..n]).is_err() {
                    break;
                }
                total_bytes += n as u64;

                // Periodically sync to disk to show file activity
                if total_bytes.is_multiple_of(4096) {
                    let _ = output_file.sync_data();
                }
            }
            Err(_) => {
                break;
            }
        }
    }

    // Final sync
    let _ = output_file.sync_all();

    // Clean up
    drop(output_file);
    let _ = fs::remove_dir_all(&temp_dir);

    // Download complete - exit normally
    std::process::exit(0);
}
