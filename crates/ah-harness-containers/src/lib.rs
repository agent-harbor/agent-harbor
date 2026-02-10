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
};
use ah_domain_types::{OperatingSystem, RunEverywhereOutcome, RunEverywhereRequest, Tag};
use ah_followerd::EnrollmentRecord;
use anyhow::{Context, Result, anyhow};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// Basic harness descriptor for containerized runs.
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
        mut mounts: Vec<MountSpec>,
        follower_specs: &[FollowerSpec],
    ) -> Result<Self> {
        let fleet: String = fleet.into();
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
            runtime: Runtime::new(runtime),
            follower_image,
            access_point_image,
            network,
            workdir,
            mounts,
            bin_mount_path,
        })
    }

    /// Build/ensure images, network, and return container handles (not started yet for now).
    pub fn launch(
        &self,
        follower_specs: &[FollowerSpec],
    ) -> Result<(ContainerHandle, Vec<ContainerHandle>)> {
        // Write config including followers before starting containers.
        write_config(self.workdir.path(), &self.fleet, follower_specs)?;
        // Prepare images and network.
        self.runtime.ensure_image(&self.access_point_image)?;
        self.runtime.ensure_image(&self.follower_image)?;
        self.runtime.ensure_network(&self.network)?;

        // Start access-point container.
        let ap = self.runtime.start_container(
            &self.access_point_image,
            &self.mounts,
            &Default::default(),
            &Default::default(),
            &self.network,
            None,
        )?;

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
            followers.push(handle);
        }

        Ok((ap, followers))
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

    fn has_binary(bin: &str) -> bool {
        std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("command -v {bin}"))
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Verifies that a full container scenario (launch, enroll, inventory, exec) completes successfully.
    #[test]
    fn container_scenario_executes() -> Result<()> {
        if env::var("AH_CONTAINER_TESTS").unwrap_or_default() != "1" {
            tracing::warn!("AH_CONTAINER_TESTS not set; skipping container scenario");
            return Ok(());
        }
        if !has_binary("docker") {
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
        let harness = ContainerHarness::new(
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
        if !has_binary("docker") {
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
        let harness = ContainerHarness::new(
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
}
