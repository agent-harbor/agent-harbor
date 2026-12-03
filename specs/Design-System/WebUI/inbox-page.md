<!-- cspell:words AREQ AREQs taskdetails INBP WINBOX -->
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
[WebUI-PRD.md → WINBOX-AREQ1](../../WebUI-PRD.md#winbox-areq1-show-all-in-the-bells-list-opens-the-inbox-page-every-item-as-a-long-list-of-cards-statusproposed)
(proposed). The order is the server's
([Inbox-Prioritization.md § Next-Item Selector](../../Inbox-Prioritization.md#next-item-selector));
the read is `GET /api/v1/inbox`
([REST-Service/API.md § Inbox](../../REST-Service/API.md#inbox)).

**Operator request** (2026-12-03, verbatim): "the popup displayed when
clicking the inbox bell icon should offer a way to take the user to a
dedicated page where all inbox items are displayed as a long scrollable list
(the same type of display we use to list all issues or AREQs). Focusing a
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

## 2. Elements and states

- **INBP-1 Show all.** In the bell's list, right of "Waiting for you", in the
  heading's row: secondary text, 12 px, a 24 px target, `hover:text-brand`,
  the `focus-ring`. Not a button-styled control: the list's items stay the
  list's emphasis.
- **INBP-2 One list implementation.** The cards are `CardList`'s, the
  workspace index's: the same surface, radius, inset, gutter, selected state
  (`border-brand-primary` and the hover fill; no left-border highlight) and
  columns. A finding about the card frame is fixed in `CardList` and
  re-checked on both pages.
- **INBP-3 A card** is the bell list's row (`InboxItemSummary`) under one
  row of chips (priority, warmth, "No longer waiting"): no new metadata, no
  avatar, no money. The session's name is the card's one link (`text-heading`,
  `hover:text-brand`); it fills the right sidebar.
- **INBP-4 The toolbar** is one 48 px row with one bottom rule
  (`border-bdr-subtle`): the count ("12 waiting", 11 px mono), the read's
  state (muted; "Not refreshed: …" in the waiting tone with Retry), and the
  refresh control. Its height never changes, so nothing in it moves the
  cards.
- **INBP-5 The refresh control** is a `btn-secondary btn-sm` at the toolbar's
  right end, present only while a read is held: "2 new · order changed · 1 no
  longer waiting". No badge colour, no pulse, no toast. A read that only
  updates cards in place scrolls nothing (the list's keys stay the same, so
  its reveal does not run); applying a held read brings the focused card into
  view only if it moved out of it.
- **INBP-6 The right sidebar** shows the focused item above the session's
  changes sidebar, one rule between them; the item block scrolls on its own
  past half the sidebar's height. Its one primary action is **Open session**.
- **INBP-7 States**: skeletons (WSI-42's), empty ("Nothing waits for you"),
  failed first read (centred, Retry), failed later read (toolbar line),
  degraded and indexing lines (the bell list's texts).
- **INBP-8 Motion** follows `ui.motion` / `ui.motionSpeed`: colour changes on
  the motion tokens, instant scrolling, skeletons pulse only with motion on;
  nothing animates when a read arrives.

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
| `shell-top-bar--status-bar-inbox-show-all` | 1280       | both   | states-inbox-page, popups (play) |
