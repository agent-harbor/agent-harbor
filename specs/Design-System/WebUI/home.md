<!-- cspell:words cardless taskdetails nvme monorepos burstiness cgroup -->

# Home: the conversation page (brief)

Surface (h) of the campaign. Requirement prefix: **HOME**. Inherits
[WebUI-Design-Brief.md](../WebUI-Design-Brief.md) and the format of
[README.md](README.md). The shell (top bar, sidebars, status bar,
proportions) is judged with [task-details.md](task-details.md) in the `shell`
group; the left tree is [left-sidebar.md](left-sidebar.md), the changes
sidebar [right-sidebar.md](right-sidebar.md), the composer
[instruction-card.md](instruction-card.md), questions
[feedback.md](feedback.md), the Advanced Launch dialog
[modals-and-popups.md](modals-and-popups.md). This brief owns what is
specific to the home, new-conversation and Manager conversation pages: the
centre column, the page-level states, and how the shared parts look here.

Spec: [WebUI-PRD.md → Home: the Conversation Page](../../WebUI-PRD.md#home-the-conversation-page)
(WHOME-AREQ1–9),
[TDP-AREQ17](../../WebUI-Task-Details-Page.md#tdp-areq17-a-manager-conversation-is-a-chat-with-the-changes-sidebar),
[Header model](../../WebUI-Task-Details-Page.md#header-model-shared-by-tdp-areq2-5-6-8-9).
Code: `pages/home/HomePageView.tsx`, `home-page-vm.ts` (`feedTurns`: the
turns as the feed draws them), `components/task-details/ConversationFeed.tsx`
and `lib/conversation-events.ts` (a conversation drawn by the agent activity
feed, [activity-feed.md](activity-feed.md)). Stories:
`src/stories/pages/Home.stories.tsx` (`Pages/Home`, 14 stories). The turns
have no component or story of their own: they are the feed's rows.

## 1. Purpose and top workflows

The app opens here (WHOME-AREQ1). The operator's words: "mostly a chat
window with the sidebar being cleverly managed by the system".

1. **Say what to work on**: type a first message into a focused input and
   send it (Enter, which opens the conversation), with no model or
   repository to pick; or fire several in a row with `Ctrl+Enter` / `⌘+Enter`,
   staying on the page (WHOME-AREQ10, HOME-48).
2. **Talk to the Manager**: read the conversation (turns from several forks
   as one chat), reply, see that the Manager is working, follow a citation.
3. **Approve what the Manager proposes** in the changes sidebar without
   leaving the chat (WHOME-AREQ6).
4. **Switch** to another conversation or a branch from the tree; maximize the
   tree into the card grid to survey many branches.
5. **Force a mode** when needed: the settings icon opens Advanced Launch
   (Send to: Auto / Manager / Web chat / Coding task); the choice shows as a
   chip until cleared (WHOME-AREQ4/5).
6. **Answer the questions** a Manager conversation raised (rows at the top of
   the centre column, [feedback.md](feedback.md) FB-8).

## 2. Elements and states

### 2.1 Top bar on these pages

Header slots marked "every page" only
([Header model](../../WebUI-Task-Details-Page.md#header-model-shared-by-tdp-areq2-5-6-8-9)):
left toggle, hamburger, workspace switcher, title, Share, search, right
toggle. Current extras: an origin tag ("STARTED BY THE MANAGER (EVENT)",
10 px uppercase), a `live: fork-b7` link (10 px mono), and a **Settle** /
**Reopen** text button (28 px, 11 px).

- **HOME-1** The title reads "New conversation" on `/` (the page the app
  opens on, WHOME-AREQ1; `/home` redirects there), the
  conversation's title on `/c/<id>`; while loading a title placeholder
  (skeleton ≥ 120 px wide), never a bare "…" (current
  `conversation-not-found` shows "…" — fails: it must read "Conversation not
  found").
- **HOME-2** No branch-only slot (pie, priority, active agents, Open in IDE)
  appears here; the slots that do appear sit at the same x positions and
  heights as on the task page (compare in the `shell` group).
- **HOME-3** Share is present on these pages as on every page (header model
  slot 8; current home top bar has no Share — fails, or the spec changes:
  see the audit).
- **HOME-4** The origin is a readable chip after the title, 12 px, sentence
  case: "Started by the Manager · <event name>" with the event as a link or
  tooltip; not 10 px uppercase raw `(event)`.
- **HOME-5** The live fork is a quiet link with a label a user understands
  ("Live fork: b7", tooltip "the session serving the current turn"), ≥ 11 px.
- **HOME-6** Settle / Reopen is a recognizable secondary button (border ≥
  3:1, 28 px high, 12–13 px label) with a tooltip saying what it does
  ([FM-AREQ46](../../Manager-Agent.md#fm-areq46-conversations-can-be-settled-and-settled-ones-sink-and-hide));
  a settled conversation shows "Settled" state near the title.

### 2.2 New conversation (`pages-home--new-conversation`)

Current: an empty centre with the intro "What should the Manager work on?"
(20 px bold) and one sentence (14 px, `max-w-md`) vertically centred, the
input at the column's bottom ("Message the Manager…"), a settings button
and **Go**. (The 2026-11-24 composer work moved the send keys to the status
bar and Go's tooltip, and added completion and rapid fire, HOME-48/49.)

- **HOME-7** The input is focused on load (caret visible in the capture,
  WHOME-AREQ1) and shows no model, agent, repository or branch selector
  (WHOME-AREQ4).
- **HOME-8** The intro and the input read as one unit: the vertical distance
  between the intro's last line and the input's top edge is ≤ 160 px at
  1000 px height (current ≈ 370 px — fails). Either the composer is centred
  under the intro on an empty conversation (mainstream chat pattern) and
  docks to the bottom after the first message, or the intro sits just above
  the docked input.
- **HOME-9** The settings control is a recognizable settings icon (sliders
  or gear, not `≡`), 32×32 px, tooltip "Advanced launch options", beside
  Go (WHOME-AREQ4).
- **HOME-10** With a Send-to choice made, a chip above the input reads "Send
  to: Manager conversation · <model>" with a clear (✕) button ≥ 24×24 px.
- **HOME-11** The intro text names what happens next in ≤ 2 lines at 1280
  (≤ 75 ch); optionally 2–4 starter suggestions as secondary chips.

### 2.3 Manager conversation (`pages-home--conversation`, `…--with-changes-sidebar`)

The conversation is drawn by the agent activity feed itself, the one the
task page uses (`ConversationFeed` → `ActivityFeed`, the operator 2026-11-26:
retire the alternatives, one agent activity interface): the operator's turns
are the feed's `self` bubbles, the Manager's turns its agent prose, a
`system` turn (a notice the server writes, such as "The Manager could not
answer turn 3") its centred system divider. Times, author marks, Markdown,
clamping, follow-the-bottom, Jump to latest and the row menu are the feed's
(FEED-\*). The Manager's last reply is a message, never the feed's
"Completed" summary. The feed scrolls inside the centre column; the event
row (HOME-22) leads it, and "The Manager is working on it…" (HOME-18) sits
under it, above the input. The fork that served a Manager turn is a chip
under the message, its session id in mono, linking to the fork's task page
(tooltip "The fork that served this turn"); it is the feed's chip row, the
one that carries citations (`CitationChips`' app links, FEED-41).

- **HOME-12** Authors are told apart by the feed's author colour coding
  ([activity-feed.md](activity-feed.md); operator, 2026-11-21): you, the
  Manager, other operators (each a stable colour), system — colour paired
  with the avatar letter/shape, never colour alone.
- **HOME-13** The model that wrote a Manager turn is a small avatar-like mark
  at the turn's top-right with the friendly name in its tooltip, not a row
  or a text label of its own (operator, 2026-11-21).
- **HOME-14** Vertical economy at 1600: a one-line turn ≤ 48 px, a two-line
  turn ≤ 72 px, between turns 8–12 px (current two-line turn 92 px with a
  32 px header row — fails). The speaker shares the first line with the
  avatar; the fork id is the chip under the message, not a header.
- **HOME-15** Turn prose has a 45–75 ch measure: at 1920 (812 px column) the
  text block is capped at ~72 ch, left-aligned to the avatar column; code
  blocks and tables may use the full width.
- **HOME-16** Turns from two forks read as one chat: no separator or header
  per fork beyond the quiet fork id (TDP-AREQ17).
- **HOME-17** Citations (the feed's `CitationChips`, under a message's text;
  the Manager API sends none yet, provider chats in the task page's chat
  history view do) are chips
  under the text, 12 px, wrapping, each ≥ 24 px high, with the spec/file name
  readable and a hover state.
- **HOME-18** Awaiting a reply: "The Manager is working on it…" as a feed
  row with the Manager's avatar and a 3-cycle (not infinite) activity mark
  ([PLB-AREQ9](../../WebUI-Task-Page-Load-Budget.md#plb-areq9-no-infinite-animation-runs-on-an-idle-page));
  12–13 px secondary text, not 12 px italic muted (2.6:1 in dark today).
- **HOME-19** Routing outcome (WHOME-AREQ5): after a first message sent with
  Auto, a one-line system note under it says where it went ("Sent to the
  Manager") with a one-click "Send to web chat instead". Not implemented and
  no story — needs one (section 9).
- **HOME-20** A message that could not be sent comes back into the input
  with the reason as an inline alert above it (current: the draft returns;
  the reason uses `text-amber-300` 12 px — must meet 4.5:1 in both themes).
- **HOME-21** Questions raised in the conversation appear as rows at the top
  of the centre column ([feedback.md](feedback.md) FB-8). Built on `ux-gaps`
  (2026-11-24): see FB-8.

### 2.4 Conversation started by an event (`…--conversation-started-by-an-event`)

- **HOME-22** The first row is a system row naming the event ("Release gate
  failed on macOS · 0.6.17", a link to its source), then the Manager's turn;
  the top bar shows HOME-4's chip; the waiting question shows (HOME-21).
  Built on `ux-gaps` (2026-11-24): the row reads the proposed
  `ConversationSummary.originEvent` (`{kind, title, url?, at?}`,
  [API.md](../../REST-Service/API.md) § Manager Conversations) and falls back
  to `originReason` without a link; a schedule origin gets a clock glyph.
  The server keeps and sends `originEvent`; ☐ `ah agent conversation start` does not send it yet.

### 2.5 Page states

- **HOME-23 Loading** (`pages-home--loading`): shell first
  ([PLB-AREQ2](../../WebUI-Task-Page-Load-Budget.md#plb-areq2-shell-first-then-the-terminal-then-the-sidebars-nothing-waits-on-the-slowest-request));
  the tree shows skeleton rows of the real row height (34 px) per group; the
  centre shows the intro (new) or turn skeletons (`/c/<id>`); the input is
  usable. Skeletons are ≥ 1.2:1 against the page (visible) and do not pulse
  forever. A loading story for `/c/<id>` is missing.
- **HOME-24 Empty** (`pages-home--empty`): each tree group says what it holds
  and how it fills ("No conversations yet — start one above"); the centre is
  the new-conversation intro; the guidance text ≥ 4.5:1 (current muted
  12 px "No conversations yet." ≈ 2.6:1 in dark — fails). The story's changes
  sidebar should be empty too (it shows the stand-in's proposals, which
  contradicts "a new workspace").
- **HOME-25 Server error** (`pages-home--server-error`): a human sentence
  ("Conversations could not be loaded"), the technical detail secondary
  (`GET … 500` in a details line or tooltip), and **Retry**; the affected
  group does not claim "No conversations yet." under the error (current:
  both — fails, it makes something up). Error text ≥ 4.5:1 (current light:
  red-300-ish on pink ≈ 1.7:1 — fails).
- **HOME-26 Not found** (`pages-home--conversation-not-found`): a centred
  empty state with a heading ("This conversation no longer exists"), one
  sentence, and a primary **New Conversation** button; the title per HOME-1.
- **HOME-27 Deployment note** (`pages-home--deployment-note`): one line at
  the top of the centre column, 12 px, the info tint, icon + text, ≥ 4.5:1
  in every theme, dismissible or ≤ 28 px high. There is no fixture-data
  banner: production can no longer show fixture data, so the "Fixture data
  (the server has no route yet)" banner, its `mocked` services and its story
  are removed (operator decision, 2026-11-25), here and in the left sidebar
  (LSB-28).
- **HOME-28 Many branches** (`pages-home--many-branches`, 286 plans): the tree
  shows 12 active branches then "Show all (286)" as a recognizable link
  button; nothing overflows; the centre is unaffected.
- **HOME-29 No changes sidebar** (`pages-home--no-changes-sidebar`): the
  right column shows a neutral empty state in user language (current text
  names "the ux-changes track" — internal jargon, fails).
- **HOME-30 Maximized** (`…--left-sidebar-maximized`,
  `…--changes-sidebar-maximized`): the maximized sidebar fills the page
  beside the other toggle; the top bar and status bar are unchanged; the
  centre column is hidden, not squeezed (WHOME-AREQ3). Card-grid quality is
  [left-sidebar.md](left-sidebar.md)'s and
  [right-sidebar.md](right-sidebar.md)'s.

## 3. Layout and density

Measured (`pages-home--conversation`, 1600): top bar 55 px, left sidebar
288 px, centre 652 px, changes sidebar 652 px, status bar 31 px; the
composer 120 px.

- **HOME-31** The home, conversation and task pages put the column edges,
  the top bar, the status bar and the composer at identical pixel positions
  for the same viewport (WHOME-AREQ7; checked against `pages-taskdetails--default`
  in the `shell` group). The proportions are [task-details.md](task-details.md)'s.
- **HOME-32** At 900 px the new-conversation intro wraps to ≤ 4 lines inside
  the centre column with ≥ 16 px side padding and no clipped word (current
  352 px centre: holds, keep).
- **HOME-33** The centre column's empty area is one calm background; no
  card, frame or border around the intro or the turns.
- **HOME-34** The deployment note (HOME-27) and the error (HOME-25) together take
  ≤ 56 px; they never push the composer off screen.

## 4. Typography

- **HOME-35** Intro heading 20–24 px semibold/bold `--text-heading`; intro
  sentence 14–15 px secondary.
- **HOME-36** Turn text 15–16 px / 1.55 sans; speaker 13 px semibold; fork
  and time 11–12 px; code inline in mono at 0.9 em.
- **HOME-37** The composer's text and placeholder ≥ 14 px sans for prose
  (current 11 px mono — fails; [instruction-card.md](instruction-card.md)
  owns the fix, this page is in its captures).
- **HOME-38** No text below 11 px anywhere on the page (the origin tag and
  fork link are 10 px today).

## 5. Colour and contrast

- **HOME-39** Text roles per the themes; every text ≥ 4.5:1, including the
  muted metadata (dark `--text-muted` #475c85 is 2.6:1 on the shell
  background — the master brief's fix applies here).
- **HOME-40** The alternating turn tint is ≤ 1.1:1 against the page (a hint,
  not a band); author colour lives in the avatar and the name, not in
  full-row fills or a left rail (Design-System.md, "Borders", rule 7).
- **HOME-41** Banners and inline alerts use status-derived tokens, not
  Tailwind palette classes (`amber-300`, `sky-300`, `red-300` today).

## 6. Interaction states

- **HOME-42** Targets: Go, settings, Settle/Reopen ≥ 28 px high (32 px
  preferred); the chip clear and citation chips ≥ 24 px.
- **HOME-43** Go is disabled-looking (and `disabled`) while the input is
  empty, primary when it has text; Enter sends and opens the conversation;
  while sending the input is read-only and Go shows progress.
- **HOME-48** Rapid fire (WHOME-AREQ10, the operator 2026-11-24): on the
  new-conversation page `Ctrl+Enter` / `⌘+Enter` sends and stays, the input
  cleared at once and never read-only, and each message gets a row in the
  **Sent from this page** list under the input (spinner "Starting…", then a
  check and the conversation's title as a link, or an alert glyph, the
  reason and Retry), each row with a dismiss button, "Clear started" for the started
  ones. Rows are 28 px high, the list at most 192 px tall then scrolls, on
  the overlay surface with the subtle border of the page's cards; texts ≥
  12 px, AA in both themes. Story: `pages-home--rapid-fire`.
- **HOME-49** The input completes as a new task (`@` files, `/` workflows,
  `` ` `` shell commands; WAC-AREQ2); a reply in an open conversation
  completes as its running session. The menu is the instruction card's
  (CARD-56..CARD-59). Story: `pages-home--autocomplete-open`.
- **HOME-50 New Conversation Capacity Dashboard (`HomeFleetSidebar`, open by default)**:
  On the new-conversation page (`/` and `/home`), the right sidebar opens by
  default when the viewport accommodates both sidebars
  (`>= SIDEBARS_SIDE_BY_SIDE_MIN_PX`), while remaining toggleable via the top
  bar's right sidebar button. Its core purpose is answering at a glance
  _"Do you have the inference and compute capacity to launch additional
  sessions on your fleet right now? How many?"_ and making it one-click easy
  to choose where the next session runs:
  - **Inference capacity (aggregated by provider/account type):** replaces
    individual personal account rows with rows aggregated by provider type
    (`Claude`, `Codex`, `Gemini`, `OpenCode`, etc.). Each row reports usable /
    total accounts, a headroom bar, and an estimated **advisable max
    concurrent sessions** (`up to ~N concurrent`) derived from 5-hour rolling
    limits vs. unlimited/API billing and configured depletion targets
    (`depletion_target` and burn-rate math from `ah-fleet-balance` and
    `account-limits`).
  - **Compute capacity & one-click cloud-fit execution picker:** grounded in
    [Cloud-Coding-Agents-Summary.md](../../3rd-Party-Agents/Cloud-Coding-Agents-Summary.md)
    (`Claude Code Web` 4 vCPU / 16 GiB / 30 GiB disk, `Codex Cloud` 4 vCPU /
    16 GiB / 32 GiB disk, `Cursor Cloud` 4 vCPU / 15.6 GiB / 247 GiB disk, vs.
    `Agent Harbor Cloud` 16 vCPU / 64 GiB RAM / 250 GiB CoW NVMe), the picker
    presents three selectable execution destinations against the active
    workspace footprint:
    1. **Your Fleet (Local / On-Prem):** live online nodes, CPU/RAM
       utilization and remaining headroom, cross-OS CoW workspaces, and a
       concrete `"~N more sessions fit right now"` estimate.
    2. **Upstream Provider Clouds:** real cloud-fit verdict (`Fits`,
       `Fits (tight)`, or `Doesn't fit` with the binding constraint such as
       `Exceeds 30 GiB disk` or `Exceeds 16 GiB RAM`).
    3. **Agent Harbor Cloud:** beefier managed cloud instances showing `Fits`
       even for large monorepos that overflow upstream provider sandboxes.
       Clicking any fitting destination selects it immediately and synchronizes
       with the composer's execution target badge (`agentHarbor.executionTarget`).
- **HOME-51 New Conversation Composer Parity**: The new-conversation composer
  matches the task page's `InstructionsCard` (`flush`, identical textarea
  proportions, border/focus ring, options sliders button, and primary `Go`
  button). The footer bar's leading slot displays the currently selected
  execution target badge (clickable to open/focus the Capacity Dashboard). No
  marketing/feature-ad copy and no inline `"Send & stay"` button appear inside
  the composer; the contextual `Ctrl+Enter` / `⌘+Enter` `"Send in background"`
  hint stays in the status bar.
- **HOME-52 Launched Task Rows (`Sent from this page`) — Status + Slug + Live SSE Activity**:
  Hidden until at least one background task is fired from the page. Each row
  renders on one scannable line: (1) a leading live status indicator (spinner
  while starting, active dot while running, amber dot while waiting, check on
  completion, alert on failure), (2) a concise monospace kebab-case task slug
  linking to the task or conversation, and (3) live current activity derived
  from the session's SSE events (e.g. `CoW workspace ready · 8ms`,
  `Running incremental build…`, `Editing src/…`, `Running tests…`).
- **HOME-53 Mouse-Over Task Cost & CPU/RAM Weight-Shape Tooltip**:
  Hovering or focusing a launched task row opens an elevated, non-clipped
  tooltip (`TaskResourceMetrics`) showing:
  - True CoW storage delta vs. base workspace size (e.g. `14.2 MiB CoW delta`
    against `18.4 GiB base`),
  - Total CPU time (e.g. `18.4s CPU`),
  - Peak memory (e.g. `1.14 GiB peak`), and
  - Paired horizontal CPU and memory **weight-shape** distribution capsules
    (not a time-series line plot): showing average weight, p95 span, peak
    burstiness, and a steady/moderate/spiky packing cue so operators can judge
    multi-session packing headroom at a glance.
- **HOME-44** Focus order: top bar → tree → centre (questions, turns,
  composer) → changes sidebar → status bar; focus rings visible on every
  control of the page.
- **HOME-45** New turns: the chat follows only while at the bottom
  ([TDP-AREQ25](../../WebUI-Task-Details-Page.md#tdp-areq25-the-feed-follows-new-content-only-while-it-is-at-the-bottom));
  a new turn fades in ≤ 150 ms, none under reduced motion.

## 7. Themes

- **HOME-46** Dark: one calm blue-black background across the four regions;
  the turns' tint and the composer's edge are visible but quiet.
- **HOME-47** Light: white page, the composer's boundary ≥ 3:1, banners
  legible (HOME-27), the avatar colours remain distinct on white.

## 8. Anti-patterns that fail the review

- A home shell that differs from the task page's (other heights, gutters,
  toggles, status bar) — WHOME-AREQ7.
- The intro and the input separated by a screen-height void.
- A model, repository or agent selector visible in the default input.
- Raw API errors ("GET /api/v1/…: 500") as the only message; "No
  conversations yet." shown under a load error.
- Internal names in user text ("ux-changes track", `(event)`, `fork-b7`
  without a label).
- 10 px text; italic muted status lines below 4.5:1.
- A speaker header row above every turn (vertical waste).
- Questions missing on the conversation page.

## 9. Review groups and captures

Groups: **`shell`** (with `pages-taskdetails--default` and the dashboard),
`states-home`, `themes`, `feed` (turns as feed rows), `popups` (Advanced
Launch, from [modals-and-popups.md](modals-and-popups.md)).

| Story id                                       | What it must show                                 | Sizes                 | Themes      |
| ---------------------------------------------- | ------------------------------------------------- | --------------------- | ----------- |
| `pages-home--new-conversation`                 | start page: focused input, intro (HOME-7..11)     | 900, 1280, 1600, 1920 | dark, light |
| `pages-home--conversation`                     | turns from two forks, author colours, model mark  | 900, 1280, 1600, 1920 | dark, light |
| `pages-home--conversation-started-by-an-event` | origin chip, event row, waiting question          | 1280, 1600            | dark, light |
| `pages-home--loading`                          | shell first, skeleton tree, usable input          | 1280, 1600            | dark, light |
| `pages-home--empty`                            | empty tree groups with guidance                   | 1280                  | dark, light |
| `pages-home--server-error`                     | human error + Retry, no invented empty state      | 1280                  | dark, light |
| `pages-home--conversation-not-found`           | not-found empty state with New Conversation       | 900, 1600             | dark, light |
| `pages-home--deployment-note`                  | deployment note, one line, legible                | 1280                  | dark, light |
| `pages-home--many-branches`                    | 12 branches then "Show all (286)"                 | 1280, 1920            | dark        |
| `pages-home--with-changes-sidebar`             | the changes sidebar beside the chat               | 1600, 1920            | dark, light |
| `pages-home--left-sidebar-maximized`           | tree maximized to cards, top/status bar unchanged | 1600, 1920            | dark, light |
| `pages-home--changes-sidebar-maximized`        | changes sidebar maximized                         | 1600, 1920            | dark, light |
| `pages-home--no-changes-sidebar`               | right-column placeholder in user language         | 1280                  | dark, light |

Stories needed (names proposed; the capture-tooling agent adds them):

- `pages-home--conversation-inbox-open` — the status bar's inbox list open
  over the conversation page (the state the lead's list names "inbox open").
- `pages-home--advanced-launch-open` — the settings dialog open from the
  input (HOME-9; judged with `popups`).
- `pages-home--send-to-chip` — a Send-to choice applied (HOME-10).
- `pages-home--awaiting-reply` — "The Manager is working on it…" (HOME-18).
- `pages-home--routed-to-web-chat` — the routing note with "Send to … instead"
  (HOME-19; needs the feature).
- `pages-home--send-fails` — the draft returned with its reason (HOME-20).
- `pages-home--settled-conversation` — Reopen and the settled state (HOME-6).
- `pages-home--conversation-loading` — `/c/<id>` with the turns pending
  (HOME-23).
- `pages-home--long-conversation` — 30 turns with code blocks, tables and
  long lines (HOME-14/15).
- `pages-home--conversation-with-questions` — questions at the top (HOME-21).
- `pages-home--search-open` — the top bar search completion over the home
  page ([top-bar.md](top-bar.md) owns its look).

The lead's names map to existing ids: "left/right maximized" →
`left-sidebar-maximized` / `changes-sidebar-maximized`; "many
branches/initiatives" → `many-branches` (the fixture builds 286 lone-plan
initiatives).

**Target:** ≥ 8/10 for `states-home` and for the home page's place in
`shell`, both themes. **Stop criteria:** every HOME requirement passes on its
captures; the `shell` reviewer finds no pixel difference in the shared parts
between the home and task pages at 1280 and 1600; no text under 11 px or
4.5:1; remaining notes minor or subjective. Escalate after four rounds
below 8.
