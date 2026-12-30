// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah extensions connector-call --plan <file>`: run one approved call's
//! connector server in a fresh sandbox, with its executor credentials only
//! through a broker started for the call (Department SaaS Connectors M7e;
//! `specs/Department-SaaS-Connectors.md` § "Approval Proposals", "The stdio
//! executor"; operator decision I and the write-scopes decision of
//! 2026-11-19).
//!
//! An internal command: the server's approved-call executor
//! (`ah_rest_server::operation_effects::call_stdio_connector`) starts it, and
//! nothing else should. The server has already decided everything from its own
//! Extension store and written it into the plan
//! ([`ah_extensions::approved_call::ApprovedCallPlan`]), in a private run
//! directory it owns; this command only carries the plan out:
//!
//! 1. it resolves the planned program (a built-in connector's
//!    `ah-mcp-connector` only beside this `ah`, operator decision S);
//! 2. it enters a delegated cgroup scope, as every sandbox launcher does;
//! 3. it binds the plan's executor credentials from the vault (the passphrase
//!    arrives on the launch-secrets descriptor, never in the environment, and
//!    this command never prompts: its stdin is the connector's) into an egress
//!    broker on the host's loopback (the session broker's code,
//!    [`crate::agent::connector_broker_launch::start_connector_broker`]);
//! 4. it starts the planned command in a **new** Linux sandbox with the
//!    session's profile, a private home and temporary directory in the run
//!    directory, an environment built from nothing but the plan, the
//!    credentials' placeholders, the broker's proxy and CA and the approved
//!    call's key in `AH_CONNECTOR_APPROVED_CALL` (the only process that
//!    sets it; a built-in connector executes a write only then,
//!    [`ah_extensions::approved_call::APPROVED_CALL_ENV`]), and a network
//!    that reaches the broker's port and nothing else (decision X);
//! 5. the sandbox's standard streams are this process's, which are the
//!    server's pipes: the server speaks MCP to the connector directly, and this
//!    process writes nothing to stdout itself.
//!
//! The broker stops and its CA file is removed when the call's server exits;
//! the command exits with the server's status.

use std::path::{Path, PathBuf};

use ah_extensions::approved_call::{APPROVED_CALL_ENV, ApprovedCallPlan};
use anyhow::{Context, Result};
use clap::Args;

/// `ah extensions connector-call` arguments.
#[derive(Args, Debug, Clone)]
pub struct ConnectorCallArgs {
    /// The call's plan (JSON), written by the server in the call's private run
    /// directory, which also holds the sandbox's home and temporary directory.
    #[arg(long, value_name = "FILE")]
    pub plan: PathBuf,
}

impl ConnectorCallArgs {
    /// Run the planned connector server to completion; its exit status.
    pub async fn run(self) -> Result<std::process::ExitStatus> {
        let text = std::fs::read(&self.plan)
            .with_context(|| format!("reading the call's plan {}", self.plan.display()))?;
        let plan: ApprovedCallPlan =
            serde_json::from_slice(&text).context("the call's plan does not parse")?;
        let run_dir = self
            .plan
            .parent()
            .filter(|dir| dir.is_absolute())
            .context("the call's plan must be named by an absolute path in its run directory")?
            .to_path_buf();
        refuse_unless_launcher_broker_may_serve(&plan)?;
        run_planned_call(&plan, &run_dir).await
    }
}

/// Refuse a plan whose session may not use the launcher broker, before
/// anything is started (platform TPWI connector hosts rule 9 and decision 22;
/// DSC M8 item 6 and D7). A session under a third-party grant binds only
/// through the connector broker service, never through the launcher broker
/// this command starts, so its plan is refused here even if a caller other
/// than the server's approved-call path (which refuses it first) hands it
/// over; likewise an unregistered session's plan from a server under a
/// third-party grant.
fn refuse_unless_launcher_broker_may_serve(plan: &ApprovedCallPlan) -> Result<()> {
    match plan.session.launcher_broker_refusal(&plan.connector) {
        Some(refusal) => Err(anyhow::Error::new(refusal)),
        None => Ok(()),
    }
}

/// The program the plan's command names: a built-in connector's bare
/// `ah-mcp-connector` only beside this `ah` (decision S), anything else as
/// declared (`crate::extensions::gateway`'s rule, the session gateway's).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn planned_program(plan: &ApprovedCallPlan) -> Result<PathBuf> {
    use ah_extensions::gateway_launch::{ConnectorOrigin, resolve_connector_server};
    let origin = if plan.builtin {
        ConnectorOrigin::BuiltIn
    } else {
        ConnectorOrigin::Installed
    };
    let ah = match origin {
        ConnectorOrigin::BuiltIn => std::env::current_exe()
            .context("finding this `ah`, beside which a built-in connector's server is")?,
        ConnectorOrigin::Installed => PathBuf::new(),
    };
    Ok(resolve_connector_server(
        &plan.connector,
        origin,
        &plan.command,
        &ah,
    )?)
}

/// Create `dir` owner-only (the run directory's home and temporary directory).
#[cfg(target_os = "linux")]
fn private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    match std::fs::DirBuilder::new().mode(0o700).recursive(true).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).with_context(|| format!("creating {}", dir.display())),
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("restricting {}", dir.display()))
}

/// The connector server's environment: the plan's own server environment,
/// then a private `HOME` and `TMPDIR`, the executor credentials'
/// placeholders in their declared variables, the approved call's key
/// ([`APPROVED_CALL_ENV`], from the plan's `idempotency_key`, which must be a
/// proposal id) and, when there is a broker, its proxy and CA. Nothing of
/// this process's environment is passed on but `PATH`, which an installed
/// connector's bare command is looked up on.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn server_environment(
    plan: &ApprovedCallPlan,
    home: &Path,
    tmp: &Path,
    broker: Option<&crate::agent::extensions_launch::ConnectorBrokerAccess>,
) -> Result<Vec<(String, String)>> {
    let mut env: Vec<(String, String)> = Vec::new();
    let mut set = |key: &str, value: String| {
        env.retain(|(existing, _)| existing != key);
        env.push((key.to_string(), value));
    };
    if let Some(path) = std::env::var_os("PATH") {
        set("PATH", path.to_string_lossy().into_owned());
    }
    set("LANG", "C.UTF-8".to_string());
    for (key, value) in &plan.env {
        set(key, value.clone());
    }
    set("HOME", home.to_string_lossy().into_owned());
    set("TMPDIR", tmp.to_string_lossy().into_owned());
    for binding in &plan.credentials {
        let placeholder =
            ah_domain_types::egress_host::broker_placeholder(&binding.service, &binding.credential)
                .with_context(|| {
                    format!(
                        "executor credential '{}' of connector '{}' has no broker placeholder",
                        binding.credential, plan.connector
                    )
                })?;
        set(&binding.env, placeholder);
    }
    // Set after everything a manifest could name, so nothing replaces it
    // (validation refuses a manifest that names it anyway).
    anyhow::ensure!(
        ah_extensions::proposal::is_proposal_id(&plan.idempotency_key),
        "the call's plan for connector '{}' is not keyed by a proposal id",
        plan.connector
    );
    set(APPROVED_CALL_ENV, plan.idempotency_key.clone());
    if let Some(access) = broker {
        for (key, value) in access.server_env() {
            set(&key, value);
        }
    }
    Ok(env)
}

/// What the call's sandbox hides beside Agent Harbor's own state: every data
/// source, the homes managed for agents, and the credential registry where the
/// host's configuration puts it.
#[cfg(target_os = "linux")]
fn hidden_from_call(run_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut hidden = crate::agent::data_source_grant::directory_exposure(
        &crate::data_access_cmd::configured_data_access_policy(),
        &[],
        &[],
    )?
    .hidden;
    hidden.extend(crate::credentials::sandbox_hiding::hidden_login_paths(
        run_dir,
        &[],
        &[],
    )?);
    Ok(hidden)
}

#[cfg(target_os = "linux")]
async fn run_planned_call(
    plan: &ApprovedCallPlan,
    run_dir: &Path,
) -> Result<std::process::ExitStatus> {
    use crate::agent::connector_broker_launch::{broker_ca_dir, start_connector_broker};
    use crate::credentials::service_credentials::broker_bridge::{
        BindingTable, approved_call_binding_specs,
    };
    use sandbox_core::{ProcessConfig, ProcessEnvironmentPolicy};

    let program = planned_program(plan)?;
    // Every sandbox launcher runs its sandbox in a delegated scope; a process
    // outside one is relaunched into one here, with its argv, environment,
    // standard streams and launch secrets, before anything is started.
    let cgroup_root = crate::sandbox::acquire_delegated_cgroup_root()?;

    let home = run_dir.join("home");
    let tmp = run_dir.join("tmp");
    private_dir(&home)?;
    private_dir(&tmp)?;

    // The broker binds the plan's executor credentials and nothing else; a
    // credential the vault does not hold, or one whose sealed hosts share none
    // with the connector's, fails the call before the server starts.
    let broker = if plan.credentials.is_empty() {
        None
    } else {
        let specs = approved_call_binding_specs(plan);
        let config = llm_api_proxy::connector_broker::ConnectorBrokerConfig::for_session()
            .context("the approved call's egress broker CA")?;
        Some(
            start_connector_broker(
                &specs,
                BindingTable::ApprovedCall,
                &[plan.connector.as_str()],
                || {
                    let credentials =
                        crate::agent::start::AgentStartArgs::credentials_config_from_env()?;
                    crate::agent::start::open_launch_vault_with(
                        &credentials,
                        None,
                        crate::credentials::vault_unlock::PromptPolicy::Never,
                    )
                    .map(|(vault, _)| vault)
                },
                config,
                &broker_ca_dir(&home),
                Some(std::net::IpAddr::V4(sandbox_core::SLIRP_HOST_ADDR)),
            )
            .await
            .with_context(|| {
                format!(
                    "the approved call's egress broker for connector '{}' could not start",
                    plan.connector
                )
            })?,
        )
    };
    let env = server_environment(plan, &home, &tmp, broker.as_ref().map(|b| b.access()))?;

    // SDS7: the call's sandbox is granted no data source.
    let data_source_hidden = hidden_from_call(run_dir)?;
    let mode = if plan.sandbox.static_mode {
        ah_config_types::sandbox::SandboxMode::Static
    } else {
        ah_config_types::sandbox::SandboxMode::Dynamic
    };
    let mount_rw = [run_dir.to_path_buf()];
    let sandbox = crate::sandbox::create_sandbox_from_args_with_cgroup_root(
        true,
        plan.sandbox.allow_containers,
        plan.sandbox.allow_kvm,
        false,
        false,
        &mount_rw,
        &[],
        Some(run_dir),
        &[],
        &data_source_hidden,
        // A connector call has no host view.
        &[],
        &[],
        // No hidden paths of its own: a connector call's sandbox hides what
        // every posture hides and the ungranted data sources above.
        &[],
        cgroup_root,
        // A connector call has no sandbox spec of its own: every resource key
        // takes its host-relative default.
        &ah_config_types::sandbox_defaults::resolve_sandbox_config_for_host(
            ah_config_types::sandbox::SandboxConfig::default(),
            &ah_config_types::sandbox_defaults::SandboxHostCapacity::detect(),
        ),
        mode,
        None,
        None,
    )?
    .dying_with_launcher();

    let mut command = vec![program.to_string_lossy().into_owned()];
    command.extend(plan.args.iter().cloned());
    let host_ports: Vec<u16> = broker.iter().map(|broker| broker.port()).collect();
    let mut sandbox = sandbox
        .with_process_config(ProcessConfig {
            command,
            working_dir: Some(run_dir.to_string_lossy().into_owned()),
            env,
            tmpfs_size: None,
            net_isolation: true,
            allow_internet: true,
            agentharborfs_overlay: None,
            agentharborfs_interpose_runtime_dir: None,
            allow_containers: plan.sandbox.allow_containers,
            init_files: Vec::new(),
            // Deny by default: the only address admitted is the host's, and
            // of the host only the broker's port (`with_host_loopback_ports`
            // below; with no broker no port is named and the host is not
            // reachable either). No SaaS host is allowlisted (decision X): a
            // direct call would carry only a placeholder.
            egress_allowlist_ips: vec![std::net::IpAddr::V4(sandbox_core::SLIRP_HOST_ADDR)],
            egress_allowlist_hosts: Vec::new(),
            dns_upstream: None,
            dns_min_ttl_secs: None,
            resolver_control_fd: None,
        })
        .with_process_environment_policy(ProcessEnvironmentPolicy::Clear)
        .with_host_loopback_ports(host_ports);

    tracing::info!(
        target: "ah::extensions::connector_call",
        connector = %plan.connector,
        server = %plan.server,
        executor_credentials = plan.credentials.len(),
        "Starting an approved call's connector server in a new sandbox"
    );
    let status = sandbox.exec_process_status().await;
    if let Err(error) = sandbox.stop() {
        tracing::warn!(error = %error, "the approved call's sandbox cgroup cleanup failed");
    }
    if let Err(error) = sandbox.cleanup().await {
        tracing::warn!(error = %error, "the approved call's sandbox cleanup failed");
    }
    drop(broker);
    status.context("the approved call's connector server could not run in its sandbox")
}

#[cfg(not(target_os = "linux"))]
async fn run_planned_call(
    plan: &ApprovedCallPlan,
    _run_dir: &Path,
) -> Result<std::process::ExitStatus> {
    anyhow::bail!(
        "connector '{}': the approved-call executor runs a connector only in a Linux sandbox, \
         and this host has none",
        plan.connector
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_extensions::approved_call::{
        ApprovedCallSandbox, ApprovedCallSession, ExecutorCredentialBinding,
    };

    fn plan() -> ApprovedCallPlan {
        ApprovedCallPlan {
            connector: "ledger".into(),
            idempotency_key: "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B".into(),
            builtin: false,
            server: "ledger".into(),
            command: "ledger-server".into(),
            args: vec![],
            env: [
                ("LEDGER_REGION".to_string(), "eu".to_string()),
                ("HOME".to_string(), "/declared/home".to_string()),
            ]
            .into(),
            credentials: vec![ExecutorCredentialBinding {
                service: "ledger".into(),
                credential: "ledger-write".into(),
                env: "LEDGER_API_KEY".into(),
            }],
            allowed_egress_hosts: vec!["api.ledger.test".into()],
            sandbox: ApprovedCallSandbox::default(),
            session: ApprovedCallSession::unregistered_on_trusted_server(),
            upstream_tools: Default::default(),
        }
    }

    /// Platform TPWI connector hosts rule 9 (decision 22, DSC D7): the
    /// command refuses a plan of a session under a third-party grant, and an
    /// unregistered session's plan from a server under a grant, naming the
    /// refusal; a trusted session's plan, registered or not on a trusted
    /// server, is not refused.
    #[test]
    fn the_launcher_broker_never_serves_a_third_party_sessions_plan() {
        use ah_extensions::approved_call::{
            SessionConnectorRecord, SessionTrustClassId, THIRD_PARTY_CALL_NOT_SENT,
            UNREGISTERED_SESSION_NOT_SENT,
        };
        let with = |session| ApprovedCallPlan { session, ..plan() };
        let registered = |trust_class, third_party_grant| ApprovedCallSession::Registered {
            record: SessionConnectorRecord {
                trust_class,
                third_party_grant,
                frozen_bindings: vec![],
            },
        };
        let refused = refuse_unless_launcher_broker_may_serve(&with(registered(
            SessionTrustClassId::ThirdPartyNoStore,
            true,
        )))
        .expect_err("a third-party session's plan");
        assert!(
            refused.to_string().contains(THIRD_PARTY_CALL_NOT_SENT),
            "{refused}"
        );
        assert!(refused.to_string().contains("rule 9"), "{refused}");
        let refused =
            refuse_unless_launcher_broker_may_serve(&with(ApprovedCallSession::Unregistered {
                server_under_third_party_grant: true,
            }))
            .expect_err("an unregistered session's plan from a server under a grant");
        assert!(
            refused.to_string().contains(UNREGISTERED_SESSION_NOT_SENT),
            "{refused}"
        );
        refuse_unless_launcher_broker_may_serve(&with(registered(
            SessionTrustClassId::TrustedLocal,
            false,
        )))
        .expect("a trusted session's plan");
        refuse_unless_launcher_broker_may_serve(&plan()).expect("an unregistered session's plan");
    }

    /// The server's environment holds the executor credential's placeholder
    /// (never a secret), a private home that a declared `HOME` cannot
    /// replace, and nothing of this process's environment but `PATH`.
    #[test]
    fn the_server_environment_is_the_plans_and_placeholders_only() {
        let env = server_environment(
            &plan(),
            Path::new("/run/call/home"),
            Path::new("/run/call/tmp"),
            None,
        )
        .unwrap();
        let get = |key: &str| env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        assert_eq!(
            get("LEDGER_API_KEY"),
            Some("ah_broker_ref:ledger:ledger-write")
        );
        assert_eq!(get("HOME"), Some("/run/call/home"));
        assert_eq!(get("TMPDIR"), Some("/run/call/tmp"));
        assert_eq!(get("LEDGER_REGION"), Some("eu"));
        assert_eq!(
            get(APPROVED_CALL_ENV),
            Some("prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B"),
            "the approved call's key, from the plan"
        );
        let allowed = [
            "PATH",
            "LANG",
            "LEDGER_REGION",
            "HOME",
            "TMPDIR",
            "LEDGER_API_KEY",
            APPROVED_CALL_ENV,
        ];
        for (key, _) in &env {
            assert!(
                allowed.contains(&key.as_str()),
                "{key} leaked into the server"
            );
        }
    }

    /// A plan not keyed by a proposal id gives the server no approved call:
    /// the command refuses it.
    #[test]
    fn a_plan_not_keyed_by_a_proposal_id_is_refused() {
        for bad in ["", "prop_1", "x\ny"] {
            let mut plan = plan();
            plan.idempotency_key = bad.into();
            assert!(
                server_environment(&plan, Path::new("/h"), Path::new("/t"), None).is_err(),
                "{bad:?}"
            );
        }
    }

    /// The call's sandbox hides the homes managed for agents and the
    /// registry. This is the list the call hands to its sandbox; that a
    /// sandbox applies such a list is tested with real sandboxes in
    /// `tests/sandbox_hidden_logins_linux.rs`.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial(env)]
    fn the_calls_sandbox_hides_the_logins() {
        use crate::test_env::{EnvSnapshot, TestUserProfile};
        let _env = EnvSnapshot::take();
        let profile = TestUserProfile::enter_with_home();
        let base = profile.path().canonicalize().expect("resolve the temporary folder");
        std::env::set_var(ah_core::AH_TEST_HOME_ENV, base.join("home"));
        std::env::remove_var(crate::agent::start::CREDENTIALS_STORAGE_OVERRIDE_ENV);
        let hidden = hidden_from_call(&base.join("run")).expect("the places are known");
        for name in ["agents", "host-home-credentials", "credentials"] {
            let folder = base.join("ah-home").join(name);
            assert!(hidden.contains(&folder), "{name} is missing: {hidden:?}");
        }
    }

    /// An installed connector's command keeps the ordinary resolution.
    #[test]
    fn an_installed_connectors_program_is_its_declared_command() {
        assert_eq!(
            planned_program(&plan()).unwrap(),
            PathBuf::from("ledger-server")
        );
    }
}
