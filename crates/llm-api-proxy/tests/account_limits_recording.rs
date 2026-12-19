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
//! The AL2b drain test runs the **real `llm-api-proxy raw-tls-mitm-launch`
//! process** around a stand-in agent, a short Python script, because a real
//! agent needs a real login; it speaks TLS to the launch's MITM as an agent
//! does, and exits right after its one response, which is the shape under
//! test.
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
            // SEC-897: this test's databases live in temp dirs.
            .arg("--session-path-root")
            .arg(std::env::temp_dir())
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
            client: reqwest::Client::builder()
                // Local server on 127.0.0.1: bypass any ambient HTTP(S)_PROXY.
                .no_proxy()
                .build()
                .expect("local test client"),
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
        // The subscription path is the one under test; it runs only under
        // the cloaking opt-in (ACS-M2, decision Q3).
        "cloaking": true,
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

// ---------------------------------------------------------------------------
// The raw TLS MITM listener
// ---------------------------------------------------------------------------

/// The real `TlsMitmProxy` listener (the one `raw-tls-mitm-launch` runs), in
/// process, routing `hosts` to the fixture provider and recording through a
/// daemon-database recorder for `agent`'s account `account`, as the launcher's
/// `--account-limits-*` and `--credential-account` flags configure it.
struct Mitm {
    addr: SocketAddr,
    ca_pem: String,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Mitm {
    async fn start(
        dir: &Path,
        provider_url: &str,
        hosts: &[&str],
        agent: ah_domain_types::AgentSoftware,
        account: &str,
        database: &Path,
    ) -> Self {
        use llm_api_proxy::account_limits::{AccountLimitRecorder, DaemonDatabaseSink};
        use llm_api_proxy::mitm::{
            AccountCacheCapture, CaptureAttribution, MitmRoute, TlsMitmConfig, TlsMitmProxy,
            generate_ca, write_ca_to_dir,
        };

        let ca_dir = dir.join(format!("ca-{agent}"));
        std::fs::create_dir_all(&ca_dir).expect("create the CA directory");
        let ca = generate_ca("al-mitm-test-ca").expect("generate the MITM CA");
        let (ca_cert_path, ca_key_path) = write_ca_to_dir(&ca, &ca_dir).expect("write the CA");
        let recorder = AccountLimitRecorder::new(
            Arc::new(DaemonDatabaseSink::new(
                database.to_path_buf(),
                DEFAULT_TENANT_ID.to_string(),
            )),
            agent,
            DEVICE.to_string(),
        );
        let routes = hosts
            .iter()
            .map(|host| {
                (
                    host.to_string(),
                    MitmRoute {
                        upstream_base_url: provider_url.to_string(),
                        custom_backend_base_url: None,
                    },
                )
            })
            .collect();
        let mitm = TlsMitmProxy::bind(TlsMitmConfig {
            listen_addr: "127.0.0.1:0".parse().expect("listen address"),
            ca_cert_path,
            ca_key_path,
            routes,
            upstream_ca_cert_path: None,
            enable_http2: true,
            capture_tx: None,
            event_tx: None,
            request_shield_runtime: None,
            response_rehydrator: None,
            telemetry: None,
            shield_event_tx: None,
            pattern_event_tx: None,
            allowlist: None,
            plaintext_artifacts: None,
            credential_broker: None,
            request_record_tee: None,
            capture_attribution: CaptureAttribution {
                credential_account: Some(account.to_string()),
                ..CaptureAttribution::default()
            },
            account_cache: AccountCacheCapture {
                limits: Some(Arc::new(recorder)),
                ..AccountCacheCapture::default()
            },
            monitor_bootstrap: None,
            spend_gate: None,
            notification_injector: None,
            task_tracker: None,
            collection_mode: None,
        })
        .await
        .expect("bind the MITM");
        let addr = mitm.local_addr().expect("MITM address");
        Self {
            addr,
            ca_pem: ca.cert_pem.clone(),
            task: tokio::spawn(mitm.run()),
        }
    }

    /// A client that trusts only this MITM's CA and resolves `host` to it, as
    /// an agent launched behind the MITM does.
    fn client(&self, host: &str, http1_only: bool) -> reqwest::Client {
        let builder = reqwest::Client::builder()
            // Connect straight to the local listener: an ambient HTTPS_PROXY must
            // not intercept the client.
            .no_proxy()
            .use_rustls_tls()
            .tls_built_in_root_certs(false)
            .add_root_certificate(
                reqwest::Certificate::from_pem(self.ca_pem.as_bytes()).expect("MITM root"),
            )
            .resolve(host, self.addr);
        let builder = if http1_only {
            builder.http1_only()
        } else {
            builder
        };
        builder.build().expect("client")
    }
}

impl Drop for Mitm {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The raw TLS MITM path: the limit headers of HTTP/1.1 and HTTP/2
/// inference responses are recorded for the launcher's credentials account.
#[tokio::test]
async fn mitm_records_limit_headers_for_the_attributed_account() {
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
    let mitm = Mitm::start(
        dir.path(),
        &provider.url,
        &["api.anthropic.test"],
        ah_domain_types::AgentSoftware::Claude,
        "work-m",
        &database,
    )
    .await;

    let turn = |client: reqwest::Client| async move {
        client
            .post("https://api.anthropic.test/v1/messages")
            .bearer_auth(CREDENTIAL_WORK_M)
            .json(&json!({"model": "claude-fixture", "max_tokens": 16, "messages": []}))
            .send()
            .await
            .expect("request through the MITM")
    };

    let http1 = turn(mitm.client("api.anthropic.test", true)).await;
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
    let h2 = turn(mitm.client("api.anthropic.test", false)).await;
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
}

// ---------------------------------------------------------------------------
// AL-INVALID-FIX: a refused credential records nothing
// ---------------------------------------------------------------------------

/// One reply of `status` for `credential`, carrying a
/// unified 5-hour window at `utilization`.
fn refusal_script(
    credential: &str,
    account: &str,
    status: u16,
    utilization: f64,
) -> InferenceScript {
    let mut reply = InferenceReply::ok(unified_headers(&[UnifiedWindow {
        label: "5h",
        utilization,
        reset_unix_secs: now_secs() + 3_600,
        status: "allowed",
    }]))
    .for_account(account);
    reply.status = status;
    let mut script = InferenceScript::default();
    script.by_credential.insert(credential.to_string(), reply);
    script
}

/// After the 200's row is in, the refusals' writes (spawned before the
/// 200's) would have landed too; a short grace covers a slow spawn.
async fn assert_only_the_accepted_reading(database: &Path, account: &str) {
    let rows = wait_for_windows(database, account, |rows| {
        has_kind(rows, WindowKind::Rolling5h)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_close(
        window(&rows, WindowKind::Rolling5h, "").values.used_percent,
        25.0,
    );
    assert_eq!(
        history_len(database, account, WindowKind::Rolling5h).await,
        1,
        "a 401 or 403 must record no window: a proxy_header row newer than an \
         invalid verdict is read as proof that the credential works"
    );
}

/// The raw TLS MITM path: a 401 and a 403 that carry limit headers record
/// nothing; the 200 after them records its window (positive control).
#[tokio::test]
async fn mitm_records_no_limit_headers_from_a_refused_credential() {
    let dir = TestDir::new("mitm-refused");
    let database = dir.path().join("daemon.sqlite");
    let provider = Provider::start(refusal_script(CREDENTIAL_WORK_M, "work-m", 401, 0.9)).await;
    let mitm = Mitm::start(
        dir.path(),
        &provider.url,
        &["api.anthropic.test"],
        ah_domain_types::AgentSoftware::Claude,
        "work-m",
        &database,
    )
    .await;
    let turn = || async {
        mitm.client("api.anthropic.test", true)
            .post("https://api.anthropic.test/v1/messages")
            .bearer_auth(CREDENTIAL_WORK_M)
            .json(&json!({"model": "claude-fixture", "max_tokens": 16, "messages": []}))
            .send()
            .await
            .expect("request through the MITM")
            .status()
            .as_u16()
    };

    assert_eq!(turn().await, 401);
    provider
        .state
        .set_inference_script(refusal_script(CREDENTIAL_WORK_M, "work-m", 403, 0.8));
    assert_eq!(turn().await, 403);
    provider
        .state
        .set_inference_script(refusal_script(CREDENTIAL_WORK_M, "work-m", 200, 0.25));
    assert_eq!(turn().await, 200);
    assert_only_the_accepted_reading(&database, "claude:work-m").await;
}

/// The base-URL proxy path: an upstream 401 that carries limit headers
/// records nothing; the 200 after it records its window.
#[tokio::test]
async fn e2e_proxy_records_no_limit_headers_from_a_refused_credential() {
    let dir = TestDir::new("refused");
    let database = dir.path().join("daemon.sqlite");
    let provider = Provider::start(refusal_script(CREDENTIAL_WORK_A, "work-a", 401, 0.9)).await;
    let proxy = ProxyProcess::start(dir.path()).await;
    proxy
        .prepare(session(
            "session-key-refused",
            anthropic_provider(&provider.url, CREDENTIAL_WORK_A, json!([])),
            "Claude",
            "work-a",
            Some(&database),
            900,
        ))
        .await;

    // The proxy answers an upstream error it does not handle with its own
    // error answer (whatever status that carries); this only shows that the
    // upstream 401 was the one answered.
    let (_, refused) = proxy.anthropic_turn("session-key-refused").await;
    assert!(
        String::from_utf8_lossy(&refused).contains("401"),
        "the answer is not the upstream 401 (see the proxy log)"
    );
    assert_eq!(
        provider.calls(),
        BTreeMap::from([("work-a".to_string(), 1)])
    );
    provider
        .state
        .set_inference_script(refusal_script(CREDENTIAL_WORK_A, "work-a", 200, 0.25));
    let (status, _) = proxy.anthropic_turn("session-key-refused").await;
    assert_eq!(status, 200, "unexpected proxy answer (see the proxy log)");
    assert_only_the_accepted_reading(&database, "claude:work-a").await;
}

// ---------------------------------------------------------------------------
// AL8: the agents' own usage calls
// ---------------------------------------------------------------------------

/// An invented credential of each usage-call account.
const CREDENTIAL_USAGE_CLAUDE: &str = "invented-oauth-credential-usage-claude";
const CREDENTIAL_USAGE_CODEX: &str = "invented-oauth-credential-usage-codex";
const CREDENTIAL_USAGE_GEMINI: &str = "invented-oauth-credential-usage-gemini";

/// The provenance every recorded usage-call row must carry.
fn assert_body_provenance(row: &LatestWindowRow, account: &str, path: &str) {
    assert_eq!(row.values.account_id, account);
    assert_eq!(row.values.source, LimitSource::ProxyBody);
    assert_eq!(row.values.source_detail.as_deref(), Some(path));
    assert_eq!(row.values.device_id, DEVICE);
}

/// The history length of one scoped window.
async fn scoped_history_len(
    database: &Path,
    account: &str,
    kind: WindowKind,
    scope: &str,
) -> usize {
    let db = open_database(database).await;
    AccountLimitStore::new(db.pool())
        .history(
            DEFAULT_TENANT_ID,
            WindowKey {
                account_id: account,
                window_kind: kind,
                scope,
            },
            None,
            100,
        )
        .await
        .expect("read history")
        .len()
}

/// No byte of the daemon database (its main file and write-ahead log) may
/// hold a marker string of the fixture bodies or a credential the client
/// presented: a body is parsed in memory and only derived window fields are
/// stored. Reports counts only, never the matching text.
fn assert_no_body_text_stored(database: &Path) {
    let mut stored = Vec::new();
    for suffix in ["", "-wal"] {
        let path = PathBuf::from(format!("{}{suffix}", database.display()));
        if let Ok(bytes) = std::fs::read(&path) {
            stored.extend_from_slice(&bytes);
        }
    }
    assert!(!stored.is_empty(), "the daemon database was never written");
    let needles = ah_cred_test_server::usage::USAGE_BODY_MARKERS.iter().copied().chain([
        CREDENTIAL_USAGE_CLAUDE,
        CREDENTIAL_USAGE_CODEX,
        CREDENTIAL_USAGE_GEMINI,
    ]);
    let found = needles
        .filter(|needle| stored.windows(needle.len()).any(|window| window == needle.as_bytes()))
        .count();
    assert_eq!(
        found, 0,
        "{found} fixture body marker(s) or credential(s) reached the daemon database"
    );
}

/// An agent-shaped client calls `/api/oauth/usage` (Claude Code's `/usage`,
/// gzip-encoded, HTTP/1.1), `/backend-api/wham/usage` (Codex's poll, HTTP/2)
/// and `retrieveUserQuota` (Gemini CLI's quota refresh, HTTP/2) through one
/// MITM capture listener per agent, against the usage fixtures. The agent
/// receives each body unchanged; the derived windows are recorded with
/// source `proxy_body`, attributed to the launcher's account; a drifted body
/// and a refused call record nothing; and the store holds none of the
/// fixture bodies' marker strings.
#[tokio::test]
async fn e2e_proxy_records_agent_usage_call_bodies() {
    use ah_cred_test_server::usage::{
        UsageFixture, UsageReply, UsageScript, anthropic_usage_body, chatgpt_usage_body,
        gemini_quota_body,
    };
    use ah_domain_types::AgentSoftware;
    use std::io::Read as _;

    const ANTHROPIC_HOST: &str = "api.anthropic.com";
    const CHATGPT_HOST: &str = "chatgpt.com";
    const GEMINI_HOST: &str = "cloudcode-pa.googleapis.com";

    let dir = TestDir::new("usage-bodies");
    let database = dir.path().join("daemon.sqlite");
    let provider = Provider::start(InferenceScript::default()).await;
    // Claude Code accepts compressed answers, so the provider sends one.
    provider.state.set_usage_script(UsageScript::default().with(
        UsageFixture::Anthropic,
        UsageReply::json(anthropic_usage_body()).gzipped(),
    ));
    let claude = Mitm::start(
        dir.path(),
        &provider.url,
        &[ANTHROPIC_HOST],
        AgentSoftware::Claude,
        "work-a",
        &database,
    )
    .await;
    let codex = Mitm::start(
        dir.path(),
        &provider.url,
        &[CHATGPT_HOST],
        AgentSoftware::Codex,
        "work-b",
        &database,
    )
    .await;
    let gemini = Mitm::start(
        dir.path(),
        &provider.url,
        &[GEMINI_HOST],
        AgentSoftware::Gemini,
        "work-c",
        &database,
    )
    .await;

    let claude_usage = |client: reqwest::Client| async move {
        client
            .get(format!(
                "https://{ANTHROPIC_HOST}/api/oauth/usage?at_wall=1&skip_spend=1"
            ))
            .bearer_auth(CREDENTIAL_USAGE_CLAUDE)
            .header("anthropic-beta", "oauth-2025-04-20")
            .header("accept-encoding", "gzip")
            .send()
            .await
            .expect("the Claude usage call through the MITM")
    };
    let codex_usage = |client: reqwest::Client| async move {
        client
            .get(format!("https://{CHATGPT_HOST}/backend-api/wham/usage"))
            .bearer_auth(CREDENTIAL_USAGE_CODEX)
            .header("chatgpt-account-id", "account-fixture-al8-0001")
            .send()
            .await
            .expect("the Codex usage call through the MITM")
    };
    let gemini_quota = |client: reqwest::Client, bearer: bool| async move {
        let request = client
            .post(format!(
                "https://{GEMINI_HOST}/v1internal:retrieveUserQuota"
            ))
            .json(&json!({"project": "fixture-project-al8"}));
        let request = if bearer {
            request.bearer_auth(CREDENTIAL_USAGE_GEMINI)
        } else {
            request
        };
        request.send().await.expect("the Gemini quota call through the MITM")
    };

    // Each agent receives its body unchanged.
    let response = claude_usage(claude.client(ANTHROPIC_HOST, true)).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.version(), reqwest::Version::HTTP_11);
    // The proxy's upstream client may itself decode a gzip answer before
    // relaying it (reqwest's `gzip` feature drops `Content-Encoding` when it
    // does); either way the agent must receive the provider's body.
    let gzip_relayed = response
        .headers()
        .get("content-encoding")
        .is_some_and(|coding| coding == "gzip");
    let received = response.bytes().await.expect("the Claude usage body");
    let mut decoded = String::new();
    if gzip_relayed {
        flate2::read::GzDecoder::new(&received[..])
            .read_to_string(&mut decoded)
            .expect("the agent receives the gzip body as sent");
    } else {
        decoded = String::from_utf8(received.to_vec()).expect("a UTF-8 body");
    }
    assert_eq!(
        serde_json::from_str::<Value>(&decoded).expect("json"),
        anthropic_usage_body()
    );
    let response = codex_usage(codex.client(CHATGPT_HOST, false)).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.version(), reqwest::Version::HTTP_2);
    assert_eq!(
        response.json::<Value>().await.expect("the Codex usage body"),
        chatgpt_usage_body()
    );
    let response = gemini_quota(gemini.client(GEMINI_HOST, false), true).await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Value>().await.expect("the Gemini quota body"),
        gemini_quota_body()
    );
    // Each call reached the provider exactly once.
    assert_eq!(
        provider.state.usage_calls(),
        BTreeMap::from([
            ("anthropic".to_string(), 1),
            ("chatgpt".to_string(), 1),
            ("gemini".to_string(), 1),
        ])
    );

    // Anthropic: rolling_5h, weekly, weekly/opus, weekly/sonnet, the
    // extra-usage balance ($20.00 monthly limit, $5.00 used) and the
    // 5-hour-limit marker, `present` (AL48).
    let rows = wait_for_windows(&database, "claude:work-a", |rows| rows.len() >= 6).await;
    assert_eq!(rows.len(), 6, "{rows:#?}");
    assert_eq!(
        window(
            &rows,
            WindowKind::Other,
            ah_account_limits::FIVE_HOUR_LIMIT_API_SCOPE
        )
        .values
        .label
        .as_deref(),
        Some("present")
    );
    for row in &rows {
        assert_body_provenance(row, "claude:work-a", "/api/oauth/usage");
        assert_eq!(row.values.limit_provider, LimitProvider::Anthropic);
    }
    let five_hour = window(&rows, WindowKind::Rolling5h, "");
    assert_close(five_hour.values.used_percent, 31.0);
    assert_eq!(
        five_hour.values.reset_at_ms,
        Some(1_792_681_200_000),
        "2026-10-22T15:00:00Z"
    );
    assert_close(
        window(&rows, WindowKind::Weekly, "").values.used_percent,
        58.0,
    );
    assert_close(
        window(&rows, WindowKind::Weekly, "opus").values.used_percent,
        12.0,
    );
    assert_close(
        window(&rows, WindowKind::Weekly, "sonnet").values.used_percent,
        44.0,
    );
    let extra_usage = window(&rows, WindowKind::Credits, "");
    assert_eq!(extra_usage.values.limit_value, Some(15.0));
    assert_eq!(extra_usage.values.unit.as_deref(), Some("usd"));
    assert_eq!(extra_usage.values.status, WindowStatus::Ok);

    // ChatGPT: primary, secondary, the codex_other limit and credits.
    let rows = wait_for_windows(&database, "codex:work-b", |rows| rows.len() >= 4).await;
    assert_eq!(rows.len(), 4, "{rows:#?}");
    for row in &rows {
        assert_body_provenance(row, "codex:work-b", "/backend-api/wham/usage");
        assert_eq!(row.values.limit_provider, LimitProvider::OpenAiChatgpt);
    }
    let primary = window(&rows, WindowKind::Rolling5h, "");
    assert_close(primary.values.used_percent, 23.0);
    assert_eq!(primary.values.reset_at_ms, Some(1_793_000_000_000));
    assert_eq!(primary.values.window_seconds, Some(18_000));
    assert_close(
        window(&rows, WindowKind::Weekly, "").values.used_percent,
        47.0,
    );
    let other = window(&rows, WindowKind::Rolling5h, "codex_other");
    assert_close(other.values.used_percent, 8.0);
    // Scoped by `metered_feature` (Codex's limit id), labelled by `limit_name`.
    assert_eq!(other.values.label.as_deref(), Some("Codex Other"));
    assert_eq!(
        window(&rows, WindowKind::Credits, "").values.limit_value,
        Some(12.5)
    );

    // Gemini: other/<modelId>/<tokenType>, used = (1 - remainingFraction) * 100.
    let rows = wait_for_windows(&database, "gemini:work-c", |rows| rows.len() >= 2).await;
    assert_eq!(rows.len(), 2, "{rows:#?}");
    for row in &rows {
        assert_body_provenance(row, "gemini:work-c", "/v1internal:retrieveUserQuota");
        assert_eq!(row.values.limit_provider, LimitProvider::GoogleCodeAssist);
    }
    let pro = window(&rows, WindowKind::Other, "gemini-2.5-pro/REQUESTS");
    assert_close(pro.values.used_percent, 20.0);
    assert_eq!(pro.values.limit_value, Some(100.0));
    assert_eq!(pro.values.used, Some(20.0));
    assert_eq!(pro.values.unit.as_deref(), Some("requests"));
    assert_close(
        window(&rows, WindowKind::Other, "gemini-2.5-flash/REQUESTS")
            .values
            .used_percent,
        65.0,
    );

    // A drifted body and a refused call record nothing. They are followed by
    // a changed reading on the same listener, so once that one has landed
    // anything the earlier calls had recorded would be in the history too.
    provider.state.set_usage_script(
        UsageScript::default().with(UsageFixture::Anthropic, UsageReply::drifted()),
    );
    let drifted = claude_usage(claude.client(ANTHROPIC_HOST, false)).await;
    assert_eq!(drifted.status(), 200);
    assert_eq!(
        drifted.json::<Value>().await.expect("the drifted body"),
        serde_json::from_str::<Value>(&UsageReply::drifted().body).expect("json")
    );
    let refused = gemini_quota(gemini.client(GEMINI_HOST, true), false).await;
    assert_eq!(refused.status(), 401);
    // A non-2xx answer is not read even when its body has the endpoint's
    // shape: a 403 carrying a well-formed quota body records nothing.
    let mut forbidden_quota = gemini_quota_body();
    forbidden_quota["buckets"][0]["remainingFraction"] = json!(0.1);
    provider.state.set_usage_script(UsageScript::default().with(
        UsageFixture::Gemini,
        UsageReply {
            status: 403,
            ..UsageReply::json(forbidden_quota)
        },
    ));
    assert_eq!(
        gemini_quota(gemini.client(GEMINI_HOST, false), true).await.status(),
        403
    );
    let mut changed = anthropic_usage_body();
    changed["five_hour"]["utilization"] = json!(77.0);
    changed["seven_day"] = Value::Null;
    let mut changed_quota = gemini_quota_body();
    changed_quota["buckets"][0]["remainingFraction"] = json!(0.5);
    provider.state.set_usage_script(
        UsageScript::default()
            .with(UsageFixture::Anthropic, UsageReply::json(changed))
            .with(UsageFixture::Gemini, UsageReply::json(changed_quota)),
    );
    assert_eq!(
        claude_usage(claude.client(ANTHROPIC_HOST, true)).await.status(),
        200
    );
    assert_eq!(
        gemini_quota(gemini.client(GEMINI_HOST, false), true).await.status(),
        200
    );
    wait_for_windows(&database, "gemini:work-c", |rows| {
        rows.iter().any(|row| {
            row.values.scope == "gemini-2.5-pro/REQUESTS" && row.values.used_percent == Some(50.0)
        })
    })
    .await;
    wait_for_windows(&database, "claude:work-a", |rows| {
        rows.iter().any(|row| {
            row.values.window_kind == WindowKind::Rolling5h && row.values.used_percent == Some(77.0)
        })
    })
    .await;
    assert_eq!(
        scoped_history_len(&database, "claude:work-a", WindowKind::Rolling5h, "").await,
        2
    );
    assert_eq!(
        scoped_history_len(&database, "claude:work-a", WindowKind::Weekly, "").await,
        1
    );
    assert_eq!(
        scoped_history_len(
            &database,
            "gemini:work-c",
            WindowKind::Other,
            "gemini-2.5-pro/REQUESTS"
        )
        .await,
        2,
        "the first and the last reading only: neither the 401 nor the 403 recorded"
    );
    assert_no_body_text_stored(&database);
}

/// AL27: Codex's own `wham/usage` call through the MITM listener records
/// the account's banked resets (`rate_limit_reset_credits.available_count`)
/// as the banked-reset row with `source = proxy_body`, beside the limits,
/// from the one call the agent made. The recorder adds no request header:
/// the provider receives no `x-openai-codex-luna-reserve` from a call that
/// carried none, and the agent's own header, when it sends one, passes
/// unchanged (the agent applies the reserve; the proxy only reads). A
/// reshaped member records the limits and leaves the stored count alone.
#[tokio::test]
async fn e2e_al27_proxy_records_banked_resets_and_never_adds_the_reserve_header() {
    use ah_account_limits::{RESET_CREDITS_SCOPE, RESET_CREDITS_UNIT};
    use ah_cred_test_server::usage::{
        UsageFixture, UsageReply, UsageScript, chatgpt_usage_body_with_reset_credits,
    };
    use ah_domain_types::AgentSoftware;

    const CHATGPT_HOST: &str = "chatgpt.com";
    const RESERVE_HEADER: &str = "x-openai-codex-luna-reserve";

    let dir = TestDir::new("banked-resets");
    let database = dir.path().join("daemon.sqlite");
    let provider = Provider::start(InferenceScript::default()).await;
    provider.state.set_usage_script(UsageScript::default().with(
        UsageFixture::Chatgpt,
        UsageReply::json(chatgpt_usage_body_with_reset_credits(
            json!({"available_count": 3}),
        )),
    ));
    let codex = Mitm::start(
        dir.path(),
        &provider.url,
        &[CHATGPT_HOST],
        AgentSoftware::Codex,
        "work-b",
        &database,
    )
    .await;
    let codex_usage = |client: reqwest::Client, reserve: bool| async move {
        let request = client
            .get(format!("https://{CHATGPT_HOST}/backend-api/wham/usage"))
            .bearer_auth(CREDENTIAL_USAGE_CODEX)
            .header("chatgpt-account-id", "account-fixture-al27-0001");
        let request = if reserve {
            request.header(RESERVE_HEADER, "1")
        } else {
            request
        };
        request.send().await.expect("the Codex usage call through the MITM")
    };
    let reserve_sent = || {
        provider
            .state
            .usage_request_headers(UsageFixture::Chatgpt)
            .expect("the fixture recorded the call")
            .iter()
            .any(|header| header.name == RESERVE_HEADER)
    };

    let response = codex_usage(codex.client(CHATGPT_HOST, false), false).await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Value>().await.expect("the body"),
        chatgpt_usage_body_with_reset_credits(json!({"available_count": 3})),
        "the agent receives the body unchanged"
    );
    assert!(!reserve_sent(), "the proxy added the reserve opt-in");
    assert_eq!(
        provider.state.usage_calls().get("chatgpt").copied(),
        Some(1),
        "no call of its own"
    );
    let rows = wait_for_windows(&database, "codex:work-b", |rows| rows.len() >= 5).await;
    assert_eq!(rows.len(), 5, "{rows:#?}");
    let banked = window(&rows, WindowKind::Credits, RESET_CREDITS_SCOPE);
    assert_body_provenance(banked, "codex:work-b", "/backend-api/wham/usage");
    assert_eq!(banked.values.limit_value, Some(3.0));
    assert_eq!(banked.values.unit.as_deref(), Some(RESET_CREDITS_UNIT));
    assert_eq!(banked.values.status, WindowStatus::Ok);

    // The agent's own opt-in is the agent's: it passes unchanged.
    assert_eq!(
        codex_usage(codex.client(CHATGPT_HOST, false), true).await.status(),
        200
    );
    assert!(reserve_sent(), "the agent's own header passes through");

    // A reshaped member: the changed limits are recorded, the count stays.
    let mut reshaped = chatgpt_usage_body_with_reset_credits(json!({"available_count": "3"}));
    reshaped["rate_limit"]["primary_window"]["used_percent"] = json!(61);
    provider.state.set_usage_script(
        UsageScript::default().with(UsageFixture::Chatgpt, UsageReply::json(reshaped)),
    );
    assert_eq!(
        codex_usage(codex.client(CHATGPT_HOST, false), false).await.status(),
        200
    );
    let rows = wait_for_windows(&database, "codex:work-b", |rows| {
        rows.iter().any(|row| {
            row.values.window_kind == WindowKind::Rolling5h
                && row.values.scope.is_empty()
                && row.values.used_percent == Some(61.0)
        })
    })
    .await;
    assert_eq!(
        window(&rows, WindowKind::Credits, RESET_CREDITS_SCOPE).values.limit_value,
        Some(3.0),
        "a reshaped member never overwrites the count"
    );
    assert_no_body_text_stored(&database);
}

/// AL27, Claude: Claude Code's own `/api/oauth/usage?at_wall=1&skip_spend=1`
/// call through the MITM listener records the account's limit reset from
/// the body's `juniper_tide` member (U: the Claude Code 2.1.300 bundle's
/// layout) as the banked-reset row: 0 usable now, the next availability as
/// its reset, `five_hour` cleared. Only the agent's one GET reaches the
/// provider: the recorder makes no request of its own, so it never claims a
/// reset (`POST …/reset_rate_limits`).
#[tokio::test]
async fn e2e_al27_proxy_records_a_claude_limit_reset_from_the_usage_body_and_claims_nothing() {
    use ah_account_limits::RESET_CREDITS_SCOPE;
    use ah_cred_test_server::usage::{
        UsageFixture, UsageReply, UsageScript, anthropic_usage_body_with_limit_resets,
    };
    use ah_domain_types::AgentSoftware;

    const ANTHROPIC_HOST: &str = "api.anthropic.com";
    let dir = TestDir::new("claude-limit-reset");
    let database = dir.path().join("daemon.sqlite");
    let provider = Provider::start(InferenceScript::default()).await;
    let body = anthropic_usage_body_with_limit_resets(
        "juniper_tide",
        json!({"eligible": true, "in_experiment": true, "arm": "reset",
            "available": false, "next_available_at": "2026-10-28T09:00:00Z",
            "resets_per_week": 1}),
    );
    provider.state.set_usage_script(
        UsageScript::default().with(UsageFixture::Anthropic, UsageReply::json(body.clone())),
    );
    let claude = Mitm::start(
        dir.path(),
        &provider.url,
        &[ANTHROPIC_HOST],
        AgentSoftware::Claude,
        "work-a",
        &database,
    )
    .await;
    let response = claude
        .client(ANTHROPIC_HOST, true)
        .get(format!(
            "https://{ANTHROPIC_HOST}/api/oauth/usage?at_wall=1&skip_spend=1"
        ))
        .bearer_auth(CREDENTIAL_USAGE_CLAUDE)
        .header("anthropic-beta", "oauth-2025-04-20")
        .send()
        .await
        .expect("the Claude usage call through the MITM");
    assert_eq!(response.status(), 200);
    assert_eq!(response.json::<Value>().await.expect("the body"), body);
    let rows = wait_for_windows(&database, "claude:work-a", |rows| {
        rows.iter().any(|row| row.values.scope == RESET_CREDITS_SCOPE)
    })
    .await;
    let reset = window(&rows, WindowKind::Credits, RESET_CREDITS_SCOPE);
    assert_body_provenance(reset, "claude:work-a", "/api/oauth/usage");
    assert_eq!(reset.values.limit_value, Some(0.0));
    assert_eq!(
        reset.values.reset_at_ms,
        Some(1_793_178_000_000),
        "2026-10-28T09:00:00Z"
    );
    assert_eq!(reset.values.label.as_deref(), Some("five_hour"));
    // The limits are read as before, and only the agent's call went out.
    assert!(rows.iter().any(|row| row.values.window_kind == WindowKind::Rolling5h));
    assert_eq!(
        provider.state.usage_calls(),
        BTreeMap::from([("anthropic".to_string(), 1)]),
        "no request of the recorder's own (no claim)"
    );
    assert_no_body_text_stored(&database);
}

// ---------------------------------------------------------------------------
// AL2b: a short `raw-tls-mitm-launch` session keeps its last write
// ---------------------------------------------------------------------------

/// The invented credential of the drained-launch account.
#[cfg(unix)]
const CREDENTIAL_WORK_DRAIN: &str = "invented-oauth-credential-work-drain";

/// The exit code the stand-in agent ends with: the launch must report it as
/// its own whatever the recorder does.
#[cfg(unix)]
const STAND_IN_EXIT_CODE: i32 = 7;

/// The stand-in agent of the drained-launch test: one inference request to
/// the MITM listener its `ANTHROPIC_BASE_URL` names (TLS server name and
/// `Host` `api.anthropic.test`, trusting the MITM CA from
/// `NODE_EXTRA_CA_CERTS`), then it writes the response's status line to
/// `argv[1]` and exits at once with [`STAND_IN_EXIT_CODE`] — the shape of an
/// operator's one-prompt `--non-interactive` session.
#[cfg(unix)]
const STAND_IN_AGENT_PY: &str = r#"
import json, os, socket, ssl, sys, urllib.parse
marker, token, code = sys.argv[1], sys.argv[2], int(sys.argv[3])
listener = urllib.parse.urlsplit(os.environ["ANTHROPIC_BASE_URL"])
context = ssl.create_default_context(cafile=os.environ["NODE_EXTRA_CA_CERTS"])
body = json.dumps({"model": "claude-fixture", "max_tokens": 16, "messages": []}).encode()
status = "no answer"
try:
    sock = socket.create_connection((listener.hostname, listener.port), timeout=30)
    with context.wrap_socket(sock, server_hostname="api.anthropic.test") as tls:
        tls.sendall((
            "POST /v1/messages HTTP/1.1\r\n"
            "Host: api.anthropic.test\r\n"
            "Authorization: Bearer " + token + "\r\n"
            "anthropic-version: 2023-06-01\r\n"
            "Content-Type: application/json\r\n"
            "Content-Length: " + str(len(body)) + "\r\n"
            "Connection: close\r\n\r\n").encode() + body)
        received = b""
        while True:
            chunk = tls.recv(65536)
            if not chunk:
                break
            received += chunk
    status = received.split(b"\r\n", 1)[0].decode("latin-1")
except Exception as error:
    status = type(error).__name__ + ": " + str(error)
with open(marker + ".env", "w") as f:
    f.write(json.dumps(sorted(k for k in os.environ if k.startswith("AH_ACCOUNT_LIMITS_INGEST"))))
with open(marker + ".tmp", "w") as f:
    f.write(status)
os.rename(marker + ".tmp", marker)
sys.exit(code)
"#;

/// One real `llm-api-proxy raw-tls-mitm-launch` of the stand-in agent, with
/// the limit recorder configured as `ah agent start` configures it (AL2b).
#[cfg(unix)]
struct DrainedLaunch {
    child: tokio::process::Child,
    /// Where the stand-in writes the status line of its one response, the
    /// moment before it exits.
    marker: PathBuf,
}

#[cfg(unix)]
impl DrainedLaunch {
    fn start(dir: &Path, provider_url: &str, database: &Path) -> Self {
        Self::start_with(
            dir,
            provider_url,
            &[format!("--account-limits-database={}", database.display())],
            &[],
            "work-drain",
            CREDENTIAL_WORK_DRAIN,
        )
    }

    /// The launch with the limit recorder's sink option `sink_args` (sink (a)
    /// or (b)), the extra wrapper environment `env`, attributing to
    /// `account`, whose `credential` the stand-in presents.
    fn start_with(
        dir: &Path,
        provider_url: &str,
        sink_args: &[String],
        env: &[(&str, String)],
        account: &str,
        credential: &str,
    ) -> Self {
        let script = dir.join("stand-in-agent.py");
        std::fs::write(&script, STAND_IN_AGENT_PY).expect("write the stand-in agent");
        let marker = dir.join("agent-finished");
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
        // The wrapper must not see the ambient Agent Harbor or provider
        // configuration of whoever runs the test (`AH_CREDENTIAL_ACCOUNT`
        // would name another account).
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
            .arg("raw-tls-mitm-launch")
            // A connect-redirect origin is required; nothing connects to it.
            .args(["--origin", "127.0.0.1:443"])
            .arg("--out-dir")
            .arg(dir.join("capture"))
            .args(["--route", &format!("api.anthropic.test={provider_url}")])
            .args(["--child-env-template", "ANTHROPIC_BASE_URL={mitm_url}"])
            .arg("--inject-node-extra-ca")
            .args(sink_args)
            .arg(format!("--account-limits-device-id={DEVICE}"))
            .arg("--account-limits-agent=claude")
            .arg(format!("--credential-account={account}"))
            .arg("--")
            .arg("python3")
            .arg(&script)
            .arg(&marker)
            .arg(credential)
            .arg(STAND_IN_EXIT_CODE.to_string())
            .envs(env.iter().map(|(name, value)| (*name, value.as_str())))
            .env("RUST_LOG", "info,llm_api_proxy=debug")
            .stdout(std::fs::File::create(dir.join("proxy.stdout")).expect("stdout file"))
            .stderr(std::fs::File::create(dir.join("proxy.stderr")).expect("stderr file"))
            .kill_on_drop(true);
        Self {
            child: command.spawn().expect("start raw-tls-mitm-launch"),
            marker,
        }
    }

    /// Wait for the stand-in's response; its status line.
    async fn agent_finished(&mut self) -> String {
        let started = Instant::now();
        loop {
            if let Ok(status) = std::fs::read_to_string(&self.marker) {
                return status;
            }
            if let Some(exit) = self.child.try_wait().expect("poll the launch") {
                panic!("the launch exited ({exit}) before its agent answered");
            }
            assert!(
                started.elapsed() < DEADLINE,
                "the stand-in agent never finished"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn exit_code(&mut self) -> Option<i32> {
        tokio::time::timeout(DEADLINE, self.child.wait())
            .await
            .expect("the launch exits")
            .expect("wait for the launch")
            .code()
    }
}

/// Hold the daemon database's write lock (`BEGIN EXCLUSIVE`) until dropped
/// or [`WriteLock::release`]d: the recorder's write then waits on
/// `busy_timeout`, deterministically, for as long as the test chooses.
#[cfg(unix)]
struct WriteLock(Option<sqlx::SqliteConnection>);

#[cfg(unix)]
impl WriteLock {
    async fn take(database: &Path) -> Self {
        use sqlx::Connection as _;
        let mut connection =
            sqlx::SqliteConnection::connect(&format!("sqlite:{}", database.display()))
                .await
                .expect("connect to the daemon database");
        sqlx::query("BEGIN EXCLUSIVE")
            .execute(&mut connection)
            .await
            .expect("take the write lock");
        Self(Some(connection))
    }

    async fn release(mut self) {
        use sqlx::Connection as _;
        let mut connection = self.0.take().expect("held");
        sqlx::query("ROLLBACK")
            .execute(&mut connection)
            .await
            .expect("release the write lock");
        connection.close().await.expect("close the lock connection");
    }
}

/// Milestone AL2b, residual risk of AL2's fire-and-forget writes: a
/// `raw-tls-mitm-launch` whose agent exits right after its one response (an
/// operator's `--non-interactive` one-prompt session) still records that
/// response's limit headers, because the launch drains the recorder's
/// outstanding write before it exits — and the drain is bounded, so a
/// database that stays locked cannot hold the agent's exit.
///
/// The test holds the daemon database's write lock while the agent runs, so
/// the response's write is still waiting when the agent exits. Released
/// 500 ms after the agent finished, the launch must still be running
/// (draining) and the row must land; without the drain the launch has
/// already exited and the write is gone. Held for good, the launch must
/// exit within the drain bound with the agent's own exit code, and nothing
/// is written. All names and credentials are invented.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raw_mitm_launch_drains_the_last_limit_write_before_it_exits() {
    let dir = TestDir::new("drain");
    let database = dir.path().join("daemon.sqlite");
    drop(open_database(&database).await);
    let now = now_secs();
    let mut script = InferenceScript::default();
    script.by_credential.insert(
        CREDENTIAL_WORK_DRAIN.to_string(),
        InferenceReply::ok(unified_headers(&[UnifiedWindow {
            label: "5h",
            utilization: 0.42,
            reset_unix_secs: now + 3_600,
            status: "allowed",
        }]))
        .for_account("work-drain"),
    );
    let provider = Provider::start(script).await;
    let account = "claude:work-drain";
    let rows = |database: PathBuf| async move {
        let db = open_database(&database).await;
        AccountLimitStore::new(db.pool())
            .latest_windows(DEFAULT_TENANT_ID, Some(account))
            .await
            .expect("read the latest windows")
    };

    // ---- the lock is released while the launch drains: the write lands ----
    let first = dir.path().join("released");
    std::fs::create_dir_all(&first).expect("create the run directory");
    let lock = WriteLock::take(&database).await;
    let mut launch = DrainedLaunch::start(&first, &provider.url, &database);
    let status = launch.agent_finished().await;
    assert!(
        status.contains(" 200 "),
        "the agent's request succeeded: {status}"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        launch.child.try_wait().expect("poll the launch").is_none(),
        "500 ms after its agent exited, the launch is still waiting for the locked write \
         (without the drain it has exited and the write is lost)"
    );
    lock.release().await;
    assert_eq!(
        launch.exit_code().await,
        Some(STAND_IN_EXIT_CODE),
        "the launch exits with its agent's exit code"
    );
    let recorded = rows(database.clone()).await;
    let five_hour = window(&recorded, WindowKind::Rolling5h, "");
    assert_proxy_provenance(five_hour, account);
    assert_close(five_hour.values.used_percent, 42.0);
    assert_eq!(provider.calls().get("work-drain"), Some(&1));

    // ---- the lock is held for good: the drain gives up after its bound ----
    let second = dir.path().join("held");
    std::fs::create_dir_all(&second).expect("create the run directory");
    let history_before = history_len(&database, account, WindowKind::Rolling5h).await;
    provider.state.set_inference_script({
        let mut script = InferenceScript::default();
        script.by_credential.insert(
            CREDENTIAL_WORK_DRAIN.to_string(),
            InferenceReply::ok(unified_headers(&[UnifiedWindow {
                label: "5h",
                utilization: 0.77,
                reset_unix_secs: now + 3_600,
                status: "allowed",
            }]))
            .for_account("work-drain"),
        );
        script
    });
    let lock = WriteLock::take(&database).await;
    let mut launch = DrainedLaunch::start(&second, &provider.url, &database);
    let status = launch.agent_finished().await;
    assert!(
        status.contains(" 200 "),
        "the agent's request succeeded: {status}"
    );
    let finished = Instant::now();
    let exit_code = launch.exit_code().await;
    let held_for = finished.elapsed();
    assert_eq!(exit_code, Some(STAND_IN_EXIT_CODE));
    // The drain bound is 2 s; the rest is the slack of a loaded machine. A
    // drain without a bound waits out SQLite's 60 s busy timeout.
    assert!(
        held_for < Duration::from_secs(12),
        "a locked database held the launch's exit for {held_for:?}"
    );
    lock.release().await;
    assert_eq!(
        history_len(&database, account, WindowKind::Rolling5h).await,
        history_before,
        "the write the bound cut off is lost, not left running"
    );
    let stored = format!("{:?}", rows(database.clone()).await);
    assert!(
        !stored.contains(CREDENTIAL_WORK_DRAIN),
        "a stored row holds a credential"
    );
}

// ---------------------------------------------------------------------------
// AL15: sink (b), the buffer flushed to the daemon's session listener
// ---------------------------------------------------------------------------

/// The invented credential of the ingest account.
#[cfg(unix)]
const CREDENTIAL_WORK_INGEST: &str = "invented-oauth-credential-work-ingest";

/// The daemon's own device id in the ingest test: the device a session
/// token's observations are stored under, whatever the wrapper was told.
const DAEMON_DEVICE: &str = "device-test-al15-daemon";

/// A real daemon REST server, in process, serving its token-only session
/// listener (`BoundServer::with_session_listener`, as `ah daemon` serves
/// it), over a SQLite daemon database at `database`.
struct Daemon {
    session_url: String,
    sdk_tokens: std::sync::Arc<ah_rest_server::sdk_auth::SdkTokenIssuer>,
    task: tokio::task::JoinHandle<()>,
}

impl Daemon {
    async fn start(database: &Path) -> Self {
        let config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: database.to_string_lossy().to_string(),
            recordings_dir: Some(database.with_file_name("recordings")),
            account_limits_device_id: Some(DAEMON_DEVICE.to_string()),
            ..ah_rest_server::ServerConfig::default()
        };
        let deps =
            ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config.clone())
                .await
                .expect("daemon dependencies");
        let (state, _abort) = deps.into_state_with_abort_handles();
        let sdk_tokens = std::sync::Arc::clone(&state.sdk_tokens);
        let server = ah_rest_server::Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let session_url = format!("http://{}/api/v1", listener.local_addr().expect("addr"));
        let bound = bound.with_session_listener(listener);
        let task = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        Self {
            session_url,
            sdk_tokens,
            task,
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// AL15 (and AL2c's wrapper half): a real `raw-tls-mitm-launch` given
/// `--account-limits-ingest` and no database records the unified limit
/// headers of its agent's response through the daemon's token-only session
/// listener, with a limit-ingest token the daemon's own issuer minted: the
/// window lands in the daemon store under the daemon's device. The agent
/// never sees the two ingest variables. With the listener down, the agent's
/// response and the launch's exit code are unchanged, and nothing is stored.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_proxy_buffer_sink_flushes_to_session_listener() {
    let dir = TestDir::new("ingest");
    let database = dir.path().join("daemon.sqlite");
    let now = now_secs();
    let script = |utilization: f64| {
        let mut script = InferenceScript::default();
        script.by_credential.insert(
            CREDENTIAL_WORK_INGEST.to_string(),
            InferenceReply::ok(unified_headers(&[UnifiedWindow {
                label: "5h",
                utilization,
                reset_unix_secs: now + 3_600,
                status: "allowed",
            }]))
            .for_account("work-ingest"),
        );
        script
    };
    let provider = Provider::start(script(0.31)).await;
    let daemon = Daemon::start(&database).await;
    let account = "claude:work-ingest";
    let token = daemon
        .sdk_tokens
        .mint_limit_ingest_token(
            "agent-start-al15-ingest",
            &[account.to_string()],
            ah_rest_server::sdk_auth::LimitIngestBinding::Detached,
        )
        .expect("mint a limit-ingest token")
        .token;
    let ingest = |url: &str| {
        vec![
            (
                ah_rest_api_contract::ACCOUNT_LIMITS_INGEST_URL_ENV,
                url.to_string(),
            ),
            (
                ah_rest_api_contract::ACCOUNT_LIMITS_INGEST_TOKEN_ENV,
                token.clone(),
            ),
        ]
    };
    let sink = ["--account-limits-ingest".to_string()];

    // ---- the listener is up: the window reaches the daemon store ----
    let first = dir.path().join("up");
    std::fs::create_dir_all(&first).expect("create the run directory");
    let mut launch = DrainedLaunch::start_with(
        &first,
        &provider.url,
        &sink,
        &ingest(&daemon.session_url),
        "work-ingest",
        CREDENTIAL_WORK_INGEST,
    );
    let status = launch.agent_finished().await;
    assert!(
        status.contains(" 200 "),
        "the agent's request succeeded: {status}"
    );
    assert_eq!(launch.exit_code().await, Some(STAND_IN_EXIT_CODE));
    let seen: Vec<String> = serde_json::from_str(
        &std::fs::read_to_string(first.join("agent-finished.env")).expect("the agent's env"),
    )
    .expect("json");
    assert!(
        seen.is_empty(),
        "the agent inherited the ingest capability: {seen:?}"
    );
    let rows = wait_for_windows(&database, account, |rows| {
        has_kind(rows, WindowKind::Rolling5h)
    })
    .await;
    let five_hour = window(&rows, WindowKind::Rolling5h, "");
    assert_close(five_hour.values.used_percent, 31.0);
    assert_eq!(five_hour.values.source, LimitSource::ProxyHeader);
    assert_eq!(
        five_hour.values.device_id, DAEMON_DEVICE,
        "the daemon stamps its own device, not the one the wrapper was told"
    );
    assert_eq!(provider.calls().get("work-ingest"), Some(&1));

    // ---- the listener is down: the agent is unaffected, nothing lands ----
    let history_before = history_len(&database, account, WindowKind::Rolling5h).await;
    provider.state.set_inference_script(script(0.66));
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        drop(listener);
        format!("http://127.0.0.1:{port}/api/v1")
    };
    let second = dir.path().join("down");
    std::fs::create_dir_all(&second).expect("create the run directory");
    let mut launch = DrainedLaunch::start_with(
        &second,
        &provider.url,
        &sink,
        &ingest(&closed),
        "work-ingest",
        CREDENTIAL_WORK_INGEST,
    );
    let status = launch.agent_finished().await;
    assert!(
        status.contains(" 200 "),
        "the response is unaffected: {status}"
    );
    assert_eq!(launch.exit_code().await, Some(STAND_IN_EXIT_CODE));
    assert_eq!(
        provider.calls().get("work-ingest"),
        Some(&1),
        "the second script counts afresh"
    );
    assert_eq!(
        history_len(&database, account, WindowKind::Rolling5h).await,
        history_before,
        "nothing reached the store while the listener was down"
    );
    assert_no_credential_stored(&database).await;
}

/// Sink (b) against the real daemon's session listener: a batch the daemon
/// refuses for good does not block the session's later observations. The
/// token names `claude:work-ingest`; an observation for another account is
/// refused (`403`, the account is not the session's), and the next
/// observation, for the token's own account, still reaches the daemon store.
/// Kept at the head of the buffer, the refused batch would be posted (and
/// refused) again with every later one until the buffer overflowed, so the
/// session would record nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ingest_buffer_sink_drops_a_refused_batch_and_keeps_recording() {
    use llm_api_proxy::account_limits::{AccountLimitSink as _, IngestBufferSink};
    let dir = TestDir::new("ingest-refused");
    let database = dir.path().join("daemon.sqlite");
    let daemon = Daemon::start(&database).await;
    let account = "claude:work-ingest";
    let token = daemon
        .sdk_tokens
        .mint_limit_ingest_token(
            "agent-start-al15-refused",
            &[account.to_string()],
            ah_rest_server::sdk_auth::LimitIngestBinding::Detached,
        )
        .expect("mint a limit-ingest token")
        .token;
    let sink = IngestBufferSink::new(&daemon.session_url, token, 100).expect("the sink");
    let observed_at = now_secs() * 1_000;
    let observation =
        |account_id: &str, used_percent: f64, salt: u8| ah_account_limits::WindowObservation {
            values: ah_account_limits::WindowValues {
                account_id: account_id.to_string(),
                agent: "claude".to_string(),
                limit_provider: LimitProvider::Anthropic,
                window_kind: WindowKind::Rolling5h,
                scope: String::new(),
                label: Some("5h".to_string()),
                used_percent: Some(used_percent),
                used: None,
                limit_value: None,
                unit: None,
                status: WindowStatus::Ok,
                reset_at_ms: Some(observed_at + 3_600_000),
                window_seconds: Some(18_000),
                observed_at_ms: observed_at,
                source: LimitSource::ProxyHeader,
                source_detail: Some("anthropic-ratelimit-unified".to_string()),
                device_id: DEVICE.to_string(),
                observation_id: ah_account_limits::ObservationId::derived(observed_at, &[salt]),
            },
            observed_at_raw_ms: observed_at,
            reset_basis: ah_account_limits::ResetBasis::Absolute,
        };

    let refused = sink
        .record(vec![observation("claude:work-not-the-sessions", 40.0, 1)])
        .await
        .expect_err("the daemon refuses an account the token does not name");
    assert!(refused.to_string().contains("403"), "{refused:#}");
    assert_eq!(
        (sink.pending(), sink.rejected(), sink.dropped()),
        (0, 1, 0),
        "the refused batch is dropped and counted, not kept"
    );

    sink.record(vec![observation(account, 52.0, 2)])
        .await
        .expect("the next batch is acknowledged");
    assert_eq!(sink.pending(), 0);
    let rows = wait_for_windows(&database, account, |rows| {
        has_kind(rows, WindowKind::Rolling5h)
    })
    .await;
    assert_close(
        window(&rows, WindowKind::Rolling5h, "").values.used_percent,
        52.0,
    );
    assert_no_credential_stored(&database).await;
}
