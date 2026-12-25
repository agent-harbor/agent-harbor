// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The launch capsules of a supervised session, one record per profile
//! generation and execution epoch (Agent Session Supervision §3 "Launch
//! capsules", approved by the operator on 2026-12-18; milestone M4,
//! deliverable 8).
//!
//! A capsule is a record of its own, immutable once written, and the
//! obligation names its current one (`SessionObligation::current_capsule`).
//! "The launch capsule" of an obligation is that record; an automatic
//! relaunch reads it (`ContinuationLaunchSpec` in `ah-session-supervision`).
//!
//! - The first launch writes the record of its admission's generation and
//!   epoch together with the obligation ([`SessionObligationStore::admit_start`],
//!   and a fork's child obligation in the same way), and names it current.
//! - The one replacement of a record is the first launch's (§3.1 rule 7): a
//!   provisional capsule is replaced by the final one exactly once, by
//!   [`SessionObligationStore::bind_launch_capsule`], in the same transaction
//!   and under the same conditions as the obligation's own capsule column.
//! - A target launch of the obligation's current generation (a relaunch under
//!   a new execution epoch) writes the record of its generation and epoch
//!   before it spawns ([`SessionObligationStore::record_launch_capsule`]),
//!   which names it current. The same capsule under the same key is a replay;
//!   another capsule under it is refused, and no record is ever rewritten.
//!
//! An obligation admitted before this record existed, or by an older build,
//! names no record; its current capsule is the one its own
//! `launch_capsule_json` column holds ([`LaunchCapsuleRecord::execution_epoch`]
//! is `None` for it).
//!
//! Database-level triggers that refuse an `UPDATE` or `DELETE` are not used:
//! the migration range check admits no trigger that raises
//! (docs/Database-Migrations.md, "The range check"). Immutability is this
//! module's: it has no delete, and its only update is the provisional
//! replacement above. On hosted PostgreSQL the table is one of
//! [`super::HOSTED_SESSION_SUPERVISION_LEDGER_TABLES`], whose converged
//! posture grants the request role no `DELETE`.

use super::*;

const LAUNCH_CAPSULE_SELECT: &str = "session_id, obligation_id, profile_generation, \
    execution_epoch, capsule_revision, capsule_json, recorded_at";

/// The key of a launch capsule record within its obligation: the profile
/// generation and the execution epoch it was launched under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LaunchCapsuleKey {
    pub profile_generation: u64,
    pub execution_epoch: u64,
}

/// One launch capsule of an obligation, as the ledger holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCapsuleRecord {
    pub session_id: String,
    pub obligation_id: String,
    /// The profile generation the capsule was launched under.
    pub profile_generation: u64,
    /// The execution epoch the capsule was launched under; `None` for the
    /// capsule of an obligation that names no record (admitted before
    /// per-epoch records existed, or by an older build), which is the
    /// obligation's own capsule column.
    pub execution_epoch: Option<u64>,
    pub capsule: RedactedLaunchCapsule,
    /// Database time when the record was written; `None` with
    /// `execution_epoch`.
    pub recorded_at: Option<String>,
}

impl LaunchCapsuleRecord {
    /// The record's key, when it is a record of its own.
    pub fn key(&self) -> Option<LaunchCapsuleKey> {
        self.execution_epoch.map(|execution_epoch| LaunchCapsuleKey {
            profile_generation: self.profile_generation,
            execution_epoch,
        })
    }
}

/// The provisional marker of §3.1 rule 7 (`policySettings.workspaceBinding`
/// = `provisional`), the same test the obligation's capsule trigger makes.
fn capsule_is_provisional(capsule: &RedactedLaunchCapsule) -> bool {
    capsule.policy_settings.get("workspaceBinding").map(String::as_str) == Some("provisional")
}

impl SessionObligationStore {
    /// The current launch capsule of `obligation`: the record it names, or,
    /// for an obligation that names none, its own capsule column. `None`
    /// when the obligation records no capsule at all (an unmanaged one).
    ///
    /// Records are immutable, so the record an obligation read earlier names
    /// is still the record it named then (the provisional replacement of
    /// §3.1 rule 7 aside, which happens before anything is launched).
    pub async fn current_launch_capsule(
        &self,
        obligation: &SessionObligation,
    ) -> Result<Option<LaunchCapsuleRecord>> {
        let (org_id, mut tx) = self.begin_operation().await?;
        let record = current_launch_capsule_in_tx(&mut tx, org_id.as_str(), obligation).await?;
        tx.commit().await?;
        Ok(record)
    }

    /// The launch capsule record of `session_id` at `key`, if one was written.
    pub async fn launch_capsule(
        &self,
        session_id: &str,
        key: LaunchCapsuleKey,
    ) -> Result<Option<LaunchCapsuleRecord>> {
        let (org_id, mut tx) = self.begin_operation().await?;
        let record = get_launch_capsule_in_tx(&mut tx, org_id.as_str(), session_id, key).await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Every launch capsule record of `session_id`, by generation and epoch.
    pub async fn list_launch_capsules(&self, session_id: &str) -> Result<Vec<LaunchCapsuleRecord>> {
        let (org_id, mut tx) = self.begin_operation().await?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {LAUNCH_CAPSULE_SELECT} FROM session_launch_capsules \
                 WHERE org_id = {org_bind} AND session_id = ? \
                 ORDER BY profile_generation, execution_epoch"
            ),
        );
        let records = sqlx::query(&sql)
            .bind(org_id.as_str())
            .bind(session_id)
            .fetch_all(&mut *tx)
            .await?
            .iter()
            .map(row_to_launch_capsule)
            .collect::<Result<Vec<_>>>()?;
        tx.commit().await?;
        Ok(records)
    }

    /// Write the launch capsule of a target launch of `session_id`'s current
    /// profile generation under its execution epoch `key.execution_epoch`,
    /// before the launch spawns (§3 "Launch capsules": "A target launch
    /// writes the capsule of its generation and epoch before it spawns"), and
    /// name it the obligation's current capsule.
    ///
    /// The obligation must be managed and open, `key` must be its current
    /// generation and execution epoch (the epoch a recovery claim advanced
    /// it to), later than the record it names now, and neither that record
    /// nor `capsule` may be provisional (nothing is launched from a
    /// provisional capsule, §3.1 rule 7). The same capsule under the same key
    /// is a replay and returns the stored record; another capsule under it is
    /// refused with [`Error::Conflict`] and changes nothing: records are
    /// immutable.
    ///
    /// The capsule of a profile transition's target generation is not written
    /// here: the target launch of an admitted transition (§7.5, milestone M5)
    /// records it.
    pub async fn record_launch_capsule(
        &self,
        session_id: &str,
        key: LaunchCapsuleKey,
        capsule: &RedactedLaunchCapsule,
    ) -> Result<LaunchCapsuleRecord> {
        capsule.validate()?;
        if capsule_is_provisional(capsule) {
            return Err(Error::generic(
                "a provisional launch capsule is never a target launch's capsule: nothing is \
                 launched from one",
            ));
        }
        let (org_id, mut tx) = self.begin_operation().await?;
        if !lock_obligation_in_tx(&mut tx, org_id.as_str(), session_id).await? {
            return Err(Error::generic(format!(
                "session '{session_id}' has no obligation to record a launch capsule for"
            )));
        }
        let current = get_obligation_in_tx(&mut tx, org_id.as_str(), session_id)
            .await?
            .ok_or_else(|| Error::generic("obligation vanished while recording its capsule"))?;
        if let Some(stored) =
            get_launch_capsule_in_tx(&mut tx, org_id.as_str(), session_id, key).await?
        {
            if stored.capsule == *capsule && current.current_capsule == Some(key) {
                tx.commit().await?;
                return Ok(stored);
            }
            return Err(Error::Conflict(format!(
                "the launch capsule of session '{session_id}' at generation {} epoch {} is \
                 already recorded{}; launch capsules are immutable",
                key.profile_generation,
                key.execution_epoch,
                if stored.capsule == *capsule {
                    " and is no longer current"
                } else {
                    " with other content"
                }
            )));
        }
        if current.management_mode != ObligationManagementMode::Managed
            || current.desired_progress() == DesiredProgress::Terminal
        {
            return Err(Error::generic(format!(
                "the obligation of session '{session_id}' is not a managed, open obligation; no \
                 target launch records a capsule for it"
            )));
        }
        if key.profile_generation != current.profile_generation {
            return Err(Error::generic(format!(
                "a capsule of profile generation {} is not a relaunch's: the obligation of \
                 session '{session_id}' is at generation {} (a transition's target generation \
                 is recorded by its target launch)",
                key.profile_generation, current.profile_generation
            )));
        }
        if key.execution_epoch != current.execution_epoch {
            return Err(Error::generic(format!(
                "a capsule of execution epoch {} is not the current epoch {} of session \
                 '{session_id}'",
                key.execution_epoch, current.execution_epoch
            )));
        }
        let named = current_launch_capsule_in_tx(&mut tx, org_id.as_str(), &current)
            .await?
            .ok_or_else(|| {
                Error::generic(format!(
                    "the obligation of session '{session_id}' records no launch capsule"
                ))
            })?;
        if capsule_is_provisional(&named.capsule) {
            return Err(Error::generic(format!(
                "the launch capsule of session '{session_id}' is still provisional: its first \
                 launch binds it (§3.1 rule 7) before any target launch"
            )));
        }
        if let Some(named_key) = named.key() {
            if key <= named_key {
                return Err(Error::generic(format!(
                    "the launch capsule of session '{session_id}' at generation {} epoch {} is \
                     not later than its current one (generation {} epoch {})",
                    key.profile_generation,
                    key.execution_epoch,
                    named_key.profile_generation,
                    named_key.execution_epoch
                )));
            }
        }
        insert_launch_capsule_in_tx(&mut tx, org_id.as_str(), &current, key, capsule).await?;
        let now = db_now_conn(&mut tx).await?;
        let org_bind = uuid_bind(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE session_obligations SET current_capsule_generation = ?, \
                 current_capsule_epoch = ?, updated_at = ?, revision = revision + 1 \
                 WHERE org_id = {org_bind} AND session_id = ? AND management_mode = 'managed' \
                   AND desired_progress <> 'terminal' AND profile_generation = ? \
                   AND execution_epoch = ? AND revision = ?"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(as_i64(key.profile_generation, "profile_generation")?)
            .bind(as_i64(key.execution_epoch, "execution_epoch")?)
            .bind(&now)
            .bind(org_id.as_str())
            .bind(session_id)
            .bind(as_i64(key.profile_generation, "profile_generation")?)
            .bind(as_i64(key.execution_epoch, "execution_epoch")?)
            .bind(as_i64(current.revision, "revision")?)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if changed != 1 {
            return Err(cas_lost("record launch capsule", session_id));
        }
        let stored = get_launch_capsule_in_tx(&mut tx, org_id.as_str(), session_id, key)
            .await?
            .ok_or_else(|| Error::generic("launch capsule vanished after insert"))?;
        tx.commit().await?;
        Ok(stored)
    }
}

/// Write the first launch's capsule record of the obligation of
/// `session_id`, as stored, and name it current, unless the obligation
/// already names one (a replayed admission). Called in the admission's
/// transaction, after the obligation row is written.
pub(super) async fn record_admission_capsule_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    session_id: &str,
) -> Result<()> {
    let stored = get_obligation_in_tx(tx, org_id, session_id)
        .await?
        .ok_or_else(|| Error::generic("obligation vanished before its capsule was recorded"))?;
    if stored.current_capsule.is_some() {
        return Ok(());
    }
    let Some(capsule) = stored.launch_capsule.clone() else {
        return Ok(());
    };
    let key = LaunchCapsuleKey {
        profile_generation: stored.profile_generation,
        execution_epoch: stored.execution_epoch,
    };
    match get_launch_capsule_in_tx(tx, org_id, session_id, key).await? {
        Some(record)
            if record.capsule == capsule && record.obligation_id == stored.obligation_id => {}
        Some(_) => {
            return Err(Error::Conflict(format!(
                "a different launch capsule of session '{session_id}' is already recorded at \
                 generation {} epoch {}",
                key.profile_generation, key.execution_epoch
            )));
        }
        None => insert_launch_capsule_in_tx(tx, org_id, &stored, key, &capsule).await?,
    }
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "UPDATE session_obligations SET current_capsule_generation = ?, \
             current_capsule_epoch = ? \
             WHERE org_id = {org_bind} AND session_id = ? \
               AND current_capsule_generation IS NULL AND current_capsule_epoch IS NULL"
        ),
    );
    let changed = sqlx::query(&sql)
        .bind(as_i64(key.profile_generation, "profile_generation")?)
        .bind(as_i64(key.execution_epoch, "execution_epoch")?)
        .bind(org_id)
        .bind(session_id)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    if changed != 1 {
        return Err(cas_lost("name the first launch capsule", session_id));
    }
    Ok(())
}

/// Replace the provisional capsule record of `current` (the obligation as it
/// was before [`SessionObligationStore::bind_launch_capsule`] replaced its
/// capsule column) with the final `capsule`, the one replacement §3.1 rule 7
/// permits. An obligation that names no record gets the record of its final
/// capsule instead.
pub(super) async fn bind_launch_capsule_record_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    current: &SessionObligation,
    provisional_revision: &str,
    capsule: &RedactedLaunchCapsule,
) -> Result<()> {
    let Some(key) = current.current_capsule else {
        return record_admission_capsule_in_tx(tx, org_id, &current.session_id).await;
    };
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "UPDATE session_launch_capsules SET capsule_revision = ?, capsule_json = ? \
             WHERE org_id = {org_bind} AND session_id = ? AND obligation_id = ? \
               AND profile_generation = ? AND execution_epoch = ? AND capsule_revision = ?"
        ),
    );
    let changed = sqlx::query(&sql)
        .bind(&capsule.revision)
        .bind(serde_json::to_string(capsule)?)
        .bind(org_id)
        .bind(&current.session_id)
        .bind(&current.obligation_id)
        .bind(as_i64(key.profile_generation, "profile_generation")?)
        .bind(as_i64(key.execution_epoch, "execution_epoch")?)
        .bind(provisional_revision)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    if changed != 1 {
        return Err(cas_lost("bind launch capsule record", &current.session_id));
    }
    Ok(())
}

/// [`SessionObligationStore::current_launch_capsule`], in a transaction.
async fn current_launch_capsule_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    obligation: &SessionObligation,
) -> Result<Option<LaunchCapsuleRecord>> {
    let Some(key) = obligation.current_capsule else {
        return Ok(
            obligation.launch_capsule.clone().map(|capsule| LaunchCapsuleRecord {
                session_id: obligation.session_id.clone(),
                obligation_id: obligation.obligation_id.clone(),
                profile_generation: obligation.profile_generation,
                execution_epoch: None,
                capsule,
                recorded_at: None,
            }),
        );
    };
    match get_launch_capsule_in_tx(tx, org_id, &obligation.session_id, key).await? {
        Some(record) if record.obligation_id == obligation.obligation_id => Ok(Some(record)),
        Some(record) => Err(Error::generic(format!(
            "the launch capsule record of session '{}' at generation {} epoch {} belongs to \
             obligation '{}', not '{}'",
            obligation.session_id,
            key.profile_generation,
            key.execution_epoch,
            record.obligation_id,
            obligation.obligation_id
        ))),
        None => Err(Error::generic(format!(
            "the obligation of session '{}' names the launch capsule of generation {} epoch {}, \
             which the ledger does not hold",
            obligation.session_id, key.profile_generation, key.execution_epoch
        ))),
    }
}

async fn insert_launch_capsule_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    obligation: &SessionObligation,
    key: LaunchCapsuleKey,
    capsule: &RedactedLaunchCapsule,
) -> Result<()> {
    let now = db_now_conn(tx.as_mut()).await?;
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "INSERT INTO session_launch_capsules (org_id, session_id, obligation_id, \
             profile_generation, execution_epoch, capsule_revision, capsule_json, recorded_at) \
             VALUES ({org_bind}, ?, ?, ?, ?, ?, ?, ?)"
        ),
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(&obligation.session_id)
        .bind(&obligation.obligation_id)
        .bind(as_i64(key.profile_generation, "profile_generation")?)
        .bind(as_i64(key.execution_epoch, "execution_epoch")?)
        .bind(&capsule.revision)
        .bind(serde_json::to_string(capsule)?)
        .bind(&now)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn get_launch_capsule_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    session_id: &str,
    key: LaunchCapsuleKey,
) -> Result<Option<LaunchCapsuleRecord>> {
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT {LAUNCH_CAPSULE_SELECT} FROM session_launch_capsules \
             WHERE org_id = {org_bind} AND session_id = ? AND profile_generation = ? \
               AND execution_epoch = ?"
        ),
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(session_id)
        .bind(as_i64(key.profile_generation, "profile_generation")?)
        .bind(as_i64(key.execution_epoch, "execution_epoch")?)
        .fetch_optional(&mut **tx)
        .await?
        .map(|row| row_to_launch_capsule(&row))
        .transpose()
}

fn row_to_launch_capsule(row: &sqlx::any::AnyRow) -> Result<LaunchCapsuleRecord> {
    let capsule: RedactedLaunchCapsule = serde_json::from_str(row.try_get("capsule_json")?)?;
    let revision: String = row.try_get("capsule_revision")?;
    // The revision column is the record's index of its JSON; a row whose two
    // disagree was not written by this module and is not acted on.
    if capsule.revision != revision {
        return Err(Error::generic(format!(
            "launch capsule record filed as revision '{revision}' holds revision '{}'",
            capsule.revision
        )));
    }
    Ok(LaunchCapsuleRecord {
        session_id: row.try_get("session_id")?,
        obligation_id: row.try_get("obligation_id")?,
        profile_generation: as_u64(row.try_get("profile_generation")?, "profile_generation")?,
        execution_epoch: Some(as_u64(row.try_get("execution_epoch")?, "execution_epoch")?),
        capsule,
        recorded_at: Some(row.try_get("recorded_at")?),
    })
}
