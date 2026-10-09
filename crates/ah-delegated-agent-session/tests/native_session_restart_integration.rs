// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session reuse across a process restart with the production
//! [`LinuxSandboxProvisioner`] (Bwrap-Retirement M2).
//!
//! A restart is modelled as dropping the [`SessionManager`] and its
//! provisioner and building fresh ones over the same on-disk SQLite
//! database and workspace root: everything in memory is gone, and only
//! the persisted session rows remain, as after a real restart.
//!
//! Nothing on the sandbox path is mocked: sessions run in real
//! sandbox-core sandboxes (unprivileged namespaces, real mounts,
//! seccomp), and the session rows live in a real SQLite database.  The
//! [`Materializer`]'s resolver traits are the crate's stubs, which is
//! justified because the template is a single literal `AGENTS.md`
//! (no secret, knowledge base, git or HTTP component is resolved), so
//! the stubs are never consulted.  As in
//! `tests/sandbox_boundary_integration.rs`, unprivileged user
//! namespaces are a hard requirement, not a skip.
//!
//! Each test writes its full output to a unique log under
//! `target/test-logs/ah-delegated-agent-session/` and names it on
//! failure.

#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_delegated_agent_session::{
    DEFAULT_TIGHT_PROFILE, LinuxSandboxProvisioner, MASTODON_EGRESS_PROFILE,
    SANDBOX_ADOPTION_REFUSED_AUDIT_KIND, SandboxHandle, SandboxOutput, ScopeKeyInputs,
    SessionCommand, SessionHandle, SessionLookupKey, SessionManager, compute_scope_key,
    test_support::sample_agent_with_scope,
};
use ah_delegated_agent_workspace::{
    Materializer,
    stubs::{StubGitRunner, StubHttpFetcher, StubKbResolver, StubSecretResolver},
};
use ah_domain_types::delegated_agent::{
    AuditLogLevel, ContentFormat, DelegatedAgent, DelegatedAgentStatus, EngagementFilter,
    OutboundPolicy, SelfReflectionScope, SessionScope, SessionState, WorkspaceTemplateComponent,
};
use ah_local_db::{
    AuditLogFilter, Database, DelegatedAgentsStore, NewDelegatedAgent, NewWorkspaceTemplate,
    PoolConfig,
};
use tempfile::TempDir;

const TENANT: &str = "00000000-0000-0000-0000-00000000000a";

/// A per-test log file; assertion failures name it.
struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-delegated-agent-session");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let path = directory.join(format!("{test_name}-{}.log", unique_token()));
        let file = std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique test log");
        Self { file, path }
    }

    fn note(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write test log");
        self.file.flush().expect("flush test log");
    }

    fn record(&mut self, label: &str, output: &SandboxOutput) {
        self.note(format!(
            "== {label}\nstatus={:?} timed_out={}\n-- stdout\n{}\n-- stderr\n{}",
            output.status,
            output.timed_out,
            output.stdout_lossy(),
            output.stderr_lossy()
        ));
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        format!("full output in {} ({size} bytes)", self.path.display())
    }
}

/// Assert, pointing at the test log on failure.
macro_rules! check {
    ($log:expr, $cond:expr, $($fmt:tt)+) => {
        if !$cond {
            panic!("{}; {}", format!($($fmt)+), $log.hint());
        }
    };
}

fn unique_token() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos())
    )
}

/// What survives a restart: the database and the workspace root.
struct Persistent {
    pool: sqlx::AnyPool,
    workspace_root: TempDir,
    _db_dir: TempDir,
}

async fn persistent_state() -> Persistent {
    let db_dir = tempfile::tempdir().expect("db tempdir");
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
    Persistent {
        pool: db.pool().clone(),
        workspace_root: tempfile::tempdir().expect("workspace root"),
        _db_dir: db_dir,
    }
}

/// One "process": a manager and the native provisioner it owns.
fn boot(state: &Persistent) -> (SessionManager, Arc<LinuxSandboxProvisioner>) {
    let provisioner = Arc::new(LinuxSandboxProvisioner::new());
    let materializer = Arc::new(Materializer::new(
        Arc::new(StubSecretResolver::new(Vec::<(&str, &[u8])>::new())),
        Arc::new(StubKbResolver::default()),
        Arc::new(StubGitRunner::default()),
        Arc::new(StubHttpFetcher::new(Vec::<(&str, &[u8])>::new())),
    ));
    let manager = SessionManager::new(
        Arc::new(state.pool.clone()),
        materializer,
        provisioner.clone(),
        state.workspace_root.path().to_path_buf(),
        "executor-test".into(),
    );
    (manager, provisioner)
}

/// Seed an agent with the given Wave F sandbox profile.
async fn seed_agent(pool: &sqlx::AnyPool, sandbox_profile_id: &str) -> DelegatedAgent {
    let store = DelegatedAgentsStore::new(pool);
    let template = store
        .create_template(&NewWorkspaceTemplate {
            org_id: TENANT.into(),
            name: "tpl-native".into(),
            description: None,
            components: vec![WorkspaceTemplateComponent::LiteralFile {
                path: "AGENTS.md".into(),
                content: "# agent\n".into(),
                format: ContentFormat::Markdown,
                mode: 0o644,
            }],
            ephemeral_dirs: vec![],
            created_by_ah_user_id: "user-1".into(),
        })
        .await
        .expect("create template");
    let sample = sample_agent_with_scope(SessionScope::Thread);
    let agent = store
        .create_agent(&NewDelegatedAgent {
            org_id: TENANT.into(),
            workspace_id: sample.workspace_id,
            name: format!("agent-{sandbox_profile_id}"),
            purpose: sample.purpose,
            created_by_ah_user_id: sample.created_by_ah_user_id,
            status: DelegatedAgentStatus::Active,
            sandbox_profile_id: sandbox_profile_id.into(),
            workspace_template_id: template.id,
            session_scope: SessionScope::Thread,
            session_ttl_secs: 3600,
            session_max_messages: sample.session_max_messages,
            session_max_concurrent: 5,
            ampa_adapter_installs: sample.ampa_adapter_installs,
            custom_tools_per_adapter: BTreeMap::new(),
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
            display_name: sample.display_name,
            avatar_url: None,
            bio: None,
            cannot_impersonate: vec![],
            audit_log_level: AuditLogLevel::Summary,
            audit_retention_days: 30,
            allow_lower_tier_sandbox: false,
            allow_wildcard_egress: false,
        })
        .await
        .expect("create agent");
    store
        .get_agent(&agent.id, TENANT)
        .await
        .expect("load agent")
        .expect("agent exists")
}

fn inputs(thread: &str) -> ScopeKeyInputs<'_> {
    ScopeKeyInputs {
        channel_type: "mastodon",
        install_id: "install-1",
        author: "@alice",
        thread_id: Some(thread),
        delivery_id: "del-1",
    }
}

async fn session_for(
    manager: &SessionManager,
    agent: &DelegatedAgent,
    thread: &str,
) -> SessionHandle {
    let scope_key = compute_scope_key(agent, inputs(thread));
    manager
        .get_or_create_session(
            agent,
            SessionLookupKey {
                delegated_agent_id: &agent.id,
                org_id: TENANT,
                scope_key: &scope_key,
                provision_inputs: Some(inputs(thread)),
            },
        )
        .await
        .expect("get or create session")
}

/// The boundary probe: workspace write, `/nix` write, network
/// interfaces and resolution of the names the Wave F profiles care
/// about.  One marker line per fact.
fn boundary_probe(token: &str) -> SessionCommand {
    let script = format!(
        r#"
        echo ok > probe-{token}.txt && echo WS_WROTE
        if (echo evil > /nix/escape-marker-{token}) 2>/dev/null; then echo NIX_WROTE; else echo NIX_DENIED; fi
        while IFS=: read -r name rest; do
            [ -n "$rest" ] && echo "IFACE $(echo $name)"
        done < /proc/net/dev
        for host in mastodon.social example.com; do
            if line=$(getent hosts "$host"); then echo "RESOLVED $host $line"; else echo "UNRESOLVED $host"; fi
        done
        "#
    );
    SessionCommand::new(["sh", "-c", &script])
        .env("PATH", std::env::var("PATH").expect("PATH is set"))
}

fn facts(output: &SandboxOutput) -> Vec<String> {
    output
        .stdout_lossy()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// An Active session created before a restart is reused after it: the
/// manager re-admits its persisted handle through the fresh native
/// provisioner, and commands run in a sandbox with the same boundary
/// (workspace writable, `/nix` read-only, only loopback, and only
/// `mastodon.social` resolving for `mastodon-egress`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_active_session_is_reused_after_a_restart() {
    let mut log = TestLog::new("native_active_session_is_reused_after_a_restart");
    let state = persistent_state().await;
    let agent = seed_agent(&state.pool, MASTODON_EGRESS_PROFILE).await;
    let token = unique_token();

    let (first_manager, first_provisioner) = boot(&state);
    let created = session_for(&first_manager, &agent, "th-restart").await;
    log.note(format!("created: {:?}", created.sandbox));
    assert!(created.created);
    let before = first_provisioner
        .run(
            &created.sandbox,
            &boundary_probe(&token),
            Some(Duration::from_secs(60)),
        )
        .await
        .expect("run before the restart");
    log.record("before restart", &before);
    drop(first_manager);
    drop(first_provisioner);

    let (manager, provisioner) = boot(&state);
    let reused = session_for(&manager, &agent, "th-restart").await;
    log.note(format!("reused: {:?}", reused.sandbox));
    check!(log, !reused.created, "the active session must be reused");
    check!(
        log,
        reused.session.id == created.session.id && reused.sandbox == created.sandbox,
        "the reused session must carry the persisted handle"
    );
    check!(
        log,
        provisioner.is_live(&reused.sandbox),
        "reuse must re-admit the handle"
    );
    check!(
        log,
        provisioner.config(&reused.sandbox).expect("config")
            == LinuxSandboxProvisioner::config_for_profile(
                MASTODON_EGRESS_PROFILE,
                &created.sandbox.workspace_path
            )
            .expect("profile config"),
        "the re-admitted configuration must be the profile's"
    );

    let after = provisioner
        .run(
            &reused.sandbox,
            &boundary_probe(&token),
            Some(Duration::from_secs(60)),
        )
        .await
        .expect("run after the restart");
    log.record("after restart", &after);
    check!(log, after.success(), "the probe must succeed");
    check!(
        log,
        facts(&after) == facts(&before),
        "the boundary changed across the restart"
    );
    let stdout = after.stdout_lossy();
    check!(log, stdout.contains("WS_WROTE"), "workspace writable");
    check!(log, stdout.contains("NIX_DENIED"), "/nix read-only");
    let ifaces: Vec<&str> =
        stdout.lines().map(str::trim).filter(|l| l.starts_with("IFACE ")).collect();
    check!(log, ifaces == ["IFACE lo"], "only loopback: {ifaces:?}");
    check!(
        log,
        stdout
            .lines()
            .any(|l| l.trim().starts_with("RESOLVED mastodon.social 127.0.0.1"))
            && stdout.contains("UNRESOLVED example.com"),
        "only mastodon.social may resolve"
    );
    check!(
        log,
        created.sandbox.workspace_path.join(format!("probe-{token}.txt")).is_file(),
        "the workspace write must reach the host"
    );

    manager
        .terminate(
            &reused.session.id,
            ah_delegated_agent_session::TerminationReason::OperatorPaused,
            None,
        )
        .await
        .expect("terminate");
    check!(
        log,
        !provisioner.is_live(&reused.sandbox),
        "terminate must tear the handle down"
    );
}

/// After a restart, an Active row whose persisted handle was tampered
/// with (a wider profile; a workspace outside the workspace root) is
/// never run: the manager retires it (Terminated, with an audit row
/// naming the refusal) and provisions a fresh session with the agent's
/// own profile under the root.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tampered_session_row_is_retired_after_a_restart() {
    let mut log = TestLog::new("tampered_session_row_is_retired_after_a_restart");
    let state = persistent_state().await;
    let agent = seed_agent(&state.pool, DEFAULT_TIGHT_PROFILE).await;
    let outside_dir = tempfile::tempdir().expect("directory outside the root");
    let outside = std::fs::canonicalize(outside_dir.path()).expect("canonical");

    let (first_manager, _first_provisioner) = boot(&state);
    let mut originals = Vec::new();
    for thread in ["th-widened", "th-escaped"] {
        originals.push(session_for(&first_manager, &agent, thread).await);
    }
    drop(first_manager);

    let tampered: Vec<SandboxHandle> = vec![
        SandboxHandle {
            kind: format!("linux-native:{MASTODON_EGRESS_PROFILE}"),
            ..originals[0].sandbox.clone()
        },
        SandboxHandle {
            workspace_path: outside.clone(),
            ..originals[1].sandbox.clone()
        },
    ];
    for (original, handle) in originals.iter().zip(&tampered) {
        sqlx::query("UPDATE delegated_agent_sessions SET sandbox_handle = ? WHERE id = ?")
            .bind(serde_json::to_vec(handle).expect("encode handle"))
            .bind(&original.session.id)
            .execute(&state.pool)
            .await
            .expect("tamper with the session row");
    }

    let (manager, provisioner) = boot(&state);
    let store = DelegatedAgentsStore::new(&state.pool);
    for ((thread, original), handle) in
        ["th-widened", "th-escaped"].iter().zip(&originals).zip(&tampered)
    {
        let fresh = session_for(&manager, &agent, thread).await;
        log.note(format!(
            "{thread}: tampered {handle:?} -> fresh {:?}",
            fresh.sandbox
        ));
        check!(
            log,
            fresh.created && fresh.session.id != original.session.id,
            "{thread}: a tampered row must not be reused"
        );
        check!(
            log,
            fresh.sandbox.kind == format!("linux-native:{DEFAULT_TIGHT_PROFILE}")
                && fresh.sandbox.workspace_path.parent()
                    == Some(std::fs::canonicalize(state.workspace_root.path()).unwrap().as_path()),
            "{thread}: the fresh session must have the agent's profile under the root"
        );
        check!(
            log,
            !provisioner.is_live(handle),
            "{thread}: the tampered handle must not be live"
        );
        let err = provisioner
            .run(handle, &boundary_probe("x"), None)
            .await
            .expect_err("a tampered handle must not run");
        check!(log, err.message.contains("not live"), "{thread}: {err}");

        let row = store
            .get_session(&original.session.id)
            .await
            .expect("load row")
            .expect("row exists");
        check!(
            log,
            row.state == SessionState::Terminated,
            "{thread}: the tampered row must be terminated, not {:?}",
            row.state
        );
        let audit = store
            .list_audit_log(&AuditLogFilter {
                delegated_agent_id: agent.id.clone(),
                session_id: Some(original.session.id.clone()),
                since: None,
                until: None,
                kind: Some(SANDBOX_ADOPTION_REFUSED_AUDIT_KIND.to_string()),
                limit: 50,
                page_cursor: None,
            })
            .await
            .expect("list audit log");
        log.note(format!("{thread}: audit {:?}", audit.entries));
        check!(
            log,
            audit.entries.len() == 1
                && audit.entries[0].payload["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("refusing to adopt")),
            "{thread}: the refusal must be audited"
        );

        let output = provisioner
            .run(
                &fresh.sandbox,
                &boundary_probe(&unique_token()),
                Some(Duration::from_secs(60)),
            )
            .await
            .expect("run in the fresh session");
        log.record(thread, &output);
        let stdout = output.stdout_lossy();
        check!(
            log,
            output.success()
                && stdout.contains("UNRESOLVED mastodon.social")
                && stdout.contains("NIX_DENIED"),
            "{thread}: the fresh session must be default-tight"
        );
    }
    check!(
        log,
        std::fs::read_dir(&outside).expect("list outside").next().is_none(),
        "nothing may be written outside the workspace root"
    );
}
