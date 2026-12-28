// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live-Upgrades LU-M4: an attach viewer moves to the current build in its
//! own process slot (`specs/Live-Upgrades.md` § Viewer Upgrades).
//!
//! The viewer (`ah session attach`, the `--launched` viewer of `ah <agent>`
//! included) compares its build with the host's **current build** about once a
//! second. When they differ it draws the "upgrading" placeholder, writes its
//! restart state to `viewer-restart-<pid>.json` in the session's run directory,
//! and runs the new build as `ah session attach --check-viewer <state file>`.
//! Only when that pre-flight answers `ready` within [`CHECK_BUDGET`] does it
//! `execve` the new build as `ah session attach --resume-viewer <state file>`:
//! the pid, the controlling terminal and the multiplexer's pane are unchanged,
//! so no multiplexer sees anything. A check that fails leaves the viewer on its
//! build, with the failure on its status row, and that build is not tried
//! again by this viewer.
//!
//! **Which build is current.** The activation store's current pointer
//! (`AH_ACTIVATION_STORE`, `current.json`), else the build the stable launcher
//! on `PATH` resolves to: the first `ah` reached through a link
//! (`~/.nix-profile/bin/ah`), which `home-switch` moves. A viewer knows its own
//! build by `AH_RUNTIME_ROOT`, which every installed launcher exports
//! (`nix/lib/agent-harbor-wrapper.nix`). A viewer without it runs straight from
//! a build tree (`target/debug/ah`) and never upgrades: it is not an installed
//! build, and the host's current build is not newer than it in any sense the
//! viewer can tell.
//!
//! **The environment of the new build.** The new build is started as its own
//! launcher would start it (`ah_server::current_build::CurrentBuild::launch_environment`),
//! and without any session's command-trace environment
//! (`ah_core::session_shim_environment`). The viewer cannot tell an older build
//! from a newer one (a rollback moves the pointer back), and an older `ah`
//! under a newer session's shim spins (§ Running an older build), so it never
//! passes them on. A viewer needs none of them: it reaches its session through
//! the session socket the state file names.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_passthrough_protocol::{FollowerToServer, ServerToFollower};
use ah_server::current_build::{ACTIVATION_STORE_ENV, CurrentBuild, RUNTIME_ROOT_ENV};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// How long the new build's `--check-viewer` may take to answer
/// (`specs/Live-Upgrades.md` § Failure).
pub const CHECK_BUDGET: Duration = Duration::from_secs(10);

/// How often a viewer compares its build with the current one. A comparison
/// reads one small file, so a second costs nothing measurable and keeps the
/// upgrade within a second or two of the activation.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// What `--check-viewer` prints when it could follow the session.
pub const READY: &str = "ready";

/// The version of [`RestartState`]'s layout. A build reads only the layouts it
/// knows, and the old viewer runs the new build's check on the file first, so
/// a new build that cannot read it is never `execve`d.
pub const RESTART_STATE_SCHEMA: u32 = 1;

/// What a viewer hands the build it restarts as (§ Restart in place, step 2).
///
/// The attach viewer keeps no scroll position and no follower cursor of its
/// own: it repaints from the runner's screen snapshot, which replaces both.
/// What it does carry is how it reached the session and the duties it owes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartState {
    pub schema: u32,
    pub session_id: String,
    /// The session socket the viewer follows (the runner's `runner.sock`).
    pub socket: PathBuf,
    /// The `--launched` duty and, with it, the exit-status duty: the viewer
    /// exits with the agent's status when the session ends.
    pub launched: bool,
    /// The viewer's mode: watching without typing.
    pub read_only: bool,
    /// The `--backlog` the viewer was started with.
    pub backlog: Option<String>,
    /// The terminal mode the user's shell had before any viewer made the
    /// terminal raw (a `termios`, as bytes), for the viewer that exits last to
    /// restore. The terminal stays raw across the `execve`: in cooked mode the
    /// keys typed meanwhile would echo over the placeholder, and a Ctrl-C meant
    /// for the agent would kill the new viewer. `None` without a terminal.
    #[serde(default)]
    pub terminal: Option<Vec<u8>>,
}

/// The terminal mode to restore when this viewer exits, when it is not the one
/// it found: a resumed viewer finds the terminal already raw
/// ([`RestartState::terminal`]).
static TERMINAL_ON_EXIT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();

/// Record the mode a resumed viewer restores on exit.
pub fn restore_terminal_on_exit(mode: Vec<u8>) {
    let _ = TERMINAL_ON_EXIT.set(mode);
}

/// Leave raw mode: back to the mode recorded by [`restore_terminal_on_exit`]
/// when there is one, else to the mode crossterm saved when it entered raw
/// mode.
pub fn leave_raw_mode() {
    #[cfg(unix)]
    if let Some(mode) = TERMINAL_ON_EXIT.get() {
        if set_terminal_mode(mode) {
            return;
        }
    }
    let _ = crossterm::terminal::disable_raw_mode();
}

/// The user's terminal mode, for [`RestartState::terminal`]: the one recorded
/// for this viewer, else the one crossterm saved (read by leaving raw mode for
/// an instant and entering it again). `None` when the terminal is not raw.
#[cfg(unix)]
pub fn user_terminal_mode() -> Option<Vec<u8>> {
    if let Some(mode) = TERMINAL_ON_EXIT.get() {
        return Some(mode.clone());
    }
    if !crossterm::terminal::is_raw_mode_enabled().unwrap_or(false) {
        return None;
    }
    crossterm::terminal::disable_raw_mode().ok()?;
    let mode = terminal_mode();
    let _ = crossterm::terminal::enable_raw_mode();
    mode
}

#[cfg(not(unix))]
pub fn user_terminal_mode() -> Option<Vec<u8>> {
    None
}

/// The current mode of the terminal on standard input, as `termios` bytes.
#[cfg(unix)]
fn terminal_mode() -> Option<Vec<u8>> {
    // SAFETY: tcgetattr fills the zeroed termios it is given.
    let mut mode: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut mode) } != 0 {
        return None;
    }
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (&mode as *const libc::termios).cast::<u8>(),
            std::mem::size_of::<libc::termios>(),
        )
    };
    Some(bytes.to_vec())
}

/// Set the terminal on standard input to `mode` (`termios` bytes of this
/// platform's layout; anything else is refused).
#[cfg(unix)]
fn set_terminal_mode(mode: &[u8]) -> bool {
    if mode.len() != std::mem::size_of::<libc::termios>() {
        return false;
    }
    // SAFETY: `mode` holds exactly one termios, copied byte for byte into an
    // aligned value of that type.
    let mut termios: libc::termios = unsafe { std::mem::zeroed() };
    unsafe {
        std::ptr::copy_nonoverlapping(
            mode.as_ptr(),
            (&mut termios as *mut libc::termios).cast::<u8>(),
            mode.len(),
        );
        libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &termios) == 0
    }
}

impl RestartState {
    /// The state file of the viewer `pid` in the session's run directory
    /// `session_dir` (`viewer-restart-<pid>.json`: one per viewer, since a
    /// session may have several).
    pub fn path(session_dir: &Path, pid: u32) -> PathBuf {
        session_dir.join(format!("viewer-restart-{pid}.json"))
    }

    /// Write the state to `path`, owner-only and exclusively: a leftover of an
    /// earlier process that had this pid is removed first, and the file is
    /// then created anew, so a link planted at the path is never followed.
    pub fn write(&self, path: &Path) -> Result<()> {
        use std::io::Write;
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("removing {}", path.display()));
            }
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file =
            options.open(path).with_context(|| format!("creating {}", path.display()))?;
        file.write_all(&serde_json::to_vec(self)?)
            .and_then(|()| file.sync_all())
            .with_context(|| format!("writing {}", path.display()))
    }

    /// Read the state a viewer wrote to `path`.
    pub fn read(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let state: Self = serde_json::from_slice(&bytes)
            .with_context(|| format!("parsing {}", path.display()))?;
        if state.schema != RESTART_STATE_SCHEMA {
            bail!(
                "{} has layout {}, this build reads layout {RESTART_STATE_SCHEMA}",
                path.display(),
                state.schema
            );
        }
        Ok(state)
    }
}

/// What one viewer needs to upgrade itself in place: the state it hands the
/// new build, the file it writes it to, the build it runs, and the title its
/// placeholder shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewerUpgrade {
    pub state: RestartState,
    pub state_file: PathBuf,
    pub own_root: PathBuf,
    pub title: String,
}

impl ViewerUpgrade {
    /// The upgrade context of this process as a viewer of `session_id` through
    /// the local session socket `socket` in the session's run directory; `None`
    /// for a viewer that does not run from an installed build (module docs), or
    /// whose socket has no directory.
    pub fn for_local_attach(
        session_id: &str,
        socket: &Path,
        launched: bool,
        read_only: bool,
        backlog: Option<String>,
    ) -> Option<Self> {
        if cfg!(not(unix)) {
            return None;
        }
        let own_root = own_runtime_root()?;
        let state_file = RestartState::path(socket.parent()?, std::process::id());
        Some(Self {
            state: RestartState {
                schema: RESTART_STATE_SCHEMA,
                session_id: session_id.to_string(),
                socket: socket.to_path_buf(),
                launched,
                read_only,
                backlog,
                terminal: None,
            },
            state_file,
            own_root,
            title: format!("Agent Harbor session {session_id}"),
        })
    }
}

/// The build a viewer should move to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeTarget {
    build: CurrentBuild,
    launcher: PathBuf,
}

impl UpgradeTarget {
    /// The build's canonical runtime root.
    pub fn root(&self) -> &Path {
        self.build.root()
    }

    /// The build's version, as the placeholder and the status row name it.
    pub fn version(&self) -> String {
        self.build.version()
    }

    /// The build's `ah` launcher.
    pub fn launcher(&self) -> &Path {
        &self.launcher
    }

    /// The environment the new build runs with: its launcher's, without any
    /// session's command-trace environment (module docs).
    pub fn environment(&self) -> Vec<(OsString, OsString)> {
        let mut env = self.build.launch_environment(&[]).unwrap_or_default();
        env.retain(|(name, _)| !ah_core::session_shim_environment::is_session_shim_variable(name));
        env
    }
}

/// The runtime root this process runs from, as its launcher exported it
/// (`AH_RUNTIME_ROOT`), canonical; `None` for a process started from a build
/// tree rather than an installed launcher.
pub fn own_runtime_root() -> Option<PathBuf> {
    std::env::var_os(RUNTIME_ROOT_ENV)
        .filter(|value| !value.is_empty())
        .and_then(|value| PathBuf::from(value).canonicalize().ok())
}

/// The host's current build as this process's environment names it: the
/// activation store's pointer, else the stable launcher on `PATH`. `None`
/// when neither names one, or the store's pointer cannot be read (a viewer
/// then stays where it is rather than guess).
pub fn current_build() -> Option<CurrentBuild> {
    if let Some(store) = std::env::var_os(ACTIVATION_STORE_ENV).filter(|value| !value.is_empty()) {
        match CurrentBuild::read_store(Path::new(&store)) {
            Ok(Some(build)) => return Some(build),
            Ok(None) => {}
            Err(reason) => {
                tracing::debug!(
                    component = "ah-cli",
                    operation = "viewer_upgrade",
                    reason = %reason,
                    "the current pointer cannot be read; the viewer stays on its build"
                );
                return None;
            }
        }
    }
    stable_launcher_build(&std::env::var_os("PATH").unwrap_or_default())
}

/// The build the stable launcher on the `PATH` value `path` resolves to: the
/// first `ah` whose directory is reached through a link (its canonical path is
/// not itself, as `~/.nix-profile/bin` is not), resolved to the runtime root it
/// lies in (`<root>/bin/ah`). A fixed directory (a store path a launcher
/// prepended for itself) pins one build and is passed over.
pub fn stable_launcher_build(path: &OsStr) -> Option<CurrentBuild> {
    std::env::split_paths(path).find_map(|dir| {
        if !dir.is_absolute() {
            return None;
        }
        let ah = dir.join(if cfg!(windows) { "ah.exe" } else { "ah" });
        if !ah.is_file() || dir.canonicalize().is_ok_and(|real| real == dir) {
            return None;
        }
        let real = ah.canonicalize().ok()?;
        CurrentBuild::from_root(real.parent()?.parent()?)
    })
}

/// The upgrade a viewer running from `own_root` owes, given the host's
/// `current` build: none when it already runs it, or the current build has no
/// launcher to run.
pub fn pending_upgrade(own_root: &Path, current: Option<CurrentBuild>) -> Option<UpgradeTarget> {
    let build = current?;
    if build.root() == own_root || build.is_runtime_root(own_root) {
        return None;
    }
    let launcher = build.launcher()?;
    Some(UpgradeTarget { build, launcher })
}

/// An `execve` prepared in full beforehand and made through the kernel, not
/// through libc.
///
/// A session's command-trace shim, preloaded into this process when the viewer
/// runs inside a session, hooks libc's `execve`, `execvp`, `posix_spawn` and
/// their kin and puts itself back into the environment of whatever they start
/// (stackable-hooks auto-propagation, `crates/stackable-hooks/src/auto_propagation.rs`),
/// whatever environment the caller passed. Withholding the session's variables
/// (§ Running an older build) therefore holds only for an `execve` system call
/// the shim cannot see. Everything is allocated before [`Self::exec`], which
/// only makes the call, so it may run between `fork` and `exec` in a child.
#[cfg(target_os = "linux")]
pub struct RawExec {
    program: std::ffi::CString,
    _args: Vec<std::ffi::CString>,
    _env: Vec<std::ffi::CString>,
    argv: Vec<*const libc::c_char>,
    envp: Vec<*const libc::c_char>,
}

// The pointers point into the owned `CString`s, which never move or change.
#[cfg(target_os = "linux")]
unsafe impl Send for RawExec {}
#[cfg(target_os = "linux")]
unsafe impl Sync for RawExec {}

#[cfg(target_os = "linux")]
impl RawExec {
    /// `program` with `args` (`argv[0]` is `program`) and exactly `env`.
    pub fn new(program: &Path, args: &[&OsStr], env: &[(OsString, OsString)]) -> Result<Self> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c = |bytes: &[u8]| CString::new(bytes).context("a NUL byte in an exec argument");
        let program = c(program.as_os_str().as_bytes())?;
        let mut args_c = vec![program.clone()];
        for arg in args {
            args_c.push(c(arg.as_bytes())?);
        }
        let mut env_c = Vec::with_capacity(env.len());
        for (name, value) in env {
            let mut entry = name.as_bytes().to_vec();
            entry.push(b'=');
            entry.extend_from_slice(value.as_bytes());
            env_c.push(c(&entry)?);
        }
        let terminated = |strings: &[CString]| {
            strings
                .iter()
                .map(|s| s.as_ptr())
                .chain(std::iter::once(std::ptr::null()))
                .collect::<Vec<_>>()
        };
        Ok(Self {
            argv: terminated(&args_c),
            envp: terminated(&env_c),
            program,
            _args: args_c,
            _env: env_c,
        })
    }

    /// Replace this process. Returns only when the call failed, with its
    /// error. Async-signal-safe: it allocates nothing.
    pub fn exec(&self) -> std::io::Error {
        // SAFETY: every pointer names a NUL-terminated string owned by `self`,
        // and both arrays end with a null pointer, as execve(2) requires.
        unsafe {
            libc::syscall(
                libc::SYS_execve,
                self.program.as_ptr(),
                self.argv.as_ptr(),
                self.envp.as_ptr(),
            );
        }
        std::io::Error::last_os_error()
    }
}

/// Run `target` as `ah session attach --check-viewer <state_file>` and wait up
/// to `budget` for it to answer [`READY`] (§ Failure). The error is the reason,
/// for the status row. A check that runs out of time is killed.
pub async fn check_new_build(
    target: &UpgradeTarget,
    state_file: &Path,
    budget: Duration,
) -> std::result::Result<(), String> {
    let mut command = tokio::process::Command::new(target.launcher());
    command
        .args(["session", "attach", "--check-viewer"])
        .arg(state_file)
        .env_clear()
        .envs(target.environment())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // Past any command-trace shim of the session this viewer runs in (see
    // `RawExec`): the child replaces itself before libc's exec can be hooked.
    #[cfg(target_os = "linux")]
    {
        let args: Vec<&OsStr> = ["session", "attach", "--check-viewer"]
            .iter()
            .map(OsStr::new)
            .chain(std::iter::once(state_file.as_os_str()))
            .collect();
        let raw = RawExec::new(target.launcher(), &args, &target.environment())
            .map_err(|error| format!("it could not be run: {error:#}"))?;
        // SAFETY: the closure only makes the prepared system call.
        unsafe {
            command.pre_exec(move || Err(raw.exec()));
        }
    }
    let child = command.spawn().map_err(|error| format!("it did not start: {error}"))?;
    match tokio::time::timeout(budget, child.wait_with_output()).await {
        Err(_) => Err(format!(
            "its check did not answer within {} s",
            budget.as_secs()
        )),
        Ok(Err(error)) => Err(format!("its check failed: {error}")),
        Ok(Ok(output)) => {
            let ready =
                String::from_utf8_lossy(&output.stdout).lines().any(|line| line.trim() == READY);
            if output.status.success() && ready {
                return Ok(());
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            let said = stderr.lines().rev().find(|line| !line.trim().is_empty());
            Err(match said {
                Some(line) => format!("its check failed ({}): {}", output.status, line.trim()),
                None => format!("its check failed ({})", output.status),
            })
        }
    }
}

/// Replace this process with `target` as
/// `ah session attach --resume-viewer <state_file>` (§ Restart in place, step
/// 2). Returns only when the `execve` failed, with its error.
#[cfg(target_os = "linux")]
pub fn exec_new_build(target: &UpgradeTarget, state_file: &Path) -> std::io::Error {
    let args: Vec<&OsStr> = ["session", "attach", "--resume-viewer"]
        .iter()
        .map(OsStr::new)
        .chain(std::iter::once(state_file.as_os_str()))
        .collect();
    match RawExec::new(target.launcher(), &args, &target.environment()) {
        Ok(raw) => raw.exec(),
        Err(error) => std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{error:#}")),
    }
}

/// [`exec_new_build`] where no raw `execve` is made (macOS): libc's exec, so a
/// command-trace shim of the session this viewer runs in may follow it.
#[cfg(all(unix, not(target_os = "linux")))]
pub fn exec_new_build(target: &UpgradeTarget, state_file: &Path) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    std::process::Command::new(target.launcher())
        .args(["session", "attach", "--resume-viewer"])
        .arg(state_file)
        .env_clear()
        .envs(target.environment())
        .exec()
}

/// `ah session attach --check-viewer <state_file>`, run by the old viewer in
/// the new build: read the state, follow the session it names as an ordinary
/// follower (it takes no duty and sends no size), and answer [`READY`] once the
/// session's first frame arrives. Every step is bounded by [`CHECK_BUDGET`], so
/// a check never outlives the old viewer's patience by much.
#[allow(clippy::disallowed_methods)] // `ready` is the command's output.
pub async fn answer_check(state_file: &Path) -> Result<()> {
    let state = RestartState::read(state_file)?;
    let mut stream = tokio::time::timeout(
        CHECK_BUDGET,
        crate::session_attach_terminal::connect_local(&state.socket),
    )
    .await
    .context("connecting to the session socket timed out")??;
    FollowerToServer::RequestScreenBacklog
        .write_to(&mut stream)
        .await
        .context("asking the session for its screen")?;
    // Ready means the session is live: its screen (or the backlog floor that
    // precedes it) arrives. A session that answers only with its exit status
    // has ended, and a viewer resumed on it could follow nothing.
    let live = tokio::time::timeout(CHECK_BUDGET, async {
        loop {
            match ServerToFollower::read_from(&mut stream).await? {
                ServerToFollower::PtyData(_) | ServerToFollower::BacklogFloor { .. } => {
                    return Ok::<bool, anyhow::Error>(true);
                }
                ServerToFollower::ExitCode(_) | ServerToFollower::ExitStatus(_) => {
                    return Ok(false);
                }
                _ => {}
            }
        }
    })
    .await
    .context("the session sent nothing")?
    .context("reading the session's first frame")?;
    if !live {
        bail!("the session has ended");
    }
    println!("{READY}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A runtime root with a `bin/ah` launcher, under `base`.
    fn install(base: &Path, name: &str) -> PathBuf {
        let root = base.join(name);
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin").join("ah"), "#!/bin/sh\n").unwrap();
        root.canonicalize().unwrap()
    }

    /// The state survives a write and a read, owner-only, and a leftover at
    /// the path is replaced rather than appended to or followed.
    #[test]
    fn restart_state_round_trips_privately() {
        let dir = tempfile::tempdir().unwrap();
        let path = RestartState::path(dir.path(), 4242);
        assert!(path.ends_with("viewer-restart-4242.json"));
        std::fs::write(&path, "leftover").unwrap();
        let state = RestartState {
            schema: RESTART_STATE_SCHEMA,
            session_id: "s-1".into(),
            socket: dir.path().join("runner.sock"),
            launched: true,
            read_only: false,
            backlog: Some("screen".into()),
            terminal: Some(vec![1, 2, 3]),
        };
        state.write(&path).unwrap();
        assert_eq!(RestartState::read(&path).unwrap(), state);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    /// A link at the state path is removed, not written through.
    #[cfg(unix)]
    #[test]
    fn restart_state_never_writes_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere");
        std::fs::write(&target, "keep").unwrap();
        let path = RestartState::path(dir.path(), 7);
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let state = RestartState {
            schema: RESTART_STATE_SCHEMA,
            session_id: "s".into(),
            socket: PathBuf::from("/x"),
            launched: false,
            read_only: true,
            backlog: None,
            terminal: None,
        };
        state.write(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
        assert!(!std::fs::symlink_metadata(&path).unwrap().file_type().is_symlink());
    }

    /// A layout this build does not know is refused, so the old viewer's check
    /// fails and it never `execve`s a build that cannot resume.
    #[test]
    fn restart_state_of_another_layout_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        std::fs::write(
            &path,
            r#"{"schema":99,"session_id":"s","socket":"/x","launched":false,"read_only":false,"backlog":null}"#,
        )
        .unwrap();
        let error = RestartState::read(&path).unwrap_err().to_string();
        assert!(error.contains("layout 99"), "{error}");
    }

    /// A viewer on the current build owes nothing; one on another build owes
    /// the move to the current one, through its launcher; a current build
    /// without a launcher cannot be moved to.
    #[test]
    fn pending_upgrade_compares_runtime_roots() {
        let dir = tempfile::tempdir().unwrap();
        let old = install(dir.path(), "old");
        let new = install(dir.path(), "new");
        let current = CurrentBuild::from_root(&new);
        assert_eq!(pending_upgrade(&new, current.clone()), None);
        let target = pending_upgrade(&old, current).expect("an upgrade");
        assert_eq!(target.root(), new);
        assert_eq!(target.launcher(), new.join("bin").join("ah"));
        assert_eq!(target.version(), "new");
        assert_eq!(pending_upgrade(&old, None), None);
        let bare = dir.path().join("bare");
        std::fs::create_dir_all(&bare).unwrap();
        assert_eq!(pending_upgrade(&old, CurrentBuild::from_root(&bare)), None);
    }

    /// The stable launcher is the first `ah` reached through a link; a fixed
    /// directory (a store path a launcher prepended) is passed over.
    #[cfg(unix)]
    #[test]
    fn stable_launcher_is_the_first_ah_reached_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let pinned = install(dir.path(), "pinned");
        let current = install(dir.path(), "current");
        let profile = dir.path().canonicalize().unwrap().join("profile");
        std::os::unix::fs::symlink(current.join("bin"), &profile).unwrap();
        let path = std::env::join_paths([pinned.join("bin"), profile.clone()]).unwrap();
        let build = stable_launcher_build(&path).expect("a stable launcher");
        assert_eq!(build.root(), current);
        let only_fixed = std::env::join_paths([pinned.join("bin")]).unwrap();
        assert_eq!(stable_launcher_build(&only_fixed), None);
    }

    /// The new build runs without the session's command-trace environment,
    /// with its own runtime root and launcher (`AH_RUNTIME_ROOT`, `AH_BIN`).
    #[test]
    fn the_new_build_runs_outside_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let new = install(dir.path(), "new");
        let target = pending_upgrade(Path::new("/elsewhere"), CurrentBuild::from_root(&new))
            .expect("an upgrade");
        let env = target.environment();
        for (name, _) in &env {
            assert!(
                !ah_core::session_shim_environment::is_session_shim_variable(name),
                "{name:?} leaked"
            );
        }
        let value = |key: &str| {
            env.iter().find(|(name, _)| name == key).map(|(_, value)| PathBuf::from(value))
        };
        assert_eq!(value("AH_RUNTIME_ROOT"), Some(new.clone()));
        assert_eq!(value("AH_BIN"), Some(new.join("bin").join("ah")));
    }

    /// A check that answers `ready` passes; one that fails says why; one that
    /// hangs is cut off at the budget.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_check_passes_only_on_ready_within_the_budget() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state.json");
        let run = |name: &str, body: &str| {
            let root = install(dir.path(), name);
            let launcher = root.join("bin").join("ah");
            std::fs::write(&launcher, format!("#!/bin/sh\n{body}\n")).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
            pending_upgrade(Path::new("/elsewhere"), CurrentBuild::from_root(&root)).unwrap()
        };
        let good = run("good", "echo ready");
        assert_eq!(check_new_build(&good, &state, CHECK_BUDGET).await, Ok(()));
        let bad = run("bad", "echo 'no such flag' >&2; exit 2");
        let reason = check_new_build(&bad, &state, CHECK_BUDGET).await.unwrap_err();
        assert!(reason.contains("no such flag"), "{reason}");
        let silent = run("silent", "exit 0");
        assert!(check_new_build(&silent, &state, CHECK_BUDGET).await.is_err());
        let hung = run("hung", "exec sleep 30");
        let started = std::time::Instant::now();
        let reason = check_new_build(&hung, &state, Duration::from_millis(300)).await.unwrap_err();
        assert!(reason.contains("did not answer"), "{reason}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
