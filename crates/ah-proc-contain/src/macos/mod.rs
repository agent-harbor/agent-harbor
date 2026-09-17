// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS process containment.
//!
//! # Why this is a tree container and not a group container
//!
//! macOS has no cgroup equivalent, no `pidfd`, and no Job Object. The only
//! containment primitive it offers is the process group, and a process group is
//! escaped by a single `setsid(2)` call. That escape is not adversarial: a
//! language server daemonizing out of an editor's session does it as a matter
//! of course.
//!
//! So the group is used for the one thing it is good for — children are spawned
//! into their own group via a pre-`exec` `setpgid(0, 0)`, which keeps a stray
//! `kill(-pgid, …)` from reaching the invoking shell — and it is **not** used
//! for termination. Termination walks PPID links instead, because `setsid()`
//! does not break a PPID link. See [`tree`] for the mechanics and
//! [`container`] for the trait implementation.
//!
//! This mirrors the algorithm `ah_mux_ah::AhPane::kill` already ships, and the
//! spec section `specs/Public/Agent-Anti-Halting.md`, "macOS: Process-Tree
//! Snapshot Termination", is normative for both.
//!
//! # The reported tier, and why it is still `ProcessGroupOnly`
//!
//! [`ProcessTreeContainer::tier`](crate::ProcessContainer::tier) reports
//! [`ContainmentTier::ProcessGroupOnly`](crate::ContainmentTier::ProcessGroupOnly).
//! That deserves an argument, because the name describes a mechanism this
//! container does not use.
//!
//! [`ContainmentTier`](crate::ContainmentTier) is consumed through three
//! predicates, and all three are exactly right for this container:
//!
//! | Predicate | This container | Why |
//! | --- | --- | --- |
//! | `supports_atomic_freeze()` | `false` | No freezer of any kind; `freeze` refuses. |
//! | `is_escape_proof()` | `false` | A descendant that double-forks between two observations is unreachable. |
//! | `requires_pid_enumeration()` | `true` | Every operation walks and enumerates the tree. |
//!
//! `PartialContainment` is not available as an alternative: its contract
//! includes "processes cannot escape containment", which is precisely the
//! guarantee macOS cannot make. `FullContainment` is further away still.
//!
//! **A fourth variant was considered and rejected.** A hypothetical
//! `ProcessTreeSnapshot` tier would answer all three predicates identically to
//! `ProcessGroupOnly`, so it would give no consumer any new ability to
//! discriminate, while forcing a serde wire-format addition, a new arm in every
//! `match` over the enum, and a divergence from the spec's tier table and
//! `detect_containment_tier()`, both of which enumerate exactly three. That is
//! a spec/code split bought for nothing.
//!
//! **The vocabulary defect is real, and it is in the naming, not the arity.**
//! `FullContainment` and `PartialContainment` are named for *capability*;
//! `ProcessGroupOnly` is named for a *mechanism*. That is why it reads as a
//! claim about how termination works, which for macOS it is not. The fix that
//! costs nothing and mislabels nothing is to say so in the variant's own
//! documentation — see [`ContainmentTier::ProcessGroupOnly`](crate::ContainmentTier::ProcessGroupOnly),
//! which now states that the tier bounds the *containment boundary* and that
//! the strength of the termination built on top of it is separable and
//! platform-specific. If the enum is ever renamed, `NoContainmentBoundary` is
//! the name that would match its two siblings.
//!
//! What must not happen — and the reason this module exists in the shape it
//! does — is the converse: weakening termination to `killpg` so that the code
//! matches the tier's name. That would trade a guarantee the platform can
//! actually provide for a label.

pub mod container;
pub mod tree;

pub use container::{
    DEFAULT_FORCE_TIMEOUT, DEFAULT_GRACEFUL_TIMEOUT, ProcessTreeContainedProcess,
    ProcessTreeContainer,
};
pub use tree::{ProcessIdentity, ProcessTable, SignalOutcome};

#[cfg(test)]
mod tests;
