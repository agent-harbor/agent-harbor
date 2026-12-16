// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Proxy-side account selection, session affinity, runtime switching and
//! wait-out, and the repository LLM policy on the remote proxy
//! (`specs/Remote-LLM-Proxy-Account-Selection.md`, decisions Q33-Q38, Q94,
//! Q95, Q114, Q116; RLP-AREQ1 gap G1, RLP-AREQ6 gap G12).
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
//!   limit with a `Retry-After` for a chosen key, or a fault compressed with
//!   a real encoder (`br`, `zstd`, `gzip`, `deflate`) when the request offers
//!   the coding, as Anthropic compresses its errors. Justification: external
//!   determinism, and no metered call to a real provider; the `x-api-key` the
//!   simulator receives is what proves which account served a request.
//! - **Static device-token verifier** (`--device-tokens`), as in the other
//!   `serve-remote` tests.
//! - The decision Q114 tests read the real admin surface (`/status`,
//!   `/metrics`) with a throwaway admin token listed by digest; nothing is
//!   mocked there.
//!
//! Every key, token and account here is a fake test value.

#[path = "support/content_encoding.rs"]
mod content_encoding;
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

/// [`session`] with the device's `associated_account` hint.
fn hinted_session(id: &str, hint: &str) -> serde_json::Value {
    serde_json::json!({ "ah_session_id": id, "agent": "claude", "associated_account": hint })
}

/// A base-URL request through `auth`'s capture session; the answer.
async fn call(proxy: &ProxyProcess, ca_pem: &str, auth: &str) -> HttpResponse {
    call_offering(proxy, ca_pem, auth, None).await
}

/// [`call`], with the agent's `Accept-Encoding` (Claude Code sends
/// `gzip, deflate, br, zstd`), which the proxy forwards upstream.
async fn call_offering(
    proxy: &ProxyProcess,
    ca_pem: &str,
    auth: &str,
    accept_encoding: Option<&str>,
) -> HttpResponse {
    let accept = accept_encoding
        .map(|value| format!("accept-encoding: {value}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "POST /p/{PROVIDER_HOST}/v1/messages HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\ncontent-type: application/json\r\nProxy-Authorization: {auth}\r\nx-api-key: {PLACEHOLDER}\r\n{accept}content-length: {}\r\n\r\n{REQUEST_BODY}",
        REQUEST_BODY.len()
    );
    fetch(proxy.addr(), ca_pem, &request).await
}

/// [`call`] as one request of the agent conversation `conversation`, named
/// the way Claude Code names it on every request (`X-Claude-Code-Session-Id`,
/// the id `--session-id`, `--resume` and `--fork-session` speak of).
async fn call_in_conversation(
    proxy: &ProxyProcess,
    ca_pem: &str,
    auth: &str,
    conversation: &str,
) -> HttpResponse {
    let request = format!(
        "POST /p/{PROVIDER_HOST}/v1/messages HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\ncontent-type: application/json\r\nProxy-Authorization: {auth}\r\nx-api-key: {PLACEHOLDER}\r\nx-claude-code-session-id: {conversation}\r\ncontent-length: {}\r\n\r\n{REQUEST_BODY}",
        REQUEST_BODY.len()
    );
    fetch(proxy.addr(), ca_pem, &request).await
}

/// A capture-session request of a new AH session `id` whose agent continues
/// the native conversation `conversation` (`--resume <id>`, with or without
/// `--fork-session`).
fn continuing(id: &str, conversation: &str) -> serde_json::Value {
    serde_json::json!({
        "ah_session_id": id, "agent": "claude", "continues_native_session": conversation
    })
}

/// The value of the response header `name` in a response `head`.
fn response_header(head: &str, name: &str) -> Option<String> {
    head.lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .find(|(header, _)| header.trim().eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim().to_string())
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

/// The accounts the session's request log (`requests.jsonl`) names, once it
/// holds at least `count` lines (the line is written after the answer is
/// passed on).
async fn logged_accounts(
    setup: &ProxySetup,
    log: &mut TestLog,
    capture_session_id: &str,
    count: usize,
) -> Vec<String> {
    let path = setup
        .state_dir
        .join("capture-sessions")
        .join(capture_session_id)
        .join("requests.jsonl");
    let deadline = std::time::Instant::now() + STEP_TIMEOUT;
    loop {
        let accounts: Vec<String> = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter_map(|line| line["account"].as_str().map(str::to_string))
            .collect();
        if accounts.len() >= count {
            return accounts;
        }
        if std::time::Instant::now() > deadline {
            log.fail(format!(
                "the request log of {capture_session_id} has {accounts:?}, expected {count} lines"
            ));
        }
        sleep(Duration::from_millis(50)).await;
    }
}

/// Spec § Which account a session gets, step 4 and the load fallback:
/// twelve unnamed sessions over three accounts with a cap of four are spread
/// four per account, and each session's requests carry its own account's
/// key; a thirteenth session is still served (load never refuses).
///
/// Amended for EWS8 step 2 (`OD-10`, the manager's decision of 2026-11-15):
/// no account has a 5-hour reading yet, so every gate is unavailable and the
/// shipped cap of 2 bounds the configured 4: the scored selection places two
/// per account. Amended for EWS9 (the fail-safe cap holds at every binding
/// path): the load fallback no longer binds above that cap, so the other two
/// per account are the interactive openings' reasoned `cap_override`, which
/// the library spreads by load.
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
    let mut by_policy: HashMap<String, usize> = HashMap::new();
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
        let expected = if index < 6 { "policy" } else { "cap_override" };
        log.check(
            answer.reason() == expected,
            format!(
                "session {index} is chosen by {expected}: two per account under the shipped \
                 cap while no 5-hour reading exists, then the interactive cap override"
            ),
        );
        *per_account.entry(answer.account()).or_default() += 1;
        if index < 6 {
            *by_policy.entry(answer.account()).or_default() += 1;
        }
        opened.push(answer);
    }
    log.line(format!("spread: {per_account:?}"));
    log.check(
        by_policy.len() == 3 && by_policy.values().all(|count| *count == 2),
        format!("the scored selection placed two per account: {by_policy:?}"),
    );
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

    // Every account is at the cap: an interactive session is still served,
    // above the cap by the reasoned override.
    let thirteenth = open(&proxy, &ca_pem, session("spread-12")).await;
    log.check(
        thirteenth.status == 201 && thirteenth.reason() == "cap_override",
        format!(
            "a session beyond every cap takes the cap override: {} {}",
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

    // A fork (a new AH session id) is a new session: the device's hint names
    // the parent's account, which is at its cap of two now (the shipped cap,
    // no 5-hour reading), so the hint is not honoured and the fork spills to
    // the scored selection (EWS9: the fail-safe cap holds at every binding
    // path). Below the cap the hint binds: `hinted` below.
    let fork = open(
        &proxy,
        &ca_pem,
        serde_json::json!({
            "ah_session_id": "keep-1-fork", "agent": "claude", "associated_account": bound
        }),
    )
    .await;
    log.check(
        fork.account() != bound && fork.reason() == "policy",
        format!("the fork's hint does not pass the cap: {}", fork.json),
    );
    log.check(
        call(&proxy, &ca_pem, &fork.auth()).await.status == 200
            && served_accounts(&mut provider) == vec![fork.account()],
        "the fork's request carries the fork's account",
    );
    let hinted = open(
        &proxy,
        &ca_pem,
        hinted_session("keep-1-hinted", &other.account()),
    )
    .await;
    log.check(
        hinted.account() == other.account() && hinted.reason() == "associated_account",
        format!("a hint to an account below its cap binds: {}", hinted.json),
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

/// Spec § Affinity, the native conversation record (RAR-AREQ6, issue
/// 2026-11-13 "a launch that resumes a native agent session gets a fresh
/// account"): a passthrough `--resume U` or `--resume U --fork-session` is a
/// new AH session, so neither the AH-session affinity record nor a device
/// hint names its account. The proxy saw conversation `U` on the account
/// that served it, and a capture session that says it continues `U` lands
/// there, even though load would choose another account. The same holds for
/// a fork of the fork (its own conversation id) and across a proxy restart;
/// an unknown conversation falls back to selection.
#[tokio::test]
async fn a_continued_native_conversation_keeps_the_account_that_served_it() {
    let mut log = TestLog::new("a_continued_native_conversation_keeps_the_account_that_served_it");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = setup_with(work.path(), &provider, &["alpha", "beta", "gamma"], "").await;
    let proxy = setup.start(&mut log, "first").await;
    let ca_pem = setup.ca_pem();
    const BASELINE: &str = "4f1c2d8e-0b7a-4c55-9a39-1f0e6d2b7c11";
    const FORK: &str = "8a2b6e40-5d1f-4e93-b0c7-3c9d4a1e2f58";

    // The baseline (`--session-id BASELINE`): its requests name the
    // conversation.
    let baseline = open(&proxy, &ca_pem, session("native-baseline")).await;
    log.check(baseline.status == 201, "the baseline is issued");
    let bound = baseline.account();
    for _ in 0..2 {
        log.check(
            call_in_conversation(&proxy, &ca_pem, &baseline.auth(), BASELINE).await.status == 200,
            "the baseline is served",
        );
    }
    log.check(
        served_accounts(&mut provider) == vec![bound.clone(); 2],
        "the baseline's requests carry its account",
    );

    // Vacuity guard: a new session that continues nothing avoids the
    // baseline's (loaded) account.
    let other = open(&proxy, &ca_pem, session("native-unrelated")).await;
    log.check(
        other.status == 201 && other.account() != bound && other.reason() == "policy",
        format!("an unrelated session is chosen by load: {}", other.json),
    );

    // A feed (`--resume BASELINE`): a new AH session on the baseline's
    // account, reported as such.
    let feed = open(&proxy, &ca_pem, continuing("native-feed", BASELINE)).await;
    log.check(
        feed.status == 201 && feed.account() == bound && feed.reason() == "native_session_affinity",
        format!("the resumed conversation keeps {bound}: {}", feed.json),
    );
    log.check(
        call_in_conversation(&proxy, &ca_pem, &feed.auth(), BASELINE).await.status == 200
            && served_accounts(&mut provider) == vec![bound.clone()],
        "the feed's request carries the baseline's account",
    );

    // A fork (`--resume BASELINE --fork-session`) is a new session too, and
    // the baseline's account now holds two (the baseline and the feed), the
    // shipped cap while no 5-hour reading exists: the conversation record
    // does not pass the cap (EWS9: the fail-safe cap holds at every binding
    // path), so the fork spills to the scored selection. Its own requests
    // name the fork's new conversation id, recorded on the account that
    // served them.
    let fork = open(&proxy, &ca_pem, continuing("native-fork", BASELINE)).await;
    log.check(
        fork.account() != bound && fork.reason() == "policy",
        format!(
            "the conversation record does not pass the cap: {}",
            fork.json
        ),
    );
    let fork_account = fork.account();
    log.check(
        call_in_conversation(&proxy, &ca_pem, &fork.auth(), FORK).await.status == 200
            && served_accounts(&mut provider) == vec![fork_account.clone()],
        "the fork's request carries the fork's account",
    );

    // The record is durable: after a restart, a fork of the fork and a
    // canonical-case variant of the baseline's id still land there.
    drop(proxy);
    let proxy = setup.start(&mut log, "second").await;
    let grandchild = open(&proxy, &ca_pem, continuing("native-fork-of-fork", FORK)).await;
    log.check(
        grandchild.account() == fork_account && grandchild.reason() == "native_session_affinity",
        format!(
            "a fork of the fork keeps the account after a restart: {}",
            grandchild.json
        ),
    );
    let upper = open(
        &proxy,
        &ca_pem,
        continuing("native-feed-upper", &BASELINE.to_ascii_uppercase()),
    )
    .await;
    log.check(
        upper.account() == bound && upper.reason() == "native_session_affinity",
        format!(
            "the id is matched in its canonical spelling: {}",
            upper.json
        ),
    );

    // A conversation the proxy never served is selected for as before.
    let unknown = open(
        &proxy,
        &ca_pem,
        continuing("native-unknown", "0e9d7c6b-5a49-4382-a170-ffeeddccbbaa"),
    )
    .await;
    log.check(
        unknown.status == 201 && unknown.reason() == "policy",
        format!(
            "an unknown conversation falls back to selection: {}",
            unknown.json
        ),
    );
    // A malformed id is refused like any invalid request field.
    let malformed = open(
        &proxy,
        &ca_pem,
        continuing("native-bad", "../not-a-session"),
    )
    .await;
    log.check(
        malformed.status == 400,
        format!("a malformed conversation id is refused: {}", malformed.json),
    );
}

/// The opening of a fork child: its own AH session id, the parent's in
/// `forked_from`, and the device row's inherited `associated_account`.
fn fork_of(id: &str, parent: &str, hint: &str) -> serde_json::Value {
    serde_json::json!({
        "ah_session_id": id, "agent": "claude", "associated_account": hint,
        "forked_from": parent
    })
}

/// ABG-M1 (spec § Which account a session gets, step 2; § Affinity): a fork
/// child follows its parent's *current* account. A parent bound to `alpha`
/// is switched to `beta` by a far usage limit; a fork of it, whose device
/// row still names `alpha` (the row does not follow proxy-side switches),
/// names the parent in `forked_from` and is bound to `beta` with reason
/// `session_affinity`, and is served there. Control: a fork of a parent that
/// never switched lands on that parent's `gamma`, by the same step. (The
/// control has its own account: with no limit data the gate is unavailable,
/// so a hint is honoured only below min(cap, 2) live sessions, and the
/// control's two sessions would otherwise fill `alpha`.)
#[tokio::test]
async fn a_fork_after_a_switch_starts_on_the_parents_current_account() {
    let mut log = TestLog::new("a_fork_after_a_switch_starts_on_the_parents_current_account");
    let work = tempfile::tempdir().expect("tempdir");
    let script = Arc::new(Mutex::new(LimitScript::default()));
    let mut provider =
        ProviderSim::start_with(work.path(), limited_provider_responder(script.clone())).await;
    // Each scenario binds at most two sessions to one account, so no hint
    // here meets its bound (min(cap, 2) while the gate has no limit data).
    let setup = setup_with(
        work.path(),
        &provider,
        &["alpha", "beta", "gamma"],
        "[credentials.selection]\nmax-concurrent-per-account = 10\n\
         [credentials.switching]\nwait-out-session-limit-up-to = \"15m\"\n",
    )
    .await;
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    // ---- control: the parent never switched ----
    let steady = open(&proxy, &ca_pem, hinted_session("fork-steady", "gamma")).await;
    log.check(
        steady.account() == "gamma",
        format!("the steady parent is bound to gamma: {}", steady.json),
    );
    let steady_child = open(
        &proxy,
        &ca_pem,
        fork_of("fork-steady-child", "fork-steady", "gamma"),
    )
    .await;
    log.check(
        steady_child.status == 201
            && steady_child.account() == "gamma"
            && steady_child.reason() == "session_affinity",
        format!(
            "a fork of a parent that never switched lands on gamma from the parent's record: {} {}",
            steady_child.status, steady_child.json
        ),
    );

    // ---- the parent is switched from alpha to beta ----
    let parent = open(&proxy, &ca_pem, hinted_session("fork-parent", "alpha")).await;
    log.check(
        parent.account() == "alpha",
        format!("the parent is bound to alpha: {}", parent.json),
    );
    script.lock().expect("script").limits.insert(key_of("alpha"), (1, 7200));
    log.check(
        call(&proxy, &ca_pem, &parent.auth()).await.status == 200
            && served_accounts(&mut provider) == vec!["alpha".to_string(), "beta".to_string()],
        "the parent's far limit on alpha switched it to beta",
    );

    let child = open(
        &proxy,
        &ca_pem,
        fork_of("fork-parent-child", "fork-parent", "alpha"),
    )
    .await;
    log.check(
        child.status == 201 && child.account() == "beta" && child.reason() == "session_affinity",
        format!(
            "the fork starts on the parent's current account beta, not the device hint's alpha: \
             {} {}",
            child.status, child.json
        ),
    );
    log.check(
        call(&proxy, &ca_pem, &child.auth()).await.status == 200
            && served_accounts(&mut provider) == vec!["beta".to_string()],
        "the fork is served on beta",
    );
}

/// ABG-M1 mixed rollout, the proxy's side: an opening that carries a field
/// this proxy does not know (what a proxy older than `forked_from` sees) is
/// refused `400 remote_proxy_invalid_capture_session_request` before anything
/// is issued: no capture session is created, so no binding counts against any
/// account's bound. Control: the same opening without the field is issued.
#[tokio::test]
async fn an_opening_with_an_unknown_field_is_refused_and_opens_nothing() {
    let mut log = TestLog::new("an_opening_with_an_unknown_field_is_refused_and_opens_nothing");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start(work.path()).await;
    let setup = setup_with(work.path(), &provider, &["alpha"], "").await;
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let sessions_dir = setup.state_dir.join("capture-sessions");
    let count = || std::fs::read_dir(&sessions_dir).map(|dir| dir.count()).unwrap_or(0);
    let before = count();

    let refused = open(
        &proxy,
        &ca_pem,
        serde_json::json!({
            "ah_session_id": "from-a-newer-device", "agent": "claude",
            "associated_account": "alpha", "a_field_from_the_future": "parent-1"
        }),
    )
    .await;
    log.check(
        refused.status == 400
            && refused.json["error"] == "remote_proxy_invalid_capture_session_request",
        format!(
            "an unknown field is refused as invalid: {} {}",
            refused.status, refused.json
        ),
    );
    log.check(
        count() == before,
        format!(
            "the refused opening created no capture session ({before} before, {} after)",
            count()
        ),
    );

    let issued = open(
        &proxy,
        &ca_pem,
        hinted_session("from-a-newer-device", "alpha"),
    )
    .await;
    log.check(
        issued.status == 201 && count() == before + 1,
        format!(
            "control: the same opening without the field is issued: {}",
            issued.json
        ),
    );
}

/// A base-URL Messages request of the conversation `conversation` whose
/// body is `body`.
async fn call_in_conversation_with(
    proxy: &ProxyProcess,
    ca_pem: &str,
    auth: &str,
    conversation: &str,
    body: &str,
) -> HttpResponse {
    let request = format!(
        "POST /p/{PROVIDER_HOST}/v1/messages HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\ncontent-type: application/json\r\nProxy-Authorization: {auth}\r\nx-api-key: {PLACEHOLDER}\r\nx-claude-code-session-id: {conversation}\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    fetch(proxy.addr(), ca_pem, &request).await
}

/// `specs/Active-Proxy.md` § "Journal-feed turns", cache warming: in fleet
/// mode a baseline's warm call is an upstream exchange of its capture
/// session like any other. It carries the session's account and one
/// content type, and the session's request log records it, while the feed
/// turn itself is answered.
#[tokio::test]
async fn a_fleet_warm_call_is_an_exchange_of_its_capture_session() {
    let mut log = TestLog::new("a_fleet_warm_call_is_an_exchange_of_its_capture_session");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = setup_with(work.path(), &provider, &["alpha"], "").await;
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let conversation = "1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d";
    let mut opening = feeding("warm-baseline", "baseline", conversation);
    opening["manager_feed"]["never_warm"] = serde_json::json!(false);
    let baseline = open(&proxy, &ca_pem, opening).await;
    log.check(baseline.status == 201, format!("issued: {}", baseline.json));
    // Eight fed entries and the new one: 17 blocks, over the 15-block budget
    // with nothing cached, so this feed turn is warmed first.
    let mut messages = Vec::new();
    for index in 0..8 {
        messages.push(serde_json::json!({"role": "user", "content": format!("entry {index}")}));
        messages.push(serde_json::json!({"role": "assistant", "content": "Noted."}));
    }
    messages.push(serde_json::json!({"role": "user", "content": "entry 8"}));
    let body =
        serde_json::json!({"model": "test-model", "max_tokens": 64000, "messages": messages})
            .to_string();
    let answer =
        call_in_conversation_with(&proxy, &ca_pem, &baseline.auth(), conversation, &body).await;
    log.check(
        answer.status == 200
            && response_header(&answer.head, "x-agent-harbor-synthesized").as_deref()
                == Some("manager-feed"),
        format!("the feed turn is answered: {}", answer.head),
    );
    let received = provider.drain();
    log.check(
        received.len() == 1,
        format!("one warm call upstream: {}", received.len()),
    );
    log.check(
        received[0].header_values("content-type").len() == 1,
        format!(
            "one content type: {:?}",
            received[0].header_values("content-type")
        ),
    );
    log.check(
        account_of(&received[0].header_values("x-api-key").concat()) == "alpha",
        "the warm call carries the session's account",
    );
    let requests_log = setup
        .state_dir
        .join("capture-sessions")
        .join(baseline.id())
        .join("requests.jsonl");
    let mut lines = 0;
    for _ in 0..50 {
        lines = std::fs::read_to_string(&requests_log).unwrap_or_default().lines().count();
        if lines > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    log.check(
        lines == 1,
        format!("the request log records the warm call: {lines} lines"),
    );
}

/// A capture-session request of AH session `id` that enables the Manager
/// feed stage for `role` of the baseline conversation `conversation`
/// (`specs/Active-Proxy.md` § "Journal-feed turns"). The `state_dir` is the
/// device's own path, which the fleet proxy ignores; `never_warm` keeps the
/// provider's request count about the answered turns alone.
fn feeding(id: &str, role: &str, conversation: &str) -> serde_json::Value {
    serde_json::json!({
        "ah_session_id": id, "agent": "claude",
        "manager_feed": {
            "role": role, "baseline_conversation": conversation,
            "state_dir": "/device/path/the/fleet/proxy/ignores", "never_warm": true
        }
    })
}

/// One HTTP/2 Messages request of the conversation `conversation`, inside an
/// open tunnel: its status and the `x-agent-harbor-synthesized` marker.
async fn h2_call_in_conversation(
    client: &mut h2::client::SendRequest<bytes::Bytes>,
    conversation: &str,
) -> (u16, Option<String>) {
    let request = http::Request::builder()
        .method("POST")
        .uri(format!("https://{PROVIDER_HOST}/v1/messages"))
        .header("content-type", "application/json")
        .header("x-api-key", PLACEHOLDER)
        .header("x-claude-code-session-id", conversation)
        .body(())
        .expect("h2 request");
    let ready = client.clone().ready().await.expect("h2 ready");
    *client = ready;
    let (response, mut send) = client.send_request(request, false).expect("send h2 request");
    send.send_data(bytes::Bytes::from_static(REQUEST_BODY.as_bytes()), true)
        .expect("send h2 body");
    let response = response.await.expect("h2 response");
    let status = response.status().as_u16();
    let marker = response
        .headers()
        .get("x-agent-harbor-synthesized")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let mut body = response.into_body();
    while let Some(chunk) = body.data().await {
        let chunk = chunk.expect("h2 body chunk");
        let _ = body.flow_control().release_capacity(chunk.len());
    }
    (status, marker)
}

/// Spec § Affinity (decision Q119) with the Manager proxy-fed baseline
/// (`specs/Active-Proxy.md` § "Journal-feed turns", "One account"): in fleet
/// mode the fleet proxy's interception answers a baseline's feed turns, so no
/// feed turn reaches the provider; the request observation that records the
/// conversation's account runs before the feed stage, so the baseline's
/// conversation is still recorded, and a fork that continues it lands on the
/// baseline's account. Over HTTP/1.1 (base-URL) and HTTP/2 (a `CONNECT`
/// tunnel). Fails if the stage answers before the observation.
async fn proxy_fed_baseline_scenario(transport: &str) {
    // The transport as an id fragment (`HTTP_1_1`, `HTTP_2`).
    let tag = transport.replace(['/', '.'], "_");
    let mut log = TestLog::new(&format!(
        "a_proxy_fed_baseline_records_its_conversation_{tag}"
    ));
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let setup = setup_with(work.path(), &provider, &["alpha", "beta", "gamma"], "").await;
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let conversation = "5d2e3f40-1a2b-4c3d-8e4f-5a6b7c8d9e01";
    {
        let baseline = open(
            &proxy,
            &ca_pem,
            feeding(&format!("baseline-{tag}"), "baseline", conversation),
        )
        .await;
        log.check(
            baseline.status == 201,
            format!("{transport}: the baseline is issued: {}", baseline.json),
        );
        let bound = baseline.account();
        if transport == "HTTP/1.1" {
            for _ in 0..2 {
                let answer =
                    call_in_conversation(&proxy, &ca_pem, &baseline.auth(), conversation).await;
                log.check(
                    answer.status == 200
                        && response_header(&answer.head, "x-agent-harbor-synthesized").as_deref()
                            == Some("manager-feed"),
                    format!("{transport}: the feed turn is answered: {}", answer.head),
                );
            }
        } else {
            let mut client = h2_tunnel(&proxy, &ca_pem, PROVIDER_HOST, &baseline.auth()).await;
            for _ in 0..2 {
                let (status, marker) = h2_call_in_conversation(&mut client, conversation).await;
                log.check(
                    status == 200 && marker.as_deref() == Some("manager-feed"),
                    format!("{transport}: the feed turn is answered: {status} {marker:?}"),
                );
            }
        }
        log.check(
            served_accounts(&mut provider).is_empty(),
            format!("{transport}: no feed turn reaches the provider"),
        );
        let ledger = std::fs::read_to_string(
            setup
                .state_dir
                .join("capture-sessions")
                .join(baseline.id())
                .join("synthesized-turns.jsonl"),
        )
        .unwrap_or_default();
        log.check(
            ledger.lines().count() == 2,
            format!("{transport}: the capture session's ledger records both turns"),
        );
        log.check(
            setup.state_dir.join("manager-feed").is_dir()
                && !Path::new("/device/path/the/fleet/proxy/ignores").exists(),
            format!("{transport}: the stage keeps its record in the fleet proxy's own state"),
        );

        // Vacuity guard: a new session that continues nothing avoids the
        // baseline's (loaded) account.
        let other = open(&proxy, &ca_pem, session(&format!("unrelated-{tag}"))).await;
        log.check(
            other.status == 201 && other.account() != bound && other.reason() == "policy",
            format!(
                "{transport}: an unrelated session is chosen by load: {}",
                other.json
            ),
        );

        // The fork (`--resume <baseline> --fork-session`, role fork).
        let mut fork_request = feeding(&format!("fork-{tag}"), "fork", conversation);
        fork_request["continues_native_session"] = serde_json::json!(conversation);
        let fork = open(&proxy, &ca_pem, fork_request).await;
        log.check(
            fork.status == 201
                && fork.account() == bound
                && fork.reason() == "native_session_affinity",
            format!(
                "{transport}: the fork lands on the baseline's account {bound}: {}",
                fork.json
            ),
        );
        // The fork's requests are forwarded, on that account.
        let answer = call_in_conversation(
            &proxy,
            &ca_pem,
            &fork.auth(),
            "7f4a5b62-3c4d-4e5f-a061-7c8d9e0f1a23",
        )
        .await;
        log.check(
            answer.status == 200
                && response_header(&answer.head, "x-agent-harbor-synthesized").is_none()
                && served_accounts(&mut provider) == vec![bound.clone()],
            format!("{transport}: the fork's turn is forwarded on {bound}"),
        );
    }

    // A malformed feed spec is refused like any invalid field.
    let malformed = open(
        &proxy,
        &ca_pem,
        feeding("feed-bad", "baseline", "not-a-conversation"),
    )
    .await;
    log.check(
        malformed.status == 400 && malformed.json.to_string().contains("manager_feed"),
        format!("a malformed manager_feed is refused: {}", malformed.json),
    );
}

#[tokio::test]
async fn a_proxy_fed_baseline_records_its_conversation_and_its_fork_follows_it_over_http1() {
    proxy_fed_baseline_scenario("HTTP/1.1").await;
}

#[tokio::test]
async fn a_proxy_fed_baseline_records_its_conversation_and_its_fork_follows_it_over_http2() {
    proxy_fed_baseline_scenario("HTTP/2").await;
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
        none.status == 403 && none.json["error"] == "remote_proxy_no_account",
        "an agent without accounts is still remote_proxy_no_account (Q31), a final 403 (Q111)",
    );
}

// ---------------------------------------------------------------------------
// Roll-over past every limited account (decision Q94, FC8)
// ---------------------------------------------------------------------------

/// The fake OpenAI API key of the Codex account `account`.
fn openai_key_of(account: &str) -> String {
    format!("sk-proj-fake-{account}-account-key")
}

/// The provider a limited account's usage limit is shaped like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LimitShape {
    /// Anthropic's unified subscription limit: `anthropic-ratelimit-unified-*`
    /// headers naming the rejected 5-hour window and its reset (Unix
    /// seconds), and a `Retry-After`
    /// (<https://docs.anthropic.com/en/api/rate-limits#response-headers>).
    Anthropic,
    /// OpenAI's structured usage limit: a `usage_limit_reached` body with
    /// `resets_in_seconds`.
    OpenAi,
}

/// The simulated provider's limited accounts: key -> (shape, seconds from
/// the answer to the reset). Every request presenting a listed key is
/// answered with the usage limit; every other one with `200`.
#[derive(Default)]
struct RollScript {
    limits: HashMap<String, (LimitShape, u64)>,
}

fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after the epoch")
        .as_secs()
}

/// The key a request presented: `x-api-key`, else the bearer token.
fn presented_key(request: &ObservedRequest) -> String {
    let api_key = request.header_values("x-api-key").concat();
    if !api_key.is_empty() {
        return api_key;
    }
    request
        .header_values("authorization")
        .concat()
        .trim_start_matches("Bearer ")
        .to_string()
}

fn roll_responder(script: Arc<Mutex<RollScript>>) -> Responder {
    Arc::new(move |request: &ObservedRequest| {
        let key = presented_key(request);
        let script = script.lock().expect("script");
        let Some((shape, reset_in)) = script.limits.get(&key).copied() else {
            return SimResponse::ok();
        };
        match shape {
            LimitShape::Anthropic => {
                let reset = (unix_now_secs() + reset_in).to_string();
                SimResponse {
                    status: 429,
                    headers: vec![
                        ("content-type".into(), "application/json".into()),
                        ("retry-after".into(), reset_in.to_string()),
                        ("anthropic-ratelimit-unified-status".into(), "rejected".into()),
                        ("anthropic-ratelimit-unified-reset".into(), reset.clone()),
                        (
                            "anthropic-ratelimit-unified-representative-claim".into(),
                            "five_hour".into(),
                        ),
                        ("anthropic-ratelimit-unified-5h-status".into(), "rejected".into()),
                        ("anthropic-ratelimit-unified-5h-reset".into(), reset),
                        ("anthropic-ratelimit-unified-5h-utilization".into(), "1.0".into()),
                    ],
                    body: r#"{"type":"error","error":{"type":"rate_limit_error","message":"usage limit reached"}}"#
                        .into(),
                }
            }
            LimitShape::OpenAi => SimResponse {
                status: 429,
                headers: vec![("content-type".into(), "application/json".into())],
                body: serde_json::json!({
                    "error": {
                        "type": "usage_limit_reached",
                        "message": "The usage limit has been reached",
                        "resets_in_seconds": reset_in,
                    }
                })
                .to_string()
                .into_bytes(),
            },
        }
    })
}

/// The account a key belongs to (either provider's fake key shape).
fn account_of_any(key: &str) -> String {
    if let Some(rest) = key.strip_prefix("sk-proj-fake-") {
        return rest.trim_end_matches("-account-key").to_string();
    }
    account_of(key)
}

/// The accounts the provider received requests for, in order, drained now.
fn served_any(provider: &mut ProviderSim) -> Vec<String> {
    provider
        .drain()
        .iter()
        .map(|request| account_of_any(&presented_key(request)))
        .collect()
}

/// How many requests each account received.
fn attempts(served: &[String]) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for account in served {
        *counts.entry(account.clone()).or_default() += 1;
    }
    counts
}

/// The header `name` of a response, as a number.
fn numeric_header(response: &HttpResponse, name: &str) -> Option<u64> {
    response
        .head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(present, _)| present.trim().eq_ignore_ascii_case(name))
        .and_then(|(_, value)| value.trim().parse().ok())
}

/// The `Retry-After` of a response, in seconds.
fn retry_after(response: &HttpResponse) -> Option<u64> {
    numeric_header(response, "retry-after")
}

/// A base-URL Chat Completions request through `auth`'s capture session.
async fn call_openai(proxy: &ProxyProcess, ca_pem: &str, auth: &str) -> HttpResponse {
    const BODY: &str = r#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#;
    let request = format!(
        "POST /p/api.openai.com/v1/chat/completions HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\ncontent-type: application/json\r\nProxy-Authorization: {auth}\r\nauthorization: Bearer {PLACEHOLDER}\r\ncontent-length: {}\r\n\r\n{BODY}",
        BODY.len()
    );
    fetch(proxy.addr(), ca_pem, &request).await
}

/// A session of `agent` under a policy permitting `accounts`, preferring
/// `preferred` in that order (so the limited accounts rank before the free
/// one, deterministically).
fn ranked_session(
    id: &str,
    agent: &str,
    accounts: &[&str],
    preferred: &[&str],
    hint: Option<&str>,
) -> serde_json::Value {
    let mut body = serde_json::json!({
        "ah_session_id": id, "agent": agent, "llm_policy": policy(None, accounts, preferred)
    });
    if let Some(hint) = hint {
        body["associated_account"] = serde_json::json!(hint);
    }
    body
}

/// Decision Q94 (FC8): six Claude accounts that each answer a usage limit
/// rank before the one free account. The request rolls over all of them —
/// more than the four replays the proxy once stopped at — and is served by
/// the free account; each account receives exactly one upstream attempt.
/// The session's next request, and a new session, go to the free account
/// with no attempt on a limited one (FC10's observable: with N accounts of
/// which N-1 are limited, the request reaches the free one regardless of N).
#[tokio::test]
async fn a_request_rolls_over_past_more_than_four_limited_accounts() {
    let mut log = TestLog::new("a_request_rolls_over_past_more_than_four_limited_accounts");
    let work = tempfile::tempdir().expect("tempdir");
    let script = Arc::new(Mutex::new(RollScript::default()));
    let mut provider = ProviderSim::start_with(work.path(), roll_responder(script.clone())).await;
    let limited = ["lim-1", "lim-2", "lim-3", "lim-4", "lim-5", "lim-6"];
    let mut all: Vec<&str> = limited.to_vec();
    all.push("zz-free");
    let setup = setup_with(work.path(), &provider, &all, "").await;
    for (index, name) in limited.iter().enumerate() {
        script.lock().expect("script").limits.insert(
            key_of(name),
            (LimitShape::Anthropic, 7_200 + index as u64 * 60),
        );
    }
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    let opened = open(
        &proxy,
        &ca_pem,
        ranked_session("roll-1", "claude", &all, &limited, None),
    )
    .await;
    log.check(
        opened.status == 201 && opened.account() == "lim-1",
        format!(
            "the session is bound to the first preferred account: {}",
            opened.json
        ),
    );
    let response = call(&proxy, &ca_pem, &opened.auth()).await;
    let served = served_any(&mut provider);
    log.line(format!("roll-over: {} via {served:?}", response.status));
    log.check(
        response.status == 200,
        format!(
            "the free account serves the request: {} {}",
            response.status,
            response.body_text()
        ),
    );
    log.check(
        served.last().map(String::as_str) == Some("zz-free") && served.len() == all.len(),
        format!("every limited account was tried before the free one: {served:?}"),
    );
    log.check(
        attempts(&served).values().all(|count| *count == 1),
        format!("each account received at most one attempt: {served:?}"),
    );
    let events = events_of(&setup, &opened.id());
    log.check(
        events.matches("\"account_switched\"").count() == limited.len(),
        "each roll-over step is logged as a switch",
    );

    // The session stays on the free account; a new session skips the
    // limited ones without an upstream request.
    log.check(
        call(&proxy, &ca_pem, &opened.auth()).await.status == 200
            && served_any(&mut provider) == vec!["zz-free".to_string()],
        "the session's next request goes straight to the free account",
    );
    let fresh = open(
        &proxy,
        &ca_pem,
        ranked_session("roll-2", "claude", &all, &limited, None),
    )
    .await;
    log.check(
        fresh.account() == "zz-free",
        format!("a new session is bound to the free account: {}", fresh.json),
    );
    log.check(
        call(&proxy, &ca_pem, &fresh.auth()).await.status == 200
            && served_any(&mut provider) == vec!["zz-free".to_string()],
        "a new session's request costs no limited account an attempt",
    );
}

/// Decision Q94 (FC8): accounts the limit book already holds as limited are
/// skipped without an upstream request, and do not use up the roll-over:
/// three accounts limited by an earlier request plus five that answer a
/// usage limit for the first time still leave the request to the free one.
#[tokio::test]
async fn known_limited_accounts_are_skipped_and_new_limits_roll_over() {
    let mut log = TestLog::new("known_limited_accounts_are_skipped_and_new_limits_roll_over");
    let work = tempfile::tempdir().expect("tempdir");
    let script = Arc::new(Mutex::new(RollScript::default()));
    let mut provider = ProviderSim::start_with(work.path(), roll_responder(script.clone())).await;
    let known = ["known-1", "known-2", "known-3"];
    let fresh = ["new-1", "new-2", "new-3", "new-4", "new-5"];
    let mut all: Vec<&str> = known.iter().chain(fresh.iter()).copied().collect();
    all.push("zz-free");
    let setup = setup_with(work.path(), &provider, &all, "").await;
    for name in known {
        script
            .lock()
            .expect("script")
            .limits
            .insert(key_of(name), (LimitShape::Anthropic, 7_200));
    }
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    // An earlier request meets the limits of the three known accounts.
    let mut first_accounts: Vec<&str> = known.to_vec();
    first_accounts.push("zz-free");
    let earlier = open(
        &proxy,
        &ca_pem,
        ranked_session("mixed-earlier", "claude", &first_accounts, &known, None),
    )
    .await;
    log.check(
        call(&proxy, &ca_pem, &earlier.auth()).await.status == 200,
        "the earlier request is served",
    );
    let served = served_any(&mut provider);
    log.check(
        served == vec!["known-1", "known-2", "known-3", "zz-free"],
        format!("the earlier request marked the known accounts limited: {served:?}"),
    );

    // Five more accounts now answer a usage limit for the first time.
    for name in fresh {
        script
            .lock()
            .expect("script")
            .limits
            .insert(key_of(name), (LimitShape::Anthropic, 7_200));
    }
    let mut preferred: Vec<&str> = known.to_vec();
    preferred.extend(fresh);
    let session = open(
        &proxy,
        &ca_pem,
        ranked_session("mixed", "claude", &all, &preferred, None),
    )
    .await;
    log.check(
        session.account() == "new-1",
        format!(
            "selection skips the known limited accounts: {}",
            session.json
        ),
    );
    let response = call(&proxy, &ca_pem, &session.auth()).await;
    let served = served_any(&mut provider);
    log.line(format!("mixed: {} via {served:?}", response.status));
    log.check(
        response.status == 200,
        format!("the free account serves the request: {}", response.status),
    );
    log.check(
        served == vec!["new-1", "new-2", "new-3", "new-4", "new-5", "zz-free"],
        format!("the known limited accounts got no attempt, each new one one: {served:?}"),
    );
}

/// Decision Q94 (FC8): when every account is limited, each receives one
/// attempt and exactly one `429` reaches the agent, whose `Retry-After` is
/// the earliest reset among them (the soonest a retry can be served), not
/// the reset of the account that answered last.
#[tokio::test]
async fn every_account_limited_passes_one_429_with_the_earliest_reset() {
    let mut log = TestLog::new("every_account_limited_passes_one_429_with_the_earliest_reset");
    let work = tempfile::tempdir().expect("tempdir");
    let script = Arc::new(Mutex::new(RollScript::default()));
    let mut provider = ProviderSim::start_with(work.path(), roll_responder(script.clone())).await;
    let names = ["all-1", "all-2", "all-3", "all-4", "all-5", "all-6"];
    let setup = setup_with(work.path(), &provider, &names, "").await;
    // The first account tried resets soonest; the last one latest.
    for (index, name) in names.iter().enumerate() {
        script.lock().expect("script").limits.insert(
            key_of(name),
            (LimitShape::Anthropic, 3_600 * (index as u64 + 2)),
        );
    }
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    let session = open(
        &proxy,
        &ca_pem,
        ranked_session("all", "claude", &names, &names, None),
    )
    .await;
    let asked_at = unix_now_secs();
    let response = call(&proxy, &ca_pem, &session.auth()).await;
    let served = served_any(&mut provider);
    let retry = retry_after(&response);
    log.line(format!(
        "all limited: {} retry-after {retry:?} via {served:?}",
        response.status
    ));
    log.check(response.status == 429, "the limit reaches the agent");
    log.check(
        served.len() == names.len() && attempts(&served).values().all(|count| *count == 1),
        format!("every account received exactly one attempt: {served:?}"),
    );
    log.check(
        retry.is_some_and(|secs| (7_200 - 60..=7_200 + 5).contains(&secs)),
        format!("the Retry-After names the earliest reset (about 7200 s): {retry:?}"),
    );
    // Claude Code shows this reset on a usage limit: it must agree.
    let unified = numeric_header(&response, "anthropic-ratelimit-unified-reset");
    log.check(
        unified.is_some_and(|reset| (asked_at + 7_200..=asked_at + 7_200 + 5).contains(&reset)),
        format!(
            "anthropic-ratelimit-unified-reset names the earliest reset (about {}): {unified:?}",
            asked_at + 7_200
        ),
    );
}

/// Decision Q94 for another provider: Codex accounts with OpenAI API keys
/// whose usage limits arrive as OpenAI's structured `429` body roll over the
/// same way — past five limited accounts to the free one, one attempt each —
/// and with every account limited the agent gets one `429` naming the
/// earliest reset.
#[tokio::test]
async fn openai_limits_roll_over_the_same_way() {
    let mut log = TestLog::new("openai_limits_roll_over_the_same_way");
    let work = tempfile::tempdir().expect("tempdir");
    let script = Arc::new(Mutex::new(RollScript::default()));
    let mut provider = ProviderSim::start_with(work.path(), roll_responder(script.clone())).await;
    let limited = ["oa-1", "oa-2", "oa-3", "oa-4", "oa-5"];
    let mut all: Vec<&str> = limited.to_vec();
    all.push("oa-zz-free");
    let mut setup = ProxySetup::bare(work.path()).with_provider(&provider);
    setup.extra_args.extend([
        "--route".to_string(),
        provider.route_arg_for("api.openai.com"),
    ]);
    for name in &all {
        setup
            .add_account(
                ah_credentials::AgentSoftware::Codex,
                name,
                serde_json::json!({ "OPENAI_API_KEY": openai_key_of(name) }),
            )
            .await;
    }
    for (index, name) in limited.iter().enumerate() {
        script.lock().expect("script").limits.insert(
            openai_key_of(name),
            (LimitShape::OpenAi, 7_200 + index as u64 * 600),
        );
    }
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    let session = open(
        &proxy,
        &ca_pem,
        ranked_session("oa-roll", "codex", &all, &limited, None),
    )
    .await;
    log.check(
        session.account() == "oa-1",
        format!("bound to the first preferred account: {}", session.json),
    );
    let response = call_openai(&proxy, &ca_pem, &session.auth()).await;
    let served = served_any(&mut provider);
    log.line(format!(
        "openai roll-over: {} via {served:?}",
        response.status
    ));
    log.check(
        response.status == 200,
        format!(
            "the free account serves the request: {} {}",
            response.status,
            response.body_text()
        ),
    );
    log.check(
        served == vec!["oa-1", "oa-2", "oa-3", "oa-4", "oa-5", "oa-zz-free"],
        format!("each limited account tried once, then the free one: {served:?}"),
    );

    // Now the free account is limited too, and resets latest of all: the
    // earliest reset is oa-1's (about 7200 s), not the last answer's.
    script
        .lock()
        .expect("script")
        .limits
        .insert(openai_key_of("oa-zz-free"), (LimitShape::OpenAi, 9_000));
    let response = call_openai(&proxy, &ca_pem, &session.auth()).await;
    let served = served_any(&mut provider);
    let retry = retry_after(&response);
    log.line(format!(
        "openai all limited: {} retry-after {retry:?} via {served:?}",
        response.status
    ));
    log.check(response.status == 429, "the limit reaches the agent");
    log.check(
        served == vec!["oa-zz-free"],
        format!("the other accounts are known limited and cost no attempt: {served:?}"),
    );
    log.check(
        retry.is_some_and(|secs| (7_200 - 60..=7_200 + 5).contains(&secs)),
        format!("the Retry-After names the earliest reset (about 7200 s): {retry:?}"),
    );
    // Codex shows the body's reset: it must agree too.
    let resets_in = serde_json::from_str::<serde_json::Value>(&response.body_text())
        .ok()
        .and_then(|body| body["error"]["resets_in_seconds"].as_u64());
    log.check(
        resets_in.is_some_and(|secs| (7_200 - 60..=7_200 + 5).contains(&secs)),
        format!("the body's resets_in_seconds names the earliest reset: {resets_in:?}"),
    );
}

/// Decision Q94 under concurrency: three sessions' requests roll over the
/// same six limited accounts at once; each is served by the free account and
/// no account receives more than one attempt per request. Afterwards the
/// marks keep every request off the limited accounts: the sessions' next
/// requests are sent straight to the free account, and a session whose hint
/// names a limited account is bound to the free one (decision Q98).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_requests_do_not_hammer_limited_accounts() {
    let mut log = TestLog::new("concurrent_requests_do_not_hammer_limited_accounts");
    let work = tempfile::tempdir().expect("tempdir");
    let script = Arc::new(Mutex::new(RollScript::default()));
    let mut provider = ProviderSim::start_with(work.path(), roll_responder(script.clone())).await;
    let limited = ["con-1", "con-2", "con-3", "con-4", "con-5", "con-6"];
    let mut all: Vec<&str> = limited.to_vec();
    all.push("zz-free");
    let setup = setup_with(
        work.path(),
        &provider,
        &all,
        "[credentials.selection]\nmax-concurrent-per-account = 8\n",
    )
    .await;
    for name in limited {
        script
            .lock()
            .expect("script")
            .limits
            .insert(key_of(name), (LimitShape::Anthropic, 7_200));
    }
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();

    let mut sessions = Vec::new();
    for index in 0..3 {
        let session = open(
            &proxy,
            &ca_pem,
            ranked_session(
                &format!("burst-{index}"),
                "claude",
                &all,
                &limited,
                Some("con-1"),
            ),
        )
        .await;
        // EWS8 step 2 (`OD-10`, the manager's decision of 2026-11-15): no
        // account has a 5-hour reading yet, so the shipped cap of 2 bounds the
        // configured 8 and would put the third session on con-2. The device's
        // hint (an ungated binding, decision Q98; con-1 is not yet known
        // limited) keeps all three on con-1, so the three concurrent requests
        // still start on the same limited account and roll over the same six.
        // EWS9 (the fail-safe cap holds at every binding path): the hint no
        // longer passes that cap, so the third session spills to the next
        // preferred account, which is limited too and rolls over the rest.
        if index < 2 {
            log.check(
                session.account() == "con-1",
                format!("bound to the first preferred account: {}", session.json),
            );
        } else {
            log.check(
                session.account() != "con-1" && limited.contains(&session.account().as_str()),
                format!("the hint does not pass the cap: {}", session.json),
            );
        }
        sessions.push(session);
    }
    let auths: Vec<String> = sessions.iter().map(Opened::auth).collect();
    let responses =
        futures::future::join_all(auths.iter().map(|auth| call(&proxy, &ca_pem, auth))).await;
    let served = served_any(&mut provider);
    let counts = attempts(&served);
    log.line(format!("burst: {counts:?}"));
    log.check(
        responses.iter().all(|response| response.status == 200),
        "every concurrent request is served by the free account",
    );
    log.check(
        counts.get("zz-free") == Some(&3),
        format!("the free account served each request once: {counts:?}"),
    );
    log.check(
        limited
            .iter()
            .all(|name| counts.get(*name).copied().unwrap_or(0) <= sessions.len()),
        format!("no limited account received more than one attempt per request: {counts:?}"),
    );

    // The marks keep later requests off the limited accounts.
    for session in &sessions {
        log.check(
            call(&proxy, &ca_pem, &session.auth()).await.status == 200,
            "the next request is served",
        );
    }
    let hinted = open(
        &proxy,
        &ca_pem,
        ranked_session("burst-hinted", "claude", &all, &limited, Some("con-2")),
    )
    .await;
    // Decision Q98: the hint is a preference that never binds a session to
    // an account the limit book holds as limited while another is free.
    // EWS8 step 2 (`OD-10`, the manager's decision of 2026-11-15): the three
    // sessions moved to zz-free, which has no 5-hour reading, so it is above
    // the shipped cap of 2. Since EWS9 (the fail-safe cap at every binding
    // path) the load fallback binds no account at its cap, and a limited
    // account is no way around it while zz-free is only at its cap, so the
    // interactive opening goes onto zz-free by the reasoned cap override.
    log.check(
        hinted.account() == "zz-free" && hinted.reason() == "cap_override",
        format!(
            "the hint does not bind the session to a limited account: {}",
            hinted.json
        ),
    );
    log.check(
        call(&proxy, &ca_pem, &hinted.auth()).await.status == 200,
        "the hinted session's request is served",
    );
    let served = served_any(&mut provider);
    log.check(
        served == vec!["zz-free"; 4],
        format!("later requests cost the limited accounts no attempt: {served:?}"),
    );
    log.check(
        !events_of(&setup, &hinted.id()).contains("\"known_limited\""),
        "bound to the free account, the session needs no switch before sending",
    );
}

// ---------------------------------------------------------------------------
// Limits and load shared across devices (decision Q86)
// ---------------------------------------------------------------------------

/// Write the limit view the custodian's sync leaves in the store: written
/// `written_ago` before now, with `windows` and `load`.
fn write_view(
    setup: &ProxySetup,
    written_ago: chrono::Duration,
    windows: Vec<serde_json::Value>,
    load: Vec<serde_json::Value>,
) {
    let view = serde_json::json!({
        "format": "ah-account-limits-view/v1",
        "written_at": (chrono::Utc::now() - written_ago).to_rfc3339(),
        "windows": windows,
        "load": load,
    });
    std::fs::write(
        setup.credentials_dir.join("account-limits-view.json"),
        serde_json::to_vec_pretty(&view).expect("view"),
    )
    .expect("write the limit view");
}

/// A `load` report of `sessions` live sessions of `account` by `reporter`,
/// reported `ago` before now.
fn load_report(
    account: &str,
    reporter: &str,
    sessions: u32,
    ago: chrono::Duration,
) -> serde_json::Value {
    serde_json::json!({
        "account_id": format!("claude:{account}"),
        "reporter": reporter,
        "device_id": reporter,
        "sessions": sessions,
        "reported_at_ms": (chrono::Utc::now() - ago).timestamp_millis(),
    })
}

/// A window of `account` the view shows limited until `reset_in` from now.
fn limited_window(account: &str, reset_in: chrono::Duration) -> serde_json::Value {
    let now = chrono::Utc::now();
    serde_json::json!({
        "account_id": format!("claude:{account}"),
        "window_kind": "rolling_5h",
        "scope": "",
        "status": "limited",
        "used_percent": 100.0,
        "reset_at_ms": (now + reset_in).timestamp_millis(),
        "observed_at_ms": (now - chrono::Duration::minutes(1)).timestamp_millis(),
        "device_id": "laptop-a",
    })
}

/// Decision Q86 on the custodian's proxy, which reads the limit view the
/// custodian's sync writes (and never opens the vault):
///
/// - **load counts every device**: two sessions laptop A runs on `alpha`
///   with its own credential count against `max-concurrent-per-account = 2`,
///   so new sessions go to `beta`; the proxy's own reports in the view are
///   ignored in favour of its live count;
/// - **a report older than 30 minutes counts zero**;
/// - **a stale view** (older than 15 minutes) contributes no load;
/// - **a limit any device met excludes the account** while its reset is to
///   come, however old the view is, for new sessions and for the runtime
///   switch, which never moves to it (the switch's alternates are ranked by
///   the same selection; `account_limited_until` is unit-tested); once the
///   reset passed, it is selected again;
/// - no view: the proxy selects on its own book and load.
#[tokio::test]
async fn the_limit_view_shares_limits_and_load_across_devices() {
    let mut log = TestLog::new("the_limit_view_shares_limits_and_load_across_devices");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start(work.path()).await;
    let setup = setup_with(
        work.path(),
        &provider,
        &["alpha", "beta"],
        "[credentials.selection]\nmax-concurrent-per-account = 2\n",
    )
    .await;
    let proxy = setup.start(&mut log, "only").await;
    let ca_pem = setup.ca_pem();
    let mut counter = 0;
    let mut next = |log: &mut TestLog| {
        counter += 1;
        let id = format!("view-{counter}");
        log.line(format!("open {id}"));
        id
    };
    let minutes = chrono::Duration::minutes;

    // A fresh view: laptop A runs two sessions on alpha; the proxy's own
    // (stale, in the view) report of five sessions on beta is ignored.
    write_view(
        &setup,
        minutes(1),
        Vec::new(),
        vec![
            load_report("alpha", "laptop-a", 2, minutes(2)),
            load_report("beta", "proxy", 5, minutes(2)),
        ],
    );
    let mut chosen = Vec::new();
    for _ in 0..2 {
        let answer = open(&proxy, &ca_pem, session(&next(&mut log))).await;
        log.line(format!(
            "{} {} {}",
            answer.status,
            answer.account(),
            answer.reason()
        ));
        chosen.push((answer.account(), answer.reason()));
    }
    log.check(
        chosen.iter().all(|(account, reason)| account == "beta" && reason == "policy"),
        format!("alpha is at the cap with A's two sessions; beta takes both: {chosen:?}"),
    );

    // A's report is 31 minutes old: it counts zero, and alpha (no live
    // session here) is chosen over beta (two live sessions here).
    write_view(
        &setup,
        minutes(1),
        Vec::new(),
        vec![load_report("alpha", "laptop-a", 2, minutes(31))],
    );
    let answer = open(&proxy, &ca_pem, session(&next(&mut log))).await;
    log.check(
        answer.account() == "alpha",
        format!(
            "an expired report counts zero: {} {}",
            answer.account(),
            answer.reason()
        ),
    );

    // A stale view (20 minutes old) contributes no load: A's fresh report of
    // eight sessions on beta does not move the choice to alpha's side.
    write_view(
        &setup,
        minutes(20),
        Vec::new(),
        vec![load_report("beta", "laptop-a", 8, minutes(1))],
    );
    let answer = open(&proxy, &ca_pem, session(&next(&mut log))).await;
    log.check(
        answer.account() == "alpha" && answer.reason() == "policy",
        format!(
            "alpha (one live session) and beta (two) are ranked on the proxy's own load: {} {}",
            answer.account(),
            answer.reason()
        ),
    );

    // A limit laptop A met on alpha, in a week-old view: alpha is excluded
    // while its reset is to come, whatever its load.
    write_view(
        &setup,
        chrono::Duration::days(7),
        vec![limited_window("alpha", minutes(30))],
        Vec::new(),
    );
    for _ in 0..3 {
        let answer = open(&proxy, &ca_pem, session(&next(&mut log))).await;
        log.check(
            answer.account() == "beta",
            format!(
                "a limited account is not selected: {} {}",
                answer.account(),
                answer.reason()
            ),
        );
    }

    // Its reset passed: alpha is selected again.
    write_view(
        &setup,
        chrono::Duration::days(7),
        vec![limited_window("alpha", minutes(-1))],
        Vec::new(),
    );
    let answer = open(&proxy, &ca_pem, session(&next(&mut log))).await;
    log.check(
        answer.account() == "alpha",
        format!(
            "after the reset alpha is selected again: {} {}",
            answer.account(),
            answer.reason()
        ),
    );

    // No view: the proxy's own book and load decide (alpha has fewer live
    // sessions than beta; both are at the cap).
    std::fs::remove_file(setup.credentials_dir.join("account-limits-view.json")).expect("remove");
    let answer = open(&proxy, &ca_pem, session(&next(&mut log))).await;
    log.check(
        answer.status == 201 && answer.account() == "alpha",
        format!(
            "without a view, the proxy's own load: {} {}",
            answer.account(),
            answer.reason()
        ),
    );
}

// ---------------------------------------------------------------------------
// Account health (decision Q95)
// ---------------------------------------------------------------------------

/// Anthropic's answer to a key it does not accept.
const AUTH_FAILURE_BODY: &str =
    r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#;

/// A provider that answers `401` to the keys in the map while their count
/// lasts (`u32::MAX`: always), and `200` otherwise.
fn auth_failure_responder(script: Arc<Mutex<HashMap<String, u32>>>) -> Responder {
    Arc::new(move |request: &ObservedRequest| {
        let key = request.header_values("x-api-key").concat();
        let mut script = script.lock().expect("script");
        match script.get_mut(&key) {
            Some(remaining) if *remaining > 0 => {
                *remaining = remaining.saturating_sub(u32::from(*remaining != u32::MAX));
                SimResponse {
                    status: 401,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body: AUTH_FAILURE_BODY.into(),
                }
            }
            _ => SimResponse::ok(),
        }
    })
}

/// The proxy's health record of `account_id`, from the store's health file.
fn health_record(setup: &ProxySetup, account_id: &str) -> Option<serde_json::Value> {
    let path = setup.credentials_dir.join(ah_credentials::account_health::ACCOUNT_HEALTH_FILE);
    let file: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    file["accounts"]
        .as_array()?
        .iter()
        .find(|record| record["account_id"] == account_id)
        .cloned()
}

/// The health file is written off the request path: wait for `matches`.
async fn wait_for_health(
    setup: &ProxySetup,
    log: &mut TestLog,
    account_id: &str,
    what: &str,
    matches: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    let deadline = std::time::Instant::now() + STEP_TIMEOUT;
    loop {
        if let Some(record) = health_record(setup, account_id).filter(|record| matches(record)) {
            log.line(format!("health of {account_id}: {record}"));
            return record;
        }
        if std::time::Instant::now() > deadline {
            log.fail(format!(
                "{what}: health of {account_id} is {:?}",
                health_record(setup, account_id)
            ));
        }
        sleep(Duration::from_millis(50)).await;
    }
}

/// Decision Q95 (spec § Account health), against the real binary with its
/// health clock moved by the test (`AH_ACCOUNT_HEALTH_TEST_CLOCK_OFFSET_FILE`,
/// read only by the `test-support` build the tests spawn) instead of waiting
/// minutes:
///
/// 1. a single `401` does not move the session: the request is detoured
///    once to the alternate (the agent sees `200`), the session and its
///    affinity stay on the account, which is only suspect; its next request
///    succeeds there and heals it;
/// 2. `401`s that persist past the 3-minute window (at +0, +2m and +3m10s on
///    the health clock) mark the account unhealthy: the request that met
///    the rule switches the session (`account_switched`, reason
///    `account_unhealthy`), later requests cost the account no attempt, and
///    a new session is not given it although it is the host's default;
/// 3. the evidence (state, first `401`, count, window, class, second
///    channel) is in the store's health file `ah credentials status` reads.
#[tokio::test]
async fn a_401_moves_sessions_only_when_it_persists() {
    let mut log = TestLog::new("a_401_moves_sessions_only_when_it_persists");
    let work = tempfile::tempdir().expect("tempdir");
    let script = Arc::new(Mutex::new(HashMap::<String, u32>::new()));
    let mut provider =
        ProviderSim::start_with(work.path(), auth_failure_responder(script.clone())).await;
    let clock = work.path().join("health-clock-offset-ms");
    std::fs::write(&clock, "0").expect("write the clock offset");
    // A cap of 4. EWS8 step 2 (`OD-10`, the manager's decision of
    // 2026-11-15): no account has a 5-hour reading here, so the shipped cap
    // of 2 bounds it; the sessions opened after main holds two are hinted
    // to main (below), so only health decides.
    let mut setup = setup_with(
        work.path(),
        &provider,
        &["main", "spare"],
        "[credentials.selection]\nmax-concurrent-per-account = 4\n",
    )
    .await;
    setup.set_default_account("claude", "main");
    setup.extra_env.push((
        ah_credentials::account_health::TEST_CLOCK_OFFSET_FILE_ENV.to_string(),
        clock.clone().into_os_string(),
    ));
    let proxy = setup.start(&mut log, "health").await;
    let ca_pem = setup.ca_pem();
    let minutes = |offset_ms: i64| std::fs::write(&clock, offset_ms.to_string()).expect("clock");

    // ---- 1. one 401: detour, no switch, healed by the next success ----
    let first = open(&proxy, &ca_pem, session("health-1")).await;
    log.check(
        first.account() == "main",
        format!("bound to main: {}", first.json),
    );
    script.lock().expect("script").insert(key_of("main"), 1);
    let response = call(&proxy, &ca_pem, &first.auth()).await;
    log.check(
        response.status == 200,
        "the agent does not see the single 401",
    );
    let served = served_accounts(&mut provider);
    log.check(
        served == ["main", "spare"],
        format!("the request was detoured once to the alternate: {served:?}"),
    );
    let events = events_of(&setup, &first.id());
    log.line(format!("events: {events}"));
    log.check(
        events.contains("\"account_suspect\"")
            && events.contains("\"authentication_error\"")
            && events.contains("\"request_detoured\"")
            && !events.contains("\"account_switched\""),
        "the account is suspect and the request detoured; the session did not switch",
    );
    let logged = logged_accounts(&setup, &mut log, &first.id(), 1).await;
    log.check(
        logged == ["spare"],
        format!("the detoured request is logged against the account that served it: {logged:?}"),
    );
    wait_for_health(
        &setup,
        &mut log,
        "claude:main",
        "suspect after one 401",
        |record| record["state"] == "suspect" && record["failures"] == 1,
    )
    .await;
    let again = open(&proxy, &ca_pem, session("health-1")).await;
    log.check(
        again.account() == "main" && again.reason() == "session_affinity",
        format!("the affinity stayed on main: {}", again.json),
    );
    log.check(
        call(&proxy, &ca_pem, &first.auth()).await.status == 200
            && served_accounts(&mut provider) == ["main"],
        "the session's next request is served by its own account",
    );
    let healed = wait_for_health(
        &setup,
        &mut log,
        "claude:main",
        "healed by a success",
        |record| record["state"] == "healthy",
    )
    .await;
    log.check(
        healed["recovered"]["cause"] == "success",
        format!("recovered by the successful answer: {healed}"),
    );

    // ---- 2. 401s persisting past the window: unhealthy, sessions move ----
    script.lock().expect("script").insert(key_of("main"), u32::MAX);
    // EWS8 step 2 (`OD-10`, the manager's decision of 2026-11-15): main holds
    // health-1's two capture sessions and has no 5-hour reading, so the
    // shipped cap of 2 keeps a new session off it, and since EWS9 (the
    // fail-safe cap at every binding path) a device's hint does not pass that
    // cap either. A reopening of health-1, still live on main, continues that
    // session and keeps its account at any load (`MAS-INV5`): the healed
    // account is still what is tested here.
    let persistent = open(&proxy, &ca_pem, session("health-1")).await;
    log.check(
        persistent.account() == "main" && persistent.reason() == "session_affinity",
        format!("the healed account is selected again: {}", persistent.json),
    );
    for (offset, label) in [(0, "+0"), (2 * 60_000, "+2m")] {
        minutes(offset);
        let response = call(&proxy, &ca_pem, &persistent.auth()).await;
        log.check(
            response.status == 200 && served_accounts(&mut provider) == ["main", "spare"],
            format!("{label}: the 401 is detoured, the session not moved"),
        );
        log.check(
            !events_of(&setup, &persistent.id()).contains("\"account_switched\""),
            format!("{label}: no switch while the 401s have not persisted"),
        );
    }
    let suspect = wait_for_health(&setup, &mut log, "claude:main", "still suspect", |record| {
        record["state"] == "suspect" && record["failures"] == 2
    })
    .await;
    log.check(
        suspect["second_channel"]["outcome"] == "unavailable",
        format!("no account-page check here: the persistence rule alone applies: {suspect}"),
    );
    minutes(3 * 60_000 + 10_000);
    let response = call(&proxy, &ca_pem, &persistent.auth()).await;
    log.check(
        response.status == 200,
        "the request that met the rule is served",
    );
    log.check(
        served_accounts(&mut provider) == ["main", "spare"],
        "the account that met the rule got one attempt",
    );
    let events = events_of(&setup, &persistent.id());
    log.line(format!("events: {events}"));
    log.check(
        events.contains("\"account_switched\"") && events.contains("\"account_unhealthy\""),
        "the session switched because the account is unhealthy",
    );
    let unhealthy = wait_for_health(&setup, &mut log, "claude:main", "unhealthy", |record| {
        record["state"] == "unhealthy"
    })
    .await;
    log.check(
        unhealthy["cause"] == "persisted"
            && unhealthy["failures"] == 3
            && unhealthy["window_ms"] == 180_000
            && unhealthy["failure_class"] == "authentication_error",
        format!("the evidence names the rule that marked it: {unhealthy}"),
    );
    log.check(
        call(&proxy, &ca_pem, &persistent.auth()).await.status == 200
            && served_accounts(&mut provider) == ["spare"],
        "the session's later requests cost the unhealthy account nothing",
    );
    // Hinted to main, as above, so the shipped cap alone cannot keep the new
    // session off it: only main's health can.
    let fresh = open(&proxy, &ca_pem, hinted_session("health-3", "main")).await;
    log.check(
        fresh.account() == "spare",
        format!(
            "a new session is not given the unhealthy default: {}",
            fresh.json
        ),
    );
    let health_file =
        std::fs::read_to_string(setup.credentials_dir.join("account-health.json")).expect("read");
    log.check(
        !health_file.contains("sk-ant-api03") && !health_file.contains("invalid x-api-key"),
        "the health file holds no key and no provider message",
    );
}

/// The provider's message to a subscription login of an organization whose
/// admin turned off Claude Code's subscription access; Claude Code shows it
/// as "Your organization has disabled Claude subscription access for Claude
/// Code" (its `oauth_org_not_allowed` error). The error type around it is the
/// test's guess of the provider's: the proxy goes by the message alone.
const ORGANIZATION_REFUSAL_MESSAGE: &str =
    "OAuth authentication is currently not allowed for this organization.";

/// A provider that refuses `account`'s key with the organization refusal,
/// as `status` (Claude Code recognises it on a `401` and on a `403`), and
/// serves every other key.
fn organization_refusal_responder(account: &str, status: u16) -> Responder {
    organization_refusal_responder_coded(account, status, None, Arc::default())
}

/// The body of the organization refusal as `status`, in Anthropic's error
/// envelope.
fn organization_refusal_body(status: u16) -> Vec<u8> {
    let error_type = if status == 401 {
        "authentication_error"
    } else {
        "permission_error"
    };
    serde_json::json!({
        "type": "error",
        "error": { "type": error_type, "message": ORGANIZATION_REFUSAL_MESSAGE },
    })
    .to_string()
    .into_bytes()
}

/// [`organization_refusal_responder`], answering the refusal compressed with
/// `coding` (and its `content-encoding`) whenever the request offers it, as
/// Anthropic compresses its errors with `br` when Claude Code offers it
/// (decision Q116). `compressed` counts the refusals sent compressed.
fn organization_refusal_responder_coded(
    account: &str,
    status: u16,
    coding: Option<&'static str>,
    compressed: Arc<AtomicUsize>,
) -> Responder {
    let refused = key_of(account);
    let body = organization_refusal_body(status);
    Arc::new(move |request: &ObservedRequest| {
        if request.header_values("x-api-key").concat() != refused {
            return SimResponse::ok();
        }
        let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
        let body = match coding {
            Some(coding) if offers_coding(&request.header_values("accept-encoding"), coding) => {
                compressed.fetch_add(1, Ordering::SeqCst);
                headers.push(("content-encoding".into(), coding.into()));
                content_encoding::encode_content(coding, &body)
            }
            _ => body.clone(),
        };
        SimResponse {
            status,
            headers,
            body,
        }
    })
}

/// Spec § The organization refusal, on a detour: the session's account
/// answers one ordinary `401` (it is only suspect) and the request is
/// detoured to an account its organization refuses. That refusal does not
/// reach the agent either: the refused account is marked, and the request
/// is detoured once more, to the last account, while the session stays on
/// its own. The third account carries two named sessions, so the scored
/// selection detours to the refused account first (it has the most room).
/// Both forms of the refusal: a `403` and a `401` take different arms of
/// the replay decision.
#[tokio::test]
async fn a_detour_onto_an_account_its_organization_refuses_is_detoured_again() {
    for status in [403_u16, 401] {
        detour_onto_a_refused_account(status).await;
    }
}

async fn detour_onto_a_refused_account(status: u16) {
    let mut log = TestLog::new(&format!("organization_refusal_on_a_detour_{status}"));
    let work = tempfile::tempdir().expect("tempdir");
    let script = Arc::new(Mutex::new(HashMap::from([(key_of("main"), 1_u32)])));
    let plain_401 = auth_failure_responder(script);
    let refusal = organization_refusal_responder("refused", status);
    let refused_key = key_of("refused");
    let responder: Responder = Arc::new(move |request: &ObservedRequest| {
        if request.header_values("x-api-key").concat() == refused_key {
            refusal(request)
        } else {
            plain_401(request)
        }
    });
    let mut provider = ProviderSim::start_with(work.path(), responder).await;
    let mut setup = setup_with(
        work.path(),
        &provider,
        &["main", "refused", "spare"],
        "[credentials.selection]\nmax-concurrent-per-account = 4\n",
    )
    .await;
    setup.set_default_account("claude", "main");
    let proxy = setup.start(&mut log, "organization-refusal-detour").await;
    let ca_pem = setup.ca_pem();
    for index in 0..2 {
        let named = open(
            &proxy,
            &ca_pem,
            serde_json::json!({
                "ah_session_id": format!("busy-{index}"), "agent": "claude", "account": "spare"
            }),
        )
        .await;
        log.check(
            named.account() == "spare",
            format!("spare carries a session: {}", named.json),
        );
    }

    let first = open(&proxy, &ca_pem, session("detour-1")).await;
    log.check(
        first.account() == "main",
        format!("bound to the default: {}", first.json),
    );
    let response = call(&proxy, &ca_pem, &first.auth()).await;
    log.check(
        response.status == 200 && !response.body_text().contains(ORGANIZATION_REFUSAL_MESSAGE),
        format!(
            "the agent gets the last account's answer: {} {}",
            response.status,
            response.body_text()
        ),
    );
    let served = served_accounts(&mut provider);
    log.check(
        served == ["main", "refused", "spare"],
        format!("detoured to the refused account, then once more: {served:?}"),
    );
    let events = events_of(&setup, &first.id());
    log.line(format!("events: {events}"));
    log.check(
        events.contains("\"organization_refused\"") && !events.contains("\"account_switched\""),
        "the second detour names the refusal; the session did not switch",
    );
    let refused = wait_for_health(
        &setup,
        &mut log,
        "claude:refused",
        "the detour's account is marked",
        |record| record["state"] == "unhealthy",
    )
    .await;
    log.check(
        refused["cause"] == "organization_refused",
        format!("marked by its refusal: {refused}"),
    );
    let main = wait_for_health(
        &setup,
        &mut log,
        "claude:main",
        "main is suspect",
        |record| record["state"] == "suspect",
    )
    .await;
    log.check(
        main["failures"] == 1,
        format!("the session's account is only suspect: {main}"),
    );
}

/// Spec § Account health, the organization refusal: an account whose
/// organization does not allow its subscription login is not a transient
/// fault and no wait or retry on it helps, so its **first** such answer, on
/// a `401` or a `403`:
///
/// 1. marks the account unhealthy at once, with the cause an operator has to
///    act on (`organization_refused`, class `oauth_org_not_allowed`), without
///    the persistence window a `401` otherwise needs;
/// 2. switches the session to a permitted alternate (`account_switched`,
///    reason `account_unhealthy`) and replays the request there, so the
///    agent sees the alternate's answer instead of the refusal it cannot get
///    past (the fleet's sessions sat at it);
/// 3. holds the account back from selection: the session's later requests
///    cost it no attempt and a new session is not given it although it is
///    the host's default.
#[tokio::test]
async fn an_organization_refusal_marks_the_account_unhealthy_at_once_and_moves_the_session() {
    for status in [403_u16, 401] {
        organization_refusal_scenario(status, None).await;
    }
}

/// Decision Q116 (spec § Fault bodies are read decoded): the same refusal,
/// compressed as Anthropic compresses it when the agent offers the coding
/// (Claude Code offers `gzip, deflate, br, zstd`; Anthropic answers `br`), is
/// recognised on its decoded content, with every effect of
/// [`an_organization_refusal_marks_the_account_unhealthy_at_once_and_moves_the_session`],
/// and the named session that is passed the refusal gets the provider's own
/// bytes and `content-encoding`, unchanged. A `gzip` body is the exception
/// the proxy's HTTP client makes itself (it decodes `gzip`, the one coding
/// it is built with, and drops the header), unchanged by the rule.
#[tokio::test]
async fn a_compressed_organization_refusal_is_recognised_and_passed_on_unchanged() {
    for (status, coding) in [
        (403_u16, "br"),
        (401, "br"),
        (403, "zstd"),
        (403, "deflate"),
        (403, "gzip"),
    ] {
        organization_refusal_scenario(status, Some(coding)).await;
    }
}

/// One run of the organization refusal tests: the refusal comes as `status`,
/// compressed with `coding` when one is given (the agent then offers every
/// coding Claude Code offers).
async fn organization_refusal_scenario(status: u16, coding: Option<&'static str>) {
    {
        let label =
            coding.map_or_else(|| status.to_string(), |coding| format!("{status}-{coding}"));
        let accept_encoding = coding.map(|_| "gzip, deflate, br, zstd");
        let name = format!("organization_refusal_{label}");
        let mut log = TestLog::new(&name);
        let work = tempfile::tempdir().expect("tempdir");
        let compressed = Arc::new(AtomicUsize::new(0));
        let mut provider = ProviderSim::start_with(
            work.path(),
            organization_refusal_responder_coded("main", status, coding, compressed.clone()),
        )
        .await;
        let mut setup = setup_with(
            work.path(),
            &provider,
            &["main", "spare"],
            "[credentials.selection]\nmax-concurrent-per-account = 4\n",
        )
        .await;
        setup.set_default_account("claude", "main");
        let proxy = setup.start(&mut log, &name).await;
        let ca_pem = setup.ca_pem();

        let first = open(&proxy, &ca_pem, session(&format!("org-{label}-1"))).await;
        log.check(
            first.account() == "main",
            format!("{label}: bound to the default: {}", first.json),
        );
        let response = call_offering(&proxy, &ca_pem, &first.auth(), accept_encoding).await;
        log.check(
            response.status == 200 && !response.body_text().contains(ORGANIZATION_REFUSAL_MESSAGE),
            format!(
                "{label}: the agent gets the alternate's answer, not the refusal: {} {}",
                response.status,
                response.body_text()
            ),
        );
        let served = served_accounts(&mut provider);
        log.check(
            served == ["main", "spare"],
            format!("{label}: one attempt on the refused account, then the alternate: {served:?}"),
        );
        let events = events_of(&setup, &first.id());
        log.line(format!("events: {events}"));
        log.check(
            events.contains("\"account_switched\"") && events.contains("\"account_unhealthy\""),
            format!("{label}: the session switched because the account is unhealthy"),
        );
        let unhealthy = wait_for_health(
            &setup,
            &mut log,
            "claude:main",
            "unhealthy on the first refusal",
            |record| record["state"] == "unhealthy",
        )
        .await;
        log.check(
            unhealthy["cause"] == "organization_refused"
                && unhealthy["failure_class"] == "oauth_org_not_allowed"
                && unhealthy["failures"] == 1,
            format!("{label}: marked at once, with the operator's cause: {unhealthy}"),
        );
        log.check(
            call_offering(&proxy, &ca_pem, &first.auth(), accept_encoding).await.status == 200
                && served_accounts(&mut provider) == ["spare"],
            format!("{label}: the session's next request costs the refused account nothing"),
        );
        let fresh = open(&proxy, &ca_pem, session(&format!("org-{label}-2"))).await;
        log.check(
            fresh.account() == "spare",
            format!(
                "{label}: a new session is not given the refused default: {}",
                fresh.json
            ),
        );
        // A named session is never switched: one that names the refused
        // account is served by it, gets the refusal (the proxy cannot park
        // it, Q37), and the mark stands.
        let named = open(
            &proxy,
            &ca_pem,
            serde_json::json!({
                "ah_session_id": format!("org-{label}-named"), "agent": "claude", "account": "main"
            }),
        )
        .await;
        log.check(
            named.account() == "main" && named.reason() == "named",
            format!(
                "{label}: a named session is still served by its account: {}",
                named.json
            ),
        );
        let refused = call_offering(&proxy, &ca_pem, &named.auth(), accept_encoding).await;
        log.check(
            refused.status == status && served_accounts(&mut provider) == ["main"],
            format!(
                "{label}: the named session gets its account's refusal: {}",
                refused.status
            ),
        );
        if let Some(coding) = coding {
            log.check(
                compressed.load(Ordering::SeqCst) == 2,
                format!("{label}: both refusals were sent compressed"),
            );
            let passed_on = response_header(&refused.head, "content-encoding");
            let plain = organization_refusal_body(status);
            if coding == "gzip" {
                log.check(
                    passed_on.is_none() && refused.body == plain,
                    format!(
                        "{label}: the HTTP client's own gzip decoding: {passed_on:?} {}",
                        refused.body_text()
                    ),
                );
            } else {
                log.check(
                    passed_on.as_deref() == Some(coding)
                        && refused.body == content_encoding::encode_content(coding, &plain),
                    format!(
                        "{label}: the named session gets the provider's encoded bytes and \
                         content-encoding unchanged: {passed_on:?}, {} bytes",
                        refused.body.len()
                    ),
                );
            }
        }
        log.check(
            health_record(&setup, "claude:main")
                .is_some_and(|record| record["cause"] == "organization_refused"),
            format!("{label}: the mark stands"),
        );
        let health_file = std::fs::read_to_string(
            setup.credentials_dir.join(ah_credentials::account_health::ACCOUNT_HEALTH_FILE),
        )
        .expect("read the health file");
        log.check(
            !health_file.contains("sk-ant-api03") && !health_file.contains("OAuth authentication"),
            format!("{label}: the health file holds no key and no provider message"),
        );
    }
}

/// Spec § The organization refusal: a refused account is no last resort.
/// With the only other account limited (a `429` usage limit an hour from its
/// reset), a new session gets the limited account by the load fallback,
/// never the refused one, though the refused one is the host's default and
/// carries no session (which the load fallback would otherwise rank first).
#[tokio::test]
async fn the_load_fallback_never_binds_a_session_to_a_refused_account() {
    let mut log = TestLog::new("organization_refusal_and_the_load_fallback");
    let work = tempfile::tempdir().expect("tempdir");
    let refusal = organization_refusal_responder("main", 403);
    let spare_key = key_of("spare");
    let responder: Responder = Arc::new(move |request: &ObservedRequest| {
        if request.header_values("x-api-key").concat() == spare_key {
            SimResponse {
                status: 429,
                headers: vec![
                    ("content-type".into(), "application/json".into()),
                    ("retry-after".into(), "3600".into()),
                ],
                body: r#"{"type":"error","error":{"type":"rate_limit_error","message":"usage limit reached"}}"#
                    .into(),
            }
        } else {
            refusal(request)
        }
    });
    let mut provider = ProviderSim::start_with(work.path(), responder).await;
    let mut setup = setup_with(
        work.path(),
        &provider,
        &["main", "spare"],
        "[credentials.selection]\nmax-concurrent-per-account = 4\n",
    )
    .await;
    setup.set_default_account("claude", "main");
    let proxy = setup.start(&mut log, "organization-refusal-load-fallback").await;
    let ca_pem = setup.ca_pem();

    let first = open(&proxy, &ca_pem, session("fallback-1")).await;
    log.check(
        first.account() == "main",
        format!("bound to the default: {}", first.json),
    );
    let response = call(&proxy, &ca_pem, &first.auth()).await;
    let served = served_accounts(&mut provider);
    log.check(
        response.status == 429 && served == ["main", "spare"],
        format!(
            "refused, switched, and the spare's limit reaches the agent: {} {served:?}",
            response.status
        ),
    );
    wait_for_health(
        &setup,
        &mut log,
        "claude:main",
        "the default is marked",
        |record| record["cause"] == "organization_refused",
    )
    .await;
    let fresh = open(&proxy, &ca_pem, session("fallback-2")).await;
    log.check(
        fresh.account() == "spare",
        format!(
            "the load fallback gives the limited account, not the refused one: {}",
            fresh.json
        ),
    );
}

/// The proxy's output with its ANSI styling removed: field names are
/// italicised and `=` dimmed, so a styled line never contains `name=value`.
fn plain_output(proxy: &ProxyProcess) -> String {
    let output = proxy.output();
    let mut plain = String::with_capacity(output.len());
    let mut chars = output.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // A CSI sequence: `ESC [`, parameters, one final letter.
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

/// The lines of `output` with `message` that carry every field of `fields`
/// (`name=value`, as `tracing` formats a field). Words are split on single
/// spaces, which holds because no value checked here contains one.
fn log_lines_with<'a>(output: &'a str, message: &str, fields: &[String]) -> Vec<&'a str> {
    output
        .lines()
        .filter(|line| line.contains(message))
        .filter(|line| fields.iter().all(|field| line.split(' ').any(|word| word == field)))
        .collect()
}

/// Spec § Affinity, the operator's log: the proxy's log names the account
/// each capture session was issued with, with the device id, the AH session
/// id and the selection reason, and every switch of it, so an operator can
/// tell from the journal alone which account a device's launch got (the
/// fleet could not: the issue line had no AH session id and the switch line
/// neither id). Never the account's key.
///
/// The session's very first request is the one the organization refuses, in
/// either form, as for a fresh launch (the fleet's `ai claude`): it is
/// switched and replayed, so the agent gets the alternate's answer instead of
/// exiting on the refusal.
#[tokio::test]
async fn the_proxy_log_names_each_sessions_account_and_its_switch() {
    for status in [403_u16, 401] {
        let name = format!("the_proxy_log_names_the_account_{status}");
        let mut log = TestLog::new(&name);
        let work = tempfile::tempdir().expect("tempdir");
        let mut provider =
            ProviderSim::start_with(work.path(), organization_refusal_responder("main", status))
                .await;
        let mut setup = setup_with(
            work.path(),
            &provider,
            &["main", "spare"],
            "[credentials.selection]\nmax-concurrent-per-account = 4\n",
        )
        .await;
        setup.set_default_account("claude", "main");
        let proxy = setup.start(&mut log, &name).await;
        let ca_pem = setup.ca_pem();

        let ah_session_id = format!("logged-launch-{status}");
        let launch = open(&proxy, &ca_pem, session(&ah_session_id)).await;
        log.check(
            launch.account() == "main",
            format!("{status}: bound to the default: {}", launch.json),
        );
        let response = call(&proxy, &ca_pem, &launch.auth()).await;
        log.check(
            response.status == 200 && served_accounts(&mut provider) == ["main", "spare"],
            format!(
                "{status}: the refused first request is replayed on the alternate: {} {}",
                response.status,
                response.body_text()
            ),
        );

        let ids = |extra: &[String]| {
            let mut fields = vec![
                format!("device_id={DEVICE_ID}"),
                format!("ah_session_id={ah_session_id}"),
                format!("capture_session_id={}", launch.id()),
            ];
            fields.extend_from_slice(extra);
            fields
        };
        let issued = ids(&[
            "agent=claude".to_string(),
            "account=main".to_string(),
            format!("selection_reason={}", launch.reason()),
        ]);
        let switched = ids(&[
            "event=account_switched".to_string(),
            "account=spare".to_string(),
            "from_account=\"main\"".to_string(),
            "reason=account_unhealthy".to_string(),
        ]);
        // Both lines are written before the answers they precede (the issue
        // line before the `201`, the account event before the replay), and
        // the proxy's output goes straight to files.
        let output = plain_output(&proxy);
        log.line(format!("proxy output:\n{output}"));
        log.check(
            log_lines_with(&output, "issued capture session", &issued).len() == 1,
            format!("{status}: one issue line carries {issued:?}"),
        );
        log.check(
            log_lines_with(&output, "capture session account event", &switched).len() == 1,
            format!("{status}: one switch line carries {switched:?}"),
        );
        for name in ["main", "spare"] {
            log.check(
                !output.contains(&key_of(name)),
                format!("{status}: no account key in the proxy's output"),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Decision Q114: a wait-out the agent's hold cannot serve, and the admin
// surface's record of what reached the agent
// ---------------------------------------------------------------------------

/// A throwaway admin token, listed by digest in the hashes file the proxy is
/// started with, to read the admin surface (decision Q110).
const ADMIN_TOKEN: &str = "ahadm_test_q114_admin_token_0001";

/// Seconds from the `429` to the reset in the Q114 tests: within the default
/// 15-minute wait-out threshold, and longer than Claude Code's 328 s hold
/// limit (the fleet issue's case).
const NEAR_RESET_BEYOND_THE_HOLD: u64 = 600;

/// Open `setup`'s admin surface with [`ADMIN_TOKEN`].
fn enable_admin_surface(setup: &mut ProxySetup, work: &Path) {
    let path = work.join("admin-token-hashes");
    std::fs::write(
        &path,
        format!(
            "# throwaway admin token\n{} ops\n",
            DeviceToken::new(ADMIN_TOKEN).sha256_hex()
        ),
    )
    .expect("write admin hashes");
    setup.extra_args.extend([
        "--admin-auth".to_string(),
        format!("token-hashes:{}", path.display()),
    ]);
}

/// The admin route `path` (`status` or `metrics`): its status and body.
async fn admin_get(proxy: &ProxyProcess, ca_pem: &str, path: &str) -> HttpResponse {
    let request = format!(
        "GET /.well-known/agent-harbor/{path} HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\nAuthorization: Bearer {ADMIN_TOKEN}\r\n\r\n"
    );
    fetch(proxy.addr(), ca_pem, &request).await
}

/// The status document and the metrics text, both checked to answer `200`.
async fn admin_documents(
    log: &mut TestLog,
    proxy: &ProxyProcess,
    ca_pem: &str,
) -> (serde_json::Value, String) {
    let status = admin_get(proxy, ca_pem, "status").await;
    log.line(format!("status: {}", status.body_text()));
    log.check(status.status == 200, "the status document answers 200");
    let json = serde_json::from_slice(&status.body).unwrap_or(serde_json::Value::Null);
    let metrics = admin_get(proxy, ca_pem, "metrics").await;
    let text = metrics.body_text();
    log.line(format!("metrics:\n{text}"));
    log.check(metrics.status == 200, "the metrics answer 200");
    (json, text)
}

/// The status document names the running build: the package version and a
/// commit (`unknown` for a `cargo` build given no `GIT_SHA`).
fn check_build(log: &mut TestLog, status: &serde_json::Value) {
    log.check(
        status["build"]["version"] == env!("CARGO_PKG_VERSION"),
        format!("the status names the version: {}", status["build"]),
    );
    let commit = status["build"]["commit"].as_str().unwrap_or_default();
    let expected = match option_env!("GIT_SHA") {
        Some(sha) if !sha.trim().is_empty() => sha.trim().to_string(),
        _ => "unknown".to_string(),
    };
    log.check(
        commit.starts_with(&expected),
        format!("the status names the build's commit {expected:?}: {commit:?}"),
    );
}

/// Decision Q114 (spec § Runtime switching and wait-out, "wait out, park";
/// the fleet issue of 2026-11-04): a Claude-shaped `429` whose rejected
/// 5-hour window resets in ten minutes is within the 15-minute wait-out
/// threshold but beyond Claude Code's 328 s hold limit. With a second
/// account permitted:
///
/// 1. the request is replayed on the second account at once (not held) and
///    the agent sees its `200`; the switch is counted `rate_limit`;
/// 2. another session still bound to the limited account is switched before
///    sending (`known_limited`), with no attempt on the limited account;
/// 3. `/status` and `/metrics` show both switches, no limit passed on, and
///    the build.
#[tokio::test]
async fn a_near_reset_the_hold_cannot_serve_switches_to_the_permitted_alternate() {
    let mut log =
        TestLog::new("a_near_reset_the_hold_cannot_serve_switches_to_the_permitted_alternate");
    let work = tempfile::tempdir().expect("tempdir");
    let script = Arc::new(Mutex::new(RollScript::default()));
    let mut provider = ProviderSim::start_with(work.path(), roll_responder(script.clone())).await;
    let mut setup = setup_with(work.path(), &provider, &["first", "second"], "").await;
    enable_admin_surface(&mut setup, work.path());
    let proxy = setup.start(&mut log, "q114-switch").await;
    let ca_pem = setup.ca_pem();
    let ranked = |id: &str| ranked_session(id, "claude", &["first", "second"], &["first"], None);

    // Both sessions are opened before the limit: both are bound to `first`.
    let limited = open(&proxy, &ca_pem, ranked("q114-limited")).await;
    let other = open(&proxy, &ca_pem, ranked("q114-other")).await;
    log.check(
        limited.account() == "first" && other.account() == "first",
        format!(
            "both sessions start on first: {} / {}",
            limited.json, other.json
        ),
    );
    script.lock().expect("script").limits.insert(
        key_of("first"),
        (LimitShape::Anthropic, NEAR_RESET_BEYOND_THE_HOLD),
    );

    // ---- 1. the limit is met: switched at once, not held, not passed on ----
    let started = std::time::Instant::now();
    let response = call(&proxy, &ca_pem, &limited.auth()).await;
    let elapsed = started.elapsed();
    log.line(format!(
        "limited: {} after {elapsed:?}: {}",
        response.status,
        response.body_text()
    ));
    log.check(
        response.status == 200,
        "the agent sees the alternate's answer, not the limit",
    );
    log.check(
        elapsed < std::time::Duration::from_secs(60),
        "the request was replayed at once, not held toward the reset",
    );
    let served = served_accounts(&mut provider);
    log.check(
        served == vec!["first".to_string(), "second".to_string()],
        format!("one attempt on the limited account, then the alternate: {served:?}"),
    );
    let events = events_of(&setup, &limited.id());
    log.line(format!("events: {events}"));
    log.check(
        events.contains("\"account_switched\"")
            && events.contains("\"rate_limit\"")
            && !events.contains("\"waiting_for_limit_reset\""),
        "the switch is logged, and no wait-out",
    );

    // ---- 2. a session still on the limited account moves before sending ----
    let response = call(&proxy, &ca_pem, &other.auth()).await;
    log.check(
        response.status == 200,
        "the other session's request is served",
    );
    let served = served_accounts(&mut provider);
    log.check(
        served == vec!["second".to_string()],
        format!("no attempt on the known-limited account: {served:?}"),
    );
    log.check(
        events_of(&setup, &other.id()).contains("\"known_limited\""),
        "the switch before sending is logged",
    );

    // ---- 3. the admin surface records both switches and the build ----
    let (status, metrics) = admin_documents(&mut log, &proxy, &ca_pem).await;
    log.check(
        status["switching"]["switches"]
            == serde_json::json!([
                { "agent": "claude", "reason": "rate_limit", "count": 1 },
                { "agent": "claude", "reason": "known_limited", "count": 1 },
            ]),
        format!("the switches are counted: {}", status["switching"]),
    );
    log.check(
        status["switching"]["passed_on"] == serde_json::json!([]),
        "no limit was passed on to the agent",
    );
    for line in [
        "ah_llm_proxy_account_switches_total{agent=\"claude\",reason=\"rate_limit\"} 1",
        "ah_llm_proxy_account_switches_total{agent=\"claude\",reason=\"known_limited\"} 1",
    ] {
        log.check(
            metrics.lines().any(|candidate| candidate == line),
            format!("metrics has {line:?}"),
        );
    }
    log.check(
        !metrics
            .lines()
            .any(|line| line.starts_with("ah_llm_proxy_limits_passed_on_total{")),
        "the passed-on family has no sample",
    );
    check_build(&mut log, &status);
}

/// Decision Q114 with a single account: the same ten-minute limit can be
/// neither held nor avoided, so it reaches the agent, and the admin surface
/// counts it as passed on for `no_permitted_alternate`.
#[tokio::test]
async fn a_limit_without_a_permitted_alternate_is_passed_on_and_counted() {
    let mut log = TestLog::new("a_limit_without_a_permitted_alternate_is_passed_on_and_counted");
    let work = tempfile::tempdir().expect("tempdir");
    let script = Arc::new(Mutex::new(RollScript::default()));
    let mut provider = ProviderSim::start_with(work.path(), roll_responder(script.clone())).await;
    let mut setup = setup_with(work.path(), &provider, &["solo"], "").await;
    enable_admin_surface(&mut setup, work.path());
    let proxy = setup.start(&mut log, "q114-pass-on").await;
    let ca_pem = setup.ca_pem();
    script.lock().expect("script").limits.insert(
        key_of("solo"),
        (LimitShape::Anthropic, NEAR_RESET_BEYOND_THE_HOLD),
    );

    let opened = open(&proxy, &ca_pem, session("q114-solo")).await;
    log.check(opened.account() == "solo", "bound to the only account");
    let response = call(&proxy, &ca_pem, &opened.auth()).await;
    log.line(format!(
        "solo: {} {}",
        response.status,
        response.body_text()
    ));
    log.check(response.status == 429, "the limit reaches the agent");
    log.check(
        served_accounts(&mut provider) == vec!["solo".to_string()],
        "one attempt, no other account",
    );
    log.check(
        events_of(&setup, &opened.id()).contains("\"no_permitted_alternate\""),
        "the capture session names the cause",
    );

    let (status, metrics) = admin_documents(&mut log, &proxy, &ca_pem).await;
    log.check(
        status["switching"]["passed_on"]
            == serde_json::json!([
                { "agent": "claude", "cause": "no_permitted_alternate", "count": 1 },
            ]),
        format!("the limit passed on is counted: {}", status["switching"]),
    );
    log.check(
        status["switching"]["switches"] == serde_json::json!([]),
        "no switch",
    );
    let line =
        "ah_llm_proxy_limits_passed_on_total{agent=\"claude\",cause=\"no_permitted_alternate\"} 1";
    log.check(
        metrics.lines().any(|candidate| candidate == line),
        format!("metrics has {line:?}"),
    );
    check_build(&mut log, &status);
}

/// Move `capture_session_id`'s issue time in its `session.json` back by
/// `hours`, as if the session had been issued that long ago.
fn backdate_issue(setup: &ProxySetup, capture_session_id: &str, hours: i64) {
    let path = setup
        .state_dir
        .join("capture-sessions")
        .join(capture_session_id)
        .join("session.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("session.json")).expect("json");
    let issued: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(record["created_at"].clone()).expect("created_at");
    record["created_at"] =
        serde_json::to_value(issued - chrono::Duration::hours(hours)).expect("created_at");
    std::fs::write(&path, serde_json::to_vec_pretty(&record).expect("json")).expect("write");
}

/// A non-inference request through `auth`'s capture session (the provider's
/// model list): it binds, and after a restart reloads, the session, and is
/// no inference.
async fn call_models(proxy: &ProxyProcess, ca_pem: &str, auth: &str) -> HttpResponse {
    let request = format!(
        "GET /p/{PROVIDER_HOST}/v1/models HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\nProxy-Authorization: {auth}\r\nx-api-key: {PLACEHOLDER}\r\n\r\n"
    );
    fetch(proxy.addr(), ca_pem, &request).await
}

/// EWS14 `test_last_inference_at_survives_a_restart` (MAS-AREQ10): a
/// restarted proxy that reloads a session counts it by its persisted last
/// inference, not by the reload. Both sessions were issued 5 hours ago (past
/// the 30-minute grace); one made an inference before the restart, the
/// other only non-inference requests. After the restart both are reloaded by
/// a non-inference request: only the first is live load. (Before EWS14 both
/// counted: a reload is a use.)
///
/// Mocks: the simulated provider (`ProviderSim`), as in every test of this
/// file; the proxy, its state directory and the restart are real.
#[tokio::test]
async fn test_last_inference_at_survives_a_restart() {
    let mut log = TestLog::new("test_last_inference_at_survives_a_restart");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start(work.path()).await;
    let mut setup = setup_with(work.path(), &provider, &["alpha"], "").await;
    enable_admin_surface(&mut setup, work.path());
    let proxy = setup.start(&mut log, "first").await;
    let ca_pem = setup.ca_pem();
    let live_line = |n: u32| {
        format!("ah_llm_proxy_account_live_sessions{{agent=\"claude\",account=\"alpha\"}} {n}")
    };

    let working = open(&proxy, &ca_pem, session("infer-1")).await;
    let waiting = open(&proxy, &ca_pem, session("infer-2")).await;
    log.check(
        working.status == 201 && waiting.status == 201 && working.account() == "alpha",
        "both sessions are issued on alpha",
    );
    log.check(
        call(&proxy, &ca_pem, &working.auth()).await.status == 200,
        "the working session's inference is answered",
    );
    let models = call_models(&proxy, &ca_pem, &waiting.auth()).await;
    log.line(format!("non-inference answer: {}", models.status));

    drop(proxy);
    backdate_issue(&setup, &working.id(), 5);
    backdate_issue(&setup, &waiting.id(), 5);
    let proxy = setup.start(&mut log, "second").await;
    for opened in [&working, &waiting] {
        let answer = call_models(&proxy, &ca_pem, &opened.auth()).await;
        log.check(
            answer.status != 407 && answer.status != 401,
            format!("reloaded by a non-inference request: {}", answer.status),
        );
    }
    let metrics = admin_get(&proxy, &ca_pem, "metrics").await;
    let text = metrics.body_text();
    log.line(format!("metrics:\n{text}"));
    log.check(
        text.lines().any(|line| line == live_line(1)),
        "only the session whose inference survived the restart is live load",
    );
}

// ---------------------------------------------------------------------------
// Early limit recovery and out-of-order response concurrency
// ---------------------------------------------------------------------------

/// Find `limited_until_ms` for `(agent, account)` in the `/status` document.
fn status_limited_until_ms(status: &serde_json::Value, agent: &str, account: &str) -> Option<i64> {
    status["accounts"]
        .as_array()?
        .iter()
        .find(|entry| entry["agent"] == agent && entry["account"] == account)
        .and_then(|entry| entry["limited_until_ms"].as_i64())
}

/// Send an arbitrary method/path/body through `auth`'s capture session to the
/// simulated Anthropic provider.
async fn call_path(
    proxy: &ProxyProcess,
    ca_pem: &str,
    auth: &str,
    method: &str,
    path: &str,
    body: &str,
) -> HttpResponse {
    let content_headers = if body.is_empty() {
        String::new()
    } else {
        format!(
            "content-type: application/json\r\ncontent-length: {}\r\n",
            body.len()
        )
    };
    let request = format!(
        "{method} /p/{PROVIDER_HOST}{path} HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\nProxy-Authorization: {auth}\r\nx-api-key: {PLACEHOLDER}\r\n{content_headers}\r\n{body}"
    );
    fetch(proxy.addr(), ca_pem, &request).await
}

/// Build an Anthropic-shaped `429` or `200` response carrying unified limit
/// headers for `5h`, `7d`, and optional `overage`.
fn anthropic_unified_response(
    status: u16,
    five_hour: Option<(&str, f64, u64)>,
    seven_day: Option<(&str, f64, u64)>,
    overage_status: Option<&str>,
) -> SimResponse {
    let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
    if let Some((st, util, reset_secs)) = five_hour {
        headers.push(("anthropic-ratelimit-unified-5h-status".into(), st.into()));
        headers.push((
            "anthropic-ratelimit-unified-5h-utilization".into(),
            format!("{util:.2}"),
        ));
        headers.push((
            "anthropic-ratelimit-unified-5h-reset".into(),
            reset_secs.to_string(),
        ));
    }
    if let Some((st, util, reset_secs)) = seven_day {
        headers.push(("anthropic-ratelimit-unified-7d-status".into(), st.into()));
        headers.push((
            "anthropic-ratelimit-unified-7d-utilization".into(),
            format!("{util:.2}"),
        ));
        headers.push((
            "anthropic-ratelimit-unified-7d-reset".into(),
            reset_secs.to_string(),
        ));
    }
    if let Some(st) = overage_status {
        headers.push((
            "anthropic-ratelimit-unified-overage-status".into(),
            st.into(),
        ));
    }
    let body = if status == 429 {
        r#"{"type":"error","error":{"type":"rate_limit_error","message":"usage limit reached"}}"#
            .as_bytes()
            .to_vec()
    } else {
        PROVIDER_BODY.as_bytes().to_vec()
    };
    SimResponse {
        status,
        headers,
        body,
    }
}

/// Regression test for stale `LimitBook` holds blocking rollover after early
/// recovery (`issues/2026-12-15-limit-book-stale-limited-until-blocks-rollover-after-early-recovery.org`):
///
/// 1. `alpha` hits a `429` with a 5-hour and 3-day weekly reset; `/status`
///    reports `alpha` held until the 3-day reset.
/// 2. Headerless `200 OK` answers on non-inference endpoints
///    (`/api/event_logging/v2/batch`, `/api/oauth/profile`) do NOT clear the
///    hold.
/// 3. Partial recovery (`5h` allowed, `7d` still rejected) does NOT over-clear
///    the 3-day hold.
/// 4. Inference `200 OK` with `5h` and `7d` allowed and `overage=rejected`
///    clears `alpha`'s `limited_until_ms` in `/status`.
/// 5. Active session on `beta` hits `429` -> rolls over onto recovered `alpha`
///    with `200 OK` and zero `no_permitted_alternate` passed-on `429`s.
/// 6. Subsequent session still bound to `beta` is pre-switched by
///    `skip_known_limited` onto `alpha` with zero upstream attempts on `beta`.
#[tokio::test]
async fn early_limit_recovery_clears_stale_hold_and_restores_rollover() {
    let mut log = TestLog::new("early_limit_recovery_clears_stale_hold_and_restores_rollover");
    let work = tempfile::tempdir().expect("tempdir");

    #[derive(Clone, Copy)]
    enum AlphaMode {
        LimitedBoth,
        PartialRecovery,
        FullRecovery,
    }

    struct RecoveryScript {
        alpha_mode: AlphaMode,
        beta_limited: bool,
        five_hour_reset: u64,
        three_day_reset: u64,
    }

    let now_secs = unix_now_secs();
    let script = Arc::new(Mutex::new(RecoveryScript {
        alpha_mode: AlphaMode::LimitedBoth,
        beta_limited: false,
        five_hour_reset: now_secs + 5 * 3600,
        three_day_reset: now_secs + 3 * 86_400,
    }));

    let responder_script = script.clone();
    let responder: Responder = Arc::new(move |request: &ObservedRequest| {
        let account = account_of(&request.header_values("x-api-key").concat());
        let state = responder_script.lock().expect("script");
        let target = request.target();
        if target != "/v1/messages" {
            // Non-inference endpoint: headerless 200 OK.
            return SimResponse::ok();
        }
        match account.as_str() {
            "alpha" => match state.alpha_mode {
                AlphaMode::LimitedBoth => anthropic_unified_response(
                    429,
                    Some(("rejected", 1.0, state.five_hour_reset)),
                    Some(("rejected", 1.0, state.three_day_reset)),
                    Some("rejected"),
                ),
                AlphaMode::PartialRecovery => anthropic_unified_response(
                    200,
                    Some(("allowed", 0.10, state.five_hour_reset)),
                    Some(("rejected", 1.0, state.three_day_reset)),
                    Some("rejected"),
                ),
                AlphaMode::FullRecovery => anthropic_unified_response(
                    200,
                    Some(("allowed", 0.10, state.five_hour_reset)),
                    Some(("allowed", 0.54, state.three_day_reset)),
                    Some("rejected"),
                ),
            },
            "beta" if state.beta_limited => anthropic_unified_response(
                429,
                Some(("rejected", 1.0, state.five_hour_reset)),
                Some(("allowed", 0.20, state.three_day_reset)),
                Some("rejected"),
            ),
            _ => SimResponse::ok(),
        }
    });

    let mut provider = ProviderSim::start_with(work.path(), responder).await;
    let mut setup = setup_with(work.path(), &provider, &["alpha", "beta"], "").await;
    enable_admin_surface(&mut setup, work.path());
    let proxy = setup.start(&mut log, "early-recovery").await;
    let ca_pem = setup.ca_pem();

    // Named session on `alpha` to drive `alpha` directly; two unnamed sessions
    // bound to `beta` (policy permits both `alpha` and `beta`).
    let alpha_named = open(
        &proxy,
        &ca_pem,
        serde_json::json!({
            "ah_session_id": "recovery-alpha-named",
            "agent": "claude",
            "account": "alpha",
        }),
    )
    .await;
    let beta_active = open(
        &proxy,
        &ca_pem,
        ranked_session(
            "recovery-beta-1",
            "claude",
            &["alpha", "beta"],
            &["beta"],
            None,
        ),
    )
    .await;
    let beta_subsequent = open(
        &proxy,
        &ca_pem,
        ranked_session(
            "recovery-beta-2",
            "claude",
            &["alpha", "beta"],
            &["beta"],
            None,
        ),
    )
    .await;
    log.check(
        alpha_named.account() == "alpha"
            && beta_active.account() == "beta"
            && beta_subsequent.account() == "beta",
        format!(
            "initial bindings: alpha={}, beta1={}, beta2={}",
            alpha_named.account(),
            beta_active.account(),
            beta_subsequent.account()
        ),
    );

    // ---- 1. alpha gets 429 with 5h + 3d weekly reset ----
    let resp = call(&proxy, &ca_pem, &alpha_named.auth()).await;
    log.check(resp.status == 429, "named alpha session sees 429");
    let _ = served_accounts(&mut provider);
    let (status, _) = admin_documents(&mut log, &proxy, &ca_pem).await;
    let alpha_until = status_limited_until_ms(&status, "claude", "alpha");
    let expected_3d_ms = (script.lock().expect("script").three_day_reset * 1000) as i64;
    log.check(
        alpha_until == Some(expected_3d_ms),
        format!("alpha held until 3-day weekly reset ({expected_3d_ms}), got {alpha_until:?}"),
    );

    // ---- 2. headerless non-inference 200 OKs MUST NOT clear alpha's hold ----
    for (method, path, body) in [
        ("POST", "/api/event_logging/v2/batch", "{}"),
        ("GET", "/api/oauth/profile", ""),
        ("GET", "/v1/models", ""),
    ] {
        let non_inf = call_path(&proxy, &ca_pem, &alpha_named.auth(), method, path, body).await;
        log.check(
            non_inf.status == 200,
            format!(
                "non-inference {method} {path} returned 200, got {}",
                non_inf.status
            ),
        );
    }
    let _ = served_accounts(&mut provider);
    let (status, _) = admin_documents(&mut log, &proxy, &ca_pem).await;
    log.check(
        status_limited_until_ms(&status, "claude", "alpha") == Some(expected_3d_ms),
        format!(
            "non-inference 200 OKs did not clear alpha's hold: {:?}",
            status_limited_until_ms(&status, "claude", "alpha")
        ),
    );

    // ---- 3. partial recovery (5h allowed, 7d still rejected) does NOT clear ----
    script.lock().expect("script").alpha_mode = AlphaMode::PartialRecovery;
    let partial = call(&proxy, &ca_pem, &alpha_named.auth()).await;
    log.check(
        partial.status == 200,
        "partial recovery request returned 200",
    );
    let _ = served_accounts(&mut provider);
    let (status, _) = admin_documents(&mut log, &proxy, &ca_pem).await;
    log.check(
        status_limited_until_ms(&status, "claude", "alpha") == Some(expected_3d_ms),
        format!(
            "partial recovery kept alpha held until 7d reset: {:?}",
            status_limited_until_ms(&status, "claude", "alpha")
        ),
    );

    // ---- 4. full recovery (5h + 7d allowed, overage=rejected) clears hold ----
    script.lock().expect("script").alpha_mode = AlphaMode::FullRecovery;
    let recovered = call(&proxy, &ca_pem, &alpha_named.auth()).await;
    log.check(
        recovered.status == 200,
        "full recovery request returned 200",
    );
    let _ = served_accounts(&mut provider);
    let (status, _) = admin_documents(&mut log, &proxy, &ca_pem).await;
    log.check(
        status_limited_until_ms(&status, "claude", "alpha").is_none(),
        format!(
            "full recovery cleared alpha's limited_until_ms (ignoring overage=rejected): {:?}",
            status_limited_until_ms(&status, "claude", "alpha")
        ),
    );

    // ---- 5. beta hits 429 -> active session rolls over onto recovered alpha ----
    script.lock().expect("script").beta_limited = true;
    let rolled = call(&proxy, &ca_pem, &beta_active.auth()).await;
    log.check(
        rolled.status == 200,
        format!(
            "beta session rolled over onto recovered alpha with 200 OK, got {}",
            rolled.status
        ),
    );
    let served = served_accounts(&mut provider);
    log.check(
        served == vec!["beta".to_string(), "alpha".to_string()],
        format!("provider saw beta 429 then rollover onto alpha: {served:?}"),
    );
    let (status, metrics) = admin_documents(&mut log, &proxy, &ca_pem).await;
    let passed_on = status["switching"]["passed_on"].as_array().cloned().unwrap_or_default();
    log.check(
        !passed_on.iter().any(|entry| entry["cause"] == "no_permitted_alternate"),
        format!(
            "zero no_permitted_alternate 429s passed on (only step 1's named 429): {}",
            status["switching"]
        ),
    );
    log.check(
        !metrics.contains("no_permitted_alternate"),
        "zero no_permitted_alternate samples in /metrics",
    );

    // ---- 6. skip_known_limited pre-switches subsequent session onto alpha ----
    let preswitched = call(&proxy, &ca_pem, &beta_subsequent.auth()).await;
    log.check(
        preswitched.status == 200,
        format!(
            "subsequent beta session pre-switched to alpha with 200 OK, got {}",
            preswitched.status
        ),
    );
    let served = served_accounts(&mut provider);
    log.check(
        served == vec!["alpha".to_string()],
        format!("skip_known_limited sent zero requests to beta: {served:?}"),
    );
    log.check(
        events_of(&setup, &beta_subsequent.id()).contains("\"known_limited\""),
        "subsequent session recorded known_limited switch",
    );
}

/// Concurrency barrier regression test: a slow in-flight `200 OK` whose
/// upstream request started BEFORE a fast `429` was recorded finishes
/// afterward with `allowed` headers and MUST NOT clear the newer `429` hold.
/// A subsequent fresh `200 OK` started after the `429` DOES clear the hold
/// (vacuity guard).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn out_of_order_slow_200_does_not_clear_newer_429_hold() {
    let mut log = TestLog::new("out_of_order_slow_200_does_not_clear_newer_429_hold");
    let work = tempfile::tempdir().expect("tempdir");

    #[derive(Default)]
    struct BarrierState {
        slow_arrived: bool,
        release_slow: bool,
    }

    let barrier = Arc::new((
        Mutex::new(BarrierState::default()),
        std::sync::Condvar::new(),
    ));
    let now_secs = unix_now_secs();
    let five_hour_reset = now_secs + 5 * 3600;
    let three_day_reset = now_secs + 3 * 86_400;

    let responder_barrier = barrier.clone();
    let responder: Responder = Arc::new(move |request: &ObservedRequest| {
        let body = String::from_utf8_lossy(&request.body);
        if body.contains("slow-200") {
            tokio::task::block_in_place(|| {
                let (lock, cvar) = &*responder_barrier;
                let mut state = lock.lock().expect("barrier lock");
                state.slow_arrived = true;
                cvar.notify_all();
                let (guard, timeout) = cvar
                    .wait_timeout_while(state, Duration::from_secs(15), |s| !s.release_slow)
                    .expect("barrier wait");
                assert!(
                    !timeout.timed_out(),
                    "timed out waiting to release slow-200"
                );
                drop(guard);
            });
            return anthropic_unified_response(
                200,
                Some(("allowed", 0.10, five_hour_reset)),
                Some(("allowed", 0.20, three_day_reset)),
                Some("rejected"),
            );
        }
        if body.contains("fast-429") {
            return anthropic_unified_response(
                429,
                Some(("rejected", 1.0, five_hour_reset)),
                Some(("rejected", 1.0, three_day_reset)),
                Some("rejected"),
            );
        }
        anthropic_unified_response(
            200,
            Some(("allowed", 0.10, five_hour_reset)),
            Some(("allowed", 0.20, three_day_reset)),
            Some("rejected"),
        )
    });

    let provider = ProviderSim::start_with(work.path(), responder).await;
    let mut setup = setup_with(work.path(), &provider, &["alpha", "beta"], "").await;
    enable_admin_surface(&mut setup, work.path());
    let proxy = setup.start(&mut log, "concurrency-barrier").await;
    let ca_pem = setup.ca_pem();

    let slow_session = open(
        &proxy,
        &ca_pem,
        serde_json::json!({
            "ah_session_id": "barrier-slow",
            "agent": "claude",
            "account": "alpha",
        }),
    )
    .await;
    let fast_session = open(
        &proxy,
        &ca_pem,
        serde_json::json!({
            "ah_session_id": "barrier-fast",
            "agent": "claude",
            "account": "alpha",
        }),
    )
    .await;

    // ---- 1. Start slow-200 and wait until the provider has received it ----
    let slow_addr = proxy.addr();
    let slow_ca = ca_pem.clone();
    let slow_auth = slow_session.auth();
    let slow_task = tokio::spawn(async move {
        let body = r#"{"model":"test-model","messages":[{"role":"user","content":"slow-200"}]}"#;
        let request = format!(
            "POST /p/{PROVIDER_HOST}/v1/messages HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\ncontent-type: application/json\r\nProxy-Authorization: {slow_auth}\r\nx-api-key: {PLACEHOLDER}\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        fetch(slow_addr, &slow_ca, &request).await
    });

    tokio::task::block_in_place(|| {
        let (lock, cvar) = &*barrier;
        let state = lock.lock().expect("barrier lock");
        let (_guard, timeout) = cvar
            .wait_timeout_while(state, Duration::from_secs(15), |s| !s.slow_arrived)
            .expect("wait slow_arrived");
        assert!(
            !timeout.timed_out(),
            "timed out waiting for slow-200 to arrive"
        );
    });

    // ---- 2. Send fast-429 while slow-200 is still in flight ----
    let fast_body = r#"{"model":"test-model","messages":[{"role":"user","content":"fast-429"}]}"#;
    let fast_resp = call_path(
        &proxy,
        &ca_pem,
        &fast_session.auth(),
        "POST",
        "/v1/messages",
        fast_body,
    )
    .await;
    log.check(fast_resp.status == 429, "fast-429 received 429");
    let (status, _) = admin_documents(&mut log, &proxy, &ca_pem).await;
    let expected_3d_ms = (three_day_reset * 1000) as i64;
    log.check(
        status_limited_until_ms(&status, "claude", "alpha") == Some(expected_3d_ms),
        format!(
            "fast-429 established 3-day hold: {:?}",
            status_limited_until_ms(&status, "claude", "alpha")
        ),
    );

    // ---- 3. Release slow-200 and verify it does NOT clear the newer 429 hold ----
    {
        let (lock, cvar) = &*barrier;
        let mut state = lock.lock().expect("barrier lock");
        state.release_slow = true;
        cvar.notify_all();
    }
    let slow_resp = slow_task.await.expect("slow task joined");
    log.check(slow_resp.status == 200, "slow-200 completed with 200 OK");

    let (status, _) = admin_documents(&mut log, &proxy, &ca_pem).await;
    log.check(
        status_limited_until_ms(&status, "claude", "alpha") == Some(expected_3d_ms),
        format!(
            "out-of-order slow-200 MUST NOT clear the newer 429 hold: {:?}",
            status_limited_until_ms(&status, "claude", "alpha")
        ),
    );

    // ---- 4. Vacuity guard: a fresh 200 OK started after the 429 DOES clear it ----
    let fresh_body = r#"{"model":"test-model","messages":[{"role":"user","content":"fresh-200"}]}"#;
    let fresh_resp = call_path(
        &proxy,
        &ca_pem,
        &fast_session.auth(),
        "POST",
        "/v1/messages",
        fresh_body,
    )
    .await;
    log.check(fresh_resp.status == 200, "fresh-200 completed with 200 OK");
    let (status, _) = admin_documents(&mut log, &proxy, &ca_pem).await;
    log.check(
        status_limited_until_ms(&status, "claude", "alpha").is_none(),
        format!(
            "fresh 200 OK started after the 429 cleared the hold: {:?}",
            status_limited_until_ms(&status, "claude", "alpha")
        ),
    );
}
