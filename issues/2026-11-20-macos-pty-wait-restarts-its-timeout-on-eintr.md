# The macOS PTY wait restarts its timeout when a signal interrupts it

|             |                                                    |
| ----------- | -------------------------------------------------- |
| Status      | open                                               |
| Recorded    | 2026-11-20                                         |
| Observed in | agent-harbor `agents` (reading; not run on macOS)  |
| Area        | `ah-recorder` PTY capture wait (`src/pty_wait.rs`) |

## Observed

`PtyWaiter::wait` on macOS retries `kevent` after `EINTR` with the same
`timespec` it started with, so every signal delivered to the capture thread
restarts the whole timeout. The Linux backend had the same defect: under a
signal every 20 ms, a 400 ms wait took 1.89 s
(`pty_wait::tests::a_signal_storm_neither_ends_nor_stretches_a_bounded_wait`,
red before the fix). Linux now keeps the deadline across `EINTR`; the macOS
path was not changed because it could not be built or run where the Linux fix
was made.

## Expected

`specs/ah-agent-record.md` PTYE-AREQ2 ("Signals"): a bounded wait (the
post-exit quiet period) still ends at its original deadline when signals
interrupt it. The bound affected is the 100 ms post-exit quiet period, so the
practical effect is a later `Exit` under a signal storm, not a hang.

## Fix

Compute a deadline once, as the Linux backend does, and pass the time left to
each `kevent` retry. Enable the signal-storm test on macOS (it uses only
`sigaction`/`pthread_kill`) and show it red before the change.
