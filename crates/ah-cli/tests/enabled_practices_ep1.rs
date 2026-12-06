// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Enabled-Practices **EP1**: practice extension points in manifests and
//! enablement (`milestones/2026-10-06-Enabled-Practices.milestones.org`;
//! `specs/Extensions.md` §"Planned Changes: Practice Extension Points").
//!
//! Every test here drives the **real `ah` binary** over real scoped TOML files
//! (the user file at `$AH_HOME/config.toml`, a repository's
//! `.agents/config.toml` and `.agents/config.user.toml`), the real layered
//! configuration resolution, Extensions installed into the real store
//! (`$AH_HOME/extensions/<name>/extension.toml`) and built-in Extensions
//! resolved through a real ah-lib overlay directory. The database leg of
//! `e2e_practices_builtin_default_enablement_and_pins` runs the server's real
//! session configuration resolution over a SQLite file and over the ephemeral
//! PostgreSQL the `just test-*` recipes provide (`DATABASE_URL`).
//!
//! # Mocks
//!
//! One seam, no mock: PostgreSQL opens tenant transactions only through an
//! org-context provider, which a hosted server wires to its signed request
//! context. The test connects as the ephemeral cluster's superuser, for which
//! there is no row-level security to establish a context for, so
//! [`SuperuserOrgContext`] establishes nothing; every statement still runs
//! against the real PostgreSQL schema and data.
//!
//! A launch is driven only as far as Agent Harbor's own refusal: the
//! fixture launch (`ah agent start --agent gemini --non-interactive`, no
//! prompt) is refused by argument validation right after the enablement gate,
//! so a launch that passes the gate is shown to have passed it by that
//! refusal's message, and no agent binary is needed or started.
//!
//! Each test writes its full output to its own log under
//! `target/test-logs/enabled-practices-ep1/` and prints the path only on
//! failure.

#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use ah_process_output::ReliableOutput;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "common/user_profile.rs"]
mod user_profile;

use serde_json::Value;

// ---------------------------------------------------------------------------
// Logging
// ---------------------------------------------------------------------------

/// A per-test log file; its path and size are printed only when the test
/// panics.
struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/enabled-practices-ep1");
        fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write the test log");
    }
}

impl Drop for TestLog {
    // Test-failure output pointing at the log (allowed for tests by
    // specs/Logging-Guidelines.md); no tracing subscriber is installed.
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// The contract options every `branching-model` provider declares.
const BRANCHING_CONTRACT: &str = "[[options]]\nkey = \"landing-branch\"\ntype = \"string\"\n\n\
                                  [[options]]\nkey = \"publish-landing-branch-on-start\"\n\
                                  type = \"bool\"\ndefault = false\n";

/// An isolated home, a repository with `.agents/`, a store and an ah-lib
/// overlay.
struct Fixture {
    _temp: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    overlay: PathBuf,
    sources: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let repo = temp.path().join("repo");
        let overlay = temp.path().join("ah-lib-overlay");
        let sources = temp.path().join("sources");
        for dir in [&home, &repo.join(".agents"), &overlay, &sources] {
            fs::create_dir_all(dir).expect("create fixture directory");
        }
        let fixture = Self {
            _temp: temp,
            home,
            repo,
            overlay,
            sources,
        };
        // The overlay is selected by the user's own (trusted) configuration.
        fixture.write_user(&format!(
            "[ah-lib]\noverlay-path = {}\n",
            toml_string(&fixture.overlay)
        ));
        fixture
    }

    fn user_config(&self) -> PathBuf {
        self.home.join("config.toml")
    }

    fn repo_config(&self) -> PathBuf {
        self.repo.join(".agents/config.toml")
    }

    fn repo_user_config(&self) -> PathBuf {
        self.repo.join(".agents/config.user.toml")
    }

    /// Replace the user file, keeping the overlay selection.
    fn write_user(&self, contents: &str) {
        let overlay = format!("[ah-lib]\noverlay-path = {}\n", toml_string(&self.overlay));
        let body = if contents.contains("[ah-lib]") {
            contents.to_string()
        } else {
            format!("{contents}\n{overlay}")
        };
        fs::write(self.user_config(), body).expect("write the user config");
    }

    fn write_repo(&self, contents: &str) {
        fs::write(self.repo_config(), contents).expect("write the repo config");
    }

    /// Install an Extension into the store, as `ah extensions add` leaves it.
    fn install(&self, name: &str, header: &str, tables: &str) {
        write_extension(&self.home.join("extensions"), name, header, tables);
    }

    /// Ship a built-in through the overlay (`ah-lib://extensions/<name>`).
    fn builtin(&self, name: &str, header: &str, tables: &str) {
        write_extension(&self.overlay.join("extensions"), name, header, tables);
    }

    /// Write an Extension source tree for `ah extensions add --from`.
    fn source(&self, name: &str, header: &str, tables: &str) -> PathBuf {
        write_extension(&self.sources, name, header, tables);
        self.sources.join(name)
    }

    /// Run `ah` in the repository with this fixture's home. Every command but a
    /// launch (which takes `--cwd`) names the repository with the global
    /// `--repo`, which is what populates the repository-scope paths of the
    /// command's configuration.
    fn ah(&self, log: &mut TestLog, args: &[&str]) -> (bool, String, String) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .current_dir(&self.repo)
            .env("AH_HOME", &self.home)
            .envs(user_profile::user_profile_env(&self.home.join("profile")));
        if args.first() != Some(&"agent") {
            command.arg("--repo").arg(&self.repo);
        }
        command.args(args);
        for key in [
            "AH_API_BASE_URL",
            "AH_REMOTE_SERVER",
            "AH_DAEMON_DB_PATH",
            "AH_LIB_DIR",
        ] {
            command.env_remove(key);
        }
        let git: Vec<_> = std::env::vars_os()
            .map(|(key, _)| key)
            .filter(|key| key.to_string_lossy().to_ascii_uppercase().starts_with("GIT_"))
            .collect();
        for key in git {
            command.env_remove(key);
        }
        let output = command.reliable_output().expect("run the ah binary");
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        log.record(format!(
            "$ ah {}\nstatus: {}\nstdout:\n{stdout}\nstderr:\n{stderr}\n",
            args.join(" "),
            output.status
        ));
        (output.status.success(), stdout, stderr)
    }

    /// The fixture launch: refused by argument validation right after the
    /// enablement gate.
    fn launch(&self, log: &mut TestLog) -> (bool, String) {
        let repo = self.repo.to_string_lossy().to_string();
        let (ok, _, stderr) = self.ah(
            log,
            &[
                "agent",
                "start",
                "--no-sandbox",
                "--agent",
                "gemini",
                "--non-interactive",
                "--cwd",
                &repo,
            ],
        );
        (ok, stderr)
    }

    /// `ah extensions --json list`, as JSON.
    fn list(&self, log: &mut TestLog, category: Option<&str>) -> Value {
        let mut args = vec!["extensions", "--json", "list"];
        if let Some(category) = category {
            args.extend(["--category", category]);
        }
        let (ok, stdout, stderr) = self.ah(log, &args);
        assert!(ok, "list succeeds: {stderr}");
        serde_json::from_str(&stdout).expect("list prints JSON")
    }
}

/// The message argument validation refuses the fixture launch with: its
/// presence proves the launch passed the enablement gate.
const PAST_THE_GATE: &str = "--non-interactive with no prompt";

fn toml_string(path: &Path) -> String {
    toml::Value::String(path.to_string_lossy().to_string()).to_string()
}

/// Write `<root>/<name>/extension.toml` (top-level `header` keys, then
/// `tables`) with one skill file.
fn write_extension(root: &Path, name: &str, header: &str, tables: &str) {
    let dir = root.join(name);
    fs::create_dir_all(dir.join("skills")).expect("create the Extension directory");
    fs::write(
        dir.join("extension.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"EP1 fixture {name}\"\n\
             {header}\n[[skills]]\npath = \"skills/{name}.md\"\n\n{tables}"
        ),
    )
    .expect("write the manifest");
    fs::write(
        dir.join("skills").join(format!("{name}.md")),
        format!("# {name}\n"),
    )
    .expect("write the skill");
}

/// Install two `branching-model` providers declaring the full contract.
fn install_branching_pair(fixture: &Fixture) {
    for name in ["fb-practice", "abw-practice"] {
        fixture.install(
            name,
            "categories = [\"practice\"]\nprovides = [\"branching-model\"]",
            BRANCHING_CONTRACT,
        );
    }
}

fn entry<'a>(list: &'a Value, name: &str) -> &'a Value {
    list["extensions"]
        .as_array()
        .expect("extensions array")
        .iter()
        .find(|e| e["name"] == name)
        .unwrap_or_else(|| panic!("{name} is listed: {list}"))
}

fn read(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

/// The `ah config <key> --explain` field `name`.
fn field<'a>(explain: &'a str, name: &str) -> &'a str {
    explain
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{name}: ")))
        .unwrap_or_else(|| panic!("no '{name}' in:\n{explain}"))
}

// ---------------------------------------------------------------------------
// Verification entries
// ---------------------------------------------------------------------------

/// Real scoped TOML files enable two `branching-model` providers — one at the
/// user scope, one at the repository scope. The launch is refused before any
/// side effect, and the error names the slot, both providers and both keys'
/// origins (scope and file). Disabling one provider lets the launch through
/// the gate (control: argument validation then refuses it).
#[test]
fn e2e_practices_exclusive_slot_conflict_explained() {
    let mut log = TestLog::new("exclusive-slot-conflict");
    let fixture = Fixture::new();
    install_branching_pair(&fixture);
    fixture.write_user("[extensions.fb-practice]\nenabled = true\n");
    fixture.write_repo("[extensions.abw-practice]\nenabled = true\n");

    let (ok, stderr) = fixture.launch(&mut log);
    assert!(!ok, "the launch is refused");
    for needle in [
        "exclusive slot 'branching-model' has 2 effective providers",
        "'abw-practice' (extensions.abw-practice.enabled = true at repo scope (",
        "'fb-practice' (extensions.fb-practice.enabled = true at user scope (",
        &fixture.repo_config().display().to_string(),
        &fixture.user_config().display().to_string(),
    ] {
        assert!(stderr.contains(needle), "missing {needle:?} in:\n{stderr}");
    }
    assert!(
        !stderr.contains(PAST_THE_GATE),
        "refused at the gate, before argument validation:\n{stderr}"
    );

    // Control: one provider is valid and passes the gate.
    fixture.write_repo("[extensions.abw-practice]\nenabled = false\n");
    let (ok, stderr) = fixture.launch(&mut log);
    assert!(!ok);
    assert!(stderr.contains(PAST_THE_GATE), "past the gate:\n{stderr}");
    assert!(!stderr.contains("exclusive slot"), "{stderr}");
}

/// A provider that omits a contract option of its slot — and one that declares
/// it with the wrong type — fails enablement resolution before the launch;
/// the complete provider passes.
#[test]
fn e2e_practices_slot_contract_missing_option_rejected() {
    let mut log = TestLog::new("slot-contract");
    let fixture = Fixture::new();
    fixture.install(
        "half-branching",
        "provides = [\"branching-model\"]",
        "[[options]]\nkey = \"landing-branch\"\ntype = \"string\"\n",
    );
    fixture.write_user("[extensions.half-branching]\nenabled = true\n");
    let (ok, stderr) = fixture.launch(&mut log);
    assert!(!ok);
    assert!(
        stderr.contains(
            "'half-branching' provides slot 'branching-model' but does not declare its \
             contract option 'publish-landing-branch-on-start' (bool)"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("extensions.half-branching.enabled = true at user scope"),
        "{stderr}"
    );
    assert!(!stderr.contains(PAST_THE_GATE), "{stderr}");

    fixture.install(
        "mistyped-branching",
        "provides = [\"branching-model\"]",
        "[[options]]\nkey = \"landing-branch\"\ntype = \"bool\"\n\n[[options]]\n\
         key = \"publish-landing-branch-on-start\"\ntype = \"bool\"\n",
    );
    fixture.write_user("[extensions.mistyped-branching]\nenabled = true\n");
    let (ok, stderr) = fixture.launch(&mut log);
    assert!(!ok);
    assert!(
        stderr.contains("declares its contract option 'landing-branch' as bool instead of string"),
        "{stderr}"
    );

    // Control: the complete contract passes the gate.
    fixture.install(
        "full-branching",
        "provides = [\"branching-model\"]",
        BRANCHING_CONTRACT,
    );
    fixture.write_user("[extensions.full-branching]\nenabled = true\n");
    let (ok, stderr) = fixture.launch(&mut log);
    assert!(!ok);
    assert!(stderr.contains(PAST_THE_GATE), "{stderr}");
}

/// A built-in's declared default enablement is the lowest-precedence value of
/// its key: the user scope overrides it, the repository scope overrides that,
/// and `ah config <key> --explain` reports every layer with the winner. In the
/// server's session resolution (SQLite and PostgreSQL) an organization pin
/// wins over the built-in default and over the workspace and repository
/// layers that try to override it, and the explanation names the pinning
/// layer and the dropped overrides.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_practices_builtin_default_enablement_and_pins() {
    let mut log = TestLog::new("builtin-default-and-pins");
    let fixture = Fixture::new();
    fixture.builtin(
        "sdd-fixture",
        "categories = [\"practice\"]\ndefault_enabled = true",
        "",
    );
    const KEY: &str = "extensions.sdd-fixture.enabled";

    // The built-in default alone: enabled, from the built-in layer.
    let list = fixture.list(&mut log, Some("practice"));
    let sdd = entry(&list, "sdd-fixture");
    assert_eq!(sdd["enabled"], true, "{list}");
    assert!(
        sdd["source"]
            .as_str()
            .unwrap()
            .starts_with("built-in ah-lib://extensions/sdd-fixture")
    );
    assert!(
        sdd["origin"]
            .as_str()
            .unwrap()
            .contains("as the built-in default of ah-lib://extensions/sdd-fixture"),
        "{sdd}"
    );
    let (ok, explain, stderr) = fixture.ah(&mut log, &["config", KEY, "--explain"]);
    assert!(ok, "{stderr}");
    assert_eq!(field(&explain, "Winning scope"), "built-in", "{explain}");
    assert!(
        explain.contains("built-in Extension defaults: ah-lib://extensions/sdd-fixture (overlay)"),
        "the layer listing names the built-in:\n{explain}"
    );

    // The user scope overrides it.
    fixture.write_user("[extensions.sdd-fixture]\nenabled = false\n");
    let (_, explain, _) = fixture.ah(&mut log, &["config", KEY, "--explain"]);
    assert_eq!(field(&explain, "Winning scope"), "user", "{explain}");
    assert!(
        explain.contains("  built-in: true\n  user: false"),
        "{explain}"
    );
    assert_eq!(
        entry(&fixture.list(&mut log, None), "sdd-fixture")["enabled"],
        false
    );

    // The repository scope overrides the user scope.
    fixture.write_repo("[extensions.sdd-fixture]\nenabled = true\n");
    let (_, explain, _) = fixture.ah(&mut log, &["config", KEY, "--explain"]);
    assert_eq!(field(&explain, "Winning scope"), "repo", "{explain}");
    assert!(
        explain.contains("  built-in: true\n  user: false\n  repo: true"),
        "every layer is reported in order:\n{explain}"
    );
    assert_eq!(
        entry(&fixture.list(&mut log, None), "sdd-fixture")["enabled"],
        true
    );

    // A user pin binds the repository scope above it.
    fixture.write_user("enforced = [\"extensions.sdd-fixture.enabled\"]\n[extensions.sdd-fixture]\nenabled = false\n");
    let (_, explain, _) = fixture.ah(&mut log, &["config", KEY, "--explain"]);
    assert_eq!(field(&explain, "Winning scope"), "user", "{explain}");
    assert!(explain.contains("Pin state: PINNED by user"), "{explain}");
    assert!(
        explain.contains("repo requested true (dropped)"),
        "{explain}"
    );

    // The organization pin, in the server's session resolution over real
    // database layers: the built-in default, the workspace's and the
    // repository's enablement all lose to the org pin.
    let builtin_layer = ah_extensions::builtin::InstalledWithBuiltins::new(
        Vec::new(),
        &ah_lib_loader::AhLib::new(None, Some(fixture.overlay.clone())),
    )
    .default_enablement_layer()
    .expect("the built-in declares a default");
    let sqlite_path = fixture.home.join("server.sqlite");
    let sqlite = ah_local_db::Database::open_sqlite_path(&sqlite_path, &Default::default())
        .await
        .expect("open SQLite");
    org_pin_leg(&mut log, "sqlite", &sqlite, &builtin_layer).await;
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL: {url}"
    );
    let postgres = ah_local_db::Database::open_postgres(&url, &Default::default())
        .await
        .expect("open PostgreSQL")
        .with_tenant_transaction_context(std::sync::Arc::new(SuperuserOrgContext));
    org_pin_leg(&mut log, "postgres", &postgres, &builtin_layer).await;
}

/// The ephemeral cluster's superuser has no row-level security to establish an
/// org context for (see the module documentation).
#[derive(Debug)]
struct SuperuserOrgContext;

#[async_trait::async_trait]
impl ah_local_db::TenantTransactionContext for SuperuserOrgContext {
    async fn establish(
        &self,
        _tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        _org_id: &str,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }
}

/// The org pin leg of `e2e_practices_builtin_default_enablement_and_pins`,
/// over one database engine.
async fn org_pin_leg(
    log: &mut TestLog,
    backend: &str,
    db: &ah_local_db::Database,
    builtin_layer: &config_core::InjectedLayer,
) {
    use ah_local_db::{ConfigFragmentsStore, FragmentScope, NewConfigFragment};
    const KEY: &str = "extensions.sdd-fixture.enabled";
    let org = format!("ep1-{}", uuid::Uuid::new_v4().simple());
    let workspace = format!(
        "ws_{}",
        uuid::Uuid::new_v4().simple().to_string().to_uppercase()
    );
    let store = ConfigFragmentsStore::for_database(db);
    let write = |scope: FragmentScope, key: String, enabled: bool, pinned: bool| {
        let store = &store;
        let org = org.clone();
        async move {
            store
                .upsert_fragment(
                    &org,
                    &NewConfigFragment {
                        scope,
                        scope_key: key,
                        fragment_name: ah_extensions::fragment::FRAGMENT_NAME.to_string(),
                        document: serde_json::json!({ "extensions": { "sdd-fixture": { "enabled": enabled } } }),
                        enforced: if pinned { vec![KEY.to_string()] } else { Vec::new() },
                        updated_by: None,
                    },
                )
                .await
                .expect("write a fragment");
        }
    };
    write(FragmentScope::Workspace, workspace.clone(), true, false).await;
    write(FragmentScope::Repo, "42".to_string(), true, false).await;

    let scope = ah_local_db::SessionConfigScope {
        org_id: org.clone(),
        team_id: None,
        workspace_uid: Some(workspace.clone()),
        repo_key: Some("42".to_string()),
    };
    let resolve = || async {
        ah_rest_server::config::resolve_database_configuration_with(
            db,
            &ah_rest_server::config::DbLayerSelectors::for_session(&scope),
            vec![builtin_layer.clone()],
        )
        .await
        .expect("resolve the session's configuration")
    };

    // Unpinned: the repository layer wins over the built-in default.
    let resolved = resolve().await;
    assert_eq!(
        resolved.provenance.winner[KEY],
        config_core::Scope::DbRepo,
        "{backend}"
    );

    // The org pin wins over everything above it.
    write(FragmentScope::Org, String::new(), false, true).await;
    let resolved = resolve().await;
    log.record(format!(
        "{backend} provenance: {:#?}",
        resolved.provenance.changes.get(KEY)
    ));
    assert_eq!(
        resolved.json.pointer("/extensions/sdd-fixture/enabled"),
        Some(&Value::Bool(false)),
        "{backend}: the org pin wins"
    );
    assert_eq!(
        resolved.provenance.winner[KEY],
        config_core::Scope::DbOrg,
        "{backend}"
    );
    assert_eq!(
        resolved.provenance.pinned_by[KEY],
        config_core::Scope::DbOrg,
        "{backend}"
    );
    let history: Vec<config_core::Scope> =
        resolved.provenance.changes[KEY].iter().map(|(scope, _)| *scope).collect();
    assert_eq!(
        history,
        vec![config_core::Scope::BuiltIn, config_core::Scope::DbOrg],
        "{backend}: the built-in default and the pinning org value are the layers that held"
    );
    let dropped: Vec<config_core::Scope> =
        resolved.provenance.dropped[KEY].iter().map(|(scope, _)| *scope).collect();
    assert_eq!(
        dropped,
        vec![config_core::Scope::DbWorkspace, config_core::Scope::DbRepo],
        "{backend}: the workspace and repository overrides are dropped by the pin"
    );
    let origin = ah_extensions::enablement::describe_enablement_origin(
        "sdd-fixture",
        &resolved.provenance,
        &[],
        &[],
        &|scope| format!("{} scope", scope.policy_tag()),
    );
    assert_eq!(
        origin, "extensions.sdd-fixture.enabled = false at db-org scope, pinned by db-org scope",
        "{backend}"
    );
    assert!(
        !ah_extensions::fragment::enabled_flags(&resolved.json).contains("sdd-fixture"),
        "{backend}: not in the effective base set"
    );
}

/// A missing `depends_on` Extension and an effective conflicting Extension are
/// rejected at resolution with the origins of every key involved; a manifest
/// whose `[requires]` capability-facets table sits beside `depends_on` still
/// parses.
#[test]
fn e2e_practices_depends_on_and_conflicts() {
    let mut log = TestLog::new("depends-on-and-conflicts");
    let fixture = Fixture::new();
    fixture.install(
        "needs-helper",
        "depends_on = [\"helper\"]",
        "[requires]\nskills = true\n",
    );
    fixture.install("helper", "", "");
    fixture.install("rival", "conflicts = [\"needs-helper\"]", "");

    // The manifest with `[requires]` beside `depends_on` parses and installs.
    let (ok, info, stderr) =
        fixture.ah(&mut log, &["extensions", "--json", "info", "needs-helper"]);
    assert!(ok, "{stderr}");
    assert_eq!(
        serde_json::from_str::<Value>(&info).unwrap()["name"],
        "needs-helper"
    );

    // The dependency is not effective.
    fixture.write_user("[extensions.needs-helper]\nenabled = true\n");
    let (ok, stderr) = fixture.launch(&mut log);
    assert!(!ok);
    assert!(
        stderr.contains(
            "'needs-helper' depends on 'helper', which is not effective here ('needs-helper': \
             extensions.needs-helper.enabled = true at user scope ("
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("'helper': extensions.helper.enabled is not set at any scope"),
        "{stderr}"
    );
    // An explicit `false` is named as the dependency's origin.
    fixture.write_repo("[extensions.helper]\nenabled = false\n");
    let (_, stderr) = fixture.launch(&mut log);
    assert!(
        stderr.contains("'helper': extensions.helper.enabled = false at repo scope ("),
        "{stderr}"
    );
    assert!(!stderr.contains(PAST_THE_GATE), "{stderr}");

    // The dependency is effective, and a conflicting Extension is too.
    fixture.write_repo("[extensions.helper]\nenabled = true\n[extensions.rival]\nenabled = true\n");
    let (ok, stderr) = fixture.launch(&mut log);
    assert!(!ok);
    assert!(
        stderr.contains(
            "'rival' conflicts with 'needs-helper', and both are effective ('rival': \
             extensions.rival.enabled = true at repo scope ("
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("'needs-helper': extensions.needs-helper.enabled = true at user scope ("),
        "{stderr}"
    );
    assert!(
        !stderr.contains("depends on"),
        "the dependency is met:\n{stderr}"
    );

    // Control: without the rival the set resolves.
    fixture.write_repo("[extensions.helper]\nenabled = true\n");
    let (_, stderr) = fixture.launch(&mut log);
    assert!(stderr.contains(PAST_THE_GATE), "{stderr}");
}

/// A manifest declaring a `duration` option with default `30m` installs; one
/// with default `30x` is refused at install-time validation naming the option.
/// `ah extensions options <name> --set <key>=2h` is written and interpolates as
/// written; `--set <key>=soon` is refused, leaving the stored fragment and
/// every scope file unchanged.
#[test]
fn e2e_practices_duration_option_validated() {
    let mut log = TestLog::new("duration-option");
    let fixture = Fixture::new();
    let option = |default: &str| {
        format!(
            "[[options]]\nkey = \"promotion-check-interval\"\ntype = \"duration\"\n\
             default = \"{default}\"\n"
        )
    };
    let good = fixture.source("dur-ok", "", &option("30m"));
    let bad = fixture.source("dur-bad", "", &option("30x"));

    let good_path = good.to_string_lossy().to_string();
    let (ok, _, stderr) = fixture.ah(
        &mut log,
        &["extensions", "add", "dur-ok", "--from", &good_path, "--yes"],
    );
    assert!(ok, "a valid duration default installs: {stderr}");
    let bad_path = bad.to_string_lossy().to_string();
    let (ok, _, stderr) = fixture.ah(
        &mut log,
        &["extensions", "add", "dur-bad", "--from", &bad_path, "--yes"],
    );
    assert!(!ok, "a malformed duration default is refused");
    assert!(
        stderr.contains("option 'promotion-check-interval' default '30x' is not a duration"),
        "{stderr}"
    );
    assert!(
        !fixture.home.join("extensions/dur-bad").exists(),
        "nothing lands in the store"
    );

    // The default interpolates as written.
    let (ok, out, stderr) = fixture.ah(&mut log, &["extensions", "--json", "options", "dur-ok"]);
    assert!(ok, "{stderr}");
    let view: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        view["options"]["promotion-check-interval"]["type"],
        "duration"
    );
    assert_eq!(view["options"]["promotion-check-interval"]["value"], "30m");

    // A well-formed value is written.
    let (ok, _, stderr) = fixture.ah(
        &mut log,
        &[
            "extensions",
            "options",
            "dur-ok",
            "--set",
            "promotion-check-interval=2h",
        ],
    );
    assert!(ok, "{stderr}");
    let (_, out, _) = fixture.ah(&mut log, &["extensions", "--json", "options", "dur-ok"]);
    let view: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(view["options"]["promotion-check-interval"]["value"], "2h");
    assert_eq!(view["options"]["promotion-check-interval"]["source"], "org");

    // A malformed value is refused and changes nothing.
    let stored_before = stored_org_fragment(&fixture.home);
    assert_eq!(
        stored_before.0.pointer("/extensions/dur-ok/options/promotion-check-interval"),
        Some(&Value::String("2h".to_string())),
        "vacuity: the stored fragment holds the written value"
    );
    let files_before = [
        fixture.user_config(),
        fixture.repo_config(),
        fixture.repo_user_config(),
    ]
    .map(|p| read(&p));
    let (ok, _, stderr) = fixture.ah(
        &mut log,
        &[
            "extensions",
            "options",
            "dur-ok",
            "--set",
            "promotion-check-interval=soon",
        ],
    );
    assert!(!ok, "a malformed duration value is refused");
    assert!(
        stderr.contains(
            "option 'promotion-check-interval' is a duration but value 'soon' is not one"
        ),
        "{stderr}"
    );
    assert_eq!(
        stored_org_fragment(&fixture.home),
        stored_before,
        "the stored fragment is unchanged"
    );
    let files_after = [
        fixture.user_config(),
        fixture.repo_config(),
        fixture.repo_user_config(),
    ]
    .map(|p| read(&p));
    assert_eq!(files_after, files_before, "no scope file changed");
    let (_, out, _) = fixture.ah(&mut log, &["extensions", "--json", "options", "dur-ok"]);
    let view: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(view["options"]["promotion-check-interval"]["value"], "2h");
}

/// The org-scope `extensions` fragment `ah extensions options` stored in the
/// home's daemon database: its document and version.
///
/// `ah extensions options` writes the daemon database, the one every launch
/// reads its options from: `AH_DAEMON_DB_PATH`, else `$AH_HOME/daemon.sqlite`
/// (`ah_local_db::Database::default_daemon_path`). The fixture removes
/// `AH_DAEMON_DB_PATH` and sets `AH_HOME`, so it is `daemon.sqlite` in the
/// fixture's home (`tests/extensions_options.rs` pins that location).
fn stored_org_fragment(home: &Path) -> (Value, i64) {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let db = ah_local_db::Database::open_sqlite_path(
            &home.join("daemon.sqlite"),
            &Default::default(),
        )
        .await
        .expect("open the daemon database");
        let fragment = ah_local_db::ConfigFragmentsStore::for_database(&db)
            .get_fragment(
                ah_local_db::DEFAULT_TENANT_ID,
                ah_local_db::FragmentScope::Org,
                "",
                ah_extensions::fragment::FRAGMENT_NAME,
            )
            .await
            .expect("read the fragment")
            .expect("the fragment exists");
        (fragment.document, fragment.version)
    })
}

/// The real CLI enables and disables a practice per scope, turns off a
/// default-enabled built-in with an explicit `false`, restores inheritance
/// with `--clear`, and refuses a pinned key and a second exclusive-slot
/// provider, naming origins — each refusal leaving the scope file unchanged.
#[test]
fn e2e_practices_cli_enable_disable_scopes() {
    let mut log = TestLog::new("cli-enable-disable");
    let fixture = Fixture::new();
    install_branching_pair(&fixture);
    fixture.builtin(
        "sdd-fixture",
        "categories = [\"practice\"]\ndefault_enabled = true",
        "",
    );
    let enabled = |fixture: &Fixture, log: &mut TestLog, name: &str| -> bool {
        entry(&fixture.list(log, None), name)["enabled"].as_bool().unwrap()
    };

    // Per-scope enable, then a per-scope disable above it.
    let (ok, out, stderr) = fixture.ah(
        &mut log,
        &["extensions", "enable", "fb-practice", "--scope", "repo"],
    );
    assert!(ok, "{stderr}");
    assert!(
        out.contains("extensions.fb-practice.enabled = true at the repo scope"),
        "{out}"
    );
    assert!(read(&fixture.repo_config()).unwrap().contains("[extensions.fb-practice]"));
    assert!(enabled(&fixture, &mut log, "fb-practice"));
    let (ok, _, stderr) = fixture.ah(
        &mut log,
        &[
            "extensions",
            "disable",
            "fb-practice",
            "--scope",
            "repo-user",
        ],
    );
    assert!(ok, "{stderr}");
    assert!(
        !enabled(&fixture, &mut log, "fb-practice"),
        "repo-user beats repo"
    );
    let (ok, _, stderr) = fixture.ah(
        &mut log,
        &[
            "extensions",
            "disable",
            "fb-practice",
            "--scope",
            "repo-user",
            "--clear",
        ],
    );
    assert!(ok, "{stderr}");
    assert!(
        enabled(&fixture, &mut log, "fb-practice"),
        "cleared: the repo value is inherited"
    );
    assert!(
        !read(&fixture.repo_user_config()).unwrap_or_default().contains("fb-practice"),
        "the cleared key is gone"
    );

    // A default-enabled built-in is turned off only by an explicit `false`,
    // and `--clear` restores the built-in default.
    assert!(
        enabled(&fixture, &mut log, "sdd-fixture"),
        "enabled by default"
    );
    let (ok, _, stderr) = fixture.ah(
        &mut log,
        &["extensions", "disable", "sdd-fixture", "--scope", "user"],
    );
    assert!(ok, "{stderr}");
    let user = read(&fixture.user_config()).unwrap();
    assert!(
        user.contains("[extensions.sdd-fixture]") && user.contains("enabled = false"),
        "{user}"
    );
    assert!(!enabled(&fixture, &mut log, "sdd-fixture"));
    let (ok, out, stderr) = fixture.ah(
        &mut log,
        &[
            "extensions",
            "enable",
            "sdd-fixture",
            "--scope",
            "user",
            "--clear",
        ],
    );
    assert!(ok, "{stderr}");
    assert!(
        out.contains("as the built-in default of ah-lib://extensions/sdd-fixture"),
        "{out}"
    );
    assert!(!read(&fixture.user_config()).unwrap().contains("sdd-fixture"));
    assert!(
        enabled(&fixture, &mut log, "sdd-fixture"),
        "the built-in default again"
    );

    // A second provider of the exclusive slot is refused, naming both origins.
    let repo_before = read(&fixture.repo_config());
    let (ok, _, stderr) = fixture.ah(
        &mut log,
        &["extensions", "enable", "abw-practice", "--scope", "repo"],
    );
    assert!(!ok, "a second branching-model provider is refused");
    assert!(
        stderr.contains("exclusive slot 'branching-model' has 2 effective providers"),
        "{stderr}"
    );
    assert!(
        stderr.contains("'abw-practice' (extensions.abw-practice.enabled = true at repo scope (")
            && stderr
                .contains("'fb-practice' (extensions.fb-practice.enabled = true at repo scope ("),
        "{stderr}"
    );
    assert_eq!(
        read(&fixture.repo_config()),
        repo_before,
        "the refused write changes nothing"
    );

    // Switching providers: disable the current one, then enable the new one.
    let (ok, _, stderr) = fixture.ah(
        &mut log,
        &["extensions", "disable", "fb-practice", "--scope", "repo"],
    );
    assert!(ok, "{stderr}");
    let (ok, _, stderr) = fixture.ah(
        &mut log,
        &["extensions", "enable", "abw-practice", "--scope", "repo"],
    );
    assert!(ok, "{stderr}");

    // A key a more foundational scope pins is refused, naming the pinning scope.
    fixture.write_user(
        "enforced = [\"extensions.fb-practice.enabled\"]\n[extensions.fb-practice]\nenabled = false\n",
    );
    let repo_before = read(&fixture.repo_config());
    let (ok, _, stderr) = fixture.ah(
        &mut log,
        &[
            "extensions",
            "enable",
            "fb-practice",
            "--scope",
            "repo-user",
        ],
    );
    assert!(!ok, "a pinned key is refused");
    assert!(
        stderr.contains(
            "Cannot set 'extensions.fb-practice.enabled' in repo-user scope: it is enforced by \
             the user scope's pin on 'extensions.fb-practice.enabled', which a repo-user value \
             cannot override"
        ),
        "{stderr}"
    );
    assert_eq!(read(&fixture.repo_config()), repo_before);
    assert!(
        read(&fixture.repo_user_config())
            .unwrap_or_default()
            .find("fb-practice")
            .is_none()
    );

    // `enable` refuses an Extension that is not installed; disable needs none.
    let (ok, _, stderr) = fixture.ah(&mut log, &["extensions", "enable", "nowhere"]);
    assert!(!ok);
    assert!(
        stderr.contains("'nowhere' is not installed and is not a built-in"),
        "{stderr}"
    );
}

/// Plugin Framework X10 (`specs/Configuration.md` §"Admin-enforced values"):
/// `ah extensions enable|disable` refuse a key a pin below the target scope
/// covers through a TABLE — `[extensions]` or `[extensions.<NAME>]` — not only
/// a pin on the exact `extensions.<NAME>.enabled` key, with the refusal every
/// configuration writer reports, and so does `--clear` (`delete`). Each refusal
/// leaves the scope file unchanged; with the pin gone the same command writes.
/// Before, only an exact-key pin was refused, so these writes were made and
/// reported done although the merge discarded them.
#[test]
fn e2e_practices_enable_disable_refuse_a_table_pin_below_the_scope() {
    let mut log = TestLog::new("enable-disable-table-pin");
    let fixture = Fixture::new();
    install_branching_pair(&fixture);
    fixture.write_repo("[extensions.fb-practice]\nenabled = false\n");

    for pinned in ["extensions", "extensions.fb-practice"] {
        fixture.write_user(&format!("enforced = [\"{pinned}\"]\n"));
        let repo_before = read(&fixture.repo_config());
        for (args, verb) in [
            (
                vec!["extensions", "enable", "fb-practice", "--scope", "repo"],
                "set",
            ),
            (
                vec!["extensions", "disable", "fb-practice", "--scope", "repo"],
                "set",
            ),
            (
                vec![
                    "extensions",
                    "disable",
                    "fb-practice",
                    "--scope",
                    "repo",
                    "--clear",
                ],
                "delete",
            ),
        ] {
            let (ok, _, stderr) = fixture.ah(&mut log, &args);
            assert!(
                !ok,
                "{args:?} under the pin on {pinned} is refused: {stderr}"
            );
            assert!(
                stderr.contains(&format!(
                    "Cannot {verb} 'extensions.fb-practice.enabled' in repo scope: it is \
                     enforced by the user scope's pin on '{pinned}', which a repo value cannot \
                     override"
                )),
                "{args:?} under the pin on {pinned}: {stderr}"
            );
            assert_eq!(
                read(&fixture.repo_config()),
                repo_before,
                "{args:?}: the refused write changes nothing"
            );
        }
    }

    // Without the pin the same command writes.
    fixture.write_user("");
    let (ok, _, stderr) = fixture.ah(
        &mut log,
        &["extensions", "enable", "fb-practice", "--scope", "repo"],
    );
    assert!(ok, "{stderr}");
    assert!(
        read(&fixture.repo_config()).unwrap().contains("enabled = true"),
        "the unpinned write is made"
    );
}

/// A name the `[extensions]` section reserves for its own keys (`default`,
/// `trust`) — or one with a `.`, which no single key segment can hold — is
/// refused at install-time manifest validation, so no Extension's
/// `extensions.<name>.*` keys can collide with the section's; the
/// enablement commands refuse it too.
#[test]
fn e2e_practices_reserved_extension_names_refused() {
    let mut log = TestLog::new("reserved-names");
    let fixture = Fixture::new();
    for name in ["default", "trust"] {
        let source = fixture.source(name, "", "");
        let path = source.to_string_lossy().to_string();
        let (ok, _, stderr) = fixture.ah(
            &mut log,
            &["extensions", "add", name, "--from", &path, "--yes"],
        );
        assert!(!ok, "'{name}' is refused");
        assert!(
            stderr.contains(&format!("extension name '{name}' is reserved")),
            "{stderr}"
        );
        assert!(!fixture.home.join("extensions").join(name).exists());
        let (ok, _, stderr) = fixture.ah(&mut log, &["extensions", "disable", name]);
        assert!(!ok);
        assert!(
            stderr.contains("is a reserved [extensions] key"),
            "{stderr}"
        );
    }
    let dotted = fixture.source("dotted.name", "", "");
    let path = dotted.to_string_lossy().to_string();
    let (ok, _, stderr) = fixture.ah(
        &mut log,
        &["extensions", "add", "dotted.name", "--from", &path, "--yes"],
    );
    assert!(!ok);
    assert!(stderr.contains("contains '.'"), "{stderr}");

    // A built-in cannot take a reserved name either: it is reported, not listed.
    fixture.builtin("trust", "", "");
    let (ok, out, stderr) = fixture.ah(&mut log, &["extensions", "--json", "list"]);
    assert!(ok, "{stderr}");
    assert!(stderr.contains("ah-lib://extensions/trust"), "{stderr}");
    let list: Value = serde_json::from_str(&out).unwrap();
    assert!(
        list["extensions"].as_array().unwrap().iter().all(|e| e["name"] != "trust"),
        "{list}"
    );

    // And a store manifest may not declare a built-in's `default_enabled`.
    let source = fixture.source("self-enabling", "default_enabled = true", "");
    let path = source.to_string_lossy().to_string();
    let (ok, _, stderr) = fixture.ah(
        &mut log,
        &[
            "extensions",
            "add",
            "self-enabling",
            "--from",
            &path,
            "--yes",
        ],
    );
    assert!(!ok);
    assert!(stderr.contains("only a built-in Extension"), "{stderr}");
}

/// Regression (EP1 review): the global `--ah-lib-overlay` flag selects the
/// overlay built-in Extensions resolve through, exactly as the trusted
/// `ah-lib.overlay-path` key does — in `ah extensions list`, in `ah config
/// --explain` (the built-in default-enablement layer) and in a launch's own
/// configuration resolution (the final enablement step refuses the built-in's
/// unmet `depends_on`). Without the flag and without the key, the overlay's
/// built-in does not exist.
#[test]
fn e2e_practices_builtin_resolves_through_the_ah_lib_overlay_flag() {
    let mut log = TestLog::new("ah-lib-overlay-flag");
    let fixture = Fixture::new();
    // No `[ah-lib]` selection in any configuration file: only the flag names
    // the overlay.
    fs::write(fixture.user_config(), "").expect("clear the user config");
    fixture.builtin(
        "flag-practice",
        "categories = [\"practice\"]\ndefault_enabled = true\ndepends_on = [\"absent-helper\"]",
        "",
    );
    let overlay = fixture.overlay.to_string_lossy().to_string();
    const KEY: &str = "extensions.flag-practice.enabled";

    // Vacuity: without the flag the built-in is not found.
    let (ok, out, stderr) = fixture.ah(&mut log, &["extensions", "--json", "list"]);
    assert!(ok, "{stderr}");
    let list: Value = serde_json::from_str(&out).expect("list prints JSON");
    assert!(
        list["extensions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["name"] != "flag-practice"),
        "without the flag there is no such built-in: {list}"
    );

    // With the flag: listed from the overlay tier, enabled by its default.
    let (ok, out, stderr) = fixture.ah(
        &mut log,
        &["--ah-lib-overlay", &overlay, "extensions", "--json", "list"],
    );
    assert!(ok, "{stderr}");
    let list: Value = serde_json::from_str(&out).expect("list prints JSON");
    let practice = entry(&list, "flag-practice");
    assert_eq!(practice["enabled"], true, "{list}");
    assert!(
        practice["source"].as_str().unwrap().contains("(overlay)"),
        "{practice}"
    );

    // `--explain` reports the built-in layer the flag's overlay contributes.
    let (ok, explain, stderr) = fixture.ah(
        &mut log,
        &["--ah-lib-overlay", &overlay, "config", KEY, "--explain"],
    );
    assert!(ok, "{stderr}");
    assert_eq!(field(&explain, "Winning scope"), "built-in", "{explain}");

    // A launch resolves its own configuration and sees the built-in too.
    let repo = fixture.repo.to_string_lossy().to_string();
    let (ok, _, stderr) = fixture.ah(
        &mut log,
        &[
            "agent",
            "start",
            "--no-sandbox",
            "--ah-lib-overlay",
            &overlay,
            "--agent",
            "gemini",
            "--non-interactive",
            "--cwd",
            &repo,
        ],
    );
    assert!(!ok);
    assert!(
        stderr.contains("'flag-practice' depends on 'absent-helper'")
            && stderr.contains("as the built-in default of ah-lib://extensions/flag-practice"),
        "{stderr}"
    );
    assert!(!stderr.contains(PAST_THE_GATE), "{stderr}");
}
