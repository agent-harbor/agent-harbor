# `the_command_detaches_inside_an_agent_shell_and_its_id_is_a_session_id` decides two races by timing, and loses one of them about once in ten runs

|             |                                                                                                                                                                                  |
| ----------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                                                                                             |
| Recorded    | 2026-10-02                                                                                                                                                                       |
| Observed in | agent-harbor @ 0e85a193d7                                                                                                                                                        |
| Area        | `crates/ah-cli/tests/review_detached_launch.rs` (`E2eFixture::wait_for_finished_report`, `install_slow_git_shim`); `crates/ah-cli/src/review_detach.rs` (`DETACHED_CHILD_GRACE`) |

## Observed

The case fails intermittently. Measured on this host, during M3's verification
pass, running the single case isolated:

```sh
$ AH_TEST_MIN_FREE_DISK_GB=none ./scripts/run-test-suite.sh cargo nextest run \
    -p ah-cli --test review_detached_launch \
    -E 'test(the_command_detaches_inside_an_agent_shell_and_its_id_is_a_session_id)'
```

| tree                                                  | runs | failures |
| ----------------------------------------------------- | ---: | -------: |
| `0e85a193d7` + the M3 working tree                    |   21 |        3 |
| the same tree with M3's one `review.rs` move reverted |   25 |        1 |

4 failures in 46 isolated runs, **every one of them at the same assertion**,
and the rate is indistinguishable between the two shapes — so this is not
M3's. (The reverted shape puts `ReviewRecordingDaemonGuard::new` back before
the `async` block, which is the only thing M3 changed on this code path. The
failure the fixture induces is `capture_daemon_pid`, which was inside that
block before and after, so the sequence is identical either way; the two
columns are the measurement that says so rather than the argument.)

### It is not the assertion this file was first filed about

The failing assertion is **not** the liveness one. It is
`crates/ah-cli/tests/review_detached_launch.rs:446`:

```rust
let log = std::fs::read_to_string(fixture.run_dir.join(DETACHED_LOG_NAME))
    .expect("the detached run's log");
assert!(
    log.contains("recording-daemon"),
    "the child's own diagnosis has to land in its log, or a detached setup \
     failure is unexplainable: {log}"
);
```

and the captured failure shows what the log held at the moment it was read —
one early line, from long before the failure the assertion is looking for:

```text
the child's own diagnosis has to land in its log, or a detached setup failure
is unexplainable: 2026-10-02T22:09:13.448793Z DEBUG ah_cli::session_progress:
publishing notifications to the enclosing session's queue
recipient_session=ses_supervisor
```

So the race that actually fires is a **read-before-write** one, between the
test and the child's own shutdown order:

1. `ReviewInvocation::run` reaches its setup failure and the error propagates
   out of the `async` block;
2. `finish_unreported_run` writes the run's report as `finished`/`failed` —
   and this is what `fixture.wait_for_finished_report()` is polling for, so the
   test is released **here**;
3. `finish_run` settles the sessions, `run` returns the error, `main` prints it
   to stderr, and only then does the child's diagnosis reach
   `detached-run.log`.

Between (2) and (3) the test can read a log that does not yet contain the
diagnosis. Nothing orders them: the report is the test's only gate, and the
report is written before the thing the next assertion reads. Waiting for the
_report_ and then asserting on the _log_ needs a second gate — the child's
exit, which the fixture does not wait for — or the assertion has to retry.

The failure message points at the product ("a detached setup failure is
unexplainable") rather than at the missing gate, which is why this is worth a
record: the first thing it suggests is that the child stopped explaining
itself.

### The second, unfired race

This file was originally filed about a different fragility in the same case,
and that one remains latent and unmeasured — see "Expected" below. Both are
the same kind of defect (an ordering approximated by durations), and a fix
should take them together.

### The reported 2-in-5, which is not reconstructible here

`the_command_detaches_inside_an_agent_shell_and_its_id_is_a_session_id` was
reported as failing in **roughly 2 of 5 isolated runs** at a tree without
milestone M2 of
`milestones/2026-10-01-agentic-ux-improvements.milestones.org`, and in 0 of 5
with M2's change applied. That observation is **reported to this file, not
measured in it**, and the failure output was not captured — so it cannot be
matched against the failure above, and it should not be cited as a
measurement. It is also not cheaply reproducible: the "without M2" tree is
`f665f35433` (M2 landed as `0e85a193d7`, and it did touch
`crates/ah-cli/src/review_session.rs`, where `DETACHED_CHILD_GRACE` lives).
Reconstructing it means a second checkout, and the dev shell derives
`CARGO_TARGET_DIR` per checkout path, so that is a cold build of `ah-cli`'s
test binaries — against the free space `AH_TEST_MIN_FREE_DISK_GB` exists to
protect. Not attempted.

What replaces it is the table at the top of this section, which is a
measurement of the current tree and names the assertion.

## Expected

`docs/contributors/Designing-Automated-Tests.md` § "Core Principles", item 4,
verbatim:

> **Deterministic by default.** Replace clocks, network, randomness,
> third-party agents, and external services with the scenario/proxy/mock
> infrastructure described below. Tests that flake because they shell out to a
> real API are not E2E tests, they are alarms.

This case's determinism rests on a clock, and its own doc comment says so:

> The child is the real `ah review`, and it fails during setup, so on an idle
> machine it can finish faster than the launcher's liveness grace — which would
> make this cell assert the wrong branch at random. So the fixture puts a `git`
> shim on the child's `PATH` that sleeps before exec'ing the real git.

The mitigation is a sleep against a sleep. `install_slow_git_shim` writes:

```sh
#!/bin/sh
sleep 0.6
exec /path/to/real/git "$@"
```

and the launcher waits `DETACHED_CHILD_GRACE`
(`crates/ah-cli/src/review_session.rs`), which is `Duration::from_millis(250)`.
So the case passes because 600 ms of shimmed `git` is expected to still be
running when a 250 ms grace elapses. Nothing enforces that ordering; it is a
margin, and a margin is what a loaded host erodes. The assertion it decides is

```rust
assert!(
    process_exists(child_pid),
    "the launcher returned while the run was still going, so its child is alive:\n{combined}"
);
```

which is the one that would fail if the margin were lost, and it would fail as
"the launcher did not detach", pointing at the product rather than at the
clock. It has **not** been observed failing: in 46 isolated runs the failures
were all the log-read race above, never this one. So this half of the file is
a latent defect argued from the code, not a measurement — recorded because the
same fix touches both and because three cases in this file share the margin.

## Evidence

1. `crates/ah-cli/tests/review_detached_launch.rs`, `install_slow_git_shim` —
   the `sleep 0.6` shim, and the doc comment quoted above admitting the race it
   exists to paper over.
2. `crates/ah-cli/src/review_session.rs`, `DETACHED_CHILD_GRACE` — the 250 ms
   the sleep is racing.
3. `crates/ah-cli/src/review.rs`, `ReviewInvocation::run` — the shutdown order
   that makes the _fired_ race possible: `finish_unreported_run` writes the
   terminal report, and the child's stderr reaches `detached-run.log` only
   after `run` returns.
4. The 46 isolated runs tabulated under "Observed": 4 failures, all at
   `review_detached_launch.rs:446`, at an equal rate with and without M3's
   `review.rs` change.
5. The reported 2-in-5 failure rate, which could not be matched against the
   failure measured here (no output was captured for it) and is not
   reconstructible on this host for the disk reason given under "Observed". It
   should be treated as hearsay rather than as a number.

Two other cases in the same file install the same shim and depend on the same
margin in the opposite direction — `--no-detach` and the
outside-an-agent-shell case both rely on the child _not_ having finished — so a
fix should consider all three rather than only the one that was seen red.

### A second assertion in the same file has the same shape

Measured 2026-10-03, during M6's fix for the launched-sub-session recipient:
`a_detached_run_outside_any_session_publishes_to_its_own_queue` fails at
`crates/ah-cli/tests/review_detached_launch.rs:565`:

```
assertion `left == right` failed: the run must have registered a session row of
its own, or there is no fallback recipient for this cell to be about
  left: "running"
 right: "failed"
```

Same cause, different artifact. `publish_terminal_state`
(`crates/ah-cli/src/review_detach.rs`) writes the run's **report** first, then
attaches a producer and publishes, and only then calls
`sessions.finish_run(...)` — which is what moves the session row off `running`.
`wait_for_finished_report()` gates on the report, so the row is read inside that
window, and whether it has been written yet is a margin.

Measured at `f33299a420` with six isolated runs each, to establish it is not the
M6 change:

| tree                                 | runs | failures |
| ------------------------------------ | ---: | -------: |
| `f33299a420`                         |    6 |        1 |
| `f33299a420` + M6's fix working tree |    6 |        2 |

Indistinguishable at that sample size, and the ordering it races against is
unchanged by that work. It is more likely to be seen when the cell runs
**isolated**, because an idle host makes the child fast relative to the test's
250 ms poll; running the whole `review_detached_launch` binary passed 10/10
twice on the same tree.

The same fix shape applies: gate on the child process having exited, not on its
report, since the report is written before either the diagnosis or the row.

## Suggested direction (optional)

Two fixes, and the first is the one that is currently failing.

**The log gate.** `wait_for_finished_report()` is the wrong gate for an
assertion about the child's stderr, because the child writes the report before
it writes the diagnosis. Either wait for the child process to exit (the pid is
already known — the same `process_exists(child_pid)` the earlier assertion
uses, inverted) before reading `detached-run.log`, or poll the log for the
expected substring with the same deadline discipline
`wait_for_finished_report` already has. The first is better: it is the actual
ordering the assertion depends on, and it makes "the child finished
explaining itself" a fact rather than a margin.

**The liveness margin.** The claim under test there is an **ordering** ("the
launcher returned before the run finished"), and it is currently approximated
by two durations. A seam that lets
the child block on something the test releases — a FIFO or a sentinel file the
shimmed `git` waits for, rather than a fixed sleep — would make the ordering a
fact instead of a margin, and would let the launcher's grace shrink without
breaking the case. The cost is a fixture that must always release the gate,
including on a failing path, or the case hangs instead of flaking.

A larger alternative is to stop deciding liveness by wall clock in the product
too: `launch_detached_review_run` could wait for the child to signal readiness
rather than for `DETACHED_CHILD_GRACE` to pass. That is a product change with
its own trade-off (a child that never signals must not hang the launcher), and
it is out of scope for a test-determinism fix.

### The rate is a property of the host, not only of the tree

Measured 2026-10-04, during M6's third-deliverable fix, on a host that had been
running builds and sandboxed end-to-end suites continuously for some hours.
Eight isolated runs each, same command as under "Observed", same assertion
failing every time (now `review_detached_launch.rs:465`, the file having grown),
and the captured log holding only the `session_progress` debug lines exactly as
recorded above:

| tree                                                         | runs | failures |
| ------------------------------------------------------------ | ---: | -------: |
| M6's third-deliverable working tree                          |    8 |        4 |
| the same tree with `ProgressChannel::attach` put back inline |    8 |        8 |

Re-measured the same day by that fix's own verification pass, same two arms,
same command, on the same host under a different load:

| tree                                                         | runs | failures |
| ------------------------------------------------------------ | ---: | -------: |
| M6's third-deliverable working tree                          |    8 |        2 |
| the same tree with `ProgressChannel::attach` put back inline |    8 |        5 |

The second row of each pair is the control: the only thing that fix touches on
this code path is splitting `attach`'s body into `ProgressChannel::open`, and
restoring the original inline body made the case fail **more**, not less, in
both passes. So the elevated rate is the host's and not the change's.

Note that the two passes agree on the **direction** and not on the **rate** —
4/8 against 8/8, then 2/8 against 5/8. Neither number is a property of the
defect, which is what one would expect of a race whose window is "has the
detached child written its first log line yet": the figure tracks how busy the
machine is and nothing else. The useful conclusion is the ordering, and the
useful correction to the filed "about once in ten" is that it is an idle-host
number — under load this case runs between a quarter and a coin flip, which
makes it the most expensive flake in the suite to work around and raises the
value of the fix sketched above.

## Related

- `milestones/2026-09-26-Agent-Notification-Channel.milestones.org` — the
  verification entry that records this case as `passing`. If the case is
  rewritten, that entry's description must move with it.
- `issues/2026-09-30-sharing-auto-approval-duplicate-delivery-test-times-out-under-load.md`
  — the same shape one subsystem over: a deadline that holds on an idle host.
- `milestones/2026-10-01-agentic-ux-improvements.milestones.org` M3, during
  which this was handed over as a known pre-existing flake and deliberately not
  fixed. M3's verification pass is where the failure above was reproduced and
  where the with/without measurement in "Observed" was taken; M6's third
  deliverable and its verification pass are where the two host-load
  measurements above were taken, again deliberately not fixed.
