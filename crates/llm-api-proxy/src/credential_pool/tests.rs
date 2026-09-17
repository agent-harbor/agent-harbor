// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic admission tests plus real HTTP holder/pool regressions.

use super::*;
use axum::http::Request;
use tower::ServiceExt;

struct TestLog {
    file: Mutex<File>,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Arc<Self> {
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("credential-pool-{name}-"))
            .suffix(".log")
            .tempfile()
            .expect("create unique log")
            .keep()
            .expect("retain test log");
        Arc::new(Self {
            file: Mutex::new(file),
            path,
        })
    }

    fn record(&self, value: impl std::fmt::Debug) {
        writeln!(self.file.lock().expect("log lock"), "{value:?}").expect("write test output");
    }

    fn report_failure(&self) {
        // Failure reporting runs during unwinding; a closed stderr must not
        // cause a second panic and hide the original test failure.
        let _ = writeln!(
            std::io::stderr().lock(),
            "Test log: {} ({} bytes)",
            self.path.display(),
            std::fs::metadata(&self.path).map_or(0, |m| m.len())
        );
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.report_failure();
        }
    }
}

struct Fixture {
    directory: tempfile::TempDir,
    config: PoolConfig,
    log: Arc<TestLog>,
}

fn secret(directory: &Path, name: &str) -> PathBuf {
    let path = directory.join(name);
    std::fs::write(&path, format!("{name}-{}", "x".repeat(40))).expect("write fake key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .expect("private key");
    }
    path
}

impl Fixture {
    fn new(name: &str) -> Self {
        let log = TestLog::new(name);
        let directory = tempfile::tempdir().expect("fixture dir");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
                .expect("private state dir");
        }
        let members = ["alice", "bob"]
            .into_iter()
            .map(|id| PoolMember {
                id: id.into(),
                token_file: secret(directory.path(), id),
                personal_account: Some(format!("{id}-account")),
                max_borrowed_requests: Some(4),
                max_borrowed_tokens: None,
                max_concurrent_borrowed: None,
            })
            .collect();
        let accounts = ["alice", "bob"]
            .into_iter()
            .enumerate()
            .map(|(i, id)| PoolAccount {
                id: format!("{id}-account"),
                owner: id.into(),
                responses_url: format!("http://127.0.0.1:{}/v1/responses", 19000 + i),
                holder_token_file: secret(directory.path(), &format!("{id}-holder")),
                shared_with: vec![if id == "alice" { "bob" } else { "alice" }.into()],
                max_concurrent_requests: 2,
                owner_reserved_slots: 1,
                max_shared_requests: Some(4),
                max_shared_tokens: None,
                max_shared_threads: None,
            })
            .collect();
        let config = PoolConfig {
            state_file: directory.path().join("usage.json"),
            models: vec!["codex-test".into()],
            members,
            accounts,
            budget_window_seconds: 3600,
            quota_probe_seconds: 60,
            request_timeout_seconds: 10,
            usage_weights: UsageWeights::default(),
            // Most tests pin down admission itself, so a busy slot or an
            // unreachable holder is refused at once here; the tests of waiting
            // opt in.
            admission_wait_seconds: 0,
            unreachable_wait_seconds: 0,
        };
        Self {
            directory,
            config,
            log,
        }
    }

    fn open(&self) -> Arc<CredentialPool> {
        let pool = CredentialPool::open(self.config.clone()).expect("open pool");
        self.log.record("opened pool");
        pool
    }

    fn acquire(&self, pool: &Arc<CredentialPool>, member: usize, now: u64) -> Option<Lease> {
        let snapshot = pool.snapshot().expect("policy snapshot");
        let result = leased(
            pool.acquire(
                &snapshot,
                member,
                &Attempts {
                    tried: &HashSet::new(),
                    unreachable: &HashSet::new(),
                    probe: false,
                },
                true,
                None,
                now,
            )
            .expect("admission"),
        );
        self.log.record((
            "admission",
            member,
            now,
            result.as_ref().map(|l| (l.account_id.clone(), l.borrowed)),
        ));
        result
    }
}

/// The lease an admission check granted, if any.
fn leased(admission: Admission) -> Option<Lease> {
    match admission {
        Admission::Leased(lease) => Some(lease),
        Admission::Unavailable(_) => None,
    }
}

/// What stood in the way, when an admission check granted nothing.
fn obstacles(admission: Admission) -> Vec<Obstacle> {
    match admission {
        Admission::Leased(lease) => panic!("expected no admission, got {}", lease.account_id),
        Admission::Unavailable(obstacles) => obstacles,
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Async fixture servers can retain the log Arc until their task is
        // cancelled. Report from the test's own unwinding thread as well.
        if std::thread::panicking() {
            self.log.report_failure();
        }
    }
}

#[test]
fn pool_personal_first_reserve_and_reset() {
    let f = Fixture::new("personal-first");
    let pool = f.open();
    let first = f.acquire(&pool, 0, 1000).expect("personal");
    assert_eq!(first.account_id, "alice-account");
    assert!(!first.borrowed);
    drop(first);
    pool.mark_exhausted("alice-account", 1100).expect("quota fault");
    let borrowed = f.acquire(&pool, 0, 1000).expect("overflow");
    assert_eq!(borrowed.account_id, "bob-account");
    assert!(borrowed.borrowed);
    // Borrowers cannot take Bob's reserved slot, but Bob still can.
    assert!(f.acquire(&pool, 0, 1000).is_none());
    let owner = f.acquire(&pool, 1, 1000).expect("reserved owner slot");
    assert_eq!(owner.account_id, "bob-account");
    drop(owner);
    drop(borrowed);
    assert_eq!(
        f.acquire(&pool, 0, 1100).expect("personal reset").account_id,
        "alice-account"
    );
}

#[test]
fn pool_busy_personal_account_does_not_spend_shared_quota() {
    let f = Fixture::new("busy-owner");
    let pool = f.open();
    let first = f.acquire(&pool, 0, 1000).expect("first slot");
    let second = f.acquire(&pool, 0, 1000).expect("second slot");
    assert!(f.acquire(&pool, 0, 1000).is_none());
    assert!(pool.runtime.lock().expect("state").ledger.borrowers.is_empty());
    drop((first, second));
    assert!(f.acquire(&pool, 0, 1000).is_some());
}

#[test]
fn pool_private_accounts_and_borrowing_opt_out_are_enforced() {
    let mut f = Fixture::new("sharing-consent");
    f.config.accounts[1].shared_with.clear();
    let pool = f.open();
    pool.mark_exhausted("alice-account", 2000).expect("exhaust");
    assert!(f.acquire(&pool, 0, 1000).is_none());
    drop(pool);
    f.config.accounts[1].shared_with.push("alice".into());
    f.config.members[0].max_borrowed_requests = Some(0);
    let pool = f.open();
    assert!(f.acquire(&pool, 0, 1000).is_none());
}

#[test]
fn pool_budgets_survive_restart_and_clock_rollback() {
    let mut f = Fixture::new("durable-budget");
    f.config.members[0].max_borrowed_requests = Some(1);
    let pool = f.open();
    pool.mark_exhausted("alice-account", 9000).expect("quota fault");
    drop(f.acquire(&pool, 0, 4000).expect("borrow once"));
    drop(pool);
    let pool = f.open();
    assert!(f.acquire(&pool, 0, 4000).is_none());
    assert!(f.acquire(&pool, 0, 1000).is_none());
    drop(f.acquire(&pool, 0, 7200).expect("next budget window"));
    assert!(f.acquire(&pool, 0, 7200).is_none());
}

#[test]
fn pool_account_sharing_budget_is_separate_from_owner_use() {
    let mut f = Fixture::new("shared-budget");
    f.config.accounts[1].max_shared_requests = Some(1);
    let pool = f.open();
    pool.mark_exhausted("alice-account", 2000).expect("quota fault");
    drop(f.acquire(&pool, 0, 1000).expect("borrow once"));
    assert!(f.acquire(&pool, 0, 1000).is_none());
    drop(f.acquire(&pool, 1, 1000).expect("owner unaffected by sharing budget"));
}

#[test]
fn pool_concurrent_sessions_share_one_atomic_admission_limit() {
    let f = Fixture::new("concurrent-admission");
    let pool = f.open();
    pool.mark_exhausted("alice-account", 2000).expect("quota fault");
    let workers: Vec<_> = (0..12)
        .map(|_| {
            let pool = pool.clone();
            std::thread::spawn(move || {
                let snapshot = pool.snapshot().expect("policy snapshot");
                pool.acquire(
                    &snapshot,
                    0,
                    &Attempts {
                        tried: &HashSet::new(),
                        unreachable: &HashSet::new(),
                        probe: false,
                    },
                    true,
                    None,
                    1000,
                )
            })
        })
        .collect();
    // Keep all admitted leases alive until every worker has returned.
    let leases: Vec<_> = workers
        .into_iter()
        .map(|worker| leased(worker.join().expect("worker").expect("admission")))
        .collect();
    let admitted = leases.iter().filter(|lease| lease.is_some()).count();
    f.log.record(("simultaneous admitted borrowers", admitted));
    assert_eq!(admitted, 1);
    assert_eq!(
        pool.runtime.lock().expect("state").ledger.borrowers["alice"],
        1
    );
    drop(leases);
    assert!(f.acquire(&pool, 0, 1000).is_some());
}

#[test]
fn pool_persistence_failure_closes_further_admission() {
    let f = Fixture::new("persistence-failure");
    let pool = f.open();
    // Replacing the ledger destination with a directory makes atomic publication
    // fail on every platform, without relying on root-sensitive chmod behavior.
    std::fs::create_dir(&f.config.state_file).expect("unwritable ledger destination");
    let snapshot = pool.snapshot().expect("policy snapshot");
    assert!(
        pool.acquire(
            &snapshot,
            0,
            &Attempts {
                tried: &HashSet::new(),
                unreachable: &HashSet::new(),
                probe: false
            },
            true,
            None,
            1000
        )
        .is_err()
    );
    std::fs::remove_dir(&f.config.state_file).expect("restore destination");
    let result = pool.acquire(
        &snapshot,
        0,
        &Attempts {
            tried: &HashSet::new(),
            unreachable: &HashSet::new(),
            probe: false,
        },
        true,
        None,
        1000,
    );
    f.log.record(result.as_ref().err().map(ToString::to_string));
    assert!(result.is_err());
}

#[test]
fn pool_exclusive_state_and_corrupt_ledger_fail_closed() {
    let f = Fixture::new("state-integrity");
    let pool = f.open();
    let duplicate = CredentialPool::open(f.config.clone());
    f.log.record(duplicate.as_ref().err().map(ToString::to_string));
    assert!(duplicate.is_err());
    drop(pool);
    std::fs::write(&f.config.state_file, b"{ corrupt").expect("corrupt fixture");
    let corrupt = CredentialPool::open(f.config.clone());
    f.log.record(corrupt.as_ref().err().map(ToString::to_string));
    assert!(corrupt.is_err());
}

#[test]
fn pool_configuration_rejects_identity_and_transport_ambiguity() {
    let f = Fixture::new("config-validation");
    let mutations: [fn(&mut PoolConfig); 6] = [
        |c: &mut PoolConfig| c.members[0].personal_account = Some("bob-account".into()),
        |c: &mut PoolConfig| c.accounts[1].shared_with.push("unknown".into()),
        |c: &mut PoolConfig| {
            c.accounts[1].responses_url = "http://holder.example/v1/responses".into()
        },
        |c: &mut PoolConfig| {
            c.accounts[1].responses_url = "https://key@holder.example/v1/responses".into()
        },
        |c: &mut PoolConfig| c.accounts[1].owner_reserved_slots = 3,
        |c: &mut PoolConfig| c.budget_window_seconds = 0,
    ];
    for mutate in mutations {
        let mut config = f.config.clone();
        mutate(&mut config);
        let result = config.validate();
        f.log.record(&result);
        assert!(result.is_err());
    }
}

#[test]
fn pool_rejects_reused_or_exposed_access_keys() {
    let f = Fixture::new("private-distinct-keys");
    let member_key = read_secret(&f.config.members[0].token_file).expect("member key");
    let holder_file = &f.config.accounts[0].holder_token_file;
    let holder_key = read_secret(holder_file).expect("holder key");
    std::fs::write(holder_file, &member_key).expect("reused holder key");
    let error = CredentialPool::open(f.config.clone()).err().expect("reject reused key");
    f.log.record(&error);
    assert!(!error.to_string().contains(&member_key));
    std::fs::write(holder_file, holder_key).expect("restore distinct key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(holder_file, std::fs::Permissions::from_mode(0o644))
            .expect("expose fixture key");
        let error = CredentialPool::open(f.config.clone()).err().expect("reject exposed key");
        f.log.record(&error);
        std::fs::set_permissions(holder_file, std::fs::Permissions::from_mode(0o600))
            .expect("restore private key");
    }
    let pool = f.open();
    assert!(f.acquire(&pool, 0, 1000).is_some());
}

#[test]
fn pool_only_explicit_quota_faults_enable_overflow() {
    let f = Fixture::new("quota-classification");
    for (status, body, expected) in [
        (
            429,
            r#"{"error":{"type":"usage_limit_reached","resets_at":1500}}"#,
            Some(1500),
        ),
        (
            429,
            r#"{"error":{"code":"usage_limit_reached"}}"#,
            Some(1060),
        ),
        (429, r#"{"error":{"type":"rate_limit_error"}}"#, None),
        (401, r#"{"error":{"type":"usage_limit_reached"}}"#, None),
        (503, r#"{"error":{"type":"usage_limit_reached"}}"#, None),
        (429, "not-json", None),
    ] {
        let actual = quota_reset(
            StatusCode::from_u16(status).expect("status"),
            &HeaderMap::new(),
            body.as_bytes(),
            1000,
            60,
        );
        f.log.record((status, body, actual));
        assert_eq!(actual, expected);
    }
}

struct Server {
    url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(router: Router) -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind fixture");
    serve_on(listener, router)
}

fn serve_on(listener: tokio::net::TcpListener, router: Router) -> Server {
    let url = format!(
        "http://{}/v1/responses",
        listener.local_addr().expect("address")
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve fixture");
    });
    Server { url, task }
}

type SeenRequests = Arc<Mutex<Vec<(String, Bytes)>>>;

async fn fake_holder(
    log: Arc<TestLog>,
    status: StatusCode,
    payload: &'static str,
) -> (Server, SeenRequests) {
    let (router, seen) = fake_holder_router(log, status, payload);
    (serve(router).await, seen)
}

fn fake_holder_router(
    log: Arc<TestLog>,
    status: StatusCode,
    payload: &'static str,
) -> (Router, SeenRequests) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let capture = seen.clone();
    let router = Router::new()
        .route(
            "/v1/responses",
            post(move |headers: HeaderMap, body: Bytes| {
                let log = log.clone();
                let seen = capture.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    // Full bodies keep failures debuggable; multi-megabyte ones would
                    // bury the log, so those are recorded by size.
                    if body.len() <= MAX_ERROR_BYTES {
                        log.record(("holder received", &body, status, payload));
                    } else {
                        log.record(("holder received bytes", body.len(), status, payload));
                    }
                    seen.lock().expect("seen").push((auth, body));
                    (status, [("content-type", "text/event-stream")], payload)
                }
            }),
        )
        // Stands in for the provider, which is not bound by the pool's own cap.
        .layer(DefaultBodyLimit::disable());
    (router, seen)
}

async fn request(
    f: &Fixture,
    pool: &Arc<CredentialPool>,
    token: &str,
    body: &str,
) -> (StatusCode, Bytes) {
    let response = pool
        .router()
        .oneshot(
            Request::post("/v1/responses")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_owned()))
                .expect("request"),
        )
        .await
        .expect("pool response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), MAX_REQUEST_BYTES)
        .await
        .expect("body");
    f.log.record(("pool response", status, &bytes));
    (status, bytes)
}

const CONTEXT: &str = r#"{"model":"codex-test","store":false,"stream":true,"input":[{"role":"user","content":"inspect the local SD card"},{"type":"function_call","call_id":"call-card","name":"exec_command","arguments":"{\"cmd\":\"ls /media/card\"}"},{"type":"function_call_output","call_id":"call-card","output":"verified-session.mcap"},{"role":"assistant","content":"The mounted card is ready."},{"role":"user","content":"Continue the backup"}]}"#;
const SUCCESS: &str = "event: response.completed\ndata: {\"type\":\"response.completed\"}\n\n";
const QUOTA: &str = r#"{"error":{"type":"usage_limit_reached"}}"#;

#[tokio::test]
async fn pool_http_real_holders_switch_without_exporting_native_tokens() {
    let mut f = Fixture::new("pool-holder-chain");
    let (primary, primary_seen) =
        fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (alternate, alternate_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    let mut holders = Vec::new();
    for (index, upstream) in [&primary, &alternate].into_iter().enumerate() {
        let auth_file = secret(f.directory.path(), &format!("native-{index}.json"));
        let account_id = format!("native-account-{index}");
        atomic_json(&auth_file, &serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {"account_id": account_id, "access_token": format!("native-token-{index}")}
        })).expect("native login");
        let holder = holder::CodexCredentialHolder::open_with_endpoint(
            holder::CodexHolderConfig {
                auth_file,
                account_id,
                token_file: f.config.accounts[index].holder_token_file.clone(),
                models: f.config.models.clone(),
                request_timeout_seconds: 10,
                manage_refresh: false,
            },
            upstream.url.clone(),
        )
        .expect("real holder");
        let server = serve(holder.router()).await;
        f.config.accounts[index].responses_url = server.url.clone();
        holders.push(server);
    }
    let pool = f.open();
    let token = read_secret(&f.config.members[0].token_file).expect("member key");
    let (status, body) = request(&f, &pool, &token, CONTEXT).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), SUCCESS.as_bytes());
    for (index, seen) in [primary_seen, alternate_seen].into_iter().enumerate() {
        let seen = seen.lock().expect("native requests");
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, format!("Bearer native-token-{index}"));
        assert_eq!(seen[0].1.as_ref(), CONTEXT.as_bytes());
    }
    let ledger = std::fs::read_to_string(&f.config.state_file).expect("ledger");
    assert!(!ledger.contains("native-token"));
    assert!(!String::from_utf8_lossy(&body).contains("native-token"));
    drop(holders);
}

#[tokio::test]
async fn pool_http_overflow_preserves_context_and_subsequent_turns() {
    let mut f = Fixture::new("http-overflow");
    let (primary, primary_seen) =
        fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (alternate, alternate_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = primary.url.clone();
    f.config.accounts[1].responses_url = alternate.url.clone();
    let pool = f.open();
    let token = read_secret(&f.config.members[0].token_file).expect("member key");
    let (status, bytes) = request(&f, &pool, &token, CONTEXT).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes.as_ref(), SUCCESS.as_bytes());
    let mut next: serde_json::Value = serde_json::from_str(CONTEXT).expect("initial context");
    next["input"].as_array_mut().expect("history").extend([
        serde_json::json!({"role": "assistant", "content": "The backup completed."}),
        serde_json::json!({"role": "user", "content": "Verify it before preparing the card."}),
    ]);
    let next = serde_json::to_string(&next).expect("next turn");
    assert_eq!(request(&f, &pool, &token, &next).await.0, StatusCode::OK);
    let primary_seen = primary_seen.lock().expect("primary");
    let alternate_seen = alternate_seen.lock().expect("alternate");
    assert_eq!(primary_seen.len(), 1);
    assert_eq!(alternate_seen.len(), 2);
    assert_eq!(primary_seen[0].1.as_ref(), CONTEXT.as_bytes());
    assert_eq!(alternate_seen[0].1.as_ref(), CONTEXT.as_bytes());
    assert_eq!(alternate_seen[1].1.as_ref(), next.as_bytes());
    assert_eq!(
        alternate_seen[0].0,
        format!(
            "Bearer {}",
            read_secret(&f.config.accounts[1].holder_token_file).expect("holder key")
        )
    );
    assert!(!alternate_seen[0].0.contains(&token));
}

#[tokio::test]
async fn pool_http_auth_and_nonquota_errors_never_borrow() {
    let mut f = Fixture::new("http-no-borrow");
    let (primary, primary_seen) = fake_holder(
        f.log.clone(),
        StatusCode::TOO_MANY_REQUESTS,
        r#"{"error":{"type":"rate_limit_error","message":"private account detail"}}"#,
    )
    .await;
    let (alternate, alternate_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = primary.url.clone();
    f.config.accounts[1].responses_url = alternate.url.clone();
    let pool = f.open();
    assert_eq!(
        request(&f, &pool, "unknown", CONTEXT).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert!(primary_seen.lock().expect("primary").is_empty());
    let token = read_secret(&f.config.members[0].token_file).expect("key");
    let (status, body) = request(&f, &pool, &token, CONTEXT).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(!String::from_utf8_lossy(&body).contains("private account detail"));
    assert!(alternate_seen.lock().expect("alternate").is_empty());
}

#[tokio::test]
async fn pool_http_stored_data_and_hosted_tools_cannot_reach_donor() {
    let mut f = Fixture::new("donor-data-isolation");
    let (primary, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (alternate, seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = primary.url.clone();
    f.config.accounts[1].responses_url = alternate.url.clone();
    let pool = f.open();
    let token = read_secret(&f.config.members[0].token_file).expect("member key");
    let requests = [
        serde_json::json!({"input": [{"type": "item_reference", "id": "donor-item"}]}),
        serde_json::json!({"input": [{"role": "user", "content": [{"type": "input_file", "file_id": "donor-file"}]}]}),
        serde_json::json!({"input": [{"role": "user", "content": [{"type": "input_image", "file_id": "donor-image"}]}]}),
        serde_json::json!({"input": [{"role": "user", "content": [{"type": "input_image", "image_url": "https://chatgpt.com/backend-api/conversation/donor-chat"}]}]}),
        serde_json::json!({"tools": [{"type": "file_search", "vector_store_ids": ["donor-store"]}]}),
        serde_json::json!({"tools": [{"type": "mcp", "connector_id": "donor-connector"}]}),
        serde_json::json!({"tools": [{"type": "namespace", "name": "hidden", "tools": [{"type": "file_search"}]}]}),
        serde_json::json!({"tool_choice": {"type": "file_search"}}),
        serde_json::json!({"prompt": {"id": "donor-template"}}),
        serde_json::json!({"future_account_data_feature": true}),
        serde_json::json!({"store": true}),
    ];
    for fields in requests {
        let mut value: serde_json::Value = serde_json::from_str(CONTEXT).expect("inline context");
        value
            .as_object_mut()
            .expect("request")
            .extend(fields.as_object().expect("fields").clone());
        let body = serde_json::to_string(&value).expect("request JSON");
        let status = request(&f, &pool, &token, &body).await.0;
        assert!(matches!(
            status,
            StatusCode::CONFLICT | StatusCode::TOO_MANY_REQUESTS
        ));
        assert!(seen.lock().expect("donor calls").is_empty());
        assert!(pool.runtime.lock().expect("ledger").ledger.borrowers.is_empty());
    }
    // Every real client replays the model's own output, which always carries
    // provider-assigned item IDs. Such a turn must still overflow, but the
    // donor must never receive another account's identifiers.
    let mut value: serde_json::Value = serde_json::from_str(CONTEXT).expect("inline context");
    value["input"] = serde_json::json!([
        {"type": "message", "role": "user", "content": "start the backup"},
        {"id": "rs_donor_reasoning", "type": "reasoning", "summary": [],
         "encrypted_content": "opaque-reasoning-blob"},
        {"id": "msg_donor_answer", "type": "message", "role": "assistant",
         "content": "The backup is running.", "status": "completed"},
        {"type": "message", "role": "user", "content": "report throughput"},
    ]);
    let body = serde_json::to_string(&value).expect("request JSON");
    assert_eq!(request(&f, &pool, &token, &body).await.0, StatusCode::OK);
    let forwarded = {
        let calls = seen.lock().expect("donor calls");
        assert_eq!(
            calls.len(),
            1,
            "echoed turn must reach the donor exactly once"
        );
        String::from_utf8(calls[0].1.to_vec()).expect("utf8 body")
    };
    f.log.record(("donor received", &forwarded));
    // Content and opaque reasoning survive; the originating account's IDs do not.
    assert!(forwarded.contains("opaque-reasoning-blob"));
    assert!(forwarded.contains("The backup is running."));
    assert!(forwarded.contains("report throughput"));
    for identifier in ["rs_donor_reasoning", "msg_donor_answer"] {
        assert!(
            !forwarded.contains(identifier),
            "donor received account-scoped id {identifier}: {forwarded}",
        );
    }
    seen.lock().expect("donor calls").clear();

    // A caller-owned function schema may legitimately mention file IDs; it is
    // executed locally and must not be confused with a provider file lookup.
    let mut value: serde_json::Value = serde_json::from_str(CONTEXT).expect("inline context");
    value["tools"] = serde_json::json!([{"type": "function", "name": "local_lookup",
        "parameters": {"type": "object", "properties": {"file_id": {"type": "string"}}}}]);
    assert_eq!(
        request(
            &f,
            &pool,
            &token,
            &serde_json::to_string(&value).expect("JSON")
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(seen.lock().expect("donor calls").len(), 1);
}

#[tokio::test]
async fn pool_and_holder_do_not_expose_history_or_credentials_routes() {
    let f = Fixture::new("no-history-routes");
    let pool = f.open();
    let config = managed_holder_config(&f);
    let holder = holder::CodexCredentialHolder::open(config).expect("holder");
    for (router, token) in [
        (
            pool.router(),
            read_secret(&f.config.members[0].token_file).expect("member key"),
        ),
        (
            holder.router(),
            read_secret(&f.config.accounts[0].holder_token_file).expect("holder key"),
        ),
    ] {
        for path in [
            "/backend-api/conversations",
            "/backend-api/conversation/donor-chat",
            "/v1/responses/donor-response",
            "/v1/conversations",
            "/auth.json",
            "/oauth/token",
        ] {
            for method in ["GET", "POST"] {
                let response = router
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(method)
                            .uri(path)
                            .header("authorization", format!("Bearer {token}"))
                            .body(Body::empty())
                            .expect("request"),
                    )
                    .await
                    .expect("response");
                f.log.record((method, path, response.status()));
                assert_eq!(response.status(), StatusCode::NOT_FOUND);
            }
        }
    }
}

#[tokio::test]
async fn pool_http_account_scoped_context_cannot_overflow() {
    let mut f = Fixture::new("context-boundary");
    let (primary, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (alternate, seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = primary.url.clone();
    f.config.accounts[1].responses_url = alternate.url.clone();
    let pool = f.open();
    let token = read_secret(&f.config.members[0].token_file).expect("key");
    assert_eq!(request(&f, &pool, &token, r#"{"model":"codex-test","previous_response_id":"other-account-state","input":"continue"}"#).await.0, StatusCode::CONFLICT);
    assert!(seen.lock().expect("alternate").is_empty());
    assert!(pool.runtime.lock().expect("state").ledger.borrowers.is_empty());
}

#[tokio::test]
async fn pool_http_stream_cancellation_releases_capacity() {
    let mut f = Fixture::new("stream-lease");
    let holder = serve(Router::new().route(
        "/v1/responses",
        post(|| async {
            Body::from_stream(
                futures::stream::once(async {
                    Ok::<_, std::io::Error>(Bytes::from_static(b"data: first\n\n"))
                })
                .chain(futures::stream::pending()),
            )
        }),
    ))
    .await;
    f.config.accounts[0].responses_url = holder.url.clone();
    f.config.accounts[0].max_concurrent_requests = 1;
    let pool = f.open();
    let token = read_secret(&f.config.members[0].token_file).expect("key");
    let mut headers = HeaderMap::new();
    headers.insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).expect("header"),
    );
    let response = forward(
        pool.clone(),
        headers,
        Bytes::from_static(CONTEXT.as_bytes()),
    )
    .await
    .expect("stream response");
    f.log.record(response.status());
    assert_eq!(response.status(), StatusCode::OK);
    assert!(f.acquire(&pool, 0, now_seconds().expect("clock")).is_none());
    drop(response);
    assert!(f.acquire(&pool, 0, now_seconds().expect("clock")).is_some());
}

#[tokio::test]
async fn pool_http_stream_failure_never_replays_on_another_account() {
    let mut f = Fixture::new("stream-no-replay");
    let holder = serve(Router::new().route(
        "/v1/responses",
        post(|| async {
            Body::from_stream(
                futures::stream::once(async {
                    Ok::<_, std::io::Error>(Bytes::from_static(b"data: partial\n\n"))
                })
                .chain(futures::stream::once(async {
                    // Ensure response headers/first chunk have been delivered before EOF fails.
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    Err(std::io::Error::other("fixture stream failure"))
                })),
            )
        }),
    ))
    .await;
    let (alternate, seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = holder.url.clone();
    f.config.accounts[1].responses_url = alternate.url.clone();
    let pool = f.open();
    let token = read_secret(&f.config.members[0].token_file).expect("key");
    let mut headers = HeaderMap::new();
    headers.insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).expect("header"),
    );
    let response = forward(
        pool.clone(),
        headers,
        Bytes::from_static(CONTEXT.as_bytes()),
    )
    .await
    .expect("response headers");
    assert_eq!(response.status(), StatusCode::OK);
    let result = axum::body::to_bytes(response.into_body(), MAX_REQUEST_BYTES).await;
    f.log.record(&result);
    assert!(result.is_err());
    assert!(seen.lock().expect("alternate calls").is_empty());
    assert!(pool.runtime.lock().expect("state").ledger.borrowers.is_empty());
}

#[tokio::test]
async fn pool_holder_reads_fresh_tokens_and_pins_subscription_identity() {
    use super::holder::{CodexCredentialHolder, CodexHolderConfig};
    let f = Fixture::new("holder-identity");
    let (upstream, seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    let auth = secret(f.directory.path(), "native-auth");
    let write_auth = |mode: &str, account: &str, token: &str| {
        std::fs::write(
            &auth,
            serde_json::to_vec(&serde_json::json!({
                "auth_mode": mode, "tokens": {"account_id": account, "access_token": token}
            }))
            .expect("json"),
        )
        .expect("write native login");
    };
    write_auth("chatgpt", "account-1", "first-token");
    let config = CodexHolderConfig {
        auth_file: auth.clone(),
        account_id: "account-1".into(),
        token_file: f.config.accounts[0].holder_token_file.clone(),
        models: vec!["codex-test".into()],
        request_timeout_seconds: 10,
        manage_refresh: false,
    };
    let holder =
        CodexCredentialHolder::open_with_endpoint(config, upstream.url.clone()).expect("holder");
    let token = read_secret(&f.config.accounts[0].holder_token_file).expect("key");
    for (native_token, account, expected) in [
        ("first-token", "account-1", StatusCode::OK),
        ("refreshed-token", "account-1", StatusCode::OK),
        (
            "foreign-token",
            "account-2",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        write_auth("chatgpt", account, native_token);
        let response = holder
            .router()
            .oneshot(
                Request::post("/v1/responses")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::from(CONTEXT))
                    .expect("request"),
            )
            .await
            .expect("response");
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), MAX_REQUEST_BYTES)
            .await
            .expect("body");
        f.log.record((status, body));
        assert_eq!(status, expected);
    }
    write_auth("api_key", "account-1", "metered-key");
    assert_eq!(
        holder_request(&f, &holder).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let seen = seen.lock().expect("seen");
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].0, "Bearer first-token");
    assert_eq!(seen[1].0, "Bearer refreshed-token");
    assert_eq!(seen[0].1.as_ref(), CONTEXT.as_bytes());
    assert!(!std::fs::read_to_string(&auth).expect("native auth").contains("refreshed-token"));
}

async fn holder_request(
    f: &Fixture,
    holder: &Arc<holder::CodexCredentialHolder>,
) -> (StatusCode, Bytes) {
    let token = read_secret(&f.config.accounts[0].holder_token_file).expect("holder key");
    let response = holder
        .router()
        .oneshot(
            Request::post("/v1/responses")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(CONTEXT))
                .expect("request"),
        )
        .await
        .expect("response");
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), MAX_REQUEST_BYTES)
        .await
        .expect("holder body");
    f.log.record(("holder response", status, &body));
    (status, body)
}

fn managed_holder_config(f: &Fixture) -> holder::CodexHolderConfig {
    let auth = secret(f.directory.path(), "managed-auth.json");
    std::fs::write(&auth, serde_json::to_vec(&serde_json::json!({
        "auth_mode": "chatgpt", "tokens": {
            "account_id": "account-1", "access_token": "expired-token", "refresh_token": "refresh-1"
        }
    })).expect("json")).expect("write native login");
    holder::CodexHolderConfig {
        auth_file: auth,
        account_id: "account-1".into(),
        token_file: f.config.accounts[0].holder_token_file.clone(),
        models: vec!["codex-test".into()],
        request_timeout_seconds: 10,
        manage_refresh: true,
    }
}

#[tokio::test]
async fn pool_holder_managed_refresh_serializes_and_persists_rotated_tokens() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let f = Fixture::new("managed-refresh");
    let upstream = serve(Router::new().route(
        "/v1/responses",
        post(|headers: HeaderMap, body: Bytes| async move {
            assert_eq!(body.as_ref(), CONTEXT.as_bytes());
            if headers.get("authorization").is_some_and(|v| v == "Bearer refreshed-token") {
                (StatusCode::OK, SUCCESS)
            } else {
                (StatusCode::UNAUTHORIZED, "expired")
            }
        }),
    ))
    .await;
    let refresh_count = Arc::new(AtomicUsize::new(0));
    let count = refresh_count.clone();
    let refresh = serve(Router::new().route("/v1/responses", post(move |axum::Json(body): axum::Json<serde_json::Value>| {
        let count = count.clone();
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            assert_eq!(body["refresh_token"], "refresh-1");
            assert_eq!(body["grant_type"], "refresh_token");
            axum::Json(serde_json::json!({"access_token": "refreshed-token", "refresh_token": "refresh-2"}))
        }
    }))).await;
    let config = managed_holder_config(&f);
    let holder = holder::CodexCredentialHolder::open_with_endpoints(
        config.clone(),
        upstream.url.clone(),
        refresh.url.clone(),
    )
    .expect("managed holder");
    let (first, second) = tokio::join!(holder_request(&f, &holder), holder_request(&f, &holder));
    assert_eq!(first.0, StatusCode::OK);
    assert_eq!(second.0, StatusCode::OK);
    assert_eq!(refresh_count.load(Ordering::SeqCst), 1);
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&config.auth_file).expect("native file"))
            .expect("native json");
    f.log.record(&saved);
    assert_eq!(saved["tokens"]["access_token"], "refreshed-token");
    assert_eq!(saved["tokens"]["refresh_token"], "refresh-2");
    assert_eq!(saved["tokens"]["account_id"], "account-1");
    assert!(!config.auth_file.with_extension("refresh-pending.json").exists());
    drop(holder);
    let restarted = holder::CodexCredentialHolder::open_with_endpoints(
        config,
        upstream.url.clone(),
        refresh.url.clone(),
    )
    .expect("restart holder");
    assert_eq!(holder_request(&f, &restarted).await.0, StatusCode::OK);
    assert_eq!(refresh_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn pool_holder_ambiguous_refresh_cannot_reuse_token_after_restart() {
    let f = Fixture::new("refresh-reuse-guard");
    let (upstream, _) = fake_holder(f.log.clone(), StatusCode::UNAUTHORIZED, "expired").await;
    let (refresh, refresh_seen) = fake_holder(
        f.log.clone(),
        StatusCode::SERVICE_UNAVAILABLE,
        "ambiguous refresh failure",
    )
    .await;
    let config = managed_holder_config(&f);
    let original = std::fs::read(&config.auth_file).expect("native file");
    let holder = holder::CodexCredentialHolder::open_with_endpoints(
        config.clone(),
        upstream.url.clone(),
        refresh.url.clone(),
    )
    .expect("managed holder");
    assert_eq!(
        holder_request(&f, &holder).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        holder_request(&f, &holder).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    drop(holder);
    let restarted = holder::CodexCredentialHolder::open_with_endpoints(
        config.clone(),
        upstream.url.clone(),
        refresh.url.clone(),
    )
    .expect("restart holder");
    assert_eq!(
        holder_request(&f, &restarted).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(refresh_seen.lock().expect("refresh attempts").len(), 1);
    assert_eq!(
        std::fs::read(&config.auth_file).expect("native file"),
        original
    );
    assert!(config.auth_file.with_extension("refresh-pending.json").exists());
}

#[tokio::test]
async fn pool_holder_refresh_that_never_connected_is_retried_once_the_network_is_back() {
    // An internet drop at the moment of a refresh must not demand a new
    // sign-in: a refresh request that never connected spent no token.
    use std::sync::atomic::{AtomicUsize, Ordering};
    let f = Fixture::new("refresh-without-network");
    let upstream = serve(Router::new().route(
        "/v1/responses",
        post(|headers: HeaderMap| async move {
            if headers.get("authorization").is_some_and(|v| v == "Bearer refreshed-token") {
                (StatusCode::OK, SUCCESS)
            } else {
                (StatusCode::UNAUTHORIZED, "expired")
            }
        }),
    ))
    .await;
    let (refresh_url, refresh_address) = vacant_holder_address().await;
    let config = managed_holder_config(&f);
    let marker = config.auth_file.with_extension("refresh-pending.json");
    let holder = holder::CodexCredentialHolder::open_with_endpoints(
        config.clone(),
        upstream.url.clone(),
        refresh_url,
    )
    .expect("managed holder");

    let offline = holder_request(&f, &holder).await.0;
    assert_ne!(offline, StatusCode::OK);
    assert!(!marker.exists(), "a refresh that never left spent no token");

    let refresh_count = Arc::new(AtomicUsize::new(0));
    let count = refresh_count.clone();
    let listener = tokio::net::TcpListener::bind(refresh_address).await.expect("rebind");
    let _refresh = serve_on(
        listener,
        Router::new().route(
            "/v1/responses",
            post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                let count = count.clone();
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(body["refresh_token"], "refresh-1");
                    axum::Json(serde_json::json!({
                        "access_token": "refreshed-token", "refresh_token": "refresh-2"
                    }))
                }
            }),
        ),
    );

    assert_eq!(holder_request(&f, &holder).await.0, StatusCode::OK);
    assert_eq!(refresh_count.load(Ordering::SeqCst), 1);
    assert!(!marker.exists());
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&config.auth_file).expect("native file"))
            .expect("native json");
    assert_eq!(saved["tokens"]["refresh_token"], "refresh-2");
}

#[tokio::test]
async fn pool_holder_refresh_cut_off_after_connecting_keeps_its_marker() {
    // The refresh request may have reached the token service before the
    // connection broke, so the token may be spent: never send it again.
    let f = Fixture::new("refresh-cut-off");
    let (upstream, _) = fake_holder(f.log.clone(), StatusCode::UNAUTHORIZED, "expired").await;
    let (refresh_url, refresh) = slow_failing_holder_address(Duration::from_millis(200)).await;
    let config = managed_holder_config(&f);
    let holder = holder::CodexCredentialHolder::open_with_endpoints(
        config.clone(),
        upstream.url.clone(),
        refresh_url,
    )
    .expect("managed holder");

    assert_ne!(holder_request(&f, &holder).await.0, StatusCode::OK);
    assert!(
        config.auth_file.with_extension("refresh-pending.json").exists(),
        "a refresh that may have been delivered stays unresolved"
    );
    refresh.abort();
}

/// The exact rate-limit header set observed from the ChatGPT Codex backend,
/// including the identity-bearing fields a borrower must never receive.
fn upstream_capacity_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("x-codex-active-limit", "premium"),
        ("x-codex-primary-used-percent", "96"),
        ("x-codex-secondary-used-percent", "0"),
        ("x-codex-primary-window-minutes", "10080"),
        ("x-codex-secondary-window-minutes", "0"),
        ("x-codex-primary-reset-after-seconds", "551476"),
        ("x-codex-secondary-reset-after-seconds", "0"),
        ("x-codex-primary-reset-at", "1789740523"),
        ("x-codex-credits-balance", "0"),
        ("x-codex-credits-unlimited", "False"),
        ("x-codex-bengalfox-limit-name", "GPT-5.3-Codex-Spark"),
    ] {
        headers.insert(
            axum::http::HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    headers
}

#[test]
fn usage_passthrough_relays_capacity_without_account_identity() {
    let f = Fixture::new("usage-passthrough");
    let relayed = request_policy::relay_usage(&upstream_capacity_headers());
    f.log.record(("relayed", &relayed));

    // An exact allowlist: capacity and timing only, relayed under the names the
    // Codex CLI files as its native usage bucket. Plan tier, per-model limit
    // names and credit fields are excluded by construction, not by filtering.
    let names: Vec<&str> = relayed.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        vec![
            "x-codex-primary-used-percent",
            "x-codex-secondary-used-percent",
            "x-codex-primary-window-minutes",
            "x-codex-secondary-window-minutes",
            "x-codex-primary-reset-after-seconds",
            "x-codex-secondary-reset-after-seconds",
            "x-codex-primary-reset-at",
        ],
    );
    let by_name = |want: &str| {
        relayed
            .iter()
            .find(|(name, _)| *name == want)
            .map(|(_, value)| value.to_str().expect("ascii").to_owned())
    };
    assert_eq!(
        by_name("x-codex-primary-used-percent").as_deref(),
        Some("96")
    );
    assert_eq!(
        by_name("x-codex-primary-reset-after-seconds").as_deref(),
        Some("551476"),
    );
    // The absolute reset time is relayed deliberately. It equals the reply time
    // plus the reset-after duration above, so it discloses nothing new, and the
    // client needs it to show when the window rolls over.
    assert_eq!(
        by_name("x-codex-primary-reset-at").as_deref(),
        Some("1789740523")
    );

    // What identifies a donor or what they pay for must never cross, in any
    // header name or value.
    let rendered = format!("{relayed:?}");
    for forbidden in [
        "premium",
        "GPT-5.3-Codex-Spark",
        "False",
        "active-limit",
        "limit-name",
        "credits",
    ] {
        assert!(
            !rendered.contains(forbidden),
            "relayed capacity leaked {forbidden}: {rendered}",
        );
    }
}

#[test]
fn usage_passthrough_rejects_non_numeric_and_implausible_values() {
    let f = Fixture::new("usage-passthrough-invalid");
    let mut headers = HeaderMap::new();
    for (name, value) in [
        // Free-form text must never reach a borrower through this path, even
        // when a holder is misconfigured or compromised.
        ("x-codex-primary-used-percent", "96%; account=georgi"),
        ("x-codex-secondary-used-percent", "-1"),
        ("x-codex-primary-window-minutes", "99999999999"),
        ("x-codex-secondary-window-minutes", " 300 "),
        // Scientific notation and bare dots parse as floats but are not the
        // plain decimals a provider sends; refuse rather than normalise.
        ("x-codex-primary-reset-after-seconds", "1e3"),
        ("x-codex-secondary-reset-after-seconds", ".5"),
        ("x-codex-primary-reset-at", "1789740523.5.1"),
        ("x-codex-secondary-reset-at", "999999999999999"),
    ] {
        headers.insert(
            axum::http::HeaderName::from_static(name),
            HeaderValue::from_str(value).expect("header"),
        );
    }
    let relayed = request_policy::relay_usage(&headers);
    f.log.record(("relayed", &relayed));
    assert_eq!(
        relayed
            .iter()
            .map(|(name, value)| (*name, value.to_str().expect("ascii")))
            .collect::<Vec<_>>(),
        vec![("x-codex-secondary-window-minutes", "300")],
    );

    // A fractional percentage is a legitimate plain decimal and survives intact.
    let mut fractional = HeaderMap::new();
    fractional.insert(
        "x-codex-primary-used-percent",
        HeaderValue::from_static("5.5"),
    );
    assert_eq!(
        request_policy::relay_usage(&fractional)
            .iter()
            .map(|(_, value)| value.to_str().expect("ascii"))
            .collect::<Vec<_>>(),
        vec!["5.5"],
    );
}

#[tokio::test]
async fn pool_http_forwards_sanitized_usage_capacity_to_the_client() {
    let mut f = Fixture::new("usage-http");
    let log = f.log.clone();
    // A holder that answers successfully while echoing AH-namespaced capacity
    // headers alongside a raw provider header that must not escape the pool.
    let router = Router::new().route(
        "/v1/responses",
        post(move |_headers: HeaderMap, _body: Bytes| {
            let log = log.clone();
            async move {
                log.record("holder replying with capacity headers");
                let mut response = Response::new(Body::from(SUCCESS));
                for (name, value) in [
                    ("x-codex-primary-used-percent", "96"),
                    ("x-codex-primary-reset-after-seconds", "551476"),
                    ("x-codex-active-limit", "premium"),
                ] {
                    response.headers_mut().insert(
                        axum::http::HeaderName::from_static(name),
                        HeaderValue::from_static(value),
                    );
                }
                response
            }
        }),
    );
    let holder = serve(router).await;
    f.config.accounts[0].responses_url = holder.url.clone();
    let pool = f.open();
    let token = read_secret(&f.config.members[0].token_file).expect("member key");

    let response = pool
        .router()
        .oneshot(
            Request::post("/v1/responses")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(CONTEXT))
                .expect("request"),
        )
        .await
        .expect("pool response");
    let status = response.status();
    let headers = response.headers().clone();
    f.log.record(("client saw", status, &headers));

    assert_eq!(status, StatusCode::OK);
    let value = |name: &str| headers.get(name).map(|v| v.to_str().expect("ascii").to_owned());
    assert_eq!(value("x-codex-primary-used-percent").as_deref(), Some("96"));
    assert_eq!(
        value("x-codex-primary-reset-after-seconds").as_deref(),
        Some("551476"),
    );
    // The pool relays its own namespace only; raw provider headers stop here.
    assert!(headers.get("x-codex-active-limit").is_none());
    assert_eq!(value("x-ah-credential-source").as_deref(), Some("personal"));
}

#[tokio::test]
async fn pool_personal_path_forwards_echoed_ids_unchanged() {
    // Stripping exists only to make a *different* account accept a replayed
    // conversation. The owner's own account produced those IDs, so its traffic
    // must remain byte-for-byte identical to what the caller sent.
    let mut f = Fixture::new("personal-bytes-exact");
    let (primary, primary_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    let (alternate, alternate_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = primary.url.clone();
    f.config.accounts[1].responses_url = alternate.url.clone();
    let pool = f.open();
    let token = read_secret(&f.config.members[0].token_file).expect("member key");

    let mut value: serde_json::Value = serde_json::from_str(CONTEXT).expect("inline context");
    value["input"] = serde_json::json!([
        {"type": "message", "role": "user", "content": "start the backup"},
        {"id": "rs_own_reasoning", "type": "reasoning", "summary": [],
         "encrypted_content": "own-reasoning-blob"},
    ]);
    let body = serde_json::to_string(&value).expect("request JSON");
    assert_eq!(request(&f, &pool, &token, &body).await.0, StatusCode::OK);

    let primary_seen = primary_seen.lock().expect("primary");
    assert_eq!(primary_seen.len(), 1);
    assert_eq!(
        primary_seen[0].1.as_ref(),
        body.as_bytes(),
        "personal traffic must not be re-serialized",
    );
    assert!(alternate_seen.lock().expect("alternate").is_empty());
}

#[tokio::test]
async fn pool_modern_codex_client_shape_can_borrow_without_leaking_the_client() {
    // Shape captured from Codex CLI 0.154: tools arrive as an `additional_tools`
    // input item, every item carries a provider ID, and `client_metadata` holds
    // a stable installation ID identifying the borrower's own machine.
    let mut f = Fixture::new("modern-client-shape");
    let (primary, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (alternate, seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = primary.url.clone();
    f.config.accounts[1].responses_url = alternate.url.clone();
    let pool = f.open();
    let token = read_secret(&f.config.members[0].token_file).expect("member key");

    let body = serde_json::json!({
        "model": "codex-test",
        "store": false,
        "stream": true,
        "tool_choice": "auto",
        "include": ["reasoning.encrypted_content"],
        "prompt_cache_key": "session-abc",
        "client_metadata": {
            "turn_id": "turn-1",
            "x-codex-turn-metadata": "{\"installation_id\":\"borrower-machine-fingerprint\"}"
        },
        "input": [
            {"id": "at_1", "type": "additional_tools", "role": "developer", "tools": [
                {"type": "namespace", "name": "functions", "tools": [
                    {"type": "function", "name": "shell"},
                    {"type": "function", "name": "apply_patch"}
                ]}
            ]},
            {"id": "msg_1", "type": "message", "role": "user", "content": "hello"}
        ]
    });
    let body = serde_json::to_string(&body).expect("request JSON");
    assert_eq!(request(&f, &pool, &token, &body).await.0, StatusCode::OK);

    let forwarded = {
        let calls = seen.lock().expect("donor calls");
        assert_eq!(calls.len(), 1, "modern client turn must reach the donor");
        String::from_utf8(calls[0].1.to_vec()).expect("utf8 body")
    };
    f.log.record(("donor received", &forwarded));
    // The working parts of the turn survive.
    assert!(forwarded.contains("additional_tools"));
    assert!(forwarded.contains("apply_patch"));
    assert!(forwarded.contains("hello"));
    // The borrower's machine and the originating item IDs do not.
    for leaked in [
        "client_metadata",
        "borrower-machine-fingerprint",
        "at_1",
        "msg_1",
    ] {
        assert!(
            !forwarded.contains(leaked),
            "donor received {leaked}: {forwarded}",
        );
    }
}

#[tokio::test]
async fn pool_additional_tools_cannot_smuggle_a_hosted_tool_to_a_donor() {
    // The input-item tool form must not become a bypass for the hosted-tool
    // rule that the top-level `tools` field already enforces.
    let mut f = Fixture::new("additional-tools-hosted");
    let (primary, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (alternate, seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = primary.url.clone();
    f.config.accounts[1].responses_url = alternate.url.clone();
    let pool = f.open();
    let token = read_secret(&f.config.members[0].token_file).expect("member key");

    for hosted in [
        serde_json::json!({"type": "file_search", "vector_store_ids": ["donor-store"]}),
        serde_json::json!({"type": "web_search"}),
        serde_json::json!({"type": "mcp", "connector_id": "donor-connector"}),
    ] {
        let body = serde_json::json!({
            "model": "codex-test",
            "store": false,
            "input": [
                {"type": "additional_tools", "role": "developer", "tools": [
                    {"type": "namespace", "name": "functions", "tools": [hosted]}
                ]},
                {"type": "message", "role": "user", "content": "hello"}
            ]
        });
        let body = serde_json::to_string(&body).expect("request JSON");
        let status = request(&f, &pool, &token, &body).await.0;
        f.log.record(("hosted tool rejected", status));
        assert!(matches!(
            status,
            StatusCode::CONFLICT | StatusCode::TOO_MANY_REQUESTS
        ));
        assert!(seen.lock().expect("donor calls").is_empty());
    }
}

#[tokio::test]
async fn pool_borrow_only_member_draws_on_shared_capacity_within_its_limits() {
    // The GI Labs shape: more operators than subscriptions, so some members
    // contribute nothing and consume only what donors explicitly grant them.
    let mut f = Fixture::new("borrow-only-member");
    let (donor, seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[1].responses_url = donor.url.clone();
    f.config.accounts[1].shared_with = vec!["carol".into()];
    f.config.accounts[1].max_shared_requests = Some(2);
    f.config.accounts[0].shared_with.clear();
    f.config.members.push(PoolMember {
        id: "carol".into(),
        token_file: secret(f.directory.path(), "carol"),
        personal_account: None,
        max_borrowed_requests: Some(3),
        max_borrowed_tokens: None,
        max_concurrent_borrowed: None,
    });
    let pool = f.open();
    let carol = read_secret(&f.config.members[2].token_file).expect("member key");

    // No personal tier to exhaust first: the shared tier is reachable at once.
    let (status, _) = request(&f, &pool, &carol, CONTEXT).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(request(&f, &pool, &carol, CONTEXT).await.0, StatusCode::OK);
    assert_eq!(seen.lock().expect("donor").len(), 2);

    // The donor's own sharing budget still stops her, not her borrower cap.
    let (status, _) = request(&f, &pool, &carol, CONTEXT).await;
    f.log.record(("third request", status));
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(seen.lock().expect("donor").len(), 2);
    assert_eq!(
        pool.runtime.lock().expect("ledger").ledger.borrowers.get("carol").copied(),
        Some(2)
    );
}

#[test]
fn pool_rejects_a_borrow_only_member_no_account_shares_with() {
    // Silently accepting one would leave an operator with a key that can never
    // work, and no indication of why.
    let mut f = Fixture::new("borrow-only-unshared");
    f.config.members.push(PoolMember {
        id: "dave".into(),
        token_file: secret(f.directory.path(), "dave"),
        personal_account: None,
        max_borrowed_requests: Some(3),
        max_borrowed_tokens: None,
        max_concurrent_borrowed: None,
    });
    let error = f.config.validate().expect_err("must reject");
    f.log.record(("validation error", error.to_string()));
    assert!(error.to_string().contains("shared_with"));
}

#[tokio::test]
async fn pool_records_capacity_and_liveness_from_real_traffic() {
    // Operators need to see remaining headroom and dead logins without
    // spending quota on a probe, so the ledger carries what real requests saw.
    let mut f = Fixture::new("observations");
    let log = f.log.clone();
    let healthy = Router::new().route(
        "/v1/responses",
        post(move |_h: HeaderMap, _b: Bytes| {
            let log = log.clone();
            async move {
                log.record("holder answering with capacity");
                let mut response = Response::new(Body::from(SUCCESS));
                for (name, value) in [
                    ("x-codex-primary-used-percent", "96"),
                    ("x-codex-primary-reset-after-seconds", "551476"),
                ] {
                    response.headers_mut().insert(
                        axum::http::HeaderName::from_static(name),
                        HeaderValue::from_static(value),
                    );
                }
                response
            }
        }),
    );
    let healthy = serve(healthy).await;
    // A login invalidated upstream (password reset, "log out everywhere").
    let (dead, _) = fake_holder(
        f.log.clone(),
        StatusCode::UNAUTHORIZED,
        r#"{"error":{"type":"invalid_request_error"}}"#,
    )
    .await;
    f.config.accounts[0].responses_url = healthy.url.clone();
    f.config.accounts[1].responses_url = dead.url.clone();
    let pool = f.open();

    let alice = read_secret(&f.config.members[0].token_file).expect("member key");
    assert_eq!(request(&f, &pool, &alice, CONTEXT).await.0, StatusCode::OK);
    let bob = read_secret(&f.config.members[1].token_file).expect("member key");
    assert_eq!(
        request(&f, &pool, &bob, CONTEXT).await.0,
        StatusCode::UNAUTHORIZED
    );

    let runtime = pool.runtime.lock().expect("ledger");
    let healthy_seen = runtime.ledger.accounts["alice-account"].observed.clone().expect("healthy");
    let dead_seen = runtime.ledger.accounts["bob-account"].observed.clone().expect("dead");
    f.log.record(("observations", &healthy_seen.outcome, &dead_seen.outcome));

    assert_eq!(healthy_seen.outcome, "ok");
    assert_eq!(healthy_seen.primary_used_percent, Some(96));
    assert_eq!(healthy_seen.primary_reset_after_seconds, Some(551_476));
    assert!(healthy_seen.at > 0);
    // A dead login is recorded with its status so it can be told apart from a
    // merely exhausted account, which is recoverable on its own schedule.
    assert_eq!(dead_seen.outcome, "rejected:401");
    assert_eq!(dead_seen.primary_used_percent, None);
}

/// Seed what real traffic would have recorded for an account.
fn observe(pool: &Arc<CredentialPool>, account: &str, outcome: &str, used: Option<u64>, at: u64) {
    let mut runtime = pool.runtime.lock().expect("ledger");
    runtime.ledger.accounts.entry(account.into()).or_default().observed =
        Some(AccountObservation {
            at,
            outcome: outcome.into(),
            primary_used_percent: used,
            secondary_used_percent: None,
            primary_reset_after_seconds: Some(600_000),
            primary_window_minutes: Some(10_080),
        });
}

async fn capacity(pool: &Arc<CredentialPool>, key: &str, accept: &str) -> (StatusCode, String) {
    let response = pool
        .router()
        .oneshot(
            Request::get("/v1/capacity")
                .header("authorization", format!("Bearer {key}"))
                .header("accept", accept)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("capacity response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), MAX_REQUEST_BYTES)
        .await
        .expect("body");
    (status, String::from_utf8(bytes.to_vec()).expect("utf8"))
}

#[tokio::test]
async fn pool_capacity_requires_a_member_key() {
    let f = Fixture::new("capacity-auth");
    let pool = f.open();
    let holder_key = read_secret(&f.config.accounts[0].holder_token_file).expect("holder key");
    for key in ["not-a-key", holder_key.as_str()] {
        let (status, body) = capacity(&pool, key, "application/json").await;
        f.log.record(("unauthorised capacity", status, &body));
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(!body.contains("left_percent"));
    }
}

#[tokio::test]
async fn pool_capacity_reports_shared_capacity_only_in_aggregate() {
    let f = Fixture::new("capacity-aggregate");
    let pool = f.open();
    let now = now_seconds().expect("clock");
    observe(&pool, "alice-account", "ok", Some(5), now - 30);
    observe(&pool, "bob-account", "ok", Some(40), now - 60);
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let (status, body) = capacity(&pool, &alice, "application/json").await;
    f.log.record(("capacity json", &body));
    assert_eq!(status, StatusCode::OK);
    let report: serde_json::Value = serde_json::from_str(&body).expect("json report");

    assert_eq!(report["member"], "alice");
    assert_eq!(report["personal"]["state"], "available");
    assert_eq!(report["personal"]["left_percent"], 95);
    assert_eq!(report["shared"]["accounts_available"], 1);
    assert_eq!(report["shared"]["left_percent"], 60);
    assert_eq!(report["shared"]["borrow_limit"], 4);
    // Bob's account keeps one of its two slots for Bob, and lends the other.
    assert_eq!(report["shared"]["lending_slots"], 1);
    assert_eq!(report["shared"]["lending_slots_in_use"], 0);
    // Reset figures are aged by the observation's age, never reported stale.
    assert!(report["personal"]["resets_in_seconds"].as_u64().expect("reset") <= 600_000 - 30);

    // The donor is described only by how much capacity it has: no account
    // identity, owner, or anything else that says whose subscription it is.
    for leaked in ["bob-account", "\"bob\"", "alice-account", "owner", "plan"] {
        assert!(
            !body.contains(leaked),
            "capacity report leaked {leaked}: {body}"
        );
    }
}

#[tokio::test]
async fn pool_capacity_distinguishes_exhausted_dead_and_borrow_only() {
    let mut f = Fixture::new("capacity-states");
    f.config.members.push(PoolMember {
        id: "carol".into(),
        token_file: secret(f.directory.path(), "carol"),
        personal_account: None,
        max_borrowed_requests: Some(3),
        max_borrowed_tokens: None,
        max_concurrent_borrowed: None,
    });
    f.config.accounts[0].shared_with.push("carol".into());
    f.config.accounts[1].shared_with.push("carol".into());
    let pool = f.open();
    let now = now_seconds().expect("clock");
    observe(&pool, "alice-account", "rejected:401", None, now - 10);
    observe(&pool, "bob-account", "quota", None, now - 10);
    pool.runtime
        .lock()
        .expect("ledger")
        .ledger
        .accounts
        .get_mut("bob-account")
        .expect("usage")
        // Off the hour boundary: the text rounds down to whole hours, and a
        // clock tick between seeding and rendering must not turn 2h into 1h.
        .exhausted_until = now + 7_500;

    let carol = read_secret(&f.config.members[2].token_file).expect("member key");
    let (status, body) = capacity(&pool, &carol, "application/json").await;
    f.log.record(("borrow-only capacity", &body));
    assert_eq!(status, StatusCode::OK);
    let report: serde_json::Value = serde_json::from_str(&body).expect("json report");
    // A borrow-only member has no personal tier to report at all.
    assert!(report.get("personal").is_none());
    // A dead login and an exhausted account are both unusable, but only the
    // exhausted one recovers by itself, and the report says when.
    assert_eq!(report["shared"]["accounts_available"], 0);
    let recovery = report["shared"]["next_recovery_in_seconds"].as_u64().expect("recovery");
    assert!((7_490..=7_500).contains(&recovery));

    let (_, text) = capacity(&pool, &carol, "text/plain").await;
    f.log.record(("borrow-only text", &text));
    assert!(text.contains("personal   none (borrow-only)"));
    assert!(text.contains("shared     none available"));
    assert!(text.contains("next recovers in 2h"));
    assert!(text.contains("borrowing  0 of 3 requests"));

    let bob = read_secret(&f.config.members[1].token_file).expect("member key");
    let (_, text) = capacity(&pool, &bob, "text/plain").await;
    f.log.record(("exhausted owner text", &text));
    assert!(text.contains("personal   0% left (exhausted) · resets in 2h"));
}

// ----- Routing around broken accounts and waiting out overloads -----------

/// One scripted reply: status, body, and an optional `retry-after`.
type Reply = (StatusCode, &'static str, Option<&'static str>);

/// A holder that answers from a script, repeating the final reply forever.
async fn scripted_holder(log: Arc<TestLog>, script: Vec<Reply>) -> (Server, Arc<Mutex<usize>>) {
    let calls = Arc::new(Mutex::new(0_usize));
    let counter = calls.clone();
    let router = Router::new().route(
        "/v1/responses",
        post(move |_headers: HeaderMap, _body: Bytes| {
            let log = log.clone();
            let counter = counter.clone();
            let script = script.clone();
            async move {
                let call = {
                    let mut calls = counter.lock().expect("calls");
                    *calls += 1;
                    *calls
                };
                let (status, body, retry_after) = script[(call - 1).min(script.len() - 1)];
                log.record(("scripted holder", call, status, retry_after));
                let mut response = Response::new(Body::from(body));
                *response.status_mut() = status;
                if let Some(value) = retry_after {
                    response.headers_mut().insert("retry-after", HeaderValue::from_static(value));
                }
                response
            }
        }),
    );
    (serve(router).await, calls)
}

/// Add a third member and account, shared with alice, to the standard fixture.
fn add_carol(f: &mut Fixture) {
    f.config.members.push(PoolMember {
        id: "carol".into(),
        token_file: secret(f.directory.path(), "carol"),
        personal_account: Some("carol-account".into()),
        max_borrowed_requests: Some(4),
        max_borrowed_tokens: None,
        max_concurrent_borrowed: None,
    });
    f.config.accounts.push(PoolAccount {
        id: "carol-account".into(),
        owner: "carol".into(),
        responses_url: "http://127.0.0.1:19002/v1/responses".into(),
        holder_token_file: secret(f.directory.path(), "carol-holder"),
        shared_with: vec!["alice".into()],
        max_concurrent_requests: 2,
        owner_reserved_slots: 1,
        max_shared_requests: Some(4),
        max_shared_tokens: None,
        max_shared_threads: None,
    });
}

fn calls(counter: &Arc<Mutex<usize>>) -> usize {
    *counter.lock().expect("calls")
}

#[tokio::test]
async fn pool_http_dead_donor_is_routed_around_and_sits_out_a_cooldown() {
    let mut f = Fixture::new("dead-donor");
    add_carol(&mut f);
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    // bob's login was invalidated upstream; carol is healthy.
    let (dead, dead_calls) = scripted_holder(
        f.log.clone(),
        vec![(StatusCode::UNAUTHORIZED, r#"{"error":"login"}"#, None)],
    )
    .await;
    let (healthy, healthy_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = dead.url.clone();
    f.config.accounts[2].responses_url = healthy.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    // Borrowing was authorised by alice's quota fault, so a colleague's dead
    // login must not fail her turn: the pool moves on to the next donor.
    let (status, body) = request(&f, &pool, &alice, CONTEXT).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), SUCCESS.as_bytes());
    assert_eq!(calls(&dead_calls), 1);
    assert_eq!(healthy_seen.lock().expect("healthy").len(), 1);
    {
        let runtime = pool.runtime.lock().expect("ledger");
        let bob = &runtime.ledger.accounts["bob-account"];
        f.log.record((
            "dead donor health",
            bob.consecutive_failures,
            bob.unhealthy_until,
        ));
        assert_eq!(bob.consecutive_failures, 1);
        assert!(bob.unhealthy_until > now_seconds().expect("clock"));
        assert_eq!(
            bob.observed.as_ref().expect("observed").outcome,
            "rejected:401"
        );
    }

    // The dead donor now sits out its cooldown, so the next borrowed request
    // goes straight to the healthy one instead of rediscovering the failure.
    assert_eq!(request(&f, &pool, &alice, CONTEXT).await.0, StatusCode::OK);
    assert_eq!(calls(&dead_calls), 1, "cooling-down donor must be skipped");
    assert_eq!(healthy_seen.lock().expect("healthy").len(), 2);
}

/// A holder address nothing listens on yet, and a way to start a holder there.
async fn vacant_holder_address() -> (String, std::net::SocketAddr) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    drop(listener);
    (format!("http://{address}/v1/responses"), address)
}

/// Record a donor as having just failed to connect, as an earlier request would.
fn seed_failure(pool: &CredentialPool, account: &str, outcome: &str) {
    let now = now_seconds().expect("clock");
    let mut runtime = pool.runtime.lock().expect("ledger");
    let usage = runtime.ledger.accounts.entry(account.to_owned()).or_default();
    usage.consecutive_failures = 3;
    usage.unhealthy_until = now + 600;
    usage.observed = Some(AccountObservation {
        at: now,
        outcome: outcome.to_owned(),
        primary_used_percent: None,
        secondary_used_percent: None,
        primary_reset_after_seconds: None,
        primary_window_minutes: None,
    });
}

#[tokio::test]
async fn pool_http_unreachable_donor_is_waited_for_until_it_answers() {
    // Regression: on 2026-09-17 a few seconds without a tailnet path to the
    // only donor with allowance left refused two sessions' calls at once, and
    // Codex never retries that refusal. The request now waits and probes.
    let mut f = Fixture::new("unreachable-donor-returns");
    f.config.admission_wait_seconds = 30;
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (donor_url, donor_address) = vacant_holder_address().await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor_url;
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");
    let (router, donor_seen) = fake_holder_router(f.log.clone(), StatusCode::OK, SUCCESS);
    let returning = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let listener = tokio::net::TcpListener::bind(donor_address).await.expect("rebind");
        serve_on(listener, router)
    });

    let started = std::time::Instant::now();
    let (status, body) = request(&f, &pool, &alice, CONTEXT).await;
    let elapsed = started.elapsed();
    f.log.record(("served after", elapsed));

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), SUCCESS.as_bytes());
    assert!(
        elapsed >= Duration::from_millis(1_500),
        "waited for the holder"
    );
    assert_eq!(donor_seen.lock().expect("donor").len(), 1);
    {
        let runtime = pool.runtime.lock().expect("ledger");
        let bob = &runtime.ledger.accounts["bob-account"];
        assert_eq!(
            bob.consecutive_failures, 0,
            "success clears the failure streak"
        );
        assert_eq!(bob.observed.as_ref().expect("observed").outcome, "ok");
    }
    drop(returning.await.expect("holder task"));
}

#[tokio::test]
async fn pool_http_donor_that_stays_unreachable_is_refused_after_the_wait_and_says_so() {
    let mut f = Fixture::new("unreachable-donor-stays-down");
    // Only the unreachable-holder wait: a busy slot would still be refused at
    // once, and the holder is waited for regardless.
    f.config.unreachable_wait_seconds = 3;
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (donor_url, _) = vacant_holder_address().await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor_url;
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let started = std::time::Instant::now();
    let (status, body) = request(&f, &pool, &alice, CONTEXT).await;
    let elapsed = started.elapsed();
    f.log.record(("refused after", elapsed));

    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(elapsed >= Duration::from_secs(3), "held for the whole wait");
    assert!(elapsed < Duration::from_secs(6), "and no longer");
    let error: serde_json::Value = serde_json::from_slice(&body).expect("structured error");
    assert_eq!(error["error"]["code"], "no_eligible_account");
    let message = error["error"]["message"].as_str().expect("message");
    assert!(
        message.contains("offline, its holder not reachable"),
        "{message}"
    );
    assert!(
        message.contains("for the shared account to come back"),
        "{message}"
    );
    assert!(
        message.ends_with("Try again once it is back online."),
        "{message}"
    );
    let runtime = pool.runtime.lock().expect("ledger");
    let bob = &runtime.ledger.accounts["bob-account"];
    assert!(bob.consecutive_failures >= 2, "the holder was probed again");
    assert_eq!(
        bob.observed.as_ref().expect("observed").outcome,
        "unreachable"
    );
}

/// A holder address that accepts each connection and closes it after `delay`
/// without answering, the way an attempt over a broken network path fails
/// only when a timeout runs out.
async fn slow_failing_holder_address(delay: Duration) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let task = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                drop(socket);
            });
        }
    });
    (format!("http://{address}/v1/responses"), task)
}

#[tokio::test]
async fn pool_http_unreachable_wait_counts_the_time_spent_failing_to_connect() {
    // Regression: on 2026-09-17 the three-minute wait counted only the pauses
    // between probes, not the ten-second connect timeout each probe ran into,
    // and held a turn for five minutes and twenty seconds.
    let mut f = Fixture::new("unreachable-wait-on-the-clock");
    f.config.unreachable_wait_seconds = 2;
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (donor_url, donor) = slow_failing_holder_address(Duration::from_millis(1_500)).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor_url;
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let started = std::time::Instant::now();
    let (status, body) = request(&f, &pool, &alice, CONTEXT).await;
    let elapsed = started.elapsed();
    f.log.record(("refused after", elapsed, &body));

    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    // The first attempt fails at 1.5 s and the wait begins; the probe one
    // second later fails at 4 s, by when the two-second budget is spent.
    // Counting only the pauses would probe once more and refuse at 6.5 s.
    assert!(
        elapsed >= Duration::from_millis(3_500),
        "waited and probed: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(5_300),
        "failed attempts count against the wait: {elapsed:?}"
    );
    donor.abort();
}

#[tokio::test]
async fn pool_http_unreachable_donor_is_waited_for_longer_than_a_busy_slot() {
    // An internet drop lasts minutes, so an unreachable holder has its own,
    // longer wait, and the turn carries on by itself once it answers.
    let mut f = Fixture::new("unreachable-longer-wait");
    f.config.admission_wait_seconds = 1;
    f.config.unreachable_wait_seconds = 20;
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (donor_url, donor_address) = vacant_holder_address().await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor_url;
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");
    let (router, donor_seen) = fake_holder_router(f.log.clone(), StatusCode::OK, SUCCESS);
    let returning = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        let listener = tokio::net::TcpListener::bind(donor_address).await.expect("rebind");
        serve_on(listener, router)
    });

    let started = std::time::Instant::now();
    let (status, body) = request(&f, &pool, &alice, CONTEXT).await;
    let elapsed = started.elapsed();
    f.log.record(("served after", elapsed));

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), SUCCESS.as_bytes());
    assert!(
        elapsed >= Duration::from_millis(2_500),
        "outlasted the one-second slot wait: {elapsed:?}"
    );
    assert_eq!(donor_seen.lock().expect("donor").len(), 1);
    drop(returning.await.expect("holder task"));
}

#[tokio::test]
async fn pool_http_requests_held_through_an_outage_share_the_returning_holder() {
    // After an outage several held sessions reach the returning holder at
    // once. The one that finds its only lending slot taken must keep waiting,
    // although the one-second slot wait ran out long ago, and must take the
    // slot as soon as it frees rather than at its next probe.
    let mut f = Fixture::new("unreachable-returns-busy");
    f.config.admission_wait_seconds = 1;
    f.config.unreachable_wait_seconds = 20;
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (donor_url, donor_address) = vacant_holder_address().await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor_url;
    f.config.accounts[1].max_shared_requests = None;
    f.config.members[0].max_borrowed_requests = None;
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");
    let call = || {
        let pool = pool.clone();
        let alice = alice.clone();
        tokio::spawn(async move { open_stream(&pool, &alice).await })
    };
    // Staggered, so each has failed to reach the holder itself: the first
    // probes at 1 s and 3 s, the second at 1.3 s and 3.3 s.
    let first = call();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let second = call();

    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert!(
        !first.is_finished() && !second.is_finished(),
        "both are held for the holder"
    );
    let gate = Arc::new(tokio::sync::Notify::new());
    let listener = tokio::net::TcpListener::bind(donor_address).await.expect("rebind");
    let _donor = serve_on(listener, gated_holder_router(gate.clone()));

    // Both probe about three seconds in; one takes the slot.
    tokio::time::timeout(Duration::from_secs(10), async {
        while !first.is_finished() && !second.is_finished() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("one call reached the returning holder");
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    let (served, waiting) = if first.is_finished() {
        (first, second)
    } else {
        (second, first)
    };
    assert!(
        !waiting.is_finished(),
        "the other keeps waiting rather than being refused"
    );
    let served = served.await.expect("task");
    assert_eq!(served.status(), StatusCode::OK);

    gate.notify_one();
    let body = axum::body::to_bytes(served.into_body(), MAX_REQUEST_BYTES)
        .await
        .expect("first body");
    assert!(body.ends_with(SUCCESS.as_bytes()));
    // Well inside the five-second probe delay due next: the freed slot wakes it.
    let second = tokio::time::timeout(Duration::from_millis(2_500), waiting)
        .await
        .expect("admitted as soon as the slot freed")
        .expect("task");
    f.log.record(("waited request", second.status()));
    assert_eq!(second.status(), StatusCode::OK);
    gate.notify_one();
    let body = axum::body::to_bytes(second.into_body(), MAX_REQUEST_BYTES)
        .await
        .expect("second body");
    assert!(body.ends_with(SUCCESS.as_bytes()));
}

#[tokio::test]
async fn pool_http_unreachable_donor_is_not_waited_for_when_another_can_serve() {
    let mut f = Fixture::new("unreachable-donor-alternative");
    f.config.admission_wait_seconds = 30;
    add_carol(&mut f);
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (donor_url, _) = vacant_holder_address().await;
    let (healthy, healthy_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor_url;
    f.config.accounts[2].responses_url = healthy.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let started = std::time::Instant::now();
    let (status, _) = request(&f, &pool, &alice, CONTEXT).await;
    f.log.record(("served after", started.elapsed()));
    assert_eq!(status, StatusCode::OK);
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "no wait while carol can serve"
    );
    assert_eq!(healthy_seen.lock().expect("healthy").len(), 1);
}

#[tokio::test]
async fn pool_http_donor_cooling_down_after_a_lost_connection_is_probed_not_refused() {
    // Regression: a request arriving during the cooldown an earlier
    // unreachable attempt started was refused at once ("cooling down") even
    // though the holder was back.
    let mut f = Fixture::new("unreachable-cooldown-probed");
    f.config.admission_wait_seconds = 30;
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (donor, donor_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor.url.clone();
    let pool = f.open();
    seed_failure(&pool, "bob-account", "unreachable");
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let started = std::time::Instant::now();
    let (status, body) = request(&f, &pool, &alice, CONTEXT).await;
    f.log.record(("served after", started.elapsed()));
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), SUCCESS.as_bytes());
    assert_eq!(donor_seen.lock().expect("donor").len(), 1);
    assert_eq!(
        pool.runtime.lock().expect("ledger").ledger.accounts["bob-account"].unhealthy_until,
        0,
        "the probe's success ends the cooldown for everyone"
    );
}

#[tokio::test]
async fn pool_http_donor_cooling_down_after_a_rejected_login_is_still_refused_at_once() {
    let mut f = Fixture::new("rejected-login-cooldown");
    f.config.admission_wait_seconds = 30;
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (donor, donor_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor.url.clone();
    let pool = f.open();
    seed_failure(&pool, "bob-account", "rejected:401");
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let started = std::time::Instant::now();
    let (status, body) = request(&f, &pool, &alice, CONTEXT).await;
    f.log.record(("refused after", started.elapsed(), &body));
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "a dead login is not waited for"
    );
    assert!(donor_seen.lock().expect("donor").is_empty());
    let error: serde_json::Value = serde_json::from_slice(&body).expect("structured error");
    let message = error["error"]["message"].as_str().expect("message");
    assert!(
        message.contains("sitting out a cooldown after failing"),
        "{message}"
    );
}

#[tokio::test]
async fn pool_http_broken_personal_login_never_borrows_and_is_retried_each_time() {
    let mut f = Fixture::new("broken-personal");
    let (personal, personal_calls) = scripted_holder(
        f.log.clone(),
        vec![(StatusCode::UNAUTHORIZED, r#"{"error":"login"}"#, None)],
    )
    .await;
    let (donor, donor_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    // A broken own login is not a quota fault: it never spends a colleague's
    // allowance, and the member sees the real failure.
    for attempt in 1..=2 {
        let (status, _) = request(&f, &pool, &alice, CONTEXT).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // Unlike a donor, the own account is not skipped during a cooldown, so
        // it is noticed the moment it is re-authenticated.
        assert_eq!(calls(&personal_calls), attempt);
    }
    assert!(donor_seen.lock().expect("donor").is_empty());
    assert!(pool.runtime.lock().expect("ledger").ledger.borrowers.is_empty());
}

#[tokio::test]
async fn pool_http_provider_overload_is_waited_out_on_the_same_account() {
    let mut f = Fixture::new("overload-retry");
    let (personal, personal_calls) = scripted_holder(
        f.log.clone(),
        vec![
            (StatusCode::SERVICE_UNAVAILABLE, "{}", Some("0")),
            (StatusCode::SERVICE_UNAVAILABLE, "{}", Some("0")),
            (StatusCode::OK, SUCCESS, None),
        ],
    )
    .await;
    let (donor, donor_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let (status, body) = request(&f, &pool, &alice, CONTEXT).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), SUCCESS.as_bytes());
    // Waited out twice on the same account; an overload is not a reason to
    // spend a colleague's allowance, nor evidence the account is broken.
    assert_eq!(calls(&personal_calls), 3);
    assert!(donor_seen.lock().expect("donor").is_empty());
    let runtime = pool.runtime.lock().expect("ledger");
    let alice_usage = &runtime.ledger.accounts["alice-account"];
    assert_eq!(alice_usage.consecutive_failures, 0);
    assert_eq!(
        alice_usage.observed.as_ref().expect("observed").outcome,
        "ok"
    );
}

#[tokio::test]
async fn pool_http_overload_beyond_the_retry_bound_is_returned_to_the_client() {
    let mut f = Fixture::new("overload-bounded");
    let (personal, personal_calls) = scripted_holder(
        f.log.clone(),
        vec![(StatusCode::SERVICE_UNAVAILABLE, "{}", Some("0"))],
    )
    .await;
    f.config.accounts[0].responses_url = personal.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let (status, _) = request(&f, &pool, &alice, CONTEXT).await;
    f.log.record(("bounded overload", status, calls(&personal_calls)));
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    // One initial attempt plus the bounded number of retries, and no more.
    assert_eq!(
        calls(&personal_calls),
        1 + OVERLOAD_RETRY_MAX_ATTEMPTS as usize
    );
}

#[tokio::test]
async fn pool_http_request_errors_do_not_mark_an_account_broken() {
    // A malformed request is the request's fault. Recording it would make a
    // healthy account read as broken and push it out of borrowing.
    let mut f = Fixture::new("request-error-health");
    let (personal, _) = scripted_holder(
        f.log.clone(),
        vec![(StatusCode::BAD_REQUEST, r#"{"error":"bad request"}"#, None)],
    )
    .await;
    f.config.accounts[0].responses_url = personal.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");
    assert_eq!(
        request(&f, &pool, &alice, CONTEXT).await.0,
        StatusCode::BAD_REQUEST
    );
    let runtime = pool.runtime.lock().expect("ledger");
    let recorded = runtime.ledger.accounts.get("alice-account");
    assert!(recorded.is_none_or(|u| u.consecutive_failures == 0 && u.observed.is_none()));
}

// ----- Depletion-aware donor selection ------------------------------------

/// Seed a donor observation: `used` percent of a weekly window that resets
/// `resets_in` seconds after `at`.
fn observe_window(pool: &Arc<CredentialPool>, account: &str, used: u64, resets_in: u64, at: u64) {
    let mut runtime = pool.runtime.lock().expect("ledger");
    runtime.ledger.accounts.entry(account.into()).or_default().observed =
        Some(AccountObservation {
            at,
            outcome: "ok".into(),
            primary_used_percent: Some(used),
            secondary_used_percent: None,
            primary_reset_after_seconds: Some(resets_in),
            primary_window_minutes: Some(10_080),
        });
}

#[tokio::test]
async fn pool_borrowing_spends_capacity_that_would_otherwise_expire_unused() {
    let mut f = Fixture::new("scored-donors");
    add_carol(&mut f);
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (listed_first, first_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    let (expiring, expiring_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = listed_first.url.clone();
    f.config.accounts[2].responses_url = expiring.url.clone();
    let pool = f.open();
    let now = now_seconds().expect("clock");
    // bob is listed first with 90% left and six days to go. carol has 70% left
    // but her window resets tomorrow, so most of it will expire unused unless
    // it is spent first. Configuration order used to pick bob regardless.
    observe_window(&pool, "bob-account", 10, 6 * 86_400, now);
    observe_window(&pool, "carol-account", 30, 86_400, now);
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    assert_eq!(request(&f, &pool, &alice, CONTEXT).await.0, StatusCode::OK);
    f.log.record((
        "scored choice",
        first_seen.lock().expect("first").len(),
        expiring_seen.lock().expect("expiring").len(),
    ));
    assert_eq!(expiring_seen.lock().expect("expiring").len(), 1);
    assert!(first_seen.lock().expect("first").is_empty());
}

#[tokio::test]
async fn pool_borrowing_spreads_load_when_donors_have_no_telemetry_yet() {
    let mut f = Fixture::new("spread-donors");
    add_carol(&mut f);
    f.config.members[0].max_borrowed_requests = Some(10);
    for account in &mut f.config.accounts {
        account.max_shared_requests = Some(10);
    }
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (bob, bob_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    let (carol, carol_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = bob.url.clone();
    f.config.accounts[2].responses_url = carol.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    for _ in 0..4 {
        assert_eq!(request(&f, &pool, &alice, CONTEXT).await.0, StatusCode::OK);
    }
    let (bob_calls, carol_calls) = (
        bob_seen.lock().expect("bob").len(),
        carol_seen.lock().expect("carol").len(),
    );
    f.log.record(("spread", bob_calls, carol_calls));
    // Equal scores go to whichever donor has served least this window, rather
    // than draining whichever happens to be listed first.
    assert_eq!((bob_calls, carol_calls), (2, 2));
}

#[test]
fn observed_capacity_treats_a_window_that_has_since_reset_as_full() {
    let observed_at = 1_000_000;
    let week = 7 * 86_400;
    let usage = AccountUsage {
        observed: Some(AccountObservation {
            at: observed_at,
            outcome: "ok".into(),
            primary_used_percent: Some(95),
            secondary_used_percent: None,
            primary_reset_after_seconds: Some(3_600),
            primary_window_minutes: Some(10_080),
        }),
        ..AccountUsage::default()
    };

    // Before the recorded reset, the observation stands as recorded.
    let before = observed_capacity(Some(&usage), 0, observed_at + 60);
    assert!((before.remaining_fraction.expect("remaining") - 0.05).abs() < 1e-9);

    // Two hours later the window rolled over an hour ago: it has been refilled
    // and sits at the start of its next window, not at 5% left.
    let after = observed_capacity(Some(&usage), 0, observed_at + 7_200);
    assert_eq!(after.remaining_fraction, Some(1.0));
    let next_reset = after.reset_at.expect("next reset").timestamp() as u64;
    assert_eq!(next_reset, observed_at + 3_600 + week);
    assert_eq!(after.window_seconds, Some(week as u32));
}

// ----- Live policy reload -------------------------------------------------

#[tokio::test]
async fn pool_reload_applies_sharing_changes_without_a_restart() {
    let mut f = Fixture::new("reload-sharing");
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (donor, donor_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor.url.clone();
    // bob has not yet agreed to share with alice.
    f.config.accounts[1].shared_with.clear();
    f.config.accounts[0].shared_with.clear();
    // A borrow-only member would need someone to share with them, so keep
    // bob's own validation happy by leaving nobody borrow-only.
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    assert_eq!(
        request(&f, &pool, &alice, CONTEXT).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert!(donor_seen.lock().expect("donor").is_empty());
    let exhausted_before =
        pool.runtime.lock().expect("ledger").ledger.accounts["alice-account"].exhausted_until;

    // The operator grants sharing and reloads; no restart, nothing dropped.
    let mut updated = f.config.clone();
    updated.accounts[1].shared_with = vec!["alice".into()];
    pool.reload(updated).expect("reload");

    assert_eq!(request(&f, &pool, &alice, CONTEXT).await.0, StatusCode::OK);
    assert_eq!(donor_seen.lock().expect("donor").len(), 1);
    // State keyed by identity carried straight across the reload.
    let runtime = pool.runtime.lock().expect("ledger");
    assert_eq!(
        runtime.ledger.accounts["alice-account"].exhausted_until,
        exhausted_before
    );
    assert_eq!(runtime.ledger.borrowers.get("alice").copied(), Some(1));
}

#[tokio::test]
async fn pool_reload_keeps_in_flight_streams_on_the_policy_they_started_with() {
    let mut f = Fixture::new("reload-in-flight");
    let release = Arc::new(tokio::sync::Notify::new());
    let gate = release.clone();
    // A holder that sends half a response, then waits to be told to finish.
    let router = Router::new().route(
        "/v1/responses",
        post(move |_headers: HeaderMap, _body: Bytes| {
            let gate = gate.clone();
            async move {
                let stream = futures::stream::unfold(0, move |step| {
                    let gate = gate.clone();
                    async move {
                        match step {
                            0 => {
                                Some((Ok::<_, std::convert::Infallible>(Bytes::from("part1;")), 1))
                            }
                            1 => {
                                gate.notified().await;
                                Some((Ok(Bytes::from("part2")), 2))
                            }
                            _ => None,
                        }
                    }
                });
                Response::new(Body::from_stream(stream))
            }
        }),
    );
    let original = serve(router).await;
    let (replacement, replacement_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = original.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let response = pool
        .router()
        .oneshot(
            Request::post("/v1/responses")
                .header("authorization", format!("Bearer {alice}"))
                .header("content-type", "application/json")
                .body(Body::from(CONTEXT))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);

    // Mid-stream, the operator points alice's account at a different holder.
    let mut updated = f.config.clone();
    updated.accounts[0].responses_url = replacement.url.clone();
    pool.reload(updated).expect("reload");

    // The in-flight stream is unaffected and completes from its original holder.
    release.notify_one();
    let body = axum::body::to_bytes(response.into_body(), MAX_REQUEST_BYTES)
        .await
        .expect("streamed body");
    f.log.record(("in-flight body", &body));
    assert_eq!(body.as_ref(), b"part1;part2");
    assert_eq!(
        pool.runtime.lock().expect("ledger").in_flight.get("alice-account").copied(),
        Some(0),
        "the lease must be released against the right account after reload"
    );

    // New requests use the reloaded policy.
    assert_eq!(request(&f, &pool, &alice, CONTEXT).await.0, StatusCode::OK);
    assert_eq!(replacement_seen.lock().expect("replacement").len(), 1);
}

#[tokio::test]
async fn pool_reload_revokes_a_removed_member_for_new_requests() {
    let mut f = Fixture::new("reload-revoke");
    let (holder, _) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[1].responses_url = holder.url.clone();
    let pool = f.open();
    let bob = read_secret(&f.config.members[1].token_file).expect("member key");
    assert_eq!(request(&f, &pool, &bob, CONTEXT).await.0, StatusCode::OK);

    // Remove bob and everything that referenced him.
    let mut updated = f.config.clone();
    updated.members.retain(|m| m.id != "bob");
    updated.accounts.retain(|a| a.owner != "bob");
    for account in &mut updated.accounts {
        account.shared_with.retain(|id| id != "bob");
    }
    pool.reload(updated).expect("reload");

    assert_eq!(
        request(&f, &pool, &bob, CONTEXT).await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn pool_reload_rejects_unsafe_or_invalid_policy_and_keeps_serving() {
    let mut f = Fixture::new("reload-rejects");
    let (holder, holder_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = holder.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let mut window = f.config.clone();
    window.budget_window_seconds = 60;
    let mut ledger = f.config.clone();
    ledger.state_file = f.directory.path().join("another-ledger.json");
    let mut invalid = f.config.clone();
    invalid.accounts[0].owner = "nobody".into();
    let mut unreadable_key = f.config.clone();
    unreadable_key.members[0].token_file = f.directory.path().join("missing.key");

    for (name, candidate) in [
        ("budget window", window),
        ("ledger path", ledger),
        ("invalid owner", invalid),
        ("unreadable key", unreadable_key),
    ] {
        let error = pool.reload(candidate).expect_err(name);
        f.log.record(("rejected reload", name, error.to_string()));
    }

    // Every refusal left the previous policy fully in service.
    assert_eq!(request(&f, &pool, &alice, CONTEXT).await.0, StatusCode::OK);
    assert_eq!(holder_seen.lock().expect("holder").len(), 1);
}

#[tokio::test]
async fn pool_forgetting_recorded_faults_retries_accounts_without_a_restart() {
    let mut f = Fixture::new("forget-faults");
    let (holder, holder_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = holder.url.clone();
    let pool = f.open();
    let now = now_seconds().expect("clock");
    {
        let mut runtime = pool.runtime.lock().expect("ledger");
        // Model a live budget window, so a later request does not roll budgets
        // over and mask whether clearing faults touched them.
        runtime.ledger.window = now / f.config.budget_window_seconds;
        // alice's account was recorded exhausted for days; bob's as a dead login.
        let alice = runtime.ledger.accounts.entry("alice-account".into()).or_default();
        alice.exhausted_until = now + 3 * 86_400;
        let bob = runtime.ledger.accounts.entry("bob-account".into()).or_default();
        bob.consecutive_failures = 3;
        bob.unhealthy_until = now + 1_800;
        bob.shared_requests = 2;
    }
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");
    // With alice exhausted and bob cooling down, nothing is eligible.
    assert_eq!(
        request(&f, &pool, &alice, CONTEXT).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );

    // The provider reset every account early, so the operator clears the faults.
    let cleared = pool.forget_recorded_faults().expect("forget");
    f.log.record(("cleared", &cleared));
    assert_eq!(
        cleared,
        vec!["alice-account".to_owned(), "bob-account".to_owned()]
    );
    // Clearing faults must not replenish borrowing budgets.
    assert_eq!(
        pool.runtime.lock().expect("ledger").ledger.accounts["bob-account"].shared_requests,
        2
    );

    assert_eq!(request(&f, &pool, &alice, CONTEXT).await.0, StatusCode::OK);
    assert_eq!(holder_seen.lock().expect("holder").len(), 1);
    {
        let runtime = pool.runtime.lock().expect("ledger");
        assert_eq!(runtime.ledger.accounts["bob-account"].shared_requests, 2);
        assert_eq!(
            runtime.ledger.accounts["bob-account"].consecutive_failures,
            0
        );
    }
    // Persisted, so the recovery also survives a restart.
    let on_disk: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&f.config.state_file).expect("ledger file"))
            .expect("ledger json");
    assert_eq!(on_disk["accounts"]["alice-account"]["exhausted_until"], 0);
}

// ----- Request size -------------------------------------------------------

/// A turn shaped like a long Codex thread: small text, large base64 images.
fn image_heavy_turn(image_bytes: usize) -> String {
    serde_json::json!({
        "model": "codex-test",
        "store": false,
        "stream": true,
        "input": [{
            "role": "user",
            "content": [
                {"type": "input_text", "text": "compare these screenshots"},
                {"type": "input_image", "image_url": format!("data:image/png;base64,{}", "A".repeat(image_bytes))},
            ],
        }],
    })
    .to_string()
}

/// A real holder for account 0's holder key, in front of `upstream`.
fn real_holder(f: &Fixture, account: &str, upstream: &str) -> Arc<holder::CodexCredentialHolder> {
    let auth_file = secret(f.directory.path(), &format!("native-{account}.json"));
    atomic_json(
        &auth_file,
        &serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {"account_id": account, "access_token": format!("native-token-{account}")}
        }),
    )
    .expect("native login");
    holder::CodexCredentialHolder::open_with_endpoint(
        holder::CodexHolderConfig {
            auth_file,
            account_id: account.into(),
            token_file: f.config.accounts[0].holder_token_file.clone(),
            models: f.config.models.clone(),
            request_timeout_seconds: 30,
            manage_refresh: false,
        },
        upstream.to_owned(),
    )
    .expect("real holder")
}

/// Chunk of a [`counted_body`]. Static, so an oversized body costs no memory.
static BODY_CHUNK: [u8; 1024 * 1024] = [b'A'; 1024 * 1024];

/// A streamed request body of `chunks` MiB that counts how many chunks anyone
/// read, so a test can prove a refusal came before or during buffering.
fn counted_body(chunks: usize) -> (Body, Arc<std::sync::atomic::AtomicUsize>) {
    let read = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = read.clone();
    let stream = futures::stream::iter(0..chunks).map(move |_| {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok::<_, std::io::Error>(Bytes::from_static(&BODY_CHUNK))
    });
    (Body::from_stream(stream), read)
}

/// Post `body` to `router` with a bearer key and optional declared length.
async fn post_body(
    f: &Fixture,
    router: Router,
    token: &str,
    body: Body,
    declared_bytes: Option<u64>,
) -> (StatusCode, Bytes) {
    let mut builder = Request::post("/v1/responses")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    if let Some(bytes) = declared_bytes {
        builder = builder.header("content-length", bytes);
    }
    let response = router.oneshot(builder.body(body).expect("request")).await.expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), MAX_ERROR_BYTES).await.expect("body");
    f.log.record(("response", status, &bytes));
    (status, bytes)
}

fn error_code(body: &[u8]) -> String {
    let error: serde_json::Value = serde_json::from_slice(body).expect("structured error");
    error["error"]["code"].as_str().expect("error code").to_owned()
}

#[tokio::test]
async fn pool_http_image_heavy_threads_pass_through_pool_and_holder() {
    // Regression: a real thread with 17 screenshots sent about 11 MiB per turn
    // and was refused by the old 10 MiB cap before reaching any account. On
    // 2026-09-14 a thread with 87 images sent 66.4 MiB, past the next 64 MiB cap,
    // after the provider had served its previous turn of nearly 64 MiB.
    let mut f = Fixture::new("image-heavy-thread");
    let (upstream, upstream_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    let holder = real_holder(&f, "heavy", &upstream.url);
    let holder_server = serve(holder.router()).await;
    f.config.accounts[0].responses_url = holder_server.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");
    let turn = image_heavy_turn(70 * 1024 * 1024);
    assert!(turn.len() > 66 * 1024 * 1024);
    let (status, body) = request(&f, &pool, &alice, &turn).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), SUCCESS.as_bytes());
    let seen = upstream_seen.lock().expect("upstream requests");
    assert_eq!(seen.len(), 1);
    // Served by the member's own account, so forwarded byte-for-byte.
    assert!(seen[0].1.as_ref() == turn.as_bytes());
    drop(holder_server);
}

#[tokio::test]
async fn pool_http_oversized_body_is_refused_clearly_before_any_account() {
    // Streamed without a declared length, so the pool has to read up to the
    // cap to notice.
    let mut f = Fixture::new("oversized-body");
    let (holder, holder_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = holder.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");
    let chunks = MAX_REQUEST_BYTES / BODY_CHUNK.len() + 1;
    let (body, read) = counted_body(chunks);
    let (status, body) = post_body(&f, pool.router(), &alice, body, None).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(error_code(&body), "request_too_large");
    assert_eq!(read.load(std::sync::atomic::Ordering::SeqCst), chunks);
    assert!(holder_seen.lock().expect("holder requests").is_empty());
}

#[tokio::test]
async fn pool_http_declared_oversized_body_is_refused_unread() {
    // A client that declares a length over the cap is refused at once, rather
    // than after the pool has buffered the whole cap's worth of it.
    let mut f = Fixture::new("declared-oversized-body");
    let (holder, holder_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = holder.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");
    let (body, read) = counted_body(4);
    let declared = MAX_REQUEST_BYTES as u64 + 1;
    let (status, body) = post_body(&f, pool.router(), &alice, body, Some(declared)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(error_code(&body), "request_too_large");
    assert_eq!(read.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(holder_seen.lock().expect("holder requests").is_empty());
}

#[tokio::test]
async fn pool_http_unauthenticated_body_is_never_read() {
    // Regression: the router buffered up to its body cap before checking the
    // key, so anyone who could reach it could make it hold that much memory
    // per connection. A wrong key must be refused without reading the body.
    let mut f = Fixture::new("unauthenticated-body");
    let (holder, holder_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = holder.url.clone();
    let pool = f.open();
    for declared in [None, Some(4 * BODY_CHUNK.len() as u64)] {
        let (body, read) = counted_body(4);
        let (status, body) = post_body(&f, pool.router(), "not-a-member-key", body, declared).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(error_code(&body), "invalid_pool_key");
        assert_eq!(read.load(std::sync::atomic::Ordering::SeqCst), 0);
    }
    assert!(holder_seen.lock().expect("holder requests").is_empty());
}

#[tokio::test]
async fn holder_http_checks_key_before_reading_and_caps_body() {
    // Holders share the pool's cap and, once reachable across machines, the
    // same exposure: only the router's key may make one buffer a body.
    let f = Fixture::new("holder-body-limits");
    let (upstream, upstream_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    let holder = real_holder(&f, "limits", &upstream.url);
    let (body, read) = counted_body(4);
    let (status, body) = post_body(&f, holder.router(), "not-the-holder-key", body, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(error_code(&body), "invalid_holder_key");
    assert_eq!(read.load(std::sync::atomic::Ordering::SeqCst), 0);

    let key = read_secret(&f.config.accounts[0].holder_token_file).expect("holder key");
    let (body, read) = counted_body(4);
    let declared = MAX_REQUEST_BYTES as u64 + 1;
    let (status, body) = post_body(&f, holder.router(), &key, body, Some(declared)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(error_code(&body), "request_too_large");
    assert_eq!(read.load(std::sync::atomic::Ordering::SeqCst), 0);

    let chunks = MAX_REQUEST_BYTES / BODY_CHUNK.len() + 1;
    let (body, _) = counted_body(chunks);
    let (status, body) = post_body(&f, holder.router(), &key, body, None).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(error_code(&body), "request_too_large");
    assert!(upstream_seen.lock().expect("upstream requests").is_empty());
}

// ----- Multi-agent threads and explained refusals -------------------------

#[tokio::test]
async fn pool_multi_agent_thread_can_borrow() {
    // Regression: a Codex 0.154 thread that spawned a sub-agent replays the
    // sub-agent's reply as an `agent_message` item on every later request. The
    // item type was unknown to the borrowing rules, so once its owner's
    // subscription ran out the whole thread was refused.
    let mut f = Fixture::new("multi-agent-borrow");
    let (primary, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (alternate, seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = primary.url.clone();
    f.config.accounts[1].responses_url = alternate.url.clone();
    let pool = f.open();
    let token = read_secret(&f.config.members[0].token_file).expect("member key");
    let body = serde_json::json!({
        "model": "codex-test",
        "store": false,
        "stream": true,
        "input": [
            {"id": "msg_1", "type": "message", "role": "user", "content": "classify the receipts"},
            {"id": "fc_1", "type": "function_call", "call_id": "call-spawn", "name": "spawn_agent", "arguments": "{}"},
            {"id": "fco_1", "type": "function_call_output", "call_id": "call-spawn", "output": "spawned"},
            {"id": "am_1", "type": "agent_message", "author": "/root/classifier", "recipient": "/root",
             "content": [{"type": "input_text", "text": "classifier finished"},
                         {"type": "encrypted_content", "encrypted_content": "gAAAA-sub-agent-ciphertext"}]},
            // Threads first compacted while signed in directly carry an encrypted summary.
            {"id": "cmp_1", "type": "compaction", "encrypted_content": "gAAAA-summary-ciphertext"},
            {"id": "msg_2", "type": "message", "role": "user", "content": "continue"}
        ]
    });
    let body = serde_json::to_string(&body).expect("request JSON");
    let (status, _) = request(&f, &pool, &token, &body).await;
    assert_eq!(status, StatusCode::OK);
    let forwarded = {
        let calls = seen.lock().expect("donor calls");
        assert_eq!(calls.len(), 1, "the multi-agent turn must reach the donor");
        String::from_utf8(calls[0].1.to_vec()).expect("utf8 body")
    };
    assert!(forwarded.contains("classifier finished"));
    assert!(forwarded.contains("agent_message"));
    assert!(forwarded.contains("gAAAA-sub-agent-ciphertext"));
    assert!(forwarded.contains("gAAAA-summary-ciphertext"));
    assert!(
        !forwarded.contains("cmp_1"),
        "donor received a provider item ID"
    );
    assert!(
        !forwarded.contains("am_1"),
        "donor received a provider item ID"
    );
}

#[tokio::test]
async fn pool_unborrowable_conversation_says_what_blocked_it() {
    let mut f = Fixture::new("explained-refusal");
    let (primary, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (alternate, seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = primary.url.clone();
    f.config.accounts[1].responses_url = alternate.url.clone();
    let pool = f.open();
    let token = read_secret(&f.config.members[0].token_file).expect("member key");
    let body = serde_json::json!({
        "model": "codex-test",
        "store": false,
        "input": [
            {"type": "message", "role": "user", "content": "private request text"},
            {"type": "hook_prompt", "content": "private hook text"}
        ]
    });
    let body = serde_json::to_string(&body).expect("request JSON");

    // The owner's account runs out on this request.
    let (status, bytes) = request(&f, &pool, &token, &body).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let error: serde_json::Value = serde_json::from_slice(&bytes).expect("structured error");
    assert_eq!(error["error"]["code"], "full_context_required_for_overflow");
    let message = error["error"]["message"].as_str().expect("message");
    assert!(message.contains("`hook_prompt`"), "{message}");

    // Later requests are refused before any account, with the same reason.
    let (status, bytes) = request(&f, &pool, &token, &body).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let error: serde_json::Value = serde_json::from_slice(&bytes).expect("structured error");
    assert_eq!(error["error"]["code"], "no_eligible_account");
    let message = error["error"]["message"].as_str().expect("message");
    assert!(message.contains("`hook_prompt`"), "{message}");
    assert!(
        !message.contains("private"),
        "reasons must not quote content: {message}"
    );
    assert!(seen.lock().expect("donor calls").is_empty());
}

#[test]
fn shared_request_blocker_names_the_obstacle_without_content() {
    let base = || {
        serde_json::json!({
            "model": "codex-test",
            "store": false,
            "input": [{"type": "message", "role": "user", "content": "secret words"}]
        })
    };
    assert_eq!(request_policy::shared_request_blocker(&base()), None);

    let cases: Vec<(serde_json::Value, &str)> = vec![
        (
            {
                let mut v = base();
                v["store"] = serde_json::json!(true);
                v
            },
            "`store` not set to false",
        ),
        (
            {
                let mut v = base();
                v["previous_response_id"] = serde_json::json!("resp_1");
                v
            },
            "`previous_response_id`",
        ),
        (
            {
                let mut v = base();
                v["surprise field\n"] = serde_json::json!(1);
                v
            },
            "`surprise?field?`",
        ),
        (
            {
                let mut v = base();
                v["tools"] =
                    serde_json::json!([{"type": "namespace", "tools": [{"type": "web_search"}]}]);
                v
            },
            "the hosted tool `web_search`",
        ),
        (
            {
                let mut v = base();
                v["input"][0]["content"] = serde_json::json!([{"type": "input_image", "image_url": "https://example.test/x.png"}]);
                v
            },
            "an image that is not inline data",
        ),
        (
            {
                let mut v = base();
                v["input"][0]["content"] =
                    serde_json::json!([{"type": "input_file", "file_id": "file_1"}]);
                v
            },
            "a reference to a stored file",
        ),
        (
            {
                let mut v = base();
                v["input"] = serde_json::json!([{"type": "item_reference", "id": "msg_1"}]);
                v
            },
            "an input item of type `item_reference`",
        ),
        (
            {
                let mut v = base();
                v["input"] = serde_json::json!([{"type": "compaction", "id": "cmp_1"}]);
                v
            },
            "an input item of type `compaction`",
        ),
        (
            {
                let mut v = base();
                v["input"][0]["content"] = serde_json::json!([{"type": "encrypted_content"}]);
                v
            },
            "a content part of type `encrypted_content`",
        ),
    ];
    for (request, expected) in cases {
        let reason = request_policy::shared_request_blocker(&request).expect("blocked");
        assert!(
            reason.contains(expected),
            "{reason:?} should mention {expected:?}"
        );
        assert!(!reason.contains("secret words"));
    }
}

// ----- Cache routing ------------------------------------------------------

type SeenWithHeaders = Arc<Mutex<Vec<(HeaderMap, Bytes)>>>;

/// A holder or provider stand-in that records every request's headers and
/// replies from a script of (status, body, turn-state token), repeating the
/// last entry once the script runs out.
async fn routing_fixture(
    log: Arc<TestLog>,
    script: Vec<(StatusCode, &'static str, Option<&'static str>)>,
) -> (Server, SeenWithHeaders) {
    let seen: SeenWithHeaders = Arc::new(Mutex::new(Vec::new()));
    let capture = seen.clone();
    let router = Router::new()
        .route(
            "/v1/responses",
            post(move |headers: HeaderMap, body: Bytes| {
                let seen = capture.clone();
                let log = log.clone();
                let script = script.clone();
                async move {
                    let index = {
                        let mut seen = seen.lock().expect("seen");
                        seen.push((headers, body));
                        seen.len() - 1
                    };
                    let (status, payload, turn_state) = script[index.min(script.len() - 1)];
                    log.record(("routing fixture reply", index, status, turn_state));
                    let mut response =
                        (status, [("content-type", "text/event-stream")], payload).into_response();
                    if let Some(token) = turn_state {
                        response
                            .headers_mut()
                            .insert("x-codex-turn-state", HeaderValue::from_static(token));
                    }
                    response
                }
            }),
        )
        .layer(DefaultBodyLimit::disable());
    (serve(router).await, seen)
}

async fn request_with_headers(
    f: &Fixture,
    pool: &Arc<CredentialPool>,
    token: &str,
    body: &str,
    extra: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Bytes) {
    let mut builder = Request::post("/v1/responses")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    for (name, value) in extra {
        builder = builder.header(*name, *value);
    }
    let response = pool
        .router()
        .oneshot(builder.body(Body::from(body.to_owned())).expect("request"))
        .await
        .expect("pool response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), MAX_REQUEST_BYTES)
        .await
        .expect("body");
    f.log.record(("pool response", status, &headers, &bytes));
    (status, headers, bytes)
}

const SESSION: &str = "01a09b07-1085-70f3-b07c-d2dbe01b6e8e";

fn codex_routing_headers() -> Vec<(&'static str, &'static str)> {
    // The set Codex 0.154 sends to a custom Responses provider, captured with
    // a recording server, plus two headers that must never be forwarded.
    vec![
        ("session-id", SESSION),
        ("thread-id", SESSION),
        ("x-client-request-id", SESSION),
        (
            "x-codex-window-id",
            "01a09b07-1085-70f3-b07c-d2dbe01b6e8e:0",
        ),
        ("x-openai-subagent", "collab_spawn"),
        ("x-codex-beta-features", "remote_compaction_v2"),
        (
            "x-codex-turn-metadata",
            r#"{"installation_id":"borrower-machine","turn_id":"turn-1"}"#,
        ),
        ("cookie", "donor-session=stolen"),
        ("x-forwarded-for", "10.0.0.1"),
    ]
}

#[tokio::test]
async fn pool_http_cache_routing_reaches_the_provider_through_a_real_holder() {
    // Regression: pooled sessions read 58% of their input from the prompt
    // cache against 97% for direct ones, because the session never reached
    // the provider and the holder invented a new one for every call.
    let mut f = Fixture::new("cache-routing");
    let (upstream, upstream_seen) = routing_fixture(
        f.log.clone(),
        vec![(StatusCode::OK, SUCCESS, Some("ts-upstream-1"))],
    )
    .await;
    let holder = real_holder(&f, "routing", &upstream.url);
    let holder_server = serve(holder.router()).await;
    f.config.accounts[0].responses_url = holder_server.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let first_headers = codex_routing_headers();
    let (status, headers, _) =
        request_with_headers(&f, &pool, &alice, CONTEXT, &first_headers).await;
    assert_eq!(status, StatusCode::OK);
    let handle = headers
        .get("x-codex-turn-state")
        .expect("turn state handed back to the client")
        .to_str()
        .expect("ascii handle")
        .to_owned();
    assert!(handle.starts_with("ahpool1."), "{handle}");
    assert!(
        !handle.contains("ts-upstream-1"),
        "the provider's token must stay at the pool"
    );

    // The follow-up call of the same turn echoes the handle, as Codex does.
    let mut follow_up = codex_routing_headers();
    follow_up.push(("x-codex-turn-state", handle.as_str()));
    let (status, _, _) = request_with_headers(&f, &pool, &alice, CONTEXT, &follow_up).await;
    assert_eq!(status, StatusCode::OK);

    let seen = upstream_seen.lock().expect("upstream requests");
    assert_eq!(seen.len(), 2);
    for (headers, _) in seen.iter() {
        assert_eq!(headers["session-id"], SESSION);
        // The native header set spells it `session_id`; it must be the
        // client's session too, not a fresh random one.
        assert_eq!(headers["session_id"], SESSION);
        assert_eq!(headers["thread-id"], SESSION);
        assert_eq!(
            headers["x-codex-window-id"],
            "01a09b07-1085-70f3-b07c-d2dbe01b6e8e:0"
        );
        assert_eq!(headers["x-openai-subagent"], "collab_spawn");
        assert_eq!(headers["x-codex-beta-features"], "remote_compaction_v2");
        // What Codex itself would send the Codex backend for this model.
        assert_eq!(headers["x-codex-routing-hint"], "model=codex-test");
        // The member's own account may see their own machine's metadata.
        assert!(headers.contains_key("x-codex-turn-metadata"));
        assert!(!headers.contains_key("cookie"));
        assert!(!headers.contains_key("x-forwarded-for"));
    }
    assert!(!seen[0].0.contains_key("x-codex-turn-state"));
    assert_eq!(seen[1].0["x-codex-turn-state"], "ts-upstream-1");
    drop(seen);
    drop(holder_server);
}

#[tokio::test]
async fn pool_turn_state_never_crosses_accounts_and_borrowing_keeps_the_machine_private() {
    let mut f = Fixture::new("turn-state-scope");
    let (personal, personal_seen) = routing_fixture(
        f.log.clone(),
        vec![
            (StatusCode::OK, SUCCESS, Some("ts-personal")),
            (StatusCode::TOO_MANY_REQUESTS, QUOTA, None),
        ],
    )
    .await;
    let (donor, donor_seen) = routing_fixture(
        f.log.clone(),
        vec![(StatusCode::OK, SUCCESS, Some("ts-donor"))],
    )
    .await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let (status, headers, _) =
        request_with_headers(&f, &pool, &alice, CONTEXT, &codex_routing_headers()).await;
    assert_eq!(status, StatusCode::OK);
    let personal_handle = headers["x-codex-turn-state"].to_str().expect("handle").to_owned();

    // The personal account runs out mid-turn; the call moves to the donor.
    let mut follow_up = codex_routing_headers();
    follow_up.push(("x-codex-turn-state", personal_handle.as_str()));
    let (status, headers, _) = request_with_headers(&f, &pool, &alice, CONTEXT, &follow_up).await;
    assert_eq!(status, StatusCode::OK);
    let donor_handle = headers["x-codex-turn-state"].to_str().expect("handle").to_owned();
    assert_ne!(donor_handle, personal_handle);

    let personal_seen = personal_seen.lock().expect("personal requests");
    assert_eq!(personal_seen.len(), 2);
    assert_eq!(personal_seen[1].0["x-codex-turn-state"], "ts-personal");
    let donor_seen = donor_seen.lock().expect("donor requests");
    assert_eq!(donor_seen.len(), 1);
    let donor_headers = &donor_seen[0].0;
    assert!(
        !donor_headers.contains_key("x-codex-turn-state"),
        "a token issued by one account must never reach another"
    );
    assert!(
        !donor_headers.contains_key("x-codex-turn-metadata"),
        "a donor must not receive the borrower's installation ID"
    );
    assert_eq!(
        donor_headers["session-id"], SESSION,
        "borrowed calls keep their cache affinity"
    );
}

#[test]
fn routing_forwards_only_well_formed_routing_headers() {
    let mut client = HeaderMap::new();
    client.insert("session-id", HeaderValue::from_static("has space"));
    client.insert("thread-id", HeaderValue::from_static("01a0-thread"));
    client.insert(
        "x-openai-internal-codex-responses-lite",
        HeaderValue::from_static("yes"),
    );
    client.insert(
        "x-codex-turn-metadata",
        HeaderValue::from_static("not json"),
    );
    client.insert(
        "x-codex-beta-features",
        HeaderValue::from_static("remote_compaction_v2,other"),
    );
    client.insert(
        "authorization",
        HeaderValue::from_static("Bearer member-key"),
    );
    let forwarded = routing::forwarded_headers(&client, false);
    let mut names: Vec<_> = forwarded.keys().map(|name| name.as_str().to_owned()).collect();
    names.sort();
    assert_eq!(names, ["thread-id", "x-codex-beta-features"]);

    client.insert(
        "x-codex-turn-metadata",
        HeaderValue::from_static(r#"{"installation_id":"m"}"#),
    );
    assert!(routing::forwarded_headers(&client, false).contains_key("x-codex-turn-metadata"));
    assert!(!routing::forwarded_headers(&client, true).contains_key("x-codex-turn-metadata"));
}

#[test]
fn turn_state_handles_are_opaque_scoped_and_unforgeable() {
    let scope = routing::TurnStateScope::new();
    let token = HeaderValue::from_static("ts-account-a");
    let handle = scope.wrap("account-a", &token).expect("handle");
    assert!(!handle.to_str().expect("ascii").contains("ts-account-a"));
    // A provider repeating its token on every reply gets one handle.
    assert_eq!(scope.wrap("account-a", &token), Some(handle.clone()));

    let mut echoed = HeaderMap::new();
    echoed.insert("x-codex-turn-state", handle);
    assert_eq!(scope.unwrap("account-a", &echoed), Some(token));
    assert_eq!(scope.unwrap("account-b", &echoed), None);

    let mut forged = HeaderMap::new();
    forged.insert(
        "x-codex-turn-state",
        HeaderValue::from_static("ts-account-a"),
    );
    assert_eq!(scope.unwrap("account-a", &forged), None);
    forged.insert(
        "x-codex-turn-state",
        HeaderValue::from_static("ahpool1.00000000000000000000000000000000"),
    );
    assert_eq!(scope.unwrap("account-a", &forged), None);
}

// ----- Usage metering, budgets and thread placement ------------------------

const COMPLETED_WITH_USAGE: &str = concat!(
    "event: response.created\n",
    "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-1\"}}\n\n",
    "event: response.output_item.done\n",
    "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"done\"}]}}\n\n",
    "event: response.completed\n",
    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-1\",\"usage\":{\"input_tokens\":10000,",
    "\"input_tokens_details\":{\"cached_tokens\":8000},\"output_tokens\":500,",
    "\"output_tokens_details\":{\"reasoning_tokens\":300},\"total_tokens\":10500}}}\n\n",
);

fn expected_usage() -> metering::ReplyUsage {
    metering::ReplyUsage {
        input: 10_000,
        cached_input: 8_000,
        output: 500,
        reasoning_output: 300,
    }
}

#[test]
fn usage_meter_reads_the_terminal_event_however_the_stream_is_chunked() {
    for chunk_size in 1..=17 {
        let mut meter = metering::UsageMeter::new();
        let found: Vec<_> = COMPLETED_WITH_USAGE
            .as_bytes()
            .chunks(chunk_size)
            .filter_map(|chunk| meter.observe(chunk))
            .collect();
        assert_eq!(found, vec![expected_usage()], "chunk size {chunk_size}");
    }
    // Carriage-return line endings and data-only events parse the same way.
    let crlf = COMPLETED_WITH_USAGE.replace('\n', "\r\n");
    assert_eq!(
        metering::UsageMeter::new().observe(crlf.as_bytes()),
        Some(expected_usage())
    );
    let data_only: String = COMPLETED_WITH_USAGE
        .lines()
        .filter(|l| !l.starts_with("event:"))
        .map(|l| format!("{l}\n"))
        .collect();
    assert_eq!(
        metering::UsageMeter::new().observe(data_only.as_bytes()),
        Some(expected_usage())
    );
}

#[test]
fn usage_meter_charges_nothing_for_cut_or_oversized_replies() {
    let cut = &COMPLETED_WITH_USAGE[..COMPLETED_WITH_USAGE.len() - 30];
    assert_eq!(metering::UsageMeter::new().observe(cut.as_bytes()), None);
    assert_eq!(
        metering::UsageMeter::with_limit(64).observe(COMPLETED_WITH_USAGE.as_bytes()),
        None
    );
    // Usage is reported once, even if more bytes follow.
    let mut meter = metering::UsageMeter::new();
    assert!(meter.observe(COMPLETED_WITH_USAGE.as_bytes()).is_some());
    assert_eq!(meter.observe(COMPLETED_WITH_USAGE.as_bytes()), None);
}

#[test]
fn weighted_usage_discounts_cache_and_weights_output() {
    let weights = UsageWeights::default();
    // 2,000 uncached + 8,000 cached at 0.1 + 500 output at 8.
    assert_eq!(
        expected_usage().weighted(weights.cached_input, weights.output),
        6_800
    );
}

async fn wait_for_borrowed_tokens(pool: &Arc<CredentialPool>, member: &str, expected: u64) {
    for _ in 0..200 {
        let charged =
            pool.runtime.lock().expect("ledger").ledger.borrowed_tokens.get(member).copied();
        if charged == Some(expected) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{member} was never charged {expected} weighted tokens");
}

#[tokio::test]
async fn pool_token_budget_is_charged_from_what_each_reply_consumed() {
    let mut f = Fixture::new("token-budget");
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (donor, donor_seen) =
        fake_holder(f.log.clone(), StatusCode::OK, COMPLETED_WITH_USAGE).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor.url.clone();
    f.config.members[0].max_borrowed_requests = None;
    f.config.members[0].max_borrowed_tokens = Some(5_000);
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let (status, _) = request(&f, &pool, &alice, CONTEXT).await;
    assert_eq!(status, StatusCode::OK);
    wait_for_borrowed_tokens(&pool, "alice", 6_800).await;
    assert_eq!(
        pool.runtime.lock().expect("ledger").ledger.accounts["bob-account"].shared_tokens,
        6_800
    );

    // The first reply alone spent the budget, so the next borrow is refused
    // and says which budget.
    let (status, bytes) = request(&f, &pool, &alice, CONTEXT).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let error: serde_json::Value = serde_json::from_slice(&bytes).expect("structured error");
    let message = error["error"]["message"].as_str().expect("message");
    assert!(message.contains("weighted tokens"), "{message}");
    assert_eq!(donor_seen.lock().expect("donor calls").len(), 1);

    // Each served reply is logged for sizing, with settings but no content.
    let log_dir = f.config.state_file.with_file_name("usage");
    let entry = std::fs::read_dir(&log_dir)
        .expect("usage log")
        .next()
        .expect("daily file")
        .expect("entry");
    let line = std::fs::read_to_string(entry.path()).expect("log text");
    let record: serde_json::Value =
        serde_json::from_str(line.lines().next().expect("line")).expect("json");
    assert_eq!(record["member"], "alice");
    assert_eq!(record["borrowed"], true);
    assert_eq!(record["cached_input_tokens"], 8_000);
    assert_eq!(record["weighted_tokens"], 6_800);
    assert_eq!(record["model"], "codex-test");
    assert!(
        !line.contains("inspect the local SD card"),
        "the log must not hold content"
    );
}

/// A holder whose replies stream their first part and then wait for `gate`.
async fn gated_holder(gate: Arc<tokio::sync::Notify>) -> Server {
    serve(gated_holder_router(gate)).await
}

/// A holder whose replies start at once and finish only when `gate` is notified.
fn gated_holder_router(gate: Arc<tokio::sync::Notify>) -> Router {
    Router::new().route(
        "/v1/responses",
        post(move |_headers: HeaderMap, _body: Bytes| {
            let gate = gate.clone();
            async move {
                let stream = futures::stream::unfold(0, move |step| {
                    let gate = gate.clone();
                    async move {
                        match step {
                            0 => Some((
                                Ok::<_, std::convert::Infallible>(Bytes::from(
                                    "event: response.created\n\n",
                                )),
                                1,
                            )),
                            1 => {
                                gate.notified().await;
                                Some((Ok(Bytes::from(SUCCESS)), 2))
                            }
                            _ => None,
                        }
                    }
                });
                Response::new(Body::from_stream(stream))
            }
        }),
    )
}

#[tokio::test]
async fn pool_parallel_borrowing_is_capped_by_calls_in_flight_not_request_count() {
    let mut f = Fixture::new("borrowed-concurrency");
    let gate = Arc::new(tokio::sync::Notify::new());
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let donor = gated_holder(gate.clone()).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor.url.clone();
    f.config.accounts[1].max_concurrent_requests = 8;
    f.config.accounts[1].owner_reserved_slots = 0;
    f.config.accounts[1].max_shared_requests = None;
    f.config.members[0].max_borrowed_requests = None;
    f.config.members[0].max_concurrent_borrowed = Some(2);
    // Refusing at once is this test's configuration; waiting is tested below.
    f.config.admission_wait_seconds = 0;
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");
    let open = |pool: Arc<CredentialPool>, key: String| async move {
        pool.router()
            .oneshot(
                Request::post("/v1/responses")
                    .header("authorization", format!("Bearer {key}"))
                    .header("content-type", "application/json")
                    .body(Body::from(CONTEXT))
                    .expect("request"),
            )
            .await
            .expect("response")
    };

    // Two long calls stay open, holding their borrowed slots.
    let first = open(pool.clone(), alice.clone()).await;
    let second = open(pool.clone(), alice.clone()).await;
    assert_eq!(
        (first.status(), second.status()),
        (StatusCode::OK, StatusCode::OK)
    );

    let (status, bytes) = request(&f, &pool, &alice, CONTEXT).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let error: serde_json::Value = serde_json::from_slice(&bytes).expect("structured error");
    assert!(error["error"]["message"].as_str().expect("message").contains("in flight"));

    // Once they finish, parallel work continues; no request count ran out.
    gate.notify_waiters();
    for response in [first, second] {
        let _ = axum::body::to_bytes(response.into_body(), MAX_REQUEST_BYTES).await;
    }
    gate.notify_one();
    let third = open(pool.clone(), alice.clone()).await;
    assert_eq!(third.status(), StatusCode::OK);
    gate.notify_one();
    let _ = axum::body::to_bytes(third.into_body(), MAX_REQUEST_BYTES).await;
}

async fn session_request(
    f: &Fixture,
    pool: &Arc<CredentialPool>,
    token: &str,
    session: &str,
) -> StatusCode {
    request_with_headers(f, pool, token, CONTEXT, &[("session-id", session)])
        .await
        .0
}

#[tokio::test]
async fn pool_threads_keep_their_account_and_move_only_when_it_runs_out() {
    let mut f = Fixture::new("thread-placement");
    add_carol(&mut f);
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    // bob serves three calls, then runs out.
    let (bob, bob_calls) = scripted_holder(
        f.log.clone(),
        vec![
            (StatusCode::OK, SUCCESS, None),
            (StatusCode::OK, SUCCESS, None),
            (StatusCode::OK, SUCCESS, None),
            (StatusCode::TOO_MANY_REQUESTS, QUOTA, None),
        ],
    )
    .await;
    let (carol, carol_calls) =
        scripted_holder(f.log.clone(), vec![(StatusCode::OK, SUCCESS, None)]).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = bob.url.clone();
    f.config.accounts[2].responses_url = carol.url.clone();
    for account in &mut f.config.accounts {
        account.max_concurrent_requests = 8;
        account.owner_reserved_slots = 0;
        account.max_shared_requests = None;
    }
    f.config.members[0].max_borrowed_requests = None;
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");
    let (a, b, c) = ("thread-a", "thread-b", "thread-c");

    assert_eq!(session_request(&f, &pool, &alice, a).await, StatusCode::OK);
    assert_eq!(
        (calls(&bob_calls), calls(&carol_calls)),
        (1, 0),
        "thread A placed on bob"
    );
    assert_eq!(session_request(&f, &pool, &alice, b).await, StatusCode::OK);
    assert_eq!(
        (calls(&bob_calls), calls(&carol_calls)),
        (1, 1),
        "thread B spreads to carol"
    );
    assert_eq!(session_request(&f, &pool, &alice, c).await, StatusCode::OK);
    assert_eq!(
        (calls(&bob_calls), calls(&carol_calls)),
        (2, 1),
        "thread C breaks the tie by policy order"
    );

    // bob now carries two threads and carol one, so ranking alone would send
    // thread A to carol. It stays with bob, where its cache is.
    assert_eq!(session_request(&f, &pool, &alice, a).await, StatusCode::OK);
    assert_eq!(
        (calls(&bob_calls), calls(&carol_calls)),
        (3, 1),
        "thread A kept its account"
    );

    // bob runs out mid-thread: A moves to carol, and stays there.
    assert_eq!(session_request(&f, &pool, &alice, a).await, StatusCode::OK);
    assert_eq!(
        (calls(&bob_calls), calls(&carol_calls)),
        (4, 2),
        "thread A moved when bob ran out"
    );
    assert_eq!(session_request(&f, &pool, &alice, a).await, StatusCode::OK);
    assert_eq!(
        (calls(&bob_calls), calls(&carol_calls)),
        (4, 3),
        "thread A stays on carol"
    );
}

#[tokio::test]
async fn pool_donor_thread_cap_places_new_threads_elsewhere() {
    let mut f = Fixture::new("thread-cap");
    add_carol(&mut f);
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let (bob, bob_calls) =
        scripted_holder(f.log.clone(), vec![(StatusCode::OK, SUCCESS, None)]).await;
    let (carol, carol_calls) =
        scripted_holder(f.log.clone(), vec![(StatusCode::OK, SUCCESS, None)]).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = bob.url.clone();
    f.config.accounts[2].responses_url = carol.url.clone();
    for account in &mut f.config.accounts {
        account.max_concurrent_requests = 8;
        account.owner_reserved_slots = 0;
        account.max_shared_requests = None;
    }
    f.config.accounts[1].max_shared_threads = Some(1);
    f.config.members[0].max_borrowed_requests = None;
    let pool = f.open();
    let now = now_seconds().expect("clock");
    // bob's capacity expires within the hour, so policy strongly prefers it.
    observe_window(&pool, "bob-account", 30, 3_600, now);
    observe_window(&pool, "carol-account", 30, 6 * 86_400, now);
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    assert_eq!(
        session_request(&f, &pool, &alice, "thread-a").await,
        StatusCode::OK
    );
    assert_eq!((calls(&bob_calls), calls(&carol_calls)), (1, 0));
    // bob is preferred but already holds its one shared thread.
    assert_eq!(
        session_request(&f, &pool, &alice, "thread-b").await,
        StatusCode::OK
    );
    assert_eq!((calls(&bob_calls), calls(&carol_calls)), (1, 1));
    // The thread already placed on bob keeps its place.
    assert_eq!(
        session_request(&f, &pool, &alice, "thread-a").await,
        StatusCode::OK
    );
    assert_eq!((calls(&bob_calls), calls(&carol_calls)), (2, 1));
}

#[test]
fn routing_hint_names_model_and_tier_as_codex_does() {
    let log = TestLog::new("routing-hint");
    let hint = |body: serde_json::Value| {
        let hint =
            routing::routing_hint(&body).map(|value| value.to_str().expect("ascii").to_owned());
        log.record((&body, &hint));
        hint
    };
    assert_eq!(
        hint(serde_json::json!({"model": "gpt-5.5"})).as_deref(),
        Some("model=gpt-5.5")
    );
    assert_eq!(
        hint(serde_json::json!({"model": "gpt-5.5", "service_tier": "priority"})).as_deref(),
        Some("model=gpt-5.5;tier=priority")
    );
    // Nothing a client writes can add a field to the hint or break the header.
    assert_eq!(
        hint(serde_json::json!({"model": "gpt-5.5", "service_tier": "priority;model=other"}))
            .as_deref(),
        Some("model=gpt-5.5")
    );
    assert_eq!(
        hint(serde_json::json!({"model": "gpt-5.5\r\nx-injected: 1"})),
        None
    );
    assert_eq!(hint(serde_json::json!({"service_tier": "priority"})), None);
}

// ----- Compaction on the prompt cache ------------------------------------

/// Tool definitions as Codex 0.154 sends a custom provider on ordinary calls:
/// a leading `additional_tools` item. Keys are deliberately out of sorted
/// order, so any re-serialization of the request would show.
const THREAD_TOOLS_ITEM: &str = r#"{"type":"additional_tools","role":"developer","id":"at_turn","tools":[{"type":"function","name":"exec_command","parameters":{"type":"object","properties":{"zeta":{"type":"string"},"alpha":{"type":"string"}}}}]}"#;
/// The same item in that thread's local compaction: no tools, and so a
/// different derived `id`.
const EMPTY_TOOLS_ITEM: &str =
    r#"{"type":"additional_tools","role":"developer","id":"at_empty","tools":[]}"#;
/// History with escapes a re-serialization would rewrite.
const HISTORY: &str =
    r#"{"type":"message","role":"user","content":[{"type":"input_text","text":"café \/ backup"}]}"#;
const SUMMARIZE: &str = r#"{"type":"message","role":"user","content":[{"type":"input_text","text":"Summarize the conversation so far."}]}"#;
const TURN_KIND: &str = r#"{"request_kind":"turn"}"#;
const COMPACTION_KIND: &str = r#"{"request_kind":"compaction"}"#;

fn codex_body(leading: &str, rest: &str) -> String {
    format!(
        r#"{{"model":"codex-test","tool_choice":"auto","parallel_tool_calls":false,"input":[{leading},{rest}],"stream":true,"store":false}}"#
    )
}

fn parsed(body: &str) -> serde_json::Value {
    serde_json::from_str(body).expect("request json")
}

#[test]
fn compaction_gets_its_threads_tools_back_byte_for_byte() {
    let log = TestLog::new("compaction-restore");
    let turn = codex_body(THREAD_TOOLS_ITEM, HISTORY);
    let surface =
        compaction::tool_surface(turn.as_bytes(), &parsed(&turn)).expect("turn declares tools");

    let request = codex_body(EMPTY_TOOLS_ITEM, &format!("{HISTORY},{SUMMARIZE}"));
    let (restored, value) =
        compaction::restore_tools(request.as_bytes(), &parsed(&request), &surface)
            .expect("tools restored");
    log.record(("restored", &restored));
    // Two edits, and every other byte exactly as Codex sent it.
    let expected = codex_body(THREAD_TOOLS_ITEM, &format!("{HISTORY},{SUMMARIZE}")).replacen(
        r#""tool_choice":"auto""#,
        r#""tool_choice":"none""#,
        1,
    );
    assert_eq!(std::str::from_utf8(&restored).expect("utf-8"), expected);
    assert_eq!(
        value,
        parsed(&expected),
        "the parsed form matches the bytes"
    );

    // Requests with nothing to restore, or where restoring is not safe.
    let unchanged = [
        ("already has tools", codex_body(THREAD_TOOLS_ITEM, SUMMARIZE)),
        (
            "another model",
            codex_body(EMPTY_TOOLS_ITEM, SUMMARIZE).replacen("codex-test", "other-model", 1),
        ),
        (
            "tools in the other request shape",
            r#"{"model":"codex-test","tools":[],"input":[{"type":"message","role":"user","content":"Summarize"}]}"#.to_owned(),
        ),
        (
            "a duplicate key the parsed form would resolve differently",
            codex_body(EMPTY_TOOLS_ITEM, SUMMARIZE).replacen(r#""store":false"#, r#""tool_choice":"required","store":false"#, 1),
        ),
        ("no leading tools item", codex_body(HISTORY, SUMMARIZE)),
        ("plain-text input", r#"{"model":"codex-test","input":"Summarize"}"#.to_owned()),
    ];
    for (case, body) in unchanged {
        let value: serde_json::Value = parsed(&body);
        let outcome = compaction::restore_tools(body.as_bytes(), &value, &surface);
        log.record((case, outcome.is_some()));
        assert!(outcome.is_none(), "{case}");
    }
    // A call without tools leaves nothing to remember.
    assert_eq!(
        compaction::tool_surface(request.as_bytes(), &parsed(&request)),
        None
    );
}

#[test]
fn compaction_restores_top_level_tools_and_adds_a_missing_tool_choice() {
    let log = TestLog::new("compaction-top-level-tools");
    let tools = r#"[{"type":"function","name":"exec_command","parameters":{"type":"object"}}]"#;
    let turn = format!(r#"{{"model":"codex-test","tools":{tools},"input":[{HISTORY}]}}"#);
    let surface =
        compaction::tool_surface(turn.as_bytes(), &parsed(&turn)).expect("turn declares tools");

    let request =
        format!(" \n{{\"model\":\"codex-test\",\"tools\":[],\"input\":[{HISTORY},{SUMMARIZE}]}}");
    let (restored, value) =
        compaction::restore_tools(request.as_bytes(), &parsed(&request), &surface)
            .expect("tools restored");
    log.record(("restored", &restored));
    let expected = format!(
        " \n{{\"tool_choice\":\"none\",\"model\":\"codex-test\",\"tools\":{tools},\"input\":[{HISTORY},{SUMMARIZE}]}}"
    );
    assert_eq!(std::str::from_utf8(&restored).expect("utf-8"), expected);
    assert_eq!(value["tool_choice"], "none");

    // A lite-shaped compaction has no top-level field for these tools.
    let lite = codex_body(EMPTY_TOOLS_ITEM, SUMMARIZE);
    assert!(compaction::restore_tools(lite.as_bytes(), &parsed(&lite), &surface).is_none());
}

#[test]
fn compaction_request_kind_is_read_from_codex_turn_metadata() {
    let log = TestLog::new("compaction-request-kind");
    let body = serde_json::json!({"client_metadata": {"x-codex-turn-metadata": COMPACTION_KIND}});
    let mut headers = HeaderMap::new();
    assert_eq!(
        compaction::request_kind(&headers, &body).as_deref(),
        Some("compaction")
    );
    headers.insert("x-codex-turn-metadata", HeaderValue::from_static(TURN_KIND));
    assert_eq!(
        compaction::request_kind(&headers, &body).as_deref(),
        Some("turn")
    );
    headers.insert(
        "x-codex-turn-metadata",
        HeaderValue::from_static("not json"),
    );
    assert_eq!(
        compaction::request_kind(&headers, &body).as_deref(),
        Some("compaction")
    );
    assert_eq!(
        compaction::request_kind(&HeaderMap::new(), &serde_json::json!({})),
        None
    );
    log.record("request kinds read");
}

fn compaction_headers(
    session: &'static str,
    thread: &'static str,
    kind: &'static str,
) -> Vec<(&'static str, &'static str)> {
    vec![
        ("session-id", session),
        ("thread-id", thread),
        ("x-codex-turn-metadata", kind),
    ]
}

#[tokio::test]
async fn pool_http_compaction_reuses_its_threads_tools_on_whichever_account_serves_it() {
    // Regression: pooled compactions read nothing from the prompt cache.
    // Codex sends them without the thread's tools, which open the prompt, so
    // the provider re-processed 180,000 to 240,000 tokens each time.
    let mut f = Fixture::new("compaction-cache");
    let (personal, personal_seen) = routing_fixture(
        f.log.clone(),
        vec![
            (StatusCode::OK, COMPLETED_WITH_USAGE, None),
            (StatusCode::OK, COMPLETED_WITH_USAGE, None),
            (StatusCode::OK, COMPLETED_WITH_USAGE, None),
            (StatusCode::TOO_MANY_REQUESTS, QUOTA, None),
        ],
    )
    .await;
    let (donor, donor_seen) = routing_fixture(
        f.log.clone(),
        vec![(StatusCode::OK, COMPLETED_WITH_USAGE, None)],
    )
    .await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");
    let bob = read_secret(&f.config.members[1].token_file).expect("member key");
    const SUBAGENT: &str = "01a09b07-1085-70f3-b07c-0000000000aa";

    let turn = codex_body(THREAD_TOOLS_ITEM, HISTORY);
    let compaction = codex_body(EMPTY_TOOLS_ITEM, &format!("{HISTORY},{SUMMARIZE}"));
    let restored = codex_body(THREAD_TOOLS_ITEM, &format!("{HISTORY},{SUMMARIZE}")).replacen(
        r#""tool_choice":"auto""#,
        r#""tool_choice":"none""#,
        1,
    );
    let calls = [
        (
            &alice,
            &turn,
            compaction_headers(SESSION, SESSION, TURN_KIND),
        ),
        (
            &alice,
            &compaction,
            compaction_headers(SESSION, SESSION, COMPACTION_KIND),
        ),
        // A sub-agent shares its parent's session but not its thread or tools.
        (
            &alice,
            &compaction,
            compaction_headers(SESSION, SUBAGENT, COMPACTION_KIND),
        ),
        // Another member naming the same thread gets none of Alice's tools.
        (
            &bob,
            &compaction,
            compaction_headers(SESSION, SESSION, COMPACTION_KIND),
        ),
        // Alice's account runs out, and the compaction moves to Bob's.
        (
            &alice,
            &compaction,
            compaction_headers(SESSION, SESSION, COMPACTION_KIND),
        ),
    ];
    for (key, body, headers) in &calls {
        let (status, _, _) = request_with_headers(&f, &pool, key, body, headers).await;
        assert_eq!(status, StatusCode::OK);
    }

    {
        let personal_seen = personal_seen.lock().expect("personal requests");
        let donor_seen = donor_seen.lock().expect("donor requests");
        assert_eq!((personal_seen.len(), donor_seen.len()), (4, 2));
        let text = |bytes: &Bytes| String::from_utf8(bytes.to_vec()).expect("utf-8");
        assert_eq!(
            text(&personal_seen[0].1),
            turn,
            "ordinary calls pass unchanged"
        );
        assert_eq!(text(&personal_seen[1].1), restored);
        assert_eq!(
            text(&personal_seen[2].1),
            compaction,
            "the sub-agent has no tools recorded"
        );
        assert_eq!(
            text(&donor_seen[0].1),
            compaction,
            "tools stay with the member who sent them"
        );
        assert_eq!(text(&personal_seen[3].1), restored);
        // A borrowed call is re-serialized without item IDs, as every borrowed
        // call of the thread is, so it still matches the thread's cached prefix.
        let borrowed: serde_json::Value =
            serde_json::from_slice(&donor_seen[1].1).expect("borrowed json");
        let expected =
            request_policy::borrowed_request_body(&parsed(&restored)).expect("borrowed form");
        assert_eq!(
            borrowed,
            serde_json::from_slice::<serde_json::Value>(&expected).expect("json")
        );
        assert_eq!(borrowed["tool_choice"], "none");
        assert_eq!(
            borrowed["input"][0]["tools"].as_array().map(Vec::len),
            Some(1)
        );
    }

    // The usage log says which replies were compactions and which of those
    // had their tools restored, so the effect can be measured in production.
    let mut logged = wait_for_usage_lines(&f, calls.len()).await;
    logged.sort();
    let expected = [
        ("alice", false, "compaction", false),
        ("alice", false, "compaction", true),
        ("alice", false, "turn", false),
        ("alice", true, "compaction", true),
        ("bob", false, "compaction", false),
    ]
    .map(|(member, borrowed, kind, restored)| {
        (member.to_owned(), borrowed, kind.to_owned(), restored)
    });
    assert_eq!(logged, expected);
}

/// The usage log's lines, once it holds `count` of them. Lines are written as
/// each reply finishes.
async fn wait_for_usage_records(f: &Fixture, count: usize) -> Vec<serde_json::Value> {
    let directory = f.config.state_file.with_file_name("usage");
    for _ in 0..500 {
        let lines: Vec<serde_json::Value> = std::fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
            .flat_map(|text| text.lines().map(str::to_owned).collect::<Vec<_>>())
            .filter_map(|line| serde_json::from_str(&line).ok())
            .collect();
        if lines.len() >= count {
            f.log.record(("usage lines", &lines));
            return lines;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the usage log never reached {count} lines");
}

/// The usage log's (member, borrowed, request kind, tools restored) columns,
/// once it holds `count` lines.
async fn wait_for_usage_lines(f: &Fixture, count: usize) -> Vec<(String, bool, String, bool)> {
    wait_for_usage_records(f, count)
        .await
        .iter()
        .map(|line| {
            (
                line["member"].as_str().unwrap_or_default().to_owned(),
                line["borrowed"].as_bool().unwrap_or_default(),
                line["request_kind"].as_str().unwrap_or_default().to_owned(),
                line["tools_restored"].as_bool().unwrap_or_default(),
            )
        })
        .collect()
}

#[test]
fn thread_tool_memory_is_bounded_and_forgets_the_least_recent_thread_first() {
    let log = TestLog::new("compaction-tool-memory");
    let surface = |padding: usize| {
        let item =
            THREAD_TOOLS_ITEM.replacen("exec_command", &format!("exec_{}", "x".repeat(padding)), 1);
        let body = codex_body(&item, HISTORY);
        compaction::tool_surface(body.as_bytes(), &parsed(&body)).expect("surface")
    };
    let key = |n: u8| ("alice".to_owned(), [n; 32]);
    let each = surface(1000).retained_bytes();
    let mut table = HashMap::new();
    table.insert(key(1), (surface(1000), 10));
    table.insert(key(2), (surface(1000), 20));
    table.insert(key(3), (surface(1000), 20));
    forget_least_recent_tools(&mut table, &key(3), 2 * each);
    let mut kept: Vec<_> = table.keys().map(|(_, hash)| hash[0]).collect();
    kept.sort_unstable();
    log.record(("after the first bound", &kept));
    assert_eq!(kept, [2, 3], "the least recently used thread goes first");

    // Every thread last used in the same second: the one just recorded stays.
    table.insert(key(4), (surface(1000), 20));
    forget_least_recent_tools(&mut table, &key(4), each);
    let kept: Vec<_> = table.keys().map(|(_, hash)| hash[0]).collect();
    log.record(("after the tie", &kept));
    assert_eq!(kept, [4]);

    // Bounding never forgets the thread just recorded, even when it alone is
    // over the limit; `remember_thread_tools` refuses such a list up front.
    forget_least_recent_tools(&mut table, &key(4), each / 2);
    assert_eq!(table.len(), 1);
}

// ----- Waiting for a free slot, and naming the limit that blocked ---------

#[test]
fn pool_admission_separates_busy_slots_from_limits_that_persist() {
    let f = Fixture::new("admission-obstacles");
    let pool = f.open();
    pool.mark_exhausted("alice-account", 2000).expect("quota fault");
    let snapshot = pool.snapshot().expect("policy snapshot");
    let check = || {
        pool.acquire(
            &snapshot,
            0,
            &Attempts {
                tried: &HashSet::new(),
                unreachable: &HashSet::new(),
                probe: false,
            },
            true,
            None,
            1000,
        )
        .expect("admission")
    };
    let borrowed = leased(check()).expect("borrow bob's lending slot");

    // Bob lends one slot and it is taken: that clears when the call finishes.
    let busy = obstacles(check());
    f.log.record(("busy obstacles", &busy));
    assert_eq!(
        busy,
        vec![
            Obstacle {
                account_id: "alice-account".into(),
                borrowed: false,
                blocked: Blocked::Exhausted,
            },
            Obstacle {
                account_id: "bob-account".into(),
                borrowed: true,
                blocked: Blocked::BorrowerSlotsFull { slots: 1 },
            },
        ]
    );
    assert!(busy.iter().any(|obstacle| obstacle.blocked.clears_when_a_call_finishes()));
    // The owner's reserved slot is still Bob's to use.
    drop(f.acquire(&pool, 1, 1000).expect("owner slot"));

    // A spent budget is reported ahead of the busy slot, so nobody waits for
    // a slot that would refuse them anyway once it came free.
    pool.runtime.lock().expect("ledger").ledger.borrowers.insert("alice".into(), 4);
    let spent = obstacles(check());
    f.log.record(("spent obstacles", &spent));
    assert_eq!(
        spent[1].blocked,
        Blocked::MemberLimit(BorrowLimit::Requests { cap: 4 })
    );
    assert!(!spent.iter().any(|obstacle| obstacle.blocked.clears_when_a_call_finishes()));
    drop(borrowed);

    // A limit of zero never clears, so it is never waited on.
    assert!(!Blocked::BorrowerSlotsFull { slots: 0 }.clears_when_a_call_finishes());
    assert!(
        !Blocked::MemberLimit(BorrowLimit::Concurrent { cap: 0 }).clears_when_a_call_finishes()
    );
    assert!(Blocked::MemberLimit(BorrowLimit::Concurrent { cap: 2 }).clears_when_a_call_finishes());
}

#[test]
fn refusal_messages_name_the_limit_without_naming_any_account() {
    let own = |blocked| Obstacle {
        account_id: "georgi-own-account".into(),
        borrowed: false,
        blocked,
    };
    let donor = |id: &str, blocked| Obstacle {
        account_id: id.into(),
        borrowed: true,
        blocked,
    };
    let window = 3600;

    let busy = [
        own(Blocked::Exhausted),
        donor("work-account", Blocked::BorrowerSlotsFull { slots: 7 }),
    ];
    let message = refusal_message(&busy, window, Duration::from_secs(180));
    assert!(
        message.contains("your own subscription has run out"),
        "{message}"
    );
    assert!(
        message.contains("the account shared with you is busy, with every lending slot in use"),
        "{message}"
    );
    assert!(message.contains("waited 180 seconds"), "{message}");
    assert!(message.ends_with("Try again in a moment."), "{message}");
    assert!(
        refusal_message(&busy, window, Duration::from_millis(1_200))
            .contains("waited 1 second for"),
    );
    assert!(!refusal_message(&busy, window, Duration::ZERO).contains("waited"));

    let own_full = refusal_message(
        &[own(Blocked::AccountFull { slots: 4 })],
        window,
        Duration::ZERO,
    );
    assert!(
        own_full.contains("already has all 4 of its calls in flight"),
        "{own_full}"
    );

    let tokens = refusal_message(
        &[
            own(Blocked::Tried),
            donor(
                "work-account",
                Blocked::MemberLimit(BorrowLimit::Tokens { cap: 60_000_000 }),
            ),
        ],
        window,
        Duration::ZERO,
    );
    assert!(
        tokens.contains("60.0M weighted tokens per hour is spent"),
        "{tokens}"
    );
    assert!(
        tokens.ends_with("It resets with the budget window."),
        "{tokens}"
    );

    let mixed = refusal_message(
        &[
            donor("a-account", Blocked::Exhausted),
            donor("b-account", Blocked::CoolingDown),
            donor("c-account", Blocked::Exhausted),
        ],
        window,
        Duration::ZERO,
    );
    assert!(
        mixed.contains(
            "of the 3 accounts shared with you, 2 are used up, 1 is sitting out a cooldown"
        ),
        "{mixed}"
    );
    assert!(!mixed.contains("Try again"), "{mixed}");
    assert!(refusal_message(&[], window, Duration::ZERO).contains("no account is shared with you"));

    let offline = refusal_message(
        &[
            own(Blocked::Exhausted),
            donor("work-account", Blocked::Unreachable),
        ],
        window,
        Duration::from_secs(1_830),
    );
    assert!(
        offline.contains("the account shared with you is offline, its holder not reachable"),
        "{offline}"
    );
    assert!(
        offline.contains("waited 30 minutes for the shared account to come back"),
        "{offline}"
    );
    assert!(
        offline.ends_with("Try again once it is back online."),
        "{offline}"
    );

    for message in [&message, &own_full, &tokens, &mixed, &offline] {
        for identity in ["georgi", "work-account", "a-account", "b-account"] {
            assert!(!message.contains(identity), "{message} names {identity}");
        }
    }
}

#[test]
fn pool_policy_waits_for_busy_slots_by_default_within_an_hour() {
    let f = Fixture::new("admission-default");
    let member = |index: usize| {
        let m = &f.config.members[index];
        serde_json::json!({"id": m.id, "token_file": m.token_file, "personal_account": m.personal_account})
    };
    let account = |index: usize| {
        let a = &f.config.accounts[index];
        serde_json::json!({
            "id": a.id, "owner": a.owner, "responses_url": a.responses_url,
            "holder_token_file": a.holder_token_file, "shared_with": a.shared_with,
            "max_concurrent_requests": 2, "owner_reserved_slots": 1
        })
    };
    let policy = serde_json::json!({
        "state_file": f.config.state_file,
        "models": ["codex-test"],
        "members": [member(0), member(1)],
        "accounts": [account(0), account(1)],
        "budget_window_seconds": 3600,
        "quota_probe_seconds": 60,
        "request_timeout_seconds": 10
    });
    let mut config: PoolConfig = serde_json::from_value(policy).expect("policy without the field");
    assert_eq!(config.admission_wait_seconds, 180);
    assert_eq!(config.unreachable_wait_seconds, 1800);
    config.validate().expect("default policy is valid");
    config.unreachable_wait_seconds = 86400;
    config.validate().expect("a day is allowed");
    config.unreachable_wait_seconds = 86401;
    assert!(config.validate().is_err());
    config.unreachable_wait_seconds = 1800;
    config.admission_wait_seconds = 3601;
    assert!(config.validate().is_err());
}

/// A standard fixture whose alice has run out and borrows from a gated donor
/// lending exactly one slot, with waiting for a slot allowed up to `wait`.
async fn one_lending_slot(
    name: &str,
    wait: u64,
) -> (
    Fixture,
    Arc<CredentialPool>,
    String,
    Arc<tokio::sync::Notify>,
    Vec<Server>,
) {
    let mut f = Fixture::new(name);
    let gate = Arc::new(tokio::sync::Notify::new());
    let (personal, _) = fake_holder(f.log.clone(), StatusCode::TOO_MANY_REQUESTS, QUOTA).await;
    let donor = gated_holder(gate.clone()).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor.url.clone();
    f.config.accounts[1].max_shared_requests = None;
    f.config.members[0].max_borrowed_requests = None;
    f.config.admission_wait_seconds = wait;
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");
    (f, pool, alice, gate, vec![personal, donor])
}

async fn open_stream(pool: &Arc<CredentialPool>, key: &str) -> Response {
    pool.router()
        .oneshot(
            Request::post("/v1/responses")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .body(Body::from(CONTEXT))
                .expect("request"),
        )
        .await
        .expect("response")
}

#[tokio::test]
async fn pool_http_busy_slot_holds_a_request_until_a_call_finishes() {
    let (f, pool, alice, gate, _servers) = one_lending_slot("admission-wait", 30).await;

    // The first call occupies the only lending slot and keeps streaming.
    let first = open_stream(&pool, &alice).await;
    assert_eq!(first.status(), StatusCode::OK);
    let (_, text) = capacity(&pool, &alice, "text/plain").await;
    f.log.record(("capacity while busy", &text));
    assert!(
        text.contains("slots      1 of 1 lending slots in use"),
        "{text}"
    );

    // A second call arrives while the slot is busy. It must wait, not fail.
    let waiting = {
        let pool = pool.clone();
        let alice = alice.clone();
        tokio::spawn(async move { open_stream(&pool, &alice).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !waiting.is_finished(),
        "a busy slot must not refuse the request"
    );

    // The first call finishes; the waiting one is admitted and served.
    gate.notify_one();
    let body = axum::body::to_bytes(first.into_body(), MAX_REQUEST_BYTES)
        .await
        .expect("first body");
    assert!(body.ends_with(SUCCESS.as_bytes()));
    // Well inside the five-second re-check: a freed slot wakes the waiter.
    let second = tokio::time::timeout(Duration::from_secs(2), waiting)
        .await
        .expect("admitted as soon as the slot freed")
        .expect("task");
    f.log.record(("waited request", second.status()));
    assert_eq!(second.status(), StatusCode::OK);
    gate.notify_one();
    let body = axum::body::to_bytes(second.into_body(), MAX_REQUEST_BYTES)
        .await
        .expect("second body");
    assert!(body.ends_with(SUCCESS.as_bytes()));
}

#[tokio::test]
async fn pool_http_request_stops_waiting_after_the_admission_wait_and_says_why() {
    let (f, pool, alice, gate, _servers) = one_lending_slot("admission-timeout", 1).await;
    let first = open_stream(&pool, &alice).await;
    assert_eq!(first.status(), StatusCode::OK);

    let started = tokio::time::Instant::now();
    let (status, bytes) = request(&f, &pool, &alice, CONTEXT).await;
    let elapsed = started.elapsed();
    f.log.record(("gave up after", elapsed));
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(elapsed >= Duration::from_secs(1) && elapsed < Duration::from_secs(10));
    let error: serde_json::Value = serde_json::from_slice(&bytes).expect("structured error");
    let message = error["error"]["message"].as_str().expect("message");
    assert!(
        message.contains("busy, with every lending slot in use"),
        "{message}"
    );
    assert!(message.contains("waited 1 second"), "{message}");
    assert!(!message.contains("bob"), "{message}");

    gate.notify_one();
    let _ = axum::body::to_bytes(first.into_body(), MAX_REQUEST_BYTES).await;
}

#[tokio::test]
async fn pool_http_spent_budget_is_refused_at_once_even_when_waiting_is_allowed() {
    let (mut f, pool, alice, _gate, _servers) = one_lending_slot("admission-budget", 30).await;
    drop(pool);
    f.config.members[0].max_borrowed_tokens = Some(1);
    let pool = f.open();
    {
        // Seed the current budget window, or the first admission check rolls
        // the window over and forgets the seeded spend.
        let mut runtime = pool.runtime.lock().expect("ledger");
        runtime.ledger.window = now_seconds().expect("clock") / f.config.budget_window_seconds;
        runtime.ledger.borrowed_tokens.insert("alice".into(), 5);
    }

    let started = tokio::time::Instant::now();
    let (status, bytes) = request(&f, &pool, &alice, CONTEXT).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a spent budget is not waited out"
    );
    let error: serde_json::Value = serde_json::from_slice(&bytes).expect("structured error");
    let message = error["error"]["message"].as_str().expect("message");
    assert!(message.contains("weighted tokens"), "{message}");
    assert!(
        message.contains("resets with the budget window"),
        "{message}"
    );
}

// ----- Provider overloads reported inside the stream ----------------------

const OVERLOADED_REPLY: &str = concat!(
    "event: response.created\n",
    "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-overloaded\"}}\n\n",
    "event: response.failed\n",
    "data: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp-overloaded\",\"status\":\"failed\",",
    "\"error\":{\"code\":\"server_is_overloaded\",\"message\":\"Selected model is at capacity. Please try a different model.\"}}}\n\n",
);

const OVERLOADED_AFTER_OUTPUT: &str = concat!(
    "event: response.created\n",
    "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-late\"}}\n\n",
    "event: response.output_item.added\n",
    "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"reasoning\"}}\n\n",
    "event: response.failed\n",
    "data: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp-late\",\"status\":\"failed\",",
    "\"error\":{\"code\":\"server_is_overloaded\",\"message\":\"Selected model is at capacity. Please try a different model.\"}}}\n\n",
);

/// A holder that streams scripted event-stream replies, repeating the last.
async fn stream_holder(
    log: Arc<TestLog>,
    script: Vec<&'static str>,
) -> (Server, Arc<Mutex<usize>>) {
    let calls = Arc::new(Mutex::new(0_usize));
    let counter = calls.clone();
    let router = Router::new().route(
        "/v1/responses",
        post(move |_headers: HeaderMap, _body: Bytes| {
            let log = log.clone();
            let counter = counter.clone();
            let script = script.clone();
            async move {
                let call = {
                    let mut calls = counter.lock().expect("calls");
                    *calls += 1;
                    *calls
                };
                let reply = script[(call - 1).min(script.len() - 1)];
                log.record(("stream holder", call, reply.len()));
                (
                    StatusCode::OK,
                    [("content-type", "text/event-stream")],
                    reply,
                )
            }
        }),
    );
    (serve(router).await, calls)
}

#[tokio::test]
async fn pool_http_overload_inside_the_stream_is_retried_before_any_output() {
    let mut f = Fixture::new("stream-overload-retry");
    let (personal, personal_calls) =
        stream_holder(f.log.clone(), vec![OVERLOADED_REPLY, COMPLETED_WITH_USAGE]).await;
    let (donor, donor_seen) = fake_holder(f.log.clone(), StatusCode::OK, SUCCESS).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    f.config.accounts[1].responses_url = donor.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let (status, body) = request(&f, &pool, &alice, CONTEXT).await;
    assert_eq!(status, StatusCode::OK);
    // The client sees only the reply that worked: the failed one never left the pool.
    assert_eq!(body.as_ref(), COMPLETED_WITH_USAGE.as_bytes());
    assert_eq!(calls(&personal_calls), 2);
    // An overload is waited out on the same account, never moved to a colleague's.
    assert!(donor_seen.lock().expect("donor").is_empty());
    let lines = wait_for_usage_records(&f, 1).await;
    assert_eq!(lines[0]["overload_retries"], 1);
    assert!(lines[0].get("admission_wait_ms").is_none());
}

#[tokio::test]
async fn pool_http_overload_after_output_began_is_relayed_unchanged() {
    let mut f = Fixture::new("stream-overload-late");
    let (personal, personal_calls) =
        stream_holder(f.log.clone(), vec![OVERLOADED_AFTER_OUTPUT, SUCCESS]).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let (status, body) = request(&f, &pool, &alice, CONTEXT).await;
    assert_eq!(status, StatusCode::OK);
    // Output had begun, so retrying could replay it: the failure goes through.
    assert_eq!(body.as_ref(), OVERLOADED_AFTER_OUTPUT.as_bytes());
    assert_eq!(calls(&personal_calls), 1);
}

#[tokio::test]
async fn pool_http_persistent_stream_overload_is_relayed_after_the_retry_bound() {
    let mut f = Fixture::new("stream-overload-bounded");
    let (personal, personal_calls) = stream_holder(f.log.clone(), vec![OVERLOADED_REPLY]).await;
    f.config.accounts[0].responses_url = personal.url.clone();
    let pool = f.open();
    let alice = read_secret(&f.config.members[0].token_file).expect("member key");

    let (status, body) = request(&f, &pool, &alice, CONTEXT).await;
    f.log.record(("bounded stream overload", status, calls(&personal_calls)));
    assert_eq!(status, StatusCode::OK);
    // The provider's own failure reaches Codex once the retries are spent.
    assert_eq!(body.as_ref(), OVERLOADED_REPLY.as_bytes());
    assert_eq!(
        calls(&personal_calls),
        1 + OVERLOAD_RETRY_MAX_ATTEMPTS as usize
    );
}
