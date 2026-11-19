// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Copy-on-write providers: how a baseline is captured immutably and how a
//! session instance is cloned from it in time independent of its size.
//!
//! The production provider is ZFS through the snapshots daemon
//! ([`ZfsDaemonProvider`]): the baseline is an owned snapshot of the dataset
//! that holds the prepared directory, each instance an owned clone of that
//! snapshot, mounted by the daemon. A provider without same-filesystem
//! copy-on-write clones has no [`CowProvider`]; preparation then takes the
//! fallback path (`crate::view`).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_fs_snapshots_daemon::types::{
    ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, ZFS_LIFECYCLE_RETAINED_SNAPSHOT, ZfsExactResourcePolicy,
    ZfsResourceIdentity,
};
use ah_process_output::ReliableOutput;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::SessionViewError;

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

/// ZFS through the snapshots daemon.
///
/// Every resource carries the daemon's ownership identity (`ah:owner`,
/// `ah:branch`, `ah:lease-id`, `ah:lifecycle`) in its creating command, so a
/// crash leaves nothing anonymous: an instance clone is an
/// `ephemeral-workspace` the expired-lease reaper reclaims, a baseline
/// snapshot is a `retained-snapshot` that only an explicit release removes.
pub struct ZfsDaemonProvider {
    client: DaemonClient,
    owner: String,
    lease_secs: u64,
}

/// The baseline image of [`ZfsDaemonProvider`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ZfsImage {
    dataset: String,
    snapshot: String,
    mountpoint: PathBuf,
    /// The baseline directory relative to the dataset's mountpoint.
    relative: PathBuf,
    branch: String,
    lease_id: String,
}

/// The instance handle of [`ZfsDaemonProvider`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ZfsInstance {
    clone: String,
    branch: String,
    lease_id: String,
}

impl ZfsDaemonProvider {
    /// A provider over the daemon at `client`, creating resources owned by
    /// `owner` (the deployment id) whose instance leases last `lease_secs`.
    pub fn new(client: DaemonClient, owner: impl Into<String>, lease_secs: u64) -> Self {
        Self {
            client,
            owner: owner.into(),
            lease_secs,
        }
    }

    fn identity(&self, branch: &str, lease_id: &str, lifecycle: &str) -> ZfsResourceIdentity {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        ZfsResourceIdentity {
            owner: self.owner.clone().into_bytes(),
            branch: branch.as_bytes().to_vec(),
            lease_id: lease_id.as_bytes().to_vec(),
            lease_expires_epoch: now + self.lease_secs,
            lifecycle: lifecycle.as_bytes().to_vec(),
        }
    }

    fn policy(&self, branch: &str, lease_id: &str, lifecycle: &str) -> ZfsExactResourcePolicy {
        ZfsExactResourcePolicy {
            owner: self.owner.clone().into_bytes(),
            branch: branch.as_bytes().to_vec(),
            lease_id: lease_id.as_bytes().to_vec(),
            lifecycle: lifecycle.as_bytes().to_vec(),
        }
    }

    /// The clone, branch and lease names of instance `instance_id`: a
    /// sibling of the baseline's dataset (`<dataset>-ah_…`), the name shape
    /// the daemon's allowlist and the test-pool guard both accept.
    fn instance(image: &ZfsImage, instance_id: &str) -> ZfsInstance {
        ZfsInstance {
            clone: format!("{}-ah_wa3_{instance_id}", image.dataset),
            branch: format!("wa3-instance-{instance_id}"),
            lease_id: format!("wa3-instance-{instance_id}"),
        }
    }

    /// The mounted ZFS filesystem holding `path`: the one whose mountpoint
    /// is the longest prefix of it.
    fn dataset_of(path: &Path) -> Result<(String, PathBuf), SessionViewError> {
        let output = std::process::Command::new("zfs")
            .args([
                "list",
                "-H",
                "-t",
                "filesystem",
                "-o",
                "name,mountpoint,mounted",
            ])
            .reliable_output()
            .map_err(|error| provider_error(format!("zfs list: {error}")))?;
        if !output.status.success() {
            return Err(provider_error(format!(
                "zfs list failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        text.lines()
            .filter_map(|line| {
                let mut fields = line.split('\t');
                let name = fields.next()?;
                let mountpoint = PathBuf::from(fields.next()?);
                (fields.next()? == "yes"
                    && mountpoint.is_absolute()
                    && path.starts_with(&mountpoint))
                .then(|| (name.to_string(), mountpoint))
            })
            .max_by_key(|(_, mountpoint)| mountpoint.components().count())
            .ok_or_else(|| {
                provider_error(format!(
                    "{} is not on a mounted ZFS dataset",
                    path.display()
                ))
            })
    }
}

fn provider_error(message: String) -> SessionViewError {
    SessionViewError::Provider(message)
}

fn decode<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, SessionViewError> {
    serde_json::from_value(value.clone())
        .map_err(|error| provider_error(format!("unreadable provider handle: {error}")))
}

impl CowProvider for ZfsDaemonProvider {
    fn name(&self) -> &str {
        "zfs"
    }

    fn capture_baseline(&self, baseline_id: &str, root: &Path) -> Result<Value, SessionViewError> {
        let (dataset, mountpoint) = Self::dataset_of(root)?;
        let relative = root.strip_prefix(&mountpoint).map(Path::to_path_buf).unwrap_or_default();
        let branch = format!("wa3-baseline-{baseline_id}");
        let lease_id = format!("wa3-baseline-{baseline_id}");
        let snapshot = format!("{dataset}@ah_wa3_{baseline_id}");
        self.client
            .snapshot_zfs_owned(
                &dataset,
                &snapshot,
                self.identity(&branch, &lease_id, ZFS_LIFECYCLE_RETAINED_SNAPSHOT),
            )
            .map_err(|error| provider_error(format!("snapshot {snapshot}: {error}")))?;
        serde_json::to_value(ZfsImage {
            dataset,
            snapshot,
            mountpoint,
            relative,
            branch,
            lease_id,
        })
        .map_err(|error| provider_error(error.to_string()))
    }

    fn planned_instance_handle(
        &self,
        image: &Value,
        instance_id: &str,
    ) -> Result<Value, SessionViewError> {
        let image: ZfsImage = decode(image)?;
        serde_json::to_value(Self::instance(&image, instance_id))
            .map_err(|error| provider_error(error.to_string()))
    }

    fn clone_instance(
        &self,
        image: &Value,
        instance_id: &str,
    ) -> Result<ClonedInstance, SessionViewError> {
        let image: ZfsImage = decode(image)?;
        let ZfsInstance {
            clone,
            branch,
            lease_id,
        } = Self::instance(&image, instance_id);
        let mountpoint = self
            .client
            .clone_zfs_owned(
                &image.snapshot,
                &clone,
                self.identity(&branch, &lease_id, ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE),
            )
            .map_err(|error| provider_error(format!("clone {clone}: {error}")))?
            .ok_or_else(|| provider_error(format!("clone {clone} has no mountpoint")))?;
        let handle = serde_json::to_value(ZfsInstance {
            clone,
            branch,
            lease_id,
        })
        .map_err(|error| provider_error(error.to_string()))?;
        Ok(ClonedInstance {
            root: PathBuf::from(mountpoint).join(&image.relative),
            handle,
        })
    }

    fn destroy_instance(&self, handle: &Value) -> Result<(), SessionViewError> {
        let instance: ZfsInstance = decode(handle)?;
        let policy = || {
            self.policy(
                &instance.branch,
                &instance.lease_id,
                ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE,
            )
        };
        let present = self
            .client
            .zfs_exact_target_present(&instance.clone, policy())
            .map_err(|error| provider_error(format!("query {}: {error}", instance.clone)))?;
        if !present {
            return Ok(());
        }
        // Unmounting a clone that is not mounted is not an error worth
        // stopping for; the delete below is what must succeed.
        let _ = self.client.unmount_zfs_exact(&instance.clone, policy());
        self.client
            .delete_zfs_exact(&instance.clone, policy())
            .map_err(|error| provider_error(format!("destroy {}: {error}", instance.clone)))
    }

    fn release_baseline(&self, image: &Value) -> Result<(), SessionViewError> {
        let image: ZfsImage = decode(image)?;
        let policy = || {
            self.policy(
                &image.branch,
                &image.lease_id,
                ZFS_LIFECYCLE_RETAINED_SNAPSHOT,
            )
        };
        let present = self
            .client
            .zfs_exact_target_present(&image.snapshot, policy())
            .map_err(|error| provider_error(format!("query {}: {error}", image.snapshot)))?;
        if !present {
            return Ok(());
        }
        self.client
            .delete_zfs_exact(&image.snapshot, policy())
            .map_err(|error| provider_error(format!("release {}: {error}", image.snapshot)))
    }

    fn private_copy_paths(&self, image: &Value) -> Vec<PathBuf> {
        decode::<ZfsImage>(image)
            .map(|image| vec![image.mountpoint.join(".zfs").join("snapshot")])
            .unwrap_or_default()
    }

    /// The clone's mountpoint: the instance root is
    /// `<clone mountpoint>/<baseline directory relative to the dataset>`,
    /// and everything else in the clone is the rest of the dataset as it was
    /// when the baseline was captured (other baselines, the preparer's
    /// state).
    fn instance_private_paths(&self, image: &Value, instance_root: &Path) -> Vec<PathBuf> {
        let Ok(image) = decode::<ZfsImage>(image) else {
            return Vec::new();
        };
        let mut clone_root = instance_root.to_path_buf();
        for _ in image.relative.components() {
            if !clone_root.pop() {
                return Vec::new();
            }
        }
        if instance_root.strip_prefix(&clone_root).ok() != Some(image.relative.as_path()) {
            return Vec::new();
        }
        vec![clone_root]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(relative: &str) -> Value {
        serde_json::to_value(ZfsImage {
            dataset: "pool/ds".into(),
            snapshot: "pool/ds@ah_wa3_b".into(),
            mountpoint: PathBuf::from("/pool/ds"),
            relative: PathBuf::from(relative),
            branch: "b".into(),
            lease_id: "l".into(),
        })
        .unwrap()
    }

    /// NSP4: a ZFS instance hides the rest of its clone: the clone's root is
    /// the instance root without the baseline's dataset-relative path; an
    /// instance root that does not end in that path answers nothing.
    #[test]
    fn zfs_instance_private_paths_are_the_clone_root() {
        let provider = ZfsDaemonProvider::new(
            DaemonClient::with_socket_path(Path::new("/nonexistent")),
            "o",
            1,
        );
        let root = Path::new("/mnt/clones/c1/tmp/state/roots/b1");
        assert_eq!(
            provider.instance_private_paths(&image("tmp/state/roots/b1"), root),
            vec![PathBuf::from("/mnt/clones/c1")]
        );
        assert!(provider.instance_private_paths(&image("other/b1"), root).is_empty());
        assert_eq!(
            provider.instance_private_paths(&image(""), Path::new("/mnt/clones/c1")),
            vec![PathBuf::from("/mnt/clones/c1")]
        );
    }
}
