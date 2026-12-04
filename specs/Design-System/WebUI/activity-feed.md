<!-- cspell:words AREQ AREQs cardless coalesce coalesced coalescing Codex deuteranopia protanopia tritanopia monogram ux-home obscrures apprecaited achromatopsia activityfeed activitytimeline agentactivity branchinsertionpoint deletedcard editedcard feedbackrequestcard harnessactivitycards herocard llmrequestcard outputinspectionmodal plancard rancard readcard signifiers taskcompletedcard taskdetails thoughtcard timelinesearchoverlay usercard insturction -->

# The activity feed (the central column's GUI view) — design brief

**Prefix:** `FEED` · **Surface:** (d) of the campaign plan · **Priority:**
first among the centre surfaces; **this brief is the yardstick for the three
alternative feed styles** ([activity-feed-gui.md](activity-feed-gui.md)): every
requirement below is written so that any style (a compact log, a chat, a
document, or another) can pass or fail it. Where a requirement names a
mechanism ("a rail", "a mark"), it is an example; the measurable outcome is
the requirement. · **Inherits:**
[WebUI-Design-Brief.md](../WebUI-Design-Brief.md) (style target, shell,
human-factors rules, evaluation criteria),
[Design-System.md](../Design-System.md),
[Theme-Dark-NeonCyan.md](../Theme-Dark-NeonCyan.md),
[Theme-Light-Figma.md](../Theme-Light-Figma.md).

**Implements:**
[Activity-Feed-Presentation.md](../../Activity-Feed-Presentation.md)
(AFP-AREQ1..AFP-AREQ6: hiding, coalescing, merging, the GUI styles, the patterns
adopted from Claude Code and Grok),
[TDP-AREQ22](../../WebUI-Task-Details-Page.md#tdp-areq22-outstanding-feedback-requests-are-rows-at-the-top-of-the-central-column)
(question rows at the top),
[TDP-AREQ23](../../WebUI-Task-Details-Page.md#tdp-areq23-the-central-column-is-a-cardless-activity-feed-on-one-background)
(cardless feed, model-family avatar, one background, quiet scrollbars),
[TDP-AREQ25](../../WebUI-Task-Details-Page.md#tdp-areq25-the-feed-follows-new-content-only-while-it-is-at-the-bottom)
(follow mode, Jump to latest), the model names note under
[TDP-AREQ24](../../WebUI-Task-Details-Page.md#tdp-areq24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons),
the Activity Card Types, Hero Card, Card Control Box, Forking and Timeline
Search of [WebUI-PRD.md → Task Details Page](../../WebUI-PRD.md#task-details-page),
[Activity-View-Fidelity.md](../../Activity-View-Fidelity.md) (AFID-AREQ1..7),
file links of [Clickable-Identifiers.md](../../Clickable-Identifiers.md), and
the operator's direction of 2026-11-21 (verbatim in
`~/wt/.tmp-ux-home/design-campaign.md`): the model is not a row of its own
but "an avatar-like icon floating in the upper right corner of the event";
"Color coding can be used to distinguish between user messages and agent
messages, etc (including different colors for messages sent by other
operators)"; "make efficient use of the vertical screen".

**Code today:** `webui/shared/src/components/task-details/ActivityTimeline.tsx`
(the virtual list, `renderCardContent`, the row menu, Jump to latest, empty,
loading and error states), `ActivityRows.tsx` (group headers, compact rows,
sub-agent rows, `· N hidden ·`, technical rows, the row menu),
`ActivityCard.tsx` (the chat-style header: a 20 px letter avatar, the sender
name, the action label, the hover control box with copy, expand and the
timestamp), `cards/*.tsx` (Thought, Ran, Read, Edited, Deleted, User, Plan,
TaskCompleted, LlmRequest, FeedbackRequest, AgentQuestion, Approval, Sudo,
DomainApproval, LoginRequired, Suggestion, StartingPoint),
`HarnessActivityCards.tsx` (sub-agent, delegation, orchestration),
`HeroCard.tsx`, `BranchInsertionPoint.tsx`,
`webui/shared/src/lib/activity-presentation.ts` (the rows: kinds, coalescing,
clamps, styles), `webui/shared/src/lib/model-display-name.ts` (friendly
model names), `webui/app/src/components/task-details/VerbosityControl.tsx`,
`ConversationFeed.tsx` with `webui/app/src/lib/conversation-events.ts` (a
conversation, the home page's Manager conversation and the task page's chat
history view, drawn by this feed: its turns become the feed's events).

## 1. Purpose and top workflows

The feed is where the operator reads what an agent (and its sub-agents, and
other operators) did and said, decides whether to intervene, and finds the
moment to branch from. It is read far more than it is written to. It must
feel like the best agent transcripts of 2026 (Claude Code's TUI, Cursor's and
Codex web's agent panes, Linear's activity, a Slack thread) with a slight
power-user bias: dense, scannable, keyboard-friendly, nothing lost.

Top workflows, each of which must be fast and obvious from a screenshot:

1. **Catch up**: scroll a long session and understand, in one pass, who said
   what (operator, other operators, agent, sub-agent, system), which model
   spoke, what was run, what changed and what failed.
2. **Spot failures and questions**: a failed command, a refused tool, an
   open question or approval is findable in under 2 s of scanning.
3. **Dig in**: expand a coalesced group, a clamped output, a thought, a
   hidden-event run, open the full output or the diff, open the LLM request
   in LLM (AFP-AREQ1: everything collapsed can be expanded).
4. **Follow live**: watch a running turn without the view jumping; scroll up
   without being pulled back (TDP-AREQ25).
5. **Branch or edit**: branch from a point between rows, or edit an earlier
   instruction to fork (PRD Forking Behavior, Edit-to-Branch).
6. **Change the GUI style**: Executive, Compact, Detailed, Full (AFP-AREQ4),
   keeping the reading position.

## 2. Elements and states

### 2.1 Authors and their colour coding

The feed has five author roles. Every row belongs to exactly one.

| Role       | Who                                                | Today                                                                  |
| ---------- | -------------------------------------------------- | ---------------------------------------------------------------------- |
| `self`     | the operator viewing the page                      | "You", an orange letter avatar `Y` (`bg-orange-500/20`)                |
| `operator` | another human in a multi-participant session       | the user card with `userName` ("Alice"): the same orange letter avatar |
| `agent`    | the session's main agent                           | the model's name ("Fable 5.1") and its first letter in a cyan circle   |
| `subagent` | a sub-agent of the session (maybe another model)   | `● Agent(<task>)` rows, and cards headed by the sub-agent's model      |
| `system`   | technical events, recorder, orchestration, harness | quiet `·` rows, `· N hidden ·`, orchestration cards with emoji labels  |

- **FEED-1** Every row's author role is identifiable from a screenshot
  without reading body text: by a colour **paired with** a non-colour cue (a
  label, a shape, a rail, a position or an icon). Colour is never the only
  signal (WCAG 1.4.1). Reviewers check this on the colour-blind captures of
  §9 (deuteranopia, protanopia, tritanopia, achromatopsia).
- **FEED-2** The five roles use five author colour tokens
  (`--author-self`, `--author-operator-<n>`, `--author-agent`,
  `--author-subagent`, `--author-system`), defined once for every theme
  (the feed's `tokens.css`, derived from the theme's text tokens;
  activity-feed-gui.md FST-2), never raw Tailwind hues (`orange-400`, `cyan-400`,
  `purple-400`) in components.
- **FEED-3** Author colours never collide with the status colours. A
  reader must never confuse "authored by X" with "succeeded / running /
  warning / failed": no author hue is the success green, the error red,
  the waiting amber, the warning orange or the running blue
  (`--status-active`) of
  [Design-System.md → Status](../Design-System.md#status).
- **FEED-4** **Other operators** each get a colour of the operator palette
  (eight colours: four hues, each at two lightness levels; activity-feed-gui.md FST-3),
  which excludes the `self`, agent, sub-agent and status hues. The colour is
  derived from the operator's identity (account id, not display name; the
  rule is FST-4), so the operator has it on every page of a session, in both
  themes (the theme picks the shade), and across reloads. Two operators in
  one session never share a colour while the palette has unused colours: the
  one who appears later in the session takes the next free colour, so in a
  session where its colour is taken an operator shows another colour than
  elsewhere. The colour is paired with the operator's name or initials
  (FEED-1).
- **FEED-5** `self` is distinguishable from every other operator at a
  glance by more than hue (for example "You" as the label, or a different
  alignment or rail side), so a screenshot of a three-person session shows
  which rows the viewer wrote.
- **FEED-6** `agent` and `subagent` are distinguishable from each other: a
  sub-agent's rows carry its name or task (`Explore`, `validation_tests`)
  and a distinct (sub-agent) colour or indentation; nested sub-agent rows
  (depth > 0) are indented by one step (≥ 12 px, ≤ 20 px) and never more
  than three steps.
- **FEED-7** `system` rows (technical events, hidden-event markers,
  recorder and harness notices, the starting point) are visibly quieter
  than any authored row: smaller or lighter type and no avatar, but still
  ≥ 4.5:1 text contrast (FEED-71).
- **FEED-8** Author colour is applied to small areas only (a mark, an
  avatar ring, a name, a ≤ 8 % tint; never a coloured left rail (Design-System.md, "Borders", rule 7)): no row is filled with a saturated author
  colour, and the prose of a message stays `--text-primary`.
- **FEED-9** Every author colour passes, in both themes, 3:1 against the
  feed background for marks and rails and 4.5:1 for author-name text
  (FEED-70..72).

### 2.2 The model mark

The operator (2026-11-21): "right now the rows that name the model consume
a lot of space. The model can be reduced to an avatar-like icon floating in
the upper right corner of the event". Today every card has a 32 px header
row (8 px + a 20 px letter avatar + 4 px) whose content is only the model's
name ("Fable 5.1", "GPT 5.1 Codex", "Sonnet 4.5") and, on edit cards, a
10 px action label; it is repeated on **every** event, so a run of 20 agent
events spends 640 px on the same name.

- **FEED-10** No row, line or header exists whose only content is the
  model's name. The model is shown as a **model mark**: an avatar-like
  provider/model glyph of 16–20 px, placed at the event's top-right corner
  (or the style's documented equivalent, the same corner on every row
  kind), inside the box of the event's first line, so it adds **0 px** of
  height.
- **FEED-11** The mark identifies the model family by its provider glyph
  (Anthropic, OpenAI, Google, xAI, Meta, Mistral, DeepSeek, Qwen, and a
  neutral monogram fallback for an unknown provider); a size or tier may be
  coded by a ring or a small corner tick, never by text. The glyphs are
  plain signifiers in one style (monochrome or two-tone, same stroke, same
  optical size), legible at 16 px in both themes.
- **FEED-12** The mark's tooltip (on hover and on keyboard focus, within
  500 ms) gives the friendly name from the shared mapping ("GPT 5.1 Codex",
  "Opus 4.7"), the provider, the full model id, and, for a sub-agent, its
  name ("Explore · Haiku 4.5"). The mark has an accessible name equal to the
  friendly name; screen readers announce it once per author run.
- **FEED-13** The mark appears on the first event of a run of events by
  the same author and model, and again whenever the model changes (a
  model switch, a sub-agent on another model). Continuation events of the
  same run show no mark, or a faint one only on hover. (A style may show it
  on every event if it still adds 0 px and passes FEED-14.)
- **FEED-14** The mark never overlaps text, a hover action or a scrollbar:
  the first line's text reserves its width (no truncation of the first line
  caused by the mark beyond its own width plus 8 px), and hover actions sit
  to its left or replace it while hovered.
- **FEED-15** A sub-agent on a different model than its parent shows **its
  own** mark on its rows; a sub-agent on the same model shows the same glyph
  with the sub-agent's colour cue (FEED-6). Model attribution is per event
  (the model that produced it, else the session's model), never a
  hard-coded name (TDP-AREQ24 model names). In `claude_code_all_events`
  today the messages say "Fable 5.1", the tool cards "Sonnet 4.5" and the
  card's indicator "Sonnet 4.5": the capture must show one consistent,
  correct attribution.
- **FEED-16** Human authors (`self`, `operator`) show a person mark (initials
  or avatar image) in the same corner and size, in their author colour, so
  every authored row has one mark and the corner reads as "who".

### 2.3 Row kinds (every kind present today)

The row kinds below are rendered by `ActivityTimeline` from the presentation
rows of `activity-presentation.ts`. "Today" is measured on
`pages-taskdetails--recorded-*-gui` at 1280 × 1000, dark, both sidebars open
(feed column 492 px wide; 812 px at 1920) with a Playwright probe of each
row's bounding box (`~/wt/.tmp-ux-home/dc-center/measure-feed.mjs`).

| Kind (component)                                                                                                                      | Spec                                   | Today at 1280                                                                       |
| ------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------- | ----------------------------------------------------------------------------------- |
| Hidden-event marker `· N hidden ·` (`ActivityHiddenMarker`)                                                                           | AFP-AREQ2                              | 21 px; 11 px text at `text-muted/80`                                                |
| Technical row (`ActivityTechnicalRow`, Full style)                                                                                    | AFP-AREQ2, AREQ4                       | ~20 px; 11 px mono, muted                                                           |
| Coalesced group header `● Read 4 files · a, b, +2 ▸` (`ActivityGroupHeader`)                                                          | AFP-AREQ3                              | 32 px                                                                               |
| Turn summary (Executive style) `Worked 2m · read 6 files · …`                                                                         | AFP-AREQ4                              | 32 px (same header)                                                                 |
| Thought stub `✻ Thinking ⎿ … +N lines (show all)` (`ActivityCompactRow`)                                                              | AFP-AREQ5                              | 72–84 px (three lines: title, stub, show all)                                       |
| Compact tool row `● Read(path) ⎿ 4 output lines … +N lines`                                                                           | AFP-AREQ5                              | 116–132 px                                                                          |
| Agent message (`ThoughtCard` as message)                                                                                              | PRD THOUGHT card                       | 67 px for 1 line, 90 px for 2 lines (32 px of it the model-name header)             |
| User / operator message (`UserCard`)                                                                                                  | PRD YOU WROTE                          | 108 px for 2 lines (header 32 + text + an empty 20 px status row)                   |
| Command run (`RanCard`): `$ cmd` box, output box, `Inspect · 62B • 2 lines` row                                                       | PRD RAN, AFP-AREQ3b                    | 138 px (1 output line), 158 (2), 178–218 (4+)                                       |
| File edit (`EditedCard`), 1 file                                                                                                      | PRD EDITED                             | 80 px                                                                               |
| File read list (`ReadCard`), file delete (`DeletedCard`)                                                                              | PRD READ, DELETED                      | header 32 + one 24 px line per file                                                 |
| Sub-agent (`ActivitySubAgentRow`) `● Agent(task) ⎿ Done (4 tool uses · 2s)` + report                                                  | AFP-AREQ5                              | 88–148 px                                                                           |
| Sub-agent / delegation / orchestration cards (`HarnessActivityCards`)                                                                 | PRD, AFID                              | card per event, emoji type labels (`🤖`, `📡`, `🎯`)                                |
| Plan / todo (`PlanCard`) `○ ● ✓`                                                                                                      | PRD PLAN, AFID                         | header + one line per entry                                                         |
| Task completed (`TaskCompletedCard`)                                                                                                  | PRD TASK COMPLETED                     | header + markdown                                                                   |
| LLM request (`LlmRequestCard`), "Open in LLM"                                                                                         | LTV-AREQ7, AFP-AREQ2                   | technical; card in the Full style                                                   |
| Question inline (`AgentQuestionCard`; it replaced the removed `FeedbackRequestCard`)                                                  | TDP-AREQ22, Agent-Feedback             | card with choices / free text / answered                                            |
| Approvals (`ApprovalRequestCard`, `SudoApprovalCard`, `DomainApprovalCard`, `LoginRequiredCard`), `SuggestionCard`, `BudgetPauseCard` | Agent-Feedback, Spend-Circuit-Breakers | cards; **no stories**                                                               |
| Starting point (`StartingPointCard`, the feed's `leading`)                                                                            | Session-Starting-Points                | card above the first row                                                            |
| Hero (the active row, `HeroCard` wrapper)                                                                                             | PRD Hero Card                          | running bullet (no left accent), elapsed and Stop on hover                          |
| Branch insertion point (`BranchInsertionPoint`) and fork state                                                                        | PRD Forking                            | hover line "Branch here"; dimmed rows with a "Forked" badge; "Fork Point" separator |
| Conversation turn (a `user_input`, message or `conversation_note` event; `ConversationFeed`, home page and chat history)              | WHOME, TDP-AREQ17, FEED-41             | the user bubble, agent prose or system divider                                      |
| Plain row (`ActivityPlainRow`, a lone diff)                                                                                           | AFP-AREQ3b                             | ~32–48 px                                                                           |

Requirements per kind (all styles):

- **FEED-20 Messages.** Agent and human messages render markdown (headings
  scaled down to at most 16 px, lists, inline code, fenced code, links) as
  prose (§4). The author is identified on the message's first line (mark
  and, for humans, name) with **0 extra rows** for agents (FEED-60). An
  optimistic (unconfirmed) user message shows a spinner and "Sending…" in
  the space of the first line or the mark, and the confirmed state removes
  it without a height change; the empty status row of today (20 px under
  every confirmed user message) is gone. Edit-to-branch appears on hover
  and focus only (FEED-46).
- **FEED-21 Thoughts.** A thought is a one-line stub at Default (AFP-AREQ5:
  "thinking as a one-line stub"): a thought glyph, the first sentence
  truncated with an ellipsis, and the expand affordance **on the same line**
  (`+N lines`), not a second "show all" line. Expanded, it is muted prose
  (`--text-secondary`), visibly distinct from the agent's messages (italic,
  colour or a thought glyph), never mistaken for a message.
- **FEED-22 Tool calls.** One header line per call (AFP-AREQ5): a state
  bullet or glyph (running, done, failed), the tool's verb and its subject
  (`Read src/lib.rs`, `Grep 'pub fn' src`, `Bash cargo test`), optional
  muted detail right-aligned (`120 lines`, `2.1 s`). An absolute workspace
  path is shown relative to the workspace (`/workspace/claude_code_all_events/src/utils.rs`
  reads `src/utils.rs`; full path in the tooltip). At Default a tool with
  output shows at most its first lines under a `⎿`-style result connector
  (≤ 4 lines; AFP-AREQ5 clamps) with `… +N lines` on the last shown line or
  the result line, never on a line of its own when there is room.
- **FEED-23 Commands and shell pipelines.** A command is shown exactly once
  (AFP-AREQ3b): today `claude_code_all_events` shows the same `printf …`
  as a `RanCard` and again as a compact `Bash(printf …)` row; this fails.
  The command line uses the unified command display (PRD RAN card): command
  names coloured by exit status (success, error, skipped muted, running
  pulsing), inline pipe byte counts after each pipe as dim inlay hints (`| ~1.2 KB next`, Agent-Activity-TUI-PRD), drawn by one shared renderer, no separate
  pipeline badges, no separate exit-code line; a non-zero exit is also said
  in text (`exit 1`) next to the red bullet (FEED-1). stderr lines are
  marked by more than colour (a left marker `!` or a gutter label). The
  `$` prompt glyph and the command use the code font at the code size.
- **FEED-24 Output.** Output sits in a code block with no box border
  heavier than `--border-subtle`, a line-number gutter only when expanded
  past the clamp, and the size (`62 B · 2 lines`) as muted text on the
  result line, not as its own `Inspect` row. "Inspect" (the full-output
  modal) is a hover action or a menu item, not a permanent row. Today the
  `Inspect · 62B • 2 lines` row adds 24 px under every command.
- **FEED-25 Long output.** Clamped output ends with `… +N lines` that names
  the expand action ("show all" or the key); expanded output scrolls inside
  its block past 400 lines (default) with the block's own quiet scrollbar,
  and offers "Open full output" (the `OutputInspectionModal`) for anything
  longer. Long lines in code blocks scroll horizontally inside the block;
  the feed column never scrolls horizontally (checked at 900).
- **FEED-26 Edits and inline diffs.** A file edit is one line at Default:
  a pen glyph, the path (clickable: opens the file's diff in the Code tab),
  and `+A −D` in success / error colour **and** with the `+`/`−` signs.
  A run of edits coalesces (AFP-AREQ3: `Edited 3 files · +42 −7 · names`)
  at Default; at Detailed each edit is its own row with an inline diff
  preview (`task-details-cards-editedcard--with-diff-preview`) of at most
  12 lines and `+N lines`. The inline diff uses the same diff tokens as the
  right sidebar's diff viewer ([right-sidebar.md](right-sidebar.md),
  RSB diff requirements): added/removed line tints, word-level highlights,
  monospace, gutters that recede.
- **FEED-27 Reads, searches, deletes.** Same one-line grammar as FEED-22;
  a read shows its line range (`lines 50–100`) as muted detail; a delete is
  marked by a glyph and the word "Deleted", not only red.
- **FEED-28 Coalesced groups.** A group header is one line (AFP-AREQ3):
  bullet with the members' combined state, title (`Read 4 files`), the
  subjects (`auth.rs, session.rs, +2`), right-aligned `N failed` in error
  colour when any failed, total duration when ≥ 1 s, and a disclosure
  chevron. Expanded, members are indented one step and use their own row
  forms; the expanded group is visually bracketed (a thin guide line or
  indentation) so its end is clear.
- **FEED-29 Hidden-event markers.** `· N hidden ·` is one quiet line
  ≤ 20 px, centred or aligned with the rows' text, keyboard-focusable, with
  ≥ 4.5:1 text (today `text-muted/80` at 11 px fails). The row menu's
  "Show hidden events here (N)" (AFP-AREQ2) exists on every row that has a
  hidden run after it.
- **FEED-30 Technical rows** (Full style, or revealed) are one line ≤ 20 px
  each, monospace, muted but ≥ 4.5:1, never styled like an authored event.
- **FEED-31 Sub-agents.** A sub-agent row shows its task and, while
  running, its latest step live (`→ Read src/lib.rs`, `+N more tool uses`)
  in one line; when done, one line `Done (12 tool uses · 30k tokens ·
1m 2s)`; failed, its error in one line in error colour with an error
  glyph. Its report is clamped like a message. Its drill-down (open the
  sub-agent's own session or expand its nested events) is one click and is
  labelled.
- **FEED-32 Plans / todos.** Entries use glyphs `○` pending, `●` in progress,
  `✓` done (shape, not only colour), aligned in one column; an update
  (`is_update`) says "Plan updated" and shows only changed entries at
  Default.
- **FEED-33 Questions and approvals in the feed.** A pending question,
  approval, sudo or domain request, login request or budget pause is the
  most prominent row kind in the feed (a warning tint or frame, never a left
  rail (Design-System.md, "Borders", rule 7), its
  verb as a label "Question", "Approval needed"), with its choices as real
  buttons (≥ 32 px high) and its free-text input visibly an input. Answered,
  it collapses to one line `Answered: <choice>` in the answerer's author
  colour. It is consistent with the question rows at the top of the column
  ([feedback.md](feedback.md), TDP-AREQ22): same label words, same warning
  hue.
- **FEED-34 Task completed.** A completion summary is a message with a
  success cue (a check glyph and the word "Done" or "Completed"), never a
  saturated green block.
- **FEED-35 LLM requests** (Full style, or a technical reveal) are one
  line: model mark, `N in / M out`, duration, and "Open in LLM" as a
  hover action or link (LTV-AREQ7). Today `unknown 0 in / 0 out` with a 🔮
  emoji has been seen: an unknown model shows the fallback monogram and the
  word "unknown model" in the tooltip, never an emoji.
- **FEED-36 Orchestration and harness events** (Manager sessions:
  session created, prompt sent, branch created, review requested, snapshot,
  milestone, memory) are `system` rows (FEED-7) of one line each, with a
  plain glyph per kind (no emoji) and the target session as a link.
- **FEED-37 Starting point.** The starting-point row sits above the first
  event, one or two lines, quiet (`system`), with its source as a link. It is
  a feed row, not a framed card: no border, and its text starts on the feed's
  text edge, the left margin of the rows below it. The operator (2026-11-24):
  "At the top of the event feed, there is a card-like element called started.
  It's left border is not aligned with the rest of the elements in the feed
  (it doesn't have the same margin on the left). I think it may actually work
  better without a border."
- **FEED-38 Hero (the running row).** The active row is marked by one quiet
  cue (a running bullet, never a left accent (Design-System.md, "Borders", rule 7)) and shows elapsed time and
  Stop on hover or focus; it never adds a row of chrome. One turn-level
  "working" line with the elapsed time is allowed at the end of the feed
  while the agent works (AFP-AREQ5), ≤ 24 px.
- **FEED-39 Fork insertion point.** Between top-level rows, hovering (or
  focusing with the keyboard) reveals a "Fork here" line with the fork
  glyph (TDP-AREQ7 naming, 2026-11-18); it overlays the gap and moves no row
  (no layout shift ≥ 1 px). Clicking it moves the Instructions Card to that
  point (FEED-40). Never inside a row: a question with its choices,
  form and Send is one row, and an Executive turn's unfolded events are
  inside the turn's row. The feed is an isolated stacking context, so a
  point never shows through an overlay above the feed (the open question
  strip, FB-27). Disabled (`--disabled`) it shows nothing or a
  disabled cursor with a tooltip saying why.
- **FEED-40 Fork state.** While a fork is pending, the rows after its point
  are dimmed (`.af[data-dimmed]`): their text is drawn in `--text-muted`,
  which keeps it ≥ 4.5:1 on the page in every theme (THM-6), and their
  marks, avatars, rails and card fills fade to 45 %; the row as a whole is
  never faded with `opacity`, which would take its text under 3:1. The
  point holds the page's Instructions Card itself, in the sticky
  `.af-fork-slot` (the operator, 2026-11-25: "clicking fork here was
  supposed to move the insturction card to the position where the fork
  starts [...] If the user scrolls the timeline in such a way that the fork
  instructions composer would fall off the screen, it sticks to either the
  top or the bottom of the screen depending in which direction the fork
  point is"; FST-B-57 in [activity-feed-gui.md](activity-feed-gui.md);
  TDP-AREQ7). Inline it has no label, only its × at the top right; stuck to the top or bottom edge its
  header strip reads "Fork Instructions · from HH:MM ↑/↓" (CARD-36 in
  [instruction-card.md](instruction-card.md)). Dismissing it (the card's ×,
  inline or in the strip, or Esc in the composer) restores every row and returns the card to
  the bottom.
- **FEED-41 Conversations** (the home page's Manager conversation,
  `pages-home--conversation`; the task page's chat history view) are drawn
  by this feed, not by a component of their own (`ConversationFeed`): a turn
  of the operator is a `user_input` event (the `self` bubble), a turn of the
  other side a message (`thought` with the turn's `model`), a system turn a
  `conversation_note` (the system divider, titled by its text). A
  conversation has no completion summary (`toFeedItems(…, { completion:
false })`, `ActivityFeed`'s `conversation`). A message or user row whose
  event carries `citations` shows them as `CitationChips` under its text;
  its `links` (app paths, `{ href, label, title }`: the fork that served a
  Manager turn) are chips of the same row, opened in place. A link that is
  not an app path (one leading `/`) is not drawn.
- **FEED-42 File and session links** anywhere in text (Clickable-Identifiers)
  look like links (underline on hover at least, link colour ≥ 4.5:1), open
  in the right sidebar on click, and show what they do in a tooltip.

### 2.4 GUI styles

- **FEED-43** Each GUI style of AFP-AREQ4 (ETS-AREQ1) produces a visibly
  different and intentional feed on the same recording
  (`components-taskdetails-activityfeed--<recording>-<style>`): Executive
  has one closing message and one work line per turn; Compact has groups and
  clamps; Detailed has a row per call, longer clamps and `· N hidden ·`
  markers; Full shows technical rows inline. No style shows the same fact
  twice (AFP-AREQ3b).
- **FEED-44** The style control is the view switch's `[[E] GUI]` box
  (ETS-AREQ2 owns its look, menu, `⌥V`/`Alt+V` key and accessible names;
  its placement is in [instruction-card.md](instruction-card.md)), never a
  native `<select>`. "Save as default" (ETS-AREQ3) appears only when the
  style differs from the saved one.
- **FEED-45** Changing the style keeps the row at the top of the viewport
  in place (± 4 px) and never scrolls to the bottom (AFP-AREQ4).

### 2.5 Hover actions, selection and anchors

- **FEED-46** Every row offers, on hover and on keyboard focus (never only
  on hover), its actions: copy, the row menu `⋯` (Show hidden events here,
  Expand/Collapse, Show all/Shorten), and the kind's own (Inspect output,
  Open in LLM, Edit and branch for user messages, Stop for the hero).
  Actions appear in a fixed place (the top-right, left of the model mark),
  appear without moving any text (0 px layout shift), have ≥ 24 × 24 px
  targets, and use the shared icon-button states (§6).
- **FEED-47** Right click on a row opens the same menu at the pointer
  (AFP-AREQ2); the menu uses the shared popup surface (WUI-AREQ2) and is
  fully keyboard operable (arrows, Enter, Escape returns focus to the row).
- **FEED-48** Keyboard focus on a row (the feed's arrow-key navigation) is a
  visible focus ring (3 px `--focus-ring-width`, 6 px in large-screen
  mode; `--border-active`, ≥ 3:1) that does not overlap
  the neighbouring rows' text; a row selected from elsewhere (a link
  `?at=`, LLM's GUI button, the timeline strip) is outlined or tinted
  distinctly from focus, and the cue fades after ≤ 3 s or stays until the
  next interaction (one rule, both kinds documented).
- **FEED-49** Text in rows is selectable and copies as plain text (prose)
  or exact text (code), without the gutter numbers or glyphs.

### 2.6 Streaming, running and live

- **FEED-50** Streaming text grows in place without reflowing earlier
  rows; the row's height grows only downward. A running tool shows a
  running state (pulsing bullet or spinner) that stops with
  motion off (Design-System.md § Motion) (a static "running" glyph remains).
- **FEED-51** Follow mode (TDP-AREQ25): while following, new rows keep the
  bottom in view; after the user scrolls up, nothing moves. The only sign
  of paused follow is **Jump to latest**: a 32 px round icon button (a
  down arrow, no text label) in the feed's bottom-right corner, 12 px above
  the feed's bottom edge (the composer and the bottom dock are below the
  feed, never under the button) and 20 px from its right edge (clear of the
  scrollbar), so it covers as little of the rows as possible. The operator
  (2026-11-23): "The Jump to latest button is currently too long and
  obscrures too much of the content. Making it smaller would be
  apprecaited." It is opaque on the popup surface (`--surface-popup`,
  `--border-popup`, `--shadow-popup`), the arrow in `--brand-primary`, the
  border `--brand-primary` on hover, the focus ring (`--focus-ring-width`
  in `--border-active`);
  it is a real button, reached with Tab and activated with Enter or Space.
  When events arrived since the reader scrolled up, a badge on its top-right
  corner counts them (`--brand-primary` fill, `--text-inverse` text, 11 px,
  "99+" above 99). Its tooltip (`title`) and accessible name are "Jump to
  latest (N new)", or "Jump to latest" when nothing arrived. A click scrolls
  to the bottom and follows again; the button then goes (`.af-jump`,
  `.af-jump-count`; `jump-to-latest-button`, `unseen-event-count`).
- **FEED-52** Reconnecting and stream errors show a small connection badge
  ("Reconnecting…", "Disconnected — Retry") that does not cover rows'
  text and uses the status tokens.

### 2.7 Sticky elements

- **FEED-53** At most these are sticky in the column: the question rows at
  the top (TDP-AREQ22, at most three rows ≤ 32 px each, plus the paging
  header), Jump to latest in the bottom-right corner, and the instruction card below the
  column. No row header, author label or date divider is sticky unless a
  style documents it and it is ≤ 24 px.
- **FEED-54** Sticky elements never hide the first or last row
  permanently: the scroll area's padding accounts for them, and the scroll
  shadows (PRD Scroll Shadows) are ≤ 12 px soft gradients in the
  background colour, not bands.

### 2.8 Empty, loading and error

- **FEED-55 Empty** (session started, no events): one quiet line in the
  centre of the column ("Waiting for the agent's first step…") with the
  session's state, no emoji (today a 36 px 🤖), no illustration larger than
  48 px.
- **FEED-56 Loading** (events requested): 4–6 skeleton rows in the style's
  own row grammar (mark, one or two text bars) on the background, shimmer
  off under reduced motion; no full-column spinner.
- **FEED-57 Error** (events failed to load): an inline banner at the top of
  the column using `--status-error` tokens (today `bg-red-900/20
border-red-800`), the message in plain words and a Retry button.

## 3. Layout and density

The feed column with both sidebars open measures (today): 352 px at 900,
492 px at 1280, 652 px at 1600, 812 px at 1920 (the left sidebar is 287 px,
the right one takes the rest; see [task-details.md](task-details.md)). The
feed must work from 340 px to 1100 px of column width.

### 3.1 Vertical economy budgets

Measured today (1280, dark, the default Compact style, both sidebars) and the
budget every style must meet. A row's height includes its own padding and
the gap to the next row.

| Row kind                                   | Today       | Budget at 1280                      |
| ------------------------------------------ | ----------- | ----------------------------------- |
| Single-line tool call (no output shown)    | 32          | **≤ 28 px**                         |
| Coalesced group header / turn summary      | 32          | ≤ 28 px                             |
| Thought stub                               | 72–84       | ≤ 28 px                             |
| Tool call with N clamped output lines      | 116–132 (4) | ≤ 28 + 18·N + 4 px (4 lines: ≤ 104) |
| Command run, 1 output line                 | 138         | ≤ 56 px                             |
| Command run, 2 output lines                | 158         | ≤ 74 px                             |
| File edit, 1 file                          | 80          | ≤ 28 px                             |
| Agent message, 1 line (first of a run)     | 67          | ≤ 36 px                             |
| Agent message, 1 line (continuation)       | 67          | ≤ 32 px                             |
| Agent message, 2 lines                     | 90          | ≤ 58 px                             |
| User message, 2 lines                      | 108         | ≤ 66 px                             |
| Sub-agent, done, with a 2-line report      | 148         | ≤ 84 px                             |
| Hidden-event marker / technical row        | 21 / 20     | ≤ 20 px                             |
| Model-name header row (overhead per event) | 32          | **0 px** (no such row; FEED-10)     |

- **FEED-58** Every row kind meets the budget above at 1280, dark and
  light, measured with the probe on the three reference recordings. A
  style may trade within a kind (a taller message for a much shorter tool
  row) only if the transcript totals of FEED-59 still hold.
- **FEED-59** Transcript totals (the feed's `scrollHeight` at 1280, the
  default Compact style, measured today): `claude_code_all_events` 3148 px,
  `codex_all_events` 3850 px, `webui_feed_coverage` 1580 px. Each style
  shall reach **≤ 65 %** of today (≤ 2046, ≤ 2502, ≤ 1027 px), target
  ≤ 55 %, with every fact of today still reachable (AFP-AREQ1).
- **FEED-60** Message header overhead: an agent message has **0 extra
  rows** over its text (the mark sits in the first line's box). A human
  message may show the author's name inline on the first line; a separate
  name line is allowed only on an author change and only if ≤ 20 px.
- **FEED-61** The gap between rows of the same author run is ≤ 6 px; an
  author change adds ≤ 12 px more. No row has more than 8 px of empty
  padding below its last line.
- **FEED-62** At 1280 × 1000 (a 790 px high feed) the viewport shows at
  least 12 rows of `claude_code_all_events` in the Compact style (today
  about 7.5, an average of 105 px per row); at 1920 at least 30 % more rows
  than today at the same height.

### 3.2 Horizontal layout and measure

- **FEED-63** Prose (messages, thoughts, reports, completion summaries) is
  set at **45–75 characters** per line (target ~66): a `max-width` in `ch`
  (≈ 70ch) applies at 1600 and 1920, so 812 px of column never gives
  100-character lines (today it does). Code, command lines, output and
  diffs may use the full column width.
- **FEED-64** All rows share one left text edge (PRD design principle 2:
  consistent indentation); marks, bullets and rails sit in a gutter left of
  it (or right, for the model mark), the same gutter width for every kind.
  Nested members indent by one step (FEED-6).
- **FEED-65** At 900 (a 352 px column) and at a 340 px column nothing clips: long paths
  truncate in the middle with an ellipsis and a tooltip; the model mark and
  hover actions stay inside the column; no horizontal page scroll.

## 4. Typography

- **FEED-66** Roles and sizes (Manrope for prose and UI, JetBrains Mono for
  code):
  - message prose: 14 px (15 px allowed), line height 1.5–1.6;
  - tool and group header lines: 13–14 px, medium weight for the verb,
    regular for the subject;
  - code, commands, output, diffs: 12–13 px mono, line height 1.45–1.6;
  - muted detail (sizes, durations, line ranges, counts): ≥ 12 px;
  - author names (humans): 12–13 px semibold;
  - timestamps and technical rows: ≥ 11 px (never the 9–10 px of today's
    timestamps and action labels).
    No text in the feed is below 11 px.
- **FEED-67** One size per role across every row kind and every recording:
  all tool headers one size, all outputs one size, all metadata one size
  (WebUI-Design-Brief evaluation criterion 2).
- **FEED-68** Headings inside agent markdown are ≤ 16 px and ≤ semibold, so
  a summary's `##` never outranks the page chrome.
- **FEED-69** Tabular numbers (`font-variant-numeric: tabular-nums`) for
  durations, sizes, counts and timestamps.

## 5. Colour and contrast

- **FEED-70** Text: message prose `--text-primary` (≥ 7:1); thoughts and
  detail `--text-secondary` (≥ 4.5:1); every muted text ≥ 4.5:1 in both
  themes. Today dark `--text-muted` (#475c85) is 3.0:1 on the page and
  2.6:1 on cards, light `--text-muted` (#7c7c7c) is 4.2:1 on white, and the
  action label (`text-muted/50`) and hidden marker (`text-muted/80`) are
  lower still: all fail.
- **FEED-71** Status colours as text pass 4.5:1 in both themes, or are used
  only as glyph colour with a text label beside them. Today in light,
  `--status-success` (#16a34a) is 3.3:1, `--status-warning` (#ca8a04)
  2.9:1, `--brand-primary` (#2881ff, links) 3.7:1: fail as text.
- **FEED-72** UI boundaries that carry meaning (code block edges if any,
  input borders in question cards, the focus indicator, the selected-row
  outline) pass 3:1; decorative separators may be quieter but no row
  boundary relies on a border alone (TDP-AREQ23 one background).
- **FEED-73** No hard-coded hues in feed components (`cyan-400`,
  `purple-300/70`, `orange-500/20`, `bg-red-900/20`, `border-white/[0.1]`):
  tokens only (WebUI-Design-Brief token usage). The pipe byte counts
  (`text-[8px] text-purple-300/70`) become a token at ≥ 11 px.
- **FEED-74** Alternating row tints (PRD Activity Card Types), if a style
  keeps them, are ≤ 4 % luminance difference and never the only grouping
  cue.

## 6. Interaction states

- **FEED-75** Targets: row actions, disclosure chevrons, `+N lines`
  expanders, hidden markers and the model mark are ≥ 24 × 24 px hit areas
  (the visual may be smaller); question/approval buttons ≥ 32 px high.
- **FEED-76** Icon-button states are the shared ones: rest (icon at
  `--text-secondary`), hover (`--surface-hover` fill, icon `--text-primary`),
  active (pressed fill), focus-visible (the `focus-ring` utility, 3 px /
  6 px large-screen, `--border-active` ≥ 3:1, not
  `ring-cyan-400/50`), disabled (≤ 50 % opacity and `not-allowed` cursor
  with a tooltip saying why).
- **FEED-77** Whole-row click (select / focus) must not fire when the user
  selects text or clicks a link or button inside the row.
- **FEED-78** Keyboard: Tab enters the feed; ↑/↓ move between rows, Enter
  expands, `.` or Shift+F10 opens the row menu, Ctrl+F / `/` opens timeline
  search (`task-details-timelinesearchoverlay--*`), matches are highlighted
  with a token, Escape closes. The status bar lists these (TDP-AREQ21).
- **FEED-79** Motion: expand/collapse ≤ 150 ms, no animation of row
  heights under reduced motion; no infinite animation except the running
  indicator, which stops under reduced motion and while the TUI view is
  shown (TDP-AREQ15).

## 7. Themes

- **FEED-80** Every author colour, the model marks, the status glyphs, the
  code blocks and the diff tints are defined for dark (NeonCyan) and light
  (Figma) and pass §5 in both. Model glyphs are legible on both
  backgrounds (no dark-only artwork).
- **FEED-81** Dark: no neon glow on feed text or marks; the brand cyan is
  reserved for links, focus and the running state, not for author names.
  Light: no white-on-white code blocks: code sits on `--surface-card` or a
  ≥ 3 % tint with a subtle edge.
- **FEED-82** The same recording at the same size has the same row heights
  in both themes (± 1 px).

## 8. Anti-patterns that fail the review

- A row whose only content is the model's name, or the same model name
  repeated on every event (today's 32 px "Fable 5.1" header).
- The model shown as text inside the event when a mark would do; a mark
  that overlaps text or hover actions; an emoji as a model or type icon
  (`🔮`, `🤖`, `💭`, `✏️`, `📖`, `🗑️`, `🎯`, `📡`).
- Author colour as the only author cue; `self` and other operators in the
  same colour; any author in the status hues.
- The same fact twice (a command as a card and again as a `Bash(…)` row; a
  file edit and its diff as two rows).
- Different row grammars for the same kind in one feed (today a command is
  sometimes a `RanCard` box and sometimes a compact `● Bash(…)` row).
- A permanent "Inspect" row under every output; a "show all" line under a
  one-line stub; an empty status row under user messages.
- Text below 11 px; muted text under 4.5:1; 10 px `text-muted/50` labels.
- Prose lines over 75 characters at 1600/1920.
- Boxes inside boxes (a bordered output box in a bordered command box in a
  tinted card); borders as the first thing the eye sees.
- Hover actions that move text; actions available only on hover (not on
  focus); targets smaller than 24 px.
- Native `<select>` for the GUI style; native radio or checkbox styling inside
  question cards.
- A feed that jumps when content streams in while the user scrolled up; a
  Jump to latest button that lets text show through.
- Horizontal scrolling of the feed column; a path or command clipped
  without an ellipsis and tooltip.
- Emoji or illustrations in empty / loading / error states.

## 9. Review groups and captures

### `feed` (the primary group for this brief)

The **capture set** is the three reference recordings, replayed by the
Storybook stand-ins (AFP-AREQ6):

| Recording                | GUI story                                       | Also                                                                                       |
| ------------------------ | ----------------------------------------------- | ------------------------------------------------------------------------------------------ |
| `claude_code_all_events` | `pages-taskdetails--recorded-claude-code-gui`   | `components-taskdetails-activityfeed--claude-code-{summary,default,detailed,everything}`   |
| `codex_all_events`       | `pages-taskdetails--recorded-codex-gui`         | `components-taskdetails-activityfeed--codex-{summary,default,detailed,everything}`         |
| `webui_feed_coverage`    | `pages-taskdetails--recorded-feed-coverage-gui` | `components-taskdetails-activityfeed--feed-coverage-{summary,default,detailed,everything}` |

Plus `pages-taskdetails--recorded-feed-runs-gui` and
`components-taskdetails-activityfeed--feed-runs-{summary,default,detailed,everything}`
(runs, failures inside runs, gaps: AFP-AREQ3).

- Page stories: sizes 900, 1280, 1600, 1920 × dark, light, at three scroll
  positions (top, middle, bottom: the capture tool needs a scroll-fraction
  option or a story arg, see "Missing").
- Component stories: 1280 × dark and light; Default also at 900.
- Measurements: the row-height probe
  (`~/wt/.tmp-ux-home/dc-center/measure-feed.mjs <story> <width>`) on the
  three GUI stories at 1280 and 1920, reported as a table per row kind and
  the transcript totals (FEED-58, FEED-59) with every round.
- Colour-blind captures: the three GUI stories at 1280 dark and light with
  Chromium's `Emulation.setEmulatedVisionDeficiency` set to deuteranopia,
  protanopia, tritanopia and achromatopsia (FEED-1, FEED-4).

Row-kind stories (1280, dark and light, each at its default story width):

- `task-details-cards-usercard--{short-message,long-message,text-unconfirmed,text-confirmed,collaborative-text,collaborative-unconfirmed,audio-confirmed,with-edit-to-branch,with-code-snippet,question,dimmed}`
- `task-details-cards-thoughtcard--{simple-text,long-content,with-code-block,with-headers,with-bullet-points,mixed-content,dimmed}`
- `task-details-cards-rancard--{success,failure,running,no-output,long-output,with-stderr,pipeline,pipeline-running,pipeline-failure,complex-command,dimmed}`
- `task-details-cards-readcard--{single-file,multiple-files-with-ranges,many-files,long-file-path,dimmed}`
- `task-details-cards-editedcard--{multiple-files,with-diff-preview,multiple-with-diffs,large-diff,additions-only,deletions-only,dimmed}`
- `task-details-cards-deletedcard--{single-file,many-files,long-file-paths,dimmed}`
- `task-details-cards-plancard--{in-progress,all-completed,plan-update,large-plan,long-items,with-high-priority,dimmed}`
- `task-details-cards-taskcompletedcard--{one-liner,simple-summary,with-code-block,with-headers,long-content,dimmed-with-content}`
- `task-details-cards-llmrequestcard--{session-tied-text-only,session-tied-with-tool-calls,auxiliary-inline,short-model-names,high-token-count,empty-summary}`
- `task-details-cards-harnessactivitycards--{sub-agent-spawned,sub-agent-running,sub-agent-completed,sub-agent-failed,sub-agent-with-drill-down,parallel-sub-agents,delegation-started,delegation-step,delegation-completed,orch-session-created,orch-prompt-sent,orch-branch-created,orch-review-requested,combined-timeline}`
- `task-details-branchinsertionpoint--{default,timeline,mixed-states,disabled,always-visible}`
- `task-details-herocard--{running,docked-running,docked-completed,long-elapsed-time,without-stop-button}`
- `task-details-activitytimeline--complete-activity-feed`
- `components-agentactivity--{mixed-activity-types,empty-activity,long-content,activity-with-overflow}`
- `task-details-timelinesearchoverlay--{active-with-matches,no-matches,many-matches}`
- `task-details-outputinspectionmodal--{long-output,mixed-stdout-stderr}`
  (also in `popups`)
- Live behaviour: `pages-taskdetails--streaming-feed` (its play scrolls
  up and waits for new events: Jump to latest with a count, FEED-51).

### `activity-feed-gui`

The activity feed of [activity-feed-gui.md](activity-feed-gui.md) in each
GUI style on the reference recordings and the synthetic multi-author
session at 1280 and 1920, dark and light, top and middle scroll positions,
rated against **this brief**; plus the colour-blind captures. (Until
2026-11-24 the `feed-styles` group compared three proposed styles.)

### `components` (model marks and author marks)

The model mark and the person mark side by side with the top bar's
live-agent avatars (`AgentAvatar`), the left sidebar's rows and the
instruction card's model chip: one family of glyph sizes and shapes.

### `themes`

The three GUI stories at 1600, dark vs light side by side.

### Missing stories (needed for this brief)

- `components-taskdetails-activityfeed--authors-and-models`: a synthetic
  transcript with `self`, two other operators, the agent, a sub-agent on
  another model, a model switch mid-session and system events (FEED-1..16).
- `components-taskdetails-activityfeed--{empty,loading,load-error,reconnecting}`
  (FEED-52, FEED-55..57).
- `components-taskdetails-activityfeed--approvals`: Approval, Sudo, Domain
  approval, Login required, Suggestion and Budget pause cards in a feed
  (FEED-33); none has a story today.
- `components-taskdetails-activityfeed--row-menu-open` (play: right click a
  row) and `--hover-actions` (play: hover a command row) (FEED-46, FEED-47).
- `components-taskdetails-activityfeed--group-expanded` and
  `--output-expanded` (play: click a group header and a `+N lines`).
- `pages-taskdetails--card-fork-mode`, `--card-fork-stuck-top` and
  `--card-fork-stuck-bottom`: rows dimmed after a fork point holding the
  Instructions Card, inline and stuck to each edge (FEED-40).
- `components-taskdetails-activityfeed--seek-highlight`: a row selected from
  LLM's GUI button (FEED-48).
- Capture tooling: a scroll-fraction option (top / middle / bottom) and the
  vision-deficiency emulation for the `feed` and `activity-feed-gui` groups.

### Target and stop criteria

- **Target rating ≥ 8/10** for `feed` and for each style in `feed-styles`
  (the styles are rated, not picked: the operator chooses).
- **Hard gates** (no exception): FEED-10 (no model-name rows), FEED-1 (no
  colour-only author cue), FEED-23 (a command shown once), FEED-58/59 (the
  budgets and totals), FEED-63 (measure), FEED-66 (no text < 11 px),
  FEED-70 (muted ≥ 4.5:1), FEED-65 (no clipping at 900).
- **Exit** when the rating is ≥ 8 with only minor or subjective notes,
  every row kind in §2.3 has been seen in a capture in both themes, and the
  measurement table meets §3.1.
- **Escalate** to the operator with before/after screenshots after 4 rounds
  without reaching the target, or when a fix would change a spec decision
  (the default style, the coalescing rules, the cardless direction).
- Findings are fixed in the shared row components and tokens
  (`ActivityRows.tsx`, `ActivityCard.tsx`, the card family, the author and
  model-mark tokens), and the whole `feed` group is re-captured.
