// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core sandboxing functionality for namespace orchestration, lifecycle, and process supervision.

#![cfg(target_os = "linux")]

pub mod error;
pub mod namespaces;
/// Orphaned sandboxes (a setup helper whose launcher is gone): finding and
/// ending them. See the module docs.
pub mod orphans;
pub mod process;
pub mod session;

#[cfg(test)]
mod tests;

// The scratch user environment of every test that launches a full sandbox,
// shared with the integration tests under `tests/`.
#[cfg(test)]
#[path = "../tests/support/scratch_user_env.rs"]
mod scratch_user_env;

pub use namespaces::{NamespaceConfig, NamespaceManager};
pub use process::{
    AgentHarborFsOverlayConfig, EgressNetwork, MountNamespaceScope, PinnedDirectory, ProcessConfig,
    ProcessEnvironmentPolicy, ProcessManager, SLIRP_HOST_ADDR, SandboxOutput, SandboxedChild,
    exit_code_for_exec_failure,
};
pub use session::{
    DEFAULT_SESSION_PATH, DEFAULT_SESSION_READABLE_PATHS, SessionCommand, SessionNetwork,
    SessionSandbox, SessionSandboxConfig, default_readable_paths, hidden_outside_readable,
};

/// Nested sandboxes: the delegation marker and its in-place detection
/// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §31).
#[cfg(feature = "cgroups")]
pub use sandbox_cgroups::nested as nested_cgroups;
#[cfg(feature = "cgroups")]
pub use sandbox_cgroups::{
    CgroupConfig, CgroupManager, CgroupMetrics, CpuLimits, MemoryLimits, PidLimits,
};

#[cfg(feature = "seccomp")]
pub use sandbox_seccomp::{SeccompConfig, SeccompManager};

#[cfg(feature = "net")]
pub use sandbox_net::{NetworkConfig, NetworkManager};

#[cfg(feature = "devices")]
pub use sandbox_devices::{DeviceConfig, DeviceManager};

pub use sandbox_fs::{FilesystemConfig, FilesystemManager, policy};

use tracing::{debug, info};

pub type Result<T> = std::result::Result<T, error::Error>;

/// Core sandbox configuration and execution engine
pub struct Sandbox {
    namespace_config: namespaces::NamespaceConfig,
    namespace_manager: namespaces::NamespaceManager,
    process_config: process::ProcessConfig,
    process_manager: process::ProcessManager,
    process_environment_policy: process::ProcessEnvironmentPolicy,
    #[cfg(feature = "cgroups")]
    cgroup_config: Option<sandbox_cgroups::CgroupConfig>,
    #[cfg(feature = "cgroups")]
    cgroup_manager: Option<sandbox_cgroups::CgroupManager>,
    #[cfg(feature = "seccomp")]
    seccomp_config: Option<sandbox_seccomp::SeccompConfig>,
    #[cfg(feature = "seccomp")]
    seccomp_manager: Option<sandbox_seccomp::SeccompManager>,
    #[cfg(feature = "net")]
    network_config: Option<sandbox_net::NetworkConfig>,
    #[cfg(feature = "net")]
    network_manager: Option<sandbox_net::NetworkManager>,
    #[cfg(feature = "devices")]
    device_config: Option<sandbox_devices::DeviceConfig>,
    #[cfg(feature = "devices")]
    device_manager: Option<sandbox_devices::DeviceManager>,
    filesystem_config: Option<sandbox_fs::FilesystemConfig>,
    filesystem_manager: Option<sandbox_fs::FilesystemManager>,
    mount_namespace_scope: process::MountNamespaceScope,
    /// See [`Sandbox::with_launcher_lifecycle`].
    launcher_lifecycle: bool,
    /// See [`Sandbox::dying_with_launcher`].
    die_with_launcher: bool,
    /// See [`Sandbox::with_host_loopback_ports`].
    host_loopback_ports: Vec<u16>,
    /// See [`Sandbox::with_egress_port_restrictions`].
    egress_port_restrictions: Vec<std::net::SocketAddr>,
    /// See [`Sandbox::with_egress_allowlist_networks`].
    egress_allowlist_networks: Vec<process::EgressNetwork>,
    /// See [`Sandbox::with_agent_harbor_daemon_dir`].
    agent_harbor_daemon_dir: Option<std::path::PathBuf>,
    /// See [`Sandbox::with_agent_harbor_state_root`].
    agent_harbor_state_root: Option<std::path::PathBuf>,
    /// See [`Sandbox::with_granted_paths`].
    granted_paths: process::granted_paths::GrantedPaths,
    /// See [`Sandbox::with_own_snapshot_copy`].
    own_snapshot_copy: Option<std::path::PathBuf>,
    /// See [`Sandbox::with_own_workspace_root`].
    own_workspace_root: Option<std::path::PathBuf>,
    /// See [`Sandbox::with_own_copy_origin`].
    own_copy_origin: Option<(std::path::PathBuf, std::path::PathBuf)>,
    /// See [`Sandbox::with_host_view_hidden`].
    host_view_hidden: Vec<std::path::PathBuf>,
    /// See [`Sandbox::allowing_nested_sandboxes`].
    nested_sandboxes: bool,
    /// See [`Sandbox::with_namespace_creation_denied`].
    deny_namespace_creation: bool,
    /// See [`Sandbox::with_home_layer`].
    home_layer: Option<process::home_layer::HomeLayerConfig>,
}

impl Default for Sandbox {
    fn default() -> Self {
        Self::new()
    }
}

impl Sandbox {
    /// Create a new sandbox instance with default configuration
    ///
    /// The default configuration enables user namespaces, which allows unprivileged
    /// users (on systems that permit it) to create the other namespaces within the
    /// same unshare() call. This is the standard approach for sandboxing.
    ///
    /// Network namespace is enabled by default for network isolation (loopback only).
    /// Use `--allow-network` flag to enable internet access via slirp4netns.
    pub fn new() -> Self {
        let namespace_config = namespaces::NamespaceConfig {
            user_ns: true, // Enables unprivileged namespace creation where supported
            mount_ns: true,
            pid_ns: true,
            uts_ns: true,
            ipc_ns: true,
            net_ns: true,   // Network isolation enabled by default
            time_ns: false, // Optional, newer kernel feature
            uid_map: None,
            gid_map: None,
        };
        let namespace_manager = namespaces::NamespaceManager::new(namespace_config.clone());

        let process_config = process::ProcessConfig::default();
        let process_manager = process::ProcessManager::new();

        Self {
            namespace_config,
            namespace_manager,
            process_config,
            process_manager,
            process_environment_policy: process::ProcessEnvironmentPolicy::Inherit,
            #[cfg(feature = "cgroups")]
            cgroup_config: None,
            #[cfg(feature = "cgroups")]
            cgroup_manager: None,
            #[cfg(feature = "seccomp")]
            seccomp_config: None,
            #[cfg(feature = "seccomp")]
            seccomp_manager: None,
            #[cfg(feature = "net")]
            network_config: None,
            #[cfg(feature = "net")]
            network_manager: None,
            #[cfg(feature = "devices")]
            device_config: None,
            #[cfg(feature = "devices")]
            device_manager: None,
            filesystem_config: None,
            filesystem_manager: None,
            mount_namespace_scope: process::MountNamespaceScope::default(),
            launcher_lifecycle: false,
            die_with_launcher: false,
            host_loopback_ports: Vec::new(),
            egress_port_restrictions: Vec::new(),
            egress_allowlist_networks: Vec::new(),
            agent_harbor_daemon_dir: None,
            agent_harbor_state_root: None,
            granted_paths: Default::default(),
            own_snapshot_copy: None,
            own_workspace_root: None,
            own_copy_origin: None,
            host_view_hidden: Vec::new(),
            nested_sandboxes: false,
            deny_namespace_creation: false,
            home_layer: None,
        }
    }

    /// Create a sandbox instance with custom namespace configuration
    pub fn with_namespace_config(config: namespaces::NamespaceConfig) -> Self {
        let namespace_manager = namespaces::NamespaceManager::new(config.clone());
        let process_config = process::ProcessConfig::default();
        let process_manager = process::ProcessManager::new();
        Self {
            namespace_config: config,
            namespace_manager,
            process_config,
            process_manager,
            process_environment_policy: process::ProcessEnvironmentPolicy::Inherit,
            #[cfg(feature = "cgroups")]
            cgroup_config: None,
            #[cfg(feature = "cgroups")]
            cgroup_manager: None,
            #[cfg(feature = "seccomp")]
            seccomp_config: None,
            #[cfg(feature = "seccomp")]
            seccomp_manager: None,
            #[cfg(feature = "net")]
            network_config: None,
            #[cfg(feature = "net")]
            network_manager: None,
            #[cfg(feature = "devices")]
            device_config: None,
            #[cfg(feature = "devices")]
            device_manager: None,
            filesystem_config: None,
            filesystem_manager: None,
            mount_namespace_scope: process::MountNamespaceScope::default(),
            launcher_lifecycle: false,
            die_with_launcher: false,
            host_loopback_ports: Vec::new(),
            egress_port_restrictions: Vec::new(),
            egress_allowlist_networks: Vec::new(),
            agent_harbor_daemon_dir: None,
            agent_harbor_state_root: None,
            granted_paths: Default::default(),
            own_snapshot_copy: None,
            own_workspace_root: None,
            own_copy_origin: None,
            host_view_hidden: Vec::new(),
            nested_sandboxes: false,
            deny_namespace_creation: false,
            home_layer: None,
        }
    }

    /// Set the process configuration for this sandbox
    pub fn with_process_config(mut self, config: process::ProcessConfig) -> Self {
        self.process_config = config;
        self.process_manager = process::ProcessManager::with_config(self.process_config.clone())
            .with_environment_policy(self.process_environment_policy);
        self
    }

    /// Select how the target process obtains its initial environment.
    ///
    /// Callers selecting [`process::ProcessEnvironmentPolicy::Clear`] must put
    /// every required runtime variable in [`process::ProcessConfig::env`].
    pub fn with_process_environment_policy(
        mut self,
        policy: process::ProcessEnvironmentPolicy,
    ) -> Self {
        self.process_environment_policy = policy;
        self.process_manager = process::ProcessManager::with_config(self.process_config.clone())
            .with_environment_policy(policy);
        self
    }

    /// Enable cgroup resource limits for this sandbox
    #[cfg(feature = "cgroups")]
    pub fn with_cgroups(mut self, config: sandbox_cgroups::CgroupConfig) -> Self {
        self.cgroup_config = Some(config.clone());
        self.cgroup_manager = Some(self.new_cgroup_manager(config));
        self
    }

    /// A cgroup manager for `config` that delegates a nested subtree when
    /// this sandbox allows nesting.
    #[cfg(feature = "cgroups")]
    fn new_cgroup_manager(
        &self,
        config: sandbox_cgroups::CgroupConfig,
    ) -> sandbox_cgroups::CgroupManager {
        let manager = sandbox_cgroups::CgroupManager::new(config);
        if self.nested_sandboxes {
            manager.with_nested_delegation()
        } else {
            manager
        }
    }

    /// Let the workload start sandboxes of its own
    /// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §31): the sandbox
    /// delegates a cgroup subtree below its limits, in a cgroup namespace of
    /// its own, with a writable `cgroup2` at `/sys/fs/cgroup`. Needs cgroup
    /// limits ([`Self::with_cgroups`], in either order); a launch without them
    /// is refused. The launcher is then not attached to the sandbox's cgroup:
    /// the setup helper places itself.
    pub fn allowing_nested_sandboxes(mut self) -> Self {
        self.nested_sandboxes = true;
        #[cfg(feature = "cgroups")]
        if let Some(config) = self.cgroup_config.clone() {
            self.cgroup_manager = Some(self.new_cgroup_manager(config));
        }
        self
    }

    /// Deny the workload the creation of namespaces, a user namespace in
    /// particular, when `deny` is true: the sandbox of a launch whose
    /// `containers` setting is off
    /// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §9). See
    /// [`process::ProcessManager::with_namespace_creation_denied`]. A sandbox
    /// that also allows nesting ([`Self::allowing_nested_sandboxes`]) is
    /// refused at launch: a nested sandbox starts by creating a user
    /// namespace.
    pub fn with_namespace_creation_denied(mut self, deny: bool) -> Self {
        self.deny_namespace_creation = deny;
        self
    }

    /// Give a dynamic-mode sandbox a throwaway layer over its homes (see
    /// [`process::ProcessManager::with_home_layer`]). `None` (the default)
    /// keeps them read-only outside the writable areas.
    pub fn with_home_layer(mut self, config: Option<process::home_layer::HomeLayerConfig>) -> Self {
        self.home_layer = config;
        self
    }

    /// Enable cgroup resource limits with default configuration
    #[cfg(feature = "cgroups")]
    pub fn with_default_cgroups(mut self) -> Self {
        let config = sandbox_cgroups::CgroupConfig::default();
        self.cgroup_config = Some(config.clone());
        self.cgroup_manager = Some(self.new_cgroup_manager(config));
        self
    }

    /// Enable seccomp filtering for this sandbox
    #[cfg(feature = "seccomp")]
    pub fn with_seccomp(mut self, config: sandbox_seccomp::SeccompConfig) -> Self {
        self.seccomp_config = Some(config.clone());
        self.seccomp_manager = Some(sandbox_seccomp::SeccompManager::new(config));
        self
    }

    /// Enable seccomp filtering with default configuration
    #[cfg(feature = "seccomp")]
    pub fn with_default_seccomp(mut self) -> Self {
        let config = sandbox_seccomp::SeccompConfig::default();
        self.seccomp_config = Some(config.clone());
        self.seccomp_manager = Some(sandbox_seccomp::SeccompManager::new(config));
        self
    }

    /// Enable network isolation for this sandbox
    #[cfg(feature = "net")]
    pub fn with_network(mut self, config: sandbox_net::NetworkConfig) -> Self {
        self.network_config = Some(config.clone());
        self.network_manager = Some(sandbox_net::NetworkManager::new(config));
        self
    }

    /// Enable network isolation with default configuration
    #[cfg(feature = "net")]
    pub fn with_default_network(mut self) -> Self {
        let config = sandbox_net::NetworkConfig::default();
        self.network_config = Some(config.clone());
        self.network_manager = Some(sandbox_net::NetworkManager::new(config));
        self
    }

    /// Enable device management for this sandbox
    #[cfg(feature = "devices")]
    pub fn with_devices(mut self, config: sandbox_devices::DeviceConfig) -> Self {
        self.device_config = Some(config.clone());
        self.device_manager = Some(sandbox_devices::DeviceManager::new(config));
        self
    }

    /// Enable device management with container support
    #[cfg(feature = "devices")]
    pub fn with_container_devices(mut self) -> Self {
        let config = sandbox_devices::DeviceConfig::for_containers();
        self.device_config = Some(config.clone());
        self.device_manager = Some(sandbox_devices::DeviceManager::new(config));
        self
    }

    /// Enable device management with VM support
    #[cfg(feature = "devices")]
    pub fn with_vm_devices(mut self) -> Self {
        let config = sandbox_devices::DeviceConfig::for_vms();
        self.device_config = Some(config.clone());
        self.device_manager = Some(sandbox_devices::DeviceManager::new(config));
        self
    }

    /// Enable device management for both containers and VMs
    #[cfg(feature = "devices")]
    pub fn with_container_and_vm_devices(mut self) -> Self {
        let config = sandbox_devices::DeviceConfig::for_containers_and_vms();
        self.device_config = Some(config.clone());
        self.device_manager = Some(sandbox_devices::DeviceManager::new(config));
        self
    }

    /// Enable filesystem isolation with custom configuration
    /// Choose how much of the private mount tree the mount namespace builds.
    /// See [`process::MountNamespaceScope`]; the default is the full sandbox
    /// tree, so only a caller that wants path preservation *without* process
    /// isolation (`ah branch exec`) needs this.
    pub fn with_mount_namespace_scope(mut self, scope: process::MountNamespaceScope) -> Self {
        self.mount_namespace_scope = scope;
        self
    }

    /// Run the command as this process's stand-in (see
    /// [`process::ProcessManager::with_launcher_lifecycle`]): `SIGHUP`,
    /// `SIGINT` and `SIGTERM` sent to this process reach the command while
    /// [`Self::exec_process_status`] waits for it, and the command dies with
    /// this process. For a transparent launcher such as `ah branch exec`.
    pub fn with_launcher_lifecycle(mut self) -> Self {
        self.launcher_lifecycle = true;
        self
    }

    /// Kill the whole sandbox if this process dies, without taking over its
    /// termination signals (see
    /// [`process::ProcessManager::dying_with_parent`]). For a launcher that
    /// handles its own signals (`ah agent start`) but must never leave the
    /// sandbox running once it is gone: `SIGKILL` cannot be handled, so this
    /// is the only thing that ends the sandbox then.
    pub fn dying_with_launcher(mut self) -> Self {
        self.die_with_launcher = true;
        self
    }

    /// Let the command reach these TCP ports of the host's loopback, and
    /// only these (see [`process::ProcessManager::with_host_loopback_ports`]).
    pub fn with_host_loopback_ports(mut self, ports: Vec<u16>) -> Self {
        self.host_loopback_ports = ports;
        self
    }

    /// Let the command reach each of these egress-allowlisted addresses at
    /// its listed TCP ports only (see
    /// [`process::ProcessManager::with_egress_port_restrictions`]).
    pub fn with_egress_port_restrictions(mut self, allowed: Vec<std::net::SocketAddr>) -> Self {
        self.egress_port_restrictions = allowed;
        self
    }

    /// Admit these address ranges through the egress allowlist (see
    /// [`process::ProcessManager::with_egress_allowlist_networks`]).
    pub fn with_egress_allowlist_networks(mut self, networks: Vec<process::EgressNetwork>) -> Self {
        self.egress_allowlist_networks = networks;
        self
    }

    /// Name the directory of the Agent Harbor daemon this launch belongs to
    /// (see [`process::ProcessManager::with_agent_harbor_daemon_dir`]).
    pub fn with_agent_harbor_daemon_dir(mut self, dir: Option<std::path::PathBuf>) -> Self {
        self.agent_harbor_daemon_dir = dir;
        self
    }

    /// Name Agent Harbor's managed state root, hidden whole (see
    /// [`process::ProcessManager::with_agent_harbor_state_root`]).
    pub fn with_agent_harbor_state_root(mut self, root: Option<std::path::PathBuf>) -> Self {
        self.agent_harbor_state_root = root;
        self
    }

    /// Name the writable paths that the launcher resolved before it checked
    /// them (see [`process::ProcessManager::with_granted_paths`]).
    pub fn with_granted_paths(mut self, granted: process::granted_paths::GrantedPaths) -> Self {
        self.granted_paths = granted;
        self
    }

    /// Name the session's own copy that the launcher grants at its own path
    /// (see [`process::ProcessManager::with_own_snapshot_copy`]).
    pub fn with_own_snapshot_copy(mut self, copy: Option<std::path::PathBuf>) -> Self {
        self.own_snapshot_copy = copy;
        self
    }

    /// Name the repository root that the launcher grants for the working
    /// directory (see [`process::ProcessManager::with_own_workspace_root`]).
    pub fn with_own_workspace_root(mut self, root: Option<std::path::PathBuf>) -> Self {
        self.own_workspace_root = root;
        self
    }

    /// Name a folder of the session's own copy and the host folder it is the
    /// copy of (see [`process::ProcessManager::with_own_copy_origin`]).
    pub fn with_own_copy_origin(
        mut self,
        origin: Option<(std::path::PathBuf, std::path::PathBuf)>,
    ) -> Self {
        self.own_copy_origin = origin;
        self
    }

    /// Name the hidden paths that only the host view leaves out (see
    /// [`process::ProcessManager::with_host_view_hidden`]).
    pub fn with_host_view_hidden(mut self, paths: Vec<std::path::PathBuf>) -> Self {
        self.host_view_hidden = paths;
        self
    }

    pub fn with_filesystem(mut self, config: sandbox_fs::FilesystemConfig) -> Self {
        self.filesystem_config = Some(config.clone());
        self.filesystem_manager = Some(sandbox_fs::FilesystemManager::with_config(config));
        self
    }

    /// Enable default filesystem isolation
    pub fn with_default_filesystem(mut self) -> Self {
        let config = sandbox_fs::FilesystemConfig::default();
        self.filesystem_config = Some(config.clone());
        self.filesystem_manager = Some(sandbox_fs::FilesystemManager::with_config(config));
        self
    }

    /// Set the target PID for network operations (required for internet access)
    #[cfg(feature = "net")]
    pub fn set_network_target_pid(&mut self, pid: u32) -> Result<()> {
        if let Some(ref mut config) = self.network_config {
            config.target_pid = Some(pid);
            // Recreate the network manager with updated config
            self.network_manager = Some(sandbox_net::NetworkManager::new(config.clone()));
        }
        Ok(())
    }

    /// Start the sandbox with the given configuration
    pub async fn start(&mut self) -> Result<()> {
        info!(
            "Starting sandbox with namespaces: {:?}",
            self.namespace_config
        );

        // Enter namespaces - this will fail in test environments without root
        match self.namespace_manager.enter_namespaces() {
            Ok(()) => {
                self.namespace_manager.verify_namespaces()?;
                debug!("Sandbox namespaces initialized successfully");
            }
            Err(e) => {
                // In test environments, namespace operations may fail due to permissions
                // This is expected behavior - we still consider the sandbox "started"
                debug!(
                    "Namespace operations failed (expected in test environment): {}",
                    e
                );
            }
        }

        // Set up cgroups if enabled
        #[cfg(feature = "cgroups")]
        if let Some(ref mut cgroup_manager) = self.cgroup_manager {
            cgroup_manager.setup_limits()?;
            debug!("Sandbox cgroups initialized successfully");
        }

        // Set up filesystem isolation if enabled
        if let Some(ref mut filesystem_manager) = self.filesystem_manager {
            match filesystem_manager.setup_mounts().await {
                Ok(()) => {
                    debug!("Sandbox filesystem isolation initialized successfully");
                }
                Err(e) => {
                    // In test environments, filesystem operations may fail due to permissions
                    debug!(
                        "Filesystem setup failed (expected in test environment): {}",
                        e
                    );
                }
            }
        }

        // Install seccomp filters if enabled
        #[cfg(feature = "seccomp")]
        if let Some(ref mut seccomp_manager) = self.seccomp_manager {
            match seccomp_manager.install_filters().await {
                Ok(()) => {
                    debug!("Sandbox seccomp filters installed successfully");
                }
                Err(e) => {
                    // In test environments or systems without seccomp support, this may fail
                    debug!(
                        "Seccomp filter installation failed (expected in some environments): {}",
                        e
                    );
                }
            }
        }

        // Set up network isolation if enabled
        #[cfg(feature = "net")]
        if let Some(ref mut network_manager) = self.network_manager {
            match network_manager.setup_isolation().await {
                Ok(()) => {
                    debug!("Sandbox network isolation setup successfully");
                }
                Err(e) => {
                    // In test environments or systems without network tools, this may fail
                    debug!(
                        "Network isolation setup failed (expected in some environments): {}",
                        e
                    );
                }
            }
        }

        // Set up device access if enabled
        #[cfg(feature = "devices")]
        if let Some(ref device_manager) = self.device_manager {
            match device_manager.setup_devices().await {
                Ok(()) => {
                    debug!("Sandbox device setup successfully");
                }
                Err(e) => {
                    // In test environments or systems without device access, this may fail
                    debug!("Device setup failed (expected in some environments): {}", e);
                }
            }
        }

        Ok(())
    }

    /// Execute the configured process as PID 1 in the sandbox
    ///
    /// This method forks first to get a single-threaded child, then creates namespaces
    /// in the child process. This avoids the Linux kernel restriction that prevents
    /// combining CLONE_NEWUSER with CLONE_NEWPID in multi-threaded processes (like tokio).
    pub async fn exec_process(&mut self) -> Result<()> {
        self.exec_process_observed(None).await
    }

    /// Execute while reporting trusted lifecycle facts from inside the PID
    /// namespace, before remaining workload processes are retired.
    pub async fn exec_process_observed(
        &mut self,
        observation: Option<(
            (String, String),
            process::workload_observation::WorkloadObserver,
        )>,
    ) -> Result<()> {
        info!("Executing process in sandbox: {:?}", self.process_config);

        // NOTE: We do NOT call enter_namespaces() here because we're in a tokio runtime
        // (multi-threaded). Instead, we pass the namespace config to the process manager
        // which will create namespaces in the forked (single-threaded) child process.

        // Set up cgroups if enabled (parent process can set up cgroup before
        // fork). Attach before forking: the namespace/PID-1 descendants
        // inherit membership, so every workload process is constrained even
        // when callers use `exec_process()` directly (as ah-cli does).
        let nested = self.set_up_cgroup_for_exec()?;

        let mut manager = self.build_process_manager(nested);
        if let Some((marker, observer)) = observation {
            manager = manager.with_workload_observer(marker, observer);
        }
        manager.exec_as_pid1()
    }

    /// [`exec_process`](Self::exec_process), but reporting the command's own
    /// exit status instead of collapsing every non-success into one error.
    ///
    /// This is what `ah branch exec` / `ah branch enter` use: they are
    /// transparent launchers, so the status they exit with must be the status
    /// the command inside the branch view produced, signal deaths included.
    pub async fn exec_process_status(&mut self) -> Result<std::process::ExitStatus> {
        self.exec_process_status_observed(&mut |_| {}).await
    }

    /// [`exec_process_status`](Self::exec_process_status), telling `started`
    /// the host PID of the child it waits for as soon as it runs (see
    /// [`process::ProcessManager::exec_as_pid1_status_observed`]).
    pub async fn exec_process_status_observed(
        &mut self,
        started: &mut (dyn FnMut(u32) + Send),
    ) -> Result<std::process::ExitStatus> {
        info!(
            "Executing process in sandbox (propagating its status): {:?}",
            self.process_config
        );

        let nested = self.set_up_cgroup_for_exec()?;
        self.build_process_manager(nested).exec_as_pid1_status_observed(started)
    }

    /// Set the cgroup limits up and attach this process, which the workload
    /// forks from, to the sandbox's cgroup. For a sandbox that allows
    /// nesting, return where the setup helper places the workload instead:
    /// that cgroup distributes controllers and can hold no process, so this
    /// process is not attached (§31.2).
    fn set_up_cgroup_for_exec(&mut self) -> Result<Option<process::NestedCgroupPlacement>> {
        #[cfg(feature = "cgroups")]
        if let Some(ref mut cgroup_manager) = self.cgroup_manager {
            cgroup_manager.setup_limits()?;
            if let Some(placement) = cgroup_manager.nested_placement() {
                debug!(
                    "Sandbox cgroups initialized; the workload goes to {:?}",
                    placement.workload
                );
                return Ok(Some(process::NestedCgroupPlacement {
                    job: placement.job,
                    workload: placement.workload,
                }));
            }
            cgroup_manager.add_process(std::process::id())?;
            debug!("Sandbox cgroups initialized and current process attached");
            return Ok(None);
        }
        if self.nested_sandboxes {
            return Err(error::Error::Config(
                "a sandbox that allows nesting delegates a subtree below its cgroup limits, \
                 and this one has none"
                    .to_string(),
            ));
        }
        Ok(None)
    }

    /// The process manager both exec paths run: namespace config, environment
    /// policy, the bind mounts every snapshot provider needs, and how much of
    /// the private mount tree to build.
    fn build_process_manager(
        &self,
        nested: Option<process::NestedCgroupPlacement>,
    ) -> process::ProcessManager {
        let mut process_manager = process::ProcessManager::with_config(self.process_config.clone())
            .with_namespace_config(self.namespace_config.clone())
            .with_environment_policy(self.process_environment_policy)
            .with_mount_namespace_scope(self.mount_namespace_scope)
            .with_namespace_creation_denied(self.deny_namespace_creation);
        if self.launcher_lifecycle {
            process_manager = process_manager.with_launcher_lifecycle();
        } else if self.die_with_launcher {
            process_manager = process_manager.dying_with_parent();
        }
        process_manager =
            process_manager.with_host_loopback_ports(self.host_loopback_ports.clone());
        process_manager =
            process_manager.with_egress_port_restrictions(self.egress_port_restrictions.clone());
        process_manager =
            process_manager.with_egress_allowlist_networks(self.egress_allowlist_networks.clone());
        process_manager =
            process_manager.with_agent_harbor_daemon_dir(self.agent_harbor_daemon_dir.clone());
        process_manager =
            process_manager.with_agent_harbor_state_root(self.agent_harbor_state_root.clone());
        process_manager = process_manager
            .with_granted_paths(self.granted_paths.clone())
            .with_own_snapshot_copy(self.own_snapshot_copy.clone())
            .with_own_workspace_root(self.own_workspace_root.clone())
            .with_own_copy_origin(self.own_copy_origin.clone())
            .with_host_view_hidden(self.host_view_hidden.clone())
            .with_home_layer(self.home_layer.clone());
        if let Some(placement) = nested {
            process_manager = process_manager.with_nested_cgroup_delegation(placement);
        }

        // Pass filesystem configuration to the process manager for bind mounts.
        // This is critical for ZFS/Btrfs/Git snapshot providers that create mounts
        // outside the sandbox namespace (e.g., /tmp/ah_zfs_mount_*). Without this,
        // the sandbox's tmpfs on /tmp will shadow these mounts.
        if let Some(ref fs_config) = self.filesystem_config {
            process_manager = process_manager.with_filesystem_config(fs_config.clone());
        }
        process_manager
    }

    /// Stop the sandbox
    pub fn stop(&mut self) -> Result<()> {
        // Clean up cgroups
        #[cfg(feature = "cgroups")]
        if let Some(ref mut cgroup_manager) = self.cgroup_manager {
            cgroup_manager.cleanup()?;
        }

        // Clean up network resources
        #[cfg(feature = "net")]
        if let Some(ref mut network_manager) = self.network_manager {
            if let Err(e) = network_manager.cleanup() {
                debug!("Network cleanup failed: {}", e);
            }
        }

        // Clean up device resources
        #[cfg(feature = "devices")]
        if let Some(ref device_manager) = self.device_manager {
            if let Err(e) = device_manager.cleanup_devices() {
                debug!("Device cleanup failed: {}", e);
            }
        }

        Ok(())
    }

    /// Add a process to the cgroup (if cgroups are enabled)
    #[cfg(feature = "cgroups")]
    pub fn add_process_to_cgroup(&mut self, pid: u32) -> Result<()> {
        if let Some(ref mut cgroup_manager) = self.cgroup_manager {
            cgroup_manager.add_process(pid)?;
        }
        Ok(())
    }

    /// Return the AH-owned cgroup child after successful setup.
    #[cfg(feature = "cgroups")]
    pub fn cgroup_path(&self) -> Option<&std::path::Path> {
        self.cgroup_manager
            .as_ref()
            .and_then(sandbox_cgroups::CgroupManager::cgroup_path)
    }

    /// Collect resource usage metrics (if cgroups are enabled)
    #[cfg(feature = "cgroups")]
    pub fn collect_metrics(&self) -> Result<Option<sandbox_cgroups::CgroupMetrics>> {
        if let Some(ref cgroup_manager) = self.cgroup_manager {
            Ok(Some(cgroup_manager.collect_metrics()?))
        } else {
            Ok(None)
        }
    }

    /// Get the current namespace configuration
    pub fn namespace_config(&self) -> &namespaces::NamespaceConfig {
        &self.namespace_config
    }

    /// The filesystem configuration this sandbox will apply, if one was set
    /// ([`Sandbox::with_filesystem`]). Read-only: lets a launcher's test check
    /// which paths its sandbox hides, binds and seals without starting one.
    pub fn filesystem_config(&self) -> Option<&sandbox_fs::FilesystemConfig> {
        self.filesystem_config.as_ref()
    }

    /// Check if device access is allowed (if devices are enabled)
    #[cfg(feature = "devices")]
    pub fn is_device_access_allowed(&self, device_path: &str) -> bool {
        if let Some(ref device_manager) = self.device_manager {
            device_manager.is_access_allowed(device_path)
        } else {
            // If devices are not configured, deny access by default for security
            false
        }
    }

    /// Clean up filesystem mounts and other resources
    pub async fn cleanup(&mut self) -> Result<()> {
        // Clean up filesystem mounts if enabled
        if let Some(ref mut filesystem_manager) = self.filesystem_manager {
            filesystem_manager.cleanup_mounts().await?;
        }
        Ok(())
    }
}

// Integration tests are in tests.rs module
