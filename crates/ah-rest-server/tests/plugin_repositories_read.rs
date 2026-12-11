// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The core side of the plugin `repositories.read` capability (protocol 1.7,
//! milestone RSF-M3; `specs/Repository-State-Fetcher.md` § "Promotion monitor
//! (plugin capability `repositories.read`, RSF-M3)", `specs/Plugin-Framework.md`
//! § Host Capabilities, "Repositories read"): the supervisor answers a host's
//! `repositories/query` lines from the repository state fetcher's model of the
//! querying tenant's organization only, and only for a plugin that tenant's
//! `hello` granted the capability.
//!
//! The production path: the real fetcher (`RepositoryFetcher` over a real
//! SQLite database migrated by `ah-local-db`, daemon-owned mirrors) with its
//! rounds run one at a time, the real supervisor and the real decision and
//! answer code (`ah_rest_server::plugin_repositories`). The forge is a local
//! bare repository reached through `insteadOf` in the fetcher's private
//! global Git configuration (`https://forge.test/acme/<repo>.git`), so no
//! network is used.
//!
//! # Stand-ins
//!
//! * The supervised child is a stand-in host (a shell script that writes the
//!   `hello` and query lines and appends its stdin to a capture file), as in
//!   `plugin_sessions_query.rs`: the test reads exactly the
//!   `repositories/result` lines the supervisor writes, which is the core's
//!   whole contract here; the JavaScript host's side of the round-trip is
//!   covered by its own tests.
//! * The fetcher runs in its single-tenant URL policy (`AnyUrl`) for both
//!   organizations, because the multi-tenant policy refuses the `file://`
//!   forge every offline test needs. What is under test, which organization's
//!   model answers, does not depend on the URL policy: one fetcher holds
//!   every organization's model in one store on either kind of server.
//! * The two organizations hold the same forge URL with different tips by
//!   fetching it at different times, as two tenants' models do: organization
//!   A's round runs, the forge moves on, then organization B's round runs.

#![cfg(unix)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{Database, PoolConfig, RemoteState};
use ah_plugin_protocol::messages::HelloParams;
use ah_plugin_protocol::repositories::RepositoriesQueryParams;
use ah_process_output::ReliableOutput;
use ah_repository_fetcher::{
    DaemonMirrors, FetcherConfig, FetcherService, FetcherSettings, MirrorFilter, RemoteKey,
    RepositoryFetcher, RoundReport,
};
use ah_rest_server::plugin_host_supervisor::{
    PluginHostConfig, PluginHostSupervisor, register_host_supervisor,
};
use ah_rest_server::plugin_repositories::{
    RegisterDecision, RepositoriesGrants, answer, decide_register, reconcile_plugin_interests,
    register, register_plugin_repositories_service, spawn_change_notices,
};
use ah_rest_server::repository_fetcher::ServerRepositorySet;
use serde_json::{Value, json};

const ORG_A: &str = "11111111-1111-1111-1111-111111111111";
const ORG_B: &str = "22222222-2222-2222-2222-222222222222";
const CANONICAL: &str = "forge.test/acme/widget";

/// The absolute path of the `git` on `PATH`.
fn real_git() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git on PATH")
}

/// The test's forge: a private global Git configuration routing
/// `https://forge.test/acme/<repo>.git` to local bare repositories.
struct Forge {
    root: PathBuf,
    home: PathBuf,
    global: PathBuf,
}

impl Forge {
    fn new(root: &Path) -> Self {
        let home = root.join("home");
        std::fs::create_dir_all(&home).expect("home");
        let global = home.join("gitconfig");
        std::fs::write(&global, "[protocol \"file\"]\n\tallow = always\n").expect("gitconfig");
        Self {
            root: root.to_path_buf(),
            home,
            global,
        }
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = Command::new(real_git())
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_CONFIG_COUNT")
            .env("GIT_CONFIG_GLOBAL", &self.global)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .reliable_output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} in {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Route `url` (an `insteadOf` prefix) to the local path `target`.
    fn route(&self, url: &str, target: &Path) {
        self.git(
            &self.root,
            &[
                "config",
                "--file",
                &self.global.display().to_string(),
                &format!("url.file://{}.insteadOf", target.display()),
                url,
            ],
        );
    }

    /// A forge repository `repo` with a working clone that pushes to it;
    /// answers the working clone.
    fn repository(&self, repo: &str) -> PathBuf {
        let bare = self.root.join(format!("forge/{repo}.git"));
        std::fs::create_dir_all(&bare).expect("mkdir");
        self.git(&bare, &["init", "-q", "--bare", "-b", "main"]);
        self.route(&format!("https://forge.test/acme/{repo}.git"), &bare);
        let work = self.root.join(format!("{repo}-work"));
        std::fs::create_dir_all(&work).expect("mkdir");
        self.git(&work, &["init", "-q", "-b", "main"]);
        self.git(
            &work,
            &[
                "remote",
                "add",
                "origin",
                &format!("https://forge.test/acme/{repo}.git"),
            ],
        );
        work
    }

    /// Commit a file in `work`, push `branch` and answer the commit.
    fn commit(&self, work: &Path, file: &str, branch: &str) -> String {
        std::fs::write(work.join(file), file).expect("write");
        self.git(work, &["add", "-A"]);
        self.git(work, &["commit", "-q", "-m", file]);
        self.git(
            work,
            &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")],
        );
        self.git(work, &["rev-parse", "HEAD"])
    }
}

/// The fetcher's environment: the forge's home and global configuration.
fn environment(forge: &Forge) -> Arc<Vec<(OsString, OsString)>> {
    let mut vars: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| !name.to_string_lossy().starts_with("GIT_"))
        .filter(|(name, _)| name != "HOME" && name != "XDG_CONFIG_HOME")
        .collect();
    vars.push(("HOME".into(), forge.home.clone().into()));
    vars.push(("XDG_CONFIG_HOME".into(), forge.home.join(".config").into()));
    vars.push(("GIT_CONFIG_GLOBAL".into(), forge.global.clone().into()));
    vars.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
    Arc::new(vars)
}

/// Register `url` for `org` under `canonical` and run one round of it;
/// answers the state the round recorded.
async fn fetch(fetcher: &RepositoryFetcher, org: &str, canonical: &str, url: &str) -> RemoteState {
    let spec = fetcher
        .register_url(org, RemoteKey::Canonical(canonical.to_string()), url)
        .await
        .expect("register");
    match fetcher.run_round(org, &spec.remote_id).await.expect("round") {
        RoundReport::Recorded { recorded, .. } => recorded.record.state,
        RoundReport::Deferred(reason) => panic!("deferred: {reason}"),
    }
}

/// The fetcher's service, as the server builds it, with passes run by the
/// test (no timer of its own fires within a test).
fn service_of(db: &Arc<Database>, fetcher: &Arc<RepositoryFetcher>) -> Arc<FetcherService> {
    let config = FetcherConfig {
        pass_interval: Duration::from_secs(3600),
        set_refresh: Duration::from_secs(3600),
        low_priority: false,
        ..FetcherConfig::daemon()
    };
    FetcherService::new(
        Arc::clone(fetcher),
        Arc::new(ServerRepositorySet::new(Arc::clone(db), None)),
        config,
    )
    .expect("service")
}

fn hello(tenant: &str, plugins: Value) -> Value {
    json!({
        "method": "hello", "scope": "tenant", "tenant": tenant,
        "params": { "protocol": "1.7", "plugins": plugins },
    })
}

fn query(
    request_id: &str,
    scope: &str,
    tenant: Option<&str>,
    plugin: &str,
    url: &str,
    relations: Value,
) -> Value {
    json!({
        "method": "repositories/query", "scope": scope, "tenant": tenant,
        "params": { "requestId": request_id, "plugin": plugin, "url": url, "relations": relations },
    })
}

/// The stdin lines the stand-in host captured so far.
fn captured(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("an NDJSON line"))
        .collect()
}

async fn wait_for(what: &str, mut pred: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while !pred() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A stand-in host: a script that writes `lines` on its stdout and appends
/// its stdin to the returned capture file, supervised by the real
/// supervisor.
fn stand_in_host(root: &Path, name: &str, lines: &[Value]) -> (PluginHostSupervisor, PathBuf) {
    let capture = root.join(format!("{name}-stdin.ndjson"));
    let script_out = root.join(format!("{name}-host-out.ndjson"));
    std::fs::write(
        &script_out,
        lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
    )
    .expect("write host output");
    let script = root.join(format!("{name}-stand-in-host.sh"));
    std::fs::write(
        &script,
        format!(
            "cat '{}'\nexec cat >> '{}'\n",
            script_out.display(),
            capture.display()
        ),
    )
    .expect("write stand-in host");
    let plugins_dir = root.join("plugins");
    std::fs::create_dir_all(&plugins_dir).expect("plugins dir");
    let sup = PluginHostSupervisor::spawn(PluginHostConfig {
        plugins_dir,
        tsx_bin: PathBuf::from("/bin/sh"),
        serve_entry: script,
        commercial: false,
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_secs(1),
    });
    (sup, capture)
}

/// The answers (`repositories/result`, `register-result`, `compare-result`)
/// in a capture, by request id.
fn answers(capture: &Path) -> BTreeMap<String, Value> {
    captured(capture)
        .into_iter()
        .filter(|l| {
            matches!(
                l["method"].as_str(),
                Some(
                    "repositories/result"
                        | "repositories/register-result"
                        | "repositories/compare-result"
                )
            )
        })
        .map(|l| (l["params"]["requestId"].as_str().unwrap().to_string(), l))
        .collect()
}

/// Run a stand-in host writing `lines` until the supervisor has answered
/// `expected` requests; answers them by request id, and checks there is one
/// answer per request.
async fn serve_until_answered(
    root: &Path,
    lines: &[Value],
    expected: usize,
) -> BTreeMap<String, Value> {
    let (sup, capture) = stand_in_host(root, "host", lines);
    wait_for("an answer to every request", || {
        answers(&capture).len() >= expected
    })
    .await;
    let results = answers(&capture);
    sup.shutdown().await;
    assert_eq!(
        results.len(),
        expected,
        "one answer per request: {results:#?}"
    );
    results
}

/// The real fetcher over a fresh database in `root`, fetching through
/// `forge`, with `extra` added to its Git environment.
async fn real_fetcher(
    root: &Path,
    forge: &Forge,
    extra: &[(&str, &Path)],
) -> (Arc<Database>, Arc<RepositoryFetcher>) {
    let db = Arc::new(
        Database::open_sqlite_path(&root.join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("database"),
    );
    let mut settings = FetcherSettings::daemon(root.join("scratch"));
    let mut vars = (*environment(forge)).clone();
    vars.extend(extra.iter().map(|(k, v)| (OsString::from(k), v.as_os_str().to_owned())));
    settings.base_environment = Some(Arc::new(vars));
    settings.low_priority = false;
    let fetcher = Arc::new(RepositoryFetcher::new(
        Arc::clone(&db),
        Arc::new(DaemonMirrors::new(root.join("mirrors"), MirrorFilter::None)),
        settings,
    ));
    (db, fetcher)
}

/// The promotion fixture (RSF-M4): a forge repository `widget` with `main`
/// (two commits), `agents` (at main's first commit), `agents-to-dev-a` (cut
/// from main's first commit, one commit of its own) and `agents-to-dev-b`
/// (cut from main's second commit, two of its own). Answers the bare
/// repository and the tips by branch.
fn promotion_forge(forge: &Forge) -> (PathBuf, BTreeMap<&'static str, String>) {
    let work = forge.repository("widget");
    let mut tips = BTreeMap::new();
    let first = forge.commit(&work, "one", "main");
    forge.git(&work, &["push", "-q", "origin", "HEAD:refs/heads/agents"]);
    tips.insert("agents", first.clone());
    forge.git(&work, &["checkout", "-q", "-b", "agents-to-dev-a"]);
    tips.insert(
        "agents-to-dev-a",
        forge.commit(&work, "a1", "agents-to-dev-a"),
    );
    forge.git(&work, &["checkout", "-q", "main"]);
    tips.insert("main", forge.commit(&work, "two", "main"));
    forge.git(&work, &["checkout", "-q", "-b", "agents-to-dev-b"]);
    forge.commit(&work, "b1", "agents-to-dev-b");
    tips.insert(
        "agents-to-dev-b",
        forge.commit(&work, "b2", "agents-to-dev-b"),
    );
    forge.git(&work, &["checkout", "-q", "main"]);
    tips.insert("first", first);
    (forge.root.join("forge/widget.git"), tips)
}

fn reader_hello(tenant: &str) -> Value {
    hello(
        tenant,
        json!([{ "id": "reader", "version": "1", "capabilities": { "repositories": ["read"] } }]),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn repositories_read_answers_only_the_callers_tenant() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("root");
    let forge = Forge::new(&root);
    let work = forge.repository("widget");
    let c1 = forge.commit(&work, "one", "main");

    let db = Arc::new(
        Database::open_sqlite_path(&root.join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("database"),
    );
    let mut settings = FetcherSettings::daemon(root.join("scratch"));
    settings.base_environment = Some(environment(&forge));
    settings.low_priority = false;
    let fetcher = Arc::new(RepositoryFetcher::new(
        Arc::clone(&db),
        Arc::new(DaemonMirrors::new(root.join("mirrors"), MirrorFilter::None)),
        settings,
    ));

    // Organization A fetches the forge at c1; the forge then moves on (c2 on
    // `main`, c3 on a new `feature`) and organization B fetches it.
    assert_eq!(
        fetch(
            &fetcher,
            ORG_A,
            CANONICAL,
            "https://forge.test/acme/widget.git"
        )
        .await,
        RemoteState::Ok
    );
    let c2 = forge.commit(&work, "two", "main");
    let c3 = forge.commit(&work, "three", "feature");
    assert_eq!(
        fetch(
            &fetcher,
            ORG_B,
            CANONICAL,
            "https://forge.test/acme/widget.git"
        )
        .await,
        RemoteState::Ok
    );
    // A remote of organization A whose round fails: its URL carries a
    // password and routes to a repository that does not exist (outside the
    // test's directory, whose paths no answer may name).
    let gone_url = "https://bot:s3cret-token@forge.test/acme/gone.git";
    forge.route(gone_url, Path::new("/nonexistent-rsf-m3-test/gone.git"));
    let gone_state = fetch(&fetcher, ORG_A, "forge.test/acme/gone", gone_url).await;
    assert_ne!(gone_state, RemoteState::Ok);

    let service = service_of(&db, &fetcher);
    register_plugin_repositories_service(&service);

    let relations = json!([
        { "kind": "ahead-behind", "a": "main", "b": c2 },
        { "kind": "contains", "tip": "main", "commit": c1 },
        { "kind": "contains", "tip": c1, "commit": "main" },
        { "kind": "ahead-behind", "a": "main", "b": "no-such-branch" },
        { "kind": "ahead-behind", "a": "feature", "b": "main" },
        { "kind": "contains", "tip": "main", "commit": "main~1" },
    ]);
    let granted = json!([
        { "id": "reader", "version": "1", "capabilities": { "repositories": ["read"] } },
        { "id": "a-only", "version": "1", "capabilities": { "repositories": ["read"] } },
        { "id": "sessions-only", "version": "1", "capabilities": { "sessions": ["read"], "data": ["read"] } },
    ]);
    let url = "https://forge.test/acme/widget";
    let lines = [
        hello(ORG_A, granted),
        hello(
            ORG_B,
            json!([{ "id": "reader", "version": "1", "capabilities": { "repositories": ["read"] } }]),
        ),
        query(
            "a-widget",
            "tenant",
            Some(ORG_A),
            "reader",
            url,
            relations.clone(),
        ),
        query("b-widget", "tenant", Some(ORG_B), "reader", url, relations),
        query(
            "a-gone",
            "tenant",
            Some(ORG_A),
            "reader",
            "git@forge.test:acme/gone",
            json!([]),
        ),
        query(
            "b-gone",
            "tenant",
            Some(ORG_B),
            "reader",
            "https://forge.test/acme/gone.git",
            json!([]),
        ),
        query(
            "never",
            "tenant",
            Some(ORG_A),
            "reader",
            "https://forge.test/acme/never.git",
            json!([]),
        ),
        query(
            "not-granted",
            "tenant",
            Some(ORG_A),
            "sessions-only",
            url,
            json!([]),
        ),
        query(
            "not-enabled",
            "tenant",
            Some(ORG_B),
            "a-only",
            url,
            json!([]),
        ),
        query(
            "stranger",
            "tenant",
            Some(ORG_A),
            "stranger",
            url,
            json!([]),
        ),
        query("shared", "shared", None, "reader", url, json!([])),
        query(
            "local-path",
            "tenant",
            Some(ORG_A),
            "reader",
            "/srv/git/widget.git",
            json!([]),
        ),
        // Interest registration goes through the same supervisor: `reader`'s
        // options name nothing, and the shared tier is refused.
        json!({ "method": "repositories/register", "scope": "tenant", "tenant": ORG_A,
                "params": { "requestId": "register-unnamed", "plugin": "reader", "url": url } }),
        json!({ "method": "repositories/register", "scope": "shared",
                "params": { "requestId": "register-shared", "plugin": "reader", "url": url } }),
        query(
            "bad-relation",
            "tenant",
            Some(ORG_A),
            "reader",
            url,
            json!([{ "kind": "merge-base", "a": "main", "b": "feature" }]),
        ),
    ];
    let expected = lines.len() - 2;
    let results = serve_until_answered(&root, &lines, expected).await;
    assert_eq!(
        results.len(),
        expected,
        "one answer per query: {results:#?}"
    );

    // Nothing the model keeps beyond what the capability shows leaks into
    // any answer: no mirror or forge path, no credential.
    let everything = serde_json::to_string(&results).unwrap();
    assert!(
        !everything.contains(&root.display().to_string()),
        "{everything}"
    );
    assert!(!everything.contains("s3cret-token"), "{everything}");

    // Each tenant's query answers its own organization's tips.
    let remote = |request: &str| -> Value {
        let params = &results[request]["params"];
        assert_eq!(params["canonical"], CANONICAL, "{request}: {params}");
        let remotes = params["remotes"].as_array().unwrap_or_else(|| panic!("{request}: {params}"));
        assert_eq!(remotes.len(), 1, "{request}: one remote of the form");
        remotes[0].clone()
    };
    let a = remote("a-widget");
    let b = remote("b-widget");
    assert_eq!(
        results["a-widget"]["tenant"], ORG_A,
        "tagged with the tenant that asked"
    );
    assert_eq!(results["b-widget"]["tenant"], ORG_B);
    assert_eq!(results["a-widget"]["params"]["plugin"], "reader");
    assert_eq!(results["a-widget"]["params"]["fetched"], true);
    assert_eq!(a["branches"], json!({ "main": c1 }));
    assert_eq!(b["branches"], json!({ "main": c2, "feature": c3 }));
    for (remote, tip) in [(&a, &c1), (&b, &c2)] {
        assert_eq!(remote["state"], "ok");
        assert_eq!(remote["defaultBranch"], "main");
        assert_eq!(&remote["defaultTip"], tip);
        assert!(remote["error"].is_null());
        assert!(
            chrono::DateTime::parse_from_rfc3339(remote["confirmedAt"].as_str().unwrap()).is_ok(),
            "{remote}"
        );
        let keys: BTreeSet<&str> = remote.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            BTreeSet::from([
                "branches",
                "confirmedAt",
                "defaultBranch",
                "defaultTip",
                "relations",
                "state"
            ]),
            "only the model's facts"
        );
    }

    // The relations, in the order asked, each answered in that tenant's
    // mirror. An unknown commit or branch answers unknown, never false.
    let rel = |remote: &Value, i: usize| remote["relations"][i].clone();
    let unknown = |r: Value| {
        assert_eq!(r["known"], false, "{r}");
        assert!(
            r["ahead"].is_null() && r["behind"].is_null() && r["contains"].is_null(),
            "{r}"
        );
    };
    // main...c2: A's mirror lacks c2; B's main is c2.
    unknown(rel(&a, 0));
    assert_eq!(rel(&b, 0)["ahead"], 0);
    assert_eq!(rel(&b, 0)["behind"], 0);
    assert_eq!(rel(&b, 0)["a"], "main", "echoes what was asked");
    // c1 is in both mains.
    assert_eq!(rel(&a, 1)["contains"], true);
    assert_eq!(rel(&b, 1)["contains"], true);
    // Does c1 contain main? A's main is c1 (a commit contains itself); B's is
    // c2, a descendant: a known "no".
    assert_eq!(rel(&a, 2)["contains"], true);
    assert_eq!(rel(&b, 2)["known"], true);
    assert_eq!(rel(&b, 2)["contains"], false);
    // A branch neither model has.
    unknown(rel(&a, 3));
    unknown(rel(&b, 3));
    // `feature` exists in B's model only.
    unknown(rel(&a, 4));
    assert_eq!(
        (rel(&b, 4)["ahead"].clone(), rel(&b, 4)["behind"].clone()),
        (json!(1), json!(0))
    );
    // A revision expression is neither a branch nor a commit id: it never
    // reaches Git, and answers unknown.
    unknown(rel(&a, 5));
    unknown(rel(&b, 5));

    // The failed remote: its state and its error without user info, and not
    // fetched yet; organization B's model has no such remote.
    let gone = &results["a-gone"]["params"];
    assert_eq!(gone["fetched"], false, "{gone}");
    let gone_remote = &gone["remotes"][0];
    assert_eq!(gone_remote["state"], gone_state.as_str());
    assert!(gone_remote["error"].is_string(), "{gone_remote}");
    assert!(gone_remote["confirmedAt"].is_null());
    assert_eq!(gone_remote["branches"], json!({}));
    assert_eq!(results["b-gone"]["params"]["remotes"], json!([]));
    assert_eq!(results["b-gone"]["params"]["fetched"], false);

    // A URL no model holds: not fetched yet, which is not an empty
    // repository and not an error.
    let never = &results["never"]["params"];
    assert_eq!(never["canonical"], "forge.test/acme/never");
    assert_eq!(never["fetched"], false);
    assert_eq!(never["remotes"], json!([]));
    assert!(never["error"].is_null());

    // Refusals, each with its code and no remotes.
    let code = |request: &str| {
        let params = &results[request]["params"];
        assert!(params["remotes"].is_null(), "{request}: {params}");
        params["error"]["code"]
            .as_str()
            .unwrap_or_else(|| panic!("{request}: {params}"))
            .to_string()
    };
    assert_eq!(
        code("not-granted"),
        "not-granted",
        "sessions.read and data.read imply nothing"
    );
    assert_eq!(
        code("not-enabled"),
        "not-granted",
        "a plugin B has not enabled"
    );
    assert_eq!(
        code("stranger"),
        "not-granted",
        "a plugin no tenant enabled"
    );
    assert_eq!(code("shared"), "shared-tier");
    assert_eq!(
        code("local-path"),
        "invalid",
        "a URL with no canonical form"
    );
    assert_eq!(code("bad-relation"), "invalid");
    assert_eq!(
        code("register-unnamed"),
        "not-named",
        "its options name no repository"
    );
    assert_eq!(code("register-shared"), "shared-tier");

    // Where no fetcher runs, repository state is unavailable, not empty.
    let query: RepositoriesQueryParams = serde_json::from_value(json!({
        "requestId": "r", "plugin": "reader", "url": url,
    }))
    .unwrap();
    let none = answer(None, ORG_A, CANONICAL, &query).await;
    assert!(none.remotes.is_none());
    assert_eq!(none.error.expect("refused").code, "unavailable");
}

/// The host's enablement file, which holds each tenant's option values for
/// its plugins as the supervised host reads them (`plugin_tenancy`): the
/// options the interest registrations are checked against.
fn write_options(path: &Path, options: Value) {
    let file = json!({
        "tenants": { ORG_A: ["watcher", "unwatched"], ORG_B: ["watcher"] },
        "options": options,
    });
    std::fs::write(path, serde_json::to_vec_pretty(&file).unwrap()).expect("enablement file");
}

/// Register `url` for `plugin` of `tenant` the way the supervisor does:
/// decided against the `hello` grants, then registered.
async fn register_url(
    service: &Arc<FetcherService>,
    grants: &RepositoriesGrants,
    scope: &str,
    tenant: Option<&str>,
    plugin: &str,
    url: &str,
) -> Result<String, (String, String)> {
    let params = json!({ "requestId": "r", "plugin": plugin, "url": url });
    let result = match decide_register(Some(scope), tenant, &params, grants) {
        RegisterDecision::Register {
            tenant,
            org,
            canonical,
            request,
            decls,
        } => {
            register(
                Some(Arc::clone(service)),
                &tenant,
                &org,
                &canonical,
                &request,
                &decls,
            )
            .await
        }
        RegisterDecision::Refuse { result, .. } => result,
        RegisterDecision::Drop => panic!("dropped"),
    };
    match (result.canonical, result.error) {
        (Some(canonical), None) => Ok(canonical),
        (None, Some(error)) => Err((error.code, error.message)),
        other => panic!("exactly one of canonical and error: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_registers_interest_only_in_repositories_its_options_name_up_to_200() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("root");
    let forge = Forge::new(&root);
    let work = forge.repository("widget");
    let tip = forge.commit(&work, "one", "main");
    // Every other forge.test repository routes nowhere, so no round of one
    // ever reaches a network.
    forge.route(
        "https://forge.test/acme/",
        Path::new("/nonexistent-rsf-m3-test/"),
    );

    let db = Arc::new(
        Database::open_sqlite_path(&root.join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("database"),
    );
    let mut settings = FetcherSettings::daemon(root.join("scratch"));
    settings.base_environment = Some(environment(&forge));
    settings.low_priority = false;
    let fetcher = Arc::new(RepositoryFetcher::new(
        Arc::clone(&db),
        Arc::new(DaemonMirrors::new(root.join("mirrors"), MirrorFilter::None)),
        settings,
    ));
    let service = service_of(&db, &fetcher);
    register_plugin_repositories_service(&service);

    // The plugin's options: `repos` is marked `format: repository-url`;
    // `notes` holds URLs too, but is not marked.
    let manifest = json!({
        "id": "watcher", "version": "1",
        "capabilities": { "repositories": ["read"] },
        "options": [
            { "key": "repos", "type": "json", "schema": {
                "type": "array", "items": { "type": "string", "format": "repository-url" } } },
            { "key": "notes", "type": "json", "schema": {
                "type": "array", "items": { "type": "string" } } },
        ],
    });
    let unwatched =
        json!({ "id": "unwatched", "version": "1", "capabilities": { "sessions": ["read"] } });
    let mut grants = RepositoriesGrants::default();
    for (tenant, plugins) in [
        (ORG_A, json!([manifest, unwatched])),
        (ORG_B, json!([manifest])),
    ] {
        let hello: HelloParams =
            serde_json::from_value(json!({ "protocol": "1.7", "plugins": plugins })).unwrap();
        grants.record_hello(tenant, &hello);
    }
    let widget = "https://forge.test/acme/widget.git";
    let many: Vec<String> =
        (0..200).map(|i| format!("https://forge.test/acme/r{i:03}.git")).collect();
    let enablement = root.join("enablement.json");
    let options_a = |with_widget: bool| {
        let mut repos: Vec<String> = many.clone();
        if with_widget {
            repos.insert(0, widget.to_string());
        }
        json!({ "repos": repos, "notes": ["https://forge.test/acme/notes.git"] })
    };
    write_options(
        &enablement,
        json!({ ORG_A: { "watcher": options_a(true) },
                ORG_B: { "watcher": { "repos": [many[0].clone()] } } }),
    );
    // nextest runs each test in its own process, so this env var is the test's own.
    std::env::set_var("AH_PLUGIN_HOST_ENABLEMENT_FILE", &enablement);

    // A URL the options name joins the set and is fetched in the next pass.
    assert_eq!(
        register_url(&service, &grants, "tenant", Some(ORG_A), "watcher", widget).await,
        Ok("forge.test/acme/widget".to_string())
    );
    assert_eq!(
        service.pass().await.expect("pass"),
        1,
        "the one registered repository is due"
    );
    assert!(
        service.settle(Duration::from_secs(60)).await,
        "the pass's rounds finished"
    );
    let model = fetcher
        .state(ORG_A)
        .by_canonical("forge.test/acme/widget")
        .await
        .expect("model");
    assert_eq!(model.len(), 1);
    assert_eq!(model[0].state, RemoteState::Ok, "{model:?}");
    assert_eq!(model[0].default_tip.as_deref(), Some(tip.as_str()));
    let live = |org: &'static str| {
        let fetcher = Arc::clone(&fetcher);
        async move {
            fetcher
                .live_interests_of(org, "plugin-watcher")
                .await
                .expect("interests")
                .into_iter()
                .map(|i| i.interest_key)
                .collect::<BTreeSet<String>>()
        }
    };
    assert_eq!(
        live(ORG_A).await,
        BTreeSet::from(["forge.test/acme/widget".to_string()])
    );

    // A URL the options do not name, or name only in an unmarked field, is
    // refused; so is a plugin without the grant and the shared tier.
    for url in [
        "https://forge.test/acme/nowhere.git",
        "https://forge.test/acme/notes.git",
    ] {
        let refused = register_url(&service, &grants, "tenant", Some(ORG_A), "watcher", url).await;
        assert_eq!(
            refused.map_err(|e| e.0),
            Err("not-named".to_string()),
            "{url}"
        );
    }
    let code = |r: Result<String, (String, String)>| r.map_err(|e| e.0).unwrap_err();
    assert_eq!(
        code(
            register_url(
                &service,
                &grants,
                "tenant",
                Some(ORG_A),
                "unwatched",
                widget
            )
            .await
        ),
        "not-granted"
    );
    assert_eq!(
        code(register_url(&service, &grants, "tenant", Some(ORG_B), "stranger", widget).await),
        "not-granted"
    );
    assert_eq!(
        code(register_url(&service, &grants, "shared", None, "watcher", widget).await),
        "shared-tier"
    );
    assert_eq!(
        code(
            register_url(
                &service,
                &grants,
                "tenant",
                Some(ORG_A),
                "watcher",
                "/srv/r.git"
            )
            .await
        ),
        "invalid"
    );

    // Up to 200 per plugin per tenant: 199 more fit, the 201st is refused
    // naming the limit, and the first 200 stay live. Renewing one held is
    // not a new one.
    for url in &many[..199] {
        register_url(&service, &grants, "tenant", Some(ORG_A), "watcher", url)
            .await
            .unwrap_or_else(|e| panic!("{url}: {e:?}"));
    }
    let over = register_url(
        &service,
        &grants,
        "tenant",
        Some(ORG_A),
        "watcher",
        &many[199],
    )
    .await;
    let (over_code, over_message) = over.expect_err("the 201st is refused");
    assert_eq!(over_code, "limit");
    assert!(
        over_message.contains("200"),
        "names the limit: {over_message}"
    );
    assert_eq!(live(ORG_A).await.len(), 200, "the first 200 stay live");
    assert!(
        register_url(&service, &grants, "tenant", Some(ORG_A), "watcher", widget)
            .await
            .is_ok()
    );

    // The cap counts per tenant: tenant A at 200 does not stop tenant B.
    assert_eq!(
        register_url(
            &service,
            &grants,
            "tenant",
            Some(ORG_B),
            "watcher",
            &many[0]
        )
        .await,
        Ok("forge.test/acme/r000".to_string())
    );
    assert_eq!(live(ORG_B).await.len(), 1);

    // Dropping a URL from the options releases its interest at the next
    // reconciliation (a configuration reload runs one, and so does the
    // periodic renewal); the others are renewed, and the freed place takes
    // the one refused before.
    write_options(
        &enablement,
        json!({ ORG_A: { "watcher": options_a(false) },
                ORG_B: { "watcher": { "repos": [many[0].clone()] } } }),
    );
    let reconciled = reconcile_plugin_interests().await;
    assert_eq!(reconciled.released, 1, "{reconciled:?}");
    assert_eq!(
        reconciled.renewed, 200,
        "199 of A and 1 of B: {reconciled:?}"
    );
    let held = live(ORG_A).await;
    assert_eq!(held.len(), 199);
    assert!(!held.contains("forge.test/acme/widget"));
    assert!(
        register_url(
            &service,
            &grants,
            "tenant",
            Some(ORG_A),
            "watcher",
            &many[199]
        )
        .await
        .is_ok()
    );
    assert_eq!(live(ORG_A).await.len(), 200);
}

// ---------------------------------------------------------------------------
// Protocol 1.8 (RSF-M4): the branch prefix, compare and change notices.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_prefix_query_lists_only_the_matching_branches() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("root");
    let forge = Forge::new(&root);
    let (_, tips) = promotion_forge(&forge);
    let (db, fetcher) = real_fetcher(&root, &forge, &[]).await;
    let url = "https://forge.test/acme/widget.git";
    assert_eq!(
        fetch(&fetcher, ORG_A, CANONICAL, url).await,
        RemoteState::Ok
    );
    let service = service_of(&db, &fetcher);
    register_plugin_repositories_service(&service);

    let prefixed = |id: &str, prefix: &str| {
        json!({ "method": "repositories/query", "scope": "tenant", "tenant": ORG_A,
                "params": { "requestId": id, "plugin": "reader", "url": url, "branchPrefix": prefix } })
    };
    let lines = [
        reader_hello(ORG_A),
        prefixed("to-dev", "agents-to-dev-"),
        prefixed("agents", "agents"),
        prefixed("nothing", "release/"),
        prefixed("too-long", &"a".repeat(256)),
        query("all", "tenant", Some(ORG_A), "reader", url, json!([])),
    ];
    let results = serve_until_answered(&root, &lines, lines.len() - 1).await;
    let branches = |id: &str| -> Value {
        let params = &results[id]["params"];
        assert_eq!(params["fetched"], true, "{id}: {params}");
        assert_eq!(
            params["remotes"].as_array().map(Vec::len),
            Some(1),
            "{id}: {params}"
        );
        assert!(params["remotes"][0]["branchesTruncated"].is_null(), "{id}");
        params["remotes"][0]["branches"].clone()
    };
    assert_eq!(
        branches("to-dev"),
        json!({ "agents-to-dev-a": tips["agents-to-dev-a"], "agents-to-dev-b": tips["agents-to-dev-b"] })
    );
    assert_eq!(
        branches("agents"),
        json!({ "agents": tips["agents"], "agents-to-dev-a": tips["agents-to-dev-a"],
                "agents-to-dev-b": tips["agents-to-dev-b"] }),
        "a prefix is a prefix of the name, not a path component"
    );
    // A prefix matching nothing lists none, and the repository is still
    // fetched: an empty list is not "not fetched yet".
    assert_eq!(branches("nothing"), json!({}));
    assert_eq!(
        results["nothing"]["params"]["remotes"][0]["defaultTip"], tips["main"],
        "the rest of the remote is answered as without a prefix"
    );
    assert_eq!(
        results["too-long"]["params"]["error"]["code"], "invalid",
        "a prefix over 255 bytes"
    );
    // Without a prefix, the answer is 1.7's: every branch.
    assert_eq!(
        branches("all").as_object().map(|b| b.len()),
        Some(4),
        "{}",
        results["all"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn compare_answers_what_git_answers_and_runs_no_plugin_revision() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("root");
    let forge = Forge::new(&root);
    let (bare, tips) = promotion_forge(&forge);
    // Every Git command the fetcher runs, the mirror reader's among them, is
    // traced here (https://git-scm.com/docs/git#Documentation/git.txt-GITTRACE).
    let trace = root.join("git-trace.log");
    let (db, fetcher) = real_fetcher(&root, &forge, &[("GIT_TRACE", &trace)]).await;
    let url = "https://forge.test/acme/widget.git";
    assert_eq!(
        fetch(&fetcher, ORG_A, CANONICAL, url).await,
        RemoteState::Ok
    );
    let service = service_of(&db, &fetcher);
    register_plugin_repositories_service(&service);
    std::fs::write(&trace, "").expect("trace from here on");

    // A full commit id the mirror does not hold, and revisions that are
    // neither a branch of the model nor a full commit id.
    let absent = "0123456789abcdef0123456789abcdef01234567";
    let compare = |id: &str, tenant: Option<&str>, scope: &str, plugin: &str, extra: Value| {
        let mut params = json!({ "requestId": id, "plugin": plugin, "url": url, "base": "main" });
        params.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        json!({ "method": "repositories/compare", "scope": scope, "tenant": tenant, "params": params })
    };
    let a = Some(ORG_A);
    let lines = [
        reader_hello(ORG_A),
        hello(
            ORG_B,
            json!([{ "id": "reader", "version": "1", "capabilities": { "repositories": ["read"] } },
                   { "id": "sessions-only", "version": "1", "capabilities": { "sessions": ["read"] } }]),
        ),
        compare(
            "by-prefix",
            a,
            "tenant",
            "reader",
            json!({ "branchPrefix": "agents-to-dev-" }),
        ),
        compare(
            "by-list",
            a,
            "tenant",
            "reader",
            json!({ "heads": ["agents-to-dev-b", "agents-to-dev-a", "no-such-branch", "main~1",
                              tips["first"], absent] }),
        ),
        compare(
            "base-expression",
            a,
            "tenant",
            "reader",
            json!({ "base": "main~1", "heads": ["agents-to-dev-a"] }),
        ),
        compare(
            "both",
            a,
            "tenant",
            "reader",
            json!({ "heads": ["agents"], "branchPrefix": "agents" }),
        ),
        compare("neither", a, "tenant", "reader", json!({})),
        compare(
            "too-many",
            a,
            "tenant",
            "reader",
            json!({ "heads": vec!["agents"; 65] }),
        ),
        compare(
            "other-tenant",
            Some(ORG_B),
            "tenant",
            "reader",
            json!({ "branchPrefix": "agents-to-dev-" }),
        ),
        compare(
            "ungranted",
            Some(ORG_B),
            "tenant",
            "sessions-only",
            json!({ "branchPrefix": "agents-to-dev-" }),
        ),
        compare(
            "shared",
            None,
            "shared",
            "reader",
            json!({ "branchPrefix": "agents-to-dev-" }),
        ),
    ];
    let results = serve_until_answered(&root, &lines, lines.len() - 2).await;

    // What Git itself answers, run on the remote.
    let counts = |head: &str| -> (u64, u64) {
        let text = forge.git(
            &bare,
            &[
                "rev-list",
                "--left-right",
                "--count",
                &format!("{head}...main"),
            ],
        );
        let mut n = text.split_whitespace().map(|n| n.parse::<u64>().unwrap());
        (n.next().unwrap(), n.next().unwrap())
    };
    let committed = |head: &str| forge.git(&bare, &["log", "-1", "--format=%cI", head]);
    let expected = |head: &str, rev: &str| {
        let (ahead, behind) = counts(rev);
        json!({ "head": head, "known": true, "ahead": ahead, "behind": behind,
                "committedAt": committed(rev) })
    };
    let unknown = |head: &str| json!({ "head": head, "known": false });
    let remote = |id: &str| -> Value {
        let params = &results[id]["params"];
        assert_eq!(params["canonical"], CANONICAL, "{id}: {params}");
        assert_eq!(params["fetched"], true, "{id}: {params}");
        assert_eq!(
            params["remotes"].as_array().map(Vec::len),
            Some(1),
            "{id}: {params}"
        );
        params["remotes"][0].clone()
    };
    assert_eq!(results["by-prefix"]["tenant"], ORG_A);
    assert_eq!(
        remote("by-prefix"),
        json!({ "baseTip": tips["main"], "heads": [
            expected("agents-to-dev-a", "agents-to-dev-a"),
            expected("agents-to-dev-b", "agents-to-dev-b"),
        ] })
    );
    // The fixture is not degenerate: one head is behind and one ahead.
    assert_eq!(counts("agents-to-dev-a"), (1, 1));
    assert_eq!(counts("agents-to-dev-b"), (2, 0));
    assert_eq!(
        remote("by-list"),
        json!({ "baseTip": tips["main"], "heads": [
            expected("agents-to-dev-b", "agents-to-dev-b"),
            expected("agents-to-dev-a", "agents-to-dev-a"),
            unknown("no-such-branch"),
            unknown("main~1"),
            expected(&tips["first"], &tips["first"]),
            unknown(absent),
        ] }),
        "in the order asked; an unknown branch, an expression and a commit the mirror lacks \
         answer unknown"
    );
    assert_eq!(
        remote("base-expression"),
        json!({ "heads": [unknown("agents-to-dev-a")] }),
        "a base that is not a branch or a commit id resolves to nothing"
    );
    let code = |id: &str| {
        let params = &results[id]["params"];
        assert!(params["remotes"].is_null(), "{id}: {params}");
        params["error"]["code"]
            .as_str()
            .unwrap_or_else(|| panic!("{id}: {params}"))
            .to_string()
    };
    assert_eq!(code("both"), "invalid");
    assert_eq!(code("neither"), "invalid");
    assert_eq!(code("too-many"), "invalid", "65 heads");
    assert_eq!(code("ungranted"), "not-granted");
    assert_eq!(code("shared"), "shared-tier");
    // Tenant B's model does not hold the repository: B's plugin reads B's
    // model only, never A's.
    let other = &results["other-tenant"]["params"];
    assert_eq!(results["other-tenant"]["tenant"], ORG_B);
    assert_eq!(other["fetched"], false, "{other}");
    assert_eq!(other["remotes"], json!([]));

    // Git ran the comparisons, and no revision a plugin wrote reached it.
    let traced = std::fs::read_to_string(&trace).expect("trace");
    assert!(traced.contains("rev-list --left-right --count"), "{traced}");
    for never in ["main~1", "no-such-branch", "agents-to-dev-", " main"] {
        assert!(!traced.contains(never), "{never:?} reached Git: {traced}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_reaches_the_interested_plugin_once_as_repositories_changed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("root");
    let forge = Forge::new(&root);
    let work = forge.repository("widget");
    let c1 = forge.commit(&work, "one", "main");
    let (db, fetcher) = real_fetcher(&root, &forge, &[]).await;
    let url = "https://forge.test/acme/widget.git";
    // Both organizations hold the repository, fetched before any interest.
    for org in [ORG_A, ORG_B] {
        assert_eq!(fetch(&fetcher, org, CANONICAL, url).await, RemoteState::Ok);
    }
    let service = service_of(&db, &fetcher);
    register_plugin_repositories_service(&service);
    // `watcher` holds interest in the repository for both tenants (as its
    // registration through the capability leaves it); `lurker`, granted in
    // tenant A too, holds none.
    let remote_id = RemoteKey::Canonical(CANONICAL.to_string()).remote_id();
    for org in [ORG_A, ORG_B] {
        service
            .register_interest(
                org,
                &remote_id,
                "plugin-watcher",
                CANONICAL,
                Duration::from_secs(3600),
            )
            .await
            .expect("interest");
    }
    let granted = |ids: &[&str]| -> Value {
        ids.iter()
            .map(|id| json!({ "id": id, "version": "1", "capabilities": { "repositories": ["read"] } }))
            .collect()
    };
    let lines = [
        hello(ORG_A, granted(&["watcher", "lurker"])),
        hello(ORG_B, granted(&["watcher"])),
        // Answered after the `hello`s are recorded: the test waits for it.
        query(
            "handshaken",
            "tenant",
            Some(ORG_A),
            "watcher",
            url,
            json!([]),
        ),
    ];
    let (sup, capture) = stand_in_host(&root, "notices", &lines);
    let sup = Arc::new(sup);
    register_host_supervisor(&sup);
    let notices = spawn_change_notices(&fetcher);
    wait_for("the host's handshake", || {
        answers(&capture).contains_key("handshaken")
    })
    .await;

    // A push, then organization A's next round.
    let c2 = forge.commit(&work, "two", "main");
    let report = fetcher.run_round(ORG_A, &remote_id).await.expect("round");
    assert!(
        matches!(report, RoundReport::Recorded { fetched: true, .. }),
        "{report:?}"
    );
    let changed = || -> Vec<Value> {
        captured(&capture)
            .into_iter()
            .filter(|l| l["method"] == "repositories/changed")
            .collect()
    };
    wait_for("a repositories/changed line", || !changed().is_empty()).await;
    // A round that finds nothing new sends nothing; give a stray notice time
    // to arrive before counting.
    fetcher.run_round(ORG_A, &remote_id).await.expect("quiet round");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let changed = changed();
    notices.abort();
    sup.shutdown().await;

    assert_eq!(changed.len(), 1, "exactly one notice: {changed:#?}");
    let notice = &changed[0];
    assert_eq!(
        notice["tenant"], ORG_A,
        "only the tenant whose model changed: {notice}"
    );
    let params = &notice["params"];
    assert_eq!(
        params["plugin"], "watcher",
        "only the plugin holding interest: {notice}"
    );
    assert_eq!(params["canonical"], CANONICAL);
    assert_eq!(
        params["branches"],
        json!([{ "name": "main", "old": c1, "new": c2 }]),
        "the moved branch with its old and new tips"
    );
    assert_eq!(params["defaultChanged"], true, "main is the default branch");
    let model = fetcher.state(ORG_A).remote(&remote_id).await.expect("model").expect("remote");
    assert_eq!(params["generation"], model.generation);
    assert!(
        params["state"].is_null(),
        "the model changed, not only the state"
    );
}
