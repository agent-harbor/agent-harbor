// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Detached child-process spawn primitive (Unix `setsid()` + null stdio), and
//! the [`DetachedChild`] handle that reaps the child when it is dropped; and
//! [`spawn_in_user_unit`], which starts a child as a transient systemd user
//! service of its own instead.

use std::ffi::{OsStr, OsString};
use std::path::Path;

use anyhow::{Context, Result};

/// Where a detached child's standard output and error are pointed.
///
/// Split out of [`spawn_detached`] so a launcher that is **not** a daemon can
/// reuse the same detachment primitive. The distinction matters: a daemon's
/// only diagnostic channel is the log file it was told to write, so its stdout
/// is `/dev/null` by design; a detached `ah review` run prints its own
/// progress, its reviewers' verdicts and its collection failures on stdout and
/// stderr, and sending those to `/dev/null` would make a run that fails during
/// setup fail silently — which is the one failure mode a detached launch must
/// not have.
#[derive(Debug, Clone)]
pub enum DetachedOutput {
    /// stdout to the null device; stderr to the `--log-file <path>` named in
    /// `args`, if any, and to the null device otherwise. This is the daemon
    /// convention and the behaviour [`spawn_detached`] has always had.
    DaemonLogFile,
    /// Both stdout and stderr appended to this one file, which is created if it
    /// does not exist. For a detached launcher whose output is the answer.
    SharedFile(std::path::PathBuf),
}

impl DetachedOutput {
    /// The `(stdout, stderr)` pair this choice resolves to.
    ///
    /// `SharedFile` opens the path twice rather than duplicating one handle so
    /// the two streams are independent file descriptions, which is what keeps
    /// an interleaved write from truncating the other stream's buffered text.
    #[cfg(any(unix, windows))]
    fn stdio(&self, args: &[OsString]) -> Result<(std::process::Stdio, std::process::Stdio)> {
        match self {
            Self::DaemonLogFile => Ok((std::process::Stdio::null(), stderr_for_log_file(args)?)),
            Self::SharedFile(path) => Ok((append_to(path)?, append_to(path)?)),
        }
    }
}

/// Open `path` for appending, creating it and its parent directory if needed.
#[cfg(any(unix, windows))]
fn append_to(path: &std::path::Path) -> Result<std::process::Stdio> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating detached output parent {}", parent.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening detached output log {}", path.display()))?;
    Ok(std::process::Stdio::from(file))
}

/// A detached child process: the handle [`spawn_detached`] and
/// [`spawn_detached_with_output`] return.
///
/// `setsid()` detaches the child from the launcher's session, terminal and
/// process group, but not from the launcher itself: it stays the launcher's
/// child until the launcher exits, and on Unix a child that exits stays a
/// zombie until its parent waits for it. `std::process::Child` never waits on
/// drop, so a launcher that dropped the handle kept every daemon it ever
/// started as a zombie — one per failed start-up attempt, and one per healthy
/// daemon that exited later — for as long as it ran. A recorder retrying
/// against a daemon that could not start piled up tens of thousands of them
/// (`specs/Auto-Daemonization.md` § "Reaping the spawned daemon").
///
/// It is the shared [`ah_proc_contain::ReapOnDrop`], so reaping is the
/// default: dropping it hands a child that has not been reaped yet to a
/// dedicated thread that waits for it. Dropping it therefore neither kills the
/// child nor blocks the caller, and the child's life stays independent of the
/// launcher's: the thread only waits, and it dies with the launcher, whose exit
/// re-parents the child as before.
///
/// It dereferences to the [`std::process::Child`], so a caller that wants the
/// exit status itself (`try_wait`, `wait`) or the handle
/// ([`ah_ipc::ReadinessWaiter::watch_child`]) uses it as before; a child it has
/// already reaped is not handed to the thread. Once the handle is dropped the
/// thread owns the pid: a raw `waitpid` on it elsewhere in the process races
/// the thread and may find it already reaped (`ECHILD`).
///
/// A double fork, which would make the daemon a child of `init` instead, was
/// not taken: it would hand back the pid of the intermediate process rather
/// than the daemon's, and a detached `ah review` needs the real child to tell a
/// run that died at start-up from one that is running.
pub type DetachedChild = ah_proc_contain::ReapOnDrop;

/// Spawn a detached child with the daemon stdio convention.
///
/// Thin wrapper over [`spawn_detached_with_output`]; see [`DetachedOutput`].
pub fn spawn_detached(
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
) -> Result<DetachedChild> {
    spawn_detached_with_output(args, env, DetachedOutput::DaemonLogFile)
}

/// Spawn the detached child and hand back its [`DetachedChild`].
///
/// The handle is returned rather than dropped so the caller can arm
/// [`ah_ipc::ReadinessWaiter::watch_child`] with it: on Windows that process
/// handle is the only way a child that dies before signalling readiness can be
/// observed as an event instead of as an elapsed timeout. Callers that do not
/// need it may drop it immediately: dropping it neither kills the child nor
/// waits for it on the caller's thread, and on Unix it hands the child to a
/// reaper thread so that it does not stay a zombie once it exits (see
/// [`DetachedChild`]).
#[cfg(any(unix, windows))]
pub fn spawn_detached_with_output(
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    output: DetachedOutput,
) -> Result<DetachedChild> {
    spawn_detached_inner(args, env, output, InheritEnv::Yes)
}

/// [`spawn_detached`] with exactly `env` as the child's environment (still
/// without the recorder-scoped variables), inheriting nothing from this
/// process. For a spawn whose inherited environment belongs to another build
/// (`crate::current_build::CurrentBuild::daemon_spawn`).
#[cfg(any(unix, windows))]
pub fn spawn_detached_exact_env(
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
) -> Result<DetachedChild> {
    spawn_detached_inner(args, env, DetachedOutput::DaemonLogFile, InheritEnv::No)
}

/// Whether a detached child starts from this process's environment.
#[cfg(any(unix, windows))]
#[derive(Clone, Copy)]
enum InheritEnv {
    Yes,
    No,
}

#[cfg(unix)]
fn spawn_detached_inner(
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    output: DetachedOutput,
    inherit: InheritEnv,
) -> Result<DetachedChild> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let (stdout, stderr) = output.stdio(&args)?;
    let mut iter = args.into_iter();
    let program = iter
        .next()
        .context("spawn_detached requires at least the program path as the first arg")?;
    let mut cmd = Command::new(program);
    for arg in iter {
        cmd.arg(arg);
    }
    configure_detached_daemon_env(&mut cmd, env, inherit);
    cmd.stdin(Stdio::null()).stdout(stdout).stderr(stderr);

    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }

    cmd.spawn().map(DetachedChild::new).context("spawning detached daemon child")
}

/// See the Unix variant for why the [`DetachedChild`] is returned. Windows has
/// no zombie state, so dropping it only closes the process handle.
#[cfg(windows)]
fn spawn_detached_inner(
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    output: DetachedOutput,
    inherit: InheritEnv,
) -> Result<DetachedChild> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    // CreateProcessW flags. Mirror what the Unix path achieves with
    // `setsid()` + null stdio: detach the child from the parent's
    // console group so it survives the parent's exit, and give it its
    // own process group so Ctrl+C in the parent's console does not
    // reach it. Values are from Windows API documentation
    // (winbase.h); we hard-code them here to avoid pulling
    // `windows-sys` for two integer constants.
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const DETACHED_PROCESS: u32 = 0x0000_0008;

    let (stdout, stderr) = output.stdio(&args)?;
    let mut iter = args.into_iter();
    let program = iter
        .next()
        .context("spawn_detached requires at least the program path as the first arg")?;
    let mut cmd = Command::new(program);
    for arg in iter {
        cmd.arg(arg);
    }
    configure_detached_daemon_env(&mut cmd, env, inherit);
    cmd.stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);

    // Setting all three stdio slots to NUL is enough on Unix, where the
    // redirect closes fds 0/1/2 and every other descriptor is CLOEXEC. It is
    // NOT enough on Windows: `CreateProcessW` is called with
    // `bInheritHandles = TRUE` (std must, to hand the child its stdio), so
    // EVERY handle the parent holds with `HANDLE_FLAG_INHERIT` set is
    // duplicated into the child regardless of what STARTUPINFO says.
    //
    // When `ah` is launched with its output captured — `Command::output()`, a
    // shell pipeline, a CI runner — the parent's stdout and stderr ARE such
    // handles. The daemon then holds the read end open for its whole lifetime,
    // so the capturing caller blocks on EOF long after `ah` itself exited: the
    // command succeeds, produces its files, and still appears to hang. That is
    // what made the loop-mode E2E matrix time out on Windows while the same
    // command redirected to a file finished in seconds.
    //
    // Clearing the inherit flag for the duration of the spawn is the narrow
    // fix. It is restored immediately afterwards so later children of this
    // process (agent CLIs, node loop scripts) still inherit the console.
    with_std_handles_uninheritable(|| cmd.spawn())
        .map(DetachedChild::new)
        .context("spawning detached daemon child")
}

/// Serializes the clear/spawn/restore window below.
///
/// The flags being flipped are process-global, so two threads running this
/// concurrently would interleave as clear-A, clear-B, restore-A, restore-B —
/// and A's restore would hand B's `CreateProcessW` an inheritable pipe again,
/// resurrecting exactly the hang this is here to prevent. The critical section
/// is three handle-flag calls plus one `CreateProcessW`, so serializing it
/// costs nothing that matters; the race it removes is silent when it fires.
#[cfg(windows)]
static STD_HANDLE_INHERIT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Run `spawn` with this process's std handles temporarily non-inheritable.
///
/// Scoped to the spawn itself so nothing else loses console inheritance, and
/// serialized by [`STD_HANDLE_INHERIT_LOCK`] so a concurrent detached spawn on
/// another thread cannot restore the flag while this one is still spawning.
#[cfg(windows)]
fn with_std_handles_uninheritable<T>(spawn: impl FnOnce() -> T) -> T {
    use windows_sys::Win32::Foundation::{
        GetHandleInformation, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    // A poisoned lock must not turn into an unsynchronized flag flip: the
    // guarded state is a pair of Win32 flags this function always leaves
    // consistent, so recovering the guard is the correct handling.
    let _guard = STD_HANDLE_INHERIT_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

    let mut restore = Vec::with_capacity(3);
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: plain Win32 handle-flag queries on this process's own std
        // handles. Every failure path is treated as "leave it alone".
        unsafe {
            let handle = GetStdHandle(id);
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                continue;
            }
            let mut flags = 0u32;
            if GetHandleInformation(handle, &mut flags) == 0 {
                continue;
            }
            if flags & HANDLE_FLAG_INHERIT == 0 {
                continue;
            }
            if SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) != 0 {
                restore.push(handle);
            }
        }
    }

    let spawned = spawn();

    for handle in restore {
        // SAFETY: restoring a flag this function just cleared on a handle it
        // just validated.
        unsafe {
            SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
        }
    }

    spawned
}

#[cfg(not(any(unix, windows)))]
pub fn spawn_detached_with_output(
    _args: Vec<OsString>,
    _env: Vec<(OsString, OsString)>,
    _output: DetachedOutput,
) -> Result<DetachedChild> {
    anyhow::bail!("ah-daemon spawn_detached is not supported on this platform")
}

#[cfg(not(any(unix, windows)))]
pub fn spawn_detached_exact_env(
    _args: Vec<OsString>,
    _env: Vec<(OsString, OsString)>,
) -> Result<DetachedChild> {
    anyhow::bail!("ah-daemon spawn_detached is not supported on this platform")
}

/// The file a detached daemon spawned from `args` will have its stderr
/// redirected into, if any.
///
/// Exposed because the redirect makes that file the ONLY place a daemon which
/// dies during initialisation says why: its stdout and stdin are `/dev/null`
/// and the launcher never sees its output. A caller that reports such a death
/// therefore needs the same answer this module already computes, and must not
/// re-derive it from a second copy of the `--log-file` convention.
pub fn daemon_log_file_from_args(args: &[OsString]) -> Option<std::path::PathBuf> {
    args.windows(2).find_map(|window| {
        (window[0] == "--log-file").then(|| std::path::PathBuf::from(&window[1]))
    })
}

#[cfg(any(unix, windows))]
fn stderr_for_log_file(args: &[OsString]) -> Result<std::process::Stdio> {
    let Some(log_file) = daemon_log_file_from_args(args) else {
        return Ok(std::process::Stdio::null());
    };
    // Before the file is created: a test's daemon never shares the user's
    // own daemon log (`crate::primary_state_guard`).
    crate::primary_state_guard::check_log_file_under_test(&log_file).map_err(anyhow::Error::msg)?;
    if let Some(parent) = log_file.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating daemon log parent {}", parent.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_file)
        .with_context(|| format!("opening daemon stderr log {}", log_file.display()))?;
    Ok(std::process::Stdio::from(file))
}

#[cfg(any(unix, windows))]
fn configure_detached_daemon_env(
    cmd: &mut std::process::Command,
    env: Vec<(OsString, OsString)>,
    inherit: InheritEnv,
) {
    cmd.env_clear();
    let inherited: Vec<(OsString, OsString)> = match inherit {
        InheritEnv::Yes => std::env::vars_os().collect(),
        InheritEnv::No => Vec::new(),
    };
    cmd.envs(sanitized_detached_daemon_env(inherited, env));
}

#[cfg(any(unix, windows))]
fn sanitized_detached_daemon_env<I, J>(inherited: I, explicit: J) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
    J: IntoIterator<Item = (OsString, OsString)>,
{
    inherited
        .into_iter()
        .chain(explicit)
        .filter(|(key, _)| !is_recorder_scoped_env_key(key))
        .collect()
}

/// The daemon is outside every session: it inherits none of the variables a
/// session sets for its agent's processes (the one list,
/// [`ah_core::session_shim_environment`], which says why for each).
#[cfg(any(unix, windows))]
fn is_recorder_scoped_env_key(key: &OsStr) -> bool {
    ah_core::session_shim_environment::is_session_shim_variable(key)
}

/// Whether `name` is an environment name `systemd-run --setenv` accepts: ASCII
/// letters, digits and underscores, not starting with a digit
/// (<https://www.freedesktop.org/software/systemd/man/latest/environment.d.html>).
#[must_use]
pub fn is_valid_systemd_env_name(name: &OsString) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Write `env` as a systemd `EnvironmentFile`, readable only by this user.
///
/// A unit's environment goes through such a file, not onto the `systemd-run`
/// command line: a command line is visible in `/proc/<pid>/cmdline` to every
/// local user, and the unit's `Environment` property would then hold the
/// values in plain view (`specs/Live-Upgrades.md` § Who starts the runner,
/// rule 2).
///
/// Values are double-quoted with `\` and `"` escaped, which systemd's
/// environment-file parser reads back exactly. A non-UTF-8 name or value, and a
/// value with a line break, cannot be written this way and are left out, with a
/// debug line each.
///
/// # Errors
///
/// The file cannot be created exclusively with mode `0600`, or written.
pub fn write_systemd_environment_file(path: &Path, env: &[(OsString, OsString)]) -> Result<()> {
    use std::io::Write;
    let mut body = String::new();
    for (name, value) in env {
        if !is_valid_systemd_env_name(name) {
            tracing::debug!(
                component = "ah-server",
                operation = "user-unit-spawn",
                variable = %name.to_string_lossy(),
                "not passing an environment variable systemd cannot set on a unit"
            );
            continue;
        }
        let (Some(name), Some(value)) = (name.to_str(), value.to_str()) else {
            tracing::debug!(
                component = "ah-server",
                operation = "user-unit-spawn",
                variable = %name.to_string_lossy(),
                "not passing a non-UTF-8 environment variable to a unit"
            );
            continue;
        };
        // systemd keeps a `\n` in a quoted value as two characters, so a value
        // with a line break cannot be written here and is left out.
        if value.contains(['\n', '\r']) {
            tracing::debug!(
                component = "ah-server",
                operation = "user-unit-spawn",
                variable = %name,
                "not passing an environment variable with a line break to a unit"
            );
            continue;
        }
        let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
        body.push_str(&format!("{name}=\"{escaped}\"\n"));
    }
    // Remove any file a previous start left under the same name, so the mode
    // below applies to the new one.
    let _ = std::fs::remove_file(path);
    let mut file = create_owner_only_file(path).with_context(|| {
        format!(
            "failed to create the runner's environment file {}",
            path.display()
        )
    })?;
    // A file written only in part still holds secrets: it goes on failure.
    if let Err(error) = file.write_all(body.as_bytes()) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error).with_context(|| {
            format!(
                "failed to write the runner's environment file {}",
                path.display()
            )
        });
    }
    Ok(())
}

/// Create `path` exclusively (`O_EXCL`) with mode `0600`, so only this user can
/// read the secrets a runner's environment carries (`specs/Live-Upgrades.md`
/// § Who starts the runner, rule 2).
#[cfg(unix)]
fn create_owner_only_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}

/// Off Unix the file is refused, never written with the directory's inherited
/// ACL: nothing there would make it readable only by this user, and nothing
/// reads it. Its only reader is a systemd runner unit, which is never started
/// off Linux; the Windows runner is a track of its own
/// (`specs/Live-Upgrades.md` § Windows, LU-W1).
#[cfg(not(unix))]
fn create_owner_only_file(_path: &Path) -> std::io::Result<std::fs::File> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "a runner environment file readable only by this user is written only on unix; \
         the Windows runner is specified separately (specs/Live-Upgrades.md § Windows)",
    ))
}

/// A child to start as a transient systemd user service ([`spawn_in_user_unit`]).
#[derive(Debug, Clone)]
pub struct UserUnitSpawn<'a> {
    /// The unit's name, without `.service`.
    pub unit: &'a str,
    /// The program and its arguments.
    pub args: Vec<OsString>,
    /// The file its standard output and error are appended to.
    pub log: &'a Path,
    /// The directory it starts in.
    pub working_dir: &'a Path,
    /// Where its environment is written for the user manager to read. It is
    /// deleted before [`spawn_in_user_unit`] returns.
    pub env_file: &'a Path,
    /// Its environment: this process's, then these values over it
    /// (`UnitEnvironment::Inherited`), or exactly these
    /// (`UnitEnvironment::Exact`); either way without the session's variables
    /// and the service manager's own.
    pub environment: UnitEnvironment<'a>,
    /// Further unit properties, each `Name=value`
    /// (<https://www.freedesktop.org/software/systemd/man/latest/systemd.resource-control.html>):
    /// the daemon's memory limit.
    pub properties: &'a [String],
}

/// The environment [`spawn_in_user_unit`] gives the unit.
#[derive(Debug, Clone, Copy)]
pub enum UnitEnvironment<'a> {
    /// This process's environment with these values over it.
    Inherited(&'a [(OsString, OsString)]),
    /// Exactly these values: a spawn whose inherited environment belongs to
    /// another build (`crate::current_build::CurrentBuild::daemon_spawn`).
    Exact(&'a [(OsString, OsString)]),
}

/// The variables the service manager sets for each unit it starts
/// (<https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html#Environment%20Variables%20Set%20or%20Propagated%20by%20the%20Service%20Manager>).
///
/// A process hosted in a unit holds its own unit's. Passed on in an
/// `EnvironmentFile`, they would override the ones the manager sets for the new
/// unit, which would then name the old unit's invocation, journal stream and
/// notification socket.
#[cfg(unix)]
const SERVICE_MANAGER_UNIT_VARIABLES: &[&str] = &[
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "SYSTEMD_EXEC_PID",
    "MANAGERPID",
    "NOTIFY_SOCKET",
    "WATCHDOG_PID",
    "WATCHDOG_USEC",
    "LISTEN_PID",
    "LISTEN_FDS",
    "LISTEN_FDNAMES",
    "MEMORY_PRESSURE_WATCH",
    "MEMORY_PRESSURE_WRITE",
];

/// The environment a child started in a user unit gets from `inherited` (this
/// process's): what a [`spawn_detached_with_output`] child gets, less the
/// variables of the unit this process may be hosted in.
#[cfg(unix)]
fn user_unit_environment<I>(
    inherited: I,
    explicit: &[(OsString, OsString)],
) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    sanitized_detached_daemon_env(inherited, explicit.iter().cloned())
        .into_iter()
        .filter(|(name, _)| {
            !SERVICE_MANAGER_UNIT_VARIABLES.iter().any(|unit_variable| name == unit_variable)
        })
        .collect()
}

/// The `systemd-run` arguments that start `spawn`: a **service**, not a
/// `--scope` (which would leave the child this process's child), collected
/// once it ends whatever its status. `Type=exec` makes `systemd-run` return
/// only once the program has been executed, so the environment file has been
/// read by then
/// (<https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#Type=>).
#[cfg(unix)]
fn user_unit_command(spawn: &UserUnitSpawn<'_>) -> Vec<OsString> {
    let with = |option: &str, value: &OsStr| {
        let mut argument = OsString::from(option);
        argument.push(value);
        argument
    };
    let mut args: Vec<OsString> = ["--user", "--quiet", "--collect"].map(OsString::from).into();
    args.push(with("--unit=", OsStr::new(spawn.unit)));
    args.push(OsString::from("--property=Type=exec"));
    // The runner's cgroup subtree is its own: it creates the session cgroup
    // its agent runs in (specs/Agent-Session-Supervision.md §5;
    // `ah_proc_contain::linux::delegation`).
    args.push(OsString::from("--property=Delegate=yes"));
    args.push(with("--working-directory=", spawn.working_dir.as_os_str()));
    args.push(with(
        "--property=StandardOutput=append:",
        spawn.log.as_os_str(),
    ));
    args.push(with(
        "--property=StandardError=append:",
        spawn.log.as_os_str(),
    ));
    args.push(with(
        "--property=EnvironmentFile=",
        spawn.env_file.as_os_str(),
    ));
    for property in spawn.properties {
        args.push(OsString::from(format!("--property={property}")));
    }
    args.push(OsString::from("--"));
    args.extend(spawn.args.iter().map(|argument| escape_unit_argument(argument)));
    args
}

/// `argument` as the service manager must be given it to run it unchanged:
/// it expands `$NAME` and `${NAME}` in a unit's command line from the unit's
/// environment, and `$$` is its escape for one `$`
/// (<https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#Command%20lines>).
/// Unescaped, an argument such as a prompt naming `$HOME` reached the program
/// expanded, and a shell's `$$` reached it as `$` (systemd 260, 2026-11-25).
/// `systemd-run` sets the command over D-Bus, so `%` specifiers are not
/// expanded and need no escape.
fn escape_unit_argument(argument: &OsStr) -> OsString {
    let bytes = argument.as_encoded_bytes();
    if !bytes.contains(&b'$') {
        return argument.to_os_string();
    }
    let mut escaped = Vec::with_capacity(bytes.len() + 4);
    for &byte in bytes {
        if byte == b'$' {
            escaped.push(b'$');
        }
        escaped.push(byte);
    }
    // SAFETY: only ASCII `$` bytes were added, each next to an existing one,
    // so the result is valid in the same encoding as `argument`.
    unsafe { OsString::from_encoded_bytes_unchecked(escaped) }
}

/// Start `spawn` as a transient user service and return its main pid.
///
/// The user manager, not this process, is the child's parent, and the child's
/// cgroup is its unit's own. That is what a child of a process that is itself
/// hosted in a unit needs to outlive it: a plain child stays in that unit's
/// cgroup, and the manager stops everything in the cgroup when the unit's main
/// process exits (`KillMode=control-group`, the default:
/// <https://www.freedesktop.org/software/systemd/man/latest/systemd.kill.html>).
/// `specs/Live-Upgrades.md` § Who starts the runner, rule 1.
///
/// The child gets [`user_unit_environment`] through an owner-only environment
/// file ([`write_systemd_environment_file`]), deleted again before this
/// returns.
///
/// # Errors
///
/// The environment file cannot be written, `systemd-run` cannot start the
/// unit (its name is taken, no user manager answers), or the unit has no main
/// process once started (it ended at once).
#[cfg(unix)]
pub fn spawn_in_user_unit(spawn: &UserUnitSpawn<'_>) -> Result<u32> {
    let environment = match spawn.environment {
        UnitEnvironment::Inherited(explicit) => {
            user_unit_environment(std::env::vars_os(), explicit)
        }
        UnitEnvironment::Exact(explicit) => user_unit_environment(Vec::new(), explicit),
    };
    write_systemd_environment_file(spawn.env_file, &environment)?;
    let started = start_user_unit_with(spawn, &UnitTools::default());
    let _ = std::fs::remove_file(spawn.env_file);
    started
}

/// Stop the user unit `unit` (`systemctl --user stop <unit>.service`). Best
/// effort: a unit that already ended needs no stopping.
#[cfg(unix)]
pub fn stop_user_unit(unit: &str) {
    stop_user_unit_with(OsStr::new("systemctl"), unit);
}

/// [`stop_user_unit`] through `systemctl`.
#[cfg(unix)]
fn stop_user_unit_with(systemctl: &OsStr, unit: &str) {
    let _ = std::process::Command::new(systemctl)
        .args(["--user", "stop", "--quiet"])
        .arg(format!("{unit}.service"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// A unit `systemd-run` started whose program had already ended by the time
/// its main process was asked for: it started, and it ended at once. For a
/// daemon that is a death during initialisation like any other, which its
/// spawner respawns (`crate::daemon_placement`); other callers report it as
/// they report any failed start.
#[derive(Debug)]
pub struct UnitEndedAtStart {
    /// The unit's name, without `.service`.
    pub unit: String,
    /// Where its output went.
    pub log: std::path::PathBuf,
}

impl std::fmt::Display for UnitEndedAtStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the unit `{}` has no main process (it ended as it started); it was stopped, and \
             its output is in {}",
            self.unit,
            self.log.display()
        )
    }
}

impl std::error::Error for UnitEndedAtStart {}

/// Off Unix no unit is ever started.
#[cfg(not(unix))]
pub fn stop_user_unit(_unit: &str) {}

/// The programs [`spawn_in_user_unit`] runs, named so a test can stand in for
/// them.
#[cfg(unix)]
struct UnitTools<'a> {
    systemd_run: &'a OsStr,
    systemctl: &'a OsStr,
}

#[cfg(unix)]
impl Default for UnitTools<'_> {
    fn default() -> Self {
        Self {
            systemd_run: OsStr::new("systemd-run"),
            systemctl: OsStr::new("systemctl"),
        }
    }
}

/// Off Unix there is no systemd user manager to host a unit.
#[cfg(not(unix))]
pub fn spawn_in_user_unit(spawn: &UserUnitSpawn<'_>) -> Result<u32> {
    anyhow::bail!(
        "no systemd user manager can host the unit `{}` on this platform",
        spawn.unit
    )
}

/// [`spawn_in_user_unit`] once the environment file is written.
#[cfg(unix)]
fn start_user_unit_with(spawn: &UserUnitSpawn<'_>, tools: &UnitTools<'_>) -> Result<u32> {
    use ah_process_output::ReliableOutput as _;
    if let Some(parent) = spawn.log.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating the unit's log directory {}", parent.display()))?;
    }
    let output = std::process::Command::new(tools.systemd_run)
        .args(user_unit_command(spawn))
        .stdin(std::process::Stdio::null())
        .reliable_output()
        .context("failed to run systemd-run")?;
    if !output.status.success() {
        anyhow::bail!(
            "systemd-run could not start the unit `{}`: {}",
            spawn.unit,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    // From here the unit is started. Unless its main process is known, it is
    // stopped again before this fails: a caller that takes the failure for "no
    // runner started" (and starts a rollback runner) must not leave one running.
    let shown = std::process::Command::new(tools.systemctl)
        .args(["--user", "show", "--property=MainPID", "--value"])
        .arg(format!("{}.service", spawn.unit))
        .stdin(std::process::Stdio::null())
        .reliable_output();
    let main_pid = match &shown {
        Ok(shown) if shown.status.success() => String::from_utf8_lossy(&shown.stdout)
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|pid| *pid != 0),
        _ => None,
    };
    match main_pid {
        Some(pid) => Ok(pid),
        None => {
            stop_user_unit_with(tools.systemctl, spawn.unit);
            let why = match shown {
                Err(error) => format!("the user manager could not be asked for it: {error}"),
                Ok(shown) if !shown.status.success() => format!(
                    "`systemctl show` failed ({}): {}",
                    shown.status,
                    String::from_utf8_lossy(&shown.stderr).trim()
                ),
                Ok(_) => {
                    return Err(UnitEndedAtStart {
                        unit: spawn.unit.to_string(),
                        log: spawn.log.to_path_buf(),
                    }
                    .into());
                }
            };
            anyhow::bail!(
                "the unit `{}` has no main process ({why}); it was stopped, and its output is in {}",
                spawn.unit,
                spawn.log.display()
            )
        }
    }
}

#[cfg(all(test, unix))]
mod user_unit_tests {
    //! Stand-ins, and why each is allowed here: `systemd-run` and `systemctl`
    //! are scripts a test writes that log their arguments, because the
    //! failure under test (the user manager starts the unit and then cannot
    //! name its main process) cannot be produced on demand with a real
    //! manager, and a real unit would be started on the host.
    use super::{
        UnitEnvironment, UnitTools, UserUnitSpawn, escape_unit_argument, start_user_unit_with,
        user_unit_command, user_unit_environment,
    };
    use std::ffi::OsStr;
    use std::ffi::OsString;
    use std::path::Path;

    /// An executable shell script at `path`.
    fn script(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("the script");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .expect("make it executable");
    }

    /// When the user manager started the unit but its main process cannot be
    /// read (`systemctl show` fails, or names none), the unit is stopped before
    /// the start fails, so no runner is left behind a failure the caller
    /// answers by starting another.
    #[test]
    fn a_started_unit_whose_main_process_is_not_known_is_stopped() {
        for show in ["echo 0", "exit 1"] {
            let dir = tempfile::tempdir().expect("tempdir");
            let calls = dir.path().join("calls.log");
            let systemd_run = dir.path().join("systemd-run");
            let systemctl = dir.path().join("systemctl");
            script(
                &systemd_run,
                &format!("echo \"run $*\" >> {}", calls.display()),
            );
            script(
                &systemctl,
                &format!(
                    "echo \"ctl $*\" >> {}\ncase \"$*\" in *show*) {show};; esac",
                    calls.display()
                ),
            );
            let spawn = UserUnitSpawn {
                unit: "ah-runner-sess-9-2",
                args: vec![OsString::from("/bin/ah")],
                log: &dir.path().join("r.log"),
                working_dir: dir.path(),
                env_file: &dir.path().join("r.env"),
                environment: UnitEnvironment::Inherited(&[]),
                properties: &[],
            };
            let tools = UnitTools {
                systemd_run: systemd_run.as_os_str(),
                systemctl: systemctl.as_os_str(),
            };
            let error = start_user_unit_with(&spawn, &tools).expect_err("no main process");
            assert!(
                format!("{error:#}").contains("was stopped"),
                "{show}: {error:#}"
            );
            let log = std::fs::read_to_string(&calls).expect("the calls");
            assert!(
                log.lines()
                    .any(|line| line == "ctl --user stop --quiet ah-runner-sess-9-2.service"),
                "{show}: the unit is stopped: {log}"
            );
        }
    }

    fn os_pair(key: &str, value: &str) -> (OsString, OsString) {
        (OsString::from(key), OsString::from(value))
    }

    /// The child is a service of its own, collected when it ends, started only
    /// once its program runs, with its environment from the file and nothing of
    /// it on the command line.
    #[test]
    fn a_user_unit_is_a_service_whose_environment_comes_from_its_file() {
        let spawn = UserUnitSpawn {
            unit: "ah-runner-sess-9-2",
            args: vec![OsString::from("/bin/ah"), OsString::from("agent")],
            log: Path::new("/run/r.log"),
            working_dir: Path::new("/w"),
            env_file: Path::new("/run/r.env"),
            environment: UnitEnvironment::Inherited(&[]),
            properties: &[],
        };
        let args: Vec<String> = user_unit_command(&spawn)
            .into_iter()
            .map(|argument| argument.into_string().unwrap())
            .collect();
        assert_eq!(
            args,
            [
                "--user",
                "--quiet",
                "--collect",
                "--unit=ah-runner-sess-9-2",
                "--property=Type=exec",
                "--property=Delegate=yes",
                "--working-directory=/w",
                "--property=StandardOutput=append:/run/r.log",
                "--property=StandardError=append:/run/r.log",
                "--property=EnvironmentFile=/run/r.env",
                "--",
                "/bin/ah",
                "agent",
            ]
        );
    }

    /// Unit properties follow the environment file, and explicit values come
    /// after the inherited ones, so a value the spawner sets wins in the file.
    #[test]
    fn a_user_unit_takes_properties_and_explicit_values() {
        let properties = [
            "MemoryMax=2684354560".to_string(),
            "MemorySwapMax=0".to_string(),
        ];
        let spawn = UserUnitSpawn {
            unit: "ah-daemon-x-1",
            args: vec![OsString::from("/bin/ah")],
            log: Path::new("/run/d.log"),
            working_dir: Path::new("/w"),
            env_file: Path::new("/run/d.env"),
            environment: UnitEnvironment::Inherited(&[]),
            properties: &properties,
        };
        let args: Vec<String> = user_unit_command(&spawn)
            .into_iter()
            .map(|argument| argument.into_string().unwrap())
            .collect();
        let at = |needle: &str| args.iter().position(|a| a == needle).expect(needle);
        assert!(
            at("--property=EnvironmentFile=/run/d.env") < at("--property=MemoryMax=2684354560")
        );
        assert!(at("--property=MemorySwapMax=0") < at("--"));
        assert_eq!(
            escape_unit_argument(OsStr::new("echo $$ ${HOME} $X")),
            OsString::from("echo $$$$ $${HOME} $$X")
        );
        assert_eq!(
            escape_unit_argument(OsStr::new("%h no dollar")),
            OsString::from("%h no dollar")
        );
        let env = user_unit_environment(
            [
                os_pair("AH_MEMORY_CAP_DAEMON", "50%"),
                os_pair("PATH", "/bin"),
            ],
            &[os_pair("AH_MEMORY_CAP_DAEMON", "2147483648")],
        );
        assert_eq!(
            env.last(),
            Some(&os_pair("AH_MEMORY_CAP_DAEMON", "2147483648"))
        );
    }

    /// A child started from a process hosted in a unit gets none of that
    /// unit's own variables (the manager sets the new unit's), and none of the
    /// recorder-scoped ones a detached child is never given; the rest passes.
    #[test]
    fn a_user_unit_gets_none_of_the_hosting_units_variables() {
        let env = user_unit_environment(
            [
                os_pair("PATH", "/bin"),
                os_pair("ANTHROPIC_API_KEY", "k"),
                os_pair("INVOCATION_ID", "old"),
                os_pair("JOURNAL_STREAM", "8:9"),
                os_pair("SYSTEMD_EXEC_PID", "12"),
                os_pair("MANAGERPID", "3"),
                os_pair("AH_RECORDER_IPC_SOCKET", "/s"),
            ],
            &[],
        );
        let names: Vec<_> = env.iter().map(|(name, _)| name.to_str().unwrap()).collect();
        assert_eq!(names, ["PATH", "ANTHROPIC_API_KEY"]);
    }
}

#[cfg(test)]
mod tests {
    use super::{daemon_log_file_from_args, sanitized_detached_daemon_env};
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::path::PathBuf;

    fn os_pair(key: &str, value: &str) -> (OsString, OsString) {
        (OsString::from(key), OsString::from(value))
    }

    /// The stderr redirect and any caller that reports on the redirected file
    /// must agree on which file that is, so both read it from here.
    #[test]
    fn daemon_log_file_is_read_from_the_log_file_flag() {
        let args: Vec<OsString> = ["ah", "--log-file", "/var/log/ah.log", "server", "start"]
            .iter()
            .map(OsString::from)
            .collect();
        assert_eq!(
            daemon_log_file_from_args(&args),
            Some(PathBuf::from("/var/log/ah.log"))
        );

        let without: Vec<OsString> = ["ah", "server", "start"].iter().map(OsString::from).collect();
        assert_eq!(daemon_log_file_from_args(&without), None);

        // A trailing `--log-file` has no value to redirect into; it must not be
        // mistaken for one, and must not panic on the missing pair.
        let dangling: Vec<OsString> =
            ["ah", "server", "--log-file"].iter().map(OsString::from).collect();
        assert_eq!(daemon_log_file_from_args(&dangling), None);
    }

    /// The test-suite identity reaches the daemon: it is what binds a daemon a
    /// test auto-starts to the test run (`ah_cli::daemon::test_run_binding`,
    /// `specs/Auto-Daemonization.md` § "Test-run binding"), and what the
    /// suite's guard finds it by (`scripts/check-test-daemons.sh`).
    #[test]
    fn detached_daemon_spawn_keeps_the_test_suite_identity() {
        let identity = [
            os_pair("AH_TEST_SUITE_RUN_ID", "0123456789abcdef"),
            os_pair("AH_TEST_SUITE_OWNER_PID", "4242"),
            os_pair("AH_TEST_SUITE_OWNER_START_TIME", "987654"),
            os_pair("AH_TEST_HARNESS", "1"),
            os_pair("NEXTEST", "1"),
        ];
        let env = sanitized_detached_daemon_env(identity.clone(), [])
            .into_iter()
            .collect::<HashMap<_, _>>();
        for (key, value) in identity {
            assert_eq!(env.get(&key), Some(&value), "{key:?} must reach the daemon");
        }
    }

    #[test]
    fn detached_daemon_spawn_strips_recorder_trace_environment() {
        let env = sanitized_detached_daemon_env(
            [
                os_pair("AH_CMDTRACE_SOCKET", "/tmp/session-cmdtrace.sock"),
                os_pair("AH_RECORDER_IPC_SOCKET", "/tmp/recorder.sock"),
                os_pair("LD_PRELOAD", "/tmp/libah_command_trace_shim.so"),
                os_pair("STACKABLE_HOOKS_LOG", "0"),
                os_pair("AH_DAEMON_DB_PATH", "/tmp/daemon.sqlite"),
            ],
            [
                os_pair("AH_CMDTRACE_LOG", "1"),
                os_pair(
                    "DYLD_INSERT_LIBRARIES",
                    "/tmp/libah_command_trace_shim.dylib",
                ),
                os_pair("AH_DAEMON_READY_TOKEN", "ready-token"),
                os_pair("CUSTOM_DAEMON_ENV", "kept"),
            ],
        );
        let env = env.into_iter().collect::<HashMap<_, _>>();

        for stripped in [
            "AH_CMDTRACE_SOCKET",
            "AH_CMDTRACE_LOG",
            "AH_RECORDER_IPC_SOCKET",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "STACKABLE_HOOKS_LOG",
        ] {
            assert!(
                !env.contains_key(OsString::from(stripped).as_os_str()),
                "detached daemon must not inherit per-session recorder env {stripped}"
            );
        }

        assert_eq!(
            env.get(OsString::from("AH_DAEMON_DB_PATH").as_os_str()),
            Some(&OsString::from("/tmp/daemon.sqlite"))
        );
        assert_eq!(
            env.get(OsString::from("AH_DAEMON_READY_TOKEN").as_os_str()),
            Some(&OsString::from("ready-token"))
        );
        assert_eq!(
            env.get(OsString::from("CUSTOM_DAEMON_ENV").as_os_str()),
            Some(&OsString::from("kept"))
        );
    }
}
