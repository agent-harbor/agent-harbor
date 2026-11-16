# How to Drive Agent Harbor Agentically

This applies when the operator has asked for Agent Harbor's own CLI to be used for
a task in this repository. The interface itself — branches, sessions, roles,
executors, monitoring, observing runs — is the distributable skill
[`ah-lib/skills/Agentic-Development-With-Agent-Harbor.md`](../../ah-lib/skills/Agentic-Development-With-Agent-Harbor.md)
and its topic pages under
[`ah-lib/skills/agentic-development/`](../../ah-lib/skills/agentic-development/).
Read it first; this document does not repeat it. What follows applies only
**here**, because here you are also the person who fixes what you find.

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

A defect you found by reading a spec or the code, and did not run, is still worth
recording, as what it is. File it `provisional`, say that it was inferred, and say
what would demonstrate it. An adversarial test confirms it before anyone fixes it:
[`ah-lib/guides/Provisional-Issues.md`](../../ah-lib/guides/Provisional-Issues.md).

Before filing, confirm the mechanism is really broken. Two things that look like
defects and are not: a monitor exiting when a session reaches a terminal status
(correct — see
[Notifications](../../ah-lib/skills/agentic-development/Notifications.md#the-invocation)),
and a slow detector that has not fired at a threshold boundary (wait one poll
interval).

Gaps already tracked in
[`milestones/2026-10-01-agentic-ux-improvements.milestones.org`](../../milestones/2026-10-01-agentic-ux-improvements.milestones.org)
or in `issues/` are not new issues; the skill's pages name the ones a reader will
hit (for example [Remote Executors § Limits](../../ah-lib/skills/agentic-development/Remote-Executors.md#limits)).
Anything else is.

## Confirmed issues become minimized tests, proven by mutation

A confirmed issue becomes a test before it becomes a fix. For a provisional issue
the test comes earlier still: it is what confirms the issue, and steps 2 and 3
below apply when the fix lands.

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

Start with the interface the skill describes
([Observing Runs](../../ah-lib/skills/agentic-development/Observing-Runs.md),
[Liveness and Failure Modes](../../ah-lib/skills/agentic-development/Liveness-And-Failure-Modes.md)).
Here, a question the report should answer and cannot is itself a finding, and so
is a command name that led you to a wrong conclusion — the `ah session branches`
versus `ah session children` confusion
([specs/CLI.md](../../specs/CLI.md#two-graphs-and-three-commands-named-branch)) is
the worked example of that bar.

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
