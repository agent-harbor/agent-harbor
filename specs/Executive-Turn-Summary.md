# GUI Styles and the Executive Turn Summary

<!-- cspell:words definiton diffstat -->

> **Status:** ◐ Partly implemented (requested by the operator, 2026-11-23).
> Built in the WebUI: the four GUI styles (ETS-AREQ1), the `[[E] GUI]` control
> (`GuiStyleControl`, ETS-AREQ2), Save as default (ETS-AREQ3) and the
> Executive display in the feed (ETS-AREQ9) — with a placeholder: the turn's
> own closing prose stands for the summary (FST-B-19). ☐ Not built yet: the
> Manager invocation and its HTML contract, storage and fallbacks (ETS-AREQ4..8,
> 10..12), the TUI Executive style (ETS-AREQ13), style rules and their
> personal settings (ETS-AREQ14..16; no Settings section exists for them) and
> the TUI style picker (ETS-AREQ17, 18). Amends the verbosity knob of
> [Activity-Feed-Presentation.md → AFP-AREQ4](Activity-Feed-Presentation.md#afp-areq4-gui-styles-executive-compact-detailed-full)
> (its levels become the four **GUI styles**) and the view switch of
> [WebUI-Task-Details-Page.md → TDP-AREQ24](WebUI-Task-Details-Page.md#tdp-areq24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons).
> Adds one Manager invocation to
> [Manager-Agent-Invocations.md](Manager-Agent-Invocations.md) and a GUI
> style picker to the Agent Activity view's status row
> ([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md)). The style,
> the rules and each style's behaviour are the user's personal
> configuration (ETS-AREQ15). Everything not
> quoted from the operator was decided by the spec-writing agent and is
> marked "(default; the operator may revise)" where it is a number or a
> threshold.

## Why

The operator, 2026-11-23, verbatim:

> "Let's assign labels to the GUI styles - Executive, Compact (cross-event
> coalescing), Detailed, Full. The GUI button will be drawn like [GUI [E]]
> where the E is a nested slightly tinted box which when clicked shows the
> popup menu for selecting the GUI style. We'll be changing the definiton of
> the Executive style as well. When the executive style is used, the main
> manager will be told to render an HTML executive summary for the task. It
> will be hinted about the current whereabouts of the user and the device the
> user is most likely going to use to read the content, how busy the user is,
> etc (the spec already details to some extent how we model the user). The
> content should be responsive and it would be displayed as the last message
> in feed with an expandable row at the bottom that can be used to expand
> everything that happened during the turn. Like with the feedback requests,
> we should offer some standard styles and guidelines for writing the
> executive summary contents. A related spec here is the milestone files'
> executive summary field which can potentially used for the same purpose in
> sessions working on milestones files (but care should be taken, I think the
> manager should still have a say when deciding which executive summary to
> use - the one in the milestone file may not be relevant for the particular
> reason the turn ended and now requires user input)."

## Terms

- **GUI style**: how much of a session's activity the GUI feed (and the TUI's
  Agent Activity view) shows. It was called the _verbosity level_.
- **Turn**: the agent's work from one user (or Manager) message to the point
  where it stops. A turn **needs the user** when it ends in the
  `waiting_on_operator` state, which is exactly when it becomes an inbox item
  ([Inbox-Prioritization.md → Inbox Items](Inbox-Prioritization.md#inbox-items)):
  an ended turn awaiting the user, a blocked question, a permission gate, an
  approval, a login or a budget approval. A turn end with background work in
  flight is not a wait and does not need the user.
- **Turn id**: the inbox item's id, the session and the time of the turn's
  first park.
- **Executive summary** (of a turn): the HTML report this spec defines. It is
  a different thing from a plan's one-line `:executive_summary:`
  ([Milestones-Files.md](Milestones-Files.md#document-level-properties)),
  called the **plan summary** below.
- **Main manager**: the operator's point of contact, the fleet manager
  ([Manager-Agent.md → Manager Roles](Manager-Agent.md#manager-roles)). It
  owns the invocation; ETS-AREQ5 says where it runs.

## ETS-AREQ1: Four GUI styles

The knob has four named styles. They replace the numbered verbosity levels
outright: nothing of this has shipped, so no old name, number, key or URL
value is kept or mapped (operator, 2026-11-23: "No need for backwards
compatibility. We haven't shipped any of this even internally yet").

| Style         | Initial | Shows                                                                                                                                                                                                                |
| ------------- | ------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Executive** | E       | the user's messages; for a turn that needs the user, its executive summary (ETS-AREQ9) as the turn's last message; for any other turn, its last agent message and its tool work as one line; questions as everywhere |
| **Compact**   | C       | messages; consecutive tool activity coalesced across kinds (below); outputs and thoughts shortened; technical events hidden                                                                                          |
| **Detailed**  | D       | every tool call on its own row; longer outputs; thoughts in full; `· N hidden ·` markers                                                                                                                             |
| **Full**      | F       | technical events inline as quiet rows; full outputs                                                                                                                                                                  |

- **Default style.** Compact.
- **Compact and cross-event coalescing.** The Default level this replaces
  coalesced a run of one kind (`Read 4 files`) and merged the events of one fact (AFP-AREQ3,
  AFP-AREQ3b). What it did not do was name a run of _mixed_ kinds: such a run
  read `Used 5 tools · Read ×2, Grep, Edit, Bash`. In Compact a mixed run is
  titled by its kinds, in the order each kind first appears, with the phrases
  of the per-turn work line (`summary.parts` in
  `assets/activity-presentation.json`): `Read 3 files, ran 5 commands,
searched 2 times`, as Claude Code does. A run is still broken by the
  AFP-AREQ3 rules (a message, a failure, a question, a sub-agent's start, a
  gap).
- **The work line.** A turn's work in one line
  (`Worked 2m · read 6 files · ran 4 commands`) is, in Executive, the
  label of a turn that has no executive summary by design (it did not need
  the user), and the work line of the expandable row (ETS-AREQ9).
- _Observed by:_ a unit test over the presentation table that the four
  styles have these names and initials in this order; a snapshot test over
  each recording (AFP-AREQ6) that at Compact no row reads `Used N tools` and
  a mixed run reads its kinds; a story per style.

## ETS-AREQ2: The `[[E] GUI]` control

The operator: "The GUI button will be drawn like [GUI [E]] where the E is a
nested slightly tinted box which when clicked shows the popup menu for
selecting the GUI style."

- **Look.** The view switch's GUI choice reads a small box nested inside
  the same segment followed by `GUI`. ✓ Amended (the operator, 2026-11-24: "In the [GUI [C/E/etc]] button, let's move the [C/E/etc] part in front of the label"; built): the box, first drawn after the label, sits in front of
  it. The box holds the current style's
  initial (`E`, `C`, `D` or `F`) and is tinted slightly: the brand color at
  a low alpha over the segment's fill, in both themes, with the segment's
  radius reduced to fit. It replaces the level glyph and the chevron of
  AFP-AREQ4's 2026-11-21 amendment. The box's hit target is at least
  24 × 24 px even where it is drawn smaller.
- **Two targets.** Clicking `GUI` switches the center view to the GUI, as
  today. Clicking the box opens the **GUI style** menu, anchored to the box
  on the shared popup surface. Choosing a style from the menu while TUI or
  LLM is shown also switches to GUI.
- **The menu.** A header `GUI style` with the key `⌥V` / `Alt+V cycles`;
  the four styles as radio items, each with its initial, its name and a
  one-line description, the current one checked; a separator; **Save as
  default** (ETS-AREQ3), **Edit rules…** and **Customize styles…**
  (ETS-AREQ15). The menu is reachable and navigable from the
  keyboard (Arrow keys on the box open it, Esc closes it and returns focus
  to the box).
- **The key.** `Alt+V` (`⌥V`) still cycles the styles, Executive → Compact →
  Detailed → Full → Executive, from any view of the page, and shows the GUI.
- **Accessible names.** The box is a `button` with `aria-haspopup="menu"`,
  the name `GUI style: Executive` (the current style) and the tooltip
  `GUI style: Executive (⌥V cycles)`.
- **Squeezed card.** The box is never dropped from the row (TDP-AREQ24's drop
  order drops the indicator group, not the view switch).
- _Observed by:_ a component test that a click on `GUI` changes the view and
  not the style, a click on the box opens the menu, choosing `Detailed`
  closes it and the box then reads `D`; a test that `Alt+V` from LLM
  shows the GUI at the next style; a Playwright test at a 360 px card width
  that the box's bounding box is at least 24 × 24 px and inside the GUI
  segment.

## ETS-AREQ3: Save as default

- **Scope of a change.** As in AFP-AREQ4: a style chosen with the menu or
  the key holds for this session's view until it is closed. The user's
  style rules (ETS-AREQ14) sit between that choice and the saved default.
- **Save as default** writes the style to the user's **personal
  configuration** (ETS-AREQ15) as `ui.activity.style`: one of `executive`,
  `compact`, `detailed`, `full`. The server reads it there, since Executive
  makes the server do work when a turn ends (ETS-AREQ4). The browser keeps a
  copy under the local key `ah.ui.activity.style` so the page renders before
  the configuration arrives. The item is disabled, with a check, while the
  current style is the saved one.
- **Environment layer.** The URL parameter `?style=compact` for a page,
  `AH_UI_ACTIVITY_STYLE` for the TUI. The state is serialized by name
  everywhere (`data-style="compact"`, stories' args).
- _Observed by:_ a test that Save as default writes `ui.activity.style` to
  the personal configuration and nothing else; a test that `?style=full`
  opens the page in Full without saving it.

## ETS-AREQ4: When the manager is asked

The operator: "When the executive style is used, the main manager will be
told to render an HTML executive summary for the task."

- **The trigger.** Confirmed by the operator (2026-11-23): "Only when the
  turn needs me". A turn that **needs the user** ends (Terms), and the
  user's **effective style** for that session is Executive. The effective
  style is Executive when any of these holds at the moment the turn parks:
  - the saved `ui.activity.style` is `executive`; or
  - a WebUI or TUI view of the session is open in Executive (each view
    reports its style with its presence, ETS-AREQ6); or
  - one of the user's style rules giving Executive matches the reader
    hints (ETS-AREQ14).
- **Not every turn end.** A turn that does not need the user (it continues
  on a Manager's message, or ends with background work in flight) gets no
  executive summary (default; the operator may revise). Reason: such a turn
  is read, if at all, as part of a later one, and a summary per turn would
  multiply the cost of an autonomous campaign by its turn count. Executive
  shows it as one line (ETS-AREQ1). The personal setting
  `ui.activity.executive.trigger` (`waiting` | `every-turn`, default
  `waiting`; ETS-AREQ16) offers the other choice.
- **One per turn.** A turn has at most one executive summary that the
  system asked for. The Manager answering the item later, or the item
  leaving the inbox, does not remove it.
- **Switching style mid-session.**
  - Switching to Executive while the session's latest turn waits on the
    user, with no summary, asks for one for that turn, after the style has
    stayed Executive for 2 s (default; the operator may revise), so that
    cycling through with `Alt+V` costs nothing.
  - Older turns are not summarized automatically. Each shows a quiet
    **Write executive summary** action (ETS-AREQ12).
  - Switching away from Executive cancels nothing: a summary in progress
    completes and is kept, since it is a durable record.
- **No tokens to render a screen.** FM-AREQ11 and
  [WebUI-PRD.md → No LLM-Generated Screens](WebUI-PRD.md#no-llm-generated-screens)
  allow tokens only for a durable artifact. The executive summary is one: it
  is written once per turn, when the turn parks, stored with the session
  (ETS-AREQ8) and shown from storage to every later viewer. Opening,
  re-rendering or scrolling a view never writes one; only the trigger above
  and the explicit action of ETS-AREQ12 do.
- _Observed by:_ a server test that a park of a session whose user has
  `ui.activity.style = executive` starts exactly one invocation, a park with
  `compact` and no Executive view starts none, and a turn end with a running
  sub-agent starts none; a component test that `Alt+V` passing through
  Executive within 2 s starts nothing.

## ETS-AREQ5: The invocation and its instruction

A new Manager invocation, **Turn executive summary**, with the prompt
template `manager/Write-Executive-Turn-Summary.md`
([Manager-Agent-Invocations.md → Turn executive summary](Manager-Agent-Invocations.md#-turn-executive-summary)).

- **Where it runs** (confirmed by the operator, 2026-11-23: "Campaign mgr
  if any"). The main manager owns it. Like the Draft answer, it
  runs in a short-lived fork, so the writing does not spend the manager's
  context: a fork of the session's **campaign manager** when the session has
  one (it knows the campaign), else a journal-seeded event fork of the
  **fleet manager** (FM-AREQ25) given the session's record. A workspace
  with no configured Manager gets no executive summaries; its Executive
  style falls back as ETS-AREQ12 says.
- **Same moment as the other park-time work.** The invocation starts when
  the item enters the inbox, the moment the Summary refresh and the Draft
  answer use, because the session's cache is warmest then. When both are
  due for the same item they run in one fork, and the draft (if any) is
  available to the summary.
- **Injected context.** The turn's record from its first event to its park
  (as the Compact rows plus the agent's last message, not the raw events;
  the fork reads more with `ah session` commands when it needs to); why the
  turn ended (the inbox item's kind, its question and options); the
  session's `ah session status`; the plan path, the plan summary with the
  time it last changed, and the current milestone; the operator's recent
  messages to this session; the reader hints (ETS-AREQ6); the kit's
  reference and the templates (ETS-AREQ10); the budgets (ETS-AREQ12).
- **Desired outcome.** A published summary (ETS-AREQ8) that passes the
  checker (ETS-AREQ7), chosen from a standard template or justified as
  custom, and the milestone decision of ETS-AREQ11 recorded.
- **Tools.** `ah agent executive-summary check <dir>` runs the sanitizer and
  the budget lint and prints every violation; `ah agent executive-summary
publish <dir> --turn <id>` stores it. The fork never writes the store
  directly.
- _Observed by:_ a test that the template renders with every variable
  filled; a scenario test (`tests/scenarios/`) of a parked session whose
  fork publishes a summary that the feed then shows.

## ETS-AREQ6: The reader hints, from the existing user model

The operator: the manager "will be hinted about the current whereabouts of
the user and the device the user is most likely going to use to read the
content, how busy the user is, etc (the spec already details to some extent
how we model the user)."

The hints are one JSON block, `{{READER_HINTS}}`, computed deterministically
by the server from signals the specs already define. A field whose source
is missing is `"unknown"`, never guessed. The writer is told to write for
the most constrained likely reader when a field is unknown.

| Hint          | Values                                                                      | Computed from (existing)                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| ------------- | --------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `surface`     | `webui` · `tui` · `editor:<client>` · `chat:<network>` · `push` · `unknown` | the client where the user was last active: a WebUI or TUI viewer's activity ([WebUI-Terminal-Size.md → TSIZE-AREQ2, 3](WebUI-Terminal-Size.md#tsize-areq2-every-viewer-reports-its-grid-and-whether-it-is-active-statusproposed)); the UI broker's `active_client.client_type` ([CLI/agent-ui.md](CLI/agent-ui.md)); `PresenceTracker.active_channel` and `last_seen_channel` ([Notification-Routing.md → Presence-Aware Resolution](Notification-Routing.md#presence-aware-resolution)) |
| `device`      | `desktop` · `phone` · `unknown`                                             | only `chat:*` and `push` imply `phone`; a WebUI viewer's device is **not** modelled today (gap G2); otherwise `unknown`                                                                                                                                                                                                                                                                                                                                                                  |
| `viewport`    | `{width, height}` in CSS px, or `unknown`                                   | not modelled for the WebUI (gap G2); a TUI viewer's grid `cols × rows` is (TSIZE-AREQ2) and is given as `{cols, rows}`                                                                                                                                                                                                                                                                                                                                                                   |
| `presence`    | `active` · `idle` (with minutes) · `offline` · `unknown`                    | the UI broker's `presence_status` and `idle_seconds`, a viewer's activity, `PresenceTracker.idle_since`                                                                                                                                                                                                                                                                                                                                                                                  |
| `quiet_hours` | `true` · `false`                                                            | `[communication.quiet_hours]` ([Communication-Channels.md](Communication-Channels.md))                                                                                                                                                                                                                                                                                                                                                                                                   |
| `busyness`    | `light` · `moderate` · `heavy`, with the figures below                      | the autonomy telemetry of FM-AREQ30: `{{OPERATOR_RESPONSE_LATENCY}}` and `{{CONCURRENT_USER_SESSIONS}}`; the number of items in the user's inbox. Band: `heavy` when the inbox holds ≥ 8 items or the median response latency is ≥ 30 min, `light` when ≤ 2 items and ≤ 5 min, else `moderate` (defaults; the operator may revise)                                                                                                                                                       |
| `familiarity` | `familiar` · `unfamiliar`                                                   | the operator's last interaction with this session ([Inbox-Prioritization.md → The Operator's Memory of a Session](Inbox-Prioritization.md#the-operators-memory-of-a-session))                                                                                                                                                                                                                                                                                                            |
| `local_time`  | ISO time in the user's timezone                                             | the user profile's timezone (the `time_of_day` matcher's source)                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `whereabouts` | always `unknown` today                                                      | not modelled (gap G1)                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |

- **Device class for the budgets.** The writer picks the length budget of
  ETS-AREQ10 by `device`: `phone`, `desktop`, or, when `unknown`, `phone`
  for the part above the fold and `desktop` for the whole.
- **New signal this spec needs.** A WebUI page reports, with the activity
  it already reports for TSIZE-AREQ2, its viewport size, its primary pointer
  (`coarse` | `fine`) and its GUI style. That gives `device`, `viewport`
  and the Executive views of ETS-AREQ4. It is listed under gap G2 because
  none of it exists yet.
- **Privacy.** The hints are given to the writer only; they are not stored
  in the summary, and its metadata records only their digest (ETS-AREQ8).
- _Observed by:_ a unit test of the hints function over fixtures: a user
  active in a WebUI tab, a user whose last activity is a Telegram message
  (`device: phone`), a user in quiet hours, a user with 10 waiting items
  (`heavy`), and a user with no signals (all `unknown`).

## ETS-AREQ7: The output contract

**Choice: a sanitized HTML subset rendered inline, not a sandboxed iframe.**
Feedback forms use an iframe because they run the agent's scripts and post
answers back ([Agent-Feedback.md → Iframe rendering](Agent-Feedback.md#iframe-rendering-and-the-postmessage-protocol)).
An executive summary needs neither, and the feed needs things an iframe
makes hard:

- the row's height must be known to the virtualized feed without a resize
  protocol (a script-less sandboxed iframe cannot report its height);
- the feed's search, text selection, copy and the clickable identifiers
  ([Clickable-Identifiers.md](Clickable-Identifiers.md)) must work in it;
- the theme must follow the page at once, without a message round trip;
- one iframe per turn in a long session is costly;
- the TUI must render the same content (ETS-AREQ13), which a DOM subset
  allows and arbitrary HTML does not.

Without scripts, the risk an iframe contains is markup and CSS, which the
sanitizer removes. The summary renders inside a shadow root, so the kit's
stylesheet and the page's styles do not leak into each other.

- **Allowed elements.** `section`, `header`, `footer`, `h2`–`h4`, `p`,
  `ul`, `ol`, `li`, `dl`, `dt`, `dd`, `strong`, `em`, `code`, `pre`, `kbd`,
  `br`, `hr`, `blockquote`, `a`, `table`, `thead`, `tbody`, `tr`, `th`,
  `td`, `caption`, `details`, `summary`, `figure`, `figcaption`, `img`,
  `meter`, `progress`, `time`, `span`, `div`, and inline `svg` limited to
  `svg`, `g`, `path`, `rect`, `circle`, `line`, `polyline`, `polygon`,
  `text`, `tspan`, `title`.
- **Allowed attributes.** `class` (kit classes only, prefix `ah-x-`),
  `title`, `alt`, `aria-label`, `aria-describedby`, `role` (from a short
  list), `colspan`, `rowspan`, `datetime`, `open`, `value`, `min`, `max`,
  `low`, `high`, `optimum`, `width`, `height`, `href` and `src` (below),
  and the SVG geometry attributes (`d`, `x`, `y`, `cx`, `cy`, `r`, `x1`,
  `y1`, `x2`, `y2`, `points`, `viewBox`, `transform`).
- **Removed.** `script`, `style` elements and attributes, event handler
  attributes, `iframe`, `object`, `embed`, `form` and every control,
  `link`, `meta`, `base`, `video`, `audio`, `foreignObject`, `id`, and
  any element or attribute not listed above.
- **No external fetch.** `img src` is a path inside the summary's directory
  (served from the store) or a `data:` URL of PNG, JPEG or WebP. `href` is a
  WebUI route (`/tasks/…`, `/sessions/…`), an `ah:` clickable identifier, or
  `#` plus a heading's generated anchor. Any other URL is removed with its
  attribute; an external link the writer wants to cite is written as text.
- **Size limits** (defaults; the operator may revise): HTML ≤ 32 KiB after
  sanitizing; inline SVG ≤ 16 KiB each and 32 KiB together; at most three
  images, ≤ 200 KiB each; nesting depth ≤ 12.
- **Responsive.** The kit stylesheet lays out every kit class with container
  queries on the summary's box, so a summary is correct at 320 px and at
  1200 px without the writer doing anything. Tables wider than the box
  scroll inside it. Images and SVG scale to the box's width.
- **Theme tokens.** The writer never names a color. Kit classes use the
  WebUI's tokens, which follow the page's theme: `--surface-page`,
  `--surface-card`, `--surface-inset`, `--text-primary`,
  `--text-secondary`, `--text-muted`, `--text-heading`, `--border-subtle`,
  `--border-default`, `--brand-primary`, `--status-success`,
  `--status-active`, `--status-warning`, `--status-error`,
  `--status-neutral`. SVG shapes take color through the classes
  `ah-x-fill-<token>` and `ah-x-stroke-<token>` for those tokens, or
  `currentColor`.
- **Two checkers, one rule set.** The same allowlist (data in
  `assets/executive-summary-allowlist.json`) runs in `ah agent
executive-summary check` before publishing and in the WebUI's renderer
  (and the TUI's) on every render. A summary is **invalid** when the
  checker had to remove anything, or a limit is exceeded; the renderer
  still shows only the sanitized result, never the input.
- _Observed by:_ unit tests of the sanitizer over a corpus of hostile
  inputs (scripts, event attributes, `javascript:` and external URLs,
  CSS in attributes, SVG `foreignObject`, oversized input), each removed
  and the result marked invalid; a Playwright test that a valid template
  renders without horizontal overflow at 320, 480, 768 and 1280 px in both
  themes; a test that the page makes no network request when a summary
  renders, other than its own images from the store.

## ETS-AREQ8: Storage and versioning

- **Where.** A summary is a directory in the session's store, beside the
  feedback content directories:
  `.ah/executive-summaries/<sessionId>/<turnId>/r<N>/` with
  `summary.html`, `meta.json` and an optional `assets/` for its images.
- **The event.** Publishing appends one session event,
  `executive_summary`, with `{turnId, rev, path, template, status}`, so the
  feed, a replay and the LLM view know it the same way they know every
  other event. A recording replayed elsewhere carries the event and the
  directory's content (as an attachment of the event when the store is not
  shared).
- **`meta.json`.** `format: "ah.exec-summary.v1"`; `turnId`; `rev`;
  `template` (a template name or `custom`); `device_budget` used;
  `milestone_summary` (ETS-AREQ11); `writer` (the manager role, the session
  it forked, the model); `cost` and `duration_ms`; `hints_digest`;
  `checker` (the allowlist's version and the result, `valid` or the list of
  removals); `created_at`.
- **Revisions.** A new summary for the same turn (Regenerate, ETS-AREQ12)
  is `r<N+1>`; the feed shows the latest valid one, and earlier revisions
  are kept and listed in the summary's `⋯` menu.
- **Format versions.** A renderer shows the `format` major versions it
  knows. A summary of an unknown major version is treated as missing
  (ETS-AREQ12). A change to the allowlist that removes an element is a new
  major version.
- _Observed by:_ a store test that publish writes the directory and appends
  the event once, and that a second publish for the turn is `r2` with `r1`
  kept; a renderer test that `format: "ah.exec-summary.v2"` falls back.

## ETS-AREQ9: Display in the feed

The operator: "it would be displayed as the last message in feed with an
expandable row at the bottom that can be used to expand everything that
happened during the turn."

- **Place.** In Executive, a turn that has a summary shows, in order: the
  message that started the turn; the summary, as the turn's **last
  message**; the expandable row. The agent's own messages and tool work of
  that turn are inside the expandable row. Open questions stay in the strip
  at the top of the column (TDP-AREQ22), not in the summary.
- **The summary's header.** The manager's avatar and `Executive summary`,
  the template's name as a chip (`Decision needed`), the time, and a `⋯`
  menu: Regenerate, earlier revisions, Copy as text, Open in LLM (the
  writer's exchanges).
- **The expandable row.** It reads **Show everything in this turn
  (N events)** followed by the turn's work line
  (`Worked 2m · read 6 files · ran 4 commands`). N is the number of the
  turn's events after the AFP-AREQ3b merges, technical events not counted.
  Activating it expands the turn's rows **below the row**, in Compact form,
  each with its own expansion (AFP-AREQ1); the row then reads **Hide this
  turn's events** and a second copy of it closes the list at its end.
  Expanding below keeps the summary where it was.
- **Other turns.** A turn that did not need the user shows its last agent
  message and its work line, which expands into its Compact rows in place.
  A running turn shows the turn's spinner line with the elapsed time and the
  latest step (AFP-AREQ5).
- **Other styles.** In Compact, Detailed and Full the summary is shown too,
  as the turn's last row, collapsed to its first heading and lead paragraph
  with `… show summary` (default; the operator may revise), since it is part
  of the session's record.
- _Observed by:_ a component test over a recorded session with a summary:
  in Executive the summary is the turn's last message and the row reads
  the right N; activating the row adds the Compact rows below it and leaves
  the summary's bounding box unchanged; a story per template.

## ETS-AREQ10: Standard styles and writing guidelines

The operator: "Like with the feedback requests, we should offer some
standard styles and guidelines for writing the executive summary contents."

This mirrors the feedback kit
([Agent-Feedback.md → The feedback kit](Agent-Feedback.md#the-feedback-kit-a-stylesheet-and-declarative-helpers)):

- **The executive kit.** `GET /api/v1/executive-kit.css` (the kit classes of
  ETS-AREQ7, both themes), its one-page reference `executive-kit.md` at
  `GET /api/v1/executive-kit.md`, and template directories under
  `ah-lib/executive-summaries/templates/`, overridable with
  `--ah-lib-overlay`. The templates are also the Storybook stand-ins'
  examples. The kit classes include `ah-x-lead` (the one-sentence
  headline), `ah-x-ask` (what is needed from the user), `ah-x-options` with
  `ah-x-rec` on the recommended option, `ah-x-facts` (a definition list),
  `ah-x-status` with `ok`, `warn`, `err` and `info`, `ah-x-cols` (two
  columns on wide boxes, stacked on narrow), `ah-x-diffstat`, `ah-x-more`
  (a `details` block for what a reader may skip).
- **Rules for every summary.**
  - The first sentence (`ah-x-lead`) says why the turn ended and what is
    needed from the user, or that nothing is.
  - Facts come from the record. Every claim of done, passing or failing
    names its evidence: a commit, a test run, a file, an identifier the
    feed can link.
  - Plain words; no restating of the user's instruction; no thanks or
    apologies; no headings for a summary under 60 words; the user's own
    terms for things, the plan's names for milestones.
  - Uncertain is said as uncertain, with what would settle it.
  - Busy reader (`busyness: heavy`, `quiet_hours`, or `unfamiliar`): the
    lead and the ask only above the fold; everything else in `ah-x-more`.
- **Templates.** Budgets count the visible words; "above the fold" is what
  precedes the first `ah-x-more` or `h3`.

| Template            | Used when the turn ended because…                                                                                     | Structure                                                                                                                                                         | Phone budget                        | Desktop budget                | Tone                                                                                              |
| ------------------- | --------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------- | ----------------------------- | ------------------------------------------------------------------------------------------------- |
| **Decision needed** | a blocked question, a permission gate, an approval, a budget approval                                                 | lead (the decision in one sentence); the options as `ah-x-options`, the recommended one marked, each with its consequence in one line; the context in `ah-x-more` | 40 words above the fold, 120 in all | 80 above the fold, 300 in all | neutral; the recommendation is stated as the agent's, with its reason; never presses for a choice |
| **Done, review**    | the work it was given is finished and waits for review                                                                | lead (what is done); a facts list: changes (diffstat), tests (passed / failed with counts), commits; what to look at first, linked; deviations from the plan      | 50, 150                             | 100, 350                      | factual; no "successfully"; deviations and skipped work stated before the good news ends          |
| **Blocked**         | it cannot continue without something only the user can give (a login, an access, a missing decision outside the plan) | lead (what is blocked and what unblocks it); the one action the user takes, with the exact command or link; what was tried, in `ah-x-more`                        | 35, 100                             | 70, 250                       | direct; the action first; no speculation about causes not in the record                           |
| **Progress**        | an ended turn with no question (a checkpoint, or the agent stopped to report)                                         | lead (where the work stands); a `meter` or the milestone status; what happened this turn in three bullets at most; what happens next if the user does nothing     | 40, 100                             | 80, 250                       | calm; says plainly whether the user needs to act (usually not)                                    |

- **Choosing.** The writer picks the template by the item's kind (the
  first column) and may choose another when the turn says otherwise (an
  ended turn whose last message asks a question is Decision needed). A
  summary that fits none is `custom`, keeps every rule above, and records
  its reason in `meta.json`.
- **Who writes it.** The fork of ETS-AREQ5 writes it directly; unlike a
  custom form it is small enough not to need a further sub-agent. It
  renders the summary with the headless check of
  [Visual-Design-Iteration.md](../ah-lib/guides/Visual-Design-Iteration.md)
  only when it contains SVG or images.
- _Observed by:_ a test that each template, filled with the stand-ins'
  data, passes the checker and its budgets at both device classes; the
  budget lint in `check` fails a summary 10% over its budget.

## ETS-AREQ11: The plan summary, and the manager's say

The operator: the milestone file's executive summary field "can potentially
used for the same purpose in sessions working on milestones files (but care
should be taken, I think the manager should still have a say when deciding
which executive summary to use - the one in the milestone file may not be
relevant for the particular reason the turn ended and now requires user
input)."

For a session working on a plan, the writer is given the plan summary, the
time it last changed, and whether it is stale by the Summary refresh's rule
([Manager-Agent-Invocations.md → Summary refresh](Manager-Agent-Invocations.md#-summary-refresh)).
It decides, per turn, one of:

| Decision  | When                                                                                                    | What the summary does                                                                           |
| --------- | ------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| `reuse`   | the turn ended at a milestone boundary (Progress or Done, review) and the plan summary is current       | its lead is the plan summary's text, unchanged                                                  |
| `adapt`   | the turn ended at a milestone boundary but the plan summary is stale or says more than this turn's news | its lead is written from the plan summary and the turn; the plan summary is refreshed too       |
| `context` | the turn ended for a reason the plan summary does not describe (a question, a gate, a login, a block)   | its lead is the reason; the plan summary is one quiet line at the end, as where the work stands |
| `ignored` | the plan summary is stale and the turn is unrelated to the plan's progress                              | the plan summary is not shown                                                                   |

- **The rule that settles it.** The plan summary is the lead only when the
  turn ended _because of_ the plan's progress. Whenever the turn needs a
  decision, an action or an answer, the lead is that need (ETS-AREQ10).
- **What is recorded.** `meta.json` `milestone_summary`:
  `{decision, plan, text_digest, last_changed, reason}`, the reason being one
  line in the writer's words. An `adapt` that refreshes the plan summary is
  also recorded as the Summary refresh records it.
- **The plan summary is not overwritten with turn news.** A refresh keeps
  the ~120-character rule and the plan-level content of
  [Milestones-Files.md](Milestones-Files.md#document-level-properties).
- _Observed by:_ scenario tests: a turn that ends on a permission gate in a
  plan session records `context` and its lead names the gate; a turn that
  completes a milestone with a current plan summary records `reuse` and its
  lead equals the plan summary.

## ETS-AREQ12: Failures, fallbacks and budgets

The fallback for a turn whose summary is missing is its **Compact**
rendering, with one quiet line saying why. A fallback never shows the
Compact rows of other turns, and never changes the user's style.

| Case                                                       | What the feed shows                                                                                                                                        |
| ---------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| writing (not yet published)                                | the turn in Compact and a row `Writing executive summary… 12 s`                                                                                            |
| published while the reader is looking at the turn's rows   | a pill `Executive summary ready · Show`; the swap waits for the pill, or for the turn to leave the viewport, so nothing moves under the reader (AFP-AREQ4) |
| the writer failed, or no Manager is configured             | Compact and `Executive summary unavailable: <reason> · Retry` (Retry only when a Manager is configured)                                                    |
| invalid after one repair attempt (ETS-AREQ7)               | Compact and `Executive summary failed its check · Retry`; the rejected file is kept in the revision list for diagnosis                                     |
| an older turn, or one ended while Executive was not active | Compact and a quiet `Write executive summary` action, which runs the invocation for that turn on request                                                   |
| the budget is exhausted                                    | Compact and `Executive summaries paused: daily budget reached`                                                                                             |
| an unknown `format` major version                          | as a missing summary                                                                                                                                       |

- **Repair.** When `check` reports removals or budget overruns, the fork
  gets its messages and one more attempt (default; the operator may
  revise).
- **Latency budget** (defaults; the operator may revise): the invocation
  starts within 2 s of the park; targets p50 ≤ 20 s and p95 ≤ 60 s from park
  to publish; a hard timeout of 120 s, after which it is a failure.
- **Cost budget** (defaults; the operator may revise): at most 40k input
  tokens of which most are a cached prefix, and 4k output tokens, per
  summary; at most 30 summaries per session per day and a daily spend cap
  `ui.activity.executive.daily-budget` per user (personal configuration). The cost is charged to the session and
  shown in its spend popup as `executive summaries`.
- _Observed by:_ component tests per row of the table; a server test that
  the timeout produces the unavailable state and that the 31st park of a
  day starts no invocation.

## ETS-AREQ13: Executive in the TUI

The TUI's Agent Activity view has the same four styles, picked from its
status row (ETS-AREQ17). In Executive a summary is rendered as text from
the same sanitized DOM: headings bold, lists and definition lists indented,
tables as aligned columns clipped to the width, `ah-x-status` as colored
words, `details` collapsed as `▸`, an image as `[image: <alt>]`, links as
OSC 8 hyperlinks. Its header line offers **Open in WebUI** (an OSC 8 link
to the turn). The expandable row is the same row, opening the turn's
Compact rows below it. The TUI never writes a summary on its own; a TUI
viewer open in Executive counts as an Executive view for ETS-AREQ4.

- _Observed by:_ a snapshot test of each template rendered at 80 and 120
  columns.

## ETS-AREQ14: Style rules chosen by the user

The operator, 2026-11-23, verbatim: "I think the user should be able to
specify rules such as "I want to use the executive summary UI if the screen
size is smaller than X"."; and, correcting this: "The rule for using the
executive UI is not a general rule. It's something that the user must be
able to configure in their personal configuration."

- **Personal, never a product policy.** Style rules exist only in the
  user's personal configuration (ETS-AREQ15). Agent Harbor ships **no
  rules**: the list is empty until the user adds one, and no system,
  managed, workspace or repository layer can set or append rules. The rule
  used as an example below is the operator's example, not a default.
- **A rule** is a condition and a GUI style. The user keeps an ordered list
  of at most 10 rules (default; the operator may revise); the **first rule
  whose condition holds** gives the style. A condition is one or more of the
  clauses below, all of which must hold.

| Clause                          | Values                                 | Evaluated from                                                                                                                  | Available                                                |
| ------------------------------- | -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------- |
| `viewport_width` `<` / `≥` N px | CSS px                                 | the page's own window, in the browser                                                                                           | yes                                                      |
| `columns` `<` / `≥` N           | terminal columns                       | the TUI's own grid                                                                                                              | yes                                                      |
| `device`                        | `phone` · `desktop`                    | in the browser: `phone` when the primary pointer is `coarse` and the width is < 768 px (default), else `desktop`                | yes, locally; server-side only once gap G2 closes        |
| `presence`                      | `active` · `idle` (for at least N min) | the view's own activity, as TSIZE-AREQ3 defines it for a viewer (input, focus, Page Visibility)                                 | yes for the view; a joined per-user presence waits on G3 |
| `busyness`                      | `light` · `moderate` · `heavy`         | the band of ETS-AREQ6, served to the page by `GET /api/v1/user/reader-hints` (the ETS-AREQ6 block, without the per-view fields) | yes                                                      |
| `quiet_hours`                   | `true` · `false`                       | the same response                                                                                                               | yes                                                      |
| `whereabouts`                   | —                                      | not modelled (gap G1)                                                                                                           | no; the editor does not offer it                         |

- **Precedence**, highest first:
  1. **an explicit choice** for this view, from the menu or `Alt+V`; it
     holds until the view is closed or the user chooses **Follow rules**;
  2. **the first matching rule**;
  3. **the saved default** (`ui.activity.style`, ETS-AREQ3), then Compact.

  **Save as default** sets only level 3: it does not edit or disable a rule,
  and while a rule matches, the menu says that the saved style applies when
  no rule does.

- **Storage.** The rules are `[[ui.activity.style-rules]]` in the personal
  configuration (ETS-AREQ15), so the WebUI and the TUI read one list:

  ```toml
  [[ui.activity.style-rules]]
  when = { viewport-width-lt = 600 }
  style = "executive"
  ```

  The clause keys are `viewport-width-lt`, `viewport-width-gte`,
  `columns-lt`, `columns-gte`, `device`, `presence`, `idle-min`, `busyness`
  and `quiet-hours`. A clause a client cannot evaluate (a TUI and
  `viewport-width-*`, a browser and `columns-*`) makes the rule not match on
  that client.

- **Editing.** In the personal Settings screens (ETS-AREQ15), **GUI style
  rules**: a list of rules, each read as a sentence (`When the window is
narrower than 600 px, use Executive`), with add, edit (clause pickers and
  a style picker), reorder (drag, or `Alt+↑/↓`) and delete; a live line
  under the list says which rule matches this window now. The GUI style
  menu links to it with **Edit rules…**. The TUI's Settings dialog edits the
  same list.
- **Evaluation.** The rules are evaluated when the view opens, when the
  window is resized (debounced 250 ms, with a 16 px hysteresis around a
  width threshold so a window dragged across it does not flap), when the
  view's presence changes, and when the reader hints change (polled with the
  inbox stream, at most once a minute). A change of style by a rule keeps
  the reader's place as a manual change does (AFP-AREQ4) and is announced
  to screen readers (`GUI style: Executive, by rule`). A rule switching to
  Executive asks for a summary only under ETS-AREQ4's 2 s rule; resizing
  never writes one by itself.
- **The server's view of the rules.** For the trigger of ETS-AREQ4, the
  server counts the user's style as Executive when the saved default is
  Executive, an open view is in Executive, or a rule giving Executive
  matches the reader hints of ETS-AREQ6. A clause on a field the hints hold
  as `unknown` (the viewport and device today, gap G2) **does not match**:
  the cheaper choice, so no summary is written for a rule until a client
  reports the field. A user with only "narrower than 600 px → Executive"
  therefore gets a summary written at park time only while a narrow view
  of theirs is open; for an older turn they use **Write executive
  summary**. (Default chosen by the spec writer; the operator left it open
  on 2026-11-23 and may revise it.)
- **Shown in the control.** When the style comes from a rule, the `[[E] GUI]`
  box carries a small dot in its top-right corner (the brand color, 4 px),
  and its tooltip and accessible name name the rule:
  `GUI style: Executive, by rule "window narrower than 600 px" (⌥V
cycles)`. The menu shows the matching rule above the styles with **Edit
  rules…**. When an explicit choice overrides a matching rule, the dot is
  hollow and the menu reads `Rule "window narrower than 600 px" is
overridden in this view · Follow rules`.
- _Observed by:_ unit tests of the rule evaluator (first match wins,
  clauses are a conjunction, a clause the client cannot evaluate does not
  match, the
  hysteresis); a Playwright test that resizing a page with the rule
  "narrower than 600 px → Executive" from 800 to 500 px makes the box read
  `E` with the dot, back to 800 px restores the saved style, and an
  explicit choice of Detailed at 500 px survives a resize until Follow rules;
  a server test that the park of a session whose user has only that rule
  starts no invocation while no view is open, and starts one while a
  500 px view is open.

## ETS-AREQ15: The GUI style settings are personal configuration

The operator, 2026-11-23, verbatim: "The rule for using the executive UI is
not a general rule. It's something that the user must be able to configure
in their personal configuration. I think the user should also be able to
modify the collapsing behaviors of the UI styles modes (again, through the
configuration screens)."

Every setting of this spec (the saved style, the rules, the per-style
behaviour, the Executive trigger and budget) is one table, `[ui.activity]`,
of the user's **personal configuration**:

- **Where it lives.** The user layer of the configuration
  ([Configuration.md](Configuration.md)): the resolved user
  `config.toml`, which `ah config set --scope user` and the TUI's Settings
  dialog already write. The keys are **honored only at user scope** and in
  the environment layer (`AH_UI_ACTIVITY_STYLE`, a page's `?style=`). A
  value in the system, managed, workspace, repository, repo-user or
  `--config` layer is ignored and `ah config --explain` reports it as "a
  personal setting, only honored at user scope", the way it reports
  `user-config-location` out of scope. So no deployment can impose a style
  policy on its users.
- **On a server.** A local server (`ah webui`, the daemon) reads and writes
  the table in that same file. A multi-user server cannot read a person's
  file, so it keeps the same table, with the same schema, in that user's
  preferences document as `ui_activity`
  ([REST-Service/API.md → User Preferences](REST-Service/API.md#user-preferences));
  that copy is what the server's trigger (ETS-AREQ4) and the WebUI use
  there.
- **Automatic sync** (operator, 2026-11-23: "Sync automatically"). The
  file and each hub the user is signed in to keep `[ui.activity]` in step,
  in both directions, without a user action:
  - **Who syncs.** The user's daemon, or without one any `ah` client signed
    in to the hub that reads the user layer (the TUI, `ah config`). It
    pushes local changes with `PUT /api/v1/user/preferences` and pulls the
    hub's on start, on reconnect, and when the hub reports a change (polled
    each minute where nothing reports it).
  - **The unit of conflict is the key.** Each leaf key of `[ui.activity]`
    syncs on its own (`style`, `executive.trigger`, each
    `styles.<style>.<key>`), except `style-rules`, which is one key because
    the order of the rules is its meaning. A removed key is a tombstone,
    so a reset reaches the other side.
  - **Last writer wins, per key.** Each write of a key carries
    `updated_at` (the writer's clock) and the writing device's id; the later
    `updated_at` wins, then the lower device id. The hub keeps the stamps
    beside `ui_activity`; the daemon keeps them, and the last synced copy,
    in its state database, never in the file. A hand edit of the file is
    found by comparing the file with the last synced copy when it is read
    or changes, and its keys are stamped with the file's modification time.
  - **Offline.** Changes on either side wait. The daemon journals local
    writes and replays them when the hub is reachable; the WebUI writes
    through the hub as always. A queued write that loses to a later one is
    not applied, and `ah config --explain` names it for an hour (default).
  - **Several hubs.** Each hub syncs with the file on its own; the file is
    the meeting point, so a change made on one hub reaches the others
    through it.
  - **Invalid values** (ETS-AREQ16) sync as written and are rejected where
    they are read, so neither side drops the other's work.
- **The Settings screens.**
  - WebUI: Settings (`/settings`) → **Personal → GUI styles**, with three
    parts: the default style and the Executive trigger and budget; **GUI
    style rules** (ETS-AREQ14); and one tab per style (`E`, `C`, `D`, `F`)
    with its behaviour (ETS-AREQ16) beside a live preview of a recorded
    session (AFP-AREQ6) in that style. The GUI style menu links here
    (**Edit rules…**, **Customize styles…**).
  - TUI: the Settings dialog ([TUI-PRD.md → Settings Dialog](TUI-PRD.md#settings-dialog))
    gains a **GUI styles** tab with the same three parts as forms. Its
    scope footer is fixed to `user` on this tab.
- _Observed by:_ a configuration test that `ui.activity.style` set in a
  workspace or system layer is ignored and explained, and set in the user
  layer is honored; a test that the WebUI Settings page and the TUI dialog
  write the same TOML for the same choices; sync tests: a change in the
  file reaches the hub and one on the hub reaches the file; two offline
  edits of the same key resolve to the later one on both sides; edits of
  different keys both survive; a reset on one side removes the key on the
  other.

## ETS-AREQ16: Each style's collapsing behaviour is user-configurable

The operator, 2026-11-23, verbatim: "I think the user should also be able
to modify the collapsing behaviors of the UI styles modes (again, through
the configuration screens)."

The four built-in definitions (ETS-AREQ1, the levels of
`assets/activity-presentation.json`) are the **defaults**. A user overrides
any part of a style in `[ui.activity.styles.<style>]`; what is not
overridden stays the built-in value, so a later change of a default reaches
everyone who did not override that key.

- **Schema** (one JSON Schema, `assets/activity-style-config.schema.json`,
  read by both UIs):

  ```toml
  [ui.activity.styles.compact]
  # How each event kind is shown: "row" (its own row), "coalesce" (joins a
  # run), "stub" (a one-line row that expands), or "hide" (no row; reached
  # by the hidden marker and the row menu, AFP-AREQ2).
  kinds = { read = "coalesce", search = "coalesce", edit = "row", command = "coalesce", thought = "stub", technical = "hide" }
  output-lines = 4          # 0–200, or "all"
  thought-lines = 1         # 0–200, or "all"
  hidden-markers = false    # the `· N hidden ·` markers
  spacing = "comfortable"   # "tight", "comfortable" or "relaxed": line height,
                            # paragraph and row gaps (activity-feed-gui.md FST-B-52)

  [ui.activity.styles.compact.coalesce]
  cross-kind = true         # a mixed run is one row titled by its kinds
  min-run = 2               # 2–20: the fewest members that make a group
  gap-seconds = 60          # 1–3600: a pause longer than this breaks a run
  break-on = ["message", "question", "subagent"]   # a failure always breaks

  [ui.activity.styles.compact.expand]
  # What is open when it first appears.
  failures = true           # a failed call's output
  edits = false             # diffs
  thoughts = false
  subagents = false
  last-turn = false         # the groups of the latest turn
  summary = false           # a turn's executive summary, in the non-Executive styles

  [ui.activity.styles.executive]
  other-turns = "one-line"  # "one-line" or "compact": a turn with no summary
  expand-turn = false       # the "Show everything in this turn" row open
  ```

  The kinds are the presentation table's categories: `message`, `thought`,
  `read`, `search`, `edit`, `command`, `tool`, `subagent`, `technical`,
  `other`.

- **Validation.** Both UIs validate the table against the schema when it is
  loaded and when the Settings screens save it.
  - An unknown key, a wrong type or a value out of range is an error that
    names the key and the style; that key keeps its built-in value and the
    rest of the override applies. The WebUI shows the errors on the Settings
    page and once as a notice in the GUI style menu; the TUI shows them in
    its Settings dialog and in `ah config --explain`.
  - Some things cannot be configured away, because AFP-AREQ1 and AFP-AREQ3
    say so: `user` and `question` events are always rows; a failure is
    never coalesced and always breaks a run; `hide` still leaves the event
    reachable. A value that would break these (`kinds.question = "hide"`)
    is rejected as above.
- **Reset to default.** Each style tab has **Reset this style**, which
  removes its `[ui.activity.styles.<style>]` table; each field shows a
  marker when it differs from the default and has its own reset; the page
  has **Reset all GUI style settings**, which removes every `ui.activity`
  key but the rules, after a confirmation (the rules have their own
  **Clear rules**).
- **Shared by the WebUI and the TUI.** Both compute a style as the built-in
  level from `assets/activity-presentation.json` merged with the user's
  validated override, by the same merge rule (a table merges key by key, a
  list replaces). The presentation code (`presentActivity` in
  `webui/shared`, `activity_presentation.rs` in `ah-tui`) takes that merged
  level, never the raw configuration. A conformance test feeds the same
  override fixtures to both and compares their rows over the recordings
  (AFP-AREQ6).
- _Observed by:_ unit tests of the schema (each error case names its key;
  the protected values are rejected); the conformance test above; a story
  per style with an override; a test that Reset this style removes exactly
  its table.

## ETS-AREQ17: A GUI style picker in the Agent Harbor TUI's status row

The operator, 2026-11-23, verbatim: "The TUI should also gain a picked for
the UI mode displayed as the leftmost item in the status bar"; and,
correcting the place: "Just to clarify the UI style button is present only
when the agent harbor TUI is used, not when the native third-party TUI is
used, so actually, it should probably not be the leftmost item. I don't
want to have the status bar items be reshuffled too much when changing
modes".

☐ Planned, not built: no `gui-style` widget, picker, `keys:pick-gui-style`
or `keys:cycle-gui-style` exists in the code yet, and the status row's
default templates do not name the widget
([Session-Viewer-Status-Bar.md → Layout](Session-Viewer-Status-Bar.md#layout)).
Today `Alt+V` is `keys:cycle-verbosity`, a key of the Agent Activity view
that cycles the verbosity levels of AFP-AREQ4.

- **Only in the Agent Harbor TUI.** A new status-row widget, `gui-style`,
  is shown only in the Agent Activity view, the one view a GUI style
  applies to. The native live recorder, the native post-record viewer and
  the `.ahr` replay viewer, which show the third-party agent's own TUI,
  never show it.
- **Where.** It is the **last item of the left group**, after `{help}`:
  `{inbox} {next} {new} {help} {gui-style} {spacer} …`
  ([Session-Viewer-Status-Bar.md → Layout](Session-Viewer-Status-Bar.md#layout)).
  The other session views keep an empty slot of the same width there
  (ETS-AREQ18), so switching between the native TUI and the Agent Harbor
  TUI with the switch affordance moves no other item.
- **The look.** `[E] Executive`: the style's initial in a cell tinted like
  the WebUI's box (the theme's selection background,
  [TUI-Color-Theme.md](TUI-Color-Theme.md)) and the style's name, padded to
  the width of the longest name so that changing the style moves nothing
  either. Compact form: `[E]`. Its default priority is 40, All shortcuts'
  (SVSB-AREQ15), and it is shortened to `[E]` before any widget is dropped.
- **As the WebUI's control.** The same names, initials, order and one-line
  descriptions, from one table; the same rule marker: when a rule chose the
  style the widget reads `[E•] Executive` (`•` in the brand color), and
  when an explicit choice overrides a matching rule, `[E◦] Executive`.
- **Opening it.** A click on the widget, or the key `keys:pick-gui-style`
  (default `v`, a key of the Agent Activity view), opens the picker.
  `Alt+V` (`keys:cycle-gui-style`) still cycles without opening it.
- **The picker** is a list in the shared status-row popup (SVSB-AREQ11),
  anchored above the widget: the four styles, each `[E] Executive` with its
  one-line description, the current one marked `●`; under a rule, the
  matching rule's sentence; then **Save as default**, **Follow rules**
  (only when overridden), **Edit rules…** and **Customize styles…** (both
  open the Settings dialog's GUI styles tab, ETS-AREQ15). `↑`/`↓` or
  `j`/`k` move, `1`–`4` choose directly, Enter chooses, Esc or a click
  outside closes; a click on a row chooses it.
- _Observed by:_ a snapshot test that the Agent Activity view's row at 160
  columns reads `… ? All shortcuts • [C] Compact` at the end of its left
  group and that no native view's row contains the widget; a test that a
  click on the widget and the key open the same popup, and that `3`
  chooses Detailed and the widget then reads `[D] Detailed`.

## ETS-AREQ18: Switching between the native TUI and the Agent Harbor TUI moves no shared item

The operator, 2026-11-23, verbatim: "I don't want to have the status bar
items be reshuffled too much when changing modes".

Every status-row item shown in both the native view and the Agent Activity
view of a session keeps its columns when the view is switched, at any row
width:

- **Reserved slots.** A widget that only one of the two views shows takes,
  in the other view, a slot of blank cells of its width at the same place
  in the template. `gui-style` is reserved after `{help}` in the native
  views. The views' own right-end widgets (`switch` and `acp` in the
  Agent Activity view, `switch` or `leader` in the native views) share one
  slot at the right end of the right group, as wide as the wider of the two,
  so `tools` and everything left of it stay put.
- **One width for each widget.** A widget whose text changes with the view
  or with a choice (the GUI style's name, the switch affordance's
  destination) is padded to its widest text.
- **One narrowing for both.** When the row is too narrow, the two views
  shorten and drop in the same steps
  ([When the row is too narrow](Session-Viewer-Status-Bar.md#when-the-row-is-too-narrow)),
  a reserved slot shortening and dropping with the widget it stands for.
- _Observed by:_ a test over the default templates at 80, 120, 160 and 202
  columns that every widget present in both views starts at the same
  column before and after the switch affordance is used.

## Gaps in the user model

Found while defining ETS-AREQ6. None of these is invented here; each is a
gap to close in the spec that owns the signal.

- **G1, whereabouts.** Nothing models where the user is (home, office,
  commuting). The only "location" in the specs is a chat attachment kind.
- **G2, the WebUI's device and viewport.** A WebUI page reports no viewport
  size, pointer type or device class; a terminal viewer reports its grid
  only (TSIZE-AREQ2). The proposal of ETS-AREQ6 (viewport, pointer and GUI
  style with the activity report) belongs in
  [WebUI-Terminal-Size.md](WebUI-Terminal-Size.md) or a presence spec.
- **G3, presence is unbuilt and fragmented.** `PresenceTracker` and the
  `presence_state` matcher are deferred in their milestones; the UI broker,
  the terminal viewers and the chat bindings each keep their own notion of
  active and idle, and nothing joins them per user.
- **G4, busyness.** There is no do-not-disturb, focus mode or calendar
  signal; quiet hours and the autonomy telemetry are the only inputs, so
  `busyness` is a heuristic band.
- **G5, a device inventory.** Push goes to every device token; no spec
  records which devices a user has or which one they hold now.

## Decisions (operator, 2026-11-23)

The operator answered this spec's open questions:

1. **Trigger:** "Only when the turn needs me" (ETS-AREQ4).
2. **Compatibility:** "No need for backwards compatibility. We haven't
   shipped any of this even internally yet". The styles replace the levels
   with no mapping (ETS-AREQ1, ETS-AREQ3).
3. **Writer:** "Campaign mgr if any" (ETS-AREQ5).
4. **Settings sync:** "Sync automatically" (ETS-AREQ15).
5. **A rule on an unknown device** was left open. The spec takes the
   cheaper default: such a rule does not match on the server until a
   client reports the field (ETS-AREQ14). Flagged for the operator.

## Amendments to other specs

- [Activity-Feed-Presentation.md](Activity-Feed-Presentation.md): AFP-AREQ4
  renamed to the GUI styles, configurable per user; the expansion ladder,
  pipelines and line numbers (AFP-AREQ7, AFP-AREQ8, the AFP-AREQ1
  amendment).
- [WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md): TDP-AREQ24's GUI
  choice is drawn as ETS-AREQ2 says.
- [Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md): the
  `gui-style` widget and the reserved slots (ETS-AREQ17, ETS-AREQ18).
- [TUI-PRD.md](TUI-PRD.md): the Settings dialog's GUI styles tab
  (ETS-AREQ15).
- [Manager-Agent-Invocations.md](Manager-Agent-Invocations.md): the Turn
  executive summary invocation.
- [Milestones-Files.md](Milestones-Files.md): the `:executive_summary:` row
  points to ETS-AREQ11.
- [LLM-Traffic-Visualizer.md](LLM-Traffic-Visualizer.md): the Events tab.
- [REST-Service/API.md](REST-Service/API.md): `ui_activity` in the user
  preferences of a multi-user server, and `GET /api/v1/user/reader-hints`.
