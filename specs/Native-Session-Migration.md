---
title: Native Session Migration Between Agents
status: Implemented
last_updated: 2026-10-21
---

# Native Session Migration Between Agents

<!-- cspell:ignore txcript -->

## Summary

`ah session-file convert` turns one agent's native session file into another
agent's. Migrating nine live AntiGravity (`agy`) conversations to Claude Code on
2026-10-16 showed that every step of that path can be done wrong, and that the
tool lets it happen silently: the wrong input is accepted, the session gets the
wrong identity and working directory, and live state such as recurring
schedules is dropped without a word.

This specification makes the migration path **impossible to get wrong
silently**. Every input the operator is likely to reach for either resolves to
the right file or fails with a message naming the right one. Identity and
working directory come from the source session, never from where the command
happens to run. A single command installs the result where the target agent
looks for it and prints the command that resumes it. State that cannot travel
in a session file is reported and, where the target has an equivalent, re-armed
through a resume prompt.

It refines the `ah session-file` row of
[Federated-Session-Search.md](Federated-Session-Search.md) and the converter
reuse required by [Agent-Session-Supervision.md](Agent-Session-Supervision.md)
§7.3 (`AhrImportCapability`). The AntiGravity on-disk layout is described in
[docs/research/AntiGravity-Session-File-Format.md](../docs/research/AntiGravity-Session-File-Format.md).
The same parsers and converters import native sessions into a server
([Fleet-Session-Archive.md](Fleet-Session-Archive.md)): `ah session import`
converts each native file to AHR and uploads it as a recorded session. Its
dry run over real stores (`ah session import --audit`) turns every failure it
finds into a synthetic fixture under this spec's fixture policy.

## Implementation Status

| Component                                                     | Status | Notes                                                              |
| ------------------------------------------------------------- | ------ | ------------------------------------------------------------------ |
| R1 source resolution, R2 input sniffing                       | ✓      | AntiGravity references; `convert`, `inspect`, `list`, `migrate`    |
| R3 session identity, R4 working directory, R8 fidelity report | ✓      | Every writer's ID and cwd rules; `generated` as a fourth ID source |
| R5 `ah session migrate`, installed-version stamp, `--verify`  | ✓      | Install target: Claude Code only                                   |
| R6 live-source warning, R7 live state and re-arm prompt       | ✓      | Extractor: AntiGravity sources; dispositions: Claude Code targets  |

User guide:
[Migrating a session to another agent](../docs/guides/migrating-sessions.md).
The campaign that implemented it is
[Native-Session-Migration.milestones.org](../milestones/Native-Session-Migration.milestones.org).

## Observed traps (2026-10-16)

Each trap below was hit for real while converting `agy` conversations to
Claude Code with `ah 0.6.11-dev`. Each requirement in the next section cites
the traps it closes.

| ID  | Trap                                                | What happened                                                                                                                                                                                                                                             |
| --- | --------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| T1  | The authoritative store is accepted as a transcript | `ah session-file inspect --agent anti-gravity ~/.gemini/antigravity/conversations/<id>.db` parsed a SQLite database as JSONL. It logged thousands of `WARN … JSON parse error` lines and reported `Parsed events: 0` for one conversation, but exited 0.  |
| T2  | The lossy transcript is preferred                   | Discovery accepts only `transcript.jsonl`, which elides long fields (`truncated_fields`). `transcript_full.jsonl` sits next to it with the complete content: 17.7 MB against 8.1 MB for one conversation, with the same 4,003 steps.                      |
| T3  | Discovery misses the real layout                    | The watcher docs name `~/.gemini/antigravity-cli/brain/<id>/…`. With `--app_data_dir=antigravity` the CLI writes `~/.gemini/antigravity/brain/<id>/…`, and `antigravity-cli/brain/<id>` is a symlink into it. Discovery skips symlinks.                   |
| T4  | Session identity comes from the file name           | The session ID was taken from the file stem, `transcript_full`. That is not a UUID, does not match the conversation, and leaves Claude Code nothing to resume by.                                                                                         |
| T5  | Working directory comes from the shell              | `cwd` was `std::env::current_dir()`, the directory the command ran in, and nothing in the output said so. The first conversion stamped a scratch directory on all nine sessions. The real workspace was available in the conversation database all along. |
| T6  | Placement is left to the operator                   | For the result to resume, the operator had to know that Claude Code reads `~/.claude/projects/<slug>/<session-id>.jsonl`, how `<slug>` is derived, and that the file stem must equal the `sessionId` inside it.                                           |
| T7  | Directory input fails without saying why            | `convert --from anti-gravity <dir>` on a directory of `<uuid>.jsonl` transcripts reported only `no supported native session files found`.                                                                                                                 |
| T8  | Live state is dropped silently                      | Three conversations had recurring `schedule` crons (every 10, 15 and 20 minutes) driving fleet campaigns. One had one-shot waits on running background tasks. None of this can travel in a session file, and the converter said nothing about it.         |
| T9  | The source keeps running                            | The `agy` processes were still live. Resuming the converted copy leaves two agents continuing one history, and neither knows about the other.                                                                                                             |
| T10 | Resumability is unchecked                           | The Claude Code transcript format is internal and changes between releases (code.claude.com/docs/en/sessions). The writer stamps `version: "1.0.0"`, and nothing checks that the installed `claude` will accept the file.                                 |

## Prior art

No stock agent covers this, which is why Agent Harbor carries it (researched
2026-10-16):

- **Claude Code** `/import` / `claude import codex|gemini|cursor` (v2.1.213+)
  imports configuration only: instructions, MCP servers, commands, subagents
  and skills. It does not import conversations and has no AntiGravity source.
  `/export` writes plain text only. `--resume` accepts a session ID or an
  absolute path to a `.jsonl` file, and `--session-id <uuid>` names a new
  session. An open request to import Codex sessions is
  anthropics/claude-code#94572.
- **Codex CLI** `/import` brings over Claude Code chats, the reverse direction
  (up to 50 chats from the last 30 days).
- **Third-party converters** exist (`txcript`, `session-convert`,
  `codex-claude-transfer`). Only `txcript` claims an AntiGravity source.

What a Claude Code session restores on resume, according to its documentation:
`/goal`, the task list, and `CronCreate` jobs (except expired ones).
Background Bash tasks, Monitor watches and self-paced `/loop` are never
restored. Recurring cron jobs expire after 7 days. A converted file carries no
Claude Code cron jobs, so state from the source agent has to be re-armed
explicitly (R7).

## Authoritative Requirements

Namespace `NSM`. R1 to R8 below are the design requirements of the
migration path; this section holds the operator's own decisions.

### NSM-AREQ1: The AntiGravity conversation ID in the history of commit 1f209a047 stays; history is not rewritten `[status:approved]`

✓ Holds today; nothing is to be done. Operator decision of 2026-11-11.

Commit `1f209a0473d` ("feat(session-file): resolve agy source references and
sniff input (M1)") added the test
`test_infer_agent_type_antigravity_roots_and_transcripts`
(`crates/ah-agents/src/session_watchers/mod.rs`) with a conversation ID copied
from local AntiGravity data, against the fixture policy in
[Verification outline](#verification-outline). Commit `25fb8c4ff86`
("test(session-watchers): use a synthetic agy conversation ID") replaced it
with a random v4 UUID, so the current tree no longer contains it. The ID stays
in the history of `1f209a0473d`, which has reached `dev`. No branch is
force-pushed and no history is rewritten to remove it.

Rationale: the ID is an opaque identifier; the commit carries none of the
conversation's content. Rewriting published history would change the commit
IDs that every clone, branch and workspace lock record (which pin commit
SHAs) refers to, for no gain in privacy. The fixture policy still holds for
every new commit: fixtures are synthetic, and identifiers copied from real
stores are replaced, as `25fb8c4ff86` did, not rewritten out of history.

Observed when it holds: `1f209a0473d` and `25fb8c4ff86` are ancestors of
`origin/dev` with those IDs, and searching the current tree for the original
ID finds nothing.

## Requirements

### R1 — Resolve every reasonable source reference (T1, T2, T3, T7)

For AntiGravity, the source argument of `convert`, `inspect`, `list` and
`migrate` accepts any of the following, and they all resolve to the same
copy of the conversation:

- a bare conversation ID (UUID);
- `…/conversations/<id>.db`, or the Antigravity IDE's sealed
  `…/conversations/<id>.pb`;
- `…/brain/<id>/` (directory or symlink);
- `…/brain/<id>/.system_generated/logs/transcript.jsonl` or
  `transcript_full.jsonl`.

The copy read is the most complete one (`AgyCopyCompleteness` in
`crates/ah-agents/src/agy_session/source.rs`; the research doc's "Reading a
conversation: which source" has the evidence): `transcript_full.jsonl`, then
the trajectory store (`conversations/<id>.db`, then `conversations/<id>.pb`),
then the lossy `transcript.jsonl`, and last a store file too short to hold a
trajectory. Falling back to the truncated transcript, which happens only when
neither of the first two exists, prints a lossy-input warning naming the
missing full file. `--require-full` turns that warning into an error.

A store is read step by step, never as JSONL (T1): each step is rendered as
the transcript record the mirror would hold for it and converted by the same
parser. A store is complete except for the steps `agy` cleared and any step it
does not hold yet; the reader fills those from the best transcript of the
conversation in the store's data root or any AntiGravity root beside it
(`crates/ah-agents/src/agy_session/overlay.rs`): a text field the store lacks
is taken from the transcript record of the same step and type, a cleared
planner step gets back the calls no store step records (matched by the step
that executed them, else their arguments, else their order among the calls
of their tool, so each call is announced exactly once), and a transcript-only
step is added. Such a record carries
`transcript_fill` (and `truncated_fields` for what the lossy transcript
elided, including fields an older `agy` cut without listing them, recognized
by the cut's exact shape), so reading the store over a lossy
transcript loses nothing and is not a lossy fallback. A store that cannot be
read is replaced by the transcript beside it, and the failure is counted. A
`.pb` is decrypted with the AES-256-GCM key the AntiGravity language server
compiles in; no Keychain item or user secret is involved. The research doc
("The trajectory stores") has the format. A transcript's database is also
read for one thing the transcript can lose: the call a cleared planner step
made, which the database records on the step that answers it.

A bare ID is searched for under every AntiGravity data root:
`~/.gemini/antigravity`, `~/.gemini/antigravity-cli`,
`~/.gemini/antigravity-ide` (the Antigravity IDE app's root), any root given
with `--agy-data-dir` (repeatable), and last `~/.gemini/antigravity-backup`
(where the IDE's demo mode moves its root). The `--app_data_dir` value of a
running `agy` process names its root. When the ID matches nothing, the error
lists the roots searched. Across roots the same rank applies: the most
complete copy, then one outside the demo-mode backup, then the most recently
modified. When two distinct transcripts tie on the first two, the error lists
the matches. A path reference is resolved in its own data root first, and a
more complete copy in another root replaces it, so that a path and a bare ID
read what directory discovery keeps.

Directory discovery follows a symlink when it points to a directory inside a
known data root, and reports each conversation once, under the copy its
data root keeps by the rule above. When several roots hold copies of one
conversation, discovery keeps the most complete copy, a copy outside the
demo-mode backup, and then the most recently modified copy
(`AgyCopyRank`); `ah session-file audit` counts the others as
`duplicate-copy`. With `--from <agent>`, a directory that holds no file that agent's
discovery accepts fails with an error naming the file names it accepts, for
example `expected transcript_full.jsonl or transcript.jsonl under brain/<id>/…`.

### R2 — Refuse input that is not what the parser expects (T1)

Before a JSONL-based parser starts, the input is sniffed. A SQLite header
(`SQLite format 3\0`) or a first non-empty line that is not a JSON object makes
the command fail before parsing begins. The error says what the file is and,
for AntiGravity, names the transcript that R1 resolves it to. Formats whose
native store really is SQLite (OpenCode, Goose's `sessions.db`, Cursor's
`store.db` and the Cursor IDE's `state.vscdb`, and ZCode's
`.zcode/cli/db/db.sqlite`) are exempt, as are the
formats read whole rather than line by line (a VS Code Copilot Chat session,
flat or replayed from its log, a Windsurf Cascade's sealed `.pb`, and Zed's
`threads.db`, legacy LMDB `data.mdb` and `*.zed.json` text threads).

A parse is a hard error when it yields zero events, or when more than half of
the non-empty lines fail to parse. Per-line parse failures are counted and
reported once in the summary, not logged one per line.

A record in the format's envelope whose type the parser does not know is
not a parse failure. The agent added the type after the parser was written.
The parser hands the record on as an unknown entry that keeps its raw line,
for the audit to report and an import to carry. Such a record is not a
conversation event either, so a file of only such records is still refused.
A line outside the envelope still fails to parse. So does a record of a known
type that does not deserialize. Today this is pinned for Codex: its envelope
is a string `type` with a `payload`, and its records are listed in
[docs/research/Codex-Session-File-Format.md](../docs/research/Codex-Session-File-Format.md)
under "Record types the reader does not know" and "Records that convert to
no event".

**Records not converted by design.** A record a reader knows and does not
convert is never dropped silently. Each such decision has a fixed reason
name, documented in the format's research doc. The reader either projects
the record to no event, or hands it on as an `Unknown` event that keeps its
raw line, and the import carries the raw record either way
(Fleet-Session-Archive.md, FSA3). The import audit counts the record as
`ignored` under its reason (`reason=<name>`, Fleet-Session-Archive.md §6).
So `unknown` stays "no reader recognises this", and a new record type or
kind shows up there until it is decided. The decisions, by format:

<!-- cspell:ignore atis ultrathink autoreact -->

| Format       | Records                                                                                                                                                                                                                                                                                                                                              | Reason                                                                                      | Why not converted                                                                                                                                                                                                                                                               |
| ------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code  | `summary`, `ai-title`, `agent-name`, `agent-setting` (2.1.280), `mode`, `permission-mode`, `cost-state`, `atis-latch`, `bridge-session`, `history-suppression`, `fork-context-ref`, `continued-in` (2.1.280), `last-prompt`, a `pr-link` without `prUrl`; the artifact panel's `frame-link`, `artifact-autoreact-ledger`, `artifact-comment-monitor` | `session-metadata`                                                                          | Session state outside the `parentUuid` thread that Claude Code replays on resume. `fork-context-ref` names a forked transcript's parent session and `continued-in` the session that continued this one; both are links between sessions for the import (FSA3), not conversation |
| Claude Code  | `file-history-snapshot`, `file-history-delta`                                                                                                                                                                                                                                                                                                        | `file-history`                                                                              | Undo checkpoints of edited files                                                                                                                                                                                                                                                |
| Claude Code  | `api-request`, `api-request-blob`, `api-request-shape`                                                                                                                                                                                                                                                                                               | `api-request-log`                                                                           | Copies and digests of the model requests, whose messages are the transcript's own records                                                                                                                                                                                       |
| Claude Code  | `queue-operation`                                                                                                                                                                                                                                                                                                                                    | `queue-log`                                                                                 | The input queue's log; what was delivered is a `user` record or a `queued_command` attachment, which convert                                                                                                                                                                    |
| Claude Code  | `system` of subtypes `informational`, `local_command`, `turn_duration`, `stop_hook_summary`, `api_error`, `scheduled_task_fire`, `away_summary`, `agents_killed`, `bridge_status`, `compact_boundary`, `model_refusal_fallback`, `model_refusal_no_fallback` (2.1.263)                                                                               | `ui-notice`                                                                                 | Status lines of Claude Code's UI, which the model does not see. A refusal notice is a canned warning; the refused response (an `assistant` record with `stop_reason` `refusal`) and, with a fallback, the retracted one stay in the file and convert as written                 |
| Claude Code  | `attachment` of kinds `instructions`, `nested_memory`, skill, tool, MCP and agent listings, `command_permissions`                                                                                                                                                                                                                                    | `instructions`                                                                              | The model's instructions                                                                                                                                                                                                                                                        |
| Claude Code  | `attachment` of kinds `file`, `compact_file_reference`, `edited_text_file`, `hook_*`, `task_status`, `task_reminder`, `goal_status`, `read_truncation_notice`, `plan_file_reference`, `diagnostics`                                                                                                                                                  | `injected-context`                                                                          | Context injected for the model next to a turn                                                                                                                                                                                                                                   |
| Claude Code  | `attachment` of kinds `date`, `date_change`, `environment`, `session_context`, `model`, `auto_mode`, `credential_org`, `remote_session_change`, reminders, `thinking_drop`, `thinking_stripped` (2.1.263), `prompt_snapshot`, `ultrathink_effort`, `plan_mode`, `plan_mode_exit`                                                                     | `runtime-state`                                                                             | Model and runtime state                                                                                                                                                                                                                                                         |
| Claude Code  | a `user` record of image blocks only; a `queued_command` without text                                                                                                                                                                                                                                                                                | `empty-content`                                                                             | No text to convert                                                                                                                                                                                                                                                              |
| Claude Code  | a record with a `uuid` whose line is identical to an earlier line of the same file                                                                                                                                                                                                                                                                   | `duplicate-record`                                                                          | Claude Code wrote the record again, whole; it keys messages by `uuid`, so the copy is the same message, converted at its first place ("A record written again" below)                                                                                                           |
| Codex        | the records in "Records that convert to no event"                                                                                                                                                                                                                                                                                                    | as listed there                                                                             | See the Codex research doc                                                                                                                                                                                                                                                      |
| Codex        | `event_msg/task_complete`, a `<turn_aborted>` fragment                                                                                                                                                                                                                                                                                               | `turn-boundary`                                                                             | The end of a turn; kept as `Unknown`                                                                                                                                                                                                                                            |
| Codex        | `event_msg/thread_rolled_back`                                                                                                                                                                                                                                                                                                                       | `rollback`                                                                                  | No AHR event represents a rollback; kept as `Unknown`                                                                                                                                                                                                                           |
| Codex        | `event_msg/error`                                                                                                                                                                                                                                                                                                                                    | `error-notice`                                                                              | An error Codex showed, neither side's message; kept as `Unknown`                                                                                                                                                                                                                |
| AntiGravity  | `SYSTEM_MESSAGE` (and the injected steps listed in its research doc)                                                                                                                                                                                                                                                                                 | `injected-context`                                                                          | Prompt scaffolding                                                                                                                                                                                                                                                              |
| AntiGravity  | `CHECKPOINT`                                                                                                                                                                                                                                                                                                                                         | `compaction-summary`                                                                        | A digest of earlier steps of the same conversation, which the transcript holds                                                                                                                                                                                                  |
| AntiGravity  | `ERROR_MESSAGE` that answers no call                                                                                                                                                                                                                                                                                                                 | `error-notice`                                                                              | A model-retry diagnostic; one that answers a call is its failed result                                                                                                                                                                                                          |
| AntiGravity  | `RETRIEVE_MEMORY` (Windsurf Cascades)                                                                                                                                                                                                                                                                                                                | `injected-context`                                                                          | A memory lookup; its payload holds counters only, and the memories reach the model as context                                                                                                                                                                                   |
| Gemini CLI   | `$set`, `$patch`, `$rewindTo`, `info`/`warning`/`error` notices, a message appended again that adds nothing, an empty message                                                                                                                                                                                                                        | `metadata-update`, `history-rewrite`, `rewind`, `notice`, `message-update`, `empty-message` | See specs/3rd-Party-Agents/Gemini-CLI.md, "Session file records"; `$patch` and `$rewindTo` are kept as `Unknown`                                                                                                                                                                |
| Grok         | `system`                                                                                                                                                                                                                                                                                                                                             | `instructions`                                                                              | The system prompt                                                                                                                                                                                                                                                               |
| Grok         | `reasoning` without summary text, `user` without text                                                                                                                                                                                                                                                                                                | `unreadable-reasoning`, `empty-content`                                                     | Only an encrypted body, or no text                                                                                                                                                                                                                                              |
| Muse         | `runtime.session.metadata` after the first, `run.model.configured`, `session.opened.observed`, `session.started`, `session.resumed`, `session.name.changed`, `session.end`, `runtime.session` kinds `agent_tree_initialized` and `security_mode`                                                                                                     | `session-metadata`                                                                          | Session identity and state beside the conversation; the first metadata record is the session header                                                                                                                                                                             |
| Muse         | the permission records of `session_permission_transaction` frames, `runtime.approval_reconfigure`                                                                                                                                                                                                                                                    | `runtime-state`                                                                             | The session's permission profile                                                                                                                                                                                                                                                |
| Muse         | `runtime.command_intake.*`, `runtime.user_intent.*`, `runtime.retained_fact`                                                                                                                                                                                                                                                                         | `queue-log`                                                                                 | The input queue; the prompt converts once, from the run's `started` event                                                                                                                                                                                                       |
| Muse         | task lifecycle (`runtime.session.task`, kind `task`), `tool_batch.effect.*`, `approval_wait.effect.*`, run events `model_completed`, `goal_usage_attribution`, `resource_usage_sampled`, `task_stream_linked`                                                                                                                                        | `telemetry`                                                                                 | Status and usage of calls whose call and result are the tool-call and result-batch records                                                                                                                                                                                      |
| Muse         | run events `model_request_configured`, `context_block_*`; `provider_request_options_configured`, `model_input_trace_recorded`, `model_response_created`                                                                                                                                                                                              | `instructions`, `api-request-log`                                                           | The model's instructions and request bookkeeping                                                                                                                                                                                                                                |
| Muse         | run events `hook_run_*`, `user_input_prompt_*`, kind `approval`; `reminder_*`, `skill_reminder_decision`; `terminal`; `run_fatal_error_classified`                                                                                                                                                                                                   | `ui-notice`, `injected-context`, `turn-boundary`, `error-notice`                            | Hook runs, question and approval prompts (the tool call and its result carry them), reminders, the end of a turn, a fatal error                                                                                                                                                 |
| Copilot      | `system.message`                                                                                                                                                                                                                                                                                                                                     | `instructions`                                                                              | The system prompt                                                                                                                                                                                                                                                               |
| Copilot      | `assistant.turn_start`, `assistant.turn_end`                                                                                                                                                                                                                                                                                                         | `ui-event`                                                                                  | Turn bookkeeping                                                                                                                                                                                                                                                                |
| Copilot      | `session.model_change`, `session.shutdown`                                                                                                                                                                                                                                                                                                           | `runtime-state`                                                                             | A model switch; the session's closing totals                                                                                                                                                                                                                                    |
| Copilot      | `session.error`                                                                                                                                                                                                                                                                                                                                      | `error-notice`                                                                              | An error Copilot showed                                                                                                                                                                                                                                                         |
| Copilot      | `assistant.message`, `assistant.reasoning` without text                                                                                                                                                                                                                                                                                              | `empty-content`                                                                             | No text to convert                                                                                                                                                                                                                                                              |
| Cursor       | `system` message                                                                                                                                                                                                                                                                                                                                     | `instructions`                                                                              | Cursor's system prompt                                                                                                                                                                                                                                                          |
| Cursor       | a user message that is only injected context (`<user_info>`, `<rules>`, `<git_status>`, …)                                                                                                                                                                                                                                                           | `injected-context`                                                                          | Context Cursor injects for the model; its own transcripts drop it too                                                                                                                                                                                                           |
| Cursor       | a compaction summary (`providerOptions.cursor.isSummary`)                                                                                                                                                                                                                                                                                            | `compaction-summary`                                                                        | The archived messages it summarizes are read instead                                                                                                                                                                                                                            |
| Cursor       | an assistant message of `redacted-reasoning` only; a message with no parts                                                                                                                                                                                                                                                                           | `unreadable-reasoning`, `empty-content`                                                     | Only an encrypted body, or nothing                                                                                                                                                                                                                                              |
| Cursor       | a model message no checkpoint references (`origin: "unreferenced"`)                                                                                                                                                                                                                                                                                  | `superseded`                                                                                | A retried or reverted turn, kept apart from the conversation                                                                                                                                                                                                                    |
| Cursor       | `subagent`; a transcript's `turn_ended`                                                                                                                                                                                                                                                                                                              | `session-metadata`, `turn-boundary`                                                         | A sub-agent's identity (its messages follow); the end of a turn                                                                                                                                                                                                                 |
| Copilot Chat | `textEditGroup`, `codeblockUri` (and the other edit parts of its research doc)                                                                                                                                                                                                                                                                       | `applied-edit`                                                                              | The edit a tool call or an edit-mode response applied; the call or the code block is the conversation                                                                                                                                                                           |
| Copilot Chat | `undoStop`                                                                                                                                                                                                                                                                                                                                           | `file-history`                                                                              | The editing session's undo checkpoint                                                                                                                                                                                                                                           |
| Copilot Chat | `prepareToolInvocation`, progress parts, `mcpServersStarting`, `confirmation`, `command`                                                                                                                                                                                                                                                             | `ui-notice`                                                                                 | The view's status lines and widgets; the invocation part that follows is the call                                                                                                                                                                                               |
| Copilot Chat | `warning` part, `result.errorDetails`                                                                                                                                                                                                                                                                                                                | `error-notice`                                                                              | An error or warning the chat view showed                                                                                                                                                                                                                                        |
| Copilot Chat | `contentReferences`                                                                                                                                                                                                                                                                                                                                  | `injected-context`                                                                          | The files given to the model as context                                                                                                                                                                                                                                         |
| Copilot Chat | an empty `thinking` part (the end of a reasoning block)                                                                                                                                                                                                                                                                                              | `empty-content`                                                                             | Nothing to convert                                                                                                                                                                                                                                                              |
| Zed          | `RedactedThinking`, a `Thinking` part without text                                                                                                                                                                                                                                                                                                   | `unreadable-reasoning`                                                                      | Reasoning the provider returned encrypted                                                                                                                                                                                                                                       |
| Zed          | `Resume`                                                                                                                                                                                                                                                                                                                                             | `turn-boundary`                                                                             | The "Continue where you left off" turn Zed sends when the user resumes a stopped turn                                                                                                                                                                                           |
| Zed          | `Compaction`                                                                                                                                                                                                                                                                                                                                         | `compaction-summary`                                                                        | A summary Zed inserts after the messages it summarizes, which the thread still holds and the reader converts                                                                                                                                                                    |
| Zed          | a legacy `system` message; a text thread's `system` message                                                                                                                                                                                                                                                                                          | `instructions`                                                                              | The model's instructions                                                                                                                                                                                                                                                        |
| Zed          | a text thread's slash command output section                                                                                                                                                                                                                                                                                                         | `injected-context`                                                                          | A file, page or other output a slash command inserted into the message                                                                                                                                                                                                          |
| Zed          | an empty user or agent message (a manual compaction's marker)                                                                                                                                                                                                                                                                                        | `empty-content`                                                                             | Nothing to convert                                                                                                                                                                                                                                                              |
| Qwen Code    | `system/ui_telemetry` (`systemPayload.uiEvent`)                                                                                                                                                                                                                                                                                                      | `telemetry`                                                                                 | Telemetry of an API response or a tool call (token counts, latency, status); the response, the call and its result are records of their own                                                                                                                                     |
| Qwen Code    | `system/attribution_snapshot`                                                                                                                                                                                                                                                                                                                        | `file-history`                                                                              | The checkpoint of the session's file states Qwen Code keeps to attribute edits to the agent                                                                                                                                                                                     |

Claude Code's `queued_command` attachment (a prompt the user typed, or a
background task's notification, that reached the model while a turn ran)
converts to a user message, and Grok's `backend_tool_call` (a tool the xAI
API ran itself) to a tool call and its result. Both used to be `Unknown`.

Claude Code's `pr-link` record (the pull request Claude Code linked the
session to) is session metadata, not a turn, but it is often the only place
the transcript names the PR, and finding the session behind a PR is what
the archive's index is for (Fleet-Session-Archive.md, Goal 2, §4). A
`pr-link` with a `prUrl` therefore converts to a `SessionHeader`, which the
AHR keeps as a `SessionInfo` event, that carries only metadata: its session
ID and cwd are empty, so it never stands for the session's identity
(`ObservedEventKind::names_session`), and its `metadata` holds `pr_url`,
`pr_number` and `pr_repository` (`ah_core::SESSION_INFO_PR_URL` and its
siblings). Because a Claude Code timeline has no `SessionInfo` that names the
session, the AHR import still writes one of its own from the source identity
(R3, R4). Every native writer skips `SessionInfo` events, so a conversion to
a native format does not carry the link; the AHR does.

Zero events means no record the source agent is known to write. A file whose
records are all the agent's own non-conversational ones has nothing to
convert, which is not an error: it reads as an empty session, with its
records counted and no conversation events. Telling such a file from the
wrong file, or the wrong `--agent`, takes the format's record vocabulary.
That vocabulary is pinned for five agents:

- **Claude Code:** its top-level `type` values, listed in
  [docs/research/Claude-Session-File-Format.md](../docs/research/Claude-Session-File-Format.md)
  under "Non-message records". So a Claude Code transcript of only `mode`,
  `permission-mode`, `cost-state`, `last-prompt`, `file-history-snapshot`,
  `agent-setting` or `system` records is an empty session (Claude Code
  2.1.280 writes one of each but the snapshot for a session that never got a
  prompt).
- **Codex:** the records listed in
  [docs/research/Codex-Session-File-Format.md](../docs/research/Codex-Session-File-Format.md)
  under "Records that convert to no event", and the records it carries raw by
  design (`task_complete`, `thread_rolled_back`, `error`, `<turn_aborted>`).
  The rollout must also hold its `session_meta` header, which is what says
  the file is a Codex rollout. So a rollout of its header and the injected
  `AGENTS.md` instructions and environment context, which Codex writes for a
  session that never got a prompt, is an empty session (FSA8: 1,863 such
  rollouts of `cli_version` 0.0.0 on one host). A record of the user's
  input is never in that vocabulary, even when it converts to no event: an
  `event_msg/user_message` (the UI copy of a prompt, which converts from the
  `response_item` Codex persists before it) or a user message that is not
  only injected context (a prompt of images only). A rollout with no
  conversation event that holds one has lost or could not convert a prompt,
  and is refused.
- **Muse:** its reader names a reason for every record it knows and does not
  convert, and hands on any other as an `Unknown` event
  ([docs/research/Muse-Session-File-Format.md](../docs/research/Muse-Session-File-Format.md)).
  So a log whose only event is its `runtime.session.metadata` header (a
  session opened, named and closed without a turn) is an empty session.
- **Grok:** its reader converts or names a reason for every record type it
  knows and hands any other on as `Unknown`. So a `chat_history.jsonl` of
  its `system` record and the skill and memory listing Grok writes before
  the user's first prompt is an empty session.
- **Gemini CLI:** its reader converts every record shape Gemini CLI writes,
  names a reason for each that converts to no event (a metadata update, a
  rewind, a history rewrite, a notice) and hands any other on as `Unknown`
  ([specs/3rd-Party-Agents/Gemini-CLI.md](3rd-Party-Agents/Gemini-CLI.md)).
  The file must also start with its metadata record (`sessionId`,
  `projectHash`), which is what says it is a Gemini CLI session. So a file
  of that record alone, which Gemini CLI writes for a session that never got
  a prompt, is an empty session (FSA8: four on one host). A `user` or
  `gemini` message is never in that vocabulary, even when it converts to no
  event (a prompt of an image only): a file with no conversation event that
  holds one has lost a message, and is refused.

A session file of no bytes at all, which an agent created and never wrote,
has no record to convert and is an empty session too (FSA8: two Codex
rollouts and one Goose log on one host). A file whose only line is still
being written, with no newline yet, is not: its record is not complete.

A file of records the agent does not write is still refused. For every other
agent, zero conversation events remains a refusal until fixtures pin that
agent's non-conversational records too. Example: an AntiGravity transcript of
only `SYSTEM_MESSAGE` scaffolding.

A session of a store, which the store itself identifies (an AntiGravity
trajectory store, a Goose or OpenCode session row), and whose store holds no
record of it, is an empty session too: an AntiGravity conversation whose
trajectory never got a step holds its `trajectory_meta` row and no `steps`.
A store that holds no session at all (a ZCode `db.sqlite` before its
first session, with its schema and nothing else) has nothing to import and
is not a session either: discovery leaves it out as `empty-store`. Until
ZCode's store is planned session by session, it is read as one source, its
most recently updated session, and is an empty session when that session
holds no message.

An empty session has nothing to import. `ah session import <file>` refuses it
with a message that says so (not "is this the right file"), and
`ah session import --upload` reports it `excluded` with the reason `empty`
(Fleet-Session-Archive.md §3 "Exclusions"); the import audit counts it
`empty`.

A read of a native file is deterministic: the same file always yields the
same events, however loaded the host is. The parser reads the file once, to
its end. Nothing about the result depends on wall-clock time: the read never
ends because the parser has been quiet for a while. Records the parser holds
back are released, in file order, before the read returns. Two examples:

- Claude Code records whose `parentUuid` names a record the file does not
  hold, such as a sub-agent transcript's first record or a resumed or
  compacted session's root.
- A last line without a newline, which stays unread.

A record whose parent comes later in the same file still waits for it, so
the causal order of Claude Code's inverted batches is restored. A parser
that stops before the end of the input, such as a SQLite store that cannot
be scanned, fails the read rather than returning a prefix of the session.
A source that cannot be opened and read (missing, a directory, or not
readable by the user) fails the read at once: a live watcher waits for such
a source to become readable, and a complete one never will.
Live tailing of a file an agent is still writing keeps its time-bounded
holds. Ending a live watch follows the same stop contract as a one-shot
read, without the clock-free gate. The consumer is the recorder or the in-VM
recording's final replay. It stops the watcher once the watcher has read its
source to the end (the recorder also once its own deadline passes), and reads
the channel until it closes. So the records the causal gate still holds at
stop reach the recording, in file order
([AHR-Event-Fusion.md](AHR-Event-Fusion.md), "Ending a watch").

A record can hold several events, and a reader yields every one of them,
in the record's order. A Claude Code record's `message.content` holds any
number of blocks: each `tool_use` is a call, each `tool_result` a result,
non-empty thinking a thinking message and text a message; adjacent text
blocks join, as do adjacent thinking blocks. Blocks the reader does not
know (an image) and redacted thinking (no text) yield nothing. The events
of one record keep the record's position, and the causal gate holds and
releases them as a unit, before the records that hang from it. A consumer
that tells events apart across reads (the in-VM recording, which replays a
file it partly uploaded live) does so by the record's position and the
event's place in the record, not by the position alone
([docs/research/Claude-Session-File-Format.md](../docs/research/Claude-Session-File-Format.md),
"Records with several content blocks").

A failed call's result carries the failure message and is marked failed
(`ToolResult.is_error`), wherever the source keeps the message: OpenCode
keeps it in a tool part's `state.error`, not in `state.output`
([docs/research/OpenCode-Session-File-Format.md](../docs/research/OpenCode-Session-File-Format.md),
"Tool parts"). A writer writes a failed call in its target's own shape.

A tool result completes the call that has its ID, wherever the call stands
in the read. Every parser gives a call and its result the same ID, the
source's own call ID (OpenCode: the part's `callID`; Claude Code:
`tool_use.id` and `tool_use_id`). A result can come before its call: Claude
Code's causal gate orders records only along `parentUuid`, and a result
need not hang from the record that carries its call. Such a result waits
for the later call with its ID, which takes it on arrival. Only as many
results wait as there are calls with that ID still ahead, so a duplicate
result never takes a later call's own result. AntiGravity results never
wait: their IDs are positional, and a later call with the same ID is a
different call. Nor does a result with an empty ID, which a reader gives a
call and its result when the source names neither (a Gemini or Qwen call
without an `id`): every such call shares it.

A result that finds no call waiting for it although a call of the read has
its ID is a further output of that call, which already took a result. It
is kept at its own place in the same shape as below, but named after the
call's tool, and it is not an orphan: its call converted. Codex's code mode
(0.156 on) writes each later output of a running `exec` cell, its
`notify`, as one more `custom_tool_call_output` with the cell's call ID;
Claude Code 2.1 writes a second result for a call whose first result was an
error. Only AntiGravity's positional IDs are left out, since a repeated ID
there is a different call. A result record Claude Code writes again whole
(the same `uuid`) is not a further output: it converts once (next
paragraph).

**A record written again.** Claude Code 2.1 (2.1.220 and 2.1.280 seen)
sometimes appends a transcript record a second time, whole: the same `uuid`
and `parentUuid`, often thousands of lines after the first copy. Claude
Code keys a transcript's messages by `uuid` when it loads one, so the copy
is the same message. A Claude Code record that carries a `uuid` and whose
line is identical to an earlier line of the same file converts once, at its
first place: the reader hands the copy on as one `Unknown` event that keeps
its raw line, and the import audit counts it as `ignored` under
`duplicate-record`. Only an identical line is a copy. The fleet's copies
were identified by `uuid` and `parentUuid` alone, and nothing shows that a
record reusing an earlier `uuid` with other content is the same message, so
such a record converts as written: treating it as a copy would drop its
content, while converting it at worst holds a message twice. A watch that starts
after a prefix of the file (from its end, or from a byte offset, as when a
resumed transcript is followed from its length) treats the prefix's records
as converted, since they converted before it. The copy is not a link of the
`parentUuid` chain (its first copy is), so the causal gate passes it in file
order.

A result whose ID no call of the read has is kept, not dropped. It becomes
a tool result without its call, at the result's own place: a
`ToolExecution` whose `args` is `{"tool_execution_id": <call ID>}` and whose
tool name is the source's, or `unknown` when the source does not name it
(Claude Code does not). This is the shape a REST `tool_result` event takes
in the same conversion. Its call is in another file of the same
conversation:

- for a Claude Code sub-agent transcript
  (`<project>/<session-id>/subagents/agent-<agent-id>.jsonl`), the parent
  session's `<project>/<session-id>.jsonl`;
- for a forked one, the session its `fork-context-ref` record names
  (`parentSessionId`);
- for a resumed or compacted session, the earlier session's file.

- for a Claude Code transcript whose writer removed the record of the call:
  Claude Code deletes the messages of a streaming attempt it abandons from
  the file (it "tombstones" them), and the result of a call whose tool had
  already started can be written after that, so no file holds the call.

A reader that holds both files reconciles the result with its call by that
ID. A conversion of the one file to another agent writes it as a call named
`unknown` followed by its result.

When the source names the record that held the call and the file does not
hold that record, the result also says so: its `args` gain
`"call_location": "outside-this-file"` and `"call_record": <the record's
ID>` (`ah_core::CALL_OUTSIDE_THIS_FILE`). Claude Code 2.1.170 and later
name it on every tool-result record (`sourceToolAssistantUUID`). The
import audit counts such a result as `result-call-outside-file`, and any
other result without its call as `orphan-tool-result`
(Fleet-Session-Archive.md §6): an orphan is one whose call nothing
explains.

### R3 — Session identity comes from the source (T4)

The session ID is taken from, in order:

1. `--session-id <id>`;
2. the source's native metadata;
3. a per-agent path rule. For AntiGravity this is the `<id>` component of
   `brain/<id>/` or `conversations/<id>.db` (or `.pb`).

It is never taken from a generic file stem such as `transcript`,
`transcript_full`, `chat_history` or `events`. A target that requires a UUID
session ID (Claude Code; check each writer) keeps the source ID when it is a
UUID, and otherwise gets a fresh v4 UUID that is reported in the output and the
JSON result. OpenCode, which refuses a session ID without the `ses` prefix,
gets the same treatment with a fresh `ses_…` ID made the way opencode makes
one. When `--output` names a directory, the file is named
`<session-id>.<ext>`. When it names a file for a target whose store is keyed by
file stem (Claude Code), a stem that differs from the session ID is an error.

### R4 — Working directory comes from the source (T5)

The working directory is taken from, in order:

1. `--cwd <dir>`;
2. the source's native metadata. For AntiGravity this is the workspace
   `file://` URI in the conversation database's `trajectory_metadata_blob`
   (protobuf; decode the field properly, do not use `strings`). When the
   database records no workspace at all, it is the `workspace` of the
   entries of `agy`'s prompt history (`history.jsonl`, the data root's and
   the CLI's) whose `conversationId` is the conversation's, if they all name
   one absolute directory; entries that disagree give none, with a warning
   (FSA2w: two `antigravity-cli` conversations on eli-pc recorded their
   workspace only there);
3. otherwise, an error for any target whose store is keyed by working
   directory (Claude Code). The error names `--cwd`.

The process working directory is never used implicitly. When the source
records more than one workspace, the error lists them and asks for `--cwd`;
spellings of one directory (`C:/w/p`, as OpenCode writes it, and `C:\w\p`)
are one workspace. The resolved directory must exist, unless
`--allow-missing-cwd` is given.

A session is converted wherever it is imported or resumed, not only on the
host that recorded it, so a recorded working directory is read in the path
form of the OS that wrote it, never by the host's rules
(`ah_core::path_forms`): `C:\w\p`, `C:/w/p`, `\\server\share\p` and
`\\?\C:\w\p` are absolute on Linux, `/home/u/p` is absolute on Windows, and
`C:rel`, `\rel` and `rel/p` are relative everywhere. A Windows directory read
on Linux, or a POSIX one read on Windows, is therefore a missing directory
(`--allow-missing-cwd`), not a relative one, and it is missing even where the
host would resolve it to a directory (against the process working directory,
or the current drive). AntiGravity workspace URIs are decoded the same way:
`file:///c:/w/p` and `file:///c%3A/w/p` are `c:\w\p`, `file://server/share/p`
is `\\server\share\p`, and `file:///home/u/p` is `/home/u/p`, whatever the
host.

### R5 — `ah session migrate`: one command, installed and resumable (T6, T10)

```
ah session migrate <source-ref> --to <agent> [--from <agent>] [--session-id <id>] [--cwd <dir>]
                   [--dry-run] [--verify] [--rearm-prompt-file <path>]
```

The command resolves the source (R1–R4), converts it, and **installs** the
result into the target agent's native store. For Claude Code that is
`$CLAUDE_CONFIG_DIR/projects/<slug>/<session-id>.jsonl`, with
`CLAUDE_CONFIG_DIR` defaulting to `~/.claude`. `<slug>` is Claude Code's
project-directory encoding of the canonical working directory: every character
other than ASCII letters and digits becomes `-`. This encoding is separate from
`claude_project_key`, which returns the raw path used for trust configuration.

It then prints:

- the installed path;
- the exact resume command, for example
  `cd '<cwd>' && claude --resume <session-id>`, followed by the re-arm prompt
  when R7 produced one;
- the R7 live-state report.

Rules:

- An existing session with the same ID in the target store is never
  overwritten. The command fails and suggests `--session-id`.
- `--dry-run` prints everything above without writing anything.
- The writer stamps the target agent's installed version (`claude --version`)
  unless `--target-version` is given. The fixed `1.0.0` default is removed.
- Every assistant record the Claude Code writer emits carries
  `message.model`: the source's model when it records one, otherwise
  `"<synthetic>"`, the value Claude Code itself stamps on assistant messages
  no model produced (a real model name is never invented). Claude Code
  2.1.195 hangs forever resuming a session in which an assistant record lacks
  `message.model`; 2.1.300 does not.
- `--verify` runs the target agent non-interactively against the installed
  file, without persisting anything, and requires that it loads the history.
  For Claude Code that is `claude -p --resume <id> --fork-session
--no-session-persistence <probe>`. Verification is opt-in, and the help text
  says it may cost model tokens.

  For Claude Code, verification judges `claude`'s own behavior and never a
  model's answer. The bytes to be installed are placed into a temporary
  store (same `projects/<slug>/<id>.jsonl` placement), and `claude` runs in
  the session's working directory with that store as `CLAUDE_CONFIG_DIR`, a
  temporary `HOME`, a cleared environment, a dummy API key, and its model
  endpoint (`ANTHROPIC_BASE_URL`, also passed through `--settings` so that
  project settings cannot override it) pointed at a loopback endpoint in
  `ah` that answers every request with a fixed reply. Every proxy variable
  points at a blocking proxy in `ah` that refuses any destination but
  loopback. Administrator-managed settings cannot be switched off, so
  verification refuses to run when the managed settings files (or, on
  macOS, the managed preferences) set model routing, credentials or proxies,
  or cannot be read. The session verifies when `claude` exits successfully
  and a request it sent carries both the first and the last message of the
  session, each starting a text of the request other than the probe.
  `No conversation found`, a failure, a request refused by the blocking
  proxy, no request at all, a request missing either message, or a `claude`
  still running after a bounded time (180 s; it is killed) fails the
  command. Verification runs before installing, so a failure installs
  nothing, and it also works with `--dry-run`. After a real install, the
  installed file is read back and must equal the verified bytes. Nothing is
  sent to a model, except through managed settings `ah` cannot read (such
  as a Windows registry policy) that also set a proxy; then the check fails,
  and that request may cost tokens.

- `ah session-file convert` gains the R1–R4 behavior but stays a file-to-file
  primitive. Its help text points to `ah session migrate` for installing.

### R6 — Warn when the source is still live (T9)

Before installing, `migrate` checks whether the source conversation is still
held by a running agent. For AntiGravity, that means an `agy` process whose
arguments name the conversation, or a held `presence/<id>.lock`. If it is, the
output says the copy is a fork of a live conversation, that history added to
the source afterwards will not reach the copy, and that the source should be
stopped before the copy is used for anything but reading. When the copy has
recurring schedules to re-arm (R7), it also says that they still run under the
source, so a resume with the re-arm prompt before the source stops runs each of
them twice. A source agent is never stopped automatically.

### R7 — Carry live state over, or report what was dropped (T8)

The converter extracts the source's still-active scheduled and background work.
For AntiGravity:

- a recurring schedule is a `schedule` call with `CronExpression` whose
  background task, announced in a later `GENERIC` step as
  `background task with task id: <id>`, still has status `RUNNING` and was not
  ended by a later `manage_task` `kill` of that ID;
- a one-shot wait is a `schedule` call with `DurationSeconds` and
  `TimerCondition`, under the same liveness rule;
- a background command is a `run_command` whose task is still `RUNNING`.

The extraction reads the authoritative `steps.status` from the conversation
database when it is available, and the transcript otherwise.

Every extracted item appears in the text output and in the JSON result, as
`live_state[]` with `kind`, `schedule`, `prompt`, `source_task_id` and
`disposition`. When the target is Claude Code, the items map as follows:

| Source item                               | Disposition | Re-arm                                                                                                                                               |
| ----------------------------------------- | ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| recurring cron                            | `rearm`     | an instruction to create it with `CronCreate`, carrying the same cron expression and prompt, and noting the target's 7-day expiry for recurring jobs |
| one-shot wait on a source background task | `dropped`   | none: the task belongs to the source agent's process                                                                                                 |
| background command                        | `dropped`   | none. The report names the command and, when the source still runs, says the process may still be alive under it                                     |

The re-arm instructions are assembled into one prompt. It states that the
session was migrated from `<agent>`, lists what to re-create, and says what
was dropped. `migrate` prints it as part of the resume command (Claude Code
accepts a prompt argument after `--resume`) and writes it to
`--rearm-prompt-file` when given. The prompt is **not** injected into the
session file: a re-arm must run against the live session, and an injected user
turn would only sit there until the operator typed something. The converter
never writes Claude Code's `scheduled_tasks.json`, whose schema is
undocumented.

### R8 — Report fidelity honestly

The text and JSON results always include:

- parsed and skipped event counts;
- whether the input was the lossy transcript;
- the session-ID and working-directory sources (`flag`, `metadata`, `path`);
- the live-state report.

Tool calls keep their source tool names, such as `view_file` or
`run_command`. The summary notes this, so that no one mistakes them for the
target's tools.

## Non-goals

- Mapping source tool names to target tool names.
- Writing Cursor sessions. Cursor is a read-only source, as Copilot is
  (`convert --to cursor` is refused): resuming in `cursor-agent` needs its
  `store.db` checkpoint and turn structure, which no requirement here asks
  for ([docs/research/Cursor-Session-File-Format.md](../docs/research/Cursor-Session-File-Format.md),
  "Writing").
- Writing VS Code Copilot Chat sessions and Windsurf Cascades. Both are
  read-only sources (`convert --to copilot-chat` and `--to windsurf` are
  refused): the editors reopen them from their own stores
  ([docs/research/VSCode-Copilot-Chat-Session-Format.md](../docs/research/VSCode-Copilot-Chat-Session-Format.md),
  [docs/research/Windsurf-Session-Format.md](../docs/research/Windsurf-Session-Format.md)).
- Writing Muse Code session logs. Muse is a read-only source
  (`convert --to muse` is refused): its transaction frames carry a content
  hash whose input is unknown, and a Muse conversation is forked or resumed
  through its MSP session host
  ([docs/research/Muse-Session-File-Format.md](../docs/research/Muse-Session-File-Format.md)).
- Writing Zed threads. Zed is a read-only source (`convert --to zed` is
  refused): Zed reopens a thread from its own `threads.db`
  ([docs/research/Zed-Agent-Thread-Format.md](../docs/research/Zed-Agent-Thread-Format.md)).
  The threads of Zed's abandoned bincode store (`threads-db.0.mdb`) are
  counted by the audit, not read. This is a permanent non-goal, not pending
  work: Zed gave the store up in commit `81ff6f7a3c6f`, and its bincode has
  no field names to read it by
  ([docs/research/Zed-Agent-Thread-Format.md](../docs/research/Zed-Agent-Thread-Format.md),
  "Whether a reader is needed").
- Migrating sub-agent conversations: AntiGravity `invoke_subagent` children
  remain separate conversations.
- Live two-way sync between agents.
- Stopping the source agent.

## Verification outline

Fixtures are synthetic, built from the documented AntiGravity layout. Do not
copy real conversations into fixtures: they contain private history. A
failure found on a real store, for example by the import audit of
[Fleet-Session-Archive.md](Fleet-Session-Archive.md) §6, is reproduced from
its structural signature (record type, field path, agent version), never from
its content. Each fixture provides:

- a `brain/<uuid>/.system_generated/logs/` with both a truncated
  `transcript.jsonl` and a `transcript_full.jsonl`;
- `conversations/<uuid>.db`, a real SQLite file with a `trajectory_metadata_blob`
  carrying a workspace URI and a `steps` table with statuses;
- the `antigravity-cli/brain/<uuid>` symlink layout;
- schedules in each liveness state: running cron, killed cron, finished
  one-shot, running one-shot, running background command.

The resume test runs the real `claude` binary against a temporary
`CLAUDE_CONFIG_DIR`, pointed at the repository's scenario mock LLM server, so
that it costs no tokens.

## Implementation

All in this repository:

- Source resolution, data roots and running-`agy` detection (R1):
  [agy_session/source.rs](../crates/ah-agents/src/agy_session/source.rs).
  Conversation metadata (workspace URIs, step statuses):
  [agy_session/metadata.rs](../crates/ah-agents/src/agy_session/metadata.rs).
- Identity, working directory and the fidelity report (R3, R4, R8):
  [session_identity.rs](../crates/ah-agents/src/session_identity.rs).
- Live state (R7):
  [agy_session/live_state.rs](../crates/ah-agents/src/agy_session/live_state.rs)
  and [session_live_state.rs](../crates/ah-agents/src/session_live_state.rs).
  Live source (R6):
  [agy_session/live_source.rs](../crates/ah-agents/src/agy_session/live_source.rs).
- Claude Code store, slug, install and resume command (R5):
  [claude_code/session_store.rs](../crates/ah-agents/src/claude_code/session_store.rs).
  Installed version:
  [claude_code/installed_version.rs](../crates/ah-agents/src/claude_code/installed_version.rs).
  Verification:
  [claude_code/session_verify.rs](../crates/ah-agents/src/claude_code/session_verify.rs).
- One-shot reads of a complete file (R2):
  [session_watchers/one_shot.rs](../crates/ah-agents/src/session_watchers/one_shot.rs)
  (`read_complete_session_file`, `holds_recognized_records`), with the
  watchers' `prepare_complete_read` / `has_read_to_end`, and
  `stop_and_drain` in
  [session_watchers/mod.rs](../crates/ah-agents/src/session_watchers/mod.rs),
  which one-shot reads and live consumers share to end a watch. Its tests
  are in
  [one_shot_tests.rs](../crates/ah-agents/src/session_watchers/one_shot_tests.rs).
- Cursor's stores (the CLI `store.db`, agent transcripts, the IDE
  `state.vscdb`) and the one-copy-per-conversation rule:
  [cursor_session/](../crates/ah-agents/src/cursor_session/), converted by
  [session_watchers/cursor.rs](../crates/ah-agents/src/session_watchers/cursor.rs).
- VS Code Copilot Chat sessions (the flat document, the mutation log, the
  one-copy-per-session rule): [copilot_chat_session/](../crates/ah-agents/src/copilot_chat_session/),
  converted by [session_watchers/copilot_chat.rs](../crates/ah-agents/src/session_watchers/copilot_chat.rs).
- Windsurf Cascades: [windsurf_session.rs](../crates/ah-agents/src/windsurf_session.rs),
  converted by the AntiGravity watcher (`AntiGravitySessionWatcher::for_windsurf`).
- Zed threads (`threads.db`, the legacy LMDB store read by a pure-Rust parser,
  text threads): [zed_session/](../crates/ah-agents/src/zed_session/), converted by
  [session_watchers/zed.rs](../crates/ah-agents/src/session_watchers/zed.rs).
  It and the Copilot Chat watcher share
  [session_watchers/rendered.rs](../crates/ah-agents/src/session_watchers/rendered.rs),
  the watcher of a session read whole and rendered as records.
- CLI: [session_file_cmd.rs](../crates/ah-cli/src/session_file_cmd.rs)
  (`ah session-file`: resolution, sniffing, conversion) and
  [session_migrate_cmd.rs](../crates/ah-cli/src/session_migrate_cmd.rs)
  (`ah session migrate`).

## Key Integration Tests

All in
[session_migration_cli.rs](../crates/ah-cli/tests/session_migration_cli.rs),
against the real `ah` binary and the synthetic fixture
[agy_fixture.rs](../crates/ah-cli/tests/common/agy_fixture.rs), each with a
temporary `HOME` and `CLAUDE_CONFIG_DIR`:

- `test_t1_*` to `test_t10_*`: one test per trap, asserting the behavior the
  matching requirement demands.
- `test_r1_*` to `test_r8_*` and `test_migrate_*`: the requirement details no
  trap covers, such as bare-ID errors, sniffing exemptions, identity
  precedence, `--dry-run`, shell quoting, the presence lock and the re-arm
  prompt file.
- `e2e_migrated_agy_session_resumes_in_real_claude`: migrates the fixture
  and resumes it with the real `claude -p --resume <id> --fork-session
--no-session-persistence <probe>` against the scenario mock LLM
  (`llm-api-proxy test-server`). It asserts that the logged request carries
  the fixture's first user message and a tool result before the probe. Its
  negative control is a file whose stem differs from its `sessionId`, which
  `claude` does not find.
- `test_r5_verify_*`: `--verify` with the real `claude`, both passing and
  given a truncated copy, and with a stand-in that does not find the
  session.

## Cross-references

- [Federated-Session-Search.md](Federated-Session-Search.md): native session
  discovery and the `ah session-file` row this spec refines.
- [Agent-Session-Supervision.md](Agent-Session-Supervision.md): §7.3, the
  `AhrImportCapability` converter reuse this spec serves.
- [Fleet-Session-Archive.md](Fleet-Session-Archive.md): import of native
  sessions into the server as recorded sessions, with these converters; its
  audit of real stores feeds failure classes back as synthetic fixtures.
- [docs/research/AntiGravity-Session-File-Format.md](../docs/research/AntiGravity-Session-File-Format.md):
  the AntiGravity on-disk layout.
