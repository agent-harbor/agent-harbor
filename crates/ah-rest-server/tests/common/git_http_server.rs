// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real Git repositories served over smart HTTP for the workspace feed's
//! network tests (`workspace_feed_credentials`, `workspace_feed_egress`) and
//! the repository state fetcher's (`crates/ah-repository-fetcher/tests/credentials.rs`,
//! which includes this file by path).
//!
//! The server is a minimal HTTP/1.1 front for Git's own smart-HTTP CGI,
//! `git http-backend` (<https://git-scm.com/docs/git-http-backend>):
//! everything past the front is Git's real server. The front adds only what
//! the tests need to stage and to observe — the address it listens on, an
//! optional Basic-authentication demand for one repository (what a forge
//! demands of a private repository), an optional redirect of every request to
//! another server (what a hostile remote answers), and a record of every
//! request it saw. A real web server (nginx, Apache) would add a dependency
//! without testing anything more of the producer.
#![allow(dead_code)]

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Run the test's own `git` in `dir`, isolated from the user's (and any
/// simulated server account's) configuration.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Feed Test",
            "-c",
            "user.email=feed@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env_remove("GIT_CONFIG_COUNT")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A bare repository `<root>/<name>.git` with one commit on `main`, made
/// through a working clone in `scratch`. Answers the commit.
pub fn bare_repository(root: &Path, scratch: &Path, name: &str) -> String {
    let bare = root.join(format!("{name}.git"));
    let work = scratch.join(format!("{name}-work"));
    git(
        root,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            &bare.display().to_string(),
        ],
    );
    git(
        scratch,
        &["init", "-q", "-b", "main", &work.display().to_string()],
    );
    std::fs::write(work.join("README.md"), format!("{name}\n")).expect("write");
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", &format!("{name}: first")]);
    git(&work, &["push", "-q", &bare.display().to_string(), "main"]);
    git(&work, &["rev-parse", "HEAD"])
}

/// Push one more commit to `<root>/<name>.git` through its working clone.
pub fn push_commit(root: &Path, scratch: &Path, name: &str, file: &str) -> String {
    let work = scratch.join(format!("{name}-work"));
    std::fs::write(work.join(file), "more\n").expect("write");
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", &format!("{name}: {file}")]);
    git(
        &work,
        &[
            "push",
            "-q",
            &root.join(format!("{name}.git")).display().to_string(),
            "main",
        ],
    );
    git(&work, &["rev-parse", "HEAD"])
}

/// One request the server saw: method, path, and its `Authorization` header.
pub type SeenRequest = (String, String, Option<String>);

/// A Basic-authentication demand for the repository paths under `prefix`.
#[derive(Debug, Clone)]
pub struct BasicAuth {
    /// The guarded path prefix (`/private.git/`).
    pub prefix: String,
    /// The user name the backend sees once authenticated.
    pub user: String,
    /// The exact `Authorization` header value admitted.
    pub expected: String,
}

/// How a [`GitHttpServer`] behaves.
#[derive(Debug, Clone)]
pub struct ServerOptions {
    /// The address to listen on.
    pub ip: IpAddr,
    /// The port; 0 picks a free one.
    pub port: u16,
    /// Demand authentication for one repository.
    pub auth: Option<BasicAuth>,
    /// Demand authentication, each its own, for more repositories (a forge
    /// serving two tenants' private repositories, each with its own
    /// password).
    pub more_auth: Vec<BasicAuth>,
    /// Answer every request with `302 Found` to this base URL followed by
    /// the request's path and query, instead of serving it.
    pub redirect_to: Option<String>,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 0,
            auth: None,
            more_auth: Vec::new(),
            redirect_to: None,
        }
    }
}

/// A smart-HTTP Git server for the bare repositories under a root.
pub struct GitHttpServer {
    pub ip: IpAddr,
    pub port: u16,
    seen: Arc<Mutex<Vec<SeenRequest>>>,
    stop: Arc<AtomicBool>,
    acceptor: Option<JoinHandle<()>>,
}

impl GitHttpServer {
    /// Serve the bare repositories under `root` as `options` say; the bind
    /// error when the address or port is unavailable.
    pub fn start(root: &Path, options: ServerOptions) -> std::io::Result<Self> {
        let listener = TcpListener::bind((options.ip, options.port))?;
        let port = listener.local_addr()?.port();
        let ip = options.ip;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let root = root.to_path_buf();
        let (acceptor_seen, acceptor_stop) = (Arc::clone(&seen), Arc::clone(&stop));
        // The fixture server's threads have no test log to write to, so a
        // serving error goes to stderr, which nextest captures per test (test
        // code may print; specs/Logging-Guidelines.md).
        #[allow(clippy::disallowed_methods)]
        let acceptor = std::thread::spawn(move || {
            while !acceptor_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if acceptor_stop.load(Ordering::SeqCst) {
                            return;
                        }
                        let (root, seen, options) =
                            (root.clone(), Arc::clone(&acceptor_seen), options.clone());
                        std::thread::spawn(move || {
                            if let Err(error) = serve(stream, &root, &seen, &options) {
                                eprintln!("git http server: {error}");
                            }
                        });
                    }
                    Err(error) => {
                        eprintln!("git http server: accept: {error}");
                        return;
                    }
                }
            }
        });
        Ok(Self {
            ip,
            port,
            seen,
            stop,
            acceptor: Some(acceptor),
        })
    }

    /// The URL of `<name>.git` on this server, by its address.
    pub fn url(&self, name: &str) -> String {
        format!("http://{}/{name}.git", self.authority())
    }

    /// `<ip>:<port>`, an IPv6 address bracketed.
    pub fn authority(&self) -> String {
        match self.ip {
            IpAddr::V4(v4) => format!("{v4}:{}", self.port),
            IpAddr::V6(v6) => format!("[{v6}]:{}", self.port),
        }
    }

    /// The requests seen so far, and forget them.
    pub fn take_requests(&self) -> Vec<SeenRequest> {
        std::mem::take(&mut *self.seen.lock().expect("seen"))
    }
}

impl Drop for GitHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the blocking `accept` so the acceptor sees the flag.
        let _ = TcpStream::connect((self.ip, self.port));
        if let Some(acceptor) = self.acceptor.take() {
            let _ = acceptor.join();
        }
    }
}

/// Serve one HTTP/1.1 request on `stream` (the response closes it).
fn serve(
    stream: TcpStream,
    root: &Path,
    seen: &Mutex<Vec<SeenRequest>>,
    options: &ServerOptions,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    // The wake-up connection of `Drop` sends nothing.
    if method.is_empty() {
        return Ok(());
    }
    let body = read_body(&mut reader, &headers)?;
    let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
    seen.lock().expect("seen").push((
        method.clone(),
        path.to_string(),
        headers.get("authorization").cloned(),
    ));

    let mut stream = stream;
    if let Some(base) = &options.redirect_to {
        write!(
            stream,
            "HTTP/1.1 302 Found\r\nLocation: {base}{target}\r\nContent-Length: 0\r\n\
             Connection: close\r\n\r\n"
        )?;
        return stream.flush();
    }
    let guarded = options
        .auth
        .iter()
        .chain(&options.more_auth)
        .find(|auth| path.starts_with(&auth.prefix));
    if guarded.is_some_and(|auth| headers.get("authorization") != Some(&auth.expected)) {
        let message = b"authentication required\n";
        write!(
            stream,
            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"feed\"\r\n\
             Content-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            message.len()
        )?;
        stream.write_all(message)?;
        return stream.flush();
    }

    // Git's smart-HTTP CGI, with the CGI/1.1 variables it reads
    // (https://git-scm.com/docs/git-http-backend, RFC 3875).
    let mut backend = Command::new("git");
    backend
        .arg("http-backend")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", root)
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REQUEST_METHOD", &method)
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env("REMOTE_ADDR", "127.0.0.1")
        .env("CONTENT_LENGTH", body.len().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(auth) = guarded {
        backend.env("REMOTE_USER", &auth.user);
    }
    for (header, variable) in [
        ("content-type", "CONTENT_TYPE"),
        ("content-encoding", "HTTP_CONTENT_ENCODING"),
        ("git-protocol", "GIT_PROTOCOL"),
    ] {
        if let Some(value) = headers.get(header) {
            backend.env(variable, value);
        }
    }
    let mut child = backend.spawn()?;
    let mut stdin = child.stdin.take().expect("stdin");
    let writer = std::thread::spawn(move || stdin.write_all(&body));
    let output = child.reliable_wait_with_output()?;
    writer.join().expect("stdin writer")?;

    // CGI output: header lines, a blank line, the body; `Status:` sets the
    // response status.
    let raw = output.stdout;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|at| (at, 4))
        .or_else(|| raw.windows(2).position(|w| w == b"\n\n").map(|at| (at, 2)));
    let (head, payload) = match split {
        Some((at, len)) => (
            String::from_utf8_lossy(&raw[..at]).into_owned(),
            &raw[at + len..],
        ),
        None => (String::new(), &raw[..]),
    };
    let mut status = "200 OK".to_string();
    let mut response_headers = String::new();
    for line in head.lines() {
        let line = line.trim_end();
        if let Some(value) = line.strip_prefix("Status:") {
            status = value.trim().to_string();
        } else if !line.is_empty() {
            response_headers.push_str(line);
            response_headers.push_str("\r\n");
        }
    }
    write!(
        stream,
        "HTTP/1.1 {status}\r\n{response_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    )?;
    stream.write_all(payload)?;
    stream.flush()
}

/// A request body: `Content-Length` bytes, or a chunked body decoded
/// (RFC 9112 §7.1).
fn read_body(
    reader: &mut BufReader<TcpStream>,
    headers: &BTreeMap<String, String>,
) -> std::io::Result<Vec<u8>> {
    let mut body = Vec::new();
    if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.eq_ignore_ascii_case("chunked"))
    {
        loop {
            let mut size = String::new();
            reader.read_line(&mut size)?;
            let size = usize::from_str_radix(size.trim().split(';').next().unwrap_or("0"), 16)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            if size == 0 {
                // Trailers, up to the blank line.
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line)? == 0 || line.trim_end().is_empty() {
                        break;
                    }
                }
                return Ok(body);
            }
            let start = body.len();
            body.resize(start + size, 0);
            reader.read_exact(&mut body[start..])?;
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf)?;
        }
    }
    if let Some(length) = headers.get("content-length") {
        let length: usize = length
            .parse()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        body.resize(length, 0);
        reader.read_exact(&mut body)?;
    }
    Ok(body)
}

/// The absolute path of the `git` this process would run.
pub fn real_git() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git on PATH")
}
