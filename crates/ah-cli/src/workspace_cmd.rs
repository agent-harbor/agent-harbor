// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah workspace` — Workspace management commands.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use ah_core::workspace::{self, WorkspaceConfig};
use ah_repo::VcsRepo;
use ah_workspace_delta::{DeltaApplicationResult, WorkspaceDelta, apply_delta};
use anyhow::{Context as _, bail};
use clap::{Args, Subcommand, ValueEnum};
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
    let ws_root = if let Some(name) = name {
        PathBuf::from(name)
    } else {
        match workspace::detect_workspace(cwd) {
            Some(ws) => ws.root,
            None => anyhow::bail!(
                "No workspace detected. Specify a workspace path or run from within one."
            ),
        }
    };

    let ws = workspace::detect_workspace(&ws_root)
        .ok_or_else(|| anyhow::anyhow!("Not a workspace: {}", ws_root.display()))?;

    let repos = workspace::enumerate_repos(&ws.root);

    println!("Workspace: {}", ws.root.display());
    println!("ID: {}", ws.id);
    println!("Detection: {:?}", ws.detection_method);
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

async fn run_create(path: &Path, name: Option<&str>) -> anyhow::Result<()> {
    // Ensure directory exists
    std::fs::create_dir_all(path)?;

    let config = WorkspaceConfig {
        name: name.map(|s| s.to_string()),
        repos: None,
        server: None,
    };

    let config_path = path.join(".ah-workspace");
    let toml_content = toml::to_string_pretty(&config)?;
    // toml serialises an all-None struct as empty; write a header so the file
    // is clearly intentional and human-editable.
    let content = if toml_content.trim().is_empty() {
        "# Agent Harbor workspace configuration\n# See: ah workspace show\n".to_string()
    } else {
        toml_content
    };
    std::fs::write(&config_path, content)?;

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
