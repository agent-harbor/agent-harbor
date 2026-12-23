<!-- cspell:words lightbox -->

# WebUI per-surface design briefs

These briefs are the yardstick of the WebUI visual design iteration campaign
(see [WebUI-PRD.md → Visual design iteration campaign](../../WebUI-PRD.md#visual-design-iteration-campaign-planned)).
Every brief inherits [WebUI-Design-Brief.md](../WebUI-Design-Brief.md) (the
shell, the style target, the human-factors rules and the evaluation criteria),
which inherits [Design-System.md](../Design-System.md) and the two themes
([Theme-Dark-NeonCyan.md](../Theme-Dark-NeonCyan.md),
[Theme-Light-Figma.md](../Theme-Light-Figma.md)).

A review sub-agent receives: `WebUI-Design-Brief.md`, the brief of the surface
under review, the review group's screenshots, and a 50–100 word note of what
changed since the last round. It answers in 200–300 words with a 1–10 rating
(format: [WebUI-Design-Brief.md → How to report](../WebUI-Design-Brief.md#how-to-report)).

## The briefs

| Brief                                        | Surface                                                                                     |
| -------------------------------------------- | ------------------------------------------------------------------------------------------- |
| [top-bar.md](top-bar.md)                     | (a) the shared top bar, timeline strip and its popups                                       |
| [left-sidebar.md](left-sidebar.md)           | (b) the tree sidebar: conversations, Active Branches, History, card-grid reflow             |
| [right-sidebar.md](right-sidebar.md)         | (c) the changes sidebar: five tabs, filters, requirement cards, diff viewer, range comments |
| [activity-feed.md](activity-feed.md)         | (d) the central feed: authors, model marks, row kinds, tool runs, diffs, verbosity          |
| [activity-feed-gui.md](activity-feed-gui.md) | the activity feed (GUI): its rows, GUI styles, titles, times, avatars, cards                |
| [instruction-card.md](instruction-card.md)   | (e) the instruction card: view switch, indicator group and popups, composer                 |
| [center-views.md](center-views.md)           | the TUI view and the LLM view (LLM traffic) in the central column                           |
| [status-bar.md](status-bar.md)               | (f) the single-row status bar and the inbox                                                 |
| [feedback.md](feedback.md)                   | (g) feedback rows, forms (rich HTML), the lightbox, the Questions page                      |
| [home.md](home.md)                           | (h) the home page, the Manager conversation, the new-conversation page                      |
| [task-details.md](task-details.md)           | the Task Details page as a whole (the 44 `Pages/TaskDetails` states)                        |
| [dashboard.md](dashboard.md)                 | (i) the dashboard page and the maximized sidebar's card grid                                |
| [modals-and-popups.md](modals-and-popups.md) | (j) Advanced Launch and the other modals; the cross-surface popups-and-overlays group       |
| [workspace-index.md](workspace-index.md)     | the workspace issues/AREQs browse page and the workspace switcher's index counters          |
| [inbox-page.md](inbox-page.md)               | the inbox page (`/inbox`): every waiting item as a card, the bell list's Show all           |
| [settings.md](settings.md)                   | Settings, the account-limits dashboard, extras/editors, channel settings                    |
| [auth.md](auth.md)                           | sign-in, device verification, invite accept, verify email, forbidden                        |
| [arena-leaderboard.md](arena-leaderboard.md) | Arena mode and the Leaderboard                                                              |
| [portal-and-admin.md](portal-and-admin.md)   | Portal (API keys, credentials, browser profiles, configuration), admin fleet, marketplace   |
| [benchmarks.md](benchmarks.md)               | the competitor benchmark index (images live outside git)                                    |
| [spec-audit.md](spec-audit.md)               | requirements the briefs state that the specs do not                                         |

## The format every brief follows

Each brief uses these numbered sections, in this order. Every requirement is
numbered with the brief's prefix (for example `FEED-12`, `TOP-4`) so reviews
and the spec audit can cite it, and is phrased so a reviewer can say pass or
fail from a screenshot (or, for behaviour, from a play-function capture).

1. **Purpose and top workflows** — who uses the surface and the 3–6 tasks it
   must make fast.
2. **Elements and states** — every element, per state (empty, loading, error,
   populated, long content, many items, narrow, disabled, selected, focused,
   popup open), each with the spec section and requirement ids it implements (link
   the spec anchors).
3. **Layout and density** — behaviour at 900, 1280, 1600 and 1920 px; vertical
   economy budgets (px per row/event) where it matters; alignment with
   neighbouring surfaces.
4. **Typography** — roles, sizes, weights, line heights, measure (prose
   45–75 ch).
5. **Colour and contrast** — the token roles used, AA text contrast (4.5:1,
   3:1 for ≥ 18.66 px bold / 24 px), 3:1 UI-boundary and focus-ring contrast,
   colour never the only signal.
6. **Interaction states** — target sizes (≥ 24×24 px, 32 px preferred for
   primary controls), hover, active, focus-visible, disabled, selected;
   keyboard paths; motion and motion-off (`ui.motion`,
   Design-System.md § Motion). "Reduced motion" in these briefs means
   motion off as `ui.motion` resolves it; nothing reads the media query
   directly.
7. **Themes** — what must hold in every theme of Themes.md THM-1 (captured in Graphite dark
   and Figma Clean light).
8. **Anti-patterns that fail the review** — concrete, surface-specific.
9. **Review groups and captures** — the groups this surface belongs to
   (catalogue below), the exact stories (Storybook ids) × sizes × themes to
   capture, popups opened by play functions, the target rating (≥ 8) and the
   stop criteria.

## Review group catalogue

Group ids are stable; the capture tool (`just webui-screenshot-stories
--group <id>`) and the reviews use them.

| Id                       | What one reviewer sees side by side                                                                |
| ------------------------ | -------------------------------------------------------------------------------------------------- |
| `shell`                  | home vs task page vs conversation page vs dashboard vs workspace index: same shell                 |
| `popups`                 | every popup, menu, popover, modal and the lightbox: one elevation, border, radius, padding, type   |
| `sidebars`               | left and right sidebars: tab/header heights, filter boxes aligned, row rhythm, maximized/card grid |
| `feed`                   | the central feed on the three reference recordings, every row kind and verbosity                   |
| `activity-feed-gui`      | the activity feed in each GUI style on the same recordings                                         |
| `instruction-card`       | the card in GUI/TUI/LLM, indicator popups, composer states                                         |
| `center-views`           | TUI and LLM views                                                                                  |
| `feedback`               | feedback rows, forms, the Questions page, the lightbox                                             |
| `components`             | one component across its contexts: pie rings, avatars/model marks, buttons, icon buttons, inputs   |
| `states-<surface>`       | every state of one surface: empty, loading, error, long content, narrow, wide                      |
| `states-workspace-index` | the index page's tabs, sidebars, grid, a click opening the sidebar, loading, not hosted; counters  |
| `states-inbox-page`      | the inbox page: populated, focused item, empty, loading, failed, 200 items, a held refresh, grid   |
| `states-notes-page`      | the Notes page: the list, a focused note, empty, failed, a failed transcription, a deleted audio   |
| `themes`                 | the same stories in dark and light                                                                 |
| `secondary-pages`        | Settings, account limits, auth, arena, leaderboard, portal, admin: one family of pages             |
| `phone`                  | home, task details, notes and settings at a phone's size with its insets: targets, safe areas      |
| `cross-screen`           | M3: all surfaces at 1600 px, dark and light                                                        |

Sizes are named by width: `900`, `1280`, `1600`, `1920` (height 1000 unless
a brief says otherwise); the `phone` group uses `mobile` (390 × 844) and
`pixel` (412 × 915). Themes: `dark`, `light`.
