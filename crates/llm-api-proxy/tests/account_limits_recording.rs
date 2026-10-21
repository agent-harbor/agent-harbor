// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Passive recording of provider limit headers, end to end
//! (`specs/Account-Limits-Dashboard.md` § Collectors, "Rank 1: passive
//! recording in the proxy"; milestone AL2 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! The `e2e_*` tests run the **real `llm-api-proxy proxy` process**. A
//! session is prepared over `/prepare-session` exactly as `ah agent start`
//! prepares one, with a session binding that names a temporary daemon
//! database and this device; one request per header family goes through the
//! proxy; and the test reads the windows back from that database with the
//! real `AccountLimitStore`. The MITM test runs the real `TlsMitmProxy`
//! listener in process (the `raw-tls-mitm-launch` listener), over real TLS.
//!
//! # Why a fixture provider
//!
//! The upstream is `ah-cred-test-server`'s inference fixture, served over
//! loopback HTTP: tests must not call real providers (real accounts are
//! forbidden in CI, real responses are not deterministic, and probing real
//! accounts risks the provider's anti-abuse measures). It is scripted per
//! presented credential, so it also proves which account the proxy actually
//! used. Everything else is real: the proxy process, its session handling and
//! failover, the SQLite daemon database and its migrations. The live check is
//! the milestone's NEEDS-LIVE step. All account names, credentials and device
//! ids below are invented.
//!
//! Each test writes its own log directory (the proxy's stdout and stderr) and
//! prints its path only when it fails.
//!
//! @spec specs/Account-Limits-Dashboard.md

use std::collections::BTreeMap;
use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_account_limits::{LimitProvider, LimitSource, WindowKind, WindowStatus};
use ah_cred_test_server::inference::{
    CodexWindow, InferenceReply, InferenceScript, UnifiedWindow, codex_headers, unified_headers,
};
use ah_cred_test_server::{AppState, ServerConfig};
use ah_local_db::{
    AccountLimitStore, DEFAULT_TENANT_ID, Database, LatestWindowRow, PoolConfig, WindowKey,
};
use serde_json::{Value, json};

/// How long a test waits for the proxy to start or for a spawned write to
/// land.
const DEADLINE: Duration = Duration::from_secs(30);

/// The device id every session binding names.
const DEVICE: &str = "device-test-al2";

/// Invented credentials, one per invented account.
const CREDENTIAL_WORK_A: &str = "invented-oauth-credential-work-a";
const CREDENTIAL_WORK_B: &str = "invented-oauth-credential-work-b";
const CREDENTIAL_WORK_C: &str = "invented-api-key-credential-work-c";
const CREDENTIAL_WORK_M: &str = "invented-oauth-credential-work-m";

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_secs() as i64
}

// ---------------------------------------------------------------------------
// Per-test log directory
// ---------------------------------------------------------------------------

/// A test's working directory: its database, its proxy logs. Kept, with its
/// path printed, when the test fails.
struct TestDir {
    dir: tempfile::TempDir,
}

impl TestDir {
    fn new(name: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(&format!("al2-{name}-"))
            .tempdir()
            .expect("create the test directory");
        Self { dir }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let kept = self.dir.path().to_path_buf();
            let mut report = format!("test logs: {}", kept.display());
            for name in ["proxy.stdout", "proxy.stderr"] {
                let path = kept.join(name);
                if let Ok(metadata) = std::fs::metadata(&path) {
                    report.push_str(&format!(
                        "\n  {} ({} bytes)",
                        path.display(),
                        metadata.len()
                    ));
                }
            }
            let _ = writeln!(std::io::stderr().lock(), "{report}");
            // Keep the directory for inspection.
            let dir = std::mem::replace(
                &mut self.dir,
                tempfile::tempdir().expect("placeholder directory"),
            );
            let _ = dir.keep();
        }
    }
}

// ---------------------------------------------------------------------------
// The fixture provider and the real proxy process
// ---------------------------------------------------------------------------

/// `ah-cred-test-server` on loopback, scripted per credential.
struct Provider {
    url: String,
    state: AppState,
    task: tokio::task::JoinHandle<()>,
}

impl Provider {
    async fn start(script: InferenceScript) -> Self {
        let state = AppState::new(ServerConfig::default());
        state.set_inference_script(script);
        let (addr, task) = ah_cred_test_server::serve(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            state.clone(),
        )
        .await
        .expect("serve the fixture provider");
        Self {
            url: format!("http://{addr}"),
            state,
            task,
        }
    }

    fn calls(&self) -> BTreeMap<String, u64> {
        self.state.inference_calls()
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The real `llm-api-proxy proxy` server process.
struct ProxyProcess {
    url: String,
    stdout: PathBuf,
    _child: tokio::process::Child,
    client: reqwest::Client,
}

impl ProxyProcess {
    async fn start(dir: &Path) -> Self {
        let stdout = dir.join("proxy.stdout");
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
        // The proxy must not see the ambient Agent Harbor or provider
        // configuration of whoever runs the test.
        for (name, _) in std::env::vars_os() {
            if let Some(name) = name.to_str() {
                let ambient = ["AH_", "ANTHROPIC_", "OPENAI_", "CLAUDE", "CODEX_"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix));
                if ambient {
                    command.env_remove(name);
                }
            }
        }
        command
            .args([
                "proxy",
                "--port",
                "0",
                "--provider",
                "anthropic",
                "--api-key",
                "invented-unused-default-provider-key",
            ])
            .env("RUST_LOG", "info,llm_api_proxy=debug")
            .stdout(std::fs::File::create(&stdout).expect("proxy stdout file"))
            .stderr(std::fs::File::create(dir.join("proxy.stderr")).expect("proxy stderr file"))
            .kill_on_drop(true);
        let child = command.spawn().expect("start llm-api-proxy");
        let started = Instant::now();
        let port = loop {
            let announced = std::fs::read_to_string(&stdout).unwrap_or_default();
            if let Some(port) = announced.lines().find_map(|line| {
                line.split("[llm-api-proxy] Server listening on port ")
                    .nth(1)
                    .and_then(|port| port.trim().parse::<u16>().ok())
            }) {
                break port;
            }
            assert!(
                started.elapsed() < DEADLINE,
                "llm-api-proxy never announced its port"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        Self {
            url: format!("http://127.0.0.1:{port}"),
            stdout,
            _child: child,
            client: reqwest::Client::new(),
        }
    }

    /// `/prepare-session`; panics on a refused preparation.
    async fn prepare(&self, body: Value) {
        let answer: Value = self
            .client
            .post(format!("{}/prepare-session", self.url))
            .json(&body)
            .send()
            .await
            .expect("prepare-session")
            .json()
            .await
            .expect("prepare-session answer");
        assert!(
            answer.get("error").is_none(),
            "prepare-session refused: {answer}"
        );
    }

    /// One Anthropic Messages request of the session `session_key`; the
    /// status and the exact body bytes.
    async fn anthropic_turn(&self, session_key: &str) -> (u16, Vec<u8>) {
        let response = self
            .client
            .post(format!("{}/v1/messages", self.url))
            .header("x-api-key", session_key)
            .header("anthropic-version", "2023-06-01")
            .json(&json!({
                "model": "claude-fixture",
                "max_tokens": 16,
                "messages": [{"role": "user", "content": "hello"}]
            }))
            .send()
            .await
            .expect("messages through the proxy");
        let status = response.status().as_u16();
        (status, response.bytes().await.expect("body").to_vec())
    }

    /// One OpenAI Chat Completions request of the session `session_key`.
    async fn openai_turn(&self, session_key: &str) -> (u16, Vec<u8>) {
        let response = self
            .client
            .post(format!("{}/v1/chat/completions", self.url))
            .bearer_auth(session_key)
            .json(&json!({
                "model": "gpt-fixture",
                "messages": [{"role": "user", "content": "hello"}]
            }))
            .send()
            .await
            .expect("chat completions through the proxy");
        let status = response.status().as_u16();
        (status, response.bytes().await.expect("body").to_vec())
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.stdout).unwrap_or_default()
    }
}

/// A `/prepare-session` body as `ah agent start` sends it.
fn session(
    session_key: &str,
    provider: Value,
    // The agent in its `/prepare-session` (serde) spelling: `Claude`.
    agent: &str,
    account: &str,
    database: Option<&Path>,
    wait_out_secs: u64,
) -> Value {
    let provider_name = provider["name"].as_str().expect("provider name").to_string();
    let auto_switch = provider["alternate_credentials"]
        .as_array()
        .is_some_and(|alternates| !alternates.is_empty());
    json!({
        "api_key": session_key,
        "providers": [provider],
        "model_mappings": [],
        "default_provider": provider_name,
        "auto_switch_enabled": auto_switch,
        "rate_limit_wait_out": {
            "wait_out_session_limit_up_to_secs": wait_out_secs,
            "agent": agent,
        },
        "session_account_binding": {
            "database": database,
            "associated_account": account,
            "provider": provider_name,
            "device_id": DEVICE,
        },
    })
}

fn anthropic_provider(base_url: &str, credential: &str, alternates: Value) -> Value {
    json!({
        "name": "anthropic",
        "base_url": base_url,
        "headers": {"authorization": format!("Bearer {credential}")},
        "auth_mode": "o_auth_subscription",
        "alternate_credentials": alternates,
    })
}

// ---------------------------------------------------------------------------
// Reading the daemon database
// ---------------------------------------------------------------------------

async fn open_database(path: &Path) -> Database {
    Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .expect("open the daemon database")
}

/// Wait until `account`'s latest windows satisfy `done`, and return them.
async fn wait_for_windows(
    database: &Path,
    account: &str,
    done: impl Fn(&[LatestWindowRow]) -> bool,
) -> Vec<LatestWindowRow> {
    let started = Instant::now();
    loop {
        if database.exists() {
            let db = open_database(database).await;
            let rows = AccountLimitStore::new(db.pool())
                .latest_windows(DEFAULT_TENANT_ID, Some(account))
                .await
                .expect("read the latest windows");
            if done(&rows) {
                return rows;
            }
            assert!(
                started.elapsed() < DEADLINE,
                "{account}'s windows never reached the expected state: {rows:#?}"
            );
        } else {
            assert!(
                started.elapsed() < DEADLINE,
                "the proxy never created the daemon database {}",
                database.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn window<'a>(rows: &'a [LatestWindowRow], kind: WindowKind, scope: &str) -> &'a LatestWindowRow {
    rows.iter()
        .find(|row| row.values.window_kind == kind && row.values.scope == scope)
        .unwrap_or_else(|| panic!("no {kind}/{scope:?} window in {rows:#?}"))
}

fn has_kind(rows: &[LatestWindowRow], kind: WindowKind) -> bool {
    rows.iter().any(|row| row.values.window_kind == kind)
}

fn assert_close(actual: Option<f64>, expected: f64) {
    let actual = actual.expect("a used_percent");
    assert!(
        (actual - expected).abs() < 1e-6,
        "expected {expected}, got {actual}"
    );
}

/// The provenance every proxy-recorded row must carry.
fn assert_proxy_provenance(row: &LatestWindowRow, account: &str) {
    assert_eq!(row.values.account_id, account);
    assert_eq!(row.values.source, LimitSource::ProxyHeader);
    assert_eq!(row.values.device_id, DEVICE);
}

async fn history_len(database: &Path, account: &str, kind: WindowKind) -> usize {
    let db = open_database(database).await;
    AccountLimitStore::new(db.pool())
        .history(
            DEFAULT_TENANT_ID,
            WindowKey {
                account_id: account,
                window_kind: kind,
                scope: "",
            },
            None,
            100,
        )
        .await
        .expect("read history")
        .len()
}

/// No stored value may hold a credential the fixtures handed out.
async fn assert_no_credential_stored(database: &Path) {
    let db = open_database(database).await;
    let rows = AccountLimitStore::new(db.pool())
        .latest_windows(DEFAULT_TENANT_ID, None)
        .await
        .expect("read every window");
    let text = format!("{rows:?}");
    for credential in [
        CREDENTIAL_WORK_A,
        CREDENTIAL_WORK_B,
        CREDENTIAL_WORK_C,
        CREDENTIAL_WORK_M,
    ] {
        assert!(
            !text.contains(credential),
            "a stored row holds a credential"
        );
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// One 200 request per header family records the expected latest windows,
/// attributed to the bound account, with source `proxy_header`; a second
/// identical response only advances the latest row (deduplication).
#[tokio::test]
async fn e2e_proxy_records_limit_headers_on_successful_responses() {
    let dir = TestDir::new("successful");
    let database = dir.path().join("daemon.sqlite");
    let now = now_secs();
    let mut script = InferenceScript::default();
    script.by_credential.insert(
        CREDENTIAL_WORK_A.to_string(),
        InferenceReply::ok(unified_headers(&[
            UnifiedWindow {
                label: "5h",
                utilization: 0.72,
                reset_unix_secs: now + 3_600,
                status: "allowed",
            },
            UnifiedWindow {
                label: "7d",
                utilization: 0.31,
                reset_unix_secs: now + 3 * 86_400,
                status: "allowed",
            },
        ]))
        .for_account("work-a"),
    );
    script.by_credential.insert(
        CREDENTIAL_WORK_C.to_string(),
        InferenceReply::ok(codex_headers(&[
            CodexWindow {
                slot: "primary",
                used_percent: 42.0,
                window_minutes: 300,
                reset_unix_secs: now + 7_200,
            },
            CodexWindow {
                slot: "secondary",
                used_percent: 85.0,
                window_minutes: 10_080,
                reset_unix_secs: now + 5 * 86_400,
            },
        ]))
        .for_account("work-c"),
    );
    let provider = Provider::start(script).await;
    let proxy = ProxyProcess::start(dir.path()).await;

    // The Anthropic unified family, through a Claude subscription session.
    proxy
        .prepare(session(
            "session-key-claude",
            anthropic_provider(&provider.url, CREDENTIAL_WORK_A, json!([])),
            "Claude",
            "work-a",
            Some(&database),
            900,
        ))
        .await;
    let (status, _) = proxy.anthropic_turn("session-key-claude").await;
    assert_eq!(status, 200, "unexpected proxy answer (see the proxy log)");
    let claude = wait_for_windows(&database, "claude:work-a", |rows| {
        has_kind(rows, WindowKind::Rolling5h) && has_kind(rows, WindowKind::Weekly)
    })
    .await;
    let five_hour = window(&claude, WindowKind::Rolling5h, "");
    assert_proxy_provenance(five_hour, "claude:work-a");
    assert_close(five_hour.values.used_percent, 72.0);
    assert_eq!(five_hour.values.reset_at_ms, Some((now + 3_600) * 1_000));
    assert_eq!(five_hour.values.status, WindowStatus::Ok);
    assert_eq!(five_hour.values.limit_provider, LimitProvider::Anthropic);
    assert_eq!(
        five_hour.values.source_detail.as_deref(),
        Some("anthropic-ratelimit-unified")
    );
    let weekly = window(&claude, WindowKind::Weekly, "");
    assert_proxy_provenance(weekly, "claude:work-a");
    assert_close(weekly.values.used_percent, 31.0);

    // The same values again: the latest row's observation time advances and
    // history gains no row.
    let first_observed = five_hour.values.observed_at_ms;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let (status, _) = proxy.anthropic_turn("session-key-claude").await;
    assert_eq!(status, 200);
    wait_for_windows(&database, "claude:work-a", |rows| {
        rows.iter().any(|row| {
            row.values.window_kind == WindowKind::Rolling5h
                && row.values.observed_at_ms > first_observed
        })
    })
    .await;
    assert_eq!(
        history_len(&database, "claude:work-a", WindowKind::Rolling5h).await,
        1
    );

    // The Codex family, through a Codex session.
    proxy
        .prepare(session(
            "session-key-codex",
            json!({
                "name": "openai",
                "base_url": provider.url,
                "headers": {"authorization": format!("Bearer {CREDENTIAL_WORK_C}")},
                "auth_mode": "api_key",
            }),
            "Codex",
            "work-c",
            Some(&database),
            900,
        ))
        .await;
    let (status, _) = proxy.openai_turn("session-key-codex").await;
    assert_eq!(status, 200, "unexpected proxy answer (see the proxy log)");
    let codex = wait_for_windows(&database, "codex:work-c", |rows| {
        has_kind(rows, WindowKind::Rolling5h) && has_kind(rows, WindowKind::Weekly)
    })
    .await;
    let primary = window(&codex, WindowKind::Rolling5h, "");
    assert_proxy_provenance(primary, "codex:work-c");
    assert_close(primary.values.used_percent, 42.0);
    assert_eq!(primary.values.window_seconds, Some(18_000));
    assert_eq!(primary.values.reset_at_ms, Some((now + 7_200) * 1_000));
    // An API-key credential on the OpenAI family: the OpenAI API provider.
    assert_eq!(primary.values.limit_provider, LimitProvider::OpenAiApi);
    let secondary = window(&codex, WindowKind::Weekly, "");
    assert_close(secondary.values.used_percent, 85.0);
    assert_eq!(secondary.values.status, WindowStatus::Warning);
    assert_eq!(secondary.values.window_seconds, Some(604_800));

    assert_eq!(
        provider.calls(),
        BTreeMap::from([("work-a".to_string(), 2), ("work-c".to_string(), 1)])
    );
    assert_no_credential_stored(&database).await;
}

/// A session bound to work-a fails over to work-b on a 429. The 429's
/// headers are recorded under work-a (its 5-hour window limited), and the
/// next 200's under work-b, the account the proxy actually injected, not
/// the session's launch account.
#[tokio::test]
async fn e2e_proxy_records_failover_account_not_launch_account() {
    let dir = TestDir::new("failover");
    let database = dir.path().join("daemon.sqlite");
    let now = now_secs();
    let mut script = InferenceScript::default();
    script.by_credential.insert(
        CREDENTIAL_WORK_A.to_string(),
        InferenceReply::rate_limited(unified_headers(&[
            UnifiedWindow {
                label: "5h",
                utilization: 1.0,
                reset_unix_secs: now + 2 * 3_600,
                status: "rejected",
            },
            UnifiedWindow {
                label: "7d",
                utilization: 0.5,
                reset_unix_secs: now + 4 * 86_400,
                status: "allowed",
            },
        ]))
        .for_account("work-a"),
    );
    script.by_credential.insert(
        CREDENTIAL_WORK_B.to_string(),
        InferenceReply::ok(unified_headers(&[
            UnifiedWindow {
                label: "5h",
                utilization: 0.1,
                reset_unix_secs: now + 4 * 3_600,
                status: "allowed",
            },
            UnifiedWindow {
                label: "7d",
                utilization: 0.2,
                reset_unix_secs: now + 6 * 86_400,
                status: "allowed",
            },
        ]))
        .for_account("work-b"),
    );
    let provider = Provider::start(script).await;
    let proxy = ProxyProcess::start(dir.path()).await;
    proxy
        .prepare(session(
            "session-key-failover",
            anthropic_provider(
                &provider.url,
                CREDENTIAL_WORK_A,
                json!([{
                    "account_name": "work-b",
                    "headers": {"authorization": format!("Bearer {CREDENTIAL_WORK_B}")},
                    "priority": 1
                }]),
            ),
            "Claude",
            "work-a",
            Some(&database),
            // A zero wait-out threshold switches on any limit when a
            // permitted alternate exists.
            0,
        ))
        .await;

    let (status, _) = proxy.anthropic_turn("session-key-failover").await;
    assert_eq!(status, 200, "unexpected proxy answer (see the proxy log)");
    assert_eq!(
        provider.calls(),
        BTreeMap::from([("work-a".to_string(), 1), ("work-b".to_string(), 1)]),
        "the request must have failed over from work-a to work-b"
    );

    let work_b = wait_for_windows(&database, "claude:work-b", |rows| {
        has_kind(rows, WindowKind::Rolling5h) && has_kind(rows, WindowKind::Weekly)
    })
    .await;
    let b_five_hour = window(&work_b, WindowKind::Rolling5h, "");
    assert_proxy_provenance(b_five_hour, "claude:work-b");
    assert_close(b_five_hour.values.used_percent, 10.0);
    assert_eq!(b_five_hour.values.status, WindowStatus::Ok);

    let work_a = wait_for_windows(&database, "claude:work-a", |rows| {
        has_kind(rows, WindowKind::Rolling5h) && has_kind(rows, WindowKind::Weekly)
    })
    .await;
    let a_five_hour = window(&work_a, WindowKind::Rolling5h, "");
    assert_proxy_provenance(a_five_hour, "claude:work-a");
    assert_eq!(a_five_hour.values.status, WindowStatus::Limited);
    assert_eq!(
        a_five_hour.values.reset_at_ms,
        Some((now + 2 * 3_600) * 1_000)
    );
    assert_close(a_five_hour.values.used_percent, 100.0);
    // work-b's success left work-a's limited window alone.
    assert_close(
        window(&work_a, WindowKind::Weekly, "").values.used_percent,
        50.0,
    );
    assert_no_credential_stored(&database).await;
}

/// With a database path that cannot be created, every proxied response's
/// status and body are byte-identical to a session that records nothing.
#[tokio::test]
async fn e2e_proxy_request_unaffected_when_limit_sink_fails() {
    let dir = TestDir::new("sink-fails");
    // A regular file where the database's directory would be: opening the
    // database fails whoever runs the test, root included.
    let blocker = dir.path().join("not-a-directory");
    std::fs::write(&blocker, b"").expect("create the blocking file");
    let unwritable = blocker.join("daemon.sqlite");
    let now = now_secs();
    let mut script = InferenceScript::default();
    script.by_credential.insert(
        CREDENTIAL_WORK_A.to_string(),
        InferenceReply::ok(unified_headers(&[UnifiedWindow {
            label: "5h",
            utilization: 0.4,
            reset_unix_secs: now + 3_600,
            status: "allowed",
        }]))
        .for_account("work-a"),
    );
    script.by_credential.insert(
        CREDENTIAL_WORK_B.to_string(),
        InferenceReply::rate_limited(unified_headers(&[UnifiedWindow {
            label: "5h",
            utilization: 1.0,
            reset_unix_secs: now + 3_600,
            status: "rejected",
        }]))
        .for_account("work-b"),
    );
    // One fixture provider per account: the proxy shares one routing
    // configuration, credentials included, between non-switching sessions of
    // the same provider name and base URL (`SessionManager::calculate_config_hash`),
    // so two accounts on one base URL would present one credential.
    let providers = [
        Provider::start(script.clone()).await,
        Provider::start(script).await,
    ];
    let proxy = ProxyProcess::start(dir.path()).await;

    let mut answers = Vec::new();
    for (provider, (credential, account)) in providers
        .iter()
        .zip([(CREDENTIAL_WORK_A, "work-a"), (CREDENTIAL_WORK_B, "work-b")])
    {
        for (label, database) in [
            ("no-sink", None),
            ("failing-sink", Some(unwritable.as_path())),
        ] {
            let key = format!("session-key-{account}-{label}");
            proxy
                .prepare(session(
                    &key,
                    anthropic_provider(&provider.url, credential, json!([])),
                    "Claude",
                    account,
                    database,
                    900,
                ))
                .await;
            answers.push((account, label, proxy.anthropic_turn(&key).await));
        }
    }
    let [
        (_, _, ok_without),
        (_, _, ok_with),
        (_, _, limited_without),
        (_, _, limited_with),
    ] = <[_; 4]>::try_from(answers).expect("four answers");
    assert_eq!(
        providers[0].calls(),
        BTreeMap::from([("work-a".to_string(), 2)])
    );
    assert_eq!(
        providers[1].calls(),
        BTreeMap::from([("work-b".to_string(), 2)])
    );
    assert_eq!(
        ok_without.0, 200,
        "unexpected proxy answer (see the proxy log)"
    );
    assert_eq!(ok_with, ok_without, "the 200 changed when the sink failed");
    // The proxy answers an upstream error it does not handle with its own
    // error answer (whatever status that carries); the comparison below is
    // what matters, this only shows that the error path was taken.
    assert!(
        String::from_utf8_lossy(&limited_without.1).contains("429"),
        "the work-b answer is not the upstream 429 error (see the proxy log)"
    );
    assert_eq!(
        limited_with, limited_without,
        "the 429 changed when the sink failed"
    );

    // Vacuity guard: the sink was really attempted, and really failed.
    let started = Instant::now();
    while !proxy.log().contains("could not record the limit headers") {
        assert!(
            started.elapsed() < DEADLINE,
            "the failing sink was never attempted"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!unwritable.exists());
}

/// The raw TLS MITM path: the limit headers of HTTP/1.1 and HTTP/2
/// inference responses are recorded for the launcher's credentials account.
#[tokio::test]
async fn mitm_records_limit_headers_for_the_attributed_account() {
    use llm_api_proxy::account_limits::{AccountLimitRecorder, DaemonDatabaseSink};
    use llm_api_proxy::mitm::{
        AccountCacheCapture, CaptureAttribution, MitmRoute, TlsMitmConfig, TlsMitmProxy,
        generate_ca, write_ca_to_dir,
    };

    let dir = TestDir::new("mitm");
    let database = dir.path().join("daemon.sqlite");
    let now = now_secs();
    let reply = |utilization: f64| {
        let mut script = InferenceScript::default();
        script.by_credential.insert(
            CREDENTIAL_WORK_M.to_string(),
            InferenceReply::ok(unified_headers(&[UnifiedWindow {
                label: "5h",
                utilization,
                reset_unix_secs: now + 3_600,
                status: "allowed",
            }]))
            .for_account("work-m"),
        );
        script
    };
    let provider = Provider::start(reply(0.25)).await;

    let ca = generate_ca("al2-mitm-test-ca").expect("generate the MITM CA");
    let (ca_cert_path, ca_key_path) = write_ca_to_dir(&ca, dir.path()).expect("write the CA");
    let recorder = AccountLimitRecorder::new(
        Arc::new(DaemonDatabaseSink::new(
            database.clone(),
            DEFAULT_TENANT_ID.to_string(),
        )),
        ah_domain_types::AgentSoftware::Claude,
        DEVICE.to_string(),
    );
    let mitm = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen address"),
        ca_cert_path,
        ca_key_path,
        routes: std::collections::HashMap::from([(
            "api.anthropic.test".to_string(),
            MitmRoute {
                upstream_base_url: provider.url.clone(),
                custom_backend_base_url: None,
            },
        )]),
        upstream_ca_cert_path: None,
        enable_http2: true,
        capture_tx: None,
        event_tx: None,
        request_shield_runtime: None,
        response_rehydrator: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts: None,
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: CaptureAttribution {
            credential_account: Some("work-m".to_string()),
            ..CaptureAttribution::default()
        },
        account_cache: AccountCacheCapture {
            limits: Some(Arc::new(recorder)),
            ..AccountCacheCapture::default()
        },
        monitor_bootstrap: None,
        notification_injector: None,
        task_tracker: None,
    })
    .await
    .expect("bind the MITM");
    let mitm_addr = mitm.local_addr().expect("MITM address");
    let mitm_task = tokio::spawn(mitm.run());

    let client = |http1_only: bool| {
        let builder = reqwest::Client::builder()
            .use_rustls_tls()
            .tls_built_in_root_certs(false)
            .add_root_certificate(
                reqwest::Certificate::from_pem(ca.cert_pem.as_bytes()).expect("MITM root"),
            )
            .resolve("api.anthropic.test", mitm_addr);
        let builder = if http1_only {
            builder.http1_only()
        } else {
            builder
        };
        builder.build().expect("client")
    };
    let turn = |client: reqwest::Client| async move {
        client
            .post("https://api.anthropic.test/v1/messages")
            .bearer_auth(CREDENTIAL_WORK_M)
            .json(&json!({"model": "claude-fixture", "max_tokens": 16, "messages": []}))
            .send()
            .await
            .expect("request through the MITM")
    };

    let http1 = turn(client(true)).await;
    assert_eq!(http1.status(), 200);
    assert_eq!(http1.version(), reqwest::Version::HTTP_11);
    let rows = wait_for_windows(&database, "claude:work-m", |rows| {
        has_kind(rows, WindowKind::Rolling5h)
    })
    .await;
    let five_hour = window(&rows, WindowKind::Rolling5h, "");
    assert_proxy_provenance(five_hour, "claude:work-m");
    assert_close(five_hour.values.used_percent, 25.0);

    provider.state.set_inference_script(reply(0.5));
    let h2 = turn(client(false)).await;
    assert_eq!(h2.status(), 200);
    assert_eq!(h2.version(), reqwest::Version::HTTP_2);
    wait_for_windows(&database, "claude:work-m", |rows| {
        rows.iter().any(|row| {
            row.values.window_kind == WindowKind::Rolling5h && row.values.used_percent == Some(50.0)
        })
    })
    .await;
    // A changed value is history, not a refresh.
    assert_eq!(
        history_len(&database, "claude:work-m", WindowKind::Rolling5h).await,
        2
    );
    assert_no_credential_stored(&database).await;
    mitm_task.abort();
}
