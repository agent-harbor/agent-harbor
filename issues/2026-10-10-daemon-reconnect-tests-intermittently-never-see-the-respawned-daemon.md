# `daemon_reconnect` tests intermittently never see the respawned daemon come up

<!-- cspell:ignore childs -->

|             |                                                                                                                                                                               |
| ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                                                                                          |
| Recorded    | 2026-10-10                                                                                                                                                                    |
| Observed in | agent-harbor `agents` @ `1424a909e` + the uncommitted design-first M2 tree (2026-10-09); not reproduced at `00392256b` (local; rebased as `a4a1f48d4`)                        |
| Area        | `crates/ah-cli/tests/daemon_reconnect.rs` (`recorder_retries_on_uds_write_failure`, `events_ahr_contiguous_after_daemon_restart`); the daemon client's reconnect/respawn path |

## Observed

Both I2/I3 cases of the M9 reconnect suite failed intermittently during the
design-first campaign's verification runs on 2026-10-09, each after hanging
for the full minute:

```text
FAIL [  60.527s] ah-cli::daemon_reconnect recorder_retries_on_uds_write_failure
thread 'recorder_retries_on_uds_write_failure' panicked at crates/ah-cli/tests/daemon_reconnect.rs:283:72:
called `Result::unwrap()` on an `Err` value: timed out waiting for daemon PID file at
<test temp root>/run-1887433/<tempdir>/daemon.pid
```

```text
FAIL [  60.545s] ah-cli::daemon_reconnect events_ahr_contiguous_after_daemon_restart
thread 'events_ahr_contiguous_after_daemon_restart' panicked at crates/ah-cli/tests/daemon_reconnect.rs:392:77:
called `Result::unwrap()` on an `Err` value: timed out waiting for daemon PID file at
<test temp root>/run-1559840/<tempdir>/daemon.pid

FAIL [  60.554s] ah-cli::daemon_reconnect recorder_retries_on_uds_write_failure
called `Result::unwrap()` on an `Err` value: timed out waiting for daemon control socket
<test temp root>/run-1559840/<tempdir>/daemon.sock to become connectable
Caused by: No such file or directory (os error 2)
```

Both panics are the `client.send(SessionEvent::status(..., 6)).await.unwrap()`
right after the test stopped the first daemon (the file is unchanged since, so
the lines still point there): the send triggers the client's reconnect, which
runs the in-process spawn closure again, and the respawned daemon never wrote
its PID file / bound its socket.

| run (2026-10-09)                                                | `recorder_retries_…` | `events_ahr_contiguous_…` |
| --------------------------------------------------------------- | -------------------- | ------------------------- |
| full `just test-rust-package ah-cli` (3863 tests)               | failed               | failed                    |
| 5 focused runs of `daemon_reconnect` + `review_detached_launch` | failed 2 of 5        | passed 5 of 5             |

At `00392256b` (2026-10-10), on an otherwise idle host, 6 focused runs of the
same two binaries
(`just test-rust-package-focused ah-cli --test daemon_reconnect --test review_detached_launch`)
passed 12 of 12 each time. Nothing in `daemon_reconnect.rs` changed in
between; whether a product change in between fixed it or the earlier runs
failed only under host load (the full-suite run certainly was loaded; the
focused ones ran beside other campaign work) was not established.

## Expected

The file's own acceptance map (I2: "recorder retries on UDS write failure
within 5 s"; I3: events.ahr contiguous after a daemon restart mid-session)
bounds the reconnect at 5 s (`DAEMON_RECONNECT_TIMEOUT`), not a minute, and
`docs/contributors/Designing-Automated-Tests.md` § "Core Principles", item 4
("Deterministic by default") forbids a case whose outcome depends on timing.
A respawn that never comes up is either a product defect in the reconnect
path (the recorder would lose events on a real daemon restart) or a fixture
race in the in-process spawn closure; either way the case must not pass or
fail by chance.

## Evidence

- Failure output above: scratch logs of the 2026-10-09 runs (`s2-ah-cli.log`
  for the full suite; `base2.log` and `flaky1.log` for the focused runs). The
  per-test logs they name (`ah-cli-daemon-reconnect-*.log`, 617 bytes each)
  were in the run's temp root and are gone.
- `crates/ah-cli/tests/daemon_reconnect.rs`: the in-process spawn closure
  (doc: "Build the in-process daemon spawn closure used by
  `DaemonSessionClient::open_for_tests`") and the two cases.
- The 6 clean runs at `00392256b` are what says this is not currently
  reproducible on demand.

## Suggested direction

Reproduce under load first (e.g. the focused binary beside a CPU hog, or many
copies in parallel) and keep the per-test log, which records the daemon's
startup; it is what distinguishes a respawn that was never attempted from one
that started and failed.

## Related

- `issues/2026-10-02-review-detached-launch-reads-the-childs-log-before-the-child-writes-it.org`
  — the third intermittent case seen in the same runs, recorded there.
