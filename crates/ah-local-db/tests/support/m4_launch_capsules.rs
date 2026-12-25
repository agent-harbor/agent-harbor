// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision milestone M4, deliverable 8: the launch capsule
//! records, one per profile generation and execution epoch (§3 "Launch
//! capsules", approved by the operator on 2026-12-18), that
//! `ContinuationLaunchSpec` reads.
//!
//! Every test runs against the real obligation store on a file-backed SQLite
//! database and on the ephemeral PostgreSQL database the canonical test
//! target provides, and closes and reopens both, so only what was committed
//! survives.
//!
//! No test doubles. An obligation is advanced to a new execution epoch by the
//! store's own `claim_recovery`, the epoch a relaunch writes its capsule
//! under. An older build's obligation (one that names no record) is produced
//! by clearing the two pointer columns with raw SQL: an older build writes
//! exactly that row, and nothing in this build does.

use super::*;
use ah_local_db::{LaunchCapsuleKey, LaunchCapsuleRecord};

fn key(profile_generation: u64, execution_epoch: u64) -> LaunchCapsuleKey {
    LaunchCapsuleKey {
        profile_generation,
        execution_epoch,
    }
}

/// The capsule a relaunch under a later epoch records: the same pinned
/// inputs, the resume argv its recipe renders, its own revision.
fn relaunch_capsule(recorded: &RedactedLaunchCapsule, epoch: u64) -> RedactedLaunchCapsule {
    let mut capsule = recorded.clone();
    capsule.revision = format!("{}:epoch-{epoch}", recorded.revision);
    capsule.arguments.push("--resume".to_string());
    capsule
}

/// Admission's capsule is the first record and the obligation names it; a
/// relaunch under a later epoch writes its own record and names it; records
/// are immutable (a second write under a key is refused, the same write is a
/// replay); a record of another generation, of a stale or future epoch, of a
/// terminal or unknown obligation is refused; everything survives a reopen.
#[tokio::test]
async fn test_session_supervision_launch_capsule_records_are_immutable_per_generation_and_epoch()
-> Result<()> {
    let log = TestLog::new(
        "test_session_supervision_launch_capsule_records_are_immutable_per_generation_and_epoch",
    );
    let result: Result<()> = async {
        let (directory, databases) = callback_visible_databases(&log).await?;
        let mut checks = 0usize;
        for (backend, db) in databases {
            let mut db = db;
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let session = unique(&format!("capsule-records-{backend}"));
            let admitted = store
                .admit_start(&admission(
                    &session,
                    nonterminal_state(
                        &session,
                        0,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ))
                .await?;
            let recorded = admitted.launch_capsule.clone().context("admitted capsule")?;
            // The fixture admits generation 3 at epoch 0.
            let first_key = key(3, 0);

            // 1. The first launch writes its record and names it current.
            anyhow::ensure!(
                admitted.current_capsule == Some(first_key),
                "{backend}: the obligation names its first capsule: {:?}",
                admitted.current_capsule
            );
            let first = store
                .current_launch_capsule(&admitted)
                .await?
                .context("current capsule")?;
            anyhow::ensure!(
                first.key() == Some(first_key)
                    && first.capsule == recorded
                    && first.obligation_id == admitted.obligation_id
                    && first.recorded_at.is_some(),
                "{backend}: the first record is the admitted capsule: {first:?}"
            );
            anyhow::ensure!(
                store.list_launch_capsules(&session).await? == vec![first.clone()],
                "{backend}: one record after admission"
            );
            checks += 3;

            // 2. A replayed admission writes nothing new.
            let replayed = store
                .admit_start(&admission(
                    &session,
                    nonterminal_state(
                        &session,
                        0,
                        DesiredProgress::Progressing,
                        ObservedExecution::Absent,
                    ),
                ))
                .await?;
            anyhow::ensure!(
                replayed.current_capsule == Some(first_key)
                    && store.list_launch_capsules(&session).await?.len() == 1,
                "{backend}: a replayed admission keeps its one record"
            );
            checks += 1;

            // 3. The record of the current key is immutable: the same capsule
            // replays, another is refused and changes nothing.
            let same = store.record_launch_capsule(&session, first_key, &recorded).await?;
            anyhow::ensure!(same == first, "{backend}: the same write is a replay");
            let other = relaunch_capsule(&recorded, 0);
            let refused = store.record_launch_capsule(&session, first_key, &other).await;
            anyhow::ensure!(
                matches!(&refused, Err(ah_local_db::Error::Conflict(message)) if message.contains("immutable")),
                "{backend}: a second capsule under one key is refused: {refused:?}"
            );
            checks += 2;

            // 4. A relaunch writes under the epoch its claim advanced to, and
            // only then: not before the claim, not under a later epoch.
            let epoch1 = relaunch_capsule(&recorded, 1);
            let early = store.record_launch_capsule(&session, key(3, 1), &epoch1).await;
            anyhow::ensure!(early.is_err(), "{backend}: a future epoch is refused: {early:?}");
            let claim = store
                .claim_recovery(&session, 0, "supervisor:test", 60, RecoveryCause::AgentCrash)
                .await?;
            anyhow::ensure!(claim.claimed(), "{backend}: the recovery claim advanced the epoch");
            let stale = store
                .record_launch_capsule(&session, key(3, 0), &relaunch_capsule(&recorded, 9))
                .await;
            anyhow::ensure!(
                stale.is_err(),
                "{backend}: a capsule of the stale epoch is refused: {stale:?}"
            );
            let next_generation = store.record_launch_capsule(&session, key(4, 1), &epoch1).await;
            anyhow::ensure!(
                matches!(&next_generation, Err(error) if error.to_string().contains("profile generation 4")),
                "{backend}: a transition's target generation is not a relaunch's: \
                 {next_generation:?}"
            );
            let mut provisional = epoch1.clone();
            provisional
                .policy_settings
                .insert("workspaceBinding".to_string(), "provisional".to_string());
            let refused = store.record_launch_capsule(&session, key(3, 1), &provisional).await;
            anyhow::ensure!(
                refused.is_err(),
                "{backend}: nothing is launched from a provisional capsule: {refused:?}"
            );
            checks += 5;

            let second = store.record_launch_capsule(&session, key(3, 1), &epoch1).await?;
            let obligation = store.get(&session).await?.context("obligation")?;
            anyhow::ensure!(
                second.key() == Some(key(3, 1))
                    && second.capsule == epoch1
                    && obligation.current_capsule == Some(key(3, 1))
                    && obligation.launch_capsule.as_ref() == Some(&recorded),
                "{backend}: the relaunch's record is current, the first is kept: \
                 {second:?} {obligation:?}"
            );
            anyhow::ensure!(
                store.current_launch_capsule(&obligation).await? == Some(second.clone()),
                "{backend}: the current capsule is the relaunch's record"
            );
            checks += 2;

            // 5. Neither record can be rewritten; the old one is no longer
            // current, so even its own capsule is not written again.
            let rewritten = store
                .record_launch_capsule(&session, key(3, 1), &relaunch_capsule(&recorded, 7))
                .await;
            anyhow::ensure!(
                matches!(&rewritten, Err(ah_local_db::Error::Conflict(_))),
                "{backend}: the relaunch's record is immutable: {rewritten:?}"
            );
            let back = store.record_launch_capsule(&session, first_key, &recorded).await;
            anyhow::ensure!(
                matches!(&back, Err(ah_local_db::Error::Conflict(message)) if message.contains("no longer current")),
                "{backend}: an earlier record is never named current again: {back:?}"
            );
            anyhow::ensure!(
                store.record_launch_capsule(&session, key(3, 1), &epoch1).await? == second,
                "{backend}: the relaunch's write replays"
            );
            checks += 3;

            // 6. No obligation, no record.
            let orphan = store
                .record_launch_capsule(&unique("no-obligation"), key(0, 0), &recorded)
                .await;
            anyhow::ensure!(orphan.is_err(), "{backend}: no obligation: {orphan:?}");
            checks += 1;

            // 7. Everything survives a reopen.
            drop(store);
            db = reopen_pin_fixture_database(backend, &directory, &db).await?;
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let reopened = store.list_launch_capsules(&session).await?;
            anyhow::ensure!(
                reopened == vec![first.clone(), second.clone()],
                "{backend}: the records survive a reopen: {reopened:?}"
            );
            let obligation = store.get(&session).await?.context("obligation")?;
            anyhow::ensure!(
                obligation.current_capsule == Some(key(3, 1)),
                "{backend}: the pointer survives a reopen"
            );
            checks += 2;

            // 8. An obligation an older build wrote names no record: its
            // current capsule is its own capsule column, and nothing is
            // invented for it.
            let older = unique(&format!("capsule-older-build-{backend}"));
            store
                .admit_start(&admission(
                    &older,
                    nonterminal_state(&older, 0, DesiredProgress::Progressing, ObservedExecution::Absent),
                ))
                .await?;
            let bind = if backend == "postgres" { "$1" } else { "?" };
            sqlx::query(&format!(
                "UPDATE session_obligations SET current_capsule_generation = NULL, \
                 current_capsule_epoch = NULL WHERE session_id = {bind}"
            ))
            .bind(&older)
            .execute(db.pool())
            .await?;
            let legacy = store.get(&older).await?.context("older obligation")?;
            let current = store.current_launch_capsule(&legacy).await?;
            anyhow::ensure!(
                legacy.current_capsule.is_none()
                    && current
                        == Some(LaunchCapsuleRecord {
                            session_id: older.clone(),
                            obligation_id: legacy.obligation_id.clone(),
                            profile_generation: 3,
                            execution_epoch: None,
                            capsule: legacy.launch_capsule.clone().context("capsule")?,
                            recorded_at: None,
                        }),
                "{backend}: an older build's obligation reads its own capsule: {current:?}"
            );
            checks += 1;
            log.record(format!("{backend}: launch capsule records verified"));
        }
        anyhow::ensure!(checks == 2 * 20, "every check ran on both backends: {checks}");
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// §3.1 rule 7, on the records: a provisional first capsule is a record of
/// its own, replaced by the final one exactly once together with the
/// obligation's capsule column; a second replacement is refused and changes
/// neither.
#[tokio::test]
async fn test_session_supervision_provisional_capsule_record_is_replaced_once() -> Result<()> {
    let log = TestLog::new("test_session_supervision_provisional_capsule_record_is_replaced_once");
    let result: Result<()> = async {
        let mut checks = 0usize;
        for (backend, db) in databases(&log).await? {
            let store = SessionObligationStore::new(db.pool(), &TenantContext::default());
            let session = unique(&format!("capsule-provisional-{backend}"));
            let mut provisional = admission(
                &session,
                nonterminal_state(
                    &session,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                ),
            );
            provisional.launch_capsule.working_directory = "/source/project".to_string();
            provisional.launch_capsule.arguments = Vec::new();
            provisional
                .launch_capsule
                .policy_settings
                .insert("workspaceBinding".to_string(), "provisional".to_string());
            let provisional_revision = provisional.launch_capsule.revision.clone();
            let admitted = store.admit_start(&provisional).await?;
            let records = store.list_launch_capsules(&session).await?;
            anyhow::ensure!(
                records.len() == 1
                    && records[0].capsule == provisional.launch_capsule
                    && admitted.current_capsule == records[0].key(),
                "{backend}: the provisional capsule is the first record: {records:?}"
            );
            checks += 1;

            let mut final_admission = provisional.clone();
            final_admission.launch_capsule.revision = format!("capsule:{session}:final");
            final_admission.launch_capsule.working_directory = "/branches/workspace".to_string();
            final_admission
                .launch_capsule
                .policy_settings
                .insert("workspaceBinding".to_string(), "bound".to_string());
            let bound = store.bind_launch_capsule(&provisional_revision, &final_admission).await?;
            let records = store.list_launch_capsules(&session).await?;
            anyhow::ensure!(
                records.len() == 1
                    && records[0].capsule == final_admission.launch_capsule
                    && records[0].key() == admitted.current_capsule
                    && bound.current_capsule == admitted.current_capsule,
                "{backend}: the bind replaced the record in place: {records:?}"
            );
            anyhow::ensure!(
                store.current_launch_capsule(&bound).await?.map(|record| record.capsule)
                    == Some(final_admission.launch_capsule.clone()),
                "{backend}: the current capsule is the final one"
            );
            checks += 2;

            // A replay changes nothing; a second replacement is refused and
            // leaves the record as it was.
            store.bind_launch_capsule(&provisional_revision, &final_admission).await?;
            let mut later = final_admission.clone();
            later.launch_capsule.revision = format!("capsule:{session}:later");
            let refused = store
                .bind_launch_capsule(&final_admission.launch_capsule.revision, &later)
                .await;
            anyhow::ensure!(
                refused.is_err(),
                "{backend}: a second replacement: {refused:?}"
            );
            let records = store.list_launch_capsules(&session).await?;
            anyhow::ensure!(
                records.len() == 1 && records[0].capsule == final_admission.launch_capsule,
                "{backend}: the record is unchanged: {records:?}"
            );
            checks += 2;
            log.record(format!("{backend}: provisional record replaced once"));
        }
        anyhow::ensure!(
            checks == 2 * 5,
            "every check ran on both backends: {checks}"
        );
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}
