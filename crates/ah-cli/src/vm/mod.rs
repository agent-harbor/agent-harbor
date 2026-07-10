// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI commands for virtual machine management.
//!
//! This module implements the `ah vm` subcommand group, providing commands to
//! list, start, stop, and delete virtual machines across all available
//! orchestrator backends (Lima, QEMU/KVM, Hyper-V, Docker-compatible
//! containers).
//!
//! ## Design for testability
//!
//! All command handlers accept orchestrators as parameters rather than creating
//! them internally. This allows tests to inject [`ah_vm::mock::MockVmOrchestrator`]
//! instances for in-memory testing without any real hypervisor.
//!
//! The public entry point [`VmArgs::run`] creates real orchestrators via
//! [`resolve_orchestrators`] and delegates to the handler functions. Tests call
//! the handler functions directly with mock orchestrators.
//!
//! ## Example usage
//!
//! ```sh
//! # List all VMs across all available orchestrators
//! ah vm list
//!
//! # List VMs with JSON output
//! ah vm list --json
//!
//! # List VMs from a specific orchestrator
//! ah vm list --orchestrator lima
//!
//! # Start a VM
//! ah vm start my-vm
//!
//! # Stop a VM (graceful)
//! ah vm stop my-vm
//!
//! # Stop a VM (forceful)
//! ah vm stop my-vm --force
//!
//! # Delete a VM
//! ah vm delete my-vm
//!
//! # Delete a running VM (force-stop first)
//! ah vm delete my-vm --force
//! ```

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_vm::VmOrchestrator;
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use ratatui::style::{Color, Style};
use serde_json::json;
use tracing::debug;

use crate::table_utils::{GridTable, StyledCell};

pub mod recipe;

// ---------------------------------------------------------------------------
// CLI argument types
// ---------------------------------------------------------------------------

/// VM management commands.
///
/// Provides subcommands for listing, starting, stopping, and deleting virtual
/// machines across all available orchestrator backends.
#[derive(Debug, Clone, Args)]
pub struct VmArgs {
    /// Select which orchestrator backend to use.
    ///
    /// When set to "auto" (the default), all orchestrators available on the
    /// current platform are queried. Specify a concrete backend name
    /// (e.g. "lima", "qemu", "hyperv", "docker") to restrict operations to
    /// that single orchestrator.
    #[arg(long, default_value = "auto", global = true)]
    pub orchestrator: String,

    /// Output results in JSON format instead of a table.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: VmCommands,
}

/// Available VM subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum VmCommands {
    /// List all VMs across orchestrators
    List(VmListArgs),

    /// Start a stopped VM
    Start(VmStartArgs),

    /// Stop a running VM
    Stop(VmStopArgs),

    /// Delete a VM and its resources
    Delete(VmDeleteArgs),

    /// Watch a parent process and delete a temporary VM after it exits.
    #[command(hide = true)]
    CleanupWatchdog(VmCleanupWatchdogArgs),

    /// Manage VM snapshots (M30: create / restore / list).
    Snapshot(VmSnapshotArgs),

    /// Execute a project VM recipe to build a Layer-3 image (SC4).
    Build(recipe::VmBuildArgs),

    /// Re-build a project image, bypassing the cache (SC4).
    Rebuild(recipe::VmRebuildArgs),

    /// Boot an image, SSH in for debugging, shut down on exit (SC4).
    Shell(recipe::VmShellArgs),

    /// Sideload a prebuilt artifact into the local image store (SC4).
    Import(recipe::VmImportArgs),

    /// Apply the recipe's retention policy to local images (SC4).
    Gc(recipe::VmGcArgs),

    /// Repoint a rolling tag alias to a specific image (SC4).
    Promote(recipe::VmPromoteArgs),

    /// Print recipe provenance, cache key, and base lineage (SC4).
    Inspect(recipe::VmInspectArgs),

    /// Materialize a per-commit starting point from a project VM or
    /// devcontainer recipe.
    ///
    /// Clean mode checks out the requested ref inside the target
    /// environment. Dirty mode materializes that same clean baseline first,
    /// then applies an ah-workspace-delta payload inside the target
    /// environment.
    StartingPoint(recipe::VmStartingPointArgs),
}

/// Arguments for `ah vm list`.
#[derive(Debug, Clone, Args)]
pub struct VmListArgs {
    // No additional arguments beyond the global ones (--orchestrator, --json).
}

/// Arguments for `ah vm start`.
#[derive(Debug, Clone, Args)]
pub struct VmStartArgs {
    /// Name or ID of the VM to start.
    pub vm: String,
}

/// Arguments for `ah vm stop`.
#[derive(Debug, Clone, Args)]
pub struct VmStopArgs {
    /// Name or ID of the VM to stop.
    pub vm: String,

    /// Force-stop the VM (immediate poweroff, equivalent to pulling the power
    /// cord). Without this flag, a graceful ACPI shutdown is attempted.
    #[arg(long)]
    pub force: bool,
}

/// Arguments for `ah vm delete`.
#[derive(Debug, Clone, Args)]
pub struct VmDeleteArgs {
    /// Name or ID of the VM to delete.
    pub vm: String,

    /// Force-delete a running VM (stops it first). Without this flag,
    /// attempting to delete a running VM is an error.
    #[arg(long)]
    pub force: bool,
}

/// Arguments for the hidden temporary-VM cleanup watchdog.
#[derive(Debug, Clone, Args)]
pub struct VmCleanupWatchdogArgs {
    /// Name or ID of the temporary VM to delete.
    pub vm: String,

    /// Parent process PID to monitor.
    #[arg(long)]
    pub parent_pid: u32,

    /// Poll interval in milliseconds.
    #[arg(long, default_value = "1000")]
    pub poll_interval_ms: u64,

    /// Sentinel file that cancels the watchdog during normal teardown.
    #[arg(long)]
    pub cancel_file: Option<PathBuf>,
}

/// Arguments for `ah vm snapshot` (M30).
///
/// Provides cross-backend snapshot/restore parity per the Multi-OS VM
/// Automation campaign milestone M30. Each backend interprets the operation
/// according to its capability:
///
/// - Tart / UTM   : `clone <vm> <vm>-snap-<name>`
/// - libvirt/QEMU : `qemu-img snapshot -c <name>` (cold)
/// - Hyper-V      : `Checkpoint-VM`
/// - Lima         : reset-to-template record (file in `~/.cache/ah-vm/`)
/// - WSL          : `wsl --export <distro> <name>.tar`
#[derive(Debug, Clone, Args)]
pub struct VmSnapshotArgs {
    #[command(subcommand)]
    pub action: VmSnapshotAction,
}

/// Snapshot sub-actions.
#[derive(Debug, Clone, Subcommand)]
pub enum VmSnapshotAction {
    /// Take a named snapshot of the given VM.
    Create(VmSnapshotCreateArgs),
    /// Restore the given VM from a previously taken snapshot.
    Restore(VmSnapshotRestoreArgs),
    /// List snapshots for the given VM.
    List(VmSnapshotListArgs),
}

/// Arguments for `ah vm snapshot create <vm> <name>`.
#[derive(Debug, Clone, Args)]
pub struct VmSnapshotCreateArgs {
    /// Name or ID of the VM to snapshot.
    pub vm: String,
    /// Snapshot label.
    pub name: String,
}

/// Arguments for `ah vm snapshot restore <vm> <name>`.
#[derive(Debug, Clone, Args)]
pub struct VmSnapshotRestoreArgs {
    /// Name or ID of the VM to restore.
    pub vm: String,
    /// Snapshot label.
    pub name: String,
}

/// Arguments for `ah vm snapshot list <vm>`.
#[derive(Debug, Clone, Args)]
pub struct VmSnapshotListArgs {
    /// Name or ID of the VM whose snapshots to list.
    pub vm: String,
}

// ---------------------------------------------------------------------------
// Orchestrator resolution
// ---------------------------------------------------------------------------

type OrchestratorCtor = fn() -> Result<Box<dyn VmOrchestrator>, ah_vm::VmError>;

struct LocalOrchestratorSpec {
    id: &'static str,
    ctor: OrchestratorCtor,
}

fn new_tart_orchestrator() -> Result<Box<dyn VmOrchestrator>, ah_vm::VmError> {
    Ok(Box::new(
        ah_vm::backends::tart::TartOrchestrator::new_macos()?,
    ))
}

fn new_lima_orchestrator() -> Result<Box<dyn VmOrchestrator>, ah_vm::VmError> {
    Ok(Box::new(ah_vm::backends::lima::LimaOrchestrator::new()?))
}

fn new_qemu_orchestrator() -> Result<Box<dyn VmOrchestrator>, ah_vm::VmError> {
    Ok(Box::new(
        ah_vm::backends::qemu_kvm::QemuKvmOrchestrator::new()?,
    ))
}

fn new_hyperv_orchestrator() -> Result<Box<dyn VmOrchestrator>, ah_vm::VmError> {
    Ok(Box::new(ah_vm::backends::hyperv::HyperVOrchestrator::new()?))
}

fn new_docker_orchestrator() -> Result<Box<dyn VmOrchestrator>, ah_vm::VmError> {
    ah_vm::backends::docker::DockerOrchestrator::detect()
        .map(|orch| Box::new(orch) as Box<dyn VmOrchestrator>)
        .ok_or(ah_vm::VmError::NotAvailable(
            "docker/podman/nerdctl not found in PATH",
        ))
}

fn local_orchestrator_specs() -> &'static [LocalOrchestratorSpec] {
    &[
        LocalOrchestratorSpec {
            id: "tart",
            ctor: new_tart_orchestrator,
        },
        LocalOrchestratorSpec {
            id: "lima",
            ctor: new_lima_orchestrator,
        },
        LocalOrchestratorSpec {
            id: "qemu",
            ctor: new_qemu_orchestrator,
        },
        LocalOrchestratorSpec {
            id: "hyperv",
            ctor: new_hyperv_orchestrator,
        },
        LocalOrchestratorSpec {
            id: "docker",
            ctor: new_docker_orchestrator,
        },
    ]
}

/// Build a list of available orchestrators based on the `--orchestrator` flag.
///
/// When `orchestrator_flag` is `"auto"`, all backends that report
/// [`VmOrchestrator::is_available`] on the current platform are returned.
/// When a specific backend name is given (e.g. `"lima"`), only that one
/// backend is returned (if it is available).
///
/// # Errors
///
/// Returns an error if a specific orchestrator is requested but is not
/// available, or if no orchestrators are available in auto mode.
pub fn resolve_orchestrators(orchestrator_flag: &str) -> Result<Vec<Box<dyn VmOrchestrator>>> {
    if orchestrator_flag == "auto" {
        let mut orchestrators: Vec<Box<dyn VmOrchestrator>> = Vec::new();

        // Try all known local backends. Construction itself may fail
        // (e.g. the backend binary is not in PATH), which we treat the
        // same as "not available" in auto mode.
        for spec in local_orchestrator_specs() {
            match (spec.ctor)() {
                Ok(candidate) if candidate.is_available() => {
                    debug!(
                        orchestrator_id = candidate.id(),
                        "auto-detected available orchestrator"
                    );
                    orchestrators.push(candidate);
                }
                Ok(candidate) => {
                    debug!(
                        orchestrator_id = candidate.id(),
                        "orchestrator constructed but not available"
                    );
                }
                Err(e) => {
                    debug!(error = %e, "orchestrator construction failed, skipping");
                }
            }
        }

        if orchestrators.is_empty() {
            bail!(
                "No VM orchestrators are available on this system. \
                 Install one of: Docker/Podman/nerdctl, Lima (macOS), QEMU/KVM (Linux), or Hyper-V (Windows)."
            );
        }

        Ok(orchestrators)
    } else {
        // User specified a concrete orchestrator name.
        let orchestrator: Box<dyn VmOrchestrator> = if let Some(spec) =
            local_orchestrator_specs().iter().find(|spec| spec.id == orchestrator_flag)
        {
            (spec.ctor)()
                .with_context(|| format!("Failed to initialize {} orchestrator", spec.id))?
        } else {
            match orchestrator_flag {
                // SC13 — cloud orchestrators.
                "aws-ec2" => Box::new(
                    ah_cloud_vm::aws::AwsEc2Orchestrator::from_default_chain()
                        .context("Failed to initialize AWS EC2 orchestrator")?,
                ),
                "gcp-compute" => {
                    let project = std::env::var("GOOGLE_CLOUD_PROJECT")
                        .or_else(|_| std::env::var("GCP_PROJECT"))
                        .context("GOOGLE_CLOUD_PROJECT or GCP_PROJECT not set")?;
                    let zone =
                        std::env::var("GCP_ZONE").unwrap_or_else(|_| "us-central1-a".to_string());
                    Box::new(ah_cloud_vm::gcp::GcpComputeOrchestrator::from_project_zone(
                        project, zone,
                    ))
                }
                "hetzner-cloud" => {
                    let tok = std::env::var("HCLOUD_TOKEN").context("HCLOUD_TOKEN not set")?;
                    let loc =
                        std::env::var("HCLOUD_LOCATION").unwrap_or_else(|_| "fsn1".to_string());
                    Box::new(ah_cloud_vm::hetzner::HetznerCloudOrchestrator::new(
                        tok, loc,
                    ))
                }
                "digitalocean" => {
                    let tok = std::env::var("DIGITALOCEAN_TOKEN")
                        .or_else(|_| std::env::var("DO_TOKEN"))
                        .context("DIGITALOCEAN_TOKEN or DO_TOKEN not set")?;
                    let region = std::env::var("DO_REGION").unwrap_or_else(|_| "nyc3".to_string());
                    Box::new(ah_cloud_vm::digitalocean::DigitalOceanOrchestrator::new(
                        tok, region,
                    ))
                }
                // Azure / OCI / OVH / OpenStack: registered in
                // `create_vm_orchestrator` (the `ah agent start` path) but
                // require richer config than `ah vm` exposes today.
                other => bail!(
                    "Unknown orchestrator '{}'. Valid options: auto, tart, lima, qemu, hyperv, docker, \
                         aws-ec2, gcp-compute, hetzner-cloud, digitalocean. \
                         azure-vm / oci-compute / ovh-cloud / openstack are registered for the \
                         `ah agent start --sandbox vm --vm-orchestrator <id>` path.",
                    other
                ),
            }
        };

        if !orchestrator.is_available() {
            bail!(
                "Orchestrator '{}' ({}) is not available on this system",
                orchestrator_flag,
                orchestrator.name()
            );
        }

        Ok(vec![orchestrator])
    }
}

// ---------------------------------------------------------------------------
// Production entry point
// ---------------------------------------------------------------------------

impl VmArgs {
    /// Dispatch to the appropriate subcommand using real orchestrators.
    ///
    /// This is the production entry point called from `main.rs`. It resolves
    /// orchestrators based on the `--orchestrator` flag and delegates to the
    /// testable handler functions.
    pub fn run(self) -> Result<()> {
        let orchestrators = resolve_orchestrators(&self.orchestrator)?;
        let orch_refs: Vec<&dyn VmOrchestrator> =
            orchestrators.iter().map(|o| o.as_ref()).collect();

        match self.command {
            VmCommands::List(_) => {
                let output = run_vm_list(&orch_refs, self.json)?;
                print!("{output}");
            }
            VmCommands::Start(args) => {
                let output = run_vm_start(&orch_refs, &args.vm)?;
                print!("{output}");
            }
            VmCommands::Stop(args) => {
                let output = run_vm_stop(&orch_refs, &args.vm, args.force)?;
                print!("{output}");
            }
            VmCommands::Delete(args) => {
                let output = run_vm_delete(&orch_refs, &args.vm, args.force)?;
                print!("{output}");
            }
            VmCommands::CleanupWatchdog(args) => {
                let output = run_vm_cleanup_watchdog(
                    &orch_refs,
                    &args.vm,
                    args.parent_pid,
                    Duration::from_millis(args.poll_interval_ms),
                    args.cancel_file.as_deref(),
                    process_is_alive,
                )?;
                print!("{output}");
            }
            VmCommands::Snapshot(args) => {
                let output = run_vm_snapshot(&orch_refs, args.action, self.json)?;
                print!("{output}");
            }
            VmCommands::Build(args) => {
                let primary = pick_primary_for_recipe(&orchestrators, args.backend.as_deref())?;
                let output = recipe::run_vm_build(primary, &args, None, self.json)?;
                print!("{output}");
            }
            VmCommands::Rebuild(args) => {
                let primary = pick_primary_for_recipe(&orchestrators, args.backend.as_deref())?;
                let output = recipe::run_vm_rebuild(primary, &args, None, self.json)?;
                print!("{output}");
            }
            VmCommands::Shell(args) => {
                let primary = pick_primary_for_recipe(&orchestrators, None)?;
                let output = recipe::run_vm_shell(primary, &args)?;
                print!("{output}");
            }
            VmCommands::Import(args) => {
                let primary = pick_primary_for_recipe(&orchestrators, args.backend.as_deref())?;
                let output = recipe::run_vm_import(primary, &args)?;
                print!("{output}");
            }
            VmCommands::Gc(args) => {
                let output = recipe::run_vm_gc_with_format(&orch_refs, &args, self.json)?;
                print!("{output}");
            }
            VmCommands::Promote(args) => {
                let output = recipe::run_vm_promote(&orch_refs, &args)?;
                print!("{output}");
            }
            VmCommands::Inspect(args) => {
                let output = recipe::run_vm_inspect(&orch_refs, &args)?;
                print!("{output}");
            }
            VmCommands::StartingPoint(args) => {
                let primary = pick_primary_for_recipe(&orchestrators, args.backend.as_deref())?;
                let output = recipe::run_vm_starting_point(primary, &args, None, self.json)?;
                print!("{output}");
            }
        }

        Ok(())
    }
}

/// Pick the orchestrator that the recipe driver should target. When the
/// user passed `--backend`, look it up by id; otherwise pick the first
/// available one.
fn pick_primary_for_recipe(
    orchestrators: &[Box<dyn VmOrchestrator>],
    requested_backend: Option<&str>,
) -> Result<Arc<dyn VmOrchestrator>> {
    let id = select_primary_for_recipe(orchestrators, requested_backend)?;

    // Re-construct the same backend so we can wrap it in `Arc<dyn>`. The
    // resolve_orchestrators path returns `Box<dyn>` which doesn't support
    // safe `Arc` conversion without reallocating. For SC4 the recipe path
    // only exercises Tart in production; everywhere else we surface a
    // clear `NotAvailable` error from the driver.
    //
    // The Tart backend's `id()` is `"tart-macos"` (or `"tart-linux-arm"`),
    // not the spec-level family name `"tart"`. Match on the prefix so the
    // recipe driver works whichever guest variant the auto-detect picked.
    let arc: Arc<dyn VmOrchestrator> = match id {
        "tart" | "tart-macos" | "tart-linux-arm" => Arc::new(
            ah_vm::backends::tart::TartOrchestrator::new_macos()
                .context("re-init tart orchestrator")?,
        ),
        "lima" => Arc::new(
            ah_vm::backends::lima::LimaOrchestrator::new().context("re-init lima orchestrator")?,
        ),
        "qemu" => Arc::new(
            ah_vm::backends::qemu_kvm::QemuKvmOrchestrator::new()
                .context("re-init qemu orchestrator")?,
        ),
        "hyperv" => Arc::new(
            ah_vm::backends::hyperv::HyperVOrchestrator::new()
                .context("re-init hyperv orchestrator")?,
        ),
        "docker" => Arc::new(
            ah_vm::backends::docker::DockerOrchestrator::detect()
                .context("re-init docker orchestrator")?,
        ),
        // SC13: cloud orchestrators. Construct from env per the
        // CredentialSource::Auto chain in `agent::start::create_vm_orchestrator`.
        "aws-ec2" => Arc::new(
            ah_cloud_vm::aws::AwsEc2Orchestrator::from_default_chain()
                .context("re-init aws-ec2 orchestrator")?,
        ),
        "gcp-compute" => {
            let project = std::env::var("GOOGLE_CLOUD_PROJECT")
                .or_else(|_| std::env::var("GCP_PROJECT"))
                .context("GOOGLE_CLOUD_PROJECT or GCP_PROJECT not set")?;
            let zone = std::env::var("GCP_ZONE").unwrap_or_else(|_| "us-central1-a".to_string());
            Arc::new(ah_cloud_vm::gcp::GcpComputeOrchestrator::from_project_zone(
                project, zone,
            ))
        }
        "hetzner-cloud" => {
            let tok = std::env::var("HCLOUD_TOKEN").context("HCLOUD_TOKEN not set")?;
            let loc = std::env::var("HCLOUD_LOCATION").unwrap_or_else(|_| "fsn1".to_string());
            Arc::new(ah_cloud_vm::hetzner::HetznerCloudOrchestrator::new(
                tok, loc,
            ))
        }
        "digitalocean" => {
            let tok = std::env::var("DIGITALOCEAN_TOKEN")
                .or_else(|_| std::env::var("DO_TOKEN"))
                .context("DIGITALOCEAN_TOKEN or DO_TOKEN not set")?;
            let region = std::env::var("DO_REGION").unwrap_or_else(|_| "nyc3".to_string());
            Arc::new(ah_cloud_vm::digitalocean::DigitalOceanOrchestrator::new(
                tok, region,
            ))
        }
        // Azure / OCI / OVH / OpenStack share the env-var pattern but
        // need richer config than this thin helper provides; the
        // recipe driver doesn't currently exercise them and we'd rather
        // surface a clear error than silently mis-configure.
        "azure-vm" | "oci-compute" | "ovh-cloud" | "openstack" => {
            bail!(
                "backend '{id}' is registered but the recipe driver path \
                 requires explicit configuration; use `ah agent start \
                 --sandbox vm --vm-orchestrator {id}` instead"
            )
        }
        other => bail!("backend '{other}' not yet supported for SC4 recipe-driven commands"),
    };
    Ok(arc)
}

fn select_primary_for_recipe(
    orchestrators: &[Box<dyn VmOrchestrator>],
    requested_backend: Option<&str>,
) -> Result<&'static str> {
    let target = match requested_backend {
        Some(name) => orchestrators
            .iter()
            .find(|o| o.id() == name)
            .ok_or_else(|| anyhow::anyhow!("requested backend '{name}' not available"))?,
        None => orchestrators
            .first()
            .ok_or_else(|| anyhow::anyhow!("no orchestrators available"))?,
    };
    Ok(target.id())
}

// ---------------------------------------------------------------------------
// Testable command handlers
// ---------------------------------------------------------------------------

/// Extended VM info that includes the orchestrator identifier.
///
/// When aggregating VMs across multiple orchestrators, each VM needs to be
/// tagged with the orchestrator that manages it so the user can distinguish
/// between VMs with the same name on different backends.
#[derive(Debug, Clone, serde::Serialize)]
pub struct VmInfoWithOrchestrator {
    /// The VM's opaque identifier.
    pub id: String,
    /// Human-readable VM name.
    pub name: String,
    /// Current lifecycle state (e.g. "running", "stopped").
    pub state: String,
    /// Machine-friendly identifier of the managing orchestrator (e.g. "lima").
    pub orchestrator: &'static str,
}

/// List VMs across all provided orchestrators and format the output.
///
/// When `json` is `true`, returns a JSON array of [`VmInfoWithOrchestrator`]
/// objects. Otherwise, returns a human-readable table with columns:
/// ID, NAME, STATE, ORCHESTRATOR.
///
/// # Errors
///
/// Propagates errors from individual orchestrators. If any orchestrator
/// fails to list VMs, the error is returned immediately. Consider wrapping
/// in `Result` collection if partial results are desired in the future.
pub fn run_vm_list(orchestrators: &[&dyn VmOrchestrator], json: bool) -> Result<String> {
    let mut all_vms: Vec<VmInfoWithOrchestrator> = Vec::new();

    for orch in orchestrators {
        let vms = orch
            .list_vms()
            .with_context(|| format!("Failed to list VMs from orchestrator '{}'", orch.id()))?;

        for vm in vms {
            all_vms.push(VmInfoWithOrchestrator {
                id: vm.id,
                name: vm.name,
                state: vm.state.to_string(),
                orchestrator: orch.id(),
            });
        }
    }

    if json {
        format_vm_list_json(&all_vms)
    } else {
        Ok(format_vm_list_table(&all_vms))
    }
}

/// Start a VM identified by name or ID.
///
/// Searches all provided orchestrators for a VM matching `vm_name_or_id`
/// (by ID first, then by name). Once found, starts the VM and returns a
/// success message.
///
/// # Errors
///
/// - Returns an error if the VM is not found in any orchestrator.
/// - Propagates errors from the orchestrator's `start_vm` method.
pub fn run_vm_start(orchestrators: &[&dyn VmOrchestrator], vm_name_or_id: &str) -> Result<String> {
    let (orch, vm_id) = find_vm(orchestrators, vm_name_or_id)?;

    orch.start_vm(&vm_id)
        .with_context(|| format!("Failed to start VM '{}' on {}", vm_name_or_id, orch.name()))?;

    Ok(format!(
        "VM '{}' started successfully (orchestrator: {})\n",
        vm_name_or_id,
        orch.name()
    ))
}

/// Stop a VM identified by name or ID.
///
/// Searches all provided orchestrators for a VM matching `vm_name_or_id`,
/// then stops it. When `force` is `true`, the VM is immediately terminated;
/// otherwise a graceful ACPI shutdown is attempted.
///
/// # Errors
///
/// - Returns an error if the VM is not found in any orchestrator.
/// - Propagates errors from the orchestrator's `stop_vm` method.
pub fn run_vm_stop(
    orchestrators: &[&dyn VmOrchestrator],
    vm_name_or_id: &str,
    force: bool,
) -> Result<String> {
    let (orch, vm_id) = find_vm(orchestrators, vm_name_or_id)?;

    orch.stop_vm(&vm_id, force)
        .with_context(|| format!("Failed to stop VM '{}' on {}", vm_name_or_id, orch.name()))?;

    let mode = if force { "force-stopped" } else { "stopped" };
    Ok(format!(
        "VM '{}' {} successfully (orchestrator: {})\n",
        vm_name_or_id,
        mode,
        orch.name()
    ))
}

/// Delete a VM identified by name or ID.
///
/// Searches all provided orchestrators for a VM matching `vm_name_or_id`,
/// then deletes it along with all associated resources. When `force` is
/// `true`, a running VM is stopped first; otherwise attempting to delete
/// a running VM is an error.
///
/// # Errors
///
/// - Returns an error if the VM is not found in any orchestrator.
/// - Propagates errors from the orchestrator's `delete_vm` method.
pub fn run_vm_delete(
    orchestrators: &[&dyn VmOrchestrator],
    vm_name_or_id: &str,
    force: bool,
) -> Result<String> {
    let (orch, vm_id) = find_vm(orchestrators, vm_name_or_id)?;

    orch.delete_vm(&vm_id, force)
        .with_context(|| format!("Failed to delete VM '{}' on {}", vm_name_or_id, orch.name()))?;

    Ok(format!(
        "VM '{}' deleted successfully (orchestrator: {})\n",
        vm_name_or_id,
        orch.name()
    ))
}

/// Watch `parent_pid` and force-delete `vm_name_or_id` once the parent exits.
///
/// This is used as a crash/SIGTERM backstop for temporary VM-backed agent
/// sessions. Normal session cleanup may delete the VM first; in that case the
/// watchdog exits successfully after observing that the VM is already absent.
pub fn run_vm_cleanup_watchdog<F>(
    orchestrators: &[&dyn VmOrchestrator],
    vm_name_or_id: &str,
    parent_pid: u32,
    poll_interval: Duration,
    cancel_file: Option<&Path>,
    mut parent_alive: F,
) -> Result<String>
where
    F: FnMut(u32) -> bool,
{
    while parent_alive(parent_pid) {
        if cleanup_watchdog_cancelled_after_vm_absent(orchestrators, vm_name_or_id, cancel_file)? {
            return Ok(format!(
                "VM cleanup watchdog for '{vm_name_or_id}' cancelled before parent {parent_pid} exited\n"
            ));
        }
        std::thread::sleep(poll_interval);
    }
    if cleanup_watchdog_cancelled_after_vm_absent(orchestrators, vm_name_or_id, cancel_file)? {
        return Ok(format!(
            "VM cleanup watchdog for '{vm_name_or_id}' cancelled after parent {parent_pid} exited\n"
        ));
    }

    let Some((orch, vm_id)) = find_vm_optional(orchestrators, vm_name_or_id)? else {
        return Ok(format!(
            "VM '{vm_name_or_id}' already absent after parent {parent_pid} exited\n"
        ));
    };

    orch.delete_vm(&vm_id, true).with_context(|| {
        format!(
            "Failed to delete temporary VM '{}' on {} after parent {} exited",
            vm_name_or_id,
            orch.name(),
            parent_pid
        )
    })?;

    Ok(format!(
        "VM '{}' deleted after parent {} exited (orchestrator: {})\n",
        vm_name_or_id,
        parent_pid,
        orch.name()
    ))
}

fn cleanup_watchdog_cancelled_after_vm_absent(
    orchestrators: &[&dyn VmOrchestrator],
    vm_name_or_id: &str,
    cancel_file: Option<&Path>,
) -> Result<bool> {
    let Some(path) = cancel_file else {
        return Ok(false);
    };
    if !path.exists() {
        return Ok(false);
    }

    // The sentinel marks that normal teardown has completed. Do not let a
    // stale or forged file become authority to keep a temporary VM alive.
    if find_vm_optional(orchestrators, vm_name_or_id)?.is_some() {
        let _ = fs::remove_file(path);
        tracing::warn!(
            vm = vm_name_or_id,
            cancel_file = %path.display(),
            "ignoring VM cleanup watchdog cancel sentinel because the VM still exists"
        );
        return Ok(false);
    }

    let _ = fs::remove_file(path);
    Ok(true)
}

fn process_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// M30: dispatch the `ah vm snapshot create|restore|list` subcommand to the
/// orchestrator that owns `vm`.
///
/// The result string is what the CLI prints to stdout (no trailing newline for
/// `list` so callers can pipe it). When `json` is set, `list` outputs a JSON
/// array; `create` outputs the returned opaque snapshot id as JSON; `restore`
/// outputs an empty JSON object.
pub fn run_vm_snapshot(
    orchestrators: &[&dyn VmOrchestrator],
    action: VmSnapshotAction,
    json: bool,
) -> Result<String> {
    match action {
        VmSnapshotAction::Create(args) => {
            let (orch, vm_id) = find_vm(orchestrators, &args.vm)?;
            let snap_id = orch.snapshot(&vm_id, &args.name).with_context(|| {
                format!("Failed to snapshot VM '{}' on {}", args.vm, orch.name())
            })?;
            if json {
                Ok(serde_json::to_string_pretty(&json!({
                    "id": snap_id,
                    "vm": args.vm,
                    "name": args.name,
                    "orchestrator": orch.id(),
                }))? + "\n")
            } else {
                Ok(format!(
                    "Snapshot '{}' created for VM '{}' (orchestrator: {}; id: {})\n",
                    args.name,
                    args.vm,
                    orch.name(),
                    snap_id
                ))
            }
        }
        VmSnapshotAction::Restore(args) => {
            let (orch, vm_id) = find_vm(orchestrators, &args.vm)?;
            orch.restore_snapshot(&vm_id, &args.name).with_context(|| {
                format!(
                    "Failed to restore VM '{}' from snapshot '{}' on {}",
                    args.vm,
                    args.name,
                    orch.name()
                )
            })?;
            if json {
                Ok(serde_json::to_string_pretty(&json!({
                    "vm": args.vm,
                    "name": args.name,
                    "orchestrator": orch.id(),
                }))? + "\n")
            } else {
                Ok(format!(
                    "VM '{}' restored from snapshot '{}' (orchestrator: {})\n",
                    args.vm,
                    args.name,
                    orch.name()
                ))
            }
        }
        VmSnapshotAction::List(args) => {
            let (orch, vm_id) = find_vm(orchestrators, &args.vm)?;
            let snaps = orch.list_snapshots(&vm_id).with_context(|| {
                format!(
                    "Failed to list snapshots for VM '{}' on {}",
                    args.vm,
                    orch.name()
                )
            })?;
            if json {
                Ok(serde_json::to_string_pretty(&json!({
                    "vm": args.vm,
                    "orchestrator": orch.id(),
                    "snapshots": snaps,
                    "count": snaps.len(),
                }))? + "\n")
            } else if snaps.is_empty() {
                Ok(format!(
                    "No snapshots for VM '{}' (orchestrator: {}).\n",
                    args.vm,
                    orch.name()
                ))
            } else {
                let mut s = format!(
                    "Snapshots for VM '{}' (orchestrator: {}):\n",
                    args.vm,
                    orch.name()
                );
                for snap in &snaps {
                    s.push_str("  ");
                    s.push_str(snap);
                    s.push('\n');
                }
                Ok(s)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// VM lookup helper
// ---------------------------------------------------------------------------

/// Search all orchestrators for a VM matching `vm_name_or_id`.
///
/// The search strategy:
/// 1. Try to find a VM whose **ID** exactly matches `vm_name_or_id` in each
///    orchestrator.
/// 2. If no ID match is found, try to find a VM whose **name** matches.
/// 3. If still not found, return an error listing which orchestrators were
///    searched.
///
/// Returns the orchestrator that owns the VM and the VM's canonical ID.
fn find_vm<'a>(
    orchestrators: &[&'a dyn VmOrchestrator],
    vm_name_or_id: &str,
) -> Result<(&'a dyn VmOrchestrator, String)> {
    if let Some(found) = find_vm_optional(orchestrators, vm_name_or_id)? {
        return Ok(found);
    }

    // Not found in any orchestrator.
    let searched: Vec<&str> = orchestrators.iter().map(|o| o.id()).collect();
    bail!(
        "VM '{}' not found in any orchestrator (searched: {})",
        vm_name_or_id,
        searched.join(", ")
    )
}

fn find_vm_optional<'a>(
    orchestrators: &[&'a dyn VmOrchestrator],
    vm_name_or_id: &str,
) -> Result<Option<(&'a dyn VmOrchestrator, String)>> {
    // Phase 1: Try by exact VM ID (using get_vm which looks up by ID).
    for orch in orchestrators {
        match orch.get_vm(&vm_name_or_id.to_string()) {
            Ok(_info) => {
                debug!(
                    vm_id = vm_name_or_id,
                    orchestrator = orch.id(),
                    "found VM by ID"
                );
                return Ok(Some((*orch, vm_name_or_id.to_string())));
            }
            Err(ah_vm::VmError::NotFound(_)) => continue,
            Err(e) => {
                // Propagate unexpected errors (I/O, timeout, etc.)
                return Err(e).with_context(|| {
                    format!(
                        "Error looking up VM '{}' in orchestrator '{}'",
                        vm_name_or_id,
                        orch.id()
                    )
                });
            }
        }
    }

    // Phase 2: Try by VM name (list all VMs and search by name).
    for orch in orchestrators {
        let vms = orch.list_vms().with_context(|| {
            format!(
                "Failed to list VMs from orchestrator '{}' during name lookup",
                orch.id()
            )
        })?;

        if let Some(vm) = vms.iter().find(|v| v.name == vm_name_or_id) {
            debug!(
                vm_name = vm_name_or_id,
                vm_id = %vm.id,
                orchestrator = orch.id(),
                "found VM by name"
            );
            return Ok(Some((*orch, vm.id.clone())));
        }
    }

    Ok(None)
}

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------------

/// Format the VM list as a JSON string.
///
/// Returns a JSON object with `"vms"` (array of VM objects) and `"count"`.
fn format_vm_list_json(vms: &[VmInfoWithOrchestrator]) -> Result<String> {
    let output = json!({
        "vms": vms,
        "count": vms.len(),
    });

    serde_json::to_string_pretty(&output).context("Failed to serialize VM list as JSON")
}

/// Format the VM list as a human-readable table.
///
/// Uses the [`GridTable`] utility for consistent formatting with other
/// `ah` CLI commands. Returns the table string including a trailing summary
/// line with the VM count.
fn format_vm_list_table(vms: &[VmInfoWithOrchestrator]) -> String {
    if vms.is_empty() {
        return "No VMs found.\n".to_string();
    }

    let mut table = GridTable::new().title("Virtual Machines").headers(vec![
        "ID",
        "NAME",
        "STATE",
        "ORCHESTRATOR",
    ]);

    for vm in vms {
        let state_style = state_style(&vm.state);
        table = table.row(vec![
            StyledCell::new(&vm.id),
            StyledCell::new(&vm.name),
            StyledCell::styled(&vm.state, state_style),
            StyledCell::new(vm.orchestrator),
        ]);
    }

    let mut output = table.render();
    output.push_str(&format!("Total: {} VM(s)\n", vms.len()));
    output
}

/// Return an ANSI style appropriate for the given VM state string.
///
/// - "running" -> green (the VM is healthy and active)
/// - "stopped" -> dim (the VM is inactive)
/// - "starting" -> yellow (transitional state)
/// - "paused" -> cyan (suspended but resumable)
/// - "error" -> red (needs attention)
/// - anything else -> default
fn state_style(state: &str) -> Style {
    match state {
        "running" => Style::default().fg(Color::Green),
        "stopped" => Style::default().fg(Color::Gray),
        "starting" => Style::default().fg(Color::Yellow),
        "paused" => Style::default().fg(Color::Cyan),
        "error" => Style::default().fg(Color::Red),
        _ => Style::default(),
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_vm_test_log(name: &str) -> PathBuf {
        let dir = PathBuf::from("target/test-logs/ah-cli-vm");
        fs::create_dir_all(&dir).expect("create VM test log dir");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        let path = dir.join(format!("{name}-{}-{nanos}.log", std::process::id()));
        fs::write(&path, format!("test log for {name}\n")).expect("write VM test log");
        path
    }

    /// Devcontainer recipes use the Docker-compatible backend. Keep it in the
    /// auto-detection registry so `ah vm build --backend docker` reaches the
    /// recipe driver instead of failing in CLI backend selection.
    #[test]
    fn test_local_orchestrator_registry_includes_docker() {
        let ids: Vec<&str> = local_orchestrator_specs().iter().map(|spec| spec.id).collect();
        assert!(
            ids.contains(&"docker"),
            "local orchestrator registry omitted docker: {ids:?}"
        );
    }

    /// Regression coverage for the recipe backend selector: Docker-backed
    /// devcontainer recipes must be selectable without a real Docker daemon.
    #[test]
    fn test_recipe_backend_selector_accepts_docker() {
        let orchestrators: Vec<Box<dyn VmOrchestrator>> = vec![Box::new(
            ah_vm::backends::docker::DockerOrchestrator::with_runtime("docker"),
        )];

        let selected =
            select_primary_for_recipe(&orchestrators, Some("docker")).expect("select docker");

        assert_eq!(selected, "docker");
    }

    /// Verify that [`state_style`] returns distinct styles for each known state.
    #[test]
    fn test_state_style_coverage() {
        // Each known state should produce a style with a foreground color.
        for state in ["running", "stopped", "starting", "paused", "error"] {
            let style = state_style(state);
            assert!(
                style.fg.is_some(),
                "state '{}' should have a foreground color",
                state
            );
        }

        // Unknown state should produce default (no foreground color).
        let style = state_style("unknown-state");
        assert!(
            style.fg.is_none(),
            "unknown state should have no foreground color"
        );
    }

    /// Verify that [`format_vm_list_table`] produces the empty message when
    /// no VMs are present.
    #[test]
    fn test_format_vm_list_table_empty() {
        let output = format_vm_list_table(&[]);
        assert_eq!(output, "No VMs found.\n");
    }

    /// Verify that [`format_vm_list_table`] includes all expected data.
    #[test]
    fn test_format_vm_list_table_with_data() {
        let vms = vec![
            VmInfoWithOrchestrator {
                id: "vm-1".to_string(),
                name: "test-vm".to_string(),
                state: "running".to_string(),
                orchestrator: "mock",
            },
            VmInfoWithOrchestrator {
                id: "vm-2".to_string(),
                name: "dev-vm".to_string(),
                state: "stopped".to_string(),
                orchestrator: "mock",
            },
        ];

        let output = format_vm_list_table(&vms);
        assert!(output.contains("vm-1"), "should contain VM ID");
        assert!(output.contains("test-vm"), "should contain VM name");
        assert!(output.contains("running"), "should contain state");
        assert!(output.contains("mock"), "should contain orchestrator");
        assert!(output.contains("Total: 2 VM(s)"), "should contain count");
    }

    /// Verify that [`format_vm_list_json`] produces valid JSON with the
    /// expected structure.
    #[test]
    fn test_format_vm_list_json_structure() {
        let vms = vec![VmInfoWithOrchestrator {
            id: "vm-1".to_string(),
            name: "test-vm".to_string(),
            state: "running".to_string(),
            orchestrator: "mock",
        }];

        let json_str = format_vm_list_json(&vms).expect("should serialize");
        let parsed: serde_json::Value =
            serde_json::from_str(&json_str).expect("should parse as JSON");

        assert_eq!(parsed["count"], 1);
        let vm_array = parsed["vms"].as_array().expect("vms should be an array");
        assert_eq!(vm_array.len(), 1);
        assert_eq!(vm_array[0]["id"], "vm-1");
        assert_eq!(vm_array[0]["name"], "test-vm");
        assert_eq!(vm_array[0]["state"], "running");
        assert_eq!(vm_array[0]["orchestrator"], "mock");
    }

    /// Verify that [`format_vm_list_json`] handles empty input correctly.
    #[test]
    fn test_format_vm_list_json_empty() {
        let json_str = format_vm_list_json(&[]).expect("should serialize");
        let parsed: serde_json::Value =
            serde_json::from_str(&json_str).expect("should parse as JSON");
        assert_eq!(parsed["count"], 0);
        assert!(parsed["vms"].as_array().unwrap().is_empty());
    }

    /// M30: verify the snapshot create/list/restore CLI dispatch round-trips
    /// against [`MockVmOrchestrator`].
    #[test]
    fn test_run_vm_snapshot_roundtrip_via_mock() {
        use ah_vm::VmCreateOptions;
        use ah_vm::mock::MockVmOrchestrator;

        let mock = MockVmOrchestrator::new();
        let opts = VmCreateOptions {
            name: Some("myvm"),
            image: "ubuntu:22.04",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: Vec::new(),
            ssh_user: None,
            cloud_init: None,
        };
        // The mock allocates its own ID; we look the VM up via that ID.
        let vm_id = mock.create_vm(&opts).expect("create");

        let orchs: Vec<&dyn VmOrchestrator> = vec![&mock];

        // Create snapshot.
        let out = run_vm_snapshot(
            &orchs,
            VmSnapshotAction::Create(VmSnapshotCreateArgs {
                vm: vm_id.clone(),
                name: "clean".to_string(),
            }),
            false,
        )
        .expect("snapshot create");
        assert!(out.contains("Snapshot 'clean' created"));

        // List.
        let out = run_vm_snapshot(
            &orchs,
            VmSnapshotAction::List(VmSnapshotListArgs { vm: vm_id.clone() }),
            false,
        )
        .expect("snapshot list");
        assert!(out.contains("clean"));

        // Restore.
        let out = run_vm_snapshot(
            &orchs,
            VmSnapshotAction::Restore(VmSnapshotRestoreArgs {
                vm: vm_id.clone(),
                name: "clean".to_string(),
            }),
            false,
        )
        .expect("snapshot restore");
        assert!(out.contains("restored from snapshot 'clean'"));
    }

    /// M30: JSON output mode produces parseable JSON for each subcommand.
    #[test]
    fn test_run_vm_snapshot_json_output() {
        use ah_vm::VmCreateOptions;
        use ah_vm::mock::MockVmOrchestrator;

        let mock = MockVmOrchestrator::new();
        let opts = VmCreateOptions {
            name: Some("myvm"),
            image: "ubuntu:22.04",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: Vec::new(),
            ssh_user: None,
            cloud_init: None,
        };
        let vm_id = mock.create_vm(&opts).unwrap();
        let orchs: Vec<&dyn VmOrchestrator> = vec![&mock];

        let out = run_vm_snapshot(
            &orchs,
            VmSnapshotAction::Create(VmSnapshotCreateArgs {
                vm: vm_id.clone(),
                name: "v1".to_string(),
            }),
            true,
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(parsed["vm"], vm_id);
        assert_eq!(parsed["name"], "v1");

        let out = run_vm_snapshot(
            &orchs,
            VmSnapshotAction::List(VmSnapshotListArgs { vm: vm_id.clone() }),
            true,
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(parsed["count"], 1);
        assert_eq!(parsed["snapshots"][0], "v1");
    }

    #[test]
    fn cleanup_watchdog_deletes_temporary_vm_after_parent_exits() {
        use ah_vm::VmCreateOptions;
        use ah_vm::mock::MockVmOrchestrator;

        let mock = MockVmOrchestrator::new().with_image("ubuntu:22.04");
        let vm_id = mock
            .create_vm(&VmCreateOptions {
                name: Some("temporary-review-vm"),
                image: "ubuntu:22.04",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            })
            .expect("create temporary VM");
        let orchs: Vec<&dyn VmOrchestrator> = vec![&mock];
        let mut polls = 0;

        let output =
            run_vm_cleanup_watchdog(&orchs, &vm_id, 42, Duration::from_millis(0), None, |_| {
                polls += 1;
                polls == 1
            })
            .expect("watchdog cleanup");

        assert!(
            output.contains("deleted after parent 42 exited"),
            "unexpected output: {output}"
        );
        let delete_calls = mock.calls_for("delete_vm");
        assert_eq!(
            delete_calls.len(),
            1,
            "watchdog must delete the temporary VM"
        );
        assert_eq!(delete_calls[0].args[0], vm_id);
        assert!(
            delete_calls[0].args.iter().any(|arg| arg == "force=true"),
            "watchdog cleanup must force-delete temporary VMs: {:?}",
            delete_calls[0].args
        );
    }

    #[test]
    fn cleanup_watchdog_treats_already_deleted_vm_as_success() {
        use ah_vm::mock::MockVmOrchestrator;

        let mock = MockVmOrchestrator::new();
        let orchs: Vec<&dyn VmOrchestrator> = vec![&mock];

        let output = run_vm_cleanup_watchdog(
            &orchs,
            "missing-temporary-vm",
            42,
            Duration::from_millis(0),
            None,
            |_| false,
        )
        .expect("already-clean cleanup should be success");

        assert!(
            output.contains("already absent after parent 42 exited"),
            "unexpected output: {output}"
        );
        assert!(
            mock.calls_for("delete_vm").is_empty(),
            "watchdog must not issue delete when the VM is already absent"
        );
    }

    #[test]
    fn cleanup_watchdog_cancel_file_skips_delete_after_vm_absent() {
        use ah_vm::mock::MockVmOrchestrator;

        let temp = tempfile::tempdir().expect("tempdir");
        let cancel_file = temp.path().join("cancel");
        fs::write(&cancel_file, b"normal teardown").expect("write cancel sentinel");
        let mock = MockVmOrchestrator::new();
        let orchs: Vec<&dyn VmOrchestrator> = vec![&mock];

        let output = run_vm_cleanup_watchdog(
            &orchs,
            "temporary-review-vm",
            42,
            Duration::from_millis(0),
            Some(&cancel_file),
            |_| true,
        )
        .expect("cancelled watchdog should succeed");

        assert!(
            output.contains("cancelled before parent 42 exited"),
            "unexpected output: {output}"
        );
        assert!(
            !cancel_file.exists(),
            "watchdog should consume the one-shot cancel sentinel"
        );
        assert!(
            mock.calls_for("delete_vm").is_empty(),
            "cancelled watchdog must not delete after normal teardown already removed the VM"
        );
    }

    #[test]
    fn cleanup_watchdog_ignores_cancel_file_while_vm_still_exists() {
        use ah_vm::VmCreateOptions;
        use ah_vm::mock::MockVmOrchestrator;

        let log_path = unique_vm_test_log("cleanup-watchdog-forged-cancel");
        let temp = tempfile::tempdir().expect("tempdir");
        let cancel_file = temp.path().join("cancel");
        fs::write(&cancel_file, b"forged normal teardown").expect("write forged cancel sentinel");
        let mock = MockVmOrchestrator::new().with_image("ubuntu:22.04");
        let vm_id = mock
            .create_vm(&VmCreateOptions {
                name: Some("temporary-review-vm"),
                image: "ubuntu:22.04",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            })
            .expect("create temporary VM");
        let orchs: Vec<&dyn VmOrchestrator> = vec![&mock];
        let mut polls = 0;

        let output = run_vm_cleanup_watchdog(
            &orchs,
            &vm_id,
            42,
            Duration::from_millis(0),
            Some(&cancel_file),
            |_| {
                polls += 1;
                polls == 1
            },
        )
        .expect("watchdog cleanup should ignore forged sentinel");

        assert!(
            output.contains("deleted after parent 42 exited"),
            "forged cancel sentinel must not suppress VM deletion while the VM still exists: {output}; log={} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
        assert!(
            !cancel_file.exists(),
            "watchdog should consume the forged one-shot sentinel; log={} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
        let delete_calls = mock.calls_for("delete_vm");
        assert_eq!(
            delete_calls.len(),
            1,
            "watchdog must still delete the temporary VM after a forged cancel sentinel; log={} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
        assert_eq!(delete_calls[0].args[0], vm_id);
    }

    #[test]
    fn vm_starting_point_help_describes_delta_dirty_mode() {
        use clap::CommandFactory;

        let mut command = crate::Cli::command();
        let vm = command.find_subcommand_mut("vm").expect("vm subcommand");
        let starting_point =
            vm.find_subcommand_mut("starting-point").expect("starting-point subcommand");
        let help = starting_point.render_long_help().to_string();

        assert!(
            help.contains("Materialize a per-commit starting point"),
            "vm help should describe recipe starting points without stale Layer-4 image terminology: {help}"
        );
        assert!(
            help.contains("ah-workspace-delta"),
            "vm help should mention cross-environment dirty-state delta materialization: {help}"
        );
        assert!(
            !help.contains("dirty-state starting-point image"),
            "vm help must not describe dirty mode as host-side image copying: {help}"
        );
    }
}
