// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A memory-backed private directory for the files GuiAssert's contract
//! needs: a capture is written to a path, and OCR and SSIM read paths.
//!
//! Excluded content must never be written to disk (SAA-AREQ5). GuiAssert's
//! `screenshot` writes the raw frame, which may still show a secure field or
//! a private window that overlaps the captured one, to the `--out` path it is
//! given (and its partial file beside it). So every such path is in a
//! directory on **tmpfs or ramfs** that only this user can open, the raw
//! frame is read into memory and unlinked as soon as the verb returns, and
//! only redacted frames are ever written back (for OCR and SSIM). GuiAssert
//! children also get `TMPDIR` pointed here, so the OCR engine's own scratch
//! (Tesseract's result file) stays in memory too. A host without a
//! memory-backed directory gets no pixels at all
//! ([`StagingError::NotMemoryBacked`]): the capture falls back to text
//! rather than stage a frame on disk.
//!
//! Linux `statfs(2)` filesystem magic numbers:
//! <https://man7.org/linux/man-pages/man2/statfs.2.html>.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Why no staging directory is available.
#[derive(Debug, thiserror::Error)]
pub enum StagingError {
    /// No candidate directory is on tmpfs or ramfs.
    #[error("no memory-backed directory for capture staging (tried {tried})")]
    NotMemoryBacked { tried: String },
    #[error("capture staging: {0}")]
    Io(#[from] std::io::Error),
}

/// A private (0700) directory on a memory-backed filesystem, removed with
/// everything in it on drop.
#[derive(Debug)]
pub struct MemoryStaging {
    dir: PathBuf,
    next: AtomicU64,
}

/// Whether `path` is on tmpfs or ramfs.
pub fn is_memory_backed(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        use nix::sys::statfs::{FsType, TMPFS_MAGIC, statfs};
        // `RAMFS_MAGIC` from <linux/magic.h>; nix does not export it.
        const RAMFS_MAGIC: FsType = FsType(0x8584_58f6);
        statfs(path)
            .map(|fs| {
                let kind = fs.filesystem_type();
                kind == TMPFS_MAGIC || kind == RAMFS_MAGIC
            })
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

impl MemoryStaging {
    /// A staging directory under the first memory-backed candidate:
    /// `$XDG_RUNTIME_DIR` (tmpfs on systemd hosts), then `/dev/shm`.
    pub fn create() -> Result<Self, StagingError> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            candidates.push(PathBuf::from(runtime));
        }
        candidates.push(PathBuf::from("/dev/shm"));
        for parent in &candidates {
            if parent.is_dir() && is_memory_backed(parent) {
                return Self::create_in(parent);
            }
        }
        Err(StagingError::NotMemoryBacked {
            tried: candidates
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
        })
    }

    /// A staging directory under `parent`, which must be memory-backed.
    pub fn create_in(parent: &Path) -> Result<Self, StagingError> {
        if !is_memory_backed(parent) {
            return Err(StagingError::NotMemoryBacked {
                tried: parent.display().to_string(),
            });
        }
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let dir = parent.join(format!("ah-capture-{}-{nonce:x}", std::process::id()));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        // `create`, not `create_all`: an existing directory of that name is
        // somebody else's and is refused.
        builder.create(&dir)?;
        Ok(Self {
            dir,
            next: AtomicU64::new(0),
        })
    }

    /// The directory.
    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// A fresh path in the directory with extension `ext`; the file (if one
    /// is created there) is removed when the returned guard drops.
    pub fn file(&self, ext: &str) -> StagedPath {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        StagedPath(self.dir.join(format!("f{n}.{ext}")))
    }
}

impl Drop for MemoryStaging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A path in a [`MemoryStaging`] directory whose file is removed on drop.
#[derive(Debug)]
pub struct StagedPath(PathBuf);

impl StagedPath {
    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Write `bytes` (mode 0600).
    pub fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write as _;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        options.open(&self.0)?.write_all(bytes)
    }

    /// Read the file into memory and remove it.
    pub fn take(self) -> std::io::Result<Vec<u8>> {
        let bytes = std::fs::read(&self.0);
        let _ = std::fs::remove_file(&self.0);
        bytes
    }
}

impl Drop for StagedPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "linux")]
    fn staging_is_private_memory_backed_and_cleaned_up() {
        let staging = MemoryStaging::create_in(Path::new("/dev/shm")).expect("/dev/shm is tmpfs");
        let dir = staging.path().to_path_buf();
        assert!(is_memory_backed(&dir));
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let file = staging.file("png");
        file.write(b"x").unwrap();
        let kept = file.path().to_path_buf();
        assert_eq!(
            std::fs::metadata(&kept).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(file.take().unwrap(), b"x");
        assert!(!kept.exists(), "take removes the file");
        let dropped = staging.file("png");
        dropped.write(b"y").unwrap();
        let dropped_path = dropped.path().to_path_buf();
        drop(dropped);
        assert!(!dropped_path.exists());
        drop(staging);
        assert!(!dir.exists(), "the directory goes with the staging");
    }

    #[test]
    fn a_disk_directory_is_refused() {
        // The crate's own source directory is on the disk the checkout is on,
        // never on tmpfs.
        let source = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(!is_memory_backed(source));
        assert!(matches!(
            MemoryStaging::create_in(source),
            Err(StagingError::NotMemoryBacked { .. })
        ));
    }
}
