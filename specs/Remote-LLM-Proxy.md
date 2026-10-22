# Remote LLM Proxy

> **Status:** ✓ Implemented — milestones M0-M5 of
> [2026-10-16-Remote-LLM-Proxy.milestones.org](../milestones/2026-10-16-Remote-LLM-Proxy.milestones.org).
> The open points below were resolved conservatively there (decisions Q1-Q16),
> pending confirmation by the spec owner. ◐ In progress: single-holder
> ownership of rotating subscription logins (Codex ChatGPT, `grok login`), see
> [Planned Changes](#planned-changes) (decisions Q17-Q27). The proxy side
> (holder record, refresh, journal, per-request injection, failure codes) is
> implemented, independent of how custody is acquired; taking custody, sync
> and the device placeholder are not.

## Overview

Agent Harbor's LLM API proxy (`llm-api-proxy`) sits between a third-party agent
and its LLM provider. It captures requests, injects credentials, shields
secrets, and switches accounts. Today `ah` starts the proxy on the same machine
as the agent, per session, with a fresh certificate authority (CA) for TLS
interception. It makes the agent trust that CA per process: `NODE_EXTRA_CA_CERTS`,
`SSL_CERT_FILE`/`CURL_CA_BUNDLE` pointing to an augmented bundle, and
`CODEX_CA_CERTIFICATE`
([LLM-Request-Capture.md § Process-Scoped Trust Injection](LLM-Request-Capture.md#process-scoped-trust-injection)).

A **remote proxy** runs as a long-lived service on another machine, typically
the user's shared Agent Harbor server. Agents on every device route through
it. The benefit is that real provider credentials can stay on that one host:
devices hold only a proxy credential, and the proxy injects the provider
credential upstream. This is the token-injecting proxy control of
[Credential-Threat-Model.md](Credential-Threat-Model.md) (T4, T5), applied
across a fleet. It also gives one place for capture, account switching and
wait-out across all of a user's devices.

## Goals

- `ah <agent>` on any device routes the agent through a configured remote proxy
  with the same per-process trust injection as the local proxy.
- A device obtains the remote proxy's CA certificate automatically and safely:
  the proxy serves it, and the device verifies it against a fingerprint
  delivered over an authenticated channel.
- Only authenticated devices can use the proxy.
- Real provider credentials need not be present on devices.

## Non-goals

- Distributing a CA **private key**. The CA private key is generated on the proxy host
  and never leaves it. This keeps the rule of
  [Managed-Agent-Sandbox-Executor.md](Managed-Agent-Sandbox-Executor.md) that
  the server never issues, holds for others, or distributes a MITM CA private
  key. That rule exists because a key shared across many trust stores lets
  anyone holding it intercept everyone who trusts it.
- Serving untrusted tenants. A remote proxy serves one user's (or one team's)
  devices. Hosted multi-tenant proxying is out of scope.

## Design

### The proxy service

`llm-api-proxy serve-remote` runs the MITM proxy as a service:

- **Listener:** HTTPS-proxy style (`CONNECT` plus TLS interception for the
  routed provider hosts), and base-URL style for agents configured with a base
  URL (`ANTHROPIC_BASE_URL`). TLS on the listener itself, so device-to-proxy
  traffic is encrypted even on an untrusted network.
- **CA:** generated on first start, stored with mode `0600` on the proxy host,
  and rotated on request. The CA is **name-constrained** (RFC 5280 §4.2.1.10)
  to the provider hosts the proxy intercepts (`api.anthropic.com`,
  `chatgpt.com`, `api.openai.com`, `generativelanguage.googleapis.com`,
  `api.x.ai`, …). A leaked key then cannot impersonate other sites to the
  devices that trust it. The route table and the constraint list are generated
  from one source, so they cannot drift.
- **Upstream credentials:** resolved from the server's credential store per
  request, according to the device's account selection and the routing policy
  ([Credentials-Management.md](Credentials-Management.md)). Placeholder
  credentials sent by the agent are replaced, never forwarded.

### Device authentication

The proxy injects real credentials, so an unauthenticated proxy would be an
open relay for the user's accounts. Every request must carry a **device proxy
token**:

- Issued by the Agent Harbor server to an enrolled device (`ah servers` /
  `ah login`). Scoped to the proxy, revocable per device.
- Sent as `Proxy-Authorization` for `CONNECT`, or as a header in base-URL mode.
- The proxy rejects missing, expired or revoked tokens before any upstream
  connection.

### Certificate distribution

The proxy publishes its CA **certificate** (never the key):

```text
GET /.well-known/agent-harbor/proxy-ca.pem     -> PEM certificate
GET /.well-known/agent-harbor/proxy-ca.json    -> { sha256, not_after, name_constraints, rotated_at }
```

Devices fetch the certificate from the proxy and verify it against the
fingerprint the Agent Harbor server reports for that proxy. The server reports
it in an authenticated API response, over the device's existing server session.
The fingerprint may also be pinned in configuration. A mismatch fails closed.
Devices cache the verified certificate under Agent Harbor's state directory.
Before each launch, a device fetches it again it when the cache is older than its
`rotated_at` or the fingerprint changed.

### Client side

```toml
[llm-proxy]
url = "https://proxy.example.internal:18443"
server = "home"            # the Agent Harbor server that vouches for the proxy
# ca-sha256 = "…"          # optional pin; otherwise taken from the server
```

When `[llm-proxy] url` is set (or `--llm-api-proxy-url` is given), `ah <agent>`:

1. obtains a device proxy token and the verified CA certificate;
2. builds the per-process trust environment exactly as for the local proxy
   (the augmented bundle plus the agent-specific variables);
3. points the agent at the proxy (`HTTPS_PROXY` or the agent's base-URL
   variable) with the token, and gives it a placeholder credential when the
   agent requires one to start;

   _Implemented as (decision Q6):_ the agent is pointed at a loopback
   **device relay** (`HTTPS_PROXY`), and only the relay holds the token: it
   adds `Proxy-Authorization: Basic base64(capture_session_id:token)` on its
   own connections to the proxy, and tunnels non-provider `CONNECT` targets
   from the device directly (Q8). The token is never in the agent's
   environment, argv or files
   ([LLM-Request-Capture.md § Remote-mode launch](LLM-Request-Capture.md#remote-mode-launch-device-relay)).
   Every provider credential the operator exported is removed from the
   agent's environment and the placeholder is set instead (Q12). Under the
   default Linux namespace sandbox the relay runs inside the sandbox with the
   agent, as the local capture wrapper does, and the sandbox's egress
   allowlist admits the proxy as the agent's LLM endpoint
   ([LLM-Request-Capture.md § Remote-mode launch](LLM-Request-Capture.md#remote-mode-launch-device-relay)).
   `--account` names an account of the proxy host's registry; it travels in
   the capture-session request and is never resolved against the device's
   registry (Q2).

4. records the proxy's capture session id in the session record, so capture
   from the remote proxy can be correlated with the local AHR recording.

### Failure behaviour

An unreachable proxy, a fingerprint mismatch, or a rejected token fails the
launch with a diagnostic. There is no silent fallback to direct provider
access. A fallback would send traffic around the user's chosen controls.

Remote mode applies with or without `--no-monitoring`. It refuses, with a
diagnostic, the launches it cannot route: devcontainer and VM executors, the
ACP client, browser-automation agents and Go-based agents on macOS (Q11). It
also refuses a session whose repository LLM policy restricts providers or
accounts, because the device cannot check an account of the proxy host
against that policy.

## Planned Changes

### ◐ Single-holder ownership of rotating logins

_Implementation status:_ ✓ the holder record and `retired` status
(`ah_credentials::HolderRecord`), the proxy's refresh of a held login with
its single-flight, lock, journal and recovery (`ah_credentials::held`), the
per-request lookup and the `401` refresh in `serve-remote`, the failure codes
of the proxy side, and their display in `ah credentials list` / `status`
(§ Holding a login, § Refreshing a held login, § Failure behaviour of held
logins; Verification 1-3), independent of how a login is taken into
custody (the holder record is the whole model). ☐ Taking custody (`ah
credentials hold` below, to be revised) and the retirement of copies, sync
and `held_accounts`, the device placeholder, the auth-host interception and
`remote_proxy_ca_rotation_required` (§ How a login reaches the proxy host
through § What the device's agent sees; Verification 4-7).

**Problem.** The logins a fleet most wants to share are subscription logins
whose refresh token rotates on every refresh, with reuse detection: a Codex
ChatGPT login (`auth.json`) and a `grok login`. A copy on two machines
breaks both, because the first refresh retires the token the other copy
still holds and the provider then reports reuse ("refresh token reused") and
may revoke the token family
([RFC 9700 §4.14.2](https://www.rfc-editor.org/rfc/rfc9700#section-4.14.2)).
Q10 therefore refuses them today. The fleet goal is that the proxy host is
the **only** holder of each such login, and devices hold only a device proxy
token and a placeholder.

**Scope.** Holding is defined for two login shapes, whose refresh behaviour
was read from the agents themselves (§ Rationale below): Codex ChatGPT
logins (`auth_mode` `chatgpt`) and Grok OIDC logins (an
`https://auth.x.ai::<client-id>` entry). Every other rotating credential
keeps the Q10 refusal.

#### Holding a login

A login is **held** when its registry entry on the proxy host carries a
**holder record**. The record is part of the account entry in
`accounts.toml` ([Credentials-Management.md](Credentials-Management.md)
§ Account Metadata):

```toml
[[accounts]]
name = "work"
agent = "codex"
credential_kind = "rotating-token"
status = "active"

[accounts.holder]
device = "0123456789abcdef0123456789abcdef"   # this host's vault device id
since = "2026-10-22T09:00:00Z"
handed_over_refresh_token_sha256 = "…"        # see § Retiring the other copies
last_refresh = "2026-10-22T09:00:02Z"
last_refresh_error = ""                       # a code from § Failure behaviour, or empty
last_refresh_error_reason = ""                # why: the provider's code, or interrupted_refresh
```

"This host" is the vault device whose id `vault/this-device.json` in the
credentials directory records; a host that is not an enrolled vault device
holds nothing.

The proxy's credential source (`RegistryCredentialSource`) keeps every
check it makes today, with one change: a rotating credential is served when
its account has a holder record naming this host, and refused with
`remote_proxy_rotating_credential_unsupported` otherwise. The credential is
looked up **per request** from an in-memory cache of held credentials that
each committed refresh updates, instead of once per connection, because a
tunnel can outlive an access token.

A held account is always a plaintext registry entry: the proxy cannot open
a passphrase-encrypted one (it refuses those today,
`remote_proxy_account_locked`), so `hold` refuses an `encrypted` account and
names `ah credentials decrypt`. The refresh journal below is therefore no
weaker than the key file it sits next to. For a held account the source
answers the held-login code of § Failure behaviour recorded in
`last_refresh_error` when the entry's `status` is `expired`, rather than
`remote_proxy_account_inactive`, and `ah credentials reauth` on the proxy
host sets `status` back to `active` and clears `last_refresh_error`.
`retired` (§ Retiring the other copies) is a new `AccountStatus` value.

#### Refreshing a held login

The proxy refreshes a held login itself, against the token endpoint the
login was issued by:

| Login | Endpoint                                                                                              | Grant                                                                                                     | Stored back                                                                                                             |
| ----- | ----------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| Codex | `POST https://auth.openai.com/oauth/token`                                                            | JSON `{client_id, grant_type: "refresh_token", refresh_token}`, the client id Codex uses, no `scope`      | Only the fields returned (`id_token`, `access_token`, `refresh_token`), and `last_refresh`, as Codex's own refresh does |
| Grok  | the `token_endpoint` of `{oidc_issuer}/.well-known/openid-configuration` (issuer `https://auth.x.ai`) | form-encoded `grant_type=refresh_token&refresh_token=…&client_id={oidc_client_id}` (a public PKCE client) | `key`, `refresh_token`, `expires_at` (from `expires_in`)                                                                |

**When.** Before a request is injected, when the stored access token is
inside the agent's own refresh window (Codex: the access token's JWT `exp`
is at most five minutes away, else `last_refresh` is more than eight days
old; Grok: `expires_at` minus 300 seconds has passed), and after an upstream
`401` answered to a request that carried the current access token (Q21).
Requests drive refreshes; an idle login is refreshed on its next use.

**One refresh at a time.** Per `(agent, account)`:

1. An in-process single-flight: concurrent requests that need a refresh
   wait for the one in flight and then use its result.
2. Across processes (a second `serve-remote` on the same registry, or
   `ah credentials hold`/`reauth` on the host), the existing credential-file
   lock (`ah_credentials::storage::lock_account_credentials`, crate-private
   today and exported for the proxy) is held for the whole refresh. After
   taking it the refresher re-reads the key file; when the stored refresh
   token differs from the one it meant to present, another process
   refreshed, and it adopts that result instead of refreshing. The lock is
   waited for at most `CREDENTIAL_LOCK_TIMEOUT` (10 s), so the provider call
   is bounded below that; a waiter that times out answers
   `remote_proxy_held_credential_refresh_unavailable` and never refreshes
   without the lock. Codex (`refresh_token` and `reload_if_account_id_matches`)
   and grok (`refresh/oidc_refresher.rs`: "disk has valid AT, adopting
   instead of consuming RT") guard their own refreshes the same way.

**Write-ahead journal.** A refresh writes
`keys/<account>/.<agent>.refresh.json` (mode `0600`) in three steps, each
written with the store's atomic write (temporary file, `fsync`, rename,
directory `fsync`):

1. **Before the provider call:** `{"state": "sent", "started_at",
"presented_refresh_token_sha256"}`.
2. **On a `2xx` answer, before anything else:** `{"state": "received",
"response": {...}}`, the token fields of the answer.
3. **Commit:** the key file is replaced with the merged credential (atomic
   write), the holder record's `last_refresh` is updated, the journal is
   removed and the in-memory cache updated.

On a refusal the error is recorded in `last_refresh_error` (and `status`)
first and the journal removed after, so a crash between the two leaves a
`sent` journal rather than a forgotten refusal. A failure known to precede
delivery (name resolution, connect, TLS handshake) also removes the journal.
Any other transient failure (a timeout or reset after the request was
written, a `5xx`, an unparseable answer) leaves the journal in `sent`: the
provider may have rotated the token, exactly as after a crash, and the next
attempt is the recovery below. Recovery runs under the lock whenever a
journal is found: at `serve-remote` start, before every refresh of an
account, and in `ah credentials hold`:

- `received`: the commit is re-applied (it is idempotent) and the journal
  removed. A crash after the answer arrived loses nothing.
- `sent`, and the stored refresh token's SHA-256 equals
  `presented_refresh_token_sha256`: the provider may or may not have
  processed the request. The proxy retries once with the stored token before
  serving the account (Q24); requests for the account meanwhile wait for
  that retry (the single-flight), and get `503`
  `remote_proxy_held_credential_refresh_unavailable` with `Retry-After` when
  it fails transiently or outlasts the lock bound. A
  rejection of the retry, including a `refresh_token_reused` answer (the
  expected one when the lost request had been processed), is reported as
  `remote_proxy_held_credential_needs_login` with the reason
  `interrupted_refresh`, not as reuse detected, because the copy that used
  the token was this proxy's own lost request.
- `sent` with a different stored token: a later commit superseded it; the
  journal is removed.

The proxy's configuration and the registry are still re-read per
connection, so a held login added, re-authenticated (`ah credentials
reauth`, which keeps the holder record and starts a new token family) or
removed on the proxy host applies without a restart.

#### How a login reaches the proxy host

One new subcommand, defined in [CLI/credentials.md](CLI/credentials.md):
`ah credentials hold <ACCOUNT> [--on <DEVICE_ID>] [--server <NAME|URL>]`.
`<DEVICE_ID>` is a vault device id as `ah credentials device list` prints
it; without `--on` it is this device.

- **A fresh login on the proxy host (recommended).** `ah credentials add
codex work`, then `ah credentials hold codex:work`. The login exists
  nowhere else. `add` seals a login it acquires on a device with a vault, so
  `hold` must follow before the next `push`; `hold` replaces that vault
  object with a tombstone.
- **A login already on the proxy host.** `ah credentials import codex work`
  (from `$CODEX_HOME/auth.json` or `~/.codex/auth.json`; Grok from
  `$GROK_HOME/auth.json` or `~/.grok/auth.json`), then `ah credentials hold
codex:work`. The native file is the other copy; `hold` retires it
  (§ Retiring the other copies) before custody is committed.
- **A login on another device.** On that device: `ah credentials hold
codex:work --on <PROXY_HOST_DEVICE_ID>` (after `ah credentials import` if
  the login is only in the agent's own files). It
  1. refuses while an Agent Harbor session that uses the account is running
     on the device (the agent holds the token in memory and could refresh
     it);
  2. retires every copy on the device (§ Retiring the other copies); nothing
     is uploaded unless every copy was retired;
  3. seals the credential as a **handover object**: the existing
     `ah-registry-credential/v1` envelope with `handover_to: <DEVICE_ID>`,
     encrypted under a fresh data key that is wrapped only to the target
     device's X25519 public key (`ah_vault_crypto::wrap::wrap_to_recipient`,
     the wrapping enrollment uses for the UMK), not under the shared UMK, so
     no other enrolled device can open it;
  4. uploads it through the blind relay (`PUT /api/v1/vault/objects/{id}`)
     to `--server` (default: the server `push` uses), under its own object
     id (the account's object id with a `handover_` prefix and the target
     device id), never under the account's object id, so another device's
     `push` of a stale copy cannot overwrite it. When the upload fails the
     command exits non-zero and running it again uploads from the retired
     copy; that is the only use a retired copy has.

  Then on the proxy host: `ah credentials hold codex:work`, which pulls and
  opens the handover object, stores the credential, commits the holder
  record, and replaces both the handover object and the account's object
  with tombstones.

- **Moving custody to another proxy host** is the same handover run on the
  current holder: `ah credentials hold codex:work --on <NEW_HOST_DEVICE_ID>`
  takes the credential-file lock (so no refresh is in flight), recovers any
  journal, retires the held copy, which the running proxy then stops
  serving, and seals the current token pair to the new host.

Taking custody (`hold` on the proxy host, every path) runs in this order:
retire the other local copies (the native files and AH-managed agent homes
holding the same refresh token; the registry key file is the held copy and
stays); write the key file and the holder record under
the credential-file lock; replace the vault object with a tombstone; add
the account to the proxy's registration (§ Sync); perform one refresh
through the journal, so a dead login fails `hold` with the diagnostic of
§ Failure behaviour rather than the first launch. Only Codex ChatGPT and
Grok OIDC logins can be held; any other account is refused naming what is
supported.

#### Retiring the other copies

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
  and the entry.
- **Copies in the agent's own native locations** (`$CODEX_HOME/auth.json`,
  `~/.codex/auth.json`, `$GROK_HOME/auth.json`, `~/.grok/auth.json`): these
  are source-only for Agent Harbor
  ([Credentials-Management.md](Credentials-Management.md) § AH-Managed Agent
  Homes rule 4), so a native copy is retired only on the operator's
  confirmation. `hold` lists each file and asks on the terminal, per file,
  to move it to `<file>.retired-by-agent-harbor-<UTC timestamp>`. Declining
  any file, or running without a terminal, stops `hold` before anything is
  changed or uploaded; it prints the files and exits non-zero, and the
  operator can move them away by hand and run `hold` again. The agent then
  finds no login in that location.
- **Never `codex logout`.** It revokes the refresh token at
  `https://auth.openai.com/oauth/revoke` before removing the file
  (`codex-rs/login/src/auth/revoke.rs`, `revoke_auth_tokens`), which would
  revoke the login the proxy now holds. `grok logout` clears the local
  credentials; it is not needed either. The diagnostics that name a native
  copy say so.

#### What the device's agent sees

A remote-mode launch whose capture session selects a held account receives,
in the capture-session `201` answer, a `placeholder` descriptor with the
login's non-secret shape (`{"shape": "codex-chatgpt", "plan_type": "plus"}`
or `{"shape": "grok-oidc", "issuer": "https://auth.x.ai", "client_id": "…"}`).
The adapter writes a placeholder login in the agent's own format into a
**session-scoped** config directory (never the persistent AH-managed home,
whose lineage the device keeps for its own non-remote launches), and the
agent's credential variables are removed rather than set to the
placeholder, because Codex prefers `CODEX_API_KEY` over `auth.json` and an
API-key placeholder would send it to `api.openai.com` instead of the
ChatGPT backend:

- **Codex** (`CODEX_HOME/auth.json`): `auth_mode` `chatgpt`,
  `OPENAI_API_KEY` `null`, `tokens.refresh_token` and `tokens.account_id`
  `ah-proxy-managed`, `last_refresh` the launch time, and `id_token` and
  `access_token` unsigned JWT-shaped placeholders (header `{"alg":"none"}`,
  a non-empty literal signature segment) whose payload has `exp` one year
  ahead and, in the id token, the `chatgpt_plan_type` from the descriptor
  and no e-mail or user id. Codex parses these claims without verifying a
  signature, and refreshes only when the access token's `exp` is within five
  minutes, so it never refreshes proactively during a session. The proxy
  replaces `Authorization` and `ChatGPT-Account-ID` on every request, as it
  does today.
- **Grok** (`GROK_HOME/auth.json`): one `https://auth.x.ai::<client-id>`
  entry with `auth_mode` `oidc`, `key` an unsigned JWT-shaped placeholder,
  `refresh_token` `ah-proxy-managed`, `expires_at` one year ahead,
  `create_time` the launch time, and `oidc_issuer` / `oidc_client_id` from
  the descriptor (Q27).
- **The placeholder is never imported.** The managed-home re-import and the
  host-credential import treat a login whose refresh token is
  `ah-proxy-managed` as placeholder material, as they already treat a
  placeholder API key.

**The agent's own refresh never reaches the provider.** Both agents still
refresh after a `401`, and a future version could refresh earlier. The
remote proxy therefore intercepts the agents' token endpoint hosts,
`auth.openai.com` and `auth.x.ai`: they join the intercepted host set (so
the device relay forwards them to the proxy instead of tunnelling them
directly, and they join the CA's name constraints, Q26). On those hosts the
proxy:

- answers a refresh grant (`grant_type` `refresh_token`, JSON or
  form-encoded, on any path) whose refresh token is the placeholder itself,
  never forwarding it: it waits for a refresh of the session's held account
  that is in flight, then returns `200` `{"access_token": <new placeholder>,
"refresh_token": "ah-proxy-managed", "token_type": "Bearer",
"expires_in": <one year>}` (no `id_token`, which Codex keeps when absent).
  When the held account needs a login it answers `502` with the code of
  § Failure behaviour instead, never `400 invalid_grant`, because Codex
  caches an `invalid_grant` as a permanent failure and grok clears its
  credentials on one;
- refuses a refresh grant carrying any other refresh token with `403`
  `remote_proxy_device_refresh_token_refused`, without forwarding it: a real
  refresh token on a device is a copy that should have been retired, and the
  log entry names the device and account;
- forwards `GET` of the issuer's OpenID discovery document and JWKS without
  any credential (they carry none), rewriting a `token_endpoint` that names
  another host to a path on the issuer host, so the refresh stays on an
  intercepted host;
- refuses everything else (authorization, device-code and revocation
  requests) with `403` `remote_proxy_auth_host_refused`. A login is never
  performed through the proxy; it is performed on the proxy host.

**After an upstream `401`** (Q21): Codex's recovery first reloads
`auth.json`, finds it unchanged, and retries the request; that retry
already carries the refreshed token. Only a second `401` makes it send the
placeholder refresh grant. Grok refreshes and retries once. Either way the
retry is injected with the token the proxy's refresh committed.

#### Sync of held logins

- **`push` never uploads a held login.** `reconcile_registry_into_vault`
  skips an account with a holder record ("held by the LLM proxy; never
  synced"), with or without `--include-rotating`, and skips a retired
  account. A device's `push` also reads the proxy registration of its server
  (`GET /api/v1/llm-proxy/registration`) and refuses to seal an account
  named in `held_accounts` (`credential_held_by_llm_proxy`), so a stale copy
  on a device that never pulled the tombstone cannot be re-uploaded.
- **The vault object of a held login is a tombstone**: an
  `ah-registry-credential/v1` envelope with the account metadata, the holder
  record and no credential payload. `hold` writes it (replacing a previously
  sealed copy, so the relay keeps no ciphertext of the token).
- **`pull` never materializes a held login.** A tombstone retires the local
  copies of that account (§ Retiring the other copies; AH-owned copies only,
  native copies are reported with the instruction to move them away). A
  handover object (recognised by its `handover_` id) addressed to another
  device is skipped without trying to open it; one addressed to this device
  is left for `hold`.
- **The server records the holder.** The proxy adds `held_accounts` to its
  registration (`PUT /api/v1/llm-proxy/registration`): for each held login
  `{agent, account, holder_device, since, state, state_changed_at}`, where
  `state` is `ok`, `refreshing`, `refresh_unavailable`, `needs_login` or
  `reuse_detected`. Names and states only, never a token or a hash. The
  proxy pushes it again when a held login is added or removed or its state
  changes. `ah servers proxy status` prints it on any device.

#### Failure behaviour of held logins

| Condition                                                                                                                                 | Code                                               | Answer to the agent           | Account state         |
| ----------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------- | ----------------------------- | --------------------- |
| Refresh rejected: `invalid_grant`, `refresh_token_expired`, `refresh_token_invalidated`, a `401`, or an unrecoverable interrupted refresh | `remote_proxy_held_credential_needs_login`         | `502`                         | `needs_login`         |
| Refresh rejected as reuse (`refresh_token_reused`)                                                                                        | `remote_proxy_held_credential_reuse_detected`      | `502`                         | `reuse_detected`      |
| Provider unreachable, `5xx`, unparseable answer, interrupted refresh being retried                                                        | `remote_proxy_held_credential_refresh_unavailable` | `503` with `Retry-After`      | `refresh_unavailable` |
| Request to an auth host that is not a placeholder refresh or discovery                                                                    | `remote_proxy_auth_host_refused`                   | `403`                         | unchanged             |
| Refresh grant with a non-placeholder refresh token                                                                                        | `remote_proxy_device_refresh_token_refused`        | `403`                         | unchanged             |
| Held Codex or Grok account, CA without the auth hosts                                                                                     | `remote_proxy_ca_rotation_required`                | capture session refused `502` | unchanged             |
| Rotating login not held by this host                                                                                                      | `remote_proxy_rotating_credential_unsupported`     | `502` (unchanged)             | unchanged             |

- The provider's error code is classified as Codex classifies it
  (`classify_refresh_token_failure`): `refresh_token_reused` is reuse;
  `refresh_token_expired`, `refresh_token_invalidated`, a `401`, and `400`
  `invalid_grant` are permanent; anything else is transient. Grok reports
  rejections as a plain OAuth `invalid_grant`, which cannot tell reuse from
  other rejections, so it is `needs_login`. Reuse means another holder
  exists: its message tells the operator to look for a copy that was not
  retired, then re-authenticate.
- A permanent state stays until `ah credentials reauth <ACCOUNT>` on the
  proxy host replaces the login; the proxy does not refresh again with a
  rejected token. A transient state is retried on the next request, at
  most once per 30 seconds per account.
- **Where it surfaces.** The JSON body `{"error": "<code>", "message":
"..."}` returned to the agent (the message names the agent, the account
  and the fix, never a token); the capture-session refusal, which fails a
  launch before the agent starts with the code; the proxy's log, one
  `held credential refresh` event per refresh with the agent, account,
  outcome, code and duration (no token, no token hash); the holder record's
  `last_refresh_error` and the account `status` (`expired` for the permanent
  states), shown by `ah credentials list` and as the CREDENTIAL column of
  `ah credentials status` on the proxy host ("held, access ok 52m", "held:
  needs login (reuse detected)"); and `held_accounts` in
  `ah servers proxy status` on devices.

#### Rationale: how the agents refresh

Read from source at Codex revision `a9b0815167` (paths under
`third-party/codex/codex-rs/`):

- **Endpoint.** `login/src/auth/manager.rs`: `REFRESH_TOKEN_URL =
"https://auth.openai.com/oauth/token"`, overridable only by
  `CODEX_REFRESH_TOKEN_URL_OVERRIDE` (`refresh_token_endpoint`); no base-URL
  setting moves it. `request_chatgpt_token_refresh` posts JSON
  `{client_id, grant_type, refresh_token}` (`login/src/oauth/client.rs`,
  `OAuthClient::refresh`); `persist_tokens` stores only the returned fields
  and sets `last_refresh`.
- **Trigger.** `AuthManager::should_refresh_proactively`: the access
  token's JWT `exp` within `CHATGPT_ACCESS_TOKEN_REFRESH_WINDOW_MINUTES` (5);
  only when it has no parseable `exp`, `last_refresh` older than
  `TOKEN_REFRESH_INTERVAL` (8 days). The id token's `exp` is not used.
- **On `401`.** `UnauthorizedRecovery` (manager.rs): `Reload` (re-read
  `auth.json`, only when `tokens.account_id` matches, so the placeholder
  carries one), retry, then `RefreshToken`, retry, then the error. Callers in
  `core/src/client.rs`, `handle_unauthorized`.
- **Failures.** `classify_refresh_token_failure`: `refresh_token_expired`,
  `refresh_token_reused`, `refresh_token_invalidated`, else `Other`; a `401`,
  a non-`Other` reason or `400 invalid_grant` is permanent and is cached
  against the auth snapshot; other statuses are transient.
- **Parsing.** `login/src/token_data.rs`, `decode_jwt_payload`: three
  non-empty segments, payload base64url JSON, no signature check. An
  unparseable `id_token` makes `auth.json` fail to load, which Codex treats
  as signed out.
- **Precedence.** `load_auth`: `CODEX_API_KEY` from the environment wins over
  `auth.json`.
- **Logout.** `logout_with_revoke` revokes the refresh token
  (`login/src/auth/revoke.rs`).

Grok has no source in the workspace: grok 1.0.52 is a stripped,
closed-source binary. What follows comes from the `file.rs:line` tracing
labels and documentation embedded in it (crate `xai-grok-login`) and from
[3rd-Party-Agents/Grok-Build.md](3rd-Party-Agents/Grok-Build.md); the
real-binary checks in § Verification confirm what the design relies on:

- **Endpoint.** Issuer `https://auth.x.ai`; the token endpoint is discovered
  from `{issuer}/.well-known/openid-configuration` (`oidc/protocol.rs`);
  overridable by `GROK_OAUTH2_ISSUER` / `GROK_OIDC_ISSUER`. The default client
  id was not found in the binary; the stored entry's `oidc_client_id` is
  used.
- **Trigger.** A background task refreshes at `expires_at` minus
  `GROK_AUTH_EARLY_INVALIDATION_SECS` (default 300; `manager.rs`,
  `start_proactive_refresh`); on a `401` it refreshes and retries once
  (`recovery.rs`). No evidence that the JWT `exp` drives refresh.
- **Rotation.** Built for single-use refresh tokens: it re-reads
  `auth.json` under `auth.json.lock` before refreshing and adopts a sibling's
  token (`refresh/oidc_refresher.rs`, `manager/refresh_chain.rs`: "returning
  transient to avoid refresh token reuse"); after a permanent failure it
  clears the stored login (`manager.rs`, "cleared credentials after permanent
  refresh failure").

#### Verification

Integration tests the implementation must add. Items 1-3 are implemented in
`crates/llm-api-proxy/tests/remote_held_logins.rs`
(`two_devices_share_held_logins_over_many_refresh_cycles_without_reuse`,
`rejected_and_failed_refreshes_are_diagnosed`,
`upstream_401_refreshes_the_held_login_and_is_passed_through`,
`restart_mid_refresh_keeps_the_token_pair`, and
`rotating_logins_not_held_here_are_still_refused` for the Q10 refusal that
stays), with the device side covered by test clients until the placeholder
exists. In item 2, the `ah credentials list` / `status` display is covered by
unit tests (`list_labels_show_held_and_retired_accounts`,
`held_logins_show_their_custody_state_in_the_credential_column`), and
`ah servers proxy status` waits for `held_accounts`. Simulated providers are
justified in each test header, as the guidelines require: the real token
endpoints cannot be driven to reuse detection on demand. The simulators
(a Codex-style JSON token endpoint and a Grok-style OIDC issuer with
discovery and a form-encoded token endpoint, both reached through the
existing `serve-remote --route HOST=URL`) implement refresh-token rotation
with reuse detection: every refresh retires the presented token, and
presenting a retired one answers the provider's reuse error and revokes the
family. They count refresh grants per token family and log every refresh
token presented.

1. **Two devices, many refresh cycles, no reuse.** Codex-style and
   Grok-style held logins; two devices (separate state directories and
   device tokens) run concurrent requests through one proxy while the
   simulator's access tokens expire every few seconds, over at least five
   refresh cycles. No request fails, the simulator sees exactly one refresh
   per cycle and no reuse, and neither device's files, environment or argv
   ever contain a real refresh or access token (only the placeholder).
2. **Refresh failure is diagnosed.** The simulator rejects the refresh
   (`invalid_grant`, and separately `refresh_token_reused`): the agent's
   request gets `502` with `remote_proxy_held_credential_needs_login` /
   `..._reuse_detected`; a new launch fails at the capture session with the
   same code before the agent starts; `ah credentials list` / `status` on
   the proxy host and `ah servers proxy status` show the state; the proxy
   log has the event and no token. A transient `5xx` gives `503` with
   `Retry-After` and recovers on the next request.
3. **Restart mid-refresh keeps the pair.** The proxy process is killed
   (a) after the simulator rotated the token and the journal says
   `received`, and (b) after the request was sent and before an answer was
   written to the journal (the simulator holds its answer). After restart, (a) serves
   with the rotated pair and no further refresh; (b) retries once, and the
   test asserts both outcomes: the simulator had not processed the request
   (retry succeeds) and had processed it (`needs_login`,
   `interrupted_refresh`). The key file is never left torn or empty.
4. **Push and pull never carry a held login.** On a host with a held login,
   `ah credentials push` and `push --include-rotating` upload no object
   containing a token (the relay's stored ciphertext is opened with the vault
   key and checked); the tombstone is uploaded instead. A second device that
   still has a registry copy is refused by `push` with
   `credential_held_by_llm_proxy`, and its `pull` retires the copy (renamed,
   `status = "retired"`, nothing deleted) until `ah credentials remove`.
5. **The agent's own refresh never reaches the provider.** With the device's
   placeholder, a forced `401` makes the agent send its refresh grant; the
   proxy answers it, the simulator's token endpoint receives no request
   carrying the placeholder, and a refresh grant with a non-placeholder token
   is refused with `remote_proxy_device_refresh_token_refused` and not
   forwarded. Authorization and revocation requests to the auth hosts get
   `remote_proxy_auth_host_refused`.
6. **Handover.** `hold --on` from a device: refused while a session uses the
   account; without a terminal it changes nothing and lists the native copy;
   with confirmation it retires every copy, only the target device can open
   the handover object (another enrolled device's `pull` skips it), and
   `hold` on the proxy host takes custody and leaves a tombstone.
7. **Real binaries against the simulated provider.** Codex CLI and grok CLI
   launched in remote mode with a held account: each starts with the
   placeholder (Codex in ChatGPT mode, reaching the simulated
   `chatgpt.com/backend-api/codex`), completes requests across several
   proxy-side refreshes, recovers from a forced upstream `401` through its own
   recovery path, and never refreshes proactively. Grok's check also settles
   Q27 (whether the placeholder entry needs principal fields) and that it
   does not clear the placeholder after the proxy's refresh answer. When a
   binary is absent the test skips with a message naming it.

## Open Questions

- **Go clients on macOS.** Go ignores `SSL_CERT_FILE` on macOS, so Go-based
  agents need the CA in the user's login keychain trust settings or an
  agent-specific option. Which agents are affected is tracked in
  [3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md](3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md).

  _Resolved (Q11):_ an affected agent (`agy`) fails the launch on macOS
  with a diagnostic; a launch never modifies the keychain.

- **Subscription credentials.** Some subscription logins (OAuth refresh tokens)
  rotate on use. A proxy injecting them centrally must be their only user, or
  refresh-token reuse invalidates them on every device.

  _Resolved (Q10):_ the proxy refuses credentials that rotate on use
  (`remote_proxy_rotating_credential_unsupported`) until single-holder
  ownership is designed.

  _Resolved (Q10, amended 2026-10-22):_ resolved by **single-holder
  ownership** ([Planned Changes](#planned-changes), Q17-Q27). A rotating
  login that the proxy host **holds** (its registry entry carries a holder
  record naming this host) is refreshed by the proxy alone and injected per
  request. The refusal stays, unchanged, for every rotating credential the
  proxy host does not hold: an imported or pulled login that was never
  taken into custody, a login another device holds, a browser session, and
  every rotating kind holding is not defined for (Claude Code's interactive
  OAuth login, goose, Cline). Holding is defined for Codex ChatGPT logins
  and `grok login` OIDC logins only.

- **Who refreshes a held login, and how a crash is survived.**

  _Resolved (Q17):_ the proxy host's credential store owns a held login.
  The proxy refreshes it itself: one refresh in flight per account (an
  in-process single-flight plus the existing credential-file lock across
  processes), a write-ahead refresh journal written before the provider call
  and again with the provider's answer before the key file is replaced, and
  a recovery rule for each journal state after a restart
  ([§ Refreshing a held login](#refreshing-a-held-login)).

- **How a login reaches the proxy host.**

  _Resolved (Q18):_ by one new subcommand, `ah credentials hold <ACCOUNT>
[--on <DEVICE_ID>] [--server <NAME|URL>]` (`--server` as `push` has it).
  `add` and `import` were not extended instead: they acquire a login, while
  custody is a later, separate act on an existing account (it retires
  copies, writes tombstones and needs the target device's key), and a flag
  on them could not express the handover from another device. Run on the
  proxy host it takes custody of a login
  stored there (`ah credentials add` or `import` first). Run on the device
  that has the login, with `--on` naming the proxy host's vault device, it
  seals the login to that one device with the vault's existing X25519
  recipient wrapping, retires the device's copies, and uploads the sealed
  object for the proxy host to take
  ([§ How a login reaches the proxy host](#how-a-login-reaches-the-proxy-host)).
  `ah credentials add` on the proxy host followed by `hold` is the
  recommended path, because a fresh login has no other holder. Moving
  custody to another proxy host is the same handover run on the holder.

- **What happens to the other copies.**

  _Resolved (Q19):_ they are **retired**, never silently deleted. An
  Agent-Harbor-owned copy (registry key file, managed agent home) is moved
  to a `retired` name and marked so it is never projected, refreshed, pushed
  or imported; the operator removes it with `ah credentials remove`. A copy
  in the agent's own native location (`~/.codex/auth.json`,
  `~/.grok/auth.json`) is moved aside only after the operator confirms each
  file on a terminal; without a terminal `hold` changes nothing, lists the
  files and exits non-zero. `codex logout` must not be used to retire a
  copy: it revokes the refresh token at the provider
  ([§ Retiring the other copies](#retiring-the-other-copies)).

- **What the device's agent sees.**

  _Resolved (Q20):_ a placeholder login in the agent's own format, with a
  far-future expiry so the agent never refreshes proactively, and a
  placeholder refresh token that the proxy answers itself: the agent's token
  endpoint host (`auth.openai.com` for Codex, `auth.x.ai` for Grok) is
  intercepted by the remote proxy, and a refresh grant carrying the
  placeholder is answered with a new placeholder and never forwarded
  ([§ What the device's agent sees](#what-the-devices-agent-sees)).

- **Upstream `401` for a held login.**

  _Resolved (Q21):_ the proxy refreshes (or joins the refresh in flight) and
  passes the `401` to the agent, whose own recovery retries the request; the
  retry carries the new token. The proxy does not replay requests itself,
  because a streaming request body cannot be replayed.

- **Sync.**

  _Resolved (Q22):_ `ah credentials push` never seals a held login, with or
  without `--include-rotating`. Its vault object becomes a **holder
  tombstone** (no secret). `pull` never materializes a held login and retires
  local copies when it sees a tombstone. The Agent Harbor server records
  which accounts the proxy holds in the proxy's registration
  (`held_accounts`), so a device that never pulled the tombstone is still
  refused ([§ Sync](#sync-of-held-logins)).

- **Failure diagnostics.**

  _Resolved (Q23):_ new codes in the existing style:
  `remote_proxy_held_credential_needs_login`,
  `remote_proxy_held_credential_reuse_detected`,
  `remote_proxy_held_credential_refresh_unavailable`,
  `remote_proxy_auth_host_refused`,
  `remote_proxy_device_refresh_token_refused` and
  `remote_proxy_ca_rotation_required`, plus `credential_held_by_llm_proxy`
  on the CLI. They surface in the HTTP body returned to the agent, in the
  capture-session refusal that fails a launch before the agent starts, in
  the proxy's log, in `ah credentials list` / `status` on the proxy host and
  in `ah servers proxy status` on devices
  ([§ Failure behaviour](#failure-behaviour-of-held-logins)).

- **The interrupted refresh.**

  _Resolved (Q24):_ when a restart finds a journal that says a refresh was
  sent but no answer was recorded, the proxy retries once with the stored
  refresh token before serving the account. If the provider processed the
  lost request, the stored token is already retired and the retry fails, but
  the new token was lost with the crash and cannot be recovered any other
  way, so the retry costs nothing that was not already lost. A transient
  failure after the request was written (timeout, reset, `5xx`) is the same
  ambiguity and takes the same path; a rejection of that retry is reported
  as `needs_login` (`interrupted_refresh`), never as reuse.

- **Local use of a held login on the proxy host.**

  _Resolved (Q25):_ refused (`credential_held_by_llm_proxy`). A held login
  is never projected into an AH-managed agent home, because the agent there
  would refresh it too. Sessions on the proxy host use the proxy like any
  device (`[llm-proxy] url` pointing at it).

- **CA name constraints after an upgrade.**

  _Resolved (Q26):_ the auth hosts join the intercepted set, so they join
  the CA's name constraints. A proxy whose current CA predates that keeps
  serving everything else and refuses a capture session for a held Codex or
  Grok account with `remote_proxy_ca_rotation_required` until the operator
  runs `serve-remote rotate-ca`.

- **Grok placeholder shape.**

  _Resolved (Q27), to be confirmed by the real-binary test:_ grok is closed
  source, so whether grok 1.0.52 accepts a placeholder entry without
  principal fields cannot be read from code. The placeholder carries no
  personal fields; if the real-binary check shows grok needs them, the
  capture session supplies the held entry's non-secret principal fields
  (`principal_type`, `principal_id`, `team_id`) and never `email` or a
  name.

## Key Integration Tests

Implemented (the processes run on separate `127.0.0.1` ports rather than in
separate network namespaces, decision Q16):

- A device with a valid token runs an agent against a simulated provider
  through a remote proxy. The provider sees the real credential, and the
  agent's process environment contains only the placeholder
  (`e2e_remote_proxy_injects_server_credential_and_rejects_unauthenticated`,
  `crates/ah-cli/tests/remote_llm_proxy_e2e.rs`;
  `device_relay_keeps_token_out_of_child_env_argv_and_files`,
  `crates/llm-api-proxy/tests/device_relay.rs`).
- A request without a token, or with a revoked one, is rejected before any
  upstream connection (the same e2e test;
  `e2e_remote_proxy_revoked_device_token_rejected_before_upstream_connection`;
  `serve_remote_rejects_missing_and_unknown_token_before_upstream_connection`).
- A tampered certificate (fingerprint mismatch) fails the launch. A rotated CA
  is picked up on the next launch
  (`remote_proxy_ca_fetch_fails_closed_on_fingerprint_mismatch`, the wrong-pin
  phase of the first e2e test, `e2e_remote_proxy_rotated_ca_picked_up_on_next_launch`).
- A certificate for a host outside the name constraints, signed by the proxy CA, is
  rejected by the agent's TLS stack
  (`remote_proxy_ca_out_of_scope_leaf_rejected_by_agent_tls_stacks`,
  `crates/llm-api-proxy/tests/remote_proxy_ca.rs`: rustls, curl and Node.js).
- An unreachable proxy fails the launch with no direct provider request
  (`e2e_remote_proxy_unreachable_fails_launch_without_fallback`), and a
  recorded launch records the proxy and its capture session in the AHR
  session metadata
  (`e2e_remote_proxy_recorded_launch_records_and_joins_capture_session`).
- The default sandboxed launch (`ah claude` in the Linux namespace sandbox)
  routes the agent through the remote proxy, with the relay inside the
  sandbox (`e2e_remote_proxy_works_under_default_linux_sandbox`), and
  `--account` selects an account that exists only on the proxy host while an
  account the proxy does not have fails the launch before the agent starts
  (`e2e_remote_proxy_account_resolved_on_proxy_host`).
