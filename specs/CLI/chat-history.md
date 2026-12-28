<!-- cspell:words reattribute -->

# AH CLI: Chat History

[← Back to CLI Overview](README.md)

---

## Chat History (`ah chat-history ...`)

Commands for the local encrypted chat history store: backfilling web chat
conversations from managed browser profiles, listing, searching and showing
them, and moving them between devices of one vault.

Under the **CLI Specifications vs. Domain Specifications Principle**, this
document defines terminal syntax, options, output and error codes. For the
storage format, the key hierarchy, the backfill state machine, the bundle
format and the import precedence rules, see the domain specification:

- [Encrypted-Chat-History-Database.md](../Encrypted-Chat-History-Database.md)
- [Platform-Login-and-Credential-Sync.md](../Platform-Login-and-Credential-Sync.md)
  (the vault identity keys bundles are sealed to)

```text
ah chat-history [--json] <SUBCOMMAND>

SUBCOMMANDS
  backfill   Download and index existing conversations from authenticated
             browser profiles (§6.4–§6.6 of the domain spec)
  list       List stored sessions
  search     Search stored sessions (blind index, then BM25 ranking)
  show       Decrypt and display one session
  status     Whether history is syncing and what needs attention; store
             internals with --details
  export     Write sessions to an AHH1 bundle for another device of this vault
  import     Verify an AHH1 bundle of this vault and import its sessions
  sync       Send this device's chats to its hub's index

GLOBAL OPTIONS
  --json     Emit machine-readable JSON (the same as each subcommand's --json).
```

**Inside an agent session** (`AH_SESSION_TOKEN` is set) `list`, `search` and
`show` are the `llm-chat-history` view of `ah history`: they read through the
daemon with the session's token and print `ah history`'s output, and `export`
is refused ([history.md](history.md#ah-chat-history-inside-a-session)). The
rest of this document describes them outside a session.

`list`, `search` and `show` are described with the backfill in the domain
spec (§6) and in `ah chat-history <SUBCOMMAND> --help`. This page specifies
the options and report fields of `backfill` and `status` that the
per-conversation sync state adds
([Chat-History-Sync-State.md](../Chat-History-Sync-State.md), HBR6), and
`status`, `export` and `import` in full.

### ah chat-history backfill

```text
ah chat-history backfill [OPTIONS]

DESCRIPTION
  For each (service, profile): list the account's conversations one page per
  request, committing each page, stopping early where the listing allows it
  (Chat-History-Sync-State.md §5.2), then read the conversations the store
  queues (new, changed, failed and due), one per request, each committed
  before the next. Every request of a sweep goes to one automation host.

OPTIONS
  --service <SERVICE>             chatgpt, claude, gemini, grok, a list, or all
                                  (default: all).
  --browser-profile <NAME>        A profile name or account email, a list, or
                                  all (default: all).
  --limit <N>                     Most conversations to read per sweep
                                  (default: 200); the rest are deferred.
  --force                         Read every listed conversation again, as if
                                  each had changed. A page-scraped copy still
                                  never replaces a captured one.
  --full-listing                  List every account context to the end,
                                  without the early stop at the watermark.
                                  Otherwise done every [ask]
                                  backfill-full-listing-interval-days.
  --retry-unreadable              Read again the conversations parked as
                                  unreadable after five failed reads.
  --request-spacing-ms <MS>       Least time between two requests to the
                                  provider (default: [ask]
                                  backfill-request-spacing-ms, else 2000).
  --ignore-throttle               Sweep even while the profile's or the
                                  account's throttle window is open.
  --timeout <SECONDS>             Automation timeout per request (default 240).
  --vault-server <NAME|URL>       Vault relay for the stale-session check.
  --json                          Print a JSON report.

OUTPUT
  JSON: {"totalDiscovered", "totalSynced", "ftsSnapshotDocuments",
         "sweeps": [...], "skippedProfiles": [...]}. Each sweep entry has the
         fields of the domain spec §6.5/§6.6 and also:
           listedCount       distinct conversations this sweep listed
           listingComplete   every account context ended with a complete
                             listing (Chat-History-Sync-State.md §5.4)
           earlyStop         a listing stopped early at its watermark
           newCount          conversations listed for the first time
           staleCount        conversations the listing found changed
           emptyCount        reads that found no turns
           reason            why the outcome is not ok (domain spec §6.5
                             "Reasons"; planned), null for ok
           timeoutSecs       the limit of a browser-unreachable or
                             timed-out sweep (planned), else null
           accountKey        the sweep's account, "id:<provider account
                             id>" (Chat-History-Sync-State.md §4.1;
                             HBR8), null when the sweep obtained
                             none; accountEmail is its label
         skippedExistingCount counts only conversations already read and
         unchanged; a queued conversation the sweep did not read is in
         deferredCount, never skipped.
```

A sweep for which the provider session gives no valid account id
(Chat-History-Sync-State.md §4.1.1 and §4.1.2; HBR8) ends `error`
with the reason `account-id-unavailable` and records nothing but the
profile's outcome; one whose account id changes during the sweep ends
`account-changed`. A signed-out page is `signed-out`, and a request for
the account id that the provider refuses by rate limiting is a throttle
stop like any other: the sweep ends `throttled` and records the profile's
window (Chat-History-Sync-State.md §4.1.1). An email the session reports is the account's label;
a new one updates the label and moves nothing. HBR7 phase 2 instead
re-keyed a ChatGPT or Claude email change (`accountRekeyed`) and stopped
an ambiguous one (`account-email-changed`); both are removed. A sweep whose
account's throttle window is open is not started and is reported
`throttled` with that window's `retryNotBefore`, whichever profile of the
account opened it.

### ah chat-history status

> **Status:** ✓ Implemented (HBR7 in
> [the History Backfill Robustness milestones](../../milestones/2026-10-18-History-Backfill-Robustness.milestones.org),
> 2026-10-23): the default text output, `--details` and every JSON field
> below. The remedies of kinds 1 to 3 are those of the review note of
> 2026-10-23. The data model behind it is
> [Chat-History-Sync-State.md](../Chat-History-Sync-State.md) §7.1.
> HBR7 phase 2 (2026-10-23) added kind 1's remedy line, the closing line of
> detail section 5, detail section 8 and the JSON `accountRekeys`.
> ✓ Implemented (HBR8, 2026-10-25): accounts are keyed by provider account id
> and shown by their label. Kinds 1 to 3, detail sections 7 and 8, the JSON
> `accountRekeys` and `backfillCursors`, the confirmed-account notion and
> the legacy outcome mapping are removed; archive accounts are added. This
> section describes the HBR8 output; the review note of 2026-10-25
> lists the changes.

```text
ah chat-history status [--details] [--json]

DESCRIPTION
  Say whether history is syncing and what needs attention: per provider,
  the accounts this device holds history for and their profiles, then a
  "Needs attention" list grouped by remedy. Store internals (sizes, the
  FTS snapshot, per-context sync rows, raw errors, the pre-HBR6 cursors)
  are printed only with --details.

OPTIONS
  --details   Also print the detail view (below) after the summary.
  --json      Print one JSON object (below). --details does not change it.
```

`status` reads the store and, for profile labels only, each managed
profile's `metadata.json` on this device (read-only). It never starts a
browser, contacts a provider or the vault, or decrypts a payload, so it
answers from what earlier `backfill` runs recorded. Every fact it prints
about a sweep comes from the newest recorded outcome of that
`(provider, profile)` (Chat-History-Sync-State.md §7.1), never from the
pre-HBR6 cursor columns. In this section a bare §4.1.1, §6.5 or §7.1 is a
section of Chat-History-Sync-State.md, and §6.5 "Reasons" is the
subsection of Encrypted-Chat-History-Database.md.

#### Default output

The output has three parts, in this order, separated by one blank line:
a header, one block per provider, and "Needs attention". It ends with the
line `Details: ah chat-history status --details`.

**Header.** Two lines:

```text
Chat history: <N> conversations from <A> accounts[, <C> coding sessions]
Last successful sync: <time> (<Provider>, <email>)   | never
```

`<N>` counts chat sessions of the four backfill providers (`session_kind
= 'chat'`, human and `ah ask` alike); `<A>` the distinct (provider,
account key) pairs among them, archive accounts included. The coding-session clause is
omitted when there are none. The last successful sync is the newest
`last_success_at` over every profile (§7.1); "never" when there is none.

**Provider blocks.** One per provider that has a stored session, an
account or a profile outcome, in the order ChatGPT, Claude, Gemini, Grok,
headed by the provider's display name. Inside a block, one entry per
account (`chat_accounts`, Chat-History-Sync-State.md §7.1), sorted by
label; archive accounts come after the others, and the "(account not yet
known)" entry last. Each entry is two lines:

```text
  <account>   <S> conversations   last synced <time> | last synced: unknown
    signed in on <i> of <p> profiles · <state counts>
```

- `<account>` is the account's label (Chat-History-Sync-State.md §4.1.3).
  When two accounts of the provider have the same label, each is followed
  by `(id …<last 6 characters of the id>)`. An account without a label is
  `account …<last 6>`. An archive account (Chat-History-Sync-State.md
  §4.1.4) is `<label> (archived)`, or `archived account <n>` without a
  label. Its first line ends `archived <date>` in place of the last sync,
  and its second line is `not synced`, with no profiles and no state
  counts.
- `<S>` is the number of stored sessions of that provider and account.
- "last synced" is the account's newest `last_success_at`, else the
  newest `fetched_at` of its sync rows; otherwise "unknown".
- `<p>` counts the profiles attributed to the account (§7.1 "Profile
  attribution"); `<i>` those whose last outcome is `ok`, `partial` or
  `throttled` (signed in at that time). An account with no attributed
  profile prints `no profile signed in to it`.
- The state counts partition the account's sync rows that are not gone,
  and each is printed only when non-zero, in this order: `<n> up to date`
  (`fetched`), `<n> waiting to be read` (`discovered` + `stale`),
  `<n> empty`, `<n> failed, retrying after <time>` (`failed`, with the
  earliest `next_attempt_at`), `<n> unreadable`, `<n> not yet confirmed
by a listing` (rows no listing has named, §7.1; they are counted here
  only, not in their body state). Then `<g> deleted at the provider (kept
here)` for gone rows. An account with no sync rows prints no state
  counts.
- When the account's throttle window is open, a third line, indented
  like the second: `rate-limited until <time>; <d> conversations
deferred`.

Profiles whose account is not known (no sweep has obtained its id) are
listed under "(account not yet known)" with the same lines; their `<S>`
is 0.

**Needs attention.** The heading `Needs attention (<k>)`, then one entry
per **group** (below), each a numbered first line saying what is wrong
and to whom, and an indented second line with the remedy. When nothing
needs attention the section is the single line `Nothing needs attention.`

A group is the set of `(provider, profile)` outcomes, accounts or
conversations that share a **kind** (the reason of
[Encrypted-Chat-History-Database.md](../Encrypted-Chat-History-Database.md)
§6.5 "Reasons", or one of the store kinds below), a provider and a remedy
command. Each group is printed once, however many rows it covers: a
reason shared by twenty profiles is one entry naming twenty profiles, and
no error text is repeated. Raw error messages, URLs and RPC codes are
never printed in the default output.

| Kind (order)               | First line                                                                                           | Remedy line                                                                                                                   |
| -------------------------- | ---------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| 1 `signed-out`             | `<n> <Provider> profiles are signed out: <profiles>`                                                 | `Sign in to each: ah desktop login-session --service <p> --profile <profile>` (one profile: the literal command)              |
| 1 `signed-out` (imported)  | as above, for profiles whose `metadata.json` names a source browser                                  | `Re-import each from its browser: ah browser-profiles import-cookies --profile <profile> --from "<browser>:<source profile>"` |
| 2 `account-id-unavailable` | `<n> <Provider> profiles are signed in, but the provider did not report the account id: <profiles>`  | `Run the backfill again; if it persists, sign in again: ah desktop login-session --service <p> --profile <profile>`           |
| 3 `browser-unreachable`    | `<n> <Provider> profiles: couldn't start or connect to the browser (<limit>s limit): <profiles>`     | `Retry: ah chat-history backfill --service <p> --browser-profile <list>; if it persists: ah health`                           |
| 4 `timed-out`              | `<n> <Provider> profiles: the backfill did not finish within <limit>s: <profiles>`                   | `Retry with more time: ah chat-history backfill --service <p> --browser-profile <list> --timeout <2 × limit>`                 |
| 5 `listing-failed`         | `<n> <Provider> profiles: the provider did not return the conversation list: <profiles>`             | `Retry later: ah chat-history backfill --service <p> --browser-profile <list>`                                                |
| 6 `account-changed`        | `<n> <Provider> profiles: the signed-in account changed during the backfill: <profiles>`             | `Run the backfill again: ah chat-history backfill --service <p> --browser-profile <list>`                                     |
| 7 `store-error`            | `<n> <Provider> profiles: the history store could not be read or written: <profiles>`                | `See ah chat-history status --details`                                                                                        |
| 8 `host-error`             | `<n> <Provider> profiles: the backfill failed: <profiles>`                                           | `See ah chat-history status --details`                                                                                        |
| 9 `unreadable`             | `<n> <Provider> conversations of <account> could not be read after 5 attempts`                       | `Try them again: ah chat-history backfill --service <p> --retry-unreadable`                                                   |
| 10 `throttled`             | `<Provider> account <account> is rate-limited until <time> (<profiles>); <d> conversations deferred` | `Nothing to do: the next backfill after <time> resumes`                                                                       |

HBR7's kinds 1 `account-email-changed`, 2 `conflicting-accounts` and 3
`unconfirmed-account` served the email key and are removed (HBR8): an
email change is a label update, a conversation under two accounts is
listed by `--details` only (section 5), and every account has
a provider id or is archived. `<account>` is the account's label, as in
the provider blocks.

Wording and ordering rules:

- Groups are ordered by the kind's number, then by provider (ChatGPT,
  Claude, Gemini, Grok), then by the first account label. Kinds 1 and 2
  need the user; 3 to 8 a retry; 9 a deliberate retry; 10 only informs.
- The provider is its display name (`ChatGPT`, `Claude`, `Gemini`,
  `Grok`). Counts use the singular for one (`1 ChatGPT profile is signed
out`).
- **A profile** is shown as `<email> (<browser>, <profile name>)`: the
  label of its account (Chat-History-Sync-State.md §7.1 "Profile
  attribution") first, the browser it was imported from
  (`Google Chrome "Work"`: `sourceBrowserProfile`'s `browser_id` and
  `display_name`) when the profile's `metadata.json` records one, and the
  internal profile name last. Without a known email:
  `<profile name> (<browser>)`, or the bare profile name. The list is
  sorted by email (profiles without one last), then by profile name with
  runs of digits compared as numbers (`profile-3` before `profile-12`);
  `<list>` below is in the same order. After six
  profiles it ends `and <m> more` (all are in `--details` and `--json`).
- A remedy that takes one profile per command reads `Sign in to each:`
  / `Re-import each from its browser:` for a group of two or more and
  `Sign in:` / `Re-import from its browser:` for one.
- `<list>` in a remedy is the group's profile names joined with commas,
  which `--browser-profile` accepts. When a remedy takes one profile per
  command (`login-session`, `import-cookies`), it is printed with the
  placeholder `<profile>` for a group of two or more, and literally for
  one.
- Times are local, `YYYY-MM-DD HH:MM`, with the date omitted when it is
  today. JSON uses RFC 3339 UTC.
- `<limit>` is the timeout the failed sweep ran under (the reason's
  `timeoutSecs`, Encrypted-Chat-History-Database.md §6.5 "Reasons"); the
  clause is omitted when it is not
  known.
- An outcome is used only while it is the newest one recorded for its
  `(provider, profile)`. A profile signed out last week and signed in
  today is not in a group. A profile with no recorded outcome (none since
  HBR7 added the outcome columns) is in no group.
- **The sign-in remedy** of kinds 1 and 2 always names the profile
  (`--profile`), since `ah desktop login-session` and `ah
browser-profiles import-cookies` default to the `default` profile. A
  profile whose `sourceBrowserProfile` is recorded takes the re-import
  form, built as the backfill's staleness check builds it
  (`import_command` in `chat_history_staleness.rs`): `--from` is
  `<browser_id>:<display_name>` (`"Google Chrome:Profile 1"`), shell
  quoted. When that source browser is on another device (`device` differs
  from this host name), the remedy reads `Re-import on <device>: <the
command>, then ah credentials push there and ah credentials pull here`.
  `ah desktop login-session` runs only on Linux; elsewhere a profile with
  no recorded source browser takes `Import from a browser: ah
browser-profiles import-cookies --profile <profile>` (interactive
  selection) in place of it.
- `partial` and `ok` outcomes, and `no-cookies`, form no group: a
  profile with no cookies for a provider is simply not signed in to it
  and is not counted among the account's profiles.
- A `throttled` group is shown only while its window is open; once it has
  passed, the next backfill resumes and nothing needs attention.

#### Example

Invented fixtures; times are local and "today" is 2026-10-26.

```text
$ ah chat-history status
Chat history: 813 conversations from 4 accounts, 41 coding sessions
Last successful sync: 09:14 (Claude, avery@example.test)

ChatGPT
  avery@example.test   479 conversations   last synced 09:02
    signed in on 2 of 6 profiles · 470 up to date · 498 waiting to be read · 6 empty · 3 failed, retrying after 10:00
  b.lee@example.org (archived)   1 conversation   archived 2026-10-25
    not synced
  (account not yet known)   0 conversations   last synced: unknown
    signed in on 0 of 3 profiles
Claude
  avery@example.test   311 conversations   last synced 09:14
    signed in on 3 of 6 profiles · 309 up to date · 2 unreadable
  (account not yet known)   0 conversations   last synced: unknown
    signed in on 0 of 2 profiles
Gemini
  avery@example.test   22 conversations   last synced 2026-10-25 18:40
    signed in on 1 of 1 profile · 22 up to date
    rate-limited until 11:30; 14 conversations deferred

Needs attention (5)
  1. 7 ChatGPT profiles are signed out: avery@example.test (profile-3), avery@example.test (profile-4), avery@example.test (profile-12), avery@example.test (profile-15), profile-8, profile-9 and 1 more
     Sign in to each: ah desktop login-session --service chatgpt --profile <profile>
  2. 1 Claude profile is signed out: avery@example.test (Google Chrome "Personal", claude-minted)
     Re-import from its browser: ah browser-profiles import-cookies --profile claude-minted --from "Google Chrome:Personal"
  3. 4 Claude profiles: couldn't start or connect to the browser (30s limit): avery@example.test (profile-2), avery@example.test (profile-6), default, profile-7
     Retry: ah chat-history backfill --service claude --browser-profile profile-2,profile-6,default,profile-7; if it persists: ah health
  4. 2 Claude conversations of avery@example.test could not be read after 5 attempts
     Try them again: ah chat-history backfill --service claude --retry-unreadable
  5. Gemini account avery@example.test is rate-limited until 11:30 (profile-1); 14 conversations deferred
     Nothing to do: the next backfill after 11:30 resumes

Details: ah chat-history status --details
```

#### Detail view (`--details`)

After the default output, under the heading `Details`, these sections in
this order. They carry what the default output leaves out; nothing here is
needed to answer "is history syncing?".

1. **Storage.** Total sessions; uncompressed payload bytes and stored
   (zstd + AEAD) bytes; per provider, payload bytes and raw-source bytes
   (`<with source> of <sessions>` sessions), as `storageByProvider`.
2. **Search snapshot.** FTS snapshot documents and the `updated_at` it
   covers up to, or `none (rebuilt by the next backfill)`.
3. **Sweeps.** One line per recorded `(provider, profile)`: provider,
   profile label (as above, with the profile name), last outcome and
   reason, when it ended, the last successful sweep, the profile's
   throttle window and deferred count, and the recorded error detail
   (`last_error_detail`, one line, at most 300 characters). This is the
   only place a raw error is printed.
4. **Sync rows.** One line per (provider, account, account context), the
   account shown as in the provider blocks: the
   context as `default`, `account <n>` (ChatGPT) or `workspace <n>`
   (Claude), never its id; `known=<n>` (rows not gone), the body states,
   `gone=`, the last complete listing and `listing order untrusted` when
   so. Rows no listing has named are one line per account labelled
   `not yet seen in a listing`, which replaces the old `(not listed)`.
5. **Conversations under two accounts.** One line per conversation that
   sessions of two or more account keys hold (Chat-History-Sync-State.md
   §6.3, §7.1): the provider, the provider conversation id, and for each
   of its sessions the session id, account (as in the provider blocks),
   profile and `updated_at`, as
   `<session id> (<account>, <profile>, <updated_at>)`, joined by a
   semicolon and a space. Omitted when there are none. No remedy is
   printed: no product action applies (HBR7's closing line naming the
   repair procedure is removed).
6. **Open-time maintenance.** The duplicate merge of this open
   (`mergedDuplicates`), per provider.

HBR7's section 7 (the pre-HBR6 cursors) and section 8 (account email
changes) are removed (HBR8): the first printed values that exist
only in stores written before HBR6, and the second listed the re-keys,
which no longer exist (Chat-History-Sync-State.md §7.1).

#### JSON

```text
  JSON (existing, unchanged): {"totalSessions", "totalUncompressedBytes",
         "totalCompressedEncryptedBytes", "byProvider", "byProfile",
         "byAccount", "ftsSnapshotDocuments", "ftsSnapshotCoveredUpTo",
         "storageByProvider", "syncState", "mergedDuplicates",
         "conflictingAccountGroups"}
       syncState: [{"provider", "account" (the account key, "id:<id>" or
         "archived:<n>"), "accountEmail" (its label, or null),
         "accountContext" (null for rows no
         listing has named), "listed" (rows not gone, whether or not a
         listing named them), "byState": {"discovered", "fetched",
         "stale", "empty", "failed", "unreadable"}, "gone",
         "lastCompleteListingAt", "listingTrusted", "nextAttemptAt"}]
       byAccount: [{"provider", "accountKey" (null for sessions without
         one), "accountEmail" (the label), "sessions"}], per (provider,
         account key).
       backfillCursors (the pre-HBR6 columns, deprecated since HBR7) is
         removed (HBR8).

  JSON (added): {
    "summary": {
      "chatConversations", "codingSessions", "lastSuccessfulSyncAt",
      "lastSuccessfulSync": {"provider", "accountEmail", "profileName"} | null,
      "accounts": [{"provider", "accountKey" (null: the "(account not
        yet known)" entry), "accountEmail" (the label, or null),
        "archived" (bool), "archivedAt", "storedConversations",
        "lastSyncedAt", "profiles": ["<profileName>"], "signedInProfiles",
        "states": {"upToDate", "waiting", "empty", "failed", "unreadable",
                   "notYetConfirmed"}, "gone", "nextAttemptAt",
        "throttledUntil", "deferredCount"}]},
    "profiles": [{"provider", "profileName", "accountKey" (the
      account of its newest sweep, §7.1, or null), "accountEmail" (that
      account's label, else the profile's recorded email), "browser":
      {"browser", "profile"} | null, "lastOutcome", "lastReason",
      "lastOutcomeAt", "lastSuccessAt", "timeoutSecs", "throttledUntil",
      "deferredCount", "errorDetail"}],
    "attention": [{"kind", "provider", "count", "profiles":
      [{"profileName", "accountKey", "accountEmail", "browser"}],
      "accounts": [{"accountKey", "accountEmail"}], "until", "timeoutSecs", "remedy": {"text", "command"
      (the command line with <profile> where it is per profile)}}],
    "conflictingAccounts": [{"provider", "providerConversationId",
      "sessions": [{"sessionId", "accountKey", "accountEmail",
      "profileName", "updatedAt"}]}]}
```

`attention` is in the order and grouping of the text output; its `kind`
values are the table's. `mergedDuplicates` counts the duplicate sessions
of one conversation that this open of the store merged
(Chat-History-Sync-State.md §6.3); every command that opens the store also
prints those counts on stderr. `conflictingAccountGroups` is the number of
entries of `conflictingAccounts`.
HBR7's `accountRekeys` and the `confirmed` and `accountSource` fields are
removed (HBR8). Account keys are printed in the JSON only; the
text output shows labels and, where two labels collide, the last six
characters of the id.

> **Removed (2026-10-23).** The planned `ah chat-history reattribute`
> command was dropped by operator decision and is not part of the CLI; see
> the review note of 2026-10-23 (spec revision) below.

### ah chat-history export

```text
ah chat-history export --output <FILE> [OPTIONS]

DESCRIPTION
  Write this device's human chat sessions (the conversations a backfill
  captures; not agent `ah ask` consultations or coding sessions) to an AHH1
  bundle. The bundle's data key is wrapped to the vault's identity X25519
  key, and the bundle is signed with the vault's identity Ed25519 key, so any
  device unlocked into the same vault can import it and no other can.
  Opening the identity keys unlocks the vault through its configured unlock
  path (AH_VAULT_PASSPHRASE, the OS keystore, or a prompt).

  The file is written through a 0600 temporary file and a rename.

  Each entry carries its session's account key and label, and whether the
  account is archived (format version 2; HBR8). Bundles written
  before HBR8 are version 1, carry no account key, and are refused by
  import: there is no compatibility path, since the operator's bundles are
  exported again after the one-time migration
  (Chat-History-Account-Key-Migration.md §3 step 11).

OPTIONS
  --output <FILE>             Bundle to write (conventionally *.ahh).
  --to-device <LABEL>         Label of the device the bundle is meant for,
                              recorded in the bundle for information only.
  --service <SERVICE>         chatgpt, claude, gemini, grok, a comma-separated
                              list, or all (default: all).
  --browser-profile <NAME>    A profile name or account email, or all
                              (default: all).
  --since <TIME>              Only sessions updated at or after this RFC 3339
                              time.
  --force                     Replace --output if it exists.
  --json                      Print a JSON report.

OUTPUT
  Text: Exported 4 sessions (3 with source captures) to history.ahh
        (2704 bytes), for any device of this vault (intended for workstation).
  JSON: {"file", "bytes", "sessionCount", "withSourceCount", "sourceDevice",
         "recipientDevice", "createdAt"}
```

### ah chat-history import

```text
ah chat-history import <FILE> [--dry-run] [--json]

DESCRIPTION
  Verify the bundle completely (structure, that it is sealed to and signed by
  this vault's identity keys, the signature over every byte, the data key and
  every entry), then write each session through the backfill's upsert under
  this device's history key, applying the precedence rules: a page-scraped
  copy never replaces a captured session, a newer session replaces an older
  one, and a tie keeps the local session. A session that is skipped is not
  written, so importing a bundle twice changes nothing. A rejected bundle
  writes nothing. The vault is unlocked only after the signature verifies.
  An entry is matched to the stored session of the same provider,
  conversation and account key, whatever its profile, and an entry whose
  session id a duplicate merge retired updates the session it was merged
  into (Chat-History-Sync-State.md §6.4). An entry that matches no session
  but whose session id another account's session holds is skipped as
  account-conflict, in a dry run too. (Until HBR8 the same applied to
  another account's session of the same provider, profile and
  conversation, which the profile-keyed unique index made a conflict.)

OPTIONS
  --dry-run   Verify and report the decisions without writing.
  --json      Print a JSON report.

OUTPUT
  Text: Imported history.ahh from device 75843d6f… (created
        2026-10-20T09:01:06.735Z): inserted=4 updated=0 skipped=1
        (unchanged=0 older=0 kept-captured=1 account-conflict=0)
        A dry run starts with "Would import".
  JSON: {"file", "dryRun", "sourceDevice", "recipientDevice", "createdAt",
         "sessionCount", "inserted", "updated",
         "skipped": {"total", "unchanged", "older", "keptCaptured",
                     "accountConflict"},
         "sessions": [{"sessionId", "action": "inserted" | "updated" |
                       "skipped", "reason": "unchanged" | "older" |
                       "kept-captured" | "account-conflict"
                       (skipped only)}]}
```

### ah chat-history sync

_Approved 2026-12-08 by session-search-mgr (design; fsa-mgr may object)._ The
design, the route it writes through and what the hub can read are in
[Hub-Synced-Session-Search.md → "On-demand chat sync and browser-automation chats (HSS6)"](../Hub-Synced-Session-Search.md#on-demand-chat-sync-and-browser-automation-chats-hss6).

```text
ah chat-history sync [OPTIONS]

DESCRIPTION
  Send this device's chats to its hub's index: the human chat sessions that
  export selects and the chats Agent Harbor's browser automation created.
  Each batch is an AHH1 bundle (format version 2) sealed to the vault and
  posted to the hub's POST /api/v1/chat-history/import, which verifies it,
  opens it with the vault's identity keys and imports it by the import's
  rules. Only chats the hub has not acknowledged since their last local
  write are sent, so a second run sends nothing; a resent chat is skipped
  by the hub as unchanged. Safe to re-run and to interrupt.

OPTIONS
  --server <NAME>             The hub (default: [import] server, else the
                              default enrollment's server).
  --service <SERVICE>         chatgpt, claude, gemini, grok, a comma-separated
                              list, or all (default: all).
  --browser-profile <NAME>    A profile name or account email, or all
                              (default: all).
  --all                       Send every selected chat, acknowledged or not.
  --dry-run                   The hub verifies and reports its decisions;
                              nothing is written or acknowledged.
  --json                      Print a JSON report.

OUTPUT
  Text: Synced to hub home-hub: sent=12 in 1 batch, inserted=10
        updated=1 skipped=1 (unchanged=1 older=0 kept-captured=0
        account-conflict=0), skipped locally=1; 1834 already acknowledged.
        Skipped locally <sessionId>: <reason>
        A dry run starts with "Would sync". One "Skipped locally" line
        follows per chat skipped locally.
  JSON: {"hub", "dryRun", "batches", "sent", "alreadyAcknowledged",
         "inserted", "updated",
         "skipped": {"total", "unchanged", "older", "keptCaptured",
                     "accountConflict"},
         "sessions": [{"sessionId", "action", "reason" (skipped only)}],
         "skippedLocally": {"total",
                            "sessions": [{"sessionId", "reason"}]}}
  "hub" is the server named (--server, else [import] server), else the
  default enrollment's name. A chat skipped locally fails the bundle's
  entry checks, is over the entry limit, or does not decode: it is not
  sent and not acknowledged, so every run reports it again, and the other
  chats are still sent (exit 0 when nothing else failed). Decided 2026-12-21.

ERRORS
  Exit 0 on success, 1 on failure. With --json a failure also prints
  {"error": {"code", "message"}} on stdout. The codes are the import's
  (Errors, below), as the hub answers them, and:
    no-hub           No hub is named or configured; nothing is sent.
    invalid-argument An unknown service, or a hub URL that does not parse
                     (Decided 2026-12-21); nothing is
                     sent.
    store-error      The history store could not be opened or read, a chat
                     does not decrypt (every chat shares the history key,
                     so this is not skipped locally), or the hub
                     acknowledgements could not be read or recorded.
    vault-locked     The vault could not be unlocked.
    no-vault         No vault on this device.
    sign-failed      The vault could not sign a batch.
    request-failed   The hub could not be reached, answered outside the
                     route's contract, or the enrollment daemon issued no
                     token for it (Decided 2026-12-21); the batches before it are kept.
    not-served       The hub is a multi-tenant server.
    unauthorized     The hub refused the credential (401, 403), it could not
                     be renewed (sign in again), or this device has no
                     credential for the named hub.
    rate-limited     The hub's request limit refused a batch (429); the
                     batches before it are kept, and the next run sends the
                     rest. The message gives the hub's Retry-After as sent
                     (seconds or an HTTP date), and --json adds it as
                     "retryAfter". Decided 2026-12-18.
```

### Errors

The commands exit 0 on success and 1 on failure. A rejected bundle or a
failed export prints the reason on stderr; with `--json` it also prints
`{"error": {"code", "message"}}` on stdout (`write-failed` adds `sessionId`
and `writtenBeforeFailure`).

| Code                  | Command              | Meaning                                                                                               |
| --------------------- | -------------------- | ----------------------------------------------------------------------------------------------------- |
| `too-large`           | export, import       | The bundle would exceed, or exceeds, 2 GiB (checked before reading)                                   |
| `not-a-bundle`        | import               | The file does not start with `AHH1`                                                                   |
| `unsupported-version` | import               | A format version other than 2 (HBR8; 1 before it)                                                     |
| `truncated`           | import               | The file ends before the lengths it declares                                                          |
| `malformed`           | import               | Any other structural violation, including trailing bytes                                              |
| `wrong-recipient`     | import               | Sealed to another vault's identity key                                                                |
| `unknown-source`      | import               | Signed by a key other than this vault's identity key                                                  |
| `bad-signature`       | import               | The signature does not verify (the bundle was changed)                                                |
| `key-unwrap-failed`   | import               | The data key does not unwrap                                                                          |
| `bad-entry`           | import               | An entry fails its AEAD, its schema, or is a duplicate                                                |
| `vault-locked`        | export, import, sync | The vault could not be unlocked                                                                       |
| `no-vault`            | export, import, sync | No vault on this device                                                                               |
| `no-sessions`         | export               | No session matches the selection; no file is written                                                  |
| `output-exists`       | export               | `--output` exists and `--force` was not given                                                         |
| `invalid-argument`    | export, sync         | An unknown service, a `--since` that is not an RFC 3339 time, or (sync) a hub URL that does not parse |
| `sign-failed`         | export, sync         | The vault could not sign the bundle                                                                   |
| `store-error`         | export, import, sync | The history store could not be opened or read                                                         |
| `write-failed`        | import               | A session could not be written; the ones before it were                                               |
| `io-error`            | export, import       | The bundle file could not be read or written                                                          |

EXAMPLES:

```bash
# On the machine that ran the backfill
ah chat-history export --to-device workstation --output history.ahh

# On the workstation (any device of the same vault)
ah chat-history import history.ahh --dry-run
ah chat-history import history.ahh
```

### Review notes (2026-10-22)

- `status` redesigned from an operator report that its output read as a
  data dump: a summary per provider and account, then "Needs attention"
  grouped by remedy, one line per group, with no raw errors. Sizes, the
  FTS snapshot, per-context sync rows, raw errors and the frozen pre-HBR6
  cursors moved to the new `--details`. The JSON changes are additive;
  `backfillCursors` is marked deprecated but kept. Why the old output
  showed `(not listed)` and `complete=true` with `failures=1`:
  Chat-History-Sync-State.md §7.1.
- `reattribute` added (planned) as the remedy for conversations stored
  under two account emails and for an email change
  (Chat-History-Sync-State.md §6.5).
- Independent review (2026-10-22), against the code at `0c8507948d`: the
  re-import remedy takes the form `import_command` builds
  (`<browser_id>:<display_name>`, not a directory) and names another
  device when the source browser is there; the sign-in remedy has a
  non-Linux form, since `ah desktop login-session` runs only on Linux;
  kinds 2 and 3 are grouped by email across providers and a conversation
  is counted in one of them only; the detail view prints a concrete
  `reattribute` command per email of a conflicting conversation; profile
  lists use natural order; `--session` outside `--from` is refused; the
  example's fixtures use reserved domains only.

### Review notes (2026-10-23, implementation of HBR7)

- **Kinds 1 to 3.** The planned re-attribution command was dropped by
  operator decision (2026-10-23), so no remedy names a command that does
  not exist: kind 2 says the conversations come from an older release and
  points to `--details`, which lists the groups (their repair is a one-time
  procedure for stores written by older releases, specified separately);
  kind 3 keeps only the `list` command; kind 1 says nothing is synced for
  the new email until the change is resolved. The sweep still stops on an
  email change; re-keying by provider user id is to be specified later.
  `--details` § 5 prints no command.
- **Kind 1's `<old>`.** The page did not say where it comes from: §7.1
  records only the email the newest sweep resolved (`<new>`). It is the
  profile's recorded `providerEmails.<provider>`, which an email-change
  sweep leaves as it was; the line has a form for when none is recorded.
- **Kind 12** is shown only while the window is open (the remedy names a
  time that has otherwise passed).
- Wording the table leaves to the implementation: kind 7 without a known
  limit reads `did not finish in time` and its remedy omits `--timeout`;
  the off-Linux sign-in form of a group of two or more reads
  `Import each from a browser:`; kind 11 over several accounts names them
  joined by a comma and a space; the profiles in parentheses of kinds 1, 3
  and 12 are names only.

### Review notes (2026-10-23, spec revision after dropping re-attribution)

- **`reattribute` removed.** Operator decision of 2026-10-23: the command
  was a one-time fix for a historical bug and must not stay in the CLI
  surface. Its section, its subcommand line and its mentions are gone.
  The two cases it covered now have separate remedies. An email change at
  ChatGPT or Claude is re-keyed automatically
  (Chat-History-Sync-State.md §4.1.2, planned), which `backfill` reports
  as `accountRekeyed` with one text line. The wrong attributions that
  older releases stored are repaired once by
  `specs/Chat-History-Attribution-Repair.md` (superseded on 2026-10-25 and
  deleted by HBR8), outside the CLI.
- **Status.** Kind 1 keeps its first line. Its remedy (planned) says that
  the change could not be moved automatically, because the match is
  ambiguous once §4.1.2 exists. Kind 2's default line keeps the phase 1
  wording, which already points to `--details`. Detail section 5 gains a
  closing line naming the repair procedure, which goes when the procedure
  is retired. The procedure is not referred to from the default view: it
  is not a command, and it is retired once the operator's stores are
  repaired. The new detail section 8 and the JSON `accountRekeys` list
  recorded re-keys. A re-key is never an attention entry.

### Review notes (2026-10-25, accounts keyed by provider id)

Operator decisions of 2026-10-25 (Chat-History-Sync-State.md §4.1 and its
review note of the same day), against `agents` at `9ab4047412`. Planned
for HBR8; the code still prints the HBR7 output.

- **Accounts are keyed by provider account id** and shown by their label.
  Two accounts with one label are told apart by the last six characters
  of their ids; an archive account of the one-time migration is shown as
  archived and never needs attention.
- **`backfill`:** `accountRekeyed` and its text line are removed with the
  re-key; each sweep entry gains `accountKey`. A sweep without a valid
  account id ends `account-id-unavailable`, and one whose account changes
  ends `account-changed`.
- **`status`:** kinds 1 (`account-email-changed`), 2
  (`conflicting-accounts`) and 3 (`unconfirmed-account`) are removed, the
  others renumbered, and `account-unknown` becomes
  `account-id-unavailable`, with `account-changed` added among the
  retries. Detail section 5 lists conversations under two accounts and no
  longer names the repair procedure; sections 7 (legacy cursors) and 8
  (account email changes) are removed. The JSON loses `accountRekeys`,
  `backfillCursors`, `confirmed` and `accountSource`, and gains account
  keys. The legacy outcome mapping for pre-HBR7 outcomes is removed.
- **`export` and `import`:** entries carry the account key and label, as
  bundle format version 2; version 1 is refused (`unsupported-version`).
  This resolves Chat-History-Sync-State.md §10 question 8.

### Review notes (2026-10-25, implementation of HBR8)

- **`byAccount`** was left open ("per (provider, account key), with the
  label"): it is a list of `{provider, accountKey, accountEmail, sessions}`,
  with sessions that carry no account key (coding sessions, other
  providers) under a null key.
- **A signed-out page** whose session gives no account id at all is
  `signed-out` (kind 1), not `account-id-unavailable`: the host checks the
  login again before it answers (Chat-History-Sync-State.md, review note of
  the same day). Kind 2 is a signed-in session without a valid id.
- **Labels that collide** are told apart among the live accounts of a
  provider; an archive account is already marked `(archived)`.
