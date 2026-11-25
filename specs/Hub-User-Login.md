<!-- cspell:ignore HUL goven -->

# Hub Access by User Login

Status: Approved (2026-11-18). The operator decided Q1 of § 7 and had the
recommendations of Q2–Q6 taken (relayed by `agent-upgrades`, 2026-11-18).
Implementation is on branch `hub-user-login`.

Related: [Self-Hosted-Fleet.md](Self-Hosted-Fleet.md) §3.1 and §3.2.1 (the
API-key login and the headless declared enrollment this spec narrows),
[Executor-Enrollment.md](Executor-Enrollment.md) §2.4 (automatic enrollment),
[CLI/login.md](CLI/login.md), [Configuration.md](Configuration.md)
§ _Connected Server Catalog_, [REST-Service/API.md](REST-Service/API.md),
[Identity-Lifetimes.md](Identity-Lifetimes.md),
[Credential-Threat-Model.md](Credential-Threat-Model.md) T7,
[Auto-Daemonization.md](Auto-Daemonization.md) AD-AREQ6,
[Hub-Trust.md](Hub-Trust.md).

## 1. Summary

Today every fleet host talks to its hub with a per-device API key (the
dotfiles' `[servers.macbook-2012] auth_mode = "api_key"` with
`keys/macbook-2012.apikey`): the key, or the session `ah login` exchanges it
for (Self-Hosted-Fleet.md §3.1), authorizes every call the host makes —
enrollment, the daemon's upstream connection, session listing and attach, the
credential vault, account limits, the remote LLM proxy's device tokens and the
session import.

The operator's rule separates the two roles. A device credential proves which
machine is asking and lets that machine **enroll**. Everything else is done
**as the user**, with a login session the user granted to that machine, and
what the call can see is what the user may see.

## 2. Operator decision (2026-11-18)

Verbatim, relayed by `main-manager` to `agent-upgrades`:

> I definitely expect all my fleet hosts to be logged in with the hub, and
> when you are logged it, I expect the credentials of the user to goven what
> is accessible, not the credentials of the device. Device credentials are
> only for enrolling with the hub, not for exercising any other API

## 3. Authoritative Requirements

Namespace `HUL`. Each requirement cites the decision of § 2.

### HUL-AREQ1: Device credentials authorize enrolment only `[status:approved]`

A device credential is a credential issued to one machine, not to a person:
a per-device hub API key (a named key of the hub's `AH_API_KEYS_DIR`,
Credential-Threat-Model.md T7), the session exchanged for one
(`POST /api/v1/auth/api-key/session` with such a key), a single-use executor
bootstrap token, and an executor SVID. A hub accepts a device credential only
on the enrolment endpoints of § 4.1 and refuses it everywhere else with
`403 {"code": "user_login_required"}`, whose message names the server and
`ah login --server <name>`, never the key. The refusal is the same whatever
the endpoint would have returned, so a device credential cannot probe what
exists.

- _Rationale:_ § 2, "Device credentials are only for enrolling with the hub,
  not for exercising any other API".
- _Observed:_ with the transition over (HUL-AREQ5), `ah session list --server
hub` on a host that holds only its device key fails with the message above,
  and the same host enrolls, connects its executor and reports
  `ah login status` row `login_required`.

### HUL-AREQ2: Every other call is authorized by the user's login session `[status:approved]`

Every hub endpoint not listed in § 4.1 is authorized by a **user login
session**: an access token whose subject is a user and which a user granted to
this machine (HUL-AREQ3), or a credential the user holds personally (§ 4.3).
What a call may read or change follows that user's permissions — the user's
own sessions, teams and organization roles — and never the device that sends
it. In particular the per-user daemon's upstream connection (direct-session
registration, recording upload, the `daemon-channel` reverse stream, account
limit batches) runs as the user logged in on the host.

On a single-user (OSS) hub the user is the deployment's owner, so a user
session sees every session of every host, with its prompt, working directory
and repository, which every daemon uploads to every hub it registers with
(AD-AREQ6 as amended by the operator on 2026-11-18, § 7 Q1).

- _Rationale:_ § 2: the credentials of the user, not the device, decide what is
  accessible.
- _Observed:_ two hosts logged in as the same user list the same set of
  sessions from the hub, with the same fields; a call carrying a device key or
  device session is refused (HUL-AREQ1).

### HUL-AREQ3: The operator logs each headless host in once, with the device-authorization grant `[status:approved]`

A host with no browser gets its user login by the device-authorization grant
([RFC 8628](https://www.rfc-editor.org/rfc/rfc8628)), which the hosted
platform already serves and `ah login --device-code` already drives. An OSS
hub serves the same endpoints:

1. On the host: `ah login --server <name>` (the device flow is auto-selected
   without a browser; `--device-code` forces it). The CLI calls
   `POST /api/v1/auth/device/code`, authenticated with the host's **device**
   credential (§ 4.1), so the hub knows and shows which enrolled machine asks.
   It prints the user code and the verification address, and polls
   `POST /api/v1/auth/device/token` at the interval the hub gives. The device
   code lives 10 minutes and is single use (Identity-Lifetimes.md §2 rule 5).
2. The operator approves it **as the user**, from a place where they are
   already the user: the hub's WebUI, or `ah login approve <user-code>
--server <name>` on a machine that holds a user login (or the owner's
   key). The approval shows the requesting device's name, its enrolment
   identity and the address the request came from, and the user confirms
   that it matches the host in front of them.
3. The host's poll returns the user session (access token, refresh token, the
   user's id). The CLI stores it in the session store as kind `user`
   (HUL-AREQ4) and pokes the daemon, which switches its upstream connection to
   it.

The approval is the only operator step. It is never performed headless: a
script that runs `ah login` on a fleet host shows the code to a person
(`fleet-campaign ask-creds` panes for this fleet) and waits.

`ah login` against a hub where this host already holds a user session that
the hub accepts is a no-op (exit 0, prints who is logged in), so re-running
it from activation scripts costs nothing and never shows a new code.

- _Rationale:_ § 2, "I definitely expect all my fleet hosts to be logged in
  with the hub".
- _Observed:_ a host with only its device key runs `ah login --server hub`,
  the operator approves the printed code on another machine, and the host's
  `ah session list --server hub` then succeeds.

### HUL-AREQ4: The host keeps its login, renews it unattended, and stops cleanly when it ends `[status:approved]`

- **Storage.** The session store (`{config-dir}/credentials/vault/session.json`,
  mode `0600`, keyed by server URL) holds the access and refresh tokens, kind
  `user`, the user id and the device it was granted to. Never the device key.
  (OS keychain storage: Q5.)
- **Lifetime.** The access token lives one hour. The refresh token is an
  identity in Identity-Lifetimes.md's sense: it does not expire unless the
  hub's operator configures a lifetime (`auth.user-refresh-lifetime`), and
  revocation ends it.
- **Renewal.** The daemon and every CLI command renew an expired or refused
  access token through `POST /api/v1/auth/token` (`grant_type=refresh_token`)
  as for today's OSS sessions; the new pair replaces the old one atomically.
  The refresh token rotates on every use; the hub accepts the previous one for
  60 seconds so that a CLI command and the daemon renewing at once do not log
  the host out.
- **Revocation.** `ah logout --server <name>` revokes the session on the hub
  (`POST /api/v1/auth/revoke`) before deleting it locally. The user lists and
  revokes the logins of every host from any of their logins:
  `ah login sessions --server <name>` and `ah login sessions revoke <id>`, and
  the WebUI. Revoking an executor (Executor-Enrollment.md) also revokes the
  user logins granted to that device.
- **When the login ends** (refresh refused: revoked, expired, user removed):
  the CLI fails with `user login for <server> ended: run ah login --server
<name>` and exit code 3. The daemon marks the server `login_required` in
  `ah servers status` and `ah login status`, logs it once, and sends **no
  further request** to that server with the dead session — no retry loop, no
  backoff schedule. It resumes when the session store gains a new session for
  that server (it watches the file) or on a `ReconcileFleet` poke. Device-only
  work (keeping the executor enrolled and connected, § 4.1) continues.

- _Rationale:_ § 2 (hosts stay logged in); a stalled login must be visible and
  must never spin.
- _Observed:_ revoking a host's login from another machine makes that host's
  `ah servers status` show `login_required` within one request, and its daemon
  log shows exactly one line for it.

### HUL-AREQ5: Existing `api_key` configurations keep working through a stated transition `[status:approved]`

The catalog gains `auth_mode = "login"`, with `device_key_file` naming the
device key used for enrolment and for starting a login:

```toml
[servers.macbook-2012]
url = "http://macbook-2012.local:39030"
auth_mode = "login"
device_key_file = "~/.config/agent-harbor/keys/macbook-2012.apikey"
```

An entry with `auth_mode = "api_key"` and `api_key_file` is read as
`auth_mode = "login"` with that file as its `device_key_file`, with one
warning per command naming the entry. `enroll = true` (Self-Hosted-Fleet.md
§3.2.1) stays valid with either spelling and keeps its meaning: the daemon
enrolls the host with the device key. It no longer signs the user in.

The hub enforces HUL-AREQ1 by a setting, `auth.device-credentials`:

| Value            | A device credential on a non-enrolment endpoint                                                            |
| ---------------- | ---------------------------------------------------------------------------------------------------------- |
| `legacy`         | Accepted, as today.                                                                                        |
| `warn` (default) | Accepted. The response carries `AH-Deprecation: user-login-required`; the hub logs it per device per hour. |
| `enrolment-only` | Refused (HUL-AREQ1).                                                                                       |

During `warn`, `ah` prints, once per server per day, that the host needs
`ah login --server <name>`, and `ah servers status` shows it. The default
becomes `enrolment-only` in the first release after the operator confirms that
every fleet host holds a user login (Q4); the date is recorded here when that
happens.

- _Rationale:_ the fleet must not lose its hub on the release that introduces
  the rule; the operator's hosts are moved one by one (dotfiles proposal).
- _Observed:_ a host with an unchanged `api_key` entry keeps working under
  `warn` and prints the notice; under `enrolment-only` it enrolls and is
  refused everything else.

## 4. Credentials by endpoint

### 4.1 Device credential (enrolment)

| Endpoint                                                                  | Credential                                         | Why it is enrolment                                                              |
| ------------------------------------------------------------------------- | -------------------------------------------------- | -------------------------------------------------------------------------------- |
| `POST /api/v1/auth/api-key/session` (device key)                          | Device key → a **device session** (scope `device`) | Starts enrolment and login; the session it returns is itself a device credential |
| `POST /api/v1/auth/token`, `grant_type=refresh_token` of a device session | Device session refresh token                       | Renews the above                                                                 |
| `POST /api/v1/executors/self-enroll`                                      | Device session                                     | Mints the executor's enrolment capability                                        |
| `POST /api/v1/executors/enroll` (redeem; `method = "svid_renewal"`)       | Bootstrap token / SVID renewal proof (unchanged)   | Redeems and renews the enrolment identity                                        |
| Fleet QUIC channel (`Hello`, heartbeats, placement, attach relay)         | Executor SVID (unchanged)                          | The enrolled executor's own channel; work on it is placed by a user (Q3)         |
| `POST /api/v1/auth/device/code` (new on OSS hubs)                         | Device key or device session                       | Asks the user to grant this device a login                                       |
| `POST /api/v1/auth/device/token` (new on OSS hubs)                        | The device code (single use)                       | Collects the granted login                                                       |
| `GET /api/v1/healthz`, `/readyz`, `/version`, `/openapi.json`             | None                                               | Public                                                                           |

### 4.2 User login session (everything else)

Among them, the ones a fleet host calls today with its device key:

| Endpoint                                                                            | Caller today                     |
| ----------------------------------------------------------------------------------- | -------------------------------- |
| `PUT /api/v1/sessions/{id}/direct`, `…/recording/append`, `…/finalize`              | Daemon upstream                  |
| `GET /api/v1/daemon-channel` and `POST /api/v1/daemon-channel/{id}`                 | Daemon upstream                  |
| `GET /api/v1/sessions…`, attach WebSocket, `ah session *`                           | CLI, WebUI                       |
| Account-limit batches and `account-limits/*`                                        | Daemon, CLI                      |
| Credential vault push/pull/sync                                                     | `ah credentials`, daemon         |
| Remote LLM proxy device-token issue/list/revoke (`ah servers proxy register`)       | Activation script, launches (Q2) |
| Session import upload (`ah session import --upload`)                                | Hourly import                    |
| `POST /api/v1/executors/bootstrap-token` (`ah executors mint-token`), executor list | CLI                              |
| `GET /api/v1/metrics/tokens?scope=fleet`                                            | Daemon (tray)                    |
| `POST /api/v1/auth/device/approve` (new), `auth/sessions` list/revoke (new)         | The approving user               |

### 4.3 The user's own credentials

The owner's key (`AH_API_KEY` / `AH_API_KEY_FILE`, the key a hub claim
returns) and a per-user key are the user's credentials, not a device's: they
authorize user calls directly, and exchanging one gives a `user` session. They
belong on the operator's own workstation, never on a fleet host. A key in
`AH_API_KEYS_DIR` is a device key (Q6).

## 5. Implementation outline

The server side (item 1) is implemented on `hub-user-login`; its exact wire is
in [REST-Service/API.md](REST-Service/API.md) § "Hub user login". The client
side (item 2) is implemented on the same branch; its command surface is in
[CLI/login.md](CLI/login.md) § "OSS hubs: logging the host in as the user".
What it does, item by item:

- The session store keeps a host's user login (kind `user`, the login id, the
  user id, the device name) in its own map beside the device session of the
  same hub (kind `oss_api_key`, which the fleet reconciler and the declared
  enrollment keep using for enrolment, § 4.1), so neither replaces the other.
  A login the hub refuses to renew (`login_revoked`, `login_expired`,
  `invalid_grant`) is kept and marked ended, so `ah login status` can say so
  and nothing presents it again.
- Every REST-backed command and the daemon's connection pool resolve a server
  to its user login first (renewed before expiry and on `401`, the rotated
  pair written atomically under the store's lock), then to the device session,
  then to the catalog key. An ended login stops resolution with
  `user login for <server> ended: run ah login --server <name>` (exit 3);
  it never falls back to the device.
- The daemon's pool parks a server as `login_required` when its login ended,
  or when the hub answers `403 user_login_required`: it logs one
  `upstream_server_login_required` line, stops handing out the server's client
  (so the upstream workers, the reverse stream and the account-limit batches
  send nothing), and waits without a timer until the session store file
  changes (polled by size and modification time) or `ReconcileFleet` is poked.
  The executor's enrolment and SVID channel do not go through this pool and
  continue.
- **Transition of `auth_mode = "api_key"` (HUL-AREQ5).** Such an entry is read
  as a login entry (its key file is the device key; `enroll = true` keeps its
  meaning, and the user login is preferred whenever one is stored), with one
  warning per command naming the entry. One difference from the text above
  is kept for the transition: a plain `ah login --server <name>` on an
  `api_key` entry still exchanges the key for the device session as before,
  so an unattended activation script does not block on an approval;
  `ah login --server <name> --device-code` asks for the user login through
  such an entry, and `auth_mode = "login"` always does.
- **What ends a login (HUL-AREQ4, Q2).** Every way a login ends goes through
  one function on the hub (`hub_login::end_logins`): its holder revoking it,
  its user revoking it from the list, the revocation of the executor its
  device key self-enrolled (the hub records which device key enrolled which
  executor, `hub_executor_devices`), and the removal of its device key from
  `AH_API_KEYS_DIR` (checked as the hub starts and on each use of the
  login). The login is marked revoked; the remote LLM proxy device tokens
  (`ahpx_`) issued with its access token, which record the login
  (`llm_proxy_tokens.login_id`), are revoked in the same transaction; and
  the connections its access tokens opened are closed: the gate tags each
  request an active login authorizes, ends its response body (SSE streams,
  the daemon channel) when the login is revoked, and every WebSocket handler
  (terminal attachments, the noVNC and handoff views, the ACP listener) runs
  its socket until then. The ACP WebSocket listener, which authenticates its
  own callers, applies the same gate as the REST router. Migration
  `20261124000200_hub_user_login_links`.
- The hub answers the WebUI's approval page: `device/approve` and
  `device/deny` accept its `{"userCode"}` body, and the verification
  address is the page's path, `/auth/device`.
- A reported prompt carries no control character but newline and tab: the
  hub refuses one that does (`400`, AD-AREQ6's other free-text fields already
  refused them), and the daemon strips them before sending.
- `ah server start` refuses to start when the configuration that sets
  `auth.device-credentials` exists but cannot be read, rather than starting
  at the default `warn`. `ah login approve` and `ah login sessions` make the
  hub's text inert before printing it.
- Not done:
  - the once-a-day notice that a host needs `ah login` when the hub
    answers with `AH-Deprecation: user-login-required` (HUL-AREQ5, `warn`),
    and the `login_required` row in `ah login status` without `--server` (the
    row is in `ah servers status` and in `ah login status --server <name>`);
  - approving from the OSS hub's WebUI. The page
    (`webui/app/src/routes/auth/device.tsx`) is wrapped in
    `PlatformOnly feature="auth"`, so an OSS hub's WebUI shows the upgrade
    notice there instead of the approval form; it does not ask the hub which
    device asks (`GET /api/v1/auth/device/grants/{user_code}`, which the hub
    serves) but shows only a `device_name` from its URL, which the hub's
    verification address does not carry; and it shows a request that is
    already decided or expired (`409 grant_not_pending`) as a retryable
    error rather than its "expired" state, which it gives only for `404` or
    `error: expired_token`. These are WebUI changes; the hub's side of the
    exchange is in place and tested over HTTP;
  - closing a connection that a revoked device _session_ (not a user login)
    opened; device sessions end by key removal at the next request only, as
    before this spec.

1. Server (`ah-rest-server`): classify each credential as `device` or `user`
   in `auth.rs` (`key_name` set → device; the device-session JWT carries a
   `scope = "device"` claim); one middleware gate over the router, with the
   § 4.1 allow-list in one table and `auth.device-credentials` deciding the
   rest. OSS device-authorization endpoints (`device/code`, `device/token`,
   `device/approve`), the pending-grant table, `auth/revoke`, `auth/sessions`.
2. Client (`ah-cli`): `SessionKind::User`; `ah login` against an OSS hub runs
   the device flow and uses the device key only for `device/code`;
   `ah login approve`, `ah login sessions`; catalog `auth_mode = "login"`,
   `device_key_file`, the `api_key` read-through; daemon upstream uses the user
   session, `login_required` state without retries.
3. Tests first, against the real server binary: a device key refused on a
   § 4.2 endpoint under `enrolment-only` and accepted with the deprecation
   header under `warn`; the device flow end to end (approve from a second
   `ah`); revocation stops the daemon's upstream without a retry storm;
   refresh rotation with a concurrent renewer. Each proven by reverting the
   change.

## 6. What this does not change

- The vault's own device enrolment (the UMK wrapped to a device keypair,
  Platform-Login-and-Credential-Sync.md § Device Enrollment and Trust) is a
  vault identity, not hub API access; it is unchanged.
- The hosted platform already uses user OAuth sessions for API calls; for it
  this spec only adds the refusal of device credentials outside § 4.1.

## 7. Decisions

Asked in `hub-user-login-questions.md` beside the workspace; answered
2026-11-18.

- **Q1 — decided by the operator, verbatim: "The fields should be uploaded
  to all hubs".** The hub withheld prompt, working directory and branch
  because of AD-AREQ6 (2026-10-31), not because of the device key. That rule
  is superseded: daemons upload the prompt, working directory and repository
  (URL, branch, commit) to every hub, whatever its trust level, served by the
  caller's user credentials ([Auto-Daemonization.md](Auto-Daemonization.md)
  AD-AREQ6, [REST-Service/API.md](REST-Service/API.md)
  `PUT /api/v1/sessions/{id}/direct`, [Hub-Trust.md](Hub-Trust.md)).
- **Q2 — recommendation taken.** Remote LLM proxy device tokens (`ahpx_`) are
  issued, listed and revoked with the user session; an issued token stays a
  capability the proxy accepts from that device. Revoking a host's user login
  revokes the tokens it issued.
- **Q3 — recommendation taken.** The executor's SVID channel stays
  device-authorized (§ 4.1): the work on it was placed by a user call.
- **Q4 — recommendation taken.** `warn` is the default from the release that
  ships this; the default becomes `enrolment-only` once the operator confirms
  every fleet host holds a user login. A hub may be set to `enrolment-only`
  explicitly before that.
- **Q5 — recommendation taken.** The `0600` session store file; the OS
  keychain later, where a daemon can unlock it without a person.
- **Q6 — recommendation taken.** Every key in `AH_API_KEYS_DIR` is a device
  key; the owner key (`AH_API_KEY` / `AH_API_KEY_FILE`, from the hub claim)
  is the user's own.
