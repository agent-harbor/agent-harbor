// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA1 end-to-end: workspace detection, identity and configuration source, as
//! the real `ah` binary reports them.
//!
//! `specs/Workspaces.md` §"Auto-Detection Algorithm" and
//! `specs/Workspace-Repositories.md` §"Identity", §"Configuration source and
//! precedence". Every scenario runs on a real multi-repository Git fixture
//! (`ah_repo::test_helpers::multi_repo`): a root checkout with member
//! repositories inside it, cloned from local bare `file://` remotes, and a
//! submodule nested in a member.
//!
//! The binary runs with `HOME`, the XDG directories and `AH_HOME` pointed into the
//! fixture and every inherited `AH_*` variable removed, so no developer
//! configuration or state is read or written. No mocks.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
#[path = "common/failure_log.rs"]
mod failure_log;

use ah_core::workspace::{
    WorkspaceConfig, WorkspaceSourceDecl, WorkspaceUid, write_workspace_config,
};
use ah_repo::test_helpers::multi_repo::WorkspaceFixture;
use failure_log::FailureLog;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// An isolated user environment for the `ah` binary.
struct IsolatedUser {
    home: PathBuf,
}

impl IsolatedUser {
    fn new(fixture: &WorkspaceFixture) -> Self {
        let home = fixture.base.join("home");
        for dir in [".config", ".local/share", ".local/state", ".cache", "ah"] {
            std::fs::create_dir_all(home.join(dir)).expect("isolated home");
        }
        std::fs::write(home.join(".gitconfig"), "").expect("empty git config");
        Self { home }
    }

    /// Run `ah <args>` in `cwd`, logging the full output.
    fn ah(&self, cwd: &Path, args: &[&str], log: &mut FailureLog) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("AH_") {
                cmd.env_remove(key);
            }
        }
        cmd.args(args)
            .current_dir(cwd)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("AH_HOME", self.home.join("ah"))
            .env("AH_LOG_LEVEL", "error")
            .env("GIT_CONFIG_GLOBAL", self.home.join(".gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        let output = cmd.reliable_output().expect("run ah");
        log.output(
            &format!("ah {} (in {})", args.join(" "), cwd.display()),
            &output,
        );
        output
    }

    /// Run `ah <args>` and return its stdout, failing the test if it fails.
    fn ah_ok(&self, cwd: &Path, args: &[&str], log: &mut FailureLog) -> String {
        let output = self.ah(cwd, args, log);
        assert!(
            output.status.success(),
            "ah {} failed in {}: {}",
            args.join(" "),
            cwd.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }
}

/// The value of the first `<label>: <value>` line, trimmed of leading spaces.
fn field(report: &str, label: &str) -> String {
    let prefix = format!("{label}: ");
    report
        .lines()
        .map(str::trim_start)
        .find_map(|line| line.strip_prefix(&prefix))
        .map(str::to_string)
        .unwrap_or_else(|| panic!("no `{label}:` line in:\n{report}"))
}

/// The workspace fixture of the detection scenarios: two members — one with a
/// committed `.ah/`, one with a generated, untracked `.ah/` — and a submodule
/// nested in the first.
fn detection_fixture() -> WorkspaceFixture {
    let fixture = WorkspaceFixture::builder()
        .member("alpha")
        .member("beta")
        .nested_submodule("alpha", "vendored")
        .build()
        .expect("fixture");
    let alpha = fixture.member("alpha").expect("alpha");
    fixture
        .commit_files(
            &alpha,
            &[(".ah/recipes/vm.toml", "# committed recipe\n")],
            "committed .ah",
        )
        .expect("commit .ah");
    let beta = fixture.member("beta").expect("beta");
    std::fs::create_dir_all(beta.join(".ah")).expect("generated .ah");
    std::fs::write(beta.join(".ah/semantic-index.db"), b"index").expect("index");
    fixture
}

/// Every working directory the detection scenarios probe: the root, each member
/// and its `.ah/`, and the nested submodule.
fn probe_dirs(fixture: &WorkspaceFixture) -> Vec<PathBuf> {
    let alpha = fixture.member("alpha").expect("alpha");
    let beta = fixture.member("beta").expect("beta");
    let (_, vendored) = fixture.submodules[0].clone();
    vec![
        fixture.root.clone(),
        alpha.clone(),
        alpha.join(".ah"),
        alpha.join(".ah/recipes"),
        beta.clone(),
        beta.join(".ah"),
        vendored,
    ]
}

/// Vacuity guard shared by both detection scenarios: each member really has an
/// `.ah/`, the submodule is a repository, and the probes exist.
fn assert_members_carry_ah_directories(fixture: &WorkspaceFixture) {
    for (name, path) in &fixture.members {
        assert!(path.join(".ah").is_dir(), "member {name} must contain .ah/");
    }
    let (_, vendored) = &fixture.submodules[0];
    assert!(
        vendored.join(".git").exists(),
        "the nested submodule must be a repository"
    );
    for dir in probe_dirs(fixture) {
        assert!(dir.is_dir(), "{} must exist", dir.display());
    }
}

/// `ah workspace show` from every probe: one root and one ID.
fn resolve_from_every_probe(
    user: &IsolatedUser,
    fixture: &WorkspaceFixture,
    log: &mut FailureLog,
) -> (String, String) {
    let mut seen: Vec<(PathBuf, String, String)> = Vec::new();
    for dir in probe_dirs(fixture) {
        let report = user.ah_ok(&dir, &["workspace", "show"], log);
        seen.push((dir, field(&report, "Workspace"), field(&report, "ID")));
    }
    let root = fixture.root.display().to_string();
    let wrong: Vec<String> = seen
        .iter()
        .filter(|(_, ws, id)| *ws != root || *id != seen[0].2)
        .map(|(dir, ws, id)| format!("from {}: workspace {ws}, id {id}", dir.display()))
        .collect();
    assert!(
        wrong.is_empty(),
        "every directory must resolve to {root} with id {}:\n{}",
        seen[0].2,
        wrong.join("\n")
    );
    (seen[0].1.clone(), seen[0].2.clone())
}

/// The same fixture without `.ah-workspace`: from the root, inside each member
/// and its `.ah/`, and from the nested submodule, `ah workspace show` reports the
/// fixture root and one path-derived ID. Moving the checkout changes that ID.
///
/// Vacuity guard: no `.ah-workspace` exists, and each member contains `.ah/`.
///
/// Falsifying mutation: restoring the `.ah/` step of `detect_workspace()` makes
/// each member resolve as its own root.
#[test]
fn e2e_wa1_unenrolled_detection_ignores_member_ah_directories() {
    let mut log = FailureLog::new(
        "wa1",
        "e2e_wa1_unenrolled_detection_ignores_member_ah_directories",
    );
    let mut fixture = detection_fixture();
    let user = IsolatedUser::new(&fixture);
    assert_members_carry_ah_directories(&fixture);
    let mut ancestor = Some(fixture.root.as_path());
    while let Some(dir) = ancestor {
        assert!(
            !dir.join(".ah-workspace").exists(),
            "{} has .ah-workspace; this scenario is the unenrolled one",
            dir.display()
        );
        ancestor = dir.parent();
    }

    let (_, id) = resolve_from_every_probe(&user, &fixture, &mut log);
    let report = user.ah_ok(&fixture.root, &["workspace", "show"], &mut log);
    assert!(
        field(&report, "Identity").starts_with("path-derived"),
        "{report}"
    );
    assert!(
        !id.starts_with("ws_"),
        "an unenrolled workspace has no ws_ ID: {id}"
    );

    let moved = fixture.base.join("moved").join("workspace");
    fixture.move_root(&moved).expect("move checkout");
    let (_, moved_id) = resolve_from_every_probe(&user, &fixture, &mut log);
    assert_ne!(
        moved_id, id,
        "an unenrolled workspace's path-derived ID changes when it moves"
    );
}

/// An enrolled root workspace repository: `ah workspace show` from every
/// directory yields one root and one `ws_` ID, and moving the checkout keeps the
/// ID.
///
/// Vacuity guard: each member contains `.ah/` before probing.
///
/// Negative control: an unrelated sibling checkout outside the workspace resolves
/// to a different ID.
#[test]
fn e2e_wa1_resolution_from_any_working_directory() {
    let mut log = FailureLog::new("wa1", "e2e_wa1_resolution_from_any_working_directory");
    let mut fixture = detection_fixture();
    let user = IsolatedUser::new(&fixture);
    let uid = WorkspaceUid::generate();
    write_workspace_config(
        &fixture.root,
        &WorkspaceConfig {
            id: Some(uid.clone()),
            name: Some("wa1".to_string()),
            ..WorkspaceConfig::default()
        },
    )
    .expect("write .ah-workspace");
    fixture.git(&fixture.root, &["add", ".ah-workspace"]).expect("add marker");
    fixture
        .git(&fixture.root, &["commit", "--quiet", "-m", "enroll"])
        .expect("commit marker");
    assert_members_carry_ah_directories(&fixture);

    let (_, id) = resolve_from_every_probe(&user, &fixture, &mut log);
    assert_eq!(id, uid.as_str());
    let report = user.ah_ok(&fixture.root, &["workspace", "show"], &mut log);
    assert!(
        field(&report, "Identity").starts_with("enrolled"),
        "{report}"
    );

    let moved = fixture.base.join("moved").join("renamed-workspace");
    fixture.move_root(&moved).expect("move checkout");
    let (_, moved_id) = resolve_from_every_probe(&user, &fixture, &mut log);
    assert_eq!(
        moved_id,
        uid.as_str(),
        "the enrolled ID survives moving the checkout"
    );

    // Negative control: an unrelated checkout outside the workspace.
    let sibling = fixture.base.join("outside").join("beta-elsewhere");
    fixture.clone_remote("beta", &sibling).expect("sibling checkout");
    let report = user.ah_ok(&sibling, &["workspace", "show"], &mut log);
    assert_eq!(field(&report, "Workspace"), sibling.display().to_string());
    assert_ne!(
        field(&report, "ID"),
        uid.as_str(),
        "an unrelated checkout must not share the ID"
    );
}

/// Write `.ah-workspace` declaring `source` at the fixture root.
fn declare_source(fixture: &WorkspaceFixture, source: Option<WorkspaceSourceDecl>) {
    write_workspace_config(
        &fixture.root,
        &WorkspaceConfig {
            source,
            ..WorkspaceConfig::default()
        },
    )
    .expect("write .ah-workspace");
}

/// Root, dedicated and DB-only sources each resolve, and `ah config --explain`
/// and `ah workspace show` report source repository, revision, path and origin.
/// With a root source, a member's `.agents/workspace.toml` is not read. The
/// root's `.agents/config.toml` and `.agents/workspace.toml` report different
/// scopes, in a single-repo workspace too.
///
/// Vacuity guard: the member's file sets a distinct value, and a dedicated source
/// pointed at that member shows the value is visible when the file is read.
#[test]
fn e2e_wa1_source_selection_and_origin_reported() {
    let mut log = FailureLog::new("wa1", "e2e_wa1_source_selection_and_origin_reported");
    let fixture = WorkspaceFixture::builder()
        .member("alpha")
        .member("cfg")
        .build()
        .expect("fixture");
    let user = IsolatedUser::new(&fixture);
    let root = fixture.root.clone();
    let alpha = fixture.member("alpha").expect("alpha");
    let cfg = fixture.member("cfg").expect("cfg");
    let root_head = fixture
        .commit_files(
            &root,
            &[
                (
                    ".agents/workspace.toml",
                    "editor = \"root-workspace-editor\"\n",
                ),
                (
                    ".agents/config.toml",
                    "browser-profile = \"root-repo-profile\"\n",
                ),
            ],
            "root configuration",
        )
        .expect("root files");
    let alpha_head = fixture
        .commit_files(
            &alpha,
            &[(
                ".agents/workspace.toml",
                "editor = \"member-workspace-editor\"\n",
            )],
            "member workspace file",
        )
        .expect("member file");

    // ── Root source (the default): the member's file is not read. ─────────────
    let explain = user.ah_ok(&alpha, &["config", "editor", "--explain"], &mut log);
    assert_eq!(
        field(&explain, "Winning scope"),
        "workspace-file",
        "{explain}"
    );
    assert_eq!(
        field(&explain, "Winning layer"),
        root.join(".agents/workspace.toml").display().to_string()
    );
    assert!(explain.contains("root-workspace-editor"), "{explain}");
    assert!(
        !explain.contains("member-workspace-editor"),
        "the member's file was read:\n{explain}"
    );
    for report in [
        explain.clone(),
        user.ah_ok(&alpha, &["workspace", "show"], &mut log),
    ] {
        assert_eq!(field(&report, "Configuration source"), "root", "{report}");
        assert!(field(&report, "Origin").starts_with("default"), "{report}");
        assert_eq!(field(&report, "Repository"), root.display().to_string());
        assert_eq!(field(&report, "Revision"), root_head);
        assert_eq!(field(&report, "Path"), ".agents/workspace.toml");
        assert!(
            field(&report, "Workspace file").starts_with("loaded"),
            "{report}"
        );
    }

    // The root's two files are two scopes.
    let repo_key = user.ah_ok(&root, &["config", "browser-profile", "--explain"], &mut log);
    assert_eq!(field(&repo_key, "Winning scope"), "repo", "{repo_key}");
    assert_eq!(
        field(&repo_key, "Winning layer"),
        root.join(".agents/config.toml").display().to_string()
    );
    let ws_key = user.ah_ok(&root, &["config", "editor", "--explain"], &mut log);
    assert_eq!(
        field(&ws_key, "Winning scope"),
        "workspace-file",
        "{ws_key}"
    );

    // ── Dedicated source at the member: the vacuity guard. ─────────────────────
    declare_source(
        &fixture,
        Some(WorkspaceSourceDecl::Dedicated {
            repo: "alpha".to_string(),
            rev: alpha_head.clone(),
            path: ".agents/workspace.toml".to_string(),
        }),
    );
    let explain = user.ah_ok(&root, &["config", "editor", "--explain"], &mut log);
    assert!(
        explain.contains("member-workspace-editor"),
        "the member's distinct value must be visible when its file is the selected source:\n{explain}"
    );

    // ── Dedicated source at a pinned commit of a configuration repository. ────
    let pinned = fixture
        .commit_files(
            &cfg,
            &[("ws/workspace.toml", "editor = \"dedicated-pinned\"\n")],
            "pinned",
        )
        .expect("pinned commit");
    fixture
        .commit_files(
            &cfg,
            &[("ws/workspace.toml", "editor = \"dedicated-later\"\n")],
            "later",
        )
        .expect("later commit");
    std::fs::write(
        cfg.join("ws/workspace.toml"),
        "editor = \"dedicated-uncommitted\"\n",
    )
    .expect("uncommitted edit");
    declare_source(
        &fixture,
        Some(WorkspaceSourceDecl::Dedicated {
            repo: "cfg".to_string(),
            rev: pinned.clone(),
            path: "ws/workspace.toml".to_string(),
        }),
    );
    let explain = user.ah_ok(&alpha, &["config", "editor", "--explain"], &mut log);
    assert!(
        explain.contains("dedicated-pinned"),
        "the pinned revision must be read:\n{explain}"
    );
    for absent in [
        "dedicated-later",
        "dedicated-uncommitted",
        "root-workspace-editor",
    ] {
        assert!(
            !explain.contains(absent),
            "{absent} must not be read:\n{explain}"
        );
    }
    let marker = root.join(".ah-workspace").display().to_string();
    for report in [
        explain,
        user.ah_ok(&alpha, &["workspace", "show"], &mut log),
    ] {
        assert_eq!(
            field(&report, "Configuration source"),
            "dedicated",
            "{report}"
        );
        assert_eq!(
            field(&report, "Origin"),
            format!("declared by [source] in {marker}")
        );
        assert_eq!(field(&report, "Repository"), cfg.display().to_string());
        assert_eq!(field(&report, "Revision"), pinned);
        assert_eq!(field(&report, "Path"), "ws/workspace.toml");
        assert!(
            field(&report, "Workspace file").starts_with("loaded"),
            "{report}"
        );
    }

    // ── DB-only source: no file is read. ───────────────────────────────────────
    declare_source(&fixture, Some(WorkspaceSourceDecl::DbOnly));
    let explain = user.ah_ok(&root, &["config", "editor", "--explain"], &mut log);
    assert!(
        explain.contains("Configuration key 'editor' not found"),
        "{explain}"
    );
    for report in [explain, user.ah_ok(&root, &["workspace", "show"], &mut log)] {
        assert_eq!(
            field(&report, "Configuration source"),
            "db-only",
            "{report}"
        );
        assert_eq!(
            field(&report, "Origin"),
            format!("declared by [source] in {marker}")
        );
        assert_eq!(field(&report, "Repository"), "(none)");
        assert_eq!(field(&report, "Revision"), "(none)");
        assert_eq!(field(&report, "Path"), "(none)");
        assert!(
            field(&report, "Workspace file").starts_with("none (db-only"),
            "{report}"
        );
    }

    // ── A single-repo workspace: both files in the one repository. ─────────────
    let single = WorkspaceFixture::builder().root_name("single").build().expect("single");
    let single_user = IsolatedUser::new(&single);
    single
        .commit_files(
            &single.root,
            &[
                (
                    ".agents/workspace.toml",
                    "editor = \"single-workspace-editor\"\n",
                ),
                (
                    ".agents/config.toml",
                    "browser-profile = \"single-repo-profile\"\n",
                ),
            ],
            "single-repo configuration",
        )
        .expect("single files");
    let repo_key = single_user.ah_ok(
        &single.root,
        &["config", "browser-profile", "--explain"],
        &mut log,
    );
    assert_eq!(field(&repo_key, "Winning scope"), "repo", "{repo_key}");
    let ws_key = single_user.ah_ok(&single.root, &["config", "editor", "--explain"], &mut log);
    assert_eq!(
        field(&ws_key, "Winning scope"),
        "workspace-file",
        "{ws_key}"
    );
    assert_eq!(
        field(&ws_key, "Workspace"),
        single.root.display().to_string()
    );
    assert_eq!(field(&ws_key, "Detection"), "SingleRepoFallback");
}

/// A `.ah/config.toml` in the workspace is reported as unread and offered for
/// import; its values never appear in resolved configuration.
///
/// Negative control: after an explicit import the values resolve with the
/// import's origin.
#[test]
fn e2e_wa1_legacy_ah_config_reported_not_loaded() {
    let mut log = FailureLog::new("wa1", "e2e_wa1_legacy_ah_config_reported_not_loaded");
    let fixture = WorkspaceFixture::builder().member("alpha").build().expect("fixture");
    let user = IsolatedUser::new(&fixture);
    let root = fixture.root.clone();
    let alpha = fixture.member("alpha").expect("alpha");
    let legacy = root.join(".ah/config.toml");
    std::fs::create_dir_all(legacy.parent().expect("parent")).expect(".ah");
    std::fs::write(&legacy, "editor = \"legacy-editor\"\n").expect("legacy file");

    // Never loaded: not by `get`, not by `--explain`, from the root or a member.
    for dir in [&root, &alpha] {
        let get = user.ah(dir, &["config", "get", "editor"], &mut log);
        assert!(
            !String::from_utf8_lossy(&get.stdout).contains("legacy-editor"),
            "the legacy value resolved from {}",
            dir.display()
        );
        let explain = user.ah_ok(dir, &["config", "editor", "--explain"], &mut log);
        assert!(
            explain.contains("Configuration key 'editor' not found"),
            "{explain}"
        );
    }

    // Reported as unread, with the import offered, by both surfaces.
    let offer = format!(
        "ah workspace import-legacy-config --from {}",
        legacy.display()
    );
    for report in [
        user.ah_ok(&alpha, &["config", "--explain"], &mut log),
        user.ah_ok(&alpha, &["workspace", "show"], &mut log),
    ] {
        let line = report
            .lines()
            .find(|line| line.contains(&legacy.display().to_string()))
            .unwrap_or_else(|| panic!("the legacy file is not reported:\n{report}"));
        assert!(line.contains("UNREAD"), "{line}");
        assert!(line.contains(&offer), "{line}");
        assert!(
            !report.contains("legacy-editor"),
            "a report must not quote the legacy values"
        );
    }

    // A dry run writes nothing.
    let dry = user.ah_ok(
        &root,
        &["workspace", "import-legacy-config", "--dry-run"],
        &mut log,
    );
    assert!(dry.contains("Would import 1 key(s)"), "{dry}");
    assert!(legacy.is_file());
    assert!(!root.join(".agents/workspace.toml").exists());

    // Negative control: the explicit import makes the values resolve, with the
    // import's origin.
    user.ah_ok(&root, &["workspace", "import-legacy-config"], &mut log);
    assert!(!legacy.exists(), "the imported file is renamed");
    assert!(root.join(".ah/config.toml.imported").is_file());
    let explain = user.ah_ok(&alpha, &["config", "editor", "--explain"], &mut log);
    assert_eq!(
        field(&explain, "Winning scope"),
        "workspace-file",
        "{explain}"
    );
    assert_eq!(
        field(&explain, "Winning layer"),
        root.join(".agents/workspace.toml").display().to_string()
    );
    assert!(explain.contains("legacy-editor"), "{explain}");
    let get = user.ah_ok(&alpha, &["config", "get", "editor"], &mut log);
    assert!(get.contains("legacy-editor"), "{get}");
    let show = user.ah_ok(&alpha, &["workspace", "show"], &mut log);
    assert!(
        !show.contains("Legacy configuration"),
        "no longer unread:\n{show}"
    );
}

/// Serve the production `ah-rest-server` in its local, single-user shape on
/// `database` (this machine's database, as the local daemon does), run
/// `work` against its base URL, and stop it.
async fn with_local_server<F, Fut>(database: &Path, work: F)
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let config = ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("loopback"),
        database_path: database.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let server = ah_rest_server::Server::new(config).await.expect("the local server boots");
    let bound = server.bind().await.expect("bind the local server");
    let base_url = format!("http://{}", bound.local_addr());
    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(async move {
        bound
            .serve_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });
    work(base_url).await;
    let _ = shutdown.send(());
    let _ = tokio::time::timeout(std::time::Duration::from_secs(30), serving).await;
}

/// A `db-only` source has no workspace file: its configuration is the DB
/// workspace layer, keyed by the workspace's identity. In a local deployment
/// (no server configured) a value set through the local server's configuration
/// API at the workspace scope resolves in `ah config --explain` with its
/// `db-workspace` origin, from this machine's database, and `ah workspace
/// show` reports the layer it loaded.
///
/// Negative control: a second `db-only` workspace on the same machine does not
/// see the value, and an unenrolled `db-only` workspace has no DB workspace
/// layer at all — the scope is keyed by identity.
///
/// Vacuity guard: the value is asserted stored, keyed by the first workspace's
/// identity, and both enrolled workspaces have identities.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_wa1_db_only_source_loads_the_db_workspace_layer() {
    let mut log = FailureLog::new("wa1", "e2e_wa1_db_only_source_loads_the_db_workspace_layer");
    let first = WorkspaceFixture::builder().build().expect("fixture");
    let second = WorkspaceFixture::builder().build().expect("fixture");
    let unenrolled = WorkspaceFixture::builder().build().expect("fixture");
    for fixture in [&first, &second, &unenrolled] {
        declare_source(fixture, Some(WorkspaceSourceDecl::DbOnly));
    }
    let user = IsolatedUser::new(&first);
    for (fixture, name) in [(&first, "first"), (&second, "second")] {
        user.ah_ok(
            &fixture.root,
            &["workspace", "enroll", "--name", name],
            &mut log,
        );
    }
    let identity = |fixture: &WorkspaceFixture| -> String {
        let text = std::fs::read_to_string(fixture.root.join(".ah-workspace")).expect("marker");
        let table: toml::Table = text.parse().expect("marker parses");
        table.get("id").and_then(toml::Value::as_str).expect("identity").to_string()
    };
    let (uid_first, uid_second) = (identity(&first), identity(&second));

    let database = user.home.join("ah/daemon.sqlite");
    let mut stored = Vec::new();
    with_local_server(&database, |base_url| {
        let uid = uid_first.clone();
        let stored = &mut stored;
        async move {
            let response = reqwest::Client::new()
                .put(format!("{base_url}/api/v1/extensions/defaults"))
                .json(&serde_json::json!({
                    "scope": "workspace",
                    "workspaceId": uid,
                    "add": [{ "name": "wa1-db-only" }],
                }))
                .send()
                .await
                .expect("PUT extras defaults");
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            assert!(status.is_success(), "PUT extras defaults: {status} {body}");
            stored.push(body);
        }
    })
    .await;
    let keys: Vec<String> = {
        let db = ah_local_db::Database::open_sqlite_path(&database, &Default::default())
            .await
            .expect("open the machine's database");
        sqlx::query_scalar(
            "SELECT scope_key FROM config_fragments WHERE scope = 'workspace' ORDER BY scope_key",
        )
        .fetch_all(db.pool())
        .await
        .expect("read the DB workspace keys")
    };

    let key = "extensions.wa1-db-only.enabled";
    let explain_first = user.ah_ok(&first.root, &["config", key, "--explain"], &mut log);
    let layers_first = user.ah_ok(&first.root, &["config", "--explain"], &mut log);
    let show_first = user.ah_ok(&first.root, &["workspace", "show"], &mut log);
    let explain_second = user.ah_ok(&second.root, &["config", key, "--explain"], &mut log);
    let layers_unenrolled = user.ah_ok(&unenrolled.root, &["config", "--explain"], &mut log);

    // Vacuity guard.
    assert!(
        uid_first.starts_with("ws_") && uid_second.starts_with("ws_") && uid_first != uid_second
    );
    assert_eq!(
        keys,
        vec![uid_first.clone()],
        "vacuity: stored by identity ({stored:?})"
    );

    assert_eq!(
        field(&explain_first, "Winning scope"),
        "db-workspace",
        "{explain_first}"
    );
    assert_eq!(
        field(&explain_first, "Owning fragment"),
        "extensions",
        "{explain_first}"
    );
    assert!(
        field(&explain_first, "Winning layer").starts_with("local database "),
        "{explain_first}"
    );
    assert!(
        field(&layers_first, "db-workspace").contains("loaded (extensions)"),
        "{layers_first}"
    );
    assert!(
        field(&show_first, "Workspace file").starts_with("none (db-only"),
        "{show_first}"
    );
    assert!(
        field(&show_first, "DB workspace layer")
            .contains(&format!("(workspace {uid_first}) loaded (extensions)")),
        "{show_first}"
    );
    assert!(
        explain_second.contains(&format!("Configuration key '{key}' not found")),
        "negative control: another workspace's DB layer does not apply:\n{explain_second}"
    );
    assert!(
        field(&layers_unenrolled, "db-workspace").starts_with("(none"),
        "an unenrolled workspace has no DB workspace layer:\n{layers_unenrolled}"
    );
}
