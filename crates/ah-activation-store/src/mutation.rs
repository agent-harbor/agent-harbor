// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One permanent kernel-lock identity for cooperating activation-store actors.
//! Never unlink this file: doing so would split old and new holders into two
//! independent lock domains. A fresh non-inherited std File is opened for each
//! acquisition (never cloned), and process death releases its kernel lock.
//! https://doc.rust-lang.org/std/fs/struct.File.html#method.lock

use super::{ActivationStoreError, canonicalize, is_redirect};
use std::fs::{self, File, OpenOptions};
use std::path::Path;

pub(super) struct MutationGuard {
    // Field order keeps the namespace pinned until the lock handle is closed.
    _lock: File,
    _namespace: Vec<File>,
}

impl MutationGuard {
    pub(super) fn acquire(root: &Path) -> Result<Self, ActivationStoreError> {
        let path = root.join(".activation-mutation.lock");
        let io_error = |source| ActivationStoreError::Io {
            op: "acquire activation mutation gate",
            path: path.clone(),
            source,
        };
        #[cfg(windows)]
        let mut namespace = Vec::new();
        #[cfg(not(windows))]
        let namespace = Vec::new();
        for directory in root.ancestors() {
            if directory.parent().is_none() {
                continue;
            }
            let metadata = fs::symlink_metadata(directory).map_err(&io_error)?;
            if is_redirect(&metadata) || !metadata.is_dir() {
                return Err(ActivationStoreError::UnsafeManagedPath {
                    path: directory.to_path_buf(),
                });
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                // BACKUP_SEMANTICS + no FILE_SHARE_DELETE: hold the canonical
                // directory namespace without inheritable handles or elevation.
                namespace.push(
                    OpenOptions::new()
                        .read(true)
                        .share_mode(3)
                        .custom_flags(0x0200_0000)
                        .open(directory)
                        .map_err(&io_error)?,
                );
            }
        }
        reject_redirect(&path)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(3);
        }
        let lock = options.open(&path).map_err(&io_error)?;
        lock.lock().map_err(&io_error)?;
        reject_redirect(&path)?;
        if canonicalize(&path)?.parent() != Some(root) {
            return Err(ActivationStoreError::UnsafeManagedPath { path });
        }
        Ok(Self {
            _lock: lock,
            _namespace: namespace,
        })
    }
}

fn reject_redirect(path: &Path) -> Result<(), ActivationStoreError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if is_redirect(&metadata) || !metadata.is_file() => {
            Err(ActivationStoreError::UnsafeManagedPath {
                path: path.to_path_buf(),
            })
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(ActivationStoreError::Io {
            op: "inspect activation mutation gate",
            path: path.to_path_buf(),
            source,
        }),
    }
}
