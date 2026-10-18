// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pointer-authentication observations shared with forked children.
//!
//! A shell runs a program by forking and executing it in the child, so the
//! propagation hooks judge the program **in the forked child** — whose memory
//! dies with its `exec`. A cache kept in ordinary memory would never reach the
//! shell, and the shell would observe `/bin/date` again in every child it
//! forks for it. The table is therefore kept in an anonymous `MAP_SHARED`
//! mapping: `fork` shares such a mapping (it is not copied), so what one
//! forked child observes is found by the process that created the mapping and
//! by every other child it forks, before and after. `exec` drops the mapping,
//! so each image starts its own table (created at library load by the
//! `stackable-hooks` propagation hooks, before any fork:
//! [`crate::share_observations_with_forked_children`]).
//!
//! Every access is lock-free (atomics only): this runs in children forked
//! from multithreaded processes, where a lock held by another thread at the
//! fork would never be released. A slot is written once — claimed
//! (`EMPTY` → `WRITING`), its key stored, then published with its outcome —
//! and never changes again, so a reader that sees a published state reads a
//! complete key. A writer killed between claiming and publishing leaves a
//! slot no reader matches. Only processes descending from the mapping's
//! creator by `fork` can reach it: nothing outside the process tree can read
//! or alter it.

use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

/// The identity of an executable file as it is now. A file replaced, or
/// modified in place even with its old modification time restored, has a
/// new status-change time, which no unprivileged caller can set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileKey([u64; 7]);

impl FileKey {
    /// The key of the file `stat` describes.
    pub(crate) fn of(stat: &libc::stat) -> Self {
        Self([
            stat.st_dev as u64,
            stat.st_ino,
            stat.st_size as u64,
            stat.st_mtime as u64,
            stat.st_mtime_nsec as u64,
            stat.st_ctime as u64,
            stat.st_ctime_nsec as u64,
        ])
    }

    fn slot_hint(&self) -> usize {
        // FNV-1a over the words: spreads inodes of one directory apart.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for word in self.0 {
            hash ^= word;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        (hash ^ (hash >> 29)) as usize
    }
}

/// What was observed for an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The kernel runs it with pointer authentication disabled.
    PointerAuthenticationDisabled,
    /// It runs with pointer authentication enabled.
    PointerAuthenticationEnabled,
}

impl Outcome {
    fn state(self) -> u64 {
        match self {
            Self::PointerAuthenticationDisabled => DISABLED,
            Self::PointerAuthenticationEnabled => ENABLED,
        }
    }

    fn from_state(state: u64) -> Option<Self> {
        match state {
            DISABLED => Some(Self::PointerAuthenticationDisabled),
            ENABLED => Some(Self::PointerAuthenticationEnabled),
            _ => None,
        }
    }
}

const EMPTY: u64 = 0;
const WRITING: u64 = 1;
const DISABLED: u64 = 2;
const ENABLED: u64 = 3;

/// Slots in a table (64 bytes each: 32 KiB, backed only where touched).
const SLOTS: usize = 512;
/// Slots tried for one key before giving up (the table is then full there:
/// the image is observed again, never misjudged).
const MAX_PROBES: usize = 16;

#[repr(C)]
struct Slot {
    state: AtomicU64,
    key: [AtomicU64; 7],
}

impl Slot {
    fn holds(&self, key: &FileKey) -> bool {
        self.key
            .iter()
            .zip(key.0)
            .all(|(field, word)| field.load(Ordering::Relaxed) == word)
    }
}

/// The shared table. All-zero bytes (a fresh anonymous mapping) are an
/// empty table.
#[repr(C)]
pub(crate) struct Table {
    slots: [Slot; SLOTS],
}

impl Table {
    /// The outcome recorded for `key`, if any.
    pub(crate) fn lookup(&self, key: &FileKey) -> Option<Outcome> {
        let start = key.slot_hint();
        for probe in 0..MAX_PROBES {
            let slot = &self.slots[(start + probe) % SLOTS];
            match slot.state.load(Ordering::Acquire) {
                // Slots are filled in probe order and never emptied: the key
                // is not further along.
                EMPTY => return None,
                WRITING => {}
                state => {
                    if slot.holds(key) {
                        if let Some(outcome) = Outcome::from_state(state) {
                            return Some(outcome);
                        }
                    }
                }
            }
        }
        None
    }

    /// Record `outcome` for `key` (once; a full neighbourhood records
    /// nothing).
    pub(crate) fn insert(&self, key: &FileKey, outcome: Outcome) {
        let start = key.slot_hint();
        for probe in 0..MAX_PROBES {
            let slot = &self.slots[(start + probe) % SLOTS];
            match slot.state.load(Ordering::Acquire) {
                EMPTY => {
                    if slot
                        .state
                        .compare_exchange(EMPTY, WRITING, Ordering::Acquire, Ordering::Relaxed)
                        .is_ok()
                    {
                        for (field, word) in slot.key.iter().zip(key.0) {
                            field.store(word, Ordering::Relaxed);
                        }
                        slot.state.store(outcome.state(), Ordering::Release);
                        return;
                    }
                    // Another process or thread claimed it first: go on.
                }
                WRITING => {}
                _ => {
                    if slot.holds(key) {
                        return;
                    }
                }
            }
        }
    }
}

/// This process's table (inherited across `fork`), created on first use.
static TABLE: AtomicPtr<Table> = AtomicPtr::new(std::ptr::null_mut());

/// The table this process shares with the children it forks; `None` if no
/// mapping could be made (observations are then simply not cached).
pub(crate) fn table() -> Option<&'static Table> {
    let current = TABLE.load(Ordering::Acquire);
    if !current.is_null() {
        // SAFETY: a published table is a live mapping for the rest of the
        // process (never unmapped once published).
        return Some(unsafe { &*current });
    }
    let fresh = map_table()?;
    match TABLE.compare_exchange(
        std::ptr::null_mut(),
        fresh,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        // SAFETY: `fresh` was just mapped and is now published.
        Ok(_) => Some(unsafe { &*fresh }),
        Err(winner) => {
            unmap_table(fresh);
            // SAFETY: as above, `winner` is the published table.
            Some(unsafe { &*winner })
        }
    }
}

fn map_table() -> Option<*mut Table> {
    // SAFETY: an anonymous shared mapping of a fresh range; the kernel
    // zero-fills it, which is an empty table of valid atomics.
    let address = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            std::mem::size_of::<Table>(),
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_ANON,
            -1,
            0,
        )
    };
    (address != libc::MAP_FAILED).then(|| address.cast())
}

fn unmap_table(table: *mut Table) {
    // SAFETY: `table` was mapped by `map_table` and was never published.
    unsafe {
        libc::munmap(table.cast(), std::mem::size_of::<Table>());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(word: u64) -> FileKey {
        FileKey([1, word, 3, 4, 5, 6, 7])
    }

    /// Recorded outcomes are found by their key only; a key whose
    /// neighbourhood is full is not recorded (and so observed again).
    #[test]
    fn outcomes_are_found_by_their_file_identity() {
        let table = map_table().expect("map a table");
        // SAFETY: freshly mapped, used by this test only.
        let table = unsafe { &*table };
        assert_eq!(table.lookup(&key(1)), None);
        table.insert(&key(1), Outcome::PointerAuthenticationDisabled);
        table.insert(&key(2), Outcome::PointerAuthenticationEnabled);
        table.insert(&key(1), Outcome::PointerAuthenticationEnabled);
        assert_eq!(
            table.lookup(&key(1)),
            Some(Outcome::PointerAuthenticationDisabled),
            "the first outcome stays"
        );
        assert_eq!(
            table.lookup(&key(2)),
            Some(Outcome::PointerAuthenticationEnabled)
        );
        assert_eq!(table.lookup(&key(3)), None);

        // Fill every slot: further keys are not recorded, and nothing is
        // misread.
        for word in 10..(10 + SLOTS as u64 * 2) {
            table.insert(&key(word), Outcome::PointerAuthenticationEnabled);
        }
        assert_eq!(
            table.lookup(&key(1)),
            Some(Outcome::PointerAuthenticationDisabled)
        );
        let unrecorded = (10_000..20_000).map(key).find(|candidate| {
            table.insert(candidate, Outcome::PointerAuthenticationDisabled);
            table.lookup(candidate).is_none()
        });
        assert!(unrecorded.is_some(), "a full table records nothing more");
        unmap_table(std::ptr::from_ref(table).cast_mut());
    }
}
