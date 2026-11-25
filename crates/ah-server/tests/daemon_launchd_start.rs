// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! DMI-AREQ1 decision D6: on macOS every start of the daemon goes to launchd,
//! never to a child of the process that needs it.
//!
//! Two kinds of check:
//!
//! * Behaviour, for the two production start paths of `ah_server::client`
//!   that every client goes through (`ensure_daemon_running`'s spawner, used by
//!   the `ah` CLI, the background process, the session recorder's own client
//!   and `ah_server::port`; and `spawn_daemon_for_session_tree`, with which the
//!   recorder answers a session's request): given a launchd route, each asks
//!   launchd (`bootstrap`, `kickstart`) and runs nothing itself. A fake
//!   launchd stands in for the user's launchd domain, which no test may touch;
//!   it records the commands and answers as launchd does.
//! * A source guard: the files that may start a process detached, or build a
//!   daemon argv next to a `Command::new`, are listed with the reason each is
//!   allowed. A new start path of the daemon fails here until it goes through
//!   the launchd route (or is added with its reason).
//!
//! Each test writes its own log; a failure prints its path and size.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_core::resident::DAEMON_APP;
use ah_core::resident::autostart::{
    AutostartPaths, AutostartSpec, CommandOutput, CommandRunner, CommandSpec,
};
use ah_server::client::{EnsureDaemonOptions, production_spawn, spawn_daemon_for_session_tree_via};
use ah_server::launchd_start::{LaunchdRoute, launchd_request_path, take_launchd_request};

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn create(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("test-logs")
            .join("daemon_launchd_start");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log {} ({size} bytes)", self.path.display())
    }
}

/// Records every `launchctl` command and answers as launchd does for a job
/// that is not loaded yet; it starts nothing (these tests check who asks, not
/// the daemon that would run).
#[derive(Default)]
struct RecordingLaunchd {
    commands: Mutex<Vec<String>>,
}

impl CommandRunner for RecordingLaunchd {
    fn capture(&self, command: &CommandSpec) -> anyhow::Result<CommandOutput> {
        self.commands.lock().expect("commands").push(command.rendered());
        let code = match command.args.first().map(String::as_str) {
            Some("print") => 113,
            _ => 0,
        };
        Ok(CommandOutput {
            code: Some(code),
            stdout: String::new(),
            stderr: String::new(),
        })
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    launchd: Arc<RecordingLaunchd>,
    route: LaunchdRoute,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("aq7s").tempdir_in("/tmp").expect("tempdir");
        let root = dir.path().to_path_buf();
        let launchd = Arc::new(RecordingLaunchd::default());
        let runner: Arc<dyn CommandRunner + Send + Sync> = launchd.clone();
        let registration = AutostartSpec::new(DAEMON_APP, "/bin/sh")
            .with_args(["-c", "exit 0"])
            .with_environment([("AH_HOME", root.join("ah-home").display().to_string())]);
        let route = LaunchdRoute::new(
            AutostartPaths::for_test(root.join("home"), None),
            runner,
            Some(registration),
        );
        Self {
            _dir: dir,
            root,
            launchd,
            route,
        }
    }

    fn marker(&self) -> PathBuf {
        self.root.join("spawned-directly")
    }

    /// Options whose spawn argv leaves a marker when anything runs it.
    fn opts(&self) -> EnsureDaemonOptions {
        let mut opts =
            EnsureDaemonOptions::new(self.root.join("server.pid"), self.root.join("control.sock"));
        opts.spawn_args = vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("echo x > '{}'", self.marker().display()).into(),
        ];
        opts
    }

    fn commands(&self) -> Vec<String> {
        self.launchd.commands.lock().expect("commands").clone()
    }

    fn asked_launchd(&self) -> bool {
        let commands = self.commands();
        let at = |verb: &str| commands.iter().position(|c| c.starts_with(verb));
        matches!(
            (at("launchctl bootstrap gui/"), at("launchctl kickstart gui/")),
            (Some(b), Some(k)) if b < k
        )
    }

    /// Whether the spawn argv ran (it writes its marker within a moment).
    fn spawned_directly(&self) -> bool {
        for _ in 0..40 {
            if self.marker().exists() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        false
    }
}

/// `ensure_daemon_running`'s production spawner, given a launchd route, asks
/// launchd and forks nothing; the request names a cold start.
#[test]
fn the_production_spawner_asks_launchd_and_forks_nothing() {
    let mut log = TestLog::create("the_production_spawner_asks_launchd_and_forks_nothing");
    let f = Fixture::new();
    let waiter = production_spawn(&f.opts(), Some(&f.route)).expect("launchd start");
    log.record(format!("commands: {:?}", f.commands()));
    assert!(
        waiter.is_none(),
        "readiness is polled, not signalled by a fork"
    );
    assert!(f.asked_launchd(), "{:?}; {}", f.commands(), log.hint());
    assert!(
        !f.spawned_directly(),
        "the spawner forked the daemon; {}",
        log.hint()
    );
    let request = take_launchd_request(&f.root.join("server.pid")).expect("the request");
    assert_eq!(request.predecessor_pid, None, "a cold start");
}

/// The recorder's answer to a session's request (`spawn_daemon_for_session_tree`)
/// asks launchd too; the session process never runs `launchctl`.
#[test]
fn the_session_recorder_start_asks_launchd_and_forks_nothing() {
    let mut log = TestLog::create("the_session_recorder_start_asks_launchd_and_forks_nothing");
    let f = Fixture::new();
    spawn_daemon_for_session_tree_via(&f.opts(), Some(&f.route)).expect("launchd start");
    log.record(format!("commands: {:?}", f.commands()));
    assert!(f.asked_launchd(), "{:?}; {}", f.commands(), log.hint());
    assert!(
        !f.spawned_directly(),
        "the recorder forked the daemon; {}",
        log.hint()
    );
    assert!(launchd_request_path(&f.root.join("server.pid")).exists());
}

/// Without a route (Linux, Windows, the test harness) both paths fork as
/// before: the route, not something else, is what keeps them from it.
#[test]
fn without_a_route_both_paths_spawn_as_before() {
    let mut log = TestLog::create("without_a_route_both_paths_spawn_as_before");
    let f = Fixture::new();
    let _ = production_spawn(&f.opts(), None).expect("detached spawn");
    assert!(f.spawned_directly(), "{}", log.hint());
    std::fs::remove_file(f.marker()).expect("reset the marker");
    spawn_daemon_for_session_tree_via(&f.opts(), None).expect("detached spawn");
    assert!(f.spawned_directly(), "{}", log.hint());
    log.record("both spawned");
    assert!(f.commands().is_empty(), "no launchd without a route");
}

/// The files allowed to start a process detached (`spawn_detached*`), and why.
const DETACHED_SPAWN_SITES: &[(&str, &str)] = &[
    ("crates/ah-server/src/spawn.rs", "the definitions"),
    (
        "crates/ah-server/src/client.rs",
        "production_spawn and spawn_daemon_for_session_tree: launchd first on macOS",
    ),
    (
        "crates/ah-cli/src/detach.rs",
        "detached `ah` runs, not the daemon",
    ),
    (
        "crates/ah-tui/src/record/upgrade_stop.rs",
        "a session runner's successor, not the daemon",
    ),
];

/// The files allowed to start a daemon argv with `Command::new`, and why.
const DIRECT_DAEMON_SPAWN_SITES: &[(&str, &str)] = &[
    (
        "crates/ah-cli/src/daemon/footprint.rs",
        "`ah daemon footprint`: a measurement daemon on temporary paths, not the user's daemon",
    ),
    (
        "crates/ah-core/src/server_lifecycle.rs",
        "the port-based start of `ah task --execution server`; refused on macOS \
         (`launchd_route_applies_here`), where the CLI uses the launchd-started daemon",
    ),
];

/// Files allowed to start a daemon argv with `Command::new` only because
/// macOS never compiles them: `(file, the module file declaring it, module
/// name, why)`. The guard checks that the declaration carries
/// `#[cfg(not(target_os = "macos"))]`.
const NON_MACOS_DAEMON_SPAWN_SITES: &[(&str, &str, &str, &str)] = &[(
    "crates/ah-cli/src/daemon/upgrade_overlap.rs",
    "crates/ah-cli/src/daemon/mod.rs",
    "upgrade_overlap",
    "the activation coordinator's overlapping successor (`ah server \
     activate-installed-version` on Linux and other platforms); on macOS activation \
     hands over in place: the launchd-started daemon execs the new build under its own \
     pid (operator decision 2026-11-20, `ah_server::exec_handover`)",
)];

/// Whether the module `name` is declared in `parent` with
/// `#[cfg(not(target_os = "macos"))]` among the attributes right above it.
fn declared_off_macos(parent: &str, name: &str) -> bool {
    let lines: Vec<&str> = parent.lines().collect();
    let declaration = lines.iter().position(|line| {
        let line = line.trim();
        line.ends_with(&format!("mod {name};"))
            && (line.starts_with("mod ") || line.starts_with("pub"))
    });
    let Some(mut index) = declaration else {
        return false;
    };
    while index > 0 {
        index -= 1;
        let line = lines[index].trim();
        if line.starts_with("//") {
            continue;
        }
        if !line.starts_with("#[") {
            return false;
        }
        if line.replace(' ', "") == "#[cfg(not(target_os=\"macos\"))]" {
            return true;
        }
    }
    false
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Every non-test source that starts a process detached, or builds the
/// daemon's argv (`--daemon-child`) within 40 lines of a `Command::new`, is
/// one of the listed sites. Anything else is a new start path of the daemon
/// that bypasses the launchd route.
#[test]
fn every_daemon_start_path_is_a_listed_site() {
    let mut log = TestLog::create("every_daemon_start_path_is_a_listed_site");
    let root = workspace_root();
    let mut sources = Vec::new();
    for krate in std::fs::read_dir(root.join("crates")).expect("crates").flatten() {
        rust_sources(&krate.path().join("src"), &mut sources);
    }
    assert!(
        sources.len() > 100,
        "the scan found the sources ({})",
        sources.len()
    );
    let detached = |text: &str| {
        [
            "spawn_detached(",
            "spawn_detached_exact_env(",
            "spawn_detached_with_output(",
        ]
        .iter()
        .any(|call| text.contains(call))
    };
    let mut unexpected = Vec::new();
    for source in &sources {
        let relative = source
            .strip_prefix(&root)
            .expect("under root")
            .to_string_lossy()
            .replace('\\', "/");
        let Ok(text) = std::fs::read_to_string(source) else {
            continue;
        };
        if detached(&text) && !DETACHED_SPAWN_SITES.iter().any(|(site, _)| *site == relative) {
            unexpected.push(format!(
                "{relative}: spawn_detached outside the listed sites"
            ));
        }
        let lines: Vec<&str> = text.lines().collect();
        let direct = lines.iter().enumerate().any(|(index, line)| {
            line.contains("Command::new(") && {
                let from = index.saturating_sub(40);
                let to = (index + 40).min(lines.len());
                lines[from..to].iter().any(|l| l.contains("\"--daemon-child\""))
            }
        });
        let off_macos = NON_MACOS_DAEMON_SPAWN_SITES
            .iter()
            .find(|(site, _, _, _)| *site == relative)
            .map(|(_, parent, name, _)| {
                std::fs::read_to_string(root.join(parent))
                    .is_ok_and(|parent| declared_off_macos(&parent, name))
            });
        if off_macos == Some(false) {
            unexpected.push(format!(
                "{relative}: listed as compiled off macOS only, but its module declaration \
                 lacks #[cfg(not(target_os = \"macos\"))] (on macOS the activation \
                 coordinator must not fork the daemon)"
            ));
        }
        if direct
            && off_macos.is_none()
            && !DIRECT_DAEMON_SPAWN_SITES.iter().any(|(site, _)| *site == relative)
        {
            unexpected.push(format!("{relative}: a daemon argv next to Command::new"));
        }
    }
    log.record(format!(
        "scanned {} sources; unexpected: {unexpected:?}",
        sources.len()
    ));
    assert!(unexpected.is_empty(), "{unexpected:#?}; {}", log.hint());
    for (site, _) in DETACHED_SPAWN_SITES.iter().chain(DIRECT_DAEMON_SPAWN_SITES) {
        assert!(root.join(site).exists(), "a listed site is gone: {site}");
    }
    for (site, parent, _, _) in NON_MACOS_DAEMON_SPAWN_SITES {
        assert!(root.join(site).exists(), "a listed site is gone: {site}");
        assert!(
            root.join(parent).exists(),
            "a listed parent is gone: {parent}"
        );
    }
    // The activation coordinator itself is not a listed site: on macOS it
    // starts no daemon (`ah_server::exec_handover::hand_over_in_place`).
    assert!(
        !DIRECT_DAEMON_SPAWN_SITES
            .iter()
            .any(|(site, _)| site.ends_with("daemon/activate.rs")
                || site.ends_with("daemon/upgrade.rs")),
        "the activation coordinator may not fork the daemon on macOS"
    );
}

/// Inside an agent's sandbox launchd cannot be asked (the Seatbelt profile
/// denies Mach lookups and writes to the user's `Library`): the start is
/// refused before any `launchctl` runs, with the operator's action named, and
/// nothing is started any other way.
#[test]
fn inside_a_sandbox_launchd_is_not_asked_and_the_operator_action_is_named() {
    let mut log =
        TestLog::create("inside_a_sandbox_launchd_is_not_asked_and_the_operator_action_is_named");
    let mut f = Fixture::new();
    f.route = f.route.with_sandbox_check(|| true);
    let error = match production_spawn(&f.opts(), Some(&f.route)) {
        Ok(_) => panic!("a sandboxed process asked launchd; {}", log.hint()),
        Err(error) => format!("{error:#}"),
    };
    log.record(format!("error: {error}"));
    assert!(error.contains("inside a sandbox"), "{error}");
    assert!(
        error.contains("in a terminal outside the agent session"),
        "{error}"
    );
    assert!(error.contains("ah server autostart enable"), "{error}");
    assert!(f.commands().is_empty(), "launchctl ran: {:?}", f.commands());
    assert!(!f.spawned_directly(), "fell back to a fork; {}", log.hint());
    assert!(!launchd_request_path(&f.root.join("server.pid")).exists());
}
