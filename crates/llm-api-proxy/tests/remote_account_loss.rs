// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Decision Q118 (`specs/Remote-LLM-Proxy-Account-Selection.md` § Which
//! account a session gets, `specs/LLM-Request-Capture.md` LRC-AREQ5): a
//! capture session whose account the operator removed from the proxy host's
//! pool, or made inactive, keeps serving its agent on another account, and
//! a relay whose capture-session requests are refused passes the proxy's
//! refusal on and backs off.
//!
//! Regression for the fleet incident of 2026-11-08
//! (`issues/2026-11-08-a-session-bound-to-a-removed-account-is-refused-until-its-agent-is-relaunched.org`):
//! after three accounts were removed, every `CONNECT` of the sessions bound
//! to them was refused `403` `remote_proxy_account_not_found` until each
//! agent was relaunched.
//!
//! Each test runs the real `llm-api-proxy serve-remote` process (its own
//! state directory and CA, a temporary `ah-credentials` registry of fake
//! keys) and the production device relay (`DeviceRelay`, in process, as
//! `ah` runs a guest's) in front of it. Accounts are removed and made
//! inactive in that registry the way `ah credentials remove` and a status
//! change write it, while the proxy runs.
//!
//! # Mocks
//!
//! - **Simulated provider.** A loopback HTTPS server (throwaway CA) that
//!   `serve-remote` routes `api.anthropic.com` to and that records each
//!   request, so a test can tell which account's key was presented.
//!   Justification: external determinism, no metered or credentialed calls.
//! - **Static device-token verifier** (`--device-tokens`): the
//!   server-introspection verifier is not what is under test.
//! - **The registry is edited, not driven through `ah`.** An account is
//!   removed with the same `ah_credentials::AccountRegistry` calls that
//!   `ah credentials remove` makes for an account the vault does not hold
//!   (`remove_account` in `crates/ah-cli/src/credentials/commands.rs`:
//!   `remove_account_by_name_and_agent`, `save`, then both key files), and
//!   made inactive the way the CLI rewrites an account's status (`ah
//!   credentials verify`: take the entry out, set `status`, add it back,
//!   `save`; there is no `ah credentials disable`). Justification: `ah` is
//!   built by `ah-cli`, which depends on this crate, so this crate's tests
//!   cannot build or link it, and that command's remaining steps (the
//!   login-mailbox revoke, the vault tombstone) need a mail server and a
//!   vault that play no part in what the proxy reads. The proxy sees only
//!   the registry file and the key files, which are written by the same
//!   library code.
//! - **No agent process.** The test speaks the agent's side of the relay
//!   (`CONNECT`, then TLS and one request in the tunnel). Justification: the
//!   property under test is what the relay and the proxy answer, which a
//!   real agent CLI would only hide behind its own retries.
//!
//! Every key and token here is a fake test value.

#![cfg(unix)]

#[path = "support/remote_proxy.rs"]
mod support;

use ah_credentials::{AccountStatus, AgentSoftware};
use llm_api_proxy::remote::relay::{
    CaptureSessionReplay, DeviceRelay, RelayCredential, RelayHandle, RelayTarget, ReopenBackoff,
};
use llm_api_proxy::remote::relay_log::TUNNEL_LOG_FILE_NAME;
use serde_json::Value;
use support::*;

/// The second Claude account of the proxy host, and its fake key.
const SECOND_ACCOUNT: &str = "second-claude";
const SECOND_KEY: &str = "sk-ant-api03-fake-proxy-host-second-claude-key";

/// The capture-session request of the launch every test runs.
fn launch_request() -> Value {
    serde_json::json!({ "ah_session_id": "account-loss-session", "agent": "claude" })
}

/// A relay serving in front of the proxy, presenting `capture_session_id`.
struct Relay {
    addr: SocketAddr,
    log_path: PathBuf,
    _handle: RelayHandle,
}

impl Relay {
    async fn start(
        proxy: &ProxyProcess,
        ca_pem: &str,
        capture_session_id: &str,
        replay: Option<CaptureSessionReplay>,
        dir: &Path,
    ) -> Self {
        let mut credential =
            RelayCredential::new(capture_session_id.to_string(), VALID_TOKEN.into())
                .expect("credential");
        if let Some(replay) = replay {
            credential = credential.with_capture_session_replay(replay);
        }
        let url = ah_config_types::llm_proxy::LlmProxyUrl::parse(&format!(
            "https://{PUBLIC_NAME}:{}",
            proxy.addr().port()
        ))
        .expect("proxy URL");
        let relay = DeviceRelay::bind(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            RelayTarget {
                url,
                ca_pem: ca_pem.to_string(),
                credential,
                dial: None,
            },
            &[] as &[&str],
        )
        .await
        .expect("bind the relay");
        std::fs::create_dir_all(dir).expect("relay dir");
        let log_path = dir.join(TUNNEL_LOG_FILE_NAME);
        relay.tunnel_log().open_file(&log_path).expect("tunnel log file");
        let addr = relay.local_addr().expect("relay address");
        let handle = relay.spawn().expect("serve the relay");
        Self {
            addr,
            log_path,
            _handle: handle,
        }
    }

    fn lines(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn reopen_lines(&self) -> Vec<Value> {
        self.lines()
            .into_iter()
            .filter(|line| {
                line["outcome"]
                    .as_str()
                    .is_some_and(|outcome| outcome.starts_with("capture_session_reopen"))
            })
            .collect()
    }
}

/// What the agent got for one provider request through the relay.
#[derive(Debug)]
struct Answer {
    /// The `CONNECT`'s status.
    connect: u16,
    /// The refusal's JSON body, when the `CONNECT` was refused.
    refusal: Value,
    /// The provider's status, when the tunnel opened.
    provider: Option<u16>,
}

impl Answer {
    fn code(&self) -> &str {
        self.refusal["error"].as_str().unwrap_or_default()
    }
}

/// One provider request through the relay at `relay`, on a `CONNECT` of its
/// own, as an agent sends it.
async fn request(relay: SocketAddr, ca_pem: &str) -> Answer {
    let mut stream = TcpStream::connect(relay).await.expect("connect to the relay");
    let connect =
        format!("CONNECT {PROVIDER_HOST}:443 HTTP/1.1\r\nHost: {PROVIDER_HOST}:443\r\n\r\n");
    stream.write_all(connect.as_bytes()).await.expect("send CONNECT");
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") && head.len() < 16 * 1024 {
        match timeout(STEP_TIMEOUT, stream.read(&mut byte)).await {
            Ok(Ok(1)) => head.push(byte[0]),
            _ => break,
        }
    }
    let head = String::from_utf8_lossy(&head).to_string();
    let connect = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    if connect != 200 {
        let mut body = Vec::new();
        let _ = timeout(STEP_TIMEOUT, stream.read_to_end(&mut body)).await;
        return Answer {
            connect,
            refusal: serde_json::from_slice(&body).unwrap_or(Value::Null),
            provider: None,
        };
    }
    let mut tls = tunnel_tls(stream, ca_pem, PROVIDER_HOST).await.expect("TLS in the tunnel");
    let response = exchange(&mut tls, intercepted_post("{}").as_bytes()).await;
    Answer {
        connect,
        refusal: Value::Null,
        provider: Some(response.status),
    }
}

/// The account events of a capture session (`events.jsonl`).
fn events(setup: &ProxySetup, capture_session_id: &str) -> Vec<Value> {
    std::fs::read_to_string(
        setup
            .state_dir
            .join("capture-sessions")
            .join(capture_session_id)
            .join("events.jsonl"),
    )
    .unwrap_or_default()
    .lines()
    .filter_map(|line| serde_json::from_str(line).ok())
    .collect()
}

/// The capture session's stored record (`session.json`).
fn record(setup: &ProxySetup, capture_session_id: &str) -> Value {
    std::fs::read_to_string(
        setup
            .state_dir
            .join("capture-sessions")
            .join(capture_session_id)
            .join("session.json"),
    )
    .ok()
    .and_then(|text| serde_json::from_str(&text).ok())
    .unwrap_or(Value::Null)
}

/// How a test takes the session's account out of the pool.
#[derive(Debug, Clone, Copy)]
enum Loss {
    /// `ah credentials remove`.
    Removed,
    /// The registry records it inactive.
    Inactive,
}

impl Loss {
    async fn apply(self, setup: &ProxySetup, account: &str) {
        match self {
            Self::Removed => setup.remove_account(AgentSoftware::Claude, account).await,
            Self::Inactive => {
                setup
                    .set_account_status(AgentSoftware::Claude, account, AccountStatus::Inactive)
                    .await;
            }
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Self::Removed => "account_removed",
            Self::Inactive => "account_inactive",
        }
    }
}

/// A proxy host with two Claude accounts (the default one first), and a
/// capture session opened for the launch with `request`.
async fn two_accounts(
    work: &Path,
    provider: &ProviderSim,
    request: &Value,
    log: &mut TestLog,
) -> (ProxySetup, ProxyProcess, String) {
    let setup = ProxySetup::new(work).await.with_provider(provider);
    setup
        .add_account(
            AgentSoftware::Claude,
            SECOND_ACCOUNT,
            serde_json::json!({ "ANTHROPIC_API_KEY": SECOND_KEY }),
        )
        .await;
    let proxy = setup.start(log, "account-loss").await;
    let opened = open_capture_session(proxy.addr(), &setup.ca_pem(), VALID_TOKEN, request).await;
    log.check(
        opened.status == 201,
        format!("capture session opened: {}", opened.body_text()),
    );
    let body: Value = serde_json::from_slice(&opened.body).unwrap_or(Value::Null);
    log.check(
        body["account"] == HOST_CLAUDE_ACCOUNT,
        format!("the session is bound to the default account: {body}"),
    );
    (setup, proxy, capture_session_id(&opened))
}

/// Scenarios 1 and 2: an unnamed session whose account is `loss`-ed while
/// its agent runs is served on the next request, on the other account, on
/// the same capture session (the relay does not re-register), and the
/// proxy records the switch with its reason.
async fn an_unnamed_session_moves_off(loss: Loss) {
    let mut log = TestLog::new(&format!("an_unnamed_session_moves_off_{}", loss.reason()));
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let (setup, proxy, session) =
        two_accounts(work.path(), &provider, &launch_request(), &mut log).await;
    let ca_pem = setup.ca_pem();
    let replay = CaptureSessionReplay::new(&launch_request(), None).expect("replay");
    let relay = Relay::start(
        &proxy,
        &ca_pem,
        &session,
        Some(replay),
        &work.path().join("relay"),
    )
    .await;

    // ---- served on the account it was bound to ----
    let first = request(relay.addr, &ca_pem).await;
    log.check(
        first.connect == 200 && first.provider == Some(200),
        format!("the first request is served: {first:?}"),
    );
    let seen = provider.next_request(&mut log).await.header_values("x-api-key");
    log.check(
        seen == vec![HOST_CLAUDE_KEY.to_string()],
        "the provider saw the default account's key",
    );

    // ---- the operator takes the account out of the pool ----
    loss.apply(&setup, HOST_CLAUDE_ACCOUNT).await;

    // ---- the next request is served on the other account ----
    let next = request(relay.addr, &ca_pem).await;
    log.check(
        next.connect == 200 && next.provider == Some(200),
        format!("the request after the {loss:?} account is served: {next:?}"),
    );
    let seen = provider.next_request(&mut log).await.header_values("x-api-key");
    log.check(
        seen == vec![SECOND_KEY.to_string()],
        "the provider saw the other account's key",
    );
    let again = request(relay.addr, &ca_pem).await;
    log.check(
        again.connect == 200 && again.provider == Some(200),
        format!("and the one after it: {again:?}"),
    );
    provider.next_request(&mut log).await;

    log.check(
        relay.reopen_lines().is_empty(),
        format!("the relay did not re-register: {:?}", relay.lines()),
    );
    let stored = record(&setup, &session);
    log.check(
        stored["account"] == SECOND_ACCOUNT,
        format!("the session is re-bound durably: {stored}"),
    );
    let switches: Vec<Value> = events(&setup, &session)
        .into_iter()
        .filter(|event| event["event"] == "account_switched")
        .collect();
    log.check(
        switches.len() == 1
            && switches[0]["account"] == SECOND_ACCOUNT
            && switches[0]["from_account"] == HOST_CLAUDE_ACCOUNT
            && switches[0]["reason"] == loss.reason(),
        format!(
            "one account_switched event with reason {}: {switches:?}",
            loss.reason()
        ),
    );
    let output = proxy.output();
    log.check(
        output.lines().any(|line| {
            line.contains("capture session account event")
                && line.contains("account_switched")
                && line.contains(loss.reason())
        }),
        "the proxy's log names the switch and its reason",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unnamed_session_moves_off_a_removed_account() {
    an_unnamed_session_moves_off(Loss::Removed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unnamed_session_moves_off_an_inactive_account() {
    an_unnamed_session_moves_off(Loss::Inactive).await;
}

/// Scenario 3: a session launched with `--account` is never moved
/// (§ Which account a session gets, step 1): once its account is removed
/// every request is refused `403` `remote_proxy_account_not_found`, nothing
/// reaches the provider, and the relay does not re-register for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_named_session_keeps_its_account_and_its_refusal() {
    let mut log = TestLog::new("a_named_session_keeps_its_account_and_its_refusal");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let named = serde_json::json!({
        "ah_session_id": "account-loss-session",
        "agent": "claude",
        "account": HOST_CLAUDE_ACCOUNT,
    });
    let (setup, proxy, session) = two_accounts(work.path(), &provider, &named, &mut log).await;
    let ca_pem = setup.ca_pem();
    let replay = CaptureSessionReplay::new(&named, None).expect("replay");
    let relay = Relay::start(
        &proxy,
        &ca_pem,
        &session,
        Some(replay),
        &work.path().join("relay"),
    )
    .await;
    let first = request(relay.addr, &ca_pem).await;
    log.check(
        first.provider == Some(200),
        format!("served first: {first:?}"),
    );
    provider.next_request(&mut log).await;

    setup.remove_account(AgentSoftware::Claude, HOST_CLAUDE_ACCOUNT).await;
    for _ in 0..2 {
        let refused = request(relay.addr, &ca_pem).await;
        log.check(
            refused.connect == 403 && refused.code() == "remote_proxy_account_not_found",
            format!("refused with the named account's own cause: {refused:?}"),
        );
    }
    log.check(provider.drain().is_empty(), "nothing reached the provider");
    log.check(
        record(&setup, &session)["account"] == HOST_CLAUDE_ACCOUNT,
        "the session is still bound to the named account",
    );
    log.check(
        !events(&setup, &session)
            .iter()
            .any(|event| event["event"] == "account_switched"),
        "no switch was recorded",
    );
    log.check(
        relay.reopen_lines().is_empty(),
        format!("the relay did not re-register: {:?}", relay.lines()),
    );
}

/// When the relay sent each of its failed capture-session requests, in
/// milliseconds from the first.
///
/// This is the line's `sent`, not its `time`: the relay counts the wait
/// before its next request from when it sent the last one, while `time` is
/// written once the proxy has answered, so on a loaded host a slow answer
/// would make one gap of `time` look long and the next one short
/// (LRC-AREQ5 of `specs/LLM-Request-Capture.md`).
fn failed_request_offsets(relay: &Relay) -> Vec<i64> {
    let sent: Vec<chrono::DateTime<chrono::Utc>> = relay
        .reopen_lines()
        .iter()
        .filter(|line| line["outcome"] == "capture_session_reopen_failed")
        .map(|line| {
            line["sent"]
                .as_str()
                .and_then(|sent| sent.parse().ok())
                .unwrap_or_else(|| panic!("a capture-session request line without `sent`: {line}"))
        })
        .collect();
    sent.iter().map(|at| (*at - sent[0]).num_milliseconds()).collect()
}

/// Send requests through `relay` every 25 ms until it has made `failed`
/// failed capture-session requests in all, or for at most `within`; every
/// answer.
///
/// Stopping on the count rather than after a fixed time keeps a load-delayed
/// last request from dropping the count: the spacing, not the count in a
/// window, is what the caller checks.
async fn keep_requesting(
    relay: &Relay,
    ca_pem: &str,
    failed: usize,
    within: Duration,
) -> Vec<Answer> {
    let until = tokio::time::Instant::now() + within;
    let mut answers = Vec::new();
    while failed_request_offsets(relay).len() < failed && tokio::time::Instant::now() < until {
        answers.push(request(relay.addr, ca_pem).await);
        sleep(Duration::from_millis(25)).await;
    }
    answers
}

/// Scenario 4: no account is left.
///
/// 1. An unnamed session whose only account is removed is refused `403`
///    `remote_proxy_no_account`, naming the account it lost.
/// 2. A relay whose session the proxy closed asks for a new one, which no
///    account can serve: the agent gets the proxy's refusal of that request
///    (`remote_proxy_no_account`), not the closed session's, for every
///    tunnel; the relay's requests are spaced by its back-off, the first
///    wait doubling to the longest (0.4 s, 0.8 s, 1.6 s, 1.6 s here, in
///    place of 10 s to 5 min).
/// 3. With an account back, the next request opens a session and the agent
///    is served; the next failure waits the first wait again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_no_account_left_the_agent_is_told_and_the_relay_backs_off() {
    let mut log = TestLog::new("with_no_account_left_the_agent_is_told_and_the_relay_backs_off");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let mut setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    // One session per device, so opening another closes the relay's.
    setup
        .extra_args
        .extend(["--capture-sessions-per-device".to_string(), "1".to_string()]);
    let proxy = setup.start(&mut log, "no-account").await;
    let ca_pem = setup.ca_pem();
    let open = |request: Value| {
        let ca_pem = ca_pem.clone();
        let addr = proxy.addr();
        async move {
            let opened = open_capture_session(addr, &ca_pem, VALID_TOKEN, &request).await;
            assert_eq!(opened.status, 201, "{}", opened.body_text());
            capture_session_id(&opened)
        }
    };
    let backoff = ReopenBackoff {
        first: Duration::from_millis(400),
        longest: Duration::from_millis(1600),
    };

    // ---- 1. the only account of an unnamed session is removed ----
    let lone = open(serde_json::json!({ "ah_session_id": "lone", "agent": "claude" })).await;
    let lone_relay = Relay::start(&proxy, &ca_pem, &lone, None, &work.path().join("lone")).await;
    log.check(
        request(lone_relay.addr, &ca_pem).await.provider == Some(200),
        "the lone session is served",
    );
    provider.next_request(&mut log).await;
    setup.remove_account(AgentSoftware::Claude, HOST_CLAUDE_ACCOUNT).await;
    let refused = request(lone_relay.addr, &ca_pem).await;
    let message = refused.refusal["message"].as_str().unwrap_or_default();
    log.check(
        refused.connect == 403
            && refused.code() == "remote_proxy_no_account"
            && message.contains(HOST_CLAUDE_ACCOUNT)
            && message.contains("was removed"),
        format!("refused with the named cause: {refused:?}"),
    );

    // ---- 2. a relay whose session was closed, and no account ----
    setup
        .add_account(
            AgentSoftware::Claude,
            HOST_CLAUDE_ACCOUNT,
            serde_json::json!({ "ANTHROPIC_API_KEY": HOST_CLAUDE_KEY }),
        )
        .await;
    let session = open(launch_request()).await;
    let replay = CaptureSessionReplay::new(&launch_request(), None)
        .expect("replay")
        .with_backoff(backoff);
    let relay = Relay::start(
        &proxy,
        &ca_pem,
        &session,
        Some(replay),
        &work.path().join("relay"),
    )
    .await;
    log.check(
        request(relay.addr, &ca_pem).await.provider == Some(200),
        "the relay's session is served",
    );
    provider.next_request(&mut log).await;
    open(serde_json::json!({ "ah_session_id": "another-launch", "agent": "claude" })).await;
    setup.remove_account(AgentSoftware::Claude, HOST_CLAUDE_ACCOUNT).await;

    // Five requests, at 0, 0.4, 1.2, 2.8 and 4.4 s; 15 s is room for a
    // loaded host, not part of what is checked.
    let answers = keep_requesting(&relay, &ca_pem, 5, Duration::from_secs(15)).await;
    log.line(format!(
        "{} answers; tunnel log: {:?}",
        answers.len(),
        relay.lines()
    ));
    log.check(
        answers.len() > 20
            && answers
                .iter()
                .all(|answer| answer.connect == 403 && answer.code() == "remote_proxy_no_account"),
        format!(
            "every tunnel got the proxy's refusal of the relay's request: {:?}",
            answers.iter().map(Answer::code).collect::<Vec<_>>()
        ),
    );
    log.check(provider.drain().is_empty(), "nothing reached the provider");
    let offsets = failed_request_offsets(&relay);
    log.line(format!("failed capture-session requests at {offsets:?} ms"));
    // Each gap is at least its wait (less 5 ms: `sent` is rounded to the
    // millisecond and read just after the relay's own clock) and at most
    // 0.6 s more (the next tunnel to reach the relay after the wait). A
    // fixed first wait makes every gap 0.4 s, a wait that does not stop at
    // the longest makes the last 3.2 s, and a relay that asks more often
    // makes a gap shorter than its wait.
    let gaps: Vec<i64> = offsets.windows(2).map(|pair| pair[1] - pair[0]).collect();
    let expected = [400, 800, 1600, 1600];
    log.check(
        offsets.len() == 5
            && gaps
                .iter()
                .zip(expected)
                .all(|(gap, want)| *gap >= want - 5 && *gap < want + 600),
        format!(
            "five requests that back off ({expected:?} ms apart): at {offsets:?}, gaps {gaps:?}"
        ),
    );
    log.check(
        relay.lines().iter().any(|line| {
            line["outcome"] == "refused"
                && line["status"] == 403
                && line["code"] == "remote_proxy_no_account"
        }) && !relay.lines().iter().any(|line| {
            line["outcome"] == "refused" && line["code"] == "remote_proxy_capture_session_expired"
        }),
        "the tunnel log names the cause the agent got, not the closed session",
    );

    // ---- 3. an account is back: served, and the back-off starts over ----
    setup
        .add_account(
            AgentSoftware::Claude,
            HOST_CLAUDE_ACCOUNT,
            serde_json::json!({ "ANTHROPIC_API_KEY": HOST_CLAUDE_KEY }),
        )
        .await;
    let served = keep_until_served(&relay, &ca_pem, &mut log).await;
    log.check(
        served.provider == Some(200),
        format!("served again: {served:?}"),
    );
    provider.next_request(&mut log).await;
    let reopened = relay
        .reopen_lines()
        .into_iter()
        .filter(|line| line["outcome"] == "capture_session_reopened")
        .count();
    log.check(reopened == 1, "one new session was opened");
    let before = failed_request_offsets(&relay).len();
    open(serde_json::json!({ "ah_session_id": "a-third-launch", "agent": "claude" })).await;
    setup.remove_account(AgentSoftware::Claude, HOST_CLAUDE_ACCOUNT).await;
    // The first request may wait for the success's own first wait. Two
    // requests come within 0.8 s with the reset and within 2 s without it
    // (the longest wait); 15 s is room for a loaded host.
    keep_requesting(&relay, &ca_pem, before + 2, Duration::from_secs(15)).await;
    let offsets = failed_request_offsets(&relay);
    let after: Vec<i64> = offsets[before..].to_vec();
    log.line(format!(
        "failed requests after the reset at {after:?} ms; tunnel log: {:?}",
        relay.lines()
    ));
    log.check(
        after.len() == 2 && after[1] - after[0] >= 395 && after[1] - after[0] < 1000,
        format!("the first failure after a served tunnel waits the first wait again: {after:?}"),
    );
}

/// Requests through `relay` until one is served (at most [`STEP_TIMEOUT`]).
async fn keep_until_served(relay: &Relay, ca_pem: &str, log: &mut TestLog) -> Answer {
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    loop {
        let answer = request(relay.addr, ca_pem).await;
        if answer.connect == 200 || tokio::time::Instant::now() > deadline {
            return answer;
        }
        log.line(format!("not yet served: {}", answer.code()));
        sleep(Duration::from_millis(50)).await;
    }
}
