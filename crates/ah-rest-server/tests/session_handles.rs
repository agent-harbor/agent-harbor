// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session handles on the hub (`specs/Session-Handles.md` M4): the REST
//! `Session` carries the handle (SH-AREQ6), `GET /api/v1/sessions/resolve`
//! and every `{id}` route take a handle (SH-AREQ7), and a daemon's
//! registration is claimed in the registration's host scope without ever
//! being refused over a name (SH-AREQ5).
//!
//! Each test runs a real single-user server in-process, listening on a
//! loopback port, over its own SQLite database, and talks to it over HTTP:
//! no mock. Sessions reach it the way another machine's sessions do, through
//! `PUT /api/v1/sessions/{id}/direct`, which is what lets one test hold
//! sessions of several hosts.
//!
//! Each test writes every request and answer to its own log file and prints
//! the file's path and size only on failure.

use std::io::Write as _;
use std::path::PathBuf;

use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::{Server, ServerConfig};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

/// Every request a test makes and every answer it gets, for a failure to be
/// read against.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("session-handles");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn line(&mut self, text: &str) {
        let _ = writeln!(self.file, "{text}");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// A single-user server over its own database, and a client that logs.
struct Hub {
    base_url: String,
    client: reqwest::Client,
    log: TestLog,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<JoinHandle<()>>,
    executor: Vec<tokio::task::AbortHandle>,
    /// The hub's own database, for a test to stage what no request makes
    /// (a team-owned session, a session of the hub's own machine, a failing
    /// store).
    db: std::sync::Arc<ah_local_db::Database>,
    _dir: tempfile::TempDir,
}

impl Hub {
    async fn start(name: &str) -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: dir.path().join("hub.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(dir.path().join("recordings")),
            ..ServerConfig::default()
        };
        let deps = DefaultServerDependencies::new(config).await.expect("server state");
        let (state, executor) = deps.into_state_with_abort_handles();
        let db = state.db.clone();
        let server = Server::with_state(state.config.clone(), state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base_url = format!("http://{}", bound.local_addr());
        let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            bound
                .serve_with_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await
                .expect("server should run");
        });
        Self {
            base_url,
            client: reqwest::Client::new(),
            log: TestLog::new(name),
            shutdown: Some(shutdown),
            handle: Some(handle),
            executor,
            db,
            _dir: dir,
        }
    }

    /// `PUT /api/v1/sessions/{id}/direct` from the machine `origin`.
    async fn register(&mut self, session_id: &str, origin: &str, body: Value) -> (u16, Value) {
        let url = format!("{}/api/v1/sessions/{session_id}/direct", self.base_url);
        let request = self
            .client
            .put(&url)
            .header(ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER, origin)
            .json(&body);
        self.log.line(&format!("PUT {url} {body}"));
        self.send(request).await
    }

    /// `GET` of `path` (with `query`), under the server's base URL.
    async fn get(&mut self, path: &str, query: &[(&str, &str)]) -> (u16, Value) {
        let url = format!("{}{path}", self.base_url);
        self.log.line(&format!("GET {url} {query:?}"));
        let request = self.client.get(&url).query(query);
        self.send(request).await
    }

    /// `POST` of `body` to `path`, under the server's base URL.
    async fn post(&mut self, path: &str, body: Value) -> (u16, Value) {
        let url = format!("{}{path}", self.base_url);
        self.log.line(&format!("POST {url} {body}"));
        let request = self.client.post(&url).json(&body);
        self.send(request).await
    }

    /// Run `sql` on the hub's database: staging what no request makes.
    async fn execute(&mut self, sql: &str) {
        self.log.line(&format!("SQL {sql}"));
        sqlx::query(sql)
            .execute(self.db.pool())
            .await
            .expect("the staging statement runs");
    }

    async fn send(&mut self, request: reqwest::RequestBuilder) -> (u16, Value) {
        let response = request.send().await.expect("the server answers");
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        self.log.line(&format!("  -> {status} {text}"));
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        (status, body)
    }

    /// The log's path, for an assertion's message.
    fn hint(&self) -> String {
        format!("test log: {}", self.log.path.display())
    }

    async fn stop(mut self) {
        for executor in self.executor.drain(..) {
            executor.abort();
        }
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
    }
}

/// A running session of `host` named `name` (none: the hub generates one).
fn running(host: &str, name: Option<&str>) -> Value {
    let mut body = json!({ "status": "running", "agent": "claude", "host": host });
    if let Some(name) = name {
        body["name"] = json!(name);
    }
    body
}

/// The display of the handle a session or answer carries.
fn display(value: &Value) -> Option<&str> {
    value.get("handle")?.get("display")?.as_str()
}

/// SH-AREQ6: `GET /api/v1/sessions` and `GET /api/v1/sessions/{id}` carry
/// the handle, its display the full `host:name`; a child session shows its
/// parent's handle followed by its suffix.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq6_rest_session_carries_the_handle() {
    let mut hub = Hub::start("sh-areq6-rest-session").await;
    let (status, _) = hub
        .register(
            "s-named",
            "origin-a",
            running("nixos-ci-bare-002", Some("webui-term-links@agent-upgrades")),
        )
        .await;
    assert_eq!(status, 201, "{}", hub.hint());
    let (status, _) = hub
        .register(
            "s-named.corner-cases",
            "origin-a",
            running("nixos-ci-bare-002", None),
        )
        .await;
    assert_eq!(status, 201, "{}", hub.hint());

    let (status, session) = hub.get("/api/v1/sessions/s-named", &[]).await;
    assert_eq!(status, 200, "{}", hub.hint());
    assert_eq!(
        session["handle"],
        json!({
            "scope": "host",
            "qualifier": "nixos-ci-bare-002",
            "name": "webui-term-links@agent-upgrades",
            "display": "nixos-ci-bare-002:webui-term-links@agent-upgrades",
        }),
        "{}",
        hub.hint()
    );

    let (status, child) = hub.get("/api/v1/sessions/s-named.corner-cases", &[]).await;
    assert_eq!(status, 200, "{}", hub.hint());
    assert_eq!(
        display(&child),
        Some("nixos-ci-bare-002:webui-term-links@agent-upgrades.corner-cases"),
        "{}",
        hub.hint()
    );

    let (status, list) = hub.get("/api/v1/sessions", &[]).await;
    assert_eq!(status, 200, "{}", hub.hint());
    let listed = list["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == "s-named"))
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        display(&listed),
        Some("nixos-ci-bare-002:webui-term-links@agent-upgrades"),
        "{}",
        hub.hint()
    );
    hub.stop().await;
}

/// Three sessions: `term@mgr` held on two hosts, `solo` on one, and one
/// with a long id for the prefix rule.
async fn three_hosts(hub: &mut Hub) {
    for (id, host, name) in [
        ("s-a-term", "host-a", "term@mgr"),
        ("s-b-term", "host-b", "term@mgr"),
        ("prefix-session-solo", "host-a", "solo"),
    ] {
        let (status, _) = hub.register(id, "origin-a", running(host, Some(name))).await;
        assert_eq!(status, 201, "{id}: {}", hub.hint());
    }
}

/// SH-AREQ7: the resolve route answers a full handle, a unique short handle
/// and a unique id prefix with the session; a short handle held on two
/// hosts with `409` listing both; and a reference that names nothing with
/// `404`.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq7_resolve_route_full_short_and_ambiguous() {
    let mut hub = Hub::start("sh-areq7-resolve").await;
    three_hosts(&mut hub).await;

    for (reference, id) in [
        ("prefix-session-solo", "prefix-session-solo"),
        ("host-b:term@mgr", "s-b-term"),
        ("host-a:term@mgr", "s-a-term"),
        ("@solo", "prefix-session-solo"),
        ("prefix-ses", "prefix-session-solo"),
    ] {
        let (status, body) = hub.get("/api/v1/sessions/resolve", &[("ref", reference)]).await;
        assert_eq!(status, 200, "{reference}: {}", hub.hint());
        assert_eq!(body["id"], id, "{reference}: {}", hub.hint());
        assert!(
            body.get("superseded").is_none(),
            "{reference}: {}",
            hub.hint()
        );
    }

    for reference in ["@term@mgr", "term@mgr"] {
        let (status, body) = hub.get("/api/v1/sessions/resolve", &[("ref", reference)]).await;
        assert_eq!(status, 409, "{reference}: {}", hub.hint());
        assert_eq!(
            body["code"],
            "ambiguous_session_reference",
            "{}",
            hub.hint()
        );
        let mut candidates: Vec<(String, String)> = body["candidates"]
            .as_array()
            .map(|candidates| {
                candidates
                    .iter()
                    .map(|candidate| {
                        (
                            candidate["id"].as_str().unwrap_or_default().to_string(),
                            display(candidate).unwrap_or_default().to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        candidates.sort();
        assert_eq!(
            candidates,
            [
                ("s-a-term".to_string(), "host-a:term@mgr".to_string()),
                ("s-b-term".to_string(), "host-b:term@mgr".to_string()),
            ],
            "{reference}: {}",
            hub.hint()
        );
    }

    for reference in ["host-c:term@mgr", "@nobody", "zzzz-no-such-session", "pre"] {
        let (status, _) = hub.get("/api/v1/sessions/resolve", &[("ref", reference)]).await;
        assert_eq!(status, 404, "{reference}: {}", hub.hint());
    }
    hub.stop().await;
}

/// SH-AREQ7: `GET /api/v1/sessions/{handle}` answers with the session the
/// handle names, in full or short form and percent-encoded or not, and
/// `409` with the candidates for an ambiguous one.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq7_rest_routes_accept_a_handle() {
    let mut hub = Hub::start("sh-areq7-routes").await;
    three_hosts(&mut hub).await;

    for path in [
        "/api/v1/sessions/host-a:solo",
        "/api/v1/sessions/host-a%3Asolo",
        "/api/v1/sessions/@solo",
        "/api/v1/sessions/%40solo",
        "/api/v1/sessions/prefix-ses",
    ] {
        let (status, body) = hub.get(path, &[]).await;
        assert_eq!(status, 200, "{path}: {}", hub.hint());
        assert_eq!(body["id"], "prefix-session-solo", "{path}: {}", hub.hint());
        assert_eq!(
            display(&body),
            Some("host-a:solo"),
            "{path}: {}",
            hub.hint()
        );
    }
    let (status, body) = hub.get("/api/v1/sessions/host-b:term@mgr", &[]).await;
    assert_eq!(
        (status, body["id"].clone()),
        (200, json!("s-b-term")),
        "{}",
        hub.hint()
    );

    let (status, body) = hub.get("/api/v1/sessions/@term@mgr", &[]).await;
    assert_eq!(status, 409, "{}", hub.hint());
    assert_eq!(
        body["candidates"].as_array().map(Vec::len),
        Some(2),
        "{}",
        hub.hint()
    );
    let (status, _) = hub.get("/api/v1/sessions/@nobody", &[]).await;
    assert_eq!(status, 404, "{}", hub.hint());
    hub.stop().await;
}

/// SH-AREQ5: a second live session of the same host registering a held name
/// without `replace` is not refused: it is stored under a generated name,
/// which the answer carries, and the first keeps the name. Registering
/// again does not change the handle the hub gave.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq5_registration_conflict_gets_a_generated_name() {
    let mut hub = Hub::start("sh-areq5-conflict").await;
    let (status, first) = hub
        .register(
            "s-first",
            "origin-a",
            running("build-07", Some("fix-parser")),
        )
        .await;
    assert_eq!(status, 201, "{}", hub.hint());
    assert_eq!(
        display(&first),
        Some("build-07:fix-parser"),
        "{}",
        hub.hint()
    );

    // An isolated daemon beside the primary one chose the same name.
    let (status, second) = hub
        .register(
            "s-second",
            "origin-b",
            running("build-07", Some("fix-parser")),
        )
        .await;
    assert_eq!(status, 201, "{}", hub.hint());
    let given = second["handle"]["name"].as_str().unwrap_or_default().to_string();
    assert_ne!(given, "fix-parser", "{}", hub.hint());
    assert!(
        ah_domain_types::session_handle::SessionName::parse(&given).is_ok()
            && given.split('-').count() == 3,
        "a generated name, adjective-noun-nn: {given:?}; {}",
        hub.hint()
    );
    assert_eq!(second["handle"]["qualifier"], "build-07", "{}", hub.hint());

    let (_, stored) = hub.get("/api/v1/sessions/s-second", &[]).await;
    assert_eq!(
        display(&stored),
        Some(format!("build-07:{given}").as_str()),
        "{}",
        hub.hint()
    );
    let (_, kept) = hub.get("/api/v1/sessions/s-first", &[]).await;
    assert_eq!(
        display(&kept),
        Some("build-07:fix-parser"),
        "{}",
        hub.hint()
    );

    let (status, again) = hub
        .register(
            "s-second",
            "origin-b",
            running("build-07", Some("fix-parser")),
        )
        .await;
    assert_eq!(status, 200, "{}", hub.hint());
    assert_eq!(again["handle"]["name"], json!(given), "{}", hub.hint());

    // Another host's session of the same name is in another scope.
    let (status, other) = hub
        .register(
            "s-other-host",
            "origin-c",
            running("build-08", Some("fix-parser")),
        )
        .await;
    assert_eq!(status, 201, "{}", hub.hint());
    assert_eq!(
        display(&other),
        Some("build-08:fix-parser"),
        "{}",
        hub.hint()
    );
    hub.stop().await;
}

/// SH-AREQ5: a registration with `replace` moves the hub's handle to it;
/// the session that held it keeps it in its record marked superseded, and
/// the handle resolves to the new holder.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq5_registration_replace_moves_the_handle() {
    let mut hub = Hub::start("sh-areq5-replace").await;
    let (status, _) =
        hub.register("s-old", "origin-a", running("build-07", Some("fix-parser"))).await;
    assert_eq!(status, 201, "{}", hub.hint());
    let mut replacing = running("build-07", Some("fix-parser"));
    replacing["replace"] = json!(true);
    let (status, new) = hub.register("s-new", "origin-a", replacing).await;
    assert_eq!(status, 201, "{}", hub.hint());
    assert_eq!(display(&new), Some("build-07:fix-parser"), "{}", hub.hint());

    let (_, resolved) = hub
        .get(
            "/api/v1/sessions/resolve",
            &[("ref", "build-07:fix-parser")],
        )
        .await;
    assert_eq!(resolved["id"], "s-new", "{}", hub.hint());
    let (_, current) = hub.get("/api/v1/sessions/s-new", &[]).await;
    assert!(
        current["handle"].get("superseded").is_none(),
        "{}",
        hub.hint()
    );
    let (_, old) = hub.get("/api/v1/sessions/s-old", &[]).await;
    assert_eq!(display(&old), Some("build-07:fix-parser"), "{}", hub.hint());
    assert_eq!(old["handle"]["superseded"], true, "{}", hub.hint());
    hub.stop().await;
}

/// The ids of the candidates an ambiguous answer lists, sorted.
fn candidate_ids(body: &Value) -> Vec<String> {
    let mut ids: Vec<String> = body["candidates"]
        .as_array()
        .map(|candidates| {
            candidates
                .iter()
                .filter_map(|candidate| candidate["id"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    ids.sort();
    ids
}

/// Make `session_id` a session of a team the caller has not selected, as
/// `POST /api/v1/sessions` under another team writes it: a single-user
/// caller is org-level, so such a session is one it may not address.
async fn owned_by_another_team(hub: &mut Hub, session_id: &str) {
    hub.execute(&format!(
        "UPDATE sessions SET team_id = 'team-elsewhere' WHERE id = '{session_id}'"
    ))
    .await;
}

/// SH-AREQ7: a reference the path rewrite resolved to a session the caller
/// may not address is answered `404` naming the reference as sent; the
/// answer never discloses the id it resolved to.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq7_refused_path_reference_is_named_as_sent() {
    let mut hub = Hub::start("sh-areq7-refused-reference").await;
    three_hosts(&mut hub).await;
    owned_by_another_team(&mut hub, "s-b-term").await;

    let (status, body) = hub.get("/api/v1/sessions/host-b:term@mgr", &[]).await;
    assert_eq!(status, 404, "{}", hub.hint());
    let text = body.to_string();
    assert!(
        text.contains("host-b:term@mgr"),
        "names the reference: {}",
        hub.hint()
    );
    assert!(
        !text.contains("s-b-term"),
        "discloses no resolved id: {}",
        hub.hint()
    );
    hub.stop().await;
}

/// SH-AREQ7: a `{id}` reference that names several sessions counts only
/// those the caller may address, as the resolve route does: one visible
/// candidate is the session (on a sub-route too), none is `404`, several
/// are `409`.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq7_path_reference_counts_only_visible_candidates() {
    let mut hub = Hub::start("sh-areq7-visible-candidates").await;
    three_hosts(&mut hub).await;
    owned_by_another_team(&mut hub, "s-b-term").await;

    let (status, body) = hub.get("/api/v1/sessions/@term@mgr", &[]).await;
    assert_eq!(
        (status, body["id"].clone()),
        (200, json!("s-a-term")),
        "{}",
        hub.hint()
    );
    let (status, body) = hub.get("/api/v1/sessions/resolve", &[("ref", "@term@mgr")]).await;
    assert_eq!(
        (status, body["id"].clone()),
        (200, json!("s-a-term")),
        "{}",
        hub.hint()
    );
    let (status, body) = hub.get("/api/v1/sessions/@term@mgr/info", &[]).await;
    assert_eq!(status, 200, "{}", hub.hint());
    assert_eq!(body["fleet"]["leader"], "host-a", "{}", hub.hint());

    owned_by_another_team(&mut hub, "s-a-term").await;
    let (status, body) = hub.get("/api/v1/sessions/@term@mgr", &[]).await;
    assert_eq!(status, 404, "{}", hub.hint());
    let text = body.to_string();
    assert!(
        text.contains("@term@mgr"),
        "names the reference: {}",
        hub.hint()
    );
    assert!(
        !text.contains("s-a-term") && !text.contains("s-b-term"),
        "{}",
        hub.hint()
    );
    hub.stop().await;
}

/// SH-AREQ7: a sub-route reached by a handle serves the session the handle
/// names, with the query string kept.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq7_sub_routes_reach_the_session_through_a_handle() {
    let mut hub = Hub::start("sh-areq7-sub-routes").await;
    three_hosts(&mut hub).await;

    for (path, leader) in [
        ("/api/v1/sessions/host-b:term@mgr/info", "host-b"),
        ("/api/v1/sessions/host-a%3Aterm%40mgr/info", "host-a"),
        ("/api/v1/sessions/@solo/info", "host-a"),
    ] {
        let (status, body) = hub.get(path, &[]).await;
        assert_eq!(status, 200, "{path}: {}", hub.hint());
        assert_eq!(body["fleet"]["leader"], leader, "{path}: {}", hub.hint());
    }
    let (status, _) = hub.get("/api/v1/sessions/@solo/events/history", &[("limit", "1")]).await;
    assert_eq!(status, 200, "{}", hub.hint());
    let (status, _) = hub.get("/api/v1/sessions/@nobody/events/history", &[]).await;
    assert_eq!(status, 404, "{}", hub.hint());
    hub.stop().await;
}

/// SH-AREQ7: an id prefix shared by two top-level sessions is ambiguous
/// however many children one of them has; children are matched only when
/// the prefix names no top-level session.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq7_prefix_stays_ambiguous_beside_many_children() {
    let mut hub = Hub::start("sh-areq7-prefix-children").await;
    let (status, _) = hub.register("pfx-aaaa", "origin-a", running("host-a", None)).await;
    assert_eq!(status, 201, "{}", hub.hint());
    for child in 0..64 {
        let id = format!("pfx-aaaa.c{child:02}");
        let (status, _) = hub.register(&id, "origin-a", running("host-a", None)).await;
        assert_eq!(status, 201, "{id}: {}", hub.hint());
    }
    let (status, _) = hub.register("pfx-bbbb", "origin-a", running("host-a", None)).await;
    assert_eq!(status, 201, "{}", hub.hint());

    let (status, body) = hub.get("/api/v1/sessions/resolve", &[("ref", "pfx-")]).await;
    assert_eq!(status, 409, "{}", hub.hint());
    assert_eq!(
        candidate_ids(&body),
        ["pfx-aaaa", "pfx-bbbb"],
        "{}",
        hub.hint()
    );
    for (reference, id) in [
        ("pfx-a", "pfx-aaaa"),
        ("pfx-b", "pfx-bbbb"),
        ("pfx-aaaa.c63", "pfx-aaaa.c63"),
        ("pfx-a.c07", "pfx-aaaa.c07"),
    ] {
        let (status, body) = hub.get("/api/v1/sessions/resolve", &[("ref", reference)]).await;
        assert_eq!(
            (status, body["id"].clone()),
            (200, json!(id)),
            "{reference}: {}",
            hub.hint()
        );
    }
    let (status, body) = hub.get("/api/v1/sessions/resolve", &[("ref", "pfx-a.c6")]).await;
    assert_eq!(status, 409, "{}", hub.hint());
    assert_eq!(
        candidate_ids(&body),
        [
            "pfx-aaaa.c60",
            "pfx-aaaa.c61",
            "pfx-aaaa.c62",
            "pfx-aaaa.c63"
        ],
        "{}",
        hub.hint()
    );
    hub.stop().await;
}

/// SH-AREQ1/SH-AREQ6: a dotted id whose head names no session is a session
/// of its own and shows its own handle; it keeps showing it after a session
/// with that head appears.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq6_dotted_id_that_is_not_a_child_keeps_its_handle() {
    let mut hub = Hub::start("sh-areq6-dotted-id").await;
    let (status, answer) = hub
        .register(
            "imported.bar",
            "origin-a",
            running("build-07", Some("dotted")),
        )
        .await;
    assert_eq!(status, 201, "{}", hub.hint());
    assert_eq!(display(&answer), Some("build-07:dotted"), "{}", hub.hint());
    let (_, shown) = hub.get("/api/v1/sessions/imported.bar", &[]).await;
    assert_eq!(display(&shown), Some("build-07:dotted"), "{}", hub.hint());

    let (status, _) = hub.register("imported", "origin-a", running("build-07", Some("head"))).await;
    assert_eq!(status, 201, "{}", hub.hint());
    let (_, shown) = hub.get("/api/v1/sessions/imported.bar", &[]).await;
    assert_eq!(display(&shown), Some("build-07:dotted"), "{}", hub.hint());
    let (status, body) = hub.get("/api/v1/sessions/resolve", &[("ref", "build-07:dotted")]).await;
    assert_eq!(
        (status, body["id"].clone()),
        (200, json!("imported.bar")),
        "{}",
        hub.hint()
    );
    hub.stop().await;
}

/// SH-AREQ5: a registration the store fails to write for any reason other
/// than a concurrent registration is a server error, not a `409` that would
/// tell the daemon the session id belongs to another machine.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq5_registration_store_failure_is_a_server_error() {
    let mut hub = Hub::start("sh-areq5-store-failure").await;
    hub.execute(
        "CREATE TRIGGER refuse_handles BEFORE INSERT ON session_handles \
         BEGIN SELECT RAISE(ABORT, 'staged store failure'); END",
    )
    .await;
    let (status, body) = hub
        .register(
            "s-unwritable",
            "origin-a",
            running("build-07", Some("fix-parser")),
        )
        .await;
    assert_eq!(status, 500, "{}", hub.hint());
    assert_ne!(body["code"], "session_conflict", "{}", hub.hint());
    hub.stop().await;
}

/// SH-AREQ5: a registration that names no host is claimed in the hub's own
/// host scope, where its `replace` is not honoured: another machine's
/// session never takes a name from one of the hub's own sessions.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq5_hostless_registration_cannot_replace_a_hub_session() {
    let mut hub = Hub::start("sh-areq5-hostless-replace").await;
    let tenant = ah_local_db::TenantContext::default();
    let mut own = ah_local_db::SessionRecord::new("s-hub-own", "running", "2026-11-06T08:00:00Z");
    own.runtime_config = Some(r#"{"session_name":"hub-local"}"#.to_string());
    ah_local_db::SessionStore::for_database(&hub.db, &tenant)
        .insert(&own)
        .await
        .expect("the hub's own session is written");

    let (status, answer) = hub
        .register(
            "s-remote",
            "origin-a",
            json!({ "status": "running", "agent": "claude", "name": "hub-local", "replace": true }),
        )
        .await;
    assert_eq!(status, 201, "{}", hub.hint());
    let qualifier = ah_domain_types::session_handle::this_host_qualifier();
    assert_eq!(
        answer["handle"]["qualifier"],
        json!(qualifier),
        "{}",
        hub.hint()
    );
    assert_ne!(answer["handle"]["name"], "hub-local", "{}", hub.hint());
    let (status, body) = hub
        .get(
            "/api/v1/sessions/resolve",
            &[("ref", &format!("{qualifier}:hub-local"))],
        )
        .await;
    assert_eq!(
        (status, body["id"].clone()),
        (200, json!("s-hub-own")),
        "{}",
        hub.hint()
    );
    hub.stop().await;
}

/// SH-AREQ5: `POST /api/v1/sessions` asking for a name a live session of
/// this machine holds is refused `409`, naming the holder.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq5_create_with_a_held_name_names_the_holder() {
    let mut hub = Hub::start("sh-areq5-create-held").await;
    let host = ah_domain_types::session_handle::this_host_qualifier();
    let (status, _) = hub.register("s-holder", "origin-a", running(&host, Some("held-here"))).await;
    assert_eq!(status, 201, "{}", hub.hint());

    let (status, body) = hub
        .post(
            "/api/v1/sessions",
            json!({ "prompt": "fix the parser", "name": "held-here" }),
        )
        .await;
    assert_eq!(status, 409, "{}", hub.hint());
    let detail = body["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("held-here") && detail.contains("s-holder"),
        "names the name and its holder: {detail:?}; {}",
        hub.hint()
    );
    hub.stop().await;
}

/// The ids of a list answer's items, sorted.
fn listed_ids(list: &Value) -> Vec<String> {
    let mut ids: Vec<String> = list["items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["id"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    ids.sort();
    ids
}

/// `GET /api/v1/sessions` narrows by handle, by manager and by parent
/// (`specs/REST-Service/API.md` § List Sessions): a full handle in its
/// scope, a name in every scope, the `@<manager>` suffix of the name, and
/// the direct children of a session. The total counts only the matches, so
/// a narrowed list pages like any other, and a value that cannot be a
/// handle or a manager is refused rather than matching nothing.
#[tokio::test(flavor = "multi_thread")]
async fn the_list_filters_by_handle_manager_and_parent() {
    let mut hub = Hub::start("list-identity-filters").await;
    three_hosts(&mut hub).await;
    let (status, _) = hub
        .register(
            "s-a-boss",
            "origin-a",
            running("host-a", Some("other@boss")),
        )
        .await;
    assert_eq!(status, 201, "{}", hub.hint());
    // A child, shown as `host-a:term@mgr.corner`, holds no handle of its own.
    let (status, _) = hub.register("s-a-term.corner", "origin-a", running("host-a", None)).await;
    assert_eq!(status, 201, "{}", hub.hint());
    // `s-b-term` is a child of `s-a-term` (`parentSessionIds`), and
    // `s-a-boss` a child of a session whose id differs only in case.
    hub.execute("UPDATE sessions SET parent_session_ids = '[\"s-a-term\"]' WHERE id = 's-b-term'")
        .await;
    hub.execute("UPDATE sessions SET parent_session_ids = '[\"S-A-TERM\"]' WHERE id = 's-a-boss'")
        .await;

    for (query, expected) in [
        (vec![("handle", "host-a:term@mgr")], vec!["s-a-term"]),
        (vec![("handle", "@term@mgr")], vec!["s-a-term", "s-b-term"]),
        (vec![("handle", "term@mgr")], vec!["s-a-term", "s-b-term"]),
        (vec![("handle", "solo")], vec!["prefix-session-solo"]),
        (vec![("handle", "host-c:term@mgr")], vec![]),
        (vec![("handle", "host-a:term@mgr.corner")], vec![]),
        (vec![("manager", "mgr.corner")], vec![]),
        (vec![("manager", "mgr")], vec!["s-a-term", "s-b-term"]),
        (vec![("manager", "@boss")], vec!["s-a-boss"]),
        (vec![("manager", "boss"), ("handle", "@term@mgr")], vec![]),
        (vec![("parentSessionId", "s-a-term")], vec!["s-b-term"]),
        (
            vec![("parentSessionId", "s-a-term"), ("manager", "mgr")],
            vec!["s-b-term"],
        ),
    ] {
        let (status, list) = hub.get("/api/v1/sessions", &query).await;
        assert_eq!(status, 200, "{query:?}: {}", hub.hint());
        assert_eq!(listed_ids(&list), expected, "{query:?}: {}", hub.hint());
        assert_eq!(list["total"], expected.len(), "{query:?}: {}", hub.hint());
    }

    // A narrowed list pages: one of two per page, the total still two.
    let (status, list) = hub.get("/api/v1/sessions", &[("manager", "mgr"), ("perPage", "1")]).await;
    assert_eq!(status, 200, "{}", hub.hint());
    assert_eq!(listed_ids(&list).len(), 1, "{}", hub.hint());
    assert_eq!(list["total"], 2, "{}", hub.hint());

    for query in [
        [("handle", "Not A Handle")],
        [("manager", "a@b")],
        [("manager", "")],
        [("parentSessionId", "")],
    ] {
        let (status, _) = hub.get("/api/v1/sessions", &query).await;
        assert_eq!(status, 400, "{query:?}: {}", hub.hint());
    }
    hub.stop().await;
}

/// A `{id}` reference the store fails to read is answered `503`, not the
/// route's `404` (`specs/REST-Service/API.md` § Get Session): a store that
/// cannot answer has not shown that the handle names nothing, and the CLI
/// reported such a `404` for a handle `ah session list` was showing.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq7_a_path_reference_the_store_cannot_read_is_not_a_404() {
    let mut hub = Hub::start("sh-areq7-store-failure").await;
    three_hosts(&mut hub).await;
    let (status, body) = hub.get("/api/v1/sessions/host-a:term@mgr", &[]).await;
    assert_eq!(status, 200, "{}", hub.hint());
    assert_eq!(body["id"], "s-a-term", "{}", hub.hint());

    // The handle table becomes unreadable: the reference cannot be resolved.
    hub.execute("ALTER TABLE session_handles RENAME TO session_handles_unreadable")
        .await;
    let (status, body) = hub.get("/api/v1/sessions/host-a:term@mgr", &[]).await;
    assert_eq!(status, 503, "{}", hub.hint());
    let detail = body["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("host-a:term@mgr"),
        "{detail}: {}",
        hub.hint()
    );
    assert!(
        !detail.contains("session_handles"),
        "no store detail before authentication: {detail}"
    );
    hub.stop().await;
}
