// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah_llm_proxy_account_tokens_total{agent,account,plan,direction}`: the
//! tokens of each request `serve-remote` served, counted once per request from
//! its usage record, by the window meter's kind, under the priced plan the
//! account's recorded plan tier maps to (milestone M6c of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`;
//! `specs/Remote-LLM-Proxy.md` § Metrics; the fit it feeds is
//! `specs/Credentials-Management.md` § Plan cost, "Mix rescale").
//!
//! The end-to-end tests run the real `llm-api-proxy serve-remote` binary and
//! read its real `/metrics`.
//!
//! # Mocks
//!
//! - **The provider** is the loopback simulator of `tests/support/remote_proxy.rs`,
//!   answering each account's key with a scripted body: the tests need exact,
//!   different usage per token kind and a refusal on cue, which no real
//!   provider gives.
//! - **The hub** (`UsageHub`, the re-post test only) is a loopback HTTP server
//!   that answers device token introspection with the contract's own type and
//!   refuses the first usage post that carries the test's request with a
//!   `503`, then takes every post. The real Agent Harbor server cannot be
//!   made to refuse one post on demand; its handling of re-posts is covered
//!   against the real server in `tests/usage_feed_reposts.rs`. Every other
//!   hub call (limit reports, fingerprint pushes, polls) is answered `503`,
//!   which the proxy retries in the background.
//!
//! Every account name and key here is synthetic.

use std::collections::BTreeMap;
use std::sync::Mutex;

use ah_rest_api_contract::LlmProxyIntrospectionResponse;
use llm_api_proxy::admin::PrometheusText;
use llm_api_proxy::remote::usage_metrics::{
    AccountPlanTier, UNMAPPED_PLAN, UsageCounters, plan_label, render_usage,
};

#[path = "support/remote_proxy.rs"]
mod support;
use support::*;

const ACCOUNT_TOKENS: &str = "ah_llm_proxy_account_tokens_total";
const DIRECTIONS: [&str; 4] = ["input", "output", "cache_read", "cache_creation"];
/// A throwaway admin token (listed by digest in the hashes file).
const ADMIN_TOKEN: &str = "ahadm_test_admin_token_account_tokens";
const SERVICE_TOKEN: &str = "ahps_test_account_tokens_service_token";

/// Account A's usage: every kind present and different, the cache writes in
/// both lifetimes (Anthropic Messages,
/// <https://docs.anthropic.com/en/api/messages>).
const USAGE_A: &str = r#"{"id":"msg_tokens_a","usage":{"input_tokens":100,"cache_read_input_tokens":2000,"cache_creation_input_tokens":300,"cache_creation":{"ephemeral_5m_input_tokens":200,"ephemeral_1h_input_tokens":100},"output_tokens":50}}"#;
/// Account B's usage: no cache at all.
const USAGE_B: &str = r#"{"id":"msg_tokens_b","usage":{"input_tokens":7,"output_tokens":11}}"#;

/// The `direction` -> count map of `account`'s account_tokens_total series
/// (every plan's).
fn directions_of(text: &str, account: &str) -> BTreeMap<String, f64> {
    let mut sums = BTreeMap::new();
    for ((_, direction), count) in series_of(text, account) {
        *sums.entry(direction).or_insert(0.0) += count;
    }
    sums
}

/// The `(plan, direction)` -> count map of `account`'s account_tokens_total
/// series.
fn series_of(text: &str, account: &str) -> BTreeMap<(String, String), f64> {
    text.lines()
        .filter_map(|line| line.strip_prefix(ACCOUNT_TOKENS)?.strip_prefix('{'))
        .filter_map(|rest| rest.split_once("} "))
        .filter_map(|(labels, value)| {
            let labels: BTreeMap<&str, &str> = labels
                .split(',')
                .filter_map(|pair| pair.split_once('='))
                .map(|(name, value)| (name, value.trim_matches('"')))
                .collect();
            (labels.get("account") == Some(&account)).then(|| {
                (
                    (labels["plan"].to_string(), labels["direction"].to_string()),
                    value.parse::<f64>().expect("sample value"),
                )
            })
        })
        .collect()
}

fn expected(counts: [f64; 4]) -> BTreeMap<String, f64> {
    DIRECTIONS
        .iter()
        .zip(counts)
        .map(|(direction, count)| (direction.to_string(), count))
        .collect()
}

fn key_of(account: &str) -> String {
    format!("sk-ant-api03-fake-{account}-tokens-key")
}

/// The provider's answer to each key: `401` while the key's count lasts,
/// else the body set for it.
type Script = Arc<Mutex<BTreeMap<String, (u32, String)>>>;

fn scripted(script: Script) -> Responder {
    Arc::new(move |request: &ObservedRequest| {
        let key = request.header_values("x-api-key").concat();
        let mut script = script.lock().expect("script");
        let json = |status: u16, body: &str| SimResponse {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: body.as_bytes().to_vec(),
        };
        match script.get_mut(&key) {
            Some((failures, _)) if *failures > 0 => {
                *failures -= 1;
                json(
                    401,
                    r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
                )
            }
            Some((_, body)) => json(200, body),
            None => SimResponse::ok(),
        }
    })
}

/// The plan account-A's registry records (`max_5x`, Claude Max); account-B
/// has none.
const PLAN_TIER_A: &str = "max_5x";

/// A proxy over `responder` with Claude accounts `account-A` (the default,
/// on [`PLAN_TIER_A`]) and `account-B` (no plan recorded), its admin surface
/// behind [`ADMIN_TOKEN`], and the verifier options `verifier` (the device
/// token file when `None`).
async fn proxy(
    log: &mut TestLog,
    work: &Path,
    responder: Responder,
    verifier: Option<Vec<String>>,
    name: &str,
) -> (ProxyProcess, String, ProviderSim) {
    let provider = ProviderSim::start_with(work, responder).await;
    let mut setup = ProxySetup::bare(work).with_provider(&provider);
    for account in ["account-A", "account-B"] {
        setup
            .add_account(
                ah_credentials::AgentSoftware::Claude,
                account,
                serde_json::json!({ "ANTHROPIC_API_KEY": key_of(account) }),
            )
            .await;
    }
    setup
        .set_plan_tier(
            ah_credentials::AgentSoftware::Claude,
            "account-A",
            PLAN_TIER_A,
        )
        .await;
    setup.set_default_account("claude", "account-A");
    let hashes = work.join("admin-token-hashes");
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
    setup.token_verifier_args = verifier;
    let process = setup.start(log, name).await;
    let ca_pem = setup.ca_pem();
    (process, ca_pem, provider)
}

async fn scrape(proxy: &ProxyProcess, ca_pem: &str) -> String {
    let request = format!(
        "GET /.well-known/agent-harbor/metrics HTTP/1.1\r\nHost: proxy\r\nAuthorization: {}\r\nConnection: close\r\n\r\n",
        bearer(ADMIN_TOKEN)
    );
    let response = fetch(proxy.addr(), ca_pem, &request).await;
    assert_eq!(response.status, 200, "metrics: {}", response.body_text());
    response.body_text()
}

/// Scrape until `done` holds for the exposition (at most five seconds).
async fn scrape_until(proxy: &ProxyProcess, ca_pem: &str, done: impl Fn(&str) -> bool) -> String {
    let mut text = String::new();
    for _ in 0..50 {
        text = scrape(proxy, ca_pem).await;
        if done(&text) {
            break;
        }
        sleep(Duration::from_millis(100)).await;
    }
    text
}

/// Open a capture session and send one Messages request; the answer.
async fn send_one(proxy: &ProxyProcess, ca_pem: &str, session_id: &str) -> HttpResponse {
    let opened = open_capture_session(
        proxy.addr(),
        ca_pem,
        VALID_TOKEN,
        &serde_json::json!({ "ah_session_id": session_id, "agent": "claude" }),
    )
    .await;
    assert_eq!(opened.status, 201, "{}", opened.body_text());
    let session = basic(&capture_session_id(&opened), VALID_TOKEN);
    fetch(
        proxy.addr(),
        ca_pem,
        &post(
            &format!("/p/{PROVIDER_HOST}/v1/messages"),
            Some(&session),
            r#"{"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}]}"#,
        ),
    )
    .await
}

/// The counter itself: each kind of a served request once, the cache writes
/// of both lifetimes together, every kind of a configured account at 0
/// before its first request, and the family described with no sample.
#[test]
fn account_tokens_count_each_kind_once_per_served_request() {
    let mut log = TestLog::new("account_tokens_count_each_kind_once_per_served_request");
    let render = |counters: &UsageCounters| {
        let mut text = PrometheusText::new();
        render_usage(&mut text, &counters.snapshot());
        text.finish()
    };
    let empty = render(&UsageCounters::default());
    log.check(
        empty.contains(&format!("# TYPE {ACCOUNT_TOKENS} counter")),
        "the family is described with no sample",
    );
    let counters = UsageCounters::default();
    counters.seed_accounts([(ah_domain_types::AgentSoftware::Claude, "work".to_string())]);
    log.check(
        directions_of(&render(&counters), "work") == expected([0.0; 4]),
        "a configured account's four series exist at 0",
    );
    let usage = ah_llm_cost::normalize_usage(
        ah_llm_cost::UsageDialect::AnthropicMessages,
        &serde_json::from_str::<serde_json::Value>(USAGE_A).unwrap()["usage"],
        ah_domain_types::TokenUsageSource::ProxyResponse,
    );
    counters.record_served("claude", "work", Some(&usage));
    counters.record_served("claude", "work", None);
    let once = directions_of(&render(&counters), "work");
    log.check(
        once == expected([100.0, 50.0, 2000.0, 300.0]),
        format!("one request, each kind once: {once:?}"),
    );
    counters.record_served("claude", "work", Some(&usage));
    log.check(
        directions_of(&render(&counters), "work") == expected([200.0, 100.0, 4000.0, 600.0]),
        "a second request adds its own",
    );
    log.check(
        series_of(&render(&counters), "work")
            .keys()
            .all(|(plan, _)| plan == UNMAPPED_PLAN),
        "an account whose plan was never resolved is counted as unmapped",
    );
}

/// The `plan` label: a recorded tier maps to its priced plan as the
/// plan-worth listing maps it; a tier the mapping does not price, an API-key
/// account's limit provider and an account with no tier are `unmapped`. A
/// request is counted under the plan its account has when it is served; a
/// plan change starts that plan's four series at 0 and keeps the old ones.
#[test]
fn the_plan_label_is_the_priced_plan_of_the_accounts_tier() {
    let mut log = TestLog::new("the_plan_label_is_the_priced_plan_of_the_accounts_tier");
    log.check(
        plan_label("anthropic", Some("max_5x")) == "claude-max",
        "max_5x",
    );
    log.check(
        plan_label("anthropic", Some("max_20x")) == "claude-ultra",
        "max_20x",
    );
    log.check(
        plan_label("openai-chatgpt", Some("plus")) == "chatgpt-plus",
        "plus",
    );
    log.check(
        plan_label("anthropic", Some("enterprise")) == UNMAPPED_PLAN,
        "unpriced tier",
    );
    log.check(
        plan_label("anthropic-api", Some("max_5x")) == UNMAPPED_PLAN,
        "API key",
    );
    log.check(plan_label("anthropic", None) == UNMAPPED_PLAN, "no tier");

    let render = |counters: &UsageCounters| {
        let mut text = PrometheusText::new();
        render_usage(&mut text, &counters.snapshot());
        text.finish()
    };
    let plan = |tier: Option<&str>| AccountPlanTier {
        agent: ah_domain_types::AgentSoftware::Claude,
        account: "work".to_string(),
        limit_provider: "anthropic".to_string(),
        plan_tier: tier.map(str::to_string),
    };
    let usage = ah_llm_cost::normalize_usage(
        ah_llm_cost::UsageDialect::AnthropicMessages,
        &serde_json::from_str::<serde_json::Value>(USAGE_A).unwrap()["usage"],
        ah_domain_types::TokenUsageSource::ProxyResponse,
    );
    let counters = UsageCounters::default();
    counters.set_plans([plan(Some("max_5x"))]);
    let seeded = series_of(&render(&counters), "work");
    log.check(
        seeded.len() == 4 && seeded.iter().all(|((plan, _), n)| plan == "claude-max" && *n == 0.0),
        format!("four series at 0 under the account's plan: {seeded:?}"),
    );
    counters.record_served("claude", "work", Some(&usage));
    counters.set_plans([plan(Some("max_20x"))]);
    counters.record_served("claude", "work", Some(&usage));
    let series = series_of(&render(&counters), "work");
    let under = |plan: &str| -> BTreeMap<String, f64> {
        series
            .iter()
            .filter(|((series_plan, _), _)| series_plan == plan)
            .map(|((_, direction), n)| (direction.clone(), *n))
            .collect()
    };
    log.check(
        series.len() == 8
            && under("claude-max") == expected([100.0, 50.0, 2000.0, 300.0])
            && under("claude-ultra") == expected([100.0, 50.0, 2000.0, 300.0]),
        format!("each request under the plan it was served on: {series:?}"),
    );
    // An account left out of a resolution (its credential could not be read)
    // keeps its plan: no new series, the request under claude-ultra.
    counters.set_plans(std::iter::empty());
    counters.record_served("claude", "work", Some(&usage));
    let kept = series_of(&render(&counters), "work");
    log.check(
        kept.len() == 8
            && kept
                .iter()
                .filter(|((plan, _), _)| plan == "claude-ultra")
                .map(|((_, direction), n)| (direction.clone(), *n))
                .collect::<BTreeMap<_, _>>()
                == expected([200.0, 100.0, 4000.0, 600.0]),
        format!("an account not listed keeps the plan it had: {kept:?}"),
    );
}

/// Through the real binary: each account's four series are at 0 before any
/// request; a request served on account-A adds each kind of its usage once;
/// a request whose attempt on account-A was refused and replayed on
/// account-B is counted once, under account-B, and adds nothing to A.
#[tokio::test]
async fn served_requests_are_counted_once_per_kind_under_the_account_that_served_them() {
    let mut log = TestLog::new(
        "served_requests_are_counted_once_per_kind_under_the_account_that_served_them",
    );
    let work = tempfile::tempdir().expect("tempdir");
    let script: Script = Arc::default();
    {
        let mut script = script.lock().unwrap();
        script.insert(key_of("account-A"), (0, USAGE_A.to_string()));
        script.insert(key_of("account-B"), (0, USAGE_B.to_string()));
    }
    let (proxy, ca_pem, mut provider) = proxy(
        &mut log,
        work.path(),
        scripted(script.clone()),
        None,
        "tokens",
    )
    .await;

    let first = scrape(&proxy, &ca_pem).await;
    log.check(
        directions_of(&first, "account-A") == expected([0.0; 4])
            && directions_of(&first, "account-B") == expected([0.0; 4]),
        format!("zero-born: {first}"),
    );
    // The plan label: account-A's recorded tier is priced as Claude Max;
    // account-B has no tier.
    log.check(
        series_of(&first, "account-A").keys().all(|(plan, _)| plan == "claude-max")
            && series_of(&first, "account-B").keys().all(|(plan, _)| plan == UNMAPPED_PLAN),
        format!("plans: {first}"),
    );

    let answer = send_one(&proxy, &ca_pem, "tokens-a").await;
    assert_eq!(answer.status, 200, "{}", answer.body_text());
    let text = scrape_until(&proxy, &ca_pem, |text| {
        directions_of(text, "account-A").get("input") == Some(&100.0)
    })
    .await;
    // Vacuity guard: the four kinds of the scripted usage differ, so a kind
    // counted under another's label, or twice, shows.
    log.check(
        directions_of(&text, "account-A") == expected([100.0, 50.0, 2000.0, 300.0]),
        format!(
            "account-A, each kind once: {:?}",
            directions_of(&text, "account-A")
        ),
    );
    // Counted under the account's plan, not as unmapped.
    log.check(
        series_of(&text, "account-A").keys().all(|(plan, _)| plan == "claude-max"),
        format!(
            "account-A's request under its plan: {:?}",
            series_of(&text, "account-A")
        ),
    );

    // The next request's attempt on account-A is refused once and replayed
    // on account-B, which serves it.
    script.lock().unwrap().get_mut(&key_of("account-A")).unwrap().0 = 1;
    provider.drain();
    let answer = send_one(&proxy, &ca_pem, "tokens-b").await;
    assert_eq!(answer.status, 200, "{}", answer.body_text());
    let asked: Vec<String> = provider
        .drain()
        .iter()
        .map(|request| request.header_values("x-api-key").concat())
        .collect();
    log.check(
        asked == [key_of("account-A"), key_of("account-B")],
        format!(
            "the refused attempt was replayed on account-B: {} attempts",
            asked.len()
        ),
    );
    let text = scrape_until(&proxy, &ca_pem, |text| {
        directions_of(text, "account-B").get("output") == Some(&11.0)
    })
    .await;
    log.check(
        directions_of(&text, "account-B") == expected([7.0, 11.0, 0.0, 0.0]),
        format!("account-B, once: {:?}", directions_of(&text, "account-B")),
    );
    log.check(
        directions_of(&text, "account-A") == expected([100.0, 50.0, 2000.0, 300.0]),
        format!(
            "the refused attempt added nothing to account-A: {:?}",
            directions_of(&text, "account-A")
        ),
    );
}

/// A loopback hub: introspection answers every token active for
/// [`DEVICE_ID`]; the first usage post that carries `request_id` is refused
/// `503`, later ones are taken; every other call is `503`.
struct UsageHub {
    addr: SocketAddr,
    /// Usage posts that carried the request id, refused or taken.
    posts_with_request: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl UsageHub {
    async fn start(request_id: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind hub");
        let addr = listener.local_addr().expect("hub addr");
        let posts_with_request = Arc::new(AtomicUsize::new(0));
        let posts = posts_with_request.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let posts = posts.clone();
                tokio::spawn(async move {
                    let Some((head, body)) = read_request(&mut stream).await else {
                        return;
                    };
                    let (status, reply) =
                        if head.starts_with("POST /api/v1/llm-proxy/tokens/introspect ") {
                            let answer = LlmProxyIntrospectionResponse {
                                active: true,
                                reason: None,
                                token_id: Some("tok-tokens".to_string()),
                                device_id: Some(DEVICE_ID.to_string()),
                                user_id: None,
                                org_id: None,
                                expires_at: None,
                            };
                            (200, serde_json::to_string(&answer).expect("json"))
                        } else if head.starts_with(&format!(
                            "POST {} ",
                            ah_rest_api_contract::LLM_PROXY_USAGE_PATH
                        )) && String::from_utf8_lossy(&body).contains(request_id)
                        {
                            let seen = posts.fetch_add(1, Ordering::SeqCst);
                            if seen == 0 {
                                (503, r#"{"error":"try again"}"#.to_string())
                            } else {
                                (200, "{}".to_string())
                            }
                        } else if head.starts_with(&format!(
                            "POST {} ",
                            ah_rest_api_contract::LLM_PROXY_USAGE_PATH
                        )) {
                            (200, "{}".to_string())
                        } else {
                            (503, r#"{"error":"not served by this hub"}"#.to_string())
                        };
                    let response = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self {
            addr,
            posts_with_request,
            task,
        }
    }
}

impl Drop for UsageHub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Through the real binary with a hub: the hub refuses the first post of the
/// request's usage record, so the proxy posts it again; the request is still
/// counted once. The request is served before the first scrape, so it also
/// shows that the plans are resolved when the proxy starts: it counts under
/// account-A's plan, and no `unmapped` series exists beside it.
#[tokio::test]
async fn a_usage_record_posted_again_is_counted_once() {
    let mut log = TestLog::new("a_usage_record_posted_again_is_counted_once");
    let work = tempfile::tempdir().expect("tempdir");
    let hub = UsageHub::start("msg_tokens_a").await;
    let service_file = work.path().join("service-token");
    std::fs::write(&service_file, format!("{SERVICE_TOKEN}\n")).expect("write service token");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&service_file, std::fs::Permissions::from_mode(0o600))
            .expect("chmod");
    }
    let script: Script = Arc::default();
    script.lock().unwrap().insert(key_of("account-A"), (0, USAGE_A.to_string()));
    let verifier = [
        "--token-verifier".to_string(),
        format!("server:http://{}", hub.addr),
        "--server-service-token-file".to_string(),
        service_file.display().to_string(),
    ]
    .to_vec();
    let (proxy, ca_pem, _provider) = proxy(
        &mut log,
        work.path(),
        scripted(script),
        Some(verifier),
        "tokens-repost",
    )
    .await;
    let answer = send_one(&proxy, &ca_pem, "tokens-repost").await;
    assert_eq!(answer.status, 200, "{}", answer.body_text());
    // The re-post follows the first refusal after the feed's first backoff
    // (one second); wait for the hub to take it.
    for _ in 0..100 {
        if hub.posts_with_request.load(Ordering::SeqCst) >= 2 {
            break;
        }
        sleep(Duration::from_millis(100)).await;
    }
    // Vacuity guard: the record really was posted twice.
    log.check(
        hub.posts_with_request.load(Ordering::SeqCst) >= 2,
        format!(
            "the record was posted again: {} posts",
            hub.posts_with_request.load(Ordering::SeqCst)
        ),
    );
    let text = scrape(&proxy, &ca_pem).await;
    log.check(
        directions_of(&text, "account-A") == expected([100.0, 50.0, 2000.0, 300.0]),
        format!(
            "counted once though posted twice: {:?}",
            directions_of(&text, "account-A")
        ),
    );
    let series = series_of(&text, "account-A");
    log.check(
        series.len() == 4 && series.keys().all(|(plan, _)| plan == "claude-max"),
        format!("served before the first scrape, under the plan resolved at start: {series:?}"),
    );
}
