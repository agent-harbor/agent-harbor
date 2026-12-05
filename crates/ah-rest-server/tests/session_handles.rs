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
    /// The hub's lifecycle journal, whose records are the feed's frames.
    journal: Option<ah_rest_server::session_lifecycle::SessionLifecycleJournal>,
    _dir: tempfile::TempDir,
}

impl Hub {
    async fn start(name: &str) -> Self {
        Self::start_with(name, |_| {}).await
    }

    /// A hub whose configuration `configure` adjusts first.
    async fn start_with(name: &str, configure: impl FnOnce(&mut ServerConfig)) -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: dir.path().join("hub.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(dir.path().join("recordings")),
            ..ServerConfig::default()
        };
        configure(&mut config);
        let deps = DefaultServerDependencies::new(config).await.expect("server state");
        let (state, executor) = deps.into_state_with_abort_handles();
        let db = state.db.clone();
        let journal = state.session_store.session_lifecycle();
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
            journal,
            _dir: dir,
        }
    }

    /// The lifecycle frames of `session_id`, in order, as
    /// `<kind> <same|changed> <handle display>`: `same` when the frame's
    /// status is its previous status (a rename or an executor change), `-`
    /// for a frame without a handle.
    fn frame_handles(&self, session_id: &str) -> Vec<String> {
        let journal = self.journal.as_ref().expect("the hub keeps a lifecycle journal");
        journal
            .replay_after(0)
            .unwrap_or_default()
            .iter()
            .filter(|record| record.event.session_id == session_id)
            .map(|record| {
                let event = &record.event;
                let kind = serde_json::to_value(event.kind).expect("kind");
                let same = event.previous_status.as_ref() == Some(&event.status);
                format!(
                    "{} {} {}",
                    kind.as_str().unwrap_or("?"),
                    if same { "same" } else { "changed" },
                    event.handle.as_ref().map_or("-", |handle| handle.display.as_str()),
                )
            })
            .collect()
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

    /// `PUT` of `body` to `path`, under the server's base URL.
    async fn put(&mut self, path: &str, body: Value) -> (u16, Value) {
        let url = format!("{}{path}", self.base_url);
        self.log.line(&format!("PUT {url} {body}"));
        let request = self.client.put(&url).json(&body);
        self.send(request).await
    }

    /// `PATCH` of `body` to `path`, under the server's base URL.
    async fn patch(&mut self, path: &str, body: Value) -> (u16, Value) {
        let url = format!("{}{path}", self.base_url);
        self.log.line(&format!("PATCH {url} {body}"));
        let request = self.client.patch(&url).json(&body);
        self.send(request).await
    }

    /// `DELETE` of `path`, under the server's base URL.
    async fn delete(&mut self, path: &str) -> (u16, Value) {
        let url = format!("{}{path}", self.base_url);
        self.log.line(&format!("DELETE {url}"));
        let request = self.client.delete(&url);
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

// ---------------------------------------------------------------------------
// Responsibilities (SH-AREQ9, SH-AREQ10)
// ---------------------------------------------------------------------------

/// Bind `label` to `handle` over REST, requiring success.
async fn bind(hub: &mut Hub, label: &str, handle: &str) -> Value {
    let (status, body) = hub
        .put(
            &format!("/api/v1/responsibilities/{label}"),
            json!({ "handle": handle }),
        )
        .await;
    assert_eq!(status, 200, "bind {label} to {handle}: {}", hub.hint());
    body
}

/// `GET /api/v1/sessions/resolve?ref=responsibility:<label>`.
async fn resolve_responsibility(hub: &mut Hub, label: &str) -> (u16, Value) {
    let reference = format!("responsibility:{label}");
    hub.get("/api/v1/sessions/resolve", &[("ref", reference.as_str())]).await
}

/// The session `id` re-registered as ended at `ended_at`.
fn ended(host: &str, name: &str, ended_at: &str) -> Value {
    json!({
        "status": "completed",
        "agent": "claude",
        "host": host,
        "name": name,
        "endedAt": ended_at,
    })
}

/// The binding `label` in `GET /api/v1/responsibilities`.
async fn listed_binding(hub: &mut Hub, label: &str) -> Value {
    let (status, list) = hub.get("/api/v1/responsibilities", &[]).await;
    assert_eq!(status, 200, "{}", hub.hint());
    list["bindings"]
        .as_array()
        .and_then(|bindings| bindings.iter().find(|binding| binding["label"] == label))
        .cloned()
        .unwrap_or_else(|| panic!("{label} is not listed: {list}; {}", hub.hint()))
}

/// SH-AREQ9: a binding names the handle, not a session. A manager
/// relaunched in the same window with `--replace` takes the handle, and with
/// it the responsibility: `responsibility:main-manager` names the new
/// session, on the resolve route and on a `{id}` route, with nothing rebound,
/// and only the holder shows the responsibility.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq9_binding_follows_the_handle_to_its_replacement() {
    let mut hub = Hub::start("sh-areq9-binding-follows").await;
    let (status, _) = hub.register("s-old", "origin-m4", running("m4", Some("main-manager"))).await;
    assert_eq!(status, 201, "{}", hub.hint());
    let bound = bind(&mut hub, "main-manager", "m4:main-manager").await;
    assert_eq!(bound["holder"]["id"], "s-old", "{}", hub.hint());

    let (status, resolved) = resolve_responsibility(&mut hub, "main-manager").await;
    assert_eq!(status, 200, "{}", hub.hint());
    assert_eq!(resolved["id"], "s-old", "{}", hub.hint());

    // The manager is relaunched in its window, taking the handle over.
    let mut relaunch = running("m4", Some("main-manager"));
    relaunch["replace"] = json!(true);
    let (status, _) = hub.register("s-new", "origin-m4", relaunch).await;
    assert_eq!(status, 201, "{}", hub.hint());

    let (status, resolved) = resolve_responsibility(&mut hub, "main-manager").await;
    assert_eq!(status, 200, "{}", hub.hint());
    assert_eq!(
        resolved["id"],
        "s-new",
        "the binding follows the handle to its replacement: {}",
        hub.hint()
    );
    assert!(resolved.get("superseded").is_none(), "{}", hub.hint());
    // A `{id}` route takes the responsibility as well (SH-AREQ7 step 2).
    let (status, by_path) = hub.get("/api/v1/sessions/responsibility:main-manager", &[]).await;
    assert_eq!(status, 200, "{}", hub.hint());
    assert_eq!(by_path["id"], "s-new", "{}", hub.hint());
    // Nothing was rebound: the binding still names the handle.
    let listed = listed_binding(&mut hub, "main-manager").await;
    assert_eq!(listed["handle"], "m4:main-manager", "{}", hub.hint());
    assert_eq!(listed["holder"]["id"], "s-new", "{}", hub.hint());
    // The REST session carries the responsibility on the holder only.
    let (_, new) = hub.get("/api/v1/sessions/s-new", &[]).await;
    assert_eq!(
        new["responsibilities"],
        json!(["main-manager"]),
        "{}",
        hub.hint()
    );
    let (_, old) = hub.get("/api/v1/sessions/s-old", &[]).await;
    assert!(
        old.get("responsibilities").is_none(),
        "the superseded session is not the holder: {old}; {}",
        hub.hint()
    );
    hub.stop().await;
}

/// SH-AREQ9: a label bound to nothing is `404`. A bound handle whose holder
/// has ended is `410` with the last holder's id and handle, on the resolve
/// route and on a `{id}` route; it never resolves to the ended session (the
/// exception SH-AREQ7 states for responsibilities, where a handle would).
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq9_unbound_label_is_404_and_ended_holder_is_410() {
    let mut hub = Hub::start("sh-areq9-404-410").await;
    let (status, body) = resolve_responsibility(&mut hub, "nobody").await;
    assert_eq!(status, 404, "{}", hub.hint());
    assert_eq!(body["code"], "responsibility_not_bound", "{}", hub.hint());

    let (status, _) = hub.register("s-1", "origin-m4", running("m4", Some("main-manager"))).await;
    assert_eq!(status, 201, "{}", hub.hint());
    bind(&mut hub, "main-manager", "m4:main-manager").await;
    let (status, _) = hub
        .register(
            "s-1",
            "origin-m4",
            ended("m4", "main-manager", "2026-11-17T15:07:00Z"),
        )
        .await;
    assert!((200..300).contains(&status), "{}", hub.hint());

    // The handle itself still resolves to its last holder, flagged.
    let (status, by_handle) =
        hub.get("/api/v1/sessions/resolve", &[("ref", "m4:main-manager")]).await;
    assert_eq!(status, 200, "{}", hub.hint());
    assert_eq!(by_handle["superseded"], true, "{}", hub.hint());

    // The responsibility does not.
    let (status, gone) = resolve_responsibility(&mut hub, "main-manager").await;
    assert_eq!(
        status,
        410,
        "an ended holder is not the holder: {gone}; {}",
        hub.hint()
    );
    assert_eq!(
        gone["code"],
        "responsibility_without_live_holder",
        "{}",
        hub.hint()
    );
    assert_eq!(gone["handle"], "m4:main-manager", "{}", hub.hint());
    assert_eq!(gone["lastHolder"]["id"], "s-1", "{}", hub.hint());
    assert_eq!(
        gone["lastHolder"]["handle"]["display"],
        "m4:main-manager",
        "{}",
        hub.hint()
    );
    let (status, by_path) = hub.get("/api/v1/sessions/responsibility:main-manager", &[]).await;
    assert_eq!(status, 410, "{by_path}; {}", hub.hint());
    assert_eq!(by_path["lastHolder"]["id"], "s-1", "{}", hub.hint());
    hub.stop().await;
}

/// SH-AREQ9: `responsibility` is never a qualifier. A device whose folded
/// name is `responsibility` gets `host-responsibility`, so its session's
/// `responsibility:<name>` stays a responsibility (bound to nothing here,
/// `404`), never that session's full handle; a workspace cannot be named
/// `responsibility`, and the domain refuses the slug for any scope.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq9_prefix_is_never_a_qualifier() {
    use ah_domain_types::session_handle::{
        RESERVED_HOST_QUALIFIER, SessionRef, check_scope_slug, is_valid_qualifier,
        qualifier_from_device_name,
    };
    let mut hub = Hub::start("sh-areq9-reserved-prefix").await;
    assert_eq!(
        qualifier_from_device_name("Responsibility"),
        RESERVED_HOST_QUALIFIER
    );
    assert!(!is_valid_qualifier("responsibility"), "{}", hub.hint());
    assert!(
        check_scope_slug("responsibility").is_err(),
        "{}",
        hub.hint()
    );
    assert!(
        check_scope_slug(" Responsibility ").is_err(),
        "{}",
        hub.hint()
    );
    assert!(
        check_scope_slug("responsibilities").is_ok(),
        "{}",
        hub.hint()
    );
    assert!(
        matches!(
            SessionRef::parse("responsibility:main-manager"),
            SessionRef::Responsibility { .. }
        ),
        "{}",
        hub.hint()
    );
    // An invalid label is not a responsibility, and never a full handle.
    assert_eq!(
        SessionRef::parse("Responsibility:a@b"),
        SessionRef::NotAHandle
    );

    let (status, registered) = hub
        .register(
            "s-resp",
            "origin-r",
            running("Responsibility", Some("main-manager")),
        )
        .await;
    assert_eq!(status, 201, "{}", hub.hint());
    assert_eq!(
        display(&registered),
        Some("host-responsibility:main-manager"),
        "{}",
        hub.hint()
    );
    let (status, body) = resolve_responsibility(&mut hub, "main-manager").await;
    assert_eq!(
        status,
        404,
        "`responsibility:main-manager` is not the device's handle: {body}; {}",
        hub.hint()
    );
    assert_eq!(body["code"], "responsibility_not_bound", "{}", hub.hint());
    let (status, by_handle) = hub
        .get(
            "/api/v1/sessions/resolve",
            &[("ref", "host-responsibility:main-manager")],
        )
        .await;
    assert_eq!(status, 200, "{}", hub.hint());
    assert_eq!(by_handle["id"], "s-resp", "{}", hub.hint());
    // A binding to a handle qualified by the reserved word is refused: it
    // could never be held.
    let (status, _) = hub
        .put(
            "/api/v1/responsibilities/x",
            json!({ "handle": "responsibility:main-manager" }),
        )
        .await;
    assert_eq!(status, 400, "{}", hub.hint());
    // A workspace named `responsibility` is refused when it is created.
    let (status, created) =
        hub.post("/api/v1/workspaces", json!({ "name": "responsibility" })).await;
    assert_eq!(status, 400, "{created}; {}", hub.hint());
    hub.stop().await;
}

/// The other sources of a label a test gives the hub: standing agents and
/// people (`specs/Cross-Agent-Messaging.md` § The Recipient Directory).
#[derive(Default)]
struct FakeLabelSources {
    standing: Vec<ah_rest_api_contract::cross_agent_messaging::StandingAgent>,
    people: Vec<ah_rest_api_contract::cross_agent_messaging::OrgMember>,
}

#[async_trait::async_trait]
impl ah_rest_server::cross_agent_directory::DirectorySources for FakeLabelSources {
    async fn task_peers(
        &self,
        _task_id: Option<&str>,
    ) -> Vec<ah_rest_api_contract::cross_agent_messaging::TaskPeer> {
        Vec::new()
    }
    async fn capability_agents(
        &self,
    ) -> Vec<ah_rest_api_contract::cross_agent_messaging::CapabilityAgent> {
        Vec::new()
    }
    async fn org_members(&self) -> Vec<ah_rest_api_contract::cross_agent_messaging::OrgMember> {
        self.people.clone()
    }
    async fn standing_agents(
        &self,
    ) -> Vec<ah_rest_api_contract::cross_agent_messaging::StandingAgent> {
        self.standing.clone()
    }
}

/// A hub whose label sources other than the binding are `sources`.
async fn hub_with_sources(name: &str, sources: FakeLabelSources) -> Hub {
    Hub::start_with(name, |config| {
        config.responsibility_sources = Some(
            ah_rest_server::session_handles::ResponsibilitySources(std::sync::Arc::new(sources)),
        );
    })
    .await
}

/// A person carrying `label`, reachable on Slack.
fn person(id: &str, label: &str) -> ah_rest_api_contract::cross_agent_messaging::OrgMember {
    ah_rest_api_contract::cross_agent_messaging::OrgMember {
        ah_user_id: id.to_string(),
        display_name: id.to_string(),
        roles: Vec::new(),
        responsibilities: vec![label.to_string()],
        channel: Some("slack".to_string()),
        reachable: true,
    }
}

/// The `source` of every candidate a refusal lists, sorted.
fn candidate_sources(body: &Value) -> Vec<String> {
    let mut sources: Vec<String> = body["candidates"]
        .as_array()
        .map(|candidates| {
            candidates
                .iter()
                .filter_map(|candidate| candidate["source"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    sources.sort();
    sources
}

/// SH-AREQ9: a label found in more than one source resolves nothing. The
/// answer is `409` with every candidate: the binding (with its handle and
/// live holder) and the standing agent (with its session), or the person.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq9_label_in_two_sources_is_409_with_candidates() {
    let sources = FakeLabelSources {
        standing: vec![ah_rest_api_contract::cross_agent_messaging::StandingAgent {
            session_id: "s-deployer".to_string(),
            display_name: "Staging deployer".to_string(),
            responsibility: "staging-deploy".to_string(),
            production: false,
            reachable: true,
        }],
        people: vec![person("u-dana", "on-call")],
    };
    let mut hub = hub_with_sources("sh-areq9-two-sources", sources).await;
    let (status, _) = hub.register("s-bound", "origin-m4", running("m4", Some("deployer"))).await;
    assert_eq!(status, 201, "{}", hub.hint());
    let (status, _) = hub.register("s-pager", "origin-m4", running("m4", Some("pager"))).await;
    assert_eq!(status, 201, "{}", hub.hint());
    // The standing agent's own session.
    let (status, _) = hub
        .register(
            "s-deployer",
            "origin-m4",
            running("m4", Some("staging-deployer")),
        )
        .await;
    assert_eq!(status, 201, "{}", hub.hint());

    // A binding and a standing agent.
    bind(&mut hub, "staging-deploy", "m4:deployer").await;
    let (status, body) = resolve_responsibility(&mut hub, "staging-deploy").await;
    assert_eq!(status, 409, "{body}; {}", hub.hint());
    assert_eq!(body["code"], "ambiguous_responsibility", "{}", hub.hint());
    assert_eq!(
        candidate_sources(&body),
        ["binding", "standing_agent"],
        "{}",
        hub.hint()
    );
    let candidates = body["candidates"].as_array().cloned().unwrap_or_default();
    let binding = candidates
        .iter()
        .find(|c| c["source"] == "binding")
        .cloned()
        .unwrap_or_default();
    assert_eq!(binding["handle"], "m4:deployer", "{}", hub.hint());
    assert_eq!(binding["sessionId"], "s-bound", "{}", hub.hint());
    let standing = candidates
        .iter()
        .find(|c| c["source"] == "standing_agent")
        .cloned()
        .unwrap_or_default();
    assert_eq!(standing["sessionId"], "s-deployer", "{}", hub.hint());
    // The `{id}` routes refuse it the same way.
    let (status, _) = hub.get("/api/v1/sessions/responsibility:staging-deploy", &[]).await;
    assert_eq!(status, 409, "{}", hub.hint());

    // A binding and a person.
    bind(&mut hub, "on-call", "m4:pager").await;
    let (status, body) = resolve_responsibility(&mut hub, "on-call").await;
    assert_eq!(status, 409, "{body}; {}", hub.hint());
    assert_eq!(
        candidate_sources(&body),
        ["binding", "person"],
        "{}",
        hub.hint()
    );
    let person = body["candidates"]
        .as_array()
        .and_then(|candidates| candidates.iter().find(|c| c["source"] == "person"))
        .cloned()
        .unwrap_or_default();
    assert_eq!(person["person"], "u-dana", "{}", hub.hint());

    // With the binding gone, each label is in one source again.
    let (status, _) = hub.delete("/api/v1/responsibilities/staging-deploy").await;
    assert_eq!(status, 204, "{}", hub.hint());
    let (status, body) = resolve_responsibility(&mut hub, "staging-deploy").await;
    assert_eq!(status, 200, "{body}; {}", hub.hint());
    assert_eq!(body["id"], "s-deployer", "{}", hub.hint());
    hub.stop().await;
}

/// SH-AREQ9: `responsibility:<label>` names a session or nothing. A label
/// that only a person carries is `422`, naming the person; it is never
/// resolved to a session.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq9_label_naming_a_person_is_not_a_session() {
    let sources = FakeLabelSources {
        people: vec![person("u-dana", "payments-owner")],
        ..FakeLabelSources::default()
    };
    let mut hub = hub_with_sources("sh-areq9-person", sources).await;
    let (status, _) = hub.register("s-1", "origin-m4", running("m4", Some("payments"))).await;
    assert_eq!(status, 201, "{}", hub.hint());
    let (status, body) = resolve_responsibility(&mut hub, "payments-owner").await;
    assert_eq!(status, 422, "{body}; {}", hub.hint());
    assert_eq!(
        body["code"],
        "responsibility_names_a_person",
        "{}",
        hub.hint()
    );
    assert_eq!(candidate_sources(&body), ["person"], "{}", hub.hint());
    assert_eq!(body["candidates"][0]["person"], "u-dana", "{}", hub.hint());
    let message = body["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("names a person, not a session"),
        "{message}"
    );
    let (status, _) = hub.get("/api/v1/sessions/responsibility:payments-owner", &[]).await;
    assert_eq!(status, 422, "{}", hub.hint());
    hub.stop().await;
}

/// SH-AREQ10: the REST binding listing shows each binding's live holder, or
/// `no live holder` with what the hub knows: the last holder's handle and
/// id and the time it ended. It never shows an ended holder as the holder,
/// and a newer session registering with the handle becomes the holder.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq10_binding_without_a_live_holder_names_the_last_one() {
    let mut hub = Hub::start("sh-areq10-last-holder").await;
    let (status, _) = hub.register("s-1", "origin-m4", running("m4", Some("main-manager"))).await;
    assert_eq!(status, 201, "{}", hub.hint());
    bind(&mut hub, "main-manager", "m4:main-manager").await;
    bind(&mut hub, "never-held", "m4:nobody-yet").await;

    let live = listed_binding(&mut hub, "main-manager").await;
    assert_eq!(live["holder"]["id"], "s-1", "{}", hub.hint());
    assert!(live.get("lastHolder").is_none(), "{}", hub.hint());

    // The holder ends (SIGHUP, as on 2026-11-17).
    let (status, _) = hub
        .register(
            "s-1",
            "origin-m4",
            ended("m4", "main-manager", "2026-11-17T15:07:00Z"),
        )
        .await;
    assert!((200..300).contains(&status), "{}", hub.hint());
    let orphaned = listed_binding(&mut hub, "main-manager").await;
    assert!(
        orphaned.get("holder").is_none(),
        "an ended session is never shown as the holder: {orphaned}; {}",
        hub.hint()
    );
    assert_eq!(orphaned["lastHolder"]["id"], "s-1", "{}", hub.hint());
    assert_eq!(
        orphaned["lastHolder"]["handle"]["display"],
        "m4:main-manager",
        "{}",
        hub.hint()
    );
    assert_eq!(
        orphaned["lastHolder"]["handle"]["superseded"],
        true,
        "{}",
        hub.hint()
    );
    let ended_at = orphaned["lastHolder"]["endedAt"].as_str().unwrap_or_default();
    assert!(
        ended_at.starts_with("2026-11-17T15:07:00"),
        "{ended_at}; {}",
        hub.hint()
    );

    // A binding no session ever held says so too.
    let never = listed_binding(&mut hub, "never-held").await;
    assert!(never.get("holder").is_none(), "{}", hub.hint());
    assert!(never.get("lastHolder").is_none(), "{}", hub.hint());

    // A newer session registers with the handle: it is the holder now.
    let (status, _) = hub.register("s-2", "origin-m4", running("m4", Some("main-manager"))).await;
    assert_eq!(status, 201, "{}", hub.hint());
    let renewed = listed_binding(&mut hub, "main-manager").await;
    assert_eq!(renewed["holder"]["id"], "s-2", "{}", hub.hint());
    assert!(renewed.get("lastHolder").is_none(), "{}", hub.hint());
    hub.stop().await;
}

/// The names in a session's `handleHistory`, oldest first, with each one's
/// release reason (`-` while held).
fn history(session: &Value) -> Vec<String> {
    session["handleHistory"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .map(|entry| {
                    format!(
                        "{} {}",
                        entry["handle"]["display"].as_str().unwrap_or_default(),
                        entry["releaseReason"].as_str().unwrap_or("-")
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// SH-AREQ8: `PATCH /api/v1/sessions/{id}` with `name` renames a live
/// session in its scope and keeps the old name in its history; a name a live
/// session of the scope holds is refused naming it, an invalid name is
/// refused before anything changes, the session is addressable by its
/// handle, and an ended session cannot be renamed.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq8_rename_moves_the_handle() {
    let mut hub = Hub::start("sh-areq8-rename").await;
    for (id, name) in [("s-a", "fix-parser"), ("s-b", "other@mgr")] {
        let (status, _) = hub.register(id, "origin-a", running("build-07", Some(name))).await;
        assert_eq!(status, 201, "{}", hub.hint());
    }

    let (status, renamed) =
        hub.patch("/api/v1/sessions/s-a", json!({ "name": "fix-lexer@mgr" })).await;
    assert_eq!(status, 200, "{}", hub.hint());
    assert_eq!(
        display(&renamed),
        Some("build-07:fix-lexer@mgr"),
        "{}",
        hub.hint()
    );
    assert_eq!(
        history(&renamed),
        vec!["build-07:fix-parser renamed", "build-07:fix-lexer@mgr -"],
        "{}",
        hub.hint()
    );
    // The lifecycle feed announces the rename (WSID-AREQ1): a frame with the
    // status unchanged and the new handle, so a follower's sidebar renames
    // the row without reading the session again.
    let frames = hub.frame_handles("s-a");
    assert_eq!(
        frames.last().map(String::as_str),
        Some("session_status_changed same build-07:fix-lexer@mgr"),
        "frames: {frames:?}; {}",
        hub.hint()
    );
    let (_, resolved) = hub
        .get(
            "/api/v1/sessions/resolve",
            &[("ref", "build-07:fix-lexer@mgr")],
        )
        .await;
    assert_eq!(resolved["id"], "s-a", "{}", hub.hint());
    let (_, listed) = hub.get("/api/v1/sessions", &[]).await;
    let listed = listed["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == "s-a"))
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        display(&listed),
        Some("build-07:fix-lexer@mgr"),
        "{}",
        hub.hint()
    );

    // A held name is refused naming its holder; nothing changes.
    let (status, refused) = hub.patch("/api/v1/sessions/s-a", json!({ "name": "other@mgr" })).await;
    assert_eq!(status, 409, "{}", hub.hint());
    assert!(
        refused.to_string().contains("s-b"),
        "names the holder; {}",
        hub.hint()
    );
    // An invalid name is refused with the rule, a priority beside it unapplied.
    let (status, refused) = hub
        .patch(
            "/api/v1/sessions/s-a",
            json!({ "name": "Fix Lexer", "priority": "high" }),
        )
        .await;
    assert_eq!(status, 400, "{}", hub.hint());
    assert!(
        refused.to_string().contains("invalid session name"),
        "{}",
        hub.hint()
    );
    let (_, unchanged) = hub.get("/api/v1/sessions/s-a", &[]).await;
    assert_eq!(
        display(&unchanged),
        Some("build-07:fix-lexer@mgr"),
        "{}",
        hub.hint()
    );
    assert_ne!(unchanged["priority"], "high", "{}", hub.hint());

    // Addressed by its handle, as every `{id}` route is (SH-AREQ7).
    let (status, again) = hub
        .patch(
            "/api/v1/sessions/build-07:fix-lexer@mgr",
            json!({ "name": "fix-lexer-2" }),
        )
        .await;
    assert_eq!(status, 200, "{}", hub.hint());
    assert_eq!(again["id"], "s-a", "{}", hub.hint());
    assert_eq!(
        display(&again),
        Some("build-07:fix-lexer-2"),
        "{}",
        hub.hint()
    );
    // The freed names are free again.
    let (status, _) = hub.patch("/api/v1/sessions/s-b", json!({ "name": "fix-parser" })).await;
    assert_eq!(status, 200, "{}", hub.hint());

    // An ended session keeps its name.
    let (status, _) = hub
        .register(
            "s-done",
            "origin-a",
            ended("build-07", "finished", "2026-11-29T10:00:00Z"),
        )
        .await;
    assert_eq!(status, 201, "{}", hub.hint());
    let (status, _) = hub.patch("/api/v1/sessions/s-done", json!({ "name": "revived" })).await;
    assert_eq!(status, 409, "{}", hub.hint());
    hub.stop().await;
}

/// SH-AREQ8 across machines: a session renamed on its machine is registered
/// again with its new name, and the hub moves its handle; a name a live
/// session holds on the hub is not taken over, and a superseded session never
/// takes its name back.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq8_reregistration_carries_a_rename_to_the_hub() {
    let mut hub = Hub::start("sh-areq8-reregistration").await;
    let (status, _) =
        hub.register("s-a", "origin-a", running("build-07", Some("old-window"))).await;
    assert_eq!(status, 201, "{}", hub.hint());
    let (status, _) = hub.register("s-b", "origin-a", running("build-07", Some("busy"))).await;
    assert_eq!(status, 201, "{}", hub.hint());

    let (status, answer) =
        hub.register("s-a", "origin-a", running("build-07", Some("new-window"))).await;
    assert_eq!(status, 200, "{}", hub.hint());
    assert_eq!(
        display(&answer),
        Some("build-07:new-window"),
        "{}",
        hub.hint()
    );
    let (_, session) = hub.get("/api/v1/sessions/s-a", &[]).await;
    assert_eq!(
        history(&session),
        vec!["build-07:old-window renamed", "build-07:new-window -"],
        "{}",
        hub.hint()
    );
    // The hub's feed announces the rename it followed (WSID-AREQ1).
    let frames = hub.frame_handles("s-a");
    assert_eq!(
        frames.last().map(String::as_str),
        Some("session_status_changed same build-07:new-window"),
        "frames: {frames:?}; {}",
        hub.hint()
    );

    // Held on the hub: the session keeps the name it has, and the answer
    // says so; the feed announces nothing.
    let (status, answer) = hub.register("s-a", "origin-a", running("build-07", Some("busy"))).await;
    assert_eq!(status, 200, "{}", hub.hint());
    assert_eq!(
        display(&answer),
        Some("build-07:new-window"),
        "{}",
        hub.hint()
    );
    assert_eq!(hub.frame_handles("s-a"), frames, "{}", hub.hint());

    // s-c replaces s-b's handle; s-b re-registering its old name keeps
    // nothing it gave up.
    let mut replacing = running("build-07", Some("busy"));
    replacing["replace"] = json!(true);
    let (status, _) = hub.register("s-c", "origin-a", replacing).await;
    assert_eq!(status, 201, "{}", hub.hint());
    let (status, _) = hub.register("s-b", "origin-a", running("build-07", Some("busy-2"))).await;
    assert_eq!(status, 200, "{}", hub.hint());
    let (_, resolved) = hub.get("/api/v1/sessions/resolve", &[("ref", "build-07:busy")]).await;
    assert_eq!(resolved["id"], "s-c", "{}", hub.hint());
    let (_, superseded) = hub.get("/api/v1/sessions/s-b", &[]).await;
    assert_eq!(superseded["handle"]["superseded"], true, "{}", hub.hint());
    hub.stop().await;
}
