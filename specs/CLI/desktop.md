<!-- cspell:words guiassert frontmost SSIM HLTH PLCS tccutil hyprctl focuswindow WINDOWID fevil fadmin ccount guiassert -->

# AH CLI: Desktop Automation and Accessibility

[← Back to CLI Overview](README.md)

---

## Desktop Automation (`ah desktop ...`)

CLI subcommands for inspecting host desktop UI accessibility trees, window matching, OCR captures, synthetic input injection for GUI-class agent sessions, and interactive agent browser login sessions.

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines terminal arguments, options, and streaming outputs. For OS accessibility backend integration, display virtualization, and computer-use sandboxing, see the domain specification: [Computer-Use/Computer-Use.md](../Computer-Use/Computer-Use.md). For the GuiAssert desktop substrate (🚧; the default on Linux since GA5a, opt-in elsewhere: `--substrate`, `AH_DESKTOP_SUBSTRATE`) and how each subcommand maps onto it, see [Computer-Use/GuiAssert-Substrate.md](../Computer-Use/GuiAssert-Substrate.md).

### ah desktop

```text
ah desktop <SUBCOMMAND> [OPTIONS]

DESCRIPTION
  Accepted desktop automation command family for diagnostics, accessibility tree inspection,
  UI actions, screenshots/recordings, OCR, speech capture, remote-view sessions, agent-owned
  browser profiles, and MCP server mode.

SUBCOMMANDS
  doctor                       DEPRECATED alias of the desktop automation section of `ah health`
                               (see "ah desktop doctor (deprecated)")
  tree                         Dump the accessibility tree of active windows
  windows                      List open GUI application windows with titles and process IDs
  focus-window <WINDOW_ID>     Bring a window to the front by the windowId that `windows --json` reports (M11)
  find                         Search accessibility elements matching query
  element                      Inspect a specific accessibility element
  focus <WINDOW_ID>            Bring a specific application window to the foreground
  action <NAME>                Perform an accessibility action on an element
  click <X> <Y>                Inject a synthetic mouse click at coordinate
  type <TEXT>                  Inject keystrokes into the currently focused window
  key <KEY>                    Send synthetic key combinations
  scroll <DX> <DY>             Inject synthetic scroll wheel events
  drag <X1> <Y1> <X2> <Y2>     Inject synthetic drag-and-drop gesture
  screenshot [PATH]            Capture a display or window screenshot
  record                       Record desktop screen session
  record-start / record-stop   Begin or end asynchronous screen recording (GuiAssert
                               substrate: record-start prints a recording id;
                               record-stop [ID] [--session S] stops it, or the
                               session's only recording in progress)
  remote-view-start / stop     Manage nested compositor remote-view streams
  login-session                Open managed interactive login session for an agent profile
  mcp-server                   Run local desktop automation as an MCP server
  ocr                          Extract text from current display via optical character recognition
  snapshot                     Accessibility snapshot of the focused window, exclusions applied
                               (see "ah desktop snapshot")
  detect-changes <FRAME>...    Mark which PNG frames are new visual states (SSIM)
  detect-windows [IMAGE]       Find windows from pixels alone, in an image or the redacted display

OPTIONS
  --app <NAME>                 Filter window tree by application name (e.g. "Cursor", "Antigravity")
  --format <FORMAT>            Output format for tree dump (text, json, xml; default: text)
  --display <ID>               Target display index for multi-monitor setups
  --json                       Output machine-readable JSON
  --substrate <native|guiassert>
                               Desktop substrate for this command (global; overrides
                               AH_DESKTOP_SUBSTRATE). Default: guiassert on Linux, native
                               on macOS and Windows. guiassert never falls back to
                               native: a subcommand it does not route is refused, and a
                               missing guiassert binary is an error naming the fix
                               (--substrate native among it)

SESSION NEW OPTIONS (GuiAssert substrate only)
  --width <W> --height <H>     Size of the session's display in logical pixels
  --scale <S>                  Physical pixels per logical pixel of the display
  --vnc                        Expose the display on a loopback VNC endpoint
                               (reported as `vnc` in the session record)
```

#### JSON results

With `--json`, the input and launch verbs print one result object:
`sessionId`, `command`, `success`, `data`, and `error` (on failure). Both
substrates put the following fields in `data`, with the same names and
values, so a caller does not depend on which substrate answered:

| Verb     | `data` fields on both substrates                                                           |
| -------- | ------------------------------------------------------------------------------------------ |
| `launch` | `launched` (the command), `args`, `pid`, `launch_method`, `app_name`, `app_id` (or `null`) |
| `type`   | GuiAssert: `length` (the text is never echoed); native: `text`                             |
| `key`    | `key` (as given)                                                                           |
| `click`  | `x`, `y`, `button` (`left`, `right`, `middle`, `double`)                                   |
| `scroll` | `x`, `y`, `direction`, `amount`                                                            |
| `drag`   | `from` and `to`, each `{x, y}`                                                             |
| `action` | `path`, `action`                                                                           |
| `focus`  | `path`                                                                                     |

`launch_method` names the launcher: `swaymsg` or `direct` (native), or
`guiassert`. Each substrate also adds fields of its own. GuiAssert adds its
report: `app` and `window` for `launch`, `input` for the input verbs, and
`element` for `action` and `focus`. Native adds `provider`, `injectionPoint`
and, for a launch whose application never appeared in the accessibility
tree, `tree_confirmed: false` with a `warning`. A caller that needs one
substrate's own fields must select that substrate.

`list-apps --json` prints a list in which every entry has `name` and, when
known, `appId`. The rest of an entry depends on the substrate. GuiAssert
lists processes (`pid`, `bundleId`, `frontmost`, `hidden`, `accessible`).
The native Linux reader lists accessibility-tree applications (`role`,
`states`, `childCount`).

### Daemon-mediated execution on macOS (proposed)

☐ Proposed ([DMI-AREQ1](../Computer-Use/Computer-Use.md#dmi-areq1-one-grant-to-agent-harbor-makes-ah-desktop-work-from-anywhere)).
On macOS the input, accessibility and capture subcommands (`click`, `type`,
`key`, `scroll`, `drag`, `action`, `focus`, `tree`, `find`, `element`, `windows`,
`screenshot`, `record`, `ocr`) are thin clients: the `ah` process sends the
request to the Agent Harbor daemon, which performs it under the one Accessibility
and Screen Recording grant given to Agent Harbor. Arguments, output and `--json`
shapes do not change. A missing grant is the structured error `grant-missing`
(exit non-zero) whose message is "Grant Agent Harbor in System Settings → Privacy
& Security → Accessibility (or run `ah health fix-accessibility`)"; an unreachable
daemon is reported as such, a daemon started outside launchd is handed over to a
launchd-started one before it serves the request (DMI-AREQ1 decision D6; the
daemon answers the wire code `handing-over`, and the CLI waits for the successor
and sends the request once more), a hand-over launchd refuses is the structured
error `hand-over-failed` naming launchd's answer, a daemon that does not run
the Agent Harbor app bundle's daemon binary (a Mac without the app bundle, whose
daemon runs a Nix-store or activation-store build) is the structured error
`app-bundle-required` whose message names the action (install the Agent Harbor
app bundle; operator decision 2026-11-21, [Computer-Use.md](../Computer-Use/Computer-Use.md)),
and the CLI never falls back to doing the input itself. Linux and Windows are unchanged. `ah desktop stop-all` (proposed, the kill switch of DMI-AREQ1) revokes every desktop
capability and refuses new requests until the user re-enables them.

### ah desktop doctor (deprecated)

> ❌ Proposed for retirement ([HLTH-AREQ1](repo.md#hlth-areq1-ah-health-is-the-one-place-that-reports-desktop-automation-readiness)).
> Today (investigated 2026-11-02) `ah desktop doctor [--json] [--request-permissions]`
> prints the capability report (`crates/ah-cli/src/use_cmd/desktop/doctor.rs:464-535`).
> The report moves into [`ah health`](repo.md#ah-health) as its `desktop_automation`
> section with the same fields; the permission request moves to
> [`ah health fix-accessibility`](repo.md#ah-health-fix-accessibility) and
> [`ah health fix-screen-recording`](repo.md#ah-health-fix-screen-recording).

```text
ah desktop doctor [--json] [--request-permissions]
```

For the deprecation period (decision D2 in
[repo.md](repo.md#open-design-choices-for-ah-health-proposed): until GA6 lands or
two releases after the one that adds the `desktop_automation` section, whichever
is later, and only when no in-repo caller remains) the command:

- prints exactly the output it prints today, in text and in `--json`, on stdout;
- exits with the same statuses (`0` after printing, `2` for a usage error);
- writes one notice to stderr: `ah desktop doctor is deprecated and will be
removed in <release>; use ah health (desktop automation section).`;
- treats `--request-permissions` as running `ah health fix-accessibility` (the
  Accessibility request it raises today), and says so in the notice;
- honors `--substrate` as before.

It adds no capability. The removal milestone deletes the command, this section,
the `Doctor` variant (`use_cmd/desktop/mod.rs:86`) and the alias regression test.

### ah desktop snapshot

```text
ah desktop snapshot [--session <ID>] [--json] [--image <PATH>] [--no-pixels] [--no-ocr]
                    [--max-nodes <N>] [--tree-timeout-ms <MS>]

DESCRIPTION
  An accessibility snapshot of the focused window: its text, roles and bounds (in
  reading order), application id and name, title and, for a browser, the address
  bar's URL. A window with no usable accessible text is read by OCR instead (the
  only case OCR runs). The Screen Activity Archive's layer-1 building block
  (specs/Screen-Activity-Archive.md § "Capture building blocks as implemented
  (SDS15)"), as a command.

  Exclusions are applied inside the building block, before anything is printed or
  written: secure text fields are removed from the text and blanked in the pixels;
  private and incognito browser windows, capture-protected windows, the
  [screen-activity.exclusions] deny-apps and deny-urls, and a paused capture
  ([screen-activity] paused) yield only {"status": "excluded", "reason": ...}. A
  window whose state cannot be established (an accessibility timeout, an
  unidentifiable application while deny-apps is set, an unreadable URL while
  deny-urls is set) is excluded as "unknown-state". A configuration that does not
  load, or a malformed deny-list entry, refuses the capture (non-zero exit).

  Readers: the GuiAssert substrate (the Linux default; AT-SPI) reads the target
  session. The native substrate has readers on macOS (AX API) and Windows (UI
  Automation) behind the `native-desktop-snapshot` build feature, off until they
  are verified; elsewhere `--substrate native` is refused.

OPTIONS
  --session <ID>               Desktop session ID or friendly name (default: the
                               session this process belongs to, else GuiAssert's
                               `host` session)
  --image <PATH>               Write the window's redacted pixels as PNG (mode 0600);
                               nothing is written for an excluded window
  --no-pixels                  Read only the accessibility tree (and so no OCR)
  --no-ocr                     Never run OCR
  --max-nodes <N>              Most accessibility nodes read (default 5000); a
                               truncated tree withholds the pixels
  --tree-timeout-ms <MS>       Accessibility deadline before the window counts as an
                               unknown state (default 2000)
  --json                       Print the snapshot as JSON

JSON
  {"status": "captured", "windowId", "appId", "appName", "title", "url", "bounds",
   "nodes": [{"path", "role", "name", "text", "bounds", "states"}], "text",
   "textSource": "accessibility" | "ocr" | "none", "ocrWords", "treeTruncated",
   "redactions": {"secureFields", "coveringWindows", "pixelsWithheld"}}
  {"status": "excluded", "reason": "paused" | "private-window" | "capture-protected"
                                   | "denied-app" | "denied-url" | "unknown-state"}
  {"status": "discarded", "reason": "focus-changed" | "window-moved" | "tree-changed"}
  {"status": "no-focused-window"}
```

### ah desktop detect-changes / detect-windows

```text
ah desktop detect-changes <FRAME>... [--threshold <T>] [--json]
ah desktop detect-windows [IMAGE] [--session <ID>] [--ocr] [--json]

DESCRIPTION
  detect-changes compares each PNG frame with the last new state through GuiAssert's
  `vision-compare --tiles 4x4` and marks it a new state when `1 - SSIM` of its
  most-changed tile exceeds the threshold (default 0.1, the SDS14 default).

  detect-windows finds windows from pixels alone (GuiAssert `vision-windows`), with
  each window's title and text under --ocr. Given an IMAGE it reads the file; without
  one it captures the session's display with every exclusion applied first (an
  excluded window, or one whose state is unknown, is blanked whole; secure fields
  are blanked), staged only in a memory-backed directory.
```

### ah desktop login-session

```text
ah desktop login-session [--profile <NAME>] [--service <chatgpt|claude|gemini|grok>] [--novnc <HOST:PORT>] [--vnc <HOST:PORT>]

DESCRIPTION
  Open an interactive login session for an agent-owned browser profile on Linux.
  The command reuses the managed Chromium profile under the selected Agent Browser
  Profile, waits until login is detected, and then exits. The login window is surfaced
  either as a real top-level desktop window or through the WebUI `/remote-view` flow,
  depending on where AH is running.

  Current browser selection is provider-driven:
  - `gemini`: launches a real Chromium-family browser with `--password-store=basic` so
    Google-backed login can complete in a non-Electron browser while still writing cookies
    into the managed profile.
  - `chatgpt`, `claude`, and `grok`: use the Electron automation host for the interactive
    login window.

SURFACE SELECTION
  - Local desktop: chosen only when AH is running locally, a display server is available
    (`$WAYLAND_DISPLAY` or `$DISPLAY`), no REST/remote-command environment is active,
    and the CLI is attached to an interactive TTY.
  - Remote/headless: if AH is REST-backed or remote-managed, if no display is available,
    or if stdin/stdout is non-interactive, AH uses the nested compositor + wayvnc + noVNC
    path, and the user completes login through the WebUI `/remote-view` page.

OPTIONS
  --profile <NAME>             Agent-owned browser profile to update (default: "default")
  --service <SERVICE>          Service whose login page to open (chatgpt, claude, gemini, grok; default: chatgpt)
  --novnc <HOST:PORT>          noVNC bind address for remote-view mode (default: 127.0.0.1:6080)
  --vnc <HOST:PORT>            VNC bind address for remote-view mode (default: 127.0.0.1:5900)

EXAMPLES
  # Open a local desktop login window for the default profile
  ah desktop login-session --service chatgpt

  # Launch the real Chromium login path for Gemini in a named profile
  ah desktop login-session --profile work --service gemini

  # Bind a remote-view login session with a 15-minute timeout
  AH_LOGIN_TIMEOUT_SECS=900 ah desktop login-session --service gemini
```

---

[← Back to CLI Overview](README.md)
