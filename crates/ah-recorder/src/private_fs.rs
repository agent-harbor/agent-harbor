// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Owner-only files and directories for `.ahr` recordings.
//!
//! A recording holds an agent's transcript and its tool output, and nothing
//! seals it at rest yet (`specs/Encrypted-Chat-History-Database.md`
//! § "Known Defects", item 6). Until something does, the file mode is what
//! keeps other users of the host out, so the writer does not leave it to the
//! process umask:
//!
//! - a recording file or tail hint the writer creates is `0600`
//!   ([`RECORDING_FILE_MODE`]), and it is created exclusively (`O_EXCL`), so
//!   the mode is set by the `open(2)` that creates it, with no window in which
//!   the file is wider;
//! - a directory the writer creates to hold a recording is `0700`
//!   ([`RECORDING_DIR_MODE`]);
//! - a file that already exists is narrowed to its owner's bits before the
//!   writer writes a recording into it ([`narrow_to_owner`]), and is never
//!   widened.
//!
//! A umask can only clear bits from the modes `open(2)` and `mkdir(2)` are
//! given, so it can narrow these modes but never widen them. Directories that
//! already exist keep their modes. On platforms without Unix modes the helpers
//! create files and directories as the standard library does.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io;
use std::path::Path;

/// The mode of every recording file and tail hint the writer creates.
pub const RECORDING_FILE_MODE: u32 = 0o600;

/// The mode of every directory the writer creates to hold a recording.
pub const RECORDING_DIR_MODE: u32 = 0o700;

/// Create `dir` and each missing parent, as [`RECORDING_DIR_MODE`] on Unix.
/// Directories that already exist are left as they are.
pub fn create_private_dir_all(dir: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(RECORDING_DIR_MODE);
    }
    builder.create(dir)
}

/// [`OpenOptions`] whose `create`/`create_new` makes the file
/// [`RECORDING_FILE_MODE`] on Unix. Opening an existing file does not change
/// its mode; see [`open_owner_only`] for a recording file.
pub fn private_open_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(RECORDING_FILE_MODE);
    }
    options
}

/// Clear every permission bit of an open file except its owner's, so a file
/// that is about to hold a recording is owner-only even if it existed with a
/// wider mode. It only ever clears bits, so it never widens a mode.
///
/// # Errors
///
/// Fails when the file has group or other bits and the caller cannot change
/// its mode, which is the case when another user owns it: a recording must
/// not be written into a file that someone else owns and can therefore read.
pub fn narrow_to_owner(file: &File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = file.metadata()?.permissions().mode();
        if mode & 0o7077 != 0 {
            file.set_permissions(std::fs::Permissions::from_mode(mode & 0o700))?;
        }
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

/// Open the recording file at `path` for writing (and for reading when
/// `read`), creating it as [`RECORDING_FILE_MODE`] when it does not exist.
///
/// A new file is created exclusively (`O_EXCL`), so it gets its mode from the
/// `open(2)` that creates it. An existing file is opened as it is (a symbolic
/// link is followed, as before) and then narrowed with [`narrow_to_owner`],
/// before the caller writes anything into it. Returns whether the file was
/// created.
///
/// # Errors
///
/// The file could not be created or opened, or it exists with a mode that
/// [`narrow_to_owner`] could not narrow.
pub fn open_owner_only(path: &Path, read: bool) -> io::Result<(File, bool)> {
    match private_open_options().read(read).write(true).create_new(true).open(path) {
        Ok(file) => Ok((file, true)),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let file = OpenOptions::new().read(read).write(true).open(path)?;
            narrow_to_owner(&file).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!(
                        "{} is readable by other users and its mode cannot be narrowed \
                         (is it owned by another user?): {error}",
                        path.display()
                    ),
                )
            })?;
            Ok((file, false))
        }
        Err(error) => Err(error),
    }
}

/// Open `path` as an empty owner-only file for writing: create it
/// ([`open_owner_only`]), or narrow the file that exists and only then
/// truncate it, so its old contents are not lost when it cannot be narrowed.
///
/// # Errors
///
/// As [`open_owner_only`], or the existing file could not be truncated.
pub fn create_owner_only(path: &Path) -> io::Result<File> {
    let (file, created) = open_owner_only(path, false)?;
    if !created {
        file.set_len(0)?;
    }
    Ok(file)
}

/// Replace the contents of the file at `path` with `bytes`, as an owner-only
/// file ([`create_owner_only`]). Not atomic, like [`std::fs::write`].
///
/// # Errors
///
/// As [`create_owner_only`], or the bytes could not be written.
pub fn write_owner_only(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    create_owner_only(path)?.write_all(bytes)
}
