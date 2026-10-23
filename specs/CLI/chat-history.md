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

GLOBAL OPTIONS
  --json     Emit machine-readable JSON (the same as each subcommand's --json).
```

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
           accountRekeyed    the email change this sweep re-keyed
                             (Chat-History-Sync-State.md §4.1.2; planned),
                             else null: {"from", "to" (the old and the new
                             email, lowercased), "sessionsMoved",
                             "conversationsMoved", "sessionsMerged"}
         skippedExistingCount counts only conversations already read and
         unchanged; a queued conversation the sweep did not read is in
         deferredCount, never skipped.
  Text: a sweep that re-keyed prints one more line under its own
         (planned):
           "    account email changed: <from> -> <to>; moved <c> conversations
           (<m> merged with copies already stored under <to>)"
         The clause in parentheses is printed only when <m> is not 0. One
         conversation reads "1 conversation".
```

A sweep for which no account email can be resolved (from the provider
session, or the profile's recorded email for that provider under the rules
of Chat-History-Sync-State.md §4.1.1) ends `error`
(`account identity unknown`) and records nothing. As implemented, so does
a sweep whose provider user id is recorded under another email: an email
change, reason `account-email-changed` (Chat-History-Sync-State.md §4.1).
Planned (§4.1.2): a ChatGPT or Claude sweep whose user id is recorded
unambiguously under one other email re-keys that account's stored rows to
the new email in one transaction, reports `accountRekeyed`, and continues.
Its outcome is that of the rest of the sweep. Only an ambiguous match
still ends `account-email-changed`. Gemini and Grok report no user id, so
for them a new email is a new account. A sweep whose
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
> ☐ Planned (HBR7, spec revision of 2026-10-23): kind 1's new remedy
> line, the closing line of detail section 5, detail section 8 and the
> JSON `accountRekeys`, each marked "(planned)" below.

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
account email) pairs among them, a session without an email counting as
the provider's "(no account recorded)". The coding-session clause is
omitted when there are none. The last successful sync is the newest
`last_success_at` over every profile (§7.1); "never" when there is none.

**Provider blocks.** One per provider that has a stored session, an
account or a profile outcome, in the order ChatGPT, Claude, Gemini, Grok,
headed by the provider's display name. Inside a block, one entry per
account, sorted by email; the "(no account recorded)" and "(account not
yet known)" entries come last. Each entry is two lines:

```text
  <email>   <S> conversations   last synced <time> | last synced: unknown
    signed in on <i> of <p> profiles · <state counts>
```

- `<S>` is the number of stored sessions of that provider and email.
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

Profiles whose account is not known are listed under "(account not yet
known)" with the same lines; their `<S>` is 0.

**Needs attention.** The heading `Needs attention (<k>)`, then one entry
per **group** (below), each a numbered first line saying what is wrong
and to whom, and an indented second line with the remedy. When nothing
needs attention the section is the single line `Nothing needs attention.`

A group is the set of `(provider, profile)` outcomes, accounts or
conversations that share a **kind** (the reason of
[Encrypted-Chat-History-Database.md](../Encrypted-Chat-History-Database.md)
§6.5 "Reasons", or one of the store kinds below), a provider and a remedy
command. Kinds 2 and 3, whose remedy names no provider, are grouped by
account email instead, across providers, and their first line gives the
count per provider. A conversation of an `unconfirmed-account` group is
not counted again in a `conflicting-accounts` group: an email no backfill
has confirmed is the one to look at first. Each group is printed once, however many rows it covers: a
reason shared by twenty profiles is one entry naming twenty profiles, and
no error text is repeated. Raw error messages, URLs and RPC codes are
never printed in the default output.

| Kind (order)              | First line                                                                                                                 | Remedy line                                                                                                                                                                                                                                                      |
| ------------------------- | -------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1 `account-email-changed` | `<Provider> account <old> now reports the email <new> (<profiles>); nothing is synced for it`                              | `It could not be moved to <new> automatically: the store's records of this account are ambiguous; see ah chat-history status --details` (planned; implemented: `Nothing is synced for <new> until the change is resolved; see ah chat-history status --details`) |
| 2 `conflicting-accounts`  | `<n> conversations are stored under two account emails (<Provider> <n>, …): <email>, <email>`                              | `These come from an older release; see ah chat-history status --details`                                                                                                                                                                                         |
| 3 `unconfirmed-account`   | `<n> conversations are stored under <email>, which no backfill has confirmed (<Provider> <n>, …; recorded via <profiles>)` | `If you don't recognise it: ah chat-history list --browser-profile <email>`                                                                                                                                                                                      |
| 4 `signed-out`            | `<n> <Provider> profiles are signed out: <profiles>`                                                                       | `Sign in to each: ah desktop login-session --service <p> --profile <profile>` (one profile: the literal command)                                                                                                                                                 |
| 4 `signed-out` (imported) | as above, for profiles whose `metadata.json` names a source browser                                                        | `Re-import each from its browser: ah browser-profiles import-cookies --profile <profile> --from "<browser>:<source profile>"`                                                                                                                                    |
| 5 `account-unknown`       | `<n> <Provider> profiles are signed in, but the provider did not name the account: <profiles>`                             | `Run the backfill again; if it persists, sign in again: ah desktop login-session --service <p> --profile <profile>`                                                                                                                                              |
| 6 `browser-unreachable`   | `<n> <Provider> profiles: couldn't start or connect to the browser (<limit>s limit): <profiles>`                           | `Retry: ah chat-history backfill --service <p> --browser-profile <list>; if it persists: ah health`                                                                                                                                                              |
| 7 `timed-out`             | `<n> <Provider> profiles: the backfill did not finish within <limit>s: <profiles>`                                         | `Retry with more time: ah chat-history backfill --service <p> --browser-profile <list> --timeout <2 × limit>`                                                                                                                                                    |
| 8 `listing-failed`        | `<n> <Provider> profiles: the provider did not return the conversation list: <profiles>`                                   | `Retry later: ah chat-history backfill --service <p> --browser-profile <list>`                                                                                                                                                                                   |
| 9 `store-error`           | `<n> <Provider> profiles: the history store could not be read or written: <profiles>`                                      | `See ah chat-history status --details`                                                                                                                                                                                                                           |
| 10 `host-error`           | `<n> <Provider> profiles: the backfill failed: <profiles>`                                                                 | `See ah chat-history status --details`                                                                                                                                                                                                                           |
| 11 `unreadable`           | `<n> <Provider> conversations of <email> could not be read after 5 attempts`                                               | `Try them again: ah chat-history backfill --service <p> --retry-unreadable`                                                                                                                                                                                      |
| 12 `throttled`            | `<Provider> account <email> is rate-limited until <time> (<profiles>); <d> conversations deferred`                         | `Nothing to do: the next backfill after <time> resumes`                                                                                                                                                                                                          |

Wording and ordering rules:

- Groups are ordered by the kind's number, then by provider (ChatGPT,
  Claude, Gemini, Grok), then by the first account email. Kinds 1–5 need
  the user; 6–10 a retry; 11 a deliberate retry; 12 only informs.
- The provider is its display name (`ChatGPT`, `Claude`, `Gemini`,
  `Grok`). Counts use the singular for one (`1 ChatGPT profile is signed
out`).
- **A profile** is shown as `<email> (<browser>, <profile name>)`: the
  account email first, the browser it was imported from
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
  today is not in a group. An outcome recorded by a release that did not
  record a reason (HBR3–HBR6) is mapped as §7.1 says and is shown without
  a limit or time.
- **The sign-in remedy** of kinds 4 and 5 always names the profile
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
- Kind 1's `<old>` is the profile's recorded `providerEmails.<provider>`
  (a sweep that stops for an email change records no email there, so it
  still holds the email of the sweep before); when none is recorded, or it
  equals `<new>`, the line starts
  `A <Provider> account now reports the email <new>`. `<new>` is the
  sweep's `last_account_email`.
- A `throttled` group is shown only while its window is open; once it has
  passed, the next backfill resumes and nothing needs attention.
- Conversations stored under two account emails (kind 2) come from
  releases before §4.1.1 (Chat-History-Sync-State.md). Their repair is the
  one-time procedure of
  [Chat-History-Attribution-Repair.md](../Chat-History-Attribution-Repair.md)
  for stores written by older releases, which is not part of the CLI.
  `--details` lists the groups and names the procedure (section 5). The
  default line is unchanged: it is one remedy line, and the procedure is
  not a command.
- An email change at ChatGPT or Claude that the store re-keys
  automatically (Chat-History-Sync-State.md §4.1.2, planned) forms no
  group: nothing is left for the user to do. Kind 1 remains for an
  ambiguous match only, and its message no longer suggests that the user
  can resolve it from the CLI (planned).

#### Example

Invented fixtures; times are local and "today" is 2026-10-22.

```text
$ ah chat-history status
Chat history: 814 conversations from 5 accounts, 41 coding sessions
Last successful sync: 09:14 (Claude, avery@example.test)

ChatGPT
  avery@example.test   479 conversations   last synced 09:02
    signed in on 2 of 6 profiles · 470 up to date · 498 waiting to be read · 6 empty · 3 failed, retrying after 10:00
  b.lee@example.org   1 conversation   last synced: unknown
    no profile signed in to it · 1 not yet confirmed by a listing
  (account not yet known)   0 conversations   last synced: unknown
    signed in on 0 of 3 profiles
Claude
  avery@example.test   311 conversations   last synced 09:14
    signed in on 3 of 6 profiles · 309 up to date · 2 unreadable
  b.lee@example.org   1 conversation   last synced: unknown
    no profile signed in to it · 1 not yet confirmed by a listing
  (account not yet known)   0 conversations   last synced: unknown
    signed in on 0 of 2 profiles
Gemini
  avery@example.test   22 conversations   last synced 2026-10-21 18:40
    signed in on 1 of 1 profile · 22 up to date
    rate-limited until 11:30; 14 conversations deferred

Needs attention (6)
  1. 2 conversations are stored under b.lee@example.org, which no backfill has confirmed (ChatGPT 1, Claude 1; recorded via profile-5)
     If you don't recognise it: ah chat-history list --browser-profile b.lee@example.org
  2. 7 ChatGPT profiles are signed out: avery@example.test (profile-3), avery@example.test (profile-4), avery@example.test (profile-12), avery@example.test (profile-15), profile-8, profile-9 and 1 more
     Sign in to each: ah desktop login-session --service chatgpt --profile <profile>
  3. 1 Claude profile is signed out: avery@example.test (Google Chrome "Personal", claude-minted)
     Re-import from its browser: ah browser-profiles import-cookies --profile claude-minted --from "Google Chrome:Personal"
  4. 4 Claude profiles: couldn't start or connect to the browser (30s limit): avery@example.test (profile-2), avery@example.test (profile-6), default, profile-7
     Retry: ah chat-history backfill --service claude --browser-profile profile-2,profile-6,default,profile-7; if it persists: ah health
  5. 2 Claude conversations of avery@example.test could not be read after 5 attempts
     Try them again: ah chat-history backfill --service claude --retry-unreadable
  6. Gemini account avery@example.test is rate-limited until 11:30 (profile-1); 14 conversations deferred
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
4. **Sync rows.** One line per (provider, account, account context): the
   context as `default`, `account <n>` (ChatGPT) or `workspace <n>`
   (Claude), never its id; `known=<n>` (rows not gone), the body states,
   `gone=`, the last complete listing and `listing order untrusted` when
   so. Rows no listing has named are one line per account labelled
   `not yet seen in a listing`, which replaces the old `(not listed)`.
5. **Conversations under two account emails.** One line per group: the
   provider, the provider conversation id, and for each of its sessions
   the session id, account email (or `no email`), profile and
   `updated_at`, as
   `<session id> (<email | no email>, <profile>, <updated_at>)`, joined
   by a semicolon and a space. No command is printed: the repair is
   the one-time procedure for stores written by older releases. When the
   section lists a group, it ends with the line (planned)
   `Repair: the one-time procedure in specs/Chat-History-Attribution-Repair.md of the Agent Harbor repository`.
   That line is removed in the revision that retires the procedure
   (Chat-History-Attribution-Repair.md §7).
6. **Open-time maintenance.** The duplicate merge of this open
   (`mergedDuplicates`), per provider.
7. **Pre-HBR6 cursors.** Under the heading `Legacy backfill cursors
(written by releases before HBR6; no longer updated)`: per row,
   `tail reached once=<yes|no>`, `failures before HBR6=<n>`, and the
   first line of `last_error`, with `last_sync_started_at`. Omitted when no
   row has a non-default value in these columns. Their values can
   disagree with each other and with the sweeps above (a tail reached by
   an old sweep and a failure recorded by a later old sweep); the heading
   says why, and the default output never uses them.
8. **Account email changes** (planned). One line per row of
   `chat_account_rekeys` (Chat-History-Sync-State.md §4.1.2), newest
   first, as
   `<Provider> <from> -> <to> at <time> (via <profile>): moved <c> conversations, <s> sessions, merged <m>`.
   Omitted when there are none.

#### JSON

```text
  JSON (existing, unchanged): {"totalSessions", "totalUncompressedBytes",
         "totalCompressedEncryptedBytes", "byProvider", "byProfile",
         "byAccount", "ftsSnapshotDocuments", "ftsSnapshotCoveredUpTo",
         "backfillCursors", "storageByProvider", "syncState",
         "mergedDuplicates", "conflictingAccountGroups"}
       syncState: [{"provider", "account" ("email:<email>", or "" for rows
         no listing has adopted yet), "accountContext" (null for rows no
         listing has named), "listed" (rows not gone, whether or not a
         listing named them), "byState": {"discovered", "fetched",
         "stale", "empty", "failed", "unreadable"}, "gone",
         "lastCompleteListingAt", "listingTrusted", "nextAttemptAt"}]
       backfillCursors: the pre-HBR6 columns, as before; deprecated: kept
         for existing readers, no longer updated, and removable only by a
         later revision of this page.

  JSON (added): {
    "summary": {
      "chatConversations", "codingSessions", "lastSuccessfulSyncAt",
      "lastSuccessfulSync": {"provider", "accountEmail", "profileName"} | null,
      "accounts": [{"provider", "accountEmail" (null: no account
        recorded / not yet known), "storedConversations",
        "lastSyncedAt", "profiles": ["<profileName>"], "signedInProfiles",
        "states": {"upToDate", "waiting", "empty", "failed", "unreadable",
                   "notYetConfirmed"}, "gone", "nextAttemptAt",
        "throttledUntil", "deferredCount", "confirmed" (a backfill has
        resolved this account, §7.1)}]},
    "profiles": [{"provider", "profileName", "accountEmail",
      "accountSource" ("sweep" | "metadata" | null), "browser":
      {"browser", "profile"} | null, "lastOutcome", "lastReason",
      "lastOutcomeAt", "lastSuccessAt", "timeoutSecs", "throttledUntil",
      "deferredCount", "errorDetail"}],
    "attention": [{"kind", "provider", "count", "profiles":
      [{"profileName", "accountEmail", "browser"}], "accounts":
      ["<email>"], "until", "timeoutSecs", "remedy": {"text", "command"
      (the command line with <profile> where it is per profile)}}],
    "conflictingAccounts": [{"provider", "providerConversationId",
      "sessions": [{"sessionId", "accountEmail", "profileName",
      "updatedAt"}]}],
    "accountRekeys" (planned): [{"provider", "from", "to" (emails),
      "rekeyedAt", "profileName", "sessionsMoved", "conversationsMoved",
      "sessionsMerged"}]}
```

`attention` is in the order and grouping of the text output; its `kind`
values are the table's. `mergedDuplicates` counts the duplicate sessions
of one conversation that this open of the store merged
(Chat-History-Sync-State.md §6.3); every command that opens the store also
prints those counts on stderr. `conflictingAccountGroups` is the number of
entries of `conflictingAccounts`.
`accountRekeys` (planned) lists the automatic re-keys of email changes
(Chat-History-Sync-State.md §4.1.2), the same rows as detail section 8. A
re-key is never an `attention` entry.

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
  conversation and account email, whatever its profile, and an entry whose
  session id a duplicate merge retired updates the session it was merged
  into (Chat-History-Sync-State.md §6.4). An entry that matches no session
  but whose session id, or provider, profile and conversation, another
  account's session holds is skipped as account-conflict, in a dry run too.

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

### Errors

Both commands exit 0 on success and 1 on failure. A rejected bundle or a
failed export prints the reason on stderr; with `--json` it also prints
`{"error": {"code", "message"}}` on stdout (`write-failed` adds `sessionId`
and `writtenBeforeFailure`).

| Code                  | Command | Meaning                                                             |
| --------------------- | ------- | ------------------------------------------------------------------- |
| `too-large`           | both    | The bundle would exceed, or exceeds, 2 GiB (checked before reading) |
| `not-a-bundle`        | import  | The file does not start with `AHH1`                                 |
| `unsupported-version` | import  | A format version other than 1                                       |
| `truncated`           | import  | The file ends before the lengths it declares                        |
| `malformed`           | import  | Any other structural violation, including trailing bytes            |
| `wrong-recipient`     | import  | Sealed to another vault's identity key                              |
| `unknown-source`      | import  | Signed by a key other than this vault's identity key                |
| `bad-signature`       | import  | The signature does not verify (the bundle was changed)              |
| `key-unwrap-failed`   | import  | The data key does not unwrap                                        |
| `bad-entry`           | import  | An entry fails its AEAD, its schema, or is a duplicate              |
| `vault-locked`        | both    | The vault could not be unlocked                                     |
| `no-vault`            | both    | No vault on this device                                             |
| `no-sessions`         | export  | No session matches the selection; no file is written                |
| `output-exists`       | export  | `--output` exists and `--force` was not given                       |
| `invalid-argument`    | export  | An unknown service or a `--since` that is not an RFC 3339 time      |
| `sign-failed`         | export  | The vault could not sign the bundle                                 |
| `store-error`         | both    | The history store could not be opened or read                       |
| `write-failed`        | import  | A session could not be written; the ones before it were             |
| `io-error`            | both    | The bundle file could not be read or written                        |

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
  [Chat-History-Attribution-Repair.md](../Chat-History-Attribution-Repair.md),
  outside the CLI.
- **Status.** Kind 1 keeps its first line. Its remedy (planned) says that
  the change could not be moved automatically, because the match is
  ambiguous once §4.1.2 exists. Kind 2's default line keeps the phase 1
  wording, which already points to `--details`. Detail section 5 gains a
  closing line naming the repair procedure, which goes when the procedure
  is retired. The procedure is not referred to from the default view: it
  is not a command, and it is retired once the operator's stores are
  repaired. The new detail section 8 and the JSON `accountRekeys` list
  recorded re-keys. A re-key is never an attention entry.
