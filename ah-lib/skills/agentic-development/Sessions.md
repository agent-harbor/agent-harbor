# Sessions: Workspaces, Launching and Driving

Part of [Agentic Development with Agent Harbor](../Agentic-Development-With-Agent-Harbor.md).

This page explains each step of the skill's
[core loop](../Agentic-Development-With-Agent-Harbor.md#the-core-loop). Forking and
fan-out are in [Forking and Fan-Out](Forking-And-Fan-Out.md); releasing what you
created is in [Cleanup and Resources](Cleanup-And-Resources.md).

## Workspaces

```sh
branch=$(ah branch create --name auth-refactor --working-copy cow-overlay --json | jq -r .branch_id)
```

A workspace is a copy-on-write filesystem branch, not a copy of a checkout. Measured
against a 288 MiB working tree: **120 snapshots consumed 4.6 MiB in total** (about
38 KiB each), and creating plus destroying the branches for a two-session run took
**649 ms across eight filesystem operations.** A `git worktree` of the same
repository is a full checkout: hundreds of megabytes and seconds, every time.

So on a copy-on-write provider, do not ration concurrency for the disk's sake.
`ah branch create` reports the provider it chose and the working copy it gave you
(`provider` and `working_copy` under `--json`); a provider without copy-on-write,
such as Git, gives a `worktree` even when you asked for `cow-overlay`, and then
every branch costs a full checkout. Inference does not get cheaper either way:
sessions on accounts that share one subscription share its rate limit
([Liveness and Failure Modes](Liveness-And-Failure-Modes.md#distinguish-the-failure-modes)).
Within those limits, where you would run one subagent and serialize:

- **Try competing approaches at once** — two implementations of one change in two
  branches, compared when both finish.
- **Give each independent piece of work its own workspace**, so a failure in one
  cannot corrupt another.
- **Keep an experiment away from work you care about** — do anything that might
  ruin a workspace in a branch that is cheap to discard.

What the agent writes through its branch never reaches the live checkout, and the
default sandbox keeps it from reaching that checkout any other way; `--no-sandbox`
gives up the second half. `--working-copy` picks
the isolation: `cow-overlay` for the costs above where the provider supports it,
`worktree` as the portable fallback. `--json` returns the id as `branch_id`.

## Launching a session

```sh
session=$(ah session new --branch "$branch" --role implementation \
            --agent claude --non-interactive --detach --json | jq -r .session_id)
```

**Starting with no prompt is the point.** A session started without a prompt is
live and has run no turn — what a person gets by typing `claude` with no
arguments. It is a supported state, not an error: spawn it, look around, then
decide what to say.

**`--non-interactive` means "no terminal of mine is attached"**, not "one turn and
done". With no prompt, the session it produces is a conversation, not a single turn.

**`--detach` gives your turn back in any shell.** Without it the launch returns
only in a shell Agent Harbor marked as an agent's (`IN_AGENT_SHELL`), and nothing
marks a shell Agent Harbor did not launch. Measured: without `--detach`, the launch
in an unmarked shell printed no session id and still held the foreground 45 seconds
later. `--no-detach` blocks whatever the shell. With `--json`, a detached launch
prints `detached`, `session_id` and `follow_up` (the `logs`, `prompt` and `stop`
commands).

**You get an id; a person gets a TUI.** Run by a person, the same command attaches
an interactive terminal. Never try to attach one — you cannot read it, and holding
the foreground is how you lose an hour.

**`--role` configures a session even with no prompt.** It selects a system prompt
from the registry — `implementation`, `planning`, `research`, `reviewer`,
`supervisor`, `auditor`, configurable under `[prompts.roles.*]`. An unknown role is
refused with the known ones listed. Where the agent's own CLI carries a system
prompt, the role travels there at launch.

**An empty start is refused** for an agent with no ACP flavour (the flavoured ones
are `codex`, `claude`, `opencode`, `goose`, `grok`), with `--cloud`, with
`--no-monitoring` (no prompt channel), and on a remote target
([Remote Executors](Remote-Executors.md#launching-on-an-executor)).

**Current behaviour, under an open defect:** an empty start launches the agent's
ACP bridge (for `claude`, the `claude-code-acp` bridge, which falls back to its own
bundled default model when you ask for none; a model you ask for is set or the launch
fails) rather than the agent's native CLI, because `ah session prompt` is today
delivered over the ACP session's reverse channel. The bridge has no system-prompt
flag, so the role arrives once, prepended to your first prompt: your first prompt
is longer than you wrote it, your second is not. This is recorded as a defect, not
the design — the intended behaviour is to launch the native agent once native
prompt delivery works (Agent Harbor issue
`2026-10-12-an-empty-start-is-specified-as-an-acp-launch-which-contradicts-unified-delivery`).
If a turn fails on a model the bridge chose because you asked for none, that is this
defect.

### Choosing the launching command

| Form                                                                                  | Use when                                                                                                   |
| ------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| `ah session new`                                                                      | Default. Resolves the agent from the `default-agents` configuration; `--agent TYPE[@VERSION]` overrides it |
| `ah claude`, `ah codex`, `ah gemini`, `ah goose`, `ah copilot`, `ah amp`, `ah cursor` | You need one specific agent's launcher                                                                     |

Prefer `ah session new`: it leaves the agent choice with configuration instead of
hard-coding your preference into a script.

Direct launchers used to carry three defects, now fixed:

- `ah <agent> --detach` without `--non-interactive` or `--no-viewer` used to die
  setting up a terminal. A launch with no terminal now records headless
  (issue `2026-10-12-a-detached-launch-without-no-viewer-dies-setting-up-a-terminal-it-cannot-have`,
  fixed in `e13746a5d0`).
- An interactive CLI-launched session could not be prompted, attached or viewed.
  These now reach it through the per-user daemon
  (issue `2026-10-12-a-cli-launched-interactive-session-cannot-be-prompted`,
  fixed in `1b11fd05ba`).
- Its logs and terminal stream (`ah session logs`, `view`, the terminal SSE) were
  empty. The recorder now streams them to the daemon
  ([Observing Runs § Logs](Observing-Runs.md#logs)).

## Driving a session

`ah session prompt` is a conversation: small steps, and look at the result before
the next one.

| Want                  | Command                                                                                                                       |
| --------------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| Say something         | `ah session prompt <id> "…"`                                                                                                  |
| Current state         | `ah session show <id>`                                                                                                        |
| What it did, in prose | `ah session report <id>`                                                                                                      |
| Ordered events        | `ah session timeline <id>`                                                                                                    |
| Raw output            | `ah session logs <id> --tail 50` (empty for CLI-launched sessions today; see [Observing Runs § Logs](Observing-Runs.md#logs)) |
| What it changed       | `ah session diff <id>`                                                                                                        |
| What it spawned       | `ah session children <id>`                                                                                                    |
| Fork it               | [Forking and Fan-Out](Forking-And-Fan-Out.md)                                                                                 |
| Interrupt it          | `ah session stop <id>`                                                                                                        |

`<id>` may be a unique prefix, such as the eight characters the WebUI shows, or
`<short-parent>.<reviewer>` for a child; an ambiguous prefix fails and lists the
candidates ([session id prefixes](../../../specs/CLI/session.md#session-id-prefixes)).

Prefer `ah session report` over logs: the report is written for a reader, logs for
a debugger ([Observing Runs](Observing-Runs.md)).

**The monitor reports a session's end, not a turn.** `ah agent monitor --session
<id>` ends when the session does; nothing detects a launched session going slow
([Notifications § What it gives you](Notifications.md#what-it-gives-you)). A
conversation started empty does not end after a turn; it waits for its next
prompt, so read each turn's result yourself with `ah session report`, `show` or
`timeline`. Whether a failed turn is reported depends on how the session was
launched ([Notifications § When a failed turn is
reported](Notifications.md#when-a-failed-turn-is-reported)); where it is not,
`ah session report <id> --artifacts` names the detached log that holds the reason.

**Three commands are named `branch`, acting on three objects.** `ah session branch`
forks a _session_, `ah session branches` lists the forks already taken from a
session (the branch DAG), and `ah branch` manages _filesystem_ branches. None of
them answers "what did this session spawn?" — that is `ah session children`, which
reads the session DAG.
