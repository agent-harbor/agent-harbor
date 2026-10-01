---
name: agentic-development-with-agent-harbor
description: Drive software development through Agent Harbor's CLI — isolated workspaces you can discard, sessions you prompt incrementally instead of one-shot subagents, agents running on other machines and operating systems, and push notifications instead of polling. Use when the operator asks to "use agent harbor", "use the ah CLI", "run this through agent harbor", "spawn an AH session", "work in a branch", or asks for isolated, parallel or multi-OS agent work.
---

<!-- cspell:words AHR ahr unentitled -->

## Agentic Development with Agent Harbor

Agent Harbor (`ah`) gives you capabilities your own tooling does not have:

- **Isolated workspaces** — copy-on-write branches of a repository that an agent
  can work in and that you can throw away.
- **Sessions you drive a prompt at a time**, rather than one-shot subagents you
  must brief completely up front.
- **Agents on other machines** — other architectures and operating systems, through
  an Agent Harbor server.
- **Push notifications** instead of polling, for the few events that change your
  next decision.
- **Recordings** of everything an agent did, replayable afterwards.

### The one thing to internalize first

Your own subagent tools give you a *function call*: you write the whole task up
front, wait, and get prose back. Agent Harbor gives you a *colleague with a
workspace*: you make it a place to work, start it, and then talk to it.

That difference is the reason to use `ah` at all. If you find yourself composing
one enormous prompt and waiting, you are using your own tools with extra steps.

---

## The core loop

```sh
# 1. A workspace of its own — copy-on-write, discardable, not the live checkout.
branch=$(ah branch create --name auth-refactor --working-copy cow-overlay --json | jq -r .id)

# 2. An agent in it, with no prompt. The session is live and waiting.
session=$(ah claude --branch "$branch" --role implementation --json | jq -r .session)

# 3. Talk to it. As many times as you like.
ah session prompt "$session" "Read the auth crate and summarize the token refresh path."
ah session prompt "$session" "Now write a failing test for the expiry boundary."

# 4. Learn when something happens, without polling.
ah agent monitor --session "$session"
```

### Choosing the launching command

Two forms, same behaviour:

| Form | Use when |
| ---- | -------- |
| `ah claude`, `ah codex`, `ah gemini`, `ah goose`, `ah copilot`, `ah amp`, `ah cursor` | You want a specific agent |
| `ah session new` | You do not care, or want the project's choice — it resolves the agent from the `default-agents` configuration |

Prefer `ah session new` unless the task actually needs a particular agent. It
keeps the decision with the project's configuration instead of hard-coding your
own preference into a script. `--agent TYPE[@VERSION]` overrides it explicitly.

### Why each step is the way it is

**`ah branch create` before anything.** A branch is an isolated working copy with
a filesystem-snapshot provider behind it. The agent inside it cannot damage the
live checkout, and when you are done the whole thing is reclaimed. `--working-copy`
chooses the isolation: `cow-overlay` is near-free where the provider supports it (a
snapshot costs tens of kilobytes against a working tree of hundreds of megabytes),
`worktree` works anywhere.

**Starting with no prompt is the point.** A session started without a prompt is
live and has run no turn — the same thing a person gets by typing `claude` in a
terminal with no arguments. It is a supported state, not an error path. Spawn it,
look around, then decide what to say.

**`--role` still configures it.** A session with no prompt is not an unconfigured
one. The role selects a system prompt from Agent Harbor's role registry —
`implementation`, `planning`, `research`, `reviewer`, `supervisor`, `auditor`,
configurable under `[prompts.roles.*]`. Name the role matching the work; an unknown
role fails and lists the known ones.

**You get an id; a person gets a TUI.** The same command run by a person attaches
an interactive terminal. Run by you, Agent Harbor detects this and prints the
session id, then returns, leaving your turn free. Never try to attach a TUI — you
cannot read it, and holding the foreground is how you lose an hour.

---

## Driving a session

`ah session prompt` is a conversation, so use it as one: small steps, and look at
the result before the next one.

| Want | Command |
| ---- | ------- |
| Say something | `ah session prompt <id> "…"` |
| Current state | `ah session show <id>` |
| What it did, in prose | `ah session report <id>` |
| Ordered events | `ah session timeline <id>` |
| Raw output | `ah session logs <id> --tail 50` |
| What it changed | `ah session diff <id>` |
| What it spawned | `ah session children <id>` |
| Interrupt it | `ah session stop <id>` |

Prefer `ah session report` over reading logs: the report is written for a reader,
logs are written for a debugger. Drop to `logs`, `timeline` or the recording when
the report does not answer your question.

### Do not poll

This is the mistake with the highest cost, and instinct will push you toward it. A
session that is working and a session that is wedged look identical from outside:
the process is alive, output exists, the workspace is mounted. Cheap liveness
signals report the absence of teardown, not the presence of progress — so a dead
worker looks exactly like a busy one, indefinitely.

Arm the monitor and let it tell you:

```sh
ah agent monitor --session "$session"   # streams; exits when the session is terminal
```

It delivers a deliberately narrow set of events — a session finished, a session
stopped making progress, a milestone landed, an issue was confirmed — and nothing
else. The narrowness is the feature: every event it admits is one that changes what
you do next.

If you do check on a session yourself, two rules:

- **Check progress, not presence.** Growth in consumed CPU time is progress. A
  living process is not.
- **A phase finishing is not the run finishing.** A fan-out whose children have all
  returned may still be merging or resolving conflicts. Read the status of the thing
  you are reporting on, not of the part you happened to be watching.

### Fan-out

A session can spawn sessions. Ask, rather than assuming a depth of one:

```sh
ah session children "$session" --json
ah session tree "$session" --json
```

A child reports `finished` when its work ends and `reclaimed` once its workspace is
released. Those are different facts and you will want both: the first says the
answer is ready, the second says the disk is back.

---

## Working on another machine

Executors are machines the operator has made available to you through an Agent
Harbor server — other architectures, other operating systems, larger hardware.

```sh
ah executor list --json                 # what you may use
ah executor show <id> --json            # OS, architecture, snapshot providers, entitlement
ah branch create --executor <id> --working-copy cow-overlay --json
ah session new --branch <branch> --role implementation --json
```

Match capabilities **before** provisioning. Asking for `cow-overlay` from an
executor with no suitable provider fails up front and names the unmet requirement,
which is better than discovering it when a session is half-built. And read
discovery output carefully: "no executors exist" and "you are not entitled to see
any" are different answers with opposite remedies.

Multi-OS work is the case that most clearly justifies the extra machinery: one
branch per executor, one session per branch, the same prompt to each, then compare.

---

## Seeing what a session actually did

Beyond `report` and `logs`, two durable artifacts:

**Recordings.** Every session records its terminal stream to an `.ahr` file. When a
report is unhelpful and logs are thin, the recording has what happened keystroke by
keystroke.

```sh
ah session recording <id>        # locate it
ah agent record --replay <path>  # watch it back
```

**Logs at debug level.** Set the level in the environment before launching, because
the environment is inherited by child processes whereas the `--log-level` and
`--log-dir` flags are not forwarded:

```sh
AH_LOG_LEVEL=debug AH_LOG_DIR=<dir> ah session new --branch "$branch" --json
```

Debug level is where the substrate explains itself: which provider was chosen, how
long each snapshot operation took, which queue a notification went to, why a
recipient could not be resolved. Durations appear as `duration_ms`.

---

## Cleaning up

A branch holds real disk. When the work is landed or abandoned, release it:

```sh
ah branch list --json            # what you are holding
ah branch rm <branch>            # release one
```

Sessions reach a terminal state on their own; branches do not. A long campaign that
never releases branches accumulates workspaces nobody will reclaim.

---

## Current gaps

Parts of the flow above are not implemented yet in Agent Harbor. If a command does
not exist, that is a tracked gap rather than something you have done wrong:
starting a session with no prompt as a non-interactive caller, `--branch` and
`--role` on the launching commands, `ah session new`, `ah session children` and
`tree`, the `finished` versus `reclaimed` distinction, and `ah executor list` /
`show`. In the Agent Harbor repository these are
`milestones/2026-10-01-agentic-ux-improvements.milestones.org`.

Until they land, the working path is `ah task --prompt "…"`, which requires the
whole task up front, and `ah review` for reviewer fan-out, which is the one command
that already returns immediately to an agent caller.
