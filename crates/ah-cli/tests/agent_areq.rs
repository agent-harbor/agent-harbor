// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent areq propose` end to end (FM15 of
//! `milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org`;
//! `specs/Manager-Agent.md` FM-AREQ41, FM-AREQ43, FM-AREQ50;
//! `specs/CLI/manager.md`).
//!
//! The real `ah` binary writes a proposal as a Manager session does, into a
//! real git repository with a real bare remote. A second checkout of that
//! remote, which only sees what was pushed, is the workspace of a real REST
//! server ([`RestHarness`]), so "in `GET /api/v1/areqs`" means the proposal
//! left the proposing checkout.
//!
//! Two stand-ins, both because the real thing would act outside the test:
//!
//! - `scripts/land_queue.py` only records its arguments. The real script
//!   registers the branch with the workspace's landing queue on the
//!   operator's hub; `ah` still pushes the branch itself, which is what the
//!   test observes.
//! - The session's capability token is a fixed string. The daemon derives
//!   from it which session is calling, and `ah` refuses a mutating command
//!   without one (`require_manager_session`); no daemon is asked here, so
//!   the token is never checked. The REST server reads the workspace
//!   directly, as the daemon's ledger does.
//!
//! Not covered here: another session's *review record* citing the proposal
//! (`roles/reviewer` prompts read it from the ledger this test checks).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use ah_areq_ledger::source::RepoRoles;
use ah_process_output::ReliableOutput;
use ah_rest_server::ServerConfig;
use ah_rest_server::areq_ledger::{AreqLedgerService, AreqLedgerSettings};
use ah_rest_server::data_auth::{SESSION_TOKEN_ENV, SESSION_URL_ENV};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use serde_json::Value;

/// The landing-queue handle `ah` passes to the queue script.
const QUEUE_HANDLE: &str = "host:ux-ledger@agent-upgrades";

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Make `repo` commit without the developer's identity, signing or hooks.
fn configure(repo: &Path) {
    for (key, value) in [
        ("user.email", "fixture@example.invalid"),
        ("user.name", "Fixture"),
        ("commit.gpgsign", "false"),
        ("core.hooksPath", "/dev/null"),
    ] {
        git(repo, &["config", key, value]);
    }
}

/// Two workspaces over one bare remote: `proposer/product`, where the Manager
/// runs `ah`, and `reader/product`, which the REST server reads.
struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let remote = dir.path().join("product.git");
        git(
            dir.path(),
            &["init", "-q", "--bare", remote.to_str().unwrap()],
        );

        let repo = dir.path().join("proposer/product");
        std::fs::create_dir_all(repo.join("specs")).unwrap();
        std::fs::create_dir_all(repo.join("scripts")).unwrap();
        git(&repo, &["init", "-q", "-b", "dev"]);
        configure(&repo);
        std::fs::write(
            repo.join("specs/Product.md"),
            "# P\n\n### P-AREQ1: Ledger works\n\nText.\n",
        )
        .unwrap();
        // The stand-in queue script (see the header): records its arguments.
        let queue_log = dir.path().join("land-queue.args");
        std::fs::write(
            repo.join("scripts/land_queue.py"),
            format!(
                "import sys\nopen({:?}, 'a').write(' '.join(sys.argv[1:]) + '\\n')\n",
                queue_log.to_str().unwrap()
            ),
        )
        .unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        git(&repo, &["branch", "agents"]);
        git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "origin", "dev", "agents"]);
        git(&repo, &["fetch", "-q", "origin"]);

        let reader = dir.path().join("reader/product");
        std::fs::create_dir_all(reader.parent().unwrap()).unwrap();
        git(
            dir.path(),
            &[
                "clone",
                "-q",
                remote.to_str().unwrap(),
                reader.to_str().unwrap(),
            ],
        );
        configure(&reader);
        Self { dir }
    }

    fn proposer(&self) -> PathBuf {
        self.dir.path().join("proposer")
    }

    fn reader(&self) -> PathBuf {
        self.dir.path().join("reader")
    }

    fn queue_args(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("land-queue.args")).unwrap_or_default()
    }

    /// `ah agent areq <args>` against the proposing workspace, as a Manager
    /// session (`session: true`) or outside any session, with the approval
    /// policy `approval` set by the trusted environment variable.
    fn ah(&self, session: bool, approval: &str, args: &[&str]) -> std::process::Output {
        let home = self.dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .args(["agent", "areq"])
            .args(args)
            .arg("--workspace-root")
            .arg(self.proposer())
            .current_dir(self.proposer())
            // No configuration, daemon or `repro` workspace of the developer's.
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_STATE_HOME", home.join(".state"))
            .env("AH_HOME", &home)
            .env("AH_AREQ_LEDGER_APPROVAL", approval)
            .env_remove("AH_AREQ_LEDGER_WORKSPACE_ROOT")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove(SESSION_URL_ENV)
            .stdin(Stdio::null());
        if session {
            command
                .env("AH_SESSION_ID", "manager-session-1")
                .env(SESSION_TOKEN_ENV, "fixture-capability-token")
                .env("AH_LAND_QUEUE_SESSION", QUEUE_HANDLE);
        } else {
            command
                .env_remove("AH_SESSION_ID")
                .env_remove(SESSION_TOKEN_ENV)
                .env_remove("AH_LAND_QUEUE_SESSION");
        }
        command.reliable_output().expect("run ah")
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The `areq/*` branches of `repo`, local and remote-tracking.
fn areq_refs(repo: &Path) -> String {
    git(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads/areq",
            "refs/remotes/origin/areq",
        ],
    )
}

async fn server_reading(workspace: &Path) -> RestHarness {
    let roles = vec![RepoRoles {
        name: "product".into(),
        path: workspace.join("product"),
        mainline: "dev".into(),
        unstable: Some("agents".into()),
        has_latest: false,
    }];
    let config = ServerConfig {
        areq_ledger: AreqLedgerService::with_roles(
            AreqLedgerSettings {
                workspace_root: Some(workspace.to_path_buf()),
                ..Default::default()
            },
            roles,
        ),
        bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
        api_key: None,
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("valid ACP bind addr"),
            ..Default::default()
        },
        ..ServerConfig::default()
    };
    RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await
}

#[tokio::test(flavor = "multi_thread")]
async fn ah_agent_areq_propose_appears_globally() {
    let fx = Fixture::new();
    let propose = |status: &str, title: &str| -> Vec<String> {
        vec![
            "propose".into(),
            "--repo".into(),
            "product".into(),
            "--spec".into(),
            "specs/Product.md".into(),
            "--title".into(),
            title.into(),
            "--text".into(),
            format!("{title}, as the developer asked."),
            "--origin".into(),
            format!("\"{title}, please\""),
            "--conversation".into(),
            "conv-1".into(),
            "--status".into(),
            status.into(),
        ]
    };
    // A function, not a closure: a closure cannot tie its result's lifetime
    // to its argument's.
    fn as_strs(v: &[String]) -> Vec<&str> {
        v.iter().map(String::as_str).collect()
    }

    // Outside a Manager session: refused with exit 2, nothing written.
    let args = propose("proposed", "Export the ledger");
    let refused = fx.ah(false, "judgement", &as_strs(&args));
    assert_eq!(
        refused.status.code(),
        Some(2),
        "stdout: {}\nstderr: {}",
        text(&refused.stdout),
        text(&refused.stderr)
    );
    assert!(
        text(&refused.stderr).contains("AH_SESSION_ID"),
        "the refusal names its reason: {}",
        text(&refused.stderr)
    );
    assert_eq!(areq_refs(&fx.proposer().join("product")), "");

    // Under `manual`, an agent cannot write an approved card.
    let args = propose("approved", "Export the ledger");
    let manual = fx.ah(true, "manual", &as_strs(&args));
    assert!(
        !manual.status.success(),
        "approved under manual was accepted"
    );
    assert!(
        text(&manual.stderr).contains("manual"),
        "the refusal names the policy: {}",
        text(&manual.stderr)
    );
    assert_eq!(areq_refs(&fx.proposer().join("product")), "");

    // In a Manager session: a `[status:proposed]` card on a branch off the
    // agentic mainline, registered with the queue and pushed.
    let args = propose("proposed", "Export the ledger");
    let proposed = fx.ah(true, "judgement", &as_strs(&args));
    assert!(
        proposed.status.success(),
        "stdout: {}\nstderr: {}",
        text(&proposed.stdout),
        text(&proposed.stderr)
    );
    let stdout = text(&proposed.stdout);
    assert!(stdout.contains("proposed product:P-AREQ2"), "{stdout}");
    let repo = fx.proposer().join("product");
    let branch = "areq/propose-p-areq2";
    assert_eq!(
        git(&repo, &["rev-parse", &format!("{branch}^")]),
        git(&repo, &["rev-parse", "agents"])
    );
    let card = git(&repo, &["show", &format!("{branch}:specs/Product.md")]);
    assert!(card.contains("### P-AREQ2: Export the ledger"), "{card}");
    assert!(card.contains("[status:proposed]"), "{card}");
    assert!(
        card.contains("\"Export the ledger, please\""),
        "the operator's words: {card}"
    );
    assert_eq!(
        fx.queue_args().trim(),
        format!("register --branch {branch} --session {QUEUE_HANDLE}")
    );
    assert!(
        git(
            &repo,
            &["ls-remote", "origin", &format!("refs/heads/{branch}")]
        )
        .contains(branch),
        "{branch} was not pushed"
    );

    // Global: a checkout that only fetched, served over REST.
    git(&fx.reader().join("product"), &["fetch", "-q", "origin"]);
    let server = server_reading(&fx.reader()).await;
    let ledger: Value = reqwest::get(format!(
        "{}/api/v1/areqs?stage=proposed&refresh=true",
        server.rest_url
    ))
    .await
    .expect("GET /api/v1/areqs")
    .json()
    .await
    .expect("a ledger");
    let items = ledger["items"].as_array().expect("items");
    let entry = items
        .iter()
        .find(|e| e["key"] == "product:P-AREQ2")
        .unwrap_or_else(|| panic!("the proposal is not in the served ledger: {ledger:#}"));
    assert_eq!(entry["stage"], "proposed", "{entry:#}");
    assert_eq!(entry["title"], "Export the ledger", "{entry:#}");
    assert!(
        items.iter().all(|e| e["stage"] == "proposed"),
        "stage=proposed returned another stage: {ledger:#}"
    );
    server.shutdown();
}

/// The negative control: reading the ledger is not a Manager-only command.
#[test]
fn ah_agent_areq_list_outside_a_session_reads_the_ledger() {
    let fx = Fixture::new();
    let listed = fx.ah(false, "judgement", &["list"]);
    assert!(
        listed.status.success(),
        "stdout: {}\nstderr: {}",
        text(&listed.stdout),
        text(&listed.stderr)
    );
    assert!(
        text(&listed.stdout).contains("P-AREQ1"),
        "{}",
        text(&listed.stdout)
    );
    assert_eq!(areq_refs(&fx.proposer().join("product")), "");
}
