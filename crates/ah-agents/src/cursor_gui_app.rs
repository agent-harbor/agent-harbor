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
/// knows by [`BUNDLE_ID`] in an `Applications` folder (`mdfind`). `None`
/// elsewhere, or when no bundle is installed.
pub fn locate() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let mut candidates: Vec<PathBuf> = BUNDLE_PATHS.iter().map(PathBuf::from).collect();
    if let Some(home) = std::env::var_os("HOME") {
        for path in BUNDLE_PATHS {
            let name = Path::new(path).file_name().unwrap_or_default();
            candidates.push(Path::new(&home).join("Applications").join(name));
        }
    }
    candidates.extend(spotlight_bundles());
    locate_among(candidates)
}

/// Bundles Spotlight indexes with Cursor's identifier, kept only inside an
/// `Applications` folder: an update Squirrel.Mac staged under
/// `~/Library/Caches` carries the same identifier and is not installed.
fn spotlight_bundles() -> Vec<PathBuf> {
    let Ok(output) = std::process::Command::new("mdfind")
        .arg(format!("kMDItemCFBundleIdentifier == '{BUNDLE_ID}'"))
        .reliable_output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(PathBuf::from)
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "app")
                && path.parent().and_then(Path::file_name).is_some_and(|dir| dir == "Applications")
        })
        .collect()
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

    #[test]
    fn percent_decode_keeps_invalid_escapes() {
        assert_eq!(
            percent_decode("/Library/Caches/update.x/Grok%20Build.app/"),
            "/Library/Caches/update.x/Grok Build.app/"
        );
        assert_eq!(percent_decode("100%zz"), "100%zz");
    }
}
