// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for LocalBranchesEnumerator accepting non-ID repository identifiers.

use ah_core::{BranchesEnumerator, DatabaseManager, LocalBranchesEnumerator};
use ah_process_output::ReliableOutput;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::SystemTime;

fn create_test_log(test_name: &str) -> (std::fs::File, std::path::PathBuf) {
    let mut dir = std::env::temp_dir();
    dir.push("ah_core_test_logs");
    std::fs::create_dir_all(&dir).expect("create log directory");

    let timestamp = SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
    let file_name = format!(
        "{}_{}_{}.log",
        test_name,
        std::process::id(),
        timestamp.as_nanos()
    );
    dir.push(file_name);
    let file = std::fs::File::create(&dir).expect("create log file");
    (file, dir)
}

fn format_log_hint(log_path: &Path, log: &mut std::fs::File) -> String {
    let _ = log.flush();
    let size = std::fs::metadata(log_path).map(|m| m.len()).unwrap_or(0);
    format!("{} ({} bytes)", log_path.display(), size)
}

fn run_git(dir: &Path, args: &[&str], log: &mut std::fs::File) -> Result<(), String> {
    writeln!(log, "git {}", args.join(" ")).ok();
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "AH Test")
        .env("GIT_AUTHOR_EMAIL", "ah-test@example.invalid")
        .env("GIT_COMMITTER_NAME", "AH Test")
        .env("GIT_COMMITTER_EMAIL", "ah-test@example.invalid")
        .reliable_output()
        .map_err(|e| format!("failed to run git: {}", e))?;

    writeln!(log, "status: {}", output.status).ok();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stdout.trim().is_empty() {
        writeln!(log, "stdout:\n{}", stdout.trim()).ok();
    }
    if !stderr.trim().is_empty() {
        writeln!(log, "stderr:\n{}", stderr.trim()).ok();
    }

    if output.status.success() {
        Ok(())
    } else {
        Err(format!("git command failed: git {}", args.join(" ")))
    }
}

#[tokio::test]
async fn local_branches_enumerator_accepts_filesystem_path_identifier() {
    let (mut log, log_path) = create_test_log("local_branches_enumerator_accepts_path_identifier");

    let tmp = tempfile::tempdir().expect("tempdir");
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).expect("create repo dir");

    // Prefer deterministic branch name when supported; fall back if `-b` isn't available.
    if run_git(&repo_dir, &["init", "-b", "main"], &mut log).is_err() {
        run_git(&repo_dir, &["init"], &mut log).expect("git init");
    }

    // Disable GPG signing which may be enabled globally and requires a TTY.
    run_git(&repo_dir, &["config", "commit.gpgsign", "false"], &mut log)
        .expect("disable gpg signing");

    std::fs::write(repo_dir.join("README.md"), "hello\n").expect("write file");
    run_git(&repo_dir, &["add", "."], &mut log).expect("git add");
    run_git(&repo_dir, &["commit", "-m", "init"], &mut log).expect("git commit");

    // Ensure there's a `main` branch for environments where `git init` defaulted to `master`.
    let _ = run_git(&repo_dir, &["checkout", "-b", "main"], &mut log);

    run_git(&repo_dir, &["checkout", "-b", "feature/test"], &mut log)
        .expect("create feature branch");
    run_git(&repo_dir, &["checkout", "main"], &mut log).expect("checkout main");

    let db_path = tmp.path().join("ah-test.db");
    let db_url = format!("sqlite:{}", db_path.display());
    let db_manager = DatabaseManager::with_path(&db_url).await.expect("create db");
    let enumerator = LocalBranchesEnumerator::new(db_manager);

    let repo_path = repo_dir.to_string_lossy().to_string();
    let branches = enumerator.list_branches(&repo_path).await;
    let branch_names = branches.iter().map(|b| b.name.as_str()).collect::<Vec<_>>();
    writeln!(log, "branches: {:?}", branch_names).ok();

    assert!(
        branch_names.contains(&"main"),
        "expected main branch to be listed; log: {}",
        format_log_hint(&log_path, &mut log)
    );
    assert!(
        branch_names.contains(&"feature/test"),
        "expected feature branch to be listed; log: {}",
        format_log_hint(&log_path, &mut log)
    );
}
