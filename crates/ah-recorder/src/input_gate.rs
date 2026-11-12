// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The input rule of an agent upgrade (`specs/Live-Upgrades.md` § Stop and
//! resume, step 2): "Input that reaches the runner after the checkpoint and
//! **before** the fence aborts the transition."
//!
//! Every write to the agent's PTY goes through [`InputGate::note_input`]
//! (the recording session's `write_input` is the one chokepoint of the
//! interactive and the headless recorder alike). The upgrade driver
//! [`InputGate::mark`]s the input count when it decides the checkpoint holds,
//! does its preparation, and then [`InputGate::fence`]s against that mark. The
//! comparison and the raising of the fence happen under one lock, so a write
//! is either counted before the fence (and the fence is refused) or after it
//! (and is a late write): there is no third case.
//!
//! The gate counts writes, not their content: the draft and the keystrokes
//! are the person's, and the rule needs only that something was sent.

use std::sync::{Arc, Mutex};

/// The shared input counter of one session.
#[derive(Debug, Default)]
pub struct InputGate {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// Writes to the agent's PTY so far.
    writes: u64,
    /// Whether the fence stands.
    fenced: bool,
    /// Writes since the fence rose.
    late_writes: u64,
}

/// Why [`InputGate::fence`] refused: `writes` reached the agent since the mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputBeforeFence {
    pub writes: u64,
}

impl InputGate {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Count one write to the agent. Call it **before** the bytes are written,
    /// so a write that has begun is never missed by a fence.
    pub fn note_input(&self) {
        let mut state = self.lock();
        state.writes += 1;
        if state.fenced {
            state.late_writes += 1;
        }
    }

    /// The input count now: the mark of the checkpoint.
    pub fn mark(&self) -> u64 {
        self.lock().writes
    }

    /// Raise the fence if nothing was written since `mark`; otherwise refuse
    /// and leave the gate as it was.
    pub fn fence(&self, mark: u64) -> Result<(), InputBeforeFence> {
        let mut state = self.lock();
        if state.writes != mark {
            return Err(InputBeforeFence {
                writes: state.writes.saturating_sub(mark),
            });
        }
        state.fenced = true;
        state.late_writes = 0;
        Ok(())
    }

    /// Lower the fence (the transition ended without replacing the runner).
    pub fn lift(&self) {
        let mut state = self.lock();
        state.fenced = false;
        state.late_writes = 0;
    }

    /// Whether the fence stands.
    pub fn is_fenced(&self) -> bool {
        self.lock().fenced
    }

    /// Writes that reached the agent since the fence rose: input a viewer that
    /// does not know the fence (or the daemon) still sent.
    pub fn late_writes(&self) -> u64 {
        self.lock().late_writes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Input between the mark and the fence refuses the fence and leaves it
    /// down; with none, the fence rises, and later input is counted as late
    /// without undoing it.
    #[test]
    fn input_between_the_mark_and_the_fence_refuses_it() {
        let gate = InputGate::new();
        gate.note_input();
        let mark = gate.mark();
        assert_eq!(
            gate.fence(mark),
            Ok(()),
            "input before the mark is not input after the checkpoint"
        );
        gate.lift();

        gate.note_input();
        gate.note_input();
        assert_eq!(gate.fence(mark), Err(InputBeforeFence { writes: 2 }));
        assert!(!gate.is_fenced(), "a refused fence stays down");

        let mark = gate.mark();
        assert_eq!(gate.fence(mark), Ok(()));
        assert!(gate.is_fenced());
        gate.note_input();
        assert_eq!(gate.late_writes(), 1);
        assert!(gate.is_fenced(), "late input does not undo the fence");
        gate.lift();
        assert_eq!((gate.is_fenced(), gate.late_writes()), (false, 0));
    }

    /// A write racing the fence from another thread is counted exactly once
    /// on one side of it: either the fence is refused, or the write is late.
    #[test]
    fn a_racing_write_lands_on_exactly_one_side_of_the_fence() {
        for _ in 0..200 {
            let gate = InputGate::new();
            let mark = gate.mark();
            let writer = {
                let gate = Arc::clone(&gate);
                std::thread::spawn(move || gate.note_input())
            };
            let fenced = gate.fence(mark);
            writer.join().unwrap();
            match fenced {
                Ok(()) => assert_eq!(gate.late_writes(), 1),
                Err(refused) => {
                    assert_eq!(refused.writes, 1);
                    assert_eq!(gate.late_writes(), 0);
                }
            }
        }
    }
}
