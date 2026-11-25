<!-- cspell:disable -->

# WebUI design campaign — results

The outcome of the WebUI visual design iteration campaign that started at the
baseline review ([baseline-review.md](baseline-review.md), tag
`design-campaign-start`). Scope (operator, 2026-11-19 and 2026-11-24): improve
the current design by fixing its imperfections — no redesign, no alternative
implementations; every fix replaces the existing implementation in place, at
the token or shared-component level. The operator's decided designs (the feed's
FST-B-39..56, the top bar's TOP-60..63) were kept; only their craft changed.

## Method

- Captures from Storybook per review group (`webui/app/scripts/design-review-groups.ts`,
  `capture-storybook-screenshots.ts`), macOS window controls on page-level
  stories, both themes, 900/1280/1600/1920 px. Rounds under
  `~/.cache/ah/design-captures/<round>/` (not in git).
- One review sub-agent per group (or part) per round, against
  [WebUI-Design-Brief.md](../WebUI-Design-Brief.md) and the surface brief, with a
  required light-theme regression check; implementers in their own git
  worktrees, merged into `ux-home` one at a time, normal hooks.
- Exit: >= 8/10 with only minor notes in both themes, at most 4 rounds per group.

## Ratings (1-10)

| Group                    | Baseline  | R1          | R2          | R3        | R4 / final             | Notes                                            |
| ------------------------ | --------- | ----------- | ----------- | --------- | ---------------------- | ------------------------------------------------ |
| popups                   | 4 (4/4/5) | 7 / 6.5 / 7 | 8 / 7.5 / 8 | 8         | —                      | exited R3                                        |
| states-modals            | 4 (4/5)   | 7 / 7       | 8           | —         | —                      | POP-29 sections deferred (craft scope)           |
| states-right-sidebar     | 4 (4/4/5) | —           | 7 / 7 / 7   | 8 / 7 / 7 | 9 / 8 / 8              | exited R4                                        |
| sidebars                 | 5         | 7           | 8           | —         | —                      | exited R2                                        |
| states-left-sidebar      | 5         | 7           | 8           | —         | —                      | exited R2                                        |
| shell                    | 5         | 7           | 7.5         | 8         | —                      | exited R3                                        |
| states-dashboard         | 4         | 6.5         | 7.5         | 7.5       | 8                      | exited R4                                        |
| instruction-card         | 3 (4/3)   | 7 / 7       | 8           | —         | —                      | exited R2                                        |
| states-instruction-card  | 4         | —           | 8           | —         | —                      | exited R2                                        |
| states-status-bar        | 5.5       | 7           | 8           | —         | —                      | exited R2                                        |
| feedback                 | 4         | 6           | 7           | 7.5       | 8                      | exited R4                                        |
| states-feedback          | 4         | 7           | 7           | 8         | 8.5                    |                                                  |
| center-views             | 5         | 7           | 7           | 8         | —                      | exited R3                                        |
| components               | 4 (4/5)   | 7           | 8           | —         | 8 (final)              |                                                  |
| themes                   | 4         | 7           | 7           | 8         | 9 (final)              |                                                  |
| states-task-details      | 5 (5/5)   | —           | —           | —         | 8 (final)              | fixed through other groups                       |
| states-home              | 4         | —           | —           | —         | 7 → 8                  |                                                  |
| secondary-pages          | 4         | 6           | 7           | 8         | 7.5 (final)            |                                                  |
| states-settings          | 4         | 7           | 8           | —         | —                      | exited R2                                        |
| states-auth              | 5         | 7           | 8           | —         | —                      | exited R2                                        |
| states-arena-leaderboard | 4         | 6           | 8           | —         | —                      | exited R2                                        |
| states-portal-admin      | 5         | 6           | 7           | 8         | —                      | WebUI stories; platform-\* unchanged (submodule) |
| cross-screen             | 4         | —           | —           | —         | 7.5 (M3) → 8.5 (final) |                                                  |
| feed                     | 4         | 7           | 8           | —         | —                      | joined later (exclusion lifted)                  |
| states-feed              | 5         | 6           | 8           | —         | —                      | joined later                                     |
| states-top-bar           | 5         | 6.5         | 7.5         | 8         | —                      | joined later                                     |
| states-workspace-index   | 5         | 5.5         | 7           | 7.5       | 8.5                    | joined later                                     |

Later additions (operator, 2026-11-24): Portal, Admin and the org chart in the
shared app frame; six editor-inspired themes (Nocturne, Fjord, Onyx, Solar
Dark, Solar Light, Daylight; reviewed 6–8, round 2 in progress) with a theme
picker in the hamburger menu and a contrast test over every theme; progress
pies count deliverables, with both ratios in tooltips and popups.

## What changed (by layer)

- **Tokens** (`webui/app/src/app.css`): AA/3:1 contrast tokens in both themes
  (`--text-muted`, `--border-interactive`, `--border-popup`, light
  `--brand-primary`); semantic status tokens (active/running blue, queued,
  waiting, warning, error, success, paused, skipped, neutral; dot, `-text`,
  chip tint) and one status-tone map; diff, terminal, lane, question,
  ring-track, overlay, skeleton tokens; Manrope loaded (`@font-face`).
- **Shared classes**: `.btn` roles, `.input`, `.chip` tones, `.segmented`,
  `.tab`, `.popup-surface` + `.popup-*` rows, `.kbd`, `.modal-backdrop`,
  the scroll fade; one `Modal`, one `Switch`, one anchored-popup position
  helper, one `AgentAvatar`, one card surface for both sidebars, the dashboard
  and the secondary pages; native controls styled once.
- **Token audit (M3)**: every Tailwind palette class and raw colour in
  `webui/app/src` and `webui/shared/src` moved to the semantic tokens; the
  temporary light-theme palette remap used during rounds 1-3 is deleted.
  Remaining literals are justified (brand/app icon, macOS stand-ins, xterm
  fallbacks, the portal brand accent selected by e2e tests).
- **Specs aligned**: status colours (Design-System, both theme specs,
  WebUI-PRD, briefs), TOP-11 (320 px switcher), TDP-AREQ2 (title › progress ›
  priority), `ah.feedback.init`'s optional `font`, POP-29 deferral.

## Later operator directions (2026-11-24)

Each landed with the specs describing the product as it is now (operator:
"Everything I request as design changes here should also find its way in the
design descriptions in the specs, so the specs accurately describe the
product").

- **Portal, Admin and the org chart in the app frame** (portal-and-admin.md
  §2.1): one `AppShell`, the section title as the top bar's h1, the sections as
  underline tabs. Review: secondary pages 8, portal (WebUI stories) 8.
- **Themes** (Themes.md, TOP-64, SET-51): six editor-inspired themes
  (Nocturne, Fjord, Onyx, Solar Dark, Solar Light, Daylight) as token blocks;
  a contrast and distinguishability test over every theme; syntax colours and
  the agent kit's forms follow the theme; one theme list component — a
  cascading submenu with live previews in the hamburger menu and a grid of
  preview cards in Settings. Reviews: round 1 6–8, round 2 8–9.
- **Progress counts deliverables** (WHOME-AREQ8, TOP-12, LSB-13): pies count
  deliverables; tooltips and popups print both ratios. The live
  `active-branches` response still lacks deliverable counts (proposed API
  fields).
- **Shell layout** (WUI-SH-10/11, TOP-65/66, LSB-58): the workspace chevron
  leads the crumb; the left sidebar is open on every shell page; both sidebar
  buttons always in the top bar, the right one greyed where a page has no side
  panel; the choice is remembered per sidebar. `/` is the new-conversation page
  and `/dashboard` the dashboard (WHOME-AREQ1).
- **Borders** (Design-System.md "Borders", "Insets and gutters"): one boundary
  per separation, a structural hairline for cards and panels, strong edges only
  on controls and popups, shared inset and gutter tokens, popup edge snapping
  (POP-54). Border density and alignment: about 4 before, 7 after pass 1, 8
  after pass 2, 8.5 after pass 3 (affordance regressions restored; overall
  craft 8). The launcher's repository and branch selects hug their value with
  the themed chevron right after the label (DASH-81).
- **Activity feed**: every colour derives from the theme tokens; the jump to
  latest is the small round corner button again (FEED-51).
- **No left-edge accent bars** (Design-System.md "Borders" rule 7): no card,
  row, callout or selection carries a coloured left bar; state is the chip,
  a tint or an icon, selection a brand tint with a brand edge all round.
  Guarded by `no-left-accent-bars.test.ts`.
- **`[[E] GUI]`** (FST-B-25, CARD-5, ETS-AREQ2): the GUI style box sits in
  front of the GUI label.
- **Neutral grey dark themes** (Themes.md THM-1..3, THM-7): Graphite (Dark
  Modern-inspired), Charcoal (New UI Dark-inspired), Dusk (Dark
  Dimmed-inspired), each passing the theme-contrast test. Graphite is the default on a dark
  OS (the operator, 2026-11-25: "Graphite (Recommended)"; THM-5a).

## Later operator directions (2026-11-25)

Each landed with the specs describing the product as it is now (operator:
"As usual, everything I request here should find its way both in specs and
the implementation").

- **The CPU tile as a time series** (Fleet-Summary.md § Fleet CPU over
  time): the average, highest and lowest load across the online executors,
  the average in a corner, a red offline count or a green N.
- **The fleet dialog under redesign** (Fleet-Summary.md § What the summary
  is for; Fleet-Popup.md): concepts A, B and C wait for the operator's pick.
- **A group of one call opens directly** to the event (FST-B-39a).
- **The pending fork** (FST-B-57, CARD-36, TDP-AREQ7): "Fork starts here"
  with its ×, "Fork Instructions" in the composer, no amber edge.
- **Question rows grow in place** (feedback.md FB-26–28).
- **`ui.motion` and `ui.motionSpeed`** (Design-System.md § Motion, SET-51,
  THM-8l): one setting turns animation off everywhere, a second scales it.
- **The onboarding theme step** (THM-9; User-Onboarding.md Step 3).
- **No company names** in theme labels (THM-2).
- **Graphite is the dark default** (THM-5a).
- **The home "Fixture data" banner is deleted** (home.md, LSB-28).
- **A lone AREQ card flows into two text columns** (RSB-15).

## Spec accuracy

Every operator request in the design log (132 requests) was checked against
the specs: 109 described as current at the start (12 with contradicting text
elsewhere), 3 outdated, 9 missing, 3 not built. All contradicting and outdated
text was rewritten, stale status markers corrected, and missing requests added
(not-built ones marked planned). Composer autocomplete parity and the
send-and-stay shortcut are specified by the composer work that builds them.

## Open items

- Decided 2026-11-25: a lone wide AREQ card flows into "Two text columns"
  (RSB-15, built).
- Needs data or a server change, not craft: the Manager conversation's
  question strip (FB-8) and the event-started conversation's event row;
  deliverable counts on `GET /api/v1/active-branches` (proposed fields in
  API.md, Rust follow-up); POP-29's Account, Fleet and Scheduling sections
  (deferred).
- **Platform pages migrated** (the operator, 2026-11-25: "You can work on
  platform pages, sure."; landed through platform `agents`, ff3ae0f, pinned
  here): every palette class in the hosted, auth and onboarding pages
  (33 files) uses the semantic tokens; status, role and plan badges are
  `.chip .chip-<tone>`; destructive buttons and ConfirmDialog use `.btn`
  and `.btn-danger`; banner text uses the `-text` tokens; the 15 hosted
  page headings are `h2` without mono (PORT-2, PORT-5); the platform page
  stories render in the app's portal and admin layouts (`withPortalLayout`,
  `withAdminLayout`), auth and onboarding keep the bare page. Light: every
  platform chip and status word ≥ 4.5:1 (≥ 5.8:1 in dark), measured over ten
  stories. Still open: Storybook has no `platform-contract/admin` alias, so
  the admin route stories show the open-source "available on Agent Harbor
  Cloud" stub (unchanged by this work).
- Verify later: the re-skipped e2e ModelsDropdown block in
  `tom-select-components.spec.ts` and the rewritten
  `model-selection-task-payload.spec.ts` (not yet run against mock_server).
- Minor notes per group remain in the last review of each group
  (`~/.cache/claude-tmp/design-campaign/reviews/`), e.g. dashboard grid row
  gaps, raw backticks in question rows, the switcher's truncated repository
  count, home text measure at 1920. From the last border review: the
  feedback form's bottom edge sits 10 px above the composer; the composer's
  model pill is outlined and divided, with a bright segment edge in dark; the
  "Y" author square, the device-code box drawn as an input and the outlined
  raw-LLM chips; an orphan model chevron; Portal tabs cut at "S…" in narrow
  widths; the Settings theme grid's side margins.
