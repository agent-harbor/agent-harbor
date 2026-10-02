# How to Drive Agent Harbor Agentically

This applies when the operator has asked for Agent Harbor's own CLI to be used for
a task in this repository. For the interface itself — branches, sessions, roles,
executors, monitoring — read
[`ah-lib/skills/Agentic-Development-With-Agent-Harbor.md`](../../ah-lib/skills/Agentic-Development-With-Agent-Harbor.md),
which is written to be distributed to any project. This document is what
additionally applies **here**, because here you are also the person who fixes what
you find.

## Issues are expected, and the bar is confusion

This interface is new and under-exercised. Finding problems is part of the task
rather than a distraction from it, and the bar for filing is lower than "a crash":

> Any situation in which you ended up confused is a sub-par agentic UX experience,
> and is to be filed as an issue.

If output was literally accurate and you still drew a confident wrong conclusion
from it, that is a defect. If you could not tell a slow session from a stuck one,
if a command's name suggested something it does not do, if you had to read source
to learn what a flag means — file it.

Follow [`ah-lib/guides/Recording-Issues.md`](../../ah-lib/guides/Recording-Issues.md)
for the format. Two rules carry most of the weight:

1. **Ground the expectation in the specs**, quoting the contradicted passage
   _verbatim_. Do not invent a section heading to cite — if what you need is body
   text, quote the body text and say so. If no spec covers the case, say the spec
   is incomplete and argue why it should cover it; that is a legitimate issue and
   an honest one.
2. **Report what you measured, not what you inferred** — commands run, output
   received, ids and shas. An issue whose evidence is a guess costs the next reader
   the time required to establish that the guess was wrong.

Before filing, confirm the mechanism is really broken. Two things that look like
defects and are not: a monitor exiting when a session reaches a terminal status
(correct — it has nothing left to report), and a slow detector that has not fired
at a threshold boundary (wait one poll interval).

Gaps already tracked in
[`milestones/2026-10-01-agentic-ux-improvements.milestones.org`](../../milestones/2026-10-01-agentic-ux-improvements.milestones.org)
are not new issues; the skill lists the ones a reader will hit. Anything else is.

## Confirmed issues become minimized tests, proven by mutation

A confirmed issue becomes a test before it becomes a fix.

1. **Replicate it as a minimized integration test** — the smallest test that fails
   for the stated reason, exercising the real path rather than a mock of it. See
   [`Designing-Automated-Tests.md`](Designing-Automated-Tests.md).
2. **Prove the test by mutation.** Revert the fix, watch the test fail, restore the
   fix. This is not ceremony: two fixes in this repository shipped with tests that
   passed without exercising what they claimed, and both were caught only here. A
   test you have not seen fail is a test whose meaning you do not know.
3. **Never weaken an assertion to make a suite green.** If a test now fails, either
   the behaviour regressed or the test was wrong — decide which, and say which.

A test run whose summary line you have not seen has not passed; an exit code from a
pipeline whose filter matched nothing is not a result.

For security review campaigns specifically, see
[`how-to-confirm-and-fix-security-issues.md`](how-to-confirm-and-fix-security-issues.md).

## Debugging a session

Start with the interface: `ah session report` is written for a reader, `logs` and
`timeline` for a debugger, and the `.ahr` recording has the terminal stream when
both are thin. If the report cannot answer a question it should be able to answer,
that is itself a finding.

**Ask what a session spawned, and ask the right command.** `ah session children
<id>` and `ah session tree <id>` read the session DAG — `parentSessionIds`, which
every spawn records — and both take `--json`. `ah session show` reports the child
count, so a fan-out is visible without knowing to ask. Do **not** reach for `ah
session branches`: that is the _branch_ DAG, a session's timeline forks, and it is
empty for a run that fanned out to six reviewers. Reading its empty output as
"nothing was spawned" is exactly the confident wrong conclusion this document's bar
is about, and it happened. The same word splits three ways:
`ah session branch` forks a **session**, `ah session branches` lists the **branch
DAG**, `ah branch` manages **filesystem** branches
([specs/CLI.md](../../specs/CLI.md#two-graphs-and-three-commands-named-branch)).

**Raise the log level in the environment, not with flags.** `AH_LOG_LEVEL` and
`AH_LOG_DIR` are inherited by child processes; the `--log-level` and `--log-dir`
flags are not forwarded, so a child runs at the default level.

```
AH_LOG_LEVEL=debug AH_LOG_DIR=<dir> ah session new --branch <branch>
```

Debug level is where the substrate explains itself: which provider was chosen, how
long each snapshot operation took (`duration_ms`), which queue a notification went
to, and why a recipient could not be resolved.

**Instrumented local builds.** To see inside a failing session, build the CLI from
this tree and run that binary against a real branch at debug level. Enter the
development environment the way the _Testing your changes_ section of
[`AGENTS.md`](../../AGENTS.md) prescribes for your platform — the `just` recipes
already do it, and on native Windows `just` is invoked directly because the recipes
enter the environment through `repro exec`. A bare `cargo` or `ah` invocation
outside that environment will not find the toolchain.

Do not run concurrent builds against the shared target directory; see
[`Cargo-Target-Disk-Policy.md`](Cargo-Target-Disk-Policy.md).

**Provider failures are usually the daemon, not the provider.** Filesystem
snapshot providers are served by a daemon. If branch creation fails with a provider
error, confirm the daemon is running and that your checkout can reach it
(`AH_FS_SNAPSHOTS_DAEMON_SOCKET` where that transport applies) before suspecting
the provider itself.

### Judging whether a session is alive

Prefer the product's own signals — `ah agent monitor`, `ah session show`, and the
log lines above — over inspecting the process table. Liveness inferred from the
host is wrong in a specific and expensive way: a multiplexer pane and a process
tree outlive the work they were doing, so **a dead worker looks exactly like a busy
one**. Check growth in consumed CPU time if you must check at all; presence proves
nothing.

On Unix hosts two habits produce false readings. `pgrep -f <pattern>` matches the
shell that is running it, so it reports departed processes as alive — capture `$!`
and use `ps -p`, or bracket a character in the pattern. And `/proc/<pid>/io` on a
pid that has exited reads as zero activity, which is indistinguishable from a
wedged process; confirm the pid exists first.
