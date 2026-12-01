// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extension-owned schedules and their reconciliation, part B1 of milestone
//! EP5 (`milestones/2026-10-06-Enabled-Practices.milestones.org`;
//! `specs/Enabled-Practices.md` § "Practice-owned server resources",
//! `specs/Extensions.md` § "`[[schedules]]`", `specs/Scheduled-Tasks.md`
//! § "Planned Changes: Extension-Owned Schedules").
//!
//! Each test runs a real `ah-rest-server` in process
//! ([`acp_client_runs_scenario::scheduler_harness`]: its production
//! dependencies, task executor, scheduled-task Runner and practice-owned
//! resource reconciler) over a SQLite file — or, for
//! `e2e_practices_schedule_two_servers_no_duplicates`, two servers over the
//! ephemeral PostgreSQL of `scripts/with-ephemeral-postgres.sh`
//! (`DATABASE_URL`, mandatory: its absence fails the test). A fixture practice
//! Extension (`fixture-practice`) is installed through the server's
//! `POST /api/v1/extensions`; it owns a workspace-scope schedule (`digest`) and a
//! repository-scope schedule (`check`, guarded by `when`), both every
//! `${options.interval}`. Its enablement and options are written the way an
//! administrator writes them: `PUT /api/v1/extensions/defaults` at the
//! workspace or repository scope, a committed `.agents/config.toml`, or a
//! database configuration fragment the server reads on its next
//! reconciliation (a pin, the admin disabled state, an edit made while the
//! server was down) — there is no REST surface for those.
//!
//! The workspace is enrolled over REST (`PUT /api/v1/workspaces/{id}/enrollment`)
//! and its checkout carries the identity in `.ah-workspace`; its repository is
//! a real Git repository under the workspace root, registered in the catalog
//! `repos` table the way `ah task` registers the repository it runs in
//! (`DatabaseManager::get_or_create_repo`; no REST endpoint registers one).
//!
//! # Mocks and stand-ins
//!
//! - **The clock.** The server's scheduled-task clock is the runtime's
//!   `StubClock` (it advances with real time and jumps when a test sets it),
//!   so a fire half an hour away happens in seconds. Nothing else reads it.
//! - **The agents.** A fired task runs `mock-agent` (the repository's scripted
//!   ACP agent) through a one-reply scenario; no LLM provider is reached.
//! - **Entitlement.** `e2e_practices_schedule_retired_on_uninstall_disable_state_and_update`
//!   lets an organization's paid-SKU entitlement lapse. The production source
//!   asks the platform billing service over HTTP, which a test cannot run, so
//!   the server's entitlement seam (`PracticeResources::set_entitlement_source`)
//!   gets an in-test source whose answer the test flips; the enablement
//!   resolver's clamp that consumes it is the production one.
//! - **A second part kind.** `e2e_practices_reconciler_owner_key_includes_part_kind`
//!   registers a test-only part kind (`probe`) through the same applier
//!   interface the persistent-agent part kind will use; that kind arrives with
//!   milestone EP11, so the test supplies one whose resources live in memory.
//!   The schedule kind beside it is the production one.
//! - **The PostgreSQL organization context.** A PostgreSQL database opens a
//!   tenant transaction only through an org-context provider, which a hosted
//!   server wires to its signed request context; a server outside the hosted
//!   plane has none (issue
//!   `2026-10-31-a-postgresql-deployment-outside-the-hosted-plane-cannot-serve-under-a-least-privilege-login`).
//!   The two servers of `e2e_practices_schedule_two_servers_no_duplicates`
//!   connect as the ephemeral cluster's superuser, for which there is no
//!   row-level security to establish a context for, so their database gets a
//!   provider that establishes nothing (as `enabled_practices_ep1.rs` does);
//!   every statement still runs against the real PostgreSQL schema.

#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_client_runs_scenario::scheduler_harness::*;
use acp_client_runs_scenario::test_daemon::ScopedTestDaemonEnvironment;
use ah_domain_types::practice_owner::{InstantiationScope, PracticeOwnerKey};
use ah_extensions::owned_parts::{
    DesiredResource, EffectiveExtension, PartDesire, PartError, PartKind, WhenExpr,
};
use ah_local_db::{
    ConfigFragmentsStore, FragmentScope, NewConfigFragment, RepoRecord, RepoStore, TenantContext,
};
use ah_rest_server::practice_resources::{ApplyContext, OwnedResource, PartApplier};
use ah_rest_server::state::AppState;
use ah_scheduled_tasks_runtime::Clock as _;
use chrono::Duration as ChronoDuration;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

/// The fixture practice's name.
const FIXTURE: &str = "fixture-practice";
/// A paid fixture practice (entitlement).
const PAID: &str = "paid-practice";

// ---------------------------------------------------------------------------
// The fixture
// ---------------------------------------------------------------------------

/// What a fixture Extension's manifest declares.
struct Manifest<'a> {
    name: &'a str,
    version: &'a str,
    /// Declare the `[[schedules]]` parts.
    schedules: bool,
    /// A paid SKU (`[pricing]`).
    sku: Option<&'a str>,
}

impl Manifest<'_> {
    /// The manifest text. The task templates run `mock-agent` through
    /// `scenario`; the workspace-scope one runs in `launch_dir`, the
    /// repository-scope one in the repository the scope names (filled in by
    /// materialization).
    fn render(&self, scenario: &Path, launch_dir: &Path) -> String {
        let agents = format!(
            "[{{ agent = {{ software = \"acp\", version = \"test\" }}, model = \"\", \
             acp_stdio_launch_command = {{ binary = \"mock-agent\", args = [\"--disable-follower\", \
             \"--scenario\", \"{}\"] }} }}]",
            scenario.display()
        );
        let common = format!(
            "repo = {{ mode = \"none\" }}\nruntime = {{ type = \"local\" }}\noutput = {{ format = \
             \"text\", flavor = \"native\" }}\nworking_copy_mode = \"in_place\"\nagents = {agents}\n"
        );
        let mut text = format!(
            "name = \"{name}\"\ntitle = \"Fixture practice {name}\"\nversion = \"{version}\"\n\
             description = \"A practice that owns schedules (EP5 fixture).\"\n\
             categories = [\"practice\"]\n\n\
             [[options]]\nkey = \"interval\"\ntype = \"duration\"\ndefault = \"30m\"\n\n\
             [[options]]\nkey = \"class\"\ntype = \"enum\"\nenum = [\"product\", \"specification\"]\ndefault = \"product\"\n\n\
             [[options]]\nkey = \"probe\"\ntype = \"enum\"\nenum = [\"on\", \"off\"]\ndefault = \"on\"\n",
            name = self.name,
            version = self.version,
        );
        if let Some(sku) = self.sku {
            text.push_str(&format!("\n[pricing]\nsku = \"{sku}\"\n"));
        }
        if self.schedules {
            text.push_str(&format!(
                "\n[[schedules]]\nid = \"digest\"\nscope = \"workspace\"\nevery = \"${{options.interval}}\"\n\
                 concurrency_policy = \"Forbid\"\n[schedules.task]\nprompt = \"digest every ${{options.interval}}\"\n\
                 workspace_path = \"{launch}\"\n{common}\n\
                 [[schedules]]\nid = \"check\"\nscope = \"repository\"\nwhen = \"${{options.class}} == 'product'\"\n\
                 every = \"${{options.interval}}\"\non_retire = \"finish\"\n[schedules.task]\n\
                 prompt = \"check every ${{options.interval}}\"\n{common}",
                launch = launch_dir.display(),
            ));
        }
        text
    }
}

/// An in-test paid-SKU entitlement source whose answer the test flips (see
/// the module docs).
#[derive(Default)]
struct FlippableEntitlement {
    entitled: AtomicBool,
}

impl ah_extensions::EntitlementSource for FlippableEntitlement {
    fn is_entitled(
        &self,
        _org: &str,
        _sku: &str,
    ) -> anyhow::Result<ah_extensions::entitlement::EntitlementDecision> {
        Ok(if self.entitled.load(Ordering::SeqCst) {
            ah_extensions::entitlement::EntitlementDecision::Entitled
        } else {
            ah_extensions::entitlement::EntitlementDecision::NotEntitled {
                reason: "the organization's entitlement lapsed".to_string(),
            }
        })
    }
}

/// A test's server, enrolled workspace and repository.
struct Practice {
    env: Environment,
    server: RunningServer,
    daemon: Option<ScopedTestDaemonEnvironment>,
    /// The workspace identity.
    workspace: String,
    /// The workspace root (holds `.ah-workspace`).
    workspace_root: PathBuf,
    /// The catalog id of the workspace's repository, once registered.
    repository: Option<i64>,
}

impl Practice {
    /// A server for test `name`, its workspace enrolled, the fixture
    /// practice installed. `prepare` adjusts the server's state first.
    async fn start(name: &str, prepare: Option<Prepare>) -> Self {
        // The reconciler's audit and debug lines go to the test's stderr
        // (before `Environment::new` installs its warn-only subscriber).
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(
                "warn,ah_audit=info,ah_rest_server::practice_resources=debug",
            ))
            .with_writer(std::io::stderr)
            .try_init();
        let env = Environment::new(name);
        let daemon =
            ScopedTestDaemonEnvironment::install(env.dir(), env.ah.clone()).expect("daemon scope");
        let server = start_server_with(
            &env,
            ServerOptions {
                prepare,
                ..ServerOptions::default()
            },
        )
        .await;
        let mut practice = Self {
            workspace_root: env.dir().join("workspace"),
            env,
            server,
            daemon: Some(daemon),
            workspace: String::new(),
            repository: None,
        };
        practice.enroll_workspace().await;
        practice
            .install(&Manifest {
                name: FIXTURE,
                version: "1.0.0",
                schedules: true,
                sku: None,
            })
            .await;
        practice
    }

    /// Stop the server's tasks (its HTTP service, Runner and reconciler);
    /// its database stays reachable through the returned handle, for edits
    /// made while it is down.
    async fn stop(&mut self) -> Arc<ah_local_db::Database> {
        for handle in self.server.abort_handles.drain(..) {
            handle.abort();
        }
        // Let the aborted tasks unwind before the database is edited.
        tokio::time::sleep(Duration::from_millis(500)).await;
        Arc::clone(&self.server.state.db)
    }

    /// Restart the server over the same database (stopping the first one).
    async fn restart(&mut self) {
        let server = std::mem::replace(
            &mut self.server,
            start_server_with(&self.env, ServerOptions::default()).await,
        );
        drop(server);
    }

    fn api(&self, path: &str) -> String {
        self.server.api(path)
    }

    async fn call(
        &mut self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> (StatusCode, Value) {
        let (status, answer) = send(method.clone(), &self.api(path), body).await;
        self.env.log.line(format!("{method} {path} {body:?} -> {status} {answer}"));
        (status, answer)
    }

    /// Create the workspace's identity, enroll it, and mark its checkout.
    async fn enroll_workspace(&mut self) {
        let uid = ah_core::workspace::WorkspaceUid::generate();
        std::fs::create_dir_all(&self.workspace_root).expect("workspace root");
        ah_core::workspace::write_workspace_config(
            &self.workspace_root,
            &ah_core::workspace::WorkspaceConfig {
                id: Some(uid.clone()),
                ..Default::default()
            },
        )
        .expect(".ah-workspace");
        self.workspace = uid.as_str().to_string();
        let path = format!("/workspaces/{}/enrollment", self.workspace);
        let (status, body) = self
            .call(
                Method::PUT,
                &path,
                Some(&json!({ "name": "practice-workspace", "source": { "kind": "db-only" } })),
            )
            .await;
        assert!(status.is_success(), "enrollment: {status} {body}");
    }

    /// A Git repository under the workspace root, registered in the catalog
    /// with `main` as its default branch, whose committed
    /// `.agents/config.toml` is `config` (none when `None`).
    async fn add_repository(&mut self, config: Option<&str>) -> PathBuf {
        let root = self.workspace_root.join("app");
        std::fs::create_dir_all(&root).expect("repository");
        git(&root, &["init", "--quiet", "--initial-branch=main"]);
        std::fs::write(root.join("README.md"), "app\n").expect("readme");
        if let Some(config) = config {
            std::fs::create_dir_all(root.join(".agents")).expect(".agents");
            std::fs::write(root.join(".agents/config.toml"), config).expect("config");
        }
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "init"]);
        let tenant = TenantContext::default();
        let id = RepoStore::for_database(self.server.state.db.as_ref(), &tenant)
            .insert(&RepoRecord {
                id: 0,
                vcs: "git".to_string(),
                root_path: Some(std::fs::canonicalize(&root).expect("root").display().to_string()),
                remote_url: None,
                default_branch: Some("main".to_string()),
                created_at: chrono::Utc::now().to_rfc3339(),
            })
            .await
            .expect("register the repository");
        self.repository = Some(id);
        root
    }

    /// Write fixture `manifest` and install it through `POST /api/v1/extensions`.
    async fn install(&mut self, manifest: &Manifest<'_>) {
        let text = manifest.render(&self.env.reply_scenario(), &self.env.launch_dir());
        self.install_text(manifest.name, manifest.version, &text).await;
    }

    /// Install the Extension `name` whose `extension.toml` is `text` through
    /// `POST /api/v1/extensions`.
    async fn install_text(&mut self, name: &str, version: &str, text: &str) {
        let dir = self.env.dir().join("sources").join(format!("{name}-{version}"));
        std::fs::create_dir_all(&dir).expect("extension source");
        std::fs::write(dir.join("extension.toml"), text).expect("extension.toml");
        let (status, body) = self
            .call(
                Method::POST,
                "/extensions",
                Some(&json!({ "name": name, "from": dir.display().to_string() })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "install {name}: {body}");
    }

    /// `PUT /api/v1/extensions/defaults` at `scope` (`workspace` or `repo`):
    /// enable `name` with `options`, or (`enable = false`) disable it.
    async fn set_enabled(
        &mut self,
        scope: &str,
        name: &str,
        enable: bool,
        options: &[(&str, &str)],
    ) {
        let mut body = json!({ "scope": scope });
        match scope {
            "workspace" => body["workspaceId"] = json!(self.workspace),
            "repo" => body["repoId"] = json!(self.repository.expect("a registered repository")),
            other => panic!("scope {other}"),
        }
        if enable {
            let options: BTreeMap<&str, &str> = options.iter().copied().collect();
            body["add"] = json!([{ "name": name, "options": options }]);
        } else {
            body["remove"] = json!([name]);
        }
        let (status, answer) = self.call(Method::PUT, "/extensions/defaults", Some(&body)).await;
        assert_eq!(status, StatusCode::OK, "extras defaults: {answer}");
    }

    /// Write a database configuration fragment directly — what an
    /// administrator's edit leaves, which the server notices only when it
    /// next reconciles (a reload, a sweep, a restart).
    async fn write_fragment(
        &mut self,
        scope: FragmentScope,
        key: &str,
        document: Value,
        enforced: &[&str],
    ) {
        self.env.log.line(format!(
            "fragment {scope:?}/{key}: {document} pins {enforced:?}"
        ));
        ConfigFragmentsStore::for_database(self.server.state.db.as_ref())
            .upsert_fragment(
                ORG,
                &NewConfigFragment {
                    scope,
                    scope_key: key.to_string(),
                    fragment_name: "extensions".to_string(),
                    document,
                    enforced: enforced.iter().map(|k| k.to_string()).collect(),
                    updated_by: None,
                },
            )
            .await
            .expect("write the fragment");
    }

    /// Every scheduled task `extension` owns, retired ones included.
    async fn owned(&mut self, extension: &str) -> Vec<Value> {
        let (status, body) = send(
            Method::GET,
            &self.api("/scheduled-tasks?include_retired=true"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["items"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|task| task["owner"]["extension"] == json!(extension))
            .collect()
    }

    /// The owned task of `extension`'s part `part_id`, once `pred` holds for
    /// it (waiting for reconciliation).
    async fn wait_owned(
        &mut self,
        extension: &str,
        part_id: &str,
        what: &str,
        pred: impl Fn(&Value) -> bool,
    ) -> Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let owned = self.owned(extension).await;
            if let Some(task) = owned
                .iter()
                .find(|task| task["owner"]["part_id"] == json!(part_id) && pred(task))
            {
                self.env.log.line(format!("{what}: {task:#}"));
                return task.clone();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}; owned: {owned:#?}"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn runs(&mut self, id: &str) -> Vec<Value> {
        Schedules {
            server: &self.server,
        }
        .runs(id)
        .await
    }

    /// Move the clock past `task`'s due time (its `next_fire_at`, or `at` for
    /// a task that has none) and prove the scheduler ran a whole pass after
    /// it: a manual every-minute control task fires in the same pass.
    async fn pass_the_next_fire(&mut self, at: chrono::DateTime<chrono::Utc>, label: &str) {
        let control = Schedules { server: &self.server }
            .create(&json!({
                "name": format!("control-{label}"),
                "schedule": every_minute(),
                "target": { "kind": "task", "task_payload_json": self.env.task_request("control", self.env.quick_agents()) },
            }))
            .await;
        let control_id = control["id"].as_str().expect("id").to_string();
        let control_fire = instant(&control["next_fire_at"], "control next_fire_at");
        let target = std::cmp::max(at, control_fire) + ChronoDuration::minutes(1);
        self.env.set_clock(target);
        Schedules {
            server: &self.server,
        }
        .wait_run(&control_id, 90, "the control task to fire", |run| {
            run["target_task_id"].is_string()
        })
        .await;
        Schedules {
            server: &self.server,
        }
        .delete(&control_id)
        .await;
    }

    fn finish(mut self) {
        drop(self.server);
        if let Some(mut daemon) = self.daemon.take() {
            daemon.cleanup().expect("daemon cleanup");
        }
    }
}

/// What `draw` renders into a 120×8 terminal buffer, as text.
fn render_tui(draw: impl FnOnce(ratatui::layout::Rect, &mut ratatui::buffer::Buffer)) -> String {
    let area = ratatui::layout::Rect::new(0, 0, 120, 8);
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    draw(area, &mut buffer);
    let mut text = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            text.push_str(buffer[(x, y)].symbol());
        }
        text.push('\n');
    }
    text
}

fn every_secs(task: &Value) -> u64 {
    task["schedule"]["trigger"]["every_secs"]
        .as_u64()
        .unwrap_or_else(|| panic!("not an interval trigger: {task:#}"))
}

fn is_retired(task: &Value) -> bool {
    task["retired_at"].is_string()
}

fn is_active(task: &Value) -> bool {
    task["retired_at"].is_null() && task["next_fire_at"].is_string()
}

fn workspace_doc(enabled: bool) -> Value {
    json!({ "extensions": { FIXTURE: { "enabled": enabled } } })
}

/// Assert that `id` has no run (`fired_before` runs at most) after the
/// scheduler passed its next fire.
async fn assert_no_new_run(practice: &mut Practice, id: &str, fired_before: usize, what: &str) {
    let runs = practice.runs(id).await;
    assert_eq!(
        runs.len(),
        fired_before,
        "{what}: a retired schedule fired: {runs:#?}"
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Enabling materialises the schedule; toggling off retires it and an
/// injected clock past the next fire creates no run.
#[test]
fn e2e_practices_schedule_retired_on_toggle_off() {
    runtime().block_on(async {
        let mut p = Practice::start("e2e_practices_schedule_retired_on_toggle_off", None).await;
        p.set_enabled("workspace", FIXTURE, true, &[]).await;
        let task = p.wait_owned(FIXTURE, "digest", "the materialized schedule", is_active).await;
        assert_eq!(task["owner"]["part_kind"], json!("schedule"));
        assert_eq!(task["owner"]["scope"]["kind"], json!("workspace"));
        assert_eq!(task["owner"]["scope"]["workspace_id"], json!(p.workspace));
        assert_eq!(task["workspace_uid"], json!(p.workspace));
        assert_eq!(every_secs(&task), 1800);
        assert_eq!(
            task["target"]["task_payload_json"]["workspace"]["id"],
            json!(p.workspace),
            "the task template runs in the scope's workspace"
        );
        let id = task["id"].as_str().unwrap().to_string();
        let next = instant(&task["next_fire_at"], "next_fire_at");

        p.set_enabled("workspace", FIXTURE, false, &[]).await;
        let retired = p.wait_owned(FIXTURE, "digest", "the retired schedule", is_retired).await;
        assert_eq!(retired["id"], json!(id), "retired, not deleted");
        assert!(retired["next_fire_at"].is_null(), "{retired:#}");
        // Hidden from the default list, readable by id.
        let (_, listed) = send(Method::GET, &p.api("/scheduled-tasks"), None).await;
        assert!(
            !listed["items"].as_array().unwrap().iter().any(|t| t["id"] == json!(id)),
            "a retired task is not listed by default: {listed:#}"
        );

        p.pass_the_next_fire(next, "toggle").await;
        assert_no_new_run(&mut p, &id, 0, "toggled off").await;
        p.finish();
    });
}

/// An org pin to false retires a repository-enabled practice's schedule.
#[test]
fn e2e_practices_schedule_retired_on_pin_false() {
    runtime().block_on(async {
        let sweep: Prepare = Box::new(|state: &mut AppState| {
            state.practice_resources.set_sweep_interval(Duration::from_secs(2));
        });
        let mut p =
            Practice::start("e2e_practices_schedule_retired_on_pin_false", Some(sweep)).await;
        p.add_repository(None).await;
        p.set_enabled("repo", FIXTURE, true, &[]).await;
        let task = p.wait_owned(FIXTURE, "check", "the repository-scope schedule", is_active).await;
        assert_eq!(task["owner"]["scope"]["kind"], json!("repository"));
        assert_eq!(task["repository_id"], json!(p.repository.unwrap()));
        // Only the repository is enabled: the workspace-scope part has no row.
        assert!(
            p.owned(FIXTURE).await.iter().all(|t| t["owner"]["part_id"] != json!("digest")),
            "the workspace-scope part materialized without a workspace enablement"
        );
        let id = task["id"].as_str().unwrap().to_string();
        let next = instant(&task["next_fire_at"], "next_fire_at");

        // The organization pins the practice off; the repository's own `true`
        // is still written below it.
        p.write_fragment(
            FragmentScope::Org,
            "",
            json!({ "extensions": { FIXTURE: { "enabled": false } } }),
            &[&format!("extensions.{FIXTURE}.enabled")],
        )
        .await;
        let retired = p.wait_owned(FIXTURE, "check", "the pinned-off schedule", is_retired).await;
        assert_eq!(retired["id"], json!(id));
        p.pass_the_next_fire(next, "pin").await;
        assert_no_new_run(&mut p, &id, 0, "pinned off").await;
        p.finish();
    });
}

/// A commit removing the enablement from `.agents/config.toml` retires the
/// schedule at the next sweep.
#[test]
fn e2e_practices_schedule_retired_on_repo_config_commit() {
    runtime().block_on(async {
        let sweep: Prepare = Box::new(|state: &mut AppState| {
            state.practice_resources.set_sweep_interval(Duration::from_secs(2));
        });
        let mut p = Practice::start(
            "e2e_practices_schedule_retired_on_repo_config_commit",
            Some(sweep),
        )
        .await;
        let enabled = format!("[extensions.{FIXTURE}]\nenabled = true\n");
        let root = p.add_repository(Some(&enabled)).await;
        let task = p
            .wait_owned(
                FIXTURE,
                "check",
                "the schedule the committed file enables",
                is_active,
            )
            .await;
        let id = task["id"].as_str().unwrap().to_string();
        assert_eq!(
            task["target"]["task_payload_json"]["workspace_path"],
            json!(std::fs::canonicalize(&root).unwrap().display().to_string()),
            "the repository-scope task runs in the repository"
        );

        // An uncommitted edit is not the repository's configuration.
        std::fs::write(root.join(".agents/config.toml"), "").expect("edit");
        tokio::time::sleep(Duration::from_secs(5)).await;
        let still = p
            .wait_owned(
                FIXTURE,
                "check",
                "the schedule after an uncommitted edit",
                |_| true,
            )
            .await;
        assert!(
            is_active(&still),
            "an uncommitted edit retired the schedule: {still:#}"
        );

        git(&root, &["commit", "--quiet", "-am", "drop the practice"]);
        let retired = p
            .wait_owned(
                FIXTURE,
                "check",
                "the schedule after the commit",
                is_retired,
            )
            .await;
        assert_eq!(retired["id"], json!(id));
        p.finish();
    });
}

/// Uninstall, the admin disabled state, lapsed entitlement, and an update
/// that drops the part each retire the schedule.
#[test]
fn e2e_practices_schedule_retired_on_uninstall_disable_state_and_update() {
    runtime().block_on(async {
        let entitlement = Arc::new(FlippableEntitlement::default());
        entitlement.entitled.store(true, Ordering::SeqCst);
        let source = Arc::clone(&entitlement);
        let prepare: Prepare = Box::new(move |state: &mut AppState| {
            state.practice_resources.set_sweep_interval(Duration::from_secs(2));
            state.practice_resources.set_entitlement_source(source);
        });
        let mut p = Practice::start(
            "e2e_practices_schedule_retired_on_uninstall_disable_state_and_update",
            Some(prepare),
        )
        .await;
        p.set_enabled("workspace", FIXTURE, true, &[]).await;
        let task = p.wait_owned(FIXTURE, "digest", "the schedule", is_active).await;
        let id = task["id"].as_str().unwrap().to_string();

        // 1. Uninstall (the server's `DELETE /api/v1/extensions/{name}?purge`).
        let (status, body) = p
            .call(
                Method::DELETE,
                &format!("/extensions/{FIXTURE}?purge=true"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        p.wait_owned(FIXTURE, "digest", "retired by uninstall", is_retired).await;
        // Reinstalled, it is revived for the next case.
        p.install(&Manifest {
            name: FIXTURE,
            version: "1.0.0",
            schedules: true,
            sku: None,
        })
        .await;
        p.wait_owned(FIXTURE, "digest", "revived by reinstall", is_active).await;

        // 2. The admin disabled state (`extensions.<name>.disabled`).
        p.write_fragment(
            FragmentScope::Org,
            "",
            json!({ "extensions": { FIXTURE: { "disabled": true, "remediation": "withdrawn" } } }),
            &[],
        )
        .await;
        p.wait_owned(
            FIXTURE,
            "digest",
            "retired by the disabled state",
            is_retired,
        )
        .await;
        p.write_fragment(FragmentScope::Org, "", json!({ "extensions": {} }), &[]).await;
        p.wait_owned(
            FIXTURE,
            "digest",
            "revived after the disabled state",
            is_active,
        )
        .await;

        // 3. An update that no longer declares the schedules.
        p.install(&Manifest {
            name: FIXTURE,
            version: "2.0.0",
            schedules: false,
            sku: None,
        })
        .await;
        let dropped = p.wait_owned(FIXTURE, "digest", "retired by the update", is_retired).await;
        assert_eq!(dropped["id"], json!(id), "every case retires the same row");

        // 4. Lapsed entitlement, on a paid practice.
        p.install(&Manifest {
            name: PAID,
            version: "1.0.0",
            schedules: true,
            sku: Some("practice-sku"),
        })
        .await;
        p.set_enabled("workspace", PAID, true, &[]).await;
        let paid = p.wait_owned(PAID, "digest", "the paid practice's schedule", is_active).await;
        entitlement.entitled.store(false, Ordering::SeqCst);
        let lapsed =
            p.wait_owned(PAID, "digest", "retired by lapsed entitlement", is_retired).await;
        assert_eq!(lapsed["id"], paid["id"]);
        p.finish();
    });
}

/// Changing the interval option updates the same row; no duplicate is
/// created.
#[test]
fn e2e_practices_schedule_option_change_updates_in_place() {
    runtime().block_on(async {
        let mut p = Practice::start(
            "e2e_practices_schedule_option_change_updates_in_place",
            None,
        )
        .await;
        p.set_enabled("workspace", FIXTURE, true, &[("interval", "30m")]).await;
        let first = p
            .wait_owned(FIXTURE, "digest", "30m", |t| {
                is_active(t) && every_secs(t) == 1800
            })
            .await;
        p.set_enabled("workspace", FIXTURE, true, &[("interval", "45m")]).await;
        let second = p.wait_owned(FIXTURE, "digest", "45m", |t| every_secs(t) == 2700).await;
        assert_eq!(
            second["id"], first["id"],
            "an option change updates the row in place"
        );
        assert_eq!(second["created_at"], first["created_at"]);
        assert_eq!(
            second["target"]["task_payload_json"]["prompt"],
            json!("digest every 45m"),
            "the target's interpolation follows the option"
        );
        let next = instant(&second["next_fire_at"], "next_fire_at");
        let now = p.env.clock.now();
        assert!(
            next > now && next <= now + ChronoDuration::minutes(45),
            "{next} vs {now}"
        );
        let digests: Vec<Value> = p
            .owned(FIXTURE)
            .await
            .into_iter()
            .filter(|t| t["owner"]["part_id"] == json!("digest"))
            .collect();
        assert_eq!(digests.len(), 1, "a duplicate was created: {digests:#?}");
        p.finish();
    });
}

/// A manual schedule with similar name and target survives every
/// reconciliation.
#[test]
fn e2e_practices_schedule_manual_untouched() {
    runtime().block_on(async {
        let sweep: Prepare = Box::new(|state: &mut AppState| {
            state.practice_resources.set_sweep_interval(Duration::from_secs(2));
        });
        let mut p = Practice::start("e2e_practices_schedule_manual_untouched", Some(sweep)).await;
        p.set_enabled("workspace", FIXTURE, true, &[]).await;
        let owned = p.wait_owned(FIXTURE, "digest", "the owned schedule", is_active).await;
        // A manual task with the owned one's target and a similar name.
        let manual = Schedules { server: &p.server }
            .create(&json!({
                "name": format!("{FIXTURE} digest"),
                "schedule": owned["schedule"],
                "target": owned["target"],
                "concurrency_policy": "Forbid",
            }))
            .await;
        let manual_id = manual["id"].as_str().unwrap().to_string();
        // A manual task may not take an owned task's reserved name.
        let (status, body) = send(
            Method::POST,
            &p.api("/scheduled-tasks"),
            Some(&json!({
                "name": owned["name"],
                "schedule": owned["schedule"],
                "target": owned["target"],
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"], json!("scheduled_task_name_reserved"));

        // Every kind of reconciliation: option change, disable, re-enable,
        // sweeps in between.
        p.set_enabled("workspace", FIXTURE, true, &[("interval", "1h")]).await;
        p.wait_owned(FIXTURE, "digest", "1h", |t| every_secs(t) == 3600).await;
        p.set_enabled("workspace", FIXTURE, false, &[]).await;
        p.wait_owned(FIXTURE, "digest", "retired", is_retired).await;
        p.set_enabled("workspace", FIXTURE, true, &[]).await;
        p.wait_owned(FIXTURE, "digest", "revived", is_active).await;
        tokio::time::sleep(Duration::from_secs(5)).await;

        let after = Schedules { server: &p.server }.get(&manual_id).await;
        for field in [
            "name",
            "status",
            "schedule",
            "target",
            "concurrency_policy",
            "next_fire_at",
            "updated_at",
            "owner",
            "retired_at",
        ] {
            assert_eq!(
                after[field], manual[field],
                "reconciliation changed the manual task's {field}"
            );
        }
        p.finish();
    });
}

/// A practice disabled while the server is down is retired by the startup
/// sweep before any fire.
#[test]
fn e2e_practices_schedule_startup_sweep_after_offline_disable() {
    runtime().block_on(async {
        let mut p = Practice::start(
            "e2e_practices_schedule_startup_sweep_after_offline_disable",
            None,
        )
        .await;
        p.set_enabled("workspace", FIXTURE, true, &[]).await;
        let task = p.wait_owned(FIXTURE, "digest", "the schedule", is_active).await;
        let id = task["id"].as_str().unwrap().to_string();
        let next = instant(&task["next_fire_at"], "next_fire_at");

        // Stop the server; disable the practice in its database meanwhile;
        // the clock passes the schedule's fire while it is down.
        let database = p.stop().await;
        ConfigFragmentsStore::for_database(database.as_ref())
            .upsert_fragment(
                ORG,
                &NewConfigFragment {
                    scope: FragmentScope::Workspace,
                    scope_key: p.workspace.clone(),
                    fragment_name: "extensions".to_string(),
                    document: workspace_doc(false),
                    enforced: Vec::new(),
                    updated_by: None,
                },
            )
            .await
            .expect("disable offline");
        drop(database);
        p.env.set_clock(next + ChronoDuration::minutes(5));
        p.restart().await;

        // The startup sweep ran before the Runner started.
        let after = Schedules { server: &p.server }.get(&id).await;
        assert!(
            is_retired(&after),
            "the startup sweep did not retire it: {after:#}"
        );
        p.pass_the_next_fire(next, "startup").await;
        assert_no_new_run(&mut p, &id, 0, "disabled offline").await;
        p.finish();
    });
}

/// A fire that races a disable creates no task, through the fire-time check,
/// with reconciliation deliberately delayed.
#[test]
fn e2e_practices_schedule_fire_races_disable() {
    runtime().block_on(async {
        // No sweep within the test: only the fire-time check can stop it.
        let delayed: Prepare = Box::new(|state: &mut AppState| {
            state.practice_resources.set_sweep_interval(Duration::from_secs(3600));
        });
        let mut p =
            Practice::start("e2e_practices_schedule_fire_races_disable", Some(delayed)).await;
        p.set_enabled("workspace", FIXTURE, true, &[]).await;
        let task = p.wait_owned(FIXTURE, "digest", "the schedule", is_active).await;
        let id = task["id"].as_str().unwrap().to_string();
        let next = instant(&task["next_fire_at"], "next_fire_at");
        let (_, tasks_before) = send(Method::GET, &p.api("/tasks"), None).await;

        // The disable lands in the database without a reconciliation.
        p.write_fragment(
            FragmentScope::Workspace,
            &p.workspace.clone(),
            workspace_doc(false),
            &[],
        )
        .await;
        p.env.set_clock(next);
        let run = Schedules { server: &p.server }
            .wait_run(&id, 90, "the raced fire", |run| {
                run["state"].is_string() && run["state"] != json!("Pending")
            })
            .await;
        assert_eq!(run["state"], json!("Skipped"), "{run:#}");
        assert_eq!(run["skipped_reason"], json!("OwnerNotEffective"), "{run:#}");
        assert!(
            run["target_task_id"].is_null(),
            "the raced fire created a task: {run:#}"
        );
        let still = Schedules { server: &p.server }.get(&id).await;
        assert!(
            still["retired_at"].is_null(),
            "reconciliation was not delayed: {still:#}"
        );
        let (_, tasks_after) = send(Method::GET, &p.api("/tasks"), None).await;
        assert_eq!(
            tasks_after["items"].as_array().map(Vec::len),
            tasks_before["items"].as_array().map(Vec::len),
            "a task was created: {tasks_after:#}"
        );
        p.finish();
    });
}

/// Re-enabling revives the same schedule id with its run history.
#[test]
fn e2e_practices_schedule_reenable_revives_identity() {
    runtime().block_on(async {
        let mut p = Practice::start("e2e_practices_schedule_reenable_revives_identity", None).await;
        p.set_enabled("workspace", FIXTURE, true, &[]).await;
        let task = p.wait_owned(FIXTURE, "digest", "the schedule", is_active).await;
        let id = task["id"].as_str().unwrap().to_string();
        p.env.set_clock(instant(&task["next_fire_at"], "next_fire_at"));
        let run = Schedules { server: &p.server }
            .wait_run(&id, 90, "the owned schedule to fire", |run| {
                run["target_task_id"].is_string()
            })
            .await;
        Schedules { server: &p.server }
            .wait_run(&id, 120, "the fired run to end", |r| {
                r["id"] == run["id"] && r["state"] == json!("Succeeded")
            })
            .await;

        p.set_enabled("workspace", FIXTURE, false, &[]).await;
        p.wait_owned(FIXTURE, "digest", "retired", is_retired).await;
        p.set_enabled("workspace", FIXTURE, true, &[]).await;
        let revived = p.wait_owned(FIXTURE, "digest", "revived", is_active).await;
        assert_eq!(revived["id"], json!(id), "re-enabling made a new schedule");
        assert_eq!(revived["created_at"], task["created_at"]);
        let runs = p.runs(&id).await;
        assert!(
            runs.iter().any(|r| r["id"] == run["id"]),
            "the revived schedule lost its run history: {runs:#?}"
        );
        assert_eq!(p.owned(FIXTURE).await.len(), 1);
        p.finish();
    });
}

/// The practice of `e2e_practices_schedule_on_retire_cancels_or_finishes`:
/// two workspace-scope schedules whose fired tasks run a slow agent (still
/// running when the test retires them), `finished` (`Replace`, `on_retire =
/// "finish"`) and `cancelled` (`on_retire = "cancel"`).
const RETIRING: &str = "retiring-practice";

fn retiring_manifest(env: &Environment) -> String {
    let part = |id: &str, extra: &str| {
        let agents = env.slow_agents(id);
        let script = agents[0]["acp_stdio_launch_command"]["binary"].as_str().expect("script");
        format!(
            "\n[[schedules]]\nid = \"{id}\"\nscope = \"workspace\"\nevery = \"30m\"\n{extra}\
             [schedules.task]\nprompt = \"{id}\"\nrepo = {{ mode = \"none\" }}\n\
             runtime = {{ type = \"local\" }}\noutput = {{ format = \"text\", flavor = \"native\" }}\n\
             workspace_path = \"{launch}\"\nworking_copy_mode = \"in_place\"\n\
             agents = [{{ agent = {{ software = \"acp\", version = \"test\" }}, model = \"\", \
             acp_stdio_launch_command = {{ binary = \"{script}\", args = [] }} }}]\n",
            launch = env.launch_dir().display(),
        )
    };
    format!(
        "name = \"{RETIRING}\"\ntitle = \"Retiring practice\"\nversion = \"1.0.0\"\n\
         description = \"Schedules whose runs outlive their retirement (EP5 fixture).\"\n\
         categories = [\"practice\"]\n{}{}",
        part(
            "finished",
            "concurrency_policy = \"Replace\"\non_retire = \"finish\"\n"
        ),
        part("cancelled", "on_retire = \"cancel\"\n"),
    )
}

/// `on_retire` decides the fate of a retired schedule's in-flight run, and
/// nothing the retirement window lets through changes that: with the
/// practice disabled but not yet reconciled, a `Replace` fire and a REST
/// trigger of the owned task are skipped (`OwnerNotEffective`) without
/// replacing the in-flight run; once reconciliation retires both schedules,
/// the `on_retire = "cancel"` run is cancelled and its agent stops, and the
/// `on_retire = "finish"` run keeps running.
#[test]
fn e2e_practices_schedule_on_retire_cancels_or_finishes() {
    runtime().block_on(async {
        // Only the requests the test makes reconcile.
        let delayed: Prepare = Box::new(|state: &mut AppState| {
            state.practice_resources.set_sweep_interval(Duration::from_secs(3600));
        });
        let mut p = Practice::start(
            "e2e_practices_schedule_on_retire_cancels_or_finishes",
            Some(delayed),
        )
        .await;
        let manifest = retiring_manifest(&p.env);
        p.install_text(RETIRING, "1.0.0", &manifest).await;
        p.set_enabled("workspace", RETIRING, true, &[]).await;
        let finished = p.wait_owned(RETIRING, "finished", "the finish schedule", is_active).await;
        let cancelled = p.wait_owned(RETIRING, "cancelled", "the cancel schedule", is_active).await;
        assert_eq!(finished["owner"]["on_retire"], json!("finish"));
        assert_eq!(cancelled["owner"]["on_retire"], json!("cancel"));
        let finished_id = finished["id"].as_str().unwrap().to_string();
        let cancelled_id = cancelled["id"].as_str().unwrap().to_string();

        // Both fire; their slow agents start.
        let first = std::cmp::max(
            instant(&finished["next_fire_at"], "next fire"),
            instant(&cancelled["next_fire_at"], "next fire"),
        );
        p.env.set_clock(first);
        let mut in_flight = BTreeMap::new();
        for (id, part) in [(&finished_id, "finished"), (&cancelled_id, "cancelled")] {
            let run = Schedules { server: &p.server }
                .wait_run(id, 90, "a fire before the retirement", |run| {
                    run["target_task_id"].is_string()
                })
                .await;
            assert_eq!(run["state"], json!("Running"), "{part}: {run:#}");
            wait_until(Duration::from_secs(90), "the slow agent to start", || {
                let started = !p.env.pids(part).is_empty();
                async move { started }
            })
            .await;
            in_flight.insert(part, run);
        }

        // The practice is disabled; nothing reconciles yet. The next
        // `Replace` fire is skipped by the fire-time check and replaces
        // nothing; so is a REST trigger.
        p.write_fragment(
            FragmentScope::Workspace,
            &p.workspace.clone(),
            json!({ "extensions": { RETIRING: { "enabled": false } } }),
            &[],
        )
        .await;
        let next = instant(
            &Schedules { server: &p.server }.get(&finished_id).await["next_fire_at"],
            "next fire",
        );
        p.env.set_clock(next);
        let raced = Schedules { server: &p.server }
            .wait_run(&finished_id, 90, "the raced Replace fire", |run| {
                run["id"] != in_flight["finished"]["id"] && run["state"] != json!("Pending")
            })
            .await;
        assert_eq!(raced["state"], json!("Skipped"), "{raced:#}");
        assert_eq!(
            raced["skipped_reason"],
            json!("OwnerNotEffective"),
            "{raced:#}"
        );
        let (status, triggered) =
            Schedules { server: &p.server }.post(&finished_id, "trigger", &json!({})).await;
        assert_eq!(status, StatusCode::OK, "{triggered:#}");
        assert_eq!(triggered["run"]["state"], json!("Skipped"), "{triggered:#}");
        assert_eq!(
            triggered["run"]["skipped_reason"],
            json!("OwnerNotEffective")
        );
        let survivor = Schedules { server: &p.server }
            .run(&finished_id, in_flight["finished"]["id"].as_str().unwrap())
            .await;
        assert_eq!(
            survivor["state"],
            json!("Running"),
            "a skipped fire replaced the in-flight run: {survivor:#}"
        );

        // Reconciliation retires both.
        p.set_enabled("workspace", RETIRING, false, &[]).await;
        p.wait_owned(
            RETIRING,
            "finished",
            "the finish schedule retired",
            is_retired,
        )
        .await;
        p.wait_owned(
            RETIRING,
            "cancelled",
            "the cancel schedule retired",
            is_retired,
        )
        .await;
        // `cancel`: the run is cancelled and its task's agent stops.
        let cancelled_run = Schedules { server: &p.server }
            .wait_run(&cancelled_id, 60, "the cancelled run", |run| {
                run["id"] == in_flight["cancelled"]["id"] && run["state"] == json!("Cancelled")
            })
            .await;
        p.env.log.line(format!("cancelled: {cancelled_run:#}"));
        let agents = p.env.pids("cancelled");
        wait_until(
            Duration::from_secs(60),
            "the cancelled run's agent to stop",
            || {
                let stopped = agents.iter().all(|pid| !process_running(*pid));
                async move { stopped }
            },
        )
        .await;
        // `finish`: the run and its agent keep going.
        tokio::time::sleep(Duration::from_secs(3)).await;
        let finishing = Schedules { server: &p.server }
            .run(&finished_id, in_flight["finished"]["id"].as_str().unwrap())
            .await;
        assert_eq!(finishing["state"], json!("Running"), "{finishing:#}");
        assert!(
            p.env.pids("finished").iter().all(|pid| process_running(*pid)),
            "the finish run's agent was stopped"
        );
        p.finish();
    });
}

/// Postgres-gated; two servers reconciling concurrently produce exactly one
/// owned row per key.
#[test]
fn e2e_practices_schedule_two_servers_no_duplicates() {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL: {url}"
    );
    let mut env = Environment::new("e2e_practices_schedule_two_servers_no_duplicates");
    runtime().block_on(async {
        let options = || ServerOptions {
            database_path: Some(url.clone()),
            prepare: Some(Box::new(|state: &mut AppState| {
                // See the module docs: the superuser has no row-level
                // security to establish an organization context for.
                state.db = Arc::new(
                    (*state.db).clone().with_tenant_transaction_context(Arc::new(SuperuserOrgContext)),
                );
            })),
            ..ServerOptions::default()
        };
        let first = start_server_with(&env, options()).await;
        let second = start_server_with(&env, options()).await;

        // The workspace (a fresh identity: the database is shared with other
        // tests) and its repository, enrolled through the first server.
        let uid = ah_core::workspace::WorkspaceUid::generate();
        let root = env.dir().join("pg-workspace");
        std::fs::create_dir_all(&root).expect("workspace root");
        ah_core::workspace::write_workspace_config(
            &root,
            &ah_core::workspace::WorkspaceConfig { id: Some(uid.clone()), ..Default::default() },
        )
        .expect(".ah-workspace");
        let (status, body) = send(
            Method::PUT,
            &first.api(&format!("/workspaces/{}/enrollment", uid.as_str())),
            Some(&json!({ "name": format!("pg-{}", uid.as_str()), "source": { "kind": "db-only" } })),
        )
        .await;
        assert!(status.is_success(), "{status} {body}");
        let repo_root = root.join("app");
        std::fs::create_dir_all(&repo_root).expect("repo");
        git(&repo_root, &["init", "--quiet", "--initial-branch=main"]);
        std::fs::write(repo_root.join("README.md"), "app\n").expect("readme");
        git(&repo_root, &["add", "."]);
        git(&repo_root, &["commit", "--quiet", "-m", "init"]);
        let tenant = TenantContext::default();
        let repository = RepoStore::for_database(first.state.db.as_ref(), &tenant)
            .insert(&RepoRecord {
                id: 0,
                vcs: "git".to_string(),
                root_path: Some(std::fs::canonicalize(&repo_root).unwrap().display().to_string()),
                remote_url: None,
                default_branch: Some("main".to_string()),
                created_at: chrono::Utc::now().to_rfc3339(),
            })
            .await
            .expect("register the repository");

        // The fixture, installed in the store both servers resolve.
        let manifest = Manifest { name: FIXTURE, version: "1.0.0", schedules: true, sku: None };
        let source = env.dir().join("sources").join("pg");
        std::fs::create_dir_all(&source).expect("source");
        std::fs::write(source.join("extension.toml"), manifest.render(&env.reply_scenario(), &env.launch_dir()))
            .expect("manifest");
        let (status, body) = send(
            Method::POST,
            &first.api("/extensions"),
            Some(&json!({ "name": FIXTURE, "from": source.display().to_string() })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        // Enable it for the workspace — written without a trigger, so both
        // servers' own reconciliations find it at the same time.
        ConfigFragmentsStore::for_database(first.state.db.as_ref())
            .upsert_fragment(
                ORG,
                &NewConfigFragment {
                    scope: FragmentScope::Workspace,
                    scope_key: uid.as_str().to_string(),
                    fragment_name: "extensions".to_string(),
                    document: workspace_doc(true),
                    enforced: Vec::new(),
                    updated_by: None,
                },
            )
            .await
            .expect("enable");
        for round in 0..8 {
            let (a, b) = tokio::join!(
                ah_rest_server::practice_resources::reconcile_org(&first.state, ORG),
                ah_rest_server::practice_resources::reconcile_org(&second.state, ORG),
            );
            let (a, b) = (a.expect("first server"), b.expect("second server"));
            env.log.line(format!("round {round}: {a:?} / {b:?}"));
            if round == 3 {
                // An option change in the middle: both update the same rows.
                ConfigFragmentsStore::for_database(first.state.db.as_ref())
                    .upsert_fragment(
                        ORG,
                        &NewConfigFragment {
                            scope: FragmentScope::Workspace,
                            scope_key: uid.as_str().to_string(),
                            fragment_name: "extensions".to_string(),
                            document: json!({ "extensions": { FIXTURE: { "enabled": true, "options": { "interval": "1h" } } } }),
                            enforced: Vec::new(),
                            updated_by: None,
                        },
                    )
                    .await
                    .expect("option change");
            }
        }
        let tasks = ah_local_db::ScheduledTasksStore::for_database(first.state.db.as_ref(), &tenant)
            .list_owned_tasks(ORG, "schedule")
            .await
            .expect("owned tasks");
        let mine: Vec<_> = tasks
            .into_iter()
            .filter(|t| t.owner.as_ref().is_some_and(|o| o.key.scope.workspace_id() == uid.as_str()))
            .collect();
        env.log.line(format!("owned rows: {mine:#?}"));
        let mut keys: Vec<PracticeOwnerKey> =
            mine.iter().map(|t| t.owner.as_ref().unwrap().key.clone()).collect();
        keys.sort();
        let expected = vec![
            PracticeOwnerKey {
                extension: FIXTURE.into(),
                part_kind: "schedule".into(),
                part_id: "check".into(),
                scope: InstantiationScope::Repository { workspace_id: uid.as_str().into(), repository_id: repository },
            },
            PracticeOwnerKey {
                extension: FIXTURE.into(),
                part_kind: "schedule".into(),
                part_id: "digest".into(),
                scope: InstantiationScope::Workspace { workspace_id: uid.as_str().into() },
            },
        ];
        assert_eq!(keys, expected, "exactly one owned row per key");
        assert!(
            mine.iter().all(|t| matches!(t.schedule.trigger, ah_domain_types::scheduled_task::ScheduleTrigger::Interval { every_secs: 3600, .. })),
            "both rows carry the changed option: {mine:#?}"
        );
        drop(first);
        drop(second);
    });
    env.log.line("done");
}

/// A fixture schedule with `every = "${options.interval}"` materializes as an
/// interval trigger with `every_secs = 1800` for `30m`; setting the option to
/// `2h` updates the same row to `every_secs = 7200`; `90s` fails
/// reconciliation for that part with a visible error naming the part and the
/// option.
#[test]
fn e2e_practices_schedule_every_from_duration_option() {
    runtime().block_on(async {
        let mut p =
            Practice::start("e2e_practices_schedule_every_from_duration_option", None).await;
        p.set_enabled("workspace", FIXTURE, true, &[("interval", "30m")]).await;
        let task = p.wait_owned(FIXTURE, "digest", "30m", is_active).await;
        assert_eq!(task["schedule"]["trigger"]["kind"], json!("interval"));
        assert_eq!(every_secs(&task), 1800);
        p.set_enabled("workspace", FIXTURE, true, &[("interval", "2h")]).await;
        let two_hours = p.wait_owned(FIXTURE, "digest", "2h", |t| every_secs(t) == 7200).await;
        assert_eq!(two_hours["id"], task["id"]);

        p.set_enabled("workspace", FIXTURE, true, &[("interval", "90s")]).await;
        let failed = p
            .wait_owned(FIXTURE, "digest", "the part's error", |t| {
                t["owner"]["error"].is_string()
            })
            .await;
        let error = failed["owner"]["error"].as_str().unwrap();
        assert!(
            error.contains("schedule 'digest'"),
            "the error names the part: {error}"
        );
        assert!(
            error.contains("option 'interval'"),
            "the error names the option: {error}"
        );
        assert!(error.contains("90s"), "{error}");
        assert_eq!(
            every_secs(&failed),
            7200,
            "a failing part keeps its last form"
        );
        assert_eq!(failed["id"], task["id"]);
        // `ah scheduled-task show` makes it visible too.
        let shown = p.env.run_ah(
            &p.workspace_root.clone(),
            &[
                "scheduled-task",
                "show",
                failed["id"].as_str().unwrap(),
                "--remote-server",
                &p.server.url.clone(),
            ],
        );
        assert!(shown.contains("option 'interval'"), "{shown}");

        // Back to a valid value: the error clears.
        p.set_enabled("workspace", FIXTURE, true, &[("interval", "1h")]).await;
        let healed = p.wait_owned(FIXTURE, "digest", "1h", |t| every_secs(t) == 3600).await;
        assert!(healed["owner"]["error"].is_null(), "{healed:#}");
        p.finish();
    });
}

/// Deleting the workspace from the server retires its workspace- and
/// repository-scope owned rows before their next fire; run history remains
/// readable and no task is created afterwards.
#[test]
fn e2e_practices_schedule_retired_on_workspace_deletion() {
    runtime().block_on(async {
        // No sweep: the workspace-deleted event alone must retire them.
        let delayed: Prepare = Box::new(|state: &mut AppState| {
            state.practice_resources.set_sweep_interval(Duration::from_secs(3600));
        });
        let mut p = Practice::start(
            "e2e_practices_schedule_retired_on_workspace_deletion",
            Some(delayed),
        )
        .await;
        p.add_repository(None).await;
        // The workspace layer enables it for the workspace and its repositories.
        p.set_enabled("workspace", FIXTURE, true, &[]).await;
        let digest =
            p.wait_owned(FIXTURE, "digest", "the workspace-scope schedule", is_active).await;
        let check =
            p.wait_owned(FIXTURE, "check", "the repository-scope schedule", is_active).await;
        let digest_id = digest["id"].as_str().unwrap().to_string();
        let check_id = check["id"].as_str().unwrap().to_string();

        // One fire of each, so there is history to keep.
        let first_fire = instant(&digest["next_fire_at"], "next fire");
        p.env.set_clock(first_fire);
        for id in [&digest_id, &check_id] {
            Schedules { server: &p.server }
                .wait_run(id, 90, "a fire before the deletion", |run| {
                    run["target_task_id"].is_string()
                })
                .await;
        }
        // Let both fired tasks finish before the deletion: a `DELETE` racing
        // their launch's writes on SQLite is refused `database is locked`
        // (issue 2026-11-09-a-workspace-delete-racing-another-sqlite-writer-answers-500-database-is-locked).
        for id in [&digest_id, &check_id] {
            Schedules { server: &p.server }
                .wait_run(id, 120, "the fired run to end", |run| {
                    run["state"] == json!("Succeeded") || run["state"] == json!("Failed")
                })
                .await;
        }
        let digest = Schedules { server: &p.server }.get(&digest_id).await;
        let next = instant(&digest["next_fire_at"], "next fire");

        let (status, body) = p
            .call(
                Method::DELETE,
                &format!("/workspaces/{}", p.workspace),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        p.wait_owned(
            FIXTURE,
            "digest",
            "the workspace-scope row retired",
            is_retired,
        )
        .await;
        p.wait_owned(
            FIXTURE,
            "check",
            "the repository-scope row retired",
            is_retired,
        )
        .await;
        let (_, tasks_before) = send(Method::GET, &p.api("/tasks"), None).await;

        p.pass_the_next_fire(next, "deletion").await;
        for id in [&digest_id, &check_id] {
            let runs = p.runs(id).await;
            assert_eq!(
                runs.len(),
                1,
                "history kept, nothing fired after the deletion: {runs:#?}"
            );
        }
        let (_, tasks_after) = send(Method::GET, &p.api("/tasks"), None).await;
        // Only the control task's fire (see `pass_the_next_fire`) was added.
        assert_eq!(
            tasks_after["items"].as_array().map(Vec::len),
            tasks_before["items"].as_array().map(|items| items.len() + 1),
            "{tasks_after:#}"
        );
        p.finish();
    });
}

/// Through REST, `ah scheduled-task` and the TUI view model, deleting an
/// owned schedule and editing its recurrence, target or scope are refused
/// with the owning Extension and controlling option named, and the row is
/// unchanged; pause and resume succeed; the same edits on a manual schedule
/// succeed.
#[test]
fn e2e_practices_schedule_owned_edit_refusals() {
    use ah_tui::scheduled_tasks::{
        RestScheduledTasksApi, ScheduledTaskAction, ScheduledTasksApi, dispatch_action,
        key_to_action,
    };
    runtime().block_on(async {
        let mut p = Practice::start("e2e_practices_schedule_owned_edit_refusals", None).await;
        p.set_enabled("workspace", FIXTURE, true, &[]).await;
        let owned = p.wait_owned(FIXTURE, "digest", "the owned schedule", is_active).await;
        let id = owned["id"].as_str().unwrap().to_string();
        let manual = Schedules { server: &p.server }
            .create(&json!({
                "name": "manual-digest",
                "schedule": owned["schedule"],
                "target": owned["target"],
            }))
            .await;
        let manual_id = manual["id"].as_str().unwrap().to_string();
        let other_workspace = ah_core::workspace::WorkspaceUid::generate().as_str().to_string();
        let edits = [
            ("recurrence", json!({ "schedule": { "trigger": { "kind": "interval", "every_secs": 60 }, "timezone": "UTC" } }), Some("interval")),
            ("target", json!({ "target": { "kind": "task", "task_payload_json": p.env.task_request("other", p.env.quick_agents()) } }), Some("interval")),
            ("scope", json!({ "workspace_uid": other_workspace }), None),
        ];

        // REST.
        for (field, body, option) in &edits {
            let (status, refusal) =
                p.call(Method::PATCH, &format!("/scheduled-tasks/{id}"), Some(body)).await;
            assert_eq!(status, StatusCode::CONFLICT, "{field}: {refusal}");
            assert_eq!(refusal["error"], json!("scheduled_task_managed"));
            assert_eq!(refusal["field"], json!(field));
            assert_eq!(refusal["extension"], json!(FIXTURE));
            let detail = refusal["detail"].as_str().unwrap();
            assert!(detail.contains(&format!("Extension '{FIXTURE}'")), "{detail}");
            if let Some(option) = option {
                assert_eq!(refusal["option"], json!(option), "{field}");
                assert!(detail.contains(&format!("extensions.{FIXTURE}.options.{option}")), "{detail}");
            }
        }
        let (status, refusal) = p.call(Method::DELETE, &format!("/scheduled-tasks/{id}"), None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refusal}");
        assert!(refusal["detail"].as_str().unwrap().contains(&format!("extensions.{FIXTURE}.enabled")));
        let unchanged = Schedules { server: &p.server }.get(&id).await;
        for field in ["name", "status", "schedule", "target", "concurrency_policy", "workspace_uid", "owner"] {
            assert_eq!(unchanged[field], owned[field], "a refused edit changed {field}");
        }

        // `ah scheduled-task`: delete is refused naming the Extension; show
        // says which practice manages it; pause and resume succeed.
        let url = p.server.url.clone();
        let cwd = p.workspace_root.clone();
        let (ok, _, text) = p.env.run_ah_output(&cwd, &["scheduled-task", "delete", &id, "--remote-server", &url]);
        assert!(!ok, "the CLI deleted an owned schedule: {text}");
        assert!(text.contains(&format!("Extension '{FIXTURE}'")), "{text}");
        assert!(text.contains(&format!("extensions.{FIXTURE}.enabled")), "{text}");
        let shown = p.env.run_ah(&cwd, &["scheduled-task", "show", &id, "--remote-server", &url]);
        assert!(shown.contains(&format!("\"managed_by\": \"practice Fixture practice {FIXTURE}\"")), "{shown}");
        let listed = p.env.run_ah(&cwd, &["scheduled-task", "list", "--remote-server", &url]);
        assert!(listed.contains("\"managed_by\""), "{listed}");
        p.env.run_ah(&cwd, &["scheduled-task", "pause", &id, "--remote-server", &url]);
        assert_eq!(Schedules { server: &p.server }.get(&id).await["status"], json!("Paused"));
        p.env.run_ah(&cwd, &["scheduled-task", "resume", &id, "--remote-server", &url]);
        assert_eq!(Schedules { server: &p.server }.get(&id).await["status"], json!("Enabled"));

        // The TUI's Scheduled Tasks view over its REST-backed API: the row
        // renders as managed, `d` on it relays the refusal into the view's
        // footer, `p` / `r` succeed.
        let api: Arc<dyn ScheduledTasksApi> = Arc::new(RestScheduledTasksApi::new(url.clone(), None));
        let rows = api.list().await.expect("the TUI list");
        let row = rows.iter().find(|r| r.id == id).expect("the owned row").clone();
        assert_eq!(row.managed_by.as_deref(), Some(format!("Fixture practice {FIXTURE}").as_str()));
        let screen = render_tui(|area, buffer| {
            ah_tui::scheduled_tasks::render_list(std::slice::from_ref(&row), 0, area, buffer)
        });
        assert!(screen.contains("managed by practice Fixture practice"), "{screen}");
        let delete = key_to_action('d', Some(&row));
        assert_eq!(delete, ScheduledTaskAction::Delete(id.clone()));
        let refusal = dispatch_action(&api, &delete).await.expect_err("the TUI deleted an owned schedule");
        assert!(refusal.contains(&format!("Extension '{FIXTURE}'")), "{refusal}");
        assert!(refusal.contains(&format!("extensions.{FIXTURE}.enabled")), "{refusal}");
        let footer = render_tui(|area, buffer| {
            ah_tui::scheduled_tasks::render_footer(Some(&refusal), area, buffer)
        });
        assert!(footer.contains("refused") && footer.contains(FIXTURE), "{footer}");
        assert!(dispatch_action(&api, &key_to_action('p', Some(&row))).await.expect("TUI pause"));
        assert_eq!(Schedules { server: &p.server }.get(&id).await["status"], json!("Paused"));
        assert!(dispatch_action(&api, &key_to_action('r', Some(&row))).await.expect("TUI resume"));
        let after = Schedules { server: &p.server }.get(&id).await;
        assert_eq!(after["status"], json!("Enabled"));
        for field in ["name", "schedule", "target", "concurrency_policy", "workspace_uid", "owner", "retired_at"] {
            assert_eq!(after[field], owned[field], "{field} changed");
        }

        // The same edits on the manual schedule succeed.
        for (field, body, _) in &edits {
            let (status, answer) =
                p.call(Method::PATCH, &format!("/scheduled-tasks/{manual_id}"), Some(body)).await;
            assert_eq!(status, StatusCode::OK, "manual {field}: {answer}");
        }
        let edited = Schedules { server: &p.server }.get(&manual_id).await;
        assert_eq!(edited["schedule"]["trigger"]["every_secs"], json!(60));
        assert_eq!(edited["workspace_uid"], json!(other_workspace));
        assert_eq!(edited["target"]["task_payload_json"]["prompt"], json!("other"));
        let manual_row = api.list().await.unwrap().into_iter().find(|r| r.id == manual_id).unwrap();
        assert!(manual_row.managed_by.is_none());
        dispatch_action(&api, &ScheduledTaskAction::Delete(manual_id.clone()))
            .await
            .expect("the TUI deletes a manual schedule");
        let (status, _) = p.call(Method::GET, &format!("/scheduled-tasks/{manual_id}"), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            Schedules { server: &p.server }.get(&manual_id).await["status"],
            json!("Disabled"),
            "the manual delete soft-deleted it"
        );
        let second_manual = Schedules { server: &p.server }
            .create(&json!({ "name": "manual-cli", "schedule": every_minute(), "target": manual["target"] }))
            .await;
        p.env.run_ah(
            &cwd,
            &["scheduled-task", "delete", second_manual["id"].as_str().unwrap(), "--remote-server", &url],
        );
        p.finish();
    });
}

/// The ephemeral PostgreSQL cluster's superuser has no row-level security
/// to establish an organization context for (see the module docs).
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

// ---------------------------------------------------------------------------
// A test-only second part kind
// ---------------------------------------------------------------------------

/// The test-only `probe` part kind: in every workspace where the fixture
/// practice is effective and its `probe` option is `on`, it wants one
/// resource with part id `digest` — the id of the fixture's schedule.
struct ProbeKind;

impl PartKind for ProbeKind {
    fn kind(&self) -> &str {
        "probe"
    }

    fn desire(
        &self,
        extension: &EffectiveExtension,
        scope: &InstantiationScope,
    ) -> Vec<PartDesire> {
        if extension.manifest.name != FIXTURE
            || !matches!(scope, InstantiationScope::Workspace { .. })
        {
            return Vec::new();
        }
        let when = WhenExpr::parse("${options.probe} == 'on'").expect("guard");
        let options = extension.options.clone().unwrap_or_default();
        match when.evaluate(&options) {
            Ok(true) => vec![PartDesire::Present {
                part_id: "digest".to_string(),
                spec: json!({}),
            }],
            Ok(false) => Vec::new(),
            Err(message) => vec![PartDesire::Failed {
                part_id: "digest".to_string(),
                error: PartError {
                    option: Some("probe".into()),
                    message,
                },
            }],
        }
    }
}

/// The `probe` kind's applier; its resources live in memory (see the module
/// docs).
#[derive(Default)]
struct ProbeApplier {
    rows: Mutex<BTreeMap<PracticeOwnerKey, OwnedResource>>,
}

#[async_trait::async_trait]
impl PartApplier for ProbeApplier {
    fn part_kind(&self) -> &dyn PartKind {
        &ProbeKind
    }

    async fn owned(&self, _: &AppState, _: &str) -> anyhow::Result<Vec<OwnedResource>> {
        Ok(self.rows.lock().unwrap().values().cloned().collect())
    }

    async fn apply(
        &self,
        _: &AppState,
        _: &str,
        desired: &DesiredResource,
        _: &ApplyContext,
    ) -> anyhow::Result<Result<(), PartError>> {
        let mut rows = self.rows.lock().unwrap();
        let next = rows.len();
        let row = rows.entry(desired.key.clone()).or_insert_with(|| OwnedResource {
            key: desired.key.clone(),
            id: format!("probe-{next}"),
            retired: false,
        });
        row.retired = false;
        Ok(Ok(()))
    }

    async fn record_failure(
        &self,
        _: &AppState,
        _: &str,
        _: &OwnedResource,
        _: &PartError,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    async fn retire(&self, _: &AppState, _: &str, owned: &OwnedResource) -> anyhow::Result<()> {
        if let Some(row) = self.rows.lock().unwrap().get_mut(&owned.key) {
            row.retired = true;
        }
        Ok(())
    }
}

/// A test-only second part kind, registered through the applier interface
/// EP11 uses, shares a part id with a schedule in one Extension and scope.
/// Reconciliation keeps two owned resources, and disabling the second part's
/// `when` guard retires only it.
#[test]
fn e2e_practices_reconciler_owner_key_includes_part_kind() {
    runtime().block_on(async {
        let probe = Arc::new(ProbeApplier::default());
        let registered = Arc::clone(&probe);
        let prepare: Prepare = Box::new(move |state: &mut AppState| {
            state.practice_resources.register(registered);
        });
        let mut p = Practice::start(
            "e2e_practices_reconciler_owner_key_includes_part_kind",
            Some(prepare),
        )
        .await;
        p.set_enabled("workspace", FIXTURE, true, &[("probe", "on")]).await;
        let schedule = p.wait_owned(FIXTURE, "digest", "the schedule", is_active).await;
        wait_until(Duration::from_secs(30), "the probe resource", || async {
            probe.rows.lock().unwrap().values().any(|r| !r.retired)
        })
        .await;
        let workspace = p.workspace.clone();
        let key = |kind: &str| PracticeOwnerKey {
            extension: FIXTURE.into(),
            part_kind: kind.into(),
            part_id: "digest".into(),
            scope: InstantiationScope::Workspace {
                workspace_id: workspace.clone(),
            },
        };
        assert!(probe.rows.lock().unwrap().contains_key(&key("probe")));
        let schedule_key: PracticeOwnerKey =
            serde_json::from_value(schedule["owner"].clone()).expect("owner key");
        assert_eq!(
            schedule_key,
            key("schedule"),
            "two owned resources share the part id, not the key"
        );

        // The probe's guard turns off: only the probe resource retires.
        p.set_enabled("workspace", FIXTURE, true, &[("probe", "off")]).await;
        wait_until(
            Duration::from_secs(30),
            "the probe resource to retire",
            || async { probe.rows.lock().unwrap().get(&key("probe")).is_some_and(|r| r.retired) },
        )
        .await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let after = Schedules { server: &p.server }.get(schedule["id"].as_str().unwrap()).await;
        assert!(
            is_active(&after),
            "the schedule sharing the part id was retired: {after:#}"
        );
        assert_eq!(after["id"], schedule["id"]);
        p.finish();
    });
}
