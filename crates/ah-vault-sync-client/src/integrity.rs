// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Relay integrity: the acknowledged version of each object is a **floor**
//! (`specs/Credential-Threat-Model.md` control 8, threat T6).
//!
//! The blind relay sees only ciphertext, but it orders the writes. Whoever
//! controls it (a compromised hub, a captured server API key, a hub restored
//! from an old backup) can serve an object at an older version, or drop it,
//! and both look like ordinary relay answers. The client answers with what it
//! already knows: the version each relay last **acknowledged** for each object
//! (a push it stored, or a copy a pull installed), kept per relay vault in
//! [`crate::floors`]. A relay version only grows (a write must present
//! `stored + 1`, and the relay has no route that deletes an object), so an
//! acknowledged version is a floor:
//!
//! - an object the relay lists or serves **below** its floor was rolled back;
//! - an acknowledged object the relay no longer lists, or answers 404 for, was
//!   deleted;
//! - a write the relay **stores** over a base below the floor (an unchanged
//!   object put again, which a relay still holding the acknowledged version
//!   refuses as stale) shows that the relay had dropped or rolled back the
//!   object; the write restored the copy, and the loss is still reported;
//! - a write the relay acknowledges at **another version** than the one it was
//!   asked to store contradicts the write rule itself.
//!
//! Each is refused **per object**, the way a shared object whose provenance
//! fails is ([`SyncReport::rejected`](crate::SyncReport::rejected)): nothing
//! from the contradicting answer is installed or recorded, no upload papers
//! over it, and the local copy, its ledger entry and its floor stay as they
//! are (in the third case the only write was this device's own put of that
//! same copy). The refusal is recorded as a typed alert,
//! [`RelayIntegrityViolation`], in
//! [`SyncReport::relay_integrity`](crate::SyncReport::relay_integrity), and
//! logged as a `tracing` error under [`ALERT_TARGET`]; the pass goes on with
//! the other objects. A caller that fails closed turns the alerts into
//! [`SyncError::RelayIntegrity`] with
//! [`SyncReport::ensure_relay_integrity`](crate::SyncReport::ensure_relay_integrity)
//! (`ah credentials sync` does not do so yet).
//!
//! ## Floors and concurrent passes
//!
//! Each answer is judged against the floor as it was when the relay was asked
//! (read before the request), so a floor that another pass of the same vault
//! records meanwhile is not mistaken for the relay's contradiction. Every
//! acknowledgement is then recorded under the floor store's lock, and only if
//! it is not below the floor as it is **at that moment**: an older answer that
//! lands after another pass recorded a newer one is dropped as stale (nothing
//! is written), so a floor never drops on a sync write; it drops only by the
//! explicit user action below.
//!
//! An object without a floor at the relay vault the client talks to (never
//! acknowledged there, a relay vault the client's configuration has just
//! switched to, or one the ledger no longer holds) is synced as before.
//!
//! ## What floors cannot see yet
//!
//! **Versions are not authenticated.** A sealed object does not bind its id
//! and relay version into its AEAD, so a relay can still **relabel**: serve
//! an old ciphertext of an object under a version at or above its floor. No
//! floor detects that, until the AEAD binding task
//! (`1-ahsec-vault-aead-bind-id-version`) binds the object id and version into
//! the sealed object.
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
//! is accepted only by **explicit user action**:
//! [`VaultSyncClient::accept_relay_loss`](crate::VaultSyncClient::accept_relay_loss)
//! drops, at the relay the client talks to, the floors of the objects the user
//! names (the ids of the alert). The next push then uploads or reconciles
//! those objects, and the versions the relay acknowledges for them become
//! their new floors.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use ah_vault::{Vault, validate_object_id};

use crate::client::SyncReport;
use crate::error::{Result, SyncError};
use crate::floors::{self, RelayIdentity};
use crate::wire::ObjectSummary;

/// The `tracing` target every relay-integrity alert is logged under, so a
/// daemon or an audit sink can route them apart from ordinary sync noise.
pub const ALERT_TARGET: &str = "ah_vault_sync_client::relay_integrity";

/// One contradiction between the relay and a version it acknowledged earlier,
/// or the version it was asked to store.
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
    /// The relay acknowledged a write of the object at another version than
    /// the one it was asked to store (a write must land at exactly `stored +
    /// 1`). The version it answered is not recorded.
    Misacknowledged {
        /// The object id.
        object_id: String,
        /// The version the write asked the relay to store.
        requested: i64,
        /// The version the relay answered it stored.
        answered: i64,
    },
    /// The copy the relay served does not open under the labels the reader
    /// built from what it holds (`specs/Platform-Login-and-Credential-Sync.md`
    /// § "Object binding", "Opening"): the vault's id, the object id it asked
    /// for and the version the relay presented. In format 2 that is a copy
    /// relabelled with another version (an older ciphertext presented as a
    /// current one), moved from another object or vault, or a tombstone
    /// replayed at a later version; in format 1, a copy that does not open
    /// under the vault's key. In either, a copy whose kind is not the kind
    /// the device holds the object as (a shared copy of a personal object, or
    /// the reverse): the kind is the relay's tag, which no key covers. Nothing
    /// from it was installed, and the object's floor stayed.
    Unauthenticated {
        /// The object id asked for.
        object_id: String,
        /// The version the relay presented it at.
        presented: i64,
    },
    /// The relay served an older version of the object than the one its
    /// listing named, in the same pass (a newer one is a write that landed
    /// in between, left to the next pass). Nothing from it was installed.
    ServedBelowListing {
        /// The object id.
        object_id: String,
        /// The version the listing named.
        listed: i64,
        /// The version the fetch served.
        served: i64,
    },
}

impl RelayIntegrityViolation {
    /// The id of the object the relay contradicted.
    pub fn object_id(&self) -> &str {
        match self {
            Self::Rollback { object_id, .. }
            | Self::Missing { object_id, .. }
            | Self::Misacknowledged { object_id, .. }
            | Self::Unauthenticated { object_id, .. }
            | Self::ServedBelowListing { object_id, .. } => object_id,
        }
    }

    /// The floor the relay contradicted: the version it acknowledged for the
    /// object earlier. `None` for a misacknowledged write, which contradicts
    /// the version it was asked to store instead, and for a copy that does
    /// not open under its labels or is not the version listed, which
    /// contradict the relay's own labels.
    pub fn floor(&self) -> Option<u64> {
        match self {
            Self::Rollback { acknowledged, .. } | Self::Missing { acknowledged, .. } => {
                Some(*acknowledged)
            }
            Self::Misacknowledged { .. }
            | Self::Unauthenticated { .. }
            | Self::ServedBelowListing { .. } => None,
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
            Self::Misacknowledged {
                object_id,
                requested,
                answered,
            } => write!(
                f,
                "object {object_id}: the relay acknowledged the write as version {answered}, \
                 not the version {requested} it was asked to store (misacknowledged write)"
            ),
            Self::Unauthenticated {
                object_id,
                presented,
            } => write!(
                f,
                "object {object_id}: the copy the relay presented as version {presented} does \
                 not open under that version, this object id and this vault (relabelled, moved \
                 or replayed copy)"
            ),
            Self::ServedBelowListing {
                object_id,
                listed,
                served,
            } => write!(
                f,
                "object {object_id}: the relay listed version {listed} and served the older \
                 version {served}"
            ),
        }
    }
}

/// The violations of an alert as one line (the [`SyncError::RelayIntegrity`]
/// message).
pub(crate) fn describe(violations: &[RelayIntegrityViolation]) -> String {
    violations.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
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

/// The **acknowledged-version check**: a write the relay says it stored at
/// `answered` when it was asked to store `requested`.
pub(crate) fn misacknowledged_check(
    object_id: &str,
    requested: i64,
    answered: i64,
) -> Option<RelayIntegrityViolation> {
    (answered != requested).then(|| RelayIntegrityViolation::Misacknowledged {
        object_id: object_id.to_string(),
        requested,
        answered,
    })
}

/// The contradiction, if any, of the relay presenting `object_id` at
/// `presented` (`None`: the relay no longer holds it) while the version it
/// acknowledged for it is `floor`.
pub(crate) fn presented_violation(
    object_id: &str,
    floor: Option<u64>,
    presented: Option<i64>,
) -> Option<RelayIntegrityViolation> {
    let acknowledged = floor?;
    match presented {
        None => missing_check(object_id, acknowledged, false),
        Some(version) => rollback_check(object_id, acknowledged, version),
    }
}

/// The contradiction, if any, of a fetch of `object_id` that served version
/// `served` after the listing of the same pass named `listed`: a reader that
/// installs a pulled copy opens it under the version the listing named, so a
/// fetch must serve that version (`specs/Platform-Login-and-Credential-Sync.md`
/// § "Object binding", "Opening"). An older one contradicts the listing; a
/// newer one is a write that landed between the two requests, which the
/// caller also refuses, without an alert ([`served_newer_than_listed`]).
pub(crate) fn served_below_listing(
    object_id: &str,
    listed: i64,
    served: i64,
) -> Option<RelayIntegrityViolation> {
    (served < listed).then(|| RelayIntegrityViolation::ServedBelowListing {
        object_id: object_id.to_string(),
        listed,
        served,
    })
}

/// Whether a fetch served a newer version than the listing of the same pass
/// named: a write that landed in between, refused without an alert and left
/// to the next pass, whose listing names it.
pub(crate) fn served_newer_than_listed(listed: i64, served: i64) -> bool {
    served > listed
}

/// The contradiction of a copy of `object_id` the relay presented at
/// `presented` that does not open under its labels.
pub(crate) fn unauthenticated(object_id: &str, presented: i64) -> RelayIntegrityViolation {
    RelayIntegrityViolation::Unauthenticated {
        object_id: object_id.to_string(),
        presented,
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

/// Every contradiction between a relay listing and `floors` (the relay's
/// floors, by object id): an entry listed below its floor, and an
/// acknowledged object not listed at all.
pub(crate) fn listing_violations(
    floors: &BTreeMap<String, u64>,
    listing: &[ObjectSummary],
) -> Vec<RelayIntegrityViolation> {
    let mut violations = Vec::new();
    let mut listed = BTreeSet::new();
    for entry in listing {
        listed.insert(entry.object_id.as_str());
        violations.extend(presented_violation(
            &entry.object_id,
            floors.get(&entry.object_id).copied(),
            Some(entry.version),
        ));
    }
    for (object_id, acknowledged) in floors {
        violations.extend(missing_check(
            object_id,
            *acknowledged,
            listed.contains(object_id.as_str()),
        ));
    }
    violations
}

/// Log one violation as an alert under [`ALERT_TARGET`].
fn alert(violation: &RelayIntegrityViolation) {
    tracing::error!(
        target: ALERT_TARGET,
        object_id = violation.object_id(),
        floor = ?violation.floor(),
        "vault relay integrity alert: {violation}"
    );
}

/// Refuse the objects of `violations` **per object**: record each new one as
/// an alert in [`SyncReport::relay_integrity`] (kept ordered by object id)
/// and log it under [`ALERT_TARGET`]. Returns whether there was any
/// violation, recorded before or not, so that the caller refuses the object
/// the relay answered about.
pub(crate) fn record(
    report: &mut SyncReport,
    violations: impl IntoIterator<Item = RelayIntegrityViolation>,
) -> bool {
    let mut any = false;
    for violation in violations {
        any = true;
        if !report.relay_integrity.contains(&violation) {
            alert(&violation);
            report.relay_integrity.push(violation);
        }
    }
    report.relay_integrity.sort_by(|a, b| a.object_id().cmp(b.object_id()));
    any
}

/// Record every contradiction between a relay `listing` and `floors` (read
/// before the listing was asked for), and return the ids of the objects to
/// refuse: those listed below their floor, and those the listing left out.
pub(crate) fn record_listing(
    report: &mut SyncReport,
    floors: &BTreeMap<String, u64>,
    listing: &[ObjectSummary],
) -> BTreeSet<String> {
    let violations = listing_violations(floors, listing);
    let refused = violations.iter().map(|violation| violation.object_id().to_string()).collect();
    record(report, violations);
    refused
}

/// `Ok` when there is nothing to refuse; otherwise log every violation as an
/// alert under [`ALERT_TARGET`] and return [`SyncError::RelayIntegrity`] with
/// them, ordered by object id: the hard refusal, for an answer that must fail
/// the pass rather than one object.
pub(crate) fn refuse(mut violations: Vec<RelayIntegrityViolation>) -> Result<()> {
    if violations.is_empty() {
        return Ok(());
    }
    violations.sort_by(|a, b| a.object_id().cmp(b.object_id()));
    violations.iter().for_each(alert);
    Err(SyncError::RelayIntegrity { violations })
}

/// Explicit user action: accept that the relay vault `relay` lost the
/// acknowledged versions of `object_ids` (it was reset, replaced, or restored
/// from a backup), by dropping their floors there. Nothing else changes: the
/// local copies stay, the floors of other relays stay, and the next push
/// uploads the copies again (or reconciles them with what the relay holds),
/// recording new floors. Most callers want
/// [`VaultSyncClient::accept_relay_loss`](crate::VaultSyncClient::accept_relay_loss),
/// which names the relay it talks to.
///
/// Call it only on the user's word, with the ids of the alert they confirmed
/// ([`RelayIntegrityViolation::object_id`]); a sync pass never calls it. It
/// runs under the floor store's lock, so it neither loses nor is lost to a
/// concurrent pass's floor write. It returns the ids whose floor it dropped;
/// an id without a floor at `relay` is ignored.
pub fn accept_relay_loss(
    vault: &Vault,
    relay: &RelayIdentity,
    object_ids: &[String],
) -> Result<Vec<String>> {
    for object_id in object_ids {
        validate_object_id(object_id).map_err(|e| {
            SyncError::Malformed(format!("object id {object_id:?} is invalid: {e}"))
        })?;
    }
    let mut store = floors::lock(vault, relay)?;
    let dropped = store.drop_floors(object_ids);
    store.save()?;
    if !dropped.is_empty() {
        tracing::warn!(
            target: ALERT_TARGET,
            relay = %relay,
            objects = ?dropped,
            "vault relay loss accepted by the user: acknowledgement floors dropped"
        );
    }
    Ok(dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn floors(entries: &[(&str, u64)]) -> BTreeMap<String, u64> {
        entries.iter().map(|(id, floor)| ((*id).to_string(), *floor)).collect()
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
        let floors = floors(&[("at_floor", 3), ("above_floor", 2), ("pending_change", 4)]);
        let listing = listed(&[
            ("at_floor", 3),
            ("above_floor", 7),
            ("pending_change", 4),
            ("unknown_here", 1),
        ]);
        assert_eq!(listing_violations(&floors, &listing), Vec::new());
        assert_eq!(refuse(listing_violations(&floors, &listing)).ok(), Some(()));
    }

    /// Below the floor is a rollback; an acknowledged object that is not
    /// listed is a deletion. Both are reported together, ordered by id.
    #[test]
    fn a_rollback_and_a_deletion_are_both_reported() {
        let floors = floors(&[("b_rolled", 4), ("a_gone", 2)]);
        let listing = listed(&[("b_rolled", 3)]);
        let Err(SyncError::RelayIntegrity { violations }) =
            refuse(listing_violations(&floors, &listing))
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
    /// below every floor; an object without a floor is never refused.
    #[test]
    fn a_served_version_is_checked_against_the_floor() {
        let acked = Some(3);
        assert_eq!(presented_violation("acked", acked, Some(3)), None);
        assert_eq!(presented_violation("acked", acked, Some(9)), None);
        assert_eq!(
            presented_violation("acked", acked, Some(2)),
            Some(RelayIntegrityViolation::Rollback {
                object_id: "acked".into(),
                acknowledged: 3,
                presented: 2,
            })
        );
        assert!(matches!(
            presented_violation("acked", acked, Some(-1)),
            Some(RelayIntegrityViolation::Rollback { presented: -1, .. })
        ));
        assert_eq!(
            presented_violation("acked", acked, None),
            Some(RelayIntegrityViolation::Missing {
                object_id: "acked".into(),
                acknowledged: 3,
            })
        );
        assert_eq!(presented_violation("fresh", None, None), None);
        assert_eq!(presented_violation("fresh", None, Some(1)), None);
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

    /// A write acknowledged at the version it asked for passes; at any other,
    /// above or below, it is misacknowledged.
    #[test]
    fn a_write_must_be_acknowledged_at_the_version_it_asked_for() {
        assert_eq!(misacknowledged_check("obj", 3, 3), None);
        for answered in [1, 2, 4, 7, -1] {
            assert_eq!(
                misacknowledged_check("obj", 3, answered),
                Some(RelayIntegrityViolation::Misacknowledged {
                    object_id: "obj".into(),
                    requested: 3,
                    answered,
                }),
                "answered {answered}"
            );
        }
    }

    /// Recording keeps each distinct alert once, ordered by object id, and
    /// tells the caller to refuse the object even when the alert was already
    /// recorded; a listing's alerts name the objects to refuse.
    #[test]
    fn alerts_are_recorded_once_per_violation_and_name_the_refused_objects() {
        let floors = floors(&[("b_rolled", 4), ("a_gone", 2), ("c_ok", 1)]);
        let mut report = SyncReport::default();
        let refused = record_listing(
            &mut report,
            &floors,
            &listed(&[("b_rolled", 3), ("c_ok", 1)]),
        );
        assert_eq!(
            refused,
            BTreeSet::from(["a_gone".to_string(), "b_rolled".to_string()])
        );
        let first = vec![
            RelayIntegrityViolation::Missing {
                object_id: "a_gone".into(),
                acknowledged: 2,
            },
            RelayIntegrityViolation::Rollback {
                object_id: "b_rolled".into(),
                acknowledged: 4,
                presented: 3,
            },
        ];
        assert_eq!(report.relay_integrity, first);
        assert!(record(
            &mut report,
            presented_violation("a_gone", floors.get("a_gone").copied(), None)
        ));
        assert_eq!(
            report.relay_integrity, first,
            "an alert already recorded is not repeated"
        );
        assert!(!record(
            &mut report,
            presented_violation("c_ok", Some(1), Some(1))
        ));
        let Err(SyncError::RelayIntegrity { violations }) = report.ensure_relay_integrity() else {
            panic!("a report with alerts must fail closed on request");
        };
        assert_eq!(violations, first);
        assert!(SyncReport::default().ensure_relay_integrity().is_ok());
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
                RelayIntegrityViolation::Misacknowledged {
                    object_id: "obj_c".into(),
                    requested: 4,
                    answered: 9,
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
            "obj_c",
            "version 9",
            "version 4",
            "misacknowledged",
        ] {
            assert!(
                message.contains(needle),
                "{needle:?} missing from {message:?}"
            );
        }
    }
}
