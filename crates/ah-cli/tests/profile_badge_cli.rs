// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-Telemetry-Badges **M5** verification of `ah profile badge`
//! (`specs/Public-Telemetry-Badges.md` § "CLI Surface", § "Embed Snippet",
//! § "Badge Scope Across Organizations"; `specs/CLI/profile.md`).
//!
//! The real `ah` binary against the real REST server, bound in process on a
//! loopback port over its in-memory SQLite database in multi-tenant mode,
//! with its real badge settings, organization opt-out and public SVG routes.
//! The CLI authenticates with `--bearer-token`: HS256 JWTs signed in the test
//! with the server's configured secret, exactly as the tenant middleware
//! validates them (`sub` the user, `org_id` the organization, `roles` the
//! membership role). No identity provider is involved because the
//! no-outside-world rule forbids a real one, and the JWT path is the
//! deployment's own credential. The sessions that make an organization show
//! up in a user's list are inserted through the server's own stores, as the
//! M4 settings test does. Nothing is mocked.
//!
//! Snippets and exported badges are parsed as XML with `roxmltree`. Each
//! `ah` run is written to a test log named only when an assertion fails.
//!
//! @tag telemetry-badges
//! @tag cli
//! @spec specs/Public-Telemetry-Badges.md

use ah_local_db::{CreateTaskParams, TaskId, TaskStore, TenantContext, TenantId};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::CreateTaskRequest;
use ah_rest_api_contract::telemetry_badge::TelemetryBadgeConfigResponse;
use ah_rest_server::Server;
use ah_rest_server::config::{DeploymentMode, ServerConfig};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::state::AppState;
use jsonwebtoken::{EncodingKey, Header, encode};
use serde::Serialize;
use serde_json::json;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

const JWT_SECRET: &str = "profile-badge-cli-test-secret";
/// The server's configured public address: the snippet must name it, not the
/// loopback address the CLI reached the server at.
const PUBLIC_ORIGIN: &str = "https://badges.example.test";

#[derive(Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn token(user: &str, org: &str, role: &str) -> String {
    encode(
        &Header::default(),
        &Claims {
            sub: user.to_string(),
            exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
            org_id: Some(org.to_string()),
            project_id: None,
            roles: vec![role.to_string()],
        },
        &EncodingKey::from_secret(JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT")
}

fn new_org() -> String {
    uuid::Uuid::new_v4().to_string()
}

struct TestLog {
    path: PathBuf,
    file: File,
    _dir: tempfile::TempDir,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = tempfile::tempdir().expect("log dir");
        let path = dir.path().join(format!("{name}.log"));
        let file = File::create(&path).expect("log");
        Self {
            path,
            file,
            _dir: dir,
        }
    }

    fn record(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {}",
                self.path.display()
            );
            // Keep the log past the temporary directory's cleanup.
            let kept =
                std::env::temp_dir().join(format!("ah-profile-badge-{}.log", uuid::Uuid::new_v4()));
            if std::fs::copy(&self.path, &kept).is_ok() {
                let _ = writeln!(std::io::stderr().lock(), "kept as: {}", kept.display());
            }
        }
    }
}

/// The real server, multi-tenant, with a configured public address.
struct Harness {
    state: AppState,
    base: String,
    http: reqwest::Client,
    serve: tokio::task::JoinHandle<()>,
    home: tempfile::TempDir,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

/// What one `ah` run printed.
struct Run {
    success: bool,
    stdout: String,
    stderr: String,
}

impl Harness {
    async fn start() -> Self {
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: ":memory:".to_string(),
            deployment_mode: DeploymentMode::MultiTenant,
            jwt_secret: Some(JWT_SECRET.to_string()),
            public_base_url: Some(format!("{PUBLIC_ORIGIN}/")),
            ..ServerConfig::default()
        };
        let state = DefaultServerDependencies::new(config.clone())
            .await
            .expect("dependencies")
            .into_state();
        let server = Server::with_state(config, state.clone()).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base = format!("http://{}", bound.local_addr());
        let serve = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        Self {
            state,
            base,
            http: reqwest::Client::new(),
            serve,
            home: tempfile::tempdir().expect("ah home"),
        }
    }

    /// Run the real `ah profile badge <args>` as the holder of `bearer`.
    fn ah(&self, bearer: &str, args: &[&str], log: &mut TestLog) -> Run {
        let home = self.home.path();
        let mut argv = vec![
            "profile",
            "badge",
            "--server",
            self.base.as_str(),
            "--bearer-token",
            bearer,
        ];
        argv.extend_from_slice(args);
        let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
            .args(&argv)
            .env("AH_HOME", home)
            .env("AH_DAEMON_DB_PATH", home.join("daemon.sqlite"))
            .env("HOME", home)
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("AH_API_BASE_URL")
            .reliable_output()
            .expect("run ah profile badge");
        let run = Run {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        log.record(format!(
            "$ ah profile badge {}\nstatus: {:?}\n--- stdout\n{}--- stderr\n{}",
            args.join(" "),
            output.status.code(),
            run.stdout,
            run.stderr
        ));
        run
    }

    /// `ah profile badge <args>`, which must succeed.
    fn ah_ok(&self, bearer: &str, args: &[&str], log: &mut TestLog) -> Run {
        let run = self.ah(bearer, args, log);
        assert!(
            run.success,
            "ah profile badge {} failed: {}",
            args.join(" "),
            run.stderr
        );
        run
    }

    /// The signed-in user's settings, read over HTTP beside the CLI.
    async fn config(&self, bearer: &str) -> TelemetryBadgeConfigResponse {
        let response = self
            .http
            .get(format!("{}/api/v1/user/telemetry-badge-config", self.base))
            .bearer_auth(bearer)
            .send()
            .await
            .expect("settings");
        assert_eq!(response.status(), 200);
        response.json().await.expect("settings body")
    }

    /// `path_and_query` on the public SVG route, without any credential, as
    /// GitHub's image proxy fetches it: (status, content type, body).
    async fn public(&self, path_and_query: &str) -> (u16, String, Vec<u8>) {
        let response = self
            .http
            .get(format!("{}{path_and_query}", self.base))
            .header("accept", "image/svg+xml")
            .send()
            .await
            .expect("public badge");
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        (
            status,
            content_type,
            response.bytes().await.expect("body").to_vec(),
        )
    }

    /// A session of a task `user` created in `org`.
    async fn session_in(&self, org: &str, user: &str) {
        let tenant = TenantContext::new(TenantId::new(org).expect("tenant id"));
        let task_id = format!("task-{}", uuid::Uuid::new_v4());
        TaskStore::new(self.state.db.pool(), &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.clone())),
                prompt: "profile badge".to_string(),
                workspace_path: None,
                created_by_user_id: Some(user.to_string()),
            })
            .await
            .expect("task");
        let request: CreateTaskRequest = serde_json::from_value(json!({
            "prompt": "profile badge",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "output": { "format": "text", "flavor": "native" },
            "agents": [{
                "agent": { "software": "claude", "version": "latest" },
                "model": "sonnet",
                "count": 1,
            }],
        }))
        .expect("request");
        let store = DatabaseSessionStore::new(Arc::clone(&self.state.db));
        let template = store.create_session(&request).await.expect("create").pop().expect("id");
        let mut session = store.get_session(&template).await.expect("get").expect("session");
        session.session.id = uuid::Uuid::new_v4().to_string();
        session.session.org_id = Some(org.to_string());
        store.insert_session(session, Some(task_id), None).await.expect("insert");
    }
}

/// `bytes` parsed as an SVG document: its root is `<svg>` in the SVG
/// namespace; returns the document's text content.
fn svg_text(bytes: &[u8]) -> String {
    let text = std::str::from_utf8(bytes).expect("the badge is UTF-8");
    let document = roxmltree::Document::parse(text).expect("the badge is well-formed XML");
    let root = document.root_element();
    assert_eq!(root.tag_name().name(), "svg");
    assert_eq!(
        root.tag_name().namespace(),
        Some("http://www.w3.org/2000/svg")
    );
    root.descendants().filter_map(|node| node.text()).collect::<Vec<_>>().join(" ")
}

/// `ah profile badge` enables the badge with a handle, window, theme and
/// categories; `--snippet` prints a GitHub README `<picture>` that names the
/// server's public address and whose sources the real route serves in each
/// theme; `--export` writes, atomically over an older copy, exactly the
/// bytes the public route serves; a disabled badge exports nothing and
/// leaves the copy in place; a handle another user holds is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_cli_profile_badge_enable_snippet_and_export() {
    let mut log = TestLog::new("enable-snippet-export");
    let harness = Harness::start().await;
    let org = new_org();
    harness.session_in(&org, "user-alice").await;
    let alice = token("user-alice", &org, "member");

    // Defaults: off, no handle; the public route is the unavailable card.
    let summary = harness.ah_ok(&alice, &[], &mut log);
    assert!(
        summary.stdout.contains("Telemetry badge:  disabled"),
        "{}",
        summary.stdout
    );
    assert!(
        summary.stdout.contains("Handle:           (none)"),
        "{}",
        summary.stdout
    );
    assert!(
        summary.stdout.contains("Shown categories:  (none)"),
        "everything is hidden by default: {}",
        summary.stdout
    );
    let (status, _, _) = harness.public("/badges/users/zah/telemetry.svg").await;
    assert_eq!(status, 404);

    // Enable it.
    let enabled = harness.ah_ok(
        &alice,
        &[
            "--enable",
            "--handle",
            "Zah",
            "--window",
            "30d",
            "--theme",
            "light",
            "--show-token-counts",
            "--show-git-throughput",
        ],
        &mut log,
    );
    assert!(
        enabled.stderr.contains("Saved telemetry badge settings"),
        "{}",
        enabled.stderr
    );
    assert!(
        enabled.stdout.contains("Telemetry badge:  enabled"),
        "{}",
        enabled.stdout
    );
    assert!(
        enabled
            .stdout
            .contains(&format!("{PUBLIC_ORIGIN}/badges/users/zah/telemetry.svg")),
        "{}",
        enabled.stdout
    );
    let saved = harness.config(&alice).await;
    assert!(saved.config.enabled);
    assert_eq!(
        saved.config.handle.as_deref(),
        Some("zah"),
        "stored lowercase"
    );
    assert_eq!(saved.config.default_window.as_str(), "30d");
    assert_eq!(saved.config.default_theme.as_str(), "light");
    let visibility = saved.config.visibility;
    assert!(visibility.expose_token_counts && visibility.expose_git_throughput);
    assert!(
        !(visibility.expose_deep_research
            || visibility.expose_token_breakdown
            || visibility.expose_project_and_repo_counts),
        "a category no flag named stays hidden"
    );
    assert_eq!(saved.revision, 1);

    // A flag that changes nothing sends nothing.
    let unchanged = harness.ah_ok(&alice, &["--show-token-counts"], &mut log);
    assert!(!unchanged.stderr.contains("Saved"), "{}", unchanged.stderr);
    assert_eq!(harness.config(&alice).await.revision, 1);

    // The README snippet, parsed.
    let snippet = harness.ah_ok(&alice, &["--snippet"], &mut log);
    let snippet_text = snippet.stdout.trim_end();
    let document =
        roxmltree::Document::parse(snippet_text).expect("the snippet is well-formed markup");
    let picture = document.root_element();
    assert_eq!(picture.tag_name().name(), "picture");
    let children: Vec<_> = picture.children().filter(roxmltree::Node::is_element).collect();
    let names: Vec<&str> = children.iter().map(|node| node.tag_name().name()).collect();
    assert_eq!(names, ["source", "source", "img"], "{snippet_text}");
    let badge = format!("{PUBLIC_ORIGIN}/badges/users/zah/telemetry.svg");
    let mut sources = Vec::new();
    for (node, theme) in children[..2].iter().zip(["dark", "light"]) {
        assert_eq!(
            node.attribute("media"),
            Some(format!("(prefers-color-scheme: {theme})").as_str())
        );
        let srcset = node.attribute("srcset").expect("srcset");
        assert_eq!(srcset, format!("{badge}?theme={theme}"));
        sources.push(srcset.to_string());
    }
    let img = &children[2];
    assert_eq!(img.attribute("src"), Some(badge.as_str()));
    assert_eq!(
        img.attribute("alt"),
        Some("Agent Harbor telemetry for @zah")
    );
    // Every address the snippet names is served by the real route.
    let mut bodies = Vec::new();
    for url in sources.iter().chain(std::iter::once(&badge)) {
        let path = url.strip_prefix(PUBLIC_ORIGIN).expect("names the public origin");
        let (status, content_type, body) = harness.public(path).await;
        assert_eq!(status, 200, "{url}");
        assert!(content_type.starts_with("image/svg+xml"), "{content_type}");
        assert!(svg_text(&body).contains("@zah"));
        bodies.push(body);
    }
    assert_ne!(bodies[0], bodies[1], "the dark and light sources differ");
    assert_eq!(
        bodies[1], bodies[2],
        "the fallback image uses the default (light) theme"
    );

    let markdown = harness.ah_ok(&alice, &["--snippet", "markdown"], &mut log);
    assert_eq!(
        markdown.stdout.trim_end(),
        format!("![Agent Harbor telemetry for @zah]({badge})")
    );

    // Export, over an older copy.
    let assets = tempfile::tempdir().expect("assets");
    let exported = assets.path().join("zah-telemetry.svg");
    std::fs::write(&exported, b"stale").expect("older copy");
    let export_arg = exported.to_string_lossy().into_owned();
    let run = harness.ah_ok(&alice, &["--export", &export_arg], &mut log);
    assert!(
        run.stderr.contains("Exported the badge of @zah"),
        "{}",
        run.stderr
    );
    let on_disk = std::fs::read(&exported).expect("exported badge");
    let (status, content_type, served) = harness.public("/badges/users/zah/telemetry.svg").await;
    assert_eq!(status, 200);
    assert!(content_type.starts_with("image/svg+xml"));
    assert_eq!(on_disk, served, "the export is the badge exactly as served");
    let text = svg_text(&on_disk);
    assert!(text.contains("AGENT HARBOR LIVE TELEMETRY"), "{text}");
    let leftovers: Vec<_> = std::fs::read_dir(assets.path())
        .expect("list")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert_eq!(
        leftovers.len(),
        1,
        "no temporary file is left: {leftovers:?}"
    );

    // Disabled: the route is unavailable, and an export is refused without
    // touching the copy.
    harness.ah_ok(&alice, &["--disable"], &mut log);
    let (status, _, _) = harness.public("/badges/users/zah/telemetry.svg").await;
    assert_eq!(status, 404);
    let refused = harness.ah(&alice, &["--export", &export_arg], &mut log);
    assert!(!refused.success);
    assert!(refused.stderr.contains("not enabled"), "{}", refused.stderr);
    assert_eq!(std::fs::read(&exported).expect("copy"), on_disk);

    // Another user cannot take the handle, in any case, and enabling without
    // a handle names the flag to use.
    let bob = token("user-bob", &org, "member");
    let taken = harness.ah(&bob, &["--enable", "--handle", "ZAH"], &mut log);
    assert!(!taken.success);
    assert!(taken.stderr.contains("409"), "{}", taken.stderr);
    let no_handle = harness.ah(&bob, &["--enable"], &mut log);
    assert!(!no_handle.success);
    assert!(
        no_handle.stderr.contains("--handle"),
        "{}",
        no_handle.stderr
    );
    assert_eq!(harness.config(&bob).await.revision, 0, "bob saved nothing");
}

/// `--orgs` lists every organization the user's sessions ran in, marked
/// included, hidden or opted out; `--hide-org` and `--show-org` hide and
/// show one; `--show-org` of an organization that opted out of badges is
/// refused and saves nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_cli_profile_badge_orgs_hide_and_show() {
    let mut log = TestLog::new("orgs");
    let harness = Harness::start().await;
    let (org_a, org_b, org_out) = (new_org(), new_org(), new_org());
    for org in [&org_a, &org_b, &org_out] {
        harness.session_in(org, "user-alice").await;
    }
    let alice = token("user-alice", &org_a, "member");
    let owner_of_out = token("user-carol", &org_out, "owner");
    let opted = harness
        .http
        .put(format!(
            "{}/api/v1/org/telemetry-badge-settings",
            harness.base
        ))
        .bearer_auth(&owner_of_out)
        .json(&json!({"badges_opt_out": true}))
        .send()
        .await
        .expect("opt out");
    assert_eq!(opted.status(), 200);

    let status_of = |listing: &str, org: &str| -> String {
        let line = listing
            .lines()
            .find(|line| line.starts_with(org))
            .unwrap_or_else(|| panic!("{org} is not listed:\n{listing}"));
        line[org.len()..].trim().to_string()
    };

    let listing = harness.ah_ok(&alice, &["--orgs"], &mut log).stdout;
    assert!(listing.starts_with("ORGANIZATION"), "{listing}");
    assert_eq!(status_of(&listing, &org_a), "included");
    assert_eq!(status_of(&listing, &org_b), "included");
    assert_eq!(
        status_of(&listing, &org_out),
        "opted out by the organization (cannot be shown)"
    );

    // Hide B.
    let hidden = harness.ah_ok(&alice, &["--hide-org", &org_b, "--orgs"], &mut log);
    assert!(hidden.stderr.contains("Saved"), "{}", hidden.stderr);
    assert_eq!(status_of(&hidden.stdout, &org_b), "hidden by you");
    assert_eq!(status_of(&hidden.stdout, &org_a), "included");
    let saved = harness.config(&alice).await;
    assert_eq!(saved.config.hidden_org_ids, vec![org_b.clone()]);
    let revision = saved.revision;

    // The opted-out organization cannot be shown, and nothing is saved, not
    // even another change on the same command line.
    let refused = harness.ah(
        &alice,
        &["--show-org", &org_out, "--show-org", &org_b],
        &mut log,
    );
    assert!(!refused.success);
    assert!(refused.stderr.contains("opted out"), "{}", refused.stderr);
    assert!(refused.stderr.contains(&org_out), "{}", refused.stderr);
    let after = harness.config(&alice).await;
    assert_eq!(after.revision, revision, "a refused command saves nothing");
    assert_eq!(after.config.hidden_org_ids, vec![org_b.clone()]);

    // Show B again.
    let shown = harness.ah_ok(&alice, &["--show-org", &org_b, "--orgs"], &mut log);
    assert_eq!(status_of(&shown.stdout, &org_b), "included");
    assert!(harness.config(&alice).await.config.hidden_org_ids.is_empty());

    // The JSON form carries the same list.
    let json = harness.ah_ok(&alice, &["--json"], &mut log).stdout;
    let parsed: TelemetryBadgeConfigResponse = serde_json::from_str(&json).expect("json");
    let out = parsed.organizations.iter().find(|org| org.org_id == org_out).expect("listed");
    assert!(out.opted_out && !out.included);
    assert_eq!(parsed.public_origin.as_deref(), Some(PUBLIC_ORIGIN));
}
