<!-- cspell:words bücher bcher myshop -->

## Agent Browser Profiles — Minimal Convention (v0)

### Scope

Defines a shared, cross‑platform convention for storing named browser profiles used by automated agents that require authenticated access to particular websites. A profile represents a persistent browser user data directory plus lightweight metadata that describes login expectations and provenance. This spec’s primary purpose is to make such profiles discoverable by applications while allowing users to transparently know which profile and authentication will be used by the application. The same profile name can be referenced by multiple applications. A default profile is used when none is specified.

#### Motivation

Multiple agentic applications (e.g., a research assistant, an issue triager, and an expense reporter) need to act on behalf of the user across several websites (e.g., `chatgpt.com`, `jira.example.com`, `expense.example.com`). Instead of each app asking the user to log in separately, they discover existing agent browser profiles by matching the sites/username metadata that each profile provides. Typically these apps run using a browser automation framework such as Playwright inside an Electron host. When an expected login is not actually accomplished, the app surfaces the browser viewport to the user via a remote display protocol (CDP screencast or VNC) so the user can complete the login, then resumes and finishes the task — no process restart is required. See the [Browser Automation spec](../Browser-Automation/README.md#user-intervention--remote-display) for details on how remote display works across platforms.

If the app discovers multiple candidate profiles for the same website (for example, different `username` values), our guidance is to ask the user which profile to use for the current task. Applications should communicate profile names clearly and expose options to create new profiles or rename existing ones. Users are expected to become familiar with these profile names, which are reused across applications.

### Base Directory (per‑user)

Profiles live under a single per‑user base directory. It can be overridden by an environment variable; otherwise, standard OS conventions are used.

- Linux: `$XDG_DATA_HOME/agent-browser-profiles` or `$HOME/.local/share/agent-browser-profiles` when `XDG_DATA_HOME` is unset
- macOS: `$HOME/Library/Application Support/agent-browser-profiles`
- Windows: `%APPDATA%\agent-browser-profiles`

Override (highest precedence): `AGENT_BROWSER_PROFILES_DIR`

### Profile Naming and Resolution

- Profile names must match `^[a-z0-9][a-z0-9-_@.]{0,62}$` and must not contain `..`: a
  lowercase slug of 1–63 characters with no spaces, in which `@` and `.` are allowed so a
  profile can be named after its account's email address (`alice.example@example.test`).
- The grammar has one owner, `PROFILE_NAME_PATTERN` / `validate_profile_name` in
  [`crates/agent-browser-profiles/src/lib.rs`](../../crates/agent-browser-profiles/src/lib.rs).
  Every Agent Harbor command that takes a profile name (`ah browser-profiles` subcommands
  including `import-cookies`, `ah browser`, `ah ask`, `ah chat-history backfill`,
  `ah credentials reauth|verify|refresh --browser-profile`, and the vault push/pull of managed
  profiles) accepts exactly the names `ah browser-profiles create` accepts. The Electron
  automation host's copy of the pattern is kept identical by a test in that crate.
- Reserved name: `default` — used when the caller does not specify a profile.
- **Choosing among profiles for a service.** When the caller names no profile and several
  profiles offer the same chat service (`ah ask`, the ask endpoint), a profile whose cookie
  store holds that service's unexpired session cookies is chosen over one that only lists the
  service in `metadata.json` (`login_expectations` or `authenticated_origins`). Among equals,
  `default` is preferred, then the first name alphabetically. A listed origin says the
  profile was logged in once, not that its session is present now: `ah credentials pull`
  refuses a device-bound (DBSC) session, so a `default` profile that also holds Google
  cookies can list `https://chatgpt.com` while its ChatGPT cookies stay on the other device.
  A profile that only lists the service is still used when no profile holds its cookies.
- **Account capabilities (amended 2026-12-02).** Which profile is chosen should also depend
  on what the request needs and what each profile's _account_ can do right now. A profile's
  name says nothing reliable about its account: on 2026-12-02 two ChatGPT profiles named
  after a work account and a second address were both signed in to a third, personal
  account. The automation host therefore records what it observes in the profile's
  `capabilities.json` (see "Account capabilities file" below): the account's e-mail and the
  service's own plan name, read from the service's session endpoint on every run, and each
  capability found missing (ChatGPT's Pro reasoning level, Claude answering "Usage limit
  reached", Deep research absent from the menu) with its reason and a **cooldown**.
  The cooldown defaults to six hours and is set by `AH_CAPABILITY_COOLDOWN_SECS`. When a
  request needs a capability (`--deep-think`, `--deep-research`), selection ranks first the
  profiles where it is **not** in cooldown, then applies the cookie and name rules above. A
  profile whose cooldown has expired is eligible again: the next request that uses it is the
  re-probe, and its outcome either lifts the record or renews the cooldown. A missing
  capability is never an element-not-found failure: the adapter falls back to the highest
  level the account offers and the result says so (`notices`, and the `model` header of
  `ah ask`), or, with nothing to fall back to, fails with a typed `CapabilityUnavailable`
  outcome that names the profile. _Status: the recording, the fallbacks and the typed
  outcomes are implemented in the Electron automation host
  (`electron-app/src/main/browser-automation/capability-cache.ts`); the selection side
  (reading `capabilities.json` in `crates/ah-cli/src/provider_discovery.rs`, `offer_rank`,
  and passing the requested capability into discovery) is not yet built._
- Applications should fail fast on invalid names and print the resolved absolute path.
  Commands that enumerate the profiles directory rather than take a name
  (`ah credentials push`, `ah chat-history backfill --browser-profile all`) never drop a
  directory silently: each one they cannot use is reported with its reason, and the
  command exits non-zero after doing the rest of its work. Push considers the directories
  that hold a `metadata.json`; the backfill sweep considers every directory.

### Directory Layout

```
<AGENT_BROWSER_PROFILES_DIR>/
  <profile-name>/
    metadata.json        # Required metadata (schema v1)
    browsers/            # Playwright persistent context userDataDir
      chromium/
      firefox/
      safari/
      webkit/
    notes.md             # Optional, user-maintained
    capabilities.json    # Optional, written by the automation host (account capabilities)
```

Notes:

- Only `metadata.json` is required by this spec. Subdirectories under `browsers/` are optional and created on demand.
- Data in these directories may contain secrets (cookies, tokens). Store them in user scope; do not commit to VCS.
- Electron-based automation MAY use `<profile>/browsers/chromium` as its `userData` directory, allowing Electron and standalone Playwright sessions to share authentication state for the same profile.

### Account capabilities file: `capabilities.json`

Written by the automation host (never by hand), read by profile selection. Absent means
nothing has been observed. Writes are atomic (temporary file, then rename) and the file is
private to the user (mode 0600). A reader treats an unreadable file or an unknown
`schemaVersion` as absent.

```json
{
  "schemaVersion": 1,
  "services": {
    "chatgpt": {
      "account": { "email": "a@example.test", "plan": "pro", "observedAt": "2026-12-02T12:00:00Z" },
      "capabilities": {
        "deep-think": {
          "status": "unavailable",
          "reason": "quota_exhausted",
          "requested": "Pro",
          "used": "Extra High",
          "message": "ChatGPT \"Pro\" is unavailable: …",
          "observedAt": "2026-12-02T12:00:00Z",
          "cooldownUntil": "2026-12-02T18:00:00Z"
        }
      }
    }
  }
}
```

- `services` is keyed by the automation provider id (`chatgpt`, `claude`, `gemini`, `grok`).
- `account.plan` is the service's own plan name, verbatim (ChatGPT `account.planType` from
  `/api/auth/session`: `free`, `plus`, `pro`, `promax`, …; Claude the chat organization's
  `rate_limit_tier` from `/api/organizations`, e.g. `default_claude_max_20x`).
- `capabilities` is keyed by the `ah ask` capability name (`deep-think`, `xthink`, `think`,
  `deep-research`, or `chat` for a usage limit on plain replies). Only capabilities found
  missing are listed; a run that used one successfully removes its entry.
- `reason` is `not_offered` (the plan does not include it), `quota_exhausted` (included but
  not selectable now: OpenAI documents Pro models as "temporarily unavailable until the
  allowance resets"), or `usage_limit` (the account cannot answer at all). A `superseded`
  notice (the service retired the feature and a successor was used, e.g. Gemini's Deep
  Think) is reported to the user but not recorded, since it says nothing about the account.

### Metadata File: `metadata.json` (Schema v1, v2)

Format: JSON, UTF‑8. Unknown fields must be ignored for forward compatibility.

```json
{
  "schemaVersion": 1,
  "profileName": "default",
  "description": "Primary automation profile",
  "createdAt": "2025-01-01T12:00:00Z",
  "updatedAt": "2025-01-01T12:00:00Z",
  "createdBy": ["my-app", "v1.2.3"],
  "loginExpectations": [
    {
      "origins": ["https://chatgpt.com"],
      "username": "alice@example.com"
    }
  ]
}
```

Field definitions (v1):

- `schemaVersion` (number): Always `1` for this spec.
- `profileName` (string): Redundant safety for human inspection. Not authoritative for path resolution.
- `description` (string, optional).
- `createdAt` / `updatedAt` (RFC3339 strings): For auditing.
- `createdBy` (array<string>): Application and version that created this profile, e.g., `["app-name", "v1.2.3"]`.
- `loginExpectations` (array): Zero or more per‑site discovery hints. Each entry:
  - `origins` (array<string>): Allowed origins for the site (schemes required).
  - `username` (string): Account identifier expected to be logged in (email, handle, or user ID).
    It binds the profile to that account for the entry's origins
    (§ [Login Acquisition Workflow](#login-acquisition-workflow), "The expected account").
    Applications MAY include additional, application‑specific keys inside `loginExpectations` entries to support their own check mechanisms; such keys are not standardized by this spec.

#### Schema v2 (additive, backward compatible)

v2 adds optional fields used by AH primitives (presence-aware profile
selection, AMPA UI-automation adapter authoring, fingerprint
consistency). Readers must accept v1 files unchanged; writers that
emit v2 set `schemaVersion: 2` and may populate any of the new fields.

```json
{
  "schemaVersion": 2,
  "profileName": "marketing-bot-mastodon",
  "createdAt": "2026-06-07T12:00:00Z",
  "updatedAt": "2026-06-07T12:00:00Z",
  "createdBy": ["ah-bot-manager", "v0.4.0"],
  "loginExpectations": [{ "origins": ["https://mastodon.social"], "username": "@acme_growth" }],

  "authenticatedOrigins": {
    "https://mastodon.social": {
      "lastAuthenticatedAt": "2026-06-07T08:23:11Z",
      "method": "cookie-session",
      "expiresHint": "2026-08-07T08:23:11Z"
    }
  },

  "platformBindings": [
    {
      "platform": "mastodon",
      "instance": "mastodon.social",
      "accountIdentifier": "@acme_growth",
      "displayName": "Acme Growth"
    }
  ],

  "fingerprint": {
    "userAgent": "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 ...",
    "viewport": { "width": 1280, "height": 800 },
    "deviceScaleFactor": 1,
    "locale": "en-US",
    "timezone": "Europe/Berlin",
    "acceptLanguage": "en-US,en;q=0.9",
    "platform": "Linux x86_64"
  },

  "humanCadenceDefaults": {
    "typing": { "preset": "thoughtful", "target_wpm": 65, "jitter": 0.25 },
    "mouse": { "curve": "bezier", "overshoot_rate": 0.05 }
  }
}
```

v2 field definitions:

- `authenticatedOrigins` (object, keys are origin strings): Tracks the
  last successful authentication per origin. Used by automation
  schedulers to decide whether a profile is ready or needs a
  `requestHumanAttention` login handoff. `method` is one of
  `cookie-session`, `oauth-refresh`, or `mfa-cached`. `expiresHint`
  is a best-effort hint; do not rely on it for security decisions.
- `platformBindings` (array): Identifies which third-party
  platform/account this profile represents. Used by the
  [Delegated Agent Layer](../Delegated-Agent-Layer.md) and AMPA
  UI-automation adapters to pick the right profile for a given
  `ampa_adapter_install`. Multiple bindings allowed for profiles that
  host multiple accounts (rare).
- `fingerprint` (object): Stable per-profile browser identity. Stored
  here so it persists across automation invocations (the underlying
  Chromium profile already retains these but reading them from
  metadata avoids a launch). Writers should set on first use and not
  change unless explicitly rotated; randomly varying these between
  sessions is a strong bot signal.
- `humanCadenceDefaults` (object): Default
  [human-cadence options](../Browser-Automation/README.md#human-like-interaction-primitives)
  for `ah.type` / `ah.click` when the script omits per-call options.
- `sourceBrowserProfile` (object): Where the profile's cookies were last
  imported from, written by `ah browser-profiles import-cookies` on every
  import (see [Browser-Session-Migration.md](../Browser-Session-Migration.md)).
  Fields: `browserId` (the installation's display name, e.g.
  `Google Chrome`, as `--from` accepts it), `displayName` (the source
  profile's name, e.g. `Default`), `profileDir` (the source profile's
  directory on the importing device), `browserFamily` (`chromium` or
  `firefox`), `device` (the importing device's host name) and `importedAt`
  (RFC 3339). `ah chat-history backfill` reads it to tell whether a signed-out
  session is stale because the source browser holds a newer one
  ([Encrypted-Chat-History-Database.md §6.5](../Encrypted-Chat-History-Database.md#65-sweep-outcomes-and-stale-sessions)).
  It travels with the profile through the vault, so another device can name
  the device to refresh on.

  ```json
  "sourceBrowserProfile": {
    "browserId": "Google Chrome",
    "displayName": "Default",
    "profileDir": "/home/alex/.config/google-chrome/Default",
    "browserFamily": "chromium",
    "device": "workstation-1",
    "importedAt": "2026-10-19T08:00:00Z"
  }
  ```

- `siteModes` (object, optional): the operator's per-site modes
  ([Browser-Command.md BRW-AREQ3](../Browser-Automation/Browser-Command.md#brw-areq3-look-like-one-consistent-person-captchas-go-to-a-granted-solver-or-to-the-person-each-site-has-a-mode-statusapproved)).
  See [Site modes](#site-modes) below.

Readers must continue to honor v1 files unchanged. A v1→v2 in-place
migration adds the new fields with conservative defaults (no platform
bindings, fingerprint synthesized from the existing user-data-dir);
the migration is idempotent.

#### Site modes

`siteModes` says, per site, what an agent driving this profile may do there.
It is written by the operator (by editing `metadata.json`). Agent Harbor reads
it and changes it in one case only (☐ a second is planned: the entry that
[the forwarding setup](../Email-Login-Link-Forwarding.md#profile) writes for the web-mail host,
with the source `email-forwarding-setup`): enabling an Extension that declares site
packs adds a rule for each of a pack's declared domains that no entry covers,
carrying the pack as its `source`, and disabling the Extension removes exactly
the entries carrying that source ([Extensions.md § Bundled packs (SP4)](../Extensions.md#bundled-packs-sp4),
SITE-AREQ4). It never changes or removes an entry without that source.

```json
"siteModes": {
  "default": "agent",
  "sites": [
    { "site": "shop.example", "mode": "read-only" },
    { "site": "forum.shop.example", "mode": "agent" },
    { "site": "auction.example.net", "mode": "operator-only", "note": "terms forbid agents" },
    { "site": "market.example", "mode": "operator-only", "source": "site-pack:market-tools/market" }
  ]
}
```

Modes:

| Mode            | An agent may…                                                                                                                                                                                                                                                                                                                                                                                            |
| --------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `agent`         | use the site fully, within the session's capabilities.                                                                                                                                                                                                                                                                                                                                                   |
| `read-only`     | send only requests whose method is safe in the sense of [RFC 9110 §9.2.1](https://www.rfc-editor.org/rfc/rfc9110#section-9.2.1) (`GET`, `HEAD`, `OPTIONS`, `TRACE`): open pages, follow links, search with a form submitted by `GET`, fetch. A `POST` form, a `POST`/`PUT`/`PATCH`/`DELETE` fetch or XHR, a beacon and a WebSocket (`ws:`/`wss:`, which can write over its `GET` handshake) are refused. |
| `operator-only` | send no request to the site at all (agents only read alert mail about it).                                                                                                                                                                                                                                                                                                                               |

Fields:

- `default` (string, optional): the mode of every host no entry covers.
  Absent: `agent`. An operator who wants agents to only read everywhere except
  named sites sets `"default": "read-only"`.
- `sites` (array, optional): entries `{ "site": <host>, "mode": <mode> }`,
  with an optional `source`. Unknown keys in an entry (such as `note`) are
  ignored.
- `source` (string, optional, 1 to 200 characters, no control character): who
  wrote the entry and why, when it was not the operator by hand.
  `site-pack:<extension>/<pack>` is an entry enabling that site pack wrote,
  its mode the pack's declared default mode for one of its domains (the
  "stated reason" of SITE-AREQ4). It never changes what the entry matches or
  allows; the normalized form keeps it, and the Electron host re-validates it
  (`tests/fixtures/browser-site-modes/vectors.json`).

How `site` is matched:

- `site` is a **host**, not a URL: a domain name, an IPv4 address, or an IPv6
  address (`::1` or `[::1]`). A scheme, port, path, query, `@` or wildcard
  (`*`) is rejected. A mode applies to the host on every scheme (`http`,
  `https`, `ws`, `wss`) and every port.
- Hosts are compared after the
  [WHATWG URL host parser](https://url.spec.whatwg.org/#host-parsing), as
  browsers parse them: case-insensitively, with internationalized names in
  their ASCII (`xn--`) form ([UTS #46](https://www.unicode.org/reports/tr46/)),
  IPv4 shorthands such as `127.1` read as `127.0.0.1`, and one trailing dot
  ignored. `Shop.Example.`, `shop.example` and `SHOP.example` are the same
  site; `bücher.example` and `xn--bcher-kva.example` are the same site.
  Leading and trailing spaces in `site` are ignored.
- A domain covers itself and every subdomain, on label boundaries:
  `shop.example` covers `www.shop.example` and `a.b.shop.example`, not
  `myshop.example` or `shop.example.test`. When several entries cover a host,
  the most specific (longest) one wins, whatever their order, so a subdomain
  can have a mode different from its parent.
- Matching does not consult the Public Suffix List: an entry naming a
  public suffix (`example`) covers every site under it.
- An IP address covers exactly that address. Domain entries never match an
  IP address and IP entries never match a domain, even when one resolves to
  the other. An IPv4-mapped IPv6 address (`::ffff:127.0.0.1`) is the IPv4
  address it maps ([RFC 4291 §2.5.5.2](https://www.rfc-editor.org/rfc/rfc4291#section-2.5.5.2)),
  in an entry and in a request alike.
- A request whose host has an empty label (`.shop.example`, `shop..example`,
  `shop.example..`) cannot be matched against the entries, though a browser
  may still reach a site through it. It gets the most restrictive mode the
  profile gives any host.
- Two entries that normalize to the same host are an error.

A mode is decided by the request's destination host, not by the page that
sends it: a page on an `agent` site cannot `POST` to a `read-only` site or
load anything from an `operator-only` one.

The modes bind every agent-driven use of the profile (`ah browser`, `ah ask`,
the chat-history backfill, the sign-in checks, the forwarding-setup window),
not the person's own use of it; which paths are which is listed in
[Browser-Command.md § Site modes](../Browser-Automation/Browser-Command.md#site-modes).
`siteModes` is validated strictly, and every agent-driven path fails closed:
it refuses to drive a profile whose `siteModes` is malformed (an unknown mode,
a URL in `site`, a duplicate), and reports which entry is wrong. The rest of the metadata stays readable, so a typo there does not break
commands that never drive a page. Enforcement is described in
[Browser-Command.md § Site modes](../Browser-Automation/Browser-Command.md#site-modes).
The grammar has one owner on each side, `crates/agent-browser-profiles/src/site_modes.rs`
(the CLI's parsing and checks) and `electron-app/src/main/browser-automation/site-modes.ts`
(the automation host, which reads `metadata.json` itself and enforces it),
which share the test vectors in `tests/fixtures/browser-site-modes/vectors.json`
for parsing, normalization, matching and request decisions.

### Environment Variables

- `AGENT_BROWSER_PROFILES_DIR`: Absolute path override for the base directory.
- `AGENT_BROWSER_PROFILE`: Default profile name to use when the application does not specify one.

### Security and Portability Notes

- Profile contents may include cookies and tokens protected by OS keychains. Profiles generally do not port across different machines/OSes. Treat them as per‑user, per‑machine.
- Never commit profile directories to source control.

### Login Acquisition Workflow

When an operation needs an authenticated provider session (e.g. `ah ask`, usage capture),
Agent Harbor does **not** assume the managed profile is logged in. It follows this
sequence:

> **Current implementation status:** Linux now performs the full status check →
> browser survey → best-effort import → interactive fallback sequence. macOS M8
> now implements the survey + best-effort import slice of that flow for
> Chromium-family, Firefox, and Safari detection (with Safari failing closed
> when Full Disk Access blocks the cookie store), but macOS interactive login
> surfacing remains deferred to M9. On both implemented platforms, import
> verifies the imported session before proceeding and fails closed when the
> source store is unreadable, permission-gated, or lacks a valid session.

1. **Check the managed profile's login status.** Drive the automation browser at the
   provider and run the adapter's `verifyLogin`. If authenticated as the expected account
   (below), proceed — done.
2. **Survey the user's installed browsers.** If not authenticated, enumerate the browsers
   installed on the user's system — brand, version, default browser, profile paths, and
   per-OS cookie-store location + encryption scheme — via the browser-detection module
   (see [Session Acquisition and Browser Strategy](../Browser-Automation/README.md#session-acquisition-and-browser-strategy)).
3. **Try importing an existing session (zero-friction).** For each candidate, check whether
   it holds a valid, unexpired session for the target provider that AH can import; if one
   imports cleanly and `verifyLogin` then passes as the expected account, done — no
   interactive login. A candidate signed in as any other account is not used: its import is
   rolled back and the next candidate is tried. ☐ When the profile has no expected account
   yet and more than one candidate holds a session for the provider, none is imported
   on Agent Harbor's own choice: the interactive login request lists each candidate's
   browser, profile and signed-in account, and the person picks one or signs in. The
   pick becomes the profile's expected account. _Design choice, 2026-12-27._ Import is
   **best-effort** and subject to the encryption/robustness limits in the strategy doc and
   the OSCrypt/re-encoding rules below (it fails closed for App-Bound-Encrypted Chrome,
   Device-Bound sessions, or sandboxed Safari stores).
4. **Otherwise, pick a browser AH can drive for interactive login.** For **OAuth-gated
   providers** this MUST be a **real, non-Electron browser** — Google blocks embedded
   frameworks; other providers' native flows may use the Electron host. In the current
   Linux M4 implementation, the provider-class registry routes **Gemini** to the real
   Chromium path and keeps `chatgpt`, `claude`, and `grok` on the Electron-hosted path.
   The Linux browser survey currently recognizes Google Chrome, Chromium, Microsoft Edge,
   and Brave as candidates for that real-browser branch. (See the strategy doc.)
5. **Surface the login to the user — locally or via remote view, decided at runtime by
   _where the AH server runs_:**
   - **AH server on the user's own machine (local):** a real desktop session exists, so
     **skip the nested compositor / VNC entirely** and open the login browser as a **real
     top-level window in the user's desktop session**. The user drives it directly, with
     full native browser chrome. The current Linux detector requires a display server
     (`$WAYLAND_DISPLAY` or `$DISPLAY`) and an interactive CLI TTY before taking this path.
   - **AH server remote / headless (not the user's machine):** there is no user-visible
     desktop, so drive the login window inside AH's **hidden desktop session** (nested
     compositor) and ask the user to complete the login through the **WebUI remote view**
     (wayvnc → noVNC), per
     [User Intervention — Remote Display](../Browser-Automation/README.md#user-intervention--remote-display).

   This choice affects **only how the viewport is surfaced**; the acquisition logic is
   identical either way.

**The expected account.** `verifyLogin` reports the signed-in account identifier
(`LoginStatus.username`). When the profile's `loginExpectations` entry for the provider's
origin names a `username`, only that account counts as authenticated, in step 1, after an
import and after an interactive login; a session for another account fails the operation
and is never used to send a prompt. A profile with no expectation for the provider takes the
account of its first verified login and records it as that entry's `username`. Changing the
account a profile is bound to is an explicit user action, never a side effect of recovery.

6. **Import the confirmed session into the managed profile.** Once `verifyLogin` confirms
   success, persist the resulting cookies into the managed profile the automation drives,
   using the same-store or re-encoding rules in
   [Cookie Encryption and the OSCrypt Password Store](#cookie-encryption-and-the-oscrypt-password-store-linux)
   below. If the login browser _is_ the managed profile's browser on the _same_ profile
   directory, no transfer is needed. On Linux, this is still a no-op for the
   real-browser branch because standalone Chromium already writes directly into the
   managed profile's `browsers/chromium` directory; M6 additionally covers
   best-effort cross-browser import from surveyed Chromium-family and Firefox stores.

Steps 2–3 are the zero-friction fast path; steps 4–6 are the reliable fallback. The whole
sequence re-runs on demand whenever a session later expires.

> **Interactive-surface tail — see [Interactive-Login-Requests.md](../Interactive-Login-Requests.md).**
> Steps 5–6 (surfacing a login window and waiting for the user) are defined
> normatively there: the interactive fallback is raised as a durable
> **`LoginRequest`** that appears in the user's Inbox, the browser surface is
> **owned by the request** (never outliving it, spawned on view and reaped when
> idle per [Login-Surface-Lifecycle.md](../Login-Surface-Lifecycle.md), no
> `AH_LOGIN_TIMEOUT_SECS`), the surface registry is **per-request** (replacing
> the single global `ah-remote-view-state.json`), and completion auto-detected by
> `verifyLogin` resumes the durably-parked requester. The fast path (steps 1–4)
> and the transports (real-Chromium vs. Electron, `LocalDesktop` window vs.
> `RemoteView` wayvnc→noVNC) are unchanged; only their ownership/lifetime move to
> the request.

### Cookie Encryption and the OSCrypt Password Store (Linux)

A profile may be **created or logged into** by one Chromium-family process and
later **driven** by another — for example an interactive `ah browser-profiles
login` (or `ah desktop login-session`) using a standalone Chromium, followed by
`ah ask` driving the **Electron** automation browser. For this to work, both
processes must agree on how cookie values are encrypted on disk.

On Linux, Chromium encrypts cookie/password values via **OSCrypt**, which picks a
backend by auto-detecting the desktop environment unless `--password-store` is
passed:

- **`basic`** — no keyring. Depending on the build this means either the
  hardcoded "peanuts" key (`v10` prefix on `encrypted_value`) or storing values
  **unencrypted** in the `value` column. Notably, on the same machine a
  standalone Chromium under `--password-store=basic` may write **`v10`-encrypted**
  cookies while Electron under `--password-store=basic` writes **plaintext** —
  the same flag, different on-disk form.
- **`gnome-libsecret` / `kwallet`** — a per-user key from the Secret Service /
  keyring (`v11` prefix).

A process whose OSCrypt backend differs from the one that wrote the cookies
**cannot decrypt them and silently drops them on load**, which presents as a
logged-out session even though the cookies are physically present in the DB.
This is the root cause behind "I logged in but `ah ask` says I'm not
authenticated." Auto-detection is also unreliable on headless hosts (a dbus
session may be present without a usable keyring).

**Rules for agent browser profiles:**

1. **Pin the password store.** All automation Chromium/Electron processes launch
   with `--password-store=basic` so cookie stores are written and read in a
   single, consistent mode regardless of keyring availability. (Implemented for
   the Electron automation app in `electron-app`'s main process when
   `--automation-mode` is set.)
2. **Prefer same-browser login.** Logging in with the _same_ browser that drives
   the automation avoids any cross-store transfer.
3. **Cross-store transfer requires re-encoding, not byte-copying.** Cookie
   blobs are encryption-mode-specific; copying them verbatim across mismatched
   backends fails. To import a standalone-Chromium (`v10`) login into a
   plaintext-mode Electron profile, **decrypt and re-store as plaintext**:

   ```bash
   ah browser-profiles copy-cookies \
     --from-path <profile>/browsers/chromium/Default \
     --to-path   <profile>/browsers/chromium \
     --services chatgpt --decrypt
   ```

   `--decrypt` decrypts Linux `v10`/basic ("peanuts") values and writes them to
   the `value` column with an empty `encrypted_value`, which a plaintext-mode
   target reads directly. (`v11`/libsecret values are left unchanged, since they
   require the live keyring secret.) Note the **store-location** detail: a full
   Chromium browser keeps cookies under `…/chromium/Default/Cookies`, while an
   Electron `session.fromPath(…/chromium)` reads `…/chromium/Cookies` — hence the
   explicit `--from-path`/`--to-path`.

4. **Write cookie rows the way Chromium does.** Agent Harbor writes cookies into a
   profile's store (`credentials pull`, `copy-cookies`, imports) and Electron then reads and
   updates the same store. Chromium's store (version 24) keys a row by `host_key`,
   `top_frame_site_key`, `has_cross_site_ancestor`, `name`, `path`, `source_scheme` and
   `source_port`, and records an unpartitioned cookie (empty `top_frame_site_key`) with
   `has_cross_site_ancestor = 1`. Agent Harbor writes each cookie with the identity its
   `SessionBundle` carries ([Browser-Session-Migration.md](../Browser-Session-Migration.md)):
   an unpartitioned cookie with `has_cross_site_ancestor = 1`, replacing every unpartitioned
   row with the same `(host_key, name, path, source_scheme, source_port)`; a partitioned
   cookie with its own `top_frame_site_key` and `has_cross_site_ancestor`, replacing only the
   row with that full key. A write never touches a row of another partition. A new store is
   created with Chromium's unique index. Otherwise Electron's next update
   of the cookie misses Agent Harbor's row and adds a second one, and the store holds two
   rows for one cookie; in a store with the older unique constraint the update fails
   instead and the renewed cookie is lost. Rows written before this rule (an
   unpartitioned row with `has_cross_site_ancestor = 0`) are brought to Chromium's form
   whenever Agent Harbor writes to the store: one that has a twin with 1 is removed, and
   the rest are set to 1.

**Security note:** plaintext cookie storage trades on-disk confidentiality for
portability. It is acceptable only because agent browser profiles are already
sensitive, per-user, per-machine artifacts (see above) — never commit them, and
keep them under user-only permissions.
