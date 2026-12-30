<!-- cspell:words readonly ascii downcase WIZ Grb Yyqf Ske PEP userid Gaia jsonl mple idok MAPSQL -->

# Chat History Account-Key Migration: A One-Time Procedure

**Status:** ☐ Planned (HBR8; its rehearsal, §11, is implemented and
passes since 2026-10-25, the operator run is not done). A one-time procedure
for the operator's stores. It is not part of any Agent Harbor release, and no `ah` command runs
it. It is retired once the operator's stores are migrated and verified
(§10). It replaces the attribution repair procedure of 2026-10-23
(`specs/Chat-History-Attribution-Repair.md`, deleted by HBR8 with its
rehearsal), which was never run and is folded into this procedure (§6, the
`repair` rules).  
**Related Specs:** [`Chat-History-Sync-State.md`](./Chat-History-Sync-State.md)
(§4.1 the account key, §4.1.3 the email label, §4.1.4 archive accounts,
§4.2 the tables, §6.3 the duplicate merge, §7.1 status),
[`CLI/chat-history.md`](./CLI/chat-history.md) (`status`, `export`,
`import`)  
**Milestone:** HBR8 in [milestones/2026-10-18-History-Backfill-Robustness.milestones.org](../milestones/2026-10-18-History-Backfill-Robustness.milestones.org)

This document can be reviewed on its own. The manager runs the procedure
with the operator. Every command is given in full, every check is
read-only, and the checks run on a copy. The one write happens in one
transaction with the daemon stopped, after a backup. A section number with
a dot (§4.1, §6.3) is a section of Chat-History-Sync-State.md. A whole
number (§1 to §11) is a section of this document.

## 1. What it does

Releases up to HBR7 keyed every chat-history account by its email
(`account_key` = `email:<email>`). From HBR8 an account is keyed by the
provider's stable account id (`id:<provider account id>`, §4.1), and the
email is only a label (§4.1.3). There are no external users, so HBR8
carries **no code for stores written under the email key**: it does not
read `email:` keys, adopt them, re-key them or report on them
(operator decision, 2026-10-25).

The operator's stores hold history written under the email key. This
procedure converts each of them once, outside the CLI:

- **The account key.** Each stored email of each provider is mapped to the
  provider account id of the person it belongs to. The ids are not in the
  stores: `chat_sync_accounts.provider_user_id` holds none for ChatGPT or
  Claude, and NULL for the one Grok row (evidence of 2026-10-25,
  [`account-ids-2026-10-25/`](./evidence/chat-history-sync-state/account-ids-2026-10-25/README.md)).
  They are collected by a read-only probe of the signed-in profiles (§4).
- **The historical wrong attribution.** Releases before HBR7 stored some
  conversations under an email the provider never reported for them (the
  §4.1.1 defects of HBR6; in the operator's store, the conversations
  recorded under an address on the operator's `.dev` domain). The same
  pass moves them to the account they belong to: a `repair` rule of the
  map (§6), decided from the checks D1 to D5 (§5).
- **Accounts that cannot be resolved.** An email whose account cannot be
  signed in again has no id to map to. It goes to a frozen **archive
  account** (§4.1.4), by operator decision (§7).

It does not move anything between devices. Each device's store is migrated
with the same approved map (§3 step 10), so the two agree on every key, and
bundles are exported again afterwards.

## 2. Parameters and files

Every address, profile name and account id is a parameter or a line of the
operator's map. None is written in this document, in the script or in the
milestone. The milestone records only counts and the classes the checks
print. The examples use invented fixtures (`example.test`, `example.org`).

| Parameter        | Meaning                                                                                                                             |
| ---------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| `--db`           | The database: a copy for the checks, the live file for `apply` and `verify`                                                         |
| `--out`          | `backup`: the backup file to create. `probe`, `list`: the result file (created mode `0600`, appended to)                            |
| `--provider`     | `chatgpt`, `claude`, `gemini` or `grok`; `probe` and `list` take a comma-separated list                                             |
| `--profiles`     | `probe`, `list`: the managed profiles to read, comma-separated                                                                      |
| `--profiles-dir` | `probe`, `list`: the managed profiles' directory (default `$AGENT_BROWSER_PROFILES_DIR`, else the Linux default; pass it elsewhere) |
| `--email`        | `d1`, `d2`, `d3`, `overlap`: the stored email under investigation, lowercase                                                        |
| `--right`        | `d2`, `d3`: the candidate email it belongs to, lowercase                                                                            |
| `--profile`      | `d1`, `d2`, `overlap`: optional, only sessions recorded through this profile                                                        |
| `--metadata`     | `d3`: the profile's `metadata.json`                                                                                                 |
| `--listing`      | `overlap`: a result file of `list`                                                                                                  |
| `--probe`        | `draft`, `check`: a result file of `probe`                                                                                          |
| `--map`          | `check`, `apply`: the approved map                                                                                                  |
| `--expected`     | `apply`: the session count `check` printed as "expected"                                                                            |
| `--ah`           | `probe`, `list`: the `ah` to run (default `ah` on `PATH`)                                                                           |

The database is the history store, `daemon.sqlite` (`AH_DAEMON_DB_PATH`,
else `$AH_HOME/daemon.sqlite`, else the platform default). Its routing
columns are plaintext and its content is sealed, so every step reads and
writes plaintext columns only and needs no key and no vault unlock. The
script rejects any value outside its grammar (a lowercase email, a
provider name, a profile name of `[A-Za-z0-9._@+-]`, an account id of its
provider's shape, a number) before it reaches SQL.

**The probe file** (`probe`'s `--out`) has one tab-separated line per
probe: provider, profile, state (`ok`, `signed-out`, `invalid`,
`no-answer`, `throttled`, `in-use`, `error`), account id or `-`, email or
`-`, and the time. **The listing file** (`list`'s `--out`) has one JSON
object per line: `provider`, `profile`, `state` and `ids`, the conversation
ids the profile's account lists. Both hold account identifiers. They live
next to the backups, mode `0600`, and are deleted with them (§3 step 12).

**The map** is the operator's decision, one tab-separated rule per line;
`#` starts a comment:

| Column       | Value                                                                                                                                 |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------- |
| provider     | `chatgpt`, `claude`, `gemini` or `grok`                                                                                               |
| stored email | The email the sessions are stored under, lowercase, or `-` for sessions stored without one                                            |
| profile      | `*`, or one managed profile: the rule then covers only the sessions recorded through it, and wins over the `*` rule of the same email |
| account      | `id:<provider account id>`, or `archived:<n>` (a positive number, unique per provider) for an archive account (§7)                    |
| label        | The email to show for the account (§4.1.3), or `-`; every rule of one account carries the same label                                  |
| kind         | `own`: the email is this account's (its address, or an earlier address of it). `repair`: the sessions were stored under a wrong email |

<!-- markdownlint-disable MD010 -- the map is tab-separated -->

```text
# provider	stored email	profile	account	label	kind
chatgpt	avery@example.test	*	id:user-Ex4mpleAcc0untId00000001	avery@example.test	own
chatgpt	b.lee@example.org	profile-5	id:user-Ex4mpleAcc0untId00000001	avery@example.test	repair
chatgpt	b.lee@example.org	*	archived:1	b.lee@example.org	own
grok	casey@example.test	*	id:0e0e0e0e-1111-4222-8333-944444444444	dana@example.test	own
grok	dana@example.test	*	id:0e0e0e0e-1111-4222-8333-944444444444	dana@example.test	own
```

<!-- markdownlint-enable MD010 -->

A session stored without an email goes to the one account the other
sessions of its conversation go to. Only a session for which that gives no
single account needs a `-` rule.

## 3. The steps

**Prerequisites.** The HBR8 release is built, and its rehearsal of this
procedure passes
(`e2e_account_key_migration_procedure_migrates_a_store_written_by_ah`). Each
store to migrate has been opened by an HBR7 phase 2 `ah` (`agents`
`9ab4047412` or later, before HBR8). `apply` checks this and refuses
otherwise. Once a store is migrated, no older `ah` may open it again. An
older release would write `email:` keys into it, and HBR8 has no code to
repair that.

1. **Back up.** Stop the Agent Harbor daemon and every running `ah`
   command on the device, and keep the daemon from starting again until
   step 9. Confirm that no process holds the database (`fuser "$DB"`
   prints nothing). Then:

   ```sh
   sh migrate.sh backup --db "$DB" --out "$BACKUP"     # mode 0600, integrity_check ok
   cp -p "$BACKUP" "$COPY"                              # the checks run on this copy
   ```

   Copy each profile's `metadata.json` next to the backup too (`cp -p`).
   `backup` refuses an existing `--out`, runs SQLite's online backup
   (`.backup`), checks the result with `PRAGMA integrity_check`, and
   compares the row counts of five tables with the live file, so a writer
   that was still running is noticed. The daemon may run again once the
   copy exists, until step 8: the steps up to 7 read only the copy, the
   profiles and the providers.

2. **Inventory.** `sh migrate.sh inventory --db "$COPY"` prints, per
   provider and stored email, the sessions, how many carry a source
   capture and the profiles that recorded them; the sync rows per key;
   and each profile's newest sweep. This is the list of emails the map
   must cover.

3. **Probe** (§4). For every managed profile and provider:

   ```sh
   sh migrate.sh probe --provider chatgpt,claude,gemini,grok --profiles "$PROFILES" --out "$PROBE"
   ```

   Then, for each stored email no probe line reports, the operator decides
   whether the account is still live (§7). For a live one, the operator
   signs a profile in to it (`ah desktop login-session --service <p>
--profile <profile>`, on Linux; elsewhere the profile's browser and
   `ah browser-profiles import-cookies`), and the probe runs again for that
   profile.

4. **Check** (D1 to D5, §5) each stored email that is a candidate for a
   `repair` rule (status kinds 2 and 3 of HBR7, among them the `.dev`
   case), and each email whose account the probe reports under another
   email (an email change, or a different account signed in later).

5. **Draft and decide the map** (§6):

   ```sh
   sh migrate.sh draft --db "$COPY" --probe "$PROBE" > "$MAP"
   ```

   `draft` writes a rule for each stored email that a probe reported with
   exactly one id, and a commented `DECIDE` line for every other email.
   The operator completes the map from §6 and the checks, and approves it.

6. **Plan, on the copy:**

   ```sh
   sh migrate.sh check --db "$COPY" --map "$MAP" --probe "$PROBE" > "$PLAN"
   ```

   `check` prints the sessions each account will hold, the rule and kind
   that sends each group of sessions there, the copies the next open will
   merge, the conversations left under two accounts, and the session-less
   sync rows that are dropped. Its last lines must read 0 for "sessions
   with no account" and "accounts with two labels". "Account ids no probe
   reported" counts the `id:` accounts that no probe line confirms; each
   one is a typing error unless the operator can say where its id came
   from. The operator approves the plan.

7. **Prepare the switch.** Have the HBR8 build ready to install, and the
   older `ah` ready to be removed, without running either on the store.

8. **Apply**, with the daemon and every `ah` command stopped:

   ```sh
   sh migrate.sh backup --db "$DB" --out "$BACKUP2"      # the store as it is just before the change
   sh migrate.sh check --db "$DB" --map "$MAP" > "$PLAN2"  # read-only on the live file
   diff "$PLAN" "$PLAN2"                                  # only the probe line may differ
   sh migrate.sh apply --db "$DB" --map "$MAP" --expected "$N"
   sh migrate.sh verify --db "$DB" > "$AFTER"
   ```

   If the plan on the live file differs from the copy's, the store has
   changed since the checks. Stop and go back to step 1. `apply` makes
   every change of §8 in one `BEGIN IMMEDIATE` transaction. It first prints
   its guards and refuses, writing nothing, unless all of them hold: the
   store is an HBR7 store not yet migrated, every chat session of the four
   providers has an account in the map, the sessions are exactly
   `--expected`, and each account has one label. sqlite3 runs with `-bail`,
   so any failed statement ends the process, and the open transaction is
   rolled back.

   Then, for each profile whose `metadata.json` D3 classified as `this` for
   a `repair` rule's email in `providerEmails.<provider>`, remove that entry
   (keep the file's mode; leave every other field):

   ```sh
   jq --arg p "$P" 'del(.providerEmails[$p])' "$PROFILE_DIR/metadata.json" > "$PROFILE_DIR/metadata.json.new" \
     && chmod --reference="$PROFILE_DIR/metadata.json" "$PROFILE_DIR/metadata.json.new" \
     && mv "$PROFILE_DIR/metadata.json.new" "$PROFILE_DIR/metadata.json"
   ```

   HBR8 never keys by it (§4.1.1), but it is the profile's label and the
   `--browser-profile <email>` selector, and the next sweep records the
   email the provider reports.

9. **Switch to HBR8 and verify** (§9). Install the HBR8 build and remove
   the older one, so that the next process to open the store is HBR8. The
   daemon may start again after the first `ah chat-history status` of the
   verification.

10. **The other devices.** Each device whose store holds history (the
    workstation as well as the executor) runs steps 1 to 9 with the **same
    map**, extended by rules for any (provider, email) that only that
    device holds. The same map gives the same `id:` and `archived:` keys
    everywhere, which the bundle import matches on (Encrypted-Chat-History-Database.md,
    "Moving history between devices"). A device that holds no profiles
    probes nothing: its new rules come from the device that does, or from
    the operator.

11. **Export again.** Bundles written before the migration carry no
    account key, and HBR8 rejects them (`unsupported-version`). After both
    stores are verified, the device that ran the backfill exports a new
    bundle (`ah chat-history export --to-device <label> --output <file>`),
    and the other device imports it. Delete the older bundles.

12. **Keep the backups** (`$BACKUP`, `$BACKUP2`, the metadata copies, the
    probe and listing files and the map) until the verification has
    passed, including its backfill and the import of step 11. They hold
    the same data as the store and are protected the same way (mode
    `0600`, on the same disk). Then delete them and the copy. **Rollback**,
    at any point before they are deleted: stop the daemon, reinstall the
    HBR7 build, remove `$DB-wal` and `$DB-shm`, copy `$BACKUP2` over `$DB`,
    and restore each `metadata.json` from its copy. Nothing may open the
    database between the last two steps. What HBR8 swept after the
    migration is lost by a rollback and is read again by the next sweep.

## 4. The read-only id probe

`probe` loads one provider page per (profile, provider) in the profile's
own browser, through the automation host (`ah browser eval --profile
<profile> --url <page> --js <function> --json`), reads the account id and
the email from what that page offers, and kills the browser instance
(`ah browser instance kill`). It follows the read-only live check of
2026-10-25 (its evidence README, "Method"), with two differences: it
records the values themselves, because the map needs them, and it reads
only the fields this procedure uses.

| Provider | Page loaded                            | Requests sent                                     | Account id                                                                                     | Email                                                                                |
| -------- | -------------------------------------- | ------------------------------------------------- | ---------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------ |
| ChatGPT  | `https://chatgpt.com/api/auth/session` | none: the JSON document is the page               | `user.id`, `user-` and 24 letters or digits; given even when the session JSON reports an error | `user.email`                                                                         |
| Claude   | `https://claude.ai/api/bootstrap`      | none: the JSON document is the page               | `account.uuid`, a UUID                                                                         | `account.email_address`                                                              |
| Gemini   | `https://gemini.google.com/app`        | none: it reads `window.WIZ_global_data` after 4 s | `S06Grb`, 16 to 25 digits, equal to every one of `W3Yyqf` and `qDCSke` present (at least one)  | `oPEP7c`, else the account control's label; the two must agree when both are present |
| Grok     | `https://grok.com/`                    | `GET /api/auth/session`, after 5 s                | `session.userId`, a UUID, equal to the `x-userid` cookie when the page can read it             | `session.email`                                                                      |

- **What is never read as the id.** ChatGPT: the workspace id
  (`account.id`, `chatgpt_account_id`), the token's `sub` and the
  `account_user_id` of `accounts/check`. Claude: the organization uuid.
  Grok: `sessionId`, and the linked X account (`xUserId`, `xUsername`).
  These are account contexts or other identities (§4.1).
- **A value that fails its check** is reported as `invalid`, with no id. A
  page without a signed-in account is `signed-out` (ChatGPT: a session
  without `user`; Claude: `account` null; Gemini: no `SNlM0e`; Grok: no
  `session.userId`).
- **Pacing.** At most one request every 2 to 3 s within a probe, 8 s
  between probes, and a provider's probes stop at its first 429, whether
  a request or the page load itself answered it (the page's Navigation
  Timing `responseStatus`). Every request is a GET the web app itself
  sends on load.
- **No sign-out.** ChatGPT and Claude are read from a JSON document, so
  their apps' JavaScript never starts. In the 2026-10-22 check, claude.ai's app
  signed a profile out after a 403
  (`issues/2026-10-22-loading-a-provider-page-with-a-rejected-session-lets-the-web-app-log-the-profile-out.org`).
  Gemini's and Grok's apps do load, as they do for every backfill.
  Reading ChatGPT from its session document is a design choice of
  session-search-mgr (2026-12-08), made for the same reason as Claude's.
- **A profile in use** (its Chromium `SingletonLock` is present) is
  skipped and reported `in-use`.
- **Multi-login (Gemini).** The probe reads `/app`, which is the account
  of `/u/0/`. A profile with a second Google account signed in reports the
  first only. Probe such an account through a profile where it is the only
  one, or decide it by D5's evidence and the operator's knowledge.

`list` (D5, §5) loads the same pages for ChatGPT and Grok and pages
through the account's conversation listing with the backfill's own
requests (ChatGPT: `/backend-api/conversations`, default and archived,
under the session's account context; Grok:
`/rest/app-chat/conversations`), recording only the conversation ids.

## 5. The checks

D1 to D3 are those of the attribution repair this procedure replaces,
narrowed to what still decides a rule. Each takes the stored email under
investigation as `--email`.

**D1: duplicate conversations under another email.** For each selected
session (a chat session of the provider stored under `--email`, optionally
recorded through `--profile`), D1 lists every session of the same
conversation (the provider plus the conversation id, with the bare Gemini
form, §6.3). Each is printed with its email, profile, `updated_at` and
whether it has a source capture. Then a summary: the selected sessions, how
many have a copy under another email and how many do not, and which other
emails hold copies, with the number of conversations under each. A copy
under exactly one other email is strong evidence: the provider listed that
conversation for that account.

**D2: when they were written.** For each selected session: `created_at`,
`updated_at` and `last_synced_at`, and its sync row's key and body state.
Then the listings recorded under the email, and each profile's newest
sweep for the provider, with the email it resolved as a class (`this`,
`right`, `other`, `none`). `last_synced_at` is the time of the sweep that
wrote the session. A time before HBR7 was installed on the device means
the §4.1.1 defects can explain a wrong email; a later one means the
provider reported that email.

**D3: the profile's recorded emails, classified.** D3 reads a profile's
`metadata.json` and prints, for the top-level `email` and for each
`providerEmails.<provider>`, one class: `this`, `right` (when `--right` is
given), `other` or `absent`. It never prints a value. The email in the
top-level `email` or in another provider's entry is the cross-provider
fallback of §4.1.1; in this provider's own entry it is a recorded fallback
or an old session. Compare the backup's copy when HBR7's
`import-cookies`, `copy-cookies` or `login-session` has since cleared it.

**D4: which account the profile is signed in to.** The probe of §4 (its
line for the profile) replaces the operator's look at the page that the
repair procedure asked for: it reports the id and email of the account the
profile holds now. That need not be the account when the sessions were
written; D2's times say how far back that is.

**D5: whether the account lists them.** For ChatGPT and Grok:

```sh
sh migrate.sh list --provider grok --profiles "$PROFILE" --out "$LISTING"
sh migrate.sh overlap --db "$COPY" --provider grok --email "$EMAIL" --listing "$LISTING"
```

`overlap` prints how many of the selected sessions' conversations the
listing names, and how many it does not. It reads one profile's listing,
every line of which ended `ok`, and refuses a file that holds several
profiles' listings of the provider or a listing that ended in any other
state: a listing of the wrong account, or an incomplete one, is no
evidence. `list` reports `error` when any page of the listing fails. A provider lists only its account's
own conversations (§4.1), so every selected conversation listed by the
account a profile reports now means the sessions belong to that account,
whatever email they were stored under. None listed means another account,
or conversations deleted since; D2's times and the operator decide.
ChatGPT's `list` pages only the account context the session names (its
`account.id`), not every context of `accounts/check` as the backfill does,
so for an account in a workspace and a personal context, conversations
of the other context count as not listed. Read a partial overlap there
with D1 and D2 rather than as another account.
Claude's and Gemini's listings are not offered: Claude's profiles are
signed out (the 2026-10-25 evidence), and Gemini's listing is a
`batchexecute` exchange the procedure does not reproduce. For them, D1 to
D4 and the operator decide.

## 6. Deciding the map

Each stored email of each provider gets rules that cover all of its
sessions. The first case that matches decides:

| Case                                                                                                                                                                                   | Rule                                                                                                                      |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| A probe reports the stored email for this provider with one id                                                                                                                         | `id:<that id>`, label the email, `own` (`draft` writes it)                                                                |
| The email is a candidate wrong attribution (HBR7 status kind 2 or 3) and D1 or D5 names one other account `A`, with D2's times before HBR7 on the device (the `.dev` case)             | `id:<A's id>`, label `A`'s email, `repair`; narrowed by `profile` to the profile D3 read when only its sessions are wrong |
| A probe reports the account under another email, and D5 shows the stored conversations listed by it, or the operator confirms the address was this account's earlier one               | `id:<that id>`, label the email the probe reports, `own` (an email change)                                                |
| A probe reports another account for the profile that recorded the email (as for the P3 and P5 Grok profiles of the 2026-10-25 evidence), and D5 lists none of the stored conversations | Not this account. The operator decides as for the next two rows                                                           |
| No probe reports it, and the operator can sign in to it again                                                                                                                          | Sign in, probe again (§3 step 3), then the first row                                                                      |
| No probe reports it, and it can never be signed in again                                                                                                                               | `archived:<n>`, label the email, `own` (§7)                                                                               |

- **Ambiguity is the operator's.** When a profile now reports another
  account than the one its sessions were stored under, a probe cannot tell
  an email change from a different account signed in later. D5 can, for
  ChatGPT and Grok. Otherwise the operator decides each case, and the
  milestone records the decision by class only. The two Grok profiles of
  the 2026-10-25 evidence and the `.dev` attribution are such cases. The
  operator decided them on 2026-12-08 (Chat-History-Sync-State.md §10
  question 14): P3 `repair` to the account it reports now, P5 no rule, and
  `.dev` signed in and probed again.
- **Two stored emails, one account.** Map both to the same `id:`. The
  sessions of a conversation held under both are then copies under one
  key, and the next open merges them (§6.3).
- **One stored email, two accounts.** Split it by `profile` rules where the
  profiles tell the accounts apart. Finer splits are not supported. What
  cannot be split goes to an account only when D1 or D5 shows that account
  for every conversation the rule covers and neither names another account.
  Otherwise it goes to an archive
  account, and the case is recorded as unresolved. What most of the
  conversations show decides nothing for the rest. _Design choice,
  2026-12-21._
- **`repair` versus `own`.** `repair` says the email was never this
  account's. Its sessions' sync rows are read again (§8), so the next read
  seals the right email into the payload, and the profiles it names record
  no account until their next sweep.

## 7. Unresolvable accounts: archived

The 2026-10-25 probe resolved 4 of the store's 12 email-keyed accounts:
three ChatGPT accounts and the larger Grok account. The other 8 have no
reachable session: all five Claude accounts (expired sessions), both Gemini
accounts (signed out), and the smaller Grok account (its profile now
reports another account).

**Unresolvable accounts are archived** (operator decision, 2026-12-08;
Chat-History-Sync-State.md §10 question 13). _Approved 2026-12-08 by ZK
(§10 question 13: unresolvable accounts)._

- Before the migration, the operator signs in to each account that is still
  live, so a probe can record its id (§3 step 3).
- Each account that can never be signed in again (a defunct account) goes
  to a frozen archive account `archived:<n>`, labelled with its last email.
  An archive account has no provider id. No sweep ever resolves to it, so
  it is never listed or read. Its conversations stay searchable, `show` and
  `export` carry them, and `status` lists it as archived
  (CLI/chat-history.md).
- An archive account can be re-keyed later, by a procedure of its own:
  nothing in the product moves the archived copies. Should the person sign
  in again before that, their sweeps key the account by its id, and its
  conversations are listed under the `id:` key as new rows, which
  `status --details` shows as held under two accounts. That is why the
  probe comes first.
- The migration does not require every account to be signed in, and it
  drops no account: the sessions of a defunct account are the only copy of
  its history. `check` may therefore show `archived:` accounts.

The milestone records the decision.

## 8. What `apply` changes

In one `BEGIN IMMEDIATE` transaction, with `PRAGMA foreign_keys = OFF`.
Each chat session of the four providers gets the account of its rule (§2):

1. **Schema.** `chat_sessions` gains `account_key` and
   `chat_backfill_cursors` gains `last_account_key`, appended as HBR8's
   `ensure_schema` appends them, and `idx_chat_sessions_account_conv` is
   created as §4.2 states it. `chat_accounts` is created with the DDL of
   §4.2. `chat_backfill_cursors.last_account_email` and
   `chat_sync_accounts.provider_user_id` are dropped, and so are the table
   `chat_account_rekeys` and the index `idx_chat_sessions_provider_conv`.
   The migrated schema is then the schema HBR8 creates for a new store
   (the rehearsal compares them).
2. **Accounts.** One `chat_accounts` row per account of the map:
   `provider_account_id` from an `id:` key, NULL and `archived_at` set for
   an archive account, the label as `email`, and `email_reported_at` NULL
   (the next sweep that reports an email sets it).
3. **Sessions.** `account_key` is set, and `account_email` becomes the
   account's label. Nothing else changes: the sealed payload is not opened,
   and the session id stays as it is. It has to: the session id is the
   HKDF info of the conversation's key (`conversation_dek`) and part of
   the AAD of every blob sealed for the session (`build_session_aad` for
   the summary and payload, `source_capture_aad`, the `.ahr` archive), so
   a new id would mean opening and sealing every blob again with the
   history key, which this key-free procedure does not hold. Neither the
   account key nor the email is in those AADs, so setting both columns
   leaves every blob readable. Migrated sessions therefore keep their HBR7
   ids (`<provider>:<profile>:<id>`), as §6.4 allows: ids are opaque and
   nothing parses them, and only sessions HBR8 creates get the
   account-keyed form. The blind index, the aliases and the FTS snapshot
   name session ids and are unchanged.
4. **Sync rows.** Each row that links a session takes its session's
   account. Its envelope is set to NULL, because the envelope is sealed
   under the account key (§4.2) and the next listing writes it again. Where
   two rows would hold one conversation of one account (copies of a
   conversation under two emails of one person, or a `repair`), one is
   kept, and the next open merges the sessions and points the row at the
   winner (§6.3). A kept row of such a pair, and every row of a session a
   `repair` rule moved, becomes `stale` with `fetched_remote_updated_at`
   NULL, so it is read once more. Rows that link no session are dropped:
   they hold no content, only an envelope and listing state, and the next
   listing writes them again. A conversation that was `empty` or
   `unreadable` is therefore read again, and parked again if it still
   fails.
5. **Listing state.** Every `chat_sync_listings`, `chat_sync_accounts` and
   `chat_sync_account_throttle` row is deleted. They were kept per email.
   The next sweep of each account lists to the end (no watermark), which
   is a complete listing (§5.4), and relearns the throttle window if the
   provider still throttles. `gone_at` stays on the rows that have it.
6. **Per-profile outcomes.** `last_account_key` is set from the profile's
   `last_account_email` by the same rules, when the rule is `own` and its
   account has an id. A `repair` or archive rule leaves it NULL; the
   profile's next sweep records what the provider reports. A newest sweep
   that ended `account-unknown` or `account-email-changed` (reasons HBR8
   does not have) is recorded as `account-id-unavailable`, with the detail
   "recorded before the account-key migration; run the backfill again".

It prints the sessions moved, the accounts, the sync rows kept and the
rows to be read again, and commits.

**At the first open by HBR8.** `ensure_schema` finds the migrated schema.
The open-time merge (§6.3) combines the sessions of each (provider,
account, conversation) that `check` counted as "copies merged at the next
open": an `ah ask` row first, then the captured row, then the newer row,
then the smaller id. It cleans the loser's blind index, aliases the
loser's id to the winner and clears the FTS snapshot. Nothing has to be
merged by hand.

## 9. Verification

1. `$AFTER` (step 8) against `$PLAN`: the `sessions` lines are identical
   (`diff <(grep '^sessions |' "$PLAN") <(grep '^sessions |' "$AFTER")`),
   "copies merged at the next open" and "conversations under two or more
   accounts" are equal, and every line under "must all be 0" reads 0.
   `PRAGMA integrity_check` is `ok`.
2. `ah chat-history status --json` (HBR8, the first open, which merges):
   the sum of `mergedDuplicates.<provider>.rowsRemoved` equals "copies
   merged at the next open", and `conflictingAccountGroups` equals
   "conversations under two or more accounts".
3. `ah chat-history status`: each provider block has one entry per account
   of the map, each probed account under its label, and each archive
   account marked archived. No two entries of one provider name one
   account id, and the HBR7 kinds 1 to 3 do not exist.
4. For each live account, the operator runs `ah chat-history backfill
--service <provider> --browser-profile <a profile signed in to it>
--full-listing`. Each sweep ends `ok` or `partial`, never
   `account-id-unavailable`, and reads only the rows `apply` made `stale`
   and conversations that are new or changed. Afterwards the account's
   entry shows nothing "not yet confirmed by a listing" except
   conversations deleted at the provider, and `show` of a repaired session
   names the right account.
5. Step 11's import on the other device reports no `account-conflict`, and
   its `status` agrees with this device's for the imported accounts.
6. Only then delete the backups (§3 step 12).

Record in the milestone: per provider, the number of accounts by rule kind
and target class (`id`, `archived`), the check classes of each `repair`
and each ambiguous case, the counts `apply` printed and the verification
results. Record no address, profile name, account id or conversation id.

## 10. Retirement

The procedure is retired when every store of the operator is migrated and
verified (§9), and step 11's bundle is imported. The milestone records the
date, and this document's status becomes "❌ Retired (date)". It stays in
the repository as the record of what was changed. No Agent Harbor release
ships the script, and no part of the product runs it or refers to it. Its
rehearsal test is removed in the revision that retires it.

## 11. The script

`migrate.sh`, POSIX `sh`, needing `sqlite3` (3.35 or later, for `DROP
COLUMN` and `.parameter`), `jq` and `awk`; `probe` and `list` also need
`ah`. Where they are not installed, run it as `nix shell nixpkgs#sqlite
nixpkgs#jq -c sh migrate.sh …`. The manager copies it out of this document
into a scratch directory. It was dry-run on 2026-10-25 against a store
whose schema an HBR7 phase 2 `ah` created, filled with an invented fixture
(an email-less copy, a `repair` pair narrowed by profile, an email change,
two archive accounts, session-less rows, a throttle row and a re-key row),
with sqlite3 3.51: every read-only command left the copy byte-identical, a
malformed map and a wrong `--expected` were refused, the second `apply`
refused, and `verify` matched `check`'s plan. The review of the same day
rehearsed it again on its own invented WAL-mode fixture (an `ah ask` copy,
a coding session, an email-less Gemini session that needs a `-` rule): an
incomplete map and a map giving one account two labels were refused too,
every refusal left the file byte-identical, and the migrated
`chat_backfill_cursors` and `chat_sync_accounts` match, apart from
whitespace, the tables HBR8 creates for a new store. A read-only open of a
WAL-mode file may create its `-wal` and `-shm` files; the database file
itself is unchanged. `probe` and `list` were run
against a stand-in `ah`, and their page functions were parsed by Node.js;
they have not been run against a provider. The HBR8 test
`e2e_account_key_migration_procedure_migrates_a_store_written_by_ah`
rehearses the script, extracted verbatim from this section, on a store
with the HBR7 phase 2 schema filled with invented rows, then opens it with
the real HBR8 `ah`. It must pass before the operator run.

```sh
#!/bin/sh
# One-time chat-history account-key migration. Not part of any Agent Harbor
# release. Procedure, decisions and verification:
# specs/Chat-History-Account-Key-Migration.md (agent-harbor repository).
set -eu

die() { printf 'migrate: %s\n' "$*" >&2; exit 2; }

DB='' OUT='' MAP='' PROBE='' PROVIDER='' EMAIL='' RIGHT='' PROFILE='' PROFILES=''
PROFILES_DIR='' EXPECTED='' METADATA='' LISTING='' AH=${AH:-ah}
CMD=${1:-}
[ -n "$CMD" ] || die "usage: migrate.sh backup|inventory|probe|list|overlap|d1|d2|d3|draft|check|apply|verify [options]"
shift
while [ $# -gt 0 ]; do
  [ $# -ge 2 ] || die "option $1 needs a value"
  case $1 in
    --db) DB=$2 ;; --out) OUT=$2 ;; --map) MAP=$2 ;; --probe) PROBE=$2 ;;
    --provider) PROVIDER=$2 ;; --email) EMAIL=$2 ;; --right) RIGHT=$2 ;;
    --profile) PROFILE=$2 ;; --profiles) PROFILES=$2 ;; --profiles-dir) PROFILES_DIR=$2 ;;
    --expected) EXPECTED=$2 ;; --metadata) METADATA=$2 ;; --listing) LISTING=$2 ;;
    --ah) AH=$2 ;;
    *) die "unknown option $1" ;;
  esac
  shift 2
done

# Every value that reaches SQL is checked against a grammar without quotes,
# so it can only be a literal. Command-line values are also bound as
# parameters; map and probe rows are written into temporary tables.
EMAIL_RE='[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z][a-z]+'
PROFILE_RE='[A-Za-z0-9._@+-]+'
email_ok() { printf '%s' "$1" | grep -Eqx "$EMAIL_RE"; }
profile_ok() { printf '%s' "$1" | grep -Eqx "$PROFILE_RE"; }
provider_ok() { case $1 in chatgpt|claude|gemini|grok) return 0 ;; *) return 1 ;; esac; }
[ -z "$EMAIL" ] || email_ok "$EMAIL" || die "--email must be a lowercase email"
[ -z "$RIGHT" ] || email_ok "$RIGHT" || die "--right must be a lowercase email"
[ -z "$PROFILE" ] || profile_ok "$PROFILE" || die "bad --profile"
[ -z "$EXPECTED" ] || printf '%s' "$EXPECTED" | grep -Eqx '[0-9]+' || die "bad --expected"
for v in $(printf '%s' "$PROVIDER" | tr ',' ' '); do provider_ok "$v" || die "bad --provider $v"; done
for v in $(printf '%s' "$PROFILES" | tr ',' ' '); do profile_ok "$v" || die "bad --profiles entry $v"; done

need() { for v in "$@"; do eval "[ -n \"\${$v}\" ]" || die "missing --$(printf '%s' "$v" | tr 'A-Z_' 'a-z-')"; done; }
now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

# sqlite3 with the parameters bound; $1 is -readonly or empty.
sql() {
  mode=$1; shift
  sqlite3 -bail $mode \
    -cmd ".parameter set :provider '$PROVIDER'" \
    -cmd ".parameter set :email '$EMAIL'" \
    -cmd ".parameter set :right '$RIGHT'" \
    -cmd ".parameter set :profile '$PROFILE'" \
    -cmd ".parameter set :expected '${EXPECTED:-0}'" \
    -cmd ".mode list" -cmd ".separator ' | '" \
    "$DB"
}

PROVIDERS="('chatgpt','claude','gemini','grok')"
BARE="CASE WHEN provider = 'gemini' AND substr(provider_conversation_id, 1, 2) = 'c_'
      THEN substr(provider_conversation_id, 3) ELSE provider_conversation_id END"
# The sessions D1, D2 and overlap are about: one stored email, optionally one profile.
SEL="SELECT session_id, $BARE AS cid FROM chat_sessions
     WHERE session_kind = 'chat' AND provider = :provider
       AND provider_conversation_id IS NOT NULL AND lower(account_email) = :email
       AND (:profile = '' OR profile_name = :profile)"

# The approved map (§5 of the procedure) as SQL: the temporary table m.
map_sql() {
  [ -r "$MAP" ] || die "cannot read --map $MAP"
  echo "CREATE TEMP TABLE m (provider TEXT NOT NULL, email TEXT NOT NULL, profile TEXT NOT NULL,
          target TEXT NOT NULL, label TEXT, kind TEXT NOT NULL, UNIQUE (provider, email, profile));"
  ER="^$EMAIL_RE\$" PR="^$PROFILE_RE\$" awk -F '\t' -v sq="'" '
    BEGIN { er = ENVIRON["ER"]; pr = ENVIRON["PR"] }
    function idok(p, id,  v) {
      if (id ~ /^archived:[1-9][0-9]*$/) return length(id) <= 15
      if (substr(id, 1, 3) != "id:") return 0
      v = substr(id, 4)
      if (p == "chatgpt") return v ~ /^user-[A-Za-z0-9]+$/ && length(v) == 29
      if (p == "claude" || p == "grok")
        return v ~ /^[0-9a-f]+-[0-9a-f]+-[0-9a-f]+-[0-9a-f]+-[0-9a-f]+$/ && length(v) == 36
      if (p == "gemini") return v ~ /^[0-9]+$/ && length(v) >= 16 && length(v) <= 25
      return 0
    }
    /^#/ || /^[[:space:]]*$/ { next }
    NF != 6 { printf "migrate: map line %d: %d fields, expected 6\n", NR, NF > "/dev/stderr"; bad = 1; next }
    {
      ok = ($1 ~ /^(chatgpt|claude|gemini|grok)$/) && ($2 == "-" || $2 ~ er) &&
           ($3 == "*" || $3 ~ pr) && idok($1, $4) && ($5 == "-" || $5 ~ er) &&
           ($6 == "own" || $6 == "repair")
      if (!ok) { printf "migrate: map line %d does not match the grammar\n", NR > "/dev/stderr"; bad = 1; next }
      printf "INSERT INTO m VALUES (%s, %s, %s, %s, %s, %s);\n", sq $1 sq, ($2 == "-" ? sq sq : sq $2 sq),
             sq $3 sq, sq $4 sq, ($5 == "-" ? "NULL" : sq $5 sq), sq $6 sq
    }
    END { if (bad) exit 1 }' "$MAP" || die "the map has errors (above)"
}

# Every chat session of the four providers and the account the map gives it
# (the temporary table st): a rule for its email (its profile's before "*"),
# else, for a session without an email, the one account the other sessions
# of its conversation go to, else the rule for "-".
ST_SQL="
CREATE TEMP TABLE st AS
  SELECT session_id, provider, profile_name, coalesce(lower(account_email), '') AS email,
         $BARE AS cid, CAST(NULL AS INTEGER) AS rule, CAST(NULL AS TEXT) AS target,
         CAST(NULL AS TEXT) AS kind, CAST(NULL AS TEXT) AS how
  FROM chat_sessions WHERE session_kind = 'chat' AND provider IN $PROVIDERS;
UPDATE st SET rule = (SELECT m.rowid FROM m WHERE m.provider = st.provider AND m.email = st.email
                        AND m.profile IN (st.profile_name, '*') ORDER BY m.profile = '*' LIMIT 1), how = 'rule'
 WHERE email <> '';
UPDATE st SET target = (SELECT target FROM m WHERE m.rowid = st.rule),
              kind = (SELECT kind FROM m WHERE m.rowid = st.rule) WHERE rule IS NOT NULL;
UPDATE st SET target = (SELECT min(o.target) FROM st o WHERE o.provider = st.provider AND o.cid = st.cid
                          AND o.email <> '' AND o.target IS NOT NULL), kind = 'own', how = 'follow'
 WHERE email = '' AND cid IS NOT NULL
   AND (SELECT count(DISTINCT o.target) FROM st o WHERE o.provider = st.provider AND o.cid = st.cid
          AND o.email <> '' AND o.target IS NOT NULL) = 1;
UPDATE st SET rule = (SELECT m.rowid FROM m WHERE m.provider = st.provider AND m.email = ''
                        AND m.profile IN (st.profile_name, '*') ORDER BY m.profile = '*' LIMIT 1), how = 'rule'
 WHERE email = '' AND target IS NULL;
UPDATE st SET target = (SELECT target FROM m WHERE m.rowid = st.rule),
              kind = (SELECT kind FROM m WHERE m.rowid = st.rule) WHERE target IS NULL AND rule IS NOT NULL;
"

# The plan, printed by check (on the copy) and, as far as it can be read
# back, by verify (on the migrated file); diff the "sessions" lines.
PLAN_SQL="
SELECT '-- sessions per account: provider | account | sessions';
SELECT 'sessions', provider, target, count(*) FROM st WHERE target IS NOT NULL GROUP BY provider, target ORDER BY 2, 3;
SELECT '-- how: provider | stored email | profile rule | account | kind | how | sessions';
SELECT 'rule', st.provider, CASE WHEN st.email = '' THEN '-' ELSE st.email END,
       coalesce((SELECT profile FROM m WHERE m.rowid = st.rule), '-'), coalesce(st.target, 'NONE'),
       coalesce(st.kind, '-'), coalesce(st.how, 'unmatched'), count(*)
  FROM st GROUP BY 2, 3, 4, 5, 6, 7 ORDER BY 2, 3, 4;
SELECT 'copies merged at the next open', coalesce(sum(n - 1), 0) FROM
  (SELECT count(*) AS n FROM st WHERE cid IS NOT NULL AND target IS NOT NULL GROUP BY provider, target, cid HAVING n > 1);
SELECT 'conversations under two or more accounts', count(*) FROM
  (SELECT 1 FROM st WHERE cid IS NOT NULL AND target IS NOT NULL GROUP BY provider, cid HAVING count(DISTINCT target) > 1);
"

case $CMD in
backup)
  need DB OUT
  case $OUT in *\'*) die "--out must not contain a quote" ;; esac
  [ ! -e "$OUT" ] || die "$OUT exists"
  (umask 077; sqlite3 -bail -readonly "$DB" ".backup '$OUT'")
  [ "$(sqlite3 -readonly "$OUT" 'PRAGMA integrity_check;')" = ok ] || die "backup fails integrity_check"
  for t in chat_sessions chat_sync_conversations chat_sync_listings chat_sync_accounts chat_backfill_cursors; do
    a=$(sqlite3 -readonly "$DB" "SELECT count(*) FROM $t;")
    b=$(sqlite3 -readonly "$OUT" "SELECT count(*) FROM $t;")
    [ "$a" = "$b" ] || die "$t: $a rows live, $b in the backup (is a writer running?)"
    printf '%s: %s rows\n' "$t" "$a"
  done ;;

inventory) # What the email-keyed store holds, per provider and stored email.
  need DB
  sql -readonly <<EOF
SELECT '-- stored accounts: provider | email | sessions | captured | profiles that recorded them';
SELECT provider, coalesce(lower(account_email), '-'), count(*), sum(encrypted_source_blob IS NOT NULL),
       group_concat(DISTINCT profile_name)
  FROM chat_sessions WHERE session_kind = 'chat' AND provider IN $PROVIDERS
 GROUP BY provider, coalesce(lower(account_email), '-') ORDER BY 1, 2;
SELECT '-- sessions: total';
SELECT 'sessions', count(*) FROM chat_sessions WHERE session_kind = 'chat' AND provider IN $PROVIDERS;
SELECT '-- sync rows: provider | key | rows | linking a session';
SELECT provider, CASE WHEN account_key = '' THEN '(unknown)' ELSE account_key END, count(*), sum(session_id IS NOT NULL)
  FROM chat_sync_conversations GROUP BY 1, 2 ORDER BY 1, 2;
SELECT '-- newest sweep per profile: provider | profile | resolved email | reason';
SELECT provider, profile_name, coalesce(lower(last_account_email), '-'), coalesce(last_reason, '-')
  FROM chat_backfill_cursors ORDER BY 1, 2;
EOF
  ;;

probe|list) # Read-only: ask each profile's provider page for its account (probe) or its conversation ids (list).
  need PROVIDER PROFILES OUT
  # The Linux default of agent-browser-profiles (default_base_dir); pass --profiles-dir elsewhere.
  [ -n "$PROFILES_DIR" ] || PROFILES_DIR=${AGENT_BROWSER_PROFILES_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/agent-browser-profiles}
  # Shared helpers of every page function: a paced GET that stops on 429, and
  # the status of the page load itself (Navigation Timing responseStatus), so a
  # throttled page load stops the provider too.
  PRE='const sleep = ms => new Promise(r => setTimeout(r, ms));
  const navStatus = () => { const n = performance.getEntriesByType("navigation")[0]; return n && n.responseStatus; };
  if (navStatus() === 429) return { state: "throttled" };
  let last = 0;
  const get = async (u, h = {}) => {
    const w = last + 2000 * (1 + Math.random() * 0.5) - Date.now(); if (last && w > 0) await sleep(w);
    last = Date.now();
    const r = await fetch(u, { method: "GET", credentials: "include", headers: { Accept: "application/json", ...h } });
    if (r.status === 429) throw "throttled";
    if (!r.ok) return null;
    try { return await r.json(); } catch { return null; }
  };
  const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
  const mail = v => typeof v === "string" && /^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(v) ? v.toLowerCase() : null;'
  js_for() { # js_for <command> <provider>
    case $1:$2 in
    probe:chatgpt) printf '%s\n' "async () => { $PRE
        let s; try { s = JSON.parse(document.body.innerText); } catch { return { state: 'no-answer' }; }
        const id = s && s.user && s.user.id; if (!id) return { state: 'signed-out' };
        return /^user-[A-Za-z0-9]{24}\$/.test(id) ? { state: 'ok', id, email: mail(s.user.email) } : { state: 'invalid' }; }" ;;
    probe:claude) printf '%s\n' "async () => { $PRE
        let b; try { b = JSON.parse(document.body.innerText); } catch { return { state: 'no-answer' }; }
        const a = b && b.account; if (!a) return { state: 'signed-out' };
        const id = String(a.uuid || '').toLowerCase();
        return UUID.test(id) ? { state: 'ok', id, email: mail(a.email_address) } : { state: 'invalid' }; }" ;;
    probe:gemini) printf '%s\n' "async () => { $PRE await sleep(4000);
        const w = window.WIZ_global_data || {}; if (!w.SNlM0e) return { state: 'signed-out' };
        const id = w.S06Grb, others = [w.W3Yyqf, w.qDCSke].filter(v => v !== undefined && v !== null && v !== '');
        const okId = typeof id === 'string' && /^[0-9]{16,25}\$/.test(id) && others.length > 0 && others.every(v => v === id);
        let label = null;
        for (const e of document.querySelectorAll('[aria-label*=\"Google Account\"]')) {
          const m = (e.getAttribute('aria-label') || '').match(/[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\\.[A-Za-z]{2,}/);
          if (m) { label = m[0].toLowerCase(); break; } }
        const email = mail(w.oPEP7c);
        if (!okId || (email && label && email !== label)) return { state: 'invalid' };
        return { state: 'ok', id, email: email || label }; }" ;;
    probe:grok) printf '%s\n' "async () => { $PRE try { await sleep(5000);
        const b = await get('/api/auth/session'); const s = b && b.session;
        if (!s || !s.userId) return { state: 'signed-out' };
        const id = String(s.userId).toLowerCase();
        const c = document.cookie.split(';').map(x => x.trim()).find(x => x.startsWith('x-userid='));
        const cookie = c ? decodeURIComponent(c.slice(9)).toLowerCase() : null;
        if (!UUID.test(id) || (cookie && cookie !== id)) return { state: 'invalid' };
        return { state: 'ok', id, email: mail(s.email) }; } catch (e) { return { state: e === 'throttled' ? e : 'error' }; } }" ;;
    list:chatgpt) printf '%s\n' "async () => { $PRE try {
        const s = await get('/api/auth/session'); if (!s || !s.accessToken) return { state: 'signed-out' };
        const h = { Authorization: 'Bearer ' + s.accessToken };
        if (s.account && s.account.id) h['ChatGPT-Account-Id'] = s.account.id;
        const ids = new Set();
        for (const arch of ['', '&is_archived=true']) {
          for (let off = 0, n = 0; n < 60; n++) {
            const p = await get('/backend-api/conversations?offset=' + off + '&limit=100&order=updated' + arch, h);
            if (!p) return { state: 'error' };
            const items = p.items || []; if (!items.length) break;
            items.forEach(i => i && i.id && ids.add(i.id)); off += items.length;
            if (typeof p.total === 'number' && off >= p.total) break;
          }
        }
        return { state: 'ok', ids: [...ids] }; } catch (e) { return { state: e === 'throttled' ? e : 'error' }; } }" ;;
    list:grok) printf '%s\n' "async () => { $PRE try { await sleep(5000);
        const ids = new Set(); let tok = '';
        for (let n = 0; n < 25; n++) {
          const p = await get('/rest/app-chat/conversations?pageSize=100' + (tok ? '&pageToken=' + encodeURIComponent(tok) : ''));
          if (!p) return { state: n ? 'error' : 'signed-out' };
          (p.conversations || []).forEach(c => { const id = c && (c.conversationId || c.id); if (id) ids.add(id); });
          if (!p.nextPageToken) break; tok = p.nextPageToken;
        }
        return { state: 'ok', ids: [...ids] }; } catch (e) { return { state: e === 'throttled' ? e : 'error' }; } }" ;;
    *) die "$1 is not available for $2" ;;
    esac
  }
  url_for() { case $1 in chatgpt) echo https://chatgpt.com/api/auth/session ;; claude) echo https://claude.ai/api/bootstrap ;;
                         gemini) echo https://gemini.google.com/app ;; grok) echo https://grok.com/ ;; esac; }
  (umask 077; [ -e "$OUT" ] || : > "$OUT")
  for prov in $(printf '%s' "$PROVIDER" | tr ',' ' '); do
    js=$(js_for "$CMD" "$prov")
    for p in $(printf '%s' "$PROFILES" | tr ',' ' '); do
      lock=$PROFILES_DIR/$p/browsers/chromium/SingletonLock
      if [ -L "$lock" ] || [ -e "$lock" ]; then state=in-use; raw='{}'
      else
        raw=$("$AH" browser eval --profile "$p" --url "$(url_for "$prov")" --js "$js" --timeout 300 --json 2>/dev/null) || true
        inst=$(printf '%s' "$raw" | jq -r '.instance_id // empty' 2>/dev/null) || inst=''
        [ -z "$inst" ] || "$AH" browser instance kill "$inst" >/dev/null 2>&1 || true
        state=$(printf '%s' "$raw" | jq -r '.result.value.state // "error"' 2>/dev/null) || state=error
      fi
      if [ "$CMD" = probe ]; then
        printf '%s' "$raw" | jq -r --arg prov "$prov" --arg p "$p" --arg st "$state" --arg t "$(now)" \
          '[$prov, $p, $st, (.result.value.id // "-"), (.result.value.email // "-"), $t] | @tsv' >> "$OUT" 2>/dev/null \
          || printf '%s\t%s\terror\t-\t-\t%s\n' "$prov" "$p" "$(now)" >> "$OUT"
      else
        printf '%s' "$raw" | jq -c --arg prov "$prov" --arg p "$p" --arg st "$state" \
          '{provider: $prov, profile: $p, state: $st, ids: [(.result.value.ids // [])[] | strings | select(test("^[A-Za-z0-9_-]+$"))]}' \
          >> "$OUT" 2>/dev/null || printf '{"provider":"%s","profile":"%s","state":"error","ids":[]}\n' "$prov" "$p" >> "$OUT"
      fi
      printf '%s %s %s: %s\n' "$(now)" "$prov" "$p" "$state"
      [ "$state" != throttled ] || { echo "stopping $prov after a 429"; break; }
      sleep 8
    done
  done ;;

overlap) # D5: how many of the selected sessions' conversations the listing names.
  need DB PROVIDER EMAIL LISTING
  # One account's complete listing, or no evidence: one profile, every line ok.
  n=$(jq -r --arg prov "$PROVIDER" 'select(.provider == $prov) | .profile' "$LISTING" | sort -u | wc -l | tr -d ' ')
  [ "$n" = 1 ] || die "$LISTING holds $n profiles' listings of $PROVIDER: list one profile per file"
  bad=$(jq -r --arg prov "$PROVIDER" 'select(.provider == $prov and .state != "ok") | .state' "$LISTING" | head -n 1)
  [ -z "$bad" ] || die "$LISTING holds a listing of $PROVIDER that ended $bad: an incomplete listing is no evidence"
  { echo "CREATE TEMP TABLE l (cid TEXT PRIMARY KEY) WITHOUT ROWID;"
    jq -r --arg prov "$PROVIDER" --arg q "'" 'select(.provider == $prov and .state == "ok") | .ids[]
      | select(test("^[A-Za-z0-9_-]+$")) | "INSERT OR IGNORE INTO l VALUES (" + $q + . + $q + ");"' "$LISTING"
    echo "SELECT 'listed conversations', count(*) FROM l;"
    echo "WITH sel AS ($SEL) SELECT 'selected sessions', count(*) FROM sel
          UNION ALL SELECT 'their conversation is in the listing', count(*) FROM sel WHERE cid IN (SELECT cid FROM l)
          UNION ALL SELECT 'their conversation is not in the listing', count(*) FROM sel WHERE cid NOT IN (SELECT cid FROM l);"
  } | sql -readonly ;;

d1) # Duplicate conversations under another email.
  need DB PROVIDER EMAIL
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
others AS (SELECT $BARE AS cid FROM chat_sessions
           WHERE session_kind = 'chat' AND provider = :provider AND provider_conversation_id IS NOT NULL
             AND account_email IS NOT NULL AND lower(account_email) <> :email)
SELECT 'selected sessions', count(*) FROM sel
UNION ALL SELECT 'with a copy under another email', count(*) FROM sel WHERE cid IN (SELECT cid FROM others)
UNION ALL SELECT 'with no copy under another email', count(*) FROM sel WHERE cid NOT IN (SELECT cid FROM others);
SELECT '-- other emails holding a copy: email | conversations';
WITH sel AS ($SEL)
SELECT lower(c.account_email), count(DISTINCT $BARE) FROM chat_sessions c
WHERE c.session_kind = 'chat' AND c.provider = :provider AND c.provider_conversation_id IS NOT NULL
  AND c.account_email IS NOT NULL AND lower(c.account_email) <> :email
  AND $BARE IN (SELECT cid FROM sel)
GROUP BY lower(c.account_email);
EOF
  ;;

d2) # When the sessions were written, and what the store recorded around them.
  need DB PROVIDER EMAIL
  sql -readonly <<EOF
SELECT '-- sessions: session | profile | created_at | updated_at | last_synced_at | sync key | body_state';
WITH sel AS ($SEL)
SELECT s.session_id, s.profile_name, s.created_at, s.updated_at, coalesce(s.last_synced_at, '-'),
       coalesce(c.account_key, '(no sync row)'), coalesce(c.body_state, '-')
FROM chat_sessions s LEFT JOIN chat_sync_conversations c ON c.session_id = s.session_id
WHERE s.session_id IN (SELECT session_id FROM sel) ORDER BY s.last_synced_at;
SELECT '-- listings under the email: context | listing started | listing completed';
SELECT account_context, coalesce(last_listing_started_at, '-'), coalesce(last_listing_completed_at, '-')
FROM chat_sync_accounts WHERE provider = :provider AND account_key = 'email:' || :email;
SELECT '-- sweeps of the provider: profile | last outcome at | reason | last success | resolved email';
SELECT profile_name, coalesce(last_outcome_at, '-'), coalesce(last_reason, 'ok/none'),
       coalesce(last_success_at, '-'),
       CASE WHEN last_account_email IS NULL THEN 'none'
            WHEN lower(last_account_email) = :email THEN 'this'
            WHEN :right <> '' AND lower(last_account_email) = :right THEN 'right'
            ELSE 'other' END
FROM chat_backfill_cursors WHERE provider = :provider AND (:profile = '' OR profile_name = :profile)
ORDER BY profile_name;
EOF
  ;;

d3) # The profile's recorded emails, classified; values are never printed.
  need METADATA EMAIL
  jq -r --arg email "$EMAIL" --arg right "$RIGHT" '
    def class: if . == null or . == "" then "absent"
               elif ascii_downcase == $email then "this"
               elif $right != "" and ascii_downcase == $right then "right"
               else "other" end;
    "email: \(.email | class)",
    ((.providerEmails // {}) | to_entries[] | "providerEmails.\(.key): \(.value | class)")
  ' "$METADATA" ;;

draft) # A first map: each stored email that a probe reported for its provider, with that id.
  need DB PROBE
  { echo "CREATE TEMP TABLE pr (provider TEXT, profile TEXT, state TEXT, id TEXT, email TEXT);"
    ER="^$EMAIL_RE\$" PR="^$PROFILE_RE\$" awk -F '\t' -v sq="'" '
      BEGIN { er = ENVIRON["ER"]; pr = ENVIRON["PR"] }
      NF == 6 && $1 ~ /^(chatgpt|claude|gemini|grok)$/ && $2 ~ pr && $3 == "ok" && $4 ~ /^[A-Za-z0-9-]+$/ && ($5 == "-" || $5 ~ er) {
        printf "INSERT INTO pr VALUES (%s, %s, %s, %s, %s);\n", sq $1 sq, sq $2 sq, sq $3 sq, sq $4 sq, ($5 == "-" ? "NULL" : sq $5 sq) }' "$PROBE"
    cat <<EOF
.mode tabs
SELECT '# provider' || char(9) || 'stored email' || char(9) || 'profile' || char(9) || 'account' || char(9) || 'label' || char(9) || 'kind';
SELECT CASE WHEN email = '-' THEN '# NO EMAIL (' || sessions || ' sessions; they follow their conversation, so add a rule only for what check leaves unmatched): '
            WHEN n = 1 THEN '' ELSE '# DECIDE (' || n || ' ids reported for this email; ' || sessions || ' sessions): ' END ||
       provider, email, '*', CASE WHEN n = 1 THEN 'id:' || id ELSE '?' END, CASE WHEN email = '-' THEN '-' ELSE email END, 'own'
FROM (SELECT g.provider, g.email, g.sessions,
             (SELECT count(DISTINCT pr.id) FROM pr WHERE pr.provider = g.provider AND pr.email = g.email) AS n,
             (SELECT min(pr.id) FROM pr WHERE pr.provider = g.provider AND pr.email = g.email) AS id
      FROM (SELECT provider, coalesce(lower(account_email), '-') AS email, count(*) AS sessions FROM chat_sessions
            WHERE session_kind = 'chat' AND provider IN $PROVIDERS GROUP BY 1, 2) g)
ORDER BY provider, email;
EOF
  } | sql -readonly ;;

check) # The plan for the approved map, on the copy; nothing is written.
  need DB MAP
  MAPSQL=$(map_sql) || exit 2
  { printf "%s\n" "$MAPSQL"; printf "%s\n" "$ST_SQL"; printf "%s\n" "$PLAN_SQL"
    if [ -n "$PROBE" ]; then
      echo "CREATE TEMP TABLE pr (provider TEXT, id TEXT);"
      awk -F '\t' -v sq="'" 'NF == 6 && $3 == "ok" && $1 ~ /^(chatgpt|claude|gemini|grok)$/ && $4 ~ /^[A-Za-z0-9-]+$/ {
        printf "INSERT INTO pr VALUES (%s, %s);\n", sq $1 sq, sq $4 sq }' "$PROBE"
      echo "SELECT 'account ids no probe reported (check each)', count(*) FROM (SELECT DISTINCT provider, target FROM m
              WHERE substr(target, 1, 3) = 'id:' AND NOT EXISTS (SELECT 1 FROM pr WHERE pr.provider = m.provider AND 'id:' || pr.id = m.target));"
    fi
    echo "SELECT 'sessions with no account (must be 0)', count(*) FROM st WHERE target IS NULL;
          SELECT 'accounts with two labels (must be 0)', count(*) FROM (SELECT 1 FROM m GROUP BY provider, target HAVING count(DISTINCT coalesce(label, '')) > 1);
          SELECT 'map rules no session uses', count(*) FROM m WHERE rowid NOT IN (SELECT rule FROM st WHERE rule IS NOT NULL);
          SELECT 'sync rows dropped (they link no session)', count(*) FROM chat_sync_conversations WHERE session_id IS NULL;
          SELECT 'expected (the --expected of apply)', count(*) FROM st;"
  } | sql -readonly ;;

apply)
  need DB MAP EXPECTED
  MAPSQL=$(map_sql) || exit 2
  { echo "PRAGMA foreign_keys = OFF;"; echo "BEGIN IMMEDIATE;"; printf "%s\n" "$MAPSQL"; printf "%s\n" "$ST_SQL"
    cat <<EOF
CREATE TEMP TABLE guard (what TEXT NOT NULL, ok INTEGER NOT NULL);
CREATE TEMP TABLE guard_holds (ok INTEGER NOT NULL CHECK (ok = 1));
INSERT INTO guard SELECT 'the store is an email-keyed store (HBR7) that is not migrated yet',
  NOT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'chat_accounts')
  AND EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'chat_account_rekeys')
  AND EXISTS (SELECT 1 FROM pragma_table_info('chat_backfill_cursors') WHERE name = 'last_account_email')
  AND EXISTS (SELECT 1 FROM pragma_table_info('chat_sync_accounts') WHERE name = 'provider_user_id');
INSERT INTO guard SELECT 'every chat session has an account', NOT EXISTS (SELECT 1 FROM st WHERE target IS NULL);
INSERT INTO guard SELECT 'the sessions are the ones checked', (SELECT count(*) FROM st) = CAST(:expected AS INTEGER);
INSERT INTO guard SELECT 'each account has one label',
  NOT EXISTS (SELECT 1 FROM m GROUP BY provider, target HAVING count(DISTINCT coalesce(label, '')) > 1);
SELECT CASE ok WHEN 1 THEN 'holds: ' ELSE 'FAILS: ' END || what FROM guard;
INSERT INTO guard_holds SELECT ok FROM guard;

-- The account-keyed schema (Chat-History-Sync-State.md §4.2). Columns are
-- appended in the order the release's ensure_schema appends them.
ALTER TABLE chat_sessions ADD COLUMN account_key TEXT;
ALTER TABLE chat_backfill_cursors ADD COLUMN last_account_key TEXT;
CREATE INDEX idx_chat_sessions_account_conv ON chat_sessions (provider, account_key, provider_conversation_id);
CREATE TABLE chat_accounts (
    provider             TEXT NOT NULL,
    account_key          TEXT NOT NULL,
    provider_account_id  TEXT,
    email                TEXT,
    email_reported_at    TEXT,
    first_seen_at        TEXT NOT NULL,
    archived_at          TEXT,
    PRIMARY KEY (provider, account_key),
    CHECK ((archived_at IS NULL AND provider_account_id IS NOT NULL AND account_key = 'id:' || provider_account_id)
        OR (archived_at IS NOT NULL AND provider_account_id IS NULL AND account_key GLOB 'archived:[1-9]*'))
) WITHOUT ROWID;

-- One account per map account, labelled as the map says.
INSERT INTO chat_accounts (provider, account_key, provider_account_id, email, email_reported_at, first_seen_at, archived_at)
SELECT provider, target, CASE WHEN substr(target, 1, 3) = 'id:' THEN substr(target, 4) END, max(label), NULL,
       strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
       CASE WHEN substr(target, 1, 9) = 'archived:' THEN strftime('%Y-%m-%dT%H:%M:%fZ', 'now') END
  FROM m GROUP BY provider, target;

-- Sessions: the account, and its label in the plaintext column.
UPDATE chat_sessions SET
  account_key = (SELECT target FROM st WHERE st.session_id = chat_sessions.session_id),
  account_email = (SELECT a.email FROM st JOIN chat_accounts a ON a.provider = st.provider AND a.account_key = st.target
                    WHERE st.session_id = chat_sessions.session_id)
 WHERE session_id IN (SELECT session_id FROM st);

-- Sync rows follow their session. Where two of them would hold one
-- conversation of one account, one is kept (the next open merges the
-- sessions, Chat-History-Sync-State.md §6.3). Rows that link no session
-- hold no content and are dropped; the next listing writes them again.
CREATE TEMP TABLE sr AS SELECT c.provider, c.provider_conversation_id AS cid, c.session_id, st.target
  FROM chat_sync_conversations c JOIN st ON st.session_id = c.session_id;
CREATE TEMP TABLE keep AS SELECT provider, target, cid, min(session_id) AS session_id, count(*) AS n
  FROM sr GROUP BY provider, target, cid;
DELETE FROM chat_sync_listings;
DELETE FROM chat_sync_conversations WHERE session_id IS NULL OR session_id NOT IN (SELECT session_id FROM keep);
UPDATE chat_sync_conversations
   SET account_key = (SELECT target FROM keep WHERE keep.session_id = chat_sync_conversations.session_id),
       encrypted_envelope_blob = NULL;
-- Read again: a kept row whose account holds another copy, and every
-- session a repair rule moved, so the next read seals the right email.
UPDATE chat_sync_conversations
   SET body_state = CASE WHEN body_state IN ('fetched', 'empty', 'discovered') THEN 'stale' ELSE body_state END,
       fetched_remote_updated_at = NULL
 WHERE session_id IN (SELECT session_id FROM keep WHERE n > 1)
    OR session_id IN (SELECT session_id FROM st WHERE kind = 'repair');

-- Listing progress and throttle windows were kept per email: they start again.
DELETE FROM chat_sync_accounts;
DELETE FROM chat_sync_account_throttle;

-- Per-profile outcomes: the account of the newest sweep, by the same rules,
-- when the rule names the email's own live account. A profile whose rule
-- is a repair or an archive records nothing; its next sweep records it.
UPDATE chat_backfill_cursors SET last_account_key = (
    SELECT CASE WHEN m.kind = 'own' AND substr(m.target, 1, 3) = 'id:' THEN m.target END FROM m WHERE m.provider = chat_backfill_cursors.provider
       AND m.email = lower(chat_backfill_cursors.last_account_email)
       AND m.profile IN (chat_backfill_cursors.profile_name, '*') ORDER BY m.profile = '*' LIMIT 1)
 WHERE last_account_email IS NOT NULL;
UPDATE chat_backfill_cursors
   SET last_reason = 'account-id-unavailable',
       last_error_detail = 'recorded before the account-key migration; run the backfill again'
 WHERE last_reason IN ('account-unknown', 'account-email-changed');

-- What only the email key needed.
ALTER TABLE chat_backfill_cursors DROP COLUMN last_account_email;
ALTER TABLE chat_sync_accounts DROP COLUMN provider_user_id;
DROP TABLE chat_account_rekeys;
DROP INDEX idx_chat_sessions_provider_conv;

SELECT 'sessions moved', count(*) FROM st;
SELECT 'accounts', count(*) FROM chat_accounts;
SELECT 'sync rows kept', count(*) FROM chat_sync_conversations;
SELECT 'sync rows to read again', count(*) FROM chat_sync_conversations WHERE fetched_remote_updated_at IS NULL AND body_state = 'stale';
COMMIT;
EOF
  } | sql '' ;;

verify) # On the migrated file, before the new release opens it.
  need DB
  sql -readonly <<EOF
SELECT '-- sessions per account: provider | account | sessions';
SELECT 'sessions', provider, account_key, count(*) FROM chat_sessions
 WHERE session_kind = 'chat' AND provider IN $PROVIDERS GROUP BY provider, account_key ORDER BY 2, 3;
SELECT 'copies merged at the next open', coalesce(sum(n - 1), 0) FROM
  (SELECT count(*) AS n FROM chat_sessions WHERE session_kind = 'chat' AND provider IN $PROVIDERS
     AND provider_conversation_id IS NOT NULL GROUP BY provider, account_key, $BARE HAVING n > 1);
SELECT 'conversations under two or more accounts', count(*) FROM
  (SELECT 1 FROM chat_sessions WHERE session_kind = 'chat' AND provider IN $PROVIDERS
     AND provider_conversation_id IS NOT NULL GROUP BY provider, $BARE HAVING count(DISTINCT account_key) > 1);
SELECT '-- must all be 0';
SELECT 'sessions without an account', count(*) FROM chat_sessions
 WHERE session_kind = 'chat' AND provider IN $PROVIDERS AND account_key IS NULL;
SELECT 'sessions whose account is not recorded', count(*) FROM chat_sessions s
 WHERE s.session_kind = 'chat' AND s.provider IN $PROVIDERS
   AND NOT EXISTS (SELECT 1 FROM chat_accounts a WHERE a.provider = s.provider AND a.account_key = s.account_key);
SELECT 'sync rows under an email or unknown key', count(*) FROM chat_sync_conversations
 WHERE account_key = '' OR account_key LIKE 'email:%';
SELECT 'sync rows whose account differs from their session', count(*) FROM chat_sync_conversations c
  JOIN chat_sessions s ON s.session_id = c.session_id WHERE c.account_key IS NOT s.account_key;
SELECT 'sync rows naming no session', count(*) FROM chat_sync_conversations c
 WHERE c.session_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM chat_sessions s WHERE s.session_id = c.session_id);
SELECT 'aliases naming no session', count(*) FROM chat_session_aliases a
 WHERE NOT EXISTS (SELECT 1 FROM chat_sessions s WHERE s.session_id = a.session_id);
SELECT 'profiles pointing at no account', count(*) FROM chat_backfill_cursors b WHERE last_account_key IS NOT NULL
   AND NOT EXISTS (SELECT 1 FROM chat_accounts a WHERE a.provider = b.provider AND a.account_key = b.last_account_key);
SELECT 'listing and account rows', (SELECT count(*) FROM chat_sync_listings) + (SELECT count(*) FROM chat_sync_accounts);
SELECT '-- integrity';
PRAGMA integrity_check;
EOF
  ;;

*) die "unknown command $CMD" ;;
esac
```
