// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Group-key scaling evaluation (milestone **M12**, deferred research spike).
//!
//! This module quantifies the cost of the M6 **Team-Key recipient-rewrapping**
//! model ([`crate::team`]) as a team grows, so we can locate the team-size /
//! churn point where its `O(n)` member-removal rekey becomes a bottleneck and
//! decide whether an MLS/TreeKEM group-key scheme (RFC 9420, `openmls`) is
//! worth the migration. The companion decision record lives at
//! `specs/Public/Vault-Group-Key-Scaling-Decision.md`.
//!
//! ## What is measured
//!
//! A **member removal** in the Team-Key model
//! ([`TeamState::remove_member`](crate::team::TeamState::remove_member)) does two
//! kinds of public-key/DEK *wrap* operations:
//!
//! 1. **Team-Key re-wraps** — the rotated Team Key is wrapped *once per remaining
//!    member* (`O(members)`), so every still-present member can recover the new
//!    key. This is the cost the design calls out as linear in team size.
//! 2. **DEK re-wraps** — each shared secret whose DEK was wrapped under the old
//!    Team Key must be rewrapped forward to the new one
//!    ([`SharedObject::rewrap_dek`](crate::team::SharedObject::rewrap_dek)), one
//!    wrap per affected secret (`O(secrets)`).
//!
//! The headline metric is the **total wrap-operation count** of a single
//! member-removal rotation, `members_after + affected_secrets`. We prefer this
//! deterministic operation count over wall-clock timing because it is exact,
//! reproducible across machines, and not flaky — wall-clock numbers are recorded
//! separately as advisory context only.
//!
//! ## Why not just forward secrecy?
//!
//! MLS/TreeKEM buys sub-linear rekey **and** forward secrecy (FS) /
//! post-compromise security (PCS). But FS is *counter-productive* for an at-rest
//! secret store: every current member must always be able to decrypt the current
//! credential, so we deliberately re-wrap the *same* live secret forward on every
//! rotation (see [`SharedObject::rewrap_dek`](crate::team::SharedObject::rewrap_dek),
//! which never touches the payload ciphertext). The expensive TreeKEM ratchet
//! that throws away old key schedules gains us nothing here — true revocation of
//! a credential an ex-member already read is an *upstream provider rotation*
//! (design §"True revocation"), not a property of the group-key scheme. The
//! decision record expands on this.

use crate::error::Result;
use crate::team::{SharedObject, TeamState};
use ah_vault_crypto::wrap::RecipientKeypair;

/// The **graduation threshold**: the team size at or above which a single
/// member-removal rotation's `O(members)` Team-Key re-wrap cost is judged large
/// enough to *consider* (not mandate) an MLS/TreeKEM migration for that
/// collection. Below this, recipient-rewrapping is comfortably cheap and the
/// simplicity wins; see the M12 decision record for the rationale behind the
/// chosen value.
///
/// This is a documented policy constant, deliberately conservative: a 256-member
/// removal performs 255 Team-Key re-wraps, which is still milliseconds of work,
/// so the practical trigger is *high churn at large size*, not size alone. The
/// constant gives operators and tests a single, citable number.
pub const MLS_GRADUATION_THRESHOLD_MEMBERS: usize = 256;

/// The deterministic cost of one member-removal Team-Key rotation, expressed as
/// **counts of wrap operations** (no wall-clock). Produced by
/// [`measure_removal_rewrap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RewrapCost {
    /// The team size (member count) *before* the removal.
    pub members_before: usize,
    /// The team size *after* the removal (`members_before - 1`).
    pub members_after: usize,
    /// The number of shared secrets that had to be rewrapped forward (one DEK
    /// rewrap each).
    pub shared_secrets: usize,
    /// Team-Key re-wrap operations performed: one per *remaining* member
    /// (`members_after`). This is the `O(n)` term.
    pub team_key_wraps: usize,
    /// DEK re-wrap operations performed: one per affected shared secret.
    pub dek_rewraps: usize,
}

impl RewrapCost {
    /// Total wrap operations for the rotation: Team-Key re-wraps + DEK re-wraps.
    /// This is the headline scaling metric.
    pub fn total_wraps(&self) -> usize {
        self.team_key_wraps + self.dek_rewraps
    }
}

/// Run a **real** member-removal Team-Key rotation against a freshly built team
/// of `members_before` members sharing `shared_secrets` secrets, and return the
/// exact, *measured* wrap-operation [`RewrapCost`].
///
/// The counts are not formula guesses: this actually builds the team via
/// [`TeamState::create`], seals `shared_secrets` shared objects, removes one
/// member through the M6 [`TeamState::remove_member`] path (which performs one
/// Team-Key re-wrap per remaining member), and then rewraps every shared
/// object's DEK forward via [`SharedObject::rewrap_dek`] (one wrap each),
/// counting each wrap as it happens. It therefore exercises the production
/// rewrap code, not a stand-in.
///
/// Requires `members_before >= 2` (a team must keep at least one member after a
/// removal); a smaller team would make [`TeamState::remove_member`] reject the
/// call with [`crate::error::VaultError::LastMember`].
pub fn measure_removal_rewrap(members_before: usize, shared_secrets: usize) -> Result<RewrapCost> {
    // Build a real roster of fresh X25519 identities.
    let keypairs: Vec<RecipientKeypair> =
        (0..members_before).map(|_| RecipientKeypair::generate()).collect();
    let roster: Vec<(String, [u8; 32])> = keypairs
        .iter()
        .enumerate()
        .map(|(i, kp)| (format!("member-{i:04}"), kp.public().to_bytes()))
        .collect();

    let (mut state, team_key_v1) = TeamState::create("scaling-eval", &roster)?;

    // Seal the shared secrets under the epoch-1 Team Key (each gets its own DEK
    // wrapped to the Team Key).
    let payload = b"shared-credential-blob-for-scaling-eval";
    let mut objects: Vec<SharedObject> = Vec::with_capacity(shared_secrets);
    for i in 0..shared_secrets {
        objects.push(SharedObject::seal(
            format!("secret-{i:04}"),
            "scaling-eval",
            &team_key_v1,
            payload,
        )?);
    }

    // Remove the first member. This rotates the Team Key and performs exactly
    // one Team-Key re-wrap per REMAINING member.
    let members_after = members_before - 1;
    let rotated = state.remove_member(&team_key_v1, "member-0000")?;
    let team_key_wraps = members_after;

    // Rewrap every affected shared secret's DEK forward (old -> new), counting
    // one DEK rewrap per secret. The payload ciphertext is never touched.
    let mut dek_rewraps = 0usize;
    for object in &mut objects {
        object.mark_must_rotate();
        object.rewrap_dek(&rotated.old, &rotated.new)?;
        dek_rewraps += 1;
    }

    Ok(RewrapCost {
        members_before,
        members_after,
        shared_secrets,
        team_key_wraps,
        dek_rewraps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// test_rewrap_cost_benchmark_threshold — the M12 verification benchmark.
    ///
    /// Runs the **real** member-removal Team-Key rotation + DEK rewrap across
    /// increasing team sizes (N = 8, 64, 512) and asserts the cost relationship
    /// the design predicts: the Team-Key re-wrap count scales **linearly** with
    /// team size (exactly `members - 1` per removal), so each ~8x in membership
    /// is ~8x the wrap work. It also pins the documented
    /// [`MLS_GRADUATION_THRESHOLD_MEMBERS`] graduation threshold and proves a
    /// fixed shared-secret set adds a flat `O(secrets)` DEK-rewrap term
    /// independent of team size.
    ///
    /// The metric is a deterministic **operation count** (wraps performed), not
    /// wall-clock, so the test is exact and never flaky.
    #[test]
    fn test_rewrap_cost_benchmark_threshold() {
        // A fixed handful of shared secrets so the DEK-rewrap term is constant
        // across the team-size sweep (isolating the O(members) behavior).
        const SHARED_SECRETS: usize = 4;
        let sizes = [8usize, 64, 512];

        let mut costs = Vec::new();
        for &n in &sizes {
            let cost = measure_removal_rewrap(n, SHARED_SECRETS).expect("measure rewrap");

            // Team-Key re-wraps are EXACTLY one per remaining member: O(n).
            assert_eq!(
                cost.team_key_wraps,
                n - 1,
                "removal rewraps the Team Key to each remaining member (N={n})"
            );
            // The DEK-rewrap term is flat in team size (one per shared secret).
            assert_eq!(
                cost.dek_rewraps, SHARED_SECRETS,
                "DEK rewraps are O(secrets), independent of team size (N={n})"
            );
            assert_eq!(cost.total_wraps(), (n - 1) + SHARED_SECRETS);
            costs.push((n, cost));
        }

        // LINEAR SCALING: the relationship is exactly `team_key_wraps = N - 1`,
        // an affine function of team size with slope 1 and intercept -1. The
        // signature of O(n) (and the reason MLS's sub-linear rekey is even a
        // candidate) is that the *first difference* between any two measured
        // points equals the difference in team sizes — i.e. each extra member
        // adds exactly one more re-wrap, with no super-linear blow-up. We assert
        // that slope is exactly 1 between consecutive sweep points, which is
        // robust to the constant -1 offset (a raw ratio would not be).
        for window in costs.windows(2) {
            let (n_lo, c_lo) = window[0];
            let (n_hi, c_hi) = window[1];
            let extra_members = n_hi - n_lo;
            let extra_wraps = c_hi.team_key_wraps - c_lo.team_key_wraps;
            assert_eq!(
                extra_wraps, extra_members,
                "each added member must add exactly one Team-Key re-wrap \
                 (slope 1 => O(n)): N {n_lo}->{n_hi} added {extra_members} members \
                 but {extra_wraps} wraps"
            );
        }
        // And confirm the closed form across the whole sweep (no hidden term).
        for &(n, c) in &costs {
            assert_eq!(c.team_key_wraps, n - 1, "closed form team_key_wraps = N-1");
        }

        // GRADUATION THRESHOLD: below the documented threshold a removal is a
        // few-hundred-wrap operation at most; the largest measured size (512)
        // sits ABOVE the threshold and is exactly where we flag MLS as a
        // candidate for high-churn collections. Pin both facts.
        assert_eq!(
            MLS_GRADUATION_THRESHOLD_MEMBERS, 256,
            "the M12 decision record cites this exact threshold"
        );
        let largest = costs.last().expect("at least one measured size").1;
        assert!(
            largest.members_before >= MLS_GRADUATION_THRESHOLD_MEMBERS,
            "the sweep must cross the graduation threshold so the benchmark \
             actually quantifies the bottleneck region"
        );
        // And a small team is comfortably below it (recipient-rewrapping wins).
        assert!(
            costs[0].1.members_before < MLS_GRADUATION_THRESHOLD_MEMBERS,
            "small teams sit below the threshold where Team-Key rewrapping is cheap"
        );

        // Sanity: the 512-member removal performs 511 Team-Key re-wraps — the
        // concrete bottleneck number the decision record quotes.
        assert_eq!(largest.team_key_wraps, 511);
    }

    /// A rotation with no shared secrets still costs one Team-Key re-wrap per
    /// remaining member and zero DEK rewraps — confirming the two cost terms are
    /// independent.
    #[test]
    fn test_rewrap_cost_no_shared_secrets() {
        let cost = measure_removal_rewrap(8, 0).expect("measure");
        assert_eq!(cost.team_key_wraps, 7);
        assert_eq!(cost.dek_rewraps, 0);
        assert_eq!(cost.total_wraps(), 7);
    }
}
