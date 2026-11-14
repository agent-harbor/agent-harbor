// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The substrate-independent **resource-provider contract** —
//! Task-Resource-Management M2 (§5) and R3 self-describing discovery (§2).
//!
//! Each provider adapts one class of resource on one substrate (ZFS/Btrfs
//! snapshots+clones, AgentHarborFS-FSKit attachments+mounts, AgentHarborFS-FUSE mounts,
//! devcontainers). The shared reconciler/reaper (M3) and the CLI drive them
//! through the small [`ResourceProvider`] trait defined here. This module is
//! only the contract plus the four local implementations and their discovery;
//! the reaper loop is out of scope for M2.
//!
//! # The three requirements the contract encodes
//!
//! - **R1 — plan before allocation.** [`ResourceProvider::plan`] chooses the
//!   resource's name/id and idempotency token *before* creation, so the M1
//!   intent row (`ah-local-db::resource_intents`) is complete before any
//!   substrate mutation.
//! - **R2 — idempotent create + confirm-before-terminal.**
//!   [`ResourceProvider::create`] is idempotent by the plan's token (a re-issue
//!   never double-allocates); [`ResourceProvider::destroy`] is idempotent and
//!   safe on an already-gone resource (returns [`DestroyOutcome::AlreadyGone`]).
//! - **R3 — self-describing resources.** Every created resource carries, via
//!   the substrate's native mechanism, *both* its owning-branch id *and* an
//!   `ah-owner=<deployment-id>` marker, so [`ResourceProvider::inventory`] can
//!   reconstruct ownership from the substrate alone — with no database row.
//!
//! # Per-provider identity mechanism (R3)
//!
//! | Provider          | Owning-branch id (R3.1)                                   | `ah-owner` marker (R3.2)                          | Inventory source                                        |
//! | ----------------- | -------------------------------------------------------- | ------------------------------------------------- | ------------------------------------------------------- |
//! | AgentHarborFS-FSKit     | backing path component `agentharborfs-fskit-<branch>`          | backing path under the AH cache dir               | `hdiutil info -plist` + `mount(8)` + livefsd registry   |
//! | ZFS / Btrfs       | dataset name `…-ah_branch_<branch>` / `@ah_snapshot_<branch>` | `ah:owner=<deployment>` user property         | `zfs list -H -p -o name,ah:branch,ah:owner,creation`    |
//! | AgentHarborFS-FUSE      | mount path component `agentharborfs-fuse-<branch>`            | mount path under the AH cache dir                 | mount table (`mount(8)` / `/proc/mounts`)               |
//! | devcontainer      | container label `ah-branch=<branch>`                    | container label `ah-owner=<deployment>`           | `docker ps --filter label=ah-owner=<deployment>`        |
//!
//! Teardown is always **children before parents** (a clone before the snapshot
//! it depends on; a mount before its backing attachment before the backing
//! image). [`order_children_before_parents`] realizes this ordering from each
//! discovered resource's [`DiscoveredResource::teardown_rank`], and
//! [`ResourceProvider::destroy_all`] applies it.

use ah_process_output::ReliableOutput;
use std::time::SystemTime;

use ah_fs_snapshots_traits::{Error, Result};

pub mod agentharborfs_branch;
pub mod caching;
pub mod devcontainer;
pub mod fskit;
pub mod fuse;
pub mod scoped;
pub mod zfs_identity;

pub use agentharborfs_branch::{AgentHarborFsBranchProvider, BranchControl, BranchListEntry};
pub use caching::CachingResourceProvider;
pub use devcontainer::DevcontainerResourceProvider;
pub use fskit::FskitResourceProvider;
pub use fuse::FuseResourceProvider;
pub use scoped::ScopedInventoryProvider;
pub use zfs_identity::ZfsResourceProvider;

/// The stable label written into the substrate for the owning AH deployment
/// (R3.2). Matches the ledger's provider-independent `ah-owner` concept.
pub const AH_OWNER_KEY: &str = "ah-owner";
/// The stable label written into the substrate for the owning branch (R3.1).
pub const AH_BRANCH_KEY: &str = "ah-branch";

/// Which substrate a provider adapts. The tags line up with
/// `ah-local-db::resource_intents::ResourceProvider::as_db_str` so a discovered
/// resource maps cleanly onto its intent row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceProviderKind {
    /// AgentHarborFS on macOS FSKit (disk-image attachments, livefsd registrations).
    AgentHarborFsFskit,
    /// ZFS snapshots and clones.
    Zfs,
    /// Btrfs snapshots and subvolumes.
    Btrfs,
    /// AgentHarborFS over FUSE.
    AgentHarborFsFuse,
    /// A logical AgentHarborFS branch (`<mount>/branches/<id>`) discovered over the
    /// control transport (Task-Resource-Management M16). Distinct from
    /// [`AgentHarborFsFskit`](Self::AgentHarborFsFskit)/[`AgentHarborFsFuse`](Self::AgentHarborFsFuse):
    /// those inventory *substrate* mounts from host paths; this inventories
    /// *logical* branches from the AgentHarborFS control protocol.
    AgentHarborFsBranch,
    /// A devcontainer runtime (Docker/OCI).
    Devcontainer,
}

impl ResourceProviderKind {
    /// Stable tag, aligned with the M1 ledger's provider tags.
    pub fn as_tag(self) -> &'static str {
        match self {
            Self::AgentHarborFsFskit => "agentharborfs-fskit",
            Self::Zfs => "zfs",
            Self::Btrfs => "btrfs",
            Self::AgentHarborFsFuse => "agentharborfs-fuse",
            Self::AgentHarborFsBranch => "agentharborfs-branch",
            Self::Devcontainer => "devcontainer",
        }
    }
}

/// The plan for a single resource — its substrate name/id and idempotency
/// token chosen **before** creation (R1). This is exactly the information the
/// M1 intent row needs to be complete before any allocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourcePlan {
    /// The owning branch (ownership root).
    pub branch_id: String,
    /// The provider that will create the resource.
    pub kind: ResourceProviderKind,
    /// The substrate resource kind (e.g. `clone`, `snapshot`, `attachment`,
    /// `mount`, `container`).
    pub resource_kind: String,
    /// The planned substrate name/path, chosen up front so it already carries
    /// the owning-branch id (R3.1).
    pub planned_name: String,
    /// The stable per-resource idempotency token.
    pub idempotency_token: String,
}

/// The owner tags stamped into a resource at creation (R3): the owning branch
/// and the AH deployment id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerTags {
    /// The owning branch id (R3.1).
    pub branch_id: String,
    /// The AH deployment id (R3.2, `ah-owner`).
    pub deployment_id: String,
}

/// A handle to a created (or adopted) resource, carrying enough to destroy it
/// and to write the identity back to its intent row (R2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceHandle {
    /// The provider that owns the resource.
    pub kind: ResourceProviderKind,
    /// The substrate resource kind.
    pub resource_kind: String,
    /// The resolved substrate identity (name/path/device/container id).
    pub identity: String,
    /// The idempotency token this resource was created under.
    pub token: String,
    /// The owning branch id (R3.1).
    pub owning_branch_id: String,
    /// The AH deployment id (R3.2).
    pub deployment_id: String,
}

/// A resource discovered by [`ResourceProvider::inventory`], carrying enough
/// identity (R3) to map it back to a branch even with no database row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredResource {
    /// The provider that owns the resource.
    pub kind: ResourceProviderKind,
    /// The substrate resource kind (`clone`, `snapshot`, `attachment`,
    /// `mount`, `container`, …).
    pub resource_kind: String,
    /// The substrate identity used to destroy the resource.
    pub identity: String,
    /// The owning-branch id recovered from the substrate (R3.1); `None` when
    /// the resource is AH-owned (matched `ah-owner`) but its branch could not
    /// be parsed — a quarantine candidate for the reaper.
    pub owning_branch_id: Option<String>,
    /// The AH deployment id recovered from the substrate (R3.2), when present.
    pub deployment_id: Option<String>,
    /// Durable substrate lease identity shared by all members of one resource
    /// closure (for ZFS, the temporary clone and its origin snapshot).
    pub lease_id: Option<String>,
    /// Lease deadline recorded by the substrate. An intent-less resource is
    /// protected until this time; missing/malformed metadata receives no live
    /// protection and must pass the normal quarantine scan/age gates.
    pub lease_expires_at: Option<SystemTime>,
    /// The resource's creation time, for the reaper's age guard.
    pub creation_time: Option<SystemTime>,
    /// Teardown ordering rank: **lower is destroyed first** (children before
    /// parents). A ZFS clone (0) is destroyed before its snapshot (1); an FSKit
    /// mount (0) before its attachment (1) before its backing image (2).
    pub teardown_rank: u8,
}

/// The result of a [`ResourceProvider::destroy`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestroyOutcome {
    /// The resource was present and has now been destroyed.
    Destroyed,
    /// The resource was already gone; destroy is a safe no-op (idempotent).
    AlreadyGone,
}

/// A provider's health, per §5. `Degraded` carries a human-readable reason and
/// signals the reaper to consider [`ResourceProvider::recover`] rather than
/// destroying branches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderHealth {
    /// The substrate control plane is healthy.
    Ok,
    /// The control plane is installed but impaired (e.g. FSKit descriptor
    /// exhaustion, a ZFS probe that fails for lack of permission).
    Degraded(String),
    /// The substrate's control plane is not installed on this host at all
    /// (e.g. no `zfs` executable on `PATH`); the reason says what is missing.
    ///
    /// Distinct from [`Self::Degraded`] because an absent substrate is the
    /// normal state of most hosts for most providers: the reaper skips such a
    /// provider quietly while the ledger holds no active intent for it, and
    /// handles it exactly as `Degraded` once it does
    /// (`specs/Task-Resource-Management.md` §5).
    Unavailable(String),
}

/// The outcome of a [`ResourceProvider::recover`] escalation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoverOutcome {
    /// This provider's control plane cannot wedge; there is nothing to recover.
    NotSupported,
    /// Recovery ran but nothing needed doing (e.g. no phantoms/exhaustion).
    NoActionNeeded(String),
    /// Recovery repaired the control plane.
    Recovered(String),
}

// ---------------------------------------------------------------------------
// Reboot re-establishment (Task-Resource-Management M4, §6/§7)
// ---------------------------------------------------------------------------

/// A branch's resource, projected into the shape the daemon-startup
/// re-establishment pass needs (built from its M1 intent row): the durable
/// name/path chosen at R1 and the ephemeral identity recorded at R2 (if any).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReestablishTarget {
    /// The owning branch id (ownership root).
    pub branch_id: String,
    /// The AH deployment id (`ah-owner`) whose resources to inventory.
    pub deployment_id: String,
    /// The recorded ephemeral substrate identity (R2 write-back), if any — the
    /// device/mount/container that a reboot wipes.
    pub identity: Option<String>,
    /// The planned durable name/path (R1) — the backing image/dataset/dir/
    /// volume that a reboot **preserves**.
    pub planned_name: String,
    /// The substrate resource kind.
    pub resource_kind: String,
}

/// The durability + liveness state of a branch's resource, probed on daemon
/// startup. A reboot wipes ephemeral handles (`handle_established`) but not the
/// durable on-disk data (`durable_data_present`); the two together drive the
/// pure re-establish-vs-reap decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandleState {
    /// Whether the branch's durable on-disk data (backing image file, ZFS
    /// dataset, FUSE backing dir, named container volume) still exists.
    pub durable_data_present: bool,
    /// Whether the ephemeral handle (FSKit mount+attachment, FUSE mount, running
    /// container) is currently established.
    pub handle_established: bool,
}

/// The outcome of a [`ResourceProvider::reestablish`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReestablishOutcome {
    /// The ephemeral handle was (re-)created — re-mounted / re-attached.
    Reestablished(String),
    /// The handle was already up; nothing to do (idempotent).
    AlreadyEstablished,
    /// This provider has no separate ephemeral handle to rebuild — the durable
    /// data is directly usable once present (e.g. an auto-mounted ZFS dataset).
    NoHandleNeeded,
}

/// Whether a durable name/path still exists on disk. Pure: a name that is an
/// existing absolute filesystem path is "present"; anything else (a ZFS dataset
/// name, a container-volume label, a non-existent path) is not — providers whose
/// durable identity is not a plain path override
/// [`ResourceProvider::durable_data_present`].
///
/// "Absolute filesystem path" is judged with [`std::path::Path::is_absolute`],
/// which recognises both POSIX-style `/foo` and Windows-style `C:\foo` /
/// `\\?\C:\foo` paths. Relative-looking strings such as `tank/ah-branch_b1`
/// (ZFS dataset labels) or `ah-vol-b1` (container-volume labels) are rejected
/// even if they happen to exist as a relative path in the current working
/// directory.
pub fn durable_path_present(name: &str) -> bool {
    let path = std::path::Path::new(name);
    path.is_absolute() && path.exists()
}

/// Order a set of resources for teardown: **children before parents**, by
/// [`DiscoveredResource::teardown_rank`] (ascending, stable so equal ranks keep
/// their relative order).
pub fn order_children_before_parents(
    mut resources: Vec<DiscoveredResource>,
) -> Vec<DiscoveredResource> {
    resources.sort_by_key(|r| r.teardown_rank);
    resources
}

/// Classify a substrate command's stderr as an "already gone" signal, so
/// [`ResourceProvider::destroy`] is idempotent on an absent resource. Pure and
/// unit-tested; every provider's destroy funnels its error text through this.
pub fn is_absent_error(stderr: &str) -> bool {
    let s = stderr.to_ascii_lowercase();
    [
        "does not exist",
        "no such",
        "not found",
        "not currently mounted",
        "no matching",
        "could not find",
        "no mount point",
        "is not attached",
    ]
    .iter()
    .any(|needle| s.contains(needle))
}

/// A minimal command runner so each provider's substrate calls are injectable
/// (real shell-out in production, an in-memory fake in tests). Kept sync — the
/// substrate commands are short — and called from the providers' async methods.
///
/// Read-only queries that can run long (a whole-pool `zfs list` on a large or
/// busy pool takes minutes) go through [`run_read_only_query`] instead, which
/// uses [`Self::async_command`] so the query never pins a blocking-pool thread.
pub trait CommandRunner: Send + Sync {
    /// Run `program args…` and capture the outcome.
    fn run(&self, program: &str, args: &[&str]) -> CommandResult;

    /// The process [`Self::run`] would execute, as an async
    /// [`tokio::process::Command`], when this runner really spawns one.
    ///
    /// `None` (the default) means `run` does not spawn a real process (an
    /// in-memory fake), so [`run_read_only_query`] calls `run` on the blocking
    /// pool instead.
    fn async_command(&self, _program: &str, _args: &[&str]) -> Option<tokio::process::Command> {
        None
    }

    /// Whether `program` can be run at all on this host, i.e. whether
    /// [`Self::run`] would find it rather than fail to spawn it.
    ///
    /// A provider's `health()` asks this before probing its control plane, so
    /// it can tell a substrate that is not installed
    /// ([`ProviderHealth::Unavailable`]) from one that is installed but
    /// failing ([`ProviderHealth::Degraded`]). `true` (the default) suits an
    /// in-memory fake, which answers every program it is given.
    fn program_available(&self, _program: &str) -> bool {
        true
    }
}

/// The captured outcome of a [`CommandRunner::run`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResult {
    /// Whether the process exited 0.
    pub success: bool,
    /// Captured stdout (lossy UTF-8).
    pub stdout: String,
    /// Captured stderr (lossy UTF-8).
    pub stderr: String,
}

impl CommandResult {
    /// A synthetic failure result (e.g. the process could not be spawned).
    pub fn failure(stderr: impl Into<String>) -> Self {
        Self {
            success: false,
            stdout: String::new(),
            stderr: stderr.into(),
        }
    }

    /// The outcome of a finished (or unspawnable) `program`.
    fn from_output(program: &str, output: std::io::Result<std::process::Output>) -> Self {
        match output {
            Ok(output) => Self {
                success: output.status.success(),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            },
            Err(err) => Self::failure(format!("failed to spawn {program}: {err}")),
        }
    }
}

/// The production [`CommandRunner`]: shells out via [`std::process::Command`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(&self, program: &str, args: &[&str]) -> CommandResult {
        CommandResult::from_output(
            program,
            std::process::Command::new(program).args(args).reliable_output(),
        )
    }

    fn async_command(&self, program: &str, args: &[&str]) -> Option<tokio::process::Command> {
        let mut command = tokio::process::Command::new(program);
        command.args(args);
        Some(command)
    }

    /// Resolves `program` the way [`std::process::Command`] does for a bare
    /// name: a search of `PATH` for an executable file
    /// (<https://docs.rs/which/latest/which/fn.which.html>).
    fn program_available(&self, program: &str) -> bool {
        which::which(program).is_ok()
    }
}

/// Run a read-only substrate query (`program args…`) through `runner` without
/// holding up the process's shutdown.
///
/// A query run with [`tokio::task::spawn_blocking`] cannot be cancelled, and
/// dropping a tokio runtime waits for every blocking task to finish
/// (<https://docs.rs/tokio/latest/tokio/runtime/struct.Runtime.html#shutdown>).
/// A whole-pool `zfs list` on a large, busy pool takes minutes, so a daemon
/// that got SIGTERM during the reconciler's background scan stayed alive until
/// the scan finished, past a service manager's stop timeout. Here a runner
/// that spawns a real process runs it as an async child with
/// [`tokio::process::Command::kill_on_drop`]: when the awaiting task is dropped
/// (at runtime shutdown, or by an abort) the query is killed.
///
/// Only for queries: killing a mutating substrate command midway is not safe.
/// A runner without a real process ([`CommandRunner::async_command`] is
/// `None`) is called on the blocking pool, as before.
pub async fn run_read_only_query(
    runner: std::sync::Arc<dyn CommandRunner>,
    program: &str,
    args: Vec<String>,
) -> CommandResult {
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Some(mut command) = runner.async_command(program, &arg_refs) {
        command.kill_on_drop(true);
        return CommandResult::from_output(program, command.output().await);
    }
    let owned_program = program.to_string();
    tokio::task::spawn_blocking(move || {
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        runner.run(&owned_program, &arg_refs)
    })
    .await
    .unwrap_or_else(|error| CommandResult::failure(format!("{program} worker failed: {error}")))
}

/// The substrate-independent resource-provider contract (§5).
///
/// Object-safe (via `async_trait`) so the reaper can hold
/// `Vec<Box<dyn ResourceProvider>>`.
#[async_trait::async_trait]
pub trait ResourceProvider: Send + Sync {
    /// Which substrate this provider adapts.
    fn kind(&self) -> ResourceProviderKind;

    /// **R1.** Choose the resource's name/id and idempotency token *before*
    /// creation, so the intent row is complete before allocation.
    fn plan(&self, branch_id: &str) -> ResourcePlan;

    /// **R2/R3.** Create the resource, idempotent by `plan.idempotency_token`
    /// (a re-issue never double-allocates), stamping the owning-branch id and
    /// `ah-owner=<deployment>` via the substrate's native mechanism.
    async fn create(&self, plan: &ResourcePlan, owner: &OwnerTags) -> Result<ResourceHandle>;

    /// **R3.** List everything `deployment_id` owns on this substrate, each
    /// carrying enough identity to map back to a branch — independent of any
    /// database row.
    async fn inventory(&self, deployment_id: &str) -> Result<Vec<DiscoveredResource>>;

    /// **R3, restricted.** Like [`inventory`](Self::inventory), but asked only
    /// about the exact substrate names in `targets`.
    ///
    /// This answers "which of *these* resources are up", which is all the
    /// daemon's **startup** passes need: both the M4 re-establishment pass and
    /// M3's intent matching consult the inventory per ledger row, never to
    /// enumerate strangers. A substrate whose full enumeration is expensive
    /// (ZFS: one whole-pool `zfs list` behind a pool-wide lock) overrides this
    /// with a genuinely targeted query, which is what keeps that enumeration
    /// off the path the daemon awaits before writing its PID file.
    ///
    /// The default enumerates everything and filters, so every provider is
    /// correct without changes; only providers that can do better override it.
    /// An absent target is a normal answer, not an error: it is precisely the
    /// signal re-establishment looks for, so an implementation must report the
    /// names that *do* exist rather than failing the whole query.
    ///
    /// The result is **not** an inventory: it cannot be used to discover
    /// resources no caller named, and a caching decorator must never store it
    /// where a later [`inventory`](Self::inventory) could serve it.
    async fn inventory_targets(
        &self,
        deployment_id: &str,
        targets: &[String],
    ) -> Result<Vec<DiscoveredResource>> {
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let discovered = self.inventory(deployment_id).await?;
        Ok(discovered
            .into_iter()
            .filter(|resource| targets.contains(&resource.identity))
            .collect())
    }

    /// The exact substrate names a **startup** inventory may be restricted to
    /// for `intents` (the ledger's active rows for this provider), or `None`
    /// when this provider has no cheaper targeted query and should keep
    /// enumerating everything.
    ///
    /// The returned set must cover **every** name each intent's closure can
    /// occupy, not just its `planned_name`/`identity`: a ZFS workspace closure
    /// owns both its clone and the private origin snapshot whose name the
    /// ledger only records implicitly. Under-reporting a name would hide a live
    /// resource from the pass that must adopt or tear it down, so an
    /// implementation that cannot derive a complete set returns `None` and
    /// falls back to the full enumeration.
    fn startup_inventory_scope(&self, _intents: &[ReestablishTarget]) -> Option<Vec<String>> {
        None
    }

    /// Destroy one resource. **Idempotent**: safe on an already-gone resource
    /// (returns [`DestroyOutcome::AlreadyGone`]).
    async fn destroy(&self, target: &DiscoveredResource) -> Result<DestroyOutcome>;

    /// The resource's creation time, for the reaper's age guard. Defaults to
    /// the value inventory recorded.
    fn creation_time(&self, resource: &DiscoveredResource) -> Option<SystemTime> {
        resource.creation_time
    }

    /// Whether a discovered resource being **present in this provider's
    /// inventory** is itself proof that its owning branch is alive
    /// (Task-Resource-Management M16). Defaults to `false`.
    ///
    /// For a substrate resource (an FSKit/FUSE mount, a ZFS clone), presence is
    /// **not** owner liveness: the mount can outlive the crashed session that
    /// owns it, and the salvage window must still expire so the reaper reclaims
    /// it. But a *logical* AgentHarborFS branch has no separate owning session — the
    /// branch *is* its own ownership root, so its appearance in the
    /// control-transport branch inventory is exactly the heartbeat that proves
    /// the owner lives. When this returns `true`, the reconciler refreshes the
    /// owning branch's `last_seen` for every matched resource *before* the reap
    /// decision, so a still-listed branch is never reaped past the salvage
    /// window (and, conversely, a branch that has actually been deleted — and so
    /// is no longer listed — is left unmatched and reaped as normal).
    fn renews_owner_on_match(&self) -> bool {
        false
    }

    /// The substrate control-plane health. Defaults to healthy for substrates
    /// that cannot wedge.
    async fn health(&self) -> ProviderHealth {
        ProviderHealth::Ok
    }

    /// A gated escalation that repairs the substrate without destroying live
    /// branches (e.g. the FSKit `reset-fskitd`). Defaults to
    /// [`RecoverOutcome::NotSupported`].
    async fn recover(&self) -> Result<RecoverOutcome> {
        Ok(RecoverOutcome::NotSupported)
    }

    /// **M4 (§6).** Whether the branch's durable on-disk data still exists — the
    /// data a reboot preserves (backing image file, ZFS dataset, FUSE backing
    /// dir, named container volume), independent of whether the ephemeral handle
    /// is up. The daemon-startup re-establishment pass uses this to decide
    /// whether to re-mount/re-attach (data present) or reap the intent (data
    /// gone). Defaults to a plain filesystem-path existence check on the planned
    /// durable name; providers whose durable identity is not a path (ZFS,
    /// devcontainer) override this.
    async fn durable_data_present(&self, target: &ReestablishTarget) -> Result<bool> {
        Ok(durable_path_present(&target.planned_name))
    }

    /// **M4 (§6/§7).** Re-establish the ephemeral handle (re-mount FSKit /
    /// re-attach device / re-mount FUSE / re-create container) for a branch
    /// whose durable data is present but whose handle a reboot wiped.
    /// **Idempotent.** Defaults to [`ReestablishOutcome::NoHandleNeeded`] for
    /// substrates that expose the durable data directly (e.g. an auto-mounted
    /// dataset); providers with a separate ephemeral handle override this.
    async fn reestablish(&self, _target: &ReestablishTarget) -> Result<ReestablishOutcome> {
        Ok(ReestablishOutcome::NoHandleNeeded)
    }

    /// Destroy a whole resource closure **children before parents**, idempotent
    /// throughout. Orders by [`DiscoveredResource::teardown_rank`] and destroys
    /// in that order, returning each resource's identity and outcome.
    async fn destroy_all(
        &self,
        resources: &[DiscoveredResource],
    ) -> Result<Vec<(String, DestroyOutcome)>> {
        let ordered = order_children_before_parents(resources.to_vec());
        let mut outcomes = Vec::with_capacity(ordered.len());
        for resource in ordered {
            let outcome = self.destroy(&resource).await?;
            outcomes.push((resource.identity, outcome));
        }
        Ok(outcomes)
    }

    /// Renew an exact live resource closure. Only lease-bearing providers
    /// override this; callers must supply the durable branch/token identity and
    /// a future deadline. Renewal is never inferred from expiry alone.
    async fn renew_lease(
        &self,
        _resources: &[DiscoveredResource],
        _branch_id: &str,
        _token: &str,
        _deployment_id: &str,
        _new_expiry: SystemTime,
    ) -> Result<()> {
        Err(Error::provider("provider does not support lease renewal"))
    }

    /// Drop any cached [`ResourceProvider::inventory`] scan, forcing the next
    /// `inventory` call to re-read the substrate. Defaults to a no-op: plain
    /// providers scan on every call, so there is nothing to drop. Caching
    /// decorators (e.g. [`caching::CachingResourceProvider`]) override this.
    /// The periodic reconcile loop calls it at the top of every tick so
    /// externally caused substrate drift between ticks is never hidden.
    fn invalidate_inventory_cache(&self) {}
}

/// Helper for providers: build the `ah-owner` / `ah-branch` label pairs a
/// substrate that supports key/value tags should stamp (R3). Returned as a
/// stable-ordered vec so callers can splat them onto a command line.
pub fn owner_label_pairs(owner: &OwnerTags) -> Vec<(String, String)> {
    vec![
        (AH_OWNER_KEY.to_string(), owner.deployment_id.clone()),
        (AH_BRANCH_KEY.to_string(), owner.branch_id.clone()),
    ]
}

/// Guard used by every provider `plan`: reject a branch id that cannot be
/// embedded in a substrate name without breaking the round-trip (R3.1). A valid
/// id is non-empty and made of `[A-Za-z0-9_.-]` — the intersection accepted by
/// ZFS names, path components, and container labels.
pub fn validate_embeddable_branch_id(branch_id: &str) -> Result<()> {
    if branch_id.is_empty() {
        return Err(Error::provider("branch id must not be empty"));
    }
    if let Some(bad) = branch_id
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
    {
        return Err(Error::provider(format!(
            "branch id {branch_id:?} contains character {bad:?} that cannot be embedded in a \
             substrate identity; use [A-Za-z0-9_.-]"
        )));
    }
    Ok(())
}

/// Construct the local resource providers for this host's daemon reconciler /
/// re-establishment pass (M3/M4 wiring). The set is deployment-configurable so
/// a daemon never shells out to a substrate that is not in use:
///
/// - **AgentHarborFS-FSKit** — macOS only (the FSKit control plane).
/// - **AgentHarborFS-FUSE** — all Unix hosts (mount-table inventory is cheap and
///   non-destructive on a host with no AH FUSE mounts).
/// - **ZFS** — always for property-tagged recovery. A configured
///   `AH_ZFS_BASE_DATASET` narrows planning and inventory but does not enable
///   this recovery registry to allocate outside the durable ledger path.
/// - **devcontainer** — only when `AH_ENABLE_DEVCONTAINER_RECLAIM` is set (the
///   Docker reclaim path is opt-in).
///
/// Every provider inventories gracefully (an empty list) when its substrate
/// tooling is absent, so an over-broad set is safe — this factory only trims
/// needless process spawns.
pub fn local_resource_providers() -> Vec<Box<dyn ResourceProvider>> {
    local_resource_providers_with_branch_control(None)
}

/// Like [`local_resource_providers`], but additionally registers an
/// [`AgentHarborFsBranchProvider`] when a control-transport [`BranchControl`] is
/// injected (Task-Resource-Management M16).
///
/// The logical-branch provider needs the AgentHarborFS control-transport client to
/// list/delete branches. `ah-fs-snapshots` cannot depend on the crate that owns
/// that client (`ah-cli`) without a dependency cycle, so ownership is inverted:
/// the caller that *does* own the transport (the CLI / daemon that constructs
/// the reconciler) builds a concrete [`BranchControl`] and injects it here. When
/// `branch_control` is `None`, the branch provider is simply omitted — every
/// other provider is unchanged.
pub fn local_resource_providers_with_branch_control(
    branch_control: Option<std::sync::Arc<dyn BranchControl>>,
) -> Vec<Box<dyn ResourceProvider>> {
    let mut providers: Vec<Box<dyn ResourceProvider>> = Vec::new();

    #[cfg(target_os = "macos")]
    {
        providers.push(Box::new(FskitResourceProvider::new()));
    }

    #[cfg(unix)]
    {
        providers.push(Box::new(FuseResourceProvider::new()));
    }

    let configured_zfs_base =
        std::env::var("AH_ZFS_BASE_DATASET").ok().filter(|base| !base.trim().is_empty());
    let zfs_provider = local_zfs_recovery_provider(configured_zfs_base);
    providers.push(Box::new(zfs_provider));

    if std::env::var_os("AH_ENABLE_DEVCONTAINER_RECLAIM").is_some() {
        providers.push(Box::new(DevcontainerResourceProvider::new()));
    }

    if let Some(control) = branch_control {
        providers.push(Box::new(AgentHarborFsBranchProvider::new(control)));
    }

    providers
}

fn local_zfs_recovery_provider(configured_base: Option<String>) -> ZfsResourceProvider {
    configured_base
        .map(ZfsResourceProvider::new)
        .unwrap_or_else(ZfsResourceProvider::recovery)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailureLog(std::path::PathBuf);

    impl Drop for FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.0.display()
                );
            }
        }
    }

    /// The production runner resolves programs on `PATH`: a name nothing
    /// provides is unavailable, one every Unix host has is available.
    #[test]
    fn system_runner_program_available_follows_path() {
        assert!(!SystemCommandRunner.program_available("ah-no-such-program-0f3c9d"));
        #[cfg(unix)]
        assert!(SystemCommandRunner.program_available("sh"));
    }

    fn test_log(name: &str) -> std::path::PathBuf {
        let log_dir = std::path::Path::new("target/test-logs/ah-fs-snapshots-provider");
        std::fs::create_dir_all(log_dir).expect("create provider test log directory");
        let log = log_dir.join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after Unix epoch")
                .as_nanos()
        ));
        std::fs::write(&log, format!("resource-provider regression: {name}\n"))
            .expect("write provider test log");
        log
    }

    /// Regression: a long read-only substrate query must not keep the process
    /// alive past shutdown. `ah server start` got SIGTERM while the
    /// reconciler's background whole-pool `zfs list` (minutes on a large pool)
    /// ran on the blocking pool; dropping the runtime waited for it, so the hub
    /// "ignored" SIGTERM. A query still running when the runtime drops is
    /// killed instead, and the drop returns promptly.
    #[cfg(unix)]
    #[test]
    fn read_only_query_is_killed_at_runtime_shutdown() {
        let log = test_log("read_only_query_is_killed_at_runtime_shutdown");
        let _report = FailureLog(log.clone());
        let tmp = tempfile::tempdir().expect("tempdir");
        let started_marker = tmp.path().join("started");
        let script = format!("touch '{}'; exec sleep 120", started_marker.display());

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("build runtime");
        let query = runtime.spawn(run_read_only_query(
            std::sync::Arc::new(SystemCommandRunner),
            "sh",
            vec!["-c".to_string(), script],
        ));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !started_marker.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the query process never started"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!query.is_finished(), "the query must still be running");

        let shutdown_started = std::time::Instant::now();
        drop(runtime);
        let shutdown = shutdown_started.elapsed();
        let _ = std::fs::write(&log, format!("runtime drop took {shutdown:?}\n"));
        assert!(
            shutdown < std::time::Duration::from_secs(20),
            "dropping the runtime waited {shutdown:?} for a running read-only query"
        );
    }

    /// A runner without a real process (the in-memory fakes) still answers
    /// through [`CommandRunner::run`].
    #[tokio::test]
    async fn read_only_query_uses_run_for_a_fake_runner() {
        struct Fake;
        impl CommandRunner for Fake {
            fn run(&self, program: &str, args: &[&str]) -> CommandResult {
                CommandResult {
                    success: true,
                    stdout: format!("{program} {}", args.join(" ")),
                    stderr: String::new(),
                }
            }
        }
        let out = run_read_only_query(
            std::sync::Arc::new(Fake),
            "zfs",
            vec!["list".to_string(), "-H".to_string()],
        )
        .await;
        assert!(out.success);
        assert_eq!(out.stdout, "zfs list -H");
    }

    /// The real runner's async path reports exit status and output like `run`.
    #[cfg(unix)]
    #[tokio::test]
    async fn read_only_query_reports_real_process_outcome() {
        let ok = run_read_only_query(
            std::sync::Arc::new(SystemCommandRunner),
            "sh",
            vec!["-c".to_string(), "printf out; printf err >&2".to_string()],
        )
        .await;
        assert_eq!(
            ok,
            CommandResult {
                success: true,
                stdout: "out".to_string(),
                stderr: "err".to_string(),
            }
        );
        let failed = run_read_only_query(
            std::sync::Arc::new(SystemCommandRunner),
            "sh",
            vec!["-c".to_string(), "exit 3".to_string()],
        )
        .await;
        assert!(!failed.success);
        let unspawnable = run_read_only_query(
            std::sync::Arc::new(SystemCommandRunner),
            "/nonexistent/ah-no-such-program",
            Vec::new(),
        )
        .await;
        assert!(!unspawnable.success);
        assert!(unspawnable.stderr.starts_with("failed to spawn"));
    }

    fn res(kind: &str, identity: &str, rank: u8) -> DiscoveredResource {
        DiscoveredResource {
            kind: ResourceProviderKind::Zfs,
            resource_kind: kind.to_string(),
            identity: identity.to_string(),
            owning_branch_id: None,
            deployment_id: None,
            lease_id: None,
            lease_expires_at: None,
            creation_time: None,
            teardown_rank: rank,
        }
    }

    #[test]
    fn order_children_before_parents_is_rank_ascending_and_stable() {
        let ordered = order_children_before_parents(vec![
            res("snapshot", "pool/ds@ah_snapshot_b", 1),
            res("clone", "pool/ds-ah_branch_b", 0),
            res("snapshot", "pool/ds@ah_snapshot_a", 1),
        ]);
        let identities: Vec<&str> = ordered.iter().map(|r| r.identity.as_str()).collect();
        // The clone (child, rank 0) comes first; the two snapshots keep their
        // original relative order (stable).
        assert_eq!(
            identities,
            vec![
                "pool/ds-ah_branch_b",
                "pool/ds@ah_snapshot_b",
                "pool/ds@ah_snapshot_a",
            ]
        );
    }

    #[test]
    fn absent_error_classification() {
        let log_dir = std::path::Path::new("target/test-logs/ah-fs-snapshots-provider");
        std::fs::create_dir_all(log_dir).expect("create provider test log directory");
        let log = log_dir.join(format!(
            "absent-error-classification-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after Unix epoch")
                .as_nanos()
        ));
        std::fs::write(&log, "classifying absent and authorization failures\n")
            .expect("write provider test log");
        assert!(is_absent_error(
            "cannot open 'tank/x': dataset does not exist"
        ));
        assert!(is_absent_error("umount: /mnt/x: not currently mounted"));
        assert!(is_absent_error(
            "Error: No such container: ah-devcontainer-b"
        ));
        assert!(is_absent_error(
            "hdiutil: detach: /dev/disk9 is not attached"
        ));
        assert!(!is_absent_error("permission denied"));
        assert!(
            !is_absent_error("cannot open 'tank/x': permission denied"),
            "a ZFS authorization failure must never confirm absence; log={}",
            log.display()
        );
        assert!(!is_absent_error("device busy"));
    }

    #[test]
    fn embeddable_branch_id_guard() {
        assert!(validate_embeddable_branch_id("ah_12345_678_0").is_ok());
        assert!(validate_embeddable_branch_id("branch-a.1").is_ok());
        assert!(validate_embeddable_branch_id("").is_err());
        assert!(validate_embeddable_branch_id("bad/slash").is_err());
        assert!(validate_embeddable_branch_id("bad space").is_err());
    }

    #[test]
    fn durable_path_present_is_absolute_path_existence() {
        // A real absolute path that exists.
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("backing.img");
        std::fs::write(&file, b"x").expect("write");
        assert!(durable_path_present(&file.to_string_lossy()));
        // A non-existent absolute path.
        assert!(!durable_path_present("/no/such/agent-harbor/backing.img"));
        // A non-path durable identity (ZFS dataset / container volume label).
        assert!(!durable_path_present("tank/ah-branch_b1"));
        assert!(!durable_path_present("ah-vol-b1"));
    }

    #[test]
    fn owner_labels_are_stable_ordered() {
        let pairs = owner_label_pairs(&OwnerTags {
            branch_id: "b1".to_string(),
            deployment_id: "dep1".to_string(),
        });
        assert_eq!(
            pairs,
            vec![
                ("ah-owner".to_string(), "dep1".to_string()),
                ("ah-branch".to_string(), "b1".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn production_reconciler_zfs_provider_cannot_allocate_without_durable_intent() {
        let log = test_log("production-reconciler-zfs-recovery-only");
        let _failure_log = FailureLog(log.clone());
        let provider = local_zfs_recovery_provider(Some("tank/agent-harbor".to_string()));
        let plan = provider.plan("session-123");
        let error = provider
            .create(
                &plan,
                &OwnerTags {
                    branch_id: "session-123".to_string(),
                    deployment_id: "deployment-456".to_string(),
                },
            )
            .await
            .expect_err("production reconciler provider must reject raw ZFS allocation");

        std::fs::write(
            &log,
            format!(
                "planned_name={}\nidempotency_token={}\nerror={error}\n",
                plan.planned_name, plan.idempotency_token
            ),
        )
        .expect("write production recovery-only evidence");
        assert!(
            error.to_string().contains("recovery-only provider")
                && error.to_string().contains("ledger-backed durable allocator"),
            "raw production allocation did not fail closed: {error}; log={}",
            log.display()
        );
    }
}
