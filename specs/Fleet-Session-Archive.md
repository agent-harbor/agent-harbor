---
title: Fleet Session Archive — Importing Native Sessions into the Central Server
status: Draft
last_updated: 2026-12-24
---

# Fleet Session Archive: Importing Native Sessions into the Central Server

## Summary

In the steady state of Agent Harbor, session recordings stream to a central
server: an operator's self-hosted OSS server, or the commercial platform at
agent-harbor.com. The server archives them as AHR and builds the search
index over them. [Federated-Session-Search.md](Federated-Session-Search.md)
fills a gap: it asks enrolled executors to search their unrecorded,
agent-native sessions locally, and the two result sets are combined for
the user.

This spec adds the third path, **import**:

1. An agent-native session file that Agent Harbor never recorded is
   converted to AHR. That covers Claude Code, Codex, AntiGravity, OpenCode,
   Grok, Cursor and others.
2. The AHR is uploaded to the central server as an _imported_ session,
   through the same recording endpoints that live sessions use.
3. From then on it is an ordinary recorded session: archived, compressed
   (AHR's Brotli blocks against the native, uncompressed JSONL), searchable
   through the server's standard index, and resumable on any executor of
   the fleet.

The motivating case is the operator's own fleet history. Sessions run by
hand in tmux across a dozen machines are imported once (a backfill) and
then periodically, until the fleet runs under Agent Harbor. One question it
must answer is _"which session opened pull request X, and why did it stop?"_,
by searching for the PR's URL or for its body text: an agent wrote the body,
so the body is in the session that opened the PR.

## Implementation Status

| Component                                                              | Status | Notes                                                                                                                                 |
| ---------------------------------------------------------------------- | ------ | ------------------------------------------------------------------------------------------------------------------------------------- |
| Import dry-run over real stores (`ah session-file audit`)              | ✓      | FSA1, first audit of 8 Linux hosts 2026-10-21                                                                                         |
| Converter fixes found by importing real stores                         | ✓      | FSA2 (Linux), FSA2m (macOS) and FSA2w (Windows)                                                                                       |
| Faithful import: provenance metadata, sub-agents, original timestamps  | ✓      | FSA3                                                                                                                                  |
| Server: imported-session registration + recording upload               | ✓      | FSA4                                                                                                                                  |
| Server: full-content session index and `GET /api/v1/search/sessions`   | ✓      | FSA5; see §4                                                                                                                          |
| Bulk and incremental import from a host (`ah session import --upload`) | ✓      | FSA6; see §3 "Bulk import"                                                                                                            |
| Resume an archived session on any executor (`resume-ahr`)              | ✓      | FSA7: this machine or an enrolled executor; see §5                                                                                    |
| Resume a native session in place on the executor that holds it         | ✓      | FSA7b: `--native <agent>:<id> --executor <e>`; built, not available in this release; see §5                                           |
| Fleet backfill and periodic import                                     | ☐      | FSA8, in progress: the hourly import is built (paused since 2026-12-05); the backfill is open; see §3 "The backfill's reconciliation" |
| Session properties in place of the `imported` marker                   | ✓      | FSA10, and FSA10b for the hosted backfill in `ah-migrate`; see §3 "Session properties"                                                |
| Masked, audited and budgeted session search on a multi-tenant server   | ✓      | FSA11; see §4 "Access on a multi-tenant server"                                                                                       |
| Tenant-scoped personal chat history                                    | ✓      | FSA12; see [Encrypted-Chat-History-Database.md](Encrypted-Chat-History-Database.md)                                                   |
| Import writes that never block the hub's request handling              | ✓      | FSA13                                                                                                                                 |
| Acceptance: the pull-request runbook on the server                     | ☐      | Planned (FSA9), after FSA8                                                                                                            |

Plan: [2026-10-21-Fleet-Session-Archive.milestones.org](../milestones/2026-10-21-Fleet-Session-Archive.milestones.org).

## 1. Motivation

Measured on the operator's fleet on 2026-10-21:

- **Native stores are large and uncompressed.**
  - Claude Code: about 20 GB of JSONL across 15 hosts.
  - Codex: about 65 GB.
  - AntiGravity, OpenCode, Cursor and Grok: several more GB.
- **Native stores expire.** Claude Code deletes transcripts that have been
  inactive for `cleanupPeriodDays` (default 30), and every host's store
  began around 2026-09-22. Hosts get reinstalled or retired. An Agent
  Harbor branch's copy of `$HOME`, transcripts included, goes when the
  branch is removed.
- **Native sessions resume only where they were recorded, and only in the
  agent that wrote them.** Nothing resumes a third-party session that sits
  on another machine.
- **Questions span the fleet.** About 300 PRs opened by fleet sessions were
  open or closed unmerged. Finding the session behind one meant grepping
  every host (dotfiles `bin/fleet-pr-sessions`), and some hosts were
  unreachable at any given moment.

## 2. Goals and non-goals

### Goals

1. **One store, one index.**
   - An imported session lives where recorded sessions live: a session row,
     plus `{recordings_dir}/{id}/events.ahr`, plus `recordings_index`.
   - It is indexed by the same server index.
   - No parallel archive, no second index.
2. **Searchable by content.** The index covers user and assistant text,
   tool calls, and tool output, for every recorded session, imported or
   live, within the bounds of § 4. A PR URL or a sentence of a PR body
   within those bounds finds the session that produced it. ☐ A hit whose
   session was too long to be indexed in full says so (`index_truncated`).
   _Design choice, 2026-12-21._
3. **Faithful.** The import keeps what the native file says: original
   timestamps, cwd, git branch, agent and agent version, model, and the
   parent session of a sub-agent transcript. It also keeps the origin host,
   the native session id and the native path. Records the converter does
   not understand are kept as raw AHR records, not dropped.
4. **Idempotent and incremental.** Importing the same file again changes
   nothing. A native file that grew uploads only its new events. A file that
   was rewritten, or a newer converter version, re-imports the session in
   place.
5. **Resumable anywhere.** An archived session, imported or recorded, can be
   resumed on any executor in the agents that support AHR import
   (Agent-Session-Supervision.md `AhrImportCapability`). A native session
   that has not been imported can be resumed in place on the executor that
   holds it (Federated-Session-Search.md §7.1).
6. **Combined with federated search.** A federated native hit and an
   imported session from the same `(origin_node, agent, native_session_id)`
   are one result.

### Non-goals

- Keeping the native bytes on the server. The AHR is the archive. The
  native file stays on its host for as long as the host keeps it, and
  re-import from it is possible while it does.
- Two-way sync, and writing to a host's native store during import.
- Redacting secrets in transcripts. The server holds what the hosts already
  hold. Access control, and encryption at rest where the server has it, are
  the protection.

## 3. Import flow

```
host                                          central server
────                                          ──────────────
discover native stores (FSS §4)
for each session file:
  read_native_session → timeline
  + provenance (origin, native id/path,
    agent+version, parent, timestamps)
  write AHR frames (converter_version)
  POST /api/v1/sessions/import  ───────────►  find or create the session row
    (+ native_len, native_sha256,             (+ provenance; recording under
     native_prefix)                           generations; idempotent on
                                              origin+agent+native id)
                                ◄───────────  {session_id, action,
                                               acknowledged_seq,
                                               converter_version,
                                               native_len, native_sha256,
                                               recording_generation}
  POST …/{id}/recording/append  ───────────►  standard append (frames past
       (frames past the ack,                  the high-water mark), refused
        X-AH-Recording-Generation)            for another generation
  POST …/{id}/recording/finalize ──────────►  standard finalize → index the
       (X-AH-Recording-Generation)            full recording
```

- **Registration** (`POST /api/v1/sessions/import`) creates a session row
  without placing or launching an agent. It records the provenance fields
  and `VcsInfo` (repo, branch) where the native file has them, and gives the
  session the one property its recording needs (Session properties, below).
  - The `sessions` table has no kind column. An imported session is one with
    a row in the `imported_sessions` table, which holds the provenance (origin node, agent, agent version, model, native
    session id, native path, the importing host's name, `converter_version`,
    and `native_len` and `native_sha256`, the length and hash of the native
    bytes the recording was converted from), the native links (below), the
    owner and the unique key below. `parent_session_ids` and
    `continues_from` use the columns `sessions` already has. `VcsInfo` is
    not a `sessions` column: an API session reads it from the session's
    `task_launch_params` row (`repo_url`, `branch`, `commit`), so the
    registration writes one, with an empty prompt (an imported session had
    no Agent Harbor task). A side table leaves the `sessions` column lists,
    which every session query reads in both database dialects, unchanged.
  - **Session properties.** Nothing in the server branches on a session
    having been imported. What an imported session lacks (filesystem
    snapshots, a placement, a live run) is a valid state for other sessions
    too, so the server decides from properties that every session has,
    imported or not, and the provenance only describes the session
    (operator direction of 2026-11-06, FSA10; until then a
    `sessions.imported` marker copied the existence of the
    `imported_sessions` row onto the session row):
    - **How the recording is received**: `sessions.recording_generation`,
      `NULL` or an integer from 1.
      - `NULL`: the server ingests the recording from the running session.
        It is uploaded through the live append path, which neither requires
        nor reads a generation, or the QUIC ingest helper, and the server
        itself appends the `SubAgent` events it projects from the session's
        sub-sessions (Sub-agents and forks, below).
      - Set: only the session's origin node uploads the recording, under
        recording generations (Recording generation, below), and the value
        is the current generation. Every append and finalize names it and
        takes the session's events lock; the QUIC ingest refuses the
        session; no sub-session's events are projected into it; and a
        `session_import` token reaches its recording routes only when the
        import registration names the token's executor as the session's
        origin (Authentication, below).
      - The import registration sets it to 1 in the transaction that writes
        the `imported_sessions` row (`RecordingGenerations::start`, from
        `ImportedSessions::insert`), and raises it with every `reimport` and
        `append` registration (`RecordingGenerations::advance`). Nothing
        else writes it.
      - **Direct sessions do not carry it.** A direct session's daemon
        streams the recording through the live append path while the
        session runs, resuming from `acknowledged_seq`; no registration
        truncates or supersedes it, so it has no generation to name, and
        its uploader sends none. Its uploads are already restricted to its
        origin by `X-AH-Device-Id` (`require_direct_upload_origin`, REST
        `PUT /api/v1/sessions/{id}/direct`). Giving it the property would
        require generation semantics it does not have. Registered and
        launched continuations (§5), and placed and recorded sessions, do
        not carry it either.
      - It is on `sessions` because every principal that has to obey it
        reads that table: the request role in its signed tenant
        transaction, and on the hosted platform the background worker
        login, which also projects sub-session events and holds no grant on
        the request-signed `imported_sessions`
        (Hosted-Tenant-Isolation.md). No session query's column list reads
        it; the gates read it alone (`RecordingGenerations::get`,
        `SessionStore::recording_generation`).
    - **Whether the session has filesystem snapshots**, derived from its
      snapshot state and never from how it was created: a session has them
      when its row names a `head_snapshot_id`, a `base_snapshot_id` or an
      `agentharborfs_branch_id`, or when it has a snapshot or moment of its
      own in `fs_snapshots` (the session timeline's)
      (`SessionStore::ids_with_filesystem_snapshots`). An imported session,
      a direct session and a registered continuation have none until one is
      taken. The search hit's `has_filesystem_snapshots` is this (§4).
    - **Provenance** stays in `imported_sessions`: the origin node and
      host, agent, agent version, model, native session id and path, which
      describe the session (the session index, §4, and the search hits
      show them), beside the registration's own state (the key, the
      native-file check values, the native links and the owner), which only
      the registration route uses. The `session_import` scope's check of
      which executor's import a session is reads the key's `origin_node`.
    - Migration `20261107000100_sessions_recording_generation` (both
      dialects) adds the column with its `CHECK`, gives every session marked
      `imported` the generation of its `imported_sessions` row (1 when the
      row has none), leaves every other session `NULL`, and changes no grant
      or policy. On PostgreSQL that backfill runs in a `DO` block that lifts
      FORCE RLS on both tables for its statement and restores it, as
      `20261027000200` does. The migration is released (`v0.6.17`) and is
      not edited; the `dev` range check refuses its `DO` block (§8).
    - Conversions after the migration go forward through a data step, not
      through the migration chain (operator decisions 2026-11-12 and
      2026-11-16, FSA10b): `RecordingGenerations::backfill_postgres`, which
      `ah_local_db::migrate_postgres_to_current` runs after the PostgreSQL
      migrations, on the same connection and under the same advisory lock,
      before it returns: in the product phase of the `ah-migrate` one-shot
      (`--phase full-current`) on a hosted database, under the migration
      login, and on the open paths of a single-tenant PostgreSQL deployment.
      It converts every session marked `imported` whose
      `recording_generation` is still `NULL`, the same way as the migration,
      so it changes nothing where the migration or the compatibility trigger
      already converted, and nothing on a later run. It converts what neither
      saw: a marked row written with triggers suppressed
      (`session_replication_role = replica`, as logical replication's apply
      and `pg_restore --disable-triggers` write rows). A converged hosted
      database forces row-level security on `sessions` and
      `imported_sessions`, the owner included, and the migration login
      matches none of their policies; so, in one transaction, the step lifts
      FORCE on each table where it is set, updates, and sets FORCE again
      before it commits. No other session sees the relaxed state (the table
      lock is held to the commit), as with `ah-migrate`'s
      `adopt_unowned_resource_branches`. If the step fails, the call fails
      and `ah-migrate` exits non-zero, so the hosted servers it gates do not
      start; a re-run converts, and so does the session's next import
      registration, which starts its generation.
    - `sessions.imported`
      (`20261027000200_sessions_imported_marker`) and
      `imported_sessions.recording_generation` are no longer read or
      written by the server. They stay until a flatten: dropping a column is
      not a backward-compatible change within a lineage
      (docs/Database-Migrations.md rule 8), and the build before FSA10 still
      reads and writes them when a failed hand-over gives it the database
      back (Live-Upgrades.md LU-REQ7). Until then two triggers keep the
      marker and the property in step: an older build's registration marks
      `imported`, which starts the generation from its `imported_sessions`
      row, and this build's start marks `imported`, which the older build's
      projection reads. The generation value is not mirrored: an upload
      naming a generation the other build does not hold is `409`, and its
      client registers again.
  - Creating a session through `SessionStore::create_session` takes a task
    request and queues the agent for placement. Registration writes the
    `sessions` row (status `completed`, the cwd as its workspace path, the
    first and last native record times as its start and end, and the agent
    as its `agent_config` when the server knows the agent's name), the
    `task_launch_params` row and the `imported_sessions` row in one signed
    tenant transaction, with no placement: no executor claims a terminal
    session (`ah_local_db::ImportedSessions`).
  - The session's owner is `imported_sessions.owner_user_id` (Authentication
    below; `NULL` is the deployment owner of a single-user server): `sessions`
    has no owner column, and `tasks.created_by_user_id` belongs to a task an
    imported session does not have.
  - **Request and response.** The request is JSON
    (`ah_rest_api_contract::SessionImportRequest`): `agent`,
    `native_session_id`, `converter_version`, `native_len`, `native_sha256`
    (required); `native_prefix`, `prefix_stable` (default `true`), and the
    optional provenance `device_id` (Authentication below), `origin_host`,
    `native_path`, `agent_version`, `model`, `cwd`, `vcs`, `started_at`,
    `ended_at`, `parent_native_session_id` with `parent_relation`, and
    `continued_in_native_session_id`. The response
    (`SessionImportResponse`) is `session_id`, `action`,
    `acknowledged_seq`, the stored `converter_version`, `native_len` and
    `native_sha256`, `origin_node`, and `recording_generation`, which the
    upload names (Upload format below). A malformed request (an agent name
    that is not 1–64 ASCII letters, digits, `-`, `_` or `.`, an empty id, a
    hash that is not 64 lowercase hex digits, a parent id without its
    relation) is `400`.
- **The key** is `(origin_node, agent, native_session_id)`, unique within
  the tenant (`org_id`).
  - `native_session_id` is the converter's source identity (the native
    metadata, else the per-agent path rule of Native-Session-Migration.md
    R3). When that names none, it is the session row id for a session of a
    SQLite store, and for Grok the session directory
    (`~/.grok/sessions/<cwd>/<session-uuid>/chat_history.jsonl`), which R3
    deliberately does not use as a conversion target's id. A session that
    still has none cannot be imported; the audit (§6) counts it as a
    provenance failure.
  - Registering an existing key returns the existing session and its
    `acknowledged_seq`, after applying the native-file check below.
  - A higher `converter_version`, or a failed native-file check, makes the
    server truncate the recording and accept a full re-upload. The
    recordings index has no truncate operation yet; FSA4 adds one, and it
    also drops the cached writer of `AhrEventWriterRegistry` for the session.
    A writer that another server process sharing the recordings directory
    cached still holds the removed file open, so a cached writer is reused
    only while `events.ahr` is the file it opened (same device and inode, or
    on Windows the same volume serial number and 128-bit file id), and is
    reopened otherwise. The identity is read on each write and holds no
    descriptor or handle of its own: the cached writer's open file keeps its
    identity from being reused.
  - A lower `converter_version` than the stored one is refused with `409`
    and changes nothing, so a host running an older `ah` cannot undo a
    re-import made by a newer one. The body names the stored
    `converter_version`.
  - `converter_version` is raised when the frames a native session converts
    to change for the same input: a new mapping, a changed payload, a
    record that used to be carried raw and is now mapped. The reason stored
    with a record carried raw (`not_understood`, `no_session_event`,
    `partially_mapped`) is diagnostic and not covered by the version: a
    converter that learns a record type it carried raw, and still carries
    it raw with another reason, keeps the version, and nothing is
    re-uploaded. _Approved 2026-12-06 by ZK (session-owner records without
    a converter-version bump)._
  - Registering an existing key whose recording is finalized reopens the
    recording, for imported sessions only, so that a native file that grew
    can append its new events (Goal 4). The standard append route refuses
    any append to a finalized recording with `409`, and finalizing again
    re-indexes the session. A live session's recording is finalized by
    segment, one per run of the session
    ([Auto-Daemonization.md § AHR streaming upstream](Auto-Daemonization.md#ahr-streaming-upstream)
    item 3).
  - `origin_node` is the executor id of the importing machine: the one the
    server derives from the machine's device id (`ah_device_id::DeviceId`),
    as self-enrollment does (`device_scoped_executor_id`), or the executor
    id of the credential that authenticated the request. It is therefore the
    same `origin_node` that the machine's federated `agent_native` hits
    carry, so the two merge (Goal 6). A request authenticated with an API
    key carries the device id; one authenticated with an executor token
    takes the executor id from the token and ignores any device id.
- **Sub-agents and forks** are sessions of their own (Goal 3). The
  conversion names the parent by its native session id
  (`parent_native_session_id`, with `parent_relation` `sub_agent` or
  `fork`), because the importing host does not know server ids. The
  registration carries it, and the server resolves it under the same
  `origin_node` and agent to the parent's session id for
  `parent_session_ids` (FSA4).
  - The two sessions may register in either order: registering a session
    links it to its parent when the parent is imported already, and links
    the imported sessions that name it as their parent, so the link is made
    by whichever registers second (`ImportedSessions::resolve_links`). A
    session with the same parent id from another origin node or agent is not
    linked.
  - A parent that Agent Harbor recorded is never imported (Exclusions,
    below), so no imported session resolves the link. Its sub-agents and
    forks are imported all the same, linked to the session that recorded
    it: the import looks the parent's native id up in the recorder's
    ledger, which names that session, and the registration carries its id
    as `parent_session_id` beside `parent_native_session_id`. The server
    sets `parent_session_ids` to it when that session exists in the
    caller's tenant, whatever kind of session it is (a direct session its
    host's daemon registered, a placed one, a recorded one). An id the
    tenant does not hold (the recording never reached this server, or it
    is another tenant's) does not refuse the registration: the session is
    imported without that link, and the server logs it. A link
    `resolve_links` makes to an imported parent of the same native id is
    then replaced by the named one, at every registration that names it.
    The recorded parent receives none of the sub-agent's events: the link
    is made only in `parent_session_ids`, which registers no fan-out, and
    an imported sub-agent's upload publishes to its own subscribers alone
    (below).
  - No sub-agent's events are projected into a recording its origin
    uploads under recording generations (an imported session's; Session
    properties, above). The server projects a live sub-session's events into its
    parent: it wraps each in a `SubAgent` event and appends it to the
    parent's events, `events.ahr` and high-water mark (the fan-out
    registered by `parentSessionId` when the sub-session is created, and the
    projection of a delivered event to the `parent_session_ids` of its
    session). Such a recording (an imported one is the conversion of its
    native file alone) takes its frames and their sequence numbers only
    from its origin's uploads, under its recording generation. A server-written frame would take a
    sequence number the next upload needs and move the high-water mark past
    frames that were never uploaded, so a grown file's `append` would skip
    them; it would also escape the generation check and survive no
    re-import. The projection therefore skips every parent whose
    `recording_generation` is set (a `sessions` row in the child's tenant,
    Session properties above): neither its recording nor its subscribers
    receive the wrapped event.
    - An imported sub-agent is linked only through `parent_session_ids`
      and is a recorded session of its own. Its upload publishes to its own
      subscribers, and the parent's recording is unchanged.
    - A live session may name an imported session as its parent (any
      session of the tenant may be one). It keeps the link, and its own
      recording, but the imported parent receives none of its events.
    - The check is `DatabaseSessionStore::without_origin_uploaded_parents`,
      applied on each projection path. It reads the parent's
      `recording_generation` (`SessionStore::recording_generation`) through
      the store that makes the projection: the request store in the
      request's signed tenant transaction, and on the hosted platform the
      background store on the worker login, which needs no grant on
      `imported_sessions` for it. The column is the check's only source, so
      every store decides alike. A failed read projects nothing. The
      in-memory store holds no such session: registration writes database
      rows only.
  - A session that was continued in another names its continuation
    (Claude Code 2.1.280's `continued-in` record, `continuedInSessionId`,
    which the conversion carries raw): the registration carries it as
    `continued_in_native_session_id`, and the server resolves it the same
    way, in either order, to the continuation's `continues_from`. The record
    is appended to the old session's transcript when it is continued, so it
    usually arrives with an `append` registration after both sessions were
    imported; links are refreshed on `created`, `append` and `reimport`.
  - Claude Code: a sub-agent's transcript is
    `<slug>/<session-id>/subagents/agent-<id>.jsonl`. Its records carry the
    parent's `sessionId`, so the sub-agent's native session id is the file
    stem (the per-agent path rule, which federated hits also use), and
    importing a session imports its sub-agent transcripts too.
    A forked transcript names the session it was forked from in a
    `fork-context-ref` record (`parentSessionId`, relation `fork`).
  - Codex: every thread is a rollout of its own. A spawned sub-agent's
    `session_meta` names its parent in `parent_thread_id` or
    `source.subagent.thread_spawn.parent_thread_id`; a fork names its
    origin in `forked_from_id`.
  - AntiGravity writes no sub-agent transcript: the transcript flattens a
    sub-agent into `INVOKE_SUBAGENT` entries, which stay in the parent.
  - OpenCode keeps a sub-agent's session as a session of its own whose
    `session` row (or session file) names the spawning session in
    `parent_id` (`parentID`).
- **Native-file check.** It decides between "unchanged", "grown" and
  "rewritten" (Goal 4) without the server ever seeing the native bytes.
  - The _covered bytes_ of a session are the native bytes it is converted
    from. For a session that is a file of its own (every JSONL store), they
    are the file's bytes up to and including its last newline, so a record
    still being written is never covered. For a session stored in a
    database that holds many sessions (Goose `sessions.db`, OpenCode
    `opencode.db`), in OpenCode 1.1's `storage/` tree (a session file, its
    message files and their part files), or in a trajectory store read as
    the conversation (an AntiGravity `conversations/<id>.db` or the IDE's
    sealed `.pb` with no transcript), they are the session's records,
    serialized as JSON Lines in conversation order: each SQLite row column
    by column, each storage file's text, each trajectory step as rendered
    (`crates/ah-agents/src/session_watchers/store_records.rs`,
    `agy_session::trajectory::read_store`).
  - The conversion is prefix-stable: converting a prefix of the covered
    bytes yields a prefix of the frames that converting all of them yields,
    with the same sequence numbers (FSA3). This is what makes "upload the
    frames past `acknowledged_seq`" correct for a grown file.
    - Every agent is converted record by record with the agent's own
      parser (the one its live watcher uses), and every record yields its
      frames or a raw record (Upload format below), so none is dropped.
    - It holds for every session that is a JSONL file: Claude Code, Codex,
      Gemini, Qwen, Copilot, Grok, an AntiGravity transcript and Goose's
      JSONL. The frames of a line depend only on that line and the lines
      before it (and, for an AntiGravity result that names no call, on the
      conversation database the pairing consults).
    - It does not hold for a store session: OpenCode updates part rows in
      place and a trajectory store rewrites steps. The conversion result
      says so (`prefix_stable: false`), and such a session is re-imported in
      full whenever it changes, never appended to (FSA6).
    - The read-only sources (Cursor, VS Code Copilot Chat, Windsurf, Zed) and
      a pre-0.4x Gemini CLI session (one JSON document) are converted from the events their readers hand on, which include every
      record they do not convert as an `Unknown` event with its raw record
      (Native-Session-Migration.md R2); those are carried raw. Such a
      conversion is not prefix-stable either. Its covered bytes are its
      frames' payloads as JSON Lines: the conversion reads no record bytes
      in order, and a store such as the Cursor IDE's `state.vscdb` holds
      many conversations, so the file's bytes would change with every other
      conversation's. A change re-imports the session in full.
  - The registration request carries `native_len` (u64, the length in bytes
    of the covered bytes now) and `native_sha256` (lowercase hex SHA-256 of
    them). When the client knows the length the server stored for this key
    (from its per-file state, or from a previous response), it also carries
    `native_prefix`: `{len: u64, sha256: string}`, where `len` is that stored
    length and `sha256` is the SHA-256 of the first `len` covered bytes now,
    or of all of them when there are fewer.
  - `imported_sessions` stores `native_len` and `native_sha256` per key, and
    every registration response returns the stored values with an `action`:

    | Case (existing key, same `converter_version`) | `action`    | Effect                                                                           |
    | --------------------------------------------- | ----------- | -------------------------------------------------------------------------------- |
    | no `native_prefix`                            | `verify`    | nothing changes; the client re-registers with `native_prefix`                    |
    | prefix matches, `native_len` equal            | `unchanged` | nothing changes                                                                  |
    | prefix matches, `native_len` larger           | `append`    | stores the new length and hash; reopens a finalized recording                    |
    | prefix does not match                         | `reimport`  | truncates the recording; stores the new length and hash; `acknowledged_seq` is 0 |

    A new key answers `created`, and a higher `converter_version` answers
    `reimport`. The prefix matches when its `len` equals the stored length
    and its `sha256` equals the stored hash.

  - The registration says whether the session's conversion is
    prefix-stable (`prefix_stable`, default `true`; FSA3's conversion result
    has the value). A session that is not (a store session) and whose prefix
    matches with a larger `native_len` answers `reimport`, not `append`: a
    frame it already uploaded may differ from the one the grown session
    converts to.
  - `reimport` is crash-safe and taken once. The server first stores a
    placeholder hash that no native file has (64 zeros, which a request may
    not carry). Then, in one transaction, it compare-and-sets the
    placeholder to the new values, truncates the recording (removes
    `events.ahr` and drops its cached writer), resets the index row and
    deletes the session's entry in the session index (§4). The
    compare-and-set comes first: it locks the row and proves the
    placeholder is still there, so of two registrations that both stored it
    only the first truncates, and the other is answered `409` without
    touching a recording the first one's client may already be uploading. The
    same transaction raises the session's `recording_generation` by one
    (`sessions.recording_generation`, 1 at creation; Session properties
    above). The removal of `events.ahr` is a filesystem change, which a
    rollback does not undo: a crash or an error after it and before the
    commit leaves the placeholder with the old generation, the old
    `acknowledged_seq` and no recording. The placeholder marks that state.
    While a session's stored hash is the placeholder, its `recording/append`
    and `recording/finalize` are answered `409` whatever generation they
    name, so no upload writes into the emptied recording, and the next
    registration re-imports again. The server takes the session's events
    lock (below) before that transaction and releases it after the commit. `append`
    reopens a finalized recording before it stores the grown values, for the
    same reason as the placeholder, and raises the generation in the
    transaction that stores them, holding the events lock across both. A
    finalize of the earlier upload still in flight would otherwise mark the
    reopened recording final again after the reopen; the grown values being
    stored, no later registration would reopen it, and the new frames would
    be refused. Each store is a
    compare-and-set on the values read, and a registration that loses it to
    a concurrent one is answered `409`; the client registers again.

  - The values are stored at registration, before the upload. An upload
    interrupted after that is resumed by the next run: the prefix matches,
    and the frames past `acknowledged_seq` are exactly the missing ones.
  - The client's per-file state (FSA6) is a cache of `session_id`,
    `native_len`, `native_sha256`, `converter_version` and the file's
    modification time. A file whose length and modification time are
    unchanged is skipped without a request; the server's stored values are
    authoritative whenever the two disagree.
    - It lives in `$AH_HOME/session-import/<server key>/` (the first 16 hex
      digits of the SHA-256 of the server's base URL): a journal,
      `state.jsonl`, with a line per change, appended and synced as each
      happens, the last line of a key winning. A torn last line (a run
      killed mid-write) is ignored, and the next writing run ends it with a
      newline before it appends, so its own first line is kept. A run that
      completed compacts it. A run lock (`run.lock`) refuses a second writing
      run to the same server, so two imports never race their registrations.
    - The fingerprint is the file's length and modification time, and for a
      SQLite store also its write-ahead log's. It proves nothing for an
      OpenCode `storage/` session, whose message and part files change beside
      the session file: such a session is converted every time it is in
      scope. After a conversion, covered bytes equal to the cached
      `native_len` and `native_sha256` (same converter) are skipped without a
      request too; this is what spares the sessions of a SQLite store that
      changed elsewhere.
    - The values the server stored at registration are written to the
      state at once, before the upload, so a run killed during the upload
      sends the right `native_prefix` next time, is answered `unchanged`, and
      uploads the missing frames past `acknowledged_seq` instead of having the
      session re-imported.

- **Recording generation.** A re-import or an append supersedes an upload
  that may still be running: a client that registered before it (or that
  registers concurrently and loses) can still be sending frames or the
  finalize of the old one. Each upload therefore names the generation it belongs to:
  - Every `recording/append` and `recording/finalize` request of a session
    under recording generations (`sessions.recording_generation` set,
    Session properties above; today an imported session) carries the header `X-AH-Recording-Generation` (decimal
    `u64`), the `recording_generation` of the registration response the
    client is uploading for. One without it is `400`.
  - When it is not the stored generation, or a re-import holds the session
    (its stored hash is the placeholder, Native-file check above), the
    request is `409`, and it changes neither `events.ahr` nor the index row. The body names the
    stored generation and the one received, for example
    `{"error": "stale recording generation", "recording_generation": 2, "received_recording_generation": 1}`.
    The client stops that upload and registers again, then follows the
    action of the new response.
  - The check and the request's effect are serialized with the truncation by
    the session's events lock, the advisory lock on `events.ahr.lock` that
    every writer of the session's `events.ahr` takes
    (`AhrEventWriterRegistry::lock_session`). An append holds it from the
    generation check until its high-water mark is stored, a finalize until
    the recording is marked final, a re-import from before its transaction
    until after the commit, and an append registration from before its
    reopen until its grown values and generation are committed. An append that holds the lock first
    completes in the old recording, whose frames the truncation then
    removes; one that waits for it reads the committed generation and is
    refused. The lock is a file lock, so the order also holds between server
    processes that share the recordings directory. Every holder takes it
    before any database lock.
  - Sessions whose recording the server ingests from the running session
    (`recording_generation` `NULL`: live, direct and continuation sessions)
    are not affected: their recording routes neither require nor read the
    header and take no lock across a request. Their recording is a sequence
    of segments instead, one per run of the session, and a reader returns
    the segments in order as one recording
    ([Auto-Daemonization.md § AHR streaming upstream](Auto-Daemonization.md#ahr-streaming-upstream) item 3).
  - The HTTP routes above are the only upload path of a session under
    recording generations.
    The QUIC ingest helper (`quic_recording_ingest::ingest_recording_stream`,
    the same append over a stream of frames) carries no generation, so it
    refuses a session of its caller's tenant whose `recording_generation`
    is set before it reads a frame. No route or enrollment stream invokes the helper today:
    the enrollment connection's streams carry heartbeats and control
    messages only. The refusal keeps a later wiring from bypassing the
    generation check.
- **Upload format.** The import uploads the AHR as the live uploader does:
  length-prefixed record frames with the frame-count and last-sequence
  headers, plus the recording generation above. Two properties of the
  standard routes bind it:
  - Frame sequence numbers start at 1. The server drops every frame whose
    sequence is at or below `acknowledged_seq`, which starts at 0.
  - The append route accepts a request body of up to 64 MiB
    (`RECORDING_APPEND_MAX_BODY_BYTES`), not the server's 2 MiB default: the
    AHR record format bounds a frame only by its `u32` length, and one native
    record (a tool output of several MiB) is one frame. An import's frame
    payload is at most 32 MiB (`MAX_FRAME_PAYLOAD_BYTES`), half the route's
    bound, so a frame always fits in an append of its own. A payload over it
    keeps its event: its longest string values (the tool output, the message,
    the raw native line) are cut at a character boundary and end with a note
    saying so, until it fits, and the extension object (`ah_import`, below)
    gets the key `truncated` with the payload's `original_bytes`, its
    `original_sha256` and the JSON pointers of the cut values (`fields`). A
    payload that shortening sixteen strings does not bring under the bound
    becomes a raw record (`native_type` `oversized_payload`, reason
    `not_understood`) of its first 16 MiB less 4 KiB, marked the same way.
    The conversion reports each cut as a warning. This is the only place the
    import drops native bytes, and only past 32 MiB in one record. It changes
    no frame a server can already hold (no append of a frame over the old
    2 MiB limit ever succeeded), so it does not raise `converter_version`.
  - The recording's `AgentEvent` payloads are `SessionEvent` JSON
    (`ah_rest_api_contract::SessionEvent`), the type every reader of
    `events.ahr` on the server decodes. A payload of another type is skipped
    with a warning. Before FSA3, `ah session import` wrote serialized
    `ObservedEventKind` payloads, which only the `ah-cli` readers decode.

  The frames of an imported session (FSA3):
  - Conversation records map to `UserInput`, `Thought` (thinking text with
    the reasoning `session-file:thinking`, as the live recorder writes it),
    `ToolUse` and `ToolResult`. A tool result is a frame of its own, with
    the call's id and tool name, so a later record never rewrites an
    earlier frame.
  - Session information is a `Log` event at `info` level. Its payload also
    has the key `ah_import`, an object with `"record": "session_info"` and
    the fields: `converter_version`, `agent`, `origin_host`, `native_path`,
    `native_session_id`, `parent_native_session_id`, `parent_relation`,
    `cwd`, `git_branch`, `agent_version`, `model`. Frame 1 is always one,
    written with the first record, with every field known before it and
    every field it states; another follows whenever a later record reveals
    or changes a field, carrying only the changed
    fields. A branch switch part-way is therefore kept.
    A pull request the session links (a Claude Code `pr-link`) is session
    information too: `pr_url`, `pr_number`, `pr_repository`, the keys of the
    session-file reader's `SessionInfo`, so the index reads it as session
    metadata (§4); the `pr-link` record is also kept raw.
  - Frame 2 is the session's account handoff, a `SessionAccountHandoff`
    event ([Persistent Agents](Persistent-Agents.md) § Seeding a session, "A
    seeded parent's history exposure"). An imported session ran under no
    Agent Harbor account, so the handoff is that of a session with no
    account: no associated account, no allow-list, and an empty exposure
    set. Its workspace facts are the import's: the repository the native
    file names for the session's working directory (none when it names
    none), and a view that is the whole workspace, since no Agent Harbor
    workspace parked anything. The handoff is derived from the native file
    alone, so converting the same file twice gives the same frames.
  - A native record without a `SessionEvent` mapping is a `Log` event at
    `debug` level whose message is the native record verbatim, with
    `ah_import` `{"record": "native", "native_type", "reason"}`. The reason is
    `not_json`, `not_understood` (an unknown record type or shape),
    `no_session_event` (a known record that maps to no event, such as Codex
    `event_msg` or AntiGravity `SYSTEM_MESSAGE`) or `partially_mapped` (a
    record with a part that has no mapping, kept whole in addition to its
    mapped events). The server decodes it as an ordinary log event, so no
    reader skips it, and its text, a URL included, reaches the index.
  - `SessionEvent` ignores keys it does not know, so `ah_import` changes
    nothing for a reader that wants only the event; the server's delivery
    bookkeeping adds keys the same way. A reader that knows the import reads
    the key from the raw payload.
  - Every frame carries its native record's timestamp, in the record's
    `ts_ns` and in the event's `timestamp` (Unix milliseconds). A record
    without one takes the latest earlier record's, else the session's start
    where a side file records it (Grok writes no per-record time; its
    `summary.json` has `created_at`), and 0 (unknown) otherwise.
  - A parser that projects a few record types and returns nothing for every
    other one cannot tell a known record from an unknown one (Copilot's):
    such a record is carried as `not_understood`.

- **`converter_version`** is the integer constant `CONVERTER_VERSION` in
  `crates/ah-cli/src/session_import.rs`, beside the import pipeline, and is 2
  (version 2 adds the account handoff, frame 2). It is raised whenever the
  frames a native session converts to change, so that the server re-imports what an older converter produced.
  The AHR format version (`AHR_VERSION`) is not a substitute: it changes only
  with the file format.
- **Authentication.**
  - On a single-user server, the API key the client is configured with for
    that server (or any credential the server accepts, as for every other
    request there; a server with no authentication configured accepts the
    request without one). The request carries the machine's `device_id`,
    from which the server derives the origin node; one without it is `400`.
    The session belongs to the key's user when the key maps to one, and
    otherwise to the deployment owner, as for every other request on a
    single-user server.
  - A multi-tenant server registers imported sessions only with the
    `session_import` token below: a user's credential is refused with `403`,
    because a hosted user's machine imports through its enrollment.
  - On any server, including multi-tenant (hosted) servers, the executor's
    enrollment, through a recording-upload token with the `session_import`
    scope. The executor holds no REST credential: its enrollment is an SVID
    that authenticates its fleet connection. The one scoped credential that
    exists is the recording-upload token, presented as
    `Authorization: AhRecordingToken <token>` (claims
    `RecordingUploadClaims`, scope `recording_upload`). The executor obtains
    it over that connection (`ControlMessage::IssueRecordingUploadToken`),
    and it is valid for one placed session's append and finalize routes.
  - `session_import` is a second scope of the same token, signed by the
    same key:
    - The executor asks for it with a new control message,
      `IssueSessionImportToken` (no fields), on its SVID-authenticated
      connection. The gateway answers with the existing
      `RecordingUploadTokenIssued` or `RecordingUploadTokenRefused`.
    - The gateway takes the executor id and organization from the SVID, as
      it does for `recording_upload`. It adds the SVID's `owner_user_id`
      (the `issued_svids` row) as a claim. The token names no session, and
      it has the same lifetime as a recording-upload token.
    - The tenant middleware accepts a `session_import` token on
      `POST /api/v1/sessions/import`, on the read-only
      `POST /api/v1/sessions/import/held`, which looks keys up only under
      the token's executor ("Which of a host's sessions the server holds"
      below; operator, 2026-12-02, relayed by agent-upgrades), and on the append and finalize routes
      of a session under recording generations whose `imported_sessions`
      row has the token's executor id as `origin_node` and the token's
      organization. Every other route refuses it.
    - It accepts it in both deployment modes. On a multi-tenant server the
      tenant context is the token's organization, so an import can reach
      only its own tenant's sessions; on a single-user server it is tenant
      zero, as for every request there. The `recording_upload` scope keeps
      today's rule: single-user servers only.
    - The recording handlers admit the token only on a session of the
      request's tenant that is under recording generations and whose
      `imported_sessions` row has the token's executor id as `origin_node`;
      a session the server ingests from the running session, another
      executor's import, or another tenant's session is `403`.
    - The imported session belongs to the token's `owner_user_id`, and is
      placed in that user's personal profile unless the import names a team
      the user is an active member of
      ([Resource Ownership](Organizations-and-Teams.md#resource-ownership));
      it is never visible to a team it was not placed in. When the
      SVID has no owner, the session belongs to the deployment owner on a
      single-user server, and the gateway refuses the token on a
      multi-tenant one. The gateway recognises a multi-tenant server as it
      recognises a hosted one when it resolves the SVID's tenant
      (`authoritative_executor_tenant`): its store is PostgreSQL. The tenant
      middleware also refuses an ownerless token on a multi-tenant server.
      An SVID serial the store does not know (development certificates,
      which only a single-user hub accepts) has no owner.
  - `ah session import --upload` runs as the user, not inside the
    enrollment daemon (`ah server enrollment-agent`) that holds the fleet
    connection. The recorder's uploader gets its token from the connection
    the daemon holds (`FleetRecordingCredentials`), so the import asks the
    daemon over its control socket, which is owner-only (mode 0600):
    - a new `ControlRequest` variant, `ImportToken`, on the wire
      `{"verb": "import-token", "name": <optional>}` (an explicit serde
      rename), where `name` is the enrollment, the default one when absent;
    - answered by a new `ControlResponse` variant, `ImportToken`, on the
      wire with `kind` `import-token` and the fields `enrollment`,
      `remote_server`, `token` and `expires_in_secs`, or by `Error` when
      there is no such enrollment, it is not connected, or the server
      refused. The daemon asks over the enrollment's live connection,
      trying a transport failure three times; a refusal is final. The token
      is never printed (its `Debug` is redacted);
    - the client asks again when the server refuses an expired token, as
      the uploader does through `CredentialRenewal`.
  - The client uses the server's configured credential when it has one, as
    every `--server` command resolves it (the session `ah login` stored for
    it, else its `[servers.<name>]` API key), with the device id; otherwise
    the daemon's token, of the enrollment whose `remote_server` is the
    server's URL. With no server named (`--server`, `[import] server`), the
    server is the default enrollment's, with its token. A multi-tenant
    server refuses a user's credential with `403`; when the configured
    credential is refused that way and an enrollment of the host connects
    to the same server, the run continues with that enrollment's token.
  - Milestones: FSA4 built the server side, which is the scope and its
    claims, `IssueSessionImportToken` in the gateway, and acceptance in
    both modes; its test mints tokens with `RecordingUploadTokens` directly.
    FSA6 built the control-socket request and its use by
    `ah session import --upload`, tested over a real hub and enrolled
    executor.

- **Exclusions.**
  - Agent Harbor's own test sessions written into real stores (Codex
    `originator` `mock-agent` or `mock-api-server`, cwd under a test dataset
    or a temporary root). Concretely, in this order of precedence
    (`ah_agents::session_pollution`, FSA1; the import uses the same filter):
    - a Codex rollout whose `session_meta` `originator` (also read under
      `payload.meta`) is `mock-agent` or `mock-api-server`;
    - a working directory inside a test dataset: a path with an
      `AH_test_zfs` or `AH_test_apfs` component, or under
      `.cache/agent-harbor/btrfs_mount` or `.cache/agent-harbor/fskit_mount`
      (the filesystems of Test-Filesystem.md), or a branch of the Windows
      AgentHarborFS test drive, `T:\branches\<branch-id>\…` (`T:` and the
      drive `AH_WIN_TEST_DRIVE` names on the importing host; `<branch-id>`
      is 16 lower-case hex digits, optionally `@<letter>`). Old transcripts
      are read offline, so whether the drive was an AgentHarborFS mount
      cannot be checked; only this AgentHarborFS-specific shape counts, so
      the operator's own directories on the drive are never excluded, and a
      test session started outside a branch is not recognized;
    - a working directory inside a temporary root: `/tmp`, `/var/tmp`,
      `/dev/shm`, `/var/folders`, their `/private/…` forms, the importing
      process's own temporary directory, `…\AppData\Local\Temp` or
      `C:\Windows\Temp`.

    The working directory is the first one the session records, the one
    the agent started in (a later `cd /tmp` does not count); for a session
    of a SQLite store it is the session row's. Such a session is excluded
    whether or not it converts: when its conversion fails, the facts are
    read from its native records instead (an early scenario-mock rollout
    converts to no conversation event and is still excluded, not reported
    `unconvertible`). Paths are compared lexically,
    with `\` read as `/` and a Windows verbatim or device prefix ignored
    (`\\?\C:\Windows\Temp` is `C:\Windows\Temp`, `\\?\UNC\server\share` is
    `\\server\share`).

  - Sessions that Agent Harbor itself recorded, which are already on the
    server. Two rules find them:
    - Discovery never enters Agent Harbor's own agent homes
      (`$AH_HOME/agents/<agent>/`), and skips a store root whose canonical
      path lies under one. The recorder discovers the native session file
      there unless the launch names another home, so this covers most AH
      recordings. A session file whose canonical path lies under one (a
      symbolic link into it) is left out too.
    - A launch that names a home inside a store that discovery scans (an
      explicit `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, child `HOME` and the
      like) leaves an AH-recorded session among the user's own. When the
      recorder pins the native session file it ingests
      (`session_watchers::recorder_ingest`), it appends one line to
      `$AH_HOME/recorded-native-sessions.jsonl`: `agent`,
      `native_session_id`, the canonical `native_path`, the AH
      `session_id` and `recorded_at`. Each line is written in one append,
      under an advisory lock. The import skips a session whose
      `(agent, native_session_id)` or canonical path is listed there.
      Only the listed session itself is left out: its sub-agents' and
      forks' transcripts (a Claude Code `<id>/subagents/agent-<id>.jsonl`,
      whose own native id is the file stem and is not listed) are files
      the recorder does not follow, and are imported linked to the AH `session_id` of the
      listed parent's line (the last line that lists it), as "Sub-agents
      and forks" above describes. The path rule applies to a session that is a file of its own; a shared
      SQLite store (Goose, OpenCode) is listed by its database's path,
      which holds the user's own sessions too, so its sessions are matched
      by id only. `agent` is the import's agent name (`claude-code`,
      `codex`, …; `ledger_agent_name`), and the file is owner-only on Unix.
      The recorder writes the line when it pins a file, for every launch:
      it cannot tell which stores an import will scan. A torn last line is
      ignored, and the next writer starts its line on a new one. Inside a
      `cargo nextest` run (`NEXTEST` set), the recorder writes the ledger
      only when `AH_HOME` or `_AH_TEST_HOME` names the state root, so a test
      that starts `ah agent record` without isolating it never appends to
      the real user's ledger.
      A transcript followed for an in-place resume of a native session
      (§5, "Native session in place") is not listed: only the turns
      appended during the resume were recorded, and its earlier history
      reaches the server only through the import. A transcript that the
      launcher installed from an archived recording (§5, "Archived
      session on any executor") is listed, since all of it is on the server
      already. The launcher says which of the two it names when it passes
      `--follow-native-session`: an in-place resume also passes
      `--follow-native-session-in-place`.
    - The recording itself cannot serve: `ah agent record` lowers the
      native session header, which holds the native session id, to no
      `SessionEvent` (`fusion_feed_from_session_file_event` in
      `crates/ah-tui/src/record.rs`), so the server does not know which
      native session a recording came from. A session that both rules miss is uploaded a
      second time as an imported session. That is a duplicate, never a loss.
      FSA6 built the ledger line in the recorder and both rules in the
      import.
  - Files written to within the last 60 seconds; the next run picks them
    up. For a SQLite store, a write to its write-ahead log counts.
  - Paths listed in `[import] exclude` (Configuration.md): a path and
    everything under it, or a glob pattern over the whole path. An excluded
    file is never read. A leading `~` is the native store home (Bulk import
    below), the directory the run discovers the stores under.
  - Sessions with nothing to import: every record is the agent's own
    non-conversational one, or the store holds no record of the session
    (an _empty session_, Native-Session-Migration.md R2). A Codex session
    that never got a prompt is one: its rollout holds the `session_meta`
    header and the injected `AGENTS.md` instructions and environment
    context, which are model input, not a prompt. So are a Claude Code
    transcript of state records, a Muse session opened and closed without a
    turn, and an AntiGravity trajectory with no step. Its records describe
    no conversation, and an imported session with no event would only add
    an untitled, unsearchable row, so it is not imported. It is excluded
    with the reason `empty`, which the audit and discovery use for the same
    sessions, and never reported `unconvertible`, which is kept for files
    the converter refuses. Its verdict is remembered only while its file is
    unchanged (Excluded sessions are remembered, below), so a session that
    later gets a prompt changes its file and is imported by the next run.
    (FSA8: the first fleet dry run reported 1,872 such sessions
    `unconvertible` on one host, 1,863 of them Codex.)

- **Bulk import** (`ah session import --upload`, FSA6).
  - **Steps.** One run:
    1. resolves the server and its credential (Authentication above);
    2. discovers the native stores as the audit does (§6; Federated-Session-Search.md §4),
       under the same native store home, and applies the exclusions above
       that need no conversion: the quiet period, Agent Harbor's agent
       homes, `[import] exclude`, and a file the ledger lists by path;
    3. skips without a request a session whose per-file state says the server
       holds it as it is now (Native-file check above), and, without
       converting it, a session an earlier run excluded as it is now
       (Excluded sessions are remembered, below);
    4. converts every other session, and leaves out empty sessions (as
       `empty`, from the conversion), Agent Harbor's own test sessions (judged
       from the covered records and the working directory the conversion or
       the store row found) and sessions the ledger lists by id;
    5. registers it and follows the action: `verify` registers again with
       `native_prefix`; `created` and `reimport` upload every frame; `append`
       and `unchanged` upload the frames past `acknowledged_seq` (for
       `unchanged`, the rest of an upload a killed run left). It then
       finalizes at the server's high-water mark, except a session that only
       grew (Finalize of a grown session, below). Appends carry at most 256
       frames and 1 MiB of frames each; a larger frame goes alone, which the
       append route's 64 MiB bound always admits (Upload format above). A `409` naming
       another recording generation stops the upload, and the session is
       registered again from the start, without a prefix, so that the server's
       stored values decide; a `409` of a lost compare-and-set is registered
       again too; an older converter's `409` is final. At most eight
       registrations per session. A `429` is waited out and the same
       registration sent again; those waits do not count as registrations
       ("Request limits of the import routes" below).
  - **Finalize of a grown session** (design choice: session-search-mgr,
    2026-12-05, at agent-upgrades' request; hub load). Each finalize
    schedules a rebuild of the session's whole index entry (§4 "When"), and
    a session still being written grew, and was finalized again, on every
    hourly run. So the finalize of a session that only grew waits until its
    native file is quiet:
    - The frames past `acknowledged_seq` are uploaded as above, but the
      recording is finalized only once the native file's modification time
      is at least six hours old (`GROWTH_FINALIZE_QUIET_PERIOD`). The
      first run after that finalizes it, whether it has new frames to upload
      (`append`) or none (`unchanged`). A run that defers the finalize
      reports the session with `finalize_deferred`.
    - A session only grew when the per-file state says an earlier upload of
      it was finalized, or its finalize deferred, and the registration
      answers `append` (or `unchanged`: the rest of such a growth, or
      nothing new). Only a prefix-stable session is appended to; a store
      session is re-imported. A first upload
      (`created`), a re-import (`reimport`, including that of a session
      whose earlier frames changed after a deferred finalize) and the rest
      of a first upload a killed run left are finalized at once, whatever
      the file's age, also when the file grew in between and the
      registration answers `append`. A session the per-file state does not
      know is finalized at once too: the state is a cache, and without it
      the client cannot tell a growth from an unfinished first upload.
    - The per-file state records why a recording is not finalized
      (`unfinalized`): absent for a first upload or re-import whose
      finalize is still due; `growing` while the frames of a growth are
      being uploaded; `deferred`, with the high-water mark the server
      acknowledged, once they all are and the finalize waits. The
      registration's values and the reason are written before the upload
      starts, so a run killed at any point leaves a reason that the next
      run follows. A session whose recording the state records as not
      finalized stays in every run's scope, whatever the cutoff, until it is
      finalized, so no run, killed or not, leaves a recording that no later
      run finalizes while the import still takes its session (next item).
      While a deferred session's fingerprint is unchanged and its file is
      not yet quiet, a run skips it without converting it or sending a
      request.
    - A session the import stops taking while its finalize waits is not
      finalized by the import: its native file was deleted (discovery no
      longer finds it), or a later run leaves it out before registering it
      (`[import] exclude`, the converter now refusing it, or an exclusion
      verdict of step 4). Its frames are all on the server, which searches
      them through its catch-up (§4).

    Observed by `a_grown_session_is_finalized_only_once_its_file_is_quiet`,
    `a_rewritten_session_is_finalized_whatever_its_files_age`,
    `an_interrupted_first_upload_is_finalized_even_after_its_file_grew` and
    `a_killed_run_resumes_without_duplicating_events`
    (`crates/ah-cli/tests/session_import_upload.rs`), and
    `a_grown_session_whose_finalize_waits_counts_as_growing`
    (`crates/ah-cli/tests/session_import_count.rs`).

  - **Excluded sessions are remembered.** A session step 4 leaves out
    (`empty`, test pollution, listed by the ledger by id) is recorded in the
    per-file state with its reason, the file's fingerprint and the converter
    version. A later run reports it `excluded` with the same reason, without
    converting it, while the fingerprint is the same, the fingerprint proves
    the session unchanged (a file of its own or a SQLite store, not an
    OpenCode `storage/` session) and the converter version is current.
    Otherwise it is converted and judged again. `--all` converts and judges
    every session again. The verdicts depend only on the session's records
    and working directory, except the ledger's, which only ever adds
    sessions. (2026-12-01: on m4, about 10,000 sessions a run were excluded,
    8,415 of them OpenCode sessions under a temporary directory. With no
    state kept for them, every hourly run converted them all again, and a
    run took 16 to 35 hours.)
  - **Native store home.** The `~` the stores are found under (unless an
    agent's own variable, such as `CLAUDE_CONFIG_DIR` or `CODEX_HOME`,
    relocates its store) and that `[import] exclude` expands. It is where a
    user's own agents write. On Windows it is `USERPROFILE`, else the
    profile's known folder (`FOLDERID_Profile`), whatever `HOME` says. Node
    agents (Claude Code, Gemini CLI, Qwen Code, Copilot) and `agy` take
    `USERPROFILE`, Codex the known folder, and none of them reads the `HOME`
    that MSYS2, Cygwin or Git Bash may set. On unix it is `$HOME`, else the
    passwd entry. `ah session-file audit` without `--root` uses the same home
    (`ah_core::user_home::resolve_native_agent_store_home`; the internal
    `_AH_TEST_HOME` test hook overrides it). It is not the home Agent Harbor
    writes its own state under, which prefers `HOME` on Windows.
  - **Scope.** By default, the sessions whose file changed since the last
    run that completed without an upload failure started, less two
    minutes (the quiet period and clock slack); every session when there
    was no such run. Sessions whose upload failed and sessions whose
    recording the per-file state records as not finalized are in scope
    whatever the cutoff. `--all` takes every session; `--since <date>` those
    changed at or after the date. A session file named on the command line
    is imported alone, whatever its time. `--agents` limits the formats.
  - **`--dry-run`** contacts no server and writes nothing: it reports each
    session in scope as `would-upload` (`new`, or `changed`), `growing` or
    `unchanged` by the per-file state, after the same exclusions. A session
    whose finalize the per-file state records as deferred (step 5,
    "Finalize of a grown session") is `growing`, with `finalize_deferred`,
    never `would-upload`: the server holds every frame the import uploaded
    and its recording is not finalized. Its detail says what a run would
    do: none when it would do nothing (held as it is, the file not yet
    quiet), `changed` when the session changed since (the run uploads its
    new frames), `finalize` when it is held as it is and its file is now
    quiet (the run finalizes it). It is the dry-run counterpart of
    `--count`'s `growing`, so a census that reads the dry run (FSA8) never
    takes a deferred session for one the server lacks (requested by fsa-mgr
    via session-search-mgr, 2026-12-05, for FSA8's census). A run that
    uploads reports these sessions `appended` or `unchanged`. Observed by
    `a_dry_run_reports_a_session_whose_finalize_waits_as_growing`
    (`crates/ah-cli/tests/session_import_upload.rs`). After a complete run
    it therefore reports nothing left to import. "Writes nothing" covers
    the native stores too, as §6 "Read-only on native stores" requires of
    every reader, the import's included. Its diagnostics go where every
    `ah` command's do: to stderr, or to a log file only when one is
    configured (`AH_LOG_FILE`, the logging configuration).
  - **Limits.** `[import]` (Configuration.md) sets the sessions converted
    and uploaded at once (`concurrency`, default 2), the upload rate shared
    by all of them (`max-upload-bytes-per-second`, default 4 MiB/s, as a
    token bucket holding one second's worth), and whether the process runs
    at a low IO and CPU priority (`low-priority`, default on: Linux's idle
    IO class and nice 10, macOS's throttled disk IO policy and nice 10,
    Windows' background processing mode). On Linux both are per thread, so
    every thread of the process is set (`/proc/self/task`), and threads
    started later inherit them. `[import] upload = false` turns uploading off
    on the host. One session's conversion is bounded too
    (`conversion-time-limit-secs`, default 600): a conversion still running
    then is abandoned and the session reported `unconvertible` (`the
conversion took longer than <n> s`). Its marker (A converter that dies,
    below) is kept, so the next run tries the session once more, and later
    runs skip it until its file changes or `--all`.
  - **Progress.** The run logs, at `info`, the sessions it plans per store
    (each SQLite store, and each agent's session files) once discovery
    ends, and while it converts and uploads, at least once a minute, how
    many sessions are done, by action, and the session it is on. A run
    that is slow on one store shows it in the log while it runs.
  - **Limits on the server (FSA13).** The client's limits protect the host,
    not the server, so the server does not depend on them: whatever the hosts'
    `[import]` settings and however many hosts import at once, it rebuilds one
    session's index entry at a time, in bounded transactions (§4 "How a
    rebuild writes"). A finalize answers once the finalization is recorded
    and leaves its session's rebuild to a background task, at most one
    pending per session, so the index work an importer can queue is one
    rebuild per finalized session, run one at a time; a retried finalize of
    a recording already finalized queues none. Appends
    are not limited: an imported session's append writes its frames and one
    small row, and its index work happens at the finalize. The registration
    and the held lookup are limited per host (HSS1; "Request limits of
    the import routes" below). Authentication and
    token introspection read through connections no writer holds
    (`Database::read_pool`; REST-Service/API.md § "Remote LLM Proxy"), so
    they answer while an import writes.
  - **A converter that dies.** Release builds abort on a panic. A marker
    names each session while it is converted (`converting/` in the state
    directory), with the file's fingerprint and how many conversions of the
    file as it is now have started, and is removed when the conversion
    returns. A run can also die of a kill or a reboot while it converts a
    session that converts fine, so a marker left once is retried; a session
    whose conversion two runs started and never finished is reported
    `unconvertible` and skipped until its file changes, or `--all` retries
    it, so one bad session cannot end every later run (it ends two).
  - **Report.** Per session: the action (`created`, `appended`,
    `reimported`, `resumed`, `unchanged`, `would-upload`, `growing`
    (`--dry-run` only: its finalize deferred, the dry-run counterpart of
    `--count`'s `growing`; requested by fsa-mgr via session-search-mgr,
    2026-12-05, for FSA8's census), `excluded` with its reason,
    `unconvertible`, `failed`), the server's session, the frames and bytes
    sent and the high-water mark before them, and `finalize_deferred` when
    its recording is left unfinalized while its file is not yet quiet (a
    dry run's `growing` sessions included); and counts per action,
    exclusion and left-out reason, and of the deferred finalizes
    (`finalize_deferred`; JSON schema `ah.session-import-upload.v1`, to
    which `growing` is an added value). The exit status is non-zero when an
    upload failed; a session the converter refuses does not fail the run,
    and is not retried before its file changes or `--all`.
  - **Fault injection.** `AH_SESSION_IMPORT_FAULT=abort-after-appends:<n>`
    aborts the process once `n` appends were acknowledged, as a `SIGKILL`
    would end it, so a test kills a run at a deterministic point.
    `AH_SESSION_IMPORT_FAULT=stall-conversion:<text>` makes the conversion
    of every session whose path contains `<text>` wait forever, so a test
    reaches the conversion time limit. Inert unless set.

- **The server's census of imports** (`ah server import-census`, FSA8).
  The server side of a backfill's reconciliation: how many sessions each
  origin imported, to compare with each host's own report (a host's
  `unchanged` count is its own per-file state, which a dry run reads
  without asking the server).
  - **Command.** `ah server import-census --db-path <daemon.sqlite>`, with
    `--json` optional, reads the `imported_sessions` table of the named
    database and prints one row per tenant, origin node, origin host and
    agent: `org_id`, `origin_node`, `origin_host` (empty when the import
    named none), `agent`, `sessions` (the row count) and `native_bytes`
    (the sum of `native_len`, the native size the server last stored for
    each session). The rows are ordered by those four keys, and a total
    line (`sessions`, `native_bytes`) follows. With `--json` it prints the
    same as one object of schema `ah.server-import-census.v1`, with the
    members `schema`, `rows` (each row's six fields above) and `total`
    (`sessions`, `native_bytes`).
  - **Read-only, keyed as the file is.** It opens the database as
    `ah server backup-database` does: the path is declared a daemon
    database, an encrypted file's daemon key is loaded read-only from the
    host's key storage (Encrypted-Chat-History-Database.md, "Who loads the
    daemon key"), and the connection is read-only, so it runs beside the
    live server (WAL readers do not block its writers) and changes
    nothing. There is no REST route for it (operator decision,
    2026-12-01): it runs on the server's host, by whoever may read that
    host's key storage. A database without the table (no import yet)
    prints no rows and a zero total.
- **The backfill's reconciliation** (FSA8). The census above and each
  host's `ah session import --count` report are joined offline into one
  table that says, per host and agent, whether the server holds what the
  host would import.
  - **Command.** `scripts/session_import_reconcile.py --census <file>
--count <file>... [--org <org_id>] [--json] [--require-reconciled]`.
    It reads files only: the census (`ah.server-import-census.v1`, taken
    on the server's host) and one `--count` report per host
    (`ah.session-import-count.v1`). It calls no server and writes nothing.
  - **Strict input.** A file whose schema, member types or counts are not
    as specified is refused: every count is a non-negative integer, and a
    report's `local` equals the sum of its five categories, per agent and
    in its totals. Two reports for one host or one `origin_node`, reports
    against different servers, and a census naming more than one
    `org_id` without `--org` are refused too. Refused input exits `2`,
    with the reason on stderr and nothing on stdout.
  - **The join.** Census rows are summed per `(origin_node, agent)` over
    `origin_host`. For each host and each agent in its report or in the
    census rows of its `origin_node`, the row gives the server's
    `sessions` and `native_bytes`, the host's five categories, `registered`
    (`held_current + held_older + growing + upload_unfinished`, the host's
    sessions the server has a row for) and `server_only` (`sessions -
registered`, rows whose native session the host no longer reports).
  - **Verdict.** A row is `reconciled` when `missing`, `held_older` and
    `upload_unfinished` are zero and `server_only` is not negative;
    `growing` counts as held. A negative `server_only` is `inconsistent`,
    since the host counts more registered sessions than the server has rows.
    Anything else is `pending`. A host is reconciled when all its rows
    are. Each host also shows its report's markers (`retry`,
    `unconvertible`, `excluded`), because excluded sessions are accounted
    for there rather than in the counts.
  - **Census origins with no report.** Census rows whose `origin_node` no
    report names are listed apart, as `unreported` (a host not counted,
    or offline). They do not make the table pending.
  - **Output.** A table by default. With `--json`, one object of schema
    `ah.session-import-reconcile.v1`, with the members:
    - `schema`, `org_id`, `server`;
    - `hosts`, each with `host`, `origin_node`, `rows`, `totals`, `markers`
      and `reconciled`;
    - `unreported`;
    - `totals`;
    - `reconciled`.
  - **Exit status.** `0` whatever the counts. With `--require-reconciled`,
    it is `1` when any host is not reconciled, so a check can gate on it.
- **Which of a host's sessions the server holds** (HSS1). The census above
  is aggregate and runs on the server's host only. A host also needs to know,
  for each of its own sessions, whether the server holds it as it is now. That
  is a per-key question, and the route below answers it.
  - **Requirement (operator, 2026-12-02, relayed by agent-upgrades).** The server answers, read-only and
    in bounded batches, which import keys it holds, and with which
    native-file values and upload state. A key is
    `(origin_node, agent, native_session_id)`. It reads only
    `imported_sessions` and the recording index, never a recording. _Why:_ every other read of a session loads its recording,
    which on the memory-bound fleet hub costs a full decode per session.
    _Observed by:_ `ah session import --count` on a host, and the tests
    `session_import_held_api` (ah-rest-server) and `session_import_count`
    (ah-cli).
  - **It does not replace the census.** The census stays local to the
    server's host and aggregate, with no REST route (the 2026-12-01 decision
    stands). This route answers per key, only for keys the caller names, at
    most 500 per request, and only under the caller's own origin node.
  - **Route.** `POST /api/v1/sessions/import/held`. It is a `POST` because a
    batch of keys does not fit a URL. It writes nothing and repeating it
    changes nothing. The body has `device_id`, read exactly as the
    registration reads it, and `sessions`, a list of
    `{"agent": "<agent>", "native_session_id": "<id>"}`.
  - **Identity, authentication and tenant.** As the registration's
    ("Registration" above): the same credentials are accepted, a
    `session_import` token included, with the same tenant, and the origin
    node is derived the same way. With a token it is the token's executor.
    With another credential on a single-user server it is the request's
    `device_id`, scoped as self-enrollment scopes it. A multi-tenant server
    accepts only the token. The caller names no origin node. A token asks
    only about its own executor's keys, in its own tenant, and learns only
    the values its registrations are answered with. A single-user server's
    owner names a device, as the registration lets it, and holds every
    session on that server anyway. Native ids and paths are the host's own
    business, and the question is per host.
    No owner filter is applied: on a multi-tenant server any token for
    executor X in organization O sees X's keys whoever owns them, exactly
    as the registration answers them. Decided for the single-owner fleet
    (agent-upgrades, 2026-12-03; the operator may overrule): a host's
    import keys describe the host, not a user, and the fleet has one owner.
    A multi-tenant hosted deployment revisits it
    ([issue](../issues/2026-12-03-the-held-sessions-lookup-applies-no-owner-filter-on-a-multi-tenant-server.org)).
  - **Bound.** At most 500 keys per request
    (`SESSION_IMPORT_HELD_MAX_KEYS`); a larger batch is refused with `400`,
    which names the bound. Each key is one lookup by the table's unique key
    `(org_id, origin_node, agent, native_session_id)` and one by the
    recording index's primary key, so a request costs at most 1,000 point
    lookups whatever the size of the archive. The answer carries no session
    content: it is the values the registration already answers. So it is not
    charged to a read budget, as the registration is not. What bounds its
    cost per minute is the request limit below: 12 lookups a minute per
    host (device or token), so at most 6,000 keys and 12,000 point lookups
    a minute per host, and 60 lookups a minute for all the owner's devices
    together ("Request limits of the import routes").
  - **Response.**
    `{"origin_node": "<node>", "sessions": [ … ]}`, one entry per key, in
    request order. Each entry has `agent`, `native_session_id` and `held`.
    A held entry adds the following:
    - `session_id`, `converter_version`, `native_len`, `native_sha256` and
      `recording_generation`, as stored;
    - `acknowledged_seq` and `finalized`, from the recording index. A key
      with no index row reports `0` and `false`.

    A held session whose recording is not finalized is registered with its
    upload unfinished (a killed run), or is a grown session whose finalize
    waits for its file to be quiet (Finalize of a grown session, above);
    only the host's per-file state tells them apart, as
    `ah session import --count` does.

  - **Not a recording read.** A session whose `events.ahr` is missing or
    unreadable is answered from its rows alone.

- **Request limits of the import routes** (HSS1). The two routes a host
  calls once per session or per batch of keys are limited per host.
  - **Decision (agent-upgrades, 2026-12-03, relaying the operator; the
    operator may overrule).** `POST /api/v1/sessions/import/held` admits 12
    requests a minute per host (500 keys a call), and
    `POST /api/v1/sessions/import` 120 a minute per host (one session a
    call, about the same lookup cost per minute). The upload client and
    `--count` honour the `429`'s `Retry-After` by waiting and retrying,
    bounded and logged, so a backfill is paced, not failed. _Why:_ the hub
    is CPU-bound, so a host that loops must not be able to cost it more. The
    server-wide limiter counts only requests carrying `X-Forwarded-For`
    (`rate_limit_middleware`), so it never saw a fleet host that calls the
    hub directly. _Observed by:_ the `429` answers and the server's
    `session_import_rate_limited` log line (route, buckets, limits,
    `Retry-After`); on the host, the import's `info` lines naming each wait;
    the tests `session_import_rate_limit` (ah-rest-server) and the pacing
    tests of `session_import_upload` and `session_import_count` (ah-cli).
  - **Decision (agent-upgrades, 2026-12-04, relaying the operator; the
    operator may overrule): what "per host" is for the owner's
    credential.** On a single-user server, a request with the owner's
    credential is counted in the bucket of the device its `X-AH-Device-Id`
    header names (120 registrations and 12 lookups a minute per device),
    and also in a tenant-wide backstop (600 registrations and 60 lookups a
    minute for all devices together). A request without the header shares
    one "unknown device" bucket (its size is the next decision). _Why:_ the
    fleet hosts import hourly with the owner's API key, which is the same
    key on every host (dotfiles `lib/session-import.nix`), so the first
    rule (one bucket per tenant for every credential but a token) made one
    120-a-minute limit for the whole fleet. _Observed by:_ the tests of
    `session_import_rate_limit` for per-device isolation, the backstop, the
    unknown device and the header's validation, and the two-device upload
    of `session_import_upload`. Per-host enrollment tokens (agent-upgrades'
    enrollment work) are to replace this: each host would then import with
    its own token, counted as a token is below.
  - **Decision (agent-upgrades, 2026-12-04, relaying the operator; the
    operator may overrule): a token's bucket.** A `session_import` token
    keeps its own `(org_id, executor_id)` bucket at the per-device limits
    (120 registrations and 12 lookups a minute), outside the tenant's
    backstop, and its `X-AH-Device-Id` header is ignored. _Why:_ the
    token's executor is verified by the server, so the caller cannot choose
    its bucket ("The buckets" below). _Observed by:_ the
    `session_import_rate_limit` tests
    `over_limit_requests_do_no_database_work_and_the_window_recovers`
    (tokens are not counted in the backstop) and
    `a_malformed_device_header_is_refused_and_counted_nowhere` (a token's
    request does not read the header).
  - **Decision (agent-upgrades, 2026-12-04, relaying the operator; the
    operator may overrule): the unknown device is as large as the
    backstop.** The "unknown device" bucket admits the backstop's 600
    registrations and 60 lookups a minute, not one device's 120 and 12;
    its requests still count in the backstop too, so all the owner's
    devices together, named or not, stay within 600 and 60. The per-device
    limits apply to a host once it runs an `ah` that names its device.
    _Why:_ an older `ah` sends no header and does not wait out a `429`, so
    at the per-device limits its hosts together would fail sessions while
    the fleet upgrades; this way the limits do not depend on the order in
    which the hub and the hosts are upgraded. _Observed by:_ the
    `session_import_rate_limit` test
    `the_unknown_device_has_the_backstops_size_under_the_same_backstop`
    (the unknown device admits past the per-device limit and is refused at
    the backstop's size, a named device keeps the per-device limit, and
    both together are capped by the backstop, on both routes).
  - **Decision (agent-upgrades, 2026-12-04, relaying the operator; the
    operator may overrule): `403` before the header.** On a multi-tenant
    server an owner credential is refused with `403` before the
    `X-AH-Device-Id` header is validated and before any bucket counts the
    request. _Why:_ a caller without the right to use the route learns
    nothing about how the header is validated, and a refused request costs
    nothing in any bucket. _Observed by:_ the `session_import_rate_limit`
    test `a_multi_tenant_server_refuses_owner_credentials_before_the_header`
    (a user's JWT with a malformed header is `403`, not `400`, and past
    every limit it is still `403`, never `429`).
  - **Over the limit.** A request past a bucket's limit in the last minute
    (a sliding window) is answered `429 Too Many Requests` with
    `Retry-After`: whole seconds, rounded up and at least 1, until the
    oldest request the refusing bucket counts leaves it (the later of the
    two when both refuse), so the next request after that wait is admitted.
    A request is admitted only when every bucket it counts in admits it,
    and is then counted in all of them; a refused request is counted in
    none. The check runs after authentication and before the body is read
    or the database is touched, so a refused request costs no database
    work.
  - **The buckets.** Each route counts in buckets of its own, so a host's
    lookups never use up its registrations.
    - A recording-upload token (`session_import`; a `recording_upload`
      token is refused on these routes): the token's executor in its
      organization, `(org_id, executor_id)` from the claims, at the
      per-device limits. A host that asks its enrollment daemon for a new
      token stays in the same bucket. A token is not counted in the
      tenant's backstop: its executor is a host the server enrolled, which
      the token proves and the caller cannot choose, so the token buckets
      are bounded by the enrolled executors, not by what a caller sends.
      Counting tokens in the backstop would bring the fleet-wide limit this
      decision removes back once the hosts import with their enrollments'
      tokens.
    - Any other credential (an API key, a user's JWT, a WebUI session, an
      SDK token, or none on a server with no authentication configured):
      the device that the request's `X-AH-Device-Id` header names, in the
      tenant, at the per-device limits; and the tenant's backstop. The
      header is the one the direct-session and account-limits routes read;
      for these routes its name is `SESSION_IMPORT_DEVICE_ID_HEADER`. Its
      value must be a device id as the body's `device_id` must be (64
      lowercase hexadecimal digits, `ah_device_id::DeviceId::parse`,
      surrounding white space ignored). A request without the header counts
      in the tenant's "unknown device" bucket, whose limits are the
      backstop's (600 registrations and 60 lookups a minute), and in the
      backstop. A header that is present and not a device id (empty,
      another length, another character, or not text) is refused with `400`
      naming the header, before any bucket counts it: a client that sends
      the header means a device, so a malformed one is a defect to report,
      not a request to pool with the unknown device. The `400` costs no
      database work either.
    - **The header is trusted.** The server does not check that the header
      names the caller's machine, nor that it matches the body's
      `device_id` (the check never reads the body). A caller with the
      owner's credential can name a new device on every request, and is
      then held only by the backstop. The per-device buckets protect the
      hub from a buggy loop on one host, not from a hostile host. That is
      acceptable because a single-user server's hosts are the operator's
      own, and the backstop still bounds what they cost together.
    - A multi-tenant server refuses these credentials on both routes with
      `403` first: before the header is read and before any bucket counts
      the request, so a malformed header there is `403`, not `400`. The
      answer is the one the handlers give
      (`multi_tenant_owner_credential_refusal`), and the handlers keep their
      own check.
  - **Not limited:** the recording `append` and `finalize` routes, and every
    other route. The decision covers these two routes only; an append's cost
    is its frames and one small row ("Limits on the server" above).
  - **In process, bounded.** The counting is in the server's memory, not in
    the database, so it is the same on SQLite and PostgreSQL deployments,
    and each server process counts on its own. It keeps at most 4,096
    buckets over both routes and every tenant, backstops included
    (`SESSION_IMPORT_RATE_LIMIT_MAX_KEYS`; a single-user server has one
    backstop per route); a new bucket past that first drops every bucket
    with no request in the window, then the one whose latest request is the
    oldest, never a bucket the request itself counts in. A backstop is
    counted by every owner request of its tenant, so while the tenant
    imports it is never the oldest. A bucket holds at most its limit of
    request times, so the limiter stays within about 8 MiB however many
    devices or credentials call. The limits (120 and 12 per device or
    token, 600 and 60 per backstop and for the unknown device, which takes
    the backstop's values), the window and the limiter's clock are
    `ServerConfig::session_import_rate_limit`, which only tests change (a
    test moves the clock instead of waiting out the window); the
    configuration file does not set them.
  - **The client's pacing** (`ah session import --upload`, `--count`). On a
    `429` from either route, the client reads `Retry-After` (seconds or an
    HTTP-date), waits that long, at least 1 s and at most 60 s a wait (5 s
    when the answer carries none it can read; a `0` or a date already past
    waits the 1 s, so the retries are never spent at once), and sends the
    same request again. It does so
    at most 20 times per request; each wait is logged at `info` with its
    length, the route and the attempt, and giving up is logged at `warn`.
    A registration's waits are not registrations: they do not count toward
    the eight registrations a session may take. When the 20 retries are
    spent, the registration fails as any refusal does: the session is
    reported `failed` with the `429`, its retry marker is kept, and the next
    run retries it. `--count` then fails with the `429`, reporting nothing,
    as for any refused lookup. The internal test hook
    `_AH_TEST_IMPORT_RATE_LIMIT_RETRIES` lowers the 20 (never raises it), so
    a test reaches the bound without waiting 20 windows.
  - **Hosts on an older `ah`.** An `ah` older than these limits sends no
    `X-AH-Device-Id` header and does not wait out a `429`. Against a hub
    that carries the limits, all such hosts share the tenant's "unknown
    device" bucket, 600 registrations and 60 lookups a minute together,
    which still count in the backstop with the named devices' requests.
    Only past that does a registration end its session `failed` with the
    `429`, and the next hourly run retries it; nothing is lost. It is
    recommended, not required, that the hosts get the `ah` that sends the
    header before, or together with, the hub build that carries the limits,
    so that each host is held to its own per-device limits and one looping
    host cannot use up the others' share of the backstop.

## 4. Index

The server's session index is the chat-history store
(Encrypted-Chat-History-Database.md, `EncryptedChatHistoryStore`). Before
FSA5, recorded sessions reached it only lazily: each chat-history request
looked at the first 100 sessions the session store listed and indexed those
not indexed yet, from the task prompt and at most the first 64 events (user
input and thoughts only), never updated an entry, left the cwd and
`ahr_path` unset, and finalize did not index at all. FSA5 replaced that with
a full-content index of every recorded session, imported or live
(`crates/ah-rest-server/src/session_index.rs` decides what an entry holds and
when it is written; `crates/ah-local-db/src/chat_history/session_index.rs`
stores, searches and excerpts entries).

- **One entry per session.** A `chat_sessions` row of kind `coding`, keyed by
  the session id, under the session's tenant, whose sealed payload holds the
  session as turns:
  - turn 0, the session's metadata: title, agent and agent version, model,
    working directory, repository, branch, origin (node and host), and the
    native session id and path where its provenance states them (an
    imported session's). Before FSA10 an imported session's turn also read
    `Imported: yes` and its entry carried an `imported` key; an entry
    written again drops the key, and nothing reads it;
  - turn 1, the pull requests the session is linked to (a `SessionInfo`
    `pr_url`, which a Claude Code `pr-link` record converts to,
    Native-Session-Migration.md R2). On the hosts audited, a Claude Code
    transcript's `pr-link` is usually the only record that names its PR;
  - turn 2, every URL found in any string of any event of the session,
    including text truncated away below, in order of first sight (at most
    4,096);
  - then one turn per event, in recording order (the `AgentEvent` records of
    `{recordings_dir}/{id}/events.ahr`, read through the server's event
    readers, so imported and live recordings are read alike; on a server
    without a recordings directory, the session store's events): user
    messages, assistant messages, thinking, tool calls (tool name and input; an object's fields one
    per line, strings verbatim, so a command or a pull request body reads as
    written), tool output, logs and errors, file edits, and the native records
    an import carried raw.

  The kind of every turn is kept in the payload (`index_turn_kinds`), because
  ranking depends on it, and so is the newest recording event the entry holds
  (`index_last_event_idx`).

- **Metadata sources.** The session row (the task prompt's first line as the
  title, the agent, `VcsInfo`), the `imported_sessions` row (origin node and
  host, native id and path, agent version, model) and an import's
  session-information frames (`ah_import` `session_info`: cwd, branch, agent
  version, model, `pr_url`). A session without a prompt takes its first user
  message's first line as its title. The row's start and update times are
  the entry's times unless the session's recording is uploaded by its
  origin under recording generations (Session properties, §3): such a
  recording is written after the session ran, so the row is as old as its
  registration, and the recording's own event times say when it ran.
- **Bounds.** A sealed payload holds at most 64 MiB uncompressed
  (`MAX_UNCOMPRESSED_PAYLOAD_BYTES`). Per turn: messages, thinking and tool
  inputs keep 32 KiB of text; tool output keeps 3 KiB, its first 2 KiB and
  its last 1 KiB (a `gh pr create` prints the PR URL last); logs and raw
  records keep 2 KiB; the text left out is counted in the turn. An entry
  holds at most 16 MiB of turn text (`SESSION_INDEX_MAX_TEXT_BYTES`); events
  past it count as indexed, keep their URLs and metadata, and mark the entry
  truncated. An entry lists at most 4,096 URLs (`SESSION_INDEX_MAX_URLS`). A
  rebuild holds no more of a recording than the entry keeps, however long the
  recording is: the turns within the text bound, at most that many URLs, and
  of the events past the bound only the newest one's position
  (`IndexAccumulator` in `crates/ah-rest-server/src/session_index.rs`). It
  used to hold an empty turn per event past the bound and every distinct URL,
  which grew a daemon past 5 GB on an 11.6 GB recording; killed before it
  wrote the entry, every later daemon started the same rebuild
  (`issues/2026-12-03-a-session-index-rebuild-of-a-very-long-recording-grows-without-bound.org`). The blind index holds every distinct character 3-gram of the
  entry's words (at most 262,144) and every distinct word (at most 65,536), so
  any word of any turn is a candidate; the chat history's own builder stops
  after the first 4,096 words.
- **When.** With `ServerConfig::index_recordings_on_upload`:
  - a live session's `recording/append` adds the frames it wrote to the
    entry; when there is none it schedules a rebuild of the whole entry
    in the background, as a finalize does (next item), and answers without
    waiting for it;
  - every `recording/finalize`, imported or live, that finalizes the
    recording schedules a rebuild of the entry from the whole `events.ahr`
    and answers without waiting for it. The rebuild runs in the background
    when the server's rebuild turn comes (How a rebuild writes); a session
    has at most one such rebuild pending, and a finalize that finds its
    session's rebuild pending, or a recording already finalized (a client
    retrying a finalize whose answer it never received), schedules none. A
    finalize folded into a rebuild already running, or a rebuild the server
    stopped before it ran, leaves the entry as it was: if the recording grew
    meanwhile the entry is older than it, and the next search's catch-up
    rebuilds it; if not, the entry keeps its earlier session metadata (its
    status and times, say) until the session's next rebuild;
  - an imported session's `recording/append` indexes nothing. The new
    frames of a grown imported session therefore reach its entry at the
    finalize the import sends once the native file has been quiet for six
    hours (§3 "Finalize of a grown session"), or earlier through a search's
    or an excerpt's catch-up, which rebuilds an entry older than its
    recording whether or not the recording is finalized. Indexing an
    imported append's frames incrementally, as a live append's are, is the
    hub side's complement to the deferred finalize, planned on the hub
    side.

  Why the finalize does not wait: on the fleet hub the background catch-up
  after the SDS3 cutover held the one rebuild turn for minutes at a time.
  Each finalize waited for the turn, its uploader gave up after 30 s and
  finalized again, and every retry, answered "already finalized", queued one
  more whole rebuild of the same recording; a finalize that waited held its
  session's events lock as well, so its session's appends waited too
  (2026-11-20).

- **How a rebuild writes (FSA13).** A rebuild never holds the database's
  writer for a whole entry, never runs on the server's async workers, and
  rebuilds take turns:
  - rendering, sealing and tokenizing the entry run on the blocking pool
    (`EncryptedChatHistoryStore::prepare_session_index`);
  - it writes the entry row first, marked as covering no recording
    sequence (`PENDING_SOURCE_SEQ`, -1; the blind-index rows reference the
    entry, a foreign key on PostgreSQL); then its blind-index rows in
    transactions of at most 1,000 rows (`SESSION_INDEX_WRITE_BATCH_ROWS`),
    each committed on its own: first the tokens the session's index does not
    hold yet, then the removal of those the new entry lacks; and last the
    recording sequence the entry covers, unless a live append changed the
    entry meanwhile (`replace_session_index_in_batches`). The rows the
    session holds are read by session id alone (`idx_chat_blind_index_session`)
    and a stale row is deleted by its full key, so no statement plans on the
    tenant's whole range of `idx_chat_blind_index_org_token`, which SQLite
    would choose without `sqlite_stat1` (#676); a rebuild that changes
    nothing writes only its entry row. A live append to a
    marked entry keeps it marked: its rows are incomplete until a rebuild
    ends, so the next search's catch-up rebuilds it. On SQLite a rebuild
    leaves the writer free for 100 ms before each batch: SQLite's busy
    handler makes a waiting writer sleep and retry (every 100 ms once it has
    waited a quarter of a second) instead of queueing it, so a rebuild that
    began its next batch at once would win the writer every time. A rebuild
    that stops part-way leaves its entry marked, so the next search's
    catch-up rebuilds it; until the rebuild ends a search can miss the
    session for a word whose rows are not written yet, and rejects one whose
    rows are not deleted yet against the decrypted entry. A re-import still
    deletes the entry and its tokens in its own transaction (Re-import
    below);
  - one rebuild runs at a time per server. A rebuild waits for its turn
    holding nothing, then takes its session's events lock, which it holds
    until its entry is written, so a re-import cannot truncate the
    recording under it. A rebuild queued behind a long one therefore holds
    up no upload of its session. No request waits for the turn but a
    search's or an excerpt's own catch-up (below): finalizes schedule their
    rebuilds (When, above), so hosts uploading at once take turns on the
    index, and at most one rendered entry is in memory.

  Why: on SQLite a rebuild was one transaction that wrote the whole entry,
  up to 327,680 blind-index rows (in practice 25,000 to 70,000 per session),
  and held SQLite's only writer for seconds even on a fast disk. Every other
  writer waited behind it holding a pooled connection, until the pool had
  none left and reads waited as well, device-token introspection among them
  (FSA13: introspection p99 4.0 s, worst 8.8 s locally; up to 6.9 s on the
  fleet hub under one throttled import).

  <!-- cspell:ignore heaptrack mallopt -->

  **Memory while indexing (FSA13, reopened 2026-11-26).** The throwaway
  server of FSA13's re-run (the installed release build) reached 1,352 MB
  resident while it indexed its backlog after an import, against 670 MB on
  the older build. The growth is the C library's allocator, not live data:
  glibc's `malloc` gives each thread that contends for the heap an arena of
  its own (up to eight per core) and keeps what is freed in it, and a
  rebuild runs on the blocking pool, a different thread each time, with
  transient buffers of tens of MB (an entry rendered, sealed and parsed,
  its segments rendered). Measured on the same store during backlog
  indexing (`/proc/<pid>/smaps`; a heap profiler was not usable on the
  measuring host, `heaptrack` 1.5 aborts there): of 860 MiB resident,
  about 650 MiB were some 20 glibc arenas (7 of them full 64 MiB heaps), 45
  MiB the main heap, 70 threads; with `MALLOC_ARENA_MAX=2` the same build
  peaked at 465 MiB over the same kind of work. **The bound:** a server
  process limits glibc to two arenas before it builds its async runtime
  (`ah_rest_server::allocator`, `mallopt(M_ARENA_MAX, 2)`): the standalone
  `ah-rest-server` first in its `main`, and `ah` in its `main` for every
  command that runs the daemon (`ah server start` among them), once the
  command line is parsed and before the runtime. The limit applies only to
  arenas created after it, since a thread keeps the arena it took at its
  first allocation: set once the runtime's workers have allocated, it
  bounds nothing, and so it was in `ah server start` until 2026-11-28 (set
  in `run_server_start`). Measured 2026-11-27 on high-mem-server (32 cores) with a release
  `ah server start` built from agents at `800af2ad17`, while it took the
  importer's upload of a synthetic store (24 sessions, 113 MB) and indexed
  it: 393 MiB resident at the peak with no limit, 410 MiB with the limit
  set late, 241 MiB with it from process start (`MALLOC_ARENA_MAX=2`); a
  release build with the limit in `main` (2026-11-29, the same workload)
  peaked at 233 MiB, and at 403 MiB with the limit made a no-op. With
  at most one rendered entry in memory at a time (above), the hub's
  resident memory while indexing stays under about 500 MiB on
  gpu-server-002's store (465 MiB measured with the limit from process
  start; the importing server's resident peak stays below 670 MiB, FSA13's
  earlier bound). The test `session_index_memory` (ah-cli) holds the
  server's anonymous resident memory over its synthetic import under 300
  MiB in a debug build; it reached 363 MiB with the limit set late and 235
  MiB with it in `main`. A libc other than glibc is unaffected.

  An indexing failure never fails the upload. The flag is on in the daemon
  (`ah server start`) and the standalone `ah-rest-server`, whose history key
  storage is configured; a server built from `ServerConfig::default()` (tests,
  embeds) does not index on upload, so an upload never provisions a key in an
  OS credential store as a side effect. Whatever the flag, a search and an
  excerpt first index the tenant's sessions whose entry is missing or older
  than their recording (an entry stores the recording's `acknowledged_seq` it
  was built from, `index_source_seq`): up to 32 of them, most recently
  started first, before answering, and the rest in one background task per
  tenant. The server starts that task for every tenant when it starts, so an
  entry that a stopped or folded rebuild left missing or older than its
  recording is rebuilt without waiting for a search. A search's answer counts
  the tenant's sessions still waiting at that moment (`index_pending`), so an
  answer given before the catch-up ends says that its coverage is incomplete.
  The background task logs at `info` when it starts (`backlog`, the
  sessions it found), after every 25 sessions and when it ends (`indexed`,
  `failed`, `left`), so how far a catch-up has come, and roughly when it
  will end, is in the server's log; after a store cutover the backlog is
  every session the server holds. The chat-history routes (`/api/v1/chat-history/*`,
  `/api/v1/history/*`) index before answering only the sessions with **no**
  entry, up to 32, which a listing could not show otherwise; an entry that is
  only older than its recording is listed as it is, and the background task
  they start refreshes it (`session_index::catch_up_unlisted`). That holds
  for every route behind `index_recorded_sessions`: the list and its `?q=`
  filter, the facets, a session's detail and transcript, and the
  `/api/v1/history/*` reads and export serve a live session as of its last
  successful index. Only the session search routes (`handlers/session_search.rs`:
  `catch_up` before a search, `refresh_session` before an excerpt) refresh a
  stale entry first. That covers
  the recordings the server writes itself (`push_event`, the delivery
  worker), which no upload route sees, and any upload whose indexing failed.
  On a single-user server it also covers the recordings it holds without a
  session row (its own recorder's).

  Why the chat-history routes do not refresh stale entries first: every live
  session's entry is stale between its appends, and stays stale while its
  appends fail to index. Each rebuild waits for the session's events lock
  and the server's one rebuild turn, and writes through SQLite's one writer,
  so a list that rebuilt them cost the backlog, not its page. The fleet hub's
  `GET /api/v1/chat-history/sessions` took 79 s with `limit=1` for nine live
  sessions whose 19 MB of recordings it rebuilt on every request, while the
  query that answers it took 21 ms (issue
  `2026-11-14-the-chat-history-list-rebuilds-stale-index-entries-before-it-answers`).

- **Never twice.** An append adds only events whose `event_idx` is newer than
  the newest the entry holds, and writes the entry back with a
  compare-and-set on its content hash and the `index_source_seq` it read (a
  lost race reads again; the sequence is in the guard because a rebuild can
  write identical content while marking the entry pending); a rebuild
  replaces the entry. The read and the write are two transactions: the read
  only fetches the sealed row and ends, and the entry is decrypted, merged,
  resealed and tokenized with no transaction open (no read snapshot holds
  back a WAL checkpoint meanwhile); the
  write's first statement is the compare-and-set, so on SQLite it waits for
  the writer instead of failing a read-to-write upgrade with
  `database is locked` (State-Persistence.md "Concurrency and Locking";
  `append_session_index_retrying`). A rebuild holds the session's events lock (the lock a
  re-import's truncation holds, §3) from reading `events.ahr` to committing
  the entry.
- **Re-import.** The re-import's transaction that truncates the recording
  (§3 "Native-file check") also deletes the session's entry and tokens, so the
  old recording's text is gone with it; the new upload's finalize, or the next
  search, indexes the new recording.
- **Tenancy and dialect.** The hosted deployment has no index of its own:
  it runs the same `ah-rest-server` in `DeploymentMode::MultiTenant` over
  its PostgreSQL pool (`state.db.pool()`), and `platform/` holds no session
  index. Before FSA5 the chat-history tables had no tenant column and were
  created only by `EncryptedChatHistoryStore::ensure_schema`, with SQLite
  types. FSA4's rule that tenant isolation is unchanged binds the index:
  - migration `20261028000100_chat_history_session_index`, in both dialects,
    creates `chat_history_meta`, `chat_sessions` and `chat_blind_index` when
    they do not exist (on SQLite in the shape `ensure_schema` creates, so an
    existing daemon database keeps its rows) and gives `chat_sessions` and
    `chat_blind_index` the tenant, `org_id`. Existing rows, and every row a
    single-user server writes, take tenant zero. On PostgreSQL every
    `chat_sessions` row is a session's entry and is deleted with its session.
    `chat_history_meta` holds the store's random salt and no tenant data;
  - on SQLite `ensure_schema` still runs when the store opens: on a migrated
    database it changes nothing, and it serves a store opened over an
    unmigrated pool. On PostgreSQL the store is opened without it
    (`EncryptedChatHistoryStore::open_for_session_index`), and the daemon-only
    tables (backfill cursors, sync state, FTS snapshots, the history model's
    tables) do not exist;
  - each session is indexed under its `sessions.org_id`, and every
    session-index query names the request's tenant and runs in its signed
    tenant transaction. On the hosted platform both tables are request-signed
    (Hosted-Tenant-Isolation.md, class R: `SELECT, INSERT, UPDATE, DELETE` on
    `chat_sessions`, `SELECT, INSERT, DELETE` on `chat_blind_index`);
  - the personal chat history (`/api/v1/chat-history/*`, `/api/v1/history/*`:
    backfilled chats, `ah ask`, the daemon's own coding sessions) belongs to
    the one user of a single-user server. A multi-tenant server answers those
    routes `501`; its sessions are searched per tenant through
    `GET /api/v1/search/sessions`. So no chat-history query of a multi-tenant
    server can reach another tenant's sessions.
  - ☐ FSA12 (operator direction, 2026-11-06; decisions of 2026-11-17)
    replaces that `501` with tenant-scoped routes. The OSS server becomes
    the single-tenant case of one model, whose one tenant is tenant zero.
    Under FSA12:
    - every chat-history and history query names the request's tenant and
      runs in its signed tenant transaction;
    - each member sees only their own chats, and coding sessions follow
      this index's team filter;
    - the daemon-only sync-state tables gain PostgreSQL versions (✓
      migration `20261117000100_chat_history_sync_state_tenancy`, with the
      tenant and the member leading every key; the history routes open the
      store for the request's tenant and member, `open_store_for_tenant`);
    - each commercial tenant will have its own PostgreSQL database
      ([Hosted-Tenant-Isolation.md § One PostgreSQL database per tenant](Hosted-Tenant-Isolation.md#-planned-one-postgresql-database-per-tenant));
    - on PostgreSQL, after SDS3, this index and the tenants' history move
      out of `chat_sessions` and `chat_blind_index` into one
      `conversations` relation searched with PostgreSQL full-text search,
      the counterpart of SDS3's FTS5.

    Until then a multi-tenant server keeps answering the history routes
    `501`. The design is in
    [Encrypted-Chat-History-Database.md § Tenant-scoped history](Encrypted-Chat-History-Database.md#-tenant-scoped-history-fsa12),
    and moving a tenant's data between deployments in
    [Tenant-Data-Moves.md](Tenant-Data-Moves.md) (approved 2026-11-24).

- **`GET /api/v1/search/sessions?q=&limit=&agent=&stream=`:** the server side
  of Federated-Session-Search.md §3.3, item 1, returning its §5 hit schema
  (`SessionSearchResponse`: `query`, `hits`, `total_hits`, `truncated`,
  `index_pending`, `elapsed_ms`). `limit` is 1 to 100 (default 20); `agent` keeps one agent's
  sessions. A hit is returned only for a session the caller may address: its
  tenant, and its team where teams scope sessions
  (`existing_session_ids_for_team`, as `GET /api/v1/sessions` lists), and on
  a single-user server also a recording without a session row. Every hit is
  `session_kind: agent_harbor`. A hit carries the session's provenance
  where it has one (an imported session's): `origin_node` (the importing
  executor), `node_hostname`, `native_session_id` and `native_file_path`; a
  session without provenance has `origin_node: "local"` and none of the
  other three. ☐ `index_truncated` is `true` when the entry reached its
  bound on turn text or on URLs. `has_filesystem_snapshots` is the session's own snapshot
  state (Session properties, §3), so it is `false` for an imported, a
  direct and a continuation session until a snapshot is taken of it. Every
  hit carries `working_directory` when the recording states one, `matched_in`
  (where the best match was) and the linked `pull_requests`; `task_id` is
  `null`. The hit has no `imported` field since FSA10 (a hit from an earlier
  server carries one, which clients ignore). The
  CLI fills `origin_server` with the server it asked. With `stream=true` the
  same hits arrive as §3.1's stream (`hit` events, the server's `progress`,
  then `done`): Server-Sent Events when the client accepts
  `text/event-stream`, newline-delimited JSON objects
  (`{"event": …, "data": …}`) otherwise. The executors' fan-out (§3.3 item 2) is not built; a streamed search reports the server as its only node.
- **Ranking.** A session matches when the whole query (case-insensitive, any
  run of whitespace equal to one space) occurs in one of its turns or its
  title (a _phrase_ match), when one turn holds every query word, or, weakest,
  when every query word occurs somewhere in it. Each match is classified by
  where it was found:
  - _created_: the input of a call that opens a pull request (`gh pr create`,
    `hub pull-request`, a `gh api` POST to a repository's `pulls`, a tool named
    `create_pull_request`), or the pull request the session is linked to;
  - _authored_: user and assistant messages, thinking, tool inputs, the title
    and metadata;
  - _observed_: tool output, logs, raw records and the URL list;
  - _scattered_: the words are in different turns.

  The best match decides the rank: its tier, then a phrase before words, then
  how often the query occurs in the session's turns of that tier, then the
  most recently updated session. With the tiers numbered created 3, authored
  2, observed 1 and scattered 0, a phrase 1 and words 0, and `n` the
  occurrences, the score is `(2 × tier + phrase +
n / (n + 1.2)) / 8`, in `[0, 1)`, so occurrences never lift a session past a
  stronger tier. A session that created a pull request therefore ranks ahead
  of sessions that merely listed it: the body it wrote is _created_, the body
  a `gh pr list` printed is _observed_. Candidates are the sessions whose blind
  index holds every 3-gram of every query word of three or more characters
  (and the word itself for a two-character one); a query without such a word
  scans the 500 most recently updated entries. At most 2,000 candidates, the
  most recently updated, are decrypted and verified (`truncated` says when
  there were more).

  **Proposed (for operator approval, 2026-11-26; replaces the ranking above
  for the SDS3 SQLite and the PostgreSQL index, the SDS8 store keeps it):**
  a search ranks from the index alone and decompresses only the hits it
  returns ([Encrypted-Chat-History-Database.md § "Search ranks from the
  index"](Encrypted-Chat-History-Database.md)). The tiers keep their
  meaning and order, but they are decided by which classes of the session's
  text hold every query word as a word of the word index (created, then
  created or authored, then any class but the URL list, then the URL list
  too), not by one turn; a session found only through substrings ranks
  _scattered_. The phrase flag is the whole query as a phrase of the word
  index in those classes. The occurrence count no longer ranks: the score
  is `(2 × tier + phrase + ½ × event) / 8`, `event` being 1 unless the match
  needed the URL list, and the most recently updated session breaks ties.
  The candidates are the lookup rule's; at most 2,000 of them, the most
  recently updated, are ranked (`truncated` says when there were more), and
  nothing is verified against a transcript. A
  hit's `matched_in` and snippet come from the first turn of its tier's
  classes that holds the query. Why: verifying candidates against their
  transcripts cost seconds on 173 sessions and grows with the candidates;
  the latency target is in that section.

  **Replaced by SDS-REQ17 (approved 2026-12-03 and 2026-12-05):** one ranking
  serves chat-history and session search
  ([Encrypted-Chat-History-Database.md § "One ranking for chat-history and
  coding-session search"](Encrypted-Chat-History-Database.md#one-ranking-for-chat-history-and-coding-session-search)).
  A session's score is the sum over the query words of its best
  class-weighted match: FTS5 `bm25()` on SQLite, `ts_rank_cd` on
  PostgreSQL. The class weights are created 4, authored 2, observed 1 and
  the URL list ½, so a session that created a pull request still ranks
  ahead of one that listed it. Ties go to the most recently updated
  session, then the id. A hit still reports its tier and phrase flag as
  above.

- **`GET /api/v1/sessions/{id}/excerpt?around=&context=&max=`:** the turns
  around the first `max` (default 3, at most 20) turns of one session that
  match `around`, with `context` turns (default 2, at most 10) on each side;
  each turn names its kind, the matched turn is shortened around the match.
  A session route, so the session team scope applies, and it first brings the
  session's entry up to date.
- **Access on a single-user server.** Both routes serve the
  `session-history` source, the full text of every recorded session, which
  before FSA5 a client read through
  `/api/v1/chat-history/sessions?kind=coding`. On a single-user server they
  are therefore data endpoints of that source
  ([Sensitive-Data-Sources.md § "Daemon authentication as implemented (SDS5)"](Sensitive-Data-Sources.md#daemon-authentication-as-implemented-sds5)),
  registered for `GET` and `HEAD` on exactly these two paths: they refuse
  the loopback daemon's unauthenticated tenant-zero path
  (`401 data-auth-required`) and accept a session capability token that lists
  `session-history`, a UI credential, or a REST credential when REST
  authentication is configured. Every read is charged to the principal's
  read budget, masked and audited
  ([§ "Step-up, budgets, masking and audit as implemented (SDS6)"](Sensitive-Data-Sources.md#step-up-budgets-masking-and-audit-as-implemented-sds6)):
  a search as one snippet per hit, an excerpt as one transcript, since
  repeated excerpts with different `around` text would otherwise read a
  whole session outside the transcript budget. Masking covers a hit's
  title, snippet, working directory, native path and pull-request URLs,
  and an excerpt's title and every turn's text. Which of a session's other
  routes are data endpoints is the classifier's, in the same SDS5 section.
- **Access on a multi-tenant server (FSA11).** The two routes are
  `session-history` data endpoints there too, since a program that mines
  recorded sessions through the API is the same risk on the hosted platform
  (operator direction, 2026-11-06). The server keeps its tenant
  authentication and scoping above (as on every data endpoint there, the
  local daemon's session and UI tokens are refused), and every read is
  charged, masked and audited as on a single-user server, per caller
  ([Sensitive-Data-Sources.md § "Read budgets on a multi-tenant server"](Sensitive-Data-Sources.md#read-budgets-on-a-multi-tenant-server)):
  - the budget is one ledger per (organization, user): the user is the
    platform user the tenant middleware authenticated (a JWT's `sub`, or
    the hosted browser session's user); callers that name no user (an
    `AhSdkToken`) share one ledger per organization. Over budget is
    `429 read-budget-exhausted`;
  - the ledger is in the server process's memory, bounded (10,000
    principals, the least recently used evicted when full) and reset on a
    restart. It holds per process: several replicas behind one endpoint
    would each keep their own, and a shared store is needed only then;
  - hits and excerpts are always masked: hosted has no step-up;
  - each read, admitted or refused, is recorded in the organization's
    `policy_decision_log` chain, in its signed tenant transaction, under the
    user's tenant-scoped pseudonym; a read that cannot be recorded is not
    served.
- **CLI.** `ah search --sessions <query>` (options `--server <name|url>`,
  `--agent`, `--limit`, `--format text|table|json|jsonl`, `--count`,
  `--ids-only`; the query in the session-search language, read by the
  client first and refused when the server cannot serve an operator:
  Hub-Synced-Session-Search.md, "The CLI (HSS3)") asks one server (the one
  `--server` names, else this machine's daemon) and prints a table, one row
  per hit (score, session, agent, kind `harbor` for a session the server
  holds or `native` for one found in place, origin, update time, title)
  followed by where it matched and the snippet, the working directory, and
  the session's provenance where it has one (`native: <host>:<path> (native
id <id>)`), or the response as JSON. `ah session show <id> --around <query>` (option
  `--context <n>`) prints the excerpt, as JSON with `--json`. `ah search`
  without `--sessions` searches documentation as before. Against this
  machine's daemon, with no `--api-key` or `--bearer-token`, both commands
  present a data credential the way `ah history` does: inside a session the
  session's capability token on the daemon's session listener, otherwise a
  connection-bound GUI token minted over the daemon's control socket, which
  the daemon revokes when the command exits. A remote server, or an explicit
  REST credential, is asked with that credential.
- **The acceptance comparison** (FSA9). The baseline is what
  `fleet-session-search find` found for a sample of pull requests by
  grepping every host's native stores. It is compared offline with what the
  server's search finds for the same pull requests.
  - **Command.** `scripts/session_search_baseline_compare.py`, with
    `--sample <tsv>`, `--baseline <dir>`, `--url-results <dir>` and
    `--body-results <dir>`, and optionally `--explained <tsv>`, `--json`,
    `--require-accepted`, `--allow-unknown-completeness` and, once for each
    host, `--allow-unanswered-host <host>`. It reads files only, calls no
    server and writes nothing.
  - **Inputs.** A pull request's _stem_ is `<owner>-<repo>-<number>`, from
    its URL in the sample.
    - The sample has the columns `source state url created closed`. Only
      `url` is used.
    - The baseline directory holds `<stem>.tsv`. The columns are those
      of `find`: `rank`, `host`, `agent`, `session`, `touched`, `cwd`, `first`,
      `last`, `live`, `file`. `<stem>.err` beside it holds what `find`
      wrote to stderr: a line that begins with `# <url>`, for the pull
      request's URL, and names its head branch (`head=<branch>`), and a line
      `# <host>: unreachable` for each host that did not answer. No other
      file in the directory is read.
    - Each results directory holds `<stem>.json`, the JSON output of
      `ah search --sessions` at `--limit 100` ([CLI/search.md](CLI/search.md),
      "Session search output"): in the first directory for the pull
      request's URL, in the second for a sentence of its body.
  - **Reruns are checked, not counted.** A `<stem>.<host>.tsv` beside
    `<stem>.tsv` is the output of a rerun for a host that did not answer the
    first time. Its rows must already be in `<stem>.tsv`, where the host may
    have a shorter name. Every rerun is read, and the input is refused when
    one holds a session that `<stem>.tsv` lacks, or gives a session a rank it
    does not have there: the comparison would otherwise never look for that
    session and could call the pull request complete. The comparison does not
    merge the rows itself, because that would hide a broken baseline. A
    rerun's rows add no session and no host to the result.
  - **Hosts that did not answer.** The baseline can only hold sessions of
    the hosts that answered, so the comparison proves nothing about the
    others. It lists, for each pull request, every host that `<stem>.err`
    calls unreachable, unless a rerun for that host (`<stem>.<host>.tsv`)
    shows that it answered later: the rerun has a row, or its own
    `<stem>.<host>.err` has the pull request's line and does not call the
    host unreachable. When `<stem>.err` is absent, or lacks the pull
    request's line, which hosts answered is unknown, and the comparison says
    that, never that all did. Neither changes a pull request's verdict, but
    the comparison is not accepted while a host is unanswered or unknown.
    `--allow-unanswered-host <host>` accepts it without that one host. The
    host must be named, so that another host that drops out later is not
    excused with it. Nothing excuses unknown hosts: the pull request must be
    searched again. The output lists every host allowed this way, in the
    table and in `--json` (`allowed_unanswered_hosts`). `find` does not
    record the hosts it asked, so a host it never asked is not listed.
  - **The head branch.** `find` ranks a session `CREATED` only when it knows
    the pull request's head branch, and writes `head=?` when it searched
    without it. A creator may then be missing from the required sessions, so
    the input is refused when `<stem>.err`, or the `<stem>.<host>.err` of a
    rerun, shows `head=?`, or a `head=` with nothing after it, for the pull
    request. The pull request must be searched again on all hosts.
  - **Sessions, not rows.** A row's session is keyed by the agent's native
    session id, as an import registers it (§3): for `claude` the last
    component of `session` (`find` writes a sub-agent as
    `<parent>/agent-<id>`, and a sub-agent is a session of its own); for any
    other agent the last UUID in `session`, else the last UUID in `file`. A
    row of another agent with no UUID in either is refused: any other text
    could match a hit of an unrelated session. Keys ignore case. Rows with
    one key are one session, whichever hosts hold a copy.
  - **What must be found.** Every session with a row ranked `LINKED` or
    `CREATED`: the candidates for the pull request's creator and closer. The
    baseline cannot narrow them further, because `touched` is when a session
    _first_ linked the pull request, not when it closed it. A row marked
    `+TRIAGE` (its session ran the search tool itself) counts too, since a
    triage session can be the closer. Sessions that must be found only
    because of such rows are counted apart from the others. Sessions that
    only mention the pull request (`MENTION`) or were running when it was
    opened (`ACTIVE`) are counted and do not affect the verdict.
  - **Found.** A search finds a session when one of its hits has the
    session's key: a hit's `native_session_id` where it has one, else its
    `session_id`. Chat hits are not sessions of an agent and are ignored.
    Both searches must find it.
  - **Explained differences.** `--explained` has the columns `url`,
    `session` and `reason`, `session` being a key as `--json` prints it. A
    missing session listed there is explained. An entry that explains nothing
    is listed as unused, so that a stale one is seen.
  - **Verdict.** A pull request is, in this order: `not-searched` when a
    results file is absent, `incomplete` when a results file reports an
    `index_pending` above zero, `missing` when a session is missing and not
    explained, `explained` when every missing one is, `no-candidate` when the
    baseline has no session that must be found, else `found`. The comparison
    is accepted when none is `not-searched`, `incomplete` or `missing`, the
    index is known to have been complete (next item), and every host
    answered or is allowed not to have ("Hosts that did not answer").
  - **Incomplete searches.** A server that does not send `index_pending`
    leaves unknown whether its index was complete: the comparison prints a
    warning with the number of such results files, and is not accepted.
    `--allow-unknown-completeness` accepts it all the same. Whenever that
    flag is given the output says so, in the table and in `--json`
    (`unknown_completeness_allowed`). It does not excuse an `index_pending`
    above zero. Where a search may have
    missed a session for another reason (it was `truncated`, it names
    `unserved` parts, or its hits reach its `limit`), the pull request is
    marked `incomplete-search`. Neither changes a pull request's verdict.
  - **Strict input.** These are refused, with the reason on stderr, nothing on
    stdout and exit status `2`: a file whose header or columns are not as
    above, an unknown rank, a row that names no session or whose agent is not
    `claude` and that holds no UUID (the message names the file, line and
    agent), a URL that is no GitHub pull request, two
    sample rows with one stem, a sampled pull request without a baseline
    file, a `.tsv` in the baseline that belongs to no sampled pull request, a
    rerun with a row that is not in `<stem>.tsv` (the message names the rerun
    and the session's key), a `.err` file that shows `head=?` or an empty `head=`, a results file that is malformed, is an error document or whose
    `schema_version` is not `1`, and one whose echoed query (`request.q`) is
    not the pull request's URL in the first directory, or contains it in the
    second.
  - **Output.** A table with one line per pull request (found of required,
    for each search, plain and `+TRIAGE` apart) and one per missing
    session, naming a session as `<host>:<key>`, a UUID cut to its first
    eight characters. Above the final `ACCEPTED` or `NOT ACCEPTED` stand one
    `LIMIT` line for each host that did not answer, with the number of pull
    requests, one for the pull requests where the hosts are unknown, and one
    line for each host allowed not to have answered. With `--json`, one object of schema
    `ah.session-search-baseline-compare.v1` with full keys, which
    `--explained` takes. In it each pull request has `unanswered_hosts`, a
    list, or `null` when unknown, and `limits` holds the totals. Neither
    prints a path or a working directory.
  - **Exit status.** `1` when a pull request is `incomplete`: the searches
    must be made again. Otherwise `0` whatever the verdicts, and with
    `--require-accepted` `1` when the comparison is not accepted.

## 5. Resume

- **Archived session on any executor:**
  `ah session resume <server-session-id> --agent claude-code|codex
[--executor local|<executor-id>]`.
  It fetches the AHR and writes a native session for the target agent
  through its `AgentSessionWriter`. Claude Code, Codex and Grok Build use
  the import mode `native`; the other agents use `structured_context`.
  `AhrImportCapability` is the contract of Agent-Session-Supervision.md
  §7.3 (`crates/ah-agents/src/ahr_import.rs`). The agent is then launched
  with its resume flag, under `ah agent record`, so the continuation is
  recorded as a new session linked by `continues_from`. Built in FSA7:
  1. **Fetch.** `GET /api/v1/sessions/{id}/recording?format=ahr` answers the
     session's `events.ahr` byte for byte (`application/vnd.ah.ahr`), read
     under the session's events lock after flushing its writer, so the copy
     ends at a block boundary. `404` names the session when it is not the
     tenant's, and says when it has no recording; any other `format` is
     `400`. The JSON playback document stays the default.
  2. **Read.** The AHR is read into an `ObservedEventTimeline` by the reader
     `ah session export` uses. A `ToolResult` completes the `ToolUse` whose
     `tool_execution_id` it carries, so the writer emits the call with its
     output; a result whose call is not in the recording is kept on its own.
     A `ToolUse` that no result in the recording completes (the recording
     ended, or the turn was interrupted, before it) is a dangling call. It
     keeps a reserved "no result" marker (`ToolResult::no_result` in
     `ah-core`), never an empty successful result, because a call that never
     finished must not reach the target model as one that succeeded. Each
     writer handles the marker as Agent-Session-Supervision.md §7.3,
     "Dangling tool calls", says. The operator decided this provisionally on
     2026-11-15, and may change it.
     A `Thought` is thinking only when its `reasoning` is the recorder's
     `session-file:thinking` marker, and otherwise assistant text. The
     import's session information gives the native session id and cwd, and
     its raw native records are not written to the target. The read reports
     its coverage: the agent events read, the covered AHR sequence (the
     highest `event_idx`), the paired and unpaired results, the dangling
     calls, the raw native records, the frames whose values the upload cut
     (`ah_import.truncated`, § "Upload format"), and the `SessionEvent` types
     that map to no timeline event. The import is lossless only when nothing
     was left out or cut.
  3. **Write.** The session gets a fresh native id (`--session-id` in
     `resume-ahr` overrides it), so it never takes the id the original has in
     some store, and is installed without replacing anything:
     `$CLAUDE_CONFIG_DIR/projects/<slug>/<id>.jsonl` (an id taken anywhere in
     the store is refused) or `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<ts>-<thread>.jsonl`
     (a thread with a rollout under any date is refused), written to an
     owner-only temporary file and moved into place. The working directory is
     `--cwd`, else the recording's, and must exist on this executor unless
     `--allow-missing-cwd`. The version stamped is the installed agent's, as
     for `ah session migrate`.
  4. **Launch.** This executable's `ah agent record --headless` runs the
     agent's resume in the session's cwd: `claude --resume <id> [prompt]` or
     `codex resume <thread> [prompt]`, and with `--non-interactive` one turn
     of `claude -p --resume <id> <prompt>` or
     `codex exec resume <thread> <prompt>`. The agent's store variable is
     passed to the recorder too, and so is the transcript just installed
     (`--follow-native-session`): the recorder follows that one file from
     its length at launch, so the turns the resumed agent appends become the
     continuation's conversation events and the history is not recorded
     again (AHR-Event-Fusion.md, "Native Session Ownership Invariant").
     `--no-launch` stops after the write and prints the resume command.
  5. **Register.** After the run, `POST /api/v1/sessions/{id}/continuations`
     registers the continuation: a new `sessions` row with
     `continues_from = {id}`, the terminal status of the run (`completed`, or
     `failed` when the agent failed), the agent, version and cwd, no
     placement and an empty-prompt `task_launch_params` row, in one signed
     tenant transaction of the request's tenant. `{id}` must be a session the
     caller may address (`404` naming it otherwise), and the continuation
     takes `{id}`'s owner (its team or its personal profile), so
     whoever reaches the source reaches the continuation
     and uploads its recording too. The route takes the caller's
     ordinary credentials in both deployment modes: whoever may read the
     session may continue it. The continuation is registered after the run,
     never as `queued` or `running`, because no executor must claim it and
     nothing must relaunch it. Its recording is then uploaded through the
     standard `recording/append` (frames numbered from 1) and
     `recording/finalize` routes. When the registration or upload fails, the
     local recording is kept and its path is printed.
  - **Executor targeting.** `--executor <e>` names the executor on which
    the native session is written and the agent runs: `local` (this
    machine, the default) runs steps 1 to 5 here; any other value is an
    enrolled executor's id, and the server has that executor run them:
    1. `POST /api/v1/sessions/{id}/continuations/launch` (`executor`,
       `agent`, `prompt`, optional `cwd` and a client-chosen
       `continuation_id`) places the continuation on `e` through the path
       every placed session takes: its `sessions` row (`continues_from = {id}`,
       `{id}`'s team, `queued`), its launch parameters and its
       `hosted_executor_assignments` row in one signed tenant transaction.
       `e` must be one of the caller's connected executors for that team, as
       placement decides it (`choose_executor` in the caller's signed
       transaction; owner-scoped executors only for their owner), and it
       must advertise `sessions.resume` (Executor-Enrollment.md §6.8),
       `Available`, with `archived` in its `sources`, so an executor built
       before `ResumeAgent`, which could not decode it, or one whose
       operator withdrew it, is never sent one. Otherwise `409` names `e`
       (and the unmet capability), lists the connected ones with what each
       advertises, and nothing is created.
       A repeated request with the same `continuation_id` answers the same
       continuation instead of placing another. Only a single-user hub with
       BYO executors places one; any other server answers `503`, a hosted
       one because an executor's recording credential is accepted by a
       single-user hub only (Self-Hosted-Fleet.md §3.5).
    2. The placement's job sends `e` a `PullRpcRequest::ResumeAgent`
       (`ResumeAgentRequest`: the continuation id, the agent, the prompt,
       the optional cwd, and the source as `ResumeSource::Archived`) through
       the durable command queue. It is a launch: its command identity is
       the placement's, and the executor journals it before anything runs,
       so a redelivery answers the first run's result and never runs the
       agent twice. FSA7b added `ResumeSource::Native` for the in-place
       resume ("Native session in place" below), on the same request and
       plumbing.
    3. On `e` (`archived_resume_executor.rs`): the agent must be one of the
       two `native` agents with its binary on `e`'s `PATH`, else
       `resume_agent_unavailable`. `e` asks its hub, over its SVID-authenticated
       fleet connection, for its recording credential for the continuation,
       and downloads `{id}`'s AHR with it; the hub admits that credential
       for exactly this one download (the session the continuation
       continues, while the continuation is placed on `e` and its run has
       not ended), so any other
       source is refused (`resume_source_refused`) before anything is
       installed. The working directory (`cwd`, else the recording's) is
       checked like an `ExecuteAgent` `cwd`: inside the roots `e` serves
       (`path_refused` otherwise) and existing there
       (`resume_source_unusable`). An executor whose agent sessions run as
       another account than its daemon's refuses (`resume_unsupported`):
       installing into that account's store is not built. Then steps 2 to 4
       run as they do locally, with one non-interactive turn, and `e`
       uploads the continuation's recording with the same credential.
    4. The job records the outcome on the continuation: `completed` when the
       agent exited 0, `failed` otherwise, with the labels
       `agentHarbor.continuation.{exitCode,nativeSessionId,uploadedFrames}`
       or `agentHarbor.continuation.{errorCode,errorMessage}`. The CLI
       follows the continuation until its status is terminal and prints
       them; a refusal fails the command naming `e` and the code.
  - **The continuation's recording** holds the continuation's turns as
    conversation events, like any recorded session: the launch names the
    transcript it installed to the recorder, which follows that one file
    from its length at launch (step 4). Claude Code (`claude --resume`) and
    Codex (`codex resume`) append the resumed turns to the transcript they
    resume, so those records, and only they, are forwarded. A
    `--fork-session` launch would write a new transcript instead, but would
    copy the whole history into it, and Codex has no equivalent.
  - `ah session resume <id>` already exists: it resumes an Agent Harbor
    session through `POST /api/v1/sessions/{id}/resume`. FSA7 adds
    `--agent` and `--executor` to that command rather than adding a new one;
    without `--agent` it behaves as before.
  - `ah session resume-ahr <AHR> --agent <agent>` is the local form of the
    same operation, for an AHR file on this machine: steps 2 to 4, and no
    registration (the continuation's recording is written beside the AHR, or
    to `--record-to`). It takes every agent with a capability: for a
    `structured_context` agent (goose, opencode, Gemini CLI, Qwen Code) it
    writes the agent's session file to `--output` and launches nothing; Grok
    Build's `native` session is installed in `$GROK_HOME` and its resume
    command printed, not launched, because `ah agent record` follows only
    Claude Code's and Codex's transcripts. `ah session resume --agent` takes
    only Claude Code and Codex.
- **Native session in place** (not available in this release: the route
  answers `503` and `ah session resume --native` refuses, both saying to start
  a new session instead, and nothing is recorded or placed; what follows is
  for the release that offers it):
  `ah session resume --native <agent>:<native-id> --executor <e> --non-interactive --message <turn>`,
  where `<agent>` is `claude-code` or `codex`. It resumes a native session
  that Agent Harbor never recorded, on the enrolled executor `e` whose
  store holds it: the agent's own resume (`claude --resume`,
  `codex resume`) runs in the session's recorded working directory,
  wrapped in `ah agent record`, and the transcript grows where it is. This
  is Federated-Session-Search.md §7.1. It reuses the plumbing of
  "Executor targeting" above. Built in FSA7b:
  1. **Place.** `POST /api/v1/native-sessions/resume` (`executor`, `agent`,
     `native_session_id`, `prompt`, optional `continuation_id`) places a
     continuation on `e` as step 1 of "Executor targeting" does: its row,
     launch parameters and assignment in one signed tenant transaction, a
     repeated `continuation_id` answering the same continuation, `503` from
     any server but a single-user hub with BYO executors. `e` must be one of
     the caller's connected executors and advertise `sessions.resume`,
     `Available`, with `native` in its `sources`. An executor built before
     FSA7b advertises `["archived"]` only, so it is refused up front: `409`
     names `e` and the unmet capability, and nothing is created. The native
     id must be a lower-case hyphenated UUID, the form both agents' stores
     use (`400` otherwise), so it never names a path.
  2. **What it continues.** The hub holds no session that the run continues,
     so the continuation's `continuesFrom` is empty. It names its source in
     the label `agentHarbor.continuation.nativeSource`
     (`<agent>:<native-id>`), set at placement, and it belongs to the
     caller's selected team (none: organization-level), as any new session
     does. An imported copy of the same native session (§3) is not linked:
     the import's key names the importing machine, which need not be `e`.
  3. **Send.** The job sends `e` a `ResumeAgent` whose source is
     `ResumeSource::Native { native_session_id }`, with no `cwd`: the session
     resumes in its own. The executor records the command in its journal
     before it runs, as for the archived resume, so a redelivery never runs
     the agent twice.
  4. **On `e`** (`native_resume_executor.rs`). The agent and its binary are
     checked as in step 3 of "Executor targeting"
     (`resume_agent_unavailable`). Then:
     - **Locate.** The session is looked up in the agent's store as the
       executor daemon's environment names it: `$CLAUDE_CONFIG_DIR` (else
       `~/.claude`) `projects/<any project>/<id>.jsonl`, or `$CODEX_HOME`
       (else `~/.codex`) `sessions/**/rollout-*-<id>.jsonl`; archived Codex
       threads (`archived_sessions/`) are not resumed. When there is none,
       the refusal is `resume_source_not_found`, naming the id, the agent,
       `e` and the store. More than one is `resume_source_unusable`. The
       transcript must be a regular file with one link, inside the store
       once every link in its path is resolved; a symbolic link, a hard
       link or a path that leads out of the store is
       `resume_source_unusable`, because the agent would append to a file
       that another name, or another store, shares.
     - **Read.** The transcript is read as `ah session-file inspect` reads
       it. It must declare this session id and a working directory (the
       first one it records), and a Claude Code transcript must lie in that
       directory's project, where `claude --resume` looks for it; otherwise
       `resume_source_unusable`. The directory is checked like an
       `ExecuteAgent` `cwd`: inside the roots `e` serves (`path_refused`),
       existing (`resume_source_unusable`) and run as the daemon's own
       account (`resume_unsupported` otherwise).
     - **Ownership.** `e` takes its own exclusive lease on the session,
       `$AH_HOME/native-resume-locks/<agent>-<id>.lock`, and holds it for
       the whole run, so a second resume of the session on `e` is refused.
       Then a session that a live process owns is refused with
       `resume_source_in_use`, naming the evidence (below). Both refusals
       are terminal: the gateway does not redeliver them, and the caller
       asks again once the owner has ended.
     - **Run.** One non-interactive turn of the agent's own resume
       (`claude -p --resume <id> <turn>`, `codex exec resume <id> <turn>`)
       runs in that directory under `ah agent record --headless`, with
       `--follow-native-session <transcript>`. The recorder follows the
       transcript from its length at launch, so the continuation's
       recording holds the new turns only, not the history that was
       already there. Nothing is installed or copied: the session keeps its
       id, and the agent appends the turn to the transcript it resumed.
     - **Upload.** `e` uploads the continuation's recording with its
       recording credential for the continuation. That credential reads no
       recording on the hub, because the continuation continues no session
       there.

  5. **Outcome.** As in step 4 of "Executor targeting": the status, and the
     `agentHarbor.continuation.*` labels, whose `nativeSessionId` is the
     resumed session's own id. The CLI follows the continuation and prints
     them. It refuses `--cwd`, `--allow-missing-cwd`, `--target-version`,
     `--no-launch` and agent arguments, each with why, and it refuses
     `--native` without an enrolled executor. That form, a native session
     of the machine that runs the command resumed through its local
     daemon, was never part of FSA7b: Federated-Session-Search.md §7.1
     assigns it, with resuming a native session chosen from a search hit,
     to that plan's milestone M5.
  - **Owned by a live process.** Nothing an agent writes says that a session
    has ended, so ownership is decided from evidence. The checks run in this
    order, and the first that holds decides
    (`ah_agents::native_session_owner`):
    1. **Claude Code's live-session registry.** A running Claude Code keeps
       `$CLAUDE_CONFIG_DIR/sessions/<pid>.json`, which records `pid`,
       `sessionId` (for a `--resume` run, the resumed session), `procStart`
       and `pidDomain`. It removes the file when it exits. This was observed
       in 2.1.272 and 2.1.300, for interactive and `-p` runs alike. An entry naming the
       session counts when its process is live: a process with that pid
       exists, and on Linux its start time (`/proc/<pid>/stat` field 22)
       equals `procStart`, so a pid reused after the agent exited does not
       count. When `/proc` does not show the process (a `hidepid` mount),
       its start time cannot be compared, and a pid that exists counts. An
       entry whose `pidDomain` is not this host's cannot be checked
       here and counts as live; on Linux the domain is
       `linux:<machine-id>:pid:[<namespace>]`. Another machine sharing the
       home, or another PID namespace, writes such an entry. The refusal
       names the entry, so that an operator can remove a stale one.
    2. **Codex's thread writer lock.** Codex (observed in 0.154 and 0.162) holds an exclusive
       `flock` on `$CODEX_HOME/thread-writer-locks/<thread>.lock` while it
       writes the thread. The check opens the file read-only (never creating
       it) and asks for a shared lock without waiting. If the lock is
       refused, the thread is owned. If it is granted, the lock is released
       at once.
    3. **An open descriptor** (Linux). A process that the executor's account
       may inspect holds the transcript open (`/proc/<pid>/fd`; the link
       target is matched, then the device and inode). Codex keeps its
       rollout open while it runs.
    4. **A recent write.** The transcript was modified less than 60 s ago,
       the quiet period of §3 "Exclusions". This rule catches a writer that
       the others cannot see: another host, a hidden PID namespace, a
       platform without `/proc`.

    Evidence that cannot be read, such as a malformed registry entry or
    another account's `/proc` entries, proves nothing and is skipped. Every
    check is read-only on the agent's store. The check is a snapshot taken
    before the launch: the lease keeps out a second Agent Harbor resume, but
    an agent started by hand between the check and the launch is not seen.

  - **Import of a resumed session.** The transcript that grew in place is
    still a native session file. A later import (FSA6) finds it grown and
    appends the new turns to its imported copy. Those turns are then on the
    server twice, once in the continuation's recording and once in the
    imported session: a duplicate, never a loss. For the same reason the
    recorder's ledger of §3 "Exclusions" leaves out a transcript that it
    follows for an in-place resume: listing it would exclude the whole
    session from the import, and its history before the resume was never
    recorded. That exception is stated in §3, so the ledger FSA6 builds
    honours it; it adds nothing to FSA6 beyond §3.

## 6. Testing on real stores

Converters are tested on synthetic fixtures only; real transcripts are never
committed (Native-Session-Migration.md). Importing the fleet's real stores is
still the best way to find their bugs, so:

- **Read-only on native stores.** A real store is read in place and left
  exactly as it was found: no file in it is modified, moved or deleted, and
  no file is added beside it. SQLite needs care here. A read-only connection
  to a WAL-mode database creates its `-wal` and `-shm` files when they are
  missing, and writes the WAL index into an existing `-shm`
  (<https://www.sqlite.org/wal.html#readonly>). An `sqlite3 "file:…?mode=ro"`
  survey of the Cursor stores on m4 did both (FSA2m class M6). Every reader of
  a native SQLite store (OpenCode `opencode*.db`, Goose `sessions.db`,
  AntiGravity `conversations/*.db`, Cursor's `store.db` and `state.vscdb`,
  Zed's `threads.db`)
  therefore opens it through `ah_foreign_sqlite` with
  `ForeignOpenMode::NoSideFiles`. With a `-wal` beside the store, that mode
  reads the WAL through the existing `-shm` and never writes it
  (`readonly_shm=1`). A WAL-mode store without one is read as an immutable
  snapshot. A rollback-journal store gets a plain read-only open. The
  trade-off is staleness in one case only. A `-wal` whose `-shm` is gone
  cannot be read without creating one, so that store's main file is read
  as a snapshot without the WAL frames. A writer always keeps its `-shm`.
  The tests are `crates/ah-foreign-sqlite/tests/no_side_files.rs`, which
  covers every state, a live writer in another process included, and one
  per store kind in `ah-agents`
  (`test_support::assert_reads_leave_store_untouched`). Surveys of real
  stores follow the same rule. An ad-hoc `sqlite3` open of a WAL store uses
  `immutable=1`, never plain `mode=ro`.
- `ah session-file audit [--agents …] [--json] [--root <dir>] [--jobs <n>]
[--file-timeout-secs <s>]` runs the import in dry run over every native
  session on a machine (FSA1; command reference in
  [CLI/session.md](CLI/session.md#ah-session-file)). It is an
  `ah session-file` subcommand rather than `ah session import --audit`
  because everything it drives lives there: discovery, sniffing,
  `read_native_session`, the AHR writer and the source identity. `--root`
  reads a directory laid out as a home, which is how its tests point it at
  synthetic stores.
  - **Phases**, each with its own failure count:
    1. parse: `read_native_session`, the path `convert` and `migrate` take;
       a refusal is a failure class such as `read:no-events`, and a parser
       that stops before the end of the input is `watcher:stopped`. The read
       is deterministic (Native-Session-Migration.md R2): it consumes the
       file to its end and releases every record the parser holds, whatever
       the host's load. A session whose records are all the agent's own
       non-conversational ones reads with nothing to convert and is counted
       as `empty`, its records still accounted for; the remaining phases do
       not apply to it;
    2. provenance (§3): a session without a native session id cannot be
       keyed, and is a failure; working directory, original timestamps, git
       branch and repository, agent version and sub-agent parent are counted
       where present;
    3. AHR conversion: the session is converted by the import pipeline
       (`convert_native_read`, the conversion `ah session import` writes,
       FSA3), its frames are written as AHR and read back; a conversion,
       write or read failure, or a read-back event count that differs from
       the frame count, is a failure;
    4. index text (§4): the §4 text of the timeline fed to the chat-history
       index builder (`build_session_blind_index`, under a throw-away key);
       text that yields no index entries is a failure.
  - **Records.** Each native record is `converted`, `unknown` (only
    `Unknown` events), `no-event`, `ignored` (a record the converter knows
    and deliberately does not convert, for a documented reason),
    `orphan-tool-result` (a tool result whose
    call no record of the session converted to), `result-call-outside-file`
    (such a result whose source names the record that held its call, which
    the file does not hold), `rejected` (valid JSON the
    converter refused), `malformed`, `not-an-object`, `unterminated` (the
    last line, without a newline), or `unread` (in a session the read
    refused). `rejected`, `malformed`, `not-an-object` and `unterminated` are
    record-level parse failures; `unknown` and `no-event` are the event-count
    mismatches, the records the AHR does not account for. An `ignored`
    record is accounted for: not converting it is a decision, documented
    with its reason in the format's research doc and in
    Native-Session-Migration.md R2 ("Records not converted by design"), and
    the import still carries its raw line (FSA3). So `unknown` means a
    record no converter recognises, and `no-event` one that may have been
    lost. An
    `orphan-tool-result` reaches the AHR as a tool result without its call
    (Native-Session-Migration.md R2) and is counted apart, because its call
    must be found in another file and nothing says which. A
    `result-call-outside-file` reaches the AHR the same way, with its call's
    provenance (`call_location` `outside-this-file` and `call_record`), and
    is counted apart from the orphans (`results_with_call_outside_file`):
    it is explained. Records are matched to events by their
    line, which every line-oriented converter keeps as the event's
    `raw_json`; a SQLite store's session counts each parsed entry as a
    record, except the stores whose records the converter renders as JSONL
    lines and parses (an AntiGravity trajectory store's steps, a Cursor
    `store.db`'s or IDE conversation's records,
    `docs/research/Cursor-Session-File-Format.md`), which are scanned like
    transcript lines. A record that produced several events (a Claude Code record
    with several content blocks) is `orphan-tool-result` when one of them
    is an orphan tool result, so that an orphan is never hidden behind a
    sibling that converted; otherwise `result-call-outside-file` when one
    of them is such a result; otherwise `converted` when any of them
    converted, and `unknown` when all of them are `Unknown`.
  - **Report.** Per agent and agent version: sessions (empty ones apart),
    files, bytes, records and the counts above; then each failure,
    unaccounted or ignored class with its structural signature. A record's signature is
    the values of its `type`, `subtype`, `role` and `kind` fields down to
    three object levels (`message.content[].type=text|tool_use
type=assistant`), plus its key paths down to two levels; tool payloads
    (`args`, `arguments`, `input`, `parameters`, `params`, `result`,
    `output`, `response`, `toolUseResult`) are never looked into, and a
    string that is not a plain identifier (64 characters at most, four
    digits at most, not shaped like a generated ID) is `<redacted>`. A lost
    record's signature also says `parentUuid-chain=broken` when its
    `parentUuid` chain reaches a record the file does not hold, and
    `position=after-last-read` when it lies after the last record the
    converter read. An orphan tool result says `call=already-paired` when a
    call with its ID converted and took another result (only AntiGravity,
    whose positional IDs repeat across calls: elsewhere such a result is a
    further output of its call and converts, Native-Session-Migration.md
    R2, FSA2 round F), `call=absent` when no record that produced a call holds its
    call ID (the call is in another file), and `call=unread-block` when one
    does (the reader skipped the block that carries it; since every block
    converts, FSA2 round C2, this marks a reader defect), plus
    `parentUuid-chain=broken` as above. A `result-call-outside-file` says
    `call=outside-file`, plus `parentUuid-chain=broken` when it applies. A record that the converter does
    not convert by design is `ignored`, and its signature says
    `reason=<name>`, the converter's fixed name for the decision, whether
    the record projects to no event (Codex: `CodexNoEventReason`;
    AntiGravity: `AntiGravityNoEventReason`; Grok, Copilot and Qwen Code) or only to
    `Unknown` events that keep its raw line (Claude Code, Cursor, and
    Codex's turn, rollback and error markers: `IgnoredRecordReason`). A record with a
    reason is `ignored` even when it also carries one of the markers above,
    which stay in its signature: a read that lost it would have had nothing
    to convert, and the records such a loss costs are `no-event` without a
    reason. A Codex prompt's UI copy (`reason=user-message-event`) also says
    `paired=yes` when a converted user prompt came after the previous one,
    and `paired=no` otherwise. A `paired=no` copy stays `no-event`, because
    it says a prompt was lost. A failure class is an error class (`read:<refusal>`,
    `io:<kind>`, `watcher:<variant>`) or a panic's source location, never a
    message. An agent version is kept only when it is version-shaped: a
    numeric dotted core, then at most a suffix of numbers, short hex hashes
    and pre-release words (`alpha`, `rc`, `nightly`, …). The report also
    counts every file of each store directory by extension, so a layout the
    converters do not read is visible; an extension outside a fixed list of
    common ones counts as `<other>`, since an extension is part of a file
    name. It never prints content, file names or working directories.
  - **Isolation.** Each session is read in a worker process of its own,
    because release builds abort on panic: a worker that dies costs one
    session, counted as a panic with the location its panic hook reports.
    Workers write no core dumps (they hold transcript content) and log
    nothing.
  - **Exclusions** (§3): test pollution is counted apart, per agent and
    reason; files written within 60 seconds are left out as `active`; a
    session that discovery found in more than one copy (an OpenCode
    session in its JSON storage and a store, an AntiGravity conversation
    as a transcript and a store or in several data roots, a legacy Goose
    JSONL session that Goose 1.10+ imported into `sessions.db`, a pre-0.4x
    Gemini CLI `session-*.json` migrated to the `.jsonl` beside it, a Cursor
    agent transcript of a conversation whose CLI `store.db` is readable, a
    VS Code Copilot Chat session's flat `<id>.json` beside its `<id>.jsonl`
    log, or a transferred copy, a thread of Zed's legacy LMDB store that
    Zed's migration copied into the `threads.db` beside it) is
    audited once and every other copy counted as `duplicate-copy`. The
    Cursor IDE's `state.vscdb` is split into one session per conversation,
    as Goose's `sessions.db` is, and so are Zed's `threads.db` and its
    legacy LMDB store, one session per thread; a draft conversation, a CLI
    `store.db` without a message, a Copilot Chat session with no request, and
    a Zed thread or text thread without a message are `empty`. So is a
    session whose read or conversion finds only the agent's own
    non-conversational records, or a store session with no record
    (Native-Session-Migration.md R2), as the upload excludes it (§3
    "Exclusions"). A ZCode store, read as one source until it is planned
    session by session, is `empty` when its most recently updated session
    holds no message; one with no session is left out as `empty-store`.
    The audit does not apply the "recorded by Agent Harbor"
    rules; the upload does (§3 "Bulk import").
  - **Store files that are no sessions** (Federated-Session-Search.md §4)
    are never read as sessions and never counted as failures. Each is
    counted with the files left out, under the reason
    `not-a-session:<kind>`. The kinds are `workflow-journal` (Claude
    Code), `search-index` (Grok), and `project-root-marker`, `prompt-log`
    (`logs.json`) and `chat-checkpoint` (`checkpoint-<tag>.json`) (Gemini
    CLI; specs/3rd-Party-Agents/Gemini-CLI.md, "Session store layout"),
    `chat-editing-state` (VS Code's `chatEditingSessions/<id>/state.json`
    and snapshots, docs/research/VSCode-Copilot-Chat-Session-Format.md) and
    `implicit-trajectory` (Windsurf's `implicit/<id>.pb`, a merged copy of
    its Cascades' steps, docs/research/Windsurf-Session-Format.md).
  - **Stores found and not converted** are counted too, never left out of
    the report, under `unsupported-format:<kind>`: each thread of Zed's
    abandoned bincode LMDB store `threads/threads-db.0.mdb` (2025-01 to
    2025-03, which no Zed reads; docs/research/Zed-Agent-Thread-Format.md)
    as `zed-bincode-thread` (a store with none as `empty-store`). Not
    converting that store is a permanent non-goal, not pending work: Zed
    gave it up in commit `81ff6f7a3c6f`, and its bincode has no field names
    to read it by (the research doc gives the reasons). Zed's
    `threads.db`, its JSON LMDB store `threads-db.1.mdb` (read by a parse of
    the file in place, which opens no lock file) and its text threads are
    converted.
    A Grok session directory that holds a `summary.json` and no transcript
    is a session, and the audit reads its summary. When the summary's message counts (`num_messages`,
    `num_chat_messages`) are zero, the session is `empty`, and its working
    directory decides whether it is test pollution. When they are not zero,
    the transcript is lost, and the session is the failure
    `read:transcript-missing`. A summary that cannot be read is the failure
    `read:summary-unreadable`, because it cannot say which of the two the
    session is.
- `ah session import <file> [--agent <a>] [--output <ahr>]` converts one
  native file to a local AHR file (`import_native_session_file_to_ahr`).
  `--upload` (FSA6) extends that command (§3 "Bulk import"); the file
  argument is optional with it, which then discovers the stores itself.
- Each failure is reduced to its essence and recreated as a minimal,
  anonymized synthetic test before it is fixed.

## 7. Code anchors

The code each section builds on, checked against the repository on
2026-10-21 (FSA0). Paths are relative to the repository root. _Not there_
names what does not exist yet and the milestone that builds it.

- **Recording store (§2, §3).**
  - Routes: `build_app` in `crates/ah-rest-server/src/server.rs` nests the
    API router at `/api/v1`; `POST /sessions/:id/recording/append` and
    `/finalize` are `append_recording` and `finalize_recording` in
    `crates/ah-rest-server/src/handlers/recording.rs`.
  - The writer: `AhrEventWriterRegistry` (`write_raw_record`,
    `flush_session`, `finalize_session`) and `events_ahr_path`, which gives
    `{recordings_dir}/{id}/events.ahr`, in
    `crates/ah-rest-server/src/ahr_events.rs`; `recordings_dir` is optional
    in `ServerConfig` (`crates/ah-rest-server/src/config.rs`), and the
    routes answer `501` without it.
  - The index row: `RecordingsIndexStore` (`get`, `ensure_row`,
    `bump_acknowledged_seq`, `mark_finalized`) in
    `crates/ah-local-db/src/models.rs`, over the `recordings_index` table
    (`session_id`, `events_ahr_path`, `acknowledged_seq`, `finalized`,
    `final_event_seq`, `finalized_at`). Wire types: `RecordingAppendResponse`,
    `RecordingFinalizeRequest` in `crates/ah-rest-api-contract`.
  - The client side: the daemon's uploader in `crates/ah-server/src/uploader.rs`
    (batching, retries, the acknowledged-sequence marker) over
    `ah-rest-client`.
  - Imported sessions (FSA4): `RecordingsIndexStore::truncate` and
    `reopen`, and `AhrEventWriterRegistry::truncate_session`, which drops
    the cached writer and removes `events.ahr`; the recording generation's
    lock, `AhrEventWriterRegistry::lock_session` and `SessionEventsGuard`
    (`ahr_events.rs`), and its checks, `append_under_generation` and
    `require_current_generation` in `handlers/recording.rs`; the cached
    writer's identity, `FileIdentity` (`ahr_events.rs`); the projection's
    skip of parents under recording generations,
    `DatabaseSessionStore::without_origin_uploaded_parents` (`models.rs`).
- **Sessions (§3).** `SessionStore` and `DatabaseSessionStore` in
  `crates/ah-rest-server/src/models.rs`; the API object `Session`, with
  `vcs: VcsInfo` (`repo_url`, `branch`, `commit`), `parent_session_ids` and
  `continues_from`, in `crates/ah-rest-api-contract/src/types.rs`;
  `SessionRecord` in `crates/ah-local-db/src/models.rs`. The `sessions`
  table already has `parent_session_ids` (a JSON array) and `continues_from`.
  Imported sessions (FSA4): `ImportedSessions` and its records in
  `crates/ah-local-db/src/imported_sessions.rs`, over the `imported_sessions`
  table (migrations `20261024000500_imported_sessions` and
  `20261025000100_imported_sessions_recording_generation`, both dialects;
  the retired `sessions.imported` marker, migration
  `20261027000200_sessions_imported_marker`; the session property
  `sessions.recording_generation`, migration
  `20261107000100_sessions_recording_generation`, written and read by
  `RecordingGenerations` in `crates/ah-local-db/src/recording_generations.rs`
  and read by `SessionStore::recording_generation`; the snapshot state,
  `SessionStore::ids_with_filesystem_snapshots`;
  request-signed in hosted mode, `REQUEST_SIGNED_TENANT_TABLES` in
  `crates/ah-migrate/src/lib.rs`); the route
  `handlers::session_import::import_session` in
  `crates/ah-rest-server/src/handlers/session_import.rs` with its action
  rule `decide`; the wire types `SessionImportRequest`,
  `SessionImportResponse`, `SessionImportAction`, `NativePrefix`,
  `ImportParentRelation` and `RECORDING_GENERATION_HEADER` in
  `crates/ah-rest-api-contract/src/recording.rs`.
- **Migrations (§3).** SQLite in `crates/ah-local-db/migrations/`,
  PostgreSQL in `crates/ah-local-db/migrations/postgres/`, embedded by
  `crates/ah-local-db/src/migrations.rs` and applied by
  `crates/ah-db-migrations`. Both are append-only; the procedure is
  `docs/Database-Migrations.md`. The hosted platform uses the same
  PostgreSQL set.
- **Authentication (§3).** `tenant_middleware` in
  `crates/ah-rest-server/src/middleware/tenant.rs` (`DeploymentMode`
  `SingleUser` or `MultiTenant`); `AuthConfig` and named API keys in
  `crates/ah-rest-server/src/auth.rs`. The recording-upload token:
  `crates/ah-rest-server/src/recording_upload_auth.rs` (server),
  `crates/ah-cli/src/server/recording_credentials.rs` (executor,
  `FleetRecordingCredentials`), the `IssueRecordingUploadToken` messages in
  `crates/ah-connectivity/src/control_messages.rs`, and the gateway answer
  in `crates/ah-cli/src/agent/access_point.rs`, which is also the hosted
  executor gateway (`run_executor_gateway`). The tenant middleware accepts
  the token in `resolve_recording_upload_request`. SVID rows, with
  `owner_user_id`, are the `issued_svids` table. Executor ids from device
  ids: `device_scoped_executor_id` in
  `crates/ah-rest-server/src/handlers/executor_enrollment.rs`, over
  `ah_device_id::DeviceId` (`crates/ah-device-id`). The enrollment daemon's
  control socket: `ControlRequest` and `ControlResponse` in
  `crates/ah-cli/src/enroll/control_protocol.rs`. The `session_import`
  scope (FSA4): `RecordingUploadScope`, `mint_session_import`,
  `session_import_route`, `issue_session_import_token` and the imported
  half of `authorize_recording_upload` in `recording_upload_auth.rs`;
  `ControlMessage::IssueSessionImportToken` in `control_messages.rs`; the
  gateway's `issue_session_import_token` in `access_point.rs`. The
  `import-token` control request (FSA6): `ControlRequest::ImportToken` and
  `ControlResponse::ImportToken` in `control_protocol.rs`, answered with
  `request_session_import_token` in
  `crates/ah-cli/src/server/recording_credentials.rs`; the import's side in
  `crates/ah-cli/src/session_import_upload/credentials.rs`
  (`EnrollmentDaemon`, `resolve_target`, `DaemonTokenRenewal`), with
  `RestClient::import_session`, `imported_recording_append` and
  `imported_recording_finalize` in `crates/ah-rest-client`.
- **Conversion (§3, §6).** The import pipeline is
  `crates/ah-cli/src/session_import.rs` (FSA3): `convert_native_session`
  returns a `ConvertedSession` (frames, `ImportProvenance`, `ImportStats`,
  `ConversionMode`, `prefix_stable`) without writing anything,
  `write_frames_to_ahr` writes it, `sub_agent_transcripts` finds a Claude
  Code session's sub-agents, and `CONVERTER_VERSION` is defined there. It
  converts record by record with the agents' own parsers in
  `crates/ah-agents/src/session_watchers/` (`CodexSessionEventParser`,
  `AntiGravitySessionWatcher::convert_line`, `GeminiRecordReader`, the
  Qwen and Copilot `parse_line`, the Grok and Goose `parse_entry`,
  `GooseSessionWatcher::project_sqlite_block`,
  `OpenCodeSessionWatcher::project_part`), reads a store session's records
  with `store_records.rs` there, and reads Claude Code records itself; the payload's kind tag is `session_event_kind_tag` in
  `crates/ah-recorder/src/format.rs`, which the server's event writer uses
  too. `crates/ah-cli/src/session_file_cmd.rs` holds
  `import_native_session_file_to_ahr` (and `…_with`), `read_native_session`,
  `events_to_timeline`, `SessionFileAgent` (Claude Code, Codex, Goose,
  OpenCode, Grok, Gemini, Qwen, Copilot, AntiGravity, Cursor, CopilotChat
  (VS Code), Windsurf, Zed; Copilot, Cursor, CopilotChat, Windsurf and Zed
  are read-only sources), and the
  `ah session-file` subcommands `list`, `inspect`, `convert`, `inspect-ahr`
  and `audit` (FSA1, `crates/ah-cli/src/session_file_audit/`, whose AHR
  phase runs this pipeline through `convert_native_read`). `ah session import` and `resume-ahr` are `SessionCommands`
  in `crates/ah-cli/src/session_cmd.rs`. The timeline types
  (`ObservedEventKind`, `ObservedEventTimeline`) are in
  `crates/ah-core/src/observed_events.rs`; AHR records and `AHR_VERSION` are
  in `crates/ah-recorder/src/format.rs`. The pipeline stays in `ah-cli`: the
  server receives AHR frames and never converts.
- **Discovery and exclusions (§3, §6).** Store roots and file filters:
  `native_session_watch_roots` and `is_native_session_file` in
  `crates/ah-agents/src/session_watchers/recorder_ingest.rs` (private,
  per agent, driven by a child's environment); `AgyDataRoots` in
  `crates/ah-agents/src/agy_session/source.rs`; Cursor's in
  `crates/ah-agents/src/cursor_session/paths.rs`, with its store readers and
  the one-copy-per-conversation rule in `crates/ah-agents/src/cursor_session/`
  (FSA2m class M6); VS Code Copilot Chat's in
  `crates/ah-agents/src/copilot_chat_session/` (with the shared VS Code user
  directories of `crates/ah-agents/src/vscode_user_dirs.rs`), Windsurf's in
  `crates/ah-agents/src/windsurf_session.rs` and Zed's in
  `crates/ah-agents/src/zed_session/` (FSA2m class M7). Agent Harbor's own agent
  homes are `$AH_HOME/agents/<agent>/`. Codex `originator` is read in
  `crates/ah-agents/src/session_watchers/codex.rs`; the mock writers are
  `tests/tools/mock-agent/src/session_io.py` (`mock-agent`) and
  `server.py` (`mock-api-server`). Machine-wide discovery is
  `crates/ah-cli/src/session_file_audit/discovery.rs` (FSA1), over
  `discover_session_files_with` and the SQLite stores' `list_sqlite_sessions`;
  OpenCode's stores and JSON storage go through `OpenCodeSessionIndex`
  (`crates/ah-agents/src/session_watchers/opencode_index.rs`, FSA2m), which
  keeps one copy of each session; the import (FSA3) reads OpenCode through it;
  store files that are no sessions and Grok session directories without a
  transcript are recognized in
  `crates/ah-agents/src/session_watchers/store_layout.rs` (FSA2 round D);
  the pollution filter is `crates/ah-agents/src/session_pollution.rs` (FSA1).
  The ledger (FSA6): `crates/ah-agents/src/recorded_native_sessions.rs`
  (`RecordedNativeSessionsLedger`, `RecordedNativeSessions`,
  `ledger_agent_name`), written by the watcher
  (`NativeSessionWatchPlan::listing_sessions_in` in `recorder_ingest.rs`)
  of the recorder (`listing_recorded_native_sessions` and
  `--follow-native-session-in-place` in `crates/ah-tui/src/record.rs`;
  `RecordLaunch::follow_in_place` in `session_resume_archived.rs`). The
  agent-home rule is `PlanContext::excluded_roots` in `discovery.rs`.
- **Bulk import (§3, FSA6).** `crates/ah-cli/src/session_import_upload/`:
  the run, scope, exclusions and report in `mod.rs` (`run_upload`,
  `UploadArgs`, `UploadReport`); registration and upload of one session in
  `engine.rs` (`upload_converted_session`, `UploadHooks`); the per-file
  state, run lock and conversion markers in `state.rs` (`ImportState`);
  the rate limit and process priority in `throttle.rs` (`TokenBucket`,
  `lower_process_priority`); the conversion entry point
  `convert_planned_session`, the covered bytes (`CoveredBytes`) and the
  frame bound (`MAX_FRAME_PAYLOAD_BYTES`, `bound_payload_to`) in
  `session_import.rs`; the append route's bound,
  `RECORDING_APPEND_MAX_BODY_BYTES`, in `crates/ah-rest-api-contract/src/recording.rs`,
  applied to the route in `crates/ah-rest-server/src/server.rs`. The ledger's
  test-run guard is `ledger_is_isolated_for_tests` in
  `recorded_native_sessions.rs`. `[import]` is
  `ah_config_types::import::ImportConfig`.
  Verified by `crates/ah-cli/tests/session_import_upload.rs`.
- **Request limits of the import routes (§3, HSS1).** The counting,
  `SlidingWindowLimiter` and its clock `LimiterClock` in
  `crates/ah-rest-server/src/middleware/rate_limit.rs` (shared with
  `RateLimitState`); the route layer, its buckets and the `429`
  in `crates/ah-rest-server/src/middleware/session_import_rate_limit.rs`
  (`SessionImportRateLimiter`, `request_buckets`, `session_import_rate_limit`;
  the device header's validation, `device_bucket`; the multi-tenant `403`
  first, `request_caller`, with the handlers' answer
  `multi_tenant_owner_credential_refusal` in
  `crates/ah-rest-server/src/handlers/session_import.rs`),
  applied to the two routes in `crates/ah-rest-server/src/server.rs`; the
  limits, `SessionImportRateLimitConfig` in `crates/ah-rest-server/src/config.rs`.
  The client's pacing is `crates/ah-cli/src/session_import_upload/pacing.rs`
  (`paced`), over `RestClient::import_session_with_retry_after` and
  `session_import_held_with_retry_after`, which send the body's `device_id`
  in `X-AH-Device-Id` and keep the `Retry-After`
  (`ah_rest_client::herd::retry_after_header`). Verified by
  `crates/ah-rest-server/tests/session_import_rate_limit.rs`, and by the
  pacing tests in `crates/ah-cli/tests/session_import_upload.rs` and
  `crates/ah-cli/tests/session_import_count.rs`.
- **Index (§4).** `EncryptedChatHistoryStore` and
  `MAX_UNCOMPRESSED_PAYLOAD_BYTES` in
  `crates/ah-local-db/src/chat_history.rs`; the session index's storage,
  search, ranking and excerpt in
  `crates/ah-local-db/src/chat_history/session_index.rs`
  (`EncryptedChatHistoryStore::open_for_session_index`,
  `replace_session_index`, `append_session_index`, `delete_session_index`,
  `session_index_backlog`, `search_session_index`, `session_index_excerpt`;
  `IndexedTurnKind`, `MatchTier`, `SessionIndexMetadata`); the tenant column,
  migration `20261028000100_chat_history_session_index` in both dialects,
  request-signed in hosted mode (`REQUEST_SIGNED_TENANT_TABLES` in
  `crates/ah-migrate/src/lib.rs` and the real-hosted boot check in
  `crates/ah-rest-server/src/dependencies.rs`). What an entry holds and when it
  is written: `crates/ah-rest-server/src/session_index.rs`
  (`IndexAccumulator`, `index_session_full`, `index_appended_frames`,
  `index_finalized_recording`, `catch_up`; `AppState::session_index`), called
  by `append_live` and `finalize_recording` in `handlers/recording.rs` under
  `ServerConfig::index_recordings_on_upload`, by `complete_reimport` in
  `handlers/session_import.rs` (the entry's deletion), and by
  `index_recorded_sessions` in `handlers/chat_history.rs` (which replaced the
  lazy `sync_live_coding_sessions`). The routes:
  `handlers::session_search::search_sessions` and `session_excerpt` in
  `crates/ah-rest-server/src/handlers/session_search.rs`; the wire types
  `SessionSearchHit`, `AgentHarborSessionHit`, `AgentNativeSessionHit`,
  `SessionSearchResponse`, `SessionSearchProgress`, `SessionSearchDone` and
  `SessionExcerptResponse` in
  `crates/ah-rest-api-contract/src/session_search.rs`; the client's
  `search_sessions` and `session_excerpt` in `crates/ah-rest-client`. The CLI:
  `ah search --sessions` (`SearchArgs` in `crates/ah-cli/src/search.rs`) and
  `ah session show --around` (`SessionShowArgs` in `session_cmd.rs`), both
  printing through `crates/ah-cli/src/session_search_cmd.rs`, which reaches
  the local daemon through `HistoryClient`
  (`crates/ah-cli/src/history_cmd/client.rs`). The two routes are classified
  as `session-history` data endpoints by `is_session_search_route` in
  `crates/ah-rest-server/src/data_auth.rs`, and charged, masked and audited
  by `begin_session_history_read`, `mask_hit` and `mask_excerpt` in
  `handlers/session_search.rs`; on a multi-tenant server the caller is
  attributed by `DataPrincipal::attributed_to_tenant` and budgeted under
  `BudgetKey::TenantUser` (`crates/ah-rest-server/src/data_access/budget.rs`,
  FSA11). The server's key
  source is `AppState::chat_history_keys`; the `events.ahr` readers are in
  `crates/ah-rest-server/src/ahr_events.rs`. _Not there:_ the federated
  fan-out to executors (Federated-Session-Search.md §3.3 item 2) and the
  `--executor`, `--include-native` and `--timeout` options it needs.
- **Resume (§5).** `AgentSessionWriter` in
  `crates/ah-core/src/session_writer.rs`, implemented per agent in
  `crates/ah-agents/src/*/session_writer.rs`; `SessionForker` in
  `crates/ah-core/src/session_forker.rs`; `AhrImportMode` in
  `crates/ah-domain-types/src/session_supervision.rs`; the server's resume
  route `handlers::sessions::resume_session`; `ah agent record` is
  `ah_tui::record::RecordArgs`. The enrollment control channel is
  `PullRpcRequest` in `crates/ah-executor-control-proto/src/lib.rs`.
  Archived resume (FSA7): `ahr_import_capability` in
  `crates/ah-agents/src/ahr_import.rs`; `CodexSessionStore` in
  `crates/ah-agents/src/codex_session/session_store.rs` beside
  `ClaudeSessionStore` (`claude_code/session_store.rs`); the AHR reader
  `ahr_events_to_timeline_with_coverage` and `AhrReadCoverage` in
  `crates/ah-cli/src/session_file_cmd.rs`; `resume-ahr` and the `--agent`
  form of `ah session resume` in `crates/ah-cli/src/session_resume_archived.rs`;
  the raw download in `handlers::sessions::download_session_recording`
  (`AhrEventWriterRegistry::read_session_file`); the continuation route
  `handlers::session_continuation::register_continuation` with
  `SessionContinuationRequest` / `SessionContinuationResponse` in
  `crates/ah-rest-api-contract/src/recording.rs`. On another executor:
  `launch_continuation` (same module) with `SessionContinuationLaunchRequest`
  / `Response` and the `agentHarbor.continuation.*` label names in
  `recording.rs`; the job's outcome in `record_resume_outcome`
  (`crates/ah-rest-server/src/hosted_placement.rs`); the request
  `PullRpcRequest::ResumeAgent` / `ResumeAgentRequest` / `ResumeSource`
  and the `RESUME_*` codes in `crates/ah-executor-control-proto/src/lib.rs`;
  the executor side in `crates/ah-cli/src/server/archived_resume_executor.rs`
  (wired by `InVmLocalServices::resume_agent`); the credential's source
  download in `recording_upload_auth::authorize_continuation_source_download`
  and `continuation_source_download_route`; the `sessions.resume`
  capability in `session_resume_feature` (executor) and
  `hosted_placement::session_resume_requirement` (hub). The continuation's turns:
  `prepare_recorder_session_watcher_resuming` and `ResumedNativeSource` in
  `crates/ah-agents/src/session_watchers/recorder_ingest.rs`, `WatchStart` in
  `session_watchers/mod.rs`, and `--follow-native-session` of
  `ah_tui::record::RecordArgs`. Native session in place (FSA7b):
  `resume_native_session` in
  `crates/ah-rest-server/src/handlers/session_continuation.rs` with
  `NativeSessionResumeRequest` / `Response` and
  `CONTINUATION_NATIVE_SOURCE_LABEL` in `recording.rs`;
  `ResumeSource::Native`, `RESUME_SOURCE_NATIVE`,
  `RESUME_SOURCE_NOT_FOUND_CODE` and `RESUME_SOURCE_IN_USE_CODE` in
  `ah-executor-control-proto`; the executor side in
  `crates/ah-cli/src/server/native_resume_executor.rs` (dispatched by
  `archived_resume_executor::resume_agent_here`); the ownership check in
  `crates/ah-agents/src/native_session_owner.rs`; the CLI's
  `NativeSessionRef` and `resume_native_session` in
  `crates/ah-cli/src/session_resume_archived.rs`. _Not there:_ the archived
  or native resume on an executor whose sessions run as another account
  (`resume_unsupported`), and `--native` on the machine that runs the
  command.

## 8. Open Questions

- **`20261107000100_sessions_recording_generation` and the `dev` range
  check (FSA10, FSA10b).** The `dev` range check (the `--range` mode of
  `scripts/hooks/check-migrations-append-only.py` against `origin/dev`;
  Database-Promotion-Gates.md, "The range check") refuses two statements of
  this migration: the PostgreSQL `DO` block that lifts FORCE RLS for the
  backfill (`DO ? ...` is outside the allow-list), and the SQLite backfill
  `UPDATE`, which the approved rule 3 carve-out admits once DBISO-M10
  implements it. The migration is in release `v0.6.17` and the fleet pin, so
  it is not edited: by docs/Database-Migrations.md rule 6 a rewrite of a
  migration a released `agents` build contains ships with a flatten, and
  none can ship before DBISO-M10 (operator, 2026-11-16). The `DO` block is
  therefore a known finding for the DBISO-M10 flatten, not fixed: the
  flatten replaces the chain with a new genesis, which needs no `DO` block
  for a column it creates on an empty table. Later
  conversions use the `ah-migrate` data step (§3 "Session properties").
- **A direct session as a projection parent (FSA10).** A direct session
  does not carry the recording-generation property (§3 "Session
  properties"), so a live sub-session that names it as `parentSessionId`
  is projected into it; the projection moves its high-water mark as it
  would an imported recording's. Whether that drops frames its daemon then
  uploads is not established (`issues/2026-11-07-a-live-sub-session-projected-into-a-direct-parent-may-move-its-uploads-high-water-mark.org`).
- **The session index on PostgreSQL after SDS3 (FSA12), decided
  2026-11-17.** SDS3 replaces the blind index with FTS5 inside a SQLCipher
  `history.sqlite`, and PostgreSQL has neither. The operator chose
  PostgreSQL's own full-text search (`tsvector` and `tsquery` with GIN
  indexes) as the counterpart, accepting plaintext search on the server.
  The design is in
  [Encrypted-Chat-History-Database.md § Tenant-scoped history](Encrypted-Chat-History-Database.md#-tenant-scoped-history-fsa12),
  "The PostgreSQL content store". It is built after SDS3, and the
  multi-tenant index stays in `chat_sessions` and `chat_blind_index` until
  then.

The questions FSA0 raised were decided on 2026-10-21 (FSA0 review):

- import into multi-user and hosted servers: §3 _Authentication_ and §4
  _Tenancy and dialect_;
- how the server tells a grown native file from a rewritten one: §3
  _Native-file check_;
- how the import recognizes sessions Agent Harbor recorded: §3
  _Exclusions_.

## 9. Cross-references

- [Federated-Session-Search.md](Federated-Session-Search.md): discovery of
  native stores (§4), server search and hit schema (§3.3, §5), native
  resume (§7.1).
- [Native-Session-Migration.md](Native-Session-Migration.md): converters and
  fixture policy.
- [Agent-Session-Supervision.md](Agent-Session-Supervision.md):
  `AhrImportCapability` (§7.3), `AgentSessionWriter`.
- [Encrypted-Chat-History-Database.md](Encrypted-Chat-History-Database.md):
  the session index.
- [Self-Hosted-Fleet.md](Self-Hosted-Fleet.md): the OSS server and its
  enrolled machines. Its §3.5 specifies the executor's recording
  credential, which `session_import` extends.
- [Executor-Enrollment.md](Executor-Enrollment.md): device identity,
  self-enrollment and the executor control channel.
