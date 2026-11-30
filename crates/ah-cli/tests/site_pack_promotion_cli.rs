// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

//! `ah extensions site-pack promote|publish|history` (`specs/Extensions.md`
//! § "Promotion and publication", SITE-AREQ2), milestone SP2 of
//! `milestones/2026-11-17-Site-Packs.milestones.org`.
//!
//! `site_pack_cli_promotes_and_publishes_only_after_approval` drives the real
//! `ah` binary over a workspace pack in a scratch workspace's `tools/`, with
//! the daemon's database and `AH_HOME` under a temporary directory:
//!
//! - `ah extensions publish --org-internal` refuses the site-pack Extension;
//! - `promote` exits non-zero, raises one `site_pack_promotion` request
//!   (`org.change`) and writes nothing; after the person's approval it adds
//!   the version to `.ah/org/extensions`, and `history` shows its hash and the
//!   approval;
//! - `publish --marketplace` then exits non-zero, raises one
//!   `site_pack_publication` request (`publication.approve`) and the registry
//!   receives nothing; after the approval the registry holds the version.
//!
//! **The person's decision** is written to the request's row with the same
//! document change `POST /api/v1/approval-requests/{id}/decision` makes once
//! it has checked the person and the grant; that only a person holding the
//! kind's own grant decides it is tested in ah-rest-server's
//! `approval_requests` (`site_pack_promotion_and_publication_need_a_person_
//! with_their_own_grant`). The marketplace is a local registry directory;
//! nothing leaves the machine.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chrono::Utc;
use serde_json::{Value, json};
use tempfile::TempDir;

struct World {
    tmp: TempDir,
    home: PathBuf,
    workspace: PathBuf,
    log_path: PathBuf,
    runtime: tokio::runtime::Runtime,
}

impl World {
    fn new(test_name: &str) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let home = tmp.path().join("ah-home");
        let workspace = tmp.path().join("workspace");
        fs::create_dir_all(&home).expect("home");
        fs::create_dir_all(&workspace).expect("workspace");
        let log_dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/site-pack-promotion");
        fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{test_name}-{}.log", std::process::id()));
        fs::write(&log_path, format!("test={test_name}\n")).expect("log");
        Self {
            tmp,
            home,
            workspace,
            log_path,
            runtime: tokio::runtime::Runtime::new().expect("runtime"),
        }
    }

    fn log(&self, line: impl std::fmt::Display) {
        use std::io::Write as _;
        let mut file = fs::OpenOptions::new().append(true).open(&self.log_path).expect("log");
        writeln!(file, "{line}").expect("log line");
    }

    fn check(&self, ok: bool, message: impl std::fmt::Display) {
        if !ok {
            self.log(format!("FAILED: {message}"));
            panic!(
                "{message}\nlog={} ({} bytes)",
                self.log_path.display(),
                fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0)
            );
        }
    }

    fn database_path(&self) -> PathBuf {
        self.home.join("daemon.sqlite")
    }

    fn ah(&self, label: &str, args: &[&str]) -> Output {
        let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
            .current_dir(&self.workspace)
            .env("AH_HOME", &self.home)
            .env("AH_DAEMON_DB_PATH", self.database_path())
            .env("TMPDIR", self.tmp.path())
            .env("USER", "org-publisher")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_SESSION_TOKEN")
            .env_remove("AH_TENANT_ID")
            .args(args)
            .output()
            .expect("run ah");
        self.log(format!(
            "== {label}: ah {}\nstatus={:?}\nstdout={}\nstderr={}",
            args.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        output
    }

    fn json(&self, output: &Output) -> Value {
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            self.check(false, format!("stdout is not JSON: {error}"));
            unreachable!()
        })
    }

    fn write_pack(&self) -> PathBuf {
        let dir = self.workspace.join("tools/shop-tools");
        fs::create_dir_all(dir.join("scripts")).unwrap();
        fs::create_dir_all(dir.join("fixtures/shop")).unwrap();
        fs::write(
            dir.join("extension.toml"),
            r#"name = "shop-tools"
version = "1.0.0"
description = "Site tools for the example shop, written by an agent."

[[site_packs]]
name = "shop"
class = "dealer-shop"
domains = ["shop.example"]
login = "none"
terms_posture = "allows-reading"
fixtures = ["fixtures/shop"]
health_check = { script = "search", url = "https://shop.example/" }

[[site_packs.scripts]]
name = "search"
path = "scripts/search.js"
"#,
        )
        .unwrap();
        fs::write(dir.join("scripts/search.js"), "return document.title;\n").unwrap();
        fs::write(dir.join("fixtures/shop/search.html"), "<p>results</p>").unwrap();
        dir
    }

    fn tenant() -> ah_local_db::TenantContext {
        ah_local_db::TenantContext::new(
            ah_local_db::TenantId::new(ah_local_db::DEFAULT_TENANT_ID).expect("tenant"),
        )
    }

    /// The approval request `id`'s stored document.
    fn request(&self, id: &str) -> Value {
        self.runtime.block_on(async {
            let database = ah_local_db::Database::open_sqlite_path(
                &self.database_path(),
                &ah_local_db::PoolConfig::default(),
            )
            .await
            .expect("open the daemon database");
            let tenant = Self::tenant();
            ah_local_db::LoginRequestStore::new(&database, &tenant)
                .get(ah_local_db::LoginRequestId(id.parse().expect("id")))
                .await
                .expect("read the request")
                .and_then(|row| row.approval)
                .expect("an approval request")
        })
    }

    /// A person holding `grant` approves request `id` (module docs).
    fn person_approves(&self, id: &str, grant: &str) {
        self.runtime.block_on(async {
            let database = ah_local_db::Database::open_sqlite_path(
                &self.database_path(),
                &ah_local_db::PoolConfig::default(),
            )
            .await
            .expect("open the daemon database");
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
                                "grant": grant,
                            }));
                        }
                        Ok(Some(ah_local_db::LoginStatus::Completed))
                    },
                )
                .await
                .expect("record the person's approval");
        });
    }
}

fn versions(registry: &Path) -> Vec<String> {
    ah_extensions::Registry::new(registry).versions("shop-tools")
}

#[test]
fn site_pack_cli_promotes_and_publishes_only_after_approval() {
    let world = World::new("site_pack_cli_promotes_and_publishes_only_after_approval");
    let src = world.write_pack();
    let src_arg = src.display().to_string();
    let org_set = world.workspace.join(".ah/org/extensions");
    let market = world.tmp.path().join("market.example");
    let market_arg = market.display().to_string();
    let org_arg = org_set.display().to_string();

    // The generic publish never takes a site pack into the set.
    let generic = world.ah(
        "generic publish",
        &["extensions", "publish", &src_arg, "--org-internal"],
    );
    world.check(
        !generic.status.success(),
        "the generic publish refuses a site pack",
    );
    world.check(
        String::from_utf8_lossy(&generic.stderr).contains("site-pack promote"),
        "the refusal names `site-pack promote`",
    );
    world.check(versions(&org_set).is_empty(), "nothing in the set");

    // Unreviewed: refused, one org.change request.
    let promote_args = [
        "extensions",
        "--json",
        "site-pack",
        "promote",
        &src_arg,
        "--org-set",
        &org_arg,
    ];
    let first = world.ah("promote, unreviewed", &promote_args);
    world.check(
        !first.status.success(),
        "an unreviewed promotion exits non-zero",
    );
    let refusal = world.json(&first);
    world.check(
        refusal["code"] == "SITE_PACK_UNAPPROVED",
        format!("the refusal code: {refusal}"),
    );
    let promotion_id = refusal["approvalRequests"][0].as_str().expect("a request").to_string();
    let request = world.request(&promotion_id);
    world.check(
        request["step"]["kind"] == "site_pack_promotion" && request["category"] == "org.change",
        format!("a promotion request under org.change: {request}"),
    );
    world.check(
        versions(&org_set).is_empty(),
        "nothing in the set before the approval",
    );

    world.person_approves(&promotion_id, "org.change");
    let promoted = world.ah("promote, approved", &promote_args);
    world.check(promoted.status.success(), "the approved promotion succeeds");
    world.check(
        versions(&org_set) == vec!["1.0.0".to_string()],
        "the set holds the version",
    );
    let history = world.ah(
        "history",
        &[
            "extensions",
            "--json",
            "site-pack",
            "history",
            "shop-tools",
            "--org-set",
            &org_arg,
        ],
    );
    world.check(history.status.success(), "history succeeds");
    let history = world.json(&history);
    world.check(
        history.as_array().map(Vec::len) == Some(1)
            && history[0]["approvalRequest"] == promotion_id.as_str()
            && history[0]["approvedBy"] == "fixture-person"
            && history[0]["packHash"] == request["step"]["details"][1]["value"],
        format!("the history names the version, its hash and approval: {history}"),
    );

    // Publication: one publication.approve request, nothing sent until it is
    // approved.
    let publish_args = [
        "extensions",
        "--json",
        "site-pack",
        "publish",
        &src_arg,
        "--marketplace",
        &market_arg,
        "--org-set",
        &org_arg,
    ];
    let waiting = world.ah("publish, unapproved", &publish_args);
    world.check(
        !waiting.status.success(),
        "an unapproved publication exits non-zero",
    );
    let refusal = world.json(&waiting);
    let publication_id = refusal["approvalRequests"][0].as_str().expect("a request").to_string();
    let request = world.request(&publication_id);
    world.check(
        request["step"]["kind"] == "site_pack_publication"
            && request["category"] == "publication.approve",
        format!("a publication request under publication.approve: {request}"),
    );
    world.check(
        versions(&market).is_empty(),
        "the registry received nothing",
    );

    world.person_approves(&publication_id, "publication.approve");
    let published = world.ah("publish, approved", &publish_args);
    world.check(
        published.status.success(),
        "the approved publication succeeds",
    );
    world.check(
        versions(&market) == vec!["1.0.0".to_string()],
        "the registry holds the version",
    );
}
