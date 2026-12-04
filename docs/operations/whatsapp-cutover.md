# WhatsApp production cutover runbook

This runbook is the operational guide for installing the **Agent
Harbor** WhatsApp Business integration against Meta's Cloud API on
production infrastructure and verifying the end-to-end inbound →
signature verify → session-window classification → agent invocation →
outbound reply path against a real Meta-managed phone number.

It doubles as the verification artifact for the WhatsApp-Channel M3
milestone's `whatsapp_e2e_real_business_canary` entry (a manual,
operator-driven test — there is no corresponding automated test, by
design: M1-M3 ship hermetic wiremock + in-process MockServer
coverage, and the production cutover is the one path that exercises
real Cloud API traffic terminated on `graph.facebook.com`).

Audience: Agent Harbor operators / SREs. Assumes familiarity with the
AH server configuration model, basic understanding of Meta's app
review process, and either a corporate Meta Business Account or a
personal-developer Business Manager.

## 1. Prerequisites

- An AH server reachable from `graph.facebook.com` at a stable HTTPS
  hostname (Meta's webhook delivery requires a publicly-routable
  endpoint with a valid TLS cert; self-signed certs do **not** work
  for production cutover).
- A Meta developer account in good standing. Sign in at
  <https://developers.facebook.com> with the email that will own the
  WhatsApp Business app.
- A Meta Business Manager account. Open
  <https://business.facebook.com> and create one if it does not exist
  yet — this is where business verification + template approval
  happens.
- The Business Account has completed **business verification**. This
  is a one-time Meta-side review (legal-entity documents,
  authorised-representative verification) that may take 2-3 business
  days the first time. Until verified, the WhatsApp Business app is
  capped to 250 outbound messages / 24h and 50 unique recipients —
  enough for cutover canary, not enough for production.
- The `chat_org_installs`, `chat_user_bindings`,
  `chat_webhook_deliveries`, and `start_token_uses` migrations have
  run on the AH database (sanity-check via `sqlite3` or `psql`).
- A phone number that is **not** already registered to another
  WhatsApp account. Meta's account-linking flow refuses to claim a
  number that is in use elsewhere — if you have to reclaim one, log
  out of the personal WhatsApp app for the number first and wait the
  cooldown.

## 2. Meta app + WhatsApp product setup

1. Open <https://developers.facebook.com/apps> and click **Create
   App**.
2. Choose the **Business** app type (this is the type with the
   WhatsApp product available; the Other / Consumer types do **not**
   expose WhatsApp).
3. Fill in the app display name (e.g. `Agent Harbor — Acme Co.`) and
   the contact email. Pick the Business Manager account from §1 as
   the business owner.
4. From the app dashboard sidebar, click **Add product → WhatsApp →
   Set up**. Meta provisions a free **test phone number** ("From"
   number) and a sandbox-style test WhatsApp account. Keep the test
   number for §6 below; the cutover happens against the real
   production number in §7.
5. Note the **App Secret** (visible under **Settings → Basic →
   Show**). This is the HMAC-SHA256 secret AH uses to verify the
   `X-Hub-Signature-256` header on every webhook delivery. Copy it
   into your password manager — Meta does NOT show it again after
   the initial reveal.
6. Note the **App ID** (also under Settings → Basic). The Cloud
   API's webhook callback URL is namespaced under this ID; AH does
   not need the App ID directly but operators do for debugging the
   Meta-side delivery log.

## 3. Template approval

Outside the 24-hour session window (the M2 enforcement), the
adapter falls back to a **pre-approved template message** named in
the install's `install_metadata.agent_reply_template` field. At
least one template must clear Meta's template-review queue before
the install is production-ready.

1. Sign into the WhatsApp Business Manager at
   <https://business.facebook.com/wa/manage/message-templates/>.
2. Click **Create template**. Pick the **Utility** category (Meta
   classifies templates into Marketing / Utility / Authentication —
   Utility is the right bucket for transactional agent replies).
3. Name the template (for example `agent_reply_template`) and pick
   a language code, typically `en_US`. Both go in the install body
   (§6) as `agent_reply_template` and
   `agent_reply_template_language`; an install without a template
   cannot answer outside the session window.
4. In the **Body** section, write the placeholder copy:
   `Your Agent Harbor assistant has a response for you: {{1}}`.
   The `{{1}}` is a Meta-style positional parameter — AH's
   M2 dispatcher fills it with the agent's reply text at outbound
   time.
5. Submit for review. Most Utility templates clear review within
   minutes; some take a few hours. The dashboard reflects the
   status ("Approved" / "Rejected" / "Paused").
6. Repeat for any localized variants you need (one approved
   template per language).

If your cutover requires a faster path: the test phone number
provisioned in §2 step 4 ships with a small set of pre-approved
"hello world" templates so you can run §6 immediately without
waiting on template review.

## 4. Permanent access token (System User token)

The Cloud API authenticates outbound calls with a long-lived bearer
token. The development "user access token" Meta hands out by
default expires every 24 hours — useless for production. Generate
a **System User token** instead:

1. Open the Business Manager → **Business Settings → Users →
   System Users**.
2. Click **Add** → name the system user `agent-harbor-cloud-api` →
   role **Admin**.
3. Click the new system user → **Generate new token**. Pick the
   app from §2 in the dropdown. Select the scopes
   `whatsapp_business_messaging` and `whatsapp_business_management`.
4. **CRITICAL**: choose **No expiration** for the token validity.
   Tokens with an expiry will silently break the integration on the
   expiry date; the AH supervisor surfaces a 401 in
   `chat_org_installs.health.last_error` but the message-flow has
   already failed by then.
5. Copy the token immediately. Meta shows it once — there is no
   recovery path if you lose it.

## 5. Phone number registration

The phone number provisioned in §2 step 4 is the integration's "From"
number — every Cloud API outbound originates from it, and every
inbound webhook lands in the install attached to its
`phone_number_id`.

1. From the app dashboard's **WhatsApp → API Setup** page, copy:
   - the **Phone number ID** (numeric, e.g. `123456789012345`).
     This is the value AH stores in
     `install_metadata.phone_number_id`.
   - the **WhatsApp Business Account ID** (also numeric).
     Stored in `install_metadata.business_account_id`.
   - the **Display phone number** (E.164 form,
     e.g. `+14155557777`). Stored in
     `install_metadata.display_phone_number` (used for the wa.me
     deep-link AH renders for user binding).
2. For the cutover canary, the Meta-provisioned test number is fine
   (it can send up to 1,000 messages / 24h to a small set of
   verified recipients). Production cutover replaces this with the
   real registered number (§7 below).

## 6. Install canary

With §1-§5 complete, register the install via AH's REST API:

```bash
curl -X POST https://<ah-instance>/api/v1/chat/whatsapp/install \
  -H 'Content-Type: application/json' \
  -H 'Authorization: Bearer <ah-api-key>' \
  -d @- <<EOF
{
  "org_id": "<your-tenant-id>",
  "phone_number_id": "<phone_number_id from §5>",
  "business_account_id": "<wabai from §5>",
  "access_token": "<token from §4>",
  "app_secret": "<app secret from §2 step 5>",
  "verify_token": "<a random 32-byte hex you choose>",
  "agent_reply_template": "<approved template name from §3>",
  "agent_reply_template_language": "<its language code, e.g. en_US>",
  "send_unbound_hint": true
}
EOF
```

The response carries the install row id + the canonical webhook
URL. Copy the webhook URL for §6 step 2.

```json
{
  "install_id": 7,
  "webhook_url": "https://<ah-instance>/api/v1/chat/whatsapp/webhook/<webhook-secret>",
  "validated_at": "2026-06-07T12:34:56Z"
}
```

Internally AH calls `GET /v18.0/<phone_number_id>` with the bearer
token to validate the credentials. A 401 / 403 surfaces as a 400
response with a diagnostic — re-check §4 / §5 if you see that.

The `org_id` in the body must be the tenant the credential in
`Authorization` is authenticated for; naming another tenant is refused
with 403, before the Cloud API is contacted at all. It is that tenant's
data-encryption key that wraps the access token and app secret, so the
parameter cannot be taken on trust.

### 6.1 Wire the webhook with Meta

1. Open the Meta app dashboard → **WhatsApp → Configuration**.
2. In the **Webhook** section click **Edit**.
3. **Callback URL**: paste the `webhook_url` from §6 step 1.
4. **Verify token**: paste the random string you used as
   `verify_token` in the install body. Meta calls AH's endpoint
   with a `hub.verify_token` query parameter and expects AH to echo
   the challenge. AH compares against
   `install_metadata.verify_token`.
5. Click **Verify and Save**. Meta calls the endpoint; AH responds
   200 with the bare `hub.challenge` value.
6. In the same **Configuration** page, subscribe the webhook to the
   `messages` field. Other fields (`message_template_status_update`,
   `account_update`, …) are out of scope for v1 but harmless to
   subscribe.

### 6.2 Send a test message from a personal phone

1. From any personal WhatsApp client, message the test number from
   §5. Body: anything — e.g. `hello agent harbor`.
2. Watch the AH logs: you should see
   `chat_webhook/whatsapp: dispatching parsed message` followed by
   the inner agent reply path firing.
3. Within ~3 seconds the personal phone should receive the agent's
   reply. If you bound your phone to your AH user via
   `/api/v1/chat/start-tokens` + the `wa.me` deep-link first, the
   reply is the real agent's response; if not, the reply is the
   `send_unbound_hint` text pointing you to the binding instructions.
4. Spot-check the
   `GET /api/v1/chat/whatsapp/metrics?install_id=<id>` endpoint —
   `session_messages_sent` should be ≥ 1. The request needs an
   `Authorization` credential for the tenant that owns `<id>`; another
   tenant's install id returns 404, because the counters describe that
   tenant's messaging volume.

## 7. Production cutover

Once §6 canary passes against the test phone number:

1. **Register the real production phone number.** From the app
   dashboard → **WhatsApp → API Setup → Add phone number**. Pick
   the production number from §1; Meta sends a verification SMS / IVR
   call. Complete the verification flow.
2. The new phone number gets its own **Phone number ID**, so the
   install is replaced: revoke the canary install via
   `DELETE /api/v1/chat/whatsapp/install/<id>` and create the
   production install via the §6 `POST` with the production phone
   number id and a fresh `verify_token`. The new install has its own
   `webhook_url`, and Meta still calls the revoked one, which answers
   404 (§9). Repeat §6.1 with the new `webhook_url` and
   `verify_token`: **Verify and Save** must succeed and the
   `messages` field must stay subscribed before you continue.
3. **Move the App to Live mode.** In the Meta app dashboard,
   toggle **App Mode** from Development to Live. Live mode unlocks
   the production message budget (1,000 → 100,000 unique recipients
   per 24h depending on quality rating) and the public webhook
   delivery path. This requires the business verification from §1
   to be complete.
4. **Re-run the §6.2 canary** against the production phone number
   to confirm the round trip still works.

## 8. Rate-limit defense

M3 ships per-install rate-limit handling:

- On a `429 Too Many Requests` response from Cloud API, AH parses
  the `Retry-After` header (seconds OR HTTP-date) and records a
  per-install pause-until timestamp via
  `WhatsAppRateLimitState::pause_until`.
- Inbound webhook deliveries arriving while the install is paused
  are enqueued (the `chat_webhook_deliveries` row is still recorded
  so Meta's retries are deduped) and 200-acknowledged immediately.
- A background sweeper task (5-second tick) drains the queue once
  the pause window has elapsed and re-dispatches each queued
  delivery through the regular dispatcher path.
- Per-install counters (`session_messages_sent`,
  `template_messages_sent`, `rate_limit_hits`) are surfaced via
  `GET /api/v1/chat/whatsapp/metrics?install_id=<id>`.

Operators should alert on `rate_limit_hits` exceeding ~1 / minute
sustained — that indicates the install is bumping against Meta's
documented throughput cap and the per-tenant traffic profile needs
tuning (rate-limit the agent's outbound generation or request a
higher Meta-side budget).

## 9. Rollback

If a production install misbehaves and you need to disable it
immediately:

1. Open the Meta app dashboard → **Settings → Basic → Access
   tokens** → **Revoke**. This invalidates the System User token
   AH is using — Cloud API replies with 401 to every subsequent
   outbound call.
2. AH's supervisor detects the 401 and records it in
   `chat_org_installs.health.last_error`; the install degrades
   gracefully (inbound deliveries are 200-acked + dedup-recorded,
   but no agent invocation fires until you re-issue a fresh token).
3. To delete the install entirely, call
   `DELETE /api/v1/chat/whatsapp/install/<install_id>`. The row is
   soft-revoked (`revoked_at` set) and the webhook URL stops
   resolving; subsequent Meta webhook calls return 404.
4. Re-instate by repeating §6.

## 10. Canary scenario (the manual `whatsapp_e2e_real_business_canary` test)

Concrete step-by-step the operator runs to satisfy the M3 manual
verification entry:

1. **Pre-cutover**: complete §1-§5, prepare the §6 install body and
   keep it ready.
2. **Cutover step 1**: register the canary install (§6 step 1) —
   record the `install_id` and `webhook_url`.
3. **Cutover step 2**: wire the webhook with Meta (§6.1) — confirm
   the verification challenge succeeds.
4. **Cutover step 3**: from a personal phone NOT bound to AH yet,
   send `hello` to the test number. Confirm the install records
   the inbound (the `chat_webhook_deliveries` row appears) AND the
   personal phone receives the `send_unbound_hint` reply within
   ~3 seconds.
5. **Cutover step 4**: mint a `/bind` token via
   `POST /api/v1/chat/start-tokens` with `network=whatsapp` for an
   AH user. The response includes a `wa.me` deep-link.
6. **Cutover step 5**: open the deep-link on the same personal
   phone (or copy the `/bind <token>` text manually). Send the
   `/bind <token>` to the test number. Confirm AH inserts a
   `chat_user_bindings` row keyed on the sender's phone AND the
   personal phone receives the confirmation reply.
7. **Cutover step 6**: send another text message (anything; e.g.
   `agent please respond`). Confirm the agent's real reply lands
   within ~5 seconds.
8. **Cutover step 7**: GET
   `/api/v1/chat/whatsapp/metrics?install_id=<id>` and confirm:
   - `session_messages_sent` ≥ 3 (hint + bind-confirm + agent-reply).
   - `template_messages_sent == 0` (session window is fresh).
   - `rate_limit_hits == 0`.
9. **Document the run** in the milestone tracker — paste the
   metrics response JSON into the WhatsApp-Channel.milestones.org
   entry as the manual verification artifact.

Cutover is complete.

## 11. Known limitations (v1)

- **No group chats.** WhatsApp's Cloud API does not generally
  expose multi-party room semantics yet (Meta's roadmap mentions a
  Communities API). AH ships a SlidingWindow per-recipient
  abstraction — group chat would be a v2 milestone.
- **No interactive Flows.** Meta's WhatsApp Flows
  (form-builder) is not wired in v1; M3 ships the basic
  button + list interactive payload surface but not the Flows
  envelope. Follow-up milestone planned post-M3.
- **In-memory metrics.** The metrics counters reset on AH process
  restart. A follow-up milestone (M4) persists them in a
  per-install metrics column.
