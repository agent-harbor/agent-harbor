# Remote LLM Proxy: Custody of Held Logins

> Part of the [Remote LLM Proxy](Remote-LLM-Proxy.md) specification: how a rotating login reaches the proxy host, what
> happens to its other copies, and how sync treats a held login. The holder
> record and the refresh are in [Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md).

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
  store instead of sealing it under the UMK. A login already opted into
  sync (an existing vault object, sealed by `add` or `mint` on a device with
  a vault) is handed over by a plain `push` too, because sealing it under
  the UMK again would give every device a copy. A login that was never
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
  a login is skipped ("not yet opted into sync"), as before. A rotating
  login that already has a vault object (sealed by `add` or `mint` on a
  device with a vault, [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md)
  § Minting or adding a rotating login) is handed over when there is a
  target and otherwise re-sealed as before; that opt-in is unchanged here.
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

## Decisions

Resolved open questions of this part. The index of every decision
(Q1-Q52) is in [Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions).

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
  `mint` on a vault-enrolled device is a separate rule of
  [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md) and is
  not changed by this decision. Without a proxy host of the vault, a plain
  `push` still uploads such a login for every device; that stays open as
  [Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md) G15.
