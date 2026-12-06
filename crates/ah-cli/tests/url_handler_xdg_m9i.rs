// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M9i verification "end to end from os", on Linux: `ah-url-handler register`
//! makes the handler the user's handler of `agent-harbor://` with `xdg-mime`,
//! and `xdg-open <link>` (what a browser or any application runs) delivers the
//! link through the handler and `ah open` into a running session viewer
//! (`specs/Handling-AH-URL-Scheme.md` AUL-AREQ4 to AUL-AREQ6; `specs/Intents.md`
//! § Deciding).
//!
//! # What is real
//!
//! `xdg-mime` and `xdg-open` (xdg-utils, in a private `HOME` with its own
//! `XDG_*` directories, so the user's registration is never touched), the
//! built `ah-url-handler` and `ah` (the handler runs the `ah` beside it), and
//! the daemon's control-socket loop with its real viewer registry, served from
//! this process as `tests/dashboard_lease.rs` serves it, with real viewer
//! leases.
//!
//! Faked, at the process boundary: the browser and the notification service.
//! CI has neither, and what matters is what Agent Harbor asks of them; a
//! `notify-send` and an `xdg-open` on the handler's `PATH` record their
//! arguments (the test runs the real `xdg-open` by its absolute path). The
//! desktop app is a script named by `AH_DESKTOP_APP` that records the link.
//!
//! `ah-url-handler` must be built beside `ah` (`target/debug`): the recipe
//! `just test-url-handler-e2e` builds it and runs this file under Xvfb.
#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use ah_core::dashboard_wire::{ViewerIntent, ViewerPopup};
use ah_process_output::ReliableOutput;
use ah_server::dashboards::{DashboardService, OsProcessTable};
use ah_server::rpc::server::{ControlPeer, serve_daemon_control_socket};
use ah_server::test_support::NullTaskManager;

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

/// The built handler, beside the built `ah`.
fn handler_bin() -> PathBuf {
    let handler = Path::new(env!("CARGO_BIN_EXE_ah")).with_file_name("ah-url-handler");
    assert!(
        handler.is_file(),
        "{} is not built: run `just test-url-handler-e2e`, which builds it",
        handler.display()
    );
    handler
}

/// The real `xdg-open` and `xdg-mime`, resolved before the fakes are put on
/// the handler's `PATH`.
fn real(tool: &str) -> PathBuf {
    let path = std::env::var_os("PATH").expect("PATH");
    std::env::split_paths(&path)
        .map(|dir| dir.join(tool))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("{tool} (xdg-utils) is not installed"))
}

/// A private desktop: `HOME`, the XDG directories, the daemon's socket, the
/// fakes and what they record.
struct Desktop {
    dir: tempfile::TempDir,
    socket: PathBuf,
    fakes: PathBuf,
}

impl Desktop {
    fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("m9x").tempdir_in("/tmp").expect("a home");
        let fakes = dir.path().join("fakes");
        std::fs::create_dir_all(&fakes).unwrap();
        for (name, record) in [("notify-send", "notices"), ("xdg-open", "browser")] {
            let script = fakes.join(name);
            std::fs::write(
                &script,
                format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n",
                    dir.path().join(record).display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let socket = dir.path().join("c.sock");
        Self { dir, socket, fakes }
    }

    fn home(&self) -> &Path {
        self.dir.path()
    }

    fn recorded(&self, name: &str) -> String {
        std::fs::read_to_string(self.home().join(name)).unwrap_or_default()
    }

    fn user_config(&self, toml: &str) {
        // With `AH_HOME` set, the user's file is `$AH_HOME/config.toml`
        // (`config-core` paths).
        let file = self.home().join("ah/config.toml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, toml).unwrap();
    }

    /// The environment of everything the test runs: the private desktop, the
    /// daemon's socket, no desktop environment (so xdg-utils use their generic
    /// path), and the fakes first on `PATH`.
    fn command(&self, program: &Path) -> Command {
        let home = self.home();
        let mut command = Command::new(program);
        let path = std::env::join_paths(std::iter::once(self.fakes.clone()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))
        .unwrap();
        command
            .env_clear()
            .env("PATH", path)
            .env("HOME", home)
            .env("AH_HOME", home.join("ah"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_DATA_DIRS", home.join("data"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env("XDG_CURRENT_DESKTOP", "")
            .env("DESKTOP_SESSION", "")
            .env("BROWSER", "")
            .env("AH_DAEMON_CONTROL_SOCK", &self.socket)
            .env("AH_DAEMON_PID_FILE", home.join("server.pid"))
            .env("AH_DAEMON_CLIENT_NO_AUTOSPAWN", "1")
            // No desktop app, even one installed on the host; the app case
            // names its fake.
            .env("AH_DESKTOP_APP", "none")
            .env("RUST_LOG", "off");
        if let Some(display) = std::env::var_os("DISPLAY") {
            command.env("DISPLAY", display);
        }
        command
    }

    fn run(&self, program: &Path, args: &[&str]) -> Output {
        self.command(program)
            .args(args)
            .current_dir(self.home())
            .reliable_output()
            .expect("run")
    }

    /// `xdg-open <link>`, off the runtime the daemon is served on.
    async fn click(self: &Arc<Self>, link: &str) -> Output {
        let desktop = Arc::clone(self);
        let link = link.to_string();
        tokio::task::spawn_blocking(move || desktop.run(&real("xdg-open"), &[&link]))
            .await
            .unwrap()
    }

    fn default_handler(&self) -> String {
        let out = self.run(
            &real("xdg-mime"),
            &["query", "default", "x-scheme-handler/agent-harbor"],
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
}

fn text(output: &Output) -> String {
    format!(
        "status {:?}\nstdout {}\nstderr {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

async fn next(channel: &mut tokio::sync::mpsc::UnboundedReceiver<ViewerIntent>) -> ViewerIntent {
    tokio::time::timeout(Duration::from_secs(10), channel.recv())
        .await
        .expect("it arrives within 10 s")
        .expect("the channel stays open")
}

async fn nothing(channel: &mut tokio::sync::mpsc::UnboundedReceiver<ViewerIntent>) {
    if let Ok(Some(item)) = tokio::time::timeout(Duration::from_millis(500), channel.recv()).await {
        panic!("nothing was to arrive, but {item:?} did");
    }
}

const SESSION: &str = "ses-m9i-xdg";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m9i_end_to_end_from_os_with_xdg_open() {
    let desktop = Arc::new(Desktop::new());
    let handler = handler_bin();
    let daemon = start_daemon(desktop.socket.clone());

    // ── Registration ────────────────────────────────────────────────────
    // The app's registration is not replaced without --force.
    let apps = desktop.home().join("data/applications");
    std::fs::create_dir_all(&apps).unwrap();
    std::fs::write(
        apps.join("agent-harbor.desktop"),
        "[Desktop Entry]\nType=Application\nName=Agent Harbor\nExec=/usr/bin/agent-harbor-gui %U\n\
         MimeType=x-scheme-handler/agent-harbor;\n",
    )
    .unwrap();
    let app_default = desktop.run(
        &real("xdg-mime"),
        &[
            "default",
            "agent-harbor.desktop",
            "x-scheme-handler/agent-harbor",
        ],
    );
    assert!(app_default.status.success(), "{}", text(&app_default));
    let refused = desktop.run(&handler, &["register"]);
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("--force"),
        "{}",
        text(&refused)
    );
    assert_eq!(
        desktop.default_handler(),
        "agent-harbor.desktop",
        "nothing changed"
    );

    let forced = desktop.run(&handler, &["register", "--force"]);
    assert!(forced.status.success(), "{}", text(&forced));
    assert_eq!(desktop.default_handler(), "ah-url-handler.desktop");
    let status = desktop.run(&handler, &["status"]);
    assert!(
        String::from_utf8_lossy(&status.stdout).contains("handled by ah-url-handler"),
        "{}",
        text(&status)
    );

    // ── A link reaches the running viewer of its session ────────────────
    let viewer = ah_cli::dashboard_lease::register_viewer(&desktop.socket, SESSION)
        .await
        .expect("the viewer registers");
    let mut intents = viewer.take_intents().expect("its intents");
    let link = format!("agent-harbor://session/{SESSION}/popup/cost");
    let clicked = desktop.click(&link).await;
    assert!(clicked.status.success(), "{}", text(&clicked));
    assert_eq!(
        next(&mut intents).await,
        ViewerIntent::Popup {
            popup: ViewerPopup::Cost
        }
    );
    assert_eq!(desktop.recorded("notices"), "", "it opened: no notice");

    // ── The confirmation case: `ask` in the user's file ─────────────────
    desktop.user_config("[intents.from-links]\nsession-popup = \"ask\"\n");
    let clicked = desktop.click(&link).await;
    assert!(clicked.status.success(), "{}", text(&clicked));
    assert_eq!(
        next(&mut intents).await,
        ViewerIntent::AskFirst {
            popup: ViewerPopup::Cost
        },
        "the viewer asks first"
    );
    // With no viewer and no app the handler has no terminal to ask on: it
    // refuses with a notice, and nothing is delivered or opened.
    let lonely = "agent-harbor://session/ses-m9i-none/popup/cost";
    let _ = desktop.click(lonely).await;
    assert!(
        desktop.recorded("notices").contains("The link needs a confirmation"),
        "notices: {:?}",
        desktop.recorded("notices")
    );
    assert_eq!(desktop.recorded("browser"), "", "nothing opened");
    nothing(&mut intents).await;
    desktop.user_config("");

    // ── No viewer: the app, else a running WebUI, else a notice ─────────
    let notices_before = desktop.recorded("notices").lines().count();
    let _ = desktop.click(lonely).await;
    let notices = desktop.recorded("notices");
    assert_eq!(notices.lines().count(), notices_before + 1, "{notices}");
    assert!(notices.contains("`ah tui` or `ah webui`"), "{notices}");
    assert_eq!(desktop.recorded("browser"), "");

    // A running daemon serves the WebUI: the route opens in the browser.
    std::fs::write(
        desktop.home().join("server.pid"),
        format!(
            r#"{{"pid":{},"version":"test","started_at":"now","control_sock":"{}","rest":{{"host":"127.0.0.1","port":48123}}}}"#,
            std::process::id(),
            desktop.socket.display()
        ),
    )
    .unwrap();
    let _ = desktop.click(lonely).await;
    assert_eq!(
        desktop.recorded("browser").trim(),
        "http://127.0.0.1:48123/tasks/ses-m9i-none?panel=cost"
    );
    std::fs::remove_file(desktop.home().join("server.pid")).unwrap();

    // ── Unregister leaves the scheme to the app's entry ─────────────────
    let removed = desktop.run(&handler, &["unregister"]);
    assert!(removed.status.success(), "{}", text(&removed));
    assert!(!apps.join("ah-url-handler.desktop").exists());
    assert_ne!(desktop.default_handler(), "ah-url-handler.desktop");

    drop(viewer);
    daemon.abort();
}

/// With the app installed, a link no viewer takes is handed to the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m9i_a_link_no_viewer_takes_goes_to_the_installed_app() {
    let desktop = Arc::new(Desktop::new());
    let handler = handler_bin();
    let daemon = start_daemon(desktop.socket.clone());
    let forced = desktop.run(&handler, &["register"]);
    assert!(forced.status.success(), "{}", text(&forced));

    let app = desktop.home().join("agent-harbor-gui");
    std::fs::write(
        &app,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n",
            desktop.home().join("app").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o755)).unwrap();
    let link = "agent-harbor://session/ses-m9i-app/popup/context";
    let desktop2 = Arc::clone(&desktop);
    let app2 = app.clone();
    let clicked = tokio::task::spawn_blocking(move || {
        desktop2
            .command(&real("xdg-open"))
            .env("AH_DESKTOP_APP", &app2)
            .arg(link)
            .current_dir(desktop2.home())
            .reliable_output()
            .expect("xdg-open")
    })
    .await
    .unwrap();
    assert!(clicked.status.success(), "{}", text(&clicked));
    // The app is not waited for: give its script a moment.
    for _ in 0..50 {
        if !desktop.recorded("app").is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        desktop.recorded("app").trim(),
        link,
        "the app gets the link itself"
    );
    assert_eq!(desktop.recorded("notices"), "");
    daemon.abort();
}
