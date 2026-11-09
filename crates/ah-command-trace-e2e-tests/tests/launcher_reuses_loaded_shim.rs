// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A launcher started under the command-trace shim gives its child that same
//! shim file, so the child loads one copy and each of its commands is
//! reported once (`specs/Command-Execution-Tracing.md`, "Several copies of
//! the shim": "A launcher reuses the shim it runs under").
//!
//! The launcher is `llm-api-proxy raw-tls-mitm-launch`, the reduction of the
//! issue that recorded the second copy: run under an outer shim (an `ah`
//! session's preload), with no `--shim` and no `AH_COMMAND_TRACE_SHIM`, it
//! used to add the shim of its own `deps/` beside the outer one, and on Linux
//! every hook then ran twice. The outer shim here is a copy of the built shim
//! in a directory of its own, named as the shim's artifact (as an installed
//! shim is), so it is a different file from the one the launcher's search
//! finds. The child is `loaded_shims`, which lists the shim files mapped into
//! it (`/proc/self/maps` on Linux, dyld's image list on macOS); a real
//! recorder socket ([`TestServer`]) counts the `CommandStart` reports naming
//! the child's marker argument. Nothing is mocked: the real launcher, shim,
//! loader and recorder protocol run.
//!
//! The reference for "one copy" is the same launch with the outer file also
//! named explicitly (`AH_COMMAND_TRACE_SHIM`), which loads one copy by
//! construction whatever the launcher's search does.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::process::Stdio;

use ah_command_trace_proto::{Request, shim_artifact};
use ah_command_trace_server::test_utils::TestServer;
use tokio::process::Command;
use tokio::time::{Duration, sleep, timeout};

/// How long one launch may take.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(60);

/// The loader variable that inserts the shim on this platform.
const PRELOAD_VAR: &str = if cfg!(target_os = "macos") {
    "DYLD_INSERT_LIBRARIES"
} else {
    "LD_PRELOAD"
};

/// What one launch did.
struct Launch {
    /// The shim files loaded into the child, canonicalized and sorted.
    child_shims: Vec<PathBuf>,
    /// `CommandStart` reports whose argv carries the child's marker.
    child_starts: usize,
}

/// The `llm-api-proxy` binary of this build, built if it is not there yet.
///
/// The binary is the code under test, yet `cargo nextest run` of this crate
/// does not rebuild it: this crate depends on `llm-api-proxy` as a library.
/// The workspace test build (`just build-rust-test-binaries`) builds it with
/// every other test binary. A focused run must build it first
/// (`cargo build -p llm-api-proxy --bin llm-api-proxy`), or it judges whatever
/// binary an earlier build left. Building it here unconditionally is not an
/// option: `-p llm-api-proxy` alone resolves other features than the
/// workspace build, so it recompiles most of the dependency graph and the
/// test outlives its timeout. This follows the crate's other launcher tests
/// (`connect_redirect_mitm.rs`).
fn llm_api_proxy_path() -> PathBuf {
    let exe = std::env::current_exe().expect("current test executable");
    let profile_dir = exe
        .parent()
        .and_then(Path::parent)
        .expect("the test executable is in <profile>/deps");
    let path = profile_dir.join("llm-api-proxy");
    if !path.is_file() {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
        let status = std::process::Command::new(cargo)
            .args(["build", "-p", "llm-api-proxy", "--bin", "llm-api-proxy"])
            .status()
            .expect("invoke cargo build for llm-api-proxy");
        assert!(status.success(), "failed to build llm-api-proxy");
    }
    path
}

/// Fail unless this test process runs without a command-trace shim. Run from
/// an `ah` session, its shim propagates itself into the launcher on top of
/// the preload this test gives it, and the counts below would describe that
/// shim rather than the launcher's choice.
fn assert_not_under_a_shim() {
    assert_eq!(
        shim_artifact::loaded_in_process(),
        None,
        "a command-trace shim is loaded into this test process; run it outside an `ah` \
         session (`env -u {PRELOAD_VAR} -u AH_CMDTRACE_SOCKET ...`)"
    );
}

/// A copy of the built shim in `dir`, named as the shim's artifact: the
/// stand-in for the session's (installed) shim the launcher runs under.
fn outer_shim(dir: &Path) -> PathBuf {
    let built = ah_command_trace_e2e_tests::find_shim_path();
    let outer_dir = dir.join("outer");
    std::fs::create_dir_all(&outer_dir).expect("outer shim directory");
    let outer = outer_dir.join(shim_artifact::canonical_file_name());
    std::fs::copy(&built, &outer).expect("copy the shim");
    outer
}

/// Run `raw-tls-mitm-launch` with `outer` preloaded and a recorder listening,
/// its child being `loaded_shims <marker>`; `explicit` is given as
/// `AH_COMMAND_TRACE_SHIM`.
async fn launch(dir: &Path, outer: &Path, explicit: Option<&Path>, marker: &str) -> Launch {
    let run_dir = dir.join(marker);
    std::fs::create_dir_all(&run_dir).expect("run directory");
    let socket = run_dir.join("trace.sock");
    let server = TestServer::new(&socket);
    let server_task = tokio::spawn({
        let server = server.clone();
        async move { server.serve().await }
    });
    // The listener is bound before the launcher's shim first connects.
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }

    let mut command = Command::new(llm_api_proxy_path());
    command
        .args([
            "raw-tls-mitm-launch",
            "--origin",
            "127.0.0.1:9",
            "--out-dir",
        ])
        .arg(run_dir.join("out"))
        .args([
            "--route",
            "api.openai.com=http://127.0.0.1:1,backend=http://127.0.0.1:1",
            "--",
        ])
        .arg(env!("CARGO_BIN_EXE_loaded_shims"))
        .arg(marker)
        .env(PRELOAD_VAR, outer)
        .env("AH_CMDTRACE_SOCKET", &socket)
        .env_remove("AH_CMDTRACE_LOG")
        .env_remove("AH_CMDTRACE_SHIM_PATH")
        .env_remove("AH_COMMAND_TRACE_SHIM")
        .env_remove("AH_CMDTRACE_HIDE_PRELOAD_ENV")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if let Some(explicit) = explicit {
        command.env("AH_COMMAND_TRACE_SHIM", explicit);
    }
    let output = timeout(LAUNCH_TIMEOUT, command.output())
        .await
        .expect("raw-tls-mitm-launch timed out")
        .expect("run raw-tls-mitm-launch");
    // The launcher writes its child's stdout into its artifacts directory.
    let stdout =
        std::fs::read_to_string(run_dir.join("out").join("child.stdout.log")).unwrap_or_default();
    assert!(
        output.status.success(),
        "raw-tls-mitm-launch failed: {:?}, child stdout: {stdout}, stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    // Let the shims' last reports arrive.
    sleep(Duration::from_millis(500)).await;
    let requests = server.get_requests().await;
    server_task.abort();

    let mut child_shims: Vec<PathBuf> = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("shim="))
        .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path)))
        .collect();
    child_shims.sort();
    child_shims.dedup();
    let child_starts = requests
        .iter()
        .filter(|request| match request {
            Request::CommandStart(start) => start.args.iter().any(|arg| arg == marker.as_bytes()),
            _ => false,
        })
        .count();
    Launch {
        child_shims,
        child_starts,
    }
}

/// Under an outer shim, with nothing named explicitly, the launcher's child
/// loads exactly the outer file and is reported as often as when that file
/// is named explicitly (one copy); before the reuse rule it loaded the
/// launcher's `deps/` shim as well and, on Linux, was reported twice as often.
#[tokio::test]
async fn a_launcher_under_the_shim_gives_its_child_that_one_copy() {
    assert_not_under_a_shim();
    let dir = tempfile::tempdir().expect("tmpdir");
    let outer = outer_shim(dir.path());
    let outer_canonical = std::fs::canonicalize(&outer).expect("canonical outer shim");

    let reference = launch(dir.path(), &outer, Some(&outer), "reuse-reference-run").await;
    assert_eq!(
        reference.child_shims,
        vec![outer_canonical.clone()],
        "naming the outer shim explicitly must give the child that one copy"
    );
    assert!(
        reference.child_starts >= 1,
        "the child must be reported at least once"
    );

    let reused = launch(dir.path(), &outer, None, "reuse-fallback-run").await;
    // One assertion for both, so a failure shows the copies and the reports
    // together.
    assert_eq!(
        (reused.child_shims, reused.child_starts),
        (vec![outer_canonical], reference.child_starts),
        "the launcher must hand its child the shim it runs under, and only that one, and the \
         child must be reported as often as with that one copy named explicitly"
    );
}

/// An explicit setting still wins when it names another file than the shim
/// the launcher runs under: the launcher uses it as given (the spec's rule
/// asks for no deduplication), so the child loads both files.
#[tokio::test]
async fn an_explicit_shim_naming_another_file_is_still_honoured() {
    assert_not_under_a_shim();
    let dir = tempfile::tempdir().expect("tmpdir");
    let outer = outer_shim(dir.path());
    let explicit = ah_command_trace_e2e_tests::find_shim_path();

    let run = launch(dir.path(), &outer, Some(&explicit), "explicit-other-run").await;
    let mut expected = vec![
        std::fs::canonicalize(&outer).expect("canonical outer shim"),
        std::fs::canonicalize(&explicit).expect("canonical explicit shim"),
    ];
    expected.sort();
    assert_eq!(
        run.child_shims, expected,
        "the explicit shim must reach the child beside the one it inherits"
    );
}
