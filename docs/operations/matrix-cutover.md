# Matrix production cutover runbook

This runbook is the operational guide for installing the **Agent
Harbor** Matrix integration against a real Matrix homeserver
(matrix.org, a self-hosted Synapse/dendrite/conduit, or an EMS-hosted
instance) and verifying the end-to-end inbound `m.room.message` →
mention detection → agent invocation → outbound reply path on
production infrastructure.

It doubles as the verification artifact for the Matrix-Channel M3
milestone's `matrix_e2e_real_homeserver_canary` entry (a manual,
operator-driven test — there is no corresponding automated test, by
design: M1-M3 ship hermetic dendrite-subprocess coverage, and the
production cutover is the one path that exercises a real federated
Matrix network).

Audience: Agent Harbor operators / SREs. Assumes familiarity with the
AH server configuration model, the Matrix Client-Server API (login,
sync, room state, invitation flow), and basic homeserver
administration on the target platform.

## 1. Prerequisites

- An AH server with outbound HTTPS reachability to the target
  homeserver. Most Matrix homeservers listen on `:443` or `:8448`;
  matrix.org's client API is on `:443` (the federation port `:8448` is
  not used by AH — the bot is a regular client).
- `chat_org_installs`, `chat_user_bindings`, `chat_room_bindings`,
  `start_token_uses` migrations have run (sanity-check via `sqlite3`
  or `psql`).
- The dendrite subprocess used by the test fixture is **not** the
  production target — cutover always lands on a real Matrix
  homeserver or a hardened private deployment.
- A stable localpart for the bot (3-32 ASCII alphanumerics + `-_.`).
  Many homeservers reserve localparts prefixed with `@_` for
  appservice-only namespaces; check the homeserver's policy. The
  full mxid takes the form `@<localpart>:<server_name>` —
  `@ahbot:matrix.example.com` is a typical production handle.

### 1.1 E2EE caveat — read first

**Matrix v1 does NOT support end-to-end encryption** in AH. The bot
operates as an unencrypted client; rooms it joins MUST be
unencrypted. A future `Matrix-Channel-E2EE.milestones.org` initiative
will add olm/megolm support (per-device keys, key backup, verification
flows). Until then:

- The bot works only in rooms without `m.room.encryption` state, and
  enforces it. It reads a room's state before joining and declines an
  invite to an encrypted room. When a bound room's state gains
  `m.room.encryption` (encryption is turned on, which cannot be
  undone), the worker suspends the room's binding, records the reason
  in the install's `health.last_error`, and dispatches nothing more
  from that room. Before every send it checks the room's state again
  and sends nothing into an encrypted room, so a reply composed before
  the change is dropped rather than sent in plaintext. The tenant
  rebinds in a fresh unencrypted room.
- Tenants MUST be told up front that AH-bound rooms are unencrypted.
  Document this in your tenant onboarding flow.
- Do NOT install the bot into rooms that previously enabled
  encryption — encryption is irreversible per the spec. Create a
  fresh unencrypted room instead.

## 2. Register the bot at the target homeserver

### 2.1 matrix.org (recommended for public projects)

1. Open Element Web or Element Desktop pointed at `matrix.org`.
2. Click "Create Account", enter your bot's localpart (e.g. `ahbot`)
   and a strong password. matrix.org requires email verification +
   a reCAPTCHA.
3. Confirm via the verification email matrix.org sends.
4. Optional but recommended: in Element, go to Settings → Security &
   Privacy and check that "Allow access to your encrypted message
   history" is OFF (the bot account doesn't use E2EE in v1; leaving
   the flag off avoids accidental key-backup uploads).

Note: matrix.org's bot policy prohibits noisy automation — the bot
should only reply when @-mentioned, which is AH's default
behaviour. Do NOT install the bot into rooms where the bot's noise
budget exceeds the channel norm.

### 2.2 Self-hosted Synapse

Synapse exposes a registration shared secret you can use to provision
the bot account directly (preferred — no email verification round
trip).

```sh
# As the synapse admin:
register_new_matrix_user \
    -u ahbot \
    -p <strong-password> \
    --no-admin \
    -c /etc/synapse/homeserver.yaml \
    https://matrix.example.com
```

The `--no-admin` flag is critical: the bot does NOT need server-admin
rights for its normal operation. Granting admin would let it (e.g.)
delete unrelated rooms via the admin API.

### 2.3 Self-hosted dendrite

dendrite ships a similar admin CLI:

```sh
create-account -config /etc/dendrite/dendrite.yaml \
    -username ahbot -password <strong-password>
```

The same `--no-admin` posture applies (dendrite issues admin via a
separate `--admin` flag).

### 2.4 EMS-hosted homeserver

Element Matrix Services (EMS) provisioning is a click-through in the
EMS dashboard. Pick "Create user" under the customer's homeserver,
set the localpart + password, and disable "Server admin". The bot
appears in the homeserver's user list immediately.

### 2.5 conduit

conduit's `register_new_user` admin command:

```
/msg @conduit:matrix.example.com register-appservice <some-config>
```

is appservice-only. For a client-mode bot in conduit, create the
account via Element Web pointed at the conduit homeserver (open
registration must be enabled in conduit's config).

## 3. Install the bot via AH

With the bot account provisioned, post the install to AH:

```sh
curl -X POST https://ah.example.com/api/v1/chat/matrix/install \
    -H 'Content-Type: application/json' \
    -H 'Authorization: Bearer <ah-api-key>' \
    -d '{
        "org_id": "<tenant-uuid>",
        "homeserver_url": "https://matrix.example.com",
        "bot_localpart": "ahbot",
        "bot_password": "<strong-password>"
    }'
```

The `org_id` in the body must be the tenant the credential in
`Authorization` is authenticated for; naming another tenant is
refused with 403. It is that tenant's data-encryption key that wraps
the secrets above, so the parameter cannot be taken on trust.

AH performs the following:

1. Calls `POST <homeserver_url>/_matrix/client/v3/login` with the
   `m.login.password` flow, obtaining `(user_id, access_token,
device_id)`.
2. Envelope-encrypts the access token under the tenant's DEK and
   persists it to `install_metadata.access_token_enc_ciphertext` +
   `access_token_enc_nonce`. The plaintext is held in
   `access_token_enc` for the supervisor to use directly; production
   deployments can rotate to encrypt-on-read by editing the
   `install_to_org` helper.
3. Persists the `chat_org_installs` row with `channel_type =
"matrix"`, `platform_org_id = <bot_mxid>`, `platform_base_url =
<homeserver_url>`.
4. The supervisor's worker spawns immediately and begins long-polling
   `/sync`.

Expected response:

```json
{
  "install_id": 17,
  "bot_mxid": "@ahbot:matrix.example.com",
  "validated_at": "2026-06-07T12:34:56Z"
}
```

If the credentials are rejected, AH returns 400 with
`"Matrix login failed: ..."` — the message carries the homeserver's
error code (`M_FORBIDDEN`, `M_USER_DEACTIVATED`, etc.).

## 4. Invite the bot to a canary room

1. In Element (any user account, NOT the bot itself), create a fresh
   room. **Do NOT enable encryption** when prompted.
2. Invite the bot via `/invite @ahbot:matrix.example.com`.
3. Within ~10 s the bot's supervisor worker observes the invite via
   `/sync` and auto-joins. You'll see Element flash the bot's
   join membership event.
4. Once the bot is in the room, post `@ahbot:matrix.example.com
ping`. The bot's dispatcher will record the inbound event and
   (depending on which production dispatcher you've wired up — the
   in-tree `ProductionMatrixDispatcher` or your custom one) reply.

Expected timing:

- `/sync` long-poll: typically 200-800 ms round-trip.
- Bot auto-join: 1-5 s on matrix.org, sub-second on private
  homeservers.
- Bot reply: depends on your agent's runtime; expect 1-30 s end-to-end.

If the bot does not appear to join within 30 s, check the AH server
logs for `matrix sync: /sync failed` entries. The most common cause
is a homeserver that requires HTTPS-only (you typoed `http://` in
the install request) — re-install with `https://`.

## 5. Bind a user

For a bound user (an AH user who can issue `/connect` etc.):

1. The user opens a DM with the bot in their Matrix client (start
   a fresh DM — Matrix lets you have multiple DM rooms per user pair).
2. They send `/bind <token>` where `<token>` is minted via the AH
   WebUI (Settings → Chat networks → Matrix → "Mint /bind token").
3. The bot DMs back "Bound. (Your binding key is `@user:server`.)"
   and inserts a `chat_user_bindings` row keyed by the user's full
   mxid.

Cross-homeserver users are first-class — `@alice:matrix.org` and
`@alice:matrix.example.com` are distinct binding keys.

## 6. Bind a room (Flow A — token bind)

For workspace operators who want to bind an existing project to a room:

1. The operator mints a project-bind token in the AH WebUI.
2. In the target Matrix room (any room the bot is already in), the
   operator posts `@ahbot:matrix.example.com /connect <token>`.
3. The bot inserts a `chat_room_bindings` row with `platform_chat_id
= <room_id>` and replies "Room bound to workspace `<ws-id>`."

## 7. Bind a room (Flow B — picker)

For bound users who want to bind a room to one of their workspaces:

1. The bound user posts `@ahbot:matrix.example.com /connect` (bare)
   in the room.
2. The bot DMs the user with a numbered workspace picker, e.g.:

   ```
   Pick a workspace to bind this room to:
   1. acme/web
   2. acme/infra
   DM me back with: /connect <N>
   ```

3. The user DMs `/connect 2`. The bot inserts the `chat_room_bindings`
   row + posts a confirmation back in the original room.

## 8. Appservice variant (optional, advanced)

M3 ships **scaffolding** for the appservice transport. Full
production use (per-tenant virtual users, namespace-claimed room
aliases, bridging-style deployments) lands in M4+.

To install in appservice mode:

1. On the homeserver, register the appservice. For Synapse, edit
   `homeserver.yaml`:

   ```yaml
   app_service_config_files:
     - /etc/synapse/appservices/ah.yaml
   ```

   Then create `/etc/synapse/appservices/ah.yaml`:

   ```yaml
   id: ah_appservice
   url: https://ah.example.com/_matrix/app/v1
   as_token: <long-random-secret-1>
   hs_token: <long-random-secret-2>
   sender_localpart: _ah_bot
   namespaces:
     users:
       - exclusive: true
         regex: "@_ah_.*:matrix\\.example\\.com"
     aliases:
       - exclusive: false
         regex: "#_ah_.*:matrix\\.example\\.com"
     rooms: []
   ```

   Restart Synapse. The homeserver will now `PUT` transactions to
   `https://ah.example.com/_matrix/app/v1/transactions/{txn_id}`
   carrying `Authorization: Bearer <hs_token>` (the Matrix
   Application Service API: the `hs_token` authenticates the
   homeserver to the application service, and the `as_token`
   authenticates the application service to the homeserver).

2. On AH, register the install:

   ```sh
   curl -X POST https://ah.example.com/api/v1/chat/matrix/install/appservice \
       -H 'Content-Type: application/json' \
       -H 'Authorization: Bearer <ah-api-key>' \
       -d '{
           "org_id": "<tenant-uuid>",
           "homeserver_url": "https://matrix.example.com",
           "appservice_id": "ah_appservice",
           "appservice_token": "<long-random-secret-1>",
           "namespace_user_prefix": "@_ah_",
           "hs_token": "<long-random-secret-2>"
       }'
   ```

3. The AH-side scaffolding (M3):
   - Persists the install row with `install_metadata.mode =
"appservice"`. The supervisor's worker for this row does NOT
     run a /sync loop — it parks on its cancel token.
   - The transactions endpoint validates incoming bearer tokens
     against this stored `hs_token` and dispatches each event via the
     per-install dispatcher (same code path as /sync). AH sends the
     stored `appservice_token` (the registration's `as_token`) on its
     own requests to the homeserver.
   - 401 on token mismatch; 200 on success.

4. M3 does NOT yet ship the per-tenant virtual-user surface
   (creating `@_ah_<tenant>_<user>:matrix.example.com` mxids and
   sending as them). The dispatcher's outbound path falls back to the
   appservice's `sender_localpart` for all replies. M4 lifts this
   restriction.

**Trade-offs**:

- Appservice mode is the right choice for bridging-style deployments
  where AH needs to puppet many virtual users. The homeserver does
  the heavy event delivery; AH receives transactions in batched
  form.
- Client mode (Section 3) is the right choice for the common case:
  one bot user, regular `/sync` long-poll, no per-tenant namespace
  required. matrix.org and EMS-hosted homeservers do not allow
  tenant-side appservice registration without operator approval.
- Appservice mode requires HTTPS-reachable AH from the homeserver
  (the inbound transaction direction). Client mode only needs
  AH→homeserver outbound, which is friendlier to NAT/firewall
  setups.

## 9. Rollback

If the install must be rolled back (compromised access token, wrong
homeserver, the tenant abandoned the integration):

1. Revoke via AH:

   ```sh
   curl -X DELETE https://ah.example.com/api/v1/chat/matrix/install/<install_id>
   ```

   AH:
   - Marks `chat_org_installs.revoked_at = NOW()`.
   - Calls `POST <homeserver_url>/_matrix/client/v3/logout` to
     invalidate the stored access token at the homeserver. This is
     best-effort; the supervisor's worker is signalled to stop
     independently so the deauth doesn't trigger a flood of
     `M_UNKNOWN_TOKEN` retry attempts.
   - Returns 204 No Content on success.

2. Optionally: remove the bot from rooms it's in. Either:
   - Have a privileged user kick `@ahbot:matrix.example.com` from
     each affected room (the bot's access token is invalid so it
     can't leave itself).
   - Or, before revoking, have the bot leave each room via the
     Client-Server API directly — but this requires admin tooling
     AH doesn't expose by default.

3. For appservice installs: edit the homeserver config to remove the
   `app_service_config_files` entry + restart the homeserver. AH's
   revoke endpoint does NOT reach into the homeserver's registration
   files (operator-managed).

4. The bot's `chat_user_bindings` and `chat_room_bindings` rows are
   NOT deleted by revoke — they survive a re-install with the same
   bot account. If the operator wants a clean slate, delete them
   manually via SQL or the AH admin CLI.

## 10. Operational notes

### Supervisor health

The M3 supervisor sets `install_metadata.last_error` to a stable
string after consecutive /sync failures:

- After 3 failures: `last_error = "matrix degraded"`.
- After 30 failures: `last_error = "matrix unreachable"`.
- A successful /sync clears `last_error`.

Operators should expose a dashboard widget polling
`chat_org_installs.install_metadata.last_error` and alert on either
value. Both indicate the homeserver is unreachable from AH or the
access token has been revoked at the homeserver.

### Concurrent /sync cap

AH caps concurrent /sync long-polls at
`config.matrix_max_concurrent_syncs` (default 50). Each install
consumes one permit while inside the /sync long-poll; releasing it
on completion lets other installs proceed. Raise this if you operate

> 50 simultaneous Matrix tenants and observe queueing.

### since-token persistence

The supervisor persists every /sync response's `next_batch` to
`install_metadata.matrix_since_token`, and only after every event of
that response has been dispatched or durably queued: an event whose
dispatch failed keeps the cursor where it was, so the next sync
returns it again. On restart, the worker resumes from the stored
token.

A sync after downtime can return a room's timeline with
`limited: true`: the homeserver sent only the newest events and left a
gap before them. For such a room the worker pages back with
`GET /_matrix/client/v3/rooms/{roomId}/messages?dir=b&from=<prev_batch>`
until it reaches an event it has already processed, dispatches the
missed events oldest first, and deduplicates every event by its
`event_id`, so an event seen twice is dispatched once. Operators do
not need to take any action: the recovery is automatic.

### Federation considerations

The bot account lives on ONE homeserver. Users from federated
homeservers can interact with it in shared rooms, but you cannot
install the bot on `matrix.org` and have it act as if it lives on
`matrix.example.com`. Per-tenant homeserver URLs are the right
shape: each tenant installs the bot on THEIR homeserver and AH binds
their workspace to those rooms.
