// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A pane's environment, carried to the program the pane runs without any
//! value ever being on a command line.
//!
//! A pane's environment holds credentials (API keys, proxy URLs with a
//! password, `AH_*` tokens). Any local user can read the command line of
//! every process (`/proc/<pid>/cmdline`, `ps -ef`), but only its owner can
//! read its environment (`/proc/<pid>/environ`); see proc(5),
//! <https://man7.org/linux/man-pages/man5/proc_pid_cmdline.5.html> and
//! <https://man7.org/linux/man-pages/man5/proc_pid_environ.5.html>. So no
//! value may be an argument of a terminal's CLI (`tmux -e KEY=VALUE`,
//! `kitty @ launch --env KEY=VALUE`) or appear in a shell command a pane runs
//! (`bash -c 'export KEY=VALUE ...'`).
//!
//! The terminals this crate drives start a pane's program in their own server
//! process (the tmux server, the WezTerm mux, kitty, Tilix), so no descriptor
//! of ours can be inherited by it. Each pane gets a *launcher* instead
//! ([`PaneEnvLauncher`]): a POSIX `sh` script, readable by its owner only
//! (mode 0600, created with `O_CREAT | O_EXCL | O_NOFOLLOW`), in a fresh
//! directory of its own (mode 0700) under the temporary directory. The
//! terminal is asked to run `sh <launcher>`, so only the launcher's path is on
//! a command line. When it runs, the launcher
//!
//! 1. removes itself and its directory (the shell keeps reading the script
//!    through the descriptor it opened, see
//!    <https://pubs.opengroup.org/onlinepubs/9799919799/functions/unlink.html>:
//!    the file's contents stay readable until the last descriptor is closed),
//! 2. exports the pane's variables, each value single-quoted by
//!    [`crate::utils::shell_quote`], and
//! 3. `exec`s the program the pane runs ([`LaunchPlan`]).
//!
//! The caller removes the launcher itself when the terminal refused the pane
//! (dropping the [`PaneEnvLauncher`]), and when the pane did not start it
//! within [`LAUNCHER_TIMEOUT_ENV`] ([`PaneEnvLauncher::hand_over`]), so a
//! launcher never outlives the call that made it.

use std::borrow::Cow;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_mux_core::MuxError;
use tracing::{debug, warn};

use crate::utils::shell_quote;

/// The name a launcher's private directory starts with, under the
/// temporary directory (`std::env::temp_dir()`: `$TMPDIR`, else `/tmp`).
pub(crate) const LAUNCHER_DIR_PREFIX: &str = "ah-mux-env.";

/// The launcher script's name inside its private directory.
const LAUNCHER_FILE_NAME: &str = "launch.sh";

/// Environment variable bounding, in milliseconds, how long
/// [`PaneEnvLauncher::hand_over`] waits for a new pane to start its launcher
/// before removing the launcher itself. Defaults to
/// [`DEFAULT_LAUNCHER_TIMEOUT`].
pub(crate) const LAUNCHER_TIMEOUT_ENV: &str = "AH_MUX_ENV_LAUNCHER_TIMEOUT_MS";

/// How long a new pane is given to start its launcher. A pane normally starts
/// it within milliseconds (the terminal forks the pane, whose shell opens the
/// script and removes it first); the bound only matters when the terminal
/// accepted the pane but never started it, and is generous so that a slow
/// shell start-up (a heavy `.zshenv`, a loaded machine) is not cut short.
const DEFAULT_LAUNCHER_TIMEOUT: Duration = Duration::from_secs(10);

/// Names the launcher uses for its own shell variables. A pane variable may
/// not start with it ([`validate_pane_env`]), so no pane variable can change
/// what the launcher runs.
const RESERVED_PREFIX: &str = "__ah_mux_";

/// The launcher's copy of `$SHELL` as the terminal set it, taken before the
/// pane's variables are exported (see [`Word::PaneShell`]).
const PANE_SHELL_VAR: &str = "__ah_mux_pane_shell";

/// The prefix of the variable each value is saved under for
/// [`Word::RestoringEnvThen`].
const SAVED_PREFIX: &str = "__ah_mux_saved_";

/// A word of the command line the launcher `exec`s.
#[derive(Clone, Debug)]
pub(crate) enum Word<'a> {
    /// A program, or any argument that is data: single-quoted.
    Literal(Cow<'a, str>),
    /// An option of this crate's own, such as `-c` or `-lc`: written as it
    /// is when it is a plain option (`-` and letters or digits), quoted
    /// otherwise.
    Flag(&'static str),
    /// The shell the terminal started the pane with: `$SHELL` as the
    /// terminal set it, read before the pane's variables are exported (so a
    /// `SHELL` among them does not change it), or `/bin/sh` when unset. tmux
    /// sets `SHELL` to its `default-shell` for every pane
    /// (<https://man7.org/linux/man-pages/man1/tmux.1.html>, "default-shell").
    PaneShell,
    /// A `-c` script for a *login* shell: it first re-applies the pane's
    /// variables from copies the launcher saved before the `exec` (the login
    /// profile runs first and may have changed them — a profile exporting
    /// `PATH` or `AH_BIN`), then runs the script. Only the variables' names
    /// are in this argument, never a value.
    RestoringEnvThen(&'a str),
}

/// What a launcher runs once the pane's variables are exported.
#[derive(Clone, Debug)]
pub(crate) struct LaunchPlan<'a> {
    /// A command the launcher runs before the `exec` (a constant of this
    /// crate, written as it is), such as `tmux set-option -p remain-on-exit
    /// on`.
    pub(crate) before_exec: Option<&'static str>,
    /// The program that replaces the launcher, then its arguments.
    pub(crate) exec: Vec<Word<'a>>,
}

impl LaunchPlan<'_> {
    fn uses_pane_shell(&self) -> bool {
        self.exec.iter().any(|word| matches!(word, Word::PaneShell))
    }

    fn restores_env(&self) -> bool {
        self.exec.iter().any(|word| matches!(word, Word::RestoringEnvThen(_)))
    }
}

/// Check that a pane's environment can be carried by a launcher.
///
/// Every name must be a portable shell variable name — letters, digits and
/// `_`, not starting with a digit (POSIX "Name",
/// <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/V1_chap03.html#tag_03_216>)
/// — since it is written into the script unquoted (`export NAME=...`); a name
/// with any other character could change what the script runs. A name may not
/// start with the launcher's reserved prefix, and no value may contain a NUL
/// byte, which no environment can hold. The error names the variable, never
/// its value.
pub(crate) fn validate_pane_env(env: &[(&str, &str)]) -> Result<(), MuxError> {
    for (key, value) in env {
        if !is_portable_name(key) {
            return Err(MuxError::ConfigurationError(format!(
                "pane environment variable name {key:?} is not a portable shell variable \
                 name (letters, digits and '_', not starting with a digit)"
            )));
        }
        if key.starts_with(RESERVED_PREFIX) {
            return Err(MuxError::ConfigurationError(format!(
                "pane environment variable name {key:?} starts with {RESERVED_PREFIX:?}, \
                 which ah-mux reserves for its launcher"
            )));
        }
        if value.contains('\0') {
            return Err(MuxError::ConfigurationError(format!(
                "the value of pane environment variable {key} contains a NUL byte"
            )));
        }
    }
    Ok(())
}

fn is_portable_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(first) if first == '_' || first.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// `env` preceded by `PATH=path` (left out when `path` is empty): the
/// environment of a pane that should find the programs this process finds.
///
/// The launcher exports the variables in order, so a `PATH` among `env` still
/// wins.
pub(crate) fn path_then<'a>(
    path: &'a str,
    env: Option<&[(&'a str, &'a str)]>,
) -> Vec<(&'a str, &'a str)> {
    let mut pane_env = Vec::with_capacity(1 + env.map_or(0, <[_]>::len));
    if !path.is_empty() {
        pane_env.push(("PATH", path));
    }
    pane_env.extend(env.unwrap_or_default().iter().copied());
    pane_env
}

/// The launcher of one pane: a private script that carries the pane's
/// environment (see the module documentation).
///
/// Dropping it removes the launcher; once the terminal accepted the pane,
/// call [`PaneEnvLauncher::hand_over`] instead, which leaves the launcher to
/// the pane.
#[derive(Debug)]
pub(crate) struct PaneEnvLauncher {
    dir: PathBuf,
    script: PathBuf,
    /// The script's path as text (the temporary directory's path must be
    /// UTF-8 to be written into the shell command).
    script_text: String,
    identity: DirIdentity,
    /// Whether this value still has to remove the launcher.
    armed: bool,
}

impl PaneEnvLauncher {
    /// Write the launcher of a pane with the environment `env` that then
    /// runs `plan`.
    ///
    /// Fails, writing nothing that stays behind, when `env` cannot be carried
    /// ([`validate_pane_env`]), when the temporary directory is writable by
    /// other users without the sticky bit (another user could then rename
    /// the private directory and put a launcher of their own in its place),
    /// or when the private directory or the script cannot be created.
    pub(crate) fn create(env: &[(&str, &str)], plan: &LaunchPlan<'_>) -> Result<Self, MuxError> {
        validate_pane_env(env)?;
        let parent = std::env::temp_dir();
        check_shared_parent(&parent)?;
        let (dir, identity) = create_private_dir(&parent)?;
        let script = dir.join(LAUNCHER_FILE_NAME);
        // From here on, dropping `launcher` removes the directory again.
        let mut launcher = Self {
            dir,
            script,
            script_text: String::new(),
            identity,
            armed: true,
        };
        let (Some(dir_text), Some(script_text)) = (launcher.dir.to_str(), launcher.script.to_str())
        else {
            return Err(MuxError::ConfigurationError(format!(
                "the temporary directory {} is not a UTF-8 path, which a pane's launcher \
                 command needs",
                parent.display()
            )));
        };
        let text = render_script(dir_text, env, plan);
        launcher.script_text = script_text.to_string();

        let mut file = create_private_file(&launcher.script).map_err(|error| {
            MuxError::Other(format!(
                "could not create the pane launcher {}: {error}",
                launcher.script.display()
            ))
        })?;
        file.write_all(text.as_bytes()).map_err(|error| {
            MuxError::Other(format!(
                "could not write the pane launcher {}: {error}",
                launcher.script.display()
            ))
        })?;
        drop(file);

        // The variables' names, never their values (`RedactedEnv`).
        debug!(
            launcher = %launcher.script.display(),
            pane_env = %ah_mux_core::RedactedEnv(env),
            "wrote a pane environment launcher"
        );
        Ok(launcher)
    }

    /// The launcher script's path (for tests; the terminals get
    /// [`Self::shell_command`] or [`Self::argv`]).
    #[cfg(test)]
    pub(crate) fn script_path(&self) -> &Path {
        &self.script
    }

    /// The shell command that runs the launcher, `sh '<script>'`, for a
    /// terminal that runs a pane's program through a shell (tmux's
    /// shell-command, Tilix's `--command`).
    pub(crate) fn shell_command(&self) -> String {
        format!("sh {}", shell_quote(&self.script_text))
    }

    /// The argv that runs the launcher, `["sh", "<script>"]`, for a terminal
    /// that executes a pane's program directly (`wezterm cli split-pane --`,
    /// `kitty @ launch --`).
    pub(crate) fn argv(&self) -> [String; 2] {
        ["sh".to_string(), self.script_text.clone()]
    }

    /// [`PaneEnvLauncher::argv`] as `OsString`s.
    pub(crate) fn os_argv(&self) -> [OsString; 2] {
        self.argv().map(OsString::from)
    }

    /// The terminal accepted the pane: wait until the pane has started its
    /// launcher, which removes itself, and remove it here when the pane does
    /// not start it within [`LAUNCHER_TIMEOUT_ENV`], so the environment
    /// never stays on disk. A pane that starts later than that finds no
    /// launcher and fails to start, rather than starting without its
    /// environment.
    pub(crate) fn hand_over(self) {
        // A test that runs the pane's process itself, after the backend call
        // returned, keeps the launcher for it (see `KeptForTest`).
        #[cfg(test)]
        let Some(mut this) = keep_for_test(self) else {
            return;
        };
        #[cfg(not(test))]
        let mut this = self;

        let timeout = launcher_timeout();
        let started = Instant::now();
        let deadline = started + timeout;
        let mut pause = Duration::from_millis(2);
        loop {
            if !this.still_there() {
                debug!(
                    launcher = %this.script.display(),
                    waited_ms = started.elapsed().as_millis() as u64,
                    "the new pane started its environment launcher"
                );
                this.armed = false;
                return;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            std::thread::sleep(pause.min(deadline - now));
            pause = (pause * 2).min(Duration::from_millis(50));
        }
        warn!(
            launcher = %this.script.display(),
            timeout_ms = timeout.as_millis() as u64,
            "the new pane did not start its environment launcher in time; removing the \
             launcher so the pane's environment does not stay on disk"
        );
        // `Drop` removes it.
    }

    /// Whether this launcher's directory is still in place (not some other
    /// entry that took its name later).
    fn still_there(&self) -> bool {
        dir_identity(&self.dir).is_some_and(|identity| identity == self.identity)
    }

    fn remove(&mut self) {
        if !std::mem::replace(&mut self.armed, false) || !self.still_there() {
            return;
        }
        match std::fs::remove_dir_all(&self.dir) {
            Ok(()) => {
                debug!(launcher = %self.script.display(), "removed a pane environment launcher")
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => warn!(
                launcher = %self.script.display(),
                error = %error,
                "could not remove a pane environment launcher"
            ),
        }
    }
}

impl Drop for PaneEnvLauncher {
    fn drop(&mut self) {
        self.remove();
    }
}

#[cfg(test)]
thread_local! {
    /// The launchers kept for the test running on this thread, while a
    /// [`KeptForTest`] guard lives.
    static KEPT_FOR_TEST: std::cell::RefCell<Option<Vec<PaneEnvLauncher>>> =
        const { std::cell::RefCell::new(None) };
}

/// Test seam: while it lives, [`PaneEnvLauncher::hand_over`] on this thread
/// keeps each launcher for the test instead of waiting for the pane to start
/// it, for a test that runs the pane's process itself after the backend call
/// returned (the launcher removes itself when that process runs it). Dropping
/// the guard removes every kept launcher the test did not run, so none
/// outlives the test. Only test builds have it; a launcher handed over in a
/// release build is always waited for and then removed.
#[cfg(test)]
pub(crate) struct KeptForTest {
    // Thread-bound, as the list it clears is.
    _not_send: std::marker::PhantomData<*const ()>,
}

#[cfg(test)]
impl KeptForTest {
    pub(crate) fn start() -> Self {
        KEPT_FOR_TEST.with(|kept| {
            let mut kept = kept.borrow_mut();
            assert!(kept.is_none(), "launchers are already kept for this test");
            *kept = Some(Vec::new());
        });
        Self {
            _not_send: std::marker::PhantomData,
        }
    }
}

#[cfg(test)]
impl Drop for KeptForTest {
    fn drop(&mut self) {
        // Each dropped launcher removes itself if it is still there.
        drop(KEPT_FOR_TEST.with(|kept| kept.borrow_mut().take()));
    }
}

/// `launcher` back when no [`KeptForTest`] guard lives on this thread; kept
/// for the test (and `None`) otherwise.
#[cfg(test)]
fn keep_for_test(launcher: PaneEnvLauncher) -> Option<PaneEnvLauncher> {
    KEPT_FOR_TEST.with(|kept| match kept.borrow_mut().as_mut() {
        Some(kept) => {
            kept.push(launcher);
            None
        }
        None => Some(launcher),
    })
}

/// [`LAUNCHER_TIMEOUT_ENV`], or [`DEFAULT_LAUNCHER_TIMEOUT`] when it is unset,
/// zero or not a number.
fn launcher_timeout() -> Duration {
    std::env::var(LAUNCHER_TIMEOUT_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|millis| *millis > 0)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_LAUNCHER_TIMEOUT)
}

/// The launcher script for `env` and `plan`; `dir` is the private directory
/// the script removes first.
fn render_script(dir: &str, env: &[(&str, &str)], plan: &LaunchPlan<'_>) -> String {
    let mut script = String::from(
        "#!/bin/sh\n\
         # Agent Harbor pane launcher, written by ah-mux for one pane. It carries the\n\
         # pane's environment, so only its owner can read it, and its first command\n\
         # removes it (the shell goes on reading it through the descriptor it opened).\n",
    );
    script.push_str(&format!("rm -rf -- {}\n", shell_quote(dir)));
    if plan.uses_pane_shell() {
        script.push_str(&format!("{PANE_SHELL_VAR}=${{SHELL:-/bin/sh}}\n"));
    }
    for (key, value) in env {
        script.push_str(&format!("export {key}={}\n", shell_quote(value)));
    }
    if plan.restores_env() {
        for (key, value) in env {
            script.push_str(&format!(
                "{SAVED_PREFIX}{key}={}\nexport {SAVED_PREFIX}{key}\n",
                shell_quote(value)
            ));
        }
    }
    if let Some(command) = plan.before_exec {
        script.push_str(command);
        script.push('\n');
    }
    script.push_str("exec");
    for word in &plan.exec {
        script.push(' ');
        script.push_str(&render_word(word, env));
    }
    script.push('\n');
    script
}

fn render_word(word: &Word<'_>, env: &[(&str, &str)]) -> String {
    match word {
        Word::Literal(text) => shell_quote(text),
        Word::Flag(flag) if is_plain_flag(flag) => (*flag).to_string(),
        Word::Flag(flag) => shell_quote(flag),
        Word::PaneShell => format!("\"${PANE_SHELL_VAR}\""),
        Word::RestoringEnvThen(then) => shell_quote(&restoring_env_then(env, then)),
    }
}

fn is_plain_flag(flag: &str) -> bool {
    flag.len() > 1
        && flag.starts_with('-')
        && flag[1..].chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// `export NAME="$<saved NAME>" ...; unset <saved NAME> ...; <then>`: only
/// names, so the `-c` argument it goes into carries no value.
fn restoring_env_then(env: &[(&str, &str)], then: &str) -> String {
    let mut names: Vec<&str> = Vec::with_capacity(env.len());
    for (key, _) in env {
        if !names.contains(key) {
            names.push(key);
        }
    }
    if names.is_empty() {
        return then.to_string();
    }
    let assignments: Vec<String> =
        names.iter().map(|name| format!("{name}=\"${SAVED_PREFIX}{name}\"")).collect();
    let saved: Vec<String> = names.iter().map(|name| format!("{SAVED_PREFIX}{name}")).collect();
    format!(
        "export {}; unset {}; {then}",
        assignments.join(" "),
        saved.join(" ")
    )
}

#[cfg(unix)]
type DirIdentity = (u64, u64);
#[cfg(not(unix))]
type DirIdentity = ();

/// The device and inode of the directory at `path` (not following a
/// symlink), or `None` when there is no directory there.
#[cfg(unix)]
fn dir_identity(path: &Path) -> Option<DirIdentity> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    meta.is_dir().then(|| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn dir_identity(path: &Path) -> Option<DirIdentity> {
    std::fs::symlink_metadata(path).ok().filter(|meta| meta.is_dir()).map(|_| ())
}

/// Refuse a temporary directory that other users can write to without the
/// sticky bit: there, another user could rename a private directory made in
/// it and put one of their own, with a launcher of their own, in its place.
/// (`/tmp` is world-writable *with* the sticky bit, which allows only an
/// entry's owner to rename or remove it.)
#[cfg(unix)]
fn check_shared_parent(parent: &Path) -> Result<(), MuxError> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(parent)
        .map_err(|error| {
            MuxError::Other(format!(
                "cannot use the temporary directory {} for a pane launcher: {error}",
                parent.display()
            ))
        })?
        .permissions()
        .mode();
    let writable_by_others = mode & 0o022 != 0;
    let sticky = mode & 0o1000 != 0;
    if writable_by_others && !sticky {
        return Err(MuxError::ConfigurationError(format!(
            "the temporary directory {} is writable by other users and not sticky (mode \
             {:o}); a pane's environment launcher cannot be kept private there",
            parent.display(),
            mode & 0o7777
        )));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_shared_parent(_parent: &Path) -> Result<(), MuxError> {
    Ok(())
}

/// Make a fresh directory in `parent`, mode exactly 0700, owned by this
/// process's user, and return it with its identity.
///
/// `mkdir(2)` never follows a symlink at the new name and fails when the name
/// exists, so the directory is new; tempfile picks a random name and retries
/// on a clash. The mode is then set through a descriptor opened without
/// following symlinks: `mkdir` applies the umask, which can only remove
/// bits, and `fchmod` makes it exactly 0700.
#[cfg(unix)]
fn create_private_dir(parent: &Path) -> Result<(PathBuf, DirIdentity), MuxError> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    let dir = tempfile::Builder::new()
        .prefix(LAUNCHER_DIR_PREFIX)
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)
        .map_err(|error| {
            MuxError::Other(format!(
                "could not create a private directory for a pane launcher in {}: {error}",
                parent.display()
            ))
        })?
        .keep();
    let verified = (|| -> std::io::Result<DirIdentity> {
        let handle = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&dir)?;
        handle.set_permissions(std::fs::Permissions::from_mode(0o700))?;
        let meta = handle.metadata()?;
        // SAFETY: geteuid(2) has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        if !meta.is_dir() || meta.uid() != euid || meta.mode() & 0o7777 != 0o700 {
            return Err(std::io::Error::other(format!(
                "not a mode-0700 directory of uid {euid} (uid {}, mode {:o})",
                meta.uid(),
                meta.mode() & 0o7777
            )));
        }
        Ok((meta.dev(), meta.ino()))
    })();
    match verified {
        Ok(identity) => Ok((dir, identity)),
        Err(error) => {
            let _ = std::fs::remove_dir(&dir);
            Err(MuxError::Other(format!(
                "the private directory {} for a pane launcher is unusable: {error}",
                dir.display()
            )))
        }
    }
}

#[cfg(not(unix))]
fn create_private_dir(parent: &Path) -> Result<(PathBuf, DirIdentity), MuxError> {
    // The per-user temporary directory's ACL keeps it private on Windows.
    let dir = tempfile::Builder::new()
        .prefix(LAUNCHER_DIR_PREFIX)
        .tempdir_in(parent)
        .map_err(|error| {
            MuxError::Other(format!(
                "could not create a private directory for a pane launcher in {}: {error}",
                parent.display()
            ))
        })?
        .keep();
    Ok((dir, ()))
}

/// Create the file at `path` for writing, readable and writable by its owner
/// only (mode exactly 0600), never opening an existing file and never
/// following a symlink: `O_CREAT | O_EXCL` fails on any existing entry,
/// a symlink included, and `O_NOFOLLOW` refuses a symlink outright
/// (<https://man7.org/linux/man-pages/man2/open.2.html>).
#[cfg(unix)]
pub(crate) fn create_private_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    // The umask can only have removed bits; make the mode exactly 0600.
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

#[cfg(not(unix))]
pub(crate) fn create_private_file(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().write(true).create_new(true).open(path)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    /// The shells a launcher may run under in these tests: `sh` always, and
    /// `bash` and `dash` when installed.
    fn shells() -> Vec<PathBuf> {
        let mut shells = vec![PathBuf::from("/bin/sh")];
        for name in ["bash", "dash"] {
            if let Ok(path) = which::which(name) {
                shells.push(path);
            }
        }
        shells
    }

    /// Run `launcher` with `shell`, its environment cleared but `PATH` (and
    /// `SHELL` when given), and return what it printed.
    fn run(shell: &Path, launcher: &PaneEnvLauncher, pane_shell: Option<&str>) -> Vec<u8> {
        let mut command = std::process::Command::new(shell);
        command
            .arg(launcher.script_path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .stdin(std::process::Stdio::null());
        if let Some(pane_shell) = pane_shell {
            command.env("SHELL", pane_shell);
        }
        let output = ah_process_output::ReliableOutput::reliable_output(&mut command)
            .expect("run the launcher");
        assert!(
            output.status.success(),
            "the launcher failed under {}: {:?}",
            shell.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    /// Values that are shell syntax, and the bytes the pane must get.
    const AWKWARD_VALUES: &[&str] = &[
        "it's",
        "'",
        "''",
        "$(touch /nonexistent/ah-mux-pwned)",
        "`touch /nonexistent/ah-mux-pwned`",
        "${HOME}",
        "\"double\" \\ back\\slash",
        "first line\nsecond line\n",
        "\n",
        "",
        " leading and trailing ",
        "-n",
        "%s %d \\n",
        "a;b&&c||d|e>f<g",
        "unicode: ü ✓ 🦀",
        "!history !!",
        "*?[a-z]",
    ];

    /// Every value reaches the program the launcher execs byte for byte,
    /// under each POSIX shell available, whatever shell syntax it contains.
    #[test]
    #[serial_test::parallel(env)]
    fn values_reach_the_program_byte_for_byte() {
        for shell in shells() {
            for value in AWKWARD_VALUES {
                let env = [("AH_MUX_TEST_VALUE", *value)];
                let plan = LaunchPlan {
                    before_exec: None,
                    exec: vec![
                        Word::Literal("/bin/sh".into()),
                        Word::Flag("-c"),
                        Word::Literal("printf '%s' \"$AH_MUX_TEST_VALUE\"".into()),
                    ],
                };
                let launcher = PaneEnvLauncher::create(&env, &plan).expect("create the launcher");
                let printed = run(&shell, &launcher, None);
                assert_eq!(
                    String::from_utf8_lossy(&printed),
                    *value,
                    "under {}",
                    shell.display()
                );
            }
        }
    }

    /// The re-applied copies survive a login profile that changes a
    /// variable, and only names are on the login shell's command line.
    #[test]
    #[serial_test::parallel(env)]
    fn restoring_env_wins_over_a_login_profile() {
        let Ok(bash) = which::which("bash") else {
            return;
        };
        let home = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            home.path().join(".bash_profile"),
            "export AH_MUX_TEST_VALUE=from-the-profile\n",
        )
        .expect("write the profile");
        let value = "it's $(from) the\nlauncher";
        let home_text = home.path().to_string_lossy().into_owned();
        let env = [("HOME", home_text.as_str()), ("AH_MUX_TEST_VALUE", value)];
        let plan = LaunchPlan {
            before_exec: None,
            exec: vec![
                Word::Literal(bash.to_string_lossy().into_owned().into()),
                Word::Flag("-lc"),
                Word::RestoringEnvThen(
                    "printf '%s' \"$AH_MUX_TEST_VALUE\"; env | grep -c __ah_mux_ || true",
                ),
            ],
        };
        let launcher = PaneEnvLauncher::create(&env, &plan).expect("create the launcher");
        let script = std::fs::read_to_string(launcher.script_path()).expect("read the launcher");
        let exec_line = script.lines().last().expect("an exec line").to_string();
        assert!(
            !exec_line.contains("from) the"),
            "the exec line must carry names only: {exec_line}"
        );
        let printed = run(Path::new("/bin/sh"), &launcher, None);
        assert_eq!(
            String::from_utf8_lossy(&printed),
            format!("{value}0\n"),
            "the launcher's value wins over the profile's, and no saved copy is left"
        );
    }

    /// The pane's own shell is `$SHELL` as the terminal set it, even when
    /// the pane's environment sets another `SHELL`.
    #[test]
    #[serial_test::parallel(env)]
    fn pane_shell_is_read_before_the_exports() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("ran");
        let fake_shell = dir.path().join("fake-shell");
        ah_test_process_tree::write_executable(
            &fake_shell,
            format!(
                "#!/bin/sh\nprintf '%s|%s' \"$SHELL\" \"$1\" > {}\n",
                shell_quote(&marker.to_string_lossy())
            ),
        )
        .expect("write the fake shell");
        let env = [("SHELL", "/the/pane/env/shell")];
        let plan = LaunchPlan {
            before_exec: None,
            exec: vec![Word::PaneShell, Word::Flag("-l")],
        };
        let launcher = PaneEnvLauncher::create(&env, &plan).expect("create the launcher");
        run(
            Path::new("/bin/sh"),
            &launcher,
            Some(&fake_shell.to_string_lossy()),
        );
        assert_eq!(
            std::fs::read_to_string(&marker).expect("the fake shell ran"),
            "/the/pane/env/shell|-l"
        );
    }

    /// The launcher is a 0600 file in a fresh 0700 directory of its own
    /// under the temporary directory, it removes both before running
    /// anything else, and dropping an unused launcher removes it.
    #[test]
    #[serial_test::parallel(env)]
    fn launcher_is_private_and_removes_itself() {
        let plan = LaunchPlan {
            before_exec: None,
            exec: vec![Word::Literal("true".into())],
        };
        let launcher =
            PaneEnvLauncher::create(&[("AH_MUX_TEST_VALUE", "v")], &plan).expect("create");
        let script_meta = std::fs::symlink_metadata(launcher.script_path()).expect("stat script");
        let dir = launcher.script_path().parent().expect("a parent").to_path_buf();
        let dir_meta = std::fs::symlink_metadata(&dir).expect("stat dir");
        // SAFETY: geteuid(2) has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        assert!(script_meta.file_type().is_file());
        assert_eq!(script_meta.permissions().mode() & 0o7777, 0o600);
        assert_eq!(script_meta.uid(), euid);
        assert!(dir_meta.file_type().is_dir());
        assert_eq!(dir_meta.permissions().mode() & 0o7777, 0o700);
        assert_eq!(dir_meta.uid(), euid);
        assert_eq!(dir.parent(), Some(std::env::temp_dir().as_path()));
        assert!(
            dir.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(LAUNCHER_DIR_PREFIX))
        );

        // Its first command (after the comment header) removes it.
        let script = std::fs::read_to_string(launcher.script_path()).expect("read the launcher");
        let first_command = script.lines().find(|line| !line.starts_with('#')).expect("a command");
        assert_eq!(
            first_command,
            format!("rm -rf -- {}", shell_quote(&dir.to_string_lossy()))
        );

        let script_path = launcher.script_path().to_path_buf();
        run(Path::new("/bin/sh"), &launcher, None);
        assert!(
            !script_path.exists() && !dir.exists(),
            "the launcher removed itself"
        );
        drop(launcher);

        let unused = PaneEnvLauncher::create(&[], &plan).expect("create");
        let unused_dir = unused.script_path().parent().expect("a parent").to_path_buf();
        assert!(unused_dir.exists());
        drop(unused);
        assert!(
            !unused_dir.exists(),
            "dropping an unused launcher removes it"
        );
    }

    /// `create_private_file` never writes through a symlink planted at its
    /// path, dangling or not, and never opens an existing file.
    #[test]
    #[serial_test::parallel(env)]
    fn private_file_never_follows_a_planted_symlink() {
        let dir = tempfile::tempdir().expect("tempdir");
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "untouched").expect("write the victim");
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o644))
            .expect("chmod the victim");
        let planted = dir.path().join("launch.sh");
        std::os::unix::fs::symlink(&victim, &planted).expect("plant a symlink");

        let error = create_private_file(&planted).expect_err("a planted symlink must be refused");
        assert!(
            matches!(error.kind(), std::io::ErrorKind::AlreadyExists)
                || error.raw_os_error() == Some(libc::ELOOP),
            "unexpected error: {error}"
        );
        assert_eq!(std::fs::read_to_string(&victim).expect("read"), "untouched");
        assert_eq!(
            std::fs::metadata(&victim).expect("stat").permissions().mode() & 0o7777,
            0o644,
            "the symlink's target keeps its mode"
        );
        assert!(
            std::fs::symlink_metadata(&planted).expect("lstat").file_type().is_symlink(),
            "the planted symlink is left as it was"
        );

        let missing = dir.path().join("not-there-yet");
        let dangling = dir.path().join("dangling.sh");
        std::os::unix::fs::symlink(&missing, &dangling).expect("plant a dangling symlink");
        assert!(create_private_file(&dangling).is_err());
        assert!(
            !missing.exists(),
            "nothing was created through the dangling symlink"
        );

        let existing = dir.path().join("existing");
        std::fs::write(&existing, "keep").expect("write");
        assert!(create_private_file(&existing).is_err());
        assert_eq!(std::fs::read_to_string(&existing).expect("read"), "keep");

        let fresh = dir.path().join("fresh");
        let file = create_private_file(&fresh).expect("create a fresh file");
        assert_eq!(
            file.metadata().expect("stat").permissions().mode() & 0o7777,
            0o600
        );
    }

    /// A name that is not a portable shell variable name, one in the
    /// launcher's reserved namespace, and a value with a NUL are refused —
    /// before anything is written — and the error never shows the value.
    #[test]
    #[serial_test::parallel(env)]
    fn unportable_names_and_nul_values_are_refused() {
        let plan = LaunchPlan {
            before_exec: None,
            exec: vec![Word::Literal("true".into())],
        };
        for name in [
            "",
            "1ABC",
            "A-B",
            "A B",
            "A=B",
            "A;touch x",
            "$(x)",
            "Ä",
            "__ah_mux_saved_PATH",
            "__ah_mux_pane_shell",
        ] {
            let error = PaneEnvLauncher::create(&[(name, "secret-value")], &plan)
                .expect_err("the name must be refused");
            assert!(!error.to_string().contains("secret-value"), "{error}");
        }
        let error = PaneEnvLauncher::create(&[("GOOD_NAME", "a\0b-secret")], &plan)
            .expect_err("a NUL must be refused");
        assert!(!error.to_string().contains("secret"), "{error}");
        for name in ["A", "_", "a_b", "_1", "PATH", "AH_BIN", "lower_case_9"] {
            PaneEnvLauncher::create(&[(name, "v")], &plan).expect("a portable name is accepted");
        }
    }

    /// A temporary directory other users can write to without the sticky
    /// bit is refused; a sticky one (as `/tmp` is) is accepted.
    #[test]
    #[serial_test::parallel(env)]
    fn a_shared_temporary_directory_must_be_sticky() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777))
            .expect("chmod 0777");
        assert!(check_shared_parent(dir.path()).is_err());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o1777))
            .expect("chmod 1777");
        assert!(check_shared_parent(dir.path()).is_ok());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("chmod 0700");
        assert!(check_shared_parent(dir.path()).is_ok());
    }

    /// The tests' name for the timeout variable is the one read here.
    #[test]
    #[serial_test::parallel(env)]
    fn the_tests_use_the_timeout_variable_read_here() {
        assert_eq!(
            crate::env_transport_tests::LAUNCHER_TIMEOUT_ENV,
            LAUNCHER_TIMEOUT_ENV
        );
    }
}
