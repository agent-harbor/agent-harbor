# The recorder sends no `Exit` when its child was reaped by somebody else

|             |                                                   |
| ----------- | ------------------------------------------------- |
| Status      | open                                              |
| Recorded    | 2026-11-20                                        |
| Observed in | agent-harbor `agents` `bfdce92b7f` (Linux x86_64) |
| Area        | `ah-recorder` PTY capture thread (`src/pty.rs`)   |

## Observed

If anything else in the recording process reaps the recorded child (a thread
calling `waitpid` on it, `waitpid(-1)` in a SIGCHLD handler, or `SIGCHLD` set
to `SIG_IGN` so the kernel reaps it automatically), the capture thread never
sends `PtyEvent::Exit`:

- The event-driven wait reports the exit (the pidfd stays readable after a
  reap), but `child.try_wait()` fails with `ECHILD`. The loop then retries
  every ~20 ms (`exit_unreaped`) until the master reports EIO, and the thread
  ends with `Err(ECHILD)` from `wait_after_process_refresh`.
- The timed path (when `pidfd_open` is unavailable) ends the same way.

Reproduced with a probe test spawning `printf hi; sleep 0.3; exit 3` while a
second thread `waitpid`s the child: the output `hi` was delivered and the
capture thread returned `Err("No child processes (os error 10)")` after 4.0 s,
with no `Exit` event.

Nothing in `ah` reaps recorder children this way today, so this is latent. It
predates the event-driven loop.

## Expected

`specs/ah-agent-record.md` promises that consumers see `Exit` after the last
`Data` event. With the status gone, the recorder should still end the stream
with an `Exit` whose status is unknown (`code: None`). It should not end with
an error, and it should not wait for a hang-up that a descendant holding the
slave could put off indefinitely.

## Fix sketch

Treat `ECHILD` from `try_wait` once the exit has been reported as "exited,
status unknown": stop retrying, run the normal post-exit quiet period, and send
`Exit { code: None, .. }`. Add a recorder-level test that reaps the child from
another thread.
