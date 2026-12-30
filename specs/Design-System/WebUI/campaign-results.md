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
- Exit: the surface brief's own exit criteria (its §9: the hard gates, then >= 8/10 with only minor notes in both themes), at most 4 rounds per group.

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
| center-views             | 5         | 7           | 7           | 8         | —                      | open: hard gate VIEW-27 unmet (Open items)       |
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
  WebUI-PRD, briefs), TOP-11 (320 px switcher), TDP-REQ2 (title › progress ›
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
- **Progress counts deliverables** (WHOME-REQ8, TOP-12, LSB-13): pies count
  deliverables; tooltips and popups print both ratios. The live
  `active-branches` response still lacks deliverable counts (proposed API
  fields).
- **Shell layout** (WUI-SH-10/11, TOP-65/66, LSB-58): the workspace chevron
  leads the crumb; the left sidebar is open on every shell page; both sidebar
  buttons always in the top bar, the right one greyed where a page has no side
  panel; the choice is remembered per sidebar. `/` is the new-conversation page
  and `/dashboard` the dashboard (WHOME-REQ1).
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
- **`[[E] GUI]`** (FST-B-25, CARD-5, ETS-REQ2): the GUI style box sits in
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
- **The pending fork** (FST-B-57, CARD-36, TDP-REQ7): the Instructions
  Card moves to the fork point and sticks to the feed's top or bottom edge
  when scrolled away, labelled "Fork Instructions · from HH:MM ↑/↓" only
  while stuck (this replaced the "Fork starts here" divider), no amber edge.
- **Question rows grow in place** (feedback.md FB-26–28).
- **`ui.motion` and `ui.motionSpeed`** (Design-System.md § Motion, SET-51,
  THM-8l): one setting turns animation off everywhere, a second scales it.
- **The onboarding theme step** (THM-9; User-Onboarding.md Step 3).
- **No company names** in theme labels (THM-2).
- **Graphite is the dark default** (THM-5a).
- **The home "Fixture data" banner is deleted** (home.md, LSB-28).
- **A lone requirement card flows into two text columns** (RSB-15).

## Spec accuracy

Every operator request in the design log (132 requests) was checked against
the specs: 109 described as current at the start (12 with contradicting text
elsewhere), 3 outdated, 9 missing, 3 not built. All contradicting and outdated
text was rewritten, stale status markers corrected, and missing requests added
(not-built ones marked planned). Composer autocomplete parity and the
send-and-stay shortcut are specified by the composer work that builds them.

## Open items

- Decided 2026-11-25: a lone wide requirement card flows into "Two text columns"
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
- center-views has not exited: its hard gate VIEW-27 needs a reference
  fixture whose Turn tab has content; the recorded fixtures show no parsed
  request or response there.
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

## Spec accuracy (2026-11-25)

A second audit checked every operator request in the design log from the
2026-11-24 afternoon (operator capacity) to the end of 2026-11-25 (61
requests) against the specs and the code. Status codes: **CUR** described and
built, **OUT** outdated, **MISS** not in the specs, **NI** not built (every NI
row is marked planned or proposed in its spec), **N/A** a question or a
process request. "Fixed" means the contradicting text the audit found was
rewritten on this branch.

| #   | Request                                               | Status                         | Where                                                         |
| --- | ----------------------------------------------------- | ------------------------------ | ------------------------------------------------------------- |
| 1   | Operator capacity, the fourth capacity                | NI (proposed)                  | FBAL-REQ12; Operator-Capacity.md; Balance-Model.md            |
| 2   | Gaze and reading signals                              | NI (proposed)                  | Operator-Capacity.md S3–S6; Eye-Tracking.md                   |
| 3   | Metrics ready for Prometheus / Grafana                | NI                             | FBAL-REQ14; Fleet-Observability.md §5.2                       |
| 4   | The four capacities as a square                       | CUR (dialog under redesign)    | Fleet-Summary.md § The balance square                         |
| 5   | Dreaming, interview, codification remedies            | NI (proposed)                  | FBAL-REQ13; Operator-Remedies.md                              |
| 6   | Update the specs here and in the dotfiles             | CUR                            | Fleet-Balance suite; dotfiles docs                            |
| 7   | "Dreaming" means examining past sessions              | NI (proposed)                  | Operator-Remedies.md § Dream                                  |
| 8   | The interview from first principles                   | NI (proposed)                  | Operator-Remedies.md § Interview                              |
| 9   | Equal-width strip tiles                               | CUR                            | Fleet-Summary.md § The top row                                |
| 10  | CPU as horizontal rows                                | CUR (superseded by #51)        | Fleet-Summary.md § Fleet CPU profile                          |
| 11  | No waiting count in the tile                          | CUR                            | Fleet-Summary.md § The top row                                |
| 12  | Equal spacing around the menu                         | CUR                            | top-bar.md TOP-68                                             |
| 13  | No left-edge accent bars                              | CUR                            | Design-System.md "Borders" rule 7; RSB-14                     |
| 14  | `[C/E]` box before the GUI label                      | CUR                            | FST-B-25; CARD-5                                              |
| 15  | Electron window controls on every OS                  | CUR; OUT residue fixed         | WUI-SH-9; top-bar.md TOP-57, TOP-59                           |
| 16  | Padding around the indicators                         | CUR                            | Fleet-Summary.md § The top row                                |
| 17  | CPU as one uninterrupted line                         | CUR (superseded)               | Fleet-Summary.md § Fleet CPU profile                          |
| 18  | The chevron is still far                              | CUR / N/A                      | TOP-68                                                        |
| 19  | Workspace label size                                  | CUR                            | top-bar.md TOP-10                                             |
| 20  | Mainstream grey dark themes                           | CUR; OUT residue fixed         | Themes.md THM-1, THM-3, THM-7                                 |
| 21  | Anti-aliased lines and areas                          | CUR; MISS fixed (as built)     | Fleet-Summary.md § Charts, Anti-aliasing                      |
| 22  | Real-time plots, plausible stand-ins                  | CUR                            | Fleet-Summary.md § Updates in real time                       |
| 23  | No excessive CPU usage                                | CUR                            | Fleet-Summary.md § Updates in real time, Budget               |
| 24  | Wider gaps toggle / menu / chevron                    | CUR                            | TOP-68                                                        |
| 25  | Liked the previous UI mode picker                     | CUR (resolved by #32)          | FST-B-25                                                      |
| 26  | Frameless "started" row                               | CUR                            | activity-feed.md FEED-37                                      |
| 27  | Indicator types developed?                            | N/A                            | —                                                             |
| 28  | Tab bar height matches the strip                      | CUR                            | right-sidebar.md; LSB-45, LSB-52                              |
| 29  | Tab bar scrolls, then a select                        | CUR                            | right-sidebar.md § tab bar                                    |
| 30  | Narrow screens: sidebars autohide, full-screen panels | CUR                            | TOP-69; WUI-SH-12                                             |
| 31  | Most loaded CPUs to the left                          | CUR                            | Fleet-Summary.md § Fleet CPU profile                          |
| 32  | Keep the current GUI switch                           | CUR                            | FST-B-25                                                      |
| 33  | Stale build outputs; the extra disk                   | N/A                            | —                                                             |
| 34  | Theme pick in the Electron onboarding                 | CUR                            | User-Onboarding.md Step 3; THM-9                              |
| 35  | Theme pick on agent-harbor.com                        | CUR                            | Website-Design-Brief.md; THM-9                                |
| 36  | One theme choice for the account                      | CUR                            | Themes.md THM-8a–8k; API.md § User Preferences                |
| 37  | Work on platform pages                                | CUR                            | portal-and-admin.md PORT-110; above                           |
| 38  | Lone requirement card: "Two text columns"             | CUR; OUT residue fixed         | right-sidebar.md RSB-15                                       |
| 39  | UI actions write directly, routed to the executor     | NI server; CUR WebUI           | UI-Actions-On-Session-Files.md; SSR-REQ10                     |
| 40  | Strip tiles: "Full height"                            | CUR; quote added               | Fleet-Summary.md § The top row                                |
| 41  | Theme names: no company names                         | CUR                            | Themes.md THM-2                                               |
| 42  | Add the disk to the btrfs pool                        | N/A                            | —                                                             |
| 43  | Caches in `~/.cache/ah`                               | N/A                            | —                                                             |
| 44  | Gaze reading: approve the amendment                   | NI (approved, planned)         | Eye-Tracking.md § Reading estimate; Operator-Capacity.md S6   |
| 45  | Dotfiles: merge into main                             | N/A (done)                     | —                                                             |
| 46  | Operator-capacity defaults: "Keep the guesses"        | OUT, fixed                     | Operator-Capacity.md status, § Configuration; suite status    |
| 47  | Pipe fields `input_bytes`, `signal`: "Add both"       | NI                             | Command-Execution-Tracing.md CET-REQ3                         |
| 48  | Delete the fixture banner                             | CUR                            | home.md; LSB-28                                               |
| 49  | Dark default: Graphite                                | CUR; OUT residue fixed         | Themes.md THM-5a; Design-System.md; README.md                 |
| 50  | Platform landing: merge into platform agents          | CUR                            | above, "Platform pages migrated"                              |
| 51  | CPU as a time series (average, highest, lowest)       | CUR; strip residue fixed       | Fleet-Summary.md § Fleet CPU over time                        |
| 52  | Rethink the popup from first principles               | NI (under redesign)            | Fleet-Summary.md § What the summary is for; Fleet-Popup.md    |
| 53  | A group of one call expands directly                  | CUR                            | activity-feed-gui.md FST-B-39a                                |
| 54  | Fork point marker, dismiss, no dimming after          | CUR; OUT residue fixed         | TDP-REQ7; FST-B-57; FEED-39, FEED-40; CARD-36                 |
| 55  | "Fork Instructions" label                             | CUR                            | CARD-36; TDP-REQ7                                             |
| 56  | No yellow fork borders                                | CUR                            | CARD-36                                                       |
| 57  | Question popups continue the collapsed rows           | CUR                            | feedback.md FB-5, FB-26–28; TDP-REQ22                         |
| 58  | "Fork starts here" (now the card at the fork point)   | CUR                            | FST-B-57; TDP-REQ7                                            |
| 59  | Animations controlled by one setting everywhere       | CUR; OUT and Electron fixed    | Design-System.md § Motion (incl. "Other surfaces"); WUI-HF-12 |
| 60  | A knob for animation speed                            | CUR WebUI; NI server (planned) | Design-System.md § Motion; SET-51                             |
| 61  | Specs and implementation both                         | N/A                            | Meta rule                                                     |

**Counts** (61 requests, by first code): CUR 44, NI 10, N/A 6, OUT 1, MISS 0,
pending merge 0. Six CUR rows carried contradicting text elsewhere (#15, 20,
38, 49, 54, 59) and two had a missing part (#21, #59); all of them and the
OUT row (#46) are fixed on this branch, except #59's TUI and tray (below).
The 17 coordinator items checked beside them (K1–K17) are all CUR.

**Not WebUI design work** (owner):

- **server/crates:** `motion` and `motion_speed` in `UserPreferences` and
  `merge_preferences` (API.md ☐; #60); the theme's account mirror on a local
  hub and the `400` validation (API.md ☐).
- **server/crates (executor holder):** UI actions on session files: the
  route to the session's holder, the structural edit with optimistic
  concurrency, the `ah agent notifications` notification (UIA § Rust work items;
  #39).
- **server/crates:** `PipelineStage.input_bytes` / `.signal` in the contract
  and TS types, and the recorder's producer (CET-REQ3; #47).
- **server/crates and the Manager:** operator capacity: signals S1–S6 and G6;
  the balance and operator supply (G2, G3, G7, G8); the Prometheus metrics
  (§5.2); the remedies: dreaming, interview, knowledge base (#1–#3, #5, #7,
  #8).
- **Front-end surfaces / eye tracking (FES-M16):** the approved gaze reading
  estimate (#44).
- **fleet-pulse agent and the operator:** the dialog and tray redesign: the
  operator picks concept A, B or C (`Experiments/FleetDialogConcepts`), the
  agent wires it and deletes the experiment stories (#52). Also the chart
  rendering items not built yet: monotone curves between samples, half-pixel
  alignment of horizontal reference lines, sizing to the device pixel ratio
  (Fleet-Summary.md § Charts, Anti-aliasing; #21).
- **server/crates (CLI):** `ah webui` opening `/welcome` after its first-run
  wizard (THM-9 ☐).
- **TUI / tray:** motion applies to all surfaces (the operator, 2026-11-25),
  so the TUI and the tray popup follow `ui.motion` / `ui.motionSpeed` too
  (#59; Design-System.md § Motion "Other surfaces"). Owners: the TUI, the
  Rust/gaps agent; the tray, the Slint fleet-popup session.

**Uncertain points in the audit:**

- #40: the audit was unsure what the "Full height" question asked. The
  coordinator confirmed it: keep the tiles filling the 34 px header row
  rather than padding them inside it. Recorded in Fleet-Summary.md § The top
  row.
- #59: resolved: the operator answered that motion applies to all surfaces,
  the TUI and the tray popup included; both are ☐ planned with their owners
  above.
