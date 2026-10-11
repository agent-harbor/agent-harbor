// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah workspace` — Workspace management commands.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use crate::config::WorkspaceResolution;
use ah_core::workspace::{self, WorkspaceConfig};
use ah_core::workspace_source::{SourceOutcome, WorkspaceSourceDecl, WorkspaceSourceKind};
use ah_repo::VcsRepo;
use ah_workspace_delta::{DeltaApplicationResult, WorkspaceDelta, apply_delta};
use anyhow::{Context as _, bail};
use clap::{Args, Subcommand, ValueEnum};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[derive(Args)]
pub struct WorkspaceArgs {
    #[command(subcommand)]
    pub command: WorkspaceCommands,
}

#[derive(Subcommand)]
pub enum WorkspaceCommands {
    /// List workspaces registered with the server
    List {
        #[arg(long, value_enum, default_value = "text")]
        format: OutputFormat,
    },
    /// Show details about a workspace
    Show {
        /// Workspace name or path (default: current workspace)
        name: Option<String>,
    },
    /// Create a workspace at the given directory
    Create {
        /// Directory path for the new workspace
        path: PathBuf,
        /// Friendly name for the workspace
        #[arg(long)]
        name: Option<String>,
    },
    /// Import a legacy `.ah/config.toml`, which is never loaded, into the
    /// workspace file of the workspace's root configuration source
    #[command(name = "import-legacy-config")]
    ImportLegacyConfig {
        /// The legacy file to import (default: the only one the workspace has)
        #[arg(long)]
        from: Option<PathBuf>,
        /// Report what would be imported without writing anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Workspace delta operations for cross-environment starting points
    Delta {
        #[command(subcommand)]
        command: WorkspaceDeltaCommands,
    },
}

#[derive(Subcommand)]
pub enum WorkspaceDeltaCommands {
    /// Apply a serialized ah-workspace-delta payload to a workspace
    Apply {
        /// Workspace path whose git repository receives the delta
        #[arg(long)]
        workspace: PathBuf,

        /// JSON file containing an ah-workspace-delta payload
        #[arg(long)]
        file: PathBuf,
    },
}

#[derive(Clone, ValueEnum)]
pub enum OutputFormat {
    Text,
    Json,
}

pub async fn run(args: &WorkspaceArgs, cwd: &Path) -> anyhow::Result<()> {
    match &args.command {
        WorkspaceCommands::List { format } => run_list(format, cwd).await,
        WorkspaceCommands::Show { name } => run_show(name.as_deref(), cwd).await,
        WorkspaceCommands::Create { path, name } => run_create(path, name.as_deref()).await,
        WorkspaceCommands::ImportLegacyConfig { from, dry_run } => {
            run_import_legacy_config(from.as_deref(), *dry_run, cwd)
        }
        WorkspaceCommands::Delta { command } => run_delta(command).await,
    }
}

async fn run_delta(command: &WorkspaceDeltaCommands) -> anyhow::Result<()> {
    match command {
        WorkspaceDeltaCommands::Apply { workspace, file } => {
            let result = apply_delta_file_to_workspace(workspace, file)?;
            println!(
                "Applied workspace delta: layers={} untracked_files={} binary_files={}",
                result.layers.len(),
                result.untracked_files_written,
                result.binary_files_written
            );
            Ok(())
        }
    }
}

pub(crate) fn apply_delta_file_to_workspace(
    workspace_path: &Path,
    delta_file: &Path,
) -> anyhow::Result<DeltaApplicationResult> {
    let payload = std::fs::read_to_string(delta_file)
        .with_context(|| format!("read workspace delta file {}", delta_file.display()))?;
    let delta: WorkspaceDelta = serde_json::from_str(&payload)
        .with_context(|| format!("parse workspace delta file {}", delta_file.display()))?;
    let repo = VcsRepo::new(workspace_path)
        .with_context(|| format!("open git workspace {}", workspace_path.display()))?;
    let result = apply_delta(&repo, &delta)
        .with_context(|| format!("apply workspace delta to {}", workspace_path.display()))?;
    if !result.success {
        let details = result
            .layers
            .iter()
            .filter(|layer| !layer.success)
            .map(|layer| {
                format!(
                    "{:?}: {}",
                    layer.layer,
                    layer.error.as_deref().unwrap_or("unknown error")
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        bail!(
            "workspace delta application failed for {}{}",
            workspace_path.display(),
            if details.is_empty() {
                String::new()
            } else {
                format!(": {details}")
            }
        );
    }
    Ok(result)
}

async fn run_list(_format: &OutputFormat, cwd: &Path) -> anyhow::Result<()> {
    // TODO(M6+): honour `_format` (JSON output) once server-side listing is available.
    // For now, detect the current workspace and show it.
    // Full server-side workspace listing requires REST API integration (future).
    match workspace::detect_workspace(cwd) {
        Some(ws) => {
            let repos = workspace::enumerate_repos(&ws.root);
            println!("Workspace: {}", ws.root.display());
            println!("  ID: {}", ws.id);
            println!("  Detection: {:?}", ws.detection_method);
            println!("  Repos: {}", repos.len());
            if let Some(ref config) = ws.config {
                if let Some(ref name) = config.name {
                    println!("  Name: {name}");
                }
            }
        }
        None => {
            println!("No workspace detected from current directory.");
            println!("Use 'ah workspace create <path>' to create one.");
        }
    }
    Ok(())
}

async fn run_show(name: Option<&str>, cwd: &Path) -> anyhow::Result<()> {
    let start = name.map(PathBuf::from).unwrap_or_else(|| cwd.to_path_buf());
    let resolution = WorkspaceResolution::detect(&start).ok_or_else(|| match name {
        Some(name) => anyhow::anyhow!("Not a workspace: {name}"),
        None => anyhow::anyhow!(
            "No workspace detected. Specify a workspace path or run from within one."
        ),
    })?;
    let ws = &resolution.workspace;

    print!("{}", render_workspace_source(&resolution));
    println!();

    if let Some(ref config) = ws.config {
        println!("Configuration:");
        if let Some(ref name) = config.name {
            println!("  Name: {name}");
        }
        if let Some(ref server) = config.server {
            println!("  Server: {server}");
        }
        if let Some(ref repo_filter) = config.repos {
            println!("  Configured repos: {}", repo_filter.join(", "));
        }
        println!();
    }

    let repos = workspace::enumerate_repos(&ws.root);
    println!("Repositories ({}):", repos.len());
    for repo in &repos {
        let name = repo.file_name().unwrap_or_default().to_string_lossy();
        println!("  {name} ({})", repo.display());
    }

    // Check for memory files
    let memory_dir = ws.root.join(".ah/memory");
    if memory_dir.is_dir() {
        let memory_count = std::fs::read_dir(&memory_dir)
            .map(|entries| entries.flatten().count())
            .unwrap_or(0);
        println!();
        println!("Memory files: {memory_count}");
    }

    Ok(())
}

/// The workspace, its identity and its configuration source — which
/// repository, revision and path the workspace file comes from, why that source
/// is selected, and what came of reading it — plus any legacy `.ah/config.toml`
/// that is present and not read.
///
/// Shared by `ah workspace show` and `ah config --explain`, so the two cannot
/// describe the source differently.
pub(crate) fn render_workspace_source(resolution: &WorkspaceResolution) -> String {
    let ws = &resolution.workspace;
    let source = &resolution.source;
    let mut out = String::new();
    let _ = writeln!(out, "Workspace: {}", ws.root.display());
    let _ = writeln!(out, "ID: {}", ws.id);
    let _ = writeln!(out, "Identity: {}", ws.id_kind);
    let _ = writeln!(out, "Detection: {:?}", ws.detection_method);
    if let Some(error) = &ws.config_error {
        let _ = writeln!(out, ".ah-workspace: INVALID — {error}");
    }

    let _ = writeln!(out, "Configuration source: {}", source.kind);
    let _ = writeln!(out, "  Origin: {}", source.origin);
    let _ = writeln!(
        out,
        "  Repository: {}",
        source
            .repository
            .as_deref()
            .map(|repo| repo.display().to_string())
            .unwrap_or_else(|| "(none)".to_string())
    );
    let declared_rev = match ws.config.as_ref().and_then(|config| config.source.as_ref()) {
        Some(WorkspaceSourceDecl::Dedicated { rev, .. }) => Some(rev.as_str()),
        _ => None,
    };
    let revision = match (&source.outcome, declared_rev) {
        (SourceOutcome::Loaded(layer), _) => layer.loaded_revision.to_string(),
        (_, Some(rev)) => format!("{rev} (pinned; not resolved)"),
        (_, None) => "(none)".to_string(),
    };
    let _ = writeln!(out, "  Revision: {revision}");
    let _ = writeln!(
        out,
        "  Path: {}",
        source.path.as_deref().unwrap_or("(none)")
    );
    let file = match &source.outcome {
        SourceOutcome::Loaded(layer) => format!(
            "loaded at the workspace-file scope from {} (trust: {} — {})",
            layer.origin,
            layer.trust_tier(),
            layer.trust_reason()
        ),
        SourceOutcome::Absent => "absent (the source has no workspace file)".to_string(),
        SourceOutcome::DatabaseOnly => {
            "none (db-only source: the workspace's configuration comes from the DB workspace scope)"
                .to_string()
        }
        SourceOutcome::Failed(reason) => format!("NOT LOADED — {reason}"),
    };
    let _ = writeln!(out, "  Workspace file: {file}");

    let legacy = workspace::legacy_ah_configs(ws);
    if !legacy.is_empty() {
        let _ = writeln!(out, "Legacy configuration (never loaded):");
        for path in legacy {
            let _ = writeln!(
                out,
                "  {} — UNREAD; import it with `ah workspace import-legacy-config --from {}`",
                path.display(),
                path.display()
            );
        }
    }
    out
}

/// `ah workspace import-legacy-config`: move the settings of a legacy
/// `.ah/config.toml` — which no loader reads — into the workspace file of the
/// root configuration source, where they resolve at the workspace-file scope.
///
/// Explicit by design (`specs/Workspace-Repositories.md`: "reported as unread
/// and offered for import, never loaded implicitly"). It refuses rather than
/// guesses: a key the workspace file already sets to a different value is a
/// conflict, reported by name and never by value, and nothing is written. The
/// imported file is renamed to `config.toml.imported`, so it is no longer
/// reported as unread.
fn run_import_legacy_config(from: Option<&Path>, dry_run: bool, cwd: &Path) -> anyhow::Result<()> {
    let resolution = WorkspaceResolution::detect(cwd)
        .ok_or_else(|| anyhow::anyhow!("No workspace detected from {}", cwd.display()))?;
    let legacy = workspace::legacy_ah_configs(&resolution.workspace);
    let from = match from {
        Some(path) => {
            let path = dunce::canonicalize(path)
                .with_context(|| format!("cannot find {}", path.display()))?;
            if !legacy.iter().any(|candidate| candidate == &path) {
                bail!(
                    "{} is not a legacy .ah/config.toml of the workspace at {}",
                    path.display(),
                    resolution.workspace.root.display()
                );
            }
            path
        }
        None => match legacy.as_slice() {
            [] => bail!(
                "the workspace at {} has no legacy .ah/config.toml",
                resolution.workspace.root.display()
            ),
            [only] => only.clone(),
            many => bail!(
                "the workspace has {} legacy files; name one with --from: {}",
                many.len(),
                many.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
            ),
        },
    };
    if resolution.source.kind != WorkspaceSourceKind::Root {
        bail!(
            "the workspace's configuration source is {} ({}); the import writes the root \
             checkout's .agents/workspace.toml, which that source does not read. Move the \
             settings into the selected source instead.",
            resolution.source.kind,
            resolution.source.origin
        );
    }
    let target = resolution.workspace.root.join(config_core::workspace_file::WORKSPACE_FILE_PATH);
    let renamed = from.with_extension("toml.imported");
    if renamed.exists() {
        bail!(
            "{} already exists; remove it before importing {} again",
            renamed.display(),
            from.display()
        );
    }

    let legacy_text = std::fs::read_to_string(&from)
        .with_context(|| format!("cannot read {}", from.display()))?;
    // The same validation a loaded layer gets. The faults name keys and lines,
    // never values: a configuration value is as likely as not a secret.
    if let Err(faults) =
        config_core::loader::parse_layer(&legacy_text, config_core::Scope::WorkspaceFile)
    {
        bail!(
            "{} is not a valid configuration layer, so it was not imported — {}",
            from.display(),
            config_core::LayerFault::join(&faults)
        );
    }
    let legacy_doc: toml::Table = legacy_text
        .parse()
        .with_context(|| format!("cannot parse {}", from.display()))?;
    let mut target_doc: toml::Table = match std::fs::read_to_string(&target) {
        Ok(text) => text.parse().with_context(|| format!("cannot parse {}", target.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => toml::Table::new(),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {}", target.display()));
        }
    };

    let mut imported = Vec::new();
    let mut conflicts = Vec::new();
    merge_legacy_table(
        &mut target_doc,
        &legacy_doc,
        "",
        &mut imported,
        &mut conflicts,
    );
    if !conflicts.is_empty() {
        bail!(
            "not imported: {} already sets {} to a different value. Resolve the conflict by \
             hand, then import again.",
            target.display(),
            conflicts.join(", ")
        );
    }
    let rendered = toml::to_string_pretty(&target_doc)?;
    if let Err(faults) =
        config_core::loader::parse_layer(&rendered, config_core::Scope::WorkspaceFile)
    {
        bail!(
            "the merged workspace file would not be a valid configuration layer — {}",
            config_core::LayerFault::join(&faults)
        );
    }

    if dry_run {
        println!(
            "Would import {} key(s) from {} into {} (workspace-file scope): {}",
            imported.len(),
            from.display(),
            target.display(),
            imported.join(", ")
        );
        return Ok(());
    }
    crate::config_commands::write_text_atomically(&target, &rendered)?;
    std::fs::rename(&from, &renamed).with_context(|| {
        format!(
            "imported into {}, but could not rename {} to {}; rename it by hand",
            target.display(),
            from.display(),
            renamed.display()
        )
    })?;
    println!(
        "Imported {} key(s) from {} into {} (workspace-file scope): {}",
        imported.len(),
        from.display(),
        target.display(),
        imported.join(", ")
    );
    println!("The imported file was renamed to {}.", renamed.display());
    Ok(())
}

/// Merge `source` into `target` leaf by leaf, recording each dotted key added
/// and each key `target` already sets to a different value. Tables merge;
/// everything else — arrays included — is a leaf, as in the configuration merge.
fn merge_legacy_table(
    target: &mut toml::Table,
    source: &toml::Table,
    prefix: &str,
    imported: &mut Vec<String>,
    conflicts: &mut Vec<String>,
) {
    for (key, value) in source {
        let dotted = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match (target.get_mut(key), value) {
            (Some(toml::Value::Table(existing)), toml::Value::Table(incoming)) => {
                merge_legacy_table(existing, incoming, &dotted, imported, conflicts);
            }
            (Some(existing), incoming) => {
                if existing != incoming {
                    conflicts.push(dotted);
                }
            }
            (None, incoming) => {
                target.insert(key.clone(), incoming.clone());
                imported.push(dotted);
            }
        }
    }
}

async fn run_create(path: &Path, name: Option<&str>) -> anyhow::Result<()> {
    // Ensure directory exists
    std::fs::create_dir_all(path)?;

    let config = WorkspaceConfig {
        name: name.map(|s| s.to_string()),
        ..WorkspaceConfig::default()
    };
    let config_path = workspace::write_workspace_config(path, &config)?;

    println!("Created workspace at: {}", path.display());
    println!("Configuration: {}", config_path.display());

    if let Some(ws) = workspace::detect_workspace(path) {
        println!("Workspace ID: {}", ws.id);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_workspace_delta::{DeltaConfig, compute_workspace_delta};
    use std::fs::File;
    use std::io::Write;
    use std::process::Command;

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!(
                "ah-workspace-delta-apply-{}-{}.log",
                name,
                std::process::id()
            ));
            let file = File::create(&path).expect("create test log");
            Self { path, file }
        }

        fn record(&mut self, msg: &str) {
            writeln!(self.file, "{msg}").expect("write test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                if let Ok(meta) = std::fs::metadata(&self.path) {
                    eprintln!(
                        "test log available at {} ({} bytes)",
                        self.path.display(),
                        meta.len()
                    );
                }
            }
        }
    }

    fn git(repo: &Path, args: &[&str], log: &mut TestLog) {
        log.record(&format!("git -C {} {}", repo.display(), args.join(" ")));
        let output = Command::new("git").arg("-C").arg(repo).args(args).output().expect("run git");
        if !output.status.success() {
            log.record(&format!("status: {}", output.status));
            log.record(&format!(
                "stdout: {}",
                String::from_utf8_lossy(&output.stdout)
            ));
            log.record(&format!(
                "stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
            panic!(
                "git command failed: git -C {} {}",
                repo.display(),
                args.join(" ")
            );
        }
    }

    fn init_repo(repo: &Path, log: &mut TestLog) {
        std::fs::create_dir_all(repo).expect("create repo");
        git(repo, &["init", "--quiet"], log);
        git(
            repo,
            &["config", "user.email", "ah-test@example.invalid"],
            log,
        );
        git(repo, &["config", "user.name", "AH Test"], log);
    }

    #[test]
    fn apply_delta_file_to_workspace_applies_tracked_dirty_change() {
        let mut log = TestLog::new("tracked-dirty-change");
        let temp = tempfile::tempdir().expect("tempdir");
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        init_repo(&source, &mut log);
        std::fs::write(source.join("README.md"), "clean\n").expect("write source file");
        git(&source, &["add", "README.md"], &mut log);
        git(&source, &["commit", "--quiet", "-m", "clean"], &mut log);
        let ancestor = Command::new("git")
            .arg("-C")
            .arg(&source)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("git rev-parse");
        assert!(ancestor.status.success());
        let ancestor = String::from_utf8(ancestor.stdout).expect("utf8 commit");
        let ancestor = ancestor.trim().to_string();

        std::fs::write(source.join("README.md"), "dirty\n").expect("write dirty source file");
        let source_repo = VcsRepo::new(&source).expect("source repo");
        let delta = compute_workspace_delta(
            &source_repo,
            &ancestor,
            &DeltaConfig {
                include_untracked: false,
                max_file_size: None,
            },
        )
        .expect("compute delta");
        let delta_file = temp.path().join("delta.json");
        std::fs::write(
            &delta_file,
            serde_json::to_vec_pretty(&delta).expect("serialize delta"),
        )
        .expect("write delta");

        let source_arg = source.to_string_lossy().to_string();
        git(
            temp.path(),
            &["clone", "--quiet", &source_arg, "target"],
            &mut log,
        );
        git(&target, &["checkout", "--quiet", &ancestor], &mut log);

        let result =
            apply_delta_file_to_workspace(&target, &delta_file).expect("apply delta from file");
        assert!(result.success);
        assert_eq!(
            std::fs::read_to_string(target.join("README.md")).expect("read target file"),
            "dirty\n"
        );
    }
}
