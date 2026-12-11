// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether a live process owns an agent-native session
//! (`specs/Fleet-Session-Archive.md` §5, "Owned by a live process";
//! milestone FSA7b).
//!
//! Resuming a native session in place (`ah session resume --native`) runs the
//! agent's own resume against the transcript the session already has. If the
//! agent that wrote it is still running it, two processes would then append
//! to one transcript and each would continue a conversation the other is
//! changing, so the executor refuses such a session. Nothing an agent writes
//! says "this session is finished", so ownership is decided from evidence, in
//! this order, the first that holds deciding:
//!
//! 1. **Claude Code's live-session registry.** Each running Claude Code
//!    process keeps `<config dir>/sessions/<pid>.json`, naming its `pid`, the
//!    `sessionId` it runs, its process start time (`procStart`) and the PID
//!    domain it ran in (`pidDomain`), and removes it when it exits (observed
//!    in Claude Code 2.1.272 and 2.1.300, for interactive and `-p` runs alike, the
//!    `sessionId` of a `--resume` run being the resumed session). An entry
//!    naming the session counts when its process is live: a process with that
//!    pid exists and, where the platform tells start times (Linux:
//!    `/proc/<pid>/stat` field 22), started when `procStart` says, so a pid
//!    reused by another process after the agent exited is not mistaken for it.
//!    On macOS `procStart` is the start in UTC (`Wed Nov 11 09:03:04 2026`),
//!    compared with the process's own to the second. An entry from another
//!    PID domain (another machine sharing the home, another PID namespace)
//!    cannot be checked here and counts as live
//!    ([`NativeSessionOwner::UnverifiableRegistration`]), unless it is a
//!    namespace of this machine that no process is in any more: then its
//!    process is gone (judged only from the initial PID namespace, for an
//!    entry of this user's; two machines cloned with one machine id and
//!    sharing a home are taken for one).
//! 2. **Codex's thread writer lock.** Codex (observed in 0.154 and 0.162) holds an
//!    exclusive `flock` on `<codex home>/thread-writer-locks/<thread>.lock`
//!    while it writes the thread. The probe opens the lock file read-only
//!    (never creating it), asks for a shared lock without waiting, and
//!    releases it at once: a refusal means a writer holds it.
//! 3. **An open descriptor** (Linux): a process the caller may inspect holds
//!    the transcript open (`/proc/<pid>/fd`, matched by link target and then
//!    device and inode). Codex keeps its rollout open while it runs.
//! 4. **A recent write.** The transcript was modified less than
//!    [`NATIVE_SESSION_QUIET_PERIOD`] ago, the import's own quiet period
//!    (Fleet-Session-Archive.md §3, "Exclusions"). This catches a writer the
//!    other rules cannot see: another host sharing the home, a process in a
//!    PID namespace whose descriptors are hidden, a platform without `/proc`.
//!
//! Evidence that cannot be read (an unreadable registry entry, `/proc`
//! entries of another account) is not proof and is skipped; each rule is
//! read-only on the agent's store. The check is a snapshot: a process that
//! starts the session after it is not seen. The caller narrows that window by
//! holding its own lease across the check and the launch (the executor's
//! `native_resume_executor` in `ah-cli`), which keeps out a second Agent
//! Harbor resume, though not an agent started by hand meanwhile.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How recently a transcript may have been written and still be resumed: the
/// import's quiet period (Fleet-Session-Archive.md §3, "Exclusions").
pub const NATIVE_SESSION_QUIET_PERIOD: Duration = Duration::from_secs(60);

/// The largest Claude Code registry entry read; real ones are well under a
/// kilobyte, so anything larger is not one.
const MAX_REGISTRY_ENTRY_BYTES: u64 = 64 * 1024;

/// The agents whose native sessions this module knows how to judge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeSessionStore {
    /// Claude Code: the store root is its config directory
    /// (`$CLAUDE_CONFIG_DIR`, else `~/.claude`).
    ClaudeCode,
    /// Codex: the store root is its home (`$CODEX_HOME`, else `~/.codex`).
    Codex,
}

/// The evidence that a live process owns a native session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeSessionOwner {
    /// Claude Code's registry names the session for a live process.
    RegisteredProcess { pid: u32, entry: PathBuf },
    /// Claude Code's registry names the session for a process in another PID
    /// domain, whose liveness cannot be checked from here.
    UnverifiableRegistration {
        pid: u32,
        entry: PathBuf,
        domain: String,
    },
    /// Codex's writer lock of the thread is held.
    WriterLock { lock: PathBuf },
    /// A process holds the transcript open.
    OpenDescriptor { pid: u32 },
    /// The transcript was written `age` ago, within the quiet period.
    RecentWrite { age: Duration },
}

impl std::fmt::Display for NativeSessionOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RegisteredProcess { pid, entry } => write!(
                f,
                "process {pid} runs it (Claude Code's live-session registry, {})",
                entry.display()
            ),
            Self::UnverifiableRegistration { pid, entry, domain } => write!(
                f,
                "Claude Code's live-session registry says process {pid} of another PID domain \
                 ({domain}) runs it, which cannot be checked from here ({}; remove the entry if \
                 that process is gone)",
                entry.display()
            ),
            Self::WriterLock { lock } => write!(
                f,
                "a Codex process holds the thread's writer lock ({})",
                lock.display()
            ),
            Self::OpenDescriptor { pid } => {
                write!(f, "process {pid} has its transcript open")
            }
            Self::RecentWrite { age } => write!(
                f,
                "its transcript was written {}s ago, less than the {}s quiet period; resume it \
                 once it has been quiet that long",
                age.as_secs(),
                NATIVE_SESSION_QUIET_PERIOD.as_secs()
            ),
        }
    }
}

/// What [`live_owner`] judges.
#[derive(Debug, Clone)]
pub struct NativeSessionProbe<'a> {
    pub store: NativeSessionStore,
    /// The agent's store root (Claude Code's config directory, Codex's home).
    pub store_root: &'a Path,
    /// The native session id (a Claude Code session id, a Codex thread id).
    pub session_id: &'a str,
    /// The session's main transcript.
    pub transcript: &'a Path,
    /// [`NATIVE_SESSION_QUIET_PERIOD`], or another period for a test.
    pub quiet_period: Duration,
    /// The current time, for the recent-write rule.
    pub now: SystemTime,
}

/// The first evidence, in the module's order, that a live process owns the
/// session; `None` when there is none.
pub fn live_owner(probe: &NativeSessionProbe<'_>) -> Option<NativeSessionOwner> {
    if probe.store == NativeSessionStore::ClaudeCode {
        if let Some(owner) = claude_registry_owner(probe.store_root, probe.session_id) {
            return Some(owner);
        }
    }
    if probe.store == NativeSessionStore::Codex {
        if let Some(owner) = codex_writer_lock_owner(probe.store_root, probe.session_id) {
            return Some(owner);
        }
    }
    if let Some(pid) = open_descriptor_owner(probe.transcript) {
        return Some(NativeSessionOwner::OpenDescriptor { pid });
    }
    recent_write(probe.transcript, probe.quiet_period, probe.now)
        .map(|age| NativeSessionOwner::RecentWrite { age })
}

/// A running Claude Code process as its live-session registry names it (rule 1:
/// `<config dir>/sessions/<pid>.json`, its pid and process start time), to ask
/// which session it runs now. After `/clear` the same process runs a new
/// session, in a new transcript, and its entry names that one (observed in
/// Claude Code 2.1.312); nothing in either transcript links the two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeRegistration {
    entry: PathBuf,
    pid: u32,
    proc_start: Option<String>,
}

/// What a registry entry file says, as parsed from one version of it.
#[derive(Debug, Clone)]
struct ParsedRegistryEntry {
    pid: u32,
    proc_start: Option<String>,
    pid_domain: Option<String>,
    session_id: Option<String>,
}

/// The version of a registry entry file a [`ParsedRegistryEntry`] was parsed
/// from: its filesystem object and the size and times of that object.
///
/// Claude Code rewrites `<pid>.json` (a status change, a `/clear`): every
/// rewrite changes the size or the modification time, or replaces the object
/// (a new inode), and each of those changes the stamp. The inode change time
/// is included as well, so a rewrite that restores the modification time
/// (`touch -m`) is a new version too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RegistryEntryStamp {
    dev: u64,
    ino: u64,
    len: u64,
    modified: Option<std::time::SystemTime>,
    changed: Option<(i64, i64)>,
}

impl RegistryEntryStamp {
    fn of(metadata: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        let (dev, ino, changed) = {
            use std::os::unix::fs::MetadataExt as _;
            (
                metadata.dev(),
                metadata.ino(),
                Some((metadata.ctime(), metadata.ctime_nsec())),
            )
        };
        #[cfg(not(unix))]
        let (dev, ino, changed) = (0, 0, None);
        Self {
            dev,
            ino,
            len: metadata.len(),
            modified: metadata.modified().ok(),
            changed,
        }
    }
}

/// Reads Claude Code's live-session registry (`<config dir>/sessions/`),
/// parsing each entry file once per version of it.
///
/// The recorder's native-session discovery reads the registry on every pass
/// (`specs/AHR-Event-Fusion.md` § "Native Session Ownership Invariant",
/// rule 3). A host running many Claude Code processes has as many entries,
/// and re-reading and re-parsing every one of them on every pass of every
/// recorder was a large share of an idle recorder's CPU. An entry's content
/// is cached by [`RegistryEntryStamp`], so an unchanged file is not opened
/// again; whether its process is still live is not content and is checked on
/// every read, as before. Entries no longer listed are forgotten, so the cache
/// holds at most one parse per entry the registry lists.
#[derive(Debug, Default)]
pub struct ClaudeRegistryReader {
    entries: HashMap<PathBuf, (RegistryEntryStamp, Option<ParsedRegistryEntry>)>,
    /// This host's PID domain, read once ([`this_pid_domain`]).
    pid_domain: Option<Option<String>>,
    /// How many entry files have been opened and parsed: the cache misses.
    files_read: u64,
}

impl ClaudeRegistryReader {
    /// An empty reader.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How many registry entry files this reader has opened and parsed.
    #[must_use]
    pub fn files_read(&self) -> u64 {
        self.files_read
    }

    /// Forget what was parsed from the entry at `path`, so its next read
    /// parses it again: a change was reported for it (a rewrite within one
    /// timestamp tick keeps its size and times).
    pub fn forget(&mut self, path: &Path) {
        self.entries.remove(path);
    }

    /// The registration of the one live process `accept`ed by its pid whose
    /// entry in `config_dir` names `session_id`: `None` when no such entry
    /// does, or more than one does.
    pub fn of_session(
        &mut self,
        config_dir: &Path,
        session_id: &str,
        accept: impl Fn(u32) -> bool,
    ) -> Option<ClaudeRegistration> {
        let mut found = None;
        for (registration, named) in self.live_registrations(config_dir, usize::MAX) {
            if named == session_id
                && accept(registration.pid)
                && found.replace(registration).is_some()
            {
                return None;
            }
        }
        found
    }

    /// Every entry of a live process this host can check in `config_dir`'s
    /// registry, as `(pid, session id)`, reading at most `limit` directory
    /// entries: the session map of rule 3 of `specs/AHR-Event-Fusion.md`
    /// § "Native Session Ownership Invariant", which asks which process runs
    /// each new session.
    pub fn live_entries(&mut self, config_dir: &Path, limit: usize) -> Vec<(u32, String)> {
        self.live_registrations(config_dir, limit)
            .into_iter()
            .map(|(registration, session_id)| (registration.pid, session_id))
            .collect()
    }

    /// The session the registered process runs now: `None` once its entry is
    /// gone, names another process, or its process is no longer live.
    pub fn current_session_id(&mut self, registration: &ClaudeRegistration) -> Option<String> {
        let (now, session_id) = self.read(&registration.entry)?;
        (now == *registration).then_some(session_id)
    }

    /// Every live registration listed in `config_dir`'s registry (at most
    /// `limit` directory entries), forgetting the cached entries it no
    /// longer lists.
    fn live_registrations(
        &mut self,
        config_dir: &Path,
        limit: usize,
    ) -> Vec<(ClaudeRegistration, String)> {
        let registry = config_dir.join("sessions");
        let Ok(entries) = std::fs::read_dir(&registry) else {
            self.entries.retain(|path, _| !path.starts_with(&registry));
            return Vec::new();
        };
        let mut listed = HashSet::new();
        let mut live = Vec::new();
        for entry in entries.map_while(Result::ok).take(limit) {
            let path = entry.path();
            if let Some(found) = self.read(&path) {
                live.push(found);
            }
            listed.insert(path);
        }
        self.entries
            .retain(|path, _| !path.starts_with(&registry) || listed.contains(path));
        live
    }

    /// The entry at `path` and the session it names, when it is an entry of a
    /// live process this host can check (an entry of another PID domain is
    /// not proof of anything here).
    fn read(&mut self, path: &Path) -> Option<(ClaudeRegistration, String)> {
        let file_pid = path.file_name()?.to_str()?.strip_suffix(".json")?.parse::<u32>().ok()?;
        let Ok(metadata) = std::fs::symlink_metadata(path) else {
            self.entries.remove(path);
            return None;
        };
        if !metadata.is_file() || metadata.len() > MAX_REGISTRY_ENTRY_BYTES {
            self.entries.remove(path);
            return None;
        }
        let stamp = RegistryEntryStamp::of(&metadata);
        let parsed = match self.entries.get(path) {
            Some((cached, parsed)) if *cached == stamp => parsed.clone(),
            _ => {
                self.files_read = self.files_read.saturating_add(1);
                let parsed = parse_registry_entry(path, file_pid);
                self.entries.insert(path.to_path_buf(), (stamp, parsed.clone()));
                parsed
            }
        }?;
        if let Some(domain) = parsed.pid_domain.as_deref() {
            let ours = self.pid_domain.get_or_insert_with(this_pid_domain);
            if ours.as_deref().is_some_and(|ours| ours != domain) {
                return None;
            }
        }
        if !process_is_live(parsed.pid, parsed.proc_start.as_deref()) {
            return None;
        }
        Some((
            ClaudeRegistration {
                entry: path.to_path_buf(),
                pid: parsed.pid,
                proc_start: parsed.proc_start,
            },
            parsed.session_id?,
        ))
    }
}

/// Parse the registry entry at `path` (a `<pid>.json` named for `file_pid`):
/// `None` when it cannot be read or is not JSON.
fn parse_registry_entry(path: &Path, file_pid: u32) -> Option<ParsedRegistryEntry> {
    let entry: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let pid = entry["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .unwrap_or(file_pid);
    Some(ParsedRegistryEntry {
        pid,
        proc_start: entry["procStart"].as_str().map(str::to_string),
        pid_domain: entry["pidDomain"].as_str().map(str::to_string),
        session_id: entry["sessionId"].as_str().map(str::to_string),
    })
}

/// Rule 1: a `<config dir>/sessions/<pid>.json` entry that names `session_id`
/// for a live process.
fn claude_registry_owner(config_dir: &Path, session_id: &str) -> Option<NativeSessionOwner> {
    let registry = config_dir.join("sessions");
    let entries = std::fs::read_dir(&registry).ok()?;
    let ours = this_pid_domain();
    let mut found = Vec::new();
    for entry in entries.map_while(Result::ok) {
        let path = entry.path();
        let Some(file_pid) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".json"))
            .and_then(|stem| stem.parse::<u32>().ok())
        else {
            continue;
        };
        // Never follow a link out of the store, and never read something
        // that is not a plausible entry.
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_file() || metadata.len() > MAX_REGISTRY_ENTRY_BYTES {
            continue;
        }
        let Some(entry_json) = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        else {
            continue;
        };
        if entry_json["sessionId"].as_str() != Some(session_id) {
            continue;
        }
        let pid = entry_json["pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok())
            .unwrap_or(file_pid);
        if let (Some(domain), Some(ours)) = (entry_json["pidDomain"].as_str(), ours.as_deref()) {
            if domain != ours {
                // A namespace of this machine no process runs in any more:
                // the entry outlived its process (#685).
                if pid_namespace_of_this_machine_is_gone(domain, ours, &path) {
                    continue;
                }
                found.push(NativeSessionOwner::UnverifiableRegistration {
                    pid,
                    entry: path,
                    domain: domain.to_string(),
                });
                continue;
            }
        }
        if process_is_live(pid, entry_json["procStart"].as_str()) {
            // A live owner is the strongest evidence; report it first.
            return Some(NativeSessionOwner::RegisteredProcess { pid, entry: path });
        }
    }
    found.into_iter().next()
}

/// This host's PID domain as Claude Code spells it
/// (`linux:<machine-id>:pid:[<pid namespace inode>]`); `None` where it is not
/// known, and then entries are judged by their pid alone.
fn this_pid_domain() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let machine_id = ["/etc/machine-id", "/var/lib/dbus/machine-id"]
            .iter()
            .find_map(|path| std::fs::read_to_string(path).ok())
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())?;
        let namespace = std::fs::read_link("/proc/self/ns/pid").ok()?;
        Some(format!(
            "linux:{machine_id}:{}",
            namespace.to_string_lossy()
        ))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Whether `domain` names a PID namespace of this machine (`linux:<machine
/// id>:pid:[<inode>]`, the machine id the same as in `ours`) that no process
/// is in any more. Only a process in the initial PID namespace sees every
/// process of the machine in `/proc`; from any other namespace (a sandbox's,
/// Claude Code's own Bash sandbox included) the answer is `false`, and so it
/// is when `/proc` cannot be read (evidence that cannot be read is not
/// proof), or when `entry` is not this user's (the processes another user
/// runs may all be unreadable here) unless this process is root.
fn pid_namespace_of_this_machine_is_gone(domain: &str, ours: &str, entry: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt as _;
        // SAFETY: geteuid has no preconditions.
        let euid = unsafe { libc::geteuid() };
        if euid != 0
            && !std::fs::symlink_metadata(entry).is_ok_and(|metadata| metadata.uid() == euid)
        {
            return false;
        }
        let split = |domain: &str| {
            let (machine, namespace) = domain.strip_prefix("linux:")?.split_once(':')?;
            let inode = namespace.strip_prefix("pid:[")?.strip_suffix(']')?;
            (!inode.is_empty() && inode.bytes().all(|b| b.is_ascii_digit()))
                .then(|| (machine.to_string(), namespace.to_string()))
        };
        let (Some((their_machine, namespace)), Some((our_machine, our_namespace))) =
            (split(domain), split(ours))
        else {
            return false;
        };
        their_machine == our_machine
            && our_namespace == INITIAL_PID_NAMESPACE
            && pid_namespace_has_processes(&namespace) == Some(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (domain, ours, entry);
        false
    }
}

/// The initial PID namespace as `/proc/<pid>/ns/pid` reads it
/// (`PROC_PID_INIT_INO`).
#[cfg(target_os = "linux")]
const INITIAL_PID_NAMESPACE: &str = "pid:[4026531836]";

/// Whether a process this host shows is in the PID namespace `namespace`
/// (`pid:[<inode>]`, as `/proc/<pid>/ns/pid` reads); `None` when `/proc`
/// cannot be read, or a process that may be the agent cannot.
///
/// A process that is not dumpable (a file-capability daemon; Claude Code in
/// code-review mode, which makes itself so) has a link only its namespace's
/// owner may read. Such a process of another user is not this user's agent,
/// and one of this user's in the initial namespace (its `status` lists a
/// single pid in `NSpid`) is not in the namespace judged; any other one, of
/// this user and in a nested namespace, might be, and the answer is `None`.
#[cfg(target_os = "linux")]
fn pid_namespace_has_processes(namespace: &str) -> Option<bool> {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() }.to_string();
    for entry in std::fs::read_dir("/proc").ok()?.map_while(Result::ok) {
        let is_pid = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()));
        if !is_pid {
            continue;
        }
        match std::fs::read_link(entry.path().join("ns/pid")) {
            Ok(link) if link.as_os_str() == namespace => return Some(true),
            Ok(_) => {}
            Err(_) => {
                let Ok(status) = std::fs::read_to_string(entry.path().join("status")) else {
                    // Exited since the listing, or hidden: not this user's.
                    continue;
                };
                let field = |name: &str| {
                    status
                        .lines()
                        .find_map(|line| line.strip_prefix(name))
                        .map(|values| values.split_whitespace().collect::<Vec<_>>())
                        .unwrap_or_default()
                };
                if field("Uid:").first() == Some(&uid.as_str()) && field("NSpid:").len() > 1 {
                    return None;
                }
            }
        }
    }
    Some(false)
}

/// The start time Claude Code records as `procStart` on macOS, in Unix
/// seconds: the process's start in UTC, as `Wed Nov 11 09:03:04 2026` (the
/// day padded with a space or not; observed in 2.1.312).
#[cfg(any(target_os = "macos", test))]
fn claude_proc_start_unix_secs(proc_start: &str) -> Option<i64> {
    let normalized = proc_start.split_whitespace().collect::<Vec<_>>().join(" ");
    chrono::NaiveDateTime::parse_from_str(&normalized, "%a %b %e %H:%M:%S %Y")
        .ok()
        .map(|start| start.and_utc().timestamp())
}

/// When process `pid` started, in Unix seconds (`proc_pidinfo`).
#[cfg(target_os = "macos")]
fn macos_start_unix_secs(pid: u32) -> Option<i64> {
    // SAFETY: PROC_PIDTBSDINFO into a proc_bsdinfo-sized buffer.
    unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let used = libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        );
        (used == size).then(|| i64::try_from(info.pbi_start_tvsec).unwrap_or(i64::MAX))
    }
}

/// Whether process `pid` is live and, when `proc_start` is given and the
/// platform tells start times, started then.
fn process_is_live(pid: u32, proc_start: Option<&str>) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => match proc_start {
                Some(expected) => linux_start_time(&stat).is_some_and(|start| start == expected),
                None => true,
            },
            // `/proc` mounted with `hidepid`, or no `/proc` at all: the start
            // time cannot be compared, so whether the pid exists decides, and
            // an existing process counts as the owner (the check errs toward
            // refusing).
            Err(_) => unix_pid_exists(pid),
        }
    }
    #[cfg(target_os = "macos")]
    {
        // A pid reused since the entry's process exited (after a crash or a
        // reboot) started at another time than the entry records (#685). A
        // start that cannot be read or parsed leaves the pid to decide, and
        // the check errs toward refusing.
        unix_pid_exists(pid)
            && match (
                proc_start.and_then(claude_proc_start_unix_secs),
                macos_start_unix_secs(pid),
            ) {
                (Some(recorded), Some(actual)) => (recorded - actual).abs() <= 1,
                _ => true,
            }
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    {
        let _ = proc_start;
        unix_pid_exists(pid)
    }
    #[cfg(not(unix))]
    {
        let _ = proc_start;
        let mut system = sysinfo::System::new();
        let pid = sysinfo::Pid::from_u32(pid);
        // Off Linux sysinfo reads only the pid asked for, so this check keeps it
        // (`ah_proc_contain::identity` falls back to the same call; RA-M6).
        #[allow(clippy::disallowed_methods)]
        system.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(&[pid]),
            true,
            sysinfo::ProcessRefreshKind::new(),
        );
        system.process(pid).is_some()
    }
}

/// Whether a process `pid` exists, by `kill(pid, 0)`, which delivers nothing
/// and only checks the pid: `EPERM` means it exists under another account
/// (kill(2)).
#[cfg(unix)]
pub(crate) fn unix_pid_exists(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 performs only the existence and permission check.
    let answer = unsafe { libc::kill(pid, 0) };
    answer == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Field 22 (`starttime`) of a `/proc/<pid>/stat` line, counted after the
/// parenthesised command name, which may itself hold spaces and parentheses
/// (proc(5)).
#[cfg(target_os = "linux")]
fn linux_start_time(stat: &str) -> Option<&str> {
    let after_command = &stat[stat.rfind(')')? + 1..];
    // Fields 3 onwards follow the command; starttime is field 22.
    after_command.split_whitespace().nth(22 - 3)
}

/// Rule 2: Codex's `thread-writer-locks/<thread>.lock` is held.
fn codex_writer_lock_owner(codex_home: &Path, thread_id: &str) -> Option<NativeSessionOwner> {
    let lock = codex_home.join("thread-writer-locks").join(format!("{thread_id}.lock"));
    let metadata = std::fs::symlink_metadata(&lock).ok()?;
    if !metadata.is_file() {
        return None;
    }
    // Read-only: the probe never creates or changes the lock file.
    let file = std::fs::File::open(&lock).ok()?;
    match file.try_lock_shared() {
        Ok(()) => {
            let _ = file.unlock();
            None
        }
        Err(std::fs::TryLockError::WouldBlock) => Some(NativeSessionOwner::WriterLock { lock }),
        // A lock the filesystem cannot take tells nothing.
        Err(_) => None,
    }
}

/// Rule 3: a process holding `transcript` open (Linux only).
fn open_descriptor_owner(transcript: &Path) -> Option<u32> {
    open_descriptor_holders_until(transcript, None, true).into_iter().next()
}

/// Every process this user may inspect that holds `path` open (Linux only;
/// empty elsewhere).
#[must_use]
pub fn open_descriptor_holders(path: &Path) -> Vec<u32> {
    open_descriptor_holders_until(path, None, false)
}

/// The processes among `pids` that hold `path` open (Linux only; empty
/// elsewhere): the session map of an agent that keeps its session file open
/// while it runs, asked of the agent's own processes only
/// (`crate::session_watchers::session_attribution`), so that only their
/// descriptors are read.
#[must_use]
pub fn open_descriptor_holders_among(
    path: &Path,
    pids: &std::collections::HashSet<u32>,
) -> Vec<u32> {
    open_descriptor_holders_until(path, Some(pids), false)
}

/// The processes holding `transcript` open, among `among` when given,
/// stopping at the first one when `first_only`.
fn open_descriptor_holders_until(
    transcript: &Path,
    among: Option<&std::collections::HashSet<u32>>,
    first_only: bool,
) -> Vec<u32> {
    // Filled only where `/proc` lists descriptors.
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut holders = Vec::new();
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(target) = std::fs::canonicalize(transcript) else {
            return holders;
        };
        let Ok(identity) = std::fs::metadata(&target) else {
            return holders;
        };
        let Ok(processes) = std::fs::read_dir("/proc") else {
            return holders;
        };
        'processes: for process in processes.map_while(Result::ok) {
            let Some(pid) = process.file_name().to_str().and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            if among.is_some_and(|among| !among.contains(&pid)) {
                continue;
            }
            // Another account's descriptors are not readable; skipped.
            let Ok(descriptors) = std::fs::read_dir(process.path().join("fd")) else {
                continue;
            };
            for descriptor in descriptors.map_while(Result::ok) {
                // Compare the link first, so that no unrelated descriptor (a
                // socket, a file on a stalled mount) is ever stat-ed.
                if std::fs::read_link(descriptor.path()).ok().as_deref() != Some(&target) {
                    continue;
                }
                if std::fs::metadata(descriptor.path())
                    .is_ok_and(|open| open.dev() == identity.dev() && open.ino() == identity.ino())
                {
                    holders.push(pid);
                    if first_only {
                        break 'processes;
                    }
                    continue 'processes;
                }
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (transcript, among, first_only);
    }
    holders
}

/// Rule 4: how long ago `transcript` was written, when that is less than
/// `quiet_period` (a modification time in the future counts as now).
fn recent_write(transcript: &Path, quiet_period: Duration, now: SystemTime) -> Option<Duration> {
    let modified = std::fs::metadata(transcript).ok()?.modified().ok()?;
    let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
    (age < quiet_period).then_some(age)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "11111111-2222-4333-8444-555555555555";

    fn probe<'a>(
        store: NativeSessionStore,
        root: &'a Path,
        transcript: &'a Path,
    ) -> NativeSessionProbe<'a> {
        NativeSessionProbe {
            store,
            store_root: root,
            session_id: SESSION,
            transcript,
            quiet_period: NATIVE_SESSION_QUIET_PERIOD,
            now: SystemTime::now(),
        }
    }

    /// A transcript last written `age` ago.
    fn transcript_aged(dir: &Path, age: Duration) -> PathBuf {
        let path = dir.join(format!("{SESSION}.jsonl"));
        std::fs::write(&path, "{}\n").expect("write transcript");
        let file = std::fs::File::options().write(true).open(&path).expect("open");
        file.set_modified(SystemTime::now() - age).expect("set mtime");
        path
    }

    fn quiet_transcript(dir: &Path) -> PathBuf {
        transcript_aged(dir, Duration::from_secs(3600))
    }

    /// A child that lives until the guard drops.
    #[cfg(unix)]
    struct Sleeper(std::process::Child);

    #[cfg(unix)]
    impl Sleeper {
        fn spawn(stdin: Option<&Path>) -> Self {
            let mut command = std::process::Command::new("sleep");
            command.arg("300");
            if let Some(path) = stdin {
                command.stdin(std::fs::File::open(path).expect("open stdin"));
            }
            Self(command.spawn().expect("spawn sleep"))
        }

        fn pid(&self) -> u32 {
            self.0.id()
        }
    }

    #[cfg(unix)]
    impl Drop for Sleeper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Write `<config>/sessions/<pid>.json` naming `session_id` for `pid`.
    #[cfg(unix)]
    fn write_registry_entry(config: &Path, pid: u32, session_id: &str) -> PathBuf {
        let registry = config.join("sessions");
        std::fs::create_dir_all(&registry).expect("registry");
        let path = registry.join(format!("{pid}.json"));
        std::fs::write(
            &path,
            serde_json::json!({ "pid": pid, "sessionId": session_id }).to_string(),
        )
        .expect("write entry");
        path
    }

    /// An unchanged registry is parsed once however often it is read; a
    /// rewritten entry is parsed again and its new session returned, also
    /// when the rewrite keeps its size and modification time.
    #[cfg(unix)]
    #[test]
    fn the_registry_reader_parses_each_entry_version_once() {
        let temp = tempfile::TempDir::new().expect("temp");
        let agent = Sleeper::spawn(None);
        let other = Sleeper::spawn(None);
        let entry = write_registry_entry(temp.path(), agent.pid(), SESSION);
        write_registry_entry(temp.path(), other.pid(), "another-session");
        let mut reader = ClaudeRegistryReader::new();
        let mut first = reader.live_entries(temp.path(), usize::MAX);
        first.sort();
        assert_eq!(reader.files_read(), 2);
        for _ in 0..5 {
            let mut again = reader.live_entries(temp.path(), usize::MAX);
            again.sort();
            assert_eq!(again, first);
        }
        assert_eq!(
            reader.files_read(),
            2,
            "an unchanged entry is not parsed again"
        );

        let registration = reader
            .of_session(temp.path(), SESSION, |pid| pid == agent.pid())
            .expect("the agent's registration");
        assert_eq!(reader.files_read(), 2);
        assert_eq!(
            reader.current_session_id(&registration).as_deref(),
            Some(SESSION)
        );

        // `/clear`: the same process now runs another session, written with
        // the same length, and its modification time put back. The kernel
        // stamps file times from a coarse clock (a tick of 1-10 ms unless the
        // file system has multigrain timestamps), so the rewrite is made a
        // tick later, as a real `/clear` is; within one tick only a reported
        // change tells them apart (`forget`, below).
        let modified = std::fs::metadata(&entry).expect("stat").modified().expect("mtime");
        std::thread::sleep(Duration::from_millis(50));
        let successor = "11111111-2222-4333-8444-666666666666";
        write_registry_entry(temp.path(), agent.pid(), successor);
        std::fs::File::options()
            .write(true)
            .open(&entry)
            .expect("open")
            .set_modified(modified)
            .expect("restore mtime");
        assert_eq!(
            reader.current_session_id(&registration).as_deref(),
            Some(successor),
            "a rewritten entry is read again"
        );
        assert_eq!(reader.files_read(), 3);

        // Within one tick: the stamp may not change, but a change reported
        // for the entry makes the next read parse it again.
        write_registry_entry(temp.path(), agent.pid(), SESSION);
        reader.forget(&entry);
        assert_eq!(
            reader.current_session_id(&registration).as_deref(),
            Some(SESSION),
            "a forgotten entry is read again"
        );
        assert_eq!(reader.files_read(), 4);
    }

    /// Liveness is not cached with the content: an entry whose process has
    /// exited names nobody, although its file is unchanged; and a removed
    /// entry is forgotten.
    #[cfg(unix)]
    #[test]
    fn the_registry_reader_checks_liveness_on_every_read() {
        let temp = tempfile::TempDir::new().expect("temp");
        let agent = Sleeper::spawn(None);
        let entry = write_registry_entry(temp.path(), agent.pid(), SESSION);
        let mut reader = ClaudeRegistryReader::new();
        let registration = reader
            .of_session(temp.path(), SESSION, |_| true)
            .expect("the live registration");
        drop(agent);
        assert_eq!(reader.current_session_id(&registration), None);
        assert!(reader.live_entries(temp.path(), usize::MAX).is_empty());
        assert_eq!(
            reader.files_read(),
            1,
            "the unchanged entry was not parsed again"
        );
        std::fs::remove_file(&entry).expect("remove entry");
        assert!(reader.live_entries(temp.path(), usize::MAX).is_empty());
        assert!(reader.entries.is_empty(), "a removed entry is forgotten");
    }

    #[cfg(unix)]
    fn write_entry(root: &Path, file_pid: u32, entry: serde_json::Value) -> PathBuf {
        let dir = root.join("sessions");
        std::fs::create_dir_all(&dir).expect("registry dir");
        let path = dir.join(format!("{file_pid}.json"));
        std::fs::write(&path, entry.to_string()).expect("write entry");
        path
    }

    #[cfg(target_os = "linux")]
    fn start_time_of(pid: u32) -> String {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("stat");
        linux_start_time(&stat).expect("starttime").to_string()
    }

    /// Claude Code's registry: a live process naming the session owns it; a
    /// gone process, a reused pid, another session and an unreadable entry do
    /// not.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_claude_registry_names_a_live_owner_only() {
        let root = tempfile::tempdir().expect("root");
        let transcript = quiet_transcript(root.path());
        let probe = probe(NativeSessionStore::ClaudeCode, root.path(), &transcript);
        assert_eq!(live_owner(&probe), None, "no registry, no owner");

        let live = Sleeper::spawn(None);
        // Only Linux records the process start and pid domain below.
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        let mut entry = serde_json::json!({"pid": live.pid(), "sessionId": SESSION});
        #[cfg(target_os = "linux")]
        {
            entry["procStart"] = start_time_of(live.pid()).into();
            entry["pidDomain"] = this_pid_domain().expect("this host's domain").into();
        }
        let path = write_entry(root.path(), live.pid(), entry.clone());
        assert_eq!(
            live_owner(&probe),
            Some(NativeSessionOwner::RegisteredProcess {
                pid: live.pid(),
                entry: path.clone()
            })
        );

        // Another session's entry says nothing about this one.
        let mut other = entry.clone();
        other["sessionId"] = "99999999-2222-4333-8444-555555555555".into();
        std::fs::write(&path, other.to_string()).expect("rewrite");
        assert_eq!(live_owner(&probe), None, "another session's entry");

        // An entry that is not JSON is skipped.
        std::fs::write(&path, "not json").expect("rewrite");
        assert_eq!(live_owner(&probe), None, "unreadable entry");

        // The pid now names another process (or the same pid started at
        // another time): the agent that wrote the entry is gone.
        #[cfg(target_os = "linux")]
        {
            let mut reused = entry.clone();
            reused["procStart"] = "1".into();
            std::fs::write(&path, reused.to_string()).expect("rewrite");
            assert_eq!(live_owner(&probe), None, "a reused pid");
        }

        // The process exited and left its entry behind.
        let mut gone = std::process::Command::new("true").spawn().expect("spawn true");
        let gone_pid = gone.id();
        gone.wait().expect("wait");
        std::fs::remove_file(&path).expect("remove");
        write_entry(
            root.path(),
            gone_pid,
            serde_json::json!({"pid": gone_pid, "sessionId": SESSION}),
        );
        assert_eq!(live_owner(&probe), None, "an exited process");
    }

    /// An entry from another PID domain cannot be checked here, so it counts.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn a_registration_from_another_pid_domain_counts() {
        let root = tempfile::tempdir().expect("root");
        let transcript = quiet_transcript(root.path());
        let entry = write_entry(
            root.path(),
            4242,
            serde_json::json!({
                "pid": 4242, "sessionId": SESSION,
                "pidDomain": "linux:0000000000000000000000000000ffff:pid:[1]",
            }),
        );
        let owner = live_owner(&probe(
            NativeSessionStore::ClaudeCode,
            root.path(),
            &transcript,
        ));
        assert_eq!(
            owner,
            Some(NativeSessionOwner::UnverifiableRegistration {
                pid: 4242,
                entry,
                domain: "linux:0000000000000000000000000000ffff:pid:[1]".to_string(),
            })
        );
    }

    /// Codex's writer lock: held means owned; free, or absent, means not, and
    /// the probe creates nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn a_held_codex_writer_lock_owns_the_thread() {
        let root = tempfile::tempdir().expect("root");
        let transcript = quiet_transcript(root.path());
        let probe = probe(NativeSessionStore::Codex, root.path(), &transcript);
        let locks = root.path().join("thread-writer-locks");
        assert_eq!(live_owner(&probe), None);
        assert!(!locks.exists(), "the probe created nothing");

        std::fs::create_dir_all(&locks).expect("locks dir");
        let lock = locks.join(format!("{SESSION}.lock"));
        let writer = std::fs::File::create(&lock).expect("create lock");
        writer.lock().expect("lock");
        assert_eq!(
            live_owner(&probe),
            Some(NativeSessionOwner::WriterLock { lock: lock.clone() })
        );
        writer.unlock().expect("unlock");
        assert_eq!(live_owner(&probe), None, "a released lock");
        assert_eq!(
            std::fs::metadata(&lock).expect("lock").len(),
            0,
            "the probe did not write the lock file"
        );
    }

    /// A process holding the transcript open owns it.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn a_process_with_the_transcript_open_owns_it() {
        let root = tempfile::tempdir().expect("root");
        let transcript = quiet_transcript(root.path());
        let probe = probe(NativeSessionStore::Codex, root.path(), &transcript);
        let holder = Sleeper::spawn(Some(&transcript));
        assert_eq!(
            live_owner(&probe),
            Some(NativeSessionOwner::OpenDescriptor { pid: holder.pid() })
        );
        drop(holder);
        assert_eq!(live_owner(&probe), None, "closed with its process");
    }

    /// A transcript written within the quiet period is owned; an older one is
    /// not.
    #[test]
    #[serial_test::parallel(env)]
    fn a_recent_write_owns_the_session() {
        let root = tempfile::tempdir().expect("root");
        let transcript = transcript_aged(root.path(), Duration::from_secs(5));
        let owner = live_owner(&probe(
            NativeSessionStore::ClaudeCode,
            root.path(),
            &transcript,
        ));
        assert!(
            matches!(owner, Some(NativeSessionOwner::RecentWrite { age }) if age < NATIVE_SESSION_QUIET_PERIOD),
            "{owner:?}"
        );
        let transcript = transcript_aged(root.path(), NATIVE_SESSION_QUIET_PERIOD * 2);
        assert_eq!(
            live_owner(&probe(
                NativeSessionStore::ClaudeCode,
                root.path(),
                &transcript
            )),
            None
        );
    }

    /// An entry of another PID namespace of this machine in which no process
    /// runs any more (an agent in its own namespace, a sandboxed one, that
    /// crashed) outlived its process and names no owner (#685).
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn a_registration_from_a_gone_pid_namespace_of_this_machine_names_no_owner() {
        let ours = this_pid_domain().expect("this host's PID domain (machine id and namespace)");
        // Only a process in the initial PID namespace judges a namespace gone.
        if !ours.ends_with(INITIAL_PID_NAMESPACE) {
            ci_skip_tracker::skip_void!(
                format!("this test runs outside the initial PID namespace ({ours})").as_str()
            );
        }
        let machine = ours
            .strip_prefix("linux:")
            .and_then(|rest| rest.split_once(':'))
            .map(|(machine, _)| machine)
            .expect("a Linux PID domain");
        let dir = tempfile::tempdir().expect("tempdir");
        let transcript = quiet_transcript(dir.path());
        let sleeper = Sleeper::spawn(None);
        // A namespace inode no process is in: the agent's namespace, gone with it.
        write_entry(
            dir.path(),
            sleeper.pid(),
            serde_json::json!({
                "pid": sleeper.pid(),
                "sessionId": SESSION,
                "pidDomain": format!("linux:{machine}:pid:[4294967294]"),
            }),
        );
        assert_eq!(
            live_owner(&probe(
                NativeSessionStore::ClaudeCode,
                dir.path(),
                &transcript
            )),
            None
        );
    }

    /// An entry of another PID namespace of this machine that a process is
    /// still in stays an owner that cannot be checked (#685): an agent in a
    /// sandbox's namespace is live while anything runs in it.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn a_registration_from_a_live_pid_namespace_of_this_machine_counts() {
        let ours = this_pid_domain().expect("this host's PID domain (machine id and namespace)");
        // Only a process in the initial PID namespace judges a namespace gone.
        if !ours.ends_with(INITIAL_PID_NAMESPACE) {
            ci_skip_tracker::skip_void!(
                format!("this test runs outside the initial PID namespace ({ours})").as_str()
            );
        }
        let machine = ours
            .strip_prefix("linux:")
            .and_then(|rest| rest.split_once(':'))
            .map(|(machine, _)| machine)
            .expect("a Linux PID domain");
        // A process in a PID namespace of its own: `unshare` forks `sleep`
        // into it, and kills it when it is killed itself (`--kill-child`), so
        // nothing outlives the test.
        let mut unshare = match std::process::Command::new("unshare")
            .args([
                "--user",
                "--map-root-user",
                "--pid",
                "--fork",
                "--kill-child",
                "sleep",
                "300",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                ci_skip_tracker::skip_void!(
                    format!("unshare is not available here: {error}").as_str()
                );
            }
        };
        let in_namespace = (0..100).find_map(|_| {
            std::thread::sleep(Duration::from_millis(20));
            let children =
                std::fs::read_to_string(format!("/proc/{0}/task/{0}/children", unshare.id()))
                    .ok()?;
            let child = children.split_whitespace().next()?.to_string();
            std::fs::read_link(format!("/proc/{child}/ns/pid")).ok()
        });
        let Some(namespace) = in_namespace else {
            let _ = unshare.kill();
            let _ = unshare.wait();
            ci_skip_tracker::skip_void!("this host does not allow an unprivileged PID namespace");
        };
        let namespace = namespace.to_string_lossy().into_owned();
        let dir = tempfile::tempdir().expect("tempdir");
        let transcript = quiet_transcript(dir.path());
        let domain = format!("linux:{machine}:{namespace}");
        let entry = write_entry(
            dir.path(),
            1,
            serde_json::json!({ "pid": 1, "sessionId": SESSION, "pidDomain": domain }),
        );
        let owner = live_owner(&probe(
            NativeSessionStore::ClaudeCode,
            dir.path(),
            &transcript,
        ));
        let _ = unshare.kill();
        let _ = unshare.wait();
        assert_eq!(
            owner,
            Some(NativeSessionOwner::UnverifiableRegistration {
                pid: 1,
                entry,
                domain,
            })
        );
    }

    /// An entry whose namespace Claude Code could not read
    /// (`linux:<machine id>:`) names no namespace that could be gone, and
    /// stays an owner that cannot be checked.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn a_registration_without_a_pid_namespace_counts() {
        let ours = this_pid_domain().expect("this host's PID domain (machine id and namespace)");
        let machine = ours
            .strip_prefix("linux:")
            .and_then(|rest| rest.split_once(':'))
            .map(|(machine, _)| machine)
            .expect("a Linux PID domain");
        let dir = tempfile::tempdir().expect("tempdir");
        let transcript = quiet_transcript(dir.path());
        let domain = format!("linux:{machine}:");
        let entry = write_entry(
            dir.path(),
            1,
            serde_json::json!({ "pid": 1, "sessionId": SESSION, "pidDomain": domain }),
        );
        assert_eq!(
            live_owner(&probe(
                NativeSessionStore::ClaudeCode,
                dir.path(),
                &transcript
            )),
            Some(NativeSessionOwner::UnverifiableRegistration {
                pid: 1,
                entry,
                domain,
            })
        );
    }

    /// Claude Code's `procStart` on macOS is the process's start in UTC, its
    /// day of the month padded with a space or not.
    #[test]
    #[serial_test::parallel(env)]
    fn a_macos_registry_start_time_is_read_as_utc() {
        assert_eq!(
            claude_proc_start_unix_secs("Wed Nov 11 09:03:04 2026"),
            Some(1_794_387_784)
        );
        assert_eq!(
            claude_proc_start_unix_secs("Thu Nov  5 08:08:09 2026"),
            claude_proc_start_unix_secs("Thu Nov 5 08:08:09 2026")
        );
        assert!(claude_proc_start_unix_secs("Thu Nov  5 08:08:09 2026").is_some());
        assert_eq!(claude_proc_start_unix_secs("198246443"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn start_time_is_read_past_a_command_with_parentheses() {
        let stat = "42 (a (b) c) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 777 19 20";
        assert_eq!(linux_start_time(stat), Some("777"));
    }
}
