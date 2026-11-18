// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session children` / `ah session tree` / `ah session show`'s child count
//! — the query surface over the parentage milestone M1 records
//! (`milestones/2026-10-01-agentic-ux-improvements.milestones.org` M2).
//!
//! ## The layer, and what only a process can prove
//!
//! The walk itself — which DAG it reads, how it bounds itself, what it does
//! with a cycle — is pinned next to the implementation in
//! `crates/ah-cli/src/session_cmd.rs`, because that is the lowest layer at
//! which the rule is expressed. What lives here is what a pure function cannot
//! establish:
//!
//!   * that the **real `ah` binary**, over the **real REST surface**, reaches
//!     the real rows. The resolver is a function over a `Vec<Session>`; a
//!     passing unit test says nothing about whether the command fetches a list
//!     that contains the children at all. The pagination default is 50 — a
//!     command that forgot `perPage: 0` would answer correctly in every unit
//!     test and wrongly on the 51st session;
//!   * that the two DAGs are distinguishable **in the product**, not merely in
//!     the resolver: `children` and `branches` are run against ONE ledger here
//!     and must disagree about it;
//!   * that `--json` is parseable by a consumer that never sees the table.
//!
//! ## Determinism
//!
//! Nothing launches an agent. The children are seeded straight into the
//! `sessions` table of a real migrated `ah-local-db` database, which is then
//! served by the real REST server in-process — the same seam
//! `crates/ah-cli/tests/session_report.rs` uses, and for the same reason: the
//! property under test is whether the command reads the ledger, so spawning a
//! resident daemon would add a process lifecycle no assertion depends on.
//!
//! @tag ah-cli
//! @tag session-lifecycle
//! @tag integration
//! @spec specs/CLI/session.md

#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// The organization every test here acts inside: **tenant zero**, which is the
/// tenant every local launch writes under (`ah_local_db::TenantContext::default`
/// is what `RunSessions` and `ah task` pass) and the one an unauthenticated
/// single-user request resolves to. A row under any other tenant is invisible to
/// `GET /api/v1/sessions`, so seeding one would be testing a shape production
/// never produces.
fn org() -> String {
    ah_local_db::TenantId::default().to_string()
}

/// Per-test log file, per the repository's test-output convention: nothing on
/// success, and on failure the path and size so a failing run does not blow a
/// reviewer's context.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-session-children-test-logs");
        std::fs::create_dir_all(&dir).expect("create session children test log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or_default();
        let path = dir.join(format!("{name}-{}-{unique}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create session children test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write session children test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display(),
            );
        }
    }
}

/// A migrated ledger, the real REST server over it, and the `ah` binary.
struct ChildrenFixture {
    _directory: tempfile::TempDir,
    ah_home: PathBuf,
    database: PathBuf,
    config: PathBuf,
    db: ah_local_db::Database,
    base_url: String,
    _server: RunningServer,
    log: TestLog,
}

struct RunningServer {
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl ChildrenFixture {
    async fn new(name: &str) -> Self {
        let mut log = TestLog::new(name);
        let directory = tempfile::tempdir().expect("create session children tempdir");
        let ah_home = directory.path().join("ah-home");
        std::fs::create_dir_all(&ah_home).expect("create AH_HOME");
        let database = ah_home.join("daemon.sqlite");
        let config = directory.path().join("config.toml");
        // Empty, so the run cannot inherit the developer's configuration.
        std::fs::write(&config, "").expect("write empty config");

        let url = format!("sqlite:{}", database.display());
        // The real `ah-local-db` schema, so the rows these tests seed are the
        // product's own table and a column rename fails the test rather than
        // sliding past a hand-rolled fixture.
        let db = ah_local_db::Database::open(&url, &Default::default())
            .await
            .expect("migrate the local database");

        let (base_url, server) = serve(&database, directory.path().join("recordings")).await;
        log.record(format!("database: {}", database.display()));
        log.record(format!("server: {base_url}"));
        Self {
            _directory: directory,
            ah_home,
            database,
            config,
            db,
            base_url,
            _server: server,
            log,
        }
    }

    /// Seed one `sessions` row with the parentage the case needs.
    ///
    /// `parents` goes through [`ah_local_db::SpawnParentage`] rather than a
    /// literal JSON string, so the bytes stored here are the bytes every real
    /// spawn stores (milestone M1) and a test cannot pass against an encoding
    /// the product does not write.
    async fn seed_session(&self, session_id: &str, status: &str, parents: &[&str]) {
        let parentage = ah_local_db::SpawnParentage::from_ids(parents);
        sqlx::query(
            "INSERT INTO sessions (id, status, started_at, org_id, parent_session_ids) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(session_id)
        .bind(status)
        .bind("2026-10-01T00:00:00Z")
        .bind(org())
        // `unwrap_or("[]")` is what `DatabaseSessionStore`'s own insert binds
        // for a parentless row, so a seeded root is byte-identical to a real
        // one.
        .bind(parentage.encode().unwrap_or_else(|| "[]".to_string()))
        .execute(self.db.pool())
        .await
        .expect("seed a session");
    }

    /// An `ah` invocation isolated from the developer's own state and pointed
    /// at this fixture's server.
    fn command(&self) -> Command {
        let mut command = Command::new(ah_binary());
        command
            .env("AH_HOME", &self.ah_home)
            // `Database::default_daemon_path` reads this BEFORE `AH_HOME`, and
            // `scripts/run-test-suite.sh` exports it for the whole run, so it
            // has to be pinned or the run reads the suite-wide ledger.
            .env("AH_DAEMON_DB_PATH", &self.database)
            .env("AH_TENANT_ID", org())
            .env("AH_API_BASE_URL", &self.base_url)
            .env_remove("AH_SESSION_ID")
            .arg("--config")
            .arg(&self.config)
            .stdin(Stdio::null());
        command
    }

    fn ah(&mut self, args: &[&str]) -> std::process::Output {
        let mut command = self.command();
        command.args(args);
        let output = command.reliable_output().expect("run ah");
        self.log.record(format!(
            "ah {args:?} -> {:?}\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
        output
    }

    /// Run `ah` and require success, returning stdout.
    fn stdout(&mut self, args: &[&str]) -> String {
        let output = self.ah(args);
        assert!(
            output.status.success(),
            "`ah {args:?}` failed ({:?}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("stdout is utf-8")
    }
}

/// Serve `database` over the real REST server, which is what `ah session`
/// talks to.
async fn serve(database: &Path, recordings: PathBuf) -> (String, RunningServer) {
    let config = ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("loopback bind address"),
        database_path: database.to_string_lossy().to_string(),
        recordings_dir: Some(recordings),
        enable_cors: true,
        ..ah_rest_server::ServerConfig::default()
    };
    let deps = ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config)
        .await
        .expect("build read-only server dependencies");
    let (state, _abort) = deps.into_state_with_abort_handles();
    let server = ah_rest_server::Server::with_state(state.config.clone(), state)
        .await
        .expect("build the REST server");
    let bound = server.bind().await.expect("bind the REST server");
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    // Ready when it answers; a fixed sleep would be either flaky or slow.
    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    for _ in 0..200 {
        if client.get(&healthz).send().await.is_ok_and(|r| r.status().is_success()) {
            return (base_url, RunningServer { handle });
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the REST server never became healthy at {healthz}");
}

fn ah_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// A parent with three children lists three rows and their statuses.
///
/// ## Why `branches` is run against the same ledger
///
/// The milestone's measurement was that `ah session --help` offered only
/// `branches`, "List child branches in the session DAG", and that a supervising
/// agent read its empty output as "my run spawned nothing" while
/// `select id from sessions where parent_session_ids like '%…%'` returned three
/// reviewers. Asserting only that `children` lists three rows would pass even if
/// `children` were an alias for `branches` on a ledger that happened to have
/// forks. So both commands are run over one ledger and must disagree: three
/// rows from the session DAG, none from the branch DAG.
///
/// @tag ah-cli
/// @tag session-lifecycle
/// @tag integration
/// @spec specs/CLI/session.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_session_children_lists_a_fan_out_with_statuses() {
    let mut fixture = ChildrenFixture::new("fan-out-with-statuses").await;
    let run = "6f1e5b0e-2222-4000-8000-00000000aaaa";
    fixture.seed_session(run, "running", &[]).await;
    // One per reviewer, each in a different state, because "lists three rows"
    // and "reports their statuses" are two claims and a single shared status
    // would only test the first.
    let children = [
        (format!("{run}.security"), "completed"),
        (format!("{run}.idioms"), "failed"),
        (format!("{run}.tests"), "running"),
    ];
    for (child, status) in &children {
        fixture.seed_session(child, status, &[run]).await;
    }

    let listed = fixture.stdout(&["session", "children", run]);
    for (child, status) in &children {
        let row = listed
            .lines()
            .find(|line| line.contains(child.as_str()))
            .unwrap_or_else(|| panic!("`ah session children` omitted {child}:\n{listed}"));
        assert!(
            row.contains(status),
            "{child}'s row must carry its status {status}: {row}"
        );
    }
    assert_eq!(
        listed.lines().filter(|line| !line.trim().is_empty()).count(),
        3,
        "three children, three rows:\n{listed}"
    );

    // The other DAG, over the same ledger. These children are not forks, so
    // the branch listing is empty — which is exactly the output that was read
    // as "nothing was spawned".
    let branches = fixture.stdout(&["session", "branches", run]);
    assert!(
        branches.trim().is_empty(),
        "`ah session branches` reports the BRANCH DAG and these children are \
         not forks, so it must be empty; it printed:\n{branches}"
    );
}

/// `children` fetches the WHOLE session list, not the first page of it.
///
/// ## Why this needs its own case, and a fan-out wider than a page
///
/// The resolver is a pure function over a `Vec<Session>`, so every unit test of
/// it passes whatever the command put in that vector. What decides whether the
/// children are in there at all is one field on one request: `perPage: 0`,
/// which is this surface's spelling of "the full list"
/// (`session_list_page_window` returns the whole range for it, and
/// `ah session list --all` sends the same thing). Omit it and the server
/// applies `DEFAULT_SESSION_LIST_PER_PAGE`, which is 50.
///
/// A three-child fixture cannot tell the two apart — both answer correctly —
/// so a fan-out of three is exactly the test that would let a regression here
/// through, and the failure it would let through is the one this milestone
/// exists to remove: a confident undercount for a wide fan-out, with no error
/// and nothing in the output to suggest the answer was truncated. Hence a
/// fan-out of 60: wider than one page, so a paged fetch CANNOT return it.
///
/// @tag ah-cli
/// @tag session-lifecycle
/// @tag integration
/// @spec specs/CLI/session.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_children_are_not_truncated_at_the_default_page_size() {
    let mut fixture = ChildrenFixture::new("children-beyond-one-page").await;
    let run = "6f1e5b0e-2222-4000-8000-00000000dddd";
    fixture.seed_session(run, "running", &[]).await;
    // Wider than DEFAULT_SESSION_LIST_PER_PAGE (50) by enough that no
    // off-by-one in either direction makes the count come out right by luck.
    const FAN_OUT: usize = 60;
    for index in 0..FAN_OUT {
        fixture
            .seed_session(&format!("{run}.worker-{index:03}"), "completed", &[run])
            .await;
    }

    let listed: serde_json::Value =
        serde_json::from_str(&fixture.stdout(&["--json", "session", "children", run]))
            .expect("children json");
    assert_eq!(
        listed["count"].as_u64(),
        Some(FAN_OUT as u64),
        "a fan-out of {FAN_OUT} must be reported as {FAN_OUT}: a paged fetch would          silently cap it at the server's default page size and report a confident          undercount: {listed}"
    );
    assert_eq!(
        listed["children"].as_array().map(Vec::len),
        Some(FAN_OUT),
        "{listed}"
    );

    // And `show`'s count comes from the same unbounded fetch.
    let shown = fixture.stdout(&["session", "show", run]);
    assert!(
        shown.contains(&format!("Children:  {FAN_OUT}")),
        "`ah session show` must count the whole fan-out too:\n{shown}"
    );
}

/// `show` names the number of children for a fanned-out session and zero for a
/// leaf.
///
/// The point is the *zero*: a line that appeared only when there were children
/// would leave a reader unable to tell "no fan-out" from "this command does not
/// report fan-outs", which is the state M2 found.
///
/// @tag ah-cli
/// @tag session-lifecycle
/// @tag integration
/// @spec specs/CLI/session.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_session_show_reports_a_child_count() {
    let mut fixture = ChildrenFixture::new("show-child-count").await;
    let run = "6f1e5b0e-2222-4000-8000-00000000bbbb";
    fixture.seed_session(run, "running", &[]).await;
    let leaf = format!("{run}.security");
    fixture.seed_session(&leaf, "completed", &[run]).await;
    fixture.seed_session(&format!("{run}.idioms"), "completed", &[run]).await;

    let shown = fixture.stdout(&["session", "show", run]);
    assert!(
        shown.contains("Children:  2"),
        "`ah session show` must name the fan-out's size so a reader who did \
         not know to ask still learns of it:\n{shown}"
    );

    let leaf_shown = fixture.stdout(&["session", "show", &leaf]);
    assert!(
        leaf_shown.contains("Children:  0"),
        "a leaf must say zero rather than say nothing:\n{leaf_shown}"
    );

    // And the same fact in the agent-facing shape.
    let json = fixture.stdout(&["--json", "session", "show", run]);
    let shown: serde_json::Value = serde_json::from_str(&json).expect("session show json");
    assert_eq!(
        shown["childCount"].as_u64(),
        Some(2),
        "the JSON shape carries the count too: {shown}"
    );
}

/// `--json` on `children` and `tree` emits one documented shape with ids,
/// statuses and depth, parsed rather than matched as text.
///
/// ## Why a grandchild
///
/// `depth` is the field that makes a flat array reconstructible into a tree,
/// and with one generation every row's depth is 1 — so a resolver that
/// hard-coded it would pass. The chain here is run -> reviewer -> helper, which
/// is the shape M1's grandchild deliverable exists for: a live grandchild was
/// invisible while it shared a workspace clone with its parent.
///
/// @tag ah-cli
/// @tag session-lifecycle
/// @tag integration
/// @spec specs/CLI/session.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_children_and_tree_emit_json_an_agent_can_consume() {
    let mut fixture = ChildrenFixture::new("children-and-tree-json").await;
    let run = "6f1e5b0e-2222-4000-8000-00000000cccc";
    let child = format!("{run}.security");
    let grandchild = format!("{child}.helper");
    fixture.seed_session(run, "running", &[]).await;
    fixture.seed_session(&child, "running", &[run]).await;
    fixture.seed_session(&grandchild, "completed", &[&child]).await;

    // `children` is the direct generation only.
    let direct: serde_json::Value =
        serde_json::from_str(&fixture.stdout(&["--json", "session", "children", run]))
            .expect("children json");
    assert_eq!(direct["session"].as_str(), Some(run));
    assert_eq!(direct["recursive"].as_bool(), Some(false));
    assert_eq!(direct["count"].as_u64(), Some(1), "{direct}");
    let rows = direct["children"].as_array().expect("children is an array");
    assert_eq!(rows[0]["id"].as_str(), Some(child.as_str()), "{direct}");
    assert_eq!(rows[0]["status"].as_str(), Some("running"), "{direct}");
    assert_eq!(rows[0]["depth"].as_u64(), Some(1), "{direct}");
    assert_eq!(
        rows[0]["parents"]
            .as_array()
            .map(|parents| parents.iter().filter_map(|parent| parent.as_str()).collect::<Vec<_>>()),
        Some(vec![run]),
        "{direct}"
    );

    // `tree` walks the chain M1 makes possible, and says how deep each row is.
    let walked: serde_json::Value =
        serde_json::from_str(&fixture.stdout(&["--json", "session", "tree", run]))
            .expect("tree json");
    assert_eq!(walked["recursive"].as_bool(), Some(true), "{walked}");
    assert_eq!(walked["count"].as_u64(), Some(2), "{walked}");
    let depths: Vec<(&str, u64)> = walked["children"]
        .as_array()
        .expect("tree children is an array")
        .iter()
        .map(|row| {
            (
                row["id"].as_str().expect("each row has an id"),
                row["depth"].as_u64().expect("each row has a depth"),
            )
        })
        .collect();
    assert_eq!(
        depths,
        vec![(child.as_str(), 1), (grandchild.as_str(), 2)],
        "the grandchild must be reported one generation deeper, not flattened \
         onto the root: {walked}"
    );

    // `children --recursive` is the same answer by the other spelling, so the
    // two cannot drift apart.
    let recursive = fixture.stdout(&["--json", "session", "children", run, "--recursive"]);
    let recursive: serde_json::Value = serde_json::from_str(&recursive).expect("recursive json");
    assert_eq!(recursive, walked, "`tree` IS `children --recursive`");

    // A leaf is an empty list, not an error and not a parent's rows.
    let leaf: serde_json::Value =
        serde_json::from_str(&fixture.stdout(&["--json", "session", "tree", &grandchild]))
            .expect("leaf json");
    assert_eq!(leaf["count"].as_u64(), Some(0), "{leaf}");

    // An id the server does not know is NOT answered with "no children": that
    // is the confident wrong answer this milestone exists to remove.
    let unknown = fixture.ah(&["--json", "session", "children", "no-such-session"]);
    assert!(
        !unknown.status.success(),
        "an unknown id must be refused rather than reported as childless: {}",
        String::from_utf8_lossy(&unknown.stdout)
    );
}

impl ChildrenFixture {
    /// Bind `name` to `session_id` in `host`'s scope, as the store claims a
    /// handle (`session_handles`, `specs/Session-Handles.md` SH-AREQ1).
    async fn seed_handle(&self, session_id: &str, host: &str, name: &str) {
        sqlx::query(
            "INSERT INTO session_handles \
             (org_id, session_id, scope_kind, qualifier, name, origin, bound_at) \
             VALUES (?, ?, 'host', ?, ?, 'requested', ?)",
        )
        .bind(org())
        .bind(session_id)
        .bind(host)
        .bind(name)
        .bind("2026-10-01T00:00:00Z")
        .execute(self.db.pool())
        .await
        .expect("seed a handle");
    }
}

/// `ah session show` takes a handle (`specs/Session-Handles.md` SH-AREQ7):
/// the server's resolver names the session, and the child count is the
/// children of that session's id, which the handle itself is not. An
/// ambiguous short handle fails listing each candidate with its handle, and
/// `ah session list --manager` / `--handle` list only the matching sessions.
///
/// The fleet's measurement: the CLI probed the handle as an id prefix under a
/// 3 s bound and then fetched every session to count children, so on a hub
/// with 4,000 sessions `show <handle>` never answered.
///
/// @tag ah-cli
/// @tag integration
/// @spec specs/CLI/session.md
/// @spec specs/Session-Handles.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_session_show_takes_a_handle_and_counts_its_children() {
    let mut fixture = ChildrenFixture::new("show-by-handle").await;
    let run = "6f1e5b0e-3333-4000-8000-00000000cccc";
    let other = "6f1e5b0e-3333-4000-8000-00000000dddd";
    fixture.seed_session(run, "running", &[]).await;
    fixture.seed_session(other, "running", &[]).await;
    fixture.seed_session(&format!("{run}.security"), "completed", &[run]).await;
    fixture.seed_session(&format!("{run}.idioms"), "completed", &[run]).await;
    fixture.seed_handle(run, "build-03", "promote-isonim@promotions").await;
    fixture.seed_handle(other, "build-04", "promote-isonim@promotions").await;

    for reference in [
        "build-03:promote-isonim@promotions",
        "@promote-isonim@promotions",
    ] {
        let output = fixture.ah(&["--json", "session", "show", reference]);
        if reference.starts_with('@') {
            // Held on two hosts: ambiguous, and the error names both.
            assert!(!output.status.success(), "{reference} must be ambiguous");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("is ambiguous"), "{stderr}");
            assert!(
                stderr.contains(&format!("{run}  build-03:promote-isonim@promotions")),
                "{stderr}"
            );
            assert!(
                stderr.contains(&format!("{other}  build-04:promote-isonim@promotions")),
                "{stderr}"
            );
            continue;
        }
        assert!(
            output.status.success(),
            "`ah session show {reference}` failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let shown: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("session show json");
        assert_eq!(shown["id"], run, "{shown}");
        assert_eq!(shown["childCount"].as_u64(), Some(2), "{shown}");
        let mut children: Vec<String> = shown["childSessionIds"]
            .as_array()
            .map(|ids| ids.iter().filter_map(|id| id.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        children.sort();
        assert_eq!(
            children,
            [format!("{run}.idioms"), format!("{run}.security")]
        );
    }

    let listed = fixture.stdout(&["--json", "session", "list", "--manager", "promotions"]);
    let listed: serde_json::Value = serde_json::from_str(&listed).expect("session list json");
    let mut ids: Vec<&str> = listed["items"]
        .as_array()
        .map(|items| items.iter().filter_map(|item| item["id"].as_str()).collect())
        .unwrap_or_default();
    ids.sort_unstable();
    assert_eq!(ids, [run, other], "{listed}");

    let listed = fixture.stdout(&[
        "--json",
        "session",
        "list",
        "--handle",
        "build-04:promote-isonim@promotions",
    ]);
    let listed: serde_json::Value = serde_json::from_str(&listed).expect("session list json");
    assert_eq!(listed["total"], 1, "{listed}");
    assert_eq!(listed["items"][0]["id"], other, "{listed}");
}
