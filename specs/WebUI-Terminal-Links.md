# WebUI Terminal Links: Session Ids, Session Names, File Paths and URLs

> **Status:** Operator decisions of 2026-11-05 (request R24) and 2026-11-06
> (request R32, session handles: TLINK-AREQ9), relayed by the
> `agent-upgrades` manager. The request is quoted verbatim under
> [Source](#source); the requirements below were drafted from it by the
> implementing agent and carry `[status:proposed]` until a human confirms
> their wording.
> Milestones: [`2026-11-05-WebUI-Terminal-Links.milestones.org`](../milestones/2026-11-05-WebUI-Terminal-Links.milestones.org).
> Parent spec: [WebUI-PRD.md § Live Terminal panel](WebUI-PRD.md#task-details-page),
> "Smart links".
> Related: [Click-To-Open-File.md](Click-To-Open-File.md) (the file-open
> target and the executor source map),
> [WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md) (TDP-AREQ1 warm
> items, TDP-AREQ14 client-side route change),
> [CLI/session.md § Session id prefixes](CLI/session.md#session-id-prefixes).

The task details page shows a session's native TUI in an xterm.js terminal.
Agents and `ah` print session ids, session names, file paths and URLs into
that terminal all the time. This spec makes them links: a session id or name
switches to that session's page, a file path opens the file in the page's
files sidebar, and a URL opens in a new tab.

## Source

Operator, 2026-11-05: "Smart processing of the terminal output in the WebUI
such that certain things like session identifiers and file paths are
automatically turned into clickable links. File paths are loaded in the
sidebar. Session names switch to other sessions."

Operator, 2026-11-06 (R32, relayed by `agent-upgrades`): tmux `host:window`
slugs (`nixos-ci-bare-003:hub-launch`, or with `@manager`) are the session
identifiers the WebUI shows. They are exactly the strings agents quote in
their output, so the terminal link provider must recognize them and switch to
that session. The handle itself, `<host>:<name>`, is the hub-session-identity
work's: the hub reports it as the session's `handle` and accepts it wherever
it accepts a session id.

## Design overview

The links are an **overlay**: an xterm.js link provider
(`Terminal.registerLinkProvider`) reads the terminal's own buffer when the
pointer reaches a line, and nothing is ever written into the byte stream.
xterm.js asks a provider for the links of one buffer line when the mouse
moves onto it, and accepts the answer asynchronously, so a candidate token
can be resolved before it is shown as a link.

Two sources feed the one provider:

1. **Executor link spans** (Click-To-Open-File.md, FM4): file links the
   executor resolved against its workspace index and sent as `link_spans`
   events. Where a span covers a token, the span wins.
2. **Smart links** (this spec): the provider recognizes candidate tokens in
   the line's text with pure matchers, then resolves each one. A token that
   does not resolve is not a link.

| Piece                                          | Where                                                         |
| ---------------------------------------------- | ------------------------------------------------------------- |
| Token matchers (pure)                          | `webui/shared/src/lib/terminal-link-tokens.ts`                |
| Logical-line reader (wrapped rows, wide cells) | `webui/shared/src/lib/terminal-buffer-text.ts`                |
| Session directory (ids, prefixes, names)       | `webui/shared/src/lib/session-link-directory.ts`              |
| Resolution, caching, provider glue             | `webui/app/src/lib/terminal-smart-links.ts`                   |
| Keyboard link list                             | `webui/app/src/components/task-details/TerminalLinksMenu.tsx` |
| Wiring (sidebar, navigation, warm-up)          | `webui/app/src/pages/task-details/task-details-page-vm.ts`    |

## Authoritative Requirements

Namespace `TLINK`. They apply to the terminal panel of the task details page
in the browser and in Electron, which loads the same WebUI.

### TLINK-AREQ1: The recognized tokens `[status:proposed]`

The terminal recognizes these tokens, and only these:

- **Session ids**: a canonical UUID (`8-4-4-4-12` hex, any case), optionally
  followed by a child suffix (`<uuid>.<suffix>`, as `ah review` names its
  reviewers), and a **short id**: a run of 8 to 35 hex digits and `-`, which
  is how `ah session list` and the task feed print a session (its first
  eight characters).
- **Session names**: the label the hub knows for a session — its
  `description` (`ah --description`, which `ai --ah-lite` sets from `--as`
  or `-w`, e.g. `webui-term@agent-upgrades`) — in three spellings: the label
  itself, `@<label>` (how managers address a session) and
  `<host>:<label>` (`workspace.host`, e.g.
  `nixos-ci-bare-003:webui-term@agent-upgrades`). A session the hub reports a handle for, held or superseded, is spelled with
  the handle instead (TLINK-AREQ9). A held handle's name is a session name
  too, written short as `@<name>` or, when it holds `@`, bare
  (`hub-launch@agent-upgrades`), as
  [Session-Handles.md SH-AREQ7](Session-Handles.md#sh-areq7-a-handle-is-accepted-wherever-a-session-id-is-statusproposed)
  resolves a short handle.
- **Session handles** (TLINK-AREQ9): `<host>:<name>`, the tmux
  `host:window` slug (`nixos-ci-bare-002:hub-session-identity@agent-upgrades`,
  `nixos-ci-bare-003:hub-launch`).
- **File paths**: absolute (`/…`), home-relative (`~/…`), relative with a
  directory (`src/lib.rs`, `./x`, `../x`) and bare file names with a
  lowercase extension (`Cargo.toml`), each optionally followed by `:line` or
  `:line:col`. In a unified-diff header (`--- a/x`, `+++ b/x`,
  `diff --git a/x b/x`), also one indented under an agent's glyphs as tool
  output shows it, the `a/` and `b/` prefixes are not part of the path. Code
  is not a file name: a name followed by `(` (`term.write(`), a property
  chain on a common receiver (`this.state`, `console.log`,
  `window.location.href`, `process.env.HOME`) and one-letter chains
  (`x.y.z`) are not candidates.
- **URLs**: `http://` and `https://` URLs. Trailing sentence punctuation is
  not part of a URL, and a closing parenthesis is only when the URL opened
  one.

A token is bounded: the characters on either side cannot continue it, so a
token is never carved out of a longer word. A hex run inside a longer hex run
or word, and a URL scheme inside a word (`xhttps://…`), are not recognized,
and a path inside a URL is part of the URL. A session name inside a URL or a
path is part of it, and the characters `/` and `~` continue a name, so
`~/ah/agent-harbor/webui` is a path even when a session is named
`agent-harbor`. Box-drawing frame
characters and the glyphs agents prefix lines with (`⏺`, `●`, `⎿`, `└`,
`•`, `│`) are boundaries.

_Why:_ these are what the operator named — "session identifiers and file
paths", "session names" — plus the `path:line[:col]` and URL forms the
manager's brief adds. _Observed by:_ the matcher unit tests on Claude Code,
Codex and `ah` output fixtures (`tlink_areq1_*`).

### TLINK-AREQ2: A token links only when it resolves `[status:proposed]`

Recognition proposes; resolution decides. A token is shown as a link only
after it resolved, and the resolution is what the click acts on:

- **Session ids and names resolve against the hub's session list** — the
  sessions `GET /api/v1/sessions` returns to this viewer (the
  [session directory](#session-directory)).
  - A full UUID the list does not hold is asked of the hub
    (`GET /api/v1/sessions/{id}`); it links when the hub answers with it.
  - A short id links when it is a prefix of exactly one listed id, matched
    as [CLI/session.md § Session id prefixes](CLI/session.md#session-id-prefixes)
    does (hex case-insensitively, a `.` matched segment-wise, top-level
    sessions first). The terminal asks for 8 characters, where the CLI asks
    for 4, because the text was not typed as an id. An ambiguous prefix is
    not a link.
  - A name links when it is exactly one listed session's handle name or
    label, case-sensitively. A held handle claims its spellings (`<host>:<name>`,
    `@<name>`, the bare name) ahead of every label, since an older session of
    the same tmux window is often described by the window's name; a spelling
    two sessions' labels or handle names share is not a link. A letters-only
    handle name (`main`, `test`) is not written short: `@main` is a git ref,
    a decorator or a JSDoc tag far more often than a session. Its bare spelling links only when the name has the
    fleet's shape, one word holding `@` or `:` (`webui-term@agent-upgrades`).
    Any other label (`review`, `e2e`, `agent-harbor`, "Fix the login bug")
    links only as `@label` or `<host>:label`, so an ordinary word, a
    repository name or a sentence the agent prints never becomes a link
    because a session happens to be named after it. Two sessions with the
    same label make that label not a link.
  - The session the page shows is not linked to itself.
- **File paths resolve against the viewed session's workspace**, in this
  order:
  1. an executor link span covering the token (Click-To-Open-File.md);
  2. `POST /api/v1/sessions/{id}/resolve-path` with the token, when the
     server can answer it for this session (it holds or reaches the
     session's workspace: the session's `withheld` does not name
     `workspace`). Zero candidates is not a link, one is a direct link, more
     than one is a link that opens a candidate menu;
  3. when it cannot (a session another machine registered, whose working
     directory the hub never learns), or when the request fails, a
     workspace-relative token is checked with
     `GET /api/v1/sessions/{id}/files/{path}` metadata, which the hub relays
     to the session's machine; it links when that file exists. That route
     answers only for a file the session changed (an unchanged file is a
     `404` there), so on such a session only changed files link until the
     server relays `resolve-path` too
     ([issue](../issues/2026-11-05-resolve-path-indexes-the-hub-for-a-direct-session.org)).
     A file the session deleted does not exist and does not link. An absolute
     token, or one that climbs out with `..`, is then not resolvable, since
     the workspace root is withheld. Only a file links: a candidate that is a
     directory or no longer exists is dropped.
- **URLs** resolve when the browser's `URL` parser accepts them with an
  `http:` or `https:` scheme.

xterm.js asks again on every redraw of the hovered row, so requests are
bounded:

- An answer that names something is cached for the page by
  `(kind, token)`; one that names nothing for 60 s, so a path printed before
  its file existed ("Creating src/new.ts") links a minute later.
- A request that fails (a network error, a `5xx`) or takes longer than 3 s
  counts as failed, links nothing, and is not asked again for 10 s.
- A request in flight is shared by every row that shows the same token, at
  most 4 requests run at once, a row resolves at most 8 path candidates and
  the link list at most 32.
- An answer that arrives after the row was redrawn with other text is
  dropped, so a link never covers text it was not resolved for.

Path answers are also keyed by the time-travel snapshot. The server does not
read `at_snapshot` yet and resolves against the live workspace, so in time
travel a path links if it exists now (recorded in the
[issue](../issues/2026-11-05-resolve-path-indexes-the-hub-for-a-direct-session.org)). Short ids and
names are matched against the directory on every hover: that is local, and
it lets a session started after the page opened link once the directory has
refreshed.

_Why:_ the brief: "no false positives on arbitrary words: a name links only
when the hub knows it". A path that looks right but names nothing in the
workspace would open an error in the sidebar. _Observed by:_ the resolver
unit tests and the near-miss tests (`tlink_areq2_*`).

### TLINK-AREQ3: What a click does `[status:proposed]`

- **A file** opens in the task details files sidebar through the page's
  existing opener (`createFileLinkOpener`): a file the session modified opens
  as its diff, any other file read-only, at the line when the token gave
  one. (The server's file routes do not serve an unchanged file yet, so a
  read-only open shows their error until
  [that issue](../issues/2026-11-05-session-file-content-refuses-unchanged-files.org)
  is fixed; the link itself is correct.) A path with several candidates opens a menu of them at the pointer;
  choosing one opens it, Escape dismisses it. When the files sidebar is
  hidden (the Terminal view hides it to make room for the grid), opening a
  file shows it, which resizes the terminal and hides none of it
  (TDP-AREQ10).
- **A session** switches the page to that session: a client-side route
  change to `/tasks/<id>` (TDP-AREQ14), never a document load. Hovering a
  session link warms that session through the page's warm-item cache
  (TDP-AREQ1), so that when the cache holds it the switch is the visibility
  swap TDP-AREQ1 describes. Until TDP-AREQ1 lands the hover warms nothing and
  the switch is the client-side route change alone.
- **A URL** opens in a new tab, with `noopener` and `noreferrer`.

_Why:_ the operator: "File paths are loaded in the sidebar. Session names
switch to other sessions." The brief adds "instantly, using the preloading
design" and "URLs open in a new tab". _Observed by:_ the Playwright test
(`tlink_areq3_*`) and the panel unit tests.

### TLINK-AREQ4: Hovering shows what a link does `[status:proposed]`

A resolved link is underlined and shows a pointer cursor while hovered, and a
small tooltip over the terminal, which never takes the pointer so the click
reaches the link, names the action: "Open `src/lib.rs:12` in the sidebar",
"Switch to session `webui-term@agent-upgrades` (`1b2c3d4e`)", "Open
`https://…` in a new tab", or "`2` files match `lib.rs`: click to choose". Text that
is not a link changes nothing on hover.

_Why:_ a link that does not say what it will do is a surprise, above all one
that leaves the page. _Observed by:_ panel unit test (`tlink_areq4_*`).

### TLINK-AREQ5: Every link is reachable from the keyboard `[status:proposed]`

**Ctrl+Shift+L** while the terminal has focus, and a **Links…** control
reached with Tab (shown only while it has focus, so it never covers the
grid), open a list of the links on the visible screen, top to bottom.
Arrow keys move, Enter follows, Escape closes and returns focus to the
terminal. The chord is taken by the panel before xterm.js sees it, so it is
never sent to the agent; Ctrl+L without Shift still is. The chord is matched
on the physical key as well, so it works on a non-Latin keyboard layout.

_Why:_ the brief asks for keyboard access; a link only the mouse can follow
excludes keyboard users, and an agent that turned mouse reporting on takes
mouse clicks for itself. _Observed by:_ component test (`tlink_areq5_*`).

### TLINK-AREQ6: Read-only viewers follow links too `[status:proposed]`

Links work the same in a read-write terminal, a read-only one (an observer, a
viewer without `executor.attach_terminal`, "Watch only") and an ended
session's recording. Following a link never sends input to the session,
with one exception the panel does not control: while the agent has turned
mouse reporting on, xterm.js also reports the click to the agent. The link
list (TLINK-AREQ5) follows links with no click at all.

_Why:_ following a link reads the page; it does not drive the agent. _Observed
by:_ panel unit test with a read-only terminal (`tlink_areq6_*`).

### TLINK-AREQ7: Wrapped lines, wide characters and the alternate screen `[status:proposed]`

- A token the terminal wrapped onto the next row is one link whose range
  spans both rows, whichever row the pointer is on.
- Columns are counted in cells, so a wide character (CJK, most emoji) before
  a token does not shift its range.
- The provider reads the active buffer when it is asked, so links work on the
  alternate screen (full-screen TUIs) as on the main one, and a screen
  redrawn under the pointer is read afresh. Resolutions are cached by token,
  never by buffer line.

_Why:_ agents print long paths that wrap at the grid width, and full-screen
agents draw on the alternate screen. _Observed by:_ the logical-line unit
tests and the wrapped path in the Playwright test (`tlink_areq7_*`).

### TLINK-AREQ8: The byte stream is not rewritten `[status:proposed]`

The bytes written to xterm.js are exactly the bytes the session produced.
Links exist only in the link provider; no escape sequence (OSC 8 or other)
is inserted, and copying text from the terminal copies the agent's text.

_Why:_ the terminal bridge's guarantee that the panel paints what the agent
drew (WebUI-PRD.md, "Terminal bridge decisions") would otherwise no longer
hold, and the FM4 `anchor_byte` mapping depends on the byte count. _Observed
by:_ panel unit test comparing written and received bytes (`tlink_areq8_*`).

### TLINK-AREQ9: A session handle switches to its session `[status:proposed]`

_Operator request R32, 2026-11-06._ A session's **handle** is `<host>:<name>`:
the host it runs on and the tmux window name it was launched as, with any
`@manager`. This is the `host:window` slug agents quote
(`nixos-ci-bare-002:hub-session-identity@agent-upgrades`).
[Session-Handles.md](Session-Handles.md) owns the handle: every session gets
one (SH-AREQ1, SH-AREQ3), the hub reports it as
`handle: { scope, qualifier, name, display }` (SH-AREQ6), and the terminal
compares its `display`, `<qualifier>:<name>`, which for the `host` scope
of a home fleet is the host and the window name. A session written before
handles existed, or stored where handles are not kept yet, has none. A handle
marked `superseded` moved to another session (SH-AREQ5) and is not this
session's handle.
[WebUI-PRD.md WSID-AREQ1](WebUI-PRD.md#wsid-areq1-a-session-shows-its-hostname-handle-the-one-agents-quote-statusproposed)
says where the WebUI shows it. This requirement says what the terminal does
with one.

- **Shape.** A handle token is a host, then `:`, then a name:
  - **Host:** 1–253 letters, digits, `-`, `_` and `.`, starting with a
    letter or digit and not ending in `.`.
  - **Name:** a name as Session-Handles.md SH-AREQ2 writes it: lowercase
    letters, digits, `.`, `_` and `-`, starting with a letter or digit, with
    at most one inner `@`. A child session's name adds `.<suffix>` to its
    parent's (SH-AREQ1), so the token allows 128 characters where SH-AREQ2
    allows 64. A child whose suffix has an uppercase letter, or whose name is
    longer, is not recognized. A trailing `.` or `@` is sentence punctuation, not part of the
    name. Text with an uppercase name or a second `@` cannot be a handle and
    is not asked about.
  - **Boundaries:** it is bounded like every other token. The host and name
    are taken whole, as far as their characters run. The token is part of
    something else when it follows a word character (any letter or digit,
    not only ASCII), `@`, `/`, `~` or `:`, or when the name is followed by a
    letter or digit outside ASCII, `/`, `:`, `(` or `\`. So `user@host:path`,
    `host:dir/file`, `a:b:c`, `javascript:alert(1)` and a handle inside a URL
    are not handles.
  - **Digits:** an all-digit name is a port or a line number
    (`localhost:3000`, `Cargo.toml:12`), not a handle.
- **Resolution, no false positives.** A handle links only when the hub
  knows it. The host is compared case-insensitively and the name exactly: 1. A listed session that holds the token as its `handle` (not superseded)
  links. 2. A listed session that never had a `handle` links when its
  `<workspace.host>:<description>` is the token (the TLINK-AREQ1 name
  spelling). 3. When no listed session matches but the token's host is one the list
  names (a `workspace.host` or a listed handle's qualifier), the terminal asks the hub with `GET /api/v1/sessions/{handle}`,
  the same route as for an id.
  - The token links when the hub answers with a session whose `handle` is
    the token. A handle no live session holds resolves to the session that
    held it last, flagged `superseded` (SH-AREQ7), and links to it.
  - `404` (unknown) and `409` (`ambiguous_session_reference`: more than
    one live session answers to it) are answers, not failures.
  - Every hub answer about a handle, found or not, is kept for 60 s and
    then asked again: tmux window names are reused, so after a relaunch
    the handle may name another session. Spellings that differ only in
    the host's case share one answer.
  - At most 4 handles of a row and 16 of a link list (TLINK-AREQ5) are
    asked about, because every `<listed host>:<word>` has the shape, a
    shell prompt's `host:dir` included.
  4. A host the list does not name is never asked about, so `key:value` text
     never becomes a request.

  Two listed sessions with the same handle make it not a link. The viewed
  session is not linked to itself, and its own handle still claims its
  extent, so nothing inside it links to the session it replaced.

- **Precedence.** A handle the list holds (rules 1 and 2) claims its whole
  extent, ahead of the other tokens it overlaps:
  - a file name its host reads as (`mac-mini.local`);
  - a short id;
  - the bare `name@manager` spelling inside it (TLINK-AREQ1).

  A handle that must be asked of the hub (rule 3) comes after every other
  token and is asked about only when none of them covers it. So text that
  merely has the shape, such as `Cargo.toml:dependencies` (grep output),
  `0f5c77d1:running` or `<host>:Fix the login bug`, keeps the link it had
  without handles. The one exception is a bare name that lies inside any handle
  token and does not start with it. That name does not link: on the
  handle's host the same window name may be another session, which the
  hub's answer names instead, and on a host the list does not name the text
  names a session the hub does not know.

- **Action.** As for any session link (TLINK-AREQ3): a client-side route
  change to the session's page.

_Observed by:_ the `tlink_areq9_*` tests:

- matcher and directory tests on real fleet output that quotes handles
  (`terminal-link-tokens.test.ts`, `session-link-directory.test.ts`);
- resolver tests for the hub fallback, its `404` and `409` answers, the
  caps, the 60 s expiry and the precedence above
  (`terminal-smart-links.test.ts`, `terminal-link-rest.test.ts`).

## Session directory

The directory is an app-level store (it survives task-page navigation, as the
sidebar's list does under TDP-AREQ14) built from `GET /api/v1/sessions`
(`perPage` 200, newest first). It is read when a terminal first asks for a
session token, then at most once every 30 s, and only when a token missed —
a session started after the last read is found on the next miss. A failed
read keeps the last good directory. Each entry is the session id, its
`description`, its `workspace.host` and its `handle` unless superseded (TLINK-AREQ9). Matching is pure
(`session-link-directory.ts`) and is tested without a network.

## Non-goals

- Paths in the activity timeline already come from the executor's source map
  (Click-To-Open-File.md) and are unchanged.
- OSC 8 hyperlinks the agent itself emits keep xterm.js's own handling.
- The terminal SessionViewer (TUI) is unchanged. Its links stay
  executor-span only.

## Tests

| Layer     | Test                                                                                                                                    | File                                                                 |
| --------- | --------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------- |
| Unit      | matchers on Claude Code, Codex and `ah` output fixtures; near-misses                                                                    | `webui/shared/src/lib/terminal-link-tokens.test.ts`                  |
| Unit      | logical lines across wraps and wide cells                                                                                               | `webui/shared/src/lib/terminal-buffer-text.test.ts`                  |
| Unit      | directory: ids, prefixes, names, handles, ambiguity, self                                                                               | `webui/shared/src/lib/session-link-directory.test.ts`                |
| Unit      | resolution order, caching, provider ranges, span precedence                                                                             | `webui/app/src/lib/__tests__/terminal-smart-links.test.ts`           |
| Component | panel: hover text, read-only, bytes unchanged, keyboard list                                                                            | `webui/app/src/__tests__/terminal-smart-links-panel.test.tsx`        |
| Browser   | real daemon, real session: click a path → sidebar shows the file; click a session id → route change without document load; wrapped path | `webui/e2e-tests/webui-term/test_webui_terminal_smart_links.spec.ts` |
