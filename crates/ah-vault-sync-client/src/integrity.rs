// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Relay integrity: the acknowledged version of each object is a **floor**
//! (`specs/Credential-Threat-Model.md` control 8, threat T6).
//!
//! The blind relay sees only ciphertext, but it orders the writes. Whoever
//! controls it (a compromised hub, a captured server API key, a hub restored
//! from an old backup) can serve an object at an older version, or drop it,
//! and both look like ordinary relay answers. The client answers with what it
//! already records: the sync-state ledger's
//! [`synced_version`](ah_vault::ObjectState::synced_version), the version the
//! relay last **acknowledged** for each object (a push it stored, or a copy a
//! pull installed). A relay version only grows (a write must present
//! `stored + 1`, and the relay has no route that deletes an object), so an
//! acknowledged version is a floor:
//!
//! - an object the relay lists or serves **below** its floor was rolled back;
//! - an acknowledged object the relay no longer lists, or answers 404 for, was
//!   deleted;
//! - a write the relay **stores** over a base below the floor (an unchanged
//!   object put again, which a relay still holding the acknowledged version
//!   refuses as stale) shows that the relay had dropped or rolled back the
//!   object; the write restored the copy, and the loss is still reported.
//!
//! Each is refused with [`SyncError::RelayIntegrity`], and each violation is
//! logged as a `tracing` error under [`ALERT_TARGET`]. Nothing from a
//! contradicting answer is written: the local copy and its ledger entry stay
//! as they are (in the last case the only write was this device's own put of
//! that same copy). The client never lowers a floor on the relay's word: every
//! version it records passes the same check.
//!
//! An object the ledger never saw acknowledged (`synced_version` absent: never
//! synced, or a ledger written before the field existed) has no floor, and is
//! synced as before.
//!
//! ## How a legitimate deletion is acknowledged
//!
//! An account is removed from every device by a **deletion tombstone**
//! (`specs/Credential-Minting-and-Sync.md` § Deleting an account across
//! devices): the removing device seals the tombstone under the UMK and pushes
//! it at the object's next version. The relay cannot forge one (it holds no
//! key; a team object's copy must also carry M7 provenance), and its version is
//! above every floor, so it is pulled like any newer copy and applied by the
//! tombstone rules. Nothing in the protocol removes an object from the relay,
//! so an acknowledged object that vanishes is never a legitimate deletion.
//!
//! A relay that really lost data (reset, replaced, or restored from a backup)
//! is accepted only by **explicit user action**: [`accept_relay_loss`] drops
//! the floors of the objects the user names (the ids of the alert). The next
//! push then uploads or reconciles those objects, and the versions the relay
//! acknowledges for them become their new floors.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use ah_vault::{SyncState, Vault, validate_object_id};

use crate::error::{Result, SyncError};
use crate::wire::ObjectSummary;

/// The `tracing` target every relay-integrity alert is logged under, so a
/// daemon or an audit sink can route them apart from ordinary sync noise.
pub const ALERT_TARGET: &str = "ah_vault_sync_client::relay_integrity";

/// One contradiction between the relay and a version it acknowledged earlier.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RelayIntegrityViolation {
    /// The relay listed or served the object below the version it acknowledged
    /// (a rollback).
    Rollback {
        /// The object id.
        object_id: String,
        /// The version the relay acknowledged earlier: the floor.
        acknowledged: u64,
        /// The version the relay presented instead.
        presented: i64,
    },
    /// The relay no longer holds an object it acknowledged (a deletion): the
    /// object was missing from its listing, or fetching it answered 404.
    Missing {
        /// The object id.
        object_id: String,
        /// The version the relay acknowledged earlier: the floor.
        acknowledged: u64,
    },
}

impl RelayIntegrityViolation {
    /// The id of the object the relay contradicted.
    pub fn object_id(&self) -> &str {
        match self {
            Self::Rollback { object_id, .. } | Self::Missing { object_id, .. } => object_id,
        }
    }

    /// The version the relay acknowledged for the object (its floor).
    pub fn acknowledged(&self) -> u64 {
        match self {
            Self::Rollback { acknowledged, .. } | Self::Missing { acknowledged, .. } => {
                *acknowledged
            }
        }
    }
}

impl fmt::Display for RelayIntegrityViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rollback {
                object_id,
                acknowledged,
                presented,
            } => write!(
                f,
                "object {object_id}: the relay presented version {presented}, below the \
                 version {acknowledged} it acknowledged (rollback)"
            ),
            Self::Missing {
                object_id,
                acknowledged,
            } => write!(
                f,
                "object {object_id}: the relay no longer holds it, although it acknowledged \
                 version {acknowledged} (deletion)"
            ),
        }
    }
}

/// The violations of an alert as one line (the [`SyncError::RelayIntegrity`]
/// message).
pub(crate) fn describe(violations: &[RelayIntegrityViolation]) -> String {
    violations.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
}

/// The floor of `object_id` in `state`: the version the relay acknowledged, or
/// `None` when it never acknowledged one (no floor, nothing to enforce).
pub(crate) fn floor_of(state: &SyncState, object_id: &str) -> Option<u64> {
    state
        .get(object_id)
        .and_then(|object| object.synced_version)
        .filter(|version| *version >= 1)
}

/// The **version-floor check**: the relay presenting an object it
/// acknowledged at `acknowledged` at version `presented` is a rollback when
/// `presented` is below it. A version no relay can hold (below 1, negative) is
/// below every floor.
fn rollback_check(
    object_id: &str,
    acknowledged: u64,
    presented: i64,
) -> Option<RelayIntegrityViolation> {
    let below = u64::try_from(presented).map_or(true, |presented| presented < acknowledged);
    below.then(|| RelayIntegrityViolation::Rollback {
        object_id: object_id.to_string(),
        acknowledged,
        presented,
    })
}

/// The **missing-object check**: an object the relay acknowledged at
/// `acknowledged` is a deletion when the relay no longer `held` it.
fn missing_check(
    object_id: &str,
    acknowledged: u64,
    held: bool,
) -> Option<RelayIntegrityViolation> {
    (!held).then(|| RelayIntegrityViolation::Missing {
        object_id: object_id.to_string(),
        acknowledged,
    })
}

/// The contradiction, if any, of the relay presenting `object_id` at
/// `presented` (`None`: the relay no longer holds it) against `state`.
pub(crate) fn presented_violation(
    state: &SyncState,
    object_id: &str,
    presented: Option<i64>,
) -> Option<RelayIntegrityViolation> {
    let acknowledged = floor_of(state, object_id)?;
    match presented {
        None => missing_check(object_id, acknowledged, false),
        Some(version) => rollback_check(object_id, acknowledged, version),
    }
}

/// The contradiction, if any, of the relay **storing** a write of `object_id`
/// over `base` (the version the write said it replaces) while the version it
/// acknowledged is `floor`. A relay that still held the acknowledged version
/// refuses such a write as stale (409), so storing it means the relay had lost
/// that version: dropped the object (`base` 0) or rolled it back to `base`.
/// The write itself restored this device's copy; the loss is still an alert.
pub(crate) fn stored_over_violation(
    object_id: &str,
    floor: Option<u64>,
    base: i64,
) -> Option<RelayIntegrityViolation> {
    let acknowledged = floor?;
    if base == 0 {
        missing_check(object_id, acknowledged, false)
    } else {
        rollback_check(object_id, acknowledged, base)
    }
}

/// Every contradiction between a relay listing and the floors of `state`: an
/// entry listed below its floor, and an acknowledged object not listed at all.
pub(crate) fn listing_violations(
    state: &SyncState,
    listing: &[ObjectSummary],
) -> Vec<RelayIntegrityViolation> {
    let mut violations = Vec::new();
    let mut listed = BTreeSet::new();
    for entry in listing {
        listed.insert(entry.object_id.as_str());
        violations.extend(presented_violation(
            state,
            &entry.object_id,
            Some(entry.version),
        ));
    }
    let floors: BTreeMap<&str, u64> = state
        .objects
        .keys()
        .filter_map(|id| floor_of(state, id).map(|floor| (id.as_str(), floor)))
        .collect();
    for (object_id, acknowledged) in floors {
        violations.extend(missing_check(
            object_id,
            acknowledged,
            listed.contains(object_id),
        ));
    }
    violations
}

/// `Ok` when there is nothing to refuse; otherwise log every violation as an
/// alert under [`ALERT_TARGET`] and return [`SyncError::RelayIntegrity`] with
/// them, ordered by object id.
pub(crate) fn refuse(mut violations: Vec<RelayIntegrityViolation>) -> Result<()> {
    if violations.is_empty() {
        return Ok(());
    }
    violations.sort_by(|a, b| a.object_id().cmp(b.object_id()));
    for violation in &violations {
        tracing::error!(
            target: ALERT_TARGET,
            object_id = violation.object_id(),
            acknowledged = violation.acknowledged(),
            "vault relay integrity alert: {violation}"
        );
    }
    Err(SyncError::RelayIntegrity { violations })
}

/// Explicit user action: accept that the relay lost the acknowledged versions
/// of `object_ids` (it was reset, replaced, or restored from a backup), by
/// dropping their floors from the local ledger. Nothing else changes: the
/// local copies stay, and the next push uploads them again (or reconciles
/// them with what the relay holds), recording new floors.
///
/// Call it only on the user's word, with the ids of the alert they confirmed
/// ([`RelayIntegrityViolation::object_id`]); a sync pass never calls it. It
/// returns the ids whose floor it dropped; an id the ledger holds no floor for
/// is ignored. Run it while no sync pass of the same vault is running: it
/// rewrites the ledger as it read it.
pub fn accept_relay_loss(vault: &Vault, object_ids: &[String]) -> Result<Vec<String>> {
    for object_id in object_ids {
        validate_object_id(object_id).map_err(|e| {
            SyncError::Malformed(format!("object id {object_id:?} is invalid: {e}"))
        })?;
    }
    let mut state = vault.read_sync_state()?;
    let mut dropped = Vec::new();
    for object_id in object_ids {
        let Some(object) = state.objects.get_mut(object_id) else {
            continue;
        };
        if object.synced_version.take().is_some() {
            dropped.push(object_id.clone());
        }
    }
    if !dropped.is_empty() {
        vault.write_sync_state_public(&state)?;
        tracing::warn!(
            target: ALERT_TARGET,
            objects = ?dropped,
            "vault relay loss accepted by the user: acknowledgement floors dropped"
        );
    }
    Ok(dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    use ah_vault::ObjectState;

    fn ledger(entries: &[(&str, u64, Option<u64>)]) -> SyncState {
        let mut state = SyncState::default();
        for (id, version, synced_version) in entries {
            state.objects.insert(
                (*id).to_string(),
                ObjectState {
                    version: *version,
                    epoch: 1,
                    synced_version: *synced_version,
                },
            );
        }
        state
    }

    fn listed(entries: &[(&str, i64)]) -> Vec<ObjectSummary> {
        entries
            .iter()
            .map(|(id, version)| ObjectSummary {
                object_id: (*id).to_string(),
                version: *version,
            })
            .collect()
    }

    /// A listing at or above every floor (including a pending local change
    /// the relay has not seen) contradicts nothing; objects without a floor
    /// may be missing or at any version.
    #[test]
    fn a_listing_at_or_above_the_floors_passes() {
        let state = ledger(&[
            ("at_floor", 3, Some(3)),
            ("above_floor", 2, Some(2)),
            ("pending_change", 5, Some(4)),
            ("never_synced", 1, None),
            ("zero_floor", 1, Some(0)),
        ]);
        let listing = listed(&[
            ("at_floor", 3),
            ("above_floor", 7),
            ("pending_change", 4),
            ("unknown_here", 1),
        ]);
        assert_eq!(listing_violations(&state, &listing), Vec::new());
        assert_eq!(refuse(listing_violations(&state, &listing)).ok(), Some(()));
    }

    /// Below the floor is a rollback; an acknowledged object that is not
    /// listed is a deletion. Both are reported together, ordered by id.
    #[test]
    fn a_rollback_and_a_deletion_are_both_reported() {
        let state = ledger(&[("b_rolled", 4, Some(4)), ("a_gone", 2, Some(2))]);
        let listing = listed(&[("b_rolled", 3)]);
        let Err(SyncError::RelayIntegrity { violations }) =
            refuse(listing_violations(&state, &listing))
        else {
            panic!("the listing must be refused");
        };
        assert_eq!(
            violations,
            vec![
                RelayIntegrityViolation::Missing {
                    object_id: "a_gone".into(),
                    acknowledged: 2,
                },
                RelayIntegrityViolation::Rollback {
                    object_id: "b_rolled".into(),
                    acknowledged: 4,
                    presented: 3,
                },
            ]
        );
    }

    /// A served version is checked like a listed one; a 404 for an
    /// acknowledged object is a deletion; a version no relay can hold is
    /// below every floor.
    #[test]
    fn a_served_version_is_checked_against_the_floor() {
        let state = ledger(&[("acked", 3, Some(3)), ("fresh", 1, None)]);
        assert_eq!(presented_violation(&state, "acked", Some(3)), None);
        assert_eq!(presented_violation(&state, "acked", Some(9)), None);
        assert_eq!(
            presented_violation(&state, "acked", Some(2)),
            Some(RelayIntegrityViolation::Rollback {
                object_id: "acked".into(),
                acknowledged: 3,
                presented: 2,
            })
        );
        assert!(matches!(
            presented_violation(&state, "acked", Some(-1)),
            Some(RelayIntegrityViolation::Rollback { presented: -1, .. })
        ));
        assert_eq!(
            presented_violation(&state, "acked", None),
            Some(RelayIntegrityViolation::Missing {
                object_id: "acked".into(),
                acknowledged: 3,
            })
        );
        assert_eq!(presented_violation(&state, "fresh", None), None);
        assert_eq!(presented_violation(&state, "fresh", Some(1)), None);
        assert_eq!(presented_violation(&state, "absent", None), None);
    }

    /// A write the relay stored over a base below the floor shows a lost
    /// version: a deletion over base 0, a rollback over an older base. A write
    /// over the floor, or of an object without one, shows nothing.
    #[test]
    fn a_write_stored_below_the_floor_shows_a_lost_version() {
        assert_eq!(
            stored_over_violation("obj", Some(1), 0),
            Some(RelayIntegrityViolation::Missing {
                object_id: "obj".into(),
                acknowledged: 1,
            })
        );
        assert_eq!(
            stored_over_violation("obj", Some(3), 2),
            Some(RelayIntegrityViolation::Rollback {
                object_id: "obj".into(),
                acknowledged: 3,
                presented: 2,
            })
        );
        assert_eq!(stored_over_violation("obj", Some(3), 3), None);
        assert_eq!(stored_over_violation("obj", None, 0), None);
    }

    /// The alert names each object, both versions and the kind.
    #[test]
    fn the_alert_message_names_the_object_and_versions() {
        let message = SyncError::RelayIntegrity {
            violations: vec![
                RelayIntegrityViolation::Rollback {
                    object_id: "obj_a".into(),
                    acknowledged: 5,
                    presented: 2,
                },
                RelayIntegrityViolation::Missing {
                    object_id: "obj_b".into(),
                    acknowledged: 1,
                },
            ],
        }
        .to_string();
        for needle in [
            "obj_a",
            "version 2",
            "version 5",
            "rollback",
            "obj_b",
            "deletion",
        ] {
            assert!(
                message.contains(needle),
                "{needle:?} missing from {message:?}"
            );
        }
    }
}
