# AH CLI: Manager Channels and Agent

[← Back to CLI Overview](README.md)

---

## ah manager

```text
ah manager status [--remote-server <URL>]
ah manager channels [--remote-server <URL>] list
ah manager channels [--remote-server <URL>] create --type <TYPE> [--config KEY=VALUE ...]
ah manager channels [--remote-server <URL>] show <CHANNEL_ID>
ah manager channels [--remote-server <URL>] update <CHANNEL_ID> [--type <TYPE>] [--config KEY=VALUE ...]
ah manager channels [--remote-server <URL>] delete <CHANNEL_ID>
ah manager channels [--remote-server <URL>] test <CHANNEL_ID>
```

`ah manager status` also prints whether the evaluation scheduler runs, and when it does
not, the reason `GET /api/v1/manager/status` reports in `evaluation.reason` (its `message`,
then its `code` in parentheses), so the operator sees why no item is answered (operator
decision, 2026-11-12; [REST-Service/API.md → Manager Status](../REST-Service/API.md#manager-status)).

Only the manager status and channel endpoints listed above are implemented for
REST in M18. SDK-scoped manager APIs planned for M19 are not exposed here.

### Joining a chat network (Telegram / Slack / Discord)

The chat-network commands below let an authenticated user bind their AH
identity to a personal chat with the platform bot, or bind a group room
to a workspace. Telegram is shipped first; Slack and Discord land later
as additional `--network` values with identical CLI shape. The
underlying routing model is described in
[External-Conversation-Routing.md](../External-Conversation-Routing.md).

```text
ah manager join <NETWORK> [--remote-server <URL>] [--tenant <TENANT_ID>] [--print-url]
ah manager bindings list   [--network <NETWORK>] [--remote-server <URL>]
ah manager bindings revoke <BINDING_ID> [--remote-server <URL>]
ah manager rooms list      [--network <NETWORK>] [--remote-server <URL>]
ah manager rooms show      <ROOM_BINDING_ID> [--remote-server <URL>]
ah manager rooms invite    <NETWORK> --workspace <WORKSPACE_ID> [--remote-server <URL>]
ah manager rooms revoke    <ROOM_BINDING_ID> [--remote-server <URL>]
```

`<NETWORK>` is one of `telegram`, `slack`, `discord` (forward-looking;
only `telegram` is shipped today).

**`ah manager join <network>`** — request a connect URL for a private
chat between the running user and the platform bot.

- Mints (or re-mints if expired) a short-lived signed start-token.
- Prints the network-specific deep link to stdout. For Telegram this
  is `https://t.me/<BotUsername>?start=<jwt>`; for Slack/Discord the
  shape comes from the relevant `ConversationalChannel` impl.
- **Idempotent** — re-running `ah manager join <network>` while an
  unconsumed token already exists prints the same URL. After the user
  follows the link and the bot consumes the token, subsequent runs
  detect the existing `chat_user_bindings` row and print an
  "already connected" message that links to
  `ah manager status --network <network>` for binding info. Use
  `--print-url` to force re-printing the network's "open existing
  chat" URL (Telegram: `https://t.me/<BotUsername>`) instead.
- If the user belongs to more than one tenant and `--tenant` is not
  given, the CLI lists their tenants and prompts for a choice;
  scriptable use cases should pass `--tenant`.

**`ah manager bindings list/revoke`** — manage _per-user private-chat_
bindings (the `chat_user_bindings` table). `revoke` cleanly disconnects
a user from a chat network for one tenant; subsequent `join` re-mints a
fresh token.

**`ah manager rooms invite <network> --workspace <ws>`** — mints a
room-bind token for a specific workspace and prints the network's
"add the bot then run `/connect <token>`" instructions. Used by
Flow A in [External-Conversation-Routing.md](../External-Conversation-Routing.md). Flow B
(bot-driven `/connect` selection from inside the room) needs no CLI
companion — it's a chat-side operation.

**`ah manager rooms list/show/revoke`** — manage _per-workspace
group-chat_ bindings (the `chat_room_bindings` table). Workspace admins
use `revoke` to disconnect a room.

#### Examples

```text
# Set up Telegram for myself (private chat).
$ ah manager join telegram
Open this link to start chatting with the agent:
https://t.me/AgentHarborBot?start=eyJhbGc...

$ ah manager join telegram          # idempotent re-run
You are already connected on Telegram (tenant=acme).
Open your existing chat: https://t.me/AgentHarborBot

# Connect a group room to a workspace (admin operation).
$ ah manager rooms invite telegram --workspace acme/web
Token: eyJhbGc... (valid for 1h, single-use)
Next steps:
  1. Add @AgentHarborBot to your Telegram group.
  2. In the group, send: /connect eyJhbGc...

# Audit
$ ah manager rooms list
ID    NETWORK   WORKSPACE   PLATFORM_CHAT_ID   BOUND_AT             BOUND_BY
r-21  telegram  acme/web    -1001234567890     2026-06-02 14:11 UTC alice@acme

$ ah manager rooms revoke r-21
Revoked binding r-21.  The bot will leave the room on next inbound.
```

#### Operator overrides (channel CRUD vs. user-facing onboarding)

The `ah manager channels` commands earlier in this section operate on
the _bot itself_ (token, transport mode, public URL) and are used by
the tenant owner / operator. The `ah manager join` / `bindings` /
`rooms` commands operate on _identity bindings_ and are used by every
team member. The two surfaces don't overlap: a tenant admin uses
`channels` to set up a branded bot once, then each user uses `join` to
connect themselves to it.

## 17) Manager Agent (`ah manager`)

Commands for managing the workspace's [Manager Agent](../Manager-Agent.md) and its communication channels. See [Communication-Channels.md](../Communication-Channels.md). The Manager Agent supports two execution modes — **transparent workspace** and **opaque API** — described in [Long-Horizon-Task-Execution.md § Manager Agent Execution Modes](../Long-Horizon-Task-Execution.md#manager-agent-execution-modes).

<a id="ah-manager-assign"></a>

### ah manager assign / list / retire

☐ Proposed (2026-10-23). A manager role is held by the workspace's configured
Manager and recorded on its configuration, not on a session
([Manager-Agent.md → A role belongs to the configured Manager](../Manager-Agent.md#a-role-belongs-to-the-configured-manager)).
These commands edit that configuration; no session is restarted.

```text
ah manager assign <MANAGER> --role <fleet|campaign> [OPTIONS]

DESCRIPTION
  Give a configured Manager a manager role. The assignment (role, plans,
  scope, assigner) is recorded on its configuration and shown by
  `ah manager list`. A plan's `:manager:` property is written when a campaign
  role names it. The role's next event is handled under the new assignment.

OPTIONS
  --role <fleet|campaign>    The job. `fleet` also grants the operator-scope
                             envelope and is refused unless the caller is the
                             operator; one fleet manager per operator, so
                             assigning a second retires the first's role after
                             asking for confirmation
  --plan <FILE>              A plan the campaign manager owns (repeatable)
  --name <NAME>              The role's alias (default `fleet-manager`, or the
                             plan's slug)
  --workspace <ID>           Scope of a fleet manager (repeatable; default all)

ah manager list [--tree] [--json]

DESCRIPTION
  Every manager role: alias, role, plans with progress, its live sessions,
  and the manager that started or assigned it. `--tree` nests managers under the
  manager that started them, with each manager's live fleet agents beneath.

ah manager retire <MANAGER> [--handover <MANAGER>]

DESCRIPTION
  Remove the role from the configuration. `--handover` assigns the retiring
  role's plans to another manager in the same step.
```

### ah manager join

```text
ah manager join <CHANNEL_TYPE> [OPTIONS]

DESCRIPTION
  Register a communication channel with the current workspace's Manager Agent.

CHANNEL TYPES
  slack        --webhook-url <URL> --bot-token <TOKEN>
  telegram     --bot-token <TOKEN>
  email        --smtp-host <HOST> --from <ADDR> --to <ADDR>
```

### ah manager channels

```text
ah manager channels

DESCRIPTION
  List registered communication channels and their status.
```

### ah manager leave

```text
ah manager leave <CHANNEL_TYPE>

DESCRIPTION
  Unregister a communication channel.
```

### ah manager tui

```text
ah manager tui --workspace <DIR> [--print-seed] [--no-sandbox]
               [--account <NAME> | --accounts-strategy <NAME>]

DESCRIPTION
  Launch the Manager as an interactive TUI in the current directory, seeded
  from the workspace (Manager-Agent.md § The seed script, FM-REQ4,
  FM-REQ36; approved by the operator 2026-11-24). The current directory
  supplies the tools and the environment; the workspace supplies the
  Manager's state, configured in <DIR>/.agents/config.toml
  ([manager_agent.context], [manager_agent.seed]).

OPTIONS
  --workspace <DIR>  The workspace root repository.
  --print-seed       Print the assembled seed as JSON (the script, the system
                     prompt, the allowed tools, the watches and the names of
                     the inherited variables, never their values, the
                     sandbox and the model) and launch nothing.
  --no-sandbox       Run the Manager and every fork of it without a sandbox.
                     Default: the workspace's [manager_agent.seed] sandbox,
                     else the local sandbox with the network allowed.
  --account <NAME>   The stored account the Manager and every fork of it
                     run on, as `ah claude --account` takes it. Default: in
                     local mode one account chosen by the selection policy
                     before the Manager starts; in remote mode the fleet
                     proxy's choice.
  --accounts-strategy <NAME>
                     The selection strategy for that choice, as
                     `ah claude --accounts-strategy` takes it.
```

The launch: S, the baseline, runs `ah claude --non-interactive` in the current
directory with the seed in its feed spec. When S's ledger records
`manager_seed_handoff`, the command opens the Manager's conversations as chats
in the terminal. It holds no Manager session of its own: each message the
operator types goes through the turn router
([Manager-Agent.md → The turn router](../Manager-Agent.md#the-turn-router)),
and each conversation's fused stream is shown as its chat. No fork outlives its
conversation's stickiness window. _Approved 2026-12-11 by ZK (FM27 Manager conversations)._ A failed seed ends
the command with the proxy's reason. The
state of each launch (feed state, the system prompt file, the captures with
S's ledger) is under `<ah state>/manager-seed/<conversation>/`.
S and every fork of it run on one stored account
(Manager-Agent.md § The seed script, "One account"): the command passes
`--account` to S and registers it in the launch
configuration, so every fork runs on it too.
S and every fork of it run one model, the workspace's
`manager.model` as the precedence chain resolves it there (Manager-Agent.md
§ The seed script, "One model"): the command passes `--model` to S and
registers it in the launch configuration. With
`manager.model` unset, no process names a model.
S and every fork of it run in the local sandbox with the
network allowed unless the workspace (`sandbox = "none"`) or `--no-sandbox`
turns it off (operator ruling 2026-12-04; Manager-Agent.md § The seed script,
"The sandbox"). The command passes the posture to each process it starts and
registers it in the launch configuration, so the event forks match.
Before attaching the terminal, the command registers S with the running local
daemon (`POST /api/v1/manager/baseline`), whose
Manager then forks S at events, in S's launch configuration, with
`AH_MANAGER_FORK_ROLE=event`. The launch configuration chooses what the
Manager's forks run, so the route admits only a human UI credential
([Sensitive-Data-Sources.md](../Sensitive-Data-Sources.md) § Daemon authentication):
the command calls it with a GUI token bound to its control-socket connection,
which the daemon mints only for a peer that attests unsandboxed, and an
agent's session token is refused. The caller must also be an owner or admin.
On Windows the control pipe cannot attest its peer yet
(`issues/2026-10-13-windows-cannot-attest-a-recorder-control-peer.org`), so
there the pipe's owner-only access is the boundary. The server
refuses when it runs no Manager (`AH_MANAGER_WORKSPACE_ROOT` unset), runs one
for another workspace, or is handed a configuration that pins an executor; the
command then says that events will not fork this Manager, and the operator's
conversation opens all the same. A later registration replaces the adopted
baseline. Once S's state directory is gone, or a fork of it fails to launch,
the server lets S go and events run on its own baseline again. ☐ Journal
entries written after the seed are not fed to an adopted S:
an event's fork sees the standing state and the uncommitted entries, and a
relaunch re-seeds. ☐ The route is not yet in the published OpenAPI document. ☐ An S whose state directory survives after the operator has left it stays adopted: the registration's control connection closes once it is answered, so the server cannot tell, and events go on forking a baseline nobody is attached to until a later registration or a restart (FM14 review, 2026-11-26). The fix proposed: the command leaves a small child holding the control connection before it attaches the terminal, and the server lets S go when that connection's credential is revoked.

### ah manager journal

```text
ah manager journal --workspace <DIR> [--window-tokens <N>]

DESCRIPTION
  Print the Manager Journal's current window: one line stating the cut (how
  many of the entries, and where the older ones are), then each entry under
  its path, oldest first. Committed entries come in the order the workspace
  root repository's history added them, then uncommitted new entries
  (marked so). The window is manager-journal-window-tokens unless
  --window-tokens is given, estimated as bytes / 4, and always holds the
  newest entry. The seeded start's journal step runs it.
```

_Manager decision 2026-12-19, open to the operator's veto._ `--composition` prints the journal part's
composition instead of its items:

- the item counts and estimated tokens per item kind (journal entries,
  `[WORKSPACE-INDEX-DELTA]`, `[MANAGER-BEHAVIOR-DELTA]`, `[REPO-COMMIT]`) now;
- the same counts recorded at each recent rolling restart, before and after the
  restart;
- the mean time between restarts.

`--json` prints the same as one document. The behaviour is in
[Manager-Agent.md → Zero-Compaction Rolling Session Restart](../Manager-Agent.md#zero-compaction-rolling-session-restart-fm-req24),
item 6.

<a id="ah-manager-ask"></a>

### ah manager ask

_Approved 2026-12-17 by ZK (manager ask and the Secretary)_: the command and its
blocking, the question forms `<TEXT>` and `-`, `--thread`, `--wait`, `--timeout`
(default `10m`), `--agent` (any journal-mode agent, the Manager by default), the plain
output, exit status 3 on a timeout, the rules for a question asked inside a
session, and which Manager answers (the hub's). _Approved 2026-12-18 by ZK (manager ask
and the Secretary)_: `--file`, `--mandate`, `--title`, `--asker`, `--hub`, `--json`, the
names `--agent` takes and its refusals, and the other exit statuses. The mandate value
`enhance`: _Approved 2026-12-18 by ZK (manager ask and the Secretary)._ ☐ Pending: how a question crosses from a session's daemon to the hub
(below). Not built. Behaviour:
[Manager-Agent.md → Questions from the command line](../Manager-Agent.md#questions-from-the-command-line-ah-manager-ask)
(FM-REQ57).

From inside a session, asking is on by default wherever a Manager runs
([Manager-Agent.md → Questions from the command line](../Manager-Agent.md#questions-from-the-command-line-ah-manager-ask);
_Approved 2026-12-27 by ZK (Manager mandate)._).

```text
ah manager ask [<TEXT> | - | --file <FILE>] [--thread <ID>] [--wait]
               [--timeout <DURATION>] [--agent <NAME>]
               [--mandate answer|enhance]   [--title <TITLE>]
               [--asker <LABEL>] [--hub <NAME>] [--json]

DESCRIPTION
  Ask the Manager, or another agent operated in journal mode, one question
  and print its answer and the thread id. With --thread, ask a follow-up in
  that thread. Blocks until the answer.

OPTIONS
  <TEXT>                 The question, Markdown. `-` reads it from stdin.
  --file <FILE>          Read the question from FILE.
  --thread <ID>          Follow up in this thread (a conversation id).
  --wait                 With --thread and no question: print the answer to
                         the thread's latest question, waiting for it if it
                         has none yet.
  --timeout <DURATION>   The longest wait (default 10m). 0 sends the question
                         and returns at once, as on a timeout.
  --agent <NAME>         Ask this journal-mode agent instead of the Manager
                         (default `manager`). Refused with --thread: a
                         thread's agent answers it.
  --mandate <MANDATE>    A new thread's mandate: `answer` (default) or
                         `enhance`, whose replies are decision bundles.
                         Refused with --thread.
  --title <TITLE>        A new thread's title (default: the question's first
                         line, at most 80 characters).
  --asker <LABEL>        Outside a session: relay another agent's question,
                         giving the thread origin `agent` and this label.
  --hub <NAME>           Ask the Manager of this hub instead of the local
                         daemon's. Outside a session only.
  --json                 Print one JSON object (below).
```

**A thin client.** The command adds no server behaviour. It calls the conversation
routes of
[REST-Service/API.md → Manager Conversations](../REST-Service/API.md#manager-conversations):
`POST /manager/conversations` for a new thread, `POST /manager/conversations/{id}/turns`
for a follow-up, then reads `GET /manager/conversations/{id}/events` from that turn
until the first `manager` or `system` turn after it. A follow-up is routed exactly as a
follow-up typed in the WebUI ([the turn router](../Manager-Agent.md#the-turn-router)).

**Output.** The answer is the Manager turn's text on stdout, then an empty line and
`thread: <ID>`. In an `enhance` thread the answer is the bundle: its verdict, its
links one per line (`<target>  <label>`), its situation, its gaps and its requests.
With `--json`:

```json
{
  "thread": "conv_01JF…",
  "status": "answered",
  "turn": 2,
  "author": "manager",
  "answer": "Markdown",
  "servedBy": "s_01JF…",
  "bundle": null
}
```

`bundle` is the turn's [decision bundle](../Manager-Agent.md#the-decision-bundle) in a
`enhance` thread, else `null`.

**Timeout.** The command blocks until the answer, at most `--timeout`. When the
timeout passes first, it prints only the thread id; the Manager goes on, its answer
becomes a turn of the thread, and `ah manager ask --thread <ID> --wait` prints it
(_Approved 2026-12-17 by ZK (mgr-ask ruling 2: blocking with `--timeout`)._). The
command then exits 3, and with `--json` prints `{"thread": "<ID>", "status": "timed_out"}`.

**Who asks.**

- **Inside a session** (`AH_SESSION_TOKEN` set), the command presents the session's
  capability token on its session listener (`AH_DAEMON_SESSION_URL`), as `ah history`
  does ([Sensitive-Data-Sources.md](../Sensitive-Data-Sources.md)); a token without the
  listener is an error. The server records the session as the asker; `AH_SESSION_ID`
  alone names no asker. The thread is the asking agent's conversation
  (_Approved 2026-12-17 by ZK (mgr-ask ruling 1: an agent's thread is the asking agent's conversation)._):
  origin `agent`, not announced in the main conversation, no inbox item for being
  started, opened from the asking session. `--hub` and `--asker` are refused. In a Manager session the command is
  refused: the Manager uses `ah agent conversation`.
- **Which Manager answers.** _Approved 2026-12-17 and 2026-12-18 by ZK (manager ask and
  the Secretary)._ Inside a session, the hub's Manager answers the questions of the
  sessions on every executor of the hub: the session's daemon forwards the conversation
  calls to the hub and streams the answer back, and the thread lives on the hub. The
  command is the same wherever the session runs and wherever the Manager runs (any
  executor; `[manager] executor` pins it). A session the hub does not know, or a server
  connected to no hub, is answered by its own server's Manager. An unreachable hub
  exits 5. ☐ Pending: how the call crosses
  ([Manager-Agent.md → Questions from the command line](../Manager-Agent.md#questions-from-the-command-line-ah-manager-ask),
  "Which Manager").
- **Outside a session**, the asker is the user. The local daemon (auto-spawned) is
  reached over its control socket with a connection-bound GUI token, and its own Manager
  answers (_Approved 2026-12-18 by ZK (manager ask and the Secretary)._); `--hub <NAME>` is
  resolved and authenticated as `ah session` resolves `--hub`
  ([session.md](session.md#ah-session-list)). Without `--asker` the thread is an
  ordinary operator conversation.

**Which agent.** `--agent <NAME>` asks one of the agents operated in journal mode, each
of which the ACP facade also offers as its own agent
([ACP.md → The Manager's conversations as ACP sessions](../ACP.md#the-managers-conversations-as-acp-sessions)).
_Approved 2026-12-18 by ZK (manager ask and the Secretary)._ The names are `manager` for the Manager and a journal-mode voice
app's `[[voice_apps]]` `id` ([Extensions.md](../Extensions.md#voice_apps)), with the
refusals below. The command sends the name with the new conversation
(`POST /manager/conversations` with `agent`), and the server that answers resolves it
among the agents it operates. The question then follows the same rules, in that
agent's conversations
([Manager-Agent.md → Questions from the command line](../Manager-Agent.md#questions-from-the-command-line-ah-manager-ask)).

- `--mandate enhance` with an agent other than the Manager is a usage error (exit 2):
  enhancing is the Manager's.
- A name the server operates no agent under, or an agent operated in `session` mode,
  is refused by the server (exit 4), which names the reason on stderr
  (`unknown_agent` or `not_journal_mode`).

**Exit status.** _Approved 2026-12-17 by ZK (manager ask and the Secretary)_: 3;
_approved 2026-12-18 by ZK (manager ask and the Secretary)_: the rest. 0: the agent's turn answered. 1: a
`system` turn answered (the server runs no Manager, or the fork failed; its text
goes to stderr), or another failure. 2: a usage error (`--wait` without `--thread`, no
question, `--mandate` or `--agent` with `--thread`, `--mandate enhance` with another
agent, an option refused inside a session, any use inside a Manager session).
3: timed out. 4: refused by the server (unauthenticated, a thread the caller may not
see, an unknown or `session`-mode agent). 5: the daemon or hub is unreachable.

```text
$ ah manager ask "Which spec owns the inbox order?"
specs/Inbox-Prioritization.md § Next-Item Selector owns it; ...

thread: conv_01JF8M2Q
$ ah manager ask --thread conv_01JF8M2Q "Does it cover boosted items?" --timeout 30s
conv_01JF8M2Q
$ echo $?
3
$ ah manager ask --thread conv_01JF8M2Q --wait
Yes: § The agent-requested question boost ...

thread: conv_01JF8M2Q
```

## The Manager's conversation and requirement tools (`ah agent conversation`, `ah agent areq`)

Decided (operator, 2026-11-18: "When I say that the manager is given tools to
do something, I typically mean having suitable `ah agent` commands and having
corresponding instructions how to use them."; details accepted 2026-11-19). The
requirements are [Manager-Agent.md → FM-REQ41..FM-REQ50](../Manager-Agent.md#fm-req45-the-manager-can-start-conversations);
this section owns the commands' syntax. They run inside a session. A
Manager-only command is refused with exit 2, naming the reason, unless
`AH_SESSION_ID` names a session whose task carries the `ah.manager.role` label
(the label every Manager session's task carries:
[Manager-Agent.md → The evaluation scheduler](../Manager-Agent.md#the-evaluation-scheduler)).
Every command takes `--json`.

### ah agent conversation

```text
ah agent conversation start --title <TITLE> [--reason event|schedule|split] [--why <TEXT>]
                            [--split-from <CONVERSATION>] [--message <TEXT>|--message-file <FILE>]
ah agent conversation reply <CONVERSATION> (--message <TEXT>|--message-file <FILE>|--bundle-file <FILE>)
ah agent conversation settle <CONVERSATION> [--note <TEXT>]
ah agent conversation reopen <CONVERSATION>
ah agent conversation list [--state active|settled|hidden|all]
ah agent conversation history <CONVERSATION> [--turns <N>] [--since <TIME>]
ah agent conversation current
```

- `start` creates a conversation (`FM-REQ45`), posts the message as the
  Manager's first turn, records a journal entry, and prints the conversation id.
  `--reason split` requires `--split-from`. `--why` records the origin reason
  in the Manager's words (the event, the scheduled task's finding, or the topic
  split off), shown with the conversation's origin.
- `reply` posts the Manager's answer as a Manager turn of the conversation; the
  turn carries the id of the session that wrote it (from `AH_SESSION_ID`),
  so `history` and `ah session transcript` can find it. _Approved 2026-12-18 by ZK (manager ask and the Secretary)._ In an `enhance` thread the reply is `--bundle-file`, a
  [decision bundle](../Manager-Agent.md#the-decision-bundle) as JSON, and
  `--message` is refused; elsewhere `--bundle-file` is refused.
- `settle` / `reopen` set the state (`FM-REQ46`, which also owns the rule that
  `settle` is refused, naming them, while a proposed requirement or an open feedback
  request belongs to the conversation).
- `history` prints the turns, oldest first, each with the id of the session
  that served it, for `ah session transcript`: the conversation's session, or
  the fresh fork of a continuation, never an event fork. `--turns` keeps the
  last N.
- `current` prints the conversation the calling fork is serving, if any.
- Manager-only: `start`, `reply`, `settle`, `reopen`, and every `ah agent areq`
  subcommand except `list` and `show`.

<a id="ah-agent-bundle"></a>

### ah agent bundle

_Approved 2026-12-18 by ZK (manager ask and the Secretary)._ Not built. The Manager's tool for
[enhancing a question before it is presented](../Manager-Agent.md#enhancing-a-question-before-it-is-presented)
(FM-REQ58, FM-REQ59). Manager-only.

```text
ah agent bundle <ITEM> --file <BUNDLE>
```

- Attaches the [decision bundle](../Manager-Agent.md#the-decision-bundle) in `<BUNDLE>`
  (JSON) to the inbox item, replacing an earlier one:
  `PUT /api/v1/inbox/items/{itemId}/enhancement`. Its `verdict` sets the item's
  enhancement state: `ready` lets the Manager present the item, `refine` keeps it
  `refining`.
- With `refine`, the command also posts the bundle's `requests` as one comment on the
  item's feedback request
  ([Agent-Feedback.md → Comments and in-place revisions](../Agent-Feedback.md#comments-and-in-place-revisions)),
  which the server records with author `manager`, with the Manager's name and a link to the Manager session
  ([Manager-Agent.md → The record of a Manager act](../Manager-Agent.md#the-record-of-a-manager-act)).
  An item without a feedback request
  it can revise (a held question) refuses `refine` with exit 2.
- A bundle with a field the bundle does not have (an answer or a recommendation) is
  refused with exit 2 before anything is sent.
- A `situation` longer than `manager.situation-limit` (default 1200 characters) is sent
  and attached; the command prints the server's `situation_over_limit` warning on stderr,
  naming the limit and the length, and exits 0. The limit is soft
  (_Approved 2026-12-17 by ZK (manager ask and the Secretary)._).
  `ah agent conversation reply --bundle-file` prints the same warning.

### ah agent areq

```text
ah agent areq propose --repo <REPO> --spec <PATH> [--branch <BRANCH>] [--namespace <NS>]
                      --title <TITLE> (--text <TEXT>|--text-file <FILE>) --origin <TEXT>
                      [--status proposed|approved]
ah agent areq track <ID> [--milestone <FILE>#<ID>]... [--session <ALIAS|ID>]... [--remove]
ah agent areq withdraw <ID> [--reason <TEXT>]
ah agent areq list [--stage <STAGE>]... [--undelivered] [--stuck] [--approved-by-policy]
                   [--repo <REPO>] [--branch <BRANCH>]
ah agent areq show <ID>
```

- `propose` writes the card into the governing spec file (`FM-REQ41`): on
  `--branch` (default: the repository's agentic mainline, when a practice or the
  branch roles name it, else the flag is required; any other branch must be an
  active branch), with the next free number of its namespace, an
  `Origin:` line naming the calling conversation and `--origin` (the
  operator's words), and the status the approval policy allows (`FM-REQ50`):
  `--status approved` is refused under `manual` and is written
  `[status:approved by policy:<value>] [origin:agent]
[approved-by:policy:<value>]`. It commits and pushes the edit the way the
  branch takes spec edits (the landing queue, or a pull request into it),
  appends a journal entry naming the policy, and prints the id. The requirement is in
  the ledger once the edit is pushed.
- `track` appends a journal entry naming the requirement and the milestones or
  sessions that no file names yet (`FM-REQ43`); `--remove` records that they
  no longer work on it.
- `withdraw` writes `[status:withdrawn]` and the reason on the caller's own
  proposed card.
- `list` and `show` print the ledger (`FM-REQ40`, `FM-REQ44`) and are also
  allowed outside a Manager session, read-only.
- There is no `approve`: an agent approves only by writing a card under the
  approval policy (`propose --status approved`); the operator approves from the
  changes sidebar or `POST /api/v1/areqs/{key}/approve`.

---

[← Back to CLI Overview](README.md)
