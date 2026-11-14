// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live-Upgrades LU-M4: a viewer that is gone (it crashed, or its process was
//! killed) is reopened in its own pane (`specs/Live-Upgrades.md` § Restart in
//! place, OD-3). This is the crash path; an upgrade never comes here, it
//! `execve`s in place (`crate::viewer_upgrade`).
//!
//! **Arming.** A viewer that is its pane's own process arms the pane when it
//! starts: it writes a *respawn spec* — how to start it again: its launcher,
//! its arguments and its environment, and the session socket that says whether
//! the session still runs — to a private file (`0600`, created exclusively, in
//! the session's run directory). A viewer that ends cleanly (the user detached,
//! or the session ended) disarms the pane first, so the pane then ends as it
//! would have without any of this. A crashed viewer cannot disarm, so the spec
//! is still there when the multiplexer notices the process is gone.
//!
//! - **tmux**: arming also keeps the dead pane (`remain-on-exit on`, set on the
//!   pane only when it would otherwise close, and recorded in
//!   `@ah_viewer_remain`) and sets a pane `pane-died` hook that runs
//!   `ah session viewer-exited`. Disarming removes both again. tmux runs the
//!   hook command with the server's environment, so the hook names the spec
//!   and the launcher by absolute path and reads everything else from the spec.
//! - **The native multiplexer** has no hooks a process can set from inside a
//!   pane. The pane's owner names the spec's path in [`NATIVE_SPEC_ENV`] when it
//!   spawns the viewer and installs [`native_exit_policy`] on the pane, which
//!   makes the same decision when the pane's process ends.
//!
//! **The decision** ([`decide`]): respawn only when the spec is still there (the
//! viewer did not end cleanly), the session still runs (its socket is served),
//! and the pane has not been respawned [`RESPAWN_LIMIT`] times within
//! [`RESPAWN_WINDOW`] (a viewer that crashes at once every time is left dead,
//! with its last words on the screen, rather than restarted forever).
//!
//! **The respawned process** is `ah session attach --respawned-viewer <spec>`,
//! which replaces itself with the launcher and environment the spec records.
//! The environment travels through the private file rather than the
//! multiplexer's command line, which every local user can read in
//! `/proc/<pid>/cmdline`. The spec records the session-free environment
//! (`ah_core::session_shim_environment`), so a respawn into an older build
//! (the build a viewer ran before an upgrade that then crashed) starts outside
//! any session's command-trace shim (§ Running an older build).

#![cfg_attr(not(unix), allow(dead_code))]

use ah_process_output::ReliableOutput;
#[cfg(unix)]
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// The variable through which the native multiplexer's pane owner names where
/// the viewer it spawns keeps its respawn spec.
pub const NATIVE_SPEC_ENV: &str = "AH_VIEWER_RESPAWN_SPEC";

/// At most this many respawns of one pane within [`RESPAWN_WINDOW`].
pub const RESPAWN_LIMIT: usize = 3;

/// The window [`RESPAWN_LIMIT`] counts respawns in.
pub const RESPAWN_WINDOW: Duration = Duration::from_secs(60);

/// The version of [`RespawnSpec`]'s layout.
pub const RESPAWN_SPEC_SCHEMA: u32 = 1;

/// The pane option recording that arming set `remain-on-exit` on the pane.
const REMAIN_MARKER: &str = "@ah_viewer_remain";

/// How to start a viewer again in its pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RespawnSpec {
    pub schema: u32,
    pub session_id: String,
    /// The session socket the viewer follows; served while the session runs.
    pub socket: PathBuf,
    /// The `ah` launcher of the viewer's build.
    pub launcher: PathBuf,
    /// The arguments after the launcher (`session attach --launched <id>`).
    pub args: Vec<String>,
    /// The viewer's environment, without any session's command-trace
    /// variables, as raw bytes (a value need not be UTF-8).
    pub env: Vec<(Vec<u8>, Vec<u8>)>,
    /// When this pane was respawned recently (Unix seconds), for the limit.
    pub respawns: Vec<u64>,
}

impl RespawnSpec {
    /// The spec of this process as the viewer of `session_id` through
    /// `socket`, started as `args` by its launcher, with its environment.
    #[cfg(unix)]
    pub fn for_this_viewer(session_id: &str, socket: &Path, args: Vec<String>) -> Result<Self> {
        use std::os::unix::ffi::OsStrExt;
        Ok(Self {
            schema: RESPAWN_SPEC_SCHEMA,
            session_id: session_id.to_string(),
            socket: socket.to_path_buf(),
            launcher: own_launcher()?,
            args,
            env: std::env::vars_os()
                .filter(|(name, _)| {
                    !ah_core::session_shim_environment::is_session_shim_variable(name)
                })
                .map(|(name, value)| (name.as_bytes().to_vec(), value.as_bytes().to_vec()))
                .collect(),
            respawns: Vec::new(),
        })
    }

    /// Write the spec to `path`, owner-only: through a new file created
    /// exclusively beside it and renamed over it, so a reader never sees half a
    /// spec and a link planted at the path is replaced, never followed.
    pub fn write(&self, path: &Path) -> Result<()> {
        use std::io::Write;
        let staged = path.with_extension(format!("{}.new", std::process::id()));
        let _ = std::fs::remove_file(&staged);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&staged)
            .with_context(|| format!("creating {}", staged.display()))?;
        let written = file
            .write_all(&serde_json::to_vec(self)?)
            .and_then(|()| file.sync_all())
            .and_then(|()| std::fs::rename(&staged, path));
        if written.is_err() {
            let _ = std::fs::remove_file(&staged);
        }
        written.with_context(|| format!("writing {}", path.display()))
    }

    /// The spec at `path`; `Ok(None)` when there is none (the viewer disarmed).
    pub fn read(path: &Path) -> Result<Option<Self>> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
        };
        let spec: Self = serde_json::from_slice(&bytes)
            .with_context(|| format!("parsing {}", path.display()))?;
        if spec.schema != RESPAWN_SPEC_SCHEMA {
            bail!(
                "{} has layout {}, this build reads layout {RESPAWN_SPEC_SCHEMA}",
                path.display(),
                spec.schema
            );
        }
        Ok(Some(spec))
    }
}

/// The `ah` launcher of this process's build: the one its launcher exported
/// (`AH_BIN`), else this executable.
fn own_launcher() -> Result<PathBuf> {
    match std::env::var_os("AH_BIN").filter(|value| !value.is_empty()) {
        Some(launcher) => Ok(PathBuf::from(launcher)),
        None => std::env::current_exe().context("resolving this viewer's executable"),
    }
}

/// What to do with a pane whose viewer is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Start the viewer again in the pane, from this spec (its respawn
    /// history already updated).
    Respawn(RespawnSpec),
    /// The viewer ended cleanly or its session ended: the pane ends as it
    /// would have unarmed.
    Close,
    /// The viewer keeps crashing: leave the dead pane, with what it printed.
    GiveUp,
}

/// Decide about a pane whose viewer is gone, given its spec (if the viewer did
/// not disarm), whether the session still runs, and the time (Unix seconds).
pub fn decide(spec: Option<RespawnSpec>, session_runs: bool, now: u64) -> Decision {
    let Some(mut spec) = spec else {
        return Decision::Close;
    };
    if !session_runs {
        return Decision::Close;
    }
    let window = RESPAWN_WINDOW.as_secs();
    spec.respawns.retain(|at| now.saturating_sub(*at) < window);
    if spec.respawns.len() >= RESPAWN_LIMIT {
        return Decision::GiveUp;
    }
    spec.respawns.push(now);
    Decision::Respawn(spec)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// Whether the session the spec follows still runs: its socket is served.
fn session_runs(spec: &RespawnSpec) -> bool {
    #[cfg(unix)]
    {
        ah_recorder::passthrough_recorder::session_socket_is_served(&spec.socket)
    }
    #[cfg(not(unix))]
    {
        let _ = spec;
        false
    }
}

/// Decide about the pane whose spec is at `spec_file`, recording a respawn in
/// the spec. A spec that cannot be read is treated as none: nothing is started
/// from a file that is not what a viewer wrote.
fn decide_for(spec_file: &Path) -> Decision {
    let spec = match RespawnSpec::read(spec_file) {
        Ok(spec) => spec,
        Err(error) => {
            tracing::warn!(
                component = "ah-cli",
                operation = "viewer_respawn",
                error = %format!("{error:#}"),
                "the viewer's respawn spec cannot be read; the pane is not respawned"
            );
            None
        }
    };
    let runs = spec.as_ref().is_some_and(session_runs);
    let decision = decide(spec, runs, unix_now());
    if let Decision::Respawn(spec) = &decision {
        if let Err(error) = spec.write(spec_file) {
            tracing::warn!(
                component = "ah-cli",
                operation = "viewer_respawn",
                error = %format!("{error:#}"),
                "could not record the respawn; the pane is not respawned"
            );
            return Decision::GiveUp;
        }
    }
    decision
}

/// The shell command a multiplexer runs to start the viewer again, or `None`
/// when a path holds a character the command could not carry unquoted (the
/// pane is then not armed). Both paths are absolute, and the characters
/// allowed are those of store paths and run directories: nothing a shell or
/// tmux would read as syntax.
fn respawn_command(launcher: &Path, spec_file: &Path) -> Option<String> {
    Some(format!(
        "exec {} session attach --respawned-viewer {}",
        plain_path(launcher)?,
        plain_path(spec_file)?
    ))
}

/// The tmux `pane-died` hook that hands a dead pane to
/// `ah session viewer-exited` (same path rules as [`respawn_command`]). tmux
/// expands `#{pane_id}` when the hook fires.
fn hook_command(launcher: &Path, spec_file: &Path) -> Option<String> {
    Some(format!(
        "run-shell -b \"{} session viewer-exited --spec {} --pane #{{pane_id}}\"",
        plain_path(launcher)?,
        plain_path(spec_file)?
    ))
}

/// `path` as text, when it is absolute and made only of characters neither a
/// shell nor tmux reads as syntax.
fn plain_path(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    (path.is_absolute()
        && text.chars().all(|c| c.is_ascii_alphanumeric() || "/._+-,=@:".contains(c)))
    .then(|| text.to_string())
}

/// `ah session attach --respawned-viewer <spec>`: become the viewer the spec
/// describes, with its launcher and environment. The multiplexer's own
/// variables (`TMUX`, `TMUX_PANE`) are this process's, which name the pane it
/// now runs in. Returns only on failure.
#[cfg(unix)]
pub fn exec_respawned(spec_file: &Path) -> anyhow::Error {
    use std::os::unix::ffi::OsStringExt;
    let spec = match RespawnSpec::read(spec_file) {
        Ok(Some(spec)) => spec,
        Ok(None) => return anyhow::anyhow!("no respawn spec at {}", spec_file.display()),
        Err(error) => return error,
    };
    let mut env: Vec<(OsString, OsString)> = spec
        .env
        .iter()
        .map(|(name, value)| {
            (
                OsString::from_vec(name.clone()),
                OsString::from_vec(value.clone()),
            )
        })
        .filter(|(name, _)| name != "TMUX" && name != "TMUX_PANE")
        .collect();
    for name in ["TMUX", "TMUX_PANE"] {
        if let Some(value) = std::env::var_os(name) {
            env.push((OsString::from(name), value));
        }
    }
    // Through the kernel's execve on Linux, as an upgrade does
    // (`crate::viewer_upgrade::RawExec`): the respawned build may be older.
    #[cfg(target_os = "linux")]
    let error = {
        let args: Vec<&std::ffi::OsStr> = spec.args.iter().map(std::ffi::OsStr::new).collect();
        match crate::viewer_upgrade::RawExec::new(&spec.launcher, &args, &env) {
            Ok(raw) => anyhow::Error::new(raw.exec()),
            Err(error) => error,
        }
    };
    #[cfg(not(target_os = "linux"))]
    let error = {
        use std::os::unix::process::CommandExt;
        anyhow::Error::new(
            std::process::Command::new(&spec.launcher)
                .args(&spec.args)
                .env_clear()
                .envs(env)
                .exec(),
        )
    };
    error.context(format!("starting the viewer {}", spec.launcher.display()))
}

/// Where a viewer of `session_dir`'s session keeps its respawn spec, when it is
/// its pane's own process: the path the native multiplexer named, or one for
/// its tmux pane. `None` when it runs in no pane it can respawn in.
pub fn spec_path(session_dir: &Path) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(NATIVE_SPEC_ENV).filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let pane = tmux_pane_of_this_process()?;
    Some(session_dir.join(format!(
        "viewer-respawn-tmux-{}-{}.json",
        pane.server_pid,
        pane.id.trim_start_matches('%')
    )))
}

/// The tmux pane this process is the process of.
struct TmuxPane {
    id: String,
    server_pid: String,
}

/// The tmux pane whose process this process is (`#{pane_pid}` is this pid):
/// only then does respawning the pane restart this viewer and nothing else. A
/// viewer started from a shell in the pane is not the pane's process.
fn tmux_pane_of_this_process() -> Option<TmuxPane> {
    let tmux = std::env::var("TMUX").ok().filter(|value| !value.is_empty())?;
    let id = std::env::var("TMUX_PANE").ok().filter(|value| !value.is_empty())?;
    let server_pid = tmux.split(',').nth(1)?.to_string();
    let pane_pid = tmux_output(&["display-message", "-p", "-t", &id, "#{pane_pid}"])?;
    (pane_pid == std::process::id().to_string()).then_some(TmuxPane { id, server_pid })
}

/// Run one tmux command on this process's server and return its stdout.
fn tmux_output(args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("tmux")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .reliable_output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn tmux_ok(args: &[&str]) -> bool {
    tmux_output(args).is_some()
}

/// Arm this viewer's pane: write `spec` to `spec_file` and, in tmux, keep the
/// pane when its process dies and hook its death (module docs). Failing to
/// arm never stops the viewer: it only loses the crash respawn.
pub fn arm(spec_file: &Path, spec: &RespawnSpec) {
    let Some(hook) = hook_command(&spec.launcher, spec_file) else {
        tracing::info!(
            component = "ah-cli",
            operation = "viewer_respawn",
            "the viewer's paths cannot be carried in a respawn command; the pane is not armed"
        );
        return;
    };
    let mut spec = spec.clone();
    // A respawned viewer keeps the pane's respawn history, so a viewer that
    // crashes at once every time reaches the limit.
    if let Ok(Some(previous)) = RespawnSpec::read(spec_file) {
        spec.respawns = previous.respawns;
    }
    if let Err(error) = spec.write(spec_file) {
        tracing::warn!(
            component = "ah-cli",
            operation = "viewer_respawn",
            error = %format!("{error:#}"),
            "could not write the viewer's respawn spec; the pane is not armed"
        );
        return;
    }
    if std::env::var_os(NATIVE_SPEC_ENV).is_some_and(|value| !value.is_empty()) {
        return;
    }
    let Some(pane) = std::env::var("TMUX_PANE").ok() else {
        return;
    };
    let remain = tmux_output(&["show-options", "-p", "-v", "-t", &pane, REMAIN_MARKER]);
    if remain.as_deref() != Some("1") {
        let effective = tmux_output(&[
            "show-options",
            "-p",
            "-v",
            "-A",
            "-t",
            &pane,
            "remain-on-exit",
        ]);
        if effective.as_deref() == Some("off") {
            tmux_ok(&["set-option", "-p", "-t", &pane, "remain-on-exit", "on"]);
            tmux_ok(&["set-option", "-p", "-t", &pane, REMAIN_MARKER, "1"]);
        }
    }
    if !tmux_ok(&["set-hook", "-p", "-t", &pane, "pane-died", &hook]) {
        tracing::info!(
            component = "ah-cli",
            operation = "viewer_respawn",
            "tmux refused the pane-died hook; a crashed viewer will not be respawned"
        );
    }
}

/// Disarm this viewer's pane before a clean exit: remove the spec and, in
/// tmux, the hook and the `remain-on-exit` arming set, so the pane ends as it
/// would have unarmed.
pub fn disarm(spec_file: &Path) {
    let _ = std::fs::remove_file(spec_file);
    if std::env::var_os(NATIVE_SPEC_ENV).is_some_and(|value| !value.is_empty()) {
        return;
    }
    let Some(pane) = std::env::var("TMUX_PANE").ok() else {
        return;
    };
    tmux_ok(&["set-hook", "-p", "-u", "-t", &pane, "pane-died"]);
    if tmux_output(&["show-options", "-p", "-v", "-t", &pane, REMAIN_MARKER]).as_deref()
        == Some("1")
    {
        tmux_ok(&["set-option", "-p", "-u", "-t", &pane, "remain-on-exit"]);
        tmux_ok(&["set-option", "-p", "-u", "-t", &pane, REMAIN_MARKER]);
    }
}

/// `ah session viewer-exited --spec <file> --pane <id>`: the tmux `pane-died`
/// hook. Respawns the pane in place through the `Multiplexer` trait's
/// `respawn_pane` when [`decide`] says so; closes it when the pane was kept only
/// by arming; otherwise leaves the dead pane as it is.
pub fn on_tmux_pane_died(spec_file: &Path, pane: &str) -> Result<()> {
    use ah_mux_core::Multiplexer as _;
    match decide_for(spec_file) {
        Decision::Respawn(spec) => {
            let command = respawn_command(&spec.launcher, spec_file)
                .context("the respawn spec's paths cannot be carried in a command")?;
            let mux = ah_mux::tmux::TmuxMultiplexer::for_current_client()
                .map_err(|error| anyhow::anyhow!("{error}"))?
                .context("the pane-died hook runs outside tmux")?;
            mux.respawn_pane(
                &pane.to_string(),
                &command,
                &ah_mux_core::CommandOptions {
                    cwd: None,
                    env: None,
                },
            )
            .map_err(|error| anyhow::anyhow!("respawning pane {pane}: {error}"))
        }
        Decision::Close => {
            if tmux_output(&["show-options", "-p", "-v", "-t", pane, REMAIN_MARKER]).as_deref()
                == Some("1")
            {
                tmux_ok(&["kill-pane", "-t", pane]);
            }
            let _ = std::fs::remove_file(spec_file);
            Ok(())
        }
        // The dead pane stays, with what the viewer printed; the spec, which
        // holds the viewer's environment, does not.
        Decision::GiveUp => {
            let _ = std::fs::remove_file(spec_file);
            Ok(())
        }
    }
}

/// The native multiplexer's [`ah_mux::ExitPolicy`] for a pane whose viewer
/// keeps its respawn spec at `spec_file` (the path the owner put in
/// [`NATIVE_SPEC_ENV`] when it spawned the viewer).
#[cfg(unix)]
pub fn native_exit_policy(spec_file: PathBuf) -> ah_mux::ExitPolicy {
    Box::new(move |_state| match decide_for(&spec_file) {
        Decision::Respawn(spec) => {
            respawn_command(&spec.launcher, &spec_file).map(|command| ah_mux::RespawnCommand {
                command,
                cwd: None,
                env: Vec::new(),
            })
        }
        Decision::Close | Decision::GiveUp => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(respawns: Vec<u64>) -> RespawnSpec {
        RespawnSpec {
            schema: RESPAWN_SPEC_SCHEMA,
            session_id: "s".into(),
            socket: PathBuf::from("/run/ah-sess/s/runner.sock"),
            launcher: PathBuf::from("/nix/store/abc-agent-harbor/bin/ah"),
            args: vec![
                "session".into(),
                "attach".into(),
                "--launched".into(),
                "s".into(),
            ],
            env: vec![(b"HOME".to_vec(), b"/home/u".to_vec())],
            respawns,
        }
    }

    /// A disarmed pane, or one whose session ended, closes; a crash with the
    /// session running respawns and is recorded; the fourth crash within the
    /// window gives up, and crashes older than the window do not count.
    #[test]
    fn decide_respawns_only_crashes_of_running_sessions_within_the_limit() {
        assert_eq!(decide(None, true, 100), Decision::Close);
        assert_eq!(decide(Some(spec(vec![])), false, 100), Decision::Close);
        match decide(Some(spec(vec![])), true, 100) {
            Decision::Respawn(next) => assert_eq!(next.respawns, vec![100]),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            decide(Some(spec(vec![90, 95, 99])), true, 100),
            Decision::GiveUp
        );
        match decide(Some(spec(vec![10, 95, 99])), true, 100) {
            Decision::Respawn(next) => assert_eq!(next.respawns, vec![95, 99, 100]),
            other => panic!("{other:?}"),
        }
    }

    /// The spec survives a write and a read, owner-only; a missing spec reads
    /// as none, and one of another layout is refused.
    #[test]
    fn respawn_spec_round_trips_privately() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("viewer-respawn-tmux-1-2.json");
        assert_eq!(RespawnSpec::read(&path).unwrap(), None);
        let written = spec(vec![5]);
        written.write(&path).unwrap();
        assert_eq!(RespawnSpec::read(&path).unwrap(), Some(written));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let mut other = spec(vec![]);
        other.schema = 99;
        std::fs::write(&path, serde_json::to_vec(&other).unwrap()).unwrap();
        assert!(RespawnSpec::read(&path).is_err());
    }

    /// The respawn command carries plain absolute paths only.
    #[test]
    fn respawn_command_refuses_paths_a_shell_would_read() {
        let launcher = Path::new("/nix/store/abc-ah/bin/ah");
        let spec_file = Path::new("/run/user/1/ah-sess/x/viewer-respawn-tmux-1-2.json");
        assert_eq!(
            respawn_command(launcher, spec_file).as_deref(),
            Some(
                "exec /nix/store/abc-ah/bin/ah session attach --respawned-viewer \
                 /run/user/1/ah-sess/x/viewer-respawn-tmux-1-2.json"
            )
        );
        assert_eq!(respawn_command(Path::new("/a b/ah"), spec_file), None);
        assert_eq!(respawn_command(Path::new("/a/$(x)/ah"), spec_file), None);
        assert_eq!(respawn_command(Path::new("relative/ah"), spec_file), None);
        assert_eq!(respawn_command(launcher, Path::new("/x/\"y")), None);
    }

    /// The spec records the viewer's environment without the session's
    /// command-trace variables.
    #[cfg(unix)]
    #[test]
    fn the_spec_records_no_session_variables() {
        let spec = RespawnSpec::for_this_viewer("s", Path::new("/x/runner.sock"), vec![]).unwrap();
        for (name, _) in &spec.env {
            let name = String::from_utf8_lossy(name);
            assert!(
                !ah_core::session_shim_environment::is_session_shim_variable(std::ffi::OsStr::new(
                    name.as_ref()
                )),
                "{name} recorded"
            );
        }
    }
}
