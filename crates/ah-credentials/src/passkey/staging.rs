// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Staging of passkey key material while the importer runs
//! (`specs/Passkey-Credential-Importer.md` § Source → Staging of key material;
//! decision 7; milestone PCI-M2).
//!
//! - **Preferred: RAM-backed.** On Linux a mounted tmpfs (`/dev/shm`,
//!   `$XDG_RUNTIME_DIR`), confirmed by its `statfs` magic, never by its path
//!   name: a `/dev/shm` that is a plain directory on disk is not a tmpfs. On
//!   macOS, which has no native tmpfs, a RAM disk the operator created and
//!   configured; macOS reports no filesystem magic that proves a RAM disk, so
//!   that candidate is accepted on the operator's word.
//! - **Fallback: on disk, best-effort delete, loud warning.** With no
//!   RAM-backed directory the importer stages on disk, overwrites and deletes
//!   each file at the end of the run, and warns that the delete is best effort.
//!
//! Staged files are mode 0600 inside a fresh 0700 directory, created with
//! `O_EXCL`/`O_NOFOLLOW`, and are deleted on every exit path: the normal end,
//! an error, and a panic ([`with_staging`], and [`StagingArea`]'s `Drop`).
//!
//! The swap probe ([`probe_swap`]) reports whether swap is off or encrypted or
//! the in-memory key buffer is `mlock`-ed, and [`StagingNotices`] collects
//! the warnings so each is printed once per run, together with the
//! backup-agent caveat the spec requires.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// `statfs` `f_type` of a tmpfs (`linux/magic.h`).
pub const TMPFS_MAGIC: i64 = 0x0102_1994;
/// `statfs` `f_type` of a ramfs (`linux/magic.h`); RAM-backed and never swapped.
pub const RAMFS_MAGIC: i64 = 0x8584_58f6;

/// The best-effort warning of the disk fallback (decision 7). `{dir}` is the
/// staging directory.
pub const DISK_FALLBACK_WARNING: &str = "WARNING: no RAM-backed directory (tmpfs or RAM disk) \
     is available, so passkey key material is staged on disk in {dir}. It is overwritten and \
     deleted at the end of this run, but the deletion is BEST EFFORT: the bytes may survive on \
     the disk, in a filesystem journal, in a snapshot or in a backup.";

/// The caveat the spec requires the importer to state once per run.
pub const BACKUP_AGENT_CAVEAT: &str = "note: a RAM-backed staging directory does not stop a \
     backup or sync agent that runs during the import from copying the staged files.";

/// How a staging directory is backed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StagingBacking {
    /// A tmpfs or ramfs, confirmed by `statfs`.
    Tmpfs,
    /// A RAM disk the operator configured (macOS), accepted on their word.
    OperatorRamDisk,
    /// A disk directory: best-effort delete and a loud warning.
    DiskFallback,
}

/// What kind of RAM-backed directory a candidate claims to be.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CandidateKind {
    /// Used only when `statfs` confirms a tmpfs or ramfs.
    MountedTmpfs,
    /// An operator-created RAM disk; there is nothing to confirm it by.
    OperatorRamDisk,
}

/// One directory the chooser may stage in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StagingCandidate {
    /// The directory (the staging directory is created inside it).
    pub path: PathBuf,
    /// What it claims to be.
    pub kind: CandidateKind,
}

/// Why staging failed. Paths and steps only, never staged bytes.
#[derive(Debug, thiserror::Error)]
pub enum StagingError {
    /// The staging directory or a staged file could not be created or written.
    #[error("passkey staging failed to {step} {path}: {source}")]
    Io {
        /// What was being done.
        step: &'static str,
        /// The path.
        path: PathBuf,
        /// The error.
        #[source]
        source: std::io::Error,
    },
    /// A staged file name was not a single plain path component.
    #[error("passkey staging refused the file name {0:?}")]
    BadName(String),
}

/// Chooses where one run stages.
#[derive(Clone, Debug)]
pub struct StagingChooser {
    candidates: Vec<StagingCandidate>,
    fallback_root: PathBuf,
}

impl StagingChooser {
    /// This platform's candidates, in preference order: on Linux `/dev/shm`
    /// and `$XDG_RUNTIME_DIR`; on any platform the operator's configured RAM
    /// disk. `fallback_root` is the disk directory used when none qualifies.
    pub fn platform_default(operator_ram_disk: Option<PathBuf>, fallback_root: PathBuf) -> Self {
        let mut candidates = Vec::new();
        if cfg!(target_os = "linux") {
            candidates.push(StagingCandidate {
                path: PathBuf::from("/dev/shm"),
                kind: CandidateKind::MountedTmpfs,
            });
            if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
                candidates.push(StagingCandidate {
                    path: PathBuf::from(runtime),
                    kind: CandidateKind::MountedTmpfs,
                });
            }
        }
        if let Some(path) = operator_ram_disk {
            candidates.push(StagingCandidate {
                path,
                kind: CandidateKind::OperatorRamDisk,
            });
        }
        Self::with_candidates(candidates, fallback_root)
    }

    /// An explicit candidate list (tests inject an empty one to force the
    /// fallback).
    pub fn with_candidates(candidates: Vec<StagingCandidate>, fallback_root: PathBuf) -> Self {
        Self {
            candidates,
            fallback_root,
        }
    }

    /// The first qualifying candidate, or the disk fallback.
    fn choose(&self) -> (PathBuf, StagingBacking) {
        todo!("PCI-M2: choose a staging root among {:?}", self.candidates)
    }

    /// Create this run's staging directory.
    pub fn open(&self) -> Result<StagingArea, StagingError> {
        todo!("PCI-M2: open a staging area under {:?}", self.choose())
    }
}

/// Whether `path` is on a tmpfs or ramfs, by `statfs`.
pub fn is_ram_backed(path: &Path) -> bool {
    statfs_type(path).is_some_and(|kind| kind == TMPFS_MAGIC || kind == RAMFS_MAGIC)
}

/// The `statfs` `f_type` of `path` (Linux only).
#[cfg(target_os = "linux")]
pub fn statfs_type(path: &Path) -> Option<i64> {
    use std::os::unix::ffi::OsStrExt as _;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is a valid NUL-terminated string and `stat` a
    // writable `statfs` the call fills in.
    let rc = unsafe { libc::statfs(c_path.as_ptr(), &mut stat) };
    #[allow(clippy::unnecessary_cast)] // `f_type`'s width differs by architecture.
    (rc == 0).then_some(stat.f_type as i64)
}

/// The `statfs` `f_type` of `path`: no magic is available off Linux.
#[cfg(not(target_os = "linux"))]
pub fn statfs_type(_path: &Path) -> Option<i64> {
    None
}

/// One run's staging directory. Deleted when finished or dropped.
#[derive(Debug)]
pub struct StagingArea {
    dir: PathBuf,
    backing: StagingBacking,
    files: Vec<PathBuf>,
}

/// What the end of a run did to the staged files.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CleanupReport {
    /// Whether the staging directory and every staged file are gone.
    pub removed: bool,
    /// The backing that was used.
    pub backing: StagingBacking,
}

impl StagingArea {
    /// The staging directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// How it is backed.
    pub fn backing(&self) -> StagingBacking {
        self.backing
    }

    /// The warning this staging owes the operator, if any (the disk
    /// fallback's best-effort warning).
    pub fn warning(&self) -> Option<String> {
        todo!("PCI-M2: the fallback warning for {:?}", self.backing)
    }

    /// Write `bytes` to a new 0600 file `name` in the staging directory.
    pub fn stage(&mut self, name: &str, bytes: &[u8]) -> Result<PathBuf, StagingError> {
        todo!("PCI-M2: stage {name} ({} bytes)", bytes.len())
    }

    /// Delete every staged file and the directory: overwrite then unlink on
    /// the disk fallback.
    pub fn finish(mut self) -> CleanupReport {
        self.cleanup()
    }

    fn cleanup(&mut self) -> CleanupReport {
        todo!("PCI-M2: clean up {:?}", self.dir)
    }
}

impl Drop for StagingArea {
    fn drop(&mut self) {
        // Every exit path, a panic included, deletes what was staged.
        if self.dir.exists() {
            let _ = self.cleanup();
        }
    }
}

/// Run `body` with a fresh staging area and delete it afterwards, whatever
/// `body` returns. Returns the body's result and the cleanup report.
pub fn with_staging<T, E>(
    chooser: &StagingChooser,
    body: impl FnOnce(&mut StagingArea) -> Result<T, E>,
) -> Result<(Result<T, E>, CleanupReport), StagingError> {
    let mut area = chooser.open()?;
    let result = body(&mut area);
    Ok((result, area.finish()))
}

/// What the swap probe could confirm (spec § Source, "Caveats").
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SwapProbe {
    /// `Some(true)` when no swap is active, `Some(false)` when some is, `None`
    /// when it could not be read.
    pub swap_off: Option<bool>,
    /// `Some(true)` when every active swap device is encrypted (dm-crypt) or
    /// RAM-backed (zram), `None` when that could not be decided.
    pub swap_encrypted: Option<bool>,
    /// Whether the in-memory key buffer is locked with `mlock`.
    pub buffer_mlocked: bool,
}

impl SwapProbe {
    /// Whether any of the three protections is confirmed.
    pub fn confirmed(&self) -> bool {
        self.swap_off == Some(true) || self.swap_encrypted == Some(true) || self.buffer_mlocked
    }

    /// The warning when none is confirmed, naming each thing that could not be
    /// confirmed.
    pub fn warning(&self) -> Option<String> {
        todo!("PCI-M2: swap warning for {self:?}")
    }
}

/// Probe swap from the text of `/proc/swaps`, deciding each device's
/// encryption with `device_is_protected` (`None` when unknown).
pub fn probe_swap(
    proc_swaps: Option<&str>,
    device_is_protected: impl Fn(&str) -> Option<bool>,
    buffer_mlocked: bool,
) -> SwapProbe {
    todo!(
        "PCI-M2: probe {:?} {} {buffer_mlocked}",
        proc_swaps.map(str::len),
        device_is_protected("").is_some()
    )
}

/// The run's staging and swap warnings, each printed once.
#[derive(Debug, Default)]
pub struct StagingNotices {
    lines: Vec<String>,
}

impl StagingNotices {
    /// Add `line` unless it was already added.
    pub fn push(&mut self, line: impl Into<String>) {
        let line = line.into();
        if !self.lines.contains(&line) {
            self.lines.push(line);
        }
    }

    /// The notices of one run: the staging warning, the swap warning and the
    /// backup-agent caveat, each once.
    pub fn for_run(area: &StagingArea, swap: &SwapProbe) -> Self {
        let mut notices = Self::default();
        if let Some(line) = area.warning() {
            notices.push(line);
        }
        if let Some(line) = swap.warning() {
            notices.push(line);
        }
        notices.push(BACKUP_AGENT_CAVEAT);
        notices
    }

    /// The lines, in order.
    pub fn lines(&self) -> &[String] {
        &self.lines
    }
}

/// Write `bytes` to a new file at `path`: mode 0600, never following a
/// symlink and never reusing an existing file.
fn create_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sentinel bytes staged by these tests; they must never survive a run.
    const STAGED: &[u8] = b"PCI-M2-STAGING-SENTINEL-0001";

    fn fallback_root() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("pci-fallback")
            .tempdir_in(std::env::temp_dir())
            .expect("fallback root")
    }

    fn files_under(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let Ok(entries) = std::fs::read_dir(dir) else {
            return found;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                found.extend(files_under(&path));
            }
            found.push(path);
        }
        found
    }

    /// PCI-M2: on Linux the chosen staging directory's `statfs` type is
    /// TMPFS_MAGIC, and no staged byte is written under a disk-backed path.
    #[cfg(target_os = "linux")]
    #[test]
    fn pci_staging_uses_tmpfs_when_available() {
        assert!(
            is_ram_backed(Path::new("/dev/shm")),
            "this test needs a tmpfs at /dev/shm (statfs type {:?})",
            statfs_type(Path::new("/dev/shm"))
        );
        let fallback = fallback_root();
        let chooser = StagingChooser::platform_default(None, fallback.path().to_path_buf());
        let mut area = chooser.open().expect("open staging");
        assert_eq!(area.backing(), StagingBacking::Tmpfs);
        assert_eq!(statfs_type(area.dir()), Some(TMPFS_MAGIC));
        assert_eq!(area.warning(), None, "a tmpfs owes no fallback warning");

        let staged = area.stage("key.bin", STAGED).expect("stage");
        assert!(staged.starts_with(area.dir()));
        assert_eq!(statfs_type(&staged), Some(TMPFS_MAGIC));
        assert!(
            files_under(fallback.path()).is_empty(),
            "nothing was written under the disk fallback"
        );

        // A candidate named like a tmpfs but on disk is not used: the path
        // name proves nothing. Checkable only where the temp dir is itself on
        // disk (on a host whose /tmp is a tmpfs there is no disk dir to hand).
        let disk_dir = fallback.path().join("shm");
        std::fs::create_dir(&disk_dir).expect("disk dir");
        if !is_ram_backed(&disk_dir) {
            let disguised = StagingChooser::with_candidates(
                vec![StagingCandidate {
                    path: disk_dir.clone(),
                    kind: CandidateKind::MountedTmpfs,
                }],
                fallback.path().to_path_buf(),
            );
            assert_eq!(
                disguised.open().expect("open").backing(),
                StagingBacking::DiskFallback
            );
        }
        std::fs::remove_dir(&disk_dir).expect("remove disk dir");

        let report = area.finish();
        assert!(report.removed);
    }

    /// PCI-M2: with no RAM-backed directory offered (the chooser's candidate
    /// list injected empty), staging uses disk, the staged file is gone at the
    /// end of the run, and the run's warning is the best-effort text.
    #[test]
    fn pci_staging_falls_back_to_disk_with_loud_warning() {
        let fallback = fallback_root();
        let chooser = StagingChooser::with_candidates(Vec::new(), fallback.path().to_path_buf());
        let mut area = chooser.open().expect("open staging");
        assert_eq!(area.backing(), StagingBacking::DiskFallback);
        assert!(area.dir().starts_with(fallback.path()));
        let warning = area.warning().expect("the fallback warns");
        assert!(warning.contains("BEST EFFORT"), "{warning}");
        assert!(warning.contains(&area.dir().display().to_string()), "{warning}");

        let staged = area.stage("key.bin", STAGED).expect("stage");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let file_mode = std::fs::metadata(&staged).expect("meta").permissions().mode() & 0o777;
            let dir_mode = std::fs::metadata(area.dir()).expect("meta").permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
            assert_eq!(dir_mode, 0o700);
        }
        let dir = area.dir().to_path_buf();
        let report = area.finish();
        assert_eq!(
            report,
            CleanupReport {
                removed: true,
                backing: StagingBacking::DiskFallback
            }
        );
        assert!(!staged.exists() && !dir.exists());
        assert!(files_under(fallback.path()).is_empty());

        // The run-level notices carry the warning once, and the caveat.
        let mut area = chooser.open().expect("open again");
        let swap = SwapProbe {
            swap_off: Some(true),
            ..SwapProbe::default()
        };
        let notices = StagingNotices::for_run(&area, &swap);
        assert_eq!(
            notices.lines().iter().filter(|line| line.contains("BEST EFFORT")).count(),
            1
        );
        assert!(notices.lines().iter().any(|line| line == BACKUP_AGENT_CAVEAT));
        area.stage("x", b"y").expect("stage");
    }

    /// PCI-M2: a run that fails after staging leaves no staged file behind, on
    /// tmpfs and on the disk fallback, whether it fails by an error or a panic.
    #[test]
    fn pci_staging_deleted_on_error_path() {
        let fallback = fallback_root();
        let mut choosers = vec![StagingChooser::with_candidates(
            Vec::new(),
            fallback.path().to_path_buf(),
        )];
        if cfg!(target_os = "linux") {
            choosers.push(StagingChooser::platform_default(None, fallback.path().to_path_buf()));
        }
        for chooser in &choosers {
            // An error after staging (the vault seal fails, PCI-M4's step).
            let mut staged_at = None;
            let (result, report) = with_staging(chooser, |area| -> Result<(), &str> {
                staged_at = Some(area.stage("key.bin", STAGED).expect("stage"));
                Err("the vault seal failed")
            })
            .expect("staging opens");
            assert_eq!(result, Err("the vault seal failed"));
            assert!(report.removed, "{:?}", report.backing);
            let staged_at = staged_at.expect("staged");
            assert!(!staged_at.exists() && !staged_at.parent().expect("dir").exists());

            // A panic after staging.
            let mut area = chooser.open().expect("open");
            let staged = area.stage("key.bin", STAGED).expect("stage");
            let dir = area.dir().to_path_buf();
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let _owned = area;
                panic!("the import failed mid-way");
            }));
            assert!(panicked.is_err());
            assert!(!staged.exists() && !dir.exists(), "a panic left {}", dir.display());
        }
        assert!(files_under(fallback.path()).is_empty());
    }

    /// PCI-M2: when the swap probe can confirm neither disabled nor encrypted
    /// swap nor an `mlock`-ed buffer, the run warns once and names what it could
    /// not confirm.
    #[test]
    fn pci_unconfirmed_swap_protection_warns() {
        const SWAPS_HEADER: &str = "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n";
        let one_partition = format!("{SWAPS_HEADER}/dev/sda2 partition 8388604 0 -2\n");

        // Unreadable /proc/swaps, unknown device, no mlock: nothing confirmed.
        for probe in [
            probe_swap(None, |_| None, false),
            probe_swap(Some(&one_partition), |_| None, false),
            probe_swap(Some(&one_partition), |_| Some(false), false),
        ] {
            assert!(!probe.confirmed(), "{probe:?}");
            let warning = probe.warning().expect("warns");
            for named in ["swap", "encrypted", "mlock"] {
                assert!(warning.contains(named), "{warning} does not name {named}");
            }
            // Printed once per run, however often it is added.
            let mut notices = StagingNotices::default();
            notices.push(warning.clone());
            notices.push(warning.clone());
            assert_eq!(notices.lines().iter().filter(|l| **l == warning).count(), 1);
        }

        // Each protection alone is enough, and then there is no warning.
        let off = probe_swap(Some(SWAPS_HEADER), |_| None, false);
        assert_eq!(off.swap_off, Some(true));
        assert_eq!(off.warning(), None);
        let encrypted = probe_swap(Some(&one_partition), |device| Some(device == "/dev/sda2"), false);
        assert_eq!(encrypted.swap_off, Some(false));
        assert_eq!(encrypted.swap_encrypted, Some(true));
        assert_eq!(encrypted.warning(), None);
        let locked = probe_swap(Some(&one_partition), |_| None, true);
        assert_eq!(locked.warning(), None);

        // One unencrypted device among encrypted ones is not encrypted swap.
        let two = format!("{one_partition}/dev/dm-1 partition 8388604 0 -3\n");
        let mixed = probe_swap(Some(&two), |device| Some(device == "/dev/dm-1"), false);
        assert_eq!(mixed.swap_encrypted, Some(false));
        assert!(mixed.warning().is_some());
    }
}
