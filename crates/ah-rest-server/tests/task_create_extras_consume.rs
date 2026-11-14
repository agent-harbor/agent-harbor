// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX13/EX14 verification: the REST task-creation seam CONSUMES the structured
//! `ExtrasRequest`.
//!
//! `verify_task_create_consumes_structured_extras_and_roles` drives the server
//! consumption seam (`ah_rest_server::extras_consume::consume_task_extras`) with:
//!
//! - an org `extensions` fragment enabling `alpha` + `zeta`, and pinning `beta`
//!   DISABLED (EX16 fail-safe),
//! - a structured `with` carrying a per-task `options` override on `delta`,
//! - a `without` removing `zeta`, and
//! - a per-role `roles` selection adding `gamma` to the `reviewer` role,
//!
//! and asserts the REAL resolved / materialized outcomes: the effective set is
//! `{alpha, delta}` (beta excluded as disabled, zeta removed), the per-task
//! option value is threaded into the materialized skill artifact (not the manifest
//! default), and the reviewer role materializes `{alpha, delta, gamma}` under its
//! own role root.
//!
//! `a_write_gated_connector_with_a_cleartext_credential_is_refused_at_task_launch`
//! drives the same seam with a connector Extension (Department SaaS Connectors
//! operator decisions C and B). No test double is used in either test: the store, the
//! manifests and the workspace are real directories and the database is a real
//! in-memory one.

#[path = "common/failure_log.rs"]
mod failure_log;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_domain_types::AgentSoftware;
use ah_extensions as ah_extras;
use ah_extras::InMemoryEntitlementSource;
use ah_local_db::{ConfigFragmentsStore, Database, FragmentScope, NewConfigFragment};
use ah_rest_api_contract::{ExtrasRequest, ExtrasWithEntry, RoleExtrasRequest};
use ah_rest_server::extras_consume::consume_task_extras;

const ORG: &str = "22222222-2222-2222-2222-222222222222";

/// The configuration scope of a session of `ORG` with no team and no
/// workspace: only the organization's database layer applies.
static ORG_SCOPE: std::sync::LazyLock<ah_local_db::SessionConfigScope> =
    std::sync::LazyLock::new(|| ah_local_db::SessionConfigScope {
        org_id: ORG.to_string(),
        team_id: None,
        workspace_uid: None,
        repo_key: None,
    });

/// Write a plain skill-only Extra `name` into the store root.
fn write_plain_extra(root: &Path, name: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("extra.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name} helper\"\n\
             [[skills]]\npath = \"SKILL.md\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n---\n# {name}\n\nmarker-{name}\n"),
    )
    .unwrap();
}

/// Write an Extra `name` whose skill interpolates a `greeting` option (default
/// `hello`), so a per-task override is observable in the materialized artifact.
fn write_option_extra(root: &Path, name: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("extra.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name} helper\"\n\
             [[skills]]\npath = \"SKILL.md\"\n\
             [[options]]\nkey = \"greeting\"\ntype = \"string\"\ndefault = \"hello\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n---\n# {name}\n\ngreeting = ${{options.greeting}}\n"),
    )
    .unwrap();
}

/// Recursively collect every file under `root` whose contents contain `needle`.
fn files_containing(root: &Path, needle: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if std::fs::read_to_string(&path).map(|c| c.contains(needle)).unwrap_or(false) {
                out.push(path);
            }
        }
    }
    out
}

#[tokio::test]
async fn verify_task_create_consumes_structured_extras_and_roles() {
    let tmp = tempfile::tempdir().unwrap();
    let store_root = tmp.path().join("store");
    std::fs::create_dir_all(&store_root).unwrap();
    // The session-affecting Extras available to the task + role.
    write_plain_extra(&store_root, "alpha");
    write_option_extra(&store_root, "delta");
    write_plain_extra(&store_root, "gamma");
    write_plain_extra(&store_root, "beta"); // present but disabled by the fragment
    write_plain_extra(&store_root, "zeta"); // enabled by the fragment, removed by `without`

    // Seed the org `extensions` fragment: alpha + zeta enabled, beta enabled but
    // pinned DISABLED (EX16 fail-safe).
    let db = Database::open_in_memory().await.expect("db");
    let store_fragments = ConfigFragmentsStore::new(db.pool());
    let document = serde_json::json!({
        "extensions": {
            "alpha": { "enabled": true },
            "zeta": { "enabled": true },
            "beta": { "enabled": true, "disabled": true },
        }
    });
    store_fragments
        .upsert_fragment(
            ORG,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: ah_extras::fragment::FRAGMENT_NAME.to_string(),
                document,
                enforced: vec!["extensions.beta.disabled".to_string()],
                updated_by: None,
            },
        )
        .await
        .expect("seed extras fragment");

    // The structured request: add `delta` with a per-task `greeting` override,
    // remove `zeta`, and add `gamma` to the `reviewer` role.
    let mut delta_options = std::collections::BTreeMap::new();
    delta_options.insert("greeting".to_string(), "hola".to_string());
    let request = ExtrasRequest {
        with: vec![ExtrasWithEntry {
            name: "delta".to_string(),
            version: None,
            options: Some(delta_options),
        }],
        without: vec!["zeta".to_string()],
        roles: std::collections::BTreeMap::from([(
            "reviewer".to_string(),
            RoleExtrasRequest {
                with: vec![ExtrasWithEntry::name("gamma")],
                without: Vec::new(),
            },
        )]),
    };

    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let store = ah_extras::store::DirExtraStore::new(vec![store_root.clone()]);
    let entitlement: Arc<dyn ah_extras::EntitlementSource + Send + Sync> =
        Arc::new(InMemoryEntitlementSource::new());
    let agent = AgentSoftware::Claude;
    let version = agent.extra_translation_capability().verified_version.to_string();

    let consumed = consume_task_extras(
        &db,
        &ORG_SCOPE,
        &request,
        &store,
        agent,
        &version,
        &workspace,
        &entitlement,
        None,
    )
    .await
    .expect("consume task extras")
    .expect("a non-empty effective set");

    // The effective session-affecting set: {alpha, delta}. beta is EXCLUDED by the
    // disabled clamp (EX16), zeta is removed by `without`.
    assert!(
        consumed.session_extras.contains(&"alpha".to_string()),
        "alpha must be in the effective set, got: {:?}",
        consumed.session_extras
    );
    assert!(
        consumed.session_extras.contains(&"delta".to_string()),
        "the --with delta must be in the effective set, got: {:?}",
        consumed.session_extras
    );
    assert!(
        !consumed.session_extras.contains(&"beta".to_string()),
        "the disabled beta must be excluded (EX16 fail-safe), got: {:?}",
        consumed.session_extras
    );
    assert!(
        !consumed.session_extras.contains(&"zeta".to_string()),
        "the --without zeta must be removed, got: {:?}",
        consumed.session_extras
    );
    assert!(
        consumed.disabled.iter().any(|d| d.name == "beta"),
        "beta must be reported as a disabled-state exclusion"
    );

    // The per-task option override reaches the MATERIALIZED skill artifact — the
    // threaded value `hola`, not the manifest default `hello`.
    let with_override = files_containing(&workspace, "greeting = hola");
    assert!(
        !with_override.is_empty(),
        "the per-task option override must be threaded into a materialized artifact"
    );
    assert!(
        files_containing(&workspace, "greeting = hello").is_empty(),
        "the manifest default must NOT survive the per-task override"
    );
    assert!(
        !consumed.artifacts.is_empty(),
        "the per-task set must materialize native artifacts"
    );

    // The reviewer role materializes UNION(task set, {gamma}) = {alpha, delta, gamma}
    // under its own role root.
    let reviewer = consumed.roles.get("reviewer").expect("reviewer role present");
    for expected in ["alpha", "delta", "gamma"] {
        assert!(
            reviewer.effective.contains(&expected.to_string()),
            "reviewer effective set must contain {expected}, got: {:?}",
            reviewer.effective
        );
    }
    assert!(
        reviewer.root.starts_with(&workspace),
        "the reviewer role root must live under the task workspace"
    );
    assert!(
        !reviewer.artifacts.is_empty(),
        "the reviewer role must materialize its own artifacts"
    );
    assert!(
        !files_containing(&reviewer.root, "marker-gamma").is_empty(),
        "the reviewer role's materialized artifacts must include gamma's skill"
    );
}

/// Department SaaS Connectors operator decision C: the server's task launch
/// path refuses a connector with write-gated tools that declares a credential
/// (which the launch would put into the sandbox in cleartext) before anything
/// is materialized, naming the connector and M7. The same connector without
/// the credential, launched without a session as this seam does, is refused
/// for want of a session (operator decision B). Real manifests on disk, the real consumption
/// seam and an in-memory database; no test double.
#[tokio::test]
async fn a_write_gated_connector_with_a_cleartext_credential_is_refused_at_task_launch() {
    let mut log = failure_log::FailureLog::new(
        "task_create_extras_consume",
        "a_write_gated_connector_with_a_cleartext_credential_is_refused_at_task_launch",
    );
    let tmp = tempfile::tempdir().unwrap();
    log.record(format_args!("fixture: {}", tmp.path().display()));
    let store_root = tmp.path().join("store");
    for (name, credential) in [("stripe-finance", true), ("stripe-plain", false)] {
        let dir = store_root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let mut manifest = ah_extras::test_support::STRIPE_FINANCE_TOML
            .replace("name = \"stripe-finance\"", &format!("name = \"{name}\""));
        if credential {
            manifest.push_str(
                "\n[[credentials]]\nname = \"stripe-api-key\"\nkind = \"api_key\"\n\
                 inject_as = { env = \"STRIPE_API_KEY\" }\n",
            );
        }
        std::fs::write(dir.join("extra.toml"), manifest).unwrap();
    }
    let db = Database::open_in_memory().await.expect("db");
    let store = ah_extras::store::DirExtraStore::new(vec![store_root.clone()]);
    let entitlement: Arc<dyn ah_extras::EntitlementSource + Send + Sync> =
        Arc::new(InMemoryEntitlementSource::new());
    let agent = AgentSoftware::Claude;
    let version = agent.extra_translation_capability().verified_version.to_string();
    let request = |name: &str| ExtrasRequest {
        with: vec![ExtrasWithEntry::name(name)],
        without: Vec::new(),
        roles: std::collections::BTreeMap::new(),
    };

    let workspace = tmp.path().join("refused");
    std::fs::create_dir_all(&workspace).unwrap();
    let err = consume_task_extras(
        &db,
        &ORG_SCOPE,
        &request("stripe-finance"),
        &store,
        agent,
        &version,
        &workspace,
        &entitlement,
        None,
    )
    .await
    .expect_err("a write-gated connector with a cleartext credential is refused");
    let message = format!("{err:#}");
    log.record(format_args!(
        "stripe-finance (with a credential) refused: {message}"
    ));
    assert!(message.contains("'stripe-finance'"), "{message}");
    assert!(
        message.contains("cleartext") && message.contains("M7"),
        "{message}"
    );
    assert_eq!(
        std::fs::read_dir(&workspace).unwrap().count(),
        0,
        "nothing was materialized"
    );

    // Without the credential the cleartext refusal does not apply, but this
    // seam launches with no session (`consume_task_extras` passes none; the
    // executor always passes the task's), and a write-gated connector without
    // a session is refused too (operator decision B), again before anything
    // is materialized.
    let workspace = tmp.path().join("no-session");
    std::fs::create_dir_all(&workspace).unwrap();
    let err = consume_task_extras(
        &db,
        &ORG_SCOPE,
        &request("stripe-plain"),
        &store,
        agent,
        &version,
        &workspace,
        &entitlement,
        None,
    )
    .await
    .expect_err("a write-gated connector without a session is refused");
    let message = format!("{err:#}");
    log.record(format_args!("stripe-plain (no session) refused: {message}"));
    assert!(message.contains("'stripe-plain'"), "{message}");
    assert!(message.contains("no Agent Harbor session id"), "{message}");
    assert!(!message.contains("cleartext"), "{message}");
    assert_eq!(std::fs::read_dir(&workspace).unwrap().count(), 0);
}
