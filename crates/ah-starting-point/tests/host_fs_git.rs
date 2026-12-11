// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `HostFsStartingPointProvider` with Git backend.
//!
//! These tests use real temp git repos and the Git `FsSnapshotProvider`,
//! exercising the full Layer 2 -> Layer 1 path. Unlike the stub-based
//! tests in `host_fs_provider.rs`, these perform real VCS operations
//! (checkout, clean, snapshot, branch) through the `GitProvider`.

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;

use ah_domain_types::fs_snapshots::SnapshotProviderKind;
use ah_domain_types::fs_snapshots::WorkingCopyMode;
use ah_domain_types::starting_point::{BuildConfig, StartingPointKind, StorageBackend};
use ah_fs_snapshots::GitProvider;
use ah_fs_snapshots_traits::{FsSnapshotProvider, PreparedWorkspace, SnapshotOptions};
use ah_local_db::{Database, StartingPointStore, TenantContext};
use ah_starting_point::{HostFsStartingPointProvider, StartingPointProvider};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Create a temp git repo with initial tracked files and return the
/// (`TempDir`, commit_hash) pair.
///
/// The repo contains:
/// - `README.md`
/// - `src.txt`
/// - `src/main.rs`
fn create_test_repo() -> (TempDir, String) {
    let dir = TempDir::new().expect("create temp dir");
    let repo = dir.path();

    // Initialise the repository.
    run_git(repo, &["init"]);
    run_git(repo, &["config", "user.email", "test@test.com"]);
    run_git(repo, &["config", "user.name", "Test"]);
    // Disable GPG signing to avoid failures in CI and developer environments
    // where a signing key may be configured globally but requires TTY interaction.
    run_git(repo, &["config", "commit.gpgSign", "false"]);

    // Create tracked files.
    std::fs::write(repo.join("README.md"), "# Test Repo\n").unwrap();
    std::fs::write(repo.join("src.txt"), "source code\n").unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();

    // Commit.
    run_git(repo, &["add", "."]);
    run_git(repo, &["commit", "-m", "initial commit"]);

    // Get the commit hash.
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .reliable_output()
        .expect("git rev-parse");
    let commit = String::from_utf8(output.stdout).unwrap().trim().to_string();

    (dir, commit)
}

/// Run a git command in the given directory, panicking on failure.
fn run_git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .reliable_output()
        .expect("git command failed to execute");
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Create a `GitProvider` configured to use temp directories for shadows
/// and worktrees, avoiding interference with the user's real cache.
fn create_git_provider(temp_base: &Path) -> GitProvider {
    GitProvider::with_config(
        temp_base.join("shadows"),
        temp_base.join("worktrees"),
        false, // don't include untracked files in snapshots
    )
}

/// A `build-command` that behaves like the POSIX
/// `if [ -f marker ]; then ...; else ...; fi` the incremental-build test needs,
/// spelled for the interpreter Agent Harbor actually uses on this platform
/// (`sh -c` on Unix, `%ComSpec% /C` on Windows — see
/// `ah_starting_point::build_shell`).
///
/// The POSIX spelling used to be hardcoded, which meant the test only passed on
/// a Windows box that happened to have an MSYS `sh` on `PATH`.
fn incremental_cache_build_command() -> String {
    if cfg!(windows) {
        "if exist cache-marker.txt (echo warm>cache-reused.txt) else (echo cold>cache-marker.txt)"
            .to_string()
    } else {
        "if [ -f cache-marker.txt ]; then echo warm > cache-reused.txt; \
         else echo cold > cache-marker.txt; fi"
            .to_string()
    }
}

fn persistent_test_log(name: &str) -> std::path::PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock before Unix epoch")
        .as_nanos();
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-starting-point")
        .join(format!("{name}-{}-{nonce}.log", std::process::id()));
    std::fs::create_dir_all(path.parent().expect("test log parent"))
        .expect("create persistent test log directory");
    std::fs::write(&path, format!("test={name}\n")).expect("create persistent test log");
    path
}

fn append_test_log(path: &Path, message: &str) {
    use std::io::Write as _;

    let mut log = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("open persistent test log");
    writeln!(log, "{message}").expect("append persistent test log");
}

struct PersistentFailureLog<'a>(&'a Path);

impl Drop for PersistentFailureLog<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            use std::io::Write as _;

            let size = std::fs::metadata(self.0).map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.0.display()
            );
        }
    }
}

fn query_snapshot_ref(shadow_repo: &Path, snapshot_ref: &str) -> std::process::Output {
    let commit_ref = format!("{snapshot_ref}^{{commit}}");
    Command::new("git")
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &commit_ref,
        ])
        .current_dir(shadow_repo)
        .reliable_output()
        .expect("query exact Git snapshot ref")
}

fn log_ref_query(
    log: &Path,
    phase: &str,
    shadow_repo: &Path,
    snapshot_ref: &str,
    output: &std::process::Output,
) {
    append_test_log(
        log,
        &format!(
            "phase={phase}\nshadow_repo={}\nsnapshot_ref={snapshot_ref}\nstatus={:?}\nstdout={}\nstderr={}",
            shadow_repo.display(),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Verify that `list()` starts empty and reflects newly created starting
/// points.
#[tokio::test]
async fn test_host_fs_provider_list_git() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let git = create_git_provider(work_dir.path());
    let provider = HostFsStartingPointProvider::new(Box::new(git));

    // Empty at first.
    let list = provider.list(repo_dir.path().to_str().unwrap()).await.unwrap();
    assert!(list.is_empty());

    // Create a starting point, then list again.
    provider
        .create_clean_clone(repo_dir.path().to_str().unwrap(), &commit)
        .await
        .unwrap();

    let list = provider.list(repo_dir.path().to_str().unwrap()).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].kind, StartingPointKind::CleanClone);
}

/// Production metadata must remain sufficient to restore and delete a real
/// filesystem starting point after every process-owned handle is dropped.
#[tokio::test]
async fn test_host_fs_provider_persistent_metadata_survives_database_reopen_git() {
    let log = persistent_test_log("persistent-metadata-reopen");
    let _failure_log = PersistentFailureLog(&log);
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().expect("create provider work directory");
    let db_dir = TempDir::new().expect("create database directory");
    let db_url = format!("sqlite:{}", db_dir.path().join("state.sqlite").display());
    let tenant = TenantContext::default();
    let repo_url = repo_dir.path().to_str().expect("UTF-8 repository path");

    let created = {
        let db = Database::open(&db_url, &Default::default()).await.unwrap_or_else(|error| {
            panic!("open initial database: {error}; log={}", log.display())
        });
        let provider = HostFsStartingPointProvider::persistent(
            Box::new(create_git_provider(work_dir.path())),
            &db,
            &tenant,
        );
        let created =
            provider.create_clean_clone(repo_url, &commit).await.unwrap_or_else(|error| {
                panic!(
                    "create persistent starting point: {error:#}; log={}",
                    log.display()
                )
            });
        append_test_log(&log, &format!("created={}", created.id));
        created
    };

    let reopened_db = Database::open(&db_url, &Default::default())
        .await
        .unwrap_or_else(|error| panic!("reopen database: {error}; log={}", log.display()));
    let reopened = HostFsStartingPointProvider::persistent(
        Box::new(create_git_provider(work_dir.path())),
        &reopened_db,
        &tenant,
    );
    let listed = reopened
        .list(repo_url)
        .await
        .unwrap_or_else(|error| panic!("list after reopen: {error:#}; log={}", log.display()));
    assert_eq!(listed.len(), 1, "log={}", log.display());
    assert_eq!(listed[0].id, created.id, "log={}", log.display());
    assert_eq!(listed[0].kind, created.kind, "log={}", log.display());
    assert_eq!(
        listed[0].repo_url,
        created.repo_url,
        "log={}",
        log.display()
    );
    assert_eq!(
        listed[0].base_commit,
        created.base_commit,
        "log={}",
        log.display()
    );
    assert_eq!(
        listed[0].created_at,
        created.created_at,
        "log={}",
        log.display()
    );
    assert_eq!(
        serde_json::to_value(&listed[0].storage).expect("serialize listed storage"),
        serde_json::to_value(&created.storage).expect("serialize created storage"),
        "log={}",
        log.display()
    );
    let found = reopened
        .find(repo_url, &commit, Some(StartingPointKind::CleanClone))
        .await
        .unwrap_or_else(|error| panic!("find after reopen: {error:#}; log={}", log.display()))
        .unwrap_or_else(|| panic!("find returned no starting point; log={}", log.display()));
    assert_eq!(found.id, created.id, "log={}", log.display());
    let fetched = reopened
        .get(&created.id)
        .await
        .unwrap_or_else(|error| panic!("get after reopen: {error:#}; log={}", log.display()));
    assert_eq!(fetched.id, created.id, "log={}", log.display());
    let stats = reopened
        .storage_stats()
        .await
        .unwrap_or_else(|error| panic!("stats after reopen: {error:#}; log={}", log.display()));
    assert_eq!(stats.starting_point_count, 1, "log={}", log.display());

    let workspace = reopened
        .prepare_workspace(&listed[0], WorkingCopyMode::Worktree)
        .await
        .unwrap_or_else(|error| panic!("prepare after reopen: {error:#}; log={}", log.display()));
    assert!(
        workspace.exec_path.join("README.md").is_file(),
        "log={}",
        log.display()
    );
    reopened.cleanup_workspace(&workspace).await.unwrap_or_else(|error| {
        panic!(
            "cleanup prepared workspace: {error:#}; log={}",
            log.display()
        )
    });
    let (shadow_repo, snapshot_ref, snapshot_id) = match &created.storage {
        StorageBackend::FsSnapshot {
            snapshot_id,
            snapshot_meta,
            ..
        } => (
            snapshot_meta.get("shadow_repo").expect("persisted shadow repo").clone(),
            snapshot_meta.get("snapshot_ref").expect("persisted snapshot ref").clone(),
            snapshot_id.clone(),
        ),
    };
    let before_delete = query_snapshot_ref(Path::new(&shadow_repo), &snapshot_ref);
    log_ref_query(
        &log,
        "before-delete",
        Path::new(&shadow_repo),
        &snapshot_ref,
        &before_delete,
    );
    assert!(before_delete.status.success(), "log={}", log.display());
    assert_eq!(
        String::from_utf8_lossy(&before_delete.stdout).trim(),
        snapshot_id,
        "log={}",
        log.display()
    );
    reopened
        .delete(&created.id)
        .await
        .unwrap_or_else(|error| panic!("delete after reopen: {error:#}; log={}", log.display()));
    assert!(
        reopened.list(repo_url).await.expect("list after delete").is_empty(),
        "log={}",
        log.display()
    );
    let deleted_ref = query_snapshot_ref(Path::new(&shadow_repo), &snapshot_ref);
    log_ref_query(
        &log,
        "after-delete",
        Path::new(&shadow_repo),
        &snapshot_ref,
        &deleted_ref,
    );
    assert_eq!(deleted_ref.status.code(), Some(1), "log={}", log.display());
    assert!(deleted_ref.stdout.is_empty(), "log={}", log.display());
    assert!(deleted_ref.stderr.is_empty(), "log={}", log.display());
    let store = StartingPointStore::for_database(&reopened_db, &tenant);
    assert!(
        store
            .get_including_tombstoned(created.id.as_str())
            .await
            .unwrap_or_else(|error| panic!(
                "inspect deleted metadata: {error}; log={}",
                log.display()
            ))
            .is_none(),
        "hard-deleted metadata must not remain as an active row or tombstone; log={}",
        log.display()
    );
    append_test_log(&log, "result=pass");
}

#[tokio::test]
async fn test_host_fs_provider_persistence_failure_reclaims_exact_git_snapshot_ref() {
    let log = persistent_test_log("persistence-failure-exact-git-compensation");
    let _failure_log = PersistentFailureLog(&log);
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().expect("create provider work directory");
    let db = Database::open_in_memory()
        .await
        .unwrap_or_else(|error| panic!("open database: {error}; log={}", log.display()));
    let tenant = TenantContext::default();

    let baseline_provider = create_git_provider(work_dir.path());
    let baseline_workspace = PreparedWorkspace {
        exec_path: repo_dir.path().to_path_buf(),
        working_copy: WorkingCopyMode::InPlace,
        provider: SnapshotProviderKind::Git,
        cleanup_token: format!("git:inplace:{}", repo_dir.path().display()),
    };
    let baseline = baseline_provider
        .snapshot_now_with_options(
            &baseline_workspace,
            Some("unrelated-retained-snapshot"),
            SnapshotOptions::default().retained(),
        )
        .unwrap_or_else(|error| {
            panic!(
                "create unrelated retained snapshot: {error}; log={}",
                log.display()
            )
        });
    let baseline_ref = baseline.meta.get("snapshot_ref").expect("baseline snapshot ref").clone();
    let baseline_token =
        baseline.meta.get("cleanup_token").expect("baseline cleanup token").clone();
    let shadow_repo = baseline.meta.get("shadow_repo").expect("baseline shadow repo").clone();
    append_test_log(
        &log,
        &format!("baseline_ref={baseline_ref}\nshadow_repo={shadow_repo}"),
    );

    sqlx::query(
        "CREATE TRIGGER reject_host_starting_point_insert \
         BEFORE INSERT ON starting_points \
         BEGIN SELECT RAISE(FAIL, 'injected metadata persistence failure'); END",
    )
    .execute(db.pool())
    .await
    .unwrap_or_else(|error| panic!("install rejection trigger: {error}; log={}", log.display()));
    let provider = HostFsStartingPointProvider::persistent(
        Box::new(create_git_provider(work_dir.path())),
        &db,
        &tenant,
    );
    let error = provider
        .create_clean_clone(repo_dir.path().to_str().expect("UTF-8 repo path"), &commit)
        .await
        .expect_err("injected metadata failure must fail starting-point creation");
    append_test_log(&log, &format!("create_error={error:#}"));
    assert!(
        format!("{error:#}").contains("injected metadata persistence failure"),
        "persistence error must propagate; log={}",
        log.display()
    );
    assert!(
        format!("{error:#}").contains("backing snapshot reclaimed"),
        "successful exact compensation must be reported; log={}",
        log.display()
    );

    let refs = Command::new("git")
        .args([
            "for-each-ref",
            "--format=%(refname)",
            "refs/agent-harbor/snapshots/",
        ])
        .current_dir(&shadow_repo)
        .reliable_output()
        .unwrap_or_else(|error| panic!("list retained refs: {error}; log={}", log.display()));
    append_test_log(
        &log,
        &format!(
            "refs_status={:?}\nrefs_stdout={}\nrefs_stderr={}",
            refs.status.code(),
            String::from_utf8_lossy(&refs.stdout),
            String::from_utf8_lossy(&refs.stderr)
        ),
    );
    assert!(refs.status.success(), "log={}", log.display());
    assert_eq!(
        String::from_utf8_lossy(&refs.stdout).trim(),
        baseline_ref,
        "compensation must remove only the failed candidate ref; log={}",
        log.display()
    );

    baseline_provider.cleanup(&baseline_token).unwrap_or_else(|error| {
        panic!(
            "cleanup baseline retained ref: {error}; log={}",
            log.display()
        )
    });
    append_test_log(&log, "result=pass");
}

/// Create a clean clone starting point from a real git repo and verify
/// all metadata fields.
#[tokio::test]
async fn test_host_fs_provider_create_clean_clone_git() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let git = create_git_provider(work_dir.path());
    let provider = HostFsStartingPointProvider::new(Box::new(git));

    let sp = provider
        .create_clean_clone(repo_dir.path().to_str().unwrap(), &commit)
        .await
        .unwrap();

    assert_eq!(sp.kind, StartingPointKind::CleanClone);
    assert_eq!(sp.base_commit, commit);
    assert!(
        sp.creation_duration.as_millis() > 0,
        "should have non-zero creation duration"
    );

    // Should be findable.
    let found = provider.find(repo_dir.path().to_str().unwrap(), &commit, None).await.unwrap();
    assert!(found.is_some());
}

/// Create a clean build starting point (with a trivial build command)
/// from a real git repo.
#[tokio::test]
async fn test_host_fs_provider_create_clean_build_git() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let git = create_git_provider(work_dir.path());
    let provider = HostFsStartingPointProvider::new(Box::new(git));

    let build_config = BuildConfig {
        build_command: "echo built > build_flag.txt".to_string(),
        env: Default::default(),
        timeout: None,
    };

    let sp = provider
        .create_clean_build(repo_dir.path().to_str().unwrap(), &commit, &build_config)
        .await
        .unwrap();

    assert_eq!(sp.kind, StartingPointKind::CleanBuild);
    assert_eq!(sp.base_commit, commit);
}

/// A configured `build-command` must run under the **platform's native**
/// command interpreter, with no dependency on a POSIX shell being installed.
///
/// The build command here is a *builtin of exactly one* of the two
/// interpreters, so it can only succeed if the promised one ran:
///
/// - Windows: `ver` is a `cmd.exe` builtin. Under `sh` it is
///   `sh: ver: command not found` (exit 127) and the build fails. That is
///   precisely what the pre-fix code did when an MSYS `sh` happened to be on
///   `PATH` — and on a Windows box without MSYS the spawn failed outright with
///   `program not found`.
/// - Unix: `test` is a shell builtin that `cmd.exe` does not have.
///
/// See `ah_starting_point::build_shell` for the contract this pins.
#[tokio::test]
async fn test_host_fs_provider_clean_build_uses_platform_native_shell_git() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let git = create_git_provider(work_dir.path());
    let provider = HostFsStartingPointProvider::new(Box::new(git));

    // `ver` / `test` are builtins, not programs, so neither can be satisfied by
    // something that happens to be installed on the developer's `PATH`.
    let (build_command, expected_substring) = if cfg!(windows) {
        ("ver>shell-probe.txt", "Windows")
    } else {
        ("test -f README.md && echo posix>shell-probe.txt", "posix")
    };

    let build_config = BuildConfig {
        build_command: build_command.to_string(),
        env: Default::default(),
        timeout: None,
    };

    let sp = provider
        .create_clean_build(repo_dir.path().to_str().unwrap(), &commit, &build_config)
        .await
        .expect("clean build must succeed using the platform's native interpreter");

    let workspace = provider
        .prepare_workspace(&sp, WorkingCopyMode::Worktree)
        .await
        .expect("prepare workspace from the platform-native clean build");

    let probe = std::fs::read_to_string(workspace.exec_path.join("shell-probe.txt"))
        .expect("the build command must have produced its output file");
    assert!(
        probe.contains(expected_substring),
        "build ran under the wrong interpreter: expected output containing \
         {expected_substring:?}, got {probe:?}"
    );
}

/// A failing `build-command` must report *which* interpreter ran it and how to
/// change that. Without this, a POSIX-flavoured command failing under
/// `cmd.exe` on Windows produces a bare, mystifying syntax error.
#[tokio::test]
async fn test_host_fs_provider_clean_build_failure_names_the_interpreter_git() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let git = create_git_provider(work_dir.path());
    let provider = HostFsStartingPointProvider::new(Box::new(git));

    let build_config = BuildConfig {
        // `exit 1` is spelled identically in `sh` and `cmd.exe`, so this test
        // exercises the diagnostic and not a syntax difference.
        build_command: "exit 1".to_string(),
        env: Default::default(),
        timeout: None,
    };

    let error = provider
        .create_clean_build(repo_dir.path().to_str().unwrap(), &commit, &build_config)
        .await
        .expect_err("a build command exiting non-zero must fail the clean build");
    let rendered = format!("{error:#}");

    assert!(
        rendered.contains("build command failed under"),
        "the failure must name the interpreter it used: {rendered}"
    );
    let expected_flag = if cfg!(windows) { "/C" } else { "-c" };
    assert!(
        rendered.contains(expected_flag),
        "the failure must show the interpreter invocation ({expected_flag}): {rendered}"
    );
    assert!(
        rendered.contains(ah_config_types::command_execution::COMMAND_EXECUTION_SHELL_OS_PREFIX),
        "the failure must tell the user which configuration key selects a different \
         interpreter: {rendered}"
    );
}

/// The interpreter a provider was given by its owner is the one that runs the
/// build — the whole point of routing `command-execution-shell*` through the
/// provider rather than re-deriving it at the spawn site.
///
/// The probe is a command that only *one* of the two candidate interpreters can
/// run, so a regression that ignored the configured shell (or silently fell back
/// to the platform default) fails rather than passing by coincidence.
#[tokio::test]
async fn test_host_fs_provider_clean_build_honours_the_configured_command_shell_git() {
    use ah_starting_point::{BuildShell, ShellHost};

    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let git = create_git_provider(work_dir.path());

    // Configure the *opposite* of what this host would pick by default, then
    // assert the build really ran under it. On Windows that is impossible to
    // arrange without depending on an MSYS `sh` being installed — which is the
    // very thing this subsystem refuses to assume — so the Windows leg pins the
    // inverse property: a `command-execution-shell` naming a program that does
    // not exist must make the build fail, proving the value was honoured rather
    // than ignored.
    #[cfg(unix)]
    {
        let config = ah_config_types::command_execution::CommandExecutionConfig::from_root_entries(
            serde_json::json!({ "command-execution-shell": "sh -c" })
                .as_object()
                .unwrap()
                .clone(),
        )
        .expect("valid command-execution-shell");
        let provider = HostFsStartingPointProvider::new(Box::new(git)).with_command_shell(
            BuildShell::resolve_with_config(ShellHost::current(), &config, None),
        );

        let build_config = BuildConfig {
            build_command: "echo configured>shell-probe.txt".to_string(),
            env: Default::default(),
            timeout: None,
        };
        let sp = provider
            .create_clean_build(repo_dir.path().to_str().unwrap(), &commit, &build_config)
            .await
            .expect("clean build must succeed under the configured interpreter");
        let workspace = provider
            .prepare_workspace(&sp, WorkingCopyMode::Worktree)
            .await
            .expect("prepare workspace from the configured-shell clean build");
        let probe = std::fs::read_to_string(workspace.exec_path.join("shell-probe.txt"))
            .expect("the build command must have produced its output file");
        assert!(probe.contains("configured"), "unexpected probe: {probe:?}");
    }

    #[cfg(not(unix))]
    {
        let config = ah_config_types::command_execution::CommandExecutionConfig::from_root_entries(
            serde_json::json!({
                "command-execution-shell-windows":
                    ["ah-no-such-interpreter-exists.exe", "-c"],
            })
            .as_object()
            .unwrap()
            .clone(),
        )
        .expect("valid command-execution-shell");
        let provider = HostFsStartingPointProvider::new(Box::new(git)).with_command_shell(
            BuildShell::resolve_with_config(ShellHost::current(), &config, None),
        );

        let build_config = BuildConfig {
            // Trivially valid for every interpreter: only the *spawn* can fail.
            build_command: "echo hi".to_string(),
            env: Default::default(),
            timeout: None,
        };
        let error = provider
            .create_clean_build(repo_dir.path().to_str().unwrap(), &commit, &build_config)
            .await
            .expect_err("a configured interpreter that does not exist must fail the build");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("ah-no-such-interpreter-exists.exe"),
            "the configured interpreter must be the one that was spawned: {rendered}"
        );
        assert!(
            rendered.contains("command-execution-shell-windows"),
            "the diagnostic must name the key that selected it: {rendered}"
        );
    }
}

/// Advancing a clean build to a descendant commit should start from the
/// previous clean build snapshot so build caches/artifacts remain warm.
#[tokio::test]
async fn test_host_fs_provider_incremental_clean_build_reuses_previous_build_git() {
    let (repo_dir, commit_a) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let git = create_git_provider(work_dir.path());
    let provider = HostFsStartingPointProvider::new(Box::new(git));

    let build_config = BuildConfig {
        build_command: incremental_cache_build_command(),
        env: Default::default(),
        timeout: None,
    };

    let sp_a = provider
        .create_clean_build(repo_dir.path().to_str().unwrap(), &commit_a, &build_config)
        .await
        .expect("commit A clean build should succeed");
    assert_eq!(sp_a.kind, StartingPointKind::CleanBuild);

    std::fs::write(repo_dir.path().join("src.txt"), "source code v2\n").unwrap();
    run_git(repo_dir.path(), &["add", "."]);
    run_git(repo_dir.path(), &["commit", "-m", "second commit"]);
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo_dir.path())
        .reliable_output()
        .expect("git rev-parse");
    assert!(output.status.success(), "git rev-parse HEAD failed");
    let commit_b = String::from_utf8(output.stdout).unwrap().trim().to_string();
    assert_ne!(commit_a, commit_b);

    let sp_b = provider
        .create_clean_build(repo_dir.path().to_str().unwrap(), &commit_b, &build_config)
        .await
        .expect("commit B clean build should succeed");
    assert_eq!(sp_b.kind, StartingPointKind::CleanBuild);
    assert_eq!(sp_b.base_commit, commit_b);

    let workspace = provider
        .prepare_workspace(&sp_b, WorkingCopyMode::Worktree)
        .await
        .expect("prepare workspace from commit B clean build");

    let reused = std::fs::read_to_string(workspace.exec_path.join("cache-reused.txt"))
        .expect("commit B build should observe commit A cache marker");
    assert_eq!(reused.trim(), "warm");
    assert!(
        workspace.exec_path.join("cache-marker.txt").exists(),
        "cache marker from commit A should remain present in commit B build snapshot"
    );
    let src = std::fs::read_to_string(workspace.exec_path.join("src.txt")).unwrap();
    assert_eq!(src, "source code v2\n");
}

/// Verify that a clean clone workspace is truly pristine: it should
/// contain only tracked files and none of the untracked "build
/// artifacts" that were present in the source repo.
#[tokio::test]
async fn test_host_fs_provider_clean_clone_pristine_git() {
    let (repo_dir, commit) = create_test_repo();

    // Add untracked "build artifacts" to the repo working directory.
    std::fs::write(repo_dir.path().join("build_output.o"), "binary junk").unwrap();
    std::fs::create_dir_all(repo_dir.path().join("target")).unwrap();
    std::fs::write(repo_dir.path().join("target/debug"), "build artifact").unwrap();
    std::fs::write(repo_dir.path().join(".editor_config"), "editor settings").unwrap();

    let work_dir = TempDir::new().unwrap();
    let git = create_git_provider(work_dir.path());
    let provider = HostFsStartingPointProvider::new(Box::new(git));

    let sp = provider
        .create_clean_clone(repo_dir.path().to_str().unwrap(), &commit)
        .await
        .unwrap();

    // Prepare a workspace from the clean clone and verify it's pristine.
    let workspace = provider.prepare_workspace(&sp, WorkingCopyMode::Worktree).await.unwrap();

    // The workspace should contain ONLY the tracked files.
    assert!(
        workspace.exec_path.join("README.md").exists(),
        "tracked file README.md should exist"
    );
    assert!(
        workspace.exec_path.join("src.txt").exists(),
        "tracked file src.txt should exist"
    );
    assert!(
        workspace.exec_path.join("src/main.rs").exists(),
        "tracked file src/main.rs should exist"
    );

    // Build artifacts should NOT be present.
    assert!(
        !workspace.exec_path.join("build_output.o").exists(),
        "untracked file build_output.o should not exist"
    );
    assert!(
        !workspace.exec_path.join("target").exists(),
        "untracked directory target should not exist"
    );
    assert!(
        !workspace.exec_path.join(".editor_config").exists(),
        "untracked file .editor_config should not exist"
    );
}

/// Prepare a workspace from a clean clone starting point and verify the
/// returned `PreparedWorkspace` has valid on-disk state.
#[tokio::test]
async fn test_host_fs_provider_prepare_workspace_git() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let git = create_git_provider(work_dir.path());
    let provider = HostFsStartingPointProvider::new(Box::new(git));

    let sp = provider
        .create_clean_clone(repo_dir.path().to_str().unwrap(), &commit)
        .await
        .unwrap();

    let workspace = provider.prepare_workspace(&sp, WorkingCopyMode::Worktree).await.unwrap();

    // Workspace should be a real directory with the repo contents.
    assert!(
        workspace.exec_path.exists(),
        "workspace should exist on disk"
    );
    assert!(
        workspace.exec_path.join("README.md").exists(),
        "should have tracked files"
    );
    assert!(
        !workspace.cleanup_token.is_empty(),
        "should have cleanup token"
    );
}

/// A `build-command` that appends one line to `build-ledger.txt`.
///
/// `echo`, `>>` mean the same under both interpreters `build-command` runs
/// under (`sh -c` on Unix, `%ComSpec% /C` on Windows; see
/// `ah_starting_point::build_shell`). The ledger is untracked, and a clean
/// build snapshots every file, so a clean build's ledger holds one line per
/// build in the chain it descends from.
const BUILD_LEDGER_COMMAND: &str = "echo built>>build-ledger.txt";

/// Count the builds recorded in `build-ledger.txt`, independent of the
/// interpreter's line ending (`\n` from `sh`, `\r\n` from `cmd.exe`).
fn ledger_entries(contents: &str) -> usize {
    contents.lines().map(str::trim).filter(|line| !line.is_empty()).count()
}

/// Commit new `src.txt` contents in `repo` and return the new commit's hash.
fn commit_src_change(repo: &Path, contents: &str, message: &str) -> String {
    std::fs::write(repo.join("src.txt"), contents).expect("write src.txt");
    run_git(repo, &["commit", "-am", message]);
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .reliable_output()
        .expect("git rev-parse HEAD");
    assert!(
        output.status.success(),
        "git rev-parse HEAD failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("UTF-8 commit hash").trim().to_string()
}

/// Advancing to a commit starts from the clean build of its CLOSEST ancestor
/// (`specs/Session-Starting-Points.md` "Advancing to commit X+N": start from
/// the clean build at commit X; `StartingPointProvider::create_clean_build`:
/// "If a previous clean build exists for an ancestor commit, uses that for
/// incremental build benefits"). With clean builds at A and B on history
/// A-B-C, the build for C must start from B's build, not A's.
///
/// The in-memory catalog lists starting points oldest first, so A's build is
/// considered before B's and only the distance comparison can prefer B's.
/// The ledger of C's build counts its chain: A -> B -> C is three builds;
/// starting from A's build would give two.
///
/// Kills: `src/host_fs.rs:1187:30: replace < with == in HostFsStartingPointProvider::best_incremental_clean_build`
#[tokio::test]
async fn test_host_fs_provider_incremental_clean_build_starts_from_closest_ancestor_git() {
    let log = persistent_test_log("incremental-clean-build-closest-ancestor");
    let _failure_log = PersistentFailureLog(&log);
    let (repo_dir, commit_a) = create_test_repo();
    let work_dir = TempDir::new().expect("create provider work directory");
    let provider = HostFsStartingPointProvider::new(Box::new(create_git_provider(work_dir.path())));
    let repo_url = repo_dir.path().to_str().expect("UTF-8 repository path");
    let build_config = BuildConfig {
        build_command: BUILD_LEDGER_COMMAND.to_string(),
        env: Default::default(),
        timeout: None,
    };

    let sp_a = provider
        .create_clean_build(repo_url, &commit_a, &build_config)
        .await
        .unwrap_or_else(|error| panic!("clean build at A: {error:#}; log={}", log.display()));
    let commit_b = commit_src_change(repo_dir.path(), "source code v2\n", "second commit");
    let sp_b = provider
        .create_clean_build(repo_url, &commit_b, &build_config)
        .await
        .unwrap_or_else(|error| panic!("clean build at B: {error:#}; log={}", log.display()));
    let commit_c = commit_src_change(repo_dir.path(), "source code v3\n", "third commit");
    let sp_c = provider
        .create_clean_build(repo_url, &commit_c, &build_config)
        .await
        .unwrap_or_else(|error| panic!("clean build at C: {error:#}; log={}", log.display()));
    append_test_log(
        &log,
        &format!(
            "A={commit_a} sp_a={}\nB={commit_b} sp_b={}\nC={commit_c} sp_c={}",
            sp_a.id, sp_b.id, sp_c.id
        ),
    );

    let workspace = provider
        .prepare_workspace(&sp_c, WorkingCopyMode::Worktree)
        .await
        .unwrap_or_else(|error| panic!("prepare C's build: {error:#}; log={}", log.display()));
    let ledger = std::fs::read_to_string(workspace.exec_path.join("build-ledger.txt"))
        .unwrap_or_else(|error| panic!("read build ledger: {error}; log={}", log.display()));
    let src = std::fs::read_to_string(workspace.exec_path.join("src.txt"))
        .unwrap_or_else(|error| panic!("read src.txt: {error}; log={}", log.display()));
    provider
        .cleanup_workspace(&workspace)
        .await
        .unwrap_or_else(|error| panic!("cleanup workspace: {error:#}; log={}", log.display()));
    append_test_log(&log, &format!("ledger={ledger:?}\nsrc={src:?}"));

    assert_eq!(
        ledger_entries(&ledger),
        3,
        "C's build must start from B's build (closest ancestor), not A's; log={}",
        log.display()
    );
    assert_eq!(src, "source code v3\n", "log={}", log.display());
    append_test_log(&log, "result=pass");
}

/// A clean build at a commit that already has a clean clone starts from that
/// clean clone instead of creating another one
/// (`StartingPointProvider::create_clean_build`: "If a clean clone for the
/// given commit exists, uses it as the base"; `specs/Session-Starting-Points.md`:
/// "Clean mode maintains two snapshots per commit").
///
/// Kills: `src/host_fs.rs:1157:32: replace == with != in HostFsStartingPointProvider::clean_clone_for_commit`
#[tokio::test]
async fn test_host_fs_provider_clean_build_reuses_existing_clean_clone_git() {
    let log = persistent_test_log("clean-build-reuses-existing-clean-clone");
    let _failure_log = PersistentFailureLog(&log);
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().expect("create provider work directory");
    let provider = HostFsStartingPointProvider::new(Box::new(create_git_provider(work_dir.path())));
    let repo_url = repo_dir.path().to_str().expect("UTF-8 repository path");

    let clean_clone = provider
        .create_clean_clone(repo_url, &commit)
        .await
        .unwrap_or_else(|error| panic!("create clean clone: {error:#}; log={}", log.display()));
    let build_config = BuildConfig {
        build_command: "echo built>build-flag.txt".to_string(),
        env: Default::default(),
        timeout: None,
    };
    let clean_build = provider
        .create_clean_build(repo_url, &commit, &build_config)
        .await
        .unwrap_or_else(|error| panic!("create clean build: {error:#}; log={}", log.display()));

    let listed = provider
        .list(repo_url)
        .await
        .unwrap_or_else(|error| panic!("list: {error:#}; log={}", log.display()));
    let listed_summary: Vec<String> =
        listed.iter().map(|sp| format!("{}:{:?}", sp.id, sp.kind)).collect();
    append_test_log(
        &log,
        &format!(
            "clean_clone={} clean_build={} listed={listed_summary:?}",
            clean_clone.id, clean_build.id
        ),
    );

    // Exactly the two snapshots of this commit, newest first: no second clean clone.
    assert_eq!(listed.len(), 2, "log={}", log.display());
    assert_eq!(listed[0].id, clean_build.id, "log={}", log.display());
    assert_eq!(listed[1].id, clean_clone.id, "log={}", log.display());
    let found = provider
        .find(repo_url, &commit, Some(StartingPointKind::CleanClone))
        .await
        .unwrap_or_else(|error| panic!("find clean clone: {error:#}; log={}", log.display()));
    assert_eq!(
        found.map(|sp| sp.id),
        Some(clean_clone.id.clone()),
        "the newest clean clone must still be the one created first; log={}",
        log.display()
    );
    append_test_log(&log, "result=pass");
}
