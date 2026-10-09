# Agent-spawning tests fail at the tail of a full run because nothing bounds total host load

|             |                                                        |
| ----------- | ------------------------------------------------------ |
| Status      | open                                                   |
| Recorded    | 2026-10-09                                             |
| Observed in | agent-harbor `234c4a649` (`agents-to-dev-2026-10-02`)  |
| Area        | nextest scheduling, launcher e2e, agent-spawning tests |

## Observed

Five tests fail in a full `just test-rust` and pass when run alone. Each waits
on a spawned process with its own deadline:

| test                                                                            | in the full run                                | alone, same host |
| ------------------------------------------------------------------------------- | ---------------------------------------------- | ---------------- |
| `launcher-commands-e2e::launcher_basic test_launcher_agy_basic_scenario`        | 120s timeout                                   | **3.7s**         |
| `launcher-commands-e2e::launcher_basic test_codex_basic_launcher`               | 120s timeout                                   | **10.9s**        |
| `launcher-commands-e2e::launcher_basic test_launcher_grok_basic_scenario`       | 120s timeout                                   | pass             |
| `ah-cli::repo_init_integration repo_init_runs_agent_session_with_mock_provider` | "background agent did not exit before timeout" | **20.9s**        |
| `ah-cli::daemon_acp no_acp_flag_skips_acp_listener`                             | "PID file should appear" (5s wait)             | **3.4s**         |

A 3.7s test failing a 120s deadline is a **32x contention factor**. All three
launcher cases ran at positions 25088-25189 of 25280 — the last 1% of the run.

`no_acp_flag_skips_acp_listener` is the same shape with the least headroom: its
wait is 5s for the daemon's PID file, and the whole test takes 3.4s alone. The
daemon-startup work in this tranche (`67eaba8fe`, `604ecb387`) cut time-to-PID-file
from ~2.3s to ~0.8s idle and stopped it scaling with ZFS pool contention, which
is what moved its sibling `pid_file_carries_acp_sock` from FAIL to pass; this
one still has only ~1.5x margin, so it is the first to go under load. That
budget was deliberately left alone when those fixes landed rather than widened
to hide the gap.

## Why the existing admission control does not help

`package(launcher-commands-e2e)` is already in the `acp-spawn-heavy` test group,
which is `max-threads = 1` — fully serialized — and already carries a 480s
nextest budget. `repo_init_integration` has its own override too.

Neither helps, because **a nextest test group bounds only its own members.**
While one `acp-spawn-heavy` test runs, up to 24 tests from _other_ groups run
beside it. The group stops these tests competing with each other; nothing stops
them competing with the rest of the suite.

That is a different problem from the one solved elsewhere in this file. The
`production-nix-evaluation` group fixed a family whose members were starving
_each other_, and `max-threads = 1` was sufficient. Here the starvation is
whole-suite, so no per-group setting can reach it.

## Expected

A test whose assertion is "the agent finished" should not fail because of what
the scheduler happened to place beside it. Either its wait derives from
observed progress rather than a wall-clock constant, or something bounds the
host load it is exposed to.

**Not decided.** Three candidate directions, none obviously right:

1. **Make the wait derive from progress.** These tests wait a fixed 120s for an
   agent to finish. A deadline extended while the agent is demonstrably making
   progress (output, process state) would be immune to contention without
   hiding a genuine hang. Most faithful, most work.
2. **Reserve threads rather than serialize.** `threads-required` on these
   entries would make nextest hold back other work while they run, the way the
   Layer-2 archive test already does. Cheap, but it lengthens the suite, and
   the archive test shows what reserving every worker costs.
3. **Raise the internal 120s constant.** Rejected as written: the measured
   factor is ~11-32x, so any constant large enough is also large enough to let
   a real hang sit for minutes, and the project's standard is to fix the
   relationship rather than the number.

## Reproduction

Run a full `just test-rust` and observe the four above; then run any one of
them alone (`just test-rust test_launcher_agy_basic_scenario`) and observe it
pass in seconds.

## Investigation

`test_codex_basic_launcher`, `test_launcher_agy_basic_scenario` and
`test_launcher_grok_basic_scenario` also failed in the `f725a32f8` baseline, so
this is long-standing rather than a regression. An earlier attribution of these
three to the nested stale-temp-dir sweep (`eb60878b2`) is **falsified**: that
fix is in this tree and they still fail.

`repo_init_runs_agent_session_with_mock_provider` **passed** in that baseline
and fails now, which is consistent with the tail becoming a harsher place to be
scheduled: this tranche added a Layer-2 archive test that reserves every worker
for ~2573s and tightened several other budgets. That is a plausible mechanism,
not a proven one — confirming it needs a run with the archive test excluded.

Note the whole class is invisible to focused verification, for two compounding
reasons recorded during this work: `just test-rust-package-focused` runs under
`--profile single`, whose slow-timeout is 600s rather than the default
profile's 60s, and it runs the named tests with nothing else on the host.
