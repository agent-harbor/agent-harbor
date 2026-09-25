---
title: Automated Credential Management & Refresh
status: Draft
last_updated: 2026-09-08
---

# Automated Credential Management & Refresh

## Summary

Agent Harbor already **stores and syncs** agent credentials well: the zero-knowledge vault
([Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md), M0–M17 complete)
mirrors the local credential registry ([Credentials-Management.md](Credentials-Management.md)) as
end-to-end-encrypted objects across a user's executors. What it does **not** yet do is **manage
the credential lifecycle**: it cannot reliably say when a credential will stop working, it cannot
recover one without a human at a keyboard, and it cannot get through the login flows and 2FA
prompts that guard every real provider.

This spec defines the work that delivers the user-facing goal — a **sophisticated Credentials &
Sessions page** (WebUI + TUI) listing every agent credential with its status, expiry, and refresh
state, backed by a subsystem that **automates LLM-agent credential refresh** to whatever degree
the user authorizes.

**This document is a living design doc, and the initiative is discovery-first.** Large parts of a
correct design depend on facts we do not yet fully have — how each agent handles its credentials,
what login configurations each provider can present, which credential types are automatable vs.
require escalation. So the plan front-loads **research spikes whose output is documented
knowledge**, and gates the prescriptive implementation on them (see §Discovery). The sections
below record the design conclusions reached so far; the spikes will confirm, correct, and fill
them in.

## The two-layer credential model (the organizing principle)

The load-bearing realization: there are **two credential layers with very different lifetimes**,
and the durable one is a browser login, not a token.

1. **Durable identity layer — the browser login session** at the IdP (Google / OpenAI / Anthropic
   accounts). Long-lived. The user can push it toward _effectively permanent_ by granting AH the
   means to satisfy periodic "verify it's you" challenges unattended (see §Autonomy).
2. **Ephemeral agent-token layer — the rotating OAuth tokens** the agent actually uses.
   Short-lived, per-machine, disposable.

Because layer 2 is cheap and disposable as long as layer 1 is alive, the **core capability is
robust per-provider browser login automation**, invoked on demand: when a machine's token lineage
breaks, AH does not juggle tokens — it **re-runs the provider login flow** in a browser that still
holds the durable identity session (usually near-silent: the IdP says "already signed in →
Continue"). Everything else in this spec supports that capability.

## Goals

1. **Visibility.** One page (WebUI, mirrored in TUI) listing all agent credentials, 2FA factors,
   and browser sessions with **per-executor** status, expiry/health, last-refresh, and an
   actionable urgency state.
2. **Automated recovery.** Re-run the login flow (and, where needed, solve 2FA) to recover a broken
   credential lineage without a human — to the degree the autonomy policy allows.
3. **Login-flow mastery.** Support _any_ login configuration a provider or user account might
   present — password, TOTP, WebAuthn/passkey, email magic-link, SMS, SSO, device-code.
4. **Correct multi-executor behavior.** Never invalidate credentials by using one lineage on two
   machines (see §Credential kinds).
5. **Provable correctness.** Strong integration tests against a hermetic mock provider, plus a
   gated live suite against dedicated per-provider accounts.

## Non-goals

- The vault crypto/sync, device enrollment, team sharing, recovery — delivered by
  [Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md).
- The user's **own Agent Harbor platform login** and its 2FA — that is platform account security,
  a different subsystem from _third-party provider_ 2FA driven during a refresh.
- Restricted/kiosk isolation of credential-bearing browsers from the agent —
  [Restricted-Sessions-and-Credential-Isolation.md](Restricted-Sessions-and-Credential-Isolation.md)
  (related and composable, but orthogonal).

## Scope emphasis: subscription paths first

The hard, valuable problem is the **subscription / OAuth** credentials (Codex/ChatGPT, Claude,
Cursor, Gemini, Grok subscription logins): they rotate, they invalidate across machines, and
recovering them means driving a real login flow with 2FA. **This initiative is centered on them.**

**API keys are the easy case and are largely handled already.** A provider API key is a static
secret with no refresh, no rotation, and no multi-machine hazard; the existing vault stores and
syncs it as a single shareable object, and it needs none of the per-executor lineage, refresh
orchestration, or login automation below. Where an agent supports an API-key mode (all of them) or
a long-lived issued token (Claude `setup-token`, OpenRouter key), that path is the trivial fallback
and the recommended choice for headless/CI use — the machinery in this spec exists for the
subscription paths that _cannot_ use it.

## Discovery (Phase 0 — spikes that gate implementation)

Each spike produces a documented artifact, reviewed before the dependent implementation begins:

- **S1 — Per-agent credential handling.** For every supported agent: token type(s), on-disk paths,
  rotation/reuse behavior, the agent's own refresh path, and what triggers invalidation. Uses the
  `third-party/` source clones in this workspace (codex, gemini-cli, goose, continue, cline,
  opencode) plus targeted web research. → _per-agent credential matrix._
- **S2 — Per-provider login-flow configurations.** Every auth method a provider/account might
  present, each tagged automatable-unattended / needs-escalation / impossible. → _per-provider
  login-method matrix._
- **S3 — Credential-type × capability taxonomy.** For each type (cookie, saved password, passkey,
  TOTP, email-link, SMS): can AH store / satisfy unattended / migrate it? → _taxonomy table._
- **S4 — Escalation mechanisms.** Remote desktop vs direct CDP screencast+input vs local-login
  handoff; and the passkey-from-WebUI question (below). → _escalation decision record._
- **S5 — Scoped email one-time-link forwarding.** → design + threat model in
  [Email-Login-Link-Forwarding.md](Email-Login-Link-Forwarding.md).
- **S6 — Weekly-limit reset mechanics (Codex/ChatGPT).** How reset count/expiry is exposed and how
  a reset is triggered headlessly (CLI/WebUI). → _reset-capability findings._

> **Status:** D1–D3 are drafted in
> [Credential-Automation-Discovery.md](Credential-Automation-Discovery.md) (per-agent credential,
> per-provider login-method, and credential-type × capability matrices). Headline findings:
> Codex/ChatGPT refresh-token **reuse-detection is confirmed in source** (per-executor lineage
> validated); only **password+TOTP-with-seed** or a **long-lived issued token** are reliably
> unattended; the **email-link channel is the sole unattended path for passwordless Anthropic**; and
> **Google/Gemini is escalation-first** (DBSC binds the session to the device — no migration; needs
> a headed login on the automation host). D4–D6 remain.

## Credential kinds and multi-executor strategy

Rotating OAuth tokens use **refresh-token rotation with reuse detection** (OAuth 2.0 Security BCP,
RFC 9700): a refresh mints a new token _and_ invalidates the old one, and presenting an
already-rotated token can invalidate the whole family. So the same live token on two machines is a
self-inflicted invalidation. The vault's "sync one object everywhere" model is therefore only safe
for one of three kinds:

| Kind                                  | Examples                                                      | Multi-executor strategy                                                                                                                                             |
| ------------------------------------- | ------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Static API key**                    | `XAI_API_KEY`, Anthropic API key                              | **Shareable** — one vault object synced to all executors.                                                                                                           |
| **Rotating OAuth/subscription token** | Codex/ChatGPT, Claude OAuth, Cursor, Gemini OAuth, Grok OAuth | **Per-executor lineage** — never cross-apply; stored as **executor-scoped** vault objects (backed up + visible fleet-wide, but never applied onto another machine). |
| **Browser cookie session**            | cookie-based logins                                           | Per-machine; migratable only when not device-bound — [Browser-Session-Migration.md](Browser-Session-Migration.md).                                                  |

**What is safe to share** across executors: static keys, TOTP seeds, soft-passkeys, and
enrollment/browser-login material — _not_ live rotating tokens.

**Claude is the easy subscription case, via first-class `setup-token` support.** For a Claude
subscription account (Pro/Max/Team/Enterprise), AH drives **one** interactive login to mint a
~1-year `CLAUDE_CODE_OAUTH_TOKEN` (`claude setup-token`), then stores it as a **shareable long-lived
issued token** — synced fleet-wide, exempt from per-executor lineage and refresh orchestration, and
re-minted only on expiry. (The token is model-requests-only; a conflicting `ANTHROPIC_API_KEY` must
be unset at projection since it takes precedence.) This collapses Claude's subscription path to
nearly the API-key case for a year at a time.

**And this is a whole category, not a Claude special case.** Many agents now offer a subscription-
backed long-lived credential AH can mint/import once and share fleet-wide — Copilot (fine-grained
PAT with `Copilot Requests`, up to 1yr/non-expiring), Cursor (`CURSOR_API_KEY`, drawing the shared
subscription pool), Warp/Kiro/Amp/ClinePass/Augment, and Codex **Business/Enterprise**
(`CODEX_ACCESS_TOKEN`, short ~7–90d cycle). These are catalogued in
[Agent-Subscription-Auth.md](Agent-Subscription-Auth.md). The genuinely hard rotating-OAuth cases
that require per-executor lineage + repeated login-flow recovery therefore narrow to **consumer
Codex** (Plus/Pro/Free — proven reuse-detection, no portable token) and **Gemini/Antigravity**
(DBSC + on-device cached OAuth only). The login-automation effort (M2/M3) concentrates there.

## Per-executor lineage and the profile model

`Credentials-Management.md §"AH-Managed Agent Homes and Subscription Token Refresh"` already keeps a
persistent per-`(agent)` home so the agent's own rotation carries forward on **one** machine. This
initiative extends that home to **per-`(agent, account, executor)`** — each executor owns its own
lineage and never consumes another's rotating token.

- **Why AH owns a profile dir at all.** To pre-accept the agent's onboarding screens and apply
  AH-relevant settings while keeping the user's real HOME out of the write path. The cost is losing
  the agent's existing memory/config; a distinct **reuse-user-home** option trades isolation for
  that access (source-only imports from real HOME already exist).
- **Profile-safe detector.** A preflight that inspects a home (managed or reused) and verifies the
  agent's onboarding/consent state is satisfied (first-run screens, telemetry/trust-folder prompts,
  config shape), repairing it or failing with a clear error rather than a mysterious mid-session
  hang.
- **VMs / devcontainers.** A guest is a machine. **Durable executors** get their own
  login/enrollment. **Ephemeral guests** do not receive a precious rotating token — they either
  proxy provider egress back to a holder that owns the lineage, or re-run the login flow; the token
  lineage is never copied around. `--use-persistent-memory` (default on) seeds a guest home with
  the lineage's credential + agent memory.
- **Team memory (admin-managed, out-of-repo).** The _memory/config_ analogue of the vault's team
  sharing: an admin curates a memory/config set (org skills, MCP config, house style) that
  propagates into AH local profiles across the fleet. Repo-stored memory (CLAUDE.md/AGENTS.md)
  stays the recommended default for team benefit; team memory covers what should not live in the
  repo but should still reach every executor.

## Unattended authentication: factors and the autonomy dial

"How durable / how unattended" is a **policy the user (or org) sets**, per account or fleet-wide —
a trade of convenience for granted trust:

| Autonomy level               | AH may satisfy unattended                  | Durability |
| ---------------------------- | ------------------------------------------ | ---------- |
| Human-always                 | nothing — raise a `LoginRequest` each time | lowest     |
| Stored factors               | TOTP seed, WebAuthn soft-passkey           | high       |
| + Email link                 | email OTP / magic-link (scoped forwarding) | very high  |
| + SMS (AH-controlled number) | SMS OTP                                    | highest    |

The authenticator set (`ah-authenticator`, today built but **unwired**) is bridged into the login
flow and extended:

- Wire `AuthenticatorRegistry` into the login driver: on a detected 2FA challenge, build a
  `FactorChallenge`, route it through the registry, and return the response.
- **Vault-backed factor store**: replace the in-memory `TwoFactorSeedStore` with vault objects
  under `SecretTier::TwoFactor` (TOTP seeds + soft-passkeys), synced so an account enrolled once
  refreshes unattended on any executor; bind the decryption audit to `audit_events`.
- **New Email-OTP / magic-link authenticator** (inbox-gated, brokered) —
  [Email-Login-Link-Forwarding.md](Email-Login-Link-Forwarding.md).
- **Human fallback**: SMS/push/recovery-code, or anything unsatisfiable, raises a durable
  `LoginRequest` ([Interactive-Login-Requests.md](Interactive-Login-Requests.md)).
- Enrollment: `ah credentials 2fa add-totp|add-passkey|list|remove`, plus REST + a WebUI panel
  (never displays a seed/code).

### Passkeys — two very different models

_Relaying_ a passkey from the AH WebUI (origin `agent-harbor.com`) to satisfy a provider login is
**blocked** by WebAuthn origin binding — the assertion is scoped to the WebUI's origin, not the
provider's. But **AH acting as the authenticator at the provider's own origin works**, and is the
strongest escalation-_eliminating_ path:

- **AH-managed login passkey (opt-in — the preferred unattended-login mechanism where supported).**
  In a one-time, user-approved setup, AH generates a software passkey (the existing
  `SoftTokenAssertionSigner` / `SoftTokenCredential`), the user registers its **public key** on their
  provider account ("add a passkey"), and AH seals the **private key** in the vault. Thereafter the
  login flow AH drives — navigated to the _provider's_ origin — completes the WebAuthn ceremony
  itself by loading that credential into the driven browser via a **CDP virtual authenticator**
  (`WebAuthn.addVirtualAuthenticator` + `addCredential`, the same technique AH's device-verification
  E2E already uses). Login becomes **fully unattended, with no remote-desktop escalation, independent
  of what device the user views the WebUI from** — the answer to the remote-login problem: the login
  happens in AH's browser on the executor, not on the user's viewing device, and needs no
  locally-installed client there.
- **Caveats:** works only where the provider accepts a **non-attested software passkey** as a login
  factor (attestation-enforcing RPs reject it — a per-provider fact to confirm; extends D2), and
  where the passkey can be a **passwordless** sign-in or AH also holds the first factor. It is AH
  holding a _login credential_ to the user's account, so it is strictly opt-in (a high tier on the
  autonomy dial), vault-sealed (hardware-bound unlock preferred), and **revocable** (the user deletes
  the AH passkey from their provider account to cut off access). The one-time enrollment is the single
  human touchpoint. Google/DBSC accounts remain escalation-first.
- **Hardware passkeys / caBLE** remain human-only (origin binding + BLE proximity to the executor);
  those fall back to the D4 escalation surfaces (LocalDesktop / RemoteView / local-device handoff).

## Refresh urgency (per-executor, reactive-first)

The routine access-token refresh is the _agent's own job_; AH should not preempt it.
`RefreshUrgency` means **"this executor's lineage needs an AH-driven action the agent cannot
perform itself,"** driven, in priority order, by:

1. **Reactive invalidation** — the proxy sees 401/403 (already wired, `llm-api-proxy`). The dominant
   real trigger; fires on the reuse-detection event.
2. **Identity-session / refresh-token expiry** requiring a **full re-login** (with 2FA) — the case
   where lead-time/proactive scheduling genuinely helps.
3. **Static-key rotation policy** (optional).

Urgency is computed per `(agent, account, executor)`; the WebUI shows a **per-executor status
matrix**, not one global status. The recovery action for all three is the same: re-run the login
flow on that executor.

## Hot-swap, the serving/lineage split, and warm alternates

When an account hits its session/weekly budget, the LLM proxy **hot-swaps** to an alternate account
mid-session. **The swap mechanism is per-agent, not universal** — there is _no_ single safe
proxy-side path for every agent. It is chosen by `AgentSoftware::credential_switching_capability()`,
governed by whether the agent re-reads its credential file during a retry
([Credentials-Management.md §Runtime Credential Switching](Credentials-Management.md); authoritative
per-agent evidence in
[3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md](3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md)):

- **Dynamic HOME-credential switch** — for agents that re-read the credential before each retried
  request, AH rewrites the credential in the agent's **managed HOME** and returns a retry-inducing
  synthetic fault. **No agent currently qualifies.** This was previously claimed for Claude Code via
  `apiKeyHelper` at TTL 0; that was withdrawn on 2026-09-25 because the helper supplies an Anthropic
  **API key** and AH only projects subscription OAuth credentials, so the switched credential could
  never authenticate (`401 API key is invalid`). Proxy-side emulation of Claude remains genuinely
  fragile — Claude uses **version-pinned beta/version headers** and resists request emulation — but a
  fragile path that works beats an elegant one that cannot authenticate.
- **Proxy-side auth switching** — for agents that _cache_ the credential for the process (Codex,
  Qwen, Gemini API-key, Grok, Cursor, Copilot). For the closed-source ones this is **fixed-version
  wire impersonation** that must be revalidated on every version bump or downgraded to fail-closed —
  never assume it is safe across versions.
- **Fail-closed** — where neither is proven (e.g. Gemini OAuth subscription), AH surfaces a typed
  halt rather than risk a wrong impersonation.

**The single-active-directory goal survives because either mechanism changes only the _serving_
credential, never the account's _lineage_ credential:**

- proxy-side switching never touches the home;
- a dynamic path, if one is ever proven, would rewrite only a **serving** token, distinct from the
  lineage projection (`.claude/.credentials.json`). The withdrawn `apiKeyHelper` backing file was
  such a serving token; no replacement is currently implemented.

So a lineage home `(agent, account, executor)` keeps its own account's rotating credential; the
served token is a swappable overlay. But the dynamic path writes a _foreign_ account's token into the
running HOME's serving file, so **that served token must be stateless / long-lived** — a rotating
token cannot be maintained from another account's HOME. That is exactly the warm-spare rule below.

**The real risk is a stale alternate, not a contaminated home.** A hot-swap target — or a pre-minted
"hot spare" — can silently expire between selection and use, so the swap fails at the worst moment
(mid-session, primary budget already exhausted, surfaced as a user-visible halt). This is acute for
**rotating OAuth** alternates: their access token is short-lived and only an _active_ session in that
account's home keeps it fresh, so an idle alternate is likely stale when summoned. It is mild for
**long-lived issued tokens** (setup-token, `CURSOR_API_KEY`, Copilot PAT, `CODEX_ACCESS_TOKEN`),
whose window is months.

**Resolution — no un-monitored spare:**

1. **Every alternate / hot-spare is a first-class scheduler-managed credential** (per §Refresh
   urgency): proactively verified, refreshed, and re-minted on its own cadence, with
   `expires_at`/urgency tracked and surfaced in the Credentials page. Staleness is caught _before_ a
   swap needs it — never discovered at swap time.
2. **Prefer long-lived issued tokens as spares** — long staleness window, cheap to keep warm, and
   (being stateless) safe to inject on the serving layer with no lineage rotation to strand.
3. **Fill strategy by credential kind**, in order: (a) a warm long-lived spare; (b) mint-fresh on
   demand (accept login-flow latency; buffer the production request in the proxy meanwhile — Claude
   already tolerates one stale retry this way); (c) route the session to an executor holding a live
   lineage for the alternate. Never inject an idle rotating-OAuth alternate blindly.
4. **Freshness-ranked selection** — feed the proxy the scheduler's freshness so the _first_ alternate
   picked is known-good, rather than faulting through a stale list.

The rule that makes the hot spare safe: **if AH cannot keep a spare warm and monitored, it does not
pre-mint one** — it mints on demand or routes instead.

## Login-browser engine & anti-detection

The strategy already splits **session USE** (drive an _already-authenticated_ session in the
Electron-hosted Chromium — shared keystore, one controlled engine) from **session ACQUISITION**
(interactive login uses a **real, non-Electron browser** because IdPs policy-block embedded
frameworks) — [Browser-Automation/README.md](Browser-Automation/README.md). Two field problems refine
it:

**(1) Bot detection flags the Electron host — sometimes even for session use.** The premise that
Electron "presents as a normal app and evades detection" is empirically optimistic (Electron UA
token, missing components, embedded-framework policy). Mitigations:

- **Widen the real-stock-Chrome acquisition path** beyond OAuth-gated providers, driving the user's
  _installed_ Chrome (not Playwright's bundled Chromium, which triggers _more_ heuristics) with
  automation signals suppressed (`AutomationControlled` off, no `--enable-automation`, real UA, a
  **warmed persistent profile** + stable **fingerprint** [Agent-Browser-Profiles v2] + **human
  cadence** [`ah-automation-pacing`]).
- **Minimize the scriptable surface** — a11y-tree + synthetic input over heavy DOM scripting, and the
  **AH-managed login passkey** (short standard WebAuthn ceremony) as the strongest single mitigation.
- **Keep the login origin out of the MITM proxy** so TLS/JA3-JA4 + HTTP/2 fingerprints stay native
  (the LLM proxy MITMs only inference traffic).
- **Real-Chrome fallback for session USE** — if a vendor flags the Electron host even for ongoing
  automation, drive that vendor in real stock Chrome, moving the session across via the cleartext
  `SessionBundle` ([Browser-Session-Migration.md](Browser-Session-Migration.md)) rather than a
  keystore-bound blob copy.
- **Egress** — datacenter IPs are themselves a signal; pin a stable (residential-ish) egress via the
  broker where possible. The honest residual; D4 escalation is the backstop. Stealth is an arms race
  — the durable posture is real-browser + minimal-interaction + passkey.

**(2) Awkward remote-desktop UX (no browser chrome).** Human intervention must show a **real browser
window with native chrome** (back/forward/address bar) in the full-desktop RemoteView — exactly what
the real-browser acquisition path provides. For any residual chromeless surface, the WebUI remote-view
wrapper renders **synthetic navigation controls** (address bar + back/forward + reload) wired over CDP
(`Page.navigate`, `Page.goBack`/`goForward`, `Page.reload`), so the user is never stuck in a
chromeless window.

Which vendors flag the Electron host (for login and/or use) and whether a hardened real Chrome + AH
passkey passes is a per-vendor empirical question (extends D2/D4).

## Escalation surfaces (from S4)

When automation cannot proceed, AH surfaces the live login to the user (D4 decision record in
[Credential-Automation-Discovery.md](Credential-Automation-Discovery.md)). **Interactive login uses
a navigation-chrome surface, never CDP screencast** — login needs real chrome (choose the OAuth
provider, recover from a wrong-password page, verify the origin against phishing) that a
viewport-only screencast lacks. Concretely:

- **LocalDesktop** (real top-level window) when AH runs on the user's own machine;
- **RemoteView** (full-desktop **wayvnc → noVNC**, request-scoped proxy) when AH is remote/headless;
- **Local-device handoff + session import** for **passkey** logins specifically — the ceremony must
  run where the authenticator is, so the user completes it on their own device and AH imports the
  session ([Browser-Session-Migration.md](Browser-Session-Migration.md)).

CDP screencast + input is reserved for **mid-run intervention** (CAPTCHA on an already-loaded page),
not login. The surface is chosen by the **viewer's** environment and owned by the `LoginRequest` for
its lifetime ([Interactive-Login-Requests.md](Interactive-Login-Requests.md)). Near-term substrate
(wayvnc/noVNC, LocalDesktop detector, per-request surface registry) is built; the user-facing CDP
screencast viewport and the RustDesk baseline provider are the M6 implementation gaps.

## Browser-session-backed credentials

Where a credential _is_ a browser session, persistence and (where the provider allows) cross-executor
availability come from the `SessionBundle` mechanism in
[Browser-Session-Migration.md](Browser-Session-Migration.md), sealed as a vault object like any
credential. Device-bound (DBSC) sessions are flagged non-migratable and fall back to per-executor
re-auth or routing.

## Weekly-limit resets and capacity planning

Codex/ChatGPT grant expiring **usage-limit reset** tokens. Deciding when to spend them, and how
that feeds back into routing, is a horizon-aware capacity-planning problem specified as part of the
selection policy in
[Credentials-Management.md §"Weekly-Limit Resets and Capacity Planning"](Credentials-Management.md).
It reuses this spec's provider-automation machinery (a "reset adapter"), the usage-telemetry loop,
and the autonomy dial, and is surfaced on the Credentials page.

## Credentials & Sessions page (WebUI + TUI)

Supersedes and absorbs `WebUI-PRD.md §"Browser Profile Manager"`. Tabs:

- **Credentials** — the mounted, extended `CredentialsManager.tsx`, grouped by agent, showing a
  **per-executor status matrix**, urgency, expiry, last-refresh (+source), health (rate-limit %,
  plan tier), available resets + expiries + the planner's recommendation, and actions (Refresh-now
  [local | on executor], Verify, Rotate, Share, Delete, Use-reset). The frontend `Credential` type
  gains `perExecutor[]`, `urgency`, `expiresAt`, `lastRefresh`, `refreshSource`, `health`, `resets`.
- **2FA Factors** — per-account enrolled factors (TOTP / passkey / email / human), enroll/remove,
  and the **autonomy-level** control; never displays a seed/code.
- **Browser Sessions & Profiles** — the former Browser Profile Manager plus per-session
  migratability and capture / migrate / re-login actions.

The **TUI** ships a parity screen in `ah-tui`.

## REST API (local vault-holding daemon)

Because the vault is zero-knowledge, per-account health/expiry/urgency is computed **client-side**;
so these endpoints are served by the **local** `ah-rest-server` (which holds the unlocked vault),
not the hosted platform (which keeps only its blind-relay `/api/v1/vault/*`):

- `GET /api/v1/credentials` (per-executor health/expiry/urgency; never plaintext)
- `POST /api/v1/credentials/:id/{verify,refresh}` (`refresh` takes `{mode, executor?}`)
- `DELETE /api/v1/credentials/:id`
- `GET/POST/DELETE /api/v1/credentials/:id/2fa`
- `GET/POST /api/v1/credentials/:id/browser-session`
- `POST /api/v1/credentials/:id/reset` (provider-gated)

## Testing strategy

**Tier 1 — hermetic mock provider (CI default).** `ah-cred-test-server` serves scriptable
per-provider-class login pages — username/password, TOTP, WebAuthn, OAuth loopback, **and an
email-verification path** — plus a token-mint endpoint and reset simulation. Real Chromium via
Playwright drives them, so the whole pipeline (urgency → re-run login → solve 2FA from a vault seed
→ extract → seal → sync → inject on a second executor) is verified deterministically, offline, with
no secrets.

**Tier 2 — gated live accounts (nightly / pre-release).** One dedicated cheap account per provider,
each using **TOTP** 2FA (storable + solvable unattended), its username/password + TOTP seed stored
as **age-encrypted secrets in the `infra` repo** (existing `secrets/manifest.nix` + `consumers.nix`
mechanism), decrypted only on a trusted self-hosted runner. Gated by `AH_LIVE_CRED_TESTS=1`,
self-skipping when absent (matching the repo convention, e.g.
`crates/ah-cli/tests/login_device_flow.rs`), with retry/quarantine for provider flakiness. No live
secret ever lands in this repo.

**Discovery spikes** are "verified" by their findings/decision artifact existing and being reviewed.

## Milestones

The execution plan is
[`Credential-Automation.milestones.org`](../milestones/Credential-Automation.milestones.org): discovery spikes
**D1–D6** gate implementation milestones **M0** (test harness) → **M1** (credential-kind taxonomy +
per-executor lineage + profile-safe detector) → **M2** (browser login-flow automation, all
providers) → **M3** (unattended-auth factors + autonomy policy) → **M4** (scoped email link
forwarding) → **M5** (per-executor refresh orchestration) → **M6** (escalation surfaces) → **M7**
(browser-session capture/migration) → **M8** (personal-browser import hardening) → **M9**
(persistent memory + VM/devcontainer seeding) → **M10** (admin team memory) → **M11** (weekly-limit
resets + capacity planning) → **M12** (local credentials REST API) → **M13** (WebUI page) → **M14**
(TUI parity) → **M15** (gated full-stack live verification).

## Related specs

[Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md) ·
[Credentials-Management.md](Credentials-Management.md) ·
[Browser-Session-Migration.md](Browser-Session-Migration.md) ·
[Email-Login-Link-Forwarding.md](Email-Login-Link-Forwarding.md) ·
[Agent-Browsers/Agent-Browser-Profiles.md](Agent-Browsers/Agent-Browser-Profiles.md) ·
[Restricted-Sessions-and-Credential-Isolation.md](Restricted-Sessions-and-Credential-Isolation.md) ·
[Interactive-Login-Requests.md](Interactive-Login-Requests.md) ·
[UI-Automation-Adapter-Authoring.md](UI-Automation-Adapter-Authoring.md) ·
[Computer-Use/Computer-Use.md](Computer-Use/Computer-Use.md) ·
[Communication-Channels.md](Communication-Channels.md) ·
[WebUI-PRD.md](WebUI-PRD.md) · [Scheduled-Tasks.md](Scheduled-Tasks.md).
