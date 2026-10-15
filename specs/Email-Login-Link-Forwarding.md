---
title: Scoped Email One-Time Login-Link Forwarding
status: Draft
last_updated: 2026-09-08
---

# Scoped Email One-Time Login-Link Forwarding

## Summary

Several provider logins (e.g. Claude Code's email sign-in link, and many "verify it's you"
challenges) arrive **by email**. Completing them unattended is what makes a durable browser
identity session _extremely_ durable
([Credential-Automation.md](Credential-Automation.md) §"Durability as a user-controlled
spectrum"). The blunt way to enable that — grant Agent Harbor read access to the user's whole
inbox — is a large, dangerous privilege. This spec defines the **minimal-privilege alternative**:
the user forwards **only** the relevant login/verification emails to a secret Agent-Harbor
address, so AH sees the one-time link and nothing else.

It is a standalone feature with deliberately delicate security properties, and it is one option on
the unattended-authentication **autonomy dial** — strictly less privileged than inbox-read access,
strictly more capable than TOTP/passkey alone.

## How it works

1. **Provisioning.** For an account, AH mints a secret, unguessable, per-account inbound address
   (e.g. `alice.login-<opaque-token>@mail.agent-harbor.com`; address model in [Communication-Channels.md](Communication-Channels.md) "Inbound email: agent mailboxes"). The user creates a **filter/forwarding
   rule** in their own mail provider that forwards messages matching the provider's login/verify
   senders (and only those) to that address. The user retains full control and can disable the rule
   at any time; the address is rotatable.
2. **Correlation.** When AH initiates a login/refresh that it expects to trigger an email, it
   records a **pending-link request** with a nonce and an expected sender/subject shape and a short
   time window.
3. **Receipt.** The forwarded mail lands on AH's **Email-Channel inbound** surface
   ([Communication-Channels.md](Communication-Channels.md) §"Email Channel"), which already does DKIM/SPF verification and inbound
   routing. AH authenticates the message, extracts the one-time link/code, and — only if it matches
   a pending request — hands it to the running login flow to complete the sign-in.
4. **Completion.** The login flow follows the link / enters the code in the executor browser; the
   pending request is consumed (single-use) and the durable session is refreshed.

## Threat model (the hard part)

The forwarded link is a **bearer credential** — anyone who can deliver a valid-looking login mail
to the secret address could hijack a sign-in. The design must therefore enforce, at minimum:

- **Address secrecy + rotation.** The inbound address is high-entropy, never logged in cleartext
  beyond where required, and rotatable on demand and on suspected compromise.
- **Sender authentication.** Accept only DKIM/SPF-valid mail whose authenticated domain is on a
  per-provider **allowlist** of legitimate login/verify senders. Reject everything else silently.
- **Initiation correlation.** Act on a link **only** when it correlates to a login AH itself just
  initiated (matching nonce/shape within the time window). An unsolicited "login link" — even from a
  valid provider domain — is dropped, defeating attacker-initiated login injection.
- **Confidentiality + single-use + timing.** The channel is confidential end to end; each pending
  request is consumed exactly once; links past their (short) window are refused; replays are
  rejected.
- **Isolation from the agent.** The inbound reader and the link handoff run as a **trusted, brokered
  component outside the LLM agent's reach** (same domain-isolation posture as
  [Restricted-Sessions-and-Credential-Isolation.md](Restricted-Sessions-and-Credential-Isolation.md)):
  the agent never sees the mailbox, the address, or the raw link.
- **Bounded blast radius + user control.** Only provider login/verify mail is ever forwarded (a
  user-owned filter, not inbox access); the user can revoke instantly; AH audits every consumed
  link (metadata only, never the link/code).

## Per-provider link survey (D5, initial)

Confirmed 2026-09-09; expand per provider before implementation:

- **Anthropic / Claude** — passwordless; magic-link / one-time code is the primary factor. Emails are
  sent from **`no-reply-…@mail.anthropic.com` (via SendGrid)** — the DKIM/SPF sender allowlist anchor.
  **Cross-device wrinkle:** clicking the link on a _different_ device than the one that requested it
  yields a **verification code** to enter on the requesting device, rather than authenticating
  directly. So AH must either originate the request from the same browser context that will consume
  the link (treated as the "original device"), or capture and relay the emitted code back into the
  requesting session. The forwarding design must handle both link and code shapes.
- **OpenAI / ChatGPT, Cursor** — email one-time code / magic-link appears as a **new-device
  verification** fallback; survey exact sender domains + link/code format before adding them to the
  allowlist.

This survey feeds the sender-allowlist and the link-vs-code extraction logic in M4.

## Relationship to other specs

- Modeled as an **Email-OTP / magic-link `AuthenticatorService`** in the authenticator set
  ([Credential-Automation.md](Credential-Automation.md)), selected by the autonomy policy only when
  the user has granted this channel.
- Reuses [Communication-Channels.md](Communication-Channels.md) §"Email Channel" inbound (DKIM/SPF, inbound bridges) — it is not a new
  mail stack.
- The exact per-provider link/sender/format details and the end-to-end feasibility are **discovery
  item S5**; this spec is the design + threat-model target that S5 fills in.

## Milestones

Delivered as discovery spike **D5 (S5)** (design + threat model + per-provider link survey) and
implementation milestone **M4** of
[`Credential-Automation.milestones.org`](../milestones/Credential-Automation.milestones.org).

## Related specs

[Credential-Automation.md](Credential-Automation.md) ·
[Communication-Channels.md](Communication-Channels.md) §"Email Channel" ·
[Interactive-Login-Requests.md](Interactive-Login-Requests.md) ·
[Restricted-Sessions-and-Credential-Isolation.md](Restricted-Sessions-and-Credential-Isolation.md) ·
[Credentials-Management.md](Credentials-Management.md).
