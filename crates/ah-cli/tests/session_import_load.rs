// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Session-Archive FSA13: a session import never stalls the hub's
//! device-token introspection (`specs/Fleet-Session-Archive.md` §3 "Bulk
//! import", Limits on the server; §4 "How a rebuild writes";
//! `specs/REST-Service/API.md` § "Remote LLM Proxy").
//!
//! The real `ah session import --upload --all`, at the importer's default
//! `[import]` limits (2 sessions at once, 4 MiB/s, low priority), uploads a
//! synthetic Claude Code store into a real single-user server on a SQLite
//! file with upload-time indexing on, as `ah server start` runs the fleet
//! hub. Meanwhile the test probes:
//!
//! * `POST /api/v1/llm-proxy/tokens/introspect` with a service token and an
//!   active device token, every 20 ms: the remote LLM proxy's call, which
//!   fails closed when it stalls. **Asserted:** every probe answers
//!   `active`, the 99th percentile within [`INTROSPECTION_P99_BOUND`] and
//!   the slowest within [`INTROSPECTION_MAX_BOUND`].
//! * Twelve writers issuing device tokens, each every 200 ms: the hub's other
//!   clients, which write too (the fleet's devices, executors and proxy).
//!   They are what fills the shared pool when an index write holds SQLite's
//!   writer, so without them a fast test host would not show the stall the
//!   hub showed. Reported, and required to succeed.
//! * `GET /api/v1/healthz` (no database: the server's async workers), reads
//!   through the server's shared pool and through a connection of the test's
//!   own, and this process's resident memory: reported, for diagnosis.
//!
//! The server runs on a runtime of its own with two workers, as on the
//! dual-core hub, so the probes' runtime does not lend it threads.
//!
//! # The bound
//!
//! Before FSA13 this test measured introspection at p99 714 ms and worst
//! 7.2 s (a 12-session variant of it: p99 4.0 s, worst 8.8 s; the hub:
//! 1.1-6.9 s; the proxy times out at 10 s), against about 10 ms at p50.
//! After it, p99 21 ms and worst 275 ms on a 24-core Linux host in a debug
//! build (an earlier revision of the fix: p99 72 ms, worst 673 ms, the slow
//! ones in the first seconds, while the debug importer converts and the
//! server tokenizes). [`INTROSPECTION_P99_BOUND`] (250 ms)
//! and [`INTROSPECTION_MAX_BOUND`] (2 s) leave headroom for a loaded CI host
//! and still fail the stall. The binary runs alone (`threads-required` in
//! `.config/nextest.toml`).
//!
//! # Mocks
//!
//! None. The server, the importer and the routes are production code; the
//! sessions are synthetic (generated, deterministic, never real transcripts)
//! and the writers are ordinary REST clients.

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/history_db.rs"]
mod history_db;
#[path = "common/import_child_env.rs"]
mod import_child_env;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use ah_local_db::{ChatHistoryKeySource, ChatHistoryResult, Database, SymmetricKey};
use ah_process_output::ReliableOutput;
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, dependencies::DefaultServerDependencies,
};
use failure_log::FailureLog;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;

const SUITE: &str = "session_import_load";
const OWNER_KEY: &str = "fsa13-owner-api-key";
const JWT_SECRET: &str = "fsa13-test-session-secret-do-not-use-in-production";

/// The 99th percentile introspection latency the test accepts (module docs).
const INTROSPECTION_P99_BOUND: Duration = Duration::from_millis(250);
/// The slowest introspection the test accepts (module docs).
const INTROSPECTION_MAX_BOUND: Duration = Duration::from_secs(2);
/// Worker threads of the server's runtime (the hub is a dual-core host).
const SERVER_WORKERS: usize = 2;
/// Synthetic sessions and their mean size: about 28 MB, seven seconds of
/// uploads at the default 4 MiB/s and about 400,000 index rows.
const SESSIONS: usize = 8;
const SESSION_MEAN_MIB: usize = 3;
/// Distinct synthetic words the sessions draw from.
const VOCABULARY: usize = 200_000;
/// Concurrent writers (more than the server pool's ten connections).
const WRITERS: usize = 12;
/// How often each probe asks.
const PROBE_INTERVAL: Duration = Duration::from_millis(20);
const WRITER_INTERVAL: Duration = Duration::from_millis(200);

/// The session index's master key on the test server: a fixed key instead of
/// the host's keyring, which a test must not touch.
#[derive(Debug)]
struct FixedKeys;

impl ChatHistoryKeySource for FixedKeys {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        Ok(SymmetricKey::from_bytes([0x13; 32]))
    }
}

// =============================================================================
// The server, on a runtime of its own
// =============================================================================

struct HubServer {
    base_url: String,
    db: Arc<Database>,
    database_path: PathBuf,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    _tmp: TempDir,
}

impl Drop for HubServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl HubServer {
    fn start(parent: &Path, workers: usize) -> Self {
        let tmp = tempfile::Builder::new().prefix("fsa13-hub-").tempdir_in(parent).expect("dir");
        let recordings_dir = tmp.path().join("recordings");
        std::fs::create_dir_all(&recordings_dir).expect("recordings");
        let database_path = tmp.path().join("server.sqlite");
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let db_path = database_path.clone();
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(workers)
                .enable_all()
                .build()
                .expect("server runtime");
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
                let addr = listener.local_addr().expect("addr");
                let config = ServerConfig {
                    bind_addr: addr,
                    database_path: db_path.to_string_lossy().into_owned(),
                    recordings_dir: Some(recordings_dir),
                    deployment_mode: DeploymentMode::SingleUser,
                    jwt_secret: Some(JWT_SECRET.to_string()),
                    api_key: Some(OWNER_KEY.to_string()),
                    api_keys: Some(HashMap::new()),
                    index_recordings_on_upload: true,
                    ..Default::default()
                };
                let deps =
                    DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
                let (mut state, abort_handles) = deps.into_state_with_abort_handles();
                state.chat_history_keys = Arc::new(FixedKeys);
                let db = Arc::clone(&state.db);
                let server = Server::with_state(config, state).await.expect("server");
                let server = server.bind_with_listener(listener).await.expect("listener");
                ready_tx.send((format!("http://{addr}"), db)).expect("ready");
                tokio::select! {
                    result = server.serve() => { result.expect("serve"); }
                    _ = shutdown_rx => {}
                }
                for abort in abort_handles {
                    abort.abort();
                }
            });
        });
        let (base_url, db) = ready_rx.recv().expect("server started");
        Self {
            base_url,
            db,
            database_path,
            shutdown: Some(shutdown_tx),
            thread: Some(thread),
            _tmp: tmp,
        }
    }
}

// =============================================================================
// Synthetic native sessions
// =============================================================================

/// splitmix64: a deterministic generator, so the workload is the same on
/// every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

const SYLLABLES: &[&str] = &[
    "ka", "ro", "mi", "ten", "sa", "lo", "vex", "dri", "pan", "qu", "zel", "mor", "fi", "gan",
    "tor", "bel", "nis", "ux", "par", "sel", "cor", "dat", "ex", "im", "lin", "pre", "str", "ack",
    "ent", "ion", "ure", "ble", "ist", "ope", "rat", "ver", "che", "and", "ing", "ord", "tab",
    "hub", "net", "fs", "io", "db", "sync", "path", "cfg", "ses", "rec", "idx", "tok", "map",
];

/// A synthetic vocabulary word (`index` picks it deterministically).
fn word(index: usize) -> String {
    let mut rng = Rng(index as u64 ^ 0x5eed);
    let parts = 2 + rng.below(3);
    (0..parts).map(|_| SYLLABLES[rng.below(SYLLABLES.len())]).collect()
}

/// A word drawn Zipf-like from a vocabulary of `vocab` words.
fn draw(rng: &mut Rng, vocab: usize) -> String {
    let u = rng.unit();
    word((u * u * u * vocab as f64) as usize)
}

fn code_line(rng: &mut Rng, vocab: usize) -> String {
    match rng.below(4) {
        0 => format!(
            "    let {}_{} = {}::{}({}, {});",
            draw(rng, vocab),
            draw(rng, vocab),
            draw(rng, vocab),
            draw(rng, vocab),
            draw(rng, vocab),
            rng.below(10_000)
        ),
        1 => format!(
            "src/{}/{}.rs:{}: warning: unused {} `{}`",
            draw(rng, vocab),
            draw(rng, vocab),
            rng.below(2000),
            draw(rng, vocab),
            draw(rng, vocab)
        ),
        2 => format!(
            "// {} the {} before {} {}",
            draw(rng, vocab),
            draw(rng, vocab),
            draw(rng, vocab),
            draw(rng, vocab)
        ),
        _ => format!(
            "fn {}(&self, {}: {}) -> Result<{}> {{",
            draw(rng, vocab),
            draw(rng, vocab),
            draw(rng, vocab),
            draw(rng, vocab)
        ),
    }
}

fn timestamp(second: usize) -> String {
    let base = chrono::DateTime::parse_from_rfc3339("2026-10-02T08:00:00Z").expect("base");
    (base + chrono::Duration::seconds(second as i64))
        .with_timezone(&chrono::Utc)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn claude_record(session: &str, fields: Value) -> String {
    let mut record = json!({
        "parentUuid": null, "isSidechain": false, "userType": "external",
        "cwd": "/home/dev/fsa13", "sessionId": session, "version": "9.9.6",
        "gitBranch": "fsa13-branch",
    });
    for (key, value) in fields.as_object().expect("object") {
        record[key] = value.clone();
    }
    record.to_string()
}

/// A synthetic Claude Code transcript of about `bytes` bytes: rounds of a
/// message, a Bash tool call and its code-like output.
fn write_session(path: &Path, id: &str, bytes: usize, seed: u64, vocab: usize) {
    use std::io::Write as _;
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let mut file = std::io::BufWriter::new(std::fs::File::create(path).expect("create"));
    let mut rng = Rng(seed);
    let mut written = 0usize;
    let mut round = 0usize;
    while written < bytes {
        let second = round * 4;
        let question: Vec<String> = (0..20).map(|_| draw(&mut rng, vocab)).collect();
        let answer: Vec<String> = (0..60).map(|_| draw(&mut rng, vocab)).collect();
        let output_lines = 20 + rng.below(200);
        let output: Vec<String> = (0..output_lines).map(|_| code_line(&mut rng, vocab)).collect();
        let tool_id = format!("toolu_fsa13_{round}");
        let lines = [
            claude_record(
                id,
                json!({"type": "user", "uuid": format!("u{round}"), "timestamp": timestamp(second),
                       "message": {"role": "user", "content": question.join(" ")}}),
            ),
            claude_record(
                id,
                json!({"type": "assistant", "uuid": format!("a{round}"),
                       "parentUuid": format!("u{round}"), "timestamp": timestamp(second + 1),
                       "message": {"role": "assistant", "model": "claude-synthetic-6",
                                   "content": [{"type": "text", "text": answer.join(" ")},
                                               {"type": "tool_use", "id": tool_id, "name": "Bash",
                                                "input": {"command": format!("cargo check -p {}", draw(&mut rng, vocab))}}]}}),
            ),
            claude_record(
                id,
                json!({"type": "user", "uuid": format!("t{round}"),
                       "parentUuid": format!("a{round}"), "timestamp": timestamp(second + 2),
                       "message": {"role": "user",
                                   "content": [{"type": "tool_result", "tool_use_id": tool_id,
                                                "content": output.join("\n")}]}}),
            ),
        ];
        for line in lines {
            written += line.len() + 1;
            writeln!(file, "{line}").expect("write");
        }
        round += 1;
    }
    file.flush().expect("flush");
    drop(file);
    let file = std::fs::OpenOptions::new().write(true).open(path).expect("open");
    file.set_modified(SystemTime::now() - Duration::from_secs(600)).expect("mtime");
}

// =============================================================================
// Probes
// =============================================================================

#[derive(Debug, Clone)]
struct Sample {
    at: Duration,
    kind: &'static str,
    latency: Duration,
    ok: bool,
}

async fn issue_tokens(client: &Client, base: &str) -> (String, String) {
    let url = |path: &str| format!("{base}/api/v1/llm-proxy{path}");
    let response = client
        .post(url("/service-tokens"))
        .header("authorization", format!("ApiKey {OWNER_KEY}"))
        .json(&json!({"name": "fsa13-proxy"}))
        .send()
        .await
        .expect("mint service token");
    assert_eq!(response.status(), StatusCode::CREATED);
    let body: Value = response.json().await.expect("json");
    let service = body["token"].as_str().expect("token").to_string();
    let response = client
        .post(url("/device-tokens"))
        .header("authorization", format!("ApiKey {OWNER_KEY}"))
        .json(&json!({"device_id": "0123456789abcdef0123456789abcdef", "label": "fsa13"}))
        .send()
        .await
        .expect("issue device token");
    assert_eq!(response.status(), StatusCode::CREATED);
    let body: Value = response.json().await.expect("json");
    let device = body["token"].as_str().expect("token").to_string();
    (service, device)
}

/// This process's resident set in KiB (Linux `/proc/self/status`).
fn resident_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let rank = ((p / 100.0) * (sorted.len() as f64 - 1.0)).round() as usize;
    sorted[rank.min(sorted.len() - 1)]
}

// =============================================================================
// The test
// =============================================================================

/// What a probe measures, sent to [`spawn_probe`].
type ProbeFuture = std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>;

/// Run `probe` every `interval` until `stop`, timing each call.
fn spawn_probe(
    kind: &'static str,
    started: Instant,
    interval: Duration,
    stop: Arc<AtomicBool>,
    mut probe: impl FnMut() -> ProbeFuture + Send + 'static,
) -> tokio::task::JoinHandle<Vec<Sample>> {
    tokio::spawn(async move {
        let mut samples = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            let t = Instant::now();
            let ok = probe().await;
            samples.push(Sample {
                at: started.elapsed(),
                kind,
                latency: t.elapsed(),
                ok,
            });
            tokio::time::sleep(interval).await;
        }
        samples
    })
}

/// The latencies of `kind` within `window`, sorted, and its failures.
fn latencies(
    samples: &[Sample],
    kind: &str,
    window: (Duration, Duration),
) -> (Vec<Duration>, usize) {
    let in_window: Vec<&Sample> = samples
        .iter()
        .filter(|s| s.kind == kind && s.at >= window.0 && s.at <= window.1)
        .collect();
    let mut sorted: Vec<Duration> = in_window.iter().map(|s| s.latency).collect();
    sorted.sort();
    (sorted, in_window.iter().filter(|s| !s.ok).count())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_import_under_load_leaves_token_introspection_responsive() {
    let mut log = FailureLog::new(SUITE, "introspection_under_import");
    let parent = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&parent).expect("parent");
    let server = HubServer::start(&parent, SERVER_WORKERS);
    let client = Client::builder().timeout(Duration::from_secs(60)).build().expect("client");
    let (service, device) = issue_tokens(&client, &server.base_url).await;

    // The host: an isolated home with a synthetic Claude Code store, and a
    // configuration that names the server and leaves `[import]` at its
    // defaults.
    let host_tmp = tempfile::Builder::new()
        .prefix("fsa13-host-")
        .tempdir_in(&parent)
        .expect("host");
    let root = std::fs::canonicalize(host_tmp.path()).expect("root");
    let home = root.join("home");
    let ah_home = root.join("ah-home");
    let tmpdir = root.join("tmp");
    for dir in [&home, &ah_home, &tmpdir] {
        std::fs::create_dir_all(dir).expect("dir");
    }
    std::fs::write(
        ah_home.join("config.toml"),
        format!(
            "[servers.test]\nurl = \"{}\"\nauth_mode = \"api_key\"\napi_key = \"{OWNER_KEY}\"\n",
            server.base_url
        ),
    )
    .expect("config");
    let mut native_bytes = 0usize;
    for index in 0..SESSIONS {
        let id = format!("{index:08x}-1313-4313-8313-131313131313");
        let path = home.join(format!(".claude/projects/-home-dev-fsa13/{id}.jsonl"));
        // Sizes from a quarter of the mean to twice it.
        let mean = SESSION_MEAN_MIB << 20;
        let bytes = mean / 4 + (mean * 7 / 4) * (index % 4) / 3;
        write_session(&path, &id, bytes, 0xF5A1_3000 + index as u64, VOCABULARY);
        native_bytes += bytes;
    }
    log.note(&format!(
        "workload: {SESSIONS} sessions, {native_bytes} bytes; server workers {SERVER_WORKERS}; \
         {WRITERS} writers"
    ));

    let started = Instant::now();
    let stop = Arc::new(AtomicBool::new(false));
    let mut probes = Vec::new();
    {
        let (client, base) = (client.clone(), server.base_url.clone());
        probes.push(spawn_probe(
            "introspect",
            started,
            PROBE_INTERVAL,
            Arc::clone(&stop),
            move || {
                let request = client
                    .post(format!("{base}/api/v1/llm-proxy/tokens/introspect"))
                    .header("authorization", format!("Bearer {service}"))
                    .json(&json!({"token": device}));
                Box::pin(async move {
                    match request.send().await {
                        Ok(response) => {
                            response.json::<Value>().await.is_ok_and(|v| v["active"] == true)
                        }
                        Err(_) => false,
                    }
                })
            },
        ));
    }
    {
        let (client, base) = (client.clone(), server.base_url.clone());
        probes.push(spawn_probe(
            "healthz",
            started,
            PROBE_INTERVAL,
            Arc::clone(&stop),
            move || {
                let request = client.get(format!("{base}/api/v1/healthz"));
                Box::pin(async move { request.send().await.is_ok_and(|r| r.status().is_success()) })
            },
        ));
    }
    {
        let db = Arc::clone(&server.db);
        probes.push(spawn_probe(
            "shared-pool-read",
            started,
            PROBE_INTERVAL,
            Arc::clone(&stop),
            move || {
                let db = Arc::clone(&db);
                Box::pin(async move {
                    sqlx::query("SELECT count(*) FROM llm_proxy_tokens")
                        .fetch_one(db.pool())
                        .await
                        .is_ok()
                })
            },
        ));
    }
    {
        use sqlx::{ConnectOptions as _, sqlite::SqliteConnectOptions};
        let connection = SqliteConnectOptions::new()
            .filename(&server.database_path)
            .read_only(true)
            .busy_timeout(Duration::from_secs(60))
            .connect()
            .await
            .expect("own reader");
        let connection = Arc::new(tokio::sync::Mutex::new(connection));
        probes.push(spawn_probe(
            "own-connection-read",
            started,
            PROBE_INTERVAL,
            Arc::clone(&stop),
            move || {
                let connection = Arc::clone(&connection);
                Box::pin(async move {
                    let mut connection = connection.lock().await;
                    sqlx::query("SELECT count(*) FROM llm_proxy_tokens")
                        .fetch_one(&mut *connection)
                        .await
                        .is_ok()
                })
            },
        ));
    }
    for writer in 0..WRITERS {
        let (client, base) = (client.clone(), server.base_url.clone());
        probes.push(spawn_probe(
            "writer",
            started,
            WRITER_INTERVAL,
            Arc::clone(&stop),
            move || {
                let request = client
                    .post(format!("{base}/api/v1/llm-proxy/device-tokens"))
                    .header("authorization", format!("ApiKey {OWNER_KEY}"))
                    .json(&json!({"device_id": format!("{writer:032x}"), "label": "fsa13 writer"}));
                Box::pin(async move {
                    request.send().await.is_ok_and(|r| r.status() == StatusCode::CREATED)
                })
            },
        ));
    }
    let rss_probe = {
        let stop = Arc::clone(&stop);
        tokio::spawn(async move {
            let mut peak = (0u64, 0u64);
            while !stop.load(Ordering::Relaxed) {
                if let Some(kib) = resident_kib() {
                    peak = (if peak.0 == 0 { kib } else { peak.0 }, peak.1.max(kib));
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            (peak.0, peak.1, resident_kib().unwrap_or_default())
        })
    };

    // The import, at the importer's defaults.
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .args([
            "session", "import", "--upload", "--all", "--server", "test", "--json",
        ])
        .current_dir(&tmpdir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &home)
        .env("AH_HOME", &ah_home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("TMPDIR", &tmpdir)
        .env("RUST_LOG", "warn")
        .env("NO_COLOR", "1");
    // On Windows the stores are found through the profile, not `HOME`: without
    // this the import uploaded the developer's own sessions.
    import_child_env::isolate_windows_profile(&mut command, &home, &tmpdir);
    let import_started = started.elapsed();
    let output = tokio::task::spawn_blocking(move || command.reliable_output())
        .await
        .expect("join")
        .expect("run ah");
    let import_ended = started.elapsed();
    log.output("ah session import --upload --all", &output);
    stop.store(true, Ordering::Relaxed);
    let mut samples: Vec<Sample> = Vec::new();
    for probe in probes {
        samples.extend(probe.await.expect("probe"));
    }
    let (rss_first, rss_peak, rss_last) = rss_probe.await.expect("rss probe");
    log.note(&format!("import ran {import_started:?}..{import_ended:?}"));
    let window = (import_started, import_ended);
    let mut failures = Vec::new();
    for kind in [
        "introspect",
        "healthz",
        "shared-pool-read",
        "own-connection-read",
        "writer",
    ] {
        let (sorted, failed) = latencies(&samples, kind, window);
        let line = format!(
            "{kind}: n={} failed={failed} p50={:?} p99={:?} max={:?}",
            sorted.len(),
            percentile(&sorted, 50.0),
            percentile(&sorted, 99.0),
            sorted.last().copied().unwrap_or_default()
        );
        log.note(&line);
        if failed > 0 {
            failures.push(format!("{failed} {kind} probes failed"));
        }
    }
    for sample in samples.iter().filter(|s| s.latency > Duration::from_millis(100)) {
        log.note(&format!(
            "slow {} at {:?}: {:?}",
            sample.kind, sample.at, sample.latency
        ));
    }
    log.note(&format!(
        "resident KiB of this process (server and probes): start {rss_first}, peak {rss_peak}, \
         end {rss_last}"
    ));
    log_index_size(&mut log, &server, native_bytes).await;

    assert!(
        output.status.success(),
        "the import failed; log {}",
        log.path().display()
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("the report is JSON");
    log.note(&format!("report counts: {}", report["counts"]));
    // Every finalize answered after its rebuild was written (§4 "How a
    // rebuild writes"), so each session's entry is complete by now: the
    // index did the work this test measures under.
    // The entries are in `history.sqlite` beside the server's
    // `daemon.sqlite` (SDS3), under the key of the server's master key.
    let indexed: i64 = history_db::open_history_with_master(&server.database_path, [0x13; 32])
        .expect("the index is in history.sqlite")
        .query_row(
            "SELECT count(*) FROM chat_sessions \
             WHERE session_kind = 'coding' AND index_source_seq >= 0",
            [],
            |row| row.get(0),
        )
        .expect("indexed entries");
    assert_eq!(
        indexed,
        SESSIONS as i64,
        "every imported session's entry is complete; log {}",
        log.path().display()
    );
    let (introspections, _) = latencies(&samples, "introspect", window);
    assert!(
        introspections.len() >= 100,
        "the import ran long enough to measure ({} probes); log {}",
        introspections.len(),
        log.path().display()
    );
    assert!(
        failures.is_empty(),
        "{failures:?}; log {}",
        log.path().display()
    );
    let p99 = percentile(&introspections, 99.0);
    let max = introspections.last().copied().unwrap_or_default();
    assert!(
        p99 <= INTROSPECTION_P99_BOUND && max <= INTROSPECTION_MAX_BOUND,
        "introspection under the import: p99 {p99:?} (bound {INTROSPECTION_P99_BOUND:?}), \
         slowest {max:?} (bound {INTROSPECTION_MAX_BOUND:?}); log {}",
        log.path().display()
    );
}

/// Log the session index's size: entries, blind-index rows, and the bytes of
/// each table and index (SQLite's `dbstat`, when the build has it).
async fn log_index_size(log: &mut FailureLog, server: &HubServer, native_bytes: usize) {
    let history = history_db::open_history_with_master(&server.database_path, [0x13; 32]);
    let count = |sql: &str| -> i64 {
        history
            .as_ref()
            .and_then(|db| db.query_row(sql, [], |row| row.get(0)).ok())
            .unwrap_or(-1)
    };
    let rows = count("SELECT count(*) FROM chat_session_tokens");
    let entries = count("SELECT count(*) FROM chat_sessions");
    let database_bytes = std::fs::metadata(&server.database_path).map(|m| m.len()).unwrap_or(0);
    let history_bytes = std::fs::metadata(history_db::history_path(&server.database_path))
        .map(|m| m.len())
        .unwrap_or(0);
    log.note(&format!(
        "index: {entries} entries, {rows} token rows; database file {database_bytes} bytes, \
         history.sqlite {history_bytes} bytes; native {native_bytes} bytes"
    ));
    let pool = server.db.pool();
    let sizes: Vec<(String, i64)> = sqlx::query_as(
        "SELECT name, CAST(sum(pgsize) AS INTEGER) FROM dbstat GROUP BY name ORDER BY 2 DESC",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    for (name, bytes) in sizes.into_iter().take(8) {
        log.note(&format!("dbstat {name}: {bytes} bytes"));
    }
}
