# AntiGravity CLI (`agy`) Session File Format

Status: RESEARCH — derived empirically from `agy` 1.1.5 on macOS by decoding a
real installation (44,481 transcript entries across 30 conversations, plus the
SQLite trajectory stores), and from isolated headless 1.0.15/1.1.10 sessions on
Linux. Nothing here is taken from vendor documentation; `agy` publishes none.
Re-run the extraction in
`PoC/antigravity-spike/` after every `agy` version bump.

> [!IMPORTANT]
> An earlier revision of the AntiGravity integration assumed sessions lived at
> `~/.antigravity/sessions/<session-id>/transcript.jsonl`. **That directory does
> not exist in any `agy` installation.** `agy` keeps _all_ of its state under
> `~/.gemini/`. The corrected locations are below.

## On-disk layout

`agy` stores nothing under `~/.antigravity`. Everything lives beneath
`~/.gemini` (or `$GEMINI_DIR`). Conversations live in a **data root**,
`~/.gemini/<root>`, named by `agy`'s `--app_data_dir` flag:

| Path                                                                                    | Role                                                |
| --------------------------------------------------------------------------------------- | --------------------------------------------------- |
| `~/.gemini/antigravity-cli/antigravity-oauth-token`                                     | Credentials (see below)                             |
| `~/.gemini/antigravity-cli/history.jsonl`                                               | Cross-conversation prompt history                   |
| `~/.gemini/antigravity-cli/cache/conversation_metadata.json`                            | Conversation-to-workspace metadata                  |
| `~/.gemini/antigravity-cli/agy[-<AH-session-id>].log`                                   | CLI diagnostics and conversation/project binding    |
| `~/.gemini/<root>/conversations/<conversation-id>.db`                                   | SQLite trajectory store (authoritative)             |
| `~/.gemini/<root>/brain/<conversation-id>/.system_generated/logs/transcript_full.jsonl` | Complete transcript mirror (what conversion parses) |
| `~/.gemini/<root>/brain/<conversation-id>/.system_generated/logs/transcript.jsonl`      | **Lossy** transcript mirror: long fields elided     |
| `~/.gemini/<root>/presence/<conversation-id>.lock`                                      | `flock`ed while an `agy` owns the conversation      |
| `~/.gemini/antigravity-cli/cache/onboarding.json`                                       | Onboarding completion flags                         |
| `~/.gemini/config/config.json`                                                          | User settings (`{"userSettings": {...}}`)           |
| `~/.gemini/config/mcp_config.json`                                                      | MCP server registrations                            |
| `~/.gemini/config/projects/<project-uuid>.json`, `~/.gemini/projects.json`              | Project registry (shared with the Antigravity GUI)  |

### Data roots: `antigravity-cli` and `antigravity`

Two layouts occur in practice (observed with `agy` 1.3.6 on macOS, 2026-10):

- **Default** (no `--app_data_dir`): `<root>` is `antigravity-cli`, and
  `~/.gemini/antigravity-cli/brain/<id>/` and `conversations/` are real
  directories.
- **`--app_data_dir=antigravity`**: `<root>` is `antigravity`, so the
  conversation lives at `~/.gemini/antigravity/brain/<id>/` and
  `~/.gemini/antigravity/conversations/<id>.db`, and
  `~/.gemini/antigravity-cli/brain/<id>` is a **symlink** into it. Discovery
  that skips symlinks and scans only `antigravity-cli` sees nothing.

Any other `--app_data_dir` value names another root under `~/.gemini`
(an absolute value is used as is). Agent Harbor's session-file tooling
searches `antigravity`, `antigravity-cli`, every root given with
`--agy-data-dir`, and the `--app_data_dir` of every running `agy` that shares
the caller's Gemini home; directory discovery follows a symlink only when it
points into one of those roots, and reports each conversation once
(`specs/Native-Session-Migration.md` R1).

### Which transcript is lossy

Each `brain/<id>/.system_generated/logs/` holds two transcripts with the same
steps (one line per step). `transcript.jsonl` **elides long fields** and lists
the elided names in `truncated_fields`; `transcript_full.jsonl` keeps the
complete content. For one real conversation they were 8.1 MB and 17.7 MB with
the same 4,003 steps. Conversion and migration therefore read
`transcript_full.jsonl` and fall back to `transcript.jsonl` only with a
lossy-input warning (`--require-full` refuses the fallback).

The live recorder (`session_watchers/recorder_ingest.rs`) applies the same
precedence when it picks the file to tail: `transcript_full.jsonl` when its
discovery scan finds it, else `transcript.jsonl` with a lossy-recording
warning. Ownership is proved the same way for either file, and a scan keeps
one transcript per conversation, so the second file is never a second session.
A `transcript_full.jsonl` that appears only after the recorder started tailing
`transcript.jsonl` is reported and ignored: the recorder finishes on the lossy
file rather than switch, because the other file's watcher would replay every
step already recorded.

The in-VM guest upload (`crates/ah-cli/src/server/in_vm_local_services.rs`,
`find_vm_native_session_files`) follows the same rules through the shared
`keep_one_transcript_per_conversation` helper in
`crates/ah-agents/src/agy_session/source.rs`. Both file names are accepted, and
each conversation is uploaded once: from `transcript_full.jsonl` when it is
present, otherwise from `transcript.jsonl`. A transcript whose events the live
watchers already uploaded is pinned, and the final replay sweep reads that same
file rather than its sibling. When the sweep runs in the dropped-privilege
reader child, the parent passes the pinned paths with `--pinned-path`. Every
path is uploaded as its own event stream, deduplicated by
`(path, byte offset)`, so uploading both siblings would count every step
twice.

Write pacing was observed structurally (file metadata and line counts only)
on 2026-10-17, on the only conversation with transcripts in a local macOS
`agy` installation (a two-step conversation written 2026-10-15):
`transcript.jsonl` was created 0.4 ms before `transcript_full.jsonl`, the two
were last modified 1.3 ms apart (lossy first), and they held the same number
of lines. That is consistent with `agy` writing each step to the lossy file
and then to the full one. The recorder polls every 150 ms and needs two
consecutive scans with the same file identity before it tails a file, so with
that pacing it sees both files and tails the full one. The late-appearance
path covers a release that does not keep the two in step. A live session with
a long tool output, where the full line is much larger than the elided one,
has not been measured.

`<conversation-id>` is a v4 UUID. It is _not_ derived from the working
directory — unlike Claude Code or Grok, `agy` does not encode the cwd into the
session path. The cwd association is recorded inside the trajectory instead:
the conversation database's `trajectory_metadata_blob` (see below), and
`history.jsonl` carries a `workspace` field per prompt.

Headless behavior differs from the GUI and has varied by release. In isolated
`--print` runs, both `agy` 1.0.15 and 1.1.10 wrote the transcript but omitted
`history.jsonl` and `cache/conversation_metadata.json`. They did write an exact
conversation UUID → project UUID transition to the configured `--log-file`, and
the corresponding `config/projects/<project-uuid>.json` records the workspace
URI. Recorder ownership therefore uses a bounded, stability-checked chain from
the transcript UUID through that log transition to the project registry. It can
also use the metadata cache or prompt history when a release writes them; all
vendor-owned sources that are present must agree. A recent transcript timestamp
or a model-supplied tool `Cwd` is never accepted as ownership proof.

#### Forks

An AntiGravity fork written by the session forker
(`crates/ah-core/src/session_forker.rs`) is named `transcript_full.jsonl`.
The session writer elides nothing, so the fork is a complete transcript, not a
lossy fallback. Naming it `transcript.jsonl` would make every AH reader report
it as lossy and `--require-full` refuse it.

The name does not change how `agy` resumes. This was checked on 2026-10-17
against the strings of the local `agy` 1.3.6 binary (structure only: no session
was started, and `agy --help` hung under an empty `HOME` the way
`agy --version` did, so it was killed):

- resuming is by ID. The flag help reads "Resume a previous conversation by
  ID", the launcher formats `agy --conversation=%s`, and an unknown ID yields
  "Conversation %s not found, ignoring --conversation flag". No help text
  describes resuming from a file or directory path.
- both transcript names appear only as mirrors. They show up in the
  `<appDataDir>/brain/<conversation-id>/.system_generated/logs/…` paths and in
  the instructions that tell the model to read `transcript.jsonl` first and
  then `transcript_full.jsonl` for lines with `truncated_fields`. Nothing points
  to a resume path that loads a conversation from either file. The trajectory
  comes from `conversations/<id>.db` (below).

So a fork that carries only a transcript was never resumable by a real `agy`,
whatever the file is named. A fork that a real `agy` could resume would need a
`conversations/<id>.db` trajectory, which AH does not write (see "Two
representations of the same session").

AH therefore declares AntiGravity `stateless` in the forker's restore catalog
(`ah_core::agent_restore_support`). A restore of an AntiGravity session still
writes the transcript, so AH's readers keep the history, but it launches `agy`
fresh with no resume flag. The user turns up to the fork point, followed by the
queued turns, are replayed as its initial prompt, and the restore logs and
returns a warning that it fell back to prompt replay
(`specs/Agent-Time-Travel.md`, "Restarting the agent from a SessionMoment").
Forks used to launch `agy --resume <transcript path>`, a flag `agy` does not
have.

## Two representations of the same session

`agy` persists each conversation twice.

### 1. `conversations/<id>.db` — SQLite + protobuf (authoritative)

```sql
CREATE TABLE trajectory_meta (trajectory_id text, cascade_id text,
                              trajectory_type integer, source integer,
                              PRIMARY KEY (trajectory_id));
CREATE TABLE steps (idx integer, step_type integer NOT NULL DEFAULT 0,
                    status integer NOT NULL DEFAULT 0,
                    has_subtrajectory numeric NOT NULL DEFAULT false,
                    metadata blob, error_details blob, permissions blob,
                    task_details blob, render_info blob,
                    step_payload blob, step_format integer NOT NULL DEFAULT 0,
                    PRIMARY KEY (idx));
CREATE TABLE gen_metadata (idx integer, data blob, size integer, PRIMARY KEY (idx));
CREATE TABLE executor_metadata (idx integer, data blob, PRIMARY KEY (idx));
CREATE TABLE parent_references (idx integer, data blob, PRIMARY KEY (idx));
CREATE TABLE trajectory_metadata_blob (id text DEFAULT "main", data blob, PRIMARY KEY (id));
CREATE TABLE battle_mode_infos (idx integer, data blob, PRIMARY KEY (idx));
```

Every `blob` column is an **unversioned, undocumented protobuf message** with no
accompanying `.proto` descriptor. Decoding it structurally (wire format only),
`step_payload` is:

```
Step {
  1: varint  step_type          // mirrors the steps.step_type column
  4: varint  status             // mirrors the steps.status column
  5: message StepMetadata       // byte-identical to the steps.metadata column
  30: message TaskDetails       // present only on task-bearing steps
}

StepMetadata {
  1:  message Timestamp { 1: seconds, 2: nanos }   // created_at
  3:  varint  status
  8:  message Timestamp                            // completed_at
  9:  message GenerationInfo { 1,2,3,6,10: varint; 8: {1:key,2:value}; 11: string request_id }
  12: string  step_uuid
  20: message TrajectoryRef { 1: trajectory_id, 2: varint, 3: varint, 4: cascade_id }
  26: message StatusHistory { repeated 1: { 1: status, 2: Timestamp } }
  28: message { 2: GenerationInfo }
  32: message Timestamp
}

TaskDetails {
  4:  string title             // conversation title
  9:  varint
  12: varint
  15: string transcript_uri    // file:// URI of the transcript.jsonl mirror
  19: string user_request      // the originating prompt
}
```

Field 15 of `TaskDetails` is how the mirror below was located: `agy` itself
records the transcript path in the trajectory.

**Agent Harbor does not parse the step payloads in this store.** The schema
carries no version tag, so any `agy` release may silently renumber fields; and
writing valid protobuf steps (needed for session forking) would require
reproducing `GenerationInfo` and `StatusHistory` invariants we cannot verify.
The transcript mirrors below are a supported, stable-enough surface and are
what the watcher and writer target. Passing the `.db` itself to
`ah session-file` resolves to the conversation's transcript; a SQLite file is
never parsed as JSONL.

Two values are read from the store, because the transcripts do not carry
them (`specs/Native-Session-Migration.md` R3, R4;
`crates/ah-agents/src/agy_session/metadata.rs`):

- the conversation ID, from the `trajectory_meta.cascade_id` column (equal to
  the `<id>` of `conversations/<id>.db` in every store observed);
- the workspace, from `trajectory_metadata_blob.data` (row `main`), an
  `exa.cortex_pb.CortexTrajectoryMetadata` message whose field numbers come
  from the descriptor embedded in `agy` 1.3.6: field 1 is `repeated
CortexWorkspaceMetadata workspaces` (its field 1 is
  `workspace_folder_absolute_uri`) and field 7 is `repeated string
workspace_uris`. Both hold percent-encoded `file://` URIs; a
  single-workspace conversation records the same URI in both. The message is
  decoded with `prost` against only these fields, so other fields are
  skipped, and a blob that does not decode is reported, not guessed at.

### 2. `brain/<id>/.system_generated/logs/transcript_full.jsonl` and `transcript.jsonl` (what AH parses)

One JSON object per line, appended in step order; both files share the format,
and only `transcript.jsonl` elides long fields (see "Which transcript is
lossy" above). Full key set observed across 44,481 entries:

| Key                | Presence        | Type    | Notes                                                       |
| ------------------ | --------------- | ------- | ----------------------------------------------------------- |
| `step_index`       | always          | integer | Monotonic per conversation; **the only correlation handle** |
| `source`           | always          | string  | `SYSTEM` \| `MODEL` \| `USER_EXPLICIT`                      |
| `type`             | always          | string  | See the type table below                                    |
| `status`           | always          | string  | `DONE` \| `RUNNING`                                         |
| `created_at`       | always          | string  | RFC 3339, UTC (`2026-07-21T03:53:31Z`)                      |
| `content`          | 39,768 / 44,481 | string  | Free text; shape varies by `type`                           |
| `tool_calls`       | 7,909           | array   | Only on `PLANNER_RESPONSE`                                  |
| `thinking`         | 1,001           | string  | Only on `PLANNER_RESPONSE`                                  |
| `truncated_fields` | 1,903           | array   | Names of fields elided for length (`transcript.jsonl` only) |
| `error`            | 35              | string  | Only on `ERROR_MESSAGE`                                     |

#### `type` values (observed frequency)

| `type`                 | Count  | `source`      | Meaning                                                     |
| ---------------------- | ------ | ------------- | ----------------------------------------------------------- |
| `SYSTEM_MESSAGE`       | 27,367 | SYSTEM        | Injected context / prompt scaffolding                       |
| `PLANNER_RESPONSE`     | 8,908  | MODEL         | Assistant turn; carries `content`, `thinking`, `tool_calls` |
| `VIEW_FILE`            | 2,479  | MODEL         | Tool result — file read                                     |
| `RUN_COMMAND`          | 2,108  | MODEL         | Tool result — shell                                         |
| `GREP_SEARCH`          | 1,517  | MODEL         | Tool result — grep                                          |
| `GENERIC`              | 1,000  | MODEL         | Tool result — unclassified                                  |
| `CODE_ACTION`          | 480    | MODEL         | Tool result — edit applied                                  |
| `LIST_DIRECTORY`       | 190    | MODEL         | Tool result — directory listing                             |
| `USER_INPUT`           | 122    | USER_EXPLICIT | User turn                                                   |
| `CHECKPOINT`           | 116    | SYSTEM        | Context-truncation summary                                  |
| `CONVERSATION_HISTORY` | 86     | SYSTEM        | Prior-conversation digest                                   |
| `ERROR_MESSAGE`        | 36     | SYSTEM        | Internal model-retry diagnostic, with `error`               |
| `FIND`                 | 35     | MODEL         | Tool result — find-by-name                                  |
| `INVOKE_SUBAGENT`      | 28     | MODEL         | Sub-agent dispatch                                          |
| `SEARCH_WEB`           | 7      | MODEL         | Tool result — web search                                    |
| `ASK_QUESTION`         | 1      | MODEL         | Agent question to the user                                  |
| `READ_URL_CONTENT`     | 1      | MODEL         | Tool result — URL fetch                                     |

#### `tool_calls` shape

```json
{
  "name": "grep_search",
  "args": {
    "Query": "\"state_vm.nim\"",
    "CaseInsensitive": "true",
    "IsRegex": "false",
    "MatchPerLine": "false",
    "SearchPath": "\"/abs/path\"",
    "toolAction": "\"Finding state_vm.nim\"",
    "toolSummary": "\"Find state_vm.nim\""
  }
}
```

Two properties matter for the adapter:

- **`args` values are JSON-encoded strings**, i.e. double-encoded. `"IsRegex"`
  is the four characters `f a l s e`, and `"Query"` includes its own quotes.
  Consumers must `serde_json::from_str` each value before use.
- **There is no tool-call id.** Neither the call nor the matching result entry
  carries one, and 8 of 7,909 entries emit multiple calls in a single
  `PLANNER_RESPONSE`. Correlation is therefore **positional**: a
  `PLANNER_RESPONSE` at `step_index` N is followed by its result entries in
  call order. The ownership-pinned watcher synthesizes
  `agy:<step_index>:<call-ordinal>` within that session file, and each REST/VM
  projector scopes its correlation state to the file rather than treating this
  synthetic value as a globally unique native id. The value holds no tool
  name: a result whose call the projector has not seen keeps the whole ID
  as its execution ID and names its tool `unknown`. Until FSA2 round C2 the
  REST projection split such an ID at its first `:`, a rule meant for an
  OpenCode `<tool>:<callID>` that no reader writes any more, and named the
  tool `agy`.

Observed tool names: `view_file` (2,516), `run_command` (2,112),
`grep_search` (1,532), `manage_task` (469), `schedule` (453),
`replace_file_content` (371), `list_dir` (198), `write_to_file` (63),
`multi_replace_file_content` (56), `find_by_name` (36), `manage_subagents` (34),
`send_message` (29), `invoke_subagent` (28), `list_permissions` (10),
`define_subagent` (9), `search_web` (7), `ask_question` (1),
`read_url_content` (1).

#### `USER_INPUT` content envelope

User turns are wrapped, not raw:

```
<USER_REQUEST>
…the actual prompt…
</USER_REQUEST>
<ADDITIONAL_METADATA>
The current local time is: 2026-07-17T14:59:54+03:00
…
</ADDITIONAL_METADATA>
```

The watcher extracts the `<USER_REQUEST>` body and discards the metadata block,
so a forked/replayed session does not accumulate stale clocks.

#### `RUN_COMMAND` content envelope

```
Created At: 2026-07-17T14:59:59+03:00
Completed At: 2026-07-17T14:59:59+03:00

    The command completed successfully.
    Stdout:
    <stdout>
    Stderr:
    <stderr>
```

Leading tabs are literal. `Completed At:` is the terminal-state marker — it is
absent (or `unspecified`) while `status` is `RUNNING`.

## Live state: schedules, background tasks, presence

What `ah session migrate` reads to report a conversation's still-active
work and whether it is still live (`specs/Native-Session-Migration.md` R6,
R7; `crates/ah-agents/src/agy_session/live_state.rs` and `live_source.rs`).
Structure only, from `agy` 1.3.6 (2026-10).

**Schedules.** A `schedule` tool call takes either `CronExpression`
(recurring) or `DurationSeconds` (one-shot, usually with a `TimerCondition`
naming a background task ID), plus `Prompt`. `agy` answers it with a
`GENERIC` step whose content contains `background task with task id: <id>`.
That step stays `RUNNING` while the task lives; `manage_task` with
`Action` `kill` and `TaskId` `<id>` ends it. Whether the kill also flips the
announcing step's status is not established, so a later kill is checked
explicitly (the synthetic fixture keeps the killed task's step `RUNNING`).
A `run_command` that goes to the background answers with a `RUN_COMMAND`
step that stays `RUNNING` (`Completed At: unspecified`) and says
`… running in the background with task id: <id>`. Steps carry no call IDs:
the calls of one `PLANNER_RESPONSE` are answered, in call order, by the
non-system steps up to the next planner or user step.

**Step status.** `steps.status` in the conversation database holds
`CortexStepStatus` (1 PENDING, 2 RUNNING, 3 DONE, 6 CANCELED, 7 ERROR, from
the descriptor embedded in the binary); `steps.idx` equals the transcript's
`step_index`. The transcripts mirror the status as a string and can lag the
database, so liveness reads `steps.status` when the database is readable and
the transcript otherwise.

**Presence lock.** `<root>/presence/<conversation-id>.lock` lives in the
same data root as the conversation's `brain/` and `conversations/` (observed:
a conversation under `antigravity-cli` has its lock under
`antigravity-cli/presence/`). The binary's `jetski/presence` package
(`Acquire`, `HeldElsewhere`, `tryLockExclusive`, `unlockFile`, `Release`,
`LockPath`) vendors `gofrs/flock`, reports `presence: held by another
process`, and `presence: cannot remove %q` on release. So `agy` takes an
exclusive non-blocking `flock(2)` while it owns the conversation and deletes
the file when it lets go. A file can outlive its owner: an empty, mode-0600
lock two days old was observed with no process holding it (an `agy` that
was killed or crashed). Whether a conversation is live is therefore decided
by whether another process holds the lock, never by the file existing.
AH asks without locking, so it cannot make an `agy` that is acquiring the
lock fail: on macOS `fcntl(F_GETLK)` reports `flock` locks (one lock list);
on Linux, where it does not, `/proc/locks` lists them by device and inode.

**Processes.** A `--hub` `agy` hosts conversations without naming them in
its arguments (only the presence lock reveals them); `agy --conversation
<id>` names its conversation.

## Credentials

`~/.gemini/antigravity-cli/antigravity-oauth-token` is a JSON object with a
recognized `auth_method` (`consumer` or `gcp`) and a structured OAuth token:

```json
{
  "auth_method": "consumer",
  "token": {
    "access_token": "...",
    "token_type": "Bearer",
    "refresh_token": "...",
    "expiry": "2099-01-01T00:00:00Z"
  }
}
```

This file is where older `agy` releases kept the login. Current releases keep
it in the OS keyring and write this file, or
`~/.gemini/jetski-standalone-oauth-token`, only when the keyring cannot be
used; see [AntiGravity.md § Credentials](../../specs/3rd-Party-Agents/AntiGravity.md#credentials).

There is no `auth.json`, and the binary exposes no `AGY_API_KEY` /
`AGY_API_BASE_URL` env override — a `strings` sweep of `agy` 1.1.5 finds only
`AGY_BUSINESS_PAYGO_TIER` among `AGY_*` names.

## CLI surface relevant to session handling

`agy --help` (1.1.5) offers no `acp` subcommand — `acp` does not appear
anywhere in its help output. The advertised subcommand set is
`agent, agents, changelog, help, install, models, plugin, plugins, update`,
plus one **undocumented** subcommand, `agentapi` (below).

Session-relevant flags:

| Flag                              | Effect                                                                |
| --------------------------------- | --------------------------------------------------------------------- |
| `-p`, `--print`, `--prompt`       | Run one prompt non-interactively and print the response               |
| `--output-format`                 | Output format for print mode: `text` (default), `json`, `stream-json` |
| `--print-timeout`                 | Timeout for print mode (default `5m0s`)                               |
| `-i`, `--prompt-interactive`      | Seed the TUI with an opening prompt and continue interactively        |
| `-c`, `--continue`                | Continue the most recent conversation                                 |
| `--conversation <ID>`             | Resume a conversation by id                                           |
| `--project <ID>`, `--new-project` | Bind the session to a project                                         |
| `--model <ID>`                    | Model for the session (`agy models` lists the catalog)                |
| `--effort`                        | Reasoning effort (`low`, `medium`, or `high`)                         |
| `--dangerously-skip-permissions`  | Auto-approve tool permission prompts                                  |
| `--add-dir`                       | Add a directory to the workspace (repeatable)                         |
| `--sandbox`                       | Run with terminal restrictions                                        |
| `--log-file`                      | Write native diagnostics to an explicit path                          |

There is **no** `--non-interactive` flag (the headless switch is `--print`) and
no endpoint override of any kind: no `--api-base-url`, and the binary carries
no `AGY_API_BASE_URL`.

Agent Harbor combines `--new-project` with `--add-dir <workspace>` for each
managed launch. The working directory alone does not register an active
AntiGravity workspace. For headless execution, the isolated Gemini home also
sets `toolPermission` to `always-proceed`; observed `agy` versions do not apply
`--dangerously-skip-permissions` to the `--print` approval path reliably. AH
uses a session-specific `--log-file` when `AH_SESSION_ID` is available so
concurrent launches cannot interleave their ownership records.

## The undocumented `agentapi` subcommand

`agy agentapi` is absent from the subcommand listing but present in the binary,
and it is how the Antigravity **GUI** is driven programmatically:

```
Usage: agentapi <command> [args]

Available Commands:
  get-conversation-metadata <conversation_id>
  new-conversation [--model=<flash_lite|flash|pro>] [--title=<title>] [--profile=<profile>] <prompt>
  send-message [--title=<title>] <recipient_id> <content>
```

It talks to the GUI's local `language_server` over HTTP and requires the
handshake environment to be present; without it every call fails structurally:

```console
$ agy agentapi get-conversation-metadata 00000000-0000-0000-0000-000000000000
{
  "error": "ANTIGRAVITY_LS_ADDRESS is not set"
}
```

The handshake variables are `ANTIGRAVITY_LS_ADDRESS` (the language server's
HTTP address), `ANTIGRAVITY_CSRF_TOKEN`, and `ANTIGRAVITY_PROJECT_ID`. Note the
model vocabulary here (`flash_lite|flash|pro`) is the GUI's, and is disjoint
from the CLI's `agy models` catalog — the two surfaces do not share a model
namespace.

Because this interface is undocumented and unversioned, every touchpoint is
confined to one module and gated on a tested-version allowlist.

## Open questions

- The protobuf field numbering above is derived from wire-format inspection of
  one `agy` version. It is sufficient to _locate_ the transcript mirror but is
  not a stable parsing contract; treat any direct `.db` consumption as
  unsupported until Google publishes a descriptor.
- `has_subtrajectory` / `parent_references` model sub-agent trajectories. The
  transcript mirror flattens them into `INVOKE_SUBAGENT` entries, so AH sees the
  dispatch but not the sub-agent's own steps.
- `AgentLaunchConfig::to_cli_args` passes an AntiGravity fork as
  `--resume <transcript path>`. The 1.3.6 binary documents only
  `--conversation <ID>` and `--continue` for resuming, so that spelling is not
  known to work with a real `agy`.
- `truncated_fields` marks content elided in `transcript.jsonl`. A session
  converted or forked from it is lossy; prefer `transcript_full.jsonl`, which
  carries the same steps without elision.
