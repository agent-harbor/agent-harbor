// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The Electron automation host is driven through process groups and
// Unix-only helpers, like the rest of the `ah browser` e2e suite.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

//! Site packs' scheduled health checks (`specs/Extensions.md` § "Site
//! packs", SITE-AREQ5 and "Health checks (SP3)";
//! `specs/Browser-Automation/Browser-Command.md` § "Site packs' health
//! checks"), milestone SP3 of `milestones/2026-11-17-Site-Packs.milestones.org`.
//!
//! The real `ah` binary runs `ah browser real-sites` (as its installed
//! schedule's job runs it) through the real Electron automation host and its
//! Chromium, headless, against a loopback fixture site, `shop.localhost`,
//! whose pages switch between the states a health check meets:
//!
//! - `ok`: the catalog the pack's health-check script expects, and an item
//!   page it opens;
//! - `broken`: the catalog's markup changed (the script finds no items);
//! - `challenge`: the catalog page is a bot-check interstitial with a
//!   captcha widget; `challenge-later`: the item page is;
//! - `block`: the catalog answers `403` with an access-denied page;
//!   `block-later`: the item page does.
//!
//! The pack is installed two ways: from a workspace's own directory (the
//! `ah extensions add --from` path: unsigned, so a person approves each
//! version, and its owner is the workspace) and from a signed registry (the
//! Marketplace path: signed, its owner the publisher).
//!
//! - `installed_pack_health_check_scheduled_and_reported`
//! - `broken_workspace_pack_raises_repair_task`
//! - `broken_publisher_pack_raises_one_issue`
//! - `pack_health_check_classifies_challenge_and_block`
//! - `blocked_pack_site_is_not_retried_past_the_bound`
//!
//! # What is not real, and why
//!
//! - **The site** is a local fixture (`*.localhost`, which Chromium resolves
//!   to loopback itself): tests must not load real sites.
//! - **The supervisor**: the schedule is installed under `_AH_TEST_HOME`
//!   with no supervisor tool, so nothing reaches the real launchd or
//!   systemd; the test runs the installed job's own command line.
//! - **The registry** is a signed filesystem registry in the test's
//!   directory, the publisher a generated key.
//! - **The person's decision** is written to the approval request's row
//!   with the document change `POST /api/v1/approval-requests/{id}/decision`
//!   makes (as in `browser_site_packs.rs`).
//!
//! The Electron automation host must be built from this checkout
//! (`yarn workspace agent-harbor-gui run build:dev`); without it the tests
//! fail with that instruction rather than skip.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use ah_process_output::ReliableOutput;
use chrono::Utc;
use serde_json::{Value, json};
use tempfile::TempDir;

const EXTENSION: &str = "shop-tools";
const PACK: &str = "shop-tools/shop";
const PUBLISHER: &str = "fixture-publisher";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository root")
}

// ---------------------------------------------------------------------------
// The fixture site
// ---------------------------------------------------------------------------

/// `shop.localhost`: its pages follow `state` (module docs), and it records
/// every request's method and path.
struct Shop {
    port: u16,
    state: Arc<Mutex<String>>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Shop {
    fn start(state: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(state.to_string()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (s, r) = (state.clone(), requests.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (s, r) = (s.clone(), r.clone());
                thread::spawn(move || serve(stream, &s, &r));
            }
        });
        Self {
            port,
            state,
            requests,
        }
    }

    fn url(&self) -> String {
        format!("http://shop.localhost:{}", self.port)
    }

    fn set(&self, state: &str) {
        *self.state.lock().unwrap() = state.to_string();
    }

    /// The requests so far, as `METHOD /path`.
    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn count(&self, request: &str) -> usize {
        self.requests().iter().filter(|r| *r == request).count()
    }
}

const CHALLENGE_PAGE: &str = "<!doctype html><title>Just a moment...</title>\
    <h1>Checking your browser</h1>\
    <div class=\"cf-turnstile\" data-sitekey=\"x\" style=\"width:300px;height:65px\"></div>";

fn serve(stream: TcpStream, state: &Mutex<String>, requests: &Mutex<Vec<String>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    let mut content_length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0u8; content_length.min(1 << 20)];
    let _ = reader.read_exact(&mut body);
    if path != "/favicon.ico" {
        requests.lock().unwrap().push(format!("{method} {path}"));
    }
    let state = state.lock().unwrap().clone();
    let catalog = "<!doctype html><title>Example Shop</title><main><div class=\"catalog\">\
                   <div class=\"item\">Item one</div><div class=\"item\">Item two</div></div>\
                   <a class=\"next\" href=\"/item/1\">first item</a></main>";
    let item = "<!doctype html><title>Item one</title><div class=\"item-detail\">Item one</div>";
    let (status, page) = match (state.as_str(), path.as_str()) {
        ("broken", "/catalog") => (
            200,
            "<!doctype html><title>Example Shop</title><main><ul class=\"listing-grid\">\
             <li>Item one</li></ul></main>"
                .to_string(),
        ),
        ("challenge", "/catalog") | ("challenge-later", "/item/1") => {
            (200, CHALLENGE_PAGE.to_string())
        }
        ("block", "/catalog") | ("block-later", "/item/1") => (
            403,
            "<!doctype html><title>Access denied</title><h1>Access denied</h1>".to_string(),
        ),
        (_, "/catalog") => (200, catalog.to_string()),
        (_, "/item/1") => (200, item.to_string()),
        _ => (404, "<!doctype html><title>Not found</title>".to_string()),
    };
    let response = format!(
        "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\
         Cache-Control: no-store\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{page}",
        page.len()
    );
    let mut stream = stream;
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

// ---------------------------------------------------------------------------
// The pack
// ---------------------------------------------------------------------------

/// The pack's health-check script: the catalog must list items, and the
/// first item's page must show its detail. `accept_grid` is the repair a
/// workspace makes after the catalog's markup changed.
fn check_script(accept_grid: bool) -> String {
    let selector = if accept_grid {
        ".catalog .item, .listing-grid li"
    } else {
        ".catalog .item"
    };
    format!(
        r#"// The health check of the example shop's pack.
const items = await browser.evaluate("document.querySelectorAll('{selector}').length");
if (items < 1) throw new Error('the catalog lists no items');
const next = await browser.evaluate("(document.querySelector('a.next') || {{}}).href || null");
if (next) {{
  await browser.goto(next);
  const detail = await browser.evaluate("!!document.querySelector('.item-detail')");
  if (!detail) throw new Error('the item page shows no detail');
}}
return {{ items }};
"#
    )
}

/// Write the Extension declaring the pack into `dir`.
fn write_pack(dir: &Path, shop: &Shop, version: &str, script: &str) {
    fs::create_dir_all(dir.join("scripts")).expect("scripts");
    fs::create_dir_all(dir.join("fixtures")).expect("fixtures");
    fs::write(
        dir.join("extension.toml"),
        format!(
            r#"name = "{EXTENSION}"
version = "{version}"
description = "Site tools for the example shop."

[[site_packs]]
name = "shop"
class = "dealer-shop"
domains = ["shop.localhost"]
login = "none"
terms_posture = "allows-reading"
fixtures = ["fixtures/catalog.html"]
health_check = {{ script = "check", url = "{shop}/catalog" }}

[[site_packs.scripts]]
name = "check"
path = "scripts/check.js"
description = "The catalog lists items and an item page shows its detail."
"#,
            shop = shop.url()
        ),
    )
    .expect("extension.toml");
    fs::write(dir.join("scripts/check.js"), script).expect("script");
    fs::write(
        dir.join("fixtures/catalog.html"),
        "<!doctype html><div class=\"catalog\"><div class=\"item\">Item</div></div>",
    )
    .expect("fixture");
}

// ---------------------------------------------------------------------------
// The world
// ---------------------------------------------------------------------------

/// One test's isolated world: `AH_HOME` (the Extensions store, the daemon's
/// database, the suite file, the reports), profiles, the automation-session
/// registry, a home for the schedule's unit files, and a log capturing every
/// `ah` invocation in full.
struct World {
    tmp: TempDir,
    home: PathBuf,
    test_home: PathBuf,
    profiles_dir: PathBuf,
    runtime_dir: PathBuf,
    log_path: PathBuf,
    runtime: tokio::runtime::Runtime,
    runs: Mutex<usize>,
}

impl World {
    fn new(test_name: &str) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let home = tmp.path().join("ah-home");
        let test_home = tmp.path().join("user-home");
        let profiles_dir = tmp.path().join("profiles");
        let runtime_dir = tmp.path().join("runtime");
        for dir in [&home, &test_home, &profiles_dir, &runtime_dir] {
            fs::create_dir_all(dir).expect("dir");
        }
        // The in-process installs and store reads resolve the store from
        // `AH_HOME`; each nextest test is a process of its own.
        std::env::set_var("AH_HOME", &home);
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("browser-site-pack-health");
        fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{test_name}-{}.log", std::process::id()));
        fs::write(&log_path, format!("test={test_name}\n")).expect("create log");
        Self {
            tmp,
            home,
            test_home,
            profiles_dir,
            runtime_dir,
            log_path,
            runtime: tokio::runtime::Runtime::new().expect("runtime"),
            runs: Mutex::new(0),
        }
    }

    fn database_path(&self) -> PathBuf {
        self.home.join("daemon.sqlite")
    }

    fn store(&self) -> PathBuf {
        self.home.join("extensions")
    }

    /// The suite file: no sites of its own, no pauses, `retries` retries.
    fn write_suite(&self, retries: u32) {
        let text = format!(
            "[defaults]\nretries = {retries}\ntimeout_secs = 90\n\n\
             [pacing]\nmin_delay_ms = 0\nmax_delay_ms = 0\nretry_delay_ms = 0\nsettle_ms = 300\n"
        );
        fs::write(self.home.join("browser-real-sites.toml"), &text).expect("suite file");
        self.log(format!("suite:\n{text}"));
    }

    fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.current_dir(repo_root())
            .env("AH_HOME", &self.home)
            .env("AGENT_BROWSER_PROFILES_DIR", &self.profiles_dir)
            .env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("_AH_TEST_HOME", &self.test_home)
            .env("TMPDIR", self.tmp.path())
            .env_remove("AH_DAEMON_DB_PATH")
            .env_remove("AH_REAL_SITES_SCHEDULER_TOOL")
            .env_remove("CI")
            .env_remove("GITHUB_ACTIONS")
            .env_remove("AH_SESSION_TOKEN")
            .env_remove("AH_DAEMON_SESSION_URL")
            .env_remove("AH_USER_CONFIG_LOCATION")
            .env_remove("AH_TENANT_ID")
            .env_remove("AH_BROWSER_INSTANCE")
            .env_remove("AH_BROWSER_SCRIPT_BACKEND")
            .stdin(Stdio::null());
        cmd
    }

    /// Run `program args`, logging it in full.
    fn run(&self, label: &str, program: &Path, args: &[String]) -> Output {
        let output = self
            .command(program)
            .args(args)
            .reliable_output()
            .unwrap_or_else(|err| panic!("run {}: {err}", program.display()));
        let mut log = OpenOptions::new().append(true).open(&self.log_path).expect("log");
        writeln!(
            log,
            "\n== {label}: {} {} ==\nstatus={}\n-- stdout --",
            program.display(),
            args.join(" "),
            output.status
        )
        .unwrap();
        log.write_all(&output.stdout).unwrap();
        writeln!(log, "\n-- stderr --").unwrap();
        log.write_all(&output.stderr).unwrap();
        writeln!(log).unwrap();
        output
    }

    fn ah(&self, label: &str, args: &[&str]) -> Output {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        self.run(label, &assert_cmd::cargo::cargo_bin("ah"), &args)
    }

    /// One run of the suite into a fresh report directory; its
    /// `report.json`.
    fn run_suite(&self, label: &str) -> Value {
        let n = {
            let mut runs = self.runs.lock().unwrap();
            *runs += 1;
            *runs
        };
        let dir = self.tmp.path().join(format!("report-{n}"));
        let output = self.ah(
            label,
            &[
                "browser",
                "real-sites",
                "--output-dir",
                dir.to_str().unwrap(),
            ],
        );
        // 0: every check was judged; 3: one could not be (`unapproved`).
        if !matches!(output.status.code(), Some(0) | Some(3)) {
            self.fail(format!("{label}: the suite failed: {}", output.status));
        }
        self.read_report(&dir)
    }

    fn read_report(&self, dir: &Path) -> Value {
        let text = fs::read_to_string(dir.join("report.json"))
            .unwrap_or_else(|err| self.fail(format!("no report.json in {}: {err}", dir.display())));
        self.log(format!("report.json:\n{text}"));
        serde_json::from_str(&text).unwrap_or_else(|err| self.fail(format!("report.json: {err}")))
    }

    /// The report's check of the pack.
    fn pack_check(&self, report: &Value) -> Value {
        let packs = report["packs"].as_array().cloned().unwrap_or_default();
        self.check(
            packs.len() == 1,
            format!("one pack check in the report: {packs:?}"),
        );
        packs[0].clone()
    }

    fn fail(&self, message: impl std::fmt::Display) -> ! {
        panic!(
            "{message}\nlog={} ({} bytes)",
            self.log_path.display(),
            fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0)
        );
    }

    fn check(&self, ok: bool, message: impl std::fmt::Display) {
        if !ok {
            self.fail(message);
        }
    }

    fn log(&self, line: impl std::fmt::Display) {
        let mut log = OpenOptions::new().append(true).open(&self.log_path).expect("log");
        writeln!(log, "{line}").unwrap();
    }

    fn paths(&self) -> config_core::paths::Paths {
        config_core::paths::Paths {
            system: self.tmp.path().join("cfg/system.toml"),
            user: self.tmp.path().join("cfg/user.toml"),
            repo: None,
            repo_user: None,
            cli_config: None,
        }
    }

    fn remove_installed(&self) {
        let installed = self.store().join(EXTENSION);
        if installed.exists() {
            fs::remove_dir_all(&installed).expect("remove the previous install");
        }
    }

    /// Install the workspace's pack from `src` (`ah extensions add --from`):
    /// unsigned, its source recorded.
    fn install_from_workspace(&self, src: &Path) {
        self.remove_installed();
        ah_extensions::manage::add_extra(
            &self.paths(),
            EXTENSION,
            Some(src),
            ah_extensions::manage::ExtensionsScope::User,
            &ah_extensions::manage::TrustPolicy {
                unsigned: ah_extensions::manage::UnsignedDisposition::Allow,
                require_signature: false,
            },
        )
        .unwrap_or_else(|error| self.fail(format!("installing the pack: {error:#}")));
    }

    /// Publish the pack at `src` to a signed registry as [`PUBLISHER`] and
    /// install it from there (the Marketplace path): a signed pack.
    fn install_from_registry(&self, src: &Path) {
        self.remove_installed();
        let registry = self.tmp.path().join("registry");
        let extension = ah_extensions::load_extension(src)
            .unwrap_or_else(|error| self.fail(format!("loading the pack: {error:#}")));
        // A registry version is immutable: a reinstall of the same version
        // installs the artifact already published.
        let published = registry.join(EXTENSION).join(&extension.manifest.version).is_dir();
        if !published {
            ah_extensions::Registry::new(&registry)
                .publish(
                    &extension,
                    src,
                    &ah_extensions::PublisherIdentity::from_seed(PUBLISHER, [7; 32]),
                )
                .unwrap_or_else(|error| self.fail(format!("publishing the pack: {error:#}")));
        }
        ah_extensions::manage::install_extra(
            &self.paths(),
            EXTENSION,
            None,
            ah_extensions::manage::ExtensionsScope::User,
            Some(&registry),
            &ah_extensions::manage::TrustPolicy {
                unsigned: ah_extensions::manage::UnsignedDisposition::Refuse,
                require_signature: true,
            },
        )
        .unwrap_or_else(|error| self.fail(format!("installing the pack: {error:#}")));
    }

    fn tenant() -> ah_local_db::TenantContext {
        ah_local_db::TenantContext::new(
            ah_local_db::TenantId::new(ah_local_db::DEFAULT_TENANT_ID).expect("tenant"),
        )
    }

    fn database(&self) -> ah_local_db::Database {
        self.runtime.block_on(async {
            ah_local_db::Database::open_sqlite_path(
                &self.database_path(),
                &ah_local_db::PoolConfig::default(),
            )
            .await
            .expect("open the daemon database")
        })
    }

    /// The `site_pack` approval requests: id, status, the pack hash.
    fn site_pack_requests(&self) -> Vec<(String, ah_local_db::LoginStatus, String)> {
        let database = self.database();
        self.runtime.block_on(async {
            let tenant = Self::tenant();
            ah_local_db::LoginRequestStore::new(&database, &tenant)
                .list(&ah_local_db::LoginRequestFilter {
                    kind: Some(ah_local_db::RequestKind::Approval),
                    ..Default::default()
                })
                .await
                .expect("approval requests")
                .into_iter()
                .filter_map(|row| {
                    let document = row.approval.clone()?;
                    (document["step"]["kind"] == "site_pack").then(|| {
                        let text = document.to_string();
                        (row.id.0.to_string(), row.status, text)
                    })
                })
                .collect()
        })
    }

    /// A person approves request `id` (module docs).
    fn person_approves(&self, id: &str) {
        let database = self.database();
        self.runtime.block_on(async {
            let tenant = Self::tenant();
            let store = ah_local_db::LoginRequestStore::new(&database, &tenant);
            let now = Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
            store
                .update_approval(
                    ah_local_db::LoginRequestId(id.parse().expect("id")),
                    |_, document| {
                        document["decision"] =
                            serde_json::to_value(ah_rest_api_contract::ApprovalDecisionRecord {
                                outcome: ah_rest_api_contract::ApprovalOutcome::Approved,
                                decided_by: "fixture-person".to_string(),
                                decided_at: now.clone(),
                                approved_text: None,
                                edited: false,
                                reason: None,
                                kind: Some(ah_rest_api_contract::DecisionKind::Person),
                                subject: None,
                                policy: None,
                            })
                            .expect("decision");
                        if let Some(audit) = document["audit"].as_array_mut() {
                            audit.push(json!({
                                "at": now,
                                "event": "approved",
                                "actor": "fixture-person",
                                "actorKind": "person",
                                "grant": "org.change",
                            }));
                        }
                        Ok(Some(ah_local_db::LoginStatus::Completed))
                    },
                )
                .await
                .expect("record the person's approval");
        });
    }

    /// The task drafts in the daemon's database.
    fn drafts(&self) -> Vec<ah_local_db::DraftRecord> {
        let database = self.database();
        self.runtime.block_on(async {
            let tenant = Self::tenant();
            ah_local_db::DraftStore::for_database(&database, &tenant)
                .list()
                .await
                .expect("drafts")
        })
    }

    /// The publisher's issue files.
    fn issues(&self) -> Vec<Value> {
        let dir = self.store().join("site-pack-issues").join(PUBLISHER);
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        entries
            .map(|entry| {
                let path = entry.expect("entry").path();
                serde_json::from_str(&fs::read_to_string(&path).expect("issue")).expect("json")
            })
            .collect()
    }

    fn audit_events(&self, event: &str) -> Vec<Value> {
        fs::read_to_string(self.store().join("site-pack-audit.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("audit line"))
            .filter(|record| record["event"] == event)
            .collect()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = self
            .command(&assert_cmd::cargo::cargo_bin("ah"))
            .args(["browser", "instance", "kill", "--all"])
            .reliable_output();
    }
}

/// Fail (never skip) when the Electron automation host is not built.
fn require_automation_host(world: &World) {
    let previous = std::env::current_dir().ok();
    let _ = std::env::set_current_dir(repo_root());
    let found = ah_core::nodejs_interpreter::find_electron_for_automation();
    if let Some(previous) = previous {
        let _ = std::env::set_current_dir(previous);
    }
    if let Err(err) = found {
        world.fail(format!(
            "the Electron automation host is unavailable ({err}); a site pack's health check \
             runs in it. Build it with `yarn workspace agent-harbor-gui run build:dev`"
        ));
    }
}

/// The program and arguments of the installed schedule's job, read from its
/// unit file (a launchd plist on macOS, a systemd service on Linux).
fn scheduled_job(world: &World) -> (PathBuf, Vec<String>) {
    let plist = world
        .test_home
        .join("Library/LaunchAgents/com.agent-harbor.browser-real-sites.plist");
    if let Ok(text) = fs::read_to_string(&plist) {
        world.log(format!("plist:\n{text}"));
        let array = text
            .split("<key>ProgramArguments</key>")
            .nth(1)
            .and_then(|rest| rest.split("</array>").next())
            .unwrap_or_else(|| world.fail("the plist has no ProgramArguments"));
        let mut argv: Vec<String> = array
            .split("<string>")
            .skip(1)
            .filter_map(|part| part.split("</string>").next())
            .map(|s| s.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">"))
            .collect();
        let program = PathBuf::from(argv.remove(0));
        return (program, argv);
    }
    let service = world
        .test_home
        .join(".config/systemd/user/agent-harbor-browser-real-sites.service");
    let text = fs::read_to_string(&service)
        .unwrap_or_else(|err| world.fail(format!("no unit file of the schedule: {err}")));
    world.log(format!("service:\n{text}"));
    let exec = text
        .lines()
        .find_map(|line| line.strip_prefix("ExecStart="))
        .unwrap_or_else(|| world.fail("the service has no ExecStart"));
    let mut argv: Vec<String> =
        exec.split_whitespace().map(|word| word.trim_matches('"').to_string()).collect();
    let program = PathBuf::from(argv.remove(0));
    (program, argv)
}

/// The newest report directory the scheduled job wrote under `AH_HOME`.
fn newest_scheduled_report(world: &World) -> PathBuf {
    let reports = world.home.join("browser-real-sites/reports");
    let mut dirs: Vec<PathBuf> = fs::read_dir(&reports)
        .unwrap_or_else(|err| world.fail(format!("no reports in {}: {err}", reports.display())))
        .map(|entry| entry.expect("entry").path())
        .collect();
    dirs.sort();
    dirs.pop().unwrap_or_else(|| world.fail("the scheduled run wrote no report"))
}

fn schedule_status(world: &World) -> Value {
    let output = world.ah(
        "schedule status",
        &["browser", "real-sites", "schedule", "status", "--json"],
    );
    world.check(
        output.status.success(),
        format!("schedule status: {}", output.status),
    );
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| world.fail(format!("schedule status JSON: {err}")))
}

fn attempts(check: &Value) -> usize {
    check["attempts"].as_array().map(Vec::len).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

/// Installing a pack with a fixture health check schedules it: the
/// installed schedule's next run covers it, without the schedule being
/// touched. The scheduled job's own command line records `pass`; after the
/// fixture site changes, its next run reports the pack `broken`.
#[test]
fn installed_pack_health_check_scheduled_and_reported() {
    let world = World::new("installed_pack_health_check_scheduled_and_reported");
    require_automation_host(&world);
    let shop = Shop::start("ok");
    world.write_suite(0);

    // Before any schedule is installed, an installed pack's check is listed
    // as not scheduled.
    let src = world.tmp.path().join("publisher-src");
    write_pack(&src, &shop, "1.0.0", &check_script(false));
    world.install_from_registry(&src);
    let unscheduled = schedule_status(&world);
    world.check(
        unscheduled["installed"] == false
            && unscheduled["pack_checks"] == json!([PACK])
            && unscheduled["pack_checks_scheduled"] == false,
        format!("without a schedule the pack's check is not scheduled: {unscheduled}"),
    );
    world.remove_installed();

    // The operator's schedule, installed before the pack is.
    let installed = world.ah(
        "schedule install",
        &[
            "browser",
            "real-sites",
            "schedule",
            "install",
            "--every",
            "1d",
        ],
    );
    world.check(
        installed.status.success(),
        format!("schedule install: {}", installed.status),
    );
    let before = schedule_status(&world);
    world.check(
        before["installed"] == true
            && before["pack_checks"] == json!([])
            && before["pack_checks_scheduled"] == true,
        format!("no pack is scheduled before one is installed: {before}"),
    );
    let unit_before = scheduled_job(&world);

    // Installing the pack schedules its health check.
    world.install_from_registry(&src);
    let after = schedule_status(&world);
    world.check(
        after["pack_checks"] == json!([PACK]),
        format!("the installed pack's check is in the scheduled run: {after}"),
    );
    let (program, args) = scheduled_job(&world);
    world.check(
        (program.clone(), args.clone()) == unit_before,
        "installing the pack does not touch the schedule's unit",
    );
    world.check(
        args == ["browser", "real-sites"],
        format!("the scheduled job runs the suite: {args:?}"),
    );

    // The scheduled run: pass.
    let output = world.run("scheduled run 1", &program, &args);
    world.check(
        output.status.success(),
        format!("scheduled run 1: {}", output.status),
    );
    let report = world.read_report(&newest_scheduled_report(&world));
    let first = world.pack_check(&report);
    world.check(
        first["pack"] == PACK
            && first["outcome"] == "pass"
            && first["source"] == "marketplace"
            && first["owner"]["kind"] == "publisher"
            && attempts(&first) == 1
            && first["raised"].is_null(),
        format!("the first scheduled run records pass: {first}"),
    );
    world.check(
        shop.count("GET /catalog") == 1 && shop.count("GET /item/1") == 1,
        format!(
            "the check loaded its page and the pack's script opened the item: {:?}",
            shop.requests()
        ),
    );
    world.check(
        shop.requests().iter().all(|r| r.starts_with("GET ")),
        format!("a health check only reads: {:?}", shop.requests()),
    );
    let ledger: Value = serde_json::from_str(
        &fs::read_to_string(world.store().join("site-pack-health.json")).expect("ledger"),
    )
    .expect("ledger JSON");
    world.check(
        ledger["packs"][PACK]["last_outcome"] == "pass",
        format!("the ledger records the pass: {ledger}"),
    );

    // The site changes; the next scheduled run reports the pack broken.
    shop.set("broken");
    // The report directory is named by the run's start second.
    thread::sleep(Duration::from_millis(1100));
    let output = world.run("scheduled run 2", &program, &args);
    world.check(
        output.status.success(),
        format!("scheduled run 2: {}", output.status),
    );
    let report = world.read_report(&newest_scheduled_report(&world));
    let second = world.pack_check(&report);
    world.check(
        second["outcome"] == "broken"
            && second["reason"] == "script_failed"
            && attempts(&second) == 1
            && second["pack_hash"] == first["pack_hash"],
        format!("the next run reports the same version broken, not retried: {second}"),
    );
    let ledger: Value = serde_json::from_str(
        &fs::read_to_string(world.store().join("site-pack-health.json")).expect("ledger"),
    )
    .expect("ledger JSON");
    world.check(
        ledger["packs"][PACK]["last_outcome"] == "broken"
            && ledger["packs"][PACK]["broken"]["runs"] == 1,
        format!("the ledger records the broken version: {ledger}"),
    );
    let checked = world.audit_events("health_checked");
    world.check(
        checked.len() == 2
            && checked[0]["detail"] == "pass"
            && checked[1]["detail"]
                .as_str()
                .is_some_and(|d| d.starts_with("broken: script_failed")),
        format!("each check is audited: {checked:?}"),
    );
}

/// A broken agent-written pack raises exactly one repair task, a task draft
/// for the workspace that wrote it, however many runs find it broken; the
/// fix is a new pack version that does not run, its health check included,
/// until a person approves it.
#[test]
fn broken_workspace_pack_raises_repair_task() {
    let world = World::new("broken_workspace_pack_raises_repair_task");
    require_automation_host(&world);
    let shop = Shop::start("broken");
    world.write_suite(1);
    let workspace = world.tmp.path().join("workspace");
    fs::create_dir_all(workspace.join(".git")).expect("the workspace's .git");
    let src = workspace.join("tools").join(EXTENSION);
    write_pack(&src, &shop, "1.0.0", &check_script(false));
    world.install_from_workspace(&src);

    // 1. Unreviewed: the check loads nothing and asks a person.
    let report = world.run_suite("unreviewed");
    let check = world.pack_check(&report);
    let requests = world.site_pack_requests();
    world.check(
        check["outcome"] == "error"
            && check["reason"] == "unapproved"
            && check["owner"]["kind"] == "workspace"
            && requests.len() == 1
            && check["approval_request"] == requests[0].0.as_str(),
        format!("an unreviewed version is not run and asks for approval: {check} {requests:?}"),
    );
    world.check(
        shop.requests().is_empty(),
        "an unreviewed pack loads nothing",
    );
    world.person_approves(&requests[0].0);

    // 2. Approved, and broken: one repair task, for the workspace.
    let report = world.run_suite("broken 1");
    let check = world.pack_check(&report);
    world.check(
        check["outcome"] == "broken"
            && check["reason"] == "script_failed"
            && attempts(&check) == 1
            && check["raised"]["kind"] == "repair_task"
            && check["raised"]["new"] == true,
        format!("a broken workspace pack raises a repair task: {check}"),
    );
    let drafts = world.drafts();
    world.check(drafts.len() == 1, format!("one repair task: {drafts:?}"));
    let draft = &drafts[0];
    let workspace_url = url::Url::from_directory_path(workspace.canonicalize().unwrap()).unwrap();
    let source = src.canonicalize().unwrap();
    world.check(
        draft.id == check["raised"]["id"].as_str().unwrap_or_default()
            && draft.repository == workspace_url.as_str()
            && draft.description.contains(PACK)
            && draft.description.contains(&source.display().to_string())
            && draft.description.contains("script_failed")
            && draft.description.contains("until a person approves that version"),
        format!("the repair task is for the workspace and says what broke: {draft:?}"),
    );

    // 3. Broken again: no second task.
    let report = world.run_suite("broken 2");
    let check = world.pack_check(&report);
    world.check(
        check["outcome"] == "broken"
            && check["raised"]["new"] == false
            && check["raised"]["id"] == draft.id.as_str(),
        format!("a second broken run raises nothing new: {check}"),
    );
    world.check(world.drafts().len() == 1, "still exactly one repair task");

    // 4. The repair: the workspace fixes the script and reinstalls. The
    //    fixed version does not run until a person approves it.
    write_pack(&src, &shop, "1.0.0", &check_script(true));
    world.install_from_workspace(&src);
    let loaded_before = shop.requests().len();
    let report = world.run_suite("fixed, unreviewed");
    let check = world.pack_check(&report);
    let requests = world.site_pack_requests();
    let pending: Vec<_> = requests
        .iter()
        .filter(|(_, status, _)| *status == ah_local_db::LoginStatus::Pending)
        .collect();
    world.check(
        check["outcome"] == "error"
            && check["reason"] == "unapproved"
            && requests.len() == 2
            && pending.len() == 1
            && check["approval_request"] == pending[0].0.as_str()
            && pending[0].2.contains(check["pack_hash"].as_str().unwrap_or("?")),
        format!("the fix needs approval: {check} {requests:?}"),
    );
    world.check(
        shop.requests().len() == loaded_before,
        format!("the unapproved fix loaded nothing: {:?}", shop.requests()),
    );
    let direct = world.ah(
        "the fix run directly",
        &[
            "browser",
            "run-script",
            "--pack",
            PACK,
            "check",
            "--profile",
            "manual",
            "--json",
        ],
    );
    world.check(
        !direct.status.success()
            && String::from_utf8_lossy(&direct.stderr).contains("SITE_PACK_UNAPPROVED"),
        "the fix is refused outside the health check too",
    );
    world.check(
        world.drafts().len() == 1,
        "the fix raises no second repair task",
    );

    // 5. Approved: the fix passes, and nothing new is raised.
    world.person_approves(&pending[0].0);
    let report = world.run_suite("fixed, approved");
    let check = world.pack_check(&report);
    world.check(
        check["outcome"] == "pass" && check["raised"].is_null(),
        format!("the approved fix passes: {check}"),
    );
    world.check(world.drafts().len() == 1, "exactly one repair task in all");
}

/// A broken bundled or Marketplace pack files one issue for its publisher,
/// not a repair task; repeated broken runs update that issue, and a passing
/// run marks it resolved.
#[test]
fn broken_publisher_pack_raises_one_issue() {
    let world = World::new("broken_publisher_pack_raises_one_issue");
    require_automation_host(&world);
    let shop = Shop::start("broken");
    world.write_suite(0);
    let src = world.tmp.path().join("publisher-src");
    write_pack(&src, &shop, "1.0.0", &check_script(false));
    world.install_from_registry(&src);

    let first = world.pack_check(&world.run_suite("broken 1"));
    world.check(
        first["outcome"] == "broken"
            && first["owner"] == json!({"kind": "publisher", "publisher": PUBLISHER})
            && first["raised"]["kind"] == "publisher_issue"
            && first["raised"]["new"] == true,
        format!("a broken publisher's pack files an issue: {first}"),
    );
    let second = world.pack_check(&world.run_suite("broken 2"));
    world.check(
        second["raised"]["new"] == false && second["raised"]["id"] == first["raised"]["id"],
        format!("the second broken run files nothing new: {second}"),
    );
    let issues = world.issues();
    world.check(issues.len() == 1, format!("one issue: {issues:?}"));
    let issue = &issues[0];
    world.check(
        issue["pack"] == PACK
            && issue["publisher"] == PUBLISHER
            && issue["packHash"] == first["pack_hash"]
            && issue["outcome"] == "broken"
            && issue["reason"] == "script_failed"
            && issue["runs"] == 2
            && issue.get("resolvedAt").is_none(),
        format!("the issue names the version and counts the runs: {issue}"),
    );
    world.check(
        world.drafts().is_empty(),
        "a publisher's pack raises no repair task",
    );
    world.check(
        world.site_pack_requests().is_empty(),
        "a signed pack needs no person's approval to run",
    );

    shop.set("ok");
    let fixed = world.pack_check(&world.run_suite("site back"));
    world.check(
        fixed["outcome"] == "pass",
        format!("the site is back: {fixed}"),
    );
    let issues = world.issues();
    world.check(
        issues.len() == 1 && issues[0]["resolvedAt"].is_string(),
        format!("a passing run resolves the issue: {issues:?}"),
    );
}

/// A challenge or a block, on the check's page or on a page the pack's
/// script opens, is reported as such, is not a broken pack and raises
/// nothing; a challenge is never retried.
#[test]
fn pack_health_check_classifies_challenge_and_block() {
    let world = World::new("pack_health_check_classifies_challenge_and_block");
    require_automation_host(&world);
    let shop = Shop::start("challenge");
    world.write_suite(1);
    let src = world.tmp.path().join("publisher-src");
    write_pack(&src, &shop, "1.0.0", &check_script(false));
    world.install_from_registry(&src);

    let expect = |state: &str, outcome: &str, reasons: &[&str], tries: usize, page: &str| {
        shop.set(state);
        let before = shop.count(&format!("GET {page}"));
        let check = world.pack_check(&world.run_suite(state));
        world.check(
            check["outcome"] == outcome
                && reasons.contains(&check["reason"].as_str().unwrap_or_default())
                && attempts(&check) == tries
                && check["raised"].is_null(),
            format!("{state}: {outcome} ({reasons:?}) after {tries} attempt(s): {check}"),
        );
        world.check(
            shop.count(&format!("GET {page}")) - before == tries,
            format!(
                "{state}: {page} loaded once per attempt: {:?}",
                shop.requests()
            ),
        );
    };
    expect(
        "challenge",
        "challenge",
        &["captcha", "interstitial"],
        1,
        "/catalog",
    );
    expect(
        "challenge-later",
        "challenge",
        &["captcha", "interstitial"],
        1,
        "/item/1",
    );
    expect("block", "block", &["http_403"], 2, "/catalog");
    expect("block-later", "block", &["http_403"], 2, "/item/1");
    world.check(
        world.issues().is_empty(),
        "a challenge or a block files no issue",
    );
    world.check(
        world.drafts().is_empty(),
        "a challenge or a block raises no repair task",
    );
}

/// A suite file that exists but does not parse is an error even when site
/// packs are installed: only a missing file lets the packs' checks run on
/// the defaults, so the operator's mistake is never hidden by dropping
/// their sites.
#[test]
fn malformed_suite_file_is_not_ignored_when_packs_are_installed() {
    let world = World::new("malformed_suite_file_is_not_ignored_when_packs_are_installed");
    let shop = Shop::start("ok");
    let src = world.tmp.path().join("publisher-src");
    write_pack(&src, &shop, "1.0.0", &check_script(false));
    world.install_from_registry(&src);
    fs::write(
        world.home.join("browser-real-sites.toml"),
        "[defaults]\nretries = \"many\"\n",
    )
    .expect("suite file");
    let dir = world.tmp.path().join("report-malformed");
    let output = world.ah(
        "malformed suite file",
        &[
            "browser",
            "real-sites",
            "--output-dir",
            dir.to_str().unwrap(),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    world.check(
        !output.status.success() && stderr.contains("browser-real-sites.toml"),
        format!(
            "a malformed suite file fails the run: {} {stderr}",
            output.status
        ),
    );
    world.check(
        !dir.join("report.json").exists() && shop.requests().is_empty(),
        "nothing ran on the defaults",
    );
}

/// A blocked site is tried at most `retries + 1` times per run: with
/// `retries = 2` three attempts, with `retries = 0` one, and a later run
/// starts over within the same bound rather than retrying harder.
#[test]
fn blocked_pack_site_is_not_retried_past_the_bound() {
    let world = World::new("blocked_pack_site_is_not_retried_past_the_bound");
    require_automation_host(&world);
    let shop = Shop::start("block");
    let src = world.tmp.path().join("publisher-src");
    write_pack(&src, &shop, "1.0.0", &check_script(false));
    world.install_from_registry(&src);

    let mut seen = 0;
    for (retries, label) in [(2, "retries 2"), (2, "retries 2 again"), (0, "retries 0")] {
        world.write_suite(retries);
        let check = world.pack_check(&world.run_suite(label));
        let loads = shop.count("GET /catalog") - seen;
        seen += loads;
        world.check(
            check["outcome"] == "block"
                && check["retries_allowed"] == retries
                && attempts(&check) == retries as usize + 1
                && loads == retries as usize + 1,
            format!(
                "{label}: blocked, tried {} time(s) at most: {check} ({loads} loads)",
                retries + 1
            ),
        );
        world.check(
            !shop.requests().iter().any(|r| r == "GET /item/1"),
            "a blocked check never runs on into the pack's later pages",
        );
    }
    let checked = world.audit_events("health_checked");
    world.check(
        checked.len() == 3,
        format!("each run is audited once: {checked:?}"),
    );
}
