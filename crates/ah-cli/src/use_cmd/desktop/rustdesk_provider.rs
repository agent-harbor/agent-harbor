// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Baseline RustDesk remote-view provider.
//!
//! Manages a real RustDesk host process for a single desktop session against
//! self-hosted server components (hbbs + hbbr), implementing the
//! provider-neutral [`RemoteViewOperations`] contract from
//! `ah_domain_types::remote_view`.
//!
//! # What this provider actually does
//!
//! `start` spawns the RustDesk host binary detached into its own session
//! (`setsid`), captures the **real** child PID, and then gates success on the
//! child still being alive after a short settle window. A host that dies on
//! startup — a missing relay, a bad password, an unsupported platform — is
//! reported as an error rather than as `Connected`, because the CLI persists
//! this status into the session-scoped surface registry and a viewer would
//! otherwise be pointed at nothing.
//!
//! `stop` terminates the child (SIGTERM, then SIGKILL after a grace period)
//! and **reaps** it, so the PID is released rather than left as a zombie that
//! a liveness probe would still report as running.
//!
//! [`RemoteViewOperations::pids`] returns the PIDs of the host children this
//! provider spawned and has not reaped — see the method for why that is a
//! record of what was spawned rather than a liveness probe. The CLI persists
//! them so a later `stop` — a different `ah` process that did not spawn the
//! host — can terminate a detached host it does not own as a child. There is
//! deliberately no sentinel/placeholder PID anywhere in this file: a status
//! reporting `Connected` must correspond to a process that exists.
//!
//! # Config-field interpretation for this provider
//!
//! - `server_endpoint` — the self-hosted hbbs/hbbr rendezvous endpoint, passed
//!   to the host through `RENDEZVOUS_SERVER` / `RELAY_SERVER`.
//! - `access_token` — the host's permanent access password (`--password`).
//! - `host_id` — per-session identity. It is not settable on the RustDesk side
//!   (the id is derived by the host itself), so it is used here to give each
//!   session its **own** RustDesk state directory via `XDG_CONFIG_HOME`. Two
//!   concurrent sessions sharing `~/.config/rustdesk` would fight over the same
//!   id and password file; this is the same per-session isolation reason that
//!   makes `wayvnc_provider` give each host its own control socket.
//! - `web_client_url` — recorded for the viewer handle; this provider does not
//!   serve the web client itself (the self-hosted RustDesk web client does).
//!
//! # Verification status
//!
//! The process management here — spawn, PID capture, startup-liveness gate,
//! terminate/reap, cross-process PID reporting — is unit-tested against an
//! injected launcher ([`RustdeskProvider::with_executable`]) pointed at a
//! controllable fake host. **The exact RustDesk argv/env spelling is not
//! verified on macOS**: `pkgs.rustdesk` declares `meta.badPlatforms` for both
//! Darwin arches, so `nix/package-sets/computer-use.nix` confines it to
//! `lib.optionals isLinux` and no binary exists on a Darwin host. The
//! command-shape is factored into the pure [`rustdesk_args`] /
//! [`rustdesk_env`] functions precisely so a Linux host with a real RustDesk
//! can correct it in one place without touching the lifecycle logic.

use ah_domain_types::remote_view::*;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Environment variable naming the RustDesk host executable. Lets a deployment
/// (and the unit tests) point the provider at a specific binary instead of
/// relying on `PATH`.
pub(crate) const RUSTDESK_BIN_ENV: &str = "AH_RUSTDESK_BIN";

/// Default executable name, resolved through `PATH`.
const DEFAULT_RUSTDESK_BIN: &str = "rustdesk";

/// How long `start` waits for the freshly spawned host to prove it did not die
/// on startup. A host that exits inside this window is reported as a failure.
///
/// This is a *window length*, not a sleep: [`RustdeskProvider::settle`] polls
/// and returns the moment the child is reaped, so a host that dies at 30 ms
/// costs 30 ms. No window length is *correct* — a host can always die at
/// window+1 ms — which is why a test that needs the "it died" branch to be
/// taken reliably overrides it through
/// [`RustdeskProvider::with_startup_settle`] rather than relying on this
/// production figure being generous enough.
const STARTUP_SETTLE: Duration = Duration::from_millis(400);

/// Poll granularity for the settle window and for termination waits.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// How long `stop` waits for a SIGTERM'd host to exit before escalating to
/// SIGKILL.
const TERMINATE_GRACE: Duration = Duration::from_millis(2000);

/// Detach a child into its own session so it survives this CLI process exit.
/// The remote-view host must keep running after the `ah desktop session
/// remote-view start` invocation that spawned it returns; a later `stop`
/// invocation terminates it by the PID persisted in the surface registry.
#[cfg(unix)]
fn detach(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: setsid() is async-signal-safe and the only call made in the
    // forked child before exec.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn detach(_cmd: &mut Command) {}

/// Sanitize an arbitrary identifier into a single safe path segment.
fn sanitize_segment(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Per-session RustDesk state directory (pure; testable).
///
/// RustDesk stores its id, permanent password and relay settings under
/// `$XDG_CONFIG_HOME/rustdesk`. Concurrent sessions must not share that
/// directory, so each session gets its own, derived from `host_id`.
pub(crate) fn rustdesk_state_dir(base: &Path, host_id: &str) -> PathBuf {
    base.join(format!("ah-rustdesk-{}", sanitize_segment(host_id)))
}

/// Build the RustDesk host argument vector (pure; testable).
///
/// `rustdesk --server` runs the host service. `--password` sets the permanent
/// access password when the config supplies one.
pub(crate) fn rustdesk_args(config: &RemoteViewConfig) -> Vec<String> {
    let mut args = vec!["--server".to_string()];
    if let Some(token) = &config.access_token {
        args.push("--password".to_string());
        args.push(token.clone());
    }
    args
}

/// Build the RustDesk host environment (pure; testable).
///
/// The self-hosted rendezvous endpoint is supplied through
/// `RENDEZVOUS_SERVER` / `RELAY_SERVER`, and the per-session state directory
/// through `XDG_CONFIG_HOME`.
pub(crate) fn rustdesk_env(config: &RemoteViewConfig, state_dir: &Path) -> Vec<(String, String)> {
    vec![
        (
            "RENDEZVOUS_SERVER".to_string(),
            config.server_endpoint.clone(),
        ),
        ("RELAY_SERVER".to_string(), config.server_endpoint.clone()),
        (
            "XDG_CONFIG_HOME".to_string(),
            state_dir.to_string_lossy().into_owned(),
        ),
    ]
}

/// Whether `pid` still refers to a live (or not-yet-reaped) process.
///
/// Sentinel PIDs (`<= 1`) are never considered live, so a placeholder can
/// never masquerade as a running host.
#[cfg(unix)]
pub(crate) fn pid_alive(pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    // SAFETY: signal 0 performs error checking only; it delivers no signal.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[cfg(not(unix))]
pub(crate) fn pid_alive(_pid: u32) -> bool {
    false
}

/// RustDesk remote-view provider managing a real host child process.
pub struct RustdeskProvider {
    executable: PathBuf,
    /// Base directory under which each session's RustDesk state dir is made.
    state_base: PathBuf,
    config: Option<RemoteViewConfig>,
    /// How long `start` gives a freshly spawned host to prove it survived
    /// startup. [`STARTUP_SETTLE`] in production; overridable for tests that
    /// must observe the "the host died" branch deterministically.
    startup_settle: Duration,
    state: RemoteViewConnectionState,
    child: Option<Child>,
    host_pid: Option<u32>,
    state_dir: Option<PathBuf>,
}

impl RustdeskProvider {
    /// Construct a provider that launches the deployment's RustDesk binary
    /// (`$AH_RUSTDESK_BIN`, else `rustdesk` from `PATH`).
    pub fn new() -> Self {
        let executable = std::env::var_os(RUSTDESK_BIN_ENV)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_RUSTDESK_BIN));
        Self {
            executable,
            state_base: std::env::temp_dir(),
            config: None,
            startup_settle: STARTUP_SETTLE,
            state: RemoteViewConnectionState::Disconnected,
            child: None,
            host_pid: None,
            state_dir: None,
        }
    }

    /// Point the provider at a specific host executable.
    ///
    /// This is the injection seam that makes the launch/track/stop/reap logic
    /// testable without a real RustDesk — which matters because RustDesk is not
    /// buildable on Darwin at all (nixpkgs `meta.badPlatforms`), so the process
    /// management would otherwise be unverifiable on a macOS developer host.
    pub fn with_executable(mut self, executable: impl Into<PathBuf>) -> Self {
        self.executable = executable.into();
        self
    }

    /// Place per-session RustDesk state directories under `base` instead of the
    /// system temp dir, so concurrent tests (and concurrent hosts) do not share
    /// one.
    pub fn with_state_base(mut self, base: impl Into<PathBuf>) -> Self {
        self.state_base = base.into();
        self
    }

    /// Set the startup settle window, overriding [`STARTUP_SETTLE`].
    ///
    /// This exists for the same reason as [`Self::with_executable`]: to keep a
    /// test's assertion about *this provider's behaviour* from smuggling in a
    /// second, unrelated assertion about how fast the host machine is.
    ///
    /// `start`'s "did the host survive startup?" question is answered by a
    /// window, and no window length is correct — a host can always die one
    /// millisecond after it closes. 400 ms is a reasonable production
    /// heuristic, but a test whose subject is *"a host that exits during
    /// startup is reported as a failure"* must not also be asserting *"400 ms
    /// is always enough for `/bin/sh` to start and exit on a loaded machine"*,
    /// which is false: under fork/exec contention that has been measured close
    /// to a second. Such a test passes a window long enough that the second
    /// assertion cannot fail, which costs it nothing — [`Self::settle`]
    /// returns the instant the child is reaped, so a longer window only
    /// lengthens the *worst* case, never the observed one.
    ///
    /// Raising [`STARTUP_SETTLE`] instead would be the wrong trade: `settle`
    /// burns the whole window on the *successful* path, so every real `start`
    /// would pay for one test's timing margin — and it would only make the
    /// race rarer, never remove it.
    pub fn with_startup_settle(mut self, window: Duration) -> Self {
        self.startup_settle = window;
        self
    }

    /// Wait out the startup settle window, failing if the child exits inside
    /// it. Returns the child's exit description when it died.
    fn settle(child: &mut Child, window: Duration) -> Option<String> {
        let deadline = Instant::now() + window;
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(status)) => return Some(format!("{status}")),
                Ok(None) => std::thread::sleep(POLL_INTERVAL),
                Err(err) => return Some(format!("could not poll host process: {err}")),
            }
        }
        // One last check right at the boundary.
        match child.try_wait() {
            Ok(Some(status)) => Some(format!("{status}")),
            _ => None,
        }
    }

    /// Terminate and reap the child. Reaping matters: an unreaped child stays a
    /// zombie and every PID-based liveness probe keeps reporting it alive.
    fn terminate_child(child: &mut Child) {
        #[cfg(unix)]
        {
            let pid = child.id();
            if pid > 1 {
                // SAFETY: SIGTERM to a PID this process owns as a child.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGTERM);
                }
            }
            let deadline = Instant::now() + TERMINATE_GRACE;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL_INTERVAL),
                    _ => break,
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Default for RustdeskProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl RemoteViewOperations for RustdeskProvider {
    fn start(&mut self, config: &RemoteViewConfig) -> Result<RemoteViewStatus, String> {
        if self.state == RemoteViewConnectionState::Connected {
            return Err("provider is already started".to_string());
        }

        let state_dir = rustdesk_state_dir(&self.state_base, &config.host_id);
        std::fs::create_dir_all(&state_dir).map_err(|e| {
            format!(
                "failed to create RustDesk state dir {}: {e}",
                state_dir.display()
            )
        })?;

        self.state = RemoteViewConnectionState::Connecting;

        let mut cmd = Command::new(&self.executable);
        cmd.args(rustdesk_args(config))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (key, value) in rustdesk_env(config, &state_dir) {
            cmd.env(key, value);
        }
        detach(&mut cmd);

        let mut child = cmd.spawn().map_err(|e| {
            self.state = RemoteViewConnectionState::Disconnected;
            format!(
                "failed to launch the RustDesk host at {} (is RustDesk installed? \
                 it is unavailable on macOS — see nix/package-sets/computer-use.nix): {e}",
                self.executable.display()
            )
        })?;

        if let Some(exit) = Self::settle(&mut child, self.startup_settle) {
            let _ = child.wait();
            self.state = RemoteViewConnectionState::Disconnected;
            self.host_pid = None;
            return Err(format!(
                "the RustDesk host at {} exited during startup ({exit}); \
                 no remote-view host is running",
                self.executable.display()
            ));
        }

        self.host_pid = Some(child.id());
        self.child = Some(child);
        self.state_dir = Some(state_dir);
        self.config = Some(config.clone());
        self.state = RemoteViewConnectionState::Connected;

        Ok(self.status())
    }

    fn stop(&mut self) -> Result<(), String> {
        if self.state == RemoteViewConnectionState::Disconnected {
            return Err("provider is not running".to_string());
        }

        if let Some(mut child) = self.child.take() {
            Self::terminate_child(&mut child);
        }

        self.state = RemoteViewConnectionState::Disconnected;
        self.host_pid = None;
        self.config = None;
        self.state_dir = None;

        Ok(())
    }

    fn status(&self) -> RemoteViewStatus {
        RemoteViewStatus {
            provider: RemoteViewProvider::Rustdesk,
            state: self.state.clone(),
            // RustDesk does not expose a viewer count through the host process
            // interface; reporting a fabricated number here would be worse than
            // reporting none.
            viewer_count: 0,
            host_pid: self.host_pid,
        }
    }

    /// The PIDs of the host children this provider spawned and has not yet
    /// reaped through [`RemoteViewOperations::stop`].
    ///
    /// This is a *record of what was spawned*, not a liveness probe: a child
    /// that has since exited on its own is still listed. Filtering here would
    /// mean either `kill(pid, 0)`, which reports an unreaped child as alive and
    /// so filters nothing, or `try_wait`, which reaps — and reaping behind the
    /// caller's back inside a `&self` accessor is worse than reporting one PID
    /// too many.
    ///
    /// That is sufficient at the one call site.
    /// `session_remote_view::start_surface` calls this immediately after
    /// `start` returned `Ok`, and `start` only returns `Ok` after the child has
    /// survived the [`STARTUP_SETTLE`] window — so a non-empty result there
    /// describes a host that was alive microseconds earlier. What the caller
    /// needs is *which PIDs to persist for a later `stop`*, which is exactly
    /// this; liveness of a persisted PID is answered later, and by probe, in
    /// `SessionSurfaceEntry::is_live`.
    ///
    /// Only a genuinely spawned child is reported. A provider that never
    /// launched anything reports nothing, which is what lets the surface
    /// registry distinguish a real host from a state-tracking placeholder.
    fn pids(&self) -> Vec<u32> {
        self.child.iter().map(|child| child.id()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(host_id: &str, token: Option<&str>) -> RemoteViewConfig {
        RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.example.com:21116".to_string(),
            host_id: host_id.to_string(),
            access_token: token.map(str::to_string),
            web_client_url: None,
        }
    }

    // ---------------------------------------------------------------
    // Pure command-shape halves — run on every platform, including the
    // Darwin hosts where no RustDesk binary can exist.
    // ---------------------------------------------------------------

    #[test]
    fn rustdesk_args_runs_the_host_service() {
        assert_eq!(
            rustdesk_args(&cfg("s1", None)),
            vec!["--server".to_string()]
        );
    }

    #[test]
    fn rustdesk_args_carry_the_access_password() {
        assert_eq!(
            rustdesk_args(&cfg("s1", Some("hunter2"))),
            vec![
                "--server".to_string(),
                "--password".to_string(),
                "hunter2".to_string()
            ]
        );
    }

    #[test]
    fn rustdesk_env_carries_the_self_hosted_relay_and_a_private_state_dir() {
        let state = PathBuf::from("/run/ah/ah-rustdesk-s1");
        let env = rustdesk_env(&cfg("s1", None), &state);
        let get = |key: &str| {
            env.iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| panic!("missing env {key}"))
        };
        assert_eq!(get("RENDEZVOUS_SERVER"), "relay.example.com:21116");
        assert_eq!(get("RELAY_SERVER"), "relay.example.com:21116");
        assert_eq!(get("XDG_CONFIG_HOME"), "/run/ah/ah-rustdesk-s1");
    }

    /// Two sessions must never share RustDesk's id/password state directory.
    #[test]
    fn rustdesk_state_dir_is_per_session_and_path_safe() {
        let base = PathBuf::from("/run/ah");
        assert_ne!(
            rustdesk_state_dir(&base, "session-a"),
            rustdesk_state_dir(&base, "session-b")
        );
        let escaped = rustdesk_state_dir(&base, "../../etc");
        assert_eq!(escaped, base.join("ah-rustdesk-______etc"));
        assert!(escaped.starts_with(&base));
    }

    #[test]
    fn a_fresh_provider_reports_no_host_and_no_pids() {
        let provider = RustdeskProvider::new();
        let status = provider.status();
        assert_eq!(status.state, RemoteViewConnectionState::Disconnected);
        assert_eq!(status.host_pid, None);
        assert_eq!(status.provider, RemoteViewProvider::Rustdesk);
        assert!(provider.pids().is_empty());
    }

    #[test]
    fn stop_when_not_running_returns_an_error() {
        let mut provider = RustdeskProvider::new();
        assert!(provider.stop().is_err());
    }

    // ---------------------------------------------------------------
    // Process-management halves, exercised against a controllable fake
    // host. These are the anti-stub checks: they cannot be satisfied by
    // a provider that only tracks state.
    // ---------------------------------------------------------------

    #[cfg(unix)]
    mod process {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        /// A fake RustDesk host. `body` is the shell fragment that decides how
        /// it behaves (long-lived, or exiting immediately). It records its argv
        /// and environment to `marker` first, so a test can prove the binary was
        /// really executed with the intended command shape — something no
        /// placeholder PID can fake.
        fn fake_host(dir: &Path, name: &str, body: &str) -> PathBuf {
            let marker = dir.join(format!("{name}.argv"));
            let env_marker = dir.join(format!("{name}.env"));
            let path = dir.join(name);
            let script = format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$@\" > {marker}\n\
                 env > {env}\n\
                 {body}\n",
                marker = marker.display(),
                env = env_marker.display(),
                body = body,
            );
            std::fs::write(&path, script).expect("write fake host");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("chmod fake host");
            path
        }

        /// A host that stays up far longer than any test needs, but not
        /// forever: if a test panics before `stop`, the leaked process reaps
        /// itself in about two minutes instead of spinning until reboot.
        fn long_lived(dir: &Path, name: &str) -> PathBuf {
            fake_host(
                dir,
                name,
                "i=0; while [ $i -lt 2400 ]; do sleep 0.05; i=$((i+1)); done",
            )
        }

        fn marker_of(dir: &Path, name: &str, suffix: &str) -> String {
            let path = dir.join(format!("{name}.{suffix}"));
            for _ in 0..100 {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    if !text.is_empty() {
                        return text;
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("fake host never wrote {}", path.display());
        }

        fn provider_for(dir: &Path, name: &str) -> RustdeskProvider {
            RustdeskProvider::new()
                .with_executable(long_lived(dir, name))
                .with_state_base(dir)
        }

        /// `start` must launch a real process: the PID it reports has to be a
        /// live, non-sentinel PID, and the executable has to have actually run.
        /// A provider that transitions to `Connected` with a placeholder PID
        /// fails both halves.
        #[test]
        fn start_launches_a_real_host_process() {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut provider = provider_for(dir.path(), "host");

            let status = provider.start(&cfg("session-real", None)).unwrap();

            assert_eq!(status.state, RemoteViewConnectionState::Connected);
            let pid = status.host_pid.expect("a started host must report a PID");
            assert!(pid > 1, "PID {pid} is a sentinel, not a real process");
            assert!(pid_alive(pid), "PID {pid} does not refer to a live process");
            // The binary really executed, with the command shape we built.
            assert_eq!(marker_of(dir.path(), "host", "argv").trim(), "--server");

            provider.stop().unwrap();
        }

        /// The relay endpoint and the per-session state dir must reach the host
        /// process itself, not merely the provider's own struct.
        #[test]
        fn the_launched_host_receives_the_relay_and_its_own_state_dir() {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut provider = provider_for(dir.path(), "envhost");

            provider.start(&cfg("session-env", None)).unwrap();
            let env = marker_of(dir.path(), "envhost", "env");

            assert!(
                env.contains("RENDEZVOUS_SERVER=relay.example.com:21116"),
                "host env missing the relay endpoint:\n{env}"
            );
            let expected = rustdesk_state_dir(dir.path(), "session-env");
            assert!(
                env.contains(&format!("XDG_CONFIG_HOME={}", expected.display())),
                "host env missing the per-session state dir {}:\n{env}",
                expected.display()
            );
            assert!(expected.is_dir(), "the state dir must be created on start");

            provider.stop().unwrap();
        }

        /// `pids()` is the hook the surface registry persists so a *different*
        /// `ah` process can stop a detached host. It must report the live child,
        /// never a sentinel.
        #[test]
        fn pids_report_the_live_child_and_never_a_sentinel() {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut provider = provider_for(dir.path(), "pidhost");

            provider.start(&cfg("session-pids", None)).unwrap();
            let pids = provider.pids();

            assert_eq!(
                pids.len(),
                1,
                "expected exactly the host child, got {pids:?}"
            );
            assert!(pids[0] > 1, "pids() returned sentinel {:?}", pids);
            assert_eq!(Some(pids[0]), provider.status().host_pid);
            assert!(pid_alive(pids[0]));

            provider.stop().unwrap();
            assert!(
                provider.pids().is_empty(),
                "a stopped provider must report no PIDs"
            );
        }

        /// `stop` must actually terminate *and reap* the host. Reaping is what
        /// makes the assertion non-vacuous: an unreaped child is a zombie, and a
        /// `kill(pid, 0)` probe reports a zombie as alive.
        #[test]
        fn stop_terminates_and_reaps_the_host_process() {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut provider = provider_for(dir.path(), "stophost");

            let pid = provider
                .start(&cfg("session-stop", None))
                .unwrap()
                .host_pid
                .expect("a started host must report a PID");
            assert!(pid_alive(pid));

            provider.stop().unwrap();

            assert!(
                !pid_alive(pid),
                "PID {pid} survived stop (or was left unreaped as a zombie)"
            );
            let status = provider.status();
            assert_eq!(status.state, RemoteViewConnectionState::Disconnected);
            assert_eq!(status.host_pid, None);
        }

        /// The settle window this test hands the provider.
        ///
        /// It is not a tuned timeout and nothing here waits for it: the fake
        /// host's `exit 3` is unconditional, so `settle` returns the instant
        /// the child is reaped — tens of milliseconds, the same as with the
        /// 400 ms production default. The window is reached only if the host
        /// machine cannot run a three-line `/bin/sh` script in half a minute,
        /// at which point the whole suite is already lost. See
        /// [`RustdeskProvider::with_startup_settle`] for why the production
        /// default is deliberately not used here.
        const DYING_HOST_SETTLE: Duration = Duration::from_secs(30);

        /// A host that dies on startup must be reported as a failure. This is
        /// the difference between "the command succeeded" and "a viewer can
        /// connect"; the old stub could not tell them apart.
        ///
        /// The subject is the *branch*, not the window: what must hold is that
        /// a host observed to have exited is reported as an error and leaves no
        /// `Connected` state, PID or `pids()` entry behind. Whether 400 ms
        /// happens to be long enough for `/bin/sh` to write two files and exit
        /// on a contended machine is a property of the machine, not of this
        /// provider, and asserting it here made the test fail ~9% of the time
        /// under fork/exec churn. `DYING_HOST_SETTLE` takes that second,
        /// unintended assertion off the table; the 400 ms default stays covered
        /// by the long-lived-host tests above, which all start through it.
        #[test]
        fn start_fails_when_the_host_exits_during_startup() {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = fake_host(dir.path(), "dying", "exit 3");
            let mut provider = RustdeskProvider::new()
                .with_executable(path)
                .with_state_base(dir.path())
                .with_startup_settle(DYING_HOST_SETTLE);

            let err = provider
                .start(&cfg("session-dying", None))
                .expect_err("a host that exits at startup must not report Connected");

            assert!(
                err.contains("exited during startup"),
                "unhelpful error: {err}"
            );
            assert_eq!(
                provider.status().state,
                RemoteViewConnectionState::Disconnected
            );
            assert_eq!(provider.status().host_pid, None);
            assert!(provider.pids().is_empty());
        }

        /// A missing binary is an error, not a silent success. On macOS this is
        /// the real-world path: RustDesk cannot be installed at all.
        #[test]
        fn start_fails_when_the_host_binary_is_missing() {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut provider = RustdeskProvider::new()
                .with_executable(dir.path().join("definitely-not-installed"))
                .with_state_base(dir.path());

            let err = provider
                .start(&cfg("session-missing", None))
                .expect_err("a missing RustDesk binary must fail the start");

            assert!(err.contains("failed to launch"), "unhelpful error: {err}");
            assert_eq!(
                provider.status().state,
                RemoteViewConnectionState::Disconnected
            );
        }

        #[test]
        fn double_start_is_refused_and_leaves_the_first_host_running() {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut provider = provider_for(dir.path(), "dbl");

            let pid = provider.start(&cfg("session-dbl", None)).unwrap().host_pid.unwrap();
            assert!(provider.start(&cfg("session-dbl", None)).is_err());
            assert!(pid_alive(pid), "the refused second start killed the first");
            assert_eq!(provider.pids(), vec![pid]);

            provider.stop().unwrap();
        }

        #[test]
        fn start_stop_start_yields_a_different_live_host() {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut provider = provider_for(dir.path(), "cycle");

            let first = provider.start(&cfg("session-cycle", None)).unwrap().host_pid.unwrap();
            provider.stop().unwrap();
            let second = provider.start(&cfg("session-cycle", None)).unwrap().host_pid.unwrap();

            assert_ne!(first, second, "restart reused a stale PID");
            assert!(pid_alive(second));
            assert!(!pid_alive(first));

            provider.stop().unwrap();
        }
    }
}
