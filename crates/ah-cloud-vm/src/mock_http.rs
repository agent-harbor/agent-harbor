// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tiny in-process HTTP mock server.
//!
//! Used by each adapter's integration tests to simulate the cloud's
//! REST surface without dragging in `wiremock` (which would mean
//! another runtime dep that CI can't easily install).
//!
//! Each adapter's tests register a per-route handler closure; the
//! server runs on a random local port and routes requests to the
//! closure that matches `(method, path-prefix)`. Responses are JSON.
//!
//! This is intentionally minimal — only enough surface to drive the
//! eight cloud adapters' happy-path and error-path tests. It is NOT a
//! general-purpose mock server.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

/// HTTP method as accepted by the mock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    /// `GET`.
    Get,
    /// `POST`.
    Post,
    /// `PUT`.
    Put,
    /// `DELETE`.
    Delete,
    /// `PATCH`.
    Patch,
    /// Any method.
    Any,
}

impl Method {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "GET" => Some(Self::Get),
            "POST" => Some(Self::Post),
            "PUT" => Some(Self::Put),
            "DELETE" => Some(Self::Delete),
            "PATCH" => Some(Self::Patch),
            _ => None,
        }
    }
}

/// A captured request the mock saw.
#[derive(Debug, Clone)]
pub struct CapturedRequest {
    /// HTTP method.
    pub method: Method,
    /// Full URI path including query string.
    pub uri: String,
    /// Headers (lowercased key).
    pub headers: HashMap<String, String>,
    /// Raw body bytes.
    pub body: Vec<u8>,
}

/// A pre-canned response.
#[derive(Debug, Clone)]
pub struct CannedResponse {
    /// HTTP status code.
    pub status: u16,
    /// Response body.
    pub body: String,
    /// Content-Type header.
    pub content_type: &'static str,
}

impl CannedResponse {
    /// Build a 200 OK JSON response from a serializable value.
    pub fn ok_json(v: impl serde::Serialize) -> Self {
        Self {
            status: 200,
            body: serde_json::to_string(&v).unwrap_or_else(|_| "{}".to_string()),
            content_type: "application/json",
        }
    }

    /// Build a 200 OK XML response.
    pub fn ok_xml(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            body: body.into(),
            content_type: "application/xml",
        }
    }

    /// Build an error JSON response.
    pub fn err(status: u16, msg: impl Into<String>) -> Self {
        Self {
            status,
            body: serde_json::json!({ "error": msg.into() }).to_string(),
            content_type: "application/json",
        }
    }
}

/// Closure type for dynamic route handlers.
pub type Handler = Arc<dyn Fn(&CapturedRequest) -> CannedResponse + Send + Sync>;

/// A running mock server.
pub struct MockServer {
    /// Base URL (`http://127.0.0.1:<port>`).
    pub base_url: String,
    /// Captured requests in arrival order.
    pub requests: Arc<Mutex<Vec<CapturedRequest>>>,
    routes: Arc<Mutex<Vec<Route>>>,
    shutdown: Arc<Mutex<bool>>,
    handle: Option<JoinHandle<()>>,
}

struct Route {
    method: Method,
    path_prefix: String,
    handler: Handler,
}

impl MockServer {
    /// Start the server bound to a random ephemeral port.
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let port = listener.local_addr().expect("local addr").port();
        let base_url = format!("http://127.0.0.1:{port}");
        let requests: Arc<Mutex<Vec<CapturedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let routes: Arc<Mutex<Vec<Route>>> = Arc::new(Mutex::new(Vec::new()));
        let shutdown: Arc<Mutex<bool>> = Arc::new(Mutex::new(false));

        let requests_clone = requests.clone();
        let routes_clone = routes.clone();
        let shutdown_clone = shutdown.clone();
        listener.set_nonblocking(true).expect("nonblocking");

        let handle = thread::spawn(move || {
            loop {
                if *shutdown_clone.lock().unwrap() {
                    break;
                }
                match listener.accept() {
                    Ok((stream, _)) => {
                        let reqs = requests_clone.clone();
                        let rts = routes_clone.clone();
                        thread::spawn(move || {
                            let _ = handle_conn(stream, reqs, rts);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            base_url,
            requests,
            routes,
            shutdown,
            handle: Some(handle),
        }
    }

    /// Register a route. Matches the FIRST route whose
    /// `(method, path_prefix)` matches the request.
    pub fn route<F>(&self, method: Method, path_prefix: impl Into<String>, handler: F)
    where
        F: Fn(&CapturedRequest) -> CannedResponse + Send + Sync + 'static,
    {
        self.routes.lock().unwrap().push(Route {
            method,
            path_prefix: path_prefix.into(),
            handler: Arc::new(handler),
        });
    }

    /// Snapshot of all captured requests.
    pub fn captured(&self) -> Vec<CapturedRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        *self.shutdown.lock().unwrap() = true;
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_conn(
    mut stream: TcpStream,
    requests: Arc<Mutex<Vec<CapturedRequest>>>,
    routes: Arc<Mutex<Vec<Route>>>,
) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let parts: Vec<&str> = request_line.trim().split_whitespace().collect();
    if parts.len() < 2 {
        return Ok(());
    }
    let method = Method::parse(parts[0]).unwrap_or(Method::Any);
    let uri = parts[1].to_string();

    let mut headers: HashMap<String, String> = HashMap::new();
    loop {
        let mut line = String::new();
        let bytes = reader.read_line(&mut line)?;
        if bytes == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_length: usize =
        headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body)?;
    }

    let req = CapturedRequest {
        method,
        uri: uri.clone(),
        headers,
        body,
    };
    requests.lock().unwrap().push(req.clone());

    let response = {
        let routes_guard = routes.lock().unwrap();
        let matched = routes_guard.iter().find(|r| {
            (r.method == Method::Any || r.method == method) && uri.starts_with(&r.path_prefix)
        });
        match matched {
            Some(r) => (r.handler)(&req),
            None => CannedResponse::err(404, format!("no route for {uri}")),
        }
    };

    let status_text = status_text(response.status);
    let response_bytes = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        response.status,
        status_text,
        response.content_type,
        response.body.len(),
        response.body,
    );
    stream.write_all(response_bytes.as_bytes())?;
    stream.flush()?;
    Ok(())
}

fn status_text(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Unknown",
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_routes_and_captures() {
        let server = MockServer::start();
        server.route(Method::Get, "/api/hello", |_req| {
            CannedResponse::ok_json(serde_json::json!({"msg": "world"}))
        });

        let client = reqwest::blocking::Client::new();
        let r = client.get(format!("{}/api/hello", server.base_url)).send().unwrap();
        assert_eq!(r.status(), 200);
        let body: serde_json::Value = r.json().unwrap();
        assert_eq!(body["msg"], "world");

        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].uri, "/api/hello");
        assert_eq!(captured[0].method, Method::Get);
    }

    #[test]
    fn server_returns_404_for_unknown_route() {
        let server = MockServer::start();
        let client = reqwest::blocking::Client::new();
        let r = client.get(format!("{}/nowhere", server.base_url)).send().unwrap();
        assert_eq!(r.status(), 404);
    }

    #[test]
    fn server_captures_post_body() {
        let server = MockServer::start();
        server.route(Method::Post, "/create", |req| {
            CannedResponse::ok_json(serde_json::json!({"got": req.body.len()}))
        });

        let client = reqwest::blocking::Client::new();
        let r = client
            .post(format!("{}/create", server.base_url))
            .body("hello world")
            .send()
            .unwrap();
        assert_eq!(r.status(), 200);

        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].body, b"hello world");
    }
}
