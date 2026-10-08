// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore authenticode behaviourally canonicality nixbase posixacl tpmrm unwritable wdac zeroized zeroizing abcdfghijklmnpqrsvwxyz

//! Transparency-log inclusion for **every** release, verified against a
//! **locally pinned** checkpoint (TPWI **M23** deliverable 1).
//!
//! # One implementation of RFC 6962, not two
//!
//! The Merkle tree, the inclusion proof, the consistency proof and their
//! verifiers are **M13's**
//! ([`ah_transparency_log`], which `ah-platform-api` re-exports), and this module
//! depends on them rather than reimplementing them. That is a correctness
//! decision, not a tidiness one: two implementations of a transparency log are
//! two sources of truth about what the log contains, and the second one is the
//! one an auditor has never checked. What M23 adds is the *client policy* — what
//! a native release's log entry is, and which root it is verified against.
//!
//! # Why the pinned checkpoint is the whole mechanism
//!
//! Inclusion in "a log" is worth nothing if the log is whichever log the server
//! names. The ledger's third failure case is exactly that: *"server-side pin
//! tampering"*. So the root an inclusion proof is checked against is never
//! supplied with the proof. It is derived from a checkpoint held in
//! [`crate::policy`]'s store, and a newer checkpoint is accepted **only** when a
//! consistency proof shows the pinned tree is a prefix of it:
//!
//! ```text
//!   pinned (T0, root0)  ──consistency proof──▶  claimed (T1, root1)
//!                                                     │
//!                                            inclusion proof for the release
//!                                                     ▼
//!                                              LoggedRelease
//! ```
//!
//! A forked log fails the consistency step, because a fork is precisely a tree
//! the pinned one is *not* a prefix of. A log that dropped or rewrote the
//! release fails it too. Neither failure depends on the server being honest
//! about anything, which is what makes the check meaningful.
//!
//! # The entry has no accessors until it is verified
//!
//! [`UnverifiedReleaseRecord`] holds the entry as opaque bytes and exposes no
//! field. The only way to read the release's name, version or signing identity
//! is [`verify_release_in_log`], which returns a [`LoggedRelease`] — M19's
//! `UnverifiedArtifact` pattern, applied to a log record.

use serde::{Deserialize, Serialize};

use ah_transparency_log::{
    MAX_TREE_SIZE, NodeHash, ProofRefusal, leaf_hash, verify_consistency, verify_inclusion,
};

/// The append-only log a publisher operates, re-exported through **this** door.
///
/// # Why a re-export rather than a dependency each dependent adds
///
/// A dependent that needs to *build* a log — this crate's own integration tests,
/// and `ah-iwa-executor`'s release fixtures — otherwise has to name the log
/// crate itself. Concentrating it here left **one** site to re-point when the
/// dependency inversion ran, and that is exactly what happened: this line read
/// `ah_platform_api::third_party::sdk::transparency::MerkleTree` while the log
/// still lived in `platform/`, and re-pointing it to `ah_transparency_log` moved
/// every dependent with it without touching any of them.
///
/// The rule that forced the move is that the dependency runs `platform` → main
/// repo only. This crate is in the main repo, so the log it shares with M13
/// could not stay on the far side of that edge; it is now a parent crate and
/// `ah-platform-api` re-exports it.
///
/// Behind `test-support` because a *client* verifies proofs
/// ([`verify_release_in_log`]) and never builds a tree; only a publisher or a
/// fixture does.
#[cfg(any(test, feature = "test-support"))]
pub use ah_transparency_log::MerkleTree;

/// The largest release-log entry the verifier will look at, in bytes.
///
/// A release entry is a few hundred bytes. The bound exists because the record
/// arrives from a publisher or an auto-updater and is deserialized by a client,
/// so it is census axis 4 applied to an attacker-supplied byte string: without
/// it, `verify` is a `serde_json` parse over an input of the attacker's
/// choosing. Checked **before** any hashing.
pub const MAX_RELEASE_ENTRY_BYTES: usize = 8 * 1024;

/// The canonical log entry for one native release.
///
/// Reachable only through [`LoggedRelease`], which is reachable only through
/// [`verify_release_in_log`]. Deserialized in exactly one private place.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseLogEntry {
    /// The externally assigned artifact hash — on Linux, the Nix store path's
    /// hash component. This is the value a pin names and a measurement
    /// produces; the log entry *records* it, it does not assert it.
    pub artifact_hash: String,
    /// The store entry name (`<hash>-<name>`), so an auditor reading the log can
    /// locate the artifact.
    pub artifact_name: String,
    /// The release version, for humans and for the consent prompt.
    pub version: String,
    /// The OS code-signing identity the artifact was published under, where the
    /// platform has one. Empty on a Linux/Nix publication, and
    /// [`crate::policy::PinnedPolicy`] records whether it is required.
    pub signing_identity: String,
}

impl ReleaseLogEntry {
    /// The bytes the log leaf is taken over.
    ///
    /// Canonicality comes from the struct's declared field order (no maps, no
    /// floats), the same way M19's conformance artifact gets it. A *verifier*
    /// never relies on this: [`verify_release_in_log`] hashes the bytes it was
    /// **given**, so a publisher and a client cannot disagree about whitespace.
    /// This exists for the publishing side and for fixtures.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
}

/// A log checkpoint: a tree size and the root at that size.
///
/// The **pinned** one comes from [`crate::policy`]'s store and is trusted
/// because of where it is stored. A **claimed** one arrives with an update
/// proposal and is trusted only after a consistency proof.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LogCheckpoint {
    /// Number of entries in the log at this checkpoint.
    pub tree_size: u64,
    /// The Merkle tree head at `tree_size`, hex-free: 32 raw bytes.
    pub root: NodeHash,
}

/// Why a release was not accepted as logged.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum LogRefusal {
    /// The record's bytes exceed [`MAX_RELEASE_ENTRY_BYTES`].
    #[error(
        "the release record is {bytes} bytes; the verifier looks at at most {max}, because the \
         record arrives from a publisher and a parse is unbounded work otherwise"
    )]
    RecordTooLarge {
        /// Size supplied.
        bytes: usize,
        /// The bound.
        max: usize,
    },
    /// The pinned checkpoint and the claimed one are not an old-then-new pair,
    /// or the consistency proof does not reconcile them.
    ///
    /// This is the **log fork** refusal, and the one that answers server-side
    /// pin tampering: a server that publishes a different history cannot produce
    /// a consistency proof from the root the client already has.
    #[error(
        "the log the publisher presented (size {claimed_size}) is not an extension of the pinned \
         log (size {pinned_size}): {refusal}. A log that cannot be reconciled with the pinned \
         checkpoint is a different log, and inclusion in it proves nothing"
    )]
    LogForked {
        /// The locally pinned tree size.
        pinned_size: u64,
        /// The size the publisher claimed.
        claimed_size: u64,
        /// M13's verifier's reason.
        refusal: ProofRefusal,
    },
    /// The release is not in the log at the index claimed.
    #[error(
        "the release is not in the log at index {index} of a tree of {tree_size}: {refusal}. \
         Every release must be publicly logged before it can be pinned"
    )]
    NotIncluded {
        /// The claimed leaf index.
        index: u64,
        /// The claimed tree size.
        tree_size: u64,
        /// M13's verifier's reason.
        refusal: ProofRefusal,
    },
    /// The record's bytes are not a release entry.
    #[error("the release record did not parse after its inclusion proof verified: {detail}")]
    Unparseable {
        /// The parse error.
        detail: String,
    },
    /// A tree size past M13's [`MAX_TREE_SIZE`].
    #[error("a declared tree size of {size} is past the bound of {MAX_TREE_SIZE}")]
    TreeSizeOutOfRange {
        /// The size declared.
        size: u64,
    },
}

/// A release record as it arrives from a publisher or an auto-updater: **opaque
/// bytes**, plus the log coordinates the publisher claims for them.
///
/// # There is deliberately no accessor for any field of the entry
///
/// Not `artifact_hash()`, not `version()`, not `signing_identity()`. The
/// ordering claim — *the log is checked before the release's own description of
/// itself is read* — is enforced by there being nothing to read.
/// [`verify_release_in_log`] consumes `self`, so a caller cannot keep the
/// unverified handle and read from it afterwards either.
///
/// [`Self::byte_len`] exists because a length is a property of the byte string
/// rather than a field of the entry, and it is what the size bound is expressed
/// in.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UnverifiedReleaseRecord {
    /// The canonical entry bytes, exactly as published.
    entry_bytes: Vec<u8>,
    /// The leaf index the publisher claims.
    index: u64,
    /// The checkpoint the publisher claims, against which the inclusion proof
    /// was computed.
    claimed_checkpoint: LogCheckpoint,
    /// The inclusion proof for `index` in `claimed_checkpoint`.
    inclusion_proof: Vec<NodeHash>,
    /// The consistency proof from the client's pinned checkpoint to
    /// `claimed_checkpoint`.
    consistency_proof: Vec<NodeHash>,
}

impl UnverifiedReleaseRecord {
    /// Wrap what a publisher sent. Infallible and non-parsing by design.
    pub fn new(
        entry_bytes: Vec<u8>,
        index: u64,
        claimed_checkpoint: LogCheckpoint,
        inclusion_proof: Vec<NodeHash>,
        consistency_proof: Vec<NodeHash>,
    ) -> Self {
        Self {
            entry_bytes,
            index,
            claimed_checkpoint,
            inclusion_proof,
            consistency_proof,
        }
    }

    /// The record's length in bytes. See the type's documentation for why this
    /// is not a field read.
    pub fn byte_len(&self) -> usize {
        self.entry_bytes.len()
    }

    /// The checkpoint the publisher claims.
    ///
    /// Safe to expose unverified: it is the publisher's assertion about *the
    /// log*, not about the release, and the whole point of
    /// [`verify_release_in_log`] is that this value is reconciled against the
    /// pinned one rather than believed. A caller that displayed it would be
    /// displaying a claim, which is what it is.
    pub fn claimed_checkpoint(&self) -> LogCheckpoint {
        self.claimed_checkpoint
    }
}

/// A release whose inclusion in the pinned log **has** been verified.
///
/// Private fields, no public constructor, no `Default`, no `Deserialize`. The
/// only producer is [`verify_release_in_log`], so holding one is proof that the
/// consistency proof and the inclusion proof both verified — which is what makes
/// the ordering a property of the type system rather than of a comment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoggedRelease {
    entry: ReleaseLogEntry,
    /// The checkpoint the release was proved against — now verified as an
    /// extension of the pinned one, and therefore the checkpoint a new pin
    /// should carry.
    checkpoint: LogCheckpoint,
    index: u64,
    /// Private, unit-valued: blocks struct-literal construction anywhere else.
    _sealed: (),
}

impl LoggedRelease {
    /// The entry's fields, now that reading them is licensed.
    pub fn entry(&self) -> &ReleaseLogEntry {
        &self.entry
    }

    /// The verified checkpoint — an extension of the pinned one.
    pub fn checkpoint(&self) -> LogCheckpoint {
        self.checkpoint
    }

    /// The leaf index the release occupies.
    pub fn index(&self) -> u64 {
        self.index
    }
}

/// Verify that `record` is in the log the client has pinned.
///
/// # The order, stated as what the code does
///
/// 1. The record's **size** is bounded. Axis 4, before any cryptography: the
///    bytes are attacker-supplied and both hashing and parsing are proportional
///    to them.
/// 2. The claimed tree size is bounded by M13's [`MAX_TREE_SIZE`], so a hostile
///    size is refused before any proof is walked.
/// 3. The **consistency** proof is checked: the pinned tree must be a prefix of
///    the claimed one. Until this holds, the claimed root is just bytes.
/// 4. The **inclusion** proof is checked against the now-reconciled root.
/// 5. **Only then** are the bytes parsed into fields.
///
/// A record that is both in a forked log and unparseable therefore reports
/// [`LogRefusal::LogForked`], and that pair is the distinguishing fixture for
/// the ordering claim.
pub fn verify_release_in_log(
    pinned: &LogCheckpoint,
    record: UnverifiedReleaseRecord,
) -> Result<LoggedRelease, LogRefusal> {
    if record.entry_bytes.len() > MAX_RELEASE_ENTRY_BYTES {
        return Err(LogRefusal::RecordTooLarge {
            bytes: record.entry_bytes.len(),
            max: MAX_RELEASE_ENTRY_BYTES,
        });
    }
    let claimed = record.claimed_checkpoint;
    if claimed.tree_size > MAX_TREE_SIZE || pinned.tree_size > MAX_TREE_SIZE {
        return Err(LogRefusal::TreeSizeOutOfRange {
            size: claimed.tree_size.max(pinned.tree_size),
        });
    }
    // Step 3. The pinned checkpoint is the client's own; the claimed one has to
    // earn its place by being an extension of it.
    verify_consistency(
        pinned.tree_size,
        &pinned.root,
        claimed.tree_size,
        &claimed.root,
        &record.consistency_proof,
    )
    .map_err(|refusal| LogRefusal::LogForked {
        pinned_size: pinned.tree_size,
        claimed_size: claimed.tree_size,
        refusal,
    })?;
    // Step 4. The leaf hash is over the bytes we were *given*, never over a
    // re-serialization, so a publisher and a client cannot disagree about
    // encoding.
    let leaf = leaf_hash(&record.entry_bytes);
    verify_inclusion(
        &leaf,
        record.index,
        claimed.tree_size,
        &record.inclusion_proof,
        &claimed.root,
    )
    .map_err(|refusal| LogRefusal::NotIncluded {
        index: record.index,
        tree_size: claimed.tree_size,
        refusal,
    })?;
    // Step 5. The proofs held. Now, and not before, the bytes become fields.
    let entry: ReleaseLogEntry =
        serde_json::from_slice(&record.entry_bytes).map_err(|err| LogRefusal::Unparseable {
            detail: err.to_string(),
        })?;
    Ok(LoggedRelease {
        entry,
        checkpoint: claimed,
        index: record.index,
        _sealed: (),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ah_transparency_log::MerkleTree;

    /// A publisher's log, so fixtures build records the same way a real
    /// publisher would: append the canonical entry bytes, then emit the two
    /// proofs from the tree.
    pub(crate) struct PublisherLog {
        tree: MerkleTree,
    }

    impl PublisherLog {
        pub(crate) fn new() -> Self {
            Self {
                tree: MerkleTree::new(),
            }
        }

        /// Append an unrelated entry, so a release's index is not 0 and the
        /// proofs are non-trivial.
        pub(crate) fn pad(&mut self, label: &str) -> u64 {
            self.tree.append(label.as_bytes())
        }

        pub(crate) fn publish(&mut self, entry: &ReleaseLogEntry) -> u64 {
            self.tree.append(&entry.canonical_bytes())
        }

        pub(crate) fn checkpoint(&self) -> LogCheckpoint {
            LogCheckpoint {
                tree_size: self.tree.len(),
                root: self.tree.root(),
            }
        }

        pub(crate) fn checkpoint_at(&self, size: u64) -> LogCheckpoint {
            LogCheckpoint {
                tree_size: size,
                root: self.tree.historical_root(size).expect("size in range"),
            }
        }

        /// A record for the release at `index`, proved against the current head
        /// and reconciled from `pinned_size`.
        pub(crate) fn record(
            &self,
            entry: &ReleaseLogEntry,
            index: u64,
            pinned_size: u64,
        ) -> UnverifiedReleaseRecord {
            UnverifiedReleaseRecord::new(
                entry.canonical_bytes(),
                index,
                self.checkpoint(),
                self.tree.inclusion_proof(index).expect("index in range"),
                self.tree.consistency_proof(pinned_size).expect("pinned size in range"),
            )
        }
    }

    pub(crate) fn entry(hash: &str, version: &str) -> ReleaseLogEntry {
        ReleaseLogEntry {
            artifact_hash: hash.to_string(),
            artifact_name: format!("{hash}-ah"),
            version: version.to_string(),
            signing_identity: String::new(),
        }
    }

    /// The happy path, and the one-variable negatives around it.
    #[test]
    fn a_logged_release_verifies_against_the_pinned_checkpoint() {
        let mut log = PublisherLog::new();
        for n in 0..5 {
            log.pad(&format!("older-release-{n}"));
        }
        let pinned = log.checkpoint();
        let release = entry(&"a".repeat(32), "2.0.0");
        let index = log.publish(&release);
        log.pad("a-later-unrelated-entry");

        let verified =
            verify_release_in_log(&pinned, log.record(&release, index, pinned.tree_size))
                .expect("an honestly logged release must verify");
        assert_eq!(verified.entry(), &release);
        assert_eq!(verified.index(), index);
        assert_eq!(verified.checkpoint(), log.checkpoint());

        // One variable: the index. The record's proof is for `index`, so
        // claiming a different one fails inclusion rather than consistency.
        let mut wrong_index = log.record(&release, index, pinned.tree_size);
        wrong_index.index = index + 1;
        assert!(matches!(
            verify_release_in_log(&pinned, wrong_index),
            Err(LogRefusal::NotIncluded { .. })
        ));

        // One variable: the entry bytes. A release not in the log is refused.
        let impostor = entry(&"b".repeat(32), "2.0.0");
        let mut swapped = log.record(&release, index, pinned.tree_size);
        swapped.entry_bytes = impostor.canonical_bytes();
        assert!(matches!(
            verify_release_in_log(&pinned, swapped),
            Err(LogRefusal::NotIncluded { .. })
        ));
    }

    /// **Server-side pin tampering.** A publisher serving a *forked* log cannot
    /// reconcile it with the root the client pinned — even when the release is
    /// genuinely included in the fork.
    #[test]
    fn a_forked_log_is_refused_even_when_the_release_is_in_it() {
        // The honest history the client pinned.
        let mut honest = PublisherLog::new();
        for n in 0..5 {
            honest.pad(&format!("older-release-{n}"));
        }
        let pinned = honest.checkpoint();

        // A fork: same length prefix, one earlier entry rewritten. The attacker
        // then genuinely appends the release, so inclusion in *this* log holds.
        let mut forked = PublisherLog::new();
        for n in 0..5 {
            if n == 2 {
                forked.pad("older-release-2-but-rewritten");
            } else {
                forked.pad(&format!("older-release-{n}"));
            }
        }
        let release = entry(&"c".repeat(32), "9.9.9");
        let index = forked.publish(&release);

        // Positive control on the same axis: the record verifies against the
        // fork's OWN prefix checkpoint, so the refusal below is about the pinned
        // root and not about a malformed proof.
        let forks_own_pin = forked.checkpoint_at(5);
        assert_ne!(forks_own_pin.root, pinned.root);
        verify_release_in_log(&forks_own_pin, forked.record(&release, index, 5))
            .expect("the fork's record is internally consistent");

        // Exactly one variable: the checkpoint it is presented against.
        match verify_release_in_log(&pinned, forked.record(&release, index, 5)) {
            Err(LogRefusal::LogForked {
                pinned_size,
                claimed_size,
                ..
            }) => {
                assert_eq!(pinned_size, 5);
                assert_eq!(claimed_size, 6);
            }
            other => panic!("a forked log must be refused; got {other:?}"),
        }
    }

    /// The ordering claim: the consistency check runs before the inclusion
    /// check, and the parse runs after both.
    ///
    /// The distinguishing fixture is an input failing **both** — a forked log
    /// *and* unparseable bytes — plus a control identical but for one variable
    /// that fails only the later one.
    #[test]
    fn the_log_checks_precede_the_parse_and_consistency_precedes_inclusion() {
        let mut honest = PublisherLog::new();
        for n in 0..4 {
            honest.pad(&format!("e{n}"));
        }
        let pinned = honest.checkpoint();

        let mut forked = PublisherLog::new();
        for n in 0..4 {
            let label = if n == 1 {
                "e1-rewritten".to_string()
            } else {
                format!("e{n}")
            };
            forked.pad(&label);
        }
        let garbage = b"{not json".to_vec();
        let index = forked.tree.append(&garbage);

        // Fails consistency AND inclusion AND the parse. Reports the first.
        let both = forked.record_raw(garbage.clone(), index, 4);
        assert!(matches!(
            verify_release_in_log(&pinned, both),
            Err(LogRefusal::LogForked { .. })
        ));

        // One variable — the log is the honest one, so consistency passes and
        // the next stage answers. The bytes are still unparseable, and the
        // bytes are still *not* in the honest log, so inclusion answers before
        // the parse.
        let mut honest2 = PublisherLog::new();
        for n in 0..4 {
            honest2.pad(&format!("e{n}"));
        }
        honest2.pad("e4");
        let not_included = honest2.record_raw(garbage.clone(), 4, 4);
        assert!(matches!(
            verify_release_in_log(&pinned, not_included),
            Err(LogRefusal::NotIncluded { .. })
        ));

        // One variable again — now the garbage IS in the honest log, so both
        // proofs pass and only the parse can answer. This is the fixture that
        // proves the parse is reached at all, which `assert!(is_err())` on the
        // two above cannot.
        let mut honest3 = PublisherLog::new();
        for n in 0..4 {
            honest3.pad(&format!("e{n}"));
        }
        let garbage_index = honest3.tree.append(&garbage);
        match verify_release_in_log(&pinned, honest3.record_raw(garbage, garbage_index, 4)) {
            Err(LogRefusal::Unparseable { .. }) => {}
            other => panic!("a logged-but-unparseable record must reach the parse; got {other:?}"),
        }
    }

    /// The size bound is checked before anything else, including before the
    /// tree-size bound and the proofs.
    #[test]
    fn an_oversized_record_is_refused_before_any_proof_is_walked() {
        let mut log = PublisherLog::new();
        log.pad("only");
        let pinned = log.checkpoint();

        // Exactly at the bound: not refused for size. (It is refused for
        // inclusion, which is the point — the bound is inclusive.)
        let at_bound = vec![b'x'; MAX_RELEASE_ENTRY_BYTES];
        assert_eq!(at_bound.len(), MAX_RELEASE_ENTRY_BYTES);
        assert!(matches!(
            verify_release_in_log(&pinned, log.record_raw(at_bound.clone(), 0, 1)),
            Err(LogRefusal::NotIncluded { .. })
        ));

        // Exactly one past it, derived from the at-bound case so the pair
        // cannot separate.
        let mut past = at_bound;
        past.push(b'x');
        match verify_release_in_log(&pinned, log.record_raw(past, 0, 1)) {
            Err(LogRefusal::RecordTooLarge { bytes, max }) => {
                assert_eq!(bytes, MAX_RELEASE_ENTRY_BYTES + 1);
                assert_eq!(max, MAX_RELEASE_ENTRY_BYTES);
            }
            other => panic!("one byte past the bound must be refused for size; got {other:?}"),
        }

        // A hostile tree size costs one comparison, with a million-hash proof
        // never walked.
        let flood = UnverifiedReleaseRecord::new(
            b"{}".to_vec(),
            0,
            LogCheckpoint {
                tree_size: u64::MAX,
                root: [0u8; 32],
            },
            vec![[0u8; 32]; 1_000_000],
            vec![[0u8; 32]; 1_000_000],
        );
        assert!(matches!(
            verify_release_in_log(&pinned, flood),
            Err(LogRefusal::TreeSizeOutOfRange { size }) if size == u64::MAX
        ));
    }

    impl PublisherLog {
        /// A record over arbitrary bytes, for fixtures that need a record whose
        /// payload is not a well-formed entry.
        pub(crate) fn record_raw(
            &self,
            entry_bytes: Vec<u8>,
            index: u64,
            pinned_size: u64,
        ) -> UnverifiedReleaseRecord {
            UnverifiedReleaseRecord::new(
                entry_bytes,
                index,
                self.checkpoint(),
                self.tree.inclusion_proof(index).unwrap_or_else(|| vec![[0u8; 32]]),
                self.tree.consistency_proof(pinned_size).unwrap_or_default(),
            )
        }
    }
}
