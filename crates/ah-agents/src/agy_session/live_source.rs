// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Is an AntiGravity (`agy`) conversation still held by a running agent?
//! (`specs/Native-Session-Migration.md` R6, trap T9.)
//!
//! A conversation is live when either holds:
//!
//! - **An `agy` process names it.** A process of the caller's (same real
//!   user ID on Unix, the rule [`super::source::running_agy_data_roots`]
//!   uses) whose executable or `argv[0]` is `agy` and one of whose arguments
//!   contains the conversation ID (`--conversation <id>`, `--conversation=<id>`,
//!   …). Conversation IDs are v4 UUIDs, so a substring match cannot name
//!   another conversation.
//! - **Its presence lock is held.** `agy` 1.3.6 (package
//!   `jetski/presence`: `Acquire`, `HeldElsewhere`, `tryLockExclusive`,
//!   `Release`; the binary vendors `gofrs/flock`) takes an exclusive,
//!   non-blocking `flock(2)` on `<data root>/presence/<conversation-id>.lock`
//!   while it owns the conversation, refuses a second owner with
//!   `presence: held by another process`, and removes the file on release.
//!   A file left behind by an `agy` that crashed or was killed is **not**
//!   held: the kernel drops a `flock` with its last descriptor. So "held"
//!   means another process holds the lock, never mere existence. The probe
//!   opens the existing file read-only (never creating it) and then only
//!   *asks* the kernel, without taking a lock itself, so it can never make
//!   an `agy` that is acquiring the conversation at that moment see it held:
//!   - macOS keeps `flock(2)` and `fcntl(2)` locks in one lock list, so
//!     `fcntl(F_GETLK)` for a whole-file write lock reports a `flock` held
//!     through any other descriptor (`l_pid` is `-1` for one; checked on
//!     macOS 26);
//!   - Linux keeps them apart (`F_GETLK` never sees a `flock`), but lists
//!     every lock in `/proc/locks` by device and inode, which is read
//!     instead;
//!   - elsewhere (Windows, the BSDs) an exclusive non-blocking lock is tried
//!     and released at once (`std::fs::File::try_lock`, `LockFileEx` as
//!     `gofrs/flock` uses there) — exclusive, so a holder of a shared lock
//!     is seen too; only there could an `agy` acquiring the conversation in
//!     that microsecond window see it held once.
//!
//! The lock is looked for under every data root given (the conversation's own
//! root and every known root: an `agy` started without `--app_data_dir` that
//! opens a conversation through the `antigravity-cli/brain/<id>` symlink
//! keeps its lock under `antigravity-cli`).
//!
//! Detection is best effort and never fails: a process that cannot be
//! inspected is skipped, a lock that cannot be probed counts as held (the
//! warning is the safe side). Nothing here ever signals or stops a process.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::source::{is_agy_process, is_caller_process, is_whole_process};

/// R6's warning for a live source.
pub const LIVE_SOURCE_FORK_WARNING: &str = "the source conversation is still live. The migrated \
     copy is a fork of a live conversation: history added to the source from now on will not \
     reach the copy. Stop the source before using the copy for anything but reading (ah never \
     stops it for you).";

/// What holds a live conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgyLiveHolder {
    /// A running `agy` whose arguments name the conversation.
    Process { pid: u32, command: String },
    /// A presence lock another process holds.
    PresenceLock {
        path: PathBuf,
        /// Why the lock counts as held without a successful probe.
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

impl std::fmt::Display for AgyLiveHolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AgyLiveHolder::Process { pid, command } => write!(f, "agy pid {pid} ({command})"),
            AgyLiveHolder::PresenceLock { path, note: None } => {
                write!(f, "presence lock {} is held", path.display())
            }
            AgyLiveHolder::PresenceLock {
                path,
                note: Some(note),
            } => write!(f, "presence lock {} ({note})", path.display()),
        }
    }
}

/// R6's report for one conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AgyLiveSource {
    /// A running agent still holds the conversation.
    pub live: bool,
    pub holders: Vec<AgyLiveHolder>,
    /// Presence lock files that exist but that no process holds (left by an
    /// `agy` that did not release them); they do not make the source live.
    pub stale_presence_locks: Vec<PathBuf>,
    /// [`LIVE_SOURCE_FORK_WARNING`] when live.
    pub warning: Option<String>,
}

/// The state of one presence lock file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresenceLockState {
    Absent,
    /// Another process holds the lock.
    Held,
    /// The file exists but nobody holds the lock.
    Unheld,
    /// The file exists but could not be probed (the reason).
    Unknown(String),
}

/// Probe `<path>` without creating it and without taking a lock (see the
/// module docs).
pub fn presence_lock_state(path: &Path) -> PresenceLockState {
    // Opened as a session file (SEC-681): a FIFO there cannot block the probe.
    let file = match crate::session_watchers::open_session_file(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return PresenceLockState::Absent,
        Err(err) => return PresenceLockState::Unknown(format!("cannot open it: {err}")),
    };
    probe_lock(&file)
}

/// macOS: ask with `fcntl(F_GETLK)`, which sees `flock` locks there,
/// without locking anything.
#[cfg(target_vendor = "apple")]
fn probe_lock(file: &std::fs::File) -> PresenceLockState {
    use std::os::fd::AsRawFd;

    // SAFETY: `flock` is a plain C struct; all-zero is a valid value.
    let mut query: libc::flock = unsafe { std::mem::zeroed() };
    query.l_type = libc::F_WRLCK as libc::c_short;
    query.l_whence = libc::SEEK_SET as libc::c_short;
    query.l_start = 0;
    query.l_len = 0; // the whole file
    // SAFETY: the descriptor is open for the duration of the call and
    // `query` is a valid `struct flock`; F_GETLK only writes into it.
    let rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut query) };
    if rc == -1 {
        return PresenceLockState::Unknown(format!(
            "cannot query its lock: {}",
            std::io::Error::last_os_error()
        ));
    }
    if query.l_type == libc::F_UNLCK as libc::c_short {
        PresenceLockState::Unheld
    } else {
        PresenceLockState::Held
    }
}

/// Linux: look the file up in `/proc/locks`, which lists `flock` locks
/// (which `F_GETLK` does not see there), without locking anything.
#[cfg(target_os = "linux")]
fn probe_lock(file: &std::fs::File) -> PresenceLockState {
    use std::os::unix::fs::MetadataExt;

    let metadata = match file.metadata() {
        Ok(metadata) => metadata,
        Err(err) => return PresenceLockState::Unknown(format!("cannot stat it: {err}")),
    };
    match std::fs::read_to_string("/proc/locks") {
        Ok(locks) => proc_locks_state(
            &locks,
            (
                u64::from(libc::major(metadata.dev())),
                u64::from(libc::minor(metadata.dev())),
            ),
            metadata.ino(),
        ),
        Err(err) => PresenceLockState::Unknown(format!("cannot read /proc/locks: {err}")),
    }
}

/// Elsewhere: try an exclusive lock and release it at once.
///
/// Exclusive, because only an exclusive request conflicts with **every**
/// holder: a shared request is granted alongside another shared holder
/// (`LockFileEx` on Windows, `flock(2)` on the BSDs), so it would report a
/// lock held shared as unheld. It interferes no more than a shared probe
/// would with what `agy` itself takes — an exclusive lock, which conflicts
/// with either.
#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
fn probe_lock(file: &std::fs::File) -> PresenceLockState {
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            PresenceLockState::Unheld
        }
        Err(std::fs::TryLockError::WouldBlock) => PresenceLockState::Held,
        Err(std::fs::TryLockError::Error(err)) => {
            PresenceLockState::Unknown(format!("cannot probe its lock: {err}"))
        }
    }
}

/// Is the file with device `(major, minor)` and inode `inode` locked,
/// according to the text of Linux's `/proc/locks`? Lines look like
/// `1: FLOCK  ADVISORY  WRITE 1234 fd:01:5678 0 EOF` (major and minor in
/// hex, the inode in decimal); a `->` line is a waiter, not a holder. Some
/// file systems (btrfs subvolumes, overlayfs) report a different device in
/// `stat` than in `/proc/locks`, so a lock on the same inode under another
/// device also counts as held: the warning is the safe side.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn proc_locks_state(locks: &str, (major, minor): (u64, u64), inode: u64) -> PresenceLockState {
    let mut held = false;
    for line in locks.lines() {
        let mut fields = line.split_whitespace().skip(1);
        let Some(first) = fields.next() else {
            continue;
        };
        if first == "->" {
            continue;
        }
        let Some(id) = fields.find(|field| field.matches(':').count() == 2) else {
            continue;
        };
        let mut parts = id.split(':');
        let (Some(maj), Some(min), Some(ino)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if ino.parse::<u64>().ok() != Some(inode) {
            continue;
        }
        let same_device = u64::from_str_radix(maj, 16).ok() == Some(major)
            && u64::from_str_radix(min, 16).ok() == Some(minor);
        if same_device {
            return PresenceLockState::Held;
        }
        held = true;
    }
    if held {
        PresenceLockState::Held
    } else {
        PresenceLockState::Unheld
    }
}

/// `<root>/presence/<conversation-id>.lock`.
pub fn presence_lock_path(data_root: &Path, conversation_id: &str) -> PathBuf {
    data_root.join("presence").join(format!("{conversation_id}.lock"))
}

/// The data root of a transcript at
/// `<root>/brain/<id>/.system_generated/logs/<transcript>`.
pub fn data_root_of_transcript(transcript: &Path) -> Option<PathBuf> {
    let brain_dir = transcript.parent()?.parent()?.parent()?;
    let brain = brain_dir.parent()?;
    if brain.file_name()? != "brain" {
        return None;
    }
    brain.parent().map(Path::to_path_buf)
}

/// The caller's running `agy` processes whose arguments contain
/// `conversation_id`: `(pid, command line)`.
pub fn agy_processes_naming(conversation_id: &str) -> Vec<(u32, String)> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    if conversation_id.trim().is_empty() {
        return Vec::new();
    }
    let mut system = System::new();
    // A discovery scan: what it looks for can be any process of the host,
    // so it reads the whole table by design (RA-M6).
    #[allow(clippy::disallowed_methods)]
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::new()
            .with_cmd(UpdateKind::Always)
            .with_user(UpdateKind::Always),
    );
    let mut found: Vec<(u32, String)> = system
        .processes()
        .iter()
        .filter(|(_, process)| is_whole_process(process))
        .filter(|(_, process)| is_caller_process(process.user_id()))
        .filter(|(_, process)| is_agy_process(process.name(), process.cmd()))
        .filter(|(_, process)| {
            process
                .cmd()
                .iter()
                .skip(1)
                .any(|arg| arg.to_string_lossy().contains(conversation_id))
        })
        .map(|(pid, process)| {
            let command = process
                .cmd()
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ");
            (pid.as_u32(), shorten(&command, 200))
        })
        .collect();
    found.sort();
    found
}

fn shorten(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

/// R6: is `conversation_id` held by a running `agy`? `data_roots` are
/// searched for its presence lock (duplicates, after resolving symlinks, are
/// probed once).
pub fn detect_live_agy_source(conversation_id: &str, data_roots: &[PathBuf]) -> AgyLiveSource {
    let mut report = AgyLiveSource::default();
    for (pid, command) in agy_processes_naming(conversation_id) {
        report.holders.push(AgyLiveHolder::Process { pid, command });
    }
    let mut seen = Vec::new();
    for root in data_roots {
        let path = presence_lock_path(root, conversation_id);
        let key = dunce::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        match presence_lock_state(&path) {
            PresenceLockState::Absent => {}
            PresenceLockState::Held => {
                report.holders.push(AgyLiveHolder::PresenceLock { path, note: None })
            }
            PresenceLockState::Unheld => report.stale_presence_locks.push(path),
            PresenceLockState::Unknown(reason) => {
                report.holders.push(AgyLiveHolder::PresenceLock {
                    path,
                    note: Some(format!("{reason}; assumed held")),
                })
            }
        }
    }
    report.live = !report.holders.is_empty();
    report.warning = report.live.then(|| LIVE_SOURCE_FORK_WARNING.to_string());
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn presence_lock_is_live_only_while_another_holder_has_it() {
        let dir = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let path = presence_lock_path(dir.path(), &id);
        assert_eq!(presence_lock_state(&path), PresenceLockState::Absent);
        assert!(!path.exists(), "the probe never creates the lock file");

        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"").unwrap();
        assert_eq!(
            presence_lock_state(&path),
            PresenceLockState::Unheld,
            "a stale file"
        );
        let stale = detect_live_agy_source(&id, &[dir.path().to_path_buf()]);
        assert!(!stale.live && stale.warning.is_none());
        assert_eq!(stale.stale_presence_locks, vec![path.clone()]);

        // flock(2) locks belong to the open file description, so a lock held
        // through a second descriptor in this process is another holder.
        let holder = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        holder.try_lock().unwrap();
        assert_eq!(presence_lock_state(&path), PresenceLockState::Held);
        let live =
            detect_live_agy_source(&id, &[dir.path().to_path_buf(), dir.path().to_path_buf()]);
        assert!(live.live);
        assert_eq!(live.holders.len(), 1, "a root listed twice is probed once");
        assert!(live.warning.as_deref().unwrap().contains("fork of a live conversation"));
        holder.unlock().unwrap();
        assert_eq!(presence_lock_state(&path), PresenceLockState::Unheld);

        // A shared holder counts too.
        holder.try_lock_shared().unwrap();
        assert_eq!(presence_lock_state(&path), PresenceLockState::Held);
        holder.unlock().unwrap();
        // The probe takes no lock of its own: while probes run back to back
        // on another thread, the exclusive non-blocking flock agy takes on
        // acquiring the conversation never fails.
        #[cfg(any(target_os = "linux", target_vendor = "apple"))]
        {
            use std::sync::atomic::Ordering;
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let probes = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let prober = {
                let (stop, probes, path) = (stop.clone(), probes.clone(), path.clone());
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        let _ = presence_lock_state(&path);
                        probes.fetch_add(1, Ordering::Relaxed);
                    }
                })
            };
            // On a loaded host the prober may not be scheduled before the
            // attempts below are done; they only race it once it probes.
            while probes.load(Ordering::Relaxed) == 0 {
                std::thread::yield_now();
            }
            for attempt in 0..2000 {
                holder.try_lock().unwrap_or_else(|err| {
                    panic!("attempt {attempt}: agy would see it held: {err}")
                });
                holder.unlock().unwrap();
            }
            let probed_during_the_attempts = probes.load(Ordering::Relaxed);
            stop.store(true, Ordering::Relaxed);
            prober.join().unwrap();
            assert!(probed_during_the_attempts > 0, "the probes ran");
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"", "the probe never writes");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn proc_locks_text_is_matched_by_device_and_inode() {
        let locks = "1: FLOCK  ADVISORY  WRITE 4242 fd:01:5678 0 EOF\n\
                     1: -> FLOCK  ADVISORY  WRITE 4243 fd:01:9999 0 EOF\n\
                     2: POSIX  ADVISORY  READ 77 00:2a:1234 0 EOF\n";
        assert_eq!(
            proc_locks_state(locks, (0xfd, 1), 5678),
            PresenceLockState::Held
        );
        assert_eq!(
            proc_locks_state(locks, (0, 0x2a), 1234),
            PresenceLockState::Held
        );
        // Only a waiter on this inode: nobody listed holds it.
        assert_eq!(
            proc_locks_state(locks, (0xfd, 1), 9999),
            PresenceLockState::Unheld
        );
        assert_eq!(
            proc_locks_state(locks, (0xfd, 1), 1),
            PresenceLockState::Unheld
        );
        // The same inode under another device number counts (safe side).
        assert_eq!(
            proc_locks_state(locks, (0x8, 2), 5678),
            PresenceLockState::Held
        );
        assert_eq!(
            proc_locks_state("", (0xfd, 1), 5678),
            PresenceLockState::Unheld
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn data_root_comes_from_the_brain_layout() {
        let transcript = Path::new(
            "/h/.gemini/antigravity/brain/abc/.system_generated/logs/transcript_full.jsonl",
        );
        assert_eq!(
            data_root_of_transcript(transcript),
            Some(PathBuf::from("/h/.gemini/antigravity"))
        );
        assert_eq!(
            data_root_of_transcript(Path::new("/tmp/x/transcript.jsonl")),
            None
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn no_process_names_an_unused_conversation() {
        assert!(agy_processes_naming(&uuid::Uuid::new_v4().to_string()).is_empty());
        assert!(agy_processes_naming("").is_empty());
    }

    /// Set by [`a_multithreaded_agy_is_reported_once`] for this test binary,
    /// which it runs through an `agy` symlink: the path of the file that says its
    /// threads are up.
    const AGY_SLEEPER_READY_ENV: &str = "AH_TEST_AGY_SLEEPER_READY";

    /// Not a test: the body of the multithreaded fake `agy` that
    /// [`a_multithreaded_agy_is_reported_once`] runs.
    #[test]
    #[serial_test::parallel(env)]
    #[ignore = "helper process for a_multithreaded_agy_is_reported_once"]
    fn agy_sleeper_helper() {
        let Some(ready) = std::env::var_os(AGY_SLEEPER_READY_ENV) else {
            return;
        };
        for _ in 0..4 {
            std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_secs(60)));
        }
        std::fs::write(ready, b"ready").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(60));
    }

    /// An `agy` is one holder however many threads it has (`agy` is a Go
    /// program). On Linux the process table lists every thread as its own
    /// entry with the process's name and arguments; only the process counts.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_multithreaded_agy_is_reported_once() {
        let dir = tempfile::tempdir().unwrap();
        let agy = dir.path().join("agy");
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), &agy).unwrap();
        let ready = dir.path().join("ready");
        let id = uuid::Uuid::new_v4().to_string();
        let helper = format!(
            "{}::agy_sleeper_helper",
            module_path!().split_once("::").unwrap().1
        );
        let mut child = std::process::Command::new(&agy)
            // libtest takes the conversation ID as a second name filter
            // that matches no test.
            .args([helper.as_str(), &id, "--exact", "--ignored"])
            .env(AGY_SLEEPER_READY_ENV, &ready)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !ready.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let found = agy_processes_naming(&id);
        let _ = child.kill();
        let _ = child.wait();
        assert!(ready.exists(), "the fake agy started its threads");
        let pids: Vec<u32> = found.iter().map(|(pid, _)| *pid).collect();
        assert_eq!(pids, vec![child.id()], "{found:?}");
    }

    /// A FIFO where the lock file is expected cannot block the probe
    /// (SEC-681): it is opened without blocking and refused.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_fifo_at_the_lock_path_does_not_block_the_probe() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("presence.lock");
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c_path` is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0, "mkfifo");
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(presence_lock_state(&path));
        });
        let state = receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the probe blocked on a FIFO");
        assert!(matches!(state, PresenceLockState::Unknown(_)), "{state:?}");
    }
}
