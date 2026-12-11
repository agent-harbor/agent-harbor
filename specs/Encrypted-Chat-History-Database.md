# Unified Encrypted Session & Chat History Database, `.ahr` Encryption at Rest, Blind-Index Search & Background LLM Backfill

**Status:** Draft / Foundational Implementation  
**Primary Crates:** `ah-local-db` (`chat_history`), `ah-config-types` (`ask`), `ah-vault-crypto`, `ah-vault`, `ah-rest-server` (`handlers::chat_history`), `ah-cli` (`ask`, `threads`, `cloud_coding`)  
**Related Specs:** [`Federated-Session-Search.md`](./Federated-Session-Search.md), [`Semantic-Index.md`](./Semantic-Index.md), [`ah-agent-record.md`](./ah-agent-record.md), [`WebUI-PRD.md`](./WebUI-PRD.md), [`Slint-Tier1-Launcher-PRD.md`](./Slint-Tier1-Launcher-PRD.md), [`Sensitive-Data-Sources.md`](./Sensitive-Data-Sources.md) (who may read this data), [`Fleet-Session-Archive.md`](./Fleet-Session-Archive.md) (native sessions imported into the server are indexed here as coding sessions)

## Implementation Status

| Component                                                                | Status | Notes                                                                                                                                                                                                                                                                                                                                |
| ------------------------------------------------------------------------ | ------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Per-row zstd + AEAD payloads, HKDF key hierarchy                         | ✓      | `crates/ah-local-db/src/chat_history.rs`                                                                                                                                                                                                                                                                                             |
| Blind word/trigram index, BM25 ranking, encrypted FTS snapshot           | ☐      | To be removed (SDS-AREQ13, SDS30): search is served by FTS5 inside the encrypted databases ([Dropping the blind indices](#-dropping-the-blind-indices-sds30))                                                                                                                                                                        |
| Master key in the OS Keychain                                            | ✓      | OS store first, no fallback key (SDS1); bounded keystore waits ([Keystore prompts](#keystore-prompts-and-updates))                                                                                                                                                                                                                   |
| `.ahr` `AHRE` envelope                                                   | ⚠     | Library functions only; the recorder does not call them yet                                                                                                                                                                                                                                                                          |
| Backfill sweep outcomes and stale-session report (§6.5)                  | ✓      | `chat_history_cmd.rs`, `chat_history_staleness.rs`, `chat-history/backfill.ts`, `gemini/login-check.ts` (HBR2)                                                                                                                                                                                                                       |
| Paced, resumable reads; fallback reported `partial` (§6.6)               | ✓      | `page-fetch.ts`, `chat-history/backfill.ts`, `chat_history_cmd.rs`, store sweep state in `chat_history.rs` (HBR3)                                                                                                                                                                                                                    |
| History export/import between devices (`AHH1` bundle)                    | ✓      | `chat_history/bundle.rs`, `chat_history_bundle_cmd.rs`; sealed to the vault identity keys ([Moving history between devices](#-moving-history-between-devices-ah-chat-history-export--import), HBR4)                                                                                                                                  |
| Backfill CLI, REST endpoints, WebUI history view                         | ✓      | REST endpoints require a data credential ([Sensitive-Data-Sources.md](./Sensitive-Data-Sources.md#current-state))                                                                                                                                                                                                                    |
| Page-level database encryption, lockable history key                     | ⚠     | SQLCipher engine linked and proven on Linux (SDS2; macOS and Windows pending CI); `history.sqlite` store, migration and keyed `daemon.sqlite` open built and tested on Linux (SDS3), not yet wired into the daemon ([Page-level encryption](#-page-level-encryption-of-the-history-database-sds2-sds3)); the lockable key is planned |
| History sidebar filter language                                          | ✓      | Parser (HSF1), REST filters + facets (§7.1, HSF2), sidebar search box, completion and advanced-search panel (§7.2, HSF3)                                                                                                                                                                                                             |
| Per-conversation sync state (envelopes, body states, early-stop listing) | ✓      | [Chat-History-Sync-State.md](./Chat-History-Sync-State.md): `chat_history/sync.rs`, `chat_history_sync.rs`, `chat-history/backfill.ts` (HBR6); its §10 live checks are pending                                                                                                                                                       |
| Accounts keyed by the provider's account id, email as a label            | ✓      | [Chat-History-Sync-State.md](./Chat-History-Sync-State.md) §4.1 (HBR8); bundle format 2 (below); the operator's stores by a one-time migration (pending)                                                                                                                                                                             |
| Tenant-scoped history, per-member chats (tenant zero = the daemon's key) | ⚠     | FSA12 ([Planned Changes](#-tenant-scoped-history-fsa12)): sync state scoped to the tenant and member in both dialects, its hosted posture, `open_store_for_tenant`; the PostgreSQL content store (`conversations`, `history_sync_cursors`), with the FSA5 session index on it, and the multi-tenant routes (2026-11-19)              |

## Known Defects

Found on 2026-10-16. Items 1–4 were fixed by milestone SDS1 in
[milestones/2026-10-16-Sensitive-Data-Sources.milestones.org](../milestones/2026-10-16-Sensitive-Data-Sources.milestones.org);
item 5 is addressed by encrypting `daemon.sqlite` (SDS3,
[Planned Changes](#planned-changes)).

1. ✓ Fixed (SDS1). **The key file is consulted before the Keychain.**
   `load_or_provision_keychain_master_key` returns the contents of
   `chat-history.master.key` without touching the Keychain whenever the file
   exists. It also writes the file after every successful Keychain read. Any
   same-user process can read the key, so §2.2's description of the file as a
   headless fallback does not match the code.
2. ✓ Fixed (SDS1). **Hard-coded fallback key.** `crates/ah-rest-server/src/handlers/chat_history.rs`
   uses `SymmetricKey::from_bytes([0x5A; 32])` with only a warning when the key
   cannot be loaded. Content written in that state is effectively plaintext.
3. ✓ Fixed (SDS1). **Permission race on key-file creation.** The file is written with the
   process umask and `chmod 0600` afterwards. A failed `chmod` is ignored.
4. ✓ Fixed (SDS1). **Secret heuristic gaps.** The blind-index tokenizer keeps hyphens but the
   secret filter checks `sk_`, not `sk-`, so OpenAI- and Anthropic-style keys
   are indexed.
5. ☐ Open (SDS3). **Plaintext copies.** Coding sessions are indexed from
   `session_events.payload` and `task_launch_params.prompt`, which remain
   plaintext in `daemon.sqlite`, as do `channel_messages.content` and the
   task prompt and first-prompt title of each recording's summary in
   `recording_summaries`
   ([Session-Activity-States.md § Recording summaries are kept as recordings are written](Session-Activity-States.md#recording-summaries-are-kept-as-recordings-are-written);
   operator decision, 2026-11-11).

---

## Authoritative Requirements

Stated by the developer on 2026-12-01, relayed by agent-upgrades. They share the
`SDS` series of [Sensitive-Data-Sources.md](./Sensitive-Data-Sources.md#authoritative-requirements),
whose milestones implement them (SDS30).

### SDS-AREQ13: Search is served by FTS5 inside the encrypted databases; the blind indices are dropped

Every search of history and coding sessions (`ah chat-history search`, the
session index behind `GET /api/v1/search/sessions` and `ah search --sessions`,
the conversation model's search, and the MCP tools over them) is answered by
SQLite FTS5 tables inside the page-encrypted databases. No blind word or
trigram index, no HMAC token table, no BM25 ranker over blind-index candidates
and no encrypted FTS snapshot remains in the code or in the schema, and a
migration drops their tables from existing databases. Rationale: since pin
25.3 both `history.sqlite` and `daemon.sqlite` are page-encrypted with
SQLCipher, so the blind indices protect nothing the page encryption does not,
while they are heavy and complicate the session import that hub-synced search
depends on. Observed: after the migration, a database that held the
blind-index tables holds none of them; the code defines none of
`build_session_blind_index`, the HMAC token tables, the blind-index ranker or
the snapshot; and the same queries through the CLI, REST, MCP and
`ah chat-history search` find the same sessions as before, ranking aside.
_Approved 2026-12-01 by ZK (drop the blind indices; relayed by agent-upgrades)._

### SDS-AREQ14: Converting an existing database at rest is a gated, operator-scheduled step

An existing database (`daemon.sqlite`, `history.sqlite`, or any later store) is
converted to encryption at rest only by an explicit step that an operator runs
in a planned window. The step writes a backup and verifies it before it changes
the file, logs its progress, and refuses to run when it cannot do either. No
start, upgrade or open converts an existing file implicitly, on any platform.
A new database may be created encrypted. Rationale: pin 25.3 converted the
fleet hub's 42 GB `daemon.sqlite` at its first start, with no switch, no
backup and no escrow: 53 minutes down, and no rollback. Observed: a release
daemon started against a plaintext database leaves the file plaintext and
serves it; the conversion step refuses without a new backup path, writes and
verifies the backup before it touches the database, and reports each phase as
it runs. _Approved 2026-12-01 by ZK (gated conversion; relayed by
agent-upgrades)._

### SDS-AREQ15: A database key is escrowed outside its database's directory before a conversion runs

An at-rest conversion runs only when the key it encrypts under has an escrow:
a copy held outside the directory of the database it protects. The conversion
checks that the escrow exists, lies outside that directory and holds the same
key, and refuses otherwise. For the fleet hub, infra escrows `daemon-db.key` as
an agenix secret encrypted to the host's and the devops keys, and the hub
module installs the key from there; that is agent-upgrades' deploy lane.
Rationale: a key kept only beside its database is lost with that directory, so
an encrypted database without an escrow turns any loss of the directory or the
keystore into a loss of the data. Observed: the conversion refuses when the
escrow is missing, when it lies inside the database's directory, and when it
holds another key; with a matching escrow outside the directory it runs.
_Approved 2026-12-01 by ZK (key custody; relayed by agent-upgrades)._

**Workstations.** A workstation's daemon key is escrowed the same way as the
hub's: as an agenix secret in the infra repository, encrypted to the host's
and the devops keys, never in dotfiles. `ah` exports the key age-encrypted to
given recipients, and the conversion accepts a _declared_ escrow (the
committed agenix secret, which the workstation cannot decrypt), so a
workstation converts only after its key has been committed to infra.
Observed: the export writes nothing but ciphertext and a fingerprint; the
conversion refuses a declared escrow whose fingerprint is another key's, or
that is not committed and published in its repository.
_Approved 2026-12-01 by ZK (workstation key escrow as agenix secrets in
infra)._

### SDS-AREQ17: Chat-history and coding-session search rank by one rule, read from the index

A chat-history search (`ah chat-history search`, `ChatSessionStore::search`
and the structured search) and a coding-session search (the session index
behind `GET /api/v1/search/sessions` and `ah search --sessions`) rank their
hits by one rule, read from the search index rather than from decompressed
transcripts. The filters on plaintext columns apply first, so a record they
exclude is never decompressed. Every query word must be found by the index,
as a word of the stemmed word table or as a quoted substring of the trigram
table; a record missing one is not a hit. A record's score is the sum over
the query words of its best FTS5 `bm25()`, with the title weighted 3 and a
substring-only match at half weight; ties go to the most recently updated
record, then the id; the score is the hit's `bm25_score`. Only the hits
returned are decompressed, for their snippet and matched turn. The losses
stated in [One ranking for chat-history and coding-session
search](#one-ranking-for-chat-history-and-coding-session-search) are
accepted. This replaces the session index's tiered rank
(`index_rank`, `(2 × tier + phrase + ½ × event) / 8`). Rationale: verifying
and ranking every candidate against its decompressed transcript grows with
the candidates (seconds on 173 sessions, Fleet-Session-Archive.md §4), and
two rankings for one index would make the same query order differently in
`ah chat-history search` and session search. Observed: a search whose filters
exclude a record, or whose limit leaves it out, succeeds although that
record's payload cannot be decompressed; a record missing a query word is not
returned; a title match ranks above the same word in a body, and a word match
above a substring-only one; equal scores order by recency, then id.
_Approved 2026-12-03 by ZK (one ranking for chat and coding-session search)._

Three further rules belong to the same ranking. **Class weights:** each
row's `bm25()` is weighted by its text class: created 4, authored 2 (with the
title at 3 within it), observed 1, the URL list ½. A session that wrote a
pull request so outranks one that only printed it. A chat's text is all
authored, so one formula serves both searches, and hits keep reporting their
tier and phrase flag for the federated merge. **PostgreSQL:** the PostgreSQL
session index scores with its built-in `ts_rank_cd`, with the same class
weights, not with a re-implementation of BM25. The two backends therefore
agree on which sessions a search finds, but not necessarily on their order
or scores, and the parity test (`tests/sds3_session_index_features.rs`)
compares hit sets only (see
[issues/2026-12-01-history-search-scores-differ-between-sqlite-and-postgresql-because-bm25-ranks-over-different-candidate-sets.org](../issues/2026-12-01-history-search-scores-differ-between-sqlite-and-postgresql-because-bm25-ranks-over-different-candidate-sets.org)).
**The PostgreSQL chat store** (`PgContentStore`) has no index of its own.
It applies the one rule in memory, over an FTS5 index of the records it
already reads, so chat search orders the same on both backends and FHA-M3's
conformance test stays as it is. A persistent PostgreSQL index for it waits
for FSA12's per-tenant design. _Approved 2026-12-05 by ZK (class weights;
ts_rank_cd on PostgreSQL with hit-set parity)._

---

## 1. Executive Summary & Goals

Agent Harbor unifies **coding sessions** (`.ahr` terminal/event recordings and supervised task executions) and **chat sessions** (human interactive chats across WebUI/Slint/TUI/CLI, historical web conversations backfilled from authenticated `chatgpt`, `claude`, `gemini`, and `grok` browser profiles, and agent-initiated `ah ask` consultations) into a **single Unified Encrypted Session & Chat History Index**:

1. **Coding Sessions (`session_kind = "coding"`):**
   - Supervised Agent Harbor coding tasks and `.ahr` session recordings (`events.ahr` / `recording.ahr`).
   - `.ahr` files are already Brotli-compressed block streams (`AHRC` magic) and are additionally **sealed at rest in an `AHRE` v1 key-committing AEAD envelope** under a domain-separated subkey (`K_ahr` → per-session `K_ahr_dek`), with transparent read-path passthrough for legacy unencrypted `AHRC` files.
   - Normalized prompts, assistant turns, and command/event summaries extracted from coding sessions are indexed into the exact same encrypted `chat_sessions` + `chat_blind_index` tables with `session_kind = "coding"`.
   - ✓ Every recorded session of a server, live or imported from a native store ([`Fleet-Session-Archive.md`](./Fleet-Session-Archive.md) §4, FSA5), has one coding-session entry here: its whole `events.ahr`, tool calls and bounded tool output included, rebuilt when its upload is finalized, extended when a live session's recording is appended, and brought up to date before a search. FSA5 gave `chat_sessions` and `chat_blind_index` a tenant column (`org_id`) and `chat_sessions` the recording sequence an entry covers (`index_source_seq`), and created the three tables the index uses by migration `20261028000100_chat_history_session_index` in both database dialects; each session is indexed under its tenant and searched only by it (`GET /api/v1/search/sessions`). The session index's entries, ranking and bounds are specified there.
2. **Human-facing interactive chat surfaces (`session_kind = "chat"`, `origin_kind = "human"`):**
   - Native Slint UI (`ah-slint-ui` / desktop launcher chat window)
   - Terminal UI dashboard (`ah-tui`)
   - WebUI (`web-ui`)
   - Direct CLI (`ah ask` invoked outside `IN_AGENT_SHELL`)
   - Historical web conversations synced from the user's authenticated browser profiles (recording both the browser `profile_name` and `account_email` when multiple accounts exist per provider)
3. **Agent-initiated consultations (`session_kind = "chat"`, `origin_kind = "agent_ask"`):**
   - Sub-queries executed via `ah ask` _inside_ an active Agent Harbor session (`IN_AGENT_SHELL=1`)

Unlike ephemeral temp-file logs, users expect both their coding and chat history to be **persistently stored, fast to search (sub-50ms interactive typeahead across `All`, `Coding`, or `Chat`), compact on disk, and encrypted at rest** so that an attacker or rogue process reading `~/.local/share/agent-harbor/` (or SQLite WAL/SHM files) cannot harvest raw conversation transcripts, `.ahr` recordings, or search terms without access to the user's unlocked OS Keychain (or, on Linux only, a `0600` key file when configured or when no Secret Service exists).

At the same time, Agent Harbor strictly separates **coding sessions**, **human-typed chat conversations**, and **agent-performed `ah ask` consultations**:

- Every indexed session carries `session_kind: SessionKind` (`Coding` vs `Chat`), enabling instant filtering via `SessionKindFilter` (`All`, `Coding`, `Chat`) in the WebUI, Slint UI, TUI, and CLI.
- **Flag renamed (operator decision, 2026-11-04).** `ah ask --incognito` is now `ah ask --private`, so it no longer clashes with the session launch flag `--incognito` of [Fleet-Monitoring.md](Fleet-Monitoring.md); the old spelling and `--no-incognito` are retired. The code still ships the old spelling (`AskArgs` in `crates/ah-cli/src/ask.rs`, with the `incognito` field, `resolve_incognito_with_env` and the `incognito` column), so the rename is a pending code change. No spec promises compatibility, so no alias is specified.
- When an agent runs `ah ask` inside `IN_AGENT_SHELL`, `AskArgs::resolve_incognito_with_env` (`crates/ah-cli/src/ask.rs`) defaults to `--private=true` so the query runs in an ephemeral/temporary provider session and does not pollute the user's web chat sidebar; its full transcript is already captured in the enclosing agent session's `.ahr` recording (`events.ahr`).
- Even when an agent explicitly overrides `--private=no` inside `IN_AGENT_SHELL`, that conversation is tagged with `origin = "agent_ask"` (`in_agent_shell = true`) so default human-facing chat history views and background backfill never conflate autonomous agent tool calls with human conversations.

---

## 2. Threat Model & Keychain Key Hierarchy

### 2.1 Threat Model

| Threat / Adversary                                                                                                                                                                              | Defended?     | Mechanism                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Offline disk / backup compromise** (stolen laptop disk, Time Machine backup, cloud backup of `~/.local/share/agent-harbor/*.db` or `recordings/*.ahr`, leftover SQLite `-wal` / `-shm` pages) | **Yes**       | Every conversation title, snippet, turn payload, and FTS segment snapshot is `zstd`-compressed and sealed with key-committing AEAD (`AES-256-GCM` or `XChaCha20-Poly1305`), and `.ahr` Brotli archives are sealed in an `AHRE` v1 AEAD envelope using keys derived from a 256-bit Master Key.                                                                                                                                                                                |
| **Plaintext leakage via SQLite FTS5 tables** (standard SQLite `USING fts5(...)` writes unencrypted inverted token lists to disk)                                                                | **Yes**       | Unencrypted SQLite `fts5` tables are **prohibited** for chat and coding payloads. On-disk token filtering uses an **HMAC-SHA-256 blind index** keyed with an HKDF subkey (`K_idx`), and full BM25/phrase ranking uses encrypted segment snapshots decrypted only in daemon RAM.                                                                                                                                                                                              |
| **Cross-row ciphertext swapping / tampering** (attacker swaps encrypted blobs between session rows or modifies `origin` / `session_kind` metadata in SQLite)                                    | **Yes**       | Every AEAD seal binds canonical metadata (`session_id`, `origin`, `session_kind`, `provider`, `schema_version`) into the AEAD Additional Authenticated Data (AAD, §3.1) and derives a per-session DEK via HKDF salted with `session_id`.                                                                                                                                                                                                                                     |
| **Multi-key / invisible salamander attacks**                                                                                                                                                    | **Yes**       | Reuses `ah_vault_crypto::aead::{seal, open}`, which prepends a 32-byte HKDF key-commitment tag (`INFO_COMMIT = "AH/vault/commit/v1"`) verified in constant time before AEAD decryption.                                                                                                                                                                                                                                                                                      |
| **Compromised post-unlock process memory scraping**                                                                                                                                             | **Mitigated** | Master keys, subkeys, and per-session DEKs are wrapped in `ah_vault_crypto::SymmetricKey` (`Zeroize` + `ZeroizeOnDrop`), wiping key bytes immediately on drop or daemon lock.                                                                                                                                                                                                                                                                                                |
| **Frequency / co-occurrence analysis on the blind index** (attacker with full read access to the SQLite file observes how many conversations share an opaque 128-bit blind token)               | **Bounded**   | Tokens are keyed HMAC-SHA-256 (never unkeyed SHA-256), stop-words are stripped, per-session token sets are deduplicated (hiding within-document term frequency), and secrets are excluded from blind-index tokenization: `sk-…`, `sk-ant-…`, `xai-…` keys, JWTs and PEM blocks are blanked from the text before it is split (`ah_domain_types::secret_patterns`, shared with response masking), and remaining hex/base64 blobs and prefixed tokens are dropped word by word. |

### 2.2 Keychain Integration, Key Storage & Key Hierarchy

The key hierarchy builds directly on `ah-vault` (`crates/ah-vault/src/unlock.rs`) and `ah-vault-crypto` (`crates/ah-vault-crypto/src/{aead.rs,hkdf_util.rs,key.rs}`):

```mermaid
flowchart TD
    KC["OS credential store ('agent-harbor.chat-history' / 'master-key-v1')<br/>(Linux only: 0600 key file when configured or without a Secret Service)"]
    MK["ChatHistoryMasterKey (M_chat)<br/>256-bit random secret in SymmetricKey"]
    KA["Payload Subkey (K_aead)<br/>HKDF-SHA256(ikm=M_chat, salt=db_salt, info='AH/chat-history/payload-aead/v1')"]
    KI["Blind-Index Subkey (K_idx)<br/>HKDF-SHA256(ikm=M_chat, salt=db_salt, info='AH/chat-history/blind-index/v1')"]
    KF["FTS Snapshot Subkey (K_fts)<br/>HKDF-SHA256(ikm=M_chat, salt=db_salt, info='AH/chat-history/fts-snapshot/v1')"]
    KAhr["AHR Archive Subkey (K_ahr)<br/>HKDF-SHA256(ikm=M_chat, salt=db_salt, info='AH/chat-history/ahr-archive/v1')"]
    KCv["Per-Session Payload DEK (K_conv)<br/>HKDF-SHA256(ikm=K_aead, salt=session_id, info='AH/chat-history/conv-dek/v1')"]
    KAd["Per-Session .ahr DEK (K_ahr_dek)<br/>HKDF-SHA256(ikm=K_ahr, salt=session_id, info='AH/chat-history/ahr-dek/v1')"]

    KC -->|"load_or_provision_keychain_master_key()"| MK
    MK --> KA
    MK --> KI
    MK --> KF
    MK --> KAhr
    KA --> KCv
    KAhr --> KAd
```

1. **OS credential store (`M_chat`):**
   - Stored via `keyring_core` under (`agent-harbor.chat-history`, `master-key-v1`): the macOS login Keychain (`apple-native-keyring-store`), the Windows Credential Manager (`windows-native-keyring-store`), the Secret Service on Linux (`dbus-secret-service-keyring-store`), and `keyring_core::mock::Store` in tests.
   - Loaded by `ChatHistoryMasterKeyLoader` (`crates/ah-local-db/src/chat_history_keys.rs`) under the policy in [Key storage](#key-storage) below. `load_or_provision_keychain_master_key(service, account, storage)` is its production configuration.
   - Held in memory strictly inside `SymmetricKey` (`Zeroize` + `ZeroizeOnDrop`).

#### Key storage

Delivered by SDS1. `[history] key-storage` selects `"os-store"` (default) or
`"file"` ([Configuration](#key-storage-configuration)).

- **The OS store is always consulted first**, on every platform and for both
  settings. A key it holds is returned as is.
- **macOS and Windows keep the key in the OS store only.** No key file is ever
  written there. A key file left by an earlier version (the old `0600`
  "mirror" at `<state dir>/chat-history.master.key` or
  `$AH_CHAT_HISTORY_KEY_FILE`) is imported into an empty store, read back to
  confirm it was stored, and then deleted. When the store already holds a key
  the store's key is used, and the file is deleted only when it holds that
  same key. A file that holds a different key is kept and the load warns
  that two keys exist: the file may be the only key of a restored state
  directory, so only the operator removes it. `key-storage =
"file"` is ignored there with a warning.
- **Linux** uses the `0600` key file only when `key-storage = "file"` is
  configured or when no Secret Service exists (connecting to it fails), and
  logs a warning that any process running as the user can read the file. A
  Secret Service that exists but fails (locked, access denied) is not
  replaced by a new file key, because it may hold the real key and a second
  key would split the history; the error names `key-storage = "file"` as the
  remedy. With the default `"os-store"` a key file left by an earlier version
  is migrated as on macOS and Windows (imported into an empty Secret Service,
  confirmed, deleted). It is still read while the Secret Service fails, and it
  is deleted the next time the Secret Service confirms it holds the file's
  key; a file holding another key is kept, as on macOS and Windows.
- **Key files are created atomically and owner-only**
  (`crates/ah-local-db/src/secret_file.rs`): created under a temporary name
  with `O_CREAT | O_EXCL` and mode `0600` passed to `open(2)`, the mode set
  explicitly and verified (creation fails when it cannot be), the content
  written and `fsync`ed, and the final name created with `link(2)`, which never
  replaces an existing key (a concurrent loser reads the winner's key). An
  existing key file found with wider permissions is tightened on read. The
  sandbox-job capability key (`sandbox-capability.key`) uses the same
  function.
- **No fallback key.** When no key can be loaded the error is
  `ChatHistoryError::KeyUnavailable`, and every `/api/v1/chat-history/*`
  endpoint answers `503` with problem type `…/errors/history-unavailable` and
  the reason (§7.1). Nothing is opened, read or sealed in that state.
- Sandboxed sessions cannot read the key file or the databases: they are in
  the sensitive-data path set every sandbox profile hides
  ([Sensitive-Data-Sources.md](./Sensitive-Data-Sources.md#session-availability-three-conditions-all-required)).

##### Keys in tests

Added by SDS3 (2026-11-17). No test reads or creates the real OS-store entry
of the chat-history master key (`agent-harbor.chat-history` /
`master-key-v1`) or of the daemon key (`agent-harbor.daemon-db` /
`daemon-key-v1`). Every production loader is built by
`ChatHistoryMasterKeyLoader::new` (the daemon's, the CLI's, the daemon-key
loader, and those of servers a test starts in its own process), which applies
the process's test custody (`TestKeyCustody`):

- **Injected keys.** A test harness sets `AH_TEST_INJECTED_KEYS_DIR` to an
  absolute directory. Each entry's key is then the file
  `<service>.<account>.key` in that directory (any other character than ASCII
  letters, digits, `.`, `-` and `_` replaced by `_`), read as a key file is
  read, and created owner-only and atomically on first use like every key
  file. No OS store and no other key file is consulted. A value that is not
  an absolute path fails every load; it never falls back to the OS store.
  The shared daemon harness (`tests/common/private_daemon.rs`) gives every
  namespace one, and the variable reaches every process a test starts with
  that environment, the daemon it auto-starts included.
- **A test run without injected keys** (the process inherits cargo-nextest's
  `NEXTEST_RUN_ID` or `scripts/run-test-suite.sh`'s `AH_TEST_SUITE_RUN_ID`)
  treats the process-default OS store as absent: on Linux the loader uses
  its key file, as on a host without a Secret Service; on macOS and Windows
  the key is unavailable. A harness that gave the process a private store (a
  login Keychain in the test's own `HOME`, a Secret Service on a private bus)
  sets `AH_TEST_ISOLATED_OS_STORE=1` to use it. A loader given an explicit
  store (`with_store`, the `keyring_core` mock in unit tests) uses that store.
- **Only debug builds read these variables**, as the proxy CA's
  `AH_TEST_PROXY_CA_KEY_IN_FILE`
  ([Remote-LLM-Proxy-Trust.md](./Remote-LLM-Proxy-Trust.md)): they are read
  under `debug_assertions` only, so no setting of a shipped (release) install
  can move its keys out of the OS store, and outside a test run a debug build
  (a developer's daemon) keeps the production policy.

`crates/ah-local-db/tests/sds3_test_key_custody_guard.rs` is the guard: it
points the process-default store at the `keyring_core` mock, runs the
production constructors with injected keys and in a test run without them,
checks that the mock never received either production entry, and then, as
its control, declares the store private and sees the same loader use it.

##### Key storage configuration

```toml
[history]
key-storage = "file"   # "os-store" (default) or "file"; "file" is honoured on Linux only
```

The daemon reads it at startup (`ServerConfig::chat_history_key_storage`), and
the `ah chat-history` commands read it on each run.

##### Keystore prompts and updates

Recorded in
[issues/2026-10-22-a-keychain-prompt-after-an-update-blocks-the-chat-history-key-loader-indefinitely.org](../issues/2026-10-22-a-keychain-prompt-after-an-update-blocks-the-chat-history-key-loader-indefinitely.org).

**Why an update prompts.** On macOS the key is a generic password in the
login Keychain, written through the legacy file-keychain API
(`apple-native-keyring-store`'s `keychain` store; the Data Protection keychain
needs a provisioning profile that no ad-hoc-signed binary has). The item's
access list trusts the application that created it, recorded by its
designated requirement. A Developer ID build's requirement names its team, so
every later release matches and is not asked. An ad-hoc-signed build (every
Nix build: the standalone `ah` and the app's bundled daemon) has no team, and
its designated requirement is its cdhash. Every rebuild, and so every pin
bump, is a new application to the Keychain, whatever its path, and macOS asks
the user again. The item is also kept in the partition of the binary that
created it (`cdhash:<cdhash>` for an ad-hoc build), which only a read that
may show a dialog can extend; the analysis, with its sources, is in
[Remote-LLM-Proxy-Trust.md § Keychain access after an upgrade](Remote-LLM-Proxy-Trust.md#keychain-access-after-an-upgrade)
(decision Q108).

**No wait is unbounded.** `ChatHistoryMasterKeyLoader` calls the store on a
worker thread (`ah_vault::keystore_prompt::PendingKeystoreCall`) and waits a
bounded time. The caller decides whether the store may ask the user:

| Caller                                                    | May the store ask?                                                                 | Bound       |
| --------------------------------------------------------- | ---------------------------------------------------------------------------------- | ----------- |
| `ah` command whose standard input and error are terminals | Yes: a person typed the command and can answer the dialog                          | 120 seconds |
| Any other `ah` command                                    | No: scripts, pipelines, schedulers, agents' tool calls, GUI-spawned commands       | 10 seconds  |
| The daemon (`ah-rest-server`)                             | Yes: it runs in the user's login session and serves the GUI, whose user can answer | 120 seconds |

- When the store may not ask, the loader turns the Keychain's user interface
  off for the call (`SecKeychainSetUserInteractionAllowed(false)`, reference
  counted so that concurrent calls do not turn it back on early). No dialog
  can then appear for that read. With the switch off, the legacy keychain
  sends the read with null item credentials instead of the "prompt"
  credentials (`Globals::itemCredentials` in Apple's
  [`libsecurity_keychain`](https://github.com/apple-oss-distributions/Security/blob/main/OSX/libsecurity_keychain/lib/Globals.cpp),
  reached from `SecKeychainFindGenericPassword` through
  `ItemImpl::getContent`). `securityd` asks `SecurityAgent` only while it
  validates the access list's keychain-prompt subject against a prompt
  sample
  ([`KeychainPromptAclSubject::validate`](https://github.com/apple-oss-distributions/securityd/blob/main/src/acl_keychain.cpp)).
  Without the sample the access list does not match and the read fails at
  once with `errSecAuthFailed` (-25293). That status is therefore the
  ordinary answer to an unapproved build that may not ask. It is not
  evidence that anybody chose "Deny", and no dialog was queued.
  `errSecInteractionNotAllowed` (-25308) is the answer of a session without a
  window server (SSH) and of a locked keychain, which would otherwise ask for
  the login password. The 10-second bound covers a store that waits anyway,
  such as a locked Secret Service collection or a `securityd` that does not
  answer.
- A refusal (`errSecInteractionNotAllowed`, `errSecAuthFailed`,
  `errSecUserCanceled`) is reported as `KeyUnavailable`. The message names the
  entry and the remedy: run `ah chat-history status` in a terminal and choose
  "Always Allow". It is never treated as a missing key: no new key is
  provisioned and no key file is used, because either would split the history.
- The message says "denied" only on evidence that a person refused: an
  `errSecAuthFailed` or `errSecUserCanceled` that follows a dialog the caller
  let the store show (`KeystoreRefusal::is_explicit_denial`). For a caller
  that may not ask, every refusal is reported as "did not grant this build of
  ah access … no one has approved this build yet, the keychain is locked, or
  the request was refused … so no dialog was shown". For a caller that may ask
  but gets `errSecInteractionNotAllowed`, the message says the Keychain could
  not ask in this session or is locked. A timeout never says "denied" either.
- `EncryptedChatHistoryStore::open_default_daemon` loads the key before it
  opens the daemon database. Opening the database can wait on other
  processes: the migration lock, SQLite's 60-second busy timeout while the
  daemon writes, and the first-open migrations of a new build. A caller whose
  key is not released learns it within the key loader's bound, not after
  those waits. Both steps log their duration at debug level
  (`ah --log-level debug chat-history status`).
- The store call runs on a plain detached thread, not on the async runtime's
  blocking pool. `ah` drops its tokio runtime before it exits, and that drop
  waits for every blocking task. Only the bounded wait runs on the pool, so
  neither the command nor its exit waits for a stuck Keychain call.
- A wait that reaches its bound is reported the same way. The store call
  keeps running, because a blocked Security-framework call cannot be
  cancelled. Later loads through the same loader wait on that call rather
  than raising a second dialog. The daemon's loader is shared by every
  request. An answer that arrives after the bound is handed to the next load.
  A finished call that failed is not reused, so the next load asks the store
  again.
- The daemon's history endpoints answer `503 history-unavailable` with that
  reason (§7.1) instead of holding the request.

**Field report: a refusal that took 51 seconds.** On a Mac with a desktop
session, the first non-interactive `ah chat-history status` of a newly
built, never-approved `ah` (standard input from `/dev/null`, standard error
a pipe) took 51 seconds. It reported the denial wording that this section
has since replaced. The next two identical runs took 0.1 seconds each. An
older `ah` had a Keychain dialog open at the time. Analysis:

- The refusal was `errSecAuthFailed` with no dialog, as described above.
  That accounts for the 0.1-second runs and for the wrong word "denied".
  Since no prompt sample reaches `securityd`, the read does not wait for
  `SecurityAgent`, so the other program's open dialog cannot hold it in a
  queue.
- The 51 seconds were not spent in the bounded key load. The loader's wait
  ends after 10 seconds whatever the store does. Had the read still been
  blocked then, the command would have reported "did not answer within 10
  seconds", not a refusal. The refusal message shows that the read finished,
  and finished with `errSecAuthFailed`. The time was spent outside the
  loader, and only on the first run of the new build. The candidates, in
  order of likelihood: the system's first-launch assessment of a new,
  large, ad-hoc-signed executable (a malware scan of the binary before it
  runs, unless the terminal has the "Developer Tools" permission), the
  database open (first-open migrations of a new build, the migration lock,
  or the busy timeout while the daemon writes), and process start-up before
  the command runs. The key-first order and the debug timings above
  separate these on the next occurrence. The re-check recipe is in the issue
  file.

**Decision: the item stays bound to the approved builds.** Six alternatives
were weighed against the goal of stopping the prompt at a pin bump:

1. _Route the CLI through the daemon_ (SDS8 for reads, SDS22 for key custody
   by the daemon). This removes the CLI's own prompt but not the update
   prompt: at a pin bump the daemon is rebuilt too, and it is just as new to
   the Keychain. It reduces the prompts to one per update, answered in the GUI
   session. It is the planned direction and is not implemented here; its
   reads arrive with SDS8.
2. _An access list that trusts any application_ (`SecAccessCreate` with a
   decrypt entry that has no trusted-application list). No prompt ever, but
   then any process of the user reads the key silently, for example with
   `security find-generic-password -w`. That is the exposure of the Linux key
   file, which SDS1 rules out on macOS, and it fails KC-AREQ1
   ([Sensitive-Store-Key-Custody.md](./Sensitive-Store-Key-Custody.md)).
   Rejected.
3. _A key file_, readable by every process of the user. Rejected for the same
   reason: macOS keeps the key in the OS store only.
4. _Trust carried over from the previous build_, with the old daemon vouching
   for the new CLI. The old binary cannot know the new one's cdhash, and
   trusting a `/nix/store` location admits any code that a local user adds
   there (the reasoning in
   [Sensitive-Data-Sources.md § Same-build CLI](./Sensitive-Data-Sources.md#daemon-authentication-as-implemented-sds5)).
   Rejected.
5. _A stable signing identity._ A Developer ID build with the hardened
   runtime, whose designated requirement names the team, is the only identity
   that survives an update and still makes every other binary prompt. Release
   builds already have it. A Nix build cannot, because no signing key is
   available to a sandboxed build
   ([Packaging.md § Same-build CLI](./Packaging.md#same-build-cli)).
   Amended by the operator's decision of 2026-11-21
   ([Packaging.md PKG-AREQ7](./Packaging.md#pkg-areq7-the-fleets-pinned-macos-app-is-developer-id-signed-and-notarized-in-ci-then-moves-to-electron-44-statusapproved)):
   the fleet's pinned app is signed with the team's Developer ID and
   notarized in CI after its Nix build, and fleet Macs install that signed
   copy. The fleet's app, its bundled CLI and its daemon then carry the
   team's identity, so this option applies to them: their Keychain approval
   survives a pin bump, and they have the hardened runtime. ☐ Not
   implemented yet; until it is, the fleet's app is ad-hoc signed and asks at
   each update as below. The decision names the app only: the fleet's
   standalone `ah` stays ad-hoc signed unless the same CI step signs it, and
   keeps asking once per update.
   Amended by the operator's decision of 2026-11-22
   ([Packaging.md PKG-AREQ9](./Packaging.md#pkg-areq9-a-dispatched-workflow-in-this-repository-signs-a-pinned-revisions-app-and-standalone-ah-and-publishes-them-to-the-fleet-store-statusapproved)):
   the same CI step also signs and notarizes the fleet's standalone `ah` with
   the team's Developer ID and the hardened runtime, under the fixed
   identifier `com.agentharbor.ah`, and fleet Macs install that signed copy
   next to the app. Option 5 therefore applies to the fleet's standalone
   `ah` too, and it stops asking at each update. ☐ Not implemented; until
   then it asks as above.
6. _A local signing identity applied outside the Nix build._ An install or
   activation step (home-manager, nix-darwin, the app installer) creates a
   self-signed code-signing certificate once, keeps its private key in the
   user's login Keychain, and re-signs a copy of each new build with it. The
   copy cannot stay in the read-only store, so it lives outside `/nix/store`.
   Its designated requirement then names the certificate
   (`certificate leaf = H"…"`), which stays the same across updates, so the
   history item would not prompt again. It was weighed against the threat model and not adopted:
   - The signing key becomes the thing to protect. The activation step can
     run unattended at every update only if `codesign` may use the key
     without asking. Then any same-user process can sign its own binary with
     the identity and read the history key silently, which fails KC-AREQ1.
     If `codesign` must ask each time, the prompt moves to activation time
     rather than going away, and a user who chooses "Always Allow" for
     `/usr/bin/codesign` (a stable system binary) opens the same hole for
     good.
   - The cdhash changes when the copy is re-signed, so the same-build CLI
     record that the app computes at build time
     ([Packaging.md § Same-build CLI](./Packaging.md#same-build-cli)) no
     longer matches. The record, and the daemon's check of it, would have to
     move to the activation step too.
   - What it would gain is real: a real identity can carry the hardened
     runtime, which closes the `DYLD_INSERT_LIBRARIES` weakness described
     below. That gain needs library validation to be relaxed for the
     ad-hoc-signed `/nix/store` libraries the binary loads.

   It stays an option for a later milestone, acceptable only with a signing
   key that cannot be used without a confirmation the user sees on every use
   (for example a hardware token that needs a touch or a PIN for each
   signature, so `codesign` cannot be pre-approved), and only once the
   same-build CLI record is produced by the same step.
   For the fleet's app, option 5 replaces it (decision of 2026-11-21): the
   signing happens in CI, whose signing key and notarization credentials are
   CI secrets that no host holds ("Do not put them on any host"), so no
   same-user process on a fleet Mac can use the key, and the same-build CLI
   record is produced by the CI signing step. Since 2026-11-22 that step
   also signs the fleet's standalone `ah`, and it writes the record from the
   signed `ah`.

So an ad-hoc-signed install asks once per update for each of its binaries
that reads the key: the standalone `ah` and the app's daemon. That cost is
accepted, in exchange for keeping other same-user binaries behind a visible
prompt. What this section changes is that the prompt never blocks a caller
indefinitely, and that a caller that cannot ask fails at once with the
remedy. An ad-hoc pair also has a known weakness that the access list does
not cover: neither binary has the hardened runtime, so a same-user process
can inject code into either one (`DYLD_INSERT_LIBRARIES`) and run under an
approved identity
([Sensitive-Data-Sources.md § Same-build CLI](./Sensitive-Data-Sources.md#daemon-authentication-as-implemented-sds5)).

2. **Database-Instance Salt (`db_salt`):**
   - A 32-byte random salt generated once when the SQLite chat history tables are initialized and stored in `chat_history_meta (key = 'db_salt')`.

3. **Domain-Separated HKDF-SHA-256 Subkeys (`ah_vault_crypto::hkdf_util::hkdf_sha256`):**
   - **Payload Root Subkey (`K_aead`):**
     `K_aead = HKDF-SHA256(salt = db_salt, ikm = M_chat, info = "AH/chat-history/payload-aead/v1")`
   - **Per-Session Data Encryption Key (`K_conv`):**
     `K_conv = HKDF-SHA256(salt = session_id_bytes, ikm = K_aead, info = "AH/chat-history/conv-dek/v1")`
   - **Blind-Index HMAC Subkey (`K_idx`):**
     `K_idx = HKDF-SHA256(salt = db_salt, ikm = M_chat, info = "AH/chat-history/blind-index/v1")`
   - **Encrypted FTS/BM25 Snapshot Subkey (`K_fts`):**
     `K_fts = HKDF-SHA256(salt = db_salt, ikm = M_chat, info = "AH/chat-history/fts-snapshot/v1")`
   - **`.ahr` Recording Archive Root Subkey (`K_ahr`) & Per-Session `.ahr` DEK (`K_ahr_dek`):**
     `K_ahr = HKDF-SHA256(salt = db_salt, ikm = M_chat, info = "AH/chat-history/ahr-archive/v1")`
     `K_ahr_dek = HKDF-SHA256(salt = session_id_bytes, ikm = K_ahr, info = "AH/chat-history/ahr-dek/v1")`

---

## 3. On-Disk Schema, Compression-before-Encryption & `.ahr` Encryption at Rest

### 3.1 Compression-before-Encryption Envelope (`AHZ1` + `AV\x01`) for Session Payloads

Because encrypted ciphertext has maximum entropy and cannot be compressed _after_ encryption, every chat or coding session transcript payload in SQLite MUST be **compressed first with `zstd`, then encrypted with key-committing AEAD**:

```
Plaintext JSON (ChatConversationPayload)
  │
  ▼  1. Serialize UTF-8 JSON bytes (P, length L_raw <= MAX_UNCOMPRESSED_BYTES)
  │
  ▼  2. Compress with zstd (default level 3) -> C_zstd
  │     Prepend 8-byte inner framing header:
  │     ┌──────────────┬────────────────────────┬──────────────────────┐
  │     │ magic: "AHZ1"│ uncompressed_len: u32le│ zstd_frame: [u8; ..] │
  │     │   (4 bytes)  │       (4 bytes)        │                      │
  │     └──────────────┴────────────────────────┴──────────────────────┘
  │
  ▼  3. Seal with ah_vault_crypto::aead::seal(alg, &K_conv, inner_frame, aad)
  │     - alg: AeadAlg::Aes256Gcm (0x02) or AeadAlg::XChaCha20Poly1305 (0x01)
  │     - aad: "AH/chat-history/blob/v2|{session_id}|{origin_kind}|{session_kind}|{provider}|{schema_version}"
  │
  ▼  4. Resulting on-disk blob (`AV\x01` + alg + nonce + 32B key-commit + ciphertext + 16B Poly1305/GCM tag)
```

The AAD binds `session_kind`, so a row whose `session_kind` column was changed
without the key fails authentication when its summary or payload is opened. The
summary (`encrypted_summary_blob`) is sealed with the same AAD under its own
role in place of `blob`. A row sealed under `v1` is opened with the `v1` AAD
and re-sealed under `v2` on its next write.
☐ Not implemented: [the AAD does not bind `session_kind`](../issues/2026-11-30-the-chat-history-threat-model-says-the-aad-defends-session-kind-tampering-but-the-aad-does-not-bind-session-kind.org).

**Decompression Bomb Defense:**
On `decrypt_and_decompress_payload`:

1. `ah_vault_crypto::aead::open(&K_conv, sealed_blob, aad)` verifies the key-commitment tag and AEAD authentication tag over the header + AAD before emitting a single byte of inner plaintext.
2. The inner `AHZ1` magic and `uncompressed_len: u32` are validated against `MAX_UNCOMPRESSED_PAYLOAD_BYTES` (default `64 MiB`), and `zstd::bulk::decompress` is bounded to that exact capacity so a malformed frame can never allocate unbounded memory.

### 3.2 `.ahr` Recording Archive Encryption at Rest (`AHRE` v1 Envelope)

Agent Harbor session recordings (`events.ahr`, `recording.ahr`, `<session_id>.ahr`; see [`ah-agent-record.md`](./ah-agent-record.md)) are already compressed on the fly using Brotli into `AHRC` (`0x43524841`) blocks. To protect `.ahr` archives at rest without re-compressing them:

1. **Encryption (`encrypt_ahr_archive` / `EncryptedChatHistoryStore::encrypt_session_ahr`):**
   - Takes the raw Brotli-compressed `.ahr` stream (`raw_ahr_bytes`), seals it with `ah_vault_crypto::aead::seal(alg, &K_ahr_dek, raw_ahr_bytes, aad)` where `aad = "AH/chat-history/ahr-v1|{session_id}"`, and prepends the 5-byte `AHRE\x01` envelope header:
     ```
     ┌──────────────┬────────────┬─────────────────────────────────────────────────────────┐
     │ magic: "AHRE"│ version: 1 │ AV\x01 key-committing AEAD blob over Brotli AHRC stream │
     │   (4 bytes)  │  (1 byte)  │                                                         │
     └──────────────┴────────────┴─────────────────────────────────────────────────────────┘
     ```
2. **Decryption & Legacy Passthrough (`decrypt_ahr_archive_or_passthrough` / `EncryptedChatHistoryStore::decrypt_session_ahr_or_passthrough`):**
   - Inspects the first 4 bytes of the `.ahr` file:
     - If `magic == "AHRE"`, verifies `version == 1` and opens the inner `AV\x01` ciphertext with `K_ahr_dek` and `aad = "AH/chat-history/ahr-v1|{session_id}"`, returning the original `AHRC` Brotli block stream.
     - If `magic == "AHRC"` (or an empty stream), transparently returns the bytes as-is so legacy unencrypted `.ahr` recordings continue to replay without migration friction.

### 3.3 SQLite Relational Schema (Unified Coding + Chat Store)

All tables live in the local SQLite database (`ah-local-db`), using non-sensitive routing columns (`session_kind`, `provider`, `profile_name`, `account_email`, `origin_kind`, `task_id`) for fast filtering while keeping all titles, prompts, responses, and turn metadata inside `zstd`+AEAD blobs:

```sql
-- Per-database cryptographic salt and schema metadata (no secrets stored here).
CREATE TABLE IF NOT EXISTS chat_history_meta (
    key         TEXT PRIMARY KEY NOT NULL,
    value_blob  BLOB NOT NULL,
    updated_at  TEXT NOT NULL
);

-- Unified encrypted coding & chat session catalog.
-- Note: `encrypted_summary_blob` holds the zstd+AEAD-sealed `ChatSessionSummary`
-- (title, preview snippet, model name, tags, extra_metadata). Plaintext titles/prompts
-- NEVER appear in SQLite columns.
CREATE TABLE IF NOT EXISTS chat_sessions (
    session_id               TEXT PRIMARY KEY NOT NULL,
    session_kind             TEXT NOT NULL DEFAULT 'chat', -- 'chat' | 'coding'
    provider                 TEXT NOT NULL,              -- 'chatgpt' | 'claude' | 'gemini' | 'grok' | 'local' | agent name
    profile_name             TEXT NOT NULL DEFAULT 'default',
    account_email            TEXT,                       -- Optional authenticated account email/handle for multi-account disambiguation
    provider_conversation_id TEXT,                       -- e.g. ChatGPT '/c/<id>' or Claude '/chat/<id>'
    origin_kind              TEXT NOT NULL,              -- 'human' | 'agent_ask'
    surface                  TEXT NOT NULL,              -- 'slint-ui' | 'tui' | 'webui' | 'cli' | 'backfill' | 'agent-shell'
    in_agent_shell           INTEGER NOT NULL DEFAULT 0, -- 0 or 1
    incognito                INTEGER NOT NULL DEFAULT 0, -- 0 or 1
    task_id                  TEXT,                       -- Associated Agent Harbor task ID when session_kind = 'coding'
    ahr_session_id           TEXT,                       -- Enclosing Agent Harbor session ID
    ahr_path                 TEXT,                       -- Optional path to .ahr recording file
    turn_count               INTEGER NOT NULL DEFAULT 0,
    uncompressed_bytes       INTEGER NOT NULL DEFAULT 0,
    compressed_bytes         INTEGER NOT NULL DEFAULT 0,
    aead_alg                 TEXT NOT NULL DEFAULT 'aes-256-gcm', -- 'aes-256-gcm' | 'xchacha20-poly1305'
    schema_version           INTEGER NOT NULL DEFAULT 1,
    created_at               TEXT NOT NULL,              -- RFC3339 UTC
    updated_at               TEXT NOT NULL,              -- RFC3339 UTC
    last_synced_at           TEXT,                       -- RFC3339 UTC (for backfilled/synced threads)
    content_hash             BLOB NOT NULL,              -- 32-byte keyed HMAC digest of canonical payload for change detection
    encrypted_summary_blob   BLOB NOT NULL,              -- zstd + AEAD sealed ChatSessionSummary (title, snippet, model)
    encrypted_payload_blob   BLOB NOT NULL,              -- zstd + AEAD sealed ChatConversationPayload (all turns & attachments metadata)
    encrypted_source_blob    BLOB,                       -- zstd + AEAD sealed ChatSourceCapture (the provider's raw payload), §3.4
    source_uncompressed_bytes INTEGER,                   -- size of the serialized ChatSourceCapture
    source_compressed_bytes  INTEGER                     -- size of encrypted_source_blob
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_chat_sessions_provider_conv
    ON chat_sessions (provider, profile_name, provider_conversation_id)
    WHERE provider_conversation_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_chat_sessions_origin_updated
    ON chat_sessions (origin_kind, updated_at DESC);

-- HBR8 (Chat-History-Sync-State.md §4.1 and §4.2): `account_key`
-- ('id:<provider account id>') is appended to chat_sessions by an
-- ALTER TABLE guard, `account_email` becomes the account's label,
-- idx_chat_sessions_provider_conv above is removed, and
-- idx_chat_sessions_account_conv indexes
-- (provider, account_key, provider_conversation_id), not unique.

CREATE INDEX IF NOT EXISTS idx_chat_sessions_kind_updated
    ON chat_sessions (session_kind, updated_at DESC);

CREATE INDEX IF NOT EXISTS idx_chat_sessions_provider_updated
    ON chat_sessions (provider, profile_name, updated_at DESC);

-- HMAC-SHA-256 Blind Index for O(1) cold-start candidate filtering over encrypted coding & chat sessions.
-- `token_hmac` is the 16-byte (128-bit) truncated HMAC-SHA-256(K_idx, domain_prefix || normalized_token).
-- Stored as a deduplicated (token_hmac, session_id) pair so within-conversation term frequency is not leaked.
CREATE TABLE IF NOT EXISTS chat_blind_index (
    token_hmac   BLOB NOT NULL,    -- 16-byte truncated HMAC-SHA-256 under K_idx
    token_kind   INTEGER NOT NULL, -- 1 = whole normalized word, 2 = character trigram, 3 = title word
    session_id   TEXT NOT NULL REFERENCES chat_sessions(session_id) ON DELETE CASCADE,
    PRIMARY KEY (token_hmac, token_kind, session_id)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS idx_chat_blind_index_session
    ON chat_blind_index (session_id);

-- FSA5 (Fleet-Session-Archive.md §4): migration
-- 20261028000100_chat_history_session_index creates chat_history_meta,
-- chat_sessions and chat_blind_index in both dialects (on SQLite only when
-- they do not exist) and appends `org_id TEXT NOT NULL` (tenant zero by
-- default) to chat_sessions and chat_blind_index and `index_source_seq
-- INTEGER` (the recording sequence a recorded session's entry covers) to
-- chat_sessions, with idx_chat_sessions_org_updated (org_id, updated_at
-- DESC) and idx_chat_blind_index_org_token (org_id, token_kind, token_hmac,
-- session_id). ensure_schema appends the same columns to a store opened on
-- an unmigrated pool.

-- Encrypted in-memory BM25 / FTS segment snapshots for warm daemon startup.
CREATE TABLE IF NOT EXISTS chat_fts_snapshots (
    snapshot_id              TEXT PRIMARY KEY NOT NULL,
    covered_up_to_updated_at TEXT NOT NULL,
    session_count            INTEGER NOT NULL,
    encrypted_snapshot_blob  BLOB NOT NULL,
    created_at               TEXT NOT NULL
);

-- Email-client-style incremental background backfill watermarks per (provider, profile_name).
CREATE TABLE IF NOT EXISTS chat_backfill_cursors (
    provider                      TEXT NOT NULL,
    profile_name                  TEXT NOT NULL,
    high_watermark_conv_id        TEXT,          -- Most recent provider_conversation_id fully synced at head
    oldest_backfilled_conv_id     TEXT,          -- Deepest historical conversation ID reached during backfill
    backfill_complete             INTEGER NOT NULL DEFAULT 0, -- 1 once historical tail has been reached
    total_synced_conversations    INTEGER NOT NULL DEFAULT 0,
    consecutive_failures          INTEGER NOT NULL DEFAULT 0,
    last_error                    TEXT,
    last_sync_started_at          TEXT,
    last_sync_completed_at        TEXT,
    next_eligible_sync_at         TEXT,
    PRIMARY KEY (provider, profile_name)
);
```

### 3.4 Conversation Payload: Turns, Citations and Source Captures

<!-- cspell:ignore batchexecute Ziqc -->

`ChatConversationPayload` (sealed in `encrypted_payload_blob`) holds the
conversation `title`, `provider_url`, `model`, `extra_metadata` and its
`turns`. Each `ChatTurn` is:

| Field        | Type                 | Meaning                                                                  |
| ------------ | -------------------- | ------------------------------------------------------------------------ |
| `turn_index` | integer              | Position in the conversation, from 0                                     |
| `role`       | string               | `user`, `assistant`, `system` or `tool`                                  |
| `content`    | string               | The turn as GitHub-flavoured Markdown (see below)                        |
| `created_at` | string or null       | Provider time of the turn (RFC 3339)                                     |
| `model`      | string or null       | Model that produced an assistant turn, when the provider reports it      |
| `citations`  | array, may be absent | Sources the turn cites (below); omitted when empty and in older payloads |

Backfilled `content` follows one convention for every provider, so stored
turns read the same whatever their source:

- **Markdown is the provider's own.** ChatGPT, Claude, Grok and Gemini (via
  its `hNvQHb` read RPC) return their replies' Markdown source, which is
  stored as-is: paragraphs, lists, headings, GFM tables and fenced code with
  their language survive. When Gemini's RPC is unavailable, the rendered page
  is converted back to Markdown (never flattened with `textContent`).
- **User turns are verbatim.** The prompt is stored exactly as typed, line
  breaks included; a renderer should keep single line breaks in user turns.
- **Citations.** Each cited source is marked inline as `[n]` right after the
  text it supports: a Markdown link to the source (`[\[n\]](url)`) when it has
  a URL, escaped plain text (`\[n\]`) for an uploaded file. The turn closes
  with a `**Sources**` list (`n. [title](url)`, or `n. File: name`).
  Provider-private markers (ChatGPT's `U+E200…U+E201` and `【…】` forms,
  Grok's `<grok:render>` tags, Gemini's `[cite_start]`/`[cite: n]`) never reach
  stored content: each is replaced by its rendering or removed when it stands
  for nothing visible (ChatGPT's `hidden` references).
- **Links** keep their real targets: Google redirects (`google.com/url?q=`),
  Gemini's `google.com/search?q=<url>` wrappers and ChatGPT's
  `utm_source=chatgpt.com` parameter are removed.
- **Attachments, images, canvases, tools.** Uploaded files appear as an
  `*Attachment: name (type, size)*` line; images whose URLs are private or
  expiring as `*Image: name*` / `*Generated image: prompt*` placeholders;
  canvases and artifacts (ChatGPT canvas, Claude artifacts and created files,
  Gemini canvas) inline with their content; tool calls as one compact line
  per run (`*Tools: searched the web ("…"); ran code 3×*`, or a `*Tool calls:*`
  list for Claude). Model reasoning is not part of the stored turn.

`citations` carries the same sources as data, so a UI can render source
chips without parsing Markdown. Field names are camelCase in the stored
payload and in the REST API alike:

| Field       | Type             | Meaning                                                                 |
| ----------- | ---------------- | ----------------------------------------------------------------------- |
| `index`     | integer          | The `n` of the `[n]` markers in `content` (1-based, order of first use) |
| `url`       | string, optional | Source URL (redirect wrappers removed); absent for uploaded files       |
| `title`     | string, optional | Source title, or the uploaded file's name                               |
| `citedText` | string, optional | The span of the reply the source supports, when the provider says       |
| `kind`      | string, optional | `file` (uploaded file) or `post` (social post); absent for web pages    |

A source listed but not marked inline (Grok's search results not cited inline, a
ChatGPT sources footer) has an entry and a `**Sources**` line but no `[n]`
in the text. Gemini replies converted from the rendered page carry titles
only (the page's source chips show a site name, not a URL).

**Source captures.** Every conversation read through a provider JSON
endpoint also stores that endpoint's response verbatim as a
`ChatSourceCapture` (`provider`, `schema`, `capturedAt`, `body`), so a better
rendering can be re-derived later without downloading the conversation again:

| `schema`                              | `body`                                                                                           |
| ------------------------------------- | ------------------------------------------------------------------------------------------------ |
| `chatgpt.backend-api.conversation/v1` | `GET /backend-api/conversation/{id}` response                                                    |
| `claude.chat_conversations.tree/v1`   | `GET …/chat_conversations/{id}?tree=True&rendering_mode=messages&render_all_tools=true` response |
| `grok.app-chat.load-responses/v1`     | `{"responseNode": <response-node body>, "loadResponses": <load-responses body>}`                 |
| `gemini.batchexecute.hNvQHb/v1`       | `{"rpc": "hNvQHb", "pages": [<decoded page payload>, …]}`                                        |

The capture is sealed in its own column, `encrypted_source_blob`, with the
conversation's `K_conv` and the AAD `AH/chat-history/source/v1|session_id|provider`,
so it cannot be swapped with the payload or with another session's capture.
The AAD leaves out `origin_kind`, which a later upsert may change without
re-sealing the capture it keeps.
It is kept apart from the payload because it is often ten times larger, and
listing and searching decrypt every payload they touch. An upsert without a
capture (a page-scraped conversation) keeps the stored one. Backfill also never
stores a page-scraped conversation over a row that has a capture: the
scraped copy has no citations, and scraping happens only when the provider's
endpoint failed (for example while rate-limited).
`EncryptedChatHistoryStore::get_session_source` reads it back, and
`ah chat-history status` reports payload and capture sizes per provider.

---

## 4. Search Index Architecture over Encrypted Data

Standard SQLite FTS5 (`CREATE VIRTUAL TABLE ... USING fts5(...)`) stores plaintext terms in its shadow tables (`_data`, `_idx`, `_content`), which violates our encryption-at-rest guarantee. Conversely, brute-force decrypting and decompressing 10,000+ conversations on every keystroke is too slow for a cold CLI invocation or large archive.

Agent Harbor resolves this with a **Two-Tier Hybrid Encrypted Search Architecture**:

```mermaid
sequenceDiagram
    participant UI as Slint UI / TUI / CLI (`ah threads search`)
    participant Idx as Tier 1: SQLite Blind Index (`chat_blind_index`)
    participant Mem as Tier 2: Daemon In-Memory BM25 + Decryption Verification
    participant DB as SQLite `chat_sessions` (`zstd` + AEAD Blobs)

    UI->>Idx: 1. Normalize query -> compute HMAC-SHA256(K_idx, token)<br/>for word tokens & 3-grams + filter by `origin_kind` / `provider`
    Idx-->>Mem: 2. Return candidate `session_id` set (O(1) B-tree intersection)
    Mem->>DB: 3. Fetch `encrypted_summary_blob` / `encrypted_payload_blob` for candidates
    DB-->>Mem: 4. Sealed blobs
    Mem->>Mem: 5. AEAD open (K_conv) + zstd decompress<br/>Verify exact substring/phrase match + compute BM25 score & highlighted snippet
    Mem-->>UI: 6. Ranked `ChatSearchHit` list (zero plaintext ever written to disk)
```

### 4.1 Tier 1: Keyed HMAC-SHA-256 Blind Token & Trigram Index (`chat_blind_index`)

When a conversation is inserted or updated:

1. **Tokenization & Normalization:**
   - Text from the conversation title and turns is Unicode-normalized and lowercased.
   - Code/secret heuristics skip high-entropy tokens (e.g., tokens $> 48$ chars or hex/base64 strings that look like keys) and common English stop-words (`the`, `and`, `for`, `with`, etc.).
   - **Whole-Word Tokens (`token_kind = 1`, or `token_kind = 3` if present in title):** Alphanumeric/identifier words of length $2 \dots 48$.
   - **Character Trigram Tokens (`token_kind = 2`):** Sliding 3-character windows over normalized words of length $\ge 3$ (bounded to a cap per conversation to keep index size $< 8\%$ of compressed payload size). Trigrams enable fast substring/prefix candidate filtering (e.g. searching `"kdf"` matches `"hkdf_sha256"`).
2. **Keyed Blind Hashing:**
   - Each unique `(token_kind, token)` in the conversation is hashed with `K_idx`:
     `token_hmac = Truncate_128(HMAC-SHA256(K_idx, domain_tag(token_kind) || token_utf8))`
   - The set of `(token_hmac, token_kind)` pairs is **deduplicated per `session_id`** before insertion into `chat_blind_index`.
3. **Query Execution:**
   - Given a query string $Q$, the search engine extracts query word tokens $W = \{w_1, \dots, w_k\}$ (and falls back to character trigrams $G = \{g_1, \dots, g_m\}$ for short/partial tokens).
   - It computes their 16-byte HMACs under `K_idx` and executes a single indexed SQL query intersecting candidate `session_id`s that match the required `origin_kind` (defaulting to `origin_kind = 'human'` unless `include_agent_ask = true` is requested) and `provider` filter.

### 4.2 Tier 2: Post-Decryption Exact Verification, BM25 Ranking & Warm Daemon Snapshot

Once Tier 1 narrows 10,000 conversations down to the matching candidate set (or when the warm in-memory BM25 cache in the daemon is active):

1. Each candidate's `encrypted_payload_blob` (and `encrypted_summary_blob`) is opened with `K_conv` and `zstd`-decompressed in memory.
2. **False-Positive Elimination & Phrase Verification:**
   - If the user queried a multi-word phrase or substring, the decrypted turns are checked in memory to ensure all query terms/substrings genuinely appear (eliminating any trigram combinatorial false positives).
3. **BM25 Scoring (`k1 = 1.2`, `b = 0.75`) + Title Boost + Recency Tie-Breaking:**
   - Title hits receive a $3.0\times$ weight boost over body turn hits.
   - Matching turns produce a context-window snippet (`snippet_text`) around the first match offset, returned in `ChatSearchHit`.
4. **Encrypted FTS Snapshot (`chat_fts_snapshots`) & Semantic Vectors (`ah-semantic-index`):**
   - The daemon periodically checkpoints its in-memory inverted BM25 statistics (`doc_len`, term frequencies, and summary metadata) into a `zstd`-compressed + `K_fts`-encrypted blob in `chat_fts_snapshots`. On daemon restart, loading this single encrypted snapshot restores warm in-memory ranking in milliseconds.
   - When semantic search (`specs/Semantic-Index.md`) is enabled, conversation turn chunks are embedded via `ah-semantic-index` (`fastembed` vector index) with the vector shard sealed under `K_fts` at rest.

---

## 5. Distinguishing Human Chats vs. Agent `ah ask` Consultations (`ChatOrigin`)

### 5.1 Origin Taxonomy

Every row in `chat_sessions` carries a first-class, AAD-authenticated `ChatOrigin`:

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatOrigin {
    /// A conversation initiated by a human user in an interactive UI, CLI, or synced from web history.
    Human {
        surface: ChatSurface,
    },
    /// A sub-query executed by an AI agent via `ah ask` inside `IN_AGENT_SHELL`.
    AgentAsk {
        /// True when `IN_AGENT_SHELL` was active during the `ah ask` invocation.
        in_agent_shell: bool,
        /// Whether `--private` was enabled (defaults to `true` inside `IN_AGENT_SHELL`).
        incognito: bool,
        /// Optional ID of the enclosing Agent Harbor session that ran `ah ask`.
        ahr_session_id: Option<String>,
        /// Optional path to the `.ahr` session recording file (`events.ahr` / `recording.ahr`)
        /// where the agent's command execution is already captured.
        ahr_path: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChatSurface {
    SlintUi,
    Tui,
    Webui,
    Cli,
    Backfill,
}
```

### 5.2 Coupling with `IN_AGENT_SHELL`, `--private`, and `.ahr` Recordings

1. **Default Ephemeral Behavior Inside `IN_AGENT_SHELL` (`crates/ah-cli/src/ask.rs`):**
   - `AskArgs::resolve_incognito_with_env` inspects `IN_AGENT_SHELL`. When an agent invokes `ah ask` inside an Agent Harbor shell without `--no-private` / `--private=false`, `incognito` resolves to `true`.
   - Under `incognito = true`, the browser adapter uses an ephemeral/temporary chat mode (e.g., `https://chatgpt.com/?temporary-chat=true` or fresh incognito context), so no persistent thread is created in the user's cloud sidebar.
   - The consultation is already recorded as part of the enclosing session's `.ahr` archive (`specs/ah-agent-record.md`). A temporary chat has no `provider_conversation_id`, so it is not recorded in `chat_sessions` and not sent to the hub ([Hub-Synced-Session-Search.md → "Browser-automation chats are indexed when they are created"](Hub-Synced-Session-Search.md#browser-automation-chats-are-indexed-when-they-are-created), Decision 3).

2. **Explicit `--private=no` Override Inside `IN_AGENT_SHELL`:**
   - If an agent or tool explicitly passes `ah ask --private=false` (or `--no-private`) inside `IN_AGENT_SHELL`, the cloud provider creates a remote thread with a `provider_conversation_id`.
   - Immediately upon completion of `ah ask`, the CLI records the chat of `(provider, account_key, provider_conversation_id)` in `chat_sessions` with **`origin_kind = 'agent_ask'`** and `in_agent_shell = 1`. An `ah ask` outside an agent shell that creates or continues a provider thread is recorded the same way, with `in_agent_shell = 0`. The account key needs the `providerAccountId` that `submitResearchBrief` returns ([Chat-History-Sync-State.md §4.1.2](Chat-History-Sync-State.md#412-account-ids-per-provider)); without it the chat is not recorded and the ask reports `account-id-unavailable`. The recorded chat is sent to the device's hub at once ([Hub-Synced-Session-Search.md → "Browser-automation chats are indexed when they are created"](Hub-Synced-Session-Search.md#browser-automation-chats-are-indexed-when-they-are-created)).

3. **Backfill Deduplication & Origin Preservation Rule (Monotonic `agent_ask` Precedence):**
   - When the background backfill worker later scrapes `listThreads` from the provider sidebar and encounters a `provider_conversation_id` that already exists in `chat_sessions` with `origin_kind = 'agent_ask'`, **upsert MUST preserve `origin_kind = 'agent_ask'`** (along with its `in_agent_shell`, `ahr_session_id`, and `ahr_path` fields) and MUST NEVER overwrite it to `Human { surface: Backfill }`.
   - Default human-facing search queries (`ChatSearchQuery { origin_filter: Some(ChatOriginFilter::HumanOnly), .. }`) automatically exclude `origin_kind = 'agent_ask'`, keeping the user's personal chat history clean while still allowing explicit filter switches (`All` or `AgentAskOnly`) when debugging agent consultations.

---

## 6. Background LLM Chat History Backfill State Machine

### 6.1 Configuration (`[ask]` in `config.toml`)

Background backfill is **strictly opt-in and disabled by default** (`backfill-history = false`) so Agent Harbor never scrapes browser chat history unless the user explicitly enables it:

```toml
[ask]
service-preference = ["chatgpt", "claude", "gemini", "grok"]
# Enable email-client-style background downloading and indexing of existing
# web chats from authenticated browser profiles. Defaults to false.
backfill-history = false
# Optional interval in seconds between incremental sync sweeps when enabled (default: 900 = 15m).
backfill-interval-secs = 900
# Optional maximum number of historical conversations to fetch per sync batch (default: 50).
backfill-batch-limit = 50
# Least time in milliseconds between two requests a backfill sends to a
# provider (default: 2000; 0 turns it off; at most 600000). See §6.6.
backfill-request-spacing-ms = 2000
```

In `crates/ah-config-types/src/ask.rs`:

- `AskConfig::backfill_history: Option<bool>` with `AskConfig::backfill_history_enabled(&self) -> bool` returning `self.backfill_history.unwrap_or(false)`.
- `AskConfig::backfill_interval_secs: Option<u64>` (`DEFAULT_BACKFILL_INTERVAL_SECS = 900`).
- `AskConfig::backfill_batch_limit: Option<usize>` (`DEFAULT_BACKFILL_BATCH_LIMIT = 50`).
- `AskConfig::backfill_request_spacing_ms: Option<u64>` (`DEFAULT_BACKFILL_REQUEST_SPACING_MS = 2000`); `backfill_request_spacing_ms_or_default(flag)` applies `--request-spacing-ms` over it and rejects values above 600 000.

### 6.2 Reuse of Existing Provider Automation (`listThreads` & `getThread`)

Rather than inventing a parallel scraper, the background sync engine drives the existing Electron JSON-RPC automation methods in `electron-app/src/main/automation-rpc.ts` (`handleListThreads` and `handleGetThread`) via the Rust bridge in `crates/ah-cli/src/cloud_coding.rs` (`list_threads` and `get_thread`):

| Provider (`ResearchService`) | Sidebar Discovery (`listThreads`)                                                                          | Conversation Extraction (`getThread`)                                                                             | Auth Check (`requireAuthenticated`)                                                           |
| ---------------------------- | ---------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| **ChatGPT** (`chatgpt`)      | Scrolls `nav[aria-label="Chat history"]` up to 12 passes; extracts `a[href^="/c/"]` (`id`, `title`, `url`) | Navigates to `/c/{id}`, extracts `[data-message-author-role]` turns via `enumerateMessages` + Markdown serializer | Polls `adapter.verifyLogin` (fails fast with `-32003` if logged out; never opens login modal) |
| **Claude** (`claude`)        | Calls `revealHistorySidebar` + `listChatsFromSidebar` for `/chat/{id}` anchors                             | Navigates to `/chat/{id}`, extracts user/assistant turns via `enumerateMessages`                                  | Non-interactive session check via `verifyLogin`                                               |
| **Gemini** (`gemini`)        | Clicks side-panel nav button (`revealHistorySidebar`), scrapes `/app/{id}` items                           | Routes via SPA shell (`openConversation`) to `/app/{id}`, walks `<user-query>` & `<model-response>` DOM           | Non-interactive session check via `verifyLogin`                                               |
| **Grok** (`grok`)            | Reveals sidebar + scrapes `/chat/{id}` and `/i/grok?conversation={id}` links                               | Navigates to conversation URL, extracts `[data-message-role]` turns                                               | Non-interactive session check via `verifyLogin`                                               |

### 6.3 Email-Client-Style Two-Phase Sync State Machine

For each `(provider, profile_name)` pair with an existing browser profile on disk:

```mermaid
stateDiagram-v2
    [*] --> Idle: backfill-history = false
    Idle --> CheckAuth: backfill-history = true & timer tick
    CheckAuth --> BackoffAuth: AuthFailed (-32003) / Profile Locked
    CheckAuth --> IncrementalHeadSync: Authenticated
    IncrementalHeadSync --> HistoricalTailBackfill: Reached high_watermark_conv_id & backfill_complete == 0
    IncrementalHeadSync --> SleepUntilNextTick: Reached high_watermark_conv_id & backfill_complete == 1
    HistoricalTailBackfill --> SleepUntilNextTick: Batch limit reached or listThreads exhausted (backfill_complete = 1)
    BackoffAuth --> SleepUntilNextTick: Record error, no interactive prompt
    SleepUntilNextTick --> CheckAuth: backfill_interval_secs elapsed + jitter
```

1. **Phase A — Incremental Head Sync (New & Updated Chats):**
   - Call `listThreads(service, profile, limit = backfill_batch_limit, display_session = None)` (headless offscreen window `1600x1000` with `defeatBackgroundThrottling`).
   - Iterate returned `ThreadSummary` items from newest to oldest:
     - If `summary.id == cursor.high_watermark_conv_id` and `summary.title` has not changed, stop head scan early (all newer chats are now synced).
     - Otherwise, call `getThread(service, profile, summary.id)` with polite inter-request pacing (`1.5s–3.5s` randomized jitter via `ah-automation-pacing`).
     - Parse the extracted turns/markdown into `ChatConversationPayload`, compute `content_hash`, and call `EncryptedChatHistoryStore::upsert_session(...)` with `ChatOrigin::Human { surface: ChatSurface::Backfill }` (which automatically preserves `ChatOrigin::AgentAsk` if that `provider_conversation_id` was previously created by `ah ask` inside `IN_AGENT_SHELL`).
   - Update `high_watermark_conv_id` to the first (newest) `summary.id` from the batch.

2. **Phase B — Historical Tail Backfill (Older Un-indexed Chats):**
   - If `cursor.backfill_complete == false`, continue walking past `oldest_backfilled_conv_id` up to `backfill_batch_limit` threads per sweep.
   - Update `oldest_backfilled_conv_id` after each sealed conversation is committed to SQLite, so an interrupted daemon or sleep cycle resumes from the exact conversation where it left off.
   - When `listThreads` returns no threads older than `oldest_backfilled_conv_id`, mark `backfill_complete = 1`.

3. **Rate Limiting, Error Handling & Non-Interactivity:**
   - **Never steal focus or prompt for login:** Backfill runs strictly with `display_session = None` (headless offscreen). If `requireAuthenticated` returns `JsonRpcErrorCode.AuthenticationFailed (-32003)`, the state machine marks `last_error = "unauthenticated"` and skips that provider until the user next logs in interactively.
   - **Exponential Backoff:** Transient RPC/network errors increment `consecutive_failures` and schedule `next_eligible_sync_at = now + min(3600, 60 * 2^consecutive_failures)` seconds.

### 6.4 `backfillThreads`: Extraction for `ah chat-history backfill`

`ah chat-history backfill` drives one Electron RPC per `(provider, profile)`,
`backfillThreads`, implemented in
`electron-app/src/main/browser-automation/chat-history/backfill.ts`. It reads
each conversation through the JSON endpoint the provider's own web app uses,
from inside the signed-in page (same origin, the page's cookies; ChatGPT's
bearer token is read in the page and never leaves it):

| Provider | Listing                                                     | Conversation                                                                             |
| -------- | ----------------------------------------------------------- | ---------------------------------------------------------------------------------------- |
| ChatGPT  | `/backend-api/conversations` (each workspace, archived too) | `/backend-api/conversation/{id}`; the branch ending at `current_node`                    |
| Claude   | `/api/organizations` → `…/chat_conversations`               | `…/chat_conversations/{id}?tree=True…`; the branch ending at `current_leaf_message_uuid` |
| Grok     | `/rest/app-chat/conversations`                              | `…/response-node?includeThreads=true` then `…/load-responses`; the newest branch         |
| Gemini   | sidebar merged with the `MaZiqc` RPC                        | the `hNvQHb` RPC; the rendered page when it yields nothing                               |

Requests run one at a time, spaced, and are retried with exponential backoff
that honours `Retry-After`; a throttled account stops the sweep (§6.6):
ChatGPT answers bursts with HTTP 429 and then 403. When a listing endpoint
fails for another reason on a signed-in page, the provider's sidebar and
rendered pages are scraped instead (without a source capture), and the sweep
is `partial` (§6.6). Each returned
thread carries its turns as in §3.4 (with `index`, `timestamp`, `turnId`,
`model` and `citations`), the conversation `model`, the whole conversation as
`## User` / `## Assistant` Markdown (`markdown`), and its `source` capture.
`ah chat-history backfill --force` re-extracts conversations already
captured, replacing their turns and source captures; without it a sweep skips
every conversation with a stored source capture (§6.6 "Resuming").
The CLI requests a sweep in chunks of 50 conversations, storing each chunk
before requesting the next (and skipping what earlier chunks returned): a
rate-limited account can take hours, and one long RPC would lose all of it
to its timeout. `--limit` caps the sweep, `--timeout` each chunk.
`--browser-profile all` sweeps every directory under the profiles base dir
whose name passes the profile-name grammar
([Agent-Browser-Profiles.md](Agent-Browsers/Agent-Browser-Profiles.md)). Every
other directory is named with its reason: on stderr as the run starts, and
under `skippedProfiles` (`[{ profileName, reason }]`) in `--json` output. Once
the valid profiles have been swept and the report printed, the command exits
non-zero, naming each skipped directory, as `ah credentials push` does for the
profiles it cannot push.

### 6.5 Sweep Outcomes and Stale Sessions

Every `(provider, profile)` sweep of `ah chat-history backfill` ends with
exactly one **outcome**. A sweep that could not read the account never ends
as `ok` with zero conversations; an empty account and a signed-out page are
different outcomes.

| `outcome`           | Meaning                                                                                                                                                                                                                                 |
| ------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ok`                | The listing answered and every listed conversation that was not skipped was read (zero is a valid count: a signed-in account with no conversations)                                                                                     |
| `not-authenticated` | The profile is not signed in to the provider. Carries `staleness` (below)                                                                                                                                                               |
| `throttled`         | Some reads were refused by the provider's rate limiting (HTTP 429, or 403 after a 429 in the same sweep), or a throttle stop ended the sweep (§6.6: `deferredCount`, `retryNotBefore`); `failedCount` counts the conversations not read |
| `partial`           | The listing answered, but `failedCount` listed conversations could not be read for another reason, or page-scraped conversations were stored (`scrapedCount`), or the conversations were listed from the page (§6.6)                    |
| `error`             | The sweep failed for another reason (the automation host failed, the listing failed while the login check still saw a signed-in page, the store write failed)                                                                           |
| `no-cookies`        | Not attempted: in a multi-profile sweep the profile holds no cookies for the provider at all, so no browser is started                                                                                                                  |

**Login check after the listing.** The automation host checks the login
before listing (`requireAuthenticated`), and checks it **again whenever the
listing fails or comes back empty**: a provider can serve a usable but
signed-out page (Gemini does), whose sidebar and listing are empty. When the
re-check sees a signed-out page, the sweep is `not-authenticated`; when the
listing failed and the page still looks signed in, it is `error`; only a
listing that answered "no conversations" on a page the re-check confirms as
signed in is `ok` with zero. A listing error is never turned into an empty
list. Gemini's listing tells a `MaZiqc` request that answered with no rows
apart from one that got no answer (no XSRF token, an HTTP error, no
`wrb.fr` envelope for `MaZiqc`).

Each provider's login check (`verifyLogin`) reports `authenticated` only on
a signed-in page and `not_authenticated` on a signed-out one, checking
signed-out markers (a sign-in link or button) before signed-in ones. For
Gemini, `accounts.google.com` is signed out, any other Google host (for
example a consent interstitial) is `unknown`, and a Gemini page is signed in
only when it carries an account control whose `aria-label` names the account
(`Google Account: <name>`, on any element) and no sign-in control.

**Wire contract.** A sign-in failure reaches the CLI as the JSON-RPC error
code `-32003` (`AuthenticationFailed`); the CLI decides the outcome from the
code, not from the message text. A listing failure is `-32603` with the
listing's error in the message. The `backfillThreads` result additionally
carries `failures` (`[{ id, status, error? }]`), one entry per listed
conversation the chunk could not read (`status` is the HTTP status, 0 when
the request never completed), and `throttledCount`. Later chunks skip the
conversations earlier chunks failed to read, so one sweep reads each
conversation at most once; a conversation that fails in one chunk and is read
in a later one is not counted as failed.

#### Reasons

> **Status:** ✓ Implemented (HBR7, 2026-10-23). Consumed by `ah
chat-history status` ([Chat-History-Sync-State.md](Chat-History-Sync-State.md)
> §7.1).

Every outcome other than `ok` also carries a **reason**: a stable code that
says why, so that a report can group sweeps by cause and name one remedy
per cause without showing the error text. The CLI decides the reason from
where the failure arose and from the RPC error code, never by matching
message text.

| `reason`                 | Outcome             | Decided by                                                                                                                                                               | Data          |
| ------------------------ | ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------- |
| `signed-out`             | `not-authenticated` | RPC `-32003`                                                                                                                                                             |               |
| `no-cookies`             | `no-cookies`        | the profile holds no cookies for the provider                                                                                                                            |               |
| `throttled`              | `throttled`         | a throttle stop, throttled reads, or an open window (§6.6), including RPC `-32007` with `account-id-request-throttled` (Chat-History-Sync-State.md §4.1.1)               | `until`       |
| `incomplete`             | `partial`           | failed reads, deferred reads, scraped conversations or a page listing (the `partial` row above)                                                                          |               |
| `browser-unreachable`    | `error`             | the CLI could not start the automation host, the host did not report ready in time, or exited; or the host answered `-32006` (below)                                     | `timeoutSecs` |
| `timed-out`              | `error`             | a request to the host was not answered within the CLI's `--timeout`                                                                                                      | `timeoutSecs` |
| `listing-failed`         | `error`             | RPC `-32603` from a listing on a page the re-check sees as signed in (§6.5 "Login check after the listing")                                                              |               |
| `account-id-unavailable` | `error`             | RPC `-32007` (but `throttled` above): the session gave no valid provider account id (Chat-History-Sync-State.md §4.1.1, §4.1.2). HBR8; replaces HBR7's `account-unknown` | `check`       |
| `account-changed`        | `error`             | a result reported another account id than the sweep started with (Chat-History-Sync-State.md §4.1.1). HBR8                                                               |               |
| `store-error`            | `error`             | a store read or write failed, including a sweep state not recorded (§6.6)                                                                                                |               |
| `host-error`             | `error`             | any other failure                                                                                                                                                        |               |

The automation host answers **`-32006` (`BrowserUnavailable`)** when it
cannot launch the profile's browser, attach to it, or load the
provider's page within its timeout, with `data: {"stage": "launch" |
"attach" | "page-load", "timeoutMs"}`; `timeoutSecs` is `timeoutMs`
rounded up. It is the next free code of the host's `JsonRpcErrorCode` (`automation-rpc.ts`; `-32005` is `StreamingError`), and
**`-32007` (`AccountIdUnavailable`, HBR8)** the one after it, with
`data: {"check"}` naming the failed check of Chat-History-Sync-State.md
§4.1.2; the `-32006` of Agent-Messaging-and-Presence-Adapters.md §14.2 belongs to another protocol. The CLI's own
start-up, ready and call timeouts are told apart by the type of the error
its RPC client returns, not by its message.

Each `backfill --json` sweep entry gains `reason` (null for `ok`) and
`timeoutSecs` (null when not applicable); the text line of a sweep names
the reason in place of the first line of the error. The `error` field is
unchanged. The newest reason of each `(provider, profile)` is recorded
with its outcome (Chat-History-Sync-State.md §7.1).

**Report.** `--json` prints one object whose `sweeps` array has an entry per
sweep, printed even when a single-profile sweep fails:

```json
{
  "provider": "gemini",
  "profileName": "dana.example@example.test",
  "accountEmail": null,
  "outcome": "not-authenticated",
  "status": "not-authenticated",
  "discoveredCount": 0,
  "syncedCount": 0,
  "skippedExistingCount": 0,
  "failedCount": 0,
  "throttledCount": 0,
  "deferredCount": 0,
  "scrapedCount": 0,
  "keptCapturedCount": 0,
  "listingSource": null,
  "retryNotBefore": null,
  "error": "Not authenticated with gemini …",
  "errorCode": -32003,
  "staleness": {
    "state": "stale",
    "profile": "dana.example@example.test",
    "profileNewestSessionCookieAt": "2026-10-18T09:00:00Z",
    "newerCopies": [
      {
        "copy": "source-browser",
        "newestSessionCookieAt": "2026-10-19T08:10:00Z",
        "refreshCommand": "ah browser-profiles import-cookies --profile dana.example@example.test --from \"Google Chrome:Default\""
      }
    ],
    "notes": []
  }
}
```

`status` repeats `outcome` for readers of the earlier report. Text mode
prints one line per sweep after the totals (`gemini/<profile>:
not-authenticated (discovered=0 synced=0 failed=0 deferred=0 scraped=0) - session is stale for
profile '<profile>': …; refresh with: …`). A
single-profile, single-provider run exits non-zero after printing the report
when its outcome is `not-authenticated` or `error`; a multi-profile sweep
reports every outcome and fails only for skipped profile directories (§6.4).

**Stale sessions.** A copied session goes stale when the browser it came from
rotates its session cookies (Google rotates `__Secure-1PSIDTS` while the
browser is in use), or when another device refreshed the profile and pushed
it. For a `not-authenticated` sweep the CLI compares the managed profile's
newest **session cookie** (the provider's sign-in cookies: ChatGPT's
`__Secure-next-auth.session-token*`, Claude's `sessionKey`, Google's
`SID`/`HSID`/`SSID`/`APISID`/`SAPISID`/`__Secure-1PSID`/`__Secure-3PSID`/`__Secure-1PSIDTS`/`__Secure-3PSIDTS`,
Grok's and X's `sso`/`sso-rw`/`auth_token`) creation time with two other
copies of the same session. A rotated cookie is set anew, so a newer creation
time means a newer session.

- **The vault's latest push.** The relay keeps object versions, not times, so
  the CLI fetches the profile's `acct_…_browser-profile` object from the vault
  relay (`--vault-server <NAME|URL>`, default: the server `ah credentials
push` uses), opens it with the unlocked vault (non-interactively:
  `AH_VAULT_PASSPHRASE`, the passphrase file or the OS keystore) and reads
  its cookies' creation times. When the relay cannot be reached, the copy this
  device last synced is used and a note says so. Refresh:
  `ah credentials pull`. A device-bound session (Google hosts, so every
  Gemini profile) is never pushed
  ([Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md), sync
  policy by tier), so the vault holds no copy of it and a note says so; its
  only comparison is the source browser.
- **The source browser.** `ah browser-profiles import-cookies` records where
  the cookies came from as `sourceBrowserProfile` in the profile's
  `metadata.json` ([Agent-Browser-Profiles.md](Agent-Browsers/Agent-Browser-Profiles.md)).
  On the device that recorded it, the CLI reads the source browser's cookie
  database read-only, without decrypting any value (creation times are not
  encrypted). Refresh: `ah browser-profiles import-cookies --profile <name>
--from "<browser>:<profile>"`. On another device, a note names the device
  to refresh on (then `ah credentials push` there and `ah credentials pull`
  here).

`staleness.state` is `stale` when either copy holds a newer session cookie
than the managed profile (each is listed in `newerCopies` with its refresh
command), `current` when at least one copy was compared and neither is newer
(the account itself is signed out and needs a new login), and `unknown` when
neither could be compared. The check is best effort: an unreachable or locked
vault, a missing provenance record or an unreadable cookie database adds a
note (`notes`) and never fails the run.

### 6.6 Paced, Resumable Reads and Reported Fallbacks

> **Status: ✓ Implemented (HBR3).** The queue is `pageFetchTexts` /
> `PacedQueue` in `electron-app/src/main/browser-automation/chat-history/`
> (`page-fetch.ts`, `backfill.ts`); the resume, the throttle window and the
> outcomes are in `crates/ah-cli/src/chat_history_cmd.rs`; the store reads
> and writes are `captured_conversation_ids`, `get_backfill_sweep_state` and
> `record_backfill_sweep_outcome` in `crates/ah-local-db/src/chat_history.rs`.
> This section replaces §6.4's sentence on batching and adds to the
> `throttled` and `partial` rows of §6.5. Milestone: HBR3 in
> [milestones/2026-10-18-History-Backfill-Robustness.milestones.org](../milestones/2026-10-18-History-Backfill-Robustness.milestones.org).

A throttled account must be read more slowly, not harder. A sweep that
reads less than a full capture must also say so. ChatGPT answered bursts of
detail reads with 429 and then 403. After that the backfill scraped the
newest ~50 conversations from the page and reported `ok`.

#### Pacing

Every request a `backfillThreads` call sends to the provider's endpoints
goes through one queue: listing pages and conversation reads alike. The
queue sends **one request at a time**, and two requests start at least the
**spacing** apart. The CLI's chunks run one after the other, each in a new
host, so the gap between two chunks is longer than the spacing anyway; what
crosses from one chunk to the next is only `throttledEarlier` (below).
Sweeps run one after the other too, so two profiles signed in to the same
account are never read at once. Work outside the endpoints is spaced the
same way, but not retried by the queue: opening a page to scrape it, and
each Gemini conversation (its `hNvQHb` reads start at least the spacing
after the previous conversation's, and a conversation they cannot read is
read from the rendered page instead).

| Setting                    | Flag / config key                                                 | Default | Meaning                                                                                       |
| -------------------------- | ----------------------------------------------------------------- | ------- | --------------------------------------------------------------------------------------------- |
| Spacing                    | `--request-spacing-ms <MS>` / `[ask] backfill-request-spacing-ms` | `2000`  | Least time between the starts of two requests, plus a random 0 to 50 % (2.0–3.0 s by default) |
| Backoff base               | fixed                                                             | 2 s     | Wait before the first retry                                                                   |
| Backoff cap                | fixed                                                             | 120 s   | Longest computed wait                                                                         |
| Attempts per request       | fixed                                                             | 6       | The first attempt and five retries                                                            |
| `Retry-After` ceiling      | fixed                                                             | 900 s   | Longest `Retry-After` slept inside a sweep                                                    |
| Throttle window, no header | fixed                                                             | 900 s   | `retryNotBefore` after a throttle stop without `Retry-After`                                  |

The flag overrides the config key ([Configuration.md](Configuration.md#ask-section)).
`0` turns the spacing off, which tests use; values above 600 000 are
rejected, by the CLI and by the host (`requestSpacingMs`).

**Retries.** A 429, a 5xx or a request that never completed (status 0) is
retried. Before attempt _n_ + 1 the queue waits
`max(Retry-After, min(120 s, 2 s × 2^(n−1)))`, plus a random 0 to 1 s.
`Retry-After` (delta-seconds or an HTTP-date,
[RFC 9110 §10.2.3](https://www.rfc-editor.org/rfc/rfc9110#field.retry-after))
is honoured exactly: no request goes out before it expires. The whole queue
waits, not only the refused request. A 403 that does not follow a 429, a
404 and any other 4xx are final. They are recorded as failures without a
retry, and the sweep goes on.

**Throttle stop.** The call stops reading the account, as `throttled`,
when any of these happens:

1. a request is still answered 429 on its last attempt;
2. a `Retry-After` exceeds the 900 s ceiling;
3. a 403 arrives after the sweep has seen a 429. The 429 may have come in
   an earlier chunk; the CLI then sends `throttledEarlier: true`;
4. the wait before retrying a 429 (its backoff, then the spacing) would end
   after the call's time budget (below). The stop's `retryAfterSecs` is
   then the backoff.

After a stop, no further request goes to the provider in that call, and
the CLI asks for no further chunks. The refused conversation is a throttled
failure. Every listed conversation (not skipped) that was not attempted is
**deferred** to the next run; it is not a failure. `retryNotBefore` is the
time the `Retry-After` ends, or the stop time plus 900 s without one; it
is never recorded more than 366 days ahead, whatever the header says. A 5xx
or status-0 request that runs out of attempts is an ordinary failure, and
the sweep goes on.

**Time budget.** A call must answer before the CLI's `--timeout` for it
(each chunk is one call), or everything the chunk read is lost. The host
therefore gives the queue a deadline: the call's start plus its timeout,
less a reserve of a third of the timeout, at most 45 s (one request's own
30 s timeout and the reply). No wait that would end after the deadline is
started. A retry of a 429 that does not fit is a throttle stop (item 4
above). Anything else that does not fit ends the call early without a
stop: the rest is `deferred`, and the CLI goes on with the next chunk if
this one read anything. A sweep that ends with conversations deferred this
way is `partial`.

A listing request is paced and retried the same way. If a throttle stop
happens while listing, the sweep ends `throttled` with what the listing
found so far (all of it deferred), and the page is **not** scraped.

#### Resuming

A throttled sweep continues on a later run without reading again what it
already captured.

- **What is stored.** The progress is the store itself: every conversation
  committed with a source capture (§3.4). Each chunk is committed before the
  next is requested, so a stopped or killed sweep keeps every chunk it
  stored. Three columns are added to `chat_backfill_cursors`
  (`(provider, profile_name)`), with the same idempotent migration guard as
  the other added columns, and read and written as a `BackfillSweepState`
  of their own. `BackfillCursor`, its queries and the REST `cursors`
  response do not change.
  - `throttled_until` (RFC 3339): the `retryNotBefore` of the last throttle
    stop. A sweep that ends `ok` or `partial` clears it; one that ends
    `error` or `not-authenticated` leaves it as it was.
  - `last_outcome`: the last sweep's outcome (§6.5).
  - `deferred_count`: the listed conversations the last sweep left unread.

  The CLI writes them when the sweep's report entry is made; a failed write
  makes the sweep `error` (below). A sweep that
  never started (`no-cookies`, or the throttle window below) leaves them
  unchanged.

- **Why not a listing position.** The listing is ordered by last activity,
  and its order changes whenever the user keeps chatting. An offset or a
  "last conversation read" id would skip or repeat conversations. The set of
  captured conversations is exact.
- **What a resumed sweep skips.** It skips every listed conversation of
  that provider that already has a stored source capture, in any profile.
  The skip set is per provider, not per profile, as it was before: the
  managed profiles carry the same accounts, so skipping per profile would
  only read the same conversations again for a second profile, which then
  never gets rows of its own. The CLI reads the ids from the store without
  decrypting anything (`provider_conversation_id` where
  `encrypted_source_blob` is not null), with no row limit. If that read
  fails the sweep is `error`; it never falls back to an empty skip set. A
  **page-scraped row (no source capture) is not skipped**: the conversation
  is read through the endpoint again, and the captured copy replaces the
  scraped one. Conversations are read in listing order, most recently
  active first.
- **Every chunk lists again.** Each chunk is a new host, which lists the
  whole account before reading; a later chunk does not reuse the first
  chunk's listing. Pacing bounds the extra listing traffic, and the wire
  contract stays one self-contained request per chunk.
- **Throttle window.** A sweep whose `throttled_until` is still in the
  future is not started. It is reported `throttled` with `retryNotBefore`
  (the stored `throttled_until`) and the stored `deferredCount`, and no
  browser is started. `--ignore-throttle` starts it anyway.
- **An unreadable sweep state fails closed.** If the `BackfillSweepState`
  cannot be read, the window cannot be checked, and it is never taken to be
  closed. The sweep is `error`, its `error` naming the failed read, and no
  browser is started; the stored state stays as it is. `--ignore-throttle`
  starts the sweep anyway, since the user has opted out of the window, and
  prints a warning naming the failed read on stderr (in `--json` mode too).
  Such a sweep does not overwrite the state with a guess: one that ends
  `error` or `not-authenticated`, which would keep the old window, records
  nothing; one that ends otherwise records its own state, which does not
  depend on the old one.
- **A sweep state not recorded fails closed.** If the store fails to
  record a sweep's `BackfillSweepState`, the sweep is `error`, as a failed
  store write is (§6.5): a throttle stop whose window is not stored would
  let the next run read the account again at once. Its `error` starts with
  the outcome it would have had and names the failed write and its cause.
  A throttled sweep's `error` reads
  `throttled, but the throttle window could not be recorded: <cause>`.
  Another outcome's reads
  `<outcome>, but the backfill sweep state could not be recorded: <cause>`,
  followed by the sweep's own error, if it had one.
  The rest of the entry is reported as the sweep ended: its counts, the
  `retryNotBefore` of the stop, and a signed-out profile's `staleness`. The
  report is still printed, and a single-profile run fails as for any
  `error`. The stored state is whatever it was before the write.
- **`--force`** sends an empty skip set, so every listed conversation is
  read again and its turns and source capture are replaced. It is still
  paced. It never stores a page-scraped copy over a captured row (§3.4), and
  it does not override the throttle window.
- **Replaced (HBR6).** [Chat-History-Sync-State.md](./Chat-History-Sync-State.md)
  replaces these resume rules with a per-conversation sync state
  keyed by provider, account and conversation id: each run lists once,
  stops early where the provider's listing allows it (an unchanged page
  below the last clean listing's watermark), re-reads only conversations
  whose update time changed, and merges the duplicate rows that
  profile-keyed session ids created.
- **Known limitations.** A conversation the user continued after it was
  captured stays skipped, with its old turns, until `--force`; comparing the
  listing's update time with the stored one would re-read only those, and
  is not done. A Gemini conversation whose `hNvQHb` read yields nothing is
  stored from the rendered page without a capture, so it is read again on
  every run; that is accepted.

#### Page-scraped fallback is `partial`

The page is scraped only when both of these hold: the listing endpoint
failed for a reason other than throttling (or the time budget), and §6.5's
login re-check confirms a signed-in page. A listing that answered with no
conversations is never scraped (it is settled by §6.5). A scraped
conversation has no source capture, and ChatGPT's sidebar shows only its
newest ~50 conversations, so `discoveredCount` is then a lower bound. Gemini
conversations read from the rendered page because `hNvQHb` yielded nothing
are scraped conversations too. `listingSource` is `page` for a scraped
listing, and for any provider without an endpoint path (it lists from the
page only); Gemini's merged sidebar and `MaZiqc` listing is `api`.

A sweep that stored any scraped conversation, or listed from the page, ends
`partial`. A stronger outcome takes precedence, in this order: `error`,
`not-authenticated`, `throttled`, `partial`, `ok`. The count of scraped
conversations is reported. A scraped copy is never stored over a row that
has a source capture (the existing guard). It is counted in
`keptCapturedCount` and not in `syncedCount`. The guard fails closed: if the
store cannot tell whether the row has a capture, the scraped copy is not
stored and the sweep ends `error`, as a failed store write does (§6.5), its
`error` naming the session and the failed check. Chunks stored before it
stay stored, and no further chunk is requested.

#### ChatGPT account context

ChatGPT scopes a conversation to an account: the personal account or a
Team/Enterprise workspace. The scope travels in the `ChatGPT-Account-Id`
header, and a read under another account answers 404. So every
conversation is read under exactly the account context in which the
listing returned it:

- The listing names its contexts explicitly. First comes the `_account`
  cookie's account, then every account of
  `/backend-api/accounts/check/v4-2023-04-27`. A listing without the header
  runs only when no account could be resolved; it then counts as the
  `default` context. (Before HBR3 the header-less listing ran first and
  claimed every id of the session's default context for "no header", and a
  header-less read can resolve to another account than a header-less
  listing: the diagnosis of a profile whose reads all answered 404, to be
  confirmed on that profile in HBR5.)
- An id that several contexts list belongs to the first explicit one. A
  detail read sends that context's header. Only on a 404 is it retried once
  under each other context that listed the same id.
- Each failure carries `accountContext` (the account id, or `default`), and
  a read thread's `workspaceId` is the context that read it. Per context,
  the host logs how many conversations the listing returned and how many
  reads answered 404. It logs counts only, never conversation or account
  ids: a context is named `cookie account`, `account <n>` or `default`.
- If no bearer token can be read from `/api/auth/session`, no other request
  is sent: every request of the call fails with status 0 and
  `no session token`, the listing counts as failed, and §6.5's login re-check
  decides. Requests are never sent without the token. The token is cached
  inside the page for five minutes, so a call does not read the session
  once per request; it never leaves the page.

#### Wire contract and report additions

| Where                     | Field                       | Meaning                                                                             |
| ------------------------- | --------------------------- | ----------------------------------------------------------------------------------- |
| `backfillThreads` request | `requestSpacingMs`          | The spacing above (an integer from 0 to 600 000; default 2000)                      |
| `backfillThreads` request | `throttledEarlier`          | A previous chunk of this sweep saw a 429, so a 403 is a throttle stop               |
| `backfillThreads` result  | `throttleStop`              | `{ status, retryAfterSecs? }` when the chunk stopped as throttled                   |
| `backfillThreads` result  | `deferred`                  | Ids listed (not skipped) but not attempted after a throttle stop or the time budget |
| `backfillThreads` result  | `listingSource`             | `api` or `page`                                                                     |
| `backfillThreads` result  | `failures[].accountContext` | ChatGPT only: the context the read used                                             |
| `--json` sweep entry      | `deferredCount`             | Listed conversations left for the next run                                          |
| `--json` sweep entry      | `scrapedCount`              | Page-scraped conversations stored                                                   |
| `--json` sweep entry      | `keptCapturedCount`         | Page-scraped copies not stored over a captured row                                  |
| `--json` sweep entry      | `listingSource`             | `api` or `page` (`null` when no chunk answered)                                     |
| `--json` sweep entry      | `retryNotBefore`            | For `throttled`: the earliest time to sweep the account again (`null` otherwise)    |

Every new field is optional on the wire: a host or CLI that predates HBR3
reads and writes the earlier contract. Text mode adds `deferred=` and
`scraped=` to the sweep line. A throttled line ends
`- throttled; retry after <retryNotBefore>`. `throttled` and `partial` still
do not fail a single-profile run (§6.5). An `error` entry whose throttle
window could not be recorded keeps its `retryNotBefore`, and its text line
ends with the `error` (the first line of it), not with the retry time
("A sweep state not recorded fails closed" above).

---

## 7. REST API & WebUI Unified Session Sidebar + Conversation History View

### 7.1 Local/Server REST API (`crates/ah-rest-server/src/handlers/chat_history.rs`)

- Every endpoint opens the store with the master key from
  `AppState::chat_history_keys` (the production loader for the configured
  [key storage](#key-storage)). When the key cannot be loaded it answers
  `503 Service Unavailable` with problem type
  `https://docs.example.com/errors/history-unavailable` and the reason in
  `detail`; there is no fallback key.
- The history is the personal history of a single-user server's user. A
  multi-tenant server answers these endpoints, and `/api/v1/history/*`,
  `501 Not Implemented`; it serves its tenants' recorded sessions only
  through the tenant-scoped `GET /api/v1/search/sessions`
  ([`Fleet-Session-Archive.md`](./Fleet-Session-Archive.md) §4, "Tenancy and
  dialect", FSA5). ☐ FSA12 replaces this refusal once SDS3's PostgreSQL
  counterpart exists. Every deployment then serves each tenant its own
  history, and each member only their own chats. A single-user server is
  the case with one tenant, tenant zero, and one member
  ([Planned Changes § Tenant-scoped history](#-tenant-scoped-history-fsa12)).

- **`GET /api/v1/chat-history/sessions?q=&kind=&provider=&not_provider=&account=&profile=&origin=&model=&after=&before=&has=&limit=`:**
  - Opens `EncryptedChatHistoryStore` against the daemon's SQLite pool (`state.db.pool()`), after indexing the coding sessions it could not list otherwise when the result can contain coding sessions (`index_recorded_sessions`): every recorded session with no entry is indexed whole from its `events.ahr` and session row, up to 32 before the answer; the rest, and every entry that is only older than its recording, are indexed by a background task the request starts, so the answer costs its page and not the index backlog ([`Fleet-Session-Archive.md`](./Fleet-Session-Archive.md) §4, FSA5). This replaced a sync that indexed only the first 100 listed sessions, from the task prompt and at most 64 events, once.
  - Parameters (implementation: `crates/ah-rest-server/src/handlers/chat_history/filters.rs` and `crates/ah-local-db/src/chat_history/structured.rs`). They are exactly what `historyQueryToRestParams` in `webui/shared/src/lib/history-query.ts` emits. A list parameter takes comma-separated alternatives (OR); different parameters combine with AND; an absent or empty parameter does not filter:

    | Parameter      | Values                                                                             | Matches                                                                                            |
    | -------------- | ---------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------- |
    | `q`            | free text                                                                          | blind index + BM25 (§4); results are ranked instead of newest-first                                |
    | `kind`         | `all`, `coding`, `chat` (legacy `both`, `code`, `tasks`, `chats`, `conversations`) | `session_kind`; `all`, or both kinds, does not filter                                              |
    | `provider`     | list of provider or agent names                                                    | `provider`, full value, ASCII case-insensitive                                                     |
    | `not_provider` | list of provider or agent names                                                    | excludes those `provider` values                                                                   |
    | `account`      | list of account emails or handles                                                  | `account_email`, full value, ASCII case-insensitive; rows without one never match                  |
    | `profile`      | list of browser profile names                                                      | `profile_name`, full value, ASCII case-insensitive                                                 |
    | `origin`       | `human`, `agent_ask`, `all` (legacy `human_only`, `agent_ask_only`)                | `origin_kind`, for every kind (coding sessions are `human`)                                        |
    | `model`        | list of model id prefixes                                                          | start of the model in the decrypted summary, ASCII case-insensitive                                |
    | `after`        | one RFC 3339 instant (any offset)                                                  | `updated_at >=` the instant                                                                        |
    | `before`       | one RFC 3339 instant (any offset)                                                  | `updated_at <` the instant                                                                         |
    | `has`          | `citations`, `attachments`                                                         | a turn with `citations`; a turn with an `*Attachment: …*` line or a citation of kind `file` (§3.4) |
    | `limit`        | integer, default 100                                                               | clamped to 1–500                                                                                   |

  - `kind`, `provider`, `not_provider`, `account`, `profile`, `origin`, `after` and `before` are SQL predicates over the plaintext routing columns, applied before any row is decrypted (for `q`, to the blind-index candidates). `model` and `has` are evaluated after decryption, on the surviving rows only; without `q`, rows are fetched in pages until `limit` sessions pass.
  - **`kind=chat` without `origin` still means human chats only**, as before the structured filters, so existing callers and §5's "agent consultations hidden from the chat view by default" keep working. An explicit `origin` (including `origin=all` or `origin=human,agent_ask`) replaces that default. With no `kind`, or `kind=all`, there is no origin default.
  - An invalid value (an unknown enumerated value, an empty alternative such as `provider=claude,`, a value with control characters or over 256 characters, more than 64 alternatives, an `after`/`before` that is not RFC 3339, a non-numeric `limit`) returns `400` with a problem-details body whose `detail` names the parameter: ``invalid value for parameter `origin`: "ask" is not one of human, agent_ask, all``. The client sends `origin=agent_ask` for `origin:ask`.
  - Each returned item includes `session_id`, `session_kind` (`"coding"` | `"chat"`), `provider`, `profile_name`, `account_email`, `title`, `preview_snippet`, `model`, `turn_count`, `created_at`, `updated_at`, `task_id`, and `origin`.

- **`GET /api/v1/chat-history/facets`:**
  - Returns `{ providers: [{value, count}], accounts: [{value, provider, count}], profiles: [{value, provider, count}], models: [{value, count}] }`, every list ordered by descending count and then by value. It carries no titles, snippets or turn content.
  - Providers, accounts and profiles are `GROUP BY` queries over the routing columns. Accounts skip rows without `account_email`, and profiles count chat sessions only, because coding sessions carry the synthetic `profile_name` `coding`, which is not a browser profile. Models are counted from the decrypted summaries only (never the payloads), kept in daemon memory (`ChatModelFacetCache`) and recomputed after any session write. The cache key is the store's identity plus a SHA-256 fingerprint, over every row in `session_id` order, of the columns the model facet is derived from: `session_id`, `content_hash` (the payload HMAC, which covers the model), and the summary's AAD inputs `provider`, `origin_kind`, `session_kind` and `schema_version`. Inserts, updates and deletes from any process, including `ah chat-history backfill` writing within the same millisecond, therefore invalidate it; checking the key reads those narrow columns, never a blob.
  - Like every other endpoint, it opens the store with the master key from `AppState::chat_history_keys` and answers `503` `history-unavailable` when that key cannot be loaded; neither the routing-column counts nor the cached models are served without it.
- **`GET /api/v1/chat-history/sessions/{id}`:**
  - Opens and decrypts the full `DecryptedChatSession` for `id` (`session_id`, `session_kind`, `provider`, `profile_name`, `account_email`, `provider_conversation_id`, `origin`, `summary`, `payload.turns`, `created_at`, `updated_at`, `turn_count`).
  - Each turn is `{ turnIndex, role, content, timestamp?, createdAt?, model?, citations? }`, with `content` and `citations` as specified in §3.4. The source capture is not returned.

### 7.2 WebUI Unified Sidebar & Conversation History Viewer (`webui/app/src/routes/(app)/tasks/[id].tsx`)

- **Unified Left Sidebar (`taskList`):**
  - Displays one search box (`HistorySearch`, `webui/shared/src/components/task-details/HistorySearch.tsx`) that takes the filter language of § "Filter language and advanced search in the history sidebar": recognized filters render as token chips, a popup completes keys and values (from `GET /api/v1/chat-history/facets`), and a button at its end opens the advanced-search panel (`HistoryAdvancedSearchPanel.tsx`), which edits the same text. The debounced query is sent to `GET /api/v1/chat-history/sessions` as its structured parameters and mirrored in the route's `?q=`. There is no kind toggle: with no query the list holds both coding and chat sessions. The current task's own coding sessions, which the sidebar lists without the server, are filtered locally by `historyQueryAdmitsLocalCodingSession` (`webui/shared/src/lib/history-query-edit.ts`).
  - Renders both coding tasks/sessions and synced/interactive chat sessions in a single chronological/BM25-ranked list, badging chat entries with their provider (`ChatGPT`, `Claude`, `Gemini`, `Grok`) and account (`account_email` or `profile_name`). Clicking the provider or account tag adds `provider:` or `account:` to the query (`profile:` when the tag shows a profile).
- **Task Details as Conversation History Viewer:**
  - Selecting a chat session in the sidebar navigates to `/tasks/{session_id}` and renders the **Conversation History** view inside `TaskDetailsShell`, displaying the conversation title, provider badge, authenticated account/profile, model, turn count, timestamps, and the full multi-turn Markdown transcript.

## Planned Changes

<!-- cspell:ignore sqlcipher contentless unhex DBCONFIG cpan spellfix chiv phraseto dbstat -->

### Why not encrypt the trigrams themselves

A blind-index token is a 16-byte truncated HMAC of a word or trigram. The key
cannot be recovered from it: HMAC-SHA-256 is a pseudo-random function, and known
or chosen (token, HMAC) pairs reveal nothing about `K_idx`. The leak is
structural. Equal tokens produce equal HMACs, so anyone who can read the file
sees which sessions share each token and how often each token occurs. Matching
those counts against the known frequency statistics of English and source code
recovers likely trigrams and words, and so partial content.

Encrypting each token separately does not help. Randomized encryption makes
lookup impossible, and deterministic encryption leaks exactly what the HMAC
leaks. Rebuilding the index in memory removes the leak but does not scale with
an index that grows without bound. The index has to stay on disk, inside
encryption that hides its structure. That means encrypting the database pages.

### ☐ Dropping the blind indices (SDS30)

Serves: SDS-AREQ13. Milestone SDS30 in
[milestones/2026-10-16-Sensitive-Data-Sources.milestones.org](../milestones/2026-10-16-Sensitive-Data-Sources.milestones.org).

Search is served by FTS5 inside the encrypted databases, with no blind index,
no HMAC token tables, no BM25 ranker over blind-index candidates and no
encrypted FTS snapshot. The FTS5 store (`Fts5HistoryStore`, behind
`ChatSessionStore`, `SessionIndexStore` and `HistoryStore`) already holds the
data; what SDS30 removes is what the blind-index design left beside it:

- **Code.** `build_session_blind_index` and the session index's blind-token
  writer; the SDS8 stores' token writers and readers
  (`chat_history.rs`, `chat_history/session_index.rs`,
  `chat_history/structured.rs`, `history/adapter_store.rs`); the BM25 ranker
  over blind-index candidates and its snapshot (`chat_fts_snapshots`,
  `save_fts_snapshot`); the blind-index phases of the session-file audit
  (`ah-cli` `session_file_audit/phases.rs`) and of `ah-migrate`.
- **Schema.** A migration drops `chat_blind_index` (with
  `idx_chat_blind_index_session` and `idx_chat_blind_index_org_token`),
  `history_blind_index` and `chat_fts_snapshots` from SQLite databases.
  `K_idx` (the blind-index HKDF subkey) stays only in its other role: it is
  the key that mints adapter conversation ids (`adapter_store::keyed`, and
  `Fts5HistoryStore::adopt_adapter_id_key`), so migrated conversations keep
  their ids; it keys no index.
- **The chat-history candidate rule** ("The chat-history candidate rule"
  above) stops checking candidates against the blind index's tokens
  (`for_each_session_token`): a chat-history search takes its candidates from
  the segment tables by the lookup rule of the session index
  (`history::segments`) and ranks them from the index, as the session search
  does ("Search ranks from the index"). **Ranking changes:** the order of
  hits of equal relevance may differ from the SDS8 store's, because the
  scores come from FTS5's `bm25()` over the segment tables rather than from
  BM25 over the blind index's per-session token sets. Which sessions a query
  finds is meant not to change for word, prefix, phrase and substring
  queries of three or more characters; SDS30's regression runs of the SDS6,
  SDS7 and SDS8 suites check it, and any difference they find is recorded
  here.
- **`ah chat-history search`** answers from the FTS5 store only. With no
  history key, it fails as `ah chat-history list` does, instead of falling
  back to the SDS8 store.
- **The import path** (FSA5 and FSA8's session import, `index_coding_session`)
  writes the segment tables only: no blind tokens are computed or stored, so
  an imported session costs one payload and its segments.

**As implemented (2026-12-01, SQLite).**

- `Fts5HistoryStore::record_candidates` returns the segment lookup's
  records with no second check against the blind index's tokens: a word
  past the old per-session cap (`MAX_WORDS_PER_SESSION`, 4,096 distinct
  words) is found, and no payload is decompressed to choose candidates.
  The ranking over the candidates is still `SearchProbes::rank` (BM25 over
  the decrypted candidates); ranking from the index is the next step.
- The SDS8 stores (`EncryptedChatHistoryStore`, its session index,
  `EncryptedHistoryStore`) serve only in-memory databases (tests, and the
  `HistoryBackend::Sealed` fallback) and the sync state. They keep their
  interfaces without an index: a search takes the newest
  `MAX_SEARCH_CANDIDATES` (1,000) sessions, and the session index the
  tenant's newest entries, and verification on the decrypted text decides
  the hits. So an in-memory store misses a match older than its newest
  1,000 sessions, finds substring matches the blind index did not (stop
  words, secret-shaped strings are still blanked by the tokenizer for
  ranking), and scores BM25 over every candidate.
- No HMAC token is computed or stored. `K_idx` keeps two roles: it mints
  adapter conversation ids and keys the model-facet cache's store
  identity. `K_fts` is no longer derived. `save_fts_snapshot` writes
  nothing, and `ah chat-history status` reports the sessions and their
  latest `updated_at` for both stores.
- The session-file audit (`ah-cli` `session_file_audit`) counts the
  distinct words a session yields instead of blind-index tokens: its
  report field is `index_distinct_words`, its failure class
  `text-without-words`.
- Opening the store drops the retired tables when they are small and
  reports them otherwise (`chat_history::retired_tables`; § "Converting an
  existing database is a gated step").

**Query operators the FTS5 store supports** (for Hub-Synced Session Search,
HSS2 to HSS8, which query only through `SessionIndexStore` and
`ChatSessionStore`). The language is `history::query`'s, on SQLite and
PostgreSQL alike:

| Operator                                                    | Supported                                           | How                                                                                                                            |
| ----------------------------------------------------------- | --------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| Several words (implicit AND)                                | Yes                                                 | Every term must match                                                                                                          |
| `"a phrase"`                                                | Yes                                                 | An FTS5 phrase over the stemmed word table                                                                                     |
| `prefix*`                                                   | Yes                                                 | At least 3 characters (`MIN_PREFIX_CHARS`)                                                                                     |
| Substring anywhere (identifiers, paths)                     | Yes, with `full-trigrams` (the default, option (b)) | A term of 3 or more characters matches inside words through the `trigram` table; without the feature it is reported `unserved` |
| Stemming (`running` finds `run`)                            | Yes                                                 | `porter` on SQLite, Snowball English on PostgreSQL                                                                             |
| Identifier parts (`SessionArchive` finds `session_archive`) | With `identifier-parts`                             | Off by default                                                                                                                 |
| Typo tolerance, did-you-mean                                | With `vocabulary-trigrams`                          | Off by default. Suggestions only: a misspelled term does not match by itself. Trigrams of the text do not give typo tolerance  |
| `OR`, `NOT`, `-term`, `NEAR`, columns                       | No                                                  | Read as literal words, by design (`history::query`)                                                                            |
| Regular expressions                                         | No                                                  | Not offered on either backend. A regular expression would need a scan of every payload, which the index-only ranking rules out |

A planner of the hub's search must not assume `pg_trgm`-backed regular
expressions: the hub runs SQLite, and the shared query language has none.

**PostgreSQL.** The SDS8 PostgreSQL store still keeps blind indices. FSA12's
direction is a per-tenant PostgreSQL database with `pg_trgm`. Dropping the
PostgreSQL blind index needs that store's search design, which this section
does not invent. Decided 2026-12-01 (fsa-mgr, relaying the operator): it is
out of SDS30's scope and waits for FSA12's per-tenant PostgreSQL search over
`pg_trgm`; SDS30 removes the SQLite side.

#### One ranking for chat-history and coding-session search

Serves: SDS-AREQ17 (_Approved 2026-12-03 by ZK (one ranking for chat and
coding-session search)._). Cited by the session index's ranking (§ "Search
ranks from the index" below, and Fleet-Session-Archive.md §4 "Ranking"), which
it replaces. Before it, the FTS5 store found a chat-history search's
candidates from the index and then decompressed every candidate to verify and
rank it with BM25 over its words (`rank_decrypted_candidates`), the ranker the
blind index needed; the session index ranked by tiers of text classes.

- **Filters first.** The kind, origin, provider and profile filters of
  `ChatSessionStore::search`, and the column filters of the structured search
  (kind, provider, account, profile, origin, the update window), apply to the
  plaintext columns of `chat_sessions` in `history.sqlite`, so a record they
  exclude is never decompressed. The structured search's content filters
  (`model`, `has`) need the record: the records are read in rank order and
  only until `limit` pass them.
- **Verification by the index.** Each query word (`tokenize_words`: two or
  more characters, stop words and high-entropy strings dropped) must be found
  in the record: as a word of the stemmed word table (`history_words`, a
  quoted term, so `porter` stems it), else (with `full-trigrams`, three or
  more characters) as an exact substring, a quoted term of the `trigram` table
  (`history_subs`), which FTS5 matches as a contiguous run
  (<https://www.sqlite.org/fts5.html#the_trigram_tokenizer>). A record missing
  a word is not a hit. A query with no such word (stop words or one-letter
  words only) must be a substring of the record as a whole. Without
  `full-trigrams` a substring-only word finds nothing.
- **Score.** For each word, the record's best FTS5 `bm25()` over its
  segments (<https://www.sqlite.org/fts5.html#the_bm25_function>), negated so
  that higher is better, with the title column weighted 3 (the weight the
  decrypted ranker gave a title): the word table's, else the trigram table's
  at half weight (`fts_segments::best_scores`, `TITLE_BM25_WEIGHT`,
  `SUBSTRING_SCORE_WEIGHT`). The record's score is the sum over the words
  (`Fts5HistoryStore::index_scores`). Ties go to the most recently updated
  record, then the id (`chat_history::order_index_ranked`).
  `ChatSearchHit::bm25_score` carries the score: still BM25, now FTS5's over
  the index's statistics rather than over the candidate set, so its values
  change.
- **Details for the hits returned only.** The `limit` hits returned are
  decompressed for their snippet and matched turn
  (`chat_history::index_search_hit`): the first turn holding the whole query,
  else the first holding every word, else the first holding any word; with
  none (the words are in the title only, or only a stemmed form matched) the
  session's preview. Unlike the decrypted ranker, a word in the title does
  not make a turn without it the match.
- **What changes, accepted.** Occurrence counts within a record and the
  candidate set's document frequencies no longer rank (FTS5's `bm25()` uses
  the segments' statistics); a word that a turn holds only across a segment
  boundary is not verified; the phrase-in-title bonus of the decrypted ranker
  is gone; a stemmed match is a hit (`pelicans` finds `pelican`).
- **Unchanged.** The SDS8 store (in-memory databases, `daemon.sqlite`) keeps
  the decrypted ranking, so `tests/sds3_chat_session_seam.rs` compares the two
  stores' hit sets, not their scores or order.
- **Class weights** (operator decision 2026-12-05). Each word-table row's
  `bm25()` is multiplied by its text class's weight (`TextClass::weight`):
  created 4, authored 2, observed 1, the URL list ½. A word-table row's class
  is `rowid % 4`. The previous segment format's rows carry no class, and the
  trigram table has one row per segment, so both weigh as authored text (the
  trigram table's at half that). A chat's text is all authored.
- **Coding sessions** (the session index, `SessionIndexStore`). The
  candidates are the lookup rule's, capped at 2,000 as before ("Search ranks
  from the index" below). They are ordered by the sum over the query words
  of each word's best class-weighted score (`chat_history::session_index::rank_index_candidates`),
  then recency, then id; `SessionIndexHit::score` carries the sum, no longer
  a value in `[0, 1)`. A candidate that the lookup found through another
  alternative of a word (a vocabulary term, an identifier phrase) gains
  nothing for that word. Each hit still reports the tier and phrase flag of
  `index_rank`, for the federated merge (Federated-Session-Search.md,
  "Ordering across sources") and for where its details look for the matched
  turn. The tiered score `(2 × tier + phrase + ½ × event) / 8` is gone; an
  observed hit's details look in every class but the URL list first, then
  in any turn.
  - **SQLite:** each word's best class-weighted FTS5 `bm25()` over the
    entry's segments, in the snapshot of the lookup
    (`fts_segments::word_scores`).
  - **PostgreSQL** (operator decision 2026-12-05): each word's best
    `ts_rank_cd` over the entry's `history_index_segments` rows, times the
    row's class weight (`pg_session_index::rank_scores`). A word found only
    as a substring adds nothing there. The rows hold the title in the
    header's authored text, so the title has no weight of its own. The two
    backends find the same sessions with the same details. Their order and
    scores may differ, so `tests/sds3_session_index_features.rs` compares
    hit sets
    ([issues/2026-12-01-history-search-scores-differ-between-sqlite-and-postgresql-because-bm25-ranks-over-different-candidate-sets.org](../issues/2026-12-01-history-search-scores-differ-between-sqlite-and-postgresql-because-bm25-ranks-over-different-candidate-sets.org)).
- **The PostgreSQL chat-history store** (`PgContentStore`, FSA12) has no
  index of its own: it applies the same rule over the records the reader may
  see, in an in-memory FTS5 index of them, one row per session, with the
  segment tables' tokenizers and weights
  (`chat_history::rank_by_index_rule_in_memory`). It still reads those
  records to build that index; only the statistics `bm25()` reads differ
  from the SQLite store's. FHA-M3's `tests/history_store_conformance.rs`
  requires the two backends to return the same chat hits in the same order,
  which this keeps. Decided 2026-12-05 (operator, relayed by fsa-mgr): it
  stays so; a persistent PostgreSQL index for chat history waits for FSA12's
  per-tenant design. Chat search is therefore order-equal across backends,
  while the session index is compared on hit sets only.
- **Tests.** `tests/sds30_ranking_from_index.rs`: the filters apply before a
  record is decompressed; only the hits returned are decompressed; a record
  missing a word is not a hit; a title match ranks above a body match, a word
  match above a substring-only one; without `full-trigrams` a substring-only
  word finds nothing; ties order by recency, then id. "Not decompressed" is
  observed by overwriting a record's payload frame with bytes that do not
  decompress.

#### A coding session's source on its index entry (HSS6)

Serves: HSS-AREQ7, through the `source:` key of
[Hub-Synced-Session-Search.md → "The `source:` key on the hub"](Hub-Synced-Session-Search.md#the-source-key-on-the-hub)
(Decision 5 there; session-search-mgr, 2026-12-08; fsa-mgr may object). A
session index entry stores whether its session was recorded by Agent Harbor
or imported from a native store, so the hub filters coding sessions by source
inside the index, before the candidate cap, on both backends.

- **The column.** `coding_source`, a text column that is either NULL or one
  of two values:

  | Value      | The entry's session                                                                         |
  | ---------- | ------------------------------------------------------------------------------------------- |
  | `native`   | Has no `imported_sessions` row: a session Agent Harbor recorded                             |
  | `imported` | Has an `imported_sessions` row (Fleet-Session-Archive.md §3): converted from a native store |
  | NULL       | The row is not a session index entry (a chat, an adapter conversation), or not yet filled   |

  Where it is:
  - **SQLite:** `chat_sessions.coding_source TEXT` in `history.sqlite`,
    where an entry is the `chat_sessions` record of kind `coding`, and the
    same column on `daemon.sqlite`'s `chat_sessions` for the SDS8 store's
    entries. The open-time guard that appends `org_id` and
    `index_source_seq` (`ensure_schema`) appends it, nullable, with no
    default and
    `CHECK (coding_source IS NULL OR (session_kind = 'coding' AND coding_source IN ('native', 'imported')))`.
  - **PostgreSQL:** `conversations.coding_source text`, appended by a
    migration, nullable, with no default and
    `CHECK (coding_source IS NULL OR (source = 'session-history' AND owner_user_id = '' AND coding_source IN ('native', 'imported')))`,
    the rows `conversations_index_check` allows an index entry on.

- **Written.** The session index writes it each time it builds or rebuilds
  an entry (a replace, a rebuild of the backlog), from whether the session
  has an `imported_sessions` row: `daemon.sqlite`, read on the caller's
  connection as the backlog reads the sessions, on SQLite; the same database,
  in the transaction the index writes in, on PostgreSQL. A live append does
  not change it. A session's value never changes, because the registration
  writes the `imported_sessions` row in the same transaction as the session
  row, before any recording of it is indexed.
- **Existing entries.** An entry written before the column exists has NULL.
  The catch-up that brings the index up to date before a search finds such
  entries a keyset page at a time and sets `coding_source` from
  `imported_sessions`, an update of that column only: the transcript is not
  rendered again and the segments are not touched. An entry not yet reached
  matches neither `source:native` nor `source:imported`.
  - **While the fill runs, a filtered search misses older sessions.** A
    `source:` filter returns no entry whose `coding_source` is still NULL,
    so until the fill finishes a search filtered by source can miss older
    sessions that the same search without the filter finds. The catch-up
    before a search fills at most its budget (`CATCH_UP_BUDGET`) and hands
    the rest to the background task, so on a large index the fill spans
    several searches.
  - **No completion marker.** Nothing records that the fill has finished,
    and the search response does not say whether entries are still
    unfilled. The fill is complete when no coding entry has a NULL
    `coding_source`: on SQLite, no `chat_sessions` row with
    `session_kind = 'coding' AND coding_source IS NULL`; on PostgreSQL, no
    `conversations` row of `source = 'session-history'` and
    `owner_user_id = ''` with `coding_source IS NULL`. Only an operator with
    access to the store can run that check; a REST caller cannot tell.
- **Read.** The session index's lookup filters its candidates by the column
  before the candidate cap, and every coding hit carries the value as its
  `source` (Federated-Session-Search.md §5).
- **Tests.** `ah-local-db` `coding_source_is_written_and_filled_on_both_backends`:
  a built entry of a native and of an imported session carries `native` and
  `imported`; an entry with NULL is filled by the catch-up without a
  re-render; the CHECK refuses a value on a chat row; a filter by each value
  finds only its entries past a candidate cap of other entries.

### ☐ Page-level encryption of the history database (SDS2, SDS3)

- History moves to its own database file, `history.sqlite`, next to
  `daemon.sqlite`, opened with SQLCipher page-level encryption (AES-256, HMAC
  per page). Every page is encrypted, including FTS shadow tables and the WAL;
  the `-shm` file holds no content. With page encryption the per-row AEAD
  envelope becomes redundant and is dropped. Payload compression (zstd) stays
  because it pays for itself in size.
- **SQLite's own FTS5 replaces the blind index and the BM25 snapshot.** It
  builds two indexes: `unicode61` for words and `trigram` for substrings.
  Ranking is FTS5's built-in `bm25()` with a title weight. The index lives on
  disk, grows with the data, and leaks nothing beyond page counts and file
  size. Where the blind index and its ranker still survive, SDS30 removes
  them ([Dropping the blind indices](#-dropping-the-blind-indices-sds30),
  SDS-AREQ13).
- **The engine is SQLCipher through `libsqlite3-sys`.** Use
  `bundled-sqlcipher` with CommonCrypto on macOS, and
  `bundled-sqlcipher-vendored-openssl` on Linux and Windows. Feature
  unification swaps the engine for every crate in the workspace (SQLCipher
  4.5.3 is SQLite 3.39.4, down from 3.45.0). Unkeyed connections behave as
  plain SQLite, so databases opened by the cookie importer and the agent
  adapters keep working. SDS2 is a compatibility spike that runs the whole
  test suite on all three platforms with the swapped engine before the switch
  is committed. If it fails, the fallback is SQLite3 Multiple Ciphers: MIT
  license, no OpenSSL, a SQLCipher-compatible scheme, linked through
  `LIBSQLITE3_SYS_USE_PKG_CONFIG` or a patched `libsqlite3-sys`. The spike's
  results and the decision are in
  [SDS2 spike results](#sds2-spike-results-sqlcipher-compatibility).
- Under sqlx, `PRAGMA key` must be the first statement of every connection. For
  the runtime `AnyPool` that means the first statement in `after_connect`.
  Keys are passed raw (`x'…'`) to skip PBKDF2 on every open.
  `crates/ah-local-db/src/sqlcipher.rs` holds the helpers:
  `keyed_sqlite_connect_options` for SQLx pools built from
  `SqliteConnectOptions` (the migration pool), and `key_connection` for the
  `AnyPool` hook. `key_connection` fails closed: it refuses a connection whose
  engine does not answer `PRAGMA cipher_version` (plain SQLite ignores
  `PRAGMA key` and would write plaintext), and reads the schema so a wrong key
  fails at connect time.
- **The page cache of `history.sqlite`.** Each history connection sets `PRAGMA cache_size` right after `PRAGMA key`, from the `history` pool's size in the hub option `sqlitePageCache`. Its hits, misses and bytes in use are exported as the `history` pool's ([State-Persistence.md § Concurrency and Locking](State-Persistence.md#concurrency-and-locking)). A miss decrypts the page again (HMAC-SHA512 and AES), so the cache, not the disk, bounds the cost of reading a large history. With a cache configured, the history pool keeps at least one connection and no idle timeout closes it.
- Migration: existing chat rows are decrypted with the current key hierarchy
  and copied into `history.sqlite`. **Proposed (for operator approval; changes
  this requirement, which said the old tables are then dropped and
  `VACUUM`ed):** the old tables are left in `daemon.sqlite` and the completed
  copy is recorded in a marker. Dropping them and reclaiming the space is an
  explicit offline step (see "The migration never blocks the server" below).
- **The seam SDS3 replaces (since SDS8).** Agents and the CLI read history
  only through `ah_local_db::history::HistoryStore` (the conversation model of
  [Sensitive-Data-Sources.md § History conversation model and delivery as implemented (SDS8)](Sensitive-Data-Sources.md#history-conversation-model-and-delivery-as-implemented-sds8)).
  Its implementation today, `EncryptedHistoryStore`, narrows a search with the
  blind index above and verifies it with FTS5 over an in-memory index built
  per query, and keeps per-source sync cursors in `history_sync_cursors`.
  SDS3 provides a `HistoryStore` over `history.sqlite` whose on-disk FTS5
  indexes replace both; the query compiler (`history::query`, FTS5 string
  literals joined by `AND`, prefixes, `unicode61` and `trigram` tables),
  the model and every caller are unchanged. The cursor table moves with the
  history into `history.sqlite`.
- **The key of `history.sqlite` (settled by SDS3, 2026-11-17).** The
  SQLCipher key is derived from the history master key (tenant zero's
  `agent-harbor.chat-history` / `master-key-v1`, the key SDS4's passphrase
  wraps) with HKDF-SHA-256, an empty salt and the label
  `AH/chat-history/history-sqlite-key/v1`
  (`history::history_database_key`). The derivation takes nothing from
  `daemon.sqlite` (not its `db_salt`), so `history.sqlite` opens with the
  master key alone, and its own label keeps the page key apart from every
  key of the SDS8 hierarchy. The file is `history.sqlite` in the directory
  of `daemon.sqlite` (`history::history_database_path_beside`).
- **The SDS3 store behind the whole seam (2026-11-17).**
  `Fts5HistoryStore` implements every method of `HistoryStore` with the
  SDS8 store's semantics: the same page checks (one shared function), the
  same caps on what a read decodes (`MAX_SEARCH_CANDIDATES` candidates,
  `MAX_SCAN` listed), the same listing order, and the same merge of an
  adapter source's conversation written again. An adapter conversation's id
  is still the keyed HMAC of its platform identity; the key is kept in the
  file's `history_meta`, and a store that takes over the SDS8 store's
  conversations adopts the SDS8 store's key, so migrated conversations keep
  their ids and a later sync merges into them. A store that already mints
  with another key and holds adapter conversations refuses the takeover.
  Partitions are stored in the clear inside the encrypted file; the keyed
  partition tag is not needed there. A conversation of Agent Harbor's own
  sources (`llm-chat-history`, `session-history`) written through the seam
  is kept as written, while the SDS8 store keeps it as a `chat_sessions` row
  and reads it back through that row's columns, which rewrites some fields
  (the unit, the authors' ids). Only the history adapters write through the
  seam in production (`ah_history_adapters::run_sync`); the own sources are
  written by the chat-history store and reach `history.sqlite` through the
  migration, as the SDS8 store reads them. `tests/sds3_history_store_seam.rs`
  writes the same pages to both stores and compares every read.
- **Sync cursors (decided by this section, 2026-11-17).** With page
  encryption the per-row AEAD envelope is dropped, and a cursor's sealed
  position is such an envelope, so `history.sqlite` keeps positions in the
  clear inside the file. The SDS8 sealing path stays only in the SDS8 store,
  which the migration reads, and goes with it. The migration copies each
  cursor under its partition; the SDS8 store keys an adapter source's cursor
  by the keyed tag of its partition, so the partition is recovered from the
  tags of the migrated conversations' partitions. A cursor of an account with
  no conversation cannot be named and is not copied (the migration reports
  it); that account syncs again from the start, which duplicates nothing,
  because a conversation written again merges into the stored one.
- **Migration size.** The copy reads every id from the SDS8 store's
  plaintext columns, without the `MAX_SCAN` cap of a listing, and decrypts
  and copies them `MAX_SCAN` at a time, so a store of any size migrates
  whole.
- **The chat-session records (SDS3 cutover step 2, 2026-11-18).** What a
  chat or coding session keeps beside its transcript (the origin and
  surface, the profile, the account key and label, the source capture, the
  summary) moves into `history.sqlite`, as Sensitive-Data-Sources.md
  requires (account data on disk only sealed or as a keyed tag; page
  encryption seals it). The readers and writers of `chat_sessions` reach
  it through one interface, `ah_local_db::history::ChatSessionStore`
  (`upsert_session`, `index_coding_session`, `get_session`,
  `list_sessions`/`list_sessions_filtered`, `search`/`search_unified`,
  `has_session_source`, `get_session_source`, `storage_totals`, `scope`),
  which `EncryptedChatHistoryStore` (today's store, which every caller still
  gets) and `Fts5HistoryStore` both implement with the same behaviour:
  - `history.sqlite` gains a `chat_sessions` table with the columns of
    `daemon.sqlite`'s, plus `index_source_seq`. The summary, payload and
    source capture are the same `AHZ1` zstd frames without the AEAD seal, so
    every reported size is the same; `aead_alg` is kept as written;
    `content_hash` is the SHA-256 of the payload JSON (keyless, inside the
    encrypted file; the SDS8 store's is a keyed HMAC, and the two are never
    compared).
  - **The sync state stays in `daemon.sqlite`.** Accounts, aliases, sync
    rows and the other FSA12 tenant-scoped tables (`SYNC_STATE_TABLES`) are
    not moved and not dropped by the migration. `Fts5HistoryStore` reads and
    writes them through a `daemon.sqlite` pool attached with
    `with_sync_state`; without one it refuses a session with an account and
    resolves no alias. Its scope is tenant zero's one member; `for_scope`
    refuses any other, as a SQLite SDS8 store does.
  - Writes match the stored session by the SDS8 rule (one shared function,
    `resolve_write_target_in`), keep an `AgentAsk` origin a backfill would
    overwrite, refuse the same requests with the same errors
    (`classify_upsert`), and keep the account row and the sync row of a
    keyed session. A keyed write holds the `daemon.sqlite` write lock first
    and commits `history.sqlite` first: two files cannot commit together, so
    a crash between the two commits leaves the record without its new
    account or sync row, which the next write of the session restores
    (`update_sync_after_write` links or inserts it).
  - **Search keeps the blind index's candidate rule** (its token rows are
    replaced by the segment tables, operator decision 2026-11-25; the rule
    itself is kept, see "The chat-history candidate rule" below). The chat-history
    search ranks its candidates over the candidate set (document counts and
    lengths), so a different candidate set changes the scores. `history.sqlite`
    therefore keeps the tokens the blind index keys, in the clear inside the
    encrypted file (`chat_session_tokens`, from the same tokenizer and caps,
    `for_each_session_token`), and ranks with the same function. The
    conversation model's search (`HistoryStore::search`) keeps using the
    FTS5 indexes.
  - Each write also keeps the session's `llm-chat-history` or
    `session-history` conversation (`transcript_of`, the SDS8 mapping) in
    `conversations`, so the conversation-model reads of the two own sources
    answer from `history.sqlite` as the SDS8 store answers from
    `chat_sessions`.
  - The migration copies every record (`MigrationReport::sessions_copied`,
    idempotent skip-by-id), with the payload as written rather than as a
    read returns it, so the metadata a read adds from the columns is added
    again from the migrated columns.
  - `tests/sds3_chat_session_seam.rs` writes the same sessions to both
    stores and compares every read of the seam under every filter, the
    refusals, the sync state, aliases, the own-source conversation reads, the
    scope, and a migrated `history.sqlite` against a snapshot of
    `daemon.sqlite` taken before the migration (the migration removes its own
    backup once the copy verifies).
  - Moved onto the seam (still served by `daemon.sqlite`): `ah chat-history
list`, `search`, `show` and `status` (its record counts, storage totals
    and search-index summary; its sync-state reads go through
    `ChatSessionStore::sync_state`), `ah chat-history backfill` (2026-11-18),
    `ah chat-history export` and `import` (2026-11-18), and every
    `/api/v1/chat-history/*` route: `sessions` with its structured filters
    and search, `sessions/:id`, `facets` and `status` (2026-11-18). No
    production writer records `ah ask` consultations yet
    (`ChatOrigin::AgentAsk` is written only by tests); the seam keeps their
    origin as the SDS8 store does.
  - **The structured reads (2026-11-18).** The `ChatHistoryFilter`
    predicates, paging, ranking and facet counts are one code over a record
    table (`structured::RecordTable`) that each store provides. The search
    chunk's statement now orders its rows by session id, which the SDS8
    store's primary-key lookup already returned; ranking ties stay
    deterministic in both. The model-facet cache tells two `history.sqlite`
    files apart by a digest of the file's own random adapter-id key.
  - **The sync state machine (2026-11-18).** `ChatSessionStore` carries the
    operations that touch a record (`apply_envelope_page`, `store_sync_read`,
    `upsert_imported_session`, and the open-time steps); everything else the
    backfill and `status` use reads and writes only `daemon.sqlite`'s sync
    tables and is reached through `sync_state()` (`ChatSyncState`). The SDS8
    code runs for both stores, with the records named by
    `sync::RecordConn`: on the sync state's connection (SDS8) or on a
    `history.sqlite` connection (SDS3). `Fts5HistoryStore::with_sync_state`
    now takes the SDS8 store over `daemon.sqlite` (its keys seal the listing
    envelopes the sync rows keep) and runs the open-time duplicate merge and
    seeding over `history.sqlite`'s records, as opening the SDS8 store does
    over its own. The seeding asks the sync state which records are linked
    instead of one cross-table query.
  - **Label rewrites move the own-source conversations (2026-11-18).** When a
    sighting reports a new label, the SDS3 store rewrites the sessions'
    `account_email` and re-derives each of their conversations
    (`transcript_of`), whose partition, participants and own-message authors
    name the label; a merged-away session's conversation and tokens are
    removed, and the winner's conversation re-derived.
  - **Every write to both files** takes the `daemon.sqlite` write lock first.
    A write that adds or changes records commits `history.sqlite` first; a
    write that removes one commits `daemon.sqlite` first: the duplicate
    merge (§6.3 of `Chat-History-Sync-State.md`) re-points the loser's sync
    row and records its alias, and only then deletes the loser. A crash
    between the two commits therefore leaves records ahead of the sync
    state, or a loser beside its winner that the next open merges again,
    never a sync row or an alias naming a record that is not there.
    **The open-time repair** restores
    what such a crash leaves: a keyed session whose account has no row gets
    one with the session's label (as the lost commit would have created
    it); the seeding links a session with no sync row; and the sessions of
    an account whose label differs from the account's label take the
    account's label again (§4.1.3 of `Chat-History-Sync-State.md`: the
    account's label is the sessions' label), so a lost relabelling is
    undone and the next sweep's sighting makes it again. A read's lost sync
    update (its `fetched` state) is not restored; the next listing finds the
    row stale and reads it once more. The repair runs only over
    `history.sqlite`; an SDS8 store has no such window.
  - **Bundles (2026-11-18).** Export and import are functions over the seam
    (`export_bundle_from`, `import_bundle_into`); a store supplies the
    stored session an entry would replace (`import_target`) and its own
    `content_hash` of a payload (`content_hash_of`), so "unchanged" compares
    hashes of one store's own kind.
  - **`status`'s search-index summary.** The SDS8 store reports its saved
    warm snapshot (documents and the latest `updated_at` it covers, none
    before the first backfill saved one); the SDS3 store, whose index is on
    disk and always current, reports its sessions and their latest
    `updated_at`, and `save_fts_snapshot` writes nothing there and returns
    the session count. The two agree after a backfill; before the first
    backfill the SDS3 store reports a summary where the SDS8 store reported
    none. This is the one observable difference the cutover will bring, and
    it is in `status` only.
  - **The coding-session index (decided 2026-11-18, fsa-mgr manager
    decision, reversible: the two-step backlog; its token rows are replaced
    by the operator's decision of 2026-11-25, next item).** The index's operations
    (`prepare`, rebuilds in one transaction and in batches, live appends,
    deletes, entries, covered sequences, the backlog, search, excerpts) are
    one interface, `ah_local_db::history::SessionIndexStore`, which the SDS8
    store and `Fts5HistoryStore` implement; the server reaches the index only
    through it. In `history.sqlite` an entry is a `chat_sessions` record of
    kind `coding` with its tenant (`org_id`, FSA5), and its tokens are
    `chat_session_tokens` rows with the same tenant, in the clear inside the
    encrypted file, built by the session index's own tokenizer and caps; the
    rendering, ranking, excerpts and the append's merge are the SDS8
    functions. Writes run in `history.sqlite` transactions, not in the
    caller's tenant transaction; a caller that rolls back can therefore leave
    an entry written or removed, which the backlog finds missing or stale
    and the next catch-up rebuilds. **The backlog spans two files:** the
    sessions and recordings are read from `daemon.sqlite` on the caller's
    connection a keyset page at a time (ordered as the SDS8 statement orders
    them: `started_at` descending then id, and recordings without a session row by id;
    pages of the requested limit, at least 32), each page is checked against
    the entries in `history.sqlite`, and the read stops when the result is
    full. On PostgreSQL the index is unchanged (the SDS8 store on the
    caller's connection). Deleting an entry without a history key (no index
    store) falls back to the SDS8 statement on the caller's connection, as
    before. `tests/sds3_session_index_seam.rs` runs both stores through the
    same rebuilds, appends, deletes and two tenants and compares every read,
    and checks the paged backlog against the SDS8 statement with more
    sessions and recordings than a page.
  - **The coding-session index moves onto FTS5 (operator decision,
    2026-11-25, Zahary Karadjov, relayed by the fleet manager; reverses
    SDS3 decision 5).** One kind of index serves coding sessions and chat
    history: SQLite FTS5, a stemmed-word table and a trigram table, or
    whatever SQLite supports most efficiently for those two query types.
    The per-session token rows (`chat_session_tokens`) are retired. The
    choices the decision leaves to measurement, and the constraints they
    must meet:
    - **Tokenizers.** Words: `unicode61` behind `porter` (stemmed), unless
      a measurement shows another tokenizer smaller or faster for the same
      matches. Substrings: `trigram` (also serving `LIKE`/`GLOB`). The
      measured choice is recorded here with its numbers.
    - **No text stored twice.** The entry keeps its transcript once, as
      the compressed `AHZ1` payload. The FTS5 tables are contentless (or
      external-content over a table that holds the text and replaces the
      payload), whichever the measurement shows smaller. The bundled
      SQLCipher is SQLite 3.39.4, which has no `contentless_delete`; a
      contentless table is maintained with FTS5's `delete` command, given
      the original column values decompressed from the payload.
    - **Live appends stay incremental.** An entry is indexed as a sequence
      of FTS5 rows (segments of the rendered transcript), so a live append
      inserts the new segments only and never re-indexes the whole entry
      (up to 16 MiB); a rebuild or a delete removes the entry's segments.
      Search groups the matching segments by session and ranks sessions,
      so a hit's ranking and excerpt are per session as before.
    - **One index with chat history.** The segments live in the same FTS5
      tables as the history conversations (the conversation model's
      `conversations_words` / `conversations_subs`, or their successors),
      keyed so that the tenant (`org_id`), the source (coding session or
      chat) and the owner filter every query as today.
    - **Behaviour kept.** The `SessionIndexStore` interface, the query
      language, masking before ranking, the creator-first ranking of
      `/api/v1/search/sessions` and the excerpts are unchanged; the seam
      tests (`tests/sds3_session_index_seam.rs`) keep proving the SQLite
      store equal to the PostgreSQL one on every read.
    - **Before FSA8 enables more hosts**, FSA13's local import is run again
      and records the size per session, the fleet estimate and search
      latency (Fleet-Session-Archive FSA8, FSA13).
    - **PostgreSQL (operator decision, 2026-11-25, same relay).** The same
      rule on PostgreSQL: whatever it supports most efficiently for
      stemmed-word and substring search, for example a stored `tsvector`
      with a GIN index for words and a `pg_trgm` GIN index for substrings.
      The two stores need not share a layout, only the query semantics;
      the search code adapts to each backend. FSA12's content store already
      keeps no token rows (`PgSessionIndex` on `conversations`: a stored
      `tsvector` over `simple` and the IMMUTABLE unaccent wrapper, GIN, and
      `pg_trgm` GIN over the folded title and body), but its words are not
      stemmed and a session search finds candidates through the trigram
      `LIKE` only. It moves to a stemming text-search configuration for the
      word vector and serves word queries from it, keeping `pg_trgm` for
      substrings; the size per session is measured on PostgreSQL as well,
      against an ephemeral server with the same sessions as the SQLite
      measurement (the fleet hub runs SQLite).
    - **Whether the substring table earns its size (operator, 2026-11-25,
      same relay).** FSA13's re-run measures each backend three ways:
      (a) stemmed words only; (b) words plus a trigram table over all the
      text; (c) words plus a vocabulary-only trigram table (trigrams of the
      distinct indexed words), for typo tolerance, did-you-mean and prefix
      help. On SQLite (b) is the FTS5 `trigram` tokenizer and (c) a small
      FTS5 trigram table over the vocabulary (`fts5vocab`), or `spellfix1`
      if the bundled SQLCipher has it; on PostgreSQL (b) is `pg_trgm` GIN
      over the text and (c) `pg_trgm` over a words table. Each reports the
      size per session, the fleet estimate and search latency, and which
      queries (a) and (c) can no longer answer (substrings inside
      identifiers and paths, for example). The operator chooses among them
      on those numbers; until then the implementation keeps (b) and makes
      the substring table one that can be left out.
    - **Index features are configurable (operator direction, 2026-11-25,
      same relay).** A store's indexing and search features are a setting,
      implemented per backend: `words` (stemmed words, always on),
      `identifier-parts` (below), `vocabulary-trigrams` (typo tolerance,
      did-you-mean and prefix help over the distinct indexed words) and
      `full-trigrams` (substrings anywhere in the text). A search reports
      the features its store has, and a query that needs a feature the store
      lacks is answered honestly: the answer says which part of the query
      the store cannot serve, instead of returning a silently incomplete
      result. Changing the setting rebuilds the affected index tables. The
      default is option (b), chosen by the operator on the numbers of
      FSA13's re-run (2026-11-29, below).
    - **Identifier parts (operator direction, 2026-11-25).** camelCase,
      PascalCase, snake_case and kebab-case terms (and dotted or path
      segments where that is cheap) are indexed both whole and as their
      parts, so `session_archive`, `SessionArchive` and `sessionArchive` are
      all found by `session` and by `archive`. The splitting is our own code,
      run before indexing and before querying, as an extra token stream, so
      both backends index the same tokens: a separate token column of the
      FTS5 words table on SQLite (a custom FTS5 tokenizer only if a
      measurement shows it clearly better), and a second `tsvector` on
      PostgreSQL. The parts are stemmed as the words index stems.
    - **FSA13's re-run adds option (d)**: words plus identifier parts, with
      its size, latency, and which of the substring queries that option (a)
      misses it recovers.
    - **The default is option (b) (operator requirement, 2026-11-29,
      Zahary Karadjov, relayed by fsa-mgr).** A new store builds `words` and
      `full-trigrams`: stemmed words plus a trigram table over all the
      text. Measured, that is about 3.5 MB per session, about 119 GB for
      the fleet's 34,000 sessions, and it answers every query class; its
      p95 on SQLite at fleet size is at most about 372 ms. The features
      stay configurable per store (`[history] index-features`). The
      PostgreSQL latency issue for (b) stays open as recorded. The one
      SQLite class over the 300 ms target, (b)'s `prefixes` (372 ms), is a
      known gap rather than a target met: what keeps it over is mapping
      the smallest word's segments to their records (a table page each)
      and FTS5 reading the substring's trigram posting lists whole ("The
      bounded candidate lookup" below), and the switch rule was already
      chosen by measurement, so bringing it under needs a change to the
      lookup itself, not a cheap one.
    - **As implemented (2026-11-25; amendments to the bullets above, to be
      confirmed by the operator).**
      - **The setting** is `[history] index-features` (a list of `words`,
        `identifier-parts`, `vocabulary-trigrams`, `full-trigrams`;
        `ah_domain_types::history_index_features`), carried to the server as
        `ServerConfig::history_index_features`. Absent, a store keeps the
        features it was built with; a new store builds `words` and
        `full-trigrams`, option (b), the operator's default (2026-11-29). A search reports its store's features, the query
        words it cannot serve fully (`unserved`: the word, the feature that
        would serve it, a reason) and, with `vocabulary-trigrams`,
        did-you-mean suggestions; `GET /api/v1/search/sessions` carries them
        as optional `index_features`, `unserved` and `suggestions` fields
        (absent when empty, so existing clients are unaffected), and
        `ah search --sessions` prints them. Without `full-trigrams` every
        query word of three or more characters is reported unserved (it is
        matched as a whole stemmed word, and as an identifier part with that
        feature), except that with `vocabulary-trigrams` only a word spanning
        several words (`heron_log`) is: a substring inside one word is then
        served through the vocabulary.
      - **One lookup rule on both backends** (`history::segments`): each
        query word finds an entry as a substring of its title or text with
        `full-trigrams` (three or more characters), otherwise as a stemmed
        word or phrase of the word index, or of the identifier parts, or as
        any vocabulary word that holds it; its identifier phrase (the word's
        parts, `SessionArchive` as `session archive`) finds it too. The
        ranker's verification accepts the identifier phrase in the text's
        parts (`identifiers::parts_normalized`) when the store indexes
        identifier parts, so `SessionArchive` matches `session_archive`. The
        candidate set is therefore smaller than the blind index's (every
        3-gram of every word), and `tests/sds3_session_index_seam.rs`
        compares the SDS8 store's hits, ranking and features, not its
        candidate counts; `tests/sds3_session_index_features.rs` compares
        the SQLite and PostgreSQL stores on every read, candidate counts
        included, for each feature set.
      - **SQLite layout** (`history::fts_segments`): `history_segments` (one
        row per segment: record, tenant, source, turn range) whose rowid
        keys the contentless `history_words` (`title`, `body`, `parts`;
        `porter unicode61 remove_diacritics 2`) and `history_subs` (`title`,
        `body`; `trigram`); with `vocabulary-trigrams`, `history_vocab` (the
        distinct words of a tenant's segments, lowercased, as typed) and
        `history_vocab_subs` (an external-content `trigram` table over it).
        The vocabulary is our own word list, not `fts5vocab`: `fts5vocab`
        lists the porter stems, and a substring of a stem is not a substring
        of the word (porter cuts the final letter of `walrus`); and it is
        kept per tenant, so a suggestion never names another tenant's word.
        `spellfix1` is not in the bundled SQLCipher. The header
        segment holds the title and the first three turns (the metadata,
        linked pull requests and URL list); an append rewrites those, so it
        re-indexes the header segment as well as inserting segments for its
        new turns. Event segments hold consecutive turns, about 64 KiB each.
        The indexed text has secrets blanked, as the token rows had (the
        conversations' text too, which the old FTS5 tables indexed whole). A
        rebuild in batches removes the old payload's segments a batch at a
        time before it writes the new payload, then inserts the new segments
        a batch at a time while the row still holds that payload (a
        contentless `delete` needs the values the insert had), and keeps the
        pending mark of FSA13's protocol throughout.
      - **One index for coding sessions, chat history and adapter
        conversations** (the operator's decision covers chat history too:
        "one kind of index for both coding sessions and chat history"; it
        supersedes "Search keeps the blind index's candidate rule" above).
        Every `chat_sessions` record (coding: source `session-history`; chat:
        `llm-chat-history`) and every adapter conversation (one segment of
        its title and searchable body, keyed `conversation:<id>`) is in the
        segment tables; `chat_session_tokens`, `conversations_words` and
        `conversations_subs` are dropped. Opening a store whose segment
        format is older (format 2, 2026-11-25) rebuilds the segment tables
        from every record's payload and every conversation's stored title and
        body, in bounded, resumable transactions, and drops the replaced
        tables.
      - **The chat-history candidate rule.** A chat-history search
        (`search_unified`, the structured search, and the narrowing of Agent
        Harbor's own sources in the conversation model) finds its candidates
        through the segment tables, by the blind index's rule (every 3-gram
        of every query word in the full-trigram table, or with no 3-gram
        every word in the word table), and checks each against the tokens its
        payload yields (`chat_history::for_each_session_token`: stop words,
        secrets and the caps excluded). The candidate set, and so the ranking
        over it, is the SDS8 store's; without `full-trigrams` the candidates
        come from the word table only, so a substring-only match is not
        found. The adapter conversations are narrowed by the word table
        (stemmed) and, with `full-trigrams`, the trigram table, and ranked in
        memory as before, so their hits are unchanged.
      - **Changing the setting.** On SQLite the server rebuilds the segment
        tables when it opens a store built with other features
        (`open_history_backend_with`), before serving it, in bounded
        transactions that resume after an interruption. On PostgreSQL an
        entry records the features it was indexed with
        (`conversations.index_features`; one from before counts as the
        default) and the backlog treats one with other features as stale, so
        the ordinary catch-up rebuilds it.
      - **PostgreSQL** (migration `20261125006000_history_index_features`):
        the `ah_history_stem` configuration (the Snowball English stemmer,
        no stop words); `ah_history_words_text` (the unaccented text with the
        separators of identifiers, paths, host names and e-mail addresses
        made spaces, so the parser splits where `unicode61` does); the stored
        `words_vector` with its GIN index, which serves word queries; an
        application-written `parts_vector`; and `history_index_words` (the
        vocabulary, the tenant's rows, with a `pg_trgm` GIN index; the tenant
        floor and owner policy of `conversations`, request privileges SELECT,
        INSERT and DELETE). `search_vector` stays (an earlier release reads
        it; rule 8). FTS5's `porter` and PostgreSQL's Snowball English
        stemmer differ on some words, so the two stores agree on the words
        both stem alike, not on every word.
      - **The measurement** is the `index_features_measure` example of
        `ah-local-db` (`history::measure`): it reads the coding entries of a
        server's `history.sqlite` read-only under its master key and builds
        options (a) to (d) on SQLite and, with `--postgres` under
        `scripts/with-ephemeral-postgres.sh`, on PostgreSQL, printing bytes
        per table and index, per session and a fleet estimate, plain
        `unicode61` against `porter` for the word table, and latency per
        query class with how many queries find fewer sessions than option
        (b). It prints numbers and class names only.
        **Amended 2026-11-26** (operator direction relayed by fsa-mgr): it
        also reports the identifier-substring queries in two classes,
        `id-substring:whole-part` (one or more whole consecutive parts of
        the identifier the query was cut from, `archive` of
        `session_archive`) and `id-substring:mid-word` (a fragment that
        starts or ends inside a part, `chiv`, `ion_arc`), classified by
        `history::measure::classify_identifier_substring` rather than by
        how the query was cut. It times a search as the REST route makes
        one: ranking the hits the route asks the store for (`--page`,
        default 80, four times the route's default limit of 20) and
        reading the details of those it returns (`--shown`, default 20).
        It reads which sessions an option finds with a second, untimed
        ranking of every hit. `--options` measures a subset (option (b) is
        always built, as the others are compared with it),
        `--synthetic SESSIONS,TURNS,RESULT_BYTES[,SEED]` measures an
        invented corpus instead of a server's entries (for stores larger
        than any measured host holds), and each backend's numbers are
        printed as soon as it is measured.
    - **Search ranks from the index (Proposed, for operator approval;
      operator direction 2026-11-26, relayed by fsa-mgr).** Measured on
      FSA13's re-run store, a search spent nearly all its time
      decompressing and verifying every candidate's transcript (numbers
      in "The latency target" below), which grows with the candidates. A
      search now reads only the index to choose and order its hits, and
      decompresses the payloads of the hits it shows only, for their
      snippets and metadata. What a search finds (the candidates, by the
      lookup rule above) is unchanged; how it ranks changes, because the
      transcript the old ranking read is no longer read.
      - **Two steps** (`SessionIndexStore::rank_session_index` and
        `session_index_hit_details`; `search_session_index` is both). The
        ranking returns each hit's id, score, tier and phrase flag, read
        from the index. The details (snippet, matched turn and kind,
        metadata) need the entry's payload, so they are read only for the
        hits shown: `GET /api/v1/search/sessions` ranks only the sessions
        its caller may address (the team admission filters the candidates
        before the ranking, so hits the caller may not see neither take a
        place nor set `truncated`), and reads the details of the `limit` it
        returns, decoding those entries on up to 8 threads.
      - **Text classes.** The ranking's tiers become classes of indexed
        text: _created_ (pull-request calls and the linked pull requests),
        _authored_ (the title, the metadata turn, messages, thinking, tool
        calls), _observed_ (tool output, logs) and the _URL list_. On
        SQLite the word table holds one row per class of a segment (rowid
        `seg * 4 + class`, `segments::render_segment_words`; segment
        format 3, so a store of format 2 rebuilds its segment tables when
        it opens); the full-trigram table keeps one row per segment. On
        PostgreSQL the same rows are `history_index_segments` (below), and
        an entry row carries `index_updated_at` and `index_agent`, which
        the ranking orders and filters by.
      - **The rank** (`chat_history::session_index::index_rank`, shared).
        **Replaced as the order by SDS-AREQ17 (approved 2026-12-03 and
        2026-12-05):** hits are ordered by the class-weighted score of
        [One ranking for chat-history and coding-session
        search](#one-ranking-for-chat-history-and-coding-session-search);
        the tier and phrase flag below are still computed and reported. The
        score formula at the end of this item no longer applies.
        The tier is _created_ when every query word is a word of created
        text, _authored_ when every word is a word of created or authored
        text, _observed_ when every word is a word of any class but the
        URL list, and _observed_ from the URL list when it needs that. A
        word is "a word of" a class when the word index finds it there by
        the lookup rule's word alternatives (the stemmed word, its
        vocabulary terms, its identifier phrase). A candidate whose words
        no class holds as words (found only as substrings, through the
        trigram table) ranks _scattered_. The phrase flag is whether the
        whole query is a phrase of the word index in the tier's classes,
        within one row (a segment's text of one class, and on PostgreSQL a
        piece of at most 64 KiB of it). The score is
        `(2 × tier + phrase + ½ × event) / 8`, where `event` is 1 unless
        the tier needed the URL list; ties go to the most recently updated
        session, then the id. Creator-first ranking is kept.
      - **What changes against the transcript-verified ranking**, and
        why. First, "one turn holds every word" becomes "the tier's
        classes hold every word": the index records classes, not turns,
        and a turn-level index would multiply its rows by the turns of a
        session. Second, the occurrence count no longer ranks: neither
        backend can count occurrences from its index without reading the
        text, so recency orders sessions within a tier, phrase and event.
        Third, a word's tier follows the stemmed word index, so a
        substring-only match ranks after every word match. Fourth, nothing
        is verified against the transcript, so without `full-trigrams` a
        stemmed match is a hit (`migrations` finds `migration`), where the
        substring verification dropped it. Fifth, the cap stays and bounds
        the ranking (coordinator direction 2026-11-26): only the
        candidates of the query's agent, the most recently updated first,
        at most `SESSION_SEARCH_MAX_CANDIDATES` (2,000; `truncated` says
        when there were more), are ranked, and the classes are read for
        those only (on SQLite from the rows the candidate lookup already
        read, `fts_lookup`; on PostgreSQL `class_masks` over their ids), so
        the ranking's work grows with the cap, not with the store; how the
        candidate lookup itself stops at the cap is in "The latency target".
        Sixth, a hit's turn and snippet are
        the first turn of the tier's classes that holds the query (as a
        phrase first when the rank is a phrase), else the first turn
        holding its first word, else the title.
      - **Unchanged.** A query without a word to look up (stop words or
        one-letter words only) still verifies the 500 most recent entries;
        excerpts read the entry as before; masking happens where it did,
        after ranking, on the hits returned, and the indexed text the rank
        reads has secrets blanked. The SDS8 store keeps the transcript
        ranking, so `tests/sds3_session_index_seam.rs` compares the SDS8
        and SDS3 stores' hit sets and each hit's metadata, not their order
        or scores; `tests/sds3_session_index_features.rs` still compares
        the SQLite and PostgreSQL stores on every read, ranking included.
    - **PostgreSQL indexes segments too (coordinator direction 2026-11-26;
      amends the "PostgreSQL" bullet above, which put an entry's whole
      text in the vectors of `conversations`).** PostgreSQL refuses a
      `tsvector` over 1 MiB
      (<https://www.postgresql.org/docs/current/textsearch-limitations.html>),
      and the generated vectors of `conversations` covered a row's whole
      title and body: FSA13's re-run could not write a coding session of
      this host on PostgreSQL ("string is too long for tsvector", a 1.3 MB
      vector), and an adapter conversation as large would fail the same
      way. Migration `20261126001000_history_index_segments`:
      - `history_index_segments` holds an entry's index as rows of bounded
        text: per segment and text class (the SQLite word rows), cut at
        whitespace into pieces of at most 64 KiB
        (`segments::bounded_pieces`, `segments::PG_ROW_MAX_BYTES`; a
        vector is at most about four times its text, so no row nears the
        limit), each with its identifier parts, a stored stemmed vector
        over both (GIN) and a `pg_trgm` GIN index over the folded text.
        Every word of the entry is in exactly one row of its class; a
        phrase that crosses a piece boundary inside one class's text of a
        segment is not found as a phrase (its words still are). The rows
        are the tenant's (owner `''`), replaced whole when the entry is
        written and deleted with it (a foreign key with
        `ON DELETE CASCADE`); hosted posture as `history_index_words`
        (forced tenant floor, request privileges SELECT, INSERT and
        DELETE, the owner policy of `conversations`). The session index's
        lookup rule and ranking read only these rows: a substring is
        `LIKE` over a row's folded text, a word or phrase
        `phraseto_tsquery` under `ah_history_stem`, and the classes
        holding a word `bit_or` over the matching rows' classes, so
        PostgreSQL answers as the SQLite segments do. Its substrings are
        now matched against the indexed text (secrets blanked) rather than
        the row's body, as on SQLite.
      - `conversations.search_vector` and `words_vector` are generated
        again over the first 64 Ki characters of the title and of the
        body, so no write fails. The conversation model's search ORs
        `search_vector` with `pg_trgm` `LIKE` over the whole folded title
        and body, so it still finds every word; the session index no
        longer reads either vector. Both stay because an earlier release
        reads them (docs/Database-Migrations.md rule 8), as does
        `parts_vector`, now written over at most the first 64 KiB of the
        parts. An entry written before the migration has no
        `index_updated_at`: the backlog treats it as stale and the
        catch-up rewrites it with its rows.
      - **NUL characters.** PostgreSQL's `text` cannot hold U+0000, and a
        transcript of this host carries one (the re-run's next failure:
        "invalid byte sequence for encoding UTF8: 0x00"). The searchable
        text columns (`conversations.title`, `body` and `url`, the segment
        rows' `body` and `parts`) are written with each NUL made a space
        (`pg_store::pg_text`); the conversation and the record keep the
        exact text in their `bytea` columns, and no word is lost (a NUL is
        not part of a word to either tokenizer).
      - **Costs, measured on FSA13's store (219 entries, 2026-11-26).** The
        segment rows' text duplicates `conversations.body` (the SQLite
        store keeps the text once, in the payload): with their vectors and
        indexes they are 2.06 MB a session with `full-trigrams` (the
        `pg_trgm` index on the rows is built whatever the features). A
        substring query is narrowed by `pg_trgm` and each candidate row
        re-checked by folding its whole text again, so a common substring
        costs seconds (median 1.4 to 4.8 s per query class with
        `full-trigrams`, against 0.005 to 0.38 s with `identifier-parts`
        only). Storing the folded text instead of the text, and not
        keeping it in `conversations.body` too, are open items; the fleet
        hub runs SQLite.
      - **The bounded lookup on PostgreSQL (2026-11-26; see "The latency
        target").** A search's candidates
        (`pg_session_index::recent_candidates`) are read in two steps.
        First each query word's segment rows are read up to 8,192
        (`PG_RARE_WORD_ROWS`; its index narrows them and the read stops
        there). When a word has fewer, its entries are all of them, and the
        candidates are looked for among the rarest such word's entries
        only, read by id, each other word an `EXISTS` over the entry's
        segment rows. When every word has more, one statement reads the
        tenant's entries in recency order (`idx_conversations_index_recency`,
        migration `20261126001200_history_index_recency`, a non-unique index
        on `conversations`, which rule 8 admits) with an `EXISTS` per word
        and a `LIMIT` of the cap and one, which common words reach soon. A
        single statement left to the planner was tried first and walked the
        entries in recency order even for a rare word, checking every
        entry's vectors (p95 up to 9.8 s at 10,000 invented sessions). No
        candidate past the cap and one is returned, and the classes are
        read for the capped ones only (`class_masks` over their ids), as
        before. A substring's candidate rows are still re-checked by folding
        their whole text (`ah_history_fold(body)`), but only the rows the
        plan visits. Removing the re-fold needs the folded text stored (a
        stored generated column with its own `pg_trgm` index); the existing
        expression index can only be dropped by a flatten
        (docs/Database-Migrations.md rule 8), so until one both trigram
        indexes would be kept and written. That is left open, with the
        duplicated text. **Not met on PostgreSQL at 10,000 sessions**
        (measured 2026-11-26, invented sessions of about 4 KB, load average
        20 to 55): p95 per query class 0.2 ms to 4.6 s with option (a) and
        0.3 ms to 8.2 s with option (b), medians 0.04 to 10 ms and 0.2 ms to
        3.7 s; at 1,000 sessions every class is under 0.2 s. Recorded, with
        the table and the options, in
        `issues/2026-11-26-the-postgresql-session-index-misses-the-latency-target-at-10000-sessions.org`.
      - A PostgreSQL append still rewrites the whole entry, its rows
        included (as it rewrote the row and its generated vectors before);
        only the SQLite store appends segments incrementally.
      - `tests/sds3_session_index_features.rs`
        (`an_entry_past_the_tsvector_limit_is_indexed_and_found_whole`)
        writes an entry of 200,000 distinct words (about 3 MB) and a full
        URL list on both stores and finds its first, middle and last word
        and a URL alike.
    - **The latency target (Proposed, 2026-11-26).** p95 under 300 ms for
      one search as the REST route makes it at its default limit (80 hits
      ranked, the details of 20 read) on the fleet hub (SQLite) at fleet
      size, 34,000 sessions. It covers the search after its catch-up
      (`catch_up` before a search is not counted): the candidate lookup
      (the lookup rule's reads of the index), the ranking of at most 2,000
      candidates, and reading the 20 shown entries. **Met at fleet size on
      SQLite in every query class but two: option (b)'s `prefixes` (p95
      372 ms, the default's one known gap, operator 2026-11-29) and option
      (a)'s `id-substring:whole-part` (303 ms), at 34,000 invented sessions; not met on PostgreSQL at 10,000 ("The
      bounded lookup on PostgreSQL" above).** Measured 2026-11-26; the host
      was loaded throughout, so every number is pessimistic:
      - Before, on FSA13's store (173 entries), option (b): median 0.7 to
        3.1 s and p95 2.9 to 6.9 s per query class, worst 7.8 s. A profile
        of the old search (`perf`, option (b) built and queried):
        normalizing and matching the candidates' transcripts
        (`collapse_whitespace`, lowercasing, substring tests) about 30 % of
        all cycles, SQLCipher page decryption of the candidates' payloads
        (HMAC-SHA512, AES) about 13 %, JSON parsing about 7 %, zstd about
        4 %; the index's own lookups a few per cent.
      - After, on the same store (219 entries by then), option (b), a
        search as the route makes it: median 0.09 to 0.17 s and p95 0.14
        to 0.28 s per query class; a query with no candidates 4 ms. What is
        left is mostly reading the shown entries: SQLCipher page decryption
        about a fifth of the cycles, zstd and JSON parsing about a quarter.
      - Growth before the bounded lookup (invented corpora, `--synthetic`,
        sessions of about 380 KB, option (b)): from 100 to 300 sessions the
        median grew 1.3 to 2.3 times by query class, about 0.2 to 0.6 ms
        per session, mostly the candidate lookup and the class lookups (each
        matching segment row joined to `history_segments` for its record).
      - **The bounded candidate lookup (2026-11-26; closes the open item
        this bullet recorded).** On SQLite (`history::fts_lookup`), first,
        each query word's FTS5 rows are read once, as row ids only (one
        `group_concat` per table: the word table's rows of its word
        alternatives, and with `full-trigrams` the full-trigram table's
        segments and its identifier phrase's word rows); the phrase's word
        rows likewise. Nothing is joined per row: the word rows' row ids
        also tell their classes (`rowid % 4`), so the ranking's evidence is
        read from them in memory, and the class lookups' second pass over
        the index is gone. Second, unless the smallest word is rare (no
        more segments than a page of 1,024), the tenant's indexed coding
        entries are read in recency order, a page at a time, from
        `idx_chat_sessions_coding_recency` (a partial index on
        `chat_sessions` holding every column that read needs, created when
        the store opens), with their segment ids (one read per page, keyed
        by record id). A record is a candidate when every word's rows hold
        one of its segments, and the read stops at 2,001 candidates (the
        cap and one, which says the result was truncated). When the
        candidates are sparse (at the density seen so far the walk would
        read more records than the smallest word has segments,
        `WALK_COST_RATIO`), or the smallest word is rare, the smallest
        word's records are found from its segments instead (by id when they
        are no more than a page, otherwise by going on with the walk over
        the index alone, keeping only them). A search's `candidates` count
        is at most 2,001; `truncated`, the hits and their ranks are
        unchanged.
      - No segment format change: the FTS5 row ids stay `seg * 4 + class`,
        so no store rebuilds its segment tables (the upgrade window of
        `issues/2026-11-26-the-session-index-is-unavailable-while-an-upgrade-rebuilds-its-segments.org`
        is not opened). The record is not put in the FTS5 rowid: the
        per-row join that would remove is gone anyway, and the change would
        rebuild every store. What still grows with the store: each word's
        FTS5 rows are read whole (a word held by every session reads a few
        rows per session, decoded by FTS5 in C), a substring's trigram
        posting lists are read whole by FTS5's phrase match, and when the
        walk switches, each of the smallest word's segments is mapped to
        its record. Three reads of listed ids were served by an index on
        the tenant instead of by the key, scanning the tenant's rows once
        per list (0.5 to 2.5 s a list at 34,000 sessions on a plain SQLite
        copy of the schema, about 130 µs a record in the walk): the shown
        hits' details (`entry_rows`), the candidate rows, and the walk's
        segment read. They now look each id up by its key (`+org_id`, or no
        tenant term where the record id determines it).
      - **At fleet size**, measured with
        `index_features_measure --synthetic SESSIONS,8,1500` (sessions of
        about 4 KB, eight turns, so a store of 34,000 fits this host's
        disk; options (a) and (b); a search as the route makes it, three
        repeats; p95 and, in brackets, median per query class, in ms):

        ```text
        | query class | before 1k (b) | before 10k (b) | 1k (a) | 1k (b) | 10k (a) | 10k (b) | 34k (a) | 34k (b) |
        | --- | --- | --- | --- | --- | --- | --- | --- | --- |
        | `words` | 116 (33) | 7575 (47) | 12 (0.69) | 13 (1.2) | 30 (0.63) | 54 (4.3) | 71 (1.1) | 111 (44) |
        | `phrases` | 79 (16) | 1407 (105) | 3.3 (0.90) | 3.8 (1.5) | 11 (3.3) | 74 (21) | 87 (28) | 162 (73) |
        | `prefixes` | 105 (54) | 7940 (2815) | 1.9 (0.88) | 10 (4.6) | 54 (5.8) | 250 (71) | 95 (29) | 372 (110) |
        | `identifier-parts` | 111 (52) | 8530 (732) | 7.8 (2.2) | 7.1 (2.2) | 222 (23) | 155 (43) | 185 (36) | 224 (45) |
        | `id-substring:whole-part` | 68 (43) | 10161 (958) | 6.1 (1.2) | 5.5 (1.7) | 101 (11) | 291 (42) | 303 (24) | 296 (48) |
        | `id-substring:mid-word` | 5.6 (3.6) | 6776 (600) | 0.11 (0.04) | 1.5 (0.94) | 0.10 (0.04) | 464 (28) | 0.21 (0.13) | 270 (27) |
        | `path-substrings` | 205 (129) | 14082 (9264) | 0.64 (0.44) | 52 (25) | 3.8 (2.1) | 150 (117) | 16 (13) | 127 (121) |
        | `typos` | 3.6 (2.0) | 46 (17) | 0.13 (0.09) | 0.48 (0.29) | 0.10 (0.07) | 0.77 (0.48) | 0.18 (0.10) | 0.78 (0.53) |
        ```

        Release build; load average 16 to 22 from other work on the host,
        with this work's own test suites running beside the runs. "Before"
        is the lookup this replaces; its 34,000 run was not made (at 10,000
        a run already took over half an hour). From 10,000 to 34,000
        sessions (3.4 times the store) option (b)'s p95 grew at most 2.2
        times (`phrases`), most classes 1.0 to 1.5 times, against 13 to
        1,200 times from 1,000 to 10,000 before; option (a)'s grew up to 8
        times in `phrases` (11 to 87 ms) and 3 times in
        `id-substring:whole-part`, from low values, and its medians stay
        under 40 ms. Option (b)'s `id-substring:mid-word` measured 464 ms at
        10,000 and 270 ms at 34,000, so one run's p95 varies about that much
        under this load. What is left over 300 ms is a substring held by a
        few per cent of the sessions: the walk does not reach the cap in a
        few pages, mapping the smallest word's segments to their records
        reads a table page per segment (the switch rule,
        `fts_lookup::WALK_COST_RATIO`, was chosen among ratios 1, 2 and 8 by
        this measurement: worst p95 372, 888 and 662 ms), and FTS5 reads the
        substring's trigram posting lists whole (about 20 to 100 ms at
        34,000 sessions). The store is 641 MB with option (b), 130 MB with
        (a). The runs read and wrote invented sessions only and were
        deleted after.

    - **Opening the store at start (measured 2026-11-26, release build,
      gpu-server-002).** A server opens the session index in the
      background and a search waits for an open already running for at
      most `OPEN_GRACE`, then answers "still opening" (`503`). A restart
      over a host-size store (2.4 GB, 2,451 sessions) opens the chat store
      and `history.sqlite` in 21 to 34 ms. The first open of a fresh store,
      which creates the segment and FTS5 tables, takes 0.2 to 0.45 s, more
      in a debug build or on a loaded host, so the grace is a bounded 2 s
      (it was 300 ms). The first open of a store written in an earlier
      segment format rebuilds every record's segments before it serves:
      325 s for this host's store, so searches answered "still opening"
      for that long after an upgrade, about an hour at the hub's size
      (`issues/2026-11-26-the-session-index-is-unavailable-while-an-upgrade-rebuilds-its-segments.org`).
      Since 2026-11-27 an upgrade from the previous format serves at once
      (next item); a store of an older format, or one whose index features
      change, is still rebuilt before it serves.
    - **A segment-format upgrade keeps search available (operator
      decision, 2026-11-26, Zahary Karadjov, relayed by fsa-mgr; options 1
      and 2 of that issue combined).** Each record carries the segment
      format version it was indexed with. When a store opens over records
      of the previous format, it serves at once: the previous format's
      segment tables and their query path stay in place, and the records
      are rebuilt into the current format one at a time in the background,
      in bounded, resumable transactions. While the rebuild runs, a search
      queries the current tables for the records already rebuilt and the
      previous tables for the rest, merges the two candidate sets and ranks
      the union once. Results stay complete, and an upgrade never makes a
      search answer "still opening". The previous tables are dropped only
      once every record is rebuilt.
      - **Ranking across the two formats.** Each format's lookup yields
        candidates with that format's evidence (tier, text classes, recency).
        The previous format's evidence is mapped onto the current ranking's
        inputs where they exist, and missing inputs take the neutral value;
        the union is then ranked by the current ranker. A record found in
        both sets during its own rebuild counts once, with its current-format
        evidence. Scores may differ slightly from the current format's
        during the window, which is accepted; the set of records found does
        not.
      - **Disk cost.** Both indexes are present at once during the rebuild:
        at most the previous format's tables plus the current format's, so
        up to about twice the index size until the old tables are dropped
        (for this host's store, its 2.3 GB index temporarily up to about
        4.6 GB).
      - **Lifetime of the previous format's path.** The previous format's
        query path is kept for one format change only. It is removed in the
        first release that no longer reads the previous format, so at most
        two formats are ever served.
      - **Test.** A store written in the previous format is searched before,
        during (rebuild paused part-way) and after a forced rebuild, and each
        search finds the same records.
      - **As built (2026-11-27, SQLite; `history::fts_segment_upgrade`).**
        Format 2 and format 3 differ in the word table only: format 2 kept
        one `history_words` row per segment (rowid `seg`, the segment's whole
        text), format 3 one row per text class (rowid `seg * 4 + class`).
        `history_segments`, the full-trigram table and the vocabulary are the
        same in both, so the upgrade keeps them and rebuilds the word rows
        alone.
        - _Per-record version._ `history_segments` carries a `format` column,
          written by every index write; a store from before it gains the
          column with the store's recorded format as its default (no row is
          rewritten). A record's segments are all in one format. The
          store-level marker is the `history_meta` key
          `segment-index-upgrade` (`from=2`), present while the previous
          tables are.
        - _Open._ A store recording format 2 with the features wanted is not
          rebuilt before it serves: one transaction renames the format-2 word
          table `history_words_v2`, creates an empty format-3 one, adds the
          column (2 for every existing row) and a partial index of the
          format-2 segments, and records format 3 and the marker. A store of
          an older format, or with other features wanted, is still rebuilt
          whole as before (the feature-change rebuild is unchanged).
        - _Background rebuild._ The server starts it after its background
          open (`ah-rest-server` `start_segment_upgrade`); the store's
          `finish_segment_upgrade` rebuilds at most 64 records, or about
          4 MiB of payload, per transaction, with SQLite's writer left free
          between them: each record's format-3 word rows are written from its
          payload and its segments marked format 3. The work left is the set
          of format-2 segments itself, so a stopped rebuild resumes with the
          next batch in any process. When none is left, `history_words_v2`,
          the partial index and the marker are dropped in one transaction.
          The CLI does not run the rebuild; its searches read both formats
          until a server finishes it.
        - _Writes during the window._ A write that removes some of a format-2
          record's segments (a live append rewrites the header) or adds to
          it rebuilds the record first, so no record is split; one that
          removes every segment (a replace, a delete) removes the full-trigram
          rows only. The format-2 rows of a rebuilt or removed record stay in
          `history_words_v2` until it is dropped, and every read ignores
          them: format-2 evidence counts only for a segment whose `format` is 2.
        - _Search and the evidence mapping._ The session index, the
          chat-history search over records and the adapter conversations'
          narrowing each read, in one read transaction (one snapshot, so a
          batch that commits between two reads cannot hide a record from
          both), the current word table for format-3 segments and
          `history_words_v2`, through the same lookup code with format 2's
          row-to-segment mapping, for format-2 segments. The full-trigram
          rows serve both. The format-2 query path that ranked from the
          transcripts was removed when format 3 replaced it, so "kept" here
          means the same statements over the renamed table, not that path.
          Format-2 rows carry no text class: a word they hold maps to the
          observed class (the middle of the ranking's inputs: below authored
          and created text, above the URL list), and so does the whole
          query's phrase; tier and recency are read as for any record. The
          union is ranked by the current ranker. A record is in one format at
          a time, so it is counted once, with its current evidence once it is
          rebuilt. Excerpts and hit details decode the payload and read
          either format.
        - _Disk cost._ Only the word table is doubled during the window (the
          full-trigram table and the vocabulary are shared), so the peak is
          the previous word table plus the current one beside the shared
          tables, below the decision's bound of twice the index. Measured on
          the test's synthetic store (24 short sessions and 3 conversations,
          its page statistics): the word tables went from 24 KiB to 40 KiB at the peak,
          the whole index 1.19 to 1.36 times its size in the current format
          across the four feature sets, and back after the drop; a store that
          small is page-granular, so the ratio is the measurement's, not a
          prediction. Scaled by the sizes measured at 34,000 sessions (the
          word table 130 MB of a 641 MB index with option (b)), the window
          adds about a fifth of the index with `full-trigrams`, and up to the
          whole index with words alone.
        - _PostgreSQL._ PostgreSQL has no segment format: its index layout
          changes by schema migration, an entry records the features it was
          indexed with, and an entry indexed before a layout change is in the
          backlog and rebuilt by the ordinary catch-up (as migration
          `20261126001000_history_index_segments` did). Until the catch-up
          reaches it, such an entry is not found by the session index. No
          two-layout serving is built there; a PostgreSQL layout change that
          must keep search complete needs its own decision.
        - _Test._ `ah-local-db` `sds3_segment_format_upgrade` (four feature
          sets) and `ah-rest-server`'s
          `a_segment_format_upgrade_never_makes_the_index_still_opening`.

  - **Own sources are derived from the records in `history.sqlite` too.**
    Keeping a conversation row in `conversations` for every coding entry
    would re-index the whole entry (up to 16 MiB, through both FTS5
    tokenizers) on every live append. So `Fts5HistoryStore` serves
    `llm-chat-history` and `session-history` as the SDS8 store does: listed
    from the records' classification columns, narrowed by their tokens, and
    derived with `transcript_of`; `conversations` holds only the adapter
    sources, and the migration copies only those there (own sources arrive
    as records). This replaces the earlier note that each write keeps the
    conversation in step.

- **The cutover (SDS3 step 3, 2026-11-18).** `history::open_history_backend`
  is the one place a server, the daemon or the CLI picks the store: over a
  SQLite file the `history.sqlite` beside it, under the key derived from the
  history master key, with the SDS8 store over `daemon.sqlite` as its sync
  state; over PostgreSQL, and over an in-memory SQLite database, the SDS8
  store itself. The REST routes (`/api/v1/chat-history/*`,
  `/api/v1/history/*` with the adapters' sync, the session index and
  `/api/v1/search/sessions`) and `ah chat-history` open through it.
  - **The migration runs on the first open** (decision (4)): when
    `daemon.sqlite` still holds a chat-session record, an adapter
    conversation or a sync cursor, the opener takes
    `<history.sqlite>.migrate.lock`, backs `daemon.sqlite` up
    (`*.pre-sds3.bak`, once: the main file read through SQLite's file
    layer and the `-wal` copied, the `-shm` left for the backup's first
    opener to rebuild, so the copy drops none of the daemon's own locks;
    see SDS3, "An opener without the key fails clearly"), and copies
    (idempotent, one record per transaction). **Proposed (for operator approval; replaces "drops the
    legacy history tables and vacuums only after a completed copy"):** it
    does not drop the legacy tables or `VACUUM`; it records the completed
    copy in `<history.sqlite>.sds3-migrated`, and an open that finds the
    marker (and `history.sqlite`) does not copy again. Rows a process
    writes to the legacy tables (an older binary) after the marker are not
    copied; an update of a session already copied is not either (skip by
    id). A copy an older build recorded is the exception: it is taken over
    once (issue #71, below).
  - **The backup is removed once the copy verifies (issue #71).** The
    backup is a complete copy of `daemon.sqlite`, plaintext while the
    database is, and it used to outlive both the migration and
    `ah server encrypt-database`.
    1. The backup is written readable by its owner only (`0600`, the copied
       `-wal` too). Every sandbox hides its four files by their exact names
       (`daemon.sqlite.pre-sds3.bak` and its `-wal`, `-shm` and `-journal`),
       on Linux, macOS and Windows. The names are in
       `ah_domain_types::agent_harbor_state::SENSITIVE_STATE_FILE_NAMES`, and
       the same four are hidden beside an `AH_DAEMON_DB_PATH`.
    2. After the copy, the opener checks it. `history.sqlite` must hold every
       adapter conversation and every chat-session record, by id, that the
       legacy tables list (`verify_copy`) and that the backup holds
       (`verify_backup_copied`, which reads only the backup's plaintext id
       columns; it attaches the backup under `daemon.sqlite`'s key first, as
       a backup of a keyed database is keyed under it, then as plaintext, as
       a backup taken before a conversion is), except a chat-session record
       removed on purpose (step 3).
       The marker records the result: `sds3 copy verified`, or
       `sds3 copy unverified: …` with what is missing.
       - Only a verified copy removes the backup and its sidecars
         (`remove_pre_migration_backup`), so the backup is never removed
         while a record exists only in it. Each file that holds records is
         emptied before it is unlinked, so a process that still has the
         backup open reads nothing further (fleet-review-1, 2026-12-11).
         This is best effort and Unix only: only a regular file with no
         other link is emptied, and only if the file opened is the one
         looked at (device and inode), so a link or another file put in its
         place is never emptied. The `-shm` file, SQLite's WAL index, holds
         no record and is only unlinked.
       - Once this build has recorded a copy, verified or not, nothing is
         copied again: the store has served since, and a copy would take a
         new plaintext backup. A copy an older build recorded is taken over
         instead (step 4).
       - An unverified copy keeps the backup, and the check runs again once
         per process start, not on every open. What is missing does not
         arrive by itself, so the operator decides; the marker and the
         daemon's log say what is missing, and the log gives the two
         remedies that follow. If it is still in the legacy
         tables, deleting the marker has the next start copy it (step 3
         keeps deleted and merged-away sessions out) and check again. If only
         the backup holds it, deleting the backup accepts its loss, and the
         next start verifies the copy against what is left.
    3. **Records removed on purpose.** `history.sqlite` lists the
       chat-session records removed on purpose in `chat_session_tombstones`,
       one tombstone per session id. The copy does not bring back, and the
       check does not count as missing, a record `history.sqlite` lacks whose
       removal is accounted for (`session_record_removed`):
       - by a tombstone the session index writes, in the same transaction,
         when it removes an entry the store held
         (`Fts5HistoryStore::delete_entry`: a deleted session, or a re-import
         that rebuilds the entry, which makes the tombstone moot). A call
         that removes nothing writes none;
       - by the alias the chat-history sync writes in `daemon.sqlite`
         (`chat_session_aliases`) when it merges the record into another
         session and removes it;
       - on a host an older build migrated (step 4), by a tombstone the
         takeover backfills (`backfill_session_tombstones`) for each
         chat-session record that the legacy tables or the backup list, that
         `history.sqlite` lacks, and whose deletion is recorded:
         - in `daemon.sqlite`, by a row in `session_deletions` (which a
           single-user server writes in the transaction that deletes the
           session, since migration `20261205000300`) or in
           `direct_session_deletions` (a direct session's deletion its
           origin has not acknowledged yet);
         - or by the opener, through the deletion check the takeover is
           given (`TakeoverOptions::deleted_elsewhere`, a `DeletionCheck`).
           The REST server's check is the recording's `deleted.json`
           (`recording_marked_deleted`), which every deletion through the
           server has written since 2026-11-11 when a recordings directory
           exists (landing-mgr's ruling of 2026-12-11, on the deletion
           marker).

         That build's deletions recorded nothing in `history.sqlite`, so
         only such a record tells a deleted session from one its copy merely
         missed (landing-mgr's ruling of 2026-12-11, on deleted sessions). A
         missing `sessions` row does not count: a session is indexed without
         one. A record with neither is copied (step 4), so a session that
         build deleted leaving neither (before `session_deletions` existed,
         on a server with no recordings directory) comes back. Adapter
         conversations are not backfilled: nothing removes one from
         `history.sqlite`.
    4. **Hosts an older build migrated** (landing-mgr's ruling of
       2026-12-11: only sessions with a deletion record are taken as
       deleted, the records that build's copy merely missed are copied, and
       the backup is never removed while a record exists only in it). Such a
       host's marker reads `sds3 copy complete` and vouches for a copy
       nothing checked, which may have missed records.
       - When the daemon opens `daemon.sqlite` at start, it tightens the
         backup to `0600` (`tighten_pre_migration_backup`).
       - Only an open given takeover options takes the copy over
         (`open_history_backend_with_options` with
         `HistoryOpenOptions::take_over`, a `TakeoverOptions`): the REST
         server's, which knows of the deletions `daemon.sqlite` does not
         record (step 3). Any other open (`open_history_backend`,
         `open_history_backend_with`: `ah chat-history`'s, and the server's
         until it passes its deletion check) only checks the copy as in
         step 2:
         - a complete copy is recorded as verified and its backup removed;
         - an incomplete one, or a check that cannot run, keeps the older
           build's marker and the backup, logs that the server's open takes
           it over, and copies nothing, as such an open cannot tell a
           session that build deleted from one its copy missed. Opens that
           only check do not check it again in the same process start; an
           open that takes it over still does.

         The REST server passes its check through `ah-rest-server`, a change
         separate from this crate's. Until it does, no open takes an older
         build's incomplete copy over, and its backup stays.
       - The first such open of each process start takes the copy over and
         checks it as in step 2, whether the legacy tables are still there or
         were dropped (when they were dropped, the backup is the only other
         copy):
         1. it backfills the tombstones of the recorded deletions (step 3);
         2. it writes each record that only the backup still holds back into
            the legacy tables of `daemon.sqlite`
            (`restore_backup_only_records`): an adapter conversation, or a
            chat-session record whose removal is not accounted for, that
            neither `history.sqlite` nor the legacy tables hold. The row is
            copied as stored, so nothing is decrypted there, and
            `drop-legacy-history`, which the verified copy allows, drops it
            again;
         3. it copies every record of the legacy tables that
            `history.sqlite` lacks and whose removal is not accounted for, as
            the first copy does, and takes no new backup.
       - If the copy verifies, the open removes the backup, logs the removal
         and records the copy as verified, with no step left to the operator.
         If it checks incomplete, the marker records it unverified, the
         backup is kept and the operator decides, as in step 2.
       - If the takeover or the check fails (the backup cannot be read, a
         record does not decrypt, a database error), the open keeps the older
         build's marker and the backup, logs why, and the next start takes
         the copy over again; step 5 refuses meanwhile. When the copy stops
         at a record, the logged reason names it (`adapter conversation <id>`
         or `chat-session record <id>`), and the warning names the way out
         below (fleet-review-1, 2026-12-11). A record that never
         decrypts, once written back, is in the legacy tables as well as in
         the backup, so removing the backup alone does not end the retries.
       - **An unreadable record** (fleet-review-1, 2026-12-11). The
         operator's way out of those retries is
         `TakeoverOptions::skip_unreadable_records`. With it, the copy passes
         over each record whose payload does not decrypt or decode, and lists
         it in `<history.sqlite>.sds3-skipped` (`SkippedRecords`, readable by
         its owner only, one line `conversation <id>` or `session <id>` per
         record). The check does not count a listed record, so the copy
         verifies, and removing the backup then removes the record's last
         copy. The report stays across starts; an open that finds no
         `history.sqlite` removes it with the marker. Without the option,
         the takeover keeps failing at each start. The server's setting for
         it is part of the `ah-rest-server` change above.
       - **Legacy tables refilled** (fleet-review-1, 2026-12-11). When the
         takeover writes records back into the legacy tables (sub-step 2), it
         also writes `<history.sqlite>.sds3-legacy-refilled` (readable by
         its owner only, with the counts written back), and
         `legacy_tables_refilled_beside` reports it. On a host where
         `drop-legacy-history` had emptied the tables, this says that it
         must run again once the copy verifies (step 5).
    5. `ah server maintenance drop-legacy-history` refuses until the copy is
       verified (`migration_recorded_beside` holds only for a verified
       marker), and so does `ah server encrypt-database`, which removes the
       backup. Once it has dropped the tables, `drop-legacy-history` clears
       the refill flag (`drop_legacy_history_tables_only`, step 4).
  - **The migration never blocks the server** (**Proposed**, for operator
    approval; the production hub hung on 2026-11-22 because it did). On a
    44 GB `daemon.sqlite` the copy ran at about three records a minute and
    the closing `DROP TABLE`s held the daemon's write lock for over an hour,
    during which every write failed after the busy timeout; `VACUUM` builds
    its temporary copy in memory under the bundled SQLCipher
    (`SQLITE_TEMP_STORE=2`).
    1. The server opens the session-index store once, in a background task
       started with the server, never under a lock a request takes. A
       request that needs the store while it opens is answered at once with
       `503 service-unavailable` ("the session index is still opening"), the chat-history routes included; a
       finalize or an append is accepted and not indexed, and the next
       catch-up indexes any session whose entry is missing or stale.
    2. `history.sqlite` is in WAL mode (as the first bullet of this section
       requires: every page is encrypted "including … the WAL"), so a write
       transaction does not block readers.
    3. The copy pauses after each record for at least 250 ms and for a quarter of the time
       as the record took (at most 5 s), so a writer that waits for the
       lock (a reimport holds the events lock and a daemon transaction
       while it waits for it) gets it.
    4. The server never runs `DROP TABLE` or `VACUUM` on `daemon.sqlite`.
       `ah server maintenance drop-legacy-history --db-path <daemon.sqlite> --server-is-stopped`
       and `ah server maintenance vacuum --db-path <daemon.sqlite> --server-is-stopped` do, on
       a stopped server; `vacuum` sets `PRAGMA temp_store = FILE` first
       (point `SQLITE_TMPDIR` at a disk with room for the database).
  - **The CLI becomes a history-key holder.** `ah chat-history` installs
    the foreign-database helper and declares isolation before it opens the
    store, as the daemon does, so its cookie checks run in `ah foreign-helper`.
  - **One open per process.** The opener keeps each opened `history.sqlite`
    for the life of the process, keyed by the file (path, device, inode) and
    a digest of its key, so a server opens it once rather than on every
    request, and a file replaced or deleted since, or a store under another
    master key, is opened again. A cached store keeps no sync state: each
    open attaches the request's own (its scope included) without running
    the open-time merge, seeding and repair again, which ran when the
    process first opened it (a crash between two commits ends the process,
    so the next process repairs). The legacy check runs on every open until
    the marker is written, so rows an older binary writes before then are
    migrated at the next open whether or not the store is cached.
  - **What `status` reports of the first open.** The SDS8 store's open
    still merges and seeds what `daemon.sqlite` holds before the migration
    takes it over; the report `ah chat-history status` prints adds those
    merges and seeds to the SDS3 store's own, and counts the conflicting
    groups in `history.sqlite`, which now holds them.
  - **The SDS3 store's own-source writes are records.**
    `Fts5HistoryStore::upsert_transcript` writes an `llm-chat-history` or
    `session-history` transcript as a chat-session record
    (`request_of`, as a sync page of those sources is written), so the SDS12
    coding-session writer (`ah_rest_server::coding_history`) stores what the
    readers see; like the SDS8 store it now refuses a backfill provider's
    chat without its account (Chat-History-Sync-State.md §4.4 invariant 1).
    `has_conversation`, `conversation_count` and `conversation_ids` count
    records too.
  - **Seeding reads the sync state once.** The SDS3 store's open-time
    seeding reads the set of linked sessions in one statement and reads a
    record's source capture only for the sessions no sync row links, as the
    SDS8 statement does.
  - **Tests that inspected `daemon.sqlite`'s `chat_sessions`** read through
    `crates/ah-cli/tests/common/history_db.rs`: `history.sqlite` under the
    key derived from the device's master key file, with `daemon.sqlite`
    attached, and the sealed-column names rewritten to the frames'.
- **What the live cutover still needs (open, 2026-11-17).** The daemon
  does not open `history.sqlite` yet, and the migration does not run on
  upgrade, for three reasons found while wiring it:
  1. The `/api/v1/chat-history/*` tree, the WebUI sidebar, `ah chat-history`,
     the backfill, `ah ask` capture, the coding-session index and the bundle
     export read and write `chat_sessions` through `EncryptedChatHistoryStore`,
     not through `HistoryStore`, and `/api/v1/history/*` reads the two own
     sources from the same table. The migration drops that table, so running
     it before those readers and writers move to `history.sqlite` would empty
     them. Decided 2026-11-17: the fields the conversation model has no
     place for move into `history.sqlite`, and the readers move onto a
     store seam step by step before the table is dropped. Step 2 (above,
     "The chat-session records") built the seam and moved every reader and
     writer except the coding-session index, which needs a decision (see
     "Not moved: the coding-session index").
  2. Keying `history.sqlite` declares the process the history-key holder
     (the SDS2 isolation rule above), so the daemon process must open no
     foreign database: after the first history read a foreign open would
     fail with `KeyHolderProcess`, or the history read would fail after the
     first foreign open. Partly done (2026-11-17), see "Foreign opens leave
     the daemon" below: the session writers moved to a helper process, and
     the resumed-session sources were found to run in the agent's launch
     process already. Other daemon paths still open foreign databases and
     block keying `history.sqlite` in the daemon.
  3. The history key is loaded lazily, when history is first read, because
     on macOS loading it may show a Keychain dialog. The migration should
     therefore run on the first history open after an upgrade, not at
     daemon start (proposed; not built).
- **Foreign opens leave the daemon (SDS3, 2026-11-17).** The daemon process
  must not parse a database Agent Harbor did not create, as
  `ah history read-apple-messages` already ensures for Apple Messages.
  - **The goose and opencode session writers** (the daemon's branch
    handler, resume machinery and queued delivery all build them with
    `register_production_session_writers`) parse foreign SQLite in
    `trim_session_file` (the agent's store) and `inject_message` (the
    database handed in, which opencode also writes as a schema template).
    The daemon installs a helper at startup
    (`ah_agents::session_writer_helper::install_for_process`, this build's
    `ah`: `AH_BIN`, else the running executable), and every production
    writer set built in that process wraps those two writers so the two
    operations run in `ah session-file writer-helper` (hidden). The request
    is one JSON document on standard input (at most 512 MiB), the answer one
    on standard output (at most 512 MiB): the written content (bytes in
    base64, the MIME type, the checksum, the native session id) or the
    writer's own error message, which the caller rebuilds as the same error.
    The helper exits 0 for both; any other exit, a start failure, a timeout
    (120 seconds per operation, as one Apple Messages page) or an answer
    that does not parse fails the operation with the helper's first 4 KiB of
    standard error, and nothing is parsed in the daemon instead.
    `generate_session_file` stays in the daemon: it creates a fresh database
    itself, which is not foreign. Other processes (the CLI, the helper)
    install nothing and run the writers in-process.
    `crates/ah-cli/tests/sds3_session_writer_helper.rs` drives both writers
    through the daemon's writer set and the real helper, checks that the
    process opened no foreign database, and compares the histories, session
    ids and errors with the in-process writers.
  - **The resumed-session sources** (`carry_goose_session`,
    `opencode_import_document`) run in the agent launch process
    (`ah agent start`, which the daemon starts through `ah agent record`),
    not in the daemon, so they did not move.
  - **Every other foreign parse** runs in a generic helper
    (`ah_foreign_helper` (its own crate, so the platform workspace that resolves `ah-foreign-sqlite` is unaffected), 2026-11-18). A function that parses a
    foreign database wraps that work in `run_or_inline` with an operation
    name and a serializable request; in a process that installed a helper
    it runs in `ah foreign-helper <operation>` (hidden), elsewhere in
    process as before. The contract is the writer helper's: one JSON
    document each way (request at most 64 MiB, answer at most 512 MiB), 120
    seconds per operation, the child killed when the caller gives up, the
    first 4 KiB of its standard error kept for the failure. In process the
    operation's own error comes back unchanged; from the helper it arrives
    as its message. The operations: Cursor's `cursorAuth` read and write
    (`state.vscdb`); the Chromium and Firefox cookie stores' reads, metadata
    reads and the Chromium write (`browser-credentials-migration`), which
    the `/ask` login acquisition, the `/onboard` profile detection and cookie
    migration, the vault bridge and the chat-history staleness check all go
    through; the Chromium `v11` probe of `ah-browser-detect`; the profile
    cookie check (`verify_profile_cookies`); the login importer's store
    validation and its `rookie` read of a validated copy; and the workspace
    semantic index (`.ah/semantic-index.db`, which lives in a workspace an
    agent can write), read through `ah_semantic_index::query_index` by
    `/semantic-search`, its status and the manager prompt.
  - **The in-VM native-session watchers** (goose, opencode, agy) already
    read through a child of `ah` when the session has a drop target; in a
    process that requires isolation they read through that child even
    without one, as the daemon's user.
  - **Fail closed.** The daemon and the standalone `ah-rest-server` call
    `ah_foreign_helper::require_isolation` (re-exported from `ah_foreign_sqlite::isolation`) before installing their
    helpers (this build's `ah`: `AH_BIN`, else the running executable, or
    for `ah-rest-server` the `ah` beside it). From then on a routed operation
    with no helper fails instead of running in process, and the hardened
    open itself (`open_foreign_sqlite`, `open_foreign_sqlite_read_write`,
    `PrivateSnapshot::validated_copy`) refuses in that process before the
    open counts as a foreign parse (`ForeignSqliteError::IsolatedProcess`).
    A path the routing missed is therefore an error, never a parse beside
    the history key.
  - **Not moved, because they do not run in the daemon:** the docset
    import of `ah-semantic-index` (`docset_ingester`, run by `ah search`) and the resumed-session
    sources (`ah agent start`). Safari's binary cookie reader is not SQLite
    and is outside the SDS2 condition.
  - **Tests.** `crates/ah-cli/tests/sds3_foreign_helper.rs` stands in for
    the daemon (isolation declared, this build's `ah` installed as the
    helper), drives each routed operation on invented fixtures and checks
    that the process opened no foreign database;
    `crates/ah-foreign-helper/tests/helper_fail_closed.rs` checks both
    refusals in an isolated process with no helper.

#### SDS2 spike results (SQLCipher compatibility)

Run on 2026-10-20. **Linux: verified** with `just test-sqlcipher-compat`
(10 of 10 tests passed). **macOS and Windows: pending.** They run through
the macOS and Windows CI jobs of a pull request against `dev`
(`just test-sqlcipher-compat`, wired into `ci.yml`). Windows CI installs its
native perl with a pinned action (see "Build consequences" below).

**Decision: SQLCipher**, as specified above. It is final for Linux. It becomes
final for macOS and Windows when their CI runs pass `just test-sqlcipher-compat`
and build the workspace. The fallback to SQLite3 Multiple Ciphers applies to a
platform where either fails for a reason other than runner provisioning, or
where its crypto provider cannot be built (CommonCrypto on macOS, the vendored
OpenSSL on Windows).

What is linked: `libsqlite3-sys` 0.28 (the version the workspace's sqlx 0.8.0
and rusqlite 0.31 pin) bundles SQLCipher **4.5.3 community** on SQLite
**3.39.4**. The features are declared in `crates/ah-local-db/Cargo.toml` as
target-specific dependencies, so every build that includes `ah-local-db` links
SQLCipher. A `cargo -p` build of a crate that does not depend on `ah-local-db`
still links the plain bundled SQLite 3.45.0. That is safe, because only
`ah-local-db` opens keyed databases, and `key_connection` refuses a plain
engine.

What was proven on Linux (`crates/ah-local-db/tests/sqlcipher_compat.rs`, no
mocks, real files):

- FTS5 with `unicode61` (word) and `trigram` (substring, also through `LIKE`)
  works on a keyed WAL database. `bm25()` honours per-column weights: swapping
  the title and body weights swaps the order of a title hit and a body hit.
- No plaintext on disk. A unique sentinel phrase and its indexed word appear in
  none of the main, `-wal` and `-shm` files. The files are scanned three
  times: while the pages are only in the WAL (auto-checkpoint off), after a
  checkpoint, and after close. The main file has no plaintext `SQLite format 3`
  header. The same scenario on an unkeyed database finds the sentinel in the
  WAL and the main file (the negative control). Removing the key from
  `keyed_sqlite_connect_options` makes the test fail (falsifying mutation,
  2026-10-20).
- `PRAGMA key` first in the migration pool: the full daemon migration set (31
  migrations) applies through a keyed `SqlitePool` with the production
  migration pragmas. The file then holds no readable schema text, and every
  migration is recorded in the ledger. SQLx sends a `key` pragma before every
  other pragma it is configured with.
- `PRAGMA key` in the runtime `AnyPool`: keying in `after_connect`, followed by
  the runtime pragmas, works on every physical connection of the pool. The
  only statement SQLx runs before the hook is `PRAGMA foreign_keys = ON`, which
  does not read the file. The same pool without the hook gets "file is not a
  database".
- Unkeyed connections are plain SQLite: a Chromium-style cookie database
  written and reopened read-only through rusqlite keeps its plaintext header
  and rows, and an unkeyed SQLx pool reads it. The 10 SQLite-using crates
  (`ah-local-db`, `ah-db-migrations`, `ah-browser-detect`,
  `agent-browser-profiles-utils`, `ah-domain-types`,
  `browser-credentials-migration`, `ah-semantic-index`,
  `ah-scheduled-tasks-runtime`, `ah-execution-profiles`,
  `ah-notification-routing`) fail exactly the tests they fail on plain SQLite.
  All but two of those tests need the ephemeral Postgres that this run had
  no access to. The two others are `ah-notification-routing` tests that fail
  the same way on plain SQLite at `origin/agents`, so they predate SDS2.
  The complete workspace compiles with the engine.
- A wrong key, or no key, fails with "file is not a database". Keying a
  plaintext database also fails that way. A plaintext database therefore has
  to be converted, and `sqlcipher_export` into an attached keyed database does
  it. That is the SDS3 path for `daemon.sqlite`.
- Opening with a passphrase costs about 100 ms (PBKDF2, 256,000 iterations).
  Opening with a raw key costs 0.17 ms, which confirms the raw-key decision.

Benchmark (`just bench-sqlite-engines`, `crates/ah-sqlite-engine-bench`;
Linux x86-64, 32 cores, release build). The corpus is 10,000
conversations of 6 turns (60,000 turns of 30–80 generated words), stored
in the SDS3 layout: a `turns` table with two external-content FTS5 indexes.
Inserts run in transactions of 100 conversations, WAL, `synchronous = FULL`.
Each query type runs 200 times with `LIMIT 20`, ranked by `bm25(10, 1)`.
Open is open + key + schema read, the median of 50 opens.

| Engine                   | Mode    | Insert 10k (s) | Word query p50 / p95 (ms) | Substring query p50 / p95 (ms) | Open p50 (ms) | File (MiB) |
| ------------------------ | ------- | -------------- | ------------------------- | ------------------------------ | ------------- | ---------- |
| SQLite 3.45.0 (current)  | unkeyed | 9.11           | 0.96 / 3.04               | 7.10 / 20.00                   | 0.12          | 156.6      |
| SQLCipher 4.5.3 (3.39.4) | unkeyed | 9.39           | 1.07 / 3.05               | 7.40 / 21.11                   | 0.10          | 155.6      |
| SQLCipher 4.5.3 (3.39.4) | keyed   | 13.66          | 2.05 / 3.49               | 14.24 / 28.81                  | 0.17          | 171.3      |

The engine downgrade costs nothing measurable. Encryption costs about 50% on
inserts (1.4 ms per conversation), roughly doubles median query latency (still
2 ms for words and 14 ms for substrings over 60,000 turns), and adds 9% to the
file size: each 4 KiB page reserves 80 bytes for its IV and HMAC-SHA512, and
the extra page splits that causes. Every figure is well inside interactive
budgets. The page cache size (`PRAGMA cache_size`) is the first tuning knob
for SDS3, because the query overhead is decryption on cache misses.

Constraints this places on SDS3 and later work:

- SQL must stay within SQLite **3.39.4** while the workspace is on
  `libsqlite3-sys` 0.28. That rules out FTS5 `contentless_delete` (3.43),
  `trigram` `remove_diacritics` (3.45), `jsonb` (3.45), `concat`/`string_agg`
  (3.44) and `unhex` (3.41). FTS indexes are therefore external-content tables
  over the turns table, kept in step with explicit inserts and `'delete'`
  commands. Moving to a newer SQLCipher needs a newer `libsqlite3-sys`, which
  is blocked by the same `rookie`/sqlx 0.8.0 pin described in the workspace
  `Cargo.toml`.
- **Security fixes are lost with the downgrade, and the cookie importer is
  the exposed path.** Feature unification gives every binary that links
  `ah-local-db` (the CLI and the daemon among them) SQLite 3.39.4 (September 2022) instead of 3.45.0 (January 2024). Both are well behind current SQLite.
  Evaluated against the [SQLite CVE list](https://www.sqlite.org/cves.html)
  (re-check it when this is revisited):
  - The engine CVEs fixed in that window need either attacker-controlled SQL
    or an extension that is not compiled in. CVE-2025-7458 (3.39.2–3.41.1,
    `ORDER BY` integer overflow) affects 3.39.4 and not 3.45.0.
    CVE-2025-6965 (before 3.50.2) affects both. CVE-2025-29087 (`concat_ws`,
    3.44–3.49.0) affects only 3.45.0. CVE-2023-7104 is in the session
    extension, which `rusqlite`'s `bundled-full` does not enable.
    CVE-2022-46908 is in the CLI shell. Agent Harbor runs only fixed SQL
    with bound parameters, so none of these is reachable today. A future
    query that splices user text into SQL would make them reachable.
  - The real exposure is a **malformed foreign database file**. The cookie
    readers (`agent-browser-profiles-utils` `cookie_check`,
    `browser-credentials-migration`, `ah-browser-detect`, and `rookie`) open
    browser databases that same-user malware can write, and that attacker is
    in scope (§2.1). SQLite fixes defects in parsing corrupt b-trees and
    records in nearly every release, mostly without CVEs. The downgrade
    gives up about 16 months of those fixes. The SQLite
    [security guidance](https://www.sqlite.org/security.html) for untrusted
    database files therefore applies to every such open, whatever the engine
    version: read-only, `PRAGMA trusted_schema = OFF`,
    `PRAGMA cell_size_check = ON`, `SQLITE_DBCONFIG_DEFENSIVE`, and ideally
    `PRAGMA quick_check` before any query.
  - Decision: the downgrade is accepted for SDS2 and SDS3, on two
    conditions. First, the foreign-database opens adopt the hardening above
    before SDS3 lands. Second, no foreign database is opened in a process
    that holds the unlocked history key, so a memory-corruption bug in the
    importer cannot reach the key. Moving to SQLCipher 4.6 or later
    (SQLite 3.46+) is tracked as follow-up work. It is unblocked by the same
    `libsqlite3-sys` bump as the previous item.
  - First condition, implemented 2026-10-20 (verified on Linux). Every
    read of a foreign database goes through `open_foreign_sqlite` in
    `crates/ah-foreign-sqlite`. The function opens the file read-only, or
    with `immutable=1` when the caller asks for it. It sets
    `SQLITE_DBCONFIG_DEFENSIVE`, `trusted_schema = OFF`,
    `cell_size_check = ON` and `mmap_size = 0`, and disables `ATTACH`
    (`SQLITE_LIMIT_ATTACHED = 0`). It reads every setting back and runs
    `PRAGMA quick_check` before it returns the connection. On an engine
    before SQLite 3.45, whose built-in JSON functions `trusted_schema = OFF`
    wrongly refuses (they carry the bit that internally means unsafe), it
    first defines an innocuous `json_extract` that forwards each call to the
    built-in on a schema-less in-memory connection. Without it, ZCode's store,
    which indexes `json_extract`, does not open (2026-11-25). The crate is
    separate from `ah-local-db`, so the cookie readers do not pull in SQLx,
    the vault or the key store. These opens use it:
    - browser cookie stores: `cookie_check`, the `ah-browser-detect` Linux
      classifier, the Chromium and Firefox readers of
      `browser-credentials-migration`, and the importer's source-store
      validation in `ah-cli`;
    - third-party agent stores: Cursor's `state.vscdb`, agy's conversation
      database, the OpenCode and Goose session readers and watchers, the
      recorder's session discovery, and the source stores of resumed
      sessions;
    - third-party documentation: the SQLite index of a downloaded Dash or
      Zeal docset, read by `ah-semantic-index`.

    Pollers reopen a store every 50 ms, so the session watchers and the
    recorder's discovery skip the whole-file scan
    (`IntegrityScan::PerPageChecksOnly`). `cell_size_check` still checks
    each page as it is read, and every other setting applies. `rookie`
    opens its file itself (`mode=ro&immutable=1`, no other setting). The
    importer therefore hands it only a `PrivateSnapshot`: a copy of the
    store in a fresh 0700 directory. Before rookie reads the copy, the copy
    passes the hardened open and `quick_check`, and its `cookies` table
    must be a plain table, not a view or a virtual table, that can be read
    under `trusted_schema = OFF`. A
    writer of the original cannot swap the file between that check and
    rookie's read. Rookie's own connection is still unhardened. Same-user
    malware could rewrite the private copy in that window, but it would
    have to win a race against a randomly named directory. Routing rookie's
    Chromium decryption through the crate's own reader would remove this
    gap. That is follow-up work.

    Read-write opens, implemented 2026-10-20 (verified on Linux). Some
    opens write into a store Agent Harbor did not create, so they cannot
    be read-only. They go through `open_foreign_sqlite_read_write` in the
    same crate, which shares the read-only open's code. It sets the same
    settings, including the blocked `ATTACH`, and reads them back. It
    checks that the connection really is writable, and it always runs
    `quick_check` before it returns, so nothing is written into a file
    that fails the scan. It observes the isolation tripwire like a
    read-only open. It never creates a missing file. It honours the
    store's locks and `-wal` file, so it writes consistently into a store
    that a running agent keeps in WAL mode, and an optional busy timeout
    waits out that agent's lock. `trusted_schema = OFF` matters most on
    this path, because a write fires the file's triggers. A planted
    trigger that calls a function that is not innocuous is refused, while
    the built-in functions of ordinary agent triggers still run. These
    sites use it:
    - the carried Goose session import (`carry_goose_session`) writes into
      the `sessions.db` that goose runs with. The import used to `ATTACH`
      the seed; it now reads the seed's rows through the hardened
      read-only open and inserts them with bound parameters;
    - the OpenCode session writer, when it rebuilds a trimmed or extended
      session from a stored `opencode.db` that serves as its schema
      template;
    - the Cursor credential copy, which writes `cursorAuth/*` rows into the
      `state.vscdb` in the agent's home;
    - the Chromium cookie writer of `browser-credentials-migration`, which
      writes into a browser profile's `Cookies` store. The grep audit for
      other read-write opens found this site; every other read-write open
      in the workspace is of a database Agent Harbor creates.

    The Goose and OpenCode session writers also read a stored database
    back. They opened that copy read-write, and now open it read-only and
    immutable through `open_foreign_sqlite`, because the staged copy is
    private and nothing else writes it.

    The cost of `quick_check` on a large store was measured for the Cursor
    credential lookup, which reads a few `cursorAuth/*` rows from
    `ItemTable` of a `state.vscdb` that a long-used Cursor profile grows to
    hundreds of megabytes, almost all of it chat state in `cursorDiskKV`.
    `crates/ah-foreign-sqlite/examples/quick_check_cost.rs` builds a
    synthetic 202 MB store of that shape and times the lookup in a release
    build (SQLite 3.39.4 / SQLCipher 4.5.3, Linux, NVMe, 2026-10-20, two
    runs of five). With the whole-file scan the lookup takes 76–80 ms. With
    the scan bounded to `ItemTable` it takes about 0.09 ms, and with no
    scan about 0.05 ms. The whole-file figure is a warm read. The host's
    ZFS cache ignores the request to drop the file from memory, so a cold
    read could not be measured without root. A cold read of the whole file
    on a slower disk costs a full 200 MB read. The scan grows with the
    file, and the lookup runs on every Cursor launch and status check, so
    the lookup now uses a bounded scan, `IntegrityScan::QuickCheckTables`.
    It runs `PRAGMA quick_check('sqlite_master')` and then
    `PRAGMA quick_check('ItemTable')` (SQLite 3.33+). The second verifies
    every page of the table's b-tree, its indexes and its overflow chains.
    It does not check the schema b-tree or the free-page list: SQLite's
    partial check covers the free-page list only when root page 1 is among
    its roots. Every statement on the connection parses the schema, so the
    first check covers it, and with it the free-page list. The scan then
    requires `ItemTable` to be a plain table that can be read under
    `trusted_schema = OFF`. The security property holds for this reader:
    every page its connection parses has been checked before the caller's
    first query, and no other page of the file is read. As with the
    whole-file scan, SQLite parses the schema to compile the first pragma,
    before any check has run; `cell_size_check` covers that parse. A view
    or a virtual table under the checked name would make the bounded scan
    check nothing, so it is refused. An empty table list falls back to the
    whole-file scan. Re-measured with the schema check included (same
    host, five runs), the bounded lookup takes 0.096 ms warm and 0.091 ms
    with the file evicted, against 73 ms for the whole-file scan. The
    tests `test_bounded_quick_check_verifies_the_named_tables_only`,
    `test_bounded_quick_check_refuses_masquerade_and_non_database` and
    `test_bounded_quick_check_checks_the_schema_table` cover it. A corrupt
    page in another table is not read, a corrupt page in the named table
    is refused, a schema b-tree whose keys are out of order is refused
    (it still loads and reads without a scan), and a view, a virtual table
    or a non-database file is refused. The Cursor test refuses an
    `ItemTable` that is a view.
    The read-write opens keep the whole-file scan, because a write can
    touch any page.

    The read-only tests are in
    `crates/ah-foreign-sqlite/tests/hardened_open.rs`. A valid fixture
    opens with every setting in effect. The connection can write no row,
    no schema and no attached file. A planted view that calls
    `sqlcipher_export()` is refused, while an unhardened control runs it. A
    file with one corrupt page fails `quick_check`, and a polling open
    turns the same page into a query error. A non-database file is
    rejected. A view or a virtual table that poses as the `cookies` table
    cannot be snapshotted. The browser cookie sites, the rookie snapshot
    gate, Cursor, the OpenCode session selection and the docset import
    also have regression tests in which a non-database store is refused.
    The OpenCode polling read has one in which a planted `session` view
    that calls `sqlcipher_export()` is refused, with an unhardened control.
    The Goose watcher, the recorder's
    discovery, agy and the resumed-session sources are covered only by
    their existing tests on valid stores.

    The read-write tests are in
    `crates/ah-foreign-sqlite/tests/hardened_write_open.rs`. A valid
    store opens with every setting in effect, is writable, and takes the
    write, and its own trigger, which uses only built-in functions, still
    fires. The write also lands in a store whose owner holds it open in WAL
    mode with frames not yet checkpointed, and the owner's connection sees
    it. A planted trigger that calls `sqlcipher_export()` is refused on the
    insert that would fire it. An unhardened control fires the same trigger
    and exports the whole store into an attached file. `ATTACH` is refused.
    A store with one corrupt page is refused before any write, and it is
    left byte for byte unchanged with no journal beside it. An unhardened
    control writes into the same file. A missing file is not created, and
    a file the process cannot write is refused. The isolation tests cover
    the read-write open in both directions. Each routed site has a
    regression test that fails when the site goes back to a plain open:
    `goose_carry_writes_the_store_through_hardened_open` and
    `goose_session_is_imported_into_a_store_in_wal_use` (carried Goose
    import), `test_trim_uses_hardened_opens_for_the_stored_database`
    (OpenCode writer),
    `test_trim_and_inject_read_the_stored_database_through_hardened_open`
    (Goose writer),
    `test_populate_database_with_credentials_uses_hardened_read_write_open`
    (Cursor) and
    `test_write_cookies_refuses_planted_unsafe_trigger_through_hardened_open`
    (Chromium writer). The planted-trigger tests first check that the
    engine is SQLCipher. On plain SQLite `sqlcipher_export` does not exist,
    so a plain open would fail with the same error and the test could not
    tell the two opens apart.

  - Second condition, enforced by a tripwire (verified on Linux). The
    rule is a property of a process, so `ah_foreign_sqlite::isolation`
    keeps two process-global flags that are never reset.
    `keyed_sqlite_connect_options` and `key_connection` declare the process
    the holder of the history key. Every later foreign open in that process
    fails with `KeyHolderProcess`. A process that has already opened a
    foreign database cannot key a history connection: both helpers refuse
    before the key reaches SQLite. Today no production process keys a
    history connection, so the condition holds trivially.

    The tripwire turns a violation into an error. It does not isolate the
    processes. SDS3 must host the history store in a process that runs none
    of the foreign readers above. Those readers run in the `ah` CLI, in the
    recorder (`ah agent record` and `ah session-file`) and in the in-VM
    local services. If the history store's process also discovers or
    ingests agent sessions, those reads move to a child process. SDS3 must
    also call `declare_history_key_holder` when it unwraps the key, not
    only when it keys a connection. Two later milestones would put a foreign
    read next to the key if they ran in the history store's process. SDS11
    backfills from browser profiles, and SDS12 reads coding sessions from
    agent stores. Their foreign reads run in a child process, or in a
    process that writes only to the SDS4 sealed spool, which needs the
    recipient's public key and not the history key.

- Keyed SQLx options must disable statement logging. SQLx logs the text of
  every statement (target `sqlx::query`), and the `PRAGMA key` text contains
  the key. `keyed_sqlite_connect_options` turns logging off, and so does
  `keyed_any_connect_options` for an `AnyPool` that keys in `after_connect`.
  An `AnyPool` that uses `key_connection` must be built from
  `keyed_any_connect_options`, because `key_connection` cannot see the
  logging settings of the connection it is handed.
  `test_sqlcipher_key_never_reaches_statement_logs` captures every tracing
  event of both pool shapes and finds no key. Its control pool does log
  statements, and there the key shows up. Removing
  `disable_statement_logging()` from either helper makes the test fail
  (falsifying mutations, 2026-10-20).
- Build consequences. On Linux and Windows the build compiles OpenSSL from
  source (`openssl-src`), so it needs perl. The Nix dev shell has it. The Nix
  package builds get it through `nix/workspace-rust-platform.nix`. Windows
  needs a native Windows perl (Strawberry Perl), because OpenSSL's MSVC
  `Configure` refuses the MSYS perl that Git for Windows provides. In CI,
  the composite action `.github/actions/setup-strawberry-perl` installs a
  pinned Strawberry Perl portable zip and checks its SHA-256. It exports
  `OPENSSL_SRC_PERL`, and `scripts/select-native-windows-perl-ci.ps1` then
  verifies that perl is native. The runner images carry no perl. Every
  Windows job that compiles `ah-local-db` runs the action:
  `build-electron-windows`, `test-rust-windows`, and release
  `build-windows-x64` and `build-windows-arm64`. Strawberry publishes no arm64
  build, so arm64 runs the x64 perl under Windows 11's x64 emulation. That
  works because perl only runs OpenSSL's `Configure`; the arm64 MSVC
  toolchain does the compiling. The same requirement applies to **Windows
  developers**. Every Cargo build of the workspace on Windows (`just`
  recipes, `cargo build`, `cargo test`) fails without a native perl, and the
  Reprobuild dev environment (`repro.nim`) does not provision one yet. Until
  it does, a Windows developer installs Strawberry Perl and sets
  `OPENSSL_SRC_PERL` to its `perl.exe` (or puts it ahead of Git's perl on
  `PATH`). **The long-term fix is in Reprobuild's stdlib `perl` package**
  (`repro_dsl_stdlib/packages/perl.nim`). Its only `tarball` realization is
  the cpan source tree, whose executable is `Configure`, so this repository's
  `defaultToolProvisioning "tarball"` cannot get a perl from it. A Windows
  download realization of the Strawberry portable zip there would let
  `repro.nim` declare `perl` for CI and developers alike and retire the
  action. That defect is recorded in `reprobuild-specs/issues/`
  (`2026-10-20-stdlib-perl-tarball-realization-is-a-source-tree-not-a-perl.md`).
  Enabling
  `openssl-sys/vendored` also moves the Linux `native-tls` users (the
  `fastembed` model download) onto the same static OpenSSL. On macOS, setting
  `OPENSSL_DIR` (or both `OPENSSL_LIB_DIR` and `OPENSSL_INCLUDE_DIR`) at build
  time silently replaces CommonCrypto with a dynamically linked OpenSSL. The
  provider assertion in `test_sqlcipher_engine_reports_platform_crypto_provider`
  catches that.

### ☐ Encrypting `daemon.sqlite` (SDS3)

`daemon.sqlite` holds transcripts, prompts and messages in plaintext (the
tables are listed in [Known Defects](#known-defects), item 5). It is encrypted the same way
with a separate **daemon key**. The daemon key is always available to the
daemon, because the daemon cannot run without its database. It protects against
file readers, not API callers. API callers are governed by
[Sensitive-Data-Sources.md](./Sensitive-Data-Sources.md).

Built on Linux (2026-11-17); keyed at daemon start since 2026-11-19; switched on in Linux release builds since 2026-11-30, off in macOS and Windows release builds until their suites pass (below):

- `Database::open_sqlite_path_keyed` opens a database under a SQLCipher key.
  Every connection of every pool the open builds (the read-only currency
  probe, the migration pool, the runtime pool and the read pool) is keyed
  before it runs anything else, with statement logging off. A new file is
  created encrypted. **Amended 2026-12-01 (SDS-AREQ14):** a file that is
  still plaintext (its header is the plain SQLite magic,
  `sqlite_file_is_plaintext`) is never converted by an open: a keyed open of
  one fails with `Error::PlaintextNotConverted`, naming the file, before
  anything touches it. It is converted only by the gated step
  ([Converting an existing database](#converting-an-existing-database-is-a-gated-step-sds-areq14-sds-areq15)).
- **The daemon key does not trip the SDS2 isolation rule (amendment,
  2026-11-17).** `daemon.sqlite` is keyed with
  `sqlcipher::key_daemon_connection`, which keys and proves the key like
  `key_connection` but does not declare the process the history-key holder.
  The rule protects the history key, which SDS4 lets the user lock. The
  daemon key is held by every process that opens `daemon.sqlite`, and it
  protects the file against readers of the disk: a foreign-file exploit in
  such a process could read the same rows through the open connection, and
  could load the key from the OS store as the process itself does, so the
  key adds nothing for it to steal. The recorder, the CLI and the daemon
  all open foreign stores and `daemon.sqlite`; under the rule they could not.
  The exemption holds only while `daemon.sqlite` keeps no history content
  readable with the daemon key alone: its remaining `chat_sessions` rows are
  sealed under the history key hierarchy, and SDS3 moves the history to
  `history.sqlite`. A change that stores history in `daemon.sqlite` outside
  that hierarchy must revisit this rule.
- The daemon key's loader (`history::migration::daemon_database_key_loader`)
  applies the chat-history key's storage policy to the
  `agent-harbor.daemon-db` / `daemon-key-v1` entry, with its own Linux key
  file, `daemon-db.key`, beside `daemon.sqlite`.

The three questions found on 2026-11-17 are settled: decisions 3a (keys
in tests), 3b (convert only when no other process has the file open) and
3c (only the daemon loads the daemon key) in the SDS3 milestone's
"Decisions (2026-11-17)". Decision 3c is replaced by the operator's
decision of 2026-11-24 ([Who loads the daemon key](#who-loads-the-daemon-key)). Tests use [Keys in tests](#keys-in-tests): the
daemon-key loader is built by `ChatHistoryMasterKeyLoader::new`, so a
harness's `AH_TEST_INJECTED_KEYS_DIR` gives it
`agent-harbor.daemon-db.daemon-key-v1.key` in the injected directory, and
a test run without injected keys never reaches the OS store.

**Keying at daemon start (SDS3 step 4, 2026-11-19; on in release builds on
Linux since 2026-11-30, Windows since 2026-12-01 and macOS since
2026-12-06).**

- **The switch.** `ah_local_db::daemon_db_key::keying_enabled` returns
  true in a release build on Linux, Windows and macOS and false in a release
  build on any other platform (`RELEASE_BUILD_KEYS_DAEMON_DATABASE`, a
  compile-time constant; plan step 6: Linux 2026-11-30, Windows 2026-12-01,
  macOS 2026-12-06). A release build follows the platform alone; the
  test hook neither turns it on nor off. A debug build ignores the platform
  and reads only the test hook `AH_TEST_DAEMON_DB_KEYING=1`, which follows
  `TestKeyCustody`: it is read only under `debug_assertions`, and a shipped
  install cannot set it. So every test runs unkeyed unless it asks, and one
  that asks injects its keys and never reaches the OS keystore (decision
  3a). There is no configuration key, so no configuration scope can reach
  an encryption toggle; switching a platform on is a code change to that
  constant. The switch waited until every open item under "Openers outside
  the daemon" below was decided and its openers migrated (manager decision,
  2026-11-19); the items were decided by the operator on 2026-11-24, and
  the steps are in [Plan: switching keying on in release builds](#plan-switching-keying-on-in-release-builds).
- **At start.** Before anything else in the daemon opens the file
  (`daemon::runtime::key_daemon_database`, right after the foreign-database
  helpers are installed), the daemon loads the key
  (`daemon_database_key_loader`, `[history] key-storage`) and opens the file
  through `Database::open_daemon_database`. A new or encrypted file is opened
  keyed. If the key cannot be loaded, the start fails only when the file is
  already encrypted; otherwise it stays plaintext and the daemon logs why.
  **Amended 2026-12-01 (SDS-AREQ14):** an existing plaintext file is opened
  without the key and stays plaintext, on every platform
  (`DaemonDatabaseKeying::LeftPlaintext`); the daemon does not load the key
  for it, and logs that the file is converted only by
  `ah server encrypt-database`.
- **Converting only an unused file (decision 3b).** Since 2026-12-01 this
  is a property of the gated step, not of the daemon's start (SDS-AREQ14);
  the start-time behaviour described here is retired. `encrypt_sqlite_in_place`
  converts a plaintext file only after it holds SQLite's exclusive lock:
  `locking_mode = EXCLUSIVE` set before the first read, then
  `BEGIN EXCLUSIVE`. It waits at most one second (`EXCLUSIVITY_WAIT`) for
  connections that are closing. A connection to a WAL database holds a
  shared lock on the file for as long as it is open, even when idle. So an
  open recorder, CLI or viewer makes the lock fail: the file stays as it
  is, `open_daemon_database` opens it without the key and logs the reason
  (`DaemonDatabaseKeying::LeftPlaintext`), and the next daemon start tries
  again. A file not in WAL mode is never converted, because an idle reader
  holds no lock and cannot be seen; every `Database::open` puts the file in
  WAL mode, so a later start converts it. Holding the lock, the conversion
  checkpoints the file into rollback-journal mode, exports it with
  `sqlcipher_export` and renames the encrypted copy into place. Before it
  releases the lock, it overwrites the replaced inode with a short marker
  that is not a SQLite header. A process that opened the old file during the
  conversion and waited on the lock then fails with "file is not a
  database" instead of writing where nothing reads, and no plaintext page
  stays in that inode. On Windows the connection closes before the rename,
  which the platform refuses while another process has the file open (not
  yet run there).
- **Every open in the daemon process is keyed.** After a keyed open the
  daemon installs the key for that file in a process registry
  (`daemon_db_key::install_daemon_database_key`). From then on,
  `Database::open` and its variants and `open_sqlite_read_only` key every
  connection to that file, whichever opener asks. The about 30 in-daemon
  opens listed below need no key plumbing of their own. The notification
  store, which opens the file with its own `sqlx` pool, gets the same key
  through a connect hook that `ah` installs at start
  (`ah_notification_routing::store::install_sqlite_connect_hook`). An open
  of any other file is unaffected.
- **Children the daemon starts directly are handed the key.** Since
  2026-11-24 this saves them a keystore read; they may also load it
  themselves ([Who loads the daemon key](#who-loads-the-daemon-key)).
  `daemon_db_key::hand_daemon_database_key_to_child` writes the key and the
  file's path into a pipe and sets `AH_DAEMON_DB_KEY_FD` to its read end.
  The read end is made inheritable only in the child, between fork and
  exec, so no other child inherits it. `ah` reads the pipe once at the top
  of `main`, closes it, removes the variable and installs the key. The key
  never appears in an argument, the environment or a file. It is wired for
  `ah vm starting-point` (branch maintenance) and the daemon-hosted
  `ah browser` helpers. **The key is never handed into an agent's sandbox**
  (manager decision, 2026-11-19).
- **An opener without the key fails clearly.** `Database::open` (and every
  variant) and `open_sqlite_read_only` refuse a non-empty file that does not
  start with the plaintext SQLite header when they hold no key for it and
  cannot load it. They
  return `Error::EncryptedWithoutKey`, which names the file and says why
  the daemon key could not be loaded (a sandboxed process, a file that is
  not a daemon database, or the keystore's answer), and they do this before
  anything touches the file:
  nothing is created, migrated or changed. A raw `sqlx` or `rusqlite` opener
  without the key gets SQLite's "file is not a database". A non-empty file
  that is not a database at all is refused the same way. The header is read
  through SQLite's own file layer (its default VFS), never through a plain
  file handle: the daemon opens `daemon.sqlite` many times in one process,
  and on Unix closing any descriptor of a file drops every POSIX lock the
  process holds on it, including the shared lock each of its open WAL
  connections keeps. Another process could then delete `-wal` and `-shm`
  under those connections (stale reads, short reads, a
  corrupted file; `ah-local-db` `tests/in_process_open_keeps_sqlite_locks.rs`).
- **Tests** (amended 2026-12-01 for SDS-AREQ14). In `ah-local-db`,
  `tests/sds3_daemon_db_keying.rs`:
  - the daemon's start-time open leaves an existing plaintext file
    plaintext and serves it, at every start, and an explicitly keyed open
    refuses it and leaves it byte-identical; a new file is created
    encrypted (`a_daemon_start_never_converts_an_existing_plaintext_database`);
  - an opener without the key is refused and the file is byte-identical
    afterwards;
  - an installed key keys every open of that file only;
  - a child handed the key opens the file, and one without it cannot;
  - the switch is off in release builds.

  `tests/sds30_gated_conversion.rs` measures the gated step: each refusal
  (no escrow, an escrow inside the directory or linked into it, an escrow
  with another key, an existing backup path, a file another process holds
  open, a file already encrypted) leaves the database byte-identical and no
  backup; a conversion writes a plaintext backup that passes
  `integrity_check` with every row, then an encrypted file with no plaintext
  that opens under the key, and reports every phase in order; and the
  replaced inode holds no plaintext.

  In `ah-cli`, `tests/sds3_daemon_db_keying.rs` drives `ah server start`
  twice on a plaintext file, which stays plaintext and is served with no
  opener refused; `ah server encrypt-database` refuses without
  `--server-is-stopped` and with an escrow inside the database's directory,
  then converts it with a verified backup; and the next start serves the
  keyed file with no opener refused. The file then reads back under the
  daemon key through the test helper (`tests/common/history_db.rs`, whose
  `ATTACH` of `daemon.sqlite` is now keyed when the file is). The fleet
  hub's start with `--db-path` leaves a plaintext file plaintext and creates
  a new one encrypted.

**Openers outside the daemon (inventory, 2026-11-19; the open items are
decided in [Who loads the daemon key](#who-loads-the-daemon-key)).** About 75
production sites open `daemon.sqlite`. Each route is one of:

- _in-daemon_: keyed by the registry;
- _handed_: a child the daemon starts directly gets the key on the inherited
  pipe;
- _API_: reach the database through a daemon REST or control-socket endpoint;
- _open item_: needs a decision first (numbered below).

| Site                                                                                                                                                                                                                                         | Process                                                                     | Purpose                                                      | Route                                                                 |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------- | ------------------------------------------------------------ | --------------------------------------------------------------------- |
| `daemon/runtime.rs` (`HubDatabase::open`: resource reconciler, salvage, stale-session pass, cloud VM launcher, lease reconciler, presence, operations outbox, crash recovery, command dispatch, pre-warm, safety import)                     | daemon                                                                      | resource, lease, session and operation tables                | in-daemon (done)                                                      |
| `ah-rest-server` `DefaultServerDependencies::build`                                                                                                                                                                                          | daemon                                                                      | the REST server's pool, every table                          | in-daemon (done)                                                      |
| `NotificationStore::open_at_url` (REST server, `queue_writer`)                                                                                                                                                                               | daemon                                                                      | notification routes, inbox, agent queues                     | in-daemon via the connect hook (done)                                 |
| `daemon/account_limits_import`, `_scheduler`, `_sync`                                                                                                                                                                                        | daemon                                                                      | account limit store                                          | in-daemon (done)                                                      |
| `sandbox_jobs` (starting points, cloud VM backend), `access_point::open_fleet_database`, the leak sweeper's branch ledger                                                                                                                    | daemon                                                                      | starting points, leases, fleet tables, intents               | in-daemon (done)                                                      |
| `resume_machinery` ZFS resume, `ah-snapshot-service` take/delete (from `auto_snapshot`)                                                                                                                                                      | daemon                                                                      | `resource_intents`                                           | in-daemon (done)                                                      |
| `ah vm starting-point` (`AH_STARTING_POINT_DB_URL`)                                                                                                                                                                                          | daemon child                                                                | starting-point artifacts                                     | handed (done)                                                         |
| `ah browser internal-run` and the other daemon-hosted `ah browser` helpers (captcha grants, handoff store, site-pack approvals)                                                                                                              | daemon child                                                                | captcha, handoffs, approvals                                 | handed (done)                                                         |
| `ah branch create --branch-id` (reservation ledger), `ah sandbox` jobs (`--notification-drain-database`, branch intents)                                                                                                                     | daemon child                                                                | obligations, intents, queue drain                            | handed (to wire)                                                      |
| `ah agent record` started by the REST executor (`AH_DAEMON_DB_PATH`): live anti-halting, injection claimer                                                                                                                                   | daemon child                                                                | queue writes, peek/claim                                     | handed (to wire) or API (`queue_write`); see 2, 14                    |
| `workspace_enrollment::local_enrollment`, `workspace_db_layer::from_local_database`                                                                                                                                                          | every `ah` process, at configuration load                                   | workspace catalog, configuration fragments                   | open item 1                                                           |
| `RunSessions::open` and `with_database_path`, `session_priority`, `detach` registration                                                                                                                                                      | CLI launchers, detached child, `ah agent record` adopting, `ah agent start` | registering and settling sessions; creates the file          | open item 2                                                           |
| `ah agent start`: `LaunchAccountAffinity`, `limit_rollover`, `prompt_assembly` (virtual files, snapshot), `sub_session_reporting`, monitor bootstrap check, ACP workspace record, `supervisor_notify`, in-process proxy limits               | agent launch process                                                        | account selection, limits, prompt snapshot, parentage, queue | open item 2                                                           |
| `ah credentials status` / `--history` offline store, `hub_view`; `queue_forwarder` direct write; notification hook and `ah agent notifications` file fallback; `session_report::database_holds_session`                                      | CLI, recorder, hooks                                                        | reads and writes when no daemon answers                      | open item 3                                                           |
| `secret_source_consent`, `rest_branch_cmd::resolve_branch_hook`, `config --explain-security`                                                                                                                                                 | `ah agent start`, direct launchers, CLI                                     | `hook_consent` read and write                                | open item 4                                                           |
| `ah branch resources/rm/list/show/delete/exec/enter`, `ah agent branch`, `ah agent workspace` (`open_branch_intent_db`, `recorded_branch_workspace`)                                                                                         | CLI                                                                         | intent ledger, branch workspaces                             | open item 5                                                           |
| `ah workspace` (migrate, enroll, show, and removing an enrollment), `ah extensions options`, `ah credentials verify/refresh-usage`, `ah accounts rotate`, `ah review` limits, `ah session cost`, `ah task` (`open_task_tracking_db_manager`) | CLI                                                                         | many; some create the file                                   | open item 6 (API: account limits, extras defaults, workspaces, tasks) |
| `llm-api-proxy` `DaemonDatabaseSink`, `SessionAccountLedger`                                                                                                                                                                                 | capture wrapper, `/prepare-session` server                                  | limit observations, account switch and park                  | open item 7                                                           |
| `ah agent fs snapshot` (`ah-snapshot-service`)                                                                                                                                                                                               | agent hooks, possibly sandboxed                                             | `resource_intents`                                           | open item 8                                                           |
| `ah agent notification-hook`, `ah agent notifications` (`--database`)                                                                                                                                                                        | in the agent's sandbox                                                      | queue drain, presence                                        | open item 9                                                           |
| `daemon/isolated.rs::live_sessions`                                                                                                                                                                                                          | `ah daemon activate-installed-version`                                      | another isolated daemon's sessions                           | open item 10                                                          |
| fleet-hub NixOS backup (`sqlite3 … VACUUM INTO`)                                                                                                                                                                                             | systemd unit                                                                | backup                                                       | open item 11                                                          |
| standalone `ah-rest-server --database <file>`                                                                                                                                                                                                | standalone server                                                           | its own SQLite file                                          | open item 12                                                          |
| `ah-tui` lineage (`session_events` by native id)                                                                                                                                                                                             | `ah session` views, replay                                                  | read                                                         | open item 13                                                          |
| recorder injection claimer (`agent_injection::open_store`)                                                                                                                                                                                   | `ah agent record`                                                           | queue peek and claim                                         | open item 14                                                          |

The open items, each with its options:

1. **Configuration-time opens in every process.** (a) Load the workspace
   catalog and fragments from the daemon (`GET /workspaces/:id`,
   `/configuration`) and skip the local layer when no daemon answers.
   (b) Have the daemon publish a plaintext, non-sensitive copy of these two
   tables for configuration loading. (c) Hand the key to the processes the
   daemon starts and skip the layer elsewhere.
2. **Direct launches and the launch process.** A recorder started by
   `ah <agent>` runs in the user's CLI, which the daemon did not start.
   (a) Add a daemon "register/settle launch" API, plus endpoints for account
   selection and affinity, prompt snapshots and sub-session parentage, and
   start the daemon on demand (it is already started by `detach`).
   (b) Let a launch obtain the key from the daemon over the control socket
   after peer-credential checks (decision 3c read as "passed the key by
   it"). (c) Hand the key down the daemon → recorder → `ah agent start`
   chain for daemon-started sessions only, with (a) for direct launches.
3. **Offline fallbacks.** (a) Drop them: the command starts the daemon or
   reports that none answers. (b) Keep a read-only plaintext export for the
   offline views. (c) Same as 2(b).
4. **Interactive consent writes.** (a) Consent read and write endpoints on
   the daemon (the prompt stays in the CLI). (b) Same as 2(b).
5. **The local branch ledger in the CLI.** (a) Ledger-backed branch
   list, show, reclaim and allocate endpoints. (b) Route the local `ah branch`
   commands through the daemon's existing `/branches` tree, extended to the
   ledger.
6. **Commands that work with no daemon.** (a) Each uses its endpoint and
   starts the daemon on demand. (b) `ah workspace migrate` becomes a daemon
   command. (c) Same as 2(b).
7. **`llm-api-proxy`.** (a) Make the ingest sink
   (`observations:batch`) the only sink and add an account switch and park
   endpoint. (b) Same as 2(b) for a proxy the launch process starts.
8. **Snapshots from agent hooks.** (a) A daemon endpoint to allocate and
   close an intent. (b) Route the ZFS snapshot itself through the daemon.
9. **Readers in the agent's sandbox.** The key is never handed into the
   sandbox (decided, 2026-11-19). The options are only (a) the launch's
   drain and monitor endpoints always bound, with the file fallback removed,
   or (b) a daemon endpoint.
10. **An isolated daemon's sessions.** (a) Ask that daemon over its control
    socket, and keep it running when it does not answer. (b) Hand the
    installer each daemon's key (it is not their child: unlikely).
11. **The fleet-hub backup.** (a) A daemon backup command that writes an
    encrypted copy. (b) The unit loads the key and uses SQLCipher's
    `sqlcipher_export`. Also on the fleet hub,
    `ah server start --db-path` opens the file for the access point
    (`open_fleet_database`) before the daemon's start-time keying runs. The
    conversion would then see that pool as another process's and never
    run. That open has to move after the keying.
12. **The standalone `ah-rest-server`.** Is a SQLite `--database` keyed, and
    under whose key? (a) Not keyed (it is not `daemon.sqlite`). (b) Keyed
    under its own entry. Separately, its ZFS resume and snapshot paths write
    the resource-intent ledger into the host's `daemon.sqlite`
    (`open_daemon_default`), whatever its `--database` says. That is the
    documented rule ("resource lifecycles reconciled by the daemon use this
    database", `Database::default_daemon_path`), so it is not a defect. It
    does mean a standalone server opens the daemon's file, and then needs
    the key or an API.
13. **Session lineage in the TUI.** (a) An events search endpoint by native
    session id. (b) Read the lineage through `GET /sessions/:id/events`
    session by session.
14. **The recorder's injection claimer.** (a) A daemon peek and claim
    endpoint. (b) For daemon-started recorders, the key handoff (see 2(c)).

#### Who loads the daemon key

Operator decision (2026-11-24, Zahary Karadjov; relayed by the fleet
manager; replaces decision 3c): any Agent Harbor
process of the user that does not run in an agent's sandbox may load the
daemon key from the OS keystore itself, through the same loader as the
daemon (`daemon_database_key_loader`, `[history] key-storage`). A process in
an agent's sandbox never gets the key, neither loaded nor handed, and reaches
`daemon.sqlite` only through the daemon. Decision 3c (only the daemon loads
the key) is withdrawn; the hand-off pipe stays, as a way for the daemon's
children to skip a keystore read, not as the only route. The reasoning of
the SDS2 exemption above already assumes this: a process that opens the
file can load the key as the daemon does.

- **Opening the file loads the key.** When an opener in `ah-local-db`
  (`Database::open` and its variants, `open_sqlite_read_only`, the
  notification store's connect hook) is asked for the daemon's file and the
  process holds no key for it, it loads the key once, installs it in the
  process registry (`daemon_db_key::install_daemon_database_key`) and opens
  keyed. It loads only when the key is needed: the file is encrypted, or it
  is created while keying is on. A plaintext file not yet converted opens
  without the key. A load that fails leaves the error as today
  (`Error::EncryptedWithoutKey`, naming the file); nothing is created or
  changed. Openers that bypass these helpers (raw `sqlx` or `rusqlite`
  pools) are moved onto them. No per-site key plumbing is added.
- **A sandboxed process does not try.** The key's storage is outside the
  sandbox: the Linux key file `daemon-db.key` sits beside `daemon.sqlite`, in
  the daemon directory the sandbox hides (SDS1), and the sandbox profile
  does not reach the OS keystore. A process that knows it runs in an
  agent's sandbox does not call the loader at all, so it never raises a
  keystore prompt; it uses the daemon's endpoints.
- **No opener converts** (amended 2026-12-01, SDS-AREQ14; this said "Only
  the daemon converts", at its start). Converting a plaintext file is the
  gated step ([Converting an existing database](#converting-an-existing-database-is-a-gated-step-sds-areq14-sds-areq15)).
  A process that loads the key, the daemon included, opens an encrypted file
  keyed, or a plaintext one unkeyed, and never converts.
- **A hub also holds the history vault's keys** (HSS-AREQ10). A hub that
  indexes synced chats loads its daemon key and history key as any host
  does, and also unlocks the history vault to open the bundles it is sent
  ([Hub-Synced-Session-Search.md → "The ingestion route"](Hub-Synced-Session-Search.md#the-ingestion-route)),
  so it holds the vault's identity keys and can read every synced chat. It
  refuses a bundle of another vault, and every bundle while its vault is
  locked, writing nothing. The chats it stores are plaintext to it,
  protected at rest only by its disk encryption (LUKS2 under HA). Its
  database keys, like every database key, need an escrow outside their
  database's directory before any at-rest conversion
  ([SDS-AREQ15](#sds-areq15-a-database-key-is-escrowed-outside-its-databases-directory-before-a-conversion-runs)).
  _Approved 2026-12-08 by ZK (does the hub join the history vault as a
  device)._

**Built on Linux (2026-11-24, plan steps 1 and 2; amendments of this
section).** Implementation made five choices the decision left open; each is
part of the rule:

- **Which file is "the daemon's file".** A key is loaded only for a _daemon
  database_ (`daemon_db_key::is_daemon_database`): the process's own
  (`Database::default_daemon_path`: `AH_DAEMON_DB_PATH`, else
  `$AH_HOME/daemon.sqlite`, else the platform's daemon directory with the
  development build's worktree suffix), one the process declared
  (`daemon_db_key::declare_daemon_database`, used by
  `ah daemon activate-installed-version` for another isolated daemon's file,
  item 10), or one it already holds a key for. Files are compared by identity
  (absolute path, directory resolved through symbolic links), never by
  name: a `daemon.sqlite` a test or a tool keeps elsewhere is not the
  daemon's, and loading for it would reach for the user's real keystore
  entry. An encrypted file that is not a daemon database is refused without
  a keystore call.
- **An opener reads an existing key; only a creating `ah` process makes
  one.** An opener of an encrypted file loads with the loader in
  read-only mode (`ChatHistoryMasterKeyLoader::existing_only`): it never
  creates, stores, imports or retires a key, because a key minted for a file
  encrypted under another would not open it, and the daemon would then load
  the wrong one. When the file is being created while keying is on, a
  program that installed the daemon's loader
  (`daemon_db_key::install_daemon_database_key_loader`; every `ah` process
  does at start) may create the key where the policy keeps it, as the daemon
  would. A program without it (the standalone `llm-api-proxy`), or a load
  that fails, creates the file plaintext and logs why; the file then stays
  plaintext until the gated step converts it (SDS-AREQ14).
- **The storage policy is the host's.** The daemon key's loader applies
  `[history] key-storage` from the host's own layers (system, user,
  environment; `ah_cli::config::load_host_config`), in the daemon and in
  every opener, never from a workspace's: the key is one per host, and
  reading a workspace's configuration can itself open `daemon.sqlite`
  (item 1). The daemon previously read the full configuration of its
  working directory. A keystore dialog may appear only for a command a
  person runs at a terminal (`KeystoreInteraction::of_command_line_process`);
  the daemon never asks.
- **One load per file per process.** Concurrent opens wait for the first
  load; a failed load is remembered for the process, so an opener that opens
  the file many times asks the keystore once.
- **A loaded or installed key never converts.** An open that finds the file
  plaintext opens it without the key, even when the process holds one. Since
  2026-12-01 the daemon's start-time open does not convert either
  (SDS-AREQ14).

**The sandbox marker.** A process knows it runs in an agent's sandbox from
`AH_AGENT_SANDBOX=1` (`ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV`).
On Linux every sandboxed workload passes through `sandbox-core`'s setup
helper, which sets it after the caller's environment and after a cleared
environment, so neither an inherited value nor the launcher's environment can
remove it; a path-preserving view (`ah branch exec`/`enter`) is not a sandbox
and does not get it. `container=agent-harbor-sandbox`, which the same helper
has always set, is also read as the marker. The marker only spares a
sandboxed process a futile keystore call; the protection is that the key's
storage is out of reach. macOS sets it as Linux does (below, 2026-12-01);
Windows is below.

**Built on macOS (2026-12-01, SDS3 macOS driver, m3).** Every macOS sandbox
launch path sets the marker after the caller's environment, at the step that
starts the workload, so no caller can drop it: `ah_macos_launcher`'s
`stand_in_command` (the `sandbox-exec` child that `ah agent start` and `ah
sandbox`'s approach 2 run) sets it on the command over the inherited
environment; `launch_in_sandbox` (the in-place `exec`) passes this process's
environment without any earlier value and with the marker last, through
`execve`; and the root snapshots daemon's sandbox launch
(`handle_launch_agentharborfs_sandbox`, approach 1) adds it last to the
request's environment, which is the workload's whole environment after the
daemon clears its own. All three use
`ah_domain_types::agent_harbor_state::mark_agent_sandbox_env` or the same
constant. The daemon's elevated-command path (`handle_run_elevated`, the sudo
broker) is not a sandbox and does not set it. Tests: `ah-macos-launcher`
`tests/sandbox_marker.rs` (both paths, over an inherited `0` and a cleared
environment); `ah-fs-snapshots-daemon`
`the_sandboxed_workload_is_marked_over_the_requests_environment`; `ah-cli`
`macos_sandbox_agent_harbor_state`
`every_macos_launch_path_marks_its_workload_as_sandboxed` (`ah claude` and
`ah sandbox`, both network postures, over a caller's `0`; `--no-sandbox` is
the control).

**The key file was not hidden (found by the measurement, fixed).**
`daemon-db.key` was not in the sensitive-state set, so a sandboxed agent
could read it whenever the key is kept in a file. It is now in
`SENSITIVE_STATE_FILE_NAMES`, and beside an `AH_DAEMON_DB_PATH` database.

**Built on Windows (2026-11-27, SDS3 Windows driver, eli-pc).** The Windows
launcher never set the marker: `ah-sandbox-windows`'s two production launch
paths (`ah_sandbox_windows::run_in_job_object_with_dlls`, used by `ah agent
start`'s sandboxed launch, and `run_in_job_object_with_dlls_and_winfsp_overlay`
/ `_and_safety_net`, used by `ah sandbox`) build the child's environment from
a plain `Vec<(String, String)>` the caller assembles, with no allowlisting
step comparable to Linux's setup helper. Both call sites now push
`AH_AGENT_SANDBOX=1` last, after every other variable the surrounding code
sets, so neither an inherited value nor an earlier push in the same function
can remove it (`crates/ah-cli/src/agent/start.rs`, `crates/ah-cli/src/sandbox.rs`).
`ah-sandbox-windows`'s own `SandboxSession::env_vars()` (a separate,
currently-unused-by-production helper exercised only by
`ah-sandbox-windows-e2e-tests`) does not set it; a caller of that path must
push it itself the same way, since nothing below it does.

**The Windows Credential Manager's reach was measured (found by the
measurement, not fixed; recorded as an issue).** Unlike the Linux sandbox,
which denies a sandboxed process's filesystem reads of files outside the
pre-approved set, the Windows sandbox is a Job Object plus (optionally) DLL
interpose hooking: the sandboxed child runs under the SAME Windows user
token as the launcher (no AppContainer SID, no integrity-level drop, no
restricted token). `ah-sandbox-windows` does implement an AppContainer
profile path (`appcontainer.rs`, `launch_process_appcontainer`), which would
carry a distinct, lower-privilege token, but nothing in `ah-cli` or
`ah-server` calls it: both production launch paths above go through the
plain Job Object path. The DLL interpose shim hooks only the filesystem,
network and process-creation APIs it needs for policy enforcement
(`crates/ah-sandbox-interpose-shim/src/hooks_fs.rs`, `hooks_net.rs`,
`hooks_proc.rs`); it hooks nothing in `advapi32.dll`'s credential API
(`CredReadW`, `CredWriteW`, `CredEnumerateW`). A process with the launcher's
own token can therefore call `CredReadW` directly, with no interception
possible through either boundary, and read back any credential the user's
logon session holds — including a daemon key kept in the Windows Credential
Manager by `[history] key-storage`, regardless of `AH_AGENT_SANDBOX`, which
only this crate's own code consults. Unlike `daemon-db.key` on Linux, a
Credential Manager entry is not a path the Windows sandbox's drive
substitution or WinFsp overlay can hide, because it is reached through an rpc
to a system service, not through the file system at all: the fix Linux used
(`SENSITIVE_STATE_FILE_NAMES`) has no Windows equivalent today. This was
measured by static review of the launch paths and the shim's hook set, not by
writing or reading a real Credential Manager entry (this host's standing
rule against touching the real Credential Manager). No code change follows
from this measurement alone, since it is a platform capability gap, not a
local bug: recorded as
`issues/2026-11-27-the-windows-sandbox-does-not-restrict-credential-manager-reach.org`
for the operator's decision on switching keying on in release builds for
Windows (the plan step 9 openers list, read-side).

#### ECHD-AREQ1: Windows release keying is on; the Credential Manager reach stays open

**Outcome.** `RELEASE_BUILD_KEYS_DAEMON_DATABASE` is on for Windows release
builds, alongside Linux, since 2026-12-01 (plan step 6,
`cfg!(any(target_os = "linux", target_os = "windows"))`;
`ah-local-db` `sds3_daemon_db_keying`
`keying_follows_the_platform_in_release_builds_and_the_test_hook_in_debug_builds`).

**Rationale.** Keying protects `daemon.sqlite` at rest. The Credential
Manager reach gap above is a read-time gap (a sandboxed process with the
launcher's own token can call `CredReadW` directly and read back any
credential the logon session holds, including a daemon key kept there), not
an at-rest one: it does not get worse by turning keying on, and it is not
made better by leaving every Windows `daemon.sqlite` plaintext indefinitely.
Closing it (an AppContainer or restricted-token launch; see the issue below)
is separate, still-open work.

**Observation.** This decision does not close the gap above; the issue it is
recorded in stays open. It also converts nothing at start. Since SDS30
(`89fd6433c2`), a release daemon's start opens an existing plaintext
`daemon.sqlite` as it is and logs why (`Database::open_daemon_database`,
`DaemonDatabaseKeying::LeftPlaintext`; SDS-AREQ14), on Windows as on Linux;
only a new `daemon.sqlite` is created keyed. An existing plaintext file is
converted only by the gated, operator-run `ah server encrypt-database` (an
escrow check outside the directory, backup verification, a progress log):
the gate a prior incident showed was needed, when the hub's unguarded
conversion at start took it down for 53 minutes with no rollback. This
Windows switch was built and tested on eli-pc (`sds3-win-keying`,
2026-12-01) and landed on `agents` after SDS30's gate, on 2026-12-06.

_Approved 2026-12-01 by ZK (switch Windows release keying on now; the
Credential Manager reach stays open)._

**The macOS Keychain was in a workload's reach (measured, fixed); macOS
release keying is on (2026-12-06, SDS3 macOS driver, m3).** On macOS the
daemon key is an item of the file-based login Keychain
(`apple-native-keyring-store`), and a workload can run `security` or `ah`
itself, which the item's access list trusts, so the profile's file rules
are what keep it out of reach. The operator-approved measurement
(2026-12-01, a throw-away `-dev` Keychain beside the login Keychain, deleted
afterwards; the login Keychain and the real `agent-harbor.*` items untouched)
found that an `ah agent start` workload with the network allowed read the
item and could open the Keychain file, and with the network denied could
still open the file; `ah sandbox` reached neither. `configure_macos_launcher`,
the base of both profiles, now denies reading `~/Library/Keychains` of the
account and of `HOME`, and after that change no cell reads the item or opens
the file (SDS-AREQ16 in [Sensitive Data Sources](Sensitive-Data-Sources.md),
which holds the measurement, the tests and the helpers a workload loses).
With the key out of reach, the macOS sandbox marker set (above) and SDS3's
suites passing on macOS, `RELEASE_BUILD_KEYS_DAEMON_DATABASE` is on for macOS
release builds too (plan step 6, `cfg!(any(target_os = "linux", target_os =
"windows", target_os = "macos"))`). As on Linux and Windows, it converts
nothing at start: an existing plaintext `daemon.sqlite` stays plaintext until
the gated `ah server encrypt-database` converts it (SDS-AREQ14), and only a
new file is created keyed. Built on m3 (Darwin 25.5 arm64): the
`keying_follows_the_platform_in_release_builds_and_the_test_hook_in_debug_builds`
assertion was extended for macOS first (red against the unmodified
constant), then the constant changed (green); `ah-local-db`'s SDS3 suites
(`sds3_daemon_db_keying`, `sds3_segment_format_upgrade`, `sds3_migration`,
`sds3_daemon_encrypt`, `sds3_daemon_keyed_open` and the rest) 73/73, `ah-cli`'s
(`sds3_daemon_db_keying`, `sds3_sandboxed_daemon_routes`,
`sds3_foreign_helper`, `sds3_session_writer_helper`,
`session_search_server`) 28/28 with 1 skipped, and `ah-foreign-helper`
`helper_fail_closed` 2/2.

**Openers moved onto the keyed helpers.** Raw `sqlx` openers of the file now
key through `daemon_db_key::keyed_sqlite_connect_options`: `ah agent
monitor`'s queue pool and its endpoint fallback pool, the notification drain's
write probe (`database_accepts_writes`) and `live_sessions` of an isolated
daemon. The notification store's presence reader
(`MonitorPresence::open_read_only`) goes through the store's connect hook,
which `ah` and the standalone `llm-api-proxy` install
(`daemon_db_key::key_sqlite_connect_options_or_log`); a hook cannot fail, so
without a key it opens unkeyed and SQLite refuses the file. Left raw: the
fleet hub's volume check (`hub_selection::sqlite_holds_hub_state`), which
opens the file only after it found the plaintext header and counts an
encrypted file as holding state.

**Tests.** `ah-local-db` `tests/sds3_daemon_db_keying.rs`: a process the
daemon did not start (this test binary again, keys injected, keying on) opens
the encrypted file with no hand-off, loading once for two opens; a process
marked by either marker never calls the loader (a counting loader factory)
and gets `EncryptedWithoutKey`; a plaintext file opens with no load and stays
plaintext; an encrypted file that is not the daemon database is not loaded
for; a file created while keying is on is created encrypted; an installed
key never converts a plaintext file. `ah-cli`
`tests/sandbox_repository_boundary.rs`
`sds3_the_daemon_key_file_is_hidden_and_the_sandbox_is_marked`: in the real
Linux sandbox, in both postures and the release, development and named-daemon
layouts, `daemon-db.key` is unreadable, a sibling control file is readable,
and the agent sees `AH_AGENT_SANDBOX=1`.

**Built on Linux (2026-11-25, plan steps 3 and 4; amendments of this
section).** The daemon endpoints of items 8 and 9 and the fleet hub's backup
made these choices; each is part of the rule:

- **A sandboxed process's own rows go through the session listener.** Items 8
  and 9 are served as REST routes of the daemon on its token-only session
  listener (SDS5), the port a sandbox already reaches with its session
  capability token (`AH_SESSION_TOKEN`, `AH_DAEMON_SESSION_URL`). They admit
  that token and nothing else, on a single-user daemon only, and act only on
  the token's session's rows (`data_auth::is_session_ledger_route`). Unlike
  the data endpoints they admit the token of a session that has ended: the
  session's own monitor must read the end of its stream. No new credential
  was added. A sandbox without a network uplink to the listener has no daemon
  route; there the launch's endpoints are the only routes.
- **Item 9: the drain protocol, served by the daemon.** `POST
/api/v1/session-queue/{reader}` takes the drain endpoint's request and gives
  its answer (`specs/Agent-Notification-Channel.md` § "The drain endpoint"),
  for the two readers that keep no state between requests: `native-hook` (the
  hook's single-shot drain) and `monitor` (the session's own monitor's reads,
  heartbeat, delivery record and withdrawal). The two-phase readers
  (`proxy-inject`, `tui-inject`) remember the batch a peek showed and the last
  claim, which only an endpoint bound for one launch holds; they are not
  served there. The endpoint and the daemon answer with the same code
  (`ah_notification_routing::session_reader`).
- **Which route a sandboxed reader takes.** The launch's endpoint first, as
  before; when it is absent or unreachable, the daemon's route; and otherwise
  nothing: the hook answers its no-op output and the monitor refuses, naming
  the missing route. A process that is marked as sandboxed never takes the
  database route, whether or not the sandbox hides the file. Outside a sandbox
  the database stays the fallback. A hook bound to one session that holds
  another session's token delivers nothing from the daemon's answer.
- **Item 8: the intent of a retained snapshot only.**
  `/api/v1/session-snapshot-intents` commits the intent of a retained ZFS
  snapshot (`POST`; only the exact plan `ZfsProvider::plan_retained_snapshot`
  makes for one operation id: kind `persistent-retained-snapshot`, branch
  `retained-snapshot-<id>`, token `zfs-retained-snapshot-<id>`, the snapshot
  name planned for that branch), reads it (`GET …/{token}`), records its
  identity (`POST …/{token}/allocated`, only the planned name) and closes it
  (`…/terminating`, then `…/terminated` only from terminating, after the
  caller confirmed the snapshot absent). The sandboxed process plans the
  snapshot and makes the ZFS call itself between the two writes
  (`ah_snapshot_service::session_intents`). The intent's token names it, as
  the lease id does for the ZFS daemon: it comes from a fresh operation id,
  only the holder of the `SnapshotRef` has it, and no route lists the ledger.
  An intent of any other kind answers as unknown.
- **No teardown fence across the daemon.** The local allocation holds the
  branch row's write lock across the ZFS call, so stale-owner teardown cannot
  close the intent just before a delayed allocator creates the snapshot. Over
  the daemon the call falls between two requests. A retained snapshot's intent
  is persistent, which stale-owner reconciliation and lease expiry never tear
  down, so nothing races it. A sandboxed snapshot also skips the opportunistic
  leak-GC pass, which reads the ledger; processes outside the sandbox run it.
- **Item 11: the backup command.** `ah server backup-database --db-path <file>
--output <new file>` opens the file read-only as every opener does (it
  declares the file a daemon database, so its key is loaded from the host's
  key storage, read-only) and runs `VACUUM INTO` on that connection.
  SQLCipher writes the copy under the main database's key, so an encrypted
  file's copy is encrypted under the same key and a plaintext file's copy is
  plaintext; the command checks the copy's header against the source's and
  removes a copy that differs. The hub's snapshot unit runs it with the hub's
  `AH_HOME`, `HOME` and `AH_DAEMON_DB_PATH`, which select the same key storage
  as the hub's.
- **The history backup command** (operator decision 2026-11-26).
  `ah server backup-history-database`, with `--db-path` (the
  `history.sqlite`), `--key-file` (its `chat-history.master.key`) and
  `--output` (a new file), copies a hub's `history.sqlite` online, for
  staging a release on a copy of production's
  history. It reads the master key from the named file as it is (no OS store,
  no provisioning, no change to the file) and derives the history key from it
  as every opener does (HKDF of the master key alone, no input from
  `daemon.sqlite`). It opens the file read-only on one connection keyed before
  anything else runs on it, with statement logging off, proves the key opens
  it, and runs `VACUUM INTO` there: one read transaction's snapshot, which in
  WAL mode neither blocks the hub's writers nor is blocked by them. SQLCipher
  writes the copy under the main database's key. The command refuses a
  plaintext source and an existing output, and keeps the copy only if its
  header is encrypted and it opens under the history key with the source's
  schema; otherwise it removes it. The copy is made owner-only. Neither key is
  printed or logged. It uses `VACUUM INTO` rather than the SQLite online
  backup API between two keyed connections, as `backup-database` does: the
  backup API copies pages as they are and needs the two files' cipher
  settings and key material to match, while `VACUUM INTO` writes the copy
  through the source connection's own codec and needs no second connection.
- **Item 11: the access point keys first.** `ah server start` with an access
  point (`--fleet-listen`, or the ACP loop) runs the daemon's start-time keying
  before anything in it opens the file, and the unified server's own keying
  then does nothing: the keying runs once per file per process.

**Tests (steps 3 and 4).** `ah-cli` `tests/sds3_sandboxed_daemon_routes.rs`,
against the real REST application with its session listener over a
`daemon.sqlite` encrypted under a key only the test process holds, with the
real `ah` binary (or the test binary run again) marked sandboxed, keying on
and an empty injected keys directory:
`a_sandboxed_hook_drains_through_the_daemon_without_opening_the_file`,
`a_sandboxed_monitor_streams_and_reports_presence_through_the_daemon`,
`a_sandboxed_snapshot_intent_is_committed_and_closed_through_the_daemon` (the
ZFS call is a stand-in; the ledger rows are real), and
`a_sandboxed_reader_never_falls_back_to_the_file` (a plaintext file the
readers could open: the sandboxed hook and monitor do nothing with it, the
same hook outside a sandbox drains it). `tests/sds3_daemon_db_keying.rs`:
`the_backup_command_copies_the_database_encrypted_under_the_same_key` and
`the_hub_start_keys_a_plaintext_database_named_by_db_path`. The marker, not
the real sandbox, makes these processes sandboxed: the daemon's route needs a
network uplink the suites' static sandbox lacks, and the real sandbox's marking
is measured in `sandbox_repository_boundary.rs`.

**Built on Linux (2026-11-26, plan step 5).** One run with keying on, against
one `daemon.sqlite`, found no opener refused; no opener had to change. `ah-cli`
`tests/sds3_keying_end_to_end.rs`
`the_daemon_a_direct_launch_a_sandboxed_agent_and_an_offline_command_share_one_keyed_file`,
with the debug test hook on and keys injected:

1. `ah server encrypt-database` (the gated step; since 2026-12-01 no start
   converts a file, SDS-AREQ14) encrypts a plaintext file a previous build
   left, and `ah server start` serves on it.
2. A direct `ah claude --non-interactive` launch (the stand-in agent through
   `AH_CLAUDE_BINARY`), in the real Linux sandbox, loads the key itself,
   registers its session in the file, serves its agent's monitor endpoint
   from it and settles the session there.
3. In that sandbox the agent is marked (`AH_AGENT_SANDBOX=1`), reads neither
   key file nor the database, and has no key in its environment. Its
   `ah agent notifications` streams a queued event through the launch's monitor
   endpoint. Its `ah agent notification-hook`, which has neither an endpoint
   nor a daemon route there, does nothing.
4. Then the same two commands run through the daemon's session-queue route,
   with a session token the daemon minted. They run as marked processes with
   an empty injected keys directory. The hook drains its session's queue and
   the monitor streams it.
5. With the daemon stopped, `ah credentials status --json` (offline) loads the
   key itself and reads a window from the file.

The processes outside the sandbox each log their own key load. No sandboxed or
marked process loads the key. The file keeps no plaintext header and no
plaintext row. The run made two choices that are part of the rule:

- **The daemon route serves only a recorded session.** The session-queue
  route admits a live direct session's token (AQ6), but answers only for a
  session recorded in `sessions`. A direct launch's session is recorded by the
  launch, so its own direct session qualifies.
- **A sandboxed direct launch has no daemon route today.** Its agent gets
  a session token only through AQ6's browser session, which is refused for
  every direct launch because the launch registers its session first
  (`issues/2026-11-26-a-direct-launch-gets-no-browser-session-because-the-launch-registered-its-session-first.org`).
  Its hooks use the launch's endpoints. The run plays the launcher's part of
  AQ6 itself for the daemon-route half. `ah agent fs snapshot` is not run (no
  ZFS dataset); its daemon route is the step 3 cell.

The open items under this decision:

| Item                                      | Route                                                                                                                                                                                                                                                                                                                                              |
| ----------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1. Configuration-time opens               | Load the key. Inside a sandbox the local layer is skipped as when the file is absent.                                                                                                                                                                                                                                                              |
| 2. Direct launches and the launch process | Load the key.                                                                                                                                                                                                                                                                                                                                      |
| 3. Offline fallbacks                      | Load the key.                                                                                                                                                                                                                                                                                                                                      |
| 4. Interactive consent writes             | Load the key.                                                                                                                                                                                                                                                                                                                                      |
| 5. The CLI's local branch ledger          | Load the key.                                                                                                                                                                                                                                                                                                                                      |
| 6. Commands that work with no daemon      | Load the key.                                                                                                                                                                                                                                                                                                                                      |
| 7. `llm-api-proxy`                        | Load the key (it runs outside the sandbox).                                                                                                                                                                                                                                                                                                        |
| 8. Snapshots from agent hooks             | Outside a sandbox, load the key. Inside one, a daemon endpoint allocates and closes the snapshot's intent (option a).                                                                                                                                                                                                                              |
| 9. Readers in the agent's sandbox         | A daemon endpoint for the queue drain and presence (option b); the file fallback inside the sandbox is removed.                                                                                                                                                                                                                                    |
| 10. An isolated daemon's sessions         | Load that daemon's key (its own key file on Linux).                                                                                                                                                                                                                                                                                                |
| 11. The fleet-hub backup                  | The unit runs an `ah` command that loads the key and writes the copy with `VACUUM INTO` on a keyed connection, so the backup is encrypted under the same key; `sqlite3` alone cannot read the file. The access point's `open_fleet_database` moves after the daemon's start-time keying (since 2026-12-01 that keying never converts, SDS-AREQ14). |
| 12. The standalone `ah-rest-server`       | Its opens of `daemon.sqlite` (the resource-intent ledger) load the key. Its own `--database` file is not `daemon.sqlite` and stays unkeyed (option a), as today.                                                                                                                                                                                   |
| 13. TUI session lineage                   | Load the key.                                                                                                                                                                                                                                                                                                                                      |
| 14. The recorder's injection claimer      | Load the key (the recorder runs outside the sandbox).                                                                                                                                                                                                                                                                                              |

The "handed (to wire)" rows above (`ah branch create --branch-id`, the
`ah sandbox` jobs, the executor's `ah agent record`) load the key themselves
too, unless they run in a sandbox, where items 8 and 9 apply.

#### Converting an existing database is a gated step (SDS-AREQ14, SDS-AREQ15)

Operator decisions of 2026-12-01 (relayed by agent-upgrades and fsa-mgr).
From pin 25.3 a Linux release daemon converted a plaintext `daemon.sqlite` at
its first start. On the fleet hub that converted 42 GB with no switch, no
backup and no key escrow, took the hub down for 53 minutes, and left no way
back. The conversion is therefore taken out of the start and made a step an
operator runs.

- **No implicit conversion (SDS-AREQ14).** `Database::open_daemon_database`
  and `Database::open_sqlite_path_keyed` never convert. A new file is created
  encrypted while keying is on; an encrypted file is opened keyed; an
  existing plaintext file is opened plaintext by the daemon
  (`DaemonDatabaseKeying::LeftPlaintext`) and refused by an explicitly keyed
  open (`Error::PlaintextNotConverted`). This holds on every platform and in
  every build: the keying switch (`keying_enabled`) decides only how new
  files are created.
- **The step: `ah server encrypt-database --db-path <daemon.sqlite> --backup
<new path> --key-escrow <file>`.** It is run by an operator, in a planned
  window, with the daemon stopped. Nothing runs it automatically. It
  1. checks the escrow (below), before it loads or writes anything;
  2. loads the daemon key through the daemon's loader
     (`daemon_database_key_loader`, `[history] key-storage`) and checks that the
     escrow holds the same key;
  3. takes SQLite's exclusive lock on the database (decision 3b's check: a
     running daemon, recorder or viewer makes it refuse, and the file is
     unchanged);
  4. holding the lock, writes the backup with `VACUUM INTO` to the new path
     (refused if the path exists), syncs it, and verifies it:
     `PRAGMA integrity_check` answers `ok` and every table has the row count
     of the source;
  5. exports the database into the keyed copy (`sqlcipher_export`), checks
     every table's row count in the copy against the source, and only then
     renames the copy into place and overwrites the replaced inode, as
     decision 3b describes;
  6. removes the SDS3 migration's `*.pre-sds3.bak` of the database and its
     sidecars (`ConversionReport::removed_plaintext_backups`). A removal that
     fails is the one error after the rename (`PlaintextBackupLeft`): the
     database is converted, and the error names the file to delete.

  Before step 3 it also refuses (issue #71):
  - while the SDS3 migration's copy of the chat history beside the database
    is not verified (the backup may then hold the only copy of a record).
    That covers a marker reading `sds3 copy unverified`, an older build's
    marker that nothing checked, and a `*.pre-sds3.bak` with no verified copy
    recorded;
  - a `--backup` path that names that backup or one of its sidecars;
  - a `--backup` path inside the database's directory or inside any Agent
    Harbor state, configuration or credentials directory
    (`agent_harbor_state_roots`), where a sandbox reads every file the hide
    list does not name.

  It reports each phase as it starts and ends, with the bytes written and the
  time taken, and the size of the file being written every 30 seconds while
  a phase runs (`ConversionProgress`). A refusal or failure at any step
  before the rename leaves the database byte-identical. The backup is a
  plaintext copy of a plaintext database. It is written readable by its
  owner only (`0600`); the operator keeps it as privately as the database
  itself and deletes it once the converted database has served.

- **Key escrow (SDS-AREQ15).** `--key-escrow` names a file holding the
  daemon key (32 raw bytes or 64 hexadecimal characters, the format of
  `daemon-db.key`). The step refuses when the file is missing or unreadable,
  when its resolved path lies inside the resolved directory of the
  database (where the database's own key file lives), or when it holds a
  different key. The escrow is read only: the step never writes,
  creates or changes it, so a read-only secret mount (agenix's
  `/run/agenix/…`) serves. For the fleet hub, infra escrows `daemon-db.key`
  as an agenix secret encrypted to the host's and the devops keys, and the
  hub module installs the key from that secret (agent-upgrades' deploy
  lane).
- **Workstation escrow: export, then declare (SDS-AREQ15, operator decision
  2026-12-01).** A workstation's key lives in the OS keystore (or its
  `daemon-db.key`), and its escrow is an agenix secret in the infra
  repository, encrypted to the host's and the devops keys; it is never kept
  in dotfiles.
  - `ah server export-key --db-path <daemon.sqlite> --age <recipient>
[--age <recipient>…] --out <file>` loads the daemon key as the daemon
    does and writes it age-encrypted (<https://age-encryption.org/v1>) to
    the recipients, X25519 (`age1…`) or SSH (`ssh-ed25519 …`, `ssh-rsa …`,
    the keys agenix encrypts to), as the 32 raw bytes a `daemon-db.key`
    holds, so the secret agenix installs is a key file. It writes
    `<file>.fingerprint` beside it: `ah-daemon-key-v1:` and the hexadecimal
    SHA-256 of the label `AH/daemon-db/escrow-fingerprint/v1` followed by
    the key. The fingerprint names the key without revealing it (the key is
    256 random bits). Neither file may exist. The key itself is never
    printed or written in the clear.
  - The operator commits both files to infra (the agenix secret and its
    `secrets.nix` entry) and pushes them.
  - `ah server encrypt-database … --key-escrow-declared <file>` (instead of
    `--key-escrow`) accepts that secret without decrypting it. It refuses
    unless the file lies outside the database's directory (resolved), is an
    age file (its first line is `age-encryption.org/v1`), its
    `<file>.fingerprint` is the fingerprint of the key the conversion uses,
    and both files are tracked, unmodified, and in a commit that a
    remote-tracking branch of their git checkout contains (committed and
    published). The fingerprint is the export's claim about the
    ciphertext, which the workstation cannot check; both are written by
    the one export, and the commit is the review point.
  - `ConversionRequest::key_escrow` is a `KeyEscrow`: `File` (the escrowed
    key, compared) or `Declared` (the export, checked as above).
- **Dropping the blind-index tables follows the same rule (SDS-AREQ14,
  SDS30; operator decision 2026-12-01, relayed by fsa-mgr).** No code
  creates, writes or reads `chat_blind_index`, `chat_fts_snapshots` or
  `history_blind_index` any more. Opening `daemon.sqlite` drops them only
  when they are small: their pages total under 64 MiB, measured with
  SQLite's `dbstat` (<https://www.sqlite.org/dbstat.html>), reading each
  table's pages only until the total passes the threshold, so the measure
  itself is bounded. A drop walks every page of a table, so a larger set
  would stretch the start. Larger ones are left in place, and the start
  logs once (at INFO, not as an error) the command that drops them,
  `ah server maintenance drop-legacy-history --db-path <daemon.sqlite>`, and
  that their size is at least the threshold. An operator runs it in a
  planned window, with the server stopped and a backup taken; for the fleet
  hub that is agent-upgrades, after SDS30 lands.
- **Library form.** The step is `ah_local_db::daemon_db_conversion::convert_database`
  (`ConversionRequest`: database, backup, escrow, key, progress sink); the
  command is a thin wrapper, so a hub module or a test drives the same code.

#### Plan: switching keying on in release builds

`keying_enabled` becomes
true in release builds only after these steps, each with its tests:

1. Self-loading in `ah-local-db`: the openers above load and install the key;
   raw `sqlx`/`rusqlite` openers of `daemon.sqlite` move onto them. Tests: a
   process the daemon did not start opens the keyed file with no hand-off; a
   process marked as sandboxed never calls the loader and gets
   `EncryptedWithoutKey`; a plaintext file opens without a key load. Built
   on Linux, 2026-11-24 (above).
2. The sandbox: the daemon key's storage is unreachable from a sandboxed
   agent, measured with the real sandbox (the key file is hidden; on macOS
   and Windows the keystore item is not readable). Linux measured,
   2026-11-24 (above); macOS and Windows not yet.
3. The daemon endpoints of items 8 and 9, with the in-sandbox file fallback
   removed. Built on Linux, 2026-11-25 (above).
4. The fleet-hub backup command and the access point's open after keying
   (item 11). Built on Linux, 2026-11-25 (above).
5. An end-to-end run with keying on: daemon, a direct `ah <agent>` launch,
   an offline CLI command and a sandboxed agent's hooks, against one keyed
   file, with no opener refused. Built on Linux, 2026-11-26 (above): no
   opener refused.
6. The switch: `keying_enabled` returns true in release builds on Linux,
   Windows and macOS. The test hook stays for debug builds.
   Built on Linux, 2026-11-30, Windows, 2026-12-01, and macOS, 2026-12-06
   (after SDS3's suites passed there and the Keychain was put out of a
   workload's reach, SDS-AREQ16):
   `RELEASE_BUILD_KEYS_DAEMON_DATABASE` is `cfg!(any(target_os = "linux",
target_os = "windows", target_os = "macos"))`, tested by `ah-local-db`
   `sds3_daemon_db_keying`
   (`keying_follows_the_platform_in_release_builds_and_the_test_hook_in_debug_builds`).
   Until 2026-12-01 the first start of a release daemon after the update
   converted a plaintext `daemon.sqlite` that no other process held open; the
   fleet hub's start under pin 25.3 converted 42 GB that way. Since then a
   start never converts (SDS-AREQ14): new files are created encrypted, and an
   existing plaintext file is converted only by the gated step.

### ☐ Key storage: remaining work (SDS3)

The OS-store-first policy, the removal of the file mirror on macOS and
Windows, Linux file storage and the removal of the fallback key are delivered
(SDS1, [Key storage](#key-storage)). What remains:

- The daemon key for `daemon.sqlite` follows the same storage policy.
- On macOS, Keychain items are bound to the signed Agent Harbor binaries
  through the trusted-application ACL. Any other same-user binary that asks
  triggers a visible prompt. Dev builds are re-signed on every build, so they
  use separate `-dev` items rather than training the user to click "Always
  Allow". An ad-hoc-signed install (a Nix build) is asked once per update for
  the same reason; that is accepted, and bounded
  ([Keystore prompts and updates](#keystore-prompts-and-updates)).

### Lockable history key

☐ Planned (SDS4).

For sources configured `human-access = "locked"`, the history key is wrapped by
a key derived from the history passphrase (Argon2id). It is held unwrapped only
in daemon memory while unlocked, and wiped after a configurable idle period.

Writes must not need the unlock: backfill, `ah ask` capture, and recording
continue while history is locked.

- Each history database has an X25519 key pair. The public key is stored in
  plaintext. The private key is stored wrapped by the history key.
- While history is locked, new content is sealed to the public key (an
  ephemeral X25519 exchange, HKDF, then AEAD) and queued in an ingest spool in
  `daemon.sqlite`. The spool is applied to `history.sqlite` on the next
  unlock.
- `.ahr` recordings are sealed the same way, wiring the `AHRE` envelope into
  the recorder with a recipient key instead of a symmetric one, so the recorder
  never holds a key that could decrypt past recordings.

### Residual leakage, accepted

File size, page count, WAL growth and write timing remain observable. They
reveal how much history exists and when it changes, not what it says.

### ☐ Tenant-scoped history (FSA12)

Operator direction (2026-11-06, Zahary Karadjov): the OSS deployment is the
single-tenant case of the same model as the commercial platform. Its one
tenant is tenant zero. Data then moves cleanly from the commercial platform
to a local deployment and back, and the commercial platform can be licensed
on-premise. Milestone FSA12 of
[2026-10-21-Fleet-Session-Archive](../milestones/2026-10-21-Fleet-Session-Archive.milestones.org)
implements it. Moving a tenant's data between deployments is specified in
[Tenant-Data-Moves.md](./Tenant-Data-Moves.md) (approved by the operator,
2026-11-24).

**Approved by the operator (Zahary Karadjov) on 2026-11-24**, relayed by
the fleet manager: this section, with the PostgreSQL content store and its
amendments made while building it (search as candidates, then masking,
then ranking; the query compiler; the chat-session seam; the strict owner
of `history_sync_cursors`).

Operator decisions (2026-11-17, Zahary Karadjov), each applied below:

- **The PostgreSQL content store** uses PostgreSQL's own full-text search
  (`tsvector` and `tsquery` with GIN indexes) as the counterpart of SDS3's
  FTS5. Plaintext search on the server is acceptable, because the stronger
  privacy need is mainly local deployments'.
- **One PostgreSQL database per tenant** is an authoritative requirement
  ([Hosted-Tenant-Isolation.md § One PostgreSQL database per tenant](./Hosted-Tenant-Isolation.md#-planned-one-postgresql-database-per-tenant)).
- **Visibility is per member.** Each member sees only their own chats.
  Coding sessions follow the team filter that session search applies.
- **Interim scope.** FSA12 builds the parts that do not depend on SDS3 now.
  On a multi-tenant server the content routes keep answering `501` until
  the PostgreSQL content store exists.
- **Keys: accepted.** Per-tenant history keys on the commercial platform
  arrive with the per-tenant database. The history-key table of the
  2026-11-16 draft (`tenant_history_keys`) stays dropped
  ([Keys](#keys-fsa12)).
- **`pg_trgm` is required** for substring search in the PostgreSQL content
  store (below).
- **Moves from OSS into the commercial platform wait for per-tenant
  databases.** No import path is built into today's shared tables
  ([Tenant-Data-Moves.md](./Tenant-Data-Moves.md)).
- **The database lift between commercial deployments** belongs to the
  platform repo's on-premise migration spec,
  `specs/Platform-On-Prem-Migration.md`. Tenant-Data-Moves.md covers only
  moves between OSS and commercial deployments.

This section is written against the store SDS3 builds (`history.sqlite`,
`Fts5HistoryStore`, [above](#-page-level-encryption-of-the-history-database-sds2-sds3)),
not against the blind index SDS3 removes. Where SDS3 has not settled
something this needs, the section says so.

**The model.**

- In every deployment the history belongs to a tenant, the organization
  (`org_id`). Within a tenant, each chat belongs to one member.
  - A single-user (OSS) server has one tenant, tenant zero
    (`00000000-0000-0000-0000-000000000000`), and one member.
  - A commercial server, hosted or on-premise, has many tenants. Each will
    get a PostgreSQL database of its own. Until then they share one
    database under the forced tenant floor.
  - "The personal history" and "a member's history in a tenant" differ only
    in the tenant and member a request resolves to. A single-user server
    therefore behaves as it does today.
- The tenant and the member come from the request's credential, as the
  tenant middleware resolves them, and never from a parameter:
  - the tenant is the `TenantContext`: tenant zero on a single-user server,
    the credential's organization on a multi-tenant one;
  - the member is the authenticated platform user (a JWT's `sub`, or the
    hosted browser session's user), as FSA11 attributes reads. On a
    single-user server it is the deployment's one user.

**Visibility.**

- **A member's chats** are visible to that member only. That covers
  backfilled chats, `ah ask` consultations run outside a recorded session,
  the adapter sources' conversations, and their sync state. Other members
  of the same organization, its owners included, do not see them. A
  consultation run inside a recorded session is part of that session's
  recording ([§5.2](#52-coupling-with-in_agent_shell---private-and-ahr-recordings))
  and is visible as the coding session is.
- **Coding sessions** are the tenant's recorded sessions (the FSA5 session
  index). They are listed to the caller exactly as
  `GET /api/v1/search/sessions` lists them: the caller's tenant, and the
  caller's team where teams scope sessions
  (`existing_session_ids_for_team`).
- Every history row carries an owner, `owner_user_id`:
  - a member's row (a chat, a conversation of an adapter source, a
    sync-state row) carries the member's platform user id;
  - a row of the tenant as a whole carries `''`. Only coding sessions are
    such rows, and the team filter scopes them;
  - on a single-user server every row carries `''`, because the deployment
    has one user and no platform user id. A key column must be
    `NOT NULL`, so the empty string stands in for that user. A move maps
    the chats owned by `''` to a member
    ([Tenant-Data-Moves.md](./Tenant-Data-Moves.md#identity-mapping)).
- On PostgreSQL:
  - The transaction is signed for the organization and for the member, as
    the hosted vault signs its transactions (`begin_vault_tx`), and, as
    there, it re-checks inside that transaction that the member holds an
    active `org_members` row in an active organization (manager decision
    2026-11-17): access tokens outlive membership changes. A removed member
    is refused (`MembershipInactive`, `403`).
  - Each history relation carries the forced tenant floor. It also carries
    a RESTRICTIVE policy for the request role,
    `owner_user_id = '' OR owner_user_id = current_user_id()`. On a
    relation that never holds a coding session (the sync-state tables
    below) the policy is `owner_user_id = current_user_id()`.
  - A CHECK refuses `''` on every row except a coding session's. A member's
    row can therefore never become tenant-wide.
  - A single-user server on PostgreSQL (the single-owner hub,
    `DeploymentMode::SingleUser` over a PostgreSQL URL) writes its rows under
    its owner principal, `single-user` (`SINGLE_OWNER_PRINCIPAL`, the id its
    executor enrollment, badges and placement already anchor the owner to),
    and the CHECK stays strict (manager decision 2026-11-17). The store maps
    the single-user scope to it on PostgreSQL (`for_scope`). No `''` row
    exists to migrate: the PostgreSQL relations carried the CHECK from the
    migration that created them. Until SDS3's PostgreSQL content store
    existed, the chat-history store did not open over PostgreSQL at all (its
    content schema is SQLite's), so the single-owner hub's chat-history
    routes failed to open the store. Since 2026-11-19 they are served by the
    content store below, under the owner principal; the hub's coding
    sessions are its tenant's rows (`''`), and it has no team filter.
  - Together these follow the class R pattern with owner policies that the
    organization vault uses.
- Every query names both the tenant and the owner. On PostgreSQL the
  policies admit only that tenant's and that member's rows even when a
  predicate is missing. The explicit predicates stay anyway: SQLite has no
  row security and must behave the same, and the predicates let the planner
  use the indexes that start with them.
- Background work runs per tenant under the same rule: catch-up indexing
  and a move's import. No statement spans two tenants.

**Routes.**

- `open_store_for_state` is replaced by opening the store for the request's
  tenant and member. ✓ `open_store_for_tenant`
  (`crates/ah-rest-server/src/handlers/chat_history.rs`): the tenant is the
  request's `TenantContext`, the member a multi-tenant REST credential's
  platform user, and every principal of a single-user server is its one user
  (`''`). A multi-tenant credential that names no user (an `AhSdkToken`) has
  no member and is refused `403`. A store over SQLite refuses any scope
  other than tenant zero's one member, also `403`
  (`EncryptedChatHistoryStore::for_scope`). The coding sessions a request
  indexes before it answers (`index_recorded_sessions`) are its tenant's.
- On a single-user server every route behaves as today, as tenant zero's
  one member.
- On a multi-tenant server, every route of `/api/v1/chat-history/*` and the
  read routes of `/api/v1/history/*` serve the caller's own chats and the
  coding sessions of the caller's tenant and team from the PostgreSQL
  content store below, under FSA11's rules
  ([Sensitive-Data-Sources.md § "Read budgets on a multi-tenant server"](./Sensitive-Data-Sources.md#read-budgets-on-a-multi-tenant-server)):
  each (organization, user) has its own budget, content is always masked,
  and each read is audited in the organization's chain under the user's
  pseudonym. (Amended 2026-11-19, FSA12 code phase after SDS3: the `501`
  these routes answered until the content store existed is gone.)
  - The request's principal is attributed to its tenant and user before
    the read begins, as session search attributes it
    (`DataPrincipal::attributed_to_tenant`), so the member the store is
    scoped to is the authenticated user and not the deployment's one user.
  - A multi-tenant server over SQLite (a test configuration; a SQLite
    database holds tenant zero's one member only) refuses every member
    with `403`, as `EncryptedChatHistoryStore::for_scope` refuses any other
    scope there. Only a server over PostgreSQL serves members.
  - The team filter is the session search's
    (`existing_session_ids_for_team`): the store asks it which coding
    sessions the caller may see before it lists, searches or returns one
    (`CodingSessionGate`). A multi-tenant request without a team context
    sees no coding session.
- `POST /api/v1/history/sync` and `GET /api/v1/history/screen-activity/search`
  remain daemon-only. The adapters run with the daemon's vault credentials
  (SDS9), and the screen-activity archive belongs to the workstation
  (SDS16). A multi-tenant server keeps refusing `sync` with `501`; the
  refusal is now the sync route's own, no longer the store's.

**The PostgreSQL content store (decided 2026-11-17: PostgreSQL full-text
search).** SDS3 settles the store for SQLite: a SQLCipher `history.sqlite`
searched with FTS5. Its PostgreSQL counterpart, built after SDS3:

- **The `conversations` relation** (migration
  `20261120000100_history_content_store`; `PgContentStore`,
  `crates/ah-local-db/src/history/pg_store.rs`). It has the columns of
  SDS3's `conversations` plus `org_id` and `owner_user_id`. (Amended
  2026-11-19, code phase:)
  - SDS3's `seq` is not carried: it is FTS5's external-content rowid, and
    PostgreSQL keeps the search vector in the row itself. The key is
    `(org_id, owner_user_id, id)`, led by the tenant and the owner like
    every key of the sync-state tables.
  - One more column, `record`: the chat-session record of a row of Agent
    Harbor's own sources (`llm-chat-history`, `session-history`), the
    counterpart of the `chat_sessions` row SDS3 keeps in `history.sqlite`
    beside the conversation. It is the same `AHZ1` zstd frame, of the
    record's JSON (columns, summary, payload, source capture), and `NULL`
    for an adapter source's conversation. The chat-session seam
    (`ChatSessionStore`) reads and writes it, so the relation can replace
    `chat_sessions` for chats on PostgreSQL.
  - A CHECK refuses `''` as the owner except on a `session-history` row,
    and `org_id` must not be empty.
  - The payload is zstd-framed, as in SDS3, with no per-row AEAD
    ([Keys](#keys-fsa12) below says why).
  - Coding sessions are rows of the same relation, as in SDS3 (the
    `session-history` source), with the owner `''`. The owner policy admits
    them, and the team filter scopes them. They are written in a
    transaction signed for the organization alone
    (`Database::begin_tenant_tx`), the one the session index's writers
    already hold: such a transaction has no member, so the owner policy
    admits exactly the tenant-wide rows there.
  - The relation replaces `chat_sessions` and `chat_blind_index` on
    PostgreSQL, and so it also replaces the multi-tenant server's FSA5
    session index (amended 2026-11-19, code phase): an index entry is the
    tenant's `session-history` row (`PgSessionIndex`), with two more
    columns, `index_source_seq` (the recording sequence the entry covers,
    as on SQLite) and `content_hash` (the SHA-256 of the entry's payload,
    the guard of an append's compare-and-set). A CHECK keeps both on the
    tenant's `session-history` rows only. The index's operations
    (`prepare`, replace, append, delete, the entry, its sequence, the
    backlog, search and excerpt) run on that row, in the caller's signed
    tenant transaction or one the index signs for the entry's tenant, and
    keep the FSA5 rendering, merge, ranking and excerpts. A search's
    candidates are the entries whose folded title or body holds every
    probe the SQLite indexes look up (each query word, or its 3-grams), as
    a `LIKE` pattern the trigram index serves, the most recently active
    first, capped as before; the shared ranker verifies each.
    `GET /api/v1/search/sessions` and the excerpt route keep FSA11's
    budgets, masking and audit, which are the routes', not the index's.
  - This build no longer reads or writes the sealed index of
    `20261028000100_chat_history_session_index` on PostgreSQL
    (`chat_sessions`, `chat_blind_index`, and `chat_history_meta`, which
    held only its key salt). The migration leaves those tables in place,
    still converged as before, because an earlier release on the same
    database still writes them ([Database-Migrations.md](../docs/Database-Migrations.md)
    rule 8); dropping them needs a flatten. The new entries are derived
    data: the index's catch-up finds every session without an entry on
    `conversations` in the backlog and builds it from the recording. So the PostgreSQL history needs no
    master key: `EncryptedChatHistoryStore::open_for_session_index`
    refuses PostgreSQL, and a server over PostgreSQL never loads the key
    for the history.
  - An adapter conversation's id is minted as on SQLite, a MAC of its
    platform identity, but under a constant key: the relation keeps the
    platform identity in the clear in its own columns, so a secret key
    would hide nothing (SQLite keeps it in `history_meta`,
    `Fts5HistoryStore::adopt_adapter_id_key`).
- **Search.**
  - Words: a stored `tsvector` over the title (weight A) and the body
    (weight D), under the `simple` configuration with `unaccent`, which
    stands in for FTS5's `unicode61 remove_diacritics 2`. It is indexed
    with GIN and queried with `tsquery`: phrases with `<->`, prefixes with
    `:*`.
    - `unaccent()` is `STABLE` (it looks its dictionary up), and a stored
      generated column and an expression index need an `IMMUTABLE`
      function. The migration therefore wraps it:
      `ah_history_unaccent(text)` calls the extension's `unaccent` with its
      dictionary named by schema, and `ah_history_fold(text)` is
      `lower(ah_history_unaccent(text))`. This is the documented way to
      index `unaccent`
      (<https://www.postgresql.org/docs/current/unaccent.html>).
    - The query's words reach SQL in their own case and are folded there by
      the same functions as the stored text, so both sides fold alike. Case
      folding of letters outside ASCII follows the database's collation: a
      database created with the `C` collation folds ASCII letters only
      (`Ω` and `ω` stay apart there), where FTS5 folds every letter. A
      deployment that serves non-Latin histories creates its database with
      a UTF-8 locale.
  - Substrings, the counterpart of FTS5's `trigram` table: a `pg_trgm` GIN
    index over the folded title and the folded body
    (`ah_history_fold`). The content store requires the `pg_trgm` and
    `unaccent` extensions (operator decision, 2026-11-17, for `pg_trgm`).
    Both are contrib extensions that ship with PostgreSQL and are trusted
    since PostgreSQL 13, so every PostgreSQL deployment that serves the
    content store, hosted or on-premise, must provide them, and the
    migration login needs `CREATE` on the database to install them.
  - **Candidates, then masking, then ranking (amended 2026-11-19).** SQL
    only admits candidates. A conversation is a candidate when every term
    of the query matches it through its `tsquery` or through its folded
    `LIKE` pattern (`%word%word%…%`, the term's words in order) over the
    title or the body, which the trigram index serves. The candidates are
    read newest first (`activity DESC, id`), at most
    `MAX_SEARCH_CANDIDATES`, as `admissible_ids` caps SDS3's. Masking and
    then ranking run in memory over the candidates, with SDS3's own ranker
    (`rank_with_fts5`: `bm25()` with the title weight and the substring
    weight, times recency) and SDS3's snippet. This replaces "Ranking:
    `ts_rank_cd` with the title weight, times recency", because:
    - masking is per reader and must come before ranking (below). A
      `ts_rank_cd` in SQL ranks the unmasked text, so a secret the reader
      may not see would still decide the order, and a hit on it would
      still count;
    - one ranker gives both dialects the same order for the same corpus,
      which the equivalence test asserts, where `ts_rank_cd` and `bm25()`
      would differ;
    - the `LIKE` arm keeps the candidates a superset of what FTS5 matches.
      PostgreSQL's default parser keeps a host name, an e-mail address, a
      file path or a decimal number as one lexeme (`example.com`), where
      FTS5's `unicode61` splits it into words, so a `tsquery` alone misses
      conversations FTS5 finds. The ranker then drops every candidate FTS5
      would not match.
- **The query compiler.** `history::query` compiles to the FTS5 grammar
  today. It gains a PostgreSQL target (`HistoryQuery::postgres_terms`, one
  `PostgresTerm` per term): a `tsquery` (the term's words as quoted
  lexemes joined by `<->`, the last one with `:*` for a prefix) and a
  `LIKE` pattern (the words in order between `%`), both folded in SQL. The
  `MIN_PREFIX_CHARS` rule is the parser's, so it is the same for both
  targets; `MIN_SUBSTRING_CHARS` gates only FTS5's trigram arm, since the
  `LIKE` arm stays correct for a shorter term, though no index serves it. The two must
  find the same conversations for the same query (the same hits; the order
  can differ, because `bm25()` weighs a term by the candidates it ranks),
  and an equivalence test proves it (`chat_history_tenant_scope_pg`), as
  `test_history_store_fts5_search_matches_previous_blind_index_results`
  proved SDS3 against the blind index.
- **Masking** stays per reader, after decryption and before display or
  ranking, as SDS3 applies it to its candidates.
- **The chat-session seam on PostgreSQL** (amended 2026-11-19). The
  content store serves the seam's reads (sessions by id, listings, the
  structured listing, search and facets, counts and sizes) from the
  `record` column, newest first, at most `MAX_SCAN` records a read. A chat
  is written as the member's row, replaced whole by the next write of the
  same id. On a multi-tenant server, the backfill's sync state machine,
  bundle import and export and `ChatSessionStore::sync_state` are not
  served and answer `InvalidArgument`: the backfill does not run on a
  multi-tenant server ("Sync state" below), and a move imports the sync
  state with the rows. So there `GET /api/v1/chat-history/status` lists no
  backfill cursor until a move writes them.
- **A single-owner hub on PostgreSQL serves them** (HSS6; session-search-mgr,
  2026-12-06; follows from the operator decisions HSS-AREQ1 (OSS hub first)
  and the fleet hub HA move to PostgreSQL (FHA); fsa-mgr and hub-ha may
  object). On a single-owner hub PostgreSQL replaces SQLite, so refusing
  import there would remove session import from the HA hub. On a hub in
  the single-owner PostgreSQL mode (`ServerConfig::with_single_owner_postgres`,
  which sets `DeploymentMode::SingleUser`; the store reads it from its
  database handle, `Database::is_single_owner_postgres`, so nothing else
  is threaded to it) the content store serves bundle import
  (`import_target`, `upsert_imported_session`, `bundle_session_ids`) and
  the sync state (`sync_state`, `apply_envelope_page`, `store_sync_read`),
  with the same results as the SQLite store: the same cases run against
  both stores, and their hits and order agree. Every statement still names
  the tenant and the owner and runs in a transaction signed for both, as
  FSA12 requires. On any other PostgreSQL database (a multi-tenant server,
  `DeploymentMode::MultiTenant`) they keep answering `InvalidArgument`, for
  the reason above.
  - **How.** The sync state's statements are the SQLite store's own
    (`chat_history::sync`, `status`), made portable: numbered placeholders,
    and every `ON CONFLICT` target led by `org_id, owner_user_id`, the
    PostgreSQL keys. The chat records are the member's `conversations`
    rows, so a chat write on such a hub resolves its stored session by the
    account rule of
    [Chat-History-Sync-State.md](./Chat-History-Sync-State.md) §6.4 and
    keeps its account row, label and sync row, as `upsert_session` does on
    SQLite. A listing envelope is kept as an unsealed `AHZ1` frame, since
    nothing is sealed on PostgreSQL ("At rest" below). Each operation holds
    a transaction-scoped advisory lock of the member, the counterpart of
    SQLite's `BEGIN IMMEDIATE`, so a listing page and a read of one member
    never interleave. The open-time duplicate merge and seeding do not run
    there: every write keeps its session's sync row, and a chat stored
    without one is linked by its next listing and read.
  - **At rest.** On such a hub the rows are not page-encrypted the way
    `history.sqlite` is. The protection at rest is the encrypted volume
    (LUKS2) under the data directory, the WAL and the backup staging, plus
    pgBackRest's encrypted backups, with no database-level encryption: the
    operator's choice for the fleet hub's HA setup
    ([Durable-Execution-State-and-HA.md §10, FHA-AREQ6](./Durable-Execution-State-and-HA.md#10-hub-high-availability-on-postgresql)).
  - **Not decided here.** This single-owner path does not decide how a
    multi-tenant server stores a tenant's history. That direction stays one
    PostgreSQL database per tenant (above, and
    [Hosted-Tenant-Isolation.md](./Hosted-Tenant-Isolation.md#-planned-one-postgresql-database-per-tenant)).
- **`history_sync_cursors`** has the two leading columns and is the
  member's: its owner is never `''` and its owner policy is the strict
  one, because no coding session has a sync cursor
  (Hosted-Tenant-Isolation.md listed it with the `''` predicate; amended
  there too).
- What this store does not hide: the history's words are stored in the
  clear in the database, in both the `tsvector` and the body. On a
  commercial server, the protection at rest is the database's own
  encryption ([Keys](#keys-fsa12)).

**Sync state.** These tables record where each provider account's backfill
stands ([Chat-History-Sync-State.md](./Chat-History-Sync-State.md)):
`chat_backfill_cursors`, `chat_sync_conversations`, `chat_sync_listings`,
`chat_sync_accounts`, `chat_sync_account_throttle`, `chat_accounts` and
`chat_session_aliases`. Today the store creates them on SQLite only.
SDS3 moves only the conversations, their FTS5 indexes and
`history_sync_cursors` into `history.sqlite`
([Local-Mode.md](./Local-Mode.md) §3.2), so these tables stay in
`daemon.sqlite`. Each is one member's state: a provider account is
imported by a member. Under FSA12:

- ✓ On PostgreSQL migration `20261117000100_chat_history_sync_state_tenancy`
  creates each table with `org_id text NOT NULL` and
  `owner_user_id text NOT NULL CHECK (owner_user_id <> '')`. They are the
  first two columns of its primary key and of every unique key (also of
  `chat_sync_listings`' foreign key to its conversation). `chat_accounts`'
  SQLite `GLOB 'archived:[1-9]*'` is the anchored regular expression
  `~ '^archived:[1-9]'` there. Each table gets the forced tenant floor, the
  owner policy `ah_history_owner`, and a class R entry in the registry
  ([Hosted-Tenant-Isolation.md § Planned: tenant-scoped history](./Hosted-Tenant-Isolation.md#-planned-tenant-scoped-history-fsa12)).
  Every statement over these tables on PostgreSQL runs in a transaction
  signed for the organization and the member
  (`Database::begin_tenant_member_tx`, through the tenant-context provider's
  `establish_member`, which the hosted provider implements with the
  platform's signed user context).
- ✓ On SQLite the migration of the same version creates each absent table in
  the shape the store creates, as `20261028000100` did. It adds
  `org_id TEXT NOT NULL` with tenant zero as the default, and
  `owner_user_id TEXT NOT NULL DEFAULT ''`. The keys stay as they are,
  because changing a key is not backward compatible
  ([Database-Migrations.md](../docs/Database-Migrations.md) rule 8). A
  SQLite database therefore holds the sync state of tenant zero's one
  member only, and the store refuses to open for any other there
  (`EncryptedChatHistoryStore::for_scope`). Since the migration, the tables
  exist on every daemon database, before the store first opens; a store
  opened over an unmigrated pool still creates them, and adds the two
  columns with the migration's text.
- ✓ Every statement of the store over these tables names the tenant and the
  owner (`org_id = ? AND owner_user_id = ?`, bound from the store's
  `HistoryScope`), and every insert writes them: `chat_history/sync.rs`,
  `status.rs`, `profile_throttle.rs` and the cursor statements of
  `chat_history.rs`. A row of another tenant or member copied into a SQLite
  file is therefore neither read nor changed by the store. The open-time
  merge and seeding run before a store is scoped, for tenant zero's one
  member, the only scope a SQLite database holds.
- The backfill does not run on a multi-tenant server, because it needs the
  member's browser profiles (§6). There a tenant data move writes the
  tables, and the status route and the sources route read them, once the
  content routes are served.
- On a single-owner hub on PostgreSQL the store reads and writes these
  tables as it does on SQLite, scoped to the hub's one organization and
  member ("A single-owner hub on PostgreSQL serves them" above; HSS6;
  session-search-mgr, 2026-12-06; follows from the operator decisions
  HSS-AREQ1 (OSS hub first) and the fleet hub HA move to PostgreSQL (FHA);
  fsa-mgr and hub-ha may object). The multi-tenant refusal above is
  unchanged.
- `chat_fts_snapshots` gets no PostgreSQL version, because SDS3 removes it.
  SDS3 also moves the SDS9 adapter tables (`history_conversations`,
  `history_blind_index`) and the SDS8 `history_sync_cursors` into
  `history.sqlite`. Their PostgreSQL form is the `conversations` relation
  above, together with a `history_sync_cursors` relation that has the same
  two leading columns.

**`org_id` in a tenant's own database.** When each tenant has its own
database, `org_id` stays as a **constant** column, not an implicit one.
Every row of a tenant's database holds that tenant's id. The forced floor
keeps it so: the connection to a tenant's database is signed for that
tenant alone, and the floor's `WITH CHECK` refuses a row of any other
tenant. The constant column is kept, rather than dropped, for four reasons:

- One migration set, and the same SQL, then serve all four deployments: the
  shared hosted database of today, a tenant's own database, a single-tenant
  on-premise PostgreSQL, and SQLite. Today that last case is tenant zero's
  defaulted column.
- Moving a tenant out of the shared database into its own is a copy of the
  rows `WHERE org_id = $tenant`, with no schema conversion.
- A row copied from another tenant's database is refused, not silently
  adopted.
- The tenant floor, its boot checks and the cross-tenant tests remain valid
  as defense in depth inside each database.

The cost is the column's bytes in each key. On the sync-state tables, which
have one row per conversation or account, that cost is small. It is not
small on a per-token index
([the 339-bytes-a-row issue](../issues/2026-11-07-the-session-index-blind-index-costs-339-bytes-a-row.org)); the FTS
relations above therefore carry `org_id` only on their content rows, not
inside the GIN or trigram indexes.

`owner_user_id` is not constant in a tenant's database, because a tenant
has many members.

<a id="keys-fsa12"></a>**Keys.**

- **Tenant zero.** Its history key is the daemon's master key
  (`agent-harbor.chat-history` / `master-key-v1`,
  [Key storage](#key-storage)). It does not change. A single-user
  deployment provisions, stores and loads it exactly as it does today, and
  its existing history opens as before. Under SDS4 the history passphrase
  wraps this same key. Under SDS3 it protects `history.sqlite` through
  SQLCipher. How SDS3 derives the SQLCipher key from it is not settled:
  `Fts5HistoryStore::open` takes the key as a parameter, and SDS3's daemon
  wiring, which would choose it, is not done. FSA12 requires the derivation
  to come from this key.
- **A commercial tenant.** Its history key is the key of its own
  database's encryption at rest. On PostgreSQL that is the counterpart of
  SQLCipher's page encryption, and so it also replaces per-row AEAD there.
  - Custody is the platform's key management by default.
  - A tenant may choose a holder the platform cannot read: an AgentHarborOS
    confidential VM that runs the tenant's database
    ([Sensitive-Store-Key-Custody.md § "An AgentHarborOS confidential VM as holder"](./Sensitive-Store-Key-Custody.md#an-agentharboros-confidential-vm-as-holder)).
  - That is the reason for a database per tenant.
- **Until each tenant has its own database,** per-tenant keys on the
  commercial platform are not built.
  - In a shared database, sealing each row under its tenant's key would
    protect nothing: the same row's words are in the clear in its
    `tsvector`.
  - The shared database's at-rest protection is the platform's storage
    encryption. The FSA5 index entries are no longer sealed there: they are
    rows of the content store (amended 2026-11-19). The sync envelopes that
    a move would write stay sealed under the server's configured history
    key.
  - This narrows FSA12's deliverable "the history keys are per tenant" on
    the commercial platform. The operator accepted it on 2026-11-17:
    per-tenant history keys arrive with the per-tenant database, and the
    history-key table of the 2026-11-16 draft (`tenant_history_keys`)
    stays dropped.
- Not settled here: the platform's key management for tenant databases,
  and rotation. The confidential-database work owns them
  ([Hosted-Tenant-Isolation.md](./Hosted-Tenant-Isolation.md#-planned-one-postgresql-database-per-tenant)).

**Tests.**

- SDS3-independent (now):
  - the PostgreSQL migration through the real request login, with two
    tenants and two members of one tenant. Each sees only its own
    sync-state rows: another tenant's rows, and another member's, are
    neither read nor written. The boot posture check covers each new
    relation. (`ah-rest-server` tests `chat_history_sync_state_tenant_pg`
    and `hosted_rls_boot::hosted_chat_history_sync_state_is_isolated_per_tenant_and_member`;
    the boot check's drift refusals in
    `hosted_rls_boot::hosted_server_refuses_drifted_signed_request_tenant_relation`.)
  - on SQLite, a write for any tenant other than tenant zero, or any member
    other than `''`, is refused. (`ah-local-db` test
    `chat_history_sync_state::test_sqlite_sync_state_is_tenant_zero_members_only`,
    which also proves the predicates: a row of another scope copied into the
    file is neither read nor changed; and
    `handlers::chat_history::tests::test_sqlite_history_refuses_a_request_of_another_tenant`
    for the route's `403`.)
  - on a multi-tenant server, every content route still answered `501`
    until the content store below (replaced 2026-11-19: over SQLite a
    member is refused `403`, `session_search_server::search_is_scoped_to_the_callers_tenant`).
  - on a single-user server, the existing suites pass unchanged.
- After SDS3 and the PostgreSQL content store: two tenants on PostgreSQL,
  through the real request login. For each tenant, every route of both
  trees returns only that tenant's rows, and of a member's chats only that
  member's. The other tenant's ids answer as missing ones. The `tsquery`
  and FTS5 equivalence test passes.
  (`ah-rest-server` test `chat_history_tenant_scope_pg`: the content
  store's reads of both seams, which every route of both trees serves,
  through the real request login in signed transactions, with the
  catalog posture of the two relations; the boot check's drift refusals in
  `hosted_rls_boot::hosted_server_refuses_drifted_signed_request_tenant_relation`.)

### ✓ Filter language and advanced search in the history sidebar

> **Implementation status (2026-10-20):** implemented by milestones HSF1–HSF3
> of `milestones/2026-10-18-History-Sidebar-Filters.milestones.org`: the
> parser and the structured query edits (`webui/shared/src/lib/history-query.ts`,
> `history-query-edit.ts`), completion (`history-completion.ts`), the REST
> filters and facets of §7.1, and the sidebar components of §7.2. Browser
> tests: `webui/e2e-tests/tests/history-sidebar-filters.spec.ts`. Esc in the
> completion popup only closes it; the task page's own Esc shortcut (back to
> the dashboard) does not also fire. The browser tests stub the history
> endpoints and assert the exact parameters the sidebar sends; the server's
> filtering is covered by the HSF2 tests against a real store. The full
> `ah-rest-server` and `ah-local-db` package suites ran on 2026-10-20 with
> AgentHarborFS snapshots and an ephemeral Postgres; the only failures were
> pre-existing ones outside chat history (recorded in the milestone).

The sidebar's `All | Coding | Chat` toggle filters on one dimension only.
Browsing the history of a single account or provider needs filters on the
fields the sidebar already shows as tags (provider, account) and a few more.
The toggle is removed. The list shows everything by default, and filters
are typed into the search box, or set in an advanced-search panel that writes
the same text.

#### Query syntax

A query is a sequence of terms separated by whitespace. A term is either a
**filter** `key:value` or a free-text word. Free-text words go to the
full-text search (`q`) unchanged, as today.

| Key               | Values                                                        | Matches                             |
| ----------------- | ------------------------------------------------------------- | ----------------------------------- |
| `kind`            | `coding`, `chat`                                              | `session_kind`                      |
| `provider`        | `chatgpt`, `claude`, `gemini`, `grok`, or a coding agent name | `provider`                          |
| `account`         | an account email or handle                                    | `account_email`                     |
| `profile`         | a browser profile name                                        | `profile_name`                      |
| `origin`          | `human`, `ask`                                                | `origin_kind` (`ask` = `agent_ask`) |
| `model`           | a model id, prefix match                                      | the model in the decrypted summary  |
| `after`, `before` | `YYYY-MM-DD`, or relative: `7d`, `4w`, `6m`, `1y`             | `updated_at`                        |
| `has`             | `citations`, `attachments`                                    | turns with citations or attachments |

- Keys and the enumerated values are case-insensitive. `account` and `profile`
  match the full value case-insensitively. `model` matches a prefix.
- A value containing spaces is quoted: `profile:"Profile 3"`.
- Several values of one key, comma-separated, are alternatives:
  `provider:claude,gemini`. Terms with different keys combine with AND.
  Repeating a key is the same as listing its values together.
- A leading `-` negates a filter: `-provider:grok`.
- An unknown key, or an invalid value of an enumerated key, is not
  silently treated as free text. The term is underlined as an error in the
  search box and its error is shown in the completion popup. The request is
  sent with the valid terms only, so a typo narrows nothing rather than
  returning nothing.
- `after`/`before` resolve against the viewer's local time zone. `before` is
  exclusive and `after` inclusive, so `after:2026-10-01 before:2026-11-01` is
  October.

The parser (HSF1) settles details the rules above leave open. Where it
narrows them, the narrowing is deliberate and recorded here:

- **Filter or free text.** A term is a filter when it is an optional `-`,
  a key (a letter, then letters, digits or `_`) and `:`. Anything else is
  free text, including a quoted phrase (`"flaky test"`), a word with a
  leading `-` but no key (`-draft`) and a colon after a non-key
  (`12:30`). A word such as `https://…` therefore reads as the unknown key
  `https` and is an error; quote it to search for it as text.
- **Quoting.** Inside double quotes `\"` and `\\` are escapes. A quote
  left open extends the term to the end of the query and is an error
  for a filter (free text keeps it as typed).
- **No commas in values.** A value cannot contain a comma, even quoted,
  because the REST API receives alternatives comma-joined
  (`provider=claude,gemini`) and could not split such a value back out.
  An empty alternative (`provider:claude,`) is an error too.
- **Negation is for `provider` only.** The REST API has `not_provider`
  and no other exclusion, and the advanced-search panel offers
  include/exclude only per provider. `-kind:`, `-account:` and the other
  negated keys are errors rather than silently ignored.
- **One date per bound.** `after` and `before` take a single value. A
  comma list is an error, and so is a second `after:` (or `before:`)
  term, which would otherwise have to pick between intersection and union
  of two bounds.
- **Dates name local days.** `YYYY-MM-DD` names that day and `Nd`, `Nw`,
  `Nm`, `Ny` (case-insensitive, up to four digits) name the day N days,
  weeks, months or years before the viewer's local date. A month or year
  step clamps the day (Mar 31 − `1m` is Feb 28). Either way the bound is
  the first instant of that local day in the viewer's IANA zone, sent as
  RFC 3339 in UTC (`2026-10-01T04:00:00Z` for New York). Where a DST change
  skips midnight, the day starts at the change. Years outside 1970–9999
  are errors.
- **Normalization.** Keys, the enumerated values and `provider` values are
  lower-cased. `account`, `profile` and `model` keep their typed spelling
  (the server matches `account` and `profile` case-insensitively), and
  repeated values collapse: case-insensitively for `account` and
  `profile`, exactly otherwise.
- **REST spelling.** `origin:ask` is sent as `origin=agent_ask`, the value
  the server already accepts. The free text is sent as `q`.
- **Canonical text.** Serialization writes one term per key in the order
  of the table above, with `-provider:` after `provider:`, comma-joined
  values quoted when they contain whitespace, a quote or a backslash, and
  the free text last and verbatim. Parsing that text yields the same
  filters and free text.

The parser is one shared TypeScript module in `webui/shared`
(`src/lib/history-query.ts`), with no UI dependencies. It returns the
filters, the free text and per-term spans and errors, for highlighting.
The viewer's time zone and the current time are parameters, so tests are
deterministic. The REST API receives structured parameters, not
query text, so the server never parses user syntax:

```text
GET /api/v1/chat-history/sessions?q=<free text>&kind=chat&provider=claude,gemini
    &not_provider=grok&account=<a>&profile=<p>&origin=human&model=<prefix>
    &after=<RFC 3339>&before=<RFC 3339>&has=citations&limit=100
```

The existing `kind=all` value stays accepted, meaning no kind filter.
Filters on plaintext routing columns (`kind`, `provider`, `account`,
`profile`, `origin`, `after`, `before`) are SQL predicates applied before
decryption. `model` and `has` are evaluated after decryption, on the rows
that survive the other filters.

The server (HSF2, §7.1) settles what the rules above leave open:

- **`kind:chat` alone hides agent consultations.** The API kept its
  existing default that `kind=chat` without `origin` lists human chats
  only (§5), for backward compatibility. So the query `kind:chat` shows
  human chats, and `kind:chat origin:human,ask` shows all chats. A query
  without `kind:` is not affected.
- **`origin` applies to coding sessions too.** It matches `origin_kind` on
  every row; coding sessions are stored as `human`, so `origin:ask`
  excludes them. (The pre-HSF2 code ignored `origin` for coding sessions.)
- **Case.** Case-insensitive matching of `provider`, `account`, `profile`
  and the `model` prefix folds ASCII letters only (SQLite's `LOWER`).
  `model` is case-insensitive although the parser keeps its spelling.
- **`has:attachments`** means a turn with an `*Attachment: …*` line (the
  §3.4 convention for uploaded files) or a citation of kind `file`.
- **Strict values.** An unknown `kind`, `origin` or `has` value, an empty
  alternative, or a date that is not RFC 3339 is a 400 naming the
  parameter; before HSF2 an unknown `kind` silently meant `all`.
- **Profiles are browser profiles.** The `profiles` facet counts chat
  sessions only. Coding sessions are stored with the synthetic
  `profile_name` `coding`, which completion does not offer.

#### Value completion

```text
GET /api/v1/chat-history/facets
  -> { providers: [{value, count}], accounts: [{value, provider, count}],
       profiles: [{value, provider, count}], models: [{value, count}] }
```

Providers, accounts and profiles come from `SELECT DISTINCT … GROUP BY` over
the routing columns. Models come from the decrypted summaries, computed once
and then cached in daemon memory. The cache is invalidated when a session
is written. The response carries no titles or content.

#### Search box

- Its placeholder names what it filters and ends with "Type ? for help"
  ("Filter branches… Type ? for help"; amendment below).
- Typing a known key prefix at the start of a term opens a completion popup
  listing the matching keys with a one-line description. Accepting one inserts
  `key:`. Typing `?` at the start of a term opens the menu of all the box's
  keys, and the sigils `#`, `@` and `!` and `-` negation are shortcuts for
  keys and their exclusion (the 2026-11-19 amendment below).
- After `key:`, the popup lists that key's values: the enumerations for
  `kind`, `origin` and `has`, and facet values for the others, ordered by count
  and narrowed by what has been typed. Accounts and profiles show their
  provider beside them, and the values are narrowed by any `provider:` filter
  already in the query. After a comma it completes the next alternative.
- `after`/`before` offer `7d`, `30d`, `1y` and today's date as starting points.
- Keyboard: ↑/↓ moves, Enter or Tab accepts, Esc closes. Accepting never
  submits; the list updates as the query changes, debounced as today.
- Each recognized filter term is rendered as a token chip inside the box
  (keyboard editing remains plain text, so the box never fights the cursor).
  Invalid terms are underlined.

#### Advanced search panel

A small button at the end of the search box toggles an **Advanced search**
panel below it, with one control per key: multi-selects for `provider`,
`account`, `profile` and `model` (from the facets, with counts),
include/exclude for each provider, segmented controls for `kind` and
`origin`, two date fields, and `has` checkboxes. The panel and the search box
edit the **same query text**. Changing a control rewrites the corresponding
terms in the text, and editing the text updates the controls. A **Clear**
action removes every filter term but keeps the free text.

Clicking a provider or account tag on a sidebar item adds that filter to
the query, which is the quickest way to browse one account.

The query is reflected in the URL (`?q=` on the history route), so a filtered
view survives a reload and can be bookmarked.

<a id="filter-language-shortcuts"></a>

#### ☐ Amended (operator, 2026-11-19): shortcuts, the `?` key menu, negation, and the changes filter

The operator: "typing ? can be something special bringing a completion menu
for the key terms; ?key: would be a valid alias for key:, but the completion
menu would collapse to key without a question mark for aesthetic purposes."

The language gains shortcuts, shared by every box that speaks it: one
tokenizer, one desugaring of the shortcuts, one generic parser and one
completion (`webui/shared/src/lib/filter-language.ts`; `history-query.ts` and
`history-completion.ts` are the history's language over it).

- **Sigils.** A term may start with a sigil that stands for a key, and
  completes that key's values from its first keystroke: `#` a branch or plan,
  `@` an agent, person or account, `!` a priority or status. Each box maps
  them to its own keys; a sigil a box does not map is free text.
- **Negation.** A `-` before any term negates it (`-#ux-home`,
  `-status:done`) where the box's key can be excluded. The history route
  excludes providers only (`not_provider`), so in the history search `-`
  stays `provider`'s (and `-@grok` is `-provider:grok`); other keys keep the
  `negation_unsupported` error.
- **`?`.** Typing `?` at the start of a term opens the menu of the box's keys
  (`?st` narrows it). Choosing one writes `key:` with no `?`, and value
  completion continues. `?key:value` typed in full parses exactly as
  `key:value`. A lone `?` (or `?` with the start of a key) is not a search
  term and no error.
- **Canonical form.** A sigil or `?key:` term's canonical form is
  `key:value`. Accepting a value from completion writes the term canonical
  (`#ma` → `branch:manager-ux`); a chip's tooltip names its canonical form;
  the box writes every term out canonically once it loses focus (a lone `?`
  is dropped). The URL's `?q=` holds the box's text: as typed while typing,
  canonical once the box loses focus; both parse to the same filters, so a
  reload is stable.
- **The advanced panels** edit the same terms (the changes panel's Status and
  Branch controls write `status:` and `branch:`).
- **Help in the placeholder** (operator, 2026-11-19: "The filter input boxes
  need placeholder text. It should end with "Type ? for help"."). Every box
  that speaks the language has a placeholder naming what it filters and ending
  with "Type ? for help" ("Filter branches… Type ? for help", "Filter
  requirements… Type ? for help"). The boxes' look is the WebUI's
  ([WebUI-PRD.md → WHOME-AREQ9](WebUI-PRD.md#whome-areq9-the-sidebar-filter-box-speaks-the-filter-language-and-says-how-to-get-help)).

The keys each box maps:

| Box                                                                                         | `#`      | `@`                                 | `!`                                                          | Keys                                                                                  |
| ------------------------------------------------------------------------------------------- | -------- | ----------------------------------- | ------------------------------------------------------------ | ------------------------------------------------------------------------------------- |
| History search (left sidebar)                                                               | —        | `provider`                          | —                                                            | `kind`, `provider`, `account`, `profile`, `origin`, `model`, `after`, `before`, `has` |
| Changes filter (right sidebar, `webui/app/src/components/changes-sidebar/changes-query.ts`) | `branch` | `agent` (the session working on it) | `status` (an AREQ's stage, a milestone's or a test's status) | `branch`, `agent`, `status`, `repo`, `milestone`, `path`                              |

The right sidebar's filter box is the same `HistorySearch` box with the
changes' language: its values come from what the scope shows; it filters on
the page, case-insensitive substrings, values of one key as alternatives; a
key an item does not carry leaves the item in (an AREQ has no branch). Its
advanced panel also groups a branch's changes per milestone or per commit.

_Observed:_ `webui/shared/src/lib/filter-language.test.ts` (each sigil,
negation, the `?key:` alias, a lone `?`, the round trip through `?q=`, the
`?` key menu, the sigils' value lists) and the changes sidebar's tests.

#### Tests

- Parser unit tests: every key, quoting, commas, negation, relative dates
  across a month boundary and DST, unknown keys and invalid values with their
  spans, and round-tripping `parse → serialize → parse`.
- REST tests against a real store: each structured parameter, the combination
  rules, `not_provider`, pre- versus post-decryption filters, and facets
  carrying no content.
- WebUI tests in a real browser: completion of keys and values with the
  keyboard, the panel and text staying in sync both ways, tag clicks adding a
  filter, the URL round-trip, and the removed toggle.

### ✓ Moving history between devices (`ah chat-history export` / `import`)

**Implementation Status:** ✓ Implemented by HBR4
([milestones/2026-10-18-History-Backfill-Robustness.milestones.org](../milestones/2026-10-18-History-Backfill-Robustness.milestones.org)).
The format and the import rules are in
`crates/ah-local-db/src/chat_history/bundle.rs`, the commands in
`crates/ah-cli/src/chat_history_bundle_cmd.rs`, the vault facades in
`crates/ah-vault/src/vault.rs` and the signature domain in
`crates/ah-vault-crypto/src/sign.rs`. The command syntax is in
[CLI/chat-history.md](CLI/chat-history.md). The end-to-end tests are in
`crates/ah-cli/tests/chat_history_bundle_e2e.rs`.

Backfill needs the user's signed-in browser sessions. With managed browser
profiles synced through the credentials vault
([Credentials-Management.md](Credentials-Management.md)), any enrolled device
can run the backfill. A slow or busy workstation can then leave the work to
another machine, but the history it produces belongs in the database of the
device where the user browses it. Each device's history is sealed under that
device's own history key, which never leaves its OS store. So rows cannot be
copied between databases as they are.

```text
ah chat-history export [--to-device <label>] [--service …] [--browser-profile …]
                       [--since <RFC 3339>] [--force] --output <file.ahh>
ah chat-history import <file.ahh> [--dry-run] [--json]
```

- **Recipient: the vault, not a device.** The data key is wrapped to the
  vault's **identity X25519 key**, and the bundle is signed with the vault's
  **identity Ed25519 key**
  ([Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md#key-hierarchy),
  item 3). Their public keys are in `vault/umk.json`; the private keys are
  wrapped under the UMK and are opened by the normal vault unlock (whichever
  unlock path is configured; on a headless host `AH_VAULT_PASSPHRASE`). Any
  device unlocked into the same vault can import a bundle; a device of
  another vault cannot. Nothing is exported unsealed, and there is no
  export-specific passphrase or sealing.

  **Why not per-device keys.** An earlier draft wrapped the data key to the
  recipient device's X25519 key and signed with the source device's key.
  Within one user's vault every enrolled device holds the UMK, and the UMK
  unwraps the identity private keys, so a key wrapped to one device is no
  more confidential than one wrapped to the vault. Device revocation rotates
  the UMK. Per-device wrapping would therefore add no confidentiality, and it
  needs a device registry that devices share and trust, which does not exist
  yet: `vault/devices.json` is local, nothing syncs it, its records are never
  verified, and no command enrolls a second device
  ([issues/2026-10-20-no-device-enrollment-or-shared-device-registry.org](../issues/2026-10-20-no-device-enrollment-or-shared-device-registry.org)).
  What vault-level keys lose is **source attribution**: a bundle proves that
  a device of this vault wrote it, not which one. The device labels in the
  header are informational only.

  **Revocation.** UMK rotation keeps the identity keypairs
  (`WrappedVault::rotate_umk`), and nothing rotates the identity keys. A
  revoked device may have kept them, so it can still produce a bundle this
  vault accepts, and still read bundles exported after its revocation. A
  revoked-source rejection needs identity-key rotation, which is part of the
  same issue.

  **The hub is a device of the vault** (HSS-AREQ10). A hub that indexes
  synced chats holds the vault's identity keys, as every enrolled device
  does, and unlocks the vault to open each bundle it is sent, so it can read
  every chat synced to it
  ([Hub-Synced-Session-Search.md → "What the hub can and cannot see"](Hub-Synced-Session-Search.md#what-the-hub-can-and-cannot-see)).
  It refuses a bundle of another vault, and every bundle while its vault is
  locked or absent, and then writes nothing. It stores the chats in
  plaintext to itself, protected at rest only by its disk encryption (LUKS2
  under HA; on a SQLite hub also the page encryption of `history.sqlite`,
  under a history key the hub loads itself). A database key needs an escrow
  outside its directory before any at-rest conversion
  ([SDS-AREQ15](#sds-areq15-a-database-key-is-escrowed-outside-its-databases-directory-before-a-conversion-runs)).
  _Approved 2026-12-08 by ZK (does the hub join the history vault as a
  device)._

- **What is exported.** Human chat sessions (`origin_kind = human`,
  `session_kind = chat`): the conversations a backfill captures, and any
  other human chat in the same table. `ah ask` consultations made by an agent
  (`agent_ask`) and coding sessions are left out: their `.ahr` paths refer to
  the device that recorded them. `--service` (a provider, a comma-separated
  list or `all`) and `--browser-profile` (a profile name or an account email,
  or `all`) narrow the selection, and `--since` keeps sessions whose
  `updated_at` is at or after the given time. An export that selects no
  session fails and writes no file. A session that cannot be decrypted fails
  the export rather than being left out.
- **Bundle (`.ahh`).** All integers are big-endian.

  | Offset    | Length | Field                                                                        |
  | --------- | ------ | ---------------------------------------------------------------------------- |
  | 0         | 4      | Magic `AHH1`                                                                 |
  | 4         | 1      | Format version, `2` (HBR8: entries carry the account key; `1` before)        |
  | 5         | 3      | Reserved, zero                                                               |
  | 8         | 1      | `S`, the source device label's length (at most 128)                          |
  | 9         | `S`    | Source device label (UTF-8, no control characters): the exporter's device id |
  | 9+S       | 1      | `R`, the recipient device label's length (at most 128)                       |
  | 10+S      | `R`    | Recipient device label (`--to-device`, or empty)                             |
  | 10+S+R    | 32     | The vault identity X25519 public key the data key is wrapped to              |
  | 42+S+R    | 32     | The vault identity Ed25519 public key that signed the bundle                 |
  | 74+S+R    | 8      | Creation time, Unix milliseconds (`i64`)                                     |
  | 82+S+R    | 4      | `N`, the number of entries (at least 1)                                      |
  | 86+S+R    | 2      | `W`, the wrapped key's length (32 to 1024)                                   |
  | 88+S+R    | `W`    | The data key wrapped with `ah-vault-crypto::wrap::wrap_to_recipient`         |
  | `H`       | 8      | `L`, the body's length (`H` = 88+S+R+W, the end of the header)               |
  | `H`+8     | `L`    | `N` entries, each a `u32` length and a sealed entry                          |
  | `H`+8+`L` | 64     | Ed25519 signature                                                            |

  The file ends exactly after the signature. Each sealed entry is the entry
  JSON, zstd-compressed and sealed (`AHZ1` in the key-committing `AV\x01`
  AEAD, XChaCha20-Poly1305) under a fresh random data key, with the AAD
  `AH/chat-history/bundle-entry/v1` ‖ SHA-256(bytes 0..`H`) ‖ `u32` index, so
  an entry cannot be moved to another position or another bundle. The
  signature is the vault identity Ed25519 key's (`verify_strict`) over
  `AH/chat-history/bundle/v1` ‖ SHA-256 of every byte before it. One entry is
  at most 64 MiB uncompressed (the store's limit), and a bundle at most 2 GiB.

  The entry JSON is the session in the form the store's upsert takes:
  `sessionId`, `provider`, `profileName`, `providerConversationId`, `origin`,
  `cipher`, `createdAt`, `updatedAt`, `payload` (the decrypted
  [conversation payload](#34-conversation-payload-turns-citations-and-source-captures)
  with its turns and citations) and `source` (the source capture, or null).
  The summary is not carried: the upsert derives it from the payload.

  **Format version 2** (✓ HBR8; Chat-History-Sync-State.md §4.1).
  The entry JSON gains `accountKey` (`id:<provider account id>`, or
  `archived:<n>` for an archive account of the one-time migration),
  `accountEmail` (the account's label, or null) and `accountArchived`
  (bool). The header layout is unchanged; the version byte is `2`. There
  is no compatibility with version 1: such a bundle carries no account key
  and is refused (`unsupported-version`). The operator's bundles are
  exported again after their stores are migrated
  ([Chat-History-Account-Key-Migration.md](Chat-History-Account-Key-Migration.md)
  §3 step 11).

  `--output` is written through a `0600` temporary file in the same directory
  and a rename. An existing file is replaced only with `--force`. The bundle
  is safe to move over any channel (scp, the server's blob storage).

- **Import.** The bundle is checked completely before the store is opened:
  1. Size (larger than 2 GiB: `too-large`, before reading), magic
     (`not-a-bundle`), version (`unsupported-version`), then the structure:
     every length against the bytes that remain, the label grammar, the
     reserved bytes, entries that tile the body and match `N`, and the exact
     length. Since HBR8 a version other than 2 is
     `unsupported-version`. A short file is `truncated`, any other violation `malformed`.
  2. The wrapped-to key is this vault's identity X25519 key, else
     `wrong-recipient`.
  3. The signer key is this vault's identity Ed25519 key, else
     `unknown-source`.
  4. The signature verifies, else `bad-signature`. Only now is the vault
     unlocked (`vault-locked` if it cannot be), so a bundle of another vault
     is rejected without asking for a passphrase.
  5. The data key unwraps with the identity X25519 private key, else
     `key-unwrap-failed`.
  6. Every entry opens under its AAD, parses, is a human chat session with
     valid times and a capture of its own provider, and is not a second entry
     for the same session id or provider conversation, else `bad-entry`.
     Since HBR8 it also carries an `accountKey` of its provider's
     shape (Chat-History-Sync-State.md §4.1.2), and `accountArchived`
     agrees with the key's form; a second entry for the same provider
     conversation means the same provider, account key and conversation id
     (bare for Gemini), whatever the profile, since two accounts' sessions
     of one conversation id are two conversations.
     - An entry of origin `agent_ask` (a chat Agent Harbor's browser
       automation created) is accepted too, when it carries a provider
       conversation id and no `ahrPath`. Export selects human chats only;
       the hub sync and the creation-time send write such entries
       ([Hub-Synced-Session-Search.md → "Browser-automation chats are indexed when they are created"](Hub-Synced-Session-Search.md#browser-automation-chats-are-indexed-when-they-are-created)).
       _Approved 2026-12-08 by session-search-mgr (design; fsa-mgr may
       object)._

  The first failure is reported and nothing is written. Then each entry is
  matched to a stored session as the upsert matches it (an alias resolved,
  then the same provider and conversation id under the account rule,
  whatever the profile; [Chat-History-Sync-State.md](Chat-History-Sync-State.md)
  §6.4: the account email until HBR8, the account key after it), and
  decided, for all entries before any write:
  1. Nothing stored: **inserted**, with the entry's account recorded in
     `chat_accounts` when the store has none (HBR8; the store's own label
     is kept when it has one). But when another account's session holds
     the entry's session id (and, until HBR8, its provider, profile and
     conversation id), the entry cannot be inserted without overwriting
     that session: **skipped, account-conflict**.
  2. The stored session has a source capture and the entry has none (a
     page-scraped copy): **skipped, kept-captured**. A page-scraped copy never
     replaces a captured one.
  3. The same payload (the store's keyed content hash), the same source
     capture and the same times: **skipped, unchanged**.
  4. The entry has a source capture and the stored session has none:
     **updated**.
  5. The entry's `updated_at` is not later than the stored one:
     **skipped, older**. Equal times with different content keep the local
     session.
  6. Otherwise **updated**.

  Inserted and updated entries are written through the same upsert as a
  backfill, which re-seals them under this device's history key and
  re-indexes them. The upsert decides each entry again by the rules above
  inside its own write transaction, so a session that a backfill or
  another import changed after the plan is never replaced by an entry the
  plan judged newer; such an entry is reported with its new decision. A skipped entry is not written at all: its sealed blobs,
  index rows and `last_synced_at` stay as they were, so importing the same
  bundle again leaves the store byte-identical. `--dry-run` reports the
  decisions and writes nothing. A write that fails part-way leaves the
  entries before it written (`write-failed` names the session and how many
  were written); importing again completes the rest. Import reports
  inserted, updated and skipped counts (unchanged, older, kept-captured,
  account-conflict) and each session's decision with its skip reason. It
  does not touch the backfill cursors; a later
  backfill on this device skips the captured conversations it received.

- **Not a sync protocol.** One-way and explicit, for running a backfill
  elsewhere. Importing an old bundle again is harmless (its sessions are
  unchanged or older). Continuous multi-device history sync is not specified
  here.

Tests (`crates/ah-cli/tests/chat_history_bundle_e2e.rs`, real `ah` binary,
real vaults and stores): a round trip between two devices of one test vault
preserves turns, citations and source captures. Import on a device of another
vault fails before any write, as does a bundle sealed to this vault but signed
with another vault's key. A changed byte in each field class and a truncated
bundle fail and write nothing; a unit test flips every byte. A re-import
changes nothing, and a captured row survives the import of a page-scraped
copy.

HBR8: the same tests with format version 2, a round trip that
preserves each session's account key, label and archive state, and the
refusal of a version 1 bundle
([Chat-History-Sync-State.md](Chat-History-Sync-State.md) §9 test 30).

**Review note (2026-10-25).** Accounts are keyed by the provider's account
id by operator decision ([Chat-History-Sync-State.md](Chat-History-Sync-State.md)
§4.1). This page gains the planned format version 2 of the bundle, the
`account-id-unavailable` and `account-changed` reasons in place of
`account-unknown` and `account-email-changed`, the host error `-32007`,
and the account columns of `chat_sessions`.
