// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AH2: the `ah`-binary half of direct (no-agent) sandbox jobs.
//!
//! Spec: `specs/REST-Service/Direct-Sandbox-Launch.md`.
//!
//! Two roles, one code path:
//!
//! - **Daemon side** — [`open_daemon_manager`] builds the
//!   [`SandboxJobManager`] the per-user daemon installs on its `AppState`. Its
//!   `local-sandbox` substrate runs every job through [`launcher_argv`], i.e.
//!   `ah sandbox <SandboxJobOptions::to_cli_args()> -- <command…>`.
//! - **Client side** — [`run_via_daemon`] is `ah sandbox --via-daemon`:
//!   it turns the CLI flags into the same [`CreateSandboxJobRequest`]
//!   (via [`job_request_from_args`]), auto-starts the daemon, launches through
//!   REST, streams the job's output and exits with its exit code.
//!
//! Because the daemon re-enters the very same `ah sandbox` launcher, a
//! job started from the CLI, one started by a raw REST `POST`, and a direct
//! `ah sandbox` run with the same options get the same sandbox.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::sandbox_jobs::{
    CreateSandboxJobRequest, MAX_STDIN_BYTES, SandboxJob, SandboxJobOptions, SandboxJobState,
    SandboxSubstrate, StartingPointRequest,
};
use ah_rest_server::sandbox_jobs::{
    CapabilitySigner, JOB_ID_ENV, JOB_NAME_ENV, JobStartingPoints, ProcessSubstrateBackend,
    ProviderStartingPointSource, SandboxJobConfig, SandboxJobManager, SpawnSpec, SubstrateBackend,
    provider_kind_can_branch,
};
use anyhow::{Context, Result, bail};

use crate::sandbox::{SandboxModeArg, SandboxRunArgs};

/// Environment switch equivalent to `--via-daemon`.
pub const VIA_DAEMON_ENV: &str = "AH_SANDBOX_VIA_DAEMON";

/// Isolation features the `local-sandbox` substrate advertises per OS.
fn local_sandbox_isolation() -> Vec<String> {
    let features: &[&str] = if cfg!(target_os = "linux") {
        &["user", "pid", "mount", "network", "cgroup"]
    } else if cfg!(target_os = "macos") {
        &["seatbelt", "fs-overlay"]
    } else if cfg!(windows) {
        &["job-object", "appcontainer", "fs-overlay"]
    } else {
        &[]
    };
    features.iter().map(|s| s.to_string()).collect()
}

/// The single translation from a job to the sandbox launcher argv.
///
/// The launcher's environment is the server's, never the request's
/// ([`SpawnSpec::env`]): the request's variables reach the workload only,
/// through the private file named by the hidden `--workload-env-file`, which
/// the launcher lays over the workload's environment.
///
/// `drain_database` is the daemon's own database. It and the job's
/// authenticated tenant are written as the launcher's
/// `--notification-drain-database` / `--notification-drain-org`: the only
/// source a job's notification drain endpoint takes its scope from
/// (`crate::notification_drain::sandbox_drain_scope`). A session the request
/// declares (`AH_SANDBOX_SESSION_ID`) is written as one `--session-id=<id>`
/// argument.
pub fn launcher_argv(ah_exe: &Path, spec: &SpawnSpec, drain_database: &Path) -> Vec<OsString> {
    let mut argv: Vec<OsString> = vec![ah_exe.into(), "sandbox".into()];
    argv.extend(spec.options.to_cli_args().into_iter().map(OsString::from));
    argv.push("--workload-env-file".into());
    argv.push(spec.workload_env_path.clone().into_os_string());
    if let Some(session) = spec
        .request_env
        .get(crate::notification_drain::ENV_SANDBOX_SESSION_ID)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        // One argument, so a value that starts with `-` is still a value.
        let mut flag = OsString::from("--session-id=");
        flag.push(session);
        argv.push(flag);
    }
    argv.push("--command-status-file".into());
    argv.push(spec.command_status_path.clone().into_os_string());
    argv.push("--notification-drain-org".into());
    argv.push(spec.tenant.clone().into());
    argv.push("--notification-drain-database".into());
    argv.push(drain_database.as_os_str().to_owned());
    argv.push("--".into());
    argv.extend(spec.command.iter().map(OsString::from));
    argv
}

/// The `ah` executable the daemon re-enters for each job (honours `AH_BIN`
/// like the daemon auto-spawn path does).
fn ah_executable() -> Result<PathBuf> {
    match std::env::var_os("AH_BIN") {
        Some(p) => Ok(PathBuf::from(p)),
        None => std::env::current_exe().context("locating the ah executable for sandbox jobs"),
    }
}

/// Build the real `local-sandbox` backend.
pub fn local_sandbox_backend(ah_exe: PathBuf) -> Result<ProcessSubstrateBackend> {
    ProcessSubstrateBackend::new(
        SandboxSubstrate::LocalSandbox,
        local_sandbox_isolation(),
        Arc::new(move |spec: &SpawnSpec| {
            Ok(launcher_argv(
                &ah_exe,
                spec,
                &ah_server::recorder::default_daemon_db_path(),
            ))
        }),
    )
}

/// State directory the daemon keeps its sandbox-job ledger and capability key
/// in: next to the daemon DB, so an isolated daemon (tests, `AH_HOME`) gets an
/// isolated ledger.
pub fn daemon_sandbox_state_dir() -> PathBuf {
    let db = ah_server::recorder::default_daemon_db_path();
    db.parent().map(Path::to_path_buf).unwrap_or_else(std::env::temp_dir)
}

/// The daemon's sandbox-job ledger directory.
pub fn daemon_sandbox_ledger_dir() -> PathBuf {
    daemon_sandbox_state_dir().join("sandbox-jobs")
}

/// Lowest capability score at which a snapshot provider is usable rather
/// than merely present (AgentHarborFS reports 5 without its mount; usable
/// copy-on-write providers report 70 and up).
const USABLE_PROVIDER_SCORE: u8 = 50;

/// AH5: starting points for `local-sandbox` jobs, served from the daemon's
/// starting-point store when this host has a snapshot provider that can
/// branch (Direct-Sandbox-Launch.md § Starting a job from a starting point,
/// "Substrates"); unsupported otherwise, with the reason the capability
/// manifest reports.
async fn daemon_starting_points(probe_dir: PathBuf) -> JobStartingPoints {
    let probed = tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&probe_dir)?;
        let caps = ah_fs_snapshots::probe_all_providers(&probe_dir)?;
        let best = caps
            .iter()
            .filter(|c| provider_kind_can_branch(&c.kind) && c.score >= USABLE_PROVIDER_SCORE)
            .max_by_key(|c| c.score)
            .map(|c| c.kind.clone());
        let Some(kind) = best else {
            let found: Vec<String> = caps
                .iter()
                .filter(|c| c.score > 0)
                .map(|c| format!("{:?} (score {})", c.kind, c.score))
                .collect();
            bail!(
                "no snapshot provider that can branch (AgentHarborFS, ZFS, Btrfs) is usable at {}; found: {}",
                probe_dir.display(),
                if found.is_empty() { "none".to_string() } else { found.join(", ") }
            );
        };
        let provider = ah_fs_snapshots::provider_for_kind(&probe_dir, kind.clone())?;
        anyhow::Ok((kind, provider))
    })
    .await;
    let (kind, fs_provider) = match probed {
        Ok(Ok(found)) => found,
        Ok(Err(e)) => return JobStartingPoints::Unsupported(format!("{e:#}")),
        Err(e) => {
            return JobStartingPoints::Unsupported(format!("probing snapshot providers: {e}"));
        }
    };
    let db_path = ah_server::recorder::default_daemon_db_path();
    let db = match ah_local_db::Database::open(
        &format!("sqlite:{}", db_path.to_string_lossy()),
        &Default::default(),
    )
    .await
    {
        Ok(db) => db,
        Err(e) => {
            return JobStartingPoints::Unsupported(format!(
                "cannot open the starting-point store: {e:#}"
            ));
        }
    };
    let tenant = ah_local_db::TenantContext::default();
    let provider =
        ah_starting_point::HostFsStartingPointProvider::persistent(fs_provider, &db, &tenant);
    match ProviderStartingPointSource::new(
        Arc::new(provider),
        kind,
        tenant.org_id().as_str().to_string(),
    ) {
        Ok(source) => JobStartingPoints::Supported(Arc::new(source)),
        Err(e) => JobStartingPoints::Unsupported(format!("{e:#}")),
    }
}

/// The daemon-identity variables a job's launcher takes from the daemon,
/// never from the request: where the daemon keeps its state and how it is
/// reached. Each is the daemon's own value, or removed when the daemon has
/// none, so the launcher resolves it exactly as the daemon does.
pub const DAEMON_IDENTITY_ENV: &[&str] = &[
    "AH_HOME",
    "AH_DAEMON_CONTROL_SOCK",
    "AH_DAEMON_PID_FILE",
    // Dev mode adds the worktree suffix to every default state path.
    "AH_DEV_MODE",
];

/// The daemon database variable, always pinned to the daemon's resolved path.
pub const DAEMON_DB_ENV: &str = "AH_DAEMON_DB_PATH";

/// The snapshot-daemon socket variable, always pinned to the socket this
/// daemon resolves.
pub const SNAPSHOTS_SOCKET_ENV: &str = "AH_FS_SNAPSHOTS_DAEMON_SOCKET";

/// The environment a job's launcher must share with the daemon that runs it
/// ([`SandboxJobConfig::pinned_env`]).
///
/// A job's launcher is another `ah` process with a cleared environment (the
/// server allowlist plus the request's variables). Without these it resolves
/// the daemon database and the snapshot daemon from defaults: the user's real
/// `~/.local/share/agent-harbor/daemon.sqlite` and, on a host with a system
/// service, the machine-wide `/run/agentharborfsd` socket, which would then
/// snapshot whatever dataset holds the job's working directory. So the
/// launcher gets the daemon's own database path and the socket the daemon
/// itself would use, set explicitly and over anything the request carries.
///
/// # Errors
///
/// When the daemon database path cannot be resolved or is not absolute: the
/// manager then refuses to open rather than let jobs fall back to a default.
pub fn daemon_pinned_env(
    lookup: impl Fn(&str) -> Option<String>,
    daemon_db: Result<PathBuf>,
    snapshots_socket: String,
) -> Result<BTreeMap<String, Option<String>>> {
    let daemon_db = daemon_db.context("resolving the daemon database for sandbox jobs")?;
    if !daemon_db.is_absolute() {
        anyhow::bail!(
            "the daemon database path {} is not absolute, so sandbox jobs could not be pointed \
             at it",
            daemon_db.display()
        );
    }
    if snapshots_socket.is_empty() {
        anyhow::bail!("the snapshot daemon socket could not be resolved for sandbox jobs");
    }
    let mut pinned: BTreeMap<String, Option<String>> = DAEMON_IDENTITY_ENV
        .iter()
        .map(|key| {
            (
                key.to_string(),
                lookup(key).filter(|value| !value.is_empty()),
            )
        })
        .collect();
    pinned.insert(
        DAEMON_DB_ENV.to_string(),
        Some(daemon_db.to_string_lossy().into_owned()),
    );
    pinned.insert(SNAPSHOTS_SOCKET_ENV.to_string(), Some(snapshots_socket));
    Ok(pinned)
}

/// Open the manager the per-user daemon serves (startup reconcile included).
pub async fn open_daemon_manager() -> Result<Arc<SandboxJobManager>> {
    let dir = daemon_sandbox_state_dir();
    let signer = CapabilitySigner::load_or_generate(&dir.join("sandbox-capability.key"))?;
    let mut config = SandboxJobConfig::new(daemon_sandbox_ledger_dir());
    #[cfg(unix)]
    let snapshots_socket =
        ah_fs_snapshots_daemon::client::DaemonClient::new().socket_path().to_string();
    // There is no snapshot daemon off Unix, so there is no socket to pin: the
    // manager refuses to open (the endpoints answer 501) rather than let a
    // job's launcher resolve one from defaults.
    #[cfg(not(unix))]
    let snapshots_socket = String::new();
    config.pinned_env = daemon_pinned_env(
        |key| std::env::var(key).ok(),
        ah_local_db::Database::default_daemon_path().map_err(anyhow::Error::from),
        snapshots_socket,
    )?;
    // Off Unix there is no gate, so every workingDirectory is refused.
    #[cfg(unix)]
    {
        config.working_directory_gate = Some(crate::sandbox_job_workspace::production_gate());
    }
    if let Ok(extra) = std::env::var("AH_SANDBOX_JOB_EXTRA_LABELS") {
        config.extra_labels = extra
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
    }
    let backend: Arc<dyn SubstrateBackend> = Arc::new(local_sandbox_backend(ah_executable()?)?);
    let mut backends = vec![backend];
    let mut unavailable = HashMap::from([(
        SandboxSubstrate::Vm,
        "the vm substrate arrives with GOSTI-backed VM creation (AH1)".to_string(),
    )]);
    // AH6: the cloud-vm substrate, enabled only when fully configured
    // (Direct-Sandbox-Launch.md § The `cloud-vm` substrate, Configuration).
    use crate::sandbox_jobs_cloud_vm as cloud_vm;
    match cloud_vm::CloudVmConfig::from_env() {
        Ok(None) => {
            unavailable.insert(
                SandboxSubstrate::CloudVm,
                format!(
                    "not configured on this server (set {}, {} and {})",
                    cloud_vm::ENV_ORCHESTRATOR,
                    cloud_vm::ENV_IMAGE,
                    cloud_vm::ENV_EXPIRY_REAPER
                ),
            );
        }
        Err(reason) => {
            tracing::warn!(%reason, "AH6 cloud-vm substrate disabled");
            unavailable.insert(SandboxSubstrate::CloudVm, reason);
        }
        Ok(Some(cfg)) => match cloud_vm_backend(cfg).await {
            Ok(b) => backends.push(Arc::new(b)),
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "AH6 cloud-vm substrate disabled");
                unavailable.insert(SandboxSubstrate::CloudVm, format!("{e:#}"));
            }
        },
    }
    let starting_points = daemon_starting_points(dir.join("sandbox-workspaces")).await;
    if let JobStartingPoints::Unsupported(reason) = &starting_points {
        tracing::info!(%reason, "AH5: sandbox jobs cannot start from starting points on this host");
    }
    let manager = SandboxJobManager::open_with_starting_points(
        config,
        backends,
        unavailable,
        signer,
        starting_points,
    )
    .await?;
    manager.spawn_sweeper();
    Ok(manager)
}

/// Build the AH6 `cloud-vm` backend: the configured orchestrator (same
/// credential environment as cloud sessions) and the daemon's lease DB.
async fn cloud_vm_backend(
    cfg: crate::sandbox_jobs_cloud_vm::CloudVmConfig,
) -> Result<crate::sandbox_jobs_cloud_vm::CloudVmSubstrateBackend> {
    let id = cfg.orchestrator_id.clone();
    let orch = tokio::task::spawn_blocking(move || {
        crate::agent::cloud_vm_session_launcher::resolve_cloud_orchestrator(&id)
    })
    .await
    .context("resolving the cloud-vm orchestrator")??;
    let db_path = ah_server::recorder::default_daemon_db_path();
    let db = ah_local_db::Database::open(
        &format!("sqlite:{}", db_path.to_string_lossy()),
        &Default::default(),
    )
    .await
    .context("opening the lease DB for the cloud-vm substrate")?;
    Ok(crate::sandbox_jobs_cloud_vm::CloudVmSubstrateBackend::new(
        cfg,
        orch,
        db.pool().clone(),
    ))
}

/// Whether `ah sandbox` should go through the daemon.
pub fn wants_daemon(args: &SandboxRunArgs) -> bool {
    args.via_daemon
        || args.detach
        || args.from_snapshot.is_some()
        || std::env::var(VIA_DAEMON_ENV).is_ok_and(|v| matches!(v.as_str(), "1" | "true" | "yes"))
}

/// Translate `ah sandbox` flags into a job request. Flags that only make
/// sense for an interactive, in-process sandbox are rejected rather than
/// silently dropped.
pub fn job_request_from_args(
    args: &SandboxRunArgs,
    cwd: &Path,
    env: impl IntoIterator<Item = (String, String)>,
    stdin: Option<String>,
) -> Result<CreateSandboxJobRequest> {
    let mut unsupported = Vec::new();
    let overrides = &args.overrides;
    // A sandbox job runs the local substrate (`SandboxSubstrate::LocalSandbox`):
    // a selection of any other profile is refused, not silently replaced.
    if args.named_profiles().iter().any(|name| name != "local") {
        unsupported.push("--sandbox-profile/--sandbox/--no-sandbox/--type other than local");
    }
    if args.selection.resolved_sandbox_spec.is_some() {
        unsupported.push("--resolved-sandbox-spec");
    }
    if overrides.mode == Some(SandboxModeArg::Dynamic) {
        unsupported.push("--mode dynamic");
    }
    if overrides.allow_vms.is_some() {
        unsupported.push("--allow-vms");
    }
    if args.seccomp.is_some() {
        unsupported.push("--seccomp");
    }
    if overrides.debug.is_some() {
        unsupported.push("--debug");
    }
    if overrides.mmap_exec_policy.is_some() || !overrides.mmap_exec_allow.is_empty() {
        unsupported.push("--mmap-exec-*");
    }
    if !overrides.mount_rw.is_empty()
        || !overrides.overlay.is_empty()
        || !overrides.blacklist.is_empty()
    {
        unsupported.push("--mount-rw/--overlay/--blacklist");
    }
    if args.agentharborfs_socket.is_some() || args.branch_id.is_some() {
        unsupported.push("--agentharborfs-socket/--branch");
    }
    // The daemon writes these into the launcher's argv from the authenticated
    // job (`launcher_argv`); a caller's own values would be silently replaced,
    // so they are refused rather than dropped.
    if args.notification_drain_org.is_some() || args.notification_drain_database.is_some() {
        unsupported.push("--notification-drain-org/--notification-drain-database");
    }
    if !unsupported.is_empty() {
        bail!(
            "{} cannot be combined with --via-daemon (sandbox jobs are non-interactive static-mode sandboxes)",
            unsupported.join(", ")
        );
    }
    if args.command.is_empty() {
        bail!("No command specified to run in sandbox");
    }
    let mut labels = BTreeMap::new();
    for label in &args.labels {
        let (k, v) = label
            .split_once('=')
            .with_context(|| format!("--label must be KEY=VALUE, got '{label}'"))?;
        labels.insert(k.to_string(), v.to_string());
    }
    let mut env: BTreeMap<String, String> = env
        .into_iter()
        .filter(|(k, _)| {
            ah_rest_api_contract::sandbox_jobs::is_valid_env_key(k)
                && !matches!(k.as_str(), VIA_DAEMON_ENV | JOB_ID_ENV | JOB_NAME_ENV)
        })
        .collect();
    // `--session-id` reaches the job's launcher as its environment form, the
    // one a job's request declares the workload's session with
    // (`crate::notification_drain::sandbox_drain_scope`).
    if let Some(session) = args.session_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        env.insert(
            crate::notification_drain::ENV_SANDBOX_SESSION_ID.to_string(),
            session.to_string(),
        );
    }
    let request = CreateSandboxJobRequest {
        name: args.job_name.clone().unwrap_or_else(|| {
            format!(
                "cli-{}-{}",
                std::process::id(),
                &uuid::Uuid::new_v4().simple().to_string()[..8]
            )
        }),
        substrate: SandboxSubstrate::LocalSandbox,
        command: args.command.clone(),
        stdin,
        env,
        // A job from a starting point runs in a branch of it, not in cwd.
        working_directory: args.from_snapshot.is_none().then(|| cwd.to_string_lossy().into_owned()),
        labels,
        ttl_seconds: args.ttl,
        idle_timeout_seconds: None,
        sandbox: SandboxJobOptions {
            allow_network: overrides.allow_network,
            allow_containers: overrides.allow_containers,
            allow_kvm: overrides.allow_kvm,
            // Forwarded only when given, so the job keeps the launcher's
            // default; parsed (and refused off Linux) as the in-process
            // launch parses it.
            allow_nested_sandbox: match args.allow_nested_sandbox {
                Some(_) => Some(args.allow_nested_sandbox()?),
                None => None,
            },
            memory_max: overrides.memory_max.clone(),
            memory_high: overrides.memory_high.clone(),
            pids_max: overrides.pids_max,
            cpu_max: overrides.cpu_max.clone(),
            tmpfs_size: overrides.tmpfs_size.clone(),
            mode: overrides.mode.map(|_| "static".to_string()),
        },
        image: None,
        flavor: None,
        starting_point: args.from_snapshot.clone().map(StartingPointRequest::snapshot),
    };
    request
        .validate()
        .map_err(|(field, detail)| anyhow::anyhow!("invalid sandbox job ({field}): {detail}"))?;
    request
        .sandbox
        .validate()
        .map_err(|(field, detail)| anyhow::anyhow!("invalid sandbox option ({field}): {detail}"))?;
    Ok(request)
}

/// Read piped stdin (never a terminal) so it can be forwarded to the job, as
/// the in-process sandbox would inherit it.
fn forwarded_stdin() -> Result<Option<String>> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Ok(None);
    }
    let mut buf = Vec::new();
    stdin
        .lock()
        .take(MAX_STDIN_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .context("reading stdin for the sandbox job")?;
    if buf.len() > MAX_STDIN_BYTES {
        bail!("--via-daemon forwards at most {MAX_STDIN_BYTES} bytes of stdin");
    }
    if buf.is_empty() {
        return Ok(None);
    }
    String::from_utf8(buf)
        .map(Some)
        .context("--via-daemon forwards only UTF-8 stdin")
}

/// `ah sandbox --via-daemon | --detach`.
pub async fn run_via_daemon(args: &SandboxRunArgs, config: &crate::config::Config) -> Result<()> {
    let cwd = std::env::current_dir().context("Failed to get current working directory")?;
    let stdin = if args.detach {
        None
    } else {
        forwarded_stdin()?
    };
    let request = job_request_from_args(args, &cwd, std::env::vars(), stdin)?;
    let target = crate::rest_cli::RestTargetArgs::default()
        .client_or_start_local_daemon(config)
        .await
        .context("starting or reaching the local daemon for --via-daemon")?;
    let job: SandboxJob = target
        .post_json("/api/v1/sandbox-jobs", &request)
        .await
        .context("launching the sandbox job")?;
    if args.detach {
        crate::rest_cli::print_json(&job)?;
        return Ok(());
    }

    let id = job.id.clone();
    let job_path = format!("/api/v1/sandbox-jobs/{id}");
    let mut offsets = [0u64; 2];
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    let final_job = loop {
        drain_logs(&target, &id, &mut offsets).await?;
        let current: SandboxJob = target.get_json(&job_path).await?;
        if current.state.is_terminal() {
            drain_logs(&target, &id, &mut offsets).await?;
            break current;
        }
        tokio::select! {
            _ = &mut ctrl_c => {
                let _: serde_json::Value = target.delete_json(&job_path).await?;
                std::process::exit(130);
            }
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    };
    // The CLI owns this job: tombstone it now that its output is consumed.
    let _: serde_json::Value = target.delete_json(&job_path).await?;
    std::io::stdout().flush().ok();
    std::io::stderr().flush().ok();
    match final_job.state {
        SandboxJobState::Exited => std::process::exit(final_job.exit_code.unwrap_or(1)),
        SandboxJobState::Failed => bail!(
            "sandbox job {id} failed to launch: {}",
            final_job.error.unwrap_or_default()
        ),
        _ => bail!("sandbox job {id} was destroyed before it finished"),
    }
}

async fn drain_logs(
    target: &crate::rest_cli::RestTarget,
    id: &str,
    offsets: &mut [u64; 2],
) -> Result<()> {
    for (i, stream) in ["stdout", "stderr"].into_iter().enumerate() {
        loop {
            let doc = target
                .get_raw(&format!(
                    "/api/v1/sandbox-jobs/{id}/logs?stream={stream}&offset={}",
                    offsets[i]
                ))
                .await?;
            if doc.bytes.is_empty() {
                break;
            }
            offsets[i] += doc.bytes.len() as u64;
            if i == 0 {
                std::io::stdout().write_all(&doc.bytes)?;
                std::io::stdout().flush()?;
            } else {
                std::io::stderr().write_all(&doc.bytes)?;
                std::io::stderr().flush()?;
            }
            if doc.bytes.len() < 1024 * 1024 {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    // The job's working directory must be absolute: a rooted Unix path is
    // not on Windows, so the fixtures are spelled absolute on every platform.
    use ah_test_paths::platform_absolute as abs;
    use clap::Parser as _;

    /// A job's launcher takes the daemon's identity, not the request's: the
    /// daemon's database and snapshot socket win over a request that names
    /// others, a variable the daemon does not set is removed from the
    /// request, and an unresolvable or relative database refuses to open the
    /// manager instead of falling back to a default.
    #[test]
    #[serial_test::parallel(env)]
    fn a_job_launcher_inherits_the_daemons_identity_and_never_the_request_s() {
        let daemon_env = |key: &str| match key {
            "AH_HOME" => Some(abs("/fixture/daemon/ah-home")),
            "AH_DEV_MODE" => Some("1".to_string()),
            _ => None,
        };
        let db = PathBuf::from(abs("/fixture/daemon/state/daemon.sqlite"));
        let pinned = daemon_pinned_env(
            daemon_env,
            Ok(db.clone()),
            "/fixture/daemon/snapshots.sock".to_string(),
        )
        .unwrap();
        let mut env: BTreeMap<String, String> = [
            ("PATH", "/usr/bin"),
            (DAEMON_DB_ENV, "/fixture/elsewhere/daemon.sqlite"),
            (
                SNAPSHOTS_SOCKET_ENV,
                "/run/agentharborfsd/ah-fs-snapshots-daemon",
            ),
            ("AH_DAEMON_CONTROL_SOCK", "/fixture/elsewhere/d.sock"),
            ("AH_HOME", "/fixture/elsewhere"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        ah_rest_server::sandbox_jobs::apply_pinned_env(&mut env, &pinned);
        assert_eq!(env[DAEMON_DB_ENV], db.to_string_lossy());
        assert_eq!(env[SNAPSHOTS_SOCKET_ENV], "/fixture/daemon/snapshots.sock");
        assert_eq!(env["AH_HOME"], abs("/fixture/daemon/ah-home"));
        assert_eq!(env["AH_DEV_MODE"], "1");
        assert!(
            !env.contains_key("AH_DAEMON_CONTROL_SOCK"),
            "the request's control socket survived: {env:?}"
        );
        assert_eq!(env["PATH"], "/usr/bin", "other variables are untouched");

        assert!(
            daemon_pinned_env(daemon_env, Ok(PathBuf::from("daemon.sqlite")), "s".into()).is_err()
        );
        assert!(
            daemon_pinned_env(daemon_env, Err(anyhow::anyhow!("no home")), "s".into()).is_err()
        );
        assert!(daemon_pinned_env(daemon_env, Ok(db), String::new()).is_err());
    }

    #[derive(clap::Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: SandboxRunArgs,
    }

    fn parse(argv: &[&str]) -> SandboxRunArgs {
        Wrapper::try_parse_from(std::iter::once("x").chain(argv.iter().copied()))
            .expect("parse")
            .args
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cli_flags_map_onto_the_same_launcher_argv_the_daemon_runs() {
        let args = parse(&[
            "--via-daemon",
            "--allow-network",
            "yes",
            "--pids-max",
            "64",
            "--label",
            "pool=p1",
            "--ttl",
            "60",
            "--",
            "sh",
            "-c",
            "echo hi",
        ]);
        assert!(wants_daemon(&args));
        let req = job_request_from_args(
            &args,
            Path::new(&abs("/work")),
            vec![
                ("K".to_string(), "V".to_string()),
                (VIA_DAEMON_ENV.into(), "1".into()),
            ],
            None,
        )
        .unwrap();
        assert_eq!(req.labels.get("pool").map(String::as_str), Some("p1"));
        assert_eq!(req.ttl_seconds, Some(60));
        assert!(
            !req.env.contains_key(VIA_DAEMON_ENV),
            "must not recurse into the daemon"
        );
        let spec = SpawnSpec {
            job_id: "sbj_x".into(),
            name: req.name.clone(),
            command: req.command.clone(),
            stdin: None,
            env: BTreeMap::new(),
            workload_env: req.env.clone(),
            workload_env_path: "/w".into(),
            request_env: req.env.clone(),
            tenant: "t".into(),
            server_id: "ahsrv-test".into(),
            expires_at: chrono::Utc::now(),
            image: None,
            flavor: None,
            working_directory: "/work".into(),
            opened_working_directory: None,
            options: req.sandbox.clone(),
            labels: req.labels.clone(),
            stdout_path: "/o".into(),
            stderr_path: "/e".into(),
            command_status_path: "/s".into(),
        };
        let argv: Vec<String> = launcher_argv(
            Path::new("/bin/ah"),
            &spec,
            Path::new("/srv/ah/daemon.sqlite"),
        )
        .into_iter()
        .map(|s| s.into_string().unwrap())
        .collect();
        assert_eq!(
            argv,
            [
                "/bin/ah",
                "sandbox",
                "--mode",
                "static",
                "--no-escape",
                "--allow-network",
                "yes",
                "--pids-max",
                "64",
                "--workload-env-file",
                "/w",
                "--command-status-file",
                "/s",
                "--notification-drain-org",
                "t",
                "--notification-drain-database",
                "/srv/ah/daemon.sqlite",
                "--",
                "sh",
                "-c",
                "echo hi"
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn from_snapshot_launches_through_the_daemon_from_a_starting_point() {
        let args = parse(&["--from-snapshot", "sp-42", "--", "make", "test"]);
        assert!(
            wants_daemon(&args),
            "--from-snapshot implies the daemon path"
        );
        let req = job_request_from_args(&args, Path::new("/work"), Vec::new(), None).unwrap();
        assert_eq!(
            req.starting_point,
            Some(StartingPointRequest::snapshot("sp-42"))
        );
        assert_eq!(
            req.working_directory, None,
            "the job runs in its branch, not in the caller's directory"
        );
        assert!(req.validate_option_combinations().is_ok());
        // The same request a REST caller would send.
        let wire = serde_json::to_value(&req).unwrap();
        assert_eq!(
            wire["startingPoint"],
            serde_json::json!({ "snapshotId": "sp-42" })
        );
        assert!(wire.get("workingDirectory").is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn interactive_only_flags_are_rejected_not_dropped() {
        for extra in [
            &["--mode", "dynamic"][..],
            &["--mount-rw", "/tmp"][..],
            &["--branch", "b1"][..],
            &["--debug", "yes"][..],
            &["--notification-drain-org", "other-tenant"][..],
            &["--notification-drain-database", "/elsewhere.sqlite"][..],
        ] {
            let mut argv = vec!["--via-daemon"];
            argv.extend_from_slice(extra);
            argv.extend_from_slice(&["--", "true"]);
            let err = job_request_from_args(&parse(&argv), Path::new(&abs("/w")), Vec::new(), None)
                .expect_err("must reject");
            assert!(
                err.to_string().contains("cannot be combined with --via-daemon"),
                "{err}"
            );
        }
    }

    /// `ah sandbox --via-daemon --session-id` declares the job's session in
    /// its request environment as `AH_SANDBOX_SESSION_ID`, the one form the
    /// job's launcher reads it from.
    ///
    /// Fails if the flag is dropped on the daemon path (the job's statically
    /// sandboxed hook then gets no drain endpoint and answers `{}`), or if a
    /// blank flag declares a session.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn the_session_id_flag_reaches_the_job_as_its_declaration() {
        let declared = job_request_from_args(
            &parse(&["--via-daemon", "--session-id", " ses-1 ", "--", "true"]),
            Path::new(&abs("/w")),
            Vec::new(),
            None,
        )
        .expect("a declared session is a valid job");
        assert_eq!(
            declared
                .env
                .get(crate::notification_drain::ENV_SANDBOX_SESSION_ID)
                .map(String::as_str),
            Some("ses-1")
        );

        let blank = job_request_from_args(
            &parse(&["--via-daemon", "--session-id", "  ", "--", "true"]),
            Path::new(&abs("/w")),
            Vec::new(),
            None,
        )
        .expect("a blank session is not an error");
        assert!(
            !blank.env.contains_key(crate::notification_drain::ENV_SANDBOX_SESSION_ID),
            "a blank --session-id declares nothing: {:?}",
            blank.env
        );
    }

    /// A job's launcher takes nothing from the request's environment: the
    /// request's variables reach it only as the `--workload-env-file` it lays
    /// over the workload's environment, and a session the request declares
    /// reaches it as one `--session-id=<id>` argument, so an id that starts
    /// with `-` stays a value (Direct-Sandbox-Launch.md § The launcher's
    /// environment). Fails if the argv drops the file or the declared session,
    /// splits the flag from its value, or if a blank declaration becomes a
    /// flag.
    ///
    /// Falsifying mutation: `let mut flag = OsString::from("--session-id=");` -> `let mut flag = OsString::from("--session=");`
    ///
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn a_jobs_launcher_gets_the_workload_env_file_and_the_declared_session_in_argv() {
        let spec_with = |session: Option<&str>| {
            let mut request_env = BTreeMap::from([("JOB_VAR".to_string(), "v".to_string())]);
            if let Some(session) = session {
                request_env.insert(
                    crate::notification_drain::ENV_SANDBOX_SESSION_ID.to_string(),
                    session.to_string(),
                );
            }
            SpawnSpec {
                job_id: "sbj_x".into(),
                name: "n".into(),
                command: vec!["true".into()],
                stdin: None,
                env: BTreeMap::new(),
                workload_env: request_env.clone(),
                workload_env_path: "/state/sbj_x/workload-env.json".into(),
                request_env,
                tenant: "t".into(),
                server_id: "ahsrv-test".into(),
                expires_at: chrono::Utc::now(),
                image: None,
                flavor: None,
                working_directory: "/work".into(),
                opened_working_directory: None,
                options: Default::default(),
                labels: BTreeMap::new(),
                stdout_path: "/o".into(),
                stderr_path: "/e".into(),
                command_status_path: "/s".into(),
            }
        };
        let argv_of = |spec: &SpawnSpec| -> Vec<String> {
            launcher_argv(
                Path::new("/bin/ah"),
                spec,
                Path::new("/srv/ah/daemon.sqlite"),
            )
            .into_iter()
            .map(|s| s.into_string().unwrap())
            .collect()
        };
        // The launcher's own arguments, before the `--` that starts the
        // command.
        let own = |argv: &[String]| -> Vec<String> {
            let end = argv.iter().position(|a| a == "--").unwrap_or(argv.len());
            argv[..end].to_vec()
        };
        let flag_value = |argv: &[String], flag: &str| -> Option<String> {
            let own = own(argv);
            own.iter().position(|a| a == flag).and_then(|i| own.get(i + 1).cloned())
        };
        let session_args = |argv: &[String]| -> Vec<String> {
            own(argv).into_iter().filter(|a| a.starts_with("--session")).collect()
        };

        let declared = argv_of(&spec_with(Some(" ses-1 ")));
        assert_eq!(
            flag_value(&declared, "--workload-env-file").as_deref(),
            Some("/state/sbj_x/workload-env.json"),
            "{declared:?}"
        );
        assert_eq!(
            session_args(&declared),
            ["--session-id=ses-1"],
            "{declared:?}"
        );
        assert!(
            !declared.iter().any(|a| a.contains("JOB_VAR")),
            "a request variable must not appear in the argv: {declared:?}"
        );

        let dashed = argv_of(&spec_with(Some("-ses-2")));
        assert_eq!(session_args(&dashed), ["--session-id=-ses-2"], "{dashed:?}");

        let blank = argv_of(&spec_with(Some("  ")));
        assert!(session_args(&blank).is_empty(), "{blank:?}");
        let none = argv_of(&spec_with(None));
        assert!(session_args(&none).is_empty(), "{none:?}");
    }
}
