// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX13/EX14 verification: the REST task-creation seam CONSUMES the structured
//! `ExtensionsRequest`.
//!
//! `verify_task_create_consumes_structured_extras_and_roles` drives the server
//! consumption seam (`ah_rest_server::extensions_consume::consume_task_extras`) with:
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
//! and `a_write_gated_connector_with_a_brokered_credential_is_materialized_at_task_launch`
//! drive the same seam with a connector Extension (Department SaaS Connectors
//! operator decisions C, G and B; M7d), and
//! `a_read_only_connector_at_task_launch_carries_the_session_and_is_refused_without_one`
//! with a read-only one (§ "Every connector call has a session").
//!
//! The M7f tests (`a_rest_task_hands_its_shield_pattern_connector_to_the_launcher`,
//! `a_rest_task_set_hands_over_shield_pattern_connectors_and_a_role_set_refuses_them`,
//! `an_unloadable_neighbour_does_not_hide_a_shield_pattern_connector`) drive
//! the production `TaskExecutor`, the server's resolution and the same seam
//! with connectors that declare `shield_patterns` (operator decision E): a
//! task this server launches itself hands such a connector to its launcher,
//! which runs its patterns in the session's LLM proxy; a task handed off over
//! REST is allowed (the receiving server shields it, M7f S2); a task that may
//! run in a delegated VM, and a role's set, refuse it.
//!
//! `a_third_party_task_with_a_credentialed_connector_is_refused_at_launch`
//! drives the server's resolution and the same seam with a credentialed
//! connector in a `third_party_no_store` session (operator decision F3);
//! `a_third_party_task_with_an_executor_only_connector_is_refused_at_launch`
//! does the same with a connector declaring only `[[executor_credentials]]`
//! and with the built-in `quickbooks-accounting` (the platform's TPWI
//! § "Department SaaS connector hosts through the out-of-uid broker", rule 9).
//!
//! The executor, the session store, the Extension store, the manifests and
//! the workspace are the production ones over real directories, and the
//! database is a real in-memory one. Two substitutions, both because no `ah`
//! binary is built for this crate's tests:
//!
//! - `a_rest_task_set_hands_over_shield_pattern_connectors_and_a_role_set_refuses_them`
//!   points `GATEWAY_EXECUTABLE_ENV` at the test binary, because consumption
//!   resolves the Connector Tool Gateway's `ah` for every connector before
//!   reading its MCP servers; the fixture connectors declare no MCP server, so
//!   the path is never executed.
//! - `a_rest_task_hands_its_shield_pattern_connector_to_the_launcher` points
//!   `AH_BIN` (the production seam naming the `ah` the server spawns) at a
//!   script that records its arguments and the connectors it was handed, and
//!   exits. The claim is the server's half: what it hands the launcher. The
//!   launcher's half (the real `ah claude` on that hand-over, its real
//!   `llm-api-proxy` and a recording provider receiving tokens only) runs in
//!   `crates/ah-cli/tests/connector_shield_handed_off_launch.rs`.

#[path = "common/failure_log.rs"]
mod failure_log;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_config_types::session_trust::ThirdPartyGrantPresence;
use ah_domain_types::AgentSoftware;
use ah_extensions::InMemoryEntitlementSource;
use ah_local_db::{ConfigFragmentsStore, Database, FragmentScope, NewConfigFragment};
use ah_rest_api_contract::{ExtensionsRequest, ExtensionsWithEntry, RoleExtensionsRequest};
use ah_rest_server::extensions_consume::consume_task_extras;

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

/// Write a plain skill-only Extension `name` into the store root.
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

/// Write an Extension `name` whose skill interpolates a `greeting` option (default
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
    // The session-affecting Extensions available to the task + role.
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
                fragment_name: ah_extensions::fragment::FRAGMENT_NAME.to_string(),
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
    let request = ExtensionsRequest {
        with: vec![ExtensionsWithEntry {
            name: "delta".to_string(),
            version: None,
            options: Some(delta_options),
        }],
        without: vec!["zeta".to_string()],
        roles: std::collections::BTreeMap::from([(
            "reviewer".to_string(),
            RoleExtensionsRequest {
                with: vec![ExtensionsWithEntry::name("gamma")],
                without: Vec::new(),
            },
        )]),
    };

    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let store = ah_extensions::store::DirExtensionStore::new(vec![store_root.clone()]);
    let entitlement: Arc<dyn ah_extensions::EntitlementSource + Send + Sync> =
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

/// Department SaaS Connectors operator decision C, as M7d leaves it: the
/// server refuses a connector with write-gated tools that declares a
/// credential where nothing would broker it, here a role's set (materialized
/// for the role's sessions, to which no launch hands its connectors), before
/// anything is materialized, naming the connector and M7d. In the task's own
/// set the credential is brokered by the launch the server hands it to, so
/// decision C does not refuse it; this seam launches without a session, so
/// decision B does, and so it does the same connector without a credential.
/// Real manifests on disk, the real consumption seam and an in-memory
/// database; no test double.
#[tokio::test]
async fn a_write_gated_connector_with_a_cleartext_credential_is_refused_at_task_launch() {
    let mut log = failure_log::FailureLog::new(
        "task_create_extensions_consume",
        "a_write_gated_connector_with_a_cleartext_credential_is_refused_at_task_launch",
    );
    let tmp = tempfile::tempdir().unwrap();
    log.record(format_args!("fixture: {}", tmp.path().display()));
    let store_root = tmp.path().join("store");
    for (name, credential) in [("stripe-finance", true), ("stripe-plain", false)] {
        let dir = store_root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let mut manifest = ah_extensions::test_support::STRIPE_FINANCE_TOML
            .replace("name = \"stripe-finance\"", &format!("name = \"{name}\""));
        if credential {
            manifest.push_str(
                "\n[[credentials]]\nname = \"stripe-api-key\"\nservice = \"stripe\"\nkind = \"api_key\"\n\
                 inject_as = { env = \"STRIPE_API_KEY\" }\n",
            );
        }
        std::fs::write(dir.join("extra.toml"), manifest).unwrap();
    }
    let db = Database::open_in_memory().await.expect("db");
    let store = ah_extensions::store::DirExtensionStore::new(vec![store_root.clone()]);
    let entitlement: Arc<dyn ah_extensions::EntitlementSource + Send + Sync> =
        Arc::new(InMemoryEntitlementSource::new());
    let agent = AgentSoftware::Claude;
    let version = agent.extra_translation_capability().verified_version.to_string();
    let request = |name: &str| ExtensionsRequest {
        with: vec![ExtensionsWithEntry::name(name)],
        without: Vec::new(),
        roles: std::collections::BTreeMap::new(),
    };

    // A role's set: nothing brokers its connectors, so the credential would
    // reach the role's sandbox in cleartext.
    let workspace = tmp.path().join("refused");
    std::fs::create_dir_all(&workspace).unwrap();
    let role_request = ExtensionsRequest {
        with: Vec::new(),
        without: Vec::new(),
        roles: std::collections::BTreeMap::from([(
            "reviewer".to_string(),
            RoleExtensionsRequest {
                with: vec![ExtensionsWithEntry::name("stripe-finance")],
                without: Vec::new(),
            },
        )]),
    };
    let err = consume_task_extras(
        &db,
        &ORG_SCOPE,
        &role_request,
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
        "stripe-finance (with a credential, role set) refused: {message}"
    ));
    assert!(message.contains("'stripe-finance'"), "{message}");
    assert!(
        message.contains("cleartext") && message.contains("M7d"),
        "{message}"
    );
    assert!(
        files_containing(&workspace, "stripe").is_empty(),
        "nothing of the connector was materialized"
    );

    // The task's own set: brokered, so decision C lets it through, and the
    // missing session refuses it (decision B), before anything is written.
    let workspace = tmp.path().join("task-set");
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
    .expect_err("a write-gated connector without a session is refused");
    let message = format!("{err:#}");
    log.record(format_args!(
        "stripe-finance (with a credential, task set, no session) refused: {message}"
    ));
    assert!(message.contains("no Agent Harbor session id"), "{message}");
    assert!(!message.contains("cleartext"), "{message}");
    assert_eq!(std::fs::read_dir(&workspace).unwrap().count(), 0);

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

/// Department SaaS Connectors M7d (decisions C lifted, G and B): the server's
/// task launch accepts a write-gated connector that declares a credential,
/// materializes it with its server behind the Connector Tool Gateway and
/// hands it to the launcher as a brokered connector (its Extension
/// directory), with no secret anywhere in what it hands over: this server
/// holds no vault, and the credential reaches the session only as the
/// placeholder the launcher materializes. Without a session the same
/// connector is still refused (decision B). Real manifests on disk, the real
/// consumption seam with the built-in Extensions beneath the store, and an
/// in-memory database; the one substitution is the gateway's `ah` (the test
/// binary, as for `a_rest_task_without_shield_patterns_is_not_refused_at_launch`:
/// it is named in the wrapped command and never run).
#[tokio::test]
async fn a_write_gated_connector_with_a_brokered_credential_is_materialized_at_task_launch() {
    const SECRET: &str = "sk_live_M7D_REST_SECRET_never_handed_over";
    let mut log = failure_log::FailureLog::new(
        "task_create_extensions_consume",
        "a_write_gated_connector_with_a_brokered_credential_is_materialized_at_task_launch",
    );
    let tmp = tempfile::tempdir().unwrap();
    log.record(format_args!("fixture: {}", tmp.path().display()));
    let gateway = std::env::current_exe().expect("the test executable");
    // SAFETY: set before any other thread reads the environment; nextest runs
    // each test in its own process.
    unsafe {
        std::env::set_var(
            ah_extensions::gateway_launch::GATEWAY_EXECUTABLE_ENV,
            &gateway,
        )
    };
    let store_root = tmp.path().join("store");
    let dir = store_root.join("stripe-finance");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("extra.toml"),
        format!(
            "{}\n[[credentials]]\nname = \"stripe-api-key\"\nservice = \"stripe\"\nkind = \"api_key\"\n\
             inject_as = {{ env = \"STRIPE_API_KEY\" }}\n",
            ah_extensions::test_support::STRIPE_FINANCE_TOML
        ),
    )
    .unwrap();
    let db = Database::open_in_memory().await.expect("db");
    let store = ah_extensions::builtin::InstalledWithBuiltins::with_default_ah_lib(vec![
        store_root.clone(),
    ]);
    let entitlement: Arc<dyn ah_extensions::EntitlementSource + Send + Sync> =
        Arc::new(InMemoryEntitlementSource::new());
    let agent = AgentSoftware::Claude;
    let version = agent.extra_translation_capability().verified_version.to_string();
    let request = ExtensionsRequest {
        with: vec![ExtensionsWithEntry::name("stripe-finance")],
        ..ExtensionsRequest::default()
    };

    let workspace = tmp.path().join("launched");
    std::fs::create_dir_all(&workspace).unwrap();
    let consumed = ah_rest_server::extensions_consume::consume_task_extras_with_builtins(
        &db,
        &ORG_SCOPE,
        &request,
        &store,
        agent,
        &version,
        &workspace,
        &entitlement,
        None,
        Some("session-m7d"),
    )
    .await
    .expect("decision C lifted: the brokered write-gated connector launches")
    .expect("a set was consumed");
    log.record(format_args!("consumed: {consumed:?}"));
    // The built-ins' default enablement adds their defaults beside it.
    assert!(
        consumed.session_extras.contains(&"stripe-finance".to_string()),
        "{:?}",
        consumed.session_extras
    );
    assert_eq!(
        consumed.handed_off_connectors,
        vec![dir.clone()],
        "the credentialed connector is handed to the launcher to broker"
    );
    // Its server reaches the agent behind the gateway, with the session.
    let server = consumed
        .launch_mcp_servers
        .iter()
        .find(|server| server.name == "stripe")
        .expect("the connector's server is in the launch's MCP configuration");
    let args = server.args.clone().unwrap_or_default();
    assert_eq!(server.command.as_deref(), Some(gateway.to_str().unwrap()));
    assert!(
        args.windows(2).any(|pair| pair == ["--session", "session-m7d"]),
        "{args:?}"
    );
    // Placeholders only: nothing handed over carries a secret or names the
    // credential's value; the server never resolves it.
    let handed = format!("{:?}", consumed.launch_mcp_servers);
    assert!(
        !handed.contains(SECRET) && !handed.contains("STRIPE_API_KEY="),
        "{handed}"
    );
    assert!(files_containing(&workspace, SECRET).is_empty());

    // Without a session the same connector is refused (decision B).
    let workspace = tmp.path().join("no-session");
    std::fs::create_dir_all(&workspace).unwrap();
    let err = ah_rest_server::extensions_consume::consume_task_extras_with_builtins(
        &db,
        &ORG_SCOPE,
        &request,
        &store,
        agent,
        &version,
        &workspace,
        &entitlement,
        None,
        None,
    )
    .await
    .expect_err("a write-gated connector without a session is refused");
    let message = format!("{err:#}");
    log.record(format_args!("no session: {message}"));
    assert!(message.contains("no Agent Harbor session id"), "{message}");
    assert_eq!(std::fs::read_dir(&workspace).unwrap().count(), 0);
}

/// `specs/Department-SaaS-Connectors.md` § "Every connector call has a
/// session", item 1, REST path: a read-only connector (no write-gated tool,
/// no credential) is materialized at task launch with its server behind the
/// Connector Tool Gateway and the task's session as `--session`, as before;
/// without a session the same connector is refused, naming it, with nothing
/// written. Before the fix only a connector with write-gated tools needed a
/// session. Real manifests on disk, the real consumption seam and an
/// in-memory database; the gateway's `ah` is the test binary, named in the
/// wrapped command and never run.
#[tokio::test]
async fn a_read_only_connector_at_task_launch_carries_the_session_and_is_refused_without_one() {
    let mut log = failure_log::FailureLog::new(
        "task_create_extensions_consume",
        "a_read_only_connector_at_task_launch_carries_the_session_and_is_refused_without_one",
    );
    let tmp = tempfile::tempdir().unwrap();
    log.record(format_args!("fixture: {}", tmp.path().display()));
    let gateway = std::env::current_exe().expect("the test executable");
    // SAFETY: set before any other thread reads the environment; nextest runs
    // each test in its own process.
    unsafe {
        std::env::set_var(
            ah_extensions::gateway_launch::GATEWAY_EXECUTABLE_ENV,
            &gateway,
        )
    };
    let store_root = tmp.path().join("store");
    let dir = store_root.join("mercury-brex-treasury");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("extra.toml"),
        format!(
            "{}\n[[mcp_servers]]\nname = \"mercury\"\ntype = \"stdio\"\ncommand = \"ah-mcp-connector\"\n\
             args = [\"mercury-brex\"]\n",
            ah_extensions::test_support::MERCURY_TREASURY_TOML
        ),
    )
    .unwrap();
    let db = Database::open_in_memory().await.expect("db");
    let store = ah_extensions::builtin::InstalledWithBuiltins::with_default_ah_lib(vec![
        store_root.clone(),
    ]);
    let entitlement: Arc<dyn ah_extensions::EntitlementSource + Send + Sync> =
        Arc::new(InMemoryEntitlementSource::new());
    let agent = AgentSoftware::Claude;
    let version = agent.extra_translation_capability().verified_version.to_string();
    let request = ExtensionsRequest {
        with: vec![ExtensionsWithEntry::name("mercury-brex-treasury")],
        ..ExtensionsRequest::default()
    };

    let workspace = tmp.path().join("launched");
    std::fs::create_dir_all(&workspace).unwrap();
    let consumed = ah_rest_server::extensions_consume::consume_task_extras_with_builtins(
        &db,
        &ORG_SCOPE,
        &request,
        &store,
        agent,
        &version,
        &workspace,
        &entitlement,
        None,
        Some("session-read-only"),
    )
    .await
    .expect("a read-only connector with the task's session launches")
    .expect("a set was consumed");
    log.record(format_args!("consumed: {consumed:?}"));
    let server = consumed
        .launch_mcp_servers
        .iter()
        .find(|server| server.name == "mercury")
        .expect("the connector's server is in the launch's MCP configuration");
    let args = server.args.clone().unwrap_or_default();
    assert_eq!(server.command.as_deref(), Some(gateway.to_str().unwrap()));
    assert!(
        args.windows(2).any(|pair| pair == ["--session", "session-read-only"]),
        "{args:?}"
    );

    for (label, session) in [("no session", None), ("blank session", Some("  "))] {
        let workspace = tmp.path().join(label.replace(' ', "-"));
        std::fs::create_dir_all(&workspace).unwrap();
        let err = ah_rest_server::extensions_consume::consume_task_extras_with_builtins(
            &db,
            &ORG_SCOPE,
            &request,
            &store,
            agent,
            &version,
            &workspace,
            &entitlement,
            None,
            session,
        )
        .await
        .expect_err("a read-only connector without a session is refused");
        let message = format!("{err:#}");
        log.record(format_args!("{label}: {message}"));
        assert!(
            message.contains("'mercury-brex-treasury'")
                && message.contains("no Agent Harbor session id"),
            "{label}: {message}"
        );
        assert_eq!(
            std::fs::read_dir(&workspace).unwrap().count(),
            0,
            "{label}: nothing was written"
        );
    }
}

// ---------------------------------------------------------------------------
// Department SaaS Connectors M7f (operator decision E): connector
// `shield_patterns` run only in the session's LLM proxy, so a task whose
// connectors declare any is launched only on a route that hands them to one
// (S1: this server's launcher; S2: a remote REST hand-off, which delivers the
// selection) and refused on any other. No test double: the executor, the session store, the database, the
// Extension store and the manifests are the production ones over real
// directories and an in-memory database.
// ---------------------------------------------------------------------------

/// A read-only connector manifest declaring `patterns` as its
/// `shield_patterns`. It declares no MCP server, so the Connector Tool Gateway
/// never runs; the refusal under test depends only on the policy's patterns.
fn shield_connector_manifest(name: &str, patterns: &[&str]) -> String {
    let list: Vec<String> = patterns.iter().map(|p| format!("\"{p}\"")).collect();
    format!(
        "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name} connector\"\n\
         categories = [\"saas-connector\"]\n\n[[skills]]\npath = \"SKILL.md\"\n\n\
         [connector_policy]\ndepartment = \"finance\"\n\
         allowed_egress_hosts = [\"api.{name}.example\"]\n\
         read_only_tools = [{{ tool = \"{tool}.records.list\", capability = \"ledger.read\" }}]\nforbidden_tools = [\"*\"]\n\
         shield_patterns = [{}]\n",
        list.join(", "),
        tool = name.replace('-', "_"),
    )
}

/// Install the connector `name` (with a marker skill) into `root`, recorded as
/// signed by a known publisher: a server starts no task with another.
fn install_shield_connector(root: &Path, name: &str, patterns: &[&str]) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("extra.toml"),
        shield_connector_manifest(name, patterns),
    )
    .unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n---\n# {name}\n\nmarker-{name}\n"),
    )
    .unwrap();
    ah_extensions::provenance::ExtensionProvenance::known_publisher(
        ah_extensions::provenance::InstallSource::Marketplace,
        "fixtures",
        ah_extensions::load_extension(&dir)
            .expect("a fixture Extension")
            .version_identity()
            .to_string(),
    )
    .write_to_store_dir(&dir)
    .unwrap();
}

/// A REST task request for one Claude session in `workspace`, in place (no
/// snapshot provider), naming `connector` in `extras.with`.
fn connector_task_request(
    workspace: &Path,
    connector: &str,
) -> ah_rest_api_contract::CreateTaskRequest {
    use ah_domain_types::{AgentChoice, AgentSoftwareBuild};
    use ah_rest_api_contract::{
        CreateTaskRequest, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    };
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "m7f shield-pattern connector".into(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("sonnet".into()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None,
        extensions: Some(ExtensionsRequest {
            with: vec![ExtensionsWithEntry::name(connector)],
            ..ExtensionsRequest::default()
        }),
        manager: None,
        labels: std::collections::HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// The stand-in for the `ah` this server spawns (`AH_BIN`): it appends one
/// JSON line per start to `$LOG` (its arguments and the connectors the server
/// handed it in `HANDED_OFF_CONNECTORS_ENV`) and exits 0. See the module
/// header for why the launcher is a stand-in here.
#[cfg(unix)]
const STAND_IN_AH: &str = r#"#!/usr/bin/env python3
import json, os, sys
with open(os.environ["M7F_STAND_IN_AH_LOG"], "a") as f:
    f.write(json.dumps({
        "argv": sys.argv[1:],
        "handed_off": os.environ.get("AH_BROKERED_CONNECTOR_EXTENSIONS"),
    }) + "\n")
"#;

/// M7f, the REST server's half of a task launch it runs itself: the
/// production executor (`TaskExecutor::start_task`) no longer refuses a task
/// naming a connector that declares `shield_patterns`; it materializes the
/// connector's skill into the workspace and hands the connector's Extension
/// directory to the launcher it spawns, in `HANDED_OFF_CONNECTORS_ENV`, which
/// is how the launcher learns the patterns to hand the session's LLM proxy
/// (`crates/ah-cli/tests/connector_shield_handed_off_launch.rs` runs the real
/// launcher on that variable). Before S1 the same task was refused before
/// provisioning and the launcher never started.
#[cfg(unix)]
#[tokio::test]
async fn a_rest_task_hands_its_shield_pattern_connector_to_the_launcher() {
    use ah_rest_server::executor::TaskExecutor;
    use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
    use std::os::unix::fs::PermissionsExt as _;

    let mut log = failure_log::FailureLog::new(
        "task_create_extensions_consume",
        "a_rest_task_hands_its_shield_pattern_connector_to_the_launcher",
    );
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    install_shield_connector(
        &home.join("extensions"),
        "ledger-a",
        &["iban", "routing_number"],
    );
    let stand_in = tmp.path().join("ah");
    std::fs::write(&stand_in, STAND_IN_AH).unwrap();
    std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755)).unwrap();
    let launches = tmp.path().join("launches.jsonl");
    // SAFETY: set before the executor or any other thread reads the
    // environment; nextest runs each test in its own process.
    unsafe {
        std::env::set_var("AH_HOME", &home);
        std::env::set_var("AH_BIN", &stand_in);
        std::env::set_var("M7F_STAND_IN_AH_LOG", &launches);
        // The connector declares no MCP server, so the gateway's `ah` is
        // resolved but never run.
        std::env::set_var(
            ah_extensions::gateway_launch::GATEWAY_EXECUTABLE_ENV,
            &stand_in,
        );
        std::env::remove_var(ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV);
    }

    let db = Arc::new(Database::open_in_memory().await.expect("database"));
    let sessions = Arc::new(DatabaseSessionStore::new(Arc::clone(&db)));
    let executor = TaskExecutor::new(Arc::clone(&db), Arc::clone(&sessions), None);
    let session_id = sessions
        .create_session(&connector_task_request(&workspace, "ledger-a"))
        .await
        .expect("create the session")
        .pop()
        .expect("one session");

    let outcome = executor.start_task(&session_id).await;
    log.record(format_args!("start_task -> {outcome:?}"));
    let events = sessions.get_session_events(&session_id).await.expect("events");
    log.record(format_args!("events: {events:#?}"));
    outcome.unwrap_or_else(|error| panic!("the launch is not refused: {error:#}"));

    // The launcher may be started a moment after `start_task` returns.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let recorded = loop {
        let text = std::fs::read_to_string(&launches).unwrap_or_default();
        if !text.is_empty() || std::time::Instant::now() > deadline {
            break text;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    log.record(format_args!("launches: {recorded}"));
    let first: serde_json::Value = serde_json::from_str(
        recorded
            .lines()
            .next()
            .unwrap_or_else(|| panic!("the launcher was started: {events:?}")),
    )
    .expect("a JSON line");
    let handed_off = first["handed_off"]
        .as_str()
        .unwrap_or_else(|| panic!("the launcher was handed the task's connectors: {first}"));
    let dirs: Vec<PathBuf> = std::env::split_paths(handed_off).collect();
    assert_eq!(dirs.len(), 1, "one connector handed over: {dirs:?}");
    assert_eq!(
        dirs[0].file_name().and_then(|name| name.to_str()),
        Some("ledger-a"),
        "the pattern-declaring connector's directory: {dirs:?}"
    );
    let manifest = std::fs::read_to_string(dirs[0].join("extra.toml")).expect("its manifest");
    assert!(
        manifest.contains("shield_patterns = [\"iban\", \"routing_number\"]"),
        "the launcher reads the patterns from the directory it was handed: {manifest}"
    );
    assert!(
        !files_containing(&workspace, "marker-ledger-a").is_empty(),
        "the connector's skill was materialized into the workspace"
    );
    assert!(
        !events.iter().any(|event| matches!(
            event,
            ah_rest_api_contract::SessionEvent::Error(error)
                if String::from_utf8_lossy(&error.message).contains("shield_patterns")
        )),
        "no shield-pattern refusal in the session's record: {events:?}"
    );
}

/// M7f, through the server's real resolution (`refuse_unlaunchable_connector_set`,
/// which the executor runs before provisioning) and the real consumption seam
/// (which a relaunch and every role set go through):
///
/// - a task set's pattern-declaring connector is allowed on a launch this
///   server runs itself, materialized, and handed to the launcher; it is
///   allowed (its patterns resolved) when the task's image starting point
///   hands it to a remote REST access point, which delivers the selection to
///   a server that shields it (S2); it is refused before provisioning when
///   the image launch may run the session in a cloud VM, whose guest is
///   delivered no selection yet (S3);
/// - a role set's pattern-declaring connector is refused by both, with
///   nothing materialized;
/// - an unknown pattern name refuses the task set on every route, before
///   anything is materialized;
/// - a connector declaring no pattern is allowed everywhere and not handed
///   over.
#[tokio::test]
async fn a_rest_task_set_hands_over_shield_pattern_connectors_and_a_role_set_refuses_them() {
    use ah_rest_server::extensions_consume::{
        ServerLaunchRoute, refuse_unlaunchable_connector_set,
    };

    let mut log = failure_log::FailureLog::new(
        "task_create_extensions_consume",
        "a_rest_task_set_hands_over_shield_pattern_connectors_and_a_role_set_refuses_them",
    );
    let tmp = tempfile::tempdir().unwrap();
    let store_root = tmp.path().join("store");
    install_shield_connector(&store_root, "ledger-a", &["iban"]);
    install_shield_connector(&store_root, "ledger-plain", &[]);
    install_shield_connector(&store_root, "ledger-bad", &["iban", "customer_email"]);
    // Consumption resolves the Connector Tool Gateway's `ah` for every
    // connector, before it looks at the connector's MCP servers; these declare
    // none, so the executable is never run, and the test binary (which is not
    // `ah`) names itself. Set before any other thread reads the environment;
    // nextest runs each test in its own process.
    let gateway = std::env::current_exe().expect("the test executable");
    // SAFETY: as above, no other thread exists yet.
    unsafe {
        std::env::set_var(
            ah_extensions::gateway_launch::GATEWAY_EXECUTABLE_ENV,
            &gateway,
        )
    };
    let db = Database::open_in_memory().await.expect("db");
    let with_builtins = ah_extensions::builtin::InstalledWithBuiltins::with_default_ah_lib(vec![
        store_root.clone(),
    ]);
    let entitlement: Arc<dyn ah_extensions::EntitlementSource + Send + Sync> =
        Arc::new(InMemoryEntitlementSource::new());
    let agent = AgentSoftware::Claude;
    let version = agent.extra_translation_capability().verified_version.to_string();
    let task = |name: &str| ExtensionsRequest {
        with: vec![ExtensionsWithEntry::name(name)],
        ..ExtensionsRequest::default()
    };
    let role = |name: &str| ExtensionsRequest {
        roles: std::collections::BTreeMap::from([(
            "reviewer".to_string(),
            RoleExtensionsRequest {
                with: vec![ExtensionsWithEntry::name(name)],
                without: Vec::new(),
            },
        )]),
        ..ExtensionsRequest::default()
    };
    let check = |request: ExtensionsRequest, route: ServerLaunchRoute| {
        let db = &db;
        let with_builtins = &with_builtins;
        let entitlement = &entitlement;
        async move {
            refuse_unlaunchable_connector_set(
                db,
                &ORG_SCOPE,
                &request,
                with_builtins,
                entitlement,
                ThirdPartyGrantPresence::Absent,
                route,
            )
            .await
            .map_err(|err| format!("{err:#}"))
        }
    };
    let consume = |request: ExtensionsRequest, label: &str| {
        let workspace = tmp.path().join(label.replace(' ', "-"));
        std::fs::create_dir_all(&workspace).unwrap();
        let db = &db;
        let with_builtins = &with_builtins;
        let entitlement = &entitlement;
        let version = version.clone();
        async move {
            let outcome = ah_rest_server::extensions_consume::consume_task_extras_with_builtins(
                db,
                &ORG_SCOPE,
                &request,
                with_builtins,
                agent,
                &version,
                &workspace,
                entitlement,
                None,
                // Every connector needs a session (§ "Every connector call
                // has a session"); the executor always passes the task's.
                Some("session-rest-task"),
            )
            .await
            .map_err(|err| format!("{err:#}"));
            (outcome, workspace)
        }
    };

    // The task set: allowed and handed over on a launch this server runs.
    check(task("ledger-a"), ServerLaunchRoute::ThisServer)
        .await
        .unwrap_or_else(|err| panic!("task set, this server: allowed: {err}"));
    let (consumed, workspace) = consume(task("ledger-a"), "task set").await;
    let consumed = consumed
        .unwrap_or_else(|err| panic!("task set: consumption allows it: {err}"))
        .expect("something was consumed");
    log.record(format_args!(
        "task set: handed off {:?}",
        consumed.handed_off_connectors
    ));
    assert_eq!(
        consumed.handed_off_connectors,
        vec![store_root.join("ledger-a")],
        "the pattern-declaring connector is handed to the launcher"
    );
    assert!(
        !files_containing(&workspace, "marker-ledger-a").is_empty(),
        "task set: the connector's skill was materialized"
    );
    // ... allowed when the task is handed off over REST, which delivers the
    // selection to a server that shields it (S2; refused before S2) ...
    check(task("ledger-a"), ServerLaunchRoute::MayHandOffOverRest)
        .await
        .unwrap_or_else(|err| panic!("task set, REST hand-off: allowed: {err}"));
    // ... and refused before provisioning when the task may run in a
    // delegated VM, which is not delivered the selection.
    let message = check(task("ledger-a"), ServerLaunchRoute::MayRunInDelegatedVm)
        .await
        .expect_err("a hand-off that does not deliver the selection is refused");
    log.record(format_args!(
        "task set, may run in a delegated VM: {message}"
    ));
    for needle in [
        "connector(s) [\"ledger-a\"] declare shield_patterns [\"iban\"]",
        "which run in the session's LLM proxy",
        "may run the session as a child session in a cloud VM",
        "would reach the provider untokenized",
    ] {
        assert!(message.contains(needle), "missing {needle:?} in: {message}");
    }

    // A role set: refused by both, on every route.
    for route in [
        ServerLaunchRoute::ThisServer,
        ServerLaunchRoute::MayHandOffOverRest,
        ServerLaunchRoute::MayRunInDelegatedVm,
    ] {
        let message = check(role("ledger-a"), route)
            .await
            .expect_err("a role set's pattern-declaring connector is refused");
        log.record(format_args!("role set, {route:?}: {message}"));
        assert!(
            message.contains("[\"ledger-a\"]")
                && message.contains("[\"iban\"]")
                && message.contains("in a role's Extension set"),
            "role set, {route:?}: {message}"
        );
    }
    let (consumed, workspace) = consume(role("ledger-a"), "role set").await;
    let message = consumed.expect_err("consumption refuses the role set too");
    log.record(format_args!("role set: consumption refusal: {message}"));
    assert!(
        message.contains("declare shield_patterns")
            && message.contains("in a role's Extension set"),
        "role set: {message}"
    );
    assert!(
        files_containing(&workspace.join(".ah/roles"), "marker-ledger-a").is_empty(),
        "role set: nothing was materialized for the role"
    );

    // An unknown pattern name refuses the task set before anything is written.
    for route in [
        ServerLaunchRoute::ThisServer,
        ServerLaunchRoute::MayHandOffOverRest,
        ServerLaunchRoute::MayRunInDelegatedVm,
    ] {
        let message = check(task("ledger-bad"), route)
            .await
            .expect_err("an unknown pattern name is refused");
        log.record(format_args!("unknown pattern, {route:?}: {message}"));
        assert!(
            message.contains("ledger-bad") && message.contains("customer_email"),
            "unknown pattern, {route:?}: {message}"
        );
    }
    let (consumed, workspace) = consume(task("ledger-bad"), "unknown pattern").await;
    let message = consumed.expect_err("consumption refuses an unknown pattern name");
    log.record(format_args!(
        "unknown pattern: consumption refusal: {message}"
    ));
    assert!(
        message.contains("connector 'ledger-bad' declares shield pattern \"customer_email\""),
        "{message}"
    );
    assert!(
        files_containing(&workspace, "marker-ledger-bad").is_empty(),
        "unknown pattern: nothing was materialized"
    );

    // A connector without patterns: allowed everywhere, not handed over.
    for (label, request) in [
        ("plain task set", task("ledger-plain")),
        ("plain role set", role("ledger-plain")),
    ] {
        for route in [
            ServerLaunchRoute::ThisServer,
            ServerLaunchRoute::MayHandOffOverRest,
            ServerLaunchRoute::MayRunInDelegatedVm,
        ] {
            check(request.clone(), route)
                .await
                .unwrap_or_else(|err| panic!("{label}, {route:?}: allowed: {err}"));
        }
        let (consumed, workspace) = consume(request, label).await;
        let consumed = consumed
            .unwrap_or_else(|err| panic!("{label}: consumption allows it: {err}"))
            .expect("something was consumed");
        assert!(
            consumed.handed_off_connectors.is_empty(),
            "{label}: a connector with neither credential nor pattern is not handed over"
        );
        assert!(
            !files_containing(&workspace, "marker-ledger-plain").is_empty(),
            "{label}: the connector's skill was materialized"
        );
    }
}

/// M7f: the pre-provisioning check still refuses a pattern-declaring
/// connector when another Extension of the set does not load, on a task that
/// may run in a delegated VM. The organization enables `ghost`, which is not
/// installed: resolution keeps it (an unresolvable name is session-affecting)
/// and only loading fails, which consumption reports on a local launch, but a
/// remote REST or delegated-VM route never consumes, so the unloadable
/// neighbour must not hide the connector from the refusal.
#[tokio::test]
async fn an_unloadable_neighbour_does_not_hide_a_shield_pattern_connector() {
    use ah_rest_server::extensions_consume::{
        ServerLaunchRoute, refuse_unlaunchable_connector_set,
    };

    let mut log = failure_log::FailureLog::new(
        "task_create_extensions_consume",
        "an_unloadable_neighbour_does_not_hide_a_shield_pattern_connector",
    );
    let tmp = tempfile::tempdir().unwrap();
    let store_root = tmp.path().join("store");
    install_shield_connector(&store_root, "ledger-a", &["iban"]);
    let db = Database::open_in_memory().await.expect("db");
    ConfigFragmentsStore::new(db.pool())
        .upsert_fragment(
            ORG,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: ah_extensions::fragment::FRAGMENT_NAME.to_string(),
                document: serde_json::json!({ "extensions": { "ghost": { "enabled": true } } }),
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await
        .expect("seed the extensions fragment");
    let with_builtins = ah_extensions::builtin::InstalledWithBuiltins::with_default_ah_lib(vec![
        store_root.clone(),
    ]);
    let entitlement: Arc<dyn ah_extensions::EntitlementSource + Send + Sync> =
        Arc::new(InMemoryEntitlementSource::new());
    let request = ExtensionsRequest {
        with: vec![ExtensionsWithEntry::name("ledger-a")],
        ..ExtensionsRequest::default()
    };

    let err = refuse_unlaunchable_connector_set(
        &db,
        &ORG_SCOPE,
        &request,
        &with_builtins,
        &entitlement,
        ThirdPartyGrantPresence::Absent,
        ServerLaunchRoute::MayRunInDelegatedVm,
    )
    .await
    .expect_err("the connector is refused despite its unloadable neighbour");
    let message = format!("{err:#}");
    log.record(format_args!("refusal: {message}"));
    assert!(
        message.contains("connector(s) [\"ledger-a\"] declare shield_patterns [\"iban\"]"),
        "{message}"
    );

    // `ghost` really is in the resolved set and only fails to load: loading
    // the whole set at once, as consumption does, stops at it before any
    // connector is looked at. That is what made the check fail open when it
    // loaded the set in one call.
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let installed = ah_extensions::store::DirExtensionStore::new(vec![store_root.clone()]);
    let agent = AgentSoftware::Claude;
    let version = agent.extra_translation_capability().verified_version.to_string();
    let err = consume_task_extras(
        &db,
        &ORG_SCOPE,
        &request,
        &installed,
        agent,
        &version,
        &workspace,
        &entitlement,
        None,
    )
    .await
    .expect_err("consumption stops at the unloadable Extension");
    let message = format!("{err:#}");
    log.record(format_args!("consumption: {message}"));
    assert!(
        message.contains("'ghost' is not available") && !message.contains("shield_patterns"),
        "consumption fails on loading ghost, before the connector: {message}"
    );
}

/// Which credentials a connector installed by
/// [`install_connector_with_credential`] declares.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ConnectorCredentials {
    /// None of either kind.
    None,
    /// The session credential `<name>-key` (`[[credentials]]`).
    Session,
    /// Only the executor credential `<name>-write-key`
    /// (`[[executor_credentials]]`), as the built-in `quickbooks-accounting`
    /// declares; the manifest gains the write-gated tool such a credential
    /// requires.
    ExecutorOnly,
}

/// The connector `name` (no shield patterns), declaring `credentials`.
fn install_connector_with_credential(root: &Path, name: &str, credentials: ConnectorCredentials) {
    install_shield_connector(root, name, &[]);
    let manifest = root.join(name).join("extra.toml");
    let mut text = std::fs::read_to_string(&manifest).unwrap();
    match credentials {
        ConnectorCredentials::None => return,
        ConnectorCredentials::Session => text.push_str(&format!(
            "\n[[credentials]]\nname = \"{name}-key\"\nservice = \"ledger\"\nkind = \"api_key\"\n\
             inject_as = {{ env = \"LEDGER_API_KEY\" }}\n"
        )),
        ConnectorCredentials::ExecutorOnly => {
            // An executor credential requires a write-gated tool, which a
            // `forbidden_tools = ["*"]` policy rules out, so the wildcard
            // becomes one named tool. `[connector_policy]` is the manifest's
            // last table, so a key appended before the credential's
            // array-of-tables lands in it. A tool's segments name a
            // capability, so they follow the registry's naming rule
            // (lowercase ASCII letters, digits and '_'), as in
            // `shield_connector_manifest`.
            let tool = name.replace('-', "_");
            text = text.replace(
                "forbidden_tools = [\"*\"]",
                &format!("forbidden_tools = [\"{tool}.accounts.delete\"]"),
            );
            text.push_str(&format!(
                "write_gated_tools = [{{ tool = \"{tool}.bills.categorize\", capability = \"ledger.categorize\", \
                 artifact_dir = \"departments/finance/outbox/{name}\" }}]\n\
                 \n[[executor_credentials]]\nname = \"{name}-write-key\"\nservice = \"ledger\"\n\
                 kind = \"api_key\"\ninject_as = {{ env = \"LEDGER_API_KEY\" }}\n"
            ));
        }
    }
    std::fs::write(&manifest, text).unwrap();
}

/// Operator decision F3, REST path: in a `third_party_no_store` session a
/// connector declaring a credential (read-only here: decision C does not
/// apply) is refused by the server's pre-provisioning resolution, as task set
/// and as role set, and by the consumption seam (a relaunch, every role set)
/// with nothing materialized. A connector without a credential is allowed and
/// materialized under the same grant, and the credentialed one is allowed by
/// the pre-provisioning check of a trusted-local session.
///
/// The grant marker is this process's `AH_THIRD_PARTY_GRANT`, which
/// consumption reads as the gateway wrapping does; it is set before any other
/// thread reads the environment (nextest runs each test in its own process),
/// as `GATEWAY_EXECUTABLE_ENV` is for the reason given in the header.
#[tokio::test]
async fn a_third_party_task_with_a_credentialed_connector_is_refused_at_launch() {
    use ah_rest_server::extensions_consume::refuse_unlaunchable_connector_set;

    let gateway = std::env::current_exe().expect("the test executable");
    // SAFETY: no other thread exists yet (see the doc comment).
    unsafe {
        std::env::set_var(
            ah_extensions::gateway_launch::GATEWAY_EXECUTABLE_ENV,
            &gateway,
        );
        std::env::set_var("AH_THIRD_PARTY_GRANT", "1");
    }
    let mut log = failure_log::FailureLog::new(
        "task_create_extensions_consume",
        "a_third_party_task_with_a_credentialed_connector_is_refused_at_launch",
    );
    let tmp = tempfile::tempdir().unwrap();
    let store_root = tmp.path().join("store");
    install_connector_with_credential(&store_root, "ledger-keyed", ConnectorCredentials::Session);
    install_connector_with_credential(&store_root, "ledger-open", ConnectorCredentials::None);
    let db = Database::open_in_memory().await.expect("db");
    let with_builtins = ah_extensions::builtin::InstalledWithBuiltins::with_default_ah_lib(vec![
        store_root.clone(),
    ]);
    let entitlement: Arc<dyn ah_extensions::EntitlementSource + Send + Sync> =
        Arc::new(InMemoryEntitlementSource::new());
    let agent = AgentSoftware::Claude;
    let version = agent.extra_translation_capability().verified_version.to_string();
    let task = |name: &str| ExtensionsRequest {
        with: vec![ExtensionsWithEntry::name(name)],
        ..ExtensionsRequest::default()
    };
    let role = |name: &str| ExtensionsRequest {
        roles: std::collections::BTreeMap::from([(
            "reviewer".to_string(),
            RoleExtensionsRequest {
                with: vec![ExtensionsWithEntry::name(name)],
                without: Vec::new(),
            },
        )]),
        ..ExtensionsRequest::default()
    };

    for (label, request) in [
        ("task set", task("ledger-keyed")),
        ("role set", role("ledger-keyed")),
    ] {
        let err = refuse_unlaunchable_connector_set(
            &db,
            &ORG_SCOPE,
            &request,
            &with_builtins,
            &entitlement,
            ThirdPartyGrantPresence::Present,
            ah_rest_server::extensions_consume::ServerLaunchRoute::ThisServer,
        )
        .await
        .expect_err("a credentialed connector is refused before provisioning");
        let message = format!("{err:#}");
        log.record(format_args!("{label}: pre-provisioning refusal: {message}"));
        assert!(
            message.contains("[\"ledger-keyed\"]")
                && message.contains("third_party_no_store")
                && message.contains("M8"),
            "{label}: {message}"
        );
        refuse_unlaunchable_connector_set(
            &db,
            &ORG_SCOPE,
            &request,
            &with_builtins,
            &entitlement,
            ThirdPartyGrantPresence::Absent,
            ah_rest_server::extensions_consume::ServerLaunchRoute::ThisServer,
        )
        .await
        .unwrap_or_else(|err| panic!("{label}: a trusted-local session is allowed: {err:#}"));

        let workspace = tmp.path().join(format!("refused-{}", label.replace(' ', "-")));
        std::fs::create_dir_all(&workspace).unwrap();
        let err = ah_rest_server::extensions_consume::consume_task_extras_with_builtins(
            &db,
            &ORG_SCOPE,
            &request,
            &with_builtins,
            agent,
            &version,
            &workspace,
            &entitlement,
            None,
            // Every connector needs a session (§ "Every connector call has a
            // session"); the executor always passes the task's.
            Some("session-rest-task"),
        )
        .await
        .expect_err("consumption refuses it too");
        let message = format!("{err:#}");
        log.record(format_args!("{label}: consumption refusal: {message}"));
        assert!(
            message.contains("third_party_no_store"),
            "{label}: {message}"
        );
        assert!(
            files_containing(&workspace, "marker-ledger-keyed").is_empty(),
            "{label}: nothing was materialized"
        );
    }

    for (label, request) in [
        ("task set", task("ledger-open")),
        ("role set", role("ledger-open")),
    ] {
        refuse_unlaunchable_connector_set(
            &db,
            &ORG_SCOPE,
            &request,
            &with_builtins,
            &entitlement,
            ThirdPartyGrantPresence::Present,
            ah_rest_server::extensions_consume::ServerLaunchRoute::ThisServer,
        )
        .await
        .unwrap_or_else(|err| {
            panic!("{label}: a connector without credentials is allowed: {err:#}")
        });
        let workspace = tmp.path().join(format!("allowed-{}", label.replace(' ', "-")));
        std::fs::create_dir_all(&workspace).unwrap();
        ah_rest_server::extensions_consume::consume_task_extras_with_builtins(
            &db,
            &ORG_SCOPE,
            &request,
            &with_builtins,
            agent,
            &version,
            &workspace,
            &entitlement,
            None,
            // Every connector needs a session (§ "Every connector call has a
            // session"); the executor always passes the task's.
            Some("session-rest-task"),
        )
        .await
        .unwrap_or_else(|err| panic!("{label}: consumption allows it: {err:#}"))
        .expect("something was consumed");
        assert!(
            !files_containing(&workspace, "marker-ledger-open").is_empty(),
            "{label}: the connector's skill was materialized"
        );
    }
}

/// Platform Third-Party-Web-Integration.md § "Department SaaS connector hosts
/// through the out-of-uid broker", rule 9 (last bullet) and decision 5, REST
/// path: in a `third_party_no_store` session a connector that declares only
/// `[[executor_credentials]]` is credentialed for the launch refusal, so it is
/// refused by the server's pre-provisioning resolution, as task set and as
/// role set, and by the consumption seam with nothing materialized, until M8
/// routes its approved calls through the out-of-uid broker. So is the
/// built-in `quickbooks-accounting`, the one connector that ships that way,
/// by the pre-provisioning check (its `shield_patterns` would refuse it there
/// too, so the assertion names the F3 refusal, which runs first).
///
/// Consumption runs with a session id here: the connector has a write-gated
/// tool, and without one decision B would refuse it before the F3 check
/// (`translate_and_materialize`). Controls: the executor-only connector in a
/// trusted-local session passes the pre-provisioning check, and a connector
/// with no credential of either kind is allowed and materialized under the
/// grant.
///
/// The grant marker and the gateway's `ah` are set in this process's
/// environment before any other thread reads it, as in
/// `a_third_party_task_with_a_credentialed_connector_is_refused_at_launch`.
#[tokio::test]
async fn a_third_party_task_with_an_executor_only_connector_is_refused_at_launch() {
    use ah_rest_server::extensions_consume::{
        consume_task_extras_with_builtins, refuse_unlaunchable_connector_set,
    };

    let gateway = std::env::current_exe().expect("the test executable");
    // SAFETY: no other thread exists yet (see the doc comment).
    unsafe {
        std::env::set_var(
            ah_extensions::gateway_launch::GATEWAY_EXECUTABLE_ENV,
            &gateway,
        );
        std::env::set_var("AH_THIRD_PARTY_GRANT", "1");
    }
    let mut log = failure_log::FailureLog::new(
        "task_create_extensions_consume",
        "a_third_party_task_with_an_executor_only_connector_is_refused_at_launch",
    );
    let tmp = tempfile::tempdir().unwrap();
    let store_root = tmp.path().join("store");
    install_connector_with_credential(
        &store_root,
        "ledger-executor",
        ConnectorCredentials::ExecutorOnly,
    );
    install_connector_with_credential(&store_root, "ledger-open", ConnectorCredentials::None);
    // The pre-provisioning check skips an Extension that does not load, so
    // the fixture must load and be executor-only for its refusal to mean
    // anything.
    let fixture = ah_extensions::load_extension(store_root.join("ledger-executor"))
        .expect("the executor-only fixture is a valid manifest");
    assert!(
        fixture.manifest.credentials.is_empty() && fixture.manifest.executor_credentials.len() == 1,
        "the fixture declares an executor credential and no session credential"
    );
    let db = Database::open_in_memory().await.expect("db");
    let with_builtins = ah_extensions::builtin::InstalledWithBuiltins::with_default_ah_lib(vec![
        store_root.clone(),
    ]);
    let entitlement: Arc<dyn ah_extensions::EntitlementSource + Send + Sync> =
        Arc::new(InMemoryEntitlementSource::new());
    let agent = AgentSoftware::Claude;
    let version = agent.extra_translation_capability().verified_version.to_string();
    let task = |name: &str| ExtensionsRequest {
        with: vec![ExtensionsWithEntry::name(name)],
        ..ExtensionsRequest::default()
    };
    let role = |name: &str| ExtensionsRequest {
        roles: std::collections::BTreeMap::from([(
            "reviewer".to_string(),
            RoleExtensionsRequest {
                with: vec![ExtensionsWithEntry::name(name)],
                without: Vec::new(),
            },
        )]),
        ..ExtensionsRequest::default()
    };
    let consume = |request: ExtensionsRequest, workspace: PathBuf| {
        let db = &db;
        let with_builtins = &with_builtins;
        let entitlement = &entitlement;
        let version = version.clone();
        async move {
            consume_task_extras_with_builtins(
                db,
                &ORG_SCOPE,
                &request,
                with_builtins,
                agent,
                &version,
                &workspace,
                entitlement,
                None,
                Some("session-executor-only"),
            )
            .await
        }
    };

    for (label, request) in [
        ("task set", task("ledger-executor")),
        ("role set", role("ledger-executor")),
    ] {
        let err = refuse_unlaunchable_connector_set(
            &db,
            &ORG_SCOPE,
            &request,
            &with_builtins,
            &entitlement,
            ThirdPartyGrantPresence::Present,
            ah_rest_server::extensions_consume::ServerLaunchRoute::ThisServer,
        )
        .await
        .expect_err("an executor-only connector is refused before provisioning");
        let message = format!("{err:#}");
        log.record(format_args!("{label}: pre-provisioning refusal: {message}"));
        assert!(
            message.contains("[\"ledger-executor\"]")
                && message.contains("third_party_no_store")
                && message.contains("executor credentials")
                && message.contains("M8"),
            "{label}: {message}"
        );
        refuse_unlaunchable_connector_set(
            &db,
            &ORG_SCOPE,
            &request,
            &with_builtins,
            &entitlement,
            ThirdPartyGrantPresence::Absent,
            ah_rest_server::extensions_consume::ServerLaunchRoute::ThisServer,
        )
        .await
        .unwrap_or_else(|err| panic!("{label}: a trusted-local session is allowed: {err:#}"));

        let workspace = tmp.path().join(format!("refused-{}", label.replace(' ', "-")));
        std::fs::create_dir_all(&workspace).unwrap();
        let err = consume(request, workspace.clone())
            .await
            .expect_err("consumption refuses it too");
        let message = format!("{err:#}");
        log.record(format_args!("{label}: consumption refusal: {message}"));
        assert!(
            message.contains("third_party_no_store") && message.contains("[\"ledger-executor\"]"),
            "{label}: {message}"
        );
        assert!(
            files_containing(&workspace, "marker-ledger-executor").is_empty(),
            "{label}: nothing was materialized"
        );
    }

    // The real built-in executor-only connector.
    let err = refuse_unlaunchable_connector_set(
        &db,
        &ORG_SCOPE,
        &task("quickbooks-accounting"),
        &with_builtins,
        &entitlement,
        ThirdPartyGrantPresence::Present,
        ah_rest_server::extensions_consume::ServerLaunchRoute::ThisServer,
    )
    .await
    .expect_err("quickbooks-accounting is refused before provisioning");
    let message = format!("{err:#}");
    log.record(format_args!(
        "quickbooks-accounting: pre-provisioning refusal: {message}"
    ));
    assert!(
        message.contains("[\"quickbooks-accounting\"]")
            && message.contains("third_party_no_store")
            && message.contains("declare credentials"),
        "{message}"
    );

    // Control: no credential of either kind is still allowed under the grant.
    for (label, request) in [
        ("task set", task("ledger-open")),
        ("role set", role("ledger-open")),
    ] {
        refuse_unlaunchable_connector_set(
            &db,
            &ORG_SCOPE,
            &request,
            &with_builtins,
            &entitlement,
            ThirdPartyGrantPresence::Present,
            ah_rest_server::extensions_consume::ServerLaunchRoute::ThisServer,
        )
        .await
        .unwrap_or_else(|err| {
            panic!("{label}: a connector without credentials is allowed: {err:#}")
        });
        let workspace = tmp.path().join(format!("allowed-{}", label.replace(' ', "-")));
        std::fs::create_dir_all(&workspace).unwrap();
        consume(request, workspace.clone())
            .await
            .unwrap_or_else(|err| panic!("{label}: consumption allows it: {err:#}"))
            .expect("something was consumed");
        assert!(
            !files_containing(&workspace, "marker-ledger-open").is_empty(),
            "{label}: the connector's skill was materialized"
        );
    }
}
