# Zulip production cutover runbook

This runbook is the operational guide for installing the **Agent
Harbor** Zulip integration against a real Zulip realm (Cloud
`<org>.zulipchat.com` or self-hosted `chat.<your-domain>`) and
verifying the end-to-end inbound → dispatch → agent invocation →
outbound reply path on production infrastructure.

It doubles as the verification artifact for the Zulip-Channel M3
milestone's `zulip_e2e_real_realm_canary` entry — an
operator-driven manual test. M1+M2+M3 ship hermetic wiremock
coverage; this runbook is the one path that exercises a real Zulip
realm.

Audience: Agent Harbor operators / SREs. Assumes familiarity with the
AH server configuration model, Zulip's REST API
(<https://zulip.com/api/>), and the Zulip realm's organisation
settings panel.

## 1. Prerequisites

- An AH server reachable from the public internet at a stable HTTPS
  hostname when the chosen transport is `webhook`. The
  `event_queue` (long-poll) transport requires only **outbound**
  reachability to the Zulip realm — no inbound webhook endpoint is
  needed.
- A Zulip realm you administer:
  - **Cloud:** an org on <https://zulipchat.com>. Sign in as an
    organisation administrator.
  - **Self-hosted:** a Zulip Server ≥ 7.0 deployment with administrative
    access. Note the realm's base URL (e.g.
    `https://chat.acme.com`).
- The following AH database migrations have run:
  - `chat_org_installs`
  - `chat_user_bindings`
  - `chat_room_bindings`
  - `chat_webhook_deliveries`
  - `start_token_uses`
- A stream the bot should answer in (typically `bots` or
  `agent-harbor`). The bot must be subscribed to this stream.
- A tenant identifier in AH (the install rolls up under this tenant).

## 2. Create the bot account

Zulip identifies bots by an email address and a long-lived API key.

1. Open the realm's organisation settings:
   `https://<realm>/#organization/bot-list-admin`.
   The exact path is the **Bots** tab under
   **Organisation → Organisation settings**.
2. Click **Add a new bot**.
3. Pick the bot type that matches the chosen transport:
   - **Outgoing webhook** bot for the `webhook` transport. Zulip sends
     a request to the bot's **Endpoint URL** only for this bot type.
     Choose the **Zulip** outgoing-webhook format. The endpoint is
     the AH-issued URL of §4, which does not exist yet: enter the AH
     server's base URL as a placeholder and replace it in §4.1.
   - **Generic bot** for the `event_queue` transport. AH long-polls
     the realm's event queue with the bot's API key; Zulip sends
     nothing to AH.
4. Choose a bot name (`Agent Harbor`) and email
   (`agent-harbor-bot@<realm>`). The email must match the realm
   domain. Optionally upload an avatar.
5. After creation, click the bot to reveal its **API key**. Copy it
   — Zulip displays it once. AH stores it envelope-encrypted in
   `chat_org_installs.install_metadata.bot_api_key_enc_ciphertext`,
   but you will need it in §4 below.
6. Subscribe the bot to the streams it should answer in. Open each
   stream's settings → Subscribers → add the bot. The bot's full
   inbound surface depends on this subscription (AH cannot fetch
   messages from streams the bot is not in).

## 3. Pick a transport

AH supports two inbound transports for Zulip:

### 3.1 `webhook` (Zulip's outgoing webhooks)

Lowest operational footprint: Zulip POSTs to AH each message that
triggers the Outgoing webhook bot: a message that @-mentions the bot
in a stream it is subscribed to, and every private message to the
bot. Other stream messages are not sent. Requires the AH server to be
reachable from Zulip's egress.

The AH install handler (§4) returns the webhook URL that becomes the
bot's endpoint. Its path carries the per-install `webhook_secret`,
the shared secret AH checks on every POST, so keep the URL secret.

### 3.2 `event_queue` (recommended for production)

AH long-polls Zulip's `/api/v1/events`. No inbound surface needed
— ideal when AH lives behind a corporate firewall, on a private
VPC, or otherwise cannot accept Zulip's webhook POSTs.

Behind the scenes the AH `ZulipEventQueueSupervisor` spawns one
tokio worker per install (transport=`event_queue`), registers a
queue via `POST /api/v1/register` to acquire `(queue_id, last_event_id)`,
then issues long-poll `GET /api/v1/events?queue_id=…&last_event_id=…`
requests. The cursor (`queue_id` + `last_event_id`) is persisted in
`chat_org_installs.install_metadata.event_queue_id` /
`event_queue_last_event_id` so a restart resumes without re-registering.
On `BAD_EVENT_QUEUE_ID` (Zulip expires idle queues after ~10
minutes) the worker registers a new queue and then catches up: it
fetches the messages after the last message id it processed
(`GET /api/v1/messages?anchor=<last-message-id>&num_before=0&num_after=<n>`,
repeated until it reaches the new queue's first event) and dispatches
them before the queue's events. Every message is deduplicated by its
id in `chat_webhook_deliveries`, as webhook deliveries are, so a
message seen by both paths is dispatched once. The last processed
message id is persisted with the cursor, so a restart after a long
downtime catches up the same way. A
global semaphore (`ServerConfig::zulip_max_concurrent_polls`,
default 50) caps in-flight `/events` calls.

Operators with > 50 realms should raise the cap to match the
expected concurrency. The cap is global to the AH process, not
per-install.

## 4. Install via `POST /chat/zulip/install`

```bash
curl -X POST https://<ah-instance>/api/v1/chat/zulip/install \
  -H 'Content-Type: application/json' \
  -H 'Authorization: Bearer <ah-api-key>' \
  -d '{
    "org_id": "<tenant-id>",
    "base_url": "https://<realm>",
    "bot_email": "agent-harbor-bot@<realm>",
    "bot_api_key": "<api-key-from-§2.5>",
    "bot_full_name": "Agent Harbor"
  }'
```

The `org_id` in the body must be the tenant the credential in
`Authorization` is authenticated for; naming another tenant is
refused with 403. It is that tenant's data-encryption key that wraps
the secrets above, so the parameter cannot be taken on trust.

The handler:

1. Validates the API key by calling `GET /api/v1/users/me` on the
   realm (resolving `bot_user_id` and confirming the credentials work).
2. Encrypts the API key under the tenant's data-encryption key (DEK).
3. Inserts a `chat_org_installs` row carrying:
   - `platform_base_url = <realm>`
   - `platform_org_id   = <realm>` (M3 uses the realm URL as the
     platform-side org id — Zulip has no separate realm-id field
     analogous to Slack's `team_id`).
   - `install_metadata.bot_email`, `bot_full_name`, `bot_user_id`,
     and (for webhook transport) a random per-install
     `webhook_secret`.
4. Returns `install_id` plus, for webhook transport, the canonical
   webhook URL of the form
   `https://<ah-instance>/api/v1/chat/zulip/webhook/<webhook-secret>`.

**Transport selection.** The install handler defaults to `webhook`.
To opt in to `event_queue` add `"transport": "event_queue"` to the
request body OR, equivalently, run a follow-up
`PATCH /chat/zulip/install/{id}` that updates
`install_metadata.transport`. After the patch the supervisor will
pick up the install on the next `start_all` (server boot) or when
the new dedicated `spawn_for_install` admin endpoint is called
(M3.x).

### 4.1 (Webhook transport only) Point the bot at AH

1. In the realm's **Bots** tab, edit the Outgoing webhook bot of §2.
2. Replace its **Endpoint URL** with the webhook URL the install
   handler returned in §4, keep the **Zulip** format, and save.
   The endpoint is per bot, not per stream: the bot's stream
   subscriptions (§2 step 6) decide where a mention reaches AH.

### 4.2 (EventQueue transport only) Verify worker startup

After patching the install's `transport` to `event_queue` and
restarting AH (or hitting the supervisor's admin endpoint), tail
the server log and confirm a line of the shape:

```
INFO zulip event-queue: registered install_id=<id> queue_id=<q> last_event_id=<n>
```

Once the line appears the worker is running and consuming events.

## 5. Canary scenario

End-to-end smoke test, ~2 minutes:

1. As any user **other than the bot**, post in a stream the bot is
   subscribed to:

   ```
   @**Agent Harbor** ping
   ```

   (The body is intentionally trivial — the canary is verifying
   plumbing, not agent behaviour.)

2. Within ~5 seconds, observe the bot reply in the same stream **and
   the same topic**. The reply body is whatever the wired agent
   handler produces — for the canary, a scripted dispatcher is
   appropriate (the agent need not be a real LLM).

3. In `chat_webhook_deliveries`, confirm a row exists for the
   inbound message's `message.id` and a `dispatched_at` timestamp.
   This is the idempotency record — duplicate inbound (Zulip retries
   on 5xx) will not re-dispatch.

4. (EventQueue transport only) Confirm
   `chat_org_installs.install_metadata.event_queue_last_event_id`
   has advanced past the queue's `register` value. This is the
   restart-recovery cursor.

5. DM the bot `/bind <token>` (where `<token>` is minted via
   `POST /api/v1/chat/start-tokens` with `network=zulip`). Confirm
   a `chat_user_bindings` row appears and the bot DMs a
   confirmation containing the success prefix.

6. (Optional) Test `/connect <token>` in a stream to verify the
   stream-binding path. A `chat_room_bindings` row should appear
   keyed by `(channel_type="zulip", platform_chat_id=<stream_id>)`.

## 6. Rollback

If the canary fails or the install needs to be revoked:

1. `DELETE /api/v1/chat/zulip/install/{id}` — flips
   `chat_org_installs.revoked_at`. The supervisor's next
   reconciliation tick stops the EventQueue worker for this install
   (webhook transport: subsequent inbound POSTs are 403'd by the
   webhook-secret check after the row is gone).
2. (EventQueue transport) For an immediate stop without waiting for
   the reconciliation tick, restart the AH process — workers do not
   re-spawn for revoked installs.
3. In the realm, deactivate the bot via the Bots admin tab. This
   invalidates the API key on the Zulip side; even if AH still has
   the encrypted key, calls to the realm will fail with
   `INVALID_API_KEY`.
4. Optionally, rotate the bot's API key (Zulip → Bots → Regenerate
   API key) and re-install via §4 with the fresh key.

## 7. Transport switching (webhook ↔ event_queue)

Both transports can be flipped without re-creating the install:

### 7.1 Webhook → EventQueue

1. PATCH the install's `install_metadata.transport` to
   `event_queue`.
2. Restart AH (or invoke the admin endpoint that calls
   `ZulipEventQueueSupervisor::spawn_for_install`).
3. In Zulip, optionally point the Outgoing webhook bot's endpoint
   elsewhere. Until then the webhook handler keeps dispatching
   straggler POSTs; a message that also arrives through the queue is
   dispatched once (deduplicated by message id).

### 7.2 EventQueue → Webhook

1. PATCH `install_metadata.transport` to `webhook`. Ensure a
   `webhook_secret` is present (the install handler generated one
   at create time; if missing, run a fresh install).
2. In Zulip, set the Outgoing webhook bot's **Endpoint URL** to
   `https://<ah-instance>/api/v1/chat/zulip/webhook/<webhook-secret>`
   (§4.1). A Generic bot cannot send outgoing webhooks: an install
   created for `event_queue` with a Generic bot needs an Outgoing
   webhook bot, and a fresh install with its key, to move to
   `webhook`.
3. Test by mentioning the bot — the inbound should reach the
   webhook handler and dispatch as before.
4. Only then stop the EventQueue worker (`stop_install(id)` on the
   supervisor, or restart AH). While both run, each message is
   dispatched once (deduplicated by message id).

In both directions the dispatcher path is identical: the
EventQueue worker and the webhook handler both produce
`ParsedZulipEvent` and call the same `ZulipInboundDispatcher`. No
agent-handler code changes are required to switch transport.
