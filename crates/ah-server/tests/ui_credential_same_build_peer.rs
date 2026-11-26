// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An unsigned (developer-build) daemon gives a UI credential to a client
//! that runs **its own build**, however the client spelled the build's path,
//! and still refuses a different binary
//! (`specs/Sensitive-Data-Sources.md` § "Daemon authentication as
//! implemented (SDS5)", `ah_ipc::codesign::attest_unsigned_peer`).
//!
//! Regression test for
//! `issues/2026-11-25-an-unsigned-daemon-refuses-its-own-build-run-from-another-path.org`:
//! `ah browser real-sites sign-in`, run from the very binary the daemon ran,
//! was refused its UI credential ("this unsigned build accepts only its own
//! executable, not ...") and fell back to the loopback remote view, because
//! the rule identified the daemon's build by its executable *path*, and one
//! build can live at several paths (two byte-identical files of one build sat
//! in the target directory the daemon ran from). The rule now compares the
//! running code's cdhash.
//!
//! The daemon side is this test process: a real Unix-domain socket served by
//! the real `serve_daemon_control_socket` with the real `ControlPeer::new`, so
//! the attestation is the kernel's own (audit token, Security framework). The
//! client is **this same test binary**, started again through another
//! spelling of its path, running the ignored
//! [`child_requests_a_ui_credential`] cell, which asks for a connection-bound
//! GUI token exactly as `ah browser real-sites sign-in` does
//! (`request_ui_credential_on_stream`). The other paths are a symbolic
//! link, a hard link, the data volume's firmlink spelling
//! (`/System/Volumes/Data/...`) and a byte-identical copy (another file of
//! the same build, as on the host where the defect was seen). The different
//! binary is `/usr/bin/nc`, a validly signed executable with other code.
//!
//! macOS only: the code-signature attestation exists only there (Linux
//! attests the sandbox alone).
#![cfg(target_os = "macos")]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ah_core::control_plane_wire::UI_CREDENTIAL_CONNECTION_GUI_TOKEN;
use ah_process_output::ReliableOutput as _;
use ah_server::rpc::server::{
    ControlPeer, UiCredentialMinter, authorize_ui_credential_peer, serve_daemon_control_socket,
};
use ah_server::test_support::NullTaskManager;

/// The environment variable naming the socket the child connects to; the
/// child cell does nothing without it.
const CHILD_SOCKET_ENV: &str = "AH_TEST_UI_CREDENTIAL_SOCKET";
/// The ignored cell the child runs.
const CHILD_CELL: &str = "child_requests_a_ui_credential";
/// The environment variable naming the file the child writes its outcome
/// to (`minted <secret>` or `refused <reason>`).
const CHILD_OUTCOME_ENV: &str = "AH_TEST_UI_CREDENTIAL_OUTCOME";
/// The invented credential the test's minter returns.
const MINTED: &str = "invented-ui-credential";

/// The test's log, one file per run (AGENTS.md § Test writing guidelines):
/// every step and the children's output go here, and only its path is
/// printed when an assertion fails.
struct Log {
    path: PathBuf,
    file: std::fs::File,
}

impl Log {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-test-logs");
        std::fs::create_dir_all(&dir).expect("log directory");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, text: impl std::fmt::Display) {
        let _ = writeln!(self.file, "{text}");
    }

    fn fail(&self, message: impl std::fmt::Display) -> ! {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        panic!("{message} (log: {}, {size} bytes)", self.path.display());
    }
}

/// The daemon's minter, reduced to a fixed invented string: what is under
/// test is the gate in front of it.
fn minter() -> UiCredentialMinter {
    UiCredentialMinter::new(|_| Ok(MINTED.to_string()), |_| Ok(0))
}

/// Serve exactly one control-socket connection on `socket` with the peer
/// the kernel reports, as the production daemon wires it
/// (`ah_cli::daemon::runtime`).
async fn serve_one(listener: tokio::net::UnixListener) {
    let Ok((stream, _)) = listener.accept().await else {
        return;
    };
    let peer = ah_ipc::PeerProcess::of_unix_stream(&stream);
    let control_peer = ControlPeer::new(peer, Some(minter()));
    let _ = serve_daemon_control_socket(
        Arc::new(NullTaskManager),
        stream,
        None,
        None,
        None,
        control_peer,
        None,
    )
    .await;
}

/// Start this test binary through `spelling`, let it ask the daemon served
/// here for a UI credential, and return its outcome line.
async fn outcome_through(log: &mut Log, dir: &Path, spelling: &Path) -> String {
    // Short names: a Unix socket path must fit `sun_path` (104 bytes here).
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let socket = dir.join(format!(
        "c{}.sock",
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind the control socket");
    let served = tokio::spawn(serve_one(listener));
    let outcome_file = socket.with_extension("outcome");
    let spelling_owned = spelling.to_path_buf();
    let socket_owned = socket.clone();
    let outcome_owned = outcome_file.clone();
    let output = tokio::task::spawn_blocking(move || {
        Command::new(&spelling_owned)
            .args([CHILD_CELL, "--exact", "--ignored", "--nocapture"])
            .env(CHILD_SOCKET_ENV, &socket_owned)
            .env(CHILD_OUTCOME_ENV, &outcome_owned)
            .stdin(Stdio::null())
            .reliable_output()
    });
    let output = tokio::time::timeout(Duration::from_secs(60), output)
        .await
        .unwrap_or_else(|_| log.fail(format!("{} did not finish in 60s", spelling.display())))
        .expect("join")
        .unwrap_or_else(|error| log.fail(format!("start {}: {error}", spelling.display())));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    log.line(format!(
        "--- child via {} (exit {:?})\n{stdout}\n--- stderr\n{}",
        spelling.display(),
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    ));
    let _ = tokio::time::timeout(Duration::from_secs(10), served).await;
    std::fs::read_to_string(&outcome_file)
        .unwrap_or_else(|_| log.fail(format!("no outcome from {}", spelling.display())))
}

/// Other paths of `exe`'s build: a symbolic link, a hard link and (where it
/// names the same file) the firmlink spelling, each checked to name the very
/// same file (device and inode), and a byte-identical copy.
fn other_spellings(log: &mut Log, exe: &Path, dir: &Path) -> Vec<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;
    let identity = |path: &Path| std::fs::metadata(path).map(|m| (m.dev(), m.ino())).ok();
    let original = identity(exe).expect("the test binary's identity");

    let symlink = dir.join("symlinked-build");
    std::os::unix::fs::symlink(exe, &symlink).expect("symlink the test binary");
    // A hard link must sit on the test binary's own volume: in the target
    // directory's scratch space Cargo gives integration tests, in a
    // directory of this run's own.
    let hard_dir =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("same-build-{}", std::process::id()));
    std::fs::create_dir_all(&hard_dir).expect("hard-link directory");
    let hardlink = hard_dir.join("hardlinked-build");
    let _ = std::fs::remove_file(&hardlink);
    std::fs::hard_link(exe, &hardlink).expect("hard-link the test binary");
    let firmlink = Path::new("/System/Volumes/Data").join(
        exe.canonicalize()
            .expect("canonical test binary")
            .strip_prefix("/")
            .expect("absolute"),
    );

    // A byte-identical copy: another file of the same build, as a Cargo
    // target directory holds once its `debug/<bin>` and
    // `debug/deps/<bin>-<hash>` hard links are broken (a copied target
    // directory). Same code, so the same cdhash; another inode and path.
    let copy = hard_dir.join("copied-build");
    std::fs::copy(exe, &copy).expect("copy the test binary");

    let mut spellings = vec![symlink, hardlink];
    if identity(&firmlink) == Some(original) {
        spellings.push(firmlink);
    } else {
        log.line(format!(
            "{} is not the test binary on this host; that spelling is not exercised",
            firmlink.display()
        ));
    }
    for spelling in &spellings {
        assert_eq!(
            identity(spelling),
            Some(original),
            "{} names the test binary",
            spelling.display()
        );
    }
    assert_eq!(
        std::fs::read(&copy).ok(),
        std::fs::read(exe).ok(),
        "the copy is byte-identical"
    );
    spellings.push(copy);
    spellings
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_macos_the_same_build_under_another_path_gets_a_ui_credential_and_another_binary_does_not()
 {
    let mut log = Log::new("ui_credential_same_build_peer");
    // Under /tmp rather than $TMPDIR, whose per-user path leaves too little
    // of `sun_path` for the sockets.
    let dir = tempfile::Builder::new().prefix("ahsb").tempdir_in("/tmp").expect("tempdir");
    let exe = std::env::current_exe().expect("the test binary");
    log.line(format!("test binary: {}", exe.display()));
    let spellings = other_spellings(&mut log, &exe, dir.path());

    let mut refused = Vec::new();
    for spelling in std::iter::once(exe.clone()).chain(spellings.iter().cloned()) {
        let outcome = outcome_through(&mut log, dir.path(), &spelling).await;
        log.line(format!("{} -> {outcome}", spelling.display()));
        if outcome != format!("minted {MINTED}") {
            refused.push(format!("{}: {outcome}", spelling.display()));
        }
    }
    if let Some(hard_dir) = spellings.last().and_then(|p| p.parent()) {
        let _ = std::fs::remove_dir_all(hard_dir);
    }
    if !refused.is_empty() {
        log.fail(format!(
            "the daemon's own build was refused a UI credential through: {refused:?}"
        ));
    }

    // A different binary, validly signed: refused by the same decision.
    let socket = dir.path().join("nc.sock");
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
    let mut nc = Command::new("/usr/bin/nc")
        .arg("-U")
        .arg(&socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn /usr/bin/nc");
    let (stream, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
        .await
        .unwrap_or_else(|_| log.fail("nc did not connect in 10s"))
        .expect("accept nc");
    let decision = authorize_ui_credential_peer(&ah_ipc::PeerProcess::of_unix_stream(&stream));
    let _ = nc.kill();
    let _ = nc.wait();
    log.line(format!("/usr/bin/nc -> {decision:?}"));
    match decision {
        Err(reason)
            if reason.contains("not an Agent Harbor binary signed like the daemon")
                && reason.contains("accepts only its own executable") => {}
        other => log.fail(format!("a different binary must be refused: {other:?}")),
    }
}

/// The child half of the test above: connect to the daemon socket the parent
/// names and ask for a connection-bound GUI token, writing the outcome to
/// the file the parent names.
/// Ignored, so it runs only when the parent starts it.
#[tokio::test]
#[ignore = "the child of on_macos_the_same_build_under_another_path_gets_a_ui_credential_and_another_binary_does_not"]
async fn child_requests_a_ui_credential() {
    // Run on its own (`--run-ignored`), with no parent, it has nothing to
    // do: the parent test is what asserts.
    let (Some(socket), Some(outcome_file)) = (
        std::env::var_os(CHILD_SOCKET_ENV),
        std::env::var_os(CHILD_OUTCOME_ENV),
    ) else {
        return;
    };
    let stream = ah_ipc::connect(Path::new(&socket)).await.expect("connect to the parent");
    let mut stream: ah_ipc::BoxedIpcStream = Box::new(stream);
    let outcome = ah_server::rpc::client::request_ui_credential_on_stream(
        &mut stream,
        UI_CREDENTIAL_CONNECTION_GUI_TOKEN,
    )
    .await;
    let outcome = match outcome {
        Ok(secret) => format!("minted {secret}"),
        Err(reason) => format!("refused {reason}"),
    };
    std::fs::write(&outcome_file, outcome).expect("write the outcome");
}
