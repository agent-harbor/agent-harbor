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
//!
//! SIE4's tests (`sie4_endpoint.rs`) prove their own checks against it before
//! they are trusted on the real endpoint, so the stub can also answer the way
//! a good model and a useless one would ([`Vectors`]), demand a bearer key,
//! and serve vectors of another dimension than the one configured
//! ([`StubOptions`]). Those answers are made up, not recorded from a model:
//! they are the two ends a retrieval check must tell apart.

use ah_semantic_index::evaluation::EvalSet;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// What vectors the stub answers with.
#[derive(Clone, Default)]
pub enum Vectors {
    /// [`bag_of_words`]: texts that share words are near each other.
    #[default]
    BagOfWords,
    /// A perfect model for one evaluation set ([`Oracle`]).
    Oracle(Arc<Oracle>),
    /// A useless model: a pseudo-random unit vector seeded by the text, so
    /// the same text always gets the same vector and nothing else is near it.
    Noise,
    /// A broken model that answers every text with the zero vector.
    Zero,
    /// A broken model that answers every text with the same unit vector.
    Constant,
}

/// The vectors of a model that answers every query of an [`EvalSet`]
/// perfectly. Each distinct target section has its own coordinate: a query
/// of the set gets its target's coordinate, and so does a text whose first
/// line is a Markdown heading with that section's text (the first chunk of
/// the section, which starts with its heading line). Any other text gets
/// coordinate 0, which no query of the set points at. Vector search then
/// ranks the target first for every query, with every other chunk tied
/// below it at score 0.
pub struct Oracle {
    by_query: HashMap<String, usize>,
    by_section: HashMap<String, usize>,
    coordinates: usize,
}

impl Oracle {
    pub fn new(set: &EvalSet) -> Self {
        let mut by_section = HashMap::new();
        let mut by_query = HashMap::new();
        for q in &set.queries {
            let next = by_section.len() + 1;
            let coordinate = *by_section.entry(q.target.section.clone()).or_insert(next);
            by_query.insert(q.query.clone(), coordinate);
        }
        let coordinates = by_section.len() + 1;
        Self {
            by_query,
            by_section,
            coordinates,
        }
    }

    /// The smallest dimension that has a coordinate for every section.
    pub fn min_dimension(&self) -> usize {
        self.coordinates
    }

    fn embed(&self, text: &str, dimension: usize) -> Vec<f32> {
        let first_line = text.lines().next().unwrap_or("");
        let heading = first_line
            .starts_with('#')
            .then(|| first_line.trim_start_matches('#').trim().trim_end_matches('#').trim());
        let coordinate = self
            .by_query
            .get(text)
            .or_else(|| heading.and_then(|h| self.by_section.get(h)))
            .copied()
            .unwrap_or(0);
        let mut v = vec![0f32; dimension];
        v[coordinate] = 1.0;
        v
    }
}

/// How a stub answers.
pub struct StubOptions {
    /// The dimension of the vectors served.
    pub dimension: usize,
    /// Inputs longer than this are refused with HTTP 413, as a server does
    /// for an input longer than its model accepts.
    pub max_input_chars: usize,
    /// When set, a request without `Authorization: Bearer <key>` is refused
    /// with HTTP 401 and embeds nothing.
    pub required_key: Option<String>,
    /// The vectors served for each input.
    pub vectors: Vectors,
}

impl StubOptions {
    pub fn new(dimension: usize) -> Self {
        Self {
            dimension,
            max_input_chars: usize::MAX,
            required_key: None,
            vectors: Vectors::default(),
        }
    }
}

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
        Self::start_with(StubOptions {
            max_input_chars,
            ..StubOptions::new(dimension)
        })
    }

    /// Serve as `options` say.
    pub fn start_with(options: StubOptions) -> Self {
        if let Vectors::Oracle(oracle) = &options.vectors {
            assert!(
                options.dimension >= oracle.min_dimension(),
                "the oracle needs {} dimensions",
                oracle.min_dimension()
            );
        }
        let dimension = options.dimension;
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
                            serve(stream, &options, &auth);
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

/// The stub's [`Vectors::Noise`] embedding of `text`.
pub fn noise(text: &str, dimension: usize) -> Vec<f32> {
    let mut state: u64 = 1469598103934665603; // FNV-1a of the text seeds it
    for b in text.bytes() {
        state = (state ^ u64::from(b)).wrapping_mul(1099511628211);
    }
    let mut v: Vec<f32> = (0..dimension)
        .map(|_| {
            // xorshift64*; a zero state would stay zero.
            state = if state == 0 { 1 } else { state };
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            let x = state.wrapping_mul(0x2545F4914F6CDD1D) >> 11;
            (x as f64 / (1u64 << 53) as f64 * 2.0 - 1.0) as f32
        })
        .collect();
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        v.iter_mut().for_each(|x| *x /= norm);
    }
    v
}

/// Answer one `POST /v1/embeddings` request and close the connection.
fn serve(stream: TcpStream, options: &StubOptions, auth: &Mutex<Option<String>>) {
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    let mut content_length = 0usize;
    let mut authorization = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() || line == "\r\n" || line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap_or((&line, ""));
        let value = value.trim().to_string();
        match name.to_ascii_lowercase().as_str() {
            "content-length" => content_length = value.parse().unwrap_or(0),
            "authorization" => authorization = Some(value),
            _ => {}
        }
    }
    *auth.lock().unwrap() = authorization.clone();
    let mut body = vec![0u8; content_length];
    let _ = reader.read_exact(&mut body);
    let key_refused = options
        .required_key
        .as_ref()
        .is_some_and(|key| authorization.as_deref() != Some(format!("Bearer {key}").as_str()));
    let (status, response) = if !request_line.starts_with("POST /v1/embeddings ") {
        ("404 Not Found", serde_json::json!({ "error": "not found" }))
    } else if key_refused {
        (
            "401 Unauthorized",
            serde_json::json!({ "error": "unauthorized" }),
        )
    } else {
        let request: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        let inputs: Vec<String> = request["input"]
            .as_array()
            .map(|a| a.iter().filter_map(|t| t.as_str().map(String::from)).collect())
            .unwrap_or_default();
        if inputs.iter().any(|t| t.chars().count() > options.max_input_chars) {
            (
                "413 Payload Too Large",
                serde_json::json!({ "error": "input too long" }),
            )
        } else {
            let data: Vec<serde_json::Value> = inputs
                .iter()
                .enumerate()
                .map(|(index, text)| {
                    let dimension = options.dimension;
                    let embedding = match &options.vectors {
                        Vectors::BagOfWords => bag_of_words(text, dimension),
                        Vectors::Oracle(oracle) => oracle.embed(text, dimension),
                        Vectors::Noise => noise(text, dimension),
                        Vectors::Zero => vec![0.0; dimension],
                        Vectors::Constant => {
                            let mut v = vec![0.0; dimension];
                            v[0] = 1.0;
                            v
                        }
                    };
                    serde_json::json!({ "index": index, "embedding": embedding })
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
