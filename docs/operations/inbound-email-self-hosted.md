# Self-hosted inbound email (agent mailboxes)

This guide sets up **agent mailboxes** on a self-hosted Agent Harbor server:
the addresses agents receive mail at — login links forwarded by users
(`{slug}.login-<token>@…`), replies to feedback requests and manager mail
(`{slug}.manager@…`). The model is specified in
[Communication-Channels.md §"Inbound email: agent mailboxes"](../../specs/Communication-Channels.md#inbound-email-agent-mailboxes);
the configuration keys are in
[Configuration.md §`[inbound-email]`](../../specs/Configuration.md#inbound-email-section).

Audience: operators of a self-hosted deployment. The hosted platform
(`mail.agent-harbor.com`) is configured in the `agent-harbor/infra` repository
and is not covered here.

Every backend below ends in the same place: Agent Harbor verifies the sender
itself (DKIM and DMARC alignment; SPF is not used), routes the message by its
**envelope recipient** — never by `To:`, which on forwarded mail names the
user's own address — and dispatches it by purpose. Login mail is held for a
pending login in the server database; named purposes go to the Email Channel
install for that mailbox; anything else is dropped and recorded in the audit
log (`audit_events`, `event_type` `inbound_email_dispatch`, metadata only).

## 1. Choose the address template

Pick a domain (or a mailbox on one) that receives mail for the agent
mailboxes, and set **exactly one** of the two keys in the server's TOML
(`ah-rest-server --config`, or the daemon's configuration):

```toml
[inbound-email]
# A dedicated domain or subdomain: alice.manager@ah.example.com
address-template = "{slug}.{purpose}@ah.example.com"

# Single-user deployment, no slug: manager@ah.example.com
# address-template = "{purpose}@ah.example.com"

# Plus-addressing on one mailbox: in+alice.manager@ah.example.com
# address-template = "in+{slug}.{purpose}@ah.example.com"
```

`mail-domain = "ah.example.com"` is shorthand for the first form. The domain
must receive mail **only** for Agent Harbor: every address on it is read as an
agent mailbox.

Generate the login mail key, which seals login mail held for a pending login
(32 random bytes; every replica of a deployment shares one value):

```sh
openssl rand -hex 32   # AH_INBOUND_LOGIN_MAIL_KEY
```

A server on PostgreSQL with inbound mailboxes refuses to start without it; a
single SQLite server without it uses a per-process key (held login mail does
not survive a restart).

Then choose **one** backend (several may run side by side).

| Backend                                     | Needs                                              | Section |
| ------------------------------------------- | -------------------------------------------------- | ------- |
| IMAP catch-all mailbox                      | a mailbox provider with catch-all routing          | 2       |
| Relay webhook (Mailgun, SendGrid, Postmark) | the domain's MX at the provider; public HTTPS URL  | 3       |
| Cloudflare Email Worker                     | the domain on Cloudflare; public HTTPS URL         | 4.1     |
| Amazon SES receipt rule + Lambda adapter    | SES receiving in your AWS region; public HTTPS URL | 4.2     |
| Your own adapter (MTA hook, …)              | a signed `POST` to the inbound message API         | 4       |

## 2. IMAP catch-all mailbox

The server polls one **dedicated** mailbox that receives all mail for the
domain (a catch-all), over IMAPS. Nothing needs to reach the server from the
internet.

### 2.1 The mailbox

1. Create a mailbox used for nothing else, e.g. `catchall@mailhost.example.com`.
2. Route every address of the agent-mailbox domain to it (Google Workspace:
   _Apps → Gmail → Routing → "Catch-all"_ / default routing for the domain;
   Fastmail / Migadu: catch-all alias; Postfix: a virtual catch-all
   `@ah.example.com catchall@…`).
3. Send a test message to `anything@ah.example.com`, open it in the mailbox
   and look at the **topmost** trace headers. Find the one that names the
   address you sent to:
   - `Delivered-To: anything@ah.example.com` — Gmail / Google Workspace and
     most delivery agents. Use `delivered-to` (the default).
   - `X-Original-To: anything@ah.example.com` with `Delivered-To` naming the
     catch-all mailbox itself — Postfix virtual catch-alls. Use
     `x-original-to`.
   - `Envelope-To:` (Exim) or `X-Forwarded-To:` — use `envelope-to` or
     `x-forwarded-to`.

   If none of them names the original address, this provider cannot be used
   for the IMAP backend.

### 2.2 Why the mailbox must be dedicated

IMAP has no envelope, so the recipient comes from that trace header — and a
sender can write any header into a message. Agent Harbor therefore reads
**only the topmost occurrence** of the configured header (the one the
receiving provider prepended last, above anything the sender wrote), never a
deeper one, never a different header as a fallback, and never `To:` or `Cc:`.
A message without the header is dropped and audited
(`no_original_recipient`). This is sound only when every message in the
mailbox arrived through the provider's catch-all routing, which stamps that
header. On a shared or personal mailbox, mail that got there another way
carries only sender-written headers. (Each purpose still requires a
DKIM-authenticated sender, and a forged header can only address a mailbox the
sender could have mailed directly — but do not rely on that.)

### 2.3 Configuration

```toml
[inbound-email]
address-template = "{slug}.{purpose}@ah.example.com"

[inbound-email.imap]
host = "imap.gmail.com"
username = "catchall@mailhost.example.com"
# port = 993                      # default 993 with TLS, 143 without
# tls = true                      # implicit TLS; verified against the system trust store
# mailbox = "INBOX"
# recipient-header = "delivered-to"   # or x-original-to, envelope-to, x-forwarded-to
# poll-interval-seconds = 30          # 5 to 3600
```

Runtime secret (environment of the server process, never the TOML):

```sh
AH_INBOUND_EMAIL_IMAP_PASSWORD=<app password of the catch-all mailbox>
```

For Google accounts use an app password (2-Step Verification on). The server
refuses to start when the `imap` table is invalid, when it has no address
template, or when the password is missing. `tls = false` is for a server on
the same host or a local TLS-terminating proxy only.

### 2.4 Operation

Each poll logs in once and does all its work on that one connection: it
fetches up to 100 unseen messages **without** marking them, hands each to
sender verification and dispatch, and marks it `\Seen` once that decided.
Polling therefore costs one login per poll interval however much mail
arrives, which keeps the catch-all clear of providers' login throttling. A
temporary failure (DNS, a full dispatch queue) leaves the message, and every
message after it, unseen for the next poll. If the connection drops during a
poll, the poll stops without reconnecting; messages it had not yet marked are
fetched again by the next poll. A crash between dispatch and marking delivers a
message twice at most: login mail is single-use and the Email Channel
deduplicates by `Message-ID`. Processed messages stay in the mailbox (seen);
expire them with a provider retention rule — they may contain login links.

Audit records of IMAP mail carry `adapter_key_id = "imap"` and
`nonce = "uid-<IMAP UID>"`.

## 3. Relay webhooks (Mailgun, SendGrid, Postmark)

Point the domain's MX at the provider, add a catch-all route to the Agent
Harbor endpoint, and give the server the provider's webhook secret. The
provider must send the **raw message**: Agent Harbor verifies DKIM itself,
which needs the exact bytes. A payload with only parsed fields is refused
`400` with the name of the setting to turn on.

| Provider | Endpoint                                                                 | Required provider setting                                                                                                                                                        | Recipient field       | Server secret                                                                   |
| -------- | ------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------- | ------------------------------------------------------------------------------- |
| Mailgun  | `https://<server>/api/v1/inbound-email/relay/mailgun/mime`               | a route `catch_all()` (or `match_recipient(".*@ah.example.com")`) with `forward("<endpoint>")`; the URL **must end in `mime`**, which makes Mailgun post `body-mime`             | `recipient` (RCPT TO) | `AH_INBOUND_EMAIL_MAILGUN_SIGNING_KEY` — the account's HTTP webhook signing key |
| SendGrid | `https://<server>/api/v1/inbound-email/relay/sendgrid`                   | Inbound Parse host for the domain with **"POST the raw, full MIME message"** checked, and a Parse webhook security policy with signature verification attached to it (see below) | `envelope.to`         | `AH_INBOUND_EMAIL_SENDGRID_VERIFICATION_KEY` — the policy's `public_key`        |
| Postmark | `https://<user>:<password>@<server>/api/v1/inbound-email/relay/postmark` | inbound stream with **"Include raw email content in JSON payload"** enabled; inbound domain forwarding (MX `inbound.postmarkapp.com`)                                            | `OriginalRecipient`   | `AH_INBOUND_EMAIL_POSTMARK_BASIC_AUTH=<user>:<password>`                        |

- A route without its secret answers `404`. The Mailgun and Postmark secrets
  are at least 16 printable characters and the SendGrid value must be a P-256
  public key; a malformed value stops the server.
- Each provider's own authentication is checked before the payload is used:
  Mailgun's HMAC over `timestamp + token` (±5 minutes), Postmark's Basic
  credentials (before the body is read), and SendGrid's ECDSA signature
  (`X-Twilio-Email-Event-Webhook-Signature` over the
  `X-Twilio-Email-Event-Webhook-Timestamp` value and the raw body, timestamp
  within ±5 minutes).
- **SendGrid signs Inbound Parse requests only when a security policy is
  attached** to the Parse host
  ([Securing your Inbound Parse Webhooks](https://www.twilio.com/docs/sendgrid/for-developers/parsing-email/securing-your-parse-webhooks)).
  Create a Parse webhook security policy with signature verification
  (`POST /v3/user/webhooks/security/policies` with signature enabled, or
  the Inbound Parse settings of the SendGrid app),
  attach it to the Parse host, and set
  `AH_INBOUND_EMAIL_SENDGRID_VERIFICATION_KEY` to the policy's `public_key`
  (base64, as SendGrid shows it; PEM armour is accepted). Without a policy
  SendGrid sends no signature and every request is refused `401`. No proxy is
  needed; the server verifies the signature itself.
- Accepted mail is answered `200`; a temporary failure `503`, which every
  provider retries. Mail rejected by the sender's DMARC policy is also `200`.
- These endpoints are separate from the Email Channel's per-install relay
  webhook (`/api/v1/chat/email/relay-webhook/<secret>`, `email-cutover.md`
  §2.3), which serves a tenant's own bot mailbox on the tenant's domain.
- The front-door rate limit also covers relay requests (default 60
  a minute; `requests_per_second` in the server TOML's `[rate_limit]` table
  raises it). A busy domain behind one provider may need a higher limit.

## 4. Cloudflare Email Worker, Amazon SES, or your own adapter

Any program that can make an HTTPS request can deliver mail through the
provider-neutral inbound message API, `POST /api/v1/inbound-email/messages`:
the raw message as the body, the envelope in `X-AH-Envelope-To` /
`X-AH-Envelope-From` / `X-AH-Received-At`, and an HMAC signature under an
adapter key. The contract, with a test vector, is in
[Communication-Channels.md §"The inbound message API"](../../specs/Communication-Channels.md#inbound-email-agent-mailboxes).

Adapter keys are runtime secrets of the server:

```sh
AH_INBOUND_EMAIL_KEYS=<keyid>=<secret>[,<keyid>=<secret>...]   # secret: openssl rand -hex 32
AH_INBOUND_EMAIL_REVOKED_KEY_IDS=<keyid>[,...]                 # optional
```

### 4.1 Cloudflare Email Routing on your own domain

The reference adapter is `services/cloudflare/inbound-email-worker` in the
`agent-harbor/infra` repository: an `email()` handler that posts
`message.raw`, `message.to` and `message.from` to the inbound message API,
signed with its key (a wrangler secret), retrying `5xx` and `429` with
backoff. Deploy a copy on your zone with your server's URL and its own
`<keyid>`.

Routing rules match either one literal address or, with the catch-all, every
address of the zone; there is no pattern matcher
([Cloudflare: Email Routing addresses](https://developers.cloudflare.com/email-routing/setup/email-routing-addresses/),
[Cloudflare API: create routing rule](https://developers.cloudflare.com/api/resources/email_routing/subresources/rules/methods/create/)):

- **Catch-all rules exist only for the zone apex.** If the agent-mailbox
  domain is the apex (`example.com`, dedicated to Agent Harbor), route the
  catch-all to the Worker and use `"{slug}.{purpose}@example.com"`.
- **On a subdomain** (`ah.example.com`) Email Routing has no catch-all;
  every literal address needs its own rule, and a separate zone for the
  subdomain needs an Enterprise plan
  ([Cloudflare: subdomain setup](https://developers.cloudflare.com/dns/zone-setups/subdomain-setup/)).
  Use **subaddressing** instead: enable subaddressing for the zone, create
  one rule `in@ah.example.com` → Worker, and use the plus-addressing
  template:

  ```toml
  [inbound-email]
  address-template = "in+{slug}.{purpose}@ah.example.com"
  ```

  `in+alice.manager@ah.example.com` matches the `in@` rule, and the Worker
  sees the full address in `message.to`, which it passes on as the envelope
  recipient. To keep `{slug}.{purpose}@` addresses on a subdomain, use
  Amazon SES (4.2) instead.

### 4.2 Amazon SES receiving

An SES receipt rule whose recipient condition is a domain name matches every
address at exactly that name: `mail.example.com` matches every address at
`mail.example.com` and none at `example.com` or other subdomains
([Amazon SES: receipt rules](https://docs.aws.amazon.com/ses/latest/dg/receiving-email-receipt-rules-console-walkthrough.html)).
So it serves the plain `"{slug}.{purpose}@<mail-domain>"` template on a
subdomain too. This is what the hosted platform runs. The reference
implementation is the `inbound_email` block of the AWS root in the
`agent-harbor/infra` repository, its Lambda adapter
(`inbound_email_adapter.py`) and the "Agent Harbor Inbound Email" runbook:

1. Verify the mail domain in SES in a region that supports receiving, and
   point its MX at that region's inbound endpoint only after the adapter key
   is in place. SES accepts the mail either way; without a key the adapter
   sends nothing, and the message waits in the failure queue until its stored
   copy expires.
2. Create a receipt rule with the mail domain as its only recipient, TLS
   required and spam scanning on, whose actions store the raw message in a
   private S3 bucket (encrypted, with a short expiry) and invoke a Lambda
   function asynchronously.
3. The Lambda reads the stored message and posts it to the inbound message API
   with the envelope recipients from the SES event, signed under its own
   `<keyid>` (keep the secret in a secrets manager, not in the function's
   environment). Derive the nonce from the message, so a retry or a replay is
   deduplicated. Delete the stored copy on `202`; keep it on `401`, `403`,
   `404` or exhausted retries and send the event to a failure queue for
   replay.

### 4.3 Rate limits

Signed adapter traffic is rate-limited **per adapter key**, not per client
IP: Worker subrequests and Lambda functions share egress addresses with
other tenants of their platform. A
request whose `X-AH-Signature` names a configured, unrevoked key with a fresh
timestamp counts against `inbound-email.adapter-requests-per-minute` (default 3000) for that key; anything else on the route (unsigned, unknown or revoked
key, stale timestamp) counts against the general limit. Key ids
are not secret, so someone who knows one can spend that key's allowance with
requests that are then refused `401`; the adapter sees `429` and retries.

☐ Planned: the key's allowance is charged only after the signature verifies, and
failed signatures are counted for each pair of key and client address
(`inbound-email.bad-signatures-per-minute`). Behind a reverse proxy, list its
address in `webui.trusted-proxies`, which `ah-rest-server --config` then reads
too. _Design choice, 2026-12-28._

## 5. NixOS module

On NixOS, the `services.agent-harbor.access-point` module
([nix/nixos-modules/README.md](../../nix/nixos-modules/README.md#inbound-email-agent-mailboxes))
renders the `[inbound-email]` section from typed options and passes the secrets
to the server without copying them into the Nix store. Each
`inboundEmailSecrets.*File` names a runtime file holding only the raw value
(for example a sops-nix or agenix secret path); the unit loads it with systemd
`LoadCredential=` and exports it as the matching `AH_INBOUND_*` variable.

```nix
{ config, ... }:
{
  services.agent-harbor.access-point = {
    enable = true;

    settings.inboundEmail = {
      enable = true;
      # Exactly one of the two:
      addressTemplate = "{slug}.{purpose}@ah.example.com";
      # mailDomain = "ah.example.com";

      # IMAP catch-all backend (section 2); omit for the other backends.
      imap = {
        host = "imap.gmail.com";
        username = "catchall@mailhost.example.com";
        # recipientHeader = "x-original-to";
        # pollIntervalSeconds = 30;
      };

      # adapterRequestsPerMinute = 3000;   # section 4.3
    };

    inboundEmailSecrets = {
      # Required on PostgreSQL; optional on a single SQLite server.
      loginMailKeyFile = config.sops.secrets."agent-harbor/inbound-login-mail-key".path;
      # Required with `imap`.
      imapPasswordFile = config.sops.secrets."agent-harbor/inbound-imap-password".path;
      # Section 3 / 4, as needed:
      # adapterKeysFile = "/run/secrets/inbound-email-keys";   # <keyid>=<secret>,...
      # mailgunSigningKeyFile = "/run/secrets/inbound-mailgun-signing-key";
      # sendgridVerificationKeyFile = "/run/secrets/inbound-sendgrid-public-key";
      # postmarkBasicAuthFile = "/run/secrets/inbound-postmark-basic-auth";
    };
  };
}
```

A misconfiguration the server would refuse at start fails the NixOS evaluation
instead: both or neither of `addressTemplate` / `mailDomain`, agent mailboxes on
PostgreSQL without the login mail key, `imap` without its password, or a secret
file inside the Nix store. If your serving EnvironmentFile (`secretsFile`)
already carries one of the variables, list its name in
`inboundEmailSecrets.fromEnvironmentFile` instead of setting the file option.

## 6. Verify

1. Start the server and check its log for configuration errors.
2. Send a mail from a DKIM-signing provider to an unknown purpose, e.g.
   `alice.test@ah.example.com`, and look for its record:

   ```sh
   sqlite3 <db> "select reason, details from audit_events \
     where event_type = 'inbound_email_dispatch' order by id desc limit 5;"
   ```

   Expect `unknown_mailbox` with `verdict` `authenticated`. `unauthenticated`
   means the sender's DKIM did not verify (or the message was altered on the
   way); `no_original_recipient` (IMAP) means the recipient header is wrong
   (section 2.1); no record at all means the mail never reached the server
   (check the backend's own logs, or the `400`/`401` answers of a relay).

3. Login mail is accepted only for a registered login address with a pending
   login, from the sender the login expects (for Claude, `mail.anthropic.com`).
