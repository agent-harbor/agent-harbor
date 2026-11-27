# Idle-session bench

This bench measures what idle interactive sessions cost a host, and how that
cost grows with the number of sessions N. It serves
[AD-AREQ9](../../specs/Auto-Daemonization.md#ad-areq9-work-every-concurrent-ah-process-would-repeat-is-done-once-by-the-daemon)
and its plan,
[`milestones/2026-11-25-Single-Instance-Work.milestones.org`](../../milestones/2026-11-25-Single-Instance-Work.milestones.org).
Each milestone there runs the bench before and after its change.

```sh
AH=$(command -v ah) OUT=$PWD/results ./driver.sh 1 10 50   # about 40 minutes
LOAD=1 ./driver.sh 50                                       # adds the N × M case
./analyze.py results/idle-50.json --threads
```

`driver.sh` starts N real `ah claude` sessions. Each runs in its own tmux
session, all in one tmux server named after the run. They run in an isolated
home (`HOME` and the XDG directories under a temporary directory), so they
start a daemon of their own and touch nothing of the user's.

Every process of a run is the binary under test. The driver sets `AH_BIN` and
`AH_RUNTIME_ROOT` on each session's command line, because a login shell can
export the installed pin's values (a Home Manager `~/.zshenv` does), and `ah`
hands the daemon, the inner launcher and the proxy to `AH_BIN`. Before each
sample it checks every process of the run. It ends the run (exit 3) if any
Agent Harbor process executes from another store path. At the end it kills the
tmux server and then every process still carrying the run's marker, the
detached daemon included.

The agent is `stand-in-agent`, selected with `AH_CLAUDE_BINARY`. It answers
version probes and otherwise waits on its input, so every session is idle, as
an agent waiting for the user is.

For each N, the driver samples two windows. The first comes two minutes
after the sessions start; that is the start-up burst. The second comes after
`SETTLE` more seconds; that is the steady idle cost. Each window is sampled
with `sample.py`, which takes every process whose environment carries the
run's marker.

With `LOAD=1`, `writer.py` appends to transcripts under the isolated
`~/.claude/projects`, to model other active sessions writing (N × M).

The results are per process role:

- `wrapper`: the outer `ah claude`, which runs the recorder and the viewer;
- `inner`: the `ah claude --no-record` launcher;
- `supervisor`;
- `proxy`: `llm-api-proxy raw-tls-mitm-launch`;
- `daemon`.

"Wakeups" are context switches per second, voluntary plus involuntary, summed
over the process's threads.

What the bench does not cover:

- A real agent's own cost.
- Remote-proxy mode, because the isolated home has no `[llm-proxy]`.
- Sandboxed launches.

Run it on a quiet host; its readings include whatever else the host does.
`sample.py` without a marker reads a production host's Agent Harbor
processes in the same form, without tracing or signalling anything.
