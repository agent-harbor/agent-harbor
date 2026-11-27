// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah snapshot`: snapshots of a workspace or branch.
//!
//! With `--remote-server`, each subcommand is the server's (`/api/v1/snapshots`)
//! and unchanged. Without one, `create`, `list`, `show` and `delete` work on
//! this host (`specs/CLI/snapshot.md` § `ah snapshot`, G1-4): `create`
//! captures through the shared provider selection and records the snapshot,
//! with the branch it was taken of, in the local starting-point store, which
//! is where `ah branch create --from-snapshot <id>` resolves it.

use ah_rest_api_contract::{CreateSnapshotRequest, ListSnapshotsQuery};
use anyhow::Result;
use clap::{Args, Subcommand};

use crate::config::Config;
use crate::rest_cli::{RestTargetArgs, print_json, write_stdout, write_stdout_line};

#[derive(Debug, Clone, Args)]
pub struct SnapshotArgs {
    #[command(subcommand)]
    pub command: SnapshotCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum SnapshotCommands {
    /// List task-management snapshots.
    List(SnapshotListArgs),
    /// Create a snapshot from a workspace or session.
    Create(SnapshotCreateArgs),
    /// Show snapshot metadata.
    Show(SnapshotShowArgs),
    /// Delete snapshot metadata and stored content.
    Delete(SnapshotDeleteArgs),
    /// Diff two snapshots.
    Diff(SnapshotDiffArgs),
}

#[derive(Debug, Clone, Args)]
pub struct SnapshotListArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long = "workspace-path")]
    pub workspace_path: Option<String>,
    #[arg(long = "session")]
    pub session_id: Option<String>,
    #[arg(long = "branch")]
    pub branch_id: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct SnapshotCreateArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long = "workspace-path")]
    pub workspace_path: Option<String>,
    #[arg(long = "session")]
    pub session_id: Option<String>,
    #[arg(long = "branch")]
    pub branch_id: Option<String>,
    #[arg(long)]
    pub name: Option<String>,
    /// Filesystem snapshot provider for a local capture (default: the
    /// `fs-snapshots` setting, else `auto`). A `--branch` snapshot uses the
    /// branch's own provider.
    #[arg(long = "fs-snapshots", value_enum)]
    pub fs_snapshots: Option<crate::tui::FsSnapshotsType>,
}

#[derive(Debug, Clone, Args)]
pub struct SnapshotShowArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub snapshot_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct SnapshotDeleteArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub snapshot_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct SnapshotDiffArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Later snapshot.
    pub snapshot_id: String,
    /// Earlier snapshot used as the `against` side.
    pub against: String,
}

impl SnapshotArgs {
    pub async fn run(self, config: &Config, json: bool) -> Result<()> {
        match self.command {
            SnapshotCommands::List(args) => args.run(config, json).await,
            SnapshotCommands::Create(args) => args.run(config, json).await,
            SnapshotCommands::Show(args) => args.run(config, json).await,
            SnapshotCommands::Delete(args) => args.run(config, json).await,
            SnapshotCommands::Diff(args) => args.run(config, json).await,
        }
    }
}

impl SnapshotListArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        if self.rest.remote_server.is_none() {
            return local::list(self, json).await;
        }
        let target = self.rest.client(config)?;
        let response = target
            .rest_client()
            .list_snapshots(Some(&ListSnapshotsQuery {
                workspace_path: self.workspace_path,
                session_id: self.session_id,
                branch_id: self.branch_id,
            }))
            .await?;
        if json {
            print_json(&response)
        } else {
            for snapshot in response.snapshots {
                write_stdout_line(format!(
                    "{}\t{}\t{}",
                    snapshot.id, snapshot.content_id, snapshot.workspace_path
                ))?;
            }
            Ok(())
        }
    }
}

impl SnapshotCreateArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        if self.rest.remote_server.is_none() {
            return local::create(self, json).await;
        }
        let target = self.rest.client(config)?;
        let response = target
            .rest_client()
            .create_snapshot(&CreateSnapshotRequest {
                workspace_path: self.workspace_path,
                session_id: self.session_id,
                branch_id: self.branch_id,
                name: self.name,
            })
            .await?;
        if json {
            print_json(&response)
        } else {
            write_stdout_line(response.id)
        }
    }
}

impl SnapshotShowArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        if self.rest.remote_server.is_none() {
            return local::show(&self.snapshot_id, json).await;
        }
        let target = self.rest.client(config)?;
        let response = target.rest_client().get_snapshot(&self.snapshot_id).await?;
        if json {
            print_json(&response)
        } else {
            write_stdout_line(format!("{} {}", response.id, response.content_id))
        }
    }
}

impl SnapshotDeleteArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        if self.rest.remote_server.is_none() {
            return local::delete(&self.snapshot_id, json).await;
        }
        let target = self.rest.client(config)?;
        let response = target.rest_client().delete_snapshot(&self.snapshot_id).await?;
        if json {
            print_json(&response)
        } else {
            write_stdout_line(format!("deleted {}", response.id))
        }
    }
}

impl SnapshotDiffArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response =
            target.rest_client().diff_snapshots(&self.snapshot_id, &self.against).await?;
        if json {
            print_json(&response)
        } else {
            write_stdout(response.diff)
        }
    }
}

/// The local form of `ah snapshot` (`specs/CLI/snapshot.md` § `ah snapshot`).
///
/// A local snapshot is a dirty starting point of the captured path, recorded
/// in the local starting-point store (the one `--from-snapshot` resolves), with
/// [`SOURCE_BRANCH_META`] naming the branch it was taken of and
/// [`LOCAL_SNAPSHOT_META`] marking it as made by `ah snapshot create`.
pub(crate) mod local {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use ah_domain_types::starting_point::StorageBackend;
    use ah_fs_snapshots::{PreparedWorkspace, SnapshotProviderKind, WorkingCopyMode};
    use ah_local_db::{Database, StartingPointRecord, StartingPointStore, TenantContext};
    use ah_starting_point::HostFsStartingPointProvider;
    use ah_starting_point::provider::StartingPointProvider;
    use anyhow::{Context, Result, bail};
    use serde_json::json;

    use super::{SnapshotCreateArgs, SnapshotListArgs};
    use crate::rest_cli::{print_json, write_stdout_line};
    use crate::tui::FsSnapshotsType;

    /// Snapshot metadata key: the branch the snapshot was taken of.
    pub(crate) const SOURCE_BRANCH_META: &str = "ah.snapshot.source_branch_id";
    /// Snapshot metadata key: present on snapshots `ah snapshot create` made.
    pub(crate) const LOCAL_SNAPSHOT_META: &str = "ah.snapshot.local";
    /// Snapshot metadata key: the `--name` given to `ah snapshot create`.
    const NAME_META: &str = "ah.snapshot.name";

    /// The branch a recorded snapshot was taken of, if any.
    pub(crate) fn source_branch(record: &StartingPointRecord) -> Option<String> {
        meta(record).and_then(|meta| meta.get(SOURCE_BRANCH_META).cloned())
    }

    fn meta(record: &StartingPointRecord) -> Option<HashMap<String, String>> {
        match serde_json::from_str::<StorageBackend>(&record.storage_json).ok()? {
            StorageBackend::FsSnapshot { snapshot_meta, .. } => Some(snapshot_meta),
        }
    }

    fn provider_kind(record: &StartingPointRecord) -> Option<SnapshotProviderKind> {
        match serde_json::from_str::<StorageBackend>(&record.storage_json).ok()? {
            StorageBackend::FsSnapshot { provider_kind, .. } => Some(provider_kind),
        }
    }

    /// The provider's own name for the snapshot (a ZFS snapshot's full name,
    /// an AgentHarborFS snapshot id, …).
    fn snapshot_id(record: &StartingPointRecord) -> Option<String> {
        match serde_json::from_str::<StorageBackend>(&record.storage_json).ok()? {
            StorageBackend::FsSnapshot { snapshot_id, .. } => Some(snapshot_id),
        }
    }

    fn provider_name(kind: &SnapshotProviderKind) -> String {
        format!("{kind:?}").to_lowercase()
    }

    fn record_json(record: &StartingPointRecord) -> serde_json::Value {
        let meta = meta(record).unwrap_or_default();
        json!({
            "id": record.id,
            "snapshot_id": snapshot_id(record),
            "provider": provider_kind(record).as_ref().map(provider_name),
            "workspace_path": record.repo_url,
            "source_branch_id": meta.get(SOURCE_BRANCH_META),
            "name": meta.get(NAME_META),
            "created_at": record.created_at,
        })
    }

    fn is_local_snapshot(record: &StartingPointRecord) -> bool {
        meta(record).is_some_and(|meta| meta.contains_key(LOCAL_SNAPSHOT_META))
    }

    async fn open_store() -> Result<(Database, TenantContext)> {
        let db = Database::open_default()
            .await
            .context("Failed to open the local snapshot records")?;
        Ok((db, TenantContext::default()))
    }

    /// What `create` captures: the path, the branch it belongs to, and the
    /// provider a branch's snapshot must use.
    async fn capture_target(
        args: &SnapshotCreateArgs,
    ) -> Result<(PathBuf, Option<String>, Option<SnapshotProviderKind>)> {
        if let Some(branch) = &args.branch_id {
            if args.workspace_path.is_some() {
                bail!("`ah snapshot create` takes --branch or --workspace-path, not both");
            }
            let workspace = crate::rest_branch_cmd::recorded_branch_workspace(branch)
                .await?
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "no live branch {branch} is recorded on this host; see `ah branch list`"
                    )
                })?;
            let kind = crate::continuous_snapshots::parse_selector(&workspace.provider)
                .map(|selector| selector.provider_kind());
            // An interpose branch is reached through the daemon its record
            // names, not through a path: the provider snapshots it there, by
            // its daemon branch id, and records the socket and the source
            // path so a later `ah branch create --from-snapshot` in another
            // process branches it through the same daemon.
            if let Some((endpoint, daemon_branch)) = workspace.interpose_binding() {
                // Safety: set before the capture, the only reader, starts; no
                // thread of this command reads them concurrently.
                unsafe {
                    std::env::set_var(crate::branch_context::ENV_INTERPOSE_SOCKET, endpoint);
                    std::env::set_var(
                        crate::branch_context::ENV_INTERPOSE_BRANCH_ID,
                        daemon_branch,
                    );
                }
                return Ok((
                    PathBuf::from(&workspace.source_path),
                    Some(workspace.branch_id),
                    kind,
                ));
            }
            // The provider path: where a snapshot of this branch resolves
            // (the bound view's source path is the branch only inside it).
            return Ok((
                PathBuf::from(&workspace.exec_path),
                Some(workspace.branch_id),
                kind,
            ));
        }
        let path = match &args.workspace_path {
            Some(path) => PathBuf::from(path),
            None => std::env::current_dir().context("Failed to get current directory")?,
        };
        let path = dunce::canonicalize(&path)
            .with_context(|| format!("resolve snapshot source {}", path.display()))?;
        // Inside a branch, a path in its working copy is that branch's: the
        // snapshot is of the branch, at its provider path.
        let enclosing = crate::rest_branch_cmd::enclosing_branch_id();
        match enclosing {
            Some(branch) => {
                let at = crate::branch_context::enclosing_provider_path(&path)
                    .unwrap_or_else(|| path.clone());
                Ok((at, Some(branch), None))
            }
            None => Ok((path, None, None)),
        }
    }

    pub(crate) async fn create(args: SnapshotCreateArgs, json_output: bool) -> Result<()> {
        if args.session_id.is_some() {
            bail!(
                "`ah snapshot create --session` names a server session and needs --remote-server"
            );
        }
        let (path, source_branch, branch_kind) = capture_target(&args).await?;
        let requested = args
            .fs_snapshots
            .or_else(crate::continuous_snapshots::configured_fs_snapshots)
            .unwrap_or(FsSnapshotsType::Auto);
        // A6: AgentHarborFS interpose on Windows needs the long-lived
        // interpose daemon (WA3d); until then a capture there fails closed,
        // as `ah branch create` does, before any host is started. A session
        // subset takes the fallback with this reason (Q6).
        if let Some(refusal) =
            crate::rest_branch_cmd::windows_interpose_refusal(Some(requested), cfg!(windows))
        {
            bail!("{refusal}");
        }
        let kind = match (branch_kind, requested) {
            (Some(kind), FsSnapshotsType::Auto) => kind,
            _ => {
                let (effective, _diagnostic) =
                    crate::agent::workspace::resolve_workspace_prepare_fs_snapshots(
                        requested,
                        WorkingCopyMode::CowOverlay,
                        crate::agent::workspace::detect_best_cow_provider(&path),
                    );
                effective.provider_kind()
            }
        };
        if matches!(kind, SnapshotProviderKind::Disable) {
            bail!("filesystem snapshots are disabled (`fs-snapshots = disable`)");
        }
        // A selector that names an AgentHarborFS transport is honoured, as
        // `ah branch create` honours it: the kind alone would take the
        // platform's default transport (FUSE on Linux), and an interpose
        // capture of a plain directory needs a session of the interpose
        // transport (WA3b, a session subset's baseline).
        let fs_provider: Box<dyn ah_fs_snapshots::FsSnapshotProvider> = match (&kind, requested) {
            (SnapshotProviderKind::AgentHarborFs, FsSnapshotsType::AgentHarborFsInterpose) => {
                Box::new(ah_fs_snapshots::AgentHarborFsProvider::with_mode(
                    ah_fs_snapshots::AgentHarborFsMode::Interpose,
                ))
            }
            (SnapshotProviderKind::AgentHarborFs, FsSnapshotsType::AgentHarborFsFskit) => {
                Box::new(ah_fs_snapshots::AgentHarborFsProvider::with_mode(
                    ah_fs_snapshots::AgentHarborFsMode::FSKit,
                ))
            }
            _ => ah_fs_snapshots::provider_for_kind(&path, kind.clone())
                .with_context(|| format!("select a snapshot provider for {}", path.display()))?,
        };
        let kind = fs_provider.kind();
        let (db, tenant) = open_store().await?;
        let provider = HostFsStartingPointProvider::persistent(fs_provider, &db, &tenant);
        let workspace = PreparedWorkspace {
            exec_path: path.clone(),
            working_copy: WorkingCopyMode::InPlace,
            provider: kind.clone(),
            cleanup_token: String::new(),
        };
        let mut meta = HashMap::from([(LOCAL_SNAPSHOT_META.to_string(), "1".to_string())]);
        if let Some(branch) = &source_branch {
            meta.insert(SOURCE_BRANCH_META.to_string(), branch.clone());
        }
        if let Some(name) = &args.name {
            meta.insert(NAME_META.to_string(), name.clone());
        }
        let captured = provider
            .capture_snapshot(&workspace, meta)
            .await
            .with_context(|| format!("capture a snapshot of {}", path.display()))?;
        let record = StartingPointStore::for_database(&db, &tenant)
            .get(captured.id.as_str())
            .await?
            .context("the captured snapshot was not recorded")?;
        if json_output {
            print_json(&record_json(&record))
        } else {
            write_stdout_line(record.id)
        }
    }

    pub(crate) async fn list(args: SnapshotListArgs, json_output: bool) -> Result<()> {
        if args.session_id.is_some() {
            bail!("`ah snapshot list --session` names a server session and needs --remote-server");
        }
        let (db, tenant) = open_store().await?;
        let branch = match &args.branch_id {
            Some(branch) => Some(
                crate::rest_branch_cmd::recorded_branch_workspace(branch)
                    .await?
                    .map(|workspace| workspace.branch_id)
                    .unwrap_or_else(|| branch.clone()),
            ),
            None => None,
        };
        let records: Vec<_> = StartingPointStore::for_database(&db, &tenant)
            .list_all()
            .await?
            .into_iter()
            .filter(is_local_snapshot)
            .filter(|record| branch.is_none() || source_branch(record) == branch)
            .filter(|record| {
                args.workspace_path.as_deref().is_none_or(|path| record.repo_url == path)
            })
            .collect();
        if json_output {
            print_json(&json!({ "snapshots": records.iter().map(record_json).collect::<Vec<_>>() }))
        } else {
            for record in &records {
                write_stdout_line(format!(
                    "{}\t{}\t{}",
                    record.id,
                    source_branch(record).unwrap_or_else(|| "-".to_string()),
                    record.repo_url
                ))?;
            }
            Ok(())
        }
    }

    async fn local_record(
        store: &StartingPointStore,
        snapshot_id: &str,
    ) -> Result<StartingPointRecord> {
        store.get(snapshot_id).await?.filter(is_local_snapshot).ok_or_else(|| {
            anyhow::anyhow!(
                "no local snapshot {snapshot_id}; see `ah snapshot list` (a server's snapshots \
                 need --remote-server)"
            )
        })
    }

    pub(crate) async fn show(snapshot_id: &str, json_output: bool) -> Result<()> {
        let (db, tenant) = open_store().await?;
        let record =
            local_record(&StartingPointStore::for_database(&db, &tenant), snapshot_id).await?;
        if json_output {
            print_json(&record_json(&record))
        } else {
            let value = record_json(&record);
            for key in [
                "id",
                "provider",
                "workspace_path",
                "source_branch_id",
                "name",
                "created_at",
            ] {
                if let Some(text) = value[key].as_str() {
                    write_stdout_line(format!("{key}: {text}"))?;
                }
            }
            Ok(())
        }
    }

    pub(crate) async fn delete(snapshot_id: &str, json_output: bool) -> Result<()> {
        let (db, tenant) = open_store().await?;
        let record =
            local_record(&StartingPointStore::for_database(&db, &tenant), snapshot_id).await?;
        let kind = provider_kind(&record)
            .with_context(|| format!("snapshot {snapshot_id} has no provider recorded"))?;
        let fs_provider = crate::agent::workspace::provider_for_snapshot_kind(&kind)?;
        HostFsStartingPointProvider::persistent(fs_provider, &db, &tenant)
            .delete(&ah_domain_types::starting_point::StartingPointId::new(
                snapshot_id.to_string(),
            ))
            .await
            .with_context(|| format!("delete snapshot {snapshot_id}"))?;
        if json_output {
            print_json(&json!({ "id": snapshot_id, "deleted": true }))
        } else {
            write_stdout_line(format!("deleted {snapshot_id}"))
        }
    }
}
