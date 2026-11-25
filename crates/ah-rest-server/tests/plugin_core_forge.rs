// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's own `forge.provider@1.1` for GitHub, `core:github` (protocol
//! 1.4 core providers; `specs/Forge-CI-Provider-Contracts.md` § "The core's
//! GitHub provider"; the operator's decision (2) of 2026-11-22, PMON-M4).
//!
//! The GitHub side is the 2026-11-04 capture
//! (`js-libs/plugin-host/tests/fixtures/promotion-monitor/captured-2026-11-04/`,
//! read once from GitHub for PMON-M1): [`CaptureTransport`] answers each
//! GraphQL request the provider sends from the captured `repository` nodes,
//! field by field, and answers "not recorded" for anything the capture did not
//! read, so no test touches the network and nothing is invented.
//!
//! - `the_provider_answers_the_capture_as_the_shared_golden_says`: the
//!   monitor's four calls on all 99 repositories, all at once, equal the
//!   golden the host's recorded provider is held to as well
//!   (`core-github-2026-11-04.json`), in 13 GraphQL requests (8 repositories
//!   each, as promotion-status).
//! - `a_burst_is_gathered_while_its_calls_keep_arriving_for_at_most_a_second`:
//!   the collection window, on a paused clock: calls 20 ms apart share
//!   queries, a 30 ms gap starts a new one, and a burst that never pauses is
//!   sent after 1 s.
//! - 502 halving, the other HTTP errors told apart, a rate-limit pause,
//!   not-found per repository, names only as variables, a real prefix match
//!   with paging.
//! - `core_calls_are_answered_per_tenant_and_refused_without_consumes`: a
//!   stand-in host under the real supervisor; its environment names
//!   `core:github` and holds no token.
//! - `the_real_host_reads_github_through_the_core_and_never_sees_the_token`:
//!   the REAL `serve.ts` with the promotion monitor; its rows carry the phases
//!   promotion-status computed, and the token is in neither the host's
//!   environment nor any line between the server and the host.

#![cfg(unix)]

mod plugin_host_support;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_rest_server::plugin_core_services::{
    CORE_PROVIDERS_ENV, clear_core_providers, register_core_provider,
};
use ah_rest_server::plugin_forge_github::{
    BatchOptions, GithubForgeProvider, GithubTokenSource, GraphqlTransport, HttpAnswer, TOKEN_ENV,
};
use ah_rest_server::plugin_frames::plugin_frame_hub;
use ah_rest_server::plugin_host_supervisor::{PluginHostConfig, PluginHostSupervisor};
use serde_json::{Map, Value, json};

const ORG_A: &str = "11111111-1111-1111-1111-111111111111";
const ORG_B: &str = "22222222-2222-2222-2222-222222222222";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root")
        .to_path_buf()
}

fn fixtures() -> PathBuf {
    repo_root().join("js-libs/plugin-host/tests/fixtures/promotion-monitor")
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(
        &std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display())),
    )
    .unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

/// This test's own log file.
fn log_path(test: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "ah-plugin-core-forge-{test}-{}.log",
        std::process::id()
    ))
}

fn log(path: &Path, line: &str) {
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

/// The capture: each repository's `repository` node and errors, by
/// `owner/name`, and the repositories in index order.
struct Capture {
    repos: HashMap<String, (Value, Vec<Value>)>,
    order: Vec<String>,
    expected: Value,
}

fn load_capture() -> Capture {
    let dir = fixtures().join("captured-2026-11-04");
    let index = read_json(&dir.join("index.json"));
    let mut repos = HashMap::new();
    let mut order = Vec::new();
    for batch in index["batches"].as_array().expect("batches") {
        let body = read_json(&dir.join(batch["file"].as_str().expect("file")));
        for (j, spec) in batch["repos"].as_array().expect("repos").iter().enumerate() {
            let spec = spec.as_str().expect("a name");
            let key = if spec.contains('/') {
                spec.to_string()
            } else {
                format!("metacraft-labs/{spec}")
            };
            let alias = format!("r{j}");
            let errors = body["errors"]
                .as_array()
                .map(|errs| errs.iter().filter(|e| e["path"][0] == json!(alias)).cloned().collect())
                .unwrap_or_default();
            repos.insert(key.clone(), (body["data"][&alias].clone(), errors));
            order.push(key);
        }
    }
    Capture {
        repos,
        order,
        expected: index["expected"].clone(),
    }
}

/// Re-path a captured error from `[<alias>, <field>, rest…]` to `[r, c, rest…]`.
fn repath(error: &Value, r: &str, c: &str) -> Value {
    let mut e = error.clone();
    let rest: Vec<Value> = error["path"]
        .as_array()
        .map(|p| p.iter().skip(2).cloned().collect())
        .unwrap_or_default();
    let mut path = vec![json!(r), json!(c)];
    path.extend(rest);
    e["path"] = Value::Array(path);
    e
}

/// What the transport does instead of answering from the capture.
#[derive(Clone, Default)]
enum Script {
    /// Answer from the capture.
    #[default]
    Capture,
    /// HTTP 502 to any request for more than this many repositories.
    BadGatewayAbove(usize),
    /// Always this answer.
    Fixed(HttpAnswer),
    /// No HTTP answer at all.
    NoAnswer,
}

/// A GraphQL transport over the capture (see the module docs). It holds the
/// token the server resolved, as the production transport does, and records
/// every request it was sent.
struct CaptureTransport {
    capture: Arc<Capture>,
    script: Mutex<Script>,
    requests: Mutex<Vec<Value>>,
    token: String,
}

impl CaptureTransport {
    fn new(capture: Arc<Capture>, script: Script) -> Arc<Self> {
        Arc::new(Self {
            capture,
            script: Mutex::new(script),
            requests: Mutex::new(Vec::new()),
            token: String::new(),
        })
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }

    /// The repositories each request asked about.
    fn repo_counts(&self) -> Vec<usize> {
        self.requests().iter().map(repos_in).collect()
    }
}

/// How many repository aliases a request's variables declare.
fn repos_in(body: &Value) -> usize {
    body["variables"]
        .as_object()
        .map(|vars| {
            vars.keys()
                .filter(|k| {
                    k.starts_with('r')
                        && k.ends_with('o')
                        && k[1..k.len() - 1].parse::<usize>().is_ok()
                })
                .count()
        })
        .unwrap_or(0)
}

/// Answer one request from the capture.
fn answer_from_capture(capture: &Capture, body: &Value) -> HttpAnswer {
    let vars = body["variables"].as_object().cloned().unwrap_or_default();
    let mut data = Map::new();
    let mut errors: Vec<Value> = Vec::new();
    for j in 0..repos_in(body) {
        let r = format!("r{j}");
        let key = format!(
            "{}/{}",
            vars[&format!("{r}o")].as_str().unwrap(),
            vars[&format!("{r}n")].as_str().unwrap()
        );
        let Some((node, captured_errors)) = capture.repos.get(&key).filter(|(n, _)| !n.is_null())
        else {
            data.insert(r.clone(), Value::Null);
            errors.push(json!({ "type": "NOT_FOUND", "path": [r],
                "message": format!("Could not resolve to a Repository with the name '{key}'.") }));
            continue;
        };
        // The calls of this repository: `r<j>c<i><suffix>` variables, by i.
        let mut calls: BTreeMap<usize, BTreeMap<String, Value>> = BTreeMap::new();
        for (name, value) in &vars {
            let Some(rest) = name.strip_prefix(&format!("{r}c")) else {
                continue;
            };
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            let Ok(i) = digits.parse::<usize>() else {
                continue;
            };
            calls
                .entry(i)
                .or_default()
                .insert(rest[digits.len()..].to_string(), value.clone());
        }
        let mut repo = Map::new();
        let not_recorded = |alias: String, errors: &mut Vec<Value>| {
            errors.push(json!({ "type": "NOT_RECORDED", "path": [r, alias],
                "message": "the capture did not read this" }));
            Value::Null
        };
        for (i, call) in calls {
            let c = format!("c{i}");
            if call.contains_key("base") {
                let recorded = call["base"] == "refs/heads/dev" && call["head"] == "agents";
                let value = if recorded {
                    for e in captured_errors.iter().filter(|e| e["path"][1] == "dev") {
                        errors.push(repath(e, &r, &c));
                    }
                    node["dev"].clone()
                } else {
                    not_recorded(c.clone(), &mut errors)
                };
                repo.insert(c, value);
            } else if call.contains_key("prefix") {
                let recorded = call["prefix"] == "agents-to-dev-"
                    && call.get("cmp").is_none_or(|v| v == "dev")
                    && call["after"].is_null();
                let value = if recorded {
                    let with_cmp = call.contains_key("cmp");
                    let nodes: Vec<Value> = node["a2d"]["nodes"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|mut b| {
                            let to_dev = b.as_object_mut().unwrap().remove("toDev");
                            if with_cmp {
                                b["cmp"] = to_dev.unwrap_or(Value::Null);
                            }
                            b
                        })
                        .collect();
                    json!({ "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": nodes })
                } else {
                    not_recorded(c.clone(), &mut errors)
                };
                repo.insert(c, value);
            } else if call.contains_key("prBase") {
                let last = call["last"].as_u64().unwrap_or(0) as usize;
                let value = if call["prBase"] == "dev" && last <= 5 {
                    let nodes: Vec<Value> = node["prs"]["nodes"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .take(last)
                        .collect();
                    json!({ "nodes": nodes })
                } else {
                    not_recorded(c.clone(), &mut errors)
                };
                repo.insert(c, value);
            } else {
                for (suffix, value) in &call {
                    let alias = format!("{c}{suffix}");
                    let v = if value == "refs/heads/agents" {
                        node["agents"].clone()
                    } else {
                        not_recorded(alias.clone(), &mut errors)
                    };
                    repo.insert(alias, v);
                }
            }
        }
        data.insert(r, Value::Object(repo));
    }
    let mut body = json!({ "data": data });
    if !errors.is_empty() {
        body["errors"] = Value::Array(errors);
    }
    HttpAnswer {
        status: 200,
        body: body.to_string(),
        ..HttpAnswer::default()
    }
}

#[async_trait::async_trait]
impl GraphqlTransport for CaptureTransport {
    async fn post(&self, body: &Value) -> anyhow::Result<HttpAnswer> {
        self.requests.lock().unwrap().push(body.clone());
        let script = self.script.lock().unwrap().clone();
        match script {
            Script::Capture => Ok(answer_from_capture(&self.capture, body)),
            Script::BadGatewayAbove(n) if repos_in(body) > n => Ok(HttpAnswer {
                status: 502,
                body: "<html><body>502 Bad Gateway</body></html>".into(),
                ..HttpAnswer::default()
            }),
            Script::BadGatewayAbove(_) => Ok(answer_from_capture(&self.capture, body)),
            Script::Fixed(answer) => Ok(answer),
            Script::NoAnswer => anyhow::bail!("connection refused"),
        }
    }
}

fn fast() -> BatchOptions {
    BatchOptions {
        gather: Duration::from_millis(40),
        ..BatchOptions::default()
    }
}

/// The monitor's four calls (`forge-reader.mjs`), from the golden's `calls`.
fn monitor_calls(golden: &Value) -> Vec<(String, Value)> {
    golden["calls"]
        .as_object()
        .expect("calls")
        .iter()
        .map(|(method, args)| (method.clone(), args.clone()))
        .collect()
}

/// Issue `calls` for every repository at once, as the monitor does; each
/// answer is its value, or `{ "error": <code> }`.
async fn read_all(
    provider: &GithubForgeProvider,
    repos: &[String],
    calls: &[(String, Value)],
) -> BTreeMap<String, BTreeMap<String, Value>> {
    let mut handles = Vec::new();
    for key in repos {
        let (owner, name) = key.split_once('/').unwrap();
        for (method, args) in calls {
            let mut args = args.clone();
            args["repo"] = json!({ "provider": "github", "owner": owner, "name": name });
            let provider = provider.clone();
            let (key, method) = (key.clone(), method.clone());
            handles.push(tokio::spawn(async move {
                let answer = match provider.invoke(&method, &args).await {
                    Ok(value) => value,
                    Err(err) => json!({ "error": err.code }),
                };
                (key, method, answer)
            }));
        }
    }
    let mut out: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    for h in handles {
        let (key, method, answer) = h.await.expect("a call task");
        out.entry(key).or_default().insert(method, answer);
    }
    out
}

fn golden() -> Value {
    read_json(&fixtures().join("core-github-2026-11-04.json"))
}

#[tokio::test]
async fn the_provider_answers_the_capture_as_the_shared_golden_says() {
    let capture = Arc::new(load_capture());
    assert_eq!(capture.order.len(), 99);
    let golden = golden();
    let transport = CaptureTransport::new(capture.clone(), Script::Capture);
    let provider = GithubForgeProvider::start(transport.clone(), fast());
    let got = read_all(&provider, &capture.order, &monitor_calls(&golden)).await;
    let log_file = log_path("shared_golden");
    for (repo, answers) in &got {
        log(&log_file, &format!("{repo}: {}", json!(answers)));
    }
    for key in &capture.order {
        for (method, answer) in &got[key] {
            assert_eq!(
                answer,
                &golden["repos"][key][method],
                "{key} {method} (log: {})",
                log_file.display()
            );
        }
    }
    // promotion-status's request volume: one query per 8 repositories.
    assert_eq!(
        transport.repo_counts(),
        [8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 3]
    );
    assert_eq!(provider.queries_sent(), 13);
    // Not vacuous: every kind of answer occurs.
    let all = json!(got).to_string();
    assert!(
        all.contains("\"not-found\"") && all.contains("aheadBy") && all.contains("\"failure\"")
    );
}

/// A transport that records, per request, when it was sent (on the test's
/// paused clock) and how many repositories it asked for; every repository is
/// answered as unknown (the answers do not matter here).
struct TimedTransport {
    start: tokio::time::Instant,
    sent: Mutex<Vec<(Duration, usize)>>,
}

#[async_trait::async_trait]
impl GraphqlTransport for TimedTransport {
    async fn post(&self, body: &Value) -> anyhow::Result<HttpAnswer> {
        self.sent.lock().unwrap().push((self.start.elapsed(), repos_in(body)));
        Ok(HttpAnswer {
            status: 200,
            body: r#"{"data":{}}"#.into(),
            ..HttpAnswer::default()
        })
    }
}

/// Call `compareRefs` on repository `names[k]` at `at[k]` (from the start),
/// on the paused clock, and wait for every answer.
async fn calls_at(provider: &GithubForgeProvider, names: &[String], at: &[Duration]) {
    let start = tokio::time::Instant::now();
    let mut handles = Vec::new();
    for (name, when) in names.iter().zip(at) {
        tokio::time::sleep_until(start + *when).await;
        let provider = provider.clone();
        let args = json!({ "repo": { "provider": "github", "owner": "o", "name": name },
                           "base": "dev", "head": "agents" });
        handles.push(tokio::spawn(async move {
            provider.invoke("compareRefs", &args).await
        }));
    }
    for h in handles {
        let answer = h.await.expect("a call task");
        assert_eq!(answer.unwrap_err().code, "not-found");
    }
}

/// The production collection window (25 ms between calls, at most 1 s), on a
/// paused clock, so the split into queries is exact and does not depend on
/// the machine's load. (The real-host test below crosses real pipes and
/// asserts only the bounds; this test and the golden one pin the batching.)
#[tokio::test(start_paused = true)]
async fn a_burst_is_gathered_while_its_calls_keep_arriving_for_at_most_a_second() {
    let ms = Duration::from_millis;
    let names = |n: usize| (0..n).map(|k| format!("repo-{k}")).collect::<Vec<_>>();
    let start_provider = || {
        let transport = Arc::new(TimedTransport {
            start: tokio::time::Instant::now(),
            sent: Mutex::new(Vec::new()),
        });
        (
            transport.clone(),
            GithubForgeProvider::start(transport, BatchOptions::default()),
        )
    };

    // Ten calls 20 ms apart (180 ms in all, far longer than one 25 ms window):
    // still one burst, so 8 + 2 repositories, sent 25 ms after the last call.
    let (transport, provider) = start_provider();
    let at: Vec<Duration> = (0..10).map(|k| ms(20 * k)).collect();
    calls_at(&provider, &names(10), &at).await;
    assert_eq!(
        *transport.sent.lock().unwrap(),
        [(ms(205), 8), (ms(205), 2)]
    );

    // A 30 ms pause ends the burst: the calls after it are the next query.
    let (transport, provider) = start_provider();
    calls_at(&provider, &names(3), &[ms(0), ms(10), ms(40)]).await;
    assert_eq!(*transport.sent.lock().unwrap(), [(ms(35), 2), (ms(65), 1)]);

    // A burst that never pauses is gathered for 1 s at most: the 67 calls of
    // its first second go then, 8 repositories per query, and the 13 after
    // it (from 1005 ms) are the next burst, sent 25 ms after its last call.
    let (transport, provider) = start_provider();
    let at: Vec<Duration> = (0..80).map(|k| ms(15 * k)).collect();
    calls_at(&provider, &names(80), &at).await;
    let mut want = vec![(ms(1000), 8); 8];
    want.extend([(ms(1000), 3), (ms(1210), 8), (ms(1210), 5)]);
    assert_eq!(*transport.sent.lock().unwrap(), want);
}

#[tokio::test]
async fn a_502_halves_the_batch_and_the_smaller_size_sticks() {
    let capture = Arc::new(load_capture());
    let repos: Vec<String> = capture.order[24..32].to_vec();
    let golden = golden();
    let transport = CaptureTransport::new(capture.clone(), Script::BadGatewayAbove(2));
    let provider = GithubForgeProvider::start(transport.clone(), fast());
    let got = read_all(&provider, &repos, &monitor_calls(&golden)).await;
    // 8 -> 502, 4 -> 502, then 2 at a time to the end.
    assert_eq!(transport.repo_counts(), [8, 4, 2, 2, 2, 2]);
    for key in &repos {
        assert_eq!(json!(got[key]), golden["repos"][key], "{key}");
    }
}

#[tokio::test]
async fn a_repository_that_still_gets_502_alone_is_unavailable() {
    let capture = Arc::new(load_capture());
    let repos: Vec<String> = capture.order[32..35].to_vec();
    let transport = CaptureTransport::new(capture.clone(), Script::BadGatewayAbove(0));
    let provider = GithubForgeProvider::start(transport.clone(), fast());
    let got = read_all(&provider, &repos, &monitor_calls(&golden())).await;
    assert_eq!(transport.repo_counts(), [3, 1, 1, 1]);
    for key in &repos {
        for answer in got[key].values() {
            assert_eq!(answer, &json!({ "error": "unavailable" }), "{key}");
        }
    }
}

#[tokio::test]
async fn other_http_failures_are_told_apart_and_a_rate_limit_pauses_the_provider() {
    let capture = Arc::new(load_capture());
    let one = vec!["metacraft-labs/nim-faststreams".to_string()];
    let calls = monitor_calls(&golden());
    let codes = |got: &BTreeMap<String, BTreeMap<String, Value>>| -> Vec<String> {
        got[&one[0]]
            .values()
            .map(|v| v["error"].as_str().unwrap_or("answered").to_string())
            .collect()
    };
    let cases = [
        (
            Script::Fixed(HttpAnswer {
                status: 401,
                body: r#"{"message":"Bad credentials"}"#.into(),
                ..HttpAnswer::default()
            }),
            "unauthorized",
        ),
        (
            Script::Fixed(HttpAnswer {
                status: 503,
                ..HttpAnswer::default()
            }),
            "unavailable",
        ),
        (Script::NoAnswer, "unavailable"),
        (
            Script::Fixed(HttpAnswer {
                status: 200,
                body: r#"{"errors":[{"message":"Parse error on \"}\""}]}"#.into(),
                ..HttpAnswer::default()
            }),
            "failed",
        ),
        (
            Script::Fixed(HttpAnswer {
                status: 200,
                body: r#"{"errors":[{"type":"RATE_LIMITED","message":"API rate limit exceeded"}]}"#
                    .into(),
                ..HttpAnswer::default()
            }),
            "rate-limited",
        ),
    ];
    for (script, code) in cases {
        let transport = CaptureTransport::new(capture.clone(), script);
        let provider = GithubForgeProvider::start(transport.clone(), fast());
        let got = read_all(&provider, &one, &calls).await;
        assert_eq!(codes(&got), [code; 4], "{code}");
        // One request, no retry.
        assert_eq!(transport.requests().len(), 1, "{code}");
    }

    // A primary rate limit with its reset time: the provider stops asking.
    let transport = CaptureTransport::new(
        capture.clone(),
        Script::Fixed(HttpAnswer {
            status: 403,
            rate_limit_remaining: Some(0),
            rate_limit_reset_epoch: Some(chrono::Utc::now().timestamp() + 600),
            body: r#"{"message":"API rate limit exceeded"}"#.into(),
            ..HttpAnswer::default()
        }),
    );
    let provider = GithubForgeProvider::start(transport.clone(), fast());
    let got = read_all(&provider, &one, &calls).await;
    assert_eq!(codes(&got), ["rate-limited"; 4]);
    let message = got[&one[0]]["compareRefs"].to_string();
    // The capture answers again, but the provider waits for the reset.
    *transport.script.lock().unwrap() = Script::Capture;
    let again = read_all(&provider, &one, &calls).await;
    assert_eq!(codes(&again), ["rate-limited"; 4]);
    assert_eq!(
        transport.requests().len(),
        1,
        "no request during the pause: {message}"
    );
}

#[tokio::test]
async fn not_found_is_per_repository_and_names_travel_as_variables() {
    let capture = Arc::new(load_capture());
    let repos = vec![
        "metacraft-labs/agent-harbor".to_string(),
        "metacraft-labs/codetracer-flame-server".to_string(),
        "metacraft-labs/nim-faststreams".to_string(),
    ];
    let golden = golden();
    let transport = CaptureTransport::new(capture.clone(), Script::Capture);
    let provider = GithubForgeProvider::start(transport.clone(), fast());
    let got = read_all(&provider, &repos, &monitor_calls(&golden)).await;
    assert!(got["metacraft-labs/agent-harbor"].values().all(|v| v["error"] == "not-found"));
    // No agents branch: absent, not failed.
    assert_eq!(
        got["metacraft-labs/codetracer-flame-server"]["compareRefs"],
        Value::Null
    );
    assert_eq!(
        got["metacraft-labs/codetracer-flame-server"]["getBranches"],
        json!({ "items": [null] })
    );
    assert_eq!(
        json!(got["metacraft-labs/nim-faststreams"]),
        golden["repos"]["metacraft-labs/nim-faststreams"]
    );
    // One request; no owner, name or ref in its text.
    let requests = transport.requests();
    assert_eq!(requests.len(), 1);
    let query = requests[0]["query"].as_str().unwrap();
    for word in [
        "metacraft-labs",
        "nim-faststreams",
        "agents-to-dev-",
        "refs/heads/dev",
    ] {
        assert!(!query.contains(word), "{word} in the query text: {query}");
    }
    assert!(requests[0]["variables"].to_string().contains("nim-faststreams"));
    // A name that could change a query is refused before any request.
    let hostile = provider
        .invoke(
            "compareRefs",
            &json!({ "repo": { "provider": "github", "owner": "a\") { x }", "name": "b" },
                     "base": "dev", "head": "agents" }),
        )
        .await
        .unwrap_err();
    assert_eq!(hostile.code, "invalid");
    assert_eq!(transport.requests().len(), 1);
    // The 1.0 history methods are not served.
    let history = provider
        .invoke(
            "listCommits",
            &json!({ "repo": { "provider": "github", "owner": "o", "name": "n" } }),
        )
        .await
        .unwrap_err();
    assert_eq!(history.code, "unsupported");
}

/// A transport whose branch listing has two pages and a decoy name that only
/// contains the prefix (a synthetic edit of codetracer-launcher's captured
/// branch node: GitHub's `refs(query:)` is a substring filter).
struct PagedBranches {
    node: Value,
    requests: Mutex<Vec<Value>>,
}

#[async_trait::async_trait]
impl GraphqlTransport for PagedBranches {
    async fn post(&self, body: &Value) -> anyhow::Result<HttpAnswer> {
        self.requests.lock().unwrap().push(body.clone());
        let after = &body["variables"]["r0c0after"];
        let named = |name: &str| {
            let mut b = self.node.clone();
            b["name"] = json!(name);
            b
        };
        let page = if after.is_null() {
            json!({ "pageInfo": { "hasNextPage": true, "endCursor": "page-2" },
                    "nodes": [named("backup/agents-to-dev-2026-10-01"), named("agents-to-dev-2026-10-03")] })
        } else {
            assert_eq!(after, "page-2");
            json!({ "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": [named("agents-to-dev-2026-11-04")] })
        };
        Ok(HttpAnswer {
            status: 200,
            body: json!({ "data": { "r0": { "c0": page } } }).to_string(),
            ..HttpAnswer::default()
        })
    }
}

#[tokio::test]
async fn branches_are_a_real_prefix_match_across_pages() {
    let capture = load_capture();
    let mut node = capture.repos["metacraft-labs/codetracer-launcher"].0["a2d"]["nodes"][0].clone();
    let to_dev = node.as_object_mut().unwrap().remove("toDev").unwrap();
    node["cmp"] = to_dev;
    let transport = Arc::new(PagedBranches {
        node,
        requests: Mutex::new(Vec::new()),
    });
    let provider = GithubForgeProvider::start(transport.clone(), fast());
    let got = provider
        .invoke(
            "listBranches",
            &json!({ "repo": { "provider": "github", "owner": "metacraft-labs", "name": "codetracer-launcher" },
                     "prefix": "agents-to-dev-", "first": 30, "compareTo": "dev" }),
        )
        .await
        .unwrap();
    let names: Vec<&str> = got["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["agents-to-dev-2026-10-03", "agents-to-dev-2026-11-04"]
    );
    assert!(got["items"][0]["aheadBy"].is_u64());
    assert!(got.get("truncated").is_none());
    assert_eq!(transport.requests.lock().unwrap().len(), 2, "two pages");
}

/// A stand-in host: writes `lines`, then appends its stdin to `capture` and
/// its environment to `env_file`.
fn stand_in_host(dir: &Path, lines: &[Value], capture: &Path, env_file: &Path) -> PathBuf {
    let out = dir.join("host-out.ndjson");
    std::fs::write(
        &out,
        lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
    )
    .expect("write host output");
    let script = dir.join("stand-in-host.sh");
    std::fs::write(
        &script,
        format!(
            "env > '{}'\ncat '{}'\nexec cat >> '{}'\n",
            env_file.display(),
            out.display(),
            capture.display()
        ),
    )
    .expect("write stand-in host");
    script
}

fn hello(tenant: &str, plugins: Value) -> Value {
    json!({ "method": "hello", "scope": "tenant", "tenant": tenant,
            "params": { "protocol": "1.4", "plugins": plugins } })
}

fn invoke_line(
    request_id: &str,
    scope: &str,
    tenant: Option<&str>,
    plugin: &str,
    provider: &str,
    method: &str,
    repo: &str,
) -> Value {
    json!({ "method": "service/invoke", "scope": scope, "tenant": tenant, "params": {
        "requestId": request_id, "interface": "forge.provider@1.1", "method": method,
        "args": { "repo": { "provider": "github", "owner": "metacraft-labs", "name": repo },
                  "base": "dev", "head": "agents" },
        "plugin": plugin, "provider": provider,
    } })
}

async fn wait_for(what: &str, mut pred: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    while !pred() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

const TOKEN_SENTINEL: &str = "ghp_CORE_FORGE_TOKEN_SENTINEL_0123456789";
const SHELL_TOKEN_SENTINEL: &str = "ghp_OPERATOR_SHELL_TOKEN_SENTINEL_9876";

/// The server's provider as the server builds it: the token resolved from its
/// environment ([`GithubTokenSource`]), held by the transport.
fn register_server_provider(capture: Arc<Capture>) -> (Arc<CaptureTransport>, GithubForgeProvider) {
    // nextest runs each test in its own process, so these are the test's own.
    std::env::set_var(TOKEN_ENV, TOKEN_SENTINEL);
    std::env::set_var("GITHUB_TOKEN", SHELL_TOKEN_SENTINEL);
    std::env::set_var("GH_TOKEN", SHELL_TOKEN_SENTINEL);
    let (token, _url) = GithubTokenSource::from_env_and_config(None)
        .resolve()
        .expect("a token source")
        .expect("a configured token");
    assert_eq!(token.as_str(), TOKEN_SENTINEL);
    let transport = Arc::new(CaptureTransport {
        capture,
        script: Mutex::new(Script::Capture),
        requests: Mutex::new(Vec::new()),
        token: token.to_string(),
    });
    let provider = GithubForgeProvider::start(transport.clone(), fast());
    clear_core_providers();
    register_core_provider(Arc::new(provider.clone()));
    (transport, provider)
}

#[tokio::test]
async fn core_calls_are_answered_per_tenant_and_refused_without_consumes() {
    let capture = Arc::new(load_capture());
    let (transport, _provider) = register_server_provider(capture.clone());
    assert_eq!(
        transport.token, TOKEN_SENTINEL,
        "the server's transport holds it"
    );

    let dir = tempfile::tempdir().expect("temp dir");
    let stdin = dir.path().join("stdin.ndjson");
    let env_file = dir.path().join("host-env.txt");
    let monitor = json!({ "id": "promotion-monitor", "version": "0.1.0",
        "consumes": [{ "interface": "forge.provider", "version": "1.1" }] });
    let repo_stats = json!({ "id": "repo-stats", "version": "0.3.0",
        "consumes": [{ "interface": "forge.provider", "version": "^1" }] });
    // A consumer that requires minor 0 explicitly ("1.0", parsed as at least
    // 1.0, not as ^1): written against 1.0 as well, so refused like ^1.
    let one_oh = json!({ "id": "forge-watch", "version": "0.1.0",
        "consumes": [{ "interface": "forge.provider", "version": "1.0" }] });
    let lines = [
        hello(ORG_A, json!([monitor, repo_stats, one_oh])),
        hello(ORG_B, json!([monitor])),
        invoke_line(
            "a-ok",
            "tenant",
            Some(ORG_A),
            "promotion-monitor",
            "core:github",
            "compareRefs",
            "nim-faststreams",
        ),
        invoke_line(
            "b-ok",
            "tenant",
            Some(ORG_B),
            "promotion-monitor",
            "core:github",
            "compareRefs",
            "io-mon",
        ),
        invoke_line(
            "a-missing",
            "tenant",
            Some(ORG_A),
            "promotion-monitor",
            "core:github",
            "compareRefs",
            "agent-harbor",
        ),
        invoke_line(
            "a-caret",
            "tenant",
            Some(ORG_A),
            "repo-stats",
            "core:github",
            "compareRefs",
            "io-mon",
        ),
        invoke_line(
            "a-one-oh",
            "tenant",
            Some(ORG_A),
            "forge-watch",
            "core:github",
            "compareRefs",
            "io-mon",
        ),
        invoke_line(
            "a-stranger",
            "tenant",
            Some(ORG_A),
            "stranger",
            "core:github",
            "compareRefs",
            "io-mon",
        ),
        invoke_line(
            "shared",
            "shared",
            None,
            "promotion-monitor",
            "core:github",
            "compareRefs",
            "io-mon",
        ),
        invoke_line(
            "no-provider",
            "tenant",
            Some(ORG_A),
            "promotion-monitor",
            "core:gitlab",
            "compareRefs",
            "io-mon",
        ),
        invoke_line(
            "history",
            "tenant",
            Some(ORG_A),
            "promotion-monitor",
            "core:github",
            "listCommits",
            "io-mon",
        ),
    ];
    let script = stand_in_host(dir.path(), &lines, &stdin, &env_file);
    let sup = PluginHostSupervisor::spawn(PluginHostConfig {
        plugins_dir: dir.path().to_path_buf(),
        tsx_bin: PathBuf::from("/bin/sh"),
        serve_entry: script,
        commercial: false,
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_secs(1),
    });
    let results = || -> BTreeMap<String, Value> {
        std::fs::read_to_string(&stdin)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|l| l["method"] == "service/result")
            .map(|l| (l["params"]["requestId"].as_str().unwrap().to_string(), l))
            .collect()
    };
    wait_for("the nine answers", || results().len() >= 9).await;
    let results = results();
    sup.shutdown().await;
    let log_file = log_path("per_tenant");
    for (id, line) in &results {
        log(&log_file, &format!("{id}: {line}"));
    }
    let code = |id: &str| results[id]["params"]["code"].as_str().map(str::to_string);
    // Answered for the asking tenant, tagged with it, echoing the plugin.
    let golden = golden();
    assert_eq!(results["a-ok"]["tenant"], ORG_A);
    assert_eq!(results["a-ok"]["params"]["plugin"], "promotion-monitor");
    assert_eq!(
        results["a-ok"]["params"]["value"],
        golden["repos"]["metacraft-labs/nim-faststreams"]["compareRefs"]
    );
    assert_eq!(results["b-ok"]["tenant"], ORG_B);
    assert_eq!(
        results["b-ok"]["params"]["value"],
        golden["repos"]["metacraft-labs/io-mon"]["compareRefs"]
    );
    assert_eq!(code("a-missing").as_deref(), Some("not-found"));
    assert_eq!(
        code("a-caret").as_deref(),
        Some("not-granted"),
        "a ^1 consumer is not offered a core provider"
    );
    assert_eq!(
        code("a-one-oh").as_deref(),
        Some("not-granted"),
        "a 1.0 consumer is not offered a core provider either"
    );
    assert_eq!(
        code("a-stranger").as_deref(),
        Some("not-granted"),
        "not in the tenant's hello"
    );
    assert_eq!(code("shared").as_deref(), Some("shared-tier"));
    assert_eq!(code("no-provider").as_deref(), Some("no-provider"));
    assert_eq!(code("history").as_deref(), Some("unsupported"));
    assert_eq!(results.len(), 9, "(log: {})", log_file.display());

    // The host was told the provider, never a token.
    let env = std::fs::read_to_string(&env_file).expect("the host's environment");
    let named = env
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{CORE_PROVIDERS_ENV}=")))
        .expect("the core providers are named");
    assert_eq!(
        serde_json::from_str::<Value>(named).unwrap(),
        json!([{ "id": "core:github", "interface": "forge.provider@1.1", "forge": "github" }])
    );
    for secret in [TOKEN_SENTINEL, SHELL_TOKEN_SENTINEL] {
        assert!(!env.contains(secret), "a token in the host's environment");
        assert!(
            !std::fs::read_to_string(&stdin).unwrap().contains(secret),
            "a token on the host's stdin"
        );
    }
}

#[tokio::test]
async fn the_real_host_reads_github_through_the_core_and_never_sees_the_token() {
    let capture = Arc::new(load_capture());
    let (transport, provider) = register_server_provider(capture.clone());
    let repos: Vec<String> = capture.order[..16].to_vec();

    let root = repo_root();
    let dir = tempfile::tempdir().expect("temp dir");
    // The monitor classifies at the capture's clock; no recorded provider is
    // offered by the host (no `core-github.json`), so the core answers.
    let clock_dir = dir.path().join("clock");
    std::fs::create_dir(&clock_dir).unwrap();
    std::fs::copy(
        fixtures().join("live/promotion-monitor.json"),
        clock_dir.join("promotion-monitor.json"),
    )
    .unwrap();
    std::env::set_var("AH_PLUGIN_HTTP_FIXTURES", &clock_dir);
    let enablement = dir.path().join("enablement.json");
    std::fs::write(
        &enablement,
        json!({ "tenants": { ORG_A: ["promotion-monitor"] },
                "options": { ORG_A: { "promotion-monitor": { "repos": repos, "refresh-interval": "1h" } } } })
        .to_string(),
    )
    .unwrap();
    std::env::set_var("AH_PLUGIN_HOST_ENABLEMENT_FILE", &enablement);

    // The runner stands where tsx stands: it records the host's environment
    // and both directions of its stdio, and runs the real tsx.
    let env_file = dir.path().join("host-env.txt");
    let stdin_log = dir.path().join("host-stdin.ndjson");
    let stdout_log = dir.path().join("host-stdout.ndjson");
    let wrapper = dir.path().join("tsx");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nenv > '{}'\ntee -a '{}' | '{}' \"$@\" | tee -a '{}'\n",
            env_file.display(),
            stdin_log.display(),
            plugin_host_support::repo_tsx_bin().display(),
            stdout_log.display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mut feed = plugin_frame_hub().subscribe(ORG_A);
    let sup = PluginHostSupervisor::spawn(PluginHostConfig {
        plugins_dir: root.join("js-libs/plugin-host/plugins"),
        tsx_bin: wrapper,
        serve_entry: root.join("js-libs/plugin-host/src/serve.ts"),
        commercial: false,
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_secs(2),
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    let html = loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let ev = tokio::time::timeout(left, feed.recv())
            .await
            .expect("timed out waiting for the monitor's rows")
            .expect("the frame feed");
        let payload: Value = serde_json::from_str(&ev.data).unwrap_or(Value::Null);
        if payload["contributionId"] == "promotion-monitor:promotions" {
            let html = payload["html"].as_str().unwrap_or("").to_string();
            if html.contains("data-ah-status=\"ready\"") && html.contains("data-repo=") {
                break html;
            }
        }
    };
    sup.shutdown().await;
    let log_file = log_path("real_host");
    log(&log_file, &html);

    // Every row has the phase promotion-status computed for it.
    let rows: Vec<(String, String)> = html
        .split("data-repo=\"")
        .skip(1)
        .map(|rest| {
            let repo = rest.split('"').next().unwrap().to_string();
            let phase = rest
                .split("data-phase=\"")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap()
                .to_string();
            (repo, phase)
        })
        .collect();
    assert_eq!(rows.len(), repos.len(), "(log: {})", log_file.display());
    for (repo, phase) in &rows {
        let bare = repo.strip_prefix("metacraft-labs/").unwrap_or(repo);
        assert_eq!(
            capture.expected[bare]["phase"],
            *phase,
            "{repo} (log: {})",
            log_file.display()
        );
    }
    // Through the core, batched: at most 8 repositories per request, every
    // repository asked. How the burst splits into requests is NOT asserted
    // here: the host's lines cross real pipes, and on a loaded machine a gap
    // over the 25 ms window can split a burst, even between one repository's
    // four calls (a review run at load ~250 saw [1, 8, 8], one repository in
    // two requests). The split is pinned exactly where it is deterministic:
    // `a_burst_is_gathered_while_its_calls_keep_arriving_for_at_most_a_second`
    // (the window, on a paused clock) and
    // `the_provider_answers_the_capture_as_the_shared_golden_says` (13
    // requests of 8 for 99 repositories).
    let counts = transport.repo_counts();
    log(&log_file, &format!("repositories per request: {counts:?}"));
    assert!(counts.iter().all(|c| *c <= 8), "{counts:?}");
    let asked: std::collections::BTreeSet<String> = transport
        .requests()
        .iter()
        .flat_map(|body| {
            let vars = &body["variables"];
            (0..repos_in(body))
                .map(|j| {
                    format!(
                        "{}/{}",
                        vars[format!("r{j}o")].as_str().unwrap_or_default(),
                        vars[format!("r{j}n")].as_str().unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect();
    let wanted: std::collections::BTreeSet<String> = repos.iter().cloned().collect();
    assert_eq!(asked, wanted, "{counts:?}");
    assert_eq!(provider.queries_sent(), counts.len());
    let stdout = std::fs::read_to_string(&stdout_log).unwrap();
    let invokes: Vec<Value> = stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|l| l["method"] == "service/invoke")
        .collect();
    assert_eq!(
        invokes.len(),
        1 + 16 * 4,
        "capabilities, then four calls per repository"
    );
    for line in &invokes {
        assert_eq!(line["tenant"], ORG_A);
        assert_eq!(line["params"]["plugin"], "promotion-monitor");
        assert_eq!(line["params"]["provider"], "core:github");
    }
    // The token never reached the host: not in its environment, not in a line.
    let env = std::fs::read_to_string(&env_file).unwrap();
    assert!(
        env.contains("AH_PLUGIN_HOST_CORE_PROVIDERS="),
        "vacuity guard: {env}"
    );
    let stdin = std::fs::read_to_string(&stdin_log).unwrap();
    assert!(stdin.contains("service/result"), "vacuity guard");
    for secret in [TOKEN_SENTINEL, SHELL_TOKEN_SENTINEL] {
        assert!(!env.contains(secret), "a token in the host's environment");
        assert!(!stdin.contains(secret), "a token on the host's stdin");
        assert!(!stdout.contains(secret), "a token on the host's stdout");
    }
}
