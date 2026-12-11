<!-- cspell:words snorlax reattribute Yyqf mple -->

# Chat History Sync State: Per-Conversation Envelopes and Bodies

**Status:** ✓ Implemented (HBR6; HBR7: the reasons and the status model of §7.1; HBR8, 2026-10-25: accounts keyed by the provider's stable account id, the email as a label (§4.1 to §4.1.4), and the removal of everything that served stores written under the email key, among them the automatic re-key that HBR7 phase 2 implemented) | ☐ Planned: the live check of §10 question 12 and the operator's one-time migration (HBR8); the §10 live checks of questions 1 and 4 (2 and 3 answered on 2026-10-22). Re-attribution (§6.5) was dropped on 2026-10-23  
**Primary Crates:** `ah-local-db` (`chat_history`), `ah-cli` (`chat_history_cmd`), `electron-app` (`browser-automation/chat-history`)  
**Related Specs:** [`Encrypted-Chat-History-Database.md`](./Encrypted-Chat-History-Database.md) (§3.3 schema, §6 backfill, "Moving history between devices"), [`CLI/chat-history.md`](./CLI/chat-history.md), [`Chat-History-Account-Key-Migration.md`](./Chat-History-Account-Key-Migration.md) (the one-time conversion of the operator's email-keyed stores, with the repair of their wrong attributions), [`Sensitive-Data-Sources.md`](./Sensitive-Data-Sources.md)  
**Milestone:** HBR6, HBR7 and HBR8 in [milestones/2026-10-18-History-Backfill-Robustness.milestones.org](../milestones/2026-10-18-History-Backfill-Robustness.milestones.org)

This document is written to be reviewed on its own. It restates the parts
of the backfill it changes, so a reviewer who knows mail synchronization
but not Agent Harbor can judge it. It replaces the "Resuming" rules of
§6.6 of the domain spec (`Encrypted-Chat-History-Database.md`), retires the
never-implemented cursor plan of §6.3, and adds no new outcome to §6.5.
Code references are to the `agent-harbor` repository as of 2026-10-21.

## 1. Problem

`ah chat-history backfill` copies a user's existing conversations from a
chat provider's web app (ChatGPT, Claude, Gemini, Grok) into the local
encrypted history store. It reads them through the JSON endpoints the
provider's own web app calls, from inside a signed-in browser profile
(`electron-app/src/main/browser-automation/chat-history/backfill.ts`). The
provider rate-limits those endpoints. A throttled ChatGPT account refused
session tokens for between 20 minutes and 3.5 hours at a time, so one
account of about 1000 conversations needs several runs to copy.

Today the store records only what has been **fully captured**: a
`chat_sessions` row with a source capture (`encrypted_source_blob IS NOT
NULL`). That is the only resume state, and it has these consequences:

1. **The index is listed again and again.** Nothing records which
   conversations exist. The CLI asks for conversations in chunks of 50
   (`BACKFILL_CHUNK_SIZE`, `crates/ah-cli/src/chat_history_cmd.rs`), each
   chunk starts a new automation host, and each host lists the account
   again before reading. Copying 1000 new ChatGPT conversations costs about
   20 chunks × (the account check plus about 11 listing pages) on top of the
   1000 reads, and the listing traffic counts against the same rate limit.
2. **Changes after capture are never seen.** "Captured" means "has a
   source capture". A conversation the user continued after it was copied
   keeps its old turns until `--force` re-reads everything.
3. **Empty conversations are read on every chunk and every run.** A
   conversation with no turns is never stored (`finishThread` returns
   nothing for zero turns), so it never counts as captured, and the report
   counts it as `skippedExistingCount`
   (`issues/2026-10-20-backfill-counts-empty-conversations-as-skipped-existing.org`).
4. **Failures are not remembered.** A conversation that answers 404 under
   every account context is tried again on every run, at the front of the
   queue, with no record of the earlier failures. A detail body that does
   not parse is dropped without being reported at all (`backfill.ts`, the
   `if (!body || !detail) continue;` of each provider).
5. **Progress cannot be stated.** "481 of 979 copied" is known only to the
   run that printed it. Nothing in the store says how many conversations
   the account has, and a sweep that stops listing early reports unread
   conversations as already captured
   (`issues/2026-10-20-chatgpt-backfill-reports-an-unanswered-session-endpoint-as-signed-out.org`,
   "759 skipped-existing, none captured").
6. **Deletions are invisible.** A conversation deleted at the provider
   still looks like an ordinary captured one.
7. **The same conversation is stored more than once.** A backfilled
   session's id is `<provider>:<profile_name>:<conversation id>`
   (`chat_history_cmd.rs`, the `session_id` of the upsert), and both the
   primary key and the unique index `idx_chat_sessions_provider_conv`
   (`provider, profile_name, provider_conversation_id`) include the profile
   name. The same account signed in on two managed profiles, or a profile
   renamed (for example from `profile-2` to an email-derived name), gives
   two rows for one conversation. Such pairs exist in real databases.
8. **The Grok and Gemini listings are cut to the chunk size.** The host
   passes the chunk's limit as `maxThreads`, and the Grok listing stops
   paging once it holds that many conversations (one page: Grok answers at
   most 60 a page although 100 are asked for, live check 2026-10-22),
   Gemini's once it holds 50; the skip set is applied after the cut.
   Conversations older than the newest 60 (Grok) or 50 (Gemini) are never
   listed
   (`issues/2026-10-21-grok-and-gemini-backfill-list-only-the-newest-chunk-of-conversations.org`).
   The HBR5 sweep hit it: one account (P1) lists 399 Grok conversations,
   of which HBR5 captured 60.

The `chat_backfill_cursors` table (§3.3 of the domain spec) was designed
as a cursor (`high_watermark_conv_id`, `oldest_backfilled_conv_id`). The
CLI writes those columns after every chunk (`record_backfill_sweep_success`)
but nothing reads them to choose what to fetch. §6.6 already explains why
a position in the listing cannot be the resume state of the listing's
front: the listing is ordered by last activity and reorders whenever the
user chats. Conversations nobody touches keep their relative order, so a
full listing cut by the provider's cap resumes its tail from where it
stopped (§5.4).

## 2. Goals and Non-Goals

Goals:

- The store states, for every conversation the provider has shown us, what
  is known about it: that it exists, whether and when its messages were
  copied, whether the copy is current, and why a read failed.
- One conversation of one account is one row, whichever profile listed or
  read it, and existing duplicates are merged.
- A run resumes exactly where the previous one stopped, whether it was
  throttled, timed out or killed, without replaying a plan.
- A run lists each account at most once, and, where the provider's listing
  allows it (§5.6), lists only the pages that can contain changes.
- A conversation is read again only when the provider reports that it
  changed, or when the user asks.
- Progress and backlog are answered from the store
  (`ah chat-history status`).

Non-goals:

- Pushing changes back to the provider. The sync is one-way, provider to
  local.
- Deleting local copies when a conversation is deleted at the provider.
  The local store is an archive. (Merging two local copies of the same
  conversation, §6.3, is not a deletion of history.)
- Replacing the throttle window, pacing and retry rules of §6.6. They are
  kept as they are.
- Real-time sync, and the background timer. §6.1/§6.3 of the domain spec
  describe a timer driven by `backfill-interval-secs`; no daemon code
  implements it today. Runs are started by the CLI.

## 3. Prior Art: Mail Synchronization

A mail client copying a large mailbox over a rate-limited, unreliable link
faces the same problem, and has had robust answers for decades. The design
borrows these:

| Mail mechanism                                                                                                                                                                                                                                                                                                                 | What it teaches                                                                                                            | Used here as                                                                                                                           |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| IMAP `UID` and `UIDVALIDITY` ([RFC 9051 §2.3.1.1](https://www.rfc-editor.org/rfc/rfc9051#section-2.3.1.1))                                                                                                                                                                                                                     | Identify an item by a stable server id, scoped to a container whose identity can change                                    | Key rows by the provider's conversation id, scoped by provider and account                                                             |
| Headers first, bodies later: `FETCH ENVELOPE` vs `BODY.PEEK[]`; Thunderbird's per-message _offline_ flag; mbsync's sync state                                                                                                                                                                                                  | Knowing an item exists is separate from having its content, and the cheap step runs first                                  | Separate **envelope** (from the listing) and **body** (from the read) in each row                                                      |
| CONDSTORE `MODSEQ` and `CHANGEDSINCE` ([RFC 7162 §3.1](https://www.rfc-editor.org/rfc/rfc7162#section-3.1))                                                                                                                                                                                                                    | Compare a per-item change marker, not content, to find what changed                                                        | Compare the provider's update time with the one the body was copied at                                                                 |
| `HIGHESTMODSEQ` ([RFC 7162 §3.1.2.1](https://www.rfc-editor.org/rfc/rfc7162#section-3.1.2.1))                                                                                                                                                                                                                                  | A per-mailbox high-water mark says what the client is in sync with                                                         | A per-account **watermark** of provider update times, moved only by a listing that ended cleanly (§5.2)                                |
| QRESYNC `VANISHED` ([RFC 7162 §3.2](https://www.rfc-editor.org/rfc/rfc7162#section-3.2)); JMAP `cannotCalculateChanges` ([RFC 8620 §5.2](https://www.rfc-editor.org/rfc/rfc8620#section-5.2)); Gmail's full sync when `history.list` answers 404 ([Gmail API sync guide](https://developers.google.com/gmail/api/guides/sync)) | Deletions need either server support or a full enumeration, and an incremental sync needs a defined fallback to a full one | Mark a conversation gone only after a **complete** listing; fall back to a complete listing when the incremental one cannot be trusted |
| Per-message commits in Maildir, mbsync and OfflineIMAP                                                                                                                                                                                                                                                                         | Each item's state change is durable on its own, so an interruption loses at most the item in flight                        | Each read commits its own state change                                                                                                 |

One thing has no direct mail counterpart: the providers give no server-wide
change counter (IMAP's `HIGHESTMODSEQ`, JMAP's state string, Gmail's
`historyId`). The only marker is each conversation's last-updated time in
a listing that is believed to be sorted by it. §5.2 and §5.3 show how far
that can stand in for one, and §5.6 says per provider where it cannot.

## 4. Data Model

### 4.1 Identity

A remote conversation is identified by
**`(provider, account_key, provider_conversation_id)`**. The browser
profile is only an attribute: which profiles listed the conversation, and
under which account context (§4.2 `chat_sync_listings`). (Operator
decision, 2026-10-21.)

Conversation ids are UUIDs at ChatGPT, Claude and Grok and opaque ids at
Gemini, so they are in practice unique per provider; the account in the
key scopes listings, completeness and deletions to one account, and keeps
two accounts' rows apart should a provider ever show one id to both.
Gemini ids appear both bare and `c_`-prefixed; the key uses the bare form
(`bareGeminiConversationId`, `adapters/gemini/history-rpc.ts`). Stored rows
are not uniformly bare: `mergeGeminiConversationTimes` keeps a sidebar row's
own id and makes only the RPC-only rows bare, so the seeding (§6.2) and the
merge (§6.3) strip a leading `c_` from a stored Gemini id before they key or
compare it.

**The account** is the signed-in person at the provider, not a profile,
not a workspace and not an email. It is identified by the **provider's
stable per-person account id**, and `account_key` is `id:` followed by that
id. (Operator decision, 2026-10-25, replacing the email key of HBR6 and
HBR7; implemented by HBR8.) The email is a display label only (§4.1.3): it is
updated whenever the provider reports a new one, and it is never part of a
key, an AAD or a key derivation.

| Provider | Account id (the key)                                                         | Read from, and when                                                                                                                                                             | Not the key                                                                                                    | Email label                                                | Account context (the scope a read is sent under)                                                                                               |
| -------- | ---------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| ChatGPT  | `user.id`: `user-` and 24 letters or digits                                  | `GET /api/auth/session`, which the host already reads for the token before the first listing page (`sessionUserId`, `page-fetch.ts`); given even when the JSON reports an error | the workspace id (`account.id`, `chatgpt_account_id`), the token's `sub`, `accounts/check`'s `account_user_id` | `user.email`                                               | `ChatGPT-Account-Id`: the `_account` cookie's account, then every account of `accounts/check/v4-2023-04-27`; `default` only when none resolves |
| Claude   | `account.uuid`, a UUID                                                       | `GET /api/bootstrap`, the first request of `listClaudeConversations`                                                                                                            | the organization uuid                                                                                          | `account.email_address`                                    | The organization uuid (`/api/organizations`), which is also in every read's path                                                               |
| Gemini   | `WIZ_global_data.S06Grb`: 16 to 25 digits (21 observed, a Google account id) | the page HTML, after the page load and before the first RPC; not read by the host today                                                                                         | other email-shaped `WIZ_global_data` keys (static configuration), the per-load `FdrFJe`                        | `WIZ_global_data.oPEP7c`, else the account control's label | `default` (no context)                                                                                                                         |
| Grok     | `session.userId`, a UUID                                                     | one paced `GET /api/auth/session` (the app's own request on load) before the first listing page; not sent by the host today                                                     | `sessionId`, the linked X account (`xUserId`, `xUsername`)                                                     | `session.email`, else the login check's label              | `default` (no context). The session's organization fields were empty on every account checked                                                  |

The evidence is the read-only check of 2026-10-25
(`specs/evidence/chat-history-sync-state/account-ids-2026-10-25/`). Two
profiles signed in to one account reported one id, for ChatGPT and Grok;
different accounts reported different ids. For Claude and Gemini only one
signed-in account was available, so that check is weak for them (§10,
question 12). §4.1.2 gives each provider's extraction and validation.

- **The profile name is never an account key**, and neither is an email,
  a recorded value of the profile's `metadata.json` or another provider's
  id. A sweep for which the provider gives no valid id stops for that
  profile and writes nothing (§4.1.1).
- **Account contexts are attributes, not accounts.** A conversation
  belongs to `(provider, account_key)`; the context is the scope under
  which a listing named it and a read must be sent (§4.2
  `chat_sync_listings`). One person in two ChatGPT workspaces, or two
  Claude organizations, is one account with listing rows per context. Two
  people never share an account key, even in one workspace: each person's
  listing is keyed by their own id. Should a provider ever list one
  conversation id to two accounts (a shared workspace conversation), it is
  two rows, one per account, and `status --details` lists it among the
  conversations under two accounts (§7.1).
- The `default` context of every provider is scoped by `account_key`, so
  two users' `default` listings are never one listing.
- **Archive accounts.** A store converted by the one-time migration may
  also hold archive accounts, keyed `archived:<n>`, which have no provider
  id and are never swept (§4.1.4).

**Adding a provider.** This is the rule for every future cloud LLM account
type. A new provider adapter can be added only when its specification
names:

1. its **stable per-person id**: an identifier the provider assigns to the
   person, which does not change when the email, the workspace or the
   sign-in method changes, and which no two people share;
2. its **source**: the endpoint and field, or the page data, that the
   adapter reads it from in the signed-in session, and what in the same
   session is not the id (workspace and organization ids, a sign-in
   method's subject, linked accounts);
3. **when in a sweep it is available**: before the first listing page is
   recorded, and in every new host session before the first request whose
   result is recorded (§4.1.1);
4. its **validation**: the shape the adapter checks, and any second source
   it must agree with;
5. where the **email label** comes from, if anywhere.

A provider that offers no such id is not added. There is no email or
profile fallback.

### 4.1.1 Where a sweep's account id and email come from

> **Status:** ✓ Implemented (HBR8, 2026-10-25). Replaces the email resolution
> that HBR7 implemented (`sweep_with_host`, `recorded_email_fallback`,
> `reportedAccountEmail`), the fallback rules HBR6 implemented before it,
> and the re-key of an email change (HBR7 phase 2), which are removed.

The id decides the account a sweep's conversations are stored under, so it
comes only from the signed-in session, as the provider reports it:

- **The host establishes the id when it opens a session** for a sweep, by
  the provider's rule of §4.1.2, before it answers the first request. It
  returns `providerAccountId` (and `accountEmail`, when the provider gives
  one) in every `listConversationEnvelopes` and `fetchConversations`
  result (§5.7). The CLI records nothing of a result before it has the
  sweep's id.
- **No id, no sweep.** When the session gives no id, or the id fails its
  validation (§4.1.2), the host answers the first request with the
  JSON-RPC error `-32007` (`AccountIdUnavailable`, with `data: {"check"}`
  naming the failed check). The sweep ends `error` with the reason
  `account-id-unavailable` (Encrypted-Chat-History-Database.md §6.5
  "Reasons") and records nothing but the profile's outcome (§7.1). No
  conversation is listed into the store or read. There is no fallback to
  an email, to the profile's `metadata.json` or to the profile name.
  Two cases are not `account-id-unavailable` (review notes of 2026-10-25,
  implementation of HBR8):
  - **A signed-out page.** When the session gives no id at all, the host
    checks the login again, as after an empty listing; a page that check
    finds signed out answers `-32003`, and the sweep is `signed-out`. An
    id that is present but fails its check is always `-32007`.
  - **A throttled id request.** When the request that reads the id
    (Claude's `/api/bootstrap`, Grok's `/api/auth/session`) is refused by
    the provider's rate limit (a throttle stop of the paced queue, §6.6 of
    the domain spec), the host answers `-32007` with `data.check`
    `account-id-request-throttled` and `data.throttleStop`, without the
    login re-check. The CLI treats it as a throttle stop of any other
    request: the sweep ends `throttled` and records the profile's throttle
    window (§4.2 "Throttle state"); the account's window too when the sweep
    already has its id (a replacement host). Nothing else is recorded.
- **The account must not change during a sweep.** A sweep may span host
  sessions (a host that dies is replaced, §5). Every result carries the
  id; one that differs from the id the sweep started with is not
  recorded, and the sweep ends `error` with the reason `account-changed`.
  What earlier results committed stays: it was recorded under the id that
  read it. The next sweep of the profile records the new account.
- **The email is optional.** A session that reports none leaves the
  account's label as it is (§4.1.3). It never stops a sweep.
- **The profile's recorded email is a label.** `providerEmails.<provider>`
  of the profile's `metadata.json` is written only from an email the
  provider reported in a sweep. It labels the profile where the store has
  no account for it (§7.1) and lets `--browser-profile <email>` select the
  profile. It is never read to key anything. `ah desktop login-session
--service <p>`, `ah browser-profiles import-cookies` and `copy-cookies`
  still remove it for the providers whose session they replace, so the
  label never outlives its session. The top-level `email` is neither read
  nor written by the backfill or by `status`.

These rules leave nothing for a stale record to decide. HBR6 and HBR7
resolved an email through recorded values, with three defects that could
store a conversation under an account the provider never reported for it
(the HBR6 review notes of 2026-10-22: the cross-provider fallback, a
fallback written back as `providerEmails.<provider>`, and a recorded
email that outlived its session). None of them has a counterpart once the
id comes only from the session. The conversations those defects stored
under a wrong email are moved once, by the migration of the operator's
stores (§4.1.4).

### 4.1.2 Account ids per provider

> **Status:** ✓ Implemented (HBR8, 2026-10-25). This section previously
> specified the automatic re-key of an email change by provider user id
> (HBR7 phase 2). With the id as the key, an email change is a label
> update (§4.1.3); the re-key, its table `chat_account_rekeys` and its
> reports are removed (review notes of 2026-10-25). A reference to §4.1.2
> in a review note or an open question dated before 2026-10-25 is to the
> removed re-key.

How the host obtains the id, per provider. Each rule names the request,
which is one the web app or the backfill already sends, and when it is
sent. The values are normalized as stated (UUIDs lowercased) before they
are compared or stored.

- **ChatGPT.** `user.id` of `GET /api/auth/session`, the response the host
  already reads for the access token before the first listing page
  (`page-fetch.ts`, `sessionUserId`). Valid when it is `user-` followed by
  24 ASCII letters or digits. It is present even when the session JSON
  carries an `error` (a token-refresh failure, 2026-10-25), so a session
  whose token cannot be refreshed still names its account; the listing
  then fails as it does today. The workspace (`account.id`, the JWT's
  `chatgpt_account_id`) is the account context, not the key. The JWT's
  `sub` names the sign-in method, and each `accounts/check` entry's
  `account_user_id` names the person within one workspace: neither is the
  key.
- **Claude.** `account.uuid` of `GET /api/bootstrap`, the first request of
  `listClaudeConversations`, before `/api/organizations`. Valid when it is a
  UUID. A bootstrap whose `account` is null is a signed-out session (§6.5
  of the domain spec), not a missing id. The organization uuids are the
  account contexts; the one organization observed was not the account
  uuid.
- **Gemini.** `S06Grb` of `window.WIZ_global_data`, read from the page the
  listing RPCs are sent from, after its final navigation and before the
  first `MaZiqc` request. No request is sent for it. Google obfuscates
  these key names and may rename them, so the host trusts the value only
  when all of these hold, and otherwise answers `-32007`:
  - `SNlM0e` is present (a signed-in page);
  - `S06Grb` is a string of 16 to 25 decimal digits;
  - at least one of `W3Yyqf` and `qDCSke` is present, and every one present
    equals `S06Grb` (they did on 2026-10-25);
  - when both `oPEP7c` and the account control's label carry an email,
    they are equal.

  A multi-login page reports the account of its `/u/N` path; the host
  reads the id from the same page whose session the RPCs use, so the id
  and the listing describe one account.

- **Grok.** `session.userId` of `GET /api/auth/session`, which the web app
  itself sends on load. The host sends it once per host session, through
  the paced queue, before the first listing page; it is the one request
  HBR8 adds to a Grok sweep. Valid when it is a UUID and, when the page can
  read the `x-userid` cookie, equal to it. `sessionId` is not the id, and
  the linked X account (`xUserId`, `xUsername`) is never the key: one X
  account can be linked to another Grok account later. The response's
  `email` is the label, so a Grok account whose login label carries no
  email is now swept (§10, question 6).

### 4.1.3 The email label

> **Status:** ✓ Implemented (HBR8, 2026-10-25).

- **Where.** `chat_accounts.email` (§4.2), lowercased, with
  `email_reported_at`, the time of the sweep that last reported it.
  `chat_sessions.account_email` holds the same label for each of the
  account's sessions, as a plaintext copy for the filters, the REST
  responses and `list` (Encrypted-Chat-History-Database.md §7.1).
- **When it changes.** In the transaction that commits a sweep's first
  listing page, when the session reported an email that differs from the
  stored label: `chat_accounts.email` and `email_reported_at` are set, and
  every `chat_sessions.account_email` of the account is set to the new
  label. That is one plaintext `UPDATE`; no payload is opened or sealed
  again. A sweep that reports the same email only moves
  `email_reported_at`. A sweep that reports none changes nothing.
- **What a session shows.** The sealed payload's
  `extra_metadata.account_email` keeps the email the session was captured
  under, and is not the label. `decrypt_session_row` takes the account
  email from the column for a session that has an account key, so `show`,
  search results and `export` print the account's current label.
- **Never a key.** The label is not part of `account_key`, of any AAD or
  of the envelope key derivation (§4.2), so changing it moves nothing.
- **Two cases that are no longer special.** An **email change** at the
  provider is a label update: the account, its conversations and its
  listing state stay as they are, and `status` shows the new email.
  **Two accounts with the same email** (one email used by two people, or
  an account deleted and created again under its address) are two
  accounts with two keys. `status` shows each under its label; when two
  accounts of one provider would print the same label, each is followed by
  `(id …<the id's last 6 characters>)` (CLI/chat-history.md § "ah
  chat-history status"). An account with no label prints as
  `<Provider> account …<last 6>`.

### 4.1.4 Stores written under the email key

> **Status:** ✓ Implemented (HBR8, 2026-10-25).

There are no external users (operator decision, 2026-10-25). The product
therefore carries no code for a store written under the email key by HBR6
or HBR7: it neither reads nor adopts `email:` keys, re-keys nothing, and
`status` has no "older release" handling. The operator's stores are
converted once, outside the CLI, by
[Chat-History-Account-Key-Migration.md](Chat-History-Account-Key-Migration.md),
which also moves the conversations those releases stored under a wrong
email. No release ships it, and it is retired once the operator's stores
are migrated.

That migration creates **archive accounts** for accounts that can never be
signed in again (that document's §7; _Approved 2026-12-08 by ZK (§10
question 13: unresolvable accounts)._):

- `account_key` is `archived:<n>`, a positive number unique per provider,
  assigned in the migration's map, so every device migrated with the same
  map gives the same key. `chat_accounts.provider_account_id` is NULL and
  `archived_at` is set; the label is the account's last email.
- No sweep resolves to an archive account, because a sweep's key is always
  `id:<id>`. Its conversations have no listing rows, so no profile queues
  them for a read, and no listing marks them gone (§5.4).
- They stay searchable, and `show`, `export` and `import` carry them like
  any other account's. `status` lists the account as archived and never as
  needing attention (CLI/chat-history.md).
- If the person signs in again later, their sweeps key the account by its
  id, and its conversations are listed under that key as new rows. The
  archived copies are not moved; `status --details` lists such
  conversations among those under two accounts.

### 4.2 Tables

```sql
-- One row per conversation of one account that a provider listing has
-- shown us. The envelope comes from listings; the body state says what we
-- hold of its messages.
CREATE TABLE IF NOT EXISTS chat_sync_conversations (
    provider                   TEXT NOT NULL,
    account_key                TEXT NOT NULL,  -- 'id:<provider account id>' (§4.1); 'archived:<n>' only in a migrated store (§4.1.4)
    provider_conversation_id   TEXT NOT NULL,  -- Gemini: bare form
    -- Envelope (from the listing).
    remote_created_at          TEXT,           -- canonical UTC (§4.5); NULL when the listing gives none (Gemini)
    remote_updated_at          TEXT,           -- canonical UTC (§4.5); NULL when the provider gives none (§5.6)
    remote_archived            INTEGER NOT NULL DEFAULT 0, -- 1 when it came from the archived listing (ChatGPT)
    encrypted_envelope_blob    BLOB,           -- zstd + AEAD sealed { title, model? }; NULL for rows no listing has named (§6.2)
    first_listed_at            TEXT,           -- local time; NULL for rows no listing has named
    last_listed_at             TEXT,
    -- Body state.
    body_state                 TEXT NOT NULL,  -- see §4.3
    fetched_remote_updated_at  TEXT,           -- the remote_updated_at the stored body was read at (invariant 3)
    fetched_at                 TEXT,
    fetched_turn_count         INTEGER,
    session_id                 TEXT UNIQUE,    -- the chat_sessions row holding the body
    attempts                   INTEGER NOT NULL DEFAULT 0,  -- consecutive failed reads
    last_error_status          INTEGER,        -- HTTP status; 0 when the request never completed
    last_error_kind            TEXT,           -- 'not-found' | 'forbidden' | 'client' | 'server' | 'network' | 'parse' | 'page-only'
    next_attempt_at            TEXT,
    -- Remote presence.
    gone_at                    TEXT,           -- set only by a complete listing (§5.4)
    PRIMARY KEY (provider, account_key, provider_conversation_id)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS idx_chat_sync_queue
    ON chat_sync_conversations (provider, account_key, body_state, remote_updated_at DESC);

-- The profile attribute: which profile listed which conversation, under
-- which account context, and when. A read uses a profile that listed the
-- conversation, under the context it was listed in.
CREATE TABLE IF NOT EXISTS chat_sync_listings (
    provider                   TEXT NOT NULL,
    account_key                TEXT NOT NULL,
    provider_conversation_id   TEXT NOT NULL,
    profile_name               TEXT NOT NULL,
    account_context            TEXT NOT NULL,  -- ChatGPT account id, Claude org uuid, or 'default'
    context_rank               INTEGER NOT NULL, -- the context's position in that profile's listing order (§6.6: first explicit context first)
    last_listed_at             TEXT NOT NULL,
    PRIMARY KEY (provider, account_key, provider_conversation_id, profile_name, account_context),
    FOREIGN KEY (provider, account_key, provider_conversation_id)
        REFERENCES chat_sync_conversations (provider, account_key, provider_conversation_id)
        ON DELETE CASCADE ON UPDATE CASCADE
) WITHOUT ROWID;

-- Per (provider, account, context): the listing's own progress.
CREATE TABLE IF NOT EXISTS chat_sync_accounts (
    provider                    TEXT NOT NULL,
    account_key                 TEXT NOT NULL,
    account_context             TEXT NOT NULL,
    watermark                   TEXT,          -- §5.2; NULL until a listing ends cleanly
    archived_watermark          TEXT,          -- the same for the ChatGPT archived listing (§5.1); NULL elsewhere
    last_listing_started_at     TEXT,
    last_listing_completed_at   TEXT,          -- the last complete listing (§5.4)
    last_complete_listing_count INTEGER,       -- how many conversations it returned
    listing_trusted             INTEGER NOT NULL DEFAULT 1, -- 0 after an order violation (§5.3)
    -- §5.4: a full listing stopped at the provider's cap, until a run reaches its end.
    scan_generation_started_at  TEXT,          -- when its first run started; NULL when none is open
    scan_continuation           TEXT,          -- where it stopped: Grok's page token, ChatGPT's listing (default or archived) and offset
    PRIMARY KEY (provider, account_key, account_context)
) WITHOUT ROWID;

-- Per (provider, account): the throttle window. The provider rate-limits
-- the signed-in user, not the browser profile, so every profile of one
-- account shares it (§4.2 "Throttle state").
CREATE TABLE IF NOT EXISTS chat_sync_account_throttle (
    provider                    TEXT NOT NULL,
    account_key                 TEXT NOT NULL,
    throttled_until             TEXT,          -- as chat_backfill_cursors.throttled_until (§6.6)
    last_outcome                TEXT,
    deferred_count              INTEGER NOT NULL DEFAULT 0,
    updated_at                  TEXT NOT NULL,
    PRIMARY KEY (provider, account_key)
) WITHOUT ROWID;

-- One row per account (§4.1): its provider id and its label (HBR8).
CREATE TABLE IF NOT EXISTS chat_accounts (
    provider             TEXT NOT NULL,
    account_key          TEXT NOT NULL,  -- 'id:<provider account id>', or 'archived:<n>' (§4.1.4)
    provider_account_id  TEXT,           -- the id as validated (§4.1.2); NULL only for an archive account
    email                TEXT,           -- the label (§4.1.3), lowercased; NULL when none was reported
    email_reported_at    TEXT,           -- canonical UTC (§4.5) of the sweep that last reported it
    first_seen_at        TEXT NOT NULL,  -- canonical UTC of the first sweep (or the migration) that recorded it
    archived_at          TEXT,           -- set only by the migration; an archive account is never swept
    PRIMARY KEY (provider, account_key),
    CHECK ((archived_at IS NULL AND provider_account_id IS NOT NULL AND account_key = 'id:' || provider_account_id)
        OR (archived_at IS NOT NULL AND provider_account_id IS NULL AND account_key GLOB 'archived:[1-9]*'))
) WITHOUT ROWID;

-- Session ids retired by the duplicate merge (§6.3), so a reference to an
-- old id (a bookmark) still resolves.
CREATE TABLE IF NOT EXISTS chat_session_aliases (
    old_session_id             TEXT PRIMARY KEY NOT NULL,
    session_id                 TEXT NOT NULL,
    merged_at                  TEXT NOT NULL
) WITHOUT ROWID;
```

Titles are content, so the envelope's title is sealed like
`encrypted_summary_blob` (§3.3 of the domain spec), under its own AAD role
(`AH/chat-history/envelope/v1|<provider>|<account_key>|<id>`), and the raw
listing item is not stored (it adds nothing the read does not capture).
The key cannot be a session's DEK (`conversation_dek(session_id)`), because
a listed conversation may have no session yet; it is derived the same way
from the store's payload key with the envelope's identity
(`<provider>|<account_key>|<id>`) as the HKDF info. No product code changes a row's
`account_key` (HBR8 removes the adoption of §6.2 and the re-key of HBR7
phase 2); the one-time migration sets the envelope to NULL where it
changes the key, and the next listing writes it again.
Only routing data and timestamps are plaintext, as they already are in
`chat_sessions`. `account_key` and `chat_accounts.provider_account_id`
carry the provider's account id, and `chat_accounts.email` the label that
`chat_sessions.account_email` already holds in plaintext. The ids are not
credentials, but they identify the person at the provider. Once the
database is page-encrypted (SDS2/SDS3) those are protected too.

**Columns of HBR8.** `chat_sessions` gains `account_key TEXT`, the
account of a chat session of the four backfill providers (§4.4 invariant
1), with a non-unique index, exactly `CREATE INDEX IF NOT EXISTS
idx_chat_sessions_account_conv ON chat_sessions (provider, account_key,
provider_conversation_id)`, which the one-time migration creates with
the same columns. The unique index
`idx_chat_sessions_provider_conv` on `(provider, profile_name,
provider_conversation_id)` is removed: the profile is an attribute, and
uniqueness is the sync row's key (§6.4). Sessions of other providers
(coding sessions, whose conversation id is derived from their session
id) keep their upsert rule (the same session id, or the same provider,
profile and conversation id); the index no longer enforces the second. `chat_backfill_cursors` gains
`last_account_key` in place of `last_account_email` (§7.1).
`chat_sync_accounts.provider_user_id` and the table `chat_account_rekeys`
are removed. The new columns are appended by `ALTER TABLE … ADD COLUMN`
guards, as HBR3 and HBR7 added theirs, so a new store and a migrated one
have the same column order (§6.1).

**Throttle state.** HBR3 keeps the throttle window per (provider, profile)
in `chat_backfill_cursors` (`throttled_until`, `last_outcome`,
`deferred_count`, through `get_backfill_sweep_state` and
`record_backfill_sweep_outcome`; §6.6 "What is stored"). The provider
throttles the account, so two profiles of one account would each run into
the same limit. HBR6 keeps the window per account, in
`chat_sync_account_throttle`, with the same columns and meanings
(`deferred_count`: the conversations the sweep left unread because it
stopped):

- Before a sweep starts, the CLI checks the profile's own window (the
  HBR3 columns) and the window of the profile's `last_account_key`
  (§7.1). If either is open, the sweep is not started and reports
  `throttled`. A profile signed in to another account since its last
  sweep may therefore wait for the old account's window;
  `--ignore-throttle` sweeps anyway.
- Once the host has reported the sweep's id (§4.1.1), the CLI checks that
  account's window before it records anything, and stops before any
  further request when it is open.
- A throttle stop writes the account's window and the profile's HBR3
  columns, which the pre-start check reads. `--ignore-throttle` overrides
  both.

The cursor columns
`high_watermark_conv_id`, `oldest_backfilled_conv_id`, `backfill_complete`
and `total_synced_conversations` are no longer written (the
`BackfillSyncPlanner` call after each chunk goes away). They stay in the
table, and `BackfillCursor`, `list_backfill_cursors` and the REST
`cursors` response still read them. HBR8 removes their only display, the
"legacy cursors" of `status` (§7.1): their values exist only in stores
written before HBR6.

### 4.3 Body states

| `body_state` | Meaning                                                                                       | Leaves it when                                                                                                                           |
| ------------ | --------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| `discovered` | Listed; no messages read yet                                                                  | a read succeeds (`fetched` / `empty`) or fails (`failed`)                                                                                |
| `fetched`    | Body stored from the provider's endpoint, read at `fetched_remote_updated_at`                 | a listing reports a newer `remote_updated_at` (`stale`)                                                                                  |
| `stale`      | A body is stored, but it is older than the provider's latest, or it was scraped from the page | a read succeeds (`fetched` / `empty`) or fails (`failed`; the old body is kept)                                                          |
| `empty`      | Read succeeded with zero turns at `fetched_remote_updated_at`                                 | a listing reports a newer `remote_updated_at` (`stale`)                                                                                  |
| `failed`     | Last read failed; see `attempts`, `last_error_*`, `next_attempt_at`                           | a retry succeeds, or it is parked (`unreadable`)                                                                                         |
| `unreadable` | Failed with a final status `max_attempts` times                                               | a listing reports a newer `remote_updated_at` than at the last attempt (`stale` with a body, else `discovered`), or `--retry-unreadable` |

"Newer" always compares canonical timestamps (§4.5), strictly.

`gone_at` is orthogonal to `body_state`: a conversation deleted at the
provider keeps whatever body it had. If it is listed again, `gone_at` is
cleared.

A `failed` or `unreadable` row that had a body keeps that body and its
`fetched_remote_updated_at`, so search and the history view still show
the last good copy. `session_id` links to the `chat_sessions` row that
holds the body; that row's content and encryption are unchanged.

**A body read only from the page** (no source capture) is `stale`: it is a
body, but the endpoint read must replace it (§6.6 of the domain spec,
"Page-scraped fallback is `partial`"). When the endpoint answered but gave
nothing usable and the page was read instead (Gemini's `hNvQHb` yielding no
turns), the read also counts as a failed attempt with `last_error_kind =
'page-only'`, so such a conversation is retried on the backoff of §5.5 and
parked as `unreadable` after `max_attempts`, instead of being re-read on
every run as today (§6.6 "Known limitations").

### 4.4 Invariants

1. Every `chat_sessions` row of kind `chat` whose provider is one of the
   four backfill providers and that has a `provider_conversation_id` is
   linked by exactly one `chat_sync_conversations` row, and no two such
   rows exist for one `(provider, account, conversation id)` (§6.3, §6.4).
   HBR8: every such row carries an `account_key`, equal to its
   sync row's, and the account has a `chat_accounts` row. `upsert_session`
   refuses a chat session of these providers without an account key. No
   writer of `ah ask` sessions exists outside tests today; one that is
   added supplies the key of the signed-in page it drives, as the backfill
   does (§4.1.1).
2. `body_state in (fetched, empty)` ⇒ the linked `chat_sessions` row, if
   any, has a source capture. A page-scraped body is never `fetched`.
3. `fetched_remote_updated_at` is only ever set to the
   `remote_updated_at` that was stored **before** the read was sent, never
   to the time of the read or to the time the detail response reports, so
   a change made during the read is seen by the next listing.
4. A row's state change is committed in the same transaction as the body
   write it describes. Today `upsert_session` is not one transaction: the
   `chat_sessions` upsert commits on its own, `store_source_capture` writes
   the source capture in a second statement, and the blind-index refresh is
   a third, separate transaction (`crates/ah-local-db/src/chat_history.rs`,
   `upsert_session`). A crash between them leaves a row without its
   capture, which reads as page-scraped. HBR6 runs the session upsert, the
   source capture, the blind-index refresh and the sync-row update in one
   transaction.
5. `gone_at` is set only by a complete listing of that account context
   (§5.4).
6. The watermark of an account context moves only after a listing of it
   ended cleanly (§5.2).

### 4.5 Times

Provider times arrive as epoch seconds with a fraction (ChatGPT), RFC 3339
strings with microseconds (Claude), RFC 3339 strings (Grok) and
`[seconds, nanos]` pairs (Gemini `MaZiqc`). Every remote time is stored in
the store's canonical form, `YYYY-MM-DDTHH:MM:SS.mmmZ`
(`format_chat_timestamp`), and every comparison is between canonical
values, so a precision difference never reads as a change. Two times equal
after truncation to milliseconds are equal.

## 5. Algorithms

A run of `ah chat-history backfill` for one (provider, profile) has two
phases, as a mail client has: **envelope sync**, then **body fetch**. Both
are paced and throttle-stopped exactly as in §6.6.

**One host per sweep.** Today each 50-conversation chunk starts a new
automation host with one `backfillThreads` request
(`cloud_coding::backfill_threads` per chunk). HBR6 sends every request of a
sweep (listing pages and reads) to **one** host session, and the
host keeps one paced queue (`PacedQueue`) per session, so the spacing and
the "a 429 was seen" state carry across requests (§6.6 "Pacing"). If the
host dies, the CLI starts a new one and continues from the store; the new
host's queue starts with `throttledEarlier` from the sweep, as now.

### 5.1 Envelope sync

The CLI requests the listing one page per request
(`listConversationEnvelopes`, §5.7) and **commits each page before
requesting the next**, so a throttle stop or a kill during the listing
keeps what it saw. For each page, in order, in one transaction:

1. Compare every item with the stored row **before** writing anything, and
   keep the result for step 4: whether the id was known, and whether its
   stored `remote_updated_at` and `remote_archived` equal the listed ones.
   (Compared after the upsert, every item would match.)
2. Upsert every item's envelope. A new id becomes `discovered`. An item
   whose `remote_updated_at` is newer than its `fetched_remote_updated_at`
   becomes `stale` if it was `fetched` or `empty`, and is revived from
   `unreadable` (§4.3). Upsert its `chat_sync_listings` row for this
   profile and context. Clear `gone_at`.
3. Check the page (§5.3). An order violation sets `listing_trusted = 0` for
   the account context; an order violation or a shift turns this listing
   into one that runs to the end.
4. Decide whether to stop (§5.2), from the comparison of step 1.

A listing per account context of ChatGPT is two listings, the default one
and the archived one (`is_archived=true`); everything in this section
applies to each, and each has its own watermark (`watermark`,
`archived_watermark`). The two together are one complete listing (§5.4).

### 5.2 The early stop and the watermark

The account context's **watermark** `W` is set by the last listing of
that context that **ended cleanly**: it reached the end (§5.4), or it
stopped early by this rule, with no order violation and no shift (§5.3).
`W` is the **smaller** of two times:

- the newest `remote_updated_at` on that listing's **first page**, and
- the local time at which that listing sent its first request.

A listing that was throttled, timed out, killed, shifted or violated the
order does not move `W`. The second term only ever lowers `W`, which only
ever makes the listing go further; it guards against an item whose
provider time lies in the future (a provider bug, or a time the user's
client supplied), which would otherwise hold `W` above every later change.

An incremental listing stops after the first page on which **both** hold:

- every item was already known with the same `remote_updated_at` and
  `remote_archived` as stored (step 1 of §5.1), and
- the **oldest** item on the page has `remote_updated_at` strictly older
  than `W − δ`, where `δ` is ten minutes.

`δ` absorbs skew between the provider's own servers: two conversations'
update times are stamped by different machines, so a conversation changed
just after the listing that set `W` read its first page can carry a time a
few seconds below `W`. Ten minutes is far above the skew of servers kept in
sync by NTP and costs at most the pages that ten minutes of the user's
activity fill.

The argument. Let `L` be the listing that set `W`, `t₀` the provider time
at which `L` read its first page, and `s` the largest skew between the
provider's servers. Every change made after `t₀` (a new turn, an edit, a
new conversation) gives that conversation an update time later than
`t₀ − s`. `W` is at most the newest time on `L`'s first page, which is at
most `t₀ + s`, so with `δ > 2s`, `W − δ < t₀ − s`: every conversation
changed since `L` read its first page has an update time above `W − δ`.
In a listing sorted newest first, every such conversation precedes any
item older than `W − δ`. The stop page holds an item older than `W − δ`,
so every conversation changed since then is on that page or an earlier
one of this listing, and was stored by it. An item on a later page has
not changed since before `t₀`. If `L` listed it, `L` stored its current
state. If it lies below `L`'s own stop page, the same argument applies to
`L` and the listing that set `L`'s watermark, and so on back to a listing
that ran to the end. A conversation changed during this listing, after
the listing read the page it would now be on, moves to the front; its
update time is above this listing's own `W − δ`, so the next listing
sees it.

The first condition (the stop page is fully known and unchanged) is not
needed by the argument; it is kept as a cross-check, so that a stop is never
taken on a page that shows the provider's state differs from the store's.
It costs at most one extra page.

Why the watermark, and not "the first fully matching page" alone: a page
can match fully because an **interrupted** listing stored it. Example: a
complete listing at time S; then 150 conversations change; the next run
stores page 1 (100 of them) and is throttled; the run after it finds page
1 unchanged. Without `W` it would stop there and miss the 50 changed
conversations on page 2. With `W` = the first-page maximum of the listing
at S, page 1's oldest item is newer than `W`, so the listing goes on.
(The run that was throttled did not move `W`: it did not end cleanly.)

Ties: the comparison is strict, so an item whose time equals `W − δ` never
allows a stop. The order check (§5.3) allows equal times, and a provider
may return items with equal times in a different order on each request;
§5.3 says what that can still cost.

The early stop is not used, and the listing runs to the end, when any of
these holds:

- `W` is NULL (the account context never ended a listing cleanly), or
  `listing_trusted = 0`;
- a complete listing is due: the last one is older than
  `[ask] backfill-full-listing-interval-days` (default 7), or the user
  passed `--full-listing`;
- the provider's listing has no early stop (§5.6: Claude, Gemini);
- the listing came from the page (§6.6 "Page-scraped fallback"): it is
  never trusted for an early stop, never complete, and never moves `W`.

**Archiving and moves.** The archived listing (ChatGPT) runs by the same
rule. If archiving does not change `update_time` (§10, question 1), an
archived conversation leaves the default listing without moving to the
front of the archived one, and the early stop may leave `remote_archived`
out of date until the next complete listing. That costs no body: archiving
does not change the messages, and a later turn changes the update time. A
conversation that leaves every listing the host runs (for example moved
into a ChatGPT project, if project conversations are not in
`/backend-api/conversations`; §10, question 2) becomes `gone` at the next
complete listing and is no longer read; its local copy stays.

### 5.3 Trusting the order

The early stop relies on the listing being sorted newest-updated first by
the same `remote_updated_at` it reports. The CLI checks every page of a
listing that uses the early stop: each item's `remote_updated_at` must be
no newer than the previous item's, across page boundaries too. Equal times
are allowed. Mail has `HIGHESTMODSEQ`; here the order is the only
guarantee, so it is checked on every page and never assumed.

**Offset pagination shifts.** ChatGPT pages by `offset`. A conversation
that moves to the front during the listing pushes every later item down
one place, so an item is listed twice, which the upsert absorbs. A
conversation that leaves the listing during it (deleted, archived) pulls
every later item up one place, so an item at a page boundary is skipped.
To detect this, each ChatGPT page after the first is requested from
`n − 1`, where `n` is the offset just past the previous page (its offset
plus its length), so it overlaps the previous page by one item, `X` (that
page's last item):

- `X` is on the new page: nothing was skipped at this boundary. Items before
  `X` on the new page were pushed down by a conversation that moved to the
  front; they were already listed, and the upsert absorbs them.
- `X` is not on the new page: the listing has **shifted** (an item above the
  boundary left the listing, or `X` itself moved or left). An unlisted item
  may have moved above the boundary.

A shifted listing goes on to the end, does not move `W`, marks nothing gone
and is not complete (§5.4), and leaves `listing_trusted` as it was (a shift
is the user's activity, not the provider's order). Requiring `X` to be the
new page's **first** item instead would treat every conversation the user
continues during a listing as a shift, and make the listing run to the end
whenever the user is chatting while the backfill runs. Token pagination
(Grok) is assumed stable; the order check still applies.

**Where a change can still be missed.**

- An item updated while the listing is being read moves to the front and
  may be missed by this listing; its time is above this listing's `W − δ`,
  so the next listing sees it.
- A conversation skipped by an undetected shift in a listing that ended
  cleanly is missed until the next complete listing (at most
  `backfill-full-listing-interval-days`). One case is known: items with
  **equal** update times that the provider returns in a different order on
  two requests can swap across a page boundary while `X` stays on the new
  page, so one of them is listed by neither page. ChatGPT reports update
  times with sub-second precision, so equal times are expected to be rare.
  A complete listing that skips an item this way marks it gone; the next
  listing that names it clears `gone_at` (§4.3), and its body is read then
  if it changed.

### 5.4 Complete listings and deletions

A listing is **complete** when it reached the end of the account
context's index without a throttle stop, a time-budget stop, a shift
(§5.3) or a page listing:

| Provider | The end                                                                                                                                                                                                                                                                               |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| ChatGPT  | Both the default and the archived listing reached `offset >= total` (when `total` is given) or an empty page. A short page alone is not the end (the page size is the server's). Hitting the host's offset cap (5000 today) is not the end: the scan generation resumes there (below) |
| Claude   | Every organization's `chat_conversations` request answered with a list                                                                                                                                                                                                                |
| Grok     | A page without `nextPageToken`. Hitting the host's page cap (25 today) is not the end: the scan generation resumes there (below)                                                                                                                                                      |
| Gemini   | `MaZiqc` answered and was followed to a page without a next token (or one that added nothing new). A sidebar-only listing is never complete                                                                                                                                           |

**A listing cut by the provider's cap.** A full listing that stops at the
provider's cap keeps its continuation (Grok's page token, ChatGPT's
offset) and its scan generation in `chat_sync_accounts`; the next run
lists the front as usual and then resumes the generation where it
stopped. The generation is complete only when it reaches a page that
ends the listing; until then no conversation is inferred deleted and `W`
does not move. A continuation the provider no longer accepts restarts
the generation from the front. The continuation is committed with each
page the generation lists, so a run that is killed, throttled or out of
time resumes from its last committed page. Resuming is sound because
conversations nobody touches keep their relative order: a conversation
that moved meanwhile moved to the front, which every run lists, and a
ChatGPT resumption checks the one-item overlap of §5.3 like any other
page, a shift there restarting the generation from the front. A
generation's complete listing is the union of its runs: it started when
its first run started, and it listed what any of its runs listed, which
is what the rules below read as "this listing".

While a generation is open, a run's front listing stops by the early-stop
rule of §5.2 with the earlier of `W` and the generation's start time `G`
standing for `W` (`G` alone when `W` is NULL), whatever the due complete
listing would otherwise require: by the argument of §5.2, every conversation changed
since `G` is above the stop page, and every other one keeps its place
behind the continuation. The run then resumes the generation, which
gets the provider's cap of its own.
☐ Not implemented: [a capped full listing restarts from the front every run](../issues/2026-12-04-a-full-listing-cut-by-the-providers-cap-restarts-from-the-front-so-the-tail-is-never-listed.org).

Only a complete listing:

- sets `last_listing_completed_at` and `last_complete_listing_count`, and
  moves `W` if it had no violation;
- sets `gone_at` on every row of that `(provider, account_key)` that has a
  `chat_sync_listings` row for that account context, that this listing did
  not list, and for which every account context with a `chat_sync_listings`
  row for it has a complete listing that started after the row's
  `last_listed_at` there and did not list it. A row that another context
  still lists, or that a context with no such complete listing last listed,
  keeps `gone_at` NULL: absence from one context is not absence from the
  account. Rows of other contexts are not touched;
- marks nothing gone, and logs that it did not, when it listed fewer than
  half of the rows the context had not gone: a truncated or misread
  listing must not mark the archive gone;
- sets `listing_trusted = 1` again, when the order held throughout.

A shifted listing that reached the end is not complete: it sets none of
the above, so the next run's complete listing is still due.

**Claude, until its listing is confirmed uncapped.** A Claude listing is
one request per organization, and nothing in the code shows whether the
endpoint caps its answer (§10, question 4). A silent cap would make every
Claude listing look complete and mark everything beyond the cap gone (the
"fewer than half" guard catches only a large cut). Until the live check
answers question 4, a Claude listing marks nothing gone; it still sets the
other fields above. The live check of 2026-10-22 did not settle it (§10,
question 4). The Claude web app itself lists through
`chat_conversations_v2?limit=30&offset=0&archived=false&consistency=eventual`,
which answers `{data, has_more, search_incomplete}`; paging that endpoint
until `has_more` is false would make completeness structural instead of
resting on the absence of a cap.

**ChatGPT's `total` is not a count before the last page.** On real
accounts (live check 2026-10-22) every page but the last reports
`total = offset + n + 1` (one more than it has shown so far), and only the
last page reports the real count. The end test `offset + n >= total` is
therefore true only on the last page, which is what §5.4 needs; nothing
may use `total` as the account's size before the listing ended.

A conversation that stays gone is never deleted locally (§2). Reads are
not attempted for gone rows.

### 5.5 Body fetch

The work queue is computed from the store, never saved:

1. `discovered`, newest `remote_updated_at` first (NULLs last);
2. `stale`, newest first;
3. `failed` with `next_attempt_at` in the past, oldest `next_attempt_at`
   first.

Gone rows, and rows that this profile has never listed (no
`chat_sync_listings` row for it), are excluded. The run reads up to
`--limit` conversations (default 200, as today). The CLI sends **one
conversation per `fetchConversations` request**, in the sweep's one host
session, and **commits that read's result before it sends the next
request**. A kill or a host crash therefore loses at most the read in
flight, which stays in its earlier state and is read again by the next
run. (Batching reads into one request would save only a local round trip
per conversation, which is negligible beside the paced provider requests,
and would put every read of the batch at risk.) Each read:

- is sent under the context of the row's `chat_sync_listings` entry for
  this profile with the lowest `context_rank`, and on a 404 is retried once
  under each other context this profile listed it in (§6.6 "ChatGPT
  account context");
- on success writes the `chat_sessions` row **linked by the sync row**
  (§6.4), and sets `fetched` (or `empty` with zero turns),
  `fetched_remote_updated_at` (invariant 3), `fetched_at`,
  `fetched_turn_count`, `attempts = 0`, in one transaction. The
  transaction first checks that the row's `remote_updated_at` and its
  linked body are still the ones the read started from; when another read
  or an import changed either since, it writes nothing and the newer state
  stands. A page-scraped body sets `stale` instead (§4.3);
- on a final status (404 under every context, 403 without a preceding
  429, another 4xx, a body that does not parse, a Gemini read that only
  the page could answer) increments `attempts`, records the error and sets
  `next_attempt_at = now + min(30 days, 1 h × 4^(attempts−1))`. After
  `max_attempts` (5) it becomes `unreadable`;
- on a retryable status that ran out of attempts (5xx, status 0) records
  the error and sets `next_attempt_at = now + 15 min` without
  incrementing toward `unreadable`;
- on a throttle stop, leaves the row as it was. The throttle window is
  the account's (§4.2 "Throttle state") and is opened by §6.6's rules; the
  rows the stop left unread are the sweep's `deferredCount`.

The host must report every listed id it attempted: as a thread, as an
`empty` read (zero turns), or as a failure with its status and kind,
including bodies that did not parse. Today an empty or unparseable read is
returned as nothing at all (`finishThread`, and the `continue` on an
unparseable body in each provider).

`--force` adds every `fetched` and `empty` row to the queue as if it were
`stale`. `--retry-unreadable` adds `unreadable` rows. Neither overrides
the throttle window, and `--force` still never stores a page-scraped copy
over a captured one (§6.6).

### 5.6 Providers

What the host does today (`backfill.ts`, `adapters/gemini/`), and what
that means for the early stop. Rows marked "live check" are assumptions
the code does not establish; HBR6 confirms them on real accounts (§10).

| Provider | Listing request                                                                                                                                                | Pagination                                                                                                                                                                                                                                                                          | Order                                                                                                     | Update time                                             | Created time                                     | Archived                                                                  | Read                                                                                                                                                          | Early stop                                                                |
| -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------- | ------------------------------------------------------- | ------------------------------------------------ | ------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------- |
| ChatGPT  | `/backend-api/conversations?offset=&limit=100&order=updated` per account context (`ChatGPT-Account-Id`), then the same with `&is_archived=true`                | offset, one item back (§5.3); ends at an empty page, at `offset + n >= total`, or at a page holding only the overlap item; offset capped at 5000 per run, a capped full listing resuming in the next run (§5.4). `total` is the count only on the last page (live check 2026-10-22) | `update_time` descending, confirmed (live check 2026-10-22, §10 question 3)                               | `update_time` (epoch seconds)                           | `create_time`                                    | only by which listing returned it; the items carry no flag the host reads | `/backend-api/conversation/{id}` under the listing's context; one retry per other context on 404                                                              | yes, with the watermark (§5.2) and the shift check (§5.3)                 |
| Claude   | `/api/bootstrap` (email), `/api/organizations`, then `/api/organizations/{org}/chat_conversations` once per organization                                       | none: one request per organization returns the whole list; that it is not capped is **not** confirmed (§10, question 4)                                                                                                                                                             | not relied on                                                                                             | `updated_at`                                            | `created_at`                                     | none                                                                      | `…/chat_conversations/{id}?tree=True&rendering_mode=messages&render_all_tools=true`, then without the options if that fails                                   | no: every listing is complete and costs 2 + organizations requests        |
| Grok     | `/rest/app-chat/conversations?pageSize=100[&pageToken=]`                                                                                                       | `nextPageToken`; at most 60 a page (the server's; `pageSize=100` is not honoured, live check 2026-10-22); capped at 25 pages, so at most 1500 conversations a run, a capped full listing resuming in the next run (§5.4); **today also stopped at the chunk limit** (§1, item 8)    | `modifyTime` descending, confirmed (live check 2026-10-22, §10 question 3); `createTime` is not monotonic | `modifyTime`                                            | `createTime`                                     | none                                                                      | `…/{id}/response-node?includeThreads=true`, then `POST …/{id}/load-responses`; a read is complete only when both answer; no response nodes is an `empty` read | yes, with the watermark; no shift check (token paging)                    |
| Gemini   | the sidebar (scrolled, no times) merged with `MaZiqc` (`batchexecute`, 100 rows a page, filter `[0, null, 1]`); RPC-only rows are appended after the sidebar's | `MaZiqc` next-page token, at most 50 pages; **today also stopped at the chunk limit** (§1, item 8); the sidebar scroll is bounded                                                                                                                                                   | the merged list is the sidebar's order followed by RPC-only rows, so it is **not** sorted by time         | `MaZiqc` row index 5, when `MaZiqc` answered; else none | none in the listing (the read's oldest exchange) | none                                                                      | `hNvQHb` (`batchexecute`, paged), else the rendered page (no source capture); not retried or throttle-stopped by the paced queue, only spaced                 | no: every run lists in full; a listing without `MaZiqc` times uses §5.6.1 |

**Live checks (2026-10-22).** Read-only, on the executor's managed
profiles (labelled P1 to P6; no 429, nothing written to any provider):

- ChatGPT, two accounts (P1: 980 conversations in 10 pages; P3: 331 in 4):
  `update_time` is non-increasing across every page, with no ties and no
  pair out of order; the one-item overlap was always the next page's
  first item, so no shift; the archived listing was empty on both; each
  account has one context. `total` behaves as described in §5.4.
- ChatGPT projects: the sidebar endpoint
  `/backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=5&limit=20&owned_only=false`
  shows 3 projects with 2 conversations (P1) and 3 with 6 (P3); every one
  of them is in the main listing (with a `g-p-` `gizmo_id`).
- Grok (P1: 399 conversations): at most 60 a page with `pageSize=100`
  (7 pages; `pageSize=20` gives the same set in the same order);
  `modifyTime` non-increasing, no ties, none out of order; `createTime`
  is not monotonic (69 pairs out of order). The 6 workspaces hold 11
  conversations, all in the main listing.
- Claude: three profiles' stored sessions were rejected (`/api/organizations`
  answered 403 `account_session_invalid`). On the two that answered (3 and
  1 conversations), `chat_conversations` honours `limit`, paging with
  `limit=1&offset=n` gives the same set in the same order, and no paging
  header is sent. Too small to show a cap.

Removing the chunk-limit cut is part of HBR6: `listConversationEnvelopes`
lists without regard to how many conversations will be read.

#### 5.6.1 Conversations without an update time

When Gemini's `MaZiqc` does not answer, the listing has no times at all.
Before HBR8 the host synthesized approximate times from the sidebar order
for the removed `backfillThreads` path (`applySidebarRankTimes`,
`timestampSource: 'sidebar_rank'`); HBR8 removed that code and the CLI's
handling of `timestampSource`, which the sync path never sent. Such items
carry no time: `remote_updated_at` is NULL, and change
detection falls back to the body. A `fetched` or `empty` row whose
`remote_updated_at` is NULL is re-read when its `fetched_at` is older than
`[ask] backfill-unversioned-refresh-days` (default 30). The stored body is
replaced only if the new payload's `content_hash` differs; otherwise only
`fetched_at` moves.

### 5.7 RPC contract

A sweep sends the host two kinds of request instead of one
`backfillThreads` per 50-conversation chunk, all in one host session
(§5):

- `listConversationEnvelopes { provider, profilePath, context?, archived?,
pageCursor?, requestSpacingMs, throttledEarlier }` returns **one page**:
  `{ providerAccountId, accountEmail?, contexts, items: [{ id, title?, model?,
createdAt?, updatedAt?, archived, accountContext }], nextPageCursor?,
end, total?, listingSource, throttleStop? }`. `contexts` (first call only)
  is the ordered list of account contexts to list. `pageCursor` is opaque
  to the CLI (an offset with the one-item overlap of §5.3 at ChatGPT, a
  page token at Grok); `end` says the listing reached its end (§5.4).
  Claude and Gemini answer the whole listing as one page with `end` set.
  The CLI decides the early stop; the host sends no stored state.
  `providerAccountId` (HBR8; it replaces `providerUserId`) is
  the id of §4.1.2, present in every successful result of both requests;
  a host session that cannot establish it answers `-32007` instead
  (§4.1.1). `accountEmail` is the label the session reported, if any.
- `fetchConversations { provider, profilePath, items: [{ id, accountContext,
otherContexts }], requestSpacingMs, throttledEarlier }` returns
  `threads`, `empty: [{ id }]`, `failures: [{ id, status, kind, error?,
accountContext? }]`, `deferred`, `throttleStop` and `providerAccountId`, as `backfillThreads`
  does now, but lists nothing. `items` is a list so the wire can batch
  later, but the CLI sends one item per request (§5.5), and the host
  answers each request only after that item's read finished or failed.
  The host's paced queue (spacing, the "a 429 was seen" state) lives in the
  host session, not in a request, so sending one read per request changes
  no pacing.

HBR6 kept `backfillThreads` for one release for older CLIs. No sweep uses
it, and it carries no account id, so HBR8 removes it from the host and
the CLI unless the implementation finds another caller, which it then
names here. `provider` and `profilePath` are the names `backfillThreads`
used. A read the throttle stop refused is
reported in `deferred`, not in `failures`, since it leaves the row as it
was (§5.5); a thread carries the `accountContext` that read it; and the
ChatGPT cursor after a one-item page is `offset + 1`, so it cannot repeat.

## 6. Migration

### 6.1 Where the schema change goes

The chat-history tables are **not** part of `ah-local-db`'s numbered
migration set (`crates/ah-local-db/migrations/`, governed by
`docs/Database-Migrations.md`, the `migrations-append-only` pre-commit hook
and `tests/migration_policy.rs`; its latest version on 2026-10-21 is
`20261021000100_account_limits`). They are created in the same daemon
SQLite file by `EncryptedChatHistoryStore::ensure_schema`
(`crates/ah-local-db/src/chat_history.rs`) on every open: `CREATE TABLE IF
NOT EXISTS` statements, followed by idempotent `ALTER TABLE … ADD COLUMN`
guards whose "duplicate column" error is ignored. HBR3 added its three
`chat_backfill_cursors` columns that way. A numbered migration cannot carry
this change: those run before `ensure_schema`, when `chat_sessions` may not
exist yet, and every numbered migration needs a PostgreSQL twin while the
chat-history store is SQLite only.

HBR6 follows the store's own convention, with the numbered set's rules
applied by hand:

- **Additive only, for the stores the release itself wrote.** New tables
  and indexes are appended to `ensure_schema`'s statement list, and new
  columns are added by `ALTER TABLE … ADD COLUMN` guards. The
  `migrations-append-only` hook does not see this code, so the review
  checks it. HBR8 is the one exception, by operator decision (§4.1.4): it
  edits and removes statements that only the email key needed (the
  `provider_user_id` column, `chat_account_rekeys`, the
  `last_account_email` guard and the profile-keyed unique index of
  `chat_sessions`). A new store gets the HBR8 schema from `ensure_schema`
  directly; the operator's stores get it from the one-time migration,
  which drops what HBR8 no longer creates. Both must produce the same
  tables, columns (in order), indexes and constraints, which a test checks
  (§9).
- **Data steps are idempotent and run on every open.** The merge (§6.3)
  and the seeding (§6.2) run after the DDL, in one write transaction
  taken before the first read (`BEGIN IMMEDIATE`), so two processes opening
  the store at once (the CLI and the daemon) run them one after the other
  and the second finds nothing to do. Each starts
  from one grouped query over `chat_sessions` (duplicates; chat sessions
  without a sync row) and does nothing when it finds nothing, so a second
  open changes nothing and a crash before the commit leaves nothing half
  done. Running on every open, rather than once behind a marker, keeps
  invariant 1 checked on every open at the cost of two grouped queries.
- **Key-free.** Both steps read only plaintext columns
  (`provider`, `profile_name`, `account_key`, `provider_conversation_id`,
  `session_kind`, `origin_kind`, `updated_at`, whether
  `encrypted_source_blob` is NULL, `session_id`, `ahr_session_id`,
  `ahr_path`) and never decrypt or re-seal anything. `ensure_schema` runs
  inside `open_with_master_key`, after the key has been loaded, but the
  steps do not use it: their cost does not grow with the stored content,
  and they cannot fail on a payload that no longer decrypts.
  (`timestamp_source` is inside the sealed payload, so it cannot be used.)
- **No older release opens a store again.** There are no external users,
  so no release is written to share a store with an older one. HBR6
  allowed for it; HBR8 removes what served it (§4.1.4). The one-time
  migration requires that no older `ah` opens a store after it is
  converted.

### 6.2 Seeding sync rows from existing sessions

After the merge, every remaining `chat_sessions` row with `session_kind =
'chat'`, a provider among `chatgpt`, `claude`, `gemini`, `grok` and a
`provider_conversation_id` gets a sync row, unless one already links it:

- `account_key` is the session's `account_key` (HBR8). The
  conversation id is the stored one, bare for Gemini (§4.1). HBR6 and
  HBR7 seeded rows of an email key, or of the unknown key `''` for a
  session without an email, and the first listing that named the id
  adopted such a row into its account. HBR8 removes the unknown key and
  the adoption: every session has an account key (§4.4 invariant 1), and
  the operator's sessions without an email get theirs from the one-time
  migration (§4.1.4). A session without a sync row now arises only when
  a merge leaves one unlinked, and after the migration.
- A row with a source capture becomes `fetched` with
  `fetched_remote_updated_at` NULL ("not yet compared"). Its body was read
  at some unknown provider time. At the first listing that names it:
  - if the listed `remote_updated_at` is no newer than the session's
    plaintext `updated_at`, the listed time is adopted as
    `fetched_remote_updated_at` with no read. The session's `updated_at` is
    the latest of the provider's conversation time and its turn times when
    it was read (`resolve_session_times`), or the backfill time when the
    provider gave none, so a conversation not changed since is never newer.
    One residual: when `updated_at` is a local backfill time and the local
    clock ran ahead of the provider's by `Δ`, a change made within `Δ`
    after the capture is not newer than it, and the row is adopted without
    a read. It is read again at the conversation's next change, or by
    `--force`;
  - if it is newer, the row becomes `stale` and is read once. This is what
    finally re-reads conversations continued after capture (§1, item 2),
    at the cost of one read each; it never re-reads the whole account at
    once.
- A row without a source capture (page-scraped) becomes `stale`, so the
  endpoint read replaces it, as §6.6 intends.
- `chat_sync_listings` stays empty until the first listing; until a
  profile lists a row, that profile does not read it (§5.5).

### 6.3 Merging duplicate sessions

**Detection.** Candidate rows are the `chat_sessions` rows with
`session_kind = 'chat'`, a provider among the four backfill providers and a
`provider_conversation_id`. They are grouped by `provider`, account and
conversation id (Gemini: the bare form, §4.1), and each group of two or
more is merged into one row. Detection never parses `session_id`; the
profile-keyed ids of HBR6 only make such groups easy to see
(`chatgpt:profile-2:<id>` and `chatgpt:<email-named-profile>:<id>`).

The account is the session's `account_key` (HBR8; HBR6 and HBR7
compared `account_email`, with rules for rows without an email, which no
longer exist, §4.4 invariant 1). Sessions of one provider and one
conversation id under two or more account keys are never merged: they are
two accounts' rows. Such a conversation is counted in
`conflictingAccountGroups` and listed by `status --details` (§7.1). Since
the ids are unique per provider (§4.1), it is expected only for a
conversation a provider shows to two accounts, or for an archived account
whose person signed in again (§4.1.4).

The relation is between rows of one provider, one account and one
conversation id, so no rule merges two conversations or two accounts.

**The winner** of each merged set is chosen by these rules, in order,
which are total, so the result does not depend on row order:

1. a row with `origin_kind = 'agent_ask'` wins over a human row. This is
   the rule `upsert_session` already applies when a backfill meets an
   `ah ask` row (it keeps the stored origin; `chat_history.rs`,
   `upsert_session`). The origin is bound into the payload's AEAD
   associated data (`AH/chat-history/<role>/v2|<session_id>|<origin_kind>|…`, §3.1 of the domain spec,
   `build_session_aad`), so it cannot be moved to another row without the
   key, and an `ah ask` consultation is never reclassified (§5 of the
   domain spec). If a losing human row was newer or captured, the winner's
   sync row is `stale`, so the next read refreshes its body through
   `upsert_session`, which keeps the origin;
2. a row with a source capture wins over one without;
3. the newer `updated_at` wins;
4. on a tie, the smallest `session_id` (byte order) wins.

Rules 2 and 3 are the precedence of the HBR4 bundle import
(`import_decision`, `crates/ah-local-db/src/chat_history/bundle.rs`: a
captured row is kept over a page-scraped one, then the later `updated_at`
wins). Rule 1 has no counterpart there because a bundle never carries an
`agent_ask` row (`BundleEntry::validate` admits human chat sessions only), and rule 4 replaces the
import's "equal times keep the local row", which has no local side here.

**What happens to the losers**, in the same transaction:

- `chat_blind_index` rows of the loser are deleted (the table has no
  foreign key in the actual schema, so this is explicit). The winner's own
  index rows are untouched and cover the winner's body;
- every row of `chat_fts_snapshots` is deleted, when anything was merged:
  a snapshot is sealed and may list the loser's id. It is rebuilt by the
  next `save_fts_snapshot` (today only at the end of a backfill run;
  `issues/2026-10-21-chat-history-import-never-refreshes-the-fts-snapshot-so-status-reports-the-pre-import-count.org`).
  Only `ah chat-history status` reads the snapshot (`execute_status`), so
  until then it reports no snapshot;
- the winner's `ahr_session_id` and `ahr_path` (plaintext columns outside
  the AAD) are filled from a loser's when it has none (the same
  `COALESCE` the upsert uses), so an `ah ask` row's archive link is not
  lost;
- a sync row linking the loser is re-pointed to the winner (or dropped if
  the winner already has one);
- `(old_session_id = loser, session_id = winner)` goes into
  `chat_session_aliases`, and the loser's `chat_sessions` row is deleted.
  `get_session`, `show` and the REST session lookup resolve an alias to
  its target.

**Aliases stay one hop.** In the same transaction, every alias that
pointed to a loser is re-pointed to the winner, so no alias chain forms.
HBR6 also deleted an alias whose `old_session_id` named a row that existed
again, because an older binary could insert a merged-away id again. No
release writes a merged-away id: every write resolves an alias before it
inserts (§6.4). HBR8 drops that rule with the older binaries it served.

**What else holds a session id.** Checked 2026-10-21 in `ah-local-db`, the
REST server and the CLI: `chat_blind_index` and `chat_fts_snapshots` are
the only tables that reference a chat `session_id`. The history filters
(HSF, `crates/ah-rest-server/src/handlers/chat_history/filters.rs`,
`crates/ah-local-db/src/chat_history/structured.rs`) add no table and no
column; they filter on `chat_sessions` columns. Their facet cache
(`ChatModelFacetCache`) is a process-wide static of the REST server, so a
merge run by another process (the CLI) does not reset it; it stays correct
because its key is a fingerprint over every row's `session_id` and
model-relevant columns (`ModelFacetCacheKey`), so a deleted row changes the
key. Bundle export after the merge exports one row per conversation. The
merge reports the number of groups merged and rows removed, per provider,
on stderr and in `ah chat-history status --json` (`mergedDuplicates`,
`conflictingAccountGroups`), never ids.

**Idempotence.** After a merge, every (provider, account, conversation)
has one row. A second open finds no set to merge and changes nothing,
including the FTS snapshot, which is deleted only when something was
merged.

### 6.4 Writes that cannot create duplicates

After HBR6 a write resolves the row by the conversation's key, not by the
profile. Since HBR8, the key's account is the account id
(§4.1):

- the backfill writes a body into the session linked by the sync row of
  `(provider, account_key, id)`, whichever profile read it. Only a
  conversation with no linked session gets a new one. Its `session_id` is
  `<provider>:<account_key>:<id>` (HBR8; HBR6 and HBR7 wrote
  `<provider>:<profile>:<id>`, and stored ids keep their form, since ids
  are opaque and nothing parses them). A new id therefore cannot be held
  by another account's session: the account is part of it, and since
  neither a profile name (`PROFILE_NAME_PATTERN`) nor a conversation id
  contains `:`, it has one `:` more than any id of the older form. This is what lets a profile's later sweeps
  under another account read the same conversation ids as new rows
  (`issues/2026-10-23-gemini-and-grok-email-change-ends-every-sweep-store-error-on-the-first-read.org`,
  resolved by design);
- `upsert_session` and the bundle import's lookup (`import_decision`) first
  resolve an alias, then match a chat session of the same provider,
  account key and conversation id (bare for Gemini), ignoring the
  profile. So a bundle entry that carries a merged-away id or another
  profile updates the surviving row by the HBR4 rules instead of
  inserting a copy. The import then sets the sync row's
  `fetched_remote_updated_at` to NULL when it replaced the body, so the
  next listing compares again (§6.2);
- the account applies to every match, including a match by session id or
  alias: a row of another account key is never matched (the same profile
  name may hold different accounts on two devices);
- an entry or write that matches no row is inserted under its own
  `session_id`, so it cannot be inserted when a row of another account
  holds that `session_id` (the primary key): writing it would overwrite
  another account's conversation. The bundle import decides this in its
  planning step, before any write, and reports the entry as **skipped,
  account-conflict** in a dry run and in the real import alike; nothing is
  written for it, the stored row is unchanged, and the import goes on.
  `upsert_session` refuses such a write with an error, through the same
  check. With account-keyed ids it arises only for ids written before
  HBR8 on stores migrated with different maps, which the migration
  procedure rules out (one map for every device);
- a session the import or `upsert_session` inserts gets its sync row, and
  its account's `chat_accounts` row when there is none, in the same
  transaction, so invariant 1 holds between opens too;
- the uniqueness is the primary key of `chat_sync_conversations` plus its
  unique `session_id`. The unique index `(provider, profile_name,
provider_conversation_id)` of `chat_sessions` is removed (HBR8, §4.2): it
  made the profile part of a session's identity, and a second account
  read through the same profile could not be stored.

### 6.5 Re-attribution (dropped)

> **Status:** ❌ Dropped on 2026-10-23 by operator decision; nothing was
> implemented. The planned `ah chat-history reattribute` command is not
> part of the CLI and will not be added. See the review note of
> 2026-10-23 (spec revision).

The planned command was meant to cover two situations, which now have
separate remedies:

- **Conversations recorded under the wrong email by an older release**
  (the HBR6 defects that §4.1.1 names). Their repair is a one-time fix of
  a historical bug, so it does not belong in the CLI. Since 2026-10-25 it
  is part of the one-time account-key migration,
  [Chat-History-Account-Key-Migration.md](Chat-History-Account-Key-Migration.md)
  (its `repair` rules, decided by the checks D1 to D5), which replaces the
  attribution repair procedure written on 2026-10-23 and never run. The
  manager runs it with the operator. No release ships it, and it is
  retired once the operator's stores are migrated.
- **An account whose email changed** (§10, question 5). With the account
  keyed by the provider's id (§4.1, HBR8), an email change is a
  label update (§4.1.3) at every provider, and nothing moves. The automatic
  re-key that HBR7 phase 2 implemented for ChatGPT and Claude in its place
  is removed.

The store never decides on its own that a conversation belongs to another
account: a conversation's account is the id of the session that listed or
read it.

## 7. Reporting

`ah chat-history status` and its `--json` gain a per-(provider, account,
context) block computed from the store:

```json
{
  "provider": "chatgpt",
  "account": "id:user-Ex4mpleAcc0untId00000001",
  "accountEmail": "avery.example@example.test",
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

Text output shows the account as its label (§4.1.3), and the context as `default`, `account <n>` or
`workspace <n>`, as §6.6 logs them; context ids are not printed. Each
`backfill --json` sweep entry gains `listedCount`, `listingComplete`,
`earlyStop`, `newCount`, `staleCount` and `emptyCount`;
`skippedExistingCount` counts only rows that were `fetched` and unchanged,
and a conversation the sweep did not reach is `deferredCount`, never
skipped. That resolves the counting of
`issues/2026-10-20-backfill-counts-empty-conversations-as-skipped-existing.org`
and the "759 skipped-existing" miscount of
`issues/2026-10-20-chatgpt-backfill-reports-an-unanswered-session-endpoint-as-signed-out.org`;
that issue's main defect, a throttled session endpoint read as "no session
token", is not changed by HBR6.

The CLI spec (`specs/CLI/chat-history.md`) and `Configuration.md` gain
`--full-listing`, `--retry-unreadable`,
`[ask] backfill-full-listing-interval-days` and
`[ask] backfill-unversioned-refresh-days`.

### 7.1 What `status` reports, and from where

> **Status:** ✓ Implemented (HBR7, 2026-10-23). The output itself (wording, order, the example,
> `--details` and the JSON fields) is specified in
> [CLI/chat-history.md](CLI/chat-history.md) § "ah chat-history status".
> ✓ Implemented (HBR8, 2026-10-25): accounts are the `chat_accounts` rows
> keyed by provider id, profiles are attributed by `last_account_key`, and
> the parts that served email-keyed stores are removed (the confirmed and
> unconfirmed accounts, the re-keys, the legacy outcome mapping and the
> legacy cursor display), as marked below.

The HBR6 text output printed the store's tables more or less as stored.
On a real database (2026-10-22, release `07c2485f07`) that gave about a
hundred lines that never said whether history was syncing, and three of
its parts were misleading:

- **`(not listed)`.** `sync_status` joins `chat_sync_conversations` to
  `chat_sync_listings`; a row with no listing row has a NULL context and
  was printed as `(not listed)`, with `listed=<n>` beside it, since
  `listed` counts rows not gone. These are rows the seeding (§6.2) made
  from sessions stored before HBR6 (or by an import, §6.4) that no listing
  had named yet. Under HBR6 a row stayed so until a listing of its own
  account named its id: a row of key `''` was adopted by any account's
  listing, but a row under an email was named only by a listing of that
  email. Every row was `(not listed)` until the first HBR6 sweep of its
  account ended its listing, and a row recorded under an email no profile
  was signed in to, whether an account the user no longer used or a wrong
  attribution (§4.1.1), stayed so for good.
- **`complete=true failures=1`.** The cursor columns `backfill_complete`,
  `consecutive_failures` and `last_error` are written only by releases
  before HBR6 (§4.2 "Throttle state"; `record_backfill_sweep_success` and
  `record_backfill_failure` lost their callers in `0566dc8c6b`). An old
  sweep that reached the end of the listing set `backfill_complete`; a
  later old sweep that failed incremented `consecutive_failures` and set
  `last_error` without clearing it. Both values are frozen since, and the
  status printed them as the current state: a profile signed in again
  under HBR6 still showed its last pre-HBR6 error, repeated on every
  profile that had it.
- **Raw errors.** `last_error` holds the automation host's message,
  including its advice and the page URL, so one cause was printed once per
  profile.

The redesigned status reads only current state:

**Per-profile outcome.** `chat_backfill_cursors` gains six columns, added
like HBR3's (§6.1: an `ALTER TABLE … ADD COLUMN` guard in
`ensure_schema`):

| Column              | Meaning                                                                                                         |
| ------------------- | --------------------------------------------------------------------------------------------------------------- |
| `last_outcome_at`   | When the newest sweep that ran ended (RFC 3339)                                                                 |
| `last_reason`       | Its reason (Encrypted-Chat-History-Database.md §6.5 "Reasons"); NULL for `ok`                                   |
| `last_timeout_secs` | The limit a `browser-unreachable` or `timed-out` sweep ran under                                                |
| `last_error_detail` | The first line of the sweep's error, at most 300 characters, for `--details` only                               |
| `last_success_at`   | When the last sweep that ended `ok` or `partial` ended                                                          |
| `last_account_key`  | The account key of the newest sweep that obtained an id (§4.1.1). HBR8, in place of HBR7's `last_account_email` |

Every sweep that ran writes them, and so does a `no-cookies` sweep; a
sweep not started because a throttle window was open does not. They are
written by their own statement after the window rules of
Encrypted-Chat-History-Database.md §6.6 have decided whether
`throttled_until`, `last_outcome` and `deferred_count` are written, so a
sweep that ends `account-id-unavailable` or `account-changed` (§4.1.1),
which records no account or sync state, still records its outcome for the
profile. `last_account_key` is moved only by a sweep that obtained an id. A failure to
write them is a warning on stderr and does not change the sweep's
outcome: they report, they do not gate. HBR7 also read an outcome recorded
before these columns existed (no `last_outcome_at`) by a legacy mapping of
`last_outcome`. Such outcomes exist only in stores written before HBR7, so
HBR8 removes the mapping: a profile without `last_outcome_at` has no
recorded outcome, and forms no group.

Once `last_outcome_at` is set, a profile's outcome for `status` is the one
its `last_reason` implies (the Outcome column of the "Reasons" table; NULL
is `ok`), whatever `last_outcome` holds: `last_outcome` stays the window
state of §6.6, which a `no-cookies` sweep, a sweep that records nothing
for the window (`--ignore-throttle` with an unreadable previous state) and
a sweep whose state write failed leave unchanged. Each reason names one
outcome, so the two cannot disagree in what `status` prints.

**Profile attribution.** A profile belongs to the account of its
`last_account_key`, else to no known account. Its label is that account's
label (§4.1.3); a profile of no known account is labelled with its
`providerEmails.<provider>` in `metadata.json` on this device, when it
records one, which attributes it to nothing. Its browser is
`sourceBrowserProfile` of the same file. A profile whose last outcome is
`no-cookies` is not counted among any account's profiles.

**Accounts.** The accounts of a provider are its `chat_accounts` rows
(HBR8). Each was recorded by a sweep that obtained its id from
the provider, or by the one-time migration, so there is nothing left to
confirm: HBR7's "confirmed" accounts, and the `unconfirmed-account`
attention entry for an email no backfill had confirmed, served the email
key and are removed. An **archive account** (§4.1.4) is listed as
archived, with its stored conversations, no profiles and no state counts
other than its rows, and is never an attention entry. Two accounts of one
provider with the same label are told apart by their ids (§4.1.3).

**State counts** are per (provider, account), over all its contexts, each
conversation counted once even when two contexts listed it
(`sync_status` dedups only within one context, so its blocks can count a
conversation twice). A row no
listing has named is counted as "not yet confirmed by a listing" and not
in its body state, so the counts partition the account's rows that are not
gone. The JSON `syncState` blocks are unchanged.

**Conversations under two accounts.** `status --details` lists the
conversations the detection of §6.3 finds under two or more account keys,
from the same key-free query over plaintext columns, so the count printed
and the list agree; `conflictingAccountGroups` is their number. They are
not an attention entry: no product action applies to them (§6.3 names
when they arise). HBR7 reported conversations under two emails as needing
attention, because under the email key they came from wrong attributions
or email changes; the migration repairs the first, and the id key makes
the second a label update.

**Last sync.** An account's last sync is the newest `last_success_at`
of its profiles, else the newest `fetched_at` of its sync rows.

**Re-keys** (removed, HBR8). HBR7 phase 2 listed the rows of
`chat_account_rekeys` in detail section 8 and as `accountRekeys`. There
are no re-keys any more (§4.1.2), so both go with the table.

**Legacy cursor columns** (removed from `status`, HBR8). HBR7 printed the
pre-HBR6 cursor columns in the detail view, under a heading that said they
were frozen, and kept them in `backfillCursors`. Their values exist only
in stores written before HBR6, so the detail section and the JSON field
are removed; the columns stay in the table (§4.2).

## 8. Failure Analysis

| Event                                | Effect                                                                                                                                                                          |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Killed during the listing            | Pages committed so far are kept; `W` does not move. The next run lists from the front and stops only at a page that matches and reaches below `W − δ` (§5.2)                    |
| Full listing stopped at the cap      | The continuation and the scan generation are kept; the next run lists the front, then resumes the generation; nothing is marked gone and `W` does not move until it ends (§5.4) |
| Throttled during the listing         | As killed; the account's throttle window delays the next run of every profile of the account (§4.2)                                                                             |
| Killed between two reads             | Every completed read is committed with its state (one read per request, §5.5; invariant 4); the in-flight one stays in its old state                                            |
| Conversation changes during its read | `fetched_remote_updated_at` is the pre-read time (invariant 3); the next listing sees a newer time and marks it `stale`                                                         |
| Provider reorders the listing        | The order check fails, the listing runs to the end, `listing_trusted = 0` until a complete listing holds its order                                                              |
| Listing shifts under offset paging   | Detected by the one-item overlap (§5.3); the listing runs to the end, is not complete, does not move `W` and marks nothing gone                                                 |
| Account removed from a profile       | The profile's sweeps resolve another account (or none), so they never queue the old account's rows; another profile with the account still reads them                           |
| Two profiles list the same account   | One row per conversation (same `account_key`); reads go through either profile; a throttle seen through one profile stops the other's sweeps too                                |
| Two accounts share a profile name    | Different `account_key`s; no row, listing or completeness state is shared                                                                                                       |
| No valid account id (HBR8)           | The sweep is `error` (`account-id-unavailable`) and writes nothing but the profile's outcome (§4.1.1)                                                                           |
| Account changes during a sweep       | The result with the other id is not recorded; the sweep is `error` (`account-changed`); what it committed before stays (§4.1.1)                                                 |
| Email changes at the provider        | The label is updated in the first page's transaction; nothing else moves (§4.1.3)                                                                                               |
| Two accounts share one email         | Two account keys, two `status` entries told apart by their ids (§4.1.3)                                                                                                         |
| Profile signed in to another account | Its next sweep keys the other account; the old account's rows stay, and another profile signed in to it still reads them; new rows get account-keyed ids (§6.4)                 |
| Store write fails                    | The sweep is `error` and stops, as in the domain spec §6.5; the row keeps its earlier state                                                                                     |

## 9. Tests

Run against the real SQLite store. The providers are played by fixtures,
the only mocks, because the real providers cannot be driven into these
states on demand. **The fixtures do not exist in this form yet, and
building them is part of HBR6:**

- the CLI end-to-end tests (`crates/ah-cli/tests/chat_history_backfill_outcomes_e2e.rs`)
  replace the automation host with a scripted `/bin/sh` stand-in that
  answers one canned `backfillThreads` per host start and serves no
  listing. It must become a stand-in that speaks
  `listConversationEnvelopes` and `fetchConversations` in one session,
  pages a scripted, mutable listing, and logs every request;
- the Electron tests have a local `chatgpt.com` server
  (`adapters/__tests__/chat-history-paced-reads.test.ts`) that ignores
  `offset`/`limit`, does not sort and answers the archived listing empty. It
  must page by offset, sort by `update_time`, serve an archived listing and
  empty conversations, and let a test change items between and during
  listings. Claude, Grok and Gemini need listing fixtures of the same kind.

CLI end-to-end tests (real `ah`, real store, scripted host):

1. A first run lists everything; a second run with no changes sends
   exactly one listing page per listing (ChatGPT: default and archived per
   context) and no reads.
2. A run throttled after 300 of 1000 reads, then resumed, reads the other
   700 and sends no listing page beyond the early-stop page.
3. A run throttled **during** the listing after page 1, then resumed with
   page 1 unchanged, lists on past page 1 and reads the changed
   conversations of page 2 (the interrupted-listing case of §5.2).
4. A conversation updated at the provider becomes `stale` and is read
   once; its search results show the new turns.
5. An empty conversation is read once and never again until its update
   time changes; it is counted in `emptyCount`, not `skippedExistingCount`.
6. A conversation that answers 404 everywhere is retried on the backoff
   schedule and becomes `unreadable` after five attempts; a newer update
   time revives it. A body that does not parse is a `parse` failure.
7. A deleted conversation is marked gone only by a complete listing, and
   its local copy stays searchable; an incremental listing and a page
   listing mark nothing gone.
8. A listing whose page order is broken is completed and marks the
   context untrusted; the next complete, ordered listing trusts it again.
9. A process killed between two reads (the test kills the CLI after the
   host answered one `fetchConversations` request and before the next)
   loses no completed read and, on the next run, repeats no listing page
   beyond the early-stop page and no completed read.
10. Removed (HBR8). It tested the seeding of a store written before HBR6,
    which no release reads any more (§4.1.4). The comparison of §6.2 for a
    row with `fetched_remote_updated_at` NULL is covered by tests 30 (an
    imported body) and 32 (the migrated rows).
11. A store holding one conversation under two profile-keyed sessions
    (`<provider>:profile-a:<id>`, `<provider>:profile-b:<id>`, one
    captured, one scraped) is merged on open into one row by the precedence
    of §6.3; its blind-index rows and FTS snapshot are cleaned, the alias
    resolves, a second open changes nothing, a later backfill by either
    profile and an import of a bundle carrying the losing id write the
    surviving row. Two rows of different account keys are not merged, and
    the conversation is counted in `conflictingAccountGroups` (HBR8: by
    account key; HBR6 compared emails, with an email-less third row).
12. Two profiles of two different accounts at one provider keep separate
    listings and completeness: a complete listing of one marks nothing of
    the other gone.
13. Removed (HBR8): no release is written to share a store with an older
    one (§6.1). Test 29 checks the schema instead.
14. Two profiles of one account: a throttle stop in a sweep through the
    first keeps a sweep through the second from starting until the
    account's window closes; `--ignore-throttle` sweeps anyway.
15. A conversation the user continues during a ChatGPT listing (it moves
    to the front between two pages) is not taken for a shift; a
    conversation deleted above the current page is, and that listing marks
    nothing gone and does not move `W`.

The fixtures' update times are spread over more than `δ` (§5.2), so that
an unchanged first page reaches below `W − δ`.

Electron tests (real host code in real Chromium against local provider
servers):

16. ChatGPT: pages by offset with the one-item overlap, and reports `end`
    only at `total` or an empty page, not at a short page.
17. Grok and Gemini: the listing is not cut at the read limit (more than
    100 and more than 50 conversations are listed).
18. Claude, Grok and Gemini report empty reads and unparseable bodies
    explicitly.

Tests 19 to 23 tested the automatic re-key of HBR7 phase 2 and are
removed with it (HBR8). Their numbers are not reused.

Tests of the account key (HBR8). Electron tests, real host code in real
Chromium against the local provider servers:

24. Each provider reports `providerAccountId` from the source of §4.1.2
    before its first listing page, and in every later result: ChatGPT
    from `/api/auth/session`, also when that JSON carries an `error`;
    Claude from `/api/bootstrap`; Gemini from `WIZ_global_data` without a
    request; Grok from one paced `/api/auth/session` GET, the only request
    it adds. The workspace id, the organization uuid, the token's `sub`,
    `account_user_id`, `sessionId` and `xUserId` are never reported as the
    id, whatever their shape.
25. Validation answers `-32007` with the failed check: a ChatGPT id of
    another shape; a Claude `account.uuid` that is not a UUID; a Gemini
    page with `S06Grb` missing, of the wrong shape, with `W3Yyqf` or
    `qDCSke` disagreeing or both absent, or with `oPEP7c` and the
    account control naming different emails; a Grok `userId` that is not
    a UUID or differs from the `x-userid` cookie.

CLI end-to-end tests (real `ah`, real store, scripted host):

26. A sweep whose host answers `-32007` ends `error`
    (`account-id-unavailable`) and records nothing but the profile's
    outcome: no `chat_accounts`, sync, listing or session row, and the
    profile's `metadata.json` is byte-identical. A host that dies and
    comes back reporting another id ends the sweep `account-changed`;
    the result with the other id is not recorded, and the pages committed
    before it stay under the first id.
27. The account key and the label: a first sweep creates the
    `chat_accounts` row (`id:<id>`, the label, `email_reported_at`), and
    every row it writes is keyed by `id:<id>`, with session ids
    `<provider>:<account_key>:<id>`. A later sweep reporting a new email
    updates the label, `email_reported_at` and every session's
    `account_email`, changes no key, sealed blob or session id, and
    `show` prints the new email. A sweep reporting no email keeps the
    label. Two accounts reporting one email are two accounts, and
    `status` tells them apart by their ids.
28. A profile signed in to a second account at the same provider lists
    the same conversation ids (as Gemini and Grok did on an email change,
    issues/2026-10-23-gemini-and-grok-email-change-ends-every-sweep-store-error-on-the-first-read.org):
    the sweep stores them under the second account as new rows with new
    session ids, ends `ok`, and leaves the first account's rows as they
    were.
29. Schema: a new store and a store migrated by the one-time procedure
    from an HBR7 store have the same tables, columns in the same order,
    indexes and constraints (`pragma_table_info`, `pragma_index_list`,
    `sqlite_master` without SQL comments and whitespace, since a
    dropped column rewrites the stored text); neither has
    `chat_account_rekeys`, `provider_user_id`, `last_account_email` or
    `idx_chat_sessions_provider_conv`.
30. A bundle carries the account key and label: a round trip between two
    devices of one vault preserves each session's `account_key`, label and
    archive state, creates the `chat_accounts` row the importing store
    lacks, and matches stored sessions by provider, account key and
    conversation id. An entry whose session id another account's session
    holds is `account-conflict`. A version-1 bundle is refused
    (`unsupported-version`), and nothing is written.
31. `status` and the reasons: an archive account is listed as archived
    and never in "Needs attention"; `account-id-unavailable` and
    `account-changed` form their groups; there is no kind for an email
    change, two emails or an unconfirmed account, no detail section for
    re-keys or legacy cursors, and the JSON has no `accountRekeys` or
    `backfillCursors`.
32. The one-time migration's rehearsal
    ([Chat-History-Account-Key-Migration.md](Chat-History-Account-Key-Migration.md)
    §11): its script, extracted verbatim, converts an invented store with
    the HBR7 phase 2 schema (an email-less copy, a `repair` rule narrowed
    by profile, two emails of one account, two archive accounts,
    session-less rows, a throttle and a re-key row). Its read-only commands
    leave the copy byte-identical, `apply` refuses a malformed map, a
    wrong `--expected`, an incomplete map and a second run, `verify`
    matches `check`'s plan, and the first open by the real `ah` merges the
    predicted copies and shows the predicted accounts in `status`. A
    `--full-listing` backfill through the scripted host reads only the rows
    the migration made `stale`, and seals the right email into the
    repaired sessions. The test is removed when the procedure is retired.

A capped full listing (§5.4), CLI end-to-end against the scripted host:

33. A full listing of an account one page larger than the provider's cap
    (Grok: 26 pages; ChatGPT: past offset 5000) lists the last
    conversation on the second run, which completes the generation; the
    first run marks nothing gone and does not move `W`. A conversation
    continued between the two runs is listed by the second run's front. A
    continuation the fixture refuses restarts the generation from the
    front. Control: an account within the cap completes in one run.

## 10. Open Questions

These need live accounts or an operator decision; HBR6 answers the first
four on real accounts and records the result here. The read-only live
check of 2026-10-22 (§5.6 "Live checks"; its scrubbed per-run results are
retained in `specs/evidence/chat-history-sync-state/hbr6-live-checks-2026-10-22/`)
answered questions 2 and 3; questions 1 and 4 are still open. The operator
decided question 5 on 2026-10-23 and questions 12 to 14 on 2026-12-08. The account-id decision of 2026-10-25
(§4.1) resolves questions 5, 6 and 8 to 11 by design, and raised questions
12 to 14.

1. **Does archiving change `update_time` at ChatGPT?** If not, archived
   flags are current only after a complete listing (§5.2); no body is
   affected.
   **Still open (2026-10-22):** answering it needs an archive action,
   which the read-only check did not take.
2. **Are conversations inside ChatGPT projects in
   `/backend-api/conversations`?** The host lists nothing else. If they are
   not, they are never backfilled today, and one moved into a project
   becomes `gone`. Listing projects would be a separate change.
   **Answered 2026-10-22: yes.** Every project conversation of two
   accounts is in the main listing; no listing change is needed.
3. **Is the ChatGPT listing order exactly `update_time`, and does Grok
   list by `modifyTime`?** The order check (§5.3) makes a wrong assumption
   safe but expensive: the listing then runs to the end every time.
   **Answered 2026-10-22: yes for both.** ChatGPT lists by `update_time`
   descending and Grok by `modifyTime` descending, with no ties and nothing
   out of order (§5.6 "Live checks"). Grok answers at most 60 a page.
4. **Which changes move the update time** at ChatGPT, Claude and Grok: a
   new turn (assumed everywhere), an edit or regeneration, a rename. A
   rename that moves it costs one read; this design accepts that rather
   than comparing titles. Claude's whole-listing request must also be
   confirmed not to cap its answer; until it is, Claude listings mark
   nothing gone (§5.4).
   **Still open (2026-10-22).** Not checked for ChatGPT and Grok (the
   check wrote nothing). For Claude, the accounts that answered were too
   small to show a cap and three stored sessions were rejected; the web
   app's `chat_conversations_v2` with `has_more` would settle it
   structurally (§5.4).
5. **Email changes.** An account whose email changes appears as a new
   `account_key`; with a provider user id stored, HBR6 detects it and
   stops the sweep (§4.1). Re-keying the old rows was left to an operator
   decision.
   **Decided 2026-10-23 (operator).** For ChatGPT and Claude, the store
   re-keys the account automatically by its provider user id when the
   match is unambiguous, and the sweep goes on (§4.1.2, implemented). An
   ambiguous match still stops the sweep. Gemini and Grok report no user
   id, so an email change there is a new account, and the old one keeps its
   conversations. There is no CLI command to move them (§6.5 was dropped).
   Question 10 asks the operator to confirm this.
   **Superseded 2026-10-25 (operator).** The account is keyed by the
   provider's id at every provider (§4.1), so an email change is a label
   update (§4.1.3) and nothing is re-keyed. The re-key of 2026-10-23 is
   removed (HBR8).
6. **Grok accounts without an email** in the login label cannot be swept
   (§4.1). If they exist, the fallback must be another provider-issued
   account identifier, not the profile name. **Still open (operator).**
   **Resolved 2026-10-25.** Grok's key is `session.userId` (§4.1.2), and
   the same response carries the email as the label. A Grok account
   without an email is swept, and labelled by its id (§4.1.3).
7. **Unreadable thresholds.** Five attempts with 1 h × 4ⁿ backoff (capped
   at 30 days) is a first guess, to be revised from the HBR5 failures, and
   so is the watermark margin `δ` of ten minutes (§5.2).
8. **Bundles across a re-key.** A device that only imports bundles never
   re-keys (§4.1.2 "Other devices"). An entry exported after the re-key
   carries the new email. Where the importing store still holds the old
   email's row, the entry is skipped as `account-conflict`, so the
   conversation's updates stop arriving there. An entry of another profile
   is inserted under the new email, which leaves a two-email group. One
   possible resolution: the bundle carries the exporting store's
   `chat_account_rekeys` rows, and the import applies a re-key of §4.1.2
   before its entries, under the same conditions, with the user id taken
   from the record. That changes the AHH1 entry set, and an older importer
   would reject it (`bad-entry`). **Open (operator)**, before the
   operator's first email change reaches the workstation.
   **Resolved 2026-10-25.** There is no re-key. A bundle entry carries
   the account key and label (Encrypted-Chat-History-Database.md, "Moving
   history between devices"), and the importer matches by the key. The
   bundle format changes, and older bundles are refused: there is no
   compatibility, since the operator's bundles are exported again after
   the migration (Chat-History-Account-Key-Migration.md §3 step 11).
9. **Ambiguous email changes.** With §6.5 dropped, a ChatGPT or Claude
   email change that §4.1.2 finds ambiguous (status kind 1) has no remedy
   in the product. Each ambiguous case comes from records written by
   older releases: an HBR6 fallback that recorded a user id under a wrong
   email, or two accounts under one email. The sweep keeps stopping, which
   is safe but never syncs the account. **Open (operator):** whether the
   one-time repair procedure should also cover these cases for the
   operator's stores, or whether they wait until they occur.
   **Resolved 2026-10-25.** No ambiguous email change exists without the
   email key. The operator's records of that kind are decided once, by the
   migration's map (Chat-History-Account-Key-Migration.md §6).
10. **Gemini and Grok email changes.** The decision of question 5 assumed
    that a Gemini or Grok sweep stops on an email change. It never did.
    `account-email-changed` needs a provider user id, which these two
    providers do not report (§4.1 table). For them a new email is a new
    account key, and the old account keeps its conversations with no
    remedy in the product (§4.1.2). **Open (operator):** confirm this, or
    name another provider-issued identifier for them to be re-keyed by.
    **Resolved 2026-10-25.** Both providers have a stable id (§4.1.2):
    Gemini `S06Grb`, Grok `session.userId`. The store error that a Gemini
    or Grok email change caused is resolved by design (§6.4).
11. **Where the repair procedure is named.** `status` names the procedure
    only in the closing line of `--details` section 5
    ([CLI/chat-history.md](CLI/chat-history.md) § "Detail view"). Kind
    2's default remedy line keeps pointing to `--details`, because the
    procedure is not a command and is retired after the operator's stores
    are repaired. **Open (operator):** whether the default line should
    name it instead.
    **Resolved 2026-10-25.** `status` names no procedure: kinds 1 to 3 and
    their detail lines are removed, and the product does not refer to the
    migration (§4.1.4).
12. **Claude and Gemini ids, on more than one account.** The live check of
    2026-10-25 had one signed-in Claude account and one signed-in Gemini
    account, so it could not show that two profiles of one account report
    one id, or that two accounts report two, for them; it also saw no
    Gemini page with a second Google account signed in. **Open
    (implementation):** HBR8 repeats the read-only probe on at least two
    accounts of each, and on a Gemini multi-login profile, before the
    operator's migration.
    **Decided 2026-12-08 (operator), relayed by session-search-mgr.** On
    the device that holds the store, the operator signs in two Claude
    accounts, two Gemini accounts and the Claude account at the `.dev`
    address (question 14). One profile holds both Google accounts, as its
    first and second account; the second is also signed in alone on
    another profile, which the probe reads (Chat-History-Account-Key-Migration.md
    §4 "Multi-login"). The operator also signs in again the ChatGPT account
    that holds most of the store's conversations. The probe then runs
    again, read-only.
    _Approved 2026-12-08 by ZK (§10 question 12: sign-ins for the repeat probe)._
13. **Accounts that cannot be resolved.** 8 of the operator's 12
    email-keyed accounts had no reachable session on 2026-10-25.
    **Decided 2026-12-08 (operator): archive them.** Each account that
    cannot be resolved goes to a frozen archive account `archived:<n>`
    (§4.1.4), under its email label, and can be re-keyed later
    (Chat-History-Account-Key-Migration.md §7).
    _Approved 2026-12-08 by ZK (§10 question 13: unresolvable accounts)._
14. **The ambiguous and wrong attributions in the operator's stores.** Two
    Grok profiles (P3 and P5 of the 2026-10-25 evidence) record a Grok
    email other than the account their sessions report now; a probe cannot
    tell an email change from a different account signed in later. The
    conversations recorded under an address on the operator's `.dev`
    domain are a candidate wrong attribution (HBR7 status kinds 2 and 3).
    **Open (operator, with the manager):** decide each case from the
    migration's checks D1 to D5 (Chat-History-Account-Key-Migration.md §5,
    §6) before its map is approved; the milestone records the decisions by
    class only.
    **Decided 2026-12-08 (operator), relayed by session-search-mgr:**
    - **P3.** The stored Grok email is the profile's own Google address,
      which HBR6's fallback copied into the Grok entry (D3). The
      conversations belong to the operator's work Grok account, the one the
      profile reports now (D4, D5). They are mapped `repair` to that
      account's id, and their sync rows are read once again.
    - **P5.** It stores no conversation, and it reports the same account as
      P3. It gets no map rule.
    - **The `.dev` attribution.** The operator holds a Claude account at
      that address. The profile signs in to it and is probed again: if the
      probe reports that address, its rule is `id:` (`own`); otherwise
      `repair` to the account it reports.
      _Approved 2026-12-08 by ZK (§10 question 14: P3, P5 and `.dev`)._
15. **How long a continuation lives.** A capped full listing resumes from
    Grok's page token or ChatGPT's offset in a later run (§5.4). Whether
    Grok accepts a page token hours or days after it was issued is not
    checked; if it does not, every resumption restarts the generation and
    the tail stays unreached. The live check: list one page of an account
    with more than 60 conversations, wait a day, and request the next page
    with the saved token.

## Review notes (2026-10-21)

Changes made in the spec review against the code at `219545cc63`:

- **Identity** (§4.1, §4.2): keyed by `(provider, account_key,
provider_conversation_id)` by operator decision, with the profile and the
  account context as attributes of the listing table. The account is the
  lowercased email, the one identifier available for every provider and on
  existing rows; provider user ids are recorded where available. Without
  an account in the scope, the `default` context of Gemini and Grok (and of
  ChatGPT) would have been shared by every account at that provider, and a
  complete listing of one account would have marked another account's
  conversations gone.
- **Early stop** (§5.2): the "first fully matching page" rule missed
  changes after an interrupted listing (a page stored by a throttled run
  matches the next run). Added the watermark, strict tie handling, and the
  example. Removed the early stop for Claude (one unpaginated request per
  organization) and Gemini (the merged sidebar and `MaZiqc` list is not in
  time order).
- **Offset shifts** (§5.3): added the one-item overlap for ChatGPT, and
  "a short page is not the end".
- **Completeness** (§5.4): defined per provider, including the host's
  offset and page caps, and both ChatGPT listings; added the "fewer than
  half" guard.
- **RPC** (§5, §5.7): per-page listing requests decided by the CLI in one
  host session, since "the host returns at the end" contradicted per-page
  commits, and the knownEnvelopes map is no longer needed; the fetch result
  reports empty and unparseable reads.
- **Provider table** (§5.6): corrected endpoints, pagination, order,
  times, archived handling and reads from `backfill.ts` and the Gemini
  adapter; recorded the chunk-limit cut of the Grok and Gemini listings
  (filed as an issue).
- **Migration** (§6): the chat tables are created by `ensure_schema`, not
  by the numbered migration set; the change follows that convention.
  `timestamp_source` is sealed, so the mapping now uses plaintext columns
  only and compares the first listed time with the session's `updated_at`
  instead of adopting it blindly. Page-scraped rows are `stale` (they have
  a body), matching invariant 2. Added the duplicate merge (§6.3) and the
  write-path rule that prevents new duplicates (§6.4), by operator
  decision.
- **Throttle state** (§4.2): stated which `chat_backfill_cursors` columns
  HBR3 keeps using and which are no longer written.
- **Defaults** (§5.5, §2): `--limit` defaults to 200 today, not "no
  limit", and the background timer is not implemented.
- **Gemini page-only reads** (§4.3): bounded by the backoff and
  `unreadable` instead of re-reading them on every run.
- **Tests** (§9): the fixtures the earlier text assumed do not exist;
  stated what HBR6 must build, and added tests for the interrupted listing,
  the merge, account separation and the listing cut.

Changes made in the independent review the same day:

- **Early stop** (§5.1, §5.2): the comparison is taken before the page is
  stored (after it, every item matches). The stop compares with `W − δ`
  (skew between the provider's servers), and `W` is capped by the local
  listing start (an item with a future time would otherwise hold `W` above
  every later change). The ChatGPT archived listing gets its own
  watermark. The argument now states its bound and shows that
  the "fully matching page" condition is a cross-check only.
- **Offset shifts** (§5.3): the overlap item must be on the next page, not
  first on it; "first" made every conversation continued during a listing
  a shift. A shifted listing is not complete (§5.4). Recorded the
  equal-time residual.
- **Throttle state** (§4.2, §5.5): per account (`chat_sync_account_throttle`),
  as the operator requirement asks, with the profile's HBR3 columns still
  written for older binaries.
- **Per-read commits** (§5.5, §5.7, test 9): one conversation per
  `fetchConversations` request, so a kill loses at most the read in
  flight; invariant 4 names the transaction `upsert_session` does not
  have today.
- **Merge** (§6.3): groups with two or more emails keep their email-less
  rows apart ("equal or missing" is not transitive); the precedence's
  sources are stated (`agent_ask` first is `upsert_session`'s rule, not
  `import_decision`'s); aliases are kept one hop and never shadow a
  re-created row; `ahr_*` links are kept; the facet cache is described as
  it is (process-wide, fingerprint-keyed). Seeding (§6.2) handles
  adoption into an account that already has the conversation, and the
  local-clock residual. Write paths (§6.4) apply the email rule to session
  id and alias matches and create the sync row with the session.
- **Claude deletions** (§5.4): no gone marking until the listing is
  confirmed uncapped.
- **Gemini ids** (§4.1): stored ids are not uniformly bare.
- **Tests** (§9): per-account throttle, user activity during a listing,
  and the conflicting-email and re-created-row merge cases.

Changes made during the implementation (HBR6, 2026-10-21):

- **RPC names** (§5.7): the two requests keep the parameter names
  `backfillThreads` already uses (`provider`, `profilePath`); a read the
  throttle stop refused is `deferred`, not a failure (§5.5 leaves its row
  as it was); a thread names the `accountContext` that read it.
- **Offset overlap** (§5.3): `n` is the offset just past the previous page;
  counting the overlapping item twice would request one item too far and
  lose the overlap.

Changes made during the implementation review (HBR6, 2026-10-22):

- **Unversioned refresh** (§5.6.1): an unchanged refresh read keeps the
  stored body whether or not the read carries a source capture; only a read
  that would add a capture to a row without one is written. The first
  implementation rewrote the body of every captured refresh (every Gemini
  `hNvQHb` read).
- **Writes that match no row** (§6.4): an entry the email rule matches to
  no row was said to be "inserted", but a row the rule refused may hold its
  `session_id` or its `(provider, profile_name,
provider_conversation_id)`, and then it cannot be: `upsert_session`
  refused the write, so the bundle import failed as `write-failed` part-way
  while `--dry-run` reported an insert. The import now plans such an entry
  as skipped (`account-conflict`, a new skip reason in
  [CLI/chat-history.md](CLI/chat-history.md)) through the check
  `upsert_session` uses, so a dry run and the real import agree, the
  stored row is untouched and the import completes. Inserting it under a
  new id was not chosen: the unique index would also need a new profile
  name, which would invent policy over a user-visible attribute. The rule
  of the HBR4 import (Encrypted-Chat-History-Database.md, "Moving history
  between devices") gains the same case.

Changes made for the operator's status and attribution reports
(2026-10-22, against `0c8507948d`, whose status and email code is that of
the operator's `07c2485f07`):

- **Status** (§7.1): the HBR6 text output's `(not listed)` (seeded rows
  no listing has named), its `complete=true failures=1` rows (pre-HBR6
  cursor columns no current code writes) and its repeated raw errors are
  explained, and the status is redefined around current state: a
  per-profile outcome with a reason, recorded in six added cursor
  columns; profile attribution; confirmed accounts; state counts that
  partition each account's rows. The wording is in the CLI spec; the
  internals move to `--details`, and the JSON changes are additive.
- **Email resolution** (§4.1.1): the fallback to the profile's
  provider-independent `email`, the write-back of fallback results and
  the recorded email that survives a new sign-in can each store
  conversations under an account the provider never reported for them.
  Found while investigating two conversations recorded under an address
  the operator does not recognise; whether that case was caused by them is
  not settled by the code alone (the report of that investigation lists
  the read-only checks that settle it).
- **Re-attribution** (§6.5): the remedy for conversations stored under
  two emails and for an email change, as an explicit user action; §10
  question 5 keeps only whether the store should ever do it unasked.

Independent review of those changes (2026-10-22, same code):

- §4.1.1: the recorded-email fallback is allowed only when every
  `chat_sync_accounts` row of the session's provider user id has that
  email's account key.
- §6.5: the merge re-runs the §6.3 detection for the moved groups, so
  rows without an email join a group left with one email; the source
  capture is not re-sealed.
- §7.1: a profile's outcome is read from `last_reason` once the new
  columns are written, because `last_outcome` is not written for
  `no-cookies` and for sweeps that leave the window state alone; the
  per-account counts dedup across contexts, which `sync_status` does not;
  an account "confirmed" by a row HBR6 wrote may rest on a fallback email.

## Review notes (2026-10-23, implementation of HBR7)

- §4.1.1 and §7.1 implemented as written. Two points the text left open:
  `last_account_email` is moved only by a sweep that resolved an email
  (a `no-cookies` sweep, or one that stopped before the listing, keeps the
  one before), and the six columns are also written for a sweep that did
  not start because its sweep state could not be read (`store-error`), the
  one outcome besides an open throttle window that does not run.
- The status's kind-1 line takes `<old>` from `providerEmails` (see the
  review note of the same day in [CLI/chat-history.md](CLI/chat-history.md)).
- The planned re-attribution of §6.5 was dropped by operator decision
  (2026-10-23); its removal from this page is a separate revision. An email
  change still stops the sweep (§4.1, §10 question 5).

## Review notes (2026-10-23, spec revision after dropping re-attribution)

Operator decision of 2026-10-23: `ah chat-history reattribute` is dropped
from the CLI permanently. It was a one-time fix for a historical bug and
must not stay in the CLI surface. The changes made against the HBR7 code
at `0108f3cdaa`:

- **§6.5** keeps its number and states that it was dropped. Nothing of it
  was implemented. The two situations it covered now have separate
  remedies.
- **§4.1.2 (new, planned): the automatic re-key of an email change** for
  ChatGPT and Claude, by provider user id. It runs only when `U` is
  recorded under exactly one key, that key is recorded for no other user
  id, and the new key for none either. It runs in one `BEGIN IMMEDIATE`
  transaction that re-checks those conditions, and moves sessions
  (re-sealing the payload's `account_email`, since decrypting reads the
  sealed value first), sync rows (re-sealing envelopes, which bind the
  account key), listing rows, account rows, throttle rows and profile
  outcomes. A collision reuses the adoption rules of `rekey_sync_row` and
  the merge of §6.3, except that the old row's listing rows are moved
  rather than deleted. The re-key is recorded in the new table
  `chat_account_rekeys`. §10 question 5 is resolved. Gemini and Grok are
  unchanged. The decision assumed that they stop on an email change, but
  they never did: `account-email-changed` needs a user id, which they do
  not report (§4.1 table).
- **The one-time repair** of the wrong attributions that older releases
  stored is `specs/Chat-History-Attribution-Repair.md` (new; superseded
  on 2026-10-25 and deleted by HBR8). The read-only checks D1 to D4 were named in the HBR7 milestone but
  defined nowhere in the repository. They are defined there: D1 the
  conversations duplicated under another email, D2 when the sessions were
  written (`last_synced_at`) and what the store recorded around them, D3
  the profile's `metadata.json` emails, classified only, and D4
  `ah desktop login-session` on the profile. The procedure needs no keys.
  It changes plaintext columns and marks the moved rows `stale`, so the
  next read seals the right email into the payload, and the next open's
  §6.3 merge combines the copies.
- **§7.1, §8, §9 and §10:** the remedies name the repair procedure and
  §4.1.2. The status model lists re-keys in `--details` and the JSON but
  never as attention entries. Three failure rows and tests 19 to 23 were
  added, together with questions 8 (bundles across a re-key) and 9
  (ambiguous email changes).

Independent review of that revision (2026-10-23, same code). The claims
of §4.1.2 were checked against `sync.rs`, `chat_history.rs` and
`chat_history_sync.rs`. `build_session_aad` binds neither the email nor the
account key, `decrypt_session_row` prefers the sealed `account_email` over
the column, and `envelope_key` and `envelope_aad` both bind the account
key. Changes:

- **When it runs:** the first listing page has already been fetched by
  then, since it is the response that reports `U` and `N`. Nothing of it
  is recorded first.
- **Re-sealing** also sets `uncompressed_bytes` and `compressed_bytes`, and
  keeps `aead_alg` and `schema_version`.
- **Listing rows on a collision:** moving them is necessary, not a
  convenience. `sync_fetch_queue` reads only the conversations the profile
  listed, and `complete_listing_in` marks gone only the rows some listing
  put in the context. A conflicting (profile, context) row keeps the later
  `last_listed_at`. Both callers of `rekey_sync_row` adopt from the
  unknown account `''`, which is never listed, so the adoption and its
  HBR6 tests are unchanged and the re-key uses its own variant.
- **Profile metadata after a re-key:** narrowed to the profiles the store
  ties to `U` (they listed `KO`, or their `last_account_email` is `O`). The
  section now says why the rewrite cannot attribute a conversation wrongly.
- **Open questions 10 and 11** record two points the operator has not
  decided: the Gemini and Grok premise of question 5, and whether `status`
  should name the repair procedure in its default view.
- The repair procedure's `apply` also drops the wrong account's rows that
  link no session, and its rehearsal is recorded there (§8 of that page).

## Review notes (2026-10-23, implementation of HBR7 phase 2)

- §4.1.2 is implemented as specified (`rekey.rs`, `handle_email_change`);
  the "(planned)" markers of §4.1, §7.1, §8 and §9 were removed. Two
  clarifications of what the text leaves open: in the §6.3 detection that
  runs again after a collision, a set that holds the new key's sync row
  drops an email-less member's row of the account `''` before the merge, so
  the new key's row, with its listings, is the one that links the winner;
  and condition 1 is checked after conditions 2 to 4, so an ambiguous match
  is reported by its own condition first.
- The sweep message of an ambiguous match names the failed condition
  (`RekeyAmbiguity::describe`).
- Found while writing §9 test 22: after a Gemini or Grok email change, the
  provider lists the same conversations under the new key, and their reads
  collide with the profile's sessions stored under the old email (§6.4), so
  every later sweep of the profile ends `store-error`. §4.1.2 and test 22
  do not cover it; it is recorded in
  `issues/2026-10-23-gemini-and-grok-email-change-ends-every-sweep-store-error-on-the-first-read.org`
  for §10 question 10. Test 22 lists the new account's own conversations.

## Review notes (2026-10-25, accounts keyed by provider id)

Operator decisions of 2026-10-25, made after the read-only account-id
check of the same day
(`specs/evidence/chat-history-sync-state/account-ids-2026-10-25/`),
against `agents` at `9ab4047412` (HBR7 phase 2 landed). Everything below
is planned for HBR8; the code still keys by email and re-keys.

- **The key is the provider's stable account id** (§4.1): `account_key` is
  `id:<id>`, from ChatGPT `user.id`, Claude `account.uuid`, Gemini
  `WIZ_global_data.S06Grb` and Grok `session.userId` (§4.1.2, with when
  each is read and how it is validated). Workspaces and organizations stay
  account contexts. §4.1 states the rule for adding any future provider:
  its specification must name the stable per-person id, its source, when
  it is available in a sweep, its validation and the label's source,
  before the provider can be added.
- **No id, no sweep** (§4.1.1): the host answers `-32007`, the sweep ends
  `account-id-unavailable` and records nothing but the profile's outcome;
  an id that changes during a sweep ends it `account-changed`. There is no
  email or profile fallback, so the HBR6 resolution defects cannot recur.
- **The email is a label** (§4.1.3), in the new `chat_accounts` table and
  copied to `chat_sessions.account_email`; it changes with the provider's
  report and moves nothing. An email change and two accounts with one
  email stop being special cases.
- **No code for email-keyed stores** (§4.1.4, §6.1): there are no external
  users. Removed from the spec: the automatic re-key (old §4.1.2) with
  `chat_account_rekeys`, `accountRekeyed`, `accountRekeys` and detail
  section 8; the recorded-email fallback and the rules of the old §4.1.1
  that existed because the email was the key; `chat_sync_accounts.provider_user_id`;
  the unknown key `''` and its adoption (§6.2); the email rules of the
  merge and of the write path (§6.3, §6.4), now by account key; the
  confirmed and unconfirmed accounts, the conversations under two emails
  as an attention entry, the legacy outcome mapping and the legacy cursor
  display (§7.1); the "older binaries" allowances (§4.2, §5.7, §6.1, §6.3);
  and the tests that served them (10, 13 and 19 to 23).
- **Session ids and uniqueness** (§6.4): new sessions are
  `<provider>:<account_key>:<id>`, and the profile-keyed unique index of
  `chat_sessions` is removed. A profile signed in to another account can
  then store the same conversation ids under that account, which resolves
  `issues/2026-10-23-gemini-and-grok-email-change-ends-every-sweep-store-error-on-the-first-read.org`
  by design.
- **The operator's stores** are converted once by the new
  [Chat-History-Account-Key-Migration.md](Chat-History-Account-Key-Migration.md),
  which also folds in the never-run attribution repair. Its archive
  accounts (`archived:<n>`, §4.1.4) are specified so that implementation
  can proceed whichever way the operator decides question 13.
- **Open questions:** 5, 6 and 8 to 11 are resolved by design; 12 (Claude
  and Gemini ids on more than one account), 13 (unresolvable accounts)
  and 14 (the ambiguous Grok profiles and the `.dev` attribution, decided
  from D1 to D5) are new.
- **Review (2026-10-25).** The migrated sessions keep their HBR7 ids,
  because the session id is the conversation key's HKDF info and part of
  every session blob's AAD (Chat-History-Account-Key-Migration.md §8); the
  envelopes, whose AAD and key carry the account key, are set to NULL.
  The migration also creates `idx_chat_sessions_account_conv` (exact DDL
  in §4.2), test 29 compares the stored DDL without comments, and the
  bundle's duplicate-entry check becomes per account
  (Encrypted-Chat-History-Database.md).
- **Tests** (§9): 24 to 32, among them the migration's rehearsal (32) and
  the schema comparison of a new and a migrated store (29).

## Review notes (2026-10-25, implementation of HBR8)

Implemented against `agents` at `6d09d7ee94` (merge `df7ba57dec`). The
code follows §4.1 to §4.2, §5.7, §6.2 to §6.4 and §7.1 as specified; these
points were left to the implementation and are recorded here:

- **A missing id on a signed-out page** (§4.1.1, §4.1.2). When the session
  gives no id at all (ChatGPT without `user`, Gemini without `SNlM0e` or
  `S06Grb`, Grok without `session.userId`), the host checks the login again,
  as it does after an empty listing: a signed-out page answers `-32003`
  (`signed-out`), any other `-32007`. An id that is present but fails its
  check is always `-32007`. This keeps a signed-out profile in the signed-out
  group of `status`, and matches how the migration's probe classifies such a
  page (`signed-out`, Chat-History-Account-Key-Migration.md §4). `data` of
  `-32007` is `{check, provider}`; the check names are listed on
  `AccountIdCheck` in `electron-app/src/main/browser-automation/chat-history/backfill.ts`.
- **When the host reads the id.** At the start of a host session's first
  request, whichever it is (a replacement host may be asked to read before
  it lists), once per session; a failure is kept for the session. Claude's
  `/api/bootstrap` is that read, so its listing sends no second bootstrap.
  A throttled id request (a 429 to Grok's session GET or to Claude's
  bootstrap) was first answered `-32007` with the `*-missing` check, which
  ended the sweep `account-id-unavailable`. Review decision of the same
  day: a 429 is a throttle, and the spec gives no reason to treat this one
  otherwise, so it now takes the throttle path (`account-id-request-throttled`
  with the stop, the sweep `throttled`, the window recorded; §4.1.1).
- **The CLI checks the id again.** Before anything is keyed by it, the CLI
  checks the id of every result against its provider's shape
  (`is_valid_provider_account_id`, the same rule as the host's and the
  migration map's); a result without a valid id ends the sweep
  `account-id-unavailable` and is not recorded, one with another valid id
  `account-changed`. The store refuses a session or account key of any
  other form (`is_valid_account_key`).
- **`account-changed` and `last_account_key`.** Such a sweep obtained the id
  it started with, so it records that key as the profile's
  `last_account_key` (§7.1); its other writes are those of
  `account-id-unavailable` (the profile's outcome only).
- **The label of a new account row.** The account's `chat_accounts` row is
  created in the first page's transaction from the session's report; a
  session the import or a generic `upsert_session` writes for an account
  the store has no row for creates it with the entry's label (an
  `archived:<n>` key with `archived_at` the import's time).
- **`byAccount`** (CLI page § "JSON") is a list of `{provider, accountKey,
accountEmail, sessions}`; sessions without an account key (coding
  sessions, other providers) are counted under a null key.
- **`backfillThreads`.** No caller was found in the CLI or elsewhere, so
  §5.7's removal applies: the host's method, its validation and the code
  only it used are gone.
