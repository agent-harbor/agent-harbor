// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The bundled site packs (milestone SP4 of
//! `milestones/2026-11-17-Site-Packs.milestones.org`; `specs/Extensions.md`
//! § "Bundled packs (SP4)", SITE-AREQ2 and SITE-AREQ4), end to end through the
//! real `ah` binary and the real Electron automation host:
//!
//! - `bundled_packs_disabled_until_enabled`: a fresh install lists the
//!   bundled packs (`ebay`, `hetzner-server-auction`) as available and
//!   enabled by nobody; none runs (`run-script --pack` refuses
//!   `SITE_PACK_DISABLED`) and none is health-checked until a person enables
//!   one; once the hosting provider's pack is enabled, the real-site suite
//!   checks it, against its own fixtures on a loopback host, and it passes as
//!   a bundled pack of publisher `agent-harbor`.
//! - `bundled_ebay_pack_defaults_operator_only`: enabling the eBay pack writes
//!   `operator-only` for eBay's domains into every profile (leaving the
//!   operator's own rule alone), a profile created afterwards gets them too,
//!   and an agent's navigation to eBay is refused; disabling the pack removes
//!   exactly its rules.
//! - `bundled_pack_redirect_refused_outside_the_test_harness`: the test-only
//!   redirect of a pack's check to a loopback fixture
//!   (`AH_TEST_SITE_PACK_REDIRECT`) is refused by a run outside the test
//!   harness, before anything is loaded.
//!
//! # What is not real, and why
//!
//! - **The sites.** No test contacts eBay or Hetzner. The hosting provider's
//!   check runs against the pack's own fixtures (`fixtures/www.hetzner.com/`),
//!   served by a loopback server under a `*.localhost` name (Chromium
//!   resolves those to loopback itself), and the suite is pointed at it by the
//!   test-only redirect, never by editing the shipped pack. eBay is never
//!   loaded: the test asserts that enabling wrote the `operator-only` rules
//!   before it lets an agent navigate there, and the navigation is refused
//!   before any request leaves the browser.
//! - **The configuration** is the test's own: `AH_HOME` makes
//!   `$AH_HOME/config.toml` the user file `ah extensions enable` writes.
//!
//! The Electron automation host must be built from this checkout
//! (`yarn workspace agent-harbor-gui run build:dev`); without it the tests
//! fail with that instruction rather than skip.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use ah_process_output::{ReliableOutput as _, ReliableWaitWithOutput as _};
use serde_json::{Value, json};
use tempfile::TempDir;

const HOSTING_EXTENSION: &str = "hetzner-server-auction";
const HOSTING_PACK: &str = "hetzner-server-auction/server-auction";
const EBAY_EXTENSION: &str = "ebay";
const EBAY_SOURCE: &str = "site-pack:ebay/ebay";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The bundled Extension's directory in this checkout's ah-lib.
fn bundled(name: &str) -> PathBuf {
    repo_root().join("ah-lib/extensions").join(name)
}

// ---------------------------------------------------------------------------
// The fixture site
// ---------------------------------------------------------------------------

/// A loopback server serving one pack's fixtures for one host:
/// `fixtures/<host>/<path>` (a directory serves its `index.html`, a path
/// without a file serves `<path>.html`). It records every request.
struct FixtureSite {
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
}

impl FixtureSite {
    fn serve(root: PathBuf) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the fixture site");
        let port = listener.local_addr().expect("addr").port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let root = root.clone();
                let recorded = Arc::clone(&recorded);
                std::thread::spawn(move || serve_one(stream, &root, &recorded));
            }
        });
        Self { port, seen }
    }

    /// The origin the redirect names (`http://<name>.localhost:<port>`).
    fn origin(&self, name: &str) -> String {
        format!("http://{name}.localhost:{}", self.port)
    }

    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

fn serve_one(stream: TcpStream, root: &Path, seen: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut header = String::new();
    while reader.read_line(&mut header).is_ok_and(|n| n > 2) {
        header.clear();
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or("/").to_string();
    seen.lock().unwrap().push(format!("{method} {target}"));
    let path = target.split('?').next().unwrap_or("/").trim_start_matches('/');
    let mut file = root.join(path);
    if file.is_dir() {
        file = file.join("index.html");
    } else if !file.is_file() {
        file = root.join(format!("{path}.html"));
    }
    let (status, body, kind) = match (method.as_str(), fs::read(&file)) {
        ("GET" | "HEAD", Ok(body)) => {
            let kind = if file.extension().is_some_and(|ext| ext == "json") {
                "application/json"
            } else {
                "text/html; charset=utf-8"
            };
            ("200 OK", body, kind)
        }
        ("GET" | "HEAD", Err(_)) => ("404 Not Found", b"not found".to_vec(), "text/plain"),
        _ => ("405 Method Not Allowed", Vec::new(), "text/plain"),
    };
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    if method != "HEAD" {
        let _ = stream.write_all(&body);
    }
    let _ = stream.flush();
    let mut rest = Vec::new();
    let _ = reader.read_to_end(&mut rest);
}

// ---------------------------------------------------------------------------
// The world
// ---------------------------------------------------------------------------

/// One test's isolated world: `AH_HOME` (the Extensions store, the user
/// configuration, the suite file, the reports), the profiles, the
/// automation-session registry, a home, and a log of every `ah` run in full.
struct World {
    tmp: TempDir,
    home: PathBuf,
    test_home: PathBuf,
    profiles_dir: PathBuf,
    runtime_dir: PathBuf,
    log_path: PathBuf,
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
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/browser-bundled-site-packs");
        fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{test_name}-{}.log", std::process::id()));
        fs::write(&log_path, format!("test={test_name}\n")).expect("create log");
        // No pauses and one retry: the suite file of every test.
        fs::write(
            home.join("browser-real-sites.toml"),
            "[defaults]\nretries = 0\ntimeout_secs = 90\n\n\
             [pacing]\nmin_delay_ms = 0\nmax_delay_ms = 0\nretry_delay_ms = 0\nsettle_ms = 300\n",
        )
        .expect("suite file");
        Self {
            tmp,
            home,
            test_home,
            profiles_dir,
            runtime_dir,
            log_path,
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin("ah"));
        // From the checkout, where the Electron host is found.
        cmd.current_dir(repo_root())
            .env("AH_HOME", &self.home)
            .env("AGENT_BROWSER_PROFILES_DIR", &self.profiles_dir)
            .env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("_AH_TEST_HOME", &self.test_home)
            .env("TMPDIR", self.tmp.path())
            .env_remove("AH_DAEMON_DB_PATH")
            .env_remove("AH_REAL_SITES_SCHEDULER_TOOL")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_SESSION_TOKEN")
            .env_remove("AH_DAEMON_SESSION_URL")
            .env_remove("AH_USER_CONFIG_LOCATION")
            .env_remove("AH_TENANT_ID")
            .env_remove("AH_BROWSER_INSTANCE")
            .env_remove("AH_BROWSER_SCRIPT_BACKEND")
            .env_remove("AH_TEST_SITE_PACK_REDIRECT")
            .env_remove("CI")
            .env_remove("GITHUB_ACTIONS")
            .stdin(Stdio::null());
        cmd
    }

    /// Run `ah args` (with `stdin`, and `env` changes), logging it in full.
    fn ah_with(
        &self,
        label: &str,
        args: &[&str],
        stdin: Option<&str>,
        env: &[(&str, Option<&str>)],
    ) -> Output {
        let mut cmd = self.command();
        cmd.args(args);
        for (name, value) in env {
            match value {
                Some(value) => cmd.env(name, value),
                None => cmd.env_remove(name),
            };
        }
        let output = match stdin {
            Some(text) => {
                cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
                let mut child = cmd.spawn().expect("spawn ah");
                child.stdin.take().expect("stdin").write_all(text.as_bytes()).expect("stdin");
                child.reliable_wait_with_output().expect("wait for ah")
            }
            None => cmd.reliable_output().expect("run ah"),
        };
        let mut log = OpenOptions::new().append(true).open(&self.log_path).expect("log");
        writeln!(
            log,
            "\n== {label}: ah {} ==\nstatus={}\n-- stdout --",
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
        self.ah_with(label, args, None, &[])
    }

    /// Run `ah args --json`, require success, and parse its stdout.
    fn ah_json(&self, label: &str, args: &[&str]) -> Value {
        let output = self.ah(label, args);
        self.check(
            output.status.success(),
            format!("{label}: ah failed: {}", output.status),
        );
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|err| self.fail(format!("{label}: stdout is not JSON: {err}")))
    }

    fn profile_site_modes(&self, profile: &str) -> Value {
        let text = fs::read_to_string(self.profiles_dir.join(profile).join("metadata.json"))
            .unwrap_or_else(|err| self.fail(format!("profile {profile} metadata: {err}")));
        let metadata: Value = serde_json::from_str(&text).expect("metadata JSON");
        self.log(format!(
            "profile {profile} siteModes: {}",
            metadata["siteModes"]
        ));
        metadata["siteModes"].clone()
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
            "the Electron automation host is unavailable ({err}); site packs run in it. Build \
             it with `yarn workspace agent-harbor-gui run build:dev`"
        ));
    }
}

/// The `ah extensions list --json` entry of `name`.
fn listed(list: &Value, name: &str) -> Value {
    list["extensions"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["name"] == name).cloned())
        .unwrap_or(Value::Null)
}

/// The rules of a `siteModes` block, by site.
fn rules(site_modes: &Value) -> BTreeMap<String, Value> {
    site_modes["sites"]
        .as_array()
        .map(|sites| {
            sites
                .iter()
                .map(|rule| {
                    (
                        rule["site"].as_str().unwrap_or_default().to_string(),
                        rule.clone(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// A fresh install lists the bundled packs as available but runs none of them
/// until a person enables one.
#[test]
fn bundled_packs_disabled_until_enabled() {
    let world = World::new("bundled_packs_disabled_until_enabled");
    require_automation_host(&world);
    let site = FixtureSite::serve(bundled(HOSTING_EXTENSION).join("fixtures/www.hetzner.com"));
    let redirect = format!("{HOSTING_PACK}={}", site.origin("hetzner-fixture"));

    // Listed as available, enabled by nobody.
    let list = world.ah_json("list", &["--json", "extensions", "list"]);
    for (name, pack) in [
        (HOSTING_EXTENSION, "server-auction"),
        (EBAY_EXTENSION, "ebay"),
    ] {
        let row = listed(&list, name);
        world.check(
            row["sitePacks"] == json!([pack]) && row["enabled"] == false,
            format!("{name} is listed as an available, disabled bundled pack: {row}"),
        );
        world.check(
            row["source"].as_str().is_some_and(|source| source.starts_with("built-in")),
            format!("{name} is a built-in: {row}"),
        );
    }

    // None runs and none is checked.
    let refused = world.ah_with(
        "run while disabled",
        &[
            "browser",
            "run-script",
            "--profile",
            "shopper",
            "--pack",
            HOSTING_PACK,
            "list-lots",
            "--json",
        ],
        None,
        &[("AH_TEST_SITE_PACK_REDIRECT", Some(&redirect))],
    );
    let refused_text = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    world.check(
        !refused.status.success() && refused_text.contains("SITE_PACK_DISABLED"),
        "run-script --pack of a disabled bundled pack is refused with SITE_PACK_DISABLED",
    );
    world.check(
        refused_text.contains("ah extensions enable hetzner-server-auction"),
        "the refusal names the command that enables the pack",
    );
    let status = world.ah_json(
        "schedule status while disabled",
        &["browser", "real-sites", "schedule", "status", "--json"],
    );
    world.check(
        status["pack_checks"] == json!([]),
        format!("no disabled bundled pack is in the schedule: {status}"),
    );
    world.check(
        site.requests().is_empty(),
        "nothing reached the fixture site while disabled",
    );

    // A person enables the hosting provider's pack.
    let enabled = world.ah_json(
        "enable",
        &[
            "--json",
            "extensions",
            "enable",
            HOSTING_EXTENSION,
            "--scope",
            "user",
        ],
    );
    world.check(
        enabled["effective"] == true,
        format!("the pack is enabled: {enabled}"),
    );
    let status = world.ah_json(
        "schedule status once enabled",
        &["browser", "real-sites", "schedule", "status", "--json"],
    );
    world.check(
        status["pack_checks"] == json!([HOSTING_PACK]),
        format!("the enabled bundled pack's check is listed: {status}"),
    );

    // The suite checks it, on its fixtures.
    let report_dir = world.tmp.path().join("report");
    let output = world.ah_with(
        "suite once enabled",
        &[
            "browser",
            "real-sites",
            "--pack",
            HOSTING_PACK,
            "--output-dir",
            report_dir.to_str().unwrap(),
        ],
        None,
        &[("AH_TEST_SITE_PACK_REDIRECT", Some(&redirect))],
    );
    world.check(
        output.status.success(),
        format!("the suite ran: {}", output.status),
    );
    let text = fs::read_to_string(report_dir.join("report.json"))
        .unwrap_or_else(|err| world.fail(format!("report.json: {err}")));
    world.log(format!("report.json:\n{text}"));
    let report: Value = serde_json::from_str(&text).expect("report JSON");
    let check = report["packs"][0].clone();
    world.check(
        check["pack"] == HOSTING_PACK && check["outcome"] == "pass",
        format!("the enabled bundled pack's check passes on its fixtures: {check}"),
    );
    world.check(
        check["source"] == "bundled" && check["owner"].to_string().contains("agent-harbor"),
        format!("it is checked as a bundled pack of publisher agent-harbor: {check}"),
    );
    let requests = site.requests();
    world.log(format!("fixture requests: {requests:?}"));
    world.check(
        requests.iter().any(|r| r == "GET /sb/")
            && requests.iter().any(|r| r == "GET /_resources/app/data/app/live_data_sb.json"),
        format!("the check loaded the auction page and its data, from the fixtures: {requests:?}"),
    );
    world.check(
        requests.iter().all(|r| r.starts_with("GET ") || r.starts_with("HEAD ")),
        format!("the read-only check sent only safe requests: {requests:?}"),
    );
}

/// Enabling the bundled eBay pack sets the site's mode to operator-only; an
/// agent navigation to it is refused.
#[test]
fn bundled_ebay_pack_defaults_operator_only() {
    let world = World::new("bundled_ebay_pack_defaults_operator_only");
    require_automation_host(&world);

    // A profile from before the pack was enabled, with one rule of the
    // operator's own for a domain the pack lists.
    world.ah_json(
        "create shopper",
        &["browser-profiles", "--json", "create", "shopper"],
    );
    let metadata_path = world.profiles_dir.join("shopper/metadata.json");
    let mut metadata: Value =
        serde_json::from_str(&fs::read_to_string(&metadata_path).unwrap()).unwrap();
    metadata["siteModes"] = json!({ "sites": [{ "site": "ebay.de", "mode": "read-only" }] });
    fs::write(
        &metadata_path,
        serde_json::to_string_pretty(&metadata).unwrap(),
    )
    .unwrap();

    let enabled = world.ah_json(
        "enable ebay",
        &[
            "--json",
            "extensions",
            "enable",
            EBAY_EXTENSION,
            "--scope",
            "user",
        ],
    );
    world.check(
        enabled["effective"] == true,
        format!("eBay's pack is enabled: {enabled}"),
    );

    // The rules are written before any agent may navigate.
    let shopper = rules(&world.profile_site_modes("shopper"));
    world.check(
        shopper.get("ebay.com")
            == Some(&json!({ "site": "ebay.com", "mode": "operator-only", "source": EBAY_SOURCE })),
        format!("ebay.com is operator-only, the pack its stated source: {shopper:?}"),
    );
    world.check(
        shopper.get("ebay.de") == Some(&json!({ "site": "ebay.de", "mode": "read-only" })),
        format!("the operator's own rule for ebay.de is untouched: {shopper:?}"),
    );
    world.check(
        shopper.values().filter(|rule| rule["source"] == EBAY_SOURCE).count() == 13,
        format!("one rule for each of the pack's other 13 domains: {shopper:?}"),
    );
    world.ah_json(
        "create later",
        &["browser-profiles", "--json", "create", "later"],
    );
    let later = rules(&world.profile_site_modes("later"));
    world.check(
        later.get("ebay.de").is_some_and(|rule| rule["mode"] == "operator-only")
            && later.values().filter(|rule| rule["source"] == EBAY_SOURCE).count() == 14,
        format!("a profile created afterwards gets every one of the pack's rules: {later:?}"),
    );

    // An agent navigation to eBay is refused before any request leaves the
    // browser.
    let script = r#"
const out = {};
async function attempt(name, fn) {
  try {
    out[name] = { ok: true, value: (await fn()) ?? null };
  } catch (e) {
    out[name] = { ok: false, code: e.code ?? null, refusal: e.refusal ?? null };
  }
}
await attempt('goto', () => browser.goto('https://www.ebay.com/itm/1234567890'));
await attempt('fetch', () => browser.fetch('https://www.ebay.com/', { method: 'GET' }));
return out;
"#;
    let output = world.ah_with(
        "agent navigation",
        &[
            "browser",
            "run-script",
            "--profile",
            "shopper",
            "--json",
            "--timeout",
            "90",
        ],
        Some(script),
        &[],
    );
    world.check(
        output.status.success(),
        format!("the script ran: {}", output.status),
    );
    let run: Value = serde_json::from_slice(&output.stdout).expect("run-script JSON");
    let payload = run["result"]["payload"].clone();
    world.log(format!("payload: {payload}"));
    for name in ["goto", "fetch"] {
        let outcome = &payload[name];
        world.check(
            outcome["ok"] == false
                && outcome["code"] == "SITE_MODE_REFUSED"
                && outcome["refusal"]["mode"] == "operator-only",
            format!("the agent's {name} to eBay is refused as operator-only: {outcome}"),
        );
    }

    // Disabling the pack removes exactly its rules.
    let disabled = world.ah_json(
        "disable ebay",
        &[
            "--json",
            "extensions",
            "disable",
            EBAY_EXTENSION,
            "--scope",
            "user",
        ],
    );
    world.check(
        disabled["effective"] == false,
        format!("eBay's pack is disabled: {disabled}"),
    );
    let shopper = rules(&world.profile_site_modes("shopper"));
    world.check(
        shopper.len() == 1
            && shopper.get("ebay.de") == Some(&json!({ "site": "ebay.de", "mode": "read-only" })),
        format!("only the operator's rule is left: {shopper:?}"),
    );
}

/// The test-only redirect is refused by a run outside the test harness.
#[test]
fn bundled_pack_redirect_refused_outside_the_test_harness() {
    let world = World::new("bundled_pack_redirect_refused_outside_the_test_harness");
    let site = FixtureSite::serve(bundled(HOSTING_EXTENSION).join("fixtures/www.hetzner.com"));
    let redirect = format!("{HOSTING_PACK}={}", site.origin("hetzner-fixture"));
    world.ah_json(
        "enable",
        &[
            "--json",
            "extensions",
            "enable",
            HOSTING_EXTENSION,
            "--scope",
            "user",
        ],
    );
    let report_dir = world.tmp.path().join("report");
    let output = world.ah_with(
        "suite outside the harness",
        &[
            "browser",
            "real-sites",
            "--pack",
            HOSTING_PACK,
            "--output-dir",
            report_dir.to_str().unwrap(),
        ],
        None,
        &[
            ("AH_TEST_SITE_PACK_REDIRECT", Some(&redirect)),
            ("NEXTEST", None),
            ("NEXTEST_RUN_ID", None),
            ("AH_TEST_HARNESS", None),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    world.check(
        !output.status.success() && stderr.contains("not under the test harness"),
        format!(
            "a normal run refuses the test-only redirect: {}",
            output.status
        ),
    );
    world.check(!report_dir.join("report.json").exists(), "nothing was run");
    world.check(
        site.requests().is_empty(),
        "nothing reached the fixture site",
    );
}
