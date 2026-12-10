---
name: agentic-development-with-agent-harbor
description: Drive software development through Agent Harbor's CLI — execute high-level phase workflows (research, spec, plan, implement), fork yourself into cheap isolated workspaces to handle side problems without spending your own context, run agents on other machines for cross-platform work, drive sessions a prompt at a time, and get notified instead of polling. Use when the operator asks to "use agent harbor", "use the ah CLI", "run this through agent harbor", "spawn an AH session", "work in a branch", "implement milestone M<N>", "refine spec", or asks for isolated, parallel, or cross-platform agent work.
---

## Agentic Development with Agent Harbor

This skill is the entry point for **driving Agent Harbor from outside**: you are an
agent with your own tooling, and `ah` is a system you launch work into. It holds the
core loop and the rules that are expensive to break; each topic has one page under
[`agentic-development/`](agentic-development/), listed in the [topic map](#topic-map).

If you are running _inside_ an Agent Harbor session, your role's system prompt
describes what being a session gives you. The commands that only work from inside a
session are marked as such on their pages
([forking yourself](agentic-development/Forking-And-Fan-Out.md#fork-yourself-from-inside-a-session),
[announcing a confirmed defect](agentic-development/Confirmed-Issues.md)).

### Why Agent Harbor rather than your own subagents

- **Isolation is cheap, so stop rationing it.** A workspace is a copy-on-write
  branch, about 38 KiB per snapshot rather than a full checkout. Run competing
  approaches side by side and keep experiments away from work you care about
  ([Sessions § Workspaces](agentic-development/Sessions.md#workspaces)).
- **Other machines are available.** A session can run on another OS or
  architecture the operator enrolled
  ([Remote Executors](agentic-development/Remote-Executors.md)).
- **Whole lifecycle phases are already automated.** `ah implement M3` runs the
  implementer, reviewers, supervisor and milestone gate; do not hand-roll them
  ([Phase Workflows](agentic-development/Phase-Workflows.md)).
- **A session is a colleague with a workspace, not a function call.** Talk to it in
  small steps and look at each result. If you are composing one enormous prompt
  and waiting, you are using your own subagent tool with extra steps.

### Choose your level

| Need                                                           | Reach for                                                                                                          |
| :------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------- |
| Research features, draft a spec, plan or implement a milestone | `ah research` / `ah spec` / `ah plan` / `ah implement` ([Phase Workflows](agentic-development/Phase-Workflows.md)) |
| Investigate a bug, explore code, run an ad-hoc experiment      | The core loop below ([Sessions](agentic-development/Sessions.md))                                                  |

### The core loop

```sh
# 1. A workspace of its own: copy-on-write, discardable, not the live checkout.
branch=$(ah branch create --name auth-refactor --working-copy cow-overlay --json | jq -r .branch_id)

# 2. An agent in it, with no prompt. --detach hands back coordinates in any shell;
#    --agent can be dropped once `default-agents` is configured.
session=$(ah session new --branch "$branch" --role implementation \
            --agent claude --non-interactive --detach --json | jq -r .session_id)

# 3. Watch it without polling: start this ONCE, under your harness's
#    background-stream facility, never as a foreground call you wait on.
#    Outside a session, watch the launched session (below); inside one, run
#    `ah agent notifications` with no --session -- events about your launches go to
#    your own queue. It reports defects confirmed below and the session's end,
#    not each turn: read a turn's result with `ah session report`.
ah agent notifications --session "$session"

# 4. Talk to it, as many times as you like.
ah session prompt "$session" "Read the auth crate and summarize the token refresh path."
ah session prompt "$session" "Now write a failing test for the expiry boundary."

# 5. Read what it did; when the conversation is over, stop it and release the branch.
ah session report "$session"
ah session stop "$session" && ah branch delete "$branch"
```

Why each flag is there, what an empty start requires, and the full set of
driving commands: [Sessions](agentic-development/Sessions.md). The empty start is
a local capability; a session on another machine takes its prompt up front
([Remote Executors](agentic-development/Remote-Executors.md#launching-on-an-executor)).

### Rules that cost the most when broken

1. **Do not poll.** A working session and a wedged one look identical from
   outside. Start `ah agent notifications` once, in the background, and act on what it
   delivers. Unless your first turn carries Agent Harbor's `[Agent Harbor]`
   note that it started one for you (a proxied Claude Code launch), nothing
   starts it for you. Its silence means healthy only where a
   detector exists — today `session.slow` exists only for `ah review`, so for a
   core-loop session check each turn's result yourself
   ([Notifications](agentic-development/Notifications.md)).
2. **Never hold the foreground.** Do not attach a TUI or wait on a launch; pass
   `--detach` — and with a direct launcher (`ah claude`, …) also
   `--non-interactive` or `--no-viewer`, without which a detached launch currently
   exits 0 and never runs
   ([Sessions § Choosing the launching command](agentic-development/Sessions.md#choosing-the-launching-command)).
   Holding the foreground is how an hour is lost.
3. **Read the report before the logs.** `ah session report <id>` is written for a
   reader; logs and recordings are for debugging what the report does not explain
   ([Observing Runs](agentic-development/Observing-Runs.md)).
4. **Liveness is not progress.** A pane, a process or a mounted clone survives a
   total stall; if you must check, check CPU time accumulating
   ([Liveness and Failure Modes](agentic-development/Liveness-And-Failure-Modes.md)).
5. **Ask what you spawned; do not infer it.** `ah session children` / `tree`, never
   `ah session branches` or the coordinator's stdout
   ([Forking and Fan-Out](agentic-development/Forking-And-Fan-Out.md#ask-what-you-spawned)).
6. **Clean up on the way out.** Cheap is not free; nothing releases a branch on its
   own ([Cleanup and Resources](agentic-development/Cleanup-And-Resources.md)).

### Topic map

| Page                                                                            | Governs                                                                                                                           |
| :------------------------------------------------------------------------------ | :-------------------------------------------------------------------------------------------------------------------------------- |
| [Phase Workflows](agentic-development/Phase-Workflows.md)                       | `ah research`, `ah spec`, `ah plan`, `ah implement`: what each automates, its artifacts, gate and `--loop` modes                  |
| [Sessions](agentic-development/Sessions.md)                                     | Workspaces, launching a session (empty start, `--non-interactive`, `--detach`, `--role`, launcher choice), the driving commands   |
| [Forking and Fan-Out](agentic-development/Forking-And-Fan-Out.md)               | Forking a session from outside and yourself from inside; `ah session children` / `tree` and how to read them                      |
| [Notifications](agentic-development/Notifications.md)                           | `ah agent notifications`: starting it, the event kinds, end of stream, `--since`, trust, slow threshold, answers after compaction |
| [Confirmed Issues](agentic-development/Confirmed-Issues.md)                     | `ah agent issue confirmed` / `withdrawn` / `show`, from inside a session                                                          |
| [Observing Runs](agentic-development/Observing-Runs.md)                         | `ah session report` and its signals, diverting and raising logs, `ah review` panes, recordings                                    |
| [Liveness and Failure Modes](agentic-development/Liveness-And-Failure-Modes.md) | Progress signals vs liveness, telling rate limits, credential and network faults apart                                            |
| [Remote Executors](agentic-development/Remote-Executors.md)                     | `ah executor`, capability matching, entitlement, launching remotely and its limits                                                |
| [Cleanup and Resources](agentic-development/Cleanup-And-Resources.md)           | Stopping sessions, releasing branches, reaping leftovers, the private tmux socket                                                 |
