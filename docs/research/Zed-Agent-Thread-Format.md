# Zed agent thread stores

Where Zed keeps its agent panel's threads, and why Agent Harbor locates and
counts them but does not convert them (`crates/ah-agents/src/zed_session.rs`).
This is FSA2m class M7 of
`milestones/2026-10-21-Fleet-Session-Archive.milestones.org`.

## Layout

Zed's paths come from `crates/paths/src/paths.rs`
(<https://github.com/zed-industries/zed/blob/main/crates/paths/src/paths.rs>).
The data directory is:

- `~/Library/Application Support/Zed` on macOS;
- `$XDG_DATA_HOME/zed` on Linux (default `~/.local/share/zed`);
- `%LOCALAPPDATA%\Zed` on Windows.

The stores are:

| path                                                          | what it is                                                                                                                | audit                                                                 |
| ------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------- |
| `<data>/threads/threads.db`                                   | the agent threads (`ThreadsDatabase`, `crates/agent/src/db.rs`)                                                           | each row `unsupported-format:zed-agent-thread`; no row: `empty-store` |
| `<data>/threads/threads-db.<n>.mdb/` (`data.mdb`, `lock.mdb`) | the LMDB thread store that preceded `threads.db`                                                                          | `unsupported-format:zed-lmdb-thread-store`                            |
| `conversations/*.zed.json`                                    | text threads (assistant contexts), under the config directory on macOS (`~/.config/zed`) and the data directory elsewhere | each `unsupported-format:zed-text-thread`                             |

`threads.db` has the table
`threads(id TEXT PRIMARY KEY, summary TEXT, updated_at TEXT, data_type TEXT, data BLOB)`,
and later Zed releases add `parent_id`, `folder_paths`, `folder_paths_order`
and `created_at`. The `data` column is a `DbThread` serialized as JSON. It is
zstd-compressed when `data_type` is `zstd`, which is the type current releases
write, or plain when it is `json`
(<https://github.com/zed-industries/zed/blob/main/crates/agent/src/db.rs>).

The audit opens `threads.db` read-only, creating no file beside it
(`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`), and reads only its row
count.

## Why there is no reader

The task allowed a reader only if it was reasonably small, and this one would
not be:

- `DbThread` is large, and it changes from release to release. It holds:
  - messages of user, agent and resume variants;
  - tool results keyed by call;
  - per-request token usage;
  - a model, a profile and a sub-agent context;
  - sandbox grants;
  - an upgrade path (`upgrade_from_agent_1`) from three versions of the
    legacy `SerializedThread`.
- Reading it needs a zstd decoder.
- Reading the LMDB generation needs an LMDB reader.
- No audited host holds a Zed thread to check a reader against. On m4, the
  `threads` table is empty, the LMDB environment holds no record, and the
  `conversations/` directory is empty.

A reader written against the source alone could not be validated. Instead,
discovery reports every Zed store, so that a host that does hold Zed threads
shows them as skipped under `unsupported-format:<kind>` instead of not at all.
`ah session-file inspect --agent zed` and `convert --from zed` refuse, saying
the threads are not converted. A reader is future work, for when a host holds
real threads to check it against.

## The m4 corpus

`ah session-file audit --agents zed` (2026-10-23) found two store directories:
`threads.db` with no row (`empty-store`) and the LMDB environment
(`unsupported-format:zed-lmdb-thread-store`).
