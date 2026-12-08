// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! When the recorder's native-session discovery runs its next pass
//! (`specs/AHR-Event-Fusion.md` § "Native Session Ownership Invariant",
//! "Discovery wakeups").
//!
//! A discovery pass walks every native session root and reads the agent's
//! session map. Claude Code's root is the whole `<config dir>/projects` tree,
//! shared by every Claude Code process of the home, so a pass on a busy host
//! reads thousands of directories and registry entries. Running one on a
//! timer made an idle recorder spend most of its CPU rescanning directories
//! nothing had changed in. The operator's requirement is that an idle
//! recorder does not rescan session directories on a timer: a pass runs when
//! the file system reports a change under a root or beside it, and otherwise
//! only as a low-rate safety rescan.
//!
//! What is watched is only what can hold this launch's sessions
//! ([`DiscoveryRoot`]). Every Claude Code session of the home writes its
//! transcript under `projects`, a hundred of them at once on a busy host, so
//! a recorder that watched the whole tree received every session's every
//! append: a hundred recorders made it ten thousand deliveries per round of
//! writes, which on macOS all pass through `fseventsd` (measured at 137-196 %
//! CPU there). A launch's sessions are written in its working directory's
//! project directory only (Claude Code's `projects/<slug of the cwd>`), so
//! that directory is watched with everything below it, and `projects` itself
//! only for its entries, so that the project directory's creation is seen.
//! Each watch has a [`WatchMode`]:
//!
//! * [`WatchMode::Recursive`]: a directory and everything below it, every
//!   change (a root that may hold sessions anywhere, a launch's own project
//!   directory);
//! * [`WatchMode::Contents`]: a directory's own entries, their data too (a
//!   side directory discovery reads, such as Claude Code's registry);
//! * [`WatchMode::Entries`]: a directory's own entries being created,
//!   removed or renamed, never a file's data (a narrowed root, and the
//!   directory above a root, whose replacement is the root's).
//!
//! The backends:
//!
//! * **Linux**: inotify, through the [`inotify`] crate
//!   (<https://man7.org/linux/man-pages/man7/inotify.7.html>), with a mask per
//!   mode of the changes discovery acts on only. Reads are never subscribed
//!   to (`IN_OPEN`, `IN_ACCESS`, `IN_CLOSE_NOWRITE`): every reader of the
//!   tree would otherwise wake every recorder, discovery's own reads
//!   included, and on a host whose other recorders still rescan the tree that
//!   is hundreds of thousands of events a second (measured; the `notify`
//!   crate's inotify backend subscribes to `IN_OPEN` unconditionally, so it is
//!   not used here). Events are read by the discovery task itself while it
//!   waits, so no thread is added and the inotify instance closes with the
//!   recording. A directory created under a recursive watch is watched before
//!   its creation is reported, so the pass it starts finds every file created
//!   in it before the watch, and the watch reports every file after.
//! * **macOS**: an FSEvents stream of this module's own
//!   (<https://developer.apple.com/documentation/coreservices/file_system_events>)
//!   for the recursive and contents watches, and kqueue `EVFILT_VNODE` for
//!   the entries watches (<https://man.freebsd.org/cgi/man.cgi?kqueue>). An
//!   FSEvents stream always covers everything below its paths, so a stream on
//!   `projects` would carry every session's writes again: a directory's
//!   entries are watched through a kqueue descriptor on the directory, which
//!   reports `NOTE_WRITE` when an entry is added, removed or renamed and
//!   nothing for writes below it, and never involves `fseventsd`. The stream
//!   coalesces for [`FSEVENTS_LATENCY`] (no `NoDefer`), where the `notify`
//!   crate's has no latency and asks for `NoDefer`, which delivers each write
//!   at once; it asks for file-level events, as discovery's interest is
//!   judged per file (a followed transcript's appends need no pass).
//! * **Windows**: `ReadDirectoryChangesW` through the [`notify`] crate
//!   (<https://docs.rs/notify/8>), whose callback thread records the changes;
//!   a non-recursive watch there covers the directory's own entries only.
//!
//! When no watcher can be made, a path cannot be watched (the per-user inotify
//! watch or instance limit is exhausted: `inotify_add_watch(2)` `ENOSPC`,
//! `inotify_init1(2)` `EMFILE`), or the watcher later reports that it failed,
//! discovery falls back to its timer for the rest of the recording, as
//! before, and says so once: a recording that loses its watcher keeps its
//! transcript.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use ah_core::task_manager_wire::TaskManagerMessage;
use tracing::{debug, warn};

use super::native_watch_hub::{NativeFilesChanged, NativeWatchSubscription};

/// The most distinct changed paths held between two drains. Past it the
/// paths are dropped and a full pass is asked for instead, as for a kernel
/// queue overflow, so a burst of changes cannot grow the recorder's memory.
const PENDING_PATH_LIMIT: usize = 4096;

/// How long the FSEvents stream gathers changes before it delivers them: a
/// burst of writes is one delivery, and a change is seen at most this late.
#[cfg(target_os = "macos")]
const FSEVENTS_LATENCY: f64 = 1.0;

/// What a reported change did to a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// Only the file's data changed (a write or append). A source whose
    /// verdict its data cannot change ignores it.
    Data,
    /// The path was created, removed, renamed or had its metadata changed, or
    /// the platform did not say which: discovery always looks again.
    Structure,
}

/// The changes reported since the last [`DiscoveryWake::take_changes`].
#[derive(Debug, Default)]
pub(crate) struct Changes {
    /// The watcher lost events (inotify `IN_Q_OVERFLOW`, FSEvents
    /// `MustScanSubDirs`) or more paths changed than are kept: a full pass is
    /// due.
    pub(crate) rescan: bool,
    /// Each changed path of interest and what changed it; a path changed both
    /// ways is a [`ChangeKind::Structure`] change.
    pub(crate) paths: HashMap<PathBuf, ChangeKind>,
}

impl Changes {
    fn is_empty(&self) -> bool {
        !self.rescan && self.paths.is_empty()
    }

    /// Whether these changes call for a pass: a lost event, or a change of a
    /// path whose `interest` covers it.
    #[cfg(test)]
    pub(crate) fn need_pass(&self, interest: impl Fn(&Path) -> Interest) -> bool {
        self.needing_pass(interest).is_some()
    }

    /// The changed paths that call for a pass, `Some` and empty after lost
    /// events, or `None` when nothing does.
    pub(crate) fn needing_pass(
        &self,
        interest: impl Fn(&Path) -> Interest,
    ) -> Option<Vec<PathBuf>> {
        if self.rescan {
            return Some(Vec::new());
        }
        let paths = self
            .paths
            .iter()
            .filter(|(path, kind)| match interest(path) {
                Interest::None => false,
                Interest::Structure => **kind == ChangeKind::Structure,
                Interest::All => true,
            })
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        (!paths.is_empty()).then_some(paths)
    }
}

/// Which changes of a path call for a discovery pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Interest {
    /// None: discovery reads the path on every pass anyway, and nothing it
    /// decides now depends on it.
    None,
    /// Only a [`ChangeKind::Structure`] change: the path's verdict does not
    /// depend on its data (a pre-spawn file, a followed transcript).
    Structure,
    /// Every change.
    All,
}

/// A native session root, and which of its entries can hold this launch's
/// sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryRoot {
    pub path: PathBuf,
    /// The names of the root's entries (directories) this launch's sessions
    /// are written in: Claude Code's project directory of the launch's
    /// working directory. Only they are watched, each recursively, and the
    /// root itself for its entries ([`WatchMode::Entries`]), so that their
    /// creation is seen. `None`: a session may be written anywhere below the
    /// root, which is watched recursively.
    pub only: Option<Vec<String>>,
}

impl DiscoveryRoot {
    /// A root whose every directory may hold this launch's sessions.
    pub fn whole(path: PathBuf) -> Self {
        Self { path, only: None }
    }
}

/// How a directory is watched (see the module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum WatchMode {
    /// Its own entries being created, removed or renamed.
    Entries,
    /// Its own entries, and their data.
    Contents,
    /// Everything below it.
    Recursive,
}

/// The paths whose changes discovery cares about.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct InterestSet {
    /// Paths each of whose descendants is of interest: each whole root, each
    /// project directory of a narrowed root, each side directory.
    subtrees: Vec<PathBuf>,
    /// Paths whose ancestors are of interest (their creation or replacement
    /// is theirs): every root.
    roots: Vec<PathBuf>,
}

impl InterestSet {
    pub(crate) fn covers(&self, path: &Path) -> bool {
        self.subtrees.iter().any(|subtree| path.starts_with(subtree))
            || self.roots.iter().chain(&self.subtrees).any(|watched| watched.starts_with(path))
    }
}

/// The changes collected and not yet taken.
#[derive(Debug, Default)]
struct Pending {
    changes: Changes,
    /// The watcher reported that it can no longer watch everything (a new
    /// directory over the watch limit, or a backend error): discovery falls
    /// back to its timer.
    failed: Option<String>,
    /// Changes were lost (a kernel queue overflow): a directory created then
    /// may not be watched, so the recursive watches are walked again.
    rewalk: bool,
}

/// Where changes are collected: written by the backend (the macOS/Windows
/// callback thread, or the reader in the discovery task) and taken by the
/// discovery loop.
#[derive(Debug)]
struct Shared {
    pending: Mutex<Pending>,
    /// Woken on every change of interest; it keeps one permit, so a change
    /// reported while discovery is mid-pass wakes its next wait at once.
    wake: tokio::sync::Notify,
    /// The paths whose changes discovery cares about; the project
    /// directories found on disk are added as they are.
    interest: RwLock<InterestSet>,
    /// Every event the backend received, of interest or not: what the
    /// watches cost (one kernel or FSEvents delivery each).
    events: Arc<AtomicU64>,
}

impl Shared {
    #[cfg(test)]
    fn new(subtrees: Vec<PathBuf>) -> Self {
        Self::counting(
            InterestSet {
                roots: subtrees.clone(),
                subtrees,
            },
            Arc::default(),
        )
    }

    fn counting(interest: InterestSet, events: Arc<AtomicU64>) -> Self {
        Self {
            pending: Mutex::new(Pending::default()),
            wake: tokio::sync::Notify::new(),
            interest: RwLock::new(interest),
            events,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Pending> {
        match self.pending.lock() {
            Ok(pending) => pending,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn set_interest(&self, interest: InterestSet) {
        match self.interest.write() {
            Ok(mut current) => *current = interest,
            Err(poisoned) => *poisoned.into_inner() = interest,
        }
    }

    fn interested_in(&self, path: &Path) -> bool {
        match self.interest.read() {
            Ok(interest) => interest.covers(path),
            Err(poisoned) => poisoned.into_inner().covers(path),
        }
    }

    /// Count `count` events received from the backend.
    fn received(&self, count: u64) {
        self.events.fetch_add(count, Ordering::Relaxed);
    }

    /// Record that `path` changed as `kind`, when it is of interest.
    fn note(&self, path: PathBuf, kind: ChangeKind) {
        if !self.interested_in(&path) {
            return;
        }
        {
            let mut pending = self.lock();
            let changes = &mut pending.changes;
            if changes.paths.len() >= PENDING_PATH_LIMIT && !changes.paths.contains_key(&path) {
                changes.rescan = true;
                changes.paths.clear();
            } else {
                let entry = changes.paths.entry(path).or_insert(kind);
                if kind == ChangeKind::Structure {
                    *entry = ChangeKind::Structure;
                }
            }
        }
        self.wake.notify_one();
    }

    /// Record that changes were lost: a full pass is due.
    fn note_rescan(&self) {
        {
            let mut pending = self.lock();
            pending.changes.rescan = true;
            pending.rewalk = true;
        }
        self.wake.notify_one();
    }

    /// Record that the watcher can no longer report every change.
    fn note_failure(&self, reason: String) {
        self.lock().failed.get_or_insert(reason);
        self.wake.notify_one();
    }

    fn ready(&self) -> bool {
        let pending = self.lock();
        !pending.changes.is_empty() || pending.failed.is_some()
    }
}

/// Why a watch could not be added.
#[derive(Debug)]
enum WatchError {
    /// The path is gone (removed since it was looked at): its parent's watch
    /// reports whatever replaces it.
    NotFound,
    /// Anything else, the watch limit among them: discovery falls back to its
    /// timer.
    Failed(String),
}

#[cfg(target_os = "linux")]
mod backend {
    //! inotify, read by the discovery task (see the module documentation).

    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use futures::{FutureExt as _, StreamExt as _};
    use inotify::{EventMask, EventStream, Inotify, WatchDescriptor, WatchMask, Watches};

    use super::{ChangeKind, Shared, WatchError, WatchMode};

    /// Room for a few hundred events per read.
    const EVENT_BUFFER_BYTES: usize = 64 * 1024;

    /// The changes `mode` acts on, and never a read. An entries watch has
    /// no data changes (`IN_MODIFY`, `IN_ATTRIB`): a file's writes directly
    /// in the directory above a root (Claude Code's `history.jsonl`) or in a
    /// narrowed root are no session's. `IN_DONT_FOLLOW`: a symlink is not
    /// watched through; `IN_ONLYDIR`: only directories are watched (a race
    /// that swaps a file in fails the watch, not the scan);
    /// `IN_EXCL_UNLINK`: a removed file's later writes are not reported.
    pub(super) fn mask(mode: WatchMode) -> WatchMask {
        let structure = WatchMask::CREATE
            | WatchMask::DELETE
            | WatchMask::MOVED_FROM
            | WatchMask::MOVED_TO
            | WatchMask::DELETE_SELF
            | WatchMask::MOVE_SELF
            | WatchMask::DONT_FOLLOW
            | WatchMask::ONLYDIR
            | WatchMask::EXCL_UNLINK;
        match mode {
            WatchMode::Entries => structure,
            WatchMode::Contents | WatchMode::Recursive => {
                structure | WatchMask::MODIFY | WatchMask::ATTRIB
            }
        }
    }

    /// One inotify instance and the directories it watches.
    pub(super) struct Backend {
        shared: Arc<Shared>,
        stream: EventStream<Vec<u8>>,
        watches: Watches,
        /// Each watch: its directory, and whether directories created in it
        /// are watched too.
        by_wd: HashMap<WatchDescriptor, (PathBuf, bool)>,
        by_path: HashMap<PathBuf, WatchDescriptor>,
    }

    impl Backend {
        pub(super) fn new(shared: &Arc<Shared>) -> io::Result<Self> {
            let stream = Inotify::init()?.into_event_stream(vec![0_u8; EVENT_BUFFER_BYTES])?;
            let watches = stream.watches();
            Ok(Self {
                shared: Arc::clone(shared),
                stream,
                watches,
                by_wd: HashMap::new(),
                by_path: HashMap::new(),
            })
        }

        /// Watch `path` as `mode` asks, a recursive watch every directory
        /// below it too.
        pub(super) fn watch(&mut self, path: &Path, mode: WatchMode) -> Result<(), WatchError> {
            let recursive = mode == WatchMode::Recursive;
            self.add(path, mode, recursive)?;
            if recursive {
                self.add_below(path)?;
            }
            Ok(())
        }

        /// inotify adds every watch at once.
        #[allow(clippy::unnecessary_wraps)]
        pub(super) fn commit(&mut self) -> Result<(), String> {
            Ok(())
        }

        /// Whether `path` itself still has its watch (the kernel drops one
        /// whose directory is removed).
        pub(super) fn is_watching(&self, path: &Path) -> bool {
            self.by_path.contains_key(path)
        }

        /// Stop watching `path`, a recursive watch every directory below it
        /// too.
        pub(super) fn unwatch(&mut self, path: &Path, mode: WatchMode) {
            let recursive = mode == WatchMode::Recursive;
            let doomed = self
                .by_path
                .keys()
                .filter(|watched| {
                    if recursive {
                        watched.starts_with(path)
                    } else {
                        watched.as_path() == path
                    }
                })
                .cloned()
                .collect::<Vec<_>>();
            for watched in doomed {
                if let Some(wd) = self.by_path.remove(&watched) {
                    self.by_wd.remove(&wd);
                    // Already gone when its directory was removed.
                    let _ = self.watches.remove(wd);
                }
            }
        }

        fn add(&mut self, path: &Path, mode: WatchMode, recursive: bool) -> Result<(), WatchError> {
            match self.watches.add(path, mask(mode)) {
                Ok(wd) => {
                    if let Some(previous) = self.by_path.insert(path.to_path_buf(), wd.clone()) {
                        if previous != wd {
                            self.by_wd.remove(&previous);
                        }
                    }
                    self.by_wd.insert(wd, (path.to_path_buf(), recursive));
                    Ok(())
                }
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        || error.raw_os_error() == Some(libc::ENOTDIR) =>
                {
                    Err(WatchError::NotFound)
                }
                Err(error) if error.raw_os_error() == Some(libc::ENOSPC) => {
                    Err(WatchError::Failed(format!(
                        "cannot watch {}: the inotify watch limit is exhausted \
                         (fs.inotify.max_user_watches)",
                        path.display()
                    )))
                }
                Err(error) => Err(WatchError::Failed(format!(
                    "cannot watch {}: {error}",
                    path.display()
                ))),
            }
        }

        /// Watch every directory below `root`, never through a symlink.
        fn add_below(&mut self, root: &Path) -> Result<(), WatchError> {
            let mut directories = vec![root.to_path_buf()];
            while let Some(directory) = directories.pop() {
                let entries = match std::fs::read_dir(&directory) {
                    Ok(entries) => entries,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        return Err(WatchError::Failed(format!(
                            "cannot list {}: {error}",
                            directory.display()
                        )));
                    }
                };
                for entry in entries.map_while(Result::ok) {
                    // The entry's own type: a symlink to a directory is not one.
                    if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                        continue;
                    }
                    let path = entry.path();
                    match self.add(&path, WatchMode::Recursive, true) {
                        Ok(()) => directories.push(path),
                        Err(WatchError::NotFound) => {}
                        Err(error) => return Err(error),
                    }
                }
            }
            Ok(())
        }

        /// Handle the events already queued, without waiting.
        pub(super) fn drain(&mut self) {
            while let Some(event) = self.stream.next().now_or_never() {
                if !self.handle(event) {
                    return;
                }
            }
        }

        /// Wait for the next event and handle it with any queued behind it.
        pub(super) async fn next(&mut self) {
            let event = self.stream.next().await;
            if self.handle(event) {
                self.drain();
            }
        }

        /// Handle one read from the stream; whether the stream is still open.
        fn handle(&mut self, event: Option<io::Result<inotify::Event<OsString>>>) -> bool {
            let shared = Arc::clone(&self.shared);
            let event = match event {
                Some(Ok(event)) => event,
                Some(Err(error)) => {
                    shared.note_failure(format!("reading inotify events failed: {error}"));
                    return false;
                }
                None => {
                    shared.note_failure("the inotify instance closed".to_owned());
                    return false;
                }
            };
            shared.received(1);
            self.handle_event(Some(&event.wd), event.mask, event.name.as_deref());
            true
        }

        /// Handle one event: `wd` is the watch it came from (an overflow
        /// comes from none), `name` the entry it names in that directory.
        pub(super) fn handle_event(
            &mut self,
            wd: Option<&WatchDescriptor>,
            mask: EventMask,
            name: Option<&std::ffi::OsStr>,
        ) {
            let shared = Arc::clone(&self.shared);
            if mask.contains(EventMask::Q_OVERFLOW) {
                shared.note_rescan();
                return;
            }
            let Some(wd) = wd else {
                return;
            };
            let Some((directory, recursive)) = self.by_wd.get(wd).cloned() else {
                // A watch removed since the event was queued.
                return;
            };
            if mask.contains(EventMask::IGNORED) {
                // The directory is gone (or unwatched): its watch with it.
                if self.by_path.get(&directory) == Some(wd) {
                    self.by_path.remove(&directory);
                }
                self.by_wd.remove(wd);
                shared.note(directory, ChangeKind::Structure);
                return;
            }
            let path = match name {
                Some(name) => directory.join(name),
                None => directory,
            };
            if recursive && mask.contains(EventMask::ISDIR) {
                // A directory moved away keeps its watches, under a path
                // that no longer names it: they are dropped, and re-added
                // under the new path if it is moved within the watch.
                if mask.contains(EventMask::MOVED_FROM) {
                    self.unwatch(&path, WatchMode::Recursive);
                }
                if mask.intersects(EventMask::CREATE | EventMask::MOVED_TO) {
                    if let Err(WatchError::Failed(reason)) = self.watch(&path, WatchMode::Recursive)
                    {
                        shared.note_failure(reason);
                    }
                }
            }
            let kind = if mask.contains(EventMask::MODIFY) {
                ChangeKind::Data
            } else {
                ChangeKind::Structure
            };
            shared.note(path, kind);
        }
    }
}

#[cfg(target_os = "macos")]
mod backend {
    //! kqueue for the entries watches, and one FSEvents stream for the
    //! others (see the module documentation).

    use std::collections::{BTreeMap, HashMap};
    use std::ffi::{CStr, CString, OsString};
    use std::io;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::DirEntryExt as _;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use fsevent_sys as fs;
    use fsevent_sys::core_foundation as cf;
    use tokio::io::unix::AsyncFd;

    use super::{ChangeKind, FSEVENTS_LATENCY, Shared, WatchError, WatchMode};

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRunLoopIsWaiting(run_loop: cf::CFRunLoopRef) -> cf::Boolean;
    }

    /// The kqueue changes of a watched directory: an entry added, removed or
    /// renamed (`NOTE_WRITE`), and the directory itself removed, renamed or
    /// its file system unmounted.
    const VNODE_EVENTS: u32 =
        libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE;

    /// The directory itself is gone from where it was watched.
    const VNODE_GONE: u32 = libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE;

    /// One kqueue-watched directory and its entries as last listed.
    struct EntriesWatch {
        path: PathBuf,
        /// Opened `O_EVTONLY`: it keeps no volume from being unmounted, and
        /// closing it removes its kqueue registration.
        _fd: OwnedFd,
        /// Each entry's name and inode number.
        entries: HashMap<OsString, u64>,
    }

    /// A path of the FSEvents stream: as discovery names it, and as FSEvents
    /// reports it (symlinks resolved: `/var` is `/private/var`).
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct StreamPath {
        given: PathBuf,
        reported: PathBuf,
        recursive: bool,
    }

    /// What the stream's callback reads.
    struct StreamContext {
        shared: Arc<Shared>,
        paths: Vec<StreamPath>,
        /// The newest event id delivered, from which a replacement stream
        /// resumes so nothing between the two is lost.
        last_event: Arc<AtomicU64>,
        /// When the stream was created (by the clock file birth times are
        /// kept by).
        started: std::time::SystemTime,
        /// The inode each reported path had when last reported: FSEvents
        /// reports a file's creation again with its later writes (its item
        /// flags hold what happened to the inode, not to this delivery), so
        /// a path whose inode is the one already known is a data change.
        inodes: std::sync::Mutex<HashMap<PathBuf, (u64, u64)>>,
    }

    /// A pointer handed to the stream's thread. Core Foundation objects may
    /// be used from any thread
    /// (<https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/Multithreading/ThreadSafetySummary/ThreadSafetySummary.html>).
    struct SendPtr(*mut libc::c_void);
    // SAFETY: see the type's documentation.
    unsafe impl Send for SendPtr {}

    /// A running FSEvents stream: its run loop's thread.
    struct Stream {
        run_loop: SendPtr,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: the run loop is the thread's, alive until it returns
            // from `CFRunLoopRun`, which only this stop makes it do. A stop
            // sent before the loop runs is lost, so it waits for the loop to
            // wait first, as `notify` does.
            unsafe {
                while CFRunLoopIsWaiting(self.run_loop.0) == 0 {
                    std::thread::yield_now();
                }
                cf::CFRunLoopStop(self.run_loop.0);
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    pub(super) struct Backend {
        shared: Arc<Shared>,
        kqueue: AsyncFd<OwnedFd>,
        entries: HashMap<RawFd, EntriesWatch>,
        entries_by_path: HashMap<PathBuf, RawFd>,
        /// The FSEvents stream's paths, and whether each is recursive.
        streamed: BTreeMap<PathBuf, bool>,
        stream: Option<Stream>,
        /// The paths `stream` runs with.
        stream_paths: Vec<StreamPath>,
        last_event: Arc<AtomicU64>,
    }

    impl Backend {
        pub(super) fn new(shared: &Arc<Shared>) -> io::Result<Self> {
            // SAFETY: `kqueue` takes no argument; a descriptor it returns is
            // owned here.
            let raw = unsafe { libc::kqueue() };
            if raw < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `raw` is a new descriptor nothing else owns.
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            // SAFETY: `fcntl` on the descriptor just made.
            unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
            Ok(Self {
                shared: Arc::clone(shared),
                kqueue: AsyncFd::with_interest(fd, tokio::io::Interest::READABLE)?,
                entries: HashMap::new(),
                entries_by_path: HashMap::new(),
                streamed: BTreeMap::new(),
                stream: None,
                stream_paths: Vec::new(),
                last_event: Arc::new(AtomicU64::new(0)),
            })
        }

        pub(super) fn watch(&mut self, path: &Path, mode: WatchMode) -> Result<(), WatchError> {
            match mode {
                WatchMode::Entries => self.watch_entries(path),
                WatchMode::Contents | WatchMode::Recursive => {
                    if !super::is_real_dir(path) {
                        return Err(WatchError::NotFound);
                    }
                    self.streamed.insert(path.to_path_buf(), mode == WatchMode::Recursive);
                    Ok(())
                }
            }
        }

        fn watch_entries(&mut self, path: &Path) -> Result<(), WatchError> {
            if self.entries_by_path.contains_key(path) {
                return Ok(());
            }
            let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
                return Err(WatchError::Failed(format!(
                    "cannot watch {}: the path holds a NUL byte",
                    path.display()
                )));
            };
            // SAFETY: `open` reads the NUL-terminated path; a descriptor it
            // returns is owned below.
            let raw = unsafe {
                libc::open(
                    c_path.as_ptr(),
                    libc::O_EVTONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if raw < 0 {
                let error = io::Error::last_os_error();
                return match error.raw_os_error() {
                    Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP) => Err(WatchError::NotFound),
                    _ => Err(WatchError::Failed(format!(
                        "cannot watch {}: {error}",
                        path.display()
                    ))),
                };
            }
            // SAFETY: `raw` is a new descriptor nothing else owns.
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            let change = libc::kevent {
                ident: raw as libc::uintptr_t,
                filter: libc::EVFILT_VNODE,
                flags: libc::EV_ADD | libc::EV_CLEAR,
                fflags: VNODE_EVENTS,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            // SAFETY: one change, no event list.
            let added = unsafe {
                libc::kevent(
                    self.kqueue.get_ref().as_raw_fd(),
                    &change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                )
            };
            if added < 0 {
                return Err(WatchError::Failed(format!(
                    "cannot watch {}: {}",
                    path.display(),
                    io::Error::last_os_error()
                )));
            }
            // Listed after the registration: an entry added in between is in
            // the listing, and one added after it is reported.
            let entries = list(path);
            self.entries.insert(
                raw,
                EntriesWatch {
                    path: path.to_path_buf(),
                    _fd: fd,
                    entries,
                },
            );
            self.entries_by_path.insert(path.to_path_buf(), raw);
            Ok(())
        }

        /// Whether `path` still has its watch: a kqueue watch is dropped
        /// when its directory is removed or renamed; FSEvents reports by
        /// path, so a stream keeps reporting a recreated directory.
        pub(super) fn is_watching(&self, path: &Path) -> bool {
            self.entries_by_path.contains_key(path) || self.streamed.contains_key(path)
        }

        pub(super) fn unwatch(&mut self, path: &Path, mode: WatchMode) {
            match mode {
                WatchMode::Entries => {
                    if let Some(fd) = self.entries_by_path.remove(path) {
                        self.entries.remove(&fd);
                    }
                }
                WatchMode::Contents | WatchMode::Recursive => {
                    self.streamed.remove(path);
                }
            }
        }

        /// Run the FSEvents stream over the paths watched now, replacing the
        /// one running when they changed. The replacement resumes from the
        /// last event the old one delivered, so no change between the two is
        /// lost (one delivered twice is harmless: changes are kept by path).
        pub(super) fn commit(&mut self) -> Result<(), String> {
            let mut paths = Vec::new();
            for (given, recursive) in &self.streamed {
                // FSEvents reports paths with symlinks resolved.
                let reported = std::fs::canonicalize(given).unwrap_or_else(|_| given.clone());
                paths.push(StreamPath {
                    given: given.clone(),
                    reported,
                    recursive: *recursive,
                });
            }
            if paths == self.stream_paths && (self.stream.is_some() || paths.is_empty()) {
                return Ok(());
            }
            // Stopped first: the old stream's context is released with it.
            self.stream = None;
            self.stream_paths.clear();
            if paths.is_empty() {
                return Ok(());
            }
            // A stream registers with `fseventsd` after it starts, so one
            // started "since now" misses the changes in between: it starts
            // instead from the id of the newest event before it was created
            // (a first stream) or delivered by the stream it replaces, and
            // the events after that one are replayed.
            // SAFETY: a plain query.
            let now = unsafe { fs::FSEventsGetCurrentEventId() };
            let since = match self.last_event.load(Ordering::Relaxed) {
                0 => now,
                id => id,
            };
            let stream = start_stream(
                StreamContext {
                    shared: Arc::clone(&self.shared),
                    paths: paths.clone(),
                    last_event: Arc::clone(&self.last_event),
                    started: std::time::SystemTime::now(),
                    inodes: std::sync::Mutex::new(HashMap::new()),
                },
                since,
            )?;
            self.last_event.fetch_max(since, Ordering::Relaxed);
            self.stream = Some(stream);
            self.stream_paths = paths;
            Ok(())
        }

        /// Handle the kqueue events already queued, without waiting.
        pub(super) fn drain(&mut self) {
            const BATCH: usize = 32;
            loop {
                // SAFETY: an all-zero `kevent` is a valid value to overwrite.
                let mut events: [libc::kevent; BATCH] = unsafe { std::mem::zeroed() };
                let zero = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                };
                // SAFETY: room for `BATCH` events, no changes, no wait.
                let count = unsafe {
                    libc::kevent(
                        self.kqueue.get_ref().as_raw_fd(),
                        std::ptr::null(),
                        0,
                        events.as_mut_ptr(),
                        BATCH as libc::c_int,
                        &zero,
                    )
                };
                if count < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    self.shared.note_failure(format!("reading kqueue events failed: {error}"));
                    return;
                }
                let count = usize::try_from(count).unwrap_or(0);
                self.shared.received(count as u64);
                for event in &events[..count] {
                    self.handle(event.ident as RawFd, event.fflags);
                }
                if count < BATCH {
                    return;
                }
            }
        }

        fn handle(&mut self, fd: RawFd, fflags: u32) {
            let Some(watch) = self.entries.get_mut(&fd) else {
                // A watch removed since the event was queued.
                return;
            };
            if fflags & VNODE_GONE != 0 {
                let path = watch.path.clone();
                self.entries.remove(&fd);
                self.entries_by_path.remove(&path);
                self.shared.note(path, ChangeKind::Structure);
                return;
            }
            // An entry was added, removed or renamed: which, the listing
            // says (kqueue names no entry).
            let now = list(&watch.path);
            let changed = now
                .iter()
                .filter(|(name, ino)| watch.entries.get(*name) != Some(ino))
                .chain(watch.entries.iter().filter(|(name, _)| !now.contains_key(*name)))
                .map(|(name, _)| watch.path.join(name))
                .collect::<Vec<_>>();
            watch.entries = now;
            for path in changed {
                self.shared.note(path, ChangeKind::Structure);
            }
        }

        /// Wait until kqueue has events, and handle them.
        pub(super) async fn next(&mut self) {
            match self.kqueue.readable().await {
                Ok(mut guard) => guard.clear_ready(),
                Err(error) => {
                    self.shared.note_failure(format!("waiting for kqueue events failed: {error}"));
                    return;
                }
            }
            self.drain();
        }
    }

    /// Each entry of `path` and its inode number; none when it cannot be
    /// listed (removed since).
    fn list(path: &Path) -> HashMap<OsString, u64> {
        std::fs::read_dir(path)
            .map(|entries| {
                entries
                    .map_while(Result::ok)
                    .map(|entry| (entry.file_name(), entry.ino()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Create and start an FSEvents stream over `context.paths` on a thread
    /// of its own, from event `since` (replaying what came after it).
    fn start_stream(context: StreamContext, since: u64) -> Result<Stream, String> {
        // SAFETY: the array and the strings are created, handed to the
        // stream (which copies the array) and released here; the context is
        // owned by the stream, which releases it with `release_context`.
        unsafe {
            let paths =
                cf::CFArrayCreateMutable(cf::kCFAllocatorDefault, 0, &cf::kCFTypeArrayCallBacks);
            for path in &context.paths {
                let Ok(c_path) = CString::new(path.reported.as_os_str().as_bytes()) else {
                    cf::CFRelease(paths);
                    return Err(format!(
                        "cannot watch {}: the path holds a NUL byte",
                        path.given.display()
                    ));
                };
                let string = cf::CFStringCreateWithCString(
                    cf::kCFAllocatorDefault,
                    c_path.as_ptr(),
                    cf::kCFStringEncodingUTF8,
                );
                if string.is_null() {
                    cf::CFRelease(paths);
                    return Err(format!(
                        "cannot watch {}: the path is not UTF-8",
                        path.given.display()
                    ));
                }
                cf::CFArrayAppendValue(paths, string);
                cf::CFRelease(string);
            }
            let info = Box::into_raw(Box::new(context));
            let stream_context = fs::FSEventStreamContext {
                version: 0,
                info: info.cast(),
                retain: None,
                release: Some(release_context),
                copy_description: None,
            };
            let stream = fs::FSEventStreamCreate(
                cf::kCFAllocatorDefault,
                stream_callback,
                &stream_context,
                paths,
                since,
                FSEVENTS_LATENCY,
                fs::kFSEventStreamCreateFlagFileEvents,
            );
            cf::CFRelease(paths);
            if stream.is_null() {
                drop(Box::from_raw(info));
                return Err("cannot create an FSEvents stream".to_owned());
            }
            let stream = SendPtr(stream);
            let (sender, receiver) = std::sync::mpsc::channel();
            let thread = std::thread::Builder::new()
                .name("ah-discovery-fsevents".to_owned())
                .spawn(move || {
                    let stream = stream;
                    let run_loop = cf::CFRunLoopGetCurrent();
                    fs::FSEventStreamScheduleWithRunLoop(
                        stream.0,
                        run_loop,
                        cf::kCFRunLoopDefaultMode,
                    );
                    let started = fs::FSEventStreamStart(stream.0) != 0;
                    let _ = sender.send((SendPtr(run_loop), started));
                    if started {
                        cf::CFRunLoopRun();
                        fs::FSEventStreamStop(stream.0);
                    }
                    fs::FSEventStreamInvalidate(stream.0);
                    fs::FSEventStreamRelease(stream.0);
                })
                .map_err(|error| format!("cannot start the FSEvents thread: {error}"))?;
            match receiver.recv() {
                Ok((run_loop, true)) => Ok(Stream {
                    run_loop,
                    thread: Some(thread),
                }),
                _ => {
                    let _ = thread.join();
                    Err("cannot start an FSEvents stream".to_owned())
                }
            }
        }
    }

    extern "C" fn release_context(info: *const libc::c_void) {
        // SAFETY: `info` is the box `start_stream` leaked for this stream,
        // released once, by the stream.
        drop(unsafe { Box::from_raw(info.cast_mut().cast::<StreamContext>()) });
    }

    extern "C" fn stream_callback(
        _stream: fs::FSEventStreamRef,
        info: *mut libc::c_void,
        count: libc::size_t,
        paths: *mut libc::c_void,
        flags: *const fs::FSEventStreamEventFlags,
        ids: *const fs::FSEventStreamEventId,
    ) {
        // SAFETY: FSEvents passes the context it was given and `count`
        // C-string paths, flags and ids (no `UseCFTypes`).
        unsafe {
            let context = &*info.cast::<StreamContext>();
            let paths = paths.cast::<*const libc::c_char>();
            for index in 0..count {
                let flags = *flags.add(index);
                if flags & fs::kFSEventStreamEventFlagHistoryDone == 0 {
                    context.shared.received(1);
                }
                context.last_event.fetch_max(*ids.add(index), Ordering::Relaxed);
                let path = Path::new(std::ffi::OsStr::from_bytes(
                    CStr::from_ptr(*paths.add(index)).to_bytes(),
                ));
                record(context, path, flags);
            }
        }
    }

    /// Record what FSEvents reports of `path`.
    fn record(context: &StreamContext, path: &Path, flags: u32) {
        if flags & fs::kFSEventStreamEventFlagHistoryDone != 0 {
            return;
        }
        if flags
            & (fs::kFSEventStreamEventFlagMustScanSubDirs
                | fs::kFSEventStreamEventFlagUserDropped
                | fs::kFSEventStreamEventFlagKernelDropped
                | fs::kFSEventStreamEventFlagEventIdsWrapped
                | fs::kFSEventStreamEventFlagMount
                | fs::kFSEventStreamEventFlagUnmount)
            != 0
        {
            context.shared.note_rescan();
            return;
        }
        let Some(given) = context.paths.iter().find_map(|watched| {
            let rest = path.strip_prefix(&watched.reported).ok()?;
            // A contents watch: the directory and its own entries only.
            // `join` of an empty path would add a trailing separator.
            (watched.recursive || rest.components().count() <= 1).then(|| {
                if rest.as_os_str().is_empty() {
                    watched.given.clone()
                } else {
                    watched.given.join(rest)
                }
            })
        }) else {
            return;
        };
        let kind = match change_kind(flags) {
            ChangeKind::Structure if flags & fs::kFSEventStreamEventFlagItemIsFile != 0 => {
                settle_kind(context, &given, flags)
            }
            kind => kind,
        };
        context.shared.note(given, kind);
    }

    /// Whether a file FSEvents reports as created or renamed is a new object
    /// at `path`: one whose inode differs from the last one reported there,
    /// or, for a path not reported before, one born since the stream was
    /// created (a file older than the stream was there when the watch was
    /// added, and the pass after it read it). Removed, renamed (a rename
    /// keeps the birth time), or gone now: a structural change.
    fn settle_kind(context: &StreamContext, path: &Path, flags: u32) -> ChangeKind {
        use std::os::unix::fs::MetadataExt as _;
        if flags
            & (fs::kFSEventStreamEventFlagItemRemoved
                | fs::kFSEventStreamEventFlagItemRenamed
                | fs::kFSEventStreamEventFlagItemChangeOwner)
            != 0
        {
            return ChangeKind::Structure;
        }
        let Ok(metadata) = std::fs::symlink_metadata(path) else {
            return ChangeKind::Structure;
        };
        let inode = (metadata.dev(), metadata.ino());
        let mut inodes = match context.inodes.lock() {
            Ok(inodes) => inodes,
            Err(poisoned) => poisoned.into_inner(),
        };
        if inodes.len() >= super::PENDING_PATH_LIMIT {
            inodes.clear();
        }
        let born_before_stream = metadata.created().is_ok_and(|born| born < context.started);
        match inodes.insert(path.to_path_buf(), inode) {
            Some(known) if known == inode => ChangeKind::Data,
            None if born_before_stream => ChangeKind::Data,
            _ => ChangeKind::Structure,
        }
    }

    /// What FSEvents' item flags say a change did: data only for a write
    /// or a change of the inode's times or extended attributes, a structural
    /// change otherwise (flags of a coalesced burst are combined).
    pub(super) fn change_kind(flags: u32) -> ChangeKind {
        let structural = fs::kFSEventStreamEventFlagItemCreated
            | fs::kFSEventStreamEventFlagItemRemoved
            | fs::kFSEventStreamEventFlagItemRenamed
            | fs::kFSEventStreamEventFlagItemChangeOwner
            | fs::kFSEventStreamEventFlagItemCloned;
        let data = fs::kFSEventStreamEventFlagItemModified
            | fs::kFSEventStreamEventFlagItemInodeMetaMod
            | fs::kFSEventStreamEventFlagItemXattrMod
            | fs::kFSEventStreamEventFlagItemFinderInfoMod;
        if flags & structural == 0 && flags & data != 0 {
            ChangeKind::Data
        } else {
            ChangeKind::Structure
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod backend {
    //! `ReadDirectoryChangesW` (Windows) through the `notify` crate, whose
    //! callback thread records the changes.

    use std::path::Path;
    use std::sync::Arc;

    use notify::event::{AccessKind, AccessMode, EventKind, ModifyKind};
    use notify::{RecursiveMode, Watcher as _};

    use super::{ChangeKind, Shared, WatchError, WatchMode};

    pub(super) struct Backend {
        watcher: notify::RecommendedWatcher,
    }

    impl Backend {
        pub(super) fn new(shared: &Arc<Shared>) -> notify::Result<Self> {
            let shared = Arc::clone(shared);
            // Never through a symlink: discovery does not follow one out of
            // a root, and a linked directory loop would multiply the watches.
            let watcher = notify::RecommendedWatcher::new(
                move |event| record(&shared, event),
                notify::Config::default().with_follow_symlinks(false),
            )?;
            Ok(Self { watcher })
        }

        pub(super) fn watch(&mut self, path: &Path, mode: WatchMode) -> Result<(), WatchError> {
            // A non-recursive `ReadDirectoryChangesW` watch covers the
            // directory's own entries only.
            let recursive = if mode == WatchMode::Recursive {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            };
            match self.watcher.watch(path, recursive) {
                Ok(()) => Ok(()),
                Err(error)
                    if matches!(error.kind, notify::ErrorKind::PathNotFound)
                        || matches!(&error.kind, notify::ErrorKind::Io(io)
                            if io.kind() == std::io::ErrorKind::NotFound) =>
                {
                    Err(WatchError::NotFound)
                }
                Err(error) => Err(WatchError::Failed(format!(
                    "cannot watch {}: {error}",
                    path.display()
                ))),
            }
        }

        /// `notify` adds every watch at once.
        #[allow(clippy::unnecessary_wraps)]
        pub(super) fn commit(&mut self) -> Result<(), String> {
            Ok(())
        }

        /// `notify` keeps the watch of a removed path and reports its
        /// recreation itself.
        pub(super) fn is_watching(&self, _path: &Path) -> bool {
            true
        }

        pub(super) fn unwatch(&mut self, path: &Path, _mode: WatchMode) {
            // The path may already be gone, which removed its watch.
            let _ = self.watcher.unwatch(path);
        }
    }

    /// Record what the callback reports.
    pub(super) fn record(shared: &Shared, event: notify::Result<notify::Event>) {
        shared.received(1);
        let event = match event {
            Ok(event) => event,
            Err(error) => {
                shared.note_failure(error.to_string());
                return;
            }
        };
        if event.need_rescan() {
            shared.note_rescan();
        }
        let Some(kind) = change_kind(&event.kind) else {
            return;
        };
        for path in event.paths {
            shared.note(path, kind);
        }
    }

    /// What `kind` did, or `None` for a read, which changes nothing.
    pub(super) fn change_kind(kind: &EventKind) -> Option<ChangeKind> {
        match kind {
            EventKind::Access(AccessKind::Close(AccessMode::Write)) => Some(ChangeKind::Data),
            EventKind::Access(_) => None,
            EventKind::Modify(ModifyKind::Data(_)) => Some(ChangeKind::Data),
            // `ReadDirectoryChangesW` reports a write as
            // `FILE_ACTION_MODIFIED`, which `notify` maps to `Modify(Any)`;
            // a creation, removal or rename has actions of its own
            // (`FILE_ACTION_ADDED`, `_REMOVED`, `_RENAMED_*`).
            // <https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-file_notify_information>
            EventKind::Modify(ModifyKind::Any) => Some(ChangeKind::Data),
            _ => Some(ChangeKind::Structure),
        }
    }
}

/// The change source of one discovery loop. See the module documentation.
pub(crate) struct DiscoveryWake {
    shared: Arc<Shared>,
    /// `None` once discovery runs on its timer.
    backend: Option<backend::Backend>,
    /// What is watched now, and how.
    watched: HashMap<PathBuf, WatchMode>,
    roots: Vec<DiscoveryRoot>,
    /// Entries of a narrowed root found to hold a source of this launch
    /// although their name is not among the root's (a working directory
    /// Claude Code spelled otherwise): watched too, from then on.
    learned: HashMap<PathBuf, Vec<String>>,
    side_dirs: Vec<PathBuf>,
    /// Why discovery runs on its timer, once it does.
    fallback: Option<String>,
    /// The daemon's native-watch hub, while it watches for this discovery
    /// in place of its own watcher (`specs/AHR-Event-Fusion.md`
    /// § "Discovery wakeups through the daemon").
    daemon: Option<DaemonLink>,
    /// Counts the times the watch began to cover something it did not
    /// ([`Self::coverage_epoch`]).
    coverage_epoch: u64,
    /// The interest last set on [`Shared`].
    interest: InterestSet,
}

/// A subscription to the daemon's native-watch hub: its connection's reader
/// notes each nudge as this discovery's own watcher would, and its writer
/// sends updates of the subscription.
struct DaemonLink {
    /// Set by the reader when the connection ends (closed, refused, or a
    /// frame it cannot read): the discovery watches for itself again.
    lost: Arc<std::sync::atomic::AtomicBool>,
    updates: tokio::sync::mpsc::UnboundedSender<TaskManagerMessage>,
    /// The learned names last sent, so an update is sent only for new ones.
    sent_learned: usize,
    /// The session the subscription names.
    session_id: String,
    reader: tokio::task::JoinHandle<()>,
    writer: tokio::task::JoinHandle<()>,
}

impl Drop for DaemonLink {
    fn drop(&mut self) {
        // Closing the connection ends the subscription.
        self.reader.abort();
        self.writer.abort();
    }
}

impl std::fmt::Debug for DiscoveryWake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscoveryWake")
            .field("watched", &self.watched)
            .field("fallback", &self.fallback)
            .finish_non_exhaustive()
    }
}

impl DiscoveryWake {
    /// The change source for `roots` and the directories beside them that
    /// discovery reads (`side_dirs`: Claude Code's `<config dir>/sessions`).
    /// No watch is added until [`Self::ensure_watches`]. `force_polling`
    /// names a reason to use the timer from the start (a test of the
    /// fallback). `events` counts every event the watches receive. On Linux
    /// and macOS this must run inside a Tokio runtime.
    pub(crate) fn new(
        roots: &[DiscoveryRoot],
        side_dirs: &[PathBuf],
        force_polling: Option<String>,
        events: Arc<AtomicU64>,
    ) -> Self {
        let mut wake = Self {
            shared: Arc::new(Shared::counting(InterestSet::default(), events)),
            backend: None,
            watched: HashMap::new(),
            roots: roots.to_vec(),
            learned: HashMap::new(),
            side_dirs: side_dirs.to_vec(),
            fallback: None,
            daemon: None,
            coverage_epoch: 0,
            interest: InterestSet::default(),
        };
        let interest = wake.interest(&[]);
        wake.set_interest(interest);
        match force_polling {
            Some(reason) => wake.fallback = Some(reason),
            None => match backend::Backend::new(&wake.shared) {
                Ok(backend) => wake.backend = Some(backend),
                Err(error) => {
                    wake.fallback = Some(format!("cannot create a file-system watcher: {error}"));
                }
            },
        }
        wake.warn_fallback();
        wake
    }

    /// Changes whenever the watch begins to cover something it did not: a
    /// watch added (or walked again after lost events), a wider interest,
    /// the daemon taking over or giving back the watch. A change made there
    /// before was not reported, so discovery's index of the files under its
    /// roots is rebuilt by a full walk (`specs/AHR-Event-Fusion.md` §
    /// "Discovery wakeups", "the index of native files"). It does not change
    /// while the watch stays as it is.
    pub(crate) fn coverage_epoch(&self) -> u64 {
        self.coverage_epoch
    }

    /// Set the interest the watch reports changes for; a different one
    /// moves the coverage epoch.
    fn set_interest(&mut self, interest: InterestSet) {
        if interest != self.interest {
            self.coverage_epoch += 1;
            self.interest = interest.clone();
        }
        self.shared.set_interest(interest);
    }

    /// Whether discovery must run on its timer.
    pub(crate) fn polling(&self) -> bool {
        self.fallback.is_some()
    }

    /// Whether `path` is watched now (by the daemon, a path this discovery
    /// asked it for).
    pub(crate) fn watches(&self, path: &Path) -> bool {
        self.watched.contains_key(path)
            || (self.daemon_watching()
                && (self.side_dirs.iter().any(|dir| dir == path)
                    || self.roots.iter().any(|root| root.path == path)))
    }

    /// Whether the daemon's hub watches for this discovery now.
    pub(crate) fn daemon_watching(&self) -> bool {
        self.daemon.as_ref().is_some_and(|link| !link.lost.load(Ordering::Relaxed))
    }

    /// The subscription this discovery's watch amounts to.
    fn subscription(&self, session_id: &str) -> NativeWatchSubscription {
        let roots = self
            .roots
            .iter()
            .map(|root| DiscoveryRoot {
                path: root.path.clone(),
                only: root.only.as_ref().map(|names| {
                    names
                        .iter()
                        .chain(self.learned.get(&root.path).into_iter().flatten())
                        .cloned()
                        .collect()
                }),
            })
            .collect();
        NativeWatchSubscription {
            session_id: session_id.to_owned(),
            roots,
            side_dirs: self.side_dirs.clone(),
        }
    }

    fn learned_count(&self) -> usize {
        self.learned.values().map(Vec::len).sum()
    }

    /// Ask the daemon's native-watch hub, at the task-manager socket
    /// `socket`, to watch for this discovery. On success its own watcher is
    /// released: the hub's watches are in place when it accepts, so a pass
    /// run after this sees what came before and the hub reports what comes
    /// after. `Err` (no daemon, one that predates the protocol or cannot
    /// watch, a slow answer) leaves this discovery watching for itself.
    pub(crate) async fn subscribe_to_daemon(
        &mut self,
        socket: &Path,
        session_id: &str,
    ) -> Result<(), String> {
        const ANSWER_WITHIN: std::time::Duration = std::time::Duration::from_secs(3);
        if self.daemon_watching() || self.polling() {
            return Ok(());
        }
        let mut stream = tokio::time::timeout(ANSWER_WITHIN, ah_ipc::connect(socket))
            .await
            .map_err(|_| "connecting to the daemon timed out".to_owned())?
            .map_err(|error| format!("cannot connect to the daemon: {error}"))?;
        TaskManagerMessage::RegisterNativeWatchSubscriber(self.subscription(session_id).to_wire())
            .write_to(&mut stream)
            .await
            .map_err(|error| format!("cannot subscribe: {error}"))?;
        let answer =
            tokio::time::timeout(ANSWER_WITHIN, TaskManagerMessage::read_from(&mut stream))
                .await
                .map_err(|_| "the daemon did not answer the subscription".to_owned())?
                .map_err(|error| format!("the daemon dropped the subscription: {error}"))?;
        match answer {
            TaskManagerMessage::NativeWatchVerdict(verdict) if verdict.accepted == 1 => {}
            TaskManagerMessage::NativeWatchVerdict(verdict) => {
                return Err(format!(
                    "the daemon refused: {}",
                    String::from_utf8_lossy(&verdict.reason)
                ));
            }
            _ => return Err("the daemon answered with another frame".to_owned()),
        }
        let (mut reader, mut writer) = tokio::io::split(stream);
        let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let shared = Arc::clone(&self.shared);
        let reader_lost = Arc::clone(&lost);
        let reader = tokio::spawn(async move {
            loop {
                match TaskManagerMessage::read_from(&mut reader).await {
                    Ok(TaskManagerMessage::NativeFilesChanged(payload)) => {
                        match NativeFilesChanged::from_wire(&payload) {
                            Ok(nudge) => {
                                shared.received(1);
                                if nudge.rescan {
                                    shared.note_rescan();
                                }
                                for (path, kind) in nudge.paths {
                                    shared.note(path, kind);
                                }
                            }
                            Err(reason) => {
                                debug!(%reason, "recorder session watcher: unreadable nudge");
                                break;
                            }
                        }
                    }
                    Ok(TaskManagerMessage::NativeWatchVerdict(verdict))
                        if verdict.accepted == 1 => {}
                    // A refusal, a frame of another protocol, or the end.
                    _ => break,
                }
            }
            reader_lost.store(true, Ordering::Relaxed);
            // What changed while the connection went down is not known:
            // the next pass is a full one, under this discovery's own watch.
            shared.note_rescan();
        });
        let (updates, mut outbound) = tokio::sync::mpsc::unbounded_channel::<TaskManagerMessage>();
        let writer = tokio::spawn(async move {
            while let Some(frame) = outbound.recv().await {
                if frame.write_to(&mut writer).await.is_err() {
                    return;
                }
            }
        });
        debug!(socket = %socket.display(),
            "recorder session watcher: the daemon watches native session roots for this recording");
        // The hub watches now: this discovery's own watches are released.
        self.backend = None;
        self.watched.clear();
        self.coverage_epoch += 1;
        self.daemon = Some(DaemonLink {
            lost,
            updates,
            sent_learned: self.learned_count(),
            session_id: session_id.to_owned(),
            reader,
            writer,
        });
        Ok(())
    }

    /// The paths watched now, and how (for tests and logs).
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(crate) fn watched(&self) -> Vec<(PathBuf, WatchMode)> {
        let mut watched = self
            .watched
            .iter()
            .map(|(path, mode)| (path.clone(), *mode))
            .collect::<Vec<_>>();
        watched.sort();
        watched
    }

    /// Watch, from the next [`Self::ensure_watches`] on, the entry of a
    /// narrowed root that holds `source`, a file found to be this launch's.
    pub(crate) fn include_source(&mut self, source: &Path) {
        for root in &self.roots {
            let Some(names) = &root.only else {
                continue;
            };
            let Ok(rest) = source.strip_prefix(&root.path) else {
                continue;
            };
            let Some(std::path::Component::Normal(name)) = rest.components().next() else {
                continue;
            };
            let Some(name) = name.to_str() else {
                continue;
            };
            let learned = self.learned.entry(root.path.clone()).or_default();
            if !names.iter().chain(learned.iter()).any(|known| known == name) {
                debug!(source = %source.display(), entry = name,
                    "recorder session watcher: watching the directory of a source found elsewhere");
                learned.push(name.to_owned());
            }
        }
    }

    fn warn_fallback(&self) {
        if let Some(reason) = &self.fallback {
            warn!(
                %reason,
                "recorder session watcher: native session roots cannot be watched for changes; \
                 discovery rescans them on a timer for the rest of this recording"
            );
        }
    }

    fn fall_back(&mut self, reason: String) {
        if self.polling() {
            return;
        }
        // Dropping the backend releases every watch it holds.
        self.backend = None;
        self.watched.clear();
        self.coverage_epoch += 1;
        self.fallback = Some(reason);
        self.warn_fallback();
    }

    /// The names of a narrowed root's entries that hold this launch's
    /// sessions: the root's own and those learned.
    fn names_of<'a>(&'a self, root: &'a DiscoveryRoot) -> impl Iterator<Item = &'a String> {
        root.only
            .iter()
            .flatten()
            .chain(self.learned.get(&root.path).into_iter().flatten())
    }

    /// The project directories of a narrowed root that exist now, as the
    /// file system spells them: on a file system that ignores case (macOS,
    /// Windows) the name on disk may differ from the one asked for, and the
    /// watches report the one on disk.
    fn existing_dirs_of(&self, root: &DiscoveryRoot) -> Vec<PathBuf> {
        let names = self.names_of(root).collect::<Vec<_>>();
        if names.is_empty() {
            return Vec::new();
        }
        if cfg!(target_os = "linux") {
            return names
                .into_iter()
                .map(|name| root.path.join(name))
                .filter(|dir| is_real_dir(dir))
                .collect();
        }
        let Ok(entries) = std::fs::read_dir(&root.path) else {
            return Vec::new();
        };
        entries
            .map_while(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter(|entry| {
                entry.file_name().to_str().is_some_and(|name| {
                    names.iter().any(|wanted| wanted.eq_ignore_ascii_case(name))
                })
            })
            .map(|entry| entry.path())
            .collect()
    }

    /// The paths whose changes are of interest, with `found` (the project
    /// directories on disk).
    fn interest(&self, found: &[PathBuf]) -> InterestSet {
        interest_set(&self.roots, &self.learned, &self.side_dirs, found)
    }

    /// Watch `roots` and `side_dirs` from the next [`Self::ensure_watches`]
    /// on, in place of what was asked for before: the watches of paths
    /// asked for both times are kept (the daemon's native-watch hub, whose
    /// subscribers come and go).
    pub(crate) fn set_roots(&mut self, roots: &[DiscoveryRoot], side_dirs: &[PathBuf]) {
        self.roots = roots.to_vec();
        self.side_dirs = side_dirs.to_vec();
        self.learned.clear();
        let interest = self.interest(&[]);
        self.set_interest(interest);
    }

    /// What should be watched now, and the project directories found:
    ///
    /// * each existing whole root recursively;
    /// * each existing narrowed root for its entries, and each of its
    ///   project directories that exists recursively;
    /// * the directory a root is in, or for a root not created yet its
    ///   deepest existing ancestor, for its entries, so that the root's
    ///   creation or replacement is reported;
    /// * each existing side directory for its contents.
    ///
    /// A path asked for twice is watched in the wider mode.
    fn targets(&self) -> (HashMap<PathBuf, WatchMode>, Vec<PathBuf>) {
        let mut targets: HashMap<PathBuf, WatchMode> = HashMap::new();
        let mut want = |path: PathBuf, mode: WatchMode| {
            let entry = targets.entry(path).or_insert(mode);
            *entry = (*entry).max(mode);
        };
        let mut found = Vec::new();
        for root in &self.roots {
            if is_real_dir(&root.path) {
                if root.only.is_none() {
                    want(root.path.clone(), WatchMode::Recursive);
                } else {
                    want(root.path.clone(), WatchMode::Entries);
                    for dir in self.existing_dirs_of(root) {
                        want(dir.clone(), WatchMode::Recursive);
                        found.push(dir);
                    }
                }
            }
            if let Some(anchor) = root.path.ancestors().skip(1).find(|dir| is_real_dir(dir)) {
                want(anchor.to_path_buf(), WatchMode::Entries);
            }
        }
        for dir in &self.side_dirs {
            if is_real_dir(dir) {
                want(dir.clone(), WatchMode::Contents);
            }
        }
        // A directory a recursive watch already covers is not watched again:
        // a directory has one watch (one inotify watch descriptor per
        // inode), and removing the narrower one would remove the wider one's.
        let recursive = targets
            .iter()
            .filter(|(_, mode)| **mode == WatchMode::Recursive)
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        targets
            .retain(|path, _| !recursive.iter().any(|root| path.starts_with(root) && path != root));
        (targets, found)
    }

    /// Bring the watches up to date with what exists now. Called at the
    /// start of every pass, before the pass reads anything: a change after a
    /// watch is added is reported, and one before it is seen by the pass.
    /// A directory created while the watches were being added (`mkdir -p` of
    /// a root) changes what should be watched, so the targets are looked at
    /// again until they hold still (a few rounds at most).
    pub(crate) fn ensure_watches(&mut self) {
        for _ in 0..4 {
            if !self.ensure_watches_once() {
                break;
            }
        }
        if let Some(backend) = self.backend.as_mut() {
            if let Err(reason) = backend.commit() {
                self.fall_back(reason);
            }
        }
    }

    /// One round of [`Self::ensure_watches`]: whether it changed a watch.
    fn ensure_watches_once(&mut self) -> bool {
        if self.polling() {
            return false;
        }
        if self.daemon_watching() {
            // The hub watches; a learned project directory is sent to it,
            // and the interest stays this discovery's own.
            let learned = self.learned_count();
            if let Some((sent, session_id)) =
                self.daemon.as_ref().map(|link| (link.sent_learned, link.session_id.clone()))
            {
                if learned != sent {
                    let update = TaskManagerMessage::RegisterNativeWatchSubscriber(
                        self.subscription(&session_id).to_wire(),
                    );
                    if let Some(link) = self.daemon.as_mut() {
                        let _ = link.updates.send(update);
                        link.sent_learned = learned;
                    }
                    self.coverage_epoch += 1;
                }
            }
            let interest = self.interest(&[]);
            self.set_interest(interest);
            return false;
        }
        if self.daemon.is_some() {
            // The daemon's connection ended: watch for ourselves again, from
            // a full pass (the reader asked for it).
            warn!("recorder session watcher: lost the daemon's native watch; watching for itself");
            self.daemon = None;
            self.coverage_epoch += 1;
            match backend::Backend::new(&self.shared) {
                Ok(backend) => self.backend = Some(backend),
                Err(error) => {
                    self.fall_back(format!("cannot create a file-system watcher: {error}"));
                    return false;
                }
            }
        }
        let failed = self.shared.lock().failed.clone();
        if let Some(reason) = failed {
            self.fall_back(format!("the file-system watcher failed: {reason}"));
            return false;
        }
        {
            let Some(backend) = self.backend.as_mut() else {
                return false;
            };
            // A watch the kernel dropped (its directory was removed, perhaps
            // recreated since) is added again.
            self.watched.retain(|path, _| backend.is_watching(path));
            // After lost changes the recursive watches are walked again: a
            // directory whose creation was lost is watched only by a new
            // walk. Re-adding a watched directory keeps its watch.
            let rewalk = std::mem::take(&mut self.shared.lock().rewalk);
            if rewalk {
                self.coverage_epoch += 1;
                for (path, mode) in &self.watched {
                    if *mode != WatchMode::Recursive {
                        continue;
                    }
                    match backend.watch(path, *mode) {
                        Ok(()) | Err(WatchError::NotFound) => {}
                        Err(WatchError::Failed(reason)) => {
                            self.shared.note_failure(reason);
                            return false;
                        }
                    }
                }
            }
        }
        let (targets, found) = self.targets();
        // Interest first: a change in a directory about to be watched is
        // one discovery cares about as soon as it can be reported.
        let interest = self.interest(&found);
        self.set_interest(interest);
        if targets == self.watched {
            return false;
        }
        let Some(backend) = self.backend.as_mut() else {
            return false;
        };
        let stale = self
            .watched
            .iter()
            .filter(|(path, mode)| targets.get(*path) != Some(*mode))
            .map(|(path, mode)| (path.clone(), *mode))
            .collect::<Vec<_>>();
        for (path, mode) in stale {
            backend.unwatch(&path, mode);
            self.watched.remove(&path);
        }
        let mut fallback = None;
        for (path, mode) in targets {
            if self.watched.contains_key(&path) {
                continue;
            }
            match backend.watch(&path, mode) {
                Ok(()) => {
                    debug!(path = %path.display(), ?mode,
                        "recorder session watcher: watching native session path");
                    self.watched.insert(path, mode);
                    self.coverage_epoch += 1;
                }
                // Removed since `targets` looked: its parent's watch reports
                // whatever replaces it, and the next pass looks again.
                Err(WatchError::NotFound) => {}
                Err(WatchError::Failed(reason)) => {
                    fallback = Some(reason);
                    break;
                }
            }
        }
        if let Some(reason) = fallback {
            self.fall_back(reason);
            return false;
        }
        true
    }

    /// Read the changes the backend has queued, without waiting.
    fn drain(&mut self) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(backend) = self.backend.as_mut() {
            backend.drain();
        }
    }

    /// Take the changes reported since the last call.
    pub(crate) fn take_changes(&mut self) -> Changes {
        self.drain();
        std::mem::take(&mut self.shared.lock().changes)
    }

    /// Whether the watcher has reported a failure discovery has not acted on
    /// yet (the next [`Self::ensure_watches`] falls back to the timer).
    pub(crate) fn has_failed(&self) -> bool {
        self.shared.lock().failed.is_some()
    }

    /// Wait until a change is reported or `timeout` passes, whichever is
    /// first. Returns at once when changes are already pending.
    pub(crate) async fn changed_within(&mut self, timeout: std::time::Duration) {
        self.drain();
        // Linux: every change is noted by this task's own reader, so the
        // wait is the reader's (a `Notify` permit here could only be a stale
        // one, stored by a note made while nothing waited).
        #[cfg(target_os = "linux")]
        {
            if self.shared.ready() {
                return;
            }
            if let Some(backend) = self.backend.as_mut() {
                let _ = tokio::time::timeout(timeout, backend.next()).await;
            } else if self.daemon.is_some() {
                // The daemon link's reader notes nudges from its own task.
                let shared = Arc::clone(&self.shared);
                let notified = shared.wake.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if shared.ready() {
                    return;
                }
                let _ = tokio::time::timeout(timeout, notified).await;
            } else {
                tokio::time::sleep(timeout).await;
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let shared = Arc::clone(&self.shared);
            let notified = shared.wake.notified();
            tokio::pin!(notified);
            // Register before looking, so a change reported in between
            // still wakes this wait.
            notified.as_mut().enable();
            if shared.ready() {
                return;
            }
            // macOS: the kqueue events are read here, in the discovery
            // task, and FSEvents' arrive from its thread through `notified`.
            #[cfg(target_os = "macos")]
            if let Some(backend) = self.backend.as_mut() {
                let _ = tokio::time::timeout(timeout, async {
                    tokio::select! {
                        () = &mut notified => {}
                        () = backend.next() => {}
                    }
                })
                .await;
                return;
            }
            let _ = tokio::time::timeout(timeout, notified).await;
        }
    }
}

/// The paths whose changes are of interest to a watch of `roots` (with the
/// entries `learned` for narrowed roots) and `side_dirs`, given `found`, the
/// project directories on disk (spelled as the file system spells them).
pub(crate) fn interest_set(
    roots: &[DiscoveryRoot],
    learned: &HashMap<PathBuf, Vec<String>>,
    side_dirs: &[PathBuf],
    found: &[PathBuf],
) -> InterestSet {
    let mut subtrees = Vec::new();
    for root in roots {
        match &root.only {
            None => subtrees.push(root.path.clone()),
            Some(names) => subtrees.extend(
                names
                    .iter()
                    .chain(learned.get(&root.path).into_iter().flatten())
                    .map(|name| root.path.join(name)),
            ),
        }
    }
    subtrees.extend(found.iter().cloned());
    subtrees.extend(side_dirs.iter().cloned());
    subtrees.sort();
    subtrees.dedup();
    InterestSet {
        subtrees,
        roots: roots.iter().map(|root| root.path.clone()).collect(),
    }
}

/// Whether `path` is a directory itself, not a symlink to one: discovery
/// never follows a link out of a root, so it never watches through one.
fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use std::time::Duration;

    /// How long a test waits for a change to be reported: FSEvents
    /// delivers [`FSEVENTS_LATENCY`] after a change.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    const REPORTED_WITHIN: Duration = Duration::from_secs(4);

    /// A root of Claude Code's shape, narrowed to `names`.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn narrowed(path: PathBuf, names: &[&str]) -> DiscoveryRoot {
        DiscoveryRoot {
            path,
            only: Some(names.iter().map(|name| (*name).to_owned()).collect()),
        }
    }

    /// Every change reported until `path` is, or [`REPORTED_WITHIN`]
    /// passes, merged as [`Shared::note`] merges them. A wait may end on a
    /// delivery that carries other paths (or none, a stored wakeup), so it
    /// waits again until `path` is among them.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    async fn reported(wake: &mut DiscoveryWake, path: &Path) -> Changes {
        let deadline = tokio::time::Instant::now() + REPORTED_WITHIN;
        let mut all = Changes::default();
        loop {
            let changes = wake.take_changes();
            all.rescan |= changes.rescan;
            for (changed, kind) in changes.paths {
                let entry = all.paths.entry(changed).or_insert(kind);
                if kind == ChangeKind::Structure {
                    *entry = ChangeKind::Structure;
                }
            }
            let now = tokio::time::Instant::now();
            if all.paths.contains_key(path) || now >= deadline {
                return all;
            }
            wake.changed_within(deadline - now).await;
        }
    }

    /// Nothing reported within a delivery's latency and then some.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    async fn quiet(wake: &mut DiscoveryWake) -> Changes {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        wake.changed_within(Duration::from_millis(100)).await;
        wake.take_changes()
    }

    #[test]
    fn a_settled_data_change_needs_no_pass_and_a_structural_one_does() {
        let settled = PathBuf::from("/r/settled.jsonl");
        let ignored = PathBuf::from("/m/1.json");
        let interest = |path: &Path| {
            if path == settled {
                Interest::Structure
            } else if path == ignored {
                Interest::None
            } else {
                Interest::All
            }
        };
        let mut changes = Changes::default();
        changes.paths.insert(settled.clone(), ChangeKind::Data);
        changes.paths.insert(ignored.clone(), ChangeKind::Structure);
        assert!(!changes.need_pass(interest));
        changes.paths.insert(PathBuf::from("/r/new.jsonl"), ChangeKind::Data);
        assert!(changes.need_pass(interest));
        assert_eq!(
            changes.needing_pass(interest),
            Some(vec![PathBuf::from("/r/new.jsonl")])
        );
        let mut changes = Changes::default();
        changes.paths.insert(settled.clone(), ChangeKind::Structure);
        assert!(changes.need_pass(interest));
        let changes = Changes {
            rescan: true,
            ..Changes::default()
        };
        assert_eq!(changes.needing_pass(|_| Interest::None), Some(Vec::new()));
    }

    #[test]
    fn changes_outside_the_roots_and_side_dirs_are_not_of_interest() {
        let shared = Shared::new(vec![
            PathBuf::from("/home/u/.claude/projects"),
            PathBuf::from("/home/u/.claude/sessions"),
        ]);
        assert!(shared.interested_in(Path::new("/home/u/.claude/projects/p/s.jsonl")));
        assert!(shared.interested_in(Path::new("/home/u/.claude/sessions/1.json")));
        // The root's own directory and its ancestors: its creation or
        // replacement.
        assert!(shared.interested_in(Path::new("/home/u/.claude")));
        assert!(!shared.interested_in(Path::new("/home/u/.claude/history.jsonl")));
        assert!(!shared.interested_in(Path::new("/home/u/.claude/projects-old/x")));
        shared.note(
            PathBuf::from("/home/u/.claude/history.jsonl"),
            ChangeKind::Data,
        );
        assert!(!shared.ready(), "a change of no interest is not kept");
    }

    /// A narrowed root: its own project directories (and what is below
    /// them) are of interest, the root and its ancestors are (their
    /// creation or replacement), and another project directory is not.
    #[test]
    fn only_a_narrowed_roots_own_project_directories_are_of_interest() {
        let root = PathBuf::from("/home/u/.claude/projects");
        let sessions = PathBuf::from("/home/u/.claude/sessions");
        let wake_interest = InterestSet {
            subtrees: vec![root.join("-ws"), sessions.clone()],
            roots: vec![root.clone()],
        };
        assert!(wake_interest.covers(&root.join("-ws/s.jsonl")));
        assert!(wake_interest.covers(&root.join("-ws/s/subagents/agent-a.jsonl")));
        assert!(wake_interest.covers(&root.join("-ws")));
        assert!(wake_interest.covers(&root));
        assert!(wake_interest.covers(Path::new("/home/u/.claude")));
        assert!(wake_interest.covers(&sessions.join("1.json")));
        assert!(!wake_interest.covers(&root.join("-other")));
        assert!(!wake_interest.covers(&root.join("-other/s.jsonl")));
        assert!(!wake_interest.covers(&root.join("-ws-sub/s.jsonl")));
    }

    #[test]
    fn a_burst_past_the_path_limit_becomes_one_rescan() {
        let shared = Shared::new(vec![PathBuf::from("/r")]);
        for index in 0..=PENDING_PATH_LIMIT {
            shared.note(PathBuf::from(format!("/r/{index}")), ChangeKind::Structure);
        }
        let pending = shared.lock();
        assert!(pending.changes.rescan);
        assert!(pending.changes.paths.len() <= PENDING_PATH_LIMIT);
    }

    #[test]
    fn a_structural_change_outranks_a_data_change_of_the_same_path() {
        let shared = Shared::new(vec![PathBuf::from("/r")]);
        shared.note(PathBuf::from("/r/a"), ChangeKind::Structure);
        shared.note(PathBuf::from("/r/a"), ChangeKind::Data);
        assert_eq!(
            shared.lock().changes.paths.get(Path::new("/r/a")),
            Some(&ChangeKind::Structure)
        );
    }

    /// The roots and what is watched for them: an existing whole root
    /// recursively, a narrowed root for its entries and its project
    /// directory recursively, the directory a root is in for its entries,
    /// and the session map for its contents; a root not created yet through
    /// its deepest existing ancestor. A watcher that reports a failure (a
    /// new directory past the inotify watch limit) is dropped and discovery
    /// falls back to its timer.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn watches_follow_the_roots_and_a_watcher_failure_falls_back_to_the_timer() {
        let temp = tempfile::TempDir::new().expect("temp");
        let config = temp.path().join("config");
        let root = config.join("projects");
        let own = root.join("-ws");
        let sessions = config.join("sessions");
        std::fs::create_dir_all(&own).expect("root");
        std::fs::create_dir_all(root.join("-other/s")).expect("another project");
        std::fs::create_dir_all(&sessions).expect("sessions");
        let late_root = temp.path().join("late/a/b");
        let mut wake = DiscoveryWake::new(
            &[
                narrowed(root.clone(), &["-ws"]),
                DiscoveryRoot::whole(late_root.clone()),
            ],
            std::slice::from_ref(&sessions),
            None,
            Arc::default(),
        );
        assert!(!wake.polling(), "a watcher can be made here");
        wake.ensure_watches();
        assert_eq!(
            wake.watched(),
            vec![
                (temp.path().to_path_buf(), WatchMode::Entries),
                (config.clone(), WatchMode::Entries),
                (root.clone(), WatchMode::Entries),
                (own.clone(), WatchMode::Recursive),
                (sessions.clone(), WatchMode::Contents),
            ]
        );
        std::fs::create_dir_all(&late_root).expect("late root");
        wake.ensure_watches();
        assert!(wake.watched().contains(&(late_root.clone(), WatchMode::Recursive)));
        assert!(wake.watched().contains(&(
            late_root.parent().expect("parent").to_path_buf(),
            WatchMode::Entries
        )));
        assert!(!wake.watched().contains(&(temp.path().to_path_buf(), WatchMode::Entries)));

        wake.shared
            .note_failure("the inotify watch limit is exhausted (test)".to_owned());
        assert!(wake.has_failed());
        wake.ensure_watches();
        assert!(wake.polling());
        assert!(wake.watched().is_empty());
        assert!(wake.backend.is_none());
    }

    /// One root inside another (or a session map inside a root) adds no
    /// second watch on a path a recursive watch already covers, and a path
    /// asked for in two modes is watched in the wider one.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn a_path_under_a_recursive_watch_is_not_watched_again() {
        let temp = tempfile::TempDir::new().expect("temp");
        let outer = temp.path().join("outer");
        let inner = outer.join("inner");
        let map = outer.join("sessions");
        std::fs::create_dir_all(&inner).expect("inner");
        std::fs::create_dir_all(&map).expect("map");
        let mut wake = DiscoveryWake::new(
            &[
                DiscoveryRoot::whole(outer.clone()),
                DiscoveryRoot::whole(inner.clone()),
            ],
            &[map.clone(), temp.path().to_path_buf()],
            None,
            Arc::default(),
        );
        wake.ensure_watches();
        let first = wake.watched();
        assert_eq!(
            first,
            vec![
                (temp.path().to_path_buf(), WatchMode::Contents),
                (outer.clone(), WatchMode::Recursive)
            ]
        );
        wake.ensure_watches();
        assert_eq!(
            wake.watched(),
            first,
            "the watches are stable from pass to pass"
        );
    }

    /// The operator's report (pin 25, macOS): every recorder watched all of
    /// `projects`, so every session's writes reached every recorder. With a
    /// narrowed root, another project directory's appends, new transcripts
    /// and new sub-agent directories are not received at all, not merely
    /// filtered; the creation of another project directory (an entry of
    /// `projects`) is received, and is of no interest. The recorder's own
    /// project directory, created after the watches, is then watched, and
    /// its new files and directories are reported.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn another_project_directorys_writes_are_not_received() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path().join("projects");
        let other = root.join("-other");
        std::fs::create_dir_all(&other).expect("another project");
        let transcript = other.join("s.jsonl");
        std::fs::write(&transcript, "{}\n").expect("transcript");
        let events = Arc::new(AtomicU64::new(0));
        let mut wake = DiscoveryWake::new(
            &[narrowed(root.clone(), &["-ws"])],
            &[],
            None,
            Arc::clone(&events),
        );
        wake.ensure_watches();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let _ = wake.take_changes();
        let before = events.load(Ordering::Relaxed);
        use std::io::Write as _;
        for index in 0..20 {
            std::fs::OpenOptions::new()
                .append(true)
                .open(&transcript)
                .expect("open")
                .write_all(b"{}\n")
                .expect("append");
            std::fs::write(other.join(format!("n{index}.jsonl")), "{}\n").expect("new file");
        }
        std::fs::create_dir_all(other.join("s/subagents")).expect("sub-agent directory");
        std::fs::write(other.join("s/subagents/agent-a.jsonl"), "{}\n").expect("sub-agent");
        let changes = quiet(&mut wake).await;
        let received = events.load(Ordering::Relaxed) - before;
        assert!(changes.is_empty(), "{changes:?}");
        assert_eq!(
            received, 0,
            "another project directory's writes were received"
        );

        std::fs::create_dir_all(root.join("-another")).expect("another project directory");
        let changes = quiet(&mut wake).await;
        assert!(changes.is_empty(), "{changes:?}");

        let own = root.join("-ws");
        std::fs::create_dir_all(&own).expect("own project directory");
        let changes = reported(&mut wake, &own).await;
        assert_eq!(changes.paths.get(&own), Some(&ChangeKind::Structure));
        wake.ensure_watches();
        assert!(wake.watched().contains(&(own.clone(), WatchMode::Recursive)));
        let session = own.join("s.jsonl");
        std::fs::write(&session, "{}\n").expect("session");
        let changes = reported(&mut wake, &session).await;
        assert_eq!(changes.paths.get(&session), Some(&ChangeKind::Structure));
        // A new directory below it is reported (the pass it starts finds a
        // file created in it before its watch), and watched: a file created
        // in it later is reported itself.
        std::fs::create_dir_all(own.join("s/subagents")).expect("sub-agent directory");
        std::fs::write(own.join("s/subagents/agent-a.jsonl"), "{}\n").expect("sub-agent");
        let changes = reported(&mut wake, &own.join("s")).await;
        assert_eq!(
            changes.paths.get(&own.join("s")),
            Some(&ChangeKind::Structure),
            "{changes:?}"
        );
        let _ = quiet(&mut wake).await;
        let sub = own.join("s/subagents/agent-b.jsonl");
        std::fs::write(&sub, "{}\n").expect("sub-agent");
        let changes = reported(&mut wake, &sub).await;
        assert_eq!(
            changes.paths.get(&sub),
            Some(&ChangeKind::Structure),
            "{changes:?}"
        );
    }

    /// A source of this launch found in a project directory of another name
    /// (a working directory Claude Code spelled otherwise) has that
    /// directory watched from then on.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn the_directory_of_a_source_found_elsewhere_is_watched_too() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path().join("projects");
        let elsewhere = root.join("-spelled-otherwise");
        std::fs::create_dir_all(&elsewhere).expect("project");
        let mut wake = DiscoveryWake::new(
            &[narrowed(root.clone(), &["-ws"])],
            &[],
            None,
            Arc::default(),
        );
        wake.ensure_watches();
        assert!(!wake.watches(&elsewhere));
        wake.include_source(&elsewhere.join("s.jsonl"));
        wake.ensure_watches();
        assert!(wake.watched().contains(&(elsewhere.clone(), WatchMode::Recursive)));
        let file = elsewhere.join("t.jsonl");
        std::fs::write(&file, "{}\n").expect("file");
        let changes = reported(&mut wake, &file).await;
        assert!(changes.paths.contains_key(&file), "{changes:?}");
    }

    /// Reading the tree (opening and listing directories, reading files) is
    /// no change: discovery reads it itself, and so does every other reader
    /// of the home. A write is a data change, a creation a structural one,
    /// and a file created in a directory made after the watch is reported
    /// too (the new directory is watched before its creation is reported).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn reads_are_not_changes_and_new_directories_are_watched() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path().join("projects");
        let project = root.join("p");
        std::fs::create_dir_all(&project).expect("project");
        let transcript = project.join("s.jsonl");
        std::fs::write(&transcript, "{}\n").expect("transcript");
        let mut wake = DiscoveryWake::new(
            &[DiscoveryRoot::whole(root.clone())],
            &[],
            None,
            Arc::default(),
        );
        wake.ensure_watches();
        // FSEvents may still deliver the fixture's own writes.
        let _ = quiet(&mut wake).await;
        for _ in 0..20 {
            let _ = std::fs::read_dir(&root).expect("list").count();
            let _ = std::fs::read_dir(&project).expect("list").count();
            let _ = std::fs::read(&transcript).expect("read");
        }
        let changes = quiet(&mut wake).await;
        assert!(changes.is_empty(), "reads were reported: {changes:?}");

        use std::io::Write as _;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .expect("open")
            .write_all(b"{}\n")
            .expect("append");
        let changes = reported(&mut wake, &transcript).await;
        assert_eq!(changes.paths.get(&transcript), Some(&ChangeKind::Data));

        let fresh = project.join("sub/agents");
        std::fs::create_dir_all(&fresh).expect("new directories");
        let changes = reported(&mut wake, &project.join("sub")).await;
        assert_eq!(
            changes.paths.get(&project.join("sub")),
            Some(&ChangeKind::Structure)
        );
        let late = fresh.join("late.jsonl");
        std::fs::write(&late, "{}\n").expect("late file");
        let changes = reported(&mut wake, &late).await;
        assert_eq!(changes.paths.get(&late), Some(&ChangeKind::Structure));
    }

    /// More events than the kernel queues (`fs.inotify.max_queued_events`)
    /// while discovery is busy: the kernel drops the rest and reports
    /// `IN_Q_OVERFLOW`, which asks for a full pass. The events are of files
    /// beside the root, which are of no interest, so only the overflow can
    /// ask for it.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_kernel_queue_overflow_asks_for_a_full_pass() {
        let queued = std::fs::read_to_string("/proc/sys/fs/inotify/max_queued_events")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(16_384);
        if queued > 200_000 {
            // Filling a queue that deep would take minutes; the overflow
            // handling itself is covered by
            // `an_overflow_event_asks_for_a_full_pass` on every host.
            return;
        }
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path().join("projects");
        std::fs::create_dir_all(&root).expect("root");
        let mut wake = DiscoveryWake::new(
            &[DiscoveryRoot::whole(root.clone())],
            &[],
            None,
            Arc::default(),
        );
        wake.ensure_watches();
        // The root's anchor (its parent) reports each creation directly in
        // it.
        for index in 0..queued + 64 {
            std::fs::File::create(temp.path().join(format!("f{index}"))).expect("create");
        }
        wake.changed_within(Duration::from_secs(2)).await;
        let changes = wake.take_changes();
        assert!(changes.rescan, "the overflow did not ask for a full pass");
        assert!(
            changes.paths.is_empty(),
            "files beside the root are of no interest"
        );
    }

    /// The overflow event (`IN_Q_OVERFLOW`, which names no watch) asks for a
    /// full pass, on any host whatever its queue size.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_overflow_event_asks_for_a_full_pass() {
        let temp = tempfile::TempDir::new().expect("temp");
        let mut wake = DiscoveryWake::new(
            &[DiscoveryRoot::whole(temp.path().to_path_buf())],
            &[],
            None,
            Arc::default(),
        );
        let backend = wake.backend.as_mut().expect("a watcher");
        backend.handle_event(None, inotify::EventMask::Q_OVERFLOW, None);
        assert!(wake.take_changes().rescan);
    }

    /// A directory whose creation was lost in an overflow is watched once
    /// the overflow is taken: the next `ensure_watches` walks the recursive
    /// watches again, a narrowed root's project directory among them, and a
    /// file created in it afterwards is reported. (The lost creation is
    /// stood in for by removing the directory's watch.)
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_overflow_rewatches_directories_whose_creation_was_lost() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path().join("projects");
        let own = root.join("-ws");
        std::fs::create_dir_all(&own).expect("root");
        let mut wake = DiscoveryWake::new(
            &[narrowed(root.clone(), &["-ws"])],
            &[],
            None,
            Arc::default(),
        );
        wake.ensure_watches();
        let lost = own.join("lost");
        std::fs::create_dir_all(&lost).expect("lost");
        wake.changed_within(Duration::from_secs(2)).await;
        let _ = wake.take_changes();
        let backend = wake.backend.as_mut().expect("a watcher");
        backend.unwatch(&lost, WatchMode::Recursive);
        assert!(!backend.is_watching(&lost));
        backend.handle_event(None, inotify::EventMask::Q_OVERFLOW, None);
        assert!(wake.take_changes().rescan);
        wake.ensure_watches();
        let transcript = lost.join("s.jsonl");
        std::fs::write(&transcript, "{}\n").expect("transcript");
        wake.changed_within(Duration::from_secs(2)).await;
        let changes = wake.take_changes();
        assert_eq!(changes.paths.get(&transcript), Some(&ChangeKind::Structure));
    }

    /// FSEvents' dropped-events flags ask for a full pass; the history
    /// replay's end marker is no change.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_dropped_fsevents_delivery_asks_for_a_full_pass() {
        use fsevent_sys as fs;
        assert_eq!(
            backend::change_kind(
                fs::kFSEventStreamEventFlagItemModified | fs::kFSEventStreamEventFlagItemIsFile
            ),
            ChangeKind::Data
        );
        assert_eq!(
            backend::change_kind(
                fs::kFSEventStreamEventFlagItemCreated
                    | fs::kFSEventStreamEventFlagItemModified
                    | fs::kFSEventStreamEventFlagItemIsFile
            ),
            ChangeKind::Structure
        );
        assert_eq!(
            backend::change_kind(fs::kFSEventStreamEventFlagItemRenamed),
            ChangeKind::Structure
        );
    }

    /// A top-level watched directory removed and recreated between passes is
    /// watched again.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn a_recreated_side_directory_is_watched_again() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path().join("config/projects");
        let sessions = temp.path().join("config/sessions");
        std::fs::create_dir_all(&root).expect("root");
        std::fs::create_dir_all(&sessions).expect("sessions");
        let mut wake = DiscoveryWake::new(
            &[narrowed(root.clone(), &["-ws"])],
            std::slice::from_ref(&sessions),
            None,
            Arc::default(),
        );
        wake.ensure_watches();
        std::fs::remove_dir(&sessions).expect("remove");
        std::fs::create_dir(&sessions).expect("recreate");
        let _ = reported(&mut wake, &sessions).await;
        wake.ensure_watches();
        let entry = sessions.join("1.json");
        std::fs::write(&entry, "{}").expect("entry");
        let changes = reported(&mut wake, &entry).await;
        assert!(changes.paths.contains_key(&entry), "{changes:?}");
    }

    /// Dropping the change source closes its inotify instance at once.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn dropping_the_change_source_closes_its_inotify_instance() {
        let count = || {
            std::fs::read_dir("/proc/self/fd")
                .expect("fds")
                .filter_map(Result::ok)
                .filter(|entry| {
                    std::fs::read_link(entry.path())
                        .is_ok_and(|target| target.as_os_str() == "anon_inode:inotify")
                })
                .count()
        };
        let temp = tempfile::TempDir::new().expect("temp");
        let before = count();
        let mut wake = DiscoveryWake::new(
            &[DiscoveryRoot::whole(temp.path().to_path_buf())],
            &[],
            None,
            Arc::default(),
        );
        wake.ensure_watches();
        assert_eq!(count(), before + 1);
        drop(wake);
        assert_eq!(count(), before);
    }

    /// Dropping the change source stops its FSEvents thread.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn dropping_the_change_source_stops_its_fsevents_stream() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path().join("projects");
        std::fs::create_dir_all(root.join("-ws")).expect("root");
        let mut wake = DiscoveryWake::new(
            &[narrowed(root.clone(), &["-ws"])],
            &[],
            None,
            Arc::default(),
        );
        wake.ensure_watches();
        let started = std::time::Instant::now();
        drop(wake);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    #[test]
    fn reads_are_not_changes() {
        use notify::event::{AccessKind, AccessMode, EventKind, ModifyKind};
        let change_kind = backend::change_kind;
        assert_eq!(
            change_kind(&EventKind::Access(AccessKind::Open(AccessMode::Any))),
            None
        );
        assert_eq!(
            change_kind(&EventKind::Access(AccessKind::Close(AccessMode::Read))),
            None
        );
        assert_eq!(
            change_kind(&EventKind::Access(AccessKind::Close(AccessMode::Write))),
            Some(ChangeKind::Data)
        );
        assert_eq!(
            change_kind(&EventKind::Modify(ModifyKind::Data(
                notify::event::DataChange::Any
            ))),
            Some(ChangeKind::Data)
        );
        assert_eq!(
            change_kind(&EventKind::Modify(ModifyKind::Name(
                notify::event::RenameMode::Any
            ))),
            Some(ChangeKind::Structure)
        );
        assert_eq!(
            change_kind(&EventKind::Create(notify::event::CreateKind::Any)),
            Some(ChangeKind::Structure)
        );
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    #[test]
    fn an_overflow_is_a_rescan_and_an_error_a_failure() {
        let shared = Shared::new(vec![PathBuf::from("/r")]);
        backend::record(
            &shared,
            Ok(notify::Event::new(notify::event::EventKind::Other)
                .set_flag(notify::event::Flag::Rescan)),
        );
        assert!(shared.lock().changes.rescan);
        backend::record(
            &shared,
            Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch)),
        );
        assert!(shared.lock().failed.is_some());
    }
}
