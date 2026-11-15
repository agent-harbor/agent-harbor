# Identity and Credential Lifetimes

This spec sets how long Agent Harbor's identities and credentials live, how
each is renewed, and what happens when renewal cannot run. Every other spec
that states a lifetime follows it.

## 1. Operator decision (2026-11-10)

**Identities do not expire by default.** An identity expires only where an
expiry is configured, or where the expiry is inherent to a one-time
credential, such as a bootstrap token. Revocation is the way to end an
identity.

What triggered it: on 2026-11-10 nixos-ci-bare-001's executor identity, an
SVID with the default one-hour lifetime, expired. Renewal then ran only inside
a live QUIC connection to the hub. The hub was saturated and dropped that
connection, so renewal never ran, and the identity became terminal. The host
needed re-enrollment by hand. A slow or unreachable hub must never be able to
strand an executor.

## 2. Rules

1. **No expiry by default.** An identity is issued with no expiry unless an
   operator configured one for its kind. An X.509 certificate cannot omit its
   `notAfter`, so a certificate with no expiry carries
   `99991231235959Z`, the value RFC 5280 §4.1.2.5 reserves for "no
   well-defined expiration date"
   (`ah_executor_control_proto::svid_renewal::UNBOUNDED_NOT_AFTER_UNIX`).
   Nothing schedules a renewal for such a certificate.
2. **Revocation ends an identity.** Every identity this spec covers has a
   revocation path, and that path holds on every database backend. Removing
   an expiry never removes a revocation check. Revoking an executor revokes
   every serial it was ever issued, so a leaked SVID key is ended by revoking
   the executor. Renewing or re-enrolling does not end the older serials of
   an SVID that does not expire.
3. **Configured expiry does not depend on one live connection.** Where an
   identity has an expiry, its holder renews it over a path that works
   without the connection the identity authenticates. An executor renews its
   SVID over REST on schedule while it is connected, and again before every
   reconnect attempt. An expired identity whose renewal could not run is not
   presented: the server's TLS refuses it, so the holder backs off along its
   reconnect schedule and renews again on the next attempt instead of dialing.
4. **Expired but unrevoked is renewable.** An expired identity that was not
   revoked is renewed on reconnect, and does not become terminal. Only the
   identity's newest issuance may be renewed once it has expired: the key of
   an expired, superseded certificate renews nothing. An unexpired serial
   renews whether or not it is the newest (§3.4). An expired certificate
   whose renewal the server refused is never presented: the server's TLS
   refuses it. A daemon that can re-mint its own identity (an automatic
   enrollment, Executor-Enrollment.md §2.4.1) treats the refusal as final
   for that serial and re-mints under its rate limit. Any other holder still
   does not become terminal: it backs off along its reconnect schedule and
   asks again on each attempt, because the same refusal also answers causes
   the holder can remove, such as a client clock outside the proof's
   freshness window.
5. **One-time credentials keep their expiry.** A credential that is redeemed
   once, or that proves freshness, is bounded by design. Its expiry is what
   makes a copy of it worthless once it is used.
6. **Short-lived capabilities are not identities.** A token that a live
   identity mints on demand for one operation keeps a short lifetime: its
   holder can always ask for another.

## 3. Inventory

"Before" is the behavior up to 2026-11-10; "Now" is this spec's default.

### 3.1 Identities (no expiry by default)

| Identity                                                                                        | Before                                                                                               | Renewal                                                                                                                                                                        | When renewal could not run                                                                                                                                                       | Now                                                                                                                                                                                                                                           |
| ----------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Executor SVID (fleet and pool executors; `issued_svids` scope `executor`)                       | 1 hour (`enrollment::DEFAULT_SVID_TTL_SECS`)                                                         | `POST /api/v1/executors/enroll` with `method = "svid_renewal"`, two thirds into the lifetime, scheduled only inside a live QUIC connection (`enrollment_pool::renew_identity`) | Expired after an hour, refused at the handshake and at `Hello`, and refused renewal: terminal. Only a Fleet Connect `auto` row re-minted, using the user's login and mint budget | No expiry. With `platform.executor_svid_lifetime_secs` (`AH_EXECUTOR_SVID_LIFETIME_SECS`) set: renewed on schedule while connected and before each reconnect attempt, and an expired, unrevoked newest issuance is renewed (§2 rules 3 and 4) |
| Hub QUIC server leaf (the access point's own certificate, minted from the executor CA at start) | 30 days, never re-minted while the hub runs                                                          | Only a hub restart                                                                                                                                                             | A hub up for over 30 days would fail every executor's handshake                                                                                                                  | No expiry. The leaf is re-minted at every start                                                                                                                                                                                               |
| Executor CA (self-signed and persisted, or operator-supplied)                                   | Self-signed: rcgen's default validity (1975 to 4096). Operator-supplied: whatever the operator chose | None                                                                                                                                                                           | n/a                                                                                                                                                                              | Unchanged                                                                                                                                                                                                                                     |
| Device proxy token (`ahpx_…`)                                                                   | 90 days by default; 1 hour to 365 days when asked                                                    | The client issues a new one with the user's session when the cached token is within 5 minutes of expiry (`llm_proxy_client::TOKEN_EXPIRY_MARGIN`)                              | Remote-proxy launches needed a user session to get a new token                                                                                                                   | **Pending (§3.5):** no expiry unless `expires_in_seconds` is given. Until the schema change lands, the default stays 90 days                                                                                                                  |
| Proxy service token (`ahps_…`)                                                                  | No expiry unless `expires_in_seconds` is given                                                       | n/a                                                                                                                                                                            | n/a                                                                                                                                                                              | Unchanged                                                                                                                                                                                                                                     |
| API key (`ah server` API-key auth)                                                              | No expiry                                                                                            | n/a                                                                                                                                                                            | n/a                                                                                                                                                                              | Unchanged; removing the key revokes it                                                                                                                                                                                                        |

### 3.2 Bounded by design (keep their expiry)

| Credential                                                     | Lifetime                                                                                                                                                                  | Why it keeps an expiry                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| -------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Bootstrap token (`jwt_token` enrollment)                       | 10 minutes (`DEFAULT_BOOTSTRAP_TOKEN_TTL_SECS`; spec ceiling 15 minutes), single use                                                                                      | One-time credential (§2 rule 5): it is embedded in first-boot configuration that may be readable later                                                                                                                                                                                                                                                                                                                                                                                       |
| Bootstrap pickup token                                         | 5 minutes, single use                                                                                                                                                     | One-time credential                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| SVID renewal proof                                             | Signed within 5 minutes of the server's time (`SVID_RENEWAL_FRESHNESS_SECS`), spent once                                                                                  | A freshness window, not an identity: it bounds how long a captured proof can be replayed                                                                                                                                                                                                                                                                                                                                                                                                     |
| Proxy capture session (`llm-api-proxy` `CaptureSessionLimits`) | 24 hours idle (`--capture-session-idle-ttl`). **No maximum age** unless `--capture-session-max-age` is given (operator decision 2026-11-14; until then 7 days by default) | A per-launch handle, bounded to keep the proxy's table small; the device token behind it does not expire. A running relay opens a new session itself when its session closes (LLM-Request-Capture.md LRC-AREQ5), so the idle expiry never strands a live agent: the operator judged the idle limit and that renegotiation enough protection, and an age limit only ended sessions that were working (arch, 2026-11-14: a seven-day-old session lost, behind a relay that predates LRC-AREQ5) |
| Session-scoped SVID (per-session VM)                           | Its session's hard deadline (D5: launch plus `max_session_lifetime_secs`, 24 hours by default), or the configured SVID lifetime if that is earlier                        | A configured expiry: the session's deadline. Teardown also revokes it                                                                                                                                                                                                                                                                                                                                                                                                                        |

### 3.3 Short-lived capabilities (keep their expiry)

A live identity mints these on demand, so their expiry never strands anyone
(§2 rule 6): the recording-upload and session-import tokens (1 hour,
`RECORDING_UPLOAD_TOKEN_TTL`), session capabilities (15 minutes),
safety-controller capabilities (5 minutes), chat room and project invitation
tokens (15 minutes by default), pending email logins (5 minutes by default),
and hosted browser sessions (1 hour).

### 3.4 For the operator to confirm

These keep their expiry for now. Each needs an operator decision before it
changes:

- **API-key session tokens** (`handlers::api_key_session`): the access JWT
  lives 1 hour and the refresh JWT 30 days. Both are stateless, so their
  lifetime is the only bound on a leaked copy. Neither is an identity of its
  own: the API key behind them does not expire, and a client holding it
  exchanges it for a new session without any live connection. Proposed:
  keep.
- **Configured executor SVID lifetimes**: an operator who sets
  `executor_svid_lifetime_secs` gets renewal that survives disconnection
  (§2 rule 3) and expired-but-unrevoked renewal (§2 rule 4). With rule 4, a
  configured lifetime bounds how long a certificate is accepted at the
  handshake, but not how long the key behind it can renew. Only revocation
  ends the identity. Proposed: keep rule 4 as decided.
- **Superseded serials that do not expire.** A renewal or a re-enrollment
  leaves the older serial unrevoked, and with no expiry it stays accepted at
  the gateway, and renewable, until the executor is revoked. Ending it at
  renewal (revoking it, or refusing to renew any superseded serial) has a
  cost: a renewal the server committed but whose response the executor never
  received (a saturated server timing out) would leave the executor holding
  only the superseded serial. Rule 4 then refuses it, and the executor is
  stranded, which is the failure this spec exists to prevent. Making renewal
  idempotent per proof, or recording which serial a renewal replaced, would
  allow both. Proposed: keep the older serial live for now, and revoke the
  executor after a key leaks (§2 rule 2).

### 3.5 Pending work

- **Device proxy tokens without an expiry.** The `llm_proxy_tokens` table
  requires an expiry for every device token
  (`CHECK (kind = 'service' OR expires_at IS NOT NULL)`, on SQLite and
  PostgreSQL), and `LlmProxyTokenStore::insert_device_token` refuses a token
  without one. Issuing device tokens with no expiry by default needs a
  migration that lifts that constraint on both backends (on SQLite, a table
  rebuild) before `issue_device_token` changes its default. Until then the
  default stays 90 days, and a lapsed token is replaced with the user's
  session.
- **Capture sessions without a maximum age.**
  `CaptureSessionLimits::DEFAULT_MAX_AGE` is still 7 days, and
  `--capture-session-max-age` still requires a value. It becomes optional,
  with no maximum age when it is absent (LLM-Request-Capture.md §
  Capture-session bounds); a session reloaded after a restart is then judged
  by its idle time only. Relays started by a build without LRC-AREQ5
  (agent-harbor v0.6.16 and earlier) do not open a new session, so their
  agents still need a relaunch when a session closes.
- **Fleet Connect reconcile with a configured SVID lifetime.**
  `fleet::identity_material_is_usable` still treats an expired SVID as
  unusable, and its next pass mints a new one from the user's mint budget,
  instead of renewing. It should renew first.
- **Renewal before a reconnect waits for the server.** It runs ahead of each
  connect attempt, bounded by the enrollment HTTP client's timeout. During
  that wait a pause or reload is not seen. Its due check also uses the
  executor's clock, so an executor whose clock is far behind presents an
  SVID the server already considers expired.
- **Session-scoped rows without a deadline.** A session-scoped issuance
  recorded before `session_deadline` existed now renews into an SVID with no
  expiry. Its session's teardown still revokes it.
- **Rollout order.** An executor running a build without the renewal before
  reconnect still strands once its one-hour SVID expires while it is away,
  whatever the hub runs. Upgrade executors as well as the hub. A one-hour
  SVID issued before the upgrade renews once, even when expired, into one
  that does not expire.

## 4. Where this is implemented

- `ah_rest_server::enrollment::EnrollmentService::svid_lifetime_secs`
  (`None` by default) and `handlers::executor_enrollment::svid_lifetime_secs`.
- `ah_rest_server::config::PlatformConfig::executor_svid_lifetime_secs`.
- `handlers::executor_enrollment::handle_svid_renewal` and
  `rotate_svid_for_identity`: expired-but-unrevoked renewal of the newest
  issuance.
- `ah_cli::server::enrollment_pool`: renewal before each reconnect attempt,
  and no renewal timer for a certificate that does not expire.
- `ah_cli::agent::access_point::build_server_tls_from_shared_issuer_inner`:
  the hub's server leaf.
