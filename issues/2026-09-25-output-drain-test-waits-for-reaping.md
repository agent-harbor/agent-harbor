# Output-drain cancellation test waits until retirement before cancelling

Status: open. Observed on Linux at `dfe2a5251`, reproduced by the complete
`just test-rust-package ah-core` run in the Repro environment: 756 passed,
one failed, three skipped. Incoming `ee7403944` changes CI references only.

`aborting_output_drain_after_launcher_exit_kills_grandchildren` waits for
`kill(parent_pid, 0)` to report absence, then requires the owner to remain
unfinished. Production `Process::root_exited` deliberately uses a non-reaping status probe,, retaining the root PID while signalling the process group. Absence
therefore arrives only after the two-second output-drain timeout and retirement;
the subsequent unfinished-handle assertion is too late by construction.

`specs/Agent-Session-Supervision.md` requires joined physical descendant and
reader retirement. The test must observe actual root exit before cancelling
output drain, without requiring the PID reservation to disappear. Use the
existing test-only observation of the production owner's root-exited phase,
then retain the real grandchild termination assertion. Do not change production
cleanup or relax the timeout to mask the ordering error. The fixture is a real
shell process tree, not a mocked process API.
