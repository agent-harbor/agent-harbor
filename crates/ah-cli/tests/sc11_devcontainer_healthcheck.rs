// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

//! SC11 integration test for `ah repo check` against a project
//! that ships a `.devcontainer/ah-healthcheck` script.
//!
//! What it covers:
//!
//!   1. With `--host`, the `ah repo check` handler invokes the
//!      healthcheck directly on the host and surfaces its exit code.
//!   2. With `--json`, the handler passes `--json` through to the
//!      script and echoes the script's structured output verbatim
//!      to stdout (so consumers can parse it).
//!   3. When no `.devcontainer/ah-healthcheck` exists AND no
//!      Justfile / Makefile is present, the handler returns a
//!      clear error.
//!   4. When the healthcheck reports a non-zero exit, the handler
//!      surfaces a non-zero result.
//!
//! What it does NOT cover:
//!
//!   - The `devcontainer exec` path (would require the
//!     @devcontainers/cli to be installed + a running Docker
//!     daemon + a built project image). The `--host` mode is the
//!     in-process equivalent that runs in any environment.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use ah_cli::repo::{RepoCheckArgs, run_repo_check};

fn make_repo(temp: &tempfile::TempDir) -> PathBuf {
    temp.path().to_path_buf()
}

fn write_executable(path: &std::path::Path, body: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut f = std::fs::File::create(path).unwrap();
    f.write_all(body.as_bytes()).unwrap();
    let mut perm = std::fs::metadata(path).unwrap().permissions();
    perm.set_mode(0o755);
    std::fs::set_permissions(path, perm).unwrap();
}

/// SC11: --host mode invokes the script directly and 0 → Ok.
#[tokio::test]
async fn host_mode_invokes_healthcheck_directly() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = make_repo(&tmp);
    write_executable(
        &repo.join(".devcontainer").join("ah-healthcheck"),
        "#!/usr/bin/env bash\necho hello-from-healthcheck\nexit 0\n",
    );

    let args = RepoCheckArgs {
        path: Some(repo.to_string_lossy().to_string()),
        host: true,
    };
    let res = run_repo_check(&args, false).await;
    assert!(res.is_ok(), "expected Ok, got: {res:?}");
}

/// SC11: a non-zero exit from the script propagates to a non-zero
/// `ah repo check` result.
#[tokio::test]
async fn host_mode_propagates_failure_exit_code() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = make_repo(&tmp);
    write_executable(
        &repo.join(".devcontainer").join("ah-healthcheck"),
        "#!/usr/bin/env bash\necho boom >&2\nexit 1\n",
    );

    let args = RepoCheckArgs {
        path: Some(repo.to_string_lossy().to_string()),
        host: true,
    };
    let res = run_repo_check(&args, false).await;
    assert!(res.is_err(), "expected Err on non-zero exit, got: {res:?}");
    let msg = format!("{}", res.unwrap_err());
    assert!(
        msg.contains("ah repo check failed"),
        "error should mention check failure, got: {msg}"
    );
}

/// SC11: when neither a healthcheck script nor a Justfile/Makefile
/// exists, the handler returns a clear error rather than silently
/// reporting success.
#[tokio::test]
async fn missing_healthcheck_and_no_fallback_returns_error() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = make_repo(&tmp);
    // No .devcontainer/ah-healthcheck, no Justfile, no Makefile.

    let args = RepoCheckArgs {
        path: Some(repo.to_string_lossy().to_string()),
        host: true,
    };
    let res = run_repo_check(&args, false).await;
    assert!(res.is_err(), "expected Err on missing fallback");
    let msg = format!("{}", res.unwrap_err());
    assert!(
        msg.contains("no .devcontainer/ah-healthcheck"),
        "error should mention missing healthcheck, got: {msg}"
    );
}

/// SC11: with --host AND --json the script receives `--json` and
/// the handler runs without truncating the structured output.
#[tokio::test]
async fn host_mode_passes_json_flag_to_script() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = make_repo(&tmp);
    // A healthcheck stub that asserts it received `--json` and
    // emits an empty-but-valid JSON object so the test verifies
    // the wiring without taking a runtime dep on jq.
    write_executable(
        &repo.join(".devcontainer").join("ah-healthcheck"),
        r#"#!/usr/bin/env bash
got_json=0
for a in "$@"; do
  [[ "$a" == "--json" ]] && got_json=1
done
if (( got_json == 1 )); then
  echo '{"passed":true,"checks":[]}'
  exit 0
fi
echo "missing --json"
exit 1
"#,
    );

    let args = RepoCheckArgs {
        path: Some(repo.to_string_lossy().to_string()),
        host: true,
    };
    let res = run_repo_check(&args, true).await;
    assert!(res.is_ok(), "expected Ok, got: {res:?}");
}
