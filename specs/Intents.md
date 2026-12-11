---
title: Intents
status: approved
last_updated: 2026-11-25
---

# Intents

> **Status:** ☑ Approved by the operator on 2026-11-25, from the draft of
> 2026-11-24 that followed the operator's decisions of 2026-11-23. The
> requirements below are authoritative
> ([Spec-Driven-Development](../ah-lib/guides/Spec-Driven-Development.md#authoritative-requirements-vs-design)).
> Nothing here is implemented yet; the plan's M9c implements it. The choices
> the operator made on review are in [Decisions](#decisions).

## Overview

An **intent** asks Agent Harbor to do one thing for the user: open a page,
open a session's popup, switch a session's account, or prepare an input
command. It is named by an `agent-harbor://` URL, whoever sends it. Three
kinds of sender can send one: a part of Agent Harbor's own UI, an installed
[Extension](Extensions.md), or the operating system's URL handler, which
passes on a link from a browser or from another application.

One layer receives every intent. It records where the intent came from (its
**origin**) and decides from the origin and the intent's form whether to
run it, ask the user first, or refuse it. The origin is never read from the
URL. The process that hands the intent to the layer supplies it.

Today Agent Harbor trusts every link: the URL handler opens whatever form it
recognises ([Handling-AH-URL-Scheme.md](Handling-AH-URL-Scheme.md)). A web
page can open an `agent-harbor://` link with only the browser's own prompt in
the way, so a form that changes something must never run from a link without
a confirmation that Agent Harbor shows. Extensions need to run intents too,
for example from a status row widget's click. Asking for confirmation on
every Extension click would cripple Extension UIs, so an Extension runs the
intent forms it holds a grant for without confirmation, and its grants are
approved at install like its other capabilities.

### What this spec does not change

- **The URL forms and their delivery.** [Handling-AH-URL-Scheme.md](Handling-AH-URL-Scheme.md)
  keeps the forms the URL handler accepts, their validation, and how a link
  reaches the app or the TUI. This spec adds the layer that decides whether
  a form runs, and new forms.
- **Input commands.** [Input-Commands.md](Input-Commands.md) defines input
  commands without intents, and intents do not depend on input commands
  being implemented except for the one form that prepares one
  ([Input commands](#input-commands)). The two specs are siblings.
- **A status row widget's `command` action.** It stays as
  [Session-Viewer-Status-Bar.md § Contributed widgets](Session-Viewer-Status-Bar.md#contributed-widgets)
  specifies it and waits for Input Commands. The `intent` action
  ([INT-AREQ7](#int-areq7)) is a separate action kind.

## Authoritative requirements

All approved by the operator on 2026-11-25.

<a id="int-areq1"></a>

### INT-AREQ1: Every intent carries its origin, and the layer decides by origin

☑ Approved 2026-11-25. An intent's origin is one of: an **Agent Harbor surface**; an
**Extension**, with its identity (the Extension's name, its publisher's
identity and the part that sent it); or the **OS URL handler** (a browser or
another application). The process that delivers the intent states the origin.
A URL that tries to name its own origin is refused. _Why_: the operator wants
the same intent to be safe from a web page and convenient from an Extension.
_Observed_: the same `agent-harbor://account/switch?...` link switches the
account at once from a granted Extension, asks first from a browser, and is
refused from an Extension without the grant.

<a id="int-areq2"></a>

### INT-AREQ2: Agent Harbor's own surfaces run every intent

☑ Approved 2026-11-25. An intent from an Agent Harbor surface runs. Where the surface
already asks before an action, it keeps asking: Switch Account still shows its
confirmation (SVSB-AREQ7). _Why_: Agent Harbor's own UI acts for the user who
operates it. _Observed_: a click on a session's popup link in the dashboard
opens the popup with no extra prompt.

<a id="int-areq3"></a>

### INT-AREQ3: An Extension runs the forms it holds a grant for, and only those

☑ Approved 2026-11-25. An intent from an Extension runs with no confirmation when the
Extension holds a grant for that form, for the scope the intent needs. With
no such grant the intent is refused: nothing runs, the Extension is told
`not-granted`, and the refusal is logged. No confirmation is offered instead
of a missing grant. _Why_: an Extension's UI must not be crippled by prompts,
and the install-time approval is where the user decides. _Observed_: an
Extension granted `intent.session.open-popup` opens a session's cost popup
from its widget with one click; one without the grant opens nothing.

<a id="int-areq4"></a>

### INT-AREQ4: From the OS URL handler, only today's open-a-page forms run unconfirmed

☑ Approved 2026-11-25. From the OS URL handler, the forms that only open a page and that
the handler accepts today ([Open a page](#open-a-page)) run as they do today.
A `shared/<id>` link whose grant resolves to `drive` does more than open a
page, and asks ([Joining a shared session to drive it](#joining-a-shared-session-to-drive-it)).
Every other form asks for confirmation in Agent Harbor's own UI before it
runs, with one named exception: opening a session popup runs unconfirmed
while the configuration key `intents.from-links.session-popup` is `open`, its
default ([Open a session popup](#open-a-session-popup)). No other key or
setting lets a form run unconfirmed from this origin. A form whose effect
cannot be shown exactly in a confirmation is refused from this origin. _Why_: a web page can fire `agent-harbor://` links with only
the browser's prompt in the way, so an action must never run unconfirmed
from a link. _Observed_: a link to `agent-harbor://account/switch?...` in a
web page opens Agent Harbor's Switch Account confirmation, and nothing changes
until the user confirms it there. A link to
`agent-harbor://session/<id>/popup/cost` opens the popup at once with the
default configuration, and asks first with
`intents.from-links.session-popup = "ask"`.

<a id="int-areq5"></a>

### INT-AREQ5: Intent forms are Extension capabilities

☑ Approved 2026-11-25. Each intent form an Extension may send is a capability in the
Extension capability model
([Extensions.md § Capability-bearing parts and grants](Extensions.md#capability-bearing-parts-and-grants)).
An Extension requests it in its manifest, the user approves it at install,
and an update that widens it needs approval again, mandatorily or optionally,
as [Extensions.md § Per-plugin update authorization](Extensions.md#per-plugin-update-authorization)
already defines (EX18). _Why_: a grant to run an intent is a grant of
authority, and it must follow the same rules as every other Extension grant.
_Observed_: an Extension update that adds `intent.account.switch` stays
pending under `only-manual-update` and under
`auto-update-only-with-the-same-capabilities` until a user approves the new
capability.

<a id="int-areq6"></a>

### INT-AREQ6: An intent can prepare an input command

☑ Approved 2026-11-25. One intent form opens an input box (the launcher or the command
palette) with an input command and its argument already typed, for example
`/search migration retry`. Nothing runs until the user acts in the box.
_Why_: Extensions and links can then lead the user to a command without
running it for them. _Observed_: the form with `text=/search migration retry`
opens the launcher showing that text and its first results; Escape closes it
and nothing happened.

<a id="int-areq7"></a>

### INT-AREQ7: A status row widget's click can run an intent

☑ Approved 2026-11-25. A contributed status row widget may declare the action
`{ "kind": "intent", "url": "agent-harbor://..." }`. A click on it sends the
intent with the widget's Extension as the origin, so INT-AREQ3 decides it.
_Why_: the operator wants widget actions beyond a panel, a link and an input
command, on one general mechanism. _Observed_: a widget whose action is
`agent-harbor://session/<id>/popup/cost` opens the cost popup when its
Extension holds `intent.session.open-popup`. A widget whose Extension does not
hold it shows the notice `<plugin-id>: not allowed to open a session popup`
in the relay notice's place for 10 seconds, and opens nothing.

## Origins

| Origin      | Who states it                                                                                                                                                                                      | What it covers                                                                                                                                                                       |
| ----------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `surface`   | The Agent Harbor process that handles a click or a key in its own UI, in process                                                                                                                   | The dashboard TUI, the session viewer and live recorder, the WebUI, the Electron app and its tray                                                                                    |
| `extension` | The core, from the identity of the plugin worker or part that sent it (the Extension name, the publisher identity and signing key of its installed record, the part type and id). Never the plugin | A plugin's `ctx.intents.run`, and a click on a contributed widget's `intent` action                                                                                                  |
| `os`        | The URL handler (`ah-url-handler`, the Electron app's `open-url` and second-instance argv)                                                                                                         | A link in a browser, a mail client, a chat app, a terminal's clickable link, a document, any application. Agent Harbor cannot tell these apart reliably, so it treats them all alike |

- **Stated, never read.** No URL parameter can set or widen an origin. A link
  carrying a parameter the form does not define is refused, as
  [Handling-AH-URL-Scheme.md](Handling-AH-URL-Scheme.md) refuses one today.
- **`ah open <url>`** delivers with origin `os` ([D1](#decisions)):
  an agent in a session, a script or a hook can run it as easily as the user
  can, and a prompt-injected agent must not switch accounts unconfirmed.
- **A WebUI page.** The WebUI is a surface only for the pages Agent Harbor
  serves. HTML a plugin supplies (a `panel/web/frame`) is the plugin's: an
  `agent-harbor://` link in it reaches the layer with the plugin's Extension
  as its origin, never as `surface`.

## Deciding

| Form                                                     | `surface`                                  | `extension` with the grant | `extension` without | `os`                                       |
| -------------------------------------------------------- | ------------------------------------------ | -------------------------- | ------------------- | ------------------------------------------ |
| [Open a page](#open-a-page) (today's forms)              | runs                                       | runs                       | refused             | runs (today's behaviour)                   |
| `shared/<id>` whose grant resolves to `drive`            | runs                                       | runs                       | refused             | asks, naming the session and the grant     |
| [Open a session popup](#open-a-session-popup)            | runs                                       | runs                       | refused             | runs; asks when the key says `ask`         |
| [Switch a session's account](#switch-a-sessions-account) | asks, with the Switch Account confirmation | runs                       | refused             | asks, with the Switch Account confirmation |
| [Prepare an input command](#prepare-an-input-command)    | runs                                       | runs                       | refused             | asks                                       |
| `create?spec=…`                                          | its Create Flow Confirmation               | not offered                | refused             | its Create Flow Confirmation               |

- **Asking.** The confirmation is Agent Harbor's own: a modal in the surface
  the intent targets (the TUI dashboard, the app's window), never the browser.
  It names the origin ("A link from a browser or another app"), and states the
  action in Agent Harbor's terms, built only from parts the layer has validated:
  for example the session's description and the account to switch to, never
  text taken from the URL as it stands. Cancel is the default. The confirm
  button takes no input for the first 500 ms the dialog is shown, so a click
  or key meant for something else cannot confirm it. A confirmation not
  answered in 60 seconds is cancelled. While one confirmation from `os` is
  open, a further intent from `os` is refused and logged, so a page cannot
  stack dialogs. There is no "always allow" for `os` ([D2](#decisions)).
  With no surface to show it in (no viewer, no app), `ah open` asks on its own
  terminal under the same rules, and `ah-url-handler`, which has none, refuses
  with a notification (operator 2026-12-04,
  [Handling-AH-URL-Scheme.md AUL-AREQ5](Handling-AH-URL-Scheme.md#aul-areq5-a-confirmation-with-no-surface-to-show-it-in-asks-on-ah-opens-terminal-or-refuses)).
- **Refusing.** A refused intent runs nothing. The sender is told why when it
  can be told (an Extension gets a result code), and the refusal is logged
  with the origin, the form and the reason. A user-visible refusal from `os`
  is a notification naming the form, as the URL handler reports a malformed
  link today.
- **Audit.** Every intent that runs or is refused is logged with its origin,
  its form, the decision and, for an Extension, its identity. No query value
  is logged beyond the validated ids.
- **Revocation.** Revoking a grant narrows the Extension's envelope at once:
  its next intent of that form is refused. Each grant is revocable on its
  own in the Extension's `extensions.<name>.grants` record, and the core
  re-reads that record for every intent, so no decision outlives the grant
  it was made from (decided by the operator on 2026-11-25).

## Capabilities

An intent form is a capability named `intent.<form>`, with the scope the form
defines ([The first intent forms](#the-first-intent-forms)). It is one entry in
the versioned capability registry of
[Extensions.md § Capability-bearing parts and grants](Extensions.md#capability-bearing-parts-and-grants),
and follows its rules: canonical comparison, fail-closed unknown names,
required versus optional, grants recorded with their approver.

- **Requesting.** A UI plugin requests intent forms in its `ah-plugin.json`
  under `capabilities.intents`:

  ```json
  {
    "capabilities": {
      "intents": [
        {
          "form": "session.open-popup",
          "scope": { "sessions": "viewed" },
          "required": true,
          "reason": "Open the cost popup from the widget"
        },
        {
          "form": "input-command.prepare",
          "scope": { "commands": ["search"] },
          "required": false,
          "reason": "Search sessions from the widget"
        }
      ]
    }
  }
  ```

  The Extension's install adapter derives the `CapabilityRequest`s of each
  entry (`name` `intent.<form>`, the canonical `scope`, `required`, `reason`)
  for the `(ui_plugin, <part-id>)` part, where `ah-extensions` already
  validates each `ui_plugin`'s `ah-plugin.json`. A multi-valued scope becomes
  one request per value: `targets` and `commands` are each a `named` scope
  of one target or command id, and `sessions` is the `intent-sessions` scope
  (`viewed` or `any`, `any` covering `viewed`), so a widened request is a new
  or wider atom of the registry's lattice. `required` defaults to `false` and
  `reason` to empty. An unknown form, a scope the form does not define, an
  unknown key, a wrong type, or `sessions: "any"` without
  `capabilities.sessions` containing `"read"` fails the install closed.

- **Approving.** Install confirmation lists the intent forms with the plugin's
  other requests. The user approves, narrows or denies the optional ones; a
  required one denied leaves the plugin `grant-blocked`, as for any part.
- **Updating.** A candidate whose intent requests widen the plugin's envelope
  (a new form, or a wider scope) is a widened capability envelope under the
  update policies: `only-manual-update` and
  `auto-update-only-with-the-same-capabilities` keep it pending until a user
  approves it; `auto-update-always` extends the grant within the
  administrator's ceiling. A widened required form must be approved for the
  update to install; a widened optional one may be denied, and the update then
  installs without it.
- **Whose grant.** Decided by the operator on 2026-11-25: the grant the core
  checks for a plugin's intent is the effective grant of the installed
  Extension the plugin belongs to, from that Extension's
  `extensions.<name>.grants` record: approved at install, approved again
  when an update widens it under the update policies (EX18), and revocable
  per grant. Each plugin the server's plugin host runs is therefore linked to
  its installed Extension and that record; the server's two install paths
  (an Extension installed through `ah-extensions`, and a marketplace extra
  staged into the plugin host's plugin directory) are joined so that every
  hosted plugin has such a link. Until a plugin has the link, every intent it
  sends is refused with `not-granted`. The manifest's `capabilities.intents`
  is the request the install approves, never a grant: there is no fallback
  to it.
- **Using.** The plugin API gains `ctx.intents.run(url)`, which resolves to
  `{ ok: true }` or rejects with a code: `not-granted`, `invalid` (not a known
  form, or malformed), `unavailable` (the target surface or session is not
  there) or `refused` (the target refused it, for example a pinned session's
  account switch). On the wire it is a host-to-core request answered by the
  core ([D5](#decisions)); the shared tier is refused (`not-granted`), as
  for `sessions.read`, because the forms name tenant data. The host also
  refuses a URL that is not `agent-harbor://` or is longer than 2048 bytes,
  and a `viewer` that is not a viewer id (`invalid`), before it asks the core
  (Plugin-Framework.md § Plugin Protocol, protocol `1.5`).

## Input commands

The form that prepares an input command ([Prepare an input command](#prepare-an-input-command))
is the only link between intents and [Input-Commands.md](Input-Commands.md).
It opens an input box with text that starts with an input command's prefix
and leaves the cursor at its end, so the box shows that command's results as
if the user had typed it. It never selects a result and never submits. Its
scope is the set of command ids an Extension may prepare, so an Extension
cannot prefill an arbitrary prompt. It is usable once input commands are
implemented; until then the form is `unavailable`.

## The first intent forms

Each form's URL, what it does, and how each origin is decided. `<id>` is a
session id as Handling-AH-URL-Scheme.md validates it.

### Open a page

- **URLs.** The forms the URL handler accepts today that only show something:
  `agent-harbor://task/<id>`, `task/<id>?feedback=<feedback_id>`,
  `account-limits`, `shared/<session_id>?st=<token>[&host=<origin>]`, and
  `portal/<page>` once AUL-AREQ1 is approved.
- **Does.** What Handling-AH-URL-Scheme.md says each does.
- **Capability.** `intent.open-page`, scope `targets`: a subset of `task`,
  `account-limits`, `shared`, `portal`.
- **From `os`.** Runs, as today, except a `shared/<id>` link whose grant
  resolves to `drive`, which asks
  ([Joining a shared session to drive it](#joining-a-shared-session-to-drive-it)).

#### Joining a shared session to drive it

Decided by the operator on 2026-11-25 ([D4](#decisions)). A
`shared/<id>?st=<token>` link opens the session joiner, `ah session join`
([Session-Sharing.md § CLI/TUI — `ah session join`](Session-Sharing.md#clitui--ah-session-join)).
With a `drive` grant the joiner steers the agent directly, so from `os` it
must ask first.

- **What decides.** The grant the server resolves for the token, after
  intersecting it with the joiner's authority, is what counts. The link's
  `scope=` hint and `ah session join --mode` are hints and never decide it.
  `view` and `suggest` run from `os` as today: `view` only shows the session,
  and a `suggest` prompt reaches the agent only after the owner approves it.
- **When it asks.** The layer runs the form; the joiner resolves the token
  before it registers on the roster or enables the composer. When the
  resolved grant is `drive` and the intent's origin is `os`, the joiner shows
  the confirmation first, and joins only when the user confirms it. It is
  the confirmation of [Deciding](#deciding): Agent Harbor's own, Cancel the
  default, the 500 ms input delay and the 60-second timeout.
- **What it names.** The session, by its id and the description the resolved
  descriptor gives (the first line of its task prompt; absent for a redacted,
  external grant), the grant (`drive`: "your prompts will steer
  the agent directly"), the server origin it is reached at, and the origin
  of the link ("A link from a browser or another app"). Nothing is taken from
  the URL as it stands.
- **On cancel or timeout.** The joiner exits without joining: no join
  announcement, no roster entry, and the token is not used further. The
  refusal is logged as any `os` refusal is.
- **How the joiner knows the origin.** The layer starts the joiner (the
  tmux window the dashboard opens, or `ah open`'s hand-off) with the origin
  as an argument the URL cannot set, `--intent-origin os`. A joiner started
  without it, `ah session join <link>` typed by the user, is the user's own
  command (`surface`) and does not ask. Wherever a `shared/` link opens a
  view that can steer (the terminal joiner, or a WebUI or app page that
  enables a `drive` composer), the same confirmation comes before steering
  is enabled; a view that is read-only whatever the grant needs none.
- **Downgrading.** The confirmation also offers "Join read-only", which joins
  with `view`, as `ah session join --read-only` does.
- **No knob.** No configuration key lets a `drive` join from `os` run
  unconfirmed.

### Open a session popup

- **URL.** `agent-harbor://session/<id>/popup/<popup>`, `<popup>` one of
  `cost`, `context`, `account`, `version`.
- **Does.** Opens that popup of the session's status row
  ([Session-Viewer-Status-Bar.md § Popups](Session-Viewer-Status-Bar.md#popups))
  in the session viewer that shows the session; with none, opens the session's
  task page in the app with the matching panel of the WebUI parity design
  (WPAR-AREQ1 to WPAR-AREQ4). The task page's `?panel=` parameter names
  `cost`, `context` or `account`. The WebUI has no `version` popup, so a
  `version` link with no live viewer opens the task page with no popup: that
  is this link's defined fallback, and no popup is added for it.
- **Delivery.** A decided popup reaches the session's live viewers through the
  daemon's viewer registry (`ah session popup <id> <popup>`, or `ah session
switch-account <id> [--to <account>]` for Switch Account): the viewer most
  recently focused takes it, and the answer is `delivered` or `no-viewer`.
  `no-viewer` opens the task page with the matching `?panel=`: in the app when
  it is installed, else in the browser on a running WebUI, else nowhere, with a
  notification naming `ah tui` and `ah webui`; no WebUI is started for a link
  (operator 2026-12-04,
  [Handling-AH-URL-Scheme.md AUL-AREQ4](Handling-AH-URL-Scheme.md#aul-areq4-with-no-viewer-and-no-app-a-link-opens-in-a-running-webui-or-says-how-to-start-one)). The live
  viewers are `ah session view` (which registers, and shows the popup or the
  Switch Account confirmation with the account preselected; a viewer in a
  sandbox registers only when its sandbox profile allows it,
  [Sandbox-Profiles.md SBP-AREQ7](Sandbox-Profiles.md#sbp-areq7-whether-a-sandboxed-process-may-use-agent-harbors-own-surfaces-is-a-permission-of-its-profile)). The replay
  viewer is to register under the recording's session id; until it does, a
  popup for a replayed session falls back to the task page. `ah session attach`
  does not register: it is a terminal passthrough with no popup, so an intent
  for it always falls back to the task page. A `version` intent goes to a
  viewer like the other popups: the TUI viewers have the version popup
  (SVSB-AREQ12). Only the WebUI has none, so a `version` link with no live
  viewer opens the task page with no popup, as above.
- **Native confirmation.** In the desktop app, the confirmation from `os` is a
  native dialog whose Cancel is the default. The dialog cannot disable its
  confirm button, so a Confirm answer within the first 500 ms is refused and
  runs nothing; an answer after 60 s, or a dialog the platform closes at 60 s,
  is a timeout and runs nothing. A second intent from `os` while one is open is
  refused.
- **Capability.** `intent.session.open-popup`, scope `sessions`: `viewed`
  (only the session the widget's viewer shows, the session the plugin was
  told in `contribution/open`) or `any` (any session of the tenant the
  Extension may read; requires `sessions.read` too).
- **From `os`.** Runs with no confirmation by default, as the operator
  decided on 2026-11-25 ([D3](#decisions)): the popup only shows the
  session's data. The configuration key below turns the confirmation on.
  This is INT-AREQ4's one named exception.
- **Its configuration key.** `intents.from-links.session-popup`, a string,
  `"open"` (the default) or `"ask"`:

  ```toml
  [intents.from-links]
  session-popup = "ask"   # default "open"
  ```

  It is a [security-critical](Configuration.md#security-critical-keys-and-the-monotonic-policy-floor)
  key on the ladder `"open"` < `"ask"`: the effective value is the strictest
  any layer sets, so a layer can turn the confirmation on and none below a
  stricter one can turn it off. Its layer is the user's own file
  (`~/.config/agent-harbor/config.toml` and the other user locations of
  [Configuration.md § Locations](Configuration.md#locations-by-scope)), where
  `ah config set intents.from-links.session-popup ask` writes it. The system
  file and the account's managed file may set it too, and may pin it with
  `enforced`. A lower-trust layer (a repository's `.agents/config.toml` or
  `.agents/config.user.toml`, a workspace file, the environment, `--config`,
  the command line) may only make it `"ask"`; its `"open"` against a stricter
  value is ignored and reported by `ah config --explain-security`, because an
  agent in a session can write those layers. The URL handler, `ah open` and the Electron app
  read it each time a popup link arrives, so a change takes effect on the
  next link. It applies to `os` only: `surface` and `extension` are decided
  by the table above whatever it says.

### Switch a session's account

- **URL.** `agent-harbor://account/switch?session=<id>[&to=<account-id>]`,
  `<account-id>` 1 to 128 characters of `A-Z a-z 0-9 _ . : @ -` after
  decoding (an agent-qualified account such as `claude:work` is one).
- **Does.** Switches the session's provider account
  ([Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md)
  § Operator-initiated switch), to `to` when given and the picker's
  recommendation otherwise. A pinned session refuses it, as Switch Account
  does.
- **Capability.** `intent.account.switch`, scope `sessions`: `viewed` or
  `any`.
- **From `surface`.** Opens Switch Account's confirmation with `to`
  preselected (SVSB-AREQ7); the switch runs when the user confirms.
- **From `extension` with the grant.** Switches at once, no confirmation.
- **From `os`.** Opens the same Switch Account confirmation in Agent Harbor's
  UI, naming the link as its origin.

### Prepare an input command

- **URL.** `agent-harbor://input-command/prepare?surface=launcher|palette&text=<text>`,
  `<text>` percent-encoded UTF-8 of at most 512 bytes after decoding, starting
  with `/` and an input command's id, with no control characters.
- **Does.** Opens that surface's input box showing `<text>`
  ([INT-AREQ6](#int-areq6)). `palette` is the command palette of the session
  viewer that has focus, else of the dashboard.
- **Capability.** `intent.input-command.prepare`, scope `commands`: the command
  ids the Extension may prepare.
- **From `os`.** Asks, showing the text exactly as it will be typed.

### Refused from `os`

None of the first forms is refused from `os`: each can be shown exactly in a
confirmation. A later form whose effect a confirmation cannot state exactly
(for example one whose payload would run as an agent prompt with no review
step) is refused from `os`, and is specified as such when it is added.

## A status row widget's `intent` action

The action of [Session-Viewer-Status-Bar.md § Contributed widgets](Session-Viewer-Status-Bar.md#contributed-widgets)
gains a fourth kind: `{ "kind": "intent", "url": "agent-harbor://..." }`.

- The viewer takes the action only when the URL parses as one of the
  [first intent forms](#the-first-intent-forms) and is at most 2048 bytes;
  otherwise the widget has no action, as for a link of another scheme.
- A click sends the intent to the layer with the widget's Extension as the
  origin ([INT-AREQ7](#int-areq7)); the layer, not the viewer, decides. The
  viewer posts `{ contributionId, viewer, url }` to
  `POST /api/v1/plugin/intent`, authorized and tenant-stamped as its
  `contribution/open` is; the core decides it as it decides the plugin's own
  `intent/run`, with the plugin of `contributionId` as the origin and the
  viewer named, and answers with the `intent/result` params. A `not-granted`
  answer shows the notice of INT-AREQ7 in the relay notice's place for 10
  seconds; any other refusal is logged.
- On the wire it is `slot/upsert`'s `action` with a new `kind` and `url`, an
  additive minor of the Plugin Protocol when it is implemented.

## Where the layer runs

- **One resolver.** A Rust library parses an intent URL into a typed intent,
  takes the origin from its caller, and returns `run`, `ask` or `refuse` with
  the reason. The URL handler, `ah open`, the TUI, the session viewer and the
  server use it. The Electron app uses the same table, mirrored and tested
  against the same cases, as its protocol handler mirrors the URL forms today.
- **Extension intents.** The plugin host forwards `ctx.intents.run` and widget
  clicks to the core, tagged with the worker's tenant. The core resolves the
  Extension's identity from its installed record and checks the effective
  grant in that Extension's `extensions.<name>.grants` record (see
  [Capabilities](#capabilities), "Whose grant"); a `hello` manifest never
  grants an intent.
- **Dispatch.** A decided intent is handed to the surface that shows its
  target. A session popup or an account switch from an Extension goes by the
  scope its grant was decided for (authoritative, operator decision of
  2026-11-29):
  - `viewed`, an intent from a viewer's own widget about the session that
    viewer shows: the server sends the decided intent back to that viewer over
    the per-viewer plugin-frame stream it already reads (the viewer routing of
    M9b part 1, Plugin-Framework.md § Per-viewer slot content). No new
    connection is opened.
  - `any`, an intent about another session of the tenant: the server sends the
    decided intent down the reverse stream of the device that runs that session,
    the session's origin, as it routes a prompt or a Manager decision (the daemon-channel
    kind `viewerIntent`, [REST-Service/API.md](REST-Service/API.md), Auto-Daemonization.md
    § "Daemon as local proxy", item 6). The origin's daemon delivers it to the live
    viewers of that session through its viewer registry
    ([Handling-AH-URL-Scheme.md § Intent delivery to session viewers](Handling-AH-URL-Scheme.md#intent-delivery-to-session-viewers-proposed))
    and answers `delivered` or `no-viewer`. The server answers the Extension
    `ok` for `delivered`, and `unavailable` with the reason for `no-viewer`, for no
    reverse stream from that origin, and for a session this server runs itself, which
    has no origin daemon to route it through (not built). Amendment 2026-12-01 (M9h):
    an Extension's intent opens no page itself, so the task-page fallback above applies
    to the intent links the app opens, not to Extension intents, whose `no-viewer` is
    `unavailable`.

## Testing strategy

- The resolver: every form, each origin, granted and not, against the
  decision table; every malformed URL of Handling-AH-URL-Scheme.md's refusal
  list; a URL trying to name its origin.
- End to end from `os`: the real URL handler given an action link shows the
  confirmation and changes nothing on cancel, on timeout, or while a second
  link arrives.
- The session popup from `os`: a popup link opens the popup with no
  confirmation by default, and asks with `intents.from-links.session-popup =
"ask"` in the user's file; `"open"` in a repository's
  `.agents/config.toml` does not turn that off and is reported by
  `ah config --explain-security`.
- A `drive` join from `os`: against a server that resolves the token to
  `drive`, the joiner asks and names the session and the grant; on cancel or
  timeout no join announcement is emitted and no roster entry appears; on
  confirm it joins and steers. A `view` and a `suggest` link join with no
  confirmation, and a `scope=drive` hint on a `view` token does not make it
  ask.
- End to end from an Extension: a fixture Extension granted one form runs it
  from a widget click and is refused the other; an update widening its
  request stays pending under each policy as Extensions.md says.

## Decisions

Decided by the operator on 2026-11-25, on review of the draft. No decision
is open.

| #   | Question                                                                                                                                          | Decision                                                                                                                                                                                                                                             |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| D1  | Which origin does `ah open <url>` have?                                                                                                           | `os`: an agent or a script can run it as easily as the user.                                                                                                                                                                                         |
| D2  | Should a confirmation from `os` offer "allow this form from links for an hour"?                                                                   | No. `create?spec=` keeps the per-site trust rule it has.                                                                                                                                                                                             |
| D3  | Opening a session popup from `os` only shows something. Run it unconfirmed like today's forms?                                                    | Yes, by default: a configuration key, `intents.from-links.session-popup`, turns a confirmation on ([Open a session popup](#open-a-session-popup)). It is INT-AREQ4's one named exception.                                                            |
| D4  | `shared/<id>` with a `drive` grant joins a session to steer it, yet runs unconfirmed today. Ask for it?                                           | Yes, from `os`, in this layer: the joiner asks in Agent Harbor's UI, naming the session and the grant, before it joins to drive ([Joining a shared session to drive it](#joining-a-shared-session-to-drive-it)). `view` and `suggest` are unchanged. |
| D5  | The plugin's request: a new `intent/run` and `intent/result` pair (an additive protocol minor), or `ctx.intents.run` only through a widget click? | The request pair, so a panel can run intents too; the widget action uses the same path.                                                                                                                                                              |
| D6  | Place this in Handling-AH-URL-Scheme.md instead?                                                                                                  | A separate spec: intents also come from Extensions and surfaces, which the URL handler never sees.                                                                                                                                                   |
