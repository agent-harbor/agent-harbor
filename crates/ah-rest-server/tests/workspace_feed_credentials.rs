// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The workspace feed's multi-tenant sweep fetches without the server's own
//! Git credentials (`specs/Coordinator-Agent.md` § "What it is fed";
//! `specs/Hosted-Tenant-Isolation.md` § "The server's own credentials";
//! regression for the issue "The multi-tenant feed sweep fetches tenant URLs
//! with the server's own Git credentials").
//!
//! Real Git end to end: bare repositories served over HTTP by Git's own
//! smart-HTTP CGI (`git http-backend`), behind a small HTTP server in this
//! file that demands Basic authentication for the private repository and
//! none for the public one. The "server account" is this test process: its
//! `HOME` holds a `.gitconfig` with the `store` credential helper, a
//! `.git-credentials` and a `.netrc` for that server, and its environment
//! carries `GIT_ASKPASS`/`SSH_ASKPASS` programs that answer the password, an
//! `http.extraHeader` with the credential (`GIT_CONFIG_COUNT`), and an
//! `SSH_AUTH_SOCK`. Each of those alone lets an inheriting Git read the
//! private repository, which the single-tenant control proves.
//!
//! The tests change the process environment, so they run `#[serial]` and are
//! alone in this test binary: no other test can observe the change.
//!
//! # Mocks
//!
//! The HTTP server is a minimal HTTP/1.1 front for the real
//! `git http-backend` (the CGI Git ships for exactly this,
//! <https://git-scm.com/docs/git-http-backend>): the authentication it
//! demands is what a forge demands, and everything past it is Git's own
//! server. A real web server (nginx, Apache) would add a dependency without
//! testing anything more of the producer. In the environment test, `git` is
//! a shell wrapper that records each process's environment and arguments and
//! then execs the real Git — the only way to observe the environment of the
//! processes the producer spawns.
//!
//! Unix only: the fixtures are shell scripts (the askpass program, the Git
//! wrapper), and the multi-tenant server this guards runs on Linux.
#![cfg(unix)]
// The fixture HTTP server reports its own I/O errors on stderr, which
// `specs/Logging-Guidelines.md` permits in tests; the workspace lint against
// `eprintln!` targets production code.
#![allow(clippy::disallowed_methods)]

#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use ah_local_db::{Database, PoolConfig, WorkspaceFeedStore};
use ah_rest_server::workspace_feed::{
    ANONYMOUS_GIT_PASSED_VARIABLES, ANONYMOUS_GIT_SSH_COMMAND, CommitProducer, RepositoryUrlPolicy,
    TrackedRepository,
};
use base64::Engine as _;
use failure_log::FailureLog;
use serial_test::serial;

const ORG: &str = "00000000-0000-0000-0000-000000000000";
const USER: &str = "feed-server";
const PASSWORD: &str = "server-only-secret";

fn basic_credential() -> String {
    base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{PASSWORD}"))
}

fn workspace_uid() -> String {
    format!(
        "ws_{}",
        uuid::Uuid::new_v4().simple().to_string().to_uppercase()
    )
}

/// Run the test's own `git` in `dir`, isolated from the user's (and the
/// simulated server account's) configuration.
fn git(dir: &Path, args: &[&str]) -> String {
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
        .output()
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
fn bare_repository(root: &Path, scratch: &Path, name: &str) -> String {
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
fn push_commit(root: &Path, scratch: &Path, name: &str, file: &str) -> String {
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

// ---------------------------------------------------------------------------
// A smart-HTTP Git server demanding Basic authentication for `private.git`
// ---------------------------------------------------------------------------

/// What the HTTP server saw.
#[derive(Debug, Default)]
struct Seen {
    /// Every request: method, path, and its `Authorization` header if any.
    requests: Vec<(String, String, Option<String>)>,
}

struct GitHttpServer {
    port: u16,
    seen: Arc<Mutex<Seen>>,
    stop: Arc<AtomicBool>,
    acceptor: Option<JoinHandle<()>>,
}

impl GitHttpServer {
    /// Serve the bare repositories under `root`. A request for a path under
    /// `/private.git/` needs `Authorization: Basic` with [`USER`] and
    /// [`PASSWORD`]; anything else is served to anyone.
    fn start(root: &Path) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let seen = Arc::new(Mutex::new(Seen::default()));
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
                        let (root, seen) = (root.clone(), Arc::clone(&acceptor_seen));
                        std::thread::spawn(move || {
                            if let Err(error) = serve(stream, &root, &seen) {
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
        Self {
            port,
            seen,
            stop,
            acceptor: Some(acceptor),
        }
    }

    fn url(&self, name: &str) -> String {
        format!("http://127.0.0.1:{}/{name}.git", self.port)
    }

    /// The requests seen so far, and forget them.
    fn take_requests(&self) -> Vec<(String, String, Option<String>)> {
        std::mem::take(&mut self.seen.lock().expect("seen").requests)
    }
}

impl Drop for GitHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the blocking `accept` so the acceptor sees the flag.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(acceptor) = self.acceptor.take() {
            let _ = acceptor.join();
        }
    }
}

/// Serve one HTTP/1.1 request on `stream` (the response closes it).
fn serve(stream: TcpStream, root: &Path, seen: &Mutex<Seen>) -> std::io::Result<()> {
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
    let body = read_body(&mut reader, &headers)?;
    let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
    seen.lock().expect("seen").requests.push((
        method.clone(),
        path.to_string(),
        headers.get("authorization").cloned(),
    ));

    let mut stream = stream;
    let expected = format!("Basic {}", basic_credential());
    if path.starts_with("/private.git/") && headers.get("authorization") != Some(&expected) {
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
    if path.starts_with("/private.git/") {
        backend.env("REMOTE_USER", USER);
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
    let output = child.wait_with_output()?;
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

// ---------------------------------------------------------------------------
// The simulated server account's ambient credentials
// ---------------------------------------------------------------------------

/// The variables [`AmbientCredentials`] sets, restored when it drops.
const AMBIENT_VARIABLES: &[&str] = &[
    "HOME",
    "XDG_CONFIG_HOME",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_KEY_0",
    "GIT_CONFIG_VALUE_0",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "SSH_AUTH_SOCK",
];

/// The server account's Git credentials for the test server at `port`, in
/// every form an inheriting Git would use, installed in this process's
/// environment (see the module documentation) until dropped.
struct AmbientCredentials {
    home: tempfile::TempDir,
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl AmbientCredentials {
    fn install(port: u16) -> Self {
        let home = tempfile::tempdir().expect("server home");
        let h = home.path();
        // The `store` helper reads `~/.git-credentials`
        // (https://git-scm.com/docs/git-credential-store).
        std::fs::write(h.join(".gitconfig"), "[credential]\n\thelper = store\n")
            .expect("gitconfig");
        std::fs::write(
            h.join(".git-credentials"),
            format!("http://{USER}:{PASSWORD}@127.0.0.1:{port}\n"),
        )
        .expect("git-credentials");
        std::fs::write(
            h.join(".netrc"),
            format!("machine 127.0.0.1 login {USER} password {PASSWORD}\n"),
        )
        .expect("netrc");
        std::fs::create_dir_all(h.join(".config/git")).expect("xdg");
        std::fs::write(
            h.join(".config/git/config"),
            "[credential]\n\thelper = store\n",
        )
        .expect("xdg config");
        // An askpass program answers the user name and the password.
        let askpass = h.join("askpass.sh");
        std::fs::write(
            &askpass,
            format!(
                "#!/bin/sh\ncase \"$1\" in *sername*) echo {USER} ;; *) echo {PASSWORD} ;; \
                 esac\n"
            ),
        )
        .expect("askpass");
        make_executable(&askpass);

        let saved = AMBIENT_VARIABLES.iter().map(|name| (*name, std::env::var_os(name))).collect();
        let header = format!("Authorization: Basic {}", basic_credential());
        let set: [(&str, std::ffi::OsString); 10] = [
            ("HOME", h.into()),
            ("XDG_CONFIG_HOME", h.join(".config").into()),
            ("GIT_CONFIG_GLOBAL", h.join(".gitconfig").into()),
            // The host's system configuration is not the simulated account's.
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("GIT_CONFIG_COUNT", "1".into()),
            ("GIT_CONFIG_KEY_0", "http.extraHeader".into()),
            ("GIT_CONFIG_VALUE_0", header.into()),
            ("GIT_ASKPASS", askpass.clone().into()),
            ("SSH_ASKPASS", askpass.into()),
            ("SSH_AUTH_SOCK", h.join("agent.sock").into()),
        ];
        for (name, value) in set {
            // The tests of this binary are `#[serial]`: no other thread reads
            // the environment while it changes.
            std::env::set_var(name, value);
        }
        Self { home, saved }
    }

    fn home(&self) -> &Path {
        self.home.path()
    }
}

impl Drop for AmbientCredentials {
    fn drop(&mut self) {
        for (name, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn tracked(workspace: &str, repository: &str, url: String) -> TrackedRepository {
    TrackedRepository {
        org_id: ORG.to_string(),
        workspace_uid: workspace.to_string(),
        repository: repository.to_string(),
        url,
        branches: vec!["main".to_string()],
    }
}

async fn open_db(dir: &Path) -> Arc<Database> {
    Arc::new(
        Database::open_sqlite_path(&dir.join("feed.sqlite"), &PoolConfig::default())
            .await
            .expect("open SQLite"),
    )
}

/// The absolute path of the `git` this process would run.
fn real_git() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git on PATH")
}

/// A multi-tenant sweep reaches a public repository but not a private one
/// the server account holds credentials for: the private one is reported
/// unreachable with Git's reason, nothing is recorded for it, and no request
/// carried a credential. A single-tenant sweep of the same private
/// repository, with the same ambient credentials, fetches it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn a_multi_tenant_sweep_does_not_lend_the_servers_credentials() {
    let mut log = FailureLog::new("workspace-feed", "multi_tenant_credentials");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("served");
    let scratch = dir.path().join("scratch");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::create_dir_all(&scratch).expect("scratch");
    let private_tip = bare_repository(&root, &scratch, "private");
    let public_tip = bare_repository(&root, &scratch, "public");
    let server = GitHttpServer::start(&root);
    let ambient = AmbientCredentials::install(server.port);
    log.record(format_args!("server home {}", ambient.home().display()));

    let db = open_db(dir.path()).await;
    let store = WorkspaceFeedStore::new(db.pool());
    let workspace = workspace_uid();
    let private = tracked(&workspace, "private", server.url("private"));
    let public = tracked(&workspace, "public", server.url("public"));

    let hosted_cache = tempfile::tempdir().expect("cache");
    let hosted = CommitProducer::new(db.clone(), hosted_cache.path())
        .with_url_policy(RepositoryUrlPolicy::NetworkOnly);
    let reports = hosted.sweep(&[private.clone(), public.clone()]).await;
    let requests = server.take_requests();
    log.record(format_args!(
        "multi-tenant: {reports:#?}\nrequests: {requests:#?}"
    ));

    let error = reports[0].outcome.as_ref().expect_err("the private repository is unreachable");
    let message = format!("{error:#}");
    assert!(
        message.contains("repository private is unreachable")
            && message.contains("fetches without credentials"),
        "{message}"
    );
    // Git's own reason: it wanted a credential and had no way to get one.
    assert!(
        message.contains("could not read Username") || message.contains("Authentication failed"),
        "{message}"
    );
    assert!(
        !store.is_baselined(ORG, &workspace, "private").await.unwrap(),
        "nothing is recorded for the private repository"
    );
    assert!(
        requests.iter().all(|(_, _, authorization)| authorization.is_none()),
        "a multi-tenant request carried a credential: {requests:?}"
    );
    assert!(
        requests.iter().any(|(_, path, _)| path.starts_with("/private.git/")),
        "the multi-tenant sweep did try the private repository: {requests:?}"
    );
    // Control: anonymous fetching works, over the same server.
    assert!(
        reports[1].outcome.as_ref().is_ok_and(|sweep| sweep.baselined),
        "the public repository is swept: {:?}",
        reports[1].outcome
    );
    let tips = store.ref_tips(ORG, &workspace, "public").await.unwrap();
    assert_eq!(tips.get("main"), Some(&public_tip));
    // The isolated homes were removed with the sweep.
    let leftovers: Vec<_> = std::fs::read_dir(hosted_cache.path())
        .expect("cache dir")
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(".anonymous-git-home-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // Control: the single-tenant sweep fetches the same private repository
    // with the server account's credentials.
    let local_cache = tempfile::tempdir().expect("cache");
    let local = CommitProducer::new(db.clone(), local_cache.path());
    let reports = local.sweep(std::slice::from_ref(&private)).await;
    let requests = server.take_requests();
    log.record(format_args!(
        "single-tenant: {reports:#?}\nrequests: {requests:#?}"
    ));
    assert!(
        reports[0].outcome.as_ref().is_ok_and(|sweep| sweep.baselined),
        "the single-tenant sweep fetches the private repository: {:?}",
        reports[0].outcome
    );
    let tips = store.ref_tips(ORG, &workspace, "private").await.unwrap();
    assert_eq!(tips.get("main"), Some(&private_tip));
    assert!(
        requests.iter().any(|(_, _, authorization)| authorization.is_some()),
        "the single-tenant sweep authenticated: {requests:?}"
    );
    drop(ambient);
}

/// One recorded Git process: its arguments and environment.
#[derive(Debug)]
struct GitProcess {
    args: Vec<String>,
    env: BTreeMap<String, String>,
}

/// The Git processes the wrapper recorded under `dir`.
fn recorded_processes(dir: &Path) -> Vec<GitProcess> {
    let split = |bytes: Vec<u8>| -> Vec<String> {
        bytes
            .split(|b| *b == 0)
            .filter(|field| !field.is_empty())
            .map(|field| String::from_utf8_lossy(field).into_owned())
            .collect()
    };
    let mut processes = Vec::new();
    for entry in std::fs::read_dir(dir).expect("record dir").filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_prefix("args.") else {
            continue;
        };
        let args = split(std::fs::read(entry.path()).expect("args"));
        let env = split(std::fs::read(dir.join(format!("env.{id}"))).expect("env"))
            .into_iter()
            .filter_map(|pair| pair.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
            .collect();
        processes.push(GitProcess { args, env });
    }
    processes
}

/// Every Git process of a multi-tenant sweep — the cache's `init`,
/// `ls-remote`, `fetch`, and the local reads of a later sweep that records a
/// push — runs with none of the server account's ambient credential
/// variables, in an isolated home, with no global or system configuration,
/// the credential helper reset and the anonymous SSH command. A
/// single-tenant sweep through the same wrapper inherits the variables (the
/// control that shows the wrapper would see them).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn a_multi_tenant_sweeps_git_processes_carry_no_ambient_credentials() {
    let mut log = FailureLog::new("workspace-feed", "multi_tenant_git_environment");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("served");
    let scratch = dir.path().join("scratch");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::create_dir_all(&scratch).expect("scratch");
    bare_repository(&root, &scratch, "public");
    let server = GitHttpServer::start(&root);
    let ambient = AmbientCredentials::install(server.port);

    // The wrapper records each process's arguments and environment, then
    // runs the real Git.
    let make_wrapper = |name: &str| -> (PathBuf, PathBuf) {
        let records = dir.path().join(format!("{name}-records"));
        std::fs::create_dir_all(&records).expect("records");
        let wrapper = dir.path().join(format!("{name}-git"));
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nprintf '%s\\0' \"$@\" > '{records}/args.'$$\n\
                 env -0 > '{records}/env.'$$\nexec '{git}' \"$@\"\n",
                records = records.display(),
                git = real_git().display(),
            ),
        )
        .expect("wrapper");
        make_executable(&wrapper);
        (wrapper, records)
    };

    let db = open_db(dir.path()).await;
    let workspace = workspace_uid();
    let public = tracked(&workspace, "public", server.url("public"));
    let (wrapper, records) = make_wrapper("hosted");
    let cache = tempfile::tempdir().expect("cache");
    let hosted = CommitProducer::new(db.clone(), cache.path())
        .with_url_policy(RepositoryUrlPolicy::NetworkOnly)
        .with_git_program(&wrapper);
    let first = hosted.sweep(std::slice::from_ref(&public)).await;
    assert!(
        first[0].outcome.as_ref().is_ok_and(|s| s.baselined),
        "{first:?}"
    );
    let pushed = push_commit(&root, &scratch, "public", "docs.md");
    let second = hosted.sweep(std::slice::from_ref(&public)).await;
    log.record(format_args!(
        "sweeps: {first:?} {second:?} (pushed {pushed})"
    ));
    assert!(
        second[0].outcome.as_ref().is_ok_and(|s| s.ref_updates == 1),
        "{second:?}"
    );

    let processes = recorded_processes(&records);
    for process in &processes {
        log.record(format_args!("git {:?}", process.args));
    }
    let subcommands: Vec<&str> = processes
        .iter()
        .filter_map(|p| {
            p.args.iter().map(String::as_str).find(|a| {
                [
                    "init",
                    "ls-remote",
                    "fetch",
                    "rev-parse",
                    "check-ref-format",
                    "log",
                    "diff-tree",
                ]
                .contains(a)
            })
        })
        .collect();
    for expected in [
        "init",
        "ls-remote",
        "fetch",
        "rev-parse",
        "check-ref-format",
        "log",
        "diff-tree",
    ] {
        assert!(
            subcommands.contains(&expected),
            "no {expected} recorded: {subcommands:?}"
        );
    }
    let server_home = ambient.home().display().to_string();
    // Variables the wrapper's own shell may add (`PWD`, `SHLVL`, `_`, `OLDPWD`).
    let shell_added = ["PWD", "OLDPWD", "SHLVL", "_"];
    let set_by_producer = [
        "HOME",
        "XDG_CONFIG_HOME",
        "GIT_CONFIG_NOSYSTEM",
        "GIT_CONFIG_GLOBAL",
        "GIT_SSH_COMMAND",
        "GIT_SSH_VARIANT",
        "SSH_ASKPASS_REQUIRE",
        "KRB5CCNAME",
        "GIT_TERMINAL_PROMPT",
        "GIT_ALLOW_PROTOCOL",
    ];
    for process in &processes {
        let env = &process.env;
        for name in [
            "SSH_AUTH_SOCK",
            "GIT_ASKPASS",
            "SSH_ASKPASS",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_0",
        ] {
            assert!(!env.contains_key(name), "{name} reached {:?}", process.args);
        }
        for name in env.keys() {
            assert!(
                ANONYMOUS_GIT_PASSED_VARIABLES.contains(&name.as_str())
                    || set_by_producer.contains(&name.as_str())
                    || shell_added.contains(&name.as_str()),
                "unexpected variable {name} in {:?}",
                process.args
            );
        }
        let home = env.get("HOME").expect("HOME");
        assert_ne!(home, &server_home);
        assert!(
            home.contains(".anonymous-git-home-"),
            "HOME is the isolated home: {home}"
        );
        assert_eq!(env.get("XDG_CONFIG_HOME"), Some(&format!("{home}/.config")));
        assert_eq!(
            env.get("GIT_CONFIG_NOSYSTEM").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            env.get("GIT_CONFIG_GLOBAL").map(String::as_str),
            Some("/dev/null")
        );
        assert_eq!(
            env.get("GIT_TERMINAL_PROMPT").map(String::as_str),
            Some("0")
        );
        assert_eq!(
            env.get("GIT_SSH_COMMAND").map(String::as_str),
            Some(ANONYMOUS_GIT_SSH_COMMAND)
        );
        assert!(
            !env.values()
                .any(|value| value.contains(PASSWORD) || value.contains(&basic_credential())),
            "a credential reached {:?}",
            process.args
        );
        assert!(
            process.args.iter().any(|a| a == "credential.helper="),
            "the credential helper is reset in {:?}",
            process.args
        );
        // The home is gone after the sweep, so nothing in it outlives one.
        assert!(!Path::new(home).exists(), "{home} outlived its sweep");
    }

    // Control: a single-tenant sweep through the same kind of wrapper
    // inherits the server account's environment.
    let (wrapper, records) = make_wrapper("local");
    let local_cache = tempfile::tempdir().expect("cache");
    let local = CommitProducer::new(db.clone(), local_cache.path()).with_git_program(&wrapper);
    let mut control = public.clone();
    control.workspace_uid = workspace_uid();
    let reports = local.sweep(std::slice::from_ref(&control)).await;
    assert!(reports[0].outcome.is_ok(), "{reports:?}");
    let processes = recorded_processes(&records);
    assert!(!processes.is_empty());
    for process in &processes {
        assert!(
            process.env.contains_key("SSH_AUTH_SOCK")
                && process.env.get("HOME") == Some(&server_home),
            "the single-tenant control inherits the account's environment: {:?}",
            process.args
        );
    }
    drop(ambient);
}
