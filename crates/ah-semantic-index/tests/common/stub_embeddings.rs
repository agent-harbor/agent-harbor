// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A local OpenAI-compatible embeddings server for the provider tests.
//!
//! Why a stub, not the real endpoint: the self-hosted endpoint on a fleet GPU
//! host is SIE4, waiting on the operator's choice of host, and the tests must
//! run on any machine without network. The stub is a real HTTP server on a
//! loopback port, so the provider's client, timeouts, request body, response
//! parsing and connection errors are all exercised for real; only the model
//! is replaced, by a deterministic bag-of-words embedding (each word adds one
//! to a hashed coordinate, then the vector is normalised), so texts that share
//! words are near each other and the vectors are meaningful to rank by. It
//! counts requests, so a test can prove that no text was sent.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

pub struct StubEmbeddings {
    port: u16,
    dimension: usize,
    requests: Arc<AtomicUsize>,
    last_authorization: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl StubEmbeddings {
    /// Serve vectors of `dimension` on a free loopback port.
    pub fn start(dimension: usize) -> Self {
        Self::start_with_limit(dimension, usize::MAX)
    }

    /// Like [`StubEmbeddings::start`], refusing with HTTP 413 any request
    /// with an input longer than `max_input_chars`, as a server does for an
    /// input longer than its model accepts.
    pub fn start_with_limit(dimension: usize, max_input_chars: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(AtomicUsize::new(0));
        let last_authorization = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (requests, auth, stop) =
                (requests.clone(), last_authorization.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            requests.fetch_add(1, Ordering::SeqCst);
                            serve(stream, dimension, max_input_chars, &auth);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            })
        };
        Self {
            port,
            dimension,
            requests,
            last_authorization,
            stop,
            thread: Some(thread),
        }
    }

    /// The API base URL (`http://127.0.0.1:<port>/v1`).
    pub fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.port)
    }

    pub fn dimension(&self) -> usize {
        self.dimension
    }

    /// Connections accepted so far.
    pub fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    /// The `Authorization` header of the last request.
    pub fn last_authorization(&self) -> Option<String> {
        self.last_authorization.lock().unwrap().clone()
    }

    /// Stop serving and close the port, so connections to it are refused.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for StubEmbeddings {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The stub's embedding of `text`.
pub fn bag_of_words(text: &str, dimension: usize) -> Vec<f32> {
    let mut v = vec![0f32; dimension];
    for word in text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
        let mut h: u64 = 1469598103934665603; // FNV-1a
        for b in word.to_lowercase().bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(1099511628211);
        }
        v[(h % dimension as u64) as usize] += 1.0;
    }
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        v.iter_mut().for_each(|x| *x /= norm);
    }
    v
}

/// Answer one `POST /v1/embeddings` request and close the connection.
fn serve(
    stream: TcpStream,
    dimension: usize,
    max_input_chars: usize,
    auth: &Mutex<Option<String>>,
) {
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() || line == "\r\n" || line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap_or((&line, ""));
        let value = value.trim().to_string();
        match name.to_ascii_lowercase().as_str() {
            "content-length" => content_length = value.parse().unwrap_or(0),
            "authorization" => *auth.lock().unwrap() = Some(value),
            _ => {}
        }
    }
    let mut body = vec![0u8; content_length];
    let _ = reader.read_exact(&mut body);
    let (status, response) = if !request_line.starts_with("POST /v1/embeddings ") {
        ("404 Not Found", serde_json::json!({ "error": "not found" }))
    } else {
        let request: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        let inputs: Vec<String> = request["input"]
            .as_array()
            .map(|a| a.iter().filter_map(|t| t.as_str().map(String::from)).collect())
            .unwrap_or_default();
        if inputs.iter().any(|t| t.chars().count() > max_input_chars) {
            (
                "413 Payload Too Large",
                serde_json::json!({ "error": "input too long" }),
            )
        } else {
            let data: Vec<serde_json::Value> = inputs
                .iter()
                .enumerate()
                .map(|(index, text)| {
                    serde_json::json!({ "index": index, "embedding": bag_of_words(text, dimension) })
                })
                .collect();
            (
                "200 OK",
                serde_json::json!({ "data": data, "model": request["model"] }),
            )
        }
    };
    let body = response.to_string();
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.flush();
}
