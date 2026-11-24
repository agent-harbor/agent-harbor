<!-- cspell:ignore credstatus -->

# Vault Accounts and Their Credentials: Operations

> **Status:** ☐ Approved 2026-10-27 (approved by the operator's instruction to implement VAR-AREQ1 and VAR-AREQ2). Implemented (phase 2,
> 2026-10-27): Q85 except the daemon's unattended trigger (the configuration
> and the decision are implemented), Q89, and the CLI additions of Q90.
> Implemented (phase 3, 2026-10-27): Q86 (see
> [§ Implementation (phase 3)](#implementation-phase-3), which also lists what
> is not done), re-authentication recording the new family, and the
> credential selector of `reauth` and `verify`.
> Part of [Vault-Account-Credentials.md](Vault-Account-Credentials.md), whose
> terms and objects it uses: minting a credential in an existing account
> (Q85), selection and limits per account (Q86), retire and remove at both
> levels (Q89) and the CLI (Q90). The CLI syntax is in
> [CLI/credentials.md](CLI/credentials.md).

## Minting a credential in an existing account (Q85)

Serves: VAR-AREQ2, CRED-AREQ3, CRED-AREQ4, CRED-AREQ6.

A device needs a credential of an account when an agent or client there must
hold a credential file of it (a local-mode launch, or the custodian serving
it) and no credential of the account is on the device. It gets one in one of
four ways, each a new sign-in that starts a new token family.

1. **The operator signs in on the device through Agent Harbor**, with the
   command that adds a login today, naming the existing account:
   `ah credentials add codex work-a` (runs the agent's own login, `codex
login`, in an isolated home), `ah credentials mint --provider codex
--account work-a`, or `ah credentials login --provider codex --account
work-a` (the M2 adapter). Today these refuse an account name the
   registry or the vault already has; under this design they mint a
   credential in it.
2. **The device-code flow**, for a device without a browser (the proxy host
   above all): `ah credentials mint --provider codex --account work-a
--device-code` prints a verification URL and a user code; the operator
   signs in and confirms the code on any device with a browser, and the
   token is issued to this device. It is the variant
   [Credential-Minting-and-Sync.md § ChatGPT Sign-In](Credential-Minting-and-Sync.md#chatgpt-sign-in-codex-opencode-and-amp-compared)
   (item 3) recommends: Codex's `deviceauth` endpoints, as
   `codex login --device-auth` calls them. Another provider, or a Codex
   answer that the flow is not enabled (a `404` from
   `deviceauth/usercode`), is refused (`device_code_unavailable`), naming
   the browser flow.
3. **An unattended login** through
   [Credential-Automation.md § Unattended Authentication](Credential-Automation.md#unattended-authentication-factors-and-the-autonomy-dial),
   only when the account's autonomy level is `StoredFactors` or higher and
   the factors it needs are enrolled. `ah credentials login --account work-a`
   then completes without a person. The daemon starts one on its own only
   for an account listed in `[credentials.minting] on-demand-accounts` of
   this device's user configuration (default empty), when a local launch
   names that account and the device has no credential of it. Otherwise
   the launch is refused with `credential_held_elsewhere` as today, now
   naming the commands above, and under `HumanAlways` the daemon raises a
   `LoginRequest` ([Interactive-Login-Requests.md](Interactive-Login-Requests.md)).
   Auto selection never mints: it chooses among accounts with a credential
   on the device.
4. **The operator signed in with the agent itself on the device** (ran
   `codex login` there, outside Agent Harbor) and then runs
   `ah credentials import codex work-a`. The login is attached as below,
   and, because Agent Harbor did not see the sign-in, only after the copy
   check (step 2 below) and the operator's confirmation on a terminal that the
   login was signed in on this device
   ([Q84](Vault-Account-Credentials.md#several-credentials-one-holder-each-q84)).
   Without a terminal it is refused (`import_into_existing_account`) and
   the message names path 1. The import then retires the agent's own copy,
   as every import of a rotating login does, so the agent's native home and
   Agent Harbor never refresh one family twice.

**Attaching the new credential**, the same for all four, before anything is
stored:

1. Read the identity from the new token's claims and compare it with the
   account's (Q82). Unequal: refused (`account_identity_mismatch`), nothing
   stored, and the report says the login belongs to another account and
   can be added under another name. Unknown on either side: the operator's
   assertion is required (a terminal prompt; `--same-account` without one;
   refused otherwise). An unattended login never asserts: an account whose
   identity is unknown cannot be minted in unattended.
2. Refuse a token whose refresh-token hash is recorded in the account
   (`refresh_token_shared`, Q84).
3. Under the credential-file lock: write the key file
   (`keys/<name>/<agent>.<id>.json`, mode `0600`) and the credential's local
   table with its holder record naming this device (`serves = "device"`;
   `llm-proxy` on the custodian).
4. Seal the credential entry (a new id, so no other device can have written
   it) and its first status object, and recompute the account entry's
   derived fields. A locked vault records them as pending entries (Q67),
   and `list` says `not yet in the vault` until the next unlocked sync.

A crash before step 3 stores nothing; after it, the next sync publishes the
entry (the "no credential entry for this login" row of Q76, per
credential). The new credential never touches another credential's files or
tokens.

**Re-authentication** (`ah credentials reauth`) of a credential on its
holder replaces that credential's secret in place: same id and label, a new
`family_sha256` and `minted_at`, the identity checked as in step 1. It is
how a `needs_login` or `reuse_detected` credential comes back. ✓ Implemented
(phase 3): `reauth`, and a `mint` of the credential held here, record the
new family at the next publish; `reauth` and `verify` take the credential
selector and refuse a credential held by another device, naming it.

## Selection and limits per account (Q86)

Serves: VAR-AREQ1, VAR-AREQ2, RLP-AREQ1, RAR-AREQ4.

A provider counts usage per account, so everything that reasons about usage
works on the account, whichever credential carried the request:

- **Observations are keyed by account.** Every observation of the
  account-limits store is already keyed `<agent>:<name>`
  ([Account-Limits-Dashboard.md § Terminology](Account-Limits-Dashboard.md#terminology))
  and carries the observing device; a request made with any credential of
  the account is recorded under the account. The server's merge (AL16,
  AL17) already combines readings from several devices per window.
- **A limit on any credential limits the account.** A `429` or a limited
  window seen through one credential marks the account limited on that
  device at once, and on every other device when the merged state reaches
  it. Another credential of the same account is never an alternate: the
  runtime switch and the wait-out of
  [Remote-LLM-Proxy-Account-Selection.md § Runtime switching and wait-out](Remote-LLM-Proxy-Account-Selection.md#runtime-switching-and-wait-out)
  (Q37) choose another account or wait for the account's reset.
- **The custodian's proxy learns other devices' readings.** The proxy keeps
  its in-memory limit book (Q38) and never opens the vault (Q75). The
  custodian's unattended sync (every 5 minutes, Q75) also pulls the merged
  windows and `load` reports of the accounts it serves from the
  account-limits sync server, with the store's own account-limits client
  key (AL16), and writes `account-limits-view.json` in the store: one
  writer, mode `0600`, replaced atomically, no secret, with the
  `written_at` of the pull. The proxy reads it at each selection:
  - a window it shows limited with a future reset excludes the account as
    the book's own reading does; for a window both have, the later
    `observed_at` wins. A reset time is a fact about the provider, so such
    a window is honoured however old the file is, until the reset passes;
  - its `load` reports are used only while the file is fresh: a file whose
    `written_at` is more than 15 minutes old (three missed syncs), or no
    file, contributes no load, and `ah servers proxy status` reports
    `limit_view_stale` or `limit_view_missing`. The proxy then selects on
    its own book and its own load, as it does today.

  A store without an account-limits client key writes no view, and the
  status says so. A workstation's daemon already receives the merged state
  (AL16).

- **Load counts every device.** The per-account cap
  (`max-concurrent-per-account`) and the live load of selection step 4
  ([Remote-LLM-Proxy-Account-Selection.md § Which account a session gets](Remote-LLM-Proxy-Account-Selection.md#which-account-a-session-gets))
  count the sessions using the account on every device. Each device
  reports, per account, the number of its **own** live sessions: a
  workstation's daemon those launched in local mode with a credential on
  that device, the proxy its open capture sessions (with its service
  token, as AL17 reports its windows). A remote-mode session is counted by
  the proxy only, never by the device that launched it, so no session is
  counted twice. The report is an account-limits observation of the new
  kind `load` (`device`, `account_id`, `sessions`, `reported_at`), sent
  when the count changes (at most once a minute) and every 10 minutes
  while it is not zero. A reader takes, per other device, its latest
  report, counts a report older than 30 minutes as zero (an offline device
  or one that stopped reporting), ignores its own device's reports in
  favour of its live count, and adds the rest to its own count. Load
  still never refuses (load fallback), so a stale or missing report can
  only make a cap looser or tighter for a while, never strand a session.
- **Affinity is to the account.** The proxy's affinity record and the
  device's `associated_account` hint (Q34) name the account; the proxy
  presents its active credential of it, and a failover to another of its
  credentials of the same account (`needs_login`) keeps the binding.
- **A proxy custodian and a workstation using one account at once** each
  refresh their own credential and write only their own records: the
  workstation its credential's status object and its observations, the
  custodian its credential's status object and the proxy's observations.
  The account entry is written by neither for usage. Both read the merged
  limits, so a limit hit by either stops new work on the account on both,
  within one account-limits sync round of each.
- **Selection configuration** (`default-accounts`, the policy's
  `preferred-accounts`, `allowed-accounts`) names accounts, as today; it
  applies to all of an account's credentials and through the alias of a
  merged account (Q82 rule 5).

### Implementation (phase 3)

✓ 2026-10-27; interpretations recorded for review:

- **The `load` report** is a window row of the account-limits store: kind
  `other`, scope `load/<reporter>` (one row per reporter under the merge
  rule's one latest row per window), unit `sessions`, `used` the count,
  status `ok`, no reset (`ah_account_limits::load`). It travels through the
  existing synchronization (AL15-AL17) unchanged, as AL27's banked-reset row
  does, so a server or device of an earlier build stores and serves it; the
  list route, the CLI and selection leave it out of the account's windows.
  Its source is the reporter's (`proxy_header` for the proxy); its scope,
  not its source, makes it a load report. The proxy reports as the reporter
  `proxy` (one proxy per deployment; the server stores its rows under
  `proxy:<registration id>`), checks every minute, and sends on a change at
  most once a minute and every 10 minutes while not zero.
- **The limit view** `account-limits-view.json` (format
  `ah-account-limits-view/v1`): `written_at`, `windows[]` (`account_id`,
  `window_kind`, `scope`, `status`, `used_percent`, `reset_at_ms`,
  `observed_at_ms`, `device_id`) and `load[]` (`account_id`, `reporter`,
  `device_id`, `sessions`, `reported_at_ms`), for the accounts the store
  lists, by every name the store serves them under (an alias, or the old name
  of a merged account). The custodian's sync pulls every latest row (`GET
/api/v1/account-limits/sync/windows`) from the server its user
  configuration names in `credentials.account-limits.sync-server`, with that
  catalog entry's key. A server that cannot be reached does not fail the
  vault's sync; the view keeps its last `written_at`.
- **The proxy** reads the view at each selection, in the runtime switch's
  alternates (the same selection) and in the wait-out's earliest release: a
  limited window with a future reset holds the account (unless its own book
  has a later reading of the window that does not), and a fresh view's load
  reports of other reporters count toward the cap and the live load; its own
  (`proxy`) reports are left out. Its registration reports the view's state
  (`fresh`, `stale`, `missing`), which `ah servers proxy status` prints with
  `limit_view_stale` or `limit_view_missing`.
- **A workstation's launch** adds the other reporters' current load from
  its store (the AL16 sync keeps the proxy's rows there) to its live counts.
- **Not done:** a workstation's daemon does not report its own local-mode
  sessions yet. The session registry records the account of a remote-mode
  launch as the session's account too (RAR-AREQ6), so its counts cannot
  tell a local-mode session from a remote-mode one, which the proxy counts;
  reporting them needs that distinction recorded first. Until then the
  proxy's cap counts its own sessions and the workstations' counts include
  the proxy's.

## Retire and remove at both levels (Q89)

Serves: VAR-AREQ1.

A **credential selector** is `<agent>:<name>/<credential>`, where
`<credential>` is the credential's label or id; `<name>/<credential>` names
it under every agent that has such an account and credential. `/` cannot
occur in an account name (it names a directory), so the selector is
unambiguous. An account selector is unchanged (`<agent>:<name>`, a name or
an alias).

| Command                         | Effect                                                                                                                                                                                                                                                                                                                  |
| ------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `retire <account>`              | The account entry's `state = "retired"` (Q73). Every credential of it is then retired (account state dominates, Q88): each holder deletes its key files and journals at its next sync, reusable secrets are dropped from the account and credential entries. The account and its credentials stay listed.               |
| `retire <account>/<credential>` | The credential entry's `state = "retired"`. Its holder deletes its secret at its next sync; a reusable one's secret is dropped from its entry (if it was the primary, the account entry no longer carries a secret, and another reusable credential becomes primary, the oldest first). The account stays active.       |
| `remove <account>`              | Deletion tombstones over the account entry and every credential entry and status object of it (Q73); holders delete their secrets at their next sync.                                                                                                                                                                   |
| `remove <account>/<credential>` | A deletion tombstone over that credential entry and its status object; its holder deletes its secret at its next sync. The account stays. On a device holding a **retired copy** of that credential (a handover leftover), the copy is deleted first and the credential is not removed in the same run, as Q73 decided. |

- **Confirmation**, as in Q73: a command that destroys a non-reusable
  credential held by another device asks on a terminal, naming each holder,
  and without a terminal refuses unless `--force`.
- **An account without an active credential** stays listed (`active, no
credential`); the next credential is minted into it (Q85). A retired
  credential never becomes active again; a retired account comes back only
  through a new generation (`add`, Q73).
- **Retired copies** left by a handover are kept until removed (Open
  Question 5, resolved: Option A).

## CLI presentation (Q90)

Serves: VAR-AREQ1, VAR-AREQ2.

**`ah credentials list`** shows one line per account and one indented line
per credential: label, kind, holder, whether the proxy serves it, state and
whether its secret is here. Invented example, on a workstation:

```text
codex
  work-a   active   plus  5h 12% · weekly 40%
     proxy-host     non-reusable   held by proxy-host, served by the LLM proxy · ok         secret: not here
     laptop         non-reusable   held here · ok                                            secret: here
  free     active   free  -
     proxy-host     non-reusable   held by proxy-host, not served · ok                      secret: not here
  old      retired  2026-10-26
     proxy-host     non-reusable   retired                                                   secret: none
claude
  team     active   max   5h 30%
     setup-token    reusable       every device                                              secret: here
     desk           non-reusable   held by desk · needs login (reuse detected)              secret: not here
```

**`ah credentials list --json`**: each account keeps `name`, `agent`,
`aliases`, `encrypted`, `status`, `created`, `last_used`, and gains
`state`, `identity` (`claims`, `asserted` or `unknown`; never the hash),
`plan`, `limits` (Q79's object), `in_vault`, `identity_shared_with` (the
other accounts of the agent found to share its identity, Q82 rule 5; empty
normally) and `credentials`:

```json
{
  "credentials": [
    {
      "id": "c-3f9a1c2b7d10",
      "label": "proxy-host",
      "kind": "non-reusable",
      "credential_kind": "rotating-token",
      "state": "active",
      "minted_at": "<RFC 3339>",
      "minted_by": "migration",
      "holder": {
        "device": "<id>",
        "device_name": "<name>",
        "this_device": false,
        "serves": "llm-proxy",
        "custody": "held",
        "since": "<RFC 3339>",
        "handover_from": null
      },
      "holder_state": { "state": "ok", "since": "<RFC 3339>", "reported_at": "<RFC 3339>" },
      "secret_here": false,
      "active_here": false,
      "local_copy": null,
      "in_vault": true,
      "pool_member": true
    }
  ]
}
```

`holder` and `holder_state` are `null` for a reusable credential;
`active_here` marks the credential this device would use (§ Local registry
of the model); `local_copy` is `null` or `retired`; `conflict` (✓ added in
phase 1, 2026-10-27) is `null`, `account_identity_mismatch` or
`concurrent_creation` ([Vault-Account-Credentials.md § Merging concurrent
edits](Vault-Account-Credentials.md#merging-concurrent-edits-q88)), shown in
text as `conflict: <code>`. `pool_member` (✓ added with VAR-AREQ3,
milestone M27.1, 2026-11-19) marks a member of the account's pool: a
non-reusable credential, active and recorded in the vault; a reusable
credential never is ([Vault-Account-Credentials.md § Pooled credentials,
admission and central assignment](Vault-Account-Credentials.md#pooled-credentials-admission-and-central-assignment-var-areq3),
Q124, Q126). It is in both `list --json` and the `status --json` array, so
`status` lists each member with its holder and state and never a token.
Nothing in the vault marks the custodian, so
`list` names a credential `held by <device>, not served` when its holder is
the custodian as this device knows it: a holder of a credential the proxy
serves, or this device when its store is the proxy's. The approved Q79
account-level `holder`, `holder_state`, `secret_here` and `distribution`
are not emitted (Q79 is not implemented, so no consumer reads them).

**`ah credentials status`** keeps one row per account, with the windows of
the account; its CREDENTIAL column summarizes the credentials
(`2 credentials · 1 here · ok`, or the worst state first:
`desk: needs login`). The single-account view lists the credentials as
`list` does. The JSON (the REST list shape) gains the same `credentials`
array per account instead of Q79's `custody` object. ✓ Implemented under
the name `vault_credentials` (2026-10-27): in the REST list shape
`credentials` already holds the per-device credential facts of the
account-limits store
([Account-Limits-Dashboard.md § REST API](Account-Limits-Dashboard.md#rest-api)),
so the array of this design could not take that name there; `list --json`
names it `credentials`, as specified.

**Command-line additions**, each because no existing one expresses it:

- the credential selector `<agent>:<name>/<credential>` for `retire`,
  `remove`, `reauth`, `verify`, and `--account` of `push` and `sync`
  (hand over or claim one credential);
- `--device-code` on `mint`, for `--provider codex` (a sign-in on a device
  without a browser);
- `--same-account` on `add`, `mint`, `login` and `merge` (the identity
  assertion without a terminal, Q82 rule 3);
- `ah credentials merge <ACCOUNT> --into <ACCOUNT> [--same-account]
[--json]`, the operator's merge of two accounts of one identity (Q82
  rule 5). The command is the confirmation, so it does not prompt again
  unless an identity is not from claims. `list` and `status` name it next
  to every account with `identity_shared_with`;
- `[credentials.minting] on-demand-accounts`, the opt-in for unattended
  minting by the daemon.

`import` gains no flag: into an existing account it asks for the
confirmation of
[Q84](Vault-Account-Credentials.md#several-credentials-one-holder-each-q84)
on a terminal and is refused without one.

`retire` is the approved new command of Q73 (Open Question 1, resolved:
Option A).

## Decisions

Indexed in [Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions)
and summarized in
[Vault-Account-Credentials.md § Decisions](Vault-Account-Credentials.md#decisions).

- **Q85.** _Rationale:_ every new device's credential must be a new token
  family, so the only sources are the provider's own sign-in flows; the
  device-code flow is the one that works where there is no browser, and
  unattended minting is opt-in per account because every mint is a
  sign-in event the provider sees and adds a token family to keep. A
  sign-in the operator made with the agent itself is accepted on the
  operator's word, because only the operator saw it happen.
- **Q86.** _Rationale:_ the provider's limit is the account's, so a
  per-credential view would let two devices each spend what they believe
  is a full allowance; telemetry travels on the account-limits sync, which
  already merges devices, rather than in the vault, which carries
  identity and custody.
- **Q89.** _Rationale:_ retiring one device's sign-in (a lost laptop) must
  not stop the account on the others; retiring the account must stop all.
- **Q90.** _Rationale:_ the operator manages accounts and needs to see
  which devices can use each; the JSON is additive except for Q79's
  never-shipped fields. `merge` is the one new command: no existing one
  joins two accounts, and the join must be the operator's decision (Q82).
