# Zed agent thread stores

Where Zed keeps its agent panel's threads and its older text threads, what
they hold, and how Agent Harbor reads them (`crates/ah-agents/src/zed_session/`,
converted by `crates/ah-agents/src/session_watchers/zed.rs`). This is FSA2m
class M7 of `milestones/2026-10-21-Fleet-Session-Archive.milestones.org`.

Every shape below comes from Zed's source,
<https://github.com/zed-industries/zed>, read at commit
`9e84b066b55bc3609a30dd965075c12255b38b45` (2026-10-22) unless another
commit is named. No real thread was read to write it; the tests use
synthetic stores (`crates/ah-agents/src/zed_session/fixture.rs`).

## Layout

Zed's paths come from `crates/paths/src/paths.rs`
(<https://github.com/zed-industries/zed/blob/9e84b066b55bc3609a30dd965075c12255b38b45/crates/paths/src/paths.rs>).
The data directory is:

- `~/Library/Application Support/Zed` on macOS;
- `$XDG_DATA_HOME/zed` on Linux (default `~/.local/share/zed`; Flatpak's
  `FLATPAK_XDG_DATA_HOME`);
- `%LOCALAPPDATA%\Zed` on Windows.

| path                                       | what it is                                                                    | Agent Harbor                                                     |
| ------------------------------------------ | ----------------------------------------------------------------------------- | ---------------------------------------------------------------- |
| `<data>/threads/threads.db`                | the agent threads (`ThreadsDatabase`, `crates/agent/src/db.rs`), many threads | converted, one session per thread                                |
| `<data>/threads/threads-db.1.mdb/data.mdb` | the LMDB store of JSON threads that preceded `threads.db`                     | converted, one session per thread (a migrated thread: duplicate) |
| `<data>/threads/threads-db.0.mdb/data.mdb` | the first LMDB store, of bincode threads, abandoned by Zed                    | counted as `unsupported-format:zed-bincode-thread`               |
| `<…>/conversations/<title> - <n>.zed.json` | text threads (`SavedTextThread`, the assistant context editor)                | converted, one session per file                                  |

Text threads live in `paths::text_threads_dir()`: `conversations/` under the
config directory (`~/.config/zed`) on macOS and the data directory
elsewhere, or, when that directory does not exist, under the state directory
(`~/.local/state/Zed` on macOS, `$XDG_STATE_HOME/zed` on Linux,
`%LOCALAPPDATA%\Zed` on Windows). The function is in `paths.rs` at commit
`11efe82a1fa35f4c6b66a88e8c0c9fc5f5cb67a6`, the parent of
`76c6004b27e1` (2026-03-31, "Remove text thread and slash command crates"),
which removed text threads from Zed and left the files where they were.

## `threads.db`

The table is created by `ThreadsDatabase::new`:

```sql
CREATE TABLE threads (id TEXT PRIMARY KEY, summary TEXT NOT NULL,
  updated_at TEXT NOT NULL, data_type TEXT NOT NULL, data BLOB NOT NULL);
ALTER TABLE threads ADD COLUMN parent_id TEXT;
ALTER TABLE threads ADD COLUMN folder_paths TEXT;
ALTER TABLE threads ADD COLUMN folder_paths_order TEXT;
ALTER TABLE threads ADD COLUMN created_at TEXT;
```

A store written before the later columns lacks them, so the reader selects
the columns the table has. `data` is the thread's JSON, zstd-compressed (level 3) when `data_type` is `zstd`, which is what `save_thread_sync` writes, and
plain when it is `json`. The decompressed size is capped at 512 MiB; a larger
row is an error, not an allocation. `folder_paths` is Zed's `PathList`
(`crates/util/src/path_list.rs`): the paths sorted and joined by newlines,
and `folder_paths_order` the original index of each sorted path, joined by
commas. The working directory is the first folder in the user's order. A
thread saved before Zed recorded folders falls back to the first worktree of
its `initial_project_snapshot`.

The database is opened through `ah_foreign_sqlite` with
`ForeignOpenMode::NoSideFiles`, so a read creates no `-wal` or `-shm` file and
writes none (`specs/Fleet-Session-Archive.md` §6, "Read-only on native
stores"). The test is `the_threads_db_reader_leaves_the_store_untouched`.

## The thread JSON

`DbThread::from_json` reads a thread by its `version`. Agent Harbor reads it
by its shape, which the versions determine, so that an unknown version still
converts what it can:

- **`DbThread`, `version` "0.3.0"** (`crates/agent/src/db.rs`): `title`,
  `messages`, `updated_at`, `model` (`{provider, model}`), `profile`,
  `initial_project_snapshot` (`worktree_snapshots[].worktree_path` and
  `git_state.{remote_url, head_sha, current_branch}`), `subagent_context`
  (`parent_thread_id`), token usage, sandbox grants and UI state. A message
  is an externally tagged `Message` (`crates/agent/src/thread.rs`):
  - `{"User": {"id", "content": [...]}}`, content `{"Text": s}`,
    `{"Mention": {"uri": MentionUri, "content"}}` or `{"Image": {"source"}}`;
  - `{"Agent": {"content": [...], "tool_results": {<id>: LanguageModelToolResult}, "reasoning_details"}}`,
    content `{"Text": s}`, `{"Thinking": {"text", "signature"}}`,
    `{"RedactedThinking": s}` or `{"ToolUse": {"id", "name", "raw_input", "input", "is_input_complete", "thought_signature"}}`;
  - `"Resume"`;
  - `{"Compaction": {"Summary": s}}` or `{"Compaction": {"ProviderNative": {...}}}`.

  A tool use's `input` is `{"type": "json" | "text", "value"}`, or a bare
  JSON value from before that encoding (`LanguageModelToolUseInput` in
  `crates/language_model_core/src/language_model_core.rs`). A tool result's
  `content` is one part or a list of them, and each part is a string,
  `{"Text": s}`, `{"type": "text", "text": s}` or an image
  (`LanguageModelToolResultContent` in
  `crates/language_model_core/src/request.rs`).

- **The legacy `SerializedThread`** of the first agent panel
  (`crates/agent/src/legacy_thread.rs`), in three versions that
  `SerializedThread::from_json` upgrades:
  - "0.2.0": `summary`, `updated_at`, `messages` of `{id, role:
"user" | "assistant" | "system", segments: [{type: "text" | "thinking",
text}, {type: "RedactedThinking", data}], tool_uses: [{id, name, input}],
tool_results: [{tool_use_id, is_error, content, output}], context,
creases, is_hidden}`, `initial_project_snapshot`, token usage, `model`,
    `profile`;
  - "0.1.0": the same, but a tool result is on the user message after its
    call. `SerializedThreadV0_1_0::upgrade` moves it to the assistant
    message before, and the reader does the same. A user message that only
    carried results is folded away, as Zed folds it.
  - no `version` (`LegacySerializedThread`): `text` in place of `segments`.

  `DbThread::upgrade_from_agent_1` turns these into `DbThread`. It skips
  system messages, and a user message without text segments takes its
  `context`. The reader takes the `context` the same way. It keeps system
  messages as `system_message` records, which convert to nothing for the
  reason `instructions`, so that they are counted.

`DbThread::from_json` tries the legacy loader for any other `version`, which
refuses it. Agent Harbor reads the thread by its shape instead.

### Records and what they convert to

The reader renders a thread as records (`zed_session/render.rs`) that the
converter turns into events:

| record                 | from                                                                                | converts to                                                    |
| ---------------------- | ----------------------------------------------------------------------------------- | -------------------------------------------------------------- |
| `thread`               | the row and the JSON: id, title, folders, model, profile, version, parent, git      | `SessionHeader` (id, cwd; the rest as metadata)                |
| `user_message`         | a user message: text, `[mention: <kind> <target>]` per mention, `[image]` per image | `UserMessage` (`empty-content` without text)                   |
| `agent_text`           | an agent message's `Text`, a legacy text segment                                    | `AgentMessage`                                                 |
| `thinking`             | `Thinking`, a legacy thinking segment                                               | `AgentMessage` (thinking); without text `unreadable-reasoning` |
| `redacted_thinking`    | `RedactedThinking`                                                                  | nothing: `unreadable-reasoning`                                |
| `tool_call`            | a `ToolUse`, with its result from the same message's `tool_results`                 | `ToolUse`, then `ToolResult`                                   |
| `tool_result`          | a result whose `ToolUse` is not in its message                                      | `ToolResult` (an orphan the audit counts)                      |
| `resume`               | `Resume` ("Continue where you left off")                                            | nothing: `turn-boundary`                                       |
| `compaction`           | `Compaction`, inserted after the messages it summarizes, which stay in the thread   | nothing: `compaction-summary`                                  |
| `system_message`       | a legacy system message, a text thread's system message                             | nothing: `instructions`                                        |
| `slash_command_output` | a text thread's slash command output section                                        | nothing: `injected-context`                                    |
| `unknown_message`      | a message of neither shape, or of a variant the reader does not know                | `Unknown`, no reason                                           |
| `unknown_part`         | a content part of a variant the reader does not know                                | `Unknown`, no reason                                           |

A mention's `content` is the text of the file, symbol, selection or other
item that Zed inlined for the model. It is a copy of workspace content, like
an attachment in Copilot Chat, so only the marker is in the user message.
`reasoning_details` (a provider's opaque reasoning metadata),
`detailed_summary`, token usage, sandbox grants, the draft prompt and the
scroll position are thread state and no record of their own.

Zed records no time per message. The `thread` record and every record after
it carry the thread's creation time (`created_at`, else `updated_at`), and
the last record carries its `updated_at`, so that the session spans the
right interval. A thread without messages is an empty session.

## The legacy LMDB store

### What it is

`ThreadsDatabase` stored the threads in LMDB through `heed`. That code
was in `crates/assistant2` and later `crates/agent/src/thread_store.rs`:

- Zed commit `c55cdd0cb9d1` (2025-01-24, "assistant2: Add thread
  persistence") created `threads/threads-db.0.mdb` with values in bincode.
- Zed commit `81ff6f7a3c6f` (2025-03-03, "Persist threads using `serde_json`
  instead of `bincode`") moved to `threads/threads-db.1.mdb`:
  `Database<SerdeBincode<ThreadId>, SerdeJson<SerializedThread>>` in the named
  database `threads` of a 1 GiB map. The key is the thread id in bincode
  (a `u64` little-endian length, then the UTF-8 id), and the value is the
  legacy `SerializedThread` as JSON. The commit says of the old store: "we
  have to bump the LMDB database version for this, so any threads created
  before now will be gone".
- Zed commit `c874f1fa9d70` (2025-06-02, "Migrate thread storage to SQLite
  with zstd compression") opened `threads.db` and, when
  `threads-db.1.mdb` existed, ran `migrate_from_heed` on start. It copied
  every thread into `threads.db` under its id, then deleted the environment.
  A thread that did not parse stopped the copy, and the environment stayed.
- Zed commit `3f1319162af7` (2025-10-17, "Remove agent1 code") removed the
  migration.

### Whether a reader is needed

So Zed does not always migrate. An environment can still hold threads that
no Zed copied:

- one that a migration stopped on;
- one that a Zed built after 2025-10-17 found first, on a host that went
  from a release before 2025-06-02 straight to one after 2025-10-17.

The m4 store is the second case. The environment is dated 2025-08-26 and
`threads.db` 2025-11-26, and nothing deleted the environment. Agent Harbor
therefore reads `threads-db.1.mdb`. A thread whose id the `threads.db`
beside it also holds is the original of a migrated copy: the audit counts
it as `duplicate-copy` and reads the copy.

`threads-db.0.mdb` holds bincode, which has no field names, of a schema
Zed dropped in 2025-03. No Zed reads it. The audit counts its entries as
`unsupported-format:zed-bincode-thread`, and as `empty-store` when it has
none.

Not converting `threads-db.0.mdb` is a deliberate, permanent non-goal, not
pending work. Zed commit `81ff6f7a3c6f` (2025-03-03) gave up the store on
purpose ("any threads created before now will be gone"), and no Zed since
reads it or migrates it. Bincode records no field names or tags, so a
reader would have to copy the exact `assistant2` struct layout of each
Zed commit between `c55cdd0cb9d1` and `81ff6f7a3c6f`. Those were about five
weeks of a preview panel, and an unknown layout would decode as wrong
values, not as an error. The count keeps such a store visible in the audit
without converting its threads.

### How it is read

`zed_session/lmdb.rs` parses `data.mdb` in place. It opens the file read-only
and uses positioned reads. It links no LMDB library and opens no
`lock.mdb`: LMDB writes its reader table into `lock.mdb` even with
`MDB_RDONLY`, and creates it when it is missing. The parser follows LMDB's
data format (`mdb.c`, `MDB_DATA_VERSION` 1):

- two meta pages, of which the one with the greater transaction id is
  current;
- the main database's B+tree, whose `F_SUBDATA` node `threads` holds the
  named database's record;
- that tree's branch and leaf pages;
- the `F_BIGDATA` overflow pages of the values too large for a node.

The page size is read from the meta page. It is 4 KiB on x86-64 and 16 KiB
on Apple silicon. Every offset is bounds-checked. A page reached twice,
a tree deeper than 32 or a node outside its page is an error, never a hang
or a panic. Duplicate-sorted databases are refused, since Zed's is not one.

The tests write LMDB files page by page in LMDB's layout
(`fixture::write_lmdb`): inline values, overflow values and a branch root.
During development, the fixtures were checked against LMDB 0.9.33's
`mdb_stat` and `mdb_dump`. Files written by LMDB's own `mdb_load`, with
16 KiB pages and an overflow value, were read back by this parser. The test
`reading_the_lmdb_store_creates_and_changes_no_file` shows that a read
leaves the directory's files, bytes and modification times unchanged, with
and without a `lock.mdb`.

## Text threads

A `SavedTextThread` (`crates/assistant_text_thread/src/text_thread.rs` at
commit `11efe82a1fa35f4c6b66a88e8c0c9fc5f5cb67a6`; `assistant_context` before
Zed commit `11eba64e685e`, 2025-10-23) is small: `{id, zed: "context",
version, text, messages, summary, slash_command_output_sections,
thought_process_output_sections}`. Agent Harbor converts it rather than only
counting it. One buffer, `text`, holds the conversation. Each message is
`{id, start, metadata: {role, status, timestamp}}` (0.4.0), or `{id, start}`
with its role in `message_metadata[id]` (0.1.0 to 0.3.0, which
`SavedTextThread::from_json` upgrades). A message runs from its `start` (a
UTF-8 byte offset) to the next message's.

Inside a message, `thought_process_output_sections` mark the model's
thinking, and become `thinking` records. `slash_command_output_sections`
mark text a slash command inserted, such as a file or a fetched page, and
become `slash_command_output` records (`injected-context`). The rest of the
message is the role's record.

A text thread records no times (its ids and timestamps are Lamport clocks)
and no project. Its records carry the file's modification time, and it has
no working directory. A text thread without message text is an empty
session. A text thread without an `id` (before 0.4.0) is named by its file
name.

## The m4 corpus

The real stores were never opened with a library that writes. The only read
of the LMDB file was a structural scan of its bytes in place, which reported
no content:

- `threads.db`: no row.
- `threads-db.1.mdb/data.mdb`: 48 KiB, 16 KiB pages, one committed
  transaction, the named database `threads` with 0 entries. The environment
  that `ThreadsDatabase::new` creates before it stores anything.
- `conversations/`: empty.

`ah session-file audit --agents zed` (2026-10-23, after this reader) reports
the empty `threads.db` and the empty LMDB store as `empty-store`, and no
session.
