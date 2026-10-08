// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore Rekor Sigstore

//! The **append-only code-transparency log** the SDK release is measured into
//! (TPWI **M13** deliverable 3).
//!
//! # Why a real log and not a table
//!
//! Spec lines 3086-3090 state the property the log exists to buy:
//!
//! > AH **cannot push a targeted malicious SDK to one site** without it being
//! > publicly visible in the log.
//!
//! A mutable table of published digests does not buy that. The operator can add
//! a row for the targeted build, serve it to one site, and delete the row —
//! and every auditor who looks afterwards sees a consistent history. What buys
//! it is **append-only-ness a third party can verify**, which is what an RFC
//! 6962 Merkle tree gives: a *consistency proof* between a root an auditor
//! recorded earlier and the root they see now, which exists if and only if the
//! earlier tree is a prefix of the later one.
//!
//! So this module implements the two proofs, not just the tree:
//!
//! * [`MerkleTree::inclusion_proof`] / [`verify_inclusion`] — "my pinned digest
//!   is in the log", the check `SdkReleaseManifest` verification performs
//!   (`ah_platform_api::third_party::sdk::release`).
//! * [`MerkleTree::consistency_proof`] / [`verify_consistency`] — "the log I am
//!   looking at contains the log I looked at last time", the check that makes
//!   deletion and rewriting detectable.
//!
//! Hashing follows RFC 6962 §2.1 exactly, including the domain separators that
//! stop a second-preimage attack from presenting an interior node as a leaf:
//! `MTH({d}) = SHA-256(0x00 ‖ d)` and `MTH(D) = SHA-256(0x01 ‖ left ‖ right)`.
//! <https://www.rfc-editor.org/rfc/rfc6962#section-2.1>
//!
//! Proof **verification** follows the decomposition RFC 9162 §2.1.3 describes
//! and the Certificate Transparency reference verifier implements — the proof
//! is split into an *inner* run (siblings at levels where the node has one) and
//! a *border* run (the left-hand sub-tree roots above it), which is what makes
//! the expected length computable in `O(1)` from `{index, tree_size}` alone.
//! <https://www.rfc-editor.org/rfc/rfc9162#section-2.1.3>
//!
//! # The verifiers are the attacker-facing half
//!
//! A log *server* is AH's. A proof *verifier* runs against bytes a client
//! supplied — a registration request carries the inclusion proof for the release
//! the client pinned. So [`verify_inclusion`] and [`verify_consistency`] are
//! written to the rules an unauthenticated parser needs: no recursion, no
//! allocation proportional to the input, and an **exact** expected proof length
//! derived from the tree size, so a caller cannot hand over a ten-million-hash
//! path and make the verifier walk it. See [`MAX_TREE_SIZE`].

use std::fmt;

use sha2::{Digest, Sha256};

/// A 32-byte SHA-256 node hash.
pub type NodeHash = [u8; 32];

/// The largest tree the verifiers will reason about.
///
/// `2^40` entries is far past any plausible release count and bounds the proof
/// length at 40 hashes, which is what makes [`inclusion_proof_len`] a usable
/// refusal rather than a formality. The bound exists because the proof length is
/// **attacker-supplied** at a registration surface; without it a declared tree
/// size of `u64::MAX` asks the verifier for a 64-step walk over a vector the
/// attacker chose the length of.
pub const MAX_TREE_SIZE: u64 = 1 << 40;

/// RFC 6962 §2.1 leaf hash: `SHA-256(0x00 ‖ entry)`.
pub fn leaf_hash(entry: &[u8]) -> NodeHash {
    let mut hasher = Sha256::new();
    hasher.update([0x00u8]);
    hasher.update(entry);
    hasher.finalize().into()
}

/// RFC 6962 §2.1 interior hash: `SHA-256(0x01 ‖ left ‖ right)`.
fn node_hash(left: &NodeHash, right: &NodeHash) -> NodeHash {
    let mut hasher = Sha256::new();
    hasher.update([0x01u8]);
    hasher.update(left);
    hasher.update(right);
    hasher.finalize().into()
}

/// The root of an empty tree: `SHA-256()` of the empty string (RFC 6962 §2.1).
fn empty_root() -> NodeHash {
    Sha256::digest([]).into()
}

/// The largest power of two strictly less than `n` (RFC 6962's `k`).
fn split_point(n: usize) -> usize {
    debug_assert!(n > 1);
    let mut k = 1usize;
    while k * 2 < n {
        k *= 2;
    }
    k
}

/// The `{inner, border}` decomposition of an inclusion proof for `index` in a
/// tree of `size` leaves (RFC 9162 §2.1.3).
///
/// `inner` is the number of levels at which the node has a sibling inside the
/// tree; `border` is the number of complete left sub-tree roots stacked above
/// it. Their sum is the proof's exact length, which is why this is computed
/// **before** any hash is touched.
fn decompose(index: u64, size: u64) -> (usize, usize) {
    let inner = (64 - (index ^ (size - 1)).leading_zeros()) as usize;
    let border = (index >> inner).count_ones() as usize;
    (inner, border)
}

/// How many hashes an honest inclusion proof for `index` in a tree of
/// `tree_size` leaves contains.
///
/// `None` for a tree size past [`MAX_TREE_SIZE`] or an out-of-range index.
/// Every verifier checks the supplied proof against this **before** walking it,
/// so a hostile length is refused in `O(1)`.
pub fn inclusion_proof_len(index: u64, tree_size: u64) -> Option<usize> {
    if tree_size == 0 || tree_size > MAX_TREE_SIZE || index >= tree_size {
        return None;
    }
    let (inner, border) = decompose(index, tree_size);
    Some(inner + border)
}

/// Fold the inner run: at each level the proof element is the sibling, on the
/// side the corresponding bit of `index` selects.
fn chain_inner(seed: NodeHash, proof: &[NodeHash], index: u64) -> NodeHash {
    let mut acc = seed;
    for (level, sibling) in proof.iter().enumerate() {
        acc = if (index >> level) & 1 == 0 {
            node_hash(&acc, sibling)
        } else {
            node_hash(sibling, &acc)
        };
    }
    acc
}

/// Fold the inner run, taking **only** the left-hand steps.
///
/// This is what reconstructs the *old* root inside a consistency proof: the
/// right-hand steps belong to leaves the old tree did not contain.
fn chain_inner_right(seed: NodeHash, proof: &[NodeHash], index: u64) -> NodeHash {
    let mut acc = seed;
    for (level, sibling) in proof.iter().enumerate() {
        if (index >> level) & 1 == 1 {
            acc = node_hash(sibling, &acc);
        }
    }
    acc
}

/// Fold the border run: every remaining element is a left sibling.
fn chain_border_right(seed: NodeHash, proof: &[NodeHash]) -> NodeHash {
    let mut acc = seed;
    for sibling in proof {
        acc = node_hash(sibling, &acc);
    }
    acc
}

/// Why a proof did not verify.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProofRefusal {
    /// The declared tree size is zero or past [`MAX_TREE_SIZE`].
    TreeSizeOutOfRange,
    /// The leaf index is not inside the declared tree.
    IndexOutOfRange,
    /// The proof is not the length an honest proof for this position has.
    ///
    /// Carries both figures because "wrong length" is the refusal a hostile
    /// caller most often earns, and an operator needs to see which side is off.
    /// Both are lengths, not content — the refusal quotes no supplied hash.
    WrongProofLength {
        /// The length supplied.
        supplied: usize,
        /// The length an honest proof has.
        expected: usize,
    },
    /// The proof recomputes a different root.
    RootMismatch,
    /// The two tree sizes are not an old-then-new pair, or the old size is zero.
    InconsistentSizes,
}

impl fmt::Display for ProofRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TreeSizeOutOfRange => f.write_str("the declared tree size is out of range"),
            Self::IndexOutOfRange => f.write_str("the leaf index is outside the declared tree"),
            Self::WrongProofLength { supplied, expected } => write!(
                f,
                "the proof carries {supplied} hashes; an honest proof for this position carries \
                 {expected}"
            ),
            Self::RootMismatch => f.write_str("the proof recomputes a different root"),
            Self::InconsistentSizes => {
                f.write_str("the two tree sizes are not an old-then-new pair")
            }
        }
    }
}

impl std::error::Error for ProofRefusal {}

/// Verify an RFC 6962 inclusion proof.
///
/// The length check runs **first** and is exact, so a proof of any other length
/// costs one comparison rather than a walk.
pub fn verify_inclusion(
    leaf: &NodeHash,
    index: u64,
    tree_size: u64,
    proof: &[NodeHash],
    root: &NodeHash,
) -> Result<(), ProofRefusal> {
    if tree_size == 0 || tree_size > MAX_TREE_SIZE {
        return Err(ProofRefusal::TreeSizeOutOfRange);
    }
    if index >= tree_size {
        return Err(ProofRefusal::IndexOutOfRange);
    }
    let (inner, border) = decompose(index, tree_size);
    if proof.len() != inner + border {
        return Err(ProofRefusal::WrongProofLength {
            supplied: proof.len(),
            expected: inner + border,
        });
    }
    let computed = chain_inner(*leaf, &proof[..inner], index);
    let computed = chain_border_right(computed, &proof[inner..]);
    if computed == *root {
        Ok(())
    } else {
        Err(ProofRefusal::RootMismatch)
    }
}

/// Verify an RFC 6962 consistency proof between `old_size` and `new_size`.
///
/// This is the **append-only** check: it succeeds exactly when the tree of
/// `old_size` leaves is a prefix of the tree of `new_size` leaves. A deleted or
/// rewritten entry makes it fail, which is the property a mutable table cannot
/// offer.
///
/// `old_size == 0` is refused rather than trivially accepted. RFC 6962 treats
/// the empty tree as a prefix of everything, which is *true* and useless here:
/// an auditor who "verified" against a zero-size snapshot has verified nothing,
/// and a caller able to supply the old size could always choose zero. Refusing
/// keeps the call meaningful, and `consistency_refuses_unordered_sizes` pins it.
pub fn verify_consistency(
    old_size: u64,
    old_root: &NodeHash,
    new_size: u64,
    new_root: &NodeHash,
    proof: &[NodeHash],
) -> Result<(), ProofRefusal> {
    if new_size == 0 || new_size > MAX_TREE_SIZE {
        return Err(ProofRefusal::TreeSizeOutOfRange);
    }
    if old_size == 0 || old_size > new_size {
        return Err(ProofRefusal::InconsistentSizes);
    }
    if old_size == new_size {
        if !proof.is_empty() {
            return Err(ProofRefusal::WrongProofLength {
                supplied: proof.len(),
                expected: 0,
            });
        }
        return if old_root == new_root {
            Ok(())
        } else {
            Err(ProofRefusal::RootMismatch)
        };
    }

    // RFC 9162 §2.1.4.2: the proof is an inclusion proof for the node that is
    // the root of the old tree's right-most complete sub-tree, decompressed.
    let (mut inner, border) = decompose(old_size - 1, new_size);
    let shift = old_size.trailing_zeros() as usize;
    inner -= shift;

    // When `old_size` is a power of two the old root IS the seed and is not
    // transmitted; otherwise the first proof element is the seed.
    let (seed, start) = if old_size == 1u64 << shift {
        (*old_root, 0usize)
    } else {
        if proof.is_empty() {
            return Err(ProofRefusal::WrongProofLength {
                supplied: 0,
                expected: 1 + inner + border,
            });
        }
        (proof[0], 1usize)
    };
    if proof.len() != start + inner + border {
        return Err(ProofRefusal::WrongProofLength {
            supplied: proof.len(),
            expected: start + inner + border,
        });
    }
    let proof = &proof[start..];
    let node = (old_size - 1) >> shift;

    let recomputed_old = chain_inner_right(seed, &proof[..inner], node);
    let recomputed_old = chain_border_right(recomputed_old, &proof[inner..]);
    if recomputed_old != *old_root {
        return Err(ProofRefusal::RootMismatch);
    }
    let recomputed_new = chain_inner(seed, &proof[..inner], node);
    let recomputed_new = chain_border_right(recomputed_new, &proof[inner..]);
    if recomputed_new != *new_root {
        return Err(ProofRefusal::RootMismatch);
    }
    Ok(())
}

/// An append-only Merkle tree over the log's entries.
///
/// There is deliberately **no** `remove`, `replace` or `truncate`: the type's
/// whole contribution is that a history cannot be edited through it. Rewriting
/// requires building a different tree, which a consistency proof against any
/// previously published root then refuses.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MerkleTree {
    leaves: Vec<NodeHash>,
}

/// The root of the sub-tree over `leaves` (RFC 6962 `MTH`).
fn subtree_root(leaves: &[NodeHash]) -> NodeHash {
    match leaves.len() {
        0 => empty_root(),
        1 => leaves[0],
        n => {
            let k = split_point(n);
            node_hash(&subtree_root(&leaves[..k]), &subtree_root(&leaves[k..]))
        }
    }
}

impl MerkleTree {
    /// An empty log.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of entries.
    pub fn len(&self) -> u64 {
        self.leaves.len() as u64
    }

    /// Whether the log is empty.
    pub fn is_empty(&self) -> bool {
        self.leaves.is_empty()
    }

    /// Append `entry` and return its leaf index.
    pub fn append(&mut self, entry: &[u8]) -> u64 {
        self.leaves.push(leaf_hash(entry));
        self.len() - 1
    }

    /// The current root.
    pub fn root(&self) -> NodeHash {
        subtree_root(&self.leaves)
    }

    /// The root the tree had at `size` leaves, for an auditor replaying history.
    pub fn historical_root(&self, size: u64) -> Option<NodeHash> {
        if size == 0 || size > self.len() {
            return None;
        }
        Some(subtree_root(&self.leaves[..size as usize]))
    }

    /// An inclusion proof for the leaf at `index`, bottom-up.
    pub fn inclusion_proof(&self, index: u64) -> Option<Vec<NodeHash>> {
        if index >= self.len() {
            return None;
        }
        fn path(leaves: &[NodeHash], index: usize, out: &mut Vec<NodeHash>) {
            if leaves.len() <= 1 {
                return;
            }
            let k = split_point(leaves.len());
            if index < k {
                path(&leaves[..k], index, out);
                out.push(subtree_root(&leaves[k..]));
            } else {
                path(&leaves[k..], index - k, out);
                out.push(subtree_root(&leaves[..k]));
            }
        }
        let mut out = Vec::new();
        path(&self.leaves, index as usize, &mut out);
        Some(out)
    }

    /// A consistency proof between the tree of `old_size` leaves and the current
    /// tree, in RFC 6962 `PROOF` order.
    pub fn consistency_proof(&self, old_size: u64) -> Option<Vec<NodeHash>> {
        if old_size == 0 || old_size > self.len() {
            return None;
        }
        // RFC 6962 §2.1.2 `SUBPROOF(m, D[n], b)`, emitted bottom-up.
        fn subproof(leaves: &[NodeHash], m: usize, complete: bool, out: &mut Vec<NodeHash>) {
            if m == leaves.len() {
                if !complete {
                    out.push(subtree_root(leaves));
                }
                return;
            }
            let k = split_point(leaves.len());
            if m <= k {
                subproof(&leaves[..k], m, complete, out);
                out.push(subtree_root(&leaves[k..]));
            } else {
                subproof(&leaves[k..], m - k, false, out);
                out.push(subtree_root(&leaves[..k]));
            }
        }
        let mut out = Vec::new();
        subproof(&self.leaves, old_size as usize, true, &mut out);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(n: u64) -> MerkleTree {
        let mut tree = MerkleTree::new();
        for index in 0..n {
            tree.append(format!("entry-{index}").as_bytes());
        }
        tree
    }

    /// Every leaf in every tree size up to 33 proves inclusion, and a proof for
    /// the wrong leaf does not.
    #[test]
    fn inclusion_proofs_verify_and_a_wrong_leaf_does_not() {
        for size in 1..=33u64 {
            let log = tree(size);
            let root = log.root();
            for index in 0..size {
                let proof = log.inclusion_proof(index).expect("in range");
                assert_eq!(
                    Some(proof.len()),
                    inclusion_proof_len(index, size),
                    "size {size} index {index}: the generator and the length rule disagree"
                );
                let leaf = leaf_hash(format!("entry-{index}").as_bytes());
                assert_eq!(
                    verify_inclusion(&leaf, index, size, &proof, &root),
                    Ok(()),
                    "size {size} index {index}"
                );
                // ONE variable changed: a leaf that is not the one at `index`.
                let impostor = leaf_hash(b"not-in-the-log");
                assert_eq!(
                    verify_inclusion(&impostor, index, size, &proof, &root),
                    Err(ProofRefusal::RootMismatch),
                    "size {size} index {index}"
                );
            }
        }
    }

    /// A proof of any length other than the exact expected one is refused in
    /// `O(1)`, which is what keeps a hostile proof from driving a long walk.
    #[test]
    fn a_wrong_length_proof_is_refused_before_it_is_walked() {
        let log = tree(9);
        let root = log.root();
        let leaf = leaf_hash(b"entry-3");
        let honest = log.inclusion_proof(3).expect("in range");
        assert_eq!(verify_inclusion(&leaf, 3, 9, &honest, &root), Ok(()));

        let mut too_long = honest.clone();
        too_long.push([0u8; 32]);
        assert_eq!(
            verify_inclusion(&leaf, 3, 9, &too_long, &root),
            Err(ProofRefusal::WrongProofLength {
                supplied: honest.len() + 1,
                expected: honest.len(),
            })
        );

        // A million-hash proof is the DoS shape, and costs one comparison.
        let flood = vec![[0u8; 32]; 1_000_000];
        assert!(matches!(
            verify_inclusion(&leaf, 3, 9, &flood, &root),
            Err(ProofRefusal::WrongProofLength { .. })
        ));

        // A declared tree size past the bound is refused without arithmetic on
        // it at all.
        assert_eq!(
            verify_inclusion(&leaf, 3, u64::MAX, &honest, &root),
            Err(ProofRefusal::TreeSizeOutOfRange)
        );
        assert_eq!(
            verify_inclusion(&leaf, 99, 9, &honest, &root),
            Err(ProofRefusal::IndexOutOfRange)
        );
        assert_eq!(inclusion_proof_len(3, u64::MAX), None);
        assert_eq!(inclusion_proof_len(9, 9), None);
    }

    /// **The append-only property.** Every earlier root is consistent with every
    /// later one; a log that dropped or rewrote an entry is not.
    #[test]
    fn consistency_proofs_hold_across_every_append_and_refuse_a_rewrite() {
        for new_size in 1..=17u64 {
            let later = tree(new_size);
            for old_size in 1..=new_size {
                let prefix = tree(old_size);
                let proof = later.consistency_proof(old_size).expect("in range");
                assert_eq!(
                    verify_consistency(old_size, &prefix.root(), new_size, &later.root(), &proof),
                    Ok(()),
                    "{old_size} -> {new_size}"
                );
            }
        }

        // A rewritten history: same length, one entry changed. No consistency
        // proof from the rewritten tree can reconcile it with the root an
        // auditor recorded before the rewrite.
        let mut rewritten = MerkleTree::new();
        for index in 0..17u64 {
            if index == 5 {
                rewritten.append(b"entry-5-but-malicious");
            } else {
                rewritten.append(format!("entry-{index}").as_bytes());
            }
        }
        let honest_prefix = tree(9);
        let proof = rewritten.consistency_proof(9).expect("in range");
        assert_ne!(
            verify_consistency(9, &honest_prefix.root(), 17, &rewritten.root(), &proof),
            Ok(()),
            "a rewritten entry must not be reconcilable with the published root"
        );

        // ...and a history that dropped its tail cannot be passed off as the
        // longer one either: the proof from the 12-leaf tree does not carry the
        // 17-leaf root.
        let truncated = tree(12);
        let proof = truncated.consistency_proof(9).expect("in range");
        assert_ne!(
            verify_consistency(9, &honest_prefix.root(), 17, &tree(17).root(), &proof),
            Ok(()),
            "a proof from a shorter tree must not verify against the longer root"
        );
    }

    /// The consistency verifier refuses unordered sizes, and refuses the
    /// vacuous `old_size == 0` snapshot rather than accepting it.
    #[test]
    fn consistency_refuses_unordered_sizes() {
        let log = tree(4);
        let root = log.root();
        assert_eq!(
            verify_consistency(5, &root, 4, &root, &[]),
            Err(ProofRefusal::InconsistentSizes)
        );
        assert_eq!(
            verify_consistency(0, &root, 4, &root, &[]),
            Err(ProofRefusal::InconsistentSizes)
        );
        assert_eq!(
            verify_consistency(1, &root, 0, &root, &[]),
            Err(ProofRefusal::TreeSizeOutOfRange)
        );
        // Equal sizes: the roots must match and no proof is permitted.
        assert_eq!(verify_consistency(4, &root, 4, &root, &[]), Ok(()));
        assert_eq!(
            verify_consistency(4, &root, 4, &root, &[[0u8; 32]]),
            Err(ProofRefusal::WrongProofLength {
                supplied: 1,
                expected: 0
            })
        );
        assert_eq!(
            verify_consistency(4, &tree(3).root(), 4, &root, &[]),
            Err(ProofRefusal::RootMismatch)
        );
    }

    /// A historical root is the root the log actually had at that size, which is
    /// what an auditor's earlier snapshot is.
    #[test]
    fn historical_roots_replay_the_log() {
        let log = tree(11);
        for size in 1..=11u64 {
            assert_eq!(log.historical_root(size), Some(tree(size).root()));
        }
        assert_eq!(log.historical_root(0), None);
        assert_eq!(log.historical_root(12), None);
    }

    /// RFC 6962's domain separation: a leaf hash and an interior hash over the
    /// same bytes must differ, or an interior node could be presented as a leaf.
    #[test]
    fn leaf_and_interior_hashes_are_domain_separated() {
        let leaf = leaf_hash(b"x");
        let plain: NodeHash = Sha256::digest(b"x").into();
        assert_ne!(leaf, plain);
        let interior = node_hash(&leaf, &leaf);
        let mut concat = Vec::new();
        concat.extend_from_slice(&leaf);
        concat.extend_from_slice(&leaf);
        assert_ne!(interior, leaf_hash(&concat));
    }

    /// RFC 6962 §2.1's hashing, pinned against **independently computed**
    /// known-answer vectors rather than against this module's own output.
    ///
    /// Every other test in this file checks the tree against itself: the roots
    /// and both proof families are built from `leaf_hash`/`node_hash`, so
    /// changing a domain separator moves every value consistently and nothing
    /// fails. `leaf_and_interior_hashes_are_domain_separated` does not close
    /// this either — it is satisfied by the *leaf* tag alone, so the interior
    /// `0x01` can be dropped with that test still green.
    ///
    /// These vectors are transcribed from the RFC's own definitions and
    /// computed with a bare `Sha256`, which is what makes them an external
    /// check: they pin the byte layout, so dropping either tag or swapping the
    /// operand order breaks them. A log whose hashing does not match the RFC
    /// is not interoperable with any auditor, which is the entire point of
    /// publishing to one.
    /// <https://www.rfc-editor.org/rfc/rfc6962#section-2.1>
    #[test]
    fn the_hashing_matches_rfc6962_known_answer_vectors() {
        // MTH({}) = SHA-256()
        let empty: NodeHash = Sha256::digest(b"").into();
        assert_eq!(MerkleTree::new().root(), empty);

        // MTH({d0}) = SHA-256(0x00 || d0)
        let d0 = b"entry-0";
        let mut hasher = Sha256::new();
        hasher.update([0x00u8]);
        hasher.update(d0);
        let mth1: NodeHash = hasher.finalize().into();
        assert_eq!(leaf_hash(d0), mth1, "the leaf tag 0x00 is not applied");
        assert_eq!(tree(1).root(), mth1);

        // MTH({d0, d1}) = SHA-256(0x01 || MTH({d0}) || MTH({d1}))
        let d1 = b"entry-1";
        let mut hasher = Sha256::new();
        hasher.update([0x00u8]);
        hasher.update(d1);
        let leaf1: NodeHash = hasher.finalize().into();
        let mut hasher = Sha256::new();
        hasher.update([0x01u8]);
        hasher.update(mth1);
        hasher.update(leaf1);
        let mth2: NodeHash = hasher.finalize().into();
        assert_eq!(
            node_hash(&mth1, &leaf1),
            mth2,
            "the interior tag 0x01 is not applied"
        );
        assert_eq!(tree(2).root(), mth2);

        // The operand order is load-bearing: a verifier that combined the
        // siblings the other way round would agree with every self-consistent
        // test above and disagree with every other RFC 6962 implementation.
        assert_ne!(node_hash(&leaf1, &mth1), mth2);
    }

    /// The consistency verifier's **new-root** comparison, which no other
    /// fixture reaches.
    ///
    /// `consistency_proofs_hold_across_every_append_and_refuse_a_rewrite`
    /// rewrites entry 5 — *inside* the 9-leaf prefix — so the **old**-root
    /// comparison refuses it first, and its truncated case trips
    /// `WrongProofLength` first. Neither reaches the new-root comparison, so it
    /// could be deleted outright with the suite green.
    ///
    /// The case that reaches it is also the one that matters operationally: a
    /// proof well-formed for the declared sizes, carrying the **correct** old
    /// root, presented to an auditor against a tree head it was never computed
    /// against.
    #[test]
    fn a_proof_is_refused_against_a_tree_head_it_was_not_computed_against() {
        let honest = tree(17);
        let prefix = tree(9);
        let proof = honest.consistency_proof(9).expect("in range");

        // Positive control on the same axis: this exact proof verifies against
        // the root it *was* computed against, so the refusal below is about the
        // presented root and not about a malformed or ill-sized proof.
        assert_eq!(
            verify_consistency(9, &prefix.root(), 17, &honest.root(), &proof),
            Ok(()),
            "the honest proof must verify against its own tree head"
        );

        // Exactly one variable changes: an entry **outside** the 9-leaf prefix,
        // so the old-root comparison still passes and only the new root moves.
        let mut rewritten = MerkleTree::new();
        for index in 0..17u64 {
            if index == 12 {
                rewritten.append(b"entry-12-but-malicious");
            } else {
                rewritten.append(format!("entry-{index}").as_bytes());
            }
        }
        assert_ne!(rewritten.root(), honest.root());
        assert_eq!(
            rewritten.historical_root(9),
            Some(prefix.root()),
            "the rewrite must leave the old prefix intact, or this would be \
             the old-root case the sibling test already covers"
        );

        assert_eq!(
            verify_consistency(9, &prefix.root(), 17, &rewritten.root(), &proof),
            Err(ProofRefusal::RootMismatch),
            "a proof not computed against the presented tree head must be refused"
        );
    }
}
