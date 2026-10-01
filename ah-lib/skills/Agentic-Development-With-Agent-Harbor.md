---
name: agentic-development-with-agent-harbor
description: Drive software development through Agent Harbor's CLI — fork yourself into a cheap isolated workspace to handle a side problem without spending your own context on it, run agents on other machines for cross-platform work, message them across machines, drive sessions a prompt at a time, and get notified instead of polling. Use when the operator asks to "use agent harbor", "use the ah CLI", "run this through agent harbor", "spawn an AH session", "work in a branch", or asks for isolated, parallel, or cross-platform agent work.
---

<!-- cspell:words AHR ahr unentitled -->

## Agentic Development with Agent Harbor

Two capabilities here are not obvious, and they are the reason to use Agent Harbor
rather than your own tooling. Read these first; everything else is mechanics.

### 1. Forking and isolation are cheap, so use them freely

An isolated workspace in Agent Harbor is a copy-on-write filesystem branch, not a
copy of your checkout. The difference is not marginal. Measured on a real
repository with a 288 MiB working tree: **120 snapshots consumed 4.6 MiB in total**
— a mean of about 38 KiB each — and creating and destroying the branches for a
two-session run took **649 ms across eight filesystem operations.** A `git
worktree` of the same repository is a full checkout: hundreds of megabytes and
seconds of wall time, every time.

So stop rationing isolation. If a thought needs its own workspace, give it one.

**The pattern this unlocks: fork yourself to handle a side problem.**

You are working on a task and you discover a bug that is not your task. The
instinct is to fix it inline, which costs you context you needed for the real work,
or to write it down and move on, which loses the understanding you have right now.
Neither is necessary:

```sh
# Mark where you are, then fork a session off that point to deal with the bug.
# Your own session id is in $AH_SESSION_ID. Both commands print ids; add --json
# for a machine-readable form and read the id field from it.
ah session moment "$AH_SESSION_ID"

ah session branch "$AH_SESSION_ID" --moment <moment-id> \
  --message "The bug you just found in the token refresh path: fix it, add a
             regression test that fails without the fix, and commit."

# Then carry on with your actual task. You will be told when the fork is done.
```

Why this is better than both alternatives: **the fork inherits your context**, so it
already understands the bug and needs no briefing — and *you* spend none of your
remaining context on the fix. The work happens in its own CoW workspace, so it
cannot disturb what you are doing, and with notifications armed you learn when it
lands instead of checking.

Forking is also the right move before anything risky. If an experiment might ruin a
workspace you care about, run the experiment in a fork.

### 2. Other machines are available, and you can talk to them

Agent Harbor can run agents on other machines the operator has made available —
other architectures, other operating systems — and sessions can message each other
across them.

This is what makes real cross-platform work possible rather than theoretical. You
do not need a Windows machine; you need a session on one.

```sh
ah executor list --json                  # what you may use
ah branch create --executor <id>         # a workspace over there
ah session new --branch <branch>         # an agent in it

# Ask whoever runs Windows to do something, and wait for the answer.
ah agent command message os=windows \
  --message "Run the test suite and return the output" --await
```

The recipient does not have to be a session id. `os=windows` addresses whichever
machine runs that OS, and `role:<name>` addresses by role — so you can ask for a
capability rather than tracking who has it. `--await` blocks for a reply;
`--category` labels the request; `--advisory` marks it as not requiring action.

For a single session that needs to continue on a different OS rather than delegate,
there is `ah agent command switch-os`.

---

## The core loop

```sh
# 1. A workspace of its own — copy-on-write, discardable, not the live checkout.
#    With --json the id comes back as "branch_id".
branch=$(ah branch create --name auth-refactor --working-copy cow-overlay --json | jq -r .branch_id)

# 2. An agent in it, with no prompt. The session is live and waiting, and the
#    launch prints its session id.
session=$(ah session new --branch "$branch" --role implementation)

# 3. Talk to it. As many times as you like.
ah session prompt "$session" "Read the auth crate and summarize the token refresh path."
ah session prompt "$session" "Now write a failing test for the expiry boundary."

# 4. Learn when something happens, without polling.
ah agent monitor --session "$session"
```

Your own subagent tools give you a *function call*: brief it completely, wait, get
prose back. This is a *colleague with a workspace*. If you find yourself composing
one enormous prompt and waiting, you are using your own tools with extra steps.

### Choosing the launching command

| Form | Use when |
| ---- | -------- |
| `ah session new` | You do not care which agent, or want the project's choice — resolves it from the `default-agents` configuration |
| `ah claude`, `ah codex`, `ah gemini`, `ah goose`, `ah copilot`, `ah amp`, `ah cursor` | You want a specific agent |

Prefer `ah session new`, which leaves the choice with configuration instead of
hard-coding your preference into a script. `--agent TYPE[@VERSION]` overrides it.

### Why each step is the way it is

**`ah branch create` before anything.** The agent inside a branch cannot damage the
live checkout, and the whole thing is reclaimed when you are done. `--working-copy`
picks the isolation: `cow-overlay` for the costs quoted above where the provider
supports it, `worktree` as the portable fallback.

**Starting with no prompt is the point.** A session started without a prompt is live
and has run no turn — what a person gets by typing `claude` with no arguments. It is
a supported state, not an error. Spawn it, look around, then decide what to say.

**`--role` still configures it.** A session with no prompt is not an unconfigured
one. The role selects a system prompt from Agent Harbor's registry —
`implementation`, `planning`, `research`, `reviewer`, `supervisor`, `auditor`,
configurable under `[prompts.roles.*]`. An unknown role fails and lists the known
ones.

**You get an id; a person gets a TUI.** Run by a person the same command attaches an
interactive terminal. Run by you it prints the session id and returns, leaving your
turn free. Never try to attach a TUI — you cannot read it, and holding the
foreground is how you lose an hour.

---

## Driving a session

`ah session prompt` is a conversation: small steps, and look at the result before
the next one.

| Want | Command |
| ---- | ------- |
| Say something | `ah session prompt <id> "…"` |
| Current state | `ah session show <id>` |
| What it did, in prose | `ah session report <id>` |
| Ordered events | `ah session timeline <id>` |
| Raw output | `ah session logs <id> --tail 50` |
| What it changed | `ah session diff <id>` |
| What it spawned | `ah session children <id>` |
| Fork it | `ah session branch <id> --moment <m> --message "…"` |
| Mark a fork point | `ah session moment <id>` |
| Interrupt it | `ah session stop <id>` |

Prefer `ah session report` over reading logs: the report is written for a reader,
logs for a debugger. Drop to `logs`, `timeline` or the recording when the report
does not answer your question.

Note that `ah session branch` forks a *session*, while `ah branch` manages
*filesystem* branches. Same word, two different objects.

### Do not poll

This is the mistake with the highest cost, and instinct pushes you toward it. A
session that is working and one that is wedged look identical from outside: process
alive, output present, workspace mounted. Cheap liveness signals report the absence
of teardown, not the presence of progress — so a dead worker looks exactly like a
busy one, indefinitely.

Arm the monitor and let it tell you:

```sh
ah agent monitor --session "$session"   # streams; exits when the session is terminal
```

It delivers a deliberately narrow set of events — a session finished, a session
stopped progressing, a milestone landed, an issue was confirmed — and nothing else.
The narrowness is the feature: each admitted event changes what you do next. This is
also what makes the fork pattern work; you fork and forget, and the channel brings
it back.

If you do check on a session yourself:

- **Check progress, not presence.** Growth in consumed CPU time is progress. A
  living process is not.
- **A phase finishing is not the run finishing.** A fan-out whose children have all
  returned may still be merging. Read the status of the thing you are reporting on.

### Fan-out

A session can spawn sessions. Ask, rather than assuming a depth of one:

```sh
ah session children "$session" --json
ah session tree "$session" --json
```

A child reports `finished` when its work ends and `reclaimed` once its workspace is
released — the first says the answer is ready, the second says the disk is back.

---

## Seeing what a session actually did

**Recordings.** Every session records its terminal stream to an `.ahr` file. When a
report is unhelpful and logs are thin, the recording has what happened keystroke by
keystroke.

```sh
ah session recording <id>        # locate it
ah agent record --replay <path>  # watch it back
```

**Logs at debug level.** Set the level in the environment before launching, because
the environment is inherited by child processes whereas `--log-level` and
`--log-dir` are not forwarded:

```sh
AH_LOG_LEVEL=debug AH_LOG_DIR=<dir> ah session new --branch "$branch" --json
```

Debug level is where the substrate explains itself: which provider was chosen, how
long each snapshot operation took, which queue a notification went to, why a
recipient could not be resolved. Durations appear as `duration_ms`.

---

## Cleaning up

Cheap is not free. A branch holds real disk, and sessions reach a terminal state on
their own while branches do not.

```sh
ah branch list --json            # what you are holding
ah branch rm <branch>            # release one
```

A long campaign that forks freely and never releases accumulates workspaces nobody
will reclaim. Fork without hesitation; clean up on the way out.

---

## Current gaps

Parts of the flow above are not implemented yet. If a command does not exist, that
is a tracked gap rather than something you have done wrong: starting a session with
no prompt as a non-interactive caller, `--branch` and `--role` on the launching
commands, `ah session new`, `ah session children` and `tree`, the `finished` versus
`reclaimed` distinction, and `ah executor list` / `show`. In the Agent Harbor
repository these are
`milestones/2026-10-01-agentic-ux-improvements.milestones.org`.

Until they land, the working path is `ah task --prompt "…"`, which requires the
whole task up front, and `ah review` for reviewer fan-out, which is the one command
that already returns immediately to an agent caller.
