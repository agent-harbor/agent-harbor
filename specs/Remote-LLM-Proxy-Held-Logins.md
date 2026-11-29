# Remote LLM Proxy: Single-Holder Ownership of Rotating Logins

> Part of the [Remote LLM Proxy](Remote-LLM-Proxy.md) specification: how the proxy host becomes the only holder of a
> rotating subscription login and refreshes it. How a login gets there and
> what happens to the other copies is in [Remote-LLM-Proxy-Held-Login-Custody.md](Remote-LLM-Proxy-Held-Login-Custody.md); what the
> device's agent runs with is in [Remote-LLM-Proxy-Placeholder-Logins.md](Remote-LLM-Proxy-Placeholder-Logins.md).

_Implementation status:_ ✓ the holder record and `retired` status
(`ah_credentials::HolderRecord`), the proxy's refresh of a held login with
its single-flight, lock, journal and recovery (`ah_credentials::held`), the
per-request lookup and the `401` refresh in `serve-remote`, the failure codes
of the proxy side, and their display in `ah credentials list` / `status`
(§ Holding a login, § Refreshing a held login, § Failure behaviour of held
logins; Verification 1-3), independent of how a login is taken into
custody (the holder record is the whole model). ✓ Taking custody through
the existing `add`, `import`, `push` and `pull` on the proxy's credential
store (`llm-proxy-store.json`, Q18 as revised), the handover object, the
retirement of copies and `remove` of retired copies, holder tombstones,
`credential_held_by_llm_proxy` on `push` and for a local launch (Q25),
`vault_device` / `vault_fingerprint` / `held_accounts` in the registration
and `ah servers proxy status` ([Remote-LLM-Proxy-Held-Login-Custody.md](Remote-LLM-Proxy-Held-Login-Custody.md) § How a login reaches the proxy host through
§ Sync of held logins; Verification 4 and 6, in
`crates/ah-cli/tests/held_login_custody_e2e.rs`). ✓ The device placeholder
(`ah_credentials::held_placeholder`, the capture-session `placeholder`
descriptor, the session-scoped configuration directory of
`ah-cli`'s `agent::remote_llm_proxy::held_placeholder`), the auth-host
interception (`llm_api_proxy::remote::auth_host`) and
`remote_proxy_ca_rotation_required` ([Remote-LLM-Proxy-Placeholder-Logins.md](Remote-LLM-Proxy-Placeholder-Logins.md) § What the device's agent sees;
Verification 5 and 7, in `crates/llm-api-proxy/tests/remote_held_logins.rs`
and `crates/ah-cli/tests/held_login_remote_launch_e2e.rs`). The real-binary
checks changed two details of the design, recorded in § What the device's
agent sees: the Codex placeholder carries the held login's ChatGPT account
id, and the grok placeholder entry carries a `user_id` (Q27).

## Problem

The logins a fleet most wants to share are subscription logins
whose refresh token rotates on every refresh, with reuse detection: a Codex
ChatGPT login (`auth.json`) and a `grok login`. A copy on two machines
breaks both, because the first refresh retires the token the other copy
still holds and the provider then reports reuse ("refresh token reused") and
may revoke the token family
([RFC 9700 §4.14.2](https://www.rfc-editor.org/rfc/rfc9700#section-4.14.2)).
Q10 therefore refuses them today. The fleet goal is that the proxy host is
the **only** holder of each such login, and devices hold only a device proxy
token and a placeholder.

## Scope

Holding is defined for the login shapes whose refresh behaviour
was read from the agents themselves
([Remote-LLM-Proxy-Placeholder-Logins.md § Rationale](Remote-LLM-Proxy-Placeholder-Logins.md#rationale-how-the-agents-refresh)): Codex ChatGPT
logins (`auth_mode` `chatgpt`), Grok OIDC logins (an
`https://auth.x.ai::<client-id>` entry), Amp OAuth (WorkOS) logins
([Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md) G6) and Claude Code's
claude.ai login (`claudeAiOauth`, decision Q40). Every other rotating
credential keeps the Q10 refusal.

## Holding a login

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
`remote_proxy_account_locked`), so custody refuses an `encrypted` account
([§ How a login reaches the proxy host](Remote-LLM-Proxy-Held-Login-Custody.md#how-a-login-reaches-the-proxy-host)). The refresh journal below is therefore no
weaker than the key file it sits next to. For a held account the source
answers the held-login code of § Failure behaviour recorded in
`last_refresh_error` when the entry's `status` is `expired`, rather than
`remote_proxy_account_inactive`, and `ah credentials reauth` on the proxy
host sets `status` back to `active` and clears `last_refresh_error`.
`retired` ([§ Retiring the other copies](Remote-LLM-Proxy-Held-Login-Custody.md#retiring-the-other-copies)) is a new `AccountStatus` value.

## Refreshing a held login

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
   a command taking custody or `ah credentials reauth` on the host), the existing credential-file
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
"presented_refresh_token_sha256", "response": {...}}`, the token fields of
   the answer.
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
account, and when custody is taken:

- `received`, and the stored refresh token is the one presented (or already
  the one received): the commit is re-applied (it is idempotent) and the
  journal removed. A crash after the answer arrived loses nothing.
- `received` with any other stored token: the login was replaced since (`ah
credentials reauth` or a new custody, which start a new token family);
  the journal is removed, never merged over the new login. `reauth` and
  custody also remove the journal themselves, under the lock.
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

## Failure behaviour of held logins

| Condition                                                                                                                                                                                                               | Code                                               | Answer to the agent           | Account state         |
| ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------- | ----------------------------- | --------------------- |
| Refresh rejected: `invalid_grant`, `refresh_token_expired`, `refresh_token_invalidated`, a `401`, or an unrecoverable interrupted refresh                                                                               | `remote_proxy_held_credential_needs_login`         | `502`                         | `needs_login`         |
| Refresh rejected as reuse (`refresh_token_reused`)                                                                                                                                                                      | `remote_proxy_held_credential_reuse_detected`      | `502`                         | `reuse_detected`      |
| Provider unreachable, `5xx`, unparseable answer, interrupted refresh being retried                                                                                                                                      | `remote_proxy_held_credential_refresh_unavailable` | `503` with `Retry-After`      | `refresh_unavailable` |
| Request to an auth host that is not a placeholder refresh or discovery                                                                                                                                                  | `remote_proxy_auth_host_refused`                   | `403`                         | unchanged             |
| Refresh grant with a non-placeholder refresh token                                                                                                                                                                      | `remote_proxy_device_refresh_token_refused`        | `403`                         | unchanged             |
| Held Codex or Grok account (or agy Google account), CA without its auth host                                                                                                                                            | `remote_proxy_ca_rotation_required`                | capture session refused `502` | unchanged             |
| Rotating login not held by this host                                                                                                                                                                                    | `remote_proxy_rotating_credential_unsupported`     | `403` (Q111)                  | unchanged             |
| agy Google login: Google rejected the refresh ([Google OAuth logins](Remote-LLM-Proxy-Google-Logins.md))                                                                                                                | `remote_proxy_google_login_needs_login`            | `502`                         | in memory only        |
| agy Google login: token endpoint unreachable, `5xx`, unparseable                                                                                                                                                        | `remote_proxy_google_login_refresh_unavailable`    | `503` with `Retry-After`      | in memory only        |
| Request to the identity host that is not the user-info lookup                                                                                                                                                           | `remote_proxy_identity_path_refused`               | `403`                         | unchanged             |
| Request to an injected host outside its allowlist (a credential-minting or account endpoint among others, Q42)                                                                                                          | `remote_proxy_path_refused`                        | `403`                         | unchanged             |
| A refusal decided from the proxy host's registry or configuration: no account, not found, inactive, locked, held secret missing, unsupported credential, provider not routed, host not served, no injection rule (Q111) | the refusal's code                                 | `403`                         | unchanged             |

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

## Verification

Integration tests of the implementation. Items 1-3 are implemented in
`crates/llm-api-proxy/tests/remote_held_logins.rs`
(`two_devices_share_held_logins_over_many_refresh_cycles_without_reuse`,
`rejected_and_failed_refreshes_are_diagnosed`,
`upstream_401_refreshes_the_held_login_and_is_passed_through`,
`restart_mid_refresh_keeps_the_token_pair`, and
`rotating_logins_not_held_here_are_still_refused` for the Q10 refusal that
stays), with the device side played by test clients. Item 5 is
`device_agent_refresh_is_answered_by_the_proxy_and_never_forwarded` (proxy
side, with test clients) and
`e2e_held_login_launch_writes_the_placeholder_and_scrubs_credentials`
(`crates/ah-cli/tests/held_login_remote_launch_e2e.rs`: the real `ah agent
start` launch path with a stand-in agent), plus
`held_logins_need_a_ca_that_permits_the_auth_hosts` for Q26; item 7 is
`e2e_real_codex_cli_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider`
and
`e2e_real_grok_cli_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider`
in the same file. In item 2, the `ah credentials list` / `status` display is covered by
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

Items 4 and 6 are in [Remote-LLM-Proxy-Held-Login-Custody.md § Verification](Remote-LLM-Proxy-Held-Login-Custody.md#verification), items 5
and 7 in [Remote-LLM-Proxy-Placeholder-Logins.md § Verification](Remote-LLM-Proxy-Placeholder-Logins.md#verification).

## Decisions

Resolved open questions of this part. The index of every decision
(Q1-Q44) is in [Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions).

- **Subscription credentials.** Some subscription logins (OAuth refresh tokens)
  rotate on use. A proxy injecting them centrally must be their only user, or
  refresh-token reuse invalidates them on every device.

  _Resolved (Q10):_ the proxy refuses credentials that rotate on use
  (`remote_proxy_rotating_credential_unsupported`) until single-holder
  ownership is designed.

  _Resolved (Q10, amended 2026-10-22):_ resolved by **single-holder
  ownership** ([single-holder ownership](#remote-llm-proxy-single-holder-ownership-of-rotating-logins), Q17-Q27). A rotating
  login that the proxy host **holds** (its registry entry carries a holder
  record naming this host) is refreshed by the proxy alone and injected per
  request. The refusal stays, unchanged, for every rotating credential the
  proxy host does not hold: an imported or pulled login that was never
  taken into custody, a login another device holds, a browser session, and
  every rotating kind holding is not defined for (goose, Cline). Holding
  is defined for Codex ChatGPT logins and `grok login` OIDC logins, and since
  then for Amp OAuth logins (G6) and Claude Code's claude.ai login (Q40).

- **Who refreshes a held login, and how a crash is survived.**

  _Resolved (Q17):_ the proxy host's credential store owns a held login.
  The proxy refreshes it itself: one refresh in flight per account (an
  in-process single-flight plus the existing credential-file lock across
  processes), a write-ahead refresh journal written before the provider call
  and again with the provider's answer before the key file is replaced, and
  a recovery rule for each journal state after a restart
  ([§ Refreshing a held login](#refreshing-a-held-login)).

- **Upstream `401` for a held login.**

  _Resolved (Q21):_ the proxy refreshes (or joins the refresh in flight) and
  passes the `401` to the agent, whose own recovery retries the request; the
  retry carries the new token. The proxy does not replay requests itself,
  because a streaming request body cannot be replayed.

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

- **Which agents a held login serves.** OpenCode signs in to ChatGPT with
  Codex's own OAuth client, and to SuperGrok with the grok CLI's
  ([OpenCode.md § Credentials](3rd-Party-Agents/OpenCode.md#credentials)),
  so the tokens are interchangeable between the two agents.

  _Resolved (Q39, 2026-10-23):_ a held login belongs to a **provider-level
  login family**, not to one agent. One held ChatGPT account on the proxy
  host serves both `codex` and `opencode` sessions, and one held `grok
login` OIDC account serves both `grok` and OpenCode's SuperGrok login: the
  proxy's account-agent match treats each of these login kinds as serving
  both agents. Importing an OpenCode ChatGPT (or SuperGrok) login creates or
  joins that family on the proxy host and retires OpenCode's local copy
  exactly as a Codex (or grok) import retires its own (Q19). Rationale:
  single-holder custody means one refresh family per login; a second family
  per subscription, one per agent, gains nothing and doubles the
  device-side retirement work. Selection and rollover
  ([Account selection](Remote-LLM-Proxy-Account-Selection.md)) then count
  load and limits per account across both agents, which is what the
  provider meters.

  _Amended (Q57, 2026-10-25):_ Goose's `chatgpt_codex` and `xai_oauth`
  providers sign in with the same two clients, so the families serve `goose`
  sessions too; `ah credentials import goose` on the proxy's store takes
  Goose's login into custody and retires its `tokens.json`
  ([Remote-LLM-Proxy-Goose-Qwen-Copilot.md § Goose's ChatGPT and SuperGrok logins](Remote-LLM-Proxy-Goose-Qwen-Copilot.md#gooses-chatgpt-and-supergrok-logins-decision-q57)).

- **Claude Code's claude.ai login** (`specs/Remote-LLM-Proxy-Coverage.md`
  G2). Claude Code's interactive subscription login (`claudeAiOauth` in
  `~/.claude/.credentials.json`; on macOS the login Keychain item
  `Claude Code-credentials`) was refused as rotating: holding was not
  defined for it, so only API keys and minted setup tokens were served.

  _Research (Claude Code 2.1.300, the bundle's own code):_ the refresh is a
  JSON `POST https://platform.claude.com/v1/oauth/token` (`TOKEN_URL` since
  at least 2.1.77; `console.anthropic.com` before that) with
  `grant_type=refresh_token`, the refresh token, client id
  `9d1c250a-e61b-44d9-88ed-5944d1962f5e` and the login's scopes. The answer
  carries `access_token`, `expires_in`, `scope` and a `refresh_token`
  (Claude Code keeps the old one only if the answer omits it), and the
  refreshed token is single-use: refreshing invalidates every other holder
  of the previous value
  ([Credentials-Management.md § Claude Code](Credentials-Management.md#claude-code-an-independent-setup-token-never-the-interactive-oauth-credential)).
  Whether a reused token revokes the whole family is not documented, so
  reuse is treated as for grok (`invalid_grant`, the login needs a new
  login). Claude Code refreshes when `expiresAt` (milliseconds) is at most
  five minutes away and after a `401` (it first re-reads its store in case
  another process refreshed); `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_AUTH_TOKEN`
  and `ANTHROPIC_API_KEY` take precedence over the stored login. Its store is
  `.credentials.json` of its secure-storage directory
  (`CLAUDE_SECURESTORAGE_CONFIG_DIR`, else `CLAUDE_CONFIG_DIR`, else
  `~/.claude`, honoured since at least 2.1.146) on Linux, and on macOS the
  Keychain item `Claude Code-credentials` (with `-<first 8 hex of the
directory's SHA-256>` appended when either variable is set), falling back
  to that file.

  _Resolved (Q40, 2026-10-24):_ Claude Code's claude.ai login is a **held
  login** (`HeldLoginShape::ClaudeAiOauth`), with the machinery of Q17-Q27
  unchanged:
  1. **Custody** through `ah credentials add` / `import claude` on the
     proxy's store. The copy retired is the `claudeAiOauth` entry of
     Claude Code's `.credentials.json` (the file's other logins,
     `mcpOAuth`, stay; a file holding nothing else is renamed). On **macOS**
     custody is refused, naming why: the login is in the Keychain, which
     Agent Harbor never modifies, so Claude Code's own copy would stay live.
  2. **Refresh** on the proxy host with Claude Code's own grant (JSON,
     its client id, the login's recorded scopes), due at `expiresAt` minus
     five minutes; the answer is merged as Claude Code stores it
     (`accessToken`, `refreshToken`, `expiresAt` in milliseconds, `scopes`
     from `scope`; the plan fields stay).
  3. **Placeholder** in Claude Code's own format: a `claudeAiOauth` with a
     placeholder access token, refresh token `ah-proxy-managed`,
     `expiresAt` a year ahead, the held login's scopes, `subscriptionType`
     and `rateLimitTier` (descriptor `{"shape": "claude-ai-oauth", …}`), in
     `.credentials.json` of a session-scoped directory named by
     `CLAUDE_SECURESTORAGE_CONFIG_DIR`. That variable moves only the login
     store, so Claude Code keeps its configuration, settings and transcripts
     in the managed home, and on macOS it names a Keychain item no other
     login uses, so Claude Code falls back to the file. Rejected:
     `CLAUDE_CODE_OAUTH_TOKEN` (the setup-token path). Claude Code treats such
     a token as inference-only with no plan and no refresh, so a `401` could
     not be recovered and the plan-dependent defaults would be lost.
  4. **The agent's own refresh never reaches the provider.**
     `platform.claude.com` joins the auth hosts: the proxy answers the
     placeholder refresh itself, with the held login's `scope` (Claude Code
     stores the answer's scopes, and without `user:inference` it would leave
     subscription mode). It refuses every other request there. The host is
     **session-scoped** (it is also the Claude Console and the OAuth
     authorization pages, which every other session reaches directly) and an
     optional CA host: a CA from before G2 refuses a held Claude login with
     `remote_proxy_ca_rotation_required` (Q26). The launch also removes
     `CLAUDE_CODE_CUSTOM_OAUTH_URL`, `CLAUDE_CODE_OAUTH_CLIENT_ID`,
     `CLAUDE_CODE_OAUTH_SCOPES`, `CLAUDE_CODE_OAUTH_REFRESH_TOKEN` and the
     credential file-descriptor variables, each of which would move the
     login or its refresh elsewhere.
  5. **Selection and rollover** (Q33-Q38) apply unchanged: a held Claude
     login is one more `claude` account. API keys and setup tokens are still
     served without custody.

  Rationale: the login rotates, so only a single holder can keep it alive
  across a fleet (Q10). Running the device's Claude Code on its own
  subscription login, rather than on a setup-token stand-in, keeps the
  behaviour of a real subscription session, including the `401` recovery.

- **Credential minting through injection.** The proxy presents a held
  login's access token (and every other credential it serves) to the hosts
  that credential belongs to. Presented on any path there, it serves more
  than the agent's turns. The bearer that serves Claude Code's
  `POST /v1/messages` also serves
  `POST api.anthropic.com/api/oauth/claude_cli/create_api_key`, which
  answers with a new, durable API key. A device could then keep a credential
  minted from the held login, and the single holder (Q17) and the rule that
  devices hold only placeholders (Q20) would no longer hold. Other providers
  have the same kind of endpoint: OpenAI's admin and project API keys
  (`/v1/organization/...`) and realtime client secrets, Cursor's
  `/auth/exchange_user_api_key`, Amp's `createAccessToken`,
  `createGitAccessToken` and `mintPortalLoginURL`, Anthropic's
  trusted-device enrollment, and the billing, plugin-install and
  organisation endpoints, which change the account.

  _Resolved (Q42, 2026-10-24):_ every injected host has an **allowlist** of
  the requests (method and path) that the agents the proxy serves send there
  for inference and for the normal operation of a session. Every other
  request is refused `403` `remote_proxy_path_refused` before any credential
  is looked up, and nothing is forwarded. Every credential kind is covered,
  held or not: an API key cannot mint another key on most hosts, but
  billing, organisation and file endpoints should not receive it either.
  The path matched is the one the provider receives, with dot segments
  resolved; a path with `%`, `\`, `;` or an empty segment matches nothing.
  Two hosts multiplex operations on one path, so their allowlists are of
  operations. Amp's `POST /api/internal?<method>` needs both the query's
  method and the body's `"method"` on a list of the 40 session methods Amp
  0.0.1792022479 calls (of the 117 it calls in all). The Cloud Code API
  (agy's Google login, not held, Q32) allows its `/v1internal:` namespace
  less the methods that mint, list or revoke device credentials or write
  settings, because agy adds methods between releases and no agy 1.4 binary
  was available to observe. The allowlists, their evidence and the endpoints
  refused are in
  [LLM-Request-Capture.md § Remote proxy service](LLM-Request-Capture.md#remote-proxy-service-llm-api-proxy-serve-remote)
  ("Path allowlist"). An allowlist was preferred to a denylist of known
  minting endpoints because a provider's next endpoint is not known to be
  harmless. It costs a refusal of any new endpoint an agent starts calling,
  which the agent sees as `403` with the code and which the real-binary
  checks are there to catch.

- **grok's session reports and context snapshot.** A macOS device running
  grok 1.0.70 on a held SuperGrok login (a host-home `ah grok -- -p hi`) found
  the proxy refusing requests on both xAI hosts. grok 1.0.52 and 1.0.70
  send them whenever their product telemetry is on, which a real SuperGrok
  account's settings turn on (measured with the real binaries against the
  rotating-provider simulator, 2026-10-29, `GROK_TELEMETRY_ENABLED=1`):
  `POST cli-chat-proxy.grok.com/v1/sessions/<id>/signals` (the session's
  counters, at start, periodically and at exit),
  `POST cli-chat-proxy.grok.com/v1/sessions/<id>/turn-deltas` (one per
  turn) and `POST api.x.ai/v1/tokenize-text` (three per session: the
  context snapshot counts the tokens of the system prompt, the tools and
  the project's `AGENTS.md`). The allowlist had none of them.

  _Resolved (Q100, 2026-10-29):_ the three are on the allowlist, exactly
  (`*` is the session id; no other method, no deeper path, none of the
  session service's other requests). They carry the session's credential
  like every allowlisted request on those hosts: a held `grok login`'s
  access token, which is what grok itself presents there, or an xAI API
  key. None of them can mint a credential or change the account: the
  reports are counters, and the tokenizer generates nothing. The
  tokenizer is **not inference**: the capture does not record it as a model
  request. Like every forwarded request, its answer still feeds the
  account's limit observations and health (Q95), so a `401` to the held
  token there counts as the account's, and a fault there is handled like a
  fault to any other allowlisted request (detour, switch, and the switch
  coordinator's answer, Credential-Switching Q1); grok skips a failed
  tokenizer or report request and does not retry it, so an M1′ switch
  ordered from one has no retry to judge its adoption by. A refused request is still
  answered `403 remote_proxy_path_refused` at once; its body now also names
  the request (`host`, `method`, `path`, no query), so the agent's error and
  the operator's report say which request the allowlist lacks. grok treats
  that answer as final: a refused turn ends `grok -p` at once ("API error
  (status 403 Forbidden): remote_proxy_path_refused"), and a refused report
  or tokenizer call is logged and skipped. The refusals therefore did not
  hang the session in any measured run (HTTP/1.1 and HTTP/2, request bodies
  larger than the stream window included); the hang the device showed is
  not explained by them and stays open in
  [Grok-Build.md § Remote LLM proxy requests](3rd-Party-Agents/Grok-Build.md#remote-llm-proxy-requests).

- **Which model a device's OpenCode runs on a held login.** A macOS device
  (a host-home `ah opencode -- -p hi`, enrolled in remote mode) found the proxy
  selecting a held ChatGPT login for OpenCode (Q39) and OpenCode then
  sending its turn to the OpenCode Zen gateway, where the proxy does not
  present that account: `502` (`account … is not presented to
opencode.ai`), surfaced only by the one-shot silence watchdog after
  about two minutes. OpenCode's placeholder login (`OPENCODE_AUTH_CONTENT`)
  makes its provider usable but does not choose a model. OpenCode 1.19 takes
  its configured `model`, else the first `model.json` recent whose provider
  is usable, else a model of the first usable provider in its catalogue
  order. Agent Harbor's model policy left any configured or remembered model
  to OpenCode, and on a configuration without one named an `openai/` model
  only when `OPENAI_API_KEY` was exported, a variable a held-login launch
  then removes from OpenCode's environment: the policy ran before the
  session's login was known. So the outcome depended on the operator's own
  OpenCode files (a host-home launch reads them) and environment. Reproduced
  with the real OpenCode 1.19.4: an `opencode.json` choosing
  `opencode/big-pickle` sent the turn to `opencode.ai`, which the proxy
  refused (`502`). The Linux hosts that passed presumably had no such choice,
  or an exported OpenAI key.

  _Resolved (Q106, 2026-10-29):_ a remote-mode OpenCode whose capture
  session carries a placeholder login runs a model of **that login's
  provider**, the key it is filed under in `OPENCODE_AUTH_CONTENT`: `openai`
  for a held ChatGPT login, `xai` for a held SuperGrok login, `opencode`,
  `opencode-go` or `github-copilot` for an OpenCode key, and `openai`,
  `anthropic` or `google` for an OpenCode account that is that provider's API
  key (`PlaceholderDescriptor::opencode_provider`). In order:
  1. An explicit model stands: Agent Harbor's `--model`, or `--model` / `-m`
     after `--`. It is the operator's word, even when it names another
     provider (the proxy then refuses it, as before).
  2. The model OpenCode would choose itself stands when it is on that
     provider: the effective configured `model` (`OPENCODE_CONFIG_CONTENT`,
     the working directory's `opencode.json(c)`, `OPENCODE_CONFIG`, the
     global configuration files), else the first `model.json` recent whose
     provider the session can use (the login's, or the keyless Zen).
  3. Otherwise the launch passes `--model <provider>/<built-in model>`
     (the one exception to [Model-Selection.md](Model-Selection.md);
     `AH_MODEL_DEFAULT_<PROVIDER>` overrides the built-in name) for `openai` and `xai` (and `anthropic` and `google`,
     should a login of theirs be served to OpenCode). The gateways and
     Copilot have no policy model, so OpenCode's own choice stands; on a
     fresh configuration with only a Zen key that is a Zen model.

  The choice is made from the launch's arguments and files only, and is
  platform-independent: OpenCode reads the same XDG paths on macOS as on
  Linux (`~/.config/opencode`, `~/.local/state/opencode`, or the
  `XDG_CONFIG_HOME` / `XDG_STATE_HOME` the launch has). Nothing is written to
  OpenCode's configuration.

  _Amended (2026-11-02):_ the rule applies to every OpenCode account. An
  `opencode` account that is a provider API key (`openai` or `anthropic`;
  `ah credentials import opencode` stores them, and a `google` key too, which
  the remote proxy does not serve to OpenCode because it routes no Google host
  for it, `remote_proxy_provider_not_routed`) now also carries an
  `opencode-key` descriptor naming that provider, so the device's OpenCode
  runs with that provider's placeholder entry alone and the launch passes
  `--model <provider>/<built-in model>` as for a held ChatGPT login (the one
  exception to [Model-Selection.md](Model-Selection.md)). Before, such a
  session carried no descriptor: the device's OpenCode ran with the
  placeholder keys of every provider and chose its own model, and a configured
  or remembered Zen model was sent to `opencode.ai`, where the proxy refused
  it. The status of that refusal is decision Q111.

- **Which status a policy refusal is answered with (decision Q111,
  2026-11-02).** Until Q111 every `InjectionError` but the transient kinds
  was answered `502 Bad Gateway`, on a `CONNECT` and on a base-URL request
  alike, and an agent took it for a bad hop and retried: a device's OpenCode
  whose account did not serve `opencode.ai` (the FC4 failure behind Q106)
  retried the `CONNECT` silently until the one-shot silence watchdog stopped
  it, 116 s in, and a session bound to a single-provider account whose child
  tools inherit `HTTPS_PROXY` filled the proxy host's journal with hundreds of
  refusals a minute. RFC 9110 §15.6.3 defines `502` as "received an invalid
  response from an inbound server", which a decision the proxy makes from its
  own registry is not; §15.5.4 defines `403` as "understood the request but
  refuses to fulfill it".

  _Rule._ A refusal the proxy decides from the proxy host's own registry and
  configuration, before any upstream contact, is **final** and answered
  `403 Forbidden` with the JSON body `{"error": "<code>", "message": "..."}`:
  `remote_proxy_no_account`, `remote_proxy_account_not_found`,
  `remote_proxy_account_inactive`, `remote_proxy_account_locked`,
  `remote_proxy_rotating_credential_unsupported`,
  `remote_proxy_held_credential_missing`,
  `remote_proxy_unsupported_credential`, `remote_proxy_provider_not_routed`,
  `remote_proxy_host_not_served_by_account` and
  `remote_proxy_no_injection_rule`, beside the `403`s that already existed
  (`disjoint-repository-llm-policy`, `remote_proxy_path_refused`, the
  auth-host and identity-path refusals). Retrying changes nothing until an
  operator acts on the proxy host, and `403` says so. Unchanged: the
  transient kinds stay `503` with `Retry-After`
  (`..._refresh_unavailable`, `..._exchange_unavailable`); a provider's
  verdict on the account's credential, which the proxy relays rather than
  decides, stays `502` (`..._needs_login`, `..._reuse_detected`,
  `remote_proxy_google_login_needs_login`, the Cursor key rejected or login
  expired; the status table above), as does
  `remote_proxy_credential_store_unavailable` (a fault of the proxy host that
  a retry may find cured) and the capture-session refusal
  `remote_proxy_ca_rotation_required`, which fails a launch before its agent
  starts. The device relay passes the status and body on verbatim (Q104), so
  the agent sees the proxy's answer, and `ah` prints the relay's refusals on
  its stderr when the agent exits.

  _Which agents it makes fail fast (measured with the real binaries and a
  stand-in proxy answering every `CONNECT` with one status)._ OpenCode 1.19.4
  (`opencode run`, `openai/gpt-5.5` on a placeholder key): `502` is retried
  with backoff, 9 `CONNECT`s to `api.openai.com` over 66 s, before
  `Error: Proxy refused to open a tunnel: 502 Bad Gateway`; `403` is retried
  once, 2 `CONNECT`s in 4.8 s, before `Error: Proxy refused to open a tunnel:
403 Forbidden`. So a one-shot OpenCode on a mismatched account now ends in
  seconds, not at the watchdog, and the proxy's log shows one or two
  refusals per turn. Claude Code 2.1.312 retries a `CONNECT` `403` as it
  retries a `502` (Q104), so Q111 does not change what it does; its policy
  refusals are rare, because its capture session already fails at launch for
  an account the proxy cannot present. The other agents were not measured.
  The tests: `remote_policy_refusals_are_final_4xx`
  (`crates/llm-api-proxy/tests/remote_injection.rs`) for the statuses and
  codes, and `e2e_real_opencode_reports_a_refused_account_at_once`
  (`crates/ah-cli/tests/held_login_remote_launch_e2e.rs`) for the real
  OpenCode on a held ChatGPT login with an explicit Zen model.
