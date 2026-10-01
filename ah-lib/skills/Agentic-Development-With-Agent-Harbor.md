---
name: agentic-development-with-agent-harbor
description: Drive software development through Agent Harbor's CLI — isolated workspaces, sessions you prompt incrementally, remote executors, push notifications instead of polling. Use when the operator asks you to "use agent harbor", "use the ah CLI", "run this through agent harbor", "spawn an AH session", "work in a branch", or asks for parallel/isolated/multi-OS agent work. Also carries the obligations that come with using it: file sub-par agentic UX as issues, and replicate confirmed issues as minimized integration tests.
---

<!-- cspell:words AHR ahr cow bwrap zfs devcontainer unentitled -->

## Agentic Development with Agent Harbor

Agent Harbor (`ah`) gives you capabilities your own tooling does not have:
**isolated workspaces** you can throw away, **sessions you drive a prompt at a
time** instead of one-shot subagents, **executors on other machines and operating
systems**, **push notifications** instead of polling, and **recordings** of
everything an agent did.

This skill is how to use those well, and what to do when they disappoint you.

### The one thing to internalize first

Your own subagent tools give you a *function call*: you write the whole task up
front, wait, and get prose back. Agent Harbor gives you a *colleague with a
workspace*: you make it a place to work, start it, and then talk to it.

That difference is the reason to use `ah` at all. If you find yourself composing
one enormous prompt and waiting, you are using your own tools with extra steps.

---

## The core loop

Four commands. Learn these and you can do most things.

```sh
# 1. A workspace of its own — copy-on-write, discardable, not your checkout.
branch=$(ah branch create --name auth-refactor --working-copy cow-overlay --json | jq -r .id)

# 2. A session in it, with no prompt. It is live and waiting.
session=$(ah session create --branch "$branch" --role implementation --json | jq -r .id)

# 3. Talk to it. As many times as you like.
ah session prompt "$session" "Read crates/ah-auth and summarize the token refresh path."
ah session prompt "$session" "Now write a failing test for the expiry-boundary case."

# 4. Learn when something happens, without polling.
ah agent monitor --session "$session"
```

### Why each step is the way it is

**`ah branch create` before anything.** A branch is an isolated working copy with
a filesystem-snapshot provider behind it. The agent inside it cannot corrupt your
checkout, and when you are done the whole thing is reclaimed. `--working-copy`
chooses the isolation: `cow-overlay` is near-free on ZFS (a snapshot costs tens of
kilobytes against a working tree of hundreds of megabytes), `worktree` works
anywhere.

**An empty session is the point.** `ah session create` without a prompt gives you
a live session that has run no turn. This is the same thing you get by typing
`claude` in a terminal with no arguments, and it is deliberately not an error. You
spawn it, look around, and then decide what to say.

**`--role` still configures it.** An empty session is not an unconfigured one. The
role selects a system prompt from the registry in `ah-lib/roles/`
(`implementation`, `planning`, `research`, `reviewer`, `supervisor`, `auditor`),
configurable under `[prompts.roles.*]`. Name the role that matches the work; an
unknown role fails and lists the known ones.

**You get an id; a human gets a TUI.** The same command run by a person attaches an
interactive terminal. Run by you — Agent Harbor detects this and does not ask —
it prints the session id and returns immediately, leaving your turn free. Never
try to attach a TUI; you cannot read it, and holding the foreground is how you
lose an hour.

---

## Driving a session well

`ah session prompt` is a conversation, so use it as one.

| Want | Command |
| ---- | ------- |
| Say something | `ah session prompt <id> "…"` |
| Current state | `ah session show <id>` |
| What it did, in prose | `ah session report <id>` |
| Ordered events | `ah session timeline <id>` |
| Its output so far | `ah session logs <id> --tail 50` |
| What it changed | `ah session diff <id>` |
| What it spawned | `ah session children <id>` |
| Stop it | `ah session stop <id>` |

Prefer `ah session report` over reading logs. The report is written for a reader;
logs are written for a debugger. Reach for `logs`, `timeline` and the recording
when the report does not answer your question — and when that happens, that is a
finding worth filing (see below).

### Do not poll

This is the mistake with the highest cost, and it is the one you will reach for by
instinct. A session that is working and a session that is wedged look identical
from outside: the process is alive, the pane has output, the clone is mounted. In
this project's own history a nine-reviewer run produced nothing after its first
minute and was left running for **thirteen hours and fifty minutes**, because
every cheap signal looked healthy.

So: arm `ah agent monitor` and let it tell you. It delivers a deliberately narrow
set of events — a session finished, a session stopped making progress, a milestone
landed, an issue was confirmed — and nothing else. The narrowness is the feature.

```sh
ah agent monitor --session "$session"   # streams; exits when the session is terminal
```

If you must check on something yourself, check **progress**, not **presence**.
Growth in consumed CPU time is progress. A living process is not.

### Fan-out

A session can spawn sessions. Ask, rather than assuming depth of one:

```sh
ah session children "$session" --json       # direct children
ah session tree "$session" --json           # the whole chain
```

A child reports `finished` when its work ends, and `reclaimed` only once its
workspace is released. Those are different facts and you will want both: the first
says the answer is ready, the second says the disk is back.

---

## Working on another machine

Executors are machines the operator has made available to you through an Agent
Harbor server — other architectures, other operating systems, bigger hardware.

```sh
ah executor list --json                     # what you may use
ah executor show <id> --json                # OS, arch, snapshot providers, entitlement
ah branch create --executor <id> --working-copy cow-overlay --json
```

Match capabilities **before** you provision. Requesting `cow-overlay` from an
executor with no ZFS provider fails up front and names the unmet requirement; that
is better than discovering it when a session is already half-built. And read the
discovery output carefully: "no executors exist" and "you are not entitled to see
any" are different answers with opposite remedies.

Multi-OS work is the case that justifies the complexity. One branch per executor,
one session per branch, the same prompt to each, and then compare.

---

## Debugging your own sessions

When a session misbehaves, the evidence is already on disk.

**Logs.** Set the level before launching; the environment is inherited by children,
whereas `--log-level` and `--log-dir` flags are *not* forwarded to child
processes.

```sh
AH_LOG_LEVEL=debug AH_LOG_DIR=~/.cache/ah-logs/run-1 ah session create …
```

Debug level is where the substrate explains itself: which provider was chosen, how
long each snapshot operation took, which queue a notification went to, why a
recipient could not be resolved. Durations are logged as `duration_ms`.

**Recordings.** Every session records its terminal stream to an `.ahr` file. When
a report is unhelpful and the logs are thin, the recording has what actually
happened, keystroke by keystroke.

```sh
ah session recording <id>        # locate it
ah agent record --replay <path>  # watch it back
```

**Instrumented local builds.** In this repository every command needs the dev
shell, so prefix with `direnv exec .` or `cargo` is simply missing:

```sh
direnv exec . cargo build -p ah-cli
direnv exec . cargo test -p ah-cli <test_name>
```

Do not run two cargo builds against the shared target directory at once; this
repository's `.envrc` exports `CARGO_TARGET_DIR`, so your own override is
silently replaced and concurrent builds corrupt test binaries.

**The snapshots daemon.** ZFS and other providers are served by a daemon. If
branch creation fails with a provider error, check that it is running and that
your checkout can reach its socket (`AH_FS_SNAPSHOTS_DAEMON_SOCKET`) before
suspecting the provider.

---

## What you owe in return

Using Agent Harbor agentically is still new, and **you will find problems.** That
is expected, and surfacing them is part of the job rather than a distraction from
it.

### File every sub-par experience as an issue

The bar is lower than "a crash". **Any situation in which you ended up confused is
a UX defect**, of the same kind as a wrong answer. If output was literally accurate
and you still drew a confident wrong conclusion from it, that is a defect. If you
could not tell a slow session from a stuck one, if a command's name suggested a
thing it does not do, if you had to read source code to find out what a flag
means — file it.

Follow the project's issue convention (`ah-lib/guides/Recording-Issues.md`). Two
rules carry most of the weight:

1. **Ground the expectation in the specs.** Quote the passage that the behaviour
   contradicts, and quote it *verbatim*. Do not invent a section heading to cite —
   if the passage you need is body text, quote the body text and say so. If no
   spec covers the case, say the spec is incomplete and argue why it should cover
   it; that is a legitimate issue, and it is honest.
2. **Report what you measured, not what you inferred.** Commands run, output
   received, ids and shas. An issue whose evidence is a guess wastes the next
   reader's time establishing that the guess was wrong.

Before filing, check that the mechanism really is broken. Two things that look
like defects and are not: a monitor exiting when a session reaches a terminal
status (that is correct, it has nothing left to report), and a slow-detector that
has not fired yet at a threshold boundary (wait one poll interval).

### Replicate confirmed issues as minimized integration tests

A confirmed issue becomes a test before it becomes a fix. Minimize it: the
smallest integration test that fails for the stated reason, exercising the real
path rather than a mock of it.

Then **prove the test works** by reverting the fix and watching it fail. This is
not ceremony. In one campaign in this repository two separate fixes shipped with
tests that passed without exercising what they claimed, and both were caught only
by this step. A test you have not seen fail is a test you do not know the meaning
of.

Hold the same line on everything downstream:

- Never weaken an assertion to make a suite green. If a test now fails, either the
  behaviour regressed or the test was wrong — decide which, and say so.
- A test run you cannot see the summary line of has not passed. An exit code from
  a pipeline whose filter matched nothing is not a result.
- Fix the cause. A confirmed issue whose remedy is "the caller should pass the
  flag" is usually a defect in what the default means.

---

## Antipatterns, learned the hard way

Each of these was measured in real sessions in this repository.

**`pgrep -f <pattern>` matches the shell that is running it.** You will report a
dead process as alive. Capture `$!` and use `ps -p`, bracket a character
(`HEAD~[3]`), or better, read the product's own log line.

**`/proc/<pid>/io` on a dead pid reads as zero activity**, which looks exactly like
a wedged process. Confirm the pid exists first.

**A phase finishing is not the run finishing.** A review run whose reviewers have
all passed may still be resolving a merge conflict. Read the *run's* status, not
the phase you were watching, before reporting completion.

**`cd <dir> && <destructive command>`** runs the destructive command in the wrong
directory when `cd` fails. Use `cd <dir> || exit 1`, or pass the directory to the
tool (`git -C <dir>`).

**`git add <directory>`** sweeps up other agents' concurrent edits. Stage explicit
paths.

**Absence of evidence is not evidence.** "No output" means the detector did not
fire, which may be because nothing happened, because you did not configure it, or
because it is broken. Distinguish those before concluding.

---

## Current gaps

These are known and already tracked in
`milestones/2026-10-01-agentic-ux-improvements.milestones.org`. If a command below
does not exist yet, that is this campaign and **not** a new issue — do not file it
again. Anything *else* that disappoints you is fair game.

| Not yet implemented | Milestone |
| ------------------- | --------- |
| Parentage recorded for `ah-lib` fan-outs | M1 |
| `ah session children` / `tree` | M2 |
| `finished` vs `reclaimed` statuses | M3 |
| One shared detach helper across launching commands | M4 |
| `issue.confirmed` notifications | M6 |
| Empty session in an existing branch, `--role`, agent-vs-TUI split | M8 |
| `ah executor list` / `show`, executor targets | M9 |

Until M8 lands, the closest working flow is `ah task --prompt …`, which requires
the whole task up front, and `ah review` for reviewer fan-out, which is the one
command that already detaches for an agent caller.
