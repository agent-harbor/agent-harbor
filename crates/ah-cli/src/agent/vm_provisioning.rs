// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LR2 host-side glue: provision a fresh VM, mint its enrollment-token
//! JWT, stage it via the BI1 renderer, boot the VM, await enrollment via
//! M14's `ExecutorPresenceRegistry`, then dispatch the agent invocation
//! as a session over the established executor channel.
//!
//! This module is the LR2 deliverable from
//! `milestones/Legacy-Retirement-Integration.plan.org`. LR4 removed the
//! legacy M4–M6 SSH-tunnel + Tart `--dir` cred-mount transport entirely
//! and replaced LR2's `PlaceholderDispatcher` with the production
//! [`QuicExecuteAgentDispatcher`] that ships an `ExecuteAgent` pull-RPC
//! over the established QUIC enrollment channel.
//!
//! # Surface
//!
//! - [`VmSessionLaunchConfig`] — caller-supplied parameters for one
//!   end-to-end provisioning attempt.
//! - [`run_session_via_enrolled_vm`] — the orchestrator: mint → render →
//!   boot → await-enrollment → dispatch. Returns the agent process exit
//!   status.
//! - [`stage_for_vm`] — the mint+render slice exposed separately so the
//!   first verification test can assert on the staged artifacts without
//!   booting anything.
//! - [`QuicExecuteAgentDispatcher`] (LR4) — the production
//!   [`AgentSessionDispatcher`] that sends `PullRpcRequest::ExecuteAgent`
//!   over the M15 QUIC channel and streams the captured stdout/stderr
//!   back to the caller's terminal.
//!
//! # Test surface
//!
//! Production callers should rely on
//! [`VmSessionLaunchConfig::new`] +
//! [`VmSessionLaunchConfig::with_agent_args`]. Tests use the more
//! invasive [`VmStageConfig::for_test`] which lets the caller plug in:
//!
//! 1. A [`TartOrchestrator`] handle (typically
//!    `TartOrchestrator::for_test_no_tart_binary()`).
//! 2. An explicit [`BootstrapTokenIssuer`] so the test can validate the
//!    minted JWT against a known secret.
//! 3. An explicit
//!    [`ExecutorPresenceRegistry`] so the test can register a synthetic
//!    executor while [`run_session_via_enrolled_vm`] is waiting on it.
//!
//! The production path constructs a fresh ephemeral
//! `BootstrapTokenIssuer` + `ExecutorPresenceRegistry` for now — LR3
//! plumbs them in from the live `ah server start` AppState so the in-VM
//! daemon's redeemed JWT and the host's mint share a secret. Until then,
//! the production path's enrollment-await loop will time out and surface
//! a clear error so the user is never silently bounced through a stub.
//!
//! # LR3 update — REST-thin-client path
//!
//! LR3 adds a parallel entry point,
//! [`launch_vm_session_via_rest`], that POSTs to the daemon's new
//! `POST /api/v1/vm-sessions/launch` endpoint. The daemon holds the
//! live token issuer + presence registry, so the mint + await steps
//! resolve correctly across process boundaries. The CLI's
//! `start.rs::run_vm_task` now routes through this path when a
//! daemon URL is on hand; the in-process LR2 path remains for tests
//! that drive `vm_provisioning` end-to-end without spinning up a
//! REST server.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use ah_domain_types::AgentSoftware;
use ah_executor_control_proto::{
    AgentCredentialEnv, AgentCredentialFile, AgentExitPayload, AgentOutputFile, PullRpcRequest,
    PullRpcResponse, unary_call,
};
use ah_rest_server::enrollment::tokens::{
    BootstrapTokenClaims, BootstrapTokenIssuer, BootstrapTokenScope,
};
use ah_rest_server::executor_presence::{
    ExecutorPresence, ExecutorPresenceRegistry, PresenceConfig,
};
use ah_rest_server::handlers::vm_sessions::{launch_session_id, vm_session_bootstrap_scope};
use ah_vm::VmCreateOptions;
use ah_vm::backends::tart::TartOrchestrator;
use anyhow::{Context, Result, anyhow};

use super::start::AgentStartArgs;

/// Default tenant id stamped onto a minted bootstrap token when the
/// caller hasn't pinned one.
///
/// Must match the fleet server's dev/default tenant so the
/// post-enrollment Hello is accepted after JWT redemption.
const DEFAULT_TENANT_ID: &str = ah_local_db::DEFAULT_TENANT_ID;

/// Default project id stamped onto a minted bootstrap token. Kept
/// distinct from the tenant so the minted JWT looks similar to one a
/// real cloud platform would issue.
const DEFAULT_PROJECT_ID: &str = "ah-local-default";

/// How long [`run_session_via_enrolled_vm`] waits for the in-VM
/// executor to register against the presence registry before giving up.
/// Mirrors the 60 s the LR2 plan spec calls out.
const DEFAULT_ENROLLMENT_TIMEOUT: Duration = Duration::from_secs(60);

/// How often the enrollment-await loop polls the presence registry.
/// Tight enough that test #2 sees a registration land within a second
/// of the synthetic enrollment.
const ENROLLMENT_POLL_INTERVAL: Duration = Duration::from_millis(100);

// ---------------------------------------------------------------------------
// Public config types
// ---------------------------------------------------------------------------

/// Parameters for one end-to-end LR2 launch attempt.
///
/// Constructed via [`VmSessionLaunchConfig::new`] and threaded through
/// [`run_session_via_enrolled_vm`]. Tests can additionally inject the
/// internal handles via [`VmSessionLaunchConfig::with_handles`].
pub struct VmSessionLaunchConfig {
    /// Which VM backend to use. Today only `"tart"` is wired — `"lima"`
    /// and `"qemu"` get a clear "not implemented for LR2" error so the
    /// caller knows the new path is opt-in per orchestrator.
    pub vm_orchestrator: String,
    /// Stable VM identifier — surfaced in the JWT's `vm_id` claim and
    /// in the share directory name so a multi-VM host can keep them
    /// straight.
    pub vm_name: String,
    /// Base URL of the local AH REST server the in-VM daemon will dial
    /// to redeem the bootstrap token. Recorded in the staged
    /// `bootstrap.json`.
    pub server_url: String,
    /// SHA-256 (lowercase hex) of the server's TLS leaf cert. Pinned
    /// in the bootstrap payload so the in-VM daemon can refuse to talk
    /// to a MITM.
    pub server_ca_pin_sha256: String,
    /// Which agent the host will dispatch to once the VM enrolls.
    pub agent: AgentSoftware,
    /// Full `ah agent start` argument bundle, forwarded into the
    /// in-VM session once dispatch fires.
    pub args: AgentStartArgs,
    /// LR2 handles. Production wiring creates an ephemeral pair on
    /// each launch (LR3 will share the daemon's). Tests inject their
    /// own to drive the await loop deterministically.
    handles: VmSessionHandles,
}

/// Shared dependencies — pulled out into their own struct so tests can
/// build them independently from the user-visible config fields.
pub struct VmSessionHandles {
    /// Mints per-VM bootstrap tokens (M13). Shared with the live
    /// server's `POST /executors/enroll` validator in LR3.
    pub token_issuer: Arc<BootstrapTokenIssuer>,
    /// Tracks per-executor presence (M14). The await-enrollment loop
    /// polls `snapshot(vm_id)` until the in-VM daemon registers.
    pub presence_registry: Arc<ExecutorPresenceRegistry>,
    /// Agent dispatcher. Production wraps the live executor pull-RPC
    /// channel via [`QuicExecuteAgentDispatcher`]; tests substitute a
    /// mock that records the call.
    pub dispatcher: Arc<dyn AgentSessionDispatcher>,
    /// Optional override for the enrollment-await window. `None` uses
    /// [`DEFAULT_ENROLLMENT_TIMEOUT`]; tests shorten it so they can
    /// exercise the timeout path without sleeping 60 s.
    pub enrollment_timeout: Option<Duration>,
}

impl Default for VmSessionHandles {
    fn default() -> Self {
        Self {
            token_issuer: Arc::new(BootstrapTokenIssuer::new_ephemeral()),
            presence_registry: Arc::new(
                ExecutorPresenceRegistry::new(PresenceConfig::production()),
            ),
            // The production path swaps this for a real
            // `QuicExecuteAgentDispatcher` once a live QUIC connection
            // to the enrolled VM is on hand. The placeholder mock here
            // is exclusively a unit-test convenience.
            dispatcher: Arc::new(PlaceholderDispatcher::ok()),
            enrollment_timeout: None,
        }
    }
}

impl VmSessionLaunchConfig {
    /// Build a production-style config with default ephemeral handles.
    /// LR3 will swap the ephemeral handles for the live daemon's.
    pub fn new(vm_orchestrator: String, vm_name: String, agent: AgentSoftware) -> Self {
        Self {
            vm_orchestrator,
            vm_name,
            // LR3 fills these in from the live server config; the LR2
            // production path doesn't have a way to reach the daemon's
            // own URL yet, so we use a clearly-bogus placeholder. Tests
            // override via `with_server_url`.
            server_url: "https://127.0.0.1:0".to_string(),
            server_ca_pin_sha256: String::new(),
            agent,
            args: AgentStartArgs::default_for_vm_provisioning(),
            handles: VmSessionHandles::default(),
        }
    }

    /// Attach the full agent-start arg bundle that production callers
    /// resolve via clap. Tests typically use [`new`] + the default
    /// `AgentStartArgs`.
    pub fn with_agent_args(mut self, args: AgentStartArgs) -> Self {
        self.args = args;
        self
    }

    /// Pin the host server URL recorded in the staged bootstrap
    /// payload. Tests verify the in-VM daemon would dial this exact
    /// address.
    pub fn with_server_url(mut self, url: impl Into<String>) -> Self {
        self.server_url = url.into();
        self
    }

    /// Pin the TLS leaf-cert pin recorded in the staged payload.
    pub fn with_server_ca_pin(mut self, pin: impl Into<String>) -> Self {
        self.server_ca_pin_sha256 = pin.into();
        self
    }

    /// Swap the shared handles (token issuer, presence registry,
    /// dispatcher). Tests use this to inject deterministic stubs.
    pub fn with_handles(mut self, handles: VmSessionHandles) -> Self {
        self.handles = handles;
        self
    }

    /// Expose the shared presence registry so tests can register a
    /// synthetic executor mid-flight.
    pub fn presence_registry(&self) -> Arc<ExecutorPresenceRegistry> {
        self.handles.presence_registry.clone()
    }

    /// Expose the token issuer so tests can validate a minted JWT
    /// against the same secret the launcher uses.
    pub fn token_issuer(&self) -> Arc<BootstrapTokenIssuer> {
        self.handles.token_issuer.clone()
    }
}

/// Minimal default for the args bundle when callers (notably the
/// vm_provisioning test surface) don't have a fully-populated
/// `AgentStartArgs`. Keeps every field at the same default as the
/// in-tree test fixtures.
impl AgentStartArgs {
    /// Build a fully-populated [`AgentStartArgs`] suitable for unit-
    /// testing `vm_provisioning`. Kept here so vm_provisioning tests
    /// don't need to drag full CLI-arg fixtures across crate boundaries.
    pub fn default_for_vm_provisioning() -> Self {
        let mut args = Self {
            // The recorder exports it; a launch assembled here has none.
            session_state_dir: None,
            agent: AgentSoftware::Claude,
            account: None,
            account_hint: None,
            accounts_strategy: None,
            output_format: ah_domain_types::OutputFormat::Text,
            executor: None,
            requires: Vec::new(),
            server: None,
            attach: false,
            attach_split: None,
            non_interactive: true,
            branch: None,
            role: None,
            labels: Vec::new(),
            prompt_snapshot: None,
            resolved_prompt: Default::default(),
            agent_ui_style: ah_domain_types::AgentUiStyle::Native,
            strict_output_spec: false,
            llm_api: None,
            llm_api_key: None,
            llm_api_proxy_url: None,
            wait_out_session_limit_up_to: None,
            working_copy: ah_fs_snapshots::WorkingCopyMode::Isolated,
            fs_snapshots: crate::tui::FsSnapshotsType::Auto,
            continuous_snapshots: None,
            home_isolation: super::start::HomeIsolationMode::Isolated,
            cwd: None,
            collect_output_files: Vec::new(),
            resume_session_file: None,
            resume_recover_cwd: None,
            seed_dir: None,
            secret_shield_off: None,
            acp_agent_cmd: None,
            from_snapshot: None,
            starting_point: None,
            // The `vm` built-in, resolved below as `run` resolves it.
            sandbox_selection: crate::sandbox_selection::SandboxSelectionArgs::of_profile("vm"),
            sandbox_overrides: Default::default(),
            resolved_sandbox: None,
            sandbox_settings: Default::default(),
            sandbox_config: Some(std::sync::Arc::new(Default::default())),
            vm_orchestrator: "tart".to_string(),
            vm_guest_os: "auto".to_string(),
            aws_doctor: Default::default(),
            vm_name: None,
            seccomp: None,
            seccomp_debug: None,
            allow_web_search: false,
            allowed_tools: None,
            read_only_workspace: false,
            mount_ro: Vec::new(),
            model: None,
            codex_model: None,
            copilot_model: None,
            claude_model: None,
            gemini_model: None,
            grok_model: None,
            muse_model: None,
            zcode_model: None,
            minimax_code_model: None,
            prompt: None,
            agent_flags: None,
            mcp_config: None,
            task_manager_socket: None,
            session_id: None,
            task_executor: ah_domain_types::TaskExecutorEngine::Native,
            auto_answer: None,
            auto_answer_timing: None,
            nodejs_interpreter: "auto".to_string(),
            with_desktop: None,
            allow_desktop_sharing: false,
            use_desktop_skill: false,
            print_launch_secret_needs: false,
            show_agent_config: false,
            with_extras: Vec::new(),
            without_extras: Vec::new(),
            role_with_extras: Vec::new(),
            role_without_extras: Vec::new(),
            data_sources: Vec::new(),
            data_sources_write: Vec::new(),
            directory_exposure: Default::default(),
            ah_lib: ah_lib_loader::AhLib::default(),
            extra_mcp_servers: vec![],
            monitor_bootstrap: None,
            manager_feed: None,
            acp_stdio: false,
            prefix_normalization: None,
            launch_affinity: Default::default(),
            proxy_note: None,
            agent_config_probed_version: Default::default(),
            agent_config_session_dir: Default::default(),
            #[cfg(target_os = "linux")]
            granted_paths: Default::default(),
            agent_config_experiment_flag: Default::default(),
            launch_prompt_recorder: None,
            notification_section_follow_up: None,
            adopted_session_row: None,
            launch_stop_signals: None,
            remote_llm_proxy: None,
            description: None,
            passthrough_args: Vec::new(),
            no_record: true,
            no_monitoring: false,
            no_viewer: true,
            allowed_sudo_commands: None,
            allow_dynamic_sudo: false,
            sudo_run_as: None,
            no_sudo_daemon: false,
            allow_dynamic_domains: false,
            priority: None,
        };
        args.resolve_sandbox(&[]).expect("the built-in vm profile resolves");
        args
    }
}

/// Output of [`stage_for_vm`] — the artifacts a test can assert on.
pub struct VmStageOutcome {
    /// The JWT minted for this VM. Validate against the issuer the
    /// caller supplied to recover the claims.
    pub minted_token: String,
    /// JTI of the minted token.
    pub token_jti: String,
    /// The session the token is scoped to (Executor-Enrollment §3.1.1): the
    /// caller's [`VmStageConfig::session_id`], or one derived from the VM
    /// name and the `jti` exactly as `/vm-sessions/launch` derives it.
    pub session_id: String,
    /// Host-side per-VM share directory (contains `bootstrap.json` at
    /// mode 0444).
    pub share_dir: PathBuf,
    /// The `--mount` argv string the boot path will append to
    /// `tart run` — surfaced for test assertions.
    pub mount_argv: String,
    /// The full `BootstrapPayload` written into the share. Tests inspect
    /// `enrollment.server_url` etc.
    pub payload: BootstrapPayload,
}

/// Config slice passed to [`stage_for_vm`] — kept narrow so the
/// staging-only test doesn't need to fabricate a full
/// [`VmSessionLaunchConfig`].
pub struct VmStageConfig<'a> {
    /// The Tart backend (stub or real).
    pub orchestrator: &'a TartOrchestrator,
    /// JWT issuer the test verifies against.
    pub token_issuer: &'a BootstrapTokenIssuer,
    /// REST server URL recorded in the payload (the in-VM enroller
    /// POSTs `${server_url}/api/v1/executors/enroll` to redeem its
    /// JWT).
    pub server_url: &'a str,
    /// SC3: fleet QUIC URL recorded in the payload. When `Some`, the
    /// in-VM enrollment daemon dials THIS endpoint for the long-lived
    /// mTLS QUIC channel instead of `server_url`. The host portion
    /// must resolve to an address the VM can reach; the URL scheme is
    /// for symmetry only (QUIC is always TLS-over-UDP).
    pub fleet_url: Option<&'a str>,
    /// TLS pin recorded in the payload.
    pub server_ca_pin_sha256: &'a str,
    /// Tenant id stamped into the JWT scope.
    pub org_id: &'a str,
    /// Optional project id; falls back to [`DEFAULT_PROJECT_ID`].
    pub project_id: Option<&'a str>,
    /// Capability hint stamped into the JWT scope (recorded for
    /// telemetry; tests typically pass an empty slice).
    pub feature_set_hint: &'a [String],
    /// The session this VM runs. A per-session VM's token is
    /// **session-scoped** (Executor-Enrollment §3.1.1), so the SVID it
    /// redeems is never a pool executor. `None` derives one from the VM name
    /// and the token's `jti` ([`VmStageOutcome::session_id`]).
    pub session_id: Option<&'a str>,
    /// The session's `session_instance` lease, when the caller recorded one
    /// before staging (Durable-Execution-State-and-HA §2 I1); the token names
    /// it. The in-process LR2 path keeps no lease.
    pub lease_id: Option<&'a str>,
    /// The longest deadline the launch's substrate admits, counted from now
    /// (an AWS instance's `limits.max_deadline`); the token's session
    /// deadline is clamped to it
    /// ([`ah_rest_server::handlers::vm_sessions::effective_session_deadline`]).
    /// `None` is no limit.
    pub max_instance_deadline: Option<std::time::Duration>,
}

// ---------------------------------------------------------------------------
// Session dispatcher (pluggable for tests)
// ---------------------------------------------------------------------------

/// Session dispatcher seam. Production wraps the live QUIC pull-RPC
/// channel into the in-VM `ah-executor-control` process via
/// [`QuicExecuteAgentDispatcher`]; tests substitute mocks.
#[async_trait::async_trait]
pub trait AgentSessionDispatcher: Send + Sync {
    /// Dispatch the agent invocation to the in-VM executor.
    ///
    /// `vm_id` is the same identifier used for the bootstrap token
    /// scope and the presence registry; `args` is the user's full
    /// `AgentStartArgs` so the dispatcher can forward `--prompt`,
    /// `--model`, etc.
    async fn dispatch(
        &self,
        vm_id: &str,
        agent: AgentSoftware,
        args: &AgentStartArgs,
    ) -> Result<ExitStatus>;
}

/// Mock dispatcher retained for unit tests that drive
/// [`run_session_via_enrolled_vm`] without a real QUIC connection.
///
/// Production callers must wire a [`QuicExecuteAgentDispatcher`]
/// instead so the `ExecuteAgent` pull-RPC actually reaches the in-VM
/// `ah-executor-control` process.
pub struct PlaceholderDispatcher {
    /// Process-style exit status to surface from
    /// [`AgentSessionDispatcher::dispatch`]. Defaults to "0" so
    /// `run_session_via_enrolled_vm` returns success on the happy path.
    pub exit_status_code: i32,
}

impl PlaceholderDispatcher {
    /// `ExitStatus`-equivalent successful (code 0) dispatcher.
    pub fn ok() -> Self {
        Self {
            exit_status_code: 0,
        }
    }

    /// Dispatcher that simulates an agent that exited non-zero.
    pub fn with_exit_code(code: i32) -> Self {
        Self {
            exit_status_code: code,
        }
    }
}

#[async_trait::async_trait]
impl AgentSessionDispatcher for PlaceholderDispatcher {
    async fn dispatch(
        &self,
        vm_id: &str,
        agent: AgentSoftware,
        _args: &AgentStartArgs,
    ) -> Result<ExitStatus> {
        tracing::info!(
            vm_id = %vm_id,
            agent = ?agent,
            "placeholder dispatch (unit-test only): VM enrolled, agent invocation acknowledged"
        );
        Ok(synthesize_exit_status(self.exit_status_code))
    }
}

// ---------------------------------------------------------------------------
// stage_for_vm — mint + render half (test #1)
// ---------------------------------------------------------------------------

/// Mint a bootstrap-token JWT for `vm_id`, render the BI1 Tart payload,
/// and stage it as a per-VM virtio-fs share via the supplied
/// orchestrator.
///
/// Used by the LR2 first verification test in isolation; the production
/// orchestration in [`run_session_via_enrolled_vm`] calls it then
/// continues with the boot + await-enrollment + dispatch chain.
pub fn stage_for_vm(vm_id: &str, cfg: &VmStageConfig<'_>) -> Result<VmStageOutcome> {
    // (1) Mint the per-VM bootstrap token. The scope binds the JWT to
    // this exact VM so a stolen token on a different VM cannot redeem, and
    // to the one session the VM runs: the VM holds its own SVID, which an
    // agent inside it can read, so that identity must be worth exactly its
    // session (Executor-Enrollment §3.1.1) and never join the organization's
    // executor pool. The scope is the one `/vm-sessions/launch` mints with.
    // The `jti` is chosen first because a derived session id names it.
    let jti = uuid::Uuid::new_v4().to_string();
    let session_id = cfg
        .session_id
        .map(str::to_string)
        .unwrap_or_else(|| launch_session_id(vm_id, &jti));
    let mut scope: BootstrapTokenScope = vm_session_bootstrap_scope(
        vm_id,
        cfg.org_id,
        cfg.project_id.map(str::to_string),
        &session_id,
        cfg.lease_id.map(str::to_string),
        // The session's hard deadline (Executor-Enrollment §3.1.1, K2, D5):
        // the in-process path has no server configuration to read, so it
        // takes the default maximum session lifetime, clamped to what the
        // substrate admits (an AWS instance's `limits.max_deadline`), as the
        // REST launch clamps it.
        Some({
            let now = chrono::Utc::now().timestamp();
            ah_rest_server::handlers::vm_sessions::effective_session_deadline(
                now,
                ah_rest_server::handlers::vm_sessions::session_deadline_from(
                    now,
                    ah_local_db::DEFAULT_MAX_SESSION_LIFETIME_SECS,
                ),
                cfg.max_instance_deadline,
            )
        }),
    );
    scope.feature_set_hint = cfg.feature_set_hint.to_vec();
    let minted = cfg
        .token_issuer
        .mint_with_jti(scope, jti)
        .map_err(|e| anyhow!("mint bootstrap token for vm '{vm_id}': {e}"))?;

    // (2) Build the BI1 BootstrapPayload — the JSON document the
    // in-VM daemon reads to learn how to dial the host server.
    //
    // The CreatorCredential is the per-VM SSH key the operator uses
    // for break-glass access (Cloud-VM-Bootstrap-Wire.md §2). LR2
    // ships a placeholder; LR3 will plumb in the daemon's real
    // ephemeral keypair.
    let creator = CreatorCredential {
        ssh_authorized_key: String::new(),
        ssh_from_cidrs: vec![],
        ssh_user: "admin".to_string(),
        purpose: "break-glass (LR2 placeholder)".to_string(),
    };
    let enrollment = EnrollmentDetails {
        server_url: cfg.server_url.to_string(),
        fleet_url: cfg.fleet_url.map(|s| s.to_string()),
        server_spiffe_id: format!("spiffe://ah.local/ah/serve/{vm_id}"),
        server_tls_pin_sha256: cfg.server_ca_pin_sha256.to_string(),
        method: EnrollmentMethod::JwtToken,
        token: Some(minted.token.clone()),
        token_jti: Some(minted.jti.clone()),
        token_expires_at: Some(
            chrono::DateTime::<chrono::Utc>::from_timestamp(minted.exp_unix, 0)
                .map(|t| t.to_rfc3339())
                .unwrap_or_default(),
        ),
        iid_attestor: None,
        feature_set_hint: cfg.feature_set_hint.to_vec(),
    };
    let payload = BootstrapPayload::new(
        vm_id,
        cfg.org_id,
        cfg.project_id.unwrap_or(DEFAULT_PROJECT_ID),
        creator,
        enrollment,
    );

    // (3) Hand the payload to the BI1 Tart renderer via the
    // orchestrator's `stage_bootstrap_share` — same code path
    // `create_vm_with_bootstrap` uses, but split so we don't need to
    // call `create_vm` (and therefore don't need `tart` on $PATH) here.
    cfg.orchestrator
        .stage_bootstrap_share(&vm_id.to_string(), &payload)
        .map_err(|e| anyhow!("stage tart bootstrap share for vm '{vm_id}': {e}"))?;
    let share_dir = cfg
        .orchestrator
        .bootstrap_share_dir_for(vm_id)
        .ok_or_else(|| anyhow!("staged share dir missing for vm '{vm_id}'"))?;
    let mount_argv = cfg
        .orchestrator
        .bootstrap_argv_for(vm_id)
        .ok_or_else(|| anyhow!("staged share argv missing for vm '{vm_id}'"))?;

    Ok(VmStageOutcome {
        minted_token: minted.token,
        token_jti: minted.jti,
        session_id,
        share_dir,
        mount_argv,
        payload,
    })
}

// ---------------------------------------------------------------------------
// run_session_via_enrolled_vm — full LR2 orchestration
// ---------------------------------------------------------------------------

/// The longest deadline an inline launch on `vm_orchestrator` admits: for
/// `aws-ec2`, the host's `[cloud.aws.limits] max-deadline` (4 hours by
/// default), because an AWS instance that mints contract sessions is
/// terminated by then (AWC-AREQ5 L5); `None` for every other orchestrator.
/// The inline path does not know yet whether its adapter will mint sessions,
/// so it clamps the token for every `aws-ec2` launch; on the legacy chain
/// that only ends the session earlier than its instance would.
fn inline_max_instance_deadline(vm_orchestrator: &str) -> Option<std::time::Duration> {
    (vm_orchestrator == "aws-ec2").then(|| {
        crate::agent::cloud_vm_session_launcher::aws_ec2_config_from_host()
            .map(|config| config.limits.max_deadline)
            .unwrap_or(ah_cloud_vm::aws_tags::DEFAULT_MAX_DEADLINE)
    })
}

/// Orchestrate the LR2 mint → render → boot → await-enrollment →
/// dispatch flow for `cfg.vm_name`.
///
/// Returns the dispatcher's reported [`ExitStatus`] on success. On
/// timeout (no enrollment within the configured window) returns an
/// error whose message contains `"VM did not enroll within timeout"`
/// so test #2 can assert on it.
pub async fn run_session_via_enrolled_vm(cfg: VmSessionLaunchConfig) -> Result<ExitStatus> {
    // SC13: in addition to tart/auto, vm_provisioning accepts the eight
    // cloud orchestrator ids (the actual provisioning routes through
    // `agent::start::create_vm_orchestrator`). Other locals (qemu,
    // hyperv, virtualbox) still error out.
    const ALLOWED_ORCH: &[&str] = &[
        "tart",
        "auto",
        "aws-ec2",
        "gcp-compute",
        "azure-vm",
        "oci-compute",
        "hetzner-cloud",
        "digitalocean",
        "ovh-cloud",
        "openstack",
        // SC14
        "kube-pod",
        "kubevirt",
        "nomad-job",
    ];
    if !ALLOWED_ORCH.contains(&cfg.vm_orchestrator.as_str()) {
        return Err(anyhow!(
            "vm_provisioning supports {ALLOWED_ORCH:?}; '{}' is not implemented",
            cfg.vm_orchestrator,
        ));
    }

    // (1) Mint + render. We build a throw-away TartOrchestrator handle
    // for the staging slice when one isn't already on hand; production
    // LR3 will share the host's long-lived orchestrator so the
    // bootstrap-share directory lives across the VM's lifetime.
    let orchestrator = TartOrchestrator::for_test_no_tart_binary();
    let stage_cfg = VmStageConfig {
        orchestrator: &orchestrator,
        token_issuer: &cfg.handles.token_issuer,
        server_url: &cfg.server_url,
        fleet_url: None,
        server_ca_pin_sha256: &cfg.server_ca_pin_sha256,
        org_id: DEFAULT_TENANT_ID,
        project_id: Some(DEFAULT_PROJECT_ID),
        feature_set_hint: &[],
        session_id: cfg.args.session_id.as_deref(),
        lease_id: None,
        max_instance_deadline: inline_max_instance_deadline(&cfg.vm_orchestrator),
    };
    let outcome = stage_for_vm(&cfg.vm_name, &stage_cfg)
        .with_context(|| format!("stage bootstrap for vm '{}'", cfg.vm_name))?;
    tracing::info!(
        vm_id = %cfg.vm_name,
        token_jti = %outcome.token_jti,
        session_id = %outcome.session_id,
        share_dir = %outcome.share_dir.display(),
        "vm_provisioning: staged bootstrap share + minted enrollment token"
    );

    // (2) Boot. Production callers reach this function only via the
    // LR3 REST endpoint, which delegates boot to its own
    // `VmSessionLauncher` (the CLI daemon installs a
    // `TartVmSessionLauncher`). The in-process LR2 entry point retained
    // here is a fallback used by unit tests that drive
    // `run_session_via_enrolled_vm` against a synthetic presence
    // registry without spinning up `tart`.
    tracing::debug!(
        vm_id = %cfg.vm_name,
        "vm_provisioning: in-process boot is delegated to VmSessionLauncher in production"
    );
    let _opts: Option<VmCreateOptions<'_>> = None; // silences unused-import warnings

    // (3) Await enrollment. The in-VM daemon will read `bootstrap.json`,
    // POST to /executors/enroll, receive an SVID, open QUIC, and the
    // server-side handler will call `presence_registry.register(...)`
    // for the executor id. We poll the registry for the synthetic
    // `vm_id`-keyed entry to land.
    let timeout = cfg.handles.enrollment_timeout.unwrap_or(DEFAULT_ENROLLMENT_TIMEOUT);
    await_enrollment(
        cfg.handles.presence_registry.as_ref(),
        &cfg.vm_name,
        timeout,
    )
    .await?;

    // (4) Dispatch. Production callers wire a
    // [`QuicExecuteAgentDispatcher`] over the live QUIC enrollment
    // channel; unit tests inject a recording mock.
    let status = cfg
        .handles
        .dispatcher
        .dispatch(&cfg.vm_name, cfg.agent, &cfg.args)
        .await
        .with_context(|| format!("dispatch agent invocation to VM '{}'", cfg.vm_name))?;

    Ok(status)
}

/// Poll the presence registry for `vm_id` (which the in-VM daemon
/// registers as its executor_id during enrollment) until it appears as
/// `Available` (or `Degraded`, which still means the channel is open),
/// or `timeout` elapses.
///
/// Returns a clear "VM did not enroll within timeout" error on timeout
/// so the LR2 test can match on the substring.
pub async fn await_enrollment(
    registry: &ExecutorPresenceRegistry,
    vm_id: &str,
    timeout: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(record) = registry.snapshot(vm_id).await {
            match record.state.presence {
                ExecutorPresence::Available | ExecutorPresence::Degraded => {
                    tracing::info!(
                        vm_id = %vm_id,
                        presence = record.state.presence.as_str(),
                        "vm_provisioning: VM enrollment observed"
                    );
                    return Ok(());
                }
                ExecutorPresence::Lost | ExecutorPresence::Reaped => {
                    // Treat as still-pending; a fresh enrollment may
                    // overwrite the row before the deadline.
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(anyhow!(
                "VM did not enroll within timeout ({:?}) — vm_id='{}'",
                timeout,
                vm_id,
            ));
        }
        tokio::time::sleep(ENROLLMENT_POLL_INTERVAL).await;
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Validate a minted JWT against `issuer` and return the decoded
/// claims. Convenience wrapper over `issuer.validate()` so tests can
/// assert on `vm_id` / `org_id` / `feature_set_hint`.
pub fn validate_minted_token(
    issuer: &BootstrapTokenIssuer,
    token: &str,
) -> Result<BootstrapTokenClaims> {
    issuer.validate(token).map_err(|e| anyhow!("validate bootstrap token: {e}"))
}

// ---------------------------------------------------------------------------
// LR4: QuicExecuteAgentDispatcher — production dispatcher
// ---------------------------------------------------------------------------

/// LR4 production [`AgentSessionDispatcher`]. Sends
/// [`PullRpcRequest::ExecuteAgent`] over the QUIC enrollment channel
/// established at VM-enrollment time (M15) using
/// [`ah_executor_control_proto::unary_call`], forwards the captured
/// stdout/stderr from the [`AgentExitPayload`] back to the caller's
/// stdout/stderr, and returns the executor-reported exit status.
///
/// Construction is split from the in-VM connection acquisition so
/// callers (the daemon's `vm-sessions/launch` handler, or future direct
/// CLI callers) can wire their own connection-acquisition policy
/// without `vm_provisioning` reaching back into the daemon's QUIC
/// registry. The connection itself is supplied as a [`quinn::Connection`]
/// — the same handle the M14 enrollment registry stores once the in-VM
/// daemon completes its handshake.
pub struct QuicExecuteAgentDispatcher {
    conn: quinn::Connection,
    /// M4 §4: the canonical fencing tuple `{cell_id, shard_id, shard_epoch,
    /// operation_id}` of the session's owning shard. When `Some`, the
    /// `ExecuteAgent` RPC is sent as a [`FencedPullRpcRequest`] so the executor
    /// rejects it if it is from a stale shard owner (epoch below the highest it
    /// has accepted for that `(cell_id, shard_id)`). When `None`, the legacy
    /// unfenced path is used (the executor's dispatcher tolerates both).
    fencing: Option<ah_executor_control_proto::RpcFencing>,
}

impl QuicExecuteAgentDispatcher {
    /// Wrap an already-established QUIC connection to the in-VM
    /// executor. Callers obtain `conn` from the enrollment registry
    /// after [`run_session_via_enrolled_vm`]'s await loop confirms the
    /// VM enrolled successfully.
    pub fn new(conn: quinn::Connection) -> Self {
        Self {
            conn,
            fencing: None,
        }
    }

    /// M4 §4: wrap the connection AND carry the session's fencing tuple so the
    /// `ExecuteAgent` RPC rides the real envelope with its
    /// `{cell_id, shard_id, shard_epoch, operation_id}` — the production fenced
    /// dispatch path. A stale-owner RPC is then rejected at the executor.
    pub fn with_fencing(
        conn: quinn::Connection,
        fencing: ah_executor_control_proto::RpcFencing,
    ) -> Self {
        Self {
            conn,
            fencing: Some(fencing),
        }
    }

    /// Forward the in-VM dispatcher's captured stdout/stderr to the
    /// host process's terminal so the operator sees the agent's
    /// output verbatim. `Write` is the std-library handle to whatever
    /// terminal / pipe the host is attached to.
    fn forward_streams(payload: &AgentExitPayload) {
        if !payload.stdout.is_empty() {
            let mut out = std::io::stdout().lock();
            // Best-effort write: a broken stdout (closed pipe) is not
            // worth surfacing here because the dispatcher's contract is
            // returning the in-VM exit code.
            let _ = out.write_all(payload.stdout.as_bytes());
            let _ = out.flush();
        }
        if !payload.stderr.is_empty() {
            let mut err = std::io::stderr().lock();
            let _ = err.write_all(payload.stderr.as_bytes());
            let _ = err.flush();
        }
    }
}

#[async_trait::async_trait]
impl AgentSessionDispatcher for QuicExecuteAgentDispatcher {
    async fn dispatch(
        &self,
        vm_id: &str,
        agent: AgentSoftware,
        args: &AgentStartArgs,
    ) -> Result<ExitStatus> {
        let request = PullRpcRequest::ExecuteAgent {
            session_id: None,
            agent: agent.to_string().to_ascii_lowercase(),
            prompt: args.prompt.clone(),
            cwd: args.cwd.as_ref().map(|p| p.display().to_string()),
            model: args.model.clone(),
            acp_agent_cmd: args.acp_agent_cmd.clone(),
            non_interactive: args.non_interactive,
            fs_snapshots: Some(args.fs_snapshots.as_config_str().to_string()),
            credential_files: Vec::new(),
            credential_env: Vec::new(),
            credential_reference: None,
            credential_projection: None,
            output_files: args.collect_output_files_as_wire_paths()?,
            prompt_snapshot: None,
            session_deadline_unix: None,
        };
        tracing::info!(
            vm_id = %vm_id,
            agent = ?agent,
            "dispatching ExecuteAgent pull-RPC over QUIC enrollment channel"
        );
        let response = match &self.fencing {
            Some(fencing) => {
                ah_executor_control_proto::unary_call_fenced(&self.conn, fencing.clone(), &request)
                    .await
            }
            None => unary_call(&self.conn, &request).await,
        }
        .map_err(|e| anyhow!("ExecuteAgent unary_call for vm '{vm_id}': {e}"))?;
        match response {
            PullRpcResponse::AgentExited(payload) => {
                Self::forward_streams(&payload);
                tracing::info!(
                    vm_id = %vm_id,
                    exit_code = payload.exit_code,
                    "in-VM agent exited"
                );
                Ok(synthesize_exit_status(payload.exit_code))
            }
            PullRpcResponse::Error(err) => Err(anyhow!(
                "in-VM dispatcher returned error for vm '{vm_id}': {} ({})",
                err.message,
                err.code
            )),
            other => Err(anyhow!(
                "unexpected pull-RPC response for ExecuteAgent on vm '{vm_id}': {:?}",
                other
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// LR3: REST-thin-client launch
// ---------------------------------------------------------------------------

/// LR3 request body for `POST /api/v1/vm-sessions/launch`. Mirrors
/// `ah_rest_server::handlers::vm_sessions::VmSessionLaunchRequest` but
/// kept private to ah-cli so the CLI doesn't pull in the REST-server
/// crate just for the wire shape.
#[derive(Debug, Clone, serde::Serialize)]
pub struct VmSessionLaunchRestRequest<'a> {
    pub vm_orchestrator: &'a str,
    pub vm_name: &'a str,
    /// Explicit host KVM policy from the launching CLI. `None` preserves
    /// existing default behavior; `Some(false)` must not be silently upgraded
    /// by a QEMU/KVM launcher.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_kvm: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_image: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub starting_point_selection: Option<&'a ah_rest_api_contract::StartingPointSelection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_gb: Option<u32>,
    pub agent: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<&'a str>,
    /// Concise task label used only by session monitoring surfaces.
    ///
    /// `prompt` remains the full execution prompt that is sent to the
    /// remote agent. This lets callers such as `ah review` keep CLI/WebUI
    /// session lists readable without weakening the agent's context.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_label: Option<&'a str>,
    /// Existing logical task id that should own the remote executor session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<&'a str>,
    /// Existing session id that spawned this remote executor session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<&'a str>,
    /// Optional ACP stdio command for `agent = "acp"` launches. The guest
    /// executor runs this through `ah tui acp-client` so custom ACP agents
    /// work the same way inside VM/devcontainer sessions as they do locally.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_agent_cmd: Option<&'a str>,
    /// Snapshot provider requested for the executor-side workspace. The
    /// remote daemon interprets `auto` as "try AgentHarborFS inside the guest and
    /// fall back when unavailable".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fs_snapshots: Option<&'a str>,
    /// Host-reachable REST endpoint that owns the session monitoring
    /// surfaces. This is distinct from `server_url` for QEMU user networking,
    /// where guests must dial the host as `10.0.2.2`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_rest_base_url: Option<&'a str>,
    pub server_url: &'a str,
    /// SC3: explicit fleet QUIC URL for the in-VM daemon's mTLS dial.
    /// When `None`, the daemon falls back to `server_url` (pre-SC3
    /// co-located REST+QUIC topology).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fleet_url: Option<&'a str>,
    pub server_ca_pin_sha256: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enrollment_timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credential_files: Vec<AgentCredentialFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credential_env: Vec<AgentCredentialEnv>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub runtime_env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_files: Vec<String>,
}

/// LR3 response body mirroring
/// `ah_rest_server::handlers::vm_sessions::VmSessionLaunchResponse`.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct VmSessionLaunchRestResponse {
    pub session_id: String,
    pub executor_id: String,
    pub status: String,
    pub bootstrap_jti: String,
    #[serde(default)]
    pub detail: String,
    /// SC7: agent exit code on `status="agent_exited"`. `None` for
    /// the legacy `status="ready"` shape (pre-SC7 servers).
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// SC7: captured agent stdout.
    #[serde(default)]
    pub stdout: Option<String>,
    /// SC7: captured agent stderr.
    #[serde(default)]
    pub stderr: Option<String>,
    #[serde(default)]
    pub output_files: Vec<AgentOutputFile>,
}

/// POST to the daemon's LR3 endpoint and wait for the response. The
/// CLI calls this from `start.rs::run_vm_task` once the daemon URL is
/// known. Surfaces `Err` only on transport / decode failures; the
/// caller checks `response.status` to distinguish
/// `"ready"` from `"timeout"` / `"error"`.
pub async fn launch_vm_session_via_rest(
    base_url: &str,
    req: &VmSessionLaunchRestRequest<'_>,
) -> Result<VmSessionLaunchRestResponse> {
    let url = format!(
        "{}/api/v1/vm-sessions/launch",
        base_url.trim_end_matches('/')
    );
    let client = ah_rest_client::trust::client_builder(base_url)
        .build()
        .map_err(|e| anyhow!("build REST client: {e}"))?;
    let http = client
        .post(&url)
        .json(req)
        .send()
        .await
        .with_context(|| format!("POST {url}"))?;
    let status = http.status();
    if !status.is_success() {
        let body = http.text().await.unwrap_or_default();
        return Err(anyhow!("vm-sessions/launch returned HTTP {status}: {body}"));
    }
    let parsed: VmSessionLaunchRestResponse =
        http.json().await.with_context(|| format!("decode response from {url}"))?;
    Ok(parsed)
}

/// Synthesize a `std::process::ExitStatus` for `code`. There is no
/// public constructor on the stdlib type, so we use the platform's
/// `ExitStatusExt::from_raw` on Unix and Windows. Other targets fall
/// back to a real child status.
fn synthesize_exit_status(code: i32) -> ExitStatus {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        return ExitStatus::from_raw(code << 8);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::ExitStatusExt;
        return ExitStatus::from_raw(code as u32);
    }
    #[allow(unreachable_code)]
    {
        // Other targets: fall back to spawning `true` so we at least
        // produce a real ExitStatus. Never reached on the platforms AH
        // supports.
        std::process::Command::new("true")
            .status()
            .unwrap_or_else(|_| std::process::Command::new("false").status().unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stage a VM against a stub Tart backend whose share lands under a
    /// temporary directory, and return the outcome with the token's claims.
    fn stage_with(
        session_id: Option<&str>,
        lease_id: Option<&str>,
    ) -> (VmStageOutcome, BootstrapTokenClaims) {
        let issuer = BootstrapTokenIssuer::with_secret(b"k2a-stage-for-vm-secret".to_vec());
        let staging = tempfile::tempdir().expect("tempdir");
        let orchestrator = TartOrchestrator::for_test_no_tart_binary();
        orchestrator.set_bootstrap_stage_parent(staging.path().to_path_buf());
        let cfg = VmStageConfig {
            orchestrator: &orchestrator,
            token_issuer: &issuer,
            server_url: "https://127.0.0.1:9443",
            fleet_url: None,
            server_ca_pin_sha256: "",
            org_id: "k2a-tenant",
            project_id: Some("k2a-project"),
            feature_set_hint: &[],
            session_id,
            lease_id,
            max_instance_deadline: None,
        };
        let outcome = stage_for_vm("k2a-vm", &cfg).expect("stage_for_vm");
        let claims = validate_minted_token(&issuer, &outcome.minted_token).expect("validate");
        (outcome, claims)
    }

    /// Executor-Enrollment §3.1.1: the token a per-session VM is staged with
    /// is session-scoped, so the SVID it redeems never joins the
    /// organization's executor pool. Without a caller-chosen session the id
    /// is derived exactly as `/vm-sessions/launch` derives it.
    #[test]
    #[serial_test::parallel(env)]
    fn stage_for_vm_mints_a_session_scoped_token() {
        let (outcome, claims) = stage_with(None, None);
        assert_eq!(claims.scope.as_deref(), Some("session"), "{claims:?}");
        assert_eq!(
            outcome.session_id,
            launch_session_id("k2a-vm", &outcome.token_jti),
            "the derived session id is the REST route's"
        );
        // K2b (D5): the token carries the session's hard deadline, the
        // default maximum session lifetime from now.
        let deadline = claims.session_deadline.expect("the token names a deadline");
        let expected = chrono::Utc::now().timestamp()
            + i64::try_from(ah_local_db::DEFAULT_MAX_SESSION_LIFETIME_SECS).expect("fits");
        assert!(
            (expected - 60..=expected).contains(&deadline),
            "deadline {deadline} is not the 24 h default from now ({expected})"
        );
        assert_eq!(
            claims.session_scope().expect("a known scope"),
            Some(ah_local_db::SvidSessionScope {
                session_id: outcome.session_id.clone(),
                lease_id: None,
                deadline: Some(deadline),
            }),
        );
        assert_eq!(claims.vm_id, "k2a-vm");
        assert_eq!(claims.org_id, "k2a-tenant");
        assert_eq!(claims.owner_user_id, None, "a VM belongs to no person");
        assert_eq!(claims.team_id, None, "a VM belongs to no team");

        let (outcome, claims) = stage_with(Some("k2a-session"), Some("lease-k2a"));
        assert_eq!(outcome.session_id, "k2a-session");
        assert_eq!(
            claims.session_scope().expect("a known scope"),
            Some(ah_local_db::SvidSessionScope {
                session_id: "k2a-session".to_string(),
                lease_id: Some("lease-k2a".to_string()),
                deadline: claims.session_deadline,
            }),
            "a caller's session and lease are what the token names"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rest_launch_request_serializes_fs_snapshots() {
        let runtime_env = BTreeMap::from([("AH_NIX_DEVSHELL".to_string(), "ci".to_string())]);
        let request = VmSessionLaunchRestRequest {
            vm_orchestrator: "devcontainer",
            vm_name: "ah-linux-nixos-24.11-agent-harbor:startingpoint-test",
            allow_kvm: Some(false),
            base_image: None,
            starting_point_selection: None,
            cpus: Some(6),
            memory_mb: Some(12_288),
            disk_gb: Some(96),
            agent: "claude",
            prompt: Some("review"),
            task_label: Some("ah review security reviewer"),
            task_id: Some("session-parent"),
            parent_session_id: Some("session-parent"),
            cwd: Some("/home/agent/agent-harbor"),
            model: Some("claude-sonnet-4"),
            acp_agent_cmd: Some("mock-agent --scenario /fixtures/review.yaml"),
            fs_snapshots: Some("agentharborfs"),
            owner_rest_base_url: Some("http://127.0.0.1:3001"),
            server_url: "http://127.0.0.1:3001",
            fleet_url: Some("https://127.0.0.1:4433"),
            server_ca_pin_sha256: "",
            org_id: Some("tenant"),
            project_id: Some("project"),
            enrollment_timeout_ms: Some(1_000),
            credential_files: Vec::new(),
            credential_env: Vec::new(),
            runtime_env,
            output_files: vec!["target/ah-review/report.json".to_string()],
        };

        let encoded = serde_json::to_value(&request).expect("serialize launch request");

        assert_eq!(encoded["allow_kvm"], false);
        assert_eq!(encoded["fs_snapshots"], "agentharborfs");
        assert_eq!(encoded["prompt"], "review");
        assert_eq!(encoded["task_label"], "ah review security reviewer");
        assert_eq!(encoded["task_id"], "session-parent");
        assert_eq!(encoded["parent_session_id"], "session-parent");
        assert_eq!(encoded["owner_rest_base_url"], "http://127.0.0.1:3001");
        assert_eq!(encoded["cpus"], 6);
        assert_eq!(encoded["memory_mb"], 12_288);
        assert_eq!(encoded["disk_gb"], 96);
        assert_eq!(
            encoded["acp_agent_cmd"],
            "mock-agent --scenario /fixtures/review.yaml"
        );
        assert_eq!(encoded["runtime_env"]["AH_NIX_DEVSHELL"], "ci");
        assert_eq!(encoded["output_files"][0], "target/ah-review/report.json");
    }
}
