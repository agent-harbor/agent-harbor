# Sub-Session Reporting

> **Status:** Approved for implementation (2026-10-14). Owns the relation
> between an agent session launched **by another agent session** (a
> _sub-session_) and the session waiting on it (its _parent_): what Agent
> Harbor tells each side, how the sub-session's result reaches the parent, and
> how both are tested. It adds one launch fact to
> [Enabled-Practices § Prompt assembly](Enabled-Practices.md#prompt-assembly) and
> one report source to [CLI/session.md § `ah session report`](CLI/session.md#ah-session-report);
> notification semantics stay in
> [Agent-Notification-Channel.md](Agent-Notification-Channel.md).

## Why

Third-party agents teach their own sub-agents to report. The recorded requests
in `crates/llm-api-proxy/tests/fixtures/recorded-agent-requests/` show the
parent side — Claude Code's `Agent` tool: "When the agent is done, it will
return a single message back to you. The result returned by the agent is not
visible to the user", and "Trust but verify: an agent's summary describes what
it intended to do, not necessarily what it did"; OpenCode, Gemini and Codex say
the same in their own words — and the child is told that its final message is
the deliverable, written for a caller who sees nothing else.

A session launched with `ah claude` / `ah codex` / `ah agent start` from inside
another session is told none of this, and Agent Harbor's channel is richer than
one message (events, summary fields, the final report), so the agent cannot
guess how to use it. Measured on 2026-10-12/13 while one coordinator drove about
twenty such sub-sessions:

- The agent's conclusion did not reach `ah session report` ("no worker left an
  account") for Claude `--print`, Codex `exec` and every interactive launch; it
  survived only in `detached-run.log`.
- Evidence the agent cited (validation notes, patches, commit messages) was
  written to the sandbox's private `/tmp` and was gone when the session ended.
- Sessions finished as `succeeded` with their work uncommitted — once because a
  blocker (no git identity, a stale submodule the managed home could not fetch)
  was hit mid-run and never raised while the parent could have fixed it in
  minutes, once because the agent moved a test run to the background and its
  turn ended.
- A session failed at a provider usage limit and `session.finished` said only
  "failed after 1h32m"; the cause was in the log.
- Long sessions showed no progress on any channel for 90+ minutes.
- Every report had a different shape, and the coordinator pasted the same
  reporting boilerplate into every task prompt.

## Which launches are sub-session launches

A launch is a **sub-session launch** when, at the moment the launcher assembles
the agent's prompt (outside any sandbox), either holds:

- the launching environment names a session waiting on it —
  `AH_NOTIFY_SESSION_ID` (deprecated alias `AH_SUPERVISOR_SESSION_ID`), else an
  enclosing `AH_SESSION_ID` (the order of
  `session_progress::resolve_recipient_session`); or
- the session row is created with non-empty `parent_session_ids` (SDK
  `create_sub_session`, `ah review` reviewers, ah-lib fan-outs).

Every sub-session launch records its parent in `parent_session_ids`, so the
session tree and this decision come from the same fact. The launch exports to
the agent, as `AH_PARENT_SESSION_ID`, the session a blocker message names: the
first of those parents, unless it is a review-run node, which no agent reads or
answers; a reviewer's blockers go to the agent that ran `ah review`, its
notification recipient, while `parent_session_ids` keeps the run node. The
launch does **not** write the notification recipient (`AH_NOTIFY_SESSION_ID`),
which keeps the value the launch inherited: a reviewer's parent is its review-run
node, while its notifications belong to the agent that ran `ah review`
([Agent-Notification-Channel.md](Agent-Notification-Channel.md) § "The parent
and the notification recipient are two variables"). "Is a sub-session" is a
resolved launch fact, not task input; the fragment below is therefore selected
the way any configuration-conditioned fragment is (Enabled-Practices.md: system
text is "a function of the resolved configuration"). A fork inherits its
parent's prompt byte for byte and is unaffected.

## What the sub-session is told

One fragment, `ah-lib/roles/fragments/sub-session-reporting.md`, delivered on
the role-prompt channel: the agent's **native system or developer instruction
channel** where it has one (Claude `--append-system-prompt`; Codex's developer
instructions when its CLI exposes them — verify against the recorded request
fixtures), otherwise prepended to the first user turn. In substance:

1. **Your final report is your deliverable.** The session that launched you
   reads it with `ah session report <id>`; it sees nothing else you printed.
   Write it to `$AH_SESSION_REPORT_FILE`, and end with it as your final message
   too.
2. **Shape.** First line `outcome: done | partial | blocked | failed` and one
   sentence. ☐ A `blocked` outcome is followed by a line
   `waiting_on: operator | reviewer | resource | dependency` naming what would
   unblock it — `blocked` is not `failed`: a session that landed everything it
   could and waits on decisions has not failed, and a manager must not report it
   as such. Then, as they apply: commits (sha and subject, branch, pushed or
   not); what changed and why; verification — the exact commands, their
   results and the commit they ran against; what you could **not** verify and
   why (static-only is not verified); open items; artifact paths.
3. **Durable artifacts only.** Anything the parent should read goes in
   `$AH_SESSION_ARTIFACTS_DIR`, never `/tmp` — `/tmp` is private to your
   sandbox and discarded at session end.
4. **Blocked? Say so now.** If you cannot proceed without something the parent
   can provide (credentials, identity, a decision, a dependency you cannot
   fetch), raise it while you are running — a question, or `ah agent issue`
   for a confirmed defect — and wait rather than ending. With an upstream
   server, use `ah agent command message "$AH_PARENT_SESSION_ID" --message "<blocker>"`.
   In a local sandbox this command uses the launch's carried Unix endpoint;
   its host forwards only to the fixed parent through the existing server handler.
   Peer replies are asynchronous; `--await` does not park for a parent agent.
   In `--print` mode, send, write a blocked report naming
   the needed help, and end so the parent can resume the session. Use that
   report fallback if messaging is unavailable. Work left uncommitted is
   `partial`, unless the task said not to commit.
5. **Stay in the foreground.** A background job dies when your turn ends; wait
   for long commands.

## What the parent is told

The shared `session-capabilities` fragment (included by every role) gains the
parent side: read a launched session's result with `ah session report <id>`
when its `session.finished` arrives; its `outcome:` line and verification are
claims — check the commits and re-run what matters before relying on them;
an interactive launched session that raises a blocker is waiting for you, and
your answer to its message resumes it; a `--print` session that hits a blocker
ends with `outcome: blocked`, and you answer it once by resuming it with the
help it names (`ah session resume <id>`, then `ah session prompt <id>`). That works although
the session is `completed`, because it ended waiting on you. A launched
session that was stopped or interrupted arrives as its `session.finished`
with that status, `stopped` or `interrupted`, never `cancelled`, and says it
can be resumed with `ah session resume <id>` (the event's `status` and
`resumable` fields carry the same; operator decision, 2026-11-12,
[Session-Activity-States.md § How an execution ends](Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12),
decision 3). A launched
session that was deleted arrives as its `session.finished`, with its own
final outcome when it had one and `cancelled` otherwise, saying it was
deleted and quoting the reason given with the deletion as unverified text,
with no follow-up command
([Session-Activity-States.md § Abandoning a session is deleting it](Session-Activity-States.md#abandoning-a-session-is-deleting-it)).

## How the result reaches the parent

- **Report file first.** The launcher creates `$AH_SESSION_ARTIFACTS_DIR` and
  `$AH_SESSION_REPORT_FILE` inside it, in a location the sandbox can write and
  that outlives the sandbox (the session's own directory under the recordings
  root or the branch's working copy, never the private `/tmp`). When the
  session settles, `ah session report` takes the file (bounded as today: 200
  lines / 16 KiB) and copies it into the session record. The final-message
  capture of [CLI/session.md § `ah session report`](CLI/session.md#ah-session-report)
  is the fallback, used only when the file is absent — which removes the
  dependency on scraping each agent's output format (today an interactive
  TUI, `codex exec --json` and ACP launches are not read at all).
- **Where the file is.** One function maps a session id to its report file,
  `ah_core::session_report_file::session_report_file`, and both the launcher
  (which creates the directory and exports the two variables) and the
  settlement (which reads the file back) call it:
  `$AH_SESSION_ARTIFACTS_DIR` is `<recordings_root>/<session_id>/artifacts` and
  `$AH_SESSION_REPORT_FILE` is `report.md` inside it, where `<recordings_root>`
  is `AH_RECORDINGS_DIR`, else `AH_HOME/recordings`, else `recordings/`
  beside the daemon database a pinned `AH_DAEMON_DB_PATH` names, else the
  platform data directory's `agent-harbor/recordings` (with the shared
  dev-mode worktree suffix when applicable; in that default layout the
  daemon database sits in the same directory) — the session directory the recorder
  already owns for `recording.ahr`, keyed by the id `session.finished` names,
  and outside the working copy, so the report is never itself an uncommitted
  change. Reporting setup is best-effort: database or artifact errors warn and
  leave the launch running; settlement annotates a missing report. The launcher
  opens report files nonblocking without following final symlinks and refuses
  non-regular files or files with multiple links. Before sandbox entry, the launcher creates the directory and an
  empty report without truncating an existing account, exports absolute paths,
  and makes only the artifacts directory writable inside the sandbox. Recorder
  re-exec preserves `AH_RECORDINGS_DIR` and `AH_HOME`; the detached settler
  inherits that same environment. No sidecar or runtime-config path copy is
  needed. These assets survive launch teardown. Forks and continuations reuse
  their prompt and neither create reporting assets nor receive the fragment. The
  settlement reads only a regular file with one link, opened nonblocking and without following
  a final symlink, in an artifacts directory that is not a symlink, and keeps
  its **first** 200 lines / 16 KiB (the `outcome:` line leads; the final-message
  fallback keeps its last ones instead). An empty file is absent, and so is a
  file last written before the settling execution's latest start: a resumed
  execution that did not rewrite the report has none of its own, and an earlier
  execution's `outcome:` is never published as its result.
- **Agent Harbor checks what it can.** At settle, AH compares the claim with
  what it can observe and annotates the report, never silently overriding the
  agent: uncommitted changes left in the session's working copy ("outcome says
  done; the working copy has N uncommitted files"), a missing report file, a
  session that ended while a background job it started was still running.
  These annotations appear in the report under a heading of their own,
  authored by Agent Harbor, distinct from the agent's account. What is
  observed, and how:
  - _uncommitted changes_: `git status` of the working copy the session row
    records, counting every listed path (staged, unstaged, untracked) and
    naming the repository's top level; agent-supplied path names are quoted and
    labelled separately from AH's own observation; the paths already uncommitted at launch
    are recorded then and reported separately. Git runs with system/global
    configuration, the file-system-monitor hook and other hooks off, and a repository that configures
    a filter driver is reported as _not checked_ rather than run unsandboxed;
    status uses an isolated git directory with a copied index retaining its
    timestamp (so Git still detects racy edits), `info/exclude`,
    and an explicit allowlist of non-executing `core.*` settings (including
    `core.excludesFile` and file-mode semantics), but no filter configuration or
    info attributes, so a survivor cannot add a filter after
    the check; submodules are compared by commit only.
  - _a missing report file_: annotated for a sub-session — the row records a
    parent, or the launcher's environment named one — and never for a
    top-level launch, which was not asked to write one. A launch that fails
    before its agent runs is annotated as "the agent never started", not as
    an agent that failed to write a report. The host resolves the report store
    once before scrubbing its internal launch environment and passes that path
    to lifecycle observers and the preflight guard. Settlement never rediscovers
    that store from the scrubbed environment; failures to load it warn.
  - _a background job still running_: on Linux, any live process whose
    environment carries the session's `AH_SESSION_ID` after its main process
    exits and before the command supervisor terminates remaining processes, other
    than the settling process, its ancestors and Agent Harbor's own binaries;
    elsewhere, and for a job that cleared that variable, only Claude Code's own
    "Background tasks still running … terminating" diagnostic is seen. AH saves
    the pre-teardown observation in its report and preserves it across inner
    and outer settlement. For PID namespaces the trusted setup helper observes
    before retirement, while namespace init is still alive, and sends facts
    over its private close-on-exec pipe. The workload cannot reopen helper
    descriptors through `/proc`. Process names are quoted and labelled as
    agent-supplied, and namespace PIDs are identified as such.
- **The cause of a failure is named.** `session.finished` for a failed or an
  interrupted session carries the causal failure reason (for example a provider
  usage limit and its reset time) in its summary, not only the duration. An
  interrupted session is included because an agent that exits non-zero with no
  signal or stop ends `interrupted` (operator decision, 2026-11-12,
  [Session-Activity-States.md § How an execution ends](Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12),
  decision 2), and a usage limit is exactly such an exit; the reader still
  needs the reset time to decide when to resume it. A stopped or cancelled
  session was stopped on purpose, and the error its signalled tree ended with
  is not a cause. A usage limit is
  recognised in the end of the failed session's log by the providers' own
  notice prefixes (the list `ah_agents::acp_session::usage_limit_text` keeps),
  at the start of a line, and named as `usage limit reached: <notice>`;
  otherwise the cause is the first error the run recorded. It is one line of
  at most 300 characters with control characters removed, quoted and labelled
  as observed, agent-supplied and unverified text; a log line is not proof of
  its claimed cause. The concise report's `next:` line applies the same label
  and quotation rule. When a trusted launch observer establishes that the agent
  never started, the failure is labelled as Agent Harbor's own failure instead.
- **Triage without opening every report.** The `outcome:` line is surfaced in
  `session.finished`'s summary, `ah session list` and the WebUI. Only the word
  travels, parsed into a closed vocabulary —
  `done | partial | blocked | failed` — with a copied template line treated as
  no outcome — and printed in Agent Harbor's spelling
  as what the agent reports ("the agent reports outcome partial"), so no agent prose reaches a
  substrate-labelled summary. Agent Harbor's annotations travel there too, as
  short labels ("Agent Harbor notes: 3 uncommitted files in /repo"). The same
  summary ends with the report's shape clause, and the concise report carries
  the full shape line ([CLI/session.md § "The shape line"](CLI/session.md#the-shape-line)):
  how long the agent-written section is and whether the capture cut it, how
  many files the session changed, how many turns, tool calls, retries and
  stall warnings it cost, and how large its log is. These extend the triage
  from one word to a few numbers, so the parent chooses between the concise
  report, `--detail`, the diff and the log without fetching any of them. Every
  number is Agent Harbor's own measurement, made at settle and stored with the
  report; a count it could not observe for that launch reads `n/a`, never `0`.

## Tests

- Proxy capture records the **child's** first request as well as the parent's,
  so the vendors' own sub-agent prompts are fixtures, and AH's injected
  fragment can be asserted on the wire.
- For each supported agent: a sub-session launch carries the fragment exactly
  once on the expected channel; a top-level launch and a fork do not.
- A scripted sub-session that writes `$AH_SESSION_REPORT_FILE` yields that
  report from `ah session report` under every launch mode — headless
  (`claude --print`, `codex exec`), an interactive TUI, and ACP.
- A sub-session that ends with uncommitted changes, or without a report file,
  gets the corresponding Agent Harbor annotation; one that fails at a provider
  limit names it in `session.finished`.
- The shape line and the `session.finished` shape clause contain no agent text
  for any report content (the mutation test that pins the summary against prose
  covers both); a launch with no event record prints `n/a`, not `0`, for turns
  and tool calls; a cut final message is marked truncated with its kept length.
