// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The election that keeps one copy of a stackable-hooks library active when
//! several are loaded into one process on macOS (DESIGN.md, macOS, "Several
//! copies").
//!
//! This module is the protocol alone, over role cells and a view of the
//! copies; `dyld_insert_libraries` supplies both from dyld's image list and
//! each copy's `__DATA,__stk_copy_role` section. Kept apart so that its unit
//! tests can play the orderings of deciding copies that matter, with cells
//! of their own, which a process with real copies cannot be made to do on
//! demand.
//!
//! Each copy owns one [`AtomicU8`] cell, [`ROLE_UNDECIDED`] until set, and
//! set exactly once, by a compare-and-swap from [`ROLE_UNDECIDED`]: either by
//! the copy itself when it decides, or by a later copy that claims it
//! inactive. A decided cell never changes again, so every reader of one cell
//! agrees on the order in which the claim and the copy's own decision
//! happened, and that single order is what makes the outcome deterministic
//! without anyone waiting (see [`elect`]).

use core::sync::atomic::{AtomicU8, Ordering};

/// Not decided yet: the copy has not run its election, and no later copy has
/// claimed it.
pub(crate) const ROLE_UNDECIDED: u8 = 0;
/// The only copy of the library in the process; its hooks run.
pub(crate) const ROLE_ALONE: u8 = 1;
/// One of several, and the one whose hooks run.
pub(crate) const ROLE_ACTIVE: u8 = 2;
/// One of several, passing every call to the real function.
pub(crate) const ROLE_INACTIVE: u8 = 3;

/// Whether a cell holding `role` runs its copy's hooks.
pub(crate) fn runs_hooks(role: u8) -> bool {
    matches!(role, ROLE_ALONE | ROLE_ACTIVE)
}

/// One copy of the library in the deciding copy's view, in load order.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Seen<'a> {
    /// The deciding copy itself.
    This,
    /// Another copy, with its role cell; `None` for a copy built before the
    /// cell existed, whose role cannot be read or claimed.
    Other(Option<&'a AtomicU8>),
}

/// Decide the role of the copy that owns `own`, and return it (one of the
/// decided `ROLE_*` values).
///
/// `view` lists the copies of the library loaded at the moment it is called
/// (the deciding copy among them, as [`Seen::This`]) in load order. It is
/// called twice, and a copy loaded in between appears only after
/// [`Seen::This`], which is all the second call reads.
///
/// 1. A decided cell is final: if `own` is decided, that is the role.
/// 2. Another copy already running its hooks keeps them, and this copy is
///    inactive: that happens to a copy loaded with `dlopen` after the others
///    decided.
/// 3. Otherwise the copy loaded last is the active one (dyld makes every
///    other image's calls reach it first), a copy alone in the view is alone,
///    and the others are inactive.
/// 4. A copy that would run its hooks beside others first **claims** every
///    copy loaded before it that is still undecided, setting that copy's cell
///    from undecided to inactive. A claim that finds the cell already decided
///    to run hooks means that copy decided first, and this one is inactive.
/// 5. The copy then sets its own cell from undecided to its decision. If that
///    fails, a later copy claimed it first (or another thread of this copy
///    decided first), and the cell's value is the role.
///
/// No step waits for another copy. A copy's decision is a CAS on its own
/// cell and a claim is a CAS on the same cell, so of two copies that would
/// both run hooks the later-loaded one always sees the earlier one (it was
/// listed before the later one's code could run) and claims it, and exactly
/// one of the two CASes on the earlier copy's cell wins. Whichever wins,
/// one of the two copies runs hooks and the other does not.
pub(crate) fn elect<'a, I>(own: &AtomicU8, view: impl Fn() -> I) -> u8
where
    I: Iterator<Item = Seen<'a>>,
{
    let current = own.load(Ordering::Acquire);
    if current != ROLE_UNDECIDED {
        return current;
    }

    let mut copies = 0usize;
    let mut this_is_last = false;
    let mut another_runs_hooks = false;
    for seen in view() {
        copies += 1;
        match seen {
            Seen::This => this_is_last = true,
            Seen::Other(cell) => {
                this_is_last = false;
                if cell.is_some_and(|cell| runs_hooks(cell.load(Ordering::Acquire))) {
                    another_runs_hooks = true;
                }
            }
        }
    }
    let mut decision = if another_runs_hooks {
        ROLE_INACTIVE
    } else if copies <= 1 {
        ROLE_ALONE
    } else if this_is_last {
        ROLE_ACTIVE
    } else {
        ROLE_INACTIVE
    };

    if decision == ROLE_ACTIVE {
        // Every other copy in the view was loaded before this one. A copy
        // without a cell is an older build: it elects by load order alone,
        // which makes it inactive beside this later copy, as before.
        for seen in view().take_while(|seen| !matches!(seen, Seen::This)) {
            let Seen::Other(Some(cell)) = seen else {
                continue;
            };
            let claim = cell.compare_exchange(
                ROLE_UNDECIDED,
                ROLE_INACTIVE,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            if claim.is_err_and(runs_hooks) {
                decision = ROLE_INACTIVE;
                break;
            }
        }
    }

    match own.compare_exchange(
        ROLE_UNDECIDED,
        decision,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => decision,
        Err(role) => role,
    }
}

#[cfg(test)]
mod tests {
    //! The election over cells of the test's own: no dyld, no images. Each
    //! case is one interleaving of deciding copies; the cells stand for the
    //! copies' `__stk_copy_role` sections, and the views for what dyld's
    //! image list held when each copy looked.

    use super::*;
    use core::cell::Cell;

    /// The view of a copy whose cell is `cells[this]`, among the first `len`
    /// cells (the copies loaded so far), with `older` marking copies built
    /// before the cell existed.
    fn view<'a>(
        cells: &'a [AtomicU8],
        older: &'a [bool],
        this: usize,
        len: usize,
    ) -> impl Iterator<Item = Seen<'a>> + 'a {
        cells[..len].iter().enumerate().map(move |(index, cell)| {
            if index == this {
                Seen::This
            } else if older[index] {
                Seen::Other(None)
            } else {
                Seen::Other(Some(cell))
            }
        })
    }

    fn new_cells<const N: usize>() -> [AtomicU8; N] {
        core::array::from_fn(|_| AtomicU8::new(ROLE_UNDECIDED))
    }

    fn running(cells: &[AtomicU8]) -> usize {
        cells.iter().filter(|cell| runs_hooks(cell.load(Ordering::Acquire))).count()
    }

    #[test]
    fn a_copy_alone_is_alone() {
        let cells = new_cells::<1>();
        assert_eq!(
            elect(&cells[0], || view(&cells, &[false], 0, 1)),
            ROLE_ALONE
        );
    }

    #[test]
    fn copies_loaded_together_elect_the_last_in_either_decision_order() {
        for first in [0, 1] {
            let cells = new_cells::<2>();
            let older = [false, false];
            for this in [first, 1 - first] {
                elect(&cells[this], || view(&cells, &older, this, 2));
            }
            assert_eq!(
                cells[0].load(Ordering::Acquire),
                ROLE_INACTIVE,
                "first to decide: {first}"
            );
            assert_eq!(
                cells[1].load(Ordering::Acquire),
                ROLE_ACTIVE,
                "first to decide: {first}"
            );
        }
    }

    #[test]
    fn a_copy_loaded_after_the_others_decided_is_inactive() {
        let cells = new_cells::<2>();
        let older = [false, false];
        assert_eq!(elect(&cells[0], || view(&cells, &older, 0, 1)), ROLE_ALONE);
        assert_eq!(
            elect(&cells[1], || view(&cells, &older, 1, 2)),
            ROLE_INACTIVE
        );
        assert_eq!(cells[0].load(Ordering::Acquire), ROLE_ALONE);
    }

    /// The race this protocol closes: the first copy looks before the second
    /// is listed (so it would be alone), and the second decides before the
    /// first has set its cell. Before claims, both ran hooks.
    #[test]
    fn a_late_copy_deciding_before_the_first_sets_its_cell_claims_it() {
        let cells = new_cells::<2>();
        let older = [false, false];
        let looks = Cell::new(0);
        // The first copy's first look sees itself alone; in between its two
        // looks the second copy is loaded and decides.
        let first = elect(&cells[0], || {
            let len = if looks.get() == 0 { 1 } else { 2 };
            if looks.replace(looks.get() + 1) == 0 {
                assert_eq!(elect(&cells[1], || view(&cells, &older, 1, 2)), ROLE_ACTIVE);
            }
            view(&cells, &older, 0, len)
        });
        assert_eq!(first, ROLE_INACTIVE, "claimed by the later copy");
        assert_eq!(cells[1].load(Ordering::Acquire), ROLE_ACTIVE);
        assert_eq!(running(&cells), 1);
    }

    /// The same race, with the first copy setting its cell between the second
    /// copy's look and its claim: the claim finds it decided and yields.
    #[test]
    fn a_late_copy_whose_claim_finds_the_first_decided_yields() {
        let cells = new_cells::<2>();
        let older = [false, false];
        let looks = Cell::new(0);
        let second = elect(&cells[1], || {
            if looks.replace(looks.get() + 1) == 1 {
                // Between the second copy's look and its claim.
                assert_eq!(elect(&cells[0], || view(&cells, &older, 0, 1)), ROLE_ALONE);
            }
            view(&cells, &older, 1, 2)
        });
        assert_eq!(second, ROLE_INACTIVE);
        assert_eq!(cells[0].load(Ordering::Acquire), ROLE_ALONE);
        assert_eq!(running(&cells), 1);
    }

    /// An older copy has no cell: it is counted by load order and never read
    /// as running hooks, and it cannot be claimed.
    #[test]
    fn an_older_copy_without_a_cell_is_elected_by_load_order() {
        // Older copy first: this one, loaded last, is active.
        let cells = new_cells::<2>();
        let older = [true, false];
        assert_eq!(elect(&cells[1], || view(&cells, &older, 1, 2)), ROLE_ACTIVE);
        assert_eq!(
            cells[0].load(Ordering::Acquire),
            ROLE_UNDECIDED,
            "not claimed"
        );
        // Older copy last: this one is inactive.
        let cells = new_cells::<2>();
        let older = [false, true];
        assert_eq!(
            elect(&cells[0], || view(&cells, &older, 0, 2)),
            ROLE_INACTIVE
        );
    }

    #[test]
    fn a_decided_cell_is_final() {
        let cells = new_cells::<2>();
        cells[0].store(ROLE_INACTIVE, Ordering::Release);
        // Alone in its view, but already claimed.
        assert_eq!(
            elect(&cells[0], || view(&cells, &[false, false], 0, 1)),
            ROLE_INACTIVE
        );
    }

    /// Copies deciding on threads of their own, each seeing the copies loaded
    /// up to itself (as a copy loaded with `dlopen` meanwhile would), end
    /// with exactly one running hooks: the claims and decisions meet on the
    /// cells, never on a wait.
    #[test]
    fn concurrent_copies_end_with_exactly_one_running_hooks() {
        const COPIES: usize = 4;
        for _ in 0..2000 {
            let cells = new_cells::<COPIES>();
            let older = [false; COPIES];
            let start = std::sync::Barrier::new(COPIES);
            std::thread::scope(|scope| {
                for this in 0..COPIES {
                    let (cells, older, start) = (&cells, &older, &start);
                    scope.spawn(move || {
                        start.wait();
                        elect(&cells[this], || view(cells, older, this, this + 1));
                    });
                }
            });
            assert_eq!(running(&cells), 1, "{cells:?}");
            assert!(cells.iter().all(|cell| cell.load(Ordering::Acquire) != ROLE_UNDECIDED));
        }
    }
}
