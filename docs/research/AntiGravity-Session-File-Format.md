# AntiGravity CLI (`agy`) Session File Format

Status: RESEARCH — derived empirically from `agy` 1.1.5 on macOS by decoding a
real installation (44,481 transcript entries across 30 conversations, plus the
SQLite trajectory stores), and from isolated headless 1.0.15/1.1.10 sessions on
Linux. The trajectory stores (`conversations/<id>.db` and the IDE's
`conversations/<id>.pb`) were re-derived on 2026-10-22 from the protobuf
descriptors embedded in `agy` 1.3.6 and the Antigravity 2.24.0 language
server, and checked against the stores on two Macs (structure and counts
only). Nothing here is taken from vendor documentation; `agy` publishes none.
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
| `~/.gemini/<root>/conversations/<conversation-id>.pb`                                   | The IDE's sealed protobuf trajectory (older store)  |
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
(an absolute value is used as is).

### Data roots of the Antigravity apps: `antigravity-ide` and `antigravity-backup`

Two more roots occur on macOS (observed on m4, 2026-10, structure only):

- **`antigravity-ide`** is the data root of the _Antigravity IDE_ app
  (`/Applications/Antigravity IDE.app`, bundle `com.google.antigravity-ide`,
  VS Code 1.107.0 base). Its extension starts the language server with
  `--app_data_dir <ideName>` (`extensions/antigravity/dist/extension.js`,
  `appDataDirectoryName` returns `ideName`; `out/main.js`
  `getLsArgs.js` does the same), and the IDE's product name is
  `antigravity-ide`. The _Antigravity_ app 2.24.0
  (`com.google.antigravity`) writes `antigravity`.
- **`antigravity-backup`** is where the IDE's _demo mode_ moves the data
  root: enabling it renames `~/.gemini/<ideName>` to
  `~/.gemini/antigravity-backup` and starts an empty root (with a
  `DEMO_MODE.txt`); ending it renames the backup back. A backup left behind
  is the user's real history.

On m4 all three of `antigravity`, `antigravity-ide` and `antigravity-backup`
hold the same 22 conversations as `.pb` files: the IDE's and the backup's
copies are byte-identical, and each copy under `antigravity` is 21 to 39
bytes longer (the app re-saved them; every copy decrypts, see below). Their
`brain/<id>/` directories hold only artifacts (images), no transcript.

Agent Harbor's session-file tooling searches `antigravity`,
`antigravity-cli`, `antigravity-ide`, every root given with `--agy-data-dir`,
the `--app_data_dir` of every running `agy` that shares the caller's Gemini
home, and last `antigravity-backup`; directory discovery follows a symlink
only when it points into one of those roots, and reports each conversation
once (`specs/Native-Session-Migration.md` R1). Which copy is kept is under
"Reading a conversation: which source" below.

### Which transcript is lossy

Each `brain/<id>/.system_generated/logs/` holds two transcripts with the same
steps (one line per step). `transcript.jsonl` **elides long fields** and lists
the elided names in `truncated_fields`; `transcript_full.jsonl` keeps the
complete content. For one real conversation they were 8.1 MB and 17.7 MB with
the same 4,003 steps. Conversion and migration therefore read
`transcript_full.jsonl`, then the conversation's trajectory store, and fall
back to `transcript.jsonl` only when neither exists, with a lossy-input
warning (`--require-full` refuses the fallback). See "Reading a
conversation: which source" for why the store outranks the lossy transcript.

What the lossy transcript loses, observed on m4 (2026-10-22, structure and
counts only) in the one conversation that has `transcript.jsonl` without
`transcript_full.jsonl`, an `antigravity` conversation written by an older
`agy` in 2026-05:

- **Long fields are cut.** 57 `content` values and 14 call arguments were
  cut, and no line carries `truncated_fields`, so that release did not list
  what it cut. The cap was not seen on `thinking` (longest 1,801
  characters). The cut has one exact shape (below), the same in that
  release and in the two newer ones on m4 that do list what they cut.
- **A step is written more than once.** 294 lines hold 241 distinct
  `step_index` values: 53 steps were appended again as they progressed
  (`RUNNING`, then `DONE`, 2 `CLEARED`).
- **The mirror skips a step.** Its store holds 242 steps (0 to 241); the
  transcript lacks index 4, a `CHECKPOINT`. Each of the three m4
  conversations with both transcripts lacks the same `CHECKPOINT` in both
  (158 and 115 lines against 159 and 116 store steps; the third, 2 steps,
  lacks none).

**The exact cut.** Measured in bytes of the UTF-8 text, on every cut field
of the three m4 conversations that have a lossy transcript (57 + 17 +
6 text fields, 14 + 3 call arguments), and checked against the store where
the store renders the same text (8 text fields, all 17 arguments: the head
and tail are the original's, and N is exactly the bytes removed):

- A **text field** (`content`, and by the same code `thinking` and `error`)
  longer than 4,096 bytes keeps its first 2,048 bytes and its last 2,048,
  joined by `\n<truncated N bytes>\n`, N being the bytes elided. A cut that
  would split a character falls back to the character boundary (one of 80
  kept 2,046 bytes); the cut fields observed are 4,118 to 4,121 bytes, fewer
  characters when they hold multi-byte ones. The `agy` 1.3.6 binary holds the
  `<truncated %d bytes>` format string.
- A **call argument** (one value of `tool_calls[].args`, itself
  JSON-encoded) keeps its first 2,048 bytes, followed by
  `\n<truncated N bytes>` and nothing else.

That shape is recognized exactly (`is_cut_text` and `is_cut_argument` in
`crates/ah-agents/src/agy_session/overlay.rs`: the marker at byte 2,045 to
2,048, N a positive number, and, for a text, 2,045 to 2,048 bytes after
it), so a field an older release cut silently is marked as truncated by
its content, not by a release number; no `possibly_truncated` guess by
`agy` version is needed. A text that held such a marker at exactly that
offset by itself would be mistaken for a cut, which the 80 + 17 observed
cuts, and no other marker at that offset in the m4 transcripts, make
negligible (a tool's own `<truncated …>` notes do occur elsewhere in a text).

And what the store loses: 42 of its 242 steps are `CLEARED` (their payloads
are 159 to about 2,300 bytes, the rest of the content gone). For those steps
the transcript still holds the content of 20 (tool outputs up to the cap,
and one 2,048-character prompt), the thinking of one planner step, and the
calls of 19 planner steps; the store names each of those calls on the step
that answers it. The transcript was last modified on 2026-05-28 and the
store on 2026-05-30, so neither file is simply newer and complete: the store
is the superset of steps, the transcript of cleared content.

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

`history.jsonl` holds one JSON object per prompt: `display` (the prompt),
`timestamp` (milliseconds since the Unix epoch), `workspace` (the directory,
in the form of the OS `agy` ran on: a drive path such as `C:\w\p` on
Windows) and, in the releases on eli-pc (2026-10), `conversationId`; some
entries also carry a `type`. On eli-pc all 87 entries name a drive-path
workspace and 79 a `conversationId` (key names and value types only). The
database does not always record the workspace: two `antigravity-cli`
conversations there have a `trajectory_metadata_blob` with neither field 1.1
nor field 7, and no project in the registry, yet every history entry of
theirs names one and the same workspace. The import's source identity
therefore falls back to the history when the database names no workspace,
matching entries by `conversationId` only and taking the workspace only
when all of them agree (`agy_session::history`,
`SourceIdentity::with_agy_prompt_history`; Native-Session-Migration.md R4).
The recorder's ownership check reads the same lines with the same parser.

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

Observed in real stores (m4, m3; schema, table names and row counts only):
every `step_payload` was present and `step_format` was 0; `trajectory_meta`,
`gen_metadata`, `executor_metadata` and `trajectory_metadata_blob` had rows,
`parent_references` and `battle_mode_infos` none. One `agy` store on m3 had
no `steps` rows at all (a conversation that never ran a step).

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

Every `blob` column is an **unversioned protobuf message**; no `.proto` is
published, but both the `agy` 1.3.6 binary and the Antigravity 2.24.0
language server embed the `FileDescriptorProto`s, from which the field
numbers below are taken (they agree in both binaries).
`steps.step_payload` is a `gemini_coder.Step`
(`third_party/gemini_coder/proto/trajectory.proto`):

```
gemini_coder.Step {
  1:   enum CortexStepType   type        // mirrors steps.step_type
  4:   enum CortexStepStatus status      // mirrors steps.status
  5:   CortexStepMetadata    metadata    // byte-identical to steps.metadata
  31:  CortexErrorDetails    error
  148: TaskDetails           task_details
  oneof step {                          // one member per step type
    19: CortexStepUserInput user_input            20: CortexStepPlannerResponse planner_response
    14: CortexStepViewFile view_file              15: CortexStepListDirectory list_directory
    10: CortexStepCodeAction code_action          13: CortexStepGrepSearch grep_search
    28: CortexStepRunCommand run_command          34: CortexStepFind find
    37: CortexStepCommandStatus command_status    40: CortexStepReadUrlContent read_url_content
    42: CortexStepSearchWeb search_web            47: CortexStepMcpTool mcp_tool
    24: CortexStepErrorMessage error_message      30: CortexStepCheckpoint checkpoint
    103: CortexStepEphemeralMessage ephemeral_message
    111: CortexStepConversationHistory conversation_history
    112: CortexStepKnowledgeArtifacts knowledge_artifacts
    113: CortexStepSendCommandInput send_command_input
    114: CortexStepSystemMessage system_message   140: CortexStepGeneric generic
    143: CortexStepInvokeSubagent invoke_subagent 154: CortexStepAskQuestion ask_question
    95: CortexStepCodeAcknowledgement code_acknowledgement   …about 90 more
  }
}

exa.cortex_pb.CortexStepMetadata {
  1: Timestamp created_at    3: enum CortexStepSource source
  4: ChatToolCall tool_call  // the call this step answers
  8: Timestamp completed_at  …
}

exa.codeium_common_pb.ChatToolCall { 1: id  2: name  3: arguments_json }
exa.cortex_pb.CortexStepPlannerResponse {
  1: response  3: thinking  7: repeated ChatToolCall tool_calls  8: modified_response …
}
exa.cortex_pb.CortexStepUserInput { 1: query  2: user_response  3: repeated TextOrScopeItem items … }
```

An earlier revision of this section, derived from the wire format alone,
named field 30 `TaskDetails`; the descriptor says field 30 is the
`checkpoint` member of the oneof and `task_details` is field 148.

`CortexStepType` numbers are not the oneof's field numbers (`FIND` is type
25 but member 34). The renderer maps the type by its enum name with the
`CORTEX_STEP_TYPE_` prefix dropped, which is exactly the transcript's `type`
string. `CortexStepSource` is `MODEL` 2, `USER_IMPLICIT` 3, `USER_EXPLICIT`
4, `SYSTEM` 5; `CortexStepStatus` adds `CLEARED` 5, `GENERATING` 8,
`WAITING` 9, `QUEUED` 11 and `INTERRUPTED` 12 to the values below.

Two properties of the store matter for conversion, and the transcript has
neither:

- **Calls have IDs.** `tool_calls[].id` on the planner step, and the same ID
  in `metadata.tool_call` of the step that answers it. In the `agy` stores on
  m4 185 of 205 tool steps carry an ID a planner step announced; the other
  20 answer a planner step whose payload is gone (20 planner rows decode
  with no `planner_response` member), and name their call only in their own
  `metadata.tool_call`.
- **Every step names its source.** A tool step with `source`
  `USER_EXPLICIT` and no `tool_call` is an action the user ran in the IDE (an
  edit, a terminal command), not the answer to a model call.

Three values are read from the store besides the steps, because the
transcripts do not carry them (`specs/Native-Session-Migration.md` R3, R4;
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
  skipped, and a blob that does not decode is reported, not guessed at;
- each step's status (`steps.status`), for the live-state rules below.

### 1b. `conversations/<id>.pb` — the IDE's sealed trajectory

The Antigravity IDE (and the app before it moved to SQLite) keeps a
conversation as one file, `<root>/conversations/<id>.pb`. Its byte entropy
is about 8 bits/byte because it is encrypted, not compressed. How the
language server reads it was established from the 2.24.0 binary
(`Antigravity.app/Contents/Resources/bin/language_server`, a stripped Go
binary whose function table, `__lrodata_gopcln`, still names every
function):

- `trajectorystore.(*ProtoStore)` stores trajectories through
  `proto_saver.(*DiskSaver[…Trajectory])`. Its `Save` and `loadUnlocked` are
  the only callers of `crypto/aes.NewCipher` and `crypto/cipher.NewGCM` in
  the jetski packages: the file is **AES-256-GCM**, laid out as a 12-byte
  nonce, then the ciphertext and its 16-byte tag, with no associated data
  (`cipher.AEAD.Open(nil, data[:NonceSize()], data[NonceSize():], nil)`);
- the key is passed by `language_server.setUpTrajectorySaver` (and
  `setUpImplicitTrajectorySaver`, `jetbox_summaries_store.New`) to
  `proto_saver.WithEncryptionKey`: a 32-byte constant copied out of the
  binary's read-only data. It is the same in every build checked, involves no
  Keychain item, per-user secret or prompt, and decrypts every `.pb` on m4,
  including the copies written by the older IDE build;
- the plaintext is an uncompressed `gemini_coder.Trajectory`:

```
gemini_coder.Trajectory {
  1: string trajectory_id      6: string cascade_id   // the conversation ID
  2: repeated Step steps       // the same gemini_coder.Step as step_payload
  3: repeated CortexStepGeneratorMetadata generator_metadata
  4: enum CortexTrajectoryType trajectory_type
  5: repeated CortexTrajectoryReference parent_references
  7: CortexTrajectoryMetadata metadata   // the workspaces, as above
  8: enum CortexTrajectorySource source
  9: repeated ExecutorMetadata executor_metadatas
}
```

Reading a `.pb` therefore needs no user interaction: Agent Harbor decrypts it
in memory with the same key and decodes the steps with the same `Step`
decoder as the database (`crates/ah-agents/src/agy_session/trajectory.rs`).

**Why the key is compiled into Agent Harbor** rather than read from the
installed language server at run time (decided in the FSA2m review,
2026-10-22):

- It protects nothing of the user's. It is one vendor constant shipped
  identically to every installation, so it is an obfuscation of the file
  format, not a credential; the files are the user's own conversations on
  the user's own machine, read for interoperability (conversion to AHR).
- Reading it at run time would need the Antigravity app installed on the host
  that reads the store. The stores outlive the app: the demo-mode backup and
  the data roots stay after it is removed, and the fleet archive reads
  exactly such left-behind history. Finding the key would also mean locating
  the app on each OS and picking 32 bytes out of a stripped ~150 MB Go
  binary's read-only data (by disassembling `setUpTrajectorySaver` or by
  trial decryption), a heuristic far more fragile than the constant.
- A release that changes the key is noticed either way: every `.pb` becomes a
  `store:undecryptable` parse failure in `ah session-file audit`, and the
  constant is re-extracted as described above.

The constant lives in one place, `PB_ENCRYPTION_KEY` in `trajectory.rs`.
Tests seal synthetic trajectories (invented steps and IDs) with it, so they
exercise the real decryption path; no real `.pb` is ever copied into a
fixture.
A `.pb` that does not authenticate under the key (another release, or not a
trajectory) is a reported parse failure (`store:undecryptable`), never
skipped silently.

Step types seen in the 22 IDE trajectories on m4 (counts only):
`PLANNER_RESPONSE` 2,938, `EPHEMERAL_MESSAGE` 2,048, `VIEW_FILE` 890,
`CODE_ACTION` 863, `RUN_COMMAND` 514, `COMMAND_STATUS` 327, `USER_INPUT` 282,
`ERROR_MESSAGE` 180, `CHECKPOINT` 165, `CONVERSATION_HISTORY` 151,
`CODE_ACKNOWLEDGEMENT` 117, `GREP_SEARCH` 84, `LIST_DIRECTORY` 61, `FIND` 29,
`SEND_COMMAND_INPUT` 25, `SEARCH_WEB` 17, `READ_RESOURCE` 13,
`READ_URL_CONTENT` 10, `VIEW_CODE_ITEM` 10, `MQUERY` 9,
`KNOWLEDGE_ARTIFACTS` 1. 516 planner steps and some tool steps decode with
an empty payload (their content was cleared); the tool steps still name
their call.

### Reading a conversation: which source

A conversation can be held by a transcript, a `.db`, a `.pb`, or several of
them, and in several data roots. Agent Harbor reads one copy, the most
complete, by one rule that the resolver (`ah session-file convert|inspect`,
`ah session migrate`) and directory discovery (`ah session-file list`,
`convert`, `audit`) share: `AgyCopyCompleteness` and `AgyCopyRank` in
`crates/ah-agents/src/agy_session/source.rs`
(`keep_one_copy_per_agy_conversation` in `crates/ah-cli/src/session_file_cmd.rs`
applies it across roots).

1. **`transcript_full.jsonl`.** Nothing is elided, and it keeps the content
   of steps the store later cleared, so it holds everything the
   conversation shows; it lacks only the call IDs and the `CHECKPOINT` steps
   the mirror skips (which convert to no event). It is what the live
   recorder tails and what forks write. Its database is consulted for one
   thing only: the call of a result step that no pending call answers
   (below).
2. **The store**: `conversations/<id>.db`, else `conversations/<id>.pb`.
   Every step, complete, with the call IDs and sub-agent links the
   transcripts lack, except the steps `agy` cleared (above). Each step is
   rendered as the transcript record the mirror would hold for it
   (`step_index`, `source`, `type`, `status`, `created_at`, `content`,
   `thinking`, `tool_calls`), plus `tool_calls[].id`, `tool_call` (the call
   the step answers), `error`, `subagent_conversations` and `record_origin`
   (`conversation-database` or `conversation-protobuf`). One parser, the
   transcript's, converts both, and a store record's raw form in the AHR is
   that rendering. `content` is the step's text: the prompt, the response, a
   file's content with its URI, a command line with its output and exit
   code, a search's raw output, and so on. A step type without a decoder
   keeps its `type` and gets no `content`.
3. **The lossy `transcript.jsonl`**, only when neither of the above exists
   (reported as a lossy input; `--require-full` refuses it).
4. **A store file too short to hold a trajectory** (under SQLite's 100-byte
   header, or a `.pb` shorter than its nonce and tag), only when nothing
   else exists. Size is all that is checked: discovery ranks every copy and
   must not open each one.

Neither the store nor the lossy transcript is a superset of the other, so
the store is never read alone when that transcript sits beside it: the
reader merges them step by step (`crates/ah-agents/src/agy_session/overlay.rs`,
used by the converter and by the audit's structure scan alike). The
transcript is folded to one record per `step_index` (a field a later line
leaves blank keeps its earlier value). For each store step of the same
`type`, a text field the store lacks (`content`, `thinking`, `error`) is
taken from the transcript; a cleared planner step gets back the
`tool_calls` that no store step answering it (up to the next planner or
user step) names in its own `tool_call`, so a call is never announced
twice. Which transcript call a store step names is decided exactly, in
three passes, each over what the earlier ones left:

1. **By the step that executed it.** `agy` answers a planner step's calls
   in call order, one result step each, and the transcript's result steps
   share their `step_index` with the store. When the transcript holds
   exactly one result step per call there (else, when the store does: the
   transcript may lag the store by those steps), the store step at call
   _k_'s result index that names the call's tool records call _k_.
2. **By its arguments**: a store step naming the tool with the same
   arguments (a transcript argument cut at 2 KiB matches a stored one that
   starts with what was kept).
3. **By its order among the calls of its tool**: the recorded calls of a
   tool still unmatched pair, in step order, with that tool's transcript
   calls still unmatched, in call order.

Each pass pairs one transcript call with one recorded call of the same
tool, and pass 3 pairs as many as both sides have left, so a tool with _t_
transcript calls and _r_ recorded ones regains exactly max(_t_ − _r_, 0):
every call is announced once, never twice and never lost, however the
passes paired them (a unit test enumerates every planner step of up to
three calls of two tools against every set of up to two recorded calls).
Only which of a tool's calls is regained can be wrong, when neither
alignment holds and the arguments differ. A step whose `tool_call` ID
another store planner step announces (a background command an earlier
step started) answers that step and records none of the cleared step's
calls. Counting by name alone, as the first version did, regained the
wrong one of two calls of one tool when only the second was recorded, and
paired it with the first call's result; the version before pass 3 regained
both when the recorded call matched neither by position nor by arguments,
announcing it twice. A regained call gets the positional ID
`agy:<planner step>:<ordinal>`, and when pass 1's alignment holds and the
store step that executed it names no call, that step gets the call as its
`tool_call` (listed in `transcript_fill`), so its result is paired with its
own call by ID. The record then carries
`transcript_fill: {"file": "transcript.jsonl", "fields": [...]}`, and
`truncated_fields` names the filled fields the transcript elided: those its
line lists, and, when the transcript is the lossy `transcript.jsonl`
(`transcript_full.jsonl` is never cut, so the same characters there would
be the step's own), those that carry the cut above, which an older release
wrote without listing them (`tool_calls` when a regained call holds a cut
argument, `tool_call` when the attached call does). A transcript-only step
added in a complete read gets the cut fields its line does not list added
to its `truncated_fields` the same way. A step whose type differs between
the two is left alone. In a complete read, a
transcript step the store does not hold is added with `record_origin`
`transcript`, which covers a store that lags its mirror. A store that cannot
be read at all (a `.db` that does not open) is replaced by the transcript
beside it in a complete read, and the store's failure is counted as a
skipped record; without a transcript it ends the read with an error, as
before. Reading the store therefore keeps everything the lossy transcript
held, and the provenance is at least as good: the workspace and
conversation ID still come from the store's metadata, step times from the
store, and the store adds the call IDs and sub-agent links.

The calls a planner step regains are decided from the store steps read
with it. Every reader in the tree reads a store completely (`ah
session-file convert|inspect|audit`, `ah session migrate`), so the whole
turn is seen. A live store watcher reads each poll's new steps, and would
regain the calls of a cleared planner step that ends one poll while its
result steps arrive in the next; nothing watches a store live (the live
recorder and the in-VM uploader discover only transcripts), and `agy`
clears older steps, not the turn it is running, so such a step already has
its result steps. A live store consumer added later has to hold such a
step back until a planner or user step closes its turn.

On m4 this moved the one conversation above from the lossy transcript to its
`.db`: `lossy inputs` in the audit went from 1 to 0. Of the 24 store steps
filled there (23 contents, one thinking), 10 hold a content the older
release cut silently and now list it in `truncated_fields` (none did
before); no call is regained, since the store records every call of its 19
cleared planner steps on the step that ran it.

**Across roots** the copy with the smallest rank is read: the most complete
first, then one outside `antigravity-backup`, then the most recently
modified. `ah session-file audit` counts the others as `duplicate-copy`. A
bare conversation ID that matches two distinct transcripts tying on the
first two keys is refused as ambiguous rather than picked. A path reference
(a transcript, `brain/<id>/` or a store) resolves in its own data root first,
and a more complete copy in another root replaces it; a named store is never
swapped for another store. The merge reads the best transcript of the
conversation in any AntiGravity root beside the store's (the store's own
root, `antigravity`, `antigravity-cli`, `antigravity-ide` and
`antigravity-backup` under the same Gemini home), ranked by the same
`AgyCopyRank` (`transcript_full.jsonl` first, then a copy outside the
backup, then the newest; `transcript_beside_store` in `source.rs`), so a
store whose transcript `agy` wrote under another `--app_data_dir` is still
filled. A store in a root not named `antigravity*` (an operator's
`--agy-data-dir`) is filled only from its own root.

### Steps that convert to no event

Each is a documented skip; `ah session-file audit` reports it with
`reason=<name>` (`AntiGravityNoEventReason`):

| Step                                                                       | Reason                      | Why                                                                                                                                                                                                                             |
| -------------------------------------------------------------------------- | --------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `CONVERSATION_HISTORY`                                                     | `prior-conversation-digest` | The digest of _other_, earlier conversations `agy` injects as context. The transcript mirror writes it with no `content` at all; carrying the store's text would make this session match the other sessions' text in the index. |
| `EPHEMERAL_MESSAGE`, `KNOWLEDGE_ARTIFACTS`, `DIRECTORY_RULES`              | `injected-context`          | Context the harness injects for one model call (reminders, knowledge items, rule files), not a turn.                                                                                                                            |
| `PLANNER_RESPONSE`, `USER_INPUT`, `ASK_QUESTION` with no text and no calls | `empty-step`                | A step whose content was cleared (`status` `CLEARED`) or never generated. It used to convert to `Unknown`, and the result of the call it had made was orphaned.                                                                 |
| `CODE_ACKNOWLEDGEMENT` without feedback                                    | `code-acknowledgement`      | The user accepted or rejected an edit in the IDE; the decision has no text. Written feedback converts to a user message.                                                                                                        |
| `SYSTEM_MESSAGE`                                                           | `injected-context`          | Prompt scaffolding the harness injects (60% of a transcript's steps), not a turn.                                                                                                                                               |
| `CHECKPOINT`                                                               | `compaction-summary`        | The summary `agy` writes when it truncates the context: a model-written digest of earlier steps of this conversation, which the transcript holds in full.                                                                       |
| `ERROR_MESSAGE` that answers no call                                       | `error-notice`              | An internal model-retry diagnostic (`error`), neither the user's nor the model's message.                                                                                                                                       |

The last three were decided in FSA2 round E (FSA1 class 10); FSA1 found them
on four Linux hosts without a reason. In a store, an `ERROR_MESSAGE` whose
`metadata.tool_call` names a call is that call's failed result, and
converts. The import audit counts every step in this table as `ignored`.

### Pairing calls with their results

- **Transcript.** No IDs: a result step answers the oldest pending call of
  the latest planner step, and both carry `agy:<planner step>:<ordinal>`. A
  call an earlier planner step left pending (a background command left
  running, a cancelled call) never takes a later step's result, including
  one that follows a cleared planner step.
- **Store.** The call IDs are used as they are. A tool step whose call no
  planner step announced (the planner step was cleared) first yields that
  call from its own `metadata.tool_call`.
- **A transcript result with no pending call** is looked up in the
  conversation database next to the transcript (`steps.idx` equals
  `step_index`): the call recorded on that step yields the call
  (`agy:<step>:0:recorded`) before the result. This is the M9 orphan shape:
  on m4 one `GREP_SEARCH` followed a `CLEARED` planner step with no
  `content`, `thinking` or `tool_calls`. Without a database the result is
  kept as a result without its call (R2 of Native-Session-Migration.md).
- **A tool step the user ran** (`source` `USER_EXPLICIT`, no call) converts
  to an execution of its own, named after the step type (`run_command`,
  `code_action`), with `args` `{"initiated_by": "user"}`. On m4 every one
  of the 166 IDE tool steps without a call was of this kind.
- **`BROWSER_SUBAGENT`** (`content`, the browser sub-agent's report;
  `source` `MODEL`) is the result of the `browser_subagent` call of the
  planner step before it, paired like any other result step (FSA2m,
  m1-mini: 2 sessions, before which it was `Unknown`).
- **`INVOKE_SUBAGENT`** is the result of the `invoke_subagent` call. From a
  store it also names the conversations the dispatch started
  (`results[].conversation_id`, `conversation_id`): the result's text ends
  with `Sub-agent conversation: <id>` lines and the record carries
  `subagent_conversations`, so the child is findable from the parent. The
  child conversation is a conversation of its own and is imported on its own.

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

- The protobuf field numbers above come from the descriptors embedded in
  `agy` 1.3.6 and the Antigravity 2.24.0 language server. The schema carries
  no version tag, so a later release may renumber fields; re-extract the
  descriptors after a version bump (`FileDescriptorProto`s named
  `third_party/gemini_coder/proto/trajectory.proto` and
  `third_party/jetski/cortex_pb/cortex.proto` in the binary) and compare.
- The `.pb` key is a constant of the language server. A release that changes
  it makes every `.pb` a `store:undecryptable` parse failure in the audit,
  which is how the change would be noticed.
- `has_subtrajectory` / `parent_references` model sub-agent trajectories. The
  transcript mirror flattens them into `INVOKE_SUBAGENT` entries, so AH sees the
  dispatch but not the sub-agent's own steps; a store's dispatch names the
  child conversation.
- `AgentLaunchConfig::to_cli_args` refuses to resume an AntiGravity fork:
  the recovery capability registry's `agy` recipe is `--conversation=<id>`,
  which reads the `conversations/<id>.db` store no fork writes, so a fork is
  restored by prompt replay.
- `truncated_fields` marks content elided in `transcript.jsonl`, but the
  older release observed on m4 cut content without writing it. The reader
  lists such fields itself where it fills a store from that file (the cut
  has one exact shape, "Which transcript is lossy"); the lossy transcript
  read on its own is converted as it is. A session converted or forked from
  that file alone is lossy; `transcript_full.jsonl`
  carries the same steps without elision, and the store carries them
  complete except for the steps it cleared, which the reader fills from the
  transcript. Whether a current `agy` still clears store steps that
  `transcript_full.jsonl` keeps, and whether a live store ever lags its
  mirror by more than one step, has not been measured.
