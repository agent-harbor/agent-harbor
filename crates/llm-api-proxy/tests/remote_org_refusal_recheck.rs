// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The re-check of an account its organization refuses (RLP-AREQ7,
//! `specs/Remote-LLM-Proxy-Account-Selection.md` § Tracking a refusal to its
//! resolution; milestone ORT1 of
//! `milestones/2026-11-08-Organization-Refusal-Tracking.milestones.org`).
//!
//! Every test runs the real `llm-api-proxy serve-remote` binary as a separate
//! process with its own state directory and a real temporary
//! `ah-credentials` registry of fake Claude API keys, and talks to it over
//! real TLS with base-URL requests, as `remote_account_selection.rs` does.
//!
//! # Mocks
//!
//! - **Fixture provider.** A loopback HTTPS server stands in for
//!   `api.anthropic.com` (`--route`, trusted through `--upstream-ca-cert`).
//!   It answers per account key as the test scripts it (serves, refuses with
//!   the organization refusal as a `401` or a `403`, answers a limit `429`,
//!   a `5xx`, or hangs) and records every request with the status it
//!   answered, which is how the tests count the inference calls a re-check
//!   spends. Justification: external determinism, and no request to a real
//!   provider account.
//! - **The health clock** (`AH_ACCOUNT_HEALTH_TEST_CLOCK_OFFSET_FILE`, read
//!   only by the `test-support` build the tests spawn) moves the proxy's
//!   notion of time past the re-check interval (the interval's lower bound is
//!   10 minutes, so a test cannot configure a shorter one) and past the
//!   retention periods, instead of waiting; the re-check's poll period and
//!   timeout are shortened by `AH_ORGANIZATION_REFUSAL_RECHECK_POLL_MS` and
//!   `AH_ORGANIZATION_REFUSAL_RECHECK_TIMEOUT_MS`, read by the same build.
//! - **Static device-token verifier**, and a throwaway admin token listed by
//!   digest to read the real admin surface (`/status`, `/metrics`).
//!
//! Every key, token and account here is a fake test value.

#[path = "support/remote_proxy.rs"]
mod support;

use std::collections::HashMap;
use std::sync::Mutex;

use support::*;

const REQUEST_BODY: &str = r#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#;
const PLACEHOLDER: &str = "ah-proxy-managed";
const ORGANIZATION_REFUSAL_MESSAGE: &str =
    "OAuth authentication is currently not allowed for this organization.";
const ADMIN_TOKEN: &str = "ahadm_test_ort1_admin_token_0001";

const CLOCK_ENV: &str = "AH_ACCOUNT_HEALTH_TEST_CLOCK_OFFSET_FILE";
const POLL_ENV: &str = "AH_ORGANIZATION_REFUSAL_RECHECK_POLL_MS";
const TIMEOUT_ENV: &str = "AH_ORGANIZATION_REFUSAL_RECHECK_TIMEOUT_MS";

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

fn key_of(account: &str) -> String {
    format!("sk-ant-api03-fake-{account}-account-key")
}

fn account_of(key: &str) -> String {
    key.trim_start_matches("sk-ant-api03-fake-")
        .trim_end_matches("-account-key")
        .to_string()
}

// ---------------------------------------------------------------------------
// The fixture provider
// ---------------------------------------------------------------------------

/// How the fixture provider answers one account's key.
#[derive(Clone, Copy, Debug)]
enum Mode {
    /// `200`.
    Serve,
    /// The organization refusal as this status (`401` or `403`).
    Refuse(u16),
    /// A limit `429` naming a reset after this many seconds (`Retry-After`).
    Limit(u64),
    /// This status with an error body naming an error code (`401`:
    /// `authentication_error`, else `api_error`) that is not the refusal.
    Fail(u16),
    /// This status with no body at all.
    Bare(u16),
    /// Hold the answer until [`Script::release`], then refuse as a `403`.
    Hang,
}

/// One inference request the provider received.
#[derive(Clone, Debug)]
struct Call {
    account: String,
    /// The minimal probe shape of a re-check (`max_tokens` 1), as opposed to
    /// a session's own request.
    probe: bool,
    /// The status answered (`0` while the answer is held).
    answered: u16,
    body: String,
}

#[derive(Default)]
struct Script {
    modes: HashMap<String, Mode>,
    calls: Vec<Call>,
    release: bool,
}

type Shared = Arc<Mutex<Script>>;

fn lock(script: &Shared) -> std::sync::MutexGuard<'_, Script> {
    script.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn refusal_body(status: u16) -> String {
    serde_json::json!({
        "type": "error",
        "error": {
            "type": if status == 401 { "authentication_error" } else { "permission_error" },
            "message": ORGANIZATION_REFUSAL_MESSAGE,
        },
    })
    .to_string()
}

fn responder(script: Shared) -> Responder {
    Arc::new(move |request: &ObservedRequest| {
        let key = request.header_values("x-api-key").concat();
        let account = account_of(&key);
        let body = String::from_utf8_lossy(&request.body).into_owned();
        let probe = serde_json::from_str::<serde_json::Value>(&body)
            .is_ok_and(|json| json["max_tokens"] == 1);
        let (index, mode) = {
            let mut script = lock(&script);
            let mode = script.modes.get(&account).copied().unwrap_or(Mode::Serve);
            script.calls.push(Call {
                account,
                probe,
                answered: 0,
                body,
            });
            (script.calls.len() - 1, mode)
        };
        let mode = if let Mode::Hang = mode {
            // The fixture holds the answer. The responder is synchronous and
            // runs on the runtime the test itself runs on, so the wait hands
            // its worker over (`block_in_place`, multi-thread flavour) instead
            // of freezing the timers the test waits with.
            tokio::task::block_in_place(|| {
                let started = std::time::Instant::now();
                while !lock(&script).release && started.elapsed() < Duration::from_secs(25) {
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
            Mode::Refuse(403)
        } else {
            mode
        };
        let answer = match mode {
            Mode::Serve | Mode::Hang => SimResponse::ok(),
            Mode::Refuse(status) => SimResponse {
                status,
                headers: vec![("content-type".into(), "application/json".into())],
                body: refusal_body(status).into_bytes(),
            },
            Mode::Limit(retry_after) => SimResponse {
                status: 429,
                headers: vec![
                    ("content-type".into(), "application/json".into()),
                    ("retry-after".into(), retry_after.to_string()),
                ],
                body: r#"{"type":"error","error":{"type":"rate_limit_error","message":"usage limit reached"}}"#
                    .into(),
            },
            Mode::Fail(status) => SimResponse {
                status,
                headers: vec![("content-type".into(), "application/json".into())],
                body: format!(
                    r#"{{"type":"error","error":{{"type":"{}","message":"fixture {status}"}}}}"#,
                    if status == 401 {
                        "authentication_error"
                    } else {
                        "api_error"
                    }
                )
                .into_bytes(),
            },
            Mode::Bare(status) => SimResponse {
                status,
                headers: Vec::new(),
                body: Vec::new(),
            },
        };
        lock(&script).calls[index].answered = answer.status;
        answer
    })
}

// ---------------------------------------------------------------------------
// The rig: provider, registry, proxy, clock
// ---------------------------------------------------------------------------

struct Rig {
    _work: tempfile::TempDir,
    script: Shared,
    _provider: ProviderSim,
    setup: ProxySetup,
    clock: PathBuf,
    log: TestLog,
    proxy: Option<ProxyProcess>,
    ca_pem: String,
    runs: usize,
}

impl Rig {
    /// A rig with Claude accounts `names` (the first is the host's default)
    /// and `config_extra` in the proxy host's configuration.
    async fn new(test: &str, names: &[&str], config_extra: &str) -> Self {
        let mut log = TestLog::new(test);
        let work = tempfile::tempdir().expect("tempdir");
        let script: Shared = Arc::default();
        let provider = ProviderSim::start_with(work.path(), responder(script.clone())).await;
        let clock = work.path().join("health-clock-offset-ms");
        std::fs::write(&clock, "0").expect("write the clock offset");
        let mut setup = ProxySetup::bare(work.path()).with_provider(&provider);
        for name in names {
            setup
                .add_account(
                    ah_credentials::AgentSoftware::Claude,
                    name,
                    serde_json::json!({ "ANTHROPIC_API_KEY": key_of(name) }),
                )
                .await;
        }
        setup.set_default_account("claude", names[0]);
        setup.set_config_extra(&format!(
            "[credentials.selection]\nmax-concurrent-per-account = 4\n{config_extra}"
        ));
        setup.extra_env.push((CLOCK_ENV.to_string(), clock.clone().into_os_string()));
        setup.extra_env.push((POLL_ENV.to_string(), "100".into()));
        setup.extra_env.push((TIMEOUT_ENV.to_string(), "3000".into()));
        let hashes = work.path().join("admin-token-hashes");
        std::fs::write(
            &hashes,
            format!(
                "# throwaway admin token\n{} ops\n",
                DeviceToken::new(ADMIN_TOKEN).sha256_hex()
            ),
        )
        .expect("write admin hashes");
        setup.extra_args.extend([
            "--admin-auth".to_string(),
            format!("token-hashes:{}", hashes.display()),
        ]);
        let proxy = setup.start(&mut log, "run1").await;
        let ca_pem = setup.ca_pem();
        Self {
            _work: work,
            script,
            _provider: provider,
            setup,
            clock,
            log,
            proxy: Some(proxy),
            ca_pem,
            runs: 1,
        }
    }

    fn proxy(&self) -> &ProxyProcess {
        self.proxy.as_ref().expect("the proxy runs")
    }

    fn set(&self, account: &str, mode: Mode) {
        lock(&self.script).modes.insert(account.to_string(), mode);
    }

    fn calls(&self) -> Vec<Call> {
        lock(&self.script).calls.clone()
    }

    fn probes(&self) -> Vec<Call> {
        self.calls().into_iter().filter(|call| call.probe).collect()
    }

    /// Move the proxy's health clock to `offset_ms` past the system clock.
    fn clock_at(&self, offset_ms: i64) {
        std::fs::write(&self.clock, offset_ms.to_string()).expect("write the clock offset");
    }

    /// Stop the proxy and start it again on the same state (a restart).
    async fn restart(&mut self) {
        self.proxy = None;
        self.runs += 1;
        let run = format!("run{}", self.runs);
        self.proxy = Some(self.setup.start(&mut self.log, &run).await);
        self.ca_pem = self.setup.ca_pem();
    }

    async fn open(&self, body: serde_json::Value) -> Opened {
        let response =
            open_capture_session(self.proxy().addr(), &self.ca_pem, VALID_TOKEN, &body).await;
        Opened {
            json: serde_json::from_slice(&response.body).unwrap_or(serde_json::Value::Null),
        }
    }

    async fn session(&self, id: &str) -> Opened {
        self.open(serde_json::json!({ "ah_session_id": id, "agent": "claude" })).await
    }

    async fn named_session(&self, id: &str, account: &str) -> Opened {
        self.open(serde_json::json!({
            "ah_session_id": id, "agent": "claude", "account": account
        }))
        .await
    }

    async fn call(&self, opened: &Opened) -> HttpResponse {
        let request = format!(
            "POST /p/{PROVIDER_HOST}/v1/messages HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\ncontent-type: application/json\r\nProxy-Authorization: {}\r\nx-api-key: {PLACEHOLDER}\r\ncontent-length: {}\r\n\r\n{REQUEST_BODY}",
            opened.auth(),
            REQUEST_BODY.len()
        );
        fetch(self.proxy().addr(), &self.ca_pem, &request).await
    }

    /// The first request of a fresh session on the default account, refused
    /// by the organization: the account is marked and the request replayed
    /// on an alternate. Returns once the mark is in the health file.
    async fn refuse_the_default(&mut self, status: u16, id: &str) -> Opened {
        self.set("main", Mode::Refuse(status));
        let opened = self.session(id).await;
        self.log.check(
            opened.account() == "main",
            format!("bound to the default: {}", opened.json),
        );
        let response = self.call(&opened).await;
        self.log.check(
            response.status == 200,
            format!("the alternate answers the agent: {}", response.status),
        );
        self.wait_health("claude:main", "marked", |record| {
            record["state"] == "unhealthy" && record["cause"] == "organization_refused"
        })
        .await;
        opened
    }

    fn health_record(&self, account_id: &str) -> Option<serde_json::Value> {
        let path = self
            .setup
            .credentials_dir
            .join(ah_credentials::account_health::ACCOUNT_HEALTH_FILE);
        let file: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        file["accounts"]
            .as_array()?
            .iter()
            .find(|record| record["account_id"] == account_id)
            .cloned()
    }

    async fn wait_health(
        &mut self,
        account_id: &str,
        what: &str,
        matches: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let deadline = std::time::Instant::now() + STEP_TIMEOUT;
        loop {
            if let Some(record) = self.health_record(account_id).filter(|record| matches(record)) {
                self.log.line(format!("{what}: health of {account_id}: {record}"));
                return record;
            }
            if std::time::Instant::now() > deadline {
                let seen = self.health_record(account_id);
                self.log.fail(format!("{what}: health of {account_id} is {seen:?}"));
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// Wait until the provider has received `count` probes.
    async fn wait_probes(&mut self, count: usize, what: &str) {
        let deadline = std::time::Instant::now() + STEP_TIMEOUT;
        while self.probes().len() < count {
            if std::time::Instant::now() > deadline {
                let seen = self.probes().len();
                self.log.fail(format!("{what}: {seen} probes, expected {count}"));
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    async fn admin(&mut self, path: &str) -> HttpResponse {
        let request = format!(
            "GET /.well-known/agent-harbor/{path} HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\nAuthorization: Bearer {ADMIN_TOKEN}\r\n\r\n"
        );
        let response = fetch(self.proxy().addr(), &self.ca_pem, &request).await;
        self.log.check(response.status == 200, format!("/{path} answers 200"));
        response
    }

    /// The status document's entry of `account` (`main`), if any.
    async fn status_of(&mut self, account: &str) -> Option<serde_json::Value> {
        let response = self.admin("status").await;
        let json: serde_json::Value = serde_json::from_slice(&response.body).expect("status JSON");
        self.log.line(format!("status accounts: {}", json["accounts"]));
        json["accounts"]
            .as_array()?
            .iter()
            .find(|entry| entry["account"] == account)
            .cloned()
    }

    async fn metrics(&mut self) -> String {
        let text = self.admin("metrics").await.body_text();
        self.log.line(format!("metrics:\n{text}"));
        text
    }

    /// The proxy's output without ANSI styling.
    fn plain_output(&self) -> String {
        let output = self.proxy().output();
        let mut plain = String::with_capacity(output.len());
        let mut chars = output.chars();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                plain.push(c);
            }
        }
        plain
    }
}

struct Opened {
    json: serde_json::Value,
}

impl Opened {
    fn account(&self) -> String {
        self.json["account"].as_str().unwrap_or_default().to_string()
    }

    fn auth(&self) -> String {
        basic(
            self.json["capture_session_id"].as_str().expect("capture_session_id"),
            VALID_TOKEN,
        )
    }
}

/// The value of the sample `series` (name and labels) in the Prometheus text.
fn sample(text: &str, series: &str) -> Option<f64> {
    text.lines()
        .find_map(|line| line.strip_prefix(series).and_then(|rest| rest.strip_prefix(' ')))
        .and_then(|value| value.trim().parse().ok())
}

fn series(name: &str, account: &str, extra: &[(&str, &str)]) -> String {
    let mut labels = format!("agent=\"claude\",account=\"{account}\"");
    for (key, value) in extra {
        labels.push_str(&format!(",{key}=\"{value}\""));
    }
    format!("ah_llm_proxy_{name}{{{labels}}}")
}

/// The `outcome` label of every sample of the last re-check gauge of the
/// account, with its value: the gauge must carry exactly one per refused
/// account, the outcome of the latest re-check.
fn last_recheck_samples(text: &str, account: &str) -> Vec<(String, f64)> {
    let prefix = format!(
        "ah_llm_proxy_account_refusal_last_recheck_timestamp_seconds{{agent=\"claude\",account=\"{account}\",outcome=\""
    );
    text.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix(&prefix)?;
            let (outcome, value) = rest.split_once("\"} ")?;
            Some((outcome.to_string(), value.trim().parse().ok()?))
        })
        .collect()
}

fn now_s() -> f64 {
    chrono::Utc::now().timestamp() as f64
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Spec § Tracking a refusal to its resolution, "The re-check": an account
/// refused as a `403` leaves selection at its first refusal; once the
/// provider serves it again, the re-check of the first interval reports
/// `restored`, the mark ends with the recovery cause `recheck`, the proxy
/// logs `account_recovered` (reason `recheck`) and the next new session is
/// bound to the account (it is the host's default).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn org_refusal_recheck_restores_account() {
    let mut rig = Rig::new(
        "org_refusal_recheck_restores_account",
        &["main", "spare"],
        "",
    )
    .await;
    rig.refuse_the_default(403, "restore-1").await;

    // Out of selection: new sessions get the spare although main is the
    // host's default.
    let during = rig.session("restore-2").await;
    rig.log.check(
        during.account() == "spare",
        format!("the refused account is not selected: {}", during.json),
    );
    rig.log.check(
        rig.probes().is_empty(),
        "no re-check before the first interval",
    );

    // The provider serves the account again; the first interval passes.
    rig.set("main", Mode::Serve);
    rig.clock_at(HOUR_MS + 5 * MINUTE_MS);
    let record = rig
        .wait_health("claude:main", "restored", |record| {
            record["state"] == "healthy" && record["recovered"]["cause"] == "recheck"
        })
        .await;
    rig.log.check(
        record["rechecks"] == 1 && record["last_recheck_outcome"] == "restored",
        format!("one re-check, restored: {record}"),
    );
    rig.log.check(
        record["recovered"]["at_ms"].as_i64().unwrap_or(0)
            >= record["last_recheck_at_ms"].as_i64().unwrap_or(1),
        "the mark ended at the re-check",
    );

    let output = rig.plain_output();
    let recovered: Vec<&str> = output
        .lines()
        .filter(|line| line.contains("account_recovered"))
        .filter(|line| line.split(' ').any(|word| word == "reason=recheck"))
        .collect();
    rig.log.check(
        recovered.len() == 1 && recovered[0].contains("claude:main"),
        format!("account_recovered with reason recheck is logged once: {recovered:?}"),
    );

    let next = rig.session("restore-3").await;
    rig.log.check(
        next.account() == "main",
        format!(
            "the next new session is bound to the restored account: {}",
            next.json
        ),
    );
    let reply = rig.call(&next).await;
    rig.log.check(reply.status == 200, "and is served by it");
    rig.log.check(
        !output.contains(&key_of("main")) && !output.contains(&key_of("spare")),
        "no account key in the proxy's output",
    );
}

/// Re-checks against a provider that keeps refusing, in both forms of the
/// refusal (`403` and `401`), count up, keep the mark and never select the
/// account; the record says what the last one found.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn org_refusal_recheck_still_refused_keeps_mark() {
    for (status, code) in [(403_u16, "permission_error"), (401, "authentication_error")] {
        let name = format!("org_refusal_recheck_still_refused_keeps_mark_{status}");
        let mut rig = Rig::new(&name, &["main", "spare"], "").await;
        rig.refuse_the_default(status, "still-1").await;

        for round in 1..=3_i64 {
            rig.clock_at(round * HOUR_MS + 5 * MINUTE_MS);
            let record = rig
                .wait_health("claude:main", "rechecked", |record| {
                    record["rechecks"] == round
                })
                .await;
            rig.log.check(
                record["state"] == "unhealthy"
                    && record["cause"] == "organization_refused"
                    && record["last_recheck_outcome"] == "refused"
                    && record["last_recheck_detail"] == code
                    && record["recovered"].is_null(),
                format!("{status}: round {round}: the mark stands, detail {code}: {record}"),
            );
            let fresh = rig.session(&format!("still-{status}-{round}")).await;
            rig.log.check(
                fresh.account() == "spare",
                format!("{status}: round {round}: the refused account is never selected"),
            );
            // The next check waits for the next interval: nothing more is
            // sent while the clock stands still (several poll periods).
            sleep(Duration::from_millis(500)).await;
            let sent = rig.probes().len();
            rig.log.check(
                i64::try_from(sent).is_ok_and(|sent| sent == round),
                format!("{status}: round {round}: one probe per interval, {sent} sent"),
            );
        }
        let probes = rig.probes();
        rig.log.check(
            probes.len() == 3
                && probes.iter().all(|probe| probe.account == "main" && probe.answered == status),
            format!("{status}: exactly one probe per interval, all on main: {probes:?}"),
        );
    }
}

/// A re-check answered with a `429` that is not the organization refusal
/// means the provider authenticated the account: the mark ends (`recheck`)
/// and the account is marked limited until the reset the `429` names, so it
/// is still not selected, as after any limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn org_refusal_recheck_429_counts_as_restored_and_limited() {
    let mut rig = Rig::new(
        "org_refusal_recheck_429_counts_as_restored_and_limited",
        &["main", "spare"],
        "",
    )
    .await;
    rig.refuse_the_default(403, "limited-1").await;
    rig.set("main", Mode::Limit(2 * 3600));
    rig.clock_at(HOUR_MS + 5 * MINUTE_MS);
    let record = rig
        .wait_health("claude:main", "restored by a 429", |record| {
            record["state"] == "healthy" && record["recovered"]["cause"] == "recheck"
        })
        .await;
    rig.log.check(
        record["last_recheck_outcome"] == "restored" && record["last_recheck_detail"] == "429",
        format!("the 429 counts as restored: {record}"),
    );
    let status = rig.status_of("main").await.expect("main in the status document");
    let until = status["limited_until_ms"].as_i64().unwrap_or(0);
    let wanted = chrono::Utc::now().timestamp_millis() + 2 * HOUR_MS;
    rig.log.check(
        (until - wanted).abs() < 5 * MINUTE_MS,
        format!("limited until the named reset ({until} vs {wanted}): {status}"),
    );
    let fresh = rig.session("limited-2").await;
    rig.log.check(
        fresh.account() == "spare",
        format!("a limited account is not selected: {}", fresh.json),
    );
}

/// A `5xx`, a plain `401` that is not the refusal, a timeout and a
/// credential the proxy cannot load are inconclusive: the mark stays and
/// the next check runs at the next interval, not earlier.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn org_refusal_recheck_inconclusive_on_5xx_and_timeout() {
    let mut rig = Rig::new(
        "org_refusal_recheck_inconclusive_on_5xx_and_timeout",
        &["main", "spare"],
        "",
    )
    .await;
    rig.refuse_the_default(403, "inconclusive-1").await;

    let mut at = 0_i64;
    let cases: [(&str, Option<Mode>, &str); 4] = [
        ("a 5xx", Some(Mode::Bare(503)), "503"),
        ("a plain 401", Some(Mode::Fail(401)), "authentication_error"),
        ("a timeout", Some(Mode::Hang), "timeout"),
        ("an unloadable credential", None, "remote_proxy_"),
    ];
    for (round, (what, mode, detail)) in (1_i64..).zip(cases) {
        match mode {
            Some(mode) => rig.set("main", mode),
            None => {
                rig.setup
                    .add_account(
                        ah_credentials::AgentSoftware::Claude,
                        "main",
                        serde_json::json!({ "unrelated": "no key here" }),
                    )
                    .await;
            }
        }
        let probes_before = rig.probes().len();
        at += HOUR_MS + 5 * MINUTE_MS;
        rig.clock_at(at);
        let record =
            rig.wait_health("claude:main", what, |record| record["rechecks"] == round).await;
        rig.log.check(
            record["state"] == "unhealthy"
                && record["cause"] == "organization_refused"
                && record["last_recheck_outcome"] == "inconclusive"
                && record["last_recheck_detail"].as_str().is_some_and(|d| d.contains(detail)),
            format!("{what} is inconclusive and keeps the mark ({detail}): {record}"),
        );
        let sent = rig.probes().len() - probes_before;
        rig.log.check(
            sent == usize::from(mode.is_some()),
            format!("{what}: {sent} probes sent"),
        );
        // The next check waits for the next interval: half of it later, no
        // request is made.
        rig.clock_at(at + 30 * MINUTE_MS);
        sleep(Duration::from_millis(700)).await;
        rig.log.check(
            rig.probes().len() == probes_before + sent,
            format!("{what}: nothing is sent before the next interval"),
        );
    }
    lock(&rig.script).release = true;
}

/// A slow re-check is never doubled: while one is in flight, further
/// intervals that fall due start none; the interval is clamped to 10 minutes
/// at the low end and 24 hours at the high end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn org_refusal_recheck_one_in_flight_and_interval_clamped() {
    // One in flight per account.
    let mut rig = Rig::new(
        "org_refusal_recheck_one_in_flight",
        &["main", "spare"],
        "[credentials.switching]\norganization-refusal-recheck-interval = \"1h\"\n",
    )
    .await;
    rig.refuse_the_default(403, "slow-1").await;
    rig.set("main", Mode::Hang);
    // The answer is held for up to 25 s; the check's own timeout is 3 s, so
    // the in-flight window below stays inside it.
    rig.clock_at(HOUR_MS + 5 * MINUTE_MS);
    rig.wait_probes(1, "the first re-check starts").await;
    rig.clock_at(5 * HOUR_MS);
    sleep(Duration::from_millis(1200)).await;
    rig.log.check(
        rig.probes().len() == 1,
        format!(
            "more intervals fell due, no second re-check starts: {}",
            rig.probes().len()
        ),
    );
    let during = rig.health_record("claude:main").expect("record");
    rig.log.check(
        during["rechecks"].is_null() || during["rechecks"] == 0,
        format!("the slow check is not yet counted: {during}"),
    );
    // Its timeout ends it (inconclusive); the interval since then starts anew.
    rig.wait_health("claude:main", "timed out", |record| record["rechecks"] == 1)
        .await;
    lock(&rig.script).release = true;
    rig.set("main", Mode::Refuse(403));
    rig.clock_at(6 * HOUR_MS + 10 * MINUTE_MS);
    rig.wait_health("claude:main", "the next interval's check", |record| {
        record["rechecks"] == 2
    })
    .await;
    rig.log.check(rig.probes().len() == 2, "exactly two probes overall");
    drop(rig);

    // Clamped below to 10 minutes: "1m" waits ten.
    let mut low = Rig::new(
        "org_refusal_recheck_interval_clamped_low",
        &["main", "spare"],
        "[credentials.switching]\norganization-refusal-recheck-interval = \"1m\"\n",
    )
    .await;
    low.refuse_the_default(403, "low-1").await;
    low.clock_at(9 * MINUTE_MS);
    sleep(Duration::from_millis(900)).await;
    low.log.check(
        low.probes().is_empty(),
        "nine minutes in: below the clamp, no re-check",
    );
    low.clock_at(11 * MINUTE_MS);
    low.wait_probes(1, "past ten minutes").await;
    drop(low);

    // Clamped above to 24 hours: "100h" waits a day.
    let mut high = Rig::new(
        "org_refusal_recheck_interval_clamped_high",
        &["main", "spare"],
        "[credentials.switching]\norganization-refusal-recheck-interval = \"100h\"\n",
    )
    .await;
    high.refuse_the_default(403, "high-1").await;
    high.clock_at(23 * HOUR_MS);
    sleep(Duration::from_millis(900)).await;
    high.log.check(high.probes().is_empty(), "23 hours in: no re-check yet");
    high.clock_at(25 * HOUR_MS);
    high.wait_probes(1, "past 24 hours").await;
}

/// An ended refusal record survives a restart and is dropped only 30 days
/// after it ended, while a non-refusal episode's record keeps the one-day
/// rule.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn org_refusal_resolved_record_kept_30_days() {
    let mut rig = Rig::new(
        "org_refusal_resolved_record_kept_30_days",
        &["main", "spare", "side"],
        "",
    )
    .await;
    // The refusal episode, ended by a re-check.
    rig.refuse_the_default(403, "keep-1").await;
    rig.set("main", Mode::Serve);
    rig.clock_at(HOUR_MS + 5 * MINUTE_MS);
    let resolved = rig
        .wait_health("claude:main", "restored", |record| {
            record["state"] == "healthy"
        })
        .await;
    let resolved_at = resolved["recovered"]["at_ms"].as_i64().expect("recovered.at_ms");

    // A non-refusal episode: one plain 401 makes `side` suspect, its next
    // success ends the episode.
    rig.clock_at(0);
    rig.set("side", Mode::Fail(401));
    let side = rig.named_session("keep-side", "side").await;
    let _ = rig.call(&side).await;
    rig.wait_health("claude:side", "suspect", |record| {
        record["state"] == "suspect"
    })
    .await;
    rig.set("side", Mode::Serve);
    let _ = rig.call(&side).await;
    rig.wait_health("claude:side", "recovered", |record| {
        record["state"] == "healthy" && record["recovered"]["cause"] == "success"
    })
    .await;

    // The day-old record goes, the refusal's stays until 30 days after it
    // ended.
    for (days, refusal_kept) in [(10_i64, true), (29, true), (31, false)] {
        rig.clock_at(days * DAY_MS);
        rig.restart().await;
        // The pruned file is written at start; the status document is pruned
        // at read.
        let deadline = std::time::Instant::now() + STEP_TIMEOUT;
        loop {
            let main = rig.health_record("claude:main").is_some();
            let side = rig.health_record("claude:side").is_some();
            if main == refusal_kept && !side {
                break;
            }
            if std::time::Instant::now() > deadline {
                rig.log.fail(format!(
                    "+{days} days: file holds main={main} side={side}, expected \
                     main={refusal_kept} side=false"
                ));
            }
            sleep(Duration::from_millis(50)).await;
        }
        let status_main = rig.status_of("main").await;
        rig.log.check(
            status_main.as_ref().is_some_and(|entry| entry["resolved_at_ms"].is_i64())
                == refusal_kept,
            format!("+{days} days: the status document agrees: {status_main:?}"),
        );
        let metrics = rig.metrics().await;
        let resolved_series = sample(
            &metrics,
            &series(
                "account_refusal_resolved_timestamp_seconds",
                "main",
                &[("cause", "recheck")],
            ),
        );
        rig.log.check(
            resolved_series.is_some() == refusal_kept,
            format!(
                "+{days} days: the resolved series is exported only while kept: {resolved_series:?}"
            ),
        );
        if refusal_kept {
            rig.log.check(
                resolved_series.is_some_and(|at| (at - resolved_at as f64 / 1000.0).abs() < 2.0),
                "and it carries the time the refusal ended",
            );
        }
    }
}

/// The admin metrics endpoint exports the five new series with the right
/// values across refused, re-checked and resolved, and no free-text label.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn org_refusal_metrics_exported() {
    let mut rig = Rig::new("org_refusal_metrics_exported", &["main", "spare"], "").await;
    let offset = 3 * DAY_MS;
    rig.clock_at(offset);
    let health_now_s = || now_s() + offset as f64 / 1000.0;
    rig.refuse_the_default(403, "metrics-1").await;

    // Refused, not yet re-checked.
    let refused = rig.metrics().await;
    let cause = series(
        "account_health_cause",
        "main",
        &[("cause", "organization_refused")],
    );
    rig.log.check(
        sample(&refused, &cause) == Some(1.0),
        "health cause is 1 while refused",
    );
    let since = sample(
        &refused,
        &series("account_refused_since_timestamp_seconds", "main", &[]),
    );
    rig.log.check(
        since.is_some_and(|since| (since - health_now_s()).abs() < 120.0),
        format!("refused since the first refusal ({since:?})"),
    );
    rig.log.check(
        last_recheck_samples(&refused, "main").is_empty(),
        "no last re-check before one ran",
    );
    rig.log.check(
        refused.lines().all(|line| {
            !line.starts_with("ah_llm_proxy_account_refusal_resolved_timestamp_seconds{")
        }),
        "nothing resolved yet",
    );
    for family in [
        "account_health_cause",
        "account_refused_since_timestamp_seconds",
        "account_refusal_last_recheck_timestamp_seconds",
        "account_refusal_rechecks_total",
        "account_refusal_resolved_timestamp_seconds",
    ] {
        rig.log.check(
            refused.contains(&format!("# TYPE ah_llm_proxy_{family} ")),
            format!("{family} is declared"),
        );
    }

    // Re-checked once, still refused.
    rig.clock_at(offset + HOUR_MS + 5 * MINUTE_MS);
    rig.wait_health("claude:main", "rechecked", |record| record["rechecks"] == 1)
        .await;
    let rechecked = rig.metrics().await;
    let last = last_recheck_samples(&rechecked, "main");
    rig.log.check(
        matches!(last.as_slice(), [(outcome, at)]
            if outcome == "refused" && (at - (health_now_s() + 3900.0)).abs() < 120.0),
        format!("exactly one last re-check series: its time and outcome refused ({last:?})"),
    );
    rig.log.check(
        sample(
            &rechecked,
            &series(
                "account_refusal_rechecks_total",
                "main",
                &[("outcome", "refused")],
            ),
        ) == Some(1.0),
        "one re-check counted as refused",
    );
    rig.log.check(sample(&rechecked, &cause) == Some(1.0), "still refused");

    // An inconclusive re-check replaces the outcome label: still one series.
    rig.set("main", Mode::Bare(503));
    rig.clock_at(offset + 2 * HOUR_MS + 10 * MINUTE_MS);
    rig.wait_health("claude:main", "inconclusive", |record| {
        record["rechecks"] == 2
    })
    .await;
    let inconclusive = rig.metrics().await;
    let last = last_recheck_samples(&inconclusive, "main");
    rig.log.check(
        matches!(last.as_slice(), [(outcome, at)]
            if outcome == "inconclusive" && (at - (health_now_s() + 7800.0)).abs() < 120.0),
        format!("the series now says inconclusive, the old one is gone ({last:?})"),
    );
    rig.log.check(sample(&inconclusive, &cause) == Some(1.0), "still refused");

    // Refused again: the series follows the latest outcome back.
    rig.set("main", Mode::Refuse(403));
    rig.clock_at(offset + 3 * HOUR_MS + 15 * MINUTE_MS);
    rig.wait_health("claude:main", "refused again", |record| {
        record["rechecks"] == 3
    })
    .await;
    let again = rig.metrics().await;
    let last = last_recheck_samples(&again, "main");
    rig.log.check(
        matches!(last.as_slice(), [(outcome, at)]
            if outcome == "refused" && (at - (health_now_s() + 11700.0)).abs() < 120.0),
        format!("refused again is the one series ({last:?})"),
    );

    // Refused once more (refused 3, inconclusive 1), then inconclusive: the
    // latest outcome is now the minority one, so a label taken from the most
    // counted outcome (rather than the latest) would say refused.
    rig.set("main", Mode::Refuse(403));
    rig.clock_at(offset + 4 * HOUR_MS + 20 * MINUTE_MS);
    rig.wait_health("claude:main", "refused a third time", |record| {
        record["rechecks"] == 4
    })
    .await;
    rig.set("main", Mode::Bare(503));
    rig.clock_at(offset + 5 * HOUR_MS + 25 * MINUTE_MS);
    rig.wait_health("claude:main", "inconclusive again", |record| {
        record["rechecks"] == 5
    })
    .await;
    let minority = rig.metrics().await;
    let last = last_recheck_samples(&minority, "main");
    rig.log.check(
        matches!(last.as_slice(), [(outcome, _)] if outcome == "inconclusive"),
        format!("refused 3, inconclusive 2: the gauge still names the latest ({last:?})"),
    );

    // Resolved by the next re-check.
    rig.set("main", Mode::Serve);
    rig.clock_at(offset + 6 * HOUR_MS + 30 * MINUTE_MS);
    rig.wait_health("claude:main", "restored", |record| {
        record["state"] == "healthy"
    })
    .await;
    let resolved = rig.metrics().await;
    rig.log.check(
        sample(&resolved, &cause).is_none(),
        "the cause series ends with the mark",
    );
    rig.log.check(
        sample(
            &resolved,
            &series("account_refused_since_timestamp_seconds", "main", &[]),
        )
        .is_none(),
        "and so does the since series",
    );
    let at = sample(
        &resolved,
        &series(
            "account_refusal_resolved_timestamp_seconds",
            "main",
            &[("cause", "recheck")],
        ),
    );
    rig.log.check(
        at.is_some_and(|at| (at - (health_now_s() + 23400.0)).abs() < 120.0),
        format!("resolved by recheck, at the re-check's time ({at:?})"),
    );
    rig.log.check(
        last_recheck_samples(&resolved, "main").is_empty(),
        "no last re-check series once the refusal ended (restored is never a label here)",
    );
    for (outcome, count) in [("refused", 3.0), ("inconclusive", 2.0), ("restored", 1.0)] {
        rig.log.check(
            sample(
                &resolved,
                &series(
                    "account_refusal_rechecks_total",
                    "main",
                    &[("outcome", outcome)],
                ),
            ) == Some(count),
            format!("{outcome} re-checks counted: {count}"),
        );
    }

    // No free-text label: the new series carry only these label names, and
    // nothing of the provider's message is exported.
    let new_series: Vec<&str> = resolved
        .lines()
        .filter(|line| {
            ["account_health_cause", "account_refus"]
                .iter()
                .any(|name| line.starts_with(&format!("ah_llm_proxy_{name}")))
        })
        .collect();
    rig.log.check(!new_series.is_empty(), "the new series are present");
    for line in new_series {
        let labels =
            line.split_once('{').and_then(|(_, rest)| rest.split_once('}')).map(|(l, _)| l);
        for pair in labels.into_iter().flat_map(|labels| labels.split(',')) {
            let name = pair.split('=').next().unwrap_or_default();
            rig.log.check(
                ["agent", "account", "cause", "outcome"].contains(&name),
                format!("label {name} of {line}"),
            );
        }
    }
    rig.log.check(
        !resolved.contains(ORGANIZATION_REFUSAL_MESSAGE) && !resolved.contains("not allowed"),
        "the provider's message is not exported",
    );
    let status = rig.status_of("main").await.expect("main in the status document");
    rig.log.check(
        status["rechecks"] == 6
            && status["last_recheck_outcome"] == "restored"
            && status["resolved_by"] == "recheck"
            && status["resolved_at_ms"].is_i64(),
        format!("the status document carries the same fields: {status}"),
    );
}

/// The fixture provider counts the inference calls: refused re-checks are
/// answered without serving, and exactly one served request is spent per
/// episode (the one that finds the access restored), of the minimal shape.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn org_refusal_recheck_spends_quota_only_when_restored() {
    let mut rig = Rig::new(
        "org_refusal_recheck_spends_quota_only_when_restored",
        &["main", "spare"],
        "",
    )
    .await;
    rig.refuse_the_default(403, "quota-1").await;

    for round in 1..=3_i64 {
        rig.clock_at(round * HOUR_MS + 5 * MINUTE_MS);
        rig.wait_health("claude:main", "refused re-check", |record| {
            record["rechecks"] == round
        })
        .await;
    }
    let probes = rig.probes();
    rig.log.check(
        probes.len() == 3 && probes.iter().all(|probe| probe.answered == 403),
        format!("three refused re-checks, none served: {probes:?}"),
    );

    rig.set("main", Mode::Serve);
    rig.clock_at(4 * HOUR_MS + 5 * MINUTE_MS);
    rig.wait_health("claude:main", "restored", |record| {
        record["state"] == "healthy"
    })
    .await;
    // Later intervals check nothing: the episode is over.
    rig.clock_at(30 * HOUR_MS);
    sleep(Duration::from_millis(900)).await;
    let probes = rig.probes();
    let served: Vec<&Call> = probes.iter().filter(|probe| probe.answered == 200).collect();
    rig.log.check(
        probes.len() == 4 && served.len() == 1,
        format!("exactly one served request for the episode: {probes:?}"),
    );
    let body: serde_json::Value = serde_json::from_str(&served[0].body).expect("probe body JSON");
    rig.log.check(
        body["max_tokens"] == 1
            && body["messages"].as_array().is_some_and(|m| m.len() == 1)
            && body["model"] == "claude-haiku-4-5",
        format!("the minimal request: one message, one output token, the cheapest model: {body}"),
    );
    rig.log.check(
        probes.iter().all(|probe| probe.account == "main"),
        "and only for the refused account",
    );
}
