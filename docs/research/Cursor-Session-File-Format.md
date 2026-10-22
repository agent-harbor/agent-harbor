# Cursor Session File Format

## Overview

Cursor (Anysphere) keeps agent conversations in three places. The CLI
`cursor-agent` and the Cursor IDE are both closed source and document none of
them. The structure below was read from:

- the installed `cursor-agent` bundles: 2025.10.22 to 2025.11.25 still ship
  readable (not minified) protobuf-es classes with `@generated from message agent.v1.*`
  comments, and 2026.05.09 and 2026.10.14 ship compact descriptors
  (`static $(){return["Name|<no> <field> <type>…"]}`);
- the Cursor IDE 3.14.7 bundle (`out/vs/workbench/workbench.desktop.main.js`,
  and `out/vs/code/electron-utility/conversationSearch/conversationSearchMain.js`,
  the IDE's own conversation search, which reads the same keys);
- the structure only (table names, key prefixes, JSON key paths, protobuf
  field numbers, counts) of the real stores on m4, 2026-10-22. The audit
  never reads content, and no content was copied.

The reader is `crates/ah-agents/src/cursor_session/` (stores, rendering) and
`crates/ah-agents/src/session_watchers/cursor.rs` (conversion). FSA2m class M6
of `milestones/2026-10-21-Fleet-Session-Archive.milestones.org` asked for it.

| source                 | path                                                            | holds                                  |
| ---------------------- | --------------------------------------------------------------- | -------------------------------------- |
| CLI conversation store | `<config>/chats/<md5(cwd)>/<agentId>/store.db`                  | one conversation, complete             |
| Agent transcript       | `<data>/projects/<slug(cwd)>/agent-transcripts/<id>/<id>.jsonl` | a lossy projection of one conversation |
| IDE global state       | `<Cursor user dir>/globalStorage/state.vscdb`                   | every IDE conversation ("composer")    |

- `<config>` is `$CURSOR_CONFIG_DIR`, else `$XDG_CONFIG_HOME/cursor`, else
  `~/.cursor` (`cursor-config/dist/paths.js`, `WI`).
- `<data>` is `$CURSOR_DATA_DIR`, else `~/.cursor`.
- `md5(cwd)` is `createHash("md5").update(path.resolve(cwd))` in hex
  (`src/state/index.ts`).
- `slug(cwd)` replaces every character that is not `[a-zA-Z0-9]` with `-`,
  collapses runs of `-`, and trims `-` from both ends
  (`agent-transcript/dist/paths.js`, `r_`).
- The Cursor user dir is `~/Library/Application Support/Cursor/User` on macOS,
  `$XDG_CONFIG_HOME/Cursor/User` (default `~/.config`) on Linux, and
  `%APPDATA%\Cursor\User` on Windows.

On m4 there were 20 CLI stores (3,921 blobs, 55 MB), 11 agent transcripts and
one IDE `state.vscdb` holding three draft composers with no messages. m1 and
m3 hold no Cursor data.

## The CLI conversation store (`store.db`)

The store is a SQLite database in WAL mode, written by `@anysphere/agent-kv`.

```sql
CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
```

- `blobs` is content-addressed: `id` is the lower-case hex SHA-256 of `data`.
  Model messages are JSON (see below). The conversation state and the turn
  structure are protobuf. File contents the agent read or wrote are stored
  as blobs too, which is why some blobs start with `{` and are not JSON (33
  on m4).
- `meta` has one row. Its key is `0` and its value is the **hex encoding** of
  a JSON object: `agentId`, `latestRootBlobId` (the hex id of the latest
  checkpoint), `name`, `createdAt` (ms), `mode` (`default`, `auto-run`), and
  in some releases `lastUsedModel`, `isRunEverything`, `approvalMode`,
  `currentPlanUri` and `subagentInfo`. With no `latestRootBlobId` the
  conversation is empty: `cursor-agent` starts every conversation that way,
  and deletes the directory of one that stays empty.
- A store's data can be entirely in its `-wal` file: three stores on m4 had
  a 4 KiB main file without tables. Read-only readers must honour the WAL.

### The checkpoint: `agent.v1.ConversationStateStructure`

`latestRootBlobId` names a blob holding one
`agent.v1.ConversationStateStructure` message. Fields keep their numbers
across releases: each field of the 2025.10.22 and 2025.11.25 descriptors has
the same number in 2026.10.14, and later releases add fields under new
numbers. In 2025.08 the in-memory `ConversationState` still had its turns at
field 2, which became `turns_old`.

| no. | field                                  | type                                          | used by the reader                           |
| --- | -------------------------------------- | --------------------------------------------- | -------------------------------------------- |
| 1   | `root_prompt_messages_json`            | repeated bytes (blob ids)                     | the model messages since the last compaction |
| 2   | `turns_old`                            | repeated bytes, deprecated                    | user-message times, older releases           |
| 3   | `todos`                                | repeated bytes                                | no (also in the `TodoWrite` tool calls)      |
| 6   | `summary`                              | bytes                                         | no                                           |
| 8   | `turns`                                | repeated bytes (`ConversationTurnStructure`)  | user-message times                           |
| 9   | `previous_workspace_uris`              | repeated string (`file://` URIs)              | working directory                            |
| 11  | `summary_archive`                      | bytes, older releases                         | compacted messages                           |
| 13  | `summary_archives`                     | repeated bytes (`ConversationSummaryArchive`) | compacted messages                           |
| 16  | `subagent_states`                      | map string → `SubagentPersistedState`         | sub-agents                                   |
| 19  | `active_branch_name`                   | string                                        | git branch                                   |
| 22  | `agent_type`                           | string                                        | metadata                                     |
| 26  | `conversation_started_timestamp_ms`    | uint64                                        | start time                                   |
| 30  | `subagent_runs_by_parent_tool_call_id` | map string → `SubagentRunState`               | a sub-agent's parent tool call               |
| 31  | `subagent_state_refs`                  | map string → bytes (blob id)                  | sub-agents stored as blobs                   |

The other fields are file states, plans, token details, goal state and
telemetry. The messages these fields reference:

- `ConversationSummaryArchive`: `1 summarized_messages` (repeated blob ids),
  `2 summary`, `3 window_tail`, `4 summary_message`.
- `SubagentPersistedState`: `1 conversation_state` (an embedded
  `ConversationStateStructure`), `2 created_timestamp_ms`,
  `3 last_used_timestamp_ms`, `4 subagent_type`, `5 model_id`.
- `SubagentRunState`: `1 parent_tool_call_id`, `2 subagent_id`, `4 status`,
  `7 transcript_path`.
- `ConversationTurnStructure`: `1 agent_conversation_turn`
  (`AgentConversationTurnStructure`) or `2 shell_conversation_turn`, a oneof.
  `turns_old` entries are `AgentConversationTurnStructure` directly.
- `AgentConversationTurnStructure`: `1 user_message` (blob id of a
  `UserMessage`), `2 steps` (blob ids of `ConversationStep`: an assistant
  message, a tool call of about seventy kinds, or a thinking message).
- `UserMessage`: `1 text`, `2 message_id`, … `25 started_at_ms` (since 2026).

### The model messages

Each message blob is the JSON of one Vercel AI SDK `CoreMessage`
(<https://ai-sdk.dev/docs/reference/ai-sdk-core/core-message>):

```json
{"role": "system", "content": "…"}
{"role": "user", "content": [{"type": "text", "text": "<user_info>…</user_info>"}]}
{"role": "user", "content": [{"type": "text", "text": "<user_query>\n…\n</user_query>"}]}
{"role": "assistant", "id": "…", "content": [
  {"type": "reasoning", "text": "…", "signature": "…"},
  {"type": "text", "text": "…"},
  {"type": "tool-call", "toolCallId": "…", "toolName": "Shell", "args": {"command": "…"}}]}
{"role": "tool", "id": "…", "content": [
  {"type": "tool-result", "toolCallId": "…", "toolName": "Shell", "result": "…",
   "experimental_content": [{"type": "text", "text": "…"}]}],
 "providerOptions": {"cursor": {"highLevelToolCallResult": {"output": {"success": {…}}}}}}
```

The part types seen on m4 are `text`, `reasoning`, `redacted-reasoning`
(`data` only), `tool-call` and `tool-result`. The tool names are the
model-facing ones: `Shell`, `ApplyPatch`, `Read`, `StrReplace`, `Write`,
`Grep`, `TodoWrite`, `LS`, `Glob`, `WebFetch`, `MultiStrReplace`,
`ListMcpResources`, and in older releases `read_file`, `run_terminal_cmd`,
`grep`, `codebase_search`, `glob_file_search` and `search_replace`.
`providerOptions.cursor` carries `isSummary` (a compaction summary),
`modelName` on a part, and `highLevelToolCallResult` on a tool result: the
typed result of the tool call, whose `output` is one case of a oneof
(`success`, `error`, `rejected`, …).

A user message also carries the context Cursor injects. The prompt is
wrapped in `<user_query>`, beside blocks such as `<user_info>` (OS, shell,
`Workspace Path:` or `Current working directory:`, date), `<rules>`,
`<git_status>`, `<agent_skills>`, `<attached_files>` and
`<open_and_recently_viewed_files>`. The first user message of a conversation
holds only context. A shell turn (a command the user ran with `!`) becomes a
plain user message.

### Which copy is read

The store holds every conversation twice:

1. as the model messages: the summarized messages of every compaction archive
   (field 13), in order, then the current messages (field 1);
2. as the UI's turn structure (field 8): typed protobuf for user messages,
   assistant text, thinking and each tool call's arguments and result.

**The reader renders the model messages.** Cursor itself exports a
conversation that way: `agent-transcript`'s `k` hydrates the archives, then
the current messages without the system prompt and the summaries, and
`generateTranscript` and the CLI's transcript writer use it. These messages
have a documented, stable JSON shape and pair every tool call with its
result by `toolCallId`. The turn structure would need the schema of about
seventy tool-call messages, and Cursor changes those between releases. On
m4 every tool call of the turn structure is among the model messages: 148
of 148 in the one compacted conversation, all of them in the others.

The turn structure is still read for one thing the model messages lack:
times. A user message whose prompt (the `<user_query>` text) equals a turn's
`UserMessage.text` takes that turn's `started_at_ms`. All 27 user prompts on
m4 match a turn's text exactly. Older releases write no `started_at_ms`.

A message blob that no checkpoint references any more (m4: one assistant tool
call and its result in one store) belongs to a turn Cursor retried or
reverted. A complete read renders it after the conversation with
`origin: "unreferenced"`, and it is ignored as `superseded`. A live poll
leaves it out, because a message written moments ago may not be referenced
_yet_.

### Rendered records

The reader turns a store into one JSON record per item. The audit scans the
same rendering, so every record is accounted for by its signature
(`ah session-file audit`, Fleet-Session-Archive.md §6). `type` discriminates:

| record                             | fields                                                                                                                                       | converts to                                        |
| ---------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------- |
| `session`                          | `store` (`cli`/`ide`), `session_id`, `timestamp`, `title`, `model`, `mode`, `cwd`, `cwd_source`, `gitBranch`, `agent_type`, `workspace_uris` | `SessionHeader`                                    |
| `message`                          | `origin` (`summary-archive`, `prompt`, `unreferenced`), `blob_id`, `subagent_id`, `timestamp`, `message`                                     | see below                                          |
| `subagent`                         | `subagent_id`, `parent_tool_call_id`, `timestamp`, `model`                                                                                   | ignored, `session-metadata`                        |
| `missing_blob`, `undecodable_blob` | `origin`, `blob_id`, `bytes`                                                                                                                 | `Unknown`: the store lost part of its conversation |
| `bubble`, `missing_bubble`         | the IDE's bubbles (below)                                                                                                                    | see below                                          |

A sub-agent's messages follow its `subagent` record. Their events carry, as
`sub_agent_id`, the tool call that started the sub-agent (field 30), or the
sub-agent's id when no run names one.

### Working directory

Cursor records the working directory in up to three places: the workspace
URIs of the checkpoint (field 9, 10 of 20 stores on m4), the
`Workspace Path:` or `Current working directory:` line of the injected
`<user_info>` block (20 of 20), and the `chats/<md5>` directory name. The
reader takes the first candidate (URIs first) whose MD5 is the directory's
name (`cwd_source: verified`; 20 of 20 on m4). Without a match it takes the
first URI (`workspace-uri`), else the `<user_info>` path (`user-info`).

## The agent transcript (`agent-transcripts/<id>/<id>.jsonl`)

The CLI (`CliTranscriptWriter`, `writeFromStateIncremental`) and the IDE
write a JSONL projection of each conversation's model messages. Each line is
one non-system message, with the injected context removed and `<user_query>`
kept:

```json
{"role": "user", "message": {"content": [{"type": "text", "text": "<user_query>\n…\n</user_query>"}]}}
{"role": "assistant", "message": {"content": [{"type": "text", "text": "…"},
  {"type": "tool_use", "name": "Shell", "input": {"command": "…", "working_directory": "…"}}]}}
{"type": "turn_ended", "status": "success"}
```

What the projection loses:

- tool results: a `tool` message has nothing but its result, and the writer
  drops it;
- tool call ids;
- reasoning, which the writer joins into the assistant's text;
- every time;
- the first user message, which holds only context.

A sub-agent's transcript is `agent-transcripts/<parent>/subagents/<id>.jsonl`.
Releases before 2026 wrote `agent-transcripts/<id>.jsonl` (and a `.txt`
text rendering, which the reader does not read: it is the same projection
as plain text).

A whole transcript is written **without a trailing newline**: `$` joins the
lines with `\n`, and only incremental appends end with one. The reader
therefore reads a final unterminated line when it parses as a complete JSON
value (`IncrementalJsonlParser::take_complete_partial_line`). A JSON value
cannot grow into another record without a newline first, so a record that
is still being written is never split. A final line that does not parse is a
record still being written: a complete read does not wait for it, and the
audit counts it `unterminated`.

The conversation id is the file stem. The working directory is not
recorded, and `slug(cwd)` cannot be reversed (`/a-b` and `/a/b` share one
slug). The reader accepts a candidate only when its slug is the project
directory's name. It tries the `working_directory` (or `cwd`) arguments of
the transcript's tool calls first, then the single existing directory of the
host whose slug matches, found by walking down from `/` along the slug. It
walks on Unix only, lists at most 2,000 directories, and two matches give
none. A transcript's records take the transcript's modification time.

### One session per conversation

A transcript is a projection Cursor writes _from_ a store, so a
conversation that has both is read from the store. The transcript is then
counted as a `duplicate-copy`. This applies to 6 of the 11 transcripts on m4.
A sub-agent transcript yields to its parent's store, which holds its
sub-agents. A transcript is read on its own when no readable store holds its
conversation: Cursor deleted that store, or the conversation was an IDE one.
A store that cannot be read keeps its transcript, so a damaged store never
costs the conversation
(`ah_agents::cursor_session::keep_one_copy_per_conversation`; applied by
`ah session-file audit`, and by directory discovery in `list`, `convert` and
`inspect`).

## The IDE store (`globalStorage/state.vscdb`)

The IDE's VS Code global state database has `ItemTable`, the key-value table
`cursorDiskKV(key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)`, and since
2026 a `composerHeaders` index (`composerId`, `workspaceId`, `createdAt`,
`lastUpdatedAt`, `isArchived`, `isSubagent`, `value`). A conversation is:

- `composerData:<composerId>`: a JSON object with `_v` (17 in 3.14),
  `composerId`, `name`, `createdAt`, `lastUpdatedAt`, `isDraft`,
  `modelConfig.modelName`, `unifiedMode` / `forceMode`, `agentBackend`,
  `workspaceIdentifier.id` (the `workspaceStorage/<id>/` whose
  `workspace.json` names the `folder`), and the conversation in one of three
  forms:
  - `conversationState`: `"~"` followed by the standard base64 of a
    `ConversationStateStructure` (`"~"` alone is an empty one). Its blobs are
    rows `agentKv:blob:<hex id>` of `cursorDiskKV`, binary or hex text, where
    a single zero byte stands for an empty blob (`ComposerBlobStore`). This is
    the same structure as the CLI's, and it is rendered the same way.
  - `fullConversationHeadersOnly`: `[{bubbleId, type}]`. Each message is the
    row `bubbleId:<composerId>:<bubbleId>`, one JSON "bubble": `type` 1 (user)
    or 2 (assistant), `text`, `richText`, `thinking.text`, `toolFormerData`
    (`name`, `toolCallId`, `rawArgs` or `params`, `result`, `status`),
    `createdAt`, `skipRendering`, `isDisplayOnly`.
  - `conversation`: the same bubbles inline (2025 releases, low `_v`).

When `conversationState` is not empty, it is read: it is the agent's own
state, and the bubbles are the UI's copy of the same turns. Otherwise the
bubbles are read, by headers, else inline. Each composer is one session (the
audit lists them as Goose's `sessions.db` sessions are listed), and a
composer with no message (a draft) is empty. `blobEncryptionKey` in
`composerData` is sent to Cursor's servers (`x-blob-encryption-key`). It
does not encrypt the local blobs.

On m4 the store held three composers (`_v` 17), all drafts with
`conversationState: "~"` and no headers. They are empty, not failed.
The bubble shapes come from the IDE bundle and from the IDE's own
conversation search, which reads `composerData` (`_v >= 2`,
`fullConversationHeadersOnly`, `isDraft`) and bubbles (`type` 1/2, `text`,
`skipRendering`, `isDisplayOnly`) the same way. No real bubble was seen.

## Conversion

| record                          | converts to                                                                                                                                                                               |
| ------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `user` message                  | `UserMessage`: the `<user_query>` text, or the text without injected context; `[Image]`, `[File: <name>]` for attachments (as Cursor's writer marks them)                                 |
| `assistant` `text`, `reasoning` | `AgentMessage` (reasoning as thinking)                                                                                                                                                    |
| `assistant` `tool-call`         | `ToolUse` (`toolName`, `toolCallId`, `args`, or AI SDK 5 `input`)                                                                                                                         |
| `tool` `tool-result`            | `ToolResult` for its `toolCallId`: `result`, else `experimental_content` text, else `result` as JSON; failed when `isError` or Cursor's `highLevelToolCallResult.output` is not `success` |
| bubble `type` 1 / 2             | `UserMessage` / thinking, `AgentMessage`, and a `ToolUse` with its `ToolResult` from `toolFormerData` (failed on status `error`, `failed`, `cancelled`)                                   |
| transcript line                 | as a message; `tool_use` calls have no id and no result                                                                                                                                   |

### Records not converted by design

These are handed on as `Unknown` events with their raw record, under the
reason the audit reports (`IgnoredRecordReason`):

| record                                  | reason                 | why                                                                         |
| --------------------------------------- | ---------------------- | --------------------------------------------------------------------------- |
| `system` message                        | `instructions`         | Cursor's system prompt                                                      |
| a user message of injected context only | `injected-context`     | `<user_info>`, `<rules>`, … for the model; Cursor's own transcript drops it |
| a compaction summary (`isSummary`)      | `compaction-summary`   | the archived messages it summarizes are read instead                        |
| `redacted-reasoning` only               | `unreadable-reasoning` | encrypted reasoning, no text                                                |
| an empty message                        | `empty-content`        | nothing to convert (m4: one assistant message with no parts)                |
| `origin: "unreferenced"`                | `superseded`           | a retried or reverted turn no checkpoint reaches                            |
| `subagent`                              | `session-metadata`     | the sub-agent's identity; its messages follow                               |
| `turn_ended` (transcript)               | `turn-boundary`        | the end of a turn                                                           |

The injected context blocks inside a converted user message are not part of
its `UserMessage` text, as in Cursor's transcript. The raw record keeps them.
The reader does not convert `todos`, `plan`, file states, token details or
the turn structure's typed tool results. They repeat what the model messages
hold (`TodoWrite` calls, tool results), or they are UI state.

## Versions

The store records no `cursor-agent` version, so the audit reports Cursor as
`unrecorded`. The schema was read from the `cursor-agent` bundles 2025.10.22,
2025.11.25 (not minified), 2026.01.23, 2026.05.09 (minified field lists) and
2026.10.14 (compact descriptors), and from the IDE 3.14.7. The m4 stores were
written between August 2025 and May 2026 (by their file times). Their
checkpoints use fields 1,
2, 3, 4, 5, 8, 9, 10, 12, 13, 15, 18, 21, 22, 26 and 27, all as described.
The model messages are AI SDK 4 shapes (`args`, `result`). The reader also
accepts the AI SDK 5 names (`input`, `output`).

## Writing

Agent Harbor reads Cursor sessions and does not write them.
`ah session-file convert --to cursor` is refused as a read-only format, as it
is for Copilot. A resume would need a `store.db` that `cursor-agent --resume`
accepts: a checkpoint, the turn structure the UI renders, and the model
messages. Nothing in the specs asks for one (Native-Session-Migration.md lists
writers per target agent, and Cursor is no target). The forker reports
Cursor as stateless.

## Reading the stores read-only

A WAL-mode SQLite database opened read-only creates its `-wal` and `-shm`
files when they are missing, and writes the WAL index into an existing
`-shm` (<https://www.sqlite.org/wal.html#readonly>). Either would change a
store that Agent Harbor must leave as it found it. The readers open every
Cursor store (and every other agent's native SQLite store) with
`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`. A store with a `-wal` is
read honouring it through its existing `-shm`, which is opened read-only
(`readonly_shm=1`, <https://www.sqlite.org/uri.html#urireadonlyshm>). A
closed store, or one whose `-shm` is missing, is read as an immutable
snapshot of the main file, which opens no side file
(<https://www.sqlite.org/uri.html#uriimmutable>). The rule is in
`specs/Fleet-Session-Archive.md` §6, "Read-only on native stores".

> [!NOTE]
> The structural survey for this document (2026-10-22, a Python
> `sqlite3.connect("file:…?mode=ro")`, not Agent Harbor's reader) created an
> empty `store.db-wal` and a 32 KiB `store.db-shm` beside the 12 m4 stores
> that had none. The `-shm` of the other 8 stores, which hold `-wal` frames
> Cursor wrote, also carry that day's modification time: the survey, or the
> reader before it used `NoSideFiles`, rewrote their WAL index. No `store.db`
> and no non-empty `-wal` changed. SQLite treats an empty WAL as no WAL. The
> files were left in place, because the rules forbid deleting anything under
> `~/.cursor`. The rule above exists so that Agent Harbor never does this.
