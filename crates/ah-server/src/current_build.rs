// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The host's **current** Agent Harbor build, and the rules that keep a client
//! from replacing it (`specs/Live-Upgrades.md` § Daemon replacement (LU-M2)).
//!
//! A payload identity ([`crate::client::EnsureDaemonOptions::expected_version`])
//! says only whether two builds are the same; it cannot say which is newer.
//! "Current" is the separate fact that orders them: the runtime root the
//! activation store's `current.json` names (`specs/Packaging.md` § Upgrade
//! compatible runtime layout). `ah server activate-installed-version`, which
//! the Home Manager module runs on every switch, moves it. A host whose
//! environment names no activation store (`AH_ACTIVATION_STORE`) has no
//! current build, and the identity policy alone applies, as before.
//!
//! A store governs the one daemon it was activated for: the activation
//! records that daemon's PID file in the current pointer's metadata
//! ([`PID_FILE_METADATA_KEY`]), and [`CurrentBuild::governs`] compares it. A
//! process whose environment inherited the user's store but that runs a
//! daemon of its own (a test, an isolated `AH_HOME`) is not governed by it.
//!
//! Two rules follow, and both exist because long-lived sessions keep running
//! the build they were launched with
//! (`issues/2026-11-02-an-agent-session-keeps-calling-the-ah-it-was-launched-with-after-the-host-upgrades.org`):
//!
//! - **A client never replaces the current daemon** ([`decide_replacement`]).
//!   An older build's client uses it; so does a client of the current build
//!   whose host tools differ (`specs/Live-Upgrades.md` OD-18 (b)).
//! - **A daemon is started from the current build**
//!   ([`CurrentBuild::spawn_args_from_current`]), whatever build the spawning
//!   process runs, so a recorder of an old session cannot bring an old daemon
//!   back.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::pidfile::{DaemonPidFile, ExecutableIdentity};

/// The environment variable that names the host's activation store, as the
/// Home Manager module and the systemd units set it.
pub const ACTIVATION_STORE_ENV: &str = "AH_ACTIVATION_STORE";

/// The current pointer's metadata key naming the PID file of the daemon the
/// activation handed over (`ah server activate-installed-version`).
pub const PID_FILE_METADATA_KEY: &str = "daemon_pid_file";

/// The current pointer's metadata key naming the version id of the build it
/// points to (`ah server activate-installed-version`).
pub const VERSION_METADATA_KEY: &str = "version_id";

/// The runtime root of the host's current Agent Harbor build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentBuild {
    /// Canonical runtime root (a Nix store path, or an activation-store
    /// version directory).
    root: PathBuf,
    /// The PID file of the daemon the store was activated for, when the
    /// activation recorded one.
    daemon_pid_file: Option<PathBuf>,
    /// The version id the activation recorded ([`VERSION_METADATA_KEY`]),
    /// when it recorded one.
    version: Option<String>,
}

/// What the environment says about the current build, for one daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CurrentLookup {
    /// No activation store, no current pointer, or a store that governs
    /// another daemon: the identity policy alone applies.
    None,
    /// The current build, which governs the daemon asked about.
    Current(CurrentBuild),
    /// The store exists but its current pointer cannot be read. A client
    /// keeps whatever daemon runs rather than risk replacing the current one
    /// with an older build; nothing is rewritten.
    Unreadable(String),
}

/// The environment variables a build's launcher derives from its own install
/// (`nix/lib/agent-harbor-wrapper.nix` keeps an inherited value over its
/// own), or a spawner computes for its own executable. A daemon started from
/// the current build must not inherit them from an older one.
const BUILD_SCOPED_ENV: &[&str] = &[
    "AH_DAEMON_PAYLOAD_VERSION",
    "AH_RUNTIME_GC_ROOT",
    "AH_RUNTIME_ROOT_CHANNEL",
    "AH_LIB_DIR",
    "AH_LIB_DIR_PACKAGE_DEFAULT",
    "AH_SANDBOX_TOOLS_DIR",
];

/// The argv and the complete environment for starting a daemon from the
/// current build ([`CurrentBuild::daemon_spawn`]). Spawn it with
/// `crate::spawn::spawn_detached_exact_env`: the environment already
/// includes what the spawning process would have passed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonSpawn {
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
}

impl CurrentBuild {
    /// [`CurrentLookup`] for the daemon whose PID file is `pid_file`, from the
    /// activation store named by [`ACTIVATION_STORE_ENV`].
    pub fn lookup_for_daemon(pid_file: &Path) -> CurrentLookup {
        let Some(store) = std::env::var_os(ACTIVATION_STORE_ENV).filter(|value| !value.is_empty())
        else {
            return CurrentLookup::None;
        };
        match Self::read_store(Path::new(&store)) {
            Ok(Some(build)) if build.governs(pid_file) => CurrentLookup::Current(build),
            Ok(_) => CurrentLookup::None,
            Err(reason) => CurrentLookup::Unreadable(reason),
        }
    }

    /// The current build governing the daemon whose PID file is `pid_file`,
    /// if one does ([`Self::lookup_for_daemon`]).
    pub fn for_daemon(pid_file: &Path) -> Option<Self> {
        match Self::lookup_for_daemon(pid_file) {
            CurrentLookup::Current(build) => Some(build),
            CurrentLookup::None | CurrentLookup::Unreadable(_) => None,
        }
    }

    /// The current build of the activation store at `store`, read without
    /// taking the store's mutation lock or creating anything: a client may run
    /// where the store is read-only (a sandbox), and runs this on every spawn.
    /// `Ok(None)`: no store or no current pointer. `Err`: a store that exists
    /// but whose pointer cannot be read.
    pub fn read_store(store: &Path) -> Result<Option<Self>, String> {
        if !store.is_dir() {
            return Ok(None);
        }
        let current_json = store.join("current.json");
        match std::fs::read(&current_json) {
            Ok(bytes) => {
                let current: ah_activation_store::CurrentRuntime =
                    serde_json::from_slice(&bytes)
                        .map_err(|error| format!("{}: {error}", current_json.display()))?;
                let daemon_pid_file =
                    current.metadata.get(PID_FILE_METADATA_KEY).map(PathBuf::from);
                let version = current.metadata.get(VERSION_METADATA_KEY).cloned();
                return Self::from_root(&current.root)
                    .map(|build| {
                        Some(Self {
                            daemon_pid_file,
                            version,
                            ..build
                        })
                    })
                    .ok_or_else(|| {
                        format!("current root {} does not exist", current.root.display())
                    });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{}: {error}", current_json.display())),
        }
        // An older store keeps only a `current` link to a version directory.
        let pointer = store.join("current");
        match std::fs::read_link(&pointer) {
            Ok(target) => {
                let target = if target.is_absolute() {
                    target
                } else {
                    store.join(target)
                };
                Self::from_root(&target)
                    .map(Some)
                    .ok_or_else(|| format!("current root {} does not exist", target.display()))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("{}: {error}", pointer.display())),
        }
    }

    /// A current build rooted at `root`, if `root` exists, governing any daemon.
    pub fn from_root(root: &Path) -> Option<Self> {
        root.canonicalize().ok().map(|root| Self {
            root,
            daemon_pid_file: None,
            version: None,
        })
    }

    /// Whether this build governs the daemon whose PID file is `pid_file`: the
    /// one its activation recorded, or, for an activation that recorded none
    /// (it predates the record), the user's default daemon only. A test or
    /// an isolated `AH_HOME` that inherited the user's store has its own.
    pub fn governs(&self, pid_file: &Path) -> bool {
        match self.daemon_pid_file.as_deref() {
            Some(recorded) => same_file_path(recorded, pid_file),
            None => same_file_path(&crate::paths::default_pid_file_path(), pid_file),
        }
    }

    /// The canonical runtime root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The build's version as a person reads it: the version id its
    /// activation recorded, else the runtime root's name (a Nix store path's
    /// `<hash>-agent-harbor-<version>`, an activation store's version
    /// directory).
    pub fn version(&self) -> String {
        self.version.clone().unwrap_or_else(|| {
            self.root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.root.display().to_string())
        })
    }

    /// Whether `executable` belongs to this build: its path, or its canonical
    /// path, lies under the runtime root (a launcher may be a link out of
    /// it), or its canonical path lies beside the file the root's launcher
    /// resolves to. The last covers a root whose `bin/ah` links into another
    /// package (a Nix package that only links Agent Harbor's `bin`): the
    /// daemon it starts identifies itself by the canonical path, which is
    /// never under that root. Only that one directory counts, not the package
    /// or prefix it lies in, which could be as wide as `/usr/local`.
    pub fn contains(&self, executable: &Path) -> bool {
        if executable.is_absolute() && executable.starts_with(&self.root) {
            return true;
        }
        let Ok(executable) = executable.canonicalize() else {
            return false;
        };
        executable.starts_with(&self.root)
            || launcher_file(&self.root)
                .is_some_and(|launcher| launcher.parent() == executable.parent())
    }

    /// Whether `root`, a runtime root another process names
    /// (`AH_RUNTIME_ROOT`, a runner's live reference), is this build's: it
    /// lies under this one, or its launcher is the same file, as that of a
    /// package linking another one's `bin` is.
    pub fn is_runtime_root(&self, root: &Path) -> bool {
        self.contains(root) || same_launcher(&self.root, root)
    }

    /// The build's `ah` launcher (`<root>/bin/ah`), if it exists.
    pub fn launcher(&self) -> Option<PathBuf> {
        let launcher = self.root.join("bin").join(AH_EXECUTABLE);
        launcher.is_file().then_some(launcher)
    }

    /// `path` (a `PATH` value) without the fixed directories whose `ah`
    /// belongs to another build: an older launcher prepends its own store
    /// directory (`nix/lib/agent-harbor-wrapper.nix`), and a daemon of this
    /// build that inherited it would hand that build to every session it
    /// launches. A directory reached through a link (`~/.nix-profile/bin`) is
    /// kept whatever its `ah` is now: it follows the host.
    pub fn scrub_path(&self, path: &OsStr) -> OsString {
        let kept: Vec<PathBuf> = std::env::split_paths(path)
            .filter(|dir| {
                let ah = dir.join(AH_EXECUTABLE);
                let fixed = dir.is_absolute() && dir.canonicalize().is_ok_and(|real| &real == dir);
                !(fixed && ah.is_file() && !self.contains(&ah))
            })
            .collect();
        std::env::join_paths(kept).unwrap_or_else(|_| path.to_os_string())
    }

    /// How to start a daemon from this build in place of `spawn_args`, which
    /// name another executable; `None` when `spawn_args` already run this
    /// build or it has no launcher.
    ///
    /// The launcher replaces `spawn_args[0]`. The environment is the spawning
    /// process's, then `spawn_env`, with what belongs to the spawning build
    /// replaced: `AH_BIN` and `AH_RUNTIME_ROOT` name this build (the daemon
    /// identifies itself by `AH_BIN` and launches its sessions with it), the
    /// installed-version names follow the root (as the hand-over successor's
    /// do), [`BUILD_SCOPED_ENV`] is dropped so the launcher derives it again,
    /// and `PATH` loses other builds' `ah` directories ([`Self::scrub_path`]).
    pub fn daemon_spawn(
        &self,
        spawn_args: &[OsString],
        spawn_env: &[(OsString, OsString)],
    ) -> Option<DaemonSpawn> {
        let executable = spawn_args.first()?;
        if self.contains(Path::new(executable)) {
            return None;
        }
        let launcher = self.launcher()?;
        let mut args = spawn_args.to_vec();
        args[0] = launcher.into_os_string();
        let env = self.launch_environment(spawn_env)?;
        Some(DaemonSpawn { args, env })
    }

    /// The complete environment for running this build's launcher from a
    /// process of another build: this process's environment, then `spawn_env`,
    /// with what belongs to the running build replaced (see
    /// [`Self::daemon_spawn`]). `None` when the build has no launcher. A daemon
    /// spawn and a viewer upgrade (`ah session attach --resume-viewer`) share
    /// it, so both start the new build as its own launcher would.
    pub fn launch_environment(
        &self,
        spawn_env: &[(OsString, OsString)],
    ) -> Option<Vec<(OsString, OsString)>> {
        let launcher = self.launcher()?;
        let mut env: Vec<(OsString, OsString)> = Vec::new();
        for (key, value) in std::env::vars_os().chain(spawn_env.iter().cloned()) {
            env.retain(|(existing, _)| existing != &key);
            env.push((key, value));
        }
        let replaced = [
            "AH_BIN",
            "AH_RUNTIME_ROOT",
            "AH_RUNTIME_VERSION",
            "AH_RUNNER_VERSION",
            "PATH",
        ];
        let path = env
            .iter()
            .find(|(key, _)| key == "PATH")
            .map(|(_, value)| self.scrub_path(value));
        env.retain(|(key, _)| {
            let key = key.to_string_lossy();
            !BUILD_SCOPED_ENV.contains(&key.as_ref()) && !replaced.contains(&key.as_ref())
        });
        env.push(("AH_BIN".into(), launcher.into_os_string()));
        env.push(("AH_RUNTIME_ROOT".into(), self.root.clone().into_os_string()));
        if let Some(name) = self.root.file_name() {
            env.push(("AH_RUNTIME_VERSION".into(), name.to_os_string()));
            env.push(("AH_RUNNER_VERSION".into(), name.to_os_string()));
        }
        if let Some(path) = path {
            env.push(("PATH".into(), path));
        }
        Some(env)
    }
}

/// The file `<root>/bin/ah` resolves to, if there is one.
fn launcher_file(root: &Path) -> Option<PathBuf> {
    root.join("bin")
        .join(AH_EXECUTABLE)
        .canonicalize()
        .ok()
        .filter(|launcher| launcher.is_file())
}

/// Whether the runtime roots `a` and `b` have one launcher: `bin/ah` of both
/// resolves to the same file.
pub fn same_launcher(a: &Path, b: &Path) -> bool {
    launcher_file(a).is_some_and(|launcher| launcher_file(b) == Some(launcher))
}

/// The package that really holds the launcher of the installed version at
/// `installed_root`, for the activation to record as the current root.
///
/// That is `installed_root` itself, unless its `bin/ah` links into a sibling
/// package (`<store>/<package>/bin/ah`, `installed_root` being
/// `<store>/<other>`): then the sibling. Clients that predate the last rule
/// of [`CurrentBuild::contains`] recognize a daemon only under the recorded
/// root. Anything but a sibling keeps `installed_root`: a prefix such as
/// `/usr/local` is no package, and every executable under a recorded root
/// counts as the current build.
pub fn launcher_package(installed_root: &Path) -> PathBuf {
    let sibling = || {
        let own = installed_root.canonicalize().ok()?;
        let launcher = launcher_file(installed_root)?;
        let bin = launcher.parent().filter(|dir| dir.ends_with("bin"))?;
        let package = bin.parent()?;
        (launcher.file_name() == Some(OsStr::new(AH_EXECUTABLE))
            && package != own
            && package.parent() == own.parent())
        .then(|| package.to_path_buf())
    };
    sibling().unwrap_or_else(|| installed_root.to_path_buf())
}

/// The file name of the `ah` executable.
const AH_EXECUTABLE: &str = if cfg!(windows) { "ah.exe" } else { "ah" };

/// Whether two paths name the same file, comparing their canonical parent
/// directories (the file itself may not exist yet).
fn same_file_path(a: &Path, b: &Path) -> bool {
    fn normalize(path: &Path) -> PathBuf {
        match (
            path.parent().and_then(|parent| parent.canonicalize().ok()),
            path.file_name(),
        ) {
            (Some(parent), Some(name)) => parent.join(name),
            _ => path.to_path_buf(),
        }
    }
    normalize(a) == normalize(b)
}

/// A payload version without its `|bin:…` part: the release version and the
/// runtime tools, which a wrapper and the binary it execs share. Two clients
/// of one binary file may publish different `bin:` parts (one names the Nix
/// wrapper, one the binary), so [`runs_this_package`] decides about the file
/// and this about everything else.
pub fn payload_version_without_binary(payload_version: &str) -> String {
    let Some((release, rest)) = payload_version.split_once("|bin:") else {
        return payload_version.to_string();
    };
    match rest.split_once("|runtime-tools:") {
        Some((_, tools)) => format!("{release}|runtime-tools:{tools}"),
        None => release.to_string(),
    }
}

/// The identity executable a payload version names
/// (`ah_cli::daemon::payload_version_for_executable`:
/// `<version>|bin:<canonical path>:<numeric fields…>[|runtime-tools:…]`), or
/// `None` for a version without a binary part.
pub fn payload_identity_executable(payload_version: &str) -> Option<PathBuf> {
    let (_, binary) = payload_version.split_once("|bin:")?;
    let binary = binary.split_once("|runtime-tools:").map_or(binary, |(binary, _)| binary);
    // Unix appends five numeric fields (device, inode, length, mtime, mtime
    // nanoseconds), Windows one or two. Strip trailing all-digit fields; the
    // path itself never ends in one, because the canonical path of `ah` ends
    // in its file name.
    let mut path = binary;
    for _ in 0..5 {
        match path.rsplit_once(':') {
            Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => {
                path = head;
            }
            _ => break,
        }
    }
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// What a client does with a live daemon whose payload identity differs from
/// the one it expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Replacement {
    /// Replace it, as the identity policy says: the host has no current build,
    /// or the daemon is not current and the client would start the current one.
    Replace,
    /// Keep it: it is the current build. The client is older than the
    /// current build, or (OD-18) the same build with different host tools.
    KeepCurrent,
    /// Keep it: neither the daemon nor what the client would start is
    /// current, so replacing it would not move the host forward.
    KeepNeitherCurrent,
    /// Keep it: the activation store exists but cannot be read, so whether
    /// the daemon is current is unknown, and replacing it could downgrade.
    KeepUnreadable,
    /// Keep it: no build is current, and the daemon is the package the
    /// client would start ([`runs_this_package`]), whatever launcher
    /// identity each side published (the Nix wrapper script or the binary it
    /// execs; `ah review` identifies by its own binary).
    KeepSamePackage,
}

/// The environment variable naming the runtime root (the installed package)
/// a launcher runs from. The Nix wrapper exports it; the binary does not
/// derive it.
pub const RUNTIME_ROOT_ENV: &str = "AH_RUNTIME_ROOT";

/// The daemon's own `AH_RUNTIME_ROOT`, as it publishes it in its PID file
/// ([`DaemonPidFile::runtime_root`]); `None` when unset or empty.
pub fn own_runtime_root() -> Option<PathBuf> {
    own_env_path(RUNTIME_ROOT_ENV)
}

/// The daemon's own `AH_ACTIVATION_STORE`, as it publishes it in its PID
/// file ([`DaemonPidFile::activation_store`]); `None` when unset or empty.
pub fn own_activation_store() -> Option<PathBuf> {
    own_env_path(ACTIVATION_STORE_ENV)
}

/// The non-empty value of this process's environment variable `name`.
fn own_env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// Whether the daemon `daemon` describes runs the package this client would
/// start: the same executable file (device and inode of `/proc/<pid>/exe`,
/// which the kernel resolves to the binary actually running, past every
/// wrapper script) and the same runtime root (`AH_RUNTIME_ROOT` in its
/// `/proc/<pid>/environ`, against `client_runtime_root`, the value the
/// client's spawn would pass).
///
/// The kernel refuses those entries (`EACCES`) for a non-dumpable daemon
/// (APR-AREQ6), even to a process of the same user. The daemon publishes
/// both values in its PID file ([`DaemonPidFile::executable`],
/// [`DaemonPidFile::runtime_root`]), and they stand in for an entry that is
/// refused, provided the process runs as the client's user (the real uid in
/// `/proc/<pid>/status`, which the kernel shows for any process): the kernel
/// refuses the entries of another user's process too, and a stale PID file
/// whose pid was reused by one must not speak for it. `None` where neither
/// can be read (a pid of another namespace or of another user, a refused
/// entry in a PID file that predates the fields, not Linux).
///
/// Trusting the published values trusts the PID file, which only the
/// client's own user can write (it lives in that user's runtime directory):
/// whoever can forge it can already run the client's own binaries as that
/// user. A client keeps the daemon only while a daemon holds the instance
/// lock, and keeping it means talking to that lock holder.
///
/// The binary alone does not name the package: two Nix packages may wrap one
/// unchanged binary with different libraries and sandbox tools, which the
/// runtime root tells apart. A rebuilt binary is a new file (cargo and Nix
/// write new inodes), so a stale development daemon is told apart too. A
/// client with no runtime root (one run without its wrapper) never matches.
pub fn runs_this_package(
    daemon: &DaemonPidFile,
    client_runtime_root: Option<&OsStr>,
) -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        let pid = daemon.pid;
        compare_package(
            ProcessView {
                executable: ExecutableIdentity::of_path(Path::new(&format!("/proc/{pid}/exe"))),
                environ: &|| std::fs::read(format!("/proc/{pid}/environ")),
                same_user: &|| runs_as_this_user(pid),
            },
            daemon,
            ExecutableIdentity::of_current_process()?,
            client_runtime_root,
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (daemon, client_runtime_root);
        None
    }
}

/// Whether process `pid` runs as this process's user: the real uid on the
/// `Uid:` line of `/proc/<pid>/status` (proc_pid_status(5)), which the kernel
/// shows for a non-dumpable process too. Not the owner of `/proc/<pid>`,
/// which is root for a non-dumpable process (proc(5)).
#[cfg(target_os = "linux")]
fn runs_as_this_user(pid: u32) -> bool {
    // SAFETY: getuid(2) has no preconditions.
    let own_uid = unsafe { libc::getuid() };
    std::fs::read_to_string(format!("/proc/{pid}/status")).is_ok_and(|status| {
        status
            .lines()
            .find_map(|line| line.strip_prefix("Uid:"))
            .and_then(|uids| uids.split_whitespace().next())
            .and_then(|uid| uid.parse::<u32>().ok())
            == Some(own_uid)
    })
}

/// What a client read of a daemon process through `/proc`: its executable's
/// identity and, read only when needed, its environment block and whether it
/// runs as the client's user.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct ProcessView<'a> {
    executable: std::io::Result<ExecutableIdentity>,
    environ: &'a dyn Fn() -> std::io::Result<Vec<u8>>,
    same_user: &'a dyn Fn() -> bool,
}

/// [`runs_this_package`] over what was read of the process (`process`), the
/// PID file it published (`daemon`) and the client's own executable
/// (`ours`). Separate so that tests can refuse the `/proc` reads.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn compare_package(
    process: ProcessView<'_>,
    daemon: &DaemonPidFile,
    ours: ExecutableIdentity,
    client_runtime_root: Option<&OsStr>,
) -> Option<bool> {
    // A refusal the published identity may stand in for: that of a process
    // of the client's own user (a non-dumpable daemon), not another user's.
    let refused = |error: &std::io::Error| {
        error.kind() == std::io::ErrorKind::PermissionDenied && (process.same_user)()
    };
    let theirs = match process.executable {
        Ok(identity) => identity,
        Err(error) if refused(&error) => daemon.executable?,
        Err(_) => return None,
    };
    if theirs != ours {
        return Some(false);
    }
    let Some(client_root) = client_runtime_root.filter(|root| !root.is_empty()) else {
        return Some(false);
    };
    let daemon_root: Option<PathBuf> = match (process.environ)() {
        Ok(environ) => runtime_root_in_environ(&environ),
        // The published root is the one of the process the published
        // executable names; a file that publishes none predates the fields,
        // and one that publishes another file is not this process's.
        Err(error) if refused(&error) => match daemon.executable {
            Some(published) if published == theirs => daemon.runtime_root.clone(),
            _ => return None,
        },
        Err(_) => return None,
    };
    Some(
        daemon_root.is_some_and(|daemon_root| same_file_path(&daemon_root, Path::new(client_root))),
    )
}

/// The non-empty `AH_RUNTIME_ROOT` in a `/proc/<pid>/environ` block.
fn runtime_root_in_environ(environ: &[u8]) -> Option<PathBuf> {
    let prefix = format!("{RUNTIME_ROOT_ENV}=");
    let root = environ
        .split(|byte| *byte == 0)
        .find_map(|entry| entry.strip_prefix(prefix.as_bytes()))
        .filter(|root| !root.is_empty())?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(OsStr::from_bytes(root)))
    }
    #[cfg(not(unix))]
    {
        Some(PathBuf::from(String::from_utf8_lossy(root).into_owned()))
    }
}

/// [`Replacement`] for a daemon whose PID file advertises `daemon_version`,
/// when the client would start `client_executable`.
///
/// What the client would start is the current build when its own executable
/// is, or when the current build has a launcher: every spawn of a governed
/// daemon is rewritten to it ([`CurrentBuild::daemon_spawn`]).
///
/// Without a current build the payload identity decides, except that a
/// daemon of the very package the client would start (`same_package`,
/// [`runs_this_package`]) is kept: the two identities differ only in which
/// launcher of that package each side names. With a current build, the
/// current build decides alone.
pub fn decide_replacement(
    current: &CurrentLookup,
    daemon_version: &str,
    client_executable: Option<&Path>,
    same_package: bool,
) -> Replacement {
    let current = match current {
        CurrentLookup::None if same_package => return Replacement::KeepSamePackage,
        CurrentLookup::None => return Replacement::Replace,
        CurrentLookup::Unreadable(_) => return Replacement::KeepUnreadable,
        CurrentLookup::Current(current) => current,
    };
    if payload_identity_executable(daemon_version)
        .is_some_and(|daemon_executable| current.contains(&daemon_executable))
    {
        return Replacement::KeepCurrent;
    }
    if current.launcher().is_some()
        || client_executable.is_some_and(|client| current.contains(client))
    {
        Replacement::Replace
    } else {
        Replacement::KeepNeitherCurrent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_with_launcher() -> (tempfile::TempDir, CurrentBuild, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("current");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        let launcher = root.join("bin").join(AH_EXECUTABLE);
        std::fs::write(&launcher, b"").unwrap();
        let build = CurrentBuild::from_root(&root).unwrap();
        (dir, build, launcher)
    }

    /// A build root with no launcher (an install whose `ah` lives elsewhere).
    fn build_without_launcher() -> (tempfile::TempDir, CurrentBuild, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("current");
        std::fs::create_dir_all(&root).unwrap();
        let executable = root.join("ah-wrapped");
        std::fs::write(&executable, b"").unwrap();
        let build = CurrentBuild::from_root(&root).unwrap();
        (dir, build, executable)
    }

    fn version_for(path: &Path) -> String {
        format!(
            "0.6.16|bin:{}:2049:77:1234:1700000000:5|runtime-tools:qemu=/x",
            path.canonicalize().unwrap().display()
        )
    }

    #[test]
    fn the_identity_executable_is_read_back_from_a_payload_version() {
        assert_eq!(
            payload_identity_executable(
                "0.6.16|bin:/nix/store/x-ah/bin/ah:2049:77:1234:1700000000:5"
            ),
            Some(PathBuf::from("/nix/store/x-ah/bin/ah"))
        );
        assert_eq!(
            payload_identity_executable(
                "0.6.16|bin:/opt/a:b/bin/ah:1:2:3:4:5|runtime-tools:qemu=/usr/bin/qemu"
            ),
            Some(PathBuf::from("/opt/a:b/bin/ah"))
        );
        assert_eq!(
            payload_identity_executable(r"0.6.16|bin:C:\ah\bin\ah.exe:1234:99"),
            Some(PathBuf::from(r"C:\ah\bin\ah.exe"))
        );
        assert_eq!(payload_identity_executable("0.6.16"), None);
    }

    #[test]
    fn the_binary_part_is_dropped_and_the_rest_kept() {
        assert_eq!(
            payload_version_without_binary(
                "0.6.16|bin:/s/a/bin/ah:1:2:3:4:5|runtime-tools:qemu=/x"
            ),
            "0.6.16|runtime-tools:qemu=/x"
        );
        assert_eq!(
            payload_version_without_binary("0.6.16|bin:/s/a/bin/ah:1:2:3:4:5"),
            "0.6.16"
        );
        assert_eq!(payload_version_without_binary("0.6.16"), "0.6.16");
    }

    #[test]
    fn without_a_current_build_a_daemon_of_this_package_is_kept() {
        // nixos-ci-bare-001, 2026-11-04: a client identifying by the binary
        // the Nix wrapper execs replaced the hand-over successor, the same
        // package started through that wrapper.
        assert_eq!(
            decide_replacement(
                &CurrentLookup::None,
                "0.6.16|bin:/s/out/bin/ah:1:2:3:4:5",
                Some(Path::new("/s/cli/bin/.ah-wrapped")),
                true
            ),
            Replacement::KeepSamePackage
        );
    }

    #[test]
    fn with_a_current_build_the_same_package_does_not_override_it() {
        // The daemon runs the client's package, but another build is
        // current: moving to it wins.
        let (_dir, build, launcher) = build_with_launcher();
        let old = PathBuf::from("/s/old/bin/ah");
        assert_eq!(
            decide_replacement(
                &CurrentLookup::Current(build),
                &format!("0.6.16|bin:{}:1:2:3:4:5", old.display()),
                Some(&launcher),
                true
            ),
            Replacement::Replace
        );
    }

    /// A child running this test binary under the runtime root the client
    /// names runs this package; under another root, under none, or running
    /// another program, it does not.
    #[cfg(target_os = "linux")]
    #[test]
    fn runs_this_package_compares_the_binary_and_the_runtime_root() {
        let spawn_self = |root: Option<&str>| {
            let mut cmd = std::process::Command::new("/proc/self/exe");
            cmd.args([
                "--exact",
                "current_build::tests::helper_wait_for_stdin",
                "--ignored",
                "--nocapture",
            ])
            .env_remove(RUNTIME_ROOT_ENV)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
            if let Some(root) = root {
                cmd.env(RUNTIME_ROOT_ENV, root);
            }
            cmd.spawn().unwrap()
        };
        let dir = tempfile::tempdir().unwrap();
        let (ours, theirs) = (dir.path().join("ours"), dir.path().join("theirs"));
        std::fs::create_dir_all(&ours).unwrap();
        std::fs::create_dir_all(&theirs).unwrap();
        let mut children = [
            spawn_self(Some(ours.to_str().unwrap())),
            spawn_self(Some(theirs.to_str().unwrap())),
            spawn_self(None),
            std::process::Command::new("sleep")
                .arg("30")
                .env(RUNTIME_ROOT_ENV, &ours)
                .spawn()
                .unwrap(),
        ];
        // `spawn` returns once the child has exec'd, so its exe and environ
        // are already the ones compared.
        let client_root = Some(ours.as_os_str());
        let results: Vec<_> = children
            .iter()
            .map(|child| runs_this_package(&pid_file_of(child.id()), client_root))
            .collect();
        let without_client_root = runs_this_package(&pid_file_of(children[0].id()), None);
        for child in &mut children {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert_eq!(results, [Some(true), Some(false), Some(false), Some(false)]);
        assert_eq!(without_client_root, Some(false));
    }

    /// A PID file that names `pid` and publishes nothing else, as one written
    /// by a daemon that predates [`DaemonPidFile::executable`].
    fn pid_file_of(pid: u32) -> DaemonPidFile {
        DaemonPidFile {
            pid,
            ..Default::default()
        }
    }

    const OURS: ExecutableIdentity = ExecutableIdentity {
        device: 7,
        inode: 42,
    };

    fn refused<T>() -> std::io::Result<T> {
        Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
    }

    /// `/proc/<pid>/exe` and `/proc/<pid>/environ` both refused, as for a
    /// non-dumpable daemon (APR-AREQ6).
    fn refused_process() -> ProcessView<'static> {
        ProcessView {
            executable: refused(),
            environ: &refused::<Vec<u8>>,
            same_user: &|| true,
        }
    }

    fn publishing(
        executable: Option<ExecutableIdentity>,
        runtime_root: Option<&Path>,
    ) -> DaemonPidFile {
        DaemonPidFile {
            pid: 1234,
            executable,
            runtime_root: runtime_root.map(Path::to_path_buf),
            ..Default::default()
        }
    }

    /// Issue `2026-11-17-a-client-cannot-tell-that-a-non-dumpable-daemon-runs-its-own-package`:
    /// when `/proc` refuses, the identity the daemon published in its PID
    /// file decides, so a non-dumpable daemon of the client's own package is
    /// the same package, and with no current build it is kept.
    #[test]
    fn a_refused_proc_falls_back_to_the_published_identity_of_the_same_package() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pkg");
        std::fs::create_dir_all(&root).unwrap();
        let daemon = publishing(Some(OURS), Some(&root));
        let same = compare_package(refused_process(), &daemon, OURS, Some(root.as_os_str()));
        assert_eq!(same, Some(true));
        assert_eq!(
            decide_replacement(
                &CurrentLookup::None,
                "0.6.16|bin:/pkg/bin/ah:1:2:3:4:5",
                Some(Path::new("/pkg/bin/.ah-wrapped")),
                same.unwrap_or(false),
            ),
            Replacement::KeepSamePackage
        );
    }

    /// The published identity is compared as `/proc` would be: another
    /// binary, another runtime root, a daemon without one, or a client
    /// without one is not the same package.
    #[test]
    fn a_refused_proc_with_a_mismatched_published_identity_is_another_package() {
        let dir = tempfile::tempdir().unwrap();
        let (ours, theirs) = (dir.path().join("ours"), dir.path().join("theirs"));
        std::fs::create_dir_all(&ours).unwrap();
        std::fs::create_dir_all(&theirs).unwrap();
        let other_binary = ExecutableIdentity {
            device: OURS.device,
            inode: OURS.inode + 1,
        };
        let client_root = Some(ours.as_os_str());
        let cases = [
            (
                "another binary",
                publishing(Some(other_binary), Some(&ours)),
                client_root,
            ),
            (
                "another runtime root",
                publishing(Some(OURS), Some(&theirs)),
                client_root,
            ),
            (
                "a daemon without a runtime root",
                publishing(Some(OURS), None),
                client_root,
            ),
            (
                "a client without a runtime root",
                publishing(Some(OURS), Some(&ours)),
                None,
            ),
        ];
        for (case, daemon, client_root) in cases {
            assert_eq!(
                compare_package(refused_process(), &daemon, OURS, client_root),
                Some(false),
                "{case}"
            );
        }
        assert_eq!(
            decide_replacement(
                &CurrentLookup::None,
                "0.6.16|bin:/pkg/bin/ah:1:2:3:4:5",
                Some(Path::new("/pkg/bin/.ah-wrapped")),
                false,
            ),
            Replacement::Replace
        );
    }

    /// A refused `/proc` with a PID file that predates the published
    /// identity cannot be decided, as before; neither can a refused process of
    /// another user, or an error other than a refusal (a pid of another
    /// namespace), whatever the file publishes.
    /// A readable `/proc` still decides over what the file publishes.
    #[test]
    fn the_published_identity_stands_in_only_for_a_refused_entry() {
        let dir = tempfile::tempdir().unwrap();
        let (ours, theirs) = (dir.path().join("ours"), dir.path().join("theirs"));
        std::fs::create_dir_all(&ours).unwrap();
        std::fs::create_dir_all(&theirs).unwrap();
        let client_root = Some(ours.as_os_str());
        assert_eq!(
            compare_package(refused_process(), &pid_file_of(1234), OURS, client_root),
            None,
            "a PID file without the fields"
        );
        // The kernel refuses another user's process too; a stale PID file
        // whose pid that process reused does not speak for it.
        let another_users = ProcessView {
            same_user: &|| false,
            ..refused_process()
        };
        assert_eq!(
            compare_package(
                another_users,
                &publishing(Some(OURS), Some(&ours)),
                OURS,
                client_root
            ),
            None,
            "another user's process"
        );
        let missing = ProcessView {
            executable: Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
            environ: &|| Err::<Vec<u8>, _>(std::io::Error::from(std::io::ErrorKind::NotFound)),
            same_user: &|| true,
        };
        assert_eq!(
            compare_package(
                missing,
                &publishing(Some(OURS), Some(&ours)),
                OURS,
                client_root
            ),
            None,
            "a pid /proc does not show"
        );
        let environ = format!("PATH=/bin\0{RUNTIME_ROOT_ENV}={}\0", theirs.display()).into_bytes();
        let readable = ProcessView {
            executable: Ok(OURS),
            environ: &move || Ok::<_, std::io::Error>(environ.clone()),
            same_user: &|| true,
        };
        assert_eq!(
            compare_package(
                readable,
                &publishing(Some(OURS), Some(&ours)),
                OURS,
                client_root
            ),
            Some(false),
            "the process's own environment over the published root"
        );
        // Only `environ` refused: the published root stands in only when the
        // file publishes the very executable `/proc` showed.
        let environ_refused = |executable| ProcessView {
            executable: Ok(executable),
            environ: &refused::<Vec<u8>>,
            same_user: &|| true,
        };
        assert_eq!(
            compare_package(
                environ_refused(OURS),
                &publishing(Some(OURS), Some(&ours)),
                OURS,
                client_root
            ),
            Some(true)
        );
        assert_eq!(
            compare_package(environ_refused(OURS), &pid_file_of(1234), OURS, client_root),
            None,
            "a PID file without the fields"
        );
    }

    /// A real non-dumpable daemon stand-in: a child running this test binary
    /// makes itself non-dumpable (`prctl(PR_SET_DUMPABLE, 0)`) and then
    /// publishes the identity a daemon writes into its PID file. A client of
    /// the same package recognizes it, whether or not the kernel refuses its
    /// `/proc` entries; an unprivileged run also checks that it refuses them,
    /// so the published identity is what decided.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_non_dumpable_child_of_this_package_runs_this_package() {
        use std::io::BufRead;
        let dir = tempfile::tempdir().unwrap();
        let (ours, theirs) = (dir.path().join("ours"), dir.path().join("theirs"));
        std::fs::create_dir_all(&ours).unwrap();
        std::fs::create_dir_all(&theirs).unwrap();
        let mut child = std::process::Command::new("/proc/self/exe")
            .args([
                "--exact",
                "current_build::tests::helper_non_dumpable_publish_and_wait",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(RUNTIME_ROOT_ENV, &ours)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // The libtest harness prints its own text around the helper's, on the
        // same line (`test <name> ... PIDFILE {…}`), so the marker is looked
        // for anywhere in a line. The read runs on its own thread, bounded: a
        // helper that never publishes waits on its stdin, which this test
        // holds open, and would otherwise hang the test.
        let stdout = child.stdout.take().unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Some((_, json)) = line.split_once("PIDFILE ") {
                    let _ = sender.send(serde_json::from_str::<DaemonPidFile>(json).ok());
                    return;
                }
            }
            let _ = sender.send(None);
        });
        let published = receiver.recv_timeout(std::time::Duration::from_secs(60)).ok().flatten();
        if published.is_none() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let published = published.expect("the helper publishes its PID file");
        let same = runs_this_package(&published, Some(ours.as_os_str()));
        let other_root = runs_this_package(&published, Some(theirs.as_os_str()));
        let unpublished = runs_this_package(&pid_file_of(published.pid), Some(ours.as_os_str()));
        let exe_read =
            ExecutableIdentity::of_path(Path::new(&format!("/proc/{}/exe", published.pid)));
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(published.pid, child.id());
        // Without CAP_SYS_PTRACE the kernel refuses the non-dumpable child's
        // `/proc/<pid>/exe`, so the published identity is what decided: a PID
        // file without it cannot be decided at all.
        if !has_cap_sys_ptrace() {
            assert_eq!(
                exe_read.map_err(|error| error.kind()),
                Err(std::io::ErrorKind::PermissionDenied)
            );
            assert_eq!(unpublished, None);
        }
        assert_eq!(
            published.executable,
            ExecutableIdentity::of_current_process()
        );
        assert_eq!(published.runtime_root.as_deref(), Some(ours.as_path()));
        assert_eq!(same, Some(true));
        assert_eq!(other_root, Some(false));
    }

    /// Whether this process has `CAP_SYS_PTRACE` (bit 19 of `CapEff` in
    /// `/proc/self/status`), which lets it read a non-dumpable process's
    /// `/proc` entries.
    #[cfg(target_os = "linux")]
    fn has_cap_sys_ptrace() -> bool {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let effective = status
            .lines()
            .find_map(|line| line.strip_prefix("CapEff:"))
            .map(|caps| u64::from_str_radix(caps.trim(), 16).unwrap())
            .unwrap();
        // capability(7): CAP_SYS_PTRACE is capability number 19.
        const CAP_SYS_PTRACE: u32 = 19;
        effective & (1 << CAP_SYS_PTRACE) != 0
    }

    /// Helper process for [`a_non_dumpable_child_of_this_package_runs_this_package`]:
    /// becomes non-dumpable, prints the identity fields a daemon publishes,
    /// and waits until its stdin closes. Ignored, so it never runs on its own.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "helper process of a_non_dumpable_child_of_this_package_runs_this_package"]
    fn helper_non_dumpable_publish_and_wait() {
        // SAFETY: `prctl(PR_SET_DUMPABLE)` takes only integer arguments and
        // touches no memory of this process.
        assert_eq!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) }, 0);
        let published = DaemonPidFile {
            pid: std::process::id(),
            executable: ExecutableIdentity::of_current_process(),
            runtime_root: own_runtime_root(),
            ..Default::default()
        };
        let line = format!("\nPIDFILE {}\n", serde_json::to_string(&published).unwrap());
        let mut stdout = std::io::stdout();
        std::io::Write::write_all(&mut stdout, line.as_bytes()).unwrap();
        std::io::Write::flush(&mut stdout).unwrap();
        let mut sink = String::new();
        let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut sink);
    }

    /// Helper process for [`runs_this_package_compares_the_binary_and_the_runtime_root`]:
    /// waits until its stdin closes. Ignored, so it never runs on its own.
    #[test]
    #[ignore = "helper process of runs_this_package_compares_the_binary_and_the_runtime_root"]
    fn helper_wait_for_stdin() {
        let mut sink = String::new();
        let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut sink);
    }

    #[test]
    fn without_a_current_build_the_identity_policy_replaces() {
        assert_eq!(
            decide_replacement(
                &CurrentLookup::None,
                "0.6.16|bin:/a/ah:1:2:3:4:5",
                Some(Path::new("/b/ah")),
                false
            ),
            Replacement::Replace
        );
    }

    #[test]
    fn an_unreadable_store_keeps_the_daemon() {
        assert_eq!(
            decide_replacement(
                &CurrentLookup::Unreadable("permission denied".into()),
                "0.6.16|bin:/a/ah:1:2:3:4:5",
                Some(Path::new("/b/ah")),
                false
            ),
            Replacement::KeepUnreadable
        );
    }

    #[test]
    fn an_older_client_never_replaces_the_current_daemon() {
        let (dir, build, launcher) = build_with_launcher();
        let old = dir.path().join("old-ah");
        std::fs::write(&old, b"").unwrap();
        let current = CurrentLookup::Current(build);
        assert_eq!(
            decide_replacement(&current, &version_for(&launcher), Some(&old), false),
            Replacement::KeepCurrent
        );
        // OD-18 (b): the current build's own client, with other host tools.
        assert_eq!(
            decide_replacement(&current, &version_for(&launcher), Some(&launcher), false),
            Replacement::KeepCurrent
        );
    }

    #[test]
    fn an_old_daemon_is_replaced_when_the_replacement_would_be_current() {
        let (dir, build, launcher) = build_with_launcher();
        let old_daemon = dir.path().join("old-daemon-ah");
        let other_client = dir.path().join("other-ah");
        std::fs::write(&old_daemon, b"").unwrap();
        std::fs::write(&other_client, b"").unwrap();
        let current = CurrentLookup::Current(build);
        assert_eq!(
            decide_replacement(&current, &version_for(&old_daemon), Some(&launcher), false),
            Replacement::Replace
        );
        // An older client too: its spawn is rewritten to the current launcher.
        assert_eq!(
            decide_replacement(
                &current,
                &version_for(&old_daemon),
                Some(&other_client),
                false
            ),
            Replacement::Replace
        );
        // Without a launcher, only a current client's own spawn would be current.
        let (dir, build, executable) = build_without_launcher();
        let old_daemon = dir.path().join("old-daemon-ah");
        let other_client = dir.path().join("other-ah");
        std::fs::write(&old_daemon, b"").unwrap();
        std::fs::write(&other_client, b"").unwrap();
        let current = CurrentLookup::Current(build);
        assert_eq!(
            decide_replacement(
                &current,
                &version_for(&old_daemon),
                Some(&executable),
                false
            ),
            Replacement::Replace
        );
        assert_eq!(
            decide_replacement(
                &current,
                &version_for(&old_daemon),
                Some(&other_client),
                false
            ),
            Replacement::KeepNeitherCurrent
        );
    }

    #[test]
    fn a_store_governs_only_the_daemon_it_was_activated_for() {
        let (dir, build, _) = build_with_launcher();
        let pid_file = dir.path().join("server.pid");
        assert!(
            !build.governs(&pid_file),
            "an activation that recorded no daemon governs only the default one"
        );
        assert!(build.governs(&crate::paths::default_pid_file_path()));
        let build = CurrentBuild {
            daemon_pid_file: Some(pid_file.clone()),
            ..build
        };
        assert!(build.governs(&pid_file));
        assert!(!build.governs(&dir.path().join("isolated").join("server.pid")));
    }

    #[test]
    fn the_store_is_read_without_its_lock_and_an_unreadable_one_is_reported() {
        let (dir, build, _) = build_with_launcher();
        let store = dir.path().join("store");
        assert_eq!(CurrentBuild::read_store(&store), Ok(None), "no store");
        std::fs::create_dir_all(&store).unwrap();
        assert_eq!(CurrentBuild::read_store(&store), Ok(None), "no pointer");
        let current = ah_activation_store::CurrentRuntime::immutable_package_root(
            "nix",
            build.root().to_path_buf(),
            [(
                PID_FILE_METADATA_KEY.to_string(),
                "/run/x/server.pid".to_string(),
            )]
            .into(),
        );
        std::fs::write(
            store.join("current.json"),
            serde_json::to_vec(&current).unwrap(),
        )
        .unwrap();
        let read = CurrentBuild::read_store(&store).unwrap().unwrap();
        assert_eq!(read.root(), build.root());
        assert_eq!(
            read.daemon_pid_file.as_deref(),
            Some(Path::new("/run/x/server.pid"))
        );
        assert!(
            !store.join(".lock").exists() && std::fs::read_dir(&store).unwrap().count() == 1,
            "reading created nothing"
        );
        std::fs::write(store.join("current.json"), b"{ not json").unwrap();
        assert!(CurrentBuild::read_store(&store).is_err());
    }

    /// `<store>/linking`, whose `bin/ah` links to `<store>/package/bin/ah`, as
    /// the fleet servers' package links the release's. Returns the store, the
    /// linking root and the real launcher, all canonical.
    #[cfg(unix)]
    fn linked_build() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().canonicalize().unwrap().join("store");
        for package in ["linking", "package"] {
            std::fs::create_dir_all(store.join(package).join("bin")).unwrap();
        }
        let launcher = store.join("package/bin").join(AH_EXECUTABLE);
        std::fs::write(&launcher, b"").unwrap();
        let linking = store.join("linking");
        std::os::unix::fs::symlink(&launcher, linking.join("bin").join(AH_EXECUTABLE)).unwrap();
        (dir, linking, launcher)
    }

    /// Issue `2026-11-23-daemons-of-two-builds-keep-replacing-each-other-on-one-host`:
    /// the daemon of a root whose `bin/ah` links into another package
    /// publishes its canonical path, outside the root. It is still the
    /// current daemon, for a client of the build and for any other.
    #[cfg(unix)]
    #[test]
    fn the_daemon_of_a_root_that_links_its_launcher_is_the_current_one() {
        let (dir, linking, launcher) = linked_build();
        let build = CurrentBuild::from_root(&linking).unwrap();
        let other = dir.path().join("other-ah");
        std::fs::write(&other, b"").unwrap();
        for client in [&launcher, &other] {
            assert_eq!(
                decide_replacement(
                    &CurrentLookup::Current(build.clone()),
                    &version_for(&launcher),
                    Some(client),
                    false
                ),
                Replacement::KeepCurrent
            );
        }
        // A daemon of another build is still replaced.
        assert_eq!(
            decide_replacement(
                &CurrentLookup::Current(build.clone()),
                &version_for(&other),
                Some(&launcher),
                false
            ),
            Replacement::Replace
        );
        // The real launcher needs no rewrite, and its directory stays on PATH.
        assert_eq!(
            build.daemon_spawn(&[launcher.clone().into_os_string()], &[]),
            None
        );
        let bin = launcher.parent().unwrap().as_os_str();
        assert_eq!(build.scrub_path(bin), bin);
        assert!(build.is_runtime_root(launcher.parent().unwrap().parent().unwrap()));
        assert!(!build.is_runtime_root(dir.path()));
    }

    /// Only the launcher's own directory counts: a build elsewhere in the
    /// prefix the link leads into is another build.
    #[cfg(unix)]
    #[test]
    fn a_linked_launcher_does_not_claim_its_whole_prefix() {
        let (_dir, linking, launcher) = linked_build();
        let build = CurrentBuild::from_root(&linking).unwrap();
        let elsewhere = launcher.parent().unwrap().parent().unwrap().join("lib/old");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let old = elsewhere.join(AH_EXECUTABLE);
        std::fs::write(&old, b"").unwrap();
        assert!(build.contains(&launcher));
        assert!(!build.contains(&old));
    }

    #[cfg(unix)]
    #[test]
    fn the_launcher_package_is_the_sibling_a_root_links_to_and_never_a_prefix() {
        let (dir, linking, launcher) = linked_build();
        let package = launcher.parent().unwrap().parent().unwrap();
        assert_eq!(launcher_package(&linking), package);
        assert_eq!(launcher_package(package), package, "its own launcher");
        assert!(same_launcher(&linking, package));
        // A root elsewhere that links into the package: not a sibling.
        let outside = dir.path().join("opt").join("ah");
        std::fs::create_dir_all(outside.join("bin")).unwrap();
        std::os::unix::fs::symlink(&launcher, outside.join("bin").join(AH_EXECUTABLE)).unwrap();
        assert_eq!(launcher_package(&outside), outside);
        // No launcher at all.
        assert_eq!(launcher_package(dir.path()), dir.path());
        assert!(!same_launcher(dir.path(), dir.path()));
    }

    #[test]
    fn a_daemon_is_spawned_from_the_current_launcher_without_the_old_builds_environment() {
        let (dir, build, launcher) = build_with_launcher();
        // A fixed directory, like a store path (no link anywhere in it).
        let old_bin = dir.path().canonicalize().unwrap().join("old").join("bin");
        std::fs::create_dir_all(&old_bin).unwrap();
        let old = old_bin.join(AH_EXECUTABLE);
        std::fs::write(&old, b"").unwrap();
        let args = vec![
            old.clone().into_os_string(),
            "daemon".into(),
            "serve".into(),
        ];
        let path = std::env::join_paths([old_bin.clone(), PathBuf::from("/usr/bin")]).unwrap();
        let env = vec![
            ("AH_BIN".into(), old.clone().into_os_string()),
            ("AH_DAEMON_PAYLOAD_VERSION".into(), "stale".into()),
            (
                "AH_RUNTIME_ROOT".into(),
                dir.path().join("old").into_os_string(),
            ),
            ("AH_RUNTIME_GC_ROOT".into(), "/gc/runner-old-1".into()),
            ("AH_LIB_DIR".into(), "/old/share/agent-harbor/ah-lib".into()),
            ("PATH".into(), path),
            ("HOME".into(), "/home/u".into()),
        ];
        let spawn = build.daemon_spawn(&args, &env).unwrap();
        assert_eq!(spawn.args[0], launcher.clone().into_os_string());
        assert_eq!(
            &spawn.args[1..],
            &[OsString::from("daemon"), OsString::from("serve")]
        );
        let get = |key: &str| -> Vec<&OsString> {
            spawn.env.iter().filter(|(k, _)| k == key).map(|(_, v)| v).collect()
        };
        assert_eq!(get("AH_BIN"), vec![&launcher.clone().into_os_string()]);
        assert_eq!(
            get("AH_RUNTIME_ROOT"),
            vec![&build.root().as_os_str().to_os_string()]
        );
        for stale in [
            "AH_DAEMON_PAYLOAD_VERSION",
            "AH_RUNTIME_GC_ROOT",
            "AH_LIB_DIR",
        ] {
            assert!(
                get(stale).is_empty(),
                "{stale} must not reach the current build's daemon"
            );
        }
        assert_eq!(
            get("PATH"),
            vec![&OsString::from("/usr/bin")],
            "the old build's directory is dropped"
        );
        assert_eq!(get("HOME"), vec![&OsString::from("/home/u")]);
        // Already the current build: nothing to change.
        assert_eq!(build.daemon_spawn(&[launcher.into_os_string()], &[]), None);
    }
}
