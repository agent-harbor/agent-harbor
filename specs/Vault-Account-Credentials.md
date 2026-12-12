<!-- cspell:ignore credstatus acctstatus -->

# Vault Accounts and Their Credentials

> **Status:** ☐ Approved 2026-10-27 (approved by the operator's instruction to implement VAR-AREQ1 and VAR-AREQ2), with every item of
> [§ For the operator's approval](#for-the-operators-approval). Phase 1 of 3
> is implemented: the two-level data model and object layout (Q81,
> Q83), identity (Q82), status objects (Q87), the merge rules (Q71, Q88), the
> local view (Q67) and the listing (Q90). Phase 2 is implemented (2026-10-27):
> claims, handover and adoption on credentials with their journals and the
> claim's compare-and-set (Q92, Q72), minting in an existing account (Q85,
> without the daemon's unattended trigger), retire and remove at both levels
> (Q89) and `merge` (Q82 rule 5). Phase 3 is implemented (2026-10-27): limits
> and selection per account (Q86, with the limit view of the custodian's
> unattended sync, Q75), the rest of the migration (Q91, verified end to end),
> the holder's rows of Q76 (`secret_missing`, the proxy's refusals), and the
> phase 2 leftovers listed in
> [§ Implementation notes (phase 3)](#implementation-notes-phase-3). It revises the approved
> [Vault-Account-Registry.md](Vault-Account-Registry.md) (approved 2026-10-26,
> commit `bd53ba150`) with the operator's refinement that an **account** and
> the **credentials minted in it** are different things. Decisions Q81-Q92
> continue the series indexed in
> [Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions). Where an
> approved decision Q67-Q79 changes, the approved text stays in
> Vault-Account-Registry.md with a marker, and
> [§ What changes in Q67-Q79](#what-changes-in-q67-q79) lists each change.
>
> Serves [VAR-AREQ1](Credentials-Management.md#var-areq1-every-account-the-fleet-uses-is-managed-and-observed-in-the-vault)
> and [VAR-AREQ2](Credentials-Management.md#var-areq2-one-account-can-be-used-on-several-devices-at-once).
>
> Companion files:
> [Vault-Account-Credentials-Operations.md](Vault-Account-Credentials-Operations.md)
> (minting a credential, selection and limits per account, retire and remove,
> the CLI) and
> [Vault-Account-Credentials-Migration.md](Vault-Account-Credentials-Migration.md)
> (migration of the current deployment, verification).

## For the operator's approval

✓ Approved 2026-10-27, every item below (approved by the operator's instruction to implement VAR-AREQ1 and VAR-AREQ2).

**What changed against `bd53ba150`.** The approved registry kept one record
per login and called it an account. This revision splits it in two: the
account (listed once, with its plan, limits and selection) and the
credentials minted in it (one per device that needs a credential file, each
non-reusable one with exactly one holder). The approved decisions stay in
[Vault-Account-Registry.md](Vault-Account-Registry.md), marked **Revised by**
where this revision changes them; [§ What changes in Q67-Q79](#what-changes-in-q67-q79)
lists every change. Nothing approved is reworded silently.

**Areq changes**
([Credentials-Management.md § Vault Account Registry](Credentials-Management.md#vault-account-registry)):

- VAR-AREQ1, one phrase. Approved: "and for each one which device holds its
  secret"; approved 2026-10-27: "and for each one its credentials and which device
  holds each one's secret". The outcome is unchanged.
- VAR-AREQ2, new: "One account can be used on several devices at once",
  with the operator's means (a credential minted per device) recorded as a
  non-negotiable constraint.

**Decisions that need the operator's specific confirmation:**

1. **Accounts found to share an identity are reported, never merged
   automatically** (Q82 rule 5): they stay separate until the operator runs
   the new `ah credentials merge`. A wrong merge would pool two accounts'
   limits and selection, so it is never inferred.
2. **Importing a rotating login into an existing account** (Q84, Q85) is
   allowed only after the copy checks and the operator's confirmation on a
   terminal that the login was signed in on this device; without a terminal
   it is refused, and `ah credentials add` (which runs the sign-in itself)
   is the path that needs no such confirmation.
3. **New command-line surface** (Q85, Q89, Q90): the `merge` command; the
   credential selector `<agent>:<name>/<credential>`; `--device-code` on
   `mint` (Codex's device flow); `--same-account`; the user-configuration
   key `[credentials.minting] on-demand-accounts`.
4. **Limits shared across devices** (Q86): every device and the proxy report
   their live sessions per account as account-limits observations of a new
   kind, `load`, and the custodian's sync writes a limit view
   (`account-limits-view.json`) that the proxy reads.
5. **The JSON of `list` and `status`** (Q90) replaces the approved, never
   shipped account-level `holder`, `holder_state`, `secret_here` and
   `distribution` of Q79 by a `credentials` array.
6. **A known limit of compatibility** (Q83): a device that holds a
   credential other than the one older releases are shown must not be
   downgraded, because an older release would retire that credential's key
   file ([§ The account entry](#the-account-entry)).

## The operator's refinement

Stated on 2026-10-26: "we need to discriminate between accounts and
non-reusable credentials minted in a particular account. It's possible to use
the same account on multiple computers and our system should allow for this
by minting multiple credential files when the third-party agent/client needs
them." It is recorded as
[VAR-AREQ2](Credentials-Management.md#var-areq2-one-account-can-be-used-on-several-devices-at-once).

The approved design keeps one record per login and calls it an account. A
second sign-in to the same ChatGPT account on another computer is then either
a second account (whose limits are counted as if they were separate, which
they are not) or a conflict (`credential_held_elsewhere`). Both are wrong:
the provider counts usage per account, and a new sign-in starts a new token
family that conflicts with no other
([Credential-Minting-and-Sync.md § ChatGPT Sign-In](Credential-Minting-and-Sync.md#chatgpt-sign-in-codex-opencode-and-amp-compared),
item 2). [CRED-AREQ6](Credential-Automation.md#cred-areq6-multi-executor-lineage-and-device-binding-safety)
already names the unit of safety a per-`(agent, account, executor)` lineage;
this design gives that lineage a record of its own.

## Summary

- **Two levels (Q81).** An **account** is the subscription identity: the
  provider and the provider's account (a ChatGPT account, a Claude
  subscription, a Google account), listed once, with its state, plan and
  limits. A **credential** is one thing minted in that account: a sign-in
  (a rotating OAuth token family) or a reusable secret (an API key, a setup
  token, a Google OAuth login).
- **One holder per non-reusable credential; several per account (Q84).**
  Each device that uses an account gets its own credential, so several
  computers and the proxy custodian use one account at once and no refresh
  token is ever used by two devices. The custodian is one holder among
  others, not the only way to share an account.
- **Identity decides membership (Q82).** A credential belongs to an account
  when the provider's account identifier in the credential's own claims
  matches the account's. Different identities are never merged; a new
  credential never splits one identity over two active accounts; two
  accounts found to share one are reported and merged only on the
  operator's command; where the provider gives no identifier, the operator
  asserts it.
- **Objects (Q83, Q87).** The account entry `acct/<name>/<agent>` keeps the
  approved wire shape; each credential has an entry
  `cred/<name>/<agent>/<id>`, and each non-reusable credential a status
  object written only by its holder. No shared object carries a
  non-reusable secret.
- **Limits and selection are per account (Q86).** A limit observed on any
  credential limits the account on every device; caps, affinity and
  switching count across the account's credentials.
- **Minting (Q85), retire and remove (Q89), CLI (Q90)** are in
  [the operations file](Vault-Account-Credentials-Operations.md); the
  migration (Q91) makes each of today's logins an account with one
  credential, without a sign-in.

## Terms

- **Account**: the subscription identity, `<agent>:<name>` as today
  ([Account-Limits-Dashboard.md § Terminology](Account-Limits-Dashboard.md#terminology)).
  It is what an operator selects, what a limit applies to and what a policy
  names. It carries no secret of its own.
- **Credential**: one secret minted in an account, identified by a
  credential id and a label unique within the account. Its kind is either:
  - **non-reusable**: a rotating OAuth token family (`RotatingToken`:
    Codex ChatGPT, Claude Code's `claudeAiOauth`, `grok login` and the other
    rotating logins of
    [Credential-Automation.md § Credential Kinds](Credential-Automation.md#credential-kinds-and-multi-executor-sync-strategy)).
    It has exactly one **holder** device;
  - **reusable**: any credential several devices may use at once (an API
    key, a setup token, a Google OAuth login). It is sealed for every
    device, as today (CRED-AREQ2), and has no holder.
- **Holder**: the vault device whose store keeps a non-reusable
  credential's token pair. Every enrolled device can be a holder, of any
  number of credentials.
- **Custodian**: as in
  [Vault-Account-Registry.md § Terms](Vault-Account-Registry.md#terms): the
  holder device whose store the remote LLM proxy serves.
- **Active credential of an account on a device**: the one credential of
  the account the device launches with or serves (§ Local registry).
- **Identity**: `provider_account_sha256` of an account or credential
  (Q82).

## Data model and vault objects (Q83)

Serves: VAR-AREQ1, VAR-AREQ2.

| Object                                             | One per                 | Written by                                   | Secret                                                                    |
| -------------------------------------------------- | ----------------------- | -------------------------------------------- | ------------------------------------------------------------------------- |
| Account entry `acct/<name>/<agent>`                | Account                 | Any device (lifecycle, descriptive)          | The account's **primary reusable credential**, when it has one; else none |
| Credential entry `cred/<name>/<agent>/<id>`        | Credential              | Its holder (custody); any device (lifecycle) | A non-primary reusable credential's secret; never a non-reusable one      |
| Credential status `credstatus/<name>/<agent>/<id>` | Non-reusable credential | Its holder only                              | None                                                                      |
| Handover object (unchanged, Q72)                   | Handover in flight      | The handing device                           | The token pair, sealed to the target device                               |

On disk the sanitized ids are `acct_<name>_<agent>`, `cred_<name>_<agent>_<id>`
and `credstatus_<name>_<agent>_<id>`. A locked-vault push withholds none of
them, because none holds a non-reusable secret; a `cred/` object with a
reusable secret follows the sync policy of its kind
([Credential-Minting-and-Sync.md § Sync Policy by Credential Tier](Credential-Minting-and-Sync.md#sync-policy-by-credential-tier)).

### The account entry

The envelope stays `ah-registry-credential/v1`, with the shapes of
[Vault-Account-Registry.md § The held entry](Vault-Account-Registry.md#the-held-entry-q68),
so a release from before this design keeps reading it as it would read the
approved design's entry:

- **With a primary reusable credential** (a shared API key, setup token or
  Google login): `credential` is that credential's sealed secret, exactly
  as today. Every device materializes it, older releases included.
- **Without one, while the account has an active non-reusable credential**:
  the holder-tombstone shape (`tombstone: true`, `credential: null`) with a
  **compatibility holder** in `holder`: the custody fields of the active
  non-reusable credential that the proxy serves with the earliest
  `holder.since`, else of the one with the earliest `holder.since`, ties by
  credential id. It is derived from the credential entries, recomputed by
  whichever device writes the account entry, and read only by older
  releases; this release never takes custody from it.
- **Retired or removed**: the deletion-tombstone shapes of Q68, unchanged.
- **With no active credential at all**: the holder-tombstone shape with
  `holder: null` is not used, because an older release would ignore it and
  reseal over it (Q68). Such an active account is written as a deletion
  tombstone with `entry.state = "active"`; an older release then deletes
  any copy it has and seals nothing, and this release lists the account
  `active, no credential`.

What an older release does with these shapes is what it does with today's
holder tombstone: it materializes nothing, and on every device except the
compatibility holder it retires its local copy of the account's login
(renamed, never deleted, Q19). That is safe for every device that runs an
older release, because an older release never records a credential, so
none of its logins is a credential entry. A device that holds a credential
other than the compatibility holder's must therefore not be downgraded: an
older release there would retire that credential's key file at its first
pull. Upgrading again lists it `secret missing` (Q76), and `reauth` of
that credential restores it.

`entry` gains, besides the approved fields:

```json
{
  "entry": {
    "revision": 9,
    "state": "active",
    "retired_at": null,
    "updated_at": "2026-10-26T12:00:00Z",
    "updated_by": "<device id>",
    "descriptive_updated_at": "2026-10-20T08:00:00Z",
    "identity": {
      "provider_account_sha256": "<hex>",
      "source": "claims",
      "limit_provider": "openai-chatgpt"
    },
    "primary_credential": "c-3f9a1c2b7d10",
    "merged_into": null
  }
}
```

- `identity.source`: `claims` (read from a credential's claims, Q82),
  `asserted` (the operator asserted it, no identifier available) or
  `unknown`.
- `primary_credential`: the credential id whose secret the envelope
  carries, or `null`.
- `merged_into`: set on the removed entry of an account merged into another
  (Q82); readers resolve the old name to that account.
- Plan and limits are **not** in the entry: they are observations, kept in
  the credential status objects (Q87) and the account-limits store.

### The credential entry

```json
{
  "format": "ah-account-credential/v1",
  "account": { "name": "work-a", "agent": "Codex", "created": "2026-10-20T08:00:00Z" },
  "credential": {
    "id": "c-3f9a1c2b7d10",
    "label": "proxy-host",
    "kind": "non-reusable",
    "credential_kind": "rotating-token",
    "minted_at": "2026-10-26T09:00:00Z",
    "minted_on": "<device id>",
    "minted_by": "device-code",
    "family_sha256": "<hex>",
    "provider_account_sha256": "<hex>"
  },
  "holder": {
    "device": "<holder device id>",
    "device_name": "<holder device name>",
    "since": "2026-10-26T09:00:00Z",
    "serves": "llm-proxy",
    "custody": "held",
    "handover_from": null,
    "handed_over_refresh_token_sha256": null
  },
  "secret": null,
  "secret_in": null,
  "entry": {
    "revision": 3,
    "state": "active",
    "retired_at": null,
    "updated_at": "2026-10-26T09:00:00Z",
    "updated_by": "<device id>"
  }
}
```

- `id`: `c-` and 12 random hex digits, chosen when the credential is
  recorded; never reused. `label`: unique among the account's credentials;
  by default the minting device's name for a non-reusable credential
  (`-2`, `-3` on a collision) and the kind's word for a reusable one
  (`api-key`, `setup-token`, `google-oauth`). It is what the CLI shows and
  what a credential selector names (Q89).
- `account.created`: the account generation the credential belongs to. A
  credential entry of an earlier generation (the account removed and added
  again) is never listed under the new one.
- `kind`: `non-reusable` or `reusable`, from `RefreshTokenSemantics::of`
  ([Credential-Automation.md § Credential Kinds](Credential-Automation.md#credential-kinds-and-multi-executor-sync-strategy)).
- `minted_by`: `sign-in` (the agent's own login, run by `add`, `mint` or
  `login`), `device-code`, `unattended-login` (Credential-Automation with
  stored factors), `import`, `adoption` (Q77), `migration` (Q91) or
  `handover` (kept from the first record; a handover changes `holder`, not
  `minted_by`).
- `family_sha256`: SHA-256 of the refresh token the credential had when it
  was first recorded. It identifies a copy taken at that moment (Q84); it
  is never updated by a refresh. Empty for a reusable credential.
- `holder`: the approved holder record of Q68, moved here, with `serves`
  (`llm-proxy` or `device`) and `custody` (`held`, `handover-pending`).
  `null` for a reusable credential.
- `secret`: a reusable credential's sealed secret when it is not the
  primary one; `secret_in: "account-entry"` for the primary one. Always
  `null` for a non-reusable credential.

### Local registry

A device's `accounts.toml` stays a view of the vault (Q67), keyed by
account. An account entry gains a `[[accounts.credentials]]` table per
credential of the account, holding the credential entry's fields, and, for
a credential whose secret is on this device, `key_path` (relative to the
credentials directory). The holder record of
[Remote-LLM-Proxy-Held-Logins.md § Holding a login](Remote-LLM-Proxy-Held-Logins.md#holding-a-login)
moves into the credential's table, with its refresh-state fields, which
stay local (they reach other devices in the status object).

- Key files written before this design keep their path
  (`keys/<name>/<agent>.json`); the migration never moves a key file. A
  credential recorded later is written to
  `keys/<name>/<agent>.<id>.json`, and its refresh journal and handover
  journals sit next to it, named after it.
- **The active credential.** A launch on a device, or the proxy for an
  account it serves, uses one credential of the account: of the
  credentials whose secret is here, first a non-reusable one in state `ok`
  (with `serves = "llm-proxy"` on the custodian), the most recently
  refreshed first; then the primary reusable one; then another reusable
  one. When the active one fails (`needs_login`, `reuse_detected`), the
  next one is used without changing the session's account binding: the
  account, and with it the provider's prompt cache and limit, is the same.
- A device whose store has no credential of an account lists it as a
  metadata entry, as Q68 decided; a local launch naming it is answered as
  [Q85](Vault-Account-Credentials-Operations.md#minting-a-credential-in-an-existing-account-q85)
  says.

## Account identity (Q82)

Serves: VAR-AREQ1, VAR-AREQ2.

**Where it comes from.** A credential's identity is read from its own
claims, never from a user's input, when the credential is recorded and
again at its holder's refreshes:

| Credential                                     | Account identifier                                                                                                                                                                                                                                                    |
| ---------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Codex / OpenCode ChatGPT login                 | `chatgpt_account_id` and `chatgpt_user_id` (else `user_id`) of the `id_token`'s `https://api.openai.com/auth` claim, as Codex reads them (`codex-rs/login/src/token_data.rs`); an `id_token` without both gives none                                                  |
| `grok login` (xAI OIDC)                        | The `id_token`'s `iss` and `sub`                                                                                                                                                                                                                                      |
| Claude Code `claudeAiOauth` login              | The account and organization UUIDs a token response names (`account.uuid`, `organization.uuid`), recorded when Agent Harbor runs the sign-in or a refresh that returns them; `.credentials.json` itself does not carry them, so an imported login has none until then |
| Google OAuth login (agy, Gemini)               | The `id_token`'s `sub`, or the userinfo `sub` at the holder's first refresh when the login has no `id_token`                                                                                                                                                          |
| Claude setup token, API keys, PATs, Amp tokens | None: the provider gives no identifier to this credential                                                                                                                                                                                                             |

Both ChatGPT claims are needed: in a ChatGPT workspace several people share
one `chatgpt_account_id`, and each has a limit of their own. Today's code
reads only `chatgpt_account_id`
([`account_ref.rs`](../crates/ah-credentials/src/account_limits/account_ref.rs)),
to choose the workspace whose limits it reads; the identity needs the user id
as well. A claim is decoded, not verified, as there: it only groups
credentials the operator already holds, and a stale or mis-read value can
refuse an attachment or report a shared identity, but never merges two accounts
(rule 5). Any identifier that is absent or empty gives no identity
(`unknown`), never a partial one.

`provider_account_sha256 = SHA-256("ah-account-identity/v1\n" + limit
provider + "\n" + identifier fields, newline-separated)`, hex. The limit
provider is
[Account-Limits-Dashboard.md § Terminology](Account-Limits-Dashboard.md#terminology)'s.
Only the hash leaves the holder: an account identifier can be an e-mail-like
or personal value, and the vault, the CLI and the logs show none.

**Rules.**

1. A credential is attached to an account only when their identities are
   equal, both read from claims. Unequal identities are refused
   (`account_identity_mismatch`), whatever the names say, so two different
   accounts are never merged.
2. A new credential never makes one identity two active accounts of an
   agent in a vault. Recording a new sign-in or import (`add`, `mint`,
   `login`, `import`) under a new name whose identity is that of an
   existing active account is refused
   (`account_exists_under_other_name`, naming it), so one account is not
   split in two and its limits are not counted twice. Logins that already
   exist when their identity becomes known are not refused: rule 5 applies.
3. Where either side has no identifier, the attachment needs the
   operator's assertion: a confirmation on a terminal, or `--same-account`
   without one ([Q85](Vault-Account-Credentials-Operations.md#minting-a-credential-in-an-existing-account-q85)).
   The account's `identity.source` becomes `asserted`; a later identifier
   that disagrees is reported `account_identity_mismatch` on the
   credential, which is then not used.
4. An account's identity is set once: `unknown` may become `asserted` or
   `claims`, `asserted` may become `claims` when an identifier appears and
   agrees; nothing else changes it. A new identity is a new account.
5. **Two active accounts found to share an identity** (both recorded
   before the identifier was known, by devices that had not synced, or
   from logins that existed before this design) are **reported, not
   merged**. Each stays an account of its own, used and limited as before;
   `list` and `status` on every device show both with
   `identity_shared_with` naming the other and the `merge` command. Nothing
   is inferred automatically, because a merge pools two accounts' limits,
   caps and selection, and a stale or mis-read claim must not do that.
   The operator merges them with
   `ah credentials merge <ACCOUNT> --into <ACCOUNT>`
   ([CLI presentation](Vault-Account-Credentials-Operations.md#cli-presentation-q90)).
   The merge is refused (`account_identity_mismatch`) when both identities
   come from claims and differ, and needs the assertion of rule 3 when
   either is not from claims. It writes, in this order: each credential
   entry of the absorbed account re-recorded under the target with its id,
   label (suffixed on a collision) and holder; the target's entry with the
   absorbed name added to its aliases; the absorbed entry as a deletion
   tombstone with `merged_into`. A reusable primary secret of the absorbed
   account becomes a non-primary reusable credential of the target. Each
   write is idempotent, so a merge interrupted at any point is completed by
   running it again, and a device that sees credential entries of both
   names in between lists them under the target. Policies,
   `default-accounts` and affinity records naming the old name resolve
   through the alias, and the account-limits rows of the old id are read as
   the target's (newer observation wins per window).

Serves the operator's two requirements at once: grouping by identity is
what makes "one account, many credentials" true, and refusing mismatches is
what keeps one account's credentials from serving another's sessions.

## Several credentials, one holder each (Q84)

Serves: VAR-AREQ2, CRED-AREQ6.

- An account has any number of credentials. A non-reusable credential has
  exactly one holder, always; a handover (Q72) moves it, and nothing
  else does.
- A device may hold several credentials of one account (the migration can
  produce that, Q91), but uses one at a time (§ Local registry).
- **No credential is a copy of another.** A new non-reusable credential is
  always a new sign-in; Agent Harbor never derives one by copying a refresh
  token. Recording one is refused (`refresh_token_shared`) when its
  refresh token's hash equals a hash recorded in the account: any
  `family_sha256`, any `handed_over_refresh_token_sha256`, or any of the
  `recent_refresh_token_sha256` that holders report in their status
  objects (Q87).
- **A login Agent Harbor did not sign in** (`import`, `mint --from-file`
  or `--from-stdin`) may be a copy of a refresh token no record names (one
  the holder rotated through between two reports). Into an account that
  already has a credential it is recorded only after the hash check and the
  operator's confirmation on a terminal that it was signed in on this
  device, not copied from another; without a terminal it is refused
  (`import_into_existing_account`), naming `ah credentials add`, which runs
  the sign-in itself (Q85). A wrong confirmation costs one token family
  (the provider's reuse detection revokes it, and the credential shows
  `reuse_detected` until `reauth`); it cannot give one family two holders
  in the vault, because the new credential is a record of its own.
- Two non-reusable credentials of one account conflict in nothing: each
  refreshes its own family. They share the account's limit (Q86).

## Status per credential (Q87)

Serves: VAR-AREQ1.

The approved account status object (Q70) has one writer, the holder. With
several holders per account it would have several, so it becomes one object
per non-reusable credential, `credstatus/<name>/<agent>/<id>`, format
`ah-credential-status/v1`, with the fields of Q70 (`device`,
`custody_since`, `sequence`, `reported_at`, `holder_state`, `plan`,
`limits`), `credential_id` and `recent_refresh_token_sha256` (the SHA-256
of each of the last 8 refresh tokens the holder obtained or observed for
the credential, newest first, updated at its next status write after a
refresh; hashes of high-entropy tokens, inside a sealed object, so they
reveal nothing usable). The rules of Q70 apply per object: only its
holder writes it, a reader uses it only when `device` and `custody_since`
match the credential entry's holder, `sequence` never goes back, and it is
sealed on change and hourly.

**Per credential:** `holder_state` (refresh state), `reported_at`.
**Per account**, computed by every reader from the account's status objects
and the account-limits store: `plan` (the most recently observed) and each
limit window (for each `(window, scope)`, the reading with the latest
`observed_at`, the merge rule of the account-limits store). A reusable
credential has no status object: every device that uses it observes the
account itself, as today.

## Merging concurrent edits (Q88)

Serves: VAR-AREQ1.

The merge of Q71 applies per object, with its sealed `revision` and its
rollback limits unchanged:

| Object           | Field group                                                | Who may change it                              | Merge                                                                                                                     |
| ---------------- | ---------------------------------------------------------- | ---------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| Account entry    | Lifecycle (`state`, `retired_at`, `merged_into`)           | Any device                                     | Q71's lifecycle order, per generation                                                                                     |
| Account entry    | Descriptive (`aliases`)                                    | Any device                                     | Q71's descriptive rule; a merge (Q82) adds the absorbed name                                                              |
| Account entry    | Identity                                                   | Set once (Q82 rule 4)                          | The more specific source wins (`claims` > `asserted` > `unknown`); two different `claims` values are a mismatch, reported |
| Account entry    | `primary_credential`, `credential`, compatibility `holder` | Derived                                        | Recomputed from the merged credential entries                                                                             |
| Credential entry | Custody (`holder`)                                         | Its holder (handover start), the target (take) | Q71's custody rule, unchanged                                                                                             |
| Credential entry | Lifecycle (`state`, `retired_at`)                          | Any device                                     | Q71's lifecycle order                                                                                                     |
| Credential entry | Identity, `id`, `kind`, `family_sha256`, `minted_*`        | Nobody                                         | Fixed when recorded                                                                                                       |

**Account state dominates.** A credential of a retired or removed account
is treated as retired or removed whatever its own entry says, so a retire
of the account never races a credential entry.

**Custody conflicts are per credential.** Two holders of one credential (a
faulty relay accepting two claims, a hand-written holder record) are
resolved as Q71 resolves them: the earlier claim keeps it, the other device
retires its copy. Two credentials of one account held by two devices are
not a conflict.

`account_name_taken` (Q68) stays: a login whose identity differs from the
account of the same name is not retired and not attached; the pull names
both.

**Two creations of one name** (✓ implemented in phase 1, 2026-10-27). Two
devices that record the same name before either has seen the other's
account entry write two live entries with different `account.created`.
That is not a new generation (a generation follows a removal, a deletion
tombstone), so the merge, on a push conflict and on a pull alike, keeps
one account with the earlier `created`, and the credential entries recorded
under the later creation are listed under it with `conflict =
"concurrent_creation"` on every device. No credential of either creation
stops being listed (VAR-AREQ1), and no device reads its own login as a copy
of its own credential. When the two creations' identities differ, the
later one's credentials are listed `account_identity_mismatch`, for the
operator to remove or re-add under another name (Phase 2's `remove` of a
credential).

**Writes of older releases** (✓ implemented in phase 1). An envelope without
`entry` is merged as if it carried the recorded revision and never lowers
the lifecycle. A copy of a single-holder login sealed for every device (only
a release from before Q59 writes one) never enters an entry of this model:
whatever its revision or `created`, the merge keeps the entry, and the
device that pulled the copy seals the entry over it, so no merge re-seals a
refresh token for every device over a held, retired or removed entry.

## Custody operations act on credentials (Q92)

Serves: VAR-AREQ1, VAR-AREQ2, CRED-AREQ6.

- **Claim (Q69)**: a device claims a non-reusable login already in its
  store by recording it as a credential of the account with its identity
  (creating the account when the vault has none), under the checks of
  Q84. The claim of a copy sealed before Q59 stays explicit, and while a
  custodian exists a workstation does not claim one (Open Question 6,
  resolved: Option A).
- **Handover (Q72)**: moves one credential entry; the account entry is
  touched only to recompute its derived fields. Journals are per credential
  (`.<agent>.<id>.handover.json`, `.<agent>.<id>.intake.json`; the
  approved names for a credential at the legacy key path). The crash table
  of Q72 holds per credential. A target that already holds another
  credential of the account takes this one too and uses one at a time.
- **Adoption (Q77, implemented as Q80)**: adopts a login in the
  custodian's store as a credential with `serves = "llm-proxy"` and
  `minted_by = "adoption"`, attached to the account of its identity, or to
  a new account under its registry name when there is none. Its command,
  checks and confirmation are Q80's; what it writes changes from today's
  holder record and tombstone to a credential entry and the derived
  account entry.
- **Holder tombstones (Q78)**: a holder tombstone on the relay is read as an
  account entry with one non-reusable credential, held by the tombstone's
  holder, until that holder's first sync of this release records the
  credential entry (`minted_by = "migration"`). Inert copies sealed before
  Q59 stay inert and are listed `unclaimed`.

## When the vault and the secrets disagree (Q76, per credential)

Serves: VAR-AREQ1.

The table of
[Vault-Account-Registry.md § When the vault and the secrets disagree](Vault-Account-Registry.md#when-the-vault-and-the-secrets-disagree-q76)
holds per **credential entry**, reading "held by this device" as "the
credential entry's holder is this device". These rows are added or
changed:

| Vault                                                                                               | Secret on this device                                                 | Outcome                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| --------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Account retired or removed; credential entry active                                                 | Present                                                               | As a retired or removed credential: not used; the key file and journal are deleted under the lock.                                                                                                                                                                                                                                                                                                                                                     |
| Credential held by this device                                                                      | Present, identity differs from the account's                          | Not used; listed `account_identity_mismatch` on every device; the operator removes the credential. Never re-attached automatically.                                                                                                                                                                                                                                                                                                                    |
| Account entry with the same identity; no credential entry for this login                            | Present, non-reusable, refresh-token hash not recorded in the account | This device claims it as a new credential of that account (Q92), unless it is a copy this device materialized from a sealed copy before Q59, which stays `unclaimed` (Q91 step 7).                                                                                                                                                                                                                                                                     |
| Account entry with the same identity; no credential entry for this login                            | Present, refresh-token hash recorded by another credential            | A copy of that credential: retired (renamed, never deleted), and reported.                                                                                                                                                                                                                                                                                                                                                                             |
| Account entry of the same name, different identity                                                  | Present                                                               | `account_name_taken`, as approved: neither retired nor attached.                                                                                                                                                                                                                                                                                                                                                                                       |
| Account entry of the same name, identity unknown on either side; no credential entry for this login | Present, non-reusable, refresh-token hash not recorded                | Retired as a copy only when this device's sync ledger records a copy sealed for every device before Q59 it may have come from (Q91 step 7). Otherwise this device's own sign-in, perhaps its only login of the account (a Claude login's identity is unknown until a token response names it): kept, used as before, listed `not yet in the vault`, reported `identity_assertion_required`; never attached or retired without the operator. ✓ Phase 1. |
| No account entry under the name; an active account elsewhere has the same identity                  | Present                                                               | Recorded as an account of its own under its name, reported `identity_shared_with` that account; the operator merges them (Q82 rule 5).                                                                                                                                                                                                                                                                                                                 |
| Account merged (`merged_into`)                                                                      | Present, recorded under the old name                                  | Re-recorded under the absorbing account with its credential id; the key file stays where it is.                                                                                                                                                                                                                                                                                                                                                        |

## What changes in Q67-Q79

The approved text of each decision stays in
[Vault-Account-Registry.md § Decisions](Vault-Account-Registry.md#decisions),
marked where this revision changes it. Superseded means that the quoted part
no longer applies once this revision is approved; everything not listed
stands.

| Decision | What changes                                                                                                                                                                                                                                                                                                                                 | By        |
| -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------- |
| Q67      | Stands: one entry per account. Added: one entry per credential beside it.                                                                                                                                                                                                                                                                    | Q81, Q83  |
| Q68      | **Superseded in part:** "a single-holder login's entry is a held entry". The account entry keeps the held-entry wire shape for older releases, but the holder record moves to the credential entry, and `holder` in the account entry becomes a derived compatibility field. `entry.provider_account_sha256` becomes `entry.identity` (Q82). | Q83, Q82  |
| Q69      | **Superseded in part:** "a single-holder login signed in on a workstation is held by that workstation" now reads per credential; several devices may each hold a credential of one account. The claim rules stand per credential.                                                                                                            | Q84, Q92  |
| Q70      | **Superseded in part:** the one account status object `acctstatus/<name>/<agent>` becomes one status object per non-reusable credential; plan and limits per account are computed by the reader. The single-writer, sequence, threshold and heartbeat rules stand.                                                                           | Q87       |
| Q71      | Stands, applied per object; the custody group moves to the credential entry; identity becomes set-once instead of fixed; account state dominates its credentials.                                                                                                                                                                            | Q88       |
| Q72      | Stands per credential; journal names gain the credential id.                                                                                                                                                                                                                                                                                 | Q92       |
| Q73      | **Superseded in part:** retire and remove gain a credential level; "`add` of a name the vault lists as an active account … is refused (`credential_held_elsewhere`)" is replaced by minting a new credential in that account.                                                                                                                | Q89, Q85  |
| Q74, Q75 | Stand. Q75's sync also writes the custodian's limit view (Q86).                                                                                                                                                                                                                                                                              | Q86       |
| Q76      | Stands per credential, with the rows above.                                                                                                                                                                                                                                                                                                  | this file |
| Q77      | Stands (implemented as Q80); adoption records a credential in the account of its identity.                                                                                                                                                                                                                                                   | Q92       |
| Q78      | Stands; a holder tombstone reads as an account with one credential.                                                                                                                                                                                                                                                                          | Q92       |
| Q79      | **Superseded in part:** the account-level `holder`, `holder_state`, `secret_here` and `distribution` of the JSON become a `credentials` array per account.                                                                                                                                                                                   | Q90       |

## Decisions

Approved 2026-10-27 with this revision (approved by the operator's instruction to implement VAR-AREQ1 and VAR-AREQ2); the index is in
[Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions). Q85, Q86,
Q89 and Q90 are specified in
[Vault-Account-Credentials-Operations.md](Vault-Account-Credentials-Operations.md),
Q91 in [Vault-Account-Credentials-Migration.md](Vault-Account-Credentials-Migration.md).

- **Q81. An account and the credentials minted in it are separate records.**
  _Rationale:_ the operator's refinement (VAR-AREQ2); the provider counts
  usage per account and rotates tokens per sign-in, so a record that is both
  either double-counts limits or forbids a second device.
- **Q82. An account's identity is the hash of the provider's account
  identifier in the credential's own claims; unequal identities never
  merge, a new credential never makes one identity two active accounts,
  accounts found to share one are reported and merged only by the
  operator's `merge`, and an unknown identity needs the operator's
  assertion.** _Rationale:_ names are labels the operator chose and can
  repeat or vary; the claims are the provider's own statement of which
  account a token belongs to. A merge pools limits and selection, so it
  is the operator's decision, not an inference from a claim that can be
  stale or mis-read.
- **Q83. The account entry keeps the approved wire shape; credentials are
  objects of their own; no shared object carries a non-reusable secret.**
  _Rationale:_ older releases keep acting safely on `acct/` objects, and a
  credential's custody changes without rewriting its account.
- **Q84. Several credentials per account, one holder per non-reusable
  credential, none a copy of another.** _Rationale:_ CRED-AREQ6's
  per-executor lineage, made a record; refusing a token whose hash any
  record names, and recording a login Agent Harbor did not sign in only on
  the operator's confirmation, is what keeps refresh-token reuse out of
  the vault's records.
- **Q85. A credential is minted in an existing account by the agent's own
  sign-in, the device-code flow, an unattended login the autonomy setting
  allows, or the import of a sign-in the operator made on the device and
  confirms; never by copying.**
- **Q86. Limits, caps, affinity and switching are per account, across its
  credentials.**
- **Q87. Status is one object per non-reusable credential; plan and limits
  per account are computed by the reader.** _Rationale:_ keeps Q70's single
  writer with several holders.
- **Q88. Q71's merge applies per object; account state dominates its
  credentials.**
- **Q89. Retire and remove work on an account or on one credential.**
- **Q90. `list` and `status` show each account with its credentials.**
- **Q91. Migration: every current login becomes a credential of the account
  of its identity, without a sign-in.**
- **Q92. Claim, handover, adoption and holder tombstones act on
  credentials.** _Rationale:_ custody is a property of a token family, not
  of an account.
- **Q120. The pool changes admissibility, not dispatch (VAR-AREQ3).**
  _Approved 2026-11-16 by Zahary Karadjov._ An account whose tried credential
  is exhausted or limited is admissible while the pool holds a currently unused,
  usable member. The admission stage is the existing one (step 4 of the selection
  order in [Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md)).
  _Rationale:_ capacity exists on another credential, and admission is where that
  capacity is counted.
- **Q121. Dispatch is unchanged.** The selection order and routing of
  [Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md)
  and [Remote-LLM-Proxy.md](Remote-LLM-Proxy.md) choose among the admissible
  accounts. This adds no dispatcher and no routing rule.
- **Q122. Central assignment through the claim authority.** A pool member is
  assigned by the reserve-to-consume claim path (MAS-INV24: one owner, one open
  claim, one id; gap G1). The assignment is recorded before the member's
  credential is presented, and it names one computer at a time. The assignment
  state lives with the claim owner, not on each device.
- **Q123. HA state is shared through the persistent HA database, with failover
  to a standby.** In a redundant configuration the assignment state is held in
  the team-sharded active-active lease layer of
  [Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md). On owner
  failure a standby replica claims the team's shard, adopts its claims, and
  continues the assignments. The shard epoch fences the old owner, so it cannot
  still assign after the takeover. The lease deadline and the salvage window use
  the defaults that document already sets (`lease_deadline` in database time,
  renewed by heartbeat; `salvage_window`, default `reattach_window`,
  `AH_SALVAGE_WINDOW_SECS`), and this proposal adds no new value.
- **Q124. A pool grows only by sign-in, and a member is refused when its refresh
  token is a hash the account already records (Q85, Q81).** The pool never
  derives a member by copying (the rule of Q85 and of `refresh_token_shared`).
  When no admissible account has a usable member, the request fails with the
  reason of each skipped member, and the record names the chosen member's id,
  never a token.
- **Q125. Members are interchangeable; selection is account-level only.**
  Limits are per account, and the existing selection spec chooses the account
  first. Within an account the rotatable members are interchangeable, so the
  implementation may pick any usable member (for example least recently used, for
  even wear), but no member ordering is a configurable setting.
- **Q126. No transparent fallback to a reusable credential.** A reusable
  credential (an API key or a setup token) is used only when a capability or
  scope it uniquely provides is explicitly requested. When the rotatable pool is
  empty and no such scope is requested, the account defers or is unavailable
  until a new member is minted. This also prevents an accidental fall to a paid
  API key.

## Cloud provisioner credentials (`aws-provisioner`)

The AWS account contract
([Cloud-VM-AWS-Account-Contract.md](Cloud-VM-AWS-Account-Contract.md),
AWC-AREQ2) adds a credential kind that is not an agent login: the long-lived
material from which launches mint short-lived AWS sessions. It is not an
account of the two-level model above (no agent, no subscription, no limits
or selection): it is a **named service credential** of the personal vault,
service `aws`, so it takes the vault's ordinary behaviour without new
machinery:

- **Status:** `ah credentials list --services` lists its object
  (`svc_<name>_aws`); `ah credentials aws show <name>` prints its metadata
  (account id, role ARN, region, key id, created and rotated times), never
  the secret half.
- **Merge and sync:** it is a sealed personal object with a version in the
  vault's sync state, so `ah credentials push` and `pull` carry it and the
  vault's per-object merge applies. A rotation is a new sealed version of the
  same object.
- **Custody:** every vault device that holds the object can mint sessions
  from it; the secret half is read only inside the minting process and is
  refused by the Extras injector and the endpoint brokers
  ([Credential-Threat-Model.md](Credential-Threat-Model.md) control 16).
- **Rotation:** `ah credentials aws rotate` (the contract's
  [rotation](Cloud-VM-AWS-Account-Contract.md#rotation)).

## Pooled credentials, admission and central assignment (VAR-AREQ3)

_Approved 2026-11-16 by Zahary Karadjov, on the terms of Q120-Q126. Partly
implemented (2026-11-19): membership (milestone M27.1), the reserve-to-consume
claim (M27.3), the claim owner's authority (M27.4) and the admission hook
(M27.2), see § Implementation notes (VAR-AREQ3). HA failover (M27.5) is not
started. It serves
[VAR-AREQ3](Credentials-Management.md#var-areq3-an-accounts-pool-of-credentials-decides-which-accounts-are-admissible)._

Today a credential has one holder, and an account may list several credentials,
but a device uses one at a time (§ Several credentials, one holder each, Q84).
The approved design makes an account's unused members count toward admission,
and assigns each member through one central authority.

- **Membership.** The pool is the set of an account's non-reusable credentials.
  A reusable credential (a setup token or an API key) is not a pool member; it
  is used only as Q126 allows.
- **Admission.** An account is admissible when its tried credential is usable,
  or when the pool holds a currently unused, usable member. The admission stage
  of the selection order keeps it, and the selection order then chooses among the
  admissible accounts as before (Q120, Q121, Q125).
- **Assignment.** The claim owner assigns a member through the reserve-to-consume
  path, records the assignment before presenting the credential, and releases it
  when the request ends (Q122).
- **HA failover.** A standby adopts the team's claims through the HA lease layer,
  epoch-fenced; assignments are preserved (Q123).
- **Visibility.** `status` lists each member with its holder and state, and the
  request record names the chosen member's id. Neither shows a token.
- **Limits.** The account's limit is shared by its members (Q86), so a member
  that exhausts the shared limit makes the account, not only that member,
  inadmissible until the reset.

**Resolved by the operator (2026-11-16).** The four questions raised at the
2026-11-16 amendment are closed: the claim-owner location during an offline owner
is the standby takeover of Q123; member order is not a decision (Q125); an empty
pool has no reusable-credential fallback (Q126); and the lease and fencing values
are the existing defaults of the HA spec (Q123).

### Implementation notes (VAR-AREQ3)

Recorded for review, 2026-11-19; each is an interpretation of the approved
text, not a new decision:

1. **A member is recorded in the vault.** The pool is the account's active
   non-reusable credentials that the vault records
   (`ah_credentials::vault_account::pool`). A login a device stores that the
   vault has not recorded (not synced yet, or withheld by the publish) is
   listed, but it is not a member: it has passed none of the vault's checks,
   the copy check of Q84 included. `list --json` and the `status --json`
   array mark members with `pool_member`.
2. **Growth is the attach rule.** No separate pool admission exists: a
   candidate becomes a member only by being recorded as a credential, and
   recording one whose refresh token the account records is refused
   (`refresh_token_shared`, Q84). A copied credential file is refused that
   way on every import path, with or without a terminal: the copy check runs
   before the terminal confirmation an import into an existing account needs.
3. **The claim store.** The claim owner keeps one row per logical claim in
   `credential_pool_claims` (SQLite and PostgreSQL), keyed by its
   `redeem_request_id`, with states `open`, `unknown`, `assigned` and
   `released`. MAS-INV24's "one open claim per account" and Q122's "names one
   computer at a time" are two partial unique indexes, so the database, not a
   check the claimant made first, decides a race: of any number of concurrent
   claimants one reserves and the others are told `claim_already_open`.
4. **The claim's request** is the claim owner's request to the member's holder
   to serve the member for the computer (`ah_credentials::pool_claim`'s
   `ClaimTransport`), idempotent on `redeem_request_id`. It is sent only after
   the claim row is committed, with the same id on every retry. When every
   attempt (three by default) goes unanswered the claim is `unknown` and
   blocks its account until a reconcile asks the transport what became of the
   id (accepted: the same claim is completed, nothing is re-sent; never
   received or refused: released) or the operator clears it. A reconcile
   settles only claims idle for a stated interval in database time, so it
   never races a live claimant.
5. **The claim owner** is passed to the claim authority as configuration
   (`ClaimSite`). A site that is not the configured owner, or has none
   configured, is refused `claim_authority_required` for every claim,
   release, clear and reconcile, and stores nothing. No configuration key
   names the owner yet.
6. **The admission hook** (`ah_credentials::pool_admission`; at the proxy
   host `held_after_pool`) acts on the accounts the selection holds back as
   limited, before the 5-hour admission stage, and on nothing else (Q120,
   Q121). The accounts it keeps then pass through that stage (`admit()`)
   unchanged: its capacity is the account's 5-hour window, which every
   member shares, so the pool never overrides an `admit()` refusal (Q86).
   A usage limit holds the account for every member (Q86). An account
   held only by account health (a `401` episode, Q95) is held for its tried
   credential's own fault, and it stays a candidate while a pool member other
   than its primary credential has a holder and no open or assigned claim
   names it; that member's id is logged, and when none qualifies each
   member's reason is (Q124). The hook needs the claim owner's view of the
   members in use (`PoolMemberUse`, read by the claim owner alone with
   `ClaimAuthority::members_in_use`: the members a live claim names); a
   proxy host configured without one
   holds back exactly as before. No host is configured with one yet: the
   claim path is not yet called from the request path, so no request is
   served by the kept member until that wiring exists.

## Open Questions

The approved design's seven questions are resolved
([Vault-Account-Registry.md § Open Questions](Vault-Account-Registry.md#open-questions)),
and this revision assumes their resolutions. Phase 1's implementation
raised these for the operator (2026-10-27); nothing below is decided:

1. **A grok login's identity is always unknown.** The table of § Account
   identity reads the `id_token`'s `iss` and `sub`, but the login `grok
login` stores (`~/.grok/auth.json`, one `https://auth.x.ai::<client>`
   entry with `key`, `refresh_token`, `auth_mode`) carries no `id_token`,
   so every grok account is recorded `identity.source = "unknown"`, and
   attaching a second grok credential always needs the operator's
   assertion. Options: (A) keep it so; (B) read `iss` and `sub` from the
   access token (`key`) when it is a JWT, decoded and not verified, as the
   `id_token` would be; (C) record the identity from the userinfo response
   at the holder's first refresh, as for a Google login without an
   `id_token`.
2. **A Claude login has no refresh-token hash.** `family_sha256` and the
   status objects' recent hashes are computed for the held login shapes
   (Codex ChatGPT, grok OIDC); a Claude `claudeAiOauth` login gets none, so
   Q84's copy check cannot tell a copy of a Claude credential on another
   device, and with its identity unknown such a login is kept and reported
   `identity_assertion_required` (§ When the vault and the secrets
   disagree) unless the ledger traces it to a sealed copy. Whether to hash
   `claudeAiOauth.refreshToken` the same way is for Phase 2, with claims.

   Phase 2 finding (2026-10-27): the hash is computed for every held login
   shape, `claudeAiOauth` included (a login with an access token, a refresh
   token and valid scopes), so a stored Claude login does get
   `family_sha256` and recent hashes; only a login whose refresh token
   Agent Harbor does not read gets none. Such a login degrades safely: its
   empty hash never matches a recorded one (it is never retired as a copy
   on a hash), its import into an account that has a credential always
   needs the operator's confirmation on a terminal (Q84), and its claim gets
   a random credential id (no compare-and-set by family). The question
   stays open for the operator.

## Implementation notes (phase 2)

Recorded for review, 2026-10-27; each is an interpretation of the approved
text, not a new decision:

1. **The key file of a minted credential.** A credential minted on a device
   that holds no credential of the account is written to the account's own
   key path (`keys/<name>/<agent>.json`), not `keys/<name>/<agent>.<id>.json`:
   every launch, refresh and proxy path reads that path, and this release
   mints into an account only on a device that holds none of it (`add` and
   `import` of an account held here are refused, naming `reauth`; `mint`
   re-mints the credential held here in place, with the identity and copy
   checks). Its local table records `key_path`, and its journals keep the
   approved names for a credential at the legacy key path. A device holding
   two credentials of one account (Q84, the migration) is left to phase 3.
   Until then, a mint into an existing account on a device with a key file
   at the account's key path that the device is not recorded as holding
   (a retired copy not yet deleted, a file the registry does not list) is
   refused before any sign-in, so no key file is ever overwritten.
2. **A claim's credential id** is derived from the token family it claims
   (`c-` and 12 hex digits of a SHA-256 over the account, its generation and
   `family_sha256`), so two devices claiming one family write one object and
   the relay's `409` orders them (Q69's compare-and-set): a device's first
   claim refused with `409` against another device's claim yields to it,
   whatever `since` the two clocks stamped (review fix, 2026-10-27). Q71's
   `since` order still decides two independent creations of one name whose
   credential entries record one family under different ids, and a
   re-assertion of custody recorded earlier; there a clock skew larger than
   the gap between the two claims can make the device that claimed later
   the holder, and the other retires its copy at its next sync. A sign-in, a
   device-code mint and an import keep random ids.
3. **Status objects of removed credentials** are tombstoned with
   `holder_state.state = "removed"` at the next sequence, keeping the recent
   hashes that tell a copy of the removed credential.
4. **Reusable credentials** (an API key, a setup token, a Google login) are
   not minted into an existing account in this phase; `add`, `mint` and
   `import` of one under an existing account's name are refused, as before.
5. **A merged account on a holder.** The absorbed account's registry entry
   stays on a device that holds one of its credentials (its key file is not
   moved, Q82 rule 5), is listed under the target, and keeps launching under
   the old name; the target's alias is added on every other device. A merge
   joins only the account it was made into (recorded 2026-12-12): once the
   target is removed and an account is created again under its name, the
   absorbed name no longer resolves to the new account, and a holder reads
   the absorbed entry as removed and stops launching under the old name. An
   alias an operator gives the new account joins the two, as any alias does.

## Implementation notes (phase 3)

Recorded for review, 2026-10-27; each is an interpretation of the approved
text, not a new decision:

1. **Two credentials of one account on one device** stay unsupported in this
   release (implementation note 1 of phase 2 stands): a key file is at the
   account's key path, one per account and device. The refusals are clean:
   a handover of a credential to a device that holds another credential of
   the account is not taken (the handover object stays, nothing is
   overwritten, and the pull names `remove` of one of the two; it was
   discarded as stale before, which lost the handover), and a device does
   not hand its own credential over to a custodian it knows to hold one of
   the account (`push --include-rotating` notes it). Per-credential key paths
   (`keys/<name>/<agent>.<id>.json`) remain to be done.
2. **The push side of custody reads the vault first.** Before this phase a
   live login of an account the proxy's registration lists as held failed
   every push (`credential_held_by_llm_proxy`), which made a workstation's
   own credential of such an account (VAR-AREQ2) impossible to record and a
   copy impossible to retire through the push. Now a login the vault's
   account of its name records as a copy of another device's credential is
   retired by the push's publish, and a login that is this device's own
   credential (recorded, or a sign-in of the account's claimed identity whose
   refresh token the account does not record) is recorded; neither fails
   the push, and neither is handed over. A login the vault does not decide
   on keeps the refusal.
3. **Migration step 7** (`ah credentials pull`, or the daemon's background
   sync): a pull retires the copies and keeps the workstation's own sign-in,
   which the next push or sync records as a further credential of the
   account (a pull never uploads). The end-to-end test runs `pull` and then
   `sync` on each workstation.
4. **`secret_missing`** is the holder's status of a credential the vault
   records as held there whose key file is gone, written by its next push or
   sync (also the custodian's unattended sync), unless a handover or intake
   journal explains the missing file. A holder record lost with a restored
   backup of the registry is rewritten from the vault entry on the custodian
   when the vault records the credential as held and served there (Q76's
   last row), with a warning. A re-publish keeps what a credential serves.
5. **The proxy reads the view of the vault at every connection** (Q76): it
   serves a login only when the store's view records its credential as held
   here, held (not handed over), active, of the account's identity and
   `serves = "llm-proxy"`; otherwise it refuses with
   `remote_proxy_rotating_credential_unsupported` (held elsewhere, handed
   over, `serves = "device"`) or `remote_proxy_account_inactive` (retired,
   removed, `account_identity_mismatch`, a handover journal explaining a
   missing key file), and with `remote_proxy_held_credential_missing` when
   the login is held here and its key file is gone. An account merged into
   another is served under its old name. The registration reports held only
   the logins the view lets it serve.
6. **Re-authentication** (`reauth`, or `mint` of the credential held here)
   records the new token family: the registry's credential table carries the
   new `family_sha256`, `minted_at` and identity until the next publish
   writes them into the credential entry; the merge keeps the holder's later
   `minted_at` with its family (an exception to "fixed when recorded" that
   Q85's "Re-authentication" requires). `minted_by` is kept.
7. **A handover handed back** to its originator, or on to another device,
   before the originator saw the target hold it, ends the originator's
   handover journal (it waited for ever and kept the retired copy).
