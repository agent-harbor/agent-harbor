// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The journals that keep a handover recoverable at every step
//! (`specs/Vault-Account-Registry.md` § Handover keeps one holder and a
//! recoverable copy, decision Q72, applied per credential by decision Q92 of
//! `specs/Vault-Account-Credentials.md`).
//!
//! A handover moves one non-reusable credential from the handing device D
//! to the target T. Each end keeps a journal next to the credential's key
//! file, in the style of the refresh journal (atomic write, `fsync`, mode
//! `0600`, no secret):
//!
//! - D: the **handover journal** `keys/<account>/.<agent>.handover.json`,
//!   steps `started` (D2), `sealed` (D4) and `uploaded` (D5). It records the
//!   name the key file is retired under **before** the rename (D3).
//! - T: the **intake journal** `keys/<account>/.<agent>.intake.json`, steps
//!   `opened` (T1) and `stored` (T2).
//!
//! The names are the approved ones for a credential at the legacy key path
//! (`keys/<account>/<agent>.json`), which is where every credential this
//! release records keeps its secret.
//!
//! What a later `push`, `pull`, `sync` or background pass does with a
//! journal it finds is [`handover_recovery`] and [`intake_recovery`]:
//!
//! | Interrupted after | Holders | Recovery |
//! | --- | --- | --- |
//! | D1-D2 (`started`, key file untouched) | D | the journal is dropped; the next push starts over |
//! | D3 (`started`, key file retired) | none | D reseals from the retired file and uploads |
//! | D4-D5 (`sealed`) | none | D uploads what is missing |
//! | T1 (`opened`) | none | T opens the handover object again |
//! | T2 (`stored`) | T | T publishes `held` and tombstones the handover object |
//!
//! At no point do two devices hold a non-retired copy (D stops at D3, T
//! starts at T2), and a restorable copy always exists: D's retired file or
//! the handover object until T stores the login, T's key file after.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::CredentialsConfig;
use crate::storage::{
    atomic_write_private_file, create_dir_with_permissions, credential_file_path,
};
use crate::types::{AgentSoftware, HolderRecord};

use super::entry::HolderCustody;

/// The `format` of a handover journal.
pub const HANDOVER_JOURNAL_FORMAT: &str = "ah-handover-journal/v1";

/// The `format` of an intake journal.
pub const INTAKE_JOURNAL_FORMAT: &str = "ah-intake-journal/v1";

/// The steps of the handing device (Q72, D2-D5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HandoverStep {
    /// D2: the journal is written; D3 retires the copies next.
    Started,
    /// D4: the handover object and the pending entry are sealed locally.
    Sealed,
    /// D5: both are uploaded; the journal goes when the target holds it.
    Uploaded,
}

/// The handing device's journal. No secret: the refresh token only as its
/// SHA-256.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoverJournal {
    /// Always [`HANDOVER_JOURNAL_FORMAT`].
    pub format: String,
    /// The credential handed over.
    pub credential_id: String,
    /// The target device.
    pub target: String,
    /// When the handover started.
    pub started_at: DateTime<Utc>,
    /// SHA-256 of the refresh token handed over.
    pub refresh_token_sha256: String,
    /// The last step completed.
    pub step: HandoverStep,
    /// The file name (in the account's key directory) the key file is
    /// retired under, recorded before the rename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_key_file: Option<String>,
}

/// The target's steps (Q72, T1-T2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IntakeStep {
    /// T1: the handover object is opened; nothing is stored.
    Opened,
    /// T2: the key file and the holder record are written; the proxy serves
    /// it from here.
    Stored,
}

/// The target's journal. No secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntakeJournal {
    /// Always [`INTAKE_JOURNAL_FORMAT`].
    pub format: String,
    /// The handover object taken.
    pub object_id: String,
    /// The credential taken, when the vault named it.
    #[serde(default)]
    pub credential_id: String,
    /// The device it came from.
    #[serde(default)]
    pub handover_from: String,
    /// SHA-256 of the refresh token taken.
    pub refresh_token_sha256: String,
    /// The last step completed.
    pub step: IntakeStep,
}

/// The key directory of the account `(name, agent)`.
fn key_dir(config: &CredentialsConfig, name: &str, agent: AgentSoftware) -> crate::Result<PathBuf> {
    let key_file = credential_file_path(config, name, &agent, false)?;
    key_file
        .parent()
        .map(Path::to_path_buf)
        .ok_or(crate::Error::PermissionDenied(key_file))
}

/// `keys/<name>/.<agent>.handover.json`.
pub fn handover_journal_path(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
) -> crate::Result<PathBuf> {
    Ok(key_dir(config, name, agent)?.join(format!(".{}.handover.json", agent.cli_arg())))
}

/// `keys/<name>/.<agent>.intake.json`.
pub fn intake_journal_path(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
) -> crate::Result<PathBuf> {
    Ok(key_dir(config, name, agent)?.join(format!(".{}.intake.json", agent.cli_arg())))
}

async fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> crate::Result<Option<T>> {
    match tokio::fs::read(path).await {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn write_json<T: Serialize>(path: &Path, value: &T) -> crate::Result<()> {
    // `keys/<name>/`, and the credentials directories above it when they are
    // missing: owner-only, like every credential directory, since their
    // listing names the accounts (`create_dir_with_permissions`; audit-mgr #638).
    if let Some(parent) = path.parent() {
        create_dir_with_permissions(parent, 0o700).await?;
    }
    atomic_write_private_file(path, &serde_json::to_vec(value)?).await
}

/// Remove `path` and `fsync` its directory, so the removal survives a
/// crash. A missing file is not an error.
async fn remove_synced(path: &Path) -> crate::Result<()> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        let parent = parent.to_path_buf();
        tokio::task::spawn_blocking(move || std::fs::File::open(parent)?.sync_all())
            .await
            .map_err(|error| std::io::Error::other(format!("directory sync task: {error}")))??;
    }
    Ok(())
}

/// The handover journal of `(name, agent)`, if any.
pub async fn read_handover_journal(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
) -> crate::Result<Option<HandoverJournal>> {
    read_json(&handover_journal_path(config, name, agent)?).await
}

/// Write the handover journal of `(name, agent)`.
pub async fn write_handover_journal(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
    journal: &HandoverJournal,
) -> crate::Result<()> {
    write_json(&handover_journal_path(config, name, agent)?, journal).await
}

/// Remove the handover journal of `(name, agent)`.
pub async fn remove_handover_journal(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
) -> crate::Result<()> {
    remove_synced(&handover_journal_path(config, name, agent)?).await
}

/// The intake journal of `(name, agent)`, if any.
pub async fn read_intake_journal(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
) -> crate::Result<Option<IntakeJournal>> {
    read_json(&intake_journal_path(config, name, agent)?).await
}

/// Write the intake journal of `(name, agent)`.
pub async fn write_intake_journal(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
    journal: &IntakeJournal,
) -> crate::Result<()> {
    write_json(&intake_journal_path(config, name, agent)?, journal).await
}

/// Remove the intake journal of `(name, agent)`.
pub async fn remove_intake_journal(
    config: &CredentialsConfig,
    name: &str,
    agent: AgentSoftware,
) -> crate::Result<()> {
    remove_synced(&intake_journal_path(config, name, agent)?).await
}

/// Every `(name, agent)` of this store with a handover or intake journal,
/// found by listing the key directories (a crash can leave one for an
/// account the registry no longer lists as held here).
pub fn journaled_accounts(config: &CredentialsConfig) -> Vec<(String, AgentSoftware)> {
    let Ok(keys) = config.keys_dir() else {
        return Vec::new();
    };
    let Ok(dirs) = std::fs::read_dir(&keys) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for dir in dirs.flatten() {
        let Ok(files) = std::fs::read_dir(dir.path()) else {
            continue;
        };
        let name = dir.file_name().to_string_lossy().to_string();
        for file in files.flatten() {
            let file = file.file_name().to_string_lossy().to_string();
            let Some(agent) = file
                .strip_prefix('.')
                .and_then(|rest| {
                    rest.strip_suffix(".handover.json")
                        .or_else(|| rest.strip_suffix(".intake.json"))
                })
                .and_then(|agent| agent.parse::<AgentSoftware>().ok())
            else {
                continue;
            };
            if !found.contains(&(name.clone(), agent)) {
                found.push((name.clone(), agent));
            }
        }
    }
    found.sort_by(|a, b| (a.0.as_str(), a.1.cli_arg()).cmp(&(b.0.as_str(), b.1.cli_arg())));
    found
}

/// What the handing device does with a handover journal it finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoverRecovery {
    /// D1-D2: nothing changed yet; the journal is dropped and the next push
    /// starts over.
    Drop,
    /// D3: the copies are retired and nothing is sealed: reseal the
    /// handover object and the pending entry from the retired file (it was
    /// never used since) and upload them.
    Reseal {
        /// The retired key file's name.
        retired_key_file: String,
    },
    /// D4-D5: sealed, maybe partly uploaded: upload what is missing.
    Upload,
    /// The target holds the credential: the journal goes.
    Done,
    /// Uploaded; the target has not taken it yet.
    Wait,
    /// Neither the key file nor the retired file is there: the journal is
    /// kept and reported (nothing is guessed about a lost login).
    Anomaly,
}

/// The recovery of `journal` on the handing `device` (see the module
/// documentation). `key_file_present`: the credential's key file;
/// `retired_present`: the file the journal names; `holder`: the credential
/// entry's holder as the vault records it now.
///
/// The handover is over, and the journal goes, once the target holds the
/// credential, and also once it moved on from there before this device saw
/// the target hold it: the target handed it on (the holder's `handover_from`
/// is the target, pending or held), or it came back to this device (held by
/// or pending to `device` since the handover started). Otherwise a journal
/// whose target handed the credential back to its originator would wait for
/// ever, and keep the originator's retired copy from being removed.
pub fn handover_recovery(
    journal: &HandoverJournal,
    device: &str,
    key_file_present: bool,
    retired_present: bool,
    holder: Option<&HolderRecord>,
) -> HandoverRecovery {
    let taken = holder.is_some_and(|holder| {
        let held = holder.custody.unwrap_or(HolderCustody::Held) == HolderCustody::Held;
        (holder.device == journal.target && held)
            || holder.handover_from.as_deref() == Some(journal.target.as_str())
            || (holder.device == device && holder.since >= journal.started_at)
    });
    match journal.step {
        HandoverStep::Started => match (key_file_present, retired_present) {
            (true, _) => HandoverRecovery::Drop,
            (false, true) => HandoverRecovery::Reseal {
                retired_key_file: journal.retired_key_file.clone().unwrap_or_default(),
            },
            (false, false) => HandoverRecovery::Anomaly,
        },
        HandoverStep::Sealed if taken => HandoverRecovery::Done,
        HandoverStep::Sealed => HandoverRecovery::Upload,
        HandoverStep::Uploaded if taken => HandoverRecovery::Done,
        HandoverStep::Uploaded => HandoverRecovery::Wait,
    }
}

/// What the target does with an intake journal it finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntakeRecovery {
    /// T1: open the handover object again (or drop the journal when it is
    /// gone).
    Reopen,
    /// T2: publish `held` and tombstone the handover object.
    Publish,
    /// The vault says this device holds it and the handover object is a
    /// tombstone, or the journal is stale (the vault records another
    /// device as the credential's holder): the journal goes.
    Done,
}

/// The recovery of `journal` on the target `device`: `holder` is the
/// credential entry's holder as the vault records it now, and
/// `handover_tombstoned` whether the handover object is a tombstone.
///
/// A `stored` journal is completed only while the vault names this device
/// as the holder (pending to it, or held): a handover is taken only when the
/// vault records it pending to this device, and only this device moves it
/// on from there. When the vault names another device, the journal is left
/// from an earlier custody (the credential was handed on, retired or
/// re-claimed since), and publishing `held` from it would make this device
/// a second holder; it is dropped, and the pull's custody pass treats this
/// device's key file as the copy it is.
pub fn intake_recovery(
    journal: &IntakeJournal,
    device: &str,
    holder: Option<&HolderRecord>,
    handover_tombstoned: bool,
) -> IntakeRecovery {
    match journal.step {
        IntakeStep::Opened => IntakeRecovery::Reopen,
        IntakeStep::Stored if holder.is_some_and(|holder| holder.device != device) => {
            IntakeRecovery::Done
        }
        IntakeStep::Stored => {
            let held_here = holder.is_some_and(|holder| {
                holder.device == device
                    && holder.custody.unwrap_or(HolderCustody::Held) == HolderCustody::Held
            });
            if held_here && handover_tombstoned {
                IntakeRecovery::Done
            } else {
                IntakeRecovery::Publish
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::TestLog;

    fn journal(step: HandoverStep) -> HandoverJournal {
        HandoverJournal {
            format: HANDOVER_JOURNAL_FORMAT.into(),
            credential_id: "c-0123456789ab".into(),
            target: "dev-t".into(),
            started_at: Utc::now(),
            refresh_token_sha256: "ab".repeat(32),
            step,
            retired_key_file: Some("codex.json.retired-20261027T100000Z".into()),
        }
    }

    fn holder(device: &str, custody: HolderCustody) -> HolderRecord {
        let mut holder = HolderRecord::new(device, "");
        holder.custody = Some(custody);
        holder
    }

    /// The handing device's crash table (Q72 rows D1-D5).
    #[test]
    fn the_handing_device_recovers_every_step() {
        let _log = TestLog::new("vault_handover_recovery_d");
        let started = journal(HandoverStep::Started);
        assert_eq!(
            handover_recovery(&started, "dev-a", true, false, None),
            HandoverRecovery::Drop
        );
        assert_eq!(
            handover_recovery(&started, "dev-a", false, true, None),
            HandoverRecovery::Reseal {
                retired_key_file: "codex.json.retired-20261027T100000Z".into()
            }
        );
        assert_eq!(
            handover_recovery(&started, "dev-a", false, false, None),
            HandoverRecovery::Anomaly
        );
        let pending = holder("dev-t", HolderCustody::HandoverPending);
        let held = holder("dev-t", HolderCustody::Held);
        let sealed = journal(HandoverStep::Sealed);
        assert_eq!(
            handover_recovery(&sealed, "dev-a", false, true, Some(&pending)),
            HandoverRecovery::Upload
        );
        assert_eq!(
            handover_recovery(&sealed, "dev-a", false, true, Some(&held)),
            HandoverRecovery::Done
        );
        let uploaded = journal(HandoverStep::Uploaded);
        assert_eq!(
            handover_recovery(&uploaded, "dev-a", false, true, Some(&pending)),
            HandoverRecovery::Wait
        );
        assert_eq!(
            handover_recovery(&uploaded, "dev-a", false, true, Some(&held)),
            HandoverRecovery::Done
        );
        // Another device holding it is not the target taking it.
        assert_eq!(
            handover_recovery(
                &uploaded,
                "dev-a",
                false,
                true,
                Some(&holder("dev-x", HolderCustody::Held))
            ),
            HandoverRecovery::Wait
        );
    }

    /// Regression: a handover whose target handed the credential back to its
    /// originator (or on to another device) before the originator saw the
    /// target hold it is over; its journal does not wait for ever (it kept the
    /// originator's retired copy from being removed). The originator's own
    /// custody from before the handover is not mistaken for a return.
    #[test]
    fn a_handover_the_target_handed_back_or_on_is_over() {
        let _log = TestLog::new("vault_handover_recovery_handed_back");
        let uploaded = journal(HandoverStep::Uploaded);
        let mut back = holder("dev-a", HolderCustody::Held);
        back.handover_from = Some("dev-t".into());
        back.since = uploaded.started_at + chrono::Duration::minutes(5);
        assert_eq!(
            handover_recovery(&uploaded, "dev-a", false, true, Some(&back)),
            HandoverRecovery::Done,
            "handed back to the originator"
        );
        let mut pending_back = back.clone();
        pending_back.custody = Some(HolderCustody::HandoverPending);
        assert_eq!(
            handover_recovery(&uploaded, "dev-a", false, true, Some(&pending_back)),
            HandoverRecovery::Done,
            "on its way back to the originator"
        );
        let mut on = holder("dev-x", HolderCustody::Held);
        on.handover_from = Some("dev-t".into());
        assert_eq!(
            handover_recovery(&uploaded, "dev-a", false, true, Some(&on)),
            HandoverRecovery::Done,
            "handed on by the target"
        );
        let mut before = holder("dev-a", HolderCustody::Held);
        before.since = uploaded.started_at - chrono::Duration::minutes(5);
        assert_eq!(
            handover_recovery(&uploaded, "dev-a", false, true, Some(&before)),
            HandoverRecovery::Wait,
            "the originator's custody from before the handover"
        );
    }

    /// The target's crash table (Q72 rows T1-T3).
    #[test]
    fn the_target_recovers_every_step() {
        let _log = TestLog::new("vault_handover_recovery_t");
        let mut intake = IntakeJournal {
            format: INTAKE_JOURNAL_FORMAT.into(),
            object_id: "handover_dev-t_acct_work-a_codex".into(),
            credential_id: "c-0123456789ab".into(),
            handover_from: "dev-d".into(),
            refresh_token_sha256: "ab".repeat(32),
            step: IntakeStep::Opened,
        };
        assert_eq!(
            intake_recovery(&intake, "dev-t", None, false),
            IntakeRecovery::Reopen
        );
        intake.step = IntakeStep::Stored;
        let pending = holder("dev-t", HolderCustody::HandoverPending);
        let held = holder("dev-t", HolderCustody::Held);
        assert_eq!(
            intake_recovery(&intake, "dev-t", Some(&pending), false),
            IntakeRecovery::Publish
        );
        assert_eq!(
            intake_recovery(&intake, "dev-t", Some(&held), false),
            IntakeRecovery::Publish
        );
        assert_eq!(
            intake_recovery(&intake, "dev-t", Some(&held), true),
            IntakeRecovery::Done
        );
        // A stale journal (the vault records another holder: the credential
        // was handed on or re-claimed since) never re-publishes this device
        // as a second holder.
        for other in [
            holder("dev-x", HolderCustody::Held),
            holder("dev-x", HolderCustody::HandoverPending),
            holder("dev-d", HolderCustody::Held),
        ] {
            assert_eq!(
                intake_recovery(&intake, "dev-t", Some(&other), false),
                IntakeRecovery::Done,
                "{other:?}"
            );
        }
        // An older release's handover names no credential: published.
        assert_eq!(
            intake_recovery(&intake, "dev-t", None, false),
            IntakeRecovery::Publish
        );
    }

    /// The journals are found by listing the key directories, and round-trip
    /// with mode 0600 and no secret.
    #[tokio::test]
    async fn journals_round_trip_and_are_found_by_listing() {
        let _log = TestLog::new("vault_handover_journal_files");
        let dir = tempfile::tempdir().unwrap();
        let config = CredentialsConfig {
            storage_path: Some(dir.path().to_path_buf()),
            ..Default::default()
        };
        let written = journal(HandoverStep::Started);
        write_handover_journal(&config, "work-a", AgentSoftware::Codex, &written)
            .await
            .unwrap();
        let intake = IntakeJournal {
            format: INTAKE_JOURNAL_FORMAT.into(),
            object_id: "handover_x".into(),
            credential_id: String::new(),
            handover_from: "dev-d".into(),
            refresh_token_sha256: "cd".repeat(32),
            step: IntakeStep::Opened,
        };
        write_intake_journal(&config, "solo", AgentSoftware::Grok, &intake)
            .await
            .unwrap();
        assert_eq!(
            read_handover_journal(&config, "work-a", AgentSoftware::Codex).await.unwrap(),
            Some(written)
        );
        assert_eq!(
            journaled_accounts(&config),
            vec![
                ("solo".to_string(), AgentSoftware::Grok),
                ("work-a".to_string(), AgentSoftware::Codex)
            ]
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let path = handover_journal_path(&config, "work-a", AgentSoftware::Codex).unwrap();
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        remove_handover_journal(&config, "work-a", AgentSoftware::Codex).await.unwrap();
        remove_intake_journal(&config, "solo", AgentSoftware::Grok).await.unwrap();
        assert!(journaled_accounts(&config).is_empty());
        // Removing again is not an error.
        remove_intake_journal(&config, "solo", AgentSoftware::Grok).await.unwrap();
    }

    /// A journal can be the first write into a store that does not exist yet:
    /// the credentials directory, `keys/` and `keys/<name>/` it creates are
    /// owner-only even under the most permissive umask, where a default-mode
    /// `create_dir_all` left them 0777 (audit-mgr #638: their listing names
    /// the accounts).
    #[cfg(unix)]
    #[test]
    fn a_journal_creates_owner_only_key_directories_under_a_permissive_umask() {
        let log = TestLog::new("vault_handover_journal_creates_private_dirs");
        crate::umask_test::run_under_umask(
            &log,
            "vault_account::handover::tests::a_journal_creates_owner_only_key_directories_under_a_permissive_umask",
            crate::umask_test::PERMISSIVE,
            || {
                use crate::umask_test::mode_of;
                use std::os::unix::fs::PermissionsExt as _;

                let scratch = tempfile::tempdir().unwrap();
                std::fs::set_permissions(scratch.path(), std::fs::Permissions::from_mode(0o700))
                    .unwrap();
                let storage_dir = scratch.path().join("credentials");
                let config = CredentialsConfig {
                    storage_path: Some(storage_dir.clone()),
                    ..Default::default()
                };
                let runtime =
                    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                runtime
                    .block_on(write_handover_journal(
                        &config,
                        "work-a",
                        AgentSoftware::Codex,
                        &journal(HandoverStep::Started),
                    ))
                    .unwrap();

                let journal_path =
                    handover_journal_path(&config, "work-a", AgentSoftware::Codex).unwrap();
                let key_dir = journal_path.parent().unwrap().to_path_buf();
                for dir in [storage_dir.clone(), storage_dir.join("keys"), key_dir] {
                    let mode = mode_of(&dir);
                    log.append(format!("{}: {mode:o}", dir.display()));
                    assert_eq!(mode, 0o700, "{} is {mode:o}", dir.display());
                }
                assert_eq!(mode_of(&journal_path), 0o600);
            },
        );
    }
}
