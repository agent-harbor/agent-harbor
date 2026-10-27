// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Enabled-Practices **EP2**: delegated agents are not a launch path for
//! practices (`specs/Enabled-Practices.md` § "Prompt assembly": a Delegated
//! Agent Layer session runs the locked, host-chosen template with the
//! workspace's `AGENTS.md` appended, and receives no base prompt, role prompt
//! or `[[prompt_fragments]]`).
//!
//! The cell bootstraps a real delegated session twice — once under an Agent
//! Harbor home whose configuration enables every built-in Extension and a
//! practice contributing base, role and task fragments, once under a home that
//! disables them all — against a real on-disk SQLite database, and reads the
//! `system_hash` each bootstrap recorded in the audit log.
//!
//! # Mocks
//!
//! The session manager's workspace materializer uses the crate's stub
//! resolvers (`ah_delegated_agent_workspace::stubs`) and the recording
//! `StubSandboxProvisioner`, exactly as `lifecycle_integration.rs` justifies:
//! the literal `AGENTS.md` template consults no resolver, and what is under
//! test is the prompt the bootstrap assembles and records, not a sandbox.
//!
//! The test writes its log under `target/test-logs/enabled-practices-ep2/`
//! and prints the path only on failure.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_delegated_agent_session::{
    ScopeKeyInputs, SessionLookupKey, SessionManager, StubSandboxProvisioner, compute_scope_key,
};
use ah_delegated_agent_workspace::{
    Materializer,
    stubs::{StubGitRunner, StubHttpFetcher, StubKbResolver, StubSecretResolver},
};
use ah_domain_types::delegated_agent::{ContentFormat, SessionScope, WorkspaceTemplateComponent};
use ah_local_db::{
    AuditLogFilter, Database, DelegatedAgentsStore, NewDelegatedAgent, NewWorkspaceTemplate,
    PoolConfig,
};

const TENANT: &str = "00000000-0000-0000-0000-00000000000e";

/// A per-test log, whose path is printed only on failure.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/enabled-practices-ep2");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn record(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write log");
    }
}

impl Drop for TestLog {
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// A fixture practice with a fragment for every target, each carrying a marker
/// that must never reach a delegated session.
const PRACTICE_MANIFEST: &str = r#"name = "ep2-delegated-probe"
version = "1.0.0"
description = "EP2 fixture practice"
categories = ["practice"]

[[prompt_fragments]]
id = "base"
target = "base"
path = "prompts/base.md"

[[prompt_fragments]]
id = "role"
target = "role"
path = "prompts/role.md"

[[prompt_fragments]]
id = "task"
target = "task"
path = "prompts/task.md"
"#;

/// Write an Agent Harbor home whose configuration enables (`true`) or disables
/// (`false`) every built-in Extension and the fixture practice.
fn write_home(home: &Path, enabled: bool) -> Vec<String> {
    let practice = home.join("extensions/ep2-delegated-probe");
    std::fs::create_dir_all(practice.join("prompts")).expect("practice dir");
    std::fs::write(practice.join("extension.toml"), PRACTICE_MANIFEST).expect("manifest");
    for target in ["base", "role", "task"] {
        std::fs::write(
            practice.join(format!("prompts/{target}.md")),
            format!(
                "EP2-DELEGATED-{} fragment text\n",
                target.to_ascii_uppercase()
            ),
        )
        .expect("fragment");
    }
    let catalog =
        ah_extensions::builtin::BuiltinCatalog::discover(&ah_lib_loader::AhLib::embedded());
    let mut names: Vec<String> = catalog.entries().map(|entry| entry.name.clone()).collect();
    names.push("ep2-delegated-probe".to_string());
    let config: String = names
        .iter()
        .map(|name| format!("[extensions.{name}]\nenabled = {enabled}\n\n"))
        .collect();
    std::fs::write(home.join("config.toml"), config).expect("config");
    names
}

/// Bootstrap one delegated session under `home` and answer the recorded
/// `system_hash` and the assembled system prompt.
async fn bootstrap_under(home: &Path) -> (u64, String) {
    // The process-wide home every Agent Harbor reader consults. Each nextest
    // case runs in its own process, so this cell owns the variable.
    std::env::set_var("AH_HOME", home);

    let db_dir = tempfile::tempdir().expect("db dir");
    let url = format!("sqlite:{}", db_dir.path().join("sessions.sqlite").display());
    let db = Database::open(
        &url,
        &PoolConfig {
            min_connections: 1,
            max_connections: 1,
            ..PoolConfig::default()
        },
    )
    .await
    .expect("open db");
    let pool = db.pool().clone();
    let ws_dir = tempfile::tempdir().expect("workspace dir");
    let manager = SessionManager::new(
        Arc::new(pool.clone()),
        Arc::new(Materializer::new(
            Arc::new(StubSecretResolver::new(Vec::<(&str, &[u8])>::new())),
            Arc::new(StubKbResolver::default()),
            Arc::new(StubGitRunner::default()),
            Arc::new(StubHttpFetcher::new(Vec::<(&str, &[u8])>::new())),
        )),
        Arc::new(StubSandboxProvisioner::new()),
        ws_dir.path().to_path_buf(),
        "executor-ep2".into(),
    );

    let store = DelegatedAgentsStore::new(&pool);
    let template = store
        .create_template(&NewWorkspaceTemplate {
            org_id: TENANT.into(),
            name: "tpl".into(),
            description: None,
            components: vec![WorkspaceTemplateComponent::LiteralFile {
                path: "AGENTS.md".into(),
                content: "# Delegated agent policy\n\nAnswer politely.\n".into(),
                format: ContentFormat::Markdown,
                mode: 0o644,
            }],
            ephemeral_dirs: vec![],
            created_by_ah_user_id: "user-1".into(),
        })
        .await
        .expect("template");
    let agent = store.create_agent(&new_agent(&template.id)).await.expect("agent");
    let agent = store.get_agent(&agent.id, TENANT).await.expect("read").expect("agent");
    let inputs = ScopeKeyInputs {
        channel_type: "mastodon",
        install_id: "install-1",
        author: "@alice",
        thread_id: Some("th-ep2"),
        delivery_id: "del-1",
    };
    let scope_key = compute_scope_key(&agent, inputs.clone());
    let handle = manager
        .get_or_create_session(
            &agent,
            SessionLookupKey {
                delegated_agent_id: &agent.id,
                org_id: TENANT,
                scope_key: &scope_key,
                provision_inputs: Some(inputs),
            },
        )
        .await
        .expect("session");
    let boot = manager.bootstrap_runtime(&handle.session).await.expect("bootstrap");

    let filter = AuditLogFilter {
        delegated_agent_id: agent.id.clone(),
        session_id: Some(handle.session.id.clone()),
        since: None,
        until: None,
        kind: Some("agent_runtime_bootstrap".to_string()),
        limit: 50,
        page_cursor: None,
    };
    let mut page = store.list_audit_log(&filter).await.expect("audit log");
    for _ in 0..10 {
        if !page.entries.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        page = store.list_audit_log(&filter).await.expect("audit log");
    }
    let recorded = page
        .entries
        .first()
        .and_then(|entry| entry.payload.get("system_hash"))
        .and_then(serde_json::Value::as_u64)
        .expect("the bootstrap recorded a system_hash");
    assert_eq!(recorded, boot.system_prompt.system_hash);
    (recorded, boot.system_prompt.system)
}

fn new_agent(template_id: &str) -> NewDelegatedAgent {
    use ah_domain_types::delegated_agent::{
        AuditLogLevel, DelegatedAgentStatus, EngagementFilter, OutboundPolicy, SelfReflectionScope,
    };
    NewDelegatedAgent {
        org_id: TENANT.to_string(),
        workspace_id: "ws-1".into(),
        name: "agent-ep2".into(),
        purpose: "test".into(),
        created_by_ah_user_id: "user-1".into(),
        status: DelegatedAgentStatus::Active,
        sandbox_profile_id: "profile-stub".into(),
        workspace_template_id: template_id.into(),
        session_scope: SessionScope::Thread,
        session_ttl_secs: 3600,
        session_max_messages: 30,
        session_max_concurrent: 5,
        ampa_adapter_installs: vec!["install-1".into()],
        custom_tools_per_adapter: std::collections::BTreeMap::new(),
        network_agnostic_tools: vec![],
        external_mcp_tools: vec![],
        self_reflection_tool_enabled: false,
        self_reflection_scope: SelfReflectionScope::OwnActivity,
        self_reflection_max_lookback_days: 30,
        feeds: vec![],
        mention_triggers: vec![],
        follow_list: vec![],
        rate_inbound_per_hour: 100,
        engagement_filter: EngagementFilter::default(),
        outbound_policy: OutboundPolicy::Autonomous,
        output_filters: vec![],
        rate_outbound_per_hour: 10,
        rate_outbound_per_day: 50,
        rate_outbound_per_target_per_day: 3,
        cost_budget_per_month_usd: 50.0,
        display_name: "EP2".into(),
        avatar_url: None,
        bio: None,
        cannot_impersonate: vec![],
        audit_log_level: AuditLogLevel::Summary,
        audit_retention_days: 30,
        allow_lower_tier_sandbox: false,
        allow_wildcard_egress: false,
    }
}

/// A Delegated Agent Layer session bootstrapped with every built-in practice
/// enabled records the same `system_hash` as with none, and its prompt
/// contains no base, role or fragment text.
///
/// @tag ah-delegated-agent-session
/// @tag enabled-practices
/// @tag integration
#[tokio::test]
async fn e2e_practices_delegated_agent_prompt_unaffected() {
    let mut log = TestLog::new("e2e_practices_delegated_agent_prompt_unaffected");
    let enabled_home = tempfile::tempdir().expect("enabled home");
    let disabled_home = tempfile::tempdir().expect("disabled home");
    let names = write_home(enabled_home.path(), true);
    write_home(disabled_home.path(), false);
    log.record(format!("practices toggled: {names:?}"));
    assert!(
        names.len() >= 2,
        "at least one built-in and the fixture practice"
    );

    let (enabled_hash, enabled_prompt) = bootstrap_under(enabled_home.path()).await;
    let (disabled_hash, disabled_prompt) = bootstrap_under(disabled_home.path()).await;
    log.record(format!(
        "enabled: {enabled_hash}\ndisabled: {disabled_hash}\n--- prompt ---\n{enabled_prompt}"
    ));
    assert_eq!(
        enabled_hash, disabled_hash,
        "enabling practices changed a delegated session's system prompt"
    );
    assert_eq!(enabled_prompt, disabled_prompt);
    // The locked template and the workspace policy are what it carries…
    assert!(enabled_prompt.contains("CRITICAL SAFETY RULES"));
    assert!(enabled_prompt.contains("Answer politely."));
    // …and nothing of the base prompts, role prompts or fragments.
    let ah_lib = ah_lib_loader::AhLib::embedded();
    let mut forbidden: Vec<String> = Vec::new();
    for base in ["AH-lite-system-prompt.md", "AH-full-system-prompt.md"] {
        let text = ah_lib.load_path(base).expect("base prompt");
        forbidden.push(text.lines().next().expect("heading").to_string());
    }
    for role in [
        "auditor",
        "implementation",
        "planning",
        "research",
        "reviewer",
        "supervisor",
    ] {
        for tier in ["lite", "full"] {
            let text = ah_lib.role_prompt(role, tier).expect("role prompt");
            forbidden.push(text.lines().next().expect("heading").to_string());
        }
    }
    forbidden.extend(
        [
            "EP2-DELEGATED-BASE",
            "EP2-DELEGATED-ROLE",
            "EP2-DELEGATED-TASK",
        ]
        .map(String::from),
    );
    for text in &forbidden {
        assert!(
            !enabled_prompt.contains(text.as_str()),
            "a delegated session's prompt carries '{text}'"
        );
    }
}
