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
[Kiosk lock policy](#kiosk-lock-policy)), remote debugging disabled beside it
by the mandatory policy `RemoteDebuggingAllowed=false`, a launcher that refuses
every `remote-debugging-*` switch, `--remote-debugging-port`,
`--remote-debugging-address`, `--remote-debugging-socket-name` and
`--remote-debugging-pipe` among them (see
[No remote debugging](#no-remote-debugging)), URL
blocklist for `javascript:`/`view-source:`/`chrome://`/`file:`, no extensions, no
address-bar scripting, downloads routed to the broker path. This closes the
"vision agent opens DevTools and reads `document.cookie`" hole, and the "agent
opens a CDP endpoint instead of DevTools" hole beside it.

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
  `chrome.debugger` API. It does not keep the protocol from starting, and the
  browser target still answers; `RemoteDebuggingAllowed=false` keeps it from
  starting ([No remote debugging](#no-remote-debugging)). The restricted RPC's
  screenshot, accessibility tree and synthetic input therefore come from
  outside the browser's DevTools protocol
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

#### No remote debugging

> ☐ Proposed, 2026-12-10, awaiting the owner's approval. A design-level
> security finding of 2026-12-10 (medium): the kiosk lock set no policy that
> keeps the restricted browser from opening a DevTools-protocol (CDP) endpoint,
> and no rule against the switches that open one. This section builds on
> [Kiosk lock policy](#kiosk-lock-policy), which is Proposed the same day.

A CDP endpoint is DevTools without the window. A client on it reads every
cookie of the profile, `HttpOnly` ones included, with `Storage.getCookies` on
the browser target, so it gets past the lock without DevTools ever opening;
without value `2` it also attaches to a page and runs script there with
`Runtime.evaluate`. A debugging port has no authentication: any process that
reaches its address drives the browser. Where the domain boundary is a separate
UID sharing the host's network namespace ([open question 4](#open-questions)),
the loopback interface the port listens on is the agent's too.

`DeveloperToolsAvailability=2` does not close this. Chromium's policy
definition says that `RemoteDebuggingAllowed` "controls whether remote
debugging can start", while `DeveloperToolsAvailability` "restricts whether
individual targets can be inspected even when remote debugging is running".
Tested on 2026-12-10 with value `2` alone and `--remote-debugging-port`, Chrome
for Testing 158.0.8127.88 started the endpoint, answered `Storage.getCookies` on
the browser target with an `HttpOnly` cookie and opened a tab for
`Target.createTarget`. Of the calls tried, it refused only the attachment to a
page (`Not allowed`).

The lock therefore also holds all of these:

- **`RemoteDebuggingAllowed` is the JSON boolean `false`**, in the same
  mandatory, root-owned managed policy file as `DeveloperToolsAvailability`.
  With it the browser does not start remote debugging at all. Chromium's
  policy definition
  ([`RemoteDebuggingAllowed.yaml`](https://chromium.googlesource.com/chromium/src/+/main/components/policy/resources/templates/policy_definitions/Miscellaneous/RemoteDebuggingAllowed.yaml),
  Chrome 93 and later) names `--remote-debugging-port` and
  `--remote-debugging-pipe` as what it turns off. On the build above the port
  stayed closed, the pipe answered nothing, and the browser logged
  `DevTools remote debugging is disallowed by the system admin.` The string
  `"false"` and the integer `0` are not booleans: Chrome marked either one
  `Expected boolean value`, ignored it and opened the port.
- **The kiosk's managed policy directory is read by no other browser, and
  holds the generated file alone.** Which directory a browser reads depends on
  its branding, not on its profile: the build above reads
  `/etc/opt/chrome_for_testing/policies/managed/` and ignored a file in
  `/etc/chromium/policies/managed/`. Every browser of that branding on the
  host reads the same directory, and Chrome applies `RemoteDebuggingAllowed`
  to the whole browser, not to one profile (`per_profile: false`). The
  full-access browsers the harness drives over the protocol
  (`crates/ah-cli/src/cloud_coding.rs`, `crates/ah-credentials/src/cdp_mint.rs`,
  `ah browser`'s Playwright backend in the M0 guest) would lose their endpoint
  there, and a policy file written for them would reach the kiosk. So the
  kiosk's browser runs where no full-access browser of its branding runs: in a
  browser domain with its own root filesystem, or under a branding that no
  full-access browser on the host uses
  ([open question 6](#open-questions)). Chrome merges the policy files it finds
  in the directory, so a second file there could set `RemoteDebuggingAllowed`
  back to `true`: the browser domain refuses to start a restricted instance
  while the directory holds any file but the one it generated.
- **A probe launch proves the policy is in force.** The browser domain pins
  the kiosk's browser binary and the managed directory that binary reads. When
  it starts, and after the binary or the policy file changes, it starts that
  binary once, past the launcher, in a throwaway profile, with
  `--remote-debugging-port=0`. It serves no restricted instance unless the
  browser logs that remote debugging is disallowed and, once its start page
  has loaded, has written no `DevToolsActivePort` and listens on no TCP port. A
  build that words the log line differently fails closed: nothing is served
  until the pin is updated.
- **The kiosk launcher refuses every switch whose name begins
  `remote-debugging-`.** That covers `--remote-debugging-port` and
  `--remote-debugging-pipe`, which open an endpoint,
  `--remote-debugging-address`, which says where the port listens, and
  `--remote-debugging-socket-name`, which names the socket Android builds
  listen on. It refuses them in either spelling (`--switch=value` and
  `--switch value`), wherever the switch stands on the command line, those a
  caller or a profile adds included. The second spelling opened no port on the
  build above, and is refused against a build that reads it differently. The
  launcher checks the final argument list, the start URL included, as
  Chromium's command-line parser
  ([`base/command_line.cc`](https://chromium.googlesource.com/chromium/src/+/main/base/command_line.cc))
  reads it: it trims the surrounding whitespace, strips one `--`, `-` or `/`
  prefix, takes the name before the first `=`, and compares it in any letter
  case, on every host. The parser takes `-` as a switch prefix as well as
  `--`, and on Windows it also takes `/` and lowercases the switch name;
  `-remote-debugging-port=9334` opened a port on the build above. A refused
  switch stops the launch before the browser starts. The launcher starts the
  browser with no inherited file descriptor above 2.
- **The kiosk launcher shares the rule of `refuse_debugging_port`** in
  `crates/ah-approval-surface/src/browser.rs`, which refuses
  `--remote-debugging-port`, `--remote-debugging-address` and
  `--remote-debugging-socket-name` for the approval surface's browser
  (APR-AREQ6 of `Interactive-Login-Requests.md`), rather than copying it.
  **The rule also refuses the single-dash spelling.** `refuse_debugging_port`
  matches those three names with two dashes and in lower case only today, so
  the single-dash spelling, the `/` prefix, another letter case and the pipe
  get past it; the shared rule closes the gap for both browsers. The policy and
  the refusal do not depend on each other: the refusal stops a bad command line
  even where the browser does not read the policy file, and the policy holds
  for a switch that reaches the browser some other way, such as a
  distribution's wrapper script.
- **No CDP endpoint is reachable from the agent domain.** Before a launch the
  launcher removes a `DevToolsActivePort` file left in the profile. Once the
  browser's start page has loaded, before the restricted RPC serves the
  instance, and at intervals while it runs, the browser domain stops the
  instance if a browser process listens on a TCP port, or if the browser
  writes `DevToolsActivePort`, which it does when it picks the debugging port
  itself (`--remote-debugging-port=0`). The agent domain reaches the browser
  domain only through the restricted RPC, which omits raw CDP (M1's
  deliverable).
- **The pipe's file descriptors stay in the browser domain.**
  `--remote-debugging-pipe` opens no endpoint: the browser reads the protocol
  from its file descriptor 3 and writes it to its file descriptor 4, and only a
  process that holds the other ends of those pipes drives it.
  `RemoteDebuggingAllowed=false` turns the pipe off as well and the launcher
  refuses the switch, so the broker does not drive the kiosk over it, as
  [Kiosk lock policy](#kiosk-lock-policy) already requires. The policy turns
  the port and the pipe off together, so reopening the pipe for the broker
  ([open question 5](#open-questions)) means giving up
  `RemoteDebuggingAllowed=false`, which takes an amendment of this section. If
  the owner makes one, the pipe's descriptors, the browser's ends and the
  broker's, stay in the browser domain and never reach the agent: the broker
  creates them for that one launch, no process of the agent domain inherits,
  receives or relays them, and the agent still gets only the restricted RPC.

The browser domain refuses to start a restricted instance whose managed policy
file does not hold `RemoteDebuggingAllowed=false`, as it refuses one without
`DeveloperToolsAvailability=2`.

| ID        | Threat                                                                                                                                                                                                                                                                                | Answer                                                                                                                                                                                                | Acceptance                      |
| --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------- |
| KIOSK-T7  | The agent opens a CDP endpoint instead of DevTools: a `--remote-debugging-port`, `--remote-debugging-address` or `--remote-debugging-socket-name` switch reaches the kiosk's command line, or the browser listens on a port, and the agent reads the cookie with `Storage.getCookies` | `RemoteDebuggingAllowed=false` keeps remote debugging from starting, the launcher refuses every `remote-debugging-*` switch in every spelling, and no CDP endpoint is reachable from the agent domain | KIOSK-AC4 to KIOSK-AC7          |
| KIOSK-T8  | A DevTools pipe reaches the agent: a `--remote-debugging-pipe` launch whose descriptors the agent domain inherits or receives, or a relay of its messages                                                                                                                             | The policy turns the pipe off and the launcher refuses the switch; reopening it takes an amendment, and its descriptors stay in the browser domain                                                    | KIOSK-AC5 to KIOSK-AC7          |
| KIOSK-T9  | `DeveloperToolsAvailability=2` is taken for the whole lock, and the endpoint starts with it                                                                                                                                                                                           | Value `2` refuses only the attachment to a page; `RemoteDebuggingAllowed=false` is what keeps the endpoint from starting, and a restricted instance does not start without it                         | KIOSK-AC5, KIOSK-AC7            |
| KIOSK-T10 | `RemoteDebuggingAllowed` is written as the string `"false"` or the integer `0`, or in a directory the browser's branding does not read, and Chrome ignores it                                                                                                                         | The JSON boolean `false`, in the pinned directory the launched browser reads, which the probe launch proves; the launcher's refusal does not depend on the policy                                     | KIOSK-AC5, KIOSK-AC6, KIOSK-AC7 |
| KIOSK-T11 | Another browser shares the kiosk's managed directory: a full-access browser loses its endpoint there, a policy file written for it reaches the kiosk, or a second file sets `RemoteDebuggingAllowed` back to `true`                                                                   | No full-access browser of the kiosk's branding runs where the kiosk's browser runs, and the directory holds the generated file alone                                                                  | KIOSK-AC5, KIOSK-AC7            |

Acceptance criteria:

- **KIOSK-AC4.** The kiosk paragraph names `RemoteDebuggingAllowed=false` and
  the refused `--remote-debugging-port`, `--remote-debugging-address` and
  `--remote-debugging-socket-name`, this section and milestone M2 hold them,
  and no file in the tree gives `RemoteDebuggingAllowed` another value in the
  shapes the check reads (a prose, JSON, YAML, Nix or Python assignment, a
  `reg add` command and a `.reg` line), the issue records under `issues/`
  aside, which quote the wording they report.
  `tests/security_spec_amendments_test.py` checks this and fails on the wording
  before this section.
- **KIOSK-AC5.** M2's `test_kiosk_policy_disallows_remote_debugging`: the
  managed policy the browser domain generates holds
  `"RemoteDebuggingAllowed": false` as a JSON boolean, beside
  `"DeveloperToolsAvailability": 2`, as the only file in the pinned managed
  directory of the launched browser's branding. The value `true`, the string
  `"false"`, the integer `0`, a missing key, a file in another branding's
  directory and a second file in the directory that sets `true` each make the
  test fail and keep a restricted instance from starting.
- **KIOSK-AC6.** M2's `test_kiosk_launcher_refuses_remote_debugging_switches`:
  `--remote-debugging-port`, `--remote-debugging-address`,
  `--remote-debugging-socket-name` and `--remote-debugging-pipe`, each in both
  spellings (`--switch=value` and `--switch value`), with a single leading
  dash, with a `/` prefix, in upper case, with surrounding whitespace and as
  the start URL, are refused, and no browser starts. The control launch, the
  same command line without the refused switch, succeeds, and the browser it
  starts inherits no file descriptor above 2.
- **KIOSK-AC7.** M2's `e2e_kiosk_no_clickpath_reveals_cookie` covers a CDP
  attempt. From the agent domain no DevTools endpoint answers
  (`GET /json/version` on every address and port a browser-domain process
  listens on), and no `DevToolsActivePort` file is readable. With the generated
  policy in force, the pinned kiosk browser started by the test itself, past
  the launcher, with `--remote-debugging-port=0` logs that remote debugging is
  disallowed and opens no port, one started with `--remote-debugging-pipe`
  answers no `Browser.getVersion` within 5 seconds, and the probe launch
  passes. The cookie never reaches the agent. The negative control: without
  the policy file the same launch writes `DevToolsActivePort` and
  `/json/version` answers, the pipe answers, the endpoint check stops the
  instance, and the probe launch serves nothing.

## Security domains

A credential-protected task spans **three** domains, not two:

```
┌── AGENT DOMAIN (sandbox) ───────┐        ┌── BROWSER DOMAIN (kiosk) ─────────┐
│ • the LLM agent                 │        │ • Chromium + the account profile  │
│ • workspace = its repos/files   │ kiosk  │   (cookies/tokens at rest HERE)   │
│ • email/chat channels           │  RPC   │ • kiosk-locked, no DevTools/CDP/JS│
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
   `RemoteDebuggingAllowed=false` ([No remote debugging](#no-remote-debugging))
   turns `--remote-debugging-pipe` off as well, so a pipe the broker holds is
   no answer either: reopening it means giving up the policy, which takes an
   amendment, and then its descriptors stay in the browser domain.
6. **Where the kiosk's browser policy lives** (Proposed, 2026-12-10).
   `RemoteDebuggingAllowed=false` and `DeveloperToolsAvailability=2` hold for
   every browser that reads the kiosk's managed policy directory
   ([No remote debugging](#no-remote-debugging)), and the full-access browsers
   the harness drives need the DevTools protocol. Does the browser domain get
   its own root filesystem on every host (a VM, a container or a mount
   namespace), or does the kiosk run a branding no full-access browser on the
   host uses, and which branding on each platform?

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
