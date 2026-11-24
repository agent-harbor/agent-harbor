---
title: Intents
status: proposed
last_updated: 2026-11-24
---

# Intents

> **Status:** ☐ Proposed, drafted 2026-11-24 for the operator's review from
> the operator's decisions of 2026-11-23. Nothing here is implemented. The
> requirements below become authoritative only when the operator approves
> them ([Spec-Driven-Development](../ah-lib/guides/Spec-Driven-Development.md#authoritative-requirements-vs-design)).
> The choices still open are in [Open decisions](#open-decisions).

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

All proposed (2026-11-24), pending the operator's approval.

<a id="int-areq1"></a>

### INT-AREQ1: Every intent carries its origin, and the layer decides by origin

☐ Proposed. An intent's origin is one of: an **Agent Harbor surface**; an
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

☐ Proposed. An intent from an Agent Harbor surface runs. Where the surface
already asks before an action, it keeps asking: Switch Account still shows its
confirmation (SVSB-AREQ7). _Why_: Agent Harbor's own UI acts for the user who
operates it. _Observed_: a click on a session's popup link in the dashboard
opens the popup with no extra prompt.

<a id="int-areq3"></a>

### INT-AREQ3: An Extension runs the forms it holds a grant for, and only those

☐ Proposed. An intent from an Extension runs with no confirmation when the
Extension holds a grant for that form, for the scope the intent needs. With
no such grant the intent is refused: nothing runs, the Extension is told
`not-granted`, and the refusal is logged. No confirmation is offered instead
of a missing grant. _Why_: an Extension's UI must not be crippled by prompts,
and the install-time approval is where the user decides. _Observed_: an
Extension granted `intent.session.open-popup` opens a session's cost popup
from its widget with one click; one without the grant opens nothing.

<a id="int-areq4"></a>

### INT-AREQ4: From the OS URL handler, only today's open-a-page forms run unconfirmed

☐ Proposed. From the OS URL handler, the forms that only open a page and that
the handler accepts today ([Open a page](#open-a-page)) run as they do today.
Every other form asks for confirmation in Agent Harbor's own UI before it
runs. A form whose effect cannot be shown exactly in a confirmation is refused
from this origin. _Why_: a web page can fire `agent-harbor://` links with only
the browser's prompt in the way, so an action must never run unconfirmed
from a link. _Observed_: a link to `agent-harbor://account/switch?...` in a
web page opens Agent Harbor's Switch Account confirmation, and nothing changes
until the user confirms it there.

<a id="int-areq5"></a>

### INT-AREQ5: Intent forms are Extension capabilities

☐ Proposed. Each intent form an Extension may send is a capability in the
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

☐ Proposed. One intent form opens an input box (the launcher or the command
palette) with an input command and its argument already typed, for example
`/search migration retry`. Nothing runs until the user acts in the box.
_Why_: Extensions and links can then lead the user to a command without
running it for them. _Observed_: the form with `text=/search migration retry`
opens the launcher showing that text and its first results; Escape closes it
and nothing happened.

<a id="int-areq7"></a>

### INT-AREQ7: A status row widget's click can run an intent

☐ Proposed. A contributed status row widget may declare the action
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
- **`ah open <url>`** delivers with origin `os` (proposed, [D1](#open-decisions)):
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
| [Open a session popup](#open-a-session-popup)            | runs                                       | runs                       | refused             | asks                                       |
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
  stack dialogs. There is no "always allow" for `os` ([D2](#open-decisions)).
- **Refusing.** A refused intent runs nothing. The sender is told why when it
  can be told (an Extension gets a result code), and the refusal is logged
  with the origin, the form and the reason. A user-visible refusal from `os`
  is a notification naming the form, as the URL handler reports a malformed
  link today.
- **Audit.** Every intent that runs or is refused is logged with its origin,
  its form, the decision and, for an Extension, its identity. No query value
  is logged beyond the validated ids.
- **Revocation.** Revoking a grant narrows the Extension's envelope at once:
  its next intent of that form is refused.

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

  The Extension's install adapter derives one `CapabilityRequest` per entry
  (`name` `intent.<form>`, the canonical `scope`, `required`, `reason`) for
  the `(ui_plugin, <part-id>)` part, where `ah-extensions` already validates
  each `ui_plugin`'s `ah-plugin.json`. An unknown form, or a scope the form
  does not define, fails the install closed.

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
- **Using.** The plugin API gains `ctx.intents.run(url)`, which resolves to
  `{ ok: true }` or rejects with a code: `not-granted`, `invalid` (not a known
  form, or malformed), `unavailable` (the target surface or session is not
  there) or `refused` (the target refused it, for example a pinned session's
  account switch). On the wire it is a host-to-core request answered by the
  core ([D5](#open-decisions)); the shared tier is refused, as for
  `sessions.read`, because the forms name tenant data.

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
- **From `os`.** Runs, as today.

### Open a session popup

- **URL.** `agent-harbor://session/<id>/popup/<popup>`, `<popup>` one of
  `cost`, `context`, `account`, `version`.
- **Does.** Opens that popup of the session's status row
  ([Session-Viewer-Status-Bar.md § Popups](Session-Viewer-Status-Bar.md#popups))
  in the session viewer that shows the session; with none, opens the session's
  task page in the app with the matching panel of the WebUI parity design
  (WPAR-AREQ1 to WPAR-AREQ4).
- **Capability.** `intent.session.open-popup`, scope `sessions`: `viewed`
  (only the session the widget's viewer shows, the session the plugin was
  told in `contribution/open`) or `any` (any session of the tenant the
  Extension may read; requires `sessions.read` too).
- **From `os`.** Asks: it is not one of today's forms.

### Switch a session's account

- **URL.** `agent-harbor://account/switch?session=<id>[&to=<account-id>]`.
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
gains a fourth kind, proposed: `{ "kind": "intent", "url": "agent-harbor://..." }`.

- The viewer takes the action only when the URL parses as one of the
  [first intent forms](#the-first-intent-forms) and is at most 2048 bytes;
  otherwise the widget has no action, as for a link of another scheme.
- A click sends the intent to the layer with the widget's Extension as the
  origin ([INT-AREQ7](#int-areq7)); the layer, not the viewer, decides.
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
  Extension's identity from its installed record and checks the grant, as it
  checks `sessions.read` against the tenant's `hello`.
- **Dispatch.** A decided intent is handed to the surface that shows its
  target, through the delivery paths Handling-AH-URL-Scheme.md specifies.

## Testing strategy

- The resolver: every form, each origin, granted and not, against the
  decision table; every malformed URL of Handling-AH-URL-Scheme.md's refusal
  list; a URL trying to name its origin.
- End to end from `os`: the real URL handler given an action link shows the
  confirmation and changes nothing on cancel, on timeout, or while a second
  link arrives.
- End to end from an Extension: a fixture Extension granted one form runs it
  from a widget click and is refused the other; an update widening its
  request stays pending under each policy as Extensions.md says.

## Open decisions

| #   | Question                                                                                                                                          | Proposed                                                                                           |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------- |
| D1  | Which origin does `ah open <url>` have?                                                                                                           | `os`: an agent or a script can run it as easily as the user.                                       |
| D2  | Should a confirmation from `os` offer "allow this form from links for an hour"?                                                                   | No. `create?spec=` keeps the per-site trust rule it has.                                           |
| D3  | Opening a session popup from `os` only shows something. Run it unconfirmed like today's forms?                                                    | Ask: the operator's rule admits only today's forms, and the popup shows spending data.             |
| D4  | `shared/<id>` with a `drive` grant joins a session to steer it, yet runs unconfirmed today. Ask for it?                                           | Keep today's behaviour here; raise it as its own issue against Session-Sharing.md.                 |
| D5  | The plugin's request: a new `intent/run` and `intent/result` pair (an additive protocol minor), or `ctx.intents.run` only through a widget click? | The request pair, so a panel can run intents too; the widget action uses the same path.            |
| D6  | Place this in Handling-AH-URL-Scheme.md instead?                                                                                                  | A separate spec: intents also come from Extensions and surfaces, which the URL handler never sees. |
