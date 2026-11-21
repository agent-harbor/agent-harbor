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
//! [`DiscoveryWake`] watches the roots and collects the changes reported for
//! the discovery loop to judge:
//!
//! * **Linux**: inotify, through the [`inotify`] crate
//!   (<https://man7.org/linux/man-pages/man7/inotify.7.html>), with a mask of
//!   the changes discovery acts on only: creation, removal, renames, writes
//!   and metadata changes. Reads are never subscribed to (`IN_OPEN`,
//!   `IN_ACCESS`, `IN_CLOSE_NOWRITE`): every reader of the tree would
//!   otherwise wake every recorder, discovery's own reads included, and on a
//!   host whose other recorders still rescan the tree that is hundreds of
//!   thousands of events a second (measured; the `notify` crate's inotify
//!   backend subscribes to `IN_OPEN` unconditionally, so it is not used
//!   here). Events are read by the discovery task itself while it waits, so
//!   no thread is added and the inotify instance closes with the recording.
//!   A directory created under a recursive root is watched before its
//!   creation is reported, so the pass it starts finds every file created in
//!   it before the watch, and the watch reports every file after.
//! * **macOS and Windows**: FSEvents and `ReadDirectoryChangesW`, through the
//!   [`notify`] crate (<https://docs.rs/notify/8>), whose callback thread
//!   records the changes. Neither reports reads.
//!
//! When no watcher can be made, a root cannot be watched (the per-user inotify
//! watch or instance limit is exhausted: `inotify_add_watch(2)` `ENOSPC`,
//! `inotify_init1(2)` `EMFILE`), or the watcher later reports that it failed,
//! discovery falls back to its timer for the rest of the recording, as
//! before, and says so once: a recording that loses its watcher keeps its
//! transcript.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tracing::{debug, warn};

/// The most distinct changed paths held between two drains. Past it the
/// paths are dropped and a full pass is asked for instead, as for a kernel
/// queue overflow, so a burst of changes cannot grow the recorder's memory.
const PENDING_PATH_LIMIT: usize = 4096;

/// What a reported change did to a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChangeKind {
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

/// The changes collected and not yet taken.
#[derive(Debug, Default)]
struct Pending {
    changes: Changes,
    /// The watcher reported that it can no longer watch everything (a new
    /// directory over the watch limit, or a backend error): discovery falls
    /// back to its timer.
    failed: Option<String>,
    /// Changes were lost (a kernel queue overflow): a directory created then
    /// may not be watched, so the recursive roots are walked again.
    rewalk: bool,
}

/// Where changes are collected: written by the backend (the macOS/Windows
/// callback thread, or the Linux reader in the discovery task) and taken by
/// the discovery loop.
#[derive(Debug)]
struct Shared {
    pending: Mutex<Pending>,
    /// Woken on every change of interest; it keeps one permit, so a change
    /// reported while discovery is mid-pass wakes its next wait at once.
    wake: tokio::sync::Notify,
    /// The paths whose changes discovery cares about: each root and
    /// everything below it, the directories above it (its creation or
    /// replacement), and each directory beside it that discovery reads.
    interest: Vec<PathBuf>,
}

impl Shared {
    fn new(interest: Vec<PathBuf>) -> Self {
        Self {
            pending: Mutex::new(Pending::default()),
            wake: tokio::sync::Notify::new(),
            interest,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Pending> {
        match self.pending.lock() {
            Ok(pending) => pending,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn interested_in(&self, path: &Path) -> bool {
        self.interest
            .iter()
            .any(|watched| path.starts_with(watched) || watched.starts_with(path))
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

    use futures::{FutureExt as _, StreamExt as _};
    use inotify::{EventMask, EventStream, Inotify, WatchDescriptor, WatchMask, Watches};

    use super::{ChangeKind, Shared, WatchError};

    /// Room for a few hundred events per read.
    const EVENT_BUFFER_BYTES: usize = 64 * 1024;

    /// The changes discovery acts on, and never a read. `IN_DONT_FOLLOW`:
    /// a symlink is not watched through; `IN_ONLYDIR`: only directories are
    /// watched (a race that swaps a file in fails the watch, not the scan);
    /// `IN_EXCL_UNLINK`: a removed file's later writes are not reported.
    fn mask() -> WatchMask {
        WatchMask::CREATE
            | WatchMask::DELETE
            | WatchMask::MODIFY
            | WatchMask::MOVED_FROM
            | WatchMask::MOVED_TO
            | WatchMask::ATTRIB
            | WatchMask::DELETE_SELF
            | WatchMask::MOVE_SELF
            | WatchMask::DONT_FOLLOW
            | WatchMask::ONLYDIR
            | WatchMask::EXCL_UNLINK
    }

    /// One inotify instance and the directories it watches.
    pub(super) struct Backend {
        stream: EventStream<Vec<u8>>,
        watches: Watches,
        /// Each watch: its directory, and whether directories created in it
        /// are watched too.
        by_wd: HashMap<WatchDescriptor, (PathBuf, bool)>,
        by_path: HashMap<PathBuf, WatchDescriptor>,
    }

    impl Backend {
        pub(super) fn new() -> io::Result<Self> {
            let stream = Inotify::init()?.into_event_stream(vec![0_u8; EVENT_BUFFER_BYTES])?;
            let watches = stream.watches();
            Ok(Self {
                stream,
                watches,
                by_wd: HashMap::new(),
                by_path: HashMap::new(),
            })
        }

        /// Watch `path`, and with `recursive` every directory below it.
        pub(super) fn watch(&mut self, path: &Path, recursive: bool) -> Result<(), WatchError> {
            self.add(path, recursive)?;
            if recursive {
                self.add_below(path)?;
            }
            Ok(())
        }

        /// Whether `path` itself still has its watch (the kernel drops one
        /// whose directory is removed).
        pub(super) fn is_watching(&self, path: &Path) -> bool {
            self.by_path.contains_key(path)
        }

        /// Stop watching `path`, and with `recursive` every directory below
        /// it.
        pub(super) fn unwatch(&mut self, path: &Path, recursive: bool) {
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

        fn add(&mut self, path: &Path, recursive: bool) -> Result<(), WatchError> {
            match self.watches.add(path, mask()) {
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
                    match self.add(&path, true) {
                        Ok(()) => directories.push(path),
                        Err(WatchError::NotFound) => {}
                        Err(error) => return Err(error),
                    }
                }
            }
            Ok(())
        }

        /// Handle the events already queued, without waiting.
        pub(super) fn drain(&mut self, shared: &Shared) {
            while let Some(event) = self.stream.next().now_or_never() {
                if !self.handle(event, shared) {
                    return;
                }
            }
        }

        /// Wait for the next event and handle it with any queued behind it.
        pub(super) async fn next(&mut self, shared: &Shared) {
            let event = self.stream.next().await;
            if self.handle(event, shared) {
                self.drain(shared);
            }
        }

        /// Handle one read from the stream; whether the stream is still open.
        fn handle(
            &mut self,
            event: Option<io::Result<inotify::Event<OsString>>>,
            shared: &Shared,
        ) -> bool {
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
            self.handle_event(Some(&event.wd), event.mask, event.name.as_deref(), shared);
            true
        }

        /// Handle one event: `wd` is the watch it came from (an overflow
        /// comes from none), `name` the entry it names in that directory.
        pub(super) fn handle_event(
            &mut self,
            wd: Option<&WatchDescriptor>,
            mask: EventMask,
            name: Option<&std::ffi::OsStr>,
            shared: &Shared,
        ) {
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
                // under the new path if it is moved within the root.
                if mask.contains(EventMask::MOVED_FROM) {
                    self.unwatch(&path, true);
                }
                if mask.intersects(EventMask::CREATE | EventMask::MOVED_TO) {
                    if let Err(WatchError::Failed(reason)) = self.watch(&path, true) {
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

#[cfg(not(target_os = "linux"))]
mod backend {
    //! FSEvents (macOS) and `ReadDirectoryChangesW` (Windows) through the
    //! `notify` crate, whose callback thread records the changes.

    use std::path::Path;
    use std::sync::Arc;

    use notify::event::{AccessKind, AccessMode, EventKind, ModifyKind};
    use notify::{RecursiveMode, Watcher as _};

    use super::{ChangeKind, Shared, WatchError};

    /// `notify`'s `RecommendedWatcher` is kqueue on macOS whenever any crate
    /// of the build enables its `macos_kqueue` feature, and kqueue holds a
    /// descriptor per watched file, so FSEvents is named explicitly there.
    #[cfg(target_os = "macos")]
    type PlatformWatcher = notify::FsEventWatcher;
    #[cfg(not(target_os = "macos"))]
    type PlatformWatcher = notify::RecommendedWatcher;

    pub(super) struct Backend {
        watcher: PlatformWatcher,
    }

    impl Backend {
        pub(super) fn new(shared: &Arc<Shared>) -> notify::Result<Self> {
            let shared = Arc::clone(shared);
            // Never through a symlink: discovery does not follow one out of
            // a root, and a linked directory loop would multiply the watches.
            let watcher = PlatformWatcher::new(
                move |event| record(&shared, event),
                notify::Config::default().with_follow_symlinks(false),
            )?;
            Ok(Self { watcher })
        }

        pub(super) fn watch(&mut self, path: &Path, recursive: bool) -> Result<(), WatchError> {
            let mode = if recursive {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            };
            match self.watcher.watch(path, mode) {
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

        /// `notify` keeps the watch of a removed path and reports its
        /// recreation itself.
        pub(super) fn is_watching(&self, _path: &Path) -> bool {
            true
        }

        pub(super) fn unwatch(&mut self, path: &Path, _recursive: bool) {
            // The path may already be gone, which removed its watch.
            let _ = self.watcher.unwatch(path);
        }
    }

    /// Record what the callback reports.
    pub(super) fn record(shared: &Shared, event: notify::Result<notify::Event>) {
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
            #[cfg(windows)]
            EventKind::Modify(ModifyKind::Any) => Some(ChangeKind::Data),
            _ => Some(ChangeKind::Structure),
        }
    }
}

/// What a root asks to be watched.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct WatchTarget {
    path: PathBuf,
    recursive: bool,
}

/// The change source of one discovery loop. See the module documentation.
pub(crate) struct DiscoveryWake {
    shared: Arc<Shared>,
    /// `None` once discovery runs on its timer.
    backend: Option<backend::Backend>,
    /// What is watched now, and how.
    watched: HashSet<WatchTarget>,
    roots: Vec<PathBuf>,
    side_dirs: Vec<PathBuf>,
    /// Why discovery runs on its timer, once it does.
    fallback: Option<String>,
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
    /// fallback). On Linux this must run inside a Tokio runtime.
    pub(crate) fn new(
        roots: &[PathBuf],
        side_dirs: &[PathBuf],
        force_polling: Option<String>,
    ) -> Self {
        let shared = Arc::new(Shared::new(
            roots.iter().chain(side_dirs).cloned().collect(),
        ));
        let (backend, fallback) = match force_polling {
            Some(reason) => (None, Some(reason)),
            None => {
                #[cfg(target_os = "linux")]
                let made = backend::Backend::new();
                #[cfg(not(target_os = "linux"))]
                let made = backend::Backend::new(&shared);
                match made {
                    Ok(backend) => (Some(backend), None),
                    Err(error) => (
                        None,
                        Some(format!("cannot create a file-system watcher: {error}")),
                    ),
                }
            }
        };
        let wake = Self {
            shared,
            backend,
            watched: HashSet::new(),
            roots: roots.to_vec(),
            side_dirs: side_dirs.to_vec(),
            fallback,
        };
        wake.warn_fallback();
        wake
    }

    /// Whether discovery must run on its timer.
    pub(crate) fn polling(&self) -> bool {
        self.fallback.is_some()
    }

    /// Whether `path` is watched now.
    pub(crate) fn watches(&self, path: &Path) -> bool {
        self.watched.iter().any(|target| target.path == path)
    }

    /// The paths watched now, recursively or not (for tests and logs).
    #[cfg(test)]
    pub(crate) fn watched(&self) -> Vec<(PathBuf, bool)> {
        let mut watched = self
            .watched
            .iter()
            .map(|target| (target.path.clone(), target.recursive))
            .collect::<Vec<_>>();
        watched.sort();
        watched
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
        self.fallback = Some(reason);
        self.warn_fallback();
    }

    /// What should be watched now: each existing root recursively; the
    /// directory a root is in, or for a root not created yet its deepest
    /// existing ancestor, non-recursively, so the root's creation or
    /// replacement is reported; and each existing side directory.
    fn targets(&self) -> HashSet<WatchTarget> {
        let mut targets = HashSet::new();
        for root in &self.roots {
            if is_real_dir(root) {
                targets.insert(WatchTarget {
                    path: root.clone(),
                    recursive: true,
                });
            }
            if let Some(anchor) = root.ancestors().skip(1).find(|dir| is_real_dir(dir)) {
                targets.insert(WatchTarget {
                    path: anchor.to_path_buf(),
                    recursive: false,
                });
            }
        }
        for dir in &self.side_dirs {
            if is_real_dir(dir) {
                targets.insert(WatchTarget {
                    path: dir.clone(),
                    recursive: false,
                });
            }
        }
        // A directory a recursive watch already covers is not watched again:
        // a directory has one watch (one inotify watch descriptor per
        // inode), and removing the narrower one would remove the wider one's.
        let recursive = targets
            .iter()
            .filter(|target| target.recursive)
            .map(|target| target.path.clone())
            .collect::<Vec<_>>();
        targets.retain(|target| {
            !recursive.iter().any(|root| {
                target.path.starts_with(root) && (!target.recursive || target.path != *root)
            })
        });
        targets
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
                return;
            }
        }
    }

    /// One round of [`Self::ensure_watches`]: whether it changed a watch.
    fn ensure_watches_once(&mut self) -> bool {
        if self.polling() {
            return false;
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
            // A top-level watch the kernel dropped (its directory was
            // removed, perhaps recreated since) is added again.
            self.watched.retain(|target| backend.is_watching(&target.path));
            // After lost changes the recursive roots are walked again: a
            // directory whose creation was lost is watched only by a new
            // walk. Re-adding a watched directory keeps its watch.
            let rewalk = std::mem::take(&mut self.shared.lock().rewalk);
            if rewalk {
                for target in self.watched.iter().filter(|target| target.recursive) {
                    match backend.watch(&target.path, true) {
                        Ok(()) | Err(WatchError::NotFound) => {}
                        Err(WatchError::Failed(reason)) => {
                            self.shared.note_failure(reason);
                            return false;
                        }
                    }
                }
            }
        }
        let targets = self.targets();
        if targets == self.watched {
            return false;
        }
        let Some(backend) = self.backend.as_mut() else {
            return false;
        };
        let stale = self.watched.difference(&targets).cloned().collect::<Vec<_>>();
        for target in stale {
            backend.unwatch(&target.path, target.recursive);
            self.watched.remove(&target);
        }
        let mut fallback = None;
        for target in targets {
            if self.watched.contains(&target) {
                continue;
            }
            // A path watched in the other mode is unwatched first, so the
            // mode asked for now is the one that applies.
            if let Some(other) =
                self.watched.iter().find(|watched| watched.path == target.path).cloned()
            {
                backend.unwatch(&other.path, other.recursive);
                self.watched.remove(&other);
            }
            match backend.watch(&target.path, target.recursive) {
                Ok(()) => {
                    debug!(path = %target.path.display(), recursive = target.recursive,
                        "recorder session watcher: watching native session path");
                    self.watched.insert(target);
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
        #[cfg(target_os = "linux")]
        if let Some(backend) = self.backend.as_mut() {
            backend.drain(&self.shared);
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
        #[cfg(target_os = "linux")]
        {
            if self.shared.ready() {
                return;
            }
            let shared = Arc::clone(&self.shared);
            if let Some(backend) = self.backend.as_mut() {
                let _ = tokio::time::timeout(timeout, backend.next(&shared)).await;
            } else {
                tokio::time::sleep(timeout).await;
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let notified = self.shared.wake.notified();
            tokio::pin!(notified);
            // Register before looking, so a change reported in between still
            // wakes this wait.
            notified.as_mut().enable();
            if self.shared.ready() {
                return;
            }
            let _ = tokio::time::timeout(timeout, notified).await;
        }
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
    #[cfg(target_os = "linux")]
    use std::time::Duration;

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

    /// The roots and what is watched for them: the existing root
    /// recursively, its directory, and the session map; a root not created
    /// yet through its deepest existing ancestor. A watcher that reports a
    /// failure (a new directory past the inotify watch limit) is dropped and
    /// discovery falls back to its timer.
    #[tokio::test]
    async fn watches_follow_the_roots_and_a_watcher_failure_falls_back_to_the_timer() {
        let temp = tempfile::TempDir::new().expect("temp");
        let config = temp.path().join("config");
        let root = config.join("projects");
        let sessions = config.join("sessions");
        std::fs::create_dir_all(&root).expect("root");
        std::fs::create_dir_all(&sessions).expect("sessions");
        let late_root = temp.path().join("late/a/b");
        let mut wake = DiscoveryWake::new(
            &[root.clone(), late_root.clone()],
            std::slice::from_ref(&sessions),
            None,
        );
        assert!(!wake.polling(), "a watcher can be made here");
        wake.ensure_watches();
        assert_eq!(
            wake.watched(),
            vec![
                (temp.path().to_path_buf(), false),
                (config.clone(), false),
                (root.clone(), true),
                (sessions.clone(), false),
            ]
        );
        std::fs::create_dir_all(&late_root).expect("late root");
        wake.ensure_watches();
        assert!(wake.watched().contains(&(late_root.clone(), true)));
        assert!(
            wake.watched()
                .contains(&(late_root.parent().expect("parent").to_path_buf(), false))
        );
        assert!(!wake.watched().contains(&(temp.path().to_path_buf(), false)));

        wake.shared
            .note_failure("the inotify watch limit is exhausted (test)".to_owned());
        assert!(wake.has_failed());
        wake.ensure_watches();
        assert!(wake.polling());
        assert!(wake.watched().is_empty());
        assert!(wake.backend.is_none());
    }

    /// One root inside another (or a session map inside a root) adds no
    /// second watch on a path a recursive watch already covers.
    #[tokio::test]
    async fn a_path_under_a_recursive_watch_is_not_watched_again() {
        let temp = tempfile::TempDir::new().expect("temp");
        let outer = temp.path().join("outer");
        let inner = outer.join("inner");
        let map = outer.join("sessions");
        std::fs::create_dir_all(&inner).expect("inner");
        std::fs::create_dir_all(&map).expect("map");
        let mut wake = DiscoveryWake::new(
            &[outer.clone(), inner.clone()],
            std::slice::from_ref(&map),
            None,
        );
        wake.ensure_watches();
        let first = wake.watched();
        assert_eq!(
            first,
            vec![(temp.path().to_path_buf(), false), (outer.clone(), true)]
        );
        wake.ensure_watches();
        assert_eq!(
            wake.watched(),
            first,
            "the watches are stable from pass to pass"
        );
    }

    /// Reading the tree (opening and listing directories, reading files) is
    /// no change: discovery reads it itself, and so does every other reader
    /// of the home. A write is a data change, a creation a structural one,
    /// and a file created in a directory made after the watch is reported
    /// too (the new directory is watched before its creation is reported).
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn reads_are_not_changes_and_new_directories_are_watched() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path().join("projects");
        let project = root.join("p");
        std::fs::create_dir_all(&project).expect("project");
        let transcript = project.join("s.jsonl");
        std::fs::write(&transcript, "{}\n").expect("transcript");
        let mut wake = DiscoveryWake::new(std::slice::from_ref(&root), &[], None);
        wake.ensure_watches();
        for _ in 0..20 {
            let _ = std::fs::read_dir(&root).expect("list").count();
            let _ = std::fs::read_dir(&project).expect("list").count();
            let _ = std::fs::read(&transcript).expect("read");
        }
        wake.changed_within(Duration::from_millis(200)).await;
        let changes = wake.take_changes();
        assert!(changes.is_empty(), "reads were reported: {changes:?}");

        use std::io::Write as _;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .expect("open")
            .write_all(b"{}\n")
            .expect("append");
        wake.changed_within(Duration::from_secs(2)).await;
        let changes = wake.take_changes();
        assert_eq!(changes.paths.get(&transcript), Some(&ChangeKind::Data));

        let fresh = project.join("sub/agents");
        std::fs::create_dir_all(&fresh).expect("new directories");
        wake.changed_within(Duration::from_secs(2)).await;
        let changes = wake.take_changes();
        assert_eq!(
            changes.paths.get(&project.join("sub")),
            Some(&ChangeKind::Structure)
        );
        let late = fresh.join("late.jsonl");
        std::fs::write(&late, "{}\n").expect("late file");
        wake.changed_within(Duration::from_secs(2)).await;
        let changes = wake.take_changes();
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
        let mut wake = DiscoveryWake::new(std::slice::from_ref(&root), &[], None);
        wake.ensure_watches();
        let beside = temp.path().join("beside");
        std::fs::create_dir_all(&beside).expect("beside");
        // The directory beside the root is not watched; its parent (the
        // root's anchor) reports each creation directly in it.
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
        let mut wake = DiscoveryWake::new(&[temp.path().to_path_buf()], &[], None);
        let shared = Arc::clone(&wake.shared);
        let backend = wake.backend.as_mut().expect("a watcher");
        backend.handle_event(None, inotify::EventMask::Q_OVERFLOW, None, &shared);
        assert!(wake.take_changes().rescan);
    }

    /// A directory whose creation was lost in an overflow is watched once
    /// the overflow is taken: the next `ensure_watches` walks the recursive
    /// roots again, and a file created in it afterwards is reported. (The
    /// lost creation is stood in for by removing the directory's watch.)
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_overflow_rewatches_directories_whose_creation_was_lost() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path().join("projects");
        std::fs::create_dir_all(&root).expect("root");
        let mut wake = DiscoveryWake::new(std::slice::from_ref(&root), &[], None);
        wake.ensure_watches();
        let lost = root.join("lost");
        std::fs::create_dir_all(&lost).expect("lost");
        wake.changed_within(Duration::from_secs(2)).await;
        let _ = wake.take_changes();
        let shared = Arc::clone(&wake.shared);
        let backend = wake.backend.as_mut().expect("a watcher");
        backend.unwatch(&lost, true);
        assert!(!backend.is_watching(&lost));
        backend.handle_event(None, inotify::EventMask::Q_OVERFLOW, None, &shared);
        assert!(wake.take_changes().rescan);
        wake.ensure_watches();
        let transcript = lost.join("s.jsonl");
        std::fs::write(&transcript, "{}\n").expect("transcript");
        wake.changed_within(Duration::from_secs(2)).await;
        let changes = wake.take_changes();
        assert_eq!(changes.paths.get(&transcript), Some(&ChangeKind::Structure));
    }

    /// A top-level watched directory removed and recreated between passes is
    /// watched again.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_recreated_side_directory_is_watched_again() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path().join("config/projects");
        let sessions = temp.path().join("config/sessions");
        std::fs::create_dir_all(&root).expect("root");
        std::fs::create_dir_all(&sessions).expect("sessions");
        let mut wake = DiscoveryWake::new(
            std::slice::from_ref(&root),
            std::slice::from_ref(&sessions),
            None,
        );
        wake.ensure_watches();
        std::fs::remove_dir(&sessions).expect("remove");
        std::fs::create_dir(&sessions).expect("recreate");
        wake.changed_within(Duration::from_secs(2)).await;
        let _ = wake.take_changes();
        wake.ensure_watches();
        let entry = sessions.join("1.json");
        std::fs::write(&entry, "{}").expect("entry");
        wake.changed_within(Duration::from_secs(2)).await;
        let changes = wake.take_changes();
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
        let mut wake = DiscoveryWake::new(&[temp.path().to_path_buf()], &[], None);
        wake.ensure_watches();
        assert_eq!(count(), before + 1);
        drop(wake);
        assert_eq!(count(), before);
    }

    #[cfg(not(target_os = "linux"))]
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

    #[cfg(not(target_os = "linux"))]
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
