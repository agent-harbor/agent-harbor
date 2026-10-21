# Chat History Sync State: Per-Conversation Envelopes and Bodies

**Status:** ☐ Planned (HBR6)  
**Primary Crates:** `ah-local-db` (`chat_history`), `ah-cli` (`chat_history_cmd`), `electron-app` (`browser-automation/chat-history`)  
**Related Specs:** [`Encrypted-Chat-History-Database.md`](./Encrypted-Chat-History-Database.md) (§3.3 schema, §6 backfill), [`CLI/chat-history.md`](./CLI/chat-history.md), [`Sensitive-Data-Sources.md`](./Sensitive-Data-Sources.md)  
**Milestone:** HBR6 in [milestones/2026-10-18-History-Backfill-Robustness.milestones.org](../milestones/2026-10-18-History-Backfill-Robustness.milestones.org)

This document is written to be reviewed on its own. It restates the parts
of the backfill it changes, so a reviewer who knows mail synchronization
but not Agent Harbor can judge it. It replaces the "Resuming" rules of
§6.6 of the domain spec, retires the never-implemented cursor plan of §6.3,
and adds no new outcome to §6.5.

## 1. Problem

`ah chat-history backfill` copies a user's existing conversations from a
chat provider's web app (ChatGPT, Claude, Gemini, Grok) into the local
encrypted history store. It reads them through the JSON endpoints the
provider's own web app calls, from inside a signed-in browser profile. The
provider rate-limits those endpoints. A throttled ChatGPT account refused
session tokens for between 20 minutes and 3.5 hours at a time, so one
account of about 1000 conversations needs several runs to copy.

The store records only what has been **fully captured**: a
`chat_sessions` row with a source capture (§3.4 of the domain spec). That
is the only resume state, and it has these consequences:

1. **The index is listed again and again.** Nothing records which
   conversations exist, so every run, and every 50-conversation chunk
   within a run, lists the whole account again before reading. Copying
   1000 new conversations costs about 240 listing requests on top of the
   1000 reads, and the listing traffic counts against the same rate limit.
2. **Changes after capture are never seen.** "Captured" means "has a
   source capture". A conversation the user continued after it was copied
   keeps its old turns until `--force` re-reads everything.
3. **Empty conversations are read on every run.** A conversation with no
   turns is never stored, so it never counts as captured
   (`issues/2026-10-20-backfill-counts-empty-conversations-as-skipped-existing.org`).
4. **Failures are not remembered.** A conversation that answers 404 under
   every account context is tried again on every run, at the front of the
   queue, with no record of the earlier failures.
5. **Progress cannot be stated.** "481 of 979 copied" is known only to the
   run that printed it. Nothing in the store says how many conversations
   the account has.
6. **Deletions are invisible.** A conversation deleted at the provider
   still looks like an ordinary captured one.

The `chat_backfill_cursors` table (§3.3) was designed as a cursor
(`high_watermark_conv_id`, `oldest_backfilled_conv_id`) but nothing reads
it to choose what to fetch. §6.6 already explains why a position in the
listing cannot be the resume state: the listing is ordered by last
activity and reorders whenever the user chats.

## 2. Goals and Non-Goals

Goals:

- The store states, for every conversation the provider has shown us, what
  is known about it: that it exists, whether and when its messages were
  copied, whether the copy is current, and why a read failed.
- A run resumes exactly where the previous one stopped, whether it was
  throttled, timed out or killed, without replaying a plan.
- A run lists the account at most once, and normally lists only the pages
  that contain changes.
- A conversation is read again only when the provider reports that it
  changed, or when the user asks.
- Progress and backlog are answered from the store
  (`ah chat-history status`).

Non-goals:

- Pushing changes back to the provider. The sync is one-way, provider to
  local.
- Deleting local copies when a conversation is deleted at the provider.
  The local store is an archive.
- Replacing the throttle window, pacing and retry rules of §6.6. They are
  kept as they are.
- Real-time sync. Runs are still started by the CLI or the background
  timer of §6.1.

## 3. Prior Art: Mail Synchronization

A mail client copying a large mailbox over a rate-limited, unreliable link
faces the same problem, and has had robust answers for decades. The design
borrows these:

| Mail mechanism                                                                                                                                                                                                                                                                                                                 | What it teaches                                                                                                            | Used here as                                                                                                                           |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| IMAP `UID` and `UIDVALIDITY` ([RFC 9051 §2.3.1.1](https://www.rfc-editor.org/rfc/rfc9051#section-2.3.1.1))                                                                                                                                                                                                                     | Identify an item by a stable server id, scoped to a container whose identity can change                                    | Key rows by the provider's conversation id, scoped by provider and account context                                                     |
| Headers first, bodies later: `FETCH ENVELOPE` vs `BODY.PEEK[]`; Thunderbird's per-message _offline_ flag; mbsync's sync state                                                                                                                                                                                                  | Knowing an item exists is separate from having its content, and the cheap step runs first                                  | Separate **envelope** (from the listing) and **body** (from the read) in each row                                                      |
| CONDSTORE `MODSEQ` and `CHANGEDSINCE` ([RFC 7162 §3.1](https://www.rfc-editor.org/rfc/rfc7162#section-3.1))                                                                                                                                                                                                                    | Compare a per-item change marker, not content, to find what changed                                                        | Compare the provider's `update_time` with the one the body was copied at                                                               |
| QRESYNC `VANISHED` ([RFC 7162 §3.2](https://www.rfc-editor.org/rfc/rfc7162#section-3.2)); JMAP `cannotCalculateChanges` ([RFC 8620 §5.2](https://www.rfc-editor.org/rfc/rfc8620#section-5.2)); Gmail's full sync when `history.list` answers 404 ([Gmail API sync guide](https://developers.google.com/gmail/api/guides/sync)) | Deletions need either server support or a full enumeration, and an incremental sync needs a defined fallback to a full one | Mark a conversation gone only after a **complete** listing; fall back to a complete listing when the incremental one cannot be trusted |
| Per-message commits in Maildir, mbsync and OfflineIMAP                                                                                                                                                                                                                                                                         | Each item's state change is durable on its own, so an interruption loses at most the item in flight                        | Each read commits its own state change                                                                                                 |

One thing has no mail counterpart: the providers give no server-wide
change counter (IMAP's `HIGHESTMODSEQ`, JMAP's state string, Gmail's
`historyId`). The only marker is each conversation's last-updated time in
a listing sorted by it. §5.3 shows how far that can stand in for one, and
where it cannot.

## 4. Data Model

### 4.1 Identity

A remote conversation is identified by `(provider, provider_conversation_id)`.
ChatGPT, Claude and Grok ids are UUIDs, and Gemini's are opaque ids unique
per provider, so the id needs no account scope to be unique. The same
account is often signed in on several managed profiles; §6.6 already
treats the skip set per provider for that reason, and this design keeps
that: one sync row per conversation, however many profiles list it.

The **account context** is the scope a read must be sent under:
ChatGPT's personal account or a Team/Enterprise workspace
(`ChatGPT-Account-Id`), and Claude's organization. A ChatGPT read under the
wrong context answers 404 (§6.6 "ChatGPT account context"). Each row
records the context that listed it, and which profiles can read it.

### 4.2 Tables

```sql
-- One row per conversation the provider has shown us. The envelope comes
-- from listings; the body state says what we hold of its messages.
CREATE TABLE IF NOT EXISTS chat_sync_conversations (
    provider                   TEXT NOT NULL,
    provider_conversation_id   TEXT NOT NULL,
    account_context            TEXT NOT NULL,  -- account/workspace/org id, or 'default'
    -- Envelope (from the listing).
    remote_created_at          TEXT,           -- RFC 3339 UTC, as the provider reports it
    remote_updated_at          TEXT,           -- RFC 3339 UTC; NULL when the provider gives none (§5.6)
    remote_archived            INTEGER NOT NULL DEFAULT 0,
    encrypted_envelope_blob    BLOB NOT NULL,  -- zstd + AEAD sealed { title, model?, raw listing item }
    first_listed_at            TEXT NOT NULL,
    last_listed_at             TEXT NOT NULL,
    -- Body state.
    body_state                 TEXT NOT NULL,  -- see §4.3
    fetched_remote_updated_at  TEXT,           -- the remote_updated_at the stored body was read at
    fetched_at                 TEXT,
    fetched_turn_count         INTEGER,
    session_id                 TEXT REFERENCES chat_sessions(session_id) ON DELETE SET NULL,
    attempts                   INTEGER NOT NULL DEFAULT 0,  -- consecutive failed reads
    last_error_status          INTEGER,        -- HTTP status; 0 when the request never completed
    last_error_kind            TEXT,           -- 'not-found' | 'forbidden' | 'server' | 'network' | 'parse'
    next_attempt_at            TEXT,
    -- Remote presence.
    gone_at                    TEXT,           -- set only by a complete listing (§5.4)
    PRIMARY KEY (provider, provider_conversation_id)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS idx_chat_sync_queue
    ON chat_sync_conversations (provider, body_state, remote_updated_at DESC);

-- Which profile listed which conversation, and when. A read uses a
-- profile that listed the conversation recently.
CREATE TABLE IF NOT EXISTS chat_sync_listed_by (
    provider                   TEXT NOT NULL,
    provider_conversation_id   TEXT NOT NULL,
    profile_name               TEXT NOT NULL,
    last_listed_at             TEXT NOT NULL,
    PRIMARY KEY (provider, provider_conversation_id, profile_name),
    FOREIGN KEY (provider, provider_conversation_id)
        REFERENCES chat_sync_conversations (provider, provider_conversation_id) ON DELETE CASCADE
) WITHOUT ROWID;

-- Per (provider, account context): the listing's own progress.
CREATE TABLE IF NOT EXISTS chat_sync_accounts (
    provider                   TEXT NOT NULL,
    account_context            TEXT NOT NULL,
    last_listing_started_at    TEXT,
    last_listing_completed_at  TEXT,           -- the last listing that reached the end (§5.4)
    last_complete_listing_count INTEGER,       -- how many conversations it returned
    listing_trusted            INTEGER NOT NULL DEFAULT 1, -- 0 after an order violation (§5.3)
    PRIMARY KEY (provider, account_context)
) WITHOUT ROWID;
```

Titles are content, so the envelope's title is sealed like
`encrypted_summary_blob` (§3.3); only routing data and timestamps are
plaintext, as they already are in `chat_sessions`. Once the database is
page-encrypted (SDS2/SDS3) those are protected too.

The per-(provider, profile) throttle window, last outcome and deferred
count stay in `chat_backfill_cursors` (§6.6 "What is stored"). The cursor
columns `high_watermark_conv_id`, `oldest_backfilled_conv_id` and
`backfill_complete` are no longer written; they stay in the table so older
binaries can still open the database.

### 4.3 Body states

| `body_state` | Meaning                                                             | Leaves it when                                                                                   |
| ------------ | ------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| `discovered` | Listed; no messages read yet                                        | read succeeds (`fetched` / `empty`) or fails (`failed`)                                          |
| `fetched`    | Body stored at `fetched_remote_updated_at`                          | a listing reports a newer `remote_updated_at` (`stale`)                                          |
| `stale`      | Stored body is older than the provider's latest                     | read succeeds (`fetched` / `empty`) or fails (`failed`; the old body is kept)                    |
| `empty`      | Read succeeded with zero turns at `fetched_remote_updated_at`       | a listing reports a newer `remote_updated_at` (`stale`)                                          |
| `failed`     | Last read failed; see `attempts`, `last_error_*`, `next_attempt_at` | a retry succeeds, or the conversation is parked (`unreadable`)                                   |
| `unreadable` | Failed with a final status `max_attempts` times                     | a listing reports a newer `remote_updated_at` (`stale` or `discovered`), or `--retry-unreadable` |

`gone_at` is orthogonal to `body_state`: a conversation deleted at the
provider keeps whatever body it had. If it is listed again, `gone_at` is
cleared.

A `failed` row that had a body before (it was `stale`) keeps that body and
its `fetched_remote_updated_at`, so search and the history view still show
the last good copy. `session_id` links to the `chat_sessions` row that
holds the body; that row's content and encryption are unchanged.

### 4.4 Invariants

1. Every `chat_sessions` row created by the backfill has exactly one
   `chat_sync_conversations` row pointing at it.
2. `body_state in (fetched, stale)` ⇔ the linked `chat_sessions` row has a
   source capture. A page-scraped row (§6.6) is never `fetched`: it is
   `discovered` or `stale`, so the endpoint read replaces it.
3. `fetched_remote_updated_at` is only ever set to the
   `remote_updated_at` that was current **before** the read started, never
   to the time of the read, so a change made during the read is not lost.
4. A state change is committed in the same transaction as the body write
   it describes.
5. `gone_at` is set only by a complete listing of that account context.

## 5. Algorithms

A run of `ah chat-history backfill` for one (provider, profile) has two
phases, as a mail client has: **envelope sync**, then **body fetch**. Both
are paced and throttle-stopped exactly as in §6.6.

### 5.1 Envelope sync

The listing is requested once per run and account context, newest-updated
first (ChatGPT `order=updated`; Claude, Grok and Gemini list by recency
already). For each page, in order:

1. Upsert every item's envelope. A new id becomes `discovered`. An item
   whose `remote_updated_at` is newer than `fetched_remote_updated_at`
   becomes `stale` if it was `fetched`, `empty` or `unreadable`. Record the
   profile in `chat_sync_listed_by`. Clear `gone_at`.
2. Check the page's order (§5.3). A violation marks the account context
   `listing_trusted = 0` and turns this listing into a complete one.
3. Decide whether to stop (§5.2).

Every page is committed before the next is requested, so a throttle stop
during the listing keeps what it saw.

### 5.2 The early stop

An incremental listing stops after the first page in which **every** item
is already known with the same `remote_updated_at` and `remote_archived`
as stored. The argument: each item on that page was last updated before
the previous listing saw it. A conversation that changed since then has
an update time after that listing, so it is newer than every item on the
page and the sorted listing would have placed it on this page or an
earlier one. So no item on a later page changed since it was last
listed. (New conversations are covered by the same argument: they are
newer than anything already known.)

The early stop is not used, and the listing runs to the end, when any of
these holds:

- the account context has never completed a listing
  (`last_listing_completed_at` is NULL), or is `listing_trusted = 0`;
- a complete listing is due: the last one is older than
  `backfill-full-listing-interval` (default 7 days; §6.1), or the user
  passed `--full-listing`;
- the provider gives no update times (§5.6).

Archived conversations come from a separate ChatGPT listing, which is not
sorted by when the conversation was archived. It runs with the same rule:
archiving changes `update_time` at ChatGPT; if a provider is found where
it does not, that provider's archived listing always runs to the end.

### 5.3 Trusting the order

The early stop relies on the listing being sorted by the same
`remote_updated_at` it reports. The host checks each page, and the CLI
checks across pages: every item's `remote_updated_at` must be no newer
than the previous item's. Equal times are allowed. Mail has
`HIGHESTMODSEQ`; here the order is the only guarantee, so it is checked
on every page and never assumed.

An item updated while the listing is being read moves to the front, and
may be missed by this listing; it is seen by the next one, which starts at
the front. An item may also be listed twice, which the upsert absorbs.
Neither case breaks the early-stop rule, which looks only at pages already
received.

### 5.4 Complete listings and deletions

A listing is **complete** when it reached the end of the account
context's index (an empty or short last page) without a throttle stop or
a time-budget stop. Only a complete listing:

- sets `last_listing_completed_at` and `last_complete_listing_count`;
- sets `gone_at` on every row of that account context that it did not
  list. Rows of other contexts, and rows listed by another profile since
  the listing started, are not touched;
- sets `listing_trusted = 1` again, when the order held throughout.

A conversation that stays gone is never deleted locally (§2). Reads are
not attempted for gone rows.

### 5.5 Body fetch

The work queue is computed from the store, never saved:

1. `discovered`, newest `remote_updated_at` first;
2. `stale`, newest first;
3. `failed` with `next_attempt_at` in the past, oldest `next_attempt_at`
   first.

Gone rows and rows whose account context this profile has not listed are
excluded. The run reads up to `--limit` conversations (default: no limit
for the CLI, `backfill-batch-limit` for the background timer). Each read:

- is sent under the row's `account_context`, with §6.6's single 404
  retry under each other context that listed it;
- on success, writes the `chat_sessions` row and sets `fetched` (or
  `empty` with zero turns), `fetched_remote_updated_at` (invariant 3),
  `fetched_turn_count`, `attempts = 0`, in one transaction;
- on a final status (404 under every context, 403 without a preceding
  429, another 4xx, a body that does not parse) increments `attempts`,
  records the error and sets `next_attempt_at = now + min(30 days, 1 h ×
4^(attempts−1))`. After `max_attempts` (5) it becomes `unreadable`;
- on a retryable status that ran out of attempts (5xx, status 0) records
  the error and sets `next_attempt_at = now + 15 min` without
  incrementing toward `unreadable`;
- on a throttle stop, leaves the row as it was. The throttle window is
  per profile and handled by §6.6.

`--force` adds every `fetched` and `empty` row to the queue as if it were
`stale`. `--retry-unreadable` adds `unreadable` rows.

### 5.6 Providers without update times

Gemini's listing does not always carry a last-updated time; the backfill
then uses the sidebar order (`timestamp_source = sidebar_rank`). For such
items `remote_updated_at` is NULL, the early stop is off, and change
detection falls back to the body: a row is re-read when its
`fetched_at` is older than `backfill-unversioned-refresh-days` (default
30), and set `stale` only if the new body's `content_hash` differs. The
spec records per provider whether its listing carries update times:

| Provider | Listing update time                | Early stop                                  |
| -------- | ---------------------------------- | ------------------------------------------- |
| ChatGPT  | `update_time`                      | yes                                         |
| Claude   | `updated_at`                       | yes                                         |
| Grok     | `modifyTime`                       | yes                                         |
| Gemini   | sometimes; otherwise sidebar order | only when every item on the page has a time |

HBR6 confirms each row of this table against the live providers and
corrects it.

### 5.7 RPC contract

A run sends the host two kinds of request instead of the current one
`backfillThreads` per 50-conversation chunk:

- `listConversationEnvelopes { service, profile, contexts?, knownEnvelopes?,
fullListing, requestSpacingMs }` returns pages of envelopes, with
  `complete`, `orderViolation` and `throttleStop`. `knownEnvelopes` maps id
  to `(remote_updated_at, remote_archived)` for the early stop; it holds
  ids and times only, no content. The CLI writes each page as it arrives,
  or, if the host returns at the end, writes all pages before reading.
- `fetchConversations { service, profile, items: [{ id, accountContext,
otherContexts }], requestSpacingMs, throttledEarlier }` returns threads,
  failures, `deferred` and `throttleStop`, as `backfillThreads` does now,
  but lists nothing.

The CLI still splits the reads into chunks so a long run is not lost to
one RPC's timeout, but no chunk lists again. `backfillThreads` stays for
one release for older CLIs.

## 6. Migration

Migrations are added after the existing ones, and no existing migration
is renumbered or edited
(`issues/2026-10-20-renumbered-wa5-migration-locks-out-databases-migrated-before-it-landed.org`).
The migration creates the tables and fills `chat_sync_conversations` from
the backfilled `chat_sessions` rows:

- A row with a source capture becomes `fetched`. When its
  `timestamp_source` metadata is `provider`, `fetched_remote_updated_at`
  is its `updated_at`. That value is the latest of the provider's update
  time and the turn times, so a later listing that reports a newer time
  means the conversation really changed.
- A row with other timestamp sources becomes `fetched` with
  `fetched_remote_updated_at` NULL. The first listing adopts the listed
  time without a re-read, and the row is marked `adopted` in the report.
  This accepts that a conversation changed between its capture and the
  migration is not re-read until `--force`; re-reading every such row at
  once would trigger the throttle the migration is meant to avoid.
- A page-scraped row becomes `discovered`, so it is read through the
  endpoint, as §6.6 already intends.
- `account_context` is `default` until the first listing names it.

The migration reads no encrypted content and needs no key, so it runs
when the store opens.

## 7. Reporting

`ah chat-history status` and its `--json` gain a per-(provider, account
context) block computed from the store:

```json
{
  "provider": "chatgpt",
  "accountContext": "default",
  "listed": 979,
  "byState": {
    "discovered": 498,
    "fetched": 470,
    "stale": 2,
    "empty": 6,
    "failed": 3,
    "unreadable": 0
  },
  "gone": 0,
  "lastCompleteListingAt": "2026-10-21T03:01:00Z",
  "listingTrusted": true,
  "nextAttemptAt": "2026-10-21T04:00:00Z"
}
```

Account ids are shown as `default`, `account <n>` or `workspace <n>` in
text output, as §6.6 logs them. Each `backfill --json` sweep entry gains
`listedCount`, `listingComplete`, `earlyStop`, `newCount`, `staleCount`
and `emptyCount`; `skippedExistingCount` counts only rows that were
`fetched` and unchanged.

## 8. Failure Analysis

| Event                                | Effect                                                                                                                                               |
| ------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| Killed during the listing            | Pages committed so far are kept; the next run lists again from the front and stops early at known pages                                              |
| Throttled during the listing         | As killed; the throttle window delays the next run (§6.6)                                                                                            |
| Killed between two reads             | Every completed read is committed with its state (invariant 4); the in-flight one stays in its old state                                             |
| Conversation changes during its read | `fetched_remote_updated_at` is the pre-read time (invariant 3); the next listing sees a newer time and marks it `stale`                              |
| Provider reorders the listing        | The order check fails, the listing becomes complete, `listing_trusted = 0` until a complete listing holds its order                                  |
| Account removed from a profile       | Its rows are excluded from that profile's queue (they have no recent `chat_sync_listed_by` entry); another profile with the account still reads them |
| Two profiles list the same account   | One row per conversation; reads go through either profile; the per-profile throttle windows still apply                                              |
| Store write fails                    | The sweep is `error` and stops, as in §6.5; the row keeps its earlier state                                                                          |

## 9. Tests

Run against the real SQLite store and the fixture provider host that the
existing backfill tests use. The fixture serves a listing and per-id
reads, and can throttle, reorder and change items between runs. That is
the only mock, because the real providers cannot be driven into these
states on demand.

1. A first run lists everything; a second run with no changes sends
   exactly one listing page per context and no reads.
2. A run throttled after 300 of 1000 reads, then resumed, reads the other
   700 and sends no listing pages beyond the first unchanged page.
3. A conversation updated at the provider becomes `stale` and is read
   once; its search results show the new turns.
4. An empty conversation is read once and never again until its update
   time changes.
5. A conversation that answers 404 everywhere is retried on the backoff
   schedule and becomes `unreadable` after five attempts; a newer update
   time revives it.
6. A deleted conversation is marked gone only by a complete listing, and
   its local copy stays searchable.
7. A listing whose page order is broken is completed and marks the
   context untrusted.
8. A process killed between two reads (the test kills the CLI) loses no
   completed read and repeats no listing page beyond the first unchanged
   one.
9. The migration from a store written by the current release produces
   the states of §6, and the first run after it re-reads only rows whose
   listed time is newer.
10. A database migrated by this release still opens with the previous
    release (added tables and columns only).

## 10. Open Questions

1. **Does archiving change `update_time` at every provider?** If not, the
   archived listing always runs complete (§5.2). HBR6 checks it live.
2. **Is the ChatGPT listing order exactly `update_time`?** The order check
   (§5.3) makes a wrong assumption safe but expensive; the live data
   decides whether the early stop helps there.
3. **Should a title rename make a conversation `stale`?** At ChatGPT a
   rename changes `update_time`, so it does. The cost is one read, so this
   design accepts it rather than comparing titles.
4. **Unreadable thresholds.** Five attempts with 1 h × 4ⁿ backoff (capped
   at 30 days) is a first guess, to be revised from the HBR5 failures.
