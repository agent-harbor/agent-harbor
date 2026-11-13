# Remote LLM Proxy: Custody of Held Logins

> Part of the [Remote LLM Proxy](Remote-LLM-Proxy.md) specification: how a rotating login reaches the proxy host, what
> happens to its other copies, and how sync treats a held login. The holder
> record and the refresh are in [Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md).
>
> ☐ **Approved amendment** (2026-10-26, not yet implemented):
> [Vault-Account-Registry.md](Vault-Account-Registry.md) (VAR-AREQ1, decisions
> Q67-Q79) turns the holder tombstone into a held entry that every device
> lists, lets any device hold a login, moves the entry with the handover under
> journals, lets any device retire or remove a held login, and defines adoption
> on the custodian (implemented as Q80). ☐ Its revision, approved 2026-10-27,
> [Vault-Account-Credentials.md](Vault-Account-Credentials.md) (VAR-AREQ2,
> Q81-Q92) makes custody a property of each **credential** minted in an
> account: one account can have a credential on the custodian and others on
> workstations, each with its own holder and token family. This document
> describes the current code until those are implemented.

## How a login reaches the proxy host

There is no custody subcommand (Q18). A login is taken into custody by the
commands that already put a login into a credential store, `ah credentials
add`, `import` and `pull`, and it is moved from a device by `ah credentials
push`. What decides is the store the login lands in.

**The proxy's credential store.** `serve-remote` serves the registry its
`--credentials-config` / `--credentials-dir` name. At start, when that
directory belongs to an enrolled vault device (`vault/this-device.json`), it
records the fact in the store: `llm-proxy-store.json` (mode `0600`),

```json
{ "format": "ah-llm-proxy-store/v1", "vault_device": "<this device id>", "since": "<RFC 3339>" }
```

A store whose marker names this host's own vault device is a **proxy
store**. The proxy host therefore has to be an enrolled device of the vault;
a host that holds the vault only as a copied `vault/umk.json` becomes one
with `ah credentials device enroll`
([§ The proxy host's vault device](#the-proxy-hosts-vault-device), Q49). The marker is the one addition this design makes, and the smallest
one that works: no existing configuration on the `ah` side says that a
credential store serves a proxy (`serve-remote` is configured by its own
flags only), and asking the server from every `add` and `import` would put a
network round trip and a server session into commands that work offline
today. The proxy writes the marker itself, so no operator step is needed.
An operator who stops using a host as the proxy deletes the file; a marker
that names another device (a copied credentials directory) is ignored.

The proxy also reports its store in its registration with the server
(§ Sync of held logins): `vault_device`, and `vault_fingerprint`, the
SHA-256 of the vault's identity Ed25519 public key (`vault/umk.json`), which
every device of one vault shares and no other vault has. That is how a
device learns where to hand a login over. It needs no new configuration on
the device either: `push` already resolves the server (`--server`, else the
server `ah login` resolves).

- **A fresh login on the proxy host (recommended).** `ah credentials add
codex work` on the proxy host. The login exists nowhere else. Because the
  store is a proxy store and the login is a Codex ChatGPT or Grok OIDC
  login, `add` takes custody (below) instead of sealing the login for sync.
- **A login already on the proxy host.** `ah credentials import codex work`
  (from `$CODEX_HOME/auth.json` or `~/.codex/auth.json`; Grok from
  `$GROK_HOME/auth.json` or `~/.grok/auth.json`) on the proxy host. The
  native file is the other copy; `import` retires it (§ Retiring the other
  copies) before custody is committed, which needs the operator's
  confirmation on a terminal.
- **A login on another device.** On that device: `ah credentials push
--include-rotating` (after `ah credentials import` if the login is only in
  the agent's own files). When the server's proxy registration names a proxy
  store of this device's vault (`vault_fingerprint` equals this vault's and
  `vault_device` is another device in this vault's device roster), `push`
  hands each Codex ChatGPT and Grok OIDC login it would seal over to that
  store instead of sealing it under the UMK. A login that already has a
  sealed copy for every device (sealed by `add` or `mint` before Q59, or by
  an older release) is handed over by a plain `push` too, because the
  handover is the one way that copy stops being readable by every device. A login that was never
  opted in is skipped as today, with a note that `--include-rotating` hands
  it over. With no such registration, `--include-rotating` refuses the
  login instead of sealing it for every device (§ Sync of held logins, Q50).
  The device's roster must list the proxy host's device
  ([§ The proxy host's vault device](#the-proxy-hosts-vault-device)). For
  each login it hands over, `push`
  1. refuses while an Agent Harbor session that uses the account is running
     on the device (the daemon's session registry counts it live; the agent
     holds the token in memory and could refresh it);
  2. retires every copy on the device (§ Retiring the other copies); when a
     native copy is not confirmed, `push` changes nothing, uploads nothing
     and exits non-zero;
  3. seals the login as a **handover object**: the existing
     `ah-registry-credential/v1` envelope with `handover_to: <DEVICE_ID>`
     is sealed under the UMK like any registry object, and that sealed
     object is sealed again under a fresh data key wrapped only to the
     target device's X25519 public key from the vault's device roster
     (`ah_vault_crypto::wrap::wrap_to_recipient`, the wrapping enrollment
     uses for the UMK). Opening it takes both the target device's private
     key and the UMK, so no other enrolled device can open it, and only a
     device of this vault can have written it: the relay, which knows the
     target's public key, cannot plant one;
  4. replaces the account's own vault object with a tombstone naming the
     target device (§ Sync of held logins), so the push uploads no copy
     sealed under the UMK;
  5. uploads both through the blind relay (`PUT
/api/v1/vault/objects/{id}`). The handover object has its own id,
     `handover_<DEVICE_ID>_<account object id>`, never the account's, so
     another device's `push` of a stale copy cannot overwrite it. When the
     upload fails, `push` exits non-zero; both objects stay in the local
     vault and the next `push` uploads them.

  Then on the proxy host: `ah credentials pull`. A handover object
  addressed to this device is opened and taken into custody; `pull` then
  replaces both the handover object and the account's object with
  tombstones and uploads the two at once, so the relay keeps no ciphertext
  of the token. A handover of an account this host already holds is never
  taken: no device can hand over a held account (its `push` is refused),
  so it is a stale object the relay served again (versions are not
  authenticated), and storing its spent token would trip reuse detection
  at the provider. `pull` replaces it with a tombstone, reports it and
  leaves the held login unchanged.

- **Moving custody to another proxy host.** Start `serve-remote` on the new
  host with its own store; its registration then names the new store. On the
  current holder, `ah credentials push --include-rotating` hands each held
  login over exactly as above, after taking the credential-file lock (so no
  refresh is in flight) and recovering any journal; the held copy is
  retired and the running proxy stops serving it. `ah credentials pull` on
  the new host takes custody.

- **A login already in the proxy's store without custody.** A login stored
  there before the store was marked (or before Q59) is an ordinary account,
  often with a copy sealed for every device. `ah credentials push
--include-rotating [--account <AGENT>:<NAME>]...` on the proxy host adopts
  it in place ([§ Adopting a login already in the proxy's store](#adopting-a-login-already-in-the-proxys-store),
  Q80).

**Taking custody** (`add`, `import` and `pull` on a proxy store, every path)
runs in this order:

1. Only Codex ChatGPT and Grok OIDC logins are held. Any other login is
   stored as today. An encrypted account is refused: `add` and `import`
   of `codex` or `grok` with `--encrypted` on a proxy store fail before
   anything is acquired or stored, naming the reason (the proxy cannot open
   an encrypted entry), and a handover arrives decrypted and is stored in
   plaintext. `ah credentials encrypt` refuses a held account.
2. Retire the other local copies (the native files and AH-managed agent
   homes holding the same refresh token; the registry key file is the held
   copy and stays).
3. Write the key file and the holder record under the credential-file lock,
   and drop any refresh journal of an earlier login under that name.
4. Replace the account's vault object with a tombstone. `pull` uploads it at
   once; after `add` and `import` the next `push` does.
5. The running proxy reads the registry per connection, so it serves the
   login from its next connection and pushes the new `held_accounts`.
6. Perform one refresh through the journal, so a dead login fails here with
   the diagnostic of [§ Failure behaviour of held logins](Remote-LLM-Proxy-Held-Logins.md#failure-behaviour-of-held-logins) rather than at the first launch.
   The refresh uses the endpoints the agents themselves use, overridable
   only as the agents' own are (`CODEX_REFRESH_TOKEN_URL_OVERRIDE`;
   `GROK_OIDC_ISSUER`, else `GROK_OAUTH2_ISSUER`; an extra root CA from
   `CODEX_CA_CERTIFICATE`, else `SSL_CERT_FILE`, as Codex reads them). A rejection leaves the
   account held with the recorded failure (the command exits non-zero; `ah
credentials reauth` fixes it); a transient failure is a warning.

**Removing a held login** (`ah credentials remove` on the proxy host)
deletes the key file, the journal and the entry, and leaves the tombstone in
the vault. Nothing is revoked at the provider, and the tombstone keeps every
device from reviving a retired copy of the removed login; a later login
under the same name replaces it. The proxy stops serving the account on its
next connection and pushes `held_accounts` without it.

## Adopting a login already in the proxy's store

A rotating login can be in the proxy's store without custody: it was added
before `serve-remote` marked the store, or before Q59, so `add` stored it as
an ordinary account and sealed a copy for every device, which an older
release may have uploaded. `add`, `import` and `pull` take custody only of a
login they store, and since Q60 `push` and `sync` withhold that copy, so
nothing took custody of such a login and nothing serves it (the FC8
deployment's three Codex logins, held meanwhile through holder records
written by hand). **Adoption** takes custody of it in place (Q80).

- **Interface.** `ah credentials push --include-rotating` run on the proxy
  store. On a device, `--include-rotating` hands a rotating login over to the
  custodian; on the custodian the handover target is this device, so the
  same request takes custody in place. `--account <ACCOUNT>` (repeatable,
  `push` and `sync`; `<agent>:<name>`, or `<name>` for every agent) limits
  the run to the named accounts, so the operator can adopt some logins of
  the store and leave others; a value that names no account fails the
  command before anything changes. This is the interface the proposed Q77 of
  [Vault-Account-Registry.md](Vault-Account-Registry.md#adoption-q77)
  chose; what it writes is today's holder record and holder tombstone.
- **Candidates.** Every selected account of the store with no holder record
  that is a single-holder login (`is_single_holder_login`) of a shape the
  proxy can hold (Codex ChatGPT, Grok OIDC, Amp OAuth, Claude Code's
  claude.ai login). A single-holder login the proxy cannot hold is refused by
  the push as before (`rotating_login_has_no_custodian`).
- **Checks that no other copy is known, before anything changes.** Each
  refusal leaves the account, its key file, its vault object and the relay
  as they were, is reported with its code, and, as every policy refusal, does
  not make the push exit non-zero:
  - `account_in_use`: an Agent Harbor session on this host uses the account;
  - `encrypted_account`: the account is encrypted at rest (unchanged rule);
  - `credential_held_elsewhere`: the server's proxy registration
    (`held_accounts`, within this vault) names another holder device, or the
    vault object is a holder tombstone naming another device;
    `proxy_registration_unreadable` when the registration cannot be read
    (no registration at all is no holder);
  - `handover_pending`: a handover object of the account is on the relay in
    a version this store has not pulled, or in the local vault and not yet a
    tombstone (`ah credentials pull` takes one addressed here);
  - `vault_not_pulled`: the relay has a newer version of the account object
    than this store; the decision would rest on a stale view;
  - `team_shared_copy`: the vault object is a team-shared copy (Q61), which
    every team member can open;
  - `removed_on_another_device`: the object is a deletion tombstone newer
    than the local account;
  - `vault_object_unreadable`: the object cannot be opened with this vault.
- **What it cannot check, it asks.** When the vault object is a copy sealed
  for every device, a device that pulled it before Q60 may still hold a live
  copy that no check can see. The command says so on the terminal, names
  `ah credentials pull` on the other devices (which retires their copies once
  the tombstone exists) and asks per account. Without a terminal the account
  is refused (`adoption_not_confirmed`), declined it is refused
  (`adoption_declined`); nothing is changed for it. A login that was never
  sealed (no vault object) needs no confirmation. Copies in the agent's own
  native files on this host are retired on the confirmation of § Retiring
  the other copies (Q19); without a terminal the command stops before any
  change, as `import` does.
- **Then, in this order:** retire the other copies on this host (Q19); write
  the holder record under the account's credential-file lock, reading the key
  file under that lock and never writing it
  (`ah_credentials::custody::adopt_custody`; a refresh journal is kept, and
  the next refresh recovers it); replace the vault object with the holder
  tombstone, which deletes the local sealed copy (one object per id); the
  push uploads it, and since the relay keeps only the latest version of an
  object, that removes the token's ciphertext from the relay. Other devices'
  local vault caches keep the old ciphertext until their next pull; they
  never materialize it (Q60). After the upload, one refresh through the
  journal verifies each adopted login, as when custody is taken: a rejection
  leaves it held with the recorded failure and makes the command exit
  non-zero; a transient failure is a warning.
- **Crashes.** Running the command again completes an interrupted
  adoption, and no step can lose the login, whose key file is never written:
  before the holder record nothing changed but renamed copies; after it the
  login is held, and an already held login whose vault object is still a
  sealed copy has that copy replaced by its tombstone; a tombstone sealed but
  not uploaded is uploaded by the next push. The holder record is this
  device's only, and between the steps no other device materializes the
  sealed copy (Q60), so there is never a second holder.
- **Idempotent, and records written by hand.** An account whose holder
  record names this device (written by hand, as FC8 did, by an earlier
  adoption or by any custody) is reported `already-held` and its record is
  never rewritten. The record is checked: `held_record_key_file_missing`,
  `held_record_key_file_unreadable`, `held_record_not_holdable`,
  `held_record_encrypted` and `held_record_retired` are reported as
  `problems`, never repaired, and with any of them the vault object is left
  as it is (a sealed copy may then be the one remaining copy of the login;
  a plain `push` used to replace it with a tombstone too). With none, a vault
  object that is still a sealed copy is replaced by the holder tombstone
  (`sealed_copy_replaced`, which a plain `push` of a held login also does),
  and a record without `handed_over_refresh_token_sha256` is noted
  (`refresh_token_hash_missing`: other devices' `pull` then retires their
  registry copy by name but cannot find a copy in an AH-managed agent home by
  its hash). A record naming another device on an active entry is refused
  (`holder_record_names_another_device`).
- **Report.** `push --json` adds `adoption[]`, one entry per account looked
  at: `{label, outcome, reason?, message, problems?[], notes?[], tombstone?,
verification_failure?}`, `outcome` being `adopted`, `already-held` or
  `refused`, and `reason` the refusal code. A refused account is also
  `skipped` in `registry.outcomes`, with the same reason. The text report
  prints the same under `adoption by the LLM proxy on this host:`.

## The proxy host's vault device

Custody needs the proxy host to be an **enrolled device** of the vault: the
store marker names its device id (`vault/this-device.json`), a handover is
sealed to its device key, and only a device whose roster lists it can hand a
login over (the roster entry carries the X25519 public key the handover is
wrapped to). A device learns another device's key only from an approval:
`ah credentials device approve` adds the new device to the approver's roster,
and the new device receives that roster in its grant. Rosters are not
synced otherwise.

The one supported way for a host to become a device is `ah credentials
device enroll`, approved on an enrolled device (Q49). That includes a host
whose vault came as a **copy of another device's `vault/umk.json`** (copied by
hand, or by an older setup). Such a host holds the vault key but has no
device record of its own, so `serve-remote` writes no store marker and `pull`
cannot open a handover. On it, `device enroll`:

1. says that the host holds a copy of the vault (its fingerprint) and is not
   one of its devices;
2. posts the enrollment request exactly as on a new host and waits for the
   approval (`device approve <FINGERPRINT>` on an enrolled device, typically
   the device that will hand logins over, so that its roster lists the
   proxy host);
3. accepts only a grant **of the vault the copy belongs to** (the grant's
   identity public keys equal those of the copied `umk.json`, as if
   `--vault-fingerprint` named it); a grant of another vault is refused before
   anything is written, the request is removed from the relay and the copy
   stays as it was;
4. joins: the copied `umk.json` is replaced by this device's own wrapping of
   the grant's UMK under the passphrase given now (`--passphrase`,
   `AH_VAULT_PASSPHRASE` or a prompt), and the device record and the
   grant's roster are written. The sealed objects, an existing sync ledger
   (`vault/sync-state.toml`) and the credential registry are kept; then it
   pulls as on a new host.

A host that already has a device record is refused as before (`ah
credentials unlock` opens its vault). The approval on the trusted device is
the confirmation; there is no other flag. After the enrollment the next
`serve-remote` start marks the store, and the proxy's registration names the
new device.

A separate `AH_HOME` for the proxy's store, enrolled as a device of its own
(the interim layout of the first fleet deployment), is not required, and it
remains valid: it is a proxy store of its own device like any other.

## A second custodian

_Serves: [RLP-AREQ11](Remote-LLM-Proxy.md#rlp-areq11-the-proxy-serves-and-switches-accounts-while-the-hub-is-down-and-each-proxy-holds-its-own-logins)._
☐ Proposed 2026-11-13 (HA-Q1); waits for the operator's approval. The
single-holder rule of [Remote-LLM-Proxy-Held-Logins.md § Problem](Remote-LLM-Proxy-Held-Logins.md#problem)
does not change: one refresh-token family, one holder. A fallback proxy
therefore cannot be given a copy of the primary's login, and a vault
synchronized between two hubs cannot carry one either (Q59: no rotating
login is sealed for every device; the only movement is a handover to the
single custodian). Most of a fleet's accounts are of this kind (Claude Code's
claude.ai login, Codex ChatGPT, Grok, Amp), so this is the central question of
a second proxy, and the question the plain "cache or two hubs" choice did not
cover.

**The proposal (a).** The fallback proxy holds _its own_ credential in the
same account: a second interactive login of that account, made on the
fallback's own store (`ah credentials add`, the way the primary's was), which
starts a refresh-token family of its own. Nothing is copied or replicated, so
there is no stale shadow, no promotion and no fence: a partition that leaves
both proxies alive cannot make two holders of one family. The registry is
each proxy's own file, so the account keeps one name on both proxies
(`accounts.toml` on each host), which is what lets the client's carried
account ([§ A binding the client brings](Remote-LLM-Proxy-Account-Selection.md#a-binding-the-client-brings))
resolve on the fallback. In the two-level model of
[Vault-Account-Credentials.md](Vault-Account-Credentials.md) (VAR-AREQ2,
approved, partly implemented) this is an account with two credentials, each
held by one custodian; until that lands, each store's holder record on the
account entry is the whole model (decision Q17), and the only shared object is
the vault, where neither login is ever sealed.

- **The assumption to prove first (HA-M0).** Each provider keeps concurrent
  logins of one account independent: a second login does not revoke the first,
  and both refresh for days without a reuse error. This is read from the
  providers' behaviour, not assumed; a provider that fails the check has its
  accounts served by the primary only (option (c)), listed in
  `ah servers proxy status`.
- **Limits.** The provider's limit is per account, not per login, so both
  proxies draw on it. Each sees its own traffic's headers (see the accounting
  note in the account-selection spec).
- **Registration.** The hub's registration names each proxy and the accounts
  it holds (`held_accounts`); a device's `push` refuses a held account
  against any proxy that lists it (`credential_held_by_llm_proxy`), and the
  tombstone and "retire the other copies" steps match by refresh-token hash,
  so the two families never retire each other.
- **Non-rotating logins** (API keys, static tokens, Google logins without
  custody) reach the fallback the way they reach the primary: its store is an
  enrolled vault device and `pull` brings them. Enrolling it is an approval
  on an enrolled device (§ The proxy host's vault device); the fleet
  passphrase that opens its vault is deployed declaratively, as the
  primary's is. No credential, token or key is copied between hosts by hand.
- **Disk.** On a host restricted as macbook-2009 is (zero or minimal disk
  writes), the holder writes only when a login refreshes: the refresh journal
  and the new token, a few small writes an hour per login.

**The alternative (b), not proposed.** A shadow copy on the fallback,
replicated by a handover after every refresh and promoted when the primary is
declared dead. It needs no second login. It fails on the two things this
design most wants to avoid: a shadow is stale after any refresh the primary
made but did not hand over before dying (the login is lost, with a human
needed), and a promotion during a partition that leaves the primary alive
makes both refresh, which the provider reads as token reuse and may answer by
revoking the family
([RFC 9700 §4.14.2](https://www.rfc-editor.org/rfc/rfc9700#section-4.14.2)).
It would need a fence (a lease the primary must hold to refresh), which is a
third component that can itself fail. Option (c), the fallback serving only
what is not rotating, is the fallback of (a) for a provider that fails HA-M0.

**Verification:** HA-M0 and HA-M3 of
[2026-11-13-LLM-HA.milestones.org](../milestones/2026-11-13-LLM-HA.milestones.org).

## Retiring the other copies

A copy is found by the SHA-256 of its refresh token, recorded when custody
starts (`handed_over_refresh_token_sha256`). Retiring never deletes, and a
retired copy is never projected, refreshed, imported, pushed or used for a
launch:

- **Copies Agent Harbor owns** (the registry key file, the native credential
  file in an AH-managed agent home `$AH_HOME/agents/<agent>/` carrying the
  same refresh token): renamed to `<file>.retired-<UTC timestamp>` (mode
  `0600`), and the account entry gets `status = "retired"` with the holder
  record of the device that now holds it. `ah credentials list` shows the
  account as retired and names the holder. The operator confirms removal by
  running `ah credentials remove <ACCOUNT>`, which deletes the retired files
  (the renamed key file, and AH-managed home copies carrying the recorded
  refresh-token hash) and the entry.
- **Copies in the agent's own native locations** (`$CODEX_HOME/auth.json`,
  `~/.codex/auth.json`, `$GROK_HOME/auth.json`, `~/.grok/auth.json`;
  OpenCode's `auth.json` for a ChatGPT or SuperGrok login, decision Q39;
  Amp's `secrets.json` for an Amp OAuth login, G6 of
  [Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md); Claude Code's
  `.credentials.json` in `$CLAUDE_SECURESTORAGE_CONFIG_DIR`,
  `$CLAUDE_CONFIG_DIR`, `~/.claude` or `~/.config/claude` for its claude.ai
  login, decision Q40; on macOS that login is in the login Keychain, which is
  never modified, so custody of it is refused there): these
  are source-only for Agent Harbor
  ([Credentials-Management.md](Credentials-Management.md) § AH-Managed Agent
  Homes rule 4), so a native copy is retired only on the operator's
  confirmation. The command taking custody or handing the login over
  (`import` on the proxy host, `push` on a device) lists each file and asks
  on the terminal, per file, to move it to
  `<file>.retired-by-agent-harbor-<UTC timestamp>`. A file that holds other
  logins besides the held one (OpenCode's `auth.json`: `openai`, `xai`
  beside Zen, Go, Copilot and provider keys; Amp's `secrets.json`: one pair
  of entries per server; Claude Code's `.credentials.json`: `claudeAiOauth`
  beside its MCP servers' `mcpOAuth`) is not moved whole: the original is kept under
  that name, unchanged, and the file is atomically rewritten (a private
  temporary file renamed over it, mode `0600`) without the held login's
  entries, so the agent keeps its other logins; a file left with no other
  entry is renamed whole. The prompt names the entries. Declining any file, or
  running without a terminal, stops the command before anything is changed,
  stored or uploaded; it prints the files and exits non-zero, and the
  operator can move them away by hand and run it again. `import` reads its
  login from such a file, so an import on the proxy host always needs that
  confirmation; an unattended setup uses `add`. After the move the agent
  finds no login in that location. `pull` never moves a native file; it reports one that carries a
  held login's refresh token.
- **Never `codex logout`.** It revokes the refresh token at
  `https://auth.openai.com/oauth/revoke` before removing the file
  (`codex-rs/login/src/auth/revoke.rs`, `revoke_auth_tokens`), which would
  revoke the login the proxy now holds. `grok logout` clears the local
  credentials; it is not needed either. The diagnostics that name a native
  copy say so.

## Sync of held logins

- **`push` never uploads a held login.** `reconcile_registry_into_vault`
  skips an account with a holder record ("held by the LLM proxy; never
  synced"), with or without `--include-rotating`, and skips a retired
  account. The one exception is the handover of § How a login reaches the
  proxy host, which never seals under the UMK. A device's `push` also reads
  the proxy registration of its server (`GET
/api/v1/llm-proxy/registration`) and, when `held_accounts` lists an
  account it still has as a live copy, fails with
  `credential_held_by_llm_proxy` before anything is sealed or uploaded,
  naming `ah credentials pull`, so a stale copy on a device that never
  pulled the tombstone cannot be re-uploaded. The registration is read only
  when the device has a Codex ChatGPT or Grok OIDC login to seal; when it
  cannot be read, those logins are skipped with the reason and the rest of
  the push proceeds.
- **`push` never seals a rotating login for every device** (Q50). A
  rotating login (`credential_kind` `rotating-token` or `browser-session`,
  or a payload whose provider rotates refresh tokens) that has no vault
  object yet (a tombstone of a removed or handed-over account under the same
  name does not count: the login stored since is a new one) is sealed only
  as a handover to the single custodian, the proxy
  store of § How a login reaches the proxy host. `--include-rotating` is the
  request to hand such logins over; it never means "seal for the fleet".
  When there is no handover target (the server has no proxy registration, it
  names another vault's proxy, it names this device, or it cannot be read)
  or the login is not one the proxy can hold, `push --include-rotating`
  **refuses** the login: nothing is sealed or uploaded for it, the local copy
  is left as it was, and it is reported with the outcome `refused` and the
  reason `rotating_login_has_no_custodian`, naming `ah credentials add` on
  the proxy host. As every policy refusal, it does not make the command exit
  non-zero (the rest of the push proceeds). Without `--include-rotating` such
  a login is skipped ("kept on this device"), as before.
- **No rotating login is sealed for every device, on any store** (Q59).
  The rule above holds whether or not the login has a vault object: `add`
  and `mint` never seal a rotating login under the UMK (the login is stored
  on the device only, as `import` stores it, and they say so; on the proxy's
  own store `add`, `import` and `mint` take custody of a holdable one), and `push`,
  `sync` and the daemon's background sync never seal, re-seal or upload one,
  on a device or on the proxy's own store, which is never a handover target.
  A login with a sealed copy from before Q59 is handed over when there is a
  target; otherwise it is refused with `single_holder_login_not_distributed`
  and kept on the device. A **rotating login** here is a single-holder login
  (`ah_credentials::held::is_single_holder_login`): a held login shape, an
  OpenCode payload with an OAuth entry other than Copilot's static `gho_`
  token (the ChatGPT and SuperGrok `openai` / `xai` entries, Q39, and any
  OAuth login OpenCode keeps that Agent Harbor does not serve, such as
  `anthropic`, whose rotation is not ruled out), or any login recorded `rotating-token` or
  `browser-session` or carrying a refresh token of a provider whose refresh
  tokens rotate (so Goose's ChatGPT and SuperGrok logins, Q57, too). The
  only movement of such a login between devices is the handover sealed to
  the single custodian.
- **Sealed copies from before Q59 are inert** (Q60). A non-tombstone vault
  object of a rotating login, sealed for every device by an older `add`,
  `mint` or `push` (or by an older release), is never uploaded again: a push
  leaves it out (`withheld` in the JSON report; with a locked vault, whose
  objects cannot be classified, every object whose id may name an agent
  login is left out, while browser profiles and factors, named by their
  ids, still travel), and `pull`,
  `sync` and the background sync never materialize it (`refused`,
  `single_holder_login_not_distributed`; a local entry of that account is
  left as it is). A copy already on the relay stays there until the device
  that has the login hands it over (the tombstone replaces it) or `ah
credentials remove` replaces it with a deletion tombstone.
- **A rotating login is never shared with a team** (Q61). `ah credentials
share` refuses a single-holder login with
  `single_holder_login_not_distributed` before anything is sealed, and a
  team-shared copy of one shared before Q61 is never uploaded (`withheld`).
- **Names match within one vault only.** `held_accounts` names accounts by
  agent and account name, and account names are a namespace of one vault
  (the vault object id is derived from them). A device compares names only
  when the registration's `vault_fingerprint` equals its own vault's; the
  devices of another vault in the organization (another user) are never
  refused because of a held account of the same name.
- **The vault object of a held login is a tombstone**: an
  `ah-registry-credential/v1` envelope with the account metadata, the holder
  record and no credential payload. The device that hands a login over and
  the proxy host that takes custody write it, replacing a previously sealed
  copy, so the relay keeps no ciphertext of the token. In a sync conflict a
  tombstone always wins over a sealed copy.
- **`pull` never materializes a held login.** A tombstone retires the local
  copies of that account (§ Retiring the other copies; AH-owned copies only,
  native copies are reported with the instruction to move them away), on
  every device except the holder. A tombstone of an account the device does
  not have creates nothing. A handover object (recognised by its
  `handover_` id) addressed to another device is skipped without trying to
  open it; one addressed to this device is taken into custody (§ How a
  login reaches the proxy host).
- **The server records the holder.** The proxy adds its store and
  `held_accounts` to its registration (`PUT
/api/v1/llm-proxy/registration`): `vault_device`, `vault_fingerprint`,
  and for each held login `{agent, account, holder_device, since, state,
state_changed_at}`, where `state` is `ok`, `refreshing`,
  `refresh_unavailable`, `needs_login` or `reuse_detected`. Names, device
  ids, a public-key fingerprint and states only, never a token or a token
  hash. The proxy pushes it again when a held login is added or removed or
  its state changes. `ah servers proxy status` prints it on any device.
  ✓ Since phase 3 of
  [Vault-Account-Credentials.md](Vault-Account-Credentials.md#implementation-notes-phase-3)
  (2026-10-27) the registration also carries `custodian`: the health of the
  custodian's unattended sync (`custodian_sync` `ok`, `stale`, `failing` or
  `never`, with the time of its last success) and of the limit view the
  proxy reads (`limit_view` `fresh`, `stale` or `missing`, its `written_at`,
  and why the sync wrote none: `no_sync_server`, `sync_server_unreachable`),
  read from the store's `custodian-sync.json` and
  `account-limits-view.json` (decisions Q75, Q86). States and times only. A
  server from before the field refuses it; the proxy then registers without
  it. `held_accounts` lists only the logins the store's view of the vault
  lets the proxy serve (Q76).

## Verification

Numbered as in [Remote-LLM-Proxy-Held-Logins.md § Verification](Remote-LLM-Proxy-Held-Logins.md#verification), whose
simulated providers these tests share
(`crates/ah-cli/tests/held_login_custody_e2e.rs`).

- **4. Push and pull never carry a held login.** On a host with a held login,
  `ah credentials push` and `push --include-rotating` upload no object
  containing a token (the relay's stored ciphertext is opened with the vault
  key and checked); the tombstone is uploaded instead. A second device that
  still has a registry copy is refused by `push` with
  `credential_held_by_llm_proxy`, and its `pull` retires the copy (renamed,
  `status = "retired"`, nothing deleted) until `ah credentials remove`.
- **6. Handover.** `push --include-rotating` from a device of the proxy's
  vault: refused while a session uses the account; without a terminal it
  changes nothing and lists the native copy; with confirmation it retires
  every copy, only the target device can open the handover object (another
  enrolled device's `pull` skips it), and `pull` on the proxy host takes
  custody, leaves tombstones and serves the login. `add` and `import` on a
  proxy store take custody directly; `import` without a terminal changes
  nothing.
- **Q49. A copied vault becomes a device.** A host holding only a copy of
  another device's `umk.json` enrolls with `ah credentials device enroll`
  approved by an enrolled device: it gets its own device record (the id a
  proxy store marker names), the approver's roster lists it, the copied key
  file is replaced by its own wrapping under its own passphrase, and it
  pulls; a host holding a copy of another vault refuses that vault's grant
  and keeps its copy (`crates/ah-cli/tests/fleet_credentials_m7.rs`,
  `test_host_with_a_copied_vault_enrolls_as_a_device`; the vault rules in
  `crates/ah-vault/tests/join_and_projection.rs`,
  `a_host_holding_a_copied_vault_joins_that_vault`,
  `a_host_holding_a_copied_vault_refuses_a_grant_of_another_vault`).
- **Q50. No rotating login without a custodian.** `push --include-rotating`
  on a device whose server's proxy registration names another vault's proxy
  refuses a Codex ChatGPT login with `rotating_login_has_no_custodian`,
  uploads nothing and seals nothing
  (`include_rotating_never_seals_a_rotating_login_without_a_custodian`);
  with no registration at all, Codex and grok imports are refused the same
  way (`crates/ah-cli/tests/vault_sync_e2e.rs`,
  `e2e_imported_rotating_logins_never_fan_out_without_a_custodian`;
  `crates/ah-cli/tests/credentials_sync_policy_m21.rs`); the reconcile
  refuses a rotating Claude Code login and still re-seals one that `add`
  sealed (`vault_bridge.rs`,
  `reconcile_never_fans_out_a_rotating_credential_that_was_not_opted_in`),
  and a tombstone under the login's name is no opt-in
  (`a_tombstone_does_not_opt_a_rotating_login_into_sync`).
  Each of these sealed the login for every device before Q50.
- **Q59. No rotating login is sealed for every device, on any store.**
  `push` and `sync` on the proxy's own store, which holds Codex and grok
  logins with copies sealed for every device, upload no object another
  device can open to either login, and another device's `pull` gets no copy,
  while an API key on the same store still syncs
  (`held_login_custody_e2e.rs`,
  `push_and_sync_from_the_proxy_store_never_upload_a_rotating_login`); `add
grok` and `mint --provider codex` on a device that is not the proxy host
  seal nothing, a plain `push` uploads neither and a second device pulls
  neither, while a Claude setup token syncs (`vault_sync_e2e.rs`,
  `e2e_added_or_minted_rotating_logins_stay_on_their_device`,
  `e2e_minted_accounts_materialize_on_a_second_device`;
  `credentials_sync_policy_m21.rs`); the reconcile refuses a login with an
  old sealed copy and `seal_account` refuses a rotating login
  (`vault_bridge.rs`,
  `reconcile_never_fans_out_a_rotating_credential_that_was_not_opted_in`);
  OpenCode and Goose family logins, and OAuth logins OpenCode keeps that
  Agent Harbor does not serve, are rotating
  (`vault_payload.rs`, `rotating_detection_sees_nested_refresh_tokens`);
  `mint --provider codex` on the proxy's store takes custody, leaving a
  holder tombstone, and its `push` uploads no copy
  (`held_login_custody_e2e.rs`,
  `mint_on_the_proxy_store_takes_custody_of_a_codex_login`).
- **Q60. Sealed copies from before Q59 are inert.** A Codex login an older
  release uploaded is refused by a second device's `pull` (no account is
  written), neither device's `push` uploads it again, and once a proxy host
  registers, the device that has the login hands it over with a plain
  `push`, which replaces the relay's copy with a tombstone
  (`held_login_custody_e2e.rs`,
  `a_rotating_login_an_older_release_uploaded_is_never_materialized_or_re_uploaded`;
  `vault_bridge.rs`, `a_pulled_rotating_login_is_never_materialized`); a
  locked vault withholds only the ids that may name an agent login
  (`only_ids_that_may_hold_an_agent_login_are_withheld_when_locked`).
- **Q61. A rotating login is never shared with a team.** `ah credentials
share` of a Codex ChatGPT login and of an OpenCode ChatGPT entry is
  refused with `single_holder_login_not_distributed` and seals, designates
  and queues nothing (`shared_refresh_e2e.rs`,
  `e2e_share_refuses_a_rotating_login`); a team-shared copy of a rotating
  login is withheld from the upload while a shared API key travels
  (`vault_bridge.rs`, `a_shared_rotating_login_is_withheld_from_the_upload`).
  Each of the Q59 to Q61 tests sealed, uploaded, shared or materialized the
  login before those decisions.
- **Q80. Adoption on the custodian.** A Codex and a grok login stored in
  the proxy's store with copies an older release uploaded: `push
--include-rotating` without a terminal refuses both
  (`adoption_not_confirmed`) and changes nothing; on a terminal, confirmed,
  each is held by the proxy device, its relay object is a holder tombstone
  without the token, each was refreshed once with no reuse, a fresh device's
  `pull` materializes neither, a device that pulled before Q60 has its copy
  retired, the proxy serves the Codex login, and a second run reports both
  `already-held` and changes nothing
  (`held_login_custody_e2e.rs`,
  `a_login_stored_before_the_store_was_marked_is_adopted_in_place`).
  Another holder in the registration, a handover waiting on the relay, a
  team-shared copy and a missing confirmation each refuse with their code,
  leaving the relay, the registry and the key files as they were, and an
  `--account` naming no account fails first, one naming an account narrows
  adoption and the `--dry-run` / `--status` previews to it
  (`adoption_refuses_when_another_copy_is_known_or_unconfirmed`).
  Holder records written by hand (`device` and `since` only) are reported
  `already-held` and never rewritten; a sound one has its sealed copy
  replaced by the tombstone, and one whose key file is missing keeps its
  sealed copy on the relay
  (`hand_written_holder_records_are_reported_already_held_and_never_destroy_a_login`).
  An adoption interrupted after the holder record, after the local
  tombstone, or after retiring a copy is completed by running the command
  again, without a second holder in between and without writing a key file
  (`an_interrupted_adoption_completes_and_never_makes_two_holders`); the
  store side writes only the holder record
  (`custody.rs`, `adoption_writes_only_the_holder_record`). Before Q80 the
  first test's push refused both logins (`single_holder_login_not_distributed`),
  and the push replaced the sealed copy of a hand-written record without a
  key file with a tombstone.

## Decisions

Resolved open questions of this part. The index of every decision
(Q1-Q61) is in [Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions).

- **How a login reaches the proxy host.**

  _Resolved (Q18, revised 2026-10-22 at the spec owner's request):_ by the
  existing commands and the credential store, with no new subcommand and
  no new flag. A `serve-remote` marks the store it serves
  (`llm-proxy-store.json`, naming its vault device) and reports it in its
  registration (`vault_device`, `vault_fingerprint`). On that store, `ah
credentials add` and `import` of a Codex ChatGPT or Grok OIDC login take
  custody instead of sealing the login for sync. On a device of the same
  vault, `ah credentials push` (`--include-rotating`, or an account already
  opted into sync) hands such a login over instead of sealing it under the
  UMK: it retires the device's copies and uploads a handover object sealed
  to the proxy host's device key with the vault's existing X25519 recipient
  wrapping, plus a tombstone; `ah credentials pull` on the proxy host takes
  custody of it. The retired copies are removed with the existing `ah
credentials remove`. Moving custody to another proxy host is the same
  `push` on the current holder once the new host's proxy has registered.
  `ah credentials add` on the proxy host is the recommended path, because a
  fresh login has no other holder
  ([§ How a login reaches the proxy host](#how-a-login-reaches-the-proxy-host)).

  _Rationale._ The first resolution introduced `ah credentials hold
<ACCOUNT> [--on <DEVICE_ID>]`, arguing that custody is a separate act on
  an existing account. Custody is in fact decided by where a login lives:
  a rotating login stored on the proxy host is useful only when held there,
  and one uploaded for the fleet is useful only when it reaches that host.
  The commands that store and move logins already exist, and both ends of
  the move can be derived (the proxy knows its own store; the server already
  carries the proxy's registration to every device), so a second way to do
  the same thing, and a device id the operator must copy by hand, add
  nothing. The one piece that existing configuration cannot express, that a
  store serves a proxy, is recorded by the proxy itself (the store marker),
  and the registration gains the two fields devices need to address it.

- **What happens to the other copies.**

  _Resolved (Q19):_ they are **retired**, never silently deleted. An
  Agent-Harbor-owned copy (registry key file, managed agent home) is moved
  to a `retired` name and marked so it is never projected, refreshed, pushed
  or imported; the operator removes it with `ah credentials remove`. A copy
  in the agent's own native location (`~/.codex/auth.json`,
  `~/.grok/auth.json`) is moved aside only after the operator confirms each
  file on a terminal; without a terminal the command (`import` on the proxy
  host, `push` on a device) changes nothing, lists the files and exits
  non-zero. `codex logout` must not be used to retire a
  copy: it revokes the refresh token at the provider
  ([§ Retiring the other copies](#retiring-the-other-copies)).

- **Sync.**

  _Resolved (Q22):_ `ah credentials push` never seals a held login, with or
  without `--include-rotating`. Its vault object becomes a **holder
  tombstone** (no secret). `pull` never materializes a held login and retires
  local copies when it sees a tombstone. The Agent Harbor server records
  which accounts the proxy holds in the proxy's registration
  (`held_accounts`, matched within the proxy's own vault only), so a
  device that never pulled the tombstone is still refused ([§ Sync](#sync-of-held-logins)).

- **Local use of a held login on the proxy host.**

  _Resolved (Q25):_ refused (`credential_held_by_llm_proxy`). A held login
  is never projected into an AH-managed agent home, because the agent there
  would refresh it too. Sessions on the proxy host use the proxy like any
  device (`[llm-proxy] url` pointing at it).

- **How a host whose vault is a copied `umk.json` becomes the proxy's vault
  device.** The first fleet deployment's proxy host had its vault as a copy of
  another device's `vault/umk.json`. `ah credentials device enroll` refused it
  ("already has a vault"), and nothing else defined how it could become the
  enrolled device custody needs; the interim workaround was a separate
  `AH_HOME` enrolled as a device of its own.

  _Resolved (Q49, 2026-10-25):_ `ah credentials device enroll` accepts a host
  that holds a vault without a device record of its own, and runs the
  ordinary approval flow: an enrolled device approves the request by
  fingerprint, the grant must be of the vault the copy belongs to (anything
  else is refused before anything is written), and the join replaces the
  copied `umk.json` with this device's own wrapping, keeping the sealed
  objects, the sync ledger and the registry. No new flag. A separate
  `AH_HOME` is not needed and stays valid
  ([§ The proxy host's vault device](#the-proxy-hosts-vault-device)).

  _Rationale._ The host already holds the UMK, so it could authorize itself:
  wrap the UMK to a fresh device key and add itself to its own roster. That
  would not make custody work, because a device can hand a login over only
  to a device in its **own** roster, and rosters change only by an approval
  (there is no roster sync); no other device would learn the self-made
  device's key. The approval by the handing-over device is therefore needed
  anyway, and with it the copied host is enrolled exactly like a new one.
  Blessing the separate `AH_HOME` instead would make every proxy host carry
  two Agent Harbor homes and would leave the copied vault, which is a
  vault-key holder outside the device roster, in place.

- **`push --include-rotating` without a handover target.** With no proxy
  registration of this vault, `push --include-rotating` sealed a rotating
  login under the UMK, so every device of the vault could pull it; two
  holders of one rotating refresh token invalidate each other at the first
  refresh (the refresh-token reuse incident of 18 Oct).

  _Resolved (Q50, 2026-10-25):_ `push` never seals a rotating login that has
  no vault object for every device. `--include-rotating` hands it over to
  the proxy store (unchanged); with no handover target, or for a login the
  proxy cannot hold, it is refused (`refused`,
  `rotating_login_has_no_custodian`): nothing is sealed or uploaded and the
  local copy is unchanged; the push of the other credentials proceeds and
  the exit status is that of the rest, as for every policy refusal
  ([§ Sync of held logins](#sync-of-held-logins)).

  _Rationale._ Refusing is the only behaviour that cannot produce a second
  holder: "seal only to the custodian" is the handover, which already
  applies when a custodian exists, and without one there is nobody to seal
  to. A refusal rather than an error keeps a bulk push (the other
  credentials of the device) working, matching how the sync policy reports
  a device-bound session. The opt-in of a rotating login sealed by `add` or
  `mint` on a vault-enrolled device was a separate rule of
  [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md), left
  open by this decision as
  [Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md) G15 and
  closed by Q59.

- **`add` and `mint` of a rotating login on a vault-enrolled device (G15).**
  Running a login for Agent Harbor on a vault-enrolled device was the opt-in
  into sync: `add` and `mint` sealed a rotating login under the UMK at once,
  and with no proxy host of the vault the next plain `push` uploaded it and
  every device's `pull` materialized it, two holders of one refresh token.
  On the proxy's own store, which is never a handover target, a plain `push`
  or `sync` re-sealed and uploaded every such login that had a sealed copy
  (the FC8 report). Two directions were recorded: seal a rotating login
  under the UMK only as a handover to the custodian, or keep the opt-in and
  make the single holder the operator's responsibility.

  _Resolved (Q59, 2026-10-26):_ the first. A single-holder (rotating) login
  is never sealed for every device, on any store and whether or not a sealed
  copy exists: `add` and `mint` store it on the device only (as `import`
  does; on the proxy store `add` and `import` take custody, unchanged, and
  `mint` takes it as they do), and say so;
  `push`, `sync` and the background sync never seal, re-seal or upload it.
  The one movement between devices is the handover sealed to the custodian
  (`push --include-rotating`, or a plain `push` of a login with a sealed copy
  from before Q59). With no custodian it stays where it was signed in. A
  login is single-holder by its kind and shape, not by its agent name
  (`ah_credentials::held::is_single_holder_login`), so the ChatGPT and
  SuperGrok logins of the OpenCode and Goose families are covered
  ([§ Sync of held logins](#sync-of-held-logins)).

  _Rationale._ Every object sealed under the UMK can be opened by every
  device of the vault, so any rule that seals a rotating login there relies
  on no second device ever pulling it, which a background sync breaks
  without anyone running a command; only the custodian's key makes one
  holder structural. Keeping the opt-in would make the operator responsible
  for an invariant the tool can enforce, and the reuse incident of 18 Oct
  shows the cost of getting it wrong (the provider revokes the whole token
  family). A device that needs its own login signs in there (`ah
credentials add`), which gives it its own lineage, as the per-executor
  rule of [Credential-Automation.md](Credential-Automation.md) already
  required.

- **What happens to rotating logins already sealed for every device.**

  _Resolved (Q60, 2026-10-26):_ they are left in place and made inert. No
  `push` uploads a local sealed copy again (it is reported under `withheld`),
  and no `pull`, `sync` or background sync materializes one (`refused`,
  `single_holder_login_not_distributed`); a device's existing local entry is
  not touched. The relay's copy is replaced when the device that has the
  login hands it over (a holder tombstone) or removes it (`ah credentials
remove`, a deletion tombstone).

  _Rationale._ Overwriting the relay's copy automatically needs a
  tombstone, and neither kind fits: a deletion tombstone removes the
  account on every device, including the one copy that may be in use (the
  devices that pulled it are already holders, and which of them keeps the
  login is the operator's choice), and a holder tombstone names a custodian
  that does not exist and retires every copy. Refusing on the pull side
  protects every device of a current release whoever uploaded the object,
  and withholding on the push side stops it from being renewed. The relay
  is blind, so leaving the ciphertext exposes it to no new party; the
  remaining exposure is a device running a release from before Q60, which
  would still materialize it.

- **Team sharing of a rotating login.** `ah credentials share` sealed any
  account as a team-shared object under the authorized-refresher model
  ([Platform-Login-and-Credential-Sync.md § Authorized refresher, shared use](Platform-Login-and-Credential-Sync.md#authorized-refresher-shared-use)),
  so a rotating login reached every member of the team.

  _Resolved (Q61, 2026-10-26):_ `share` refuses a single-holder login
  (`is_single_holder_login`) with `single_holder_login_not_distributed` and
  a non-zero exit, before the vault is opened, and a push withholds a
  team-shared copy of one (shared before Q61, or re-sealed by `ah
credentials refresh` of such a copy) like a personal one (Q60).

  _Rationale._ The authorized refresher restricts who may sign a new
  version, not who refreshes the login: every member decrypts the shared
  object, and the agent each member runs (Codex, Claude Code, `grok`)
  refreshes the login itself when its access token expires, so the second
  member to refresh presents a retired token and the provider revokes the
  family. Sharing therefore has no single-holder reading for a rotating
  login. A team shares a long-lived token or an API key instead.

- **What the Q59 rule leaves to other parts.** Three paths are outside
  `push`, `sync`, `pull`, `share` and the background sync, and are recorded
  rather than changed here:
  - The planned standalone `.ahc` bundle `export --include-rotating`
    ([Hard-Credential-Enrollment-and-Transfer.md](Hard-Credential-Enrollment-and-Transfer.md),
    ☐ H4) is not implemented. When it is, it must not make a second holder
    either: a rotating login it exports must be retired on the exporting
    device in the same step (a move, not a copy), as the handover retires
    the device's copies.
  - With a locked vault a push cannot classify an agent login, so it
    withholds every object whose id may name one (`acct_<name>_<agent>`),
    including the shareable ones, and says so; browser profiles and
    factors, which their ids name, still travel. The vault keeps no
    plaintext metadata that would tell a shareable login from a rotating
    one, so an unlocked push (`--passphrase`, `AH_VAULT_PASSPHRASE`, the OS
    keystore) uploads the rest.
  - A device running a release from before Q60 still materializes a
    rotating copy already on the relay; only replacing that copy (handover
    or `remove`) protects it.

- **Taking custody of a login already in the proxy's store.** A rotating
  login stored in the proxy's store before the store was marked (or before
  Q59) had only a copy sealed for every device and no holder record. No
  command could take custody of it: `add`, `import` and `pull` take custody
  of a login they store, a device's `push` hands over only to another
  device, and on the proxy store `push --include-rotating` refused it
  (`single_holder_login_not_distributed`). FC8 wrote holder records by hand
  for three Codex logins that exist only on the proxy host.

  _Resolved (Q80, 2026-10-26):_ `ah credentials push --include-rotating` on
  the proxy store **adopts** such a login in place, and `--account
<ACCOUNT>` (repeatable, on `push` and `sync`) limits a push to the named
  accounts. Adoption checks that no other copy is known (a session using
  it, another holder in the registration or in a holder tombstone, a pending
  handover, a newer relay object, a team-shared copy, a deletion), asks on a
  terminal when the vault holds a copy sealed for every device (refusing
  without one), then retires the copies on this host, writes the holder
  record under the credential-file lock without writing the key file,
  replaces the sealed copy with the holder tombstone, uploads it and
  refreshes the login once. An account already held here, a record written
  by hand included, is reported `already-held`; its record is checked and
  never rewritten, and a record with problems keeps its vault object
  ([§ Adopting a login already in the proxy's store](#adopting-a-login-already-in-the-proxys-store)).

  _Rationale._ This is the interface the proposed Q77 of
  [Vault-Account-Registry.md](Vault-Account-Registry.md#adoption-q77) chose,
  implemented with today's holder record and tombstone, so that when that
  proposal is approved adoption changes only the record it writes (a held
  entry), not its command; the records written by hand or by this adoption
  are what that design's first sync of the custodian upgrades (its Q76 and
  Q78). `--include-rotating` is already the request to give a rotating login
  to the custodian, and on the custodian it can only mean taking it in
  place; a new subcommand would be a second spelling of that request, which
  Q18 rejected. `--account` is the one addition, because the store may hold
  a login the operator does not want served (the Free login of the
  proposal's migration) and a push otherwise acts on every account. The key
  file is never rewritten because it is the login's only copy on the
  custodian, and a crash or a concurrent refresh must not be able to replace
  it with an older one. The checks run before any change, and what they
  cannot see is the operator's to confirm, because a pre-Q60 copy on another
  device is invisible to this host and the two would invalidate each other.
