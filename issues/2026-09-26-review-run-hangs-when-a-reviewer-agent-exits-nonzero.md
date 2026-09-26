# A reviewer agent exiting non-zero leaves `ah review` waiting forever instead of failing the run

|             |                                                                          |
| ----------- | ------------------------------------------------------------------------ |
| Status      | open                                                                     |
| Recorded    | 2026-09-26                                                               |
| Observed in | agent-harbor @ 0e1d6e896b                                                |
| Area        | `crates/ah-cli/src/review.rs` reviewer supervision; `ah claude` launcher |

## Observed

A six-reviewer security run was left for 33 minutes. Its agent processes were gone,
no reviewer had written a status file, and the launcher was still waiting:

```
launcher alive? yes  elapsed=32:50
wrapper procs still waiting: 12
agent procs: 0
status files written: 0 of 6
reports: 0
```

All six reviewer logs were 0 bytes. The run had no path to either completion or
failure; it had to be killed by hand. `ah review cleanup-orphans` then reported
`Processed 14 manifest(s)`, i.e. thirteen earlier runs had already ended the same
way.

Reproduced outside the review harness with one reviewer's real prompt:

```sh
ah claude --non-interactive --no-viewer --working-copy in-place \
  --cwd <worktree> --prompt-file <run_dir>/prompts/security-auth.prompt.md \
  --home-isolation host --allow-network true --fs-snapshots git
```

```
ah_claude_rc=124 after 300s          # killed by an external 300s timeout
stderr: Error: Process exited with non-zero status: 1
```

The launcher observes a child exiting `1`, prints that sentence, and then keeps
waiting rather than propagating the failure.

## Expected

`ah-lib/guides/Driving-The-AH-CLI.md` documents `<run_dir>/ah-review-*.status` as
"did a worker exit, with what (absent until it exits)". That asserts a status file
appears once a worker exits. Here workers exited and no status file was ever
written, so the documented way to observe a finished worker reports "still running"
indefinitely.

Beyond that, not specified. Proposed: a reviewer whose agent process exits non-zero
must (a) have its exit recorded in its `.status` file, and (b) fail that reviewer's
slot rather than block the run. A run in which every reviewer has exited must
terminate. Waiting forever is the one outcome that cannot be diagnosed from outside.

## Evidence

The agent binary is not what fails. With the same 257 KB prompt, `claude` invoked
directly was still working when an external timeout stopped it, and reported no
error:

```sh
cd <worktree> && timeout 150 claude -p < <prompt>   # rc=124 (timeout), stdout empty, no error
```

The same `ah claude` invocation with a one-line prompt succeeds and exits 0, so the
launcher path is sound for small inputs. The distinguishing input is the real
reviewer prompt (257140 bytes).

Process state while hung: the `ah` wrapper chain is 3–4 deep per reviewer, each
level sleeping in `futex_wait_queue` or `do_wait` at ~0 CPU, with stdin/stdout/stderr
on a pty. Recording files under `<run_dir>/recording-daemon/**/events.ahr` stay at
~500 bytes, i.e. a header and no events, so the agent contributed nothing before
exiting.

Observed with `--agent claude --working-copy worktree --fs-snapshots git
--home-isolation host`. Not yet established whether the same hang occurs with other
agents; a codex run of the identical target was started to find out and is not
included in this record.

## Suggested direction (optional)

The narrow fix is to treat a non-zero agent exit as that reviewer's result: write the
`.status` file from the exit path that already prints "Process exited with non-zero
status", and let the existing per-reviewer failure handling take it from there.

A run-level deadline is a separate and weaker mitigation: it would bound the damage
but still not explain which reviewer failed or why. It should not substitute for
recording the exit.

Worth checking in the same pass whether the wrapper's non-fatal treatment of that
child exit is deliberate — the sentence is printed by something that clearly noticed
the exit, so the loss is between noticing and acting.

## Related

- `ah-lib/guides/Driving-The-AH-CLI.md` — the `.status` contract this violates, and
  its warning that liveness is not progress
- `specs/Agent-Notification-Channel.md` — `session.slow`, the notification a stalled
  session is supposed to raise
- `issues/2026-09-26-review-working-copy-default-documented-three-ways.md`
