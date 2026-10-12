<!-- cspell:words AHR -->

# Liveness and Failure Modes

Part of [Agentic Development with Agent Harbor](../Agentic-Development-With-Agent-Harbor.md).

How to tell a working run from a wedged one, and which fault you are looking at.
The way to avoid needing this page most of the time is
[Notifications](Notifications.md).

## Do not poll

Polling is the mistake with the highest cost, and instinct pushes toward it. A dead
worker leaves its window, its process tree and its ZFS clone exactly where a working
one does. Every cheap signal — pane exists, process alive, clone mounted, output
present — stays green through a total stall. Treat them as _absence of teardown_,
nothing more. Arm the monitor and let `session.slow` and `session.finished` tell you
where they are detected — today `session.slow` exists only for `ah review`
([Notifications § What it gives you](Notifications.md#what-it-gives-you)). For other
sessions, read each turn's result and use the checks below.

## If you do check

Prefer the product's own answers first: the phase in `ah session report`
([Observing Runs](Observing-Runs.md#the-report-is-the-retrieval-interface)),
`ah session show`, the debug log. **A phase finishing is not the run finishing**: a
fan-out whose children all returned may still be merging.

When you must look at the host, check signals that move, in rough order of
reliability:

- **Artifacts appearing** — report and status files. Unambiguous but coarse: a worker
  that produces nothing for an hour looks like one that has not started.
- **CPU time accumulating** (`ps -o time=`). The strongest cheap signal. An agent at
  `00:00:50` after fourteen hours did nothing; elapsed time would not have shown it.
- **Tool subprocesses turning over** — children appearing and exiting under the
  agent process. This is what real work looks like.
- **Transcript growth** for agents that keep one (Claude Code writes
  `.claude/projects/<slug>/*.jsonl` under the isolated HOME). Line count over time
  measures progress, and the transcript records the API error that ended a run.

**Zero CPU on the agent does not mean wedged.** An agent blocked on its own tool call
— a test suite, a build — is idle by design while its children burn the CPU. Check
the descendants first.

**AHR event counts are not a progress metric.** They record agent-level events, not
tool calls, and can sit at 2 or 3 through an hour of real work. Use them for
start/stop timestamps.

**Two Unix habits give false readings.** `pgrep -f <pattern>` matches the shell
running it, so it reports departed processes as alive — capture `$!` and use
`ps -p`, or bracket a character in the pattern. `/proc/<pid>/io` on an exited pid
reads as zero activity, indistinguishable from a wedged process — confirm the pid
exists first.

## Distinguish the failure modes

These look alike from outside and need different responses. The worker's
transcript, its detached log or its pane tail names which one:

| Symptom                                                           | Meaning                                                | Response                                                                                                                            |
| :---------------------------------------------------------------- | :----------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------- |
| `429 … would exceed your account's rate limit`                    | Provider rate limit on inference                       | Reduce concurrency or worker count. More stored account _names_ do not help when they map to one subscription; they share its limit |
| `OAuth refresh failed with HTTP 429`                              | Rate limit on credential refresh                       | Wait. The credential is fine. Do not re-authenticate: that is interactive, per-account, and hits the same limit                     |
| `401`, refresh rejected                                           | Invalid credential                                     | Re-import from the host login. Resetting the host login does **not** repair stored accounts — they hold their own refresh tokens    |
| Network error during startup (e.g. DNS `EAI_AGAIN`), then ~0% CPU | Transient network fault the agent never recovered from | Restart rather than wait. Agents may retry for ever after the network returns; one such run sat fourteen hours at ~0% CPU           |

`ah credentials list` reports an account `active` until something probes its health;
`ah credentials verify <account>` performs the probe and reports the real reason.
