// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A recorder's snapshot socket (`specs/ah-agent-record.md` § 8) that keeps
//! the bytes of every request instead of decoding them. A test can then name
//! a request by its selector on the wire, which is what an older or newer
//! recorder sees, and it compiles before that request exists.

#![allow(dead_code)] // each test binary uses the part it needs

use std::io::{Read as _, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ssz::Encode as _;

/// `SnapshotTaken`'s selector.
pub const SNAPSHOT_TAKEN: u8 = 8;
/// `SnapshotFailed`'s selector, the first after the requests that existed
/// before it.
pub const SNAPSHOT_FAILED: u8 = 14;

/// How the socket treats a request.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// Answers success, as a recorder that knows the request does.
    Success,
    /// Closes the connection unanswered, as a recorder does with a request it
    /// cannot decode.
    Close,
}

/// The listening socket and the requests it received.
pub struct RawRecorder {
    socket: PathBuf,
    requests: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl RawRecorder {
    /// Listen on `socket` until the test process ends.
    pub fn start(socket: PathBuf, answer: Answer) -> Self {
        let listener = UnixListener::bind(&socket).expect("bind the recorder socket");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let received = Arc::clone(&requests);
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let Some((request, stream)) = read_request(stream) else {
                    continue;
                };
                received.lock().expect("requests").push(request);
                if answer == Answer::Success {
                    answer_success(stream);
                }
            }
        });
        Self { socket, requests }
    }

    /// The path the socket listens on.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// The selector and the UTF-8 payload of every request so far. A request is
    /// kept before it is answered, so all requests of an exited sender are here.
    pub fn requests(&self) -> Vec<(u8, String)> {
        self.requests
            .lock()
            .expect("requests")
            .iter()
            .map(|request| {
                let (selector, payload) = request.split_first().expect("a selector");
                (*selector, String::from_utf8_lossy(payload).into_owned())
            })
            .collect()
    }

    /// The reasons of the `SnapshotFailed` requests so far.
    pub fn failures(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .filter(|(selector, _)| *selector == SNAPSHOT_FAILED)
            .map(|(_, reason)| reason)
            .collect()
    }
}

/// One length-prefixed request of `stream`, and the stream, still open.
fn read_request(mut stream: UnixStream) -> Option<(Vec<u8>, UnixStream)> {
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).ok()?;
    let len = u32::from_le_bytes(len) as usize;
    assert!(len <= ah_recorder::ipc::MAX_REQUEST_BYTES, "{len} bytes");
    let mut request = vec![0u8; len];
    stream.read_exact(&mut request).ok()?;
    Some((request, stream))
}

fn answer_success(mut stream: UnixStream) {
    let response = ah_recorder::ipc::Response::success(0, 0, 0).as_ssz_bytes();
    let _ = stream.write_all(&(response.len() as u32).to_le_bytes());
    let _ = stream.write_all(&response);
}
