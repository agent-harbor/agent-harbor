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
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_vm::{
    VM_OWNED_CLEANUP_MARKER_FILE, VmOrchestrator, vm_cleanup_watchdog_completion_marker,
    vm_cleanup_watchdog_retain_marker, vm_owned_cleanup_marker,
};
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

    /// Token binding this watchdog to its retain sentinel and owned context.
    #[arg(long, hide = true)]
    pub watchdog_token: Option<String>,

    /// One-shot sentinel created only after a failed build is retained.
    #[arg(long, hide = true)]
    pub retain_file: Option<PathBuf>,

    /// Authenticated sentinel created after normal recipe-build cleanup.
    #[arg(long, hide = true)]
    pub completion_file: Option<PathBuf>,

    /// Recipe-owned VM share context to remove after deleting the VM.
    #[arg(long, hide = true)]
    pub owned_context: Option<PathBuf>,

    /// Ownership token recorded in the context's no-follow marker.
    #[arg(long, hide = true)]
    pub owned_context_token: Option<String>,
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

/// GOSTI2 PR-5: the thin subprocess binding to the gosti (`vm-harness`) VM
/// backend library. This is the campaign's single VM-backend implementation;
/// the native Rust backends above are superseded (PR-6 removes them). The
/// binary path / backend come from `AH_VM_HARNESS_BIN` / `AH_VM_HARNESS_BACKEND`
/// (see `ah_vm::backends::gosti`).
fn new_gosti_orchestrator() -> Result<Box<dyn VmOrchestrator>, ah_vm::VmError> {
    Ok(Box::new(ah_vm::backends::gosti::GostiOrchestrator::new()))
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
    // GOSTI2 PR-5: let the default (`auto`) path opt onto the gosti binding via
    // env without touching any call site. An explicit `--orchestrator <id>`
    // still wins. Setting `AH_VM_ORCHESTRATOR=gosti` makes gosti the default.
    let env_default = std::env::var("AH_VM_ORCHESTRATOR").ok();
    let orchestrator_flag = if orchestrator_flag == "auto" {
        env_default.as_deref().unwrap_or("auto")
    } else {
        orchestrator_flag
    };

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
                // GOSTI2 PR-5 — the gosti subprocess binding (single VM
                // backend). Not part of the `auto` sweep: it is selected
                // explicitly (`--orchestrator gosti`) or via
                // `AH_VM_ORCHESTRATOR=gosti`, so existing hosts are unchanged.
                "gosti" => {
                    new_gosti_orchestrator().context("Failed to initialize gosti orchestrator")?
                }
                // SC13 — cloud orchestrators.
                // `[cloud.aws]` supplies the launch parameters, as for the
                // daemon's launches.
                "aws-ec2" => Box::new(
                    crate::agent::cloud_vm_session_launcher::aws_ec2_orchestrator(
                        crate::agent::cloud_vm_session_launcher::aws_ec2_config_from_host()?,
                    )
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
                    "Unknown orchestrator '{}'. Valid options: auto, gosti, tart, lima, qemu, hyperv, docker, \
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
        // The recipe commands refuse an outside reference before any backend
        // is probed, so a refused recipe reaches no runtime at all.
        let gated_recipe = match &self.command {
            VmCommands::Build(args) => Some(args.recipe.as_deref()),
            VmCommands::Rebuild(args) => Some(args.recipe.as_deref()),
            VmCommands::StartingPoint(args) => Some(args.from_recipe.as_deref()),
            _ => None,
        };
        if let Some(recipe_path) = gated_recipe {
            recipe::refuse_outside_recipe_references(recipe_path)?;
        }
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
                    VmCleanupWatchdogOwnership {
                        cancel_file: args.cancel_file.as_deref(),
                        retain_file: args.retain_file.as_deref(),
                        completion_file: args.completion_file.as_deref(),
                        watchdog_token: args.watchdog_token.as_deref(),
                        owned_context: args.owned_context.as_deref(),
                        owned_context_token: args.owned_context_token.as_deref(),
                    },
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
                let output = recipe::run_vm_import_with_format(primary, &args, self.json)?;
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
                let output = recipe::run_vm_inspect(&orch_refs, &args, self.json)?;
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
            crate::agent::cloud_vm_session_launcher::aws_ec2_orchestrator(
                crate::agent::cloud_vm_session_launcher::aws_ec2_config_from_host()?,
            )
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
#[derive(Clone, Copy, Debug, Default)]
pub struct VmCleanupWatchdogOwnership<'a> {
    /// Existing normal-teardown cancellation sentinel used by VM sessions.
    pub cancel_file: Option<&'a Path>,
    /// Recipe-build sentinel created only after an intentional retained failure.
    pub retain_file: Option<&'a Path>,
    /// Authenticated normal-completion sentinel for recipe build watchdogs.
    pub completion_file: Option<&'a Path>,
    /// Token binding the retain sentinel to this watchdog invocation.
    pub watchdog_token: Option<&'a str>,
    /// Recipe-owned share context removed only after VM deletion succeeds.
    pub owned_context: Option<&'a Path>,
    /// Token recorded in the owned context marker.
    pub owned_context_token: Option<&'a str>,
}

pub fn run_vm_cleanup_watchdog<F>(
    orchestrators: &[&dyn VmOrchestrator],
    vm_name_or_id: &str,
    parent_pid: u32,
    poll_interval: Duration,
    ownership: VmCleanupWatchdogOwnership<'_>,
    mut parent_alive: F,
) -> Result<String>
where
    F: FnMut(u32) -> bool,
{
    validate_cleanup_watchdog_option_pairs(ownership)?;
    while parent_alive(parent_pid) {
        if cleanup_watchdog_cancelled_after_vm_absent(
            orchestrators,
            vm_name_or_id,
            ownership.cancel_file,
        )? {
            return Ok(format!(
                "VM cleanup watchdog for '{vm_name_or_id}' cancelled before parent {parent_pid} exited\n"
            ));
        }
        if let Some(output) = cleanup_watchdog_completed_normally(
            orchestrators,
            vm_name_or_id,
            parent_pid,
            ownership,
        )? {
            return Ok(output);
        }
        std::thread::sleep(poll_interval);
    }
    if cleanup_watchdog_cancelled_after_vm_absent(
        orchestrators,
        vm_name_or_id,
        ownership.cancel_file,
    )? {
        return Ok(format!(
            "VM cleanup watchdog for '{vm_name_or_id}' cancelled after parent {parent_pid} exited\n"
        ));
    }
    if let Some(output) =
        cleanup_watchdog_completed_normally(orchestrators, vm_name_or_id, parent_pid, ownership)?
    {
        return Ok(output);
    }

    let found_vm = find_vm_optional(orchestrators, vm_name_or_id)?;
    let vm_id = found_vm
        .as_ref()
        .map_or_else(|| vm_name_or_id.to_owned(), |(_, vm_id)| vm_id.clone());
    let orchestrator_id = found_vm.as_ref().map_or_else(
        || orchestrators.first().map(|orch| orch.id()),
        |(orch, _)| Some(orch.id()),
    );
    let fallback_vm_name = || {
        ownership
            .owned_context
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .unwrap_or(vm_name_or_id)
            .to_owned()
    };
    let (vm_name, vm_inspection_error) = match found_vm.as_ref() {
        Some((orch, found_vm_id)) => match orch.get_vm(found_vm_id) {
            Ok(info) => (info.name, None),
            Err(error) => (
                fallback_vm_name(),
                Some(anyhow::Error::new(error).context(format!(
                    "inspect temporary VM '{found_vm_id}' before owned-context cleanup"
                ))),
            ),
        },
        None => (fallback_vm_name(), None),
    };
    let context_validation = match vm_inspection_error {
        Some(error) => Err(error),
        None => validate_recipe_owned_vm_context(
            orchestrator_id,
            &vm_id,
            &vm_name,
            ownership.owned_context,
            ownership.owned_context_token,
        ),
    };

    let retain_requested = cleanup_watchdog_retains_failed_vm(&vm_id, ownership)?;
    let context_validation = if retain_requested {
        match context_validation {
            Ok(context) => {
                while find_vm_optional(orchestrators, vm_name_or_id)?.is_some() {
                    std::thread::sleep(poll_interval);
                }
                if let Some(context) = context {
                    context.remove_after_vm_delete()?;
                }
                return Ok(format!(
                    "VM '{vm_name_or_id}' retained after parent {parent_pid} exited; owned context removed after later VM deletion\n"
                ));
            }
            Err(error) => {
                tracing::warn!(
                    vm = %vm_id,
                    "ignoring retained-build sentinel because owned-context validation failed"
                );
                Err(error)
            }
        }
    } else {
        context_validation
    };

    let (orchestrator_name, delete_error, vm_absent) = if let Some((orch, vm_id)) = found_vm {
        let result = orch.delete_vm(&vm_id, true).with_context(|| {
            format!(
                "Failed to delete temporary VM '{}' on {} after parent {} exited",
                vm_name_or_id,
                orch.name(),
                parent_pid
            )
        });
        let vm_absent = find_vm_optional(orchestrators, vm_name_or_id)?.is_none();
        (Some(orch.name()), result.err(), vm_absent)
    } else {
        (None, None, true)
    };
    let context_error = match context_validation {
        Ok(Some(context)) if vm_absent => context.remove_after_vm_delete().err(),
        Ok(_) => None,
        Err(error) => Some(error.context(format!(
            "temporary VM '{vm_name_or_id}' cleanup rejected its owned context"
        ))),
    };
    if let Some(delete_error) = delete_error {
        return Err(match context_error {
            Some(context_error) => delete_error.context(format!(
                "owned-context cleanup also failed: {context_error:#}"
            )),
            None => delete_error,
        });
    }
    if let Some(context_error) = context_error {
        return Err(context_error);
    }

    match orchestrator_name {
        Some(name) => Ok(format!(
            "VM '{vm_name_or_id}' deleted after parent {parent_pid} exited (orchestrator: {name})\n"
        )),
        None => Ok(format!(
            "VM '{vm_name_or_id}' already absent after parent {parent_pid} exited\n"
        )),
    }
}

fn validate_cleanup_watchdog_option_pairs(ownership: VmCleanupWatchdogOwnership<'_>) -> Result<()> {
    if ownership.retain_file.is_some() && ownership.watchdog_token.is_none() {
        bail!("cleanup watchdog --retain-file requires --watchdog-token");
    }
    if ownership.completion_file.is_some() && ownership.watchdog_token.is_none() {
        bail!("cleanup watchdog --completion-file requires --watchdog-token");
    }
    if ownership.owned_context.is_some() != ownership.owned_context_token.is_some() {
        bail!(
            "cleanup watchdog --owned-context and --owned-context-token must be provided together"
        );
    }
    if ownership.owned_context.is_some() && ownership.watchdog_token.is_none() {
        bail!("cleanup watchdog --owned-context requires --watchdog-token");
    }
    if let (Some(watchdog_token), Some(context_token)) =
        (ownership.watchdog_token, ownership.owned_context_token)
    {
        if watchdog_token != context_token {
            bail!("cleanup watchdog context token does not match its watchdog token");
        }
    }
    for token in [ownership.watchdog_token, ownership.owned_context_token].into_iter().flatten() {
        if token.len() != 64
            || !token.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            bail!("cleanup watchdog ownership tokens must be 64 lowercase hexadecimal bytes");
        }
    }
    Ok(())
}

struct ValidatedRecipeOwnedContext {
    path: PathBuf,
    expected_marker: String,
}

impl ValidatedRecipeOwnedContext {
    fn remove_after_vm_delete(self) -> Result<()> {
        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("inspect recipe VM share context for cleanup"),
        };
        if !metadata.file_type().is_dir() {
            bail!(
                "refusing to remove non-directory recipe VM share context {}",
                self.path.display()
            );
        }
        validate_owned_context_marker(&self.path, &self.expected_marker)?;
        fs::remove_dir_all(&self.path)
            .with_context(|| format!("remove recipe VM share context {}", self.path.display()))
    }
}

fn validate_recipe_owned_vm_context(
    orchestrator_id: Option<&str>,
    vm_id: &str,
    vm_name: &str,
    path: Option<&Path>,
    ownership_token: Option<&str>,
) -> Result<Option<ValidatedRecipeOwnedContext>> {
    let (Some(path), Some(ownership_token)) = (path, ownership_token) else {
        return Ok(None);
    };
    let orchestrator_id = orchestrator_id.context(
        "cannot validate recipe VM share context without an owning orchestrator identity",
    )?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("inspect recipe VM share context"),
    };
    if !metadata.file_type().is_dir() {
        bail!(
            "refusing owned-context cleanup for non-directory path {}",
            path.display()
        );
    }
    let canonical_path = path
        .canonicalize()
        .with_context(|| format!("canonicalize recipe VM share context {}", path.display()))?;
    if canonical_path.file_name().and_then(|name| name.to_str()) != Some(vm_name) {
        bail!(
            "recipe VM share context basename must match VM name '{vm_name}': {}",
            canonical_path.display()
        );
    }
    let parent = canonical_path.parent().context("recipe VM share context has no parent")?;
    let allowed = [
        recipe::vm_recipe_work_dir("build").join("vm-share-contexts"),
        recipe::vm_recipe_work_dir("starting-point").join("vm-share-contexts"),
    ]
    .into_iter()
    .filter_map(|root| root.canonicalize().ok())
    .any(|root| root == parent);
    if !allowed {
        bail!(
            "recipe VM share context is not a direct child of an exact AH recipe context root: {}",
            canonical_path.display()
        );
    }
    let expected_marker = vm_owned_cleanup_marker(orchestrator_id, vm_id, vm_name, ownership_token);
    validate_owned_context_marker(&canonical_path, &expected_marker)?;
    Ok(Some(ValidatedRecipeOwnedContext {
        path: canonical_path,
        expected_marker,
    }))
}

fn validate_owned_context_marker(root: &Path, expected_marker: &str) -> Result<()> {
    let marker_path = root.join(VM_OWNED_CLEANUP_MARKER_FILE);
    let marker = read_regular_file_no_follow(&marker_path)
        .with_context(|| format!("read owned-context marker {}", marker_path.display()))?;
    if marker != expected_marker {
        bail!(
            "owned-context marker does not match VM ownership: {}",
            marker_path.display()
        );
    }
    Ok(())
}

fn read_regular_file_no_follow(path: &Path) -> std::io::Result<String> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(std::io::Error::other("path is not a regular file"));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("opened path is not a regular file"));
    }
    let mut contents = String::new();
    file.read_to_string(&mut contents)?;
    Ok(contents)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CleanupWatchdogCompletion {
    ExpectAbsent,
    Preserve,
}

fn cleanup_watchdog_completed_normally(
    orchestrators: &[&dyn VmOrchestrator],
    vm_name_or_id: &str,
    parent_pid: u32,
    ownership: VmCleanupWatchdogOwnership<'_>,
) -> Result<Option<String>> {
    let Some(completion) = cleanup_watchdog_completion(vm_name_or_id, ownership)? else {
        return Ok(None);
    };
    let found_vm = find_vm_optional(orchestrators, vm_name_or_id)?;
    if found_vm.is_some() && completion == CleanupWatchdogCompletion::ExpectAbsent {
        // The in-process cleanup guard has not finished yet, or its first
        // deletion attempt failed. Keep both the sentinel and watchdog armed;
        // parent death will still trigger force deletion.
        return Ok(None);
    }

    if found_vm.is_none() {
        let vm_name = ownership
            .owned_context
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .unwrap_or(vm_name_or_id);
        let context = validate_recipe_owned_vm_context(
            orchestrators.first().map(|orch| orch.id()),
            vm_name_or_id,
            vm_name,
            ownership.owned_context,
            ownership.owned_context_token,
        )?;
        if let Some(context) = context {
            context.remove_after_vm_delete()?;
        }
    }

    if let Some(path) = ownership.completion_file {
        let _ = fs::remove_file(path);
    }
    let disposition = match (completion, found_vm.is_some()) {
        (CleanupWatchdogCompletion::Preserve, true) => "preserving completed output VM",
        _ => "after normal VM cleanup",
    };
    Ok(Some(format!(
        "VM cleanup watchdog for '{vm_name_or_id}' completed {disposition} (parent: {parent_pid})\n"
    )))
}

fn cleanup_watchdog_completion(
    vm_id: &str,
    ownership: VmCleanupWatchdogOwnership<'_>,
) -> Result<Option<CleanupWatchdogCompletion>> {
    let (Some(completion_file), Some(watchdog_token)) =
        (ownership.completion_file, ownership.watchdog_token)
    else {
        return Ok(None);
    };
    let metadata = match fs::symlink_metadata(completion_file) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("inspect completed build VM sentinel"),
    };
    let valid_root = completion_file
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .is_some_and(|parent| {
            [
                recipe::vm_recipe_work_dir("build").join("cleanup-watchdogs"),
                recipe::vm_recipe_work_dir("starting-point").join("cleanup-watchdogs"),
            ]
            .into_iter()
            .filter_map(|root| root.canonicalize().ok())
            .any(|root| root == parent)
        });
    let expected_name = format!("{}.complete", &watchdog_token[..32]);
    let valid_name =
        completion_file.file_name().and_then(|name| name.to_str()) == Some(expected_name.as_str());
    let contents = read_regular_file_no_follow(completion_file).ok();
    let completion = contents.as_deref().and_then(|contents| {
        if contents == vm_cleanup_watchdog_completion_marker(vm_id, watchdog_token, false) {
            Some(CleanupWatchdogCompletion::ExpectAbsent)
        } else if contents == vm_cleanup_watchdog_completion_marker(vm_id, watchdog_token, true) {
            Some(CleanupWatchdogCompletion::Preserve)
        } else {
            None
        }
    });
    if metadata.file_type().is_file() && valid_root && valid_name && completion.is_some() {
        return Ok(completion);
    }

    let _ = fs::remove_file(completion_file);
    tracing::warn!(
        vm = vm_id,
        completion_file = %completion_file.display(),
        "ignoring invalid completed build VM sentinel"
    );
    Ok(None)
}

fn cleanup_watchdog_retains_failed_vm(
    vm_id: &str,
    ownership: VmCleanupWatchdogOwnership<'_>,
) -> Result<bool> {
    let (Some(retain_file), Some(watchdog_token)) =
        (ownership.retain_file, ownership.watchdog_token)
    else {
        return Ok(false);
    };
    let metadata = match fs::symlink_metadata(retain_file) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("inspect build VM retain sentinel"),
    };
    let valid_root = retain_file
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .is_some_and(|parent| {
            [
                recipe::vm_recipe_work_dir("build").join("cleanup-watchdogs"),
                recipe::vm_recipe_work_dir("starting-point").join("cleanup-watchdogs"),
            ]
            .into_iter()
            .filter_map(|root| root.canonicalize().ok())
            .any(|root| root == parent)
        });
    let expected_name = format!("{}.retain", &watchdog_token[..32]);
    let valid_name =
        retain_file.file_name().and_then(|name| name.to_str()) == Some(expected_name.as_str());
    let expected = vm_cleanup_watchdog_retain_marker(vm_id, watchdog_token);
    let valid = metadata.file_type().is_file()
        && valid_root
        && valid_name
        && read_regular_file_no_follow(retain_file).is_ok_and(|contents| contents == expected);
    let _ = fs::remove_file(retain_file);
    if !valid {
        tracing::warn!(
            vm = vm_id,
            retain_file = %retain_file.display(),
            "ignoring invalid build VM retain sentinel"
        );
    }
    Ok(valid)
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

    struct EnvGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set_path(key: &'static str, value: &Path) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }

        /// Set a plain string value, restoring the prior value on drop.
        fn set_str(key: &'static str, value: &str) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }

        /// Ensure a variable is absent for the guard's lifetime, restoring any
        /// prior value on drop.
        fn remove(key: &'static str) -> Self {
            let previous = std::env::var_os(key);
            std::env::remove_var(key);
            Self { key, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            if let Some(previous) = self.previous.take() {
                std::env::set_var(self.key, previous);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    fn create_owned_recipe_context(kind: &str, vm_id: &str, vm_name: &str, token: &str) -> PathBuf {
        let path = recipe::vm_recipe_work_dir(kind).join("vm-share-contexts").join(vm_name);
        fs::create_dir_all(path.join("workspaces")).expect("create owned recipe context");
        fs::write(
            path.join(VM_OWNED_CLEANUP_MARKER_FILE),
            vm_owned_cleanup_marker("mock", vm_id, vm_name, token),
        )
        .expect("write owned recipe context marker");
        path
    }

    fn create_watchdog_completion(
        kind: &str,
        vm_id: &str,
        token: &str,
        preserve_vm: bool,
    ) -> PathBuf {
        let root = recipe::vm_recipe_work_dir(kind).join("cleanup-watchdogs");
        fs::create_dir_all(&root).expect("create watchdog root");
        let path = root.join(format!("{}.complete", &token[..32]));
        fs::write(
            &path,
            vm_cleanup_watchdog_completion_marker(vm_id, token, preserve_vm),
        )
        .expect("write watchdog completion marker");
        path
    }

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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_format_vm_list_table_empty() {
        let output = format_vm_list_table(&[]);
        assert_eq!(output, "No VMs found.\n");
    }

    /// Verify that [`format_vm_list_table`] includes all expected data.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

        let output = run_vm_cleanup_watchdog(
            &orchs,
            &vm_id,
            42,
            Duration::from_millis(0),
            VmCleanupWatchdogOwnership::default(),
            |_| {
                polls += 1;
                polls == 1
            },
        )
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
    #[serial_test::parallel(env)]
    fn cleanup_watchdog_treats_already_deleted_vm_as_success() {
        use ah_vm::mock::MockVmOrchestrator;

        let mock = MockVmOrchestrator::new();
        let orchs: Vec<&dyn VmOrchestrator> = vec![&mock];

        let output = run_vm_cleanup_watchdog(
            &orchs,
            "missing-temporary-vm",
            42,
            Duration::from_millis(0),
            VmCleanupWatchdogOwnership::default(),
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
    #[serial_test::serial(env, vm_recipe_cache_env)]
    fn cleanup_watchdog_exits_after_authenticated_normal_cleanup_with_live_parent() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = unique_vm_test_log("cleanup-watchdog-normal-completion");
        let temp = tempfile::tempdir().expect("temp cache");
        let _cache = EnvGuard::set_path("XDG_CACHE_HOME", temp.path());
        let mock = ah_vm::mock::MockVmOrchestrator::new();
        let vm_id = "completed-build-vm";
        let vm_name = "completed-recipe-build";
        let token = "d".repeat(64);
        let context = create_owned_recipe_context("build", vm_id, vm_name, &token);
        let completion = create_watchdog_completion("build", vm_id, &token, false);
        let orchs: Vec<&dyn VmOrchestrator> = vec![&mock];
        let mut parent_polls = 0;

        let output = run_vm_cleanup_watchdog(
            &orchs,
            vm_id,
            42,
            Duration::ZERO,
            VmCleanupWatchdogOwnership {
                completion_file: Some(&completion),
                watchdog_token: Some(&token),
                owned_context: Some(&context),
                owned_context_token: Some(&token),
                ..VmCleanupWatchdogOwnership::default()
            },
            |_| {
                parent_polls += 1;
                parent_polls == 1
            },
        )
        .expect("normal completion should stop watchdog");
        fs::write(
            &log_path,
            format!(
                "polls={parent_polls}\noutput={output}\ncontext={}\n",
                context.display()
            ),
        )
        .expect("write diagnostic log");

        assert_eq!(
            parent_polls,
            1,
            "watchdog must not wait for a still-live parent after authenticated completion; log={}",
            log_path.display()
        );
        assert!(output.contains("after normal VM cleanup"));
        assert!(!completion.exists(), "completion sentinel must be consumed");
        assert!(!context.exists(), "absent VM context must be removed");
        assert!(mock.calls_for("delete_vm").is_empty());
    }

    #[test]
    #[serial_test::serial(env, vm_recipe_cache_env)]
    fn cleanup_watchdog_preserves_authenticated_completed_output_vm() {
        let _env = crate::test_env::EnvSnapshot::take();
        use ah_vm::VmCreateOptions;

        let log_path = unique_vm_test_log("cleanup-watchdog-preserved-output");
        let temp = tempfile::tempdir().expect("temp cache");
        let _cache = EnvGuard::set_path("XDG_CACHE_HOME", temp.path());
        let mock = ah_vm::mock::MockVmOrchestrator::new().with_image("base");
        let vm_name = "completed-output-build";
        let vm_id = mock
            .create_vm(&VmCreateOptions {
                name: Some(vm_name),
                image: "base",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            })
            .expect("create completed output VM");
        let token = "e".repeat(64);
        let context = create_owned_recipe_context("build", &vm_id, vm_name, &token);
        let completion = create_watchdog_completion("build", &vm_id, &token, true);
        let orchs: Vec<&dyn VmOrchestrator> = vec![&mock];
        let mut parent_polls = 0;

        let output = run_vm_cleanup_watchdog(
            &orchs,
            &vm_id,
            42,
            Duration::ZERO,
            VmCleanupWatchdogOwnership {
                completion_file: Some(&completion),
                watchdog_token: Some(&token),
                owned_context: Some(&context),
                owned_context_token: Some(&token),
                ..VmCleanupWatchdogOwnership::default()
            },
            |_| {
                parent_polls += 1;
                parent_polls == 1
            },
        )
        .expect("transferred output should stop watchdog");
        fs::write(
            &log_path,
            format!("polls={parent_polls}\nvm_id={vm_id}\noutput={output}\n"),
        )
        .expect("write diagnostic log");

        assert_eq!(parent_polls, 1, "log={}", log_path.display());
        assert!(output.contains("preserving completed output VM"));
        assert!(
            mock.get_vm(&vm_id).is_ok(),
            "output VM must remain available"
        );
        assert!(
            context.is_dir(),
            "live output VM context must remain available"
        );
        assert!(mock.calls_for("delete_vm").is_empty());
        assert!(!completion.exists(), "completion sentinel must be consumed");
    }

    #[test]
    #[serial_test::parallel(env)]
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
            VmCleanupWatchdogOwnership {
                cancel_file: Some(&cancel_file),
                ..VmCleanupWatchdogOwnership::default()
            },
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
    #[serial_test::parallel(env)]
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
            VmCleanupWatchdogOwnership {
                cancel_file: Some(&cancel_file),
                ..VmCleanupWatchdogOwnership::default()
            },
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
    #[serial_test::serial(env, vm_recipe_cache_env)]
    fn cleanup_watchdog_deletes_non_qemu_vm_and_bound_recipe_context_after_crash() {
        let _env = crate::test_env::EnvSnapshot::take();
        use ah_vm::VmCreateOptions;
        use ah_vm::mock::MockVmOrchestrator;

        let log_path = unique_vm_test_log("cleanup-watchdog-owned-context-crash");
        let temp = tempfile::tempdir().expect("temp cache");
        let _cache = EnvGuard::set_path("XDG_CACHE_HOME", temp.path());
        let mock = MockVmOrchestrator::new().with_image("base");
        let vm_name = "crashed-recipe-build";
        let vm_id = mock
            .create_vm(&VmCreateOptions {
                name: Some(vm_name),
                image: "base",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            })
            .expect("create mock build VM");
        mock.start_vm(&vm_id).expect("start crashed mock build VM");
        let token = "a".repeat(64);
        let context = create_owned_recipe_context("build", &vm_id, vm_name, &token);
        let sibling = context.parent().expect("context parent").join("unrelated-build");
        fs::create_dir(&sibling).expect("create sibling context");
        let orchs: Vec<&dyn VmOrchestrator> = vec![&mock];

        let output = run_vm_cleanup_watchdog(
            &orchs,
            &vm_id,
            42,
            Duration::ZERO,
            VmCleanupWatchdogOwnership {
                watchdog_token: Some(&token),
                owned_context: Some(&context),
                owned_context_token: Some(&token),
                ..VmCleanupWatchdogOwnership::default()
            },
            |_| false,
        )
        .expect("generic watchdog crash cleanup");
        fs::write(
            &log_path,
            format!(
                "vm_id={vm_id}\ncontext={}\noutput={output}",
                context.display()
            ),
        )
        .expect("write diagnostic log");

        assert!(mock.get_vm(&vm_id).is_err(), "watchdog must delete mock VM");
        assert!(!context.exists(), "watchdog must remove bound context");
        assert!(
            sibling.is_dir(),
            "watchdog must not remove sibling contexts"
        );
    }

    #[test]
    #[serial_test::serial(env, vm_recipe_cache_env)]
    fn cleanup_watchdog_retains_failed_vm_context_until_later_deletion() {
        let _env = crate::test_env::EnvSnapshot::take();
        use ah_vm::VmCreateOptions;
        use ah_vm::mock::MockVmOrchestrator;

        let log_path = unique_vm_test_log("cleanup-watchdog-retained-context");
        let temp = tempfile::tempdir().expect("temp cache");
        let _cache = EnvGuard::set_path("XDG_CACHE_HOME", temp.path());
        let mock = Arc::new(MockVmOrchestrator::new().with_image("base"));
        let vm_name = "retained-recipe-build";
        let vm_id = mock
            .create_vm(&VmCreateOptions {
                name: Some(vm_name),
                image: "base",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            })
            .expect("create retained mock VM");
        let token = "b".repeat(64);
        let context = create_owned_recipe_context("build", &vm_id, vm_name, &token);
        let watchdog_root = recipe::vm_recipe_work_dir("build").join("cleanup-watchdogs");
        fs::create_dir_all(&watchdog_root).expect("create watchdog root");
        let retain_file = watchdog_root.join(format!("{}.retain", &token[..32]));
        fs::write(
            &retain_file,
            vm_cleanup_watchdog_retain_marker(&vm_id, &token),
        )
        .expect("write retain sentinel");

        let watchdog_mock = Arc::clone(&mock);
        let watchdog_vm_id = vm_id.clone();
        let watchdog_context = context.clone();
        let watchdog_retain_file = retain_file.clone();
        let watchdog_token = token.clone();
        let output = std::thread::scope(|scope| {
            let handle = scope.spawn(move || {
                let orchs: Vec<&dyn VmOrchestrator> = vec![watchdog_mock.as_ref()];
                run_vm_cleanup_watchdog(
                    &orchs,
                    &watchdog_vm_id,
                    42,
                    Duration::from_millis(1),
                    VmCleanupWatchdogOwnership {
                        retain_file: Some(&watchdog_retain_file),
                        watchdog_token: Some(&watchdog_token),
                        owned_context: Some(&watchdog_context),
                        owned_context_token: Some(&watchdog_token),
                        ..VmCleanupWatchdogOwnership::default()
                    },
                    |_| false,
                )
            });
            for _ in 0..200 {
                if !retain_file.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(mock.get_vm(&vm_id).is_ok(), "retained VM must remain live");
            assert!(context.is_dir(), "context must remain while VM is retained");
            mock.delete_vm(&vm_id, true).expect("later operator VM deletion");
            handle.join().expect("watchdog thread").expect("watchdog result")
        });
        fs::write(&log_path, &output).expect("write diagnostic log");

        assert!(
            !context.exists(),
            "watchdog must collect context after later VM deletion"
        );
        assert!(output.contains("owned context removed after later VM deletion"));
    }

    #[test]
    #[serial_test::serial(env, vm_recipe_cache_env)]
    fn cleanup_watchdog_rejects_forged_marker_and_context_path_escape() {
        let _env = crate::test_env::EnvSnapshot::take();
        use ah_vm::VmCreateOptions;
        use ah_vm::mock::MockVmOrchestrator;

        let log_path = unique_vm_test_log("cleanup-watchdog-context-rejection");
        let temp = tempfile::tempdir().expect("temp cache");
        let _cache = EnvGuard::set_path("XDG_CACHE_HOME", temp.path());
        let mock = MockVmOrchestrator::new().with_image("base");
        let escaped_vm_name = "escaped-recipe-build";
        let escaped_vm_id = mock
            .create_vm(&VmCreateOptions {
                name: Some(escaped_vm_name),
                image: "base",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            })
            .expect("create guarded mock VM");
        mock.start_vm(&escaped_vm_id).expect("start escaped mock VM");
        let token = "c".repeat(64);
        let outside = temp.path().join("outside").join(escaped_vm_name);
        fs::create_dir_all(&outside).expect("create escaped context");
        fs::write(
            outside.join(VM_OWNED_CLEANUP_MARKER_FILE),
            vm_owned_cleanup_marker("mock", &escaped_vm_id, escaped_vm_name, &token),
        )
        .expect("write escaped marker");
        let orchs: Vec<&dyn VmOrchestrator> = vec![&mock];
        let escaped_error = run_vm_cleanup_watchdog(
            &orchs,
            &escaped_vm_id,
            42,
            Duration::ZERO,
            VmCleanupWatchdogOwnership {
                watchdog_token: Some(&token),
                owned_context: Some(&outside),
                owned_context_token: Some(&token),
                ..VmCleanupWatchdogOwnership::default()
            },
            |_| false,
        )
        .expect_err("outside context must be rejected");

        let forged_vm_name = "forged-recipe-build";
        let forged_vm_id = mock
            .create_vm(&VmCreateOptions {
                name: Some(forged_vm_name),
                image: "base",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            })
            .expect("create forged-marker mock VM");
        mock.start_vm(&forged_vm_id).expect("start forged-marker mock VM");
        let forged =
            create_owned_recipe_context("build", &forged_vm_id, forged_vm_name, &"d".repeat(64));
        let forged_error = run_vm_cleanup_watchdog(
            &orchs,
            &forged_vm_id,
            42,
            Duration::ZERO,
            VmCleanupWatchdogOwnership {
                watchdog_token: Some(&token),
                owned_context: Some(&forged),
                owned_context_token: Some(&token),
                ..VmCleanupWatchdogOwnership::default()
            },
            |_| false,
        )
        .expect_err("forged context marker must be rejected");
        fs::write(
            &log_path,
            format!("escaped={escaped_error:#}\nforged={forged_error:#}\n"),
        )
        .expect("write diagnostic log");

        assert!(
            mock.get_vm(&escaped_vm_id).is_err(),
            "path rejection must not prevent VM deletion"
        );
        assert!(
            mock.get_vm(&forged_vm_id).is_err(),
            "marker rejection must not prevent VM deletion"
        );
        assert!(outside.is_dir(), "rejection must not delete escaped path");
        assert!(forged.is_dir(), "rejection must not delete forged context");
        assert_eq!(mock.calls_for("delete_vm").len(), 2);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn vm_starting_point_help_describes_delta_dirty_mode() {
        use clap::CommandFactory;

        // Built on the stack `ah` runs Clap on (`crate::on_ah_main_stack`).
        let help = crate::on_ah_main_stack(|| {
            let mut command = crate::Cli::command();
            let vm = command.find_subcommand_mut("vm").expect("vm subcommand");
            let starting_point =
                vm.find_subcommand_mut("starting-point").expect("starting-point subcommand");
            starting_point.render_long_help().to_string()
        });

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

    // -----------------------------------------------------------------------
    // GOSTI2 default-scope regression coverage
    //
    // These lock the *safe* posture reached by the GOSTI2 wire-and-default
    // investigation: gosti is a faithful CRUD binding but does not cover the
    // wider `VmOrchestrator` surface (image store, recipes, baseline lifecycle)
    // and its `create_vm` fails closed on the cloud-init + ssh_user inputs that
    // the production sandbox launcher always sets. So gosti stays OPT-IN — it is
    // never part of the `auto` sweep — and only an explicit selection
    // (`--orchestrator gosti`) or the `AH_VM_ORCHESTRATOR=gosti` env default
    // routes to it. The env override always wins; the concrete `vm-harness`
    // binary must be present or the selection reports "not available".
    // -----------------------------------------------------------------------

    /// gosti must never be auto-selected: the blanket `auto` sweep only visits
    /// the native local backends, so a host that merely has the `vm-harness`
    /// binary on PATH does not silently start routing `ah vm` through a binding
    /// that cannot express the sandbox launcher's cloud-init/ssh_user inputs.
    #[test]
    #[serial_test::parallel(env)]
    fn gosti_is_not_in_the_auto_sweep() {
        let ids: Vec<&str> = local_orchestrator_specs().iter().map(|spec| spec.id).collect();
        assert!(
            !ids.contains(&"gosti"),
            "gosti must stay out of the auto-detection sweep (opt-in only): {ids:?}"
        );
    }

    /// `AH_VM_ORCHESTRATOR=gosti` makes gosti the default for the `auto` flag,
    /// and it resolves to exactly the gosti binding when the `vm-harness` binary
    /// (here the running test executable, a guaranteed real file) is present.
    #[test]
    #[serial_test::serial(env)]
    fn env_default_selects_gosti_when_binary_present() {
        let _env = crate::test_env::EnvSnapshot::take();
        let real_binary = std::env::current_exe().expect("test executable path");
        let _orch = EnvGuard::set_str("AH_VM_ORCHESTRATOR", "gosti");
        let _bin = EnvGuard::set_path("AH_VM_HARNESS_BIN", &real_binary);

        let resolved = resolve_orchestrators("auto").expect("gosti resolves with a present binary");
        assert_eq!(
            resolved.len(),
            1,
            "env-default gosti must resolve to a single backend"
        );
        assert_eq!(
            resolved[0].id(),
            "gosti",
            "AH_VM_ORCHESTRATOR=gosti must route the auto flag to the gosti binding"
        );
    }

    /// An explicit `--orchestrator gosti` when the `vm-harness` binary is absent
    /// reports unavailability rather than pretending to be ready — the guard the
    /// binary-availability concern (B) relies on so a default never strands ops
    /// on a host without the binary.
    #[test]
    #[serial_test::serial(env)]
    fn explicit_gosti_without_binary_is_not_available() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _orch = EnvGuard::remove("AH_VM_ORCHESTRATOR");
        let _bin = EnvGuard::set_path(
            "AH_VM_HARNESS_BIN",
            Path::new("/nonexistent/vm-harness-gosti-absent"),
        );

        // `Vec<Box<dyn VmOrchestrator>>` is not `Debug`, so `expect_err` is
        // unavailable; match the outcome explicitly instead.
        let message = match resolve_orchestrators("gosti") {
            Ok(_) => panic!("gosti must not resolve when its binary is missing"),
            Err(error) => error.to_string(),
        };
        assert!(
            message.contains("not available"),
            "absent gosti binary must surface an availability error: {message}"
        );
    }
}
