// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The stateless proxy mode (FHA-AREQ9 of
//! `specs/Durable-Execution-State-and-HA.md` § 10; FHA-M12): `serve-remote
//! --stateless` keeps its state directory in RAM, so a host that loses
//! power, or a second proxy that is mostly idle, writes nothing to its disk
//! and keeps no SQLite or WAL there. Startup refuses a state directory that
//! is not on a RAM-backed filesystem (tmpfs or ramfs): a stateless proxy on
//! a disk path would quietly be a stateful one.

use std::path::Path;

/// The filesystem a directory lives on, as far as the stateless mode cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateFilesystem {
    /// RAM-backed: `tmpfs` or `ramfs`, named.
    Ram(&'static str),
    /// Anything else, with its `statfs` magic number in hex.
    Other(String),
}

impl StateFilesystem {
    /// Whether the directory's contents live only in RAM.
    pub fn is_ram(&self) -> bool {
        matches!(self, Self::Ram(_))
    }
}

impl std::fmt::Display for StateFilesystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ram(name) => f.write_str(name),
            Self::Other(magic) => write!(
                f,
                "a filesystem that is not RAM-backed (statfs type {magic})"
            ),
        }
    }
}

/// `statfs(2)` magic numbers of the RAM-backed filesystems
/// (`linux/magic.h`).
#[cfg(target_os = "linux")]
const RAM_FILESYSTEMS: [(i64, &str); 2] = [(0x0102_1994, "tmpfs"), (0x8584_58f6, "ramfs")];

/// The filesystem `dir` (which must exist) is on.
#[cfg(target_os = "linux")]
pub fn state_filesystem(dir: &Path) -> std::io::Result<StateFilesystem> {
    use std::os::unix::ffi::OsStrExt as _;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "a NUL in the path"))?;
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is a NUL-terminated string and `stat` a writable
    // `statfs` that outlives the call.
    if unsafe { libc::statfs(path.as_ptr(), &mut stat) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    #[allow(clippy::unnecessary_cast)] // `f_type`'s width differs by target.
    let magic = stat.f_type as i64;
    Ok(
        RAM_FILESYSTEMS.iter().find(|(known, _)| *known == magic).map_or_else(
            || StateFilesystem::Other(format!("{magic:#x}")),
            |(_, name)| StateFilesystem::Ram(name),
        ),
    )
}

/// Outside Linux the mode is not offered: there is no tmpfs to require.
#[cfg(not(target_os = "linux"))]
pub fn state_filesystem(_dir: &Path) -> std::io::Result<StateFilesystem> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "the stateless proxy mode needs Linux (a tmpfs state directory)",
    ))
}
