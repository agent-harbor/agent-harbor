// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-Telemetry-Badges **M4** verification: the public SVG and JSON
//! badges and the settings endpoint over the real server
//! (`specs/Public-Telemetry-Badges.md` § "HTTP Endpoints & Caching
//! Contract", § "SVG Visual Layout Specification").
//!
//! The production path end to end, nothing mocked: the real server bound in
//! process on a loopback port over its real in-memory SQLite database; a
//! task created by user `alice` through the real `TaskStore` and sessions
//! bound to it whose attribution events are built by the executor-side
//! builders of `ah-badge-attribution` and stored with `add_session_event`;
//! the badge enabled through `PUT /api/v1/user/telemetry-badge-config` as
//! the signed-in user (a single-user installation attributes the request to
//! the `X-User-Id` user, `crate::middleware::tenant`). Responses are parsed
//! as XML with `roxmltree`. The test log is written under the temporary
//! directory and named only when an assertion fails.

use ah_badge_attribution::{
    CommitStats, Inventory, PullRequestAttribution, RepoFingerprints, commit_events,
    inventory_event, pull_request_event,
};
use ah_local_db::{CreateTaskParams, TaskId, TaskStore, TenantContext};
use ah_rest_api_contract::telemetry_badge::{TelemetryBadgeConfigResponse, TelemetryBadgeJson};
use ah_rest_api_contract::{
    BadgeForgeKind, BadgePullRequestState, CreateTaskRequest, SessionEvent, SessionLlmRequestEvent,
    SessionStatus, TokenUsage, TokenUsageSource,
};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use serde_json::json;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

const ALICE: &str = "user-alice";

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
    _dir: tempfile::TempDir,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = tempfile::tempdir().expect("log dir");
        let path = dir.path().join(format!("{name}.log"));
        let file = std::fs::File::create(&path).expect("log");
        Self {
            path,
            file,
            _dir: dir,
        }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write log");
    }

    fn hint(&self) -> String {
        format!("log: {}", self.path.display())
    }
}

fn request() -> CreateTaskRequest {
    serde_json::from_value(json!({
        "prompt": "badge svg",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "text", "flavor": "native" },
        "agents": [{
            "agent": { "software": "claude", "version": "latest" },
            "model": "sonnet",
            "count": 1,
        }],
    }))
    .expect("request")
}

fn unix_now() -> u64 {
    ah_badge_attribution::unix_now()
}

struct BoundServer {
    base: String,
    http: reqwest::Client,
    serve: tokio::task::JoinHandle<()>,
}

impl Drop for BoundServer {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

/// The real server with alice's task and one completed session of hers
/// holding two commits, a request, LLM usage and an inventory sample, all an
/// hour old.
async fn start() -> BoundServer {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: ":memory:".to_string(),
        public_base_url: Some("https://badges.example.test/".to_string()),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone())
        .await
        .expect("dependencies")
        .into_state();
    let task_id = format!("task-{}", uuid::Uuid::new_v4());
    TaskStore::new(state.db.pool(), &TenantContext::default())
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.clone())),
            prompt: "badge svg".to_string(),
            workspace_path: None,
            created_by_user_id: Some(ALICE.to_string()),
        })
        .await
        .expect("task");
    let store = DatabaseSessionStore::new(Arc::clone(&state.db));
    let template = store.create_session(&request()).await.expect("create").pop().expect("id");
    let mut session = store.get_session(&template).await.expect("get").expect("session");
    let session_id = uuid::Uuid::new_v4().to_string();
    session.session.id = session_id.clone();
    session.session.status = SessionStatus::Completed;
    store.insert_session(session, Some(task_id), None).await.expect("insert");
    let at = unix_now() - 3_600;
    let fingerprints = RepoFingerprints {
        repo: "a".repeat(64),
        project: "b".repeat(64),
    };
    let commit = |id: char, lines| CommitStats {
        sha: std::iter::repeat_n(id, 40).collect(),
        parents: vec!["0".repeat(40)],
        authored_at: "2026-11-01T08:00:00Z".to_string(),
        committed_at: 0,
        lines_added: lines,
        lines_removed: 3,
        doc_lines_delta: 0,
        patch_id_sha256: Some(std::iter::repeat_n(id, 64).collect()),
        message_digest_sha256: None,
    };
    let mut events = commit_events(&session_id, &fingerprints, &commit('1', 1_500), at);
    events.extend(commit_events(
        &session_id,
        &fingerprints,
        &commit('2', 250),
        at,
    ));
    events.push(pull_request_event(
        &session_id,
        &PullRequestAttribution {
            repo_fingerprint: fingerprints.repo.clone(),
            forge_kind: BadgeForgeKind::Github,
            number: 7,
            head_sha: "2".repeat(40),
            state: BadgePullRequestState::Opened,
        },
        at,
    ));
    events.push(SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: b"claude-opus".to_vec(),
        message_count: 1,
        response_summary: Vec::new(),
        has_tool_calls: false,
        usage: Some(
            TokenUsage {
                source: TokenUsageSource::ProviderReported,
                input_tokens: Some(1_200_000),
                output_tokens: Some(34_000),
                input_cached_tokens: Some(0),
                ..TokenUsage::default()
            }
            .into(),
        ),
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: at,
        capture: None,
    }));
    events.push(inventory_event(
        &session_id,
        &fingerprints.repo,
        &Inventory {
            code_loc: 2_500_000,
            doc_loc: 41_000,
            test_count: Some(1_204),
        },
        at,
    ));
    for event in events {
        store.add_session_event(&session_id, event).await.expect("event");
    }
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    BoundServer {
        base,
        http: reqwest::Client::new(),
        serve,
    }
}

/// Every category on, the handle written in another case than it is stored.
fn enabled_config() -> serde_json::Value {
    json!({
        "enabled": true,
        "handle": "Alice",
        "default_window": "7d",
        "default_theme": "dark",
        "visibility": {
            "expose_project_and_repo_counts": true,
            "expose_token_counts": true,
            "expose_token_breakdown": true,
            "expose_agent_families": true,
            "expose_autonomous_sessions": true,
            "expose_prevented_halts": true,
            "expose_deep_research": true,
            "expose_git_throughput": true,
            "expose_codebase_totals": true
        }
    })
}

struct Fetched {
    status: u16,
    headers: reqwest::header::HeaderMap,
    body: String,
}

impl Fetched {
    fn header(&self, name: &str) -> &str {
        self.headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or("")
    }
}

async fn get(server: &BoundServer, path: &str, if_none_match: Option<&str>) -> Fetched {
    let mut request = server.http.get(format!("{}{path}", server.base));
    if let Some(etag) = if_none_match {
        request = request.header("If-None-Match", etag);
    }
    let response = request.send().await.expect("get");
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    Fetched {
        status,
        headers,
        body: response.text().await.expect("body"),
    }
}

async fn put_config(server: &BoundServer, config: &serde_json::Value) -> (u16, String) {
    let response = server
        .http
        .put(format!(
            "{}/api/v1/user/telemetry-badge-config",
            server.base
        ))
        .header("X-User-Id", ALICE)
        .json(config)
        .send()
        .await
        .expect("put config");
    (
        response.status().as_u16(),
        response.text().await.expect("body"),
    )
}

/// The text of every `<text>` element, trimmed, in document order.
fn texts(document: &roxmltree::Document<'_>) -> Vec<String> {
    document
        .descendants()
        .filter(|node| node.has_tag_name("text"))
        .map(|node| node.text().unwrap_or("").trim().to_string())
        .collect()
}

/// Parse `svg` as XML and check the root's size.
fn parse_svg<'a>(svg: &'a str, height: &str) -> roxmltree::Document<'a> {
    let document = roxmltree::Document::parse(svg).expect("the badge is well-formed XML");
    let root = document.root_element();
    assert!(root.has_tag_name(("http://www.w3.org/2000/svg", "svg")));
    assert_eq!(root.attribute("width"), Some("880"));
    assert_eq!(root.attribute("height"), Some(height));
    assert_eq!(
        root.attribute("viewBox"),
        Some(format!("0 0 880 {height}").as_str())
    );
    document
}

fn assert_served_headers(fetched: &Fetched, content_type: &str) {
    assert_eq!(fetched.header("content-type"), content_type);
    assert_eq!(
        fetched.header("cache-control"),
        "public, max-age=300, stale-while-revalidate=3600"
    );
    assert_eq!(
        fetched.header("cross-origin-resource-policy"),
        "cross-origin"
    );
    assert_eq!(fetched.header("x-content-type-options"), "nosniff");
    assert_eq!(
        fetched.header("content-security-policy"),
        "default-src 'none'; style-src 'unsafe-inline'"
    );
    let etag = fetched.header("etag");
    let hex = etag
        .strip_prefix("\"ah-badge-v1-")
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or_else(|| panic!("ETag shape: {etag}"));
    assert!(
        hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        "{etag}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_public_telemetry_svg_endpoint_etag_and_themes() {
    let mut log = TestLog::new("test_public_telemetry_svg_endpoint_etag_and_themes");
    let server = start().await;
    let svg_path = "/badges/users/alice/telemetry.svg";

    // Until the owner enables it, the badge is the constant unavailable one.
    let before = get(&server, svg_path, None).await;
    log.line(format!("before: {} {}", before.status, before.body));
    assert_eq!(before.status, 404, "{}", log.hint());
    assert_eq!(before.header("cache-control"), "public, max-age=60");
    assert_eq!(before.header("etag"), "");
    parse_svg(&before.body, "128");

    let (status, body) = put_config(&server, &enabled_config()).await;
    log.line(format!("put: {status} {body}"));
    assert_eq!(status, 200, "{}", log.hint());
    let saved: TelemetryBadgeConfigResponse = serde_json::from_str(&body).expect("config");
    assert_eq!(
        saved.config.handle.as_deref(),
        Some("alice"),
        "stored lowercase"
    );
    assert_eq!(saved.revision, 1);

    // The default (dark, 7 d, full) card.
    let dark = get(&server, svg_path, None).await;
    log.line(format!(
        "dark: {} {:?}\n{}",
        dark.status, dark.headers, dark.body
    ));
    assert_eq!(dark.status, 200, "{}", log.hint());
    assert_served_headers(&dark, "image/svg+xml; charset=utf-8");
    let document = parse_svg(&dark.body, "232");
    let text = texts(&document);
    assert_eq!(
        text[0],
        "AGENT HARBOR LIVE TELEMETRY \u{2014} @alice",
        "{}",
        log.hint()
    );
    assert_eq!(
        text[1],
        "1 project \u{b7} 1 repo \u{b7} badges.example.test/badges/users/alice/telemetry.svg"
    );
    for expected in [
        "1.23M tokens",
        "0 cached \u{b7} 1.2M in \u{b7} 34k out",
        "1 run",
        "2 commits",
        "1 PR \u{b7} +1.75k / -6 LOC",
        "2.5M+ LOC",
        "41k doc LOC \u{b7} 1,204 tests",
    ] {
        assert!(
            text.iter().any(|node| node == expected),
            "{expected}: {text:?}"
        );
    }

    // Deterministic: the same request is the same bytes and the same tag.
    let again = get(&server, svg_path, None).await;
    assert_eq!(
        (again.body.as_str(), again.header("etag")),
        (dark.body.as_str(), dark.header("etag"))
    );
    // The handle is looked up case-insensitively.
    let upper = get(&server, "/badges/users/ALICE/telemetry.svg", None).await;
    assert_eq!(upper.body, dark.body);

    // The light theme: another palette, the same text, another tag.
    let light = get(&server, &format!("{svg_path}?theme=light"), None).await;
    assert_eq!(light.status, 200);
    assert_served_headers(&light, "image/svg+xml; charset=utf-8");
    let light_document = parse_svg(&light.body, "232");
    assert_eq!(texts(&light_document), text);
    assert!(light.body.contains("#F8FAFC") && !light.body.contains("#0B0F19"));
    assert!(dark.body.contains("#0B0F19"));
    assert_ne!(light.header("etag"), dark.header("etag"));

    // Every window: valid, highlighted where it applies, its own tag.
    let mut tags = vec![
        dark.header("etag").to_string(),
        light.header("etag").to_string(),
    ];
    for (window, outlined) in [("7d", 2), ("30d", 4), ("90d", 2)] {
        let fetched = get(&server, &format!("{svg_path}?window={window}"), None).await;
        assert_eq!(fetched.status, 200, "{window}");
        parse_svg(&fetched.body, "232");
        assert_eq!(
            fetched.body.matches("stroke-width=\"1.5\"").count(),
            1 + outlined,
            "{window}: the frame and the window's cards"
        );
        let compact = get(
            &server,
            &format!("{svg_path}?window={window}&compact=true"),
            None,
        )
        .await;
        assert_eq!(compact.status, 200);
        let compact_document = parse_svg(&compact.body, "128");
        let compact_text = texts(&compact_document);
        assert_eq!(compact_text.len(), 2 + 4 * 3, "one row of four cards");
        if window != "7d" {
            tags.push(fetched.header("etag").to_string());
        }
        tags.push(compact.header("etag").to_string());
    }
    let distinct: std::collections::BTreeSet<_> = tags.iter().collect();
    assert_eq!(
        distinct.len(),
        tags.len(),
        "each rendering has its own tag: {tags:?}"
    );

    // Conditional requests: the held tag is 304 with no body, another 200.
    let etag = dark.header("etag").to_string();
    let not_modified = get(&server, svg_path, Some(&etag)).await;
    assert_eq!(not_modified.status, 304, "{}", log.hint());
    assert!(not_modified.body.is_empty());
    assert_eq!(not_modified.header("etag"), etag);
    assert_eq!(
        not_modified.header("cache-control"),
        "public, max-age=300, stale-while-revalidate=3600"
    );
    let listed = get(&server, svg_path, Some(&format!("\"x\", W/{etag}"))).await;
    assert_eq!(listed.status, 304);
    let stale = get(&server, svg_path, Some("\"ah-badge-v1-0000000000000000\"")).await;
    assert_eq!(stale.status, 200);

    // Values outside the allowed ones are refused, whoever the handle is.
    for query in ["window=1d", "theme=blue", "compact=yes"] {
        assert_eq!(
            get(&server, &format!("{svg_path}?{query}"), None).await.status,
            400
        );
        assert_eq!(
            get(
                &server,
                &format!("/badges/users/nobody/telemetry.svg?{query}"),
                None
            )
            .await
            .status,
            400
        );
    }

    // The JSON badge carries the same numbers.
    let json_path = "/api/v1/users/alice/telemetry-badge.json";
    let fetched = get(&server, json_path, None).await;
    log.line(format!("json: {} {}", fetched.status, fetched.body));
    assert_eq!(fetched.status, 200, "{}", log.hint());
    assert_served_headers(&fetched, "application/json");
    let badge: TelemetryBadgeJson = serde_json::from_str(&fetched.body).expect("json");
    assert_eq!(badge.handle, "alice");
    assert_eq!(badge.windows.days_7.commits, Some(2));
    assert_eq!(badge.windows.days_7.lines_added, Some(1_750));
    assert_eq!(badge.windows.days_7.tokens_total, Some(1_234_000));
    let codebase = badge.codebase.expect("codebase");
    assert_eq!(
        (codebase.tests, codebase.tests_partial),
        (Some(1_204), Some(false))
    );
    let json_tag = fetched.header("etag").to_string();
    assert_eq!(get(&server, json_path, Some(&json_tag)).await.status, 304);

    // Hiding a category changes the card and its tag immediately (the save
    // drops the materialized rollup).
    let mut hidden = enabled_config();
    hidden["visibility"]["expose_git_throughput"] = json!(false);
    assert_eq!(put_config(&server, &hidden).await.0, 200);
    let masked = get(&server, svg_path, Some(&etag)).await;
    assert_eq!(masked.status, 200, "the held tag no longer matches");
    assert_ne!(masked.header("etag"), etag);
    let masked_text = texts(&parse_svg(&masked.body, "232"));
    assert!(!masked_text.iter().any(|node| node == "2 commits"));
    assert_eq!(
        masked_text.iter().filter(|node| *node == "\u{2014} (private)").count(),
        6,
        "three Git cards, value and sub-label"
    );
    let masked_json: TelemetryBadgeJson =
        serde_json::from_str(&get(&server, json_path, None).await.body).expect("json");
    assert_eq!(
        masked_json.windows.days_7.commits, None,
        "private is null, not 0"
    );
}
