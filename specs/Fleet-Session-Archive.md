---
title: Fleet Session Archive and Session Provenance
status: Draft
last_updated: 2026-10-21
---

# Fleet Session Archive and Session Provenance

## Summary

An Agent Harbor server can keep a **durable archive of the agent-native
sessions** (Claude Code, Codex, AntiGravity, OpenCode, Grok, Cursor, …) that
ran on the machines enrolled with it, including sessions that Agent Harbor
never supervised. Each machine pushes its native transcript stores to the
server incrementally (`ah session archive push`). The server keeps the raw
bytes, encrypted at rest, and derives an AHR timeline and a **provenance
index** from them: which pull requests, commits, branch pushes and issue
files each session created or touched. The archive then answers questions
such as _which session opened `metacraft-labs/infra#1917`, and what was it
doing when it stopped?_ even after the originating host has deleted the
transcript, been reinstalled or been retired.

The archive is an additional, opt-in source for
[Federated-Session-Search.md](Federated-Session-Search.md). Live discovery on
executors stays as that spec describes; archived sessions are returned beside
it, deduplicated by origin.

## Implementation Status

| Component                                               | Status | Notes                        |
| ------------------------------------------------------- | ------ | ---------------------------- |
| Corpus audit of native stores (`ah session-file audit`) | ☐      | Planned (FSA1)               |
| Converter fixes found by the audit                      | ☐      | Planned (FSA2, FSA2m, FSA2w) |
| Provenance extraction (`ah session-file artifacts`)     | ☐      | Planned (FSA3)               |
| Server archive store and ingestion API                  | ☐      | Planned (FSA4)               |
| Executor push (`ah session archive push`)               | ☐      | Planned (FSA5)               |
| Archive search, `--artifact` queries                    | ☐      | Planned (FSA6)               |
| Fleet backfill and periodic push                        | ☐      | Planned (FSA7)               |

Plan: [2026-10-21-Fleet-Session-Archive.milestones.org](../milestones/2026-10-21-Fleet-Session-Archive.milestones.org).

## 1. Motivation

Measured on the operator's fleet on 2026-10-21:

- **Native transcripts expire.** Claude Code deletes transcripts that have
  been inactive for `cleanupPeriodDays`, which defaults to 30. Every host's
  store began around 2026-09-22, so older history was gone. Hosts are
  reinstalled and retired: `gpu-server-003` left the fleet on 2026-10-20.
  An Agent Harbor branch's copy of `$HOME`, transcripts included, goes when
  the branch is removed.
- **Provenance questions span the fleet.** About 420 pull requests opened by
  fleet sessions were open or had been closed without merging. Finding the
  session behind one of them meant grepping ~100 GB of transcripts on 15
  hosts, some of them unreachable at any given moment.
- **Live federation needs live hosts.** The fan-out in
  Federated-Session-Search.md only finds a session while its executor is
  online and still holds the file.

## 2. Goals and non-goals

### Goals

1. **Durable.** Once pushed, a session survives anything that happens to its
   origin host.
2. **Faithful.** The archive keeps the native bytes. AHR timelines and
   provenance are derived and can be re-derived when converters improve, so
   a converter bug never destroys information.
3. **Incremental and idempotent.** A push sends only what the server lacks.
   Repeating a push, or pushing from a restored backup, changes nothing.
4. **Provenance as data.** PRs, commits, branch pushes and issue-file edits
   are indexed with the role the session played in them (created,
   referenced, merged, closed) and the evidence the role rests on.
5. **One search.** Archived sessions come back from the same
   `ah search --sessions` / `GET /api/v1/search/sessions` surface as live
   ones, with the hit schema of Federated-Session-Search.md §5.
6. **Private by default.** The archive adds no plaintext copy of session
   content at rest, and it is served only to the server's owner.

### Non-goals

- Two-way sync. The archive never writes back to a host's native store.
- Redacting secrets from transcripts. The archive holds what the hosts
  already hold; access control and encryption at rest are the protection.
- Multi-tenant sharing of archived sessions (a later spec, alongside
  Session-Sharing.md).
- Deleting history on the hosts. Host-side retention stays the operator's
  setting.

## 3. Relation to Federated Session Search

This spec amends Federated-Session-Search.md Goal 6 ("zero-cost discovery;
neither local daemons nor remote executors pre-convert historical logs").
That goal still governs the **query path**: a search never waits for
conversion or ingestion. Archiving is a separate, opt-in background flow.
When a machine has `[archive] push = true`, it pushes its native stores to
the server off the query path. At query time the server searches its
archive alongside the executor fan-out (Tier 2):

- A hit from the archive carries `session_kind: agent_native`, `archived:
true`, `origin_node` = the pushing machine's executor or host identity, and
  `native_file_path` as it was on that machine.
- A live hit and an archived hit with the same `(origin_node, agent,
native_session_id)` are one session. The live hit wins for streaming and
  resume; the archived one supplies provenance and survives the host.

## 4. Data model (server)

| Entity                        | Key                                       | Content                                                                                                                                                                                                                                                    |
| ----------------------------- | ----------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `archived_native_session`     | `(origin_node, agent, native_session_id)` | native path, cwd, first/last timestamp, agent version, parent session (sub-agent transcripts), byte length, content hash, format kind (`jsonl-append`, `sqlite-snapshot`, `json-files`)                                                                    |
| `archived_native_blob`        | `(session, chunk_seq)`                    | the raw bytes, zstd-compressed and sealed with the same envelope as Encrypted-Chat-History-Database.md; append chunks for append-only JSONL, whole snapshots for SQLite stores (AntiGravity `.db`, OpenCode)                                               |
| `archived_session_derivation` | `(session, converter_version)`            | AHR timeline and search text derived from the blobs; re-derived when the converter version changes                                                                                                                                                         |
| `session_artifact`            | `(session, kind, value, role)`            | `kind`: `pr`, `commit`, `branch_push`, `issue_file`; `value`: canonical URL, `repo@sha`, `repo:branch` or `repo:path`; `role`: `created`, `referenced`, `merged`, `closed`; first/last timestamp; `evidence`: `pr_link_record`, `tool_call`, `tool_output` |

Search text and artifacts are indexed in the blind keyed-HMAC index of
Encrypted-Chat-History-Database.md §3.3, so no plaintext index exists at
rest.

## 5. Provenance extraction

Extraction runs over the derived timeline and the raw records:

- **Claude Code** `{"type":"pr-link","prUrl":…}` records are `pr`
  artifacts. Claude Code writes them for PRs that the session created or
  ran `gh pr` commands on. The role comes from the nearest `gh pr`
  invocation; with none, it is `referenced`.
- **`gh pr create|merge|close|edit`** tool calls are `pr` artifacts with
  role `created`, `merged`, `closed` or `referenced`. The PR is the URL in
  the call's output, or else `--repo` plus the number or head branch.
  Codex `function_call` shell commands and agy `run_command` steps count
  the same way.
- **`git push`** output lines (`* [new branch] a -> a`, `<old>..<new> a ->
a`) are `branch_push`, and `git commit` output (`[<branch> <sha>] …`) is
  `commit`. The repository is resolved from the command's working directory
  and its `origin` remote, where those are recorded in the transcript.
- **Mentions** of a PR URL in user or assistant text or in tool output are
  `pr`/`referenced` with evidence `tool_output`. They never outrank the
  other evidence.

`ah session-file artifacts <file>` prints the artifacts of one native file
locally, so extraction can be checked without a server.

## 6. Push protocol

- `ah session archive push [--server <name>] [--once] [--since <date>]
[--agents …] [--dry-run]` discovers the native stores exactly as
  Federated-Session-Search.md §4 does. For each session it sends what the
  server lacks:
  - append-only JSONL: the bytes past the server's acknowledged length,
    after checking that the acknowledged prefix's hash still matches;
  - SQLite and multi-file stores: a fresh snapshot when the content hash
    changed.
- `POST /api/v1/archive/native-sessions` registers or updates the session
  record, and `PUT …/{id}/chunks/{seq}` uploads a chunk. Both are
  idempotent on the chunk hash. The machine authenticates with its
  executor enrollment credential, or with the server API key on a
  single-user server.
- **Exclusions:** Agent Harbor's own test sessions written into real
  stores (Codex `originator: "mock-agent"`, cwd under a test dataset or
  temporary root), files that are still being written within the last 60
  seconds (picked up by the next push), and anything under a path listed
  in `[archive] exclude`.
- Push state (the last acknowledged length or hash per file) lives in the
  machine's Agent Harbor state directory, and losing it costs only a
  re-hash.

## 7. Corpus audit

Converters are tested on synthetic fixtures only. Real transcripts must not
be committed (Native-Session-Migration.md). The audit is how real stores
are exercised without moving their content:

- `ah session-file audit [--agents …] [--json]` parses every native session
  on the machine, converts it to AHR, and extracts its artifacts. It
  reports only aggregates and structure:
  - per agent and agent version: files, bytes, parse failures, panics,
    conversion failures;
  - record types and field paths it does not know;
  - sessions whose AHR event count differs from the number of native
    records it accounts for.
- Each failure class is described by its structural signature (record type,
  field path, agent version), never by content, and reproduced as a
  synthetic fixture before it is fixed.

## 8. Cross-references

- [Federated-Session-Search.md](Federated-Session-Search.md): query path,
  hit schema, native discovery.
- [Native-Session-Migration.md](Native-Session-Migration.md): converters,
  fixture policy.
- [Encrypted-Chat-History-Database.md](Encrypted-Chat-History-Database.md):
  envelope, blind index.
- [Self-Hosted-Fleet.md](Self-Hosted-Fleet.md): the OSS server and its
  enrolled machines.
