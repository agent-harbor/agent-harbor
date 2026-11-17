// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! Live-Upgrades LU-M4: viewers upgrade in place behind an "upgrading"
//! placeholder (`specs/Live-Upgrades.md` § Viewer Upgrades,
//! `specs/Live-Upgrades-M4-Design.md`).
//!
//! The upgrade is driven the way a host drives it: an activation store whose
//! `current.json` names the current build (`AH_ACTIVATION_STORE`), moved by the
//! test as `ah server activate-installed-version` moves it. Each "build" is a
//! runtime root with a `bin/ah` launcher that mirrors the Nix wrapper
//! (`nix/lib/agent-harbor-wrapper.nix`): it exports `AH_RUNTIME_ROOT` (keeping
//! an inherited value) and execs the `ah` under test. That is the one seam: the
//! builds differ only in their root, which is what the viewer compares, so the
//! test needs no second compiled `ah`. A launcher can also stand in for a
//! broken build by failing, or hanging, when it is run as
//! `session attach --check-viewer` — the pre-flight the old viewer runs before
//! it `execve`s anything.
//!
//! * `viewer_upgrade_in_place_tmux` — the launch's viewer in a tmux pane moves
//!   to the new build in the same process: pane id, pid, geometry and layout
//!   are unchanged, the placeholder holds the pane meanwhile, the first frame
//!   after it is the agent's screen, and keys reach the agent afterwards.
//! * `viewer_upgrade_in_place_native` — the same in a pane of Agent Harbor's
//!   native multiplexer (`ah-mux-ah`), driven in-process.
//! * `viewer_upgrade_falls_back_to_previous_build` and
//!   `viewer_upgrade_falls_back_when_the_check_hangs` — a new build whose check
//!   fails, or takes longer than 10 s, is not `execve`d: the viewer stays on its
//!   build, says so on its status row, and does not retry the same build.
//! * `rollback_launch_has_no_shim_environment` — a viewer moved to an older
//!   build (a rollback of the current pointer) runs it, and its check, without
//!   the session's command-trace environment (§ Running an older build).
//! * `crashed_viewer_is_respawned_in_place_tmux` and
//!   `crashed_viewer_is_respawned_in_place_native` — a viewer whose process is
//!   killed is started again in the same pane (tmux `respawn-pane -k` from the
//!   pane's `pane-died` hook; the native multiplexer's exit policy), and one
//!   that detaches is not.
//!
//! Tmux runs on a private server with `TMUX` unset, every `ah` gets an isolated
//! `AH_HOME`, and the stand-in agent is pinned through `AH_CLAUDE_BINARY`
//! (`common/foreground_launch.rs`). Each test writes its own log under
//! `target/test-logs/ah-cli/live-upgrades-m4/` and names it in every failure.

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_tmux.rs"]
mod private_tmux;
use private_tmux::{PrivateTmux, shell_quote, tmux_available};

#[path = "common/foreground_launch.rs"]
mod foreground_launch;
use foreground_launch::{
    Cleanup, Fixture, MARKER, ah_bin, process_alive, read_trimmed, spawn_pane, start_launch_script,
    tmux_out, wait_for, write_script,
};

const SUITE: &str = "live-upgrades-m4";

/// The placeholder's line, up to the version (`specs/Live-Upgrades.md`
/// § Restart in place, step 1).
const PLACEHOLDER: &str = "Upgrading the viewer to";

/// The viewer's own status caption, which every attach viewer draws.
const STATUS_CAPTION: &str = "Ctrl+6 to execute AH commands";

/// The stand-in agent: it echoes each line it reads, so keys typed into a
/// viewer are seen to reach it.
const ECHO_AGENT: &str = "while read line; do echo \"GOT:$line\"; done";

/// The runtime roots the test installs and the activation store whose current
/// pointer names one of them.
struct Builds {
    _root: TempDir,
    base: PathBuf,
    store: PathBuf,
}

impl Builds {
    fn new() -> Self {
        let root = TempDir::new().expect("builds root");
        let base = root.path().canonicalize().expect("canonical builds root");
        let store = base.join("activation-store");
        std::fs::create_dir_all(&store).expect("create the activation store");
        Self {
            _root: root,
            base,
            store,
        }
    }

    /// Install the build `name`: a runtime root whose `bin/ah` mirrors the Nix
    /// wrapper and execs the `ah` under test. `on_check` is shell run when the
    /// launcher is invoked as `--check-viewer`, before it execs: empty for a
    /// healthy build, `exit 3` for one that fails its check. Every check
    /// records its environment in `check-env.<pid>` and a line in `checks`.
    fn install(&self, name: &str, on_check: &str) -> PathBuf {
        let root = self.base.join(name);
        std::fs::create_dir_all(root.join("bin")).expect("create the build's bin");
        let root_text = root.display().to_string();
        write_script(
            &root.join("bin").join("ah"),
            &format!(
                "root={root}\n\
                 export AH_RUNTIME_ROOT=\"${{AH_RUNTIME_ROOT:-$root}}\"\n\
                 for arg in \"$@\"; do\n\
                 \x20 if [ \"$arg\" = --check-viewer ]; then\n\
                 \x20   env > \"$root/check-env.$$\"\n\
                 \x20   echo check >> \"$root/checks\"\n\
                 \x20   {on_check}\n\
                 \x20 fi\n\
                 done\n\
                 exec {ah} \"$@\"\n",
                root = shell_quote(&root_text),
                ah = shell_quote(&ah_bin().display().to_string()),
            ),
        );
        root
    }

    /// Make `root` the current build, as an activation does: `current.json`
    /// replaced in one rename. The pointer names a daemon PID file no daemon
    /// uses, so it governs none of the daemons the launch starts (they keep
    /// the identity policy of an isolated `AH_HOME`).
    fn make_current(&self, root: &Path) {
        let mut metadata = BTreeMap::new();
        metadata.insert(
            "version_id".to_string(),
            root.file_name().expect("root name").to_string_lossy().into_owned(),
        );
        metadata.insert(
            "daemon_pid_file".to_string(),
            self.base.join("no-daemon.pid").display().to_string(),
        );
        let current =
            ah_activation_store::CurrentRuntime::immutable_package_root("test", root, metadata);
        let staged = self.store.join("current.json.new");
        std::fs::write(
            &staged,
            serde_json::to_vec_pretty(&current).expect("serialize current.json"),
        )
        .expect("write current.json");
        std::fs::rename(&staged, self.store.join("current.json")).expect("move current.json");
    }

    /// The shell lines that put a script under this store.
    fn env(&self) -> String {
        format!(
            "export AH_ACTIVATION_STORE={}\n",
            shell_quote(&self.store.display().to_string())
        )
    }
}

/// How many times the build at `root` was run as `--check-viewer`.
fn checks(root: &Path) -> usize {
    std::fs::read_to_string(root.join("checks"))
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

/// The environment of the live process `pid`.
fn environ(pid: u32) -> BTreeMap<String, String> {
    let raw = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
    raw.split(|byte| *byte == 0)
        .filter_map(|entry| {
            let entry = String::from_utf8_lossy(entry);
            let (name, value) = entry.split_once('=')?;
            Some((name.to_string(), value.to_string()))
        })
        .collect()
}

/// The command line of the live process `pid`, its arguments joined by spaces.
fn cmdline(pid: u32) -> String {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    raw.split(|byte| *byte == 0)
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The runtime root the process `pid` runs from, as the launcher exported it.
fn runtime_root(pid: u32) -> Option<String> {
    environ(pid).get("AH_RUNTIME_ROOT").cloned()
}

/// The restart state files of the viewer `pid` still on disk, in any session's
/// run directory (`viewer-restart-<pid>.json`, § Restart in place step 2).
fn restart_state_files(pid: u32) -> Vec<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("ah-sess");
    let name = format!("viewer-restart-{pid}.json");
    std::fs::read_dir(base)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path().join(&name))
                .filter(|path| path.exists())
                .collect()
        })
        .unwrap_or_default()
}

/// What tmux says about a pane: its id, its process, its size and its window's
/// layout. None of it may change across an in-place upgrade (LU-AREQ2).
fn pane_facts(tmux: &PrivateTmux, pane: &str) -> String {
    tmux_out(
        tmux,
        &[
            "display-message",
            "-p",
            "-t",
            pane,
            "#{pane_id} #{pane_pid} #{pane_width}x#{pane_height} #{window_layout}",
        ],
    )
}

fn pane_pid(tmux: &PrivateTmux, pane: &str) -> u32 {
    tmux_out(tmux, &["display-message", "-p", "-t", pane, "#{pane_pid}"])
        .parse()
        .expect("pane pid is a number")
}

fn capture(tmux: &PrivateTmux, pane: &str) -> String {
    tmux_out(tmux, &["capture-pane", "-p", "-t", pane])
}

/// Start the launch through `old`'s launcher under `builds`, and wait until its
/// viewer shows the agent and has tagged its pane. Returns the pane, the
/// session id and the agent's pid.
fn launch_under(
    keep: &PrivateTmux,
    fixture: &Fixture,
    builds: &Builds,
    old: &Path,
    log: &mut FailureLog,
) -> (String, String, u32) {
    let script = fixture.launch_script_with(&old.join("bin").join("ah"), &builds.env());
    let (launch, session_id, agent_pid) = start_launch_script(keep, fixture, &script, log);
    let shown = wait_for(Duration::from_secs(30), || {
        capture(keep, &launch).contains(MARKER)
    });
    if !shown {
        log.note(&format!("launch screen:\n{}", capture(keep, &launch)));
    }
    assert!(
        shown,
        "the launch's viewer never showed the agent (see {})",
        log.path().display()
    );
    (launch, session_id, agent_pid)
}

/// A healthy upgrade: the placeholder, then the new build in the same process
/// with the agent's screen, and input reaching the agent.
#[test]
fn viewer_upgrade_in_place_tmux() {
    let mut log = FailureLog::new(SUITE, "viewer-upgrade-in-place-tmux");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new(ECHO_AGENT);
    let _cleanup = Cleanup { fixture: &fixture };
    let builds = Builds::new();
    let old = builds.install("lu-m4-old", "");
    // The new build's check takes two seconds, so the placeholder that holds
    // the pane meanwhile can be seen.
    let new = builds.install("lu-m4-new", "sleep 2");
    builds.make_current(&old);
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m4-tmux", "sleep 3600\n", 120, 40);

    let (launch, _session_id, agent_pid) = launch_under(&keep, &fixture, &builds, &old, &mut log);
    let before = pane_facts(&keep, &launch);
    let viewer = pane_pid(&keep, &launch);
    log.note(&format!(
        "before: {before}; viewer {viewer} {}",
        cmdline(viewer)
    ));
    assert_eq!(
        runtime_root(viewer).as_deref(),
        Some(old.display().to_string().as_str()),
        "the viewer must start on the old build (see {})",
        log.path().display()
    );

    builds.make_current(&new);
    let placeholder = wait_for(Duration::from_secs(15), || {
        let screen = capture(&keep, &launch);
        screen.contains(&format!("{PLACEHOLDER} lu-m4-new")) && screen.contains(MARKER)
    });
    log.note(&format!("placeholder screen:\n{}", capture(&keep, &launch)));
    assert!(
        placeholder,
        "the pane must show the placeholder over the dimmed agent screen during the upgrade (see {})",
        log.path().display()
    );

    let upgraded = wait_for(Duration::from_secs(30), || {
        runtime_root(viewer).as_deref() == Some(new.display().to_string().as_str())
            && cmdline(viewer).contains("--resume-viewer")
    });
    log.note(&format!("after: viewer {viewer} {}", cmdline(viewer)));
    assert!(
        upgraded,
        "the viewer process must be running the new build, resumed (see {})",
        log.path().display()
    );
    let repainted = wait_for(Duration::from_secs(20), || {
        let screen = capture(&keep, &launch);
        screen.contains(MARKER) && !screen.contains(PLACEHOLDER) && screen.contains(STATUS_CAPTION)
    });
    log.note(&format!(
        "screen after the upgrade:\n{}",
        capture(&keep, &launch)
    ));
    assert!(
        repainted,
        "the new viewer must replace the placeholder with the agent's screen (see {})",
        log.path().display()
    );

    assert_eq!(
        pane_facts(&keep, &launch),
        before,
        "the pane, its process, its size and the layout must not change (see {})",
        log.path().display()
    );
    assert!(
        process_alive(agent_pid),
        "the agent must keep running (see {})",
        log.path().display()
    );
    assert_eq!(
        read_trimmed(&fixture.pid_file).as_deref(),
        Some(agent_pid.to_string().as_str()),
        "the agent must not have been restarted (see {})",
        log.path().display()
    );
    assert_eq!(checks(&new), 1, "one check of the new build");
    assert!(
        restart_state_files(viewer).is_empty(),
        "the resumed viewer removes its restart state file (see {})",
        log.path().display()
    );

    tmux_out(
        &keep,
        &["send-keys", "-t", &launch, "after-upgrade", "Enter"],
    );
    let echoed = wait_for(Duration::from_secs(20), || {
        capture(&keep, &launch).contains("GOT:after-upgrade")
    });
    log.note(&format!(
        "screen after typing:\n{}",
        capture(&keep, &launch)
    ));
    assert!(
        echoed,
        "keys typed into the upgraded viewer must reach the agent (see {})",
        log.path().display()
    );
}

/// The text of a native pane's screen.
fn native_screen(mux: &ah_mux::AhMultiplexer) -> String {
    mux.active_tab()
        .and_then(|tab| tab.focused_pane())
        .map(|pane| pane.terminal_state().parser().screen().contents())
        .unwrap_or_default()
}

fn native_pid(mux: &ah_mux::AhMultiplexer) -> Option<u32> {
    mux.active_tab()
        .and_then(|tab| tab.focused_pane())
        .and_then(|pane| pane.process_id())
}

/// Pump the native multiplexer's panes until `done` holds or `timeout` passes.
fn native_wait(
    mux: &mut ah_mux::AhMultiplexer,
    timeout: Duration,
    mut done: impl FnMut(&ah_mux::AhMultiplexer) -> bool,
) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        mux.process_output();
        if done(mux) {
            return true;
        }
        if std::time::Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The upgrade in a pane of the native multiplexer: the pane keeps its process
/// and size, and shows the placeholder, then the agent's screen.
#[test]
fn viewer_upgrade_in_place_native() {
    let mut log = FailureLog::new(SUITE, "viewer-upgrade-in-place-native");
    let fixture = Fixture::new(ECHO_AGENT);
    let _cleanup = Cleanup { fixture: &fixture };
    let builds = Builds::new();
    let old = builds.install("lu-m4-old", "");
    let new = builds.install("lu-m4-new", "sleep 2");
    builds.make_current(&old);

    // No tmux here: the viewer must not find (and tag) a tmux pane of whatever
    // server the test runs under.
    let script = fixture.launch_script_with(
        &old.join("bin").join("ah"),
        &format!("unset TMUX TMUX_PANE\n{}", builds.env()),
    );
    let mut mux = ah_mux::AhMultiplexer::new().expect("native multiplexer");
    mux.resize(120, 40);
    mux.create_tab(Some("m4")).expect("a tab");
    mux.spawn_in_focused(
        Some(&format!(
            "exec sh {}",
            shell_quote(&script.display().to_string())
        )),
        None,
        None,
    )
    .expect("spawn the launch in the pane");
    let size_before = mux
        .active_tab()
        .and_then(|tab| tab.focused_pane())
        .map(|pane| pane.dimensions())
        .expect("the pane");

    let shown = native_wait(&mut mux, Duration::from_secs(60), |mux| {
        native_screen(mux).contains(MARKER)
    });
    log.note(&format!("launch screen:\n{}", native_screen(&mux)));
    assert!(
        shown,
        "the launch's viewer never showed the agent (see {})",
        log.path().display()
    );
    let viewer = native_pid(&mux).expect("the pane runs a process");
    let agent_pid: u32 = read_trimmed(&fixture.pid_file)
        .and_then(|pid| pid.parse().ok())
        .expect("agent pid");
    assert_eq!(
        runtime_root(viewer).as_deref(),
        Some(old.display().to_string().as_str()),
        "the viewer must start on the old build (see {})",
        log.path().display()
    );

    builds.make_current(&new);
    let placeholder = native_wait(&mut mux, Duration::from_secs(15), |mux| {
        native_screen(mux).contains(&format!("{PLACEHOLDER} lu-m4-new"))
    });
    log.note(&format!("placeholder screen:\n{}", native_screen(&mux)));
    assert!(
        placeholder,
        "the pane must show the placeholder during the upgrade (see {})",
        log.path().display()
    );
    let upgraded = native_wait(&mut mux, Duration::from_secs(30), |_| {
        runtime_root(viewer).as_deref() == Some(new.display().to_string().as_str())
            && cmdline(viewer).contains("--resume-viewer")
    });
    assert!(
        upgraded,
        "the pane's process must be running the new build, resumed (see {})",
        log.path().display()
    );
    let repainted = native_wait(&mut mux, Duration::from_secs(20), |mux| {
        let screen = native_screen(mux);
        screen.contains(MARKER) && !screen.contains(PLACEHOLDER)
    });
    log.note(&format!(
        "screen after the upgrade:\n{}",
        native_screen(&mux)
    ));
    assert!(
        repainted,
        "the new viewer must replace the placeholder with the agent's screen (see {})",
        log.path().display()
    );
    assert_eq!(
        native_pid(&mux),
        Some(viewer),
        "the pane must keep its process (see {})",
        log.path().display()
    );
    assert_eq!(
        mux.active_tab()
            .and_then(|tab| tab.focused_pane())
            .map(|pane| pane.dimensions()),
        Some(size_before),
        "the pane must keep its size"
    );
    assert!(process_alive(agent_pid), "the agent must keep running");

    mux.write_to_focused(b"after-upgrade\r").expect("type into the pane");
    let echoed = native_wait(&mut mux, Duration::from_secs(20), |mux| {
        native_screen(mux).contains("GOT:after-upgrade")
    });
    log.note(&format!("screen after typing:\n{}", native_screen(&mux)));
    assert!(
        echoed,
        "keys typed into the upgraded viewer must reach the agent (see {})",
        log.path().display()
    );
}

/// A new build whose check fails is never `execve`d: the viewer stays on its
/// build, reports the failure on its status row, keeps working, and does not
/// try the same build again.
#[test]
fn viewer_upgrade_falls_back_to_previous_build() {
    falls_back(
        "viewer-upgrade-falls-back",
        "exit 3",
        Duration::from_secs(20),
    );
}

/// A new build whose check does not answer within 10 s is treated as one that
/// failed it (§ Failure).
#[test]
fn viewer_upgrade_falls_back_when_the_check_hangs() {
    falls_back(
        "viewer-upgrade-check-hangs",
        "exec sleep 60",
        Duration::from_secs(40),
    );
}

fn falls_back(name: &str, on_check: &str, within: Duration) {
    let mut log = FailureLog::new(SUITE, name);
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new(ECHO_AGENT);
    let _cleanup = Cleanup { fixture: &fixture };
    let builds = Builds::new();
    let old = builds.install("lu-m4-old", "");
    let broken = builds.install("lu-m4-broken", on_check);
    builds.make_current(&old);
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m4-fallback", "sleep 3600\n", 120, 40);

    let (launch, session_id, agent_pid) = launch_under(&keep, &fixture, &builds, &old, &mut log);
    let viewer = pane_pid(&keep, &launch);
    let before = pane_facts(&keep, &launch);

    builds.make_current(&broken);
    let reported = wait_for(within, || {
        capture(&keep, &launch).contains("upgrade to lu-m4-broken failed")
    });
    log.note(&format!(
        "screen after the failed check:\n{}",
        capture(&keep, &launch)
    ));
    if !reported {
        let ah_env: Vec<String> = environ(viewer)
            .into_iter()
            .filter(|(name, _)| name.starts_with("AH_"))
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        let sockets = |flags: &str| {
            std::process::Command::new("ss")
                .args([flags, "-p"])
                .reliable_output()
                .map(|out| {
                    String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .filter(|line| line.contains(&format!("pid={viewer},")))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default()
        };
        let run_dirs: Vec<String> = std::fs::read_dir(
            std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join("ah-sess")
                .join(&session_id[..8]),
        )
        .map(|entries| entries.flatten().map(|e| e.path().display().to_string()).collect())
        .unwrap_or_default();
        log.note(&format!(
            "viewer {viewer}: {}\nAH_* environment: {ah_env:#?}\nunix: {}\ntcp: {}\nrun dir: {run_dirs:?}",
            cmdline(viewer),
            sockets("-xn"),
            sockets("-tn"),
        ));
    }
    assert!(
        reported,
        "the status row must report the failed upgrade (see {})",
        log.path().display()
    );
    let screen = capture(&keep, &launch);
    assert!(
        screen.contains(MARKER) && !screen.contains(PLACEHOLDER),
        "the agent's screen must be back in place of the placeholder (see {})",
        log.path().display()
    );
    assert_eq!(
        runtime_root(viewer).as_deref(),
        Some(old.display().to_string().as_str()),
        "the viewer must stay on its build (see {})",
        log.path().display()
    );
    assert!(
        !cmdline(viewer).contains("--resume-viewer"),
        "the viewer must not have execed (see {})",
        log.path().display()
    );
    assert_eq!(pane_facts(&keep, &launch), before, "the pane is unchanged");
    assert!(
        restart_state_files(viewer).is_empty(),
        "a viewer that stays removes its restart state file (see {})",
        log.path().display()
    );

    // The same build is not tried again while it stays current.
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(
        checks(&broken),
        1,
        "the broken build must be checked once, not retried (see {})",
        log.path().display()
    );

    tmux_out(&keep, &["send-keys", "-t", &launch, "still-here", "Enter"]);
    let echoed = wait_for(Duration::from_secs(20), || {
        capture(&keep, &launch).contains("GOT:still-here")
    });
    assert!(
        echoed,
        "the viewer that stayed must still take input (see {})",
        log.path().display()
    );
    assert!(process_alive(agent_pid), "the agent must keep running");
}

/// A viewer that runs inside a session's command-trace environment, moved to an
/// older build by a rollback of the current pointer, runs that build (and its
/// check) with none of the session's variables (§ Running an older build).
#[test]
fn rollback_launch_has_no_shim_environment() {
    let mut log = FailureLog::new(SUITE, "rollback-launch-has-no-shim-environment");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new(ECHO_AGENT);
    let _cleanup = Cleanup { fixture: &fixture };
    let builds = Builds::new();
    let newer = builds.install("lu-m4-newer", "");
    let older = builds.install("lu-m4-older", "");
    builds.make_current(&newer);
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m4-rollback", "sleep 3600\n", 120, 40);

    let (_launch, session_id, agent_pid) = launch_under(&keep, &fixture, &builds, &newer, &mut log);
    // The shim stands in as a library that does not exist: the loader warns and
    // ignores it. A real library preloaded into every process of the chain (the
    // `/bin/sh` wrappers included, which run another C library) would crash
    // them, and what the test checks is whether the variable is passed on.
    //
    // A viewer opened from inside a session: the session's shim is preloaded and
    // its markers and sockets are set, as they are for every process an agent
    // runs. (Not the daemon-spawn route: an `ah` that finds that route
    // advertised but unreachable fails on purpose, OD-6.)
    let shim = format!(
        "{store}export LD_PRELOAD=/nonexistent/libah-cmdtrace-shim.so\n\
         export AH_CMDTRACE_SOCKET=/nonexistent/cmdtrace.sock\n\
         export AH_CMDTRACE_LOG=/nonexistent/cmdtrace.log\n\
         export STACKABLE_HOOKS_FORK_PROBE_DIR=/nonexistent/probe\n\
         export AH_SESSION_ID=outer-session\n\
         export AH_BRANCH_ID=outer-branch\n\
         export AH_RECORDER_IPC_SOCKET=/nonexistent/recorder.sock\n",
        store = builds.env(),
    );
    let attach = spawn_pane(
        &keep,
        &fixture.attach_script_with(&newer.join("bin").join("ah"), &session_id, &shim),
    );
    // Keep the window if the viewer exits, so its last words can be read.
    tmux_out(
        &keep,
        &["set-option", "-w", "-t", &attach, "remain-on-exit", "on"],
    );
    let shown = wait_for(Duration::from_secs(30), || {
        capture(&keep, &attach).contains(MARKER)
    });
    if !shown {
        log.note(&format!(
            "in-session viewer output:\n{}",
            tmux_out(
                &keep,
                &["capture-pane", "-p", "-J", "-S", "-", "-t", &attach]
            )
        ));
    }
    assert!(
        shown,
        "the in-session viewer never showed the agent (see {})",
        log.path().display()
    );
    let viewer = pane_pid(&keep, &attach);
    let shimmed: Vec<String> = environ(viewer)
        .into_keys()
        .filter(|name| {
            ah_core::session_shim_environment::is_session_shim_variable(std::ffi::OsStr::new(name))
        })
        .collect();
    log.note(&format!(
        "viewer {viewer} starts with session variables {shimmed:?}"
    ));
    assert!(
        shimmed.iter().any(|name| name == "LD_PRELOAD")
            && shimmed.iter().any(|name| name == "AH_SESSION_ID"),
        "the viewer must start inside the session's environment (see {})",
        log.path().display()
    );

    builds.make_current(&older);
    let rolled_back = wait_for(Duration::from_secs(40), || {
        runtime_root(viewer).as_deref() == Some(older.display().to_string().as_str())
    });
    assert!(
        rolled_back,
        "the viewer must move to the older build (see {})",
        log.path().display()
    );
    let leaked: Vec<String> = environ(viewer)
        .into_keys()
        .filter(|name| {
            ah_core::session_shim_environment::is_session_shim_variable(std::ffi::OsStr::new(name))
        })
        .collect();
    log.note(&format!("older viewer keeps {leaked:?}"));
    assert!(
        leaked.is_empty(),
        "the older build runs with the session's variables {leaked:?} (see {})",
        log.path().display()
    );
    let check_envs: Vec<PathBuf> = std::fs::read_dir(&older)
        .expect("older build root")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("check-env."))
        })
        .collect();
    assert!(
        !check_envs.is_empty(),
        "the older build must have been checked first (see {})",
        log.path().display()
    );
    for path in check_envs {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let leaked: Vec<&str> = text
            .lines()
            .filter(|line| {
                line.split_once('=').is_some_and(|(name, _)| {
                    ah_core::session_shim_environment::is_session_shim_variable(
                        std::ffi::OsStr::new(name),
                    )
                })
            })
            .collect();
        assert!(
            leaked.is_empty(),
            "the older build's check {} ran with the session's variables {leaked:?} (see {})",
            path.display(),
            log.path().display()
        );
    }
    let repainted = wait_for(Duration::from_secs(20), || {
        let screen = capture(&keep, &attach);
        screen.contains(MARKER) && !screen.contains(PLACEHOLDER)
    });
    assert!(
        repainted,
        "the rolled-back viewer must show the agent's screen (see {})",
        log.path().display()
    );
    assert!(process_alive(agent_pid), "the agent must keep running");
}

/// The pane's `pane-died` hook, as tmux lists it.
fn pane_died_hook(tmux: &PrivateTmux, pane: &str) -> String {
    tmux.command()
        .args(["show-hooks", "-p", "-t", pane, "pane-died"])
        .reliable_output()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .unwrap_or_default()
}

/// A crashed viewer (its process killed) is started again in the same tmux
/// pane: the pane id, size and layout are unchanged, the new viewer shows the
/// agent's screen and takes input, and the agent never noticed. A viewer that
/// then ends cleanly (the user detaches) is not started again.
#[test]
fn crashed_viewer_is_respawned_in_place_tmux() {
    let mut log = FailureLog::new(SUITE, "crashed-viewer-respawned-tmux");
    if !tmux_available() {
        panic!("tmux is required: {}", log.path().display());
    }
    let fixture = Fixture::new(ECHO_AGENT);
    let _cleanup = Cleanup { fixture: &fixture };
    let temp = TempDir::new().expect("tmux dir");
    let keep = PrivateTmux::start(temp.path(), "m4-respawn", "sleep 3600\n", 120, 40);

    let (launch, _session_id, agent_pid) =
        start_launch_script(&keep, &fixture, &fixture.launch_script(), &mut log);
    let shown = wait_for(Duration::from_secs(30), || {
        capture(&keep, &launch).contains(MARKER)
    });
    assert!(
        shown,
        "the launch's viewer never showed the agent (see {})",
        log.path().display()
    );
    let armed = wait_for(Duration::from_secs(20), || {
        pane_died_hook(&keep, &launch).contains("viewer-exited")
    });
    log.note(&format!("hook: {}", pane_died_hook(&keep, &launch)));
    assert!(
        armed,
        "the viewer must arm its pane's pane-died hook (see {})",
        log.path().display()
    );
    let before = pane_facts(&keep, &launch);
    let viewer = pane_pid(&keep, &launch);
    let geometry = |facts: &str| {
        let mut words = facts.split(' ');
        let id = words.next().unwrap_or_default().to_string();
        let _pid = words.next();
        (id, words.collect::<Vec<_>>().join(" "))
    };

    // The crash: the viewer is killed, as the OOM killer or a bug would.
    let _ = std::process::Command::new("kill").args(["-KILL", &viewer.to_string()]).status();
    let respawned = wait_for(Duration::from_secs(30), || {
        let dead = tmux_out(
            &keep,
            &["display-message", "-p", "-t", &launch, "#{pane_dead}"],
        );
        let pid = pane_pid(&keep, &launch);
        dead == "0" && pid != viewer && cmdline(pid).contains("session attach")
    });
    let after = pane_facts(&keep, &launch);
    log.note(&format!(
        "before {before}\nafter {after}\nscreen:\n{}",
        capture(&keep, &launch)
    ));
    assert!(
        respawned,
        "the pane must run a new viewer after the crash (see {})",
        log.path().display()
    );
    assert_eq!(
        geometry(&after),
        geometry(&before),
        "the pane id, its size and the layout must not change (see {})",
        log.path().display()
    );
    let repainted = wait_for(Duration::from_secs(30), || {
        let screen = capture(&keep, &launch);
        screen.contains(MARKER) && screen.contains(STATUS_CAPTION)
    });
    assert!(
        repainted,
        "the respawned viewer must show the agent's screen (see {})",
        log.path().display()
    );
    assert!(process_alive(agent_pid), "the agent must keep running");
    assert_eq!(
        read_trimmed(&fixture.pid_file).as_deref(),
        Some(agent_pid.to_string().as_str()),
        "the agent must not have been restarted"
    );
    tmux_out(&keep, &["send-keys", "-t", &launch, "after-crash", "Enter"]);
    let echoed = wait_for(Duration::from_secs(20), || {
        capture(&keep, &launch).contains("GOT:after-crash")
    });
    assert!(
        echoed,
        "keys typed into the respawned viewer must reach the agent (see {})",
        log.path().display()
    );

    // A clean end is not a crash: after a detach the pane is not respawned.
    let respawned_viewer = pane_pid(&keep, &launch);
    tmux_out(&keep, &["send-keys", "-t", &launch, "C-b", "d"]);
    let ended = wait_for(Duration::from_secs(20), || {
        tmux_out(
            &keep,
            &["display-message", "-p", "-t", &launch, "#{pane_dead}"],
        ) == "1"
    });
    std::thread::sleep(Duration::from_secs(3));
    let dead = tmux_out(
        &keep,
        &["display-message", "-p", "-t", &launch, "#{pane_dead}"],
    );
    log.note(&format!(
        "after detach: dead={dead} pid={}",
        pane_pid(&keep, &launch)
    ));
    assert!(
        ended && dead == "1" && pane_pid(&keep, &launch) == respawned_viewer,
        "a viewer that detached must not be respawned (see {})",
        log.path().display()
    );
    assert!(
        process_alive(agent_pid),
        "detaching leaves the agent running"
    );
}

/// A crashed viewer in a pane of the native multiplexer is started again in
/// the same pane, by the exit policy the pane's owner installed.
#[test]
fn crashed_viewer_is_respawned_in_place_native() {
    let mut log = FailureLog::new(SUITE, "crashed-viewer-respawned-native");
    let fixture = Fixture::new(ECHO_AGENT);
    let _cleanup = Cleanup { fixture: &fixture };
    let spec = fixture.scripts.join("native-viewer-respawn.json");
    let script = fixture.launch_script_with(&ah_bin(), "unset TMUX TMUX_PANE\n");
    let mut mux = ah_mux::AhMultiplexer::new().expect("native multiplexer");
    mux.resize(120, 40);
    mux.create_tab(Some("m4-respawn")).expect("a tab");
    let spec_text = spec.display().to_string();
    mux.spawn_in_focused(
        Some(&format!(
            "exec sh {}",
            shell_quote(&script.display().to_string())
        )),
        None,
        Some(&[(ah_cli::viewer_respawn::NATIVE_SPEC_ENV, spec_text.as_str())]),
    )
    .expect("spawn the launch in the pane");
    let pane_id = mux.active_tab().map(|tab| tab.focused_pane_id().clone()).expect("the pane");
    mux.active_tab_mut()
        .and_then(|tab| tab.focused_pane_mut())
        .expect("the pane")
        .set_exit_policy(Some(ah_cli::viewer_respawn::native_exit_policy(
            spec.clone(),
        )));
    let size_before = mux
        .active_tab()
        .and_then(|tab| tab.focused_pane())
        .map(|pane| pane.dimensions())
        .expect("the pane");

    let shown = native_wait(&mut mux, Duration::from_secs(60), |mux| {
        native_screen(mux).contains(MARKER)
    });
    assert!(
        shown,
        "the launch's viewer never showed the agent (see {})",
        log.path().display()
    );
    let armed = native_wait(&mut mux, Duration::from_secs(20), |_| spec.exists());
    assert!(
        armed,
        "the viewer must write its respawn spec (see {})",
        log.path().display()
    );
    let viewer = native_pid(&mux).expect("the pane runs a process");
    let agent_pid: u32 = read_trimmed(&fixture.pid_file)
        .and_then(|pid| pid.parse().ok())
        .expect("agent pid");

    let _ = std::process::Command::new("kill").args(["-KILL", &viewer.to_string()]).status();
    let respawned = native_wait(&mut mux, Duration::from_secs(30), |mux| {
        native_pid(mux).is_some_and(|pid| pid != viewer) && native_screen(mux).contains(MARKER)
    });
    log.note(&format!("screen after the crash:\n{}", native_screen(&mux)));
    assert!(
        respawned,
        "the pane must run a new viewer showing the agent after the crash (see {})",
        log.path().display()
    );
    assert_eq!(
        mux.active_tab().map(|tab| tab.focused_pane_id().clone()),
        Some(pane_id),
        "the same pane"
    );
    assert_eq!(
        mux.active_tab()
            .and_then(|tab| tab.focused_pane())
            .map(|pane| pane.dimensions()),
        Some(size_before),
        "the pane must keep its size"
    );
    assert!(process_alive(agent_pid), "the agent must keep running");
    mux.write_to_focused(b"after-crash\r").expect("type into the pane");
    let echoed = native_wait(&mut mux, Duration::from_secs(20), |mux| {
        native_screen(mux).contains("GOT:after-crash")
    });
    assert!(
        echoed,
        "keys typed into the respawned viewer must reach the agent (see {})",
        log.path().display()
    );
}
