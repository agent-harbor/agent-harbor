// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Proxy-side account selection, session affinity, runtime switching and
//! wait-out, and the repository LLM policy on the remote proxy
//! (`specs/Remote-LLM-Proxy-Account-Selection.md`, decisions Q33-Q38;
//! RLP-AREQ1 gap G1, RLP-AREQ6 gap G12).
//!
//! Every test runs the real `llm-api-proxy serve-remote` binary as a separate
//! process on a `127.0.0.1` port with its own state directory and a real
//! temporary `ah-credentials` registry of fake Claude API keys, and talks to
//! it over real TLS with base-URL requests (`/p/api.anthropic.com/...`).
//!
//! # Mocks
//!
//! - **Simulated provider.** A loopback HTTPS server stands in for
//!   `api.anthropic.com` (`--route`, trusted through `--upstream-ca-cert`). It
//!   records every request and answers per the test: `200`, or a `429` usage
//!   limit with a `Retry-After` for a chosen key. Justification: external
//!   determinism, and no metered call to a real provider; the `x-api-key` the
//!   simulator receives is what proves which account served a request.
//! - **Static device-token verifier** (`--device-tokens`), as in the other
//!   `serve-remote` tests.
//!
//! Every key, token and account here is a fake test value.

#[path = "support/remote_proxy.rs"]
mod support;

use std::collections::HashMap;
use std::sync::Mutex;

use support::*;

const REQUEST_BODY: &str = r#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#;
const PLACEHOLDER: &str = "ah-proxy-managed";

fn key_of(account: &str) -> String {
    format!("sk-ant-api03-fake-{account}-account-key")
}

/// The account whose fake key `key` is.
fn account_of(key: &str) -> String {
    key.trim_start_matches("sk-ant-api03-fake-")
        .trim_end_matches("-account-key")
        .to_string()
}

/// A bare proxy setup (no default account) with Claude accounts `names` and
/// `config_extra` after the default accounts.
async fn setup_with(
    work: &Path,
    provider: &ProviderSim,
    names: &[&str],
    config_extra: &str,
) -> ProxySetup {
    let mut setup = ProxySetup::bare(work).with_provider(provider);
    for name in names {
        setup
            .add_account(
                ah_credentials::AgentSoftware::Claude,
                name,
                serde_json::json!({ "ANTHROPIC_API_KEY": key_of(name) }),
            )
            .await;
    }
    setup.set_config_extra(config_extra);
    setup
}

/// A capture-session answer: its status and JSON body.
struct Opened {
    status: u16,
    json: serde_json::Value,
}

impl Opened {
    fn account(&self) -> String {
        self.json["account"].as_str().unwrap_or_default().to_string()
    }

    fn reason(&self) -> String {
        self.json["selection_reason"].as_str().unwrap_or_default().to_string()
    }

    fn auth(&self) -> String {
        basic(
            self.json["capture_session_id"].as_str().expect("capture_session_id"),
            VALID_TOKEN,
        )
    }

    fn id(&self) -> String {
        self.json["capture_session_id"]
            .as_str()
            .expect("capture_session_id")
            .to_string()
    }
}

async fn open(proxy: &ProxyProcess, ca_pem: &str, body: serde_json::Value) -> Opened {
    let response = open_capture_session(proxy.addr(), ca_pem, VALID_TOKEN, &body).await;
    Opened {
        status: response.status,
        json: serde_json::from_slice(&response.body).unwrap_or(serde_json::Value::Null),
    }
}

fn session(id: &str) -> serde_json::Value {
    serde_json::json!({ "ah_session_id": id, "agent": "claude" })
}

/// A base-URL request through `auth`'s capture session; the answer.
async fn call(proxy: &ProxyProcess, ca_pem: &str, auth: &str) -> HttpResponse {
    let request = format!(
        "POST /p/{PROVIDER_HOST}/v1/messages HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\ncontent-type: application/json\r\nProxy-Authorization: {auth}\r\nx-api-key: {PLACEHOLDER}\r\ncontent-length: {}\r\n\r\n{REQUEST_BODY}",
        REQUEST_BODY.len()
    );
    fetch(proxy.addr(), ca_pem, &request).await
}

/// The accounts whose keys the provider received, in order, drained now.
fn served_accounts(provider: &mut ProviderSim) -> Vec<String> {
    provider
        .drain()
        .iter()
        .map(|request| account_of(&request.header_values("x-api-key").concat()))
        .collect()
}

fn events_of(setup: &ProxySetup, capture_session_id: &str) -> String {
    std::fs::read_to_string(
        setup
            .state_dir
            .join("capture-sessions")
            .join(capture_session_id)
            .join("events.jsonl"),
    )
    .unwrap_or_default()
}

/// Spec § Which account a session gets, step 4 and the load fallback:
/// twelve unnamed sessions over three accounts with a cap of four are spread
/// four per account, and each session's requests carry its own account's
/// key; a thirteenth session is still served (load never refuses).
#[tokio::test]
async fn twelve_sessions_spread_over_three_accounts_within_the_cap() {
    let mut log = TestLog::new("twelve_sessions_spread_over_three_accounts_within_the_cap");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = setup_with(
        work.path(),
        &provider,
        &["alpha", "beta", "gamma"],
        "[credentials.selection]\nmax-concurrent-per-account = 4\n",
    )
    .await;
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    let mut per_account: HashMap<String, usize> = HashMap::new();
    let mut opened = Vec::new();
    for index in 0..12 {
        let answer = open(&proxy, &ca_pem, session(&format!("spread-{index}"))).await;
        log.line(format!(
            "session {index}: {} {} {}",
            answer.status,
            answer.account(),
            answer.reason()
        ));
        log.check(answer.status == 201, "the session is issued");
        log.check(
            answer.reason() == "policy",
            "an unnamed session is chosen by the scored selection",
        );
        *per_account.entry(answer.account()).or_default() += 1;
        opened.push(answer);
    }
    log.line(format!("spread: {per_account:?}"));
    log.check(
        per_account.len() == 3 && per_account.values().all(|count| *count == 4),
        "twelve sessions spread four per account under a cap of four",
    );

    // Each session's request carries its own account's key.
    for answer in opened.iter().step_by(5) {
        let response = call(&proxy, &ca_pem, &answer.auth()).await;
        log.check(response.status == 200, "the request is served");
        let served = served_accounts(&mut provider);
        log.check(
            served == vec![answer.account()],
            format!("the provider saw {served:?} for {}", answer.account()),
        );
    }

    // Every account is at the cap: the next session is still served.
    let thirteenth = open(&proxy, &ca_pem, session("spread-12")).await;
    log.check(
        thirteenth.status == 201 && thirteenth.reason() == "load_fallback",
        format!(
            "a session beyond every cap takes the load fallback: {} {}",
            thirteenth.status, thirteenth.json
        ),
    );
    let output = proxy.output();
    for name in ["alpha", "beta", "gamma"] {
        log.check(
            !output.contains(&key_of(name)),
            "no account key in the proxy's output",
        );
    }
}

/// Spec § Which account a session gets, step 4, under concurrency: twelve
/// unnamed sessions opened **at once** over three accounts with a cap of four
/// are still spread four per account. Each opening's selection reads the live
/// load, so the proxy must count a session chosen by a concurrent opening
/// before it ranks the next one; otherwise every opening sees the same empty
/// load and they pile onto one account.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_openings_stay_within_the_cap() {
    let mut log = TestLog::new("concurrent_openings_stay_within_the_cap");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start(work.path()).await;
    let setup = setup_with(
        work.path(),
        &provider,
        &["alpha", "beta", "gamma"],
        "[credentials.selection]\nmax-concurrent-per-account = 4\n",
    )
    .await;
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    let answers = futures::future::join_all(
        (0..12).map(|index| open(&proxy, &ca_pem, session(&format!("burst-{index}")))),
    )
    .await;
    let mut per_account: HashMap<String, usize> = HashMap::new();
    for answer in &answers {
        log.check(
            answer.status == 201,
            format!("the session is issued: {}", answer.json),
        );
        *per_account.entry(answer.account()).or_default() += 1;
    }
    log.line(format!("concurrent spread: {per_account:?}"));
    log.check(
        per_account.len() == 3 && per_account.values().all(|count| *count == 4),
        format!("twelve concurrent sessions spread four per account: {per_account:?}"),
    );
}

/// Spec § Affinity (decision Q34, RAR-AREQ6): a session keeps its account
/// across requests and a proxy restart; a new capture session of the same AH
/// session (a relay reopening one, crash restore, `switch-os`) lands on the
/// same account although selection would choose another; a fork's
/// `associated_account` hint is honoured even at the cap; without either the
/// scored selection decides.
#[tokio::test]
async fn a_session_keeps_its_account_across_requests_restart_and_continuations() {
    let mut log =
        TestLog::new("a_session_keeps_its_account_across_requests_restart_and_continuations");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = setup_with(work.path(), &provider, &["alpha", "beta", "gamma"], "").await;
    let proxy = setup.start(&mut log, "first").await;
    let ca_pem = setup.ca_pem();

    let first = open(&proxy, &ca_pem, session("keep-1")).await;
    log.check(first.status == 201, "the session is issued");
    let bound = first.account();
    for _ in 0..3 {
        log.check(
            call(&proxy, &ca_pem, &first.auth()).await.status == 200,
            "served",
        );
    }
    log.check(
        served_accounts(&mut provider) == vec![bound.clone(); 3],
        "every request of the session carries its account",
    );

    // A restart: the capture session is reloaded on the same account.
    drop(proxy);
    let proxy = setup.start(&mut log, "second").await;
    log.check(
        call(&proxy, &ca_pem, &first.auth()).await.status == 200,
        "served after the restart",
    );
    log.check(
        served_accounts(&mut provider) == vec![bound.clone()],
        "the restarted proxy presents the same account",
    );

    // A new capture session of the same AH session: the affinity record wins
    // over selection, which would avoid the loaded account.
    let reopened = open(&proxy, &ca_pem, session("keep-1")).await;
    log.check(
        reopened.account() == bound && reopened.reason() == "session_affinity",
        format!(
            "the AH session's next capture session keeps {bound}: {}",
            reopened.json
        ),
    );
    // Vacuity guard: an unrelated session avoids the loaded account.
    let other = open(&proxy, &ca_pem, session("keep-other")).await;
    log.check(
        other.account() != bound && other.reason() == "policy",
        format!("an unrelated session is chosen by load: {}", other.json),
    );

    // A fork (a new AH session id) inherits the parent's account through the
    // device's hint, even though that account is at the cap of two now.
    let fork = open(
        &proxy,
        &ca_pem,
        serde_json::json!({
            "ah_session_id": "keep-1-fork", "agent": "claude", "associated_account": bound
        }),
    )
    .await;
    log.check(
        fork.account() == bound && fork.reason() == "associated_account",
        format!("the fork keeps the parent's account: {}", fork.json),
    );
    log.check(
        call(&proxy, &ca_pem, &fork.auth()).await.status == 200
            && served_accounts(&mut provider) == vec![bound.clone()],
        "the fork's request carries the parent's account",
    );
    // A hint naming an account the proxy does not have is ignored.
    let stale = open(
        &proxy,
        &ca_pem,
        serde_json::json!({
            "ah_session_id": "keep-stale", "agent": "claude", "associated_account": "removed"
        }),
    )
    .await;
    log.check(
        stale.status == 201 && stale.reason() == "policy",
        format!(
            "an unavailable hint falls back to selection: {}",
            stale.json
        ),
    );
    log.check(
        events_of(&setup, &first.id()).contains("\"account_selected\""),
        "the selection is logged against the capture session",
    );
}

/// The portable policy of one governed repository.
fn policy(providers: Option<&[&str]>, accounts: &[&str], preferred: &[&str]) -> serde_json::Value {
    let mut repository = serde_json::json!({ "id": "governed-repo", "account_sets": [accounts] });
    if let Some(providers) = providers {
        repository["allowed_providers"] = serde_json::json!(providers);
    }
    serde_json::json!({ "repositories": [repository], "preferred_accounts": preferred })
}

fn governed(id: &str, policy: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "ah_session_id": id, "agent": "claude", "llm_policy": policy })
}

/// Spec § Which account a session gets, step 1: a named account wins over
/// load (it is chosen even at the cap), but not outside the session's
/// policy, which is refused with the policy error.
#[tokio::test]
async fn a_named_account_wins_but_not_outside_the_policy() {
    let mut log = TestLog::new("a_named_account_wins_but_not_outside_the_policy");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = setup_with(work.path(), &provider, &["alpha", "beta", "gamma"], "").await;
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    for index in 0..3 {
        let named = open(
            &proxy,
            &ca_pem,
            serde_json::json!({
                "ah_session_id": format!("named-{index}"), "agent": "claude", "account": "beta"
            }),
        )
        .await;
        log.check(
            named.account() == "beta" && named.reason() == "named",
            format!("the named account wins, even past the cap: {}", named.json),
        );
        if index == 2 {
            log.check(
                call(&proxy, &ca_pem, &named.auth()).await.status == 200
                    && served_accounts(&mut provider) == vec!["beta".to_string()],
                "the named session presents beta",
            );
        }
    }

    let outside = open(
        &proxy,
        &ca_pem,
        serde_json::json!({
            "ah_session_id": "named-outside", "agent": "claude", "account": "beta",
            "llm_policy": policy(None, &["alpha", "gamma"], &[])
        }),
    )
    .await;
    log.line(format!("outside: {} {}", outside.status, outside.json));
    log.check(
        outside.status == 403 && outside.json["error"] == "disjoint-repository-llm-policy",
        "a named account outside the policy is refused with the policy error",
    );
    let inside = open(
        &proxy,
        &ca_pem,
        serde_json::json!({
            "ah_session_id": "named-inside", "agent": "claude", "account": "gamma",
            "llm_policy": policy(None, &["alpha", "gamma"], &[])
        }),
    )
    .await;
    log.check(
        inside.account() == "gamma" && inside.reason() == "named",
        "a named account inside the policy is served",
    );
}

/// Spec § The portable policy (RLP-AREQ6, decisions Q35-Q36): a governed
/// session gets only permitted accounts, preferred first, never another one
/// however idle; a policy that admits only some proxy accounts confines the
/// session to them; a policy that admits none is refused with the policy
/// error before any upstream connection, and a provider restriction excludes
/// the agent's provider altogether.
#[tokio::test]
async fn a_governed_session_gets_only_permitted_accounts() {
    let mut log = TestLog::new("a_governed_session_gets_only_permitted_accounts");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = setup_with(
        work.path(),
        &provider,
        &["personal", "corp-1", "corp-2"],
        "",
    )
    .await;
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    let corporate = policy(Some(&["anthropic"]), &["corp-1", "corp-2"], &["corp-2"]);
    let first = open(&proxy, &ca_pem, governed("gov-0", corporate.clone())).await;
    log.check(
        first.account() == "corp-2",
        format!("the preferred account comes first: {}", first.json),
    );
    let mut seen = vec![first.account()];
    for index in 1..6 {
        let answer = open(
            &proxy,
            &ca_pem,
            governed(&format!("gov-{index}"), corporate.clone()),
        )
        .await;
        log.line(format!(
            "gov-{index}: {} {}",
            answer.account(),
            answer.reason()
        ));
        seen.push(answer.account());
    }
    log.check(
        seen.iter().all(|account| account == "corp-1" || account == "corp-2"),
        format!("every governed session got a permitted account: {seen:?}"),
    );
    log.check(
        seen.iter().filter(|account| *account == "corp-1").count() >= 2,
        "the policy's accounts share the load",
    );
    log.check(
        call(&proxy, &ca_pem, &first.auth()).await.status == 200
            && served_accounts(&mut provider) == vec!["corp-2".to_string()],
        "the governed session's request carries the permitted account",
    );

    // A policy that admits only some of the proxy's accounts (and names one
    // the proxy does not have).
    let narrow = policy(None, &["corp-1", "not-on-this-proxy"], &[]);
    for index in 0..3 {
        let answer = open(
            &proxy,
            &ca_pem,
            governed(&format!("narrow-{index}"), narrow.clone()),
        )
        .await;
        log.check(
            answer.account() == "corp-1",
            format!("only the admitted account is used: {}", answer.json),
        );
    }

    // Vacuity guard: without the policy the idle `personal` account is used.
    let free = open(&proxy, &ca_pem, session("ungoverned")).await;
    log.check(
        free.account() == "personal",
        format!(
            "an ungoverned session takes the idle account: {}",
            free.json
        ),
    );

    // No permitted account: the policy error, and nothing reaches upstream.
    let accepted = provider.accepted();
    for (label, refused) in [
        ("accounts", policy(None, &["company-z"], &[])),
        ("providers", policy(Some(&["openai"]), &["corp-1"], &[])),
    ] {
        let answer = open(
            &proxy,
            &ca_pem,
            governed(&format!("refused-{label}"), refused),
        )
        .await;
        log.line(format!(
            "refused {label}: {} {}",
            answer.status, answer.json
        ));
        log.check(
            answer.status == 403 && answer.json["error"] == "disjoint-repository-llm-policy",
            format!(
                "a policy admitting no proxy account ({label}) is refused with the policy error"
            ),
        );
        log.check(
            answer.json["message"]
                .as_str()
                .is_some_and(|message| message.contains("governed-repo")),
            "the refusal names the governed repository",
        );
    }
    sleep(Duration::from_millis(200)).await;
    log.check(
        provider.accepted() == accepted,
        "the refused sessions opened no upstream connection",
    );
}

/// The simulated provider's answers per account key: how many `429`s to
/// give, and with which `Retry-After`.
#[derive(Default)]
struct LimitScript {
    limits: HashMap<String, (usize, u64)>,
}

fn limited_provider_responder(script: Arc<Mutex<LimitScript>>) -> Responder {
    Arc::new(move |request: &ObservedRequest| {
        let key = request.header_values("x-api-key").concat();
        let mut script = script.lock().expect("script");
        match script.limits.get_mut(&key) {
            Some((remaining, retry_after)) if *remaining > 0 => {
                *remaining -= 1;
                SimResponse {
                    status: 429,
                    headers: vec![
                        ("content-type".into(), "application/json".into()),
                        ("retry-after".into(), retry_after.to_string()),
                    ],
                    body: r#"{"type":"error","error":{"type":"rate_limit_error","message":"usage limit reached"}}"#
                        .into(),
                }
            }
            _ => SimResponse::ok(),
        }
    })
}

/// Spec § Runtime switching and wait-out (decision Q37, RAR-AREQ8, RAR5):
///
/// 1. a limit whose reset is near is held and the request replayed on the
///    same account: the agent sees one `200`, the provider saw the account
///    twice;
/// 2. a limit whose reset is far switches the session to the policy's other
///    account, never to the idle forbidden one; the session's later requests
///    and its AH session's next capture session use the new account;
/// 3. with no permitted alternate a far limit is waited out: the proxy cannot
///    park the device's session, so the `429` reaches the agent, and no other
///    account is tried;
/// 4. a named session is never switched: its far limit reaches the agent
///    although the policy permits another account.
#[tokio::test]
async fn a_limit_is_waited_out_or_switched_inside_the_policy() {
    let mut log = TestLog::new("a_limit_is_waited_out_or_switched_inside_the_policy");
    let work = tempfile::tempdir().expect("tempdir");
    let script = Arc::new(Mutex::new(LimitScript::default()));
    let mut provider =
        ProviderSim::start_with(work.path(), limited_provider_responder(script.clone())).await;
    let setup = setup_with(
        work.path(),
        &provider,
        &["personal", "corp-1", "corp-2"],
        "[credentials.switching]\nwait-out-session-limit-up-to = \"15m\"\n",
    )
    .await;
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let corporate = policy(None, &["corp-1", "corp-2"], &[]);
    let bound_to_corp_1 = |id: &str, policy: serde_json::Value| {
        serde_json::json!({
            "ah_session_id": id, "agent": "claude", "associated_account": "corp-1",
            "llm_policy": policy
        })
    };

    // ---- 1. near reset: hold and replay on the same account ----
    script.lock().expect("script").limits.insert(key_of("corp-1"), (1, 1));
    let held = open(
        &proxy,
        &ca_pem,
        bound_to_corp_1("limit-hold", corporate.clone()),
    )
    .await;
    log.check(held.account() == "corp-1", "the session is bound to corp-1");
    let started = std::time::Instant::now();
    let response = call(&proxy, &ca_pem, &held.auth()).await;
    let elapsed = started.elapsed();
    log.line(format!("hold: {} after {elapsed:?}", response.status));
    log.check(response.status == 200, "the agent sees the replayed answer");
    log.check(
        elapsed >= std::time::Duration::from_millis(900),
        "the request was held until the reset",
    );
    log.check(
        served_accounts(&mut provider) == vec!["corp-1".to_string(), "corp-1".to_string()],
        "the limited request was replayed on the same account",
    );
    let events = events_of(&setup, &held.id());
    log.line(format!("hold events: {events}"));
    log.check(
        events.contains("\"waiting_for_limit_reset\"")
            && events.contains("\"within_threshold\"")
            && events.contains("\"limit_wait_completed\""),
        "the wait-out is logged against the capture session",
    );

    // ---- 2. far reset: switch inside the policy ----
    script.lock().expect("script").limits.insert(key_of("corp-1"), (1, 7200));
    let switching = open(
        &proxy,
        &ca_pem,
        bound_to_corp_1("limit-switch", corporate.clone()),
    )
    .await;
    log.check(
        switching.account() == "corp-1" && switching.reason() == "associated_account",
        format!("bound to corp-1: {}", switching.json),
    );
    let response = call(&proxy, &ca_pem, &switching.auth()).await;
    log.check(
        response.status == 200,
        "the agent sees the alternate's answer",
    );
    let served = served_accounts(&mut provider);
    log.check(
        served == vec!["corp-1".to_string(), "corp-2".to_string()],
        format!("switched to the permitted alternate, never the idle forbidden one: {served:?}"),
    );
    log.check(
        call(&proxy, &ca_pem, &switching.auth()).await.status == 200
            && served_accounts(&mut provider) == vec!["corp-2".to_string()],
        "the session's next request stays on the new account",
    );
    let next = open(
        &proxy,
        &ca_pem,
        serde_json::json!({ "ah_session_id": "limit-switch", "agent": "claude", "llm_policy": corporate }),
    )
    .await;
    log.check(
        next.account() == "corp-2" && next.reason() == "session_affinity",
        format!(
            "the AH session's affinity followed the switch: {}",
            next.json
        ),
    );
    let events = events_of(&setup, &switching.id());
    log.check(
        events.contains("\"account_switched\"") && events.contains("\"from_account\":\"corp-1\""),
        "the switch is logged against the capture session",
    );
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(
            setup
                .state_dir
                .join("capture-sessions")
                .join(switching.id())
                .join("session.json"),
        )
        .expect("session.json"),
    )
    .expect("record");
    log.check(
        record["account"] == "corp-2" && record["account_source"] == "switched",
        "the switch is durable in the session record",
    );

    // ---- 3. no permitted alternate: wait it out, pass the 429 on ----
    script.lock().expect("script").limits.insert(key_of("corp-1"), (1, 7200));
    let only = open(
        &proxy,
        &ca_pem,
        bound_to_corp_1("limit-only", policy(None, &["corp-1"], &[])),
    )
    .await;
    log.check(
        only.account() == "corp-1",
        "bound to the only permitted account",
    );
    let response = call(&proxy, &ca_pem, &only.auth()).await;
    log.line(format!(
        "no alternate: {} {}",
        response.status,
        response.body_text()
    ));
    log.check(
        response.status == 429,
        "with no permitted alternate the limit reaches the agent",
    );
    log.check(
        served_accounts(&mut provider) == vec!["corp-1".to_string()],
        "no other account was tried",
    );
    log.check(
        events_of(&setup, &only.id()).contains("\"no_permitted_alternate\""),
        "the wait-out names its cause",
    );

    // ---- 4. a named session never switches, though corp-2 is permitted ----
    script.lock().expect("script").limits.insert(key_of("corp-1"), (1, 7200));
    let named = open(
        &proxy,
        &ca_pem,
        serde_json::json!({
            "ah_session_id": "limit-named", "agent": "claude", "account": "corp-1",
            "llm_policy": policy(None, &["corp-1", "corp-2"], &[])
        }),
    )
    .await;
    log.check(
        named.account() == "corp-1" && named.reason() == "named",
        format!("the named session is bound to corp-1: {}", named.json),
    );
    let response = call(&proxy, &ca_pem, &named.auth()).await;
    log.check(
        response.status == 429,
        "a named session's limit reaches the agent",
    );
    log.check(
        served_accounts(&mut provider) == vec!["corp-1".to_string()],
        "a named session is never switched to another account",
    );
}

/// Spec § Which account a session gets (decision Q33): without a policy the
/// scored selection decides; the proxy host's configured default is a
/// preference, not a pin — first while it has room, skipped at the cap — and
/// one account is `only_account`.
#[tokio::test]
async fn a_session_without_policy_uses_scored_selection() {
    let mut log = TestLog::new("a_session_without_policy_uses_scored_selection");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start(work.path()).await;
    let mut setup = setup_with(work.path(), &provider, &["alpha", "beta", "gamma"], "").await;
    setup.set_default_account("claude", "beta");
    setup
        .add_account(
            ah_credentials::AgentSoftware::Codex,
            "solo-codex",
            serde_json::json!({ "OPENAI_API_KEY": "sk-fake-solo-codex-key" }),
        )
        .await;
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    let mut accounts = Vec::new();
    for index in 0..3 {
        let answer = open(&proxy, &ca_pem, session(&format!("free-{index}"))).await;
        log.line(format!(
            "free-{index}: {} {}",
            answer.account(),
            answer.reason()
        ));
        accounts.push(answer.account());
    }
    log.check(
        accounts[0] == "beta" && accounts[1] == "beta",
        format!("the default is preferred while it has room: {accounts:?}"),
    );
    log.check(
        accounts[2] != "beta",
        "at the cap of two the default yields to another account",
    );
    let codex = open(
        &proxy,
        &ca_pem,
        serde_json::json!({ "ah_session_id": "solo", "agent": "codex" }),
    )
    .await;
    log.check(
        codex.account() == "solo-codex" && codex.reason() == "only_account",
        format!("one account is the only account: {}", codex.json),
    );
    let none = open(
        &proxy,
        &ca_pem,
        serde_json::json!({ "ah_session_id": "nothing", "agent": "grok" }),
    )
    .await;
    log.check(
        none.status == 502 && none.json["error"] == "remote_proxy_no_account",
        "an agent without accounts is still remote_proxy_no_account (Q31)",
    );
}
