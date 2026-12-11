# Email production cutover runbook

This runbook is the operational guide for installing the **Agent
Harbor** Email integration against a real mailbox (or relay provider)
and verifying the end-to-end inbound → DKIM verify → DMARC verdict →
agent invocation → outbound reply path on production infrastructure.

It doubles as the verification artifact for the Email-Channel M3
milestone's `email_e2e_real_mailbox_canary` entry (a manual,
operator-driven test — there is no corresponding automated test, by
design: M1-M3 ship hermetic Mailpit + fake-IMAP coverage, and the
production cutover is the one path that exercises real MTA traffic).

Audience: Agent Harbor operators / SREs. Assumes familiarity with the
AH server configuration model, basic MTA operations (SMTP RFC 5321 /
IMAP RFC 9051 / DKIM RFC 6376 / DMARC RFC 7489), and either a managed
mailbox provider (Fastmail, Migadu) or a self-hosted Postfix+Dovecot
deployment.

## 1. Prerequisites

- An AH server reachable from your MTA at a stable hostname (only
  required when the cutover wires relay-mode webhooks; the IMAP-pull
  path is outbound-only).
- `chat_org_installs`, `chat_user_bindings`, `chat_project_bindings`,
  `chat_webhook_deliveries`, and `start_token_uses` migrations have
  run (sanity-check via `sqlite3` or `psql`).
- The Mailpit (or test) instance used for staging is **not** the
  production target — cutover always lands on a fresh, dedicated
  production mailbox.
- A DNS zone you control for `<ah-domain>` (the bot's mailbox
  domain). DKIM, SPF, and DMARC records are published here.

## 2. Mailbox provisioning

Three supported topologies — pick one.

### 2.1 Managed mailbox provider (recommended for small / medium deployments)

Either **Fastmail** or **Migadu** is the lowest-friction option.

Steps (Fastmail; Migadu is analogous):

1. Sign into the Fastmail admin console.
2. Create a new mailbox at `agent@<ah-domain>` (e.g.
   `agent@acme.com`). Use a strong randomly-generated password —
   AH stores it envelope-encrypted but having a strong baseline never
   hurts.
3. Enable IMAP **and** SMTP-submission access on the mailbox. Note
   the published endpoints:
   - IMAP: `imap.fastmail.com:993` (TLS).
   - SMTP: `smtp.fastmail.com:587` (STARTTLS).
4. Confirm the mailbox accepts inbound from the outside world (send a
   test message from an unrelated account; verify it lands in the
   inbox).

### 2.2 Self-hosted Postfix + Dovecot

For tenants who prefer infrastructure they own. See
`docs/operations/email-self-hosted.md` for the full Postfix + Dovecot
recipe; the relevant excerpt for AH:

- Postfix accepts SMTP submission on port 587 with STARTTLS + AUTH.
- Dovecot accepts IMAP on port 993 with TLS.
- A `relay_recipient_maps` entry routes inbound mail for
  `agent@<ah-domain>` into Dovecot's mailbox store.
- The MTA does outbound DKIM signing via OpenDKIM (see §3 below).

### 2.3 Relay-mode (SendGrid / Mailgun / Postmark Inbound Parse)

When the AH server's network blocks outbound IMAP (corporate firewall,
strict egress proxy), use a relay provider instead.

- **SendGrid Inbound Parse.** Sign into the SendGrid dashboard,
  navigate to **Settings → Inbound Parse**, add a host
  `agent.<ah-domain>` and a destination URL of the form
  `https://<ah-instance>/api/v1/chat/email/relay-webhook/<install-webhook-secret>`.
  Enable "POST the raw, full MIME message" and "Check spam" (AH
  re-runs DKIM + DMARC verdict independently; the SendGrid spam
  signal is informational).
- **Mailgun Routes.** Sign into Mailgun, navigate to **Sending →
  Routes**, add a route with the expression
  `match_recipient("agent@<ah-domain>")` and action
  `forward("https://<ah-instance>/api/v1/chat/email/relay-webhook/<install-webhook-secret>")`.
- **Postmark Inbound stream.** Sign into Postmark, create an inbound
  stream `ah-inbound`, set the webhook URL to
  `https://<user>:<pass>@<ah-instance>/api/v1/chat/email/relay-webhook/<install-webhook-secret>`
  (Postmark uses HTTP Basic auth).

In all three cases the `webhook_secret` in the URL is the install's
`install_metadata.webhook_secret` — AH mints this at install time and
returns it in the install response.

## 3. DKIM + SPF + DMARC setup at the MTA layer

Per RFC 6376 §5.6, AH does **not** sign outbound — the MTA does. The
AH adapter only constructs the RFC 5322 message; the MTA layer is
responsible for DKIM signing.

### 3.1 DKIM

1. Generate a DKIM key pair on the MTA host:
   ```sh
   opendkim-genkey -d <ah-domain> -s ahmail-2026
   ```
2. Publish the public key as a TXT record at
   `ahmail-2026._domainkey.<ah-domain>`:
   ```
   ahmail-2026._domainkey.<ah-domain>. IN TXT (
     "v=DKIM1; k=rsa; p=MIGfMA0GCSqGSIb3DQEBAQU..." )
   ```
3. Configure OpenDKIM (or the managed provider's signing pipeline) to
   sign outbound from `<ah-domain>` with the matching private key.
4. Test: send a message through the MTA + verify the
   `DKIM-Signature` header is present in the receiving end's view +
   matches.

### 3.2 SPF

Publish a TXT record at `<ah-domain>` declaring the MTA's outbound
IPs:

```
<ah-domain>. IN TXT "v=spf1 ip4:198.51.100.0/24 include:_spf.fastmail.com -all"
```

The `-all` mechanism is strict; use `~all` (softfail) when staging.

### 3.3 DMARC

Publish a TXT record at `_dmarc.<ah-domain>`:

```
_dmarc.<ah-domain>. IN TXT "v=DMARC1; p=reject; rua=mailto:dmarc-reports@<ah-domain>; pct=100"
```

Start with `p=none` while validating the SPF + DKIM flow end-to-end;
upgrade to `p=quarantine` once you've confirmed no legit mail is being
mis-aligned; finally `p=reject` for production-strict.

## 4. First install canary (manual `email_e2e_real_mailbox_canary` verification)

This is the M3 manual verification the spec refers to.

### 4.1 Mint the install

```sh
curl -X POST https://<ah-instance>/api/v1/chat/email/install \
  -H 'Content-Type: application/json' \
  -H 'Authorization: Bearer <ah-api-key>' \
  -d '{
    "org_id": "<tenant-uuid>",
    "bot_email_address": "agent@<ah-domain>",
    "imap_host": "imap.fastmail.com",
    "imap_port": 993,
    "imap_username": "agent@<ah-domain>",
    "imap_password": "<password>",
    "smtp_host": "smtp.fastmail.com",
    "smtp_port": 587,
    "smtp_username": "agent@<ah-domain>",
    "smtp_password": "<password>",
    "smtp_plaintext": false
  }'
```

The `org_id` in the body must be the tenant the credential in
`Authorization` is authenticated for; naming another tenant is
refused with 403. It is that tenant's data-encryption key that wraps
the secrets above, so the parameter cannot be taken on trust.

Expected response: `200 OK` with a JSON body
`{"install_id": <id>, "validated_at": "<rfc3339>", "webhook_secret": "<secret>"}`.
AH validated the IMAP LOGIN handshake + SMTP NOOP before persisting the
row. The `webhook_secret` is returned once, in this response.

A relay-mode install (§2.3), for a network that cannot reach IMAP,
names its relay instead of an IMAP mailbox:

```sh
curl -X POST https://<ah-instance>/api/v1/chat/email/install \
  -H 'Content-Type: application/json' \
  -H 'Authorization: Bearer <ah-api-key>' \
  -d '{
    "org_id": "<tenant-uuid>",
    "bot_email_address": "agent@<ah-domain>",
    "transport": "relay",
    "relay_provider": "sendgrid",
    "relay_signing_secret": "<shared-secret>",
    "smtp_host": "smtp.sendgrid.net",
    "smtp_port": 587,
    "smtp_username": "apikey",
    "smtp_password": "<api-key>",
    "smtp_plaintext": false
  }'
```

It carries no IMAP fields and AH attempts no IMAP connection: it
validates the SMTP NOOP only, persists the row, and returns the same
response, whose `webhook_secret` goes into the relay's destination URL
(§2.3).

Verify the row appeared:

```sh
sqlite3 ah.db "SELECT id, platform_org_id, revoked_at FROM chat_org_installs WHERE channel_type='email' ORDER BY id DESC LIMIT 1;"
```

Should return your install id with `revoked_at = NULL`.

### 4.2 Send a test email

From a personal account (the operator's), send a message to
`agent@<ah-domain>` with a recognizable subject (e.g.
`canary-2026-06-06`) and a simple body asking the agent a question.

### 4.3 Verify the dispatcher saw the inbound

Within 5–10 seconds (the supervisor polls every 250 ms in dev mode;
production tunes via `email_poll_tick`):

```sh
sqlite3 ah.db "SELECT delivery_id, install_id, recorded_at FROM chat_webhook_deliveries WHERE delivery_id LIKE '<your-message-id-marker>%' ORDER BY recorded_at DESC LIMIT 5;"
```

The row should be present.

### 4.4 Verify the agent replied + threading is preserved

Check the **sender's** inbox. Within 30 seconds the agent's reply
should arrive:

- `From: agent@<ah-domain>`
- `Subject: Re: canary-2026-06-06`
- `In-Reply-To: <original-message-id>`
- `References: <original-message-id>`

Open the message + verify the body is the agent's response (not the
`/help` text — that would indicate the binding allowlist dropped the
inbound). If you see no reply, check `chat_user_bindings` for your
personal address:

```sh
sqlite3 ah.db "SELECT platform_user_id, ah_user_id, revoked_at, delivery_failed_at FROM chat_user_bindings WHERE channel_type='email' AND platform_user_id='<your-email>';"
```

If absent, follow the user-binding flow (mint a `/bind <token>` via
`POST /chat/start-tokens`, email it from the same address). The
binding and every later message from that address need an aligned
DKIM pass (§7), so send from a mailbox whose provider signs with the
From domain.

### 4.5 Revoke + verify shutdown

```sh
curl -X DELETE https://<ah-instance>/api/v1/chat/email/install/<install-id>
```

Returns `204 No Content`.

Verify the row's revoked timestamp is set:

```sh
sqlite3 ah.db "SELECT id, revoked_at FROM chat_org_installs WHERE id=<install-id>;"
```

The `revoked_at` column should be non-NULL. The per-install
MailboxPollWorker spawned at boot will have received the
cancellation signal from `Server::stop_install` and exited within
~1 second.

## 5. Rollback

If the cutover surfaces a critical issue:

1. **Revoke the install** through the API, as in §4.5:
   `DELETE /api/v1/chat/email/install/<install-id>`. The handler sets
   `revoked_at` and stops the per-install poll worker; on the next
   server restart the supervisor skips revoked rows so no poll
   resumes. Do not set `revoked_at` in the database instead: nothing
   signals the running worker, which keeps polling until the server
   restarts. A revoked install sends nothing more
   (`specs/External-Conversation-Routing.md` § Edge cases).
2. **Reroute inbound** by updating the MTA's mailbox routing back to
   the previous destination (e.g. forwarding `agent@<ah-domain>` to
   a real human's inbox while you debug).
3. **Capture diagnostics.** AH logs every dispatch attempt at INFO;
   failed deliveries land in `chat_webhook_deliveries` with the
   `reason` column populated (`dmarc_reject` for DMARC drops, etc.).

## 6. Relay-mode variant — switching a tenant

To migrate a tenant from IMAP-pull to relay-mode (e.g. SendGrid):

1. Provision the SendGrid Inbound Parse host per §2.3.
2. Switch the install's transport through the API:
   ```sh
   curl -X PATCH https://<ah-instance>/api/v1/chat/email/install/<install-id> \
     -H 'Content-Type: application/json' \
     -H 'Authorization: Bearer <ah-api-key>' \
     -d '{"transport":"relay","relay_provider":"sendgrid","relay_signing_secret":"<shared-secret>"}'
   ```
3. The supervisor sees the relay transport on its next reconcile pass
   and stops the IMAP poll worker for that install; the
   relay-webhook handler takes over.
4. The webhook URL is
   `https://<ah-instance>/api/v1/chat/email/relay-webhook/<install_metadata.webhook_secret>`
   — use this exact URL in the SendGrid Inbound Parse configuration.

The `relay_signing_secret` is the per-install HMAC-SHA256 key the
M3 verifier uses; production deployments using SendGrid's native
ECDSA Event Webhook signing must wrap the AH endpoint with a proxy
that strips + re-signs (or extend the verifier with the operator's EC
public key — out of scope for M3).

`relay_signing_secret` (SendGrid, Mailgun) and `postmark_basic_password`
must each be at least 16 printable ASCII characters without spaces,
the rule the deployment-level relay secrets follow
(`openssl rand -hex 32` satisfies it). `postmark_basic_user` must be
non-empty printable ASCII without spaces and must not contain `:`
(RFC 7617: a Basic user-id cannot). An install whose credentials are missing, empty or too
short, or whose `relay_provider` is unknown, is refused with an error
naming the provider and the `install_metadata` field, never the value;
no request is authenticated against an empty key or empty Basic
credentials. A Mailgun signature covers only `timestamp + token`, not
the body, so each verified token is single-use: a second request with
the same token is refused as a replay, as is a timestamp outside ±300
seconds, and while a tenant holds 10,000 live tokens its new Mailgun
requests are refused until they age out.

## 7. DMARC enforcement notes

Two decisions are made separately for each inbound message.

**Sender identity.** The From address names a sender only when the
message carries an aligned DKIM pass: a verifying signature whose
`d=` is the From domain (`DkimResult::Pass`). Only such a message is
looked up in `chat_user_bindings` or project bindings, and only such a
message may run `/bind`, `/bind-project` or `/unbind`. A message that
is unsigned, signed only by another domain (`Neutral`), or failing
DKIM is unauthenticated: it reaches no binding and invokes no agent,
whatever the domain's DMARC policy and whatever the install's
override; from a bound address it is dropped (marked seen, not
dispatched) and logged. The override below changes what happens to the
message, never whether its sender is trusted. The one exception is the
opt-out that follows.

**Unsigned-mail opt-out.** For a bound sender whose mail system does
not sign, list its exact address in
`install_metadata.dkim_unsigned_opt_out`: a JSON array of
`local@domain` strings, compared case-insensitively (no wildcards,
display names, angle brackets or whitespace). Unsigned and `Neutral`
mail from a listed address is then treated as from that sender, and
may run `/unbind` but not `/bind` or `/bind-project`; each such
message is logged at WARN. `Fail` mail is never admitted. A malformed
value (not an array, or an entry that is not a plain address) is
ignored with a warning, and the strict rule above applies.

**Disposition.** AH applies DMARC per the receiver-side semantics in
RFC 7489:

- **DKIM Pass:** delivered.
- **DKIM Fail + DMARC `p=reject`:** message is dropped; the
  `chat_webhook_deliveries` table records the drop with
  `reason=dmarc_reject`; logs land at WARN.
- **DKIM Fail + DMARC `p=quarantine`:** the agent is not invoked, and
  the message's headers are recorded in the in-memory quarantine store,
  a review log that a restart clears. Nothing in it can be released:
  a quarantined message never reaches an agent, and the message itself
  stays in the mailbox (IMAP pull) or with the relay provider. List it:
  ```sh
  curl https://<ah-instance>/api/v1/chat/email/quarantine?tenant_id=<tenant-uuid>
  ```
- **DKIM Fail, `Neutral` or unsigned, with DMARC `p=none` or no
  record:** delivered as unauthenticated (no binding, no agent),
  except unsigned or `Neutral` mail the opt-out above admits.

Per-tenant override on the install row:

- `dmarc_policy_override=enforce` (default) → use the domain's policy.
- `dmarc_policy_override=monitor` → log the verdict but never drop.
  Useful while staging.
- `dmarc_policy_override=off` → skip DMARC enforcement entirely.

To switch a tenant to `monitor`:

```sql
UPDATE chat_org_installs
SET install_metadata = json_patch(install_metadata, '{"dmarc_policy_override":"monitor"}')
WHERE id = <install-id>;
```

The supervisor picks up the change on its next reconcile (or
immediately for the relay-webhook path — every request re-reads
metadata from the DB).

## 8. Operational dashboards

Recommended metrics to scrape from AH (the GitHub + Slack runbooks
list the analogous channels):

- `email_supervisor_active_workers` — gauge of currently-running
  poll workers.
- `email_supervisor_consecutive_failures{install_id}` — per-install
  failure counter. Sustained `>= 3` raises the "mailbox degraded"
  alert; `>= 30` raises "mailbox unreachable".
- `email_dispatcher_inbound_total{verdict}` — counter of inbound
  emails per DMARC verdict (`pass`, `quarantine`, `reject`,
  `unbound_drop`).
- `email_dispatcher_outbound_total{result}` — counter of outbound
  reply attempts per result (`success`, `suppressed_bounce`,
  `smtp_error`).
- `email_dmarc_quarantine_depth` — gauge of the entries in the
  in-memory quarantine log.

Alerts:

- `email_supervisor_consecutive_failures > 3 for 5 minutes` →
  page operator.
- `email_dmarc_quarantine_depth > 100` → list the quarantine: a
  sender failing DKIM in volume is spoofing the domain or has a broken
  signing setup.
- `email_dispatcher_outbound_total{result="smtp_error"} > 10/min` →
  MTA outage.

## 9. References

- RFC 5321 (SMTP)
- RFC 5322 (Internet Message Format)
- RFC 9051 (IMAP4rev2)
- RFC 6376 (DKIM)
- RFC 7208 (SPF)
- RFC 7489 (DMARC)
- Mailpit (test fixture MTA): <https://mailpit.axllent.org/>
- Fastmail IMAP/SMTP endpoints: <https://www.fastmail.help/hc/en-us/articles/360060591153>
- Migadu IMAP/SMTP endpoints: <https://www.migadu.com/guides/quickstart/>
