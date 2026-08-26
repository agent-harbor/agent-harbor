// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Container-based simulation harness (incus/docker) placeholder.
//!
//! This crate will extend the local-process harness to manage containerized
//! followers and access-point instances, including network bridge setup and
//! host-key persistence. It is intended to consume the shared
//! `ah-container-runtime` crate so production sandbox/devcontainer code and
//! test harnesses share the same runtime abstractions. The current
//! implementation is a scaffold so the workspace builds while container
//! features are implemented.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use ah_access_pointd::FleetInventory;
use ah_container_runtime::{
    ContainerHandle, ImageSpec, MountSpec, NetworkSpec, Runtime, RuntimeKind,
    cleanup::{
        cleanup_all_harbor_resources, cleanup_network, cleanup_stale_containers,
        cleanup_stopped_containers, list_containers, list_networks,
    },
    path_mapping::{ContainerOs, PathMappingConfig, nix_store_passthrough},
};
use ah_domain_types::{OperatingSystem, RunEverywhereOutcome, RunEverywhereRequest, Tag};
use ah_followerd::EnrollmentRecord;
use anyhow::{Context, Result, anyhow};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tracing::{debug, info, warn};

/// Re-export path mapping types for convenience.
pub use ah_container_runtime::path_mapping::{
    ContainerOs as HarnessContainerOs, MultiOsPathMapping,
    PathMappingConfig as HarnessPathMappingConfig, PathMappingEntry, PathMountMode,
    default_workspace_path,
};

/// Re-export cleanup types for convenience.
pub use ah_container_runtime::cleanup::{CleanupResult, ContainerListEntry, NetworkCleanupResult};

/// Configuration options for cleanup behavior.
///
/// This struct controls when and how cleanup is performed by the container harness.
/// It can be used to clean up stale resources before tests start, preserve containers
/// for debugging, or perform automatic cleanup when the harness is dropped.
#[derive(Debug, Clone)]
pub struct CleanupConfig {
    /// If true, clean up stale resources before starting the harness.
    /// This helps prevent resource accumulation from previous runs.
    pub cleanup_before: bool,
    /// If true, do not clean up resources when the harness is dropped.
    /// This is useful for debugging failed tests.
    pub no_cleanup_after: bool,
    /// If true, force cleanup even if containers are running.
    /// Use with caution as this will interrupt running processes.
    pub force_cleanup: bool,
    /// Maximum age for stale container cleanup during pre-run cleanup.
    /// Containers older than this will be removed.
    pub stale_max_age: Duration,
    /// Container name prefix to use for cleanup operations.
    /// Defaults to "ah-" which matches the harness naming convention.
    pub container_prefix: String,
    /// Network name prefix for cleanup operations.
    /// Defaults to "harbor" which matches the harness naming convention.
    pub network_prefix: String,
}

impl Default for CleanupConfig {
    fn default() -> Self {
        Self {
            cleanup_before: false,
            no_cleanup_after: false,
            force_cleanup: false,
            stale_max_age: Duration::from_secs(3600), // 1 hour default
            container_prefix: "ah-".to_string(),
            network_prefix: "harbor".to_string(),
        }
    }
}

impl CleanupConfig {
    /// Create a new cleanup configuration with default settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Enable cleanup before starting the harness.
    pub fn with_cleanup_before(mut self) -> Self {
        self.cleanup_before = true;
        self
    }

    /// Disable cleanup after the harness is dropped.
    pub fn with_no_cleanup_after(mut self) -> Self {
        self.no_cleanup_after = true;
        self
    }

    /// Enable force cleanup (removes running containers).
    pub fn with_force_cleanup(mut self) -> Self {
        self.force_cleanup = true;
        self
    }

    /// Set the maximum age for stale container cleanup.
    pub fn with_stale_max_age(mut self, max_age: Duration) -> Self {
        self.stale_max_age = max_age;
        self
    }

    /// Set the container name prefix for cleanup operations.
    pub fn with_container_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.container_prefix = prefix.into();
        self
    }

    /// Set the network name prefix for cleanup operations.
    pub fn with_network_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.network_prefix = prefix.into();
        self
    }

    /// Create a config suitable for CI environments.
    /// Enables cleanup before and force cleanup to ensure clean state.
    pub fn for_ci() -> Self {
        Self {
            cleanup_before: true,
            no_cleanup_after: false,
            force_cleanup: true,
            stale_max_age: Duration::from_secs(1800), // 30 minutes
            ..Self::default()
        }
    }

    /// Create a config suitable for debugging.
    /// Disables cleanup after to allow inspection of containers.
    pub fn for_debugging() -> Self {
        Self {
            cleanup_before: false,
            no_cleanup_after: true,
            force_cleanup: false,
            ..Self::default()
        }
    }
}

/// Options for creating a multi-OS container harness.
///
/// This struct bundles all the configuration options needed to create a container
/// harness with multi-OS path mapping support. Using an options struct avoids the
/// issue of too many function arguments.
#[derive(Debug)]
pub struct MultiOsHarnessOptions {
    /// Fleet name for the test scenario.
    pub fleet: String,
    /// Container runtime kind (Docker, Podman, Incus).
    pub runtime: RuntimeKind,
    /// Image specification for follower containers.
    pub follower_image: ImageSpec,
    /// Image specification for the access point container.
    pub access_point_image: ImageSpec,
    /// Network configuration for the container bridge.
    pub network: NetworkSpec,
    /// Multi-OS path mapping configuration.
    pub multi_os_mapping: MultiOsPathMapping,
    /// Default OS for the container environment.
    pub default_os: ContainerOs,
    /// Specifications for each follower to create.
    pub follower_specs: Vec<FollowerSpec>,
}

impl MultiOsHarnessOptions {
    /// Create a new options builder.
    pub fn builder() -> MultiOsHarnessOptionsBuilder {
        MultiOsHarnessOptionsBuilder::default()
    }
}

/// Builder for [`MultiOsHarnessOptions`].
#[derive(Debug, Default)]
pub struct MultiOsHarnessOptionsBuilder {
    fleet: Option<String>,
    runtime: Option<RuntimeKind>,
    follower_image: Option<ImageSpec>,
    access_point_image: Option<ImageSpec>,
    network: Option<NetworkSpec>,
    multi_os_mapping: Option<MultiOsPathMapping>,
    default_os: ContainerOs,
    follower_specs: Vec<FollowerSpec>,
}

impl MultiOsHarnessOptionsBuilder {
    /// Set the fleet name.
    pub fn fleet(mut self, fleet: impl Into<String>) -> Self {
        self.fleet = Some(fleet.into());
        self
    }

    /// Set the runtime kind.
    pub fn runtime(mut self, runtime: RuntimeKind) -> Self {
        self.runtime = Some(runtime);
        self
    }

    /// Set the follower image.
    pub fn follower_image(mut self, image: ImageSpec) -> Self {
        self.follower_image = Some(image);
        self
    }

    /// Set the access point image.
    pub fn access_point_image(mut self, image: ImageSpec) -> Self {
        self.access_point_image = Some(image);
        self
    }

    /// Set the network configuration.
    pub fn network(mut self, network: NetworkSpec) -> Self {
        self.network = Some(network);
        self
    }

    /// Set the multi-OS path mapping.
    pub fn multi_os_mapping(mut self, mapping: MultiOsPathMapping) -> Self {
        self.multi_os_mapping = Some(mapping);
        self
    }

    /// Set the default OS for containers.
    pub fn default_os(mut self, os: ContainerOs) -> Self {
        self.default_os = os;
        self
    }

    /// Set the follower specifications.
    pub fn follower_specs(mut self, specs: Vec<FollowerSpec>) -> Self {
        self.follower_specs = specs;
        self
    }

    /// Build the options.
    ///
    /// # Panics
    ///
    /// Panics if required fields are not set.
    pub fn build(self) -> MultiOsHarnessOptions {
        MultiOsHarnessOptions {
            fleet: self.fleet.expect("fleet is required"),
            runtime: self.runtime.expect("runtime is required"),
            follower_image: self.follower_image.expect("follower_image is required"),
            access_point_image: self.access_point_image.expect("access_point_image is required"),
            network: self.network.expect("network is required"),
            multi_os_mapping: self.multi_os_mapping.expect("multi_os_mapping is required"),
            default_os: self.default_os,
            follower_specs: self.follower_specs,
        }
    }
}

/// Basic harness descriptor for containerized runs.
///
/// The harness manages container lifecycle and provides cleanup utilities
/// to prevent resource accumulation across test runs. It can optionally
/// perform automatic cleanup when dropped.
#[derive(Debug)]
pub struct ContainerHarness {
    /// Fleet name under test.
    pub fleet: String,
    runtime: Runtime,
    follower_image: ImageSpec,
    access_point_image: ImageSpec,
    network: NetworkSpec,
    workdir: TempDir,
    mounts: Vec<MountSpec>,
    bin_mount_path: PathBuf,
    /// Cleanup configuration.
    cleanup_config: CleanupConfig,
    /// Tracking of created container handles for cleanup.
    /// Uses Arc<Mutex> to allow the Drop impl to access it.
    created_containers: Arc<Mutex<Vec<String>>>,
    /// Whether the network was created by this harness instance.
    network_created: bool,
}

/// Simple descriptor for a follower in the container harness.
#[derive(Debug, Clone)]
pub struct FollowerSpec {
    /// Follower name.
    pub name: String,
    /// Operating system.
    pub os: OperatingSystem,
    /// Tags applied.
    pub tags: Vec<Tag>,
}

impl FollowerSpec {
    /// Linux follower helper.
    pub fn linux(name: impl Into<String>, tags: Vec<Tag>) -> Self {
        Self {
            name: name.into(),
            os: OperatingSystem::Linux,
            tags,
        }
    }
}

/// Selector inputs for exec runs.
#[derive(Debug, Default, Clone)]
pub struct ExecSelector {
    /// Hosts to target.
    pub hosts: Vec<String>,
    /// Tags to target.
    pub tags: Vec<Tag>,
    /// Whether to select all.
    pub all: bool,
    /// If true, use real command execution instead of mock.
    pub real_exec: bool,
}

impl ExecSelector {
    /// Convenience: select all hosts with mock execution.
    pub fn all() -> Self {
        Self {
            hosts: Vec::new(),
            tags: Vec::new(),
            all: true,
            real_exec: false,
        }
    }

    /// Convenience: select all hosts with real execution.
    pub fn all_real() -> Self {
        Self {
            hosts: Vec::new(),
            tags: Vec::new(),
            all: true,
            real_exec: true,
        }
    }

    /// Enable real execution for this selector.
    pub fn with_real_exec(mut self) -> Self {
        self.real_exec = true;
        self
    }
}

impl ContainerHarness {
    /// Create a new container harness scaffold using the desired runtime kind.
    pub fn new(
        fleet: impl Into<String>,
        runtime: RuntimeKind,
        follower_image: ImageSpec,
        access_point_image: ImageSpec,
        network: NetworkSpec,
        mounts: Vec<MountSpec>,
        follower_specs: &[FollowerSpec],
    ) -> Result<Self> {
        Self::with_cleanup_config(
            fleet,
            runtime,
            follower_image,
            access_point_image,
            network,
            mounts,
            follower_specs,
            CleanupConfig::default(),
        )
    }

    /// Create a new container harness with custom cleanup configuration.
    ///
    /// This constructor allows specifying cleanup behavior such as:
    /// - Cleaning up stale resources before starting
    /// - Preserving containers after the harness is dropped
    /// - Force cleaning running containers
    ///
    /// # Example
    ///
    /// ```ignore
    /// use ah_harness_containers::{ContainerHarness, CleanupConfig};
    ///
    /// // For CI: clean before and force cleanup
    /// let harness = ContainerHarness::with_cleanup_config(
    ///     "test-fleet",
    ///     RuntimeKind::Docker,
    ///     image.clone(),
    ///     image,
    ///     network,
    ///     vec![],
    ///     &followers,
    ///     CleanupConfig::for_ci(),
    /// )?;
    ///
    /// // For debugging: preserve containers after test
    /// let harness = ContainerHarness::with_cleanup_config(
    ///     "test-fleet",
    ///     RuntimeKind::Docker,
    ///     image.clone(),
    ///     image,
    ///     network,
    ///     vec![],
    ///     &followers,
    ///     CleanupConfig::for_debugging(),
    /// )?;
    /// ```
    #[allow(clippy::too_many_arguments)]
    pub fn with_cleanup_config(
        fleet: impl Into<String>,
        runtime: RuntimeKind,
        follower_image: ImageSpec,
        access_point_image: ImageSpec,
        network: NetworkSpec,
        mut mounts: Vec<MountSpec>,
        follower_specs: &[FollowerSpec],
        cleanup_config: CleanupConfig,
    ) -> Result<Self> {
        let fleet: String = fleet.into();
        let runtime_instance = Runtime::new(runtime);

        // Perform pre-run cleanup if configured
        if cleanup_config.cleanup_before {
            info!("Performing pre-run cleanup of stale resources...");
            match perform_pre_cleanup(&runtime_instance, &cleanup_config) {
                Ok((containers, networks)) => {
                    info!(
                        "Pre-run cleanup: removed {} containers, {} networks",
                        containers.removed.len(),
                        networks.removed.len()
                    );
                }
                Err(e) => {
                    warn!("Pre-run cleanup failed (continuing anyway): {}", e);
                }
            }
        }

        let workdir = tempfile::tempdir().context("create container harness tempdir")?;
        write_config(workdir.path(), &fleet, follower_specs)?;

        let artifacts_dir = workdir.path().join("artifacts");
        fs::create_dir_all(&artifacts_dir)?;
        copy_driver_binary("ah-access-pointd", &artifacts_dir)?;
        copy_driver_binary("ah-followerd", &artifacts_dir)?;
        copy_driver_binary("ah-fleetctl", &artifacts_dir)?;

        let artifacts_dir = artifacts_dir.canonicalize().context("canonicalize artifacts dir")?;
        let bin_mount_path = PathBuf::from("/artifacts");

        mounts.push(MountSpec::read_only(artifacts_dir, &bin_mount_path));
        if Path::new("/nix/store").exists() {
            mounts.push(MountSpec::read_only(
                PathBuf::from("/nix/store"),
                "/nix/store",
            ));
        }
        mounts.push(MountSpec::read_write(workdir.path(), "/repo"));

        Ok(Self {
            fleet,
            runtime: runtime_instance,
            follower_image,
            access_point_image,
            network,
            workdir,
            mounts,
            bin_mount_path,
            cleanup_config,
            created_containers: Arc::new(Mutex::new(Vec::new())),
            network_created: false,
        })
    }

    /// Create a new container harness with path mapping configuration.
    ///
    /// This constructor uses [`PathMappingConfig`] to determine the container paths
    /// for workspace mounts, aligning with the sync/sandbox profile conventions.
    ///
    /// # Arguments
    ///
    /// * `fleet` - Fleet name for the test scenario
    /// * `runtime` - Container runtime kind (Docker, Podman, Incus)
    /// * `follower_image` - Image specification for follower containers
    /// * `access_point_image` - Image specification for the access point container
    /// * `network` - Network configuration for the container bridge
    /// * `path_mapping` - Path mapping configuration for workspace mounts
    /// * `follower_specs` - Specifications for each follower to create
    ///
    /// # Example
    ///
    /// ```ignore
    /// use ah_harness_containers::{ContainerHarness, FollowerSpec, HarnessPathMappingConfig, HarnessContainerOs};
    /// use ah_container_runtime::{ImageSpec, NetworkSpec, RuntimeKind};
    ///
    /// let path_config = HarnessPathMappingConfig::simple(
    ///     "my-project",
    ///     "/home/user/project",
    ///     HarnessContainerOs::Linux,
    /// );
    ///
    /// let harness = ContainerHarness::with_path_mapping(
    ///     "test-fleet",
    ///     RuntimeKind::Docker,
    ///     image.clone(),
    ///     image,
    ///     network,
    ///     path_config,
    ///     &followers,
    /// )?;
    /// ```
    pub fn with_path_mapping(
        fleet: impl Into<String>,
        runtime: RuntimeKind,
        follower_image: ImageSpec,
        access_point_image: ImageSpec,
        network: NetworkSpec,
        path_mapping: PathMappingConfig,
        follower_specs: &[FollowerSpec],
    ) -> Result<Self> {
        // Convert path mapping config to mount specs
        let mut mounts = path_mapping.to_mount_specs();

        // Add Nix store passthrough if available
        if Path::new("/nix/store").exists() {
            let nix_entry = nix_store_passthrough();
            mounts.push(nix_entry.to_mount_spec());
        }

        // Use the standard constructor with the generated mounts
        Self::new(
            fleet,
            runtime,
            follower_image,
            access_point_image,
            network,
            mounts,
            follower_specs,
        )
    }

    /// Create a container harness for multi-OS fleet testing.
    ///
    /// This constructor uses [`MultiOsPathMapping`] to configure different
    /// workspace paths for different container operating systems. This is
    /// useful when running fleet tests that include containers with different
    /// OS environments.
    ///
    /// # Arguments
    ///
    /// * `opts` - Multi-OS harness options containing all configuration
    #[allow(clippy::too_many_arguments)]
    pub fn with_multi_os_mapping(opts: MultiOsHarnessOptions) -> Result<Self> {
        // Convert to single-OS config for the default OS
        let path_config = opts.multi_os_mapping.to_config_for(opts.default_os);

        Self::with_path_mapping(
            opts.fleet,
            opts.runtime,
            opts.follower_image,
            opts.access_point_image,
            opts.network,
            path_config,
            &opts.follower_specs,
        )
    }

    /// Build/ensure images, network, and return container handles (not started yet for now).
    ///
    /// This method tracks all created containers for cleanup purposes. When the harness
    /// is dropped (and `no_cleanup_after` is false), all tracked containers will be
    /// automatically removed.
    pub fn launch(
        &mut self,
        follower_specs: &[FollowerSpec],
    ) -> Result<(ContainerHandle, Vec<ContainerHandle>)> {
        // Write config including followers before starting containers.
        write_config(self.workdir.path(), &self.fleet, follower_specs)?;
        // Prepare images and network.
        self.runtime.ensure_image(&self.access_point_image)?;
        self.runtime.ensure_image(&self.follower_image)?;
        self.runtime.ensure_network(&self.network)?;
        self.network_created = true;

        // Start access-point container.
        let ap = self.runtime.start_container(
            &self.access_point_image,
            &self.mounts,
            &Default::default(),
            &Default::default(),
            &self.network,
            None,
        )?;

        // Track the created container for cleanup
        self.track_container(&ap);

        // Start two follower containers by default to mirror local harness coverage.
        let mut followers = Vec::new();
        for (idx, _spec) in follower_specs.iter().enumerate() {
            let mut mounts = self.mounts.clone();
            // Each follower gets its own writable temp dir mount if needed later.
            let follower_dir = self.workdir.path().join(format!("follower-{idx}"));
            std::fs::create_dir_all(&follower_dir)?;
            mounts.push(MountSpec::read_write(&follower_dir, "/work"));
            let handle = self.runtime.start_container(
                &self.follower_image,
                &mounts,
                &Default::default(),
                &Default::default(),
                &self.network,
                None,
            )?;

            // Track the created container for cleanup
            self.track_container(&handle);
            followers.push(handle);
        }

        Ok((ap, followers))
    }

    /// Track a container for cleanup when the harness is dropped.
    fn track_container(&self, handle: &ContainerHandle) {
        if let Ok(mut containers) = self.created_containers.lock() {
            containers.push(handle.id().0.clone());
            debug!("Tracking container {} for cleanup", handle.id().0);
        }
    }

    /// Run the access-point driver inside the AP container to fetch inventory.
    pub fn inventory(&self, ap: &ContainerHandle) -> Result<FleetInventory> {
        let args = vec![
            "--config".to_string(),
            "/repo/.agents/config.toml".to_string(),
            "--repo".to_string(),
            "/repo".to_string(),
            "--fleet".to_string(),
            self.fleet.clone(),
            "--log-format".to_string(),
            "json".to_string(),
        ];
        let output = self.exec(ap, "ah-access-pointd", &args, &[])?;
        let stdout = String::from_utf8(output.stdout)?;
        let last = stdout.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default();
        let inv: FleetInventory = serde_json::from_str(last).map_err(|e| {
            anyhow!(
                "failed to parse inventory json: {} (stdout=`{}`)",
                e,
                stdout
            )
        })?;
        Ok(inv)
    }

    /// Enroll followers via follower driver inside follower containers.
    pub fn enroll(
        &self,
        follower_handles: &[ContainerHandle],
        specs: &[FollowerSpec],
    ) -> Result<Vec<EnrollmentRecord>> {
        let mut out = Vec::new();
        for (handle, spec) in follower_handles.iter().zip(specs.iter()) {
            let mut args = vec![
                "--config".to_string(),
                "/repo/.agents/config.toml".to_string(),
                "--repo".to_string(),
                "/repo".to_string(),
                "--fleet".to_string(),
                self.fleet.clone(),
                "--name".to_string(),
                spec.name.clone(),
                "--os".to_string(),
                match spec.os {
                    OperatingSystem::Linux => "linux",
                    OperatingSystem::Macos => "macos",
                    OperatingSystem::Windows => "windows",
                }
                .to_string(),
                "--log-format".to_string(),
                "json".to_string(),
            ];
            let mut tag_storage: Vec<String> = Vec::new();
            for tag in &spec.tags {
                let s = format!("{}={}", tag.key, tag.value);
                tag_storage.push(s);
                let last = tag_storage.last().unwrap().clone();
                args.push("--tag".to_string());
                args.push(last);
            }
            let output = self.exec(handle, "ah-followerd", &args, &[])?;
            let stdout = String::from_utf8(output.stdout)?;
            let rec = parse_first_json::<EnrollmentRecord>(&stdout).ok_or_else(|| {
                anyhow!(
                    "failed to parse enrollment json from follower stdout: `{}` stderr=`{}`",
                    stdout.trim(),
                    String::from_utf8_lossy(&output.stderr)
                )
            })?;
            out.push(rec);
        }
        Ok(out)
    }

    /// Execute fleetctl inside the AP container with given selector and command.
    ///
    /// Note: This method treats non-zero fleetctl exit codes as errors.
    /// For scenarios where partial failure is expected, use `exec_run_allow_failure`.
    pub fn exec_run(
        &self,
        ap: &ContainerHandle,
        selector: ExecSelector,
        command: &[&str],
    ) -> Result<(RunEverywhereRequest, RunEverywhereOutcome)> {
        let mut args = vec![
            "--config".to_string(),
            "/repo/.agents/config.toml".to_string(),
            "--repo".to_string(),
            "/repo".to_string(),
            "--fleet".to_string(),
            self.fleet.clone(),
        ];

        // Choose execution mode: real or mock
        if selector.real_exec {
            args.push("--real-exec".to_string());
        } else {
            args.push("--mock-exec=true".to_string());
        }

        args.extend([
            "--log-format".to_string(),
            "json".to_string(),
            "exec".to_string(),
        ]);
        let mut storage: Vec<String> = Vec::new();
        for host in selector.hosts {
            storage.push(host);
            let last = storage.last().unwrap().clone();
            args.push("--host".to_string());
            args.push(last);
        }
        for tag in selector.tags {
            storage.push(format!("{}={}", tag.key, tag.value));
            let last = storage.last().unwrap().clone();
            args.push("--tag".to_string());
            args.push(last);
        }
        if selector.all {
            args.push("--all".to_string());
        }
        args.push("--".to_string());
        let cmd_parts: Vec<String> = command.iter().map(|s| s.to_string()).collect();
        args.extend(cmd_parts);

        let output = self.exec(ap, "ah-fleetctl", &args, &[])?;
        let stdout = String::from_utf8(output.stdout)?;
        let req: RunEverywhereRequest = parse_first_json(&stdout).ok_or_else(|| {
            anyhow!(
                "missing request json in fleetctl output: stdout=\n{}",
                stdout.trim()
            )
        })?;
        let outcome: RunEverywhereOutcome = parse_first_json(&stdout).ok_or_else(|| {
            anyhow!(
                "missing outcome json in fleetctl output: stdout=\n{}",
                stdout.trim()
            )
        })?;
        Ok((req, outcome))
    }

    /// Execute fleetctl inside the AP container with given selector and command,
    /// tolerating partial failures (non-zero aggregate exit codes).
    ///
    /// Unlike `exec_run`, this method returns successfully even when some hosts
    /// report failures, allowing callers to inspect the outcome for partial failure
    /// scenarios (e.g., network failure tests).
    pub fn exec_run_allow_failure(
        &self,
        ap: &ContainerHandle,
        selector: ExecSelector,
        command: &[&str],
    ) -> Result<(RunEverywhereRequest, RunEverywhereOutcome)> {
        let mut args = vec![
            "--config".to_string(),
            "/repo/.agents/config.toml".to_string(),
            "--repo".to_string(),
            "/repo".to_string(),
            "--fleet".to_string(),
            self.fleet.clone(),
        ];

        // Choose execution mode: real or mock
        if selector.real_exec {
            args.push("--real-exec".to_string());
        } else {
            args.push("--mock-exec=true".to_string());
        }

        args.extend([
            "--log-format".to_string(),
            "json".to_string(),
            "exec".to_string(),
        ]);
        let mut storage: Vec<String> = Vec::new();
        for host in selector.hosts {
            storage.push(host);
            let last = storage.last().unwrap().clone();
            args.push("--host".to_string());
            args.push(last);
        }
        for tag in selector.tags {
            storage.push(format!("{}={}", tag.key, tag.value));
            let last = storage.last().unwrap().clone();
            args.push("--tag".to_string());
            args.push(last);
        }
        if selector.all {
            args.push("--all".to_string());
        }
        args.push("--".to_string());
        let cmd_parts: Vec<String> = command.iter().map(|s| s.to_string()).collect();
        args.extend(cmd_parts);

        // Use exec_allow_failure to tolerate non-zero exit codes
        let output = self.exec_allow_failure(ap, "ah-fleetctl", &args, &[])?;
        let stdout = String::from_utf8(output.stdout)?;
        let req: RunEverywhereRequest = parse_first_json(&stdout).ok_or_else(|| {
            anyhow!(
                "missing request json in fleetctl output: stdout=\n{}",
                stdout.trim()
            )
        })?;
        let outcome: RunEverywhereOutcome = parse_first_json(&stdout).ok_or_else(|| {
            anyhow!(
                "missing outcome json in fleetctl output: stdout=\n{}",
                stdout.trim()
            )
        })?;
        Ok((req, outcome))
    }

    fn exec(
        &self,
        handle: &ContainerHandle,
        bin: &str,
        args: &[String],
        envs: &[(String, String)],
    ) -> Result<ah_container_runtime::ExecResult> {
        let mut cmd: Vec<String> = Vec::new();
        let exe = self.bin_mount_path.join(format!("{}{}", bin, std::env::consts::EXE_SUFFIX));
        cmd.push(exe.display().to_string());
        for (k, v) in envs {
            cmd.push(format!("{k}={v}"));
        }
        cmd.extend(args.iter().cloned());
        let result = handle.exec(&cmd)?;
        if result.exit_code != 0 {
            let stderr = String::from_utf8_lossy(&result.stderr);
            let stdout = String::from_utf8_lossy(&result.stdout);
            return Err(anyhow!(
                "exec {bin} failed (code {}): stdout=`{}` stderr=`{}`",
                result.exit_code,
                stdout.trim(),
                stderr.trim()
            ));
        }
        Ok(result)
    }

    /// Execute a command inside a container without failing on non-zero exit codes.
    ///
    /// This is useful for scenarios where partial failure is expected, such as
    /// when testing network failure handling or command failures on some hosts.
    fn exec_allow_failure(
        &self,
        handle: &ContainerHandle,
        bin: &str,
        args: &[String],
        envs: &[(String, String)],
    ) -> Result<ah_container_runtime::ExecResult> {
        let mut cmd: Vec<String> = Vec::new();
        let exe = self.bin_mount_path.join(format!("{}{}", bin, std::env::consts::EXE_SUFFIX));
        cmd.push(exe.display().to_string());
        for (k, v) in envs {
            cmd.push(format!("{k}={v}"));
        }
        cmd.extend(args.iter().cloned());
        // Do not error on non-zero exit code - return the result as-is
        handle.exec(&cmd)
    }

    // ========================================================================
    // Cleanup Methods
    // ========================================================================

    /// Clean up all resources created by this harness instance.
    ///
    /// This method removes all tracked containers and the network (if created by
    /// this harness). It can be called explicitly before the harness is dropped.
    ///
    /// # Arguments
    ///
    /// * `force` - If true, force remove running containers
    ///
    /// # Returns
    ///
    /// A tuple of (container_result, network_removed) describing the cleanup.
    pub fn cleanup(&self, force: bool) -> Result<(CleanupResult, bool)> {
        info!(
            "Cleaning up harness resources (force={}, network={})",
            force, self.network.name
        );

        let mut result = CleanupResult::default();
        let containers =
            self.created_containers.lock().map_err(|e| anyhow!("lock error: {}", e))?;

        for container_name in containers.iter() {
            debug!("Cleaning up container: {}", container_name);
            match ah_container_runtime::cleanup::force_remove_container(
                &self.runtime,
                container_name,
            ) {
                Ok(()) => {
                    result.removed.push(container_name.clone());
                }
                Err(e) => {
                    // Container may already be removed, that's okay
                    if force {
                        warn!("Failed to force remove container {}: {}", container_name, e);
                        result.failed.push((container_name.clone(), e.to_string()));
                    } else {
                        debug!("Container {} may already be removed: {}", container_name, e);
                        result.skipped.push(container_name.clone());
                    }
                }
            }
        }

        // Clean up the network if we created it
        let mut network_removed = false;
        if self.network_created {
            match cleanup_network(&self.runtime, &self.network.name, force) {
                Ok(()) => {
                    info!("Removed network: {}", self.network.name);
                    network_removed = true;
                }
                Err(e) => {
                    warn!("Failed to remove network {}: {}", self.network.name, e);
                }
            }
        }

        info!(
            "Cleanup complete: {} containers removed, {} failed, {} skipped, network_removed={}",
            result.removed.len(),
            result.failed.len(),
            result.skipped.len(),
            network_removed
        );

        Ok((result, network_removed))
    }

    /// Get the current cleanup configuration.
    pub fn cleanup_config(&self) -> &CleanupConfig {
        &self.cleanup_config
    }

    /// List containers currently tracked for cleanup.
    pub fn tracked_containers(&self) -> Vec<String> {
        self.created_containers.lock().map(|guard| guard.clone()).unwrap_or_default()
    }

    /// Returns the underlying runtime for direct cleanup operations.
    pub fn runtime(&self) -> &Runtime {
        &self.runtime
    }
}

/// Drop implementation for automatic cleanup.
///
/// When the harness is dropped, it will automatically clean up all created
/// containers and networks (unless `no_cleanup_after` is set in the config).
impl Drop for ContainerHarness {
    fn drop(&mut self) {
        if self.cleanup_config.no_cleanup_after {
            info!(
                "Skipping automatic cleanup (no_cleanup_after=true). Containers: {:?}",
                self.tracked_containers()
            );
            return;
        }

        debug!("ContainerHarness dropped, performing automatic cleanup...");
        match self.cleanup(self.cleanup_config.force_cleanup) {
            Ok((result, network_removed)) => {
                if !result.is_success() {
                    warn!(
                        "Automatic cleanup had failures: {} removed, {} failed",
                        result.removed.len(),
                        result.failed.len()
                    );
                } else {
                    debug!(
                        "Automatic cleanup complete: {} containers, network_removed={}",
                        result.removed.len(),
                        network_removed
                    );
                }
            }
            Err(e) => {
                warn!("Automatic cleanup failed: {}", e);
            }
        }
    }
}

// ============================================================================
// Standalone Cleanup Functions
// ============================================================================

/// Clean up all harbor-prefixed resources across all runtimes.
///
/// This is a convenience function that cleans up containers and networks
/// created by the harbor test harness. It's useful for pre-test cleanup
/// or manual garbage collection.
///
/// # Arguments
///
/// * `runtime` - The container runtime to use
/// * `force` - If true, force remove running containers and networks with attached containers
///
/// # Returns
///
/// A tuple of (container_result, network_result) describing what was cleaned up.
///
/// # Example
///
/// ```ignore
/// use ah_harness_containers::cleanup_all_harbor_resources;
/// use ah_container_runtime::{Runtime, RuntimeKind};
///
/// let runtime = Runtime::new(RuntimeKind::Docker);
/// let (containers, networks) = cleanup_all_harbor_resources(&runtime, true)?;
/// println!("Cleaned up {} containers and {} networks", containers.removed.len(), networks.removed.len());
/// ```
pub fn cleanup_all_harbor_resources_harness(
    runtime: &Runtime,
    force: bool,
) -> Result<(CleanupResult, NetworkCleanupResult)> {
    cleanup_all_harbor_resources(runtime, force)
}

/// Clean up stale containers matching a prefix.
///
/// This function removes containers that are older than the specified maximum age
/// and match the given name prefix.
///
/// # Arguments
///
/// * `runtime` - The container runtime to use
/// * `prefix` - Name prefix to filter containers (e.g., "ah-")
/// * `max_age` - Maximum age; containers older than this are removed
///
/// # Returns
///
/// A [`CleanupResult`] describing what was removed.
pub fn cleanup_stale_containers_harness(
    runtime: &Runtime,
    prefix: &str,
    max_age: Duration,
) -> Result<CleanupResult> {
    cleanup_stale_containers(runtime, prefix, max_age)
}

/// List all containers matching a prefix.
///
/// # Arguments
///
/// * `runtime` - The container runtime to query
/// * `prefix` - Name prefix to filter containers (e.g., "ah-")
/// * `include_stopped` - Whether to include stopped containers
///
/// # Returns
///
/// A vector of [`ContainerListEntry`] for matching containers.
pub fn list_containers_harness(
    runtime: &Runtime,
    prefix: &str,
    include_stopped: bool,
) -> Result<Vec<ContainerListEntry>> {
    list_containers(runtime, prefix, include_stopped)
}

/// List all networks with an optional prefix filter.
///
/// # Arguments
///
/// * `runtime` - The container runtime to query
/// * `prefix` - Optional prefix to filter network names
///
/// # Returns
///
/// A vector of network names.
pub fn list_networks_harness(runtime: &Runtime, prefix: Option<&str>) -> Result<Vec<String>> {
    list_networks(runtime, prefix)
}

// ============================================================================
// Internal Helper Functions
// ============================================================================

/// Perform pre-run cleanup based on configuration.
fn perform_pre_cleanup(
    runtime: &Runtime,
    config: &CleanupConfig,
) -> Result<(CleanupResult, NetworkCleanupResult)> {
    info!(
        "Performing pre-cleanup (prefix={}, max_age={:?})",
        config.container_prefix, config.stale_max_age
    );

    // Clean up stale containers
    let container_result = if config.force_cleanup {
        // Force cleanup: remove all matching containers regardless of state
        cleanup_stopped_containers(runtime, &config.container_prefix)?
    } else {
        // Normal cleanup: only remove stale containers
        cleanup_stale_containers(runtime, &config.container_prefix, config.stale_max_age)?
    };

    // Clean up networks matching the prefix
    let mut network_result = NetworkCleanupResult::default();
    let networks = list_networks(runtime, Some(&config.network_prefix))?;

    for network in networks {
        // Check if the network has any containers attached
        let attached = ah_container_runtime::cleanup::list_network_containers(runtime, &network)?;

        if attached.is_empty() || config.force_cleanup {
            match cleanup_network(runtime, &network, config.force_cleanup) {
                Ok(()) => {
                    network_result.removed.push(network);
                }
                Err(e) => {
                    warn!("Failed to remove network {}: {}", network, e);
                    network_result.failed.push((network, e.to_string()));
                }
            }
        } else {
            debug!(
                "Skipping network {} with {} attached containers",
                network,
                attached.len()
            );
        }
    }

    Ok((container_result, network_result))
}

fn parse_first_json<T: serde::de::DeserializeOwned>(stdout: &str) -> Option<T> {
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(line) {
            if let Ok(parsed) = serde_json::from_value::<T>(val) {
                return Some(parsed);
            }
        }
    }
    None
}

fn write_config(repo: &Path, fleet: &str, followers: &[FollowerSpec]) -> Result<PathBuf> {
    let agents_dir = repo.join(".agents");
    fs::create_dir_all(&agents_dir)?;
    let mut config = String::from("[fleetctl]\n");
    config.push_str(&format!("default-fleet = \"{fleet}\"\n"));
    config.push_str("mock-exec = true\nnon-interactive = true\n\n");
    config.push_str("[[fleet-followers]]\n");
    config.push_str(&format!("fleet = \"{fleet}\"\n"));
    for f in followers {
        config.push_str("[[fleet-followers.followers]]\n");
        config.push_str(&format!("name = \"{}\"\n", f.name));
        config.push_str(&format!(
            "os = \"{}\"\n",
            match f.os {
                OperatingSystem::Linux => "linux",
                OperatingSystem::Macos => "macos",
                OperatingSystem::Windows => "windows",
            }
        ));
        for tag in &f.tags {
            config.push_str("[[fleet-followers.followers.tags]]\n");
            config.push_str(&format!("key = \"{}\"\n", tag.key));
            config.push_str(&format!("value = \"{}\"\n", tag.value));
        }
        config.push('\n');
    }
    let path = agents_dir.join("config.toml");
    fs::write(&path, config)?;
    Ok(path)
}

fn target_dir() -> Result<PathBuf> {
    if let Ok(dir) = env::var("CARGO_TARGET_DIR") {
        return Ok(PathBuf::from(dir));
    }
    Ok(workspace_root()?.join("target"))
}

fn workspace_root() -> Result<PathBuf> {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    for ancestor in manifest_dir.ancestors() {
        let lock = ancestor.join("Cargo.lock");
        if lock.exists() {
            return Ok(ancestor.to_path_buf());
        }
    }
    Err(anyhow!("workspace root with Cargo.lock not found"))
}

fn copy_driver_binary(name: &str, dest_dir: &Path) -> Result<()> {
    let src = target_dir()?
        .join("debug")
        .join(format!("{}{}", name, std::env::consts::EXE_SUFFIX));
    let dst = dest_dir.join(format!("{}{}", name, std::env::consts::EXE_SUFFIX));
    fs::copy(&src, &dst).with_context(|| {
        format!(
            "copying driver binary from {} to {}",
            src.display(),
            dst.display()
        )
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::Tag;

    /// Whether a container runtime CLI is installed, asked the same way the
    /// product asks it.
    ///
    /// This gate used to be its own `sh -c "command -v <bin>"` probe. On a host
    /// without a POSIX shell that reports every runtime absent, so these tests
    /// took their "docker not available; skipping" branch on a machine with
    /// Docker installed and running — a silent loss of coverage that looked
    /// like a green run. Delegating to `ah_container_runtime` also removes the
    /// possibility of the gate and the code under test disagreeing.
    fn has_runtime(kind: ah_container_runtime::RuntimeKind) -> bool {
        ah_container_runtime::runtime_binary_available(kind)
    }

    /// Verifies that a full container scenario (launch, enroll, inventory, exec) completes successfully.
    #[test]
    fn container_scenario_executes() -> Result<()> {
        if env::var("AH_CONTAINER_TESTS").unwrap_or_default() != "1" {
            tracing::warn!("AH_CONTAINER_TESTS not set; skipping container scenario");
            return Ok(());
        }
        if !has_runtime(ah_container_runtime::RuntimeKind::Docker) {
            tracing::warn!("docker not available; skipping");
            return Ok(());
        }
        // Verify daemon is reachable; if not, skip to avoid noisy failures in CI.
        if !std::process::Command::new("docker")
            .args(["info"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            tracing::warn!("docker daemon not reachable; skipping container scenario");
            return Ok(());
        }

        let docker_dir = workspace_root()?.join("tests/fleet-container-harness/docker");
        if !docker_dir.exists() {
            tracing::warn!(
                "docker context missing at {}; skipping",
                docker_dir.display()
            );
            return Ok(());
        }
        let follower = ImageSpec {
            name: "ah/follower-ap-base".into(),
            reference: "latest".into(),
            build_context: Some(docker_dir),
            import_path: None,
        };
        let ap = follower.clone();
        let followers = vec![
            FollowerSpec::linux(
                "lin-a",
                vec![Tag {
                    key: "os".into(),
                    value: "linux".into(),
                }],
            ),
            FollowerSpec::linux(
                "lin-b",
                vec![Tag {
                    key: "os".into(),
                    value: "linux".into(),
                }],
            ),
        ];

        let net = NetworkSpec {
            name: "harbor0".into(),
            subnet_cidr: Some("10.66.0.0/24".into()),
            dns: vec![],
            allow_egress: true,
            published_ports: vec![],
        };
        let mut harness = ContainerHarness::new(
            "demo",
            RuntimeKind::Docker,
            follower,
            ap,
            net,
            Vec::new(),
            &followers,
        )?;

        let (ap_handle, follower_handles) = harness.launch(&followers)?;
        let enrollments = harness.enroll(&follower_handles, &followers)?;
        assert_eq!(enrollments.len(), 2);
        let inventory = harness.inventory(&ap_handle)?;
        assert_eq!(inventory.hosts.len(), 2);

        let (_req, outcome) = harness.exec_run(&ap_handle, ExecSelector::all(), &["echo", "ok"])?;
        assert_eq!(outcome.results.len(), 2);
        Ok(())
    }

    /// Verifies that real execution mode runs commands inside the container and produces
    /// real output (not mock output).
    #[test]
    fn container_scenario_real_exec() -> Result<()> {
        if env::var("AH_CONTAINER_TESTS").unwrap_or_default() != "1" {
            tracing::warn!("AH_CONTAINER_TESTS not set; skipping container_scenario_real_exec");
            return Ok(());
        }
        if !has_runtime(ah_container_runtime::RuntimeKind::Docker) {
            tracing::warn!("docker not available; skipping");
            return Ok(());
        }
        // Verify daemon is reachable; if not, skip to avoid noisy failures in CI.
        if !std::process::Command::new("docker")
            .args(["info"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            tracing::warn!("docker daemon not reachable; skipping container_scenario_real_exec");
            return Ok(());
        }

        let docker_dir = workspace_root()?.join("tests/fleet-container-harness/docker");
        if !docker_dir.exists() {
            tracing::warn!(
                "docker context missing at {}; skipping",
                docker_dir.display()
            );
            return Ok(());
        }
        let follower = ImageSpec {
            name: "ah/follower-ap-base".into(),
            reference: "latest".into(),
            build_context: Some(docker_dir),
            import_path: None,
        };
        let ap = follower.clone();
        let followers = vec![FollowerSpec::linux(
            "lin-real",
            vec![Tag {
                key: "os".into(),
                value: "linux".into(),
            }],
        )];

        let net = NetworkSpec {
            name: "harbor0".into(),
            subnet_cidr: Some("10.66.0.0/24".into()),
            dns: vec![],
            allow_egress: true,
            published_ports: vec![],
        };
        let mut harness = ContainerHarness::new(
            "demo-real",
            RuntimeKind::Docker,
            follower,
            ap,
            net,
            Vec::new(),
            &followers,
        )?;

        let (ap_handle, follower_handles) = harness.launch(&followers)?;
        let enrollments = harness.enroll(&follower_handles, &followers)?;
        assert_eq!(enrollments.len(), 1);

        // Use real execution mode with a distinctive marker string
        let (_req, outcome) = harness.exec_run(
            &ap_handle,
            ExecSelector::all_real(),
            &["echo", "container-real-test"],
        )?;

        assert_eq!(outcome.results.len(), 1, "expected exactly one result");
        let result = &outcome.results[0];
        let stdout = result.stdout.as_deref().unwrap_or("");
        let stderr = result.stderr.as_deref().unwrap_or("");

        // Verify the real output contains our marker string
        assert!(
            stdout.contains("container-real-test"),
            "expected stdout to contain 'container-real-test', got: {}",
            stdout
        );

        // Verify the output does NOT contain mock indicators
        assert!(
            !stdout.to_lowercase().contains("mock exec"),
            "stdout should not contain 'mock exec' in real execution mode, got: {}",
            stdout
        );
        assert!(
            !stderr.to_lowercase().contains("mock exec"),
            "stderr should not contain 'mock exec' in real execution mode, got: {}",
            stderr
        );

        Ok(())
    }

    /// Verifies network failure handling: stopping one follower container mid-run
    /// results in per-host failure detection, non-zero aggregate exit code, and
    /// preserved results from healthy containers.
    ///
    /// M4/M4.3 Verification: Network failure test.
    #[test]
    fn container_network_failure_partial_results() -> Result<()> {
        if env::var("AH_CONTAINER_TESTS").unwrap_or_default() != "1" {
            tracing::warn!(
                "AH_CONTAINER_TESTS not set; skipping container_network_failure_partial_results"
            );
            return Ok(());
        }
        if !has_runtime(ah_container_runtime::RuntimeKind::Docker) {
            tracing::warn!("docker not available; skipping");
            return Ok(());
        }
        if !std::process::Command::new("docker")
            .args(["info"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            tracing::warn!(
                "docker daemon not reachable; skipping container_network_failure_partial_results"
            );
            return Ok(());
        }

        let docker_dir = workspace_root()?.join("tests/fleet-container-harness/docker");
        if !docker_dir.exists() {
            tracing::warn!(
                "docker context missing at {}; skipping",
                docker_dir.display()
            );
            return Ok(());
        }

        let follower_image = ImageSpec {
            name: "ah/follower-ap-base".into(),
            reference: "latest".into(),
            build_context: Some(docker_dir),
            import_path: None,
        };
        let ap_image = follower_image.clone();

        // Create 3 followers to test partial failure scenario
        let followers = vec![
            FollowerSpec::linux(
                "net-fail-a",
                vec![Tag {
                    key: "group".into(),
                    value: "network-test".into(),
                }],
            ),
            FollowerSpec::linux(
                "net-fail-b",
                vec![Tag {
                    key: "group".into(),
                    value: "network-test".into(),
                }],
            ),
            FollowerSpec::linux(
                "net-fail-c",
                vec![Tag {
                    key: "group".into(),
                    value: "network-test".into(),
                }],
            ),
        ];

        let net = NetworkSpec {
            name: "harbor0".into(),
            subnet_cidr: Some("10.66.0.0/24".into()),
            dns: vec![],
            allow_egress: true,
            published_ports: vec![],
        };

        let mut harness = ContainerHarness::new(
            "netfail-test",
            RuntimeKind::Docker,
            follower_image,
            ap_image,
            net,
            Vec::new(),
            &followers,
        )?;

        let (ap_handle, follower_handles) = harness.launch(&followers)?;
        let enrollments = harness.enroll(&follower_handles, &followers)?;
        assert_eq!(enrollments.len(), 3, "all 3 followers should enroll");

        let inventory = harness.inventory(&ap_handle)?;
        assert_eq!(inventory.hosts.len(), 3, "inventory should show 3 hosts");

        // Stop one follower container to simulate network failure
        let stopped_follower_name = &followers[1].name; // "net-fail-b"
        follower_handles[1].stop()?;

        // Execute command targeting all hosts - using mock exec since we're testing
        // the harness's ability to detect unreachable containers.
        // In mock mode, the config defines the hosts, so we test by verifying
        // the infrastructure handles container state correctly.

        // For a meaningful test with real execution, we use a command that will
        // fail on the stopped container (since it won't be reachable)
        let selector = ExecSelector::all_real();
        let (_req, outcome) =
            harness.exec_run_allow_failure(&ap_handle, selector, &["echo", "network-test-ok"])?;

        // Verify aggregate exit code is non-zero (partial failure)
        assert_ne!(
            outcome.aggregate_exit_code(),
            0,
            "aggregate exit code should be non-zero when one host fails"
        );

        // Verify we got results from all enrolled hosts
        assert_eq!(
            outcome.results.len(),
            3,
            "should have results for all 3 enrolled hosts"
        );

        // Verify the failed host is correctly identified
        let failed_hosts = outcome.failed_hosts();
        assert!(
            !failed_hosts.is_empty(),
            "at least one host should have failed (the stopped container)"
        );
        assert!(
            failed_hosts.contains(&stopped_follower_name.to_string()),
            "stopped follower '{}' should be in failed hosts list: {:?}",
            stopped_follower_name,
            failed_hosts
        );

        // Verify successful hosts have valid results
        let successful_results: Vec<_> =
            outcome.results.iter().filter(|r| r.exit_code == 0).collect();

        // At least 2 hosts should succeed (the ones that weren't stopped)
        assert!(
            successful_results.len() >= 2,
            "at least 2 hosts should succeed, got {}",
            successful_results.len()
        );

        // Verify successful results contain expected output
        for result in successful_results {
            let stdout = result.stdout.as_deref().unwrap_or("");
            assert!(
                stdout.contains("network-test-ok"),
                "successful host {} should have 'network-test-ok' in stdout, got: {}",
                result.host.name,
                stdout
            );
        }

        // Cleanup: tear down stopped container explicitly
        follower_handles[1].teardown().ok(); // Best effort cleanup

        Ok(())
    }

    /// Verifies follower restart behavior: a stopped follower container can be
    /// restarted and will re-enroll with the access point, with the fleet
    /// inventory refreshed to reflect the new enrollment.
    ///
    /// M4/M4.3 Verification: Restart test.
    #[test]
    fn container_follower_restart_re_enrolls() -> Result<()> {
        if env::var("AH_CONTAINER_TESTS").unwrap_or_default() != "1" {
            tracing::warn!(
                "AH_CONTAINER_TESTS not set; skipping container_follower_restart_re_enrolls"
            );
            return Ok(());
        }
        if !has_runtime(ah_container_runtime::RuntimeKind::Docker) {
            tracing::warn!("docker not available; skipping");
            return Ok(());
        }
        if !std::process::Command::new("docker")
            .args(["info"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            tracing::warn!(
                "docker daemon not reachable; skipping container_follower_restart_re_enrolls"
            );
            return Ok(());
        }

        let docker_dir = workspace_root()?.join("tests/fleet-container-harness/docker");
        if !docker_dir.exists() {
            tracing::warn!(
                "docker context missing at {}; skipping",
                docker_dir.display()
            );
            return Ok(());
        }

        let follower_image = ImageSpec {
            name: "ah/follower-ap-base".into(),
            reference: "latest".into(),
            build_context: Some(docker_dir),
            import_path: None,
        };
        let ap_image = follower_image.clone();

        // Create 2 followers for restart test
        let followers = vec![
            FollowerSpec::linux(
                "restart-a",
                vec![Tag {
                    key: "group".into(),
                    value: "restart-test".into(),
                }],
            ),
            FollowerSpec::linux(
                "restart-b",
                vec![Tag {
                    key: "group".into(),
                    value: "restart-test".into(),
                }],
            ),
        ];

        let net = NetworkSpec {
            name: "harbor0".into(),
            subnet_cidr: Some("10.66.0.0/24".into()),
            dns: vec![],
            allow_egress: true,
            published_ports: vec![],
        };

        let mut harness = ContainerHarness::new(
            "restart-test",
            RuntimeKind::Docker,
            follower_image,
            ap_image,
            net,
            Vec::new(),
            &followers,
        )?;

        let (ap_handle, follower_handles) = harness.launch(&followers)?;

        // Initial enrollment
        let enrollments = harness.enroll(&follower_handles, &followers)?;
        assert_eq!(
            enrollments.len(),
            2,
            "both followers should initially enroll"
        );

        let inventory_before = harness.inventory(&ap_handle)?;
        assert_eq!(
            inventory_before.hosts.len(),
            2,
            "initial inventory should show 2 hosts"
        );

        // Stop the first follower
        let restarted_follower_idx = 0;
        let restarted_follower_name = &followers[restarted_follower_idx].name;
        follower_handles[restarted_follower_idx].stop()?;

        // Allow a brief moment for the container to fully stop
        std::thread::sleep(std::time::Duration::from_millis(500));

        // Restart the stopped follower
        follower_handles[restarted_follower_idx].restart()?;

        // Allow the container to come back up
        std::thread::sleep(std::time::Duration::from_secs(2));

        // Re-enroll the restarted follower
        // We only re-enroll the one follower that was restarted
        let re_enrollment = harness.enroll(
            &[follower_handles[restarted_follower_idx].clone()],
            &[followers[restarted_follower_idx].clone()],
        )?;
        assert_eq!(
            re_enrollment.len(),
            1,
            "restarted follower should re-enroll"
        );

        // Verify the re-enrollment was successful
        let re_enrollment_record = &re_enrollment[0];
        assert_eq!(
            re_enrollment_record.host.name, *restarted_follower_name,
            "re-enrolled follower name should match"
        );

        // Refresh inventory and verify it's updated
        let inventory_after = harness.inventory(&ap_handle)?;
        assert_eq!(
            inventory_after.hosts.len(),
            2,
            "inventory should still show 2 hosts after re-enrollment"
        );

        // Verify the restarted follower is present in the inventory
        let restarted_in_inventory =
            inventory_after.hosts.iter().any(|h| h.name == *restarted_follower_name);
        assert!(
            restarted_in_inventory,
            "restarted follower '{}' should be in inventory after re-enrollment",
            restarted_follower_name
        );

        // Verify we can execute commands on all hosts including the restarted one
        let (_req, outcome) = harness.exec_run(
            &ap_handle,
            ExecSelector::all_real(),
            &["echo", "restart-test-ok"],
        )?;

        assert_eq!(
            outcome.results.len(),
            2,
            "should have results from both hosts after restart"
        );
        assert_eq!(
            outcome.aggregate_exit_code(),
            0,
            "all hosts should succeed after restart"
        );

        // Verify both hosts report success with expected output
        for result in &outcome.results {
            let stdout = result.stdout.as_deref().unwrap_or("");
            assert!(
                stdout.contains("restart-test-ok"),
                "host {} should have 'restart-test-ok' in stdout, got: {}",
                result.host.name,
                stdout
            );
        }

        Ok(())
    }
}
