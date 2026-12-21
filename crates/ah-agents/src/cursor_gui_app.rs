// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The installed Cursor GUI application on macOS: where it is, which release
//! it is, and an instance of it on a profile of its own.
//!
//! Cursor is also distributed under another name: the Homebrew cask
//! `grok-build-app` installs it as `/Applications/Grok Build.app` (Cursor
//! 3.35.3 and 3.35.4 seen in SAC-M9): Cursor's bundle identifier
//! ([`BUNDLE_ID`]), Cursor's executable `Contents/MacOS/Cursor`, and a
//! display name "Grok Build" beside Cursor's own names, data folders
//! (`~/Library/Application Support/Cursor`, `~/.cursor`) and URL scheme.
//! The application is therefore found by its bundle identifier
//! ([`locate`]), never by one file name.
//!
//! [`IsolatedInstance`] starts the application without the user's profile,
//! login or network, for a test or a measurement (`specs/Cursor-Launcher.md`
//! § Isolated test instance).
//!
//! # What SAC-M9 measured (macOS 26.5.1)
//!
//! Read from the installed bundle's own code, read-only, on 3.35.3
//! (2026-12-16/17) and again on 3.35.4 (2026-12-18, every excerpt found again,
//! the same modulo minified names), and observed on 3.35.4 by
//! `sac_m9_gui_launchers_rule3_delivery_cursor`
//! (`crates/ah-agents/tests/agent_config_sac_m9.rs`):
//!
//! - **The distribution.** Under the "Grok Build" name only the display name
//!   (`product.json` `nameDisplay`, `darwinAppBundleName`) and the
//!   command-line name (`cliCommandName`, a `grok-build` shim in the bundle's
//!   `bin/` beside `cursor` and `code`) differ; `nameShort`,
//!   `applicationName`, the data folders and the URL scheme are Cursor's. The
//!   cask links `/opt/homebrew/bin/cursor` and `/opt/homebrew/bin/grok-build`.
//! - **The updater.** VS Code's macOS update service on Electron's
//!   `autoUpdater`, which is Squirrel.Mac (`Squirrel.framework`; no
//!   ToDesktop runtime despite the identifier), feed `product.json`'s
//!   `updateUrl` (`https://api2.cursor.sh/updates`). Squirrel.Mac downloads
//!   with `NSURLSession`, outside Chromium's network stack, so neither
//!   `--proxy-server` nor the proxy variables reach it. It stages the update
//!   under `~/Library/Caches/<SHIPIT_JOB>/` ([`staged_update`]) and submits
//!   the launchd job [`SHIPIT_JOB`], which installs it over the bundle once
//!   the application quits: an instance on the user's own profile staged
//!   3.35.4 within a minute of starting 3.35.3, and quitting it installed
//!   3.35.4. Two switches stop it before any feed URL is set:
//!   `--disable-updates` ([`UPDATES_DISABLED_LOG_LINE`]) and the `update.mode`
//!   setting `none`, read from a policy first, then the user's setting, then
//!   the release track (`dev`, `dogfood` and `candidate` default to
//!   `silentlyApplyOnQuit`, the rest to `default`).
//! - **Debugger switches.** 3.35.4's release build refuses to start with
//!   [`REFUSED_DEBUGGER_SWITCHES`] or `--inspect` (a dialog, "Release builds
//!   don't allow debugger switches", from `electronFuses.js` in `out/main.js`),
//!   so its window cannot be read through the DevTools protocol; the test
//!   reads it through macOS accessibility instead. Signed out, the
//!   composer's slash menu lists the workspace's and the home's commands, and
//!   the Customize view (the agent sidebar's "Customize" cell) lists the
//!   loaded commands under "User" or the open workspaces and the workspace's
//!   rules; the window also shows a "Log In" overlay.
//! - **Preferences.** macOS's preferences daemon ignores `HOME` and
//!   `CFFIXED_USER_HOME`, so Chromium's keys land in the user's
//!   `~/Library/Preferences/<PREFERENCES_DOMAIN>.plist` whatever the
//!   instance's home ([`PREFERENCES_DOMAIN`]).
//! - **User-level sources**, all under the `HOME` the main process runs with
//!   (`os.homedir()`): commands `~/.cursor/commands/` (no sign-in check) and,
//!   with third-party extensibility on, `~/.claude/commands/`; skills
//!   `~/.cursor/skills/` and `~/.agents/skills/` (`~/.claude/skills/` with
//!   third-party extensibility); `~/.cursor/rules/` only as an ancestor of a
//!   workspace under the home. Team and global commands, and "User Rules",
//!   come from Cursor's server, the former only signed in. No argument or
//!   variable moves these locations: `--user-data-dir` (and
//!   `VSCODE_PORTABLE`, `VSCODE_APPDATA`) moves only the profile's state
//!   database, `--extensions-dir` only the extensions, and
//!   `CURSOR_CONFIG_DIR` only `permissions.json`. A private home or profile
//!   starts the app signed out.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use ah_process_output::ReliableOutput as _;

/// Cursor's macOS bundle identifier (ToDesktop's application id, which
/// Cursor kept after it left ToDesktop's runtime): the same for
/// `/Applications/Cursor.app` and `/Applications/Grok Build.app`.
pub const BUNDLE_ID: &str = "com.todesktop.230313mzl4w4u92";

/// Where the application is installed under each of its names, in the order
/// [`locate`] prefers them.
pub const BUNDLE_PATHS: [&str; 2] = ["/Applications/Cursor.app", "/Applications/Grok Build.app"];

/// The application's executable inside its bundle (`darwinExecutableName`
/// in `product.json`, `Cursor` under both names).
pub const EXECUTABLE: &str = "Contents/MacOS/Cursor";

/// The `cursor` command-line shim inside the bundle (VS Code's `code`
/// script under Cursor's name; the bundle also carries it as `code` and,
/// for Grok Build, `grok-build`).
pub const CLI_SHIM: &str = "Contents/Resources/app/bin/cursor";

/// The preferences domain the application's Chromium writes through
/// `cfprefsd`, which ignores `HOME` and `CFFIXED_USER_HOME`: an isolated
/// instance writes into the user's `~/Library/Preferences/<domain>.plist`.
pub const PREFERENCES_DOMAIN: &str = BUNDLE_ID;

/// The launchd job Squirrel.Mac's installer (`ShipIt`) runs as once an
/// update is downloaded: it installs the update over the bundle when the
/// last instance of the application quits.
pub const SHIPIT_JOB: &str = "com.todesktop.230313mzl4w4u92.ShipIt";

/// What the application logs in its `main.log` when `--disable-updates`
/// switched its update service off (`update#ctor` in Cursor 3.35.3 and
/// 3.35.4).
pub const UPDATES_DISABLED_LOG_LINE: &str = "update#ctor - updates are disabled by the environment";

/// A value of the bundle's `Info.plist` (`plutil -extract <key> raw`).
pub fn info_plist_value(bundle: &Path, key: &str) -> Option<String> {
    let output = std::process::Command::new("plutil")
        .args(["-extract", key, "raw"])
        .arg(bundle.join("Contents/Info.plist"))
        .reliable_output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}

/// Whether `bundle` is the Cursor application, whatever its name: its
/// `CFBundleIdentifier` is [`BUNDLE_ID`] and it has Cursor's executable.
pub fn is_cursor_bundle(bundle: &Path) -> bool {
    bundle.join(EXECUTABLE).is_file()
        && info_plist_value(bundle, "CFBundleIdentifier").as_deref() == Some(BUNDLE_ID)
}

/// The release of the application at `bundle`: its
/// `CFBundleShortVersionString` (for example `3.35.3`).
pub fn bundle_version(bundle: &Path) -> Option<String> {
    info_plist_value(bundle, "CFBundleShortVersionString")
}

/// The first of `candidates` that is the Cursor application
/// ([`is_cursor_bundle`]).
pub fn locate_among(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|bundle| is_cursor_bundle(bundle))
}

/// The installed Cursor application on macOS: [`BUNDLE_PATHS`], the same
/// names under the user's `~/Applications`, then whatever bundle Spotlight
/// knows by [`BUNDLE_ID`] (`mdfind`), each kept only when it is installed in
/// one of the two application folders ([`installed_bundle`]). The path
/// returned is the bundle's canonical path. `None` elsewhere, or when no
/// bundle is installed there.
pub fn locate() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let uid = current_uid()?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let folders = application_folders(home.as_deref());
    let mut candidates: Vec<PathBuf> = BUNDLE_PATHS.iter().map(PathBuf::from).collect();
    if let Some(home) = &home {
        for path in BUNDLE_PATHS {
            let name = Path::new(path).file_name().unwrap_or_default();
            candidates.push(home.join("Applications").join(name));
        }
    }
    candidates.extend(spotlight_bundles());
    locate_among(candidates.iter().filter_map(|candidate| {
        installed_bundle(candidate, &folders, uid, canonical_path, ownership_of)
    }))
}

/// Bundles Spotlight indexes with Cursor's identifier, wherever they are.
/// Spotlight also indexes copies that are not installed (an update
/// Squirrel.Mac staged under `~/Library/Caches`, a bundle in any folder that
/// happens to be named `Applications`), so [`locate`] keeps only those
/// [`installed_bundle`] accepts.
fn spotlight_bundles() -> Vec<PathBuf> {
    let Ok(output) = std::process::Command::new("mdfind")
        .arg(format!("kMDItemCFBundleIdentifier == '{BUNDLE_ID}'"))
        .reliable_output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout).lines().map(PathBuf::from).collect()
}

/// The system-wide application folder. It is compared as it is spelled:
/// [`installed_bundle`] compares it with a canonical parent, and on macOS
/// `/Applications` is its own canonical path.
pub const SYSTEM_APPLICATIONS: &str = "/Applications";

/// The owner and permission bits of a file or directory, as `stat(2)`
/// reports them (`st_uid`, `st_mode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ownership {
    /// The owner's user id.
    pub uid: u32,
    /// The mode, of which only the permission bits are read.
    pub mode: u32,
}

impl Ownership {
    /// Whether the owner is root or `current_uid`, and neither the group nor
    /// other users may write. `/Applications` itself is group-writable on
    /// macOS (`root:admin`, `0775`), so this is asked of the bundle and the
    /// files in it, never of the folder.
    pub fn is_trusted_by(self, current_uid: u32) -> bool {
        (self.uid == 0 || self.uid == current_uid) && self.mode & 0o022 == 0
    }
}

/// The folders an installed application is in: [`SYSTEM_APPLICATIONS`] and
/// the canonical path of `<home>/Applications` when `home` is absolute and
/// that folder exists.
pub fn application_folders(home: Option<&Path>) -> Vec<PathBuf> {
    let mut folders = vec![PathBuf::from(SYSTEM_APPLICATIONS)];
    if let Some(user) = home
        .filter(|home| home.is_absolute())
        .and_then(|home| canonical_path(&home.join("Applications")))
    {
        folders.push(user);
    }
    folders
}

/// `candidate`'s canonical path when it is an installed application bundle:
/// once every symbolic link on the way and at the bundle itself is resolved
/// (`canonicalize`), it is a `.app` directory directly inside one of
/// `folders` (whole paths compared, see [`application_folders`]), and its
/// owner and mode ([`Ownership::is_trusted_by`], read by `ownership` from
/// the canonical path) are trusted. `None` otherwise.
///
/// The filesystem is read only through `canonicalize` and `ownership`, so
/// the rule is tested with any layout and any owner.
pub fn installed_bundle(
    candidate: &Path,
    folders: &[PathBuf],
    current_uid: u32,
    canonicalize: impl Fn(&Path) -> Option<PathBuf>,
    ownership: impl Fn(&Path) -> Option<Ownership>,
) -> Option<PathBuf> {
    let bundle = canonicalize(candidate)?;
    let in_folder = bundle.parent().is_some_and(|parent| folders.iter().any(|f| f == parent));
    let is_app = bundle.extension().is_some_and(|ext| ext == "app");
    (in_folder && is_app && ownership(&bundle)?.is_trusted_by(current_uid)).then_some(bundle)
}

/// The file `relative` inside `bundle`, a canonical path [`installed_bundle`]
/// returned, when it is there under exactly that path (no symbolic link
/// inside the bundle leads elsewhere) with a trusted owner and mode
/// ([`Ownership::is_trusted_by`]). `None` otherwise.
pub fn installed_file_in(
    bundle: &Path,
    relative: &str,
    current_uid: u32,
    canonicalize: impl Fn(&Path) -> Option<PathBuf>,
    ownership: impl Fn(&Path) -> Option<Ownership>,
) -> Option<PathBuf> {
    let expected = bundle.join(relative);
    let file = canonicalize(&expected)?;
    (file == expected && ownership(&file)?.is_trusted_by(current_uid)).then_some(file)
}

/// The [`CLI_SHIM`] of `bundle`, as [`locate`] returned it, when it is a
/// regular file installed in the bundle ([`installed_file_in`]).
pub fn cli_shim(bundle: &Path) -> Option<PathBuf> {
    let shim = installed_file_in(
        bundle,
        CLI_SHIM,
        current_uid()?,
        canonical_path,
        ownership_of,
    )?;
    shim.is_file().then_some(shim)
}

/// The file-type bits of `st_mode` (`S_IFMT`) and the type of a regular
/// file (`S_IFREG`), as POSIX defines them
/// (<https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sys_stat.h.html>).
const MODE_TYPE_MASK: u32 = 0o170000;
const MODE_REGULAR_FILE: u32 = 0o100000;

/// A `cursor` command found on `PATH`, `candidate`, as the canonical path to
/// run, when the rule [`installed_bundle`] applies to the bundle holds for
/// it too: once every symbolic link is resolved (`canonicalize`), it is a
/// regular file whose owner is root or `current_uid` and which neither its
/// group nor other users may write ([`Ownership::is_trusted_by`], read by
/// `ownership` from the canonical path), and it lies inside none of
/// `session_dirs`, the canonical directories the session itself can write
/// (the launch's working directory, and its home when that is not the
/// user's own). Otherwise the reason it is not run.
///
/// The filesystem is read only through `canonicalize` and `ownership`, so
/// the rule is tested with any layout and any owner.
pub fn trusted_path_command(
    candidate: &Path,
    session_dirs: &[PathBuf],
    current_uid: u32,
    canonicalize: impl Fn(&Path) -> Option<PathBuf>,
    ownership: impl Fn(&Path) -> Option<Ownership>,
) -> Result<PathBuf, String> {
    let resolved = canonicalize(candidate)
        .ok_or_else(|| format!("{} cannot be resolved", candidate.display()))?;
    if let Some(dir) = session_dirs.iter().find(|dir| resolved.starts_with(dir)) {
        return Err(format!(
            "{} is inside {}, which the session can write",
            resolved.display(),
            dir.display()
        ));
    }
    let owner = ownership(&resolved)
        .ok_or_else(|| format!("the owner of {} cannot be read", resolved.display()))?;
    if owner.mode & MODE_TYPE_MASK != MODE_REGULAR_FILE {
        return Err(format!("{} is not a regular file", resolved.display()));
    }
    if !owner.is_trusted_by(current_uid) {
        return Err(format!(
            "{} is not owned by root or the current user, or its group or other users may \
             write it",
            resolved.display()
        ));
    }
    Ok(resolved)
}

/// The first of `candidates` (the `cursor` commands on `PATH`, in its
/// order) that [`trusted_path_command`] accepts, or the reason each one was
/// refused.
pub fn path_command_among<C, O>(
    candidates: impl IntoIterator<Item = PathBuf>,
    session_dirs: &[PathBuf],
    current_uid: u32,
    canonicalize: C,
    ownership: O,
) -> Result<PathBuf, Vec<String>>
where
    C: Fn(&Path) -> Option<PathBuf>,
    O: Fn(&Path) -> Option<Ownership>,
{
    let mut refused = Vec::new();
    for candidate in candidates {
        match trusted_path_command(
            &candidate,
            session_dirs,
            current_uid,
            &canonicalize,
            &ownership,
        ) {
            Ok(command) => return Ok(command),
            Err(reason) => refused.push(reason),
        }
    }
    Err(refused)
}

/// The `cursor` command on `PATH` that a launch may run when the session
/// can write `session_dirs` ([`path_command_among`]; the directories are
/// compared by their canonical paths, and one that does not exist holds
/// nothing), or why there is none. Only `PATH`'s absolute directories are
/// searched ([`path_candidates`]). On a system without file owners the
/// first `cursor` found there is taken.
pub fn path_command(session_dirs: &[PathBuf]) -> Result<PathBuf, String> {
    let path = std::env::var_os("PATH");
    let candidates = path_candidates(path.as_deref());
    let Some(uid) = current_uid() else {
        return candidates.into_iter().next().ok_or_else(|| "no `cursor` on PATH".to_string());
    };
    if candidates.is_empty() {
        return Err("no `cursor` on PATH".to_string());
    }
    let dirs: Vec<PathBuf> = session_dirs.iter().filter_map(|dir| canonical_path(dir)).collect();
    path_command_among(candidates, &dirs, uid, canonical_path, ownership_of)
        .map_err(|refused| refused.join("; "))
}

/// The directories of the `PATH` value `path` that a `cursor` may be taken
/// from: its absolute entries, in order. An empty entry names the current
/// directory and a relative one is resolved against it (POSIX, XBD 8.3,
/// <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/V1_chap08.html>),
/// and the launcher's own current directory need not be the launch's: the
/// daemon and the REST server start launches for other directories. Both
/// are therefore skipped.
pub fn absolute_path_dirs(path: &OsStr) -> Vec<PathBuf> {
    std::env::split_paths(path).filter(|dir| dir.is_absolute()).collect()
}

/// Every executable `cursor` in the absolute directories of the `PATH`
/// value `path` ([`absolute_path_dirs`]), in their order. None when `path`
/// is unset or names no absolute directory: an empty search list would
/// make the lookup fall back to the current directory.
pub fn path_candidates(path: Option<&OsStr>) -> Vec<PathBuf> {
    let dirs = path.map(absolute_path_dirs).unwrap_or_default();
    if dirs.is_empty() {
        return Vec::new();
    }
    let Ok(search) = std::env::join_paths(&dirs) else {
        return Vec::new();
    };
    // Every directory searched is absolute, so the working directory given
    // here resolves nothing; it is required by the signature only.
    which::which_in_all("cursor", Some(search), Path::new("/"))
        .map(Iterator::collect)
        .unwrap_or_default()
}

/// `path` with every symbolic link resolved (`realpath(3)`), or `None` when
/// it does not exist.
fn canonical_path(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

/// The owner and mode of `path` (followed when it is a link; the callers
/// pass canonical paths).
#[cfg(unix)]
fn ownership_of(path: &Path) -> Option<Ownership> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = std::fs::metadata(path).ok()?;
    Some(Ownership {
        uid: metadata.uid(),
        mode: metadata.mode(),
    })
}

#[cfg(not(unix))]
fn ownership_of(_path: &Path) -> Option<Ownership> {
    None
}

/// The real user id of this process (`getuid(2)`).
#[cfg(unix)]
fn current_uid() -> Option<u32> {
    // SAFETY: `getuid` takes no arguments and cannot fail.
    Some(unsafe { libc::getuid() })
}

#[cfg(not(unix))]
fn current_uid() -> Option<u32> {
    None
}

/// An update Squirrel.Mac has staged for the application at `bundle` in the
/// user's caches (`<home>/Library/Caches/<SHIPIT_JOB>/ShipItState.plist`,
/// whose `updateBundleURL` still exists): it is installed over `bundle` as
/// soon as the last instance of the application quits. Returns the staged
/// bundle's path.
pub fn staged_update(home: &Path) -> Option<PathBuf> {
    let state = home.join(format!("Library/Caches/{SHIPIT_JOB}/ShipItState.plist"));
    if !state.is_file() {
        return None;
    }
    let output = std::process::Command::new("plutil")
        .args(["-extract", "updateBundleURL", "raw"])
        .arg(&state)
        .reliable_output()
        .ok()?;
    let url = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let path = url.strip_prefix("file://")?;
    let path = PathBuf::from(percent_decode(path));
    path.exists().then_some(path)
}

/// `%XX` decoding of a `file://` URL's path (only what Squirrel.Mac writes:
/// spaces and the like); an invalid escape is kept as it is.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = (bytes[index] == b'%')
            .then(|| text.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = escaped {
            out.push(byte);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A profile of the application's own, under one directory: the `HOME` it
/// runs with, its Chromium `--user-data-dir` and its `--extensions-dir`.
#[derive(Clone, Debug)]
pub struct IsolatedProfile {
    pub home: PathBuf,
    pub user_data_dir: PathBuf,
    pub extensions_dir: PathBuf,
}

impl IsolatedProfile {
    /// The profile's directories under `root` (`home`, `user-data`,
    /// `extensions`), created empty. `root` should be a fresh temporary
    /// directory with a canonical path.
    pub fn create(root: &Path) -> std::io::Result<Self> {
        let profile = Self {
            home: root.join("home"),
            user_data_dir: root.join("user-data"),
            extensions_dir: root.join("extensions"),
        };
        for dir in [
            &profile.home,
            &profile.user_data_dir,
            &profile.extensions_dir,
        ] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(profile)
    }

    /// The instance's user settings file (`<user-data-dir>/User/settings.json`).
    pub fn settings_file(&self) -> PathBuf {
        self.user_data_dir.join("User/settings.json")
    }

    /// The instance's newest `main.log` (`<user-data-dir>/logs/<run>/main.log`).
    pub fn main_log(&self) -> Option<PathBuf> {
        let mut runs: Vec<PathBuf> = std::fs::read_dir(self.user_data_dir.join("logs"))
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.join("main.log").is_file())
            .collect();
        runs.sort();
        runs.pop().map(|run| run.join("main.log"))
    }
}

/// The switches Cursor 3.35.4's release build refuses to start with ("Release
/// builds don't allow debugger switches", `electronFuses.js` in its
/// `out/main.js`), besides `--inspect` and its variants: an isolated
/// instance passes none of them.
pub const REFUSED_DEBUGGER_SWITCHES: [&str; 2] =
    ["--remote-debugging-port", "--remote-debugging-pipe"];

/// A proxy no request gets through: the discard port on loopback, where
/// nothing listens, so every connection through it is refused.
pub const NO_NETWORK_PROXY: &str = "http://127.0.0.1:9";

/// The user settings an isolated instance starts with
/// ([`IsolatedProfile::settings_file`]): updates and telemetry off, every
/// extension's HTTP through [`NO_NETWORK_PROXY`], workspace trust off (an
/// untrusted folder runs in restricted mode, where the agent's extensions
/// that load commands and rules may not run), no welcome page.
pub fn isolated_settings() -> serde_json::Value {
    serde_json::json!({
        "update.mode": "none",
        "telemetry.telemetryLevel": "off",
        "http.proxy": NO_NETWORK_PROXY,
        "http.proxySupport": "override",
        "security.workspace.trust.enabled": false,
        "workbench.startupEditor": "none",
    })
}

/// The command that starts the application at `bundle` on `profile`, with
/// `workspace` open in a new window. It writes [`isolated_settings`] into
/// the profile first (refusing a settings file that is already there: an
/// instance never starts without them).
///
/// Every switch keeps the instance off the user's profile, login and
/// network, and off the installed application:
///
/// - `HOME` and `CFFIXED_USER_HOME` are the profile's home (its `~/.cursor`,
///   and `~/Library` logs and caches), `--user-data-dir` and
///   `--extensions-dir` the profile's.
/// - `--disable-updates`: Cursor's update service (3.35.3, 3.35.4) returns
///   before it sets a feed URL (`update#ctor - updates are disabled by the
///   environment`), and `update.mode` `none` is the setting's second layer.
///   The macOS updater is Squirrel.Mac's (Electron's `autoUpdater`, its
///   downloads through `NSURLSession`), which neither Chromium's proxy flag
///   nor the proxy variables reach, so only these two keep an instance from
///   downloading a release that `ShipIt` would install over the bundle.
/// - `--use-inmemory-secretstorage`, `--use-mock-keychain` and
///   `--password-store=basic`: no stored secret of the user's is read or
///   written.
/// - `--proxy-server`, the proxy variables and the `http.proxy` setting send
///   Chromium's, Node's and the extensions' HTTP to [`NO_NETWORK_PROXY`].
///   This is a convention the processes may ignore, not a boundary: a
///   caller that needs no network checks the processes' connections
///   ([`remote_connections`]).
///
/// No debugger switch is passed ([`REFUSED_DEBUGGER_SWITCHES`]): Cursor
/// 3.35.4's release build refuses to start with one. A caller reads the
/// window through the operating system's accessibility interface instead.
pub fn isolated_command(
    bundle: &Path,
    profile: &IsolatedProfile,
    workspace: &Path,
) -> std::io::Result<std::process::Command> {
    use std::io::Write as _;
    let settings = profile.settings_file();
    if let Some(dir) = settings.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&settings)?;
    file.write_all(isolated_settings().to_string().as_bytes())?;
    drop(file);

    let mut command = std::process::Command::new(bundle.join(EXECUTABLE));
    command
        .arg(format!(
            "--user-data-dir={}",
            profile.user_data_dir.display()
        ))
        .arg(format!(
            "--extensions-dir={}",
            profile.extensions_dir.display()
        ))
        .arg("--disable-updates")
        .arg("--disable-telemetry")
        .arg("--use-inmemory-secretstorage")
        .arg("--use-mock-keychain")
        .arg("--password-store=basic")
        .arg("--skip-welcome")
        .arg("--skip-release-notes")
        .arg("--disable-workspace-trust")
        .arg(format!("--proxy-server={NO_NETWORK_PROXY}"))
        .arg("--new-window")
        .arg(workspace)
        .env("HOME", &profile.home)
        .env("CFFIXED_USER_HOME", &profile.home)
        .env("HTTPS_PROXY", NO_NETWORK_PROXY)
        .env("HTTP_PROXY", NO_NETWORK_PROXY)
        .env("ALL_PROXY", NO_NETWORK_PROXY)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env_remove("ELECTRON_RUN_AS_NODE")
        .env_remove("VSCODE_IPC_HOOK_CLI")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    Ok(command)
}

/// The application running on a profile of its own ([`isolated_command`]).
pub struct IsolatedInstance {
    child: std::process::Child,
    profile: IsolatedProfile,
}

impl IsolatedInstance {
    /// Start the application at `bundle` on `profile` with `workspace` open.
    pub fn start(
        bundle: &Path,
        profile: &IsolatedProfile,
        workspace: &Path,
    ) -> std::io::Result<Self> {
        let child = isolated_command(bundle, profile, workspace)?.spawn()?;
        Ok(Self {
            child,
            profile: profile.clone(),
        })
    }

    /// The application's process id.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The profile the instance runs on.
    pub fn profile(&self) -> &IsolatedProfile {
        &self.profile
    }

    /// Every process of the instance ([`instance_processes`]).
    pub fn processes(&self) -> Vec<u32> {
        instance_processes(self.pid(), &self.profile.user_data_dir)
    }

    /// Stop the application and every process of the instance
    /// ([`Self::processes`]), and wait for the application to exit. Only
    /// these processes are signalled.
    pub fn stop(mut self) -> std::io::Result<()> {
        let processes = self.processes();
        terminate(self.pid());
        for _ in 0..40 {
            if self.child.try_wait()?.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        if self.child.try_wait()?.is_none() {
            self.child.kill()?;
            self.child.wait()?;
        }
        // Helpers that outlive the application (re-parented to launchd) are
        // stopped by PID once their command line still names this profile.
        std::thread::sleep(std::time::Duration::from_millis(500));
        let remaining = self.processes();
        for pid in processes.into_iter().chain(remaining) {
            if pid != self.pid() {
                terminate(pid);
            }
        }
        Ok(())
    }
}

/// Every process of an isolated instance whose application is `root_pid`:
/// the application, its descendants, and the processes whose command line
/// names the profile's `user_data_dir` (Chromium's crash handler is
/// re-parented to `launchd`). Only processes still running are returned.
pub fn instance_processes(root_pid: u32, user_data_dir: &Path) -> Vec<u32> {
    let mut sys = sysinfo::System::new();
    // A whole-table scan: the instance's processes are found by ancestry and
    // by command line, which no per-process query answers.
    #[allow(clippy::disallowed_methods)]
    sys.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All,
        true,
        sysinfo::ProcessRefreshKind::new().with_cmd(sysinfo::UpdateKind::Always),
    );
    let marker = user_data_dir.to_string_lossy().into_owned();
    let mut ours: Vec<u32> = vec![root_pid];
    loop {
        let before = ours.len();
        for (pid, process) in sys.processes() {
            let pid = pid.as_u32();
            if ours.contains(&pid) {
                continue;
            }
            let child_of_ours =
                process.parent().is_some_and(|parent| ours.contains(&parent.as_u32()));
            let names_profile =
                process.cmd().iter().any(|arg| arg.to_string_lossy().contains(&marker));
            if child_of_ours || names_profile {
                ours.push(pid);
            }
        }
        if ours.len() == before {
            break;
        }
    }
    ours.retain(|pid| sys.process(sysinfo::Pid::from_u32(*pid)).is_some());
    ours
}

/// `SIGTERM` to one process, never to a group, PID 0 or 1, or this process.
fn terminate(pid: u32) {
    if pid <= 1 || pid == std::process::id() {
        return;
    }
    let _ = std::process::Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// The network connections of `pids` whose remote end is not loopback, as
/// `lsof` prints them (`lsof -a -n -P -i -p <pids>`): one line per socket
/// with a remote address outside `127.0.0.0/8` and `::1`. A listening or
/// unconnected socket has no remote end and is not reported.
pub fn remote_connections(pids: &[u32]) -> std::io::Result<Vec<String>> {
    if pids.is_empty() {
        return Ok(Vec::new());
    }
    let list = pids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    let output = std::process::Command::new("lsof")
        .args(["-a", "-n", "-P", "-i", "-p", &list])
        .reliable_output()?;
    // `lsof` exits 1 when no socket matched, which is the expected answer.
    Ok(non_loopback_lines(&String::from_utf8_lossy(&output.stdout)))
}

/// The lines of an `lsof -n -P -i` listing whose `NAME` column has a remote
/// end (`local->remote`) outside loopback.
pub fn non_loopback_lines(listing: &str) -> Vec<String> {
    listing
        .lines()
        .skip(1)
        .filter(|line| {
            let Some((_, remote)) = line.split_once("->") else {
                return false;
            };
            let host = remote.split_whitespace().next().unwrap_or("");
            let host = host.rsplit_once(':').map_or(host, |(host, _port)| host);
            let host = host.trim_start_matches('[').trim_end_matches(']');
            !(host.starts_with("127.") || host == "::1" || host == "localhost")
        })
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a connection to a non-loopback address is reported; loopback
    /// in either family and a listening socket are not.
    #[test]
    fn non_loopback_lines_report_only_remote_connections() {
        let listing = "\
COMMAND   PID   USER   FD   TYPE DEVICE SIZE/OFF NODE NAME
Cursor  4711 user   30u  IPv4 0x1      0t0  TCP 127.0.0.1:52000->127.0.0.1:9 (ESTABLISHED)
Cursor  4711 user   31u  IPv6 0x2      0t0  TCP [::1]:52001->[::1]:52002 (ESTABLISHED)
Cursor  4711 user   32u  IPv4 0x3      0t0  TCP 127.0.0.1:9222 (LISTEN)
Cursor  4712 user   33u  IPv4 0x4      0t0  TCP 192.168.1.5:52003->104.18.1.1:443 (ESTABLISHED)
Cursor  4712 user   34u  IPv6 0x5      0t0  TCP [fe80::1]:52004->[2606:4700::1]:443 (SYN_SENT)
Cursor  4712 user   35u  IPv4 0x6      0t0  UDP 192.168.1.5:5353->224.0.0.251:5353
";
        let lines = non_loopback_lines(listing);
        assert_eq!(lines.len(), 3, "{lines:#?}");
        assert!(lines[0].contains("104.18.1.1:443"));
        assert!(lines[1].contains("2606:4700::1"));
        assert!(lines[2].contains("224.0.0.251"));
    }

    /// The settings file is written before the start, and an existing one
    /// is never overwritten (the instance would start without them).
    #[test]
    fn isolated_command_writes_its_settings_once() {
        let root = tempfile::tempdir().expect("tempdir");
        let profile = IsolatedProfile::create(root.path()).expect("profile");
        let bundle = root.path().join("Grok Build.app");
        let workspace = root.path().join("workspace");
        let command = isolated_command(&bundle, &profile, &workspace).expect("command");
        let settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(profile.settings_file()).unwrap())
                .unwrap();
        assert_eq!(settings, isolated_settings());
        assert_eq!(settings["update.mode"], "none");

        let args: Vec<String> =
            command.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        for expected in [
            format!("--user-data-dir={}", profile.user_data_dir.display()),
            format!("--extensions-dir={}", profile.extensions_dir.display()),
            "--disable-updates".to_string(),
            "--use-inmemory-secretstorage".to_string(),
            format!("--proxy-server={NO_NETWORK_PROXY}"),
            "--new-window".to_string(),
        ] {
            assert!(args.contains(&expected), "{expected} in {args:?}");
        }
        assert_eq!(args.last().map(PathBuf::from), Some(workspace.clone()));
        // Cursor 3.35.4 refuses to start with a debugger switch.
        for arg in &args {
            assert!(
                !REFUSED_DEBUGGER_SWITCHES.iter().any(|s| arg.starts_with(s))
                    && !arg.starts_with("--inspect"),
                "no debugger switch: {arg} in {args:?}"
            );
        }
        assert_eq!(command.get_program(), bundle.join(EXECUTABLE).as_os_str());
        let envs: Vec<(String, Option<String>)> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        for key in ["HOME", "CFFIXED_USER_HOME"] {
            assert!(
                envs.contains(&(key.to_string(), Some(profile.home.display().to_string()))),
                "{key} is the profile's home: {envs:?}"
            );
        }

        let again = isolated_command(&bundle, &profile, &workspace);
        assert!(
            again.is_err(),
            "a settings file already there is refused, not rewritten"
        );
    }

    /// A bundle is Cursor's by its identifier and executable, whatever its
    /// name; anything else is not chosen.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_bundle_is_found_by_its_identifier_not_its_name() {
        let root = tempfile::tempdir().expect("tempdir");
        let bundle = |name: &str, id: &str| {
            let bundle = root.path().join(name);
            std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
            std::fs::write(bundle.join(EXECUTABLE), "").unwrap();
            std::fs::write(
                bundle.join("Contents/Info.plist"),
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
                     <key>CFBundleIdentifier</key><string>{id}</string>\
                     <key>CFBundleShortVersionString</key><string>9.8.7</string>\
                     </dict></plist>\n"
                ),
            )
            .unwrap();
            bundle
        };
        let other = bundle("Cursor.app", "com.example.not-cursor");
        let renamed = bundle("Grok Build.app", BUNDLE_ID);
        let missing = root.path().join("Missing.app");
        assert_eq!(
            locate_among([missing, other.clone(), renamed.clone()]),
            Some(renamed.clone())
        );
        assert_eq!(locate_among([other]), None);
        assert_eq!(bundle_version(&renamed).as_deref(), Some("9.8.7"));
    }

    /// A canonical temporary root, so that paths built under it compare
    /// with what `canonicalize` returns (macOS's temporary folder is below a
    /// symbolic link).
    #[cfg(unix)]
    fn canonical_tempdir() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(tmp.path()).expect("canonical tempdir");
        (tmp, root)
    }

    /// An empty `.app` directory at `path` with `mode`.
    #[cfg(unix)]
    fn app_dir(path: &Path, mode: u32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::create_dir_all(path).expect("bundle dir");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        path.to_path_buf()
    }

    /// Only a bundle directly inside `/Applications` or the user's
    /// `~/Applications`, compared as canonical whole paths, is installed: a
    /// folder elsewhere that is merely named `Applications`, one reached
    /// through a symbolic link, and a bundle that is itself a link to a
    /// bundle outside are not.
    #[cfg(unix)]
    #[test]
    fn a_bundle_is_installed_only_in_the_system_or_user_applications_folder() {
        let (_tmp, root) = canonical_tempdir();
        let home = root.join("home");
        let user_apps = home.join("Applications");
        std::fs::create_dir_all(&user_apps).unwrap();
        let folders = application_folders(Some(&home));
        assert_eq!(
            folders,
            vec![PathBuf::from("/Applications"), user_apps.clone()]
        );
        // SAFETY: `getuid` cannot fail.
        let uid = unsafe { libc::getuid() };
        let accepted = |candidate: &Path| {
            installed_bundle(candidate, &folders, uid, canonical_path, ownership_of)
        };

        // Folders that are merely named `Applications`.
        let lookalike_top = app_dir(&root.join("Applications/X.app"), 0o755);
        let lookalike_work = app_dir(&root.join("work/Applications/X.app"), 0o755);
        assert_eq!(accepted(&lookalike_top), None);
        assert_eq!(accepted(&lookalike_work), None);

        let good = app_dir(&user_apps.join("X.app"), 0o755);
        assert_eq!(accepted(&good), Some(good.clone()));
        let spelled_relative = home.join("work/../Applications/X.app");
        std::fs::create_dir_all(home.join("work")).unwrap();
        assert_eq!(accepted(&spelled_relative), Some(good.clone()));

        // A symbolic link to a folder elsewhere, named `Applications`, and a
        // link on the way to one.
        let elsewhere = root.join("elsewhere");
        app_dir(&elsewhere.join("X.app"), 0o755);
        std::fs::create_dir_all(root.join("linked")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join("linked/Applications")).unwrap();
        assert_eq!(accepted(&root.join("linked/Applications/X.app")), None);
        std::os::unix::fs::symlink(root.join("work"), root.join("via")).unwrap();
        assert_eq!(accepted(&root.join("via/Applications/X.app")), None);

        // A bundle in the user's folder that is a link to one outside.
        let outside = app_dir(&root.join("outside/Cursor.app"), 0o755);
        std::os::unix::fs::symlink(&outside, user_apps.join("Cursor.app")).unwrap();
        assert_eq!(accepted(&user_apps.join("Cursor.app")), None);

        // Not a bundle, or not there.
        app_dir(&user_apps.join("NotABundle"), 0o755);
        assert_eq!(accepted(&user_apps.join("NotABundle")), None);
        assert_eq!(accepted(&user_apps.join("Missing.app")), None);

        // Whole paths, as spelled, through the injected readers: the system
        // folder is accepted, a lookalike folder name is not.
        let as_spelled = |path: &Path| Some(path.to_path_buf());
        let root_owned = |_: &Path| {
            Some(Ownership {
                uid: 0,
                mode: 0o755,
            })
        };
        for (candidate, expected) in [
            ("/Applications/X.app", true),
            ("/Applications/Sub/X.app", false),
            ("/tmp/Applications/X.app", false),
            ("/private/tmp/Applications/X.app", false),
            ("/Users/Applications/X.app", false),
            ("Applications/X.app", false),
        ] {
            let found =
                installed_bundle(Path::new(candidate), &folders, uid, as_spelled, root_owned);
            assert_eq!(found.is_some(), expected, "{candidate}");
        }

        // A relative home names no user folder.
        assert_eq!(
            application_folders(Some(Path::new("home"))),
            vec![PathBuf::from("/Applications")]
        );
    }

    /// A bundle is installed only when root or the current user owns it and
    /// neither its group nor other users may write it.
    #[cfg(unix)]
    #[test]
    fn a_bundle_must_be_owned_by_root_or_the_user_and_not_writable_by_others() {
        let (_tmp, root) = canonical_tempdir();
        let home = root.join("home");
        let user_apps = home.join("Applications");
        std::fs::create_dir_all(&user_apps).unwrap();
        let folders = application_folders(Some(&home));
        // SAFETY: `getuid` cannot fail.
        let uid = unsafe { libc::getuid() };
        let accepted = |candidate: &Path| {
            installed_bundle(candidate, &folders, uid, canonical_path, ownership_of)
        };

        let group_writable = app_dir(&user_apps.join("GroupWritable.app"), 0o775);
        let other_writable = app_dir(&user_apps.join("OtherWritable.app"), 0o757);
        let private = app_dir(&user_apps.join("Private.app"), 0o700);
        assert_eq!(accepted(&group_writable), None);
        assert_eq!(accepted(&other_writable), None);
        assert_eq!(accepted(&private), Some(private.clone()));

        // Owners a test cannot set up on disk, through the injected reader.
        let owned_by = |owner: u32, mode: u32| {
            installed_bundle(&private, &folders, uid, canonical_path, move |_: &Path| {
                Some(Ownership { uid: owner, mode })
            })
        };
        assert_eq!(owned_by(0, 0o755), Some(private.clone()), "root");
        assert_eq!(owned_by(uid, 0o755), Some(private.clone()), "the user");
        assert_eq!(owned_by(uid.wrapping_add(1), 0o755), None, "another user");
        assert_eq!(owned_by(0, 0o775), None, "root, group-writable");
        assert_eq!(owned_by(0, 0o757), None, "root, other-writable");
        assert_eq!(
            installed_bundle(&private, &folders, uid, canonical_path, |_: &Path| None),
            None,
            "an owner that cannot be read"
        );
    }

    /// The command-line shim is taken only from inside the installed bundle,
    /// under the same owner and mode rule: not through a symbolic link, not
    /// when writable by others.
    #[cfg(unix)]
    #[test]
    fn the_cli_shim_is_taken_only_from_inside_the_installed_bundle() {
        use std::os::unix::fs::PermissionsExt as _;
        let (_tmp, root) = canonical_tempdir();
        // SAFETY: `getuid` cannot fail.
        let uid = unsafe { libc::getuid() };
        let shim_of =
            |bundle: &Path| installed_file_in(bundle, CLI_SHIM, uid, canonical_path, ownership_of);
        let with_shim = |name: &str, mode: u32| {
            let bundle = app_dir(&root.join("Applications").join(name), 0o755);
            let shim = bundle.join(CLI_SHIM);
            std::fs::create_dir_all(shim.parent().unwrap()).unwrap();
            std::fs::write(&shim, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(mode)).unwrap();
            (bundle, shim)
        };

        let (good, shim) = with_shim("Good.app", 0o755);
        assert_eq!(shim_of(&good), Some(shim));
        let (writable, _) = with_shim("Writable.app", 0o775);
        assert_eq!(shim_of(&writable), None);

        // The shim, or a directory on its way inside the bundle, is a link.
        let outside = root.join("outside");
        std::fs::create_dir_all(outside.join("app/bin")).unwrap();
        std::fs::write(outside.join("app/bin/cursor"), "#!/bin/sh\n").unwrap();
        let linked_shim = app_dir(&root.join("Applications/LinkedShim.app"), 0o755);
        std::fs::create_dir_all(linked_shim.join("Contents/Resources/app/bin")).unwrap();
        std::os::unix::fs::symlink(outside.join("app/bin/cursor"), linked_shim.join(CLI_SHIM))
            .unwrap();
        assert_eq!(shim_of(&linked_shim), None);
        let linked_dir = app_dir(&root.join("Applications/LinkedDir.app"), 0o755);
        std::fs::create_dir_all(linked_dir.join("Contents")).unwrap();
        std::os::unix::fs::symlink(&outside, linked_dir.join("Contents/Resources")).unwrap();
        assert_eq!(shim_of(&linked_dir), None);
        let empty = app_dir(&root.join("Applications/Empty.app"), 0o755);
        assert_eq!(shim_of(&empty), None);
    }

    /// A `cursor` found on `PATH` is run only under the rule an installed
    /// bundle's shim follows, and never from a directory the session can
    /// write: one in the workspace's tool directory is refused (and a later
    /// one on `PATH` taken), and so are a link into the workspace, a
    /// group-writable one, a directory and one another user owns.
    #[cfg(unix)]
    #[test]
    fn a_cursor_on_path_is_run_only_when_the_session_cannot_write_it() {
        use std::os::unix::fs::PermissionsExt as _;
        let (_tmp, root) = canonical_tempdir();
        // SAFETY: `getuid` cannot fail.
        let uid = unsafe { libc::getuid() };
        let command = |path: PathBuf, mode: u32| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        };
        let workspace = root.join("ws");
        let in_workspace = command(workspace.join("node_modules/.bin/cursor"), 0o755);
        let good = command(root.join("bin/cursor"), 0o755);
        let group_writable = command(root.join("shared/cursor"), 0o775);
        let link_into_workspace = root.join("links/cursor");
        std::fs::create_dir_all(link_into_workspace.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&in_workspace, &link_into_workspace).unwrap();
        let directory = root.join("dirs/cursor");
        std::fs::create_dir_all(&directory).unwrap();
        let session_dirs = vec![workspace.clone()];
        let among = |candidates: &[&PathBuf]| {
            path_command_among(
                candidates.iter().map(|c| (*c).clone()),
                &session_dirs,
                uid,
                canonical_path,
                ownership_of,
            )
        };

        assert_eq!(among(&[&good]), Ok(good.clone()));
        assert_eq!(among(&[&in_workspace, &good]), Ok(good.clone()));
        for (refused, reason) in [
            (&in_workspace, "which the session can write"),
            (&link_into_workspace, "which the session can write"),
            (&group_writable, "may write it"),
            (&directory, "not a regular file"),
        ] {
            let reasons = among(&[refused]).expect_err(&refused.display().to_string());
            assert_eq!(reasons.len(), 1, "{reasons:?}");
            assert!(
                reasons[0].contains(reason),
                "{}: {reasons:?}",
                refused.display()
            );
        }
        assert_eq!(among(&[]), Err(Vec::new()));

        // Owners a test cannot set up on disk, through the injected reader.
        let owned_by = |owner: u32| {
            trusted_path_command(
                &good,
                &session_dirs,
                uid,
                canonical_path,
                move |_: &Path| {
                    Some(Ownership {
                        uid: owner,
                        mode: MODE_REGULAR_FILE | 0o755,
                    })
                },
            )
        };
        assert_eq!(owned_by(0), Ok(good.clone()), "root");
        assert!(owned_by(uid.wrapping_add(1)).is_err(), "another user");
    }

    /// An empty or relative `PATH` entry names a directory relative to the
    /// launcher's own current directory, which need not be the launch's, so
    /// only the absolute entries are searched for `cursor`, in their order.
    #[test]
    fn empty_and_relative_path_entries_are_not_searched() {
        let (sep, good, other) = if cfg!(windows) {
            (";", r"C:\good", r"C:\other")
        } else {
            (":", "/good", "/other")
        };
        let dirs = |path: String| absolute_path_dirs(OsStr::new(&path));
        for path in [
            format!("{sep}{good}"),
            format!("bin{sep}{good}"),
            format!("{good}{sep}"),
            format!(".{sep}bin{sep}..{sep}{good}{sep}{sep}"),
        ] {
            assert_eq!(dirs(path.clone()), vec![PathBuf::from(good)], "{path:?}");
        }
        assert_eq!(
            dirs(format!("{other}{sep}bin{sep}{good}")),
            vec![PathBuf::from(other), PathBuf::from(good)]
        );
        for path in ["", "bin", sep] {
            assert!(dirs(path.to_string()).is_empty(), "{path:?}");
        }
    }

    /// The lookup over a real directory: with `PATH` `:<dir>` or
    /// `bin:<dir>`, the one `cursor` found is the one in `<dir>`, and a
    /// `PATH` with no absolute entry finds none rather than searching the
    /// current directory.
    #[cfg(unix)]
    #[test]
    fn a_cursor_is_looked_up_only_in_absolute_path_directories() {
        use std::os::unix::fs::PermissionsExt as _;
        let (_tmp, root) = canonical_tempdir();
        let good = root.join("good");
        std::fs::create_dir_all(&good).unwrap();
        let cursor = good.join("cursor");
        std::fs::write(&cursor, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&cursor, std::fs::Permissions::from_mode(0o755)).unwrap();
        let good = good.display();
        for path in [format!(":{good}"), format!("bin:{good}"), format!("{good}")] {
            assert_eq!(
                path_candidates(Some(OsStr::new(&path))),
                vec![cursor.clone()],
                "{path:?}"
            );
        }
        for path in ["", ":", "bin", "bin:."] {
            assert!(
                path_candidates(Some(OsStr::new(path))).is_empty(),
                "{path:?}"
            );
        }
        assert!(path_candidates(None).is_empty());
    }

    #[test]
    fn percent_decode_keeps_invalid_escapes() {
        assert_eq!(
            percent_decode("/Library/Caches/update.x/Grok%20Build.app/"),
            "/Library/Caches/update.x/Grok Build.app/"
        );
        assert_eq!(percent_decode("100%zz"), "100%zz");
    }
}
