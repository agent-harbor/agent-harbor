// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Private, bounded file writer used by the public logging initializers.

use crate::{LogFormat, report_stderr};
use anyhow::{Context, bail};
use fs2::FileExt;
use serde_json::json;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Default maximum size of each active or newly rotated log file: 10 MiB.
pub const DEFAULT_MAX_LOG_FILE_SIZE_BYTES: u64 = 10 * 1024 * 1024;

/// Default number of log files retained, including the active file.
pub const DEFAULT_RETAINED_LOG_FILES: usize = 5;

const MAX_RETAINED_LOG_FILES: usize = 1_000;

/// The environment variable overriding [`DEFAULT_MAX_LOG_FILE_SIZE_BYTES`]
/// for [`FileLoggingConfig::from_env`]: a size in bytes, greater than zero.
pub const MAX_FILE_SIZE_ENV: &str = "AH_LOG_MAX_FILE_SIZE_BYTES";

/// The environment variable overriding [`DEFAULT_RETAINED_LOG_FILES`] for
/// [`FileLoggingConfig::from_env`]: the number of files kept, the active one
/// included, from 2 to 1000.
pub const RETAINED_FILES_ENV: &str = "AH_LOG_RETAINED_FILES";

/// Attempts allowed for a create-or-open that loses Darwin's `O_CREAT`
/// lookup/create race. See the retry in
/// [`ManagedDirectory::open_private_regular`] for why this is needed and why a
/// durable `ENOENT` still reaches the caller.
#[cfg(unix)]
const CREATE_RACE_MAX_ATTEMPTS: u32 = 16;

/// Size and retention policy for file-backed logging.
///
/// Retained files use deterministic names: the active path has no suffix,
/// `.1` is the newest rotation, and the highest suffix is the oldest. A
/// pre-existing oversized active file is preserved as `.1`; size enforcement
/// applies to subsequent writes without truncating that existing content. A
/// single formatted event larger than the limit is replaced with a bounded
/// marker and reported to stderr rather than split across files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileLoggingConfig {
    /// Strict byte limit for newly written active and rotated files.
    pub max_file_size_bytes: u64,
    /// Total retained file count, including the active file.
    pub retained_files: usize,
}

impl Default for FileLoggingConfig {
    fn default() -> Self {
        Self {
            max_file_size_bytes: DEFAULT_MAX_LOG_FILE_SIZE_BYTES,
            retained_files: DEFAULT_RETAINED_LOG_FILES,
        }
    }
}

impl FileLoggingConfig {
    /// The default policy with [`MAX_FILE_SIZE_ENV`] and
    /// [`RETAINED_FILES_ENV`] applied where set. A value that is not a number
    /// or is out of range is reported on stderr and its default kept, so a
    /// mistyped setting never stops a service from logging.
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub(crate) fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let mut config = Self::default();
        if let Some(value) = lookup(MAX_FILE_SIZE_ENV) {
            match value.trim().parse::<u64>() {
                Ok(size) if size > 0 => config.max_file_size_bytes = size,
                _ => report_stderr(format_args!(
                    "ignoring {MAX_FILE_SIZE_ENV}={value:?}: not a size in bytes greater than zero; \
                     keeping {DEFAULT_MAX_LOG_FILE_SIZE_BYTES}"
                )),
            }
        }
        if let Some(value) = lookup(RETAINED_FILES_ENV) {
            match value.trim().parse::<usize>() {
                Ok(count) if (2..=MAX_RETAINED_LOG_FILES).contains(&count) => {
                    config.retained_files = count;
                }
                _ => report_stderr(format_args!(
                    "ignoring {RETAINED_FILES_ENV}={value:?}: not a file count from 2 to \
                     {MAX_RETAINED_LOG_FILES}; keeping {DEFAULT_RETAINED_LOG_FILES}"
                )),
            }
        }
        config
    }

    pub(crate) fn validate(self) -> anyhow::Result<Self> {
        if self.max_file_size_bytes == 0 {
            bail!("file logging max_file_size_bytes must be greater than zero");
        }
        if !(2..=MAX_RETAINED_LOG_FILES).contains(&self.retained_files) {
            bail!("file logging retained_files must be between 2 and {MAX_RETAINED_LOG_FILES}");
        }
        Ok(self)
    }
}

/// A writer that reports runtime failures because tracing-appender otherwise
/// has no public runtime I/O error channel.
pub(crate) struct SecureFileWriter {
    path: PathBuf,
    backend: FileBackend,
    format: LogFormat,
    error_reported: bool,
    oversized_record_reported: bool,
}

enum FileBackend {
    Managed(ManagedLog),
    Special(File),
}

struct ManagedLog {
    directory: ManagedDirectory,
    file_name: OsString,
    lock_name: OsString,
    lock_file: File,
    config: FileLoggingConfig,
}

struct ManagedDirectory {
    path: PathBuf,
    #[cfg(unix)]
    anchor: File,
    #[cfg(unix)]
    components: Vec<OsString>,
    #[cfg(unix)]
    descriptor: File,
}

// `CharacterDevice` is a Unix character device (`/dev/null`, a terminal) or,
// on Windows, the Win32 null device `NUL`: a sink that is written to as is,
// never rotated or locked.
enum EntryKind {
    Missing,
    Regular,
    CharacterDevice,
    Symlink,
    Other,
}

impl SecureFileWriter {
    pub(crate) fn new(
        path: &Path,
        config: FileLoggingConfig,
        format: LogFormat,
    ) -> anyhow::Result<Self> {
        let config = config.validate()?;
        let parent = usable_parent(path)?;
        let directory = ManagedDirectory::open_or_create(parent)
            .with_context(|| format!("opening log directory {}", parent.display()))?;
        let file_name = path
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("log path {} has no filename", path.display()))?
            .to_owned();

        let backend = match directory.entry_kind(&file_name)? {
            EntryKind::Symlink => {
                bail!("refusing symlink log path {}", path.display());
            }
            EntryKind::Regular | EntryKind::Missing => {
                FileBackend::Managed(ManagedLog::new(path, directory, file_name, config)?)
            }
            EntryKind::CharacterDevice => FileBackend::Special(
                directory
                    .open_special_sink(&file_name)
                    .with_context(|| format!("opening special log sink {}", path.display()))?,
            ),
            EntryKind::Other => bail!("log path {} is not a regular file", path.display()),
        };

        Ok(Self {
            path: path.to_path_buf(),
            backend,
            format,
            error_reported: false,
            oversized_record_reported: false,
        })
    }

    fn report_oversized_record(&mut self, record_size: usize, max_size: u64) {
        if !self.oversized_record_reported {
            report_stderr(format_args!(
                "ah-logging: omitted oversized log record for {}: {record_size} bytes exceeds \
                 {max_size}-byte limit",
                self.path.display()
            ));
            self.oversized_record_reported = true;
        }
    }

    fn report_result<T>(&mut self, result: io::Result<T>) -> io::Result<T> {
        match result {
            Ok(value) => {
                self.error_reported = false;
                Ok(value)
            }
            Err(error) => {
                if !self.error_reported {
                    report_stderr(format_args!(
                        "ah-logging: file logging failed for {}: {error}",
                        self.path.display()
                    ));
                    self.error_reported = true;
                }
                Err(error)
            }
        }
    }
}

impl Write for SecureFileWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let (result, oversized) = match &mut self.backend {
            FileBackend::Managed(managed) => {
                let max_size = managed.config.max_file_size_bytes;
                let oversized = u64::try_from(buffer.len()).map_or(true, |size| size > max_size);
                let result = if oversized {
                    oversized_record_marker(self.format, buffer.len(), max_size)
                        .as_deref()
                        .map_or(Ok(()), |record| managed.write_record_bounded(record))
                } else {
                    managed.write_record_bounded(buffer)
                };
                (result.map(|()| buffer.len()), oversized.then_some(max_size))
            }
            FileBackend::Special(file) => (file.write(buffer), None),
        };
        if let Some(max_size) = oversized {
            self.report_oversized_record(buffer.len(), max_size);
        }
        self.report_result(result)
    }

    fn flush(&mut self) -> io::Result<()> {
        let result = match &mut self.backend {
            // Managed writes use unbuffered File handles that are closed before
            // releasing the process lock, so there is no retained buffer here.
            FileBackend::Managed(_) => Ok(()),
            FileBackend::Special(file) => file.flush(),
        };
        self.report_result(result)
    }
}

impl ManagedLog {
    fn new(
        path: &Path,
        directory: ManagedDirectory,
        file_name: OsString,
        config: FileLoggingConfig,
    ) -> anyhow::Result<Self> {
        let lock_name = suffixed_name(&file_name, "lock");
        let lock_path = directory.display_path(&lock_name);
        let lock_file = directory
            .open_private_lock(&lock_name)
            .with_context(|| format!("opening log lock {}", lock_path.display()))?;
        let managed = Self {
            directory,
            file_name,
            lock_name,
            lock_file,
            config,
        };
        managed
            .with_exclusive_lock(|| managed.prepare_locked())
            .with_context(|| format!("preparing bounded log {}", path.display()))?;
        Ok(managed)
    }

    fn with_exclusive_lock<T>(&self, operation: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        FileExt::lock_exclusive(&self.lock_file)?;
        // A replaced lock path would let a later process lock a different
        // inode and rotate concurrently. Validate the held descriptor after
        // acquiring the lock so replacement is reported instead.
        let operation_result = self
            .directory
            .validate_directory_identity()
            .and_then(|()| self.directory.validate_file_identity(&self.lock_name, &self.lock_file))
            .and_then(|()| operation());
        let unlock_result = FileExt::unlock(&self.lock_file);
        match operation_result {
            Err(error) => Err(error),
            Ok(value) => unlock_result.map(|()| value),
        }
    }

    fn prepare_locked(&self) -> io::Result<()> {
        self.prune_extra_rotations_locked()?;
        self.harden_retained_files_locked()?;

        let active = self.directory.open_private_regular(&self.file_name, true)?;
        let active_size = active.metadata()?.len();
        drop(active);
        if active_size >= self.config.max_file_size_bytes && active_size != 0 {
            self.rotate_locked()?;
        }
        Ok(())
    }

    /// Append one record, rotating first when it would not fit.
    ///
    /// Runs once per log line on the log-writer thread, so it does only what
    /// one record needs: the lock and directory revalidation of
    /// [`Self::with_exclusive_lock`], and the private open of the active file,
    /// which also repairs the active file's mode. The retention passes
    /// ([`Self::prune_extra_rotations_locked`] and the repair of every
    /// retained rotation) run in [`Self::prepare_locked`] and
    /// [`Self::rotate_locked`] only, the two places the retained set changes
    /// (Logging-Guidelines.md § "File Security and Retention").
    fn write_record_bounded(&self, record: &[u8]) -> io::Result<()> {
        self.with_exclusive_lock(|| {
            let record_size = u64::try_from(record.len()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "log record size exceeds u64")
            })?;
            if record_size > self.config.max_file_size_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "log record exceeds configured file size",
                ));
            }

            let mut active = self.directory.open_private_regular(&self.file_name, true)?;
            let active_size = active.metadata()?.len();
            let must_rotate = active_size >= self.config.max_file_size_bytes
                || (active_size != 0
                    && record_size > self.config.max_file_size_bytes - active_size);
            if must_rotate {
                drop(active);
                self.rotate_locked()?;
                active = self.directory.open_private_regular(&self.file_name, true)?;
            }

            active.write_all(record)?;
            active.flush()?;
            Ok(())
        })
    }

    /// Shift the retained files up by one and start an empty active file.
    ///
    /// Also the retention pass for a long-running writer: it removes
    /// rotations beyond the configured count (another process sharing the
    /// log may retain more), and every file it keeps is opened through
    /// [`ManagedDirectory::open_private_regular`] before and after its rename,
    /// which repairs it to `0600` and refuses a symlinked or multiply linked
    /// one. After a rotation every retained file is therefore hardened.
    fn rotate_locked(&self) -> io::Result<()> {
        self.prune_extra_rotations_locked()?;
        let oldest = rotated_name(&self.file_name, self.config.retained_files - 1);
        self.directory.remove_file_if_present(&oldest)?;

        for index in (1..self.config.retained_files - 1).rev() {
            let source = rotated_name(&self.file_name, index);
            if self.directory.entry_exists(&source)? {
                drop(self.directory.open_private_regular(&source, false)?);
                let destination = rotated_name(&self.file_name, index + 1);
                self.directory.rename(&source, &destination)?;
                drop(self.directory.open_private_regular(&destination, false)?);
            }
        }

        if self.directory.entry_exists(&self.file_name)? {
            drop(self.directory.open_private_regular(&self.file_name, false)?);
            let newest = rotated_name(&self.file_name, 1);
            self.directory.rename(&self.file_name, &newest)?;
            drop(self.directory.open_private_regular(&newest, false)?);
        }
        drop(self.directory.open_private_regular(&self.file_name, true)?);
        Ok(())
    }

    fn harden_retained_files_locked(&self) -> io::Result<()> {
        if self.directory.entry_exists(&self.file_name)? {
            drop(self.directory.open_private_regular(&self.file_name, false)?);
        }
        for index in 1..self.config.retained_files {
            let name = rotated_name(&self.file_name, index);
            if self.directory.entry_exists(&name)? {
                drop(self.directory.open_private_regular(&name, false)?);
            }
        }
        Ok(())
    }

    fn prune_extra_rotations_locked(&self) -> io::Result<()> {
        for entry_name in self.directory.entry_names()? {
            if rotation_index(&entry_name, &self.file_name)
                .is_some_and(|index| index >= self.config.retained_files)
            {
                self.directory.remove_file_if_present(&entry_name)?;
            }
        }
        Ok(())
    }
}

/// Whether `name` is the Win32 null device (`NUL`, in any case).
#[cfg(not(unix))]
fn is_windows_null_device(name: &OsStr) -> bool {
    name.to_str().is_some_and(|name| name.eq_ignore_ascii_case("NUL"))
}

fn usable_parent(path: &Path) -> io::Result<&Path> {
    Ok(path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new(".")))
}

fn oversized_record_marker(
    format: LogFormat,
    record_size: usize,
    max_size: u64,
) -> Option<Vec<u8>> {
    let marker = match format {
        LogFormat::Plaintext => format!(
            "ah-logging: oversized log record omitted (record_bytes={record_size}, \
             max_file_bytes={max_size})\n"
        )
        .into_bytes(),
        LogFormat::Json => {
            let mut marker = serde_json::to_vec(&json!({
                "level": "ERROR",
                "target": "ah_logging",
                "fields": {
                    "message": "oversized log record omitted",
                    "record_bytes": record_size,
                    "max_file_bytes": max_size,
                }
            }))
            .expect("oversized-record marker is statically serializable");
            marker.push(b'\n');
            marker
        }
    };
    (u64::try_from(marker.len()).is_ok_and(|size| size <= max_size)).then_some(marker)
}

fn suffixed_name(name: &OsStr, suffix: &str) -> OsString {
    let mut value: OsString = name.to_owned();
    value.push(".");
    value.push(suffix);
    value
}

fn rotated_name(name: &OsStr, index: usize) -> OsString {
    suffixed_name(name, &index.to_string())
}

fn rotation_index(file_name: &OsStr, base_name: &OsStr) -> Option<usize> {
    let suffix = file_name
        .as_encoded_bytes()
        .strip_prefix(base_name.as_encoded_bytes())?
        .strip_prefix(b".")?;
    if suffix.is_empty() || !suffix.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(suffix).ok()?.parse().ok()
}

impl ManagedDirectory {
    fn display_path(&self, name: &OsStr) -> PathBuf {
        self.path.join(name)
    }

    #[cfg(unix)]
    fn open_or_create(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        use std::path::Component;

        // On macOS, /tmp, /var, and /etc are root symlinks into /private;
        // see `macos_private_spelling` for why they are rewritten rather than
        // followed. Link targets the walk meets get the same rewrite.
        #[cfg(target_os = "macos")]
        let resolved_path = macos_private_spelling(path);
        #[cfg(target_os = "macos")]
        let path = resolved_path.as_deref().unwrap_or(path);

        let anchor_path = walk_start(path);
        let anchor = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(anchor_path)?;
        let mut components = Vec::new();
        for component in path.components() {
            match component {
                Component::RootDir | Component::CurDir => {}
                Component::ParentDir => components.push(OsString::from("..")),
                Component::Normal(name) => components.push(name.to_owned()),
                Component::Prefix(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("unsupported Unix log directory {}", path.display()),
                    ));
                }
            }
        }
        let descriptor = walk_directory(&anchor, anchor_path, &components, true)?;
        let directory = Self {
            path: path.to_path_buf(),
            anchor,
            components,
            descriptor,
        };
        directory.validate_directory_identity()?;
        Ok(directory)
    }

    #[cfg(not(unix))]
    fn open_or_create(path: &Path) -> io::Result<Self> {
        fs::create_dir_all(path)?;
        if !fs::metadata(path)?.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a directory", path.display()),
            ));
        }
        Ok(Self {
            path: path.to_path_buf(),
        })
    }

    #[cfg(unix)]
    fn validate_directory_identity(&self) -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;

        let current = walk_directory(
            &self.anchor,
            walk_start(&self.path),
            &self.components,
            false,
        )?;
        let opened = self.descriptor.metadata()?;
        let current = current.metadata()?;
        if !opened.file_type().is_dir()
            || !current.file_type().is_dir()
            || opened.dev() != current.dev()
            || opened.ino() != current.ino()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("log directory {} was replaced", self.path.display()),
            ));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn validate_directory_identity(&self) -> io::Result<()> {
        if fs::metadata(&self.path)?.file_type().is_dir() {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a directory", self.path.display()),
            ))
        }
    }

    #[cfg(unix)]
    fn entry_kind(&self, name: &OsStr) -> io::Result<EntryKind> {
        use nix::errno::Errno;
        use nix::fcntl::AtFlags;
        use nix::sys::stat::fstatat;

        let metadata = match fstatat(&self.descriptor, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
            Ok(metadata) => metadata,
            Err(Errno::ENOENT) => return Ok(EntryKind::Missing),
            Err(error) => return Err(nix_error(error)),
        };
        Ok(match file_type_of(metadata.st_mode) {
            libc::S_IFREG => EntryKind::Regular,
            libc::S_IFCHR => EntryKind::CharacterDevice,
            libc::S_IFLNK => EntryKind::Symlink,
            _ => EntryKind::Other,
        })
    }

    #[cfg(not(unix))]
    fn entry_kind(&self, name: &OsStr) -> io::Result<EntryKind> {
        // `NUL` names the null device in every directory, and has no file
        // metadata: querying it fails with `ERROR_INVALID_FUNCTION` ("Incorrect
        // function", os error 1). It is the `--log-file` every internal helper
        // (`ah server run-as-user`, `ah server workspace-op`, …) is started
        // with on Windows, as `/dev/null` is on Unix.
        if is_windows_null_device(name) {
            return Ok(EntryKind::CharacterDevice);
        }
        match fs::symlink_metadata(self.display_path(name)) {
            Ok(metadata) if metadata.file_type().is_symlink() => Ok(EntryKind::Symlink),
            Ok(metadata) if metadata.file_type().is_file() => Ok(EntryKind::Regular),
            Ok(_) => Ok(EntryKind::Other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(EntryKind::Missing),
            Err(error) => Err(error),
        }
    }

    #[cfg(unix)]
    fn open_private_regular(&self, name: &OsStr, create: bool) -> io::Result<File> {
        use nix::errno::Errno;
        use nix::fcntl::{OFlag, openat};
        use nix::sys::stat::Mode;

        let mut flags = OFlag::O_WRONLY | OFlag::O_APPEND | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW;
        if create {
            flags |= OFlag::O_CREAT;
        }
        let mut attempt = 0;
        let descriptor = loop {
            attempt += 1;
            match openat(
                &self.descriptor,
                name,
                flags,
                Mode::from_bits_truncate(0o600),
            ) {
                Ok(descriptor) => break descriptor,
                // Darwin's VFS resolves an `O_CREAT` open as a lookup followed
                // by a create, and does not fully close the window between the
                // two: when another process wins the create, the loser's
                // create fails with `EEXIST`, the retried lookup does not yet
                // observe the new entry, and `open` surfaces `ENOENT` for a
                // path that plainly exists. Linux retries internally and never
                // exposes this. Four processes initializing the same log
                // concurrently hit it on most runs, so the sidecar lock — the
                // very thing that serializes the rest of the work — could not
                // be opened at all.
                //
                // The retry is safe because it repeats an idempotent
                // create-or-open against a directory descriptor this type has
                // already validated: the only *durable* `ENOENT` a valid
                // descriptor can produce is an unlinked log directory, and
                // that still surfaces once the attempts are exhausted. The
                // race resolves on the very next attempt (the entry exists by
                // then), so the bound is generous rather than load-bearing.
                Err(Errno::ENOENT) if create && attempt < CREATE_RACE_MAX_ATTEMPTS => continue,
                Err(error) => return Err(nix_error(error)),
            }
        };
        let file = File::from(descriptor);
        let path = self.display_path(name);
        if !file.metadata()?.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is not a regular file", path.display()),
            ));
        }
        self.harden_open_file(name, &file)?;
        Ok(file)
    }

    /// Opens the sidecar lock file that serializes rotation and appends across
    /// processes.
    ///
    /// On Unix this is exactly the private append-only open used for the log
    /// files themselves: `flock(2)`/`fcntl(2)` locking places no requirement on
    /// the descriptor's access mode, so no separate handle shape is needed.
    #[cfg(unix)]
    fn open_private_lock(&self, name: &OsStr) -> io::Result<File> {
        self.open_private_regular(name, true)
    }

    /// Windows counterpart of [`Self::open_private_lock`], which must request
    /// read access that the Unix path does not need.
    ///
    /// `fs2::FileExt::lock_exclusive` is `LockFileEx` on Windows, and
    /// `LockFileEx`/`NtLockFile` validate the handle's granted access mask: the
    /// handle must carry `FILE_READ_DATA` or `FILE_WRITE_DATA`, otherwise the
    /// call fails with `STATUS_ACCESS_DENIED` (`ERROR_ACCESS_DENIED`, os error
    /// 5). Rust maps `OpenOptions::append(true)` without `write(true)` to
    /// `FILE_GENERIC_WRITE & !FILE_WRITE_DATA`, i.e. `FILE_APPEND_DATA` plus
    /// attribute rights but neither of the two data rights `LockFileEx`
    /// accepts, so an append-only lock handle can never be locked. Adding
    /// `read(true)` supplies `FILE_READ_DATA` while leaving the write side
    /// append-only, so the handle keeps the same "may only append" property the
    /// Unix descriptor has.
    ///
    /// See <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-lockfileex>
    /// ("The file handle must have been created with the `GENERIC_READ` or
    /// `GENERIC_WRITE` access right").
    #[cfg(not(unix))]
    fn open_private_lock(&self, name: &OsStr) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.read(true).append(true).create(true);
        self.open_validated(name, &options)
    }

    #[cfg(not(unix))]
    fn open_private_regular(&self, name: &OsStr, create: bool) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.append(true).create(create);
        self.open_validated(name, &options)
    }

    /// Shared open-then-validate tail for the non-Unix handle constructors.
    #[cfg(not(unix))]
    fn open_validated(&self, name: &OsStr, options: &OpenOptions) -> io::Result<File> {
        let path = self.display_path(name);
        let file = options.open(&path)?;
        if !file.metadata()?.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is not a regular file", path.display()),
            ));
        }
        self.validate_file_identity(name, &file)?;
        Ok(file)
    }

    #[cfg(unix)]
    fn harden_open_file(&self, name: &OsStr, file: &File) -> io::Result<()> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let path = self.display_path(name);
        let metadata = file.metadata()?;
        if !metadata.file_type().is_file() || metadata.nlink() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a singly linked regular file", path.display()),
            ));
        }
        if metadata.permissions().mode() & 0o7777 != 0o600 {
            // File::set_permissions maps to fchmod(2), so a concurrent name
            // replacement cannot redirect permission changes to another file.
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        self.validate_file_identity(name, file)
    }

    #[cfg(unix)]
    fn validate_file_identity(&self, name: &OsStr, file: &File) -> io::Result<()> {
        use nix::fcntl::AtFlags;
        use nix::sys::stat::fstatat;
        use std::os::unix::fs::MetadataExt;

        let opened = file.metadata()?;
        let current =
            fstatat(&self.descriptor, name, AtFlags::AT_SYMLINK_NOFOLLOW).map_err(nix_error)?;
        if file_type_of(current.st_mode) != libc::S_IFREG
            || opened.nlink() != 1
            || current.st_nlink != 1
            || opened.dev() != stat_id(current.st_dev)
            || opened.ino() != stat_id(current.st_ino)
        {
            let path = self.display_path(name);
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} was replaced or is not a singly linked regular file",
                    path.display()
                ),
            ));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn validate_file_identity(&self, name: &OsStr, file: &File) -> io::Result<()> {
        let path = self.display_path(name);
        let opened = file.metadata()?;
        let current = fs::symlink_metadata(&path)?;
        if current.file_type().is_symlink()
            || !current.file_type().is_file()
            || opened.len() != current.len()
            || opened.modified()? != current.modified()?
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} was replaced or is not a regular file", path.display()),
            ));
        }
        Ok(())
    }

    #[cfg(unix)]
    fn entry_exists(&self, name: &OsStr) -> io::Result<bool> {
        use nix::errno::Errno;
        use nix::fcntl::AtFlags;
        use nix::sys::stat::fstatat;

        match fstatat(&self.descriptor, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(true),
            Err(Errno::ENOENT) => Ok(false),
            Err(error) => Err(nix_error(error)),
        }
    }

    #[cfg(not(unix))]
    fn entry_exists(&self, name: &OsStr) -> io::Result<bool> {
        match fs::symlink_metadata(self.display_path(name)) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    #[cfg(unix)]
    fn rename(&self, source: &OsStr, destination: &OsStr) -> io::Result<()> {
        nix::fcntl::renameat(&self.descriptor, source, &self.descriptor, destination)
            .map_err(nix_error)
    }

    #[cfg(not(unix))]
    fn rename(&self, source: &OsStr, destination: &OsStr) -> io::Result<()> {
        fs::rename(self.display_path(source), self.display_path(destination))
    }

    #[cfg(unix)]
    fn remove_file_if_present(&self, name: &OsStr) -> io::Result<()> {
        use nix::errno::Errno;
        use nix::fcntl::AtFlags;
        use nix::sys::stat::fstatat;
        use nix::unistd::{UnlinkatFlags, unlinkat};

        let metadata = match fstatat(&self.descriptor, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
            Ok(metadata) => metadata,
            Err(Errno::ENOENT) => return Ok(()),
            Err(error) => return Err(nix_error(error)),
        };
        if file_type_of(metadata.st_mode) == libc::S_IFDIR {
            let path = self.display_path(name);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("rotation path {} is a directory", path.display()),
            ));
        }
        if file_type_of(metadata.st_mode) != libc::S_IFREG || metadata.st_nlink != 1 {
            let path = self.display_path(name);
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "rotation path {} is not a singly linked regular file",
                    path.display()
                ),
            ));
        }
        unlinkat(&self.descriptor, name, UnlinkatFlags::NoRemoveDir).map_err(nix_error)
    }

    #[cfg(not(unix))]
    fn remove_file_if_present(&self, name: &OsStr) -> io::Result<()> {
        let path = self.display_path(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_dir() => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("rotation path {} is a directory", path.display()),
            )),
            Ok(metadata)
                if metadata.file_type().is_symlink() || !metadata.file_type().is_file() =>
            {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("rotation path {} is not a regular file", path.display()),
                ))
            }
            Ok(_) => fs::remove_file(path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    #[cfg(unix)]
    fn entry_names(&self) -> io::Result<Vec<OsString>> {
        use nix::dir::Dir;
        use std::os::fd::OwnedFd;
        use std::os::unix::ffi::OsStringExt;

        let descriptor: OwnedFd = self.descriptor.try_clone()?.into();
        let mut directory = Dir::from_fd(descriptor).map_err(nix_error)?;
        directory
            .iter()
            .map(|entry| {
                entry
                    .map(|entry| OsString::from_vec(entry.file_name().to_bytes().to_vec()))
                    .map_err(nix_error)
            })
            .collect()
    }

    #[cfg(not(unix))]
    fn entry_names(&self) -> io::Result<Vec<OsString>> {
        fs::read_dir(&self.path)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect()
    }

    #[cfg(unix)]
    fn open_special_sink(&self, name: &OsStr) -> io::Result<File> {
        use nix::fcntl::{OFlag, openat};
        use nix::sys::stat::Mode;
        use std::os::unix::fs::FileTypeExt;

        self.validate_directory_identity()?;
        let descriptor = openat(
            &self.descriptor,
            name,
            OFlag::O_WRONLY | OFlag::O_APPEND | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW,
            Mode::empty(),
        )
        .map_err(nix_error)?;
        let file = File::from(descriptor);
        if !file.metadata()?.file_type().is_char_device() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} is not a character device",
                    self.display_path(name).display()
                ),
            ));
        }
        Ok(file)
    }

    #[cfg(not(unix))]
    fn open_special_sink(&self, name: &OsStr) -> io::Result<File> {
        if is_windows_null_device(name) {
            // The device namespace spelling, which no directory can shadow
            // (<https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file#win32-device-namespaces>).
            return OpenOptions::new().write(true).open(r"\\.\NUL");
        }
        OpenOptions::new().append(true).open(self.display_path(name))
    }
}

#[cfg(unix)]
fn nix_error(error: nix::errno::Errno) -> io::Error {
    io::Error::from_raw_os_error(error as i32)
}

/// Normalize a raw `stat` device or inode field to the width `std` reports.
///
/// `libc::dev_t` and `libc::ino_t` are not the same type on every Unix (macOS
/// uses a signed 32-bit `dev_t`, Linux an unsigned 64-bit one), while
/// `MetadataExt::dev`/`ino` always yield `u64` by applying the same `as u64`
/// widening. Routing both sides of an identity check through this helper keeps
/// the comparison exact on every platform instead of relying on the local
/// definitions happening to line up.
#[cfg(unix)]
fn stat_id(value: impl Into<i128>) -> u64 {
    let value: i128 = value.into();
    value as u64
}

/// The directory a log-directory walk starts from: `/` for an absolute path,
/// the working directory otherwise.
#[cfg(unix)]
fn walk_start(path: &Path) -> &'static Path {
    if path.is_absolute() {
        Path::new("/")
    } else {
        Path::new(".")
    }
}

/// Symlinks followed while resolving one log directory at most: the Linux
/// kernel's own `MAXSYMLINKS`, so a chain the kernel would resolve is not
/// refused here and a link cycle still terminates.
#[cfg(unix)]
const MAX_FOLLOWED_SYMLINKS: usize = 40;

/// The `S_IFMT` file type of a raw `st_mode`.
///
/// `SFlag::contains` is not a type test: `S_IFLNK` (0o120000) contains the
/// bits of `S_IFREG` (0o100000), so the type must be masked and compared.
#[cfg(unix)]
fn file_type_of(mode: libc::mode_t) -> libc::mode_t {
    mode & libc::S_IFMT
}

/// The owner and permission bits the symlink trust rule inspects.
#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
struct Ownership {
    uid: u32,
    mode: u32,
}

#[cfg(unix)]
const GROUP_OR_OTHER_WRITABLE: u32 = 0o022;

/// `S_ISVTX`, fixed by POSIX; spelled out because `libc` types it as `mode_t`,
/// which is narrower than the `u32` `PermissionsExt::mode` returns on macOS.
#[cfg(unix)]
const STICKY_BIT: u32 = 0o1000;

/// Whether `uid` may own something the walk trusts: the process itself or
/// root, as in sshd's `StrictModes`.
#[cfg(unix)]
fn is_trusted_owner(uid: u32, current_uid: u32) -> bool {
    uid == current_uid || uid == 0
}

/// Checks that nobody but `current_uid` or root can replace the link: rules 1
/// and 2 of specs/Logging-Guidelines.md, File Security and Retention.
///
/// Returns the reason the link is untrusted, worded for the refusal message.
#[cfg(unix)]
fn symlink_location_problem(current_uid: u32, link_uid: u32, holder: Ownership) -> Option<String> {
    if !is_trusted_owner(link_uid, current_uid) {
        return Some(format!(
            "the link is owned by uid {link_uid}, not by uid {current_uid} or root"
        ));
    }
    if !is_trusted_owner(holder.uid, current_uid) {
        return Some(format!(
            "the directory holding the link is owned by uid {}, not by uid {current_uid} or \
             root, so that user can replace the link",
            holder.uid
        ));
    }
    // With the sticky bit only a link's owner (or the directory's owner,
    // checked above) may remove or rename it, and the link's owner is trusted.
    let sticky = holder.mode & STICKY_BIT != 0;
    if holder.mode & GROUP_OR_OTHER_WRITABLE != 0 && !sticky {
        return Some(format!(
            "the directory holding the link has mode {:04o}: it is group- or other-writable \
             without the sticky bit, so another user can replace the link",
            holder.mode & 0o7777
        ));
    }
    None
}

/// Checks the directory a link resolves to: rule 3 of
/// specs/Logging-Guidelines.md, File Security and Retention. The sticky bit
/// does not exempt a target, because the log directory is created inside it.
#[cfg(unix)]
fn symlink_target_problem(current_uid: u32, target: Ownership) -> Option<String> {
    if !is_trusted_owner(target.uid, current_uid) {
        return Some(format!(
            "the link target is owned by uid {}, not by uid {current_uid} or root",
            target.uid
        ));
    }
    if target.mode & GROUP_OR_OTHER_WRITABLE != 0 {
        return Some(format!(
            "the link target has mode {:04o}, so another user can replace the log directory \
             inside it",
            target.mode & 0o7777
        ));
    }
    None
}

/// One pending step of [`walk_directory`].
#[cfg(unix)]
enum WalkStep {
    /// Open (or, when `create`, create) the named directory under the
    /// current descriptor.
    Component { name: OsString, create: bool },
    /// The components of a followed link's target have all been walked: the
    /// current descriptor is that target, and must pass rule 3.
    LinkTargetReached { link: PathBuf, target: PathBuf },
}

/// The remedy for a link that fails the trust rule.
#[cfg(unix)]
const FIX_LINK_OWNERSHIP: &str = "fix the owner or permissions named above";

/// The refusal for an untrusted or unusable link, naming the link, its
/// target, the failed check, and the remedy: `fix` repairs the link itself,
/// and the log can always be moved off it instead. `AH_LOG_FILE` is named
/// because an auto-started daemon takes no command-line log options from its
/// client but inherits that variable.
#[cfg(unix)]
fn symlink_refusal(link: &Path, target: &Path, problem: &str, fix: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "refusing symlink {} -> {} in the log directory path: {problem}; {fix}, or put the \
             log on a path without this link (--log-file or --log-dir, or the AH_LOG_FILE \
             environment variable, which an auto-started daemon inherits)",
            link.display(),
            target.display()
        ),
    )
}

/// Opens the directory `components` names under `anchor`, one component at a
/// time and never following a symlink implicitly.
///
/// A component that is a symlink is followed only after it passes the trust
/// rule in specs/Logging-Guidelines.md (File Security and Retention): its
/// target text is spliced in front of the remaining components, walked by
/// these same rules, and the descriptor it finally resolves to is checked
/// with `fstat` before the walk continues from it. `start` is the display
/// path of `anchor`, used only in error messages.
#[cfg(unix)]
fn walk_directory(
    anchor: &File,
    start: &Path,
    components: &[OsString],
    create: bool,
) -> io::Result<File> {
    use std::collections::VecDeque;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let current_uid = nix::unistd::geteuid().as_raw();
    let mut steps: VecDeque<WalkStep> = components
        .iter()
        .map(|name| WalkStep::Component {
            create: create && name != OsStr::new(".."),
            name: name.clone(),
        })
        .collect();
    let mut current = anchor.try_clone()?;
    let mut shown = start.to_path_buf();
    let mut followed = 0;
    // The links whose targets are being walked, innermost last: a component
    // of a target that cannot be opened is reported against the link that
    // named it, since that link is what the user has to repair.
    let mut resolving: Vec<(PathBuf, PathBuf)> = Vec::new();
    while let Some(step) = steps.pop_front() {
        let (name, may_create) = match step {
            WalkStep::Component { name, create } => (name, create),
            WalkStep::LinkTargetReached { link, target } => {
                resolving.pop();
                let metadata = current.metadata()?;
                let ownership = Ownership {
                    uid: metadata.uid(),
                    mode: metadata.permissions().mode(),
                };
                if let Some(problem) = symlink_target_problem(current_uid, ownership) {
                    return Err(symlink_refusal(
                        &link,
                        &target,
                        &problem,
                        FIX_LINK_OWNERSHIP,
                    ));
                }
                continue;
            }
        };
        let component = displayed_child(&shown, &name);
        let opened = open_directory_component(&current, &name, may_create).map_err(|error| {
            let errno = error.raw_os_error();
            let error = component_error(&component, error);
            match (resolving.last(), errno) {
                (Some((link, target)), Some(errno)) => symlink_refusal(
                    link,
                    target,
                    &format!("its target cannot be opened: {error}"),
                    if errno == libc::ENOENT {
                        "create the target directory or repoint the link"
                    } else {
                        "make the target an accessible directory or repoint the link"
                    },
                ),
                _ => error,
            }
        })?;
        match opened {
            DirectoryComponent::Directory(directory) => {
                current = directory;
                shown = component;
            }
            DirectoryComponent::Symlink { owner } => {
                let link = component;
                let target = PathBuf::from(
                    nix::fcntl::readlinkat(&current, name.as_os_str())
                        .map_err(|error| component_error(&link, nix_error(error)))?,
                );
                followed += 1;
                if followed > MAX_FOLLOWED_SYMLINKS {
                    return Err(symlink_refusal(
                        &link,
                        &target,
                        &format!(
                            "more than {MAX_FOLLOWED_SYMLINKS} links were followed, so the \
                             links form a loop or too long a chain"
                        ),
                        "shorten the chain of links",
                    ));
                }
                let holder = current.metadata()?;
                let holder = Ownership {
                    uid: holder.uid(),
                    mode: holder.permissions().mode(),
                };
                if let Some(problem) = symlink_location_problem(current_uid, owner, holder) {
                    return Err(symlink_refusal(
                        &link,
                        &target,
                        &problem,
                        FIX_LINK_OWNERSHIP,
                    ));
                }
                let restart_at_root = follow_symlink_target(&mut steps, &link, &target)?;
                if restart_at_root {
                    current = open_root_directory()?;
                    shown = PathBuf::from("/");
                }
                // A relative target continues from the link's own directory,
                // which `current` and `shown` still are.
                resolving.push((link, target));
            }
        }
    }
    Ok(current)
}

/// The display path of `name` under `parent`. `shown` always spells the
/// directory the walk actually holds (links are replaced by their targets),
/// so `..` can be applied lexically and messages name real paths.
#[cfg(unix)]
fn displayed_child(parent: &Path, name: &OsStr) -> PathBuf {
    use std::path::Component;

    if name == OsStr::new("..")
        && matches!(parent.components().next_back(), Some(Component::Normal(_)))
    {
        return parent.parent().map_or_else(|| parent.join(name), Path::to_path_buf);
    }
    parent.join(name)
}

/// Queues a validated link's target ahead of the remaining components, and
/// returns whether the target is absolute, so the walk restarts from `/`.
///
/// The target's components never create directories: a link whose target is
/// missing is refused instead of materializing a path the user did not make.
#[cfg(unix)]
fn follow_symlink_target(
    steps: &mut std::collections::VecDeque<WalkStep>,
    link: &Path,
    target: &Path,
) -> io::Result<bool> {
    use std::path::Component;

    // A target under macOS's `/tmp` gets the same `/private` spelling as a
    // log path does, so a trusted link into `/tmp/...` is not refused for
    // the OS-owned `/tmp -> private/tmp` link it would otherwise pass through.
    #[cfg(target_os = "macos")]
    let private_spelling = macos_private_spelling(target);
    #[cfg(target_os = "macos")]
    let walked = private_spelling.as_deref().unwrap_or(target);
    #[cfg(not(target_os = "macos"))]
    let walked = target;

    let mut target_steps = Vec::new();
    for component in walked.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => target_steps.push(OsString::from("..")),
            Component::Normal(name) => target_steps.push(name.to_owned()),
            Component::Prefix(_) => {
                return Err(symlink_refusal(
                    link,
                    target,
                    "the target is not a Unix path",
                    "repoint the link",
                ));
            }
        }
    }
    steps.push_front(WalkStep::LinkTargetReached {
        link: link.to_path_buf(),
        target: target.to_path_buf(),
    });
    for name in target_steps.into_iter().rev() {
        steps.push_front(WalkStep::Component {
            name,
            create: false,
        });
    }
    Ok(walked.is_absolute())
}

/// The `/private/...` spelling of a path under macOS's `/tmp`, `/var`, or
/// `/etc`, which are root-owned links into `/private` that belong to the OS
/// layout. The walk takes these prefixes as rewritten, not as links to
/// validate: `/private/tmp` is world-writable (sticky), which the rule for
/// link targets refuses.
#[cfg(target_os = "macos")]
fn macos_private_spelling(path: &Path) -> Option<PathBuf> {
    let under_system_link = ["/tmp", "/var", "/etc"].iter().any(|prefix| path.starts_with(prefix));
    let relative = path.strip_prefix("/").ok().filter(|_| under_system_link)?;
    Some(Path::new("/private").join(relative))
}

#[cfg(unix)]
fn open_root_directory() -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open("/")
}

/// Prefixes a component failure with the path walked so far, so a missing or
/// unusable component is named instead of reported as a bare OS error. Our own
/// refusals already name their component and pass through unchanged.
#[cfg(unix)]
fn component_error(path: &Path, error: io::Error) -> io::Error {
    if error.raw_os_error().is_none() {
        return error;
    }
    let what = match error.raw_os_error() {
        Some(libc::ENOTDIR) => "is not a directory".to_owned(),
        Some(libc::ENOENT) => "does not exist".to_owned(),
        _ => format!("cannot be opened: {error}"),
    };
    io::Error::new(
        error.kind(),
        format!("log directory component {} {what}", path.display()),
    )
}

/// What [`open_directory_component`] found under the requested name.
#[cfg(unix)]
enum DirectoryComponent {
    Directory(File),
    /// A symlink, not opened; `owner` is the link's own uid (`lstat`).
    Symlink {
        owner: u32,
    },
}

#[cfg(unix)]
fn open_directory_component(
    parent: &File,
    name: &OsStr,
    create: bool,
) -> io::Result<DirectoryComponent> {
    use nix::errno::Errno;
    use nix::fcntl::{AtFlags, OFlag, openat};
    use nix::sys::stat::{Mode, fstatat, mkdirat};
    use std::os::unix::fs::MetadataExt;

    let flags = OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW;
    let open = || openat(parent, name, flags, Mode::empty());
    let descriptor = match open() {
        Ok(descriptor) => descriptor,
        Err(Errno::ENOENT) if create => {
            match mkdirat(parent, name, Mode::from_bits_truncate(0o700)) {
                Ok(()) | Err(Errno::EEXIST) => {}
                Err(error) => return Err(nix_error(error)),
            }
            open().map_err(nix_error)?
        }
        // `O_NOFOLLOW` on a symlink fails with `ENOTDIR` (with `O_DIRECTORY`
        // on Linux), `ELOOP` (POSIX) or `EMLINK` (FreeBSD); whichever it is,
        // `lstat` tells a link apart from a genuine non-directory.
        Err(error) => {
            return match fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
                Ok(metadata) if file_type_of(metadata.st_mode) == libc::S_IFLNK => {
                    Ok(DirectoryComponent::Symlink {
                        owner: metadata.st_uid,
                    })
                }
                _ => Err(nix_error(error)),
            };
        }
    };
    let directory = File::from(descriptor);
    let opened = directory.metadata()?;
    let current = fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW).map_err(nix_error)?;
    if !opened.file_type().is_dir()
        || file_type_of(current.st_mode) != libc::S_IFDIR
        || opened.dev() != stat_id(current.st_dev)
        || opened.ino() != stat_id(current.st_ino)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "directory component {:?} was replaced or is not a directory",
                name
            ),
        ));
    }
    Ok(DirectoryComponent::Directory(directory))
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::{FileLoggingConfig, SecureFileWriter};
    use crate::LogFormat;
    use std::io::Write;
    use std::path::{Path, PathBuf};

    /// `--log-file NUL` (what every internal helper is started with on
    /// Windows) is the null device: logging initializes and writes go
    /// nowhere, instead of failing with "Incorrect function" before the
    /// helper runs.
    #[test]
    fn the_windows_null_device_is_a_log_sink() {
        let log = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-logging")
            .join(format!("null-device-{}.log", std::process::id()));
        std::fs::create_dir_all(log.parent().expect("parent")).expect("log dir");
        for spelling in ["NUL", "nul"] {
            let mut writer = SecureFileWriter::new(
                Path::new(spelling),
                FileLoggingConfig::default(),
                LogFormat::Plaintext,
            )
            .unwrap_or_else(|err| panic!("{spelling}: {err:#}; see {}", log.display()));
            writer.write_all(b"into the null device\n").expect("write");
            writer.flush().expect("flush");
            std::fs::write(&log, format!("{spelling}: ok\n")).expect("test log");
        }
        assert!(
            !Path::new("NUL.lock").exists(),
            "no lock file is created for the device"
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::rotation_index;
    use std::ffi::OsStr;
    use std::fs;
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn rotation_matching_preserves_non_unicode_name_identity() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock predates Unix epoch")
            .as_nanos();
        let output_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-logging")
            .join(format!("rotation-name-{}-{nonce}.log", std::process::id()));
        fs::create_dir_all(output_path.parent().expect("test log has parent"))
            .expect("create test log directory");
        let mut output = fs::File::create(&output_path).expect("create unique test log");

        let base = OsStr::from_bytes(b"application-\x80.log");
        let real_rotation = OsStr::from_bytes(b"application-\x80.log.3");
        let distinct_sibling = OsStr::from_bytes(b"application-\x81.log.3");
        writeln!(
            output,
            "base={:?} real={:?} sibling={:?}",
            base.as_bytes(),
            real_rotation.as_bytes(),
            distinct_sibling.as_bytes()
        )
        .expect("write test inputs");

        assert_eq!(
            rotation_index(real_rotation, base),
            Some(3),
            "see {}",
            output_path.display()
        );
        assert_eq!(
            rotation_index(distinct_sibling, base),
            None,
            "see {}",
            output_path.display()
        );
    }

    /// A plain (non-rotating) write does only the work one record needs: it
    /// does not scan the directory for out-of-policy rotations nor re-harden
    /// every retained file, which made the log-writer thread the busiest
    /// thread of a long-running daemon. Those passes run when the log is
    /// prepared and when it rotates, so the retained set still converges to
    /// the policy: the rotation hardens every file it keeps to `0600` and
    /// removes rotations beyond `retained_files`. The active file itself is
    /// still hardened by every write, which opens it through the same
    /// private open.
    ///
    /// The pass counts are observed through the files themselves: a retained
    /// rotation loosened to `0644` and a stray `.9` rotation planted after
    /// initialization survive plain writes, and are repaired by the next
    /// rotation.
    #[test]
    fn plain_writes_skip_the_retention_passes_that_rotation_runs() {
        use super::{FileLoggingConfig, SecureFileWriter};
        use crate::LogFormat;
        use std::os::unix::fs::PermissionsExt;

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock predates Unix epoch")
            .as_nanos();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-logging")
            .join(format!("retention-passes-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&root).expect("create test log directory");
        let output_path = root.join("test-output.log");
        let mut output = fs::File::create(&output_path).expect("create unique test log");
        let log_path = root.join("managed").join("application.log");
        let rotated = |index: usize| root.join("managed").join(format!("application.log.{index}"));
        let mode = |path: &PathBuf| {
            fs::metadata(path).expect("stat log file").permissions().mode() & 0o7777
        };

        let config = FileLoggingConfig {
            max_file_size_bytes: 256,
            retained_files: 3,
        };
        let mut writer = SecureFileWriter::new(&log_path, config, LogFormat::Plaintext)
            .expect("create the managed log");
        // 100-byte records: two fit in 256 bytes, the third rotates.
        let record = [b'x'; 99].iter().copied().chain([b'\n']).collect::<Vec<u8>>();
        writer.write_all(&record).expect("first record");
        writer.write_all(&record).expect("second record");
        writer.write_all(&record).expect("third record rotates");
        assert!(rotated(1).is_file(), "see {}", output_path.display());

        fs::set_permissions(rotated(1), fs::Permissions::from_mode(0o644))
            .expect("loosen the retained rotation");
        fs::set_permissions(&log_path, fs::Permissions::from_mode(0o644))
            .expect("loosen the active file");
        fs::write(rotated(9), b"stray").expect("plant an out-of-policy rotation");

        writer.write_all(&record).expect("plain write");
        let after_plain = (mode(&log_path), mode(&rotated(1)), rotated(9).exists());
        writeln!(
            output,
            "after plain write: active={:o} .1={:o} .9 exists={}",
            after_plain.0, after_plain.1, after_plain.2
        )
        .expect("write observation");
        assert_eq!(
            after_plain.0,
            0o600,
            "the active file is hardened by every write; see {}",
            output_path.display()
        );
        assert_eq!(
            after_plain.1,
            0o644,
            "a plain write must not re-harden retained rotations; see {}",
            output_path.display()
        );
        assert!(
            after_plain.2,
            "a plain write must not scan for out-of-policy rotations; see {}",
            output_path.display()
        );

        writer.write_all(&record).expect("this record rotates");
        let after_rotation = (mode(&rotated(1)), mode(&rotated(2)), rotated(9).exists());
        writeln!(
            output,
            "after rotation: .1={:o} .2={:o} .9 exists={}",
            after_rotation.0, after_rotation.1, after_rotation.2
        )
        .expect("write observation");
        assert_eq!(
            (after_rotation.0, after_rotation.1),
            (0o600, 0o600),
            "rotation hardens every retained file; see {}",
            output_path.display()
        );
        assert!(
            !after_rotation.2,
            "rotation removes out-of-policy rotations; see {}",
            output_path.display()
        );
    }

    /// REGRESSION: concurrent writers must all be able to create the managed
    /// log, even when they race on the very first create of a given name.
    ///
    /// Darwin's `O_CREAT` open is a lookup followed by a create with a window
    /// between them: the racers that lose the create see `EEXIST`, retry the
    /// lookup, do not yet observe the winner's entry, and get `ENOENT` for a
    /// path that exists. Without the retry in `open_private_regular` this
    /// aborts logging initialization outright — the sidecar lock that
    /// serializes everything else is itself the first file created, so the
    /// failure lands before any serialization can help.
    ///
    /// Each round starts in a directory that does not exist yet, so every
    /// round is a genuine first-create race rather than a plain open of a
    /// file some earlier round left behind. Linux never surfaces the race
    /// (its `open` retries internally), so there the test just asserts the
    /// invariant holds.
    #[test]
    fn concurrent_first_creates_do_not_report_a_missing_path() {
        use super::{FileLoggingConfig, SecureFileWriter};
        use crate::LogFormat;
        use std::sync::{Arc, Barrier};

        const ROUNDS: usize = 40;
        const RACERS: usize = 8;

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock predates Unix epoch")
            .as_nanos();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-logging")
            .join(format!("create-race-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&root).expect("create test log directory");
        let output_path = root.join("test-output.log");
        let mut output = fs::File::create(&output_path).expect("create unique test log");

        for round in 0..ROUNDS {
            // Deliberately not created here: the writers must also win the
            // directory walk's create-or-open, which is the same code path.
            let log_path = root.join(format!("round-{round}")).join("application.log");
            let barrier = Arc::new(Barrier::new(RACERS));
            let racers: Vec<_> = (0..RACERS)
                .map(|racer| {
                    let log_path = log_path.clone();
                    let barrier = Arc::clone(&barrier);
                    std::thread::spawn(move || {
                        barrier.wait();
                        SecureFileWriter::new(
                            &log_path,
                            FileLoggingConfig::default(),
                            LogFormat::Plaintext,
                        )
                        .map(|_| ())
                        .map_err(|error| format!("racer {racer}: {error:#}"))
                    })
                })
                .collect();
            for racer in racers {
                let result = racer.join().expect("racer thread panicked");
                writeln!(output, "round {round}: {result:?}").expect("write round result");
                if let Err(error) = result {
                    panic!(
                        "concurrent first create failed: {error}; see {}",
                        output_path.display()
                    );
                }
            }
        }
    }

    /// The symlink trust rule as a pure function of (uid, mode), including the
    /// root-owned cases a test process cannot create on disk.
    ///
    /// @tag logging
    /// @spec specs/Logging-Guidelines.md#file-security-and-retention
    #[test]
    fn symlink_trust_rule_accepts_only_user_or_root_owned_unshared_paths() {
        use super::{Ownership, symlink_location_problem, symlink_target_problem};

        const USER: u32 = 1000;
        const OTHER: u32 = 1001;
        let at = |uid, mode| Ownership { uid, mode };

        // Rules 1 and 2: who can replace the link.
        for (link_uid, holder, accepted) in [
            (USER, at(USER, 0o40755), true),
            (0, at(0, 0o40755), true),
            (USER, at(0, 0o41777), true), // sticky /tmp, own link
            (0, at(0, 0o41777), true),
            (OTHER, at(USER, 0o40755), false), // link owned by someone else
            (OTHER, at(0, 0o41777), false),    // sticky does not cover others' links
            (USER, at(OTHER, 0o40755), false), // holder owned by someone else
            (USER, at(USER, 0o40775), false),  // group-writable holder
            (USER, at(USER, 0o40757), false),  // other-writable holder
            (USER, at(USER, 0o40777), false),
        ] {
            let problem = symlink_location_problem(USER, link_uid, holder);
            assert_eq!(
                problem.is_none(),
                accepted,
                "link uid {link_uid}, holder {holder:?}: {problem:?}"
            );
        }

        // Rule 3: the resolved target; the sticky bit is no exemption.
        for (target, accepted) in [
            (at(USER, 0o40755), true),
            (at(USER, 0o40700), true),
            (at(0, 0o40755), true),
            (at(OTHER, 0o40755), false),
            (at(USER, 0o40775), false),
            (at(USER, 0o40757), false),
            (at(0, 0o41777), false),
        ] {
            let problem = symlink_target_problem(USER, target);
            assert_eq!(
                problem.is_none(),
                accepted,
                "target {target:?}: {problem:?}"
            );
        }

        // The refusal reasons carry the offending uid or mode.
        let mode = symlink_target_problem(USER, at(USER, 0o40777)).expect("refused");
        assert!(mode.contains("0777"), "{mode}");
        let owner = symlink_location_problem(USER, OTHER, at(USER, 0o40755)).expect("refused");
        assert!(owner.contains("uid 1001"), "{owner}");
    }

    /// A temporary directory tree for the symlinked-log-directory tests, plus
    /// the unique per-test output log the test guidelines require.
    struct SymlinkFixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
        output_path: PathBuf,
        output: fs::File,
    }

    impl SymlinkFixture {
        /// Creates `<tmp>/root` (mode 0700) holding `real`, a 0755 directory
        /// the links in each test point at.
        fn new(name: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;

            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock predates Unix epoch")
                .as_nanos();
            let output_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-logging")
                .join(format!("{name}-{}-{nonce}.log", std::process::id()));
            fs::create_dir_all(output_path.parent().expect("test log has parent"))
                .expect("create test log directory");
            let output = fs::File::create(&output_path).expect("create unique test log");
            let temp = tempfile::Builder::new()
                .prefix("ah-logging-symlink-")
                .tempdir()
                .expect("create temp dir");
            let root = temp.path().join("root");
            fs::create_dir(&root).expect("create fixture root");
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).expect("chmod root");
            let fixture = Self {
                _temp: temp,
                root,
                output_path,
                output,
            };
            fixture.directory("real", 0o755);
            fixture
        }

        fn directory(&self, relative: &str, mode: u32) -> PathBuf {
            use std::os::unix::fs::PermissionsExt;

            let path = self.root.join(relative);
            fs::create_dir_all(&path).expect("create fixture directory");
            // An explicit chmod, because create_dir honours the umask.
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))
                .expect("chmod fixture directory");
            path
        }

        fn link(&self, relative: &str, target: impl AsRef<std::path::Path>) -> PathBuf {
            let path = self.root.join(relative);
            std::os::unix::fs::symlink(target, &path).expect("create fixture symlink");
            path
        }

        /// Opens a log at `log_path` and writes one record, returning the
        /// initialization error rendered with its full cause chain.
        fn open_log(&mut self, log_path: &std::path::Path) -> Result<(), String> {
            use super::{FileLoggingConfig, SecureFileWriter};
            use crate::LogFormat;

            let result =
                SecureFileWriter::new(log_path, FileLoggingConfig::default(), LogFormat::Plaintext)
                    .map_err(|error| format!("{error:#}"))
                    .and_then(|mut writer| {
                        writer
                            .write_all(b"record through the link\n")
                            .map_err(|error| error.to_string())
                    });
            writeln!(self.output, "open {}: {result:?}", log_path.display())
                .expect("write test output");
            result
        }

        fn fail(&self, message: impl std::fmt::Display) -> ! {
            panic!("{message}; see {}", self.output_path.display());
        }

        /// Asserts the refusal names `link`, says how to proceed, and does not
        /// surface the raw `ENOTDIR` the unfixed walk produced.
        fn assert_refusal_names(&self, error: &str, link: &std::path::Path, check: &str) {
            for needle in [
                link.to_str().expect("UTF-8 fixture path"),
                check,
                "--log-dir",
            ] {
                if !error.contains(needle) {
                    self.fail(format!("refusal {error:?} does not mention {needle:?}"));
                }
            }
            if error.contains("os error") {
                self.fail(format!("refusal {error:?} is a raw OS error"));
            }
        }
    }

    /// A symlinked log-directory ancestor that the user owns, whose target is
    /// not writable by anyone else, is followed: the log lands under the
    /// resolved target. This is the Stow/home-manager `~/.local/share` case.
    ///
    /// @tag logging
    /// @spec specs/Logging-Guidelines.md#file-security-and-retention
    #[test]
    fn trusted_symlinked_ancestor_is_followed() {
        let mut fixture = SymlinkFixture::new("symlink-trusted-ancestor");
        let link = fixture.link("data", fixture.root.join("real"));
        let log_path = link.join("agent-harbor/daemon.log");

        if let Err(error) = fixture.open_log(&log_path) {
            fixture.fail(format!("a trusted symlinked ancestor was refused: {error}"));
        }
        let written = fixture.root.join("real/agent-harbor/daemon.log");
        match fs::read_to_string(&written) {
            Ok(content) if content.contains("record through the link") => {}
            other => fixture.fail(format!("{} holds {other:?}", written.display())),
        }
    }

    /// Relative link targets and chains of links resolve the same way, and a
    /// sticky shared directory may hold a link the user owns.
    ///
    /// @tag logging
    /// @spec specs/Logging-Guidelines.md#file-security-and-retention
    #[test]
    fn trusted_relative_and_chained_symlinks_are_followed() {
        let mut fixture = SymlinkFixture::new("symlink-trusted-chain");
        fixture.link("first", "real");
        let sticky = fixture.directory("sticky", 0o1777);
        std::os::unix::fs::symlink("../first", sticky.join("second"))
            .expect("create chained symlink");
        let log_path = sticky.join("second/nested/application.log");

        if let Err(error) = fixture.open_log(&log_path) {
            fixture.fail(format!("a trusted symlink chain was refused: {error}"));
        }
        if !fixture.root.join("real/nested/application.log").is_file() {
            fixture.fail("the log was not created under the chain's final target");
        }
    }

    /// A link whose target another user can write is refused: whoever can
    /// write the target can replace the log directory inside it.
    ///
    /// @tag logging
    /// @spec specs/Logging-Guidelines.md#file-security-and-retention
    #[test]
    fn symlink_to_group_or_other_writable_target_is_refused() {
        let mut fixture = SymlinkFixture::new("symlink-writable-target");
        let target = fixture.directory("real", 0o777);
        let link = fixture.link("data", &target);
        let log_path = link.join("agent-harbor/daemon.log");

        let error = match fixture.open_log(&log_path) {
            Ok(()) => fixture.fail("a link to a world-writable target was accepted"),
            Err(error) => error,
        };
        fixture.assert_refusal_names(&error, &link, "0777");
        if target.join("agent-harbor").exists() {
            fixture.fail("the refused walk created a directory through the link");
        }
    }

    /// A link inside a directory another user can write is refused, because
    /// that user could replace the link itself; the sticky bit is what makes
    /// such a directory safe (see the chained test above).
    ///
    /// @tag logging
    /// @spec specs/Logging-Guidelines.md#file-security-and-retention
    #[test]
    fn symlink_in_group_or_other_writable_directory_is_refused() {
        let mut fixture = SymlinkFixture::new("symlink-writable-parent");
        let shared = fixture.directory("shared", 0o777);
        let link = shared.join("data");
        std::os::unix::fs::symlink(fixture.root.join("real"), &link).expect("create symlink");
        let log_path = link.join("agent-harbor/daemon.log");

        let error = match fixture.open_log(&log_path) {
            Ok(()) => fixture.fail("a link in a world-writable directory was accepted"),
            Err(error) => error,
        };
        fixture.assert_refusal_names(&error, &link, "0777");
        if fixture.root.join("real/agent-harbor").exists() {
            fixture.fail("the refused walk created a directory through the link");
        }
    }

    /// A link whose target does not exist is refused by naming the link and
    /// the missing component, and the walk does not create the target.
    ///
    /// @tag logging
    /// @spec specs/Logging-Guidelines.md#file-security-and-retention
    #[test]
    fn dangling_symlinked_ancestor_is_refused_naming_the_link() {
        let mut fixture = SymlinkFixture::new("symlink-dangling");
        let missing = fixture.root.join("missing");
        let link = fixture.link("data", &missing);
        let log_path = link.join("agent-harbor/daemon.log");

        let error = match fixture.open_log(&log_path) {
            Ok(()) => fixture.fail("a dangling link was followed"),
            Err(error) => error,
        };
        fixture.assert_refusal_names(&error, &link, "does not exist");
        for needle in [
            missing.to_str().expect("UTF-8 fixture path"),
            "create the target directory",
        ] {
            if !error.contains(needle) {
                fixture.fail(format!("refusal {error:?} does not mention {needle:?}"));
            }
        }
        if missing.exists() {
            fixture.fail("the walk created the dangling link's target");
        }
    }

    /// Links that point at each other are refused once the follow limit is
    /// reached, instead of looping.
    ///
    /// @tag logging
    /// @spec specs/Logging-Guidelines.md#file-security-and-retention
    #[test]
    fn symlink_loop_is_refused() {
        let mut fixture = SymlinkFixture::new("symlink-loop");
        fixture.link("first", "second");
        fixture.link("second", "first");
        let link = fixture.root.join("first");
        let log_path = link.join("application.log");

        let error = match fixture.open_log(&log_path) {
            Ok(()) => fixture.fail("a symlink loop was accepted"),
            Err(error) => error,
        };
        if !error.contains("more than 40 links were followed") || !error.contains("--log-dir") {
            fixture.fail(format!("refusal {error:?} does not report the loop"));
        }
    }

    /// A relative target that climbs with `..` is reported by the directory
    /// it reaches, not by a path spelled with `..`.
    ///
    /// @tag logging
    /// @spec specs/Logging-Guidelines.md#file-security-and-retention
    #[test]
    fn dangling_relative_target_names_the_resolved_path() {
        let mut fixture = SymlinkFixture::new("symlink-dangling-relative");
        fixture.directory("nested", 0o755);
        let link = fixture.link("nested/data", "../absent");
        let log_path = link.join("application.log");

        let error = match fixture.open_log(&log_path) {
            Ok(()) => fixture.fail("a dangling relative link was followed"),
            Err(error) => error,
        };
        let resolved = format!("{} does not exist", fixture.root.join("absent").display());
        fixture.assert_refusal_names(&error, &link, &resolved);
    }
}

#[cfg(test)]
mod env_config_tests {
    use super::{
        DEFAULT_MAX_LOG_FILE_SIZE_BYTES, DEFAULT_RETAINED_LOG_FILES, FileLoggingConfig,
        MAX_FILE_SIZE_ENV, RETAINED_FILES_ENV,
    };

    fn config(size: Option<&str>, count: Option<&str>) -> FileLoggingConfig {
        FileLoggingConfig::from_lookup(|name| match name {
            MAX_FILE_SIZE_ENV => size.map(str::to_owned),
            RETAINED_FILES_ENV => count.map(str::to_owned),
            _ => None,
        })
    }

    #[test]
    fn rotation_settings_default_when_unset() {
        let unset = config(None, None);
        assert_eq!(unset, FileLoggingConfig::default());
        assert_eq!(unset.max_file_size_bytes, DEFAULT_MAX_LOG_FILE_SIZE_BYTES);
        assert_eq!(unset.retained_files, DEFAULT_RETAINED_LOG_FILES);
    }

    #[test]
    fn rotation_settings_are_read_from_the_environment() {
        let set = config(Some("67108864"), Some(" 20 "));
        assert_eq!(set.max_file_size_bytes, 64 * 1024 * 1024);
        assert_eq!(set.retained_files, 20);
        assert_eq!(set.validate().expect("valid"), set);
        // Each is independent of the other.
        assert_eq!(
            config(Some("4096"), None).retained_files,
            DEFAULT_RETAINED_LOG_FILES
        );
        assert_eq!(
            config(None, Some("2")).max_file_size_bytes,
            DEFAULT_MAX_LOG_FILE_SIZE_BYTES
        );
    }

    #[test]
    fn invalid_rotation_settings_keep_their_defaults() {
        for (size, count) in [
            ("0", "1"),
            ("-1", "0"),
            ("ten", "many"),
            ("", "1001"),
            ("10MiB", "5.0"),
        ] {
            let kept = config(Some(size), Some(count));
            assert_eq!(kept, FileLoggingConfig::default(), "{size:?} / {count:?}");
            assert!(kept.validate().is_ok());
        }
    }
}
