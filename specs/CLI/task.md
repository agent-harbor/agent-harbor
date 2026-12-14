# AH CLI: Tasks and Scheduled Tasks

[← Back to CLI Overview](README.md)

---

## 2) Tasks

The M18 REST CLI model is task-contained: a task owns one or more sessions, and
session/branch/snapshot operations are addressed by stable server IDs returned
from `POST /api/v1/tasks` or later list/show commands. The CLI does not infer a
remote REST session from a local branch name.

All REST-backed commands accept `--remote-server <URL>` or use the configured
remote server/base URL. `--json` is a global flag and returns the server payload
with stable field names.

One qualification, for `ah task create` only: when the invocation **detaches**
there is no server payload yet to return, because the work has been handed to a
child and this process is about to exit. `--json` then returns the detached
launch's coordinate payload —
[Auto-Daemonization.md](../Auto-Daemonization.md) § "The same coordinates for a
machine caller" declares its shape — whose `session_id` is the id every
follow-up command takes. It is never prose: a caller that asked for a machine
payload gets one on both branches.

### ah task create

```text
ah task create [OPTIONS] [BRANCH_NAME]
              [--execution <auto|local|server>] [--remote-server <URL>]
```

Local task creation preserves the existing repository/task-file workflow.

#### Where the task runs

`ah task create` either launches the task through this machine's local task
manager or submits it to the Agent Harbor REST server (`POST /api/v1/tasks`).
**The decision is made from what the caller said — flags, environment,
configuration — and never from the prompt text.**

- `--remote-server <URL>` (or `AH_REMOTE_SERVER` / `AH_REST_BASE_URL`, or the
  `remote-server` configuration key, which
  [Configuration.md](../Configuration.md) defines as the local-vs-remote switch)
  **names a server**. A named server is used for **any** prompt.
- `--execution auto` (the default) resolves to `server` when a server is named
  and to `local` when none is. **Local is the documented default for a plain
  `ah task create` on a machine with no configured server.**
- `--execution server` submits to the REST API even when no server is named; the
  local REST server is started or reused in that case. This is the form
  long-horizon campaign loops use (see
  `docs/contributors/how-to-run-issue-fixing-dogfooding-campaign-loops.md`).
- `--execution local` forces the local task manager, overriding a server named
  by environment or configuration. Combining it with an explicit
  `--remote-server <URL>` on the same command line is a **contradiction and is
  refused** — the CLI does not pick one silently.
- A named server that cannot be reached **fails the command**. There is no
  fall back to local execution: a caller who named a server and got a local run
  would have been told nothing went wrong.
- `--dry-run` prints the resolved route under `## Execution Route` before any
  mutation.

History: before M29 this routing was performed by a lowercase substring match of
the prompt against about seven phrases (`"dogfooding campaign"`, `"fix all
failing tests"`, `"repeated focused passes"`, …). Any other prompt ran locally
and `--remote-server` was silently ignored. That heuristic has been removed
rather than extended.

#### The task branch

`BRANCH_NAME` names the branch the task's work is **delivered on**. It is the
name the caller will look for afterwards, and the name `--push-to-remote`
publishes.

Internally a task's agent works on a session branch named after the session id,
allocated by [`ah branch create --task-id`](snapshot.md#ah-branch). That name is an
implementation detail: callers are not expected to discover it, and it is not
the contract.

Invariants:

- `BRANCH_NAME` **exists and contains the task's work** once the task reaches a
  terminal state. A caller who named a branch and later finds only task
  metadata on it has been told nothing went wrong while receiving nothing.
- `--push-to-remote` publishes `BRANCH_NAME` **only after** it carries the
  work. Publishing at creation time, before the agent has run, publishes an
  empty branch and is a defect rather than a race.
- Advancing `BRANCH_NAME` onto the session branch is a **fast-forward**. If it
  cannot fast-forward, the command reports the divergence rather than merging
  or force-updating: the caller's branch is never silently rewritten.
- Omitting `BRANCH_NAME` is supported; the session branch is then the only
  branch and no delivery step is implied.

> **Status — unimplemented, and the gap is load-bearing.** As of 2026-09
> nothing advances `BRANCH_NAME` onto the session branch, and the push path
> runs at _create_ time, before the agent starts. Two resolutions are open, and
> the choice spans the CLI, the daemon and the REST surface:
>
> 1. **Delivery-on-completion** (proposed): the session's terminal transition
>    fast-forwards `BRANCH_NAME`, and push moves to that point. This matches
>    what a caller typing a branch name expects and keeps one contract for both
>    local and remote execution.
> 2. **Session branch is the contract**: `BRANCH_NAME` becomes a base selector
>    only, the session branch is surfaced in the CLI output and the REST
>    payload, and `--push-to-remote` publishes that instead. Honest, but it
>    makes the caller learn a name they did not choose.
>
> Until this is settled, `--push-to-remote` is unreliable for `ah task create`.

#### Workspace allocation

Creating a task allocates **exactly one** workspace.

Determining _which_ provider and working-copy mode a task will use is a
**query**, answered from capability detection. It must not allocate: no
worktree, no snapshot, no mount, no daemon start, and no mutation of process
environment. Planning that allocates is indistinguishable from a leak, because
the caller holds no handle with which to release what it never asked for.

This follows the resource discipline in
[Task-Resource-Management](../../milestones/Task-Resource-Management.milestones.org): a durable
cleanup obligation is recorded **before** a resource is allocated. A resource
allocated by a planning step has no obligation recorded against it and is
therefore impossible to reclaim by construction.

`--fs-snapshots disable` resolves to in-place mode and keeps the caller's own
working copy — the single case in which no workspace is allocated at all.

### ah ssh / ah winrm (SSH Remote Sessions)

```text
ah ssh <user@host[:port]> \
       [--key <PATH> | --password | --agent-auth] \
       [--os <linux|macos|windows>] \
       [--workdir <PATH>] \
       [--agentharborfs | --sandbox[=<PROFILE>] | --sandbox-profile <PROFILE>] \
       [--starting-point <MODE|ID> | --from-snapshot <ID>] \
       --agent <AGENT> -- "<TASK>"

ah winrm <user@host> …            # Windows targets (WinRM transport)
ah task --remote <user@host> …    # retained alias for `ah ssh`
```

`ah ssh user@host[:port]` is the **primary remote entry point**. It runs the
agent **locally** while its filesystem operations and launched commands execute
on a **remote** Linux/macOS host reached over SSH. The remote host is the source
of truth for both files and process execution; the local machine contributes
only the agent process and the two interpose shims.

`ah winrm user@host` is the Windows/WinRM sibling. It shares the session model
and the mode knobs below, but the WinRM transport is currently **scaffolded
only**: it parses and resolves the target, and returns a documented
not-yet-implemented error when a session is opened. Full Windows execution lands
in M6.

**Default mode: in-place, no sandbox.** File ops and commands apply directly to
the remote's real filesystem under `--workdir` (default: the remote login
directory). No overlay, no workspace population.

| Flag                                                                   | Meaning                                                                                                                                                                                                                                                                               |
| ---------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `<user@host[:port]>`                                                   | Remote target (positional). Port defaults to 22.                                                                                                                                                                                                                                      |
| `--key <PATH>`                                                         | Authenticate with the given SSH private key (maps to `AuthMethod::KeyFile`).                                                                                                                                                                                                          |
| `--password`                                                           | Authenticate with a password read from the `AH_REMOTE_PASSWORD` env var (never from argv).                                                                                                                                                                                            |
| `--agent-auth`                                                         | Authenticate via the running SSH agent (`SSH_AUTH_SOCK`).                                                                                                                                                                                                                             |
| `--os <OS>`                                                            | Remote OS hint (`linux`/`macos`/`windows`); probed when omitted.                                                                                                                                                                                                                      |
| `--workdir <PATH>`                                                     | Remote working directory the session operates in (in-place root / overlay root).                                                                                                                                                                                                      |
| `--agentharborfs`                                                      | Mode knob: select the AgentHarborFS overlay backend (copy-on-write + snapshots) instead of in-place.                                                                                                                                                                                  |
| `--sandbox[=<PROFILE>]`, `--sandbox-profile <PROFILE>`, `--no-sandbox` | The shared [sandbox selection and override flags](sandbox.md#sandbox-profile-selection-and-shared-flags): the spec the session's agent runs under. An explicit selection is also the mode knob that selects the sandboxed backend (overlay + named platform profile). See note below. |
| `--starting-point <MODE or ID>`                                        | Managed starting-point selector. Rejected in in-place mode; explicitly deferred in remote AgentHarborFS/sandbox mode.                                                                                                                                                                 |
| `--from-snapshot <ID>`                                                 | Managed snapshot selector. Same remote boundary behavior as `--starting-point`.                                                                                                                                                                                                       |

**Mode knobs (off by default).** `--agentharborfs` runs the remote daemon with the
AgentHarborFS overlay; an explicit sandbox selection (`--sandbox[=<profile>]`,
`--sandbox-profile <profile>`) selects the sandboxed backend. The two are
mutually exclusive. The selection and override flags also give the session's
agent its spec, as they do for `ah task create`; with no selection it is the
built-in `disabled` profile, so the agent runs unsandboxed like the in-place
session (the one exception to the commands' `local` default,
[sandbox.md](sandbox.md#sandbox-profile-selection-and-shared-flags)), and a bare
`--sandbox` gives it `local`. An explicit
selection runs the remote agent in the overlay backend, confined by the named
platform sandbox profile. An explicit sandbox request fails closed: when the
remote cannot apply the profile (an unknown profile, a platform without that
sandbox, a daemon that does not support it), the launch is refused before the
agent starts, with an error naming the profile and the reason, and the session's
recorded mode is `sandbox` only when the profile is in force.
_Approved 2026-12-01 by ZK (which profile an ah ssh / ah winrm session selects by default: disabled, as SSH-Remote-Sessions §1.3 says, or local like the other commands?)._

**Starting-point boundaries.** Remote project sessions are not generic SSH/WinRM
administration commands, and default in-place mode is not a managed dirty
starting point. With no selector, in-place mode means "use the existing remote
workdir." Supplying `--starting-point auto|clean|dirty|ID` or `--from-snapshot
ID` in in-place mode is rejected with a typed error. In remote `--agentharborfs` or
`--sandbox` mode, omitting a selector is accepted and recorded as an overlay
session with no managed starting point; explicit selectors are currently
deferred with a typed unsupported error that tells the user to omit the selector
or use local/VM/devcontainer managed starting points until remote AgentHarborFS
provider support is wired.

### ah task --remote (alias)

`ah task --remote <user@host[:port]>` is retained as an **alias** for `ah ssh`:
it resolves to the same remote config (transport, host/auth, and the same
**in-place** default backend). Absent `--remote`, `ah task` behaves exactly as
before (local execution).

```text
ah task --remote <user@host[:port]> \
        [--remote-key <PATH> | --remote-password | --remote-agent] \
        [--remote-os <linux|macos|windows>] \
        [--remote-workdir <PATH>] \
        [--starting-point <MODE|ID> | --from-snapshot <ID>] \
        --agent <AGENT> --prompt "<TASK>"
```

| Flag                          | Meaning                                                                                    |
| ----------------------------- | ------------------------------------------------------------------------------------------ |
| `--remote <user@host[:port]>` | Remote SSH target. Switches the session into remote mode. Port defaults to 22.             |
| `--remote-key <PATH>`         | Authenticate with the given SSH private key (maps to `AuthMethod::KeyFile`).               |
| `--remote-password`           | Authenticate with a password read from the `AH_REMOTE_PASSWORD` env var (never from argv). |
| `--remote-agent`              | Authenticate via the running SSH agent (`SSH_AUTH_SOCK`).                                  |
| `--remote-os <OS>`            | Remote OS hint (`linux`/`macos`/`windows`); probed when omitted.                           |
| `--remote-workdir <PATH>`     | Remote working directory to root the session in.                                           |

Auth precedence (both `ah ssh` and `ah task --remote`): an explicit auth flag
wins; otherwise the `[remote]` config default; otherwise a key file if one is
available; otherwise the SSH agent.

Config-schema defaults (mirroring the flags) live under `[remote]` for
non-interactive use:

```toml
[remote]
target = "user@host:22"   # default --remote
key = "~/.ssh/id_ed25519"  # default --remote-key
auth = "key"               # key | password | agent
os = "linux"               # default --remote-os
workdir = "/home/user/work" # default --remote-workdir
```

Everything downstream of launch — branch creation, recording (`.ahr`), the
session socket, the dashboard TUI, `ah show-sandbox-execution`, and ACP followers
— is unchanged. See the how-to in
[`docs/guides/remote-sessions.md`](../../docs/guides/remote-sessions.md) and the
design in [`SSH-Remote-Sessions.md`](../SSH-Remote-Sessions.md).

### ah task get/sessions

```text
ah task get [TASK_ID] [--remote-server <URL>]
ah task sessions <TASK_ID> [--remote-server <URL>]
```

With `TASK_ID`, `get` calls `GET /api/v1/tasks/{id}`. Without a task ID, it
retains the legacy local prompt/workflow rendering behavior. `sessions` lists
the session DAG contained by a task.

### ah task pause/resume/stop/cancel/diff

```text
ah task pause <TASK_ID> [--reason <TEXT>] [--remote-server <URL>]
ah task resume <TASK_ID> [--message <TEXT>] [--remote-server <URL>]
ah task stop <TASK_ID> [--remote-server <URL>]
ah task cancel <TASK_ID> [--remote-server <URL>]
ah task diff <TASK_ID> [--remote-server <URL>]
```

Lifecycle commands fan out through the REST task endpoints and return affected,
skipped, and failed sessions. `diff` is supported only for the deprecated
task-level diff endpoint; prefer `ah snapshot diff`, `ah branch diff`, or
`ah session diff`.

## 2.1) Scheduled Tasks

Scheduled Tasks are regular Agent Harbor tasks whose execution is triggered
automatically on a schedule (cron expression, interval, or RRULE
subset). Every option that controls **how** a task runs is reusable from
`ah task create`; the scheduling layer adds the trigger.

See [Scheduled-Tasks.md](../Scheduled-Tasks.md) for the full semantics
(timezone handling, jitter, concurrency policy, misfire policy, history
retention) and the run-history data model.

### ah task create --schedule

```text
ah task create --schedule <SPEC> [SCHEDULING_OPTIONS] [TASK_OPTIONS] [BRANCH_NAME]
```

When `--schedule` is provided, `ah task create` creates a **Scheduled Task** record
(POST `/api/v1/scheduled-tasks`) rather than launching a one-off task. All
other `ah task` flags (prompt, agent, sandbox profile, workspace, fleet,
delivery, etc.) carry over to the stored `task_spec` and are reused on each
scheduled run.

**SCHEDULING OPTIONS** (S.8 ships the underscored aliases first; the
short forms are reserved for parity with the spec and will become
aliases in a future revision):

| Flag                              | Description                                                                                                                | Default             |
| --------------------------------- | -------------------------------------------------------------------------------------------------------------------------- | ------------------- |
| `--schedule <SPEC>`               | Schedule spec: cron, `every:<SECS>` interval, or `rrule:<RULE>` form. See examples below.                                  | (required)          |
| `--schedule-timezone <IANA>`      | IANA timezone (e.g. `Europe/Berlin`). Applies to cron and RRULE schedules.                                                 | `UTC`               |
| `--schedule-jitter <SECS>`        | Random offset added to each computed fire time. Deterministic per (task, base-time) pair.                                  | `0`                 |
| `--schedule-concurrency <POLICY>` | Concurrency policy: `allow` (default), `forbid`, or `replace`.                                                             | `allow`             |
| `--schedule-misfire <POLICY>`     | Misfire policy: `runonce` (default) or `runall:<WINDOW_SECS>`.                                                             | `runonce`           |
| `--schedule-timeout-secs <SECS>`  | Per-task timeout (S.8): the Runner cancels in-flight runs that exceed this and records `Failed(reason="Timeout")`.         | unset (no timeout)  |
| `--schedule-notify-on-failure`    | Emit a `ScheduledTaskFailed` Notification Routing notification on terminal Failed transitions (S.8).                       | off                 |
| `--schedule-name <NAME>`          | Scheduled task display name; the host enforces uniqueness within the tenant. Defaults to the positional `BRANCH` argument. | derived from BRANCH |

**SPEC syntax** (the `<SPEC>` is classified by its prefix):

- **Cron** (5-field POSIX, no prefix): `"0 * * * *"`, `"15 9 * * 1-5"`,
  `"@daily"`, `"@hourly"`.
- **Interval** (`every:<SECS>`): `"every:7200"`, `"every:1800"`.
- **RRULE** (`rrule:<RULE>`, RFC 5545 subset): `"rrule:FREQ=WEEKLY;BYDAY=MO"`,
  `"rrule:FREQ=MONTHLY;BYDAY=1MO;BYHOUR=9"`.

Planned, not yet accepted on the command line: ISO 8601 durations
(`"PT2H"`), a bare RRULE without the `rrule:` prefix (today it is read as
a cron expression), and natural-language hints (`"every
weekday at 9am"`; the `manager.scheduled_task.parse_natural` tool
implements the translation). The short flag forms `--timezone`, `--jitter`,
`--concurrency` and `--name` are reserved likewise.

**Examples**:

```bash
# Hourly review of the repository's open pull requests
$ ah task create --schedule "0 * * * *" \
    --prompt "Review the pull requests opened in the last hour and comment per AGENTS.md" \
    --schedule-name pr-review-hourly

# Daily summary at 9am Berlin time
$ ah task create --schedule "0 9 * * *" --schedule-timezone "Europe/Berlin" \
    --prompt "Summarize yesterday's product news from the configured RSS feeds and post a Markdown digest." \
    --agent claude --model sonnet \
    --schedule-name daily-news-summary-berlin

# Periodic competitor site visit, every 2 hours with 5-minute jitter
$ ah task create --schedule "every:7200" --schedule-jitter 300 \
    --prompt "Visit the configured competitor URLs; surface relevant headlines for the operator's review queue." \
    --agent claude \
    --schedule-concurrency replace \
    --schedule-name competitor-headlines-2h

# Weekly Monday morning report (RRULE)
$ ah task create --schedule "rrule:FREQ=WEEKLY;BYDAY=MO;BYHOUR=9" --schedule-timezone "Europe/London" \
    --prompt "Generate the weekly engineering status report." \
    --schedule-name weekly-status-monday
```

A `delegated_agent_inbound` target has no `ah task create` flag; it is
created over REST (`POST /api/v1/scheduled-tasks`) or by the manager agent.

### ah scheduled-task

```text
ah scheduled-task list   [--workspace <NAME>] [--paused <BOOL>] [--include-disabled] [--remote-server <URL>]
ah scheduled-task show   <ID> [--remote-server <URL>]
ah scheduled-task pause  <ID> [--remote-server <URL>]
ah scheduled-task resume <ID> [--remote-server <URL>]
ah scheduled-task trigger <ID> [--override-prompt <TEXT>] [--remote-server <URL>]
ah scheduled-task delete <ID> [--remote-server <URL>]
ah scheduled-task runs   <ID> [--state <STATE>] [--since <TS>] [--limit <N>] [--remote-server <URL>]
ah scheduled-task cancel-run <ID> <RUN_ID> [--remote-server <URL>]
```

- `list` / `show` mirror the REST `GET /api/v1/scheduled-tasks` and
  `GET /api/v1/scheduled-tasks/{id}` shapes. `show` includes the next 5
  computed fire times in the configured timezone.
- `pause` / `resume` toggle the row's `paused` flag. Resuming does NOT
  catch up fires missed while paused (catch-up only applies to host
  downtime per the misfire policy).
- `trigger` fires the schedule immediately; subject to the configured
  `concurrency_policy`. `--override-prompt` runs the trigger once with a
  one-off prompt without editing the stored `task_spec`.
- `delete` soft-deletes (status flips to `Disabled`); the row remains
  visible via `--include-disabled` for audit.
- `runs` returns the persistent run history.
- `cancel-run` cancels an in-flight run via the regular task-cancel path.

## 4.1) Legacy Local Task Creation Details

### ah task

```text
ah task [OPTIONS] [BRANCH_NAME]

DESCRIPTION
  Create or continue an agent task in the current or specified repository. When
  [BRANCH_NAME] is omitted, behavior follows this spec: if already on an agent
  branch, a follow‑up task is recorded; otherwise a new branch name is required
  (via flag or prompt unless --non-interactive).

OPTIONS
  --prompt <TEXT>                    Use TEXT as the task prompt
  --prompt-file <FILE>               Read task prompt from FILE
  --prompt-editor <inline|external>  Interactive editor to use when no prompt flag is
                                     given (default: external)
  --repo <PATH|URL>                  Target repository path or URL
  --branch <NAME>                    Branch name for the task
  --agent <TYPE>[@VERSION]           Agent type and optional version (repeatable)
  --model <NAME>                     LLM model for the last --agent
  --instances <N>                    Instance count for the last --agent
  --sandbox-profile <NAME>           Sandbox profile the task's agents run under
                                     (default: the built-in `local`)
  --sandbox[=<NAME>]                 Same as --sandbox-profile; the value may
                                     also follow as a separate word
  --no-sandbox                       Run the agents unsandboxed (deprecated
                                     spelling: --sandbox none)
  --print-sandbox-spec               Print the resolved sandbox spec and exit
  --mode, --allow-network, --mount-rw, --pids-max, …
                                     The shared sandbox override flags
                                     ([sandbox.md](sandbox.md#sandbox-profile-selection-and-shared-flags))
  --devcontainer <PATH|TAG>          Devcontainer path or image/tag
  --labels k=v ...                   Key-value labels for the task
  --delivery <pr|branch|patch>       Delivery method for results
  --target-branch <NAME>             Target branch for delivery
  --browser-automation <true|false>  Enable/disable browser automation
  --browser-profile <NAME>           Browser profile to use
  --chatgpt-username <NAME>          ChatGPT username for Codex
  --codex-workspace <WORKSPACE>      Codex workspace identifier
  --workspace <NAME>                 Named workspace (cloud agents)
  --fleet <NAME>                     Fleet configuration name
  --yes                              Skip interactive prompts
  --push-to-remote <BOOL>            Automatically push to remote
  --detach                           Start the task in a detached child, print
                                     its coordinates and return immediately.
                                     The printed id is a session id: the
                                     `logs` / `prompt` / `stop` commands the
                                     launch prints take it verbatim. The flags,
                                     `AH_DETACH_AGENTS` and
                                     `agents.detach = auto | always | never`
                                     are
                                     [Auto-Daemonization.md](../Auto-Daemonization.md)
                                     §"Choosing foreground or detached",
                                     resolved by the one helper every launching
                                     command shares.
  --no-detach                        Hold the foreground until the task
                                     finishes. `auto` detaches only when
                                     `IN_AGENT_SHELL` is set, and deliberately
                                     not merely because stdout is not a
                                     terminal, because scripts read this
                                     command's exit code through a pipe.
  --dev-shell <NAME>                 Development shell name
  --create-metadata-commits <yes|no> Control creation of metadata-only commits (default: yes)
  --executor <NAME>                  Require the task to run on this executor (repeatable)
  --notifications <yes|no>          Enable/disable OS notifications on task completion (default: yes)
  --follow                           Launch TUI/WebUI (according to `ui` config) and focus on monitoring the newly created task
  --with <EXTENSION>[:KEY=VALUE]     Add a named Extension to this task's effective set
                                     (repeatable), as on `ah <agent> --with`. A
                                     SaaS connector (`stripe-finance`) or
                                     department preset (`finance-suite`) also
                                     enables its transitive `depends_on`
                                     Extensions; an unknown name is refused and
                                     the known Extensions are listed. Checked
                                     before any side effect when the task runs
                                     locally; a task sent to a server is
                                     resolved by that server. See
                                     [Department-SaaS-Connectors.md](../Department-SaaS-Connectors.md).
  --voice-input                      Record voice, transcribe+correct, read back, use the confirmed text as task prompt
  --voice-prompt-file <FILE>         Use a pre-recorded audio file as the task prompt
  --dry-run                          Show execution plan (selected strategy, agent config,
                                     prompts) as markdown without creating or executing
                                     the task. Useful for previewing what ah task would do.
  --execution <auto|local|server>    Where the task runs (default: auto). See
                                     "Where the task runs" under `ah task create`. Routing
                                     never depends on the prompt text.
  --remote-server <URL>              Names the REST server to submit the task to; implies
                                     `--execution server` and is never silently ignored.
  --task-executor <ENGINE>           NOT IMPLEMENTED on `ah task` — the binary answers
                                     `unexpected argument '--task-executor'`. `ah task`
                                     implies the `agent-harbor` engine and exposes no flag
                                     to change it; the flag exists on `ah agent start`.
                                     The engine-derived `--auto-answer` default below is
                                     computed from that implied engine.
  --auto-answer <CATEGORIES>         Comma-separated set of interaction categories AH may
                                     answer automatically (via the Manager) instead of
                                     asking a human: questions, permissions, feedback,
                                     product-decisions, continue, plus `all` / `none`.
                                     Default is engine-derived (see note). Maps to the Manager's
                                     ConsentBoundary; see Configuration.md and
                                     Agent-Question-Automation.md.
  --completion-criteria <FILE>       The task's completion criteria: a JSON file, or TOML
                                     when FILE ends in `.toml`, holding the REST
                                     `completionCriteria` object (required paths and a
                                     validator command). The task runs on a REST server:
                                     the one named, else this machine's daemon, which
                                     `--execution auto` then selects; `--execution local`
                                     refuses it. See
                                     [Task-Completion-Criteria.md](../Task-Completion-Criteria.md).
  --priority <LEVEL>                 Priority of the sessions this task creates: urgent,
                                     high, normal or low. Precedence-participating:
                                     --priority > AH_PRIORITY > [inbox] default-priority
                                     > normal (applied after the layers merge). Sent as
                                     `priority` on CreateTaskRequest. See
                                     Inbox-Prioritization.md.
```

Notes:

- **Execution engine default (behavior change).** `ah task` now defaults `--task-executor` to
  `agent-harbor` (the orchestrated long-horizon engine), not `native` as before. The same
  default applies to `ah implement`, `ah plan`, and `ah research`. The direct agent launchers
  (`ah agent start`, `ah <agent>`) keep the `native` default unless `--task-executor` is given.
- **`--auto-answer` default is engine-derived**, applied after the engine is resolved: engines
  `agent-harbor` / `manager-harness` default to `all`; `native` defaults to `none`. So `ah task`
  (and `implement` / `plan` / `research`) default to `--auto-answer all`, while the direct
  launchers default to `none`. `--auto-answer` participates in the standard precedence chain
  (flag > `AH_AUTO_ANSWER` env > `[manager] auto-answer` config); it has no clap `default_value`.
  See [Configuration.md](../Configuration.md#manager-section) and
  [Agent-Question-Automation.md](../Agent-Question-Automation.md#answering-policy-the---auto-answer-knob).
- Alias: `--crate-metadata-commits` is accepted as a synonym for `--create-metadata-commits` for convenience.
- Workspace selection flows through `prepare_workspace_with_fallback`, persisting the chosen provider and working-copy mode alongside session metadata. Cloud agents and any browser-automation flags (including `--browser-profile`, `--workspace`, and `--codex-workspace`) are disabled for this release and will return a clear error.
- Delivery: `--delivery pr` requires `--target-branch` and an explicit push to a configured remote (non-interactive requires `--push-to-remote true`). `--delivery patch` never pushes; branch delivery prompts unless push intent is provided. This flag's vocabulary is `pr|branch|patch` and nothing else: it decides how a **finished** task's result is handed back. The refinement campaigns spell their own `--delivery` `commit|no-commit|branch|pr`, because a per-round checkpoint inside a running campaign is a different decision — see [`ah spec`](ai-workflow.md#ah-spec-specification-lifecycle). Same flag name, disjoint value sets, on purpose.
- Notifications default to `yes` and propagate to spawned task managers. `--follow` triggers a monitoring hand-off (TUI/WebUI per `ui` config) focused on the newly created session.

#### Multiple Agent Support

The `--agent` flag can be supplied more than once to launch multiple agents working in parallel in isolated FS branches (see [FS-Snapshots-Overview](../FS-Snapshots/FS-Snapshots-Overview.md)). Each `--agent` parameter specifies a different agent type that will run concurrently on the same task.

**Usage Patterns:**

- `--agent claude --agent codex`: Launches both Claude and Codex agents in parallel
- `--agent openhands --instances 3`: Launches 3 instances of OpenHands agent
- `--agent claude --model sonnet --instances 2 --agent codex`: Launches 2 Claude instances with the latest version of the Sonnet model and 1 Codex instance with its default model

**Instance Parameter Behavior:**

- `--instances` and `--model` apply to the last `--agent` parameter specified
- If `--instances` or `--model` is supplied before any `--agent` parameter, they apply to the first agent
- When `--instances` or `--model` is specified without `--agent`, they apply to the default agent
- Each agent type gets its own isolated filesystem branch for parallel execution

This enables sophisticated workflows where different AI agents can collaborate on the same task, each bringing their unique strengths to different aspects of the work.

#### Cloud Agent Support

See [Cloud Sessions plan](../../milestones/2026-11-19-Cloud-Sessions.milestones.org) for current cloud session implementation. The [historical cloud automation record](../../docs/archive/milestone-status/Cloud-Automation.md) documents the earlier workers, tunnels, and adapters.

The following cloud agent types are supported: `cloud-codex`, `cloud-copilot`, `cloud-cursor`, and `cloud-jules`. These agents run on external cloud platforms, typically configured and operated through a web interface.

**Cloud Agent Types:**

- `cloud-codex`: OpenAI Codex running on ChatGPT platform
- `cloud-copilot`: GitHub Copilot with cloud execution
- `cloud-cursor`: Anthropic Claude via Cursor IDE cloud
- `cloud-jules`: Google Jules

**Workspace Configuration:**

- `--workspace <NAME>`: Specifies the cloud workspace where the agent will work (generic option)
- Provider-specific options with higher precedence:
  - `--codex-workspace <WORKSPACE>`: Overrides `--workspace` for cloud-codex
  - `--copilot-workspace <WORKSPACE>`: Overrides `--workspace` for cloud-copilot
  - `--cursor-workspace <WORKSPACE>`: Overrides `--workspace` for cloud-cursor
  - `--jules-workspace <WORKSPACE>`: Overrides `--workspace` for cloud-jules

**Launch Methods:**

- **API-based**: When the cloud service provides programmatic job launching APIs
- **CLI-based**: When the cloud service offers command-line tools for job submission
- **Browser Automation**: Currently required for all cloud agents due to lack of support for the above

**Browser Automation Integration:**
All cloud agents currently require browser automation for:

- Authentication and session management
- Workspace selection and navigation
- Job submission and monitoring
- Result retrieval and download

**Configuration Storage:**
While these options can be supplied on the command line, typical usage involves setting them in local project configuration:

```bash
# Set cloud workspace for current project
ah config codex-workspace "workspace-name-used-at-codex"
ah config workspace "workspace-name-used-everywhere-else"
```

Behavior overview:

- Local vs Remote: With a configured/provided `remote-server`, AH calls the server's REST API to create/manage the task. Otherwise, AH runs locally.
- Third‑party clouds: Some agents can run on external clouds (e.g., Google Jules, OpenAI Cloud Codex). In such cases, flags like `--instances`, `--browser-*`, or `--codex-workspace` apply only when supported by the selected agent/platform. AH surfaces capabilities via discovery and validates flags accordingly.
- Sandbox/runtime: `ah task create` reduces the shared sandbox selection and override flags ([sandbox.md](sandbox.md#sandbox-profile-selection-and-shared-flags)), `AH_SANDBOX_*` and the configuration to one spec before it creates anything, and hands that spec to each agent process it launches (`--resolved-sandbox-spec`, a file in the session directory; the agent does not resolve again). With no selection the spec is the built-in `local` profile (process sandbox using namespaces/seccomp on Linux or Seatbelt profiles on macOS); `--no-sandbox` (`disabled`, policy‑gated) runs the agents directly on the host. Local runs host the `local` and `disabled` kinds; another kind is refused before launch. A task routed to a server does not carry the spec yet. See [Sandbox-Profiles](../Sandbox-Profiles.md) and [FS-Snapshots-Overview](../FS-Snapshots/FS-Snapshots-Overview.md).
- Target branch: `--target-branch` specifies the branch where agent results should be delivered/pushed (used with `--delivery branch` or `--delivery pr` modes).

#### Preserved `agent-task` Behaviors

The `ah task` command preserves and extends the core functionality of the existing `agent-task` command. The preserved behavior is implemented in the following Ruby modules:

- **CLI Implementation**: [`legacy/ruby/lib/agent_task/cli.rb`](../../legacy/ruby/lib/agent_task/cli.rb) - Core CLI functionality and command processing
- **VCS Operations**: [`legacy/ruby/lib/vcs_repo.rb`](../../legacy/ruby/lib/vcs_repo.rb) - Repository detection, branch management, and VCS integration
- **Task Management**: [`legacy/ruby/lib/agent_task.rb`](../../legacy/ruby/lib/agent_task.rb) - Main module coordinating task operations

**Branch and Task Management:**

- **Branch Creation**: When `--branch <NAME>` is provided, creates a new VCS branch for the task (supports Git, Mercurial, Bazaar, Fossil)
- **Branch Validation**: Validates branch names using VCS-specific rules
- **Follow-up Tasks**: Supports appending additional tasks to existing branches

**Editor and Input Handling:**

- **Editor Discovery**: Uses `$EDITOR` environment variable with intelligent fallback chain (nano, pico, micro, vim, helix, vi)
- **Scratch File Naming**: The temp file is named so editors can recognize it — see [Editor scratch-file contract](#editor-scratch-file-contract)
- **Prompt Sources**: Supports `--prompt` for direct text, `--prompt-file` for file input, or an interactive editor session
- **Editor Selection**: `--prompt-editor` chooses which interactive editor collects the prompt:
  - `external` (default): launches `$EDITOR` on a temporary file, as described below.
  - `inline`: renders the prompt editor directly in the terminal, below the shell prompt,
    without switching to the alternate screen — so scrollback stays intact, the way
    `git commit` behaves. This path reuses the same text editor and completion engine as
    the TUI dashboard's task-entry card, so the `@`, `/`, `~` and `` ` `` completion
    triggers behave identically.
- **Editor Hints**: Provides helpful template text when launching editor for task input. The hint generator follows these steps, similar to how [`git commit` templates](https://git-scm.com/docs/git-commit#Documentation/git-commit.txt---templatelttemplategt) use comment-prefixed guidance:
  1. Resolve the user’s preferred comment prefix. By default we use `#` followed by a space. When `task-editor.use-vcs-comment-string` (config option, default `true`) is enabled and we are inside a Git repository, pull the value from `git config core.commentString` so the hint matches local tooling.

  2. If the configuration option `task-template` is not specified, insert a blank line (no prefix) where the user will type the prompt.
     If the option is specified, treat it as a file path. The configuration system ensures that relative file path are resolved in relation to the file where they appear (or the working dir when supplied from the command-line).

  3. Render a block with: a reminder that comment lines are ignored, and mentioning how the task creation operation can be aborted (by entering a blank description). End with an explanation that saving the file and exiting the editor will result in the agent work being delivered according the configured delivery method (the explanation should point out the concrete method by inserting a different string depending on the active configuration options).

  4. When the user saves, strip every line that starts with the resolved comment prefix and trim trailing whitespace; collapse multiple blank lines into a single newline before validation.

  5. If the resulting content is empty, abort with “Task prompt aborted (no content after removing comments).”

- **Empty Task Validation**: Prevents creation of empty tasks with clear error messages

**VCS Integration:**

- **Repository Detection**: Auto-discovers VCS repository root by walking parent directories
- **Multi-VCS Support**: Full support for Git, Mercurial, Bazaar, and Fossil repositories
- **Commit Message Format**: Uses standardized "Start-Agent-Branch: branch-name" format with metadata
- **Remote URL Detection**: Automatically detects and records target remote URLs for push operations
- **Branch Cleanup**: Properly cleans up failed branch creation attempts

**Push and Remote Operations:**

- **Interactive Push**: Prompts user for remote push confirmation (unless `--push-to-remote` is specified)
- **Non-Interactive Mode**: `--push-to-remote <BOOL>` flag for automated workflows

**Development Environment:**

- **DevShell Recording**: `--devshell <NAME>` records development shell names from flake.nix
- **Flake Integration**: Parses Nix flake files to discover available development shells
- **DevShell Validation**: Validates devshell names against flake.nix configuration

**Error Handling and UX:**

- **Descriptive Errors**: Provides clear, actionable error messages for all failure scenarios
- **Repository Validation**: Validates repository state and VCS type detection
- **Branch Name Validation**: Enforces VCS-specific branch naming rules
- **Cleanup on Failure**: Ensures proper cleanup of partial operations
- **Interactive abort affordance (TUI)**: During interactive prompts (for example, “Prompt user to select repo/workspace and target branch”), the TUI footer shows a dynamic list of context-sensitive shortcuts. When a prompt is active, it MUST include “Esc Back” and “Ctrl+C Abort” to indicate safe navigation and abort; on the dashboard (no modal/prompt), it MUST include “Ctrl+C Ctrl+C Quit”. Shortcuts are displayed only when actionable.

Flow (high‑level):

```mermaid
flowchart TD
  %% High-level Task Creation Flow with explicit assignments and subgraphs
  start_ah_task["Start: ah task invoked"] --> are_we_inside_repo{Inside VCS repository?}

  are_we_inside_repo -->|Yes| create_local_branch
  are_we_inside_repo -->|No| are_repo_or_workspace_provided{--repo or --workspace provided?}

  are_repo_or_workspace_provided -->|Yes| resolve_target["Resolve repository/workspace target"]
  are_repo_or_workspace_provided -->|No| are_we_in_non_interactive_mode{--non-interactive?}
  are_we_in_non_interactive_mode -->|Yes| exit_interactive_required["Exit (code 10): interactive selection required"]
  are_we_in_non_interactive_mode -->|No| prompt_select_target["Prompt user to select repo/workspace and target branch\n(footer: Esc Back, Ctrl+C Abort)"]

  resolve_target --> is_target_local_repository{Target is local repository?}
  prompt_select_target --> is_target_local_repository
  is_target_local_repository -->|Yes| chdir_to_repo["Change directory to selected repo"]
  is_target_local_repository -->|No| skip_local_branch["Skip local branch creation (remote repo)"]

  chdir_to_repo --> create_local_branch

  create_local_branch["Create local task branch (validate or feature-branch from current)"] --> collect_task_input["Collect task input (prompt, prompt-file, or editor)"]
  skip_local_branch --> collect_task_input

  collect_task_input --> is_task_content_empty{Task content empty?}
  is_task_content_empty -->|Yes| exit_abort["Abort: no task created"]
  is_task_content_empty -->|No| record_or_commit["If create-metadata-commits: create metadata-only commit"]

  record_or_commit --> should_push_now{"Push to remote now? (--yes/--push-to-remote)"}
  should_push_now -->|Yes| push_branch["Push branch"]
  should_push_now -->|No| skip_push["Skip push"]

  push_branch --> proceed_to_execution["Proceed to execution"]
  skip_push --> proceed_to_execution

  %% Fleet orchestration entry: a fleet can mix local and remote members
  proceed_to_execution --> is_fleet_configured{fleet specified?}
  is_fleet_configured -->|Yes| expand_fleet["Expand fleet (resolve members and roles)"]
  is_fleet_configured -->|No| single_member["Single-member session"]

  %% Handle single-member path using the same subgraphs
  single_member --> is_remote_server_configured{remote-server configured?}
  expand_fleet --> fanout_local_remote["For each member: route by location"]
  fanout_local_remote --> is_member_remote{member is remote?}
  is_member_remote -->|Yes| plan_server_side_task["Plan server-side task; send to server; receive task ID"]
  is_member_remote -->|No| select_working_copy
  single_member --> is_remote_server_configured
  is_remote_server_configured -->|Yes| plan_server_side_task
  is_remote_server_configured -->|No| select_working_copy

  %% Local execution subgraph with explicit assignments
  subgraph Local_Execution_Path [Local Execution Path]
    select_working_copy["working_copy := resolve(config/flags)"] --> select_fs_provider["fs_snapshots := resolve(config/flags)"]
    select_fs_provider --> record_selection["Record selection in local DB"]
    record_selection --> wc_in_place{working_copy == in-place?}

    %% In-place: snapshots may still be enabled
    wc_in_place -->|Yes| in_place_snapshots_disabled{fs_snapshots == disable?}
    in_place_snapshots_disabled -->|Yes| run_in_place_no_snaps["Run in-place; snapshots disabled"]
    in_place_snapshots_disabled -->|No| run_in_place_with_snaps["Run in-place; capture snapshots per provider (Git/ZFS/Btrfs/AgentHarborFS)"]

    %% Not in-place: workspace preparation may depend on snapshots
    wc_in_place -->|No| not_in_place_snaps_disabled{fs_snapshots == disable?}
    not_in_place_snaps_disabled -->|Yes| prepare_wc_only["Prepare workspace (working_copy only); persist workspace_path + cleanup_token"]
    not_in_place_snaps_disabled -->|No| prepare_fs_workspace["Prepare workspace (provider + working_copy); persist workspace_path + cleanup_token"]
  end

  plan_server_side_task --> is_follow_flag_set{--follow flag?}
  is_follow_flag_set -->|Yes| launch_ui_focus_remote_task["Launch UI; focus on new remote task"]
  is_follow_flag_set -->|No| return_task_id_exit["Return task ID and exit"]

  run_in_place_no_snaps --> which_runtime{runtime}
  run_in_place_with_snaps --> which_runtime
  prepare_fs_workspace --> which_runtime
  prepare_wc_only --> which_runtime
  which_runtime -->|devcontainer| runtime_devcontainer["Run in devcontainer"]
  which_runtime -->|local| runtime_local["Run with sandbox profile"]
  which_runtime -->|disabled| runtime_nosandbox["Run without sandbox"]

  runtime_devcontainer --> are_notifications_enabled
  runtime_local --> are_notifications_enabled
  runtime_nosandbox --> are_notifications_enabled

  are_notifications_enabled{notifications enabled?} -->|Yes| configure_notification_parameters["Configure notification parameters for subprocesses"]
  are_notifications_enabled -->|No| skip_notification_parameters["Skip notification parameters"]

  configure_notification_parameters --> launch_record_follow["Launch ah agent record/follow as applicable"]
  skip_notification_parameters --> launch_record_follow

  launch_record_follow --> monitor_until_completion["Monitor execution until completion"]
  monitor_until_completion --> emit_notification_if_enabled["Emit OS notification if enabled"]
  emit_notification_if_enabled --> done["Done"]

  exit_abort --> done
  exit_interactive_required --> done
  return_task_id_exit --> done
```

Behavior:

**Remote vs Local Execution:**

- With a configured/provided `remote-server`, the CLI calls the server’s REST API to create the task. The server creates (or schedules) the task, performs branch creation server‑side when required, and returns a `taskId` immediately. The `taskId` MUST be usable for both polling and SSE streaming. If `--follow` is set, the CLI SHALL attach live monitoring to this `taskId` (WebUI or TUI is selected depending on the `ui` config value).
- For local execution, the CLI MUST detect the repository root and VCS type (Git, Mercurial, Bazaar, Fossil) by walking parent directories from the current working directory.

**Branch and Task Management:**

- Branch name validation: `NAME` MUST match the regex `^[A-Za-z0-9._-]+$` (common subset across supported VCS). Invalid names SHALL cause a validation error and abort.
- Primary branches: If not creating a new branch (no `--branch` given), the CLI MUST refuse to run on primary branches named `main`, `master`, `trunk`, or `default`.
- Feature branching: If currently on an agent task branch and `--branch <NAME>` is provided, the CLI MUST create a new branch from the current HEAD (feature‑branching from an agent branch).
- Initial commit message (first task commit on a branch) MUST include the following lines:
  - `Start-Agent-Branch: <branch>`
  - `Target-Remote: <url>` (only when a default remote URL is discoverable)
  - `Dev-Shell: <name>` (only when `--devshell` is provided)

- `--create-metadata-commits <yes|no>`: Controls whether a metadata-only commit is created before execution. Defaults to `yes`. When `no`, the CLI MUST avoid creating any local commits prior to execution.
- `--executor <NAME>`: Require the task to run on the named executor. Repeatable. The CLI MUST send these as `fleet.requiredHosts` in `CreateTaskRequest`, and the server refuses a task naming a host it does not have rather than placing the work elsewhere. The flag only takes effect when the task is submitted to a server (see `--execution` / `--remote-server`); a local run has no fleet to place work on.

**Input Handling:**

- `--prompt <TEXT>`: The CLI MUST use `<TEXT>` verbatim as the task content.
- `--prompt-file <FILE>`: The CLI MUST read the entire file contents as task content. If the file cannot be read, the command MUST abort with an error that includes the underlying reason.
- `--voice-input`, `--voice-prompt-file <FILE>`: The `--voice-input` flag records audio, runs it through the speech pipeline (ASR → domain correction → intent parsing → read-back; [Voice Dictation Intents](../Voice-Dictation-Intents.md), [Voice Read-Back](../Voice-Read-Back.md)), and uses the confirmed text as the task prompt: the read-back is printed with corrections marked, and Enter (or a spoken OK) confirms it, `e` opens it in the editor, and Ctrl-C cancels. The `--voice-prompt-file` flag skips recording and processes an existing audio file; with `--non-interactive` it skips the read-back and uses the corrected text as is.
- `--prompt-editor <inline|external>`: Selects the interactive editor used when no prompt-providing
  flag is given. It MUST default to `external`, and MUST have no effect when `--prompt`,
  `--prompt-file`, `--voice-input` or `--voice-prompt-file` is supplied.
- Interactive editor, `external` (the default, and the behavior when no input flags are given):
  - Editor resolution order MUST be: `$EDITOR` env var if set; otherwise the first available in PATH among: `nano`, `pico`, `micro`, `vim`, `helix`, `vi`. If none are present, default to `nano`.
  - The scratch file MUST be named per the [Editor scratch-file contract](#editor-scratch-file-contract) below, and MUST already contain the template at the moment the editor is launched.
  - The CLI MUST create a temporary file containing a single leading blank line followed by the exact template below, then launch the editor on that file:

```
# Please write your task prompt above.
# Enter an empty prompt to abort the task creation process.
# Feel free to leave this comment in the file. It will be ignored.
```

- Upon editor exit, the CLI MUST strip both the template block and any single leading blank line from the file, normalize `CRLF` to `LF`, and use the remaining content as the task.
- Empty content: If, after processing, the task content is empty or consists only of whitespace, the CLI MUST abort gracefully with a clear message (no error), making no changes.

- Interactive editor, `inline`:
  - The CLI MUST render the prompt editor inside the terminal's normal screen buffer. It MUST NOT
    switch to the alternate screen, and on exit the terminal's scrollback MUST be left intact.
  - The editor MUST occupy a fixed-height region drawn below the point at which the command was
    invoked, and MUST NOT overwrite output printed before it started.
  - The editor MUST reuse the same text-editing component and the same completion engine as the TUI
    dashboard's task-entry description field, so that the `/`, `~`, `@` and `` ` `` triggers offer
    the same candidates and the same accept/dismiss keys. It MUST NOT reimplement completion.
  - Key bindings MUST be: `Ctrl+D` or `Alt+Enter` submits; `Ctrl+C` aborts; `Enter` inserts a
    newline; `Tab` accepts the highlighted completion or the inline ghost suggestion; `Esc`
    dismisses an open completion dropdown without discarding the buffer; `Up`/`Down`/`PageUp`/
    `PageDown` navigate an open dropdown.
  - Guidance text MUST be presented outside the edited buffer (printed above the editor region)
    rather than injected as comment lines. A configured `task-template` MUST still be seeded as
    editable initial content, and comment lines originating from that template MUST still be
    stripped by the normal post-processing pass.
  - Aborting MUST be equivalent to submitting an empty prompt: the CLI aborts gracefully, making no
    changes.
  - Terminal capability fallback: an inline region requires the terminal to report its cursor
    position. If the terminal does not support this, or stdin/stdout is not a terminal, the CLI
    MUST emit a warning and fall back to the `external` editor rather than failing the command.

#### Editor scratch-file contract

Applies to the `external` interactive editor, and to the `ah plan` prompt editor.

The file handed to `$EDITOR` is not an anonymous temp file. Its name is a
**public contract**: it is how an editor tells that it is editing an Agent
Harbor prompt rather than an arbitrary scratch buffer, and it is what the Emacs
and Vim integrations key their task-prompt modes off (see
[Emacs-Extension-PRD](../Editor-Support/Emacs-Extension-PRD.md#external-editor-task-prompt-mode)
and [Vim-Extension-PRD](../Editor-Support/Vim-Extension-PRD.md#external-editor-task-prompt-mode)).

- The scratch file MUST be named `<prefix><pid>-<nonce>.<extension>`, where:

  | Prompt kind                    | Basename prefix   | Extension |
  | ------------------------------ | ----------------- | --------- |
  | task prompt (`ah task create`) | `ah-task-prompt-` | `.ahtask` |
  | plan prompt (`ah plan`)        | `ah-plan-prompt-` | `.ahplan` |

  Concretely: `ah-task-prompt-4242-aB3xY9kLmN.ahtask`.

- `<pid>` is the decimal process id of the `ah` process, so a stray file stays
  attributable while it exists. `<nonce>` is at least 10 random characters.
- **Both halves MUST be matched.** A consumer MUST require the basename prefix
  _and_ the matching extension, and MUST reject a mismatched pair such as
  `ah-task-prompt-1-x.ahplan`. The extension alone would also claim a user's own
  `notes.ahtask`; the prefix alone would claim an unrelated file.
- The file MUST be created exclusively (`O_EXCL`) with a fresh nonce, so two
  concurrent invocations — including two in the same second, and including a
  recycled pid — can never be handed the same path. The pid is for attribution,
  not for uniqueness.
- The file SHOULD live in `<system temp>/agent-harbor/`, created `0700` on Unix.
  That directory is **advisory**: on a shared `/tmp` it may already belong to
  another user, in which case the CLI MUST fall back to the bare system temp
  directory rather than write prompt text into a directory it does not own.
  Consumers MUST therefore match on the basename, not on the directory.
- The file MUST exist and MUST already contain the hint template when the editor
  is launched. (Writing the template and then releasing the temp-file handle
  before launching deletes the file; the editor then opens a path that no longer
  exists and the hint is silently lost.)
- The CLI MUST pass the following environment variables to the editor process,
  in addition to passing the path as `argv[1]`:

  | Variable              | Value                             |
  | --------------------- | --------------------------------- |
  | `AH_PROMPT_FILE`      | Absolute path of the scratch file |
  | `AH_PROMPT_KIND`      | `task` or `plan`                  |
  | `AH_PROMPT_WORKSPACE` | Directory `ah` was invoked from   |

  `AH_PROMPT_FILE` lets an integration driven through an editor server (such as
  `emacsclient`) confirm which buffer is the prompt. `AH_PROMPT_WORKSPACE` is
  required for `@` completion to resolve against the user's workspace: the
  scratch file lives in the temp directory, so the buffer's own directory is
  useless for that.

- Editors MUST obtain prompt completions from
  [`ah autocomplete`](completion.md#ah-autocomplete) rather than computing their
  own, so that the `/`, `~` and `@` triggers offer the same vocabulary as the
  TUI dashboard's prompt textarea.

**Development Environment Integration:**

- `--devshell <NAME>`: When provided, the CLI MUST validate that `flake.nix` exists at the repository root and that `<NAME>` is an existing `devShell` for the current system. On failure, it MUST abort with an error. When successful, the `Dev-Shell: <name>` line MUST be included in the initial commit message for the task.
- devShell discovery: The CLI SHOULD resolve the current system and list devShells under `devShells.<system>`; if unavailable, it MAY fall back to enumerating any system’s devShells.

**Push and Remote Operations:**

- Automatic push: If `--push-to-remote true` is provided, or `--yes` is set, the CLI MUST push the newly created branch to the default remote without prompting.
- Interactive prompt: If neither `--push-to-remote` nor `--yes` is set, the CLI MUST prompt exactly:

```
Push to default remote? [Y/n]:
```

- An empty response MUST be treated as `Y`.
- Any response whose first character (case‑insensitive) is `y` MUST be treated as Yes; otherwise No.
- Non‑interactive push behavior: When `--non-interactive` is set and neither `--push-to-remote` nor `--yes` is given, the CLI MUST abort with a non‑interactive error (exit code 10) indicating that `--push-to-remote` is required.

**Error Handling and Cleanup:**

- The flow charts in this document must be implemented precisely. All checks and error handling must be implemented.
- Repository detection failures MUST abort with a descriptive error including the path from which discovery began.
- Branch name validation MUST use the regex above; violations SHALL abort with a descriptive error.
- Primary branch protection MUST be enforced as specified.
- On errors after creating a new branch locally but before successful completion, the CLI MUST switch back to the original branch and delete the newly created branch (Git: `git branch -D <name>`, Fossil: close branch).
- All fatal errors MUST be emitted on stderr with actionable messages.

**Runtime and Execution:**

- Runtimes: `devcontainer`, `local` (sandbox profile using namespaces/seccomp on Linux or Seatbelt profiles on macOS), `disabled` (policy‑gated).
- Multi‑OS fleets: Snapshots are taken on the leader only; followers receive synchronized state. See [Multi-OS-Testing](../Multi-OS-Testing.md).
- Fleet resolution and orchestration: When `--fleet` is provided (or a default fleet is defined in config), the `ah task` invocation produces an explicit fleet plan that assigns each member to a controller (`client` or `server`). No reachability probing is used to decide this. The client then orchestrates both local and remote execution accordingly:
  - Local members (controller: client): The client creates one or more local executions, potentially combining a local sandbox and local VMs, applying the selected sandbox profile to each member.
  - Remote members (controller: server): The client issues the appropriate remote‑server requests per member (respecting per‑member server selection) and monitors returned `taskId`s.
  - Membership info for remote executors is discovered via the server’s existing endpoints (e.g., `GET /api/v1/executors`) and selected by the user/config.
  - Coordination: The client emits/consumes events required by the multi‑OS flow (leader FsSnapshot, sync‑fence, run‑everywhere), as specified in [Multi-OS-Testing](../Multi-OS-Testing.md).
- State: The CLI MUST persist session/task state in the local SQLite database.
- Outside a repo (remote/cloud targeting): Branch creation and task recording MUST occur server/cloud‑side; the CLI MUST return/display the `taskId`.

**Advanced Features:**

- Fleet resolution: When `--fleet` is provided (or a default fleet is defined in config), AH expands the fleet into one or more members. For local members, it applies the referenced sandbox profile; for `remote` members, it targets the specified server URL/name. See also the orchestration details above.
- Browser automation: When `--browser-automation true` (default), launches site-specific browser automation (e.g., Codex) using the selected agent browser profile. When `false`, web automation is skipped
- Browser automation modes: with local branch creation (default) or server/cloud-only mode
- Codex integration: If `--browser-profile` is not specified, discovers or creates a ChatGPT profile per [Codex browser automation](../Browser-Automation/Codex.md), optionally filtered by `--chatgpt-username`. Workspace is taken from `--codex-workspace` or config; branch is taken from `--branch`.
- Branch autocompletion: Uses standard git protocol for suggestions:
  - Local mode: `git for-each-ref` on the repo; cached with debounce
  - REST mode: server uses `git ls-remote`/refs against admin-configured URL to populate its cache; CLI/Web query capability endpoints for suggestions

**Non‑Interactive Mode:**

- When `--non-interactive` is set:
  - Any operation that would require interactive selection (e.g., selecting repo/workspace/branch while outside a repo without `--repo`/`--workspace`) MUST abort with exit code 10.
  - Any interactive confirmation (e.g., push prompt) MUST abort with exit code 10 unless the corresponding flag (`--push-to-remote` or `--yes`) is provided.
  - Editor launch is disallowed for every `--prompt-editor` value, including `inline`; the user MUST provide `--prompt` or `--prompt-file`. Otherwise, exit code 10.

#### Exit Codes

The `ah task` command returns the following exit codes:

| Exit Code | Description              | Example Causes                                  |
| --------- | ------------------------ | ----------------------------------------------- |
| 0         | Success                  | Agent launched successfully, task recorded      |
| 1         | General error            | Invalid arguments, repository not found         |
| 2         | Repository error         | VCS operation failed, branch creation failed    |
| 3         | Agent launch error       | Agent binary not found, runtime unavailable     |
| 4         | Authentication error     | Cloud agent auth failed, API key invalid        |
| 5         | Network error            | Remote server unreachable, connection timeout   |
| 6         | Resource error           | Insufficient disk space, memory limits exceeded |
| 7         | Validation error         | Invalid branch name, unsupported agent type     |
| 8         | Configuration error      | Missing required config, invalid workspace      |
| 9         | Browser automation error | Browser unavailable, automation script failure  |
| 10        | Interactive required     | `--non-interactive` used but user input needed  |

#### Notifications System

The `--notifications` option (default: "yes") controls whether OS-level notifications are emitted when tasks complete.
The behavior is defined in the [Handling-AH-URL-Scheme](../Handling-AH-URL-Scheme.md) document.

#### Agent Execution Architecture

When agents are spawned, the execution follows this detailed process:

##### Local Agent Execution

1. **SQLite Recording**: Agent spawn details are immediately recorded in the local SQLite database with session metadata
2. **Thin Wrapper Process**: Local agents are executed via `ah agent record` command that:
   - Wraps the agent process with session recording
   - Uses ah-agent-record to capture terminal output and timing
   - Monitors process lifecycle and detects completion
   - Records all console interactions and outputs
3. **Completion Detection**: The wrapper detects when agent work is complete through:
   - Process exit codes
   - Agent-specific completion signals
4. **Result Storage**: All outputs, logs, and artifacts are stored in the SQLite database

##### Cloud Agent Execution

See the implementation roadmap in [Cloud Sessions plan](../../milestones/2026-11-19-Cloud-Sessions.milestones.org) for current cloud session milestones and verification.

1. **Browser Automation Launch**: Cloud agents are launched using browser automation that:
   - Handles authentication and session management
   - Navigates to the appropriate cloud platform
   - Submits the task with proper parameters
   - Monitors execution progress in real-time
2. **Dual Monitoring**: Cloud agents support both:
   - **Browser Stream Monitoring**: `ah agent follow-cloud-task` translates live browser output to terminal display
   - **TUI Integration**: Launch `ah tui` interface to monitor cloud agent progress alongside local activities
3. **Unified Recording**: Cloud monitoring processes are recorded using the same `ah agent record` mechanism as local agents

##### Notification and Result Delivery

When tasks complete:

1. **Wrapper Notification**: The thin wrapper process emits OS notifications with:
   - Task completion status
   - Custom `agent-harbor://` links to results
   - Platform-specific notification actions

2. **WebUI Integration**: Clicking notification links:
   - Checks if AH WebUI server is running
   - Auto-launches WebUI server if needed
   - Opens the specific task results page
   - Displays all recorded session data from SQLite

3. **Cross-Platform Support**: The notification system works across all supported platforms with appropriate fallbacks for systems without native notification support.

---

[← Back to CLI Overview](README.md)
