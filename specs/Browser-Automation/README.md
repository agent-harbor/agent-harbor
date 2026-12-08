<!-- cspell:words safaridriver geckodriver pinnable DBSC chromeless -->

## Browser Automation

Each document in this folder describes an automation targeting a specific site that agents‑workflow interacts with. Automations share the Agent Browser Profiles convention in [../Agent-Browsers/Agent-Browser-Profiles.md](../Agent-Browsers/Agent-Browser-Profiles.md) for persistent, named profiles.

Browser automation serves as the foundation for cloud agent support, enabling seamless integration between local CLI workflows and cloud-based AI platforms. All cloud agents currently require browser automation for authentication, task submission, and progress monitoring.

### Structure

- `<site>.md` — High‑level behavior of the automation (e.g., `Codex.md`).
- `<site>-Testing.md` — Testing strategy and edge cases for the automation.
- [`Browser-Command.md`](Browser-Command.md) — `ah browser`, the general-purpose, profile-bound browser scripting CLI (counterpart of `ah desktop`).

### Common Principles

- Use Playwright-driven automation running inside the Electron browser host, bound to a selected Agent Browser Profile.
  - Electron sets `userData` to `<profile>/browsers/chromium`, sharing cookies and authentication across sessions.
  - Reuse the Electron-bundled Node runtime; keep Electron/Node versions within Playwright's supported matrix (Node 20/22/24) to avoid driver drift.
- Prefer a hidden automation window by default:
  - The automation `BrowserWindow`/`<webview>` is created with `show: false` and runs in the background.
  - When login is missing/expired or UI drift is detected, the browser viewport is surfaced to the user via CDP screencast (see [User Intervention](#user-intervention--remote-display)); no restart is required.
- Detect UI drift and fail fast with actionable diagnostics. When possible, surface the browser viewport to help the user investigate.
- Integrate with `ah agent record` for session recording and `ah agent follow-cloud-task` for real-time monitoring.
- Support completion notifications with custom `agent-harbor://` links for seamless WebUI integration.
- Enable dual monitoring: browser automation can run alongside TUI interfaces for comprehensive progress tracking.

### Why Electron (not standalone Playwright/Chromium)

Electron is the required browser host for all automations — standalone Playwright Chromium is **not** used. This is a deliberate design choice driven by bot-detection:

- **Browser fingerprinting**: Services like ChatGPT, Claude, and others deploy bot-detection systems (Cloudflare Turnstile, etc.) that reliably identify and block standalone Playwright/Chromium instances. These systems detect the `navigator.webdriver` flag, headless rendering characteristics, and non-standard Chromium builds.
- **Electron as a regular browser**: Electron embeds a stock Chromium engine and presents as a normal desktop application. It does not trigger the automation-detection heuristics that flag standalone Playwright browsers.
- **Cookie encryption compatibility**: Chromium encrypts cookies using OS-specific keystores (GNOME Keyring on Linux, Keychain on macOS, DPAPI on Windows). A standalone Playwright Chromium uses a different password store context and cannot decrypt cookies created by Electron or the user's regular browser. By using Electron consistently, all sessions share the same encryption context.

> **Caveat — interactive OAuth login is a different problem from ongoing automation.**
> Electron evades _site_ anti-bot systems (Cloudflare Turnstile, `navigator.webdriver`
> checks) well enough to **drive an already-authenticated session**. It does **not** pass
> identity providers' **interactive login** checks: Google — and others — block OAuth
> sign-in from **embedded browser frameworks** (Electron/CEF/WebView) _by policy_ (an
> anti-MITM control), which UA/fingerprint spoofing cannot reliably defeat. Session
> _acquisition_ therefore follows a different path than session _use_; see
> [Session Acquisition and Browser Strategy](#session-acquisition-and-browser-strategy).
>
> **Field refinement (2026-09).** Even for session _use_, the Electron host is sometimes flagged by
> vendor anti-bot — the "presents as a normal app, evades detection" premise is not absolute
> (Electron UA token, missing components). The mitigations (hardened real-stock-Chrome for
> acquisition, automation-signal suppression, minimal-interaction + AH-managed login passkey, keeping
> the login origin out of the MITM, and a **real-Chrome fallback for session use** when a vendor flags
> Electron), plus the fix for the awkward chromeless-window UX (real-browser chrome + synthetic
> remote-view navigation controls), are specified in
> [Credential-Automation.md](../Credential-Automation.md) §"Login-browser engine & anti-detection".

### Session Acquisition and Browser Strategy

Two problems must be kept separate:

1. **Session use (ongoing automation)** — driving an already-authenticated chat session
   (`ah ask`, usage capture, research briefs). Runs in a browser Agent Harbor controls.
2. **Session acquisition (interactive login)** — obtaining the authenticated session in
   the first place, which must originate from the user's identity/environment.

**Automation (session use) runs only in the browser engine Agent Harbor controls the
_choice_ of** — the Electron-hosted Chromium. Agent Harbor does **not** automate the
user's arbitrary installed browser for ongoing work:

- Playwright drives three engines — Chromium, Firefox, WebKit — but only its **own
  bundled builds**. It cannot drive the user's real **Safari** (that requires
  `safaridriver`/WebDriver, macOS-only, and Playwright does not support it), nor the
  user's installed **Firefox with their profile** (Playwright ships a patched Firefox;
  the user's profile needs WebDriver BiDi / geckodriver). Driving the user's real browser
  would also re-expose the same automation-detection signals on that browser.
- Choosing the engine reduces the automation surface to **one engine family (Chromium)
  with a known desktop-app presentation** — not an N-brand × N-engine matrix — and needs
  no additional automation engines (safaridriver / geckodriver).
- **The Chromium _version_ is NOT pinnable at runtime outside our own dev/CI.**
  Agent Harbor builds and tests against a pinned Electron/Chromium, but end-user installs
  drift: OS/app auto-updates and security patches, Linux distributions **unbundling
  Electron apps to use system Electron**, and enterprise-managed browser versions all
  move it out of our control. Automation therefore MUST **detect the runtime
  Chromium/Electron version, declare and enforce a supported version _range_, and carry
  version-aware logic where behavior differs** (the same discipline applied to acquired
  browsers — just narrowed to one engine family instead of all brands). "Controlled"
  means _we choose the engine and its presentation_, **not** that a single version is
  frozen everywhere.
- The remaining version-specific logic is of two kinds: **browser-version** differences
  (handled by runtime detection + a supported range, above) and **target-site UI drift**
  (ChatGPT / Gemini / … composer changes), the latter handled per-adapter with dated
  observation logs. Both are addressed by runtime awareness, not by assuming a fixed
  environment.

**Session acquisition MUST NOT depend on automating the user's browser.** There are two
mechanisms; the **operational order tries the low-friction one first and falls back to the
reliable one** (the end-to-end sequence — check status → survey → import → interactive
login → import result — is specified in
[Agent Browser Profiles → Login Acquisition Workflow](../Agent-Browsers/Agent-Browser-Profiles.md#login-acquisition-workflow)):

1. **Best-effort session import from the user's browser — tried first (zero friction).**
   When the user already has a session in an installed browser, Agent Harbor imports it to
   avoid re-login. It is **best-effort and MUST fall back to interactive login** (mechanism 2) when no importable session exists or the store is unreadable, because:
   - Cookie encryption is a per-browser / per-OS / per-version matrix (Firefox
     `cookies.sqlite` is plaintext; Chromium uses OS keystores; Safari's store is
     sandboxed behind Full Disk Access).
   - **Chrome App-Bound Encryption** (Windows, ~Chrome 127+) and **Device-Bound Session
     Credentials (DBSC)** are being deployed _specifically_ to defeat cookie extraction,
     so for Google in particular this capability is **declining by design**.
   - A session is sometimes more than cookies (localStorage / IndexedDB tokens, device
     binding), which raw cookie copy will not capture.

   The most durable form of import is a **user-installed browser extension** that reads
   the session via the legitimate extension API (survives App-Bound Encryption; works on
   Chromium/Firefox, not Safari), rather than raw cookie-DB extraction.
   In the current implementation, AH performs this stage on Linux for surveyed
   Chromium-family and Firefox profiles, and on macOS for surveyed
   Chromium-family and Firefox profiles while also detecting Safari and failing
   closed when Safari's cookie store is blocked by Full Disk Access. If the
   store is unreadable, permission-gated, or lacks a valid unexpired provider
   session, AH fails closed and continues to interactive login where that
   platform's interactive path exists.

2. **Controlled interactive login — the reliable fallback.** [normative] When nothing is
   importable, Agent Harbor walks the user through login in a browser it can drive. For
   every provider this MUST be a **real, non-Electron browser** (the user's installed
   Chrome/Chromium, resolved at runtime via the browser-detection module below), never the
   Electron host; the session is then carried into the automation profile and verified
   there ([Interactive-Login-Requests.md](../Interactive-Login-Requests.md) § Credential
   carry). Because a
   real browser is a genuine browser it is accepted by identity providers and presents
   **real browser chrome** (address bar, back/forward/reload) so the user can navigate the
   login and verify the origin. How the viewport is surfaced depends on where the AH server
   runs — a **real top-level window** in the user's own desktop session when AH runs on the
   user's machine, or AH's **hidden session + WebUI remote view** when it is remote/headless
   (see the workflow doc and [User Intervention — Remote Display](#user-intervention--remote-display)).
   Cookie-store encryption MUST be pinned consistently (`--password-store=basic` on Linux)
   so the carry can re-encode the session the login establishes.

A **browser-detection / discovery module** underpins both paths — enumerate installed
browsers, versions, the default browser, profile paths, and per-OS cookie-store locations
and encryption schemes. Adopt a mature implementation rather than hand-rolling per-OS
logic, and make the automation adapters **aware of the acquired browser's brand/version**
where it matters.

#### Rationale

- **Google's block is policy, not a bug to route around.** Since 2021 Google prohibits
  OAuth in embedded browser frameworks (an anti-MITM measure — an embedding app could
  inject scripts, log keystrokes, or steal session cookies), enforced via User-Agent +
  UA-Client-Hints + client-side JavaScript that is _designed_ to resist spoofing. Chasing
  a spoof is an arms race the provider intends to win. Direct testing (2026-07) confirmed
  the Electron browser is rejected at `accounts.google.com` even with a clean stock-Chrome
  User-Agent, `navigator.webdriver = false`, working (SwiftShader) WebGL with a spoofed
  hardware renderer, and `chrome.runtime` present — i.e. the fingerprint tells were fixed
  and Google still blocked it. The sanctioned answer is a real browser.
- **Browser _version_ is uncontrollable at runtime — plan for a range, don't assume a
  pin.** We can pin Electron/Chromium in dev/CI, but not on end-user installs: auto-update
  and security patches move it, Linux distributions routinely **unbundle Electron apps to
  use system Electron**, and managed environments impose their own versions. So even our
  _own_ automation browser is a moving version target and must be handled by runtime
  detection + a declared supported range + version-aware code. What choosing the engine
  buys is a **smaller, single-engine surface** (one Chromium family, one desktop-app
  presentation) instead of the full brand × engine × OS matrix and the multi-engine stack
  (CDP + safaridriver + geckodriver) that automating the user's arbitrary browser would
  demand — it does **not** buy a frozen version. The user's arbitrary browser is touched
  only for _login_ (where a real browser is exactly what providers require) or _cookie
  import_ (best-effort).
- **Cookie import is an optimization, not a foundation.** It removes re-login friction
  where it works, but ABE/DBSC make it a declining capability for the highest-value
  provider (Google), so the architecture must not depend on it and must always fall back
  to interactive login.
- **Interactive login needs real browser chrome.** A chromeless automation frame is
  unusable for real login flows — no way to pick an OAuth provider, recover from a wrong
  turn (e.g. a password page when the account is OAuth-only), or verify the login origin
  against phishing. A real browser provides this natively; an Electron login window would
  otherwise require building custom navigation UI, and would still fail Google's block.

### Runtime Browser-Version Awareness

The Electron automation host must validate the **live** browser runtime before
selectors or UI observations are trusted. The important invariant is the version
that is actually running on the user's machine, not the Electron/Chromium
version pinned in local development or CI.

Current M7 policy:

- Detect Chromium and Electron from the live runtime (`process.versions.chrome`
  and `process.versions.electron`) at startup.
- Enforce a supported Chromium **major** range of `130-133`.
- Fail fast with a typed unsupported-runtime error when the detected Chromium
  major is outside that range.
- Include the detected runtime versions in adapter drift diagnostics so
  browser-version drift and target-site UI drift can be distinguished in logs
  and observation updates.

The user-facing unsupported-runtime message must stay actionable: it tells the
operator which Chromium/Electron runtime was detected, what supported range AH
currently accepts, and whether the right fix is to update Agent Harbor/Electron,
use a supported package build, or refresh the adapter observations/selectors for
that runtime.

For tests that exercise the runtime parser outside a real Electron process, the
automation host accepts `AH_AUTOMATION_CHROMIUM_VERSION_OVERRIDE` and
`AH_AUTOMATION_ELECTRON_VERSION_OVERRIDE` as explicit version-string overrides.
Those overrides are for verification only; production behavior must use the live
runtime versions.

### Headless Operation — Nested Compositors

When no desktop display is available (SSH sessions, CI, headless servers), Agent Harbor launches a **nested Wayland compositor** to provide a fully-functional display environment for Electron:

- **Linux**: A headless sway compositor is launched automatically. Electron connects to it via `WAYLAND_DISPLAY` and renders normally inside the compositor. Sway uses `WLR_BACKENDS=headless` with software rendering (pixman) and creates no visible windows.
- **No `--ozone-platform=headless`**: We avoid Chromium's built-in headless mode because it produces detectable rendering artifacts that trigger bot-detection. The nested compositor provides a real display server, making Electron's rendering indistinguishable from a desktop session.
- **Sway over weston**: Sway (wlroots-based) is preferred because wayvnc — the primary VNC server for Wayland — only works with wlroots compositors. Weston does not support wayvnc and cannot switch from headless to visible mode at runtime. Sway also supports virtual output management (`swaymsg create_output`) and has an active render loop required for video capture.

### Isolated Agent Sessions (Windows/macOS)

On Windows and macOS, the native window system is always available for basic operation. For fully isolated agent sessions (e.g., multiple agents with separate browser profiles running concurrently), these platforms support **concurrent desktop sessions**:

- **Windows**: Dedicated agent user accounts with `CreateProcessAsUser`, or Windows Station/Desktop isolation APIs. Windows cannot move windows between sessions — this is a kernel-enforced security boundary.
- **macOS**: `launchctl asuser` or `CGSCreateLoginSession` create separate login sessions. Background sessions continue running but have no direct display or input access.

Each agent gets its own desktop environment with independent clipboard, focus state, and window management — without interfering with the user's active session.

### User Intervention — Remote Display

When the agent detects that user intervention is needed on an **already-running
automation session** (CAPTCHA, mid-run UI drift), it must surface that browser's viewport
for interactive use. Because the _automation_ browser runs in an isolated display session
(nested compositor on Linux, separate desktop session on Windows/macOS) for concurrency
and isolation, **its windows cannot be moved to the user's session** — a remote display
protocol is required, as described below.

> **Interactive _login acquisition_ is a separate flow with a local shortcut.** Login
> acquisition (see
> [Agent Browser Profiles → Login Acquisition Workflow](../Agent-Browsers/Agent-Browser-Profiles.md#login-acquisition-workflow))
> launches its **own** login browser, so when the AH server runs **on the user's own
> machine** it can open that as a **real top-level window in the user's desktop session** and
> skip the remote-display path entirely. The remote display below is required for login
> only when the AH server is **remote/headless**, and always for intervening on an
> isolated, already-running automation session.

#### Primary: CDP Screencast (cross-platform)

The simplest and most portable approach uses Chrome DevTools Protocol, which is already available via Electron's `--remote-debugging-port`:

- **`Page.startScreencast`** streams compressed frames (JPEG/PNG) of the browser viewport.
- **`Input.dispatchMouseEvent`** and **`Input.dispatchKeyEvent`** relay user interactions back to the browser.

Agent Harbor serves these through a lightweight WebSocket-based control page that the user opens in their own browser. This works identically on Linux, Windows, and macOS — no OS-level display manipulation needed. The user sees the browser viewport in a `<canvas>` element and can click/type to complete logins or solve CAPTCHAs.

**Limitations**: CDP screencast shows only the page viewport (**not** browser chrome like
the address bar, back/forward, or reload). Frame rate is limited (~10–30 fps). There is no
audio. This is fine for **CAPTCHA / mid-run intervention** on an existing session, but it
is **not** sufficient for a full interactive **login**: the user often needs to navigate
(pick an OAuth provider, recover from a wrong turn such as a password page on an
OAuth-only account) and to verify the login origin against phishing — all of which need
real navigation chrome. Login therefore uses either a **real top-level browser window**
(AH on the user's machine) or the **full-desktop VNC path** below (remote/headless AH),
per [Login Acquisition Workflow](../Agent-Browsers/Agent-Browser-Profiles.md#login-acquisition-workflow) — not viewport-only screencast.

#### Fallback: VNC + noVNC (full desktop access)

When full-desktop visibility is needed (e.g., for debugging window management issues or interacting with browser chrome), a VNC layer provides access to the entire compositor/session:

| Platform     | VNC Server              | Notes                                                                                                                      |
| ------------ | ----------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| Linux (sway) | **wayvnc**              | Attaches to wlroots compositor via wlr-screencopy. Supports detached mode (start before needed, attach on demand).         |
| Windows      | TightVNC / UltraVNC     | Runs in the agent's session. Alternative: `mstsc /shadow:<SessionID> /control` for RDP session shadowing (requires admin). |
| macOS        | Built-in Screen Sharing | Each user session can run its own VNC server. Connect via `vnc://localhost:<port>` from the active session.                |

**noVNC** (browser-based VNC client via WebSocket) provides a unified frontend — the user opens a URL in their browser, no VNC client installation required. noVNC can be embedded in the Agent Harbor WebUI for a seamless experience.

#### Choosing the right approach

| Scenario                                 | Protocol              | Reason                                                                                     |
| ---------------------------------------- | --------------------- | ------------------------------------------------------------------------------------------ |
| Interactive login (AH on user's machine) | Real top-level window | No isolation to bridge; full native browser chrome for navigation/origin-verification      |
| Interactive login (AH remote/headless)   | VNC + noVNC           | Login needs navigation chrome (OAuth choice, recovery, origin check) that screencast lacks |
| CAPTCHA / mid-run intervention           | CDP Screencast        | Lightweight, cross-platform; viewport-only is enough to click/solve within one page        |
| Debugging automation issues              | VNC + noVNC           | Full desktop view including compositor, window positioning, etc.                           |
| Recording / streaming sessions           | VNC or wf-recorder    | Full-fidelity capture of the compositor output                                             |

### Provider Re-authentication Automation

As of 2026-05-22, subscription-provider credential re-authentication uses the same Agent Browser
Profile concept as cloud task automation. `ah credentials reauth <account> --method web` runs the
third-party agent's native login command in an isolated acquisition HOME while setting `BROWSER` to
an Agent Harbor wrapper. The wrapper opens the provider login URL in the selected profile and lets
the native agent receive its normal localhost/OAuth callback.

This workflow is intentionally different from configuring a custom LLM endpoint. Codex, Claude
Code, Cursor Agent, and Gemini CLI all have provider-specific subscription login paths that differ
from API-key authentication. Re-authentication must exercise those native paths so usage limits,
token refresh, account selection, and subscription entitlement handling match production.

Provider mapping:

| Agent        | Login origin(s)                            | Notes                                                                                         |
| ------------ | ------------------------------------------ | --------------------------------------------------------------------------------------------- |
| Codex        | `chatgpt.com`, `auth.openai.com`           | Uses Codex ChatGPT plan login, not OpenAI API-key setup.                                      |
| Claude Code  | `claude.ai`                                | AH forces the Claude.ai login method for acquisition so Console API-key auth is not selected. |
| Cursor Agent | `cursor.com`                               | Runs `cursor-agent login`, which Cursor documents as browser authentication.                  |
| Gemini CLI   | `gemini.google.com`, `accounts.google.com` | Preselects `oauth-personal`, the documented Google login path for AI Pro/Ultra subscribers.   |

The current CLI bridge uses the repository's `BrowserLauncher` Playwright helper so the feature is
easy to run from the Nix development shell. Production packaging must keep the same external
contract but should route the wrapper to the Electron browser host described above for
**session use**, because the Electron host is the long-term anti-bot and
cookie-encryption-compatible _automation_ runtime.

**Interactive login is never in the Electron host.** Every provider performs the _interactive
login_ in a **real, non-Electron browser** per
[Session Acquisition and Browser Strategy](#session-acquisition-and-browser-strategy), and the
session is carried into the automation profile. The Electron host then _uses_ the acquired
session for automation.

### Human-like Interaction Primitives

`ah browser` exposes a set of JS helpers on top of the Electron-hosted
Playwright `Page` API that produce realistic timing and motion. They
are first-party utilities that every automation script can use; the
goal is to keep behavior indistinguishable from a human at low to
moderate volumes without forcing each script author to re-invent the
same jitter math.

#### Typing cadence

```typescript
interface TypingCadenceOptions {
  /// Preset that picks a target distribution; overridable per field.
  preset?: 'thoughtful' | 'quick' | 'texting' | 'careful';
  /// Average keystrokes per minute. Default per preset.
  target_wpm?: number;
  /// Standard deviation as a fraction of the target.
  jitter?: number;
  /// Probability of a transient backspace-and-retype per character.
  typo_rate?: number;
  /// Longer pause after punctuation (ms range).
  punctuation_pause_ms?: [number, number];
  /// Pause between words (ms range).
  inter_word_pause_ms?: [number, number];
  /// Optional active-hours window that suppresses bursts outside it
  /// (used by the idle-pacing helper, see below).
  active_window?: ActiveWindow;
}

ah.type(locator: Locator, text: string, opts?: TypingCadenceOptions): Promise<void>
ah.types: { thoughtful, quick, texting, careful }   // preset constants
```

Implementation note: inter-keystroke delays are sampled from a
log-normal distribution rather than the uniform `{ delay: X }` that
Playwright's native `Page.type` accepts; this matches measured human
typing curves and avoids the "metronome" signature.

#### Mouse motion

```typescript
interface MouseMotionOptions {
  /// Curve shape — bezier with control-point jitter.
  curve?: 'bezier' | 'linear';
  /// Approximate transit time (ms range).
  duration_ms?: [number, number];
  /// Probability of an overshoot-and-correct.
  overshoot_rate?: number;
  /// Pixel jitter at endpoints.
  endpoint_jitter_px?: number;
}

ah.click(locator: Locator, opts?: MouseMotionOptions): Promise<void>
ah.hover(locator: Locator, opts?: MouseMotionOptions): Promise<void>
ah.drag(from: Locator, to: Locator, opts?: MouseMotionOptions): Promise<void>
```

#### Idle pacing helper

```typescript
interface ActiveWindow {
  /// e.g. "08:00-22:00" in the bot's apparent timezone
  hours: string;
  timezone: string;
  /// Density: how dense the activity should appear within the window.
  density?: 'low' | 'normal' | 'high';
}

ah.pacing.wait_for_natural_send_window(opts: {
  active_window: ActiveWindow;
  recent_outbound_ts?: Date[];
  min_gap_secs?: number;
}): Promise<void>
```

`wait_for_natural_send_window` returns when the current time is inside
the configured active window AND a randomized cool-down past the last
outbound has elapsed (proportional to the `density`). Useful for
marketing-style agents and any scheduled posting workflow.

These helpers are not messaging-specific. Any script that wants to
look like a human user benefits — research scrapers, QA harnesses,
demo recorders, and AMPA UI-automation adapters all consume the same
APIs.

### `requestHumanAttention` (host bridge)

Scripts use a single API to escalate to a human (for 2FA, CAPTCHA,
expired-login takeover, ambiguous UI state, or any other reason):

```typescript
interface RequestHumanAttentionOptions {
  kind: 'two_factor' | 'captcha' | 'login_expired' | 'attention';
  title: string;
  body?: string;
  body_format?: 'text' | 'markdown' | 'html';
  attachments?: Attachment[];
  expect_response: boolean;
  response_schema?: JsonSchema;
  urgency?: 'low' | 'medium' | 'high' | 'critical';
  expires_in_secs?: number;
}

ah.requestHumanAttention<T extends RequestHumanAttentionOptions>(
  opts: T
): Promise<T['expect_response'] extends true ? ResponsePayload : void>
```

The host populates `visual_handoff_url` from its CDP screencast or
VNC infrastructure (see § User Intervention — Remote Display) and
publishes a `Notification` through
[Notification Routing](../Notification-Routing.md). The user's
configured routes decide where the notification surfaces. The
returned promise blocks the script until the user responds or
`expires_in_secs` elapses; the automation session's idle TTL is
paused while awaiting.

**`ah browser` (implemented, AQ6).** The API is the `ah` global of a
`run-script` script
([Browser-Command § The injected `ah` global](Browser-Command.md#the-injected-ah-global-handing-the-page-to-a-person)).
The Electron host serves the page's CDP-screencast remote view (below) and
asks the `ah browser` process, over their JSON-RPC stdio link, to raise the
request; `ah browser` publishes it into the local daemon's notification
store with the bridge, pauses the instance's idle reaper, and waits for the
response there. Inside an agent session that `ah browser` is a browser host
the daemon starts outside the session's sandbox, never the session's own
([Browser-Command § From inside a sandbox](Browser-Command.md#handing-the-page-to-a-person)). Only the person's answer resumes the script: the request is
published person-answered, and is answered only with the view's own
Done/Decline or through the daemon's `/respond` with the person's UI
credential (the desktop app or the signed-in WebUI); every other answer is
refused, and the view's URL, the secret the answer is bound to, is kept from
everyone else
([Browser-Command § Who can answer](Browser-Command.md#handing-the-page-to-a-person)). The handoff waits for the person even when `expect_response` is
false: the notification is always published response-required, and
`expect_response` only decides whether the script receives the payload. The
promise rejects with `HANDOFF_DECLINED`, `HANDOFF_TIMEOUT`,
`HANDOFF_CANCELLED` or `HANDOFF_UNAVAILABLE`. A second call,
`ah.reportHandoffOutcome(completed, detail?)`, records whether the flow
completed afterwards. Each handoff's timings and outcome are kept in the
request (`payload.extras.handoff`) and exported with
`ah browser handoffs export`
([Browser-Command § Handing the page to a person](Browser-Command.md#handing-the-page-to-a-person)).

The remote view is a control page served by the Electron host on
`127.0.0.1` at an ephemeral port, its path carrying a random 256-bit token;
its WebSocket refuses a foreign `Origin` and the page is served with a
strict Content-Security-Policy. Frames come from `Page.startScreencast`
through Electron's `webContents.debugger`, with Electron's own capture as
the fallback when no screencast frame arrives; clicks, keys and pasted
text go back through `Input.dispatchMouseEvent`, `Input.dispatchKeyEvent`
and `Input.insertText`. A typed character is replayed as its key's press
carrying the text (`Input.dispatchKeyEvent` key down with `text`, then key
up), so the page sees the keydown, keypress, input and keyup a person's
typing produces; a character composed with Option (macOS) or AltGr types
like any other, and a key that types nothing (Enter, Tab, Backspace, a
shortcut) carries its modifiers. The control page leaves the paste
shortcut (Cmd+V, Ctrl+V, Shift+Insert) to the viewer's own browser and
sends the text of the resulting `paste` event, whole and in order, which
reaches the page's focused field through `Input.insertText`; input is
relayed one message at a time in the order it arrived. A password
manager's autofill cannot reach the view: the page is a picture on a
`<canvas>`, with no form field for it to recognise or fill. That is
inherent in a remote view; the supported route for a stored password is to
copy it from the password manager and paste it into the view. The view
lives exactly as long as the handoff.
The person reaches it from another machine through the daemon's proxy,
`/api/v1/notifications/{id}/remote-view` and its `/ws`, behind the person's
UI credential (the desktop app's token or the signed-in WebUI's cookie),
with the daemon's own `Host` and `Origin` checks, for a handoff one of the
daemon's own browser helpers raised. The proxied page is served under CSP
`sandbox allow-scripts`, in an opaque origin, so no page ever runs script in
the daemon's origin; its socket presents a one-time ticket the page was
issued. The view's token stays between the daemon and the view
([Browser-Command § Who can answer](Browser-Command.md#handing-the-page-to-a-person)).

The same API exists on `ah desktop`; see
[Computer-Use.md](../Computer-Use/Computer-Use.md) § Human-attention
handoff.

### Electron Profile Model

Electron can create provider-login windows tied to explicit sessions:

- `BrowserWindow` accepts either a `session` object or a `partition` string in `webPreferences`.
  Electron documents `persist:` partitions as persistent sessions shared by windows using the same
  partition (<https://www.electronjs.org/docs/latest/api/browser-window>).
- `session.fromPartition()` returns a named Electron session, and `session.fromPath()` can create a
  session backed by an absolute storage path (<https://www.electronjs.org/docs/latest/api/session>).
- `<webview>` also supports a `partition` attribute, but it must be set before first navigation and
  webviews add renderer-sandbox and embedding risk
  (<https://www.electronjs.org/docs/latest/api/webview-tag>).

Agent Harbor should use dedicated provider-auth `BrowserWindow` instances rather than embedded
webviews as the primary onboarding and re-auth surface. The window can be hidden for already-valid
profiles and shown when the provider requires user action. For multiple alternative credentials,
each account/profile pair should map to a distinct Electron session partition or `session.fromPath`
root, so cookies and provider account state do not bleed across accounts.

### The `submitResearchBrief` result

`ah ask`, `POST /api/v1/ask` and `ah spec`'s review create their chats through
the Electron automation host's `submitResearchBrief` JSON-RPC method
(`electron-app/src/main/automation-rpc.ts`, `SubmitResearchBriefResponse`;
called by `query_chat_service`, `crates/ah-cli/src/cloud_coding.rs`). Its
result, when streaming is off, is:

| Field               | Meaning                                                                                                                     |
| ------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| `sessionId`         | The automation session that served the brief                                                                                |
| `content`           | The complete answer                                                                                                         |
| `model`             | The model that answered, when the service shows it                                                                          |
| `durationMs`        | How long the answer took                                                                                                    |
| `conversationId`    | The service's own conversation id, from the page URL after the submit; absent for a temporary chat or a service without one |
| `notices`           | Capabilities the request asked for that the account did not offer, and what was used instead                                |
| `providerAccountId` | The provider's account id of the signed-in session                                                                          |
| `accountEmail`      | The account's email, when the provider reports one (a label only)                                                           |
| `accountIdCheck`    | Present only when `providerAccountId` is absent: the check that failed                                                      |

- **How the host obtains `providerAccountId`.** When it opens the session for
  the brief, before it submits, the host establishes the id by the
  provider's rule of
  [Chat-History-Sync-State.md §4.1.2](../Chat-History-Sync-State.md#412-account-ids-per-provider),
  from the same request or page data and with the same validation as for the
  backfill's reads (§4.1.1). It is the id the backfill keys the account by,
  so the chat and a later backfill of it name the same account.
- **Without it the chat is not recorded.** When the session gives no id, or
  the id fails its validation, the host still returns the answer: the result
  has no `providerAccountId`, and `accountIdCheck` names the failed check as
  the `-32007` error's `data.check` does for the backfill. The caller does
  not record the chat in the chat-session store and does not send it to the
  hub; there is no fallback to an email or a profile name
  ([Hub-Synced-Session-Search.md → "Browser-automation chats are indexed when they are created"](../Hub-Synced-Session-Search.md#browser-automation-chats-are-indexed-when-they-are-created)).
  _Approved 2026-12-08 by session-search-mgr (design; fsa-mgr may object)._
