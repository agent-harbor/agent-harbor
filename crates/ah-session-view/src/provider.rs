// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Copy-on-write providers: how a baseline is captured immutably and how a
//! session instance is cloned from it in time independent of its size.
//!
//! The production provider is ZFS through the snapshots daemon
//! ([`ZfsDaemonProvider`]): the baseline is an owned snapshot of the dataset
//! that holds the prepared directory, each instance an owned clone of that
//! snapshot, mounted by the daemon; it exists only on Unix. A provider
//! without same-filesystem copy-on-write clones has no [`CowProvider`];
//! preparation then takes the fallback path (`crate::view`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::SessionViewError;

// The ZFS provider talks to the snapshots daemon over its Unix socket, and
// the daemon's client exists only on Unix (`ah_fs_snapshots_daemon::client`
// is `#[cfg(unix)]`). Elsewhere there is no copy-on-write provider, so
// preparation takes the fallback path (`specs/Workspace-Repositories.md`
// § "Full workspace starting points and session views").
#[cfg(unix)]
mod zfs;
#[cfg(unix)]
pub use zfs::ZfsDaemonProvider;

/// An instance cloned from a baseline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClonedInstance {
    /// The instance's workspace root: the baseline's content, writable.
    pub root: PathBuf,
    /// The provider's handle, recorded so cleanup can destroy the instance
    /// after a crash.
    pub handle: Value,
}

/// A provider of same-filesystem copy-on-write clones.
pub trait CowProvider: Send + Sync {
    /// The provider's name as sessions report it (`zfs`, `btrfs`, ...).
    fn name(&self) -> &str;

    /// Capture the prepared directory `root` as the immutable baseline
    /// `baseline_id`. Returns the image handle.
    fn capture_baseline(&self, baseline_id: &str, root: &Path) -> Result<Value, SessionViewError>;

    /// The handle [`Self::clone_instance`] will return for `instance_id`,
    /// known before the clone exists. Preparation records it first, so a
    /// crash during the clone still leaves a handle cleanup can destroy.
    fn planned_instance_handle(
        &self,
        image: &Value,
        instance_id: &str,
    ) -> Result<Value, SessionViewError>;

    /// Clone instance `instance_id` from the baseline image `image`.
    fn clone_instance(
        &self,
        image: &Value,
        instance_id: &str,
    ) -> Result<ClonedInstance, SessionViewError>;

    /// Destroy an instance by its handle. Destroying one that is already
    /// gone succeeds.
    fn destroy_instance(&self, handle: &Value) -> Result<(), SessionViewError>;

    /// Release a baseline image. Releasing one that is already gone succeeds.
    fn release_baseline(&self, image: &Value) -> Result<(), SessionViewError>;

    /// Paths through which the provider exposes private copies of a
    /// baseline: snapshot directories (`.zfs/snapshot`) and the directory
    /// that holds every instance. Hidden on hosted executors; a session's own
    /// instance root, a writable path below one of them, stays reachable.
    fn private_copy_paths(&self, image: &Value) -> Vec<PathBuf>;

    /// Paths an instance's clone exposes beyond the instance root: a clone
    /// that holds more than the baseline's directory (a ZFS clone is a clone
    /// of the whole dataset the baseline was captured from) answers its
    /// clone's root, so a hosted session hides the rest of the clone while
    /// its own root, a writable path below, stays reachable. A provider whose
    /// instance is exactly the baseline's directory answers nothing.
    fn instance_private_paths(&self, _image: &Value, _instance_root: &Path) -> Vec<PathBuf> {
        Vec::new()
    }
}
