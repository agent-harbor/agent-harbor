// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M9i: `ah open <agent-harbor://…>` decides a link from the operating system
//! with the one resolver and hands it to the surface that shows its target
//! (`specs/Intents.md` § Origins, D1, § Deciding, § Where the layer runs;
//! `specs/Handling-AH-URL-Scheme.md` § Intent delivery to session viewers).
//!
//! # What is real
//!
//! The built `ah` binary, run in a private home of the test's, against the
//! daemon's real control-socket connection loop and its real dashboard and
//! viewer registry (`ah_server::dashboards`, with the real process table),
//! served from this process as `tests/dashboard_lease.rs` serves it. The
//! viewers and the dashboard are real `ah_cli::dashboard_lease` leases on that
//! socket; what a viewer would show for an intent is
//! `tests/link_confirmation_m9i.rs`'s (ah-tui).
//!
//! The cases: a popup link reaches the viewer of its session only; with
//! `session-popup = "ask"` in the user's file it reaches it as `AskFirst`, and
//! a repository's `"open"` does not turn that off; an account switch reaches
//! it as Switch Account with the account preselected; a page link for the
//! TUI reaches the primary dashboard; a session with no viewer answers
//! `no-viewer`; a malformed link is refused and reaches nothing.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use ah_core::dashboard_wire::{DashboardSessionKind, OpenTarget, ViewerIntent, ViewerPopup};
use ah_process_output::ReliableOutput;
use ah_server::dashboards::{DashboardService, OsProcessTable};
use ah_server::rpc::server::{ControlPeer, serve_daemon_control_socket};
use ah_server::test_support::NullTaskManager;
use serde_json::Value;

/// Serves a fresh registry on `socket` until the returned task is aborted
/// (as `tests/dashboard_lease.rs` does).
fn start_daemon(socket: PathBuf) -> tokio::task::JoinHandle<()> {
    let _ = std::fs::remove_file(&socket);
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind the control socket");
    let service = Arc::new(DashboardService::with_process_table(
        ah_ipc::PeerProcess::effective_uid(),
        Box::new(OsProcessTable),
    ));
    tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        while let Ok((stream, _)) = listener.accept().await {
            let peer = ah_ipc::PeerProcess::of_unix_stream(&stream);
            let control = ControlPeer::new(peer, None).with_dashboards(Some(service.clone()));
            connections.spawn(async move {
                let _ = serve_daemon_control_socket(
                    Arc::new(NullTaskManager),
                    stream,
                    None,
                    None,
                    None,
                    control,
                    None,
                )
                .await;
            });
        }
    })
}

/// A private home: `ah` reads its configuration and the daemon's socket from
/// here only.
struct Home {
    dir: tempfile::TempDir,
    socket: PathBuf,
}

impl Home {
    fn new() -> Self {
        // Short: the control socket's path must fit `SUN_LEN`.
        let dir = tempfile::Builder::new().prefix("m9i").tempdir_in("/tmp").expect("a home");
        let socket = dir.path().join("c.sock");
        Self { dir, socket }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Write the user's configuration file.
    fn user_config(&self, toml: &str) {
        // With `AH_HOME` set, the user's file is `$AH_HOME/config.toml`
        // (`config-core` paths).
        let file = self.path().join("ah/config.toml");
        std::fs::create_dir_all(file.parent().unwrap()).expect("config dir");
        std::fs::write(file, toml).expect("write the user's config");
    }

    /// A git repository whose `.agents/config.toml` is `toml`.
    fn repo(&self, toml: &str) -> PathBuf {
        let repo = self.path().join("repo");
        std::fs::create_dir_all(repo.join(".agents")).expect("repo dir");
        std::fs::write(repo.join(".agents/config.toml"), toml).expect("write the repo's config");
        let init = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .reliable_output()
            .expect("git init");
        assert!(init.status.success(), "git init");
        repo
    }

    /// Run the built `ah open <url>` from `cwd`, with `repo` as the
    /// configuration's repository (`--repo`).
    fn ah_open(&self, url: &str, cwd: &Path, repo: Option<&Path>) -> Output {
        let home = self.path();
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        if let Some(repo) = repo {
            command.arg("--repo").arg(repo);
        }
        command
            .args(["open", url])
            .current_dir(cwd)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", home)
            .env("AH_HOME", home.join("ah"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env("AH_DAEMON_CONTROL_SOCK", &self.socket)
            .env("AH_DAEMON_CLIENT_NO_AUTOSPAWN", "1")
            .env("AH_DESKTOP_APP", "none")
            .env("RUST_LOG", "off")
            .reliable_output()
            .expect("run ah open")
    }
}

/// Runs `ah open` off the runtime the daemon is served on: in the home, or in
/// `repo` with its configuration.
async fn open(home: &Arc<Home>, url: &str, repo: Option<PathBuf>) -> (Output, Value) {
    let home = Arc::clone(home);
    let url = url.to_string();
    let output = tokio::task::spawn_blocking(move || {
        home.ah_open(
            &url,
            repo.as_deref().unwrap_or(home.path()),
            repo.as_deref(),
        )
    })
    .await
    .expect("ah open ran");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout.lines().last().unwrap_or_default().to_string();
    let answer = serde_json::from_str(&line).unwrap_or_else(|_| {
        panic!(
            "one JSON line on stdout; stdout {stdout:?}, stderr {:?}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output, answer)
}

async fn next<T>(channel: &mut tokio::sync::mpsc::UnboundedReceiver<T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), channel.recv())
        .await
        .expect("it arrives within 5 s")
        .expect("the channel stays open")
}

/// Nothing arrives on `channel` within a short wait.
async fn nothing<T: std::fmt::Debug>(channel: &mut tokio::sync::mpsc::UnboundedReceiver<T>) {
    if let Ok(Some(item)) = tokio::time::timeout(Duration::from_millis(300), channel.recv()).await {
        panic!("nothing was to arrive, but {item:?} did");
    }
}

const ONE: &str = "ses-m9i-one";
const TWO: &str = "ses-m9i-two";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m9i_ah_open_hands_a_link_to_the_surface_that_shows_its_target() {
    let home = Arc::new(Home::new());
    let daemon = start_daemon(home.socket.clone());

    let one = ah_cli::dashboard_lease::register_viewer(&home.socket, ONE)
        .await
        .expect("the first viewer registers");
    let mut one_intents = one.take_intents().expect("its intents");
    let two = ah_cli::dashboard_lease::register_viewer(&home.socket, TWO)
        .await
        .expect("the second viewer registers");
    let mut two_intents = two.take_intents().expect("its intents");

    // A popup link reaches the viewer of its session at once (the default,
    // `open`), and no other viewer.
    let link = format!("agent-harbor://session/{ONE}/popup/cost");
    let (output, answer) = open(&home, &link, None).await;
    assert!(output.status.success(), "{answer}");
    assert_eq!(answer["outcome"], "delivered", "{answer}");
    assert_eq!(answer["viewer_id"], one.current().id.as_str());
    assert_eq!(
        next(&mut one_intents).await,
        ViewerIntent::Popup {
            popup: ViewerPopup::Cost
        }
    );
    nothing(&mut two_intents).await;

    // An account switch reaches it as Switch Account, the account preselected.
    let link = format!("agent-harbor://account/switch?session={TWO}&to=claude:work");
    let (output, answer) = open(&home, &link, None).await;
    assert!(output.status.success(), "{answer}");
    assert_eq!(answer["outcome"], "delivered", "{answer}");
    assert_eq!(
        next(&mut two_intents).await,
        ViewerIntent::SwitchAccount {
            to: Some("claude:work".to_string())
        }
    );

    // No viewer shows the session, and there is no app and no WebUI: nowhere
    // (AUL-AREQ4), an error, and nothing is delivered.
    let (output, answer) = open(
        &home,
        "agent-harbor://session/ses-m9i-none/popup/context",
        None,
    )
    .await;
    assert!(!output.status.success(), "{answer}");
    assert_eq!(answer["outcome"], "nowhere", "{answer}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("`ah tui` or `ah webui`"),
        "it says how to start one"
    );
    nothing(&mut one_intents).await;
    nothing(&mut two_intents).await;

    // A malformed link is refused, and reaches nothing.
    let (output, answer) = open(
        &home,
        &format!("agent-harbor://session/{ONE}/popup/secrets"),
        None,
    )
    .await;
    assert!(!output.status.success());
    assert_eq!(answer["outcome"], "refused", "{answer}");
    nothing(&mut one_intents).await;

    daemon.abort();
}

/// `session-popup = "ask"` in the user's file makes a popup link ask in the
/// viewer first; a repository's `"open"`, which an agent in a session could
/// write, does not turn that off (the policy floor).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m9i_a_popup_link_asks_first_when_the_users_file_says_ask() {
    let home = Arc::new(Home::new());
    let daemon = start_daemon(home.socket.clone());
    let viewer = ah_cli::dashboard_lease::register_viewer(&home.socket, ONE)
        .await
        .expect("the viewer registers");
    let mut intents = viewer.take_intents().expect("its intents");
    let link = format!("agent-harbor://session/{ONE}/popup/account");
    let ask_first = ViewerIntent::AskFirst {
        popup: ViewerPopup::Account,
    };

    home.user_config("[intents.from-links]\nsession-popup = \"ask\"\n");
    let (output, answer) = open(&home, &link, None).await;
    assert!(output.status.success(), "{answer}");
    assert_eq!(answer["outcome"], "delivered", "{answer}");
    assert_eq!(next(&mut intents).await, ask_first);

    let repo = home.repo("[intents.from-links]\nsession-popup = \"open\"\n");
    let (output, answer) = open(&home, &link, Some(repo)).await;
    assert!(output.status.success(), "{answer}");
    assert_eq!(
        next(&mut intents).await,
        ask_first,
        "a repository's `open` does not turn the confirmation off"
    );

    // A repository's `ask` turns it on.
    home.user_config("[intents.from-links]\nsession-popup = \"open\"\n");
    let repo = home.repo("[intents.from-links]\nsession-popup = \"ask\"\n");
    let (output, answer) = open(&home, &link, Some(repo)).await;
    assert!(output.status.success(), "{answer}");
    assert_eq!(next(&mut intents).await, ask_first);

    // The control: with the user's file saying nothing, it opens at once.
    home.user_config("");
    let (_, answer) = open(&home, &link, None).await;
    assert_eq!(answer["outcome"], "delivered", "{answer}");
    assert_eq!(
        next(&mut intents).await,
        ViewerIntent::Popup {
            popup: ViewerPopup::Account
        }
    );
    daemon.abort();
}

/// A page link for the TUI reaches the primary dashboard; with none running,
/// `no-primary`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m9i_a_tui_page_link_reaches_the_primary_dashboard() {
    let home = Arc::new(Home::new());
    let daemon = start_daemon(home.socket.clone());
    let link = "agent-harbor://task/01JM9ITASK?surface=tui";

    let (output, answer) = open(&home, link, None).await;
    assert_eq!(answer["outcome"], "no-primary", "{answer}");
    let _ = output;

    let lease =
        ah_cli::dashboard_lease::register(&home.socket, DashboardSessionKind::LocalGui, true)
            .await
            .expect("the dashboard registers");
    let mut targets = lease.take_targets().expect("its targets");
    let (output, answer) = open(&home, link, None).await;
    assert!(output.status.success(), "{answer}");
    assert_eq!(answer["outcome"], "delivered", "{answer}");
    assert_eq!(
        next(&mut targets).await,
        OpenTarget::Task {
            task_id: "01JM9ITASK".to_string()
        }
    );
    daemon.abort();
}
