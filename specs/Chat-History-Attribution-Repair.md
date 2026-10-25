<!-- cspell:words readonly ascii downcase reattribute -->

# Chat History Attribution Repair: A One-Time Procedure

**Status:** ❌ Superseded (2026-10-25), never run. The operator decided
on 2026-10-25 to key chat-history accounts by the provider's account id;
the one-time
[Chat-History-Account-Key-Migration.md](./Chat-History-Account-Key-Migration.md)
converts the operator's stores to that key and repairs these wrong
attributions in the same pass (its `repair` rules). Do not run this
procedure. The page is kept unchanged below only because HBR7's rehearsal
test (`e2e_attribution_repair_procedure_repairs_a_store_written_by_ah`)
extracts its script, and the HBR7 `status` names it; HBR8 deletes this
page together with that test and that line.  
**Related Specs:** [`Chat-History-Sync-State.md`](./Chat-History-Sync-State.md)
(§4.1.1 the defects, §4.1.2 email changes, §6.3 the duplicate merge, §7.1
status), [`CLI/chat-history.md`](./CLI/chat-history.md) (status kinds 2 and 3)  
**Milestone:** HBR7 in [milestones/2026-10-18-History-Backfill-Robustness.milestones.org](../milestones/2026-10-18-History-Backfill-Robustness.milestones.org)

This document can be reviewed on its own. The manager runs the procedure
with the operator. Every command is given in full, and every check is
read-only and runs on a copy. The one write happens in one transaction with
the daemon stopped, after a backup. A section number with a dot (§4.1.1,
§6.3) is a section of Chat-History-Sync-State.md. A whole number (§1 to §8)
is a section of this document.

## 1. What it repairs

Releases before HBR7 resolved a sweep's account email through a fallback
chain with three defects (Chat-History-Sync-State.md §4.1.1): the
cross-provider fallback to the profile's top-level `email`, a fallback
result written back as `providerEmails.<provider>`, and a recorded email
that outlived the session it described. Each defect can store a
conversation under an email that the provider never reported for it.
`ah chat-history status` shows the result in two ways:

- **kind 2:** "stored under two account emails". The same conversation is
  held under the email it belongs to and under a wrong one;
- **kind 3:** "stored under `<email>`, which no backfill has confirmed".
  A wrong email holds conversations that have no copy elsewhere.

HBR7 stops new wrong attributions (§4.1.1 as implemented). It does not move
the stored ones: the store never decides on its own that a conversation
belongs to another account (§6.3). The `ah chat-history reattribute` command
that was planned for this was dropped on 2026-10-23 by operator decision.
The repair was a one-time fix for a historical bug and does not belong in
the CLI. This procedure replaces that command for the stores that need it.

It handles one **(provider, wrong email)** pair per run, optionally narrowed
to one profile. It does not handle:

- **An email change with a recorded provider user id.** When the checks
  (D2) show a listing of the wrong email that has a provider user id,
  §4.1.2 re-keys it automatically on the next ChatGPT or Claude sweep, with
  every safeguard of that section. The apply step refuses such a pair.
- **A conversation stored under three or more emails** (D1 shows more than
  one other email). Decide each email separately; this procedure moves one
  email to one other email.
- **A store whose `status` shows kind 1** (an email change that could not be
  re-keyed). That is §10 question 9 of Chat-History-Sync-State.md.

## 2. Parameters

Every address and profile name is a parameter. None is written in this
document, in the script or in the milestone. The milestone records only
counts and the classes the checks print. The examples use invented
fixtures.

| Parameter    | Meaning                                                                                 |
| ------------ | --------------------------------------------------------------------------------------- |
| `--db`       | The database: a copy for the checks, the live file for `apply`                          |
| `--provider` | `chatgpt`, `claude`, `gemini` or `grok`                                                 |
| `--wrong`    | The email the sessions are stored under now, lowercase                                  |
| `--right`    | The email they belong to, lowercase; chosen in step 3, required by `counts` and `apply` |
| `--profile`  | Optional: only sessions recorded through this managed profile (status kind 3 names it)  |
| `--expected` | `apply` only: the number of sessions that step 3 decided to move                        |
| `--metadata` | `d3` only: the profile's `metadata.json`                                                |
| `--out`      | `backup` only: the backup file to create                                                |

The database is the history store, `daemon.sqlite` (`AH_DAEMON_DB_PATH`,
else `$AH_HOME/daemon.sqlite`, else the platform default). Its routing
columns are plaintext and its content is sealed, so every check reads
plaintext columns only and needs no vault unlock. The script rejects any
value outside its grammar (a lowercase email, a provider name, a profile
name of `[A-Za-z0-9._@+-]`, a number) before it reaches SQL, and binds the
values as parameters.

## 3. The steps

1. **Back up.** Stop the Agent Harbor daemon and every running `ah`
   command on the device. Confirm that no process holds the database
   (`fuser "$DB"` prints nothing). Then:

   ```sh
   sh repair.sh backup --db "$DB" --out "$BACKUP"     # mode 0600, integrity_check ok
   cp -p "$PROFILE_DIR/metadata.json" "$BACKUP.metadata.json"
   cp -p "$BACKUP" "$COPY"                             # the checks run on this copy
   ```

   `backup` refuses an existing `--out`, runs SQLite's online backup
   (`.backup`), checks the result with `PRAGMA integrity_check`, and
   compares the row counts of `chat_sessions` and three sync tables with the live file, so a
   writer that was still running is noticed. The daemon may run again once
   the copy exists: the checks read only the copy and the profile's
   metadata.

2. **Check (D1 to D4).** The checks are read-only. D1 and D2 open the copy
   with `sqlite3 -readonly`, and D3 reads `metadata.json`. D4 is a look at a
   provider page by the operator. Run them in order, because D4 can change
   what D3 reads. Each check is defined in §4.

   ```sh
   sh repair.sh d1 --db "$COPY" --provider "$P" --wrong "$WRONG" [--profile "$PROFILE"]
   sh repair.sh d2 --db "$COPY" --provider "$P" --wrong "$WRONG" [--right "$RIGHT"] [--profile "$PROFILE"]
   sh repair.sh d3 --metadata "$PROFILE_DIR/metadata.json" --wrong "$WRONG" [--right "$RIGHT"]
   ah desktop login-session --service "$P" --profile "$PROFILE"   # D4, §4
   ```

3. **Decide** from the results, using the table of §5. The decision is
   either _no change_, or _apply_ with a `--right` email and a `--profile`
   or none. Its `--expected` is the "selected sessions" count of D1 for that
   selection. Record the decision and the check classes in the milestone.

4. **Apply**, with the daemon stopped and every `ah` command stopped:

   ```sh
   sh repair.sh backup --db "$DB" --out "$BACKUP2"   # the store as it is just before the change
   sh repair.sh counts --db "$DB" --provider "$P" --wrong "$WRONG" --right "$RIGHT" > before.txt
   sh repair.sh d1 --db "$DB" --provider "$P" --wrong "$WRONG" [--profile "$PROFILE"]  # same summary as on the copy?
   sh repair.sh apply --db "$DB" --provider "$P" --wrong "$WRONG" --right "$RIGHT" \
       --expected "$N" [--profile "$PROFILE"]
   sh repair.sh counts --db "$DB" --provider "$P" --wrong "$WRONG" --right "$RIGHT" > after.txt
   ```

   If D1's summary on the live file differs from the copy's, the store has
   changed since the checks. Stop and go back to step 1. `apply` makes every
   change of §6 in one `BEGIN IMMEDIATE` transaction. It first prints its
   guards and refuses, writing nothing, unless all of them hold: the
   selection has exactly `--expected` sessions, it is not empty, and no
   listing of the wrong email recorded a provider user id. sqlite3 runs with
   `-bail`, so any failed statement ends the process. The open transaction
   is then rolled back.

   Then, only if D3 classified `providerEmails.<provider>` as `wrong`,
   remove that entry from the profile's `metadata.json` (keep the file's
   mode; leave every other field):

   ```sh
   jq --arg p "$P" 'del(.providerEmails[$p])' "$PROFILE_DIR/metadata.json" > "$PROFILE_DIR/metadata.json.new" \
     && chmod --reference="$PROFILE_DIR/metadata.json" "$PROFILE_DIR/metadata.json.new" \
     && mv "$PROFILE_DIR/metadata.json.new" "$PROFILE_DIR/metadata.json"
   ```

   The top-level `email` is not changed, since no HBR7 binary reads it
   (§4.1.1).

5. **Verify.** See §6 "Verification". The daemon may run again after the
   first `ah chat-history status` of the verification.

6. **Keep the backups** (`$BACKUP`, `$BACKUP2` and the metadata copies)
   until the verification has passed, including its backfill. They hold
   the same data as the store and are protected the same way (mode `0600`,
   on the same disk). Then delete them and the copy. **Rollback**, at any
   point before they are deleted: stop the daemon, remove `$DB-wal` and
   `$DB-shm`, copy `$BACKUP2` over `$DB`, and restore `metadata.json` from
   its copy. Nothing may open the database between the first two steps.

## 4. The checks

**D1: duplicate conversations under another email.** For each selected
session (a chat session of the provider whose `account_email` is the
wrong email, optionally recorded through `--profile`), D1 lists every
session of the same conversation. A conversation is the provider plus the
conversation id, with the bare Gemini form, as in §6.3. Each session is
printed with its email, profile, `updated_at` and whether it has a source
capture. Then a summary: the selected sessions, how many have a copy under
another email and how many do not, and which other emails hold copies, with
the number of conversations under each. A copy under exactly one other
email is the strongest evidence of the right email: the provider listed
that conversation for that account. These are the groups that status kind 2
shows.

**D2: when they were written.** D2 reads the per-profile outcome columns
that HBR7 adds to `chat_backfill_cursors` (§7.1), so the copy must come
from a store that an HBR7 `ah` has opened. On an older store it stops with
`no such column`. For each selected session: `created_at`,
`updated_at` and `last_synced_at`, the key and body state of its sync row,
and how many listing rows name it. Then the `chat_sync_accounts` rows of
the wrong email: their contexts, whether a provider user id was recorded
(yes or no, never the value), and when they last listed. Then each
profile's newest sweep for the provider: its time, reason and last success,
and the email it resolved, as a class (`wrong`, `right`, `other`, `none`).
`last_synced_at` is the time of the sweep that wrote the session. If it
falls in a sweep by a release before HBR7, the §4.1.1 defects can explain
the wrong email. If it is after HBR7 was installed on the device, they
cannot: the email was reported by the provider then. A listing with a user
id means a sweep listed the account under that email, and the case belongs
to §4.1.2 (§1).

**D3: the profile's recorded emails, classified.** D3 reads the profile's
`metadata.json` and prints, for the top-level `email` and for each
`providerEmails.<provider>`, one class: `wrong`, `right` (when `--right`
is given), `other` or `absent`. It never prints a value. The wrong email in
the top-level `email` or in another provider's entry is the cross-provider
fallback, and in this provider's own entry it is a recorded fallback or a
recorded old session. `absent` everywhere means the current metadata does
not explain it. The metadata may have changed since then: HBR7's
`import-cookies`, `copy-cookies` and `login-session` clear the entries of
the sessions they replace. In that case compare the backup's metadata, and
weigh D1 and D2 more.

**D4: which account the profile is signed in to.** The operator runs
`ah desktop login-session --service <provider> --profile <profile>` (on
Linux; elsewhere the profile's browser), reads which account the provider
page shows as signed in, and closes the window without signing in or out.
The result is one class: signed in as the `--right` candidate, signed in as
the wrong email, signed in as another account, or signed out. D4 is the
only check that contacts a provider. It is the operator's action, not the
manager's. A login completed in that window clears
`providerEmails.<provider>` (§4.1.1), which is why D3 runs first. A profile
whose session the provider rejects may be logged out by the page itself
(`issues/2026-10-22-loading-a-provider-page-with-a-rejected-session-lets-the-web-app-log-the-profile-out.org`).
D4 shows the account now, which need not be the account when the sessions
were written. D2's times say how far back that is.

## 5. Deciding

The first row that matches decides:

| Checks                                                                                                                                                                                 | Decision                                                                     |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------- |
| D2: a listing of the wrong email recorded a provider user id                                                                                                                           | No change. §4.1.2 applies; `apply` refuses it anyway                         |
| The operator recognises the wrong email as their own account at this provider, or D4 shows the profile signed in as the wrong email                                                    | No change. It is a real account. A backfill through that profile confirms it |
| D1: more than one other email holds copies                                                                                                                                             | No change by this procedure (§1); record it                                  |
| D1: every selected session has a copy under one other email `E`, and D2's times are before HBR7 on the device                                                                          | Apply with `--right E`                                                       |
| D1: some or no selected sessions have a copy; D3 shows the cross-provider fallback (`wrong` in `email` or in another provider's entry); D4 or D1 names `E`; D2's times are before HBR7 | Apply with `--right E`, narrowed by `--profile` to the profile D3 read       |
| Anything else                                                                                                                                                                          | No change. Keep the backup and record the case for the operator              |

"Before HBR7 on the device" means earlier than the first sweep on that
device by a release that contains §4.1.1 as implemented. The operator knows
the install time, and D2 shows the first sweep after it.

## 6. What `apply` changes

In one `BEGIN IMMEDIATE` transaction, with `PRAGMA foreign_keys = OFF`
(listing rows are moved explicitly, as the store's own `rekey_sync_row`
moves them). Here `KW` is `email:<wrong>`, `KR` is `email:<right>`, and the
selection is as in D1:

1. **Sync rows** of `KW`. Those that link a selected session:
   - **Without a `KR` row for the conversation:** re-keyed to `KR`. Their
     listing rows follow. The envelope is set to NULL, because it is sealed
     under the account key (§4.2) and the next listing writes it again. A
     `fetched` or `empty` row becomes `stale`, with
     `fetched_remote_updated_at` NULL.
   - **With a `KR` row (a kind 2 group):** the `KR` row is kept, with its
     envelope and context, and takes the `KW` row's listing rows where it
     has none for the same profile and context. The `KW` row is deleted. A
     `KR` row that links no session links the selected one. The `KR` row
     becomes `stale` (from `fetched`, `empty` or `discovered`), with
     `fetched_remote_updated_at` NULL.
   - **`KW` rows that link no session** (listed under the wrong key and
     never read) are deleted with their listing rows when only the
     selection's profiles listed them: every profile without `--profile`,
     else only that profile. They hold no content, only an envelope and
     listing state written under the wrong key, and the right account's
     next listing writes them again. Without this, the wrong account would
     stay in `status` with conversations "waiting to be read" that no
     sweep ever reads. A row that another profile also listed is kept.
2. **Sessions:** `chat_sessions.account_email` of each selected session
   becomes the right email. Nothing else in the row changes. The sealed
   payload is not opened (§6 "What stays wrong until the next read").
3. **The wrong account's state:** its `chat_sync_accounts` and
   `chat_sync_account_throttle` rows for the provider are deleted when it
   has no sync row left. Its listing progress described listings of the
   right account under the wrong key, and the next listing of `KR` covers
   it.
4. **Profile outcomes:** a `chat_backfill_cursors.last_account_email` equal
   to the wrong email, for the provider and the selected profile, becomes
   NULL. The next sweep of that profile records what the provider reports
   (Chat-History-Sync-State.md §7.1).

It prints the sessions moved, the sync rows re-keyed, the sync rows joined
to a `KR` row and the session-less rows dropped, and commits.

**At the next open of the store.** Any `ah` command, including the
verification's `status`, runs the open-time maintenance (§6.3). In a kind 2
group, the selected session and the `KR` copy now have one email. They are
merged by the §6.3 precedence: an `ah ask` row first, then the captured
row, then the newer row, then the smaller id. Merging cleans the loser's
blind index, aliases the loser's id to the winner and clears the FTS
snapshot. The seeding links any session left without a sync row. Nothing
has to be merged by hand.

**What stays wrong until the next read.** The sealed payload holds the
email the sweep recorded (`extra_metadata.account_email`), and a decrypted
session reads that value before the column (`decrypt_session_row`). Until
the conversation is read again, `ah chat-history show` and an export
therefore still carry the wrong email. The rows that `apply` made `stale`
are queued for that read. The next backfill of the right account writes
the body through `upsert_session` with the right email. A conversation
deleted at the provider can no longer be read, so it keeps the wrong email
in its sealed payload, and only the plaintext column says the right one.
Do not export the moved sessions to another device before the
verification's backfill has read them.

### Verification

1. `after.txt` against `before.txt`: the wrong email's sessions for the
   provider fell by `--expected`, and the right email's rose by the same
   number. A count of zero prints no line. The wrong email's sync and
   listing rows are gone, or reduced by exactly the rows `apply` reported. "Groups under two or more emails"
   fell by the number of kind 2 groups repaired.
2. `ah chat-history status --json` (the first open, which merges):
   `mergedDuplicates.<provider>.rowsRemoved` is at least the number of
   selected sessions that had a copy (D1). It is more when such a group also
   held sessions without an email, which join it (§6.3). `conflictingAccounts` contains none of the
   repaired conversations, and `conflictingAccountGroups` equals the number
   of entries left.
3. `ah chat-history status`: "Needs attention" has no kind 2 entry naming
   the repaired groups, and no kind 3 entry for the wrong email at this
   provider. `ah chat-history status --details` section 5 does not list
   them.
4. The operator runs `ah chat-history backfill --service <provider>
--browser-profile <a profile signed in to the right email> --full-listing`.
   The full listing reaches old conversations past the watermark early stop
   (§5.2). Afterwards the right email's entry in `status` shows nothing
   "waiting to be read" from the moved rows. A moved row that is now
   `failed` or `unreadable` was deleted at the provider (above).
5. Only then delete the backups (step 6).

Record in the milestone: the provider, the check classes, the decision, the
counts `apply` printed and the verification results. Record no address,
profile name or conversation id.

## 7. Retirement

The procedure is retired when every kind 2 and kind 3 entry that came from
an older release on the operator's stores has been repaired, or has been
decided to be a real account. The milestone records that date, and this
document's status becomes "❌ Retired (date)". It stays in the repository as
the record of what was changed. No Agent Harbor release ships the script,
and no part of the product runs it. The one reference from the product,
the closing line of `status --details` section 5 (CLI/chat-history.md),
is removed in the same revision that retires the procedure.

## 8. The script

`repair.sh`, POSIX `sh`, needing `sqlite3` (3.32 or later, for
`.parameter`) and `jq`. Where they are not installed, run it as
`nix shell nixpkgs#sqlite nixpkgs#jq -c sh repair.sh …`. The manager
copies it out of this document into a scratch directory. It was dry-run
on an invented fixture with the store's table layout, in WAL mode, with
sqlite3 3.51 (review of 2026-10-23). Every read-only command left the copy
byte-identical. `apply` refused a wrong `--expected`, an empty selection
and a pair with a recorded user id, and each refusal left the file
byte-identical. The decided run and a run narrowed by `--profile` moved
exactly the selection, and a second `apply` refused. The HBR7 test
`e2e_attribution_repair_procedure_repairs_a_store_written_by_ah` rehearses
it, extracted verbatim from this section, on a store written by the real
`ah`, and must pass before the operator run.

```sh
#!/bin/sh
# One-time chat-history attribution repair. Not part of any Agent Harbor
# release. Procedure, decisions and verification:
# specs/Chat-History-Attribution-Repair.md (agent-harbor repository).
set -eu

die() { printf 'repair: %s\n' "$*" >&2; exit 2; }

DB='' PROVIDER='' WRONG='' RIGHT='' PROFILE='' EXPECTED='' METADATA='' OUT=''
CMD=${1:-}; [ -n "$CMD" ] || die "usage: repair.sh backup|d1|d2|d3|counts|apply [options]"
shift
while [ $# -gt 0 ]; do
  [ $# -ge 2 ] || die "option $1 needs a value"
  case $1 in
    --db) DB=$2 ;; --provider) PROVIDER=$2 ;; --wrong) WRONG=$2 ;;
    --right) RIGHT=$2 ;; --profile) PROFILE=$2 ;; --expected) EXPECTED=$2 ;;
    --metadata) METADATA=$2 ;; --out) OUT=$2 ;;
    *) die "unknown option $1" ;;
  esac
  shift 2
done

# Every value that reaches SQL is checked against a grammar without quotes,
# so it can only be a literal (it is still bound as a parameter).
email_ok() { printf '%s' "$1" | grep -Eqx '[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}'; }
[ -z "$WRONG" ] || email_ok "$WRONG" || die "--wrong must be a lowercase email"
[ -z "$RIGHT" ] || email_ok "$RIGHT" || die "--right must be a lowercase email"
[ -z "$WRONG" ] || [ "$WRONG" != "$RIGHT" ] || die "--wrong and --right are the same"
[ -z "$PROFILE" ] || printf '%s' "$PROFILE" | grep -Eqx '[A-Za-z0-9._@+-]+' || die "bad --profile"
[ -z "$EXPECTED" ] || printf '%s' "$EXPECTED" | grep -Eqx '[0-9]+' || die "bad --expected"
case $PROVIDER in ''|chatgpt|claude|gemini|grok) ;; *) die "bad --provider" ;; esac

need() { for v in "$@"; do eval "[ -n \"\${$v}\" ]" || die "missing --$(printf '%s' "$v" | tr 'A-Z' 'a-z')"; done; }

# sqlite3 with the parameters bound; $1 is -readonly or empty.
sql() {
  mode=$1; shift
  sqlite3 -bail $mode \
    -cmd ".parameter set :provider '$PROVIDER'" \
    -cmd ".parameter set :wrong '$WRONG'" \
    -cmd ".parameter set :right '$RIGHT'" \
    -cmd ".parameter set :profile '$PROFILE'" \
    -cmd ".parameter set :expected '${EXPECTED:-0}'" \
    -cmd ".mode list" -cmd ".separator ' | '" \
    "$DB"
}

BARE="CASE WHEN provider = 'gemini' AND substr(provider_conversation_id, 1, 2) = 'c_'
      THEN substr(provider_conversation_id, 3) ELSE provider_conversation_id END"
# The sessions the checks and the apply step are about.
SEL="SELECT session_id, $BARE AS cid FROM chat_sessions
     WHERE session_kind = 'chat' AND provider = :provider
       AND provider_conversation_id IS NOT NULL AND lower(account_email) = :wrong
       AND (:profile = '' OR profile_name = :profile)"

case $CMD in
backup)
  need DB OUT
  case $OUT in *\'*) die "--out must not contain a quote" ;; esac
  [ ! -e "$OUT" ] || die "$OUT exists"
  (umask 077; sqlite3 -bail -readonly "$DB" ".backup '$OUT'")
  [ "$(sqlite3 -readonly "$OUT" 'PRAGMA integrity_check;')" = ok ] || die "backup fails integrity_check"
  for t in chat_sessions chat_sync_conversations chat_sync_listings chat_sync_accounts; do
    a=$(sqlite3 -readonly "$DB" "SELECT count(*) FROM $t;")
    b=$(sqlite3 -readonly "$OUT" "SELECT count(*) FROM $t;")
    [ "$a" = "$b" ] || die "$t: $a rows live, $b in the backup (is a writer running?)"
    printf '%s: %s rows\n' "$t" "$a"
  done ;;

d1) # Duplicate conversations under another email.
  need DB PROVIDER WRONG
  sql -readonly <<EOF
SELECT '-- groups: provider conversation id | session | email | profile | updated_at | captured';
WITH sel AS ($SEL)
SELECT s.cid_g, c.session_id, coalesce(lower(c.account_email), '(none)'), c.profile_name,
       c.updated_at, CASE WHEN c.encrypted_source_blob IS NULL THEN 'no' ELSE 'yes' END
FROM (SELECT DISTINCT cid AS cid_g FROM sel) s
JOIN (SELECT *, $BARE AS cid FROM chat_sessions
      WHERE session_kind = 'chat' AND provider = :provider AND provider_conversation_id IS NOT NULL) c
  ON c.cid = s.cid_g
ORDER BY s.cid_g, c.session_id;
SELECT '-- summary';
WITH sel AS ($SEL),
others AS (SELECT $BARE AS cid, lower(account_email) AS email FROM chat_sessions
           WHERE session_kind = 'chat' AND provider = :provider AND provider_conversation_id IS NOT NULL
             AND account_email IS NOT NULL AND lower(account_email) <> :wrong)
SELECT 'selected sessions', count(*) FROM sel
UNION ALL SELECT 'with a copy under another email', count(*) FROM sel WHERE cid IN (SELECT cid FROM others)
UNION ALL SELECT 'with no copy under another email', count(*) FROM sel WHERE cid NOT IN (SELECT cid FROM others);
SELECT '-- other emails holding a copy: email | conversations';
WITH sel AS ($SEL)
SELECT lower(c.account_email), count(DISTINCT $BARE) FROM chat_sessions c
WHERE c.session_kind = 'chat' AND c.provider = :provider AND c.provider_conversation_id IS NOT NULL
  AND c.account_email IS NOT NULL AND lower(c.account_email) <> :wrong
  AND $BARE IN (SELECT cid FROM sel)
GROUP BY lower(c.account_email);
EOF
  ;;

d2) # When the sessions were written, and what the store recorded around them.
  need DB PROVIDER WRONG
  sql -readonly <<EOF
SELECT '-- sessions: session | profile | created_at | updated_at | last_synced_at | sync key | body_state | listing rows';
WITH sel AS ($SEL)
SELECT s.session_id, s.profile_name, s.created_at, s.updated_at, coalesce(s.last_synced_at, '-'),
       coalesce(c.account_key, '(no sync row)'), coalesce(c.body_state, '-'),
       (SELECT count(*) FROM chat_sync_listings l WHERE l.provider = c.provider
          AND l.account_key = c.account_key AND l.provider_conversation_id = c.provider_conversation_id)
FROM chat_sessions s LEFT JOIN chat_sync_conversations c ON c.session_id = s.session_id
WHERE s.session_id IN (SELECT session_id FROM sel) ORDER BY s.last_synced_at;
SELECT '-- listings of the wrong email: context | user id recorded | listing started | listing completed';
SELECT account_context, CASE WHEN provider_user_id IS NULL THEN 'no' ELSE 'yes' END,
       coalesce(last_listing_started_at, '-'), coalesce(last_listing_completed_at, '-')
FROM chat_sync_accounts WHERE provider = :provider AND account_key = 'email:' || :wrong;
SELECT '-- sweeps of the provider: profile | last outcome at | reason | last success | resolved email';
SELECT profile_name, coalesce(last_outcome_at, '-'), coalesce(last_reason, 'ok/none'),
       coalesce(last_success_at, '-'),
       CASE WHEN last_account_email IS NULL THEN 'none'
            WHEN lower(last_account_email) = :wrong THEN 'wrong'
            WHEN :right <> '' AND lower(last_account_email) = :right THEN 'right'
            ELSE 'other' END
FROM chat_backfill_cursors WHERE provider = :provider AND (:profile = '' OR profile_name = :profile)
ORDER BY profile_name;
EOF
  ;;

d3) # The profile's recorded emails, classified; values are never printed.
  need METADATA WRONG
  jq -r --arg wrong "$WRONG" --arg right "$RIGHT" '
    def class: if . == null or . == "" then "absent"
               elif ascii_downcase == $wrong then "wrong"
               elif $right != "" and ascii_downcase == $right then "right"
               else "other" end;
    "email: \(.email | class)",
    ((.providerEmails // {}) | to_entries[] | "providerEmails.\(.key): \(.value | class)")
  ' "$METADATA" ;;

counts)
  need DB PROVIDER WRONG RIGHT
  sql -readonly <<EOF
SELECT 'sessions', lower(account_email), count(*) FROM chat_sessions
 WHERE session_kind = 'chat' AND provider = :provider AND lower(account_email) IN (:wrong, :right)
 GROUP BY lower(account_email);
SELECT 'sync rows', account_key, count(*) FROM chat_sync_conversations
 WHERE provider = :provider AND account_key IN ('email:' || :wrong, 'email:' || :right) GROUP BY account_key;
SELECT 'listing rows', account_key, count(*) FROM chat_sync_listings
 WHERE provider = :provider AND account_key IN ('email:' || :wrong, 'email:' || :right) GROUP BY account_key;
SELECT 'account rows', account_key, count(*) FROM chat_sync_accounts
 WHERE provider = :provider AND account_key IN ('email:' || :wrong, 'email:' || :right) GROUP BY account_key;
SELECT 'groups under two or more emails', count(*) FROM (
  SELECT $BARE AS cid FROM chat_sessions
  WHERE session_kind = 'chat' AND provider = :provider AND provider_conversation_id IS NOT NULL
    AND account_email IS NOT NULL
  GROUP BY cid HAVING count(DISTINCT lower(account_email)) >= 2);
EOF
  ;;

apply)
  need DB PROVIDER WRONG RIGHT EXPECTED
  sql '' <<EOF
PRAGMA foreign_keys = OFF;
BEGIN IMMEDIATE;
CREATE TEMP TABLE guard (what TEXT NOT NULL, ok INTEGER NOT NULL);
CREATE TEMP TABLE guard_holds (ok INTEGER NOT NULL CHECK (ok = 1));
CREATE TEMP TABLE sel AS $SEL;
INSERT INTO guard SELECT 'the selection is the one decided', (SELECT count(*) FROM sel) = CAST(:expected AS INTEGER);
INSERT INTO guard SELECT 'something is selected', (SELECT count(*) FROM sel) > 0;
INSERT INTO guard SELECT 'no user id is recorded for the wrong email (re-keyed automatically instead)',
  NOT EXISTS (SELECT 1 FROM chat_sync_accounts WHERE provider = :provider
              AND account_key = 'email:' || :wrong AND provider_user_id IS NOT NULL);
SELECT CASE ok WHEN 1 THEN 'holds: ' ELSE 'FAILS: ' END || what FROM guard;
INSERT INTO guard_holds SELECT ok FROM guard;

-- The sync rows of the wrong account that link a selected session, and those
-- whose conversation the right account already has a row for.
CREATE TEMP TABLE mv AS SELECT provider_conversation_id AS cid, session_id FROM chat_sync_conversations
  WHERE provider = :provider AND account_key = 'email:' || :wrong
    AND session_id IN (SELECT session_id FROM sel);
CREATE TEMP TABLE col AS SELECT cid, session_id FROM mv WHERE EXISTS (
  SELECT 1 FROM chat_sync_conversations r WHERE r.provider = :provider
    AND r.account_key = 'email:' || :right AND r.provider_conversation_id = mv.cid);

-- Listing rows: moved with their row; onto the right account's row where it
-- already has one, keeping the one it has for the same profile and context.
UPDATE OR IGNORE chat_sync_listings SET account_key = 'email:' || :right
 WHERE provider = :provider AND account_key = 'email:' || :wrong
   AND provider_conversation_id IN (SELECT cid FROM mv WHERE cid NOT IN (SELECT cid FROM col));
INSERT OR IGNORE INTO chat_sync_listings
  (provider, account_key, provider_conversation_id, profile_name, account_context, context_rank, last_listed_at)
  SELECT provider, 'email:' || :right, provider_conversation_id, profile_name, account_context, context_rank, last_listed_at
  FROM chat_sync_listings WHERE provider = :provider AND account_key = 'email:' || :wrong
   AND provider_conversation_id IN (SELECT cid FROM col);
DELETE FROM chat_sync_listings WHERE provider = :provider AND account_key = 'email:' || :wrong
   AND provider_conversation_id IN (SELECT cid FROM mv);

-- Collisions: the right account's row stays; the wrong row goes. A right row
-- without a session takes the moved one. Either way its body is read again,
-- so the next read seals the right email into the payload.
DELETE FROM chat_sync_conversations WHERE provider = :provider AND account_key = 'email:' || :wrong
   AND provider_conversation_id IN (SELECT cid FROM col);
UPDATE chat_sync_conversations
   SET session_id = (SELECT session_id FROM col WHERE col.cid = chat_sync_conversations.provider_conversation_id)
 WHERE provider = :provider AND account_key = 'email:' || :right AND session_id IS NULL
   AND provider_conversation_id IN (SELECT cid FROM col);
UPDATE chat_sync_conversations
   SET body_state = CASE WHEN body_state IN ('fetched', 'empty', 'discovered') THEN 'stale' ELSE body_state END,
       fetched_remote_updated_at = NULL
 WHERE provider = :provider AND account_key = 'email:' || :right
   AND provider_conversation_id IN (SELECT cid FROM col);

-- The other rows move to the right account. The envelope is sealed under the
-- account key, so it is dropped; the next listing writes it again.
UPDATE chat_sync_conversations
   SET account_key = 'email:' || :right, encrypted_envelope_blob = NULL, fetched_remote_updated_at = NULL,
       body_state = CASE WHEN body_state IN ('fetched', 'empty') THEN 'stale' ELSE body_state END
 WHERE provider = :provider AND account_key = 'email:' || :wrong
   AND provider_conversation_id IN (SELECT cid FROM mv);

-- Rows of the wrong account that link no session hold no content: only an
-- envelope and listing state written under the wrong key, which the right
-- account's next listing writes again. Those that only the selection's
-- profiles listed are dropped, so the wrong account does not stay behind.
CREATE TEMP TABLE drp AS SELECT c.provider_conversation_id AS cid FROM chat_sync_conversations c
  WHERE c.provider = :provider AND c.account_key = 'email:' || :wrong AND c.session_id IS NULL
    AND (:profile = '' OR (
      EXISTS (SELECT 1 FROM chat_sync_listings l WHERE l.provider = c.provider
              AND l.account_key = c.account_key AND l.provider_conversation_id = c.provider_conversation_id)
      AND NOT EXISTS (SELECT 1 FROM chat_sync_listings l WHERE l.provider = c.provider
              AND l.account_key = c.account_key AND l.provider_conversation_id = c.provider_conversation_id
              AND l.profile_name <> :profile)));
DELETE FROM chat_sync_listings WHERE provider = :provider AND account_key = 'email:' || :wrong
   AND provider_conversation_id IN (SELECT cid FROM drp);
DELETE FROM chat_sync_conversations WHERE provider = :provider AND account_key = 'email:' || :wrong
   AND provider_conversation_id IN (SELECT cid FROM drp);

-- The sessions themselves.
UPDATE chat_sessions SET account_email = :right WHERE session_id IN (SELECT session_id FROM sel);

-- The wrong account's listing state, once none of its rows is left.
DELETE FROM chat_sync_accounts WHERE provider = :provider AND account_key = 'email:' || :wrong
   AND NOT EXISTS (SELECT 1 FROM chat_sync_conversations WHERE provider = :provider AND account_key = 'email:' || :wrong);
DELETE FROM chat_sync_account_throttle WHERE provider = :provider AND account_key = 'email:' || :wrong
   AND NOT EXISTS (SELECT 1 FROM chat_sync_conversations WHERE provider = :provider AND account_key = 'email:' || :wrong);

-- A profile's resolved email that named the wrong account no longer does.
UPDATE chat_backfill_cursors SET last_account_email = NULL
 WHERE provider = :provider AND lower(last_account_email) = :wrong
   AND (:profile = '' OR profile_name = :profile);

SELECT 'sessions moved', count(*) FROM sel;
SELECT 'sync rows moved', count(*) FROM mv WHERE cid NOT IN (SELECT cid FROM col);
SELECT 'sync rows joined to the right account''s row', count(*) FROM col;
SELECT 'sync rows without a session dropped', count(*) FROM drp;
COMMIT;
EOF
  ;;

*) die "unknown command $CMD" ;;
esac
```
