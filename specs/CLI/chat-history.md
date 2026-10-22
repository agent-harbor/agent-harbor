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
  status     Store statistics and per-(provider, profile) backfill cursors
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
`export` and `import` in full.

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
         skippedExistingCount counts only conversations already read and
         unchanged; a queued conversation the sweep did not read is in
         deferredCount, never skipped.
```

A sweep for which no account email can be resolved (from the provider
session or the profile's recorded email) ends `error`
(`account identity unknown`) and records nothing; so does a sweep whose
provider user id is recorded under another email (an email change,
Chat-History-Sync-State.md §4.1 and §10, question 5). A sweep whose
account's throttle window is open is not started and is reported
`throttled` with that window's `retryNotBefore`, whichever profile of the
account opened it.

### ah chat-history status

```text
ah chat-history status [--json]
```

Besides the totals, the per-provider storage sizes and the
`chat_backfill_cursors` rows, `status` reports what the store knows of every
listed conversation, per provider, account and account context
(Chat-History-Sync-State.md §7):

```text
  JSON: {..., "syncState": [{"provider", "account" ("email:<email>", or ""
         for rows no listing has adopted yet), "accountContext" (null for
         rows no listing has named), "listed", "byState": {"discovered",
         "fetched", "stale", "empty", "failed", "unreadable"}, "gone",
         "lastCompleteListingAt", "listingTrusted", "nextAttemptAt"}],
         "mergedDuplicates": {"<provider>": {"groupsMerged", "rowsRemoved"}},
         "conflictingAccountGroups"}
  Text: one line per block, naming the account by its email and the context
        as default, account <n> (ChatGPT) or workspace <n> (Claude), never by
        its id.
```

`mergedDuplicates` counts the duplicate sessions of one conversation that
this open of the store merged (Chat-History-Sync-State.md §6.3); every
command that opens the store also prints those counts on stderr.
`conflictingAccountGroups` counts conversations stored under two or more
account emails, which are never merged.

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
