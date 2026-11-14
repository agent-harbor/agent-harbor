// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent record export/import` compatibility dispatcher.
//!
//! `ah agent record <command> ...` predates clap subcommands here, so the main
//! `RecordArgs` parser still treats `export`/`import` as command words. This
//! module reparses only those two command words, preserving the normal recorder
//! path for every other command.

use crate::{
    config::Config,
    rest_cli::{RestTargetArgs, print_json, write_stdout_line},
};
use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
use ah_recorder::{SnapshotBlobPayload, SnapshotPayloadWriter};
use ah_rest_api_contract::{
    AgentHarborFsManifestEntry, AgentHarborFsManifestEntryKind, AgentHarborFsManifestResponse,
    ListAgentHarborFsBranchesQuery, ListSnapshotsQuery,
};
use anyhow::{Context, Result, bail};
use clap::{Parser, ValueEnum};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum IncludeSnapshotMode {
    None,
    Slim,
    Full,
}

#[derive(Debug, Parser)]
#[command(name = "ah agent record export")]
pub struct RecordExportArgs {
    pub session_id: String,
    #[arg(long = "include-snapshot", value_enum, default_value_t = IncludeSnapshotMode::None)]
    pub include_snapshot: IncludeSnapshotMode,
    #[arg(long)]
    pub out: PathBuf,
    #[command(flatten)]
    pub rest: RestTargetArgs,
}

#[derive(Debug, Parser)]
#[command(name = "ah agent record import")]
pub struct RecordImportArgs {
    pub ahr: PathBuf,
    #[command(flatten)]
    pub rest: RestTargetArgs,
}

pub async fn dispatch_record_word(
    command: &str,
    args: &[String],
    config: &Config,
    json: bool,
) -> Result<bool> {
    match command {
        "export" => {
            let parsed = RecordExportArgs::try_parse_from(
                std::iter::once("export".to_string()).chain(args.iter().cloned()),
            )?;
            export_record(parsed, config, json).await?;
            Ok(true)
        }
        "import" => {
            let parsed = RecordImportArgs::try_parse_from(
                std::iter::once("import".to_string()).chain(args.iter().cloned()),
            )?;
            import_record(parsed, config, json).await?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub async fn export_record(args: RecordExportArgs, config: &Config, json: bool) -> Result<()> {
    if let Some(parent) = args.out.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create output directory '{}'", parent.display())
            })?;
        }
    }
    let target = args.rest.client(config)?;
    let mut carried_blobs = 0usize;
    let mut carried_bytes = 0usize;
    let mut source = None;
    match args.include_snapshot {
        IncludeSnapshotMode::None => {
            let writer =
                ah_recorder::AhrWriter::create(&args.out, ah_recorder::WriterConfig::default())?;
            writer.finalize()?;
        }
        IncludeSnapshotMode::Slim | IncludeSnapshotMode::Full => {
            let selected =
                select_session_agentharborfs_source(target.rest_client(), &args.session_id).await?;
            let carry_paths = match args.include_snapshot {
                IncludeSnapshotMode::Slim => {
                    vcs_delta_paths(&selected.workspace_path, &selected.manifest)?
                }
                IncludeSnapshotMode::Full => all_manifest_blob_paths(&selected.manifest),
                IncludeSnapshotMode::None => unreachable!("handled above"),
            };
            let mut payload_writer = SnapshotPayloadWriter::create(&args.out)?;
            payload_writer.append_manifest(&selected.manifest)?;
            let summary = append_carried_blobs(
                target.rest_client(),
                &selected.manifest,
                &carry_paths,
                &mut payload_writer,
            )
            .await?;
            payload_writer.finish()?;
            carried_blobs = summary.blobs;
            carried_bytes = summary.bytes;
            source = Some(selected.label);
        }
    }

    if json {
        print_json(&serde_json::json!({
            "sessionId": args.session_id,
            "out": args.out,
            "includeSnapshot": format!("{:?}", args.include_snapshot).to_lowercase(),
            "source": source,
            "carriedBlobs": carried_blobs,
            "carriedBytes": carried_bytes,
        }))
    } else {
        write_stdout_line(format!(
            "exported {} (snapshot={:?}, carried_blobs={}, carried_bytes={})",
            args.out.display(),
            args.include_snapshot,
            carried_blobs,
            carried_bytes
        ))
    }
}

pub async fn import_record(args: RecordImportArgs, config: &Config, json: bool) -> Result<()> {
    let target = args.rest.client(config)?;
    let bytes = fs::read(&args.ahr)
        .with_context(|| format!("failed to read AHR file '{}'", args.ahr.display()))?;
    let response = target.rest_client().create_agentharborfs_ahr_import(bytes).await?;
    if json {
        print_json(&response)
    } else {
        write_stdout_line(response.mount_path)
    }
}

struct SelectedAgentHarborFsSource {
    label: String,
    workspace_path: String,
    manifest: AgentHarborFsManifestResponse,
}

async fn select_session_agentharborfs_source(
    client: &ah_rest_client::RestClient,
    session_id: &str,
) -> Result<SelectedAgentHarborFsSource> {
    let branches = client
        .list_agentharborfs_branches(Some(&ListAgentHarborFsBranchesQuery {
            workspace_path: None,
            session_id: Some(session_id.to_string()),
        }))
        .await?;
    if let Some(branch) = branches.branches.into_iter().max_by_key(|branch| branch.updated_at) {
        let manifest = client.get_agentharborfs_branch_manifest(&branch.id, None).await?.manifest;
        return Ok(SelectedAgentHarborFsSource {
            label: format!("branch:{}", branch.id),
            workspace_path: branch.workspace_path,
            manifest,
        });
    }

    let snapshots = client
        .list_snapshots(Some(&ListSnapshotsQuery {
            workspace_path: None,
            session_id: Some(session_id.to_string()),
            branch_id: None,
        }))
        .await?;
    let snapshot = snapshots
        .snapshots
        .into_iter()
        .max_by_key(|snapshot| snapshot.created_at)
        .ok_or_else(|| {
            anyhow::anyhow!("session '{session_id}' has no AgentHarborFS branch or snapshot")
        })?;
    let manifest = client.get_agentharborfs_snapshot_manifest(&snapshot.id, None).await?.manifest;
    Ok(SelectedAgentHarborFsSource {
        label: format!("snapshot:{}", snapshot.id),
        workspace_path: snapshot.workspace_path,
        manifest,
    })
}

#[derive(Debug, Default)]
struct CarriedBlobSummary {
    blobs: usize,
    bytes: usize,
}

async fn append_carried_blobs(
    client: &ah_rest_client::RestClient,
    manifest: &AgentHarborFsManifestResponse,
    carry_paths: &BTreeSet<String>,
    writer: &mut SnapshotPayloadWriter,
) -> Result<CarriedBlobSummary> {
    let mut by_hash = BTreeMap::<String, &AgentHarborFsManifestEntry>::new();
    for entry in manifest
        .entries
        .iter()
        .filter(|entry| entry.kind != AgentHarborFsManifestEntryKind::Directory)
        .filter(|entry| carry_paths.contains(&entry.path))
    {
        by_hash.entry(entry.hash.clone()).or_insert(entry);
    }

    let mut summary = CarriedBlobSummary::default();
    for (hash, entry) in by_hash {
        let blob = client.read_agentharborfs_blob("b3", &hash).await?;
        if blob.bytes.len() as u64 != entry.size {
            bail!(
                "AgentHarborFS blob '{}' for '{}' returned {} bytes, expected {}",
                hash,
                entry.path,
                blob.bytes.len(),
                entry.size
            );
        }
        summary.bytes = summary.bytes.saturating_add(blob.bytes.len());
        writer.append_blob(SnapshotBlobPayload {
            algorithm: "b3".to_string(),
            hash,
            bytes: blob.bytes,
        })?;
        summary.blobs = summary.blobs.saturating_add(1);
    }
    Ok(summary)
}

fn all_manifest_blob_paths(manifest: &AgentHarborFsManifestResponse) -> BTreeSet<String> {
    manifest
        .entries
        .iter()
        .filter(|entry| entry.kind != AgentHarborFsManifestEntryKind::Directory)
        .map(|entry| entry.path.clone())
        .collect()
}

fn vcs_delta_paths(
    workspace: &str,
    manifest: &AgentHarborFsManifestResponse,
) -> Result<BTreeSet<String>> {
    let workspace = Path::new(workspace);
    let mut paths = git_changed_paths(workspace)?;
    let manifest_paths = manifest
        .entries
        .iter()
        .filter(|entry| entry.kind != AgentHarborFsManifestEntryKind::Directory)
        .map(|entry| entry.path.clone())
        .collect::<BTreeSet<_>>();
    paths.retain(|path| manifest_paths.contains(path));
    let ignored = git_ignored_paths(workspace, &paths)?;
    paths.retain(|path| !ignored.contains(path) && !is_default_snapshot_excluded(path, manifest));
    Ok(paths)
}

fn git_changed_paths(workspace: &Path) -> Result<BTreeSet<String>> {
    let mut paths = BTreeSet::new();
    collect_git_z_paths(
        &mut paths,
        Command::new("git")
            .arg("-C")
            .arg(workspace)
            .args(["diff", "--name-only", "-z", "HEAD", "--"])
            .reliable_output()
            .context("failed to run git diff")?,
    )?;
    collect_git_z_paths(
        &mut paths,
        Command::new("git")
            .arg("-C")
            .arg(workspace)
            .args(["diff", "--cached", "--name-only", "-z", "--"])
            .reliable_output()
            .context("failed to run git diff --cached")?,
    )?;

    let status = Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["status", "--porcelain=v2", "-z", "--untracked-files=no"])
        .reliable_output()
        .context("failed to run git status")?;
    if !status.status.success() {
        bail!(
            "git status failed in '{}': {}",
            workspace.display(),
            String::from_utf8_lossy(&status.stderr)
        );
    }
    for record in status.stdout.split(|byte| *byte == 0).filter(|item| !item.is_empty()) {
        if let Some(path) = parse_porcelain_v2_path(record) {
            paths.insert(path);
        }
    }
    Ok(paths)
}

fn collect_git_z_paths(paths: &mut BTreeSet<String>, output: std::process::Output) -> Result<()> {
    if !output.status.success() {
        bail!(
            "git diff failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    for item in output.stdout.split(|byte| *byte == 0).filter(|item| !item.is_empty()) {
        paths.insert(String::from_utf8_lossy(item).replace('\\', "/"));
    }
    Ok(())
}

fn parse_porcelain_v2_path(record: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(record);
    match text.as_bytes().first().copied() {
        Some(b'1') | Some(b'u') => text.splitn(9, ' ').nth(8).map(|path| path.replace('\\', "/")),
        Some(b'2') => text.splitn(10, ' ').nth(9).map(|path| path.replace('\\', "/")),
        _ => None,
    }
}

fn git_ignored_paths(workspace: &Path, paths: &BTreeSet<String>) -> Result<BTreeSet<String>> {
    if paths.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut child = Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["check-ignore", "-z", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to run git check-ignore")?;
    {
        let stdin = child.stdin.as_mut().context("git check-ignore stdin unavailable")?;
        for path in paths {
            stdin.write_all(path.as_bytes())?;
            stdin.write_all(&[0])?;
        }
    }
    let output = child.reliable_wait_with_output().context("failed to finish git check-ignore")?;
    if !output.status.success() && output.status.code() != Some(1) {
        bail!(
            "git check-ignore failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|item| !item.is_empty())
        .map(|item| String::from_utf8_lossy(item).replace('\\', "/"))
        .collect())
}

fn is_default_snapshot_excluded(path: &str, manifest: &AgentHarborFsManifestResponse) -> bool {
    if path == ".gitignore" || path.ends_with("/.gitignore") {
        return true;
    }

    let segments = path.split('/').collect::<Vec<_>>();
    let global = [
        ".cache",
        "__pycache__",
        ".pytest_cache",
        ".mypy_cache",
        ".ruff_cache",
    ];
    if segments.iter().any(|segment| global.contains(segment)) {
        return true;
    }
    let has_cargo = manifest.entries.iter().any(|entry| entry.path == "Cargo.toml");
    let has_node = manifest.entries.iter().any(|entry| {
        matches!(
            entry.path.as_str(),
            "package.json" | "yarn.lock" | "pnpm-lock.yaml"
        )
    });
    (has_cargo && segments.contains(&"target")) || (has_node && segments.contains(&"node_modules"))
}
