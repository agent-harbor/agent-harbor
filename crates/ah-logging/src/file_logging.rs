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

    fn write_record_bounded(&self, record: &[u8]) -> io::Result<()> {
        self.with_exclusive_lock(|| {
            self.prune_extra_rotations_locked()?;
            self.harden_retained_files_locked()?;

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

    fn rotate_locked(&self) -> io::Result<()> {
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

        // On macOS, /tmp, /var, and /etc are root symlinks to /private/tmp,
        // /private/var, and /private/etc. Resolve the system prefix so
        // openat's O_NOFOLLOW directory walk does not fail with ENOTDIR on
        // standard system locations.
        #[cfg(target_os = "macos")]
        let resolved_path;
        #[cfg(target_os = "macos")]
        let path =
            if path.starts_with("/tmp") || path.starts_with("/var") || path.starts_with("/etc") {
                let mut prefix = PathBuf::from("/private");
                if let Ok(rel) = path.strip_prefix("/") {
                    prefix.push(rel);
                    resolved_path = prefix;
                    &resolved_path
                } else {
                    path
                }
            } else {
                path
            };

        let anchor_path = if path.is_absolute() {
            Path::new("/")
        } else {
            Path::new(".")
        };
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
        let descriptor = walk_directory(&anchor, &components, true)?;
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

        let current = walk_directory(&self.anchor, &self.components, false)?;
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
        use nix::sys::stat::{SFlag, fstatat};

        let metadata = match fstatat(&self.descriptor, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
            Ok(metadata) => metadata,
            Err(Errno::ENOENT) => return Ok(EntryKind::Missing),
            Err(error) => return Err(nix_error(error)),
        };
        let file_type = SFlag::from_bits_truncate(metadata.st_mode);
        Ok(if file_type.contains(SFlag::S_IFREG) {
            EntryKind::Regular
        } else if file_type.contains(SFlag::S_IFCHR) {
            EntryKind::CharacterDevice
        } else if file_type.contains(SFlag::S_IFLNK) {
            EntryKind::Symlink
        } else {
            EntryKind::Other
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
        use nix::sys::stat::{SFlag, fstatat};
        use std::os::unix::fs::MetadataExt;

        let opened = file.metadata()?;
        let current =
            fstatat(&self.descriptor, name, AtFlags::AT_SYMLINK_NOFOLLOW).map_err(nix_error)?;
        if !SFlag::from_bits_truncate(current.st_mode).contains(SFlag::S_IFREG)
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
        use nix::sys::stat::{SFlag, fstatat};
        use nix::unistd::{UnlinkatFlags, unlinkat};

        let metadata = match fstatat(&self.descriptor, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
            Ok(metadata) => metadata,
            Err(Errno::ENOENT) => return Ok(()),
            Err(error) => return Err(nix_error(error)),
        };
        if SFlag::from_bits_truncate(metadata.st_mode).contains(SFlag::S_IFDIR) {
            let path = self.display_path(name);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("rotation path {} is a directory", path.display()),
            ));
        }
        if !SFlag::from_bits_truncate(metadata.st_mode).contains(SFlag::S_IFREG)
            || metadata.st_nlink != 1
        {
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

#[cfg(unix)]
fn walk_directory(anchor: &File, components: &[OsString], create: bool) -> io::Result<File> {
    let mut current = anchor.try_clone()?;
    for component in components {
        let may_create = create && component != OsStr::new("..");
        current = open_directory_component(&current, component, may_create)?;
    }
    Ok(current)
}

#[cfg(unix)]
fn open_directory_component(parent: &File, name: &OsStr, create: bool) -> io::Result<File> {
    use nix::errno::Errno;
    use nix::fcntl::{AtFlags, OFlag, openat};
    use nix::sys::stat::{Mode, SFlag, fstatat, mkdirat};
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
        Err(error) => return Err(nix_error(error)),
    };
    let directory = File::from(descriptor);
    let opened = directory.metadata()?;
    let current = fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW).map_err(nix_error)?;
    if !opened.file_type().is_dir()
        || !SFlag::from_bits_truncate(current.st_mode).contains(SFlag::S_IFDIR)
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
    Ok(directory)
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
}
