// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Docker (or Podman / nerdctl) `VmOrchestrator` implementation.
//!
//! SC25 C3: promotes the SC10 ad-hoc `docker run --detach` shell-outs in
//! `DevcontainerSessionLauncher` to a full [`VmOrchestrator`] trait impl
//! so the daemon's orchestrator registry can route both VMs and
//! containers through the same shape — `create_vm` / `start_vm` /
//! `stop_vm` / `delete_vm` / `tag_image` / `image_digest` /
//! `image_created_at` / `list_vms`.
//!
//! This is the orchestrator counterpart of the
//! [`ah_vm_recipe::docker`] build-only path (SC11): the build-only
//! recipe path materialises a container *image*; this backend manages
//! the *lifecycle* of running containers built from those images.
//!
//! # Substrate detection
//!
//! [`DockerOrchestrator::detect`] probes `$PATH` for `docker`, then
//! `podman`, then `nerdctl`, in that order. The first available
//! runtime wins; downstream callers see the orchestrator's `id()` as
//! `"docker"` regardless because the wire protocol is identical for
//! the operations we care about.
//!
//! # Limitations vs the full trait surface
//!
//! Docker containers don't model SSH endpoints, snapshots, or
//! cloud-init the way VM hypervisors do. Methods for those concepts
//! return [`VmError::NotAvailable`] verbatim — callers (the recipe
//! driver, the REST handler) already pivot on `is_available()` or on
//! per-method error branches and we don't want to lie about what the
//! backend supports.

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;

use serde::Deserialize;

// Runtime detection shares the crate-wide portable lookup so every backend
// answers "is this tool installed?" by exactly one rule; see
// [`crate::path_lookup`].
use crate::path_lookup::program_exists;
use crate::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmImageSize, VmInfo,
    VmOrchestrator, VmState,
};

/// Docker / Podman / nerdctl `VmOrchestrator` backend.
///
/// Construct via [`DockerOrchestrator::detect`] (chooses the first
/// available runtime on `$PATH`) or [`DockerOrchestrator::with_runtime`]
/// for tests that want to pin the binary.
#[derive(Clone, Debug)]
pub struct DockerOrchestrator {
    runtime_bin: String,
}

impl DockerOrchestrator {
    /// Auto-detect the container runtime on `$PATH`.  Order:
    /// `docker` → `podman` → `nerdctl`.  Returns `None` when none of
    /// the three is installed.
    pub fn detect() -> Option<Self> {
        for candidate in ["docker", "podman", "nerdctl"] {
            if program_exists(candidate) {
                return Some(Self {
                    runtime_bin: candidate.to_string(),
                });
            }
        }
        None
    }

    /// Construct an orchestrator pinned to a specific runtime binary.
    /// Useful for tests and for operators that want to force `nerdctl`
    /// in environments where both `nerdctl` and `docker` are present.
    pub fn with_runtime(runtime_bin: impl Into<String>) -> Self {
        Self {
            runtime_bin: runtime_bin.into(),
        }
    }

    /// The resolved runtime binary name (`"docker"`, `"podman"`,
    /// `"nerdctl"`).
    pub fn runtime_bin(&self) -> &str {
        &self.runtime_bin
    }

    fn run(&self, args: &[&str]) -> Result<std::process::Output, VmError> {
        let out = Command::new(&self.runtime_bin)
            .args(args)
            .reliable_output()
            .map_err(|e| VmError::OperationFailed(format!("spawn {}: {e}", self.runtime_bin)))?;
        Ok(out)
    }

    fn run_ok(&self, args: &[&str]) -> Result<String, VmError> {
        let out = self.run(args)?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(VmError::OperationFailed(format!(
                "{} {:?} failed (status: {}): {stderr}",
                self.runtime_bin, args, out.status
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Map a `docker ps`/`docker inspect` `Status` string into our
/// [`VmState`] enum.  Docker exposes the running state through both
/// the textual `Status` ("Up X seconds", "Exited (0) Y minutes ago",
/// "Created") and the structured `State` object on inspect.  We
/// normalise both shapes here.
fn parse_docker_status(s: &str) -> VmState {
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("up ") || lower == "running" {
        VmState::Running
    } else if lower.contains("paused") {
        VmState::Paused
    } else {
        // Created / Exited / Dead / unknown — all map to Stopped.
        VmState::Stopped
    }
}

/// Raw `docker ps --format json` row.  We deliberately keep this
/// minimal so the orchestrator works against `docker`, `podman` and
/// `nerdctl` despite their column-name drift.
#[derive(Debug, Deserialize)]
struct DockerPsRow {
    #[serde(default, alias = "ID", alias = "Id")]
    id: String,
    #[serde(default, alias = "Names")]
    names: String,
    #[serde(default, alias = "State")]
    state: String,
    #[serde(default, alias = "Status")]
    status: String,
    #[serde(default, alias = "Image")]
    image: String,
}

fn parse_ps_output(raw: &str) -> Vec<DockerPsRow> {
    // Docker's `--format json` outputs one JSON object per line;
    // podman's `--format json` outputs a single JSON array.  Try the
    // array shape first, fall back to NDJSON.
    if let Ok(rows) = serde_json::from_str::<Vec<DockerPsRow>>(raw) {
        return rows;
    }
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<DockerPsRow>(line).ok())
        .collect()
}

fn row_to_vm_info(row: DockerPsRow) -> VmInfo {
    // `Names` is comma-separated on `docker ps`; on podman it's the
    // first element of a list serialised as a string.  Either way we
    // take the first.
    let name = row
        .names
        .split(',')
        .next()
        .unwrap_or("")
        .trim()
        .trim_start_matches('/')
        .to_string();
    let state_str = if !row.state.is_empty() {
        &row.state
    } else {
        &row.status
    };
    VmInfo {
        id: row.id.clone(),
        name: if name.is_empty() { row.id } else { name },
        state: parse_docker_status(state_str),
        arch: None,
        os: Some(if row.image.starts_with("windows") {
            "windows".into()
        } else {
            "linux".into()
        }),
        ssh_endpoint: None,
    }
}

// ---------------------------------------------------------------------------
// VmOrchestrator impl
// ---------------------------------------------------------------------------

impl VmOrchestrator for DockerOrchestrator {
    fn id(&self) -> &'static str {
        "docker"
    }

    fn name(&self) -> &'static str {
        "Docker"
    }

    fn supported_platforms(&self) -> &'static [&'static str] {
        &["linux", "macos", "windows"]
    }

    fn is_available(&self) -> bool {
        // Existence on PATH was checked in `detect()`, but the daemon
        // may not be reachable (Docker Desktop not running, podman
        // socket unset, etc.).  `docker info` is the canonical probe.
        Command::new(&self.runtime_bin)
            .args(["info", "--format", "{{.ServerVersion}}"])
            .reliable_output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn list_images(&self) -> Result<Vec<String>, VmError> {
        let out = self.run_ok(&["images", "--format", "{{.Repository}}:{{.Tag}}"])?;
        Ok(out
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && !l.ends_with(":<none>"))
            .collect())
    }

    fn delete_image(&self, image: &str) -> Result<(), VmError> {
        self.run_ok(&["rmi", image])?;
        Ok(())
    }

    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        // SC25 C3: `docker create` is the right primitive for the
        // separated create/start lifecycle (`start_vm` will boot it).
        // The SC10 launcher used `docker run --detach` which collapses
        // both steps; the orchestrator version keeps them split so the
        // trait contract holds (`create_vm` returns a non-started VM).
        let mut args: Vec<String> = vec!["create".to_string()];

        if let Some(name) = opts.name {
            args.push("--name".to_string());
            args.push(name.to_string());
        }

        for mount in &opts.mounts {
            let mode = if mount.mode.is_writable() { "rw" } else { "ro" };
            args.push("--mount".to_string());
            args.push(format!(
                "type=bind,source={src},target={dst},readonly={ro}",
                src = mount.host_path.display(),
                dst = mount.guest_path,
                ro = !mount.mode.is_writable() && mode == "ro"
            ));
        }

        // Honour `AH_BOOTSTRAP_PAYLOAD_BASE64` from the calling
        // environment — the SC10 devcontainer launcher relies on this
        // env var being passed through verbatim.
        if let Ok(v) = std::env::var("AH_BOOTSTRAP_PAYLOAD_BASE64") {
            args.push("--env".to_string());
            args.push(format!("AH_BOOTSTRAP_PAYLOAD_BASE64={v}"));
        }

        args.push(opts.image.to_string());

        let args_ref: Vec<&str> = args.iter().map(String::as_str).collect();
        let id = self.run_ok(&args_ref)?.trim().to_string();
        if id.is_empty() {
            return Err(VmError::OperationFailed(
                "docker create returned empty id".into(),
            ));
        }
        Ok(id)
    }

    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        self.run_ok(&["start", vm.as_str()])?;
        Ok(())
    }

    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        if force {
            self.run_ok(&["kill", vm.as_str()])?;
        } else {
            self.run_ok(&["stop", vm.as_str()])?;
        }
        Ok(())
    }

    fn delete_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        let mut args: Vec<&str> = vec!["rm"];
        if force {
            args.push("-f");
        }
        args.push(vm.as_str());
        self.run_ok(&args)?;
        Ok(())
    }

    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        // `docker inspect` returns a JSON array.  Pull the first
        // element and map onto `VmInfo`.
        let raw = self.run_ok(&["inspect", vm.as_str()])?;
        #[derive(Deserialize)]
        struct Inspect {
            #[serde(rename = "Id")]
            id: String,
            #[serde(rename = "Name")]
            name: String,
            #[serde(rename = "State")]
            state: InspectState,
            #[serde(rename = "Config")]
            config: InspectConfig,
        }
        #[derive(Deserialize)]
        struct InspectState {
            #[serde(rename = "Status")]
            status: String,
        }
        #[derive(Deserialize)]
        struct InspectConfig {
            #[serde(rename = "Image")]
            image: String,
        }
        let rows: Vec<Inspect> = serde_json::from_str(&raw)
            .map_err(|e| VmError::OperationFailed(format!("parsing docker inspect output: {e}")))?;
        let row = rows.into_iter().next().ok_or_else(|| VmError::NotFound(vm.clone()))?;
        Ok(VmInfo {
            id: row.id,
            name: row.name.trim_start_matches('/').to_string(),
            state: parse_docker_status(&row.state.status),
            arch: None,
            os: Some(if row.config.image.starts_with("windows") {
                "windows".into()
            } else {
                "linux".into()
            }),
            ssh_endpoint: None,
        })
    }

    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        let raw = self.run_ok(&["ps", "-a", "--format", "json"])?;
        Ok(parse_ps_output(&raw).into_iter().map(row_to_vm_info).collect())
    }

    fn vm_image(&self, vm: &VmId) -> Result<Option<String>, VmError> {
        let raw = self.run_ok(&["inspect", vm.as_str()])?;
        #[derive(Deserialize)]
        struct Inspect {
            #[serde(rename = "Config")]
            config: InspectConfig,
        }
        #[derive(Deserialize)]
        struct InspectConfig {
            #[serde(rename = "Image")]
            image: String,
        }
        let rows: Vec<Inspect> = serde_json::from_str(&raw)
            .map_err(|e| VmError::OperationFailed(format!("parsing docker inspect output: {e}")))?;
        Ok(rows.into_iter().next().map(|row| row.config.image))
    }

    fn exec(&self, vm: &VmId, cmd: &[&str], opts: &ExecOptions) -> Result<ExecResult, VmError> {
        let mut args: Vec<String> = vec!["exec".to_string()];
        if let Some(user) = opts.user {
            args.push("--user".to_string());
            args.push(user.to_string());
        }
        if let Some(cwd) = opts.cwd {
            args.push("--workdir".to_string());
            args.push(cwd.to_string());
        }
        for (k, v) in &opts.env {
            args.push("--env".to_string());
            args.push(format!("{k}={v}"));
        }
        args.push(vm.clone());
        for piece in cmd {
            args.push((*piece).to_string());
        }
        let args_ref: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.run(&args_ref)?;
        Ok(ExecResult {
            exit_code: out.status.code().unwrap_or(-1),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }

    fn copy_to_vm(&self, vm: &VmId, host_path: &Path, guest_path: &str) -> Result<(), VmError> {
        let dst = format!("{}:{guest_path}", vm);
        self.run_ok(&["cp", &host_path.display().to_string(), &dst])?;
        Ok(())
    }

    fn copy_from_vm(&self, vm: &VmId, guest_path: &str, host_path: &Path) -> Result<(), VmError> {
        let src = format!("{}:{guest_path}", vm);
        self.run_ok(&["cp", &src, &host_path.display().to_string()])?;
        Ok(())
    }

    fn ssh_endpoint(&self, _vm: &VmId) -> Result<SshEndpoint, VmError> {
        // Containers don't have a native SSH endpoint; callers should
        // use `exec` or `copy_*` instead.
        Err(VmError::NotAvailable("docker:ssh_endpoint"))
    }

    fn tag_image(&self, image: &str, tag: &str) -> Result<(), VmError> {
        self.run_ok(&["tag", image, tag])?;
        Ok(())
    }

    fn image_digest(&self, image: &str) -> Result<String, VmError> {
        let args = ["inspect", "--format", "{{.Id}}", image];
        let output = self.run(&args)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            if docker_inspect_reports_missing_image(&stderr) {
                return Err(VmError::NotFound(image.to_string()));
            }
            return Err(VmError::OperationFailed(format!(
                "{} {:?} failed (status: {}): {stderr}",
                self.runtime_bin, args, output.status
            )));
        }
        let raw = String::from_utf8_lossy(&output.stdout);
        let trimmed = raw.trim().to_string();
        if trimmed.is_empty() {
            return Err(VmError::NotFound(image.to_string()));
        }
        Ok(trimmed)
    }

    fn image_created_at(&self, image: &str) -> Result<chrono::DateTime<chrono::Utc>, VmError> {
        let raw = self.run_ok(&["inspect", "--format", "{{.Created}}", image])?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(VmError::NotFound(image.to_string()));
        }
        let parsed = chrono::DateTime::parse_from_rfc3339(trimmed)
            .map_err(|e| VmError::OperationFailed(format!("parsing created timestamp: {e}")))?;
        Ok(parsed.with_timezone(&chrono::Utc))
    }

    fn image_size(&self, image: &str) -> Result<VmImageSize, VmError> {
        let raw = self.run_ok(&["inspect", "--format", "{{.Size}} {{.VirtualSize}}", image])?;
        let mut parts = raw.split_whitespace();
        let size = VmImageSize {
            actual_bytes: parse_docker_size_field(parts.next()),
            logical_bytes: parse_docker_size_field(parts.next()),
        };
        if size.is_empty() {
            return Err(VmError::NotAvailable("docker:image_size"));
        }
        Ok(size)
    }
}

fn docker_inspect_reports_missing_image(stderr: &str) -> bool {
    let stderr = stderr.to_ascii_lowercase();
    stderr.contains("no such image")
        || stderr.contains("no such object")
        || stderr.contains("image not known")
}

fn parse_docker_size_field(raw: Option<&str>) -> Option<u64> {
    let raw = raw?;
    if raw.is_empty() || raw == "<no" || raw == "<no value>" {
        return None;
    }
    raw.parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn parses_running_status() {
        assert_eq!(parse_docker_status("running"), VmState::Running);
        assert_eq!(parse_docker_status("Up 12 minutes"), VmState::Running);
        assert_eq!(
            parse_docker_status("Exited (0) 3 minutes ago"),
            VmState::Stopped
        );
        assert_eq!(parse_docker_status("Created"), VmState::Stopped);
        assert_eq!(parse_docker_status("Paused"), VmState::Paused);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parses_ps_array() {
        let raw =
            r#"[{"ID":"abc","Names":"a","State":"running","Status":"Up 1s","Image":"alpine"}]"#;
        let rows = parse_ps_output(raw);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "abc");
        assert_eq!(rows[0].state, "running");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parses_ps_ndjson() {
        let raw = "\
            {\"ID\":\"a\",\"Names\":\"alpha\",\"State\":\"running\",\"Status\":\"Up 1s\",\"Image\":\"alpine\"}\n\
            {\"ID\":\"b\",\"Names\":\"beta\",\"State\":\"exited\",\"Status\":\"Exited (0) 3m ago\",\"Image\":\"ubuntu\"}\n\
        ";
        let rows = parse_ps_output(raw);
        assert_eq!(rows.len(), 2);
        assert_eq!(
            row_to_vm_info(rows.into_iter().next().unwrap()).state,
            VmState::Running
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn row_to_vm_info_strips_leading_slash() {
        let row = DockerPsRow {
            id: "1234".into(),
            names: "/the-container".into(),
            state: "running".into(),
            status: "Up 5s".into(),
            image: "alpine".into(),
        };
        let info = row_to_vm_info(row);
        assert_eq!(info.name, "the-container");
        assert_eq!(info.state, VmState::Running);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn with_runtime_pins_binary() {
        let orch = DockerOrchestrator::with_runtime("podman");
        assert_eq!(orch.runtime_bin(), "podman");
        assert_eq!(orch.id(), "docker");
        assert_eq!(orch.name(), "Docker");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn classifies_missing_images_without_hiding_daemon_failures() {
        let log_dir = tempfile::tempdir().expect("create unique docker classification log dir");
        let log_path = log_dir.path().join("docker-image-error-classification.log");
        let cases = [
            ("Error: No such image: project:missing", true),
            ("Error: No such object: sha256:missing", true),
            ("Error: project:missing: image not known", true),
            (
                "Cannot connect to the Docker daemon at unix:///run/docker.sock",
                false,
            ),
            ("request canceled while waiting for connection", false),
        ];
        std::fs::write(
            &log_path,
            cases
                .iter()
                .map(|(diagnostic, expected)| format!("{expected}\t{diagnostic}"))
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .expect("write docker classification test log");

        for (diagnostic, expected) in cases {
            assert_eq!(
                docker_inspect_reports_missing_image(diagnostic),
                expected,
                "unexpected classification for {diagnostic:?}; log={}",
                log_path.display()
            );
        }
    }
}
