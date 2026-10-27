// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! On-disk layout for the local vault.
//!
//! The vault extends the existing `ah-credentials` tree
//! (`{config-dir}/credentials/`) purely additively, under a `vault/`
//! subdirectory, matching the design's *Storage Layout and Configuration*:
//!
//! ```text
//! {config-dir}/credentials/
//! ├── accounts.toml              # existing registry (UNCHANGED shape)
//! ├── keys/{account}/{agent}.json|.enc   # existing registry payloads (UNCHANGED)
//! ├── vault/
//! │   ├── umk.json               # wrapped UMK + wrapped identity private keys + KDF params
//! │   ├── identity/              # (reserved) per-device wrapped identity material
//! │   ├── objects/              # sealed credential objects (ciphertext + header)
//! │   ├── wrapped/               # (reserved) wrapped DEKs / Team Keys / per-device UMK
//! │   ├── teams/                 # (reserved) team membership (M6)
//! │   └── sync-state.toml        # object versions, epochs, last-sync cursor
//! └── temp/
//! ```
//!
//! Nothing here touches `accounts.toml`, `keys/`, or `temp/`; if the `vault/`
//! directory does not exist the credentials registry behaves exactly as before.

use std::path::{Path, PathBuf};

/// Resolves and lazily creates the vault directory tree under a given
/// credentials storage directory (the same directory `ah-credentials`'
/// `CredentialsConfig::storage_dir()` resolves to).
#[derive(Clone, Debug)]
pub struct VaultPaths {
    /// `{config-dir}/credentials` — the credentials storage root.
    credentials_dir: PathBuf,
}

/// File name of the wrapped-UMK blob; its presence is the "vault initialized"
/// (i.e. "logged in") sentinel.
pub const UMK_FILE: &str = "umk.json";
/// File name of the sync-state ledger.
pub const SYNC_STATE_FILE: &str = "sync-state.toml";
/// Subdirectory holding sealed credential objects.
pub const OBJECTS_DIR: &str = "objects";
/// File name of the device roster (per-device public keys + wrapped UMK).
pub const DEVICES_FILE: &str = "devices.json";
/// File name recording this host's own device id (so it knows which roster
/// entry is "self" and which wrapped-UMK to unwrap with the device keypair).
pub const THIS_DEVICE_FILE: &str = "this-device.json";

/// File name of a posted, unanswered device enrollment request (written by a
/// joining host before it has a vault; removed once it joins or the request is
/// gone from the relay).
pub const PENDING_ENROLLMENT_FILE: &str = "pending-enrollment.json";
/// File name recording the co-enrolled non-passphrase unlock backends (OS
/// keystore / TPM / passkey-PRF), each carrying the UMK wrapped under that
/// backend's Root Unlock Key (milestone M5).
pub const UNLOCK_CONFIG_FILE: &str = "unlock.json";
/// File name of the recovery configuration (`vault/recovery.json`): the
/// Emergency-Kit wrapping of the UMK, the optional Shamir shard policy, the
/// opt-in org-escrow entry, and the recovery audit trail (milestone M11).
pub const RECOVERY_CONFIG_FILE: &str = "recovery.json";
/// Subdirectory holding per-team membership + wrapped Team Key state
/// (`vault/teams/<team>/`), milestone M6.
pub const TEAMS_DIR: &str = "teams";
/// File name (inside `vault/teams/<team>/`) recording a team's membership,
/// per-member wrapped Team Keys, and the current key epoch (milestone M6).
pub const TEAM_STATE_FILE: &str = "team.json";

impl VaultPaths {
    /// Construct from the credentials storage directory (e.g.
    /// `~/.config/agent-harbor/credentials`).
    pub fn new(credentials_dir: impl Into<PathBuf>) -> Self {
        Self {
            credentials_dir: credentials_dir.into(),
        }
    }

    /// The credentials storage root (`{config-dir}/credentials`).
    pub fn credentials_dir(&self) -> &Path {
        &self.credentials_dir
    }

    /// The `vault/` root.
    pub fn vault_dir(&self) -> PathBuf {
        self.credentials_dir.join("vault")
    }

    /// The wrapped-UMK blob path (`vault/umk.json`). Presence == initialized.
    pub fn umk_file(&self) -> PathBuf {
        self.vault_dir().join(UMK_FILE)
    }

    /// The sealed-objects directory (`vault/objects/`).
    pub fn objects_dir(&self) -> PathBuf {
        self.vault_dir().join(OBJECTS_DIR)
    }

    /// Path of a single sealed object given its id (`vault/objects/<id>.json`).
    pub fn object_file(&self, object_id: &str) -> PathBuf {
        self.objects_dir().join(format!("{object_id}.json"))
    }

    /// The sync-state ledger path (`vault/sync-state.toml`).
    pub fn sync_state_file(&self) -> PathBuf {
        self.vault_dir().join(SYNC_STATE_FILE)
    }

    /// The device roster path (`vault/devices.json`): the set of enrolled
    /// devices, each with its public keys and the UMK wrapped to it.
    pub fn devices_file(&self) -> PathBuf {
        self.vault_dir().join(DEVICES_FILE)
    }

    /// Path recording this host's own device id + wrapped device keypair
    /// (`vault/this-device.json`).
    pub fn this_device_file(&self) -> PathBuf {
        self.vault_dir().join(THIS_DEVICE_FILE)
    }

    /// Path of the device enrollment request this host posted and is waiting
    /// on (`vault/pending-enrollment.json`): the request and its keypair, the
    /// private half sealed under the passphrase like `this-device.json`'s.
    pub fn pending_enrollment_file(&self) -> PathBuf {
        self.vault_dir().join(PENDING_ENROLLMENT_FILE)
    }

    /// Path of the co-enrolled unlock-backend configuration
    /// (`vault/unlock.json`): the set of non-passphrase backends (OS keystore /
    /// TPM / passkey-PRF) plus the UMK wrapped under each backend's Root Unlock
    /// Key (milestone M5).
    pub fn unlock_config_file(&self) -> PathBuf {
        self.vault_dir().join(UNLOCK_CONFIG_FILE)
    }

    /// The recovery-configuration path (`vault/recovery.json`): the Emergency
    /// Kit wrapping of the UMK, Shamir shards, opt-in org escrow, and the
    /// recovery audit trail (milestone M11).
    pub fn recovery_config_file(&self) -> PathBuf {
        self.vault_dir().join(RECOVERY_CONFIG_FILE)
    }

    /// The teams root (`vault/teams/`), milestone M6.
    pub fn teams_dir(&self) -> PathBuf {
        self.vault_dir().join(TEAMS_DIR)
    }

    /// A single team's directory (`vault/teams/<team>/`). The `team` argument is
    /// sanitized to a single path component by the caller (see
    /// [`crate::team::sanitize_team_id`]).
    pub fn team_dir(&self, team: &str) -> PathBuf {
        self.teams_dir().join(team)
    }

    /// A single team's state file (`vault/teams/<team>/team.json`): membership,
    /// per-member wrapped Team Keys, and the current key epoch (milestone M6).
    pub fn team_state_file(&self, team: &str) -> PathBuf {
        self.team_dir(team).join(TEAM_STATE_FILE)
    }

    /// True iff a vault has been initialized here (the wrapped UMK exists).
    /// This is the single source of truth for "logged in vs. logged out".
    pub fn is_initialized(&self) -> bool {
        self.umk_file().is_file()
    }
}
