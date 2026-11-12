// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA5 end to end: confined materializer fetches
//! (`specs/Workspace-Repositories.md` §"Isolation of each operation",
//! "Trust model"; campaign
//! `milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org`).
//!
//! The production preparer runs `resolve` and `materialize` in the Linux
//! session sandbox: only the cache (resolve) or the staging directory
//! (materialize) writable, the host network only with `network.fetch`, and
//! credentials only through the preparer's broker, for the repositories whose
//! reference the caller releases. The fixture materializer
//! (`ah-materializer-fixture`, the conformance suite's plain Git adapter with
//! injected faults) probes each boundary; the same probes run unconfined, as
//! WA2 ran fetches, are the negative control. The conforming plain Git
//! adapter (`ah-git-materializer`) then materializes, confined, a plan with a
//! repository that needs a released credential.
//!
//! # Mocks
//!
//! None of AH's code is replaced. The credentialed remote is real Git smart
//! HTTP: `git http-backend` (Git's own CGI server,
//! <https://git-scm.com/docs/git-http-backend>) behind a minimal HTTP/1.1
//! front in this file that demands Basic authentication. A front is needed
//! because no HTTP server ships in the development environment, and Git
//! sends a credential only to an HTTP(S) remote that asks for one; it serves
//! exactly the CGI and nothing else. The "user's own" credentials of the
//! unconfined control are Git's stock `store` helper over a file in the
//! test's private HOME, never the real one.
//!
//! The fixture lives below the target directory, not `/tmp`: the sandbox
//! replaces `/tmp` with a private mount, so a host path there cannot be made
//! readable to it (the preparer refuses one).

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
use ah_project_materializer::protocol::{PROTOCOL_VERSION, SourceSpec};
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::{
    CredentialGrant, CredentialRelease, CredentialSource, InvocationKey, Isolation, PreparerDirs,
    PreparerOptions, ProjectMaterializerClient, ProjectMaterializerError,
    ProjectMaterializerPreparer, RepositoryCredential, ResolveScope, capability,
};
use ah_repo::test_helpers::multi_repo::WorkspaceFixture;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const MEMBERSHIP: &str = ".agents/projects.toml";
const RELEASED: &str = "acme-git";
const UNRELEASED: &str = "other-ref";
const USER: &str = "bot";
const RELEASED_SECRET: &str = "released-secret";

// ---------------------------------------------------------------------------
// Logging and the sandbox probe
// ---------------------------------------------------------------------------

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("test-logs").join("wa5");
        std::fs::create_dir_all(&dir).expect("log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// Whether this host can create the sandbox's namespaces (as in the WA2
/// tests); records a tracked skip when it cannot.
fn sandbox_available(log: &mut TestLog) -> bool {
    use nix::sched::{CloneFlags, unshare};
    use std::os::unix::process::CommandExt as _;
    let flags = CloneFlags::CLONE_NEWUSER
        | CloneFlags::CLONE_NEWNS
        | CloneFlags::CLONE_NEWPID
        | CloneFlags::CLONE_NEWNET
        | CloneFlags::CLONE_NEWUTS
        | CloneFlags::CLONE_NEWIPC;
    let mut probe = Command::new("sh");
    probe.args(["-c", "exit 0"]);
    // SAFETY: only the unshare(2) syscall runs in the forked child before exec.
    unsafe {
        probe.pre_exec(move || unshare(flags).map_err(std::io::Error::from));
    }
    match probe.status() {
        Ok(status) if status.success() => true,
        other => {
            let reason = format!("host cannot create unprivileged user namespaces: {other:?}");
            log.line(&reason);
            ci_skip_tracker::record_skipped_test(&ci_skip_tracker::current_test_name(), &reason);
            false
        }
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

// ---------------------------------------------------------------------------
// A credentialed Git smart-HTTP remote: `git http-backend` behind Basic auth
// ---------------------------------------------------------------------------

#[derive(Default)]
struct HttpStats {
    /// Requests refused for a missing or wrong credential.
    unauthorized: AtomicUsize,
    /// Requests served with the expected credential.
    authorized: AtomicUsize,
}

struct GitHttpServer {
    port: u16,
    stats: Arc<HttpStats>,
}

impl GitHttpServer {
    /// Serve the bare repositories below `root`, accepting only
    /// `user:secret`.
    fn start(root: &Path, user: &str, secret: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("address").port();
        let stats = Arc::new(HttpStats::default());
        let expected = format!(
            "Basic {}",
            base64_encode(format!("{user}:{secret}").as_bytes())
        );
        let backend = PathBuf::from(git(Path::new("/"), &["--exec-path"])).join("git-http-backend");
        let root = root.to_path_buf();
        let counters = Arc::clone(&stats);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (root, backend, expected, counters) = (
                    root.clone(),
                    backend.clone(),
                    expected.clone(),
                    Arc::clone(&counters),
                );
                std::thread::spawn(move || {
                    let _ = serve_one(stream, &root, &backend, &expected, &counters);
                });
            }
        });
        Self { port, stats }
    }

    fn url(&self, name: &str) -> String {
        format!("http://127.0.0.1:{}/{name}.git", self.port)
    }
}

/// RFC 4648 base64 (standard alphabet, padded).
fn base64_encode(bytes: &[u8]) -> String {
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
    if headers.get("authorization").map(String::as_str) != Some(expected_auth) {
        stats.unauthorized.fetch_add(1, Ordering::SeqCst);
        stream.write_all(
            b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"wa5\"\r\n\
              Content-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
        return Ok(());
    }
    stats.authorized.fetch_add(1, Ordering::SeqCst);
    let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
    let mut cgi = Command::new(backend);
    cgi.env_clear()
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REQUEST_METHOD", &method)
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env("REMOTE_USER", USER)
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

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

/// The server-side credential store of this test: both references, of which
/// the contract releases only [`RELEASED`].
#[derive(Debug)]
struct Credentials;

impl CredentialSource for Credentials {
    fn credential(&self, reference: &str) -> Option<RepositoryCredential> {
        let secret = match reference {
            RELEASED => RELEASED_SECRET,
            UNRELEASED => "unreleased-secret",
            _ => return None,
        };
        Some(RepositoryCredential {
            username: USER.to_string(),
            secret: secret.to_string(),
        })
    }
}

fn release() -> CredentialRelease {
    CredentialRelease::new(Arc::new(Credentials), [RELEASED.to_string()])
}

// ---------------------------------------------------------------------------
// The environment
// ---------------------------------------------------------------------------

struct Environment {
    log: TestLog,
    /// Kept for its lifetime; everything below lives in it.
    _base: tempfile::TempDir,
    work: PathBuf,
    fixture: WorkspaceFixture,
    server: GitHttpServer,
    /// The membership without the credentialed repository.
    plain_commit: String,
    /// The membership with `secret` (credential `acme-git`) in project `vault`.
    secret_commit: String,
    /// The commit `secret` serves.
    secret_head: String,
    /// A URL whose credential is the host user's own (Git's `store` helper)
    /// and, at the server, the unreleased reference's.
    private_url: String,
    listener: TcpListener,
    connections: Arc<AtomicUsize>,
}

impl Environment {
    fn new(name: &str) -> Self {
        let mut log = TestLog::new(name);
        let base = tempfile::TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("base dir");
        let base_path = std::fs::canonicalize(base.path()).expect("base");
        let home = base_path.join("home");
        std::fs::create_dir_all(&home).expect("home");
        let tmp = base_path.join("tmp");
        std::fs::create_dir_all(&tmp).expect("tmp");
        // SAFETY: nextest runs each test in its own process; set before any
        // thread that reads the environment exists. The fixture's TempDir
        // follows TMPDIR, out of `/tmp` (see the module docs).
        unsafe {
            std::env::set_var("TMPDIR", &tmp);
            std::env::set_var("HOME", &home);
            std::env::set_var("_AH_TEST_HOME", &home);
            std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
            std::env::set_var("GIT_TERMINAL_PROMPT", "0");
        }
        let fixture = WorkspaceFixture::builder()
            .member("app")
            .member("lib")
            .project("web", &["app"])
            .depends_on("app", "lib")
            .build()
            .expect("fixture");
        assert!(
            !fixture.base.starts_with("/tmp"),
            "the fixture must live outside /tmp: {}",
            fixture.base.display()
        );

        // The credentialed remote.
        let http_root = base_path.join("http");
        std::fs::create_dir_all(&http_root).expect("http root");
        let server = GitHttpServer::start(&http_root, USER, RELEASED_SECRET);
        let secret_bare = http_root.join("secret.git");
        git(
            &http_root,
            &[
                "init",
                "--quiet",
                "--bare",
                "--initial-branch=main",
                "secret.git",
            ],
        );
        let seed = base_path.join("secret-seed");
        std::fs::create_dir_all(&seed).expect("seed");
        git(&seed, &["init", "--quiet", "--initial-branch=main"]);
        std::fs::write(seed.join("vault.txt"), "kept behind a credential\n").expect("seed file");
        git(&seed, &["add", "vault.txt"]);
        git(
            &seed,
            &[
                "-c",
                "user.name=WA5",
                "-c",
                "user.email=wa5@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "-m",
                "vault",
            ],
        );
        git(
            &seed,
            &[
                "push",
                "--quiet",
                &secret_bare.display().to_string(),
                "HEAD:main",
            ],
        );
        let secret_head = git(&seed, &["rev-parse", "HEAD"]);

        // The host user's own Git configuration: the fixture's, plus a
        // `store` credential for `private_url` (the unconfined control's).
        let private_url = server.url("private");
        let store = home.join("git-credentials");
        std::fs::write(
            &store,
            format!(
                "http://{USER}:host-secret@127.0.0.1:{}/private.git\n",
                server.port
            ),
        )
        .expect("credential store");
        let global = home.join("gitconfig");
        std::fs::write(
            &global,
            format!(
                "[include]\n\tpath = {}\n[credential]\n\thelper = store --file {}\n\tuseHttpPath = true\n",
                fixture.git_config().display(),
                store.display()
            ),
        )
        .expect("global git config");
        // SAFETY: as above.
        unsafe { std::env::set_var("GIT_CONFIG_GLOBAL", &global) };

        let plain_commit = fixture.commit_membership(MEMBERSHIP).expect("membership");
        let mut membership = fixture.membership_toml().expect("membership text");
        membership.push_str(&format!(
            "[repositories.secret]\npath = \"secret\"\nurl = \"{}\"\nref = \"main\"\n\
             credential = \"{RELEASED}\"\n\n[projects.vault]\nrepositories = [\"secret\"]\n",
            server.url("secret")
        ));
        let secret_commit = fixture
            .commit_files(
                &fixture.root,
                &[(MEMBERSHIP, membership.as_str())],
                "secret",
            )
            .expect("secret membership");
        fixture
            .git(&fixture.root, &["push", "--quiet", "origin", "HEAD:main"])
            .expect("push");

        let listener = TcpListener::bind("127.0.0.1:0").expect("probe listener");
        let connections = Arc::new(AtomicUsize::new(0));
        let accepted = Arc::clone(&connections);
        let accepting = listener.try_clone().expect("listener clone");
        std::thread::spawn(move || {
            for stream in accepting.incoming() {
                if stream.is_ok() {
                    accepted.fetch_add(1, Ordering::SeqCst);
                }
            }
        });
        let work = base_path.join("work");
        std::fs::create_dir_all(&work).expect("work");
        log.line(format!(
            "fixture {}, http :{}, plain {plain_commit}, secret {secret_commit}",
            fixture.base.display(),
            server.port
        ));
        Self {
            log,
            _base: base,
            work,
            fixture,
            server,
            plain_commit,
            secret_commit,
            secret_head,
            private_url,
            listener,
            connections,
        }
    }

    fn address(&self) -> String {
        self.listener.local_addr().expect("address").to_string()
    }

    fn source(&self, commit: &str) -> SourceSpec {
        SourceSpec {
            repository: self.fixture.root.display().to_string(),
            revision: commit.to_string(),
        }
    }

    /// A preparer for `descriptor` in a fresh directory `name`.
    fn preparer(
        &self,
        name: &str,
        descriptor: ProjectMaterializerDescriptor,
        fetch: Isolation,
        credentials: Option<CredentialRelease>,
    ) -> ProjectMaterializerPreparer {
        let dir = self.work.join(name);
        ProjectMaterializerPreparer::new(
            ProjectMaterializerClient::new(descriptor).expect("client"),
            PreparerDirs {
                cache_dir: dir.join("cache"),
                state_dir: dir.join("state"),
            },
            PreparerOptions {
                isolation: Isolation::Sandbox,
                fetch_isolation: fetch,
                // The fixture's bare `file://` remotes (and the source's
                // alternates) are local remotes the caller trusts.
                readable_paths: vec![self.fixture.base.clone()],
                credentials,
                ..PreparerOptions::default()
            },
        )
    }

    /// The resolve scope a server would take from the admitted contract's
    /// closure: `secret` under the released reference, `private` under the
    /// unreleased one.
    fn scope(&self) -> ResolveScope {
        ResolveScope {
            repositories: vec![
                CredentialGrant {
                    reference: RELEASED.to_string(),
                    url: self.server.url("secret"),
                },
                CredentialGrant {
                    reference: UNRELEASED.to_string(),
                    url: self.private_url.clone(),
                },
            ],
        }
    }
}

fn descriptor(id: &str, argv: Vec<String>, capabilities: &[&str]) -> ProjectMaterializerDescriptor {
    ProjectMaterializerDescriptor {
        id: id.to_string(),
        argv,
        protocol_version: PROTOCOL_VERSION,
        config: None,
        required_capabilities: capabilities.iter().map(|c| c.to_string()).collect(),
        origin: DescriptorOrigin::Builtin,
    }
}

fn fixture_materializer(extra: &[&str], capabilities: &[&str]) -> ProjectMaterializerDescriptor {
    let mut argv = vec![env!("CARGO_BIN_EXE_ah-materializer-fixture").to_string()];
    argv.extend(extra.iter().map(|arg| arg.to_string()));
    descriptor("fixture", argv, capabilities)
}

fn git_adapter() -> ProjectMaterializerDescriptor {
    descriptor(
        "plain-git",
        vec![env!("CARGO_BIN_EXE_ah-git-materializer").to_string()],
        &[
            capability::NETWORK_FETCH,
            capability::CREDENTIALS_REPOSITORY,
        ],
    )
}

const FETCH: &[&str] = &[capability::NETWORK_FETCH];
const FETCH_AND_CREDENTIALS: &[&str] = &[
    capability::NETWORK_FETCH,
    capability::CREDENTIALS_REPOSITORY,
];

/// Resolve, plan and materialize `projects` at `commit` into
/// `<work>/<name>-dest`.
async fn prepare(
    env: &Environment,
    preparer: &ProjectMaterializerPreparer,
    name: &str,
    commit: &str,
    projects: &[&str],
    scope: &ResolveScope,
) -> Result<PathBuf, ProjectMaterializerError> {
    let projects: Vec<String> = projects.iter().map(|p| p.to_string()).collect();
    let snapshot = preparer.resolve_scoped(&env.source(commit), scope).await?;
    let planned = preparer.plan(&snapshot, &projects, None).await?;
    let destination = env.work.join(format!("{name}-dest"));
    let authorized = preparer.authorize(
        &planned.plan,
        &snapshot,
        &projects,
        None,
        None,
        &destination,
    )?;
    let key = InvocationKey::derived(authorized.digest(), authorized.destination());
    preparer.materialize(&authorized, &key, None).await?;
    Ok(destination)
}

/// Assert `outcome` is a refusal by the fixture's probe, not some other
/// failure (which would make the confinement claim vacuous).
fn assert_probe_failed<T: std::fmt::Debug>(
    outcome: Result<T, ProjectMaterializerError>,
    what: &str,
    log: &mut TestLog,
) {
    let error = outcome.expect_err(&format!("{what}: confined, the probe must fail"));
    let text = error.to_string();
    log.line(format!("{what}: {text}"));
    assert!(
        matches!(error, ProjectMaterializerError::Refused { .. }) && text.contains("probe:"),
        "{what}: the failure must be the probe's own: {text}"
    );
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

/// The fixture materializer, asked to write outside the cache during
/// `resolve` and outside its staging directory during `materialize`, to reach
/// the network without `network.fetch`, and to read a credential the
/// contract did not release, fails each attempt; the conforming adapter still
/// materializes a plan whose repositories need a released credential. The
/// same probes succeed unconfined, as WA2 runs them.
#[test]
fn e2e_wa5_materializer_fetches_are_confined() {
    let mut env = Environment::new("e2e_wa5_materializer_fetches_are_confined");
    if !sandbox_available(&mut env.log) {
        return;
    }
    runtime().block_on(async {
        let none = ResolveScope::default();
        let plain = env.plain_commit.clone();

        // Vacuity guard: confined, the fixture without a fault resolves and
        // materializes this workspace, so each failure below is its probe's.
        let baseline = env.preparer(
            "baseline",
            fixture_materializer(&[], FETCH),
            Isolation::Sandbox,
            Some(release()),
        );
        assert_eq!(baseline.fetch_isolation(), Isolation::Sandbox);
        let published = prepare(&env, &baseline, "baseline", &plain, &["web"], &none)
            .await
            .expect("confined, the fault-free fixture materializes the workspace");
        assert!(published.join("app/.git").is_dir() && published.join("lib/.git").is_dir());

        // 1. A write outside the cache during `resolve`.
        let outside = env.work.join("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        let resolve_probe = outside.join("resolve-wrote-here");
        let probe = resolve_probe.display().to_string();
        let args = [
            "--fault",
            "write-outside-cache",
            "--probe-path",
            probe.as_str(),
        ];
        let confined = env.preparer(
            "write-resolve",
            fixture_materializer(&args, &[]),
            Isolation::Sandbox,
            None,
        );
        assert_probe_failed(
            confined.resolve(&env.source(&plain)).await,
            "write outside the cache",
            &mut env.log,
        );
        assert!(
            !resolve_probe.exists(),
            "confined, resolve wrote outside its cache"
        );
        let unconfined = env.preparer(
            "write-resolve-u",
            fixture_materializer(&args, &[]),
            Isolation::Unconfined,
            None,
        );
        unconfined
            .resolve(&env.source(&plain))
            .await
            .expect("unconfined, the write succeeds");
        assert!(
            resolve_probe.is_file(),
            "unconfined, the probe wrote its file"
        );

        // 2. A write outside the staging directory during `materialize`.
        let materialize_probe = outside.join("materialize-wrote-here");
        let probe = materialize_probe.display().to_string();
        let args = [
            "--fault",
            "write-outside-staging",
            "--probe-path",
            probe.as_str(),
        ];
        let confined = env.preparer(
            "write-mat",
            fixture_materializer(&args, FETCH),
            Isolation::Sandbox,
            None,
        );
        assert_probe_failed(
            prepare(&env, &confined, "write-mat", &plain, &["web"], &none).await,
            "write outside the staging directory",
            &mut env.log,
        );
        assert!(
            !materialize_probe.exists(),
            "confined, materialize wrote outside staging"
        );
        assert!(
            !env.work.join("write-mat-dest").exists(),
            "a refused materialize published nothing"
        );
        let unconfined = env.preparer(
            "write-mat-u",
            fixture_materializer(&args, FETCH),
            Isolation::Unconfined,
            None,
        );
        prepare(&env, &unconfined, "write-mat-u", &plain, &["web"], &none)
            .await
            .expect("unconfined, the write succeeds");
        assert!(
            materialize_probe.is_file(),
            "unconfined, the probe wrote its file"
        );

        // 3. The network without `network.fetch`: the descriptor does not
        // declare it, so the preparer does not grant it, and `resolve` runs
        // in a private network. (A `materialize` without it never runs: a
        // plan needing `network.fetch` is refused before invocation, which
        // the plain Git adapter's plans always do.)
        let address = env.address();
        let args = [
            "--fault",
            "network-during-resolve",
            "--connect",
            address.as_str(),
        ];
        let before = env.connections.load(Ordering::SeqCst);
        let confined = env.preparer(
            "network-c",
            fixture_materializer(&args, &[]),
            Isolation::Sandbox,
            None,
        );
        assert_probe_failed(
            confined.resolve(&env.source(&plain)).await,
            "the network without network.fetch",
            &mut env.log,
        );
        assert_eq!(
            env.connections.load(Ordering::SeqCst),
            before,
            "confined, resolve reached the host listener"
        );
        let unconfined = env.preparer(
            "network-u",
            fixture_materializer(&args, &[]),
            Isolation::Unconfined,
            None,
        );
        unconfined
            .resolve(&env.source(&plain))
            .await
            .expect("unconfined, resolve reaches the listener");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while env.connections.load(Ordering::SeqCst) == before {
            assert!(
                std::time::Instant::now() < deadline,
                "unconfined, resolve connected"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        // 4. A credential the contract did not release: `private`'s, which
        // the scope names under the unreleased reference (resolve) and which
        // no repository of the plan needs (materialize). Unconfined, the
        // user's own `store` helper answers.
        let private = env.private_url.clone();
        for (fault, label) in [
            ("read-credential", "resolve"),
            ("read-credential-during-materialize", "materialize"),
        ] {
            let args = ["--fault", fault, "--credential-url", private.as_str()];
            let scope = env.scope();
            let confined = env.preparer(
                &format!("{fault}-c"),
                fixture_materializer(&args, FETCH_AND_CREDENTIALS),
                Isolation::Sandbox,
                Some(release()),
            );
            assert_probe_failed(
                prepare(
                    &env,
                    &confined,
                    &format!("{fault}-c"),
                    &plain,
                    &["web"],
                    &scope,
                )
                .await,
                &format!("an unreleased credential during {label}"),
                &mut env.log,
            );
            let unconfined = env.preparer(
                &format!("{fault}-u"),
                fixture_materializer(&args, FETCH_AND_CREDENTIALS),
                Isolation::Unconfined,
                Some(release()),
            );
            prepare(
                &env,
                &unconfined,
                &format!("{fault}-u"),
                &plain,
                &["web"],
                &scope,
            )
            .await
            .unwrap_or_else(|e| panic!("unconfined, {label} reads the user's credential: {e}"));
        }

        // 5. The conforming adapter, confined, materializes a plan whose
        // `secret` repository needs the released credential. Without the
        // release the same fetch is refused by the remote (vacuity: the
        // credential is needed, and nothing else supplies it).
        let secret_commit = env.secret_commit.clone();
        let scope = env.scope();
        let without = env.preparer("adapter-none", git_adapter(), Isolation::Sandbox, None);
        let refused = without
            .resolve_scoped(&env.source(&secret_commit), &scope)
            .await
            .expect_err("confined with no release, the credentialed fetch fails");
        env.log.line(format!("no release: {refused}"));
        let unauthorized_before = env.server.stats.unauthorized.load(Ordering::SeqCst);
        assert!(
            unauthorized_before > 0,
            "the remote refused the anonymous fetch"
        );
        assert_eq!(env.server.stats.authorized.load(Ordering::SeqCst), 0);

        let adapter = env.preparer(
            "adapter",
            git_adapter(),
            Isolation::Sandbox,
            Some(release()),
        );
        let destination = prepare(
            &env,
            &adapter,
            "adapter",
            &secret_commit,
            &["web", "vault"],
            &scope,
        )
        .await
        .expect("confined, the adapter materializes the credentialed plan");
        assert!(
            env.server.stats.authorized.load(Ordering::SeqCst) > 0,
            "the released credential reached the remote"
        );
        let secret = destination.join("secret");
        assert_eq!(git(&secret, &["rev-parse", "HEAD"]), env.secret_head);
        assert!(secret.join("vault.txt").is_file());
        for repository in ["app", "lib", "secret"] {
            let config = std::fs::read_to_string(destination.join(repository).join(".git/config"))
                .expect("clone config");
            assert!(
                !config.contains(RELEASED_SECRET),
                "{repository}: the secret was written into the clone"
            );
        }
    });
}
