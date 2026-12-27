// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration file path discovery

use std::path::{Path, PathBuf};

/// Configuration file paths for different scopes
#[derive(Debug, Clone)]
pub struct Paths {
    pub system: PathBuf,
    pub user: PathBuf,
    pub repo: Option<PathBuf>,
    pub repo_user: Option<PathBuf>,
    pub cli_config: Option<PathBuf>,
}

/// Discover configuration file paths for the current environment
pub fn discover_paths(repo_root: Option<&Path>) -> Paths {
    let system = system_config_path();
    let user = resolve_user_config_path(&system);

    let (repo, repo_user) = if let Some(repo_root) = repo_root {
        let repo = repo_root.join(REPO_CONFIG_DIR).join("config.toml");
        let repo_user = repo_root.join(REPO_CONFIG_DIR).join("config.user.toml");
        (Some(repo), Some(repo_user))
    } else {
        (None, None)
    };

    Paths {
        system,
        user,
        repo,
        repo_user,
        cli_config: None,
    }
}

/// The directory name a repository's configuration layers live in.
///
/// One spelling in one place: [`discover_paths`] joins it twice, and two
/// literals is how they end up disagreeing about where a repository's layers
/// are.
pub const REPO_CONFIG_DIR: &str = ".agents";

/// The entries that make a directory a version-control root.
///
/// The same list, tested the same way (`exists()`: a linked worktree's or a
/// submodule's `.git` is a *file*), as `ah_repo::VcsRepo::find_repo_root`, which
/// is how `ah task` finds the repository whose layers it loads. config-core
/// cannot depend on `ah-repo`, so `ah-cli`'s tests pin the two walks to the same
/// answer.
pub const VCS_ROOT_MARKERS: [&str; 5] = [".git", ".hg", ".bzr", ".fslckout", "_FOSSIL_"];

/// The repository a command run in `start` reads and writes repository
/// configuration for: the **nearest version-control root** at or above
/// `start` (`specs/Configuration.md` §"Repository discovery").
///
/// # One rule for every consumer
///
/// The repository layers are `<root>/.agents/config.toml` and
/// `<root>/.agents/config.user.toml`. Which `<root>` is meant must be one answer
/// for every surface that loads or writes them — `ah task`, `ah agent start` and
/// its policy-floor gate, `ah config --explain-security`, and every `ah config`
/// subcommand — or a value is written where the runtime never reads it, and a
/// pin refuses a write that `ah config explain` cannot show. `ah task` has always
/// used the VCS root (`ah_repo::VcsRepo`), and the spec defines repository
/// detection as the walk to a VCS root, so that is the rule.
///
/// It replaced a walk to the nearest ancestor holding an `.agents` directory
/// (TPWI M18). That walk did not stop at the repository: in a repository with no
/// `.agents` of its own nested under a directory that had one, it chose the outer
/// directory, so `ah config set --scope repo` wrote a file `ah task` never read.
/// And a repository with no `.agents` yet had no repository scope at all.
///
/// # Matching `VcsRepo`
///
/// `start` is canonicalized first (with `dunce`, so a Windows path keeps its
/// ordinary form), exactly as `VcsRepo::find_repo_root` does, so a working
/// directory reached through a symlink resolves to the same root. A `start`
/// that is a file walks from its directory.
///
/// # `None` rather than a fallback
///
/// Returning `Some(start)` when nothing is found would make "outside any
/// repository" indistinguishable from "at a repository root with no
/// configuration" — and distinguishing exactly those two is what
/// `ah config --explain-security` reports. A `start` that cannot be
/// canonicalized (it does not exist) is outside any repository.
///
/// The walk is bounded by the filesystem root, so it terminates on any path,
/// and it touches only metadata, so it is cheap enough to run on every
/// invocation.
pub fn discover_repo_root(start: &Path) -> Option<PathBuf> {
    let mut candidate = dunce::canonicalize(start).ok()?;
    if candidate.is_file() {
        candidate.pop();
    }
    loop {
        if VCS_ROOT_MARKERS.iter().any(|marker| candidate.join(marker).exists()) {
            return Some(candidate);
        }
        if !candidate.pop() {
            return None;
        }
    }
}

/// [`discover_repo_root`] from the process working directory.
///
/// Separate so a caller that has an explicit starting directory (a `--cwd` flag) cannot
/// accidentally get the process's instead.
pub fn discover_repo_root_from_cwd() -> Option<PathBuf> {
    discover_repo_root(&std::env::current_dir().ok()?)
}

/// The per-platform system configuration file path (`/etc/agent-harbor/…`,
/// `/Library/Application Support/…`, `%ProgramData%/…`). Public so the loader,
/// the CLI and the TUI resolve the user path against the same system file.
pub fn system_config_path() -> PathBuf {
    get_system_config_path()
}

/// Where a `user-config-location` value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserConfigLocationSource {
    /// The `AH_USER_CONFIG_LOCATION` environment variable.
    EnvVar,
    /// The `user-config-location` key of the system configuration file.
    SystemKey,
}

impl std::fmt::Display for UserConfigLocationSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EnvVar => f.write_str("AH_USER_CONFIG_LOCATION"),
            Self::SystemKey => f.write_str("user-config-location in the system file"),
        }
    }
}

/// How the user configuration file path was resolved. Recorded so
/// `ah config --explain` can print the reason alongside the resolved path, as
/// `specs/Configuration.md` requires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserConfigLocationReason {
    /// `AH_HOME` was set; the user file is `$AH_HOME/config.toml` and
    /// `user-config-location` is not consulted.
    AhHome,
    /// The `AH_USER_CONFIG_LOCATION` environment variable selected it (carries
    /// the raw value).
    EnvVar(String),
    /// The system layer's `user-config-location` key selected it (carries the
    /// raw value).
    SystemKey(String),
    /// The winning source carried a value the spec rejects (a relative path,
    /// a bare `~`, or a `~/…` path with no resolvable home). The user layer is
    /// the per-platform default and the rejection is reported (once per
    /// process on standard error, and by `ah config --explain`) instead of
    /// silently promoting a lower-precedence source.
    Rejected {
        /// Which source carried the rejected value.
        source: UserConfigLocationSource,
        /// The raw value, as written.
        value: String,
    },
    /// No override in force; the per-platform default location.
    PlatformDefault,
}

impl UserConfigLocationReason {
    /// Whether `user-config-location` (the system key or the environment
    /// variable) selected the user file. Only then can a per-platform file be
    /// "left behind" by switching locations.
    pub fn is_location_switch(&self) -> bool {
        matches!(self, Self::EnvVar(_) | Self::SystemKey(_))
    }
}

impl std::fmt::Display for UserConfigLocationReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AhHome => f.write_str("AH_HOME is set"),
            Self::EnvVar(value) => write!(f, "AH_USER_CONFIG_LOCATION = \"{value}\""),
            Self::SystemKey(value) => {
                write!(f, "user-config-location = \"{value}\" in the system file")
            }
            Self::Rejected { source, value } => write!(
                f,
                "default platform path; the value \"{value}\" from {source} was rejected \
                 (expected \"platform\", \"xdg\", \"~/...\" or an absolute path)"
            ),
            Self::PlatformDefault => f.write_str("default platform path"),
        }
    }
}

/// Resolve the user-scope configuration file path, honoring the three
/// overrides from `specs/Configuration.md` §"Choosing the user configuration
/// location", in precedence order:
///
/// 1. `AH_HOME` ⇒ `$AH_HOME/config.toml` (wins; the key is not consulted).
/// 2. `AH_USER_CONFIG_LOCATION` (same values as the key) ⇒ its resolution.
/// 3. The **system** file's `user-config-location` key ⇒ its resolution.
/// 4. Otherwise the per-platform default.
///
/// Resolution happens while loading because the key decides where the user
/// layer comes from; every user-scope writer targets the path this returns, so
/// the loader and the writers never disagree about where the user file lives.
pub fn resolve_user_config_path(system_path: &Path) -> PathBuf {
    resolve_user_config_path_with_reason(system_path).0
}

/// [`resolve_user_config_path`] with the reason it chose, for `--explain`.
///
/// The first source that is set wins. A winning value the spec rejects does
/// not fall through to a lower-precedence source: the user layer is the
/// per-platform default, the reason is [`UserConfigLocationReason::Rejected`],
/// and the rejection is reported once per process on standard error.
pub fn resolve_user_config_path_with_reason(
    system_path: &Path,
) -> (PathBuf, UserConfigLocationReason) {
    if let Some(ah_home) = non_empty_var("AH_HOME") {
        return (
            PathBuf::from(ah_home).join("config.toml"),
            UserConfigLocationReason::AhHome,
        );
    }
    let non_empty = |value: String| {
        let trimmed = value.trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    };
    let winner = std::env::var("AH_USER_CONFIG_LOCATION")
        .ok()
        .and_then(non_empty)
        .map(|value| (UserConfigLocationSource::EnvVar, value))
        .or_else(|| {
            read_system_user_config_location(system_path)
                .and_then(non_empty)
                .map(|value| (UserConfigLocationSource::SystemKey, value))
        });
    let Some((source, value)) = winner else {
        return (
            platform_user_config_path(),
            UserConfigLocationReason::PlatformDefault,
        );
    };
    match resolve_location_value(&value) {
        Some(path) => {
            let reason = match source {
                UserConfigLocationSource::EnvVar => UserConfigLocationReason::EnvVar(value),
                UserConfigLocationSource::SystemKey => UserConfigLocationReason::SystemKey(value),
            };
            (path, reason)
        }
        None => {
            let reason = UserConfigLocationReason::Rejected { source, value };
            warn_rejected_location_once(&reason);
            (platform_user_config_path(), reason)
        }
    }
}

/// Report a rejected `user-config-location` value on standard error, once per
/// process per message. Standard error rather than `tracing` because path
/// discovery runs before logging is configured (the reason
/// [`crate::warn_about_unloaded_layers`] gives too).
fn warn_rejected_location_once(reason: &UserConfigLocationReason) {
    warn_once(format!("warning: user configuration file: {reason}"));
}

/// Write `message` on standard error once per process.
fn warn_once(message: String) {
    use std::io::Write as _;
    static REPORTED: std::sync::Mutex<Option<std::collections::BTreeSet<String>>> =
        std::sync::Mutex::new(None);
    let fresh = {
        // A poisoned lock must not silence the diagnostic.
        let mut guard = match REPORTED.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.get_or_insert_with(Default::default).insert(message.clone())
    };
    if fresh {
        // A closed stderr must not fail path discovery.
        let _ = writeln!(std::io::stderr().lock(), "{message}");
    }
}

/// The per-platform user configuration file a `user-config-location` switch
/// left behind, when there is one worth a notice.
///
/// `specs/Configuration.md`: the loader never falls back to the platform path,
/// and "a one-time notice names the old per-platform file when it exists and
/// is non-empty, so a value left behind there after switching is not silently
/// lost". Returns that file only when the switch is in force (`reason` is
/// [`UserConfigLocationReason::is_location_switch`]), the file is not the
/// resolved user file (directly or through links), and it holds anything but
/// whitespace.
pub fn stranded_platform_user_config(
    resolved_user: &Path,
    reason: &UserConfigLocationReason,
) -> Option<PathBuf> {
    if !reason.is_location_switch() {
        return None;
    }
    let platform = platform_user_config_path();
    if platform == resolved_user {
        return None;
    }
    // A dotfiles setup may link both locations to one file; that is not a
    // file left behind.
    if let (Ok(a), Ok(b)) = (platform.canonicalize(), resolved_user.canonicalize()) {
        if a == b {
            return None;
        }
    }
    let text = std::fs::read_to_string(&platform).ok()?;
    (!text.trim().is_empty()).then_some(platform)
}

/// Resolve one `user-config-location` value (from the key or the env var) to a
/// path. `None` means the value is rejected: a relative path, a bare `~` (a
/// directory, not a file), or a `~/…` path when no home directory resolves.
fn resolve_location_value(value: &str) -> Option<PathBuf> {
    match value {
        "platform" => Some(platform_user_config_path()),
        "xdg" => Some(xdg_user_config_path()),
        other => {
            if let Some(rest) = other.strip_prefix("~/").filter(|rest| !rest.is_empty()) {
                home_dir().map(|home| home.join(rest))
            } else {
                let path = PathBuf::from(other);
                // Relative paths are rejected per the spec; only an absolute
                // path is a valid explicit location.
                path.is_absolute().then_some(path)
            }
        }
    }
}

/// The environment variable naming the **managed** configuration file
/// (`specs/Configuration.md` §"The managed layer").
pub const MANAGED_CONFIG_ENV: &str = "AH_MANAGED_CONFIG";

/// The directory, beside the system file, that holds one managed file per
/// account (`<system dir>/users/<account>.toml`).
pub const MANAGED_CONFIG_DIR: &str = "users";

/// Whether a process runs under a test harness or a test-suite run: `NEXTEST`
/// or `AH_TEST_HARNESS` set (and not `0`), or a non-empty
/// `AH_TEST_SUITE_RUN_ID`.
///
/// The same predicate as `ah_domain_types::test_harness::under_test_run_with`,
/// which decides whether a daemon refuses the user's own state. It is restated
/// here because the configuration loader sits below that crate; keep the two in
/// step.
pub fn under_test_run_with(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> bool {
    let set = |name: &str| env(name).is_some_and(|value| !value.is_empty() && value != "0");
    set("NEXTEST")
        || set("AH_TEST_HARNESS")
        || env("AH_TEST_SUITE_RUN_ID").is_some_and(|value| !value.is_empty())
}

/// Whether the machine's own host layers are withheld from a load whose system
/// file is `system_path` (`specs/Configuration.md` §"Host layers under a test
/// run").
///
/// True when the process runs under a test run ([`under_test_run_with`]) and
/// `system_path` is this machine's real system file. The system file and the
/// per-account managed file beside it are written by the host's deployment
/// (NixOS, Home Manager): on a fleet host they declare the production server
/// with the daemon's API key, and neither `AH_HOME` nor `HOME` moves them. A
/// test daemon that loaded them signed in to the production hub and asked it
/// to enroll the host's device
/// (`issues/2026-12-03-test-daemons-signed-in-to-the-production-hub-through-the-hosts-managed-config-security.org`).
/// The test suite also points `AH_MANAGED_CONFIG` at a file that does not
/// exist, but a test that scrubs `AH_*` from its child loses that; the
/// harness markers this checks are what such a scrub keeps (`NEXTEST`).
///
/// A test that wants a host layer points the system file into a temporary
/// tree (the managed default follows it) or names its managed file with
/// [`MANAGED_CONFIG_ENV`].
pub fn host_layers_withheld_with(
    system_path: &Path,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> bool {
    under_test_run_with(env) && system_path == get_system_config_path()
}

/// [`host_layers_withheld_with`] against the process environment.
pub fn host_layers_withheld(system_path: &Path) -> bool {
    host_layers_withheld_with(system_path, |name| std::env::var_os(name))
}

/// Where the managed layer was resolved from, for `ah config --explain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagedConfigSource {
    /// The [`MANAGED_CONFIG_ENV`] environment variable.
    EnvVar,
    /// The per-account file beside the system file.
    PerAccountDefault,
}

impl std::fmt::Display for ManagedConfigSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EnvVar => f.write_str(MANAGED_CONFIG_ENV),
            Self::PerAccountDefault => f.write_str("the per-account file beside the system file"),
        }
    }
}

/// The **managed** configuration file of the invoking account, when one can be
/// named (`specs/Configuration.md` §"The managed layer").
///
/// The managed layer is a read-only file a deployment tool writes for one OS
/// account (NixOS for a named user, Home Manager for its own user), loaded
/// between the system and the user layers. It exists so that such a tool never
/// has to own the user file, which `ah config set`, `ah servers add` and
/// onboarding write.
///
/// 1. [`MANAGED_CONFIG_ENV`], when set and non-empty, names the file. It must
///    be absolute; a relative value is rejected (warned about once) and no
///    managed layer is loaded, rather than reading a file relative to whatever
///    directory the process happened to start in.
/// 2. Otherwise the file is `<directory of system_path>/users/<account>.toml`
///    (`/etc/agent-harbor/users/<account>.toml` on Linux), keyed by the
///    invoking account's login name. Deriving it from `system_path` keeps a
///    test that points the system file into a temporary tree away from the
///    machine's real per-account files. An account name that could escape the
///    directory (a path separator, `.`/`..`) names no file.
///
/// The file not existing is the ordinary case; the loader treats it like an
/// absent user file.
pub fn managed_config_path(system_path: &Path) -> Option<PathBuf> {
    managed_config_path_with_source(system_path).map(|(path, _)| path)
}

/// [`managed_config_path`] with the source it came from, for `--explain`.
pub fn managed_config_path_with_source(
    system_path: &Path,
) -> Option<(PathBuf, ManagedConfigSource)> {
    if let Some(value) = std::env::var_os(MANAGED_CONFIG_ENV).filter(|value| !value.is_empty()) {
        let path = PathBuf::from(value);
        if path.is_absolute() {
            return Some((path, ManagedConfigSource::EnvVar));
        }
        warn_rejected_managed_path_once(&path);
        return None;
    }
    // Under a test run, the per-account file of this machine's real system
    // directory is never a layer (`host_layers_withheld`).
    if host_layers_withheld(system_path) {
        return None;
    }
    let account = whoami::username().ok()?;
    if !is_safe_account_file_stem(&account) {
        return None;
    }
    let dir = system_path.parent()?;
    Some((
        dir.join(MANAGED_CONFIG_DIR).join(format!("{account}.toml")),
        ManagedConfigSource::PerAccountDefault,
    ))
}

/// Whether `account` can name a file inside the managed directory without
/// leaving it.
fn is_safe_account_file_stem(account: &str) -> bool {
    !account.is_empty()
        && account != "."
        && account != ".."
        && !account.contains(['/', '\\', '\0', ':'])
}

/// Report a relative [`MANAGED_CONFIG_ENV`] once per process, on standard
/// error for the reason [`warn_rejected_location_once`] gives.
fn warn_rejected_managed_path_once(path: &Path) {
    use std::io::Write as _;
    static REPORTED: std::sync::Once = std::sync::Once::new();
    REPORTED.call_once(|| {
        let _ = writeln!(
            std::io::stderr().lock(),
            "warning: {MANAGED_CONFIG_ENV} = \"{}\" is not an absolute path; no managed \
             configuration layer is loaded",
            path.display()
        );
    });
}

/// Read the top-level `user-config-location` key out of the system file, if the
/// file exists, parses, and carries the key as a string. Independent of schema
/// validation: resolution must happen before any layer is loaded.
fn read_system_user_config_location(system_path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(system_path).ok()?;
    let value: toml::Value = text.parse().ok()?;
    value.get("user-config-location")?.as_str().map(str::to_string)
}

/// The environment variable `name` as its bytes, a value that is not UTF-8
/// included (a path is bytes on Unix); an empty value counts as unset. The
/// user configuration's location is computed from these, so a value that is
/// not UTF-8 never sends it elsewhere (`specs/Configuration.md` § Locations).
fn non_empty_var(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}

/// The home directory, from `HOME` (Unix), else `USERPROFILE` (Windows).
fn home_dir() -> Option<PathBuf> {
    non_empty_var("HOME")
        .or_else(|| non_empty_var("USERPROFILE"))
        .map(PathBuf::from)
}

/// `XDG_CONFIG_HOME`, only when it is an absolute path: the XDG Base Directory
/// Specification has a relative one ignored
/// (<https://specifications.freedesktop.org/basedir-spec/latest/#variables>),
/// and a relative path would name a file under the working directory.
fn xdg_config_home() -> Option<PathBuf> {
    non_empty_var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// The user configuration file when no home directory is known: a path no
/// account can create (below a device, not a folder), so the user layer is
/// empty and a writer to the user scope fails, never a file in a shared folder
/// such as `/tmp` or the root of a drive. [`is_no_home_user_config`] names it.
#[cfg(windows)]
const NO_HOME_USER_CONFIG: &str = r"\\.\NUL\agent-harbor-no-home-directory\config.toml";
#[cfg(not(windows))]
const NO_HOME_USER_CONFIG: &str = "/dev/null/agent-harbor-no-home-directory/config.toml";

/// Whether `path` is the user configuration file of a process with no home
/// directory ([`NO_HOME_USER_CONFIG`]). There is no such file: a reader treats
/// it as absent and a writer refuses it with [`NO_HOME_WRITE_REFUSAL`]. Opening
/// it fails with "not a directory", which must not count as absent in general,
/// because there it means a broken path; this is the one path where it does.
pub fn is_no_home_user_config(path: &Path) -> bool {
    path == Path::new(NO_HOME_USER_CONFIG)
}

/// Why a write to the user configuration file of a process with no home
/// directory fails.
pub const NO_HOME_WRITE_REFUSAL: &str =
    "cannot write the user configuration file: no home directory is known (HOME is not set)";

/// [`NO_HOME_USER_CONFIG`], said once on standard error (path discovery runs
/// before logging is configured).
fn no_home_user_config() -> PathBuf {
    warn_once(
        "warning: user configuration file: there is none, because no home directory is known \
         (HOME is not set); set HOME to use one"
            .to_string(),
    );
    PathBuf::from(NO_HOME_USER_CONFIG)
}

/// `<home>/<parts…>`, or [`no_home_user_config`] when no home directory is known.
fn under_home(parts: &[&str]) -> PathBuf {
    match home_dir() {
        Some(home) => parts.iter().fold(home, |path, part| path.join(part)),
        None => no_home_user_config(),
    }
}

/// `$XDG_CONFIG_HOME/agent-harbor/config.toml` when `XDG_CONFIG_HOME` is set
/// to an absolute path, otherwise `$HOME/.config/agent-harbor/config.toml` — on
/// **every** OS. This is the `"xdg"` value of `user-config-location`.
pub fn xdg_user_config_path() -> PathBuf {
    match xdg_config_home() {
        Some(xdg) => xdg.join("agent-harbor").join("config.toml"),
        None => under_home(&[".config", "agent-harbor", "config.toml"]),
    }
}

/// Get system configuration path based on platform
fn get_system_config_path() -> PathBuf {
    if cfg!(target_os = "linux") {
        PathBuf::from("/etc/agent-harbor/config.toml")
    } else if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/agent-harbor/config.toml")
    } else if cfg!(target_os = "windows") {
        PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into()))
            .join("agent-harbor")
            .join("config.toml")
    } else {
        // Fallback for other platforms
        PathBuf::from("/etc/agent-harbor/config.toml")
    }
}

/// The per-platform **default** user configuration file path — the
/// `"platform"` value of `user-config-location`.
///
/// This is the location when no override is in force. `AH_HOME` is handled one
/// level up in [`resolve_user_config_path`] (it overrides the location
/// entirely), so it is intentionally not consulted here.
pub fn platform_user_config_path() -> PathBuf {
    if cfg!(target_os = "linux") {
        xdg_user_config_path()
    } else if cfg!(target_os = "macos") {
        under_home(&[
            "Library",
            "Application Support",
            "agent-harbor",
            "config.toml",
        ])
    } else if cfg!(target_os = "windows") {
        // On Windows, ~/.config takes precedence over %APPDATA% when both exist
        let home_config = under_home(&[".config", "agent-harbor", "config.toml"]);
        if home_config.exists() {
            home_config
        } else {
            match non_empty_var("APPDATA") {
                Some(appdata) => PathBuf::from(appdata).join("agent-harbor").join("config.toml"),
                None => no_home_user_config(),
            }
        }
    } else {
        // Fallback for other platforms
        under_home(&[".config", "agent-harbor", "config.toml"])
    }
}

#[cfg(test)]
mod discovery_tests {
    //! The repository-discovery rule ([`discover_repo_root`]): the nearest
    //! version-control root. The walk lives here so every consumer shares one
    //! implementation, and it is tested here so the rows that mutate it have a
    //! catcher that costs seconds rather than an `ah-cli` rebuild.

    use super::*;

    /// A canonical temporary directory, so expected roots compare equal to the
    /// canonicalized answers.
    fn temp_root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dunce::canonicalize(dir.path()).expect("canonicalize tempdir");
        (dir, root)
    }

    /// A repository (a `.git` directory) with a nested working directory.
    fn repo_tree() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let (dir, root) = temp_root();
        let repo = root.join("project");
        let nested = repo.join("crates").join("thing").join("src");
        std::fs::create_dir_all(&nested).expect("mkdir nested");
        std::fs::create_dir_all(repo.join(".git")).expect("mkdir .git");
        (dir, repo, nested)
    }

    /// The precondition for every "outside a repository" assertion: nothing
    /// at or above `start` is a VCS root, or the assertion would pass or fail
    /// for an unrelated reason.
    fn assert_outside_any_repository(start: &Path) {
        let mut ancestor = Some(start);
        while let Some(dir) = ancestor {
            for marker in VCS_ROOT_MARKERS {
                assert!(
                    !dir.join(marker).exists(),
                    "{} carries {marker}, so this fixture is not outside a repository",
                    dir.display()
                );
            }
            ancestor = dir.parent();
        }
    }

    /// The walk goes **up**: a starting directory several levels below the
    /// root resolves to the root, and so does the root itself.
    #[test]
    #[serial_test::parallel(env)]
    fn discovery_walks_up_to_the_nearest_vcs_root() {
        let (_dir, repo, nested) = repo_tree();
        assert_eq!(discover_repo_root(&nested).as_deref(), Some(repo.as_path()));
        assert_eq!(discover_repo_root(&repo).as_deref(), Some(repo.as_path()));
    }

    /// Every marker `VcsRepo` recognizes makes a root, as a directory or as a
    /// file (a linked worktree's or a submodule's `.git` is a file).
    #[test]
    #[serial_test::parallel(env)]
    fn every_vcs_marker_makes_a_root_as_a_directory_or_a_file() {
        for marker in VCS_ROOT_MARKERS {
            for as_file in [false, true] {
                let (_dir, root) = temp_root();
                let repo = root.join("r");
                let start = repo.join("a").join("b");
                std::fs::create_dir_all(&start).expect("mkdir");
                if as_file {
                    std::fs::write(repo.join(marker), b"gitdir: elsewhere\n").expect("write");
                } else {
                    std::fs::create_dir_all(repo.join(marker)).expect("mkdir marker");
                }
                assert_eq!(
                    discover_repo_root(&start).as_deref(),
                    Some(repo.as_path()),
                    "{marker} (as a {}) must make a root",
                    if as_file { "file" } else { "directory" }
                );
            }
        }
    }

    /// THE POSITIVE CONTROL: no VCS root anywhere above, and the answer is
    /// `None` rather than the starting directory — and an `.agents` directory
    /// does not make a repository.
    #[test]
    #[serial_test::parallel(env)]
    fn discovery_answers_none_outside_any_repository_even_beside_an_agents_directory() {
        let (_dir, root) = temp_root();
        let nested = root.join("a").join("b").join("c");
        std::fs::create_dir_all(&nested).expect("mkdir");
        std::fs::create_dir_all(root.join("a").join(REPO_CONFIG_DIR)).expect("mkdir .agents");
        assert_outside_any_repository(&nested);
        assert_eq!(discover_repo_root(&nested), None);
    }

    /// THE DEFECT: a repository with no `.agents` of its own, nested under a
    /// directory that has one, is its own root. The old walk to the nearest
    /// `.agents` chose the outer directory, so `ah config set --scope repo`
    /// wrote a file `ah task` (which loads the VCS root's layers) never read.
    /// And of two nested repositories the nearest wins.
    #[test]
    #[serial_test::parallel(env)]
    fn a_nested_repository_without_agents_is_its_own_root() {
        let (_dir, root) = temp_root();
        let outer = root.join("outer");
        let inner = outer.join("inner");
        let start = inner.join("src");
        std::fs::create_dir_all(&start).expect("mkdir");
        std::fs::create_dir_all(outer.join(REPO_CONFIG_DIR)).expect("mkdir outer .agents");
        std::fs::create_dir_all(inner.join(".git")).expect("mkdir inner .git");
        assert_eq!(discover_repo_root(&start).as_deref(), Some(inner.as_path()));
        std::fs::create_dir_all(outer.join(".git")).expect("mkdir outer .git");
        assert_eq!(discover_repo_root(&start).as_deref(), Some(inner.as_path()));
        assert_eq!(discover_repo_root(&outer).as_deref(), Some(outer.as_path()));
    }

    /// A start that is a file walks from its directory; a start that does not
    /// exist is outside any repository.
    #[test]
    #[serial_test::parallel(env)]
    fn a_file_start_walks_from_its_directory_and_a_missing_start_is_none() {
        let (_dir, repo, nested) = repo_tree();
        let file = nested.join("lib.rs");
        std::fs::write(&file, b"").expect("write");
        assert_eq!(discover_repo_root(&file).as_deref(), Some(repo.as_path()));
        assert_eq!(discover_repo_root(&nested.join("missing")), None);
    }

    /// A working directory reached through a symlink resolves to the root of
    /// the directory it points into, as `VcsRepo`'s canonicalizing walk does.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_symlinked_start_resolves_to_the_repository_it_points_into() {
        let (_dir, repo, nested) = repo_tree();
        let elsewhere = repo.parent().expect("parent").join("elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("mkdir");
        let link = elsewhere.join("link");
        std::os::unix::fs::symlink(&nested, &link).expect("symlink");
        assert_eq!(discover_repo_root(&link).as_deref(), Some(repo.as_path()));
    }

    /// The walk terminates on the filesystem root rather than looping.
    #[test]
    #[serial_test::parallel(env)]
    fn discovery_terminates_at_the_filesystem_root() {
        // `/` either is a VCS root (it is not, on any sane host) or the walk
        // ends. Either way this must return, which is the property under test.
        let _ = discover_repo_root(Path::new("/"));
    }

    /// `discover_paths` joins the repository configuration directory under the
    /// root the walk finds, so the root found is the root whose layers get read.
    #[test]
    #[serial_test::parallel(env)]
    fn discovered_paths_are_under_the_discovered_root() {
        let (_dir, repo, nested) = repo_tree();
        let found = discover_repo_root(&nested).expect("found");
        let paths = discover_paths(Some(&found));
        assert_eq!(
            paths.repo.as_deref(),
            Some(repo.join(REPO_CONFIG_DIR).join("config.toml").as_path())
        );
        assert_eq!(
            paths.repo_user.as_deref(),
            Some(repo.join(REPO_CONFIG_DIR).join("config.user.toml").as_path())
        );
    }
}

/// Self-Hosted-Fleet **M8**: the `user-config-location` resolution rules of
/// `specs/Configuration.md` §"Choosing the user configuration location".
#[cfg(test)]
mod user_config_location_tests {
    use super::*;

    // These mutate process-global environment variables, so each is
    // `serial(env)` and holds a `crate::test_env::EnvSnapshot` (see that
    // module): a plain `cargo test` runs them as threads of one process.

    /// Sets/removes environment variables for the scope of a test and
    /// restores them on drop.
    struct EnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);

    impl EnvGuard {
        fn new(vars: &[(&'static str, Option<&std::ffi::OsStr>)]) -> Self {
            let saved = vars.iter().map(|(key, _)| (*key, std::env::var_os(key))).collect();
            for (key, value) in vars {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
            Self(saved)
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    /// A temp tree with a system file carrying `value` as
    /// `user-config-location`, and every variable the per-platform default
    /// reads (`HOME`, `XDG_CONFIG_HOME`, and `APPDATA` for Windows) pointed
    /// inside it. Without `APPDATA`, the Windows default was the developer's
    /// real `%APPDATA%\agent-harbor\config.toml`, which
    /// `test_stranded_platform_user_config_detection` then overwrote with
    /// `ui = "tui"` (FSA2w, eli-pc). The fixture asserts that the default is
    /// inside the tree, so a test can never write to the real one.
    fn location_fixture(value: Option<&str>) -> (tempfile::TempDir, PathBuf, EnvGuard) {
        let dir = tempfile::tempdir().expect("tempdir");
        let system = dir.path().join("etc").join("config.toml");
        std::fs::create_dir_all(system.parent().unwrap()).unwrap();
        if let Some(value) = value {
            std::fs::write(&system, format!("user-config-location = \"{value}\"\n")).unwrap();
        }
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let guard = EnvGuard::new(&[
            ("AH_HOME", None),
            ("AH_USER_CONFIG_LOCATION", None),
            ("HOME", Some(home.as_os_str())),
            ("XDG_CONFIG_HOME", Some(dir.path().join("xdg").as_os_str())),
            ("APPDATA", Some(dir.path().join("appdata").as_os_str())),
        ]);
        let platform = platform_user_config_path();
        assert!(
            platform.starts_with(dir.path()),
            "the per-platform user file {} is outside the test's directory",
            platform.display()
        );
        (dir, system, guard)
    }

    /// The environment variable wins over the system key (Configuration.md
    /// resolution step 2 before step 3).
    #[test]
    #[serial_test::serial(env)]
    fn test_user_config_location_env_var_beats_system_key() {
        let _env = crate::test_env::EnvSnapshot::take();
        let (dir, system, _env) = location_fixture(Some("xdg"));
        let explicit = dir.path().join("explicit.toml");
        std::env::set_var("AH_USER_CONFIG_LOCATION", &explicit);
        let (path, reason) = resolve_user_config_path_with_reason(&system);
        assert_eq!(path, explicit);
        assert_eq!(
            reason,
            UserConfigLocationReason::EnvVar(explicit.display().to_string())
        );
    }

    /// `AH_HOME` wins over both and the key is not consulted (step 1).
    #[test]
    #[serial_test::serial(env)]
    fn test_user_config_location_ah_home_wins() {
        let _env = crate::test_env::EnvSnapshot::take();
        let (dir, system, _env) = location_fixture(Some("xdg"));
        std::env::set_var("AH_USER_CONFIG_LOCATION", "xdg");
        let ah_home = dir.path().join("ah-home");
        std::env::set_var("AH_HOME", &ah_home);
        let (path, reason) = resolve_user_config_path_with_reason(&system);
        assert_eq!(path, ah_home.join("config.toml"));
        assert_eq!(reason, UserConfigLocationReason::AhHome);
    }

    /// `~/…` expands to the home directory.
    #[test]
    #[serial_test::serial(env)]
    fn test_user_config_location_tilde_expands_to_home() {
        let _env = crate::test_env::EnvSnapshot::take();
        let (dir, system, _env) = location_fixture(Some("~/dotfiles/ah.toml"));
        let (path, reason) = resolve_user_config_path_with_reason(&system);
        assert_eq!(
            path,
            dir.path().join("home").join("dotfiles").join("ah.toml")
        );
        assert_eq!(
            reason,
            UserConfigLocationReason::SystemKey("~/dotfiles/ah.toml".into())
        );
    }

    /// A relative path (and a bare `~`, which names a directory) is rejected:
    /// the user layer is the platform default, the reason records the
    /// rejection, and a valid lower-precedence source is NOT silently promoted.
    #[test]
    #[serial_test::serial(env)]
    fn test_user_config_location_rejects_relative_values() {
        let _env = crate::test_env::EnvSnapshot::take();
        for rejected in ["relative/config.toml", "~"] {
            // The system key names a valid, distinct file, so promoting it
            // would be observable in the resolved path.
            let (dir, system, _env) = location_fixture(None);
            let system_choice = dir.path().join("system-choice.toml");
            std::fs::write(
                &system,
                format!("user-config-location = \"{}\"\n", system_choice.display()),
            )
            .unwrap();
            std::env::set_var("AH_USER_CONFIG_LOCATION", rejected);
            let (path, reason) = resolve_user_config_path_with_reason(&system);
            assert_eq!(path, platform_user_config_path(), "value {rejected:?}");
            assert_eq!(
                reason,
                UserConfigLocationReason::Rejected {
                    source: UserConfigLocationSource::EnvVar,
                    value: rejected.to_string(),
                },
                "value {rejected:?}"
            );
            assert!(reason.to_string().contains("rejected"), "{reason}");
        }
    }

    /// The notice for a file left behind: reported only under a location
    /// switch, only when the per-platform file differs from the resolved one,
    /// and only when it holds something.
    #[test]
    #[serial_test::serial(env)]
    fn test_stranded_platform_user_config_detection() {
        let _env = crate::test_env::EnvSnapshot::take();
        let (dir, system, _env) = location_fixture(None);
        let explicit = dir.path().join("dotfiles").join("config.toml");
        std::env::set_var("AH_USER_CONFIG_LOCATION", &explicit);
        let (resolved, reason) = resolve_user_config_path_with_reason(&system);
        assert_eq!(resolved, explicit);

        let platform = platform_user_config_path();
        // The guard, re-checked before every write below: the file is this
        // test's, and the environment still resolves the default to it.
        let inside = |path: &Path| {
            assert!(
                path.starts_with(dir.path()) && platform_user_config_path() == platform,
                "about to write {} outside the test's directory {}",
                path.display(),
                dir.path().display()
            );
        };
        // Absent per-platform file: nothing to report.
        assert_eq!(stranded_platform_user_config(&resolved, &reason), None);

        // Whitespace only: nothing to report.
        inside(&platform);
        std::fs::create_dir_all(platform.parent().unwrap()).unwrap();
        std::fs::write(&platform, "\n  \n").unwrap();
        assert_eq!(stranded_platform_user_config(&resolved, &reason), None);

        // A value left behind: reported.
        inside(&platform);
        std::fs::write(&platform, "ui = \"tui\"\n").unwrap();
        assert_eq!(
            stranded_platform_user_config(&resolved, &reason),
            Some(platform.clone())
        );

        // Not a switch (platform default / AH_HOME): never reported.
        assert_eq!(
            stranded_platform_user_config(&platform, &UserConfigLocationReason::PlatformDefault),
            None
        );
        assert_eq!(
            stranded_platform_user_config(&resolved, &UserConfigLocationReason::AhHome),
            None
        );

        // Both locations linked to one file: not a file left behind.
        #[cfg(unix)]
        {
            std::fs::create_dir_all(explicit.parent().unwrap()).unwrap();
            std::fs::remove_file(&platform).unwrap();
            inside(&explicit);
            std::fs::write(&explicit, "ui = \"tui\"\n").unwrap();
            std::os::unix::fs::symlink(&explicit, &platform).unwrap();
            assert_eq!(stranded_platform_user_config(&resolved, &reason), None);
        }
    }

    /// The location's variables are used as their bytes: a `HOME`, an
    /// `XDG_CONFIG_HOME` or an `AH_HOME` that is not UTF-8 names the file
    /// under it (`specs/Configuration.md` § Locations).
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn a_location_variable_that_is_not_utf8_is_used_as_its_bytes() {
        use std::os::unix::ffi::OsStringExt as _;
        let _env = crate::test_env::EnvSnapshot::take();
        let (dir, system, _env) = location_fixture(None);
        let not_utf8 = |name: &str| {
            let mut bytes = dir.path().join(name).into_os_string().into_vec();
            bytes.push(0xFF);
            PathBuf::from(std::ffi::OsString::from_vec(bytes))
        };
        let home = not_utf8("home");
        std::env::set_var("HOME", &home);
        std::env::remove_var("XDG_CONFIG_HOME");
        assert_eq!(
            xdg_user_config_path(),
            home.join(".config").join("agent-harbor").join("config.toml"),
            "a HOME that is not UTF-8 is used as its bytes"
        );
        assert!(
            platform_user_config_path().starts_with(&home),
            "the platform file is under HOME"
        );
        let xdg = not_utf8("xdg");
        std::env::set_var("XDG_CONFIG_HOME", &xdg);
        assert_eq!(
            xdg_user_config_path(),
            xdg.join("agent-harbor").join("config.toml"),
            "an XDG_CONFIG_HOME that is not UTF-8 is used as its bytes"
        );
        let ah_home = not_utf8("ah-home");
        std::env::set_var("AH_HOME", &ah_home);
        assert_eq!(
            resolve_user_config_path_with_reason(&system),
            (
                ah_home.join("config.toml"),
                UserConfigLocationReason::AhHome
            ),
            "an AH_HOME that is not UTF-8 is used as its bytes"
        );
    }

    /// With no home directory known, the user file is in no shared folder:
    /// it is a path no account can create, never one under `/tmp` or the
    /// temporary directory.
    #[test]
    #[serial_test::serial(env)]
    fn without_a_home_the_user_file_is_in_no_shared_folder() {
        let _env = crate::test_env::EnvSnapshot::take();
        let (_dir, _system, _env) = location_fixture(None);
        for name in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "APPDATA"] {
            std::env::remove_var(name);
        }
        for path in [platform_user_config_path(), xdg_user_config_path()] {
            assert_eq!(
                path,
                PathBuf::from(NO_HOME_USER_CONFIG),
                "with no home the user file is in no shared folder"
            );
            assert!(!path.starts_with("/tmp"), "{}", path.display());
            assert!(
                !path.starts_with(std::env::temp_dir()),
                "{}",
                path.display()
            );
            assert!(!path.exists(), "{}", path.display());
        }
    }

    /// `XDG_CONFIG_HOME` counts only when it is an absolute path: an empty or
    /// a relative one is ignored and the file is under `HOME`, never under the
    /// working directory.
    #[test]
    #[serial_test::serial(env)]
    fn xdg_config_home_counts_only_when_it_is_absolute() {
        let _env = crate::test_env::EnvSnapshot::take();
        let (dir, _system, _env) = location_fixture(None);
        let expected =
            dir.path().join("home").join(".config").join("agent-harbor").join("config.toml");
        for xdg in ["agent-harbor-relative", ""] {
            std::env::set_var("XDG_CONFIG_HOME", xdg);
            assert_eq!(
                xdg_user_config_path(),
                expected,
                "an XDG_CONFIG_HOME of {xdg:?} is ignored"
            );
            if cfg!(target_os = "linux") {
                assert_eq!(platform_user_config_path(), expected, "{xdg:?}");
            }
        }
    }
}

/// The host layers are withheld from a test run's loads
/// (`specs/Configuration.md` §"Host layers under a test run"). Pure: the
/// environment is injected, so nothing here mutates the process's.
#[cfg(test)]
mod host_layer_tests {
    use super::*;
    use std::ffi::OsString;

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        }
    }

    /// Every marker a test run carries counts, and so does a scrub that kept
    /// only `NEXTEST` (the leak of 2026-12-03); an empty or `0` marker does
    /// not, and neither does a production environment.
    #[test]
    fn a_test_run_is_recognised_by_any_of_its_markers() {
        assert!(under_test_run_with(env(&[("NEXTEST", "1")])));
        assert!(under_test_run_with(env(&[("AH_TEST_HARNESS", "1")])));
        assert!(under_test_run_with(env(&[(
            "AH_TEST_SUITE_RUN_ID",
            "run-1"
        )])));
        assert!(!under_test_run_with(env(&[
            ("NEXTEST", "0"),
            ("AH_TEST_HARNESS", "")
        ])));
        assert!(!under_test_run_with(env(&[("AH_TEST_SUITE_RUN_ID", "")])));
        assert!(!under_test_run_with(env(&[("HOME", "/home/user")])));
    }

    /// Under a test run the machine's real system file (and so the managed file
    /// beside it) is withheld; a system file the test placed elsewhere is not,
    /// and outside a test run nothing is.
    #[test]
    fn only_the_machines_real_system_file_is_withheld_and_only_under_test() {
        let real = get_system_config_path();
        let elsewhere = std::env::temp_dir().join("ah-host-layer-test/config.toml");
        assert!(host_layers_withheld_with(&real, env(&[("NEXTEST", "1")])));
        assert!(!host_layers_withheld_with(
            &elsewhere,
            env(&[("NEXTEST", "1")])
        ));
        assert!(!host_layers_withheld_with(&real, env(&[])));
    }

    /// An empty account name, or one that could leave the managed directory
    /// (`.`, `..`, or one holding a path separator or a drive colon), names no
    /// managed file; an ordinary login name does.
    ///
    /// Through the public API the name is always the invoking account's login
    /// name (`whoami`), which no test can choose, so the refusals are reachable
    /// only here. `tests/managed_and_host_layer_paths.rs` covers the ordinary
    /// name end to end.
    ///
    /// @tag config-core
    /// @tag unit
    /// @spec specs/Configuration.md#the-managed-layer
    #[test]
    #[serial_test::parallel(env)]
    fn an_account_name_that_could_leave_the_managed_directory_names_no_file() {
        // As `managed_config_path` documents: a path separator or `.`/`..`
        // could escape the directory (and `c:` names a Windows drive); an
        // empty name is no account at all.
        for escaping in [
            "", ".", "..", "a/b", "../etc", "a\\b", "..\\etc", "a\0b", "c:evil",
        ] {
            assert!(
                !is_safe_account_file_stem(escaping),
                "{escaping:?} must name no managed file"
            );
        }
        for ordinary in ["root", "alice", "first.last", "svc-agent_2"] {
            assert!(
                is_safe_account_file_stem(ordinary),
                "{ordinary:?} must name a managed file"
            );
        }
    }
}
