<!-- cspell:words LSUI HLTH PLCS tccutil hyprctl focuswindow WINDOWID fevil fadmin ccount guiassert -->

# Handling `agent-harbor://` URL Scheme

Desired behavior and UX contract for a cross‑platform custom URL handler that launches a small utility (the **AH URL Handler**) to route `agent-harbor://...` links into the local **AH WebUI** and task database.

> Target OSes: **Windows**, **macOS**, **Linux**

---

# Installing the custom URL Handler

Below are minimal, production‑safe ways to register a URL scheme named `agent-harbor` that invokes a small utility executable (the **AH URL Handler**). The handler’s job is only to parse, validate, and forward—keep it tiny and updateable.

## Windows

### Option A — Classic (unpackaged) apps via Registry (per‑user)

Create these keys (per‑user is recommended so no admin rights are needed):

```reg
Windows Registry Editor Version 5.00

[HKEY_CURRENT_USER\Software\Classes\agent-harbor]
@="URL:Agent Harbor Protocol"
"URL Protocol"=""
"DefaultIcon"="\"C:\\Program Files\\AH\\agent-harbor-url-handler.exe\",1"

[HKEY_CURRENT_USER\Software\Classes\agent-harbor\shell]

[HKEY_CURRENT_USER\Software\Classes\agent-harbor\shell\open]

[HKEY_CURRENT_USER\Software\Classes\agent-harbor\shell\open\command]
@="\"C:\\Program Files\\AH\\agent-harbor-url-handler.exe\" \"%1\""
```

**Notes**

- Use `"%1"` so the full URL is passed to the handler.
- `HKEY_LOCAL_MACHINE\Software\Classes` (system‑wide) also works but requires elevation; prefer HKCU for installers that avoid UAC prompts.
- To open a URL in the default browser from your handler, call `ShellExecuteW(NULL, L"open", L"https://…", NULL, NULL, SW_SHOWNORMAL);`.

### Option B — MSIX/Packaged apps

Declare a **Protocol** extension in the package manifest and handle **URI activation**. This is the recommended path for MSIX‑packaged apps.

## macOS

### Registering the scheme in the app’s Info.plist

Add **CFBundleURLTypes** to the bundle that will receive the URL (see the helper‑bundle pattern below):

```xml
<key>CFBundleURLTypes</key>
<array>
  <dict>
    <key>CFBundleURLName</key>
    <string>agent-harbor</string>
    <key>CFBundleURLSchemes</key>
    <array>
      <string>agent-harbor</string>
    </array>
  </dict>
</array>
```

Implement `application(_:open:)` (AppKit) or equivalent to receive the URL and forward it to the AH URL Handler logic.

#### Helper‑bundle pattern (optional with Electron)

For an **Electron‑based GUI**, you can either:

- **Register the main Electron app** as the protocol handler, or
- Embed a tiny **native helper .app** inside your Electron bundle (e.g., `MyApp.app/Contents/Resources/AgentHarborUrlHandler.app`) and register the helper as the handler. The helper parses/validates the URL and forwards it to the running Electron app over IPC (XPC/local socket) or launches the app if needed.

If you use the main Electron app:

- Register with `app.setAsDefaultProtocolClient('agent-harbor')` in the **main process**.
- Handle **macOS** deep links via `app.on('open-url', (event, url) => { ... })`.
- Handle **Windows/Linux** deep links via a **single‑instance** lock and the `'second-instance'` event; the deep link will arrive in `commandLine` (Windows/Linux) when a second instance is triggered.
- On first run, ensure the bundle is known to Launch Services (e.g., `LSRegisterURL`) so the scheme resolves reliably.

**Cross‑platform main‑process skeleton:**

```js
// main.js
const { app, BrowserWindow } = require('electron');

// Register as default protocol client (packaged apps)
if (process.defaultApp) {
  // Dev mode on Windows requires exe + args
  const path = require('node:path');
  if (process.argv.length >= 2) {
    app.setAsDefaultProtocolClient('agent-harbor', process.execPath, [
      path.resolve(process.argv[1]),
    ]);
  }
} else {
  app.setAsDefaultProtocolClient('agent-harbor');
}

// Keep a single instance to funnel deep links into one process
const gotLock = app.requestSingleInstanceLock();
if (!gotLock) app.quit();

let mainWindow;
function handleDeepLink(url) {
  // Validate/normalize the URL, then ensure WebUI → open route
}

app.on('second-instance', (event, argv) => {
  const urlArg = argv.find(a => a.startsWith('agent-harbor://'));
  if (urlArg) handleDeepLink(urlArg);
  if (mainWindow) {
    if (mainWindow.isMinimized()) mainWindow.restore();
    mainWindow.focus();
  }
});

// macOS specific deep link event
app.on('open-url', (event, url) => {
  event.preventDefault();
  handleDeepLink(url);
});

app.whenReady().then(() => {
  mainWindow = new BrowserWindow({});
  // load your UI...
});
```

## Linux (FreeDesktop environments)

Create a `.desktop` file that declares support for the `x-scheme-handler/agent-harbor` MIME type and point it at your handler executable:

```ini
# ~/.local/share/applications/ah-url-handler.desktop
[Desktop Entry]
Name=AH URL Handler
Exec=/usr/local/bin/agent-harbor-url-handler %u
Terminal=false
Type=Application
MimeType=x-scheme-handler/agent-harbor;
```

Register it as the default handler and update caches:

```bash
xdg-mime default ah-url-handler.desktop x-scheme-handler/agent-harbor
update-desktop-database ~/.local/share/applications || true
# Inspect current handler
gio mime x-scheme-handler/agent-harbor
```

To open a URL in the default browser from your handler, execute `xdg-open "http://127.0.0.1:8787/tasks/1234"`.

> **Browser prompts:** Some browsers display an “External Protocol Request” confirmation when invoking native handlers. That UX is browser‑controlled and expected; don’t try to bypass it.

---

# Handling task URLs

The `agent-harbor://` scheme transports task intents into the local AH system. The **AH URL Handler** performs four jobs: **validate → normalize → ensure WebUI → open**. This document specifies the required behavior; implementation plans and status tracking live in the sibling [Handling AH URL Scheme.status.md](../milestones/Handling-AH-URL-Scheme.status.md) file.

## URL shapes (required)

- `agent-harbor://task/<id>` → Open task result page for ID (a coding-task id,
  or a chat-history session id `<provider>:<profile>:<thread>`, which the same
  WebUI page serves; see "URL Forms and Validation")
- `agent-harbor://task/<id>?tui=1` → Also launch the TUI follow view
- `agent-harbor://task/<id>?ide=<editor>` (☐ proposed) → Open the session's
  workspace in the user's editor instead of the task page; see
  [Opening the session's workspace in an editor](#opening-the-sessions-workspace-in-an-editor-statusproposed)
- `agent-harbor://task/<id>?feedback=<feedback_id>` → Open the task page with that
  feedback request open (`/tasks/<id>?feedback=<feedback_id>`, the route a
  feedback delivery link names); the Tier-1 tray opens its feedback
  announcements this way
- `agent-harbor://shared/<session_id>?st=<token>[&host=<origin>]` → Open the
  **scoped shared-session viewer** — the same view the web permalink
  `<origin>/s/<session_id>?st=<token>` resolves to
  ([Session Sharing](Session-Sharing.md)). This is the deep-link form of a
  **session** share (the live run and its conversation), distinct from the
  `agent-harbor://fs/branch/<id>` **code / branch** share
  ([AgentHarborFS Cross-Machine Branch Sharing](AgentHarborFS/Cross-Machine-Branch-Sharing.md))
  which materializes filesystem state. The optional **`host=<origin>`** parameter
  names the server origin to reach the share at when it is not the local WebUI —
  it makes the link resolvable **cross-machine** (a link minted on one host can be
  opened on another). When `host=` is omitted the origin defaults to the local
  WebUI, as before. The `shared/` action maps to **`ah session join`** — opening
  the terminal joiner against the resolved origin (read-only for a `view` grant,
  the approval-queue composer for `suggest`, attributed steering for `drive`; see
  [Session Sharing §"CLI/TUI — ah session join"](Session-Sharing.md#clitui--ah-session-join))
  — not only a browser open; `ah open agent-harbor://shared/…` routes here.
  When the token resolves to a `drive` grant, a link from this handler (or
  from `ah open`) does not join at once: the joiner first shows a
  confirmation in Agent Harbor's own UI that names the session and the
  grant, and joins only when the user confirms it; cancelling joins nothing
  ([Intents.md § Joining a shared session to drive it](Intents.md#joining-a-shared-session-to-drive-it),
  decided by the operator on 2026-11-25, ☐ not implemented yet). A `view` or
  `suggest` link joins as before.
- `agent-harbor://account-limits` → Open the account limits dashboard
  (`/portal/account-limits`, [Account Limits Dashboard](Account-Limits-Dashboard.md)
  § Electron app). It takes no path, query or fragment; the Tier-1 tray's "Account limits" entry
  opens the app this way. Delivered as in
  [Delivery in the Electron app (AL46)](#delivery-in-the-electron-app-al46).
- `agent-harbor://create?spec=…` → (optional) Create & queue task from a spec payload, subject to the confirmation policy below.
- `agent-harbor://portal/<page>` and the `surface=app|tui` parameter (☐ proposed) → see
  [Portal pages and target surfaces](#portal-pages-and-target-surfaces-statusproposed).

All URLs should be purely declarative; don’t embed secrets. Reject unknown hosts/components.

[Intents.md](Intents.md) (approved by the operator on 2026-11-25; ☐ not
implemented yet) specifies the layer above these forms: every
`agent-harbor://` intent carries its origin (an Agent Harbor surface, an
Extension, or this URL handler). From this handler only today's open-a-page
forms run unconfirmed, and opening a session popup does too while
`intents.from-links.session-popup` is `open`, its default. Any other form asks
in Agent Harbor's own UI first, and so does a `shared/` link whose grant
resolves to `drive` (below).

> **Session-share tokens.** The `st` capability token in a shared-session link is
> an opaque, revocable handle the server resolves; it is not a secret credential
> and never authorizes more than the grant's scope (view/suggest/drive) — drive is
> never anonymous. The handler passes it through to the viewer route unchanged.

### Delivery in the Electron app (AL46)

✓ Implemented for the Electron app
([Account-Limits-Dashboard AL46](../milestones/2026-11-04-Account-Limits-Dashboard-Hub-and-Later.milestones.org)).
This is the app side of the forms above, for every target the app accepts;
it adds no form. The proposed design below (`portal/<page>`, `surface`, the
TUI) is not part of it and builds on it.

- **How a link arrives.** On Windows and Linux, as a command-line argument:
  of the app's launch when it is not running, or of a second instance, which
  quits and hands its argv to the running app (`second-instance`). The link
  is the first argument that starts with `agent-harbor://` (scheme matched
  without regard to case). On macOS, as `open-url`, also before the app is
  ready when the link launched it.
- **Running app.** The main window is restored, shown and focused, and the
  route is loaded on the origin of the WebUI the app itself loaded (the
  `ah webui` subprocess, or `WEBUI_URL` in development), never on an origin
  from the link or from the page the window shows. With no window (macOS,
  after the last one closed) a window is created first.
- **App not running.** The route waits: before the app is ready, until the
  window exists, and until the window's first WebUI page has loaded; it is
  loaded then. The first page load never replaces it. When several links
  arrive while waiting, the newest wins.
- **Unknown or malformed links** (an unknown host, a refused path, query or
  fragment, a port, credentials, a malformed id) open nothing and are logged;
  the window comes forward on the view it shows (a launch shows the tasks
  view), as before. Telling the user why is AUL-AREQ1's (proposed).
- **Validation.** The host is matched against the fixed set of forms; the
  route is built only from validated parts (`account-limits` maps to a
  constant). As a second line, only a route that is one absolute path is
  loaded: not `//…`, no backslash, whitespace or control character, and no
  `.` or `..` path segment, plain or percent-encoded (`%2e`), which the
  browser would resolve to another page.

## The URL handler and `ah open` (operator decisions of 2026-12-04)

Decided by the operator on 2026-12-04 for milestone M9i of
`milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`; the four
requirements below are authoritative. `ah open <url>` and `ah-url-handler`
decide a link with origin `os` ([Intents.md § Origins](Intents.md#origins), D1)
through the one resolver (`ah-intents`) and hand it on as
[Intents.md § Where the layer runs](Intents.md#where-the-layer-runs) says.
`ah-url-handler` is a small Rust binary: it finds the `ah` beside itself, else
on `PATH`, runs `ah open <url>` as an argument vector (never a shell line),
reads the one JSON line `ah open` prints, writes the action to
`${cacheDir}/agent-harbor/logs/url-handler.log` (no token, no query value
beyond the validated ids) and shows an OS notification when the link opened
nothing. Links to `create?spec=` and `input-command/prepare` are refused by
both, with a notification (their confirmations target the app).

### AUL-AREQ4: With no viewer and no app, a link opens in a running WebUI, or says how to start one

Decided by the operator on 2026-12-04 ("Use the app if it's installed;
otherwise the WebUI route in the browser if a WebUI is running; otherwise a
notification naming ah tui and ah webui. Don't start a WebUI."). A link for the
app (a `task/` or `portal/` link whose surface is the app; a `shared/` link
goes to the terminal joiner, § URL shapes), and a session
popup or account switch link whose session no viewer shows, is handed to the
desktop app when it is installed (its second-instance argument path,
§ Delivery in the Electron app). Without the app, `ah open` opens the route in
the default browser when the user's daemon, which serves the WebUI, is
already running (found from its PID file and a live process; the route is the
one the app would load, `/tasks/<id>?panel=…` for a popup). With neither, it
shows a notification naming `ah tui` and `ah webui`, and opens nothing. It
never starts a daemon or a WebUI for a link; this replaces step 2 of
[Discovery and Startup Strategy](#discovery-and-startup-strategy) for
`ah open` and `ah-url-handler`. Observed: on a host without the app and with no
daemon, `agent-harbor://session/<id>/popup/cost` shows the notification and
starts no process; with a daemon running, the browser opens
`/tasks/<id>?panel=cost` on its origin. Why: a link from an arbitrary page
must not start servers, and the user still learns where the link would open.

### AUL-AREQ5: A confirmation with no surface to show it in asks on `ah open`'s terminal, or refuses

Decided by the operator on 2026-12-04 ("ah open asks on its own tty;
ah-url-handler, which has no tty, refuses with a notification"). A popup link
that asks (`intents.from-links.session-popup = "ask"`) is confirmed in the
session viewer that will open it ([Intents.md § Deciding](Intents.md#deciding)),
and with no viewer in the app. With no viewer and no app, `ah open` asks on its
own terminal when its standard input and error are a terminal, with the rules
of a confirmation from `os` (Cancel the default, the 500 ms arming, the 60 s
timeout), and opens the route of AUL-AREQ4 only when it is confirmed; with no
terminal (`ah-url-handler` runs it with none) it opens nothing and the handler
shows a notification saying the link needs a confirmation that could not be
shown. Observed: the same link with `ask` and no viewer prompts in a terminal
and opens nothing on `n`, a timeout, or `Enter`; from `xdg-open` it shows the
notification and opens nothing. Why: the confirmation must be Agent Harbor's
own, never skipped because there is nowhere to show it.

### AUL-AREQ6: `ah-url-handler register` registers the scheme for the user, without elevation, on each OS

Decided by the operator on 2026-12-04 (Linux: "'ah-url-handler register |
unregister | status', per user, no elevation, refusing to replace
agent-harbor.desktop without --force"; macOS and Windows: "NOT deferred. Build
the macOS (helper bundle CFBundleURLTypes) and Windows (HKCU
Software\Classes\agent-harbor) registrations in M9i too, and verify each on its
platform"). `ah-url-handler register` makes the handler the user's handler of
`agent-harbor://`, `unregister` removes what `register` made (and nothing
else), and `status` prints which application handles the scheme now and
whether it is this handler. None needs administrator rights.

- **Linux.** `register` writes `~/.local/share/applications/ah-url-handler.desktop`
  (`Exec=<absolute path of ah-url-handler> %u`, `MimeType=x-scheme-handler/agent-harbor;`,
  `NoDisplay=true`), runs `update-desktop-database` on that directory when it
  exists, and `xdg-mime default ah-url-handler.desktop x-scheme-handler/agent-harbor`.
- **macOS.** `register` writes the helper bundle
  `~/Applications/AH URL Handler.app` whose `Info.plist` declares the scheme in
  `CFBundleURLTypes` (`LSUIElement` set, so it shows no Dock icon) and whose
  executable is the handler, registers it with Launch Services and makes it the
  default handler of the scheme. macOS delivers the link to the bundle as an
  Apple event (`kAEGetURL`), not as an argument; the handler run as the
  bundle's executable receives it and runs `ah open` as on the other systems.
- **Windows.** `register` writes `HKCU\Software\Classes\agent-harbor`
  (`(Default)` `URL:Agent Harbor`, `URL Protocol` empty, `DefaultIcon`, and
  `shell\open\command` `"<path of ah-url-handler.exe>" "%1"`).
- **The desktop app's registration.** When the scheme's handler is the desktop
  app (`agent-harbor.desktop`, its bundle, or a command naming
  `agent-harbor-gui`), `register` refuses and says so unless given `--force`:
  the app is the handler when installed (§ OS Integrations).

Observed, on each OS: after `register`, clicking an `agent-harbor://` link in a
browser or another application delivers it to a running viewer or dashboard
(the M9i end-to-end checks; on macOS and Windows run on the platform itself);
`status` names the handler; `unregister` leaves the scheme to the handler it had
before, or to none; `register` over the app's registration refuses without
`--force`. Why: the TUI-only install has no other way to receive links, and a
user without administrator rights must be able to set it up.

## Portal pages and target surfaces `[status:proposed]`

Stated by the operator on 2026-11-02 and captured here as proposed; it becomes
authoritative only when the developer confirms it
([Spec-Driven-Development](../ah-lib/guides/Spec-Driven-Development.md#authoritative-requirements-vs-design)).
Nothing in this section is implemented unless marked ✓. Decisions awaiting the
operator are in [Open design choices](#open-design-choices-for-links-proposed).

### AUL-AREQ1: Any portal page can be opened by a link, and only portal pages

☐ Proposed. `agent-harbor://portal/<page>` opens that page of the portal in the
Electron app. Observed: `agent-harbor://portal/account-limits` shows the account
limits dashboard (signing in first when needed, and returning to it); a link
naming a page that is not on the allow-list, or carrying a path, a URL, an
absolute route, a host or a scheme in place of a page name, opens nothing and the
user is told why; no link can make the app load a page from outside its own
WebUI. Why: the operator asked for a deep link to the account limits page and a
generic way to reach the other portal pages, without an open redirect.

### AUL-AREQ2: A link names the surface it opens in, and a TUI link brings the dashboard forward

☐ Proposed. A link may say whether it opens in the Electron app or in the TUI
dashboard. For the TUI, the link is delivered to the designated primary
dashboard and the operating-system window that hosts it is brought to the front.
Observed: with a dashboard running in a terminal window behind other windows,
`agent-harbor://task/<id>?surface=tui` raises that terminal window (the right one,
among several) and shows the task in the dashboard; with no dashboard it says
there is none and how to start one; when the window cannot be raised, the link
is still delivered and the user is told that the window could not be brought
forward and why. Why: the operator wants a link to land where the user works,
not always in a browser or the app.

### Current behavior (investigated 2026-11-02)

| #   | Fact                                                                                                                                                                                                                                                                                                                                  | Where                                                                                                                   |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| U1  | `agent-harbor://account-limits` **already exists**: spec, parser and a tray entry. It takes no path, query or fragment (refused otherwise) and opens `/portal/account-limits`. The request for "a link to account limits" is therefore met for that page; what is missing is the generic form.                                        | this file ("URL shapes"); `electron-app/src/main/protocol-handler.ts:265-276`; `electron-app/src/main/index.ts:690-702` |
| U2  | The parser switches on the URL host (`task`, `shared`, `account-limits`; `create` refused as unsupported; anything else "Unknown URL command"), rejects ports and credentials, and builds the route only from validated parts (`/tasks/${encodeURIComponent(id)}`, a constant for account limits).                                    | `protocol-handler.ts:216-285`, `:425-455`                                                                               |
| U3  | The Electron main process navigates to `baseUrl + route` (its own WebUI origin) only; there is no code path that loads a link-supplied URL.                                                                                                                                                                                           | `electron-app/src/main/index.ts:680-686`, `:741-775`                                                                    |
| U4  | There is no surface concept: every link opens the app (or the browser). `task/<id>?tui=1` is "also launch a TUI follow view", documented as not yet implemented in the handler.                                                                                                                                                       | `protocol-handler.ts:334-336`; `index.ts:753-756`                                                                       |
| U5  | The TUI control socket and `tui-sessions.json` index of "TUI Window Reuse" are specified here only; no code writes or reads them. Dashboards connect to the daemon, and several may run at once.                                                                                                                                      | "TUI Window Reuse" below; `TUI-PRD.md:33-36`; searched `crates/` for `tui-sessions`, `tui.sock`: none                   |
| U6  | `ah desktop windows` lists `{app, title, document, focused, bounds}` per top-level window. It is implemented natively for macOS only (other platforms refuse with a pointer to `desktop find`), needs the Accessibility grant, has **no pid and no window id**, and cannot focus. The GuiAssert variant adds nothing about processes. | `crates/ah-cli/src/use_cmd/desktop/windows.rs:33-50,98-110`; `macos_substrate.rs:1005-1028`; `substrate.rs:995-1024`    |
| U7  | `ah desktop detect-windows` finds window rectangles (and, with `--ocr`, title text) in an image or the redacted display. It carries no process identity and needs Screen Recording for the live display.                                                                                                                              | `specs/CLI/desktop.md` § detect-changes / detect-windows                                                                |
| U8  | Raising a window exists as an accessibility action (`AXRaise`, normalised `raise`) on an element, and `focus` sets element focus; there is no "raise the window of pid N" verb.                                                                                                                                                       | `macos_substrate.rs:449,551,566`; `use_cmd/desktop/actions.rs:52-64`                                                    |

### Syntax

```text
agent-harbor://<target>[/<rest>][?<params>]          # unchanged forms
agent-harbor://portal/<page>[?surface=app]           # new: a portal page
agent-harbor://<target>[...]?surface=app|tui         # new: the surface
```

- **`surface` is a query parameter** (decision L1). It is additive: every
  existing form (`task/<id>`, `shared/<id>`, `account-limits`, `create`,
  `fs/…`) is valid without it and means what it means today; the host stays the
  _command_ (the thing to show) and the parameter says _where_. A path segment
  (`agent-harbor://tui/task/<id>`) would turn the host into the surface and break
  every existing parser and link; a separate scheme would split registration.
- **Default.** Without `surface`, the surface is `app` (today's behavior), unless
  the user's config sets `url-handler.default-surface = "tui"` (decision L2). A
  `surface` other than `app` or `tui` is refused as malformed.
- `task/<id>?tui=1` keeps its meaning (open the task in the app **and** start a
  follow view); `surface=tui` is the other thing: the TUI is the target and the
  app is not opened. Both together are refused as contradictory.
- **Portal pages.** `agent-harbor://portal/<page>`. `<page>` is a slug matching
  `^[a-z][a-z0-9-]{0,63}$`, percent-decoded exactly once (malformed escapes
  refused), at most one trailing `/`, then looked up **by exact match** in the
  allow-list below. The route comes from the table, never from the link: no part
  of the link is concatenated into a route, a host or a URL. No query (other than
  `surface`), no fragment, no further path segments, no port or credentials.
  `agent-harbor://account-limits` remains valid forever as the alias of
  `portal/account-limits` (decision L3; the tray and the notifications use it).

### Allow-list per surface

| Target                                  | App (Electron / WebUI)                                                                              | TUI dashboard                                                                                            |
| --------------------------------------- | --------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| `task/<id>`, `task/<id>?feedback=<fid>` | `/tasks/<id>[?feedback=…]`                                                                          | the task's follow view ("TUI Window Reuse"); feedback opens the request in the dashboard                 |
| `shared/<id>?st=…`                      | `/shared/<id>`                                                                                      | `ah session join` in the dashboard's terminal                                                            |
| `portal/account-limits` (and the alias) | `/portal/account-limits` ([AL21](../milestones/2026-10-21-Account-Limits-Dashboard.milestones.org)) | the limits page ([AL43](../milestones/2026-11-04-Account-Limits-Dashboard-Hub-and-Later.milestones.org)) |
| `portal/<other>`                        | only pages added to the table, each with a test and a route                                         | only pages the TUI has; a page is added per surface                                                      |
| `fs/…` (fs, branch and code shares)     | unchanged (the existing route)                                                                      | not offered: falls back to the app (decision L4)                                                         |
| `create?spec=…`                         | confirmation dialog (unchanged)                                                                     | not offered: refused                                                                                     |

The table is data in one source (`PORTAL_PAGES` in `protocol-handler.ts`,
mirrored by the Rust handler used by `ah open`), and the test suite reads the
same table. A new page is a spec change plus one row plus its tests. Every route
in the table starts with `/portal/`.

**A target the chosen surface cannot show** is never opened some other way:
the handler falls back to the other surface **only when** the target exists there
(decision L4: the recommended default is to fall back, with a notification,
"That page is only in the app; opened there"); a target that exists on neither is refused with a
message naming the supported pages. Nothing in either case opens an arbitrary
URL, an external browser tab or a file.

### Open redirect and the door gate

- The only places a link's text reaches are the allow-list lookup and, for ids,
  `encodeURIComponent`. The navigation base is the app's own WebUI origin (U3),
  never a value from the link. The Rust/browser fallback uses `${webuiBase}${route}`
  with the base from configuration, not from the link.
- Refused (each with a test): `portal/https:%2f%2fevil.example`,
  `portal//evil.example`, `portal/..%2f..%2fadmin`, `portal/account-limits%2f..`,
  `portal/account-limits/extra`, `portal/account-limits?next=https://evil.example`,
  `portal/account-limits#frag`, `portal/ACCOUNT-LIMITS`, `portal/account-limits%00`,
  `portal/account‐limits` (a Unicode hyphen), `portal/%61ccount-limits%25`,
  a page name over 64 characters, `//portal/x`, backslashes, whitespace and control
  characters, a port, userinfo, `surface=file`, repeated `surface`.
- **The door gate applies unchanged.** The app navigates to `/portal/<page>`; a
  session without a credential is stopped at the door and sent to sign-in
  ([PLCS-AREQ1](Platform-Login-and-Credential-Sync.md#plcs-areq1-an-unauthenticated-webui-session-sees-no-internal-page))
  with a safe `return_to` of that route, so the link carries no credential and
  bypasses nothing; the handler must not render any placeholder for the page
  itself. After sign-in the user lands on the page. The TUI equivalent: the
  dashboard shows internal data only over its own authenticated daemon
  connection; the link carries no credential.

### The primary dashboard `(proposed)`

Several dashboards may run (`TUI-PRD.md:33`), so a `surface=tui` link needs one
target. Exactly one live dashboard per user is **primary**.

- **Registry.** Each `ah tui` dashboard registers with the user's daemon
  (the daemon is already its event source) and keeps a lease: `{ id, pid,
processStartTime, uid, startedAt, tty, sessionKind (local-gui | remote),
multiplexer (tmux socket, session, window, pane | none), terminalHints
(TERM_PROGRAM, WINDOWID, KITTY_WINDOW_ID, WEZTERM_PANE, WT_SESSION,
ITERM_SESSION_ID), titleBeacon, primary }`. The daemon keeps it in memory
  (rebuilt from re-registration after a daemon restart; nothing persisted, so
  nothing stale survives a reboot). It holds no secret.
- **What the daemon decides, not the client.** The daemon chooses the
  dashboard's `id` (16 random bytes, hex) and returns it with the title beacon
  `ah:<id>`; it takes `pid` and `uid` from the registering connection's kernel
  peer credentials and reads `processStartTime` from the process table itself
  (Linux: `starttime` of `/proc/<pid>/stat`; macOS: the BSD info start time). So
  a client registers only itself, and cannot take over another dashboard's
  entry by naming its id. A registration is **bound to the connection** that
  made it: only that connection renews it (every 3 s) or claims for it, and
  closing it removes the dashboard at once. The dashboard keeps that
  connection open for as long as it runs; the lease covers a dashboard whose
  connection is somehow left open after it stopped. On a platform where the
  daemon cannot read a process's start time (Windows until M9k adds its
  reader, the creation time `GetProcessTimes` gives for a handle opened with
  `PROCESS_QUERY_LIMITED_INFORMATION`)
  registration is refused with `process-unknown` rather than admitting a
  dashboard whose liveness cannot be checked.
- **Who is primary.** The earliest-registered live dashboard whose
  `sessionKind` is `local-gui` (a dashboard that has a window on this machine);
  if none is local, the earliest live one (its link is delivered but no window is
  focused). A dashboard may claim primary with `ah tui --primary` (an attested
  `ah` of the same user, over the control socket); the claim holds until that
  dashboard exits or another claims.
- **Liveness and staleness.** A registration is live while its lease was renewed
  within 10 s and `(pid, processStartTime)` still names the process (a recycled
  pid is a different process and is dropped). A dead primary is replaced at once
  by the next earliest live dashboard; with none, there is no primary.
- **No primary.** The link is not lost: the handler starts a dashboard if it can
  (`ah tui` in the user's preferred terminal, from config; headless hosts cannot)
  and delivers the link once it registers (wait at most 5 s); otherwise it tells
  the user "No dashboard is running; start one with `ah tui`" and, if the target
  exists in the app, offers to open it there.
- **Users and sessions.** The registry is per user (the daemon is per user); a
  link is only ever delivered to a dashboard of the user whose handler received
  it. Dashboards of another uid are not visible. A dashboard started over SSH
  registers with the daemon of the host it runs on; a link clicked on another
  machine cannot reach it, so it is not a candidate there (cross-machine delivery
  is out of scope).
- **Who may claim or register.** Only an attested Agent Harbor client of the same
  uid on the control socket (the attestation of
  `crates/ah-server/src/rpc/server.rs:575-640`). A sandboxed process registers
  only when its sandbox profile allows it
  ([Sandbox-Profiles.md SBP-AREQ7](Sandbox-Profiles.md#sbp-areq7-whether-a-sandboxed-process-may-use-agent-harbors-own-surfaces-is-a-permission-of-its-profile),
  operator 2026-12-09); the built-in profiles refuse it, so by default a
  sandboxed process cannot register a window for the handler to raise. The
  same rule decides whether a session viewer may register.

### Intent delivery to session viewers `(proposed)`

☐ Proposed design (2026-11-25), not a requirement; it is M9e of
`milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`. The intents
layer ([Intents.md](Intents.md)) decides a session popup or an account switch;
this is how a decided one reaches the session viewer that shows the session.

- **Registry.** Each session viewer (the live recorder's view, `ah session
view`, `ah session attach`, the `.ahr` replay viewer) registers with the
  user's daemon as a dashboard does ([The primary dashboard](#the-primary-dashboard-proposed)):
  `{ id, pid, processStartTime, uid, session, startedAt, tty, multiplexer,
terminalHints, titleBeacon }`. The daemon chooses the `id`, takes `pid` and
  `uid` from the connection's peer credentials and reads `processStartTime`
  itself; the registration is bound to its connection and renewed every 3 s,
  and it names the session the viewer shows now (a viewer that switches
  session updates it). Nothing is persisted.
- **Delivery.** The layer hands a decided intent for a session to the
  daemon, which delivers it on the registration connection of the live
  viewers of that session, the most recently focused first, and answers
  `delivered` or `no-viewer`. The viewer opens the named popup (`cost`,
  `context`, `account`, `version`), or for an account switch its account
  popup with Switch Account's confirmation and `to` preselected, and brings
  its window forward as a dashboard's is ([Finding and focusing the hosting window](#finding-and-focusing-the-hosting-window-proposed)).
- **No viewer.** With `no-viewer` the app opens the session's task page with
  the matching panel of the WebUI parity design (WPAR-AREQ1 to WPAR-AREQ4),
  through a new task-page parameter that names the panel
  (`/tasks/<id>?panel=cost|context|account|version`).
- **Confirmations from `os`.** A popup or account switch that asks
  ([Intents.md § Deciding](Intents.md#deciding)) shows its confirmation in
  the viewer that will run it or, with none, in the app; nothing is
  delivered before the confirmation is answered.

### Finding and focusing the hosting window `(proposed)`

Delivery comes first and never depends on focus: the daemon sends the dashboard
`OpenTarget{…}` (it navigates its view and, for tasks, selects the follow view);
focus is then a best effort whose outcome is reported.

**Delivery as implemented (M11).** The handler runs `ah tui open --task <id>`,
`--shared <id> --st <token> [--host <origin>]` or `--portal <page>` (an argument
vector, never a shell line), which sends the daemon an `open` operation on the
control socket; an attested, unsandboxed client of the user's uid only, as for
registration. The daemon checks the target against closed alphabets before any
dashboard sees it: ids are ASCII letters, digits, `.`, `_`, `-` and `:` (at most
128, starting with a letter or digit), a share token is the URL-safe base64/JWT
alphabet (at most 1024), a host is a bare `http(s)` origin, and a page must have
the `tui` flag in the page table. It then pushes the target to the primary
dashboard on that dashboard's registration connection and answers `delivered`
(naming the dashboard) or `no-primary`; a primary whose connection has gone is
deregistered and the next live dashboard is tried. No daemon running is
`no-primary` (the handler starts no daemon to learn that). A dashboard sixteen
targets behind is refused `busy`. The dashboard shows each target as follows:

- `task/<id>`: the task's card is selected and its window in the dashboard's
  multiplexer is brought forward (the dashboard's own "open task window",
  `tmux switch-client`/`select-pane`), which is the follow view; outside tmux
  the status bar says it cannot.
- `task/<id>?feedback=<fid>`: **not in the TUI yet** (the dashboard has no
  feedback view); the handler opens it in the app with the notice (decision
  L4).
- `shared/<id>?st=…`: a new tmux window runs `ah session join` with the link
  rebuilt from the validated fields; outside tmux the status bar says it cannot.
- `portal/account-limits`: the limits page (AL43). The page table now marks it
  `tui`.

The dashboard records, at registration, what it can learn cheaply about its
host: its process ancestry, its tty, the multiplexer pane (`TMUX`, `TMUX_PANE`)
and the terminal hints above, and sets a **title beacon** (`ah:<id>` placed in
the terminal title with the OSC 2 sequence; inside tmux through
`set-titles`/passthrough) so a window can be recognised by name even when
process data is ambiguous. A `HostWindowLocator` per operating system turns that
into a window and raises it:

| OS                   | Finding the hosting top-level window                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | Focus and what it needs                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| -------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| macOS                | Walk the dashboard's ancestry to the first GUI application (`NSRunningApplication` for the pid). Inside tmux the dashboard's ancestors end at the tmux server (reparented to launchd), so use the tmux **client**: `tmux list-clients -F '#{client_pid} #{client_tty} #{session_name}'`, pick the client attached to the dashboard's session/window, and walk _its_ ancestry to the terminal application. Then choose the window of that application whose title carries the beacon (the AX window list of `ah desktop windows --app`, U6). | Activate the application (no Accessibility needed, raises the app and its last window) (🚧 unverified: recent macOS releases may only bring an application forward on a user's request), then `AXRaise` the beacon window. The raise and the window list need the Accessibility grant, performed by the daemon under Agent Harbor's grant ([DMI-AREQ1](Computer-Use/Computer-Use.md#dmi-areq1-one-grant-to-agent-harbor-makes-ah-desktop-work-from-anywhere)); without it the app is activated and the user is told to run `ah health fix-accessibility`. |
| Windows              | Walk ancestry to `WindowsTerminal.exe`, `conhost.exe`/`OpenConsole.exe` or another terminal host; `GetConsoleWindow()` for a classic console; `EnumWindows` + `GetWindowThreadProcessId` for the host's top-level windows, choosing by the title beacon when the host has several windows or tabs.                                                                                                                                                                                                                                          | `SetForegroundWindow` is allowed because the handler was just started by a user's click (it then calls `AllowSetForegroundWindow`); if Windows refuses, `FlashWindowEx` and a notification. No elevation.                                                                                                                                                                                                                                                                                                                                                 |
| Linux, X11           | `$WINDOWID` when set; otherwise match `_NET_WM_PID` of the `_NET_CLIENT_LIST` windows to the ancestry (and the tmux client as on macOS), then the title beacon (`_NET_WM_NAME`).                                                                                                                                                                                                                                                                                                                                                            | `_NET_ACTIVE_WINDOW` client message (what `wmctrl -a` sends); no special permission; some window managers turn a cross-application request into "demands attention".                                                                                                                                                                                                                                                                                                                                                                                      |
| Linux, Wayland       | A client may not enumerate or raise other windows. Use the compositor or terminal where an interface exists: sway (`swaymsg -t get_tree` has a pid per container; `[pid=N] focus`), Hyprland (`hyprctl clients -j`, `focuswindow pid:N`), kitty (`kitty @ focus-window --match title:ah:<id>`), WezTerm (`wezterm cli activate-pane`); `xdg-activation-v1` with the token the handler received at launch (`XDG_ACTIVATION_TOKEN`) asks the compositor to focus the terminal's surface where the terminal supports it.                       | Compositor-specific and not available on GNOME or KDE for arbitrary windows: there the result is `unsupported` and the user is told ("Your desktop does not let applications raise other windows"). The link is still delivered.                                                                                                                                                                                                                                                                                                                          |
| Inside a multiplexer | Before the window step, select the dashboard's pane: `tmux select-window -t …` and `select-pane` (as in "TUI Window Reuse"), so the right pane is showing when the window comes forward.                                                                                                                                                                                                                                                                                                                                                    | tmux needs nothing from the OS.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| Over SSH (no window) | `sessionKind = remote`: there is no local window; nothing is searched.                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | None; the link is delivered if the dashboard is on this host's daemon, else reported as unreachable.                                                                                                                                                                                                                                                                                                                                                                                                                                                      |

**What exists and what does not** (U6-U8): `ah desktop windows` gives, on
macOS, the app/title/focus list the beacon match needs, but no pid or window id and
no raise; it does not exist on Linux or Windows. `ah desktop detect-windows` is a
pixel-level fallback (it can confirm that a window titled `ah:<id>` is visible on
screen and where) but has no process identity and needs Screen Recording; it is
used only to verify a raise, never to choose a window. The design therefore adds:
`pid` and a stable `windowId` to the window listing (a contract minor for the
GuiAssert substrate and a field of `WindowInfo`), and a `raise`/`activate` verb
on a window (`ah desktop focus-window <WINDOW_ID>`; today `focus` takes an
element path), routed through the daemon on macOS.

**Fail-soft.** The result is one of `focused`, `app-activated` (the right
window could not be chosen), `not-found`, `refused` (the OS declined),
`no-permission` (macOS Accessibility missing: names `ah health fix-accessibility`),
`unsupported` (Wayland without an interface), `skipped-rate-limited`. Whatever it
is, the link was delivered, and the handler posts one notification saying where it
went and, if the window did not come forward, why. It never retries a refused
raise and never raises the wrong window: with two candidate windows and no
beacon match it activates the application only.

### Security of surface links `(proposed)`

- A web page can fire `agent-harbor://` links repeatedly; the browser's own
  "open external application" prompt is the first gate (not bypassed). The handler
  adds: focus is attempted only for a link that arrives by OS activation; at most
  one raise per 10 s per user (later links are delivered and coalesced, result
  `skipped-rate-limited`), after three raises in 60 s the notification asks whether
  to keep raising and defaults to no; identical links within 2 s are dropped;
  no raise while the screen is locked or an application is full-screen on the same
  display unless the OS offers an attention request (dock bounce, taskbar flash).
- The `app` surface is unchanged: the app raises its own window for a link as it
  does today, and no link can make the app, the handler or the daemon raise any
  other application's window. Only `surface=tui` ever asks for a host-window
  raise, and only the dashboard window the registry designates.
- Links carry no secret; `st` tokens are as before. A TUI-bound link goes through
  the same validation, allow-list and confirmation rules as every other link
  (`create` is refused for the TUI; confirmation for `create` is unchanged for the
  app).
- The handler asks the daemon to focus; it does not run shell commands built from
  link text. Window selectors come from the registry, never from the link.

### Test strategy for links `(proposed)`

Hermetic; no browser, display or Mac.

- **Parsing, allow-list and refusals:** table-driven tests in
  `electron-app/src/main/__tests__/protocol-handler.test.ts` (and the Rust
  mirror) over every form, every refusal in the list above, the alias
  `account-limits`, `surface` handling, default surface, contradictory
  `tui=1`+`surface=tui`, and a property test that no accepted link yields a route
  that is not exactly a table value or `/tasks/…` or `/shared/…`. A test that
  every `PORTAL_PAGES` route starts with `/portal/` and has a TUI or app entry.
- **Door gate:** a Playwright test against the mock server with a gate that returns
  `303` to sign-in: the link ends at sign-in with a safe `return_to`, no portal
  markup before it (shares the fixture of the M18 gate tests).
- **Primary selection** (pure function over a registry table, with a fake clock):
  earliest local-gui live; remote-only; promotion on exit; lease expiry; pid reuse
  dropped; explicit claim and release; two uids isolated; claim by a sandboxed or
  unattested peer refused.
- **Window location** behind a `HostWindowLocator` trait with a fixture of
  windows (`pid, ppid, app, windowId, title, focused, bounds`), process-tree
  fixtures and recorded `tmux list-clients` outputs: terminal app found from a
  plain shell, from tmux, from nested tmux, from SSH (none), duplicate windows
  (beacon decides; no beacon means app-only), per-OS table outputs (swaymsg and
  hyprctl JSON), refused and unsupported results, rate limiting with a fake
  clock. Mocks are justified in each test header: a real window manager, display
  and permission cannot be produced in CI; the registry, the selection, the
  fail-soft reporting and the throttling are real.
- **NEEDS-LIVE:** real raises on macOS (Terminal, iTerm2, Ghostty, tmux inside
  each, with and without the Agent Harbor Accessibility grant), Windows
  Terminal and conhost, X11 (xterm, gnome-terminal), sway and Hyprland, GNOME
  Wayland (expected `unsupported`), SSH-only host.

### Open design choices for links `(proposed)`

| #   | Choice                           | Recommended default                                                                                       |
| --- | -------------------------------- | --------------------------------------------------------------------------------------------------------- |
| L1  | How the surface is spelled       | Query parameter `surface=app\|tui`.                                                                       |
| L2  | Default surface when omitted     | `app`; configurable by `url-handler.default-surface`.                                                     |
| L3  | The old `account-limits` link    | Kept as an alias of `portal/account-limits` indefinitely.                                                 |
| L4  | A target the surface cannot show | Fall back to the other surface with a notification when it exists there; otherwise refuse with a message. |
| L5  | Who is primary                   | Earliest live dashboard with a local window; `ah tui --primary` claims.                                   |
| L6  | Where the registry lives         | The user's daemon, in memory, lease-based.                                                                |
| L7  | Window choice when unsure        | Activate the application only; never raise a guessed window.                                              |

## Opening the session's workspace in an editor `[status:proposed]`

Reported by the operator on 2026-11-06: the "Open IDE" button of the hub's
WebUI, clicked in a browser, opened the Agent Harbor app on the task page.
Captured here as proposed; it becomes authoritative when the developer
confirms it. Implemented as proposed in the Electron app and the WebUI
(2026-11-06, `electron-app/src/main/open-in-editor.ts`), pending that
confirmation and a live check on the operator's Mac.

[REST-Service/API.md](REST-Service/API.md) § "IDE launch is not a REST
concern" gives the button to this scheme, and the user preference
`open_ide_preference` (`vscode`, `cursor`, `windsurf`) names the editor; this
section says what the link means and what the app does with it, which no spec
said before. Investigated 2026-11-06:

| #   | Fact                                                                                                                                                                                                                                                                                                                               | Where                                                                              |
| --- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------- |
| E1  | The WebUI's button emits `agent-harbor://task/<id>?ide=<editor>&session=…&workspace=<path>&host=<host>&container=…&devcontainerWorkspace=…`. Without a stored preference it sends `ide=vscode`.                                                                                                                                    | `webui/shared/src/viewmodel/open-ide-vm.ts` `buildOpenIdeTaskUrl`                  |
| E2  | The app ignores every parameter but `tui`, `feedback` and `surface`, so the link opens the task page: what the operator saw.                                                                                                                                                                                                       | `electron-app/src/main/protocol-handler.ts` `parseTaskUrl`                         |
| E3  | A session the daemon relays from a connected server carries the server's name in the label `agentHarbor.server`. Its `workspace.host` names the machine that ran it when that machine registered it (`nixos-ci-bare-004`); such machines withhold the workspace path from the hub (`withheld: ["workspace", …]`, `mountPath: ""`). | `crates/ah-rest-server/src/handlers/fleet_sessions.rs`; observed on m1, 2026-11-06 |
| E4  | Nothing maps a connected server or an executor to an SSH destination: the server catalog holds a URL only.                                                                                                                                                                                                                         | `crates/ah-config-types/src/server.rs` `ServerEntry`                               |
| E5  | No code launches an editor on a workspace.                                                                                                                                                                                                                                                                                         | searched `crates/`, `electron-app/`                                                |

### AUL-AREQ3: "Open IDE" opens the session's workspace in the user's editor

☐ Proposed. In the Electron app, a task link that carries `ide` opens the
session's workspace in an editor and does not change the app's window.
Observed: for a session on this machine, the chosen editor opens its workspace
folder; for a session that ran on another machine, the editor opens a
Remote-SSH window on that machine, on the workspace folder when its path is
known; the user who never chose an editor is asked once, and the choice is
remembered and used from then on; when the editor cannot be opened, the user is
told why. Why: the operator expected the editor, not the app's task page.

### The link

```text
agent-harbor://task/<id>?ide=vscode|cursor|windsurf|ask[&session=<session_id>]
```

- **`ide` makes a task link an editor request.** Without it the link means
  what it meant before (the task page). With it, `feedback` and `tui` are
  ignored: the window does not change. `ask` means "the user's editor, asking
  for it if none is set"; WebUIs send `ask` when no preference is stored
  instead of assuming VS Code. Another value is refused.
- **The session** is `session` when it is a valid id, else `<id>`.
- **The link names no host and no folder.** The `workspace`, `host`,
  `container` and `devcontainerWorkspace` that earlier WebUIs send are accepted
  and ignored. The app reads the session from its own daemon
  (`GET /api/v1/sessions/<id>` on the origin of the WebUI it loaded) and takes
  the machine and the folder from there: a link can come from any web page, and
  one that chose the host and the folder could open the user's editor, with the
  user's SSH keys, on a machine and a path of the link's choosing.

### Which editor

1. The editor the link names, when it names one: the user picked it in the
   button's menu.
2. Otherwise the daemon's `open_ide_preference`
   (`GET /api/v1/user/preferences`).
3. Otherwise the app asks: a dialog lists the editors installed on this
   machine (those with a registered `vscode:`, `cursor:` or `windsurf:` URL
   handler) and Cancel. The choice is stored with
   `PUT /api/v1/user/preferences` and is not asked again; Cancel opens nothing.
   With no editor installed, the dialog says so and opens nothing.

The editor is opened through its URL scheme (`shell.openExternal`), not its
command-line tool, which an app started from the Dock does not find on `PATH`.

### Where it opens

- **This machine** (no `agentHarbor.server` label and no `workspace.host`):
  `<editor>://file<path>/`, the workspace folder.
- **A VM or a container** (`workspace.snapshotProvider` `vm` or
  `devcontainer`) opens nothing and says so; see Devcontainers below.
- **Another machine**: the SSH destination is `workspace.host` when the
  session names the machine that ran it; else the host name of the connected
  server's URL (`GET /api/v1/fleet/servers`, `macbook-2012.home.arpa` for
  `http://macbook-2012.home.arpa:39030`). A `workspace.host` equal to the
  server's name names no machine (the daemon's stand-in for a session of a
  server it cannot reach) and the URL's host is used. Nothing opens, with the
  reason, when the server is not in the list, when its URL host is a loopback
  address (a tunnel: the host is not known), or when the server placed the
  session on one of its executors (`agentHarbor.executorId`) and no machine is
  named: the folder is on the executor, whose host the session does not give. The editor opens
  `<editor>://vscode-remote/ssh-remote+<destination><path>`. The destination
  must be a host name (`[A-Za-z0-9._-]`, starting and ending with a letter or
  digit); the user's `~/.ssh/config` resolves it.
- **The path** is `workspace.mountPath` when it is absolute and has no control
  character; each segment is percent-encoded in the URL.
- **The path is not known** (withheld by the machine that ran the session, or
  empty): the app opens nothing and says so: "<machine> does not share the
  workspace folder of this session", with a button that copies
  `ssh <destination>` and one that opens the task page.
- **Devcontainers** are not covered: no server fills `devcontainerDetails`
  yet.
- **Failures** (the session is not found, the daemon does not answer, the
  editor refuses the URL) show a dialog with the reason and open nothing. A
  link that arrives before the app's WebUI is up waits for it, the newest
  winning, for at most 60 s; then the user is told the editor could not be
  opened.

The hosted and self-hosted WebUI in a browser without the app keep the
popover with the SSH and editor commands (`OpenInIdeButton`).

### Test strategy

- Parsing (`protocol-handler.test.ts`): `ide` values, `ask`, a refused value,
  `session`, the ignored parameters, and that a task link without `ide` still
  opens the task page.
- Resolution and launch (`open-in-editor.test.ts`), with the daemon's answers,
  the URL handlers and the dialog injected: local, remote by `workspace.host`,
  remote by the server's URL, an unknown server, a withheld path, an unsafe
  host or path, each editor's URL, the preference read, asked once and stored,
  Cancel, no editor installed, and that `workspace` and `host` from the link
  never reach the editor URL.
- WebUI (`open-ide-vm.test.ts`, `OpenInIdeButton.test.tsx`): `ide=ask` and a
  "not set" menu entry without a stored preference; the editor picked is
  stored and named.
- The built app (`electron-app/tests/open-ide-link.spec.ts`), with a stand-in
  daemon and the editors' URL handlers recorded: asked once and stored, the
  link's host and folder ignored, Remote-SSH for a hub session, a link without
  `ide` unchanged.
- NEEDS-LIVE: the operator's Mac with VS Code and Cursor, a local session and a
  hub session that shares its path.

### Open design choices

| #   | Choice                                      | Recommended default                                                                                                                                                                                                                     |
| --- | ------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| E-1 | The workspace path of a fleet machine's run | Withheld today, so most hub sessions cannot open their folder. Let the machine that ran a session disclose its workspace path to the session's owner (the hub relays it to the owner only), or let the owner's daemon ask that machine. |
| E-2 | SSH destination override                    | A `ssh` key in `[servers.<name>]` and per executor, when a host name does not resolve over SSH.                                                                                                                                         |
| E-3 | Confirming before an editor opens           | None: the link cannot choose the machine or the folder, only one of the user's own sessions. Add a confirmation for remote destinations if a web page opening the user's own session unasked is a concern.                              |

## End‑to‑end behavior

```mermaid
flowchart TD
  A[User clicks URL] --> B{OS handles link}
  B -->|Windows| C[agent-harbor-url-handler.exe]
  B -->|macOS| D[AgentHarborUrlHandler.app]
  B -->|Linux| E[agent-harbor-url-handler]

  C & D & E --> F[Parse URL]
  F --> G{WebUI running?}
  G -->|No| H[Start WebUI]
  H --> I[Check task]
  G -->|Yes| I
  I -->|Found| J[Open task page]
  I -->|Missing| K[Show error]
  J --> L[Browser opens]
```

### Launching the default browser

\$1**Electron (any OS)**

```js
const { shell } = require('electron');
await shell.openExternal('http://127.0.0.1:8787/tasks/1234');
```

Your handler often needs to open a local WebUI route like `http://127.0.0.1:8787/tasks/<id>`.

### Windows (Browser Launch)

Use the Shell to route to the user’s default browser:

```cpp
#include <windows.h>
#include <shellapi.h>

ShellExecuteW(NULL, L"open", L"http://127.0.0.1:8787/tasks/1234", NULL, NULL, SW_SHOWNORMAL);
```

Or from a batch script: `start "" http://127.0.0.1:8787/tasks/1234`.

### macOS (Browser Launch)

From Swift:

```swift
NSWorkspace.shared.open(URL(string: "http://127.0.0.1:8787/tasks/1234")!)
```

From a script/binary: `open "http://127.0.0.1:8787/tasks/1234"`.

## Linux

From C/Go/Rust, execute `xdg-open <url>` (or the desktop portal equivalent) and let the environment choose the default browser:

```bash
xdg-open "http://127.0.0.1:8787/tasks/1234" >/dev/null 2>&1 &
```

> **Tip:** Always validate/escape the URL you pass to the OS. Never include secrets in the query string; prefer cookies or local tokens bound to `localhost`.

---

## macOS + Electron packaging notes

- **Register protocol**: Use Electron’s **Deep Links** pattern. On macOS, include the scheme in the app’s `Info.plist` (your packager will generate this if configured). In code, call `app.setAsDefaultProtocolClient('agent-harbor')` in the **main process**.
- **Events**: Handle `app.on('open-url', ...)` on macOS, and `app.requestSingleInstanceLock()` + `'second-instance'` on Windows/Linux so a running instance processes the URL.
- **Packaging**:
  - **Electron Forge**: add `packagerConfig.protocols` with `{ name: 'Agent Harbor', schemes: ['agent-harbor'] }`, and for Linux makers set `mimeType: ['x-scheme-handler/agent-harbor']`.
  - **Electron Packager**: pass a `protocols` array in options for macOS builds.
  - **electron-builder**: set `protocols` under `mac` config; it writes `CFBundleURLTypes` in `Info.plist`. (On Linux, ensure your `.desktop` file declares `x-scheme-handler/agent-harbor`.)

- **Helper bundle (optional)**: If you embed a tiny handler `.app`, register that bundle as the URL handler and forward to the Electron app via IPC; use `LSRegisterURL` to ensure Launch Services sees the helper at install/first‑run.

---

## References (verifiable)

**Windows**

- URI activation / protocol handlers (MSIX): [https://learn.microsoft.com/en-us/windows/apps/develop/launch/handle-uri-activation](https://learn.microsoft.com/en-us/windows/apps/develop/launch/handle-uri-activation)
- `ShellExecuteW` docs (open default browser): [https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shellexecutew](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shellexecutew)
- Shell launching overview: [https://learn.microsoft.com/en-us/windows/win32/shell/launch](https://learn.microsoft.com/en-us/windows/win32/shell/launch)
- Toast notifications (desktop apps): [https://learn.microsoft.com/en-us/windows/apps/develop/notifications/app-notifications/toast-notifications-overview](https://learn.microsoft.com/en-us/windows/apps/develop/notifications/app-notifications/toast-notifications-overview)

**macOS**

- `CFBundleURLTypes` (Info.plist): [https://developer.apple.com/documentation/bundleresources/information-property-list/cfbundleurltypes](https://developer.apple.com/documentation/bundleresources/information-property-list/cfbundleurltypes)
- Launch Services overview / tasks: [https://developer.apple.com/documentation/coreservices/launch_services](https://developer.apple.com/documentation/coreservices/launch_services)
- Register app with Launch Services `LSRegisterURL`: [https://developer.apple.com/documentation/coreservices/1446350-lsregisterurl](https://developer.apple.com/documentation/coreservices/1446350-lsregisterurl)
- Programmatically set default handler for a scheme: [https://developer.apple.com/documentation/coreservices/1447760-lssetdefaulthandlerforurlscheme](https://developer.apple.com/documentation/coreservices/1447760-lssetdefaulthandlerforurlscheme)
- `NSWorkspace.open` to open URLs: [https://manpagez.com/man/1/open/](https://manpagez.com/man/1/open/)

**Linux (FreeDesktop)**

- XDG MIME Applications (scheme handling via `x-scheme-handler/<scheme>`): [https://wiki.archlinux.org/title/XDG_MIME_Applications](https://wiki.archlinux.org/title/XDG_MIME_Applications)
- Desktop Notifications spec (for completion toasts): [https://specifications.freedesktop.org/notification-spec/latest/](https://specifications.freedesktop.org/notification-spec/latest/)
- `gio mime` manual: [https://man.archlinux.org/man/gio.1](https://man.archlinux.org/man/gio.1)
- `xdg-open` manual: [https://man.archlinux.org/man/xdg-open.1](https://man.archlinux.org/man/xdg-open.1)

**Electron**

- Deep Links tutorial (protocol handlers & cross‑platform patterns): [https://www.electronjs.org/docs/latest/tutorial/launch-app-from-url-in-another-app](https://www.electronjs.org/docs/latest/tutorial/launch-app-from-url-in-another-app)
- `app` API: `'open-url'` (macOS), `requestSingleInstanceLock`, `setAsDefaultProtocolClient`: [https://www.electronjs.org/docs/latest/api/app](https://www.electronjs.org/docs/latest/api/app)
- `shell.openExternal` to open default browser: [https://www.electronjs.org/docs/latest/api/shell](https://www.electronjs.org/docs/latest/api/shell)
- Electron Forge configuration for protocols (see Deep Links page): [https://www.electronjs.org/docs/latest/tutorial/launch-app-from-url-in-another-app](https://www.electronjs.org/docs/latest/tutorial/launch-app-from-url-in-another-app)
- electron-builder `protocols` config: [https://www.electron.build/app-builder-lib.interface.protocol](https://www.electron.build/app-builder-lib.interface.protocol)

---

## Security & UX checklist

- Validate URL inputs strictly; reject unknown commands and malformed IDs.
- Use per‑machine ephemeral tokens or session cookies for WebUI auth rather than query strings.
- Prefer per‑user registration (HKCU on Windows, `~/.local/share/applications` on Linux) to avoid elevation.
- Expect browser “Open external application?” prompts and document that for users.
- Make the handler idempotent (re‑entry on already‑running tasks should just focus the page).

## Required Behaviors and Constraints

### Scope and Goals

- Provide a tiny, updateable native executable that is the OS‑registered handler for `agent-harbor://…` links.
- Responsibilities: validate → normalize → ensure WebUI/TUI → open/focus. Avoid business logic; delegate to AH CLI/WebUI/REST.
- Must work without elevation and respect per‑user registration where possible.

### URL Forms and Validation

- Supported forms:
  - `agent-harbor://task/<id>` → open WebUI task page
  - `agent-harbor://task/<id>?tui=1` → open WebUI task page and also launch TUI follow view
  - `agent-harbor://task/<id>?feedback=<feedback_id>` → open WebUI task page with that feedback request open; `<feedback_id>` MUST be `^[A-Za-z0-9_.:-]{1,128}$`
  - `agent-harbor://shared/<session_id>?st=<token>[&host=<origin>]` → open the
    scoped shared-session viewer (`/shared/<session_id>?st=<token>`), the deep-link
    equivalent of the web permalink `<origin>/s/<session_id>?st=<token>`. The
    optional `host=<origin>` names the origin to reach a **cross-machine** share at
    (defaulting to the local WebUI when omitted); the action maps to **`ah session
join`** (the terminal joiner), so `ah open agent-harbor://shared/…` opens the
    joiner rather than only a browser; a token that resolves to `drive` asks
    first ([Intents.md § Joining a shared session to drive it](Intents.md#joining-a-shared-session-to-drive-it)).
    Optional `owner=` / `scope=` hints are carried through to the viewer
    banner; they never decide whether the join asks. The session-id validity rule below is
    unchanged; the `host=` value is validated as an absolute origin.
  - `agent-harbor://account-limits` → open the WebUI account limits dashboard (`/portal/account-limits`); a URL with a path, a query or a fragment after `account-limits` is rejected
  - `agent-harbor://create?spec=<payload>` → optional fast path to create and queue a task from a payload
- Validation:
  - `<id>` / `<session_id>` MUST be `^[A-Za-z0-9_-]{6,128}$` (ULID/UUID/slug subset). Reject otherwise.
  - Exception for `task/<id>`: because the WebUI `/tasks/<id>` page also serves
    chat-history sessions, `<id>` MAY instead be a chat-history session id
    `<provider>:<profile>:<thread>` matching
    `^[a-z0-9][a-z0-9_-]{0,31}:[a-z0-9][a-z0-9_@.-]{0,62}:[A-Za-z0-9_-]{1,128}$`
    and not containing `..` (`<profile>` follows the agent-browser-profile name
    rule, so email-named profiles are allowed). The path segment is
    percent-decoded exactly once before validation (malformed escapes are
    rejected), and the id is re-encoded as a single path segment when building
    the WebUI route (`/tasks/<provider>%3A<profile>%3A<thread>`).
  - Reject unknown hosts and extra path segments.
  - The `st` token is opaque and passed through unchanged (it is **not** validated
    as an id); missing `st` is tolerated (the viewer resolves it or shows a
    not-authorized banner).
  - For `spec`, accept percent‑encoded UTF‑8 text. Do not require secrets; reject payloads over 256KB.

### Configuration and Defaults

- Read AH layered config (see [Configuration.md](Configuration.md)): `${configDirs}/agent-harbor/config.toml`.
- Keys used:
  - `ui`: default UI (`tui` or `webui`) when needing an auxiliary view.
  - `remote-server`: when set, prefer REST paths; otherwise local SQLite paths.
  - `service-base-url`: when running a persistent WebUI at a fixed origin (enterprise). In local mode, default to `http://127.0.0.1:<port>`.
- Local defaults (align with [CLI.md](CLI.md) examples): WebUI `127.0.0.1:8080`, REST `127.0.0.1:8081` unless overridden.

### Discovery and Startup Strategy

1. Resolve target WebUI URL
   - If `service-base-url` is an HTTP(S) origin, compute WebUI base from it (documented enterprise mode).
   - Otherwise, discover local WebUI:
     - Check AH GUI IPC (if present) for current WebUI URL.
     - Check PID/state file: `${cacheDir}/agent-harbor/webui.json` with `{ pid, url, startedAt }`.
     - Probe candidates `http://127.0.0.1:8080` (and any configured port) for an `/_ah/healthz` endpoint (served by WebUI process).

2. Ensure WebUI is running (not for `ah open` and `ah-url-handler`, which start no WebUI for a link: [AUL-AREQ4](#aul-areq4-with-no-viewer-and-no-app-a-link-opens-in-a-running-webui-or-says-how-to-start-one), operator 2026-12-04)
   - If no responsive WebUI is found, start it using the CLI:
     - `ah webui --local --port <port> --rest http://127.0.0.1:8081`
     - Wait up to 5s (configurable) for `/_ah/healthz` to respond 200.
   - If REST is required by the WebUI and is not responding at the configured URL, optionally start it:
     - `ah serve rest --local --port 8081` (non‑interactive, background) and wait for `/api/v1/readyz`.
   - If AH GUI is installed, prefer delegating “ensure WebUI” to the GUI via IPC; otherwise fall back to CLI.

3. Optional task existence check (best‑effort)
   - If URL is `task/<id>` and REST is reachable, attempt `GET /api/v1/sessions/<id>`:
     - On 200: proceed to open.
     - On 404/Network error: still open the WebUI route; the UI will render a Not Found banner.

### Action Mapping per URL

- `task/<id>`:
  - Ensure WebUI is running.
  - Open default browser to `${webuiBase}/tasks/<id>`.
  - If an Electron shell (AH GUI) is hosting the WebUI, prefer delegating focus and navigation via IPC to the GUI main process so the existing window/tab is reused; else open in the OS default browser.

- `shared/<session_id>?st=<token>`:
  - Ensure WebUI is running.
  - Open default browser (or the AH GUI window, if hosting) to
    `${webuiBase}/shared/<session_id>?st=<token>` — the scoped read-only viewer.
    The viewer resolves the token server-side to a scoped view descriptor; a
    revoked/expired token renders a not-authorized banner rather than the run.

- `account-limits`:
  - The AH GUI shows its main window on `/portal/account-limits` (starting the
    app first when it is not running, as for `task/<id>`).

- `task/<id>?tui=1`:
  - Perform the same as `task/<id>`.
  - If a TUI session is already tracking this task, prefer reusing that exact terminal window instead of launching a new one (see “TUI Window Reuse” below).
  - Otherwise start: `ah tui --follow <id>` (non‑blocking). Multiplexer selection from config or default.

- `create?spec=<payload>` (optional capability):
  - MUST enforce a user confirmation dialog before any task creation (see “Create Flow Confirmation” below).
  - If `remote-server` is set: try `POST /api/v1/tasks` with the payload; on success, get an `id` and open `${webuiBase}/tasks/<id>`.
  - Otherwise (local mode): write the payload to a temp file and run `ah task --prompt-file <file> --non-interactive`. On success, parse the emitted `taskId` and open WebUI to its page.
  - If the user cancels or creation fails, open `${webuiBase}/create` with prefill via local handoff (see “Security and Hand‑Off”) or show an error toast.

### Security and Hand‑Off

- Never include secrets in query strings. For `create` hand‑off, prefer one of:
  - Local hand‑off file: `${cacheDir}/agent-harbor/inbox/<random>.json` referenced as `${webuiBase}/create?inbox=<random>`; the WebUI reads and deletes locally via a small helper endpoint hosted by the WebUI process.
  - Or, when REST is available, POST the spec and navigate to the created task.
- Bind all local HTTP servers to `127.0.0.1` only (see WebUI Local Mode in [WebUI-PRD.md](WebUI-PRD.md)).
- Use short timeouts and idempotent restarts. Avoid privilege elevation.

#### Create Flow Confirmation (required)

- Rationale: Clicking a custom URL from an arbitrary website must not lead to silent local code execution.
- Policy: For any `agent-harbor://create?...` invocation, the handler MUST present a native confirmation dialog owned by the handler process, even if the browser already displayed an external‑protocol confirmation.
- Dialog content (minimum):
  - Title: “Create Agent Harbor Task?”
  - Source context: browser name (when detectable) and referring host (if provided), otherwise “unknown source”.
  - Precise action summary: the prompt title or first 120 chars; agent type; where it will run (local or remote server hostname); snapshot mode; network policy; and whether files, repos, or credentials will be accessed.
  - Buttons: “Create Task” (default) and “Cancel”.
  - A checkbox: "Always require confirmation for task creation" (default ON) and an optional per‑source trust rule ("Trust this site for 1 hour"), stored in the handler's local trust store. Global policy toggles live in [Configuration.md](Configuration.md).
- Behavior:
  - If the user cancels, NO task is created and the dialog closes.
  - If confirmed, proceed with the creation flow (REST or local CLI), then navigate to the created task page.
  - The dialog MUST NOT render arbitrary HTML from the payload; only render safe, escaped summaries.

### TUI Window Reuse (required)

When the URL includes `tui=1` or when the user’s preference indicates a TUI‑first workflow, the handler should prefer showing the task in an existing terminal window that is already following the task, instead of launching a new TUI instance.

Mechanism:

- The TUI maintains a small control socket and index file, e.g., `${XDG_RUNTIME_DIR:-/tmp}/agent-harbor/tui.sock` and `${STATE_DIR}/tui-sessions.json`, mapping `taskId → { mux: tmux|wezterm|kitty, windowId/paneId, terminal: appId, hintTitle }`.
- The handler queries the socket or reads the index to determine whether a live session exists for the given task id.
- If present:
  - For `tmux`: run `tmux select-window -t <windowId>` and `tmux select-pane -t <paneId>`.
  - For WezTerm: invoke `wezterm cli activate --window-id <id>` (if enabled) and `wezterm cli activate-pane --pane-id <id>`.
  - For Kitty: use `kitty @ focus-window --match title:<hintTitle>`.
  - On macOS, if necessary, bring the terminal app to front via AppleScript/JXA using the recorded `appId`/window title.
  - On Windows, use the Windows Terminal `wt.exe` commandline or the ConPTY host API (when available) to activate the window; otherwise fall back to opening WebUI.
- If not present: start `ah tui --follow <id>` in the preferred multiplexer/terminal from config.
- The handler SHOULD avoid stealing focus when a browser tab is in fullscreen unless the OS allows safe attention requests (bounce dock/taskbar or flash window).

### OS Integrations (registration kept minimal)

- Windows: HKCU registration (see registry snippet above). Binary path points to `ah-url-handler.exe`.
- macOS: `CFBundleURLTypes` for the helper bundle or register via Electron (`open-url` event). Binary: `AH URL Handler.app` or a CLI shim. When AH GUI is installed, the GUI registers as the protocol handler and proxies URL handling to its main process.
- Linux: `.desktop` with `MimeType=x-scheme-handler/agent-harbor` pointing to `ah-url-handler %u`.

### Packaging and Update Strategy

- Build a single small Rust binary (`ah-url-handler`) per platform with static runtime. Keep startup under 50ms.
- Ship as part of AH GUI and as a standalone package. On GUI installs, the GUI registers itself as protocol handler and proxies to the same flow via IPC.
- Provide a feature flag to prefer GUI IPC when present: the handler immediately forwards the deep link to the GUI and exits.

### Telemetry and Logging

- Write minimal rotating logs to `${cacheDir}/agent-harbor/logs/url-handler.log` with:
  - timestamp, URL, action taken, durations, and errors (no secrets).
- On user‑visible failures, show OS notification with an actionable message and a button to open troubleshooting docs.
