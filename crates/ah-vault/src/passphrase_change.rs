// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The all-or-nothing replacement of the files a passphrase change re-wraps
//! (CRED-AREQ12; `specs/Credential-Automation.md` § The Vault Passphrase on a
//! Device → Changing the passphrase).
//!
//! A passphrase change rewrites several files (`vault/umk.json`,
//! `vault/this-device.json`, the 2FA factors and the passphrase-encrypted
//! registry credentials), and no single rename replaces them together. This
//! module stages the new contents beside the old ones and records its progress
//! in a journal, `vault/passphrase-change.json`, so that a change interrupted
//! at any point is either undone or finished by the next process that reads
//! the store:
//!
//! 1. The changer holds an OS file lock on `vault/passphrase-change.lock`
//!    ([`ChangeLock`]) from its first step to its last. The lock is released
//!    when the process ends, so a crashed change leaves no stale lock.
//! 2. [`ChangeLock::commit`] writes the journal in state `prepared`,
//! 3. writes each new content as `<file>.passphrase-new` (mode 0600, flushed),
//! 4. renames each original to `<file>.passphrase-old` and the staged file to
//!    the original's name, flushing the directories,
//! 5. rewrites the journal in state `committed`: the commit,
//! 6. removes the `.passphrase-old` files, then the journal.
//!
//! Every journal write is atomic: a temporary file, flushed, renamed over the
//! journal, and the directory flushed. The journal holds the items' paths
//! (relative to the credentials directory) and the state, never a secret.
//!
//! A process that reads the store calls [`recover_interrupted_change`] before
//! it opens the vault, the 2FA factor store or a passphrase-encrypted registry
//! credential. When there is no journal that is one `lstat`. When there is
//! one, it takes the lock (waiting for a change that is still running) and
//! looks again: `prepared` is rolled back (each `.passphrase-old` renamed back
//! over its item, every `.passphrase-new` removed), `committed` is finished
//! (the remaining `.passphrase-old` and `.passphrase-new` files removed); then
//! the journal is removed. Both are renames and removals only, need no
//! passphrase, and are safe to repeat when they are interrupted themselves.
//!
//! The change runs while nothing else writes to the store (the spec asks the
//! operator for that). Within the changing process itself the recovery is
//! skipped for a store whose lock this process holds (the journal is then
//! this process's own work in progress, and taking the lock again on another
//! descriptor would wait for ourselves); a process does not open the store on
//! another thread while it changes the passphrase.

use crate::error::{Result, VaultError};
use crate::paths::VaultPaths;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use zeroize::Zeroizing;

/// File name (in `vault/`) of the change journal.
pub const JOURNAL_FILE: &str = "passphrase-change.json";
/// File name (in `vault/`) of the change lock.
pub const LOCK_FILE: &str = "passphrase-change.lock";
/// Suffix of a staged new content beside its item.
pub const STAGED_SUFFIX: &str = ".passphrase-new";
/// Suffix of an item's original while it is being replaced.
pub const REPLACED_SUFFIX: &str = ".passphrase-old";
/// Name of the temporary file a journal write goes through.
const JOURNAL_TEMP_FILE: &str = "passphrase-change.json.tmp";
/// On-disk format version of the journal.
const JOURNAL_VERSION: u8 = 1;

/// The journal's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalState {
    /// The new contents are being staged and swapped in; not committed.
    Prepared,
    /// Every item holds its new content; only clean-up is left.
    Committed,
}

/// The journal (`vault/passphrase-change.json`): the items' paths relative to
/// the credentials directory, and the state. No secret.
#[derive(Debug, Serialize, Deserialize)]
struct Journal {
    version: u8,
    state: JournalState,
    items: Vec<String>,
}

/// What a recovery found and did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// There was no journal: nothing to do.
    Nothing,
    /// A `prepared` change was rolled back: the store opens with the old
    /// passphrase only.
    RolledBack,
    /// A `committed` change was finished: the store opens with the new
    /// passphrase only.
    Finished,
}

/// A point of [`ChangeLock::commit`] (and of its caller) at which a test may
/// interrupt the change, through the hook the caller passes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeStage {
    /// The lock is held and nothing is written (the caller's step 1).
    Locked,
    /// The journal is in state `prepared`; nothing is staged yet.
    Prepared,
    /// The first item's new content is staged; the others are not.
    Staging,
    /// The first item's original is renamed to `.passphrase-old` and its
    /// staged content not yet renamed in: the item is absent from its name.
    Renaming,
    /// The journal is in state `committed`; nothing is cleaned up yet.
    Committed,
}

impl ChangeStage {
    /// Every stage, in the order the change reaches them.
    pub const ALL: [ChangeStage; 5] = [
        ChangeStage::Locked,
        ChangeStage::Prepared,
        ChangeStage::Staging,
        ChangeStage::Renaming,
        ChangeStage::Committed,
    ];

    /// The stage's name: `locked`, `prepared`, `staging`, `renaming`,
    /// `committed`.
    pub fn name(self) -> &'static str {
        match self {
            ChangeStage::Locked => "locked",
            ChangeStage::Prepared => "prepared",
            ChangeStage::Staging => "staging",
            ChangeStage::Renaming => "renaming",
            ChangeStage::Committed => "committed",
        }
    }

    /// The stage named `name` ([`Self::name`]).
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|stage| stage.name() == name)
    }
}

/// One file the change replaces, and its new content.
pub struct StagedItem {
    /// The item's path; it must lie under the credentials directory.
    pub path: PathBuf,
    /// The new content.
    pub contents: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for StagedItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagedItem").field("path", &self.path).finish_non_exhaustive()
    }
}

/// A committed change.
#[derive(Debug, Default)]
pub struct Committed {
    /// Why the clean-up after the commit did not complete, if it did not.
    /// The change took effect; the next process that reads the store removes
    /// what is left ([`recover_interrupted_change`]).
    pub cleanup_warning: Option<String>,
}

/// A change that failed before its commit.
#[derive(Debug)]
pub struct ChangeFailed {
    /// What failed: the file and the error, never a content.
    pub error: String,
    /// `Err` when the rollback did not complete either; the next process
    /// that reads the store rolls back what is left (the journal is still in
    /// state `prepared`).
    pub rollback: std::result::Result<(), String>,
}

impl std::fmt::Display for ChangeFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.error)?;
        match &self.rollback {
            Ok(()) => write!(f, "; the change was rolled back"),
            Err(error) => write!(
                f,
                "; rolling back failed too ({error}); the next command that reads the store \
                 rolls it back"
            ),
        }
    }
}

impl std::error::Error for ChangeFailed {}

/// The stores (their canonical `vault/` directories) whose change lock this
/// process holds.
static HELD_BY_THIS_PROCESS: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// The key of `vault_dir` in [`HELD_BY_THIS_PROCESS`].
fn held_key(vault_dir: &Path) -> PathBuf {
    fs::canonicalize(vault_dir).unwrap_or_else(|_| vault_dir.to_path_buf())
}

fn held_by_this_process(vault_dir: &Path) -> bool {
    let key = held_key(vault_dir);
    HELD_BY_THIS_PROCESS.lock().map(|held| held.contains(&key)).unwrap_or(false)
}

/// The OS file lock on a store's `vault/passphrase-change.lock`, held for the
/// whole change. Dropping it (or the process ending) releases it.
#[derive(Debug)]
pub struct ChangeLock {
    file: fs::File,
    paths: VaultPaths,
    key: PathBuf,
}

impl ChangeLock {
    /// Take the lock of the store at `paths` without waiting. `Ok(None)` when
    /// another process (or another handle of this one) holds it: a change is
    /// running. The store's `vault/` directory must exist.
    pub fn try_acquire(paths: &VaultPaths) -> Result<Option<Self>> {
        let file = open_lock_file(paths)?;
        // `std::fs::File` locks are advisory `flock` locks on Unix and
        // `LockFileEx` on Windows, the same kind the store's other lock
        // files use, so they exclude each other across processes.
        match file.try_lock() {
            Ok(()) => Ok(Some(Self::held(file, paths))),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(error)) => Err(VaultError::io(lock_path(paths), error)),
        }
    }

    /// Take the lock of the store at `paths`, waiting while a change holds it.
    fn acquire(paths: &VaultPaths) -> Result<Self> {
        let file = open_lock_file(paths)?;
        file.lock().map_err(|e| VaultError::io(lock_path(paths), e))?;
        Ok(Self::held(file, paths))
    }

    fn held(file: fs::File, paths: &VaultPaths) -> Self {
        let key = held_key(&paths.vault_dir());
        if let Ok(mut held) = HELD_BY_THIS_PROCESS.lock() {
            held.insert(key.clone());
        }
        Self {
            file,
            paths: paths.clone(),
            key,
        }
    }

    /// Finish or roll back a change an earlier process left (see the module
    /// documentation), under this lock.
    pub fn recover(&self) -> Result<Recovery> {
        let journal_path = self.journal_path();
        let bytes = match fs::read(&journal_path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // A journal write that never reached its rename leaves only
                // the temporary file; nothing else was written yet.
                remove_if_exists(&self.journal_temp_path())?;
                return Ok(Recovery::Nothing);
            }
            Err(e) => return Err(VaultError::io(&journal_path, e)),
        };
        let journal: Journal = serde_json::from_slice(&bytes)?;
        if journal.version != JOURNAL_VERSION {
            return Err(VaultError::Malformed(
                "unsupported passphrase-change journal version",
            ));
        }
        let items = journal
            .items
            .iter()
            .map(|relative| self.item_path(relative))
            .collect::<Result<Vec<_>>>()?;
        match journal.state {
            JournalState::Prepared => {
                roll_back(&items)?;
                self.remove_journal()?;
                Ok(Recovery::RolledBack)
            }
            JournalState::Committed => {
                finish(&items)?;
                self.remove_journal()?;
                Ok(Recovery::Finished)
            }
        }
    }

    /// Replace every item with its new content, all or nothing (steps 2-6 of
    /// the module documentation). Call it with the lock held since step 1,
    /// after [`Self::recover`].
    ///
    /// `hook` is called at each [`ChangeStage`] after [`ChangeStage::Locked`];
    /// an error it returns is treated as a failure at that point. Production
    /// passes a hook that does nothing; the tests interrupt the change with it.
    ///
    /// A failure before the commit is rolled back here ([`ChangeFailed`]); a
    /// failure after it is reported in [`Committed::cleanup_warning`].
    pub fn commit(
        &self,
        items: Vec<StagedItem>,
        hook: &mut dyn FnMut(ChangeStage) -> std::io::Result<()>,
    ) -> std::result::Result<Committed, ChangeFailed> {
        let relative = match self.relative_paths(&items) {
            Ok(relative) => relative,
            Err(error) => {
                return Err(ChangeFailed {
                    error: error.to_string(),
                    rollback: Ok(()),
                });
            }
        };
        let paths: Vec<PathBuf> = items.iter().map(|item| item.path.clone()).collect();
        // The rollback renames an item's `.passphrase-old` back over the
        // item. One this change did not write (no journal names it, so no
        // recovery removed it) would then replace the item with whatever it
        // holds, so its presence refuses the change before anything is
        // written.
        for path in &paths {
            let replaced = with_suffix(path, REPLACED_SUFFIX);
            let present = match exists(&replaced) {
                Ok(present) => present,
                Err(error) => {
                    return Err(ChangeFailed {
                        error: error.to_string(),
                        rollback: Ok(()),
                    });
                }
            };
            if present {
                return Err(ChangeFailed {
                    error: format!(
                        "{} is left from an earlier change and no journal names it; nothing was \
                         written",
                        replaced.display()
                    ),
                    rollback: Ok(()),
                });
            }
        }
        if let Err(error) = self.stage_and_swap(&items, &relative, hook) {
            return self.settle_failed_change(&paths, error);
        }

        // Step 6: clean-up. The change has taken effect.
        let cleanup = hook(ChangeStage::Committed)
            .map_err(|e| format!("interrupted after the commit: {e}"))
            .and_then(|()| finish(&paths).map_err(|e| e.to_string()))
            .and_then(|()| self.remove_journal().map_err(|e| e.to_string()));
        Ok(Committed {
            cleanup_warning: cleanup.err(),
        })
    }

    /// Undo or complete a change of `paths` whose steps 2-5 failed with
    /// `error`, following the journal on disk. Usually it is `prepared` and
    /// the change is rolled back ([`ChangeFailed`]). It is `committed` when
    /// the commit's own journal write renamed the journal into place and then
    /// failed to flush the directory: the change has then taken effect for
    /// every later reader, which would finish it, so it is finished here too
    /// ([`Committed`] with a warning). Rolling back under a `committed`
    /// journal would be unsafe: interrupted part way, the next reader would
    /// finish it and leave some items under the old passphrase and the others
    /// under the new one.
    fn settle_failed_change(
        &self,
        paths: &[PathBuf],
        error: String,
    ) -> std::result::Result<Committed, ChangeFailed> {
        if matches!(self.journal_state(), Ok(Some(JournalState::Committed))) {
            let cleanup = finish(paths)
                .and_then(|()| self.remove_journal())
                .map_err(|e| format!("; removing the old wrappings failed too ({e})"))
                .err()
                .unwrap_or_default();
            return Ok(Committed {
                cleanup_warning: Some(format!(
                    "the commit was recorded and then failed ({error}){cleanup}"
                )),
            });
        }
        let rollback = roll_back(paths)
            .and_then(|()| self.remove_journal())
            .and_then(|()| remove_if_exists(&self.journal_temp_path()))
            .map_err(|e| e.to_string());
        Err(ChangeFailed { error, rollback })
    }

    /// The state of the journal on disk, `None` when there is none.
    fn journal_state(&self) -> Result<Option<JournalState>> {
        let journal_path = self.journal_path();
        let bytes = match fs::read(&journal_path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(VaultError::io(&journal_path, e)),
        };
        let journal: Journal = serde_json::from_slice(&bytes)?;
        Ok(Some(journal.state))
    }

    /// Steps 2-5. An `Err` is the message of the failure; the journal on
    /// disk says whether it came before the commit
    /// ([`Self::settle_failed_change`]).
    fn stage_and_swap(
        &self,
        items: &[StagedItem],
        relative: &[String],
        hook: &mut dyn FnMut(ChangeStage) -> std::io::Result<()>,
    ) -> std::result::Result<(), String> {
        let interrupted = |stage: ChangeStage, e: std::io::Error| {
            format!("interrupted at stage {}: {e}", stage.name())
        };
        // Step 2.
        self.write_journal(JournalState::Prepared, relative)
            .map_err(|e| e.to_string())?;
        hook(ChangeStage::Prepared).map_err(|e| interrupted(ChangeStage::Prepared, e))?;

        // Step 3.
        for (index, item) in items.iter().enumerate() {
            let staged = with_suffix(&item.path, STAGED_SUFFIX);
            write_new_private(&staged, &item.contents).map_err(|e| e.to_string())?;
            if index == 0 {
                hook(ChangeStage::Staging).map_err(|e| interrupted(ChangeStage::Staging, e))?;
            }
        }

        // Step 4.
        for (index, item) in items.iter().enumerate() {
            let replaced = with_suffix(&item.path, REPLACED_SUFFIX);
            fs::rename(&item.path, &replaced)
                .map_err(|e| VaultError::io(&item.path, e).to_string())?;
            if index == 0 {
                hook(ChangeStage::Renaming).map_err(|e| interrupted(ChangeStage::Renaming, e))?;
            }
            let staged = with_suffix(&item.path, STAGED_SUFFIX);
            fs::rename(&staged, &item.path).map_err(|e| VaultError::io(&staged, e).to_string())?;
        }
        sync_parent_dirs(items.iter().map(|item| item.path.as_path()))
            .map_err(|e| e.to_string())?;

        // Step 5: the commit.
        self.write_journal(JournalState::Committed, relative).map_err(|e| e.to_string())
    }

    /// Each item's path relative to the credentials directory, refusing one
    /// outside it, one named twice, and a path the journal could not carry.
    fn relative_paths(&self, items: &[StagedItem]) -> Result<Vec<String>> {
        let root = self.paths.credentials_dir();
        let mut seen = BTreeSet::new();
        let mut relative = Vec::with_capacity(items.len());
        for item in items {
            let rel = item
                .path
                .strip_prefix(root)
                .map_err(|_| VaultError::Malformed("a re-wrapped file is outside the store"))?;
            if !is_plain_relative(rel) {
                return Err(VaultError::Malformed(
                    "a re-wrapped file's path is not a plain relative path",
                ));
            }
            let text = rel
                .to_str()
                .ok_or(VaultError::Malformed(
                    "a re-wrapped file's path is not UTF-8",
                ))?
                .replace('\\', "/");
            if !seen.insert(text.clone()) {
                return Err(VaultError::Malformed("a re-wrapped file is listed twice"));
            }
            relative.push(text);
        }
        Ok(relative)
    }

    /// The absolute path of a journal item, refusing anything but a plain
    /// relative path below the credentials directory (a damaged journal must
    /// not make the recovery rename or remove files elsewhere).
    fn item_path(&self, relative: &str) -> Result<PathBuf> {
        let rel = Path::new(relative);
        if relative.is_empty() || !is_plain_relative(rel) {
            return Err(VaultError::Malformed(
                "the passphrase-change journal names a path outside the store",
            ));
        }
        Ok(self.paths.credentials_dir().join(rel))
    }

    fn journal_path(&self) -> PathBuf {
        self.paths.vault_dir().join(JOURNAL_FILE)
    }

    fn journal_temp_path(&self) -> PathBuf {
        self.paths.vault_dir().join(JOURNAL_TEMP_FILE)
    }

    /// Write the journal atomically: a temporary file, flushed, renamed over
    /// the journal, and the directory flushed.
    fn write_journal(&self, state: JournalState, items: &[String]) -> Result<()> {
        let journal = Journal {
            version: JOURNAL_VERSION,
            state,
            items: items.to_vec(),
        };
        let json = serde_json::to_vec_pretty(&journal)?;
        let temp = self.journal_temp_path();
        remove_if_exists(&temp)?;
        write_new_private(&temp, &json)?;
        let journal_path = self.journal_path();
        fs::rename(&temp, &journal_path).map_err(|e| VaultError::io(&journal_path, e))?;
        sync_dir(&self.paths.vault_dir())
    }

    /// Remove the journal and flush the directory.
    fn remove_journal(&self) -> Result<()> {
        remove_if_exists(&self.journal_path())?;
        sync_dir(&self.paths.vault_dir())
    }
}

impl Drop for ChangeLock {
    fn drop(&mut self) {
        if let Ok(mut held) = HELD_BY_THIS_PROCESS.lock() {
            held.remove(&self.key);
        }
        // Closing the descriptor releases the lock too; unlock explicitly
        // so the release does not wait for the handle to be dropped.
        let _ = self.file.unlock();
    }
}

/// Finish or roll back a passphrase change that a process interrupted, before
/// this process reads the store at `credentials_dir` (see the module
/// documentation). One `lstat` when there is no journal. When there is one,
/// waits for the lock, so a change that is still running completes first.
pub fn recover_interrupted_change(credentials_dir: &Path) -> Result<Recovery> {
    let paths = VaultPaths::new(credentials_dir);
    let journal = paths.vault_dir().join(JOURNAL_FILE);
    match fs::symlink_metadata(&journal) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Recovery::Nothing),
        Err(e) => return Err(VaultError::io(&journal, e)),
    }
    if held_by_this_process(&paths.vault_dir()) {
        return Ok(Recovery::Nothing);
    }
    let lock = ChangeLock::acquire(&paths)?;
    lock.recover()
}

/// Roll back a `prepared` change of `items`: each `.passphrase-old` renamed
/// back over its item, every `.passphrase-new` removed, the directories
/// flushed. Safe to repeat.
fn roll_back(items: &[PathBuf]) -> Result<()> {
    for item in items {
        let replaced = with_suffix(item, REPLACED_SUFFIX);
        if exists(&replaced)? {
            fs::rename(&replaced, item).map_err(|e| VaultError::io(item, e))?;
        }
        remove_if_exists(&with_suffix(item, STAGED_SUFFIX))?;
    }
    sync_parent_dirs(items.iter().map(PathBuf::as_path))
}

/// Finish a `committed` change of `items`: the remaining `.passphrase-old`
/// and `.passphrase-new` files removed, the directories flushed. Safe to
/// repeat.
fn finish(items: &[PathBuf]) -> Result<()> {
    for item in items {
        remove_if_exists(&with_suffix(item, REPLACED_SUFFIX))?;
        remove_if_exists(&with_suffix(item, STAGED_SUFFIX))?;
    }
    sync_parent_dirs(items.iter().map(PathBuf::as_path))
}

fn lock_path(paths: &VaultPaths) -> PathBuf {
    paths.vault_dir().join(LOCK_FILE)
}

/// Open (creating it, owner-only) the lock file. Anything but a regular file
/// there (a symlink, a directory) is refused.
fn open_lock_file(paths: &VaultPaths) -> Result<fs::File> {
    let path = lock_path(paths);
    let not_a_file = || {
        VaultError::io(
            &path,
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"),
        )
    };
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.file_type().is_file() => return Err(not_a_file()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(VaultError::io(&path, e)),
    }
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(&path).map_err(|e| VaultError::io(&path, e))?;
    if !file.metadata().map_err(|e| VaultError::io(&path, e))?.is_file() {
        return Err(not_a_file());
    }
    Ok(file)
}

/// `path` with `suffix` appended to its file name.
pub fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// Whether `path` has only normal components (no root, `..`, `.` or prefix).
fn is_plain_relative(path: &Path) -> bool {
    path.components().all(|c| matches!(c, Component::Normal(_)))
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(VaultError::io(path, e)),
    }
}

fn remove_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(VaultError::io(path, e)),
    }
}

/// Write `data` to a file that must not exist yet, owner-only (0600) from its
/// creation, and flush it.
fn write_new_private(path: &Path, data: &[u8]) -> Result<()> {
    // A leftover regular file from an earlier run is replaced; a symlink or
    // anything else at the path is refused by `create_new`.
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => remove_if_exists(path)?,
        _ => {}
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| VaultError::io(path, e))?;
    file.write_all(data).map_err(|e| VaultError::io(path, e))?;
    file.sync_all().map_err(|e| VaultError::io(path, e))
}

/// Flush each distinct parent directory of `paths`, so the renames in it are
/// durable.
fn sync_parent_dirs<'a>(paths: impl Iterator<Item = &'a Path>) -> Result<()> {
    let dirs: BTreeSet<&Path> = paths.filter_map(Path::parent).collect();
    for dir in dirs {
        sync_dir(dir)?;
    }
    Ok(())
}

/// Flush a directory (its entries: the renames and removals in it). Windows
/// has no directory handle to flush; its renames are journaled by NTFS.
fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let handle = fs::File::open(dir).map_err(|e| VaultError::io(dir, e))?;
        handle.sync_all().map_err(|e| VaultError::io(dir, e))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store directory with a `vault/` and three items with old contents.
    struct Fixture {
        _dir: tempfile::TempDir,
        paths: VaultPaths,
        items: Vec<PathBuf>,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let paths = VaultPaths::new(dir.path().join("credentials"));
            fs::create_dir_all(paths.vault_dir()).expect("vault dir");
            let factor_dir = paths.credentials_dir().join("keys/alice/two-factor");
            fs::create_dir_all(&factor_dir).expect("factor dir");
            let items = vec![
                paths.umk_file(),
                paths.this_device_file(),
                factor_dir.join("totp.enc"),
            ];
            for item in &items {
                fs::write(item, old_contents(item)).expect("write item");
            }
            Self {
                _dir: dir,
                paths,
                items,
            }
        }

        fn staged(&self) -> Vec<StagedItem> {
            self.items
                .iter()
                .map(|path| StagedItem {
                    path: path.clone(),
                    contents: Zeroizing::new(new_contents(path)),
                })
                .collect()
        }

        fn lock(&self) -> ChangeLock {
            ChangeLock::try_acquire(&self.paths).expect("lock").expect("not held")
        }

        fn assert_all(&self, contents: fn(&Path) -> Vec<u8>) {
            for item in &self.items {
                assert_eq!(
                    fs::read(item).expect("read item"),
                    contents(item),
                    "{item:?}"
                );
            }
        }

        /// No `.passphrase-*` file and no journal is left.
        fn assert_clean(&self) {
            for item in &self.items {
                for suffix in [STAGED_SUFFIX, REPLACED_SUFFIX] {
                    let path = with_suffix(item, suffix);
                    assert!(!path.exists(), "{path:?} is left");
                }
            }
            assert!(!self.paths.vault_dir().join(JOURNAL_FILE).exists());
            assert!(!self.paths.vault_dir().join(JOURNAL_TEMP_FILE).exists());
        }
    }

    fn old_contents(path: &Path) -> Vec<u8> {
        format!("old {}", path.display()).into_bytes()
    }

    fn new_contents(path: &Path) -> Vec<u8> {
        format!("new {}", path.display()).into_bytes()
    }

    fn no_hook(_: ChangeStage) -> std::io::Result<()> {
        Ok(())
    }

    #[test]
    fn a_change_replaces_every_item_and_leaves_nothing_behind() {
        let fixture = Fixture::new();
        let lock = fixture.lock();
        let committed = lock.commit(fixture.staged(), &mut no_hook).expect("commit");
        assert!(committed.cleanup_warning.is_none());
        fixture.assert_all(new_contents);
        fixture.assert_clean();
    }

    /// A failure injected at each stage before the commit is rolled back by
    /// the change itself: every item is byte for byte as before.
    #[test]
    fn a_failure_before_the_commit_is_rolled_back() {
        for stage in [
            ChangeStage::Prepared,
            ChangeStage::Staging,
            ChangeStage::Renaming,
        ] {
            let fixture = Fixture::new();
            let lock = fixture.lock();
            let mut hook = |at: ChangeStage| {
                if at == stage {
                    Err(std::io::Error::other("injected"))
                } else {
                    Ok(())
                }
            };
            let failed = lock.commit(fixture.staged(), &mut hook).expect_err("fails");
            assert!(failed.rollback.is_ok(), "{stage:?}: {failed}");
            assert!(failed.error.contains(stage.name()), "{stage:?}: {failed}");
            fixture.assert_all(old_contents);
            fixture.assert_clean();
        }
    }

    /// A `.passphrase-old` beside an item that no journal names (not left by
    /// a change this module ran: a recovery would have removed it) refuses
    /// the change before anything is written. Otherwise a failure before the
    /// commit, injected here at `prepared`, would roll that file back over
    /// the item and lose the item's only copy.
    #[test]
    fn a_stray_passphrase_old_file_refuses_the_change_before_anything_is_written() {
        let fixture = Fixture::new();
        let stray = with_suffix(&fixture.items[0], REPLACED_SUFFIX);
        fs::write(&stray, b"not this item").expect("write the stray file");
        let lock = fixture.lock();
        let mut hook = |at: ChangeStage| {
            if at == ChangeStage::Prepared {
                Err(std::io::Error::other("injected"))
            } else {
                Ok(())
            }
        };
        let failed = lock.commit(fixture.staged(), &mut hook).expect_err("refused");
        assert!(failed.rollback.is_ok(), "{failed}");
        assert!(
            failed.error.contains("left from an earlier change"),
            "{failed}"
        );
        fixture.assert_all(old_contents);
        assert_eq!(fs::read(&stray).expect("read"), b"not this item");
        assert!(!fixture.paths.vault_dir().join(JOURNAL_FILE).exists());
    }

    /// A failure reported after the `committed` journal reached the disk (its
    /// rename succeeded and the directory flush failed) finishes the change
    /// instead of rolling it back: the items keep their new contents and
    /// nothing is left, as a later reader would have finished it.
    #[test]
    fn a_failure_after_the_committed_journal_is_written_finishes_the_change() {
        let fixture = Fixture::new();
        let staged = fixture.staged();
        let paths = fixture.paths.clone();
        // Bring the store to the state right after step 5: the journal says
        // `committed`, the items hold the new contents, the `.passphrase-old`
        // files are still there.
        let outcome = std::thread::spawn(move || {
            let lock = ChangeLock::try_acquire(&paths).expect("lock").expect("free");
            let mut hook = |at: ChangeStage| {
                if at == ChangeStage::Committed {
                    panic!("stopped after the commit");
                }
                Ok(())
            };
            let _ = lock.commit(staged, &mut hook);
        })
        .join();
        assert!(outcome.is_err());
        assert!(with_suffix(&fixture.items[0], REPLACED_SUFFIX).exists());

        let lock = fixture.lock();
        let committed = lock
            .settle_failed_change(&fixture.items, "flush the directory: EIO".to_string())
            .expect("the change is finished, not rolled back");
        let warning = committed.cleanup_warning.expect("a warning");
        assert!(warning.contains("EIO"), "{warning}");
        fixture.assert_all(new_contents);
        fixture.assert_clean();
    }

    /// A failure after the commit is a warning: the items hold the new
    /// contents, and the next reader removes what is left.
    #[test]
    fn a_failure_after_the_commit_is_finished_by_the_next_reader() {
        let fixture = Fixture::new();
        let lock = fixture.lock();
        let mut hook = |at: ChangeStage| {
            if at == ChangeStage::Committed {
                Err(std::io::Error::other("injected"))
            } else {
                Ok(())
            }
        };
        let committed = lock.commit(fixture.staged(), &mut hook).expect("commit");
        assert!(committed.cleanup_warning.is_some());
        fixture.assert_all(new_contents);
        assert!(with_suffix(&fixture.items[0], REPLACED_SUFFIX).exists());
        drop(lock);

        assert_eq!(
            recover_interrupted_change(fixture.paths.credentials_dir()).expect("recover"),
            Recovery::Finished
        );
        fixture.assert_all(new_contents);
        fixture.assert_clean();
    }

    /// A process that stops at each stage (the lock released, as when it is
    /// killed) leaves a journal; the next reader rolls back before the commit
    /// and finishes after it. The hook "kills" the change by leaking the
    /// lock's effects: the test drops the lock and forgets the rollback by
    /// panicking out of the hook inside `catch_unwind`.
    #[test]
    fn a_change_stopped_at_any_stage_is_recovered_by_the_next_reader() {
        for stage in [
            ChangeStage::Prepared,
            ChangeStage::Staging,
            ChangeStage::Renaming,
            ChangeStage::Committed,
        ] {
            let fixture = Fixture::new();
            let staged = fixture.staged();
            let paths = fixture.paths.clone();
            // The change thread stops dead at `stage`: it panics out of the
            // hook, so neither the rollback nor the clean-up runs, as when the
            // process is killed there.
            let outcome = std::thread::spawn(move || {
                let lock = ChangeLock::try_acquire(&paths).expect("lock").expect("free");
                let mut hook = |at: ChangeStage| {
                    if at == stage {
                        panic!("stopped at {}", stage.name());
                    }
                    Ok(())
                };
                let _ = lock.commit(staged, &mut hook);
            })
            .join();
            assert!(outcome.is_err(), "the change stopped at {stage:?}");
            assert!(
                fixture.paths.vault_dir().join(JOURNAL_FILE).exists(),
                "{stage:?}: the journal is left"
            );

            let expected = if stage == ChangeStage::Committed {
                Recovery::Finished
            } else {
                Recovery::RolledBack
            };
            assert_eq!(
                recover_interrupted_change(fixture.paths.credentials_dir()).expect("recover"),
                expected,
                "{stage:?}"
            );
            if stage == ChangeStage::Committed {
                fixture.assert_all(new_contents);
            } else {
                fixture.assert_all(old_contents);
            }
            fixture.assert_clean();
            // A second recovery finds nothing.
            assert_eq!(
                recover_interrupted_change(fixture.paths.credentials_dir()).expect("recover"),
                Recovery::Nothing
            );
        }
    }

    /// A recovery interrupted itself (some `.passphrase-old` already renamed
    /// back) completes when it is repeated.
    #[test]
    fn a_recovery_is_safe_to_repeat() {
        let fixture = Fixture::new();
        let staged = fixture.staged();
        let paths = fixture.paths.clone();
        let _ = std::thread::spawn(move || {
            let lock = ChangeLock::try_acquire(&paths).expect("lock").expect("free");
            let mut hook = |at: ChangeStage| {
                if at == ChangeStage::Committed {
                    panic!("stopped");
                }
                Ok(())
            };
            let _ = lock.commit(staged, &mut hook);
        })
        .join();
        // Half a "finish": the first old copy is already gone.
        fs::remove_file(with_suffix(&fixture.items[0], REPLACED_SUFFIX)).expect("remove");
        assert_eq!(
            recover_interrupted_change(fixture.paths.credentials_dir()).expect("recover"),
            Recovery::Finished
        );
        fixture.assert_all(new_contents);
        fixture.assert_clean();
    }

    /// A second change of the same store does not get the lock while one is
    /// running, and a reader in the changing process does not undo the
    /// running change. (A reader in another process waits for the lock: the
    /// concurrency test of `crates/ah-cli/tests/credentials_passphrase_change.rs`.)
    #[test]
    fn the_lock_refuses_a_second_change_and_the_changing_process_does_not_recover_itself() {
        let fixture = Fixture::new();
        let (to_main, from_change) = std::sync::mpsc::channel();
        let (to_change, from_main) = std::sync::mpsc::channel::<()>();
        let paths = fixture.paths.clone();
        let staged = fixture.staged();
        let change = std::thread::spawn(move || {
            let lock = ChangeLock::try_acquire(&paths).expect("lock").expect("free");
            let mut hook = |at: ChangeStage| {
                if at == ChangeStage::Prepared {
                    to_main.send(()).expect("signal");
                    from_main.recv().expect("resume");
                }
                Ok(())
            };
            lock.commit(staged, &mut hook).expect("commit");
        });
        from_change.recv().expect("the change reached prepared");

        // The lock is held through another open file description: a second
        // change of the same store is refused. (This thread does not hold it,
        // but the process does; `try_acquire` asks the OS, not the registry.)
        assert!(ChangeLock::try_acquire(&fixture.paths).expect("try").is_none());

        // The reader is in this process, which holds the lock: it skips the
        // recovery rather than undo its own change.
        assert_eq!(
            recover_interrupted_change(fixture.paths.credentials_dir()).expect("skip"),
            Recovery::Nothing
        );
        to_change.send(()).expect("resume");
        change.join().expect("the change completes");
        fixture.assert_all(new_contents);
        fixture.assert_clean();
        assert!(ChangeLock::try_acquire(&fixture.paths).expect("try").is_some());
    }

    /// A journal naming a path outside the store is refused, and nothing is
    /// renamed or removed.
    #[test]
    fn a_journal_naming_a_path_outside_the_store_is_refused() {
        let fixture = Fixture::new();
        let outside = fixture.paths.credentials_dir().parent().expect("parent").join("victim");
        fs::write(with_suffix(&outside, STAGED_SUFFIX), b"keep").expect("write");
        for bad in ["../victim", "/etc/passwd", ""] {
            let journal = Journal {
                version: JOURNAL_VERSION,
                state: JournalState::Committed,
                items: vec![bad.to_string()],
            };
            fs::write(
                fixture.paths.vault_dir().join(JOURNAL_FILE),
                serde_json::to_vec(&journal).expect("json"),
            )
            .expect("write journal");
            assert!(recover_interrupted_change(fixture.paths.credentials_dir()).is_err());
        }
        assert!(with_suffix(&outside, STAGED_SUFFIX).exists());
    }

    /// An item outside the store is refused before anything is written.
    #[test]
    fn an_item_outside_the_store_is_refused_before_anything_is_written() {
        let fixture = Fixture::new();
        let lock = fixture.lock();
        let mut staged = fixture.staged();
        staged.push(StagedItem {
            path: std::env::temp_dir().join("not-in-the-store"),
            contents: Zeroizing::new(b"x".to_vec()),
        });
        let failed = lock.commit(staged, &mut no_hook).expect_err("refused");
        assert!(failed.error.contains("outside the store"), "{failed}");
        fixture.assert_all(old_contents);
        fixture.assert_clean();
    }

    /// The vault's own items through a real change: afterwards the new
    /// passphrase unlocks the vault, opens this device's keypair and the
    /// sealed object; the old one opens neither file; the identity keys, the
    /// Secret Key, the Argon2id cost and the sealed object are unchanged; the
    /// salt is fresh. A wrong current passphrase produces nothing.
    #[test]
    fn the_vault_items_rewrap_to_the_new_passphrase_only() {
        const OLD: &str = "the old passphrase";
        const NEW: &str = "the new passphrase";
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = crate::Vault::open(dir.path());
        vault.create_first_device(OLD, "laptop").expect("create");
        let object_id = vault
            .seal_personal_with_id("cred-alice-claude", b"sealed secret")
            .expect("seal");
        let object_path = vault.paths().object_file(&object_id);
        let object_before = fs::read(&object_path).expect("read object");
        let wrapped_before = vault.read_wrapped().expect("wrapped");
        vault.lock();

        assert!(matches!(
            vault.passphrase_change_items("not the passphrase", NEW),
            Err(VaultError::Crypto(_))
        ));
        assert!(vault.passphrase_opens_store(OLD).expect("check"));
        assert!(!vault.passphrase_opens_store(NEW).expect("check"));

        let items = vault.passphrase_change_items(OLD, NEW).expect("items");
        assert_eq!(items.len(), 2, "umk.json and this-device.json");
        let lock = ChangeLock::try_acquire(vault.paths()).expect("lock").expect("free");
        lock.commit(items, &mut no_hook).expect("commit");
        drop(lock);

        let mut reopened = crate::Vault::open(dir.path());
        assert!(reopened.passphrase_opens_store(NEW).expect("check"));
        assert!(!reopened.passphrase_opens_store(OLD).expect("check"));
        assert!(reopened.opens_as_this_device(NEW).expect("device"));
        assert!(!reopened.opens_as_this_device(OLD).expect("device"));
        assert!(matches!(reopened.unlock(OLD), Err(VaultError::Crypto(_))));
        reopened.unlock(NEW).expect("the new passphrase unlocks");
        assert_eq!(
            reopened.open_object(&object_id).expect("open the sealed object"),
            b"sealed secret"
        );
        assert_eq!(fs::read(&object_path).expect("read object"), object_before);

        let wrapped_after = reopened.read_wrapped().expect("wrapped");
        assert_eq!(wrapped_after.ed25519_public, wrapped_before.ed25519_public);
        assert_eq!(wrapped_after.x25519_public, wrapped_before.x25519_public);
        assert_eq!(wrapped_after.secret_key, wrapped_before.secret_key);
        assert_eq!(wrapped_after.kdf.memory_kib, wrapped_before.kdf.memory_kib);
        assert_eq!(wrapped_after.kdf.iterations, wrapped_before.kdf.iterations);
        assert_eq!(
            wrapped_after.kdf.parallelism,
            wrapped_before.kdf.parallelism
        );
        assert_ne!(
            wrapped_after.kdf.salt, wrapped_before.kdf.salt,
            "a fresh salt"
        );
        assert_eq!(
            wrapped_after.wrapped_ed25519_seed, wrapped_before.wrapped_ed25519_seed,
            "the UMK-wrapped identity keys are kept"
        );
    }

    /// `Vault::open` recovers an interrupted change before anything reads the
    /// store: a change stopped while `umk.json` is renamed aside opens again
    /// with the old passphrase.
    #[test]
    fn opening_the_vault_rolls_back_a_change_stopped_mid_rename() {
        const OLD: &str = "the old passphrase";
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = crate::Vault::open(dir.path());
        vault.create_first_device(OLD, "laptop").expect("create");
        let umk_before = fs::read(vault.paths().umk_file()).expect("umk");
        let items = vault.passphrase_change_items(OLD, "new").expect("items");
        let paths = vault.paths().clone();
        let _ = std::thread::spawn(move || {
            let lock = ChangeLock::try_acquire(&paths).expect("lock").expect("free");
            let mut hook = |at: ChangeStage| {
                if at == ChangeStage::Renaming {
                    panic!("stopped mid-rename");
                }
                Ok(())
            };
            let _ = lock.commit(items, &mut hook);
        })
        .join();
        assert!(
            !vault.paths().umk_file().exists(),
            "umk.json is renamed aside"
        );

        let mut reopened = crate::Vault::open(dir.path());
        assert_eq!(
            fs::read(reopened.paths().umk_file()).expect("umk"),
            umk_before
        );
        reopened.unlock(OLD).expect("the old passphrase still unlocks");
        assert!(!reopened.paths().vault_dir().join(JOURNAL_FILE).exists());
    }

    #[test]
    fn stage_names_round_trip() {
        for stage in ChangeStage::ALL {
            assert_eq!(ChangeStage::parse(stage.name()), Some(stage));
        }
        assert_eq!(ChangeStage::parse("nope"), None);
    }
}
