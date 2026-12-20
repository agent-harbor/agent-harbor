# Tenant Data Moves: Between OSS Deployments and the Commercial Platform

> **Status:** Approved by the operator (Zahary Karadjov) on 2026-11-24,
> relayed by the fleet manager. Nothing here is implemented. TDM-AREQ1 and
> TDM-AREQ8 restate the operator's own requirements; TDM-AREQ2 to
> TDM-AREQ7 are approved as drafted. Two questions stay open
> ([Open Questions](#open-questions)): the approval does not answer them.
> The source and target rechecks of Protocol step 7 and their part of
> test 4: Approved — Zahary Karadjov, 2026-11-30.

**Milestone:** FSA12 (second deliverable) of
[2026-10-21-Fleet-Session-Archive](../milestones/2026-10-21-Fleet-Session-Archive.milestones.org).
**Depends on:** the tenant-scoped history of
[Encrypted-Chat-History-Database.md § Tenant-scoped history](Encrypted-Chat-History-Database.md#-tenant-scoped-history-fsa12)
(FSA12); the SDS3 store
([Encrypted-Chat-History-Database.md § Page-level encryption](Encrypted-Chat-History-Database.md#-page-level-encryption-of-the-history-database-sds2-sds3))
and its PostgreSQL counterpart; and, for every move into a commercial
deployment, one PostgreSQL database per tenant
([Hosted-Tenant-Isolation.md § One PostgreSQL database per tenant](Hosted-Tenant-Isolation.md#-planned-one-postgresql-database-per-tenant)).

Operator decisions (2026-11-17, Zahary Karadjov), each applied below:

- **Moves from OSS into the commercial platform wait for per-tenant
  databases.** An import into a commercial deployment writes only into the
  target tenant's own database. No import path is built into today's
  shared tables.
- **Moves from the commercial platform to OSS wait for per-tenant
  databases too.** An export reads only from the source tenant's own
  database. No export path is built from today's shared tables.
- **The database lift between commercial deployments belongs to the
  platform repo's on-premise migration spec**,
  `specs/Platform-On-Prem-Migration.md`. This spec covers only moves
  between OSS and commercial deployments.
- **Per-tenant history keys** on the commercial platform arrive with the
  per-tenant database
  ([Encrypted-Chat-History-Database.md, "Keys"](Encrypted-Chat-History-Database.md#keys-fsa12)).
- **The PostgreSQL content store requires `pg_trgm`** for substring search
  (Encrypted-Chat-History-Database.md, "The PostgreSQL content store").
  The target of a move rebuilds its search indexes with it
  ([What moves](#what-moves)).

## Overview

An Agent Harbor deployment is either an OSS deployment (a single-user
server, `DeploymentMode::SingleUser`, whose one tenant is tenant zero) or a
commercial one (a multi-tenant server, `DeploymentMode::MultiTenant` on
PostgreSQL, either hosted by Metacraft Labs or licensed on-premise). A
**tenant data move** copies one tenant's sessions, recordings and history
from a **source** deployment into a **target** tenant of another
deployment, between an OSS deployment and the commercial platform, in
either direction:

- **OSS → commercial:** tenant zero of a workstation or a fleet hub becomes,
  or joins, an organization on the hosted platform or an on-premise
  installation. The target tenant must have its own PostgreSQL database
  (TDM-AREQ8). By the operator's decision of 2026-11-17 no import is built
  into today's shared tables, so these moves wait for the per-tenant
  database.
- **Commercial → OSS:** one member's share of an organization becomes
  tenant zero of a local deployment. By the operator's decision of
  2026-11-17 no export is built from today's shared tables either, so these
  moves also wait for the source tenant's own database.

The design rests on one model: every deployment holds per-tenant data, and
an OSS deployment is the case with one tenant. A move therefore never
converts between two schemas. The source runs SQLite, with SQLCipher under
SDS3, and the target runs PostgreSQL, or the other way round. The engines
differ, so the move is an **item move**: it reads the tenant's rows in one
deployment and writes them, item by item, into one tenant of the other
([Protocol](#protocol)).

**Moves between commercial deployments are not specified here.** An
organization that moves between the hosted platform and an on-premise
installation, or between two installations, moves its tenant database
whole (a database lift). By the operator's decision of 2026-11-17 the lift,
including its sessions, recordings and history, is specified in the
platform repo's `specs/Platform-On-Prem-Migration.md`, together with the
governance state, identity configuration, executor re-homing and cutover
that spec already owns. The lift for every tenant is drafted there, awaiting
the operator's approval, in § "Tenant database lift" (platform `7ca1f49e`,
2026-11-18), and the platform plan's CPO.M8 is widened from confidential
organizations to every tenant.

## Implementation Status

| Component                                        | Status | Notes                                       |
| ------------------------------------------------ | ------ | ------------------------------------------- |
| Tenant-scoped history store (prerequisite)       | ☐      | FSA12 first deliverable                     |
| Move archive format (`AHT1`)                     | ☐      |                                             |
| Export (`ah tenant export`, hosted export route) | ☐      |                                             |
| Import, resume and verification                  | ☐      | into a commercial tenant: see below         |
| Move state relations (`tenant_moves`, `…_items`) | ☐      | class R on PostgreSQL when they land        |
| Identity mapping (users, teams, executors)       | ☐      |                                             |
| One PostgreSQL database per tenant (TDM-AREQ8)   | ☐      | Hosted-Tenant-Isolation.md; not implemented |

An import into a commercial deployment waits for one PostgreSQL database
per tenant: no import path is built into today's shared tables (operator
decision, 2026-11-17). An import into an OSS deployment does not wait for
it. The database lift between commercial deployments is not tracked here;
it belongs to the platform repo's `specs/Platform-On-Prem-Migration.md`
(operator decision, 2026-11-17).

## Authoritative Requirements

### TDM-AREQ1: A tenant's data moves between OSS and the commercial platform, in both directions

Stated by the operator on 2026-11-06 (Zahary Karadjov), recorded in FSA12:
"the OSS deployment is the single-tenant case of the same model (tenant
zero), so data migrates cleanly from the commercial platform to a local
deployment and back, and the commercial platform can be licensed
on-premise." _Rationale:_ a user is never locked into one deployment kind.
_Observed by:_ a round trip OSS → hosted → OSS loses no session, recording
or conversation (test 1 below).

### TDM-AREQ2: Tenant zero's key never leaves its workstation, and no key travels in the clear `[status:approved]`

A move never carries a history key: the target re-seals what it receives.
_Rationale:_ tenant zero's key is the daemon's master key. It also roots the
workstation's `.ahr` archive keys and, under SDS3, its SQLCipher key. A
commercial tenant's key belongs to that tenant's custody. _Observed by:_ no
archive holds a history key (test 6).

### TDM-AREQ3: A move is idempotent and resumable `[status:approved]`

Running the same move again, or resuming an interrupted one, never
duplicates an item and never loses one already written. _Rationale:_
moves are large (the fleet hub holds tens of GB of recordings) and run over
networks that fail. _Observed by:_ tests 2 and 3.

### TDM-AREQ4: A move is verified before the source is deleted `[status:approved]`

The source keeps its data until a verification shows that the target holds
every moved item intact, and a person confirms the deletion.
_Rationale:_ a move that loses data silently is worse than no move.
_Observed by:_ test 4.

### TDM-AREQ5: A move never widens who can read the data `[status:approved]`

On the target, each moved item is readable only by the principals that
could read it on the source, as mapped by the move's identity mapping. A
member's chats stay that member's (operator decision, 2026-11-17: each
member sees only their own chats). Moved data is never readable by another
tenant. _Rationale:_ the
commercial platform's tenant isolation
([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md)) and the
personal-data guarantees of
[Sensitive-Data-Sources.md](Sensitive-Data-Sources.md) must survive a move.
_Observed by:_ test 5.

### TDM-AREQ8: One PostgreSQL database per commercial tenant

This is the operator's requirement of 2026-11-17
([Hosted-Tenant-Isolation.md § One PostgreSQL database per tenant](Hosted-Tenant-Isolation.md#-planned-one-postgresql-database-per-tenant)),
restated here because a move into a commercial deployment writes only into
the target tenant's own database (operator decision, 2026-11-17).
_Rationale:_ moving a tenant to an on-premise PostgreSQL stays simple, and
a tenant's database can be encrypted with keys the Agent Harbor team cannot
read. _Observed by:_ test 5, whose two commercial tenants are two
databases.

## Non-goals

- **TDM-AREQ6 `[status:approved]`:** no continuous synchronization. A move
  is a one-way, explicit copy. It can be run again (TDM-AREQ3), and a
  repeat run brings over what changed since. Two deployments that both keep
  writing one tenant's data are not reconciled beyond the per-item rules of
  [Import decisions](#import-decisions).
- **TDM-AREQ7 `[status:approved]`:** a live session does not move. Its
  recording moves up to the point it has reached, and a later run brings
  the rest.

## Terms

- **Source, target:** the deployment the data is read from, and the one it
  is written to. The **target tenant** is one tenant of the target.
- **Tenant zero:** `00000000-0000-0000-0000-000000000000`, the one tenant of
  an OSS deployment.
- **Move:** one transfer, identified by a `move_id` (UUID) that the target
  issues. Its state is kept on the target.
- **Item:** the unit of idempotence: one session, one recording, one history
  conversation or one sync-state row ([What moves](#what-moves)).
- **Archive:** the encrypted, signed container of a move's items
  ([Archive](#archive-aht1)). It is either a file or a stream of segments
  over REST.

## What moves

`Serves: TDM-AREQ1`

| Category              | Items                                                                                                                                                                                                                                                                                                                                                     | Key of the item                                 |
| --------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------- |
| Sessions              | The `sessions` row with its session properties (`recording_generation`, Fleet-Session-Archive.md §3 "Session properties"), the session's task and launch parameters, its `imported_sessions` provenance, its pull-request links, and its continuation and parent links                                                                                    | `session:<session id>`                          |
| Recordings            | The session's `events.ahr`, frame by frame, and its `recordings_index` row                                                                                                                                                                                                                                                                                | `recording:<session id>@<recording generation>` |
| History conversations | The conversations of the selected members: chat sessions of every origin (`human`, `agent_ask`), and the adapter sources' conversations (SDS9). Each conversation is moved with its payload, its source capture and its owner (`owner_user_id`).                                                                                                          | `history:<owner>:<conversation id>`             |
| Sync state            | The selected members' rows of the backfill and sync tables of Chat-History-Sync-State.md (`chat_backfill_cursors`, `chat_sync_*`, `chat_accounts`, `chat_session_aliases`) and of the per-source cursors (`history_sync_cursors`). With them, a deployment that runs the backfill resumes where the source stopped, instead of fetching everything again. | `sync:<table>:<owner>:<primary key>`            |

Session ids, conversation ids and recording sequence numbers are kept as
they are. Ids are UUIDs, or provider-derived ids that are unique within
their tenant, so a moved item keeps every link that names it: a
continuation's parent, a pull request's session, a conversation alias.

**A partial selection keeps its links honest.** `--members` and `--since`
select part of a tenant: `--since` takes the items whose last change is at or
after the time, and sessions are limited to the teams the exporting member
may read (§ Identity mapping). A moved item that names an item left out of the
selection keeps the id. The link resolves when the target already holds that
item, and otherwise stays unresolved, as an archive import leaves a parent the
tenant does not hold (Fleet-Session-Archive.md §3); the verification lists
the unresolved links. Nothing outside the selection is pulled in to close it,
because that could move what the exporter may not read (TDM-AREQ5). A
`history_sync_cursors` row moves only when the selection holds every
conversation of its source up to the row's position; otherwise it is left
out, and the target's adapter reads that source again from the start
(☐ Proposed 2026-11-30).

**Derived data is rebuilt, not moved.** The session index entries of the
recorded sessions (Fleet-Session-Archive.md §4) and the FTS5 indexes
(SDS3) are derived from what moves. The target rebuilds them from the moved
recordings and conversations under the target tenant's key. A move
therefore does not depend on the target using the same index format as the
source. That matters because SQLite searches with FTS5 and PostgreSQL with
its own full-text search and the required `pg_trgm` extension
(Encrypted-Chat-History-Database.md, "The PostgreSQL content store").

**Completeness is enforced, not remembered.** The implementation keeps a
list of every relation that carries a tenant column, in each dialect. Each
relation is classified as moved, derived or not moved, and a catalog test
fails when a relation is in none of the three. A table added later cannot
be left out of moves without a decision.

## What does not move

`Serves: TDM-AREQ2, TDM-AREQ5`

- **Keys.** No history key, daemon key, vault key, SVID or API credential
  ([Keys](#keys-and-re-wrapping)).
- **Executors and their state.**
  - Enrollments, issued SVIDs and gateway leases are bound to the
    deployment that issued them.
  - Executor-side workspaces and filesystem snapshots are on the executor.
  - A moved session's `has_filesystem_snapshots` is therefore `false` on
    the target, which is a valid state for any session
    (Fleet-Session-Archive.md §3 "Session properties").
  - A moved session can be resumed on an executor once that executor is
    enrolled at the target and mapped
    ([Identity mapping](#identity-mapping)).
- **Credentials and vaults.** The user vault synchronizes by its own
  protocol
  ([Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md)),
  and an organization vault belongs to its organization. Agent credentials,
  browser profiles and API keys do not move.
- **Audit chains and read budgets.** Each deployment keeps its own
  `policy_decision_log` chain. The move itself is recorded in both chains
  ([Security](#security)). Budgets, step-up grants and lockouts are per
  deployment.
- **Operational state.** Queues, leases, delivery journals, obligations,
  notifications, scheduled tasks and the SDS4 ingest spool. The spool is
  drained before an export: an export of a locked history refuses with
  `history-locked`.
- **The screen-activity archive** (Screen-Activity-Archive.md). It is a
  workstation store with its own custody. Whether it moves is an open
  question.
- **Billing and entitlements** of the commercial platform.

## Keys and re-wrapping

`Serves: TDM-AREQ2`

Each tenant's history is protected under that tenant's own key
(Encrypted-Chat-History-Database.md § Tenant-scoped history, "Keys"):

- tenant zero's key is the daemon's master key, in the OS credential store;
- a commercial tenant's key is the key of its database's encryption at
  rest, once each tenant has its own database. It is held by the platform's
  key management, or by a holder of the tenant's own.

An item move does not carry either key. It re-seals:

1. **Export decrypts** each item with the source tenant's key, inside the
   source's process.
2. **The archive seals** each item under a fresh random **archive data key**
   (`DK`, 256 bits). It uses the same construction as the `AHH1` history
   bundle (Encrypted-Chat-History-Database.md § Moving history between
   devices): zstd, then the key-committing `AV\x01` AEAD, with an AAD that
   binds the move id, the segment and the item's index.
3. **`DK` is wrapped to the target**, with `wrap_to_recipient` (X25519) to
   the target tenant's **import key**. This wrapping of the archive data key
   is the only key that crosses between tenant zero and a hosted tenant,
   in either direction.
4. **Import unwraps `DK`**, opens each item, and writes it through the
   target store's own write path. That path seals the item under the target
   tenant's key and indexes it, as a local write would.

**The target's import key.**

- **OSS target (tenant zero):** the vault identity X25519 key, as for an
  `AHH1` bundle. Any device unlocked into the user's vault can import.
- **Commercial target:** a per-move X25519 key pair that the target
  generates when the move is opened. Its private half is stored with the
  move (`tenant_moves`), wrapped under the server's configured history key.
  The private key is deleted when the move is finished or abandoned, so an
  archive cannot be imported after its move ends.

**Signing.** The source signs the archive with Ed25519, over a domain label
and the hash of every byte before the signature, as `AHH1` does:

- an OSS source signs with the vault identity key;
- a commercial source signs with a per-move key that it generates at export
  and destroys afterwards.

The target accepts only a signer key that an authorized principal of the
target tenant registered on the move when opening it. That principal is an
owner of the organization (commercial target) or the local user (OSS
target). An archive from any other signer is refused before anything is
unwrapped (`unknown-source`).

**Why the key does not move.** Two cases show why:

- Adopting tenant zero's key on the platform would let the platform open
  the workstation's `.ahr` archives and, under SDS3, its `history.sqlite`
  and `daemon.sqlite`.
- Adopting a hosted tenant's key on a workstation would put a second copy of
  it outside the platform's key custody, and the key could no longer be
  rotated.

Re-sealing costs one decryption and one encryption of every item. Those are
the same operations a backfill performs.

How a tenant database's key moves in a lift between commercial deployments
belongs with the lift, in the platform repo's
`specs/Platform-On-Prem-Migration.md` (operator decision, 2026-11-17).

## Identity mapping

`Serves: TDM-AREQ5`

**Users.**

- An OSS deployment has one person: tenant zero's owner, with no platform
  user id.
- A commercial tenant has members, each identified by a platform user id.

The move carries a **user map**, from source user to target user, which the
importing principal confirms before any write:

- **OSS → commercial:**
  - The one local user maps to one member of the target organization, by
    default the member who opened the move.
  - The source's chats and sync state, owned by `''` (the deployment's one
    user), become that member's.
  - Coding sessions stay the tenant's (`''`) and go into the chosen team.
  - Sessions whose creator is unset on the source take that member as their
    creator.
- **Commercial → OSS:** the OSS deployment has one user, so a move carries
  exactly one member's chats and sync state: the exporting member's. On
  the target they become the local user's (`''`).
  - Another member's chats never move to an OSS deployment. Collapsing them
    into the local user would show them to someone other than their owner
    (TDM-AREQ5).
  - Coding sessions move for the teams the exporting member may read.
    Exporting the coding sessions of other teams needs the owner role.
  - The source user ids are kept on the target as descriptive provenance
    (`moved_from_user`). They are never used as references.

**Teams.**

- **OSS → commercial:** moved sessions are placed in one target team,
  chosen when the move is opened (by default the opener's default team).
- **Commercial → OSS:** team ids are dropped, because an OSS deployment has
  no teams. They are kept as provenance.

**Executors and devices.**

- Executor ids appear as `origin_node`, as the importing executor of
  `imported_sessions`, and as the executor of a placement. On the target
  they are kept as descriptive strings, never as references to the target's
  enrollments.
- An optional **executor map** (source executor id → target executor id)
  lets a moved session resume on an executor enrolled at the target. A
  mapping is accepted only for an executor enrolled in the target tenant.
- Vault devices are not mapped.

**Collisions.**

- A move writes only into a database that holds the target tenant alone:
  an OSS deployment's, or a commercial tenant's own database (operator
  decision, 2026-11-17: no import into today's shared tables). Ids
  therefore need to be unique only within the target tenant, and no id can
  collide with another tenant's.
- An id held in the target tenant itself is decided by
  [Import decisions](#import-decisions).

## Archive (`AHT1`)

`Serves: TDM-AREQ3`

An archive is a header followed by **segments**. Each segment holds at most
64 MiB of sealed items and is sealed and hashed on its own. The header
holds:

- magic `AHT1` and the format version;
- the move id, the source deployment's kind and its tenant id;
- the import public key that `DK` is wrapped to, and the wrapped `DK`;
- the signer public key;
- the **manifest**.

The manifest lists every item with:

- its key;
- its kind;
- its plaintext length;
- a SHA-256 over its canonical plaintext form;
- the segment that holds it.

For a recording, the manifest lists the frame range and one hash per
frame block. The manifest is sealed under `DK` like the items, so item
names and hashes are not readable in transit. The signature covers the
header and the hash of every segment.

The same archive travels by either transport:

- **File:** `ah tenant export --output <dir>` writes the header and each
  segment as files in a directory, through `0600` temporaries and renames.
  `ah tenant import <dir>` reads the directory. A copy that stopped part-way
  is resumed by copying the missing segment files.
- **REST:** the target accepts segments at
  `PUT /api/v1/tenant-moves/{move_id}/segments/{n}` in any order. Each
  segment is checked against the signed header before it is stored, and
  `GET /api/v1/tenant-moves/{move_id}` reports the segments and items still
  missing. The export side of a commercial source is
  `POST /api/v1/tenant-moves/exports`, which streams the archive for a move
  that the target opened.

## Protocol

`Serves: TDM-AREQ3, TDM-AREQ4`

1. **Open (target).** An authorized principal of the target tenant opens a
   move. The target records it in `tenant_moves` and returns:
   - the move id;
   - the import public key;
   - the registered signer key slot.

   The opener registers the source's signer key and confirms the user map,
   the team and the executor map.

2. **Export (source).**
   - The source selects the items.
   - It refuses with `history-locked` if the history is locked (SDS4).
   - It reads each item in its tenant's signed transaction, or as tenant
     zero.
   - A live session's recording is exported up to its `acknowledged_seq`,
     and the session is marked `live-at-source` in the manifest.
   - Export writes nothing to the source except its audit record.
3. **Transfer.** By file or by REST, as above.
4. **Import (target).**
   - The target verifies the signature, the signer and the recipient, then
     unwraps `DK`.
   - It applies items in dependency order: sessions, then recordings, then
     history conversations, then sync state. Each item is applied in its
     own signed tenant transaction.
   - Each item's state is recorded in `tenant_move_items` (`move_id`, item
     key, state, the plaintext hash, the error).
   - Recordings are written through the recording path's own resume rule:
     frames past the target's `acknowledged_seq` for that recording
     generation are appended, so an interrupted recording resumes at its
     last frame.
5. **Rebuild (target).** The target indexes each moved session and
   conversation under the target tenant's key, as catch-up indexing does.
6. **Verify (both sides)**, as described in [Verification](#verification).
7. **Finish.** The move is closed and its import key is destroyed.
   Deleting the moved items from the source is a separate, explicit act
   (`ah tenant move finish --delete-source`), and only a verified move
   offers it. It first verifies the move again, as
   [Verification](#verification) describes, and deletes nothing unless
   the target answers and the move is verified at that moment. The source
   then deletes item by item. In the transaction that
   deletes an item, it rechecks the item against the manifest: the same
   recording generation, the same plaintext hash and, for a recording,
   the exported `acknowledged_seq`. An item that changed since the
   export is kept and reported, and a repeated move brings it over
   (TDM-AREQ6). A session marked `live-at-source` is never deleted by
   the move.

### Import decisions

Each item is decided before it is written, as `AHH1` import does, and the
decisions are reported per item:

1. **The target does not hold the item: inserted.**
2. **The target holds the item with the same plaintext hash: skipped,
   unchanged.** This rule is what makes a repeated move change nothing.
3. **A session row:** the target's row is kept when its `updated_at` is
   later. Otherwise the target's row is updated.
4. **A recording:**
   - The same generation: frames past the target's `acknowledged_seq` are
     appended. A frame the target holds with a different hash refuses the
     item (`recording-diverged`); nothing is overwritten.
   - A newer generation on the source: the item follows the re-import rule
     (Fleet-Session-Archive.md §3 "Native-file check").
   - An older generation on the source: skipped, older.
5. **A history conversation:** the `AHH1` rules apply, as
   Encrypted-Chat-History-Database.md states them. A captured copy is never
   replaced by a page-scraped one, an equal or older `updated_at` keeps the
   target's copy, and an account conflict skips the item.
6. **A sync-state row:** the row with the later `updated_at`, or the later
   watermark, wins.

A failed item fails only that item. Its state is `failed` with the reason,
and a repeated import retries it. The move reports `complete` only when
every item is `inserted`, `updated` or `skipped`.

## Verification

`Serves: TDM-AREQ4`

- **On import**, the target recomputes each item's canonical plaintext
  hash from what it wrote, reading back through its own store, and
  compares it with the manifest.
- **After the rebuild**, every moved recorded session has an index entry
  that covers its moved `acknowledged_seq`. Every moved conversation is
  found by a search for its title.
- **`ah tenant move verify <move_id>`** asks the target, over the
  authenticated channel, for the move's per-item states and hashes. It
  compares them with the source's own recomputation and reports:
  - counts per category and decision;
  - every item that differs, is missing or failed.

  Plaintext hashes travel only inside the authenticated, encrypted channel,
  because a hash of a short conversation can confirm a guess about its
  content.

- A move is **verified** when every item is present with an equal hash.
  Items refused by a rule (`recording-diverged`) leave the move unverified
  until a person resolves them.

## Moves between commercial deployments

A tenant that moves between commercial deployments moves its database
whole. That lift is specified in the platform repo's
`specs/Platform-On-Prem-Migration.md`, not here (operator decision,
2026-11-17). See [Overview](#overview).

## Security

`Serves: TDM-AREQ5`

- **Who may move.**
  - **OSS source:** the local user, through a first-party UI credential or
    the CLI with step-up. An agent session's capability token is never
    enough.
  - **Commercial source or target:** an owner of the organization for
    sessions. A member's chats move only when that member is the exporter
    ([Identity mapping](#identity-mapping)).
- **Budgets.** An export reads everything, which is what read budgets exist
  to prevent (Sensitive-Data-Sources.md, SDS-AREQ6). An export is therefore
  not charged to a budget. It is gated by the step-up or owner rule above
  and audited as one read of the tenant's whole history.
- **Masking.** An export is not masked, because a move must be lossless.
  Whether that is acceptable is an open question.
- **Audit.** The source records the export, and the target records the
  open, the import and the finish, each in its own organization's chain
  under the actor's pseudonym.
- **Isolation.**
  - On a commercial target, every write runs in the target tenant's signed
    transaction, signed for the member when it writes a member's rows.
  - `tenant_moves` and `tenant_move_items` carry `org_id` under the forced
    tenant floor (class R in
    [Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#-planned-tenant-scoped-history-fsa12)).
  - No worker principal holds anything on them.
- **At rest.**
  - The archive is sealed end to end, and its plaintext exists only in the
    exporting and importing processes.
  - The target stores segments until the move is finished, then deletes
    them.
  - An OSS target writes no plaintext temporary file.

## Interfaces

These are sketches, to be fixed when the spec is approved:

```text
ah tenant move open   --server <target> [--team <t>] [--map-user <src>=<dst>] …
                      [--map-executor <src>=<dst>] → move id, import key
ah tenant export      --move <id> [--server <source>] [--members <list>]
                      [--since <RFC 3339>] (--output <dir> | --to <target>)
ah tenant import      <dir> --move <id> [--server <target>] [--dry-run] [--json]
ah tenant move status <id> | verify <id> | finish <id> [--delete-source] | abandon <id>
```

```text
POST /api/v1/tenant-moves                         open a move (target)
GET  /api/v1/tenant-moves/{id}                    state, missing segments and items
PUT  /api/v1/tenant-moves/{id}/segments/{n}       one archive segment
POST /api/v1/tenant-moves/{id}/verify             per-item states and hashes
POST /api/v1/tenant-moves/{id}/finish             close, destroy the import key
POST /api/v1/tenant-moves/exports                 stream an archive (commercial source)
```

## Tests (planned)

All tests run real servers: a single-user server on SQLite and a
multi-tenant server on PostgreSQL through its real request login. They
exercise the real stores and keys; no store is mocked.

1. **Round trip.** OSS (tenant zero) → a hosted tenant in its own database
   → a fresh OSS. The final deployment holds every session, recording
   frame, conversation and sync-state row of the first, with equal
   plaintext hashes. A search finds each moved session and conversation.
2. **Idempotence.** Importing the same archive twice changes nothing on the
   second run: every item is `skipped, unchanged`, and the target's rows
   and recordings are byte-identical.
3. **Resume.** An import killed after a random item, and a transfer missing
   segments, complete on the next run with exactly one copy of each item.
   An interrupted recording resumes at its last frame.
4. **Verification.** One item corrupted on the target makes `verify` report
   that item and leaves the move unverified. `finish --delete-source` is
   refused. In a verified move, a recording that gained a frame after the
   export, a conversation updated after it, and a `live-at-source`
   session all survive `finish --delete-source`, which reports them. An
   item removed or corrupted on the target after a successful `verify`,
   or an unreachable target, makes `finish --delete-source` delete
   nothing.
5. **Isolation.** Tenants A and B each have their own database. A move
   into tenant A leaves tenant B unable to see any moved item through any
   route, and leaves another member of A unable to see the moved member's
   chats. An archive opened for A's move is refused by B's move (wrong
   recipient). An archive signed by an unregistered key is refused before
   any unwrap. A commercial server with no database of A's own refuses to
   open a move into A.
6. **No key in the archive.** No archive byte equals or contains the source
   tenant's history key, its derived subkeys, or the daemon's master key.
7. **Catalog completeness.** Every relation with a tenant column, in both
   dialects, is classified as moved, derived or not moved.
8. **Partial selection.** A move with `--since` and one member, where a
   selected session's parent and a conversation alias's conversation fall
   outside the selection: the import succeeds, the links keep their ids,
   `verify` lists them as unresolved, and a completed `history_sync_cursors`
   row whose earlier conversations were not selected is not moved.

## Open Questions

> **Decision Needed:** Is an unmasked, unbudgeted export, gated by step-up
> or the owner role, acceptable under SDS-AREQ6 and SDS-AREQ12?
>
> **Decision Needed:** Does the screen-activity archive move?

Decided on 2026-11-24 by the operator (Zahary Karadjov), relayed by the
fleet manager: this draft is approved as the design of TDM-AREQ1, and
TDM-AREQ2 to TDM-AREQ7 are confirmed as drafted.

Decided on 2026-11-17 by the operator (Zahary Karadjov), and applied above:

- **May an item move import into the shared hosted database before tenants
  have their own databases?** No. Imports into a commercial deployment wait
  for the per-tenant database. The commercial side also needs SDS3's
  PostgreSQL counterpart first (Encrypted-Chat-History-Database.md, "The
  PostgreSQL content store").
- **May an export to OSS read from today's shared hosted database?** No.
  Exports from a commercial deployment wait for the per-tenant database,
  as imports do.
- **Which document owns the database lift between commercial
  deployments?** The platform repo's `specs/Platform-On-Prem-Migration.md`.
  This spec covers only moves between OSS and commercial deployments.

## Assumptions

- Session and conversation ids are unique within a tenant and stable across
  deployments (UUIDs, or ids derived from provider ids).
- The platform specs cited by path (`Platform-On-Prem-Migration.md`,
  `Confidential-Per-Org-Databases.*`) were read at the platform checkout's
  `4d8413fa` (2026-10-21), and read again at `8ec8983a` (2026-11-15) for
  the decisions of 2026-11-17.
- Both deployments run versions that understand `AHT1` format version 1.
  An archive of an unknown version is refused, as `AHH1` refuses one.

## Cross-references

- [Encrypted-Chat-History-Database.md](Encrypted-Chat-History-Database.md):
  the key hierarchy, the `AHH1` bundle this format extends, and the
  tenant-scoped history.
- [Fleet-Session-Archive.md](Fleet-Session-Archive.md): session properties,
  recording generations and the recording resume rule.
- [Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md): the forced
  tenant floor and the planned relations.
- [Chat-History-Sync-State.md](Chat-History-Sync-State.md): the sync-state
  tables.
- [Sensitive-Data-Sources.md](Sensitive-Data-Sources.md): read budgets,
  step-up, masking and audit.
- [Proposed-Database-Schema.md](Proposed-Database-Schema.md): tenant zero
  and the deployment modes.
- [Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md):
  org moves between cells of one deployment, which are not tenant data
  moves.
- `platform` repo: `specs/Platform-On-Prem-Migration.md` (the whole-organization
  migration, its governance manifest, and the database lift between
  commercial deployments) and
  `specs/Confidential-Per-Org-Databases.decisions.md` with its milestones
  (CPO.M3, CPO.M8).
