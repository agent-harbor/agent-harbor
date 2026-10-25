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
store**. The marker is the one addition this design makes, and the smallest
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
  it over. For each login it hands over, `push`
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

## Decisions

Resolved open questions of this part. The index of every decision
(Q1-Q32) is in [Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions).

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
