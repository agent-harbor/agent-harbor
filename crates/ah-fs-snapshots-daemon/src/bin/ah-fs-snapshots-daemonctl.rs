// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#[cfg(unix)]
mod unix_only {

    use std::env;
    use std::io::{self, Write};
    use std::path::PathBuf;
    use std::time::Duration;

    use ah_fs_snapshots_daemon::client::{
        AgentHarborFsFuseBackstore, AgentHarborFsFuseMountRequest, AgentHarborFsFuseState,
        AgentHarborFsFuseStatusData, AgentHarborFsHostFsBackstore,
        AgentHarborFsInterposeMountHints, AgentHarborFsInterposeMountRequest,
        AgentHarborFsInterposeStatusData, AgentHarborFsMaterializationMode,
        AgentHarborFsRamDiskBackstore, DaemonClient, get_default_fuse_runtime_dir,
        get_default_log_dir, get_default_mount_point, get_default_socket_path,
    };
    use anyhow::Result;
    use clap::{Parser, Subcommand, ValueEnum};
    use serde::Serialize;

    #[derive(Parser, Debug)]
    #[command(
        name = "ah-fs-snapshots-daemonctl",
        about = "Control utility for ah-fs-snapshots-daemon"
    )]
    struct Cli {
        /// Path to the daemon Unix socket.
        ///
        /// When running inside a git worktree, defaults to a worktree-specific path
        /// to prevent socket conflicts between multiple worktrees.
        #[arg(long)]
        socket_path: Option<PathBuf>,

        #[command(subcommand)]
        command: Option<Command>,
    }

    #[derive(Subcommand, Debug)]
    enum Command {
        /// Ping the daemon to check if it's alive and responsive
        Ping,
        /// Print the default socket path and exit (useful for scripts)
        PrintSocketPath,
        /// Print the default mount point and exit (useful for scripts): the
        /// default mount name beneath the daemon's per-user root when the
        /// daemon names one, else the pre-containment default
        /// (`AGENTHARBORFS_FUSE_MOUNT_POINT` is printed verbatim)
        PrintMountPoint,
        /// Print this user's per-user root, the daemon-owned directory every
        /// mount point, interpose runtime directory and interpose socket must
        /// lie strictly beneath, and exit (asks the daemon)
        PrintUserRoot,
        /// Print the default FUSE runtime directory and exit (useful for scripts)
        PrintFuseRuntimeDir,
        /// Print the default log directory and exit (useful for scripts)
        PrintLogDir,
        /// Manage the AgentHarborFS FUSE mount lifecycle
        #[command(subcommand)]
        Fuse(FuseCommand),
        /// Manage the AgentHarborFS macOS interpose daemon lifecycle
        #[command(subcommand)]
        Interpose(InterposeCommand),
    }

    #[derive(Subcommand, Debug)]
    enum FuseCommand {
        /// Mount the AgentHarborFS FUSE filesystem via the daemon
        Mount(MountArgs),
        /// Unmount the AgentHarborFS FUSE filesystem
        Unmount,
        /// Show the current mount status
        Status(StatusArgs),
    }

    #[derive(Subcommand, Debug)]
    enum InterposeCommand {
        /// Mount the AgentHarborFS interpose daemon via the supervisor
        Mount(InterposeMountArgs),
        /// Stop the AgentHarborFS interpose daemon
        Unmount,
        /// Show the current interpose daemon status
        Status(InterposeStatusArgs),
    }

    #[derive(Parser, Debug)]
    struct MountArgs {
        /// Target mount point. The daemon serves one only strictly beneath
        /// the per-user root of `--uid` (`print-user-root`) and refuses any
        /// other. Default: the default mount name beneath that root
        /// (`/tmp/agentharborfs` for a daemon that predates per-user roots).
        #[arg(long)]
        mount_point: Option<PathBuf>,

        /// UID that should own the mount point
        #[arg(long)]
        uid: Option<u32>,

        /// GID that should own the mount point
        #[arg(long)]
        gid: Option<u32>,

        /// Allow other users to access the mount
        #[arg(long)]
        allow_other: bool,

        /// Allow root to access the mount
        #[arg(long)]
        allow_root: bool,

        /// Ask the FUSE host to auto-unmount when it exits
        #[arg(long)]
        auto_unmount: bool,

        /// Enable kernel writeback cache
        #[arg(long)]
        writeback_cache: bool,

        /// Timeout (milliseconds) to wait for .agentharborfs/control
        #[arg(long, default_value_t = 15_000)]
        mount_timeout_ms: u32,

        /// Which backstore implementation to use
        #[arg(long, value_enum, default_value_t = BackstoreKind::InMemory)]
        backstore: BackstoreKind,

        /// Root directory for HostFs backstore
        #[arg(long)]
        hostfs_root: Option<PathBuf>,

        /// Prefer native snapshots when using HostFs
        #[arg(long)]
        hostfs_prefer_native_snapshots: bool,

        /// Size of the RAM disk backstore (MiB)
        #[arg(long, default_value_t = 1024)]
        ramdisk_size_mb: u32,

        /// Overlay materialization mode for branch creation.
        /// Controls whether files are copied to upper layer at branch creation time.
        #[arg(long, value_enum, default_value_t = MaterializationModeKind::Lazy)]
        materialization: MaterializationModeKind,

        /// Print JSON status output
        #[arg(long)]
        json: bool,
    }

    /// Overlay materialization mode for branch creation
    #[derive(ValueEnum, Clone, Debug, Default, PartialEq, Eq)]
    enum MaterializationModeKind {
        /// Files remain in lower layer until first write. O(1) branch creation.
        #[default]
        #[value(name = "lazy")]
        Lazy,
        /// Copy all files to upper layer at branch creation; uses
        /// reflink when the backstore filesystem supports it,
        /// byte-copy otherwise.  ZFS-like isolation.
        #[value(name = "eager")]
        Eager,
    }

    impl MaterializationModeKind {
        fn as_proto(&self) -> AgentHarborFsMaterializationMode {
            match self {
                Self::Lazy => AgentHarborFsMaterializationMode::lazy(),
                Self::Eager => AgentHarborFsMaterializationMode::eager(),
            }
        }
    }

    #[derive(Parser, Debug)]
    struct StatusArgs {
        /// Print JSON status output
        #[arg(long)]
        json: bool,

        /// Do not exit with an error when the mount is not running
        #[arg(long)]
        allow_not_ready: bool,
    }

    #[derive(Parser, Debug)]
    struct InterposeMountArgs {
        /// Repository root exposed through AgentHarborFS
        #[arg(long, default_value = ".")]
        repo_root: PathBuf,

        /// Optional fully-qualified socket path for daemon-managed sessions.
        /// It must lie, in a directory of its own, strictly beneath this
        /// user's per-user root (`print-user-root`); the daemon refuses any
        /// other.
        #[arg(long)]
        socket_path: Option<PathBuf>,

        /// Runtime directory for pid/log/status metadata; strictly beneath
        /// the per-user root, like `--socket-path`
        #[arg(long)]
        runtime_dir: Option<PathBuf>,

        /// Timeout (milliseconds) to wait for the daemon socket
        #[arg(long, default_value_t = 5_000)]
        mount_timeout_ms: u32,

        /// Print JSON status output
        #[arg(long)]
        json: bool,
    }

    #[derive(Parser, Debug)]
    struct InterposeStatusArgs {
        /// Print JSON status output
        #[arg(long)]
        json: bool,

        /// Do not exit with an error when the daemon is not running
        #[arg(long)]
        allow_not_ready: bool,
    }

    #[derive(Copy, Clone, Debug, ValueEnum, Eq, PartialEq)]
    enum BackstoreKind {
        #[value(name = "in-memory")]
        InMemory,
        #[value(name = "hostfs")]
        Hostfs,
        #[value(name = "ramdisk")]
        Ramdisk,
    }

    #[derive(Serialize)]
    struct StatusPrint<'a> {
        state: &'a str,
        healthy: bool,
        mount_point: String,
        pid: u64,
        restart_count: u32,
        log_path: String,
        runtime_dir: String,
        backstore: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        last_error: Option<String>,
    }

    #[derive(Serialize)]
    struct InterposeStatusPrint {
        state: &'static str,
        healthy: bool,
        socket_path: String,
        pid: u64,
        restart_count: u32,
        log_path: String,
        runtime_dir: String,
        repo_root: String,
        backstore_root: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        last_error: Option<String>,
    }

    pub fn main_impl() {
        if let Err(err) = run() {
            let _ = writeln!(io::stderr(), "{err}");
            std::process::exit(1);
        }
    }

    fn run() -> Result<()> {
        let cli = Cli::parse();

        // Explicit socket selections remain exact. With no override, control
        // operations use the client's migration-aware connection path while
        // PrintSocketPath continues to report the current server/startup path.
        let socket_path = cli.socket_path.or_else(|| {
            std::env::var(DaemonClient::SOCKET_ENV_VAR)
                .ok()
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        });
        let client = socket_path
            .as_ref()
            .map(DaemonClient::with_socket_path)
            .unwrap_or_else(DaemonClient::new);

        // If no command is given, default to ping
        let command = cli.command.unwrap_or(Command::Ping);

        match command {
            Command::Ping => {
                client.ping().map_err(|e| anyhow::anyhow!("ping failed: {e}"))?;
                writeln!(io::stdout(), "pong")?;
            }
            Command::PrintSocketPath => {
                // Print the computed socket path and exit (useful for scripts that need
                // to pass the path to sudo, where git worktree detection won't work)
                let startup_path =
                    socket_path.unwrap_or_else(|| PathBuf::from(get_default_socket_path()));
                writeln!(io::stdout(), "{}", startup_path.display())?;
            }
            Command::PrintMountPoint => {
                // Print the computed mount point and exit (useful for scripts that need
                // to pass the path to sudo, where git worktree detection won't work)
                let fallback = PathBuf::from(get_default_mount_point());
                let mount_point =
                    default_mount_point(&client, default_uid(), default_gid(), fallback);
                writeln!(io::stdout(), "{}", mount_point.display())?;
            }
            Command::PrintUserRoot => {
                let root = client
                    .resolve_user_root_for(default_uid(), default_gid())
                    .map_err(|e| anyhow::anyhow!("resolving the per-user root failed: {e}"))?;
                writeln!(io::stdout(), "{}", root.display())?;
            }
            Command::PrintFuseRuntimeDir => {
                // Print the computed FUSE runtime directory and exit (useful for scripts
                // that need to pass the path to sudo, where git worktree detection won't work)
                writeln!(io::stdout(), "{}", get_default_fuse_runtime_dir())?;
            }
            Command::PrintLogDir => {
                // Print the computed log directory and exit (useful for scripts
                // that need the worktree-specific log directory)
                writeln!(io::stdout(), "{}", get_default_log_dir())?;
            }
            Command::Fuse(cmd) => match cmd {
                FuseCommand::Mount(args) => do_mount(&client, args)?,
                FuseCommand::Unmount => do_unmount(&client)?,
                FuseCommand::Status(args) => do_status(&client, args.json, args.allow_not_ready)?,
            },
            Command::Interpose(cmd) => match cmd {
                InterposeCommand::Mount(args) => do_interpose_mount(&client, args)?,
                InterposeCommand::Unmount => do_interpose_unmount(&client)?,
                InterposeCommand::Status(args) => {
                    do_interpose_status(&client, args.json, args.allow_not_ready)?
                }
            },
        }

        Ok(())
    }

    fn do_mount(client: &DaemonClient, args: MountArgs) -> Result<()> {
        let request = to_mount_request(client, &args)?;
        let status = client
            .mount_agentharborfs_fuse(request)
            .map_err(|e| anyhow::anyhow!("daemon mount failed: {e}"))?;
        print_fuse_status(&status, args.json)?;
        Ok(())
    }

    fn do_unmount(client: &DaemonClient) -> Result<()> {
        client
            .unmount_agentharborfs_fuse(b"")
            .map_err(|e| anyhow::anyhow!("daemon unmount failed: {e}"))?;
        writeln!(io::stdout(), "AgentHarborFS FUSE mount unmounted")?;
        Ok(())
    }

    fn do_status(client: &DaemonClient, json: bool, allow_not_ready: bool) -> Result<()> {
        let status = client
            .status_agentharborfs_fuse(b"")
            .map_err(|e| anyhow::anyhow!("daemon status failed: {e}"))?;
        let state = print_fuse_status(&status, json)?;
        if state != AgentHarborFsFuseState::Running && !allow_not_ready {
            anyhow::bail!(
                "AgentHarborFS FUSE mount is not running (state: {})",
                state_name(state)
            );
        }
        Ok(())
    }

    fn do_interpose_mount(client: &DaemonClient, args: InterposeMountArgs) -> Result<()> {
        let request = to_interpose_request(&args)?;
        let hints = to_interpose_hints(&args);
        let status = match hints {
            Some(hints) => client
                .mount_agentharborfs_interpose_with_hints(request, hints)
                .map_err(|e| anyhow::anyhow!("daemon interpose mount failed: {e}"))?,
            None => client
                .mount_agentharborfs_interpose(request)
                .map_err(|e| anyhow::anyhow!("daemon interpose mount failed: {e}"))?,
        };
        print_interpose_status(&status, args.json)?;
        Ok(())
    }

    fn do_interpose_unmount(client: &DaemonClient) -> Result<()> {
        client
            .unmount_agentharborfs_interpose()
            .map_err(|e| anyhow::anyhow!("daemon interpose unmount failed: {e}"))?;
        writeln!(io::stdout(), "AgentHarborFS interpose daemon stopped")?;
        Ok(())
    }

    fn do_interpose_status(client: &DaemonClient, json: bool, allow_not_ready: bool) -> Result<()> {
        let status = client
            .status_agentharborfs_interpose()
            .map_err(|e| anyhow::anyhow!("daemon interpose status failed: {e}"))?;
        let state = print_interpose_status(&status, json)?;
        if state != AgentHarborFsFuseState::Running && !allow_not_ready {
            anyhow::bail!(
                "AgentHarborFS interpose daemon is not running (state: {})",
                state_name(state)
            );
        }
        Ok(())
    }

    /// The mount point a script or `fuse mount` uses when none is named: the
    /// default mount's name (`agentharborfs[-<worktree>]`) beneath the per-user
    /// root of `uid` that the daemon names, as the daemon serves a mount
    /// point only there. `fallback` when `AGENTHARBORFS_FUSE_MOUNT_POINT`
    /// names one (it is `fallback`, verbatim) or the daemon does not answer
    /// (not running, or older than per-user roots).
    fn default_mount_point(
        client: &DaemonClient,
        uid: u32,
        gid: u32,
        fallback: PathBuf,
    ) -> PathBuf {
        if env::var_os("AGENTHARBORFS_FUSE_MOUNT_POINT").is_some_and(|v| !v.is_empty()) {
            return PathBuf::from(get_default_mount_point());
        }
        let leaf = PathBuf::from(get_default_mount_point())
            .file_name()
            .map(|name| name.to_os_string())
            .unwrap_or_else(|| "agentharborfs".into());
        match client
            .clone()
            .with_io_timeout(Duration::from_secs(5))
            .resolve_user_root_for(uid, gid)
        {
            Ok(root) => root.join(leaf),
            Err(_) => fallback,
        }
    }

    fn to_mount_request(
        client: &DaemonClient,
        args: &MountArgs,
    ) -> Result<AgentHarborFsFuseMountRequest> {
        let uid = args.uid.unwrap_or_else(default_uid);
        let gid = args.gid.unwrap_or_else(default_gid);
        let mount_point = args
            .mount_point
            .clone()
            .unwrap_or_else(|| {
                default_mount_point(client, uid, gid, PathBuf::from("/tmp/agentharborfs"))
            })
            .to_string_lossy()
            .into_owned()
            .into_bytes();
        let backstore = build_backstore(args)?;

        Ok(AgentHarborFsFuseMountRequest {
            mount_point,
            uid,
            gid,
            allow_other: args.allow_other,
            allow_root: args.allow_root,
            auto_unmount: args.auto_unmount,
            writeback_cache: args.writeback_cache,
            mount_timeout_ms: args.mount_timeout_ms,
            backstore,
            materialization_mode: args.materialization.as_proto(),
        })
    }

    fn to_interpose_request(
        args: &InterposeMountArgs,
    ) -> Result<AgentHarborFsInterposeMountRequest> {
        Ok(AgentHarborFsInterposeMountRequest {
            repo_root: args.repo_root.to_string_lossy().into_owned().into_bytes(),
            uid: current_uid(),
            gid: current_gid(),
            mount_timeout_ms: args.mount_timeout_ms,
        })
    }

    fn to_interpose_hints(args: &InterposeMountArgs) -> Option<AgentHarborFsInterposeMountHints> {
        let socket_path = args
            .socket_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned().into_bytes())
            .unwrap_or_default();
        let runtime_dir = args
            .runtime_dir
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned().into_bytes())
            .unwrap_or_default();

        if socket_path.is_empty() && runtime_dir.is_empty() {
            None
        } else {
            Some(AgentHarborFsInterposeMountHints {
                socket_path,
                runtime_dir,
            })
        }
    }

    fn build_backstore(args: &MountArgs) -> Result<AgentHarborFsFuseBackstore> {
        let backstore = match args.backstore {
            BackstoreKind::InMemory => AgentHarborFsFuseBackstore::InMemory(Vec::new()),
            BackstoreKind::Hostfs => {
                let root = args
                    .hostfs_root
                    .as_ref()
                    .ok_or_else(|| {
                        anyhow::anyhow!("--hostfs-root is required for hostfs backstore")
                    })?
                    .to_string_lossy()
                    .into_owned()
                    .into_bytes();
                AgentHarborFsFuseBackstore::HostFs(AgentHarborFsHostFsBackstore {
                    root,
                    prefer_native_snapshots: args.hostfs_prefer_native_snapshots,
                })
            }
            BackstoreKind::Ramdisk => {
                AgentHarborFsFuseBackstore::RamDisk(AgentHarborFsRamDiskBackstore {
                    size_mb: args.ramdisk_size_mb,
                })
            }
        };

        Ok(backstore)
    }

    fn default_uid() -> u32 {
        sudo_override("SUDO_UID").unwrap_or_else(|| unsafe { libc::geteuid() })
    }

    fn default_gid() -> u32 {
        sudo_override("SUDO_GID").unwrap_or_else(|| unsafe { libc::getegid() })
    }

    fn current_uid() -> u32 {
        unsafe { libc::geteuid() }
    }

    fn current_gid() -> u32 {
        unsafe { libc::getegid() }
    }

    fn sudo_override(var: &str) -> Option<u32> {
        env::var(var).ok().and_then(|value| value.parse::<u32>().ok())
    }

    fn print_fuse_status(
        status: &AgentHarborFsFuseStatusData,
        json: bool,
    ) -> anyhow::Result<AgentHarborFsFuseState> {
        let state = AgentHarborFsFuseState::from_code(status.state);
        let output = StatusPrint {
            state: state_name(state),
            healthy: state == AgentHarborFsFuseState::Running,
            mount_point: String::from_utf8_lossy(&status.mount_point).into_owned(),
            pid: status.pid,
            restart_count: status.restart_count,
            log_path: String::from_utf8_lossy(&status.log_path).into_owned(),
            runtime_dir: String::from_utf8_lossy(&status.runtime_dir).into_owned(),
            backstore: describe_backstore(&status.backstore),
            last_error: if status.last_error.is_empty() {
                None
            } else {
                Some(String::from_utf8_lossy(&status.last_error).into_owned())
            },
        };

        if json {
            writeln!(
                io::stdout(),
                "{}",
                serde_json::to_string_pretty(&output).unwrap()
            )?;
        } else {
            let mut stdout = io::stdout();
            writeln!(stdout, "state: {}", output.state)?;
            writeln!(stdout, "healthy: {}", output.healthy)?;
            writeln!(stdout, "mount_point: {}", output.mount_point)?;
            writeln!(stdout, "pid: {}", output.pid)?;
            writeln!(stdout, "restart_count: {}", output.restart_count)?;
            writeln!(stdout, "log_path: {}", output.log_path)?;
            writeln!(stdout, "runtime_dir: {}", output.runtime_dir)?;
            writeln!(stdout, "backstore: {}", output.backstore)?;
            if let Some(err) = output.last_error.as_deref() {
                writeln!(stdout, "last_error: {}", err)?;
            }
        }

        Ok(state)
    }

    fn print_interpose_status(
        status: &AgentHarborFsInterposeStatusData,
        json: bool,
    ) -> anyhow::Result<AgentHarborFsFuseState> {
        let state = AgentHarborFsFuseState::from_code(status.state);
        let output = InterposeStatusPrint {
            state: state_name(state),
            healthy: state == AgentHarborFsFuseState::Running,
            socket_path: String::from_utf8_lossy(&status.socket_path).into_owned(),
            pid: status.pid,
            restart_count: status.restart_count,
            log_path: String::from_utf8_lossy(&status.log_path).into_owned(),
            runtime_dir: String::from_utf8_lossy(&status.runtime_dir).into_owned(),
            repo_root: String::from_utf8_lossy(&status.repo_root).into_owned(),
            backstore_root: String::from_utf8_lossy(&status.backstore_root).into_owned(),
            last_error: if status.last_error.is_empty() {
                None
            } else {
                Some(String::from_utf8_lossy(&status.last_error).into_owned())
            },
        };

        if json {
            writeln!(io::stdout(), "{}", serde_json::to_string_pretty(&output)?)?;
        } else {
            writeln!(io::stdout(), "AgentHarborFS interpose daemon status:")?;
            writeln!(io::stdout(), "  state       : {}", output.state)?;
            writeln!(io::stdout(), "  socket_path : {}", output.socket_path)?;
            writeln!(io::stdout(), "  pid         : {}", output.pid)?;
            writeln!(io::stdout(), "  restart_cnt : {}", output.restart_count)?;
            writeln!(io::stdout(), "  log_path    : {}", output.log_path)?;
            writeln!(io::stdout(), "  runtime_dir : {}", output.runtime_dir)?;
            writeln!(io::stdout(), "  repo_root   : {}", output.repo_root)?;
            writeln!(io::stdout(), "  backstore   : {}", output.backstore_root)?;
            if let Some(err) = &output.last_error {
                writeln!(io::stdout(), "  last_error  : {}", err)?;
            }
        }

        Ok(state)
    }

    fn state_name(state: AgentHarborFsFuseState) -> &'static str {
        match state {
            AgentHarborFsFuseState::Unknown => "unknown",
            AgentHarborFsFuseState::Starting => "starting",
            AgentHarborFsFuseState::Running => "running",
            AgentHarborFsFuseState::BackingOff => "backing_off",
            AgentHarborFsFuseState::Unmounted => "unmounted",
            AgentHarborFsFuseState::Failed => "failed",
        }
    }

    fn describe_backstore(backstore: &AgentHarborFsFuseBackstore) -> String {
        match backstore {
            AgentHarborFsFuseBackstore::InMemory(_) => "InMemory".to_string(),
            AgentHarborFsFuseBackstore::HostFs(opts) => format!(
                "HostFs(root={}, prefer_native_snapshots={})",
                String::from_utf8_lossy(&opts.root),
                opts.prefer_native_snapshots
            ),
            AgentHarborFsFuseBackstore::RamDisk(opts) => format!("RamDisk({}MiB)", opts.size_mb),
            AgentHarborFsFuseBackstore::Overlay(opts) => format!(
                "Overlay(lower_root={})",
                String::from_utf8_lossy(&opts.root)
            ),
        }
    }
} // mod unix_only

#[cfg(unix)]
fn main() {
    unix_only::main_impl();
}

#[cfg(not(unix))]
fn main() {
    use std::io::Write;
    // User-facing "not supported" message goes to stderr directly;
    // structured logging is not warranted for a stub main.
    let _ = writeln!(
        std::io::stderr(),
        "ah-fs-snapshots-daemonctl is supported only on Unix platforms"
    );
    std::process::exit(1);
}
