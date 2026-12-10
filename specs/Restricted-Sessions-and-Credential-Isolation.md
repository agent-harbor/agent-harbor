---
title: Restricted Sessions & Credential Isolation
status: Draft
last_updated: 2026-07-21
---

<!-- cspell:words clickpath -->

# Restricted Sessions & Credential Isolation

## Summary

Agent Harbor agents increasingly operate **authenticated third-party sessions on
the user's behalf**: an accountant agent that logs into online-banking portals to
export statements and invoices; marketing agents that drive social and forum
accounts to monitor and post (see `ah-lib/skills/Marketing-Operations.md`);
BYOS agents that act inside a user's SaaS subscription
(`platform/specs/Third-Party-Web-Integration.md`, hereafter **TPWI** —
platform-private: it lives in the commercial `platform/` submodule and is not
available in the open-source checkout). All of them share one property
the platform does **not** yet provide: the agent must be able to _use_ a logged-in
session to do its authorized job, while being **structurally unable to extract the
reusable secret** (session cookie, bearer token, or password) behind it.

This spec defines that capability. It introduces **two classes of browser/desktop
session** — **full-access** (today's behaviour: unrestricted, scriptable) and
**restricted** (a locked-down "locate-and-act" surface) — makes the class an
**opt-in, per-instance** property chosen by the user, and specifies the
**credential-domain isolation** that makes the restricted class meaningful. It is
the browser/desktop-session generalization of the credential-broker isolation
already specified for LLM tokens in
TPWI §"Third-party grant credential isolation profile" (platform-private) and
the human-only login domain in `Interactive-Login-Requests.md`.

## Motivation and the core principle

### Authorized ≠ unrestricted

The point of restriction is **not** to limit what an agent may do when the user
has authorized it — an agent in a VM should be able to do anything the user
allows. The point is narrower and specific to **credentials the user wants to
protect from the agent itself**: the user may be happy for the accountant to read
this month's movements on screen and click _Export_, yet unwilling to let it walk
away with the bank session cookie (which would let it, or any prompt-injected
content it ingests, log in again from anywhere, indefinitely, outside every
guardrail). The security property is therefore:

> **Use vs. Extract.** The agent may _use_ an authenticated session for its
> authorized task. It must not be able to _extract_ the reusable secret (cookie /
> token / password) to replay or persist the session outside the sanctioned
> domain, nor exfiltrate observed data over an unsanctioned channel.

### The impossibility we must design around

There is no way to give an agent **scriptable** access to a browser (Playwright,
raw CDP) or a **shell-capable** desktop and _also_ keep that browser's cookies
from it. `page.evaluate()` runs `document.cookie`; CDP exposes
`Network.getAllCookies` / `Storage`; a desktop shell reads the profile files or
opens DevTools. `ah browser` withholds `httpOnly` cookie values and credential
headers from its scripts (`Browser-Automation/Browser-Command.md` § "Sandboxing
and safety"), but `browser.evaluate` still reads every cookie and token the page
can read, and the page's requests still carry the rest. A first-party bank-export harvester
would download the file via `browser.evaluate(() => fetch(url) → base64)` — the
exact exfiltration primitive.

So credential protection cannot be a rule layered on top of a scriptable surface.
It must come from removing **one of the two**:

- **(A) Remove the scriptability** — the agent gets a _restricted_ surface with no
  DOM-eval / cookie / CDP / shell access (this spec's "restricted session"); **or**
- **(B) Remove the secret from that browser** — inject the credential at a proxy
  **outside** the agent's VM so the browser the agent drives never holds it (the
  broker model, generalized from TPWI).

Both are valid; they protect different credential shapes and **compose**.

## Design principles

1. **Default is full power.** Every browser/desktop session is _full-access_
   unless the user (or an org policy) marks it _restricted_. We do not degrade the
   general agent experience.
2. **Restriction is a property of the instance, not the agent.** The same agent
   may hold a full-access scratch browser _and_ a restricted banking browser at
   once. The class is fixed at instance creation and cannot be escalated by the
   agent at runtime.
3. **Enforcement lives outside the agent's domain.** A restricted surface is only
   as strong as the boundary under it: the credential-bearing browser runs in a
   **separate security domain** (own OS user / container / VM) that the agent
   reaches _only_ through the restricted RPC. A capability "stripped" in-process is
   not sufficient (same conclusion TPWI reaches at
   `platform/specs/Third-Party-Web-Integration.md` §"Host-execution confinement
   for third-party grants"; platform-private).
4. **The secret is provisioned without the agent present** (login domain), and
   **egress is bounded** so even legitimately-observed data cannot leave to an
   unsanctioned destination.
5. **Profiles are agent-proposed and user-granted by logging in.** An agent does
   not silently acquire a credentialed profile; it _proposes_ one (bundled with
   the tools and workflows it will run against it), and the user grants it by
   choosing to complete the login. The login surface is the **informed-consent
   point** — it discloses who is asking, the session class and its implications,
   the egress scope, the actions the session permits, and retention/revocation, before any
   credential is entered. The user may instead **reject the proposal with a note**,
   which returns to the agent so it revises or abandons the approach rather than
   re-proposing blindly. (Approve / reject-with-note / leave-pending is the common
   outcome set of _every_ agent proposal, not just profiles.)

## Two session classes

### Full-access session (default, unchanged)

The current surfaces: the Playwright `browser.*` run-script API
(`Browser-Automation/Browser-Command.md`), raw CDP, and full `ah desktop`
(shell, file access, DevTools). The driving code can do anything the session can,
**including reading its own cookies**. Appropriate when: the code is trusted
first-party (e.g. a harvester the operator authored), or the credentials in the instance are
low-value / disposable, or the user simply wants no restriction.

### Restricted ("kiosk") session

A **locate-and-act** surface, and nothing more. The agent receives:

- a **screenshot** and an **accessibility tree** (roles, names, bounds — the
  `desktop-automation` a11y-first model), for _locating_ targets;
- **synthetic input**: `click(target)`, `type(text)`, `scroll`, `key`, `drag`;
- **high-level navigation** restricted to an **origin allowlist** (`goto(url)`
  only for allowlisted hosts; no `javascript:` / `view-source:` / `chrome://`);
- **artifacts by drop, not by read**: files the session downloads land in a
  broker-mediated dropbox the agent reads as _data_; the agent does not perform
  the authenticated fetch itself.

It explicitly does **not** expose: `evaluate()` / arbitrary in-page JS,
`cookies()` / storage access, raw CDP, DevTools, a shell, the profile directory,
or `fetch()` from page context. The a11y tree is deliberately chosen over the raw
DOM: it is robust enough for reliable automation (far better than pure pixel
vision) yet carries no script-execution or cookie-reading power.

The restricted browser is additionally **kiosk-locked** so that _no sequence of
clicks/keystrokes_ can reach a secret: DevTools disabled by the mandatory
Chrome policy `DeveloperToolsAvailability=2` (`DeveloperToolsDisallowed`, see
[Kiosk lock policy](#kiosk-lock-policy)), URL
blocklist for `javascript:`/`view-source:`/`chrome://`/`file:`, no extensions, no
address-bar scripting, downloads routed to the broker path. This closes the
"vision agent opens DevTools and reads `document.cookie`" hole.

#### Kiosk lock policy

> ☐ Proposed, 2026-12-10, awaiting the owner's approval. This corrects the
> value the lock named before, `DisallowedForForceInstalledExtensions`, which
> is value 0, Chrome's default: it leaves DevTools available on every web page
> (security finding of 2026-12-10,
> `issues/2026-12-10-the-restricted-browser-kiosk-lock-names-the-devtools-policy-value-that-leaves-devtools-enabled.org`).

`DeveloperToolsAvailability` is an integer enum. Its values, from Chromium's
policy definition
([`DeveloperToolsAvailability.yaml`](https://chromium.googlesource.com/chromium/src/+/main/components/policy/resources/templates/policy_definitions/Miscellaneous/DeveloperToolsAvailability.yaml)),
are:

| Value | Name                                                  | Effect                                                                                                               |
| ----- | ----------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------- |
| `0`   | `DeveloperToolsDisallowedForForceInstalledExtensions` | The default. DevTools and the JavaScript console stay available, except on extensions installed by enterprise policy |
| `1`   | `DeveloperToolsAllowed`                               | DevTools available everywhere, policy-installed extensions included                                                  |
| `2`   | `DeveloperToolsDisallowed`                            | No DevTools and no element inspection; the shortcuts and menu entries that open them are gone                        |

Only `2` locks the kiosk. The lock therefore holds all of these:

- **The value is the JSON integer `2`**, written as a mandatory policy in the
  browser domain's managed policy directory (`/etc/opt/chrome/policies/managed/`
  for Google Chrome, `/etc/chromium/policies/managed/` for Chromium), owned by
  root and not writable by the browser domain's account. A recommended policy,
  which the user may override, does not lock anything. A string such as `"2"`
  or an enum name is not an integer, so it fails the policy's schema and Chrome
  ignores it, which leaves the default `0`.
- **`DeveloperToolsAvailabilityAllowlist` is unset.** Chrome reads it before
  `DeveloperToolsAvailability`, and a URL that matches it gets DevTools back.
- **`view-source:*` stays in `URLBlocklist`.** Value `2` removes the
  shortcut and menu entries for viewing a page's source; the policy's own
  description says that blocking the scheme as well is what fully blocks it.
- **Nothing drives the kiosk by inspecting its pages over the DevTools
  protocol.** Value `2` also restricts inspection of the browser's targets over
  `--remote-debugging-port`, `--remote-debugging-pipe` and the
  `chrome.debugger` API. The restricted RPC's screenshot, accessibility tree and
  synthetic input therefore come from outside the browser's DevTools protocol
  (the desktop-automation model above), and no exception reopens DevTools for
  the broker's sake. How the login domain writes the session into the profile
  under this constraint is [open question 5](#open-questions).

The browser domain refuses to start a restricted instance whose managed policy
file does not hold these values.

| ID       | Threat                                                                                                                  | Answer                                                                                                         | Acceptance           |
| -------- | ----------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- | -------------------- |
| KIOSK-T1 | The agent opens DevTools on a page (F12, Ctrl+Shift+I, Ctrl+Shift+J, Ctrl+Shift+C, Inspect) and reads `document.cookie` | `DeveloperToolsAvailability=2`. Value `0`, the default the lock named before, leaves DevTools on for web pages | KIOSK-AC1, KIOSK-AC3 |
| KIOSK-T2 | The lock is written as `0`, `1`, an enum name or a string, and Chrome applies the default                               | The policy holds the JSON integer `2`, and a restricted instance does not start with any other value           | KIOSK-AC2            |
| KIOSK-T3 | An entry in `DeveloperToolsAvailabilityAllowlist` gives DevTools back for a URL                                         | The allowlist is unset, and a restricted instance does not start with one                                      | KIOSK-AC2            |
| KIOSK-T4 | The policy is set as recommended, or where the browser domain's account can write it, and is overridden                 | Only the mandatory, root-owned managed policy directory                                                        | KIOSK-AC2            |
| KIOSK-T5 | Viewing the page source (Ctrl+U, `view-source:`) shows a token embedded in the page                                     | Value `2` removes the entry points, and `view-source:*` stays in `URLBlocklist`                                | KIOSK-AC3            |
| KIOSK-T6 | A DevTools protocol client attaches to the kiosk's pages                                                                | Value `2` restricts target inspection over the protocol, and nothing in the lock depends on that inspection    | KIOSK-AC3            |

Acceptance criteria:

- **KIOSK-AC1.** This section and milestone M2 name
  `DeveloperToolsAvailability=2`, and no file in the tree gives
  `DeveloperToolsAvailability` another value.
  `tests/security_spec_amendments_test.py` checks both and fails on the wording
  this section replaced.
- **KIOSK-AC2.** M2's `test_kiosk_policy_disallows_devtools`: the managed
  policy the browser domain writes holds `"DeveloperToolsAvailability": 2` as a
  JSON integer and no `DeveloperToolsAvailabilityAllowlist`, in the mandatory
  directory, owned by root and not writable by the browser domain's account.
  The value `0`, the value `1`, the string `"2"`, an allowlist entry and a
  writable file each make the test fail and keep a restricted instance from
  starting.
- **KIOSK-AC3.** M2's `e2e_kiosk_no_clickpath_reveals_cookie`: F12,
  Ctrl+Shift+I, Ctrl+Shift+J, Ctrl+Shift+C, Ctrl+U and the context menu's
  Inspect, sent as synthetic input, open no DevTools window and no source view,
  and the cookie never appears in a screenshot or in the accessibility tree.

## Security domains

A credential-protected task spans **three** domains, not two:

```
┌── AGENT DOMAIN (sandbox) ───────┐        ┌── BROWSER DOMAIN (kiosk) ─────────┐
│ • the LLM agent                 │        │ • Chromium + the account profile  │
│ • workspace = its repos/files   │ kiosk  │   (cookies/tokens at rest HERE)   │
│ • email/chat channels           │  RPC   │ • kiosk-locked, no DevTools/JS    │
│ • scheduled routines            │ ─────► │ • separate UID / container / VM   │
│ • holds NO account credentials  │        │ • egress via broker (allowlist)   │
└──────────┬──────────────────────┘        └───────────────────────────────────┘
           │ downloads ← broker dropbox              ▲ writes cookie
           │                                         │ (agent absent)
           ▼                                ┌── LOGIN DOMAIN ────────────────────┐
   reads artifacts as DATA                  │ • real browser, human does 2FA      │
                                            │ • LoginRequest Inbox card           │
                                            │ • provisions session into BROWSER   │
                                            └─────────────────────────────────────┘
```

- **Agent domain** — the sandbox workspace where the LLM agent runs, reachable
  over email/chat, driven by scheduled routines (`Scheduled-Tasks.md`). Holds no
  account credentials.
- **Browser domain** — a _separate_ OS user / container / VM where the browser and
  the account profile live. Reachable by the agent **only** through the restricted
  RPC. The agent cannot open its CDP port, `ptrace` it, or read its profile files
  (same OS-boundary requirement as TPWI's broker: different UID/label, no
  `/proc/$PID/{mem,environ,fds}` access).
- **Login domain** — the human-only Interactive-Login-Request surface
  (`Interactive-Login-Requests.md`) that establishes the session and writes the
  cookie _into_ the browser domain. The agent is never present for the login.

## Credential-protection mechanisms

### Mechanism A — secret in the browser, restricted class + domain separation

For **browser-bound session cookies** (online banking, most social platforms):
the secret is a cookie established by an in-browser login and bound to that
browser (device binding, client-side CSRF tokens). It _must_ live in the browser
profile. Protection = **restricted session class + kiosk lockdown + separate
security domain**. The agent drives the authenticated session (screenshot, click
_Export_, receive the `.xls` via the broker dropbox) but has no surface that
yields the cookie, and no path to the profile or CDP port. This is the primary
mechanism for an accountant agent's banking portals and most marketing channels.

### Mechanism B — secret out of the browser, injected at an egress proxy

For **header/token auth** (LLM subscriptions, some SaaS, API-style sites): the
secret need not live in the browser at all. An authenticating proxy **outside the
agent VM** holds it and injects it at egress (adds the `Authorization`/`Cookie`
header, strips `Set-Cookie` from responses), exactly as TPWI's credential broker
does for LLM tokens (`platform/specs/Third-Party-Web-Integration.md`
§"Third-party grant credential isolation profile"; platform-private). Because
the secret is never in the browser, this works **even with a
full-access browser** — the agent can use the session but there is no secret in
its reach to extract. This is the preferred mechanism where the auth shape allows
it, because it does not cost the agent its scriptable surface.

### Egress bounding (both mechanisms)

The browser domain's network is confined to an **origin allowlist** through the
same broker. This bounds _exfiltration_: even data the agent legitimately sees on
screen cannot be POSTed to `evil.com`, and a stolen cookie (if one somehow leaked)
cannot be replayed anywhere but the sanctioned origin from inside the domain.
Egress bounding is defense-in-depth under Mechanism A and intrinsic to B.

### Choosing a mechanism

- Browser-bound cookie, cannot be relocated → **A** (restricted class).
- Header/token auth, relocatable → **B** (proxy injection), keep the agent
  full-access if desired.
- Either way, apply **egress bounding** and run the credential-bearing browser in
  a **separate domain** from the agent.

## Login provisioning without the agent

Session establishment reuses `Interactive-Login-Requests.md`: a missing/expired
session raises a durable `LoginRequest` Inbox task; the human completes login
(incl. 2FA) in a request-scoped surface in the **login domain**; on `verifyLogin`
success the cookie is persisted into the **browser domain** profile. The agent
parks and resumes — it never sees the password, and for a restricted instance it
never sees the resulting cookie either. (Banks have no `verifyLogin` provider
adapter, so they use the manual-confirm generic `--url` path.)

## Provisioning a credentialed profile: agent proposes, login is the consent

A credentialed profile is a **capability the agent requests, not one it takes**.
The lifecycle is identical for the accountant and the marketing agents:

1. **Propose.** The agent declares it needs a credentialed profile for a site to
   do its job — an accountant agent: _"to export statements I need a bank-portal
   profile"_; a marketing agent: _"to post approved replies I need a social-account
   profile"_ — and it ships the **tools/workflows** it will run against that
   profile (versioned in the workspace `tools/`, reviewable). The proposal routes
   to the user through the org-context consent model
   (`Organizational-Context.md`), the same way `publication.approve` gates outward
   posts in `Marketing-Operations.md`.
2. **Consent by login — or an explicit rejection.** The user grants the capability
   by **choosing to complete the login** in the request-scoped surface
   (`Interactive-Login-Requests.md`); the act of logging in _is_ the approval, with
   no separate "approve" click divorced from the credential hand-off. The user may
   instead **reject the proposal with a note** — a first-class terminal outcome
   (distinct from leaving it pending) whose note is delivered back to the parked
   agent so it revises or abandons the approach (_"use the other account"_, _"never
   automate this site"_) rather than silently re-proposing. Simply ignoring the
   request leaves it pending and the workflow parked. Reject-with-note rides the
   same feedback-response substrate as `Interactive-Login-Requests.md`.
3. **Disclose (informed consent).** Before any credential is entered, the login
   surface presents a clear **disclosure contract** so the user decides with full
   knowledge of what the agent will and will not be able to do.

### The disclosure contract

The login surface MUST state, in the user's terms, before login:

- **Who & why** — the agent/workflow requesting and what it will do (_"the
  accountant agent will export account movements weekly"_).
- **Session class & its meaning** — for a **restricted** profile: _"the agent can
  drive this session but cannot read your password or session cookie, and can only
  reach {allowlisted origins}"_; for a **full-access** profile, the honest
  converse: _"the agent has full scriptable control and could read this session's
  cookies — grant only if you trust it with this account."_
- **Actions permitted** — what the agent can do inside the allowed origins,
  stated as the session enforces it. A restricted session does not limit
  actions (§ "Residual risks and non-goals"), so the screen says that the agent
  can do whatever the site lets this account do, posting, paying and
  transferring included, and never offers "read/export only" as a restriction.
  What the agent says it intends to do belongs under _who & why_.
- **Retention & re-login** — how long the session persists and when a re-login
  request reappears.
- **Revocation** — how to revoke (delete the profile; the session dies with it).

This makes the login moment the single, legible trust decision — human-readable
implications, not a permissions blob — and applies uniformly to every agent that
drives credentialed sessions.

## API surface split

The `browser.*` / desktop surfaces split into a **privileged tier** (available to
first-party/trusted code and to the login/broker components) and a **restricted
tier** (all an agent gets on a restricted instance):

| Capability                         | Full-access | Restricted               |
| ---------------------------------- | ----------- | ------------------------ |
| screenshot, a11y tree              | ✓           | ✓                        |
| click / type / scroll / key / drag | ✓           | ✓                        |
| `goto(url)`                        | any         | allowlisted origins only |
| download → broker dropbox          | ✓           | ✓                        |
| `evaluate()` / in-page JS          | ✓           | ✗                        |
| `cookies()` / storage              | ✓           | ✗                        |
| page-context `fetch()`             | ✓           | ✗                        |
| raw CDP / DevTools                 | ✓           | ✗                        |
| shell / filesystem (desktop)       | ✓           | ✗                        |

## Consumers

- **Accountant agent.** _Proposes_ a credentialed profile per bank/portal (with
  the export tooling it authored); the user grants each by logging in once,
  informed by the disclosure contract. Thereafter a restricted browser (Mechanism
  A) per portal and a scheduled routine drive _export → dropbox → downstream
  import_; the agent orchestrates but cannot lift the session cookie. A first-party
  harvester may instead run _inside the browser domain_ as trusted privileged code
  (it is not the untrusted LLM agent), with the LLM agent invoking it by name — a
  clean split: trusted code gets full API, the agent gets the artifact.
- **Marketing agents.** Same model for X/Discord/Reddit/forum accounts: restricted
  sessions per channel, `publication.approve` still gates outward actions
  (`Marketing-Operations.md`); credential isolation ensures a prompt-injected
  monitored message cannot cause the _account credential_ to leak even if it
  subverts the agent's behaviour.
- **BYOS / third-party grants.** Mechanism B is the existing TPWI path for the
  LLM-subscription token; this spec extends the same isolation posture to any
  browser session those agents drive.

## Residual risks and non-goals

- **The agent can still see and act within the session.** It can screenshot
  authenticated pages and drive authorized actions — that is the point. Isolation
  limits _secret extraction and unsanctioned egress_, not authorized use. A
  restricted agent driving a bank can still initiate a transfer if the UI allows
  it; scope-limiting _actions_ (e.g. read-only banking) is a separate concern
  (transaction confirmation, action allowlists) and out of scope here.
- **On-screen secrets.** If a site _displays_ a reusable secret (an API key page),
  a restricted agent could screenshot it. Kiosk lockdown cannot help; such flows
  need the human/login domain.
- **Not a substitute for sandboxing the agent.** The agent domain must still be
  confined per `Sandbox-Profiles.md` (untrusted input from monitored content /
  bank pages). This spec adds the _credential_ boundary, not the host boundary.

## Open questions

1. **Browser-bound cookies vs. proxy injection.** How much banking session state
   is client-JS-visible (CSRF tokens read from `document.cookie`)? Where it is,
   Mechanism B breaks the app; quantify per target to know when A is mandatory.
2. **Restricted-tier reliability.** Is a11y-tree + synthetic input robust enough
   for the banks/social sites we target, or do we need a privileged _first-party
   selector_ escape hatch (trusted code, full API) as the norm and the restricted
   tier only for genuinely untrusted agent driving?
3. **Attestation of the restricted surface** (TPWI's "verifiable-client"
   signed-bundle idea) — needed for hosted deployments; likely later.
4. **Where the domain boundary is drawn on each host** — separate UID (Linux
   userns), container, or full VM — and the per-platform conformance artifact.
5. **Driving the kiosk without DevTools-protocol inspection** (Proposed,
   2026-12-10). With `DeveloperToolsAvailability=2` the broker cannot inspect
   the kiosk's pages over the DevTools protocol
   ([Kiosk lock policy](#kiosk-lock-policy)). The restricted RPC can come from
   the OS (screen capture, the platform accessibility API, synthetic input).
   How does the login domain write the established session into the profile:
   with the browser stopped, into the profile on disk, or through another
   channel? Re-enabling DevTools for any URL is not an answer.

## Milestones

The authoritative execution plan is
[`Restricted-Sessions-and-Credential-Isolation.milestones.org`](../milestones/Restricted-Sessions-and-Credential-Isolation.milestones.org):
**M0** KVM-free managed-guest boot for `ah browser --os linux` (prerequisite — the
credential-bearing browser needs a domain to run in) → **M1** two session classes +
browser security domain → **M2** kiosk lockdown → **M3** egress broker + origin
allowlist → **M4** propose/consent/disclose provisioning (generic-URL login) →
**M5** Mechanism B proxy credential injection → **M6** end-to-end
credential-isolated harvest (red-team no-exfil).

## Related specs

`Interactive-Login-Requests.md` · `Agent-Browsers/Agent-Browser-Profiles.md` ·
`Browser-Automation/Browser-Command.md` · `Computer-Use/Computer-Use.md` ·
`Sandbox-Profiles.md` · `Managed-Agent-Sandbox-Executor.md` · `Scheduled-Tasks.md` ·
`platform/specs/Third-Party-Web-Integration.md` (BYOS credential broker;
**platform-private** — the commercial submodule, not part of the open-source
checkout; every other document listed here is public) ·
`ah-lib/skills/Marketing-Operations.md`.
