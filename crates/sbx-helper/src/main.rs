// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox helper binary that becomes PID 1 in the sandbox environment.

use clap::Parser;

#[cfg(target_os = "linux")]
use sandbox_core::{CgroupConfig, NamespaceConfig, ProcessConfig, Sandbox};
#[cfg(target_os = "linux")]
use sandbox_fs::FilesystemConfig;

#[cfg(target_os = "linux")]
use ah_logging::{Level, LogFormat, init};
#[cfg(target_os = "linux")]
use tracing::{info, warn};

use tracing::error;

/// How long sbx-helper waits, once the sandbox has ended, for its audit log
/// to drain: the entries still queued take microseconds, so only a sender
/// that outlives the sandbox (a seccomp supervisor task) can reach this.
#[cfg(target_os = "linux")]
const AUDIT_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Command line arguments for sbx-helper
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Command to execute in sandbox
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    command: Vec<String>,

    /// Working directory for the command
    #[arg(short = 'C', long)]
    working_dir: Option<String>,

    /// Enable debug mode
    #[arg(long)]
    debug: bool,

    /// Disable user namespace isolation
    ///
    /// Note: Disabling user namespaces may require CAP_SYS_ADMIN for other namespaces.
    /// User namespaces allow unprivileged creation of other namespace types.
    #[arg(long)]
    no_user_ns: bool,

    /// Disable mount namespace isolation
    ///
    /// Note: Mount operations require CAP_SYS_ADMIN (typically root privileges).
    #[arg(long)]
    no_mount_ns: bool,

    /// Disable PID namespace isolation
    ///
    /// Note: Creating PID namespaces requires CAP_SYS_ADMIN unless done within
    /// a user namespace created in the same unshare() call.
    #[arg(long)]
    no_pid_ns: bool,

    /// Read-write directory to allow in sandbox
    #[arg(long)]
    rw_dir: Option<String>,

    /// Enable static mode (blacklist + overlays) instead of dynamic mode
    #[arg(long)]
    static_mode: bool,

    /// Path to make writable via overlay filesystem in static mode (can be
    /// specified multiple times). Requires --static-mode: only the static
    /// posture applies overlays, so without it the workload would write the
    /// host path itself.
    #[arg(long, requires = "static_mode")]
    overlay: Vec<String>,

    /// Path to blacklist in static mode (can be specified multiple times).
    /// Requires --static-mode: only the static posture hides a blacklisted
    /// path, so without it the path would stay visible.
    #[arg(long, requires = "static_mode")]
    blacklist: Vec<String>,

    /// Bind SRC read-only over DEST inside the sandbox, like
    /// `bwrap --ro-bind` (can be specified multiple times).
    ///
    /// DEST must already exist and be a canonical path (no symbolic link in
    /// any component); SRC and DEST must both be files or both directories.
    /// The bind is never writable, even when DEST lies inside `--rw-dir`, and
    /// any failure to attach it aborts the launch.
    #[arg(
        long = "ro-bind",
        num_args = 2,
        value_names = ["SRC", "DEST"],
        action = clap::ArgAction::Append
    )]
    ro_bind: Vec<String>,

    /// Enable seccomp dynamic filesystem access control
    ///
    /// The filter is mandatory once requested: when it cannot be put in
    /// force, the sandbox is not started and sbx-helper exits non-zero,
    /// unless --allow-unfiltered is given.
    #[arg(long)]
    seccomp: bool,

    /// Run the workload WITHOUT the seccomp filter --seccomp requests when
    /// that filter cannot be put in force, instead of refusing to start.
    ///
    /// The workload then runs unfiltered: sbx-helper logs a warning and
    /// audits the state ("unfiltered", with the reason).
    #[arg(long, requires = "seccomp")]
    allow_unfiltered: bool,

    /// Enable debug mode for seccomp (allows ptrace operations)
    #[arg(long)]
    seccomp_debug: bool,

    /// Allow network access via slirp4netns
    #[arg(long)]
    allow_network: bool,

    /// Allow container workloads (enables /dev/fuse, cgroup delegation)
    #[arg(long)]
    allow_containers: bool,

    /// Allow KVM access for virtual machines
    #[arg(long)]
    allow_kvm: bool,

    /// Writable cgroup v2 root delegated to this helper
    #[arg(long, value_name = "PATH")]
    cgroup_root: Option<std::path::PathBuf>,

    /// Override the sandbox pids.max limit
    #[arg(long, value_name = "COUNT")]
    pids_max: Option<u64>,

    /// Override the sandbox memory.high limit in bytes
    #[arg(long, value_name = "BYTES")]
    memory_high: Option<u64>,

    /// Override the sandbox memory.max limit in bytes
    #[arg(long, value_name = "BYTES")]
    memory_max: Option<u64>,

    /// Override the sandbox memory.swap.max limit in bytes
    #[arg(long, value_name = "BYTES")]
    memory_swap_max: Option<u64>,

    /// Override the sandbox cpu.max value (for example, "20000 100000")
    #[arg(long, value_name = "QUOTA PERIOD")]
    cpu_max: Option<String>,
}

#[tokio::main]
#[cfg(target_os = "linux")]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    // Initialize logging
    let default_level = if args.debug {
        Level::DEBUG
    } else {
        Level::INFO
    };
    init("sbx-helper", default_level, LogFormat::Plaintext)?;

    info!("Starting sandbox helper with args: {:?}", args);

    // Create sandbox configuration
    // Network namespace is enabled by default for isolation; slirp4netns provides
    // internet access when --allow-network is specified.
    let namespace_config = NamespaceConfig {
        user_ns: !args.no_user_ns,
        mount_ns: !args.no_mount_ns,
        pid_ns: !args.no_pid_ns,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true, // Network isolation enabled by default
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    // Create process configuration
    let command = if args.command.is_empty() {
        vec!["/bin/sh".to_string()]
    } else {
        args.command.clone()
    };

    // Prepare environment variables for the sandboxed process
    let mut env_vars = std::env::vars().collect::<Vec<(String, String)>>();
    // Set environment variable to indicate we're running in a sandboxed test environment
    // This allows test programs to safely perform resource-intensive operations
    env_vars.push(("SANDBOX_TEST_MODE".to_string(), "1".to_string()));

    let process_config = ProcessConfig {
        command,
        working_dir: args.working_dir.clone(),
        env: env_vars,
        tmpfs_size: None,    // Use default tmpfs size for /tmp isolation
        net_isolation: true, // Network isolation enabled by default
        allow_internet: args.allow_network, // Internet access via slirp4netns if --allow-network
        agentharborfs_overlay: None, // No AgentHarborFS overlay for sbx-helper (not using fs-snapshots)
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false, // Container workloads disabled by default in sbx-helper
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    // Create filesystem configuration
    let mut fs_config = FilesystemConfig::default();
    if let Some(rw_dir) = &args.rw_dir {
        fs_config.working_dir = Some(rw_dir.clone());
        fs_config.bind_mounts.push((rw_dir.clone(), rw_dir.clone()));
    }
    fs_config.static_mode = args.static_mode;
    fs_config.overlay_paths = args.overlay.clone();
    fs_config.blacklist_paths = args.blacklist.clone();
    // clap guarantees `--ro-bind` always takes exactly two values.
    fs_config.readonly_bind_mounts = args
        .ro_bind
        .chunks_exact(2)
        .map(|pair| (pair[0].clone(), pair[1].clone()))
        .collect();

    if args.cgroup_root.is_none()
        && (args.pids_max.is_some()
            || args.memory_high.is_some()
            || args.memory_max.is_some()
            || args.memory_swap_max.is_some()
            || args.cpu_max.is_some())
    {
        anyhow::bail!("cgroup limit overrides require --cgroup-root");
    }
    let mut cgroup_config = args.cgroup_root.clone().map(|root| CgroupConfig {
        cgroup_root: root,
        ..CgroupConfig::default()
    });
    if let Some(max) = args.pids_max {
        cgroup_config.as_mut().expect("root checked above").pids.max = Some(max);
    }
    if let Some(high) = args.memory_high {
        cgroup_config.as_mut().expect("root checked above").memory.high = Some(high);
    }
    if let Some(max) = args.memory_max {
        cgroup_config.as_mut().expect("root checked above").memory.max = Some(max);
    }
    if let Some(max) = args.memory_swap_max {
        cgroup_config.as_mut().expect("root checked above").memory.swap_max = Some(max);
    }
    if let Some(max) = args.cpu_max.clone() {
        cgroup_config.as_mut().expect("root checked above").cpu.max = Some(max);
    }

    // Initialize sandbox with cgroups, seccomp, and networking enabled.
    // Supplying a manager makes enforcement mandatory: setup and attachment
    // errors propagate instead of degrading to an unconstrained workload.
    //
    // The sandbox dies with this helper (`with_launcher_lifecycle`). The
    // sandbox's PID-namespace init is not this process's child but its
    // grandchild, behind the setup helper (`agent-harbor-sandbox-setup`), so
    // killing this process alone tears nothing down: without the lifecycle
    // the setup helper was reparented to init and the workload ran on. That
    // is how the safety harness leaked sandboxes spinning for hours: the
    // harness died, its `PR_SET_PDEATHSIG` killed this helper, and nothing
    // reached further. With it, the setup helper and the namespace init each
    // carry a parent-death signal (re-armed after their credential changes),
    // so the kill propagates down the chain and the namespace init's death
    // takes every process in the namespace with it. See
    // issues/2026-10-24-leaked-safety-harness-sandboxes-spin-for-hours-and-pin-zfs-branch-snapshots.org.
    let mut sandbox = Sandbox::with_namespace_config(namespace_config)
        .with_process_config(process_config)
        .with_launcher_lifecycle();
    if let Some(cgroup_config) = cgroup_config {
        sandbox = sandbox.with_cgroups(cgroup_config);
    }

    // Enable networking if requested
    if args.allow_network {
        sandbox = sandbox.with_default_network();
        info!("Network access enabled via slirp4netns");
    }

    // Request seccomp if asked to. The sandbox puts the filter in force or
    // refuses the launch (unless --allow-unfiltered), and it is the sandbox
    // that logs "enabled", once the filter is installed: requesting the
    // filter here does not mean the workload will have it.
    let mut audit_drain = None;
    if args.seccomp {
        use sandbox_proto::supervisor::SupervisorChannel;
        use sandbox_seccomp::SeccompConfig;
        use tokio::sync::mpsc;

        // Create channels for supervisor communication
        // The supervisor client enables bidirectional request-response communication
        let (supervisor_client, _supervisor_server) = SupervisorChannel::new();

        // The sandbox's audit channel: the filter's settled state
        // (`sandbox_core::SeccompStatus`), and the filesystem access attempts
        // of a running filter. Every entry goes to this helper's log.
        let (audit_tx, audit_rx) = mpsc::unbounded_channel();
        audit_drain = Some(tokio::spawn(log_audit_entries(audit_rx)));

        // TODO: Implement proper supervisor integration that uses _supervisor_server
        // to receive requests and send responses. For now, requests will timeout
        // and be denied since nothing is receiving from the server.
        let seccomp_config = SeccompConfig {
            debug_mode: args.seccomp_debug,
            supervisor_client: Some(supervisor_client),
            audit_tx: Some(audit_tx),
            root_dir: std::path::PathBuf::from("/"),
            ..Default::default()
        };

        sandbox = sandbox.with_seccomp(seccomp_config);
        if args.allow_unfiltered {
            sandbox = sandbox.allowing_unfiltered_seccomp();
        }
        info!(
            allow_unfiltered = args.allow_unfiltered,
            "Seccomp dynamic filesystem access control requested"
        );
    }

    // Enable device management if requested
    if args.allow_containers || args.allow_kvm {
        if args.allow_containers && args.allow_kvm {
            sandbox = sandbox.with_container_and_vm_devices();
            info!("Device access enabled for both containers and VMs");
        } else if args.allow_containers {
            sandbox = sandbox.with_container_devices();
            info!("Device access enabled for containers (/dev/fuse, storage dirs)");
        } else if args.allow_kvm {
            sandbox = sandbox.with_vm_devices();
            info!("Device access enabled for VMs (/dev/kvm)");
        }
    }

    // The filesystem policy is applied by the sandbox child inside its own
    // mount namespace (`ProcessManager::mount_proc`). Nothing is mounted in the
    // helper's own (host) namespace, and there is no host-side
    // `Sandbox::start()`: it would try to enter namespaces in this
    // multi-threaded process and set up mounts on the host.
    sandbox = sandbox.with_filesystem(fs_config);

    if args.allow_network {
        let current_pid = std::process::id();
        sandbox.set_network_target_pid(current_pid)?;
        info!("Set network target PID to {}", current_pid);
    }

    // Execute the process as PID 1 in the child and wait for completion;
    // cgroup cleanup runs on every path, including setup failures.
    let execution = sandbox.exec_process().await.map_err(|e| match e {
        sandbox_core::error::Error::Seccomp(_) => anyhow::Error::new(e).context(
            "refusing to start the sandbox: --seccomp requested a seccomp filter that is not in \
             force (pass --allow-unfiltered to run the workload without it)",
        ),
        other => anyhow::Error::new(other),
    });
    let cgroup_cleanup = sandbox.stop();
    // The sandbox holds the sending ends of the audit channel: dropping it
    // lets the drain log every remaining entry and finish. The wait is
    // bounded, so a sender that outlives the sandbox cannot keep this helper
    // from exiting.
    drop(sandbox);
    if let Some(drain) = audit_drain {
        match tokio::time::timeout(AUDIT_DRAIN_TIMEOUT, drain).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => error!("Audit log task failed: {e}"),
            Err(_) => warn!(
                "The audit log was still open {AUDIT_DRAIN_TIMEOUT:?} after the sandbox ended; \
                 not waiting for it"
            ),
        }
    }
    match (execution, cgroup_cleanup) {
        (Ok(()), Ok(())) => {
            info!("Sandbox execution completed successfully");
            Ok(())
        }
        (execution, cgroup_cleanup) => {
            error!(
                ?execution,
                ?cgroup_cleanup,
                "Sandbox execution or cleanup failed"
            );
            execution?;
            cgroup_cleanup?;
            Ok(())
        }
    }
}

/// Log every audit entry of the sandbox (see `sandbox_proto::Message::Audit`)
/// until the sandbox drops its end of the channel. The seccomp filter's
/// settled state is one: event `seccomp_filter`, with the details `state`
/// (`filtered`, `unfiltered` or `refused`) and `reason`.
#[cfg(target_os = "linux")]
async fn log_audit_entries(
    mut audit_rx: tokio::sync::mpsc::UnboundedReceiver<sandbox_proto::Message>,
) {
    while let Some(message) = audit_rx.recv().await {
        match message {
            sandbox_proto::Message::Audit(entry) => info!(
                event = %entry.event,
                details = %entry.details,
                timestamp = entry.timestamp,
                "Sandbox audit"
            ),
            other => info!(message = ?other, "Sandbox audit"),
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    error!("sbx-helper is only available on Linux systems");
    std::process::exit(1);
}
