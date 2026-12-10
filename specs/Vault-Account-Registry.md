<!-- cspell:ignore acctstatus unheld untaken -->

# Vault Account Registry

> **Status:** ☐ Approved by the operator on 2026-10-26 (commit `bd53ba150`),
> with the seven open questions resolved (§ Open Questions). Nothing here is
> implemented except the adoption interface of Q77 (as Q80). It serves
> [VAR-AREQ1](Credentials-Management.md#var-areq1-every-account-the-fleet-uses-is-managed-and-observed-in-the-vault),
> stated in [Credentials-Management.md § Vault Account Registry](Credentials-Management.md#vault-account-registry).
> It amends the custody design of
> [Remote-LLM-Proxy-Held-Login-Custody.md](Remote-LLM-Proxy-Held-Login-Custody.md)
> and [Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md); where
> they disagree, this document is the approved design and they describe the
> current code. Decisions Q67-Q79 continue the series indexed in
> [Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions).
>
> ☐ **Revision approved 2026-10-27** (approved by the operator's instruction to implement VAR-AREQ1 and VAR-AREQ2):
> [Vault-Account-Credentials.md](Vault-Account-Credentials.md) separates an
> **account** from the **credentials** minted in it, so several devices can
> use one account at once, each with its own credential
> ([VAR-AREQ2](Credentials-Management.md#var-areq2-one-account-can-be-used-on-several-devices-at-once),
> decisions Q81-Q92). The approved text below is kept as approved; each part
> that revision supersedes carries a **Revised by** marker, and
> [its table](Vault-Account-Credentials.md#what-changes-in-q67-q79) lists
> every change.

## Summary

- **One record per account, in the vault (Q67, Q68).** A shareable account's
  record is its sealed credential, as today. A single-holder login (Codex,
  grok and the other rotating logins) gets a **held entry**: the account,
  its holder device and its state, and no secret. Every enrolled device
  lists it; only the holder has the token pair.
- **Any device can be a holder (Q69).** The LLM proxy's store is one holder
  among others: the **custodian**, whose held logins the proxy serves. A
  workstation's own rotating login is listed too.
- **State, plan and limits travel in a status object only the holder writes
  (Q70).** Edits from several devices merge per field under a sealed revision,
  so the relay cannot roll them back (Q71).
- **Retire and remove work from any device (Q73)**; the holder applies them
  at its next sync, which on the custodian runs unattended (Q75). The proxy
  itself never opens the vault; it serves the view its store's sync wrote.
- **Handover and adoption (Q72, Q77)** keep exactly one holder and always one
  recoverable copy across crashes. Adoption on the custodian is the existing
  `push --include-rotating`, narrowed by a new `--account`.
- **Is the separate proxy store still needed? (Q74)** Not as a separate
  registry: under this design it lists nothing the vault does not. Yes as a
  separate vault device and secret store under the proxy's own user: the
  enrollment of a copied vault (Q49) would let the proxy serve the host's own
  store, but that store is readable by every application of the operator's
  user, and Q62's user boundary applies to held refresh tokens as much as to
  the CA key.
- **Migration (§ Migration)** needs no sign-in and deletes no secret: the
  custodian's first sync publishes held entries for what it holds; the three
  Codex logins are adopted in place; the Free login is listed without being
  served.
- **Open questions (§ Open Questions)**, resolved by the operator on
  2026-10-26, each with the recommended option: (1) a new `retire` command;
  (2) the Free login listed, not served; (3) the agy login keeps syncing like
  other Google logins; (4) unattended unlock of the custodian with the
  passphrase as a systemd encrypted credential; (5) retired copies kept until
  removed; (6) a workstation does not claim a pre-Q59 copy while a custodian
  exists; (7) cancelling a handover the target never takes stays undefined.

## Problem

The operator expects one place where accounts are managed: the vault. Today the
set of accounts and their state is split between the vault and host-local
registries.

- **The proxy host keeps a registry of its own.** The remote LLM proxy serves a
  credential store of its own (`AH_HOME` in its state directory, marked by
  `llm-proxy-store.json`), with its own `accounts.toml`, enrolled as a vault
  device of its own. A rotating login the proxy holds has a holder record
  there. Its vault object is a **holder tombstone** that names the holder, but
  `pull` on another device creates nothing from a tombstone of an account it
  does not have
  ([Custody § Sync of held logins](Remote-LLM-Proxy-Held-Login-Custody.md#sync-of-held-logins)).
  So a held login is listed only in the proxy's store, and only `ah servers
proxy status` (names and refresh states from the server registration) shows
  it elsewhere.
- **A login held before any tombstone was written is not in the vault at all.**
  A holder record written by hand, or one taken over a copy sealed before Q59,
  leaves the vault object as it was: an inert sealed copy (Q60), which no
  device materializes or lists.
- **A rotating login on a workstation is listed nowhere else.** Since Q59 `add`,
  `mint` and `import` keep a single-holder login on the device where it was
  signed in, and nothing describes it to the vault.
- **Limits, plan and refresh state** reach other devices only through the
  account-limits store (for registry accounts of the device that observes them)
  and the proxy registration. Neither lists an account the device does not have
  in its own registry
  ([Account-Limits-Dashboard.md § Which accounts are listed](Account-Limits-Dashboard.md#rest-api)).
- **Managing an account needs its holder.** Retiring or removing a held login
  is possible only on the proxy host, as the proxy's user; a removal from
  another device is `holder-kept`.

## Goals

Serves: VAR-AREQ1.

- Every account the fleet uses has one record in the vault, readable by every
  enrolled device. For a single-holder login the record carries no secret.
- `ah credentials list` and `status` on any enrolled device show every account
  with its holder device, state, plan, limits and whether its secret is on this
  device.
- `add`, `retire` and `remove` work from any enrolled device, within what the
  device can do (a device cannot sign in to a login it does not hold).
- The secret of a single-holder login stays on its holder. A handover moves it,
  and a crash at any point never yields two holders or no recoverable copy.
- The current deployment migrates without a new sign-in.

## Non-goals

- Distributing a single-holder login's secret, to any device or team (Q59-Q61
  stand).
- Changing how shareable credentials (API keys, long-lived tokens, Google
  logins) sync: their vault object already is their record and carries their
  secret (CRED-AREQ2).
- Replacing the account-limits store. It keeps the full windows and history
  ([Account-Limits-Dashboard.md](Account-Limits-Dashboard.md)); the vault
  carries a summary.
- The WebUI and TUI views of CRED-AREQ1. They read the same registry and gain
  the same fields; their layout is theirs.

## Terms

- **Account entry**: the vault object `acct/<name>/<agent>` (on disk the
  sanitized id `acct_<name>_<agent>`), one per account. For a shareable account
  it is the sealed credential envelope that exists today. For a single-holder
  login it is a **held entry**: metadata and a holder record, no secret.
- **Holder**: the one vault device whose credential store holds the secret of
  a single-holder login. Any enrolled device can be a holder.
- **Custodian**: the holder device whose store a remote LLM proxy serves (the
  device the store marker `llm-proxy-store.json` names). A login held there
  with `serves = "llm-proxy"` is served by the proxy and never used locally
  (Q25).
- **Account status object**: the vault object `acctstatus/<name>/<agent>`
  written only by the holder: refresh state, plan and a limit summary (Q70).
- **Metadata entry**: the `accounts.toml` entry a device materializes from a
  held entry whose holder is another device. It has no key file.

## Design

### The vault is the account registry (Q67)

Serves: VAR-AREQ1.

> **Revised by Q81, Q83**
> ([Vault-Account-Credentials.md](Vault-Account-Credentials.md#data-model-and-vault-objects-q83)):
> each account entry stands; each credential minted in the account gets an
> entry of its own beside it, and a device's view lists both.

Every account has exactly one account entry in the vault. A device's
`accounts.toml` becomes a **view** of the vault's entries, plus the secrets
this device holds (`keys/<account>/<agent>.json`):

| Account                                          | Account entry in the vault                      | Secret                        | Every other device's `accounts.toml` |
| ------------------------------------------------ | ----------------------------------------------- | ----------------------------- | ------------------------------------ |
| Shareable (API key, setup token, Google login)   | Sealed credential envelope (unchanged)          | In the entry, on every device | Materialized entry and key file      |
| Single-holder login, served by the proxy         | Held entry, `serves = "llm-proxy"`              | Custodian only                | Metadata entry, no key file          |
| Single-holder login, used where it was signed in | Held entry, `serves = "device"`                 | Holder only                   | Metadata entry, no key file          |
| Retired account                                  | Entry with `state = "retired"`, no secret (Q68) | Nowhere                       | Metadata entry, `retired`            |
| Removed account                                  | Deletion tombstone (unchanged)                  | Nowhere                       | Removed                              |

A device writes an entry for each account it creates (`add`, `import`,
`mint`, `login`), as today for shareable ones; for a single-holder login it
writes a held entry naming itself instead of keeping the login unlisted (Q69).
A device with a locked vault records the write as pending, as it does a
removal (`pending-removals.json` becomes `pending-entries.json`; an existing
`pending-removals.json` is read and folded into it), and the next unlocked
`push`, `sync` or background pass seals it.

The vault, not a host, is the record: a host-local registry never holds an
account the vault does not list, except for the interval until its next
unlocked sync, and `ah credentials list` says so for such an account
(`not yet in the vault`).

The remote LLM proxy reads the same view. A metadata entry in the custodian's
store (an account another device holds, or a retired one) is never a
candidate of proxy-side account selection
([Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md)),
and a request naming it is refused like an inactive account
(`remote_proxy_account_inactive`).

### The held entry (Q68)

Serves: VAR-AREQ1.

> **Revised by Q83, Q82**
> ([Vault-Account-Credentials.md](Vault-Account-Credentials.md#data-model-and-vault-objects-q83)).
> Superseded: the held entry as the record of the login. The account entry
> keeps the wire shape below for older releases, but the holder record moves
> to a credential entry per sign-in, `holder` here becomes a derived
> compatibility field, and `entry.provider_account_sha256` becomes
> `entry.identity`
> ([§ Account identity](Vault-Account-Credentials.md#account-identity-q82)).

A held entry is the holder tombstone of today, extended. The wire format
stays `ah-registry-credential/v1` with `tombstone: true` and `credential:
null`, so a device running a release from before this design still treats
it as a holder tombstone: it retires its own copies and materializes no
secret. New fields are optional, and an older release ignores them (the
envelope and the holder record are parsed without `deny_unknown_fields`).

What an older release does with each kind of entry, read against its
`materialize_one`, `apply_tombstone` and `reconcile_registry_into_vault`:

- **A held entry** (`tombstone`, `holder`, no `deleted_at`): it retires its
  local copy of that name and the copies carrying the recorded refresh-token
  hash, and lists nothing. It retires a copy **by name alone**, so a
  different login under the same name is retired too (the
  `account_name_taken` rule below needs this release), and its report calls
  every holder "the LLM proxy", also for a `serves = "device"` holder. It
  never seals over a held entry: it does not seal rotating logins, and its
  `remove` keeps a holder tombstone (`holder-kept`).
- **A retired entry** is written as a **deletion tombstone** (`deleted_at` =
  `entry.retired_at`, `credential: null`) with `entry.state = "retired"`, and
  keeps the last `holder` for display. A new release reads `entry.state` and
  lists the account `retired`; an older release applies a removal: it deletes
  its copy of a shareable account created before that moment, keeps a retired
  or held copy, and never seals the account again. A retired entry written
  as a holder tombstone without a holder would be ignored by an older pull,
  whose next `push` would reseal a shareable credential over it.
- **A removed entry** is the deletion tombstone of today, with `entry`.
- **An older release's own writes** carry no `entry` (Q71 says how they are
  merged). A holder running an older release applies no retire or remove; the
  migration therefore upgrades the custodian first.

```json
{
  "format": "ah-registry-credential/v1",
  "account": {
    "name": "work-a",
    "agent": "Codex",
    "aliases": [],
    "encrypted": false,
    "credential_kind": "rotating-token",
    "created": "2026-10-20T08:00:00Z",
    "status": "active"
  },
  "credential": null,
  "tombstone": true,
  "last_refresh": "2026-10-26T09:00:00Z",
  "holder": {
    "device": "<holder vault device id>",
    "device_name": "<holder device name>",
    "since": "2026-10-26T09:00:00Z",
    "serves": "llm-proxy",
    "custody": "held",
    "handover_from": null,
    "handed_over_refresh_token_sha256": "<hex>"
  },
  "entry": {
    "revision": 7,
    "state": "active",
    "retired_at": null,
    "updated_at": "2026-10-26T09:00:00Z",
    "updated_by": "<device id>",
    "descriptive_updated_at": "2026-10-20T08:00:00Z",
    "provider_account_sha256": "<hex>"
  }
}
```

- `holder.serves`: `llm-proxy` (the custodian's proxy serves it; a local
  launch on any device is refused, Q25) or `device` (the holder's own agents
  use it; every other device refuses a local launch with
  `credential_held_elsewhere`, naming the holder). Absent in an entry written
  before this design, it reads as `llm-proxy`: until now only the proxy held
  logins.
- `holder.custody`: `held`, or `handover-pending` while a handover to
  `holder.device` is in flight from `holder.handover_from` (Q72).
- `holder.device_name`: the holder's own name for itself
  (`ah credentials device rename`), so every device can show it. A device id
  is shown when it is missing.
- The refresh-state fields of the holder record (`last_refresh`,
  `last_refresh_error`, `last_refresh_error_reason`) are not in the entry. They
  change with every refresh and are reported in the account status object
  (Q70), so the entry changes only when the operator or a custody change
  changes it.
- `entry.provider_account_sha256`: the SHA-256 of the provider's stable
  account identifier (the ChatGPT account id of a Codex login, the subject of
  a grok OIDC login, the Google subject of a Google login), read from the
  login's own claims when the entry is written. It tells "the same login on two
  devices" (a second holder) from "two logins that happen to share a name"
  (Q71). It is empty when the login carries no such identifier.
- `entry.revision`: a counter inside the sealed plaintext (Q71).

**On every device**, `pull`, `sync` and the background sync materialize a held
entry whose holder is another device as a **metadata entry** in
`accounts.toml`: the account fields and the holder record, `status` from
`entry.state`, no key file. Today the same pull creates nothing for an account
the device does not have. A metadata entry is:

- listed by `ah credentials list` and, because the daemon lists the
  registry's accounts, by `ah credentials status`, the account-limits REST
  list and the WebUI (§ CLI presentation);
- never projected into an agent home, imported, refreshed, verified, pushed as
  a credential or selected for a local launch. The local resolver and
  `SelectionStrategy::Auto` skip it; naming it with `--account` in a local
  launch is refused (`credential_held_elsewhere`, or
  `credential_held_by_llm_proxy` for `serves = "llm-proxy"`). In remote mode
  `--account` already names the proxy host's accounts and is unchanged;
- never probed by an account-limits collector (it has no secret here); its
  windows arrive through the account-limits sync from the device that observes
  them (AL16, AL17) and, as a summary, through the account status object.

A device that still has a live copy of the same login (same
`provider_account_sha256`, or the recorded refresh-token hash) retires it as
today
([Custody § Retiring the other copies](Remote-LLM-Proxy-Held-Login-Custody.md#retiring-the-other-copies)).
A local login of the same name for **another** provider account is not
retired: the pull reports `account_name_taken` naming both, and the operator
renames one (remove and add it under another name). Today such a login is
retired by name alone.

### Any device can hold a login (Q69)

Serves: VAR-AREQ1.

> **Revised by Q84, Q92**
> ([Vault-Account-Credentials.md](Vault-Account-Credentials.md#several-credentials-one-holder-each-q84)).
> Superseded: one holder per account. Each device that uses an account holds
> a credential of its own; the claim rules below apply per credential.

A single-holder login signed in on a workstation is held by that workstation:
`add`, `import`, `mint` and `login` write a held entry with
`serves = "device"` naming this device, and a holder record in the local
entry. The login is used locally as it is today (the agent refreshes it
itself), so nothing about launches changes for its holder; the difference is
that every other device lists it. `push --include-rotating` still hands it
over to the custodian (Q72), which changes `serves` to `llm-proxy`.

On the custodian, `serves = "device"` means **held and not served**: nothing
launches agents from the proxy's store (Q25 stands), so such a login is
listed and kept, and nobody refreshes it. Its access token expires; whether
its refresh token outlives a long idle period is the provider's policy, and a
login that has to be served later may need a new sign-in.

A single-holder login already on a device when the device upgrades is
**claimed** by the device's first unlocked sync (the holder writes its entry),
unless the vault already has an object under its id:

- a held entry naming another device: the local copy is retired (above);
- a sealed copy from before Q59 (Q60): it may have been materialized on other
  devices too, so no device claims it silently. It is listed on every device as
  `unclaimed (sealed by an older release; no holder recorded)`. The device the
  operator chooses claims it explicitly: `push --account <ACCOUNT>` on that
  device (with `--include-rotating` on the custodian, which adopts it for
  serving, Q77). A plain `push` on a device whose server names a custodian
  still hands it over, as Q60 decided;
- an entry naming this device: nothing to do.

A claim is the operator's statement that this copy is the one to keep. It
runs the checks of an adoption (Q77) and asks for confirmation on a terminal,
because another device may still be using a materialized copy.

Every claim, the automatic one included, is written against the object
version it read. When the relay refuses it (`409`), the claimer pulls and
runs its checks again; an entry that now names another holder refuses the
claim, and the local copy is handled as above. Two holders arise only when
the relay accepts two claims of one version (a faulty or hostile relay) or
when a device holds custody without an entry (a hand-written holder record);
Q71 resolves those.

### Holder status: state, plan and limits (Q70)

Serves: VAR-AREQ1.

> **Revised by Q87**
> ([Vault-Account-Credentials.md](Vault-Account-Credentials.md#status-per-credential-q87)).
> Superseded: one object `acctstatus/<name>/<agent>` per account. Each
> non-reusable credential has a status object written by its holder, and
> plan and limits per account are computed by the reader. The single-writer,
> sequence, threshold and heartbeat rules below stand per object.

What changes often is kept out of the entry, so that edits by the operator and
custody changes never conflict with observations. The holder writes it to a
second object, the **account status object**
`acctstatus/<name>/<agent>` (sanitized `acctstatus_<name>_<agent>`, a prefix a
locked-vault push does not withhold because it never holds a login):

```json
{
  "format": "ah-account-status/v1",
  "account": { "name": "work-a", "agent": "Codex" },
  "device": "<holder device id>",
  "custody_since": "2026-10-26T09:00:00Z",
  "sequence": 42,
  "reported_at": "2026-10-26T10:15:00Z",
  "holder_state": {
    "state": "ok",
    "since": "2026-10-26T09:00:02Z",
    "reason": "",
    "last_refresh": "2026-10-26T09:00:02Z",
    "access_expires_at": "2026-10-26T19:00:00Z"
  },
  "plan": "plus",
  "limits": [
    {
      "window": "rolling_5h",
      "scope": null,
      "used_percent": 12.0,
      "resets_at": "2026-10-26T13:40:00Z",
      "observed_at": "2026-10-26T10:14:31Z"
    },
    {
      "window": "weekly",
      "scope": null,
      "used_percent": 40.0,
      "resets_at": "2026-10-29T00:00:00Z",
      "observed_at": "2026-10-26T10:14:31Z"
    }
  ]
}
```

- **One writer.** Only the holder device writes it. A reader uses it only when
  `device` and `custody_since` equal the entry's `holder.device` and
  `holder.since`, so the status of a former holder is ignored after a
  handover, and a status a former holder writes late cannot override the new
  holder's. `sequence` grows with each write of one custody; a reader never
  installs a lower one (a relay version is authenticated only by the
  [object binding](Platform-Login-and-Credential-Sync.md#object-binding) of
  format 2, and even then is not fresh; the sealed `sequence` is always
  authenticated). One writer is a rule the enrolled devices follow,
  not a cryptographic guarantee: every device holds the UMK and could seal
  the object, as it could any other. The vault's trust model is unchanged
  (an enrolled device is trusted); what the rule removes is conflicts.
- **`holder_state.state`**: the held-login states of
  [Held logins § Failure behaviour](Remote-LLM-Proxy-Held-Logins.md#failure-behaviour-of-held-logins)
  (`ok`, `refreshing`, `refresh_unavailable`, `needs_login`,
  `reuse_detected`), plus `secret_missing` (Q76) and, for `serves = "device"`,
  the account's registry status (`active`, `expired`, `error`).
- **`plan` and `limits`**: the plan tier and the latest reading of each window,
  as the account-limits model defines them
  ([Account-Limits-Dashboard.md § Data model](Account-Limits-Dashboard.md#data-model));
  no history. Used share, reset time and observation time only, never a
  secret.
- **Sources.** On the custodian, the proxy keeps limit telemetry in memory
  (Q38) and already updates the holder record. It also writes
  `account-status.json` in its store (mode `0600`, atomic, no secret): per held
  account its holder state, plan and latest windows, at once on a holder-state
  change and at most once a minute per account otherwise. On any other holder,
  the device's account-limits store and its registry are the source.
- **When it is sealed.** The holder's sync (the custodian's unattended sync,
  Q75; a workstation's daemon background sync, every 5 minutes) seals a new
  status when the holder state or plan changed, a window's used share moved by
  5 points or more, a reset time changed, a window became or stopped being
  limited, or the last seal is an hour old (a heartbeat, so that every device
  can tell a holder that stopped reporting: `reported_at`). Otherwise it seals
  nothing, so the object version does not move on every request.
- **The account-limits store stays the detailed source.** The proxy's
  observations reach the server as today (AL17) and every device's daemon
  through the account-limits sync (AL16), keyed by the same `<agent>:<name>`.
  `ah credentials status` prefers a window from the account-limits store when
  it is newer than the summary, and otherwise shows the summary, marked as
  read from the vault (§ CLI presentation). The registration's
  `held_accounts` is kept as it is (it is what `push` checks before sealing,
  and what older releases read).

Shareable accounts need no status object: every device holding their secret
observes them itself.

### Edits from several devices (Q71)

Serves: VAR-AREQ1.

> **Revised by Q88**
> ([Vault-Account-Credentials.md](Vault-Account-Credentials.md#merging-concurrent-edits-q88)):
> the merge applies per object; the custody group moves to the credential
> entry; identity is set once instead of fixed; account state dominates its
> credentials.

An entry is written by its holder (custody), by the handover target (taking
custody) and by any device (retire, remove, aliases). The relay already
refuses a write based on a stale version (`409`), and the client then pulls
and resolves. For an account entry, resolving is a **merge**, not
last-writer-wins, so that no edit is lost and every device computes the same
result:

| Field group                                                                         | Who may change it                                        | Merge of two concurrent versions                                                                                                                                                                                                                                                                                           |
| ----------------------------------------------------------------------------------- | -------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Custody (`holder`)                                                                  | The holder (handover start, claim) and the target (take) | A successor wins: the version whose holder is the other's handover target (or whose `handover_from` is the other's holder); for one holder, `held` beats `handover-pending`. Otherwise (two independent claims) the earlier `holder.since` wins, then the lower device id. A non-holder's write keeps the custody it read. |
| Lifecycle (`entry.state`, `retired_at`)                                             | Any device                                               | Within one generation (same `account.created`) the later state of `active` < `retired` < removed wins. A later generation (the name re-added) wins over an earlier one, as for deletion tombstones today.                                                                                                                  |
| Descriptive (`aliases`)                                                             | Any device                                               | The later `descriptive_updated_at` wins, then the lower device id.                                                                                                                                                                                                                                                         |
| Identity (`name`, `agent`, `created`, `credential_kind`, `provider_account_sha256`) | Nobody (a new generation is a new account)               | Taken from the winning generation.                                                                                                                                                                                                                                                                                         |

The merged entry gets `revision = max + 1`. A device never installs an entry
whose `revision` is lower than the highest it has recorded for that id (the
sync ledger keeps it), so a relay that serves an old version (relay versions
are not authenticated in format 1, and the
[object binding](Platform-Login-and-Credential-Sync.md#object-binding) of
format 2 makes them authentic but not fresh) cannot roll an entry back: a
retire cannot be undone and
a handover cannot be reverted by replay. A re-add reads the removed entry's
revision and continues from it.

The revision check has two limits, stated so that nobody relies on more:

- A device that has never recorded an entry (a new device, or one whose
  ledger was lost) trusts the first version the relay gives it.
- An envelope **without `entry`** is the write of an older release (a
  shareable credential it resealed, a holder tombstone of its own custody, a
  deletion). It is not refused for a missing revision, because a legitimate
  older device would otherwise be ignored for good, and so it cannot be told
  from a replayed pre-design version. It is merged with the recorded entry by
  the rules above, taking the recorded revision plus one, and it can never
  lower the lifecycle state. Full rollback protection holds once every device
  runs this release.

The device that **loses a custody conflict** learns it at its next pull: an
entry naming another holder, with the same `provider_account_sha256`. It
stops using its copy and retires it (renamed, never deleted), and the pull
reports it with both device names. A device that holds custody without an
entry (a holder record written by hand or by an older release) and finds an
entry naming another device that did not reach it through a handover from
this device does the same comparison: it publishes its own claim with its
recorded `since`, the merge keeps the earlier claim, and the later claimer
retires its copy. Keeping the first claim and parking the other leaves one
holder and the other copy recoverable. It cannot undo what happened before:
if both copies were refreshed while both devices held them, the provider may
already have revoked the login for refresh-token reuse, and the remaining
holder then reports `reuse_detected` and needs a new sign-in. The claim
prompt (Q69, Q77) says so.

Timestamps are device clocks, with the limits recorded for deletion tombstones
([Credential-Minting-and-Sync.md § Deleting an account across devices](Credential-Minting-and-Sync.md#deleting-an-account-across-devices)).
`revision` protects against replay, not against a wrong clock.

### Handover keeps one holder and a recoverable copy (Q72)

Serves: VAR-AREQ1, CRED-AREQ6.

> **Revised by Q92**
> ([Vault-Account-Credentials.md](Vault-Account-Credentials.md#custody-operations-act-on-credentials-q92)):
> a handover moves one credential; the journal names gain its credential id.

The handover of
[Custody § How a login reaches the proxy host](Remote-LLM-Proxy-Held-Login-Custody.md#how-a-login-reaches-the-proxy-host)
is kept: the same handover object sealed to the target's device key and the
UMK, the same retirement of copies. The change is that the account entry moves
with it in two steps, and each end keeps a journal next to the key file, in
the style of the refresh journal (atomic write, `fsync`, mode `0600`, no
secret):

On the handing device D (`push --include-rotating`, or a plain `push` of a
pre-Q59 copy):

1. Take the credential-file lock and recover any refresh journal; refuse
   while a session uses the account (unchanged).
2. Write the **handover journal** `keys/<account>/.<agent>.handover.json`:
   `{target, started_at, refresh_token_sha256, step: "started"}`.
3. Retire the local copies (unchanged; native files only on confirmation).
   The key file is renamed `.retired-<timestamp>`; the journal records that
   name before the rename.
4. Seal the handover object from the retired key file, and the entry with
   `holder = {device: T, custody: "handover-pending", handover_from: D}`.
   Journal `step: "sealed"`.
5. Upload the handover object, then the entry. Journal `step: "uploaded"`.
   The journal is removed when D sees the entry `held` by T.

On the target T (`pull`, or the custodian's unattended sync):

1. Open the handover object addressed to T. Write the **intake journal**
   `keys/<account>/.<agent>.intake.json`: `{object_id,
refresh_token_sha256, step: "opened"}`.
2. Retire T's other local copies; write the key file and the holder record
   (`custody = "held"`) under the credential-file lock. Journal
   `step: "stored"`. From here the proxy serves it.
3. Seal the entry (`custody = "held"`, `since` now, `handover_from` kept, so
   that the merge of Q71 recognizes it as D's successor) and a tombstone over
   the handover object; upload both. Remove the journal.
4. One refresh through the refresh journal (unchanged).

| Interrupted after                   | Holders | Recoverable copies                       | Recovery (any later `push`, `pull`, `sync` or background pass)                                |
| ----------------------------------- | ------- | ---------------------------------------- | --------------------------------------------------------------------------------------------- |
| D1-D2                               | D       | D's key file                             | A `started` journal whose key file is untouched is dropped; the next `push` starts over       |
| D3 (copies retired, nothing sealed) | none    | D's retired key file                     | D reseals from the retired file (it was never used since) and uploads                         |
| D4-D5 (partly uploaded)             | none    | D's retired file, the handover object    | D uploads what is missing; an entry without its handover object is not acted on by T          |
| T1 (opened, nothing stored)         | none    | D's retired file, the handover object    | T opens it again                                                                              |
| T2 (stored, entry not updated)      | T       | T's key file, D's retired file, handover | T sees its own holder record and an entry pending to it, and publishes `held` (Q76)           |
| T3 (entry or tombstone missing)     | T       | T's key file, D's retired file           | T uploads what is missing; a handover object for an account T holds is tombstoned (unchanged) |

At no point do two devices hold a non-retired copy (D stops at step 3, T starts
at step 2), and a copy that can be restored always exists: D's retired file
or the handover object until T stores the login, T's key file from then on.
D's retired file stays restorable only until T's first refresh (T4), which
spends its refresh token. To keep a copy at every step, `ah credentials
remove` of a retired copy is refused while the entry is `handover-pending`
**or** a handover journal for the account exists on that device (the D3
state, before the pending entry is uploaded; today removal is allowed at any
time), and the retired copy stays until the operator removes it (Q19).

While the vault still names D as the holder (D3 to D5 before the upload), D's
missing key file is explained by its journal and is not reported
`secret_missing` (Q76). An older release on a third device reads the pending
entry as a holder tombstone naming T, which is correct.

### Retire and remove from any device (Q73)

Serves: VAR-AREQ1.

> **Revised by Q89, Q85**
> ([Vault-Account-Credentials-Operations.md](Vault-Account-Credentials-Operations.md#retire-and-remove-at-both-levels-q89)).
> Retire and remove gain a credential level. Superseded: the refusal of
> `add` for a name the vault lists as an active account
> (`credential_held_elsewhere`); such an `add` mints a new credential in the
> account
> ([Q85](Vault-Account-Credentials-Operations.md#minting-a-credential-in-an-existing-account-q85)).

- **Retire** (`ah credentials retire <ACCOUNT>`, new): the account stays
  listed with `state = "retired"`, and no device keeps its secret. Any device
  writes the entry; the holder, at its next sync, stops using the login
  (the proxy refuses it from its next connection with
  `remote_proxy_account_inactive`, its existing code for an inactive account)
  and deletes the key file and refresh journal under the credential-file lock.
  A shareable account's entry drops its sealed credential (the entry becomes
  metadata only), and each device deletes its key file at its next pull.
  Nothing is revoked at the provider (as for `remove` today). A retired account
  comes back only through a new login under its name (`add` on the device
  that should hold it), which starts a new generation.
- **Remove** (`ah credentials remove <ACCOUNT>`, unchanged syntax): the
  deletion tombstone of today, now also for a held account from any device.
  Today a removal never overwrites a holder tombstone (`holder-kept`); under
  this design the lifecycle merge decides (removed outranks active and
  retired within a generation), and the holder deletes the key file and
  journal at its next sync. On a device that has a **retired copy** of the
  account, `remove` deletes that copy first, as today, and does not remove
  the account in the same run; the report says so.
- **Confirmation.** Retiring or removing a single-holder login from a device
  that does not hold it destroys a login that cannot be restored without a new
  sign-in, on a device the operator is not looking at. Both ask for
  confirmation on a terminal, naming the holder; without a terminal they
  refuse unless `--force` is given.
- **A locked vault** records the retire like a pending removal.
- **The holder offline.** The entry is retired at once for every device that
  pulls; the holder applies it when it next syncs. Until then a proxy holder
  still serves the login if devices can still reach it (devices whose tokens
  it accepted before keep working while the server is unreachable, decision
  Q117 of [Remote-LLM-Proxy.md](Remote-LLM-Proxy.md#decisions)). An operator who needs it
  stopped at once runs `retire` on the holder.

`add` from a device that does not hold the account: `add` of a name the vault
lists as an **active** account of that agent is refused
(`credential_held_elsewhere`, naming the holder), because a second login
under one name is the conflict of Q71. A retired or removed name can be added
again, which starts a new generation.
Replacing a held login is `ah credentials reauth` on its holder. Adding a new
login from any device makes that device its holder; `push --include-rotating`
then hands it to the custodian.

### The separate proxy store (Q74)

Serves: VAR-AREQ1, RLP-AREQ3.

The "separate proxy store" bundles two things, and the answer differs:

1. **A separate registry**, the only place that lists held logins. This is
   what VAR-AREQ1 removes, and under this design it no longer exists: the
   store's `accounts.toml` is the vault's view plus the secrets this device
   holds, like on every device, and every other device lists what it holds.
2. **A separate vault device and secret store**, owned by the user that runs
   `serve-remote`. This stays the recommended layout, and Q49 does not change
   that, because the reason is the user boundary of Q62, not enrollment.

Q49 made it possible for the proxy to serve the host's own store (the
operator's `AH_HOME`) once that host enrolls. It is supported where
`serve-remote` runs under the operator's own user. It is not recommended for a
proxy host:

- **Held refresh tokens need the boundary the CA key has.** Q62 runs
  `serve-remote` under a user of its own so that no application of another
  user can read the proxy's CA key; the boundary is the user id. A held
  refresh token is at least as sensitive: it is a long-lived, rotating
  sign-in to a subscription, and whoever reads it can become a second holder
  and get the token family revoked. In the operator's own store it is
  readable by every application of the operator's user on the proxy host,
  including the agents the operator runs there.
- **The unit cannot see the operator's home.** The Q62 unit sets
  `ProtectHome=yes` and keeps `--credentials-dir` inside its state directory.
  Serving the operator's store means dropping that protection.
- **One device per store keeps custody simple.** The custodian is the device
  whose key opens handovers. Keeping it in the proxy's state directory keeps
  the device key, the held secrets and the journals under the same user and
  the same `StateDirectory`.

So the custodian is a vault device whose store lives in the proxy's state
directory and belongs to the proxy's user: the current separate `AH_HOME`,
which is no longer separate in what it lists. The host's own store, when it
exists, is an ordinary device of the vault (enrolled by `device enroll`, Q49,
or its copied `umk.json` deleted), and it lists the held accounts like any
other device. The store marker `llm-proxy-store.json` stays: it is the local,
offline record of which device on the host is the custodian, read by `add`,
`import` and `pull`. The role is also visible to every device through each
held entry's `serves = "llm-proxy"` and `device_name`. A separate device
descriptor object for roles was considered and is not needed: the server
registration already names the custodian for handovers, and the entries carry
what the listing shows.

Moving the custodian between stores (for example, into the host's own store)
needs no sign-in: start `serve-remote` on the new store, and `push
--include-rotating` on the old custodian hands every held login over (Q72).

### The custodian syncs unattended; the proxy reads the view (Q75)

Serves: VAR-AREQ1.

> **Revised by Q86**
> ([Vault-Account-Credentials-Operations.md](Vault-Account-Credentials-Operations.md#selection-and-limits-per-account-q86)):
> the custodian's sync also writes the merged limit view the proxy reads.

- **The proxy never opens the vault.** `serve-remote` reads its store's
  `accounts.toml` and key files per connection, as it does today. The vault's
  key (UMK) opens every sealed secret of the vault, and keeping it out of the
  long-lived, network-facing process keeps it out of reach of a bug there.
- **The custodian's sync** is `ah credentials sync`, run unattended as the
  proxy's user on the proxy's store every 5 minutes (the daemon's background
  cadence, `AH_VAULT_SYNC_INTERVAL_SECS`). It installs entries (metadata
  entries, retires, removals), takes handovers addressed to the custodian
  (today a manual `pull`), and seals the custodian's own entries and status
  objects. The supported shape is a systemd timer next to the Q62 unit, with
  the same `User=`, `StateDirectory=` and protections; the repository ships no
  unit, as for Q62. An `ah` daemon running as that user is equivalent.
- **Unattended unlock.** The sync needs the vault unlocked without a prompt.
  On a headless Linux host the passphrase is a systemd encrypted credential,
  `agent-harbor.vault-passphrase`, loaded with `LoadCredentialEncrypted=` and
  protected exactly as the CA key is (Q62). The vault unlock order gains one
  step, after `--passphrase` / `AH_VAULT_PASSPHRASE` and before the OS
  keystore: the file of that name in `$CREDENTIALS_DIRECTORY`, when the
  variable is set, refused when it is a symlink or readable by group or
  others. Where the build has the `tpm` unlock backend, `unlock-method set tpm`
  is an alternative that needs no new step. A passphrase in the unit's
  `Environment=` is not acceptable: every user can read it with `systemctl
show`.
- **What unattended unlock costs.** It is an operator decision (Open
  Question 4), because it puts the key of the whole vault within reach of the
  proxy host without a person present:
  - The passphrase opens the UMK, and the UMK opens every object of the
    vault: every shareable credential, factor and browser profile of the
    fleet, whether or not the custodian's store materializes it, and it can
    seal any object, so it can also retire, remove or forge any account's
    entry for every device.
  - Its boundary is the one Q62 gives the CA key: root, anyone who can start
    or change units, and every process running as the proxy's user can obtain
    it. The sync and `serve-remote` share that user (they share the store),
    so a compromise of `serve-remote` can read the decrypted passphrase from
    the sync unit's credentials directory while a sync runs. Keeping the vault
    out of `serve-remote` protects against a bug in it, not against code
    execution as its user.
  - A disk copy decrypts it only with the host key, and with the TPM2 when it
    is bound to one (as for the CA key).
  - Without it (option C) the custodian applies retires and takes handovers
    only when the operator runs the sync, and nothing that unwraps the
    vault's key rests on the proxy host.
- **Offline.** When the server is unreachable the sync fails, the proxy keeps
  serving from the last view (its secrets are local), and the next sync
  catches up. In practice the proxy then serves nobody anyway: device tokens
  are validated by the server and an outage fails closed (Q1). An entry change
  that has not reached the custodian (a retire) takes effect at its next
  successful sync.

✓ **Implemented** (2026-10-27, phase 3 of
[Vault-Account-Credentials.md](Vault-Account-Credentials.md)): the unlock
step (the file `agent-harbor.vault-passphrase` in `$CREDENTIALS_DIRECTORY`,
read with the rules of the CA key credential: opened with `O_NOFOLLOW`
relative to the directory's descriptor, refused when it is a symlink, not a
regular file, another user's, or readable or writable by group or others,
except group read on a root-owned file shared through an ACL; read into
memory only and wiped after use; a refused credential fails the unlock instead of
falling through to another source), and the record of each run of the
custodian's sync: `custodian-sync.json` in the store (when the sync last ran,
last succeeded, how it unlocked the vault, the first line of the last
failure, what it did with the limit view of Q86; no secret). The proxy reads
the record and reports it in its registration (`custodian`: `custodian_sync`
`ok`, `stale` (no success within 15 minutes), `failing` or `never`, and the
limit view's state), which `ah servers proxy status` prints; `ah health`, run
as the proxy's user on its store, reports it too and recommends a fix when
the sync does not run. A server from before this field refuses it (the
registration denies unknown fields), and the proxy then reports without it.

The reference units, next to the Q62 unit (`serve-remote`, user
`ah-llm-proxy`, `StateDirectory=ah-llm-proxy`); the passphrase is encrypted
once, as root, exactly as the CA key is
(`systemd-creds encrypt --with-key=host+tpm2 --name=agent-harbor.vault-passphrase
<file> /etc/credstore.encrypted/agent-harbor.vault-passphrase`, then the
plain file deleted):

```ini
# ah-credentials-sync.service
[Service]
Type=oneshot
User=ah-llm-proxy
Environment=AH_HOME=/var/lib/ah-llm-proxy/ah-home
ExecStart=/usr/bin/ah credentials sync
LoadCredentialEncrypted=agent-harbor.vault-passphrase:/etc/credstore.encrypted/agent-harbor.vault-passphrase
StateDirectory=ah-llm-proxy
StateDirectoryMode=0700
UMask=0077
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
CapabilityBoundingSet=

# ah-credentials-sync.timer
[Timer]
OnBootSec=1min
OnUnitActiveSec=5min
Persistent=true

[Install]
WantedBy=timers.target
```

`AH_HOME` is the proxy's store (the `--credentials-dir` of `serve-remote` is
its `credentials/` directory); the user configuration there
(`$AH_HOME/config.toml`) names the vault's server and, for Q86, the
account-limits sync server. No `Environment=` line carries the passphrase.

### When the vault and the secrets disagree (Q76)

Serves: VAR-AREQ1.

> **Revised**
> ([Vault-Account-Credentials.md](Vault-Account-Credentials.md#when-the-vault-and-the-secrets-disagree-q76-per-credential)):
> the table holds per credential entry, with added rows.

The holder compares its view with its key files at every sync, and the proxy
at every connection:

✓ Implemented (2026-10-27, phase 3 of
[Vault-Account-Credentials.md](Vault-Account-Credentials.md#implementation-notes-phase-3)):
the proxy's refusals at every connection from the store's view, including
`remote_proxy_held_credential_missing`, and the holder's `secret_missing`,
listed on every device; the rows of the restored backup and the two claims
as the phase 3 notes describe. The listing says `held by <device> · secret
missing`, the separator of every state in Q90's listing.

| Vault entry                                                     | Secret on this device                             | Outcome                                                                                                                                                                                                                                                                                                                                                                                   |
| --------------------------------------------------------------- | ------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Held by this device, active                                     | Present                                           | Served (`llm-proxy`) or used locally (`device`).                                                                                                                                                                                                                                                                                                                                          |
| Held by this device, active                                     | Missing, with a handover journal of this device   | The interrupted handover (Q72, D3-D5): not served, not `secret_missing`; the handover resumes.                                                                                                                                                                                                                                                                                            |
| Held by this device, active                                     | Missing                                           | Not served. The proxy refuses the account with `remote_proxy_held_credential_missing` (new); its status reports `secret_missing`, so every device lists it as `held by <device>: secret missing`. A handover addressed here is taken if one exists; otherwise the operator signs in again (`add` on the holder after `remove`, or `reauth`). The entry is never reassigned automatically. |
| Held by another device, not through a handover from this device | Present, with this device's own holder record     | Two claims (Q71): this device publishes its claim with its recorded `since`; the earlier claim is kept, the later claimer retires its copy. Not served until the merge names this device.                                                                                                                                                                                                 |
| Held by another device, or `handover-pending` from this device  | Present (live copy)                               | Not served from the moment the view says so. The copy is retired (renamed, never deleted) unless a handover journal of this device explains it (Q72).                                                                                                                                                                                                                                     |
| Retired or removed                                              | Present                                           | Not served; the key file and journal are deleted under the lock (the operator's retire or remove).                                                                                                                                                                                                                                                                                        |
| Pending to this device                                          | Present, with this device's holder record         | The interrupted intake: this device publishes `custody = "held"` (Q72, T2).                                                                                                                                                                                                                                                                                                               |
| Pending to this device                                          | Missing                                           | The handover object addressed here is taken (Q72, T1). If there is none, the account is listed `handover pending` on every device and nothing is served (Open Question 7).                                                                                                                                                                                                                |
| None (no object under the id)                                   | Present, single-holder, no holder record          | This device claims it (Q69): it writes a held entry naming itself.                                                                                                                                                                                                                                                                                                                        |
| None (no object under the id)                                   | Present, with a holder record naming this device  | This device publishes its held entry (the holder writes the record). This covers a holder record written by hand and every custody taken before this design that left no tombstone.                                                                                                                                                                                                       |
| A sealed copy from before Q59                                   | Present, with a holder record naming this device  | Custody the operator already took (a hand-written record, or an adoption interrupted after the holder record, Q77): this device replaces the copy with its held entry.                                                                                                                                                                                                                    |
| A sealed copy from before Q59                                   | Present, no holder record                         | Unclaimed until the operator claims or adopts it (Q69, Q77); behaviour as today until then.                                                                                                                                                                                                                                                                                               |
| Held by this device                                             | Present, but no holder record (a restored backup) | The holder record is rewritten from the entry, with a warning; the token's refresh history cannot be checked, so a stale copy shows as `needs_login` at its first refresh.                                                                                                                                                                                                                |

### Adoption (Q77)

Serves: VAR-AREQ1.

> **Revised by Q92**: adoption records the login as a credential of the
> account of its identity
> ([Vault-Account-Credentials.md](Vault-Account-Credentials.md#custody-operations-act-on-credentials-q92));
> the interface and checks below stand.
>
> ✓ **The interface is implemented** (2026-10-26, decision Q80 of
> [Custody § Adopting a login already in the proxy's store](Remote-LLM-Proxy-Held-Login-Custody.md#adopting-a-login-already-in-the-proxys-store)):
> `push --include-rotating` on the custodian adopts, `--account` narrows `push`
> and `sync`, with the checks, the confirmation and the crash rules below. It
> writes today's holder record and holder tombstone, not the held entry and
> status object of this design. The holder records it writes, and those FC8
> wrote by hand, are what this design's first sync of the custodian upgrades
> to held entries (Q76, Q78, § Migration step 4); approving the design changes
> what adoption writes, not its command.

The queued operator item: take custody, on the custodian, of a rotating login
already stored in the proxy's store whose vault object is a copy sealed before
Q59. It is the custodian's case of the claim in Q69, with `serves =
"llm-proxy"`, and it writes the held entry of this design directly.

- **Interface.** `ah credentials push --include-rotating` run on the
  custodian. Today `--include-rotating` means "hand rotating logins over to
  the custodian"; on the custodian itself the handover target is this device,
  so the same request becomes taking custody in place. No new subcommand.
  `--account <ACCOUNT>` (new, repeatable, `push` and `sync`) limits the run to
  the named accounts, so the operator can adopt some logins of the store and
  leave others (the Free login of § Migration).
- **Checks that no other copy is known, before anything changes.** The
  account is a single-holder login in this store with a key file. The vault
  object under the account's id is absent, an inert sealed copy, or an entry
  naming this device; a held entry naming another device refuses
  (`credential_held_elsewhere`). No untaken handover object for the account
  (one that opens as a handover, not as a handover tombstone) is addressed to
  another device. The registration's `held_accounts` of this vault does not
  list it under another device. Encrypted accounts are refused (unchanged
  rule).
- **What it cannot check, it asks.** A sealed copy from before Q59 may have
  been materialized on any device that pulled before Q60. The terminal prompt
  says so, names `ah credentials pull` on those devices (which retires their
  copies once the entry exists), and warns that a copy still in use elsewhere
  will be invalidated at the next refresh. Without a terminal it refuses.
- **Then, in the order of taking custody:** retire the other local copies
  (Q19), write the holder record under the lock, **delete the sealed copy**
  by replacing it with the held entry, upload it, seal the status object,
  and perform one refresh through the journal. The relay has no delete; it
  stores one version per object, so the replacement removes the token's
  ciphertext from the relay. Other devices' local vault caches keep the old
  ciphertext until their next pull replaces it; they never materialize it
  (Q60). A crash before the holder record changes nothing; after it, the next
  sync replaces the copy and publishes the entry (Q76).
- **Idempotent.** An account already held here is reported `already held
here` and left alone.
- **Records written before this design** (a hand-written holder record, or an
  adoption done by an earlier build that wrote a holder tombstone without the
  new fields) need no step: the custodian's first sync publishes or upgrades
  the entry in place (Q76, Q78). No new sign-in, no new refresh.

### Holder tombstones and inert copies (Q78)

Serves: VAR-AREQ1.

> **Revised by Q92**: a holder tombstone reads as an account with one
> credential
> ([Vault-Account-Credentials.md](Vault-Account-Credentials.md#custody-operations-act-on-credentials-q92)).

- **A holder tombstone is a held entry.** The format is kept (`tombstone:
true`, `holder`), so the tombstones on the relay are already held entries
  without the new fields. The holder adds them at its first sync of this
  release (`revision` 1, `serves = "llm-proxy"`, its `device_name`,
  `provider_account_sha256` read from its own key file). Until then devices
  show what the tombstone has: the holder id and `since`. The conflict rule
  that a held entry always beats a sealed copy is kept.
- **Handover tombstones** (the tombstone over a taken `handover_` object) and
  **deletion tombstones** are unchanged; a deletion tombstone gains `entry`
  (with `revision`). It is the `removed` state of Q71's lifecycle order, or
  the `retired` state when `entry.state` says so (Q68); one without `entry`
  (an older release's removal) is `removed`.
- **Inert copies (Q60)** stay inert: never uploaded again, never materialized.
  What changes is that every device lists the account as `unclaimed`, and that
  a claim (Q69) or adoption (Q77) replaces the copy, besides the handover and
  `remove` that replace it today.

### CLI presentation (Q79)

Serves: VAR-AREQ1.

> **Revised by Q90**
> ([Vault-Account-Credentials-Operations.md](Vault-Account-Credentials-Operations.md#cli-presentation-q90)).
> Superseded: the account-level `holder`, `holder_state`, `secret_here` and
> `distribution` of the JSON, and the one line per account of the listing;
> each account lists its credentials.

The listing commands show the vault's accounts on every enrolled device. New
fields are added to the JSON; no existing field changes meaning.

**`ah credentials list`** (text) groups by agent, as today, one line per
account, with the holder, the state, the plan, a limit summary and where the
secret is. Invented example, on a workstation:

```text
codex
  work-a   active   held by proxy-host, served by the LLM proxy · ok    plus  5h 12% · weekly 40%   secret: not here
  work-b   active   held by proxy-host, served by the LLM proxy · needs login (reuse detected)
                                                                       plus  -                     secret: not here
  free     active   held by proxy-host, not served                     free  -                     secret: not here
  laptop   active   held here                                          pro   5h 3%                 secret: here
  old      retired  2026-10-26                                         -     -                     secret: none
grok
  web      active   unclaimed (sealed by an older release; no holder recorded)                      secret: not here
claude
  ci-key   active   on every device                                    -     -                     secret: here
```

`held here` replaces the device name when the holder is this device; a retired
copy on this device adds `retired copy here (ah credentials remove deletes it)`.
An account the vault does not list yet says `not yet in the vault`.

**`ah credentials list --json`**: each account keeps `name`, `agent`,
`aliases`, `encrypted`, `status`, `created`, `last_used`, and gains:

```json
{
  "state": "active",
  "distribution": "single-holder",
  "holder": {
    "device": "<id>",
    "device_name": "<name>",
    "this_device": false,
    "serves": "llm-proxy",
    "custody": "held",
    "since": "<RFC 3339>",
    "handover_from": null
  },
  "secret_here": false,
  "local_copy": null,
  "holder_state": { "state": "ok", "since": "<RFC 3339>", "reported_at": "<RFC 3339>" },
  "plan": "plus",
  "limits": {
    "source": "account-limits",
    "windows": [
      {
        "window": "rolling_5h",
        "scope": null,
        "used_percent": 12.0,
        "resets_at": "<RFC 3339>",
        "observed_at": "<RFC 3339>"
      }
    ]
  },
  "in_vault": true
}
```

`distribution` is `single-holder`, `shared` (every device), `unclaimed` or
`local-only` (not yet in the vault); `holder` is `null` for a shared account;
`local_copy` is `null` or `retired`; `limits.source` is `account-limits` or
`vault`.

**`ah credentials status`** lists every account of the registry, now including
metadata entries, on every device. For an account held elsewhere, the
CREDENTIAL column reads `held by proxy-host · ok` or `held by proxy-host:
needs login (reuse detected)`, and the windows come from the account-limits
store when it has a newer reading than the vault summary, which is otherwise
shown with `vault` in the AGE column (as `proxy` marks the proxy's readings
today). `--refresh` skips an account whose secret is not here and says which
device holds it. The JSON (the REST list shape) gains a `custody` object per
account with the `holder`, `secret_here` and `holder_state` above, filled by
the daemon's registry provider, which already reads the registry.

**New commands and flags**, each because no existing one expresses it:

- `ah credentials retire <ACCOUNT> [--force] [--json]`: `remove` deletes an
  account everywhere; retiring keeps it listed with no secret anywhere, which
  is the "retired" state the operator asked to observe.
- `--account <ACCOUNT>` (repeatable) on `push` and `sync`: per-account custody
  (adopt one login, claim one, hand over one). ✓ Implemented with adoption
  (Q80); before it both commands acted on every account of the store at once.
- `--force` on `remove` also skips the confirmation of Q73.

## Migration of the current deployment

Serves: VAR-AREQ1.

> **Revised by Q91**: replaced by
> [Vault-Account-Credentials-Migration.md § Migration](Vault-Account-Credentials-Migration.md#migration-of-the-current-deployment-q91),
> which groups the logins by account identity.

The deployment: a proxy host whose `serve-remote` serves a separate store (its
own vault device, the custodian); the proxy host's agy (Google) login; three
Codex ChatGPT logins in that store that are being taken into custody (by
hand-written holder records, or by the queued adoption); an unheld Codex
login on the Free plan; workstations enrolled in the same vault. No step signs
in. No step before the cleanup of step 9 deletes a secret: an adoption
deletes only the relay's sealed copy, whose token stays in the custodian's
store. Every step can be run again, and an interrupted step is resumed by
running it again (Q72, Q76, Q77). The custodian goes first, so that its held
entries exist before any workstation of this release looks for a login to
claim.

1. **Upgrade** `ah` and `llm-api-proxy` on the proxy host. The workstations
   keep their older release until step 7, and keep working: they read held
   entries as holder tombstones, and only their listing lacks the new
   accounts.
2. **Keep the custodian store** where it is (Q74); its device id stays the
   holder of everything it holds, so nothing is handed over. If the host's own
   store holds a copied `umk.json`, enroll it (`ah credentials device enroll`,
   approved on a workstation, Q49) or delete the copy; this is optional.
3. **Set up the unattended sync** on the custodian (Q75), if the operator
   chooses it (Open Question 4): encrypt the custodian's vault passphrase as
   the systemd credential `agent-harbor.vault-passphrase` and install the
   timer as the proxy's user. Until then, or without it, run the sync by hand
   as that user: `AH_HOME=<custodian home> ah credentials sync`.
4. **First sync on the custodian.** It publishes:
   - a held entry for each login with a holder record naming the custodian,
     replacing the sealed copy from before Q59 if there is one: the Codex
     logins already held through hand-written records, and any adopted by an
     earlier build (Q76, Q78);
   - the agy login as it is today, from whichever enrolled store on the proxy
     host has it: a shareable Google login, whose entry is its sealed
     credential (if it was never pushed, this sync seals it, and every device
     then materializes it, as the sync policy for Google logins already does;
     see Open Question 3);
   - for the Free login: a held entry with `serves = "device"` if the vault
     has no object for it, or nothing if it has a sealed copy from before Q59
     (it is then listed as `unclaimed`).
     The report lists each account with its outcome.
5. **Adopt the Codex logins not yet held** (if FC8 has not held them by hand):
   on the custodian, as the proxy's user,
   `ah credentials push --include-rotating --account codex:<name>` for each of
   the three, confirming on the terminal (Q77). Each adoption refreshes the
   login once through the journal. One already held is reported
   `already held here`.
6. **The Free login**, as the operator decides (Open Question 2): keep it
   listed and not served, with `ah credentials push --account codex:<name>` on
   the custodian when it is `unclaimed` (a claim with `serves = "device"`); or
   serve it, with step 5's command for it.
7. **Upgrade every workstation**, then `ah credentials pull` on it, or wait
   for the daemon's background sync. Its copies of the held logins, if any,
   are retired as today.
8. **Verify** on a workstation: `ah credentials list --json` shows the three
   Codex logins `held` by the custodian with `serves = "llm-proxy"`, the Free
   login's chosen state, the agy login `shared`, and no account in
   `local-only`; `ah servers proxy status` shows the same held accounts; a
   remote-mode `ah codex --account <name>` launch is served.
9. **Clean up** when step 8 passes: `ah credentials remove` of the retired
   copies the pulls reported (Q19).

## Decisions

Approved with this document on 2026-10-26; the index is in
[Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions). The
proposed revision Q81-Q92 changes Q68, Q69, Q70, Q73 and Q79 in part and
applies the others per credential; each change is listed in
[Vault-Account-Credentials.md § What changes in Q67-Q79](Vault-Account-Credentials.md#what-changes-in-q67-q79)
and marked in the sections above.

- **Q67. The vault is the account registry.** Every account has one entry in
  the vault; a device's `accounts.toml` is its view plus the secrets the
  device holds (§ The vault is the account registry). _Rationale:_ VAR-AREQ1's
  constraint names the vault as the one place; a view that every device
  derives from it is the only reading in which no host-local registry can hold
  an account the vault does not list.
- **Q68. A single-holder login's entry is a held entry, materialized everywhere
  as a metadata entry.** It extends the holder tombstone wire-compatibly
  (§ The held entry). _Rationale:_ the tombstone already carries the holder and
  no secret, and older releases already refuse to materialize it; the missing
  piece was that other devices dropped it. _Revised in part by Q83, Q82:_ the
  holder record moves to a credential entry; the account entry keeps this
  wire shape.
- **Q69. Any device can hold a login; workstation logins are listed too.**
  `serves = "device"` (§ Any device can hold a login). _Rationale:_ since Q59 a
  workstation's rotating login is in no shared record, which is the same gap as
  the proxy's. _Revised in part by Q84:_ any device can hold a credential,
  and several devices each one of the same account.
- **Q70. Holder state, plan and limits are a separate object with one writer.**
  Sealed on change and hourly (§ Holder status). _Rationale:_ a second object
  that only the holder writes cannot conflict with the operator's edits, and
  a change threshold keeps the relay traffic proportional to change.
  _Revised in part by Q87:_ one status object per non-reusable credential.
- **Q71. Concurrent entry edits merge per field group, under a sealed
  revision.** (§ Edits from several devices.) _Rationale:_ last-writer-wins
  loses a retire against a concurrent alias edit; a deterministic merge does
  not, and the sealed revision makes rollback by the relay impossible.
- **Q72. A handover moves the entry in two steps with journals on both ends.**
  (§ Handover.) _Rationale:_ the existing handover already keeps one holder;
  the journals make each crash point resumable, and refusing to remove a
  retired copy while a handover is pending keeps a recoverable copy.
- **Q73. Retire and remove from any device; the holder applies them at its next
  sync.** `retire` is new (§ Retire and remove). _Rationale:_ the operator
  asked for both states to be observable; `remove` already means "gone
  everywhere". _Revised in part by Q89, Q85:_ both levels (account,
  credential); `add` of an active account's name mints a credential in it.
- **Q74. The separate registry is gone; the custodian stays a store of its
  own under the proxy's user.** (§ The separate proxy store.) _Rationale:_
  Q49 removed the enrollment reason for it, but Q62's user boundary is the
  reason that remains, and held refresh tokens need it as much as the CA key.
- **Q75. The custodian syncs unattended; the proxy never opens the vault.**
  The passphrase is a systemd encrypted credential (§ The custodian syncs
  unattended), as Open Question 4 resolved. _Rationale:_ the retire of Q73 and
  the handover intake must not wait for an operator, and the UMK stays out of
  the network-facing process; the cost is that the vault's key is within
  reach of the proxy's user and root on the proxy host.
- **Q76. Mismatches between the view and the secrets.** (§ When the vault and
  the secrets disagree.) _Rationale:_ every case either serves from a single
  holder or stops serving, and none deletes a secret the operator did not ask
  to delete.
- **Q77. Adoption is `push --include-rotating` on the custodian, with
  `--account`.** (§ Adoption.) _Rationale:_ it is the existing request to give
  a rotating login to the custodian; on the custodian it can only mean taking
  it in place, so no new subcommand is needed. The interface is implemented
  with today's holder record (Q80); the records it and FC8's hand edits wrote
  are what this design's first custodian sync upgrades.
- **Q78. Holder tombstones are held entries; inert copies are listed as
  unclaimed.** (§ Holder tombstones and inert copies.) _Rationale:_ keeping the
  format means no relay object has to be rewritten for older releases to stay
  safe.
- **Q79. `list` and `status` show every account with holder, state, plan,
  limits and secret location.** (§ CLI presentation.) _Rationale:_ these are
  the commands the operator already uses; the JSON only gains fields.
  _Revised in part by Q90:_ each account lists its credentials.

## Open Questions

Raised for the operator with the design. All seven are **resolved** (the
operator's approval of 2026-10-26, commit `bd53ba150`), each with its
recommended option, which the design above assumed. The options are kept
for the record.

1. **How is "retired" reached?** _Resolved 2026-10-26: Option A_, a new
   `ah credentials retire`.
   - Option A (recommended, assumed): a new `ah credentials retire`; `remove`
     keeps deleting the account everywhere.
   - Option B: no new command. `remove` is the only action, and "retired" is
     only the state of a local copy after a handover, as today.
2. **The Free-plan Codex login.** _Resolved 2026-10-26: Option A_, listed
   and not served.
   - Option A (recommended): keep it listed, held by the custodian and not
     served (`serves = "device"`), until the operator decides to serve it.
   - Option B: adopt it for serving; account selection then counts its small
     limits like any other account.
3. **Should a shareable login be kept on one holder by choice?** The proxy
   host's agy login is shareable (Google refresh tokens do not rotate), so the
   sync policy puts its secret on every device once it is pushed.
   _Resolved 2026-10-26: Option A_, the agy login syncs like other Google
   logins.
   - Option A (recommended): no change; it syncs like other Google logins.
   - Option B: let the operator mark an account single-holder
     (`serves = "llm-proxy"` with no secret in the vault) even when its kind
     would sync.
4. **Should the custodian unlock the vault unattended, and how?** Any
   unattended option puts the whole vault within reach of the proxy's user
   and of root on the proxy host
   (§ The custodian syncs unattended, "What unattended unlock costs").
   _Resolved 2026-10-26: Option A_, the passphrase as a systemd encrypted
   credential.
   - Option A (recommended): the passphrase as a systemd encrypted credential,
     a new step in the unlock order.
   - Option B: the `tpm` unlock backend only; hosts without a TPM2 or a build
     without it sync by hand.
   - Option C: no unattended sync; the operator runs `ah credentials sync` on
     the custodian, and retires, removals, handovers and status updates of
     held logins wait for it.
5. **Retired copies left by a handover.** _Resolved 2026-10-26: Option A_,
   kept until removed.
   - Option A (recommended): kept until `ah credentials remove`, as Q19
     decided, and protected while the handover is pending.
   - Option B: deleted automatically once the new holder's entry shows `held`.
6. **May a workstation claim a login with a sealed copy from before Q59 for
   itself while a custodian exists?** Today a plain `push` hands such a login
   to the custodian (Q60), and this design keeps that. _Resolved
   2026-10-26: Option A_, no claim while a custodian exists.
   - Option A (recommended): no; the custodian gets it, as today.
   - Option B: `push --account` on a workstation claims it as a device-held
     login even when a custodian exists.
7. **Cancelling a handover the target never takes** (the custodian was
   replaced before it pulled). Neither the current design nor this one defines
   it; the login stays in the handover object and the retired copy.
   _Resolved 2026-10-26: Option A_, it stays undefined.
   - Option A (recommended): leave it undefined until it happens; the retired
     copy can be moved back by hand.
   - Option B: define `push --account <ACCOUNT>` on the handing device, while
     the entry is still pending, as the cancellation.

## Verification

> **Revised by Q81-Q92**: these tests run per credential, and
> [Vault-Account-Credentials-Migration.md § Verification](Vault-Account-Credentials-Migration.md#verification)
> adds the tests of the two-level model; its migration test replaces test 6.

Each test runs the real `ah` and `llm-api-proxy` binaries against a real
`ah-rest-server` relay on loopback, with the simulated token endpoints of
[Held logins § Verification](Remote-LLM-Proxy-Held-Logins.md#verification)
(justified there: a real provider cannot be driven to reuse detection). Three
stores play a custodian (with `serve-remote`), workstation A and
workstation B.

1. **VAR-AREQ1 end to end.** The custodian holds two Codex logins (one by
   `add`, one by adoption), A holds a grok login (`serves = "device"`), and a
   shared API key exists. On B, `list --json` and `status --json` show all
   four with holder, state, plan, limit summary and `secret_here`, and B holds
   no key file of the three single-holder logins. Every object on the relay,
   opened with the UMK, carries no refresh or access token except handover
   objects addressed to one device. `retire` of one Codex login on B: after
   the custodian's next sync the proxy refuses it, its key file is gone and A
   lists it `retired`. `remove` of the grok login on B: A's next sync deletes
   its key file. _Falsifying mutation:_ materializing nothing for a held entry
   (today's behaviour) fails the listing on B.
2. **Handover crash matrix.** A fault is injected after each step D1-D5 and
   T1-T3; after recovery, no two stores have a non-retired copy registered as
   held, and in every intermediate state a restorable copy exists (key file,
   retired file or handover object). `remove` of the retired copy is refused
   while the entry is pending and while a handover journal exists (D3).
3. **Merges and rollback.** A retire on A and an alias change on B, made from
   the same version, both survive; two concurrent claims of one login: the second
   is refused after its `409`, and, on a relay that accepts both, the merge
   keeps the earlier and the other device retires its copy; a login of another provider account under the
   same name is reported `account_name_taken` and not retired; a relay that
   serves an older entry version is refused by the revision check (a retired
   account stays retired).
4. **Holder status.** A refresh failure on the proxy reaches B's `list` within
   one sync of the custodian and one of B; limit readings below the threshold
   seal nothing until the hourly heartbeat; a status written by a former holder
   after a handover is ignored.
5. **Mismatches.** Each row of the table of Q76, by editing the stores between
   syncs.
6. **Migration.** A fixture of the current deployment (a separate custodian
   store with hand-written holder records over sealed copies from before Q59,
   an unheld Codex login, an agy login, two workstations of an older release
   that pulled the sealed copies): the steps of § Migration, run twice and
   interrupted at each step, end in the state of step 8, with no request to a
   login endpoint and exactly one refresh per adopted login.
7. **Older releases.** The previous release's `pull` of a held entry with the
   new fields retires its copies and materializes nothing, and its `push`
   uploads nothing over it; its `pull` of a retired shareable account deletes
   its copy, and its next `push` does not reseal it.
8. **CLI.** Rendering of each `list` row kind and of the CREDENTIAL column;
   the JSON fields against a schema; `retire` and `remove` without a terminal
   refuse a single-holder login of another device unless `--force`.
