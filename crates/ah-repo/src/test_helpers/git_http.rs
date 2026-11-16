// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A credentialed Git smart-HTTP remote for tests: `git http-backend` (Git's
//! own CGI server, <https://git-scm.com/docs/git-http-backend>) behind a
//! minimal HTTP/1.1 front that demands Basic authentication
//! (<https://www.rfc-editor.org/rfc/rfc7617>).
//!
//! A front is needed because no HTTP server ships in the development
//! environment, and Git sends a credential only to an HTTP(S) remote that
//! asks for one. It serves exactly the CGI and nothing else, one request per
//! connection (`Connection: close`), and counts per repository how many
//! requests arrived with the expected credential and how many were refused,
//! so a test can show which repositories were fetched and with what.

use ah_process_output::{ReliableOutput as _, ReliableWaitWithOutput as _};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// What the remote saw.
#[derive(Default)]
pub struct HttpStats {
    /// Requests refused for a missing or wrong credential.
    pub unauthorized: AtomicUsize,
    /// Requests served with the expected credential.
    pub authorized: AtomicUsize,
    /// Per repository (`<name>` of `/<name>.git/...`): `(authorized,
    /// unauthorized)` request counts.
    per_repository: Mutex<BTreeMap<String, (usize, usize)>>,
}

impl HttpStats {
    /// `(authorized, unauthorized)` requests for repository `name`.
    pub fn for_repository(&self, name: &str) -> (usize, usize) {
        self.per_repository
            .lock()
            .map(|counts| counts.get(name).copied().unwrap_or_default())
            .unwrap_or_default()
    }

    /// Every repository that received at least one request.
    pub fn requested_repositories(&self) -> Vec<String> {
        self.per_repository
            .lock()
            .map(|counts| counts.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn count(&self, target: &str, authorized: bool) {
        let name = target
            .trim_start_matches('/')
            .split_once(".git")
            .map_or(target, |(name, _)| name)
            .to_string();
        if let Ok(mut counts) = self.per_repository.lock() {
            let entry = counts.entry(name).or_default();
            if authorized {
                entry.0 += 1;
            } else {
                entry.1 += 1;
            }
        }
        if authorized {
            self.authorized.fetch_add(1, Ordering::SeqCst);
        } else {
            self.unauthorized.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// The running remote. It serves until the test process exits.
pub struct GitHttpServer {
    /// The port on 127.0.0.1.
    pub port: u16,
    /// What it saw.
    pub stats: Arc<HttpStats>,
}

impl GitHttpServer {
    /// Serve the bare repositories below `root` (`<root>/<name>.git`),
    /// accepting only `user:secret`.
    pub fn start(root: &Path, user: &str, secret: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the Git HTTP remote");
        let port = listener.local_addr().expect("address").port();
        let stats = Arc::new(HttpStats::default());
        let expected = format!(
            "Basic {}",
            base64_encode(format!("{user}:{secret}").as_bytes())
        );
        let exec_path = Command::new("git").arg("--exec-path").reliable_output().expect("git");
        assert!(exec_path.status.success(), "git --exec-path");
        let backend = PathBuf::from(String::from_utf8_lossy(&exec_path.stdout).trim())
            .join("git-http-backend");
        let root = root.to_path_buf();
        let user = user.to_string();
        let counters = Arc::clone(&stats);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (root, backend, expected, user, counters) = (
                    root.clone(),
                    backend.clone(),
                    expected.clone(),
                    user.clone(),
                    Arc::clone(&counters),
                );
                std::thread::spawn(move || {
                    let _ = serve_one(stream, &root, &backend, &expected, &user, &counters);
                });
            }
        });
        Self { port, stats }
    }

    /// The URL of repository `name`.
    pub fn url(&self, name: &str) -> String {
        format!("http://127.0.0.1:{}/{name}.git", self.port)
    }
}

/// RFC 4648 base64 (standard alphabet, padded).
pub fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> shift) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// One HTTP/1.1 request (`Connection: close`) → `git http-backend`.
fn serve_one(
    stream: TcpStream,
    root: &Path,
    backend: &Path,
    expected_auth: &str,
    user: &str,
    stats: &HttpStats,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let mut body = Vec::new();
    if let Some(length) = headers.get("content-length").and_then(|v| v.parse::<usize>().ok()) {
        body.resize(length, 0);
        reader.read_exact(&mut body)?;
    } else if headers.get("transfer-encoding").is_some_and(|v| v.contains("chunked")) {
        loop {
            let mut size_line = String::new();
            reader.read_line(&mut size_line)?;
            let size = usize::from_str_radix(size_line.trim().split(';').next().unwrap_or("0"), 16)
                .unwrap_or(0);
            let mut chunk = vec![0; size + 2];
            reader.read_exact(&mut chunk)?;
            if size == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..size]);
        }
    }
    let mut stream = stream;
    let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
    if headers.get("authorization").map(String::as_str) != Some(expected_auth) {
        stats.count(path, false);
        stream.write_all(
            b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"ah-test\"\r\n\
              Content-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
        return Ok(());
    }
    stats.count(path, true);
    let mut cgi = Command::new(backend);
    cgi.env_clear()
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REQUEST_METHOD", &method)
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env("REMOTE_USER", user)
        .env("REMOTE_ADDR", "127.0.0.1")
        .env("CONTENT_LENGTH", body.len().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(value) = headers.get("content-type") {
        cgi.env("CONTENT_TYPE", value);
    }
    if let Some(value) = headers.get("content-encoding") {
        cgi.env("HTTP_CONTENT_ENCODING", value);
    }
    if let Some(value) = headers.get("git-protocol") {
        cgi.env("GIT_PROTOCOL", value);
    }
    let mut child = cgi.spawn()?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    std::thread::spawn(move || {
        let _ = stdin.write_all(&body);
    });
    let output = child.reliable_wait_with_output()?;
    let text = output.stdout;
    let split = text
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| (i, 4))
        .or_else(|| text.windows(2).position(|w| w == b"\n\n").map(|i| (i, 2)));
    let (head, payload) = match split {
        Some((index, sep)) => (&text[..index], &text[index + sep..]),
        None => (&text[..0], &text[..]),
    };
    let mut status = "200 OK".to_string();
    let mut response_headers = String::new();
    for line in String::from_utf8_lossy(head).lines() {
        let line = line.trim_end();
        if let Some(value) = line.strip_prefix("Status:") {
            status = value.trim().to_string();
        } else if !line.is_empty() {
            response_headers.push_str(line);
            response_headers.push_str("\r\n");
        }
    }
    stream.write_all(
        format!(
            "HTTP/1.1 {status}\r\n{response_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len()
        )
        .as_bytes(),
    )?;
    stream.write_all(payload)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        // RFC 4648 §10.
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(input.as_bytes()), expected);
        }
    }

    #[test]
    fn requests_are_counted_per_repository() {
        let stats = HttpStats::default();
        stats.count("/secret.git/info/refs", false);
        stats.count("/secret.git/git-upload-pack", true);
        stats.count("/other.git/info/refs", false);
        assert_eq!(stats.for_repository("secret"), (1, 1));
        assert_eq!(stats.for_repository("other"), (0, 1));
        assert_eq!(stats.for_repository("missing"), (0, 0));
        assert_eq!(stats.requested_repositories(), vec!["other", "secret"]);
    }
}
