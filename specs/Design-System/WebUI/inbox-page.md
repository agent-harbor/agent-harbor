<!-- cspell:words requirement requirements taskdetails INBP WINBOX collaprsed -->
<!-- cspell:ignoreRegExp /[a-z0-9]+(-[a-z0-9]+)*--[a-z0-9-]+/g -->

# Inbox page — design brief

**Prefix:** `INBP` · **Surface:** the inbox page (`/inbox`) and the bell
list's **Show all** · **Inherits:**
[WebUI-Design-Brief.md](../WebUI-Design-Brief.md) (style target, shell,
human-factors rules, evaluation criteria, report format),
[Design-System.md](../Design-System.md). The page's shell, card list and
right sidebar are the workspace index's ([workspace-index.md](workspace-index.md),
WSI-2..WSI-4, WSI-28, WSI-42), the bell and its list the status bar's
([status-bar.md](status-bar.md)), the list's frame the popups'
([modals-and-popups.md](modals-and-popups.md), POP-7), the right sidebar's
changes the changes sidebar's ([right-sidebar.md](right-sidebar.md)). This
brief owns the centre column's toolbar and cards, the item block at the top
of the right sidebar, the refresh control and the page's states.

**Implements:**
[WebUI-PRD.md → WINBOX-REQ1](../../WebUI-PRD.md#winbox-req1-show-all-in-the-bells-list-opens-the-inbox-page-every-item-as-a-long-list-of-cards-statusproposed)
(proposed). The order is the server's
([Inbox-Prioritization.md § Next-Item Selector](../../Inbox-Prioritization.md#next-item-selector));
the read is `GET /api/v1/inbox`
([REST-Service/API.md § Inbox](../../REST-Service/API.md#inbox)).

**Operator request** (2026-12-03, verbatim): "the popup displayed when
clicking the inbox bell icon should offer a way to take the user to a
dedicated page where all inbox items are displayed as a long scrollable list
(the same type of display we use to list all issues or requirements). Focusing a
card or clicking links inside it would still use the right column to load
relevant content. The list should be sorted by the regular inbox priority
and auto updated from time to time (not constantly as this may be too
noisy)."

**Code today:** `webui/app/src/pages/inbox/InboxPageView.tsx` over
`inbox-page-vm.ts`; the shared browse-page pieces in
`webui/app/src/components/browse-page/` (`CardList`, `BrowsePageFrame`,
`browse-shell-vm.ts`, `card-list-keys.ts`), which the workspace index uses
too; `components/inbox/InboxItemSummary.tsx`, the item's lines in both the
bell's list and the cards. Stand-in: `stand-ins/inbox.tsx`
(`createStandInInboxPageServices`, `storyInboxPageItems`).

## 1. Design target: a Manager-active inbox, worked top to bottom

**Operator requests** (2026-12-03, verbatim): "So, what goes into the inbox as
data now? My expectation was that it will show the questions/feedback-requests
forms in their expanded state (or perhaps allowing me to switch between all
expanded or all-collaprsed initially, but clickable to expand), sessions that
have ended their turn and wait for input, sessions that require some kind of
security approval, etc." — "And actually, under an active manager, I expect
that pretty much everything will be questions and approvals" — "So the design
should be optimized for this" — "Does agent harbor currently specify anything
about commands started by the agent which get stuck in interactive inputs. This
is also something that can end up in the inbox. It would be a terminal then.
Typically each card should allow me to somehow quickly peek into the activity
feed of its originating session somehow".

The page is optimized for that case: under an active Manager nearly every item
is a (reframed) question or an approval, and the person works the list top to
bottom, answering or deciding **in the card**. The right column is context for
the focused card (its session, its changes or requirements), never where a decision is
made. Every form and every decision in a card is the component the task page
(or the changes sidebar) already uses for it, mounted as is: there is no second
question form, approval card, composer, terminal or activity feed.

## 2. Elements and states

- **INBP-1 Show all.** In the bell's list, right of "Waiting for you", in the
  heading's row: secondary text, 12 px, a 24 px target, `hover:text-brand`,
  the `focus-ring`. Not a button-styled control: the list's items stay the
  list's emphasis.
- **INBP-2 One list implementation, one column.** The cards are `CardList`'s,
  the workspace index's: the same surface, radius, inset, selected state
  (`border-brand-primary` and the hover fill; no left-border highlight). The
  inbox uses its **column** layout: one column of full-width cards, at least
  600 px wide when the centre is (the related-options matrix fits), at most
  960 px, centred; the grid is the workspace index's. A finding about the card
  frame is fixed in `CardList` and re-checked on both pages.
- **INBP-3 A card is the item's answerable surface**, by kind, under one header
  row (priority and warmth chips, the session's name as the card's link, the
  server, "No longer waiting"):
  - `blocked_question`, `permission_gate`: the task page's question form
    (`AgentQuestionCard`), answered through the same respond call. A Manager's
    **reframed** question shows the reframed form exactly as the task page does
    (`FeedbackResponse` with its related-options matrix, and the original under
    "Ask the agent's question instead", `ReframedOriginal`), not the raw agent
    question.
  - `async_feedback`: the task page's feedback form (`FeedbackResponse`).
  - `ended_turn`: the agent's last message (bounded to 8 lines, **more**
    expands it) and the task page's reply composer (`InstructionsCard`), which
    sends the session's next turn.
  - `approval_request`, `budget_approval_required`, `login_request`: the task
    page's `ApprovalRequestCard`, `BudgetPauseCard`, `LoginRequiredCard`.
  - `security_approval`: the task page's `SudoApprovalCard` or
    `DomainApprovalCard`.
  - `areq_approval`: the changes sidebar's `AreqCard` (Approve / Reject /
    Comment).
  - `interactive_command`: the agent's reason as the first line, then the
    command's terminal (INBP-12).
  - **Approvals show the decision first**: what will happen and the
    Approve / Reject buttons at the top; the evidence under **more**.
  - **The Manager's note**: on an item the Manager acted on, its one-line
    `managerDisposition.reason`, plain secondary text under the header, no
    border, no chip of its own beyond the task page's disposition chip.
- **INBP-4 The toolbar** is one 48 px row with one bottom rule
  (`border-bdr-subtle`): the count ("12 waiting", 11 px mono), the read's
  state (muted; "Not refreshed: …" in the waiting tone with Retry), **Expand
  all / Collapse all** (INBP-9), and the refresh control. Its height never
  changes, so nothing in it moves the cards.
- **INBP-5 The refresh control** is a `btn-secondary btn-sm` at the toolbar's
  right end, present only while a read is held: "2 new · order changed · 1 no
  longer waiting". No badge colour, no pulse, no toast. A read that only
  updates cards in place scrolls nothing (the list's keys stay the same, so
  its reveal does not run); applying a held read brings the focused card into
  view only if it moved out of it. A card whose form has unsent input, or holds
  the focus, is never replaced by a read: its fresh copy is held and counted
  like a new order, until the form is sent or emptied.
- **INBP-6 The right sidebar** is the focused card's context: the item's
  header and **Open session** above the session's changes sidebar (its
  changes, its requirements), one rule between them. It holds no form: a decision is
  made in the card.
- **INBP-7 States**: skeletons (WSI-42's), empty ("Nothing waits for you"),
  failed first read (centred, Retry), failed later read (toolbar line),
  degraded and indexing lines (the bell list's texts).
- **INBP-8 Motion** follows `ui.motion` / `ui.motionSpeed`: colour changes on
  the motion tokens, instant scrolling, skeletons pulse only with motion on;
  a card collapsing after an answer and a peek opening use the motion tokens
  (none with motion off); nothing animates when a read arrives.
- **INBP-9 Expand all / Collapse all.** A `btn-ghost btn-sm` toggle in the
  toolbar; default expanded; remembered per viewer (`localStorage`
  `ah.inbox.cards`, read and written in try/catch, so a blocked storage only
  forgets). A collapsed card shows the bell list's summary row
  (`InboxItemSummary`) and expands on a click or Enter, on its own; the toggle
  sets every card.
- **INBP-10 After an answer.** A card whose form was sent collapses to one line,
  "Answered · Undo" (Undo only while the answer can still be withdrawn: a
  feedback answer before the agent read it; otherwise "Answered"), and keeps
  its slot until the next read is applied (INBP-5); the focus moves to the next
  card's first control. A failed send leaves the form as it was with the
  error under it.
- **INBP-11 Keyboard.** The list is one Tab stop with the `focus-ring`. When not
  typing: `j` / ArrowDown and `k` / ArrowUp move one card (one column), Enter
  moves into the focused card's form (its first control), `p` or Space opens
  the card's peek (INBP-13), Escape leaves a form back to the list, and from
  the list clears the focus. Keys typed into a field, a composer or a terminal
  are the field's (`isTypingTarget`, `card-list-keys.ts`).
- **INBP-12 The interactive command card.** The agent's reason, then the
  command line (mono, one line, truncated), then the command's terminal: the
  task page's xterm viewer for a PTY, interactive, 12 rows (bounded, its own
  scroll), Enter into it and Escape (the terminal-leave key, `isTerminalLeaveKey`)
  out of it; one terminal per PTY on the page, and only the focused one sizes
  the PTY (TSIZE). Buttons under it: **Send Ctrl+C**, **Kill**, **Hand back to
  the agent**.
- **INBP-13 Peek.** Every card has **Peek** (a `btn-ghost btn-sm` in its header
  row; `p` or Space): it opens the session's latest activity under the card —
  the task page's activity feed in its embedded size (as TDP-REQ26's embedded
  session view), read-only, scrolled to the end, `max(320px, 40vh)` high, one
  Tab stop, Escape closes it. One peek is open at a time; it reads the session
  only when opened (a closed card reads nothing). **Open session** still opens
  the task page.

## 9. Review groups and captures

Groups: `states-inbox-page` (owned here), `shell` (beside the workspace
index: the same frame), `popups` (the bell's list with Show all),
`themes`. Sizes `900`/`1280`/`1600`/`1920` (height 1000), themes
`dark`/`light`. Every `pages-inbox--*` story is in the page-stories smoke
test (`stories/__tests__/page-stories-smoke.test.tsx`), which renders each
over its stand-ins with the network refused.

| Story id                                   | Sizes      | Themes | Group                            |
| ------------------------------------------ | ---------- | ------ | -------------------------------- |
| `pages-inbox--populated`                   | all four   | both   | states-inbox-page, shell, themes |
| `pages-inbox--focused-item`                | all four   | both   | states-inbox-page (play)         |
| `pages-inbox--empty`                       | 1280, 1600 | both   | states-inbox-page                |
| `pages-inbox--loading`                     | 1280, 1600 | both   | states-inbox-page                |
| `pages-inbox--failed`                      | 1280, 1600 | both   | states-inbox-page                |
| `pages-inbox--long-list`                   | 1280, 1600 | both   | states-inbox-page (play)         |
| `pages-inbox--refresh-held`                | 1280, 1600 | both   | states-inbox-page (play)         |
| `pages-inbox--grid`                        | 1600, 1920 | both   | states-inbox-page                |
| `pages-inbox--manager-active`              | all four   | both   | states-inbox-page, shell, themes |
| `pages-inbox--collapsed`                   | 1280, 1600 | both   | states-inbox-page                |
| `pages-inbox--mixed`                       | 1280, 1600 | both   | states-inbox-page                |
| `pages-inbox--answered-pending-refresh`    | 1280, 1600 | both   | states-inbox-page (play)         |
| `pages-inbox--kind-*` (one per kind)       | 1280       | both   | states-inbox-page                |
| `pages-inbox--peek-question`               | 1280, 1600 | both   | states-inbox-page (play)         |
| `pages-inbox--peek-interactive-command`    | 1280, 1600 | both   | states-inbox-page (play)         |
| `shell-top-bar--status-bar-inbox-show-all` | 1280       | both   | states-inbox-page, popups (play) |
