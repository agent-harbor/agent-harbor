<!-- cspell:disable -->

# WebUI baseline review (design campaign start)

The starting state of the WebUI visual design iteration campaign
([README.md](README.md), [WebUI-Design-Brief.md](../WebUI-Design-Brief.md)),
reviewed per review group against the design brief and each surface brief,
with the operator's direction: improve the current design by fixing its
imperfections (no redesign); a modern mainstream design for professional
developers with a slight bias towards power users; recognizable affordances
(buttons, inputs, chips, tabs, popup edges, active states); popups and the
right sidebar first; the macOS window controls drawn over the app
(WUI-SH-9).

## Captures

- Round `baseline`, captured 2026-11-23 from Storybook (127.0.0.1:6061) at
  commit `3d3a0e55ca`, every page story with the macOS window controls
  (`--window-controls macos`): 3076 PNGs in 27 review groups under
  `~/.cache/ah/design-captures/baseline/` (not in git).
- `manifest.json` SHA-256:
  `262c45019f4923b2795cc5237df98c64d4dc9ab109b884eef1144b5a637ae9a9`.
- Sampled for review (1518 captures): per story the 1600 px capture (or the
  story's only size) in dark and light, plus 900 and 1920 px in dark where
  captured; the `popups`, `sidebars`, `states-modals` and
  `states-right-sidebar` groups in full; `components`, `secondary-pages`,
  `states-auth` and `states-top-bar` one theme per story (alternating);
  `states-feed` and `states-portal-admin` every third story, one theme
  (alternating). Each group's section lists the exact captures with their
  SHA-256 (the file is `<group>/<story>-<width>-<theme>-wc-macos.png`;
  paths in the findings are relative to the round directory, `baseline/`).
- Each group (or part of a large group) was reviewed by one sub-agent that
  viewed every image of its list side by side.

## Excluded from fixes in this campaign

`feed`, `states-feed` (the activity feed, being integrated elsewhere),
`states-top-bar` (breadcrumb and workspace counters) and
`states-workspace-index` are reviewed here, but the fixes are routed to the
teams changing them.

## Capture and story defects (not design findings)

Reviewers found these across groups; they are fixed before the first
iteration round so that the rounds can be judged:

- Light-theme component stories render on the dark Storybook canvas
  (`backgrounds` stays `dark`), so edges and backdrops in light cannot be
  judged there.
- Fullscreen component stories (`changes-sidebar--*`,
  `components-workspacesidebar--*`, LLM view components) get the traffic
  lights although they are not at the window's corner.
- Manrope is bundled (`public/fonts`) but no `@font-face` loads it, so every
  capture (and the app) renders a fallback sans.
- Stories that do not show their named state (identical captures): the
  channel wizard steps, `feedback-answer-fails`, `model-switch-fails` /
  `model-dialog-agent-switch` (swapped), `multi-model-spend` =
  `cost-popup-open`, `sessionbreadcrumbs--dropdown-open`,
  `taskdiffsummary--*` light = dark, `components-layout-navbar--*` blank,
  dashboard `with-status-filter` = `default`, several auth/portal states.

## Ratings

| Group                             | Rating            | Group                     | Rating   |
| --------------------------------- | ----------------- | ------------------------- | -------- |
| popups                            | 4 (parts 4, 4, 5) | states-modals             | 4 (4, 5) |
| states-right-sidebar              | 4 (4, 4, 5)       | sidebars                  | 5        |
| shell                             | 5                 | states-left-sidebar       | 5        |
| instruction-card                  | 3 (4, 3)          | states-instruction-card   | 4        |
| center-views                      | 5                 | feedback                  | 4        |
| states-feedback                   | 4                 | components                | 4 (4, 5) |
| themes                            | 4                 | states-task-details       | 5 (5, 5) |
| states-home                       | 4                 | states-dashboard          | 4        |
| states-status-bar                 | 5.5               | secondary-pages           | 4        |
| states-settings                   | 4                 | states-auth               | 5        |
| states-arena-leaderboard          | 4                 | states-portal-admin       | 5        |
| cross-screen                      | 4                 | feed (excluded)           | 4        |
| states-feed (excluded)            | 5                 | states-top-bar (excluded) | 5        |
| states-workspace-index (excluded) | 5                 |                           |          |

## Cross-cutting problems (fix at the token or shared-component level)

1. Dark `--text-muted` (#475c85) is 2.3–2.6:1 on the section, popup and
   hover surfaces: metadata, placeholders, headings, counts, gutters fail
   WUI-HF-4 app-wide.
2. Light theme uses dark-theme hues as text: status and accent chips
   (PROPOSED, Question, Running, ADDED/MODIFIED), banners, cyan titles,
   amber/yellow warnings at 1.3–2:1. There are no light text tones for
   the status colours, and many components hard-code `*-300`/`*-400`
   Tailwind shades.
3. Light diffs are unreadable: `DiffViewer.tsx` hard-codes the dark added /
   removed row fills (#193223 / #3c1923) under the light syntax colours; the
   "N files changed" summary bar is a black slab.
4. Hard-coded dark panels in light: the question/feedback form
   (`bg-gray-900`), SessionCard, the TUI slab (#0b0f14), tom-select, the
   feedback popover.
5. Weak control boundaries: dark `--border-interactive` (#1e2a3f) and the
   input fill make filter boxes, selects, the composer and toggle tracks
   ~1.1–1.5:1; light cards and ghost buttons are white on white
   (Stop/Cancel/Share ~1.3–1.6:1). Fails WUI-HF-5.
6. Popups are not one surface: fills, borders, radii, paddings and type
   differ; mono leaks into popup labels; text goes down to 9–10 px; the
   dark popup edge is ~1.9:1 against the chrome.
7. Anchored popups open as centred modals or at the wrong place: the
   sidebar pie popup, milestones / progress viewer, global search, the All
   shortcuts panel, the account menu, the model dialog, the context popup.
8. No shared modal frame: Advanced Launch differs between pages (mono on
   the task page), titles 14–18 px, radii 6–12 px, close buttons ~6 px,
   inconsistent backdrops.
9. The primary button has no single style: cyan with a neon glow, teal
   with dark text, outlined green Go, light blue with white text at
   2–3.7:1; Go is 10–11 px mono and looks disabled.
10. Text below the role minimums (9–10 px chips, labels, badges, status-bar
    hints) and targets under 24 px (22 px card buttons, pagers, close ×).
11. The right sidebar's tab bar wraps to 2–3 rows at ≤ 1000 px, pushing its
    filter ~37 px below the left one and clipping its placeholder; the diff
    file header overlaps (Modified chip over Load Full File) at 900 px.
12. Diff gutter: line numbers ~2.3:1 and ~10 px, no +/− markers (colour
    is the only signal); Load Full File / Previous / Next read as text.
13. Window-controls safe area missing on surfaces outside the shell: the
    lightbox toolbar, full-screen overlays, the Portal/Admin nav, the
    dashboard page (no top bar, an empty band beside the lights).
14. Selected, open and active states are weak: the left sidebar's selected
    row is a faint 1 px border; open popups show a focus-like outline;
    segmented controls have four selected styles (light Share selected is
    invisible).
15. Native selects, checkboxes, radios and date inputs bypass the design
    system in both themes.

## `popups`

Briefs: modals-and-popups.md top-bar.md.

**Group rating:** 4/10 (lowest part; parts: 4, 4, 5)

### popups (part 1 of 3)

**Rating:** 4/10. The popups in this part do not share one surface. Fills, borders, fonts (sans in some, mono in others), label styles, row heights and backdrops differ between neighbouring popups. Dark muted text and light-theme chips fail contrast almost everywhere. A third of the stories never show their popup at all.

P = `baseline/popups/`

**Findings** (most severe first):

1. [major] Advanced Launch dialog renders differently on two pages. On Task Details (`pages-taskdetails--advanced-launch-open` 1280/1600 dark+light, P`pages-taskdetails--advanced-launch-open-1600-dark-wc-macos.png`), every label, row, keycap row and button (`Cancel`, `Apply`) inherits JetBrains Mono. The same dialog on Home (`pages-home--advanced-launch-open`) uses sans. The title also differs ("Advanced Launch Options" vs "Advanced Launch Task"). The "Working Copy Mode" label runs into its select with 0 px gap, and the close × shrinks to an ~8 px glyph. Both variants use an 18 px bold title (POP-21 wants 16/600) and mix two section-label styles in one dialog: 14 px 600 uppercase `SEND TO` vs 12 px brand-coloured `FOCUS VARIANTS` (POP-22). Level: shared component (LaunchOptions modal; it inherits font from the composer container). Fix: put `font-sans` on the modal root (or portal it to `body`), use one section-label class (11 px 600 uppercase +0.04em `--text-secondary`), 16 px title, and a 28 px `barIconButtonClass` close button.
2. [major] Mono is used for ordinary UI labels (WUI-HF-3, POP-6, anti-pattern list):
   - account menu executor rows `Linux/macOS/Windows` (`components-layout-accountmenu--*-open` 1280 both themes)
   - workspace names in the switcher (`components-workspaceswitcher--dropdown-open`, `--with-index-counters`)
   - every label in the context and cost popups: `Occupancy`, `Model`, `Real cost`, `Auxiliary calls`… (`pages-taskdetails--context-popup` 1600/1920, `pages-taskdetails--cost-popup-open` 1600/1920)
   - the `Notifications` panel title.

   Level: local (several components). Fix: sans for labels; keep mono only for values, identifiers and keycaps, with `tabular-nums` on the sans figures.

3. [major] Dark muted text on `--surface-popup` fails WUI-HF-4 / POP-45 (≈2.4:1). Places:
   - filter-key menu descriptions ("Branch (#)", "Session working on it (@)") in `changes-sidebar--filter-key-menu-open` and `pages-taskdetails--changes-filter-help-open`
   - range-comment quote and "To the Manager…" hint (`changes-files-panel--range-comment-open`, `changes-areq-card--range-comment-open`)
   - result descriptions and % scores (`components-layout-globalsearchpanel--with-results`)
   - card bodies and dates (`components-layout-notificationpanel--default`)
   - API-key explanation lines (`pages-taskdetails--cost-popup-open`)
   - struck-through deliverables (`components-workspacesidebar--pie-popup-open`)
   - email and "online" in the account menu.

   Level: token. Fix: dark `--text-muted` → #8190b6.

4. [major] Account menu is mis-anchored and overflows. It opens ~340 px below its trigger and sticks out past the right edge, so the captures come out 1484 px and 1384 px wide instead of 1280. That means a horizontal page scroll (POP-11, POP-12, criterion 9). Stories: `components-layout-accountmenu--local-mode-open` 1280 dark/light (P`components-layout-accountmenu--local-mode-open-1280-dark-wc-macos.png`) and `--platform-mode-open` 1280 dark/light. Level: shared (popup positioning). Fix: the shared anchored-popup helper with end-edge alignment, a 4 px gap and an 8 px viewport clamp.
5. [major] Centred modals where anchored popups are specified (POP-8 anti-pattern):
   - The workspace-sidebar progress (pie) popup is a centred 512 px modal with a `blur-md` backdrop. It also has a 10 px Milestones/Sessions segmented control, a ~12 px close glyph, body content cut off at the bottom, and "Overall Progress 0%" while 9/19 deliverables are done (`components-workspacesidebar--pie-popup-open` 1600 dark/light).
   - Global search opens as a centred panel on a 100 % black backdrop instead of anchoring under the search box (`components-layout-globalsearchpanel--with-results` 1280).

   Level: shared component. Fix: anchored `.popup-surface` (`--popup-w-lg`, max 70vh, internal scroll); no blur.

6. [major] Popup edges are weak in light theme, and in dark against cards (POP-2, WUI-HF-5).
   - Light: popups over white feed or cards (context and cost popups, filter-key menu over requirement cards, IDE popup) rely on a ~1.8:1 grey border plus a faint shadow. The account menu's internal dividers vanish entirely in light.
   - Dark: the range-comment popover (#16213a) over the dark card shows only a hairline edge (`changes-files-panel--range-comment-open` 1600 dark).

   Level: token. Fix: light `--border-popup` #8a94a6; dark `--border-popup` #5a6f9c, or `--surface-popup` #1c2945; `--border-subtle` dividers inside popups at ≥1.3:1 in light.

7. [major] Text below the WUI-HF-2 / POP-6 floor:
   - ~9 px: `default` tag in the workspace switcher; `Admin`/`Operator` badges and `EXECUTORS` label in the account menu
   - ~10 px: filter-key descriptions; range-comment footer hint; `Searches:` row and `SEMANTIC` chip in global search; workspace counter chips; pie-popup tabs and chips.

   Level: token / shared. Fix: 11 px floor for metadata and chips, 13 px for items.

8. [major] Targets and density (WUI-HF-7, POP-5, POP-48):
   - Filter-key menu rows are 24 px tall with 0 px container padding, so the highlighted row touches the border (`changes-sidebar--filter-key-menu-open`, `pages-taskdetails--changes-filter-help-open`).
   - Range-comment `Cancel`/`Send` are ~22 px.
   - IDE `Copy` buttons are 24 px, and borderless in dark.
   - Filter-options native `<select>`s are ~22 px tall with the OS look (`pages-taskdetails--changes-filter-options-open`).

   Fix: 4 px container padding, rows `py-1.5 px-3 min-h-7`, 28 px buttons, styled selects.

9. [major] Light-theme chips and badges fail contrast (~1.6–2.2:1): `PROPOSED` (cyan on pale cyan), `Modified` chip in the files panel, `Question` chips in the questions rows, search kind chips `MILESTONE`/`MEMORY`, memory-browser category chips (`Decision` orange on cream). Stories: `pages-taskdetails--*` light, `components-layout-globalsearchpanel--with-results` light, `components-taskdetails-memorybrowser--single-file-open` light. Level: token. Fix: light chip text at the 700 tone of each hue (≥4.5:1) on the 50/100 fill.
10. [major] Diff is broken in light theme (in these captures, not a popup). `changes-files-panel--*` 1600 light shows the diff with dark-theme row backgrounds and light-theme syntax colours, so most code is invisible. The "3 files changed" bar is also black in light (P`changes-files-panel--file-list-open-1600-light-wc-macos.png`). Level: token (diff theme vars). Fix: theme-aware diff row tokens.
11. [major] Four stories never show their popup (closed trigger only), so they cannot be reviewed: `common-modelsdropdown--default`, `common-tooltip--on-icon-button`, `components-taskdetails-contextwindowindicator--expanded-tooltip`, `components-workspaceswitcher--with-template-picker` (1280 both themes). Their harness frames also ignore the theme: a white frame on a dark page in dark theme for the context indicator, a dark page around light frames everywhere. In light, the tooltip trigger keeps a dark `bg-gray-800`-style fill. Level: stories / harness. Fix: play functions that open the popup; theme the body background.
12. [minor] Modal frame details:
    - The template picker shows a focus outline on the dialog container itself (white in dark, a black/white double ring in light).
    - Its title is 18 px bold; its close × is ~12 px.
    - Card titles (16 px) outrank the section headings (14 px bold).
    - The disabled `Create workspace` looks enabled in dark.
    - `Cancel` and `Create` baselines are 2 px apart.

    Story: `components-workspacetemplatepicker--default` 1280. Fix: `outline-none` on the dialog with the ring on the first field; POP-21/POP-23 classes.

13. [minor] Backdrops vary (POP-20):
    - 100 % black (search, template picker)
    - `blur-md` (pie popup)
    - barely dimmed (dark advanced launch; light Task-Details advanced launch at 1600 looks undimmed)
    - grey slab with a blurred bottom edge (light notification panel).

    Fix: one `.modal-backdrop`: black/50 dark, slate-900/30 light, ≤ `blur-sm`.

14. [minor] Keyboard highlight and selection are fill-only, the same as hover (POP-9, WUI-HF-10): filter-key menu first row, the search active row, the memory-browser selected file. The dark context and cost popups colour group labels brand-blue while light shows them muted (POP-53). The filter-key menu stretches to 636 px at 1600 (POP-7). The IDE popup uses a muted text "Close" link instead of an × button, and its command text looks like Courier rather than JetBrains Mono. The switcher shows empty counter chips for "Open Source".
15. [minor] Window controls on component stories with no safe area:
    - The traffic lights sit on the card title (`changes-areq-card--range-comment-open`), the `Requirements` tab (`changes-sidebar--filter-key-menu-open`), the files-panel header row and the "Local" label (`components-taskdetails-openinidebutton--…`).
    - They are absent altogether in the models dropdown, tooltip, context indicator, memory browser and workspace switcher captures.
    - Page stories (`pages-*`) are fine: the controls sit in the top-bar safe area with no collision.

**Pass/fail:**

- WUI-HF-2: fail (9–10 px tags, labels, hints)
- WUI-HF-4: fail (dark muted ≈2.4:1, light chips ≈1.6–2.2:1)
- WUI-HF-5: fail (light popup border ≈1.8:1, light dividers invisible, borderless dark Copy/Cancel buttons)
- WUI-HF-7: fail (24 px menu rows, 22 px buttons and selects)
- WUI-HF-8: partial (modal close buttons are ad-hoc tiny glyphs)
- WUI-HF-9: fail (focus outline on the dialog container; no visible keyboard-highlight indicator in menus)
- Criterion 7: partial (dark selects and secondary buttons barely read as controls)
- Criterion 8: fail (several surfaces, radii, label styles and backdrops; mis-anchored account menu; centred pie popup and search)
- POP-1: fail. POP-2: fail. POP-3: mostly pass (8 px popups, ~12 px modals). POP-4: n/a from stills. POP-6: fail. POP-8: partial (pie popup clipped). POP-11: fail (account menu). POP-12: fail (overflow). POP-19: partial (18 px titles, ad-hoc close). POP-20: fail. POP-25: not shown (tooltip story closed). POP-45: fail.
- Window controls safe area: pass on page stories; fail on component stories (overlap or missing).

**Top 3 fixes:**

1. Tokens:
   - dark `--text-muted` #8190b6
   - dark `--border-popup` #5a6f9c (or `--surface-popup` #1c2945)
   - light `--border-popup` #8a94a6 with stronger light `--border-subtle` for popup dividers
   - light chip text at hue-700

   This one change lifts most popups past HF-4/HF-5.

2. One `.popup-surface` + `.popup-menu-row` + `.popup-group-label` contract: 4 px padding, 28 px rows, 13 px sans items, 11 px 600 uppercase labels in `--text-secondary`, mono only for values. Apply it to the account menu, workspace switcher, filter-key menu, context and cost popups, the range-comment popover and the IDE popup, removing their call-site overrides. Route all of them through one anchored positioner (4 px gap, edge-aligned, flip and 8 px clamp) to fix the account-menu overflow.
3. One `Modal` shell:
   - `font-sans` root, so the Advanced Launch mono leak goes away
   - 16 px/600 title, 28 px close button, one section-label style
   - one backdrop token; focus on the first field, not the container.

   Convert the pie progress popup and global search to anchored popups.

**Cross-cutting notes:**

- Dark `--text-muted` on `--surface-popup`/section fails AA app-wide (feeds, sidebars, status bar).
- Light-theme status/category chips (PROPOSED, ADDED/MODIFIED, Question, kind chips) fail AA everywhere they appear.
- Mono-font leakage from container `font-mono` ancestors (composer/task-details) likely affects other portalled-less overlays.
- Diff colour tokens are not theme-aware in light (center/changes views).
- The Storybook harness does not theme the page background, and component stories lack a safe area for the window controls.
- Native `<select>` elements (filter options, IDE picker) bypass the design system in both themes.
- No popup has a keyboard-highlight indicator distinct from hover (POP-9), so this likely recurs in parts 2 and 3.

### popups (part 2 of 3) — task-details popups: spend, feedback form, lightbox, history filters, inbox, model dialog, Open in IDE, progress (pie), priority, row menu, Share, questions list

**Rating:** 4/10. Each popup works, but they look like a dozen separate components: fills, borders, radii, type (mono vs sans, 10–14 px), placement and theme handling all differ. The light theme has two outright rendering failures (blank Share segments and an always-dark question popover).

**Findings** (most severe first; severity = blocker | major | minor):

1. [blocker] Share popover, selected segments in light theme: the selected "Share the session" and "View only" segments render as empty light-cyan boxes with no visible label. The selected text colour (light/white) sits on a light brand tint, so the current choice can't be read. Fails WUI-HF-4 and criterion 7. Stories: `pages-taskdetails--share-menu-open` 1280 light (`baseline/popups/pages-taskdetails--share-menu-open-1280-light-wc-macos.png`), 1600 light (`…share-menu-open-1600-light-wc-macos.png`). Level: shared component (segmented control in the Share panel). Fix: selected segment = `--brand-primary` fill with `--text-inverse`, or `--surface-selected` fill with `--text-heading` and a 1 px `--brand` border. Never a light tint with inverse text.

2. [blocker] Question/feedback popover in light theme: the expanded question panel ("Which refresh-token rotation policy should ship?") keeps a dark navy fill (#0f172a-like) in the light theme. It is dark in both themes, which breaks criterion 12 and POP-1. In both themes the custom-form iframe has a fixed height that doesn't match its content. In dark, the radio list is cut off mid-"Legacy" with no scroll cue, and the Comment field and "Send the policy" button are hidden. In light there is a ~250 px empty white band under the button. Stories: `pages-taskdetails--feedback-custom-form` 1280/1600 dark+light (`…feedback-custom-form-1280-dark-wc-macos.png`, `…-1280-light…`, `…-1600-dark…`, `…-1600-light…`). Level: shared component (feedback/question popover + custom_form frame). Fix: use `.popup-surface` (theme token fill). Size the iframe to its content height (postMessage resize), capped at 70 vh with an inner scroll, and show a fade/scroll affordance when clipped.

3. [major] Popup surface is not shared, so fill, border, radius, padding and type vary between popups. Examples: the spend/cost panel is set entirely in mono 12 px (labels like "Real cost", "Auxiliary calls", "Compaction"; violates WUI-HF-3). The row menu uses 14 px sans with a weaker border and softer radius. Open in IDE and priority use 13 px sans. The progress popup uses 10–11 px tabs and 10 px status chips. The model dialog uses 12 px items with 10 px mono ids. The history filter panel uses 10 px "No values yet"/"On or after". Fails POP-1, POP-5, POP-6 and WUI-HF-2 (10 px text). Stories: `pages-taskdetails--cost-popup-open` 1920 light, `--multi-model-spend` 1600 dark/light, `--row-menu-open` all, `--open-in-ide-menu-open` all, `--priority-menu-open` 1280 dark, `--pie-popup` all, `--history-search-options-open` all. Level: token + shared component (`.popup-surface`, menu row class). Fix: every container uses `.popup-surface` (8 px radius, one border, one shadow). Menu rows are 13 px sans, 28 px tall, 6×12 padding. Group labels are 11 px 600 uppercase. Metadata is 11 px. Mono only for figures/ids (tabular numerals); labels go back to sans.

4. [major] Popup edges and control boundaries are too weak in dark (WUI-HF-5 / POP-2). The Open in IDE menu, row menu, inbox list, spend panel and Share panel are separated from the chrome by roughly a 1.1:1 fill difference and a ~1.9:1 border. The row menu ("Show hidden events here (10)") almost dissolves into the feed. Inside the Share panel, the two `<select>`s ("People in your org", "24 hours") and the unselected segments ("Can suggest", "Can drive") have near-invisible outlines. Stories: `--row-menu-open` 1280/1600 dark, `--open-in-ide-menu-open` 1280/1600 dark, `--share-menu-open` 1280/1600 dark, `--inbox-list-open` 1280/1600 dark. Level: token (`--border-popup`, `--border-interactive`). Fix: dark `--border-popup` ≈ #5a6f9c (or `--surface-popup` ≈ #1c2945 plus the existing border). `--border-interactive` uses the same ≥ 3:1 value for selects and segments.

5. [major] The model dialog moves around and has no anchor. At 1280 it opens floating mid-screen (y≈380–620), covering the feed and the right sidebar's approval cards, with no backdrop and no link to its trigger. At 1600 it sits above the composer. POP specifies an anchored popover from the composer's model chip (anti-pattern list: "a centred modal where an anchored popup is specified"). At 1280 the composer hides the model and cost chips entirely, so the trigger isn't visible at all. This is also why `--multi-model-spend` 1280 dark/light shows no popup. Stories: `--model-dialog`, `--model-dialog-agent-switch`, `--model-switch-fails` 1280 vs 1600 both themes; `--multi-model-spend` 1280 dark/light (`…multi-model-spend-1280-dark-wc-macos.png`). Level: shared component (`ModelSwitchDialog.tsx`, composer chip row). Fix: anchor to the model chip: 4 px above it, start edge aligned, flipping per POP-11/12. Keep the model chip visible at 1280 (or move it into an overflow that still anchors the popup).

6. [major] Primary buttons in light theme are white text on light cyan: "Switch model", "Switch agent…" and "Copy link" are around 2:1. The disabled "Switch model" (pale cyan, white text) is barely distinguishable from enabled. Fails WUI-HF-4 and POP-23. Stories: `--model-dialog` 1280/1600 light, `--model-dialog-agent-switch` 1280/1600 light, `--model-switch-fails` 1280/1600 light, `--share-menu-open` 1280/1600 light. Level: token (`--brand-primary` / button primary class). Fix: in light, primary uses a darker brand fill (cyan-700 ≈ #0e7490, ≥ 4.5:1 with white) or dark text on the cyan. Disabled uses `--surface-hover` fill, `--text-muted` and `cursor-not-allowed`.

7. [major] Warning and kind labels are unreadable on light surfaces. In light, the model dialog's "Another agent software: the session is stopped and resumed." is yellow-400 on white (~1.6:1). In the all-questions list and the question bar chips, "Question"/"Notice" are yellow on white or orange tint (~1.8:1). Fails WUI-HF-4 and POP-45. Stories: `--model-switch-fails` 1280/1600 light, `pages-taskdetails-questions--all-questions-open` 1280/1600 light, the question bar in all light captures. Level: token (`--status-warning` text tone). Fix: a `--status-warning-text` for light (yellow-700/amber-700 ≈ #a16207), and keep yellow-500/600 for fills only.

8. [major] Lightbox: the header counter "1 / 2" sits under the macOS traffic lights. The red/amber/green dots overlap the "1 / 2" glyphs at x 16–70 in every capture, so the reserved safe area isn't honoured (WUI-SH-9). The dim behind the frame is about 75–80 %, so the shell's text stays legible through it (POP-28: 85–90 %). The annotation tool chips (Draw/Box/Strike/Comment) are about 20 px tall (WUI-HF-7). At 1280 dark the left ‹ button is cut off by the image frame. Stories: `--feedback-lightbox-open` 1280/1600 dark+light (`…feedback-lightbox-open-1280-dark-wc-macos.png` etc.). Level: shared component (lightbox header in `feedback-attachments.tsx`). Fix: pad the lightbox header start by the safe-area inset (~76 px) or move the counter after the title. Set the backdrop to black 88 %. Make the tool chips 28 px. Put the ‹/› buttons 8 px outside the frame with a ≥ 3:1 ring.

9. [major] Progress (pie) popup content is clipped and has low contrast. The last milestone is cut mid-row ("Deliverable 3 of 3") at the popup's bottom edge with no fade or scrollbar cue. Strikethrough completed deliverables are teal-on-teal at roughly 2–2.5:1 in both themes. The "Completed", "In Progress", "Current" and "Planned" chips are 10 px. The Milestones/Sessions tabs are about 22 px tall with 11 px labels. Milestone cards use saturated tinted fills (green/teal), which is louder than the rest of the app (criterion 4). Stories: `--pie-popup` and `--pie-popup-clipboard-refuses` 1280/1600 dark+light. Level: local (progress popup). Fix: show a bottom fade plus the quiet scrollbar on hover. Completed items use `--text-secondary` with strikethrough (≥ 4.5:1), not the status colour. Chips are 11 px. Tabs are 28 px. Card fills use `--surface-card` with a 2 px status rail.

10. [major] Some state stories never reach their state. `--pie-popup-clipboard-refuses` is pixel-identical to `--pie-popup`, with no error, toast or inline "Couldn't copy" message. `--model-switch-fails` shows the pre-switch warning, not a failure message (POP-10 error state). Stories: `--pie-popup-clipboard-refuses` all, `--model-switch-fails` all. Level: story/local. Fix: drive the story to the post-action state. Render the error inline in `--status-error` text at AA (with Retry for the switch) or as an error toast.

11. [minor] Menu row states aren't distinguishable. Priority menu: the "✓ Normal" check pushes the label right instead of sitting in a reserved 16 px leading column, so labels don't align. The highlight fill is the only cue, with no leading brand indicator (POP-9). Open in IDE, the inbox list and the all-questions list show no keyboard highlight and no current/selected marker. Rows 1–3, the ones currently shown in the bar, are not marked in the all-questions list. The "10." row's label columns shift left compared with rows 1–9. Stories: `--priority-menu-open` 1280 dark, `--open-in-ide-menu-open` all, `--inbox-list-open` all, `pages-taskdetails-questions--all-questions-open` all. Level: shared component (menu row). Fix: a fixed 16 px check column, a 2 px `--brand` leading bar for keyboard highlight, tabular right-aligned index numbers in a fixed width column, and current rows marked with a check or tint.

12. [minor] Anchoring and gaps are inconsistent. The inbox list's bottom edge touches the bell trigger (~2 px gap vs 4 px). The row menu opens at a different spot at each width (y 290 at 1280, y 274 at 1600, y 232 in 1600 light), not aligned to a visible trigger. It also covers the end of the feed line it belongs to ("I'll interru…"). The all-questions list covers the question bar it lists. Fails POP-11. Stories: `--inbox-list-open` all, `--row-menu-open` all, `-questions--all-questions-open` all. Level: shared component (popover positioning). Fix: one floating-ui placement helper with offset 4, start/end alignment by trigger half, flip, and an 8 px viewport clamp.

13. [minor] The history search options open as an inline panel that pushes the conversation list down, not as a popover. Inside it, "No values yet" and the date labels are 10 px and dark muted (~2.6:1). In light, the filter button's focus/pressed ring is a 2 px black ring, not `--brand` (WUI-HF-8/9). Stories: `--history-search-options-open` 1280/1600 dark+light. Level: local + token (`--text-muted`). Fix: 11 px metadata at the fixed muted token. Pressed state per `barIconButtonClass` (brand glyph plus brand focus ring). If it stays inline, give it a `--surface-card` fill and a ≥ 3:1 edge.

14. [minor] The spend panel's secondary lines ("API key: real = API-equivalent (6 requests)…", "list prices, table 2026-11-10.1") use dark `--text-muted` on the popup fill (~2.4:1). The checkbox "Show real cost" is set in mono. Stories: `--multi-model-spend` 1600 dark, `--cost-popup-open` 1920 light. Level: token. Fix: the muted token fix from WUI-HF-4 (#8190b6 dark / #6b6b6b light), and sans for labels.

**Pass/fail:** WUI-HF-2 fail (10 px chips and filter metadata, 10 px mono ids in model dialog). WUI-HF-4 fail (light Share segments invisible, white-on-cyan primaries, yellow warning/kind text, dark muted text in spend/filters). WUI-HF-5 fail (dark popup edges, Share selects/segments). WUI-HF-7 partial (menu rows ≥ 28 px pass; lightbox tool chips ~20 px, Open in IDE chevron trigger ~16 px wide, progress tabs ~22 px fail). WUI-HF-8 partial (bar triggers show a pressed ring, but the filter button uses a black ring in light). WUI-HF-9 partial (focus ring visible on triggers; no keyboard highlight visible in any list). Criterion 7 fail (selected Share segment unreadable, disabled vs enabled primary indistinct, no current-row marker). Criterion 8 fail (no shared surface, model dialog unanchored, clipped iframe/progress content, inconsistent offsets). Window controls safe area: pass for the shell captures, fail for the lightbox (counter under the traffic lights).

**Top 3 fixes:**

1. Put every popup on `.popup-surface` with a dark border that reaches 3:1 (#5a6f9c). Use one menu-row class (13 px sans, 28 px, 6×12, check column, brand keyboard bar). Remove mono from labels. This fixes findings 3, 4, 11 and 14 across the group.
2. Fix the light-theme brand tokens: primary button fill or text pairing, the selected-segment pairing, and a dark `--status-warning-text`. Make the question/feedback popover use the theme fill. This fixes findings 1, 2, 6 and 7.
3. Anchor the model dialog to its composer chip (and keep the chip visible at 1280). Size the feedback iframe and progress popup to their content, with a 70 vh cap and scroll cues. Pad the lightbox header for the traffic lights.

**Cross-cutting notes:**

- Light `--brand-primary` used as a fill with white text fails AA everywhere it's a button (approval "Approve" chips, composer "Go" and model/Share primaries likely share it).
- The light "Question" chip (yellow on orange tint) in the question bar is unreadable on every Task Details capture; check all `--status-warning` text usages.
- Dark `--text-muted` at ~2.4–2.6:1 shows up in popups, filter panels and right-sidebar metadata ("specs/OAuth2.md" lines).
- Hard-coded dark surfaces ignore the theme in the light build (question popover); grep for `bg-slate-900`/`bg-gray-9xx` in feedback components.
- Popover placement isn't centralised: offsets, alignment and per-width jumps differ. One positioning helper would fix the whole popups group.
- Segmented controls (Share mode, history Kind/Origin, model agent tabs, progress Milestones/Sessions) each use a different selected style and height. They need one shared component.

### popups (part 3 of 3): top-bar and status-bar popups, task-details popovers and modals

**Rating:** 5/10. The light-theme popups mostly have readable edges and the menus look calm. But the group does not read as one surface: there are three or four type families (14 px mono, 12 px sans, 10 px mono, 9 px tags), widths and paddings differ, one popup is dark in light theme, anchored popups appear as centred modals, and two captures are broken.

**Findings** (most severe first):

1. [blocker] All shortcuts panel: the description column is clipped at the panel's right edge ("Turn, Conversation, Request, Response…", "The exchange's menu: this moment in t…") with no ellipsis or wrap. This fails criterion 6 and POP-7. Stories: `shell-top-bar--status-bar-all-shortcuts-open` 1280/1600 dark/light (`baseline/popups/shell-top-bar--status-bar-all-shortcuts-open-1280-dark-wc-macos.png`, `…-1600-light-wc-macos.png`). Level: local. Fix: width `--popup-w-md` (448 px) with `max-width: calc(100vw - 16px)`, the description column `min-width:0` and allowed to wrap, and the panel anchored to its `Ctrl+?` trigger (today it sits at the viewport's left edge, x=8, far from a trigger at x≈400). This violates POP-11.
2. [blocker] Manager popup prototype: the macOS traffic lights sit on the app logo and the sidebar toggle at top-left, so the safe area is not applied (WUI-SH-9). In light theme the frame stops at ~760 px and a dark band fills the rest. The popup header "MANAGER — MANAGER — OAUTH2 TASK" (10 px mono uppercase, lavender on white) and the status-bar "Message manager" chip are close to invisible (≈1.5:1). Stories: `prototypes-manager-followup-final-chevron-popup-ctrl-m--manager-popup-open` 1280 dark/light (`baseline/popups/prototypes-manager-followup-final-chevron-popup-ctrl-m--manager-popup-open-1280-light-wc-macos.png`). Level: local (prototype). Fix: apply the shell safe-area padding, set the frame to `min-height:100vh` with a themed background, replace the lavender text with `--text-heading` at 13 px 600 sans, and remove `border-purple-400/30` (POP-1).
3. [major] Question popup in light theme is a near-black panel (#111 fill, dark textarea, teal Submit) on a white page. This fails POP-53, criterion 12 and POP-1. A strip of the feed ("running / tests") also shows between the question list and the popup. Stories: `pages-taskdetails-questions--twelve-questions-seventh-open` 1280/1600 light (`baseline/popups/pages-taskdetails-questions--twelve-questions-seventh-open-1600-light-wc-macos.png`). Level: shared component (question form popup) using hard-coded dark colours. Fix: `.popup-surface` plus `--surface-input` for the textarea and the primary button token. Close the gap or attach the popup 4 px under the list.
4. [major] Popup item typography is not one scale (POP-6, WUI-HF-2/3). The hamburger and workspace switcher use 14 px **mono** labels. Priority, inbox and search use 12–13 px sans. Search detail lines are 10 px mono and the kind tags (SPEC/CODE/TEST/TASK) are ~9 px uppercase. The subsession menu footer and the conversation-search hints are ~10 px. Stories: `shell-top-bar--hamburger-open` all, `shell-top-bar--workspace-switcher-open` all, `shell-top-bar--search-completions` 1600 dark/light, `task-details-subsessionmenu--basic-hierarchy` 1280. Level: shared (popup item class). Fix: one `.popup-item` at 13 px/1.35 in Manrope, meta at 11 px, tags at 11 px 500, group labels at 11 px 600 uppercase +0.04em, and no mono except identifiers and keycaps.
5. [major] Dark-theme popup edge and muted text. Popup fill against the chrome is ≈1.08:1 and the border is ≈1.9:1, so the hamburger, priority and search edges against the top bar are hard to find, and only the shadow, which is invisible on #05070c, separates them. Muted text on `--surface-popup` (search detail lines, inbox preview "Should the pinned file list…", strip timestamps and "Starts a new session…", shortcut group labels, export option subtitles, milestone "Deliverables"/"Completed:" lines) reads at ≈2.4:1. This fails POP-2, POP-45, WUI-HF-4 and WUI-HF-5. All dark stories, e.g. `baseline/popups/shell-top-bar--status-bar-inbox-open-1280-dark-wc-macos.png`. Level: token. Fix: dark `--border-popup` #5a6f9c (or `--surface-popup` #1c2945) and dark `--text-muted` #8190b6.
6. [major] Anchored popups rendered as centred modals. The Task Progress Viewer (milestones view) and the Milestones viewer are centred 512 px dialogs with a backdrop. TOP-13 says they are anchored below the pie at 448 px. The branch row and copy button (TOP-14) are missing. The Milestones | Sessions switch has 10 px text, is ~22 px tall, and in light theme has no frame (cyan on pale cyan). Stories: `task-details-taskprogressviewer--milestones-view` 1280 dark/light, `task-details-milestonesviewer--open` 1280 dark/light. Level: shared component. Fix: render it as an anchored popover (portal, `--popup-w-md`, ≤70vh) and size the segmented control at 12 px text, ≥24 px tall, with a `--border-interactive` frame.
7. [major] Placement and gap break POP-11. The priority menu starts at y=50, 4 px **inside** the 54 px bar, and sits left of its trigger (x 355 vs 365). The workspace and search dropdowns also overlap the bar's bottom edge. The inbox popup's bottom (y 970) overlaps the status bar's top (968), so there is no 4 px gap. Stories: `shell-top-bar--priority-menu-open` all, `shell-top-bar--status-bar-inbox-open` all, `shell-top-bar--workspace-switcher-open` all. Level: shared (popover positioning). Fix: one `placePopover(trigger, {gap:4, align:'start'|'end'})` helper using the trigger rect, not the bar.
8. [major] Inconsistent width and padding (POP-5, POP-7). Measured widths: priority 160, hamburger 256, inbox 448, shortcuts 352, search 448, conversation search 672, workspace **384** (TOP-11 says 256). Measured inner padding: 12 px (hamburger, priority), 16 px (search, inbox, shortcuts, strip popup). Row heights: priority 28, hamburger 36, inbox ~65, shortcuts ~20. Stories: the shell-top-bar set. Level: shared. Fix: menus use a 4 px container and 6×12 px rows at ≥28 px, panels use 12 px padding, and widths come from `--popup-w-*`.
9. [major] Modal frames differ across dialogs (POP-19 to POP-23, POP-53). Titles: Export 18 px bold, Advanced Launch 18 px bold, LLM Request 14 px regular, Milestones as a muted uppercase label. Close buttons: the Launch and Milestones × is ~12 px with no 28 px target. Export has no header or footer divider in dark but has them in light. The Launch section headers are 14 px bold uppercase. The Launch "Apply" has a cyan glow in both themes. The light Export primary is blue text on pale cyan, not a brand fill, and Export uses native browser checkboxes. Stories: `task-details-exportdialog--default`, `task-feed-launchoptionsmodal--with-extras`, `task-details-llmrequestdetailmodal--session-tied-request`, `task-details-milestonesviewer--open`, all 1280 dark/light. Level: shared (Modal frame). Fix: one `<ModalFrame>` with a 16 px 600 title, a 28 px close, `--border-subtle` dividers in both themes, 11 px 600 uppercase section labels, a `--brand-primary` primary with `--text-inverse` and no glow, and token-styled checkboxes.
10. [major] Light-theme coloured chips and selected states are below AA. Examples: the selected Markdown card (cyan on pale cyan, ≈1.9:1), the "Completed"/"Current"/"In Progress" chips (≈1.6–2:1), the "PROPOSED" chips and the "Question" tag (yellow on pale yellow, ≈1.8:1), the strip popup's "Fork point" label, and the cyan task title in the bar (≈1.7:1). WUI-HF-4. Stories: `task-details-exportdialog--default` light, `task-details-milestonesviewer--open` light, `pages-taskdetails-questions--…` light, `shell-top-bar--strip-popup-moment` light. Level: token. Fix: chip text takes the -700 tone of each status (green-700, cyan-700, yellow-700) on its 10 % fill, and the light `--brand-primary` used as text is darkened to ≥4.5:1.
11. [major] Two broken captures. `task-details-sessionbreadcrumbs--dropdown-open` 1280 dark/light shows the breadcrumb with **no dropdown open** (`baseline/popups/task-details-sessionbreadcrumbs--dropdown-open-1280-dark-wc-macos.png`). The `task-details-subsessionmenu--basic-hierarchy` light capture shows the menu on a dark canvas next to an empty white 600×500 box. All component-level modal stories render the light theme over a black canvas, so the light backdrop (slate 30 %, POP-20) cannot be judged. Level: story or capture. Fix: open the dropdown in a play function, and use a themed page background with the real `ModalBackdrop`.
12. [minor] Menus do not mark keyboard highlight and current item per POP-9 and TOP-8. The hamburger shows no current page. The priority menu's check glyph pushes "High" 10 px right of the other labels, the menu has no chevron glyphs, and its 1–4 hint is 10 px. The inbox and search lists have no visible highlighted row in dark. The subsession menu marks the current row with cyan text plus a dot, which works. Level: shared. Fix: reserve a 16 px leading check column on every row, give the highlight `--surface-hover` plus a 2 px brand leading bar, and use 11 px keycaps.
13. [minor] Strip popup: the "Fork here" button is ~22 px tall (below the 24/28 px target, WUI-HF-7), the scrub-mode footer (TOP-31) is missing, and the label differs from the spec's "Create Branch". The popup also covers the title and workspace crumb, which TOP-31 allows. `shell-top-bar--strip-popup-moment` 1280/1600 dark/light.
14. [minor] Advanced Launch in dark: the off toggles (Enable Desktop, Figma Wireframing) are a grey knob on an almost invisible track, and the select and shortcut-row boundaries are ≈1.3:1 (WUI-HF-5 / criterion 7). The modal has no "Send to" section (POP-29). `task-feed-launchoptionsmodal--with-extras` 1280 dark.

**Pass/fail:** WUI-HF-2 fail (10 px detail, 9 px tags, 10 px segmented control, 14 px mono menus), WUI-HF-4 fail (dark muted ≈2.4:1, light chips and cyan text), WUI-HF-5 fail in dark (popup edge, toggles, selects) and pass in light for popup borders, WUI-HF-7 fail (×12 px closes, 22 px Fork here, 22 px segment), WUI-HF-8 partial (open-state ring on hamburger/workspace/inbox/shortcuts is consistent, the light priority trigger has no pressed state), WUI-HF-9 not verifiable (a focus ring shows only on triggers; the double black+cyan ring on the light workspace trigger is heavy), criterion 7 partial, criterion 8 fail (no single surface, padding or width scale; centred where anchored is specified; clipping), window controls safe area pass in all shell stories and fail in the Manager prototype (blocker). POP-1 fail, POP-2 fail (dark), POP-3 mostly pass (8 px popups, 8–12 px modals), POP-4 n/a, POP-6 fail, POP-8 pass, POP-11 fail, POP-12 fail (shortcuts clipped), POP-15/17 not verifiable from stills, POP-19 partial, POP-20 not verifiable (black canvas), POP-25/27 n/a, POP-45 fail. TOP-8 fail (mono, no current page), TOP-13 fail (centred), TOP-27 partial (dropdown placement right; type sizes fail).

**Top 3 fixes:**

1. Tokens: dark `--border-popup` #5a6f9c (or `--surface-popup` #1c2945) and dark `--text-muted` #8190b6. Light chip and brand text at the -700 tone (≥4.5:1). Together these clear most of the POP-2, POP-45 and HF-4 failures.
2. One `.popup-item` / `.popup-label` / `.popup-meta` type set (13 / 11 600 uppercase / 11, sans) plus `--popup-w-*` widths and one padding scale, used by the hamburger, workspace, priority, search, inbox, shortcuts, strip and subsession menu. Remove the mono labels and the 9–10 px tags. Fix the shortcuts clipping with a 448 px width and wrapping.
3. One `ModalFrame` (16 px 600 title, 28 px close, dividers in both themes, brand primary without glow, token checkboxes and toggles) and one `Popover` positioning helper (4 px gap from the trigger rect, portal). Move the Task Progress Viewer and Milestones to the anchored popover, and theme the question popup.

**Cross-cutting notes:**

- Dark `--border-popup` and `--surface-popup` are too close to `--surface-section`. This likely affects every popup and the right-sidebar popovers.
- Dark `--text-muted` fails on every popup and on chrome surfaces, app-wide.
- Light status-chip text (green, cyan, yellow on 10 % fills) fails AA wherever chips appear (right sidebar, feed, milestones).
- Light `--brand-primary` cyan used as text (bar title, Fork point, selected cards) is ≈1.7:1, app-wide.
- Several components hard-code dark colours (question popup, Manager prototype), so the light theme cannot fix them.
- Component modal stories render on a black canvas in light theme, so light-theme backdrop review is impossible for all modal groups.
- The off-state toggle track in dark is near-invisible. This probably affects every Switch (settings, launch options).

<details><summary>Captures reviewed (175)</summary>

| Story                                                                                  | Width | Theme | SHA-256                                                            |
| -------------------------------------------------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `changes-areq-card--range-comment-open`                                                | 1600  | dark  | `09c8852f7e4d81d28f0df4a3b89e44d543778361f7492d2930f4bb7314dfb9e2` |
| `changes-areq-card--range-comment-open`                                                | 1600  | light | `a92a6dabc8fc927f263f0d380039e0b2842f62d8e141999bb7ca4805f9e7ec2e` |
| `changes-files-panel--file-list-open`                                                  | 1600  | dark  | `490318110dc573c8dfd62dcf4456ade760aeafb00e0b2edd62c14fe8c40e8ca0` |
| `changes-files-panel--file-list-open`                                                  | 1600  | light | `97d984275f142c56ad7427ea50310c039916f5a8c958d724e0fb2f9751d2400c` |
| `changes-files-panel--range-comment-open`                                              | 1600  | dark  | `3d0fbeb8353adae984a988a296db2f11bdbb18b48b615bdf3271fad8831d5d48` |
| `changes-files-panel--range-comment-open`                                              | 1600  | light | `5c00141fe61460a7626218d895dfc8ac2fdfdea5a0a7d1afd4505d318e9318f3` |
| `changes-sidebar--filter-key-menu-open`                                                | 1600  | dark  | `5eadfb818d845742c1eddd4bf267b0ff2a28e8c8b956cc6d5df666cea48e22f9` |
| `changes-sidebar--filter-key-menu-open`                                                | 1600  | light | `b3020355469199c757849f5e803ab80265925bd8a322a74f5d2c4b7374d076f1` |
| `common-modelsdropdown--default`                                                       | 1280  | dark  | `adba7a2ea2b7e59acbd5d76c68a41572a26cbdfdfd2eda3d84d0551ad17f33e8` |
| `common-modelsdropdown--default`                                                       | 1280  | light | `5e07d1831a8843c2461a2642eefcf5ddf71282be66de731bfbda564d18e10ad4` |
| `common-tooltip--on-icon-button`                                                       | 1280  | dark  | `946526edf30e369ac86b4bb3f2387008cce151479d4e5b5c7ff0b215cba4c1bc` |
| `common-tooltip--on-icon-button`                                                       | 1280  | light | `ba588d971dbceb4ee5ca5d411f17cd334fc7eca3fae81fb6da2ca489bfa3d316` |
| `components-layout-accountmenu--local-mode-open`                                       | 1280  | dark  | `32598cd4319adfb262b0d0219f49dfded9af39813bf796015553759637c89727` |
| `components-layout-accountmenu--local-mode-open`                                       | 1280  | light | `39d12f22f639274eb3c0287327417304959db94cf880e3abdfed5d995d89e77b` |
| `components-layout-accountmenu--platform-mode-open`                                    | 1280  | dark  | `03014269182557a41807cac9eba8cfd8c1bd0d6d121fb1f81e9519d8e5d2f089` |
| `components-layout-accountmenu--platform-mode-open`                                    | 1280  | light | `57a2730eea62e7d4a3cb097efbb12114abc48334b6a1969da3e3a903195a2c1a` |
| `components-layout-globalsearchpanel--with-results`                                    | 1280  | dark  | `b138753042579927bf23ec4bd4464ef199f6d4123c4f5c071d648c63013bfc3a` |
| `components-layout-globalsearchpanel--with-results`                                    | 1280  | light | `e34f89ae1c5ee15f836d26395201524dadb10540f605d0f7ca930988ccea49ec` |
| `components-layout-notificationpanel--default`                                         | 1280  | dark  | `767c37670e058c5107118d9229327900a1b2c907e7f10009efbe3d3f51da9425` |
| `components-layout-notificationpanel--default`                                         | 1280  | light | `45fcb6f1c1f756d631443a273e7763bbbfd1e2465c6e61bd8a5e05d531f8b9cc` |
| `components-taskdetails-contextwindowindicator--expanded-tooltip`                      | 1280  | dark  | `4bc9fc5d45dc15a1e1c51576832c2b0ab992d102ecb012384659565655f84930` |
| `components-taskdetails-contextwindowindicator--expanded-tooltip`                      | 1280  | light | `7f291b92134aa1b26fbf5134719a88ba60085a95d313acb4c9a52e6586d0d176` |
| `components-taskdetails-memorybrowser--single-file-open`                               | 1280  | dark  | `cf892e17b69a40ae721535972dc88d26384a1d9fe1dabc7c3ca0113eca451d03` |
| `components-taskdetails-memorybrowser--single-file-open`                               | 1280  | light | `70dcbfc11a5c90ac85b04bc1c3edb92b87e1b002b746810fb85af646a38511d7` |
| `components-taskdetails-openinidebutton--story-task-details-open-ide-local-and-remote` | 1280  | dark  | `78016fbd4a1c2745a2ebca964f3e2f96727b0b4e09f8c0b2570fdd8928b6d8d8` |
| `components-taskdetails-openinidebutton--story-task-details-open-ide-local-and-remote` | 1280  | light | `a58dd6dd042d424a48f32909985c625d104953c60bc74ad521a70aecc6f8de30` |
| `components-workspacesidebar--pie-popup-open`                                          | 1600  | dark  | `2d03f264d4bff89c046b3b1a4a6730487fb9c123c15f552dd77d80d0c1ae51ca` |
| `components-workspacesidebar--pie-popup-open`                                          | 1600  | light | `c3e5a6835d5a5bc5092070cb1898a0a133b26b25cd611283a12cdfa971096f6d` |
| `components-workspaceswitcher--dropdown-open`                                          | 1280  | dark  | `3b959da4a20e43ac9419377d71aaf06c66fd2d2d23703b5844728e6189b529df` |
| `components-workspaceswitcher--dropdown-open`                                          | 1280  | light | `9620c4d185a8b47fdc3bf427aa864eb4bcd5373482a0eac4f3fc054b73295066` |
| `components-workspaceswitcher--with-index-counters`                                    | 1280  | dark  | `eb469e6726edb67576cd112612268540545a41a5c3968e67f0d1a223de10f76c` |
| `components-workspaceswitcher--with-index-counters`                                    | 1280  | light | `cdfe3c7c84c9bc04dd39dbe22d219f8c146fcf2eb74241f757664e9b0712b7da` |
| `components-workspaceswitcher--with-template-picker`                                   | 1280  | dark  | `284d185f08e78d1cac808d5a8e0a1f5848d8aa6d7367c77dd832fe8297626474` |
| `components-workspaceswitcher--with-template-picker`                                   | 1280  | light | `3ee45f730a99360dc0613ac328d6dd77099ce36dfe9e311a9f866b546eb65311` |
| `components-workspacetemplatepicker--default`                                          | 1280  | dark  | `3dc58200cec1fa3756762df7ce725d8fed6a32cfcaae3a3895a5d98db287e7cb` |
| `components-workspacetemplatepicker--default`                                          | 1280  | light | `e5302abcf11f0670d13f7cbaff9a073cec857cbfe69b8ad25c45ce5de5524b3c` |
| `pages-home--advanced-launch-open`                                                     | 1280  | dark  | `cfd1a6d7145b19704852836dfb6164125a249122688fd6a0317e84cf02a4bb70` |
| `pages-home--advanced-launch-open`                                                     | 1280  | light | `9eafb56ddb6b0c2adaef52588f6c35a1f7c0c3763da9a14d29b6f2d84038b85a` |
| `pages-home--advanced-launch-open`                                                     | 1600  | dark  | `bce8055316ac05831482ad769b6dfc567527d2e754dbcecc1d8ea00ed6006d51` |
| `pages-home--advanced-launch-open`                                                     | 1600  | light | `d81026a69f9f9a8dcd872e3f39d499d9f2f1c1592645654b16a690fb431ea79b` |
| `pages-taskdetails--advanced-launch-open`                                              | 1280  | dark  | `a597a0a5eb1ede66d96aa05a8c04bd05ab8c7dbf721cc78e422216a13d6b39c9` |
| `pages-taskdetails--advanced-launch-open`                                              | 1280  | light | `2093460beb8b7774b0de29721b479b3fbd5fe9e619b54a826bf624e455c4a1eb` |
| `pages-taskdetails--advanced-launch-open`                                              | 1600  | dark  | `638e3fae7c1a9d59e954739510141c7ae0dcd2cbd70f655b78adc6441bd64bae` |
| `pages-taskdetails--advanced-launch-open`                                              | 1600  | light | `7c948730c037d9184aa35d8873e135e92873a9651d77aa62b0382b913e3f91f6` |
| `pages-taskdetails--changes-filter-help-open`                                          | 1280  | dark  | `41e4c0f5e0ebb2fb6cb27a5c35f7aeffe697b62f0639daa7d286aaa92dda9367` |
| `pages-taskdetails--changes-filter-help-open`                                          | 1280  | light | `7560c345a0e6701320da965d9755f58eddcfcee2d0b7e8793cad866e95dfcbff` |
| `pages-taskdetails--changes-filter-help-open`                                          | 1600  | dark  | `0119cdcbbae90b79be8a7207c9443c20b9eda30e484b801c4624e831e8200f47` |
| `pages-taskdetails--changes-filter-help-open`                                          | 1600  | light | `e343da307c302eef66da2f723ad2b5229ae0fb2e02ca59922ba649c69de01d97` |
| `pages-taskdetails--changes-filter-options-open`                                       | 1280  | dark  | `254a11e46278e295ffaa7d0d77d85a2d9bb2b36dde07352e2a049ec6c3ffd668` |
| `pages-taskdetails--changes-filter-options-open`                                       | 1280  | light | `265b33b79a22d777f27ec551d364dbc7f5a0ecd067c441085c8c55584cb27d35` |
| `pages-taskdetails--changes-filter-options-open`                                       | 1600  | dark  | `a3960054b1a59ac3858ac86f0c830984c17a3117492836f55d46bfaf4c22cfba` |
| `pages-taskdetails--changes-filter-options-open`                                       | 1600  | light | `3104b90cf23860fab5d5f0dbf09ef64449d5f2341dcc881d360bee3711d335bf` |
| `pages-taskdetails--context-popup`                                                     | 1600  | dark  | `48f90eecf51c76fa3724c2df87c41435d6d65071bb04344298354df1d29be13f` |
| `pages-taskdetails--context-popup`                                                     | 1600  | light | `af4f2d76f7461ffe867b74b00bdff9367b24916fd87e5e1a6e269571595ecfd3` |
| `pages-taskdetails--context-popup`                                                     | 1920  | dark  | `c97937c3beaf056aa7b4760252df6f351b3b0158dbc82c910391879d66a5eccc` |
| `pages-taskdetails--context-popup`                                                     | 1920  | light | `e40ee1ae87b0db9bf1b5f27a090429778486c22348086168bc2e290ce1c3f90f` |
| `pages-taskdetails--cost-popup-open`                                                   | 1600  | dark  | `4378446985ab245e5ad2513e128331a3eef65672522bccb375cd5a08329a14bd` |
| `pages-taskdetails--cost-popup-open`                                                   | 1600  | light | `a163b51df833876eeda353b4d50a906b27d41b1a735e0b1db528d3f10470a65c` |
| `pages-taskdetails--cost-popup-open`                                                   | 1920  | dark  | `db3b6175c3ff3a5e69ce53836644f27e8d03541ab9d18ce5315aa48888e18eae` |
| `pages-taskdetails--cost-popup-open`                                                   | 1920  | light | `d355c31edf57f23eb55b2077afe58ca9dc5396bc84134981c51a7a20d3593831` |
| `pages-taskdetails--feedback-custom-form`                                              | 1280  | dark  | `5602155ca0efa0592d4b364cd1638c4f4a8453f807b564ab3a7290491d1e1316` |
| `pages-taskdetails--feedback-custom-form`                                              | 1280  | light | `c8dd9b3361e5319ff0ba16e11c5d8790d21cf3cd5309bdcbbcc0ffbae25bcc57` |
| `pages-taskdetails--feedback-custom-form`                                              | 1600  | dark  | `aad99c2ecd3a022574c440a6bab3c6e4f41813f51388a42c1c0f68cd44a96770` |
| `pages-taskdetails--feedback-custom-form`                                              | 1600  | light | `8da10a8e9ee9380dd00cbb678b57dfc0437e8ae5425c0d8eeee4607de8a35a3d` |
| `pages-taskdetails--feedback-lightbox-open`                                            | 1280  | dark  | `8029c5b56e4804679f6e6e834516ef5b6ee0723b9009ce130faa04018669a500` |
| `pages-taskdetails--feedback-lightbox-open`                                            | 1280  | light | `e50035e45e47e6b03a5f33d4f4bceea2344b69f35e55e7c51389b18717c98baf` |
| `pages-taskdetails--feedback-lightbox-open`                                            | 1600  | dark  | `0ae8a11e2e1a7c563637ffab535f64252d229c0714dbc5ec99c24c95a678b2da` |
| `pages-taskdetails--feedback-lightbox-open`                                            | 1600  | light | `acfe02b7094ed64008d1825b78333ccb258d755a9d5eef688a2cdce327c6c9f6` |
| `pages-taskdetails--history-search-options-open`                                       | 1280  | dark  | `a89354aa7d3389b77a11ff42fde3b0b3ffae1898e6f4b7f800e246e1b22c2445` |
| `pages-taskdetails--history-search-options-open`                                       | 1280  | light | `7224b574b1b3d7ef029c6dfa2294cec35b0bd7627066b39fdaf24c44f0d2fece` |
| `pages-taskdetails--history-search-options-open`                                       | 1600  | dark  | `f2680f0df8690642515bba64997fe93bca1c5e23dfaf3eb55c474d2af74bc603` |
| `pages-taskdetails--history-search-options-open`                                       | 1600  | light | `a97d7f16af6095b8b480d6d6c46cbae3118d2966568fd6687ca8bd1d050a49af` |
| `pages-taskdetails--inbox-list-open`                                                   | 1280  | dark  | `2eddb276cf3b00c98647e8570a1b17f9e8ee81ef99fede1f0a18dff0da3d854f` |
| `pages-taskdetails--inbox-list-open`                                                   | 1280  | light | `49bbe95bd8f913e91ea71ca8db3b5347ac76cb9f9343a33a86d9c2b8c7990c87` |
| `pages-taskdetails--inbox-list-open`                                                   | 1600  | dark  | `7b22a3bfbb9c84f7380ec347f65584af3755a1c142ead96af1c0b32768b9fc97` |
| `pages-taskdetails--inbox-list-open`                                                   | 1600  | light | `c32fc320d0de6cea6410b4d96372f789213575b868704c9e20826aaa76593c2f` |
| `pages-taskdetails--model-dialog`                                                      | 1280  | dark  | `ee3404ac6fd62859ea0cad7f8cdf0e7bd80f03852327e4924d5cacd6a46ceef9` |
| `pages-taskdetails--model-dialog`                                                      | 1280  | light | `7a9a60bb6c126381c2ce9d51ef8e7ab5e011e78983cb2117be741a522ae00b47` |
| `pages-taskdetails--model-dialog`                                                      | 1600  | dark  | `3c7d7d59afc3838e799a76e2b80c30fcf5e463e21e2e610773f93f64d1a1d530` |
| `pages-taskdetails--model-dialog`                                                      | 1600  | light | `3296fcb2511d25032e693a04bdf00d5f1bfb19eeac20a46377b8e1807eb10170` |
| `pages-taskdetails--model-dialog-agent-switch`                                         | 1280  | dark  | `a12aec7fc17ad8f5adca448515b2d0b0dbef86271bd0bd94ea7ead171ef462bb` |
| `pages-taskdetails--model-dialog-agent-switch`                                         | 1280  | light | `67477d131e63c6381b23c6ffb70f7d6c83ec733dc30a20232bb73064b8746c52` |
| `pages-taskdetails--model-dialog-agent-switch`                                         | 1600  | dark  | `aa49b1c5b6d833b9ae074a00618b10027c977a76fd9bb9366de6a0f4dae085f0` |
| `pages-taskdetails--model-dialog-agent-switch`                                         | 1600  | light | `d4afaed11b9234351ed7180da8448453f77d7beb6ffd72233c3dbd517e2dde92` |
| `pages-taskdetails--model-switch-fails`                                                | 1280  | dark  | `080054f323f194bc2a932a574c555fac0a9dfe6c6c3d74094da22014aa4ba0a5` |
| `pages-taskdetails--model-switch-fails`                                                | 1280  | light | `99d30c277e8dc845cd34ea6e2ed837bf61cad9abeeaf19d11e78b558cb60aec8` |
| `pages-taskdetails--model-switch-fails`                                                | 1600  | dark  | `ff3a3235b56db75868fdce4981238640a58d0c55f47128fca7adc80c7df45073` |
| `pages-taskdetails--model-switch-fails`                                                | 1600  | light | `d4a60d8712e206593eca698f634f1a3fb0cd37ec6c59fa065977218bac25ebcf` |
| `pages-taskdetails--multi-model-spend`                                                 | 1280  | dark  | `37af558845e52dc36a0130b09e5229e1b397f888b00c819f2c40ef2cd1f55a2a` |
| `pages-taskdetails--multi-model-spend`                                                 | 1280  | light | `ae1d8a65ce1c0c527d3593e68a81e0ad30db3389428080632c001b776e59d374` |
| `pages-taskdetails--multi-model-spend`                                                 | 1600  | dark  | `527a8e39f0946a620b4e33ef0870dcdbdf9dad24ceabdd8966c662cc445b4236` |
| `pages-taskdetails--multi-model-spend`                                                 | 1600  | light | `bc854cd4fb7d32b8f969ca2be8485ef752caee7b84c5166bf0b7e8261bd575e2` |
| `pages-taskdetails--open-in-ide-menu-open`                                             | 1280  | dark  | `831b5e1337ffcd18964596658feac9c2efd6b2233e49e3c3e8d6a268675b6f69` |
| `pages-taskdetails--open-in-ide-menu-open`                                             | 1280  | light | `9c0d390ae269ecd8df4118554f039336fe4815824d33e86cabd5f49e84d4f26d` |
| `pages-taskdetails--open-in-ide-menu-open`                                             | 1600  | dark  | `4f01437db8a650d470bec2b1010591a37a74020e19091f217dce9fb367fa6e2d` |
| `pages-taskdetails--open-in-ide-menu-open`                                             | 1600  | light | `03890fc185d59291f157503e91cd24142692dfc34d763a0fd68aa84de21382ea` |
| `pages-taskdetails--pie-popup`                                                         | 1280  | dark  | `7385a6b0897b0a379038445d1bf02a30d71ed4ad263f8522b02dfc32adf4c115` |
| `pages-taskdetails--pie-popup`                                                         | 1280  | light | `52413dcdce112c949ef1e61f6987d8b8493f2cfa629752d242a5339be0549c0a` |
| `pages-taskdetails--pie-popup`                                                         | 1600  | dark  | `4f09f8b56fc079a0a305600cfde4f7f5948f6072add3dedc230602c3240577a1` |
| `pages-taskdetails--pie-popup`                                                         | 1600  | light | `6bc8dd0bade69716c54cb94d54b40117b2d445e14b9eaf393f050270ad83878b` |
| `pages-taskdetails--pie-popup-clipboard-refuses`                                       | 1280  | dark  | `03794f49f56c8590345b15650d186637cc3e93ff5b165bdee028d36530f5fade` |
| `pages-taskdetails--pie-popup-clipboard-refuses`                                       | 1280  | light | `79d346016939c05fe19f375c2b7d46f60c251bb3f94a1a1329d831009acb2297` |
| `pages-taskdetails--pie-popup-clipboard-refuses`                                       | 1600  | dark  | `d0fa71af05314e2e4e22972cf9b4be52a29e70b3fbd01764fe5d6e189818081c` |
| `pages-taskdetails--pie-popup-clipboard-refuses`                                       | 1600  | light | `f813ae513ecc5a90bd5bbabb30fdc3f44b34f68d7dd330981bd05d54fa6cda75` |
| `pages-taskdetails--priority-menu-open`                                                | 1280  | dark  | `85b93162a78aeb48e6c68f4b23057dec2d082a0e65a485c2f88688db3557606c` |
| `pages-taskdetails--row-menu-open`                                                     | 1280  | dark  | `c9ce1d4e389efc318485c56e49fb385964115f1ff555fc6956810e56658dfd0e` |
| `pages-taskdetails--row-menu-open`                                                     | 1280  | light | `f46120455be969797dced7d5f2d082e84673cbb712c3baa0febff9a271f650c0` |
| `pages-taskdetails--row-menu-open`                                                     | 1600  | dark  | `958be56acaa1e99e6c4fa7939abf45a04b2ab120eddfcd7d58590ebe8edf4387` |
| `pages-taskdetails--row-menu-open`                                                     | 1600  | light | `f4725cb9955876b5888ac41dfb0671c4198f57e6dbf4a9cc749a4bb70e4d017c` |
| `pages-taskdetails--share-menu-open`                                                   | 1280  | dark  | `5db5268a44f85992846c39f77ef4d5138969b0589718afe061ddc0439c0207eb` |
| `pages-taskdetails--share-menu-open`                                                   | 1280  | light | `933665175d929f23db9f8e8cebe971f39fc26a8d2407c3fef7c11ec63f76b04c` |
| `pages-taskdetails--share-menu-open`                                                   | 1600  | dark  | `7ac929a74ae41cc40dba5a00c0c1df389dfc2cf60545689a3a9e208dac715498` |
| `pages-taskdetails--share-menu-open`                                                   | 1600  | light | `6ab87f7333a45f53930f4e97b8046fa80652ae72c0489f66e91afdb381e2f3f9` |
| `pages-taskdetails-questions--all-questions-open`                                      | 1280  | dark  | `b79406779a10c41085760c996b5f1820f92601599681e6d366e8175443e9ee51` |
| `pages-taskdetails-questions--all-questions-open`                                      | 1280  | light | `fd70943863391fd96c0a5b06bf46397d882982326cacb6c7e0040556f1d946db` |
| `pages-taskdetails-questions--all-questions-open`                                      | 1600  | dark  | `3b1465b129a04951de1e5f1776c8e32dc24e2b498bd643367e2c3c8051accd00` |
| `pages-taskdetails-questions--all-questions-open`                                      | 1600  | light | `40908ce07d2654ba3b4305ff9bbf2875b57552e2806958a7cf56a03d53041796` |
| `pages-taskdetails-questions--twelve-questions-seventh-open`                           | 1280  | dark  | `38b91c88701895e440b60701d424ea2500b0b6e88c778c43bfae5003f087ad9c` |
| `pages-taskdetails-questions--twelve-questions-seventh-open`                           | 1280  | light | `b29c6b3b04e105a4787953a2bc13bee5cec6ab1caf54a6d66dcceb33915f3f24` |
| `pages-taskdetails-questions--twelve-questions-seventh-open`                           | 1600  | dark  | `44bd97b4472cc4d06f37fcbf496fefbcf0b12777d78c4185a7c809d4831ea858` |
| `pages-taskdetails-questions--twelve-questions-seventh-open`                           | 1600  | light | `d0ae58ad9367e8156bbfc7a352b5ce8cdac64a8d3cbc12d1de3c2507bb2f94cd` |
| `prototypes-manager-followup-final-chevron-popup-ctrl-m--manager-popup-open`           | 1280  | dark  | `51ada48691d7fd7213efd513f0cba2c53082cf29f1ee2cccf7a466c03754fb65` |
| `prototypes-manager-followup-final-chevron-popup-ctrl-m--manager-popup-open`           | 1280  | light | `84fa96413cd683827ecdd5fc2049e61444a7d96f3aa79629a97ce2fe72af7a3f` |
| `shell-top-bar--hamburger-open`                                                        | 1280  | dark  | `1a9e5f30baedbbf50f41a7bb8b120f53638aaf74ef5eadf71acd9f2aef2b45e1` |
| `shell-top-bar--hamburger-open`                                                        | 1280  | light | `3e8379136dd91b472fc8d07fa9c848dfaca9886f77771933dbed27e9074f3c10` |
| `shell-top-bar--hamburger-open`                                                        | 1600  | dark  | `90eacd837f6d8d82e95f8695fcc2ba3bb78fe63eeeb1626d59046fc390e11037` |
| `shell-top-bar--hamburger-open`                                                        | 1600  | light | `124e86755dc6a497889167beac63271e3e7221055c0368bf777127f1d46173ef` |
| `shell-top-bar--priority-menu-open`                                                    | 1280  | dark  | `186d10a11b530b4ffc7b4e65105518fe668ea7087223aca6940d295f9fbadf08` |
| `shell-top-bar--priority-menu-open`                                                    | 1280  | light | `a8040e8d749e0f332c5f7b529a1731b5208237012cc5af81b0d756ecd180d944` |
| `shell-top-bar--priority-menu-open`                                                    | 1600  | dark  | `7ebe26e7e6d84c321bc1d972dcc339fd2b7861e9a7575b6a45507acc8af37a1e` |
| `shell-top-bar--priority-menu-open`                                                    | 1600  | light | `5e00d45aa57c79cf777313fbd245839dc18cf035ea9f0e23e6f5470c416ede82` |
| `shell-top-bar--search-completions`                                                    | 1600  | dark  | `dc81cdf8b304fa8ced6680fd76b8eed243a504ad1c44b87228b0f0064502f733` |
| `shell-top-bar--search-completions`                                                    | 1600  | light | `76ac7f3b8703e49514786310b8d37a63a4d08012fc169c48d89806c6de6fbf81` |
| `shell-top-bar--search-fails`                                                          | 1280  | dark  | `2f2489d1962dd8242eaa2c742300508b5d2a90fb1ba6f1840f6260be31fc12fb` |
| `shell-top-bar--search-fails`                                                          | 1280  | light | `b088b35861ffdf99337a26a4dd7a4fb5ff0a55a53bf9f464f12b69b6850afe51` |
| `shell-top-bar--search-fails`                                                          | 1600  | dark  | `d67b3254eb65b9e53083ec21144cfca1a99703255d5a7ecde3634d1f52d198ee` |
| `shell-top-bar--search-fails`                                                          | 1600  | light | `df203e2af10f0ae3f063acaa2a565fd88ccf289738c1e6217769393a2323b839` |
| `shell-top-bar--status-bar-all-shortcuts-open`                                         | 1280  | dark  | `07e9054977de8a274554674bd175a3064a1f4965faf583bedd62a3913b86784b` |
| `shell-top-bar--status-bar-all-shortcuts-open`                                         | 1280  | light | `c9208ab7458e49f63c93c62676c33ccf9cfa1b7ed9f8d8c8922a0e1d5fdc81a4` |
| `shell-top-bar--status-bar-all-shortcuts-open`                                         | 1600  | dark  | `1cc114201d25bb209673ebffedacf7d5e8fc66660f0f6d5c20c0c23c2888f403` |
| `shell-top-bar--status-bar-all-shortcuts-open`                                         | 1600  | light | `149ed861b7dead6306e88b8b9d2c3a82f37157fab7f9efeb019bfa15c7b8649b` |
| `shell-top-bar--status-bar-inbox-open`                                                 | 1280  | dark  | `73222909e3f37696bb1ba4c509830e48dce5c5bbee29a7bf2a2363e586f2d305` |
| `shell-top-bar--status-bar-inbox-open`                                                 | 1280  | light | `d28d36718364180ea45759f7dfd2bc66e126df590e75eaeb81e670e42250c7b8` |
| `shell-top-bar--status-bar-inbox-open`                                                 | 1600  | dark  | `4ef7086223c570eba13c36c9a1f8d3daafd1251db48131c90acb9280b1bc1d02` |
| `shell-top-bar--status-bar-inbox-open`                                                 | 1600  | light | `800494953c65e0afaf85414ecc2429baadc458336dff9d702a06958b5307ab1b` |
| `shell-top-bar--strip-popup-commit`                                                    | 1280  | dark  | `de7d1c2d0e7547f47a8f0c6b9a371080178a9b264c880b241dff3c11f30f4780` |
| `shell-top-bar--strip-popup-commit`                                                    | 1280  | light | `a77162fc272e5a19911b9cdbd161812faee18cf29705195d933d1e0de2822a53` |
| `shell-top-bar--strip-popup-commit`                                                    | 1600  | dark  | `8522c7c12766155d72a4de0b18c2447224d21dbfd6dcc9144f4b016f611de17b` |
| `shell-top-bar--strip-popup-commit`                                                    | 1600  | light | `89d639bd5c14732818cc5a0e0c5f3a09fb0238083d025275fb41a91c33b00d5b` |
| `shell-top-bar--strip-popup-moment`                                                    | 1280  | dark  | `9adc7a475f4fa66507b9e30b009b5b20637162376273e6cbcb4efc9770465a16` |
| `shell-top-bar--strip-popup-moment`                                                    | 1280  | light | `8ad22650d40ef415dca2e84b7020f6f6c5e24c360328477debe937067fb8fc2c` |
| `shell-top-bar--strip-popup-moment`                                                    | 1600  | dark  | `d322439a20f855788003e7d5cc8f5b0ea79fc6e62134fa2a80428357dc550710` |
| `shell-top-bar--strip-popup-moment`                                                    | 1600  | light | `94960a75e23dee459c50df7eb8d2bd6083df594666ed1c1e6dbffc3b7b604a24` |
| `shell-top-bar--workspace-switcher-open`                                               | 1280  | dark  | `743189f606a91d2419d0ecd914241280b3dbd5aa68f86d5cac65cedeed0cce00` |
| `shell-top-bar--workspace-switcher-open`                                               | 1280  | light | `20077914f443e04dfd33481e8de0b990079513cb1c6460fb95c0051ce91f2131` |
| `shell-top-bar--workspace-switcher-open`                                               | 1600  | dark  | `e2c7fe8b27e4947ff160be96741e46e4e67a137d7b1fc5713d0035b9ab52d231` |
| `shell-top-bar--workspace-switcher-open`                                               | 1600  | light | `f93100c82c63a6f13b67447407bf7dbfd69e220da50fc77dd51535cb8762a5b9` |
| `task-details-conversationsearch--open-no-search`                                      | 1280  | dark  | `3a339ecb6ee0d636e53f3b9b880e5c9af705f9a62e8151c8a969bad7902a18b4` |
| `task-details-conversationsearch--open-no-search`                                      | 1280  | light | `92943e169e492dc5b266391f4c1f0f51133b9009fb6281967cc172de08493569` |
| `task-details-exportdialog--default`                                                   | 1280  | dark  | `d24ffaa185284b6aa8917d899aa359847e82a4543c713d0c9b95d8898e6c81fd` |
| `task-details-exportdialog--default`                                                   | 1280  | light | `6bf89718cac137f773b19060c280ff9be4159c57c99ca035b5d0a749d976b2c2` |
| `task-details-llmrequestdetailmodal--session-tied-request`                             | 1280  | dark  | `0585bce4d621558d65e6d0ee121baf1556306f8411dff1b89474d12f04555b66` |
| `task-details-llmrequestdetailmodal--session-tied-request`                             | 1280  | light | `8537abde1316a1b0f8c25f46076a6b263b5ac527910e5eb6f722e5d38745d264` |
| `task-details-milestonesviewer--open`                                                  | 1280  | dark  | `e4370ca7168a57d7a16eadbfb67849842ae706a8ce01a8a721ce086d7b06bb47` |
| `task-details-milestonesviewer--open`                                                  | 1280  | light | `c4a6f907bbdcba56368943496774d63a5e96012a19e1efede3113d11d1381fd4` |
| `task-details-outputinspectionmodal--build-failure`                                    | 1280  | dark  | `c427f2e106b944eb502ce197b118949abf5307fb82bd53dbd37574dacf07c6b8` |
| `task-details-outputinspectionmodal--build-failure`                                    | 1280  | light | `1dd15c9d517287887dbbfa01249de37e9a688be860a1086777a563bc64a31323` |
| `task-details-sessionbreadcrumbs--dropdown-open`                                       | 1280  | dark  | `393d96db38914c7bb6860bbb50f500befd0e0a53792e378f65c94c58d002b0b1` |
| `task-details-sessionbreadcrumbs--dropdown-open`                                       | 1280  | light | `0417ec61af6b6ae35cbc0ac0896ad413bd56277eabae97cff77509e9883d54f6` |
| `task-details-subsessionmenu--basic-hierarchy`                                         | 1280  | dark  | `5710b0e076cb5164ebcdbd5f54fbeffc782cf9287503fcfa85f12984f856d39d` |
| `task-details-subsessionmenu--basic-hierarchy`                                         | 1280  | light | `1bb927ed0dcfa2b8322e88587dee9524b00dc07a90ab61748eb733e88de814ac` |
| `task-details-taskprogressviewer--milestones-view`                                     | 1280  | dark  | `e1a17a4055a7dbb95bb8b9ba204982eb557f28128237662bbf195611a13416c9` |
| `task-details-taskprogressviewer--milestones-view`                                     | 1280  | light | `11483ac33308409f55a330ccf315d806046cd2277cd3da9a629f2cc552bbeb99` |
| `task-feed-launchoptionsmodal--with-extras`                                            | 1280  | dark  | `f60403ff3563cd36b166ab831e836d1b3ed7bd88cad82b36faced3f69f1468e2` |
| `task-feed-launchoptionsmodal--with-extras`                                            | 1280  | light | `70661b7718c7bb89709f6746cdc0b8aadce52262363b44ab3aabbacf0b7e23ae` |

</details>

## `states-modals`

Briefs: modals-and-popups.md.

**Group rating:** 4/10 (lowest part; parts: 4, 5)

### states-modals (part 1 of 2) — Channel onboarding wizard, Advanced Launch (home + task details), Export dialog, LLM request detail

**Rating:** 4/10 — the four modals don't share a frame. Title style, radius, header and footer, close button and primary button all differ. Dark-theme controls and metadata fall below AA, and several "states" do not render the state they name.

**Findings** (most severe first):

1. [blocker] Wizard step stories don't render their step. `step-1`, `step-2-email` and `step-2-slack` have the same sha256 in each theme (947cc1…/2d29e3…), and `step-3-success` also shows "Connect Channel 1/3" with the four channel cards. So steps 2 and 3, the step indicator, Back/Next/Done and the success state (POP-38) can't be reviewed. Stories: `components-layout-channelonboardingwizard--step-2-email` 1280 dark/light (`baseline/states-modals/components-layout-channelonboardingwizard--step-2-email-1280-dark-wc-macos.png`), `--step-2-slack`, `--step-3-success` (`baseline/states-modals/components-layout-channelonboardingwizard--step-3-success-1280-dark-wc-macos.png`). Level: local (story args/play function). Fix: drive the wizard to the step in a `play` function, or pass `initialStep`/`channel` props. Re-capture.

2. [major] Advanced Launch differs between the two entry points. In `pages-taskdetails--advanced-launch-open` the title is "Advanced Launch Options", field labels, select values and shortcut rows are set in **mono** (WUI-HF-3 and POP-44 forbid mono for labels), and the × glyph is about 6 px. "Working Copy Mode" runs into its select with no gap. `pages-home--advanced-launch-open` is sans with an "Advanced Launch Task" title. Stories: `pages-taskdetails--advanced-launch-open` 1280/1600 dark/light (`baseline/states-modals/pages-taskdetails--advanced-launch-open-1280-dark-wc-macos.png`, `baseline/states-modals/pages-taskdetails--advanced-launch-open-1600-light-wc-macos.png`) vs `pages-home--advanced-launch-open` (`baseline/states-modals/pages-home--advanced-launch-open-1280-dark-wc-macos.png`). Level: shared component (LaunchOptionsModal; a font class leaks from the task-page composer). Fix: give the modal its own `font-sans` root, use one title, a grid label column (`grid-cols-[auto_1fr]`, gap 12 px) and selects of one fixed width (e.g. 200 px).

3. [major] The four modals have no common frame (POP-19, POP-21, POP-23, criterion 8):
   - **Titles:** AL and Export use 18 px bold sans. LLM uses 14 px regular. The wizard uses 14 px **bold mono**.
   - **Radii:** about 12, 8, 6 and 8 px.
   - **Header dividers:** AL, wizard and LLM have one. Export has one in light but not in dark (POP-53).
   - **Footers:** AL has a hint plus Cancel/Apply. Export has "Estimated size" plus Cancel/Export. LLM has only "Press Esc to close" with no Close button (POP-31 asks for one). The wizard's step 1 has no footer.

   Stories: all, e.g. `baseline/states-modals/task-details-llmrequestdetailmodal--auxiliary-request-1280-dark-wc-macos.png`, `baseline/states-modals/task-details-exportdialog--default-1280-dark-wc-macos.png`, `baseline/states-modals/components-layout-channelonboardingwizard--step-1-1280-light-wc-macos.png`. Level: shared component (missing `Modal` shell). Fix: one `ModalFrame` with `--radius-modal` 12 px, `.popup-surface` + `--shadow-modal`, a 52 px header (16 px/600 `--text-heading`, 28 px close icon button using `barIconButtonClass`), a 1 px `--border-subtle` divider and a footer slot with right-aligned 32 px buttons.

4. [major] Dark muted text fails AA in every modal (WUI-HF-4, POP-45). Measured #475c85 on popup #111a2e/#16213a, about 2.4–2.6:1. Affected text: Export option descriptions ("Show when each message was sent", the format descriptions), "Estimated size: 1.7 KB", LLM key labels (Model/Type/Tokens…) and "Response Summary", the "Press Esc to close" hint, wizard card descriptions, and the AL footer hint words ("Apply", "Cancel", "Edit Value"). Light theme: #7c7c7c descriptions on white are about 4.1:1, also a fail. Level: token. Fix: dark `--text-muted` → #8190b6, light → #6b6b6b.

5. [major] Light-theme selected and primary colours are too low-contrast. In Export light, the selected format label "Markdown" is #00d3f3 on #e5f7fb (about 1.7:1). "Export & Download" is #2881e9 on pale cyan (about 3.4:1). The Apply buttons in AL light use dark text on a #2f80ff fill with a cyan glow halo (POP-23 wants `--text-inverse`, and the glow is a NeonCyan leftover). The Apply button in AL dark is #8ff5ff with dark text and a glow. Stories: `task-details-exportdialog--default` 1280 light (`baseline/states-modals/task-details-exportdialog--default-1280-light-wc-macos.png`), `pages-home--advanced-launch-open` 1280 light (`baseline/states-modals/pages-home--advanced-launch-open-1280-light-wc-macos.png`), `pages-taskdetails--advanced-launch-open` 1280 light. Level: token + shared component (Button primary). Fix: primary = `bg-brand-primary text-inverse` with no `shadow-[glow]`. Selected card = `border-brand-primary` + check glyph + `text-heading` label, not cyan text.

6. [major] Dark AL controls have no recognizable boundary (WUI-HF-5, criterion 7). The selects (Destination, Sandbox Profile, Working Copy Mode, Delivery Method) are a #1a2542 fill on the #16213a popup, about 1.1:1, with no visible outline. The "off" toggle (Enable Desktop) is a grey thumb on an almost invisible track. Keycaps (t/s/h/v) are barely visible. Shortcut rows look like inputs or buttons, but nothing says whether they are clickable. Stories: `pages-home--advanced-launch-open` 1280/1600 dark (`baseline/states-modals/pages-home--advanced-launch-open-1600-dark-wc-macos.png`), `pages-taskdetails--advanced-launch-open` 1280 dark. Level: token (`--border-interactive`). Fix: `--border-interactive` dark ≈ #5a6f9c on selects and toggle tracks, toggle-off track at `--surface-hover` with a 1 px interactive border, and keycaps with a 1 px border at ≥ 3:1.

7. [major] Advanced Launch content doesn't match POP-29. Send to is a dropdown, not the Auto / Manager / Web chat / Coding task segmented control. The Account, Fleet, Scheduling and Extras sections are missing. Section headers are 14 px bold uppercase grey (POP-29 names this as the thing to replace with 11 px/600 labels). "Focus variants" uses a second label style in the same dialog. Stories: `pages-home--advanced-launch-open` all. Level: local. Fix: section labels `text-[11px] font-semibold uppercase tracking-[0.04em] text-secondary` throughout, and a segmented Send to control.

8. [major] Close (×) targets are too small. AL home has a glyph of about 9 px, and AL task details about 6 px, in what looks like under 24 px of hit area (WUI-HF-7, POP-21 28 px, WUI-HF-8). Stories: `pages-taskdetails--advanced-launch-open` 1280 light (`baseline/states-modals/pages-taskdetails--advanced-launch-open-1280-light-wc-macos.png`). Level: shared component. Fix: 28 px icon button, 16 px X icon, using `barIconButtonClass` states.

9. [major] Export dialog uses native browser checkboxes: bright #0075ff, a white unchecked box in dark, and no token. "Empty conversation" still offers "Export & Download" at "0 B" with no empty notice and no disabled state. Rows are 64 px tall, which is loose for 2-line checkboxes. Stories: `task-details-exportdialog--empty-conversation` 1280 dark (`baseline/states-modals/task-details-exportdialog--empty-conversation-1280-dark-wc-macos.png`), `--default`, `--large-conversation`, `--no-title`. Level: shared component (Checkbox) + local. Fix: `accent-color: var(--brand-primary)` or the app Checkbox, rows at 44 px, and a disabled Export plus a muted "Nothing to export yet" line when empty.

10. [minor] LLM detail layout. Key labels (12 px) sit about 3 px above the value baselines because of top alignment. The model name is in mono, which is not an identifier role. Tokens are plain text with no tabular figures and no proportion bar, and "Tool Calls: Yes/No" has no list (POP-31). The `long-summary` prose runs about 100 ch per line (WUI-HF-1, 45–75 ch). Stories: `baseline/states-modals/task-details-llmrequestdetailmodal--long-summary-1280-dark-wc-macos.png`, `--high-tokens`, `--no-tool-calls`. Level: local. Fix: `items-baseline` on the grid, `tabular-nums`, `max-w-[66ch]` for prose, and a tool-call list.

11. [minor] The modal stories render without the shell or a themed page. Light-theme dialogs sit on a black canvas (Export, LLM). The wizard and the `closed` stories show a 700 px themed frame over a dark band, and the light wizard backdrop (grey at about 50 %) stops at y=700. Edge visibility and the backdrop (POP-2, POP-20) can't be judged, and the `closed` stories are empty captures (`baseline/states-modals/components-layout-channelonboardingwizard--closed-1280-light-wc-macos.png`, `baseline/states-modals/task-details-exportdialog--closed-1280-dark-wc-macos.png`). Level: story decorator. Fix: a themed full-height `bg-surface-page` decorator (100 vh). Drop or replace the `closed` stories with the trigger visible.

12. [minor] Dark backdrop and edge. Dark modals rely on a 1 px #34476d border (about 1.9:1) over a 50 % black backdrop. The AL dialog edge reads, but Export dark has no visible border against the near-black canvas. Level: token (`--border-popup`). Fix: dark `--border-popup` ≈ #5a6f9c.

**Pass/fail:**

- **WUI-HF-2:** fail. Titles are 14–18 px across modals; the wizard title is mono.
- **WUI-HF-4:** fail. Dark muted text is about 2.5:1; light descriptions about 4.1:1; light "Markdown" about 1.7:1.
- **WUI-HF-5:** fail. Dark selects, the off toggle and keycaps are under 3:1; native checkboxes.
- **WUI-HF-7:** fail. The AL close × is under 24 px.
- **WUI-HF-8:** fail. Three different close-button treatments.
- **WUI-HF-9:** not visible. No focus state is captured.
- **Criterion 7:** fail. Dark AL controls, and whether shortcut rows are clickable.
- **Criterion 8:** fail. No shared modal frame.
- **POP-19:** fail. Radii and frames differ.
- **POP-20:** not judgeable in the component stories. The page stories pass: one dim backdrop.
- **POP-2:** borderline in dark.
- **Window controls safe area:** pass. The page stories start the top bar at x≈86 and nothing collides. In the modal stories the lights sit over an empty canvas, with no collision and no odd gap.

**Top 3 fixes:**

1. Build one `ModalFrame` (`.popup-surface` + `--radius-modal` 12 px + `--shadow-modal`; 16 px/600 sans title; 28 px close icon button using `barIconButtonClass`; `--border-subtle` header and footer dividers; a footer slot with 32 px buttons). Put AL, Export, LLM and the wizard on it, and force `font-sans` on the modal root.
2. Fix the tokens: dark `--text-muted` #8190b6, light #6b6b6b. Dark `--border-interactive` ≈ #5a6f9c on selects, toggle tracks, keycaps and checkboxes. Dark `--border-popup` ≈ #5a6f9c.
3. Make the primary button `bg-brand-primary text-inverse` with no glow. Show selection with brand border + check + heading-colour label instead of cyan text. Fix the wizard and closed stories so every state is captured on a themed full-height page.

**Cross-cutting notes:**

- Dark `--text-muted` (#475c85) fails AA on every popup surface; one token fix sweeps all modals.
- The primary Button still carries a NeonCyan glow and dark-on-cyan text in both themes. It probably affects every dialog and the composer Go button.
- Mono font leaks into dialogs mounted inside the task page (inherited font-family). Check other popups opened from the task page.
- Selects and toggles have no ≥ 3:1 boundary in dark. This likely affects the Settings pages and the right-sidebar filters too.
- The component-story decorator doesn't apply the light page background or full height. Every light-theme component capture of a modal is unreliable for edge and backdrop checks.
- Native checkboxes (Export) suggest there is no shared Checkbox component; grep for `type="checkbox"` elsewhere.

### states-modals (part 2 of 2) — Advanced Launch, Output inspection, LLM request detail

**Rating:** 5/10. The output inspector is a clean, consistent viewer, but the three modals look like three different products: different title sizes, radii and header patterns. The muted text and control boundaries fail contrast in dark, and the empty, signal and binary states do not show what POP-32 asks for.

B = `baseline/states-modals/`

**Findings** (most severe first):

1. [major] Modal frame inconsistency across the group (POP-19, POP-21, POP-53 spirit, anti-pattern "different radii/paddings side by side"). Advanced Launch has an 18 px bold title, a 60 px header, a ~10 px radius and a ~10 px "×" glyph. LLM Request Details has a 14 px regular title, a 52 px header, a ~6 px radius and a 28 px ×. Output inspection has no title at all (a chip plus the command), no header divider in dark and a ~8 px radius. Stories: `task-feed-launchoptionsmodal--default` 1280 dark/light (B`task-feed-launchoptionsmodal--default-1280-dark-wc-macos.png`), `task-details-llmrequestdetailmodal--session-tied-request` 1280 light (B`task-details-llmrequestdetailmodal--session-tied-request-1280-light-wc-macos.png`), `task-details-outputinspectionmodal--simple-stdout` 1280 dark (B`task-details-outputinspectionmodal--simple-stdout-1280-dark-wc-macos.png`). Level: shared component (a missing `Modal`/`DialogHeader` primitive). Fix: one `ModalFrame` with `rounded-[var(--radius-modal)]` (12 px), a 48–56 px header, a 16 px/600 `--text-heading` title, a 28 px `barIconButtonClass` close button and a 1 px `--border-subtle` divider, used by all three.
2. [major] Dark muted text below AA on the modal surface (WUI-HF-4, POP-45). The output footer metadata ("512 B", "6 lines"), line numbers on the inset viewer, the "Press Esc to close" hint, Advanced Launch's "FOCUS VARIANTS" label and the footer key hints ("Apply", "Cancel", "Edit Value") are in the #475c85-ish muted tone, about 2.4–2.7:1. Stories: every `outputinspectionmodal--*` 1280 dark (e.g. B`task-details-outputinspectionmodal--build-failure-1280-dark-wc-macos.png`), `task-feed-launchoptionsmodal--with-extras` 1280 dark (B`task-feed-launchoptionsmodal--with-extras-1280-dark-wc-macos.png`). Level: token. Fix: dark `--text-muted` → #8190b6, as the brief proposes. In light, `--text-muted` #7c7c7c (≈4.2:1 on white) → #6b6b6b.
3. [major] Empty-output state has no body. The modal collapses to the header plus the footer ("0 B 0 lines"), with no "No output" line (POP-32, POP-10). In light, the header and footer dividers also double up into a thick 2 px seam. Stories: `task-details-outputinspectionmodal--empty-output` 1280 dark/light (B`task-details-outputinspectionmodal--empty-output-1280-light-wc-macos.png`). Level: local. Fix: render a `--surface-inset` body of at least 64 px with a centred 13 px `--text-muted` "No output" line.
4. [major] Advanced Launch control boundaries in dark. The select triggers (Docker / Isolated Copy / Pull Request) are ~1.15:1 fill against the modal, with no visible border. The off-toggle track (Enable Desktop, Figma Wireframing) is nearly invisible: only the grey knob shows. The Launch-shortcut rows' borders are ~1.3:1, and the Cancel button's border is ~1.3:1 (WUI-HF-5, criterion 7, POP-22). Light is better because of the grey fill, but the borders are still ~1.4:1. Stories: `task-feed-launchoptionsmodal--default` / `--with-extras` 1280 dark (B`task-feed-launchoptionsmodal--with-extras-1280-dark-wc-macos.png`) and light. Level: token (`--border-interactive`). Fix: dark `--border-interactive` → #5a6f9c and light → #7f8a9c. Give the off-toggle track a 1 px `--border-interactive` outline or a `--surface-hover` fill of at least 3:1.
5. [major] Backdrop and theme. Every capture, in both themes, shows a near-opaque black field around the modal (≈#02030a). The light theme therefore never shows the slate-900/30 % backdrop over a white page (POP-20, POP-52), and the dark modals' 1.9:1 border cannot be judged against the real chrome. The `--closed` story renders identically in dark and light (same sha256 `1a86d2ab…`), which means the light theme is not applied to the story background. Stories: all, e.g. `task-details-outputinspectionmodal--json-output` 1280 light (B`task-details-outputinspectionmodal--json-output-1280-light-wc-macos.png`), `task-feed-launchoptionsmodal--closed` 1280 light (B`task-feed-launchoptionsmodal--closed-1280-light-wc-macos.png`). Level: shared component (modal backdrop / story decorator). Fix: use one backdrop class (`bg-black/50` dark, `bg-slate-900/30` light, `backdrop-blur-sm` at most) over the themed page. Render these stories over a page or shell fixture so the edge can be judged.
6. [major] The stderr gutter is marked by colour only: a red 3 px bar plus a red tint, with no glyph (POP-32, WUI-HF-6). In light, the line numbers in the gutter are grey on #fecaca (≈2.9:1), and the red text on the #fee2e2 tint is ≈4.3:1, just under AA. Stories: `--build-failure`, `--test-output`, `--mixed-stdout-stderr`, `--stderr-only` 1280 light (B`task-details-outputinspectionmodal--test-output-1280-light-wc-macos.png`) and dark. Level: local. Fix: add a `!` or `›` glyph (or "err" in mono 11 px) in the gutter, use `--status-error` darkened (red-700) for text in light, and lighten the gutter tint to `--status-error`/10 %.
7. [minor] The segmented Text | Hex switch shows the selection with only a subtle fill change. In dark it is a darker chip, about 1.2:1, with no weight change (POP-29 asks for "fill and weight", criterion 7). Its ~24 px height is below the 28/32 px POP-48 dialog target, and the copy and close icon buttons are ~24 px rather than 28 px. Stories: all output-inspection captures, e.g. B`task-details-outputinspectionmodal--binary-content-1280-dark-wc-macos.png`. Level: shared component (segmented control). Fix: selected = `--surface-elevated` fill, 600 weight and `--text-heading`; unselected = `--text-secondary` at 400 weight; control height 28 px; icon buttons 28 px with the `barIconButtonClass` states.
8. [minor] The `--binary-content` story never shows the hex view. Text is selected, and the content is an `hexdump -C` text dump, so the offset | bytes | ASCII columns of POP-32 are not exercised. `--signal-terminated` shows "EXIT 143" rather than a signal chip ("SIGTERM"). Stories: B`task-details-outputinspectionmodal--binary-content-1280-light-wc-macos.png`, B`task-details-outputinspectionmodal--signal-terminated-1280-dark-wc-macos.png`. Level: local / story data. Fix: the binary story starts in Hex with real bytes, and the signal chip reads `SIGTERM` (or `SIG 15`) in `--status-warning`.
9. [minor] Copy polish. The footer says "1 lines" and "1 stderr lines" (no pluralisation). `[WARN]` lines on stderr are painted in error red, the same as errors (verbose-with-warnings, mixed-stdout-stderr). In `--git-log-output`, "--oneline" renders as a merged long dash. Stories: B`task-details-outputinspectionmodal--stderr-only-1280-dark-wc-macos.png`, B`task-details-outputinspectionmodal--verbose-with-warnings-1280-light-wc-macos.png`, B`task-details-outputinspectionmodal--git-log-output-1280-dark-wc-macos.png`. Level: local. Fix: pluralise the counts, disable mono ligatures (`font-variant-ligatures: none`) in the viewer, and optionally tint WARN-prefixed stderr lines with `--status-warning`.
10. [minor] Advanced Launch section labels use two styles. The section headers are 14 px bold uppercase at the `--text-secondary` level ("SANDBOX & ENVIRONMENT"), and "FOCUS VARIANTS" is 11 px muted uppercase (POP-29, POP-22: one label style). Stories: `task-feed-launchoptionsmodal--default` 1280 light (B`task-feed-launchoptionsmodal--default-1280-light-wc-macos.png`). Level: local. Fix: every section header at 11 px 600 uppercase +0.04 em `--text-secondary`, with 16 px above each section.
11. [minor] The Apply button has a coloured glow (a cyan halo in dark, a blue halo in light), against the style target's "no glow" and POP-23's plain primary. Stories: `task-feed-launchoptionsmodal--default` / `--with-extras` 1280 dark/light. Level: shared component (primary button). Fix: drop the `shadow-[0_0_…brand-glow]`, keeping a `--brand-primary` fill with `--text-inverse` and a 32 px height.
12. [minor] Advanced Launch content is incomplete compared with POP-29. There is no Send to, Account, Fleet or Scheduling section. The right "Launch shortcuts" column is two lists of 40 px rows that read like buttons but sit beside a modal Apply, which makes the action model ambiguous. Stories: `task-feed-launchoptionsmodal--default` 1280 dark/light. Level: local. Fix: follow the POP-29 section order. If the shortcuts stay, render them as a compact hint list (label plus `kbd`) without button chrome, or label them clearly as "Launch now".
13. [minor] The LLM request detail does not match POP-31. There is no model mark, no proportion bar for tokens, no tabular figures and no Close button (footer hint only). "Opus 4" and the timestamp are set in mono beside sans values (inconsistent type). The key labels are ~12 px `--text-muted` (≈4.2:1 light). Story: B`task-details-llmrequestdetailmodal--session-tied-request-1280-light-wc-macos.png`. Level: local. Fix: an 11 px `--text-secondary` key column, values at 13 px in sans with `tabular-nums`, a token bar, and a footer with a 32 px Close button.

**Pass/fail:**

- WUI-HF-2: partial. Metadata is ~11–12 px, which is OK; titles are 14 / 18 px against the 16 px target; section labels mix 14 px and 11 px.
- WUI-HF-4: fail. Dark muted text is ~2.5:1 (footer meta, line numbers, key hints); light muted is ~4.2:1; light gutter line numbers are ~2.9:1.
- WUI-HF-5: fail. Dark selects, the off toggle, shortcut rows and Cancel are all below 3:1; light input borders are ~1.4:1.
- WUI-HF-7: partial. Segmented control, copy and close are ~24 px against the 28/32 px dialog target; Launch's × has a tiny visible glyph.
- WUI-HF-8: partial. The close and copy buttons share a look within the output modal, but the × differs between the three modals.
- WUI-HF-9: not observable. No focused element is shown in any capture, and the Launch modal shows no initial focus.
- Criterion 7: partial. Dark select, toggle-off and the segmented selection are hard to recognise.
- Criterion 8: fail. There is no single modal frame (radius, header and title differ), and the backdrop cannot be verified.
- POP-19: fail (radius and header). POP-20: fail or unverifiable (opaque black in both themes). POP-17: n/a from stills.
- Window controls safe area: pass. The modals are centred well clear of the traffic lights, and there is no UI in the reserved area, though it reads as empty because no shell is rendered.

**Top 3 fixes:**

1. Extract a shared `ModalFrame`: `--radius-modal` 12 px, a 48–56 px header with a 16 px/600 title, a 28 px close button with `barIconButtonClass`, a `--border-subtle` divider, a footer with 32 px buttons and no glow. Apply it to LaunchOptions, LlmRequestDetail and OutputInspection, and give OutputInspection a title row (command in 13 px mono).
2. Token contrast: dark `--text-muted` #475c85 → #8190b6, light → #6b6b6b; dark `--border-interactive` → #5a6f9c, light → #7f8a9c. Give the off-toggle track a visible outline or fill.
3. Output viewer states: a "No output" empty body, a stderr glyph in the gutter with AA red text in light, a segmented control whose selection is shown by fill plus 600 weight at 28 px, and a real hex view and signal chip in their stories.

**Cross-cutting notes:**

- Dark `--text-muted` fails on every modal and popup surface. It is the same token issue as the shell and should be fixed once at the token.
- `--border-interactive` (selects, secondary buttons, toggle tracks) is likely below 3:1 everywhere controls sit on `--surface-popup`.
- There is no shared modal primitive, so I expect radius, title and close-button drift in the other dialogs too (ModelSwitchDialog, ChannelOnboardingWizard, WorkspaceTemplatePicker).
- The story decorator renders modals over an opaque black field in light theme, so the backdrop (POP-20/52) and popup edges cannot be judged anywhere in the states-modals group.
- The brand-glow shadow on the primary buttons probably also appears on Go/Send and other primary actions.
- The segmented-control selected state (fill-only, low delta) is probably shared with other Text/Raw-style toggles.

<details><summary>Captures reviewed (74)</summary>

| Story                                                       | Width | Theme | SHA-256                                                            |
| ----------------------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `components-layout-channelonboardingwizard--closed`         | 1280  | dark  | `7c0a97458e64e03b0af73f603f88019cb78650c62c49b56e9213ed7cba2b0712` |
| `components-layout-channelonboardingwizard--closed`         | 1280  | light | `442042bbee7904f0d4ab09796ad4a520921d4d444a9ae5275a733aca74d51d22` |
| `components-layout-channelonboardingwizard--step-1`         | 1280  | dark  | `947cc103db5acb7095c3ed413fc598076e9cd39ff91d6f87c53af36e95c77723` |
| `components-layout-channelonboardingwizard--step-1`         | 1280  | light | `2d29e3895795f0181f72f1127b33142dd523ca0abf0a30090019f0f6e04be7bd` |
| `components-layout-channelonboardingwizard--step-2-email`   | 1280  | dark  | `947cc103db5acb7095c3ed413fc598076e9cd39ff91d6f87c53af36e95c77723` |
| `components-layout-channelonboardingwizard--step-2-email`   | 1280  | light | `2d29e3895795f0181f72f1127b33142dd523ca0abf0a30090019f0f6e04be7bd` |
| `components-layout-channelonboardingwizard--step-2-slack`   | 1280  | dark  | `947cc103db5acb7095c3ed413fc598076e9cd39ff91d6f87c53af36e95c77723` |
| `components-layout-channelonboardingwizard--step-2-slack`   | 1280  | light | `2d29e3895795f0181f72f1127b33142dd523ca0abf0a30090019f0f6e04be7bd` |
| `components-layout-channelonboardingwizard--step-3-success` | 1280  | dark  | `947cc103db5acb7095c3ed413fc598076e9cd39ff91d6f87c53af36e95c77723` |
| `components-layout-channelonboardingwizard--step-3-success` | 1280  | light | `2d29e3895795f0181f72f1127b33142dd523ca0abf0a30090019f0f6e04be7bd` |
| `pages-home--advanced-launch-open`                          | 1280  | dark  | `cfd1a6d7145b19704852836dfb6164125a249122688fd6a0317e84cf02a4bb70` |
| `pages-home--advanced-launch-open`                          | 1280  | light | `9eafb56ddb6b0c2adaef52588f6c35a1f7c0c3763da9a14d29b6f2d84038b85a` |
| `pages-home--advanced-launch-open`                          | 1600  | dark  | `bce8055316ac05831482ad769b6dfc567527d2e754dbcecc1d8ea00ed6006d51` |
| `pages-home--advanced-launch-open`                          | 1600  | light | `d81026a69f9f9a8dcd872e3f39d499d9f2f1c1592645654b16a690fb431ea79b` |
| `pages-taskdetails--advanced-launch-open`                   | 1280  | dark  | `a597a0a5eb1ede66d96aa05a8c04bd05ab8c7dbf721cc78e422216a13d6b39c9` |
| `pages-taskdetails--advanced-launch-open`                   | 1280  | light | `2093460beb8b7774b0de29721b479b3fbd5fe9e619b54a826bf624e455c4a1eb` |
| `pages-taskdetails--advanced-launch-open`                   | 1600  | dark  | `638e3fae7c1a9d59e954739510141c7ae0dcd2cbd70f655b78adc6441bd64bae` |
| `pages-taskdetails--advanced-launch-open`                   | 1600  | light | `7c948730c037d9184aa35d8873e135e92873a9651d77aa62b0382b913e3f91f6` |
| `task-details-exportdialog--closed`                         | 1280  | dark  | `1a86d2abef4e3fd6fb31da4ba9572797fc4d03344a8c3b02dfc6bb82a59ee631` |
| `task-details-exportdialog--closed`                         | 1280  | light | `1a86d2abef4e3fd6fb31da4ba9572797fc4d03344a8c3b02dfc6bb82a59ee631` |
| `task-details-exportdialog--default`                        | 1280  | dark  | `d24ffaa185284b6aa8917d899aa359847e82a4543c713d0c9b95d8898e6c81fd` |
| `task-details-exportdialog--default`                        | 1280  | light | `6bf89718cac137f773b19060c280ff9be4159c57c99ca035b5d0a749d976b2c2` |
| `task-details-exportdialog--empty-conversation`             | 1280  | dark  | `d8803ce19c218640f183d15019c10b73bceeb82c4be7424b108c939a6ddf2b1b` |
| `task-details-exportdialog--empty-conversation`             | 1280  | light | `c415b373df0911e1318161ba8a2fe34d99fcfcbe1c952c60a0d89e6770fe4566` |
| `task-details-exportdialog--large-conversation`             | 1280  | dark  | `1e9445cfa77ae7322b27ec493366d156369205bbb25c61cb79e11da73ce7c6f8` |
| `task-details-exportdialog--large-conversation`             | 1280  | light | `61ab0707d9ec8fb342924fd264846ff7036c95eddd8d435e721bcad3176cb190` |
| `task-details-exportdialog--no-title`                       | 1280  | dark  | `ba09fe64f44bb40901dac29f544cfa09dff8559956cf1f5e679f05a66416315f` |
| `task-details-exportdialog--no-title`                       | 1280  | light | `8496678ba61dec4063f9e9da7b33f15bbe87776e48cbbdbf3f1eeee336d0b464` |
| `task-details-llmrequestdetailmodal--auxiliary-request`     | 1280  | dark  | `4eac6a9e890a3ae43be89a44b66bd0bb04a0dfa469a04d8e79bd5f010076d230` |
| `task-details-llmrequestdetailmodal--auxiliary-request`     | 1280  | light | `509a5bf319039331e35d938905f76f8f8f22d0bbb8093866e99ef9fdaff48c3f` |
| `task-details-llmrequestdetailmodal--high-tokens`           | 1280  | dark  | `5ad12547fb25d0a264e757917c2631cdce052232e19f187c1c0cdd69677cb4c4` |
| `task-details-llmrequestdetailmodal--high-tokens`           | 1280  | light | `646a3d7dc992b2bd7182f4df989706bf2bfe0e410ec350bb2f698b5ea08f29fc` |
| `task-details-llmrequestdetailmodal--long-summary`          | 1280  | dark  | `77a8f32e3c12087bc2bdcfb914852a9fe50fb8844034c1bd7e0cde1f318c5c40` |
| `task-details-llmrequestdetailmodal--long-summary`          | 1280  | light | `64607ada6b6d7b5cbf48620cda1be4be3541527a86a330945432774f627fc81b` |
| `task-details-llmrequestdetailmodal--no-tool-calls`         | 1280  | dark  | `63f1963a5c159b072a7d50077d18cc0ef7b4fe90868e7e3e253a5d6887da1cfb` |
| `task-details-llmrequestdetailmodal--no-tool-calls`         | 1280  | light | `471f0a854fd965dc2a0df7167a73fc3e0edda985c557f7344b11e81191ea371f` |
| `task-details-llmrequestdetailmodal--session-tied-request`  | 1280  | dark  | `0585bce4d621558d65e6d0ee121baf1556306f8411dff1b89474d12f04555b66` |
| `task-details-llmrequestdetailmodal--session-tied-request`  | 1280  | light | `8537abde1316a1b0f8c25f46076a6b263b5ac527910e5eb6f722e5d38745d264` |
| `task-details-outputinspectionmodal--binary-content`        | 1280  | dark  | `5eb29964266f365654b9fbaa9308272eb04138910a91a73d1a69cd7eb1714257` |
| `task-details-outputinspectionmodal--binary-content`        | 1280  | light | `4e3de5286d6263fc474bd190cd6439b131c246d4d04add4ad23a95abbd396925` |
| `task-details-outputinspectionmodal--build-failure`         | 1280  | dark  | `c427f2e106b944eb502ce197b118949abf5307fb82bd53dbd37574dacf07c6b8` |
| `task-details-outputinspectionmodal--build-failure`         | 1280  | light | `1dd15c9d517287887dbbfa01249de37e9a688be860a1086777a563bc64a31323` |
| `task-details-outputinspectionmodal--docker-build-output`   | 1280  | dark  | `dadc64fc00aaca2be78c5507cf81806c0c083ecb222c105d2846416083388e8f` |
| `task-details-outputinspectionmodal--docker-build-output`   | 1280  | light | `450a2d6c097e1cf76c0ce4d247a6f627d014320fbe63b1a90b8ee88c1a29397e` |
| `task-details-outputinspectionmodal--empty-output`          | 1280  | dark  | `70c5e6b889196458ef46c6d482177d7620d810daf46226e06d553bbd4ea01224` |
| `task-details-outputinspectionmodal--empty-output`          | 1280  | light | `b6341f4e727fa40a23028d5a3b1d4dffb68817e39b488850b273b6455b169082` |
| `task-details-outputinspectionmodal--git-log-output`        | 1280  | dark  | `af339ba513e35eaf8982c121dc9c7b01f6246b4db1b970ab6f307d169683dba9` |
| `task-details-outputinspectionmodal--git-log-output`        | 1280  | light | `a90695eb6a0a027ab86d0e32424d08a550379a69a2fd5062d9c6b65f8b68220e` |
| `task-details-outputinspectionmodal--json-output`           | 1280  | dark  | `ac20ad706564c4a02c65da4d7e43b62b8670186b885c89d9cefbb173d842e298` |
| `task-details-outputinspectionmodal--json-output`           | 1280  | light | `6ca5bad9cd0e4bdf034b78c77e3b246a0bbc4d0ffa36480b0ca5c0bf37aba7de` |
| `task-details-outputinspectionmodal--long-output`           | 1280  | dark  | `47030dba8aca7e2431d19ab0d11403a8124001348ff676e217ca6b2318603ba8` |
| `task-details-outputinspectionmodal--long-output`           | 1280  | light | `16b9aa5761c4ed8cd19e0a01c5339d3513c5cd4418c80f13a7d0146f088165ab` |
| `task-details-outputinspectionmodal--mixed-stdout-stderr`   | 1280  | dark  | `300a8d676129469d64fe73bdfaacdac2d905446b7f8c53cc9bd1c335b546b011` |
| `task-details-outputinspectionmodal--mixed-stdout-stderr`   | 1280  | light | `2f7317ce0b69f028422e7ab41fda09779157a7a0df6772056a16fe30579c6a2c` |
| `task-details-outputinspectionmodal--multi-line-stdout`     | 1280  | dark  | `effab37073ae2d44e171ab0c3705a45689a8c59ca9ea2413000e94761b0d3ce5` |
| `task-details-outputinspectionmodal--multi-line-stdout`     | 1280  | light | `f177ec18d0a27a2921e4698b798f6613501a575c15472616be9ef66d45c646bc` |
| `task-details-outputinspectionmodal--permission-denied`     | 1280  | dark  | `3683cecead8bfe84f4ac662ffaea6a05113227590290845697d59f9f6a324a54` |
| `task-details-outputinspectionmodal--permission-denied`     | 1280  | light | `bc82da03ff8565bfa9d22c819ec7367b323949d93206101e9456dbd418ace5d5` |
| `task-details-outputinspectionmodal--signal-terminated`     | 1280  | dark  | `a753dd2cbc0aabd032c4402f3335c19b105ba52a3ed09ce6ab89c93b682d7a36` |
| `task-details-outputinspectionmodal--signal-terminated`     | 1280  | light | `3d7eaae4e5f6b3f42957f4df1c642f12165c5ee628eae196f42efe4601521e29` |
| `task-details-outputinspectionmodal--simple-stdout`         | 1280  | dark  | `657ee4b06f7d561dc597a00a376394732951b90c531e0ab67ff5e6a7eb00bc78` |
| `task-details-outputinspectionmodal--simple-stdout`         | 1280  | light | `b4445f2b517bf23a47dabec8494544f9019f1bb1a42e344543838c4cb1d2da35` |
| `task-details-outputinspectionmodal--stderr-only`           | 1280  | dark  | `9c1e17688dde2744f89b58769fb0622d55a8022f7f59bec51e19e4e1faba7a07` |
| `task-details-outputinspectionmodal--stderr-only`           | 1280  | light | `32256ebd071c471c5ef47e8e24b5913a7021323e44d9c25f5defb4731f816f48` |
| `task-details-outputinspectionmodal--test-output`           | 1280  | dark  | `cd6df7c224cd9642abb6646825d84a5612738c8a01cf8ff315eb4ce5c312a275` |
| `task-details-outputinspectionmodal--test-output`           | 1280  | light | `70019835949c186c98911eab9fe3bc16f03ac22e0edb063d770e70bf08c2fc6c` |
| `task-details-outputinspectionmodal--verbose-with-warnings` | 1280  | dark  | `39cb38255bbb2d52b0b5607164ce8750517752589b3d71faa98241070aaa0ec4` |
| `task-details-outputinspectionmodal--verbose-with-warnings` | 1280  | light | `99bb96476ebdb8669992da9b8506f37ee817353797132df595f6f9050307a708` |
| `task-feed-launchoptionsmodal--closed`                      | 1280  | dark  | `1a86d2abef4e3fd6fb31da4ba9572797fc4d03344a8c3b02dfc6bb82a59ee631` |
| `task-feed-launchoptionsmodal--closed`                      | 1280  | light | `1a86d2abef4e3fd6fb31da4ba9572797fc4d03344a8c3b02dfc6bb82a59ee631` |
| `task-feed-launchoptionsmodal--default`                     | 1280  | dark  | `a36bcc0d294e7dece9cb1626e5a7b2ee27ddc82910acd2225d9fc67f5ea2b18d` |
| `task-feed-launchoptionsmodal--default`                     | 1280  | light | `2f66dee6e65cedcc4db89076e6433c058c7a122b4fcba4e244940d1ff8ce1a42` |
| `task-feed-launchoptionsmodal--with-extras`                 | 1280  | dark  | `f60403ff3563cd36b166ab831e836d1b3ed7bd88cad82b36faced3f69f1468e2` |
| `task-feed-launchoptionsmodal--with-extras`                 | 1280  | light | `70661b7718c7bb89709f6746cdc0b8aadce52262363b44ab3aabbacf0b7e23ae` |

</details>

## `states-right-sidebar`

Briefs: right-sidebar.md.

**Group rating:** 4/10 (lowest part; parts: 4, 4, 5)

### states-right-sidebar (part 1 of 3): requirement cards, files panel, changes-sidebar stories

**Rating:** 4/10. Dark mode has a workable structure and the proposed/approved split is clear, but the light theme is broken (dark diff panels with unreadable syntax, dark summary bars, washed-out chips). Small buttons, a tab bar that wraps to two rows, misplaced comment popovers and the window controls sitting on content keep this well below ship quality.

**Findings** (most severe first):

1. [blocker] Diff viewer in light theme: hunk rows keep hard-coded dark backgrounds (#193223 add, #3c1923 del, near-black context) but get the light syntax palette. Most identifiers, punctuation, strings and whole prose lines render dark-on-dark and cannot be read (e.g. lines 5–31 of `oauth2.ts`, lines 214/218/219 of the spec diff). RSB-65, RSB-77, RSB-8 anti-pattern "hard-coded dark diff backgrounds in light", WUI-HF-4. Stories: `changes-files-panel--full` 1600 light (`.../changes-files-panel--full-1600-light-wc-macos.png`), `changes-files-panel--pinned-full`, `--pinned-narrow`, `--task-files`, `--file-list-open`, `--range-comment-open` (all light), `changes-sidebar--branch-code-full|medium|filtered`, `--manager-code-full|narrow`, `--branch-spec-medium` (light). Level: token + shared component (DiffViewer / FileDiff). Fix: add `--diff-add-bg`, `--diff-del-bg`, `--diff-add-word`, `--diff-del-word`, `--diff-context-bg`, `--diff-gutter-fg` per theme. Light: add bg #e6ffec, word #abf2bc, del bg #ffebe9, word #ffcecb, context transparent (GitHub values). Dark: keep the current values but move them into tokens.
2. [major] "N files changed" summary bar (TaskDiffSummary) is a near-black bar (#0d1117/gray-800) in light theme, with +/− counts in dark-theme green/red. It reads as a dark slab on a white card and the chevron button sits outside it on white. RSB-65, RSB-77. Stories: every files-panel and code-tab story, light (e.g. `changes-sidebar--branch-code-filtered` 1600 light, `.../changes-sidebar--branch-code-filtered-1600-light-wc-macos.png`). Level: shared component (TaskDiffSummary). Fix: `bg-[var(--surface-inset)]` + `border-[var(--border-interactive)]`, and `--status-success`/`--status-error` text tokens that reach ≥ 4.5:1 in light.
3. [major] Status chips in light theme have about 1.5–2:1 contrast: PROPOSED (cyan-300 on cyan-50), APPROVED (green-300), STUCK (red-300 on pink), WIDE BLAST RADIUS (amber on cream), and the file-header "Modified"/"Added" pills (cyan/green text on a grey-teal fill). In dark, ADDED/MODIFIED scope chips are muted text on navy at about 2.5:1. RSB-68, RSB-77, WUI-HF-4. Stories: `changes-areq-card--proposed|approved|undelivered-stuck` 1600 light, `changes-sidebar--manager-full` light (`.../changes-sidebar--manager-full-1600-light-wc-macos.png`), `--branch-spec-medium` light, `changes-files-panel--full` light. Level: token. Fix: define `--chip-{brand,success,error,warning,neutral}-{bg,fg}`. Light fg uses the 700 hues (#0e7490, #15803d, #b91c1c, #a16207) on the 50 tints. Dark neutral fg is the raised muted token (#8190b6).
4. [major] Story frames have no window-controls safe area. The macOS traffic lights land on the first card title ("A‹dots›EQs are found…") in every `changes-areq-card--*` story. In 640/320 px sidebar stories they land on the "Requirements" / "Implementation Details" tab labels, and on file-panel stories they sit on the summary bar's top edge. WUI-SH-9 / window-controls rule. Stories: all `changes-areq-card--*` (e.g. `.../changes-areq-card--approved-1600-dark-wc-macos.png`), `changes-sidebar--branch-narrow`, `--manager-medium`, `--filter-key-menu-open`, `changes-files-panel--*`. Level: story decorator. Fix: in the wc-macos decorator, either add the production safe-area padding (≈ 28 px top or 76 px left) to component stories or skip the overlay for non-page stories. Today the overlap hides real labels and makes the capture unreviewable.
5. [major] Tab bar wraps to two rows at 320 px: Requirements/Specs on row 1, Impl Details/Tests/Code on row 2, with the active underline only under row 1. At 1400 px the five tabs are justified across the full width (Requirements at x=108, Code at x=1246) and no longer read as one tab strip. RSB-3, §8 anti-pattern "tab bar on two rows", criterion 7. Stories: `changes-sidebar--branch-narrow` 1600 dark/light (`.../changes-sidebar--branch-narrow-1600-dark-wc-macos.png`), `--manager-code-narrow`, `--manager-full`, `--branch-code-full`, `--manager-code-full`. Level: shared component (ChangesSidebar tabs). Fix: `flex justify-start gap-1` with tabs sized to content (px-3, h-8). At narrow widths, use short labels (Reqs, Specs, Impl, Tests, Code) or hide counts below ~300 px, and never wrap.
6. [major] The range-comment popover covers the text it comments on. On the requirement card it sits over body lines 2–6, which contain the quoted "more than three days" range. In the files panel it is pinned to the top-left of the diff over lines 1–3 while the quoted line is 14, far from its anchor. The selected range is never highlighted, and the popover also overhangs the card's left edge by 8 px. §8 anti-pattern, criterion 8, RSB-75. Stories: `changes-areq-card--range-comment-open` 1600 dark/light (`.../changes-areq-card--range-comment-open-1600-dark-wc-macos.png`), `changes-files-panel--range-comment-open` 1600 dark/light. Level: shared component (range-comment popover). Fix: anchor with floating-ui `placement: 'bottom-start'`, `offset(4)`, `flip()`, `shift({padding: 8})` to the selection rect, and keep a `::highlight`/`mark` tint (brand 20 %) on the range while the popover is open. Show the quote in mono for code.
7. [major] Card action buttons (Approve/Reject/Send/Cancel) are about 22 px tall with 6 px gaps, and "Comment"/"more ▾"/"less ▴" are bare 11 px text links with about 14 px hit height. In light, the Approve outline (light-blue on pale blue) is under 3:1 and does not read as the primary action. RSB-70, WUI-HF-7, WUI-HF-5, RSB-73. Stories: `changes-areq-card--proposed` 1600 both (`.../changes-areq-card--proposed-1600-light-wc-macos.png`), `--comment-on-selection`, `changes-sidebar--manager-medium`. Level: shared component (card buttons). Fix: `h-7 px-3 text-xs font-medium rounded-md gap-2`. Approve should be a solid `--brand-primary` fill with `--text-inverse`, Reject an outline with `--border-interactive`. Give links `py-1` (≥ 24 px hit area).
8. [major] Dark muted text fails AA everywhere it carries information: card metadata (`agent-harbor · specs/Manager-Agent.md`), the tag line (`1d in stage · Manager UX · FM15`), the italic origin quote, the `?` menu descriptions ("Session working on it (@)"), "No requirement changes in this scope.", hunk headers and line numbers. All are about 2.5–2.8:1 on #05070d/#111a2e. WUI-HF-4, RSB-66. Stories: `changes-areq-card--approved` 1600 dark, `changes-sidebar--filter-key-menu-open` 1600 dark (`.../changes-sidebar--filter-key-menu-open-1600-dark-wc-macos.png`), `--manager-filter-shortcuts` dark, `changes-files-panel--full` dark (line numbers). Level: token. Fix: dark `--text-muted` #475c85 → #8190b6. Diff line numbers use `--diff-gutter-fg` at ≥ 4.5:1.
9. [major] Prose measure is far over the limit in full-width layouts. The single "approved" card and the "Fleet-wide…" card at 1380 px run about 160–170 characters per line. RSB-63, WUI-HF-1. Stories: `changes-sidebar--manager-full` 1600 dark/light (`.../changes-sidebar--manager-full-1600-dark-wc-macos.png`). Level: shared component (requirement card grid). Fix: use the `--card-split`/`--card-min` grid for Undelivered groups too (`grid-template-columns: repeat(auto-fill, minmax(var(--card-min), 1fr))`), or `max-width: 75ch` on card body.
10. [minor] "In this scope" rows break mono IDs across lines ("WHOME-/AREQ1", "FM-/AREQ41"). On narrow layouts the description line overflows the card's right edge unclipped ("scopes,"), and the row has three type sizes. RSB-57, criterion 6. Stories: `changes-sidebar--manager-medium` 1600 both, `--filter-key-menu-open`, `--branch-narrow` (`.../changes-sidebar--branch-narrow-1600-light-wc-macos.png`). Level: local. Fix: `whitespace-nowrap shrink-0` on the ID, `min-w-0 truncate` on the description, and one 11 px mono metadata line.
11. [minor] The title edit state is a single-line `<input>` that scrolls the title, so it shows "g on an approval is raised to the operator" with the start cut off. The text edit state shows a keyboard hint and the title edit does not. RSB-16, criterion 6. Stories: `changes-areq-card--editing-title` 1600 dark/light (`.../changes-areq-card--editing-title-1600-dark-wc-macos.png`). Level: local. Fix: an auto-growing `<textarea rows=1>` with the same 13 px/500 title style, caret at end without scrolling, and the same "Enter saves · Esc cancels" hint.
12. [minor] `?` filter-key menu rows are about 24 px tall (target 28–32). Its dark edge is a 1 px #34476d border with fill close to the sidebar, so the popup blends into the cards it covers. Keys in 13 px mono sit beside 10 px muted descriptions, a large size jump. WUI-HF-7, WUI-HF-5, criterion 8. Stories: `changes-sidebar--filter-key-menu-open` 1600 both. Level: shared component (`.popup-surface`). Fix: rows `h-7 px-2.5`, description 11 px `--text-secondary`, and dark `--border-popup` → #5a6f9c plus `--shadow-popup` 0 8px 24px rgb(0 0 0/.5).
13. [minor] File-header Previous/Next are bare 12 px text with no button affordance. Disabled "Previous" is about 1.3:1 ghost text, and nothing but brightness tells it apart from enabled. Stories: `changes-files-panel--full` 1600 dark (`.../changes-files-panel--full-1600-dark-wc-macos.png`), `--pinned-full`. Level: shared component (FileDiff header). Fix: 24 px icon buttons (chevron-up/down) using `barIconButtonClass` with a `kbd` hint in a tooltip. Disabled = `--text-muted` + `cursor-not-allowed`.
14. [minor] Font: UI text renders in a generic Arial/Helvetica fallback, not Manrope, in every capture of this group. WUI-HF-3. Level: token/global (font loading in Storybook preview). Fix: import the Manrope `@font-face` in `.storybook/preview` (or in `app.css`, which the preview already loads).
15. [minor] Pinned changed-files list uses 13 px sans paths with 50 px rows and status circles, while the popup list uses 12 px mono paths with 28 px rows. The same role is styled two ways, and no selected-file state is shown. RSB-64, WUI-HF-10. Stories: `changes-files-panel--pinned-full` vs `--file-list-open` 1600 dark. Level: shared component. Fix: one `ChangedFileRow` (mono 12 px, 28–32 px row, status glyph + letter) with a brand 2 px left indicator on the current file.

**Pass/fail:** WUI-HF-2 fail (about 9 px WIDE BLAST RADIUS/ADDED chips and 10 px menu descriptions); WUI-HF-4 fail (dark muted metadata about 2.6:1, light chips about 1.5–2:1, light diff unreadable); WUI-HF-5 fail (dark filter box/popup edges under 3:1, light Approve outline under 3:1); WUI-HF-7 fail (22 px card buttons, about 14 px text links, 24 px menu rows); WUI-HF-8 partial (Previous/Next and more/less are not icon buttons and have no defined state set); WUI-HF-9 not assessable from stills, and no focus-ring stories exist; criterion 7 partial (proposed vs approved is clear in dark, but light chips, text-only Previous/Next and the bare "Comment" link are weak); criterion 8 fail (range-comment popover covers and is not anchored to its range, and the dark popup edge is weak); window-controls safe area fail (the lights overlap titles and tab labels in component stories).

**Top 3 fixes:**

1. Tokenize the diff and summary colours (`--diff-add-bg/word`, `--diff-del-bg/word`, `--diff-context-bg`, `--diff-gutter-fg`, summary bar on `--surface-inset`) with real light values. This one change fixes about 20 light captures.
2. Add the chip token family `--chip-<tone>-bg/fg` (light fg = 700 hues, dark neutral fg = #8190b6), and raise dark `--text-muted` to #8190b6.
3. Rebuild the card action row: `h-7` buttons (solid brand Approve, outlined Reject), 24 px-hit links. Anchor the range-comment popover to the selection with floating-ui and highlight the range. Make the tab strip single-row and start-aligned.

**Cross-cutting notes:**

- The Storybook/capture font fallback (no Manrope) probably affects every group.
- The wc-macos decorator overlays the traffic lights on component stories with no safe area; every non-page group is affected.
- Dark `--text-muted` #475c85 fails across all metadata (left sidebar, feed, popups).
- Dark `--border-popup` and popup fill are too close to the chrome; every popup is affected.
- Hard-coded dark-theme Tailwind hues (cyan-300, green-300, amber-400) used as chip text fail in light everywhere chips appear.
- The TaskDiffSummary dark bar probably also appears on the home page and the task feed in light.

### states-right-sidebar (part 2 of 3)

**Rating:** 4/10 — the dark diff viewer is close to GitHub calibre, but the light theme is broken (dark diff bands with github-light syntax colours make code unreadable), several stories render nothing or ignore the theme, and the files list / context panel do not match the sidebar's own family.

**Findings** (most severe first; severity = blocker | major | minor):

1. [blocker] FileDiff / DiffViewer light theme: the addition/deletion line tints are still hard-coded dark (#193223/#3c1923-style bands), and in FileDiff Shiki switches to `github-light`, so dark-ink tokens (identifiers, punctuation, strings, braces) sit on dark green/red and disappear (~1.2–1.8:1). Whole lines such as `token: token.value,` are effectively blank. RSB-34, RSB-77, WUI-HF-4. Stories: `components-taskdetails-filediff--added-file-story` 1600 light (`.../components-taskdetails-filediff--added-file-story-1600-light-wc-macos.png`), `--deleted-file-story` light, `--modified-file-story` light, `--with-navigation` light (`.../components-taskdetails-filediff--with-navigation-1600-light-wc-macos.png`), `--load-full-file` light, `--long-path-narrow-panel` light; DiffViewer `--simple-change`, `--multiple-hunks`, `--intra-line-highlighting`, `--large-diff`, `--added-file`, `--deleted-file` light show the same dark bands on a white body (without syntax, so they are still legible). Level: token + shared component (DiffViewer). Fix: add `--diff-add-bg` (light #e6ffec / dark #193223), `--diff-del-bg` (light #ffebe9 / dark #3c1923), `--diff-add-word` (light #abf2bc), `--diff-del-word` (light #ffcecb), and rails `--diff-add-rail`/`--diff-del-rail`, then use them in place of the hex values.
2. [major] Window-controls safe area collides with the tab bar: the traffic lights sit on top of the second tab row and cover the "Im" of "Implementation Details". The tab bar also wraps onto two rows at this width (anti-pattern, RSB-3). Story: `changes-sidebar--manager-narrow` 1600 dark+light (`.../changes-sidebar--manager-narrow-1600-dark-wc-macos.png`, `...-light-wc-macos.png`). Level: shared component (sidebar header / WUI-SH-9 safe area). Fix: when the right sidebar starts at the left window edge, add top padding of the safe area height (≈ 28 px) above the tab bar. Keep one row by shortening "Implementation Details" to "Impl." or "Implementation" below roughly 360 px, or by letting the row scroll horizontally.
3. [major] Light-theme stories are unthemed or only half themed. ContextFilesPanel and TaskDiffSummary light captures are byte-identical to dark (same sha256), so the light theme never applies. DiffViewer/FileDiff light stories render the card in light on a dark `#020611` story canvas. Hunk header rows are pale grey (#f2f2f2) on dark tinted bodies. Stories: `components-taskdetails-contextfilespanel--*` light, `components-taskdetails-taskdiffsummary--large-diff`/`--no-changes` light, all diffviewer/filediff light. RSB-78. Level: story decorator + shared component (ContextFilesPanel hard-codes `gray-*`, TaskDiffSummary `gray-800`). Fix: apply the theme class in the story decorator to `body`/`--surface-page`, and move both components to `--surface-section`/`--text-*`/`--border-subtle` tokens.
4. [major] Stories that show no content: `components-taskdetails-taskdiffsummary--no-changes` 1600 dark/light renders an empty canvas with no "No changes" row (`.../components-taskdetails-taskdiffsummary--no-changes-1600-dark-wc-macos.png`). Every ContextFilesPanel story (`--few-files`, `--many-files`, `--all-reason-types`, `--agents-md-only`) is captured collapsed, so the grouped-by-reason rows of RSB-42 are never shown, and `--agents-md-only` is identical to `--few-files`. `components-taskdetails-filediff--load-full-file` does not show the RSB-40 preview block and looks the same as `--modified-file-story`. Level: local (stories). Fix: give the no-changes story an empty-state row ("No changes yet", muted ≥ 4.5:1), open ContextFilesPanel by default in its stories (or add a play step), and click Load Full File in a play step.
5. [major] Diff gutter: line numbers are about 10–11 px and top-aligned (superscript-like, about 3 px above the code baseline), dark-theme numbers are about #3b4a6b on #111a2e (≈ 2.3:1, fails RSB-33 ≥ 4.5:1), and there is a single number column with no `+`/`−` marker column. Only the 4 px rail and the tint show add/delete (RSB-33, WUI-HF-6). Blank context lines lose their number (`--simple-change` between 3 and 4, `--multiple-hunks` between 2 and 3, filediff between 11 and 12). In `--large-diff`, line 31 is numbered on both sides while the following context starts at "32 // context line 31", which reads as an off-by-one. Stories: all diffviewer/filediff, both themes (e.g. `.../components-taskdetails-diffviewer--large-diff-1600-dark-wc-macos.png`). Level: shared component (DiffViewer). Fix: a `--diff-gutter-fg` token (dark #8190b6, light #57606a) with `align-items: baseline` and tabular-nums, plus a 1ch `+`/`−` column. At ≥ 480 px containers, show old and new number columns.
6. [major] FileDiff header actions do not look like buttons: "Load Full File / Previous / Next" are 12 px plain muted text (dark ≈ #4a5a80 on #0b1020, about 2.6:1) with no fill, border or icon. Disabled Previous/Next in dark is about #1f2a40 (≈ 1.3:1, fails the ≥ 3:1 legibility of RSB-31). In dark, enabled and disabled are hard to tell apart (`--with-navigation` dark, Previous vs Next). Criterion 7, WUI-HF-4. Stories: all filediff, both themes. Level: shared component (FileDiff header). Fix: use the shared ghost/secondary small button (28 px tall, `--border-interactive` outline or `--surface-hover` fill, `--text-secondary`). Disabled should be `--text-muted` (raised token) with `cursor-not-allowed`; add chevron icons to Previous/Next.
7. [major] Long path in a narrow panel breaks mid-token ("manager_and_reconcile.r / s"): the path column is squeezed to about 190 px while the right half of the header is empty space reserved for buttons. RSB-37 asks for the buttons to wrap under the path and for breaks at `/` only. Story: `components-taskdetails-filediff--long-path-narrow-panel` 1600 dark/light (`.../components-taskdetails-filediff--long-path-narrow-panel-1600-dark-wc-macos.png`). Level: shared component (FileDiff header). Fix: `flex-wrap: wrap` on the header with the path at `flex: 1 1 12rem; min-width: 0`, `overflow-wrap: normal; word-break: normal`, and `<wbr>` after each `/`.
8. [major] Status chips and markers in light have very low contrast: "Added", "Deleted" and "Modified" FileDiff badges are about 1.6–2.2:1 (cyan/green/red 400 text on a grey-tinted pill). ModifiedFiles status discs (○ ● ×) at about 6 px glyph size on teal/green/red-grey pills are near-invisible, and the PROPOSED chip in `changes-sidebar--manager-narrow` light is pale cyan on pale cyan (≈ 1.8:1). RSB-68, RSB-77, WUI-HF-4. Stories: filediff light; `components-taskdetails-modifiedfiles--default`/`--status-filtered`/`--empty-state` light; `changes-sidebar--manager-narrow` light. Level: token (`--chip-<tone>-bg/fg`). Fix: light chip fg green-700 #15803d, red-700 #b91c1c, cyan-700 #0e7490 on 10 % tints. Swap the ModifiedFiles disc for a letter badge `A`/`M`/`D` (11 px, 600).
9. [major] ModifiedFiles list is a different family from the sidebar's files panel. Paths are set in Manrope 14 px rather than mono 12 px (RSB-29, WUI-HF-3). Rows are about 50 px tall against the 28–32 px budget (RSB-57), so 17 files take 850 px. `+A −D` counts are a single muted blue (≈ 3:1) instead of green/red tones and use ASCII hyphens. The heading is "Modified Files" in Title Case while siblings use uppercase block headings. Stories: `components-taskdetails-modifiedfiles--default`/`--many-files`/`--with-search` 1600 dark (`.../components-taskdetails-modifiedfiles--many-files-1600-dark-wc-macos.png`). Level: shared component (ModifiedFiles → reuse the changes files-panel row). Fix: row `h-7` (28 px) with `font-mono text-[12px]`, `+A` in `--status-success` text and `−D` in `--status-error` text (U+2212), and the heading set to the shared 11 px uppercase block-heading class.
10. [minor] ModifiedFiles search input in dark: the border is about #1c2438 on #07090f (≈ 1.3:1, fails WUI-HF-5), so the input reads as a faint rectangle. The placeholder "Search files..." uses three dots and does not match the "Filter … Type ? for help" pattern. The filter chips (All/Modified/Added/Deleted) look like tabs/buttons interchangeably; the selected "All" is cyan text with a 1 px outline. That works in dark, but in light the selected chip is blue-400 on blue-50 (≈ 2.9:1). Stories: modifiedfiles `--default`, `--with-search`, `--empty-state` dark; `--status-filtered` light. Level: token (`--border-interactive`) + shared input class. Fix: use `--surface-input` with `--border-interactive` (#5a6f9c dark / #7f8a9c light) and "Filter files…". For the selected chip, use `--brand-primary` text at the darker light brand (#0044ff) with a brand 12 % fill.
11. [minor] Hunk header and "Show more context" expander: the `@@ … @@` text is about #2c3a58 on #0f1626 in dark (≈ 1.7:1) and #b0b0b0 on #f2f2f2 in light (≈ 2:1), against RSB-35's ≥ 4.5:1. The expander is a 10 px label on a 20 px row, under the 24 px minimum hit height. A stray 4 px brand-blue rail appears at the left of every hunk header. Stories: diffviewer `--multiple-hunks`, `--large-diff` both themes. Level: shared component (DiffViewer). Fix: hunk header in `--text-muted` (raised) 11 px on `--surface-inset`, drop the header rail, and make the expander row 24 px with 11 px text and a `--surface-hover` hover.
12. [minor] Code text runs to the card's right edge with no inner padding and no visible horizontal-scroll affordance. The trailing `{` and `;` touch the border (`--added-file` dark/light line 16, `--intra-line-highlighting` line 6, `--simple-change` line 3), and in `--long-path-narrow-panel` lines are cut off mid-token. RSB-36. Level: shared component. Fix: `padding-inline-end: 12px` on the code column; for scroll areas, `overflow-x: auto` per hunk with the `.scrollbars-autohide` 8 px thumb.
13. [minor] requirement card footer (`changes-sidebar--manager-narrow`): Approve and Reject are about 22 px tall (RSB-70 needs ≥ 28 px). "Comment" is 11 px brand text with no hit padding. "more ▾" is muted at about 2.6:1 in dark. The "In this scope" IDs wrap ("WHOME-/AREQ1", "FM-/AREQ41") because the ID column has no `white-space: nowrap`. The "By stage" select is a native control unlike the other inputs. Level: shared component (card frame, scope row). Fix: card buttons `h-7 px-3 text-[12px]`, `whitespace-nowrap` on IDs (truncate the summary instead), and replace the native select with the shared select or menu-button style.

**Pass/fail:** WUI-HF-2 fail (≈10 px line numbers/expander, 10 px ModifiedFiles discs; ModifiedFiles paths at 14 px break the one-role-one-size rule) · WUI-HF-4 fail (light syntax-on-dark-band, gutter numbers, hunk headers, disabled nav, light chips) · WUI-HF-5 fail (ModifiedFiles input border, header buttons have no boundary) · WUI-HF-7 fail (card buttons ~22 px, expander 20 px, header text buttons ~16 px) · WUI-HF-8 n/a (no icon-button groups in this part; header text buttons inconsistent enabled/disabled) · WUI-HF-9 not judgeable (no focus captures) · criterion 7 fail (header actions and expander not recognizable as controls; input faint in dark) · criterion 8 n/a (no popup open in this part) · window controls safe area fail (`changes-sidebar--manager-narrow` traffic lights overlap "Implementation Details"); component stories centred, no collision · RSB-33 fail · RSB-34 fail · RSB-3 fail (two-row tabs in manager-narrow) · RSB-70 fail.

**Top 3 fixes:**

1. Add per-theme diff tokens (`--diff-add-bg`, `--diff-del-bg`, `--diff-add-word`, `--diff-del-word`, `--diff-gutter-fg`, `--diff-hunk-fg`). Light values: #e6ffec / #ffebe9 / #abf2bc / #ffcecb / #57606a / #57606a. Wire them into DiffViewer so github-light syntax is readable. Add a `+`/`−` marker column and baseline-aligned numbers.
2. Rebuild the FileDiff header with the shared small secondary button (28 px, `--border-interactive`, chevron icons, visible disabled at ≥ 3:1). Make it `flex-wrap` so actions drop under the path, and break paths only at `/`.
3. Fix the stories and theming: apply the theme to the story canvas, migrate ContextFilesPanel/TaskDiffSummary off `gray-*` to tokens, add the empty state to `taskdiffsummary--no-changes`, and open ContextFilesPanel and the Load-Full-File preview in their stories. Reserve the WUI-SH-9 safe-area top padding over the right sidebar's tab bar when it is flush with the window's left edge.

**Cross-cutting notes:**

- Light chip tones use dark-theme 300/400 hues on pale tints everywhere (status badges, PROPOSED, filter chips); a shared `--chip-<tone>-fg` light set at 700 weight is needed.
- Dark `--text-muted` (~#475c85) is still in use for gutters, counts, "more", and disabled nav; the WUI-HF-4 token raise (#8190b6) would sweep most of these.
- `--border-interactive` in dark (~1.3:1) makes every non-filled input (ModifiedFiles search, likely other component-story inputs) nearly invisible.
- Component-story decorators do not set the light page background (dark canvas around light components), which affects every `components-*` light capture.
- The traffic-light safe area is not reserved when a sidebar story renders flush to the top-left; any `changes-sidebar--*` story at the window's left edge will collide.
- Plain-text action buttons without boundary (FileDiff header, card "Comment") likely recur in other panels' header actions.

### states-right-sidebar (part 3 of 3)

**Rating:** 5/10. The requirement cards and the filter box look calm and mostly consistent in both themes. The Code tab's diff viewer is still unfinished: hard-coded dark bands in light, raw git headers, oversized code, and an overlapping header at 900. The tab bar also wraps at 900, so two hard gates fail.

**Findings** (most severe first):

1. [blocker] Diff line tints in light theme (RSB-34, hard gate): added lines and the "3 files changed" summary bar are painted as near-black bands (#193223-like green-black, #0d1117) on a white sidebar. Syntax colours sit on them at about 2:1 (`pub mod validate` purple and red on dark green). Stories: `pages-taskdetails--review-code` 900/1280/1600/1920 light (`.../pages-taskdetails--review-code-1600-light-wc-macos.png` etc.). Level: shared component (`DiffViewer`/`FileDiff`, `TaskDiffSummary`). Fix: add `--diff-add-bg` (light #e6ffec, dark #12261b), `--diff-del-bg` (light #ffebe9, dark #2d1519), `--diff-add-word`/`--diff-del-word` and `--diff-rail-add/del`, and replace the hex literals and `#0d1117`/`gray-800` in `TaskDiffSummary` with `--surface-inset` + `--border-default`.
2. [blocker] Diff gutter (RSB-33, hard gate): there is one line-number column at about 10 px in `--text-muted`/white-25, which is barely visible in dark and about 2:1 in light. There is no `+`/`−` marker column, so the 4 px green rail is the only non-colour cue. Stories: `pages-taskdetails--review-code` all sizes, both themes. Level: shared component (`DiffViewer`). Fix: render the gutter at 11–12 px mono `tabular-nums` in the new ≥ 4.5:1 muted token, add a 1ch `+`/`−` marker column, and show old+new numbers at ≥ 480 px container widths (1600/1920).
3. [blocker] Tab bar wraps to three rows at 900 (RSB-3, hard gate). "Code 7" sits alone on row 3, which pushes the filter to y≈142 while the left filter is at y≈105 (RSB-58). Stories: `pages-home--with-changes-sidebar` 900 both, `pages-taskdetails--review-areqs` 900 both, `pages-taskdetails--review-code` 900 both, `pages-taskdetails--history-search-options-open` 900 both. Level: shared component (right-sidebar tab list). Fix: remove `flex-wrap` and switch to short labels (`Reqs/Specs/Impl./Tests/Code`) below about 420 px container width via a container query, with the full name kept as `title`/`aria-label`.
4. [major] File header collision at 900: the "○ Modified" chip is drawn on top of "Load Full File" (text overlaps), and diff lines are cut at the right edge with no visible horizontal scroller. Stories: `pages-taskdetails--review-code` 900 dark/light (`.../pages-taskdetails--review-code-900-dark-wc-macos.png`). Level: shared component (`FileDiff` header). Fix: make the header `flex-wrap` with the path/chip row first and the action row below at ≤ 420 px (RSB-37), and give hunks `overflow-x:auto` with a visible thin scrollbar.
5. [major] Raw `diff --git` / `index …` / `---`/`+++` preamble lines are rendered as code in a 15–16 px mono, larger than the 12–13 px diff role (RSB-61, WUI-HF-2). This wastes about 100 px per file and repeats the path that is already in the header. Stories: `pages-taskdetails--review-code` all. Level: shared component (`DiffViewer`). Fix: strip the git header lines (or fold them behind "Show more context"), and set diff code to `font-size:13px; line-height:1.5` and the file-level "+2 -0 lines" to the 11 px metadata role.
6. [major] Diff file header actions "Load Full File / Previous / Next" are plain muted text with no button affordance. Disabled "Previous" in dark is about 1.5:1 and indistinguishable from the enabled ones at a glance (criterion 7, WUI-HF-10). Stories: `pages-taskdetails--review-code` all. Level: shared component (`FileDiff`). Fix: use the shared ghost-button class (28 px tall, `--border-interactive` outline or hover fill, `--text-secondary`), and for disabled use `--text-muted` plus `cursor-not-allowed` without opacity tricks.
7. [major] Light "PROPOSED" chip and "Modified" file-status chip: cyan text on a pale cyan tint is about 1.6–1.9:1 (RSB-68, WUI-HF-4). The `○ Modified` light chip is cyan on grey-teal, about 1.8:1. Stories: every requirement card story in light, for example `pages-home--with-changes-sidebar` 1600 light, `pages-taskdetails--review-areqs` 1280 light, `pages-taskdetails--review-code` 1600 light. Level: token (`--chip-proposed-fg`). Fix: in light, use the brand-600 text (#0369a1 / `--brand-hover` #0044ff) on a `brand/10` tint, and define `--chip-<tone>-fg/bg` per theme.
8. [major] Card action buttons: Approve and Reject are both 1 px outlined pills about 22 px tall, separated by only about 6 px. Approve is not filled, so it carries barely more weight than Reject, and "Comment" is a bare 11 px link (RSB-70, RSB-73, WUI-HF-7). Stories: all requirement card stories, both themes. Level: shared component (requirement card footer). Fix: Approve becomes a filled `--brand-primary` button with `--text-inverse`; Reject becomes a ghost button with `--border-interactive`; both use `h-7 px-3 text-[12px]` with `gap-2`; Comment becomes a ghost button with 24 px hit height.
9. [major] "In this scope" rows: mono ids break at the hyphen ("WHOME-/AREQ1", "AUTH-/AREQ1") in 2-column layouts, while the same id stays on one line in the neighbouring cell. Paths are truncated ("specs/OAut…") while the milestone label keeps its full width, so the columns are not shared between rows. Stories: `pages-home--with-changes-sidebar` 1280/1600/1920 both, `pages-home--changes-sidebar-maximized` 1600 both, `pages-taskdetails--review-areqs` 1600/1920 both. Level: local (scope row). Fix: give the id `white-space:nowrap; flex-shrink:0`, move the summary to its own line, truncate the milestone label before the path, and use a CSS grid with shared column tracks.
10. [major] Filter `?` key menu: descriptions ("Branch (#)", "Repository") are about 10 px in `--text-muted`, around 2.4:1 in dark. Rows are about 24 px tall (< 28 px, WUI-HF-7), and in dark the popup fill is almost identical to the cards it covers (criterion 8, WUI-HF-5). Stories: `pages-taskdetails--changes-filter-help-open` 1280/1600 dark and light. Level: shared component (`.popup-surface`, HistorySearch key menu). Fix: use 13 px item text, 11 px descriptions in the fixed muted token (#8190b6), `min-h-7` rows, and `--border-popup` raised to #5a6f9c plus `--shadow-popup` in dark.
11. [major] Filter box placeholder is truncated at 900 ("Type ? for hel"), which is a listed anti-pattern. In dark the box has no perceptible boundary or fill against the sidebar (RSB-7). Stories: `pages-home--with-changes-sidebar` 900 both, `pages-taskdetails--review-areqs` 900 both, all dark sizes. Level: shared component (`HistorySearch`). Fix: use a shorter placeholder at narrow widths ("Filter… ? for help"), set the box to `--surface-input` with a `--border-interactive` #5a6f9c outline, and add a leading search glyph.
12. [minor] Advanced filter panel inconsistency: the right panel uses native `<select>`s with sentence-case side labels, a narrow "Group by" next to full-width selects, and a tiny "Clear". The left panel uses uppercase section labels, segmented controls and a full-width "Clear filters". The pressed sliders toggle in light shows a heavy near-black 2 px ring. Stories: `pages-taskdetails--changes-filter-options-open` 1280/1600/1920 both vs `pages-taskdetails--history-search-options-open` all. Level: shared component (HistorySearch advanced panel). Fix: share one panel layout and control set across both sidebars, give all selects equal width, and draw the pressed state with the WUI-HF-8 `--brand-primary` glyph and a brand-tint fill instead of a dark ring.
13. [minor] Maximized sidebar: the five tabs are stretched across 1600 px (about 300 px each), so labels float far apart and the selected underline spans about 330 px. The 3 card columns leave cards 2 and 3 with about 50 px of empty footer. Stories: `pages-home--changes-sidebar-maximized` 1600 both. Level: local (tab list). Fix: use `justify-start` tabs with intrinsic width and `gap-1` instead of `flex-1` when the container is ≥ 900 px.
14. [minor] `components-taskdetails-taskdiffsummary--*` light captures are pixel-identical to dark (same sha256), so the theme decorator is not applied. `--untracked-only` renders an empty canvas in both themes, so that state is either missing or broken. Stories: `components-taskdetails-taskdiffsummary--small-diff` / `--untracked-only` 1600 light/dark. Level: local (story / capture). Fix: wrap these stories in the theme decorator, and make the untracked-only summary render "N untracked files" rather than null.
15. [minor] `components-workspacesidebar--pie-popup-open` (milestones dialog) is mis-grouped here. In light, the backdrop is near-opaque black (heavy against a light app). A stray yellow 1–2 px mark sits on the top corners of the "Inbox Prioritization" card. The "Sessions" segment text is about 2.5:1 in dark, and the close × is about 14 px (WUI-HF-7). Stories: `components-workspacesidebar--pie-popup-open` 1600 dark/light. Level: shared component (modal backdrop) / local. Fix: use a theme token for the backdrop (light `rgb(15 23 42 / 0.35)`), remove the stray border colour, make the close button a 28 px icon button, and move the story to `popups`.

**Pass/fail:** WUI-HF-2 fail (diff code about 15 px vs 13 px; key-menu descriptions about 10 px). WUI-HF-4 fail (light chips, muted metadata and key-menu descriptions in dark, diff gutter). WUI-HF-5 fail (dark filter box and popup edge, light Approve outline about 1.8:1). WUI-HF-7 fail (card buttons about 22 px, key-menu rows about 24 px, × button). WUI-HF-8 partial (filter toggle pressed state differs between the two sidebars). WUI-HF-9 not judgeable (no focus captures; the light pressed toggle ring is too heavy). Criterion 7 partial (cards and tabs readable; diff header actions and Comment links are not recognizable as buttons). Criterion 8 partial (key menu anchored correctly, weak dark edge). RSB-3 fail at 900. RSB-7 fail in dark. RSB-33 fail. RSB-34 fail in light. RSB-58 fail at 900. RSB-66 fail. RSB-70 fail. Window-controls safe area pass: traffic lights at x 17–68 clear the sidebar toggle at x≈94, nothing collides, and the reserved gap reads as intentional.

**Top 3 fixes:**

1. Diff tokens: define `--diff-add-bg/--diff-del-bg/--diff-*-word/--diff-gutter` per theme, replace the hex literals in `DiffViewer`/`FileDiff`/`TaskDiffSummary`, add a `+`/`−` column, render a 12 px ≥ 4.5:1 gutter, strip git preamble lines, and use 13 px code.
2. Tab bar: use `flex-nowrap` with short labels via a container query below about 420 px. At full width, use intrinsic-width tabs that are not stretched. Wrap the `FileDiff` header actions below the path when narrow.
3. Control affordances: make Approve a filled brand button and Reject a ghost button, both 28 px tall; render diff header actions as ghost buttons. Fix the light chip foreground tokens (`--chip-proposed-fg` → brand-600), and give the filter box and key menu `--border-interactive`/`--border-popup` at #5a6f9c (dark) / #7f8a9c (light).

**Cross-cutting notes:**

- Dark `--text-muted` (#475c85) fails everywhere it carries metadata: key-menu descriptions, filter-panel labels, "more ▾", counts.
- The light brand-on-tint chips (PROPOSED, Modified, Question, Any segments) all sit below 3:1. This is one token family that needs a light-specific fg.
- The two sidebars' advanced filter panels use different control vocabularies (native selects vs segmented controls) and should share one component.
- The theme decorator is missing on some `components-taskdetails-*` stories, so their light captures are invalid.
- Modal backdrop colour is not themed; it is near-black in light.

<details><summary>Captures reviewed (150)</summary>

| Story                                                        | Width | Theme | SHA-256                                                            |
| ------------------------------------------------------------ | ----- | ----- | ------------------------------------------------------------------ |
| `changes-areq-card--approved`                                | 1600  | dark  | `ee82c4b3d2837d9b433249ad58da230d891e27bab3c5a9d63b42335026d96c4b` |
| `changes-areq-card--approved`                                | 1600  | light | `dbebc79cc46b9ac261e8ee935f53b57e6301a8dac843c5f7b47f73057ada2d35` |
| `changes-areq-card--comment-on-selection`                    | 1600  | dark  | `228a71410ee3cc36d175a5b7fc45671c8133cadb2ee2b4e679aa18f00672b145` |
| `changes-areq-card--comment-on-selection`                    | 1600  | light | `7f93ace38f66f4f2f86e64d910889ca18ee5ef94006be522eaa50c76bc90df1b` |
| `changes-areq-card--editing-text`                            | 1600  | dark  | `45dff6308449bf42f83e790bc22561bff74cfdcca709ae98379bc5c466885d7c` |
| `changes-areq-card--editing-text`                            | 1600  | light | `3b0b3f455eee4713f7986c19f4b1eb8a0fa2a847ca2a1f99566f9ece29951715` |
| `changes-areq-card--editing-title`                           | 1600  | dark  | `14f16f79166e4a1962df4cbc4e36c20bdc33f34aa8de3d4400d6ef850ede04b6` |
| `changes-areq-card--editing-title`                           | 1600  | light | `331415d566e6a7c94e50300469b95d4ebd856ba97876fb96ed6ca48ba9169b64` |
| `changes-areq-card--proposed`                                | 1600  | dark  | `eb00aea5d020c13c7249e6c410c130d951eb7dc6eb85de6ed39521e15880d39d` |
| `changes-areq-card--proposed`                                | 1600  | light | `64b38169e40d141ae13633f4b06c0e8188f3756f67bc3190104123b900357351` |
| `changes-areq-card--proposed-expanded`                       | 1600  | dark  | `65473d7c2d0da643de27969dd148263826ce7346cee763f8f318d4871d6a35e3` |
| `changes-areq-card--proposed-expanded`                       | 1600  | light | `5298536f8288a26f54fe22e4d95e1c50bd3194d043e2d118fa9db8dcb8bf41b6` |
| `changes-areq-card--range-comment-open`                      | 1600  | dark  | `09c8852f7e4d81d28f0df4a3b89e44d543778361f7492d2930f4bb7314dfb9e2` |
| `changes-areq-card--range-comment-open`                      | 1600  | light | `a92a6dabc8fc927f263f0d380039e0b2842f62d8e141999bb7ca4805f9e7ec2e` |
| `changes-areq-card--undelivered-stuck`                       | 1600  | dark  | `35b25894a414e57c28a7216671cb2d8cfddd0e1f91a91c9bb54bee7a79155509` |
| `changes-areq-card--undelivered-stuck`                       | 1600  | light | `285a32e542375cdb12e54308e4d6a545788d5cd2a7a319c1dd9dbe70d52dd8bc` |
| `changes-files-panel--file-list-open`                        | 1600  | dark  | `490318110dc573c8dfd62dcf4456ade760aeafb00e0b2edd62c14fe8c40e8ca0` |
| `changes-files-panel--file-list-open`                        | 1600  | light | `97d984275f142c56ad7427ea50310c039916f5a8c958d724e0fb2f9751d2400c` |
| `changes-files-panel--full`                                  | 1600  | dark  | `9d3c9552bc92cbbdf74fb65ebd2c3adbfaceb46b94b7fd2857f9007026199405` |
| `changes-files-panel--full`                                  | 1600  | light | `732f60ef82828754dfb8d6f5952f97c7c936d4a0cddab39da415019445263698` |
| `changes-files-panel--pinned-full`                           | 1600  | dark  | `bae32e65e4a0aba4e80778d7bba867694a534974be1ff912902c2fa1e53504ce` |
| `changes-files-panel--pinned-full`                           | 1600  | light | `6986ae4d1845a204fb55c7e94769ff1e749ecc0fc27308970efc21fb006fd0aa` |
| `changes-files-panel--pinned-narrow`                         | 1600  | dark  | `9b15a831636fb4d7f63933f082c53d7be368661c2b350ec998f04a109705c9e9` |
| `changes-files-panel--pinned-narrow`                         | 1600  | light | `4fafceb2650809c9d79c252224b3f8cb494860f2b6d9659f7ce0ee71b1fe95cc` |
| `changes-files-panel--range-comment-open`                    | 1600  | dark  | `3d0fbeb8353adae984a988a296db2f11bdbb18b48b615bdf3271fad8831d5d48` |
| `changes-files-panel--range-comment-open`                    | 1600  | light | `5c00141fe61460a7626218d895dfc8ac2fdfdea5a0a7d1afd4505d318e9318f3` |
| `changes-files-panel--task-files`                            | 1600  | dark  | `b4a3a336f017dab1aac899868a365cae875573b498c7cde26342ae64d2bd527e` |
| `changes-files-panel--task-files`                            | 1600  | light | `b66fb7cc051d1b41e1748664b0e98ccb8c563f4d8256c0ed2749a4da9db291a1` |
| `changes-sidebar--branch-code-filtered`                      | 1600  | dark  | `45cd07af4aca23978321ca717e4266ce810e4e5a985e4256cdd084df42ac790c` |
| `changes-sidebar--branch-code-filtered`                      | 1600  | light | `997e4ca983fadec973caa27397286b63348e82e85f405028b0b62829cde21fd1` |
| `changes-sidebar--branch-code-full`                          | 1600  | dark  | `fad3d77fbab8ef62867067b4d3dd4575cf346b67e115f8471ebe738d8914165e` |
| `changes-sidebar--branch-code-full`                          | 1600  | light | `dffa05b0f4d738aa897d38473c165884434c6dda78f77f6414040b66d5211c6d` |
| `changes-sidebar--branch-code-medium`                        | 1600  | dark  | `a7aa8706d41a1f3f7b26a5588d60f82cc9061a2938f5f84199b14647e258c0c6` |
| `changes-sidebar--branch-code-medium`                        | 1600  | light | `5f3ab582266887a97bca768f36046df702fa1ba17739049ab94be4702eae0d92` |
| `changes-sidebar--branch-narrow`                             | 1600  | dark  | `3f0bfb84aa5ee107fa4e08778b265c5de3dedca75f32963c75c8bcfb4051c9f3` |
| `changes-sidebar--branch-narrow`                             | 1600  | light | `a284bdfb2493f47b43ab37af1e6874c12c31eff7efeffdd379e2afdaa7ef4a53` |
| `changes-sidebar--branch-spec-medium`                        | 1600  | dark  | `66eb172b2b994696af97dbed15bf5a810c6fef79deb039f06ded7bb65eb747a1` |
| `changes-sidebar--branch-spec-medium`                        | 1600  | light | `ae38a87a3ea18fa14c083426e41f7b28cffceacca5f1c50b1cec2ca88fe510cc` |
| `changes-sidebar--filter-key-menu-open`                      | 1600  | dark  | `5eadfb818d845742c1eddd4bf267b0ff2a28e8c8b956cc6d5df666cea48e22f9` |
| `changes-sidebar--filter-key-menu-open`                      | 1600  | light | `b3020355469199c757849f5e803ab80265925bd8a322a74f5d2c4b7374d076f1` |
| `changes-sidebar--manager-code-full`                         | 1600  | dark  | `6aa5466a8081588531b4c18b92e8897ad74f184ed895f5567ce33402d86a74c2` |
| `changes-sidebar--manager-code-full`                         | 1600  | light | `7a8f9f6b4fabdcdb9cc556d199062272175ecc14f380a0c21683e11642f05186` |
| `changes-sidebar--manager-code-narrow`                       | 1600  | dark  | `f9397ed4e9f7ac174802a72c69191d673cd8a1c7e1fdf55dbf186ab55878a857` |
| `changes-sidebar--manager-code-narrow`                       | 1600  | light | `189b12b0afbd31218d9f4961ca01ca01ef5e43c01077d0be4f271927fd7d13a6` |
| `changes-sidebar--manager-filter-shortcuts`                  | 1600  | dark  | `07eda88addf46fa300b90bd179caf88c96843315af0fa14ce00b89d9bc6722f6` |
| `changes-sidebar--manager-filter-shortcuts`                  | 1600  | light | `95fccc323e9333d184eadf05cfa2c61e397ea2fd87b3dcefb96631c610394df4` |
| `changes-sidebar--manager-full`                              | 1600  | dark  | `7a8e36dc8648a7c3b8025c37ae62aee85aa33c432f0995046820afb7cbe3baf7` |
| `changes-sidebar--manager-full`                              | 1600  | light | `a3fe6ad97916fe9d660b1d34eb5da11d4e7d79d1afb6a332f4bb12de587a54da` |
| `changes-sidebar--manager-medium`                            | 1600  | dark  | `0aac3663792788e3f45ba37a006f150111e52bd1381891426b047a3ff032f838` |
| `changes-sidebar--manager-medium`                            | 1600  | light | `4d021a19a33db62b6e0543eef9d923fa76ab156170960fd15aa8c92e918eff4d` |
| `changes-sidebar--manager-narrow`                            | 1600  | dark  | `8098e9e40ece7d0ceddd5c9ecb64807b562930a6f95a90febf34ec5e4f1fc329` |
| `changes-sidebar--manager-narrow`                            | 1600  | light | `f592f500f2783fa4c63b34de22e313741f7b179aed2adc699557a3d1628f761c` |
| `components-taskdetails-contextfilespanel--agents-md-only`   | 1600  | dark  | `38f25d82e381d3e9db75232aa5540659a031c028a0fe3443a6f78d51bf03dfaa` |
| `components-taskdetails-contextfilespanel--agents-md-only`   | 1600  | light | `38f25d82e381d3e9db75232aa5540659a031c028a0fe3443a6f78d51bf03dfaa` |
| `components-taskdetails-contextfilespanel--all-reason-types` | 1600  | dark  | `2682f8c9c8521f869461dfe5341487ed0a1bb3fa22de3e3fa6a43784e879bd11` |
| `components-taskdetails-contextfilespanel--all-reason-types` | 1600  | light | `2682f8c9c8521f869461dfe5341487ed0a1bb3fa22de3e3fa6a43784e879bd11` |
| `components-taskdetails-contextfilespanel--empty`            | 1600  | dark  | `4af18e62342b1e9c1e4c2133a78e9fc02becb7b8f1b1f0dd8a07a53ccf01299c` |
| `components-taskdetails-contextfilespanel--empty`            | 1600  | light | `4af18e62342b1e9c1e4c2133a78e9fc02becb7b8f1b1f0dd8a07a53ccf01299c` |
| `components-taskdetails-contextfilespanel--few-files`        | 1600  | dark  | `38f25d82e381d3e9db75232aa5540659a031c028a0fe3443a6f78d51bf03dfaa` |
| `components-taskdetails-contextfilespanel--few-files`        | 1600  | light | `38f25d82e381d3e9db75232aa5540659a031c028a0fe3443a6f78d51bf03dfaa` |
| `components-taskdetails-contextfilespanel--many-files`       | 1600  | dark  | `7ff80630dc004540b1e5ff295622198b913c77b8c9583ed8d949a88cfa6971fd` |
| `components-taskdetails-contextfilespanel--many-files`       | 1600  | light | `7ff80630dc004540b1e5ff295622198b913c77b8c9583ed8d949a88cfa6971fd` |
| `components-taskdetails-diffviewer--added-file`              | 1600  | dark  | `54bfd1332d3808f7f455736205d6712491b861960e320bef30b07142e87ac46a` |
| `components-taskdetails-diffviewer--added-file`              | 1600  | light | `f872f1bca551d59ec142b35218f32b662c755bfab2778770d76d47b93df465e1` |
| `components-taskdetails-diffviewer--deleted-file`            | 1600  | dark  | `26e65d04e209b21a9217f452848e266d15c836ad0ba65d6215f5cc7635b43841` |
| `components-taskdetails-diffviewer--deleted-file`            | 1600  | light | `d127595f3a944522a26927d6151509dc27e87f19d3734cf7a44de1b6a3fbb17f` |
| `components-taskdetails-diffviewer--intra-line-highlighting` | 1600  | dark  | `e237d236143c022eb5ef0e916b47b076ccaf38d6a530bcfd80d35180315c8f0c` |
| `components-taskdetails-diffviewer--intra-line-highlighting` | 1600  | light | `4152cdd6ad19e63b03bea6e2b1e8aad217f69d3aeafdfc00c1fb83763dfd4002` |
| `components-taskdetails-diffviewer--large-diff`              | 1600  | dark  | `d8d2564dd122b2131c0d60dd40e4526762d0a453ee67c6cb5c9f9d0a813c5341` |
| `components-taskdetails-diffviewer--large-diff`              | 1600  | light | `02e7aaaaafd547233dd882b46df5678cd04068517e5d78ed7f1147db4db3a8df` |
| `components-taskdetails-diffviewer--multiple-hunks`          | 1600  | dark  | `125b8763082159f1824db27e16c211d8766c7190ab0743327e09cfe76a737f69` |
| `components-taskdetails-diffviewer--multiple-hunks`          | 1600  | light | `2124cc05b7835be7582118afa6348dbc4bd96e155b408d4c06366ab35d0761e1` |
| `components-taskdetails-diffviewer--simple-change`           | 1600  | dark  | `e865744451ab55f437138ccf2486eca724cdb04389be4923694a898464418561` |
| `components-taskdetails-diffviewer--simple-change`           | 1600  | light | `511c898cf104bf3d97d27e850d608841ca0c6d9648ca0faa4b5050bf1cdea8f1` |
| `components-taskdetails-filediff--added-file-story`          | 1600  | dark  | `2d84a3561d260b2d113e6832dcc98c2ae1f1884b36f0355622b0f57eab559f77` |
| `components-taskdetails-filediff--added-file-story`          | 1600  | light | `12a4731fcaf74bb842d21b277821492768393f7078a1434991d3c833dcdaa10e` |
| `components-taskdetails-filediff--deleted-file-story`        | 1600  | dark  | `cd771a4844c574a5a0a94e515c7a740b260915907137f3cd83c81fb44e5bf34f` |
| `components-taskdetails-filediff--deleted-file-story`        | 1600  | light | `a6c794aff8e53706a18d40802cf3ed63369769cbfd4842a3db47a0b7a06a6527` |
| `components-taskdetails-filediff--load-full-file`            | 1600  | dark  | `dfe58bd8d4a71a94784f52bbbb39b65d7bcd3eb5e94a1892be6c3f502255b927` |
| `components-taskdetails-filediff--load-full-file`            | 1600  | light | `b881ae0507b71bd5ac617275968c46a10e38802e9d1e121871b200be1c93e05e` |
| `components-taskdetails-filediff--long-path-narrow-panel`    | 1600  | dark  | `89c4beb557489c435b74723af51f539b62fc6a6e2a085e7107d32b2edd59ba90` |
| `components-taskdetails-filediff--long-path-narrow-panel`    | 1600  | light | `20555947c13a6e5f3f2d86125ce5ae839cbabe714d97c42e1765b4d9589bd826` |
| `components-taskdetails-filediff--modified-file-story`       | 1600  | dark  | `2f79b444f2f7c5892209e2460fdd8f1657475dd04940d60dc147debcb8b315e4` |
| `components-taskdetails-filediff--modified-file-story`       | 1600  | light | `31c9b1c6c7faef1e7bddd87d906926ceea5c15ccb98b0133380c0a8c334e7fe3` |
| `components-taskdetails-filediff--with-navigation`           | 1600  | dark  | `20168537939ce7ae56bc9a82b9d8f420206dda7017a442f1909aeecc7120bfe8` |
| `components-taskdetails-filediff--with-navigation`           | 1600  | light | `017f1665af28110e3d136b7cbaf3a8b18433f869e7cbcaf0d8b474f504c78a49` |
| `components-taskdetails-modifiedfiles--default`              | 1600  | dark  | `ab2a62500fd82155e045be08d115429459690265da5635b5d6bd11098dec57e2` |
| `components-taskdetails-modifiedfiles--default`              | 1600  | light | `6ae13ba29b66004e0b3c2249dce90a8d458dcb1a4b639d7f0321534814723c4c` |
| `components-taskdetails-modifiedfiles--empty-state`          | 1600  | dark  | `3b874d1b7d93d8611ae931a5718f6c1506e34da5925f843db97d9da80a544d88` |
| `components-taskdetails-modifiedfiles--empty-state`          | 1600  | light | `883d9032d4ded727db1df112bd8188ac902335b233840efa6aeb90a8625af0ae` |
| `components-taskdetails-modifiedfiles--many-files`           | 1600  | dark  | `df05fb5801f4e363b22d334c56cc835ac61a20e1c0e7a7facb69e9d9e3b8e7cb` |
| `components-taskdetails-modifiedfiles--many-files`           | 1600  | light | `7256eaff68eb0a97c731d2de3933bd007111c80a25cdda997d064538cd6c919a` |
| `components-taskdetails-modifiedfiles--status-filtered`      | 1600  | dark  | `fbad4f9a31bdaea491b66e5c239a88a9b24fe6547f3c9039dc5b1a8d36421059` |
| `components-taskdetails-modifiedfiles--status-filtered`      | 1600  | light | `f81d34debe40d62d1aed10b5e06900f0f1f0fe0cea530d7b9b4228ae44d1cd81` |
| `components-taskdetails-modifiedfiles--with-search`          | 1600  | dark  | `a0819c7607af6c3a2234feeb30a10f5dd620f19e93817ba8b3ebf3fe5e6933f1` |
| `components-taskdetails-modifiedfiles--with-search`          | 1600  | light | `57782f42c3ef708fae05e1c7e4dad5d81d8fbb5916bc7bdd6f79c418dc9a3471` |
| `components-taskdetails-taskdiffsummary--large-diff`         | 1600  | dark  | `8407688e0fc0a779d4396768e8b863e72430f8d784f7bf16747fe54ba6ccedea` |
| `components-taskdetails-taskdiffsummary--large-diff`         | 1600  | light | `8407688e0fc0a779d4396768e8b863e72430f8d784f7bf16747fe54ba6ccedea` |
| `components-taskdetails-taskdiffsummary--no-changes`         | 1600  | dark  | `ddb4b03dd2be827f94f4b62cf756e1ea66c7f8ea64f63b4568610fd3e4c858ac` |
| `components-taskdetails-taskdiffsummary--no-changes`         | 1600  | light | `ddb4b03dd2be827f94f4b62cf756e1ea66c7f8ea64f63b4568610fd3e4c858ac` |
| `components-taskdetails-taskdiffsummary--small-diff`         | 1600  | dark  | `89ad811d81380852b230d85036fdbe63fe09aa6727b51b9f5e62ee6d87495848` |
| `components-taskdetails-taskdiffsummary--small-diff`         | 1600  | light | `89ad811d81380852b230d85036fdbe63fe09aa6727b51b9f5e62ee6d87495848` |
| `components-taskdetails-taskdiffsummary--untracked-only`     | 1600  | dark  | `ddb4b03dd2be827f94f4b62cf756e1ea66c7f8ea64f63b4568610fd3e4c858ac` |
| `components-taskdetails-taskdiffsummary--untracked-only`     | 1600  | light | `ddb4b03dd2be827f94f4b62cf756e1ea66c7f8ea64f63b4568610fd3e4c858ac` |
| `components-workspacesidebar--pie-popup-open`                | 1600  | dark  | `2d03f264d4bff89c046b3b1a4a6730487fb9c123c15f552dd77d80d0c1ae51ca` |
| `components-workspacesidebar--pie-popup-open`                | 1600  | light | `c3e5a6835d5a5bc5092070cb1898a0a133b26b25cd611283a12cdfa971096f6d` |
| `pages-home--changes-sidebar-maximized`                      | 1600  | dark  | `e5f3eb19e5fb23c510e6aca9424df879084dc7cbd88ebf72ac69398b6d3944be` |
| `pages-home--changes-sidebar-maximized`                      | 1600  | light | `0049a75755f4c92f3fcef80993bdcba73a4fb465fe73c11c4590cbd9c5031841` |
| `pages-home--with-changes-sidebar`                           | 1280  | dark  | `bc10e3d648b58637961fc33a2083b0cc6fad94f5c4ad28d20fbc1a21b87e6abc` |
| `pages-home--with-changes-sidebar`                           | 1280  | light | `f619f2fa03a1aac1b0e7c2d773a7dc31517dcaaca4b5ce0a8846e20c57a109ec` |
| `pages-home--with-changes-sidebar`                           | 1600  | dark  | `4e9e74578ffcea8f1077ba5bbf5105a880929f60c5207d2fc2ea4ddf452289a2` |
| `pages-home--with-changes-sidebar`                           | 1600  | light | `79431e1039d7269cc3f763dfe29542e2b3845a9802018dfe60a9253da535df35` |
| `pages-home--with-changes-sidebar`                           | 1920  | dark  | `7e37e4bbe6c775282610c455856f425da17e86d962a1c9b8ffd2c21fd7c72e69` |
| `pages-home--with-changes-sidebar`                           | 1920  | light | `596e6aaa140836e55a1cef84cf6bb0de59209456a0f1779689a6b5c8e4fda816` |
| `pages-home--with-changes-sidebar`                           | 900   | dark  | `197652625d08967f154ba3b9c483f203ea25762eb3031bacbd427c134eed47bc` |
| `pages-home--with-changes-sidebar`                           | 900   | light | `57b81e76f9de52f30a24c73b4217f0bd4e6c62fd660447817b3c3eec52bf7195` |
| `pages-taskdetails--changes-filter-help-open`                | 1280  | dark  | `41e4c0f5e0ebb2fb6cb27a5c35f7aeffe697b62f0639daa7d286aaa92dda9367` |
| `pages-taskdetails--changes-filter-help-open`                | 1280  | light | `7560c345a0e6701320da965d9755f58eddcfcee2d0b7e8793cad866e95dfcbff` |
| `pages-taskdetails--changes-filter-help-open`                | 1600  | dark  | `0119cdcbbae90b79be8a7207c9443c20b9eda30e484b801c4624e831e8200f47` |
| `pages-taskdetails--changes-filter-help-open`                | 1600  | light | `e343da307c302eef66da2f723ad2b5229ae0fb2e02ca59922ba649c69de01d97` |
| `pages-taskdetails--changes-filter-options-open`             | 1280  | dark  | `254a11e46278e295ffaa7d0d77d85a2d9bb2b36dde07352e2a049ec6c3ffd668` |
| `pages-taskdetails--changes-filter-options-open`             | 1280  | light | `265b33b79a22d777f27ec551d364dbc7f5a0ecd067c441085c8c55584cb27d35` |
| `pages-taskdetails--changes-filter-options-open`             | 1600  | dark  | `a3960054b1a59ac3858ac86f0c830984c17a3117492836f55d46bfaf4c22cfba` |
| `pages-taskdetails--changes-filter-options-open`             | 1600  | light | `3104b90cf23860fab5d5f0dbf09ef64449d5f2341dcc881d360bee3711d335bf` |
| `pages-taskdetails--changes-filter-options-open`             | 1920  | dark  | `f6bef8f0b0fb5f344ca6ff410d6abb99b2365e49d6d1b49367c9a948747d98cc` |
| `pages-taskdetails--changes-filter-options-open`             | 1920  | light | `2790ca4d48173c674abfe5684890f2f1a9519c2d4c88783e246c2f62b249b7d6` |
| `pages-taskdetails--history-search-options-open`             | 1280  | dark  | `a89354aa7d3389b77a11ff42fde3b0b3ffae1898e6f4b7f800e246e1b22c2445` |
| `pages-taskdetails--history-search-options-open`             | 1280  | light | `7224b574b1b3d7ef029c6dfa2294cec35b0bd7627066b39fdaf24c44f0d2fece` |
| `pages-taskdetails--history-search-options-open`             | 1600  | dark  | `f2680f0df8690642515bba64997fe93bca1c5e23dfaf3eb55c474d2af74bc603` |
| `pages-taskdetails--history-search-options-open`             | 1600  | light | `a97d7f16af6095b8b480d6d6c46cbae3118d2966568fd6687ca8bd1d050a49af` |
| `pages-taskdetails--history-search-options-open`             | 1920  | dark  | `956f1f856eeca980dce7253e785b7535f7319280a6d6905688263b301475488e` |
| `pages-taskdetails--history-search-options-open`             | 1920  | light | `ae838c6d6c960d6864fd8583365a6768fba515bd177d1ccfe45b3656820201eb` |
| `pages-taskdetails--history-search-options-open`             | 900   | dark  | `b669599ed92cce63e2a58a8694f27c5a5b4f9a8388f7a151b792a9d6efcfade5` |
| `pages-taskdetails--history-search-options-open`             | 900   | light | `0d3b08dec7bce48abffc8709ca213ecb2ca233f3447e76afcceed654535b0af4` |
| `pages-taskdetails--review-areqs`                            | 1280  | dark  | `9738631f3c3396a3ca4fdacf9100740a7d4f1b43f5a0b63dc755a322c798dcfb` |
| `pages-taskdetails--review-areqs`                            | 1280  | light | `2115c3317b11b01c8d54c17fb3a9a95177f4299bf0f24aa093417c7e2959085d` |
| `pages-taskdetails--review-areqs`                            | 1600  | dark  | `e3dd280c9a659d981397ae9eda2ce0f23fa694eef9cdf84db8b3b5d21968b6be` |
| `pages-taskdetails--review-areqs`                            | 1600  | light | `7c963843da5028ae331057dbde64794c689c256ed3ba6e58b6395877c0f085f7` |
| `pages-taskdetails--review-areqs`                            | 1920  | dark  | `902cb0370909d87642e40c792ff334f5d4583038e0a905a50ad3738892309650` |
| `pages-taskdetails--review-areqs`                            | 1920  | light | `5bbdf05a1bda4ecb645a062e17aafbc9faa8a0a1e1403bc92e1266ebecc939cb` |
| `pages-taskdetails--review-areqs`                            | 900   | dark  | `014c47789a4eeb0b5c7075f08b049f5efa767e4a21be31bcce33b8469be75a50` |
| `pages-taskdetails--review-areqs`                            | 900   | light | `1c9ecd2b0e1756bce890e0aa7d84915783d16a8bde3b20b03ff0d672e31eeb41` |
| `pages-taskdetails--review-code`                             | 1280  | dark  | `8890a9779dfba7173129e919c18b6cf4b9013e7006669a0f8e80b3f8b77a845e` |
| `pages-taskdetails--review-code`                             | 1280  | light | `e02397a4f95c9b8908b42bc162787e2032f9b127d191937858d7ad83abfeac7f` |
| `pages-taskdetails--review-code`                             | 1600  | dark  | `6456ef1fe5369c843f7bdc2eb989c0c239c0190a778cc8cd04efd067833dbe57` |
| `pages-taskdetails--review-code`                             | 1600  | light | `5a098c7da03da79242ba481e6263b599699c36a62a79f873daf39f5cda9a8ac8` |
| `pages-taskdetails--review-code`                             | 1920  | dark  | `46a06d82454b21bb42174568eace62d69f3e0b20d301986e685fb6cf13b3b3e8` |
| `pages-taskdetails--review-code`                             | 1920  | light | `d6b396ba90386f2d06e928bed1be37f699bb1d8517d52192dd5e7c87bce2995d` |
| `pages-taskdetails--review-code`                             | 900   | dark  | `5e587b86eeb948413561fc5250a6feadbca180cadac5a2342efdc03a1edb2d70` |
| `pages-taskdetails--review-code`                             | 900   | light | `ea72041e21303966dd880d6eb3b17ef2b8ae16e520114f2640460fe646c82589` |

</details>

## `sidebars`

Briefs: left-sidebar.md right-sidebar.md.

**Group rating:** 5/10

### sidebars

**Rating:** 5/10. At 1280–1920 the two sidebars align well: filter boxes share a y and the header rules form one line. But the light-theme Code diff is unreadable, the 900 px right sidebar breaks (wrapped tabs, misaligned filter, overlapping file header), and the light card grid has lost its card frames and buttons.

B = `baseline/sidebars/`. Coverage: I viewed 24 of the 66 PNGs, at least one width/theme of every story. The ones I skipped are other widths or themes of stories I had already seen.

**Findings** (most severe first):

1. [blocker] Right sidebar, Code tab diff, light theme: added and removed lines use hard-coded dark-green and dark-red backgrounds (`#1f3a2a`-like) while the syntax text uses the light palette, so most code on added lines is invisible (dark-blue or black on dark green). This is the "hard-coded dark diff backgrounds in light" anti-pattern of RSB §8, and fails WUI-HF-4 badly. The "N files changed" bar is also a black slab in light. Stories: `changes-sidebar--branch-code-medium` 1600 light (`B/changes-sidebar--branch-code-medium-1600-light-wc-macos.png`), `pages-taskdetails--review-code` 1920/900 light (`B/pages-taskdetails--review-code-1920-light-wc-macos.png`, `…-900-light…`). Level: shared component (diff viewer). Fix: drive line backgrounds from tokens (`--diff-add-bg`, `--diff-del-bg`), using a light tint in light (e.g. `#e6ffec` / `#ffebe9`, GitHub-style) and the current tint in dark. Give the summary bar `--surface-inset`.
2. [blocker] Right sidebar at 900: the tab bar wraps to 3 rows (Requirements/Specs, Impl Details/Tests, Code), against RSB-3. That pushes the filter box down to y≈143 while the left one sits at y≈105 (LSB-53/RSB-58 fail by about 38 px). The placeholder is clipped mid-word ("Type ? for hel"), against RSB-6. Stories: `pages-home--with-changes-sidebar` 900 dark/light, `pages-taskdetails--default` 900, `…review-areqs` 900, `…review-code` 900 (`B/pages-home--with-changes-sidebar-900-dark-wc-macos.png`, `B/pages-taskdetails--default-900-dark-wc-macos.png`). Level: shared component (changes-sidebar tab bar). Fix: replace `flex-wrap` with `flex-nowrap overflow-x-auto`, and use short labels (`Reqs`, `Impl.`) below ~420 px via a container query. At narrow widths shorten the placeholder to "Filter… Type ? for help".
3. [blocker] Code tab file header at 900: the "Modified" pill overlaps the "Load Full File" text, and the path and "+2 -0 lines" stack onto two more lines. Stories: `pages-taskdetails--review-code` 900 light/dark (`B/pages-taskdetails--review-code-900-light-wc-macos.png`). At 1280 the header still wraps to 3 lines (~80 px, budget ≤ 48 px per RSB-57) (`B/pages-taskdetails--review-code-1280-dark-wc-macos.png`). Level: shared component (diff file header). Fix: lay the header out as a grid with the path in a `minmax(0,1fr)` track that truncates. Put actions in an overflow or icon buttons, and move the line counts onto the path row.
4. [major] Left sidebar card grid (maximized and `width-*`), light theme: session and branch cards have no frame or fill (white on white). The Share/Stop/Cancel buttons render as ghost text around 1.5:1 with no border, and the "Queued" chip is nearly invisible. This fails LSB-50, criterion 7 and WUI-HF-4/5. Stories: `pages-home--left-sidebar-maximized` 900/1600 light (`B/pages-home--left-sidebar-maximized-1600-light-wc-macos.png`), `components-workspacesidebar--width-960` / `--width-1280` light (`B/components-workspacesidebar--width-1280-1920-light-wc-macos.png`). Level: shared component (sidebar card). Fix: give cards `bg-[--surface-card] border border-[--border-default] rounded-lg`, not `white/[0.05]`. Make the buttons use the shared secondary button with `--border-interactive` (#7f8a9c light) and `--text-secondary`.
5. [major] Card grid in dark: the selected card gets a 2–3 px cyan glow border (neon; Style target). The sub-session list of "Implement OAuth2…" spills below the card frame instead of sitting inside it. Branch-tree cards (boxed rows) sit next to rich session cards with different internal padding (the LSB §8 anti-pattern). Stories: `pages-taskdetails--left-wide` 1600 dark (`B/pages-taskdetails--left-wide-1600-dark-wc-macos.png`), `components-workspacesidebar--full-screen` 1600 dark. Level: shared component. Fix: show selection as a 1 px `--border-active` plus a `--brand` 8 % fill, with no shadow glow. Render sub-sessions inside the card body, and give every card one 12 px padding.
6. [major] Resize handles in light show as a visible 4 px grey band at rest (x≈288 and x≈945), against WUI-SH-4 and criterion 1. The maximized sidebars show a stray 1 px edge line (the left edge of the right-maximized view, the right edge of the left-maximized view at 900). Stories: `pages-home--many-branches` 1600 light (`B/pages-home--many-branches-1600-light-wc-macos.png`), `components-workspacesidebar--in-page` 1600 light, `pages-home--changes-sidebar-maximized` 1600 light. Level: shared component (resize separator). Fix: make the handle background transparent at rest and show only the `--border-subtle` 1 px line. Add the brand tint on `:hover` / `:focus-visible` only.
7. [major] The filter boxes are not recognizable as inputs in dark. The fill differs from the section by about 1.04:1, the border is invisible, and the placeholder is a muted blue around 2.6:1 (RSB-7, WUI-HF-4/5). Light is acceptable (visible outline). This applies to both sidebars in every dark capture, e.g. `B/pages-home--with-changes-sidebar-1600-dark-wc-macos.png`. Level: token (`--surface-input`, `--border-interactive`, `--text-muted`). Fix: dark `--border-interactive` → #5a6f9c on the input, `--text-muted` → #8190b6 for the placeholder, and add a leading search glyph.
8. [major] Low-contrast text in light: the PROPOSED / APPROVED badges (cyan on pale cyan, ≈1.6:1), the New Conversation label (light blue on white, ≈2.6:1, LSB-42 wants ≥ 4.5:1), the "Modified"/"Added" diff pills, and pie rings for idle branches (hub-https, oauth2-refresh, ~/ah, ≈1.3:1, LSB-44). In dark, the "CONVERSATIONS" / "ACTIVE BRANCHES" headings and the requirement meta lines use the 2.6:1 muted blue. Stories: `pages-home--with-changes-sidebar` 1280/1600 light, `pages-home--many-branches` 1600 light, `changes-sidebar--manager-medium` 1600 light (`B/changes-sidebar--manager-medium-1600-light-wc-macos.png`). Level: token. Fix: use a darker brand text tone for light (e.g. #0e7490 for cyan badge text, #2563eb for links), the `--text-muted` fixes of WUI-HF-4, and a ring colour for idle pies of at least #9ca3af (light) / #5a6f9c (dark).
9. [minor] Heading styles differ between the sidebars. The left uses 11 px uppercase muted with tracking ("CONVERSATIONS"); the right uses about 12–13 px bold secondary ("NEEDS YOUR APPROVAL 3", "IN THIS SCOPE"). LSB-54 and LSB §8 require one style. Seen in all page stories. Level: shared component. Fix: one `.sidebar-group-heading` class (11 px / 600 / +0.04 em / `--text-secondary`, 24 px top gap) used by both.
10. [minor] Maximized gutters differ: the left card grid uses about a 12 px gutter and 12 px inset, while the maximized right sidebar uses 8–9 px. In the maximized right view the 5 tabs are justified across 1600 px, so the Requirements underline is about 330 px wide (also at 1920 normal width). This misses LSB-57 and RSB-4 (the underline should span the label). Stories: `pages-home--changes-sidebar-maximized` 1600, `pages-home--with-changes-sidebar` 1920, `pages-taskdetails--review-code` 1920. Level: shared component. Fix: left-align the tabs (`justify-start gap-4`), size each underline to its label, and use `gap-3 p-3` for the maximized right card grid.
11. [minor] Row rhythm: left rows are 34 px (spec 32). The "In this scope" rows are 42 px, or 58 px when the requirement id wraps ("WHOME-/AREQ1" breaks mid-identifier), which is off the 4 px rhythm set by LSB-54 and RSB-57. In dark, the scope rows and requirement cards use a near-black fill darker than the section, so they read as holes rather than raised cards. Stories: `pages-home--with-changes-sidebar` 1600 dark/light, `pages-home--changes-sidebar-maximized` 1600. Level: shared component. Fix: add `whitespace-nowrap` to the requirement id, and set row `min-h-8` with `py-1.5`. Use `--surface-card` (raised) for card fills in dark instead of the inset/black.
12. [minor] The "Undelivered" group-by uses a browser-default `<select>` ("By stage"), against RSB-11. Story: `changes-sidebar--manager-medium` 1600 light. Level: local. Fix: use the shared select, styled as an input or a menu button.
13. [minor] Window controls: in every `components-workspacesidebar--width-*` and `changes-sidebar--*` story the traffic lights sit on top of the New Conversation button or the "Requirements" tab label. These isolated component stories have no top bar or safe area. Stories: `B/changes-sidebar--branch-code-medium-1600-dark-wc-macos.png`, `B/components-workspacesidebar--width-320-1600-light-wc-macos.png`. Level: capture harness or story decorator. Fix: either skip the window-controls overlay for component-level stories, or give the decorator a 40 px top safe area. Page stories are fine: the controls sit in the top bar with no collision and no odd gap.
14. [minor] The 900 px layout keeps the left sidebar at 288 px, leaving the centre at about 353 px (< 360, WUI-SH-5/LSB-40). The `pages-taskdetails--review-areqs` 900 light capture is byte-identical to `--default` 900 light (same sha). Level: shell layout. Fix: let the shell narrow the left sidebar toward 220 px at 900.

**Pass/fail:** WUI-HF-2 pass (marginal: diff line numbers about 10 px; diff code about 15 px, larger than the 13 px target). WUI-HF-4 fail (dark muted headings and placeholders, light badges, New Conversation, light diff). WUI-HF-5 fail (dark filter box, light card-grid buttons, idle pie rings). WUI-HF-7 pass (rows 34 px, buttons ≥ 24 px; count badges are small but spaced). WUI-HF-8 pass (top-bar toggles mirror each other; the right toggle has a separator the left lacks, minor). WUI-HF-9 not assessable from stills. Criterion 7 fail (dark filter box, light card grid, light badges). Criterion 8 n/a here. LSB-52/53 and RSB-58 pass at 1280/1600/1920 (filter tops both at y≈105, header rules at y≈149) and fail at 900. LSB-54 fail (heading styles, row heights). LSB-57 fail (gutters 12 vs 8). RSB-3 fail at 900. Window-controls safe area pass on page stories and fail on component stories (harness).

**Top 3 fixes:**

1. Diff viewer: tokenise the add/del line backgrounds and the summary bar per theme (`--diff-add-bg` light #e6ffec / dark the current tint; summary bar `--surface-inset`). Rework the file header into a single truncating grid row.
2. Changes tab bar: `flex-nowrap` plus short labels below about 420 px (container query), tabs `justify-start`, underline sized to the label. This restores filter alignment at 900 and fixes the stretched tabs at 1920 and maximized.
3. Sidebar card and input tokens: cards use `--surface-card` + `--border-default` (with no `white/x`), the filter box uses `--border-interactive` (#5a6f9c dark / #7f8a9c light), raise `--text-muted` (#8190b6 dark / #6b6b6b light), and card buttons use the shared secondary button.

**Cross-cutting notes:**

- The dark `--surface-input` / `--border-interactive` invisibility likely affects every input (top search, composer).
- Light brand-tinted badges (cyan text on cyan/10) probably fail everywhere chips are used (Question chip in the centre column too).
- Hard-coded diff colours will hit every diff viewer (home and task page; RS-REQ20 parity).
- The resize-handle grey band in light is shell-wide (both separators).
- Selected-card glow (`shadow` cyan) is probably the same class used for other selected cards or focus states.
- Component stories need a decorator safe area for the window-controls overlay; all `components-*` and `changes-sidebar--*` captures are affected.

<details><summary>Captures reviewed (68)</summary>

| Story                                      | Width | Theme | SHA-256                                                            |
| ------------------------------------------ | ----- | ----- | ------------------------------------------------------------------ |
| `changes-sidebar--branch-code-medium`      | 1600  | dark  | `a7aa8706d41a1f3f7b26a5588d60f82cc9061a2938f5f84199b14647e258c0c6` |
| `changes-sidebar--branch-code-medium`      | 1600  | light | `5f3ab582266887a97bca768f36046df702fa1ba17739049ab94be4702eae0d92` |
| `changes-sidebar--manager-medium`          | 1600  | dark  | `0aac3663792788e3f45ba37a006f150111e52bd1381891426b047a3ff032f838` |
| `changes-sidebar--manager-medium`          | 1600  | light | `4d021a19a33db62b6e0543eef9d923fa76ab156170960fd15aa8c92e918eff4d` |
| `components-workspacesidebar--full-screen` | 1600  | dark  | `73a73bba77fb803cd81bd181a345c4d986892d654ad0b05d508828243809a2ab` |
| `components-workspacesidebar--full-screen` | 1600  | light | `03dc712db94bd496908eb4cb6a992b9da7aa140e3c51bef84e7fe0dadd846cdb` |
| `components-workspacesidebar--full-screen` | 1920  | dark  | `43b0ea84464b32dec3630a4495661ec2147a94a2e9aa19b981b658863c67cf97` |
| `components-workspacesidebar--full-screen` | 1920  | light | `d78da42a695521d76d664d445165b4466b5117fa3b42fe3857d08f1cd2201088` |
| `components-workspacesidebar--in-page`     | 1600  | dark  | `fa774508e5e7409d4647a9607809e329af4993aceab2c5b88c6ff68e99ce74af` |
| `components-workspacesidebar--in-page`     | 1600  | light | `1f7f7cc4d3c500f6522494bb492d9f57ded5b26c93a5c9e562fc4695e9ec342e` |
| `components-workspacesidebar--in-page`     | 1920  | dark  | `c57522f2704706088a100d363942d0bc9c80c26ef451530c743171bd08d64c62` |
| `components-workspacesidebar--in-page`     | 1920  | light | `4fdc0cc648a2d6559796c203d8acbbc21754810958f14410ae78e9abf6a56fc3` |
| `components-workspacesidebar--width-1280`  | 1920  | dark  | `7d58d19733485bcf74b8b275ca6bee41efbae868188855455f844497c685acdf` |
| `components-workspacesidebar--width-1280`  | 1920  | light | `4d125f9af7098090731c7550d1659ef34df148bdbde41b71a5401559f9c383df` |
| `components-workspacesidebar--width-320`   | 1600  | dark  | `a93eea9cab592f8321c35f53ac69f780ec086ab0c4e76fd1f35b2342ae24c482` |
| `components-workspacesidebar--width-320`   | 1600  | light | `433feaa43ef43f6a62e3d23cdd5c6cf79c8549fb272f1ee99bcbc93c8e099d5a` |
| `components-workspacesidebar--width-640`   | 1600  | dark  | `775e7aa7f8eb3d14ea99aef33228957bdcb5194061e22060b68f0bb630f50a9a` |
| `components-workspacesidebar--width-640`   | 1600  | light | `2e9d939581ebebab252bb965487ecebe4e46ab08720fe0147f369cbd82fa4c61` |
| `components-workspacesidebar--width-960`   | 1600  | dark  | `5ef1dd1105e0d30cd0e6f294fd2bb8ab96dbb67f151e89bf6a0081305d250292` |
| `components-workspacesidebar--width-960`   | 1600  | light | `ce3b14193aa8c38cc401528c441173b23fc4fbb28eb48905d54a0cf4dd7944e3` |
| `pages-home--changes-sidebar-maximized`    | 1600  | dark  | `e5f3eb19e5fb23c510e6aca9424df879084dc7cbd88ebf72ac69398b6d3944be` |
| `pages-home--changes-sidebar-maximized`    | 1600  | light | `0049a75755f4c92f3fcef80993bdcba73a4fb465fe73c11c4590cbd9c5031841` |
| `pages-home--left-sidebar-maximized`       | 1280  | dark  | `a72d19c0bcc444d3fd411a3ecb737acff061d3c02e8d0978ae86cbe3ebcf005a` |
| `pages-home--left-sidebar-maximized`       | 1280  | light | `5d9beb168c82645413e8b6b0c23b698348c30a9d58767ab5088211577faa3e2f` |
| `pages-home--left-sidebar-maximized`       | 1600  | dark  | `e607d4060f664fdad9114fb43ab47a40b2b32c88ff7e288653a9f04020f93a81` |
| `pages-home--left-sidebar-maximized`       | 1600  | light | `52a86809bf1508256ce6058691388a828f19ed9110550062f539666515d67e86` |
| `pages-home--left-sidebar-maximized`       | 1920  | dark  | `c4a4945bc1852d99c887b880c9a7fe6bf06e8d31de6c639cface158699aa7df6` |
| `pages-home--left-sidebar-maximized`       | 1920  | light | `a749c31e9656f524dfbf0cc664b145323f98739fd049251b108e9b53a48fca83` |
| `pages-home--left-sidebar-maximized`       | 900   | dark  | `d8634b4c5b9485ec56610d4cac51b7cb352ec2bcf77588f219037e8bffba8ca0` |
| `pages-home--left-sidebar-maximized`       | 900   | light | `f2eac3af68726e3ea8d0b29bdd5738c2981afb3cc0e9f7b5bc852b0aaaeedff8` |
| `pages-home--many-branches`                | 1600  | dark  | `86375e355915efaf1dca8fbed72bbd11d3b296cfe88a4769edbd6151590c47bc` |
| `pages-home--many-branches`                | 1600  | light | `e2156e2eb0b4f0decaf947550ebd4585dd9adcf1035b5d9f5103c5f4cd993658` |
| `pages-home--with-changes-sidebar`         | 1280  | dark  | `bc10e3d648b58637961fc33a2083b0cc6fad94f5c4ad28d20fbc1a21b87e6abc` |
| `pages-home--with-changes-sidebar`         | 1280  | light | `f619f2fa03a1aac1b0e7c2d773a7dc31517dcaaca4b5ce0a8846e20c57a109ec` |
| `pages-home--with-changes-sidebar`         | 1600  | dark  | `4e9e74578ffcea8f1077ba5bbf5105a880929f60c5207d2fc2ea4ddf452289a2` |
| `pages-home--with-changes-sidebar`         | 1600  | light | `79431e1039d7269cc3f763dfe29542e2b3845a9802018dfe60a9253da535df35` |
| `pages-home--with-changes-sidebar`         | 1920  | dark  | `7e37e4bbe6c775282610c455856f425da17e86d962a1c9b8ffd2c21fd7c72e69` |
| `pages-home--with-changes-sidebar`         | 1920  | light | `596e6aaa140836e55a1cef84cf6bb0de59209456a0f1779689a6b5c8e4fda816` |
| `pages-home--with-changes-sidebar`         | 900   | dark  | `197652625d08967f154ba3b9c483f203ea25762eb3031bacbd427c134eed47bc` |
| `pages-home--with-changes-sidebar`         | 900   | light | `57b81e76f9de52f30a24c73b4217f0bd4e6c62fd660447817b3c3eec52bf7195` |
| `pages-taskdetails--default`               | 1280  | dark  | `4d27052a8050b6ef2ca9cea23e842e10839c98e218d173324dd7029d4eb0a205` |
| `pages-taskdetails--default`               | 1280  | light | `4b2180f8526d52ea0cd34c27f063248c358195cc275248516a7d6fecd5c4650c` |
| `pages-taskdetails--default`               | 1600  | dark  | `b433cc3c614d3daeda141fb002747539daa00524a99addf3d160b7e1f02a2624` |
| `pages-taskdetails--default`               | 1600  | light | `a5662f5b83ef8b54f63442a0d7d847cdbca60b5720af5d230019e77b3e8baa35` |
| `pages-taskdetails--default`               | 1920  | dark  | `cdf60d08dd4a5685a682dca1b3d3d32bfdef5c102c30e20c6351094b6220088a` |
| `pages-taskdetails--default`               | 1920  | light | `54911cdcbe0af03c24f071d278ad3383ed6f725643ccaebdaaebfbabb80daadb` |
| `pages-taskdetails--default`               | 900   | dark  | `86334f29debd44b18dc7e78f680171c525e7e9ad9ca27f58832524563e4589aa` |
| `pages-taskdetails--default`               | 900   | light | `1c9ecd2b0e1756bce890e0aa7d84915783d16a8bde3b20b03ff0d672e31eeb41` |
| `pages-taskdetails--left-wide`             | 1280  | dark  | `554b18dd8e596fe2c7480faac968f5314fbdeb4c8299552beab2f3bfbb4f89ec` |
| `pages-taskdetails--left-wide`             | 1280  | light | `fca869b497e61df9a1c538dd33ff915e0a5cf0e30c25ad8b82a249c64d2a145d` |
| `pages-taskdetails--left-wide`             | 1600  | dark  | `8b414c47aaed61994206df2f1093b63f7bf54a58dcdb2717d0b808684aa71c1c` |
| `pages-taskdetails--left-wide`             | 1600  | light | `fda15bb7252ec476aaa1673a4162b18ed2880b5845e7e8333d79ba9c64217c5b` |
| `pages-taskdetails--review-areqs`          | 1280  | dark  | `9738631f3c3396a3ca4fdacf9100740a7d4f1b43f5a0b63dc755a322c798dcfb` |
| `pages-taskdetails--review-areqs`          | 1280  | light | `2115c3317b11b01c8d54c17fb3a9a95177f4299bf0f24aa093417c7e2959085d` |
| `pages-taskdetails--review-areqs`          | 1600  | dark  | `e3dd280c9a659d981397ae9eda2ce0f23fa694eef9cdf84db8b3b5d21968b6be` |
| `pages-taskdetails--review-areqs`          | 1600  | light | `7c963843da5028ae331057dbde64794c689c256ed3ba6e58b6395877c0f085f7` |
| `pages-taskdetails--review-areqs`          | 1920  | dark  | `902cb0370909d87642e40c792ff334f5d4583038e0a905a50ad3738892309650` |
| `pages-taskdetails--review-areqs`          | 1920  | light | `5bbdf05a1bda4ecb645a062e17aafbc9faa8a0a1e1403bc92e1266ebecc939cb` |
| `pages-taskdetails--review-areqs`          | 900   | dark  | `014c47789a4eeb0b5c7075f08b049f5efa767e4a21be31bcce33b8469be75a50` |
| `pages-taskdetails--review-areqs`          | 900   | light | `1c9ecd2b0e1756bce890e0aa7d84915783d16a8bde3b20b03ff0d672e31eeb41` |
| `pages-taskdetails--review-code`           | 1280  | dark  | `8890a9779dfba7173129e919c18b6cf4b9013e7006669a0f8e80b3f8b77a845e` |
| `pages-taskdetails--review-code`           | 1280  | light | `e02397a4f95c9b8908b42bc162787e2032f9b127d191937858d7ad83abfeac7f` |
| `pages-taskdetails--review-code`           | 1600  | dark  | `6456ef1fe5369c843f7bdc2eb989c0c239c0190a778cc8cd04efd067833dbe57` |
| `pages-taskdetails--review-code`           | 1600  | light | `5a098c7da03da79242ba481e6263b599699c36a62a79f873daf39f5cda9a8ac8` |
| `pages-taskdetails--review-code`           | 1920  | dark  | `46a06d82454b21bb42174568eace62d69f3e0b20d301986e685fb6cf13b3b3e8` |
| `pages-taskdetails--review-code`           | 1920  | light | `d6b396ba90386f2d06e928bed1be37f699bb1d8517d52192dd5e7c87bce2995d` |
| `pages-taskdetails--review-code`           | 900   | dark  | `5e587b86eeb948413561fc5250a6feadbca180cadac5a2342efdc03a1edb2d70` |
| `pages-taskdetails--review-code`           | 900   | light | `ea72041e21303966dd880d6eb3b17ef2b8ae16e520114f2640460fe646c82589` |

</details>

## `shell`

Briefs: task-details.md home.md top-bar.md status-bar.md.

**Group rating:** 5/10

### shell — home / task page / conversation / dashboard / workspace index / top bar / navbar

**Rating:** 5/10. The three-column shell (task, conversation, new conversation, workspace index) is calm and consistent, and the macOS safe area works there. The dashboard and Navbar fall outside the shell, though, and light theme loses several affordances entirely.

**Findings** (most severe first; severity = blocker | major | minor):

1. [blocker] Dashboard has no top bar or Navbar. Under the macOS inset the page is just the traffic lights over an empty ~60 px band, then the task composer. There is no hamburger, no workspace crumb, no search and no way back to the shell. The page background is also a different, near-black surface (#05070c-ish), not the shell's chrome blue. This violates WUI-SH-3 (Navbar matches the shell top bar) and TOP-59 (Navbar reserves the inset and centres a 36 px row on the lights). The blank band also reads as an accidental gap, not a title bar. Stories: `pages-dashboard--default` 900/1600/1920 dark, 1600 light (`.../shell/pages-dashboard--default-1600-dark-wc-macos.png`, `...-1600-light-wc-macos.png`, `...-900-dark-...`, `...-1920-dark-...`). Level: shared component (`Navbar` / app layout). Fix: render the shell `TopBar` (or a `Navbar` with the same 44 px row, `--window-controls-inset-start` padding, `.window-titlebar` drag region and hamburger), and use `--surface-section`/page tokens for the dashboard background.
2. [blocker] The Navbar story renders blank. It shows only the traffic lights on a dark field, at every width and in "light" too (the light and dark captures share one sha256, `aa1f1e24…`). This means the light theme global isn't applied and the component doesn't mount. WUI-SH-3 can't be judged. Stories: `components-layout-navbar--default` 900/1600/1920 dark, 1600 light (`.../shell/components-layout-navbar--default-1600-light-wc-macos.png` etc.). Level: shared component (story/decorator). Fix: repair the story (provide the router/auth context the `Navbar` needs, honour the theme global), then re-capture.
3. [major] Light theme: cards and their buttons vanish in the maximized left sidebar's card grid and on the dashboard. Card fill and border are white on white. Share/Stop/Cancel render as ~#ccc text with no border (≈1.6:1), and the "Queued"/"Failed"/"Paused" chip text is pale on pale. Dark shows these as bordered cards and outlined buttons. This fails WUI-HF-4, WUI-HF-5, criterion 7 and criterion 12. Stories: `pages-home--left-sidebar-maximized` 1600 light (`.../pages-home--left-sidebar-maximized-1600-light-wc-macos.png`), `pages-dashboard--default` 1600 light (`.../pages-dashboard--default-1600-light-wc-macos.png`). Level: token (light `--surface-card`, `--border-interactive`) plus shared component (session card, secondary button). Fix: light card = `--surface-card` (#f7f8fa) + 1 px `--border-subtle` (#e3e6eb). Secondary buttons get a 1 px #7f8a9c boundary and `--text-secondary` (≥ 4.5:1) labels. Chip text uses the 700 tone of the status hue.
4. [major] Light theme cyan text on white fails contrast. The task title in the top bar (cyan #22d3ee-ish on white, ≈1.8:1) and the "PROPOSED" chips (cyan on very light cyan) are affected. The "Question" chips (amber on cream) and "Awaiting input" (yellow on white) fail too. Stories: `pages-taskdetails--default` 1600 light, `shell-top-bar--task-page` 1600 light, `pages-home--new-conversation` 1600 light, `pages-dashboard--default` 1600 light. Level: token (light `--brand-primary` used as text, `--status-warning` as text). Fix: add a light `--brand-text` (e.g. cyan-700 #0e7490, ≥ 5:1) and a `--warning-text` (yellow-700). Use them for every brand- or warning-coloured text in light.
5. [major] The page title has a different style on each shell page. The task page shows a cyan ~12.5 px regular title. The conversation page shows a bold ~15 px heading-white title plus a mono `live: fork-b7` tag. The top-bar conversation story shows "Manager · Plan the Q1 roadmap" as a cyan 12 px link. Issues shows bold white. So one slot (the title, TOP-63 / TDP-REQ18) has three looks. Stories: `pages-taskdetails--default` 1600 dark, `pages-home--conversation` 1600 dark, `shell-top-bar--conversation` 1600 dark, `pages-workspace-index--issues` 1600 dark. Level: shared component (TopBar title slot). Fix: use one title style, 14 px/600 in `--text-heading`. Mark live/running state with the pie and the activity strip, not by colouring the title cyan.
6. [major] At 900 px the right sidebar's tabs wrap to 3 rows (Requirements·Specs / Implementation Details·Tests / Code), about 80 px tall. This pushes its filter box 37 px below the left filter box and breaks criterion 10 and criterion 11 (nothing clips or wraps at 900). The search placeholder is also clipped mid-word ("Search specs, tasks, s") and the Ctrl K hint disappears. Stories: `pages-taskdetails--default` 900 dark, `pages-home--conversation` 900 dark, `pages-home--new-conversation` 900 dark, `pages-workspace-index--issues` 900 dark, `shell-top-bar--*` 900 dark. Level: shared component (right-sidebar tab bar, search box). Fix: make the tab bar one row that scrolls horizontally, or shorten labels ("Impl.") with an overflow "…" menu. Below ~1000 px collapse the search to a 28 px icon button or shorten the placeholder to "Search…".
7. [major] In center-only mode prose has no measure cap. The feed runs to 1277 px wide at 1600 and 1920, and the whole right half is an empty band. Lists and messages hug the left edge. This fails WUI-HF-1 and criterion 11 (extra width should go to content up to the measure, not to empty bands). Stories: `pages-taskdetails--center-only` 1600/1920 dark, 1600 light (`.../pages-taskdetails--center-only-1920-dark-wc-macos.png`). Level: shared component (feed column). Fix: `max-width: 75ch; margin-inline: auto` on the feed and instruction-card container (code and diff blocks may stay full width).
8. [major] Icon-button and button states differ between themes. "Settle" is plain text with no boundary in dark but a bordered button in light. The instruction-card attach/mic/menu buttons are bordered in dark and bare icons in light. Light shows a vertical divider before the right sidebar toggle that dark lacks. Share and Open in IDE are dimmer at rest than the hamburger and toggles. This fails WUI-HF-8 and criterion 12. Stories: `pages-home--conversation` 1600 dark vs light, `pages-taskdetails--center-only` 1600 dark vs light, `shell-top-bar--task-page` 1600 dark vs light. Level: shared component (`barIconButtonClass`, secondary button). Fix: give every bar icon button the single `barIconButtonClass` and every text button the one secondary-button class in both themes, with identical rest colour `--text-secondary`.
9. [major] Sidebar-toggle pressed state is not visible in dark. In the dark `shell-top-bar--conversation` story (left shown, right hidden) both toggles render the same grey. Light shows the shown toggle in brand blue. The maximized state (`pages-home--left-sidebar-maximized`) shows no distinct toggle state in either theme. This fails WUI-SH-6 and WUI-HF-8. Stories: `shell-top-bar--conversation` 1600 dark, `pages-home--left-sidebar-maximized` 1600 dark/light. Level: shared component (sidebar toggle). Fix: on = `--brand-primary` glyph in both themes; maximized = brand glyph + `--surface-hover` fill (or a filled panel glyph).
10. [minor] Scrolling content shows through behind the sticky Question rows. The clipped line "all pass." is visible between and under them, and the sticky band has no solid backing below the second row. Stories: `pages-taskdetails--default` 1600 dark/light, `pages-taskdetails--center-only` 1600/900/1920. Level: local (question-rows sticky container). Fix: give the sticky block an opaque `--surface-section` background that covers its full height including the bottom padding, and a 1 px `--border-subtle` under it.
11. [minor] The last row of the left sidebar tree ("Implement OAuth2 authenti…", the selected row) is cut off by the status bar. There is no bottom padding, and the maximized card grid likewise shows a half-card at the bottom. Stories: `pages-taskdetails--default` 1600/900 dark, `pages-home--left-sidebar-maximized` 1600/1920 dark. Level: shared component (left sidebar scroll area). Fix: add `padding-bottom: 8px` plus scroll-into-view for the selected row, or a fade mask at the scroll edge.
12. [minor] The maximized left sidebar's card grid has large empty bands. Cards are top-aligned in fixed rows, so a 3-row card sits next to a 380 px tall "agents" card. At 1600, column 4 only holds tiny one-line cards. It also doesn't yet look like a sibling of the dashboard grid (different card padding, button sizes ~22 px tall). This touches WUI-SH-7 and criterion 5. Stories: `pages-home--left-sidebar-maximized` 1600/1920 dark. Level: shared component (card grid). Fix: use a masonry/column layout (`columns: 320px`) or `grid-auto-flow: dense`, and share the card component and button size (28 px) with the dashboard.
13. [minor] Text below the role minimums. The tab count badges (e.g. "7", "12") are ~10 px with ~2:1 contrast on their pill in dark. The dashboard "ARENA" label is ~9 px. "live: fork-b7" and the composer placeholder "Enter your instructions…" are ~11 px mono in a muted tone that looks under 4.5:1 in dark. This fails WUI-HF-2 and WUI-HF-4. Stories: `pages-taskdetails--default` 1600 dark, `pages-dashboard--default` 1600 dark, `pages-home--conversation` 1600 dark. Level: token (`--text-muted`) plus local. Fix: badges at 11 px `--text-secondary` on `--surface-hover`, composer placeholder in the sans 13–14 px with the raised `--text-muted` (#8190b6), and nothing below 10 px.
14. [minor] The workspace index's query input renders its filter text with a solid blue/teal highlight, which reads as a live text selection rather than syntax tokens. The input boundary itself is barely visible in dark. Stories: `pages-workspace-index--issues` 1600 dark/light, 900 dark. Level: local (query input). Fix: style tokens as subtle chips (`--surface-hover` + 1 px border) or plain coloured text, and give the input a ≥ 3:1 outline (#5a6f9c dark / #7f8a9c light).

**Pass/fail:**

- WUI-HF-2: fail. Tab count badges ~10 px, "ARENA" ~9 px, small mono placeholders.
- WUI-HF-4: fail. Dark muted placeholders and badges; light cyan titles and chips, amber/yellow text, ghost buttons.
- WUI-HF-5: fail. Light cards, buttons and inputs have no boundary; the dark composer and query input boundaries are faint.
- WUI-HF-7: mostly pass. Bar icon buttons are ~28 px; dashboard and card Stop/Cancel/Share are ~22 px tall but spaced.
- WUI-HF-8: fail. Settle and composer buttons differ by theme, Share/IDE are dimmer at rest, and the dark toggle pressed state is missing.
- WUI-HF-9: not assessable from rest-state captures. The selected rows use a cyan outline, which is fine.
- Criterion 7: fail in light (cards, buttons and inputs unrecognizable); partial in dark.
- Criterion 8: n/a (no popups open in these captures).
- Window controls safe area: pass on every shell page. The lights are centred on the 32 px axis, the first control starts at ~80 px, and nothing collides with them. Fail on the dashboard and the Navbar story, which have no bar beside the lights, so the reserved area reads as an empty gap. The Navbar story is blank.

**Top 3 fixes:**

1. Give the dashboard and secondary pages a real Navbar/TopBar with the macOS inset (WUI-SH-3, TOP-59), and fix the blank Navbar story.
2. Light-theme affordance pass. Add a card fill + `--border-subtle`, a secondary-button boundary at #7f8a9c, `--brand-text` (cyan-700) and `--warning-text` tokens for all brand and warning text, and darker chip text.
3. Unify the shell top bar. Use one title style (14 px/600 heading colour), one `barIconButtonClass` and one secondary button in both themes, a visible pressed and maximized toggle state in dark, and a no-wrap right-sidebar tab bar plus compact search at 900 px.

**Cross-cutting notes:**

- Light `--brand-primary` used as text (cyan on white) likely fails everywhere it labels links, titles and chips.
- The light card and secondary-button tokens (white on white, no border) probably affect every card grid and dialog footer.
- Dark `--text-muted` is still the old low-contrast value in placeholders, counts and meta lines across sidebars.
- The right-sidebar tab bar wrapping at narrow widths will affect every right-sidebar story at ≤ 1000 px.
- Per-theme divergence of button chrome ("Settle", composer icon buttons) suggests theme-specific overrides bypassing the shared button classes.
- The storybook theme global isn't applied to `components-layout-*` stories (identical light/dark sha), so check other component stories for the same capture defect.

<details><summary>Captures reviewed (40)</summary>

| Story                                | Width | Theme | SHA-256                                                            |
| ------------------------------------ | ----- | ----- | ------------------------------------------------------------------ |
| `components-layout-navbar--default`  | 1600  | dark  | `aa1f1e247ced0060f12825f2f695406ea6c44fa2ee72b6e04fbf7aa3dadeae83` |
| `components-layout-navbar--default`  | 1600  | light | `aa1f1e247ced0060f12825f2f695406ea6c44fa2ee72b6e04fbf7aa3dadeae83` |
| `components-layout-navbar--default`  | 1920  | dark  | `bacbc061adcfcc410a52b81e52dba24c3aaf564c9293142c7b5440281254747c` |
| `components-layout-navbar--default`  | 900   | dark  | `2d17451777d69289bccde1e379ad009ac629fe7d365dbcf329c53c5f115e21d3` |
| `pages-dashboard--default`           | 1600  | dark  | `9965323b4c70656c0289c0d8cfd8bdbfc5fcaf5fe720b984f00ae13f15c521d1` |
| `pages-dashboard--default`           | 1600  | light | `573320428a5f67068f33774d708042fcc918607b7938c332067fca66e05ea5b9` |
| `pages-dashboard--default`           | 1920  | dark  | `7af065421608f61dcfdf1f138200e863c2e60185ca3274daea3a909b24003ad9` |
| `pages-dashboard--default`           | 900   | dark  | `315de3f11482fa70e3e859e128d23672c9c5c0031b38e07fedcc32c4ee687664` |
| `pages-home--conversation`           | 1600  | dark  | `37de895c2f6d5b8380a3413ad079dd0a052757bfe0ad06cb00ba705665b6ac87` |
| `pages-home--conversation`           | 1600  | light | `79431e1039d7269cc3f763dfe29542e2b3845a9802018dfe60a9253da535df35` |
| `pages-home--conversation`           | 1920  | dark  | `7e37e4bbe6c775282610c455856f425da17e86d962a1c9b8ffd2c21fd7c72e69` |
| `pages-home--conversation`           | 900   | dark  | `9135a8f5a7dc654bd51bf0714a8ab7c1d5bd30f3bc28020a1d275a2bfa9249fd` |
| `pages-home--left-sidebar-maximized` | 1600  | dark  | `e607d4060f664fdad9114fb43ab47a40b2b32c88ff7e288653a9f04020f93a81` |
| `pages-home--left-sidebar-maximized` | 1600  | light | `52a86809bf1508256ce6058691388a828f19ed9110550062f539666515d67e86` |
| `pages-home--left-sidebar-maximized` | 1920  | dark  | `c4a4945bc1852d99c887b880c9a7fe6bf06e8d31de6c639cface158699aa7df6` |
| `pages-home--left-sidebar-maximized` | 900   | dark  | `d8634b4c5b9485ec56610d4cac51b7cb352ec2bcf77588f219037e8bffba8ca0` |
| `pages-home--new-conversation`       | 1600  | dark  | `69602178f6c2c13d6e72b04033c6fff99f5b8c98bd012f511421284458e643ac` |
| `pages-home--new-conversation`       | 1600  | light | `2b93553e4e00f42125a986bec5db755bea37fd8be9a8006243252cc70dfdc538` |
| `pages-home--new-conversation`       | 1920  | dark  | `abc088d8c6c7e78356ab15b76d9efc190f15fadb64f2d859f2f5bb59471799ac` |
| `pages-home--new-conversation`       | 900   | dark  | `99a252986db5d80929d86d97614c34db38e38586cf1093ae72e191ba035a0eaa` |
| `pages-taskdetails--center-only`     | 1600  | dark  | `34b3c71973835f1ff5c9bfbb39aef1289020adb7b83c196a65e5e1d9d55fe55c` |
| `pages-taskdetails--center-only`     | 1600  | light | `0042b8f7c38c680b84579540c69e73d4891358eca018a4e3ca36f5b03f298c50` |
| `pages-taskdetails--center-only`     | 1920  | dark  | `c90bc9b38ab5615eae4db8dcedab0249644010676124c3be287e28a9d42a34f0` |
| `pages-taskdetails--center-only`     | 900   | dark  | `4e7ad8d114290b5d3300a748d27997fcf51999263f81e5a915f4696554f2d36f` |
| `pages-taskdetails--default`         | 1600  | dark  | `b433cc3c614d3daeda141fb002747539daa00524a99addf3d160b7e1f02a2624` |
| `pages-taskdetails--default`         | 1600  | light | `a5662f5b83ef8b54f63442a0d7d847cdbca60b5720af5d230019e77b3e8baa35` |
| `pages-taskdetails--default`         | 1920  | dark  | `cdf60d08dd4a5685a682dca1b3d3d32bfdef5c102c30e20c6351094b6220088a` |
| `pages-taskdetails--default`         | 900   | dark  | `86334f29debd44b18dc7e78f680171c525e7e9ad9ca27f58832524563e4589aa` |
| `pages-workspace-index--issues`      | 1600  | dark  | `6dcf17922f06929c6905799a544d630b60c08fdf70ed79dddb2f4921784c2df4` |
| `pages-workspace-index--issues`      | 1600  | light | `810bd5f18c9137e748ac027fb8d63c0231f6aaa04b668b6a32459df98b3b043c` |
| `pages-workspace-index--issues`      | 1920  | dark  | `1bcc8facabff16e019fcc3c949e87967a7ed1a362b057fbb0775e9f21d18a383` |
| `pages-workspace-index--issues`      | 900   | dark  | `03a1f97061bb3ce5b9597435a227cd0f0ed6caab41ed9a4531768f436feadc20` |
| `shell-top-bar--conversation`        | 1600  | dark  | `e8d65cee14ecb724e4938fdb04a9cc98f6a4cd3217d94648e407c9d151706da4` |
| `shell-top-bar--conversation`        | 1600  | light | `6a044d8796bd7b3be7eac43c2ad0f4bdf067b477dea97508d712e54dcbaddc2c` |
| `shell-top-bar--conversation`        | 1920  | dark  | `01934d18051208d5fcacd1ff9b5112a8adbd846682dc2e25d5f8a45770fef125` |
| `shell-top-bar--conversation`        | 900   | dark  | `58c9c5021609d8f6a7069212ae6670938c6577f4471d34b2ba961d450ba071b6` |
| `shell-top-bar--task-page`           | 1600  | dark  | `c784ef74b571a9c988b817799b4be6792ae7d4f5c995b0a9a5a89dc6c9db7c0f` |
| `shell-top-bar--task-page`           | 1600  | light | `f60f7eeafb87555a82ec3bfe0b99f4c05f8a597d3eaa79a9fce0c138b81c2229` |
| `shell-top-bar--task-page`           | 1920  | dark  | `3521ccde0e1c6bb1d68621d88e951a3756deef7b22c36002598a961483ec7941` |
| `shell-top-bar--task-page`           | 900   | dark  | `06dc1e628ead0e5f33bec519c4d6d8c7827974d94afb45eda7cb52228f93d8ec` |

</details>

## `states-left-sidebar`

Briefs: left-sidebar.md.

**Group rating:** 5/10

### states-left-sidebar

**Rating:** 5/10. The 288 px tree reads well and is calm. The layout is pleasantly dense and the mono/sans split is clear. It falls down on the hard gates: the pie popup is a centred modal, the light theme loses buttons, cards, chips and the error banner, and the card grid mixes boxed rows with rich cards and floats some content outside its cards.

**Findings** (most severe first; severity = blocker | major | minor):

1. [blocker] Pie popup: it opens as a centred, 510 px wide modal with a full-page blurred and dimmed backdrop. It should be anchored below the row's pie, without a backdrop (LSB-35 hard gate, TDP-REQ19, criterion 8). The header also shows "Overall Progress 0%" while 9/19 deliverables are done (the data looks wrong). Stories: `components-workspacesidebar--pie-popup-open` 1600 dark (`baseline/states-left-sidebar/components-workspacesidebar--pie-popup-open-1600-dark-wc-macos.png`) and light (`.../components-workspacesidebar--pie-popup-open-1600-light-wc-macos.png`). Level: shared component (the sidebar's TaskProgressViewer host). Fix: mount it through the same anchored `.popup-surface` popover the top bar uses (placement bottom-start, 4 px offset, max-h 70vh, no backdrop or blur), and compute overall progress from the deliverable counts.
2. [blocker] Window controls collide with New Conversation: in every standalone component story the traffic lights (x 17–69, y 26–38) sit inside the New Conversation button (y 8–41), over its left part and next to its `+` glyph. The safe area is not applied (WUI-SH-9). Stories: `components-workspacesidebar--default`, `--nested-session-selected`, `--width-320`, `--width-640`, `--width-960`, `--pie-popup-open`, 1600 in both themes (e.g. `.../components-workspacesidebar--default-1600-dark-wc-macos.png`). Level: story decorator / shared shell safe-area. Fix: give the sidebar's component stories the same 54 px top safe-area row as `--in-page`/`--full-screen`, or pad the sidebar header with `padding-top: var(--titlebar-safe-area)` when the sidebar is the top-left element.
3. [major] Light card grid: session-card Share/Stop/Cancel buttons are about 1.3:1 grey text with no boundary, so they read as disabled ghost text. The Queued and Running chips are near-invisible (pale text on pale fill, about 1.5–2:1). Branch and conversation cards have no frame at all, giving white-on-white cards (LSB anti-pattern, WUI-HF-4, WUI-HF-5, criterion 7). The dark theme shows a visible frame and bordered buttons, so the two themes diverge (criterion 12). Stories: `components-workspacesidebar--full-screen` light, `--width-640` light, `--width-960` light, `pages-home--left-sidebar-maximized` light, `pages-taskdetails--left-wide` light (e.g. `.../pages-home--left-sidebar-maximized-1600-light-wc-macos.png`). Level: shared component (card frame and SessionCard action buttons). Fix: replace `white/[0.05]` and `white/[0.08]` with `border border-[--border-default]` plus `bg-[--surface-card]`. Buttons should use the shared secondary button: `--border-interactive` at the #7f8a9c reference and `--text-secondary` label. Chips should use the status-tone text tokens (e.g. emerald-700 / amber-800 equivalents) on a 10 % fill.
4. [major] Server error banner: in light it is `red-300` text on `red-50`, about 1.8:1 and unreadable. There is no Retry button. The copy is a raw dev string ("GET /api/v1/manager/conversations: 500"). The Conversations group below says "No conversations yet.", which is a false empty state after a failed fetch (LSB-26, WUI-HF-4, criterion 6). Stories: `pages-home--server-error` 1600 light (`.../pages-home--server-error-1600-light-wc-macos.png`) and dark (`.../pages-home--server-error-1600-dark-wc-macos.png`). Level: local (sidebar notice) and token. Fix: build a notice card from `--status-error` tokens with text ≥ 4.5:1 (e.g. #b42318 on #fef3f2 in light) and copy like "Couldn't load conversations". Add a 24 px "Retry" button. Keep the last good list, or show "Unavailable" instead of "No conversations yet."
5. [major] Selected row cue is too weak: in light the selected row (e.g. "Explore: ledger storage") is a pale blue 1 px border (about 1.4:1) on an almost-white fill. In dark it is a `brand/30` border (about 2.4:1). No left bar or brand title colour, so it barely differs from hover (LSB-20 hard gate, WUI-HF-10). Stories: `components-workspacesidebar--nested-session-selected` light and dark, `--default`, `--width-320`, `pages-home--left-sidebar-maximized` light (selected conversation). Level: shared component (Row). Fix: add a 2–3 px `--brand-primary` inset bar on the left edge (`box-shadow: inset 2px 0 0 var(--brand-primary)`), use `--surface-selected` (brand at about 10–12 %) as the fill, and give the title `--text-heading` at weight 500. Drop the 1 px border or raise it to `--border-active` at ≥ 3:1.
6. [major] Card grid structure: conversations and branch-only cards render as boxed one-row cards next to rich session cards (an LSB anti-pattern). The `hub-https` branch card is empty, while its session appears as a separate rich card in the next row. Sub-session lists ("2 sub-sessions", "Security review…", "Fork…") spill outside the bottom of the "Implement OAuth2…" card, so in `left-wide` the selected ring excludes them. The rows are top-aligned, which leaves 200–300 px voids under short cards (criterion 11). Stories: `components-workspacesidebar--full-screen`, `--width-640`, `--width-960`, `pages-home--left-sidebar-maximized`, `pages-taskdetails--left-wide`, both themes (e.g. `.../pages-taskdetails--left-wide-1600-dark-wc-macos.png`). Level: shared component (card grid). Fix: put a branch's sessions inside its card, and render sub-sessions inside the session card's padding. Lay conversations out as a compact row list or one card holding all conversations. Use CSS columns or `grid-auto-flow: dense` with row-span, or masonry, so short cards don't leave holes.
7. [major] Group headings: "CONVERSATIONS" and "ACTIVE BRANCHES" are about 10 px bold uppercase in dark `--text-muted` (about 2.6:1). The right sidebar's "NEEDS YOUR APPROVAL" beside them is about 12 px semibold `--text-secondary` (LSB-7 hard gate, WUI-HF-2, WUI-HF-4, LSB-54). The "HISTORY (3)" disclosure and the "No conversations yet." / "No active branches." empty-state lines are also about 10–11 px muted at about 2.6:1 in dark. Stories: `pages-home--empty`, `pages-home--loading`, `pages-home--many-branches` dark (`.../pages-home--empty-1600-dark-wc-macos.png`), and every sidebar story. Level: shared component (block-heading class shared with the right sidebar) and token. Fix: use the right sidebar's heading class for both (12 px / 600 / 0.04em / `--text-secondary`). Lift dark `--text-muted` to #8190b6 and light `--text-muted` to #6b6b6b, and set empty-state copy at 12–13 px.
8. [major] New Conversation at rest: in light the label is pale brand blue (about 2.1:1) and the border is about 1.2:1, so it reads as a disabled ghost field. In dark the border is about 1.5:1 (LSB-2 hard gate, WUI-HF-5, criterion 7). On Home routes it shows a filled, brighter "active" variant instead, so the rest state differs between pages. Stories: `components-workspacesidebar--*` light, `pages-taskdetails--left-wide` light, `pages-taskdetails--history-search-options-open` light (rest); `pages-home--*` (active). Level: shared component (button). Fix: at rest use `border-[--border-interactive]` (≥ 3:1) with a `--text-primary` label and a `--brand-primary` `+` glyph, or a solid `--surface-elevated` fill. Keep the pressed/brand-tint variant only for the current-route state, and make that variant ≥ 4.5:1 for the label.
9. [major] Count pill and pies: the count is about 14–16 px with a 10 px numeral and no visible larger hit area. Expanded and collapsed look identical (LSB-15 hard gate, WUI-HF-7). Idle/settled pies are nearly invisible (dark-grey ring on dark sidebar, about 1.3:1, e.g. `hub-https`, `oauth2-refresh`, `~/ah (no branch)`; in light, near-white rings on white). That fails the LSB-44 pie ≥ 3:1 rule, and some of those rows look like they have no glyph, so the title edge shifts. Stories: `components-workspacesidebar--default` both themes, `--width-640`/`960` dark (branch cards), `pages-home--many-branches` light (`plan-0`). Level: shared component (ProgressDot, count). Fix: give the count a 24×24 hit area (padding with a negative margin), a visual height of 16 px, 11 px tabular mono, a filled pill when collapsed and an outline when expanded. Draw the idle ring track in `--border-interactive` (≥ 3:1) in both themes.
10. [major] History search options panel: it is an inline panel that pushes the tree about 500 px down rather than an anchored popup. Section labels are 10 px uppercase muted (about 2.6:1 dark). "No values yet" placeholders are 10 px muted. "citations" and "attachments" checkbox labels are set in mono (WUI-HF-3). The native `mm/dd/yyyy` date inputs show a calendar glyph that is near-invisible in dark. "Clear filters" is a bordered button in light but plain text in dark (criterion 12). Stories: `pages-taskdetails--history-search-options-open` dark (`.../pages-taskdetails--history-search-options-open-1600-dark-wc-macos.png`) and light. Level: shared component (HistorySearch). Fix: make labels 11 px / 600 `--text-secondary`, use the sans font for checkbox labels, and give the date input `color-scheme: dark` in the dark theme. Give "Clear filters" the secondary button style in both themes. Consider rendering the panel as an anchored `.popup-surface` below the filter button (as the right sidebar's options do).
11. [minor] Loading skeleton: the bars are 12 px tall at a 20 px pitch and start at x = 12, which doesn't match the 34 px row rhythm or the pie/title columns (x 21/39). When data arrives the list jumps (LSB anti-pattern "layout jump when data loads"). Stories: `pages-home--loading` both themes (`.../pages-home--loading-1600-light-wc-macos.png`). Level: local. Fix: render skeleton rows at the real row height (32–34 px), with a 10 px circle at the pie column and a 12 px bar at the title column.
12. [minor] Row rhythm: tree rows pitch at 34 px and conversation rows at 36 px, against the 32 px budget with 2 px gaps (LSB-38, LSB-54). At 288 px × 1000, about 24 rows fit, so density is fine, but the two groups disagree. Stories: `components-workspacesidebar--default` both themes. Level: shared component (Row). Fix: give all rows `h-8` with a 2 px gap.
13. [minor] Resize handle and separators: in light, the sidebar/centre separator renders as a 3–4 px grey band (x ≈ 288–291, and ≈ 798–801 on task details) rather than a 1 px subtle line (criterion 1, LSB-55). Stories: `components-workspacesidebar--in-page` light, `pages-taskdetails--left-collapsed` light, `pages-home--*` light. Level: shared component (resize handle). Fix: give the handle a transparent 4–6 px hit area with a 1 px `--border-subtle` line, and show it in `--border-active` only on hover or drag.
14. [minor] Session card internals (grid): there is an empty band of about 30 px between the metadata line and the "Thoughts / Tool usage" lines. The activity lines are about 10 px muted text with tiny bullet glyphs. Timestamps are muted blue (about 2.6:1 dark). Stories: `--full-screen`, `--width-960`, `pages-taskdetails--left-wide` both themes. Level: shared component (SessionCard). Fix: remove the spacer, set activity lines at 11 px `--text-secondary`, and use the corrected `--text-muted` for timestamps.

**Pass/fail:** WUI-HF-2 fail (10 px headings, history-filter labels and card activity text). WUI-HF-4 fail (dark muted headings and empty states about 2.6:1; light error banner, chips, card buttons, New Conversation label). WUI-HF-5 fail (New Conversation border, selected row border, idle pie rings, light card frames). WUI-HF-7 fail (count pill about 16 px). WUI-HF-8 partial (filter-options icon button looks consistent; the sidebar toggle's on state is brand-blue in `--in-page` light but grey on Home pages). WUI-HF-9 not judgeable (no keyboard-focus story); the filter-options button shows a visible 2 px ring when pressed. Criterion 7 fail (light buttons and chips read as disabled; selected row is weak). Criterion 8 fail (pie popup is a modal). Window controls safe area: fail for the standalone `components-workspacesidebar--*` stories (lights over New Conversation), pass for `--in-page`, `--full-screen` and all page stories. LSB-2 fail, LSB-7 fail, LSB-15 fail, LSB-20 fail, LSB-35 fail, LSB-44 fail, LSB-53 pass (filter boxes share the same y of 105–140 and the same height in the page stories). LSB-34 pass (no remnant strip when collapsed).

**Top 3 fixes:**

1. Anchor the sidebar pie popup through the shared `.popup-surface` popover (bottom-start, 4 px gap, no backdrop or blur). This clears the LSB-35 blocker.
2. Token pass: dark `--text-muted` → #8190b6, light `--text-muted` → #6b6b6b, `--border-interactive` → #5a6f9c dark / #7f8a9c light. Apply them to New Conversation, the shared secondary button (Share/Stop/Cancel, Clear filters), the card frame (replacing `white/[0.05|0.08]`) and the idle pie ring. This fixes most light-theme disappearances at once.
3. Shared `Row` selected state: a 2–3 px `--brand-primary` inset left bar, a brand-tinted fill and a `--text-heading` title. Reuse it as a 2 px brand ring for the selected card in grid mode. Also give group headings the right sidebar's heading class (12 px / 600 / `--text-secondary`).

**Cross-cutting notes:**

- Light-theme status chips (PROPOSED, Running, Queued, ADDED/MODIFIED) are pale text on pale fill everywhere, including the right sidebar cards. This is one chip-token fix.
- The light secondary/ghost button (Share/Stop/Cancel) is near-invisible. It probably affects every surface that uses the same button variant.
- The dark `--text-muted` failure shows up in group headings, empty states, timestamps and filter labels on both sidebars.
- The resize handle renders as a thick grey band in light on both sidebar/centre boundaries.
- Question banners in the task-details centre overlap the first feed line ("all pass." clipped under them): a sticky-header offset issue (seen incidentally).
- The top bar "Settle" button has a border in light but none in dark (seen incidentally on `pages-home--left-sidebar-maximized`).

**Capture / story-decorator issues (separate from design findings):**

- Every standalone `components-workspacesidebar--*` story (default, nested-session-selected, width-320/640/960, pie-popup-open) renders a near-black (#05070f-ish) canvas to the right of the sidebar in the light theme. The story decorator does not apply the light page background, so only the sidebar itself is themed.
- In `components-workspacesidebar--pie-popup-open` light, the backdrop over the canvas is black while the sidebar is dimmed grey, for the same reason.
- Those same stories lack the 54 px title-bar safe area, so the traffic lights overlay the sidebar header. Fix this in the decorator (or with the WUI-SH-9 safe-area padding) before re-judging finding 2.
- In `components-workspacesidebar--pie-popup-open` light there is a stray yellow corner mark at the top edge of the second (Inbox Prioritization) milestone card. It may be a focus or debug outline.

<details><summary>Captures reviewed (32)</summary>

| Story                                                  | Width | Theme | SHA-256                                                            |
| ------------------------------------------------------ | ----- | ----- | ------------------------------------------------------------------ |
| `components-workspacesidebar--default`                 | 1600  | dark  | `364b8d50e36a97cdb94d8248a566db69cdc916b2350101c077b8fe46e6f6c272` |
| `components-workspacesidebar--default`                 | 1600  | light | `669d3c342b1d0b2fe1e830c774a8e38f311795a6de0079c8d74b02b8ace10001` |
| `components-workspacesidebar--full-screen`             | 1600  | dark  | `73a73bba77fb803cd81bd181a345c4d986892d654ad0b05d508828243809a2ab` |
| `components-workspacesidebar--full-screen`             | 1600  | light | `03dc712db94bd496908eb4cb6a992b9da7aa140e3c51bef84e7fe0dadd846cdb` |
| `components-workspacesidebar--in-page`                 | 1600  | dark  | `fa774508e5e7409d4647a9607809e329af4993aceab2c5b88c6ff68e99ce74af` |
| `components-workspacesidebar--in-page`                 | 1600  | light | `1f7f7cc4d3c500f6522494bb492d9f57ded5b26c93a5c9e562fc4695e9ec342e` |
| `components-workspacesidebar--nested-session-selected` | 1600  | dark  | `e090ba0627d13d9c272cd4f594e68a7bf9b691111896bc25f9241201a8f566e9` |
| `components-workspacesidebar--nested-session-selected` | 1600  | light | `cf7cfd919aabb6763d9b95ef7e00cd039b4497eea0c76cc5f1029e446bdc96d4` |
| `components-workspacesidebar--pie-popup-open`          | 1600  | dark  | `2d03f264d4bff89c046b3b1a4a6730487fb9c123c15f552dd77d80d0c1ae51ca` |
| `components-workspacesidebar--pie-popup-open`          | 1600  | light | `c3e5a6835d5a5bc5092070cb1898a0a133b26b25cd611283a12cdfa971096f6d` |
| `components-workspacesidebar--width-320`               | 1600  | dark  | `a93eea9cab592f8321c35f53ac69f780ec086ab0c4e76fd1f35b2342ae24c482` |
| `components-workspacesidebar--width-320`               | 1600  | light | `433feaa43ef43f6a62e3d23cdd5c6cf79c8549fb272f1ee99bcbc93c8e099d5a` |
| `components-workspacesidebar--width-640`               | 1600  | dark  | `775e7aa7f8eb3d14ea99aef33228957bdcb5194061e22060b68f0bb630f50a9a` |
| `components-workspacesidebar--width-640`               | 1600  | light | `2e9d939581ebebab252bb965487ecebe4e46ab08720fe0147f369cbd82fa4c61` |
| `components-workspacesidebar--width-960`               | 1600  | dark  | `5ef1dd1105e0d30cd0e6f294fd2bb8ab96dbb67f151e89bf6a0081305d250292` |
| `components-workspacesidebar--width-960`               | 1600  | light | `ce3b14193aa8c38cc401528c441173b23fc4fbb28eb48905d54a0cf4dd7944e3` |
| `pages-home--empty`                                    | 1600  | dark  | `b06ec0ffda3a9e4346d13a6b0a71509bfe92220afbb0fb4a9ff341f0a9ef949e` |
| `pages-home--empty`                                    | 1600  | light | `0caf50043aebcb85a7d69e3f84af2df6e11d081750c6741ed149a40661c0b84c` |
| `pages-home--left-sidebar-maximized`                   | 1600  | dark  | `e607d4060f664fdad9114fb43ab47a40b2b32c88ff7e288653a9f04020f93a81` |
| `pages-home--left-sidebar-maximized`                   | 1600  | light | `52a86809bf1508256ce6058691388a828f19ed9110550062f539666515d67e86` |
| `pages-home--loading`                                  | 1600  | dark  | `e0f5dd10a0d9c4b73b36c51da6dd4833f55f7bb4e72662eabcd4a1b093f62fd3` |
| `pages-home--loading`                                  | 1600  | light | `c8cb31f37e8dc9f5b5f3e1bb52c7ca56a7391082a1274b42c893d704c264b33b` |
| `pages-home--many-branches`                            | 1600  | dark  | `86375e355915efaf1dca8fbed72bbd11d3b296cfe88a4769edbd6151590c47bc` |
| `pages-home--many-branches`                            | 1600  | light | `e2156e2eb0b4f0decaf947550ebd4585dd9adcf1035b5d9f5103c5f4cd993658` |
| `pages-home--server-error`                             | 1600  | dark  | `55aa6fc07a921404665fbe08389585f252dc1753e23f16b9ddb202de95a4f10e` |
| `pages-home--server-error`                             | 1600  | light | `053dc6280a5358090f830f361af738b096b9c1bc9bbad95d4c084aa9752715eb` |
| `pages-taskdetails--history-search-options-open`       | 1600  | dark  | `f2680f0df8690642515bba64997fe93bca1c5e23dfaf3eb55c474d2af74bc603` |
| `pages-taskdetails--history-search-options-open`       | 1600  | light | `a97d7f16af6095b8b480d6d6c46cbae3118d2966568fd6687ca8bd1d050a49af` |
| `pages-taskdetails--left-collapsed`                    | 1600  | dark  | `e1c0045dd2069bf2f390ca0d2c09baf99d1cadf4366d1acd32631777772659cf` |
| `pages-taskdetails--left-collapsed`                    | 1600  | light | `3bfe7298d2f5ce4268adabf2bfb1a6011bced8df9c7a98f12e34b8338285100c` |
| `pages-taskdetails--left-wide`                         | 1600  | dark  | `8b414c47aaed61994206df2f1093b63f7bf54a58dcdb2717d0b808684aa71c1c` |
| `pages-taskdetails--left-wide`                         | 1600  | light | `fda15bb7252ec476aaa1673a4162b18ed2880b5845e7e8333d79ba9c64217c5b` |

</details>

## `states-top-bar`

Briefs: top-bar.md. **Excluded from fixes in this campaign** (being changed elsewhere; findings routed to the operator).

**Group rating:** 5/10

### states-top-bar

**Rating:** 5/10. The bar's skeleton is right: one 54 px row, the TOP-57 inset sits correctly after the lights on the shell stories, and the popups are anchored. But several states break: invisible selected-segment labels in Share (light), a cyan title, a search box you cannot see in dark, mono navigation, and a strip-below variant that pulls the row off the lights' axis.

Capture artifacts, noted once and not scored: light component stories (activity strip, Open in IDE, TaskProgressViewer) sit on a dark Storybook canvas. Traffic lights are drawn over component stories that are not at the window corner (`components-taskdetails-openinidebutton--…`, `components-taskdetails-timelinescrub--*`). Manrope does not load (fallback sans).

**Findings** (most severe first):

1. [blocker] Share popup, selected segments: the labels of the selected "What to share" segment and the selected "Share mode" segment (View only) do not render. Both show as empty light-cyan boxes, so the current choice cannot be read (TOP-23, WUI-HF-4, criterion 7). Stories: `pages-taskdetails--share-menu-open` 1600 light (`baseline/states-top-bar/pages-taskdetails--share-menu-open-1600-light-wc-macos.png`). Level: shared component (Share popup segmented control). Fix: the selected segment uses `bg-[var(--brand-primary)]/15 text-[var(--brand-primary)]` (light brand at AA, e.g. #0369a1), never `text-white`/inverse on a tint. Use one `SegmentedControl` class for Share, the pie popup and the GUI/TUI switch. While there, make "Copy link" brand-token styled, not `bg-cyan-500`, and keep its text at ≥ 4.5:1.
2. [major] Title is brand cyan, not plain text (TOP-18, TOP-46). In light the cyan title on the white bar is about 1.9:1 (WUI-HF-4 fail). In dark it reads as a link. Stories: `shell-top-bar--task-page-six-agents` 1280 light, `shell-top-bar--task-page-strip-below` 1280 light, `pages-taskdetails--one-agent`/`--six-agents`/`--share-menu-open` 1600 light, `shell-top-bar--task-page` 1280 dark, `shell-top-bar--conversation` 1280 light ("Manager · Plan the Q1 roadmap" in brand blue). Level: shared component (title crumb). Fix: `text-[var(--text-heading)] font-medium text-[13px]`; drop `text-cyan-300`/brand.
3. [major] Strip-below variant breaks the window-controls axis. The row moves up to centre y≈22 while the lights stay at y=32, so the lights hang below the row, next to the strip line (TOP-57, WUI-SH-9). Stories: `shell-top-bar--task-page-strip-below` 1280 light (`…/shell-top-bar--task-page-strip-below-1280-light-wc-macos.png`). Level: shared component (PageTopBar layout). Fix: when `data-window-controls="macos-inset"`, keep the 10 px top edge and the row at `--window-controls-center-y` whatever the strip position. Put the strip below the 44 px row (the bar stays 54 px), or drop the strip-below variant on macOS.
4. [major] The search box is invisible as an input in dark. Its fill is #0e1628 on the bar's #111a2e (≈1.05:1), with a 1 px edge of #0c1220 (≈1.1:1). The focused state in search-fails shows no focus ring (TOP-25, TOP-26, WUI-HF-5, WUI-HF-9). Stories: `shell-top-bar--task-page` 1280 dark, `shell-top-bar--search-fails` 1280 dark, `pages-taskdetails--three-agents` 1600 dark. Light passes only because of its grey outline. Level: token (`--surface-input`, `--border-interactive`). Fix: in dark, `--border-interactive` ≈ #5a6f9c (≥ 3:1) on the search box, or `--surface-input` ≈ #1b2742 plus an inset 1 px border. On focus, a `ring-2 ring-[var(--brand-primary)]`.
5. [major] Icon buttons in the bar have different rest colours (WUI-HF-8, TOP-22, TOP-50). In dark, Share and Open in IDE rest at a dim `--text-muted` blue, while the hamburger rests at `--text-secondary`. The open/pressed state is a 2 px cyan outline box (hamburger-open, Open-in-IDE chevron, Share in light), not a brand glyph. The workspace trigger shows a thick double cyan ring with glow. Stories: `shell-top-bar--task-page` 1280 dark, `shell-top-bar--hamburger-open` 1280 dark, `shell-top-bar--workspace-switcher-open` 1280 dark, `pages-taskdetails--open-in-ide-menu-open` 1600 dark, `pages-taskdetails--share-menu-open` 1600 light. Level: shared component (`barIconButtonClass`, `CrumbIcon`). Fix: one class for every bar button. Pressed state: `text-[var(--brand-primary)]` + `bg-[var(--surface-hover)]`. Focus: a 2 px brand ring only on `:focus-visible`. Remove the open-state `ring`/`border-cyan-*`.
6. [major] Hamburger and workspace switcher items use mono type (WUI-HF-3, TOP-8, TOP-11). The menu items ("Dashboard", "Org & Heartbeat") and the workspace names ("Client Projects", "Open Source") are mono. The current page has no marker. The "PORTAL" group label and the inactive workspace avatars ("CP", "OS") are around 2:1 on the popup fill. Stories: `shell-top-bar--hamburger-open` 1280 dark, `shell-top-bar--workspace-switcher-open` 1280 dark. Level: shared component. Fix: `font-sans text-[13px]` for items. Group labels 11 px 600 at the new `--text-muted` (#8190b6). Mark the current page with `aria-current` plus brand text and a 2 px leading bar. Inactive avatars at `--text-secondary` on `--surface-hover`.
7. [major] The All shortcuts popup clips text and is not anchored. Long labels are cut off at the popup's right edge ("Turn, Conversation, Request, Response", "this moment in t"). The popup opens at x=8 while its trigger sits at x≈400–548 (criterion 8). Stories: `shell-top-bar--status-bar-all-shortcuts-open` 1280 dark. Level: shared component (status bar shortcuts popover). Fix: anchor left-aligned to the trigger with a 4 px gap. Let the width grow to its content up to `min(560px, 100vw-16px)` and give labels `truncate` + a title, or wrap them. Set max-height 70 vh with internal scroll.
8. [major] Priority menu (TOP-17). It has no chevron glyphs, and the check is an inline "✓ " prefix, so "High" and "Normal" shift right by about 10 px against the other items. In dark the menu fill barely separates from the feed (WUI-HF-5). Stories: `shell-top-bar--priority-menu-open` 1280 light, `pages-taskdetails--priority-menu-open` 1280 dark. Level: shared component. Fix: a fixed 16 px leading column holding the check or the level's chevron glyph. Use `.popup-surface` with the strengthened `--border-popup` (dark ≈ #5a6f9c).
9. [major] Pie/progress popup (TOP-14, WUI-HF-2, WUI-HF-4). The Milestones/Sessions segment text is about 10 px. Struck-through deliverables, "Deliverables (n/m)" and the "Completed"/"Planned" chips are below AA: green on mint and cyan "40%/50%" on white are about 2:1 in light. The clipboard-refuses story shows no "Copy failed" feedback at all. The component story repeats the title ("OAuth2 Authentication") where the page shows the branch. Stories: `pages-taskdetails--pie-popup` 1600 light, `pages-taskdetails--pie-popup-clipboard-refuses` 1600 dark, `task-details-taskprogressviewer--milestones-view` 1280 light. Level: shared component (TaskProgressViewer). Fix: segments 12 px and ≥ 24 px tall. Status chip text with darker tones (green-700/cyan-700 in light). Done items `--text-secondary` + strike. Show the copy-failed tooltip in the story.
10. [major] Navbar narrow viewport renders nothing at 900. The capture is a blank page under the lights, so TOP-34/TOP-59 (Navbar inset, 36 px row centred on the lights) cannot be judged and the bar seems to disappear at 900. Stories: `components-layout-navbar--narrow-viewport` 900 dark (`…/components-layout-navbar--narrow-viewport-900-dark-wc-macos.png`). Level: shared component (Navbar) or story. Fix: check that the story mounts at 900. The Navbar must render its row at every width ≥ 360.
11. [major] Manager prototype bar ignores the safe area. The red and yellow lights sit on top of the sidebar-toggle glyph and the "Agent Harbor" logo (WUI-SH-9, TOP-57). The bar is also legacy-styled: live pill, progress bar plus "2/5" count, and a `border-purple` popover (TOP-2, TOP-21). Stories: `prototypes-manager-followup-final-chevron-popup-ctrl-m--manager-popup-open` 1280 dark. Level: local (prototype). Fix: render the popover in the real `PageTopBar` (`shell-top-bar--manager-popup-open`) or apply `--window-controls-inset-start` here; use `.popup-surface` without the colour override.
12. [minor] Narrow 900 layout (TOP-37). The title truncates to "Implement OA…" (≈ 90 px; ≥ 120 px required). The search placeholder is cut mid-word ("Search specs, tasks, s") with no ellipsis. A count chip ("3"/"4"/"6") sits after the title (TOP-2; may belong to the breadcrumb-counter work and is routed there). Stories: `pages-taskdetails--narrow` 900 dark, `pages-taskdetails--three-agents`/`--six-agents` 1600. Level: shared component. Fix: shrink the search to 160 px below `lg` with `text-ellipsis` on the placeholder, hide the count chip, keep `min-w-[120px]` on the title.
13. [minor] The activity strip at rest is nearly invisible. In light the active fill and ticks are about 1.1–1.3:1 on white. In dark idle-spans/mostly-idle the strip is a barely-there line. The end marker at the right edge is clipped by half (TOP-29). Stories: `components-taskdetails-activitystrip--default`/`--mostly-active`/`--running`/`--viewing` 1280 light, `--idle-spans`/`--mostly-idle` 1280 dark. `components-taskdetails-timelinescrub--one-hour-terminal` 1280 dark shows no ticks at all. Level: shared component (ActivityStrip). Fix: active fill `color-mix(in srgb, var(--brand-primary) 45%, transparent)`, about 1.5–2:1 so it reads as a strip without shouting, plus `px-1` inset so end markers are not clipped.
14. [minor] Open in IDE (TOP-24). The stand-in glyph `</>` differs from the page's pencil-square plus a separate chevron trigger (WHOME-REQ7). The IDE list has no preferred mark or icons. The component's detail panel uses a cyan `ring-cyan-400` focus ring, native `<select>`s, mono commands at 11 px, and ~22 px Copy buttons. Stories: `pages-taskdetails--open-in-ide-menu-open` 1600 dark, `components-taskdetails-openinidebutton--…` 1280 light, `shell-top-bar--task-page` 1280 dark. Level: shared component. Fix: one glyph for both; rows ≥ 28 px with a check on the preferred IDE; Copy buttons `h-6`; commands 12 px; brand ring.
15. [minor] Spacing and the status-bar badge. The gaps between left toggle, hamburger and workspace crumb are about 12 px each, not 4 px within a group and 8 px between groups (TOP-41). The status-bar inbox badge has white "1"/"2" on yellow (≈ 1.9:1) in light, and the bar's labels are mono. Stories: all `shell-top-bar--*` 1280; `shell-top-bar--status-bar-one-item` 1280 light. Fix: `gap-1` inside the left group; badge text `--text-inverse` dark (#422006) on the warning fill.

**Pass/fail:**

- WUI-HF-2: **fail** (10 px segments in the pie popup, ~10 px keycap "Ctrl K").
- WUI-HF-4: **fail** (cyan title in light, status chips, muted labels in popups).
- WUI-HF-5: **fail** (dark search box, dark popup edges ~1.9:1).
- WUI-HF-7: pass/borderline (Copy buttons ~22 px, Manager chevron only in the prototype).
- WUI-HF-8: **fail** (Share/IDE rest colour, outlined pressed state).
- WUI-HF-9: **fail** (no ring on the focused search; bespoke cyan glow rings elsewhere).
- Criterion 7: **fail** (Share selected segment, dark search box).
- Criterion 8: **fail** (shortcuts popup clipped and unanchored; other popups anchored correctly).
- Window controls safe area: **pass** on all `shell-top-bar--*` and `pages-taskdetails--*` stories (first control at x≈86, row centred on the lights, no empty band); **fail** for `--task-page-strip-below` (axis) and the Manager prototype (overlap); not assessable for the Navbar at 900 (blank).
- Critical ids:
  - pass: TOP-1, TOP-2 (except the count chip, routed), TOP-3, TOP-13
  - fail: TOP-8, TOP-18, TOP-22, TOP-25, TOP-44, TOP-48, TOP-50
  - partial: TOP-27 (error state fine), TOP-29

**Top 3 fixes:**

1. One `barIconButtonClass` and one `SegmentedControl` used everywhere. Rest `--text-secondary`; pressed brand glyph + `--surface-hover`; `:focus-visible` 2 px brand ring; selected segment `brand-primary` text on a 15 % brand tint. This fixes the invisible Share segments, the Share/IDE rest colour, the outlined pressed states and the glow rings.
2. Token pass. Dark `--border-interactive`/`--border-popup` → ≈ #5a6f9c, and `--surface-input` lifted to ≈ #1b2742. Light `--border-popup` → ≈ #7f8a9c. `--text-muted` → #8190b6 (dark) / #6b6b6b (light). Darker status-chip text tones in light.
3. Title crumb set to `--text-heading` 13 px 500 (no cyan). Hamburger and workspace items in `font-sans` 13 px with a current-page marker. Keep the row on `--window-controls-center-y` in the strip-below variant.

**Cross-cutting notes:**

- The segmented control (Share mode, pie Milestones/Sessions, GUI/TUI/RAW LLM) has three different implementations. Unify them.
- The dark `--surface-input` is indistinguishable from `--surface-section`, which also affects the sidebar filter boxes.
- Status chips in light (Completed/In Progress/PROPOSED, cyan percentages) fail AA app-wide; the right-sidebar PROPOSED tags show the same problem.
- The cyan outline-box "pressed/open" state also appears on the status-bar inbox and shortcuts triggers. It is a shared ad-hoc ring, not a brand-glyph pressed state.
- Mono for navigation labels recurs in the status-bar labels, the left-sidebar branch rows and the instruction-box placeholder.
- The popup edge in dark (priority, IDE, pie) is ~1.9:1 against the bar and feed. This is the `--border-popup` token for every popup.

<details><summary>Captures reviewed (39)</summary>

| Story                                                                                  | Width | Theme | SHA-256                                                            |
| -------------------------------------------------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `components-layout-navbar--narrow-viewport`                                            | 900   | dark  | `2d17451777d69289bccde1e379ad009ac629fe7d365dbcf329c53c5f115e21d3` |
| `components-taskdetails-activitystrip--default`                                        | 1280  | light | `5f63a4344d3af24c32adca8878f2fabfd57dff591802c826df40857bf2f3c308` |
| `components-taskdetails-activitystrip--empty`                                          | 1280  | dark  | `f4163eb18f5b4f70c3c6945da143fce543ed003183062838eb11ed87faecebc4` |
| `components-taskdetails-activitystrip--idle-spans`                                     | 1280  | dark  | `1562e6e319018010fe562cb21926a92c68f0b6a630ea8276057948931a1d5dd4` |
| `components-taskdetails-activitystrip--mostly-active`                                  | 1280  | light | `8870bb2545ed17af5c75b53297a986564d7e46a5ff91aa30d908d4ca4d9ba678` |
| `components-taskdetails-activitystrip--mostly-idle`                                    | 1280  | dark  | `89133312cbe9ab95e7a70e64bd046b212ad7b03aba7f9ff0956793beb641dc65` |
| `components-taskdetails-activitystrip--running`                                        | 1280  | light | `53131547d5f3fbde8ce1fcb3e764be8e30c1d2ebb04f38c82d30fe4a8be94e34` |
| `components-taskdetails-activitystrip--viewing`                                        | 1280  | light | `ffb4f9347955a6cb7c4f8bea1e8bdea51fc376c2436ddfbde531a9489ef8ef32` |
| `components-taskdetails-openinidebutton--story-task-details-open-ide-local-and-remote` | 1280  | light | `a58dd6dd042d424a48f32909985c625d104953c60bc74ad521a70aecc6f8de30` |
| `components-taskdetails-timelinescrub--five-thousand-events`                           | 1280  | light | `174fe266541ba56d5b5f6f02d29f6b44abc9d033c1da4990805ef07fae31a707` |
| `components-taskdetails-timelinescrub--one-hour-terminal`                              | 1280  | dark  | `08352711863201d9dbb79a0449ed5713c978fae381134bc62b52279a014afc70` |
| `components-workspaceswitcher--with-template-picker`                                   | 1280  | dark  | `284d185f08e78d1cac808d5a8e0a1f5848d8aa6d7367c77dd832fe8297626474` |
| `pages-taskdetails--narrow`                                                            | 900   | dark  | `9fb4985ce6976e16790afea04945edb436835790bd471c316731a8ad34e4d824` |
| `pages-taskdetails--one-agent`                                                         | 1600  | light | `3984d1c7e88e9b0da35d77e2d4aae89b6eabffd088fa0ae1e543c25d28dcb0b1` |
| `pages-taskdetails--open-in-ide-menu-open`                                             | 1600  | dark  | `4f01437db8a650d470bec2b1010591a37a74020e19091f217dce9fb367fa6e2d` |
| `pages-taskdetails--pie-popup`                                                         | 1600  | light | `6bc8dd0bade69716c54cb94d54b40117b2d445e14b9eaf393f050270ad83878b` |
| `pages-taskdetails--pie-popup-clipboard-refuses`                                       | 1600  | dark  | `d0fa71af05314e2e4e22972cf9b4be52a29e70b3fbd01764fe5d6e189818081c` |
| `pages-taskdetails--priority-menu-open`                                                | 1280  | dark  | `85b93162a78aeb48e6c68f4b23057dec2d082a0e65a485c2f88688db3557606c` |
| `pages-taskdetails--share-menu-open`                                                   | 1600  | light | `6ab87f7333a45f53930f4e97b8046fa80652ae72c0489f66e91afdb381e2f3f9` |
| `pages-taskdetails--six-agents`                                                        | 1600  | light | `426fbe7f9e9c5c77e8972a22b52c3b55b8bcff18cf750dd0efca923f28609c66` |
| `pages-taskdetails--three-agents`                                                      | 1600  | dark  | `2cc273354bde4a504b5090bd35e330756373b85b6e9cac21af486c38b4efc0e4` |
| `prototypes-manager-followup-final-chevron-popup-ctrl-m--manager-popup-open`           | 1280  | dark  | `51ada48691d7fd7213efd513f0cba2c53082cf29f1ee2cccf7a466c03754fb65` |
| `shell-top-bar--conversation`                                                          | 1280  | light | `97e22703f8f44b7252fa946e45b70bb1b5ccc2e44b48683ee8672d8e83878933` |
| `shell-top-bar--hamburger-open`                                                        | 1280  | dark  | `1a9e5f30baedbbf50f41a7bb8b120f53638aaf74ef5eadf71acd9f2aef2b45e1` |
| `shell-top-bar--priority-menu-open`                                                    | 1280  | light | `a8040e8d749e0f332c5f7b529a1731b5208237012cc5af81b0d756ecd180d944` |
| `shell-top-bar--search-fails`                                                          | 1280  | dark  | `2f2489d1962dd8242eaa2c742300508b5d2a90fb1ba6f1840f6260be31fc12fb` |
| `shell-top-bar--status-bar-all-shortcuts-open`                                         | 1280  | dark  | `07e9054977de8a274554674bd175a3064a1f4965faf583bedd62a3913b86784b` |
| `shell-top-bar--status-bar-inbox-open`                                                 | 1280  | light | `d28d36718364180ea45759f7dfd2bc66e126df590e75eaeb81e670e42250c7b8` |
| `shell-top-bar--status-bar-no-input`                                                   | 1280  | dark  | `ea32e40e06ecdacc68025a8d3f66c3821a86eea48227c15b57f9c9113812bf58` |
| `shell-top-bar--status-bar-one-item`                                                   | 1280  | light | `ff1d9b9664223029b796796d0b35c0aaa84c8b76aaa916577ac9888895b00586` |
| `shell-top-bar--status-bar-row`                                                        | 1280  | dark  | `a71ff411c04a21d423976ccb554b774031eca1149cd591fc578ff0f390c95691` |
| `shell-top-bar--status-bar-twelve-items`                                               | 1280  | dark  | `d1f9b0610d2da02a420e6c4771e3ed48ceb36450cb3c8b82862a673bb0eb0095` |
| `shell-top-bar--strip-popup-commit`                                                    | 1280  | light | `a77162fc272e5a19911b9cdbd161812faee18cf29705195d933d1e0de2822a53` |
| `shell-top-bar--strip-popup-moment`                                                    | 1280  | dark  | `9adc7a475f4fa66507b9e30b009b5b20637162376273e6cbcb4efc9770465a16` |
| `shell-top-bar--task-page`                                                             | 1280  | dark  | `177136fadaccb59f139a3cded315970324ceace33a062c4f7bb6823597c66ac8` |
| `shell-top-bar--task-page-six-agents`                                                  | 1280  | light | `bf77c4c8a497c7d5aaad4014fe1505bdec1af15a3f1af83e04d405c0c14a5bd6` |
| `shell-top-bar--task-page-strip-below`                                                 | 1280  | light | `3725933afed46603433964cd1d673397cf3dbbf9782d52e24285c4479b0b8bcf` |
| `shell-top-bar--workspace-switcher-open`                                               | 1280  | dark  | `743189f606a91d2419d0ecd914241280b3dbd5aa68f86d5cac65cedeed0cce00` |
| `task-details-taskprogressviewer--milestones-view`                                     | 1280  | light | `11483ac33308409f55a330ccf315d806046cd2277cd3da9a629f2cc552bbeb99` |

</details>

## `states-status-bar`

Briefs: status-bar.md.

**Group rating:** 5.5/10

### states-status-bar

**Rating:** 5.5/10. The row itself is calm, one line, 32 px and AA-legible, but the inbox group and both popups have clear defects: low-contrast secondary text, clipped panel rows, a pressed state that looks like a focus ring, a bell tone that disappears in light, no disabled state for Next, and a panel that is not anchored to its trigger.

Capture artifacts, not design findings: traffic lights drawn on fullscreen component stories, away from any window corner; light-theme component stories (`components-layout-footer--*` light, `shell-top-bar--*` light) shown on a dark Storybook canvas above the bar. The only real-page capture (`pages-taskdetails--inbox-list-open` 1600) has the lights at x 17–69 and the sidebar toggle at x 94, with no collision. The status bar sits at the bottom and is never affected by the lights.

**Findings** (most severe first):

1. [major] All shortcuts panel, long rows: the action labels overflow the 352 px panel and are cut off hard at its right edge, with no ellipsis or wrap: "Turn, Conversation, Request, Response…" and "The exchange's menu: this moment in t…". Criterion 6 and criterion 8 (content must scroll or wrap inside). Stories: `shell-top-bar--status-bar-all-shortcuts-open` 1280 dark and light (`baseline/states-status-bar/shell-top-bar--status-bar-all-shortcuts-open-1280-dark-wc-macos.png`, `...-light-wc-macos.png`). Level: local (shortcuts panel). Fix: `min-w-0` on the label column with `truncate` plus a `title`, or let the label wrap (`whitespace-normal`). Better still, shorten the copy and let the panel grow to `max-w-[min(420px,100vw-16px)]`.
2. [major] Inbox list, secondary text contrast. The question line ("Should the pinned file list…") and the position numbers `1.` `2.` use dark `--text-muted`, measured about #394c71–#475c85 on the popup #16213a, which is about 2.0–2.4:1. In light the question line is #989898 on white, about 2.9:1. The All shortcuts group labels (EVERYWHERE, TASK LIST…) in dark use the same muted blue at about 2.4:1. WUI-HF-4, STAT-15, STAT-30. Stories: `shell-top-bar--status-bar-inbox-open` 1280 dark/light, `pages-taskdetails--inbox-list-open` 1600 dark/light, `shell-top-bar--status-bar-all-shortcuts-open` 1280 dark. Level: token. Fix: dark `--text-muted` → #8190b6 and light → #6b6b6b, per WUI-HF-4. Put the question line on `--text-secondary`, as STAT-15 asks for the explanation line.
3. [major] Bell urgency tone and count pill in light. The bell glyph is amber (about #f2bb26) on the white bar, about 1.7:1, and the pill's white numeral on amber is also about 1.7:1. The two-digit "12" pill is barely readable. There is no second, non-colour urgency cue (no filled vs outline bell or dot), and no cyan feedback-only state appears in any story. STAT-10, STAT-33, WUI-HF-5, WUI-HF-6. Stories: `shell-top-bar--status-bar-one-item`, `-row`, `-twelve-items`, `-inbox-open`, `-all-shortcuts-open` 1280 light, and `pages-taskdetails--inbox-list-open` 1600 light. Level: token / shared component (`StatusBarInbox`). Fix: replace hard-coded amber/cyan with `--status-warning` and `--status-active`. Add a light text/glyph tone (amber-700 #b45309 for the glyph; pill fill #b45309 with white text, or the 600 fill with #1f1300 text). Draw a filled bell when an agent is stopped and an outline bell for feedback only.
4. [major] Next in inbox has no disabled state when nothing waits. With no count, `Alt+] Next in inbox` uses exactly the enabled colour (#abaab1 dark, the same as the other hints), so it looks clickable but does nothing. STAT-11, STAT-32, WUI-HF-8, WUI-HF-10. Story: `shell-top-bar--status-bar-no-input` 1280 dark/light (`.../shell-top-bar--status-bar-no-input-1280-dark-wc-macos.png`). Level: shared component (`ShortcutButton`). Fix: one `disabled` style for every hint: `--text-muted` (after the token fix), no hover fill, `cursor-not-allowed`, `aria-disabled`.
5. [major] The open/pressed state reads as a focus ring. The bell with its list open, and the All shortcuts hint with its panel open, are each drawn as a 1.5–2 px rounded outline (teal in dark, blue in light) with no fill and no glyph change. From a still image this looks like keyboard focus, and the pressed and focus states cannot be told apart. WUI-HF-8 (pressed = `--brand-primary` glyph), STAT-35. Stories: `shell-top-bar--status-bar-inbox-open`, `-all-shortcuts-open` 1280 both themes, `pages-taskdetails--inbox-list-open` 1600. Level: shared component (`barIconButtonClass` / hint button). Fix: pressed = `bg-[--surface-hover]` plus `--brand-primary` glyph/key text, keeping the 2 px ring for `:focus-visible` only.
6. [major] All shortcuts panel is not anchored to its trigger. It opens at `left-2` (x 8), while the trigger hint sits at x 396–548, so it appears detached from what opened it. STAT-19, criterion 8. Story: `shell-top-bar--status-bar-all-shortcuts-open` 1280 dark/light. Level: local. Fix: anchor with the shared popover positioning: left edge = trigger left, 4 px above the bar, clamped to viewport − 8 px.
7. [major] Whole bar set in mono. Labels ("New conversation", "Next in inbox", "Navigate") use JetBrains Mono like the keys, so keys and labels separate only by weight. Dark keys and labels share one colour (#abaab1), and so do light ones (#4b5563). STAT-5, STAT-29, WUI-HF-3. Stories: every capture in the group. Level: shared component (`Footer` / `ShortcutButton`). Fix: drop `font-mono` from the footer root and put `font-mono font-semibold text-[--text-secondary]` on the key span only. Set the label in the UI sans at 12/400, in `--text-primary` at 80%, or keep secondary.
8. [minor] The inbox list touches the bar. The list's bottom border sits on the bar's top border (0 px gap, expected 4 px), and its shadow darkens the left part of the bar (#0d1424 vs #111a2e dark, #f2f3f4 vs white light), so the bar looks stained under the popup. STAT-14. Stories: `shell-top-bar--status-bar-inbox-open` 1280, `pages-taskdetails--inbox-list-open` 1600, both themes. Level: local (`InboxNavigation` popup). Fix: `bottom: calc(var(--status-bar-h) + 4px)`. The All shortcuts panel already leaves about 5 px.
9. [minor] Inbox list is missing required parts. It has no "Waiting for you" header or label, and no keyboard-highlighted row is shown, as the story brief asks. Hover and selection treatments cannot be judged. The 12-item story only shows the bar, so the scrolling list is untested. STAT-14, STAT-15, STAT-17. Stories: `shell-top-bar--status-bar-inbox-open`, `-twelve-items` 1280. Level: story coverage plus local. Fix: open the list in the twelve-items story with item 2 highlighted (2 px leading `--brand-primary` bar + `--surface-hover`). Add an 11 px uppercase "WAITING FOR YOU" group label.
10. [minor] All shortcuts rows and keycaps. Rows are 20 px tall (y 271→291), and the keys are plain bold mono text with no `kbd` keycap box, so they do not read as keys. STAT-20, WUI-HF-2 (`kbd` 11 px mono, 16 px box). Story: `shell-top-bar--status-bar-all-shortcuts-open` 1280 both. Level: shared component (a `Kbd`). Fix: `min-h-6` rows. Keys as `<kbd>` with 1 px `--border-interactive` (≥ 3:1), `rounded`, `px-1`, `h-4`, 11 px mono.
11. [minor] The left group moves when the count changes. "Alt+]" starts at x 48 with no count, x 66 with "1"/"2" and x 71 with "12", so Next, New conversation and All shortcuts all shift sideways as items arrive. STAT-8 ("without the left group moving"), STAT-9. Stories: `shell-top-bar--status-bar-no-input` / `-one-item` / `-twelve-items` 1280. Level: shared component (bell button). Fix: give the bell button a fixed min width (e.g. `min-w-[44px]`), or overlay the pill on the glyph's top-right inside a 28 px box.
12. [minor] Bell size and count text. The bell glyph is about 11 px (not 16 px). The count numeral is about 9–10 px and does not look tabular. STAT-9, WUI-HF-2 (chips/badges 11 px). Stories: all `shell-top-bar--*` 1280. Level: shared component. Fix: `size-4` glyph, pill `text-[11px] font-bold tabular-nums h-4 min-w-4 px-1`.
13. [minor] Some contextual hints are wrong. On the task details page the right group shows the task-feed hints `↑↓ Navigate · Enter Go` instead of the task-page `Ctrl+M Message manager`. The draft hints read "Launch draft" rather than "Launch Agent(s)", and "Go" is a vague label. STAT-8. Stories: `pages-taskdetails--inbox-list-open` 1600, `components-layout-footer--draft-textarea-focused` 1280. Level: local (`PageStatusBar` hints). Fix: per-focus hint sets from the PRD table, with "Agent(s)" following the selected count.
14. [minor] The Footer component stories show only `Ctrl+N` and `Ctrl+?`: no bell or Next in inbox. They do not show the left group that every shell page renders. STAT-2 and STAT-41 coverage. Stories: `components-layout-footer--default-footer`, `--draft-textarea-focused`, `--session-card-focused` 1280 both. Level: story. Fix: render the default inbox slot in the Footer stories, or document that they show the bare frame.

**Pass/fail:**

- WUI-HF-2: fail (count pill about 9–10 px; panel keycaps missing; bar labels 12 px pass).
- WUI-HF-4: fail (inbox question line and position numbers, panel group labels in dark; question line in light). Bar hints pass at about 7.5:1 in both themes.
- WUI-HF-5: fail (light amber bell 1.7:1; popup border dark #34476d is borderline but the fill reads against the near-black page; light panel and list pass via border + shadow).
- WUI-HF-7: borderline pass (hints about 22 px tall, passing only by ≥ 16 px spacing; bell box about 44×24).
- WUI-HF-8: fail (pressed = outline ring; no disabled hint style).
- WUI-HF-9: not shown (no focus story). The pressed ring is indistinguishable from focus.
- Criterion 7: fail (keys not keycaps; disabled Next looks enabled; pressed vs focus ambiguous).
- Criterion 8: fail (panel unanchored and clipping text; list has 0 px gap to the bar).
- STAT-1: pass, 32 px, one row.
- STAT-3: pass at 1280/1600 (no chips in the bar on `pages-taskdetails--inbox-list-open` 1600).
- STAT-5: fail (all mono).
- STAT-6: borderline pass.
- STAT-7: fail.
- STAT-9: fail (glyph and count size; layout shift).
- STAT-10: fail in light.
- STAT-13: not captured (no 900 or 360 px).
- STAT-14: partial (opens upward, left-aligned, 448 px; 0 px gap, no label).
- STAT-15: fail (contrast, no highlight).
- STAT-19: fail (unanchored).
- STAT-31: pass.
- Window controls safe area: pass on the page capture; the component stories show the known artifact.

**Top 3 fixes:**

1. Token pass: dark `--text-muted` → #8190b6 and light → #6b6b6b. Use the `--status-warning` / `--status-active` tokens, with a darker light-theme tone (#b45309) for the bell glyph and pill, white numerals at AA, and a filled-vs-outline bell cue.
2. One shared hint/icon-button state set (`barIconButtonClass` + `ShortcutButton`): pressed = `--surface-hover` fill + `--brand-primary` glyph/key, focus-visible = 2 px ring only, and disabled = muted + `cursor-not-allowed` (apply it to Next when the count is 0). Sans labels with mono keys, and a fixed-width bell box with an 11 px tabular pill.
3. Popups: anchor All shortcuts to its trigger via the shared popover positioning. Truncate or wrap its labels, use `kbd` keycaps and 24 px rows. Lift the inbox list 4 px above the bar and add the "Waiting for you" label and a keyboard-highlight row style.

**Cross-cutting notes:**

- Dark `--text-muted` on `--surface-popup` (about 2.4:1) breaks every popup's group labels and metadata, not just this one.
- The pressed/open state drawn as an outline ring likely repeats on other bar icon buttons (top bar popovers) and collides with focus-visible.
- Hard-coded amber status tones vanish on white wherever they are used as glyphs or text (question chips in the centre column look similarly pale in light).
- Popup anchoring and the 4 px gap above the triggering surface are not applied consistently. Check every bottom-anchored popover.
- `kbd` hints are rendered as bare bold mono text in several places (the search box "Ctrl K" has a box, the panel does not). One `Kbd` component is needed.

<details><summary>Captures reviewed (20)</summary>

| Story                                              | Width | Theme | SHA-256                                                            |
| -------------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `components-layout-footer--default-footer`         | 1280  | dark  | `bfa6b2f7fd984d1ab18b7988f966c4c2a8bb83ee2d9483a15dda65b9b64fe5d6` |
| `components-layout-footer--default-footer`         | 1280  | light | `88a1bf8b8d3ca2100132ce245d09560b411ed53034c94d23c476926c097a22e0` |
| `components-layout-footer--draft-textarea-focused` | 1280  | dark  | `df0f1705131b8be0946b9d3c1fded4fddce4d14eba2f84a2a878979851d1be80` |
| `components-layout-footer--draft-textarea-focused` | 1280  | light | `959438c5f5b92e75d3c98e2eecdc5c051b5945676aed451a99cb191030e3c70a` |
| `components-layout-footer--session-card-focused`   | 1280  | dark  | `d0a51c0246cd420ff482909d71fa9b99c801abb776db055eacdf85263db0a4b3` |
| `components-layout-footer--session-card-focused`   | 1280  | light | `74a03e18d8edfaffd39db9915f05c67ab2d6473df64f211b05ae735393f9b5bc` |
| `pages-taskdetails--inbox-list-open`               | 1600  | dark  | `7b22a3bfbb9c84f7380ec347f65584af3755a1c142ead96af1c0b32768b9fc97` |
| `pages-taskdetails--inbox-list-open`               | 1600  | light | `c32fc320d0de6cea6410b4d96372f789213575b868704c9e20826aaa76593c2f` |
| `shell-top-bar--status-bar-all-shortcuts-open`     | 1280  | dark  | `07e9054977de8a274554674bd175a3064a1f4965faf583bedd62a3913b86784b` |
| `shell-top-bar--status-bar-all-shortcuts-open`     | 1280  | light | `c9208ab7458e49f63c93c62676c33ccf9cfa1b7ed9f8d8c8922a0e1d5fdc81a4` |
| `shell-top-bar--status-bar-inbox-open`             | 1280  | dark  | `73222909e3f37696bb1ba4c509830e48dce5c5bbee29a7bf2a2363e586f2d305` |
| `shell-top-bar--status-bar-inbox-open`             | 1280  | light | `d28d36718364180ea45759f7dfd2bc66e126df590e75eaeb81e670e42250c7b8` |
| `shell-top-bar--status-bar-no-input`               | 1280  | dark  | `ea32e40e06ecdacc68025a8d3f66c3821a86eea48227c15b57f9c9113812bf58` |
| `shell-top-bar--status-bar-no-input`               | 1280  | light | `d9ce7d243a309d3136702a6e9996c60cb14876c07e7103e141ef119992908659` |
| `shell-top-bar--status-bar-one-item`               | 1280  | dark  | `e836076e58f54884ea46b4c336981854d93a38a634f714b6334f921cc8ff897d` |
| `shell-top-bar--status-bar-one-item`               | 1280  | light | `ff1d9b9664223029b796796d0b35c0aaa84c8b76aaa916577ac9888895b00586` |
| `shell-top-bar--status-bar-row`                    | 1280  | dark  | `a71ff411c04a21d423976ccb554b774031eca1149cd591fc578ff0f390c95691` |
| `shell-top-bar--status-bar-row`                    | 1280  | light | `1ceacef2fb080a2cc72bf3165f40d2cfae271d2a788b2e0f502cca2fc0225158` |
| `shell-top-bar--status-bar-twelve-items`           | 1280  | dark  | `d1f9b0610d2da02a420e6c4771e3ed48ceb36450cb3c8b82862a673bb0eb0095` |
| `shell-top-bar--status-bar-twelve-items`           | 1280  | light | `6e8a6b5d0dbecb0e5c17c8bb8af984c28a845b8d532dbe64e38f1ba15e50a405` |

</details>

## `instruction-card`

Briefs: instruction-card.md.

**Group rating:** 3/10 (lowest part; parts: 4, 3)

### instruction-card (part 1 of 2)

**Rating:** 4/10. The card works and its layout holds, but almost every part reads like a terminal: 9–11 px mono everywhere, a tiny disabled-looking Go, glyph-only buttons. Its popups and dialogs use three different styles, and the light theme has several unreadable status and primary-button colours.

**Findings** (most severe first; severity = blocker | major | minor):

1. [major] Light-theme primary and status colours fail contrast. The model dialog's primary button is white on cyan #00b8db (≈2.3:1). The agent-switch warning "Another agent software: the session is stopped and resumed." is yellow on white (≈1.9:1). The context % figures are #ca8a04/cyan on white (≈2:1), and the "Submitted successfully" pill is green on mint. The same dialog family uses brand blue for Apply in Advanced Launch but cyan for Switch model/agent, so there are two primary colours. WUI-HF-4, CARD-49, CARD-54. Stories: `pages-taskdetails--model-dialog-agent-switch` 1600 light (`…/pages-taskdetails--model-dialog-agent-switch-1600-light-wc-macos.png`), `pages-taskdetails--model-switch-fails` 1600 light (`…/pages-taskdetails--model-switch-fails-1600-light-wc-macos.png`), `task-details-instructionscard--context-medium` 1280 light (`…/task-details-instructionscard--context-medium-1280-light-wc-macos.png`), `--confirmed` 1280 light, `pages-taskdetails--advanced-launch-open` 1600 light. Level: token plus shared component (dialog primary button). Fix: in light, every primary button uses `--brand-primary` fill (#2563eb class) with white text (≥4.5:1); warning text uses a yellow-700 text token (#a16207); pie figures use `--text-secondary`, with colour only on the glyph.
2. [major] Go and the composer controls are tiny and unrecognisable. Go is a 10 px mono label with a ⏎ glyph. Disabled in dark it is #445a82 on #16213a (≈2.2:1), and even when enabled it has no filled brand style. Launch options is the text glyph `≡`. In light, Attach, Record and `≡` have no boundary at all, while in dark they have 1 px boxes, so the button set differs between themes. CARD-22/23/24, WUI-HF-8, criterion 7. Stories: `pages-taskdetails--default` 1600 dark and light (`…/pages-taskdetails--default-1600-{dark,light}-wc-macos.png`), `pages-home--new-conversation` 1600 light. Level: shared component (InstructionsCard composer controls, barIconButtonClass). Fix: Go = shared primary button, 28 px high, 13 px sans "Send"/"Go"; disabled = `--surface-hover` fill with `--text-secondary` label at 3:1 and `cursor-not-allowed`; replace `≡` with a sliders icon; use one icon-button class (transparent at rest, hover fill) in both themes.
3. [major] Popups do not share one surface or type scale. The context popup is all 12 px mono with no title. Its section headings ("FILES IN CONTEXT", "COMPACTIONS") are brand cyan, while the cost popup's headings are muted grey-blue. "not available" is in error red for a normal state. The cost popup is all mono with sub-lines in `--text-muted` (≈2.4:1 on the popup fill). It uses a native checkbox, has a divider before "By model" only, and has no Account/runway section or Switch Account (CARD-19). Section spacing is uneven (By model rows are 22 px, the others 18 px). CARD-16/17/18, criterion 8, WUI-HF-3/4. Stories: `pages-taskdetails--context-popup` 1600/1920 dark, 1600 light (`…/pages-taskdetails--context-popup-1600-dark-wc-macos.png`), `pages-taskdetails--cost-popup-open` 1600/1920 dark, 1600 light (`…/pages-taskdetails--cost-popup-open-1600-dark-wc-macos.png`). Level: shared component (`.popup-surface`, StatusRowChips popups). Fix: 13 px Manrope labels, tabular mono figures only, 11 px/600 uppercase headings in `--text-secondary`, the shared checkbox/switch, one 12 px section gap with dividers between all sections, and state words in `--text-secondary`, not `--status-error`.
4. [major] The context popup is not anchored to its chip and covers the composer. It opens offset to the right of the pie (popup 785–1135 px against the pie at about 760 px). It covers Attach, Record, Options and Go, and overhangs into the right sidebar. The chip shows no "open" state. CARD-16, CARD-41, criterion 8. Stories: `pages-taskdetails--context-popup` 1600 dark (`…/pages-taskdetails--context-popup-1600-dark-wc-macos.png`), 1920 dark, 1600 light. Level: shared component (popup positioning). Fix: align the popup's left edge to the chip's left edge (4 px gap above it), flip only at the viewport edge, and give the chip `aria-expanded` styling (`--surface-hover` fill plus `--border-interactive`).
5. [major] The model dialog uses native blue radios. Its "(current)" marker is about 9 px in `--text-muted`. Model ids are 10 px mono in `--text-muted` (≈2.4:1). Cancel is bare text with no button affordance. In the `--model-dialog` story the primary "Switch model" looks enabled in dark but washed out (disabled) in light, so the two themes disagree. CARD-20, WUI-HF-2/4, criterion 7. Stories: `pages-taskdetails--model-dialog` 1600 dark and light (`…/pages-taskdetails--model-dialog-1600-{dark,light}-wc-macos.png`), `--model-dialog-agent-switch`, `--model-switch-fails`. Level: shared component (ModelSwitchDialog, shared radio/option rows). Fix: selectable rows (28 px, hover fill, selected = brand tint plus check), 11 px `--text-secondary` ids, Cancel as the shared secondary button, and one disabled-primary recipe in both themes.
6. [major] The card's typography is below the minimums. The placeholder "Enter your instructions…" is 11 px mono in about #475c85 (dark, ≈2.6:1). The text area is 11 px mono, against CARD-46's 14 px prose (that requirement is marked done, but these captures still show mono). Chips are 12 px mono, so the model reads as code. In the component card, "Agents" is 10 px and the pie "42%" is about 9 px. WUI-HF-2/3/4, CARD-46/47. Stories: `pages-taskdetails--default` 1600 dark, `task-details-instructionscard--context-low` 1280 dark (`…/task-details-instructionscard--context-low-1280-dark-wc-macos.png`), `pages-home--new-conversation` 1600 dark. Level: token plus shared component. Fix: text area `font-family: var(--font-sans); font-size: var(--content-prose-size)`; placeholder colour = raised `--text-muted` (#8190b6); chips 12 px Manrope with tabular-nums figures; nothing below 11 px.
7. [major] The indicator group is missing in LLM view at 1280. The row shows only the view switch, so the model, spend and context are not visible. At 900 it is hidden in GUI too. CARD-9/CARD-10, criterion 11. Stories: `pages-taskdetails--recorded-codex-raw-llm` 1280 dark and light (`…/pages-taskdetails--recorded-codex-raw-llm-1280-dark-wc-macos.png`), `pages-taskdetails--default` 900 dark, `--advanced-launch-open` 900 dark. Level: local (container queries in InstructionsCard / TaskDetailsPageView). Fix: lower the group's container-query threshold to a card width of about 440 px. Drop the verbosity control into a menu and the rate first, and keep `[model | spend ◔]`.
8. [major] Disabled and Watch-only states lack affordance. The disabled card shows only "This input is disabled." as placeholder text. The Agents selector, options and Go look the same as when enabled, and there is no reason such as "Session ended — branch to continue" (CARD-34). TUI "Watch only" is plain 12 px mono text with no toggle boundary and no pressed state (CARD-25). Stories: `task-details-instructionscard--disabled` 1280 dark and light (`…/task-details-instructionscard--disabled-1280-dark-wc-macos.png`), `pages-taskdetails--terminal-view` 1600 dark and light (`…/pages-taskdetails--terminal-view-1600-dark-wc-macos.png`). Level: shared component. Fix: a 12 px reason line with a lock icon in the card, and the controls at 50 % opacity with no hover. Make Watch only an `aria-pressed` pill with a ≥3:1 border, an eye glyph and a brand or amber fill when on.
9. [minor] The view switch is labelled "RAW LLM" instead of "LLM" (CARD-5). The verbosity control is a bars-and-caret glyph squeezed inside the GUI segment. It stays visible, dimmed, in TUI and LLM, and it is not recognisable as a separate control (CARD-8). In light, the selected segment is pale blue with #2881ff-class text (≈3.7:1, CARD-54). Stories: `pages-taskdetails--default` 1600 light, `pages-taskdetails--terminal-view` 1600 dark, `pages-taskdetails--recorded-codex-raw-llm` 1280 light. Level: local (viewSwitch / VerbosityControl). Fix: rename the label to LLM, make the verbosity control a separate 28 px menu button shown only in GUI, and use `--brand-hover` (darker) for the selected label in light.
10. [minor] The rate is not visually separated from the spend. "~$0.41 ~$1.80/h" sits at one weight and colour (CARD-13). The context pie at 95 % is drawn as a thin outline ring that reads as empty, and has no shape cue at danger. The pie in light is very faint against white. CARD-13/50, WUI-HF-6. Stories: `task-details-instructionscard--context-high` 1280 dark and light (`…/task-details-instructionscard--context-high-1280-dark-wc-macos.png`), `pages-taskdetails--default` 1600 light. Level: shared component (ContextWindowIndicator). Fix: show the rate in `--text-secondary`. Draw a filled pie wedge on a `--border-interactive` track (≥3:1), and at ≥80 % add a notch or outline plus the `--status-error` fill.
11. [minor] The agent chip's − / + / × controls are glyphs of about 6 px with hit areas under 24 px (WUI-HF-7, CARD-39). Stories: `task-details-instructionscard--context-low` 1280 dark and light, `--fork-mode` 1280 dark. Level: shared component (ModelsDropdown chip). Fix: 20 px icon buttons with a 24 px hit area (or spacing), and lucide minus/plus/x icons at 12 px.
12. [minor] Advanced Launch Options uses mono for ordinary labels ("Sandbox Profile", "Launch in new tab"). Apply in dark is a glowing neon-cyan pill. The close × is about 10 px. The disabled "Enable Desktop" toggle in dark has no visible track. "Working Copy Mode" collides with its select (0 px gap). WUI-HF-3, style target (no glow), WUI-HF-7. Stories: `pages-taskdetails--advanced-launch-open` 1600/1920/900 dark (`…/pages-taskdetails--advanced-launch-open-1600-dark-wc-macos.png`), 1600 light. Level: shared component (LaunchOptionsModal, primary button). Fix: Manrope 13 px labels with a min label column and a ≥12 px gap, the primary button without `box-shadow` glow, a 28 px close icon button, and a toggle off-track in `--border-interactive`.
13. [minor] Submission pills: "Submitted successfully" is 12 px mono and straddles the card's top border. In light it is green on mint (≈1.5:1 text). CARD-32, CARD-51. Story: `task-details-instructionscard--confirmed` 1280 dark and light (`…/task-details-instructionscard--confirmed-1280-light-wc-macos.png`). Level: local. Fix: an inline status line in the card's bottom row (`--status-success` glyph plus `--text-secondary` text), or a toast; do not overlap the card edge.
14. [minor] In the fork-point label tab, "Fork Point" collides with the first placeholder line, with only about 6 px between the tab bottom and the text (CARD-36). Story: `task-details-instructionscard--fork-mode` 1280 dark (`…/task-details-instructionscard--fork-mode-1280-dark-wc-macos.png`). Level: local. Fix: add 8 px top padding to the text area when the fork tab is present; check the warning border against 3:1.

**Story / capture issues (not design findings):**

- The light-theme component stories (`task-details-instructionscard--*` light) render a white card on a dark (#020617-class) canvas. This is probably the story decorator not applying the light page background.
- In `pages-taskdetails--model-dialog-agent-switch` the dialog shows a model change within Codex, not the agent-switch confirmation. `--model-switch-fails` shows the agent-switch warning but no refusal error. The story names and states look swapped or not driven to the right state.
- `pages-taskdetails--multi-model-spend` is pixel-identical to `--cost-popup-open` at 1600, so the multi-model case is not covered separately. Its "By model" section lists Haiku/Opus/Sonnet while the chip says GPT 5.1 Codex, and the context popup says "Model Opus 5.5". These are fixture inconsistencies.
- The `--fork-mode` light capture is missing from this part.

**Pass/fail:** WUI-HF-2 fail (9–11 px in Go, chips, pie %, model ids, "(current)") · WUI-HF-4 fail (placeholder ≈2.6:1, popup sub-lines ≈2.4:1, light warning, primary and pie text ≈2:1) · WUI-HF-5 fail (light icon buttons have no boundary; the light flush text area has no field boundary; popup edges pass by fill plus shadow) · WUI-HF-7 fail (agent chip −/+/×, dialog close ×) · WUI-HF-8 fail (icon buttons bordered in dark, borderless in light; `≡` text glyph) · WUI-HF-9 not verifiable from stills (the Options button shows a cyan focus ring in the launch story) · criterion 7 fail (Go, Watch only, verbosity and disabled state not recognisable) · criterion 8 fail (three popup or dialog styles, the context popup not anchored, native controls) · window controls safe area pass (the traffic lights sit in a top bar band of their own; no collision; the reserved space reads as intentional).

**Top 3 fixes:**

1. Go and the composer icon buttons: the shared primary button (brand fill, 13 px sans, 28 px), one `barIconButtonClass` used in both themes, and a sliders icon in place of `≡`. A disabled recipe that uses a fill, a ≥3:1 label and `cursor-not-allowed`.
2. One popup and dialog recipe: `.popup-surface` with 13 px Manrope labels, tabular mono figures, 11 px/600 `--text-secondary` headings, the shared checkbox and option rows instead of native ones, edge-anchored positioning with an open-state chip, and one primary button colour (`--brand-primary`) in both themes.
3. Tokens: raise dark `--text-muted` to about #8190b6. Add light text tones for warning (#a16207) and brand (`--brand-hover`). Never put white text on cyan #00b8db; never use cyan or yellow as small text on white.

**Cross-cutting notes:**

- Dark `--text-muted` under 4.5:1 affects every placeholder, popup sub-line and id across the app.
- The light primary/accent cyan (#00b8db and lighter) is used as button fill and as small text in several places (PROPOSED badges, "Question" tags, the breadcrumb title). It fails contrast everywhere.
- The light "Question" pill in the question banner is yellow on pale yellow and illegible (all task pages).
- The icon-button boundary differs between dark and light, so `barIconButtonClass` is probably theme-forked.
- The light-theme diff viewer in the right sidebar renders a dark code block with near-invisible tokens, and "1 file changed" sits on a black bar (`recorded-codex-raw-llm` 1280 light).
- The primary button glow (neon-cyan `box-shadow`) appears in dark-theme dialogs; it belongs to the marketing theme only.
- Light-theme component stories use a dark canvas because of the shared decorator.

### instruction-card (part 2 of 2) — `task-details-instructionscard--*` component stories, 1280 dark/light

**Rating:** 3/10. These stories all show the old standalone card (ModelsDropdown, `≡` options, green `⏎ Go`), not the task page's bottom row. In dark it is coherent but dim. In light, most status colours (Go, Stop, save status, fork, arena, pending pill, context %) are dark-theme hues on white and fail contrast badly.

Base for every finding below: 1280 px. Paths are under `baseline/instruction-card/` and are named `task-details-instructionscard--<story>-1280-<theme>-wc-macos.png`.

**Capture / story-decorator issues (separate from the design findings):**

- **Light canvas is dark.** Every light capture renders a dark #05070D canvas around a 640×200 white decorator box. The theme is applied only to the decorator, not to the canvas. The card is therefore judged on white, not on `--surface-section`. Affects all 19 light captures, e.g. `session-idle` light.
- **`new-task-page` decorator has two boxes.** The story renders two overlapping, mis-sized boxes: one 320–960 px wide and one 960–1044 px wide. This leaves a stray white sliver to the right in light and a visible step in dark. The decorator is narrower than the content (`new-task-page` dark and light).
- **`unconfirmed` light pill straddles the decorator edge.** The pill sits across the decorator's top edge, so its upper half is drawn over the dark canvas.
- **No traffic lights.** None of these component captures draws the macOS traffic lights, despite the `wc-macos` suffix. The safe-area check is therefore not applicable here.
- **Fixture model changes between stories.** The fixtures switch between Opus 4.6 and Sonnet 4.6 across stories (`save-saved`, `fork-mode`, `with-remove-button`) for no reason. This muddies the side-by-side comparison.
- **Stories show the old card (brief §9 "Missing").** None of these stories shows the GUI/TUI/LLM switch, the indicator group, Attach or Record. CARD-5..15 and CARD-22 cannot be judged from this set.

**Findings** (most severe first):

1. [blocker] **Go in light theme (enabled).** The label is #05DF72 green on an #E6EEE9 fill, which measures 1.51:1. Go is also styled as green success rather than the shared filled brand primary (CARD-23, WUI-HF-4).
   - Stories: `session-with-text`, `full-featured-session`, `long-text`, `save-*`, `task-feed-ready`, `task-feed-multi-model`, `task-feed-arena-mode`, `with-remove-button`, `full-featured-task-feed` (all light).
   - Level: shared component (`InstructionsCard` Go button).
   - Fix: use the shared primary button, a `--brand-primary` fill with `--text-inverse` label in both themes. Drop the green hues (`text-green-*`, `bg-green-*/10`).
2. [blocker] **Draft save status (CARD-38).**
   - Light "saving" is #FEE177 on white: 1.29:1.
   - Dark "draft" is #304060 on #111A2E: 1.67:1.
   - Light "error" is #FF6467 on white: 2.89:1.
   - All are lowercase mono at about 10 px (below the 11 px minimum).
   - "error" has no Retry action.
   - `save-saved` shows nothing at all in either theme (no "Saved" glyph or word).
   - Stories: `save-unsaved`, `save-saving`, `save-saved`, `save-error`, dark and light (e.g. `save-saving` light).
   - Level: shared component (SaveStatus).
   - Fix: 11 px sans, with "Draft", "Saving…", "Saved ✓" and "Not saved — Retry".
     - Draft: `--text-muted` (after the muted-token fix).
     - Saving: `--status-warning` text tone (yellow-700 in light).
     - Saved: `--status-success`.
     - Not saved — Retry: `--status-error`, with Retry as a link button.
3. [major] **"Waiting for server confirmation…" pill (CARD-32).**
   - It floats above the card, overlapping the feed's last row.
   - Light: yellow-400 text on a pale yellow fill, about 1.4:1, near illegible.
   - Hard-coded `bg-yellow-500/20` (CARD-51).
   - Stories: `unconfirmed` dark and light.
   - Level: local.
   - Fix: move the state inline into the card's bottom row as a muted "Sending…" plus a spinner next to Go (no overlay). Use `--status-warning` text tokens for each theme.
4. [major] **Submitting state.** Go turns into the literal text "... ..." (placeholder-like copy, criterion 6). The placeholder fades to #BCBCBC on white (1.9:1) in light. CARD-23 asks for a spinner at constant width.
   - Stories: `submitting` dark and light, also `unconfirmed`.
   - Level: shared component.
   - Fix: keep the "Go" label and put a 12 px spinner in place of the `⏎` glyph. Use `aria-busy` and keep the placeholder colour unchanged.
5. [major] **Text area not recognizable as an input in light (CARD-2, CARD-55, criterion 7).** The standalone card has no boundary and no fill change against white. Only a 1 px #d4d4d4-ish divider above the bottom row shows any structure.
   - In dark, the card border #242C3F measures 1.45:1 against the canvas, and the field and row share one fill.
   - Stories: every light capture (e.g. `session-idle` light); dark `session-idle`.
   - Level: token (`--border-interactive`), shared component.
   - Fix: give the standalone card `--surface-card` plus a 1 px `--border-interactive` at the HF-5 reference (#7f8a9c light, #5a6f9c dark), and add a focus-within ring (CARD-40).
6. [major] **Disabled Go and placeholder (dark).**
   - Placeholder #475C85 on #111A2E: 2.59:1 (WUI-HF-4).
   - Disabled Go label: 2.26:1 (CARD-24 needs ≥ 3:1), with no visible "Type an instruction first" cue.
   - Light placeholder #7C7C7C: 4.17:1.
   - Stories: `session-idle`, `task-feed-empty`, `new-task-page`, `with-validation-errors` (dark and light).
   - Level: token (`--text-muted`).
   - Fix: dark `--text-muted` → #8190b6 and light → #6b6b6b, as in the main brief's table.
7. [major] **Stop button (CARD-23).**
   - Light: #FF6467 on a #FED5D7 fill, 2.16:1.
   - Both themes: uppercase "STOP" at about 10 px, a different case from "Go". Swapping between the two changes the button's width and moves the `≡` button and the context ring left by 18 px.
   - Stories: `session-processing` dark and light.
   - Level: shared component.
   - Fix: a fixed-width action slot; "Stop" in sentence case, 12 px; `--status-error` text tone (red-700 in light) on a `--surface-hover` fill with a 1 px `--status-error` border.
8. [major] **Fork mode (CARD-36), light.** The boundary #F7D77F on white is 1.4:1 (needs ≥ 3:1). The "Fork Point" label tab is yellow-on-white text, about 1.4:1.
   - Story: `fork-mode` light.
   - Level: local, with a token gap (no warning text tone for light).
   - Fix: add `--status-warning-text` (yellow-700 #a16207 in light) for the label. Use a `--status-warning` border at ≥ 3:1 (amber-600 #d97706 is 3.2:1).
9. [major] **Context indicator.** The cyan "42%" text and ring stroke (≈ #22D3EE) on white measure 1.81:1. The percentage is shown as 10 px text, whereas CARD-13 wants the figure only in the tooltip.
   - Stories: `session-idle`, `session-with-text`, `session-processing`, `long-text`, `task-feed-multi-model`, `fork-mode` (light).
   - Level: token (`--brand-*` used as text in light, CARD-54).
   - Fix: a 14 px pie only. Normal state in `--text-secondary`/`--brand-hover`; warning and danger from the status tokens.
10. [major] **Arena chip, light.** "Arena: Balanced" is #F7CD34 on #E6E0DB, 1.17:1, effectively invisible.
    - Story: `task-feed-arena-mode` light.
    - Level: local (hard-coded amber).
    - Fix: `--status-warning-text` on a neutral chip fill, or keep the chip neutral and add an arena glyph.
11. [major] **Agent chips' −/+/× controls (WUI-HF-7).** The glyphs are about 8 px and spaced about 12 px apart inside a 24 px chip, so each target is about 12×20 px with the neighbouring target inside the 24 px circle. The light chip outline (pale blue #c7d7fe-ish on white) is below 3:1.
    - Stories: all stories with a model chip (e.g. `task-feed-multi-model` dark and light).
    - Level: shared component (`ModelsDropdown`).
    - Fix: 20 px icon buttons with a 24 px hit area (`::before` inset −2 px), sans 12 px count, and a chip border of `--border-interactive`.
12. [major] **Validation errors (CARD-37).** They are red mono chips (`text-red-*` on `bg-red-*/10` boxes), about 10 px, with no icon. They are not attached to the field they concern: "Repository is required" refers to no visible field, and "Select at least one model" sits in the text area, far from the agent selector.
    - Stories: `with-validation-errors` dark and light.
    - Level: local.
    - Fix: 12 px sans `--status-error` text with a ⚠ icon, placed directly under or next to the agent selector. Use a red `--status-error` border on the selector itself.
13. [minor] **Options button (`≡`).** It is a text glyph (§8 anti-pattern). In dark it has a 28 px bordered box; in light it has no border or fill at rest, so it reads as a stray character. The two themes have different rest states (WUI-HF-8).
    - Stories: all.
    - Level: shared component (`barIconButtonClass` not used).
    - Fix: a lucide `SlidersHorizontal` 16 px icon in the shared icon-button class; rest `--text-secondary` on transparent in both themes.
14. [minor] **Typography (CARD-46/47, WUI-HF-2/3).**
    - The composer text is 11–12 px JetBrains Mono, not 14 px Manrope.
    - Chip, Go and status labels are about 10–11 px mono.
    - The `new-task-page` title "New Task" is a system bold sans rather than Manrope 600, and its subtitle is mono.
    - Stories: all.
    - Level: shared component.
    - Fix: composer `--content-prose-size`/Manrope; row labels 12 px sans; mono only for figures.
15. [minor] **Long text does not grow (CARD-3).** The text area is fixed at about 3 rows (80 px). The multi-line prompt shows only "1. Refactor…", with no scroll cue and no growth.
    - Story: `long-text` dark and light.
    - Level: shared component.
    - Fix: auto-grow to 40 vh, then a `.scrollbars-autohide` inner scroll.
16. [minor] **Remove-draft `×`.** A bare red about 8 px glyph in the text area's top-right corner. The target is under 24 px, it is red at rest (reads as an error), and it collides with the text column.
    - Stories: `with-remove-button`, `full-featured-task-feed` (dark and light).
    - Level: local.
    - Fix: a 24 px ghost icon button in `--text-secondary`, with red only on hover, in the card's header or the bottom row's right end (CARD-39).
17. [minor] **Agent selector width changes with content.** It is 320 px wide with one chip and 370 px with two (`task-feed-multi-model`), so the chevron moves. The empty "Agents" state has no placeholder affordance beyond a muted word.
    - Level: shared component.
    - Fix: a fixed min-width of 320 px, with chips flowing inside it.

**Pass/fail:**

- WUI-HF-2: fail (about 10 px on Go, Stop, save status, chip counts and errors).
- WUI-HF-4: fail (light Go 1.5:1, saving 1.3:1, ctx% 1.8:1, arena 1.2:1, Stop 2.2:1; dark placeholder 2.6:1, draft 1.7:1).
- WUI-HF-5: fail (light card or field has no boundary; dark card border 1.45:1; fork 1.4:1; chip outline in light below 3:1).
- WUI-HF-7: fail (chip −/+/× and remove `×` below 24 px with neighbours in range).
- WUI-HF-8: fail (`≡` has a different rest state per theme; not the shared icon-button class).
- WUI-HF-9: not visible in any capture (no focus story).
- Criterion 7: fail (light text area not identifiable as an input; Go not identifiable as primary).
- Criterion 8: n/a (no popup in this part); the pending pill is an overlay that fails.
- CARD hard gates: CARD-23 fail (Go below 12 px and not brand; Stop width changes), CARD-46/47 fail, CARD-9/10/14/16 not testable (old card).
- Window-controls safe area: n/a (component stories draw no traffic lights).

**Top 3 fixes:**

1. **Theme-correct status text tokens.** Add `--status-{success,warning,error}-text` tokens that are darker for light (green-700, yellow-700, red-700). Replace every `text-green-*`, `text-yellow-*`, `text-red-*`, `text-cyan-*` and amber hard-code in `InstructionsCard`, SaveStatus, the arena chip, fork mode and the pending pill with them. This fixes about 8 of the light-theme contrast failures at once.
2. **Go/Stop as the shared button family.** Go uses the shared primary button (`--brand-primary` fill, `--text-inverse`, 12 px sans "Go" or "Send"). While submitting it shows a spinner at constant width. Stop is a 12 px sentence-case danger-outline button in the same fixed-width slot. Disabled Go is the muted fill with a label ≥ 3:1 and a tooltip.
3. **Input affordance and type.**
   - Standalone card: `--surface-card` plus a 1 px `--border-interactive` (#7f8a9c light / #5a6f9c dark) with a focus-within ring.
   - Composer: Manrope 14 px.
   - `--text-muted`: #8190b6 dark / #6b6b6b light.
   - The `≡` button becomes a SlidersHorizontal icon in `barIconButtonClass`.

   Separately, fix the story decorator so light renders on a light canvas, and add the bottom-row stories listed in §9 "Missing".

**Cross-cutting notes:**

- Story decorator: the light theme is applied to an inner box only, and the canvas stays #05070D. This probably affects every component story in light.
- No status text tokens tuned for light. Dark-theme hues (green-400, yellow-400, cyan-400, red-400) are used as text everywhere.
- `--text-muted` in dark (#475c85) and the placeholder colour fail AA on every surface.
- `--border-interactive` / card border is invisible in both themes (dark 1.45:1, light none), so inputs and cards lose affordance.
- Icon-button rest state differs between themes (bordered in dark, bare in light). `barIconButtonClass` is probably not applied outside the top bar.
- Mono is used for UI labels and prose input across draft and composer components.
- Floating status pills overlay content instead of sitting inline. Check the "Submitted successfully" pill and other toasts.

<details><summary>Captures reviewed (78)</summary>

| Story                                                    | Width | Theme | SHA-256                                                            |
| -------------------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `pages-home--new-conversation`                           | 1600  | dark  | `69602178f6c2c13d6e72b04033c6fff99f5b8c98bd012f511421284458e643ac` |
| `pages-home--new-conversation`                           | 1600  | light | `2b93553e4e00f42125a986bec5db755bea37fd8be9a8006243252cc70dfdc538` |
| `pages-taskdetails--advanced-launch-open`                | 1600  | dark  | `638e3fae7c1a9d59e954739510141c7ae0dcd2cbd70f655b78adc6441bd64bae` |
| `pages-taskdetails--advanced-launch-open`                | 1600  | light | `7c948730c037d9184aa35d8873e135e92873a9651d77aa62b0382b913e3f91f6` |
| `pages-taskdetails--advanced-launch-open`                | 1920  | dark  | `754f4753a33783da71e1b17e6304b827a48c9b6815d9dc805123c3267252d180` |
| `pages-taskdetails--advanced-launch-open`                | 900   | dark  | `ebeb6255814c6e2afb79b4231a95a8a6a45c5d821646fe377bfec037b6fac138` |
| `pages-taskdetails--context-popup`                       | 1600  | dark  | `48f90eecf51c76fa3724c2df87c41435d6d65071bb04344298354df1d29be13f` |
| `pages-taskdetails--context-popup`                       | 1600  | light | `af4f2d76f7461ffe867b74b00bdff9367b24916fd87e5e1a6e269571595ecfd3` |
| `pages-taskdetails--context-popup`                       | 1920  | dark  | `c97937c3beaf056aa7b4760252df6f351b3b0158dbc82c910391879d66a5eccc` |
| `pages-taskdetails--cost-popup-open`                     | 1600  | dark  | `4378446985ab245e5ad2513e128331a3eef65672522bccb375cd5a08329a14bd` |
| `pages-taskdetails--cost-popup-open`                     | 1600  | light | `a163b51df833876eeda353b4d50a906b27d41b1a735e0b1db528d3f10470a65c` |
| `pages-taskdetails--cost-popup-open`                     | 1920  | dark  | `db3b6175c3ff3a5e69ce53836644f27e8d03541ab9d18ce5315aa48888e18eae` |
| `pages-taskdetails--default`                             | 1600  | dark  | `b433cc3c614d3daeda141fb002747539daa00524a99addf3d160b7e1f02a2624` |
| `pages-taskdetails--default`                             | 1600  | light | `a5662f5b83ef8b54f63442a0d7d847cdbca60b5720af5d230019e77b3e8baa35` |
| `pages-taskdetails--default`                             | 1920  | dark  | `cdf60d08dd4a5685a682dca1b3d3d32bfdef5c102c30e20c6351094b6220088a` |
| `pages-taskdetails--default`                             | 900   | dark  | `86334f29debd44b18dc7e78f680171c525e7e9ad9ca27f58832524563e4589aa` |
| `pages-taskdetails--model-dialog`                        | 1600  | dark  | `3c7d7d59afc3838e799a76e2b80c30fcf5e463e21e2e610773f93f64d1a1d530` |
| `pages-taskdetails--model-dialog`                        | 1600  | light | `3296fcb2511d25032e693a04bdf00d5f1bfb19eeac20a46377b8e1807eb10170` |
| `pages-taskdetails--model-dialog-agent-switch`           | 1600  | dark  | `aa49b1c5b6d833b9ae074a00618b10027c977a76fd9bb9366de6a0f4dae085f0` |
| `pages-taskdetails--model-dialog-agent-switch`           | 1600  | light | `d4afaed11b9234351ed7180da8448453f77d7beb6ffd72233c3dbd517e2dde92` |
| `pages-taskdetails--model-switch-fails`                  | 1600  | dark  | `ff3a3235b56db75868fdce4981238640a58d0c55f47128fca7adc80c7df45073` |
| `pages-taskdetails--model-switch-fails`                  | 1600  | light | `d4a60d8712e206593eca698f634f1a3fb0cd37ec6c59fa065977218bac25ebcf` |
| `pages-taskdetails--multi-model-spend`                   | 1600  | dark  | `527a8e39f0946a620b4e33ef0870dcdbdf9dad24ceabdd8966c662cc445b4236` |
| `pages-taskdetails--multi-model-spend`                   | 1600  | light | `bc854cd4fb7d32b8f969ca2be8485ef752caee7b84c5166bf0b7e8261bd575e2` |
| `pages-taskdetails--recorded-codex-raw-llm`              | 1280  | dark  | `eb72cd2742510f3d7be9c8e0443489c212209b39442771004c1617b66d1ed010` |
| `pages-taskdetails--recorded-codex-raw-llm`              | 1280  | light | `058d1eace7085a2e86afa92f6176b0ab2dc8e21b6ada5a74af31278d9736f4fd` |
| `pages-taskdetails--terminal-view`                       | 1600  | dark  | `e561f69e601532f89abeb2c051e54f4be8e0d87360c0209d8036738edcd4f84e` |
| `pages-taskdetails--terminal-view`                       | 1600  | light | `e4d8cfe375dbaaa747610e3b8666512c27c8b2fe3c5ad6dd8196ecb630c65ec0` |
| `task-details-instructionscard--confirmed`               | 1280  | dark  | `5a1f5d3addb888cebb46497aa18a4f5f64584888e247218295ac7e6101b26fb4` |
| `task-details-instructionscard--confirmed`               | 1280  | light | `2f1302b638c7b1e2af449ea88cae54c005a8a81194ab95a86a3ab700309c144b` |
| `task-details-instructionscard--context-high`            | 1280  | dark  | `34b35118968029d76f57b3321fe1f7f5c5dcd4ca723a9031d3d9814eb0cd154e` |
| `task-details-instructionscard--context-high`            | 1280  | light | `d29fcb80d5e6beeca707ad101d6097355ea9fd4b5ed25f55e03ce7528443e239` |
| `task-details-instructionscard--context-low`             | 1280  | dark  | `d5fe460af3450feaed08156e9ea51f013fd1d63f38a35de7854ca6d88c4138b6` |
| `task-details-instructionscard--context-low`             | 1280  | light | `4c779c49b09b12f5df92e3e765404c8cb349e6461d629b2ee02109f1edcf8909` |
| `task-details-instructionscard--context-medium`          | 1280  | dark  | `5baa6be9620786b103f47f61740b059413119b06b198851646e78d662d24d155` |
| `task-details-instructionscard--context-medium`          | 1280  | light | `8f1c324575387edb1db512d8325fd10f0a87d941441a5f3f2ba45dbf05778c4a` |
| `task-details-instructionscard--disabled`                | 1280  | dark  | `0e197c9365738619bcb30754e6974ce20c81498f4b5ec26cd56969aefe3a1971` |
| `task-details-instructionscard--disabled`                | 1280  | light | `139b8d28377d93eebed9067926bf8fe87928015682991089cb6a9a9c08e85767` |
| `task-details-instructionscard--fork-mode`               | 1280  | dark  | `5a1f6468d9e83b90a1f2e4d6304fcab0f456f7a0a7135c1d5ece3603f653b6aa` |
| `task-details-instructionscard--fork-mode`               | 1280  | light | `bd8060f8718a72c16e7eccdc76f3cf36fdcd3a0d6f43700eed6910c733473e00` |
| `task-details-instructionscard--full-featured-session`   | 1280  | dark  | `da5055117ded64452235590be3459c85ca3dfdb4bad0467a3fc1f3240c53e2d2` |
| `task-details-instructionscard--full-featured-session`   | 1280  | light | `bce12167180eb7d89b4cf9ebc6402541ce70013af7c52e32d172659217341a29` |
| `task-details-instructionscard--full-featured-task-feed` | 1280  | dark  | `1cfc4961f25ba4d89cdc00e800f49724f39f1e9d3ba916f598ff3d4fd8fd025e` |
| `task-details-instructionscard--full-featured-task-feed` | 1280  | light | `5f3d7f9e3a7d2ff491639b0ba52cf9227c67d38a9b98542683bdfbed49c2e503` |
| `task-details-instructionscard--long-text`               | 1280  | dark  | `20b8823fa117948bfe775405df261a0ad47ac9aa36497e72ea1b35b919a9d6a1` |
| `task-details-instructionscard--long-text`               | 1280  | light | `d24bf5b4b7708679c099a3e0b548ac7e7615f034b13b7a1e6671d8af0909cf59` |
| `task-details-instructionscard--new-task-page`           | 1280  | dark  | `59152dc3aceeb1344d6902f31f5359c428287eba83b31f74b620de1a5d99a089` |
| `task-details-instructionscard--new-task-page`           | 1280  | light | `e3cc57efe32158f0d8d819bf11667b6b2eaaec8cd470e0eff3719f047e41c471` |
| `task-details-instructionscard--save-error`              | 1280  | dark  | `18017a5fe28e3e1930a2a9c166bb3a95586e09b4fbceeb0c167c5026ddf7059b` |
| `task-details-instructionscard--save-error`              | 1280  | light | `aba3dbdfea85d6f736ef1a55c2d2fedbf81b4533b9c9ac09475cdc072acf1983` |
| `task-details-instructionscard--save-saved`              | 1280  | dark  | `0819bbd1dfd1ef02ac14437fb5cd3304502f1581223cfcdcb1a4844bc9e3f4c5` |
| `task-details-instructionscard--save-saved`              | 1280  | light | `76a5cb88e81094082cc01f09d12409e949bb22887ab2b4e5323cbec6dc6c3ea8` |
| `task-details-instructionscard--save-saving`             | 1280  | dark  | `41e0234dbcf1f289d5051fe7e168bec4a260a2f6150e364a5939f59a0eb7a5b6` |
| `task-details-instructionscard--save-saving`             | 1280  | light | `68d806d48dd42eb38a71a291abf51a6b6c1859bf3bc33acec91c33028ef6ac84` |
| `task-details-instructionscard--save-unsaved`            | 1280  | dark  | `f94e1010d552a7d29fc874756eb8c8de3751fbd5318b92209f07b2579df9b0d3` |
| `task-details-instructionscard--save-unsaved`            | 1280  | light | `1a7a5ce4fd49b2452c54558c513715b584474aefb7748d36a5147669c533f6c5` |
| `task-details-instructionscard--session-idle`            | 1280  | dark  | `17db67742ff63f57c8049d649173d1d529eca682d0e9175738d6e724927ffd0e` |
| `task-details-instructionscard--session-idle`            | 1280  | light | `0322ef793abd93c52e4f8805d47b19b02b78091bf6f8414c4d5d1c3f6d71b0ca` |
| `task-details-instructionscard--session-processing`      | 1280  | dark  | `72c7d680336583ddd14042fd54e4c4f41e9985b4533efd02d1091373524719ca` |
| `task-details-instructionscard--session-processing`      | 1280  | light | `1df50238dee8827bdd0e11b201ece4dd3de2f2f44fc35b41c988a8c3d6e7b5e0` |
| `task-details-instructionscard--session-with-text`       | 1280  | dark  | `6e698680513fba3998ba11fcb52263dd09b0baf8283b217168bc7015fe6ec13b` |
| `task-details-instructionscard--session-with-text`       | 1280  | light | `92d8bc7a791c52c15859fc5dfccc9d669a567149f354704f9a0c12abbc5efba2` |
| `task-details-instructionscard--submitting`              | 1280  | dark  | `bc08b9cf0c28f4c397c44999c54c54e6305e5cc3e837724f63fa55852b9d1e80` |
| `task-details-instructionscard--submitting`              | 1280  | light | `58fcc4b0bb86b10ef919d15ffbb85740c25318f72e813c222adb5aa63e770559` |
| `task-details-instructionscard--task-feed-arena-mode`    | 1280  | dark  | `49aecdb64deb6ec8b40a10f31ea7e0d5243cae1d1433fd32a3c2472010f9409d` |
| `task-details-instructionscard--task-feed-arena-mode`    | 1280  | light | `e86881aa236d5ef904662706ef2c908b299bfb16dfdf5dc423d789d90efb4a35` |
| `task-details-instructionscard--task-feed-empty`         | 1280  | dark  | `7152e736eb84050cf8c83b37de6a326bbe8378d798f33df50b425c2b0ecbe79b` |
| `task-details-instructionscard--task-feed-empty`         | 1280  | light | `5dcf5ebbcfbdce6062ab2fd5ddf7ef649ee1e079a317efc7c8cbf39cd6beb2aa` |
| `task-details-instructionscard--task-feed-multi-model`   | 1280  | dark  | `56866a5be7090cb10b4cc60fd3a06ed1c6d456614bb6228a57013862c867c072` |
| `task-details-instructionscard--task-feed-multi-model`   | 1280  | light | `3f30072bc42e8571377a865695a754e2a04fed2305bbf3802c1cf68ea6200eac` |
| `task-details-instructionscard--task-feed-ready`         | 1280  | dark  | `4f65bd4fa504a9c7da1ae273022aaee329ec43a22752798d0b7057981c8e738a` |
| `task-details-instructionscard--task-feed-ready`         | 1280  | light | `86cd18195f6c717ae1417fdde0e2b0d73d4a878cb03a2af701f0af159704e2c6` |
| `task-details-instructionscard--unconfirmed`             | 1280  | dark  | `e92af3e2e37a905f89bf9e7e1849cacae04d1b37293ce22051c5ad76b4e670e4` |
| `task-details-instructionscard--unconfirmed`             | 1280  | light | `061d0641adedf234b4a20b7397499b74929c6e515bd2c1a99b7dc1bea9e3ee5a` |
| `task-details-instructionscard--with-remove-button`      | 1280  | dark  | `c6d1ca263c5373845afa3c508939f181187edc3082e00c33614456daa15f4c6e` |
| `task-details-instructionscard--with-remove-button`      | 1280  | light | `a86d7bba41f98788e578df1406ba7965f11c148a62dc7ad456d19282a539c9f6` |
| `task-details-instructionscard--with-validation-errors`  | 1280  | dark  | `7aed3999d9fbe41b34e8c41c34d3883123fd3fcc0e669d89ed5f0d7030496f7d` |
| `task-details-instructionscard--with-validation-errors`  | 1280  | light | `b4a8c3a2b9f5cb03d1a0ec9c3a07b1091e67d15f67f70ecfffa8089d97c7687b` |

</details>

## `states-instruction-card`

Briefs: instruction-card.md.

**Group rating:** 4/10

### states-instruction-card

**Rating:** 4/10. The dark card is calm and usable, but the light theme borrows dark-theme neon hues (green Go, yellow fork and saving labels, cyan figures) that fail contrast. The card and its popups are still all 11 px mono. At 1280 the indicator group is missing, and the standalone stories have no visible input boundary in light.

Capture notes (not design findings): the light component stories are rendered on the dark Storybook canvas. The component stories carry no traffic lights. On the fullscreen page stories the traffic lights sit correctly at the window corner. I reviewed the `task-details-instructionscard--*` stories as 1.5x crops of the card region; I checked that no content sits outside that region. The new-task page I viewed in full.

**Findings** (most severe first):

1. [blocker] The light theme reuses the dark theme's status and brand hues as small text on white. Measured:
   - Enabled Go label `#0ADF75` on `#E5EEE9`: about 1.6:1.
   - "Fork Point" label `#FDD028` on white: about 1.5:1. Fork border `#F7D77F`: about 1.4:1.
   - Context-% text: cyan `#51E0F6` about 1.6:1, yellow (78 %) about 1.5:1.
   - "saving", the arena chip "Arena: Balanced", the "Waiting for server confirmation…" pill and the "Submitted successfully" pill are each about 1.5–2:1.
   - The model dialog primary uses the dark cyan `#00B7DA` in light, while Apply in Advanced Launch uses the light brand blue.
     This fails WUI-HF-4, CARD-49, CARD-54 and criterion 12.
     Stories (all 1280 light): `task-details-instructionscard--full-featured-session`, `--fork-mode`, `--context-low`/`-medium`/`-high`, `--save-saving`, `--task-feed-arena-mode`, `--unconfirmed`, `--confirmed`, `pages-taskdetails--model-dialog-agent-switch`. PNGs are in `baseline/states-instruction-card/` (for example `task-details-instructionscard--full-featured-session-1280-light-wc-macos.png`).
     Level: token or shared component. These components appear to use hard-coded `text-green-400`/`text-yellow-400`/`text-cyan-400`-style classes, or dark-only tokens.
     Fix: route through `--status-success|warning|active` and `--brand-primary`. Add light text tones: success about #15803d, warning #a16207, brand #1d6fe0 (`--brand-hover`). Make Go the shared filled primary: `bg-[--brand-primary] text-[--text-inverse]`.

2. [major] The indicator group is absent at 1280 with both sidebars open (CARD-10 anti-pattern). The model, spend and context are missing. As a result, `multi-model-spend` shows no cost popup and no chip at all.
   At 1600/1920 the group is not centred: it starts right after the view switch, and at 1920 the halts chip sits within about 8 px of Attach (CARD-9, CARD-14).
   Stories: `pages-taskdetails--advanced-launch-open`, `--model-dialog`, `--multi-model-spend` 1280 dark/light, and `--cost-popup-open` 1920 dark.
   Level: shared component (the InstructionsCard container queries).
   Fix: lower the hide breakpoint to about 440 px card width. Drop the rate and verbosity first. Centre with a `grid-template-columns: auto 1fr auto` row and `justify-self:center`.

3. [major] The text area does not read as an input in light. Neither does the standalone card: no field boundary, no card boundary, white on white. In the page card, only a 1 px divider marks the field.
   This fails CARD-2, CARD-55, WUI-HF-5 and criterion 7.
   Stories: all `task-details-instructionscard--*` 1280 light, `--new-task-page` light, and the page stories in light.
   Level: shared component.
   Fix: give the standalone card `bg-[--surface-card]` plus a `border-[--border-interactive]` at about `#7f8a9c` (3.1:1). Give the flush card a `--surface-input` fill on the field area, or a 3:1 focus ring.

4. [major] The popups are not the shared surface, and they are not anchored to their chip.
   - The context popup (x 785–1135 at 1600) starts to the right of the pie it belongs to. It spills over the centre/right-sidebar border.
   - The cost popup (652–1002) is not edge-aligned to the spend chip.
   - Neither chip shows an "open" state (CARD-41).
   - The light popup edge is barely visible against white cards behind it.
     This fails CARD-16, criterion 8 and WUI-HF-5.
     Stories: `pages-taskdetails--context-popup` 1600 dark/light and 1920 dark, `--cost-popup-open` 1600 dark/light and 1920 dark.
     Level: shared component (`.popup-surface`, anchor util).
     Fix: anchor `bottom-start` to the chip's left edge with a 4 px gap. Use the `.popup-surface` border at `#5a6f9c` dark / `#7f8a9c` light, plus `--shadow-popup`. Give the open chip an `aria-expanded` style with a `--surface-hover` fill.

5. [major] The cost and context popups are entirely 11–12 px mono. Their sub-lines and section headings (`#465B84` on `#16213A`, about 2.4:1 in dark; `#7C7C7C` on white, about 4.1:1 in light) fail AA.
   "Show real cost" is a native blue checkbox. "Files in context: not available" is in error red for a neutral state. The context popup says "Model Opus 5.5" while the chip says "GPT 5.1 Codex".
   This fails CARD-17, CARD-18, WUI-HF-2/3/4 and the anti-pattern list.
   Stories: `--cost-popup-open` and `--context-popup` (all widths and themes).
   Level: token (`--text-muted`) and local.
   Fix: set `--text-muted` to #8190b6 in dark and #6b6b6b in light. Use the UI sans for labels, keep `tabular-nums` mono only for figures, and right-align them. Use the shared switch component. Show "not available" in `--text-secondary`.

6. [major] Model dialog:
   - Native radio buttons, and agent "tabs" that look like three separate buttons rather than a segmented control.
   - No backdrop: feed text runs right up to the dialog edge. The light dialog has no visible shadow.
   - The disabled "Switch model" (light) is white-ish on `#7FDAEC`, about 2:1, with no reason given.
   - The agent-switch warning is one terse line in yellow (about 2.9:1 on white). It lacks the "tool-history fidelity" wording, and the primary is "Switch agent…" rather than "Switch and restart".
   - Story/content mismatch: `--model-dialog-agent-switch` shows a same-agent model change, `--model-switch-fails` shows the agent-switch warning, and no refused-switch error is captured.
     This fails CARD-20, CARD-24 and WUI-HF-4.
     Stories: `pages-taskdetails--model-dialog`, `--model-dialog-agent-switch`, `--model-switch-fails` 1280 dark/light.
     Level: shared component (dialog, radio) and story fixtures.
     Fix: use the shared option-row radio and segmented control, the `.modal-backdrop` scrim, and a `--status-warning-text` token. Fix the story args.

7. [major] Go and Stop:
   - Disabled "⏎ Go" is about 10 px with a label about 2:1 in dark (`#465A83` on `#1C2845`).
   - Enabled Go is a green outline chip, not the filled brand primary.
   - "STOP" (uppercase) is wider than Go, so the pie and icons shift left by about 27 px.
   - Submitting replaces the label with "... ..." and widens the button to about 92 px, with no spinner.
     This fails CARD-23, CARD-24 and WUI-HF-2.
     Stories: `--session-idle`, `--session-processing`, `--submitting`, `--unconfirmed` 1280 dark/light.
     Level: shared component (primary button).
     Fix: fixed `min-w-[64px] h-7` and a 12–13 px label. Use the filled brand primary when enabled. For Stop, use a `--status-error` outline with the "Stop" label. Show a spinner in place of the glyph.

8. [major] The composer, placeholders, chips and view switch are 11 px JetBrains Mono everywhere. The CARD-46 "done" note is not reflected in these captures.
   - The dark placeholder `#465B84` on `#111A2E` is about 2.7:1.
   - The model chip reads as code (CARD-11).
   - The view switch says "RAW LLM", not "LLM" (CARD-5).
   - The verbosity control is squeezed into the GUI segment as a bars-and-caret glyph (CARD-8).
   - The new-task title is in a system sans while its subtitle is mono.
     This fails WUI-HF-2, WUI-HF-3 and WUI-HF-4.
     Stories: all.
     Level: token (`--text-muted`) and shared component.
     Fix: use `font-sans` with `--content-prose-size` (14 px) for the textarea and placeholder, 12 px sans for chips, and "LLM" as the label. Make verbosity its own 28 px menu button.

9. [minor] Icon buttons differ between themes. Attach, Record and Options have a faint border in dark (about 1.6:1) and no border or fill in light. The Options glyph is the text character `≡` at about 8 px (CARD-22 anti-pattern).
   This fails WUI-HF-8 and criterion 12.
   Stories: all page and component stories.
   Level: shared component (`barIconButtonClass`).
   Fix: use one transparent-at-rest style in both themes, with a `--surface-hover` fill on hover, and a Lucide `SlidersHorizontal` icon at 16 px.

10. [minor] The context pie shows its percentage as coloured text next to the pie. At 95 % the danger state is a full red ring, which looks just like the empty ring, so there is no shape cue (CARD-13, WUI-HF-6). The standalone card shows a bare "42%" while the page shows a chip without a figure: two designs.
    Stories: `--context-low`/`-medium`/`-high` dark/light.
    Level: shared component.
    Fix: put the figure in the tooltip only. Add a notch or outline at danger. Use one pie component.

11. [minor] The disabled state gives no reason. "This input is disabled." is dev placeholder copy, and the Agents selector still looks enabled (CARD-34).
    Stories: `--disabled` dark/light.
    Level: local.
    Fix: a muted note such as "Session ended — branch to continue", `cursor-not-allowed`, and `opacity-60` on the selector.

12. [minor] Draft save status:
    - "saved" renders nothing.
    - "draft", "saving" and "× error" are lowercase at about 9 px.
    - The error state has no Retry.
      This fails CARD-38 and WUI-HF-2.
      Stories: `--save-saved`, `--save-saving`, `--save-unsaved`, `--save-error` dark/light.
      Level: shared component (SaveStatus).
      Fix: 11 px sans with a glyph and the words "Draft", "Saving…", "Saved", and "Not saved · Retry" as a link button.

13. [minor] Validation errors are red chips with no icon, detached from any field. "Repository is required" points at a field that is not visible. There is a stray caret-like block inside "least one model" (CARD-37).
    Stories: `--with-validation-errors` dark/light.
    Level: local.
    Fix: inline `--status-error` text at 12 px with an AlertCircle icon next to the agents selector or repo picker.

14. [minor] Small targets:
    - The remove-draft `×` is an approximately 8 px red glyph with no hit box, and red for a neutral action.
    - The −/+/× controls in the agent chips are about 10 px glyphs packed closely together.
    - The Advanced Launch close `×` is about 8 px.
      This fails WUI-HF-7 and CARD-39.
      Stories: `--with-remove-button`, `--full-featured-task-feed`, `--task-feed-*`, `pages-taskdetails--advanced-launch-open`.
      Level: shared component.
      Fix: give each a 24×24 hit box in `--text-secondary`, with a hover fill.

15. [minor] The confirmation pills straddle the card's top edge, half outside the card. In light they are pale on pale (CARD-32).
    Also, the new-task-page story renders an inner container wider than its frame (two overlapping white rectangles).
    Stories: `--unconfirmed`, `--confirmed`, `--new-task-page` light.
    Level: local or story.
    Fix: move the status inline in the bottom row as a status-token text with a glyph. Constrain the story wrapper width.

**Pass/fail:**

- WUI-HF-2: fail (about 9–11 px save status, Go, popups and composer).
- WUI-HF-4: fail (muted text, placeholder, light status hues).
- WUI-HF-5: fail (light input and card boundary, popup edges, dark icon-button border about 1.6:1).
- WUI-HF-7: fail (×, −/+, dialog close).
- WUI-HF-8: fail (icon buttons differ between themes, the `≡` glyph).
- WUI-HF-9: not assessable (no focus state captured; CARD-40 untested).
- Criterion 7: fail (light input, the agent tabs in the model dialog, Go not reading as primary).
- Criterion 8: fail (unanchored popups, native controls, no dialog scrim).
- CARD-10: fail. CARD-9: fail. CARD-23/24: fail. CARD-46: fail in the captures.
- Window controls safe area: pass. The traffic lights sit in a clear 80 px slot before the sidebar toggle with no collision, and the slot reads as deliberate.

**Top 3 fixes:**

1. Make the light theme use its own tokens. Replace the hard-coded neon `text-green-400`, `text-yellow-400`, `text-cyan-400`, `border-yellow-*` and `#00B7DA` with `--status-*-text` and `--brand-primary`. Make Go the filled primary.
2. Show the indicator group at 1280 (hide breakpoint at about 440 px; drop verbosity and rate first) and centre it with a grid row. Anchor the popups to their chip using `.popup-surface` (border `#5a6f9c` dark / `#7f8a9c` light), plus an open-state chip.
3. Set the composer, chips and popup labels in the sans family (14 px prose, 12–13 px UI, mono only for figures). Raise `--text-muted` to #8190b6 dark and #6b6b6b light. Give the input a `--surface-input` fill or a 3:1 boundary in light.

**Cross-cutting notes:**

- Light-theme components using dark neon status hues (green, yellow, cyan) probably affect status chips, PROPOSED badges and the Question tags in the shell. The "Question" tag in the top banners is also yellow-on-pale in light.
- The `--text-muted` failure (about 2.4–2.7:1 in dark) is visible in popups, placeholders, the sidebar filter and the right-sidebar metadata.
- `.popup-surface` edges are near-invisible in light against white content, likely in every popup.
- Native radios and checkboxes are likely in other dialogs (Advanced Launch uses custom toggles, while the model dialog and cost popup use native controls).
- The mono form labels in Advanced Launch ("Sandbox Profile" and so on) repeat the mono-as-UI anti-pattern elsewhere.
- Dialogs without a scrim (the model dialog) differ from Advanced Launch, which has one: the modal backdrop is not shared.

<details><summary>Captures reviewed (66)</summary>

| Story                                                    | Width | Theme | SHA-256                                                            |
| -------------------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `pages-taskdetails--advanced-launch-open`                | 1280  | dark  | `a597a0a5eb1ede66d96aa05a8c04bd05ab8c7dbf721cc78e422216a13d6b39c9` |
| `pages-taskdetails--advanced-launch-open`                | 1280  | light | `2093460beb8b7774b0de29721b479b3fbd5fe9e619b54a826bf624e455c4a1eb` |
| `pages-taskdetails--context-popup`                       | 1600  | dark  | `48f90eecf51c76fa3724c2df87c41435d6d65071bb04344298354df1d29be13f` |
| `pages-taskdetails--context-popup`                       | 1600  | light | `af4f2d76f7461ffe867b74b00bdff9367b24916fd87e5e1a6e269571595ecfd3` |
| `pages-taskdetails--context-popup`                       | 1920  | dark  | `c97937c3beaf056aa7b4760252df6f351b3b0158dbc82c910391879d66a5eccc` |
| `pages-taskdetails--cost-popup-open`                     | 1600  | dark  | `4378446985ab245e5ad2513e128331a3eef65672522bccb375cd5a08329a14bd` |
| `pages-taskdetails--cost-popup-open`                     | 1600  | light | `a163b51df833876eeda353b4d50a906b27d41b1a735e0b1db528d3f10470a65c` |
| `pages-taskdetails--cost-popup-open`                     | 1920  | dark  | `db3b6175c3ff3a5e69ce53836644f27e8d03541ab9d18ce5315aa48888e18eae` |
| `pages-taskdetails--model-dialog`                        | 1280  | dark  | `ee3404ac6fd62859ea0cad7f8cdf0e7bd80f03852327e4924d5cacd6a46ceef9` |
| `pages-taskdetails--model-dialog`                        | 1280  | light | `7a9a60bb6c126381c2ce9d51ef8e7ab5e011e78983cb2117be741a522ae00b47` |
| `pages-taskdetails--model-dialog-agent-switch`           | 1280  | dark  | `a12aec7fc17ad8f5adca448515b2d0b0dbef86271bd0bd94ea7ead171ef462bb` |
| `pages-taskdetails--model-dialog-agent-switch`           | 1280  | light | `67477d131e63c6381b23c6ffb70f7d6c83ec733dc30a20232bb73064b8746c52` |
| `pages-taskdetails--model-switch-fails`                  | 1280  | dark  | `080054f323f194bc2a932a574c555fac0a9dfe6c6c3d74094da22014aa4ba0a5` |
| `pages-taskdetails--model-switch-fails`                  | 1280  | light | `99d30c277e8dc845cd34ea6e2ed837bf61cad9abeeaf19d11e78b558cb60aec8` |
| `pages-taskdetails--multi-model-spend`                   | 1280  | dark  | `37af558845e52dc36a0130b09e5229e1b397f888b00c819f2c40ef2cd1f55a2a` |
| `pages-taskdetails--multi-model-spend`                   | 1280  | light | `ae1d8a65ce1c0c527d3593e68a81e0ad30db3389428080632c001b776e59d374` |
| `task-details-instructionscard--confirmed`               | 1280  | dark  | `5a1f5d3addb888cebb46497aa18a4f5f64584888e247218295ac7e6101b26fb4` |
| `task-details-instructionscard--confirmed`               | 1280  | light | `2f1302b638c7b1e2af449ea88cae54c005a8a81194ab95a86a3ab700309c144b` |
| `task-details-instructionscard--context-high`            | 1280  | dark  | `34b35118968029d76f57b3321fe1f7f5c5dcd4ca723a9031d3d9814eb0cd154e` |
| `task-details-instructionscard--context-high`            | 1280  | light | `d29fcb80d5e6beeca707ad101d6097355ea9fd4b5ed25f55e03ce7528443e239` |
| `task-details-instructionscard--context-low`             | 1280  | dark  | `d5fe460af3450feaed08156e9ea51f013fd1d63f38a35de7854ca6d88c4138b6` |
| `task-details-instructionscard--context-low`             | 1280  | light | `4c779c49b09b12f5df92e3e765404c8cb349e6461d629b2ee02109f1edcf8909` |
| `task-details-instructionscard--context-medium`          | 1280  | dark  | `5baa6be9620786b103f47f61740b059413119b06b198851646e78d662d24d155` |
| `task-details-instructionscard--context-medium`          | 1280  | light | `8f1c324575387edb1db512d8325fd10f0a87d941441a5f3f2ba45dbf05778c4a` |
| `task-details-instructionscard--disabled`                | 1280  | dark  | `0e197c9365738619bcb30754e6974ce20c81498f4b5ec26cd56969aefe3a1971` |
| `task-details-instructionscard--disabled`                | 1280  | light | `139b8d28377d93eebed9067926bf8fe87928015682991089cb6a9a9c08e85767` |
| `task-details-instructionscard--fork-mode`               | 1280  | dark  | `5a1f6468d9e83b90a1f2e4d6304fcab0f456f7a0a7135c1d5ece3603f653b6aa` |
| `task-details-instructionscard--fork-mode`               | 1280  | light | `bd8060f8718a72c16e7eccdc76f3cf36fdcd3a0d6f43700eed6910c733473e00` |
| `task-details-instructionscard--full-featured-session`   | 1280  | dark  | `da5055117ded64452235590be3459c85ca3dfdb4bad0467a3fc1f3240c53e2d2` |
| `task-details-instructionscard--full-featured-session`   | 1280  | light | `bce12167180eb7d89b4cf9ebc6402541ce70013af7c52e32d172659217341a29` |
| `task-details-instructionscard--full-featured-task-feed` | 1280  | dark  | `1cfc4961f25ba4d89cdc00e800f49724f39f1e9d3ba916f598ff3d4fd8fd025e` |
| `task-details-instructionscard--full-featured-task-feed` | 1280  | light | `5f3d7f9e3a7d2ff491639b0ba52cf9227c67d38a9b98542683bdfbed49c2e503` |
| `task-details-instructionscard--long-text`               | 1280  | dark  | `20b8823fa117948bfe775405df261a0ad47ac9aa36497e72ea1b35b919a9d6a1` |
| `task-details-instructionscard--long-text`               | 1280  | light | `d24bf5b4b7708679c099a3e0b548ac7e7615f034b13b7a1e6671d8af0909cf59` |
| `task-details-instructionscard--new-task-page`           | 1280  | dark  | `59152dc3aceeb1344d6902f31f5359c428287eba83b31f74b620de1a5d99a089` |
| `task-details-instructionscard--new-task-page`           | 1280  | light | `e3cc57efe32158f0d8d819bf11667b6b2eaaec8cd470e0eff3719f047e41c471` |
| `task-details-instructionscard--save-error`              | 1280  | dark  | `18017a5fe28e3e1930a2a9c166bb3a95586e09b4fbceeb0c167c5026ddf7059b` |
| `task-details-instructionscard--save-error`              | 1280  | light | `aba3dbdfea85d6f736ef1a55c2d2fedbf81b4533b9c9ac09475cdc072acf1983` |
| `task-details-instructionscard--save-saved`              | 1280  | dark  | `0819bbd1dfd1ef02ac14437fb5cd3304502f1581223cfcdcb1a4844bc9e3f4c5` |
| `task-details-instructionscard--save-saved`              | 1280  | light | `76a5cb88e81094082cc01f09d12409e949bb22887ab2b4e5323cbec6dc6c3ea8` |
| `task-details-instructionscard--save-saving`             | 1280  | dark  | `41e0234dbcf1f289d5051fe7e168bec4a260a2f6150e364a5939f59a0eb7a5b6` |
| `task-details-instructionscard--save-saving`             | 1280  | light | `68d806d48dd42eb38a71a291abf51a6b6c1859bf3bc33acec91c33028ef6ac84` |
| `task-details-instructionscard--save-unsaved`            | 1280  | dark  | `f94e1010d552a7d29fc874756eb8c8de3751fbd5318b92209f07b2579df9b0d3` |
| `task-details-instructionscard--save-unsaved`            | 1280  | light | `1a7a5ce4fd49b2452c54558c513715b584474aefb7748d36a5147669c533f6c5` |
| `task-details-instructionscard--session-idle`            | 1280  | dark  | `17db67742ff63f57c8049d649173d1d529eca682d0e9175738d6e724927ffd0e` |
| `task-details-instructionscard--session-idle`            | 1280  | light | `0322ef793abd93c52e4f8805d47b19b02b78091bf6f8414c4d5d1c3f6d71b0ca` |
| `task-details-instructionscard--session-processing`      | 1280  | dark  | `72c7d680336583ddd14042fd54e4c4f41e9985b4533efd02d1091373524719ca` |
| `task-details-instructionscard--session-processing`      | 1280  | light | `1df50238dee8827bdd0e11b201ece4dd3de2f2f44fc35b41c988a8c3d6e7b5e0` |
| `task-details-instructionscard--session-with-text`       | 1280  | dark  | `6e698680513fba3998ba11fcb52263dd09b0baf8283b217168bc7015fe6ec13b` |
| `task-details-instructionscard--session-with-text`       | 1280  | light | `92d8bc7a791c52c15859fc5dfccc9d669a567149f354704f9a0c12abbc5efba2` |
| `task-details-instructionscard--submitting`              | 1280  | dark  | `bc08b9cf0c28f4c397c44999c54c54e6305e5cc3e837724f63fa55852b9d1e80` |
| `task-details-instructionscard--submitting`              | 1280  | light | `58fcc4b0bb86b10ef919d15ffbb85740c25318f72e813c222adb5aa63e770559` |
| `task-details-instructionscard--task-feed-arena-mode`    | 1280  | dark  | `49aecdb64deb6ec8b40a10f31ea7e0d5243cae1d1433fd32a3c2472010f9409d` |
| `task-details-instructionscard--task-feed-arena-mode`    | 1280  | light | `e86881aa236d5ef904662706ef2c908b299bfb16dfdf5dc423d789d90efb4a35` |
| `task-details-instructionscard--task-feed-empty`         | 1280  | dark  | `7152e736eb84050cf8c83b37de6a326bbe8378d798f33df50b425c2b0ecbe79b` |
| `task-details-instructionscard--task-feed-empty`         | 1280  | light | `5dcf5ebbcfbdce6062ab2fd5ddf7ef649ee1e079a317efc7c8cbf39cd6beb2aa` |
| `task-details-instructionscard--task-feed-multi-model`   | 1280  | dark  | `56866a5be7090cb10b4cc60fd3a06ed1c6d456614bb6228a57013862c867c072` |
| `task-details-instructionscard--task-feed-multi-model`   | 1280  | light | `3f30072bc42e8571377a865695a754e2a04fed2305bbf3802c1cf68ea6200eac` |
| `task-details-instructionscard--task-feed-ready`         | 1280  | dark  | `4f65bd4fa504a9c7da1ae273022aaee329ec43a22752798d0b7057981c8e738a` |
| `task-details-instructionscard--task-feed-ready`         | 1280  | light | `86cd18195f6c717ae1417fdde0e2b0d73d4a878cb03a2af701f0af159704e2c6` |
| `task-details-instructionscard--unconfirmed`             | 1280  | dark  | `e92af3e2e37a905f89bf9e7e1849cacae04d1b37293ce22051c5ad76b4e670e4` |
| `task-details-instructionscard--unconfirmed`             | 1280  | light | `061d0641adedf234b4a20b7397499b74929c6e515bd2c1a99b7dc1bea9e3ee5a` |
| `task-details-instructionscard--with-remove-button`      | 1280  | dark  | `c6d1ca263c5373845afa3c508939f181187edc3082e00c33614456daa15f4c6e` |
| `task-details-instructionscard--with-remove-button`      | 1280  | light | `a86d7bba41f98788e578df1406ba7965f11c148a62dc7ad456d19282a539c9f6` |
| `task-details-instructionscard--with-validation-errors`  | 1280  | dark  | `7aed3999d9fbe41b34e8c41c34d3883123fd3fcc0e669d89ed5f0d7030496f7d` |
| `task-details-instructionscard--with-validation-errors`  | 1280  | light | `b4a8c3a2b9f5cb03d1a0ec9c3a07b1091e67d15f67f70ecfffa8089d97c7687b` |

</details>

## `feed`

Briefs: activity-feed.md activity-feed-gui.md. **Excluded from fixes in this campaign** (being changed elsewhere; findings routed to the operator).

**Group rating:** 4/10

### feed

**Rating:** 4/10. The prose and code are readable, but the feed is far from the brief. Every message repeats a model-name header. The same row kind looks different depending on verbosity and on whether it is the page or the component story. Failures are not shown as failures. Muted text fails AA in both themes, and two light-theme surfaces are unreadable.

Capture artifacts (noted once, not scored): light-theme component stories render on a dark Storybook canvas (the dark band right of x≈896), and Manrope does not load (fallback sans). Component stories are captured scrolled to the bottom of the feed.

**Findings** (most severe first; severity = blocker | major | minor):

1. [blocker] Light DELETED file card: a muddy pink-grey fill (#c7b4b5) under salmon text (#ffa2a2). "This file has been deleted" and the `project.toml` / "Deleted" box measure about 1.0–1.3:1, so they are effectively invisible (WUI-HF-4, FEED-70/71, FEED-80). Dark renders the same card correctly as a dark-red tint. Stories: `components-taskdetails-activityfeed--feed-coverage-detailed` 1280 light (`.../feed/components-taskdetails-activityfeed--feed-coverage-detailed-1280-light-wc-macos.png`), `--feed-coverage-everything` 1280 light (`...feed-coverage-everything-1280-light-wc-macos.png`). Level: local (DeletedCard), probably a dark-only `bg-red-900/20`-style class blended over white. Fix: use `--status-error` at ≤ 8 % tint for the fill and a red-700-class `--status-error-text` token for the text in light. Merge the warning banner and the file box into one row: `🗑️ DELETED · project.toml` plus a strikethrough already says it three times.
2. [blocker] Model-name header row on every agent message (FEED-10 hard gate, §8 anti-pattern). Each message has a separate ~24 px "F Fable 5.1" / "G GPT 5.1 Codex" line, even inside runs of consecutive messages from the same author (codex default: four headers in a row). On the page stories, command rows get a "Sonnet 4.5" header that the component stories label "RAN". Sonnet 4.5 is the composer's model and appears nowhere in the recording, so the attribution looks wrong. Stories: `components-taskdetails-activityfeed--codex-default` 1280 dark/light (`...codex-default-1280-dark-wc-macos.png`), `pages-taskdetails--recorded-feed-runs-gui` 1600 light (`.../feed/pages-taskdetails--recorded-feed-runs-gui-1600-light-wc-macos.png`), `pages-taskdetails--recorded-claude-code-gui` 1600 dark/900 dark. Level: shared component (ActivityRows / ActivityCard header). Fix: drop the header row. Put the model mark in the first line's gutter (FEED-60), show the name only on an author change, and never fall back to the composer's selected model for tool rows.
3. [major] One command has two row grammars, chosen by verbosity (§8). The same `printf … Doc-tests …` command is a compact `● Bash(…)` row with a tree connector at Default and Summary, but a boxed `▸ RAN` card with `$` prompt, line-numbered output box, Inspect button and byte count at Detailed and Everything. Both appear together in the Default story. Stories: `--claude-code-default` vs `--claude-code-detailed` 1280 dark (`...claude-code-default-1280-dark-wc-macos.png`, `...claude-code-detailed-1280-dark-wc-macos.png`). Level: shared component. Fix: one command row everywhere. Verbosity should change only the number of clamped output lines, not the row kind.
4. [major] Failures are not visible. `sh -c '… exit 1'` and `test -f CHANGELOG.md …` (exit 1) render with the same cyan `▸ RAN` label and neutral output as successful runs; "Exit code 1" is just output line 1. The "Worked 3s" turn summary shows failure only with a red dot (colour-only, WUI-HF-6), and the "1 failed" text in it stays muted. Stories: `--feed-runs-default` 1280 dark/light (`...feed-runs-default-1280-dark-wc-macos.png`), `--feed-coverage-default` 1280, `--feed-coverage-summary`/`--feed-runs-summary` 1280. Level: shared component (RanCard, turn summary). Fix: a failed run gets an error glyph (✕) plus an "exit 1" chip in `--status-error`, with a red rail in place of cyan on the label. Make "N failed" in the summary error-coloured and add an icon.
5. [major] Muted text fails AA in both themes (FEED-70 hard gate, WUI-HF-4). Measured on the feed background: dark `--text-muted` #475c85 on #05070d is 3.0:1 (technical `·` rows, summary metadata "read 2 files · …", "62 B • 2 lines", "+17 lines (show all)", list numbers 2.9:1, output line numbers 2.8:1). Dark "· N hidden ·" #3a4b6c is 2.3:1. Light #7c7c7c on white is 4.17:1, and the light "· N hidden ·" #969696 is 2.96:1. Stories: every component story, e.g. `--claude-code-everything` 1280 dark (`...claude-code-everything-1280-dark-wc-macos.png`), `--claude-code-detailed` 1280 light. Level: token. Fix: dark `--text-muted` → #8190b6, light → #6b6b6b, and drop the extra `/80` and `/50` opacity on the hidden marker.
6. [major] Light-theme accent labels as text: `▸ RAN` #00d3f3 on white is 1.81:1, `✏️ EDITED` #05df72 is 1.78:1, and the light sticky "Question" chip text on its yellow fill is about 1.2:1. The light cyan bullet dots are also faint. Stories: `--feed-runs-default` 1280 light (`...feed-runs-default-1280-light-wc-macos.png`), `--claude-code-default` 1280 light, `pages-taskdetails--streaming-feed` 1600 light (`.../feed/pages-taskdetails--streaming-feed-1600-light-wc-macos.png`). Level: token (the dark-theme accent hues reused unchanged in light). Fix: define light text tones (cyan-700 #0e7490, green-700 #15803d, amber-800 for the chip text) as `--accent-*-text` tokens, and drop the emoji label icons (§8).
7. [major] Vertical economy is far over budget (FEED-58/59/62). A 1-line command run takes ~136 px (budget ≤ 56): label row, prompt row, bordered output box with line numbers, then a separate Inspect + size row. Agent messages with a header are ~67–90 px. At 1280 the Detailed story shows only ~6 runs per viewport. Everything floods the view with 20 px rows of `session_activity_observation · session.activity.ledger-line`, an unbounded list of dev-only plumbing. Stories: `--feed-runs-detailed` 1280 dark (`...feed-runs-detailed-1280-dark-wc-macos.png`), `--feed-runs-everything` 1280 light. Level: shared component. Fix: make the command one header line with `$ cmd` inline and status and size on the right, and clamp output without a box border or line numbers. Show Inspect on hover/focus only, and collapse repeated technical events into one "· 26 ledger events ·" row.
8. [major] Boxes inside boxes and boundaries below 3:1. The output box border #151c2c on #05070d (1.18:1) sits inside a tinted card band that sits inside alternating row tints, while the Inspect button reads as a filled chip in dark but as an outlined button (6.8:1 border) in light. The disclosure chevron `▸` on group rows ("Searched 2 times", "Ran 4 commands", "Worked 7s") is a ~5 px glyph pinned to the far right at x≈880, ~600 px from its label, so the row does not read as expandable (criterion 7, FEED-75). Stories: `--feed-coverage-default` 1280 dark/light (`...feed-coverage-default-1280-dark-wc-macos.png`), `--claude-code-summary` 1280. Level: shared component. Fix: remove the output-box border (use `--surface-inset` fill only), and put a 12–14 px chevron before the group label in a 24 px hit area. Give Inspect the same shared icon-button state set in both themes.
9. [major] Window-controls safe area: in every component story the traffic lights sit on top of feed content. They cover the "F Fable 5.1" name, the "You" avatar, "Files created:", output line numbers and the orange file icon (`--claude-code-detailed` 1280 light: lights over `tests/test_utils.rs`). The page stories are clean, because the top bar reserves the area. Stories: all 32 component captures, e.g. `--feed-coverage-default` 1280 dark (`...feed-coverage-default-1280-dark-wc-macos.png`), `--codex-detailed` 1280 light. Level: capture harness or story decorator. Fix: give full-bleed component stories a 52 px top inset (WUI-SH-9) or exclude them from the window-controls overlay.
10. [minor] Prose measure and wrapping: user messages run ~120 characters per line (`--claude-code-summary`, 884 px column), over FEED-63's 75 ch. Agent messages keep the recording's hard newlines, which gives ragged breaks and a one-word orphan line ("…targeted unit tests / now."). Stories: `--claude-code-default` 1280 dark/light, `--codex-default` 1280, `pages-taskdetails--recorded-claude-code-gui` 1600 dark. Level: shared component (message markdown renderer). Fix: `max-width: 70ch` on prose blocks, and render single newlines as soft breaks (no `white-space: pre-line` or `breaks: true`).
11. [minor] Heredoc and long commands lose their structure. `cat <<'EOF' …` is flattened into one line in the `Bash(…)` header and in the RAN prompt, with junk highlighting (`...`, `;` and `0` coloured). The output box also shows empty numbered trailing lines (codex: lines 2 and 7 blank). Stories: `--codex-detailed` 1280 dark (`...codex-detailed-1280-dark-wc-macos.png`), `--codex-default` 1280 light. Level: local (command formatter). Fix: keep the newlines and show the first line plus "+N lines" for heredocs, and trim the trailing empty output line.
12. [minor] Thinking rows in the streaming story: each is a "✳ Thinking" header plus a 2-line JetBrains Mono body (~64 px; budget ≤ 28 for a stub). Thoughts are prose, not code, so they should not be mono (WUI-HF-3). Stories: `pages-taskdetails--streaming-feed` 1600 dark/light (`.../feed/pages-taskdetails--streaming-feed-1600-dark-wc-macos.png`). The capture shows no Jump-to-latest control, so the "scroll up, wait" play may not have run. Level: shared component (ThoughtCard). Fix: a one-line stub in the sans face at `--text-secondary` that expands on click.
13. [minor] Clipping at 900: the output line "test result: ok. 5 passed; 0 failed; 0 igno" is cut off at the box edge with no ellipsis or horizontal scroll affordance (FEED-65). Story: `pages-taskdetails--recorded-claude-code-gui` 900 dark (`.../feed/pages-taskdetails--recorded-claude-code-gui-900-dark-wc-macos.png`). Level: local. Fix: wrap output lines (`white-space: pre-wrap; overflow-wrap: anywhere`) in narrow columns, or show a visible horizontal scroll.
14. [minor] Polish. There is a faint stray rectangle (~255×250 px) over the summary list in `--codex-summary` 1280 dark (`...codex-summary-1280-dark-wc-macos.png`, x≈510–765, y≈255–505). Byte counts read "1 lines". Light and dark captures of the same Detailed story land at different scroll offsets (up to 82 px in `--codex-detailed`), which suggests theme-dependent row heights (FEED-82); this needs the probe to confirm. The `self` avatar is orange, the same hue as `--status-active` (FEED-3). "unsupported call: interrupt_agent" rows are dev-only labels. Level: local / token. Fix: find the ghost element, pluralise the count, and move `self` to a non-status hue token `--author-self`.

**Pass/fail:** WUI-HF-2 fail (line-number gutter and hidden markers about 10 px; tech rows 11 px pass). WUI-HF-4 fail (dark muted 3.0:1, hidden marker 2.3:1, light muted 4.17:1, light RAN/EDITED 1.8:1, light deleted card about 1:1). WUI-HF-5 fail (output-box border 1.18:1; dark Inspect button has no visible boundary). WUI-HF-7 fail (group-row chevron about 5 px with no visible hit area; "show all" text links about 14 px tall). WUI-HF-8 partial (Inspect styled differently per theme; no other icon buttons in the feed to compare). WUI-HF-9 not assessable (no focus captures). Criterion 7 fail (expandable rows, "show all" links and failure state are not recognizable). Criterion 8 n/a (no feed popups captured). FEED-10 fail, FEED-1 partial, FEED-23 fail, FEED-58/59 fail, FEED-63 fail, FEED-66 marginal, FEED-70 fail, FEED-65 fail at 900. Window-controls safe area: pass on page stories, fail on every component story (content under the lights).

**Top 3 fixes:**

1. Replace the per-message model header with a first-line gutter mark, and use one command-row grammar for all verbosities: a single header line `$ cmd` with status glyph and size on the right, clamped borderless output, and Inspect on hover/focus. This one change in `ActivityRows.tsx` and the card family addresses FEED-10, FEED-23 and most of FEED-58.
2. Token pass: dark `--text-muted` #8190b6, light #6b6b6b, no opacity on muted. Add light text tones for accent and status labels (`--accent-cyan-text` #0e7490, `--status-success-text` #15803d, `--status-error-text` #b91c1c, `--status-warning-text` #a16207). Rebuild DeletedCard and the Question chip on `--status-*` tints.
3. Make failure explicit: an error glyph plus "exit N" chip on failed runs, and "N failed" in `--status-error-text` with an icon in the turn summary. Move the group disclosure chevron next to the label with a 24 px hit area.

**Cross-cutting notes:**

- Dark `--text-muted` #475c85 at 3.0:1 on the page and light #7c7c7c at 4.17:1 affect every surface that shows metadata.
- Light theme reuses the dark-theme bright accents (#00d3f3 cyan, #05df72 green, yellow chip) as text. The same failure shows on the right sidebar's "PROPOSED" chips and the top-bar task title (cyan on white).
- Right sidebar, light 1600: the changed-files summary bar and the diff body render dark-theme fills, and the diff body is unreadable (dark green with dark-on-dark tokens); see `pages-taskdetails--recorded-claude-code-gui` 1600 light.
- Composer placeholder "Enter your instructions..." is mono and very low contrast, and the input has no visible boundary (instruction-card / criterion 7).
- Component stories need a safe-area inset or should be excluded from the traffic-light overlay in the capture tool.

<details><summary>Captures reviewed (38)</summary>

| Story                                                           | Width | Theme | SHA-256                                                            |
| --------------------------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `components-taskdetails-activityfeed--claude-code-default`      | 1280  | dark  | `9b8a0f57ac123469e946103a617c66610304c2a279face9e5df48944b7c10d57` |
| `components-taskdetails-activityfeed--claude-code-default`      | 1280  | light | `88d38b288d91a19f67a1fd6884fbe2ba16166736ddc68d8927716df2efe52ce1` |
| `components-taskdetails-activityfeed--claude-code-detailed`     | 1280  | dark  | `fba1b73b79b5fec852bf382eb27bbc4a1a6354b204cb50e15bfe2f58c30f2958` |
| `components-taskdetails-activityfeed--claude-code-detailed`     | 1280  | light | `7f8f32cca523de05e96f90865472a90190083356595aaf380de35f719bc98e40` |
| `components-taskdetails-activityfeed--claude-code-everything`   | 1280  | dark  | `4349a50be9555bfac5ab987efbecd37aae67cec8a6435978f449f92742e07e6c` |
| `components-taskdetails-activityfeed--claude-code-everything`   | 1280  | light | `dc8a363c7407bfdc45e774a0b8ebfed5ea6ffb6c7a44806642554bc921ecc48a` |
| `components-taskdetails-activityfeed--claude-code-summary`      | 1280  | dark  | `ebf3183dfb2f8bc5276ac07cb42b7593e9b3a25e1af862c8c1cf31bae1fd2a85` |
| `components-taskdetails-activityfeed--claude-code-summary`      | 1280  | light | `7ac62b28511385e56080f485e3b86a25830e6e38aa32150792c455fdf80114bb` |
| `components-taskdetails-activityfeed--codex-default`            | 1280  | dark  | `a5590e3c2075e0819560ca4d219671af449a754777d0a7ae64dee33abe066e49` |
| `components-taskdetails-activityfeed--codex-default`            | 1280  | light | `ff7240db35e7673b809a9c75d41c8ed39701fbb200665093e01be29dcba5db3e` |
| `components-taskdetails-activityfeed--codex-detailed`           | 1280  | dark  | `a3d939e05a18da671ef1c4ffb77ddeb289f9716f308d7383c4658e79b7f3f2cc` |
| `components-taskdetails-activityfeed--codex-detailed`           | 1280  | light | `35c5251979b412e0af1462b0aba6e603795f768e8de8052b31e1077a0a0ccc3f` |
| `components-taskdetails-activityfeed--codex-everything`         | 1280  | dark  | `5aeb248c21265feb5b388b3afab8c9b472e473960a31dff7f6ab45c229c1f88e` |
| `components-taskdetails-activityfeed--codex-everything`         | 1280  | light | `85f4bd0a76a08ff81cdef8374122c86314103678729175828138561ea875c018` |
| `components-taskdetails-activityfeed--codex-summary`            | 1280  | dark  | `eec8f59454bcbf2e3ed654438cebcb5aa33c64f7b3e9526b4caca34116129c1d` |
| `components-taskdetails-activityfeed--codex-summary`            | 1280  | light | `c75070ab8b37b4828616b71a858bf418956db2c115ae9334a3db440a0697fb90` |
| `components-taskdetails-activityfeed--feed-coverage-default`    | 1280  | dark  | `bc39196fbc44c61716bc2c9356899c95c80f53eddf8711486cd6a0d5a4a5c3c9` |
| `components-taskdetails-activityfeed--feed-coverage-default`    | 1280  | light | `0b97f230fd92de3c978351d1ead82e366fce2d955bc4e9d365b842c370e45df4` |
| `components-taskdetails-activityfeed--feed-coverage-detailed`   | 1280  | dark  | `51d8f47908c0d38f1f2ddb0cbf28bfcf61234aa6ca8146ba0a5f8d35c6cd0109` |
| `components-taskdetails-activityfeed--feed-coverage-detailed`   | 1280  | light | `2d08ec55efe8a25cf7c8aeba3d91292bf456c944480c3fb857531b672f7a2423` |
| `components-taskdetails-activityfeed--feed-coverage-everything` | 1280  | dark  | `c887c3f14bcefde74b6c70d82d4fcb7e15f282b5931b62002e0b88909d746173` |
| `components-taskdetails-activityfeed--feed-coverage-everything` | 1280  | light | `78333777a183fc141901e3b4258568a439e7bd434c919221f902f4fd4368f013` |
| `components-taskdetails-activityfeed--feed-coverage-summary`    | 1280  | dark  | `1a579697f52de98d40e1aaf71a0eb9770cd8f5c70c31966d013e44ed84bf6a0c` |
| `components-taskdetails-activityfeed--feed-coverage-summary`    | 1280  | light | `4a30aca66a65d3ffd08fad3af629398f468f32deee7fd20e53a5576c267ca53f` |
| `components-taskdetails-activityfeed--feed-runs-default`        | 1280  | dark  | `408e3787c3718b647c7dcaf84c063a33cf79c9bd32006f71bcb1cfb5a2941a85` |
| `components-taskdetails-activityfeed--feed-runs-default`        | 1280  | light | `40179897aeaca59196e25448f5dcb59c2639058ada9cacf716b0166bf3316e3a` |
| `components-taskdetails-activityfeed--feed-runs-detailed`       | 1280  | dark  | `b751acda5046fce3fa1593419394b97b06a611f52fa0ff766ab46207a8bf8ae8` |
| `components-taskdetails-activityfeed--feed-runs-detailed`       | 1280  | light | `388f6b9c32ea128f40e8de65eb51566eee0b1fb5d806a4e0e60f2fcfa7d1cdef` |
| `components-taskdetails-activityfeed--feed-runs-everything`     | 1280  | dark  | `899b078b735d4f7cb788ef8c95990b1d2df25b78b607b8363c949dcc15cf7b88` |
| `components-taskdetails-activityfeed--feed-runs-everything`     | 1280  | light | `59371ec9126004cf335489e98ef50709bd423b7799ed4fba04664b6d395d02e7` |
| `components-taskdetails-activityfeed--feed-runs-summary`        | 1280  | dark  | `f97b5b1135154e468cc0fde5cd8cfc8912699bc21cda896d84733ef6df55614b` |
| `components-taskdetails-activityfeed--feed-runs-summary`        | 1280  | light | `e1ef2f27ffdad6c956d215c2c3ab665ff8bdf4ecc08896e33084cbe7f079e887` |
| `pages-taskdetails--recorded-claude-code-gui`                   | 1600  | dark  | `fe2eb251a170295e0002a28b65c888329b245a5f6a9d8775dade3fcc7ba42c9a` |
| `pages-taskdetails--recorded-claude-code-gui`                   | 1600  | light | `0e9459de066b22bc1a033c9678fbdc13d903ab965f5bd377f6d1269e2a139262` |
| `pages-taskdetails--recorded-claude-code-gui`                   | 900   | dark  | `04c9f1a379c343b3607cdc348af6789916578c0c421921a2d23494d80575378e` |
| `pages-taskdetails--recorded-feed-runs-gui`                     | 1600  | light | `921fa3f81d340e2efe55dd57d042602f530f2d87d808d59127f4a82dd5b1ff11` |
| `pages-taskdetails--streaming-feed`                             | 1600  | dark  | `a0c6e09785d0e21b8c4d5272ad1948444dd61a85b84c91594156677de92e2b13` |
| `pages-taskdetails--streaming-feed`                             | 1600  | light | `2187b00043fd34632844022abe40055b30d46af58efa44fa9be7ae92a2eea13f` |

</details>

## `states-feed`

Briefs: activity-feed-gui.md. **Excluded from fixes in this campaign** (being changed elsewhere; findings routed to the operator).

**Group rating:** 5/10

### states-feed (activity feed row kinds, sampled)

**Rating:** 5/10. The dark-theme feed reads well and the cards share a clear "KIND · summary" grammar. The light theme looks like the dark theme with translucent tints left over: accent labels, active states and the deleted state fail contrast. Failure states are also not consistent from one card to the next.

Capture artifacts (noted once, not counted): light-theme component stories render on the dark Storybook canvas, and Manrope does not load, so all UI text uses a fallback sans. The light harness-activity stories (`orch-session-created`, `orch-specs-searched`, `parallel-sub-agents`) show a mid-grey card with dark text. That is probably the same canvas artifact (the card has a translucent surface and no white wrapper), but the card surface should be opaque either way.

**Findings** (most severe first):

1. [major] Light-theme kind labels and accent text fail WUI-HF-2. The light theme uses the bright dark-theme accents on near-white: "RAN" in cyan (about 1.8:1), "EDITED" and "COMPLETED" in green (about 2.2:1), "PLAN" in yellow (about 1.6:1), "THOUGHT" in light violet, and "Agent is asking for input" plus the "Pending" chip in cyan. Stories: `rancard--long-output` 1280 light (`…/task-details-cards-rancard--long-output-1280-light-wc-macos.png`), `editedcard--with-diff-preview` light, `plancard--in-progress` light, `taskcompletedcard--with-bullet-points` light, `feedbackrequestcard--with-context` light, `feed-runs-detailed` light. Level: token (semantic accent-text colours per theme). Fix: give light-theme `--accent-*-fg` tokens a darker shade (about the 700 step: cyan-700, green-700, amber-700, violet-700) for text, and keep the bright values for dots and bars only.
2. [major] The light-theme active and selected fill is a muddy grey-blue. The active plan item and the feedback question box use an opaque-looking #cbd3d9 slab (a dark-theme rgba tint over white). It reads as disabled, not current, and the "Active" chip on it is cyan on teal at about 1.5:1. Stories: `plancard--in-progress` light (`…/task-details-cards-plancard--in-progress-1280-light-wc-macos.png`), `plancard--long-items` light, `feedbackrequestcard--with-context` light. Level: token (`--surface-selected` / accent-tint in light). Fix: a light tint (accent at 8–10% on white, e.g. #ecfeff) plus a 1px accent-600 border or 2px left bar, with an accent-700 chip label.
3. [major] The deleted card in light theme is illegible, and the "Forked" chip collides with the kind label. The banner "8 files have been deleted" is pink on dusty pink (about 1.5:1), and the file rows are pink on #d8cccc. On dimmed cards the "Forked" chip sits over the first letters of "DELETED", "PLAN" and "COMPLETED". Stories: `deletedcard--many-files` light (`…/task-details-cards-deletedcard--many-files-1280-light-wc-macos.png`), `deletedcard--dimmed` light, `plancard--dimmed` dark, `taskcompletedcard--dimmed-with-content` light. Level: token (danger-tint surface in light) plus shared component (card header / ForkedBadge). Fix: danger surface #fef2f2 with a red-700 fg; put the Forked chip inline after the kind label (flex gap 6px) instead of absolutely positioning it over the label. Also drop one of the three "deleted" signals (the header, banner and row all say it).
4. [major] Failed commands are not marked consistently. `pipeline-failure` (dark) has a red line bar, but `rancard--failure` (light, `cargo test` with FAILED in the output) and the `sh -c … exit 1` row in `feed-runs-detailed` look exactly like successes. In the feed the only failure cue is the summary's "1 failed". Stories: `rancard--failure` 1280 light (`…/task-details-cards-rancard--failure-1280-light-wc-macos.png`), `feed-runs-detailed` light, `rancard--pipeline-failure` dark. Level: shared component (RanCard). Fix: show non-zero exit in the card header ("RAN · exit 1" as a danger chip), plus a danger-coloured left rule on the output block, for every failure.
5. [major] Harness meta text is nearly invisible in dark. Next to "Harbor", "task created", "milestone updated" and similar are about 10px dark slate on #0b0f1a (about 1.6:1). Stories: `harnessactivitycards--orch-milestone-updated` 1280 dark (`…/task-details-cards-harnessactivitycards--orch-milestone-updated-1280-dark-wc-macos.png`), `combined-timeline` dark. Level: token (the faint-text role is used below its floor). Fix: use `--text-muted` (≥4.5:1) at the 11–12px meta size; the faint tier is for decoration only.
6. [minor] The kind labels use emoji icons (✏️ 📋 📖 💬 🤖 📡 ✅ 🗑️). They clash with the line-icon set used everywhere else (Inspect, Copy, chevrons and the thought icon are lucide), render differently per OS, and look unprofessional for the target style. Stories: every card story, e.g. `editedcard--various-file-types` dark, `harnessactivitycards--combined-timeline` dark. Level: shared component (card header). Fix: replace them with 12px lucide glyphs in the label colour (pencil, list-checks, book-open, message-circle, bot, git-fork, check-circle, trash-2).
7. [minor] Delegation and sub-agent cards say the same thing three times, and the delegation header ends in a dangling "·". For example, "SUB-AGENT · Sub-Agent: Status: completed" is followed by a body line "Status: completed", and "DELEGATION ·" is followed by "Delegation step: …" and then the same text again as the title. Stories: `harnessactivitycards--combined-timeline` dark, `delegation-step` dark, `sub-agent-completed` dark. Level: local. Fix: one header line ("SUB-AGENT · sess-auth-001 · 42 events · completed") and one body line. Drop the trailing separator when the summary is empty.
8. [minor] Expansion and hidden-event affordances are too faint to read as controls (FEED §3.1). "· 6 hidden ·" is about 11px light grey at about 2.5:1 with no hover or button shape. The Worked-row expand chevron "▸" is about 5px, far right. Stories: `codex-detailed` light (`…/components-taskdetails-activityfeed--codex-detailed-1280-light-wc-macos.png`), `feed-coverage-summary` light, `feed-runs-detailed` light. Level: shared component (HiddenEventsDivider / summary row). Fix: render "6 hidden" as a ghost pill (muted text ≥4.5:1, 1px border, ≥24px tall, hover fill). Use a 12–14px chevron next to the summary text with the whole row as the hit target.
9. [minor] The streaming page breaks the read flow. In `pages-taskdetails--streaming-feed` dark, a sticky summary block is clipped mid-line ("tests/test_validat…") over seven uncoalesced "Thinking" rows, each with a mono step body. Spec §3.4 asks for consecutive same-kind work rows to coalesce. Also, the "Show hidden events here (10)" menu in `row-menu-open` has no visible edge against the feed (no border or shadow). Stories: `pages-taskdetails--streaming-feed` 1280 dark (`…/pages-taskdetails--streaming-feed-1280-dark-wc-macos.png`), `pages-taskdetails--row-menu-open` dark. Level: shared component (feed coalescing) plus token (popup border). Fix: coalesce consecutive thoughts into one "Thinking ×7" row, give the sticky region a hard edge and fade, and give menus `--border-popup` (≥3:1) plus `--shadow-popup`.
10. [minor] Text and marker details. List bullets are 3px cyan dots that sit about 3px below the text's x-height, in every Markdown list. Assistant prose in the feed wraps at about 40ch ("…verify they / all pass.") even though the column is 880px, which is under the 45ch floor (WUI-HF-4) and looks like an accidental break. The meta reads "1 lines". Code blocks clip horizontally with no scroll cue (`thoughtcard--mixed-content` "Promis…"). Level: shared component (Markdown renderer). Fix: use `list-style` disc with `::marker` in the accent colour, align `max-width` of prose to 65–72ch, pluralise "line(s)", and add a right-edge fade on overflowing code.

**Pass/fail:**

- WUI-HF-2: **fail** (light accent labels, light deleted card, dark harness meta).
- WUI-HF-4: **marginal** (prose wraps at about 40ch in the feed).
- WUI-HF-5: **fail** (5px expand chevron, 11px meta at faint contrast, avatar initials at about 7px).
- WUI-HF-7: **fail** (hidden-events divider and Worked-row chevron are not recognisable as controls).
- WUI-HF-8: **fail** (light Active chip, textarea with fill-only edge in `feedbackrequestcard--pending-free-text` dark).
- WUI-HF-9: **marginal** ("Inspect" ≈ 22px tall).
- Criterion 7 (state consistency): **fail** (failure state differs between RanCard variants).
- Criterion 8 (theme parity): **fail** (the light theme inherits dark-theme tints).
- Window controls safe area: n/a for isolated cards. In the component feed stories the traffic lights overlap the first row (the "You" avatar and "Test file created" text). The page stories are fine: the top bar starts after the lights, with no odd gap.

**Top 3 fixes:**

1. Per-theme accent foreground tokens (the 700 step in light) for all kind labels, chips and accent text.
2. A light-theme selected/active/danger tint scale (a light tint plus an accent border) to replace the inherited dark rgba tints.
3. One shared failure treatment for run cards (exit-code chip plus a danger rule), and the Forked chip moved inline.

**Cross-cutting notes:**

- Light theme: the accent text tokens look shared with dark. Every surface that uses cyan, green or yellow text on white will fail AA.
- The light `--surface-selected` and accent-tint values look like dark-theme rgba over white, giving a grey-blue slab. Check the sidebar, list selection and tabs.
- The faint/meta text token (about 1.6:1 in dark) is probably used in right-sidebar meta too.
- The popup/menu edge token: the row menu has no visible border against the surface. This is likely shared with other popovers.
- Emoji used as icons in the card headers. Check other surfaces for mixed emoji and lucide icons.

<details><summary>Captures reviewed (49)</summary>

| Story                                                             | Width | Theme | SHA-256                                                            |
| ----------------------------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `components-taskdetails-activityfeed--claude-code-default`        | 1280  | dark  | `9b8a0f57ac123469e946103a617c66610304c2a279face9e5df48944b7c10d57` |
| `components-taskdetails-activityfeed--codex-detailed`             | 1280  | light | `35c5251979b412e0af1462b0aba6e603795f768e8de8052b31e1077a0a0ccc3f` |
| `components-taskdetails-activityfeed--feed-coverage-everything`   | 1280  | dark  | `c887c3f14bcefde74b6c70d82d4fcb7e15f282b5931b62002e0b88909d746173` |
| `components-taskdetails-activityfeed--feed-coverage-summary`      | 1280  | light | `4a30aca66a65d3ffd08fad3af629398f468f32deee7fd20e53a5576c267ca53f` |
| `components-taskdetails-activityfeed--feed-runs-detailed`         | 1280  | light | `388f6b9c32ea128f40e8de65eb51566eee0b1fb5d806a4e0e60f2fcfa7d1cdef` |
| `pages-taskdetails--row-menu-open`                                | 1280  | dark  | `c9ce1d4e389efc318485c56e49fb385964115f1ff555fc6956810e56658dfd0e` |
| `pages-taskdetails--streaming-feed`                               | 1280  | dark  | `ac97b64392042d8619d8b0cd68f0e5356d37398831e4936f91219c4c9e36199e` |
| `task-details-cards-deletedcard--dimmed`                          | 1280  | light | `9393274d8523590090036bfd2cee1b322ead30075dfef25326b89a0f4bbba266` |
| `task-details-cards-deletedcard--many-files`                      | 1280  | light | `146b3389596b27f2df55c7a28e93da0b580c51b6a9c7536d45a10903acc5b5bb` |
| `task-details-cards-deletedcard--root-file`                       | 1280  | dark  | `563d05849328c928f53b83c4866747d0bd2ed1531d2f5f9356b8701d7daed664` |
| `task-details-cards-editedcard--deletions-only`                   | 1280  | dark  | `ba324c1fe88019469ffce7470bc0d89a5e38821c90856bc638bca4723c39023a` |
| `task-details-cards-editedcard--empty`                            | 1280  | light | `bc5dbc8b3f2867b57611be080044a0d291a711f081182e0a9eb69d1302d1e95b` |
| `task-details-cards-editedcard--various-file-types`               | 1280  | dark  | `7140841295ae400a70e410cf054c78aeff05e0422a424d1fcf1039f7e4a0ef76` |
| `task-details-cards-editedcard--with-diff-preview`                | 1280  | light | `54326155e0209fc66d0895b81a583687af08a191ed2cdc966babf835537fbc2a` |
| `task-details-cards-feedbackrequestcard--pending-free-text`       | 1280  | dark  | `72bc191e996c994becc9db845fc7cc2af368aeeb0a3d86a164b1186edb6793b0` |
| `task-details-cards-feedbackrequestcard--with-context`            | 1280  | light | `0668c02318bcbd586e02c3de28d81d8a2fbc83d952c6f17e6a80a41b1d76fa5d` |
| `task-details-cards-harnessactivitycards--combined-timeline`      | 1280  | dark  | `4d824cd69021f7ae1dcdde6847459ab143233ee5b5b89104a9c2d5f6a0a803be` |
| `task-details-cards-harnessactivitycards--delegation-step`        | 1280  | dark  | `27cba9a90db699fae380f953e2b923bf9987da81cfdb0e47416d7ca09e073d6a` |
| `task-details-cards-harnessactivitycards--orch-milestone-updated` | 1280  | dark  | `096bf497eacbad4f0141c7d0584ebabbb39ba45330654b25f245249b4acdbd44` |
| `task-details-cards-harnessactivitycards--orch-session-created`   | 1280  | light | `d80fc231a1b89bea4d5f451a246d3f114d30c892ac59684f72f798dfea5a55b3` |
| `task-details-cards-harnessactivitycards--orch-specs-searched`    | 1280  | light | `68e6bcebfd4a3450f911c4774ec9969212ea07ae8acd17807110a76f0d2d36e6` |
| `task-details-cards-harnessactivitycards--parallel-sub-agents`    | 1280  | light | `be7cd01f89572bec244a430c476ff741399ffbc9d631918306aff81528e1385a` |
| `task-details-cards-harnessactivitycards--sub-agent-completed`    | 1280  | dark  | `e40ff9b03a9ce5fc5c40bcc27c1d6b43769f1c2a3d95d24a1bc90a54a577bce6` |
| `task-details-cards-llmrequestcard--auxiliary-inline`             | 1280  | dark  | `eef3cc569f814031e07cdc089f87d06a32d17617813004f03bf95f4b9f9e3914` |
| `task-details-cards-llmrequestcard--long-response-summary`        | 1280  | light | `137bda2a7ab98493e8962d7d41ac902f497f635f036be0a757cd86f9debd38da` |
| `task-details-cards-llmrequestcard--short-model-names`            | 1280  | dark  | `3c6f68d7d24921c98e3dd3c8624b65566663489d7b6e6767f07145a40ff1eec2` |
| `task-details-cards-plancard--dimmed`                             | 1280  | dark  | `574b709cde83c38d9131f12ef88323a50fa01f41c9fa2758c3039454f7c73f41` |
| `task-details-cards-plancard--in-progress`                        | 1280  | light | `312a02193a72f87d843dfaadd2e15974e7c363c31646392ec30cac3d86d84c65` |
| `task-details-cards-plancard--long-items`                         | 1280  | light | `4bd1032e1a7d1f537ef21c1e4f9e58dfcb9befb5af2b33c34c8bc55ee4af59b3` |
| `task-details-cards-plancard--with-high-priority`                 | 1280  | dark  | `8c8035dd07c6a6a73e7a163cfe4bc65025b90c3454cce00f67da3131b58d748c` |
| `task-details-cards-rancard--failure`                             | 1280  | light | `eda14c1f820335dc3efe59a0b390a2d495b592cf9a8a3ae4892c9974ccae82a0` |
| `task-details-cards-rancard--long-output`                         | 1280  | light | `18cc7998f70f6161647d8b2246024b15efa6ff6d9615a988c1d94717fe58b16a` |
| `task-details-cards-rancard--no-output`                           | 1280  | dark  | `195825de9002b3d92e82addb8287ebceb8e6eb8b1c55fd2730a03cb010be9cc1` |
| `task-details-cards-rancard--pipeline-failure`                    | 1280  | dark  | `e3e9e6a096cad7e5f1b9a79c242af6b1ed67c480ae44f8f8f382d4bb025f7ee6` |
| `task-details-cards-readcard--empty`                              | 1280  | dark  | `6e9dbc2790c85eaae7a0695cae33dd4a3dfcf9b02b9b2cadd16911e8c704040a` |
| `task-details-cards-readcard--from-line-range`                    | 1280  | dark  | `1445957882498a8c7a96f9e5b1af3426e1ffcd23b6a457bac4d63f17abc04591` |
| `task-details-cards-readcard--various-file-types`                 | 1280  | light | `0b61490a7f37447038dd007b11819b06f88888c7190c7870ff8c5e57c3f6d453` |
| `task-details-cards-taskcompletedcard--dimmed-with-content`       | 1280  | light | `272003b931ba88eb9387f65c6a999d18720289539361d0ea0a4fbcb9d9847bb5` |
| `task-details-cards-taskcompletedcard--error-fix`                 | 1280  | dark  | `970b9ef944cf1fc29f1ce19959a722cd4514b1a6206515a9b3161c79eb7d64f9` |
| `task-details-cards-taskcompletedcard--mixed-content`             | 1280  | dark  | `c34b4335e61d61261be74d74e695d6c7c6c11aaa5c7c4c8c089240efb8b95902` |
| `task-details-cards-taskcompletedcard--with-bullet-points`        | 1280  | light | `e5190df1799ff57d7bed7c365e25b7cd1b3b525f3547cbf6a09dfd5c5523e01f` |
| `task-details-cards-taskcompletedcard--with-code-block`           | 1280  | light | `ad875c9ec979a86683f95e78f329273250f50b5930123a6ddc69f4659fbf4609` |
| `task-details-cards-thoughtcard--empty`                           | 1280  | light | `d9f6c277b1d34827fc82dfee8f04c877eeb31a999a3a58d04358f2bac4596202` |
| `task-details-cards-thoughtcard--mixed-content`                   | 1280  | dark  | `3cf03e2e906555af4907a4026d9a1bc084434119ea1cada54d1cfbf22d000f2d` |
| `task-details-cards-thoughtcard--with-code-block`                 | 1280  | light | `60da129c495e9de6aed4b1a172f8f1b2dc147beb4123084dc215282044814ee2` |
| `task-details-cards-usercard--collaborative-text`                 | 1280  | dark  | `715d8d62893a007e735846697bf80bda191782ec4012604c130f7ee8b5c41d34` |
| `task-details-cards-usercard--collaborative-unconfirmed`          | 1280  | dark  | `ba0131acce4f564f28c7b47fae260f89ca234f803c9091dd20f5ba9c6618e1be` |
| `task-details-cards-usercard--short-message`                      | 1280  | light | `2196ae16d8a0dc4a26dbb9140ecad6a8315ac82da795134bf08993a0005b6002` |
| `task-details-cards-usercard--with-edit-to-branch`                | 1280  | light | `b5e10fa7ab6ae4833c9f603af1fc417a06fd57f760efaf8a0501b92719423bd1` |

</details>

## `center-views`

Briefs: center-views.md.

**Group rating:** 5/10

### center-views (TUI, LLM view, desktop session viewer)

**Rating:** 5/10. The LLM view has the right structure: lane gutter, dense mono figures, a selected row with a left accent, and a Turn tab that now has content. But its muted text, chips, tabs and header buttons are too faint or too small to read as controls. The TUI is a hard-coded black slab in both themes that clips its grid. The desktop viewer is still the old neon component.

**Findings** (most severe first):

1. [blocker] LLM muted text below AA (WUI-HF-4, VIEW-24, VIEW-51). In dark, the `#`, `time`, `Δ` and `cost` columns, the column headers, the footer totals, the filter placeholder, the "Select an exchange." line and the role labels (USER / DEVELOPER / RESPONSE) all use `--text-muted` #475c85 on #111a2e or #0e1628, which measures 2.6:1. In light the same roles use #7c7c7c on white, 4.17:1. The footer is also 11 px mono, but VIEW-24 asks for ≥ 12 px. Stories: `components-llmtraffic-rawllmview--wide-1100` 1280 dark/light (`baseline/center-views/components-llmtraffic-rawllmview--wide-1100-1280-dark-wc-macos.png`), `--narrow-550` 1280 dark, `pages-taskdetails--recorded-codex-raw-llm` 1920 dark. Level: token. Fix: dark `--text-muted` → #8190b6, light → #6b6b6b, as in the brief's table. Footer: `text-[12px]` with `--text-secondary`.
2. [blocker] TUI background is hard-coded and the light theme has no decision (VIEW-4, VIEW-53, VIEW-58; hard gate). The pane is #0b0f14 in both themes. In dark that is a visible neutral-black step against the blue-navy #111a2e column (1.11:1, but a clear hue seam at the column edges). In light it is an unframed black slab between #f1f1f1 and white panels. Stories: `pages-taskdetails--recorded-claude-code-tui` 1600 light (`…/pages-taskdetails--recorded-claude-code-tui-1600-light-wc-macos.png`), `--recorded-codex-tui` 1600 light, `--terminal-view` 1600 light. Level: local (`TerminalPanel.tsx`) plus token. Fix: set the xterm theme from `--surface-inset` per theme. For light, either ship a light ANSI palette or frame the dark panel with a 1 px `--border-default` and an 8 px radius as a documented inset.
3. [major] TUI grid clipped at the right edge with no scroll affordance or size note (VIEW-1, VIEW-3, VIEW-48). Examples: "`--resume 45710900-3`" is cut mid-token at the column border, the rules run edge to edge, and at 900 every line is cut ("I'll inte"). There is no right padding, no horizontal scrollbar and no "Session is N×M" note. Stories: `pages-taskdetails--recorded-claude-code-tui` 1600 dark, `--recorded-feed-coverage-tui` 1600 dark, `pages-taskdetails--terminal-view` 900 dark (`…/pages-taskdetails--terminal-view-900-dark-wc-macos.png`). Level: local (`lib/terminal-layout.ts`). Fix: scroll on both axes with `.scrollbars-autohide` when the grid is wider than the pane, add the corner note, and keep 8 px inner padding on all sides.
4. [major] TUI read-only and ended states have no words (VIEW-8, VIEW-6; hard gate). The recorded sessions show only "[end of recording]" inside the grid, with no strip. The live Watch-only session (`--terminal-view`) shows no "Watching only" strip; its only cue is plain "Watch only" text at the right of the bottom row. A block cursor still shows after `/exit` on recordings. The cursor is also visible in `--terminal-view` light and 900 but not in 1600 dark, which suggests it is still blinking (TSIZE-REQ8). Stories: `pages-taskdetails--recorded-codex-tui` 1600 dark/light, `pages-taskdetails--terminal-view` 1600 dark vs light. Level: local. Fix: add one ≤ 28 px strip at the top of the pane in neutral or warning tokens with the reason in words. Set `cursorBlink:false`, and hide the cursor when the session is read-only.
5. [major] LLM quick chips and header actions are not recognizable as controls (criterion 7, VIEW-21, VIEW-25, WUI-HF-7). Off-state `!error` / `kind:other` are bare mono text with no fill or border. `Copy ▾` is bare text. Maximize `⤢` and `◀ ▶` are about 10–12 px glyphs with no visible box, well under 24 px. The detail header has no GUI or TUI buttons. The `!error` chip also stays off while the filter holds `!error,partial` (`--errors-only`). Stories: `components-llmtraffic-rawllmview--codex-narrow-550` 1280 dark (`…/components-llmtraffic-rawllmview--codex-narrow-550-1280-dark-wc-macos.png`), `--errors-only` 1280 dark/light. Level: shared component (chip, `barIconButtonClass`). Fix: use the shared chip with a 1 px `--border-interactive` at rest and a brand tint when on. Give the header actions h-6 min-w-6 icon/text buttons, and add GUI and TUI.
6. [major] LLM filter box misaligned with the sidebars' filter boxes (VIEW-47, criterion 10). It sits at y≈61–97 while the left and right filter boxes sit at y≈105–140. In dark, its fill against the toolbar is 1.08:1 with no outline, so it barely reads as an input. In light its border #dcdcdc is 1.37:1. Stories: `pages-taskdetails--recorded-claude-code-raw-llm` 1600 dark/light, `--recorded-feed-coverage-raw-llm` 1600 light. Level: shared component (filter box) plus local layout. Fix: reuse the sidebars' filter-box component (`--surface-input` plus a `--border-interactive` outline of at least #5a6f9c dark / #7f8a9c light), and align the toolbar row with the sidebar header and filter rows.
7. [major] LLM type sizes below the floor (VIEW-49, WUI-HF-2; hard gate). Column headers are about 10 px. The `main` / `sub 1` thread chips are 10 px. Role labels (USER, DEVELOPER, ADDED SINCE) are 10 px uppercase in muted colour. Tree coordinates in the desktop viewer are 10 px. Stories: `components-llmtraffic-rawllmview--error-and-partial-rows` 1280 dark, `--provider-cache-anthropic` 1280 dark, `task-details-desktopsessionviewer--with-accessibility-tree` 1280 dark. Level: local plus shared chip. Fix: headers `text-[11px]` with `--text-secondary`, chips 11 px / 500, role labels 11 px / 600 with +0.04em tracking.
8. [major] Lane rails and the list/detail splitter fail 3:1 (VIEW-20, VIEW-51, WUI-HF-5). The rails are #0a5f78 on #111a2e (2.41:1) in dark and #8edeec on white (1.52:1) in light. The splitter is a 3 px strip with no grip: #0c1220 in dark, #dcdcdc in light. Stories: `components-llmtraffic-rawllmview--error-and-partial-rows` 1280 light (`…/components-llmtraffic-rawllmview--error-and-partial-rows-1280-light-wc-macos.png`), `--narrow-550` 1280 light. Level: token (thread colour set). Fix: draw rails in the thread's solid colour at ≥ 3:1 (light: cyan-600 #0891b2, magenta #c026d3). Give the splitter a 6 px hit area and a centred 24×3 px grip in `--border-interactive` on hover.
9. [major] Row states collide, and badges are bare glyphs (VIEW-23, WUI-HF-6). When an error or partial row is selected, its tint replaces the selected fill, so the 2 px left accent is the only cue (#6 in `--error-and-partial-rows`, #15 in `--errors-only`). Partial rows are marked only by a yellow `200` with no glyph. The retried `↻` and cache-miss `○` badges are lone 10 px glyphs with no label or column, sitting at the panel's right edge. Stories: `components-llmtraffic-rawllmview--error-and-partial-rows` 1280 dark/light, `--provider-cache-open-ai` 1280 dark. Level: local (`TrafficTable.tsx`). Fix: layer the selected fill over the status tint (or add an inset ring), add ⚠ / ◐ glyphs for error and partial, and render badges as 11 px labelled chips (`retried`, `cache miss`).
10. [major] Desktop session viewer is still on the old neon styling and its states fail contrast (VIEW-40–43, VIEW-53). The screenshot placeholder title is #00fff7 neon. In light, "Active" (#00d492) is 1.94:1, "Paused" yellow is about 1.9:1, and the cyan "Visual Studio Code" / role names (`window`, `button`) are 1.6–1.8:1. In dark, "No accessibility tree available" is 2.26:1, and the tree coordinates are about 1.4:1 dark and 1.8:1 light. In dark, the card is #05070d while the inner panels are a different blue, #1a2542. The completed state shows no end time. In dark the completed screenshot does not render at all: the area collapses to an empty band with a stray rule, while light renders it. Bounding boxes are 1 px teal at about 2.8:1. Stories: `task-details-desktopsessionviewer--{active-session,completed,no-screenshot,with-accessibility-tree}` 1280 dark/light (`…/task-details-desktopsessionviewer--completed-1280-dark-wc-macos.png`). Level: local (`DesktopSessionViewer.tsx`). Fix: use `--surface-section` / `--surface-inset` and `--status-*` text tones (darker 700 tones in light), use `--text-secondary` for the empty copy and coordinates, and draw a 2 px `--brand-primary` box with a 1 px halo.
11. [minor] Turn tab prose has no measure and shows raw markdown (VIEW-28, WUI-HF-1). At 1920 the developer messages run about 130 ch per line, and `## Skills` / `### Skill roots` appear as literal text. In the 550 story, the assistant line "Created tests/test_utils.rs…" wraps at about half width while the neighbouring blocks wrap at full width. Stories: `pages-taskdetails--recorded-codex-raw-llm` 1920 dark, `components-llmtraffic-rawllmview--live-session` 1280 dark. Level: local (`ChatBlocks.tsx`). Fix: `max-width: var(--card-split)` on prose blocks and one consistent wrap rule. Rendering markdown is optional, but if blocks stay raw, show them in mono.
12. [minor] VIEW-27 is still unmet on part of the reference set. `components-llmtraffic-rawllmview--wide-1100` #15, `--errors-only` and `--provider-cache-anthropic` show "The response has no content blocks." Level: fixture. Fix: use a fixture with an assistant response.
13. [minor] Tabs are under 28 px and Show diff wraps (VIEW-26). The Turn…Diff tabs are about 20 px high. Only the active one has a fill pill; the rest are plain text with no hover or underline. "Show diff" in the cache banner wraps onto two lines as a link at 492 and 550 px. Stories: `components-llmtraffic-rawllmview--narrow-550` 1280 dark/light, `pages-taskdetails--recorded-codex-raw-llm` 900 dark. Level: shared component (tabs). Fix: use the right sidebar's tab component at h-7, and make Show diff a `whitespace-nowrap` text button.
14. [minor] States are bare (VIEW-33). "Nothing captured" says only "The stand-in services have no traffic recording." It gives no reason or config chip, yet still shows column headers, a "0 of 0" footer and an empty detail pane. The load error is plain white text followed by a bare "Retry" link, with no error tone or icon and no button. Stories: `components-llmtraffic-rawllmview--nothing-captured`, `--load-error` 1280 dark/light. Level: local. Fix: an empty-state block with the reason, a copyable config chip and no list/detail chrome. Errors use `--status-error` with an icon and a bordered Retry button.
15. [minor] At 900 the toolbar wraps and the list loses most columns (criterion 11). `kind:other` and `⋮` wrap to a second line, which costs about 36 px. The placeholder is truncated ("prompt:>"). The list shows only up to Δ. The detail meta line and the footer are cut with "…". With 6 rows (`--recorded-feed-coverage-raw-llm` 1600), the list keeps a fixed height and leaves an empty band of about 160 px. Stories: `pages-taskdetails--recorded-codex-raw-llm` 900 dark, `--recorded-feed-coverage-raw-llm` 1600 dark. Level: local. Fix: move the chips into the `⋮` menu below about 420 px, and size the list to its content up to the splitter limit.

**Pass/fail:**

- WUI-HF-2: fail (10 px headers, chips, role labels and tree coordinates).
- WUI-HF-4: fail (dark muted 2.6:1; light status and cyan text 1.6–1.9:1 in the desktop viewer).
- WUI-HF-5: fail (filter box 1.08 / 1.37:1, rails, splitter).
- WUI-HF-7: fail (◀ ▶, maximize and Copy are about 12–16 px; tabs about 20 px).
- WUI-HF-8: fail (detail header actions use mixed bare text and glyphs).
- WUI-HF-9: not verifiable from stills. There is no focus cue on the terminal pane (VIEW-7) and no focused-row style is captured.
- Criterion 7: fail (off chips, Copy, splitter and inactive tabs don't read as controls).
- Criterion 8: n/a (no popup captured; the `⋮` menu story is missing).
- VIEW-1 / VIEW-3: fail (grid clipped without scrolling).
- VIEW-2: pass (13 px mono, crisp).
- VIEW-4: fail.
- VIEW-5: pass on the samples (ANSI cyan 5.5:1, grey 5.3:1).
- VIEW-8: fail.
- VIEW-21: partial (no native controls, but the filter box doesn't match the sidebars and the chips are unstyled).
- VIEW-27: partial.
- VIEW-49: fail.
- Window controls safe area: pass on page stories (the traffic lights sit in the top bar's reserved slot, and the sidebar toggle at x≈94 is clear).

**Top 3 fixes:**

1. Raise `--text-muted` (dark #8190b6, light #6b6b6b). Move LLM headers, chips and role labels to 11 px and the footer to 12 px with `--text-secondary`. One token change plus about four class edits clears most of the WUI-HF-2/4 failures across the LLM view and the desktop viewer.
2. Theme the terminal from tokens: background `--surface-inset` per theme, a light ANSI palette or a framed inset in light, `cursorBlink:false`, and a hidden cursor when read-only. Add 8 px padding, two-axis scroll and the size note. Add the ≤ 28 px read-only / ended strip.
3. Rebuild the LLM toolbar and detail header from shared parts: the sidebars' filter-box component, aligned at y≈105; shared chips with a `--border-interactive` rest outline and a brand-tint on state; `barIconButtonClass` h-6 buttons for ◀ ▶ / GUI / TUI / Copy / maximize; and the right sidebar's h-7 tab component.

**Cross-cutting notes:**

- Dark `--text-muted` #475c85 (2.6:1) is the main contrast failure here and certainly elsewhere (sidebars, status bar, footers).
- Light-theme cyan and green text tones (#22d3ee, #00d492, yellow #eab308-ish) are used as text at under 2:1. A darker `--status-*` text-tone set is needed app-wide.
- Chips have no rest boundary (`!error`, `kind:other`), which likely applies to every quick-filter chip.
- The right sidebar's diff viewer in light renders a dark slab: a black "1 file changed" bar and dark green added lines with invisible syntax tokens. Seen in `pages-taskdetails--recorded-*-raw-llm` / `-tui` 1600 light. This belongs to the `sidebars` group but is very visible here.
- Thread/lane colours need one categorical token set at ≥ 3:1 in light; the light rails are pastel.
- Capture artifacts (not design findings):
  - In the `components-llmtraffic-rawllmview--*` stories the traffic lights are drawn at the story's top-left over the filter placeholder ("Filter:" is covered).
  - The light captures of those component stories show a dark #020611 band below y≈812 (the story body background).
  - The `task-details-desktopsessionviewer--*` captures render no traffic lights at all.
  - The `--completed` 1280 dark screenshot failing to load may be a capture flake; recheck before fixing.

<details><summary>Captures reviewed (49)</summary>

| Story                                                        | Width | Theme | SHA-256                                                            |
| ------------------------------------------------------------ | ----- | ----- | ------------------------------------------------------------------ |
| `components-llmtraffic-rawllmview--codex-narrow-550`         | 1280  | dark  | `426aa0e1166961d542c1a438ea213c6bfcbde42ff6251130d711238ff032d999` |
| `components-llmtraffic-rawllmview--codex-narrow-550`         | 1280  | light | `ffabc5a8b0dc9e7116b97589db57bedfd486ec593b7af16dd87e1722752ccfb0` |
| `components-llmtraffic-rawllmview--empty-after-filter`       | 1280  | dark  | `3445297546b6f1544d2a7ed12a55737d67697b4c84c56442e42426879299087e` |
| `components-llmtraffic-rawllmview--empty-after-filter`       | 1280  | light | `e121ae0a66607b495d906484b1e2c92773357a82459ea33254724db59a3069dd` |
| `components-llmtraffic-rawllmview--error-and-partial-rows`   | 1280  | dark  | `7350369b9de87d5bf5ee3c5b449f96dceac4344ce34860e447b02288751ccc7c` |
| `components-llmtraffic-rawllmview--error-and-partial-rows`   | 1280  | light | `eb18d099d311b7c9e6b6c635187945bcf4a5ee02def8a1d6db0678ab04951ef2` |
| `components-llmtraffic-rawllmview--errors-only`              | 1280  | dark  | `844dc62df930181885b74649e4b509ac44bd88e8c59a7ecc799635e80ec11bec` |
| `components-llmtraffic-rawllmview--errors-only`              | 1280  | light | `18fdf7c7ed7a25bf361ae5c90688a99865cab28c13ee6a2bb7ff1b1a3c4b881f` |
| `components-llmtraffic-rawllmview--large-body-500-kb`        | 1280  | dark  | `1bfea37003f6a758b49c7e0dfb38e319db76737c3e837ec28d9c3f425db57560` |
| `components-llmtraffic-rawllmview--large-body-500-kb`        | 1280  | light | `549b2bc40ee13acb59a6812e6e6881901d440275215747ab18a65c5d60be2cf0` |
| `components-llmtraffic-rawllmview--live-session`             | 1280  | dark  | `3bf3e84ba7040da6b8ed15591941ddba9f27809e529c1aeb6f80da36b9a3e962` |
| `components-llmtraffic-rawllmview--live-session`             | 1280  | light | `2bffadbe27606dfd7411e91adfb00dc11ac4e02bf8de159ba3f3fcdb1d4c4bff` |
| `components-llmtraffic-rawllmview--load-error`               | 1280  | dark  | `1d742588f06aa5f83d989d95c2fd6256520c4b341be3a8dba15315d119fa8c4f` |
| `components-llmtraffic-rawllmview--load-error`               | 1280  | light | `702fb4a0ef83c1e30e8b52a5fbfa4279e153b58a66e4583908ae2c23295ca6fb` |
| `components-llmtraffic-rawllmview--narrow-550`               | 1280  | dark  | `92f462eed0eef506272f9137e29564629e7124829e2cdd82aee6aaf593bfcc97` |
| `components-llmtraffic-rawllmview--narrow-550`               | 1280  | light | `907f1bf7fe652ffcf1c2e16576c9908e8518e3fe865f81181a2f9c1b6ed1489b` |
| `components-llmtraffic-rawllmview--nothing-captured`         | 1280  | dark  | `fe8c022860dcfb68ea4fa8ffde32650ecdc0341a494987158a9801c0d9160af4` |
| `components-llmtraffic-rawllmview--nothing-captured`         | 1280  | light | `66be6cd135d238853cc8fef73999dbccfe08f74733e009ba2c1b8e228b774b59` |
| `components-llmtraffic-rawllmview--provider-cache-anthropic` | 1280  | dark  | `7c0532b58d4453763dd9caef9c010a5d56aebdf613bd2d47743c81251f5fbe30` |
| `components-llmtraffic-rawllmview--provider-cache-anthropic` | 1280  | light | `b7d019fcd9b546290b78520589d012295ae9d140cd206788ad7f502bab2e7dea` |
| `components-llmtraffic-rawllmview--provider-cache-open-ai`   | 1280  | dark  | `c3e5ea7c1e1a91e5cbfde004254b7cf9afa154dbd7022e18d842a9e26b15167b` |
| `components-llmtraffic-rawllmview--provider-cache-open-ai`   | 1280  | light | `7a1efc7112332c409ab031ca1fcbecb0d53b696187b49ad5652032ad2bd75786` |
| `components-llmtraffic-rawllmview--wide-1100`                | 1280  | dark  | `e915e570123bb6034bf63dec4ffdab6af8d344815c80c9c35d822b096911937b` |
| `components-llmtraffic-rawllmview--wide-1100`                | 1280  | light | `e3e1d474daf435f04ba8919f17fef8310e6b99fb40b457bd23c5dd63ac791487` |
| `pages-taskdetails--recorded-claude-code-raw-llm`            | 1600  | dark  | `ba59101500f009924f6f077b1643fbd2bcd7c0933ced614b2a04a3db48ea3a92` |
| `pages-taskdetails--recorded-claude-code-raw-llm`            | 1600  | light | `b6c84f6c757e7fca163e25ff5e2c80b2295378eda10996f3762c880b7ca07620` |
| `pages-taskdetails--recorded-claude-code-tui`                | 1600  | dark  | `bb8d73dfe68bfcbef952344afabfe4563e7adb63b8327e2420a884314e5e085d` |
| `pages-taskdetails--recorded-claude-code-tui`                | 1600  | light | `1bfd0a93559043654b497dd5407c6406429a62047eab1f9572f19d9f5454e4b9` |
| `pages-taskdetails--recorded-codex-raw-llm`                  | 1920  | dark  | `adb077626894db430eb209c3860a589a778f2474eea5d522f2b941b033c5bbf4` |
| `pages-taskdetails--recorded-codex-raw-llm`                  | 1920  | light | `e8bcfa6f19617c501e52adc57fc798dd5827bbd953173e3284cf7bcb206926b8` |
| `pages-taskdetails--recorded-codex-raw-llm`                  | 900   | dark  | `5aeb0cb8992a3598817c6963ec175b87f5cf198c855a5bdba97a14935613dc34` |
| `pages-taskdetails--recorded-codex-tui`                      | 1600  | dark  | `4408a0badfc03b05d69a7ddc7c6d15b611908cad4c58ac71923a00d266963a45` |
| `pages-taskdetails--recorded-codex-tui`                      | 1600  | light | `5cc9b8d4be30b56aadb9f3398610a79340e5199bc50ddc256299064d2154a564` |
| `pages-taskdetails--recorded-feed-coverage-raw-llm`          | 1600  | dark  | `ef26303ba50cd58173eb49ee91b5439c1d4a31aaee6cc148e149f8c67578cb52` |
| `pages-taskdetails--recorded-feed-coverage-raw-llm`          | 1600  | light | `4377018934bf2c39c63a108fcebe1a8c09c11c96c070c4e21ade4d08f48f7621` |
| `pages-taskdetails--recorded-feed-coverage-tui`              | 1600  | dark  | `731866e40e54590a4dad1164bcf1f0e74b4ba8b36890fca49e1661ebc4b4643b` |
| `pages-taskdetails--recorded-feed-coverage-tui`              | 1600  | light | `3a22fb76a0728b4320cf290bee057310fab2708cf1069c4173f05719b2839213` |
| `pages-taskdetails--terminal-view`                           | 1600  | dark  | `e561f69e601532f89abeb2c051e54f4be8e0d87360c0209d8036738edcd4f84e` |
| `pages-taskdetails--terminal-view`                           | 1600  | light | `e4d8cfe375dbaaa747610e3b8666512c27c8b2fe3c5ad6dd8196ecb630c65ec0` |
| `pages-taskdetails--terminal-view`                           | 1920  | dark  | `f3664d14ecb1a7bde9b82ccd781b4da091926f47729fed04de9517414bedd477` |
| `pages-taskdetails--terminal-view`                           | 900   | dark  | `78b0673e78f510e003d8eb4c02e7349e7998a672cea6563f1fb2e8626d559942` |
| `task-details-desktopsessionviewer--active-session`          | 1280  | dark  | `b554e3a52de6dd6a165edb4df27f13a823a9288aa776aac0f0bc99f422309f1d` |
| `task-details-desktopsessionviewer--active-session`          | 1280  | light | `0bb39f5c4e0233d3e0cae13b461da6dfe200bb3337c3f1147043f8d064566010` |
| `task-details-desktopsessionviewer--completed`               | 1280  | dark  | `5c2bae44a3a9752ee85bf07953c8a14ae07a341dcbd59af4725dbda4f3473e9a` |
| `task-details-desktopsessionviewer--completed`               | 1280  | light | `3a6932310d29b4c0d01537fbddbf2adcefc31b28dc0e2d5d38353f07d34daaff` |
| `task-details-desktopsessionviewer--no-screenshot`           | 1280  | dark  | `0c247d34571877f3db8876bcc8fd91970c9aa11ebd2ca14d632e26f266e558f0` |
| `task-details-desktopsessionviewer--no-screenshot`           | 1280  | light | `acd49990b566932aa000e36a5977bf378a52ffd2d46205226b7020fc1ca10798` |
| `task-details-desktopsessionviewer--with-accessibility-tree` | 1280  | dark  | `b98c264979759049e6005ff2f5ac2d8acb2e8db3efde995bb38114ca1c8f83e8` |
| `task-details-desktopsessionviewer--with-accessibility-tree` | 1280  | light | `8619df31458128b4a4008428ef693184f21d5e725910eb8843274726f42a03c7` |

</details>

## `feedback`

Briefs: feedback.md.

**Group rating:** 4/10

### feedback — question strip, open form, custom_form frame, lightbox, legacy feedback components

**Rating:** 4/10 — the strip/overlay structure is right and dark theme is close, but light theme is broken (an illegible chip and a dark form island), the form isn't a real popup surface, buttons fail contrast and use a saturated green/red pair, and the legacy components still show banned vocabulary and hard-coded colours.

Contrast figures below were sampled from the PNGs (darkest vs lightest pixel in the element's box, WCAG formula), so treat them as ±0.1.

**Findings** (most severe first; severity = blocker | major | minor):

1. [blocker] Open form in light theme is a dark island (FB-42, FB-55, criterion 12). The overlay is hard-coded `bg-gray-900` with an amber border on the white page. That covers the textarea, the Submit button and the custom_form/mockup frame shell. Stories: `pages-taskdetails-questions--twelve-questions-seventh-open` 1600 light (`baseline/feedback/pages-taskdetails-questions--twelve-questions-seventh-open-1600-light-wc-macos.png`), `pages-taskdetails--feedback-answer-fails` 1600 light (`…/pages-taskdetails--feedback-answer-fails-1600-light-wc-macos.png`), `pages-taskdetails-questions--question-plot-form` 1600 light (`…/pages-taskdetails-questions--question-plot-form-1600-light-wc-macos.png`), `pages-taskdetails--feedback-custom-form` 1600 light (`…/pages-taskdetails--feedback-custom-form-1600-light-wc-macos.png`), `pages-taskdetails--feedback-screenshots` 1600 light (`…/pages-taskdetails--feedback-screenshots-1600-light-wc-macos.png`). Level: shared component (`FeedbackResponse` container). Fix: put `.popup-surface` on the overlay (`--surface-popup`, `--border-popup`, `--shadow-popup`, 8 px radius). Replace `bg-gray-*` in the textarea with `--surface-input` plus the control-border token.

2. [blocker] Kind chip "Question" is illegible in light theme (FB-39, WUI-HF-4). `amber-300` text on an amber tint measures **1.32:1**, and in every light capture the chip reads as an empty pill. Dark is 9.4:1 (passes). Stories: `pages-taskdetails--default` 1920 light (`…/pages-taskdetails--default-1920-light-wc-macos.png`), `pages-taskdetails-questions--twelve-questions` 1600 light (`…/pages-taskdetails-questions--twelve-questions-1600-light-wc-macos.png`), and every light page capture that shows the strip. Level: token (missing question-accent role). Fix: add `--question-fg/-bg/-border` per theme. Light: fg ≈ #92400e/#b45309 on #fef3c7. Dark: keep amber-300 on amber-500/15. Set the chip to 11 px / 500 (today it is ~10 px, below the WUI-HF-2 minimum).

3. [major] Primary buttons in forms fail text contrast, and confirmation uses a saturated green/red pair (FB-43, WUI-HF-4).
   - Submit is dark text #090f1c on teal #076882: **3.02:1**. It also reads as disabled even when it is enabled.
   - Approve is white on `bg-green-600`: **3.22:1**.
   - Approve and Reject are two saturated fills of equal weight.
   - Stories: `pages-taskdetails-questions--twelve-questions-seventh-open` 1600 dark (`…/pages-taskdetails-questions--twelve-questions-seventh-open-1600-dark-wc-macos.png`), `components-taskdetails-feedbackresponse--question`/`--options` 1280 dark (`…/components-taskdetails-feedbackresponse--question-1280-dark-wc-macos.png`, `…--options-1280-dark-wc-macos.png`), `--confirmation` and `--with-content-link` 1280 dark (`…/components-taskdetails-feedbackresponse--confirmation-1280-dark-wc-macos.png`, `…--with-content-link-1280-dark-wc-macos.png`).
   - Level: shared component (button variants).
   - Fix: use the shared primary button (`--brand-primary` fill, `--text-inverse` label at ≥ 4.5:1) for Submit/Approve/Acknowledge, and the shared secondary button (control border, ≥ 3:1) for Reject/Not now. Drop `bg-green-600`/`bg-red-600`.

4. [major] Form actions are below the fold, with no sticky action row (FB-28). At 1920 the plot form's "Not now / Use this budget" are cut off at the viewport bottom. In custom-form dark, the iframe is clipped mid-radio ("Legacy" cut), so its Comment field and Send button can't be seen. In the screenshots story only the annotation tool row shows, and no Submit. Stories: `pages-taskdetails-questions--question-plot-form` 1920 dark (`…/pages-taskdetails-questions--question-plot-form-1920-dark-wc-macos.png`), `pages-taskdetails--feedback-custom-form` 1600 dark (`…/pages-taskdetails--feedback-custom-form-1600-dark-wc-macos.png`), `pages-taskdetails--feedback-screenshots` 1600 light. Level: shared component (`FeedbackResponse` / `FeedbackFormFrame`). Fix: set the overlay's `max-height: calc(column − 8px)` with internal scroll, and add a sticky footer for the host actions. Size the iframe via `ah.feedback.resize` and don't cap it below the content height.

5. [major] Custom_form frame ignores the theme (FB-44, FB-55). Dark theme shows a white iframe inside the dark overlay. Light theme shows a dark overlay around a white iframe that runs ~350 px past its content to the viewport bottom (empty white slab). Stories: `pages-taskdetails--feedback-custom-form` 1600 dark and light. Level: shared component (`FeedbackFormFrame` and the kit). Fix: the kit's surface follows `ah.feedback.init.theme`; frame background `--surface-popup`; height = reported content height.

6. [major] The open form is barely set apart from the feed in dark, and a strip of feed text shows between strip and overlay (FB-27, FB-42, WUI-HF-5).
   - The form border is amber/brown #573f1c on the section fill: **1.85:1**.
   - The form fill is almost identical to the page.
   - A cut line of feed text ("running 4 tests") shows in the 4 px gap above the overlay.
   - The same cut-text problem appears under the closed strip: "all pass." is half-clipped below the strip in `pages-taskdetails--default`.
   - Stories: `…twelve-questions-seventh-open` 1600/900 dark (`…/pages-taskdetails-questions--twelve-questions-seventh-open-900-dark-wc-macos.png`), `…question-plot-form` 1600 dark, `pages-taskdetails--default` 1920 dark/light.
   - Level: shared component.
   - Fix: give the overlay `.popup-surface` (border ≥ 3:1, shadow) and `top: 100%` with no gap (or a fill under the gap). Give the strip an opaque `--surface-section` background so feed text is masked cleanly at its bottom edge.

7. [major] Questions don't appear on the home / Manager conversation page (FB-8). The event-started conversation has a waiting question (bell shows 2), but the page has no strip. Stories: `pages-home--conversation-started-by-an-event` 1600 dark/light (`…/pages-home--conversation-started-by-an-event-1600-dark-wc-macos.png`, `…-light-wc-macos.png`). Level: local (`HomePageView`). Fix: mount `QuestionStrip` at the top of the Manager conversation column.

8. [major] The open row looks no different from closed rows (FB-5, WUI-HF-10). The only cue is a 6 px ▴ vs ▾ glyph in the far right corner. That chevron is `--text-muted`-like: **2.24:1** in dark (#475c85) and 3.83:1 in light. Stories: `…twelve-questions-seventh-open` 1600 dark/light, `…question-plot-form` 1600 dark. Level: shared component (`QuestionStrip` row). Fix: give the open row a stronger tint (`--question-bg` step), a 3 px left edge in `--question-border`, and a 12–14 px chevron in `--text-secondary`.

9. [major] Strip rows and pager controls are undersized, and row boundaries are weak in light (FB-25, FB-40, FB-47, WUI-HF-7).
   - Rows measure ~24 px (target 28–32 px).
   - The ‹ › pager glyphs are ~14 px, with no visible button box.
   - The disabled ‹ is #42567d: **2.36:1**. That is legible-ish but carries no shape cue.
   - The light row border `amber-500/40` on white is **1.45:1**. The dark border is 2.6:1.
   - Stories: `…twelve-questions` 1600 dark/light, 900 dark (`…/pages-taskdetails-questions--twelve-questions-900-dark-wc-macos.png`).
   - Level: shared component.
   - Fix: rows `min-h-7` (28 px) with 4 px gaps. Make ‹ › and `All N` 24×24 icon buttons using `barIconButtonClass`, with real `disabled`. Use `--question-border` at ≥ 3:1, or a 3 px accent edge.

10. [major] Lightbox toolbar collides with the window controls (WUI-SH-9 safe area). The position "1 / 2" and the start of "Passkey first" sit under the red and yellow traffic lights, because the `fixed inset-0` overlay ignores the 72 px reserved area. Stories: `pages-taskdetails--feedback-lightbox-open` 1600 dark/light (`…/pages-taskdetails--feedback-lightbox-open-1600-dark-wc-macos.png`, `…-light-wc-macos.png`). Level: shared component (`FeedbackFullScreen`). Fix: give the toolbar `padding-left: var(--window-controls-safe-inset)` (or start it at 80 px), or move the position counter to after the label.

11. [minor] Lightbox controls are small and inconsistent (FB-16, FB-19, FB-47, WUI-HF-8).
    - Toolbar buttons are ~22 px tall. Close is ~26×26 px; FB-47 asks for ≥ 32.
    - Draw/Box/Strike/Comment is a row of filled chips plus one orange "Draw" (hard-coded amber), not a segmented control.
    - The ‹ › arrows have no disc in dark but a dark disc in light.
    - Stories: `pages-taskdetails--feedback-lightbox-open` 1600 dark/light, `pages-taskdetails--feedback-screenshots` 1600 light.
    - Level: shared component.
    - Fix: 28 px toolbar buttons and a 32 px labelled Close. Use the shared segmented control (one selected state using brand or question accent). Use 40×40 arrow discs with one style in both themes.

12. [minor] Narrow centre (900 px): the asker takes ~30 % of the row, and the title gets ~140 px ("Should the token family…") (FB-30). Stories: `…twelve-questions` 900 dark, `…twelve-questions-seventh-open` 900 dark, `pages-taskdetails--default` 900 dark (`…/pages-taskdetails--default-900-dark-wc-macos.png`). Level: shared component. Fix: below 480 px, cap the asker at 25 % or swap it for initials with a tooltip; let the title `flex-1`.

13. [minor] Plot-form prose and title. The iframe description runs ~110 characters per line at 1920 (FB-29, WUI-HF-1). The question title appears twice: once in the overlay header, once as the iframe's h2. The description is muted blue (#6b7fa8) on a near-black panel, which passes (5.0:1) but reads as link-coloured. Stories: `…question-plot-form` 1600/1920 dark. Level: kit stylesheet. Fix: `max-width: 72ch` on kit prose; drop the host title when the kit renders its own h2 (or the reverse); use `--text-secondary` for the description.

14. [major] Legacy components keep banned vocabulary and off-palette colours (FB-23, FB-24, criterion 4).
    - `FeedbackRequestCard` shows "FEEDBACK · FEEDBACK REQUEST" and "Agent is asking for input".
    - In light that cyan heading is **1.42:1** on white and "Your response:" is neon green at **1.18:1** on a muddy grey-green box. The question box is a grey-teal (#c9d1d6) slab.
    - `FeedbackBadge` uses "Needs Follow-up" / "3 pending" at ~10 px bold. Its light cyan-on-cyan text measures **1.2:1**.
    - The task-details badge reads "Feedback Required".
    - The information button says "Acknowledged", a state rather than an action (FB-10).
    - Stories: `task-details-cards-feedbackrequestcard--*` light (`…/task-details-cards-feedbackrequestcard--responded-1280-light-wc-macos.png`, `…--with-context-1280-light-wc-macos.png`), `components-feedbackbadge--pending`/`--multiple-pending` light (`…/components-feedbackbadge--pending-1280-light-wc-macos.png`), `components-taskdetails-feedbackbadge--multiple-pending` 1280 dark, `components-taskdetails-feedbackresponse--information` 1280 dark.
    - Level: shared components.
    - Fix: retitle the retired ones "Legacy" and exclude them from review. Move the survivors (`components-feedbackbadge`) to status tokens with 11 px / 500 text at ≥ 4.5:1. Relabel the button "Acknowledge".

15. [minor] The status bar's contextual hint reads "Feedback requested" (FB-23). It shows even when no question is open (twelve-questions, closed). Stories: `…twelve-questions` 1600 dark/light, `…question-plot-form` 1600 dark. Level: local. Fix: change it to "Question from <asker>", shown only when the inbox focus is a question.

**Pass/fail:**

- WUI-HF-2: fail. The chip is ~10 px; legacy badges are ~10 px.
- WUI-HF-4: fail.
  - Light chip 1.32:1.
  - Submit 3.02:1.
  - Approve 3.22:1.
  - Legacy light cyan/green 1.2–1.4:1.
- WUI-HF-5: fail.
  - Dark form border 1.85:1.
  - Light row border 1.45:1.
  - Collapse chevron 2.24:1.
- WUI-HF-7: fail.
  - Rows ~24 px.
  - Pager ‹ › ~14 px.
  - Lightbox Close < 32 px.
- WUI-HF-8: fail. The pager buttons don't use the shared icon-button states; the lightbox arrows differ per theme.
- WUI-HF-9: partial. The lightbox Close shows a cyan ring; nothing else can be judged from the stills.
- Criterion 7 (affordances): fail. The open row can't be told apart; Submit reads as disabled; the pager arrows aren't recognisable as buttons.
- Criterion 8 (popups): fail.
  - The form is not `.popup-surface`.
  - It has a dark-island in light theme.
  - A sliver of feed text shows above the overlay.
  - Actions are below the fold.
- Window-controls safe area: pass on all page stories (the top bar reserves it cleanly); fail on the lightbox overlay (finding 10).

**Top 3 fixes:**

1. Add question-accent tokens (`--question-fg/-bg/-border`, per theme) and use them for the chip, the row border and the open-row state. This fixes the light chip, the row boundary and the selected state in one change.
2. Rebuild the overlay as `.popup-surface`: theme-aware, flush to the strip, max-height with internal scroll and a sticky footer. Put the custom_form iframe on the kit surface for the current theme. This fixes the dark island, the sliver, the buried actions and the white-iframe flash.
3. Replace the ad-hoc buttons (teal Submit with dark text, `bg-green-600`/`bg-red-600`, grey "Acknowledged") with the shared primary and secondary button components. Make the pager and lightbox controls ≥ 24/32 px shared icon buttons.

**Cross-cutting notes:**

- The light-theme amber/cyan "tint + 300-weight text" chip pattern fails contrast wherever it is used. The right sidebar's PROPOSED and ADDED/MODIFIED chips look equally washed out in light.
- `--text-muted` (#475c85 in dark) is used for glyph-only controls (chevrons, pager arrows, the status-bar hint): ~2.3:1. This needs the WUI-HF-4 token fix app-wide.
- There is no single primary-button token in use. Teal fills with dark text show up in Submit and the composer's "Go", and both look disabled.
- Full-screen overlays (`fixed inset-0`) don't respect the window-controls safe area. Expect the same in other modals and lightboxes.
- Popup boundary in dark: hard-coded amber or gray borders on near-page-colour fills. Same problem as the other popups listed under WUI-HF-5.

**Capture artifacts (not design findings):**

- Light captures of component stories render the story on a dark canvas: the `components-feedbackbadge--*` and `task-details-cards-feedbackrequestcard--*` light captures, plus the lower 600 px of `common-feedbackinbox--*` light.
- Several light captures are byte-identical to dark: `components-taskdetails-feedbackresponse--*` and `components-taskdetails-feedbackbadge--*`.
- Some stories are byte-identical to each other: `common-feedbackinbox--with-media-attachments` = `--single-confirmation`, and `--interactive` = `--with-requests`. All of them show only a closed bell, so the dropdown is never reviewed.
- `common-feedbackinbox--*` draws the traffic lights over a component canvas.
- `pages-taskdetails--feedback-answer-fails` shows the form before the failure, with no "Not sent:" row or Retry, so FB-6 and FB-41 cannot be judged.
- The `FeedbackRequestCard` story decorator clips the card bottom: Submit is cut in `--pending-with-choices`, and content is cut in `--long-question` and `--with-context`.

<details><summary>Captures reviewed (62)</summary>

| Story                                                          | Width | Theme | SHA-256                                                            |
| -------------------------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `common-feedbackinbox--empty`                                  | 1280  | dark  | `b38fce03fb6835f772f2f2992b1149c231d2b7180866a6be9e7aa32c1a66ad62` |
| `common-feedbackinbox--empty`                                  | 1280  | light | `caba7836e867dedb28af773782f5490a279289549b400803419e745acfd94038` |
| `common-feedbackinbox--interactive`                            | 1280  | dark  | `52e72492abcfaff85f064d97a3b3f9ff33b722f43030685e8ef5de08a4469ee2` |
| `common-feedbackinbox--interactive`                            | 1280  | light | `f94209db1148fa0a9136e126eeb3efb00d9893fc09465a65af8a4517795107df` |
| `common-feedbackinbox--single-confirmation`                    | 1280  | dark  | `1cc06bc22c36d3f6f6836ac0deecb7c12dc2bea78582a97d744a8edbeb54312d` |
| `common-feedbackinbox--single-confirmation`                    | 1280  | light | `c49452bec01563ccce23753b563914c83e90f5cdb58e8ef531f47ecce1b8ca44` |
| `common-feedbackinbox--with-media-attachments`                 | 1280  | dark  | `1cc06bc22c36d3f6f6836ac0deecb7c12dc2bea78582a97d744a8edbeb54312d` |
| `common-feedbackinbox--with-media-attachments`                 | 1280  | light | `c49452bec01563ccce23753b563914c83e90f5cdb58e8ef531f47ecce1b8ca44` |
| `common-feedbackinbox--with-requests`                          | 1280  | dark  | `52e72492abcfaff85f064d97a3b3f9ff33b722f43030685e8ef5de08a4469ee2` |
| `common-feedbackinbox--with-requests`                          | 1280  | light | `f94209db1148fa0a9136e126eeb3efb00d9893fc09465a65af8a4517795107df` |
| `components-feedbackbadge--multiple-pending`                   | 1280  | dark  | `ae04b7a4aa3c14e686959c0304d9954c80e967ca11dfaf08036b4c8ab933bcc4` |
| `components-feedbackbadge--multiple-pending`                   | 1280  | light | `7645ef20a15098992f6b6ce61bb84dccd34902601e016195145371a341f0f257` |
| `components-feedbackbadge--no-pending`                         | 1280  | dark  | `3580cecf44d4f88527530e7f25d21a49e3f8c4167a56e29d7acbbb330c0d33eb` |
| `components-feedbackbadge--no-pending`                         | 1280  | light | `63f52246f26218166a41120a861b36b6ce07dfd5cbf08642fa057be5352e432d` |
| `components-feedbackbadge--pending`                            | 1280  | dark  | `fd862f4e50de3cd7662dac3b86af37eff9d4607b837bf8db2e2d2db19bf0e6dc` |
| `components-feedbackbadge--pending`                            | 1280  | light | `6904ddb678f4ee7bc0763d3ac7a4a455f09b5583f9d847774f7d4780feb5eea9` |
| `components-taskdetails-feedbackbadge--multiple-pending`       | 1280  | dark  | `0c762dd7288c6f65ad33274da8524a6e6b3f95fbdc94f63af2e7364dba9b5ada` |
| `components-taskdetails-feedbackbadge--multiple-pending`       | 1280  | light | `0c762dd7288c6f65ad33274da8524a6e6b3f95fbdc94f63af2e7364dba9b5ada` |
| `components-taskdetails-feedbackbadge--single-pending`         | 1280  | dark  | `df074c859ed57c1af5f938fe6d9e8d170b74417169c67ee79a6a37a99b1d6d1f` |
| `components-taskdetails-feedbackbadge--single-pending`         | 1280  | light | `df074c859ed57c1af5f938fe6d9e8d170b74417169c67ee79a6a37a99b1d6d1f` |
| `components-taskdetails-feedbackresponse--confirmation`        | 1280  | dark  | `90f47d938a7eb337c287fa814c6ffecd4b93794dc9febc37276072ffdc6d2ce5` |
| `components-taskdetails-feedbackresponse--confirmation`        | 1280  | light | `90f47d938a7eb337c287fa814c6ffecd4b93794dc9febc37276072ffdc6d2ce5` |
| `components-taskdetails-feedbackresponse--information`         | 1280  | dark  | `d42ee872d0b503f43a61d0f56022347d496449d4a2dcf387c5c0f4c51058482d` |
| `components-taskdetails-feedbackresponse--information`         | 1280  | light | `d42ee872d0b503f43a61d0f56022347d496449d4a2dcf387c5c0f4c51058482d` |
| `components-taskdetails-feedbackresponse--options`             | 1280  | dark  | `dc99ebbc53100cd80c8d0e6b5d0792ed40e2f4eb89a98c0bdd60a7648a35d68e` |
| `components-taskdetails-feedbackresponse--options`             | 1280  | light | `dc99ebbc53100cd80c8d0e6b5d0792ed40e2f4eb89a98c0bdd60a7648a35d68e` |
| `components-taskdetails-feedbackresponse--question`            | 1280  | dark  | `1202d003820c66faa6e1dae44b93f1c7a4bcbae58eaee4ff5cd0ae94d23469c8` |
| `components-taskdetails-feedbackresponse--question`            | 1280  | light | `1202d003820c66faa6e1dae44b93f1c7a4bcbae58eaee4ff5cd0ae94d23469c8` |
| `components-taskdetails-feedbackresponse--with-content-link`   | 1280  | dark  | `b9f67c4da7244f8e4ba7e3182b38e80593c2b62efbb97a92cf535a260bfc0a22` |
| `components-taskdetails-feedbackresponse--with-content-link`   | 1280  | light | `b9f67c4da7244f8e4ba7e3182b38e80593c2b62efbb97a92cf535a260bfc0a22` |
| `pages-home--conversation-started-by-an-event`                 | 1600  | dark  | `5ce2d1905767786db07bdec5bb6edfe29a825caf89dd796b47039efa54d6ec7d` |
| `pages-home--conversation-started-by-an-event`                 | 1600  | light | `45c98fd403bce08ba8a68c24f9839be7ae9760f0d9b87b1e74d520dc99178257` |
| `pages-taskdetails--default`                                   | 1920  | dark  | `cdf60d08dd4a5685a682dca1b3d3d32bfdef5c102c30e20c6351094b6220088a` |
| `pages-taskdetails--default`                                   | 1920  | light | `54911cdcbe0af03c24f071d278ad3383ed6f725643ccaebdaaebfbabb80daadb` |
| `pages-taskdetails--default`                                   | 900   | dark  | `86334f29debd44b18dc7e78f680171c525e7e9ad9ca27f58832524563e4589aa` |
| `pages-taskdetails--feedback-answer-fails`                     | 1600  | dark  | `6b8bb211692e90962b961935c9715d40938887d52893ca9aec5377df4644609d` |
| `pages-taskdetails--feedback-answer-fails`                     | 1600  | light | `5bb9943c476b4c04ed9b2342e832daad23ed7f77f2d99a284a5b0057581903d4` |
| `pages-taskdetails--feedback-answer-fails`                     | 900   | dark  | `9a39f99af1b96a698b6f68fe7497ab8edd2e18807324d2c68b4e29e0a669e5d0` |
| `pages-taskdetails--feedback-custom-form`                      | 1600  | dark  | `aad99c2ecd3a022574c440a6bab3c6e4f41813f51388a42c1c0f68cd44a96770` |
| `pages-taskdetails--feedback-custom-form`                      | 1600  | light | `8da10a8e9ee9380dd00cbb678b57dfc0437e8ae5425c0d8eeee4607de8a35a3d` |
| `pages-taskdetails--feedback-lightbox-open`                    | 1600  | dark  | `0ae8a11e2e1a7c563637ffab535f64252d229c0714dbc5ec99c24c95a678b2da` |
| `pages-taskdetails--feedback-lightbox-open`                    | 1600  | light | `acfe02b7094ed64008d1825b78333ccb258d755a9d5eef688a2cdce327c6c9f6` |
| `pages-taskdetails--feedback-screenshots`                      | 1600  | light | `f0bccc31031807cf8197577432b041964c4cf0cfb41b9ba3fe49bd34b76f347d` |
| `pages-taskdetails-questions--question-plot-form`              | 1600  | dark  | `4d034a812df2ea21d4a11a9c5d8000104e4c2ff1ef5bafc7c8c3e6e0865ef32f` |
| `pages-taskdetails-questions--question-plot-form`              | 1600  | light | `5d46c78edf60c063cdbada09737f2ec019e8bdc2f0000994dee286cfdb0a79b7` |
| `pages-taskdetails-questions--question-plot-form`              | 1920  | dark  | `67aaacba7c2a8b71bc501952b9aa44936aba0cb1f7cb6cb325d8a838fa4756a6` |
| `pages-taskdetails-questions--twelve-questions`                | 1600  | dark  | `dd41087f5dcc76355dff07d34dfb86166b14ae130837ab2c01a98de2e3c6f490` |
| `pages-taskdetails-questions--twelve-questions`                | 1600  | light | `451a0d754d6e3828cfdd802e555c74ef598cdb146ddd252effd6f6078bbefa58` |
| `pages-taskdetails-questions--twelve-questions`                | 900   | dark  | `cdc6ca829ff583683a88c628a2801c9aa16a7c7caf572a83a51199a9e43710ee` |
| `pages-taskdetails-questions--twelve-questions-seventh-open`   | 1600  | dark  | `44bd97b4472cc4d06f37fcbf496fefbcf0b12777d78c4185a7c809d4831ea858` |
| `pages-taskdetails-questions--twelve-questions-seventh-open`   | 1600  | light | `d0ae58ad9367e8156bbfc7a352b5ce8cdac64a8d3cbc12d1de3c2507bb2f94cd` |
| `pages-taskdetails-questions--twelve-questions-seventh-open`   | 900   | dark  | `5c31c014bc98dced1a4eed5f17803d56de4346232266144d9832057f320f8ebf` |
| `task-details-cards-feedbackrequestcard--long-question`        | 1280  | dark  | `b6c88449c850bea90576f0ae94d57b836768cee0ec028df63d6fe538c59d3a87` |
| `task-details-cards-feedbackrequestcard--long-question`        | 1280  | light | `ef98b5ed64e137d46a6a142e6be06d34bad005556714fe40e54ccb22034ae219` |
| `task-details-cards-feedbackrequestcard--pending-free-text`    | 1280  | dark  | `72bc191e996c994becc9db845fc7cc2af368aeeb0a3d86a164b1186edb6793b0` |
| `task-details-cards-feedbackrequestcard--pending-free-text`    | 1280  | light | `969a9fa5fc815a388f2d64d5a0634a9acdfd0fc19c3e4f2b2ffc2675adf1ba2e` |
| `task-details-cards-feedbackrequestcard--pending-with-choices` | 1280  | dark  | `1bb4fbeb3619db4550863fe1223d7c49650b89ee8014dc07054377e957b996bd` |
| `task-details-cards-feedbackrequestcard--pending-with-choices` | 1280  | light | `cf47d6d7d0752a464a024cf7defb7b15e8ea8d9f73a6cca4f2b37d5f74e404da` |
| `task-details-cards-feedbackrequestcard--responded`            | 1280  | dark  | `25b5fe2c14526ba1b6674633c6dd62bc43c21032f7222761ff91d90485af615b` |
| `task-details-cards-feedbackrequestcard--responded`            | 1280  | light | `02149a115412a84962788642bbfdf347d339440d3298794d54bdf958ac03b844` |
| `task-details-cards-feedbackrequestcard--with-context`         | 1280  | dark  | `f244c6aed0786a86979429537ca248fffb22927d1ac349328f275e083f41f307` |
| `task-details-cards-feedbackrequestcard--with-context`         | 1280  | light | `0668c02318bcbd586e02c3de28d81d8a2fbc83d952c6f17e6a80a41b1d76fa5d` |

</details>

## `states-feedback`

Briefs: feedback.md.

**Group rating:** 4/10

### states-feedback

**Rating:** 4/10 — the strip and the `All N` list are tidy and dense, but the form is a dark `gray-900` island in light theme, agent frames ignore the theme, actions fall below the fold, the open row is hard to tell from the others, and the "answer fails" story does not show a failure at all.

Capture-artifact note (not a finding): on the page stories the traffic lights sit at the window corner as intended. The lightbox collision (finding 3) is a real overlap with the production safe area, not a capture artifact.

**Findings** (most severe first; severity = blocker | major | minor):

1. [blocker] Question form surface: `bg-gray-900` dark panel on the light page. The kind line, title, textarea (`bg-gray-800`-like) and Submit are all dark-theme colours, so light theme has a dark island (FB-42, FB-55, anti-pattern §8). Stories: `pages-taskdetails--feedback-answer-fails` 1600 light (`.../pages-taskdetails--feedback-answer-fails-1600-light-wc-macos.png`), `pages-taskdetails-questions--twelve-questions-seventh-open` 1600 light, `pages-taskdetails-questions--question-layout-variants` 1600 light, `pages-taskdetails-questions--question-plot-form` 1600 light, `pages-taskdetails--feedback-custom-form` 1600 light. Level: shared component (`FeedbackResponse`). Fix: use `.popup-surface` (`--surface-popup`, `--border-popup`, `--shadow-popup`). The textarea should use `--surface-input` with a `--border-interactive` outline, and the kind label `--question-fg`.
2. [blocker] `pages-taskdetails--feedback-answer-fails` (1600 dark and light) shows the idle open form. There is no "Not sent: <reason>" on the row, no `role="alert"` in the form and no Retry button, so FB-6 and FB-15 (failed) cannot be judged and the state is effectively missing. Level: story (play function) or component. Fix: make the story's play submit and wait for the rejected mutation. Render the error as `--status-error`-derived text on the row, plus a ≥ 24 px Retry beside it.
3. [major] Lightbox toolbar under the macOS window controls: the traffic lights draw over "1 / 2" and the start of "Passkey first" in both themes (WUI-SH-9). Stories: `pages-taskdetails--feedback-lightbox-open` 1600 dark (`.../pages-taskdetails--feedback-lightbox-open-1600-dark-wc-macos.png`) and light. Level: shared component (`FeedbackFullScreen`). Fix: give the toolbar the shell's window-controls safe-area inset (`padding-left: var(--wc-safe-left)`, ≈ 80 px on macOS), or start the overlay below the title-bar band.
4. [major] Agent `custom_form` frames ignore the theme (FB-44). `feedback-custom-form` dark has a pure-white iframe inside the dark form, and `question-plot-form` light has a dark iframe inside a dark form on a white page. The frame's h1 also repeats the form title ("How much memory may the indexer use?" twice). Stories: `pages-taskdetails--feedback-custom-form` 1600 dark, `pages-taskdetails-questions--question-plot-form` 1600 light. Level: shared component (`FeedbackFormFrame`) and the kit. Fix: send `theme` in `ah.feedback.init` and have the kit map its surface to `--surface-popup` / `--text-primary`. Set the iframe background to the kit surface before load. Drop the in-frame heading when it equals the request title.
5. [major] Actions below the fold, with no sticky action row (FB-28). In `question-layout-variants` (both themes) the overlay runs to the viewport bottom over the composer and Submit is unreachable without scrolling. In `feedback-custom-form` dark the iframe is clipped at ~360 px mid-radio ("Legacy" cut) with no visible submit. In light the same story stretches the frame to the window bottom with ~250 px of blank white. The two themes also size the same frame differently. Level: shared component. Fix: set the overlay `max-height: calc(100% - 8px)` with `overflow:auto` on the body, add a sticky footer (`position: sticky; bottom: 0; background: var(--surface-popup); border-top: 1px solid var(--border-subtle)`), and honour `ah.feedback.resize` in both themes.
6. [major] Open row is not visibly selected (FB-5, WUI-HF-10). The open row keeps the same amber tint and border as its siblings, and only the 8 px ▴ glyph differs. Stories: `twelve-questions-seventh-open` 1600 dark and light, `feedback-answer-fails` 1600. Level: shared component (`QuestionStrip`). Fix: give the open row a `--question-border` 3 px left edge plus one stronger tint step (`--question-bg-strong`). Raise the ▾/▴ glyph to 12 px `--text-secondary`.
7. [major] Light-theme amber text contrast (FB-39, WUI-HF-4). The strip chip "Question" (`amber-300` on `amber-500/20` over white) is ≈ 1.4:1. The form's kind label and the `All 12` list's "Question"/"Notice" (`amber-400`-ish on white) are ≈ 2:1. Stories: every 1600 light capture, e.g. `pages-taskdetails-questions--all-questions-open` 1600 light. Level: token. Fix: add `--question-fg` (light #b45309, dark #fcd34d), `--question-bg` (light #fef3c7, dark amber-500/12) and `--question-border` (light #d97706, dark amber-500/55), and replace the palette classes.
8. [major] Overlay gap shows a sliver of feed text. "running 4 tests" is cut in half between the strip and the form (FB-27) in every open-form capture in both themes, e.g. `twelve-questions-seventh-open` 1600 dark. Level: shared component. Fix: replace `mt-1` with `mt-0`, or put a `--surface-section` mask the height of the gap under the strip.
9. [minor] Pager controls ‹ › and `All N` are ~20×20 px, plain glyphs with no button chrome (FB-47, WUI-HF-7). The disabled ‹ on page 1 is barely dimmer than › (FB-53). Stories: `twelve-questions` 1600 dark and light. Level: shared component. Fix: make them 24×24 `barIconButtonClass` buttons; disabled = `--text-muted` + `cursor-not-allowed` + `disabled`.
10. [minor] Strip chip at 10 px (FB-34 / WUI-HF-2 needs 11 px medium). Row title and asker are both ~12 px and the asker is barely secondary in dark. Stories: all strip captures. Level: shared component. Fix: `text-[11px] font-medium` chip; title 13 px `--text-heading`; asker 12 px `--text-secondary`.
11. [minor] `All 12` popup columns are ragged. The kind word width ("Notice" vs "Question") and the two-digit ordinals shift the asker and title columns. Ordinals are in mono, and no row is marked as current (FB-4: "the open one marked"). Story: `all-questions-open` 1600 dark and light. Level: shared component. Fix: use a CSS grid `grid-template-columns: 2.5ch 7ch minmax(0,12rem) 1fr` with tabular sans numerals, and a selected style for the current row.
12. [minor] Lightbox details. The backdrop is translucent enough that the shell top bar text reads through behind the toolbar. Toolbar buttons are ~22 px tall (Close ≈ 28 px, FB-47 wants ≥ 32). "Draw" selected uses saturated orange while Box/Strike/Comment are slate. The ‹ › arrows in dark are bare glyphs with no 40×40 disc (light shows a disc), so arrow styling differs by theme. Stories: `feedback-lightbox-open` 1600 dark and light. Level: shared component. Fix: use an opaque toolbar band (`#0b0f17`), 28 px toolbar buttons, a 32×32 labelled Close, a segmented control with the `--question-*` or brand selected state, and the 40×40 arrow disc in both themes.
13. [minor] Status bar context reads "Feedback requested" (FB-23). Stories: `twelve-questions`, `all-questions-open`, `question-plot-form` 1600 both themes. Level: local copy. Fix: "Question from Implementation session".
14. [minor] Option caption "Layout A: a sidebar" is set in cyan link colour, so it reads as a link beside the real "Full screen" link. Native radios are ~13 px with a default focus style (criterion 7). Story: `question-layout-variants` 1600. Level: shared component. Fix: captions 12 px `--text-secondary`; radios at 16 px with an `accent-color: var(--brand-primary)` 2 px ring.

**Pass/fail:**

- WUI-HF-2: fail (10 px chip).
- WUI-HF-4: fail (light amber chip/kind text ≈ 1.4–2:1).
- WUI-HF-5: fail in light (form edge is a dark slab; textarea outline in light-dark form ~1.5:1); dark popup edge borderline.
- WUI-HF-7: fail (pager 20 px, lightbox buttons 22 px).
- WUI-HF-8: partial (pager not on `barIconButtonClass`).
- WUI-HF-9: pass where seen (`All 12` and lightbox Close show cyan rings).
- Criterion 7: fail (open row indistinct, pager not button-like, captions look like links).
- Criterion 8: fail (form not `.popup-surface`, runs off the column bottom).
- Window controls safe area: fail in the lightbox, pass on page stories.
- FB-5 fail, FB-6/15 untestable (story), FB-27 fail, FB-28 fail, FB-42/44/55 fail.

**Top 3 fixes:**

1. Move `FeedbackResponse` onto `.popup-surface` and the semantic input/button tokens, and pass `theme` to the kit so frames match. This removes every dark/white island in one go.
2. Add the `--question-fg/bg/border` tokens (light #b45309 on #fef3c7, border #d97706) with an open-row 3 px edge and stronger tint, and an 11 px chip.
3. Cap the overlay height (`max-height: calc(100% - 8px)`, `mt-0`) and add a sticky action footer; also add the window-controls safe-area padding to the lightbox toolbar.

**Cross-cutting notes:**

- Hard-coded `gray-900`/`amber-*` panels suggest other legacy popups (FeedbackInbox, FeedbackRequestCard) are also dark islands in light theme.
- Any `fixed inset-0` overlay (lightbox, maybe modals and the command palette) probably ignores the window-controls safe area.
- Light-theme pale accent text (amber-300/400, also the "PROPOSED" chips in the right sidebar at ≈ 1.6:1) is a recurring token gap.
- Small glyph-only pager or icon buttons below 24 px probably recur in other pagers.

<details><summary>Captures reviewed (16)</summary>

| Story                                                        | Width | Theme | SHA-256                                                            |
| ------------------------------------------------------------ | ----- | ----- | ------------------------------------------------------------------ |
| `pages-taskdetails--feedback-answer-fails`                   | 1600  | dark  | `6b8bb211692e90962b961935c9715d40938887d52893ca9aec5377df4644609d` |
| `pages-taskdetails--feedback-answer-fails`                   | 1600  | light | `5bb9943c476b4c04ed9b2342e832daad23ed7f77f2d99a284a5b0057581903d4` |
| `pages-taskdetails--feedback-custom-form`                    | 1600  | dark  | `aad99c2ecd3a022574c440a6bab3c6e4f41813f51388a42c1c0f68cd44a96770` |
| `pages-taskdetails--feedback-custom-form`                    | 1600  | light | `8da10a8e9ee9380dd00cbb678b57dfc0437e8ae5425c0d8eeee4607de8a35a3d` |
| `pages-taskdetails--feedback-lightbox-open`                  | 1600  | dark  | `0ae8a11e2e1a7c563637ffab535f64252d229c0714dbc5ec99c24c95a678b2da` |
| `pages-taskdetails--feedback-lightbox-open`                  | 1600  | light | `acfe02b7094ed64008d1825b78333ccb258d755a9d5eef688a2cdce327c6c9f6` |
| `pages-taskdetails-questions--all-questions-open`            | 1600  | dark  | `3b1465b129a04951de1e5f1776c8e32dc24e2b498bd643367e2c3c8051accd00` |
| `pages-taskdetails-questions--all-questions-open`            | 1600  | light | `40908ce07d2654ba3b4305ff9bbf2875b57552e2806958a7cf56a03d53041796` |
| `pages-taskdetails-questions--question-layout-variants`      | 1600  | dark  | `f4b24165a9d3703075faebdaf9f924bb66c6ff57304c23f03a47189abc54cb60` |
| `pages-taskdetails-questions--question-layout-variants`      | 1600  | light | `ed2ae9c937c79def6af90ca1e2e416d64b959d6d81c220316da2bb6fbafbf82c` |
| `pages-taskdetails-questions--question-plot-form`            | 1600  | dark  | `4d034a812df2ea21d4a11a9c5d8000104e4c2ff1ef5bafc7c8c3e6e0865ef32f` |
| `pages-taskdetails-questions--question-plot-form`            | 1600  | light | `5d46c78edf60c063cdbada09737f2ec019e8bdc2f0000994dee286cfdb0a79b7` |
| `pages-taskdetails-questions--twelve-questions`              | 1600  | dark  | `dd41087f5dcc76355dff07d34dfb86166b14ae130837ab2c01a98de2e3c6f490` |
| `pages-taskdetails-questions--twelve-questions`              | 1600  | light | `451a0d754d6e3828cfdd802e555c74ef598cdb146ddd252effd6f6078bbefa58` |
| `pages-taskdetails-questions--twelve-questions-seventh-open` | 1600  | dark  | `44bd97b4472cc4d06f37fcbf496fefbcf0b12777d78c4185a7c809d4831ea858` |
| `pages-taskdetails-questions--twelve-questions-seventh-open` | 1600  | light | `d0ae58ad9367e8156bbfc7a352b5ce8cdac64a8d3cbc12d1de3c2507bb2f94cd` |

</details>

## `components`

Briefs: (WebUI-Design-Brief.md only; also ../Design-System.md).

**Group rating:** 4/10 (lowest part; parts: 4, 5)

### components (part 1 of 2)

**Rating:** 4/10 — Icon, Tooltip and SessionCard look like they come from an older, non-tokenised layer: in light theme they keep hard-coded dark fills (the SessionCard title disappears), the Icon glyphs are clipped and do not scale, and the buttons and chips are too small and low-contrast to read as controls.

Scope note: this part's stories contain no pie rings and no avatars or model marks. The TaskPhaseIndicator dots are the closest thing to a status ring and are judged here. Buttons appear in SessionCard (Stop/Cancel), in the changes sidebar (Approve/Reject/Comment) and as the tooltip triggers. Inputs appear only as the changes-sidebar filter. Chips appear as the SessionCard status chips, the PROPOSED tag and the `!proposed` filter token.

**Findings** (most severe first; severity = blocker | major | minor):

1. [blocker] SessionCard in light theme: the card fill stays dark (#0F131E) but the title uses the light-theme heading colour (≈#101726), so the title is invisible (≈1.0:1). The light status/metadata mix also inverts ("project · main" dimmer than the date). This fails WUI-HF-4. Stories: `components-sessioncard--active-with-completed-tool` 1280 light (`baseline/components/components-sessioncard--active-with-completed-tool-1280-light-wc-macos.png`), `--active-with-two-activity-rows` light (`…/components-sessioncard--active-with-two-activity-rows-1280-light-wc-macos.png`), `--active-with-zero-activity-rows` light (`…-zero-activity-rows-1280-light-wc-macos.png`), `--bound-to-an-account` light (`…-bound-to-an-account-1280-light-wc-macos.png`), `--cancelled-session` light (`…-cancelled-session-1280-light-wc-macos.png`), `--long-prompt-truncated` light (`…-long-prompt-truncated-1280-light-wc-macos.png`, so truncation cannot be judged at all). Level: shared component (SessionCard). Fix: build the card from `--surface-card` / `--border-subtle` / `--text-heading` tokens and remove the fixed dark `bg-*`/`dark:` utility. If this is a theme-switch artifact of the harness, the canvas note below explains the canvas but not the mixed card.
2. [major] Icon component renders clipped and unscaled. In `all-variants`, `book`, `cpu` and `folder` show only a top-left corner of the glyph, and `cloud` is a filled blob unlike the stroke set. In `all-sizes`, xs/sm/md/lg barely differ (≈8→10 px) and the glyph is anchored top-left of its box instead of centred. In `as-button`, the + sits in the top-left corner of a 24 px box. Stories: `components-icon--all-variants` 1280 light (`baseline/components/components-icon--all-variants-1280-light-wc-macos.png`), `components-icon--all-sizes` dark (`…/components-icon--all-sizes-1280-dark-wc-macos.png`), `components-icon--as-button` dark (`…/components-icon--as-button-1280-dark-wc-macos.png`), `components-icon--as-div` light, `--as-link` dark, `--default` dark. Level: shared component (Icon). Fix: give the SVG `viewBox="0 0 24 24"` with `width/height = size` (12/14/16/20) and `display:block`, and centre it in the wrapper with `inline-flex items-center justify-center`. Use one stroke style for every glyph (stroke 1.5, `currentColor`, no fill).
3. [major] Icon-button states fail WUI-HF-8 and HF-5. Icon `as-button` in dark theme is a light-grey (#e5e7eb-ish) square with a grey glyph, a hard-coded light fill on the dark theme. The Tooltip `multiple-tooltips` icon buttons are #1E2939 squares with a #4B5563 glyph (1.94:1) on a white light-theme canvas. The Tooltip `on-icon-button` story uses a third style (lighter glyph on slate). That is three rest styles for one control. Stories: `components-icon--as-button` dark, `common-tooltip--multiple-tooltips` light (`baseline/components/common-tooltip--multiple-tooltips-1280-light-wc-macos.png`), `common-tooltip--on-icon-button` dark (`…/common-tooltip--on-icon-button-1280-dark-wc-macos.png`). Level: shared component (`barIconButtonClass` not used). Fix: make every icon button use `barIconButtonClass` (transparent, `--text-secondary` glyph, `--surface-hover` on hover, 28 px box).
4. [major] Buttons are below the target size and their boundaries are not visible. SessionCard Stop/Cancel are 43×22 px, and their border #363943 on #0F131E is ≈1.6:1. Changes-sidebar Approve/Reject are ≈22 px tall, and the Reject border #151C2C on card #05070D is ≈1.15:1, so it reads as a text label. Comment is bare cyan text in a smaller, bolder face than its neighbours, so one row shows three button styles. This fails WUI-HF-7 (28 px primary) and WUI-HF-5. Stories: `components-sessioncard--active-with-three-activity-rows` dark (`baseline/components/components-sessioncard--active-with-three-activity-rows-1280-dark-wc-macos.png`), `changes-sidebar--manager-filter-shortcuts` dark (`…/changes-sidebar--manager-filter-shortcuts-1280-dark-wc-macos.png`). Level: shared component (Button: secondary/ghost variants). Fix: set button height to 28 px (`h-7 px-3 text-[13px]`). Give secondary buttons the `--border-interactive` boundary token raised to ≈#5a6f9c in dark and #7f8a9c in light. Make Comment a ghost button of the same height and size, with an underline or icon only if it stays a link.
5. [major] Tooltip trigger buttons are not themed and are inconsistent. `default`, `disabled`, `long-content`, `narrow-width`, `position-auto` and `with-delay` use a fixed slate-800 (#1E293B) fill in both themes. `position-*` use a cyan tint instead. In light `position-bottom`, cyan text on pale cyan is 1.51:1 and its border is 1.73:1. In light `disabled`, the label is #7C7C7C on #1E2939. No tooltip bubble is captured in any story, so tooltip size, 320 px width and popup edge (criterion 8) cannot be judged. Stories: `common-tooltip--position-bottom` light (`baseline/components/common-tooltip--position-bottom-1280-light-wc-macos.png`), `common-tooltip--default` light, `--disabled` light, `--position-left/right/top` dark, `--with-delay` dark, `--custom-content` dark (shows only the text "1.2KB - 42 lines" with no trigger affordance). Level: shared component (Tooltip stories + Button). Fix: use the app Button (secondary) for every trigger. Use `--brand` text only on a fill that gives ≥ 4.5:1 (light: cyan-700 text on cyan-50). Add a play/`open` arg so the captures show the bubble.
6. [major] TaskPhaseIndicator pending dots are not theme-aware. In light theme they are solid #1E2939 discs (14.7:1 on white), the heaviest marks in the strip, which outweigh the current phase. In dark theme they are #2C3747 on #05070D (1.67:1) and nearly vanish, along with their 6 px inner glyphs. The `simple` story renders nothing at all. Stories: `common-taskphaseindicator--all-phases` light (`baseline/components/common-taskphaseindicator--all-phases-1280-light-wc-macos.png`), `--research` light, `--implementation` light, `--planning` dark (`…/common-taskphaseindicator--planning-1280-dark-wc-macos.png`), `--review` dark, `--simple` dark (`…/common-taskphaseindicator--simple-1280-dark-wc-macos.png`, empty). Level: shared component (TaskPhaseIndicator). Fix: draw pending dots as a 1.5 px `--border-interactive` ring on transparent with a `--text-muted` glyph in both themes. Keep done = success tint and current = brand ring. Either fix or delete the `simple` story.
7. [major] Muted metadata fails WUI-HF-4 in dark theme across the group. The SessionCard date (#43587F on #0F131E) is ≈2.6:1. The Icon size labels (#455A82 on #030712) are 2.9:1. The changes-sidebar quote line, "more ▾" and section counts use the same muted token. The SessionCard date is also dimmer than "project · main", which inverts the hierarchy. Stories: `components-sessioncard--completed-session` dark (`baseline/components/components-sessioncard--completed-session-1280-dark-wc-macos.png`), `--failed-session` dark, `--active-with-one-activity-row` dark, `components-icon--all-sizes` dark, `changes-sidebar--manager-filter-shortcuts` dark. Level: token (`--text-muted`). Fix: set `--text-muted` to #8190b6 (dark) and #6b6b6b (light) as the brief specifies.
8. [major] The filter input does not read as an input. Its fill (#0E1628) is about 1.05:1 against the sidebar (#111A2E) and its outline is barely visible. There is no placeholder or search glyph, only a right-hand filter icon. Story: `changes-sidebar--manager-filter-shortcuts` dark (`baseline/components/changes-sidebar--manager-filter-shortcuts-1280-dark-wc-macos.png`). Level: shared component (filter input). Fix: add a 1 px `--border-interactive` (≥ 3:1) outline, brightening to `--brand` on focus. Use a leading search icon and a placeholder that names the action ("Filter requirements…").
9. [minor] SessionCard reserves a fixed activity block. With 0 or 1 activity rows, a 40–55 px empty band sits between the metadata and the row or buttons (`--active-with-one-activity-row`, `--long-prompt-truncated`, `--active-with-zero-activity-rows`). `--bound-to-an-account` keeps the same empty band without buttons. Level: shared component (SessionCard). Fix: let the activity list grow from 0 to 3 rows with no min-height. If layout stability in the list matters, reserve the space in the list container, not in each card.
10. [minor] SessionCard status glyphs and chips are inconsistent. Running is a green dot, Failed and Cancelled a red ×, and Completed a tiny muted-violet ✓ that is not success-coloured. Only Failed gets a left red accent bar, while Cancelled uses the same red as Failed. Chips are about 11 px on 22 px boxes, but the `Completed` chip has more horizontal padding than `Failed`. Activity-row bullets are a 3 px "◢" that reads as a stray pixel. Stories: `--completed-session` dark, `--failed-session` dark, `--cancelled-session` light, `--active-with-three-activity-rows` dark. Level: shared component (SessionCard status map). Fix: use one 14 px status glyph set from the status tokens (success ✓, error ×, neutral ⊘ for cancelled in `--text-secondary`). Apply the accent bar to all terminal states or to none. Use a 4 px round `--text-muted` dot as the bullet.
11. [minor] The font fallback breaks WUI-HF-3. Tooltip, SessionCard and changes-sidebar text renders in a Helvetica/Arial-like fallback rather than Manrope. The `!proposed` token and the metadata paths use mono correctly, but the TaskPhaseIndicator labels use mono for plain phase names. Level: token or story decorator (font loading in Storybook). Fix: load Manrope in `.storybook/preview-head.html` and set `font-family: var(--font-sans)` on the story root. Set the phase labels in sans.
12. [minor] Chips and tags are inconsistent in the changes sidebar. The PROPOSED tag is about 10 px uppercase at weight 500, below the 600 the brief requires for 10 px tags. The `!proposed` filter token is mono with a cyan border, while the PROPOSED tag in the card has no border, so the same concept has two looks. Story: `changes-sidebar--manager-filter-shortcuts` dark. Level: shared component (Chip/Tag). Fix: set tags to 11 px/500, or 10 px/600 uppercase, and give the filter token and the tag the same `--brand` tint and radius.
13. [minor] Story decorators use two dark backgrounds. Component boxes are #05070D–#08080C while the page is #030712, so faint rectangles show around each story (the tooltip and phase-indicator stories). Level: local (Storybook decorator). Fix: paint the decorator with `--surface-page` or `--surface-section`.

**Capture artifacts (not design findings):** In every light-theme capture the story sits on a dark canvas. In `changes-sidebar--manager-filter-shortcuts` the macOS traffic lights are drawn over the "Requirements" tab because the component story is pinned at the top-left. Neither is a design finding.

**Pass/fail:**

- WUI-HF-2: partial fail (10 px PROPOSED at 500 weight; SessionCard metadata ≈11 px OK).
- WUI-HF-4: fail (light SessionCard title ≈1:1; dark muted text 2.6–2.9:1; light cyan trigger 1.5:1).
- WUI-HF-5: fail (Reject border 1.15:1, Stop/Cancel 1.6:1, filter input ≈1.05:1, dark pending phase dots 1.67:1).
- WUI-HF-7: fail (buttons 22 px tall, icon-button box 24 px for primary actions).
- WUI-HF-8: fail (three different icon-button rest styles; hard-coded light fill in dark).
- WUI-HF-9: not assessable (no focus states captured).
- Criterion 7: fail (Reject and Comment are not recognisable as buttons, the filter is not recognisable as an input, light SessionCard has no title).
- Criterion 8: not assessable (no tooltip bubble rendered in any tooltip story).
- Window controls safe area: n/a for component stories (overlap in the filter-shortcuts story is a capture artifact).

**Top 3 fixes:**

1. Rebuild SessionCard, TaskPhaseIndicator and the Tooltip triggers on theme tokens (`--surface-card`, `--text-heading`, `--border-interactive`) with no fixed slate/gray utilities, which fixes the invisible light title and the heavy light dots.
2. Fix the Icon component's viewBox, sizing and centring, and route every icon button through `barIconButtonClass` at 28 px.
3. Define one Button scale (28 px; primary/secondary/ghost) with a ≥ 3:1 secondary boundary, and use it for Stop/Cancel, Approve/Reject/Comment and the tooltip triggers. Raise `--text-muted` per the brief.

**Cross-cutting notes:**

- Hard-coded Tailwind slate/gray fills (`bg-gray-800`, `bg-slate-800`, `bg-gray-200`) likely break light theme wherever older components are reused (status cards, popover triggers).
- `--text-muted` dark #475c85 fails everywhere metadata appears (feed, sidebars, popups).
- `--border-interactive` is too weak for secondary buttons and inputs on every surface.
- The Icon viewBox/sizing bug will clip `book`/`cpu`/`folder` glyphs wherever they are used in the shell (left sidebar, menus).
- Storybook does not load Manrope, so every component review is judged against a fallback face; fix it before the next capture round.
- The Tooltip stories never open the bubble, so popup consistency (criterion 8) has no component-level baseline.

### components (part 2 of 2) — pie rings, avatars/model marks, buttons and icon buttons, inputs, chips

**Rating:** 5/10. The shell pieces (top bar, status bar, sidebar) mostly hang together, but the older task-details components (SessionCard, MilestoneProgressBar, ContextWindowIndicator, compact TaskCard) use their own chip, button, ring and status-mark styles, with low-contrast fills and undersized targets, so they look like a different product.

**Findings** (most severe first; severity = blocker | major | minor):

1. [major] Status chips (tinted fill + 1 px border, ~11 px text): text contrast fails in light, and "Provisioning" looks the same as "Running". In light, "Running" is green ~#34d399 on a pale-mint fill, about 1.8:1 (WUI-HF-4). "Provisioning" uses the same green chip and the same green dot as "Running", so state is shown by the word alone. Stories: `task-feed-taskcard--compact-running` 1280 light (`baseline/components/task-feed-taskcard--compact-running-1280-light-wc-macos.png`), `components-sessioncard--provisioning-session` 1280 dark (`baseline/components/components-sessioncard--provisioning-session-1280-dark-wc-macos.png`), `components-sessioncard--mixed-activity-types` 1280 dark (`baseline/components/components-sessioncard--mixed-activity-types-1280-dark-wc-macos.png`). Level: shared component (status chip / badge). Fix: build one `.chip-status` from `--status-*`, with text set to the 700 tone in light (e.g. green-700 #15803d, yellow-700 #a16207) on a 10 % tint. Give provisioning/starting the `--status-active` (cyan) tone and the "starting" ring from ProgressDot.

2. [major] Text buttons (Stop / Cancel / Go): ~22 px tall, which is under the 28 px a primary control needs (WUI-HF-7). Their states also differ between components. In SessionCard they are bordered 22 px pills. In the compact TaskCard, "Stop" is a near-invisible ghost label (~#c8c8c8 on white, ~1.6:1) with no boundary, so it looks disabled. In the InstructionsCard, "Go" is green text on a pale-green fill, ~2:1. In SessionCard, "Stop" and "Cancel" sit side by side with the same weight and no primary/destructive distinction, even on Queued/Provisioning cards, where "Stop" makes no sense. Stories: `components-sessioncard--*` (all with buttons, e.g. `baseline/components/components-sessioncard--paused-session-1280-light-wc-macos.png`), `task-feed-taskcard--compact-running` 1280 light, `task-details-instructionscard--full-featured-session` 1280 light (`baseline/components/task-details-instructionscard--full-featured-session-1280-light-wc-macos.png`). Level: shared component (Button). Fix: one `Button` with `size="sm"` (28 px tall, 13 px text, `--border-interactive` at the WUI-HF-5 reference #5a6f9c / #7f8a9c) and variants secondary / destructive / primary. Make Go a solid `--status-success` / brand fill with `--text-inverse`. Make the TaskCard Stop the same secondary button.

3. [major] Avatars / model marks: letters are ~7–8 px, which breaks the 10 px floor (WUI-HF-2). Letter-on-tint contrast fails in light. One concept also has three styles. In light, "R" (green on pale green) and "M" (pink on pale pink) are about 1.5–2:1. "Y" (orange on peach) is about 2:1. In the dark top bar, "I" is an outlined ring and "M" is a filled disc. Breadcrumb avatars overlap so tightly (~6 px step) that individual leaves are hard to target (WUI-HF-7: a 24 px circle holds several targets). Stories: `shell-top-bar--task-page-six-agents` 1280 light (`baseline/components/shell-top-bar--task-page-six-agents-1280-light-wc-macos.png`), `shell-top-bar--task-page` 1280 dark (`baseline/components/shell-top-bar--task-page-1280-dark-wc-macos.png`), `task-details-sessionbreadcrumbs--with-active-agents` 1280 dark (`baseline/components/task-details-sessionbreadcrumbs--with-active-agents-1280-dark-wc-macos.png`), `home-conversation-turn--yours` 1280 light (`baseline/components/home-conversation-turn--yours-1280-light-wc-macos.png`), `home-conversation-turn--manager` 1280 dark (`baseline/components/home-conversation-turn--manager-1280-dark-wc-macos.png`). Level: shared component (Avatar). Fix: one `Avatar` at 20 px (bar/breadcrumb) and 24 px (feed), with a 10–11 px 600-weight letter. In light, use a solid mid-tone fill (e.g. the hue at 600) with white text, ≥ 4.5:1. Mark the focused agent with a 2 px ring, not a different fill style. In stacks, use a ≥ 12 px step plus a 2 px surface-colour gap ring.

4. [major] Pie rings / ContextWindowIndicator: the percentage label sits inside the ring in the status colour on a hard-coded white box, so it fails contrast in both stories. Amber "70%" is ~2:1 and green "30%"/"0%" is ~2.3:1 (WUI-HF-4). The ring track flips between near-black (light stories) and near-invisible lavender (dark stories) because the wrapper does not follow the theme. "Expanded tooltip" is byte-identical to "low usage" (same sha256), so the tooltip state is never shown. At 0 %, a stray round-cap dot sits at 12 o'clock. Stories: `components-taskdetails-contextwindowindicator--*` (`baseline/components/components-taskdetails-contextwindowindicator--medium-usage-1280-dark-wc-macos.png`, `...--zero-usage-1280-dark-wc-macos.png`, `...--expanded-tooltip-1280-light-wc-macos.png`, `...--low-usage-1280-light-wc-macos.png`). Level: shared component (ContextWindowIndicator + story decorator). Fix: put the label in `--text-secondary` (keep colour on the arc only). Use a `--ring-track` token (dark ≈ white 12 %, light ≈ black 10 %). Use `stroke-linecap: butt` or hide the arc at 0. Give the tooltip story a `play` function that opens the tooltip. Use `--surface-section` in the decorator instead of `bg-white`.

5. [major] ProgressDot (the shared status ring): "idle" and "done" render the same grey ring at every percentage, so the two states cannot be told apart (WUI-HF-6). The 0–25 % 10 px rings have a track that is almost invisible on the dark surface, so a sidebar row at 0 % looks like it has no status mark. Stories: `components-taskdetails-progressdot--all-states` 1280 dark (`baseline/components/components-taskdetails-progressdot--all-states-1280-dark-wc-macos.png`), `components-workspacesidebar--default` 1280 dark (`baseline/components/components-workspacesidebar--default-1280-dark-wc-macos.png`, "fleet-capacity" and "Fleet capacity" rows). Level: shared component (ProgressDot). Fix: draw done as a filled disc with a check (or a solid `--status-success` ring) and idle as a dashed/hollow `--status-neutral` ring. Raise the track to ≥ 1.5:1 against `--surface-section` (e.g. the status colour at 30 % instead of ~15 %).

6. [major] Status marks on SessionCard: each state uses a different glyph type. Running/provisioning use an 8 px green dot. Queued uses a smaller yellow text bullet "•", which shifts the title 6 px right. Paused (⏸️) and Stopping (⏹️) use colour emoji. Elsewhere the app uses ProgressDot rings for the same states. Stories: `components-sessioncard--queued-session` 1280 dark (`baseline/components/components-sessioncard--queued-session-1280-dark-wc-macos.png`), `--paused-session` 1280 light, `--stopping-session` 1280 light (`baseline/components/components-sessioncard--stopping-session-1280-light-wc-macos.png`). Level: shared component (SessionCard should use ProgressDot). Fix: replace the dot, bullet and emoji with `ProgressDot` at 12 px in a fixed 16 px slot so titles always align.

7. [major] Inputs: affordance is weak in dark. In WorkspaceSidebar, the "Filter branches…" box and the top-bar search box rely on a fill that is ~1.1:1 against `--surface-section`, and their placeholders are ~2.6:1 muted blue (WUI-HF-4, WUI-HF-5, criterion 7). The light top-bar search has a visible outline, so the themes disagree. In the InstructionsCard, the prompt area has no boundary at all (only a hairline above the toolbar), and the prose prompt is set in mono (WUI-HF-3). Stories: `components-workspacesidebar--default` 1280 dark, `shell-top-bar--task-page` 1280 dark vs `--task-page-six-agents` 1280 light, `task-details-instructionscard--full-featured-session` 1280 light. Level: token (`--surface-input`, `--border-interactive`, `--text-muted`). Fix: in dark, use `--surface-input` ≈ #0b1222 with a 1 px `--border-interactive` #5a6f9c. Set placeholder to the new muted #8190b6 (light #6b6b6b). Set the prompt textarea in the sans family at 14 px.

8. [minor] Model chip in the InstructionsCard ("− 1 + Claude Opus 4.6 ×"): the −/+/× glyphs are ~8 px marks with ~12 px hit boxes packed together (WUI-HF-7). The whole chip is mono, so the model name reads as code, while the identical role elsewhere (the "claude-code (x1)" meta in SessionCard) is sans. The "≡" icon button next to Go is a ~10 px muted glyph that does not look clickable. Story: `task-details-instructionscard--full-featured-session` 1280 light. Level: shared component (agent/model chip). Fix: put the stepper in a 24 px segmented control (`--border-interactive`), set the model name in sans 12–13 px, make × a 20 px icon button with a 24 px hit area, and make "≡" a `barIconButtonClass` 28 px button.

9. [minor] Icon buttons in the top bar (dark): share and code glyphs rest at ~#475c85 (~2.6:1), while the hamburger and left-sidebar toggle rest lighter, so buttons in one group differ at rest (WUI-HF-8). The `Ctrl K` kbd inside search is ~2:1. Story: `shell-top-bar--task-page` 1280 dark. Level: shared component (`barIconButtonClass`). Fix: put every bar icon button on `barIconButtonClass` (rest `--text-secondary`), and set kbd text to `--text-secondary` on `--surface-elevated`.

10. [minor] MilestoneProgressBar: the compact bar does not match the detail view or the status palette. The completed bar is cyan, while the detail marks done milestones green. "Blocked" shows a normal cyan bar with no red or icon. The "empty" compact story is an empty framed box with no text, while the detail-empty story has "No milestone data available.". The track is ~1.1:1 against the card. The detail panel spills ~80 px outside its story frame (double nested frame). The "→" glyph indents the in-progress title 6 px more than "✓"/"○" rows. Stories: `components-taskdetails-milestoneprogressbar--fully-completed` 1280 light, `--blocked-milestone` 1280 dark (`baseline/components/components-taskdetails-milestoneprogressbar--blocked-milestone-1280-dark-wc-macos.png`), `--empty` 1280 dark, `--detail-partial-progress` 1280 light (`baseline/components/components-taskdetails-milestoneprogressbar--detail-partial-progress-1280-light-wc-macos.png`). Level: shared component. Fix: fill from `--status-success` (done) / `--status-error` (blocked) / `--brand-primary` (in progress). Give the track `--ring-track`. Render the empty-state copy. Fix the story width or the panel's `w-` class. Put status glyphs in a fixed 12 px slot.

11. [minor] SessionCard layout: a reserved activity area leaves a 40–60 px empty band in Provisioning, Queued and Rate-limit cards, and a ~30 px gap above the single activity line in Feature-branch and Stopping. Activity bullets are 2–3 px blue specks sitting on the baseline. In the rate-limit card, an orphan "·" separator ends the second meta line, and "waiting on …" is bold cyan that no other component uses for warning/waiting. Stories: `components-sessioncard--waiting-out-a-rate-limit-after-a-switch` 1280 dark (`baseline/components/components-sessioncard--waiting-out-a-rate-limit-after-a-switch-1280-dark-wc-macos.png`), `--provisioning-session`, `--queued-session`, `--session-on-feature-branch` 1280 light. Level: local (SessionCard). Fix: size the activity block to its content (no min-height), use a 4 px `--text-muted` dot centred on the x-height, join separators only between present items, and set the waiting line in the `--status-warning` text tone at 400 weight.

12. [minor] Muted metadata in dark misses AA: SessionCard timestamps and the "company-a-backup (from …)" line, the sidebar "CONVERSATIONS / ACTIVE BRANCHES" labels, "fork-a1" next to "Manager", and the breadcrumb story hint all use the ~#475c85 muted token, ~2.6:1 (WUI-HF-4). Stories: most dark stories above. Level: token (`--text-muted`). Fix: set dark `--text-muted` to #8190b6, as the brief already lists.

13. [minor] Compact TaskCard "Implementation" phase chip: there are stray yellow pixels at all four corners (an outline or ring clipped by the radius), and the progress bar has no visible track. Story: `task-feed-taskcard--compact-running` 1280 light (`baseline/components/task-feed-taskcard--compact-running-1280-light-wc-macos.png`). Level: local. Fix: remove the extra ring/outline on the chip (or set `outline-offset: 0` with the same radius), and give the bar a `--ring-track` background.

14. [minor] SessionCard in "light" captures: the title is dark text on the dark card fill and is effectively invisible, while the meta lines stay light. This points to one colour inside the card being hard-coded rather than token-driven. Re-check after fixing the capture canvas (see artifact note). Stories: `components-sessioncard--multiple-file-edits` / `--paused-session` / `--session-on-feature-branch` / `--stopping-session` 1280 light. Level: shared component (SessionCard). Fix: use `bg-surface-card` / `text-heading` tokens throughout the card.

**Capture artifacts (not design findings).** Most light component stories render on the dark canvas, and SessionCard and MilestoneProgressBar keep dark surfaces in light, so light-theme consistency could only be judged for the top bar, status bar, InstructionsCard, conversation turn and compact TaskCard. ContextWindowIndicator dark stories sit on a white box. The traffic lights do not collide with any centred component story. They do overlap a real UI element in `components-workspacesidebar--default` 1280 dark (they sit on top of the "New Conversation" button, because the story places the sidebar at the window's top-left without the shell's safe area). This is benign in production only if the shell reserves the top-left (WUI-SH-9); `shell-top-bar--*` does reserve it correctly.

**Pass/fail:** WUI-HF-2 fail (avatar letters ~7–8 px, chip glyphs ~8 px), WUI-HF-4 fail (light status chips ~1.8:1, ring labels ~2:1, dark muted ~2.6:1, Go ~2:1), WUI-HF-5 fail (dark input fills ~1.1:1, ring/bar tracks), WUI-HF-7 fail (22 px Stop/Cancel/Go, model chip −/+/×, overlapping avatar stack), WUI-HF-8 partial (top-bar share/code rest darker than siblings), WUI-HF-9 not observable (no focus states captured), criterion 7 fail (TaskCard Stop looks disabled, prompt area has no input boundary, "≡" not recognizable), criterion 8 not applicable (no popups open; the expanded-tooltip story does not render its tooltip), window controls safe area pass in `shell-top-bar--*`, fail in the sidebar-only story (see artifact note).

**Top 3 fixes:**

1. One `StatusChip` + `ProgressDot` vocabulary. Chips get text from status 700 tones in light and 10 % tints. Use ProgressDot everywhere a status mark appears (SessionCard dot/bullet/emoji). Give done and idle distinct shapes. Add a `--ring-track` token (dark white/12 %, light black/10 %) for rings and milestone bars.
2. One `Button` (`sm` = 28 px, 13 px, `--border-interactive` #5a6f9c / #7f8a9c) with secondary / destructive / primary variants. Apply it to SessionCard Stop/Cancel, TaskCard Stop and InstructionsCard Go. Make Go a solid fill with `--text-inverse`.
3. One `Avatar` (20 / 24 px, 10–11 px 600 letter, solid 600-tone fill + white text in light, 2 px ring for focus, ≥ 12 px stack step). Raise dark `--text-muted` to #8190b6 and `--surface-input` + `--border-interactive` so inputs read as inputs.

**Cross-cutting notes:**

- Dark `--text-muted` (#475c85) fails AA on every dark surface here; one token fix sweeps it.
- Status-colour text on tinted fills (chips, ring labels, Go) fails in light app-wide; text needs a darker status tone set separate from fill tones.
- There is no shared track token: pie rings, ProgressDot and milestone bars each choose their own track and are nearly invisible in dark.
- Avatars are re-implemented per surface (top bar, breadcrumb, feed turn); expect the same drift in the Manager popup and sidebars.
- Story decorators hard-code `bg-white` or the dark canvas, which blocks light-theme review of the components group; fix the decorators before round 2.
- The ContextWindowIndicator expanded-tooltip story does not open its tooltip, so tooltip styling (12 px, 320 px max) is unreviewed.

<details><summary>Captures reviewed (74)</summary>

| Story                                                                   | Width | Theme | SHA-256                                                            |
| ----------------------------------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `changes-sidebar--manager-filter-shortcuts`                             | 1280  | dark  | `16cdb765839c728ddcc5018442fac4f3e3376c5791b61c330ceb69e460c056fc` |
| `common-taskphaseindicator--all-phases`                                 | 1280  | light | `b72e92638ee11864b7c3c3a2c88e6599b428a7902615b471915c7aa4a0ed38a2` |
| `common-taskphaseindicator--complete`                                   | 1280  | light | `95ab38d05214ef4bb977ec490c96207d70ac55201e5975ebe5a15ea237ee1a3e` |
| `common-taskphaseindicator--implementation`                             | 1280  | light | `cabab7da4fabd6662524e749a3bfa75c2e6f618a1ca6237c32c9c52b207e7541` |
| `common-taskphaseindicator--planning`                                   | 1280  | dark  | `0dcea50ff90ccb37371a37a31b934f35826079f1bf6ca22f882957ab9e001c65` |
| `common-taskphaseindicator--research`                                   | 1280  | light | `8ab06ab5f87ad1f33131f596b28b767214137180abd3744ed6c67a986a964433` |
| `common-taskphaseindicator--review`                                     | 1280  | dark  | `52448b77d7f22f20632b76ee06cc39ab0d5e2f01231ec10c5e759bee73a16eda` |
| `common-taskphaseindicator--simple`                                     | 1280  | dark  | `7f3b4fcc0d3fab41a7e13e47bbf7bb0a04f1d55ef2a72925982be6c0d796700a` |
| `common-tooltip--custom-content`                                        | 1280  | dark  | `dc73ac24d161b1f4c5c92d85756fb64a98f8942f1016cf6af07830547612acb1` |
| `common-tooltip--default`                                               | 1280  | light | `83b3ee9cc516b04798ec3c2386c49bf2d2ae4cdd89c0e417f9c048b2567c5572` |
| `common-tooltip--disabled`                                              | 1280  | light | `8aa07dfa96fc0ae2121bc1a24ac98d6e0fe506e17cfd6e1c8e0fd6e2e842b444` |
| `common-tooltip--long-content`                                          | 1280  | dark  | `b660010608e3cf570e9d0f7cc1aebaa19011a3b2bb8ce591084bb4832728893f` |
| `common-tooltip--multiple-tooltips`                                     | 1280  | light | `2dbc14ad1f0376643009fc3acf8cd7c1723ffdf9cdd742c45333112e97fa5ea4` |
| `common-tooltip--narrow-width`                                          | 1280  | light | `9a58c3353dba34288a4b786fea083e3c963763535d2ec15f817239da336bafde` |
| `common-tooltip--on-icon-button`                                        | 1280  | dark  | `946526edf30e369ac86b4bb3f2387008cce151479d4e5b5c7ff0b215cba4c1bc` |
| `common-tooltip--position-auto`                                         | 1280  | light | `4bbffa636468c1b6130e35378ec020b8c571259cacd9b99e7b2fec799ad9776b` |
| `common-tooltip--position-bottom`                                       | 1280  | light | `126bb36ec5efb83ce54d25700a1720ff1697a208bc447b948a1e2a4c2622676b` |
| `common-tooltip--position-left`                                         | 1280  | dark  | `c71a331a87d16e95c34f99319232814e0c494fd47fbffe94d4c7dacb5ab8756a` |
| `common-tooltip--position-right`                                        | 1280  | dark  | `71660bfeab21f0c9dc100fe7670cc2af8463dc4c7945f1098775dd895cc522ff` |
| `common-tooltip--position-top`                                          | 1280  | dark  | `4778d118859f1ef0f5334dd0678244cc879bb2475cc67a3659efd4af5ee8e3c6` |
| `common-tooltip--with-delay`                                            | 1280  | dark  | `93f7dde0fa570481ef9931bcc6d18321b8a381726357982745c320025ebcd4ae` |
| `components-icon--all-sizes`                                            | 1280  | dark  | `4413695837ae0a06ee41ab36c342e7edc7717768d68fef393506172d777381b0` |
| `components-icon--all-variants`                                         | 1280  | light | `4a5a4a4e024f42a2711dbadabdc5f37aa447bc3660baf0011e67cf48ae77cbd5` |
| `components-icon--as-button`                                            | 1280  | dark  | `758702933165e0ebb052b8ce20b2c312181f6989fa1964b5559e67eb578d0ea2` |
| `components-icon--as-div`                                               | 1280  | light | `ba4d466d1778d24074747c5807a52f0af8667e2391457cf3c992048f1f2fe4ea` |
| `components-icon--as-link`                                              | 1280  | dark  | `95fd332dabbf4d6e113af215560833e2e62a5da5f422d11ec4e2482ee3e8c3eb` |
| `components-icon--default`                                              | 1280  | dark  | `aceef45e853180c022f3aa664d4542ae70239237b14e9f87bfae63eb03d6d8de` |
| `components-sessioncard--active-with-completed-tool`                    | 1280  | light | `d154fe2fd2cadfd8e5f0bbe08d21da6ed8b72ece81dfc977a109f7f4493ac9cf` |
| `components-sessioncard--active-with-one-activity-row`                  | 1280  | dark  | `f90d7bb2b809e454035e9e6415410c2d279295f7f609f8d4e9585f6c02350805` |
| `components-sessioncard--active-with-three-activity-rows`               | 1280  | dark  | `5db898749da02b56e4c02745e194ad2ce68597e446ef6c5c7729f320466992a4` |
| `components-sessioncard--active-with-two-activity-rows`                 | 1280  | light | `dc367921133dbac73ae7bd9547978ef96003c8ce7060747ab3fd1fc29ee15279` |
| `components-sessioncard--active-with-zero-activity-rows`                | 1280  | light | `f8a78a61b923bd56cf8f5783b339f289aecbb3856bd39af27e141113ccdfa46c` |
| `components-sessioncard--bound-to-an-account`                           | 1280  | light | `304677286281fb8bfceded568995dd4f2cdb8ace5b318d47c4ae41cd28542458` |
| `components-sessioncard--cancelled-session`                             | 1280  | light | `cc1f8ce23cc86918dd60784989a9c7b179d3d7d107d21990a2e4024da7cdae1b` |
| `components-sessioncard--completed-session`                             | 1280  | dark  | `2b2eca0516eb2caf3c00383bd553604c7029ffbae3e0e721cfb17575e265ddb8` |
| `components-sessioncard--failed-session`                                | 1280  | dark  | `1c66387eadb7fbae5f394bc76f17b2598726ec1697aabc19e9f3c955ef99b9ae` |
| `components-sessioncard--long-prompt-truncated`                         | 1280  | light | `a7aadfbed096913253261e843e0b49ed149178cc2b6dc5f368f33a928abff238` |
| `components-sessioncard--mixed-activity-types`                          | 1280  | dark  | `e1eecaea9c7f1d7f36f9ab21aa9efd8674e75baf9d0d8ce762722ed9a6baf1c0` |
| `components-sessioncard--multiple-file-edits`                           | 1280  | light | `9d3095947ae4e1e04c3e08066a8aa9dadd40e963951c2988e22da184f58f9973` |
| `components-sessioncard--multiple-thinking-events`                      | 1280  | dark  | `115c59e0abdfe5ae3e3b08dcfba80a3dc009b12413d229d4696de522a6cba59a` |
| `components-sessioncard--paused-session`                                | 1280  | light | `48037da83ffe1a0bded1294cebf7985ca1504a2086dd4f1c4471d76848b6954b` |
| `components-sessioncard--provisioning-session`                          | 1280  | dark  | `4749729e4eb55300ba0e4f483c76c1c054b87a65712379a22734b0b4f2ec918b` |
| `components-sessioncard--queued-session`                                | 1280  | dark  | `691c951a959760924078c9b144308ee9977182c71f61a41640817bb4e5a94de8` |
| `components-sessioncard--session-on-feature-branch`                     | 1280  | light | `7d948636af8362babddb71740ba7e2a2fd61b9f40562120a043b443c0555d9b5` |
| `components-sessioncard--session-with-long-file-path`                   | 1280  | dark  | `6f29349983916e8ba175ddfd8b09319b9820dae42bbd9ef2a3407794bfc8c195` |
| `components-sessioncard--stopping-session`                              | 1280  | light | `d65cb1aeca29f32d465987886499244eb687931b45f1fcf38f4e8dfb9b0e2b6e` |
| `components-sessioncard--waiting-out-a-rate-limit-after-a-switch`       | 1280  | dark  | `4f8761b0df1cd57647717b8671345cb26d14d21687c209b8bc15d5dc3349a76b` |
| `components-taskdetails-contextwindowindicator--expanded-tooltip`       | 1280  | light | `7f291b92134aa1b26fbf5134719a88ba60085a95d313acb4c9a52e6586d0d176` |
| `components-taskdetails-contextwindowindicator--full-usage`             | 1280  | light | `238d18c8a4009e24cad02fc1312fe51349468236175cca7736119d6339fb042a` |
| `components-taskdetails-contextwindowindicator--high-usage`             | 1280  | light | `1d45081fa4bd8f21d178ab9eddd3c7cd8a195058d4a18df914b14712fc89240c` |
| `components-taskdetails-contextwindowindicator--low-usage`              | 1280  | light | `7f291b92134aa1b26fbf5134719a88ba60085a95d313acb4c9a52e6586d0d176` |
| `components-taskdetails-contextwindowindicator--medium-usage`           | 1280  | dark  | `1c8edf1025728bb4a772ad9df17e18279d7f9409c909ece5b40b880faaf96766` |
| `components-taskdetails-contextwindowindicator--zero-usage`             | 1280  | dark  | `51d34c15aaf64a12535a884915ef3965cb1991c086d1e94f9bff31d11ea1343a` |
| `components-taskdetails-milestoneprogressbar--blocked-milestone`        | 1280  | dark  | `175cf2b5fbadcb776ecd2578fed9306be4040571807b42e8b0b729e230797eb2` |
| `components-taskdetails-milestoneprogressbar--detail-blocked-milestone` | 1280  | dark  | `a7651c0d76e0197b87e48c7f77722a55bf0e15df7ed4097b34dbbdedb1d1111c` |
| `components-taskdetails-milestoneprogressbar--detail-empty`             | 1280  | light | `5c9ffb9eb869f7076b5b4b01241ec225812e516cc7dd2b17d0ab04903bee6b62` |
| `components-taskdetails-milestoneprogressbar--detail-fully-completed`   | 1280  | light | `4ea5f3445e175c53f10f10eaf3cec1de080f400b897c034c9d61d0da8bb2dca0` |
| `components-taskdetails-milestoneprogressbar--detail-partial-progress`  | 1280  | light | `eebfb9637d858876a07a0f34e5cf696a02cc7cf53d20eae5391990b3d8402ecb` |
| `components-taskdetails-milestoneprogressbar--detail-single-milestone`  | 1280  | dark  | `cada6c10705cbca3c13710ce47748a632a8af3295b515dc2deddbc81b760a34b` |
| `components-taskdetails-milestoneprogressbar--empty`                    | 1280  | dark  | `0e92df1a911491e4b8d3b7e4a528cf33791050f32902f4aeff6e28ae5e2aed87` |
| `components-taskdetails-milestoneprogressbar--fully-completed`          | 1280  | light | `e5b3285ac5e15efb51f93d2784c5bd06d23094566f4957b09529100d27b82667` |
| `components-taskdetails-milestoneprogressbar--partial-progress`         | 1280  | dark  | `f4cc8135fb6108bf2b1755b09d800dddf6f5c1fe083c398f8e0423e769f543bb` |
| `components-taskdetails-milestoneprogressbar--single-milestone`         | 1280  | light | `f7005601f2ad9b09263df219e7df01c137328f7341695e4b286dd37aa5c143bd` |
| `components-taskdetails-progressdot--all-states`                        | 1280  | dark  | `9c47a8385b0865c68f08da9565f06c8e6cd6487545a2d9e677fc5a0951f499a4` |
| `components-taskdetails-progressdot--default`                           | 1280  | light | `edd1f966081fae5612310889e351d85ecb014f15fd48a7f8da0a92ed41fd7ea8` |
| `components-workspacesidebar--default`                                  | 1280  | dark  | `68292a46103d03a38add4632e8daa6d94398fa4ae16e8c96d761a6b48ab4d8ef` |
| `home-conversation-turn--manager`                                       | 1280  | dark  | `1b029bf9ec0726c17314658d126a1a67294457914c86b114f27a5c46c78ba8ae` |
| `home-conversation-turn--yours`                                         | 1280  | light | `ddcbac36886a73ef290cedf6918baa730afe30644e0555c1d607a85009c221f9` |
| `shell-top-bar--status-bar-row`                                         | 1280  | light | `1ceacef2fb080a2cc72bf3165f40d2cfae271d2a788b2e0f502cca2fc0225158` |
| `shell-top-bar--task-page`                                              | 1280  | dark  | `177136fadaccb59f139a3cded315970324ceace33a062c4f7bb6823597c66ac8` |
| `shell-top-bar--task-page-six-agents`                                   | 1280  | light | `bf77c4c8a497c7d5aaad4014fe1505bdec1af15a3f1af83e04d405c0c14a5bd6` |
| `task-details-instructionscard--full-featured-session`                  | 1280  | light | `bce12167180eb7d89b4cf9ebc6402541ce70013af7c52e32d172659217341a29` |
| `task-details-sessionbreadcrumbs--with-active-agents`                   | 1280  | dark  | `60f2eb1fc6eae7f61e09632a72915f826725c95bb530441dbf7466ab7aa02825` |
| `task-feed-taskcard--compact-running`                                   | 1280  | light | `e388a2afd95d0495f63b335307f1b9cd1d993c797abc775d6a3c66f17348ec06` |

</details>

## `themes`

Briefs: (WebUI-Design-Brief.md; ../Theme-Dark-NeonCyan.md, ../Theme-Light-Figma.md).

**Group rating:** 4/10

### Themes (dark NeonCyan vs light Figma, 10 stories x 2 at 1600)

**Rating:** 4/10 — dark is the "finished" theme and light is a token re-skin with several components hard-coding dark/cyan values, so whole controls vanish or turn illegible in light (and a few in dark); only `pages-workspace-index--issues` and `pages-settings--default` reach parity.

Base path for PNGs below: `baseline/themes/` (file = `<story>-1600-<theme>-wc-macos.png`).

**Findings** (most severe first):

1. [blocker] Diff added-line rows in light: the added-line fill stays the dark-theme green (#193223) while syntax tokens switch to light-theme colours (#6F42C1 ≈ 2.2:1, #2F354C ≈ 1.3:1, strings/punctuation essentially invisible). Code in added hunks cannot be read; WUI-HF-4, criterion 12. Stories: `pages-taskdetails--recorded-claude-code-gui` 1600 light (`…recorded-claude-code-gui-1600-light-wc-macos.png`), `pages-taskdetails--review-code` 1600 light (`…review-code-1600-light-wc-macos.png`). The "N files changed +x -y" summary bar also stays black (#000) in light. Level: shared component (diff viewer, likely hard-coded dark Shiki/diff palette). Fix: add `--diff-add-bg` / `--diff-del-bg` / `--diff-gutter-add` tokens (light: #e6ffec / #ffebe9 / #2da44e like GitHub), and pick the Shiki theme by `data-theme`; give the summary bar `bg-[var(--surface-inset)]`.

2. [blocker] Dashboard task cards in light lose their controls: Stop/Cancel render ≈ #dde0e5 on white (≈ 1.3:1) with no border or fill, the agent label "claude-code (x1)" renders white-on-white (invisible), the first activity line ("Thoughts: Analyzing…") is washed out, and the cards themselves have no border or fill (only the Paused card has one). The dark theme shows bordered cards and bordered Stop/Cancel buttons. WUI-HF-4, WUI-HF-5, criterion 7. Stories: `pages-dashboard--default` 1600 light vs dark. Level: shared component (task card; looks like `text-white`/`text-white/xx` and `border-white/[..]` utilities that only work on dark). Fix: replace them with `text-[var(--text-secondary)]`, `border-[var(--border-interactive)]` and `bg-[var(--surface-card)]`, and give the card `border-[var(--border-default)]` in both themes.

3. [blocker] Selected segment labels disappear in the light Share popup: "Share the session" and "View only" render as empty cyan pills (the label colour equals the fill). Stories: `pages-taskdetails--share-menu-open` 1600 light (`…share-menu-open-1600-light-wc-macos.png`); in dark the labels read fine. Level: shared component (segmented control, selected state). Fix: selected segment = `bg-[var(--brand-light)] text-[var(--brand-primary)] border-[var(--brand-primary)]`, and never set the label to the brand-glow/cyan literal.

4. [major] Cyan literals leak into light. Light brand is #2881ff, but the light captures still show dark-theme cyan in several places: the session title in the top bar (#53EAFD on white ≈ 1.5:1), "PROPOSED" chips (≈ 1.3:1), the borders of the approval cards, the Copy link button, the share icon's active ring, the GUI mode chip and the running pie. The title is the page's main heading and is nearly unreadable. Stories: `pages-taskdetails--default`, `--review-code`, `--share-menu-open`, `--feedback-custom-form`, `--recorded-claude-code-gui`, `pages-home--conversation`, all 1600 light. Level: token (cyan used as a raw colour such as `text-cyan-300`/`#8ff5ff` instead of `--brand-primary`). Fix: grep for `cyan-` and `#8ff5ff`/`143,245,255` in components and map them to `--brand-primary`/`--brand-light`. Use `--text-heading` for the title, and keep brand colour on the title only if it reaches ≥ 4.5:1 (#1a66d9 in light).

5. [major] The light brand text tint is too pale. "New Conversation" (#7EB3FF on white ≈ 2.3:1), the "Approve" outline-button text, "Comment" links, the "Added"/"Modified" diff chips and the "Question" chips (yellow on yellow, ≈ 1.6:1) all fail WUI-HF-4. Stories: `pages-home--conversation`, `pages-taskdetails--default` and `--review-code`, 1600 light. Level: token. Fix: add a light-only `--brand-text: #1d5fd1` (≥ 5:1 on white) for brand-coloured text. Status chips need text tones from the 700 range (`--status-warning-text: #a16207`, success #15803d), with the 600 tones kept for fills only.

6. [major] Primary button labels fail AA in both themes. Dark "Approve" on the device page is white on #8FF5FF (≈ 1.1:1, effectively invisible), and light "Approve" is white on #2881ff (≈ 3.6:1). Stories: `pages-auth-deviceverification--default` 1600 dark and light. Level: shared component (primary button). Fix: primary button text = `--text-inverse` (#05070d in dark, which gives ≈ 16:1). For light, darken the fill to `--brand-hover` #0044ff or #1d5fd1 so white text reaches ≥ 4.5:1.

7. [major] The custom question form isn't themed. In dark, the embedded form is a bright white iframe inside the navy card (jarring), and it is clipped at "Legacy" so the Comment field and "Send the policy" button are hidden. In light, the surrounding card is the dark navy fill and the iframe stretches to the window bottom, covering the composer; the "Full screen" link is missing. The two themes lay out differently. Stories: `pages-taskdetails--feedback-custom-form` 1600 dark and light. Level: shared component (feedback card / custom-form frame). Fix: give the card `bg-[var(--surface-popup)] border-[var(--border-popup)]` and inject the theme tokens (or `color-scheme`) into the iframe. Use one height rule in both themes (fit content up to 60 vh, then scroll inside), with "Full screen" always shown.

8. [major] Composer icon buttons have different state sets in each theme. In dark, attach, mic and the list button are 32 px bordered squares; in light they are bare glyphs with no boundary. Light "Go" is a grey box, dark "Go" a dim navy box; neither looks like a primary action. WUI-HF-8, criterion 7. Stories: `pages-taskdetails--default`, `--recorded-claude-code-gui`, `pages-home--conversation`, 1600 both themes. Level: shared component (`barIconButtonClass`). Fix: one class in both themes (rest transparent with `--border-interactive` at ≥ 3:1, or borderless in both). Enabled Go = brand fill.

9. [major] The dark `--text-muted` still fails. Dashboard dates (#3C4D6F on #111319 ≈ 2.3:1), issue-row paths and dates, the "Filter branches…" placeholders, the "more ▾" links and the italic quote lines are all affected. WUI-HF-4. Stories: `pages-dashboard--default`, `pages-workspace-index--issues`, `pages-home--conversation`, 1600 dark. Level: token. Fix: `--text-muted: #8190b6` as the brief proposes.

10. [major] The dashboard new-task box has no boundary in light. In dark it is a navy panel with a header divider; in light the textarea, the "Saved" pill and the toolbar float on white with no input outline or fill. Meanwhile the selected model chip turns into a heavy dark slate pill, so the affordances are inverted between themes. Criterion 7, WUI-HF-5. Story: `pages-dashboard--default` 1600 light. Level: shared component (task composer). Fix: `bg-[var(--surface-input)] border-[var(--border-interactive)]` on the composer in both themes, and give the model chip `bg-[var(--brand-light)] text-[var(--brand-text)]`.

11. [major] The settings status bar and theme picker are wrong in both themes. The footer uses the old ~9 px mono with `--text-muted` labels ("New task", "Navigate"), which breaks WUI-HF-2's 12 px minimum, and it is a different component from the main status bar. The light capture's Theme select still reads "Dark (Default)". Story: `pages-settings--default` 1600 dark and light. Level: local plus shared status bar. Fix: reuse the main status-bar component, and bind the select to the active theme.

12. [minor] Popup edges differ between themes. The dark Share popup has a visible 1 px cyan-tinted border, and the light popup has a pale grey border (≈ 1.3:1) that relies on its shadow. That passes "fill+shadow", but only just. The dark popup's fill is nearly the same as the chrome surface. Criterion 8. Story: `pages-taskdetails--share-menu-open` 1600 both themes. Level: token (`--border-popup`). Fix: light `--border-popup: #c4cbd6` plus `--shadow-popup: 0 8px 24px rgba(15,23,42,.12)`, and dark `--surface-popup` one step lighter (#1a2440).

13. [minor] Tonal separation is inconsistent between themes. In dark, the "You" message band, code blocks and the issue property table read through fill only; in light the same table and inline code get 1 px borders. "ADDED"/"MODIFIED" chips are navy-on-navy in dark (≈ 2:1) and grey in light. Stories: `pages-workspace-index--issues`, `pages-home--conversation`, 1600 both themes. Level: token. Fix: both themes use the same rule, either fill-only or a border from `--border-default`. Change tags use status tones.

14. [minor] Window controls: the safe area is honoured everywhere. On settings, though, the "AH" tile starts about 11 px after the green light and reads as cramped next to the 32 px gap used elsewhere. The dashboard has no top bar at all, so a 55 px empty band sits above the composer and looks accidental. Stories: `pages-settings--default`, `pages-dashboard--default`, 1600 both themes. Level: local. Fix: use the shell's top-bar left inset (traffic lights + 16 px) on settings, and put a minimal top bar (breadcrumb/search) on the dashboard so the reserved area carries content.

**Pass/fail:** WUI-HF-2 fail (settings footer about 9 px; dashboard card metadata and buttons about 10 px). WUI-HF-4 fail (light: cyan title, pale brand text, Stop/Cancel, diff; dark: muted text and the device Approve label). WUI-HF-5 fail (light card, composer and icon-button boundaries; light popup is borderline). WUI-HF-7 pass at a glance (dashboard Stop/Cancel are 22 px tall, borderline). WUI-HF-8 fail (composer icon buttons differ between themes). WUI-HF-9 n/a (no focus shown except the share trigger ring, which is cyan in light). Criterion 7 fail in light (dashboard, share segments, composer). Criterion 8 partial (dark is acceptable; light segment labels vanish). Criterion 12 fail. Window controls safe area: pass (minor spacing on settings and dashboard).

**Top 3 fixes:**

1. Remove the theme-specific literals: replace `cyan-*`/`#8ff5ff`, `text-white*`, `border-white/*` and the hard-coded diff and Shiki palettes with semantic tokens (`--brand-primary`, `--text-secondary`, `--border-interactive`, new `--diff-add-bg`/`--diff-del-bg`), and choose the syntax theme by `data-theme`.
2. Add text-safe tones: light `--brand-text: #1d5fd1` and status `*-text` at 700, dark `--text-muted: #8190b6`. Primary buttons use `--text-inverse` on dark cyan and a darker blue fill in light.
3. Define control boundaries and states once in a shared class (`barIconButtonClass` and segmented/selected = `--brand-light` + `--brand-text` + 1 px brand border) and apply it to the dashboard card buttons, the composer icon buttons, the share segments and the task composer, in both themes.

**Cross-cutting notes:**

- Any component using `text-white`, `border-white/[x]` or `bg-black/x` is likely invisible or wrong in light. Grep the whole app.
- The diff and code-highlight palette is not theme-aware, so it affects every Code, Tests and review surface.
- Cyan used as a raw colour appears in the top bar, chips, the share popup, the mode switch and the pies. It will show up wherever "brand" was hard-coded.
- Selected/segmented-control state rendering likely breaks other popups (model picker, filters) in light.
- Embedded or iframe content (custom forms, previews) has no theme propagation.
- The settings page uses a legacy status bar and header that are out of step with the shell.

<details><summary>Captures reviewed (20)</summary>

| Story                                         | Width | Theme | SHA-256                                                            |
| --------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `pages-auth-deviceverification--default`      | 1600  | dark  | `1f618226c1ad055cb324a67d8587a2616ace1a1513a9d29a3268c091cd3dffd2` |
| `pages-auth-deviceverification--default`      | 1600  | light | `d9b76340630e8e53723adbaa7956480c690bf8ed501d10ba8b8737b1d80dd455` |
| `pages-dashboard--default`                    | 1600  | dark  | `9965323b4c70656c0289c0d8cfd8bdbfc5fcaf5fe720b984f00ae13f15c521d1` |
| `pages-dashboard--default`                    | 1600  | light | `573320428a5f67068f33774d708042fcc918607b7938c332067fca66e05ea5b9` |
| `pages-home--conversation`                    | 1600  | dark  | `37de895c2f6d5b8380a3413ad079dd0a052757bfe0ad06cb00ba705665b6ac87` |
| `pages-home--conversation`                    | 1600  | light | `79431e1039d7269cc3f763dfe29542e2b3845a9802018dfe60a9253da535df35` |
| `pages-settings--default`                     | 1600  | dark  | `4bdc076dd2102215e47368e3a6fe1e04d8cea7a312733bb4441ff2859ffeeee9` |
| `pages-settings--default`                     | 1600  | light | `6aab4b6427210c4c649cce44cc4c099025a831f814a496249a069d493427b0d6` |
| `pages-taskdetails--default`                  | 1600  | dark  | `b433cc3c614d3daeda141fb002747539daa00524a99addf3d160b7e1f02a2624` |
| `pages-taskdetails--default`                  | 1600  | light | `a5662f5b83ef8b54f63442a0d7d847cdbca60b5720af5d230019e77b3e8baa35` |
| `pages-taskdetails--feedback-custom-form`     | 1600  | dark  | `aad99c2ecd3a022574c440a6bab3c6e4f41813f51388a42c1c0f68cd44a96770` |
| `pages-taskdetails--feedback-custom-form`     | 1600  | light | `8da10a8e9ee9380dd00cbb678b57dfc0437e8ae5425c0d8eeee4607de8a35a3d` |
| `pages-taskdetails--recorded-claude-code-gui` | 1600  | dark  | `fe2eb251a170295e0002a28b65c888329b245a5f6a9d8775dade3fcc7ba42c9a` |
| `pages-taskdetails--recorded-claude-code-gui` | 1600  | light | `0e9459de066b22bc1a033c9678fbdc13d903ab965f5bd377f6d1269e2a139262` |
| `pages-taskdetails--review-code`              | 1600  | dark  | `6456ef1fe5369c843f7bdc2eb989c0c239c0190a778cc8cd04efd067833dbe57` |
| `pages-taskdetails--review-code`              | 1600  | light | `5a098c7da03da79242ba481e6263b599699c36a62a79f873daf39f5cda9a8ac8` |
| `pages-taskdetails--share-menu-open`          | 1600  | dark  | `7ac929a74ae41cc40dba5a00c0c1df389dfc2cf60545689a3a9e208dac715498` |
| `pages-taskdetails--share-menu-open`          | 1600  | light | `6ab87f7333a45f53930f4e97b8046fa80652ae72c0489f66e91afdb381e2f3f9` |
| `pages-workspace-index--issues`               | 1600  | dark  | `6dcf17922f06929c6905799a544d630b60c08fdf70ed79dddb2f4921784c2df4` |
| `pages-workspace-index--issues`               | 1600  | light | `810bd5f18c9137e748ac027fb8d63c0231f6aaa04b668b6a32459df98b3b043c` |

</details>

## `states-task-details`

Briefs: task-details.md.

**Group rating:** 5/10 (lowest part; parts: 5, 5)

### states-task-details (part 1 of 2)

**Rating:** 5/10. The shell stays stable across states and the dark theme mostly holds. But several stories don't show the state they are named for, the question form is a dark block in the light theme, the left-wide light theme loses its card edges and buttons, and the popups and dialogs each follow their own rules.

Base path for all PNGs: `baseline/states-task-details/` (file name = `<story id>-1600-<theme>-wc-macos.png`). All captures are at 1600 px.

Capture notes (not design findings): the input list has `feedback-screenshots` in light only and `forked-session` in dark only. Neither known artifact (stray traffic lights on component stories, light stories on a dark canvas) shows up here, because every story is a full page.

**Findings** (most severe first; severity = blocker | major | minor):

1. [blocker] Lightbox header vs window controls: the traffic lights are drawn on top of the "1 / 2" counter and the start of "Passkey first". The lightbox's top toolbar has no WUI-SH-9 safe-area inset. Stories: `pages-taskdetails--feedback-lightbox-open` 1600 dark (`…/pages-taskdetails--feedback-lightbox-open-1600-dark-wc-macos.png`), 1600 light (`…-light-wc-macos.png`). Level: shared component (lightbox). Fix: give the lightbox toolbar the same left safe-area padding as the top bar (`padding-left: var(--window-controls-inset)`, about 80 px). Alternatively, start the toolbar below a 38 px drag strip.
2. [major] States not depicted: `feedback-answer-fails` shows an empty question form with no error on the row or form and no Retry. `model-dialog-agent-switch` only shows a different Codex radio selected, not the stop-and-resume confirmation. `model-switch-fails` shows the agent-switch warning ("Another agent software…") but no failure reason. `multi-model-spend` is pixel-identical to `cost-popup-open`. `one-agent` is identical to `default` and shows no agent avatar. Stories: all at 1600 dark and light (`…/pages-taskdetails--feedback-answer-fails-1600-*.png`, `…--model-dialog-agent-switch-1600-*.png`, `…--model-switch-fails-1600-*.png`, `…--multi-model-spend-1600-*.png`, `…--one-agent-1600-*.png`). Level: local (story args / play functions). Fix: drive each story into its named state; `model-dialog-agent-switch` and `model-switch-fails` look swapped. These states cannot be reviewed until that is done.
3. [major] Question form panel in the light theme is a dark navy block (bg about #0f172a) over a light page. It hits the section 8 anti-pattern ("dark islands in light theme other than the terminal, the lightbox and media"). The form in `feedback-custom-form` and `feedback-screenshots` also grows to the bottom of the viewport, hiding the instruction card and its bottom row (in dark the same form stops at y≈655). Stories: `pages-taskdetails--feedback-answer-fails` light, `--feedback-custom-form` light, `--feedback-screenshots` light (`…-1600-light-wc-macos.png`). Level: shared component (question form / feedback overlay). Fix: use `--surface-popup` + `.popup-surface` for the form shell in both themes. Cap its height (`max-height: 70vh`, inner scroll) so the card's bottom row stays visible.
4. [major] Left-wide light: the branch cards have no border or fill, so the grid reads as floating text. Their Share/Stop/Cancel buttons are almost invisible (light grey text, no outline, roughly 1.5:1), and the "Queued" chip vanishes. Dark shows bordered cards and outlined buttons. Stories: `pages-taskdetails--left-wide` 1600 light (`…/pages-taskdetails--left-wide-1600-light-wc-macos.png`) vs dark. Level: token (light `--surface-card` / `--border-default` / `--border-interactive` as used by the wide-card variant) or shared component (left sidebar card). Fix: give light cards `bg: var(--surface-card)` and a `1px var(--border-default)` border. Buttons get `text-secondary` and a border of about #7f8a9c (WUI-HF-5 reference).
5. [major] Light-theme chips under 2:1: the "Question" chip in the question strip (amber text on amber-100) and the right sidebar's "PROPOSED" badge (cyan-300 text on cyan-50) are close to unreadable. Stories: every light capture, e.g. `pages-taskdetails--default` 1600 light (`…/pages-taskdetails--default-1600-light-wc-macos.png`). Level: token (light status/brand chip text). Fix: in light, chip text uses a 700 tone (amber-700 #b45309, cyan-700 #0e7490) on the 50/100 fill to reach 4.5:1 (WUI-HF-4). The warning text "Another agent software…" in the light model dialog (`--model-switch-fails` light) is about 2:1 and needs the same change, per the brief's `--status-warning` text-tone fix.
6. [major] No common popup/dialog model (criterion 8):
   - Advanced Launch Options is a centred modal with almost no backdrop. The page behind is fully legible in both themes.
   - The model dialog is an anchored popover with no backdrop, and its left edge (x≈455) does not line up with the model chip (x≈500).
   - The cost and context popups are anchored about 20–30 px right of their triggers and straddle the centre/right gutter.
   - The changes-filter help list is flush against the input (0 px gap, no shadow).
   - The pie popup clips its last milestone with no scroll cue.

   Stories: `--advanced-launch-open`, `--model-dialog`, `--cost-popup-open`, `--context-popup`, `--changes-filter-help-open`, `--pie-popup`, dark + light. Level: shared component (`.popup-surface`, modal backdrop). Fix: one modal backdrop (`bg: rgb(0 0 0 / .5)` dark, `rgb(15 23 42 / .35)` light). Anchor popovers edge-to-edge with their trigger and a 4 px gap. Apply `--shadow-popup` to the filter help list. Add a bottom fade or visible scrollbar on overflowing popups.

7. [major] Primary buttons differ between dialogs:
   - Advanced Launch "Apply" is blue in light but cyan with a neon glow in dark (the style target says no glow).
   - "Switch model" / "Switch agent…" is cyan with white text in light (about 2:1), and pale cyan when disabled.
   - The question form's "Submit" is dark teal.
   - The custom form's "Send the policy" is teal.

   Stories: `--advanced-launch-open`, `--model-dialog`, `--model-switch-fails`, `--feedback-answer-fails`, `--feedback-custom-form`, both themes. Level: shared component (Button primary). Fix: one `.btn-primary` = `bg var(--brand-primary)`, `text var(--text-inverse)`, no box-shadow glow, `hover var(--brand-hover)`, with brand = blue-600 in light. Disabled uses `opacity` + `cursor-not-allowed` on the same hue, not a lighter cyan.

8. [major] Native, unstyled form controls:
   - Browser `<select>` elements in the changes filter-options panel, with "Group by" sized differently from Status/Branch, each about 20 px tall.
   - A black native `<select>` "Session diff" in the dark status bar of `forked-session`.
   - Native radios (white discs in dark) in the model dialog.
   - Native date inputs whose calendar icon is invisible in dark, and native checkboxes, in the history filter options.

   Stories: `--changes-filter-options-open`, `--forked-session` dark, `--model-dialog*`, `--history-search-options-open`, both themes. Level: shared component (Select/Radio/Checkbox). Fix: use the app's styled select/menu and `accent-color: var(--brand-primary)` + `color-scheme: dark` on native inputs. Make every control ≥ 28 px tall with a `--border-interactive` outline that meets 3:1.

9. [major] The two filter-options panels use unrelated designs. The left (history) panel has uppercase 11 px section labels and segmented controls. The right (changes) panel has sentence-case brand-coloured labels and native selects. "Clear filters" is outlined in light but is bare text in dark. Stories: `--history-search-options-open` vs `--changes-filter-options-open`, dark + light. Level: shared component (filter options panel). Fix: one FilterOptions layout (label column 11 px/600 uppercase `text-muted`, controls as segmented or styled select) used by both sidebars; "Clear" as a secondary button in both themes.
10. [major] Muted and secondary text fails AA in dark. This covers the filter placeholders, "No values yet" ×4, filter-help descriptions (about 10 px, about 2.4:1 on the popup), "Deliverables (3/3)" and the struck-through deliverables in the pie popup, cost-popup footnotes, and the inbox list's question preview line (in brand blue, which reads like a link). Stories: `--changes-filter-help-open`, `--history-search-options-open`, `--pie-popup`, `--cost-popup-open`, `--inbox-list-open`, dark. Level: token (`--text-muted`, TDP-34). Fix: dark `--text-muted` #8190b6, per the brief. Popup description text at 12 px minimum (WUI-HF-2, popup role). Don't use `--brand-*` for non-interactive secondary lines.
11. [minor] Mono type used for plain UI labels (WUI-HF-3): all Advanced Launch field labels and shortcut rows, the context and cost popup row labels, the history filter checkbox labels ("citations", "attachments"), and the card placeholder "Enter your instructions…". Section headings in Advanced Launch mix 14 px sans uppercase ("SANDBOX & ENVIRONMENT") with 11 px mono ("FOCUS VARIANTS"). Stories: `--advanced-launch-open`, `--context-popup`, `--cost-popup-open`, `--history-search-options-open`, both themes. Level: shared component. Fix: Manrope for labels; mono only for values, model ids and key hints. One popup section-label style (11 px/600, +0.04 em).
12. [minor] Card bottom-row icon buttons (attach, mic, options, Go) have bordered boxes in dark but are borderless glyphs in light. The left-sidebar toggle in the top bar looks the same whether the sidebar is shown or collapsed (WUI-HF-8 pressed/on state). Stories: `--default` dark vs light, `--left-collapsed` vs `--default`. Level: shared component (`barIconButtonClass`). Fix: the same rest state in both themes (transparent, no border), with an on state shown as a `--brand-primary` glyph.
13. [minor] Undersized targets (WUI-HF-7):

- Question-strip expand chevrons (about 8 px).
- The strip pager ‹ › (about 12 px).
- Filter help rows (24 px).
- Lightbox toolbar Draw/Box/Strike/Comment (20 px).
- Approve/Reject/Share/Stop/Cancel (about 22 px).
- The "Full screen" link.
- The Advanced Launch × close glyph.

Stories: `--feedback-answer-fails`, `--changes-filter-help-open`, `--feedback-lightbox-open`, `--left-wide`, `--advanced-launch-open`. Level: shared component. Fix: `min-h-7` (28 px) for rows and dialog buttons, and a 24 × 24 hit box for icon-only buttons. 14. [minor] Centre-only does not cap the measure (TDP-11): the Bash summary line, question strip and card span the full 1576 px. Story: `--center-only` 1600 dark/light (`…/pages-taskdetails--center-only-1600-*.png`). Level: local (centre column). Fix: `max-width: min(100%, 860px); margin-inline: auto` on the feed, strip and card, leaving the chrome full-width. 15. [minor] Clipped and overlapped content: the feed's first visible line "all pass." is cut off under the question strip in every capture (excluded area: feed contents). Part of "running 3 tests" peeks out between the strip and the open question form. The custom-form iframe cuts "Legacy" mid-glyph in dark. The selected left-sidebar row is cut off by the status bar. The top bar's brand-cyan title is about 1.8:1 in light (excluded area: top bar). Stories: `--default`, `--feedback-answer-fails`, `--feedback-custom-form` dark. Level: local. Fix: a 4 px top fade or padding under the strip, and scroll-padding so the selected row is fully visible.

**Pass/fail:**

- WUI-HF-2: fail (about 10 px popup descriptions and chips, mixed section-label sizes).
- WUI-HF-4: fail (dark muted tokens; light Question/PROPOSED chips; light warning text; light Switch button).
- WUI-HF-5: fail (filter help popup edge; native selects; light left-wide cards and buttons; weak modal backdrop).
- WUI-HF-7: fail (chevrons, pager, 20–22 px buttons).
- WUI-HF-8: fail (bottom-row icon buttons differ by theme; sidebar toggle has no on state).
- WUI-HF-9: partial. The visible focus rings (filter toggle, IDE chevron, lightbox ×, advanced-options button) are 2 px brand and look right. Not verifiable elsewhere.
- Criterion 7: fail (light left-wide buttons, the bare "Cancel"/"Clear filters" text, chips).
- Criterion 8: fail (no common anchoring, backdrop or primary button; clipped pie popup).
- Window-controls safe area: pass on every page except the lightbox (blocker #1). The top bar's reserved area reads as intended, not as a gap.

**Top 3 fixes:**

1. Light theme parity. Give the question form `--surface-popup`/`.popup-surface` instead of dark navy. Light chip text uses 700 tones (amber-700, cyan-700). Light left-wide cards get `--surface-card` + `--border-default`, and their buttons get a `--border-interactive` of about #7f8a9c.
2. One popup/dialog system. Use `.popup-surface` (border, shadow, radius) everywhere, a single modal backdrop `rgb(0 0 0/.5)`, 4 px trigger-aligned anchoring and a 70vh max with inner scroll. Use one `.btn-primary` (brand fill, `--text-inverse`, no glow; blue in light). Add the lightbox toolbar safe-area inset.
3. Replace native controls and lift muted text. Styled Select/Radio/Checkbox ≥ 28 px with `accent-color: var(--brand-primary)` and `color-scheme`. Dark `--text-muted` → #8190b6. Popup description text at 12 px minimum. Finally, fix the five stories that don't show their named state so they can be reviewed.

**Cross-cutting notes:**

- Light-theme chip/badge text tokens (status and brand on 50/100 fills) probably fail on every surface that uses chips.
- Primary-button colour differs between components (cyan, teal, blue, and a neon glow in dark), so a single Button primary token pass is needed app-wide.
- Native `<select>`, radios, checkboxes and date inputs probably appear in Settings, Dashboard and other filter UIs too.
- The question/feedback form shell is hard-coded dark, which likely affects every `pages-taskdetails-questions--*` story in light.
- Overlays drawn at the very top of the window (lightbox, possibly other full-screen viewers) need the WUI-SH-9 inset.
- Mono for ordinary labels appears in the popups (cost, context, advanced launch) and the card placeholder, so the font role needs auditing app-wide.

### states-task-details (part 2 of 2) — Task Details page across its states

**Rating:** 5/10. The dark theme works as a calm, dense, developer-grade shell. The light theme has several places where the text cannot be read at all: syntax-coloured diffs, selected segmented controls in the share popup, and the Context Files heading. On top of that, popup and tab-content details look unfinished.

Capture note (mentioned once, not a finding): in every story here the traffic lights sit at the window corner (x ≈ 15–70). The bar's first control starts at x ≈ 87, so nothing collides with them. The reserved area reads as normal title-bar padding, not as an accidental gap. The known artifacts (fullscreen component stories, dark canvas) do not apply to this page-level group.

**Findings** (most severe first; severity = blocker | major | minor):

1. [blocker] Diff viewer in light theme. Added/removed lines keep a dark-green or dark-red fill (≈ #1e3a2a / #3a1e22), and the light syntax palette is drawn on top of it. Identifiers, strings, braces and punctuation in dark navy or purple are invisible or close to it (≈ 1.2–2:1). For example, `use example_project::utils::{…}` shows only `use example_project::utils::`, and string literals disappear. This breaks WUI-HF-4 and TDP-42 (a dark island in light theme, not the terminal). Stories: `pages-taskdetails--recorded-claude-code-gui` 1600 light (`baseline/states-task-details/pages-taskdetails--recorded-claude-code-gui-1600-light-wc-macos.png`), `--recorded-claude-code-raw-llm` 1600 light, `--recorded-claude-code-tui` 1600 light, `--recorded-codex-raw-llm` 1280 light, `--recorded-codex-tui` 1600 light, `--recorded-feed-coverage-raw-llm` / `-tui` 1600 light, `--review-code` 1600 light, `--review-implementation-details` 1600 light, `--review-tests` 1600 light, `--review-tests-wide` 1280 light. Level: token / shared component (diff line backgrounds). Fix: in light theme, map the add/del line fills to light tints (e.g. `--diff-add-bg: #e6f4ea`, `--diff-del-bg: #fdecec`, word-level `#c6e9d0` / `#f8cfcf`), keep the 3 px gutter bar in `--status-success` / `--status-error`, and verify every syntax token at ≥ 4.5:1 on both tints.

2. [blocker] Share popup, light theme. The selected segment ("Share the session" under WHAT TO SHARE, "View only" under SHARE MODE) renders as a pale-cyan block with white text, so the label is gone and the user cannot tell which option is chosen. The primary **Copy link** button uses white text on bright cyan (≈ #22d3ee, ≈ 1.8:1). This breaks WUI-HF-4 and criterion 7. Story: `pages-taskdetails--share-menu-open` 1600 light (`baseline/states-task-details/pages-taskdetails--share-menu-open-1600-light-wc-macos.png`); in dark (`…-1600-dark-wc-macos.png`) the same controls are legible. Level: shared component (segmented control / primary button). Fix: selected segment `bg: color-mix(--brand-primary 12%, transparent)` + `text: --brand-primary` (darkened for light text, e.g. #1d6fe0) + 1 px `--brand-primary` border. Primary button `bg: --brand-primary` (#2563eb-class in light) with `--text-inverse`, ≥ 4.5:1.

3. [major] Right sidebar, Code tab, light theme. The **Context Files** heading at the bottom is invisible: only the ▸ chevron and "No files" are drawn, so the heading text renders white on white. The dark theme shows "Context Files" bold. Stories: `--recorded-feed-runs-gui` 1600 light, `--recorded-feed-runs-raw-llm` 1600 light, `--recorded-feed-runs-tui` 1600 light (e.g. `baseline/states-task-details/pages-taskdetails--recorded-feed-runs-tui-1600-light-wc-macos.png`) vs `--recorded-feed-runs-tui` 1600 dark. Level: local (hard-coded `text-white`). Fix: use `--text-heading`.

4. [major] "N file(s) changed" summary bar and the diff file-header chips, light theme. The changed-files bar is a black strip (`bg-black` / dark literal) inside a white card: a dark island that breaks TDP-42. The "Added" / "Modified" chips are cyan or green text on a mid-tone fill (≈ 2:1). Stories: every light capture with a diff, e.g. `--review-code` 1600 light (`baseline/states-task-details/pages-taskdetails--review-code-1600-light-wc-macos.png`), `--review-tests` 1600 light. Level: shared component (changes card header). Fix: bar `bg: --surface-inset`, `text: --text-secondary`. Chips use the status token at ≥ 4.5:1 as text on a 10–12 % tint of the same hue.

5. [major] "PROPOSED" and "ADDED"/"MODIFIED" badges and the "Question" chip, light theme. They use cyan text on a pale-cyan fill (≈ 1.6:1) and amber text on a pale-amber fill (≈ 1.8:1), and they read as disabled. In dark they are fine. This breaks WUI-HF-4 and TDP-42. The question chip is also ≈ 10 px, which breaks TDP-29. Stories: `--review-areqs` 1600 light (`baseline/states-task-details/pages-taskdetails--review-areqs-1600-light-wc-macos.png`), `--review-tests` 1600 light (ADDED), `--three-agents` / `--six-agents` / `--streaming-feed` / `--terminal-view` 1600 light. Level: shared component (badge) + token. Fix: one `.badge` recipe with `text: <hue>-700` on `<hue>-50` and an 11 px / 600 label. Never use a literal `amber-300` or `cyan-300`.

6. [major] Pie popup with clipboard refused. The state the story exists for ("Copy failed", TDP-15 / §9.3) is not visible anywhere in the popup. There is no toast, no inline error beside the copy icon next to `feature/oauth2`, and the icon does not change. The popup's bottom card is also cut mid-row ("Deliverable 3 of 3") with no fade or scroll cue. The popup covers the question strip and leaves the strip's "Q" chips peeking out at its left edge. Stories: `pages-taskdetails--pie-popup-clipboard-refuses` 1600 dark and light (`baseline/states-task-details/pages-taskdetails--pie-popup-clipboard-refuses-1600-dark-wc-macos.png`, `…-light-wc-macos.png`). Level: local. Fix: show an inline `--status-error` "Copy failed — select and press Ctrl+C" line under the branch row, at 12 px or larger. Add a bottom fade mask to the scroll area. The popup edge in dark (`--border-popup` on the page ≈ 1.9:1) also needs the WUI-HF-5 border token (#5a6f9c).

7. [major] Dev or Storybook control leaking into the status bar. A native, unstyled `<select>` "implementation session-detail" sits in the status bar between the shortcut hints and the right-hand hints, with an OS chevron and its own border. This breaks criterion 6 (no dev-only labels). Stories: `--six-agents` 1600 dark and light (`baseline/states-task-details/pages-taskdetails--six-agents-1600-dark-wc-macos.png`), `--three-agents` 1600 dark and light. Level: local (story or shell). Fix: remove it from the page, or move it to Storybook args. If it is a real control, style it as a status-bar button with a popup.

8. [major] Raw LLM view at 1280: horizontal clipping. The exchange table loses its `cost` and `dur` columns at the right edge, and the right sidebar's diff cuts off code lines (`…is_ok(`) with no wrap toggle or visible horizontal scroll. The diff file header also stacks into three lines ("Added" / filename / "+22 -0 lines"), while at 1600 it takes one. The view switcher (GUI/TUI/RAW LLM) overlays the last prose line ("access is enabled" is clipped behind it). This breaks TDP-17, TDP-18 and criterion 11. Stories: `--recorded-codex-raw-llm` 1280 dark and light (`baseline/states-task-details/pages-taskdetails--recorded-codex-raw-llm-1280-dark-wc-macos.png`). Level: local (LLM table) + shared (diff header). Fix: let the table drop or condense `thread`/`Δ` before `cost`/`dur`, or scroll inside with a visible fade. Reserve the switcher's height with bottom padding in the LLM detail pane.

9. [minor] Row-menu popup geometry differs between themes. "Show hidden events here (10)" sits at y ≈ 294 in dark and y ≈ 252 in light, which breaks TDP-41. In both themes it hugs the centre column's right edge (x ≈ 940) with no visible trigger, so it does not read as anchored (criterion 8). In dark its edge against the feed is faint. Stories: `pages-taskdetails--row-menu-open` 1600 dark and light (`baseline/states-task-details/pages-taskdetails--row-menu-open-1600-dark-wc-macos.png`). Level: shared component (popup anchoring) + feed **(excluded area: feed rows)**. Fix: anchor to the row's ⋯ trigger with a 4 px gap and keep ≥ 8 px from the column edge. Use `.popup-surface` with the WUI-HF-5 border.

10. [minor] Priority menu: the check mark shifts the selected label. "✓ Normal" starts ≈ 10 px right of Urgent, High and Low. The menu also covers the question strip's chip labels. Story: `pages-taskdetails--priority-menu-open` 1280 dark (`baseline/states-task-details/pages-taskdetails--priority-menu-open-1280-dark-wc-macos.png`). Level: shared component (menu item). Fix: reserve a fixed 16 px check column on every item, as `.menu-item` with a leading slot.

11. [minor] requirement cards: affordances and alignment. **Comment** is a bare cyan text link next to bordered Approve/Reject buttons, so there are three button styles in one row. The action rows of side-by-side cards sit at different heights (y 521 vs 540), so peer cards do not line up. In "IN THIS SCOPE", the identifier `AUTH-REQ1` wraps after the hyphen. Stories: `--review-areqs` 1600 dark and light, `--three-agents` 1600, `--streaming-feed` 1600. Level: local (right sidebar). Fix: make Comment a ghost button with the same height and padding, pin the action row to the card bottom (`mt-auto`), and give the ID `white-space: nowrap`.

12. [minor] Implementation Details cards show raw content formatting. Prose keeps hard line breaks from the source ("PKCE challenge and a / random state…"), which gives a ragged measure. Status labels are raw `completed` / `in_progress` / `planned` at ≈ 10 px muted, which breaks WUI-HF-2. Story: `--review-implementation-details` 1600 dark and light (`baseline/states-task-details/pages-taskdetails--review-implementation-details-1600-dark-wc-macos.png`). Level: local. Fix: reflow soft newlines (markdown render), and use the shared status badge with human labels ("In progress").

13. [minor] Code tab empty state. With no filter active it says "No files match the current filters", and an empty full-width dropdown bar sits under the task title. In dark, the "completed" header row has a black band (`bg-black`) that is not used elsewhere. Stories: `--recorded-feed-runs-*` 1600 dark and light. Level: local. Fix: say "No files changed yet", hide the empty selector, and use the `--surface-*` header background.

14. [minor] Dark muted text is still below AA. Examples: the filter placeholders ("Filter branches…", "Filter requirements…"), the CONVERSATIONS / ACTIVE BRANCHES headers, "Deliverables (3/3)", "1 failing · 5 pending" and the LLM table column headers (≈ 10 px). They measure ≈ 2.4–2.7:1, which breaks WUI-HF-4 and TDP-34. Selecting a row in the LLM table dims its time and cost cells further. Stories: all dark captures, e.g. `--review-tests` 1600 dark. Level: token. Fix: `--text-muted` dark → #8190b6, and do not dim text on the selected row.

15. [minor] Top bar title (excluded area). The task title is painted in brand cyan, which competes with the selected tab and the primary actions (TDP-33). In light it measures ≈ 1.9:1. All captures. Level: shared. Fix: `--text-heading`.

**Pass/fail:** WUI-HF-2 fail (≈ 10 px question chip, status labels, LLM table headers, popup helper text). WUI-HF-4 fail (light diffs, light share popup, light badges, dark muted token). WUI-HF-5 fail (dark popup edges ≈ 1.9:1; light segmented and selected controls have no boundary). WUI-HF-7 pass, marginal (the Comment link and the ⋯ more triggers are ≈ 16 px tall). WUI-HF-8 pass in the visible bar (the share button's pressed ring is cyan in both themes). WUI-HF-9 not testable from these captures (the share trigger shows a ring). Criterion 7 fail (the selected segment is invisible in light; Comment does not read as a button). Criterion 8 fail (row menu not anchored; pie popup cut without a cue; popup edges below 3:1 in dark). Window-controls safe area pass. TDP-41 fail (row-menu position differs by theme). TDP-42 fail (diff fills, black changed-files bar).

**Top 3 fixes:**

1. Light-theme diff tokens: `--diff-add-bg` #e6f4ea, `--diff-del-bg` #fdecec, word-level #c6e9d0 / #f8cfcf. Re-check the light syntax palette at ≥ 4.5:1 on those tints. Replace the black "files changed" bar with `--surface-inset`. This alone fixes about 12 light captures.
2. One shared selected/primary recipe: segmented selected = brand tint + `--brand-primary` text (darkened to ≈ #1d6fe0 for light text) + 1 px brand border. Primary button = solid `--brand-primary` + `--text-inverse` ≥ 4.5:1. Apply it in the share popup, view switcher and tab bars.
3. One `.badge` component (11 px / 600, `<hue>-700` text on `<hue>-50` in light, with the current dark look) for PROPOSED, ADDED, MODIFIED, Question and the test statuses. Also raise dark `--text-muted` to #8190b6.

**Cross-cutting notes:**

- The light theme's diff and syntax palette likely affects every diff surface (Code tab, code-wide, feed diffs, LLM Diff tab).
- Hard-coded `text-white` or `bg-black` literals (Context Files heading, changed-files bar, Code header band) suggest a sweep for palette literals in the right sidebar.
- Selected-segment styling that uses a light tint with inverse text is probably shared with other segmented controls (view switcher, popup tabs).
- Badge and chip colours use `*-300` literals on tints and fail in light across the right sidebar and the question strip.
- A native `<select>` debug control in the status bar may appear in other agent-count stories (many-agents, two-agents).
- Dark `--border-popup` stays below 3:1 for every popup in this group (pie, priority, row menu, share).

<details><summary>Captures reviewed (88)</summary>

| Story                                               | Width | Theme | SHA-256                                                            |
| --------------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `pages-taskdetails--advanced-launch-open`           | 1600  | dark  | `638e3fae7c1a9d59e954739510141c7ae0dcd2cbd70f655b78adc6441bd64bae` |
| `pages-taskdetails--advanced-launch-open`           | 1600  | light | `7c948730c037d9184aa35d8873e135e92873a9651d77aa62b0382b913e3f91f6` |
| `pages-taskdetails--center-only`                    | 1600  | dark  | `34b3c71973835f1ff5c9bfbb39aef1289020adb7b83c196a65e5e1d9d55fe55c` |
| `pages-taskdetails--center-only`                    | 1600  | light | `0042b8f7c38c680b84579540c69e73d4891358eca018a4e3ca36f5b03f298c50` |
| `pages-taskdetails--changes-filter-help-open`       | 1600  | dark  | `0119cdcbbae90b79be8a7207c9443c20b9eda30e484b801c4624e831e8200f47` |
| `pages-taskdetails--changes-filter-help-open`       | 1600  | light | `e343da307c302eef66da2f723ad2b5229ae0fb2e02ca59922ba649c69de01d97` |
| `pages-taskdetails--changes-filter-options-open`    | 1600  | dark  | `a3960054b1a59ac3858ac86f0c830984c17a3117492836f55d46bfaf4c22cfba` |
| `pages-taskdetails--changes-filter-options-open`    | 1600  | light | `3104b90cf23860fab5d5f0dbf09ef64449d5f2341dcc881d360bee3711d335bf` |
| `pages-taskdetails--context-popup`                  | 1600  | dark  | `48f90eecf51c76fa3724c2df87c41435d6d65071bb04344298354df1d29be13f` |
| `pages-taskdetails--context-popup`                  | 1600  | light | `af4f2d76f7461ffe867b74b00bdff9367b24916fd87e5e1a6e269571595ecfd3` |
| `pages-taskdetails--cost-popup-open`                | 1600  | dark  | `4378446985ab245e5ad2513e128331a3eef65672522bccb375cd5a08329a14bd` |
| `pages-taskdetails--cost-popup-open`                | 1600  | light | `a163b51df833876eeda353b4d50a906b27d41b1a735e0b1db528d3f10470a65c` |
| `pages-taskdetails--default`                        | 1600  | dark  | `b433cc3c614d3daeda141fb002747539daa00524a99addf3d160b7e1f02a2624` |
| `pages-taskdetails--default`                        | 1600  | light | `a5662f5b83ef8b54f63442a0d7d847cdbca60b5720af5d230019e77b3e8baa35` |
| `pages-taskdetails--feedback-answer-fails`          | 1600  | dark  | `6b8bb211692e90962b961935c9715d40938887d52893ca9aec5377df4644609d` |
| `pages-taskdetails--feedback-answer-fails`          | 1600  | light | `5bb9943c476b4c04ed9b2342e832daad23ed7f77f2d99a284a5b0057581903d4` |
| `pages-taskdetails--feedback-custom-form`           | 1600  | dark  | `aad99c2ecd3a022574c440a6bab3c6e4f41813f51388a42c1c0f68cd44a96770` |
| `pages-taskdetails--feedback-custom-form`           | 1600  | light | `8da10a8e9ee9380dd00cbb678b57dfc0437e8ae5425c0d8eeee4607de8a35a3d` |
| `pages-taskdetails--feedback-lightbox-open`         | 1600  | dark  | `0ae8a11e2e1a7c563637ffab535f64252d229c0714dbc5ec99c24c95a678b2da` |
| `pages-taskdetails--feedback-lightbox-open`         | 1600  | light | `acfe02b7094ed64008d1825b78333ccb258d755a9d5eef688a2cdce327c6c9f6` |
| `pages-taskdetails--feedback-screenshots`           | 1600  | light | `f0bccc31031807cf8197577432b041964c4cf0cfb41b9ba3fe49bd34b76f347d` |
| `pages-taskdetails--forked-session`                 | 1600  | dark  | `5220a175a301844a10487caaf27dea4a7958429df53ff5392c02b6639bf94e23` |
| `pages-taskdetails--history-search-options-open`    | 1600  | dark  | `f2680f0df8690642515bba64997fe93bca1c5e23dfaf3eb55c474d2af74bc603` |
| `pages-taskdetails--history-search-options-open`    | 1600  | light | `a97d7f16af6095b8b480d6d6c46cbae3118d2966568fd6687ca8bd1d050a49af` |
| `pages-taskdetails--inbox-list-open`                | 1600  | dark  | `7b22a3bfbb9c84f7380ec347f65584af3755a1c142ead96af1c0b32768b9fc97` |
| `pages-taskdetails--inbox-list-open`                | 1600  | light | `c32fc320d0de6cea6410b4d96372f789213575b868704c9e20826aaa76593c2f` |
| `pages-taskdetails--left-collapsed`                 | 1600  | dark  | `e1c0045dd2069bf2f390ca0d2c09baf99d1cadf4366d1acd32631777772659cf` |
| `pages-taskdetails--left-collapsed`                 | 1600  | light | `3bfe7298d2f5ce4268adabf2bfb1a6011bced8df9c7a98f12e34b8338285100c` |
| `pages-taskdetails--left-wide`                      | 1600  | dark  | `8b414c47aaed61994206df2f1093b63f7bf54a58dcdb2717d0b808684aa71c1c` |
| `pages-taskdetails--left-wide`                      | 1600  | light | `fda15bb7252ec476aaa1673a4162b18ed2880b5845e7e8333d79ba9c64217c5b` |
| `pages-taskdetails--model-dialog`                   | 1600  | dark  | `3c7d7d59afc3838e799a76e2b80c30fcf5e463e21e2e610773f93f64d1a1d530` |
| `pages-taskdetails--model-dialog`                   | 1600  | light | `3296fcb2511d25032e693a04bdf00d5f1bfb19eeac20a46377b8e1807eb10170` |
| `pages-taskdetails--model-dialog-agent-switch`      | 1600  | dark  | `aa49b1c5b6d833b9ae074a00618b10027c977a76fd9bb9366de6a0f4dae085f0` |
| `pages-taskdetails--model-dialog-agent-switch`      | 1600  | light | `d4afaed11b9234351ed7180da8448453f77d7beb6ffd72233c3dbd517e2dde92` |
| `pages-taskdetails--model-switch-fails`             | 1600  | dark  | `ff3a3235b56db75868fdce4981238640a58d0c55f47128fca7adc80c7df45073` |
| `pages-taskdetails--model-switch-fails`             | 1600  | light | `d4a60d8712e206593eca698f634f1a3fb0cd37ec6c59fa065977218bac25ebcf` |
| `pages-taskdetails--multi-model-spend`              | 1600  | dark  | `527a8e39f0946a620b4e33ef0870dcdbdf9dad24ceabdd8966c662cc445b4236` |
| `pages-taskdetails--multi-model-spend`              | 1600  | light | `bc854cd4fb7d32b8f969ca2be8485ef752caee7b84c5166bf0b7e8261bd575e2` |
| `pages-taskdetails--one-agent`                      | 1600  | dark  | `e502bbc4fc27bf62b273e857fce5ef25049c528e09be2cc6c29cd86aa5721cc8` |
| `pages-taskdetails--one-agent`                      | 1600  | light | `3984d1c7e88e9b0da35d77e2d4aae89b6eabffd088fa0ae1e543c25d28dcb0b1` |
| `pages-taskdetails--open-in-ide-menu-open`          | 1600  | dark  | `4f01437db8a650d470bec2b1010591a37a74020e19091f217dce9fb367fa6e2d` |
| `pages-taskdetails--open-in-ide-menu-open`          | 1600  | light | `03890fc185d59291f157503e91cd24142692dfc34d763a0fd68aa84de21382ea` |
| `pages-taskdetails--pie-popup`                      | 1600  | dark  | `4f09f8b56fc079a0a305600cfde4f7f5948f6072add3dedc230602c3240577a1` |
| `pages-taskdetails--pie-popup`                      | 1600  | light | `6bc8dd0bade69716c54cb94d54b40117b2d445e14b9eaf393f050270ad83878b` |
| `pages-taskdetails--pie-popup-clipboard-refuses`    | 1600  | dark  | `d0fa71af05314e2e4e22972cf9b4be52a29e70b3fbd01764fe5d6e189818081c` |
| `pages-taskdetails--pie-popup-clipboard-refuses`    | 1600  | light | `f813ae513ecc5a90bd5bbabb30fdc3f44b34f68d7dd330981bd05d54fa6cda75` |
| `pages-taskdetails--priority-menu-open`             | 1280  | dark  | `85b93162a78aeb48e6c68f4b23057dec2d082a0e65a485c2f88688db3557606c` |
| `pages-taskdetails--recorded-claude-code-gui`       | 1600  | dark  | `fe2eb251a170295e0002a28b65c888329b245a5f6a9d8775dade3fcc7ba42c9a` |
| `pages-taskdetails--recorded-claude-code-gui`       | 1600  | light | `0e9459de066b22bc1a033c9678fbdc13d903ab965f5bd377f6d1269e2a139262` |
| `pages-taskdetails--recorded-claude-code-raw-llm`   | 1600  | dark  | `ba59101500f009924f6f077b1643fbd2bcd7c0933ced614b2a04a3db48ea3a92` |
| `pages-taskdetails--recorded-claude-code-raw-llm`   | 1600  | light | `b6c84f6c757e7fca163e25ff5e2c80b2295378eda10996f3762c880b7ca07620` |
| `pages-taskdetails--recorded-claude-code-tui`       | 1600  | dark  | `bb8d73dfe68bfcbef952344afabfe4563e7adb63b8327e2420a884314e5e085d` |
| `pages-taskdetails--recorded-claude-code-tui`       | 1600  | light | `1bfd0a93559043654b497dd5407c6406429a62047eab1f9572f19d9f5454e4b9` |
| `pages-taskdetails--recorded-codex-raw-llm`         | 1280  | dark  | `eb72cd2742510f3d7be9c8e0443489c212209b39442771004c1617b66d1ed010` |
| `pages-taskdetails--recorded-codex-raw-llm`         | 1280  | light | `058d1eace7085a2e86afa92f6176b0ab2dc8e21b6ada5a74af31278d9736f4fd` |
| `pages-taskdetails--recorded-codex-tui`             | 1600  | dark  | `4408a0badfc03b05d69a7ddc7c6d15b611908cad4c58ac71923a00d266963a45` |
| `pages-taskdetails--recorded-codex-tui`             | 1600  | light | `5cc9b8d4be30b56aadb9f3398610a79340e5199bc50ddc256299064d2154a564` |
| `pages-taskdetails--recorded-feed-coverage-raw-llm` | 1600  | dark  | `ef26303ba50cd58173eb49ee91b5439c1d4a31aaee6cc148e149f8c67578cb52` |
| `pages-taskdetails--recorded-feed-coverage-raw-llm` | 1600  | light | `4377018934bf2c39c63a108fcebe1a8c09c11c96c070c4e21ade4d08f48f7621` |
| `pages-taskdetails--recorded-feed-coverage-tui`     | 1600  | dark  | `731866e40e54590a4dad1164bcf1f0e74b4ba8b36890fca49e1661ebc4b4643b` |
| `pages-taskdetails--recorded-feed-coverage-tui`     | 1600  | light | `3a22fb76a0728b4320cf290bee057310fab2708cf1069c4173f05719b2839213` |
| `pages-taskdetails--recorded-feed-runs-gui`         | 1600  | light | `921fa3f81d340e2efe55dd57d042602f530f2d87d808d59127f4a82dd5b1ff11` |
| `pages-taskdetails--recorded-feed-runs-raw-llm`     | 1600  | dark  | `9e6ed0a265778378178b5d72b72c2de0f46d8ddcd6e8b1a8fc8865ae454b341e` |
| `pages-taskdetails--recorded-feed-runs-raw-llm`     | 1600  | light | `94d64a90a39e75de7850a6c9ed07af028bce90f88fb6d68720e722dd26065dc4` |
| `pages-taskdetails--recorded-feed-runs-tui`         | 1600  | dark  | `528c61d9bb2a6548814f4316d6f4012cb9309843009ffe4b17e75e1634744887` |
| `pages-taskdetails--recorded-feed-runs-tui`         | 1600  | light | `9bb15adc9ff7019b3f1ead4a14221f070c9bd59f5577be64dc55d6d033270711` |
| `pages-taskdetails--review-areqs`                   | 1600  | dark  | `e3dd280c9a659d981397ae9eda2ce0f23fa694eef9cdf84db8b3b5d21968b6be` |
| `pages-taskdetails--review-areqs`                   | 1600  | light | `7c963843da5028ae331057dbde64794c689c256ed3ba6e58b6395877c0f085f7` |
| `pages-taskdetails--review-code`                    | 1600  | dark  | `6456ef1fe5369c843f7bdc2eb989c0c239c0190a778cc8cd04efd067833dbe57` |
| `pages-taskdetails--review-code`                    | 1600  | light | `5a098c7da03da79242ba481e6263b599699c36a62a79f873daf39f5cda9a8ac8` |
| `pages-taskdetails--review-implementation-details`  | 1600  | dark  | `3dfeb6ced00d899e7366dcc042da8d02c3af2cbf074819a910c3302046970922` |
| `pages-taskdetails--review-implementation-details`  | 1600  | light | `69209aafbcdbf8fc6336e8fd3d66fe3103c32741c94ee8ecdc065450a58d33a5` |
| `pages-taskdetails--review-tests`                   | 1600  | dark  | `ef0b44506aac05c682bb757c9a5ecf278a295c420bbf996c98857448da4e29a4` |
| `pages-taskdetails--review-tests`                   | 1600  | light | `c1c8c13652840cfea482b87a65a75c2f7553ee47765345ebd1cf7a638d9b8188` |
| `pages-taskdetails--review-tests-wide`              | 1280  | dark  | `a54a9f36217d5b5d777b636a90c33b0634dd8935d0286c560ee841dd14bc3eee` |
| `pages-taskdetails--review-tests-wide`              | 1280  | light | `68ea66900ea66f28b32480919b81bfb02f00047e86ea4dca3f6a3eb1876d1c2f` |
| `pages-taskdetails--row-menu-open`                  | 1600  | dark  | `958be56acaa1e99e6c4fa7939abf45a04b2ab120eddfcd7d58590ebe8edf4387` |
| `pages-taskdetails--row-menu-open`                  | 1600  | light | `f4725cb9955876b5888ac41dfb0671c4198f57e6dbf4a9cc749a4bb70e4d017c` |
| `pages-taskdetails--share-menu-open`                | 1600  | dark  | `7ac929a74ae41cc40dba5a00c0c1df389dfc2cf60545689a3a9e208dac715498` |
| `pages-taskdetails--share-menu-open`                | 1600  | light | `6ab87f7333a45f53930f4e97b8046fa80652ae72c0489f66e91afdb381e2f3f9` |
| `pages-taskdetails--six-agents`                     | 1600  | dark  | `e6d73bf6ac9df5e213ed0c7dfdcb106a00c14d64d713eb9df8aa7e19502975e1` |
| `pages-taskdetails--six-agents`                     | 1600  | light | `426fbe7f9e9c5c77e8972a22b52c3b55b8bcff18cf750dd0efca923f28609c66` |
| `pages-taskdetails--streaming-feed`                 | 1600  | dark  | `a0c6e09785d0e21b8c4d5272ad1948444dd61a85b84c91594156677de92e2b13` |
| `pages-taskdetails--streaming-feed`                 | 1600  | light | `2187b00043fd34632844022abe40055b30d46af58efa44fa9be7ae92a2eea13f` |
| `pages-taskdetails--terminal-view`                  | 1600  | dark  | `e561f69e601532f89abeb2c051e54f4be8e0d87360c0209d8036738edcd4f84e` |
| `pages-taskdetails--terminal-view`                  | 1600  | light | `e4d8cfe375dbaaa747610e3b8666512c27c8b2fe3c5ad6dd8196ecb630c65ec0` |
| `pages-taskdetails--three-agents`                   | 1600  | dark  | `2cc273354bde4a504b5090bd35e330756373b85b6e9cac21af486c38b4efc0e4` |
| `pages-taskdetails--three-agents`                   | 1600  | light | `deb1f2675a7dfc44f46c7974028290b2824b64f403c040a53b6c5072335c3a28` |

</details>

## `states-home`

Briefs: home.md.

**Group rating:** 4/10

### states-home — home, Manager conversation, new conversation (all states)

**Rating:** 4/10. The shell around the page is calm and consistent at every width. The parts this group owns (the composer as the start-page hero, the turns, and the page states for not-found, error, empty, banners and loading) still read as developer scaffolding. Light theme loses several affordances and fails contrast in the banners and the error box.

Capture notes (not design findings): the component stories (`home-conversation-turn--*`) draw the turn on a dark Storybook canvas even in "light", and render in a fallback Helvetica/Arial rather than the app's sans. Traffic lights on the page stories sit correctly at the window corner. Every page story was captured at 900/1600/1920 only. The brief's 1280 column is missing, so "1280 comfortable" (criterion 11) can't be judged. `pages-home--with-changes-sidebar` is pixel-identical to `pages-home--conversation` (same sha at 1600 light and 1920 dark), so it adds no coverage.

**Findings** (most severe first; severity = blocker | major | minor):

1. [blocker] New conversation: the intro and the input are separated by a screen-height void, and the input doesn't read as an input. "What should the Manager work on?" sits at y≈427 and the composer's text area starts at y≈848, a gap of about 360 px (HOME-8 ≤ 160 px; §8 anti-pattern). The composer has no boundary of its own. It is a full-width strip split by two 1 px section lines, with an 11 px mono placeholder ("Message the Manager… (Ctrl+Enter)") in dark muted (~2.6:1). No caret or focus is visible (HOME-7, HOME-37, WUI-HF-4/5). Stories: `pages-home--new-conversation` 900/1600/1920 dark, 1600 light (`.../states-home/pages-home--new-conversation-1600-dark-wc-macos.png`, `...-1600-light-...`). The same composer appears on `--empty`, `--loading`, `--server-error`, `--mock-banner`, `--deployment-note` and `--many-branches`. Level: local (HomePageView layout) + shared component (instruction card). Fix: on an empty conversation, centre the composer under the intro (`flex-col justify-center gap-6`, composer `max-w-[720px] w-full`) and dock it to the bottom after the first message. Give the composer a `--surface-input` fill, a 1 px `--border-interactive` (#5a6f9c dark / #7f8a9c light) and `rounded-lg`. Use a 14 px sans placeholder in the raised `--text-muted`, and autofocus the field.

2. [major] Go and the options control are not recognizable controls (HOME-9, HOME-42/43, WUI-HF-7/8). Go is ~42×26 px with an 11 px label. In dark it is a dim navy fill with ~2.5:1 text, so it reads as disabled even when the conversation page has a draft field. In light it is a grey ghost. The settings trigger is a "≡" glyph (≈6 px), bordered in dark and borderless in light. Stories: all page stories, e.g. `pages-home--conversation` 1600 dark vs light (`.../pages-home--conversation-1600-dark-wc-macos.png`, `...-1600-light-...`). Level: shared component (instruction-card footer). Fix: Go = 32 px primary button (`--brand-primary` fill, `--text-inverse` 13 px/600). It gets a real `disabled` look (`opacity` → `--text-muted` on `--surface-hover`) only while the input is empty. The options control = 32×32 `barIconButtonClass` with a sliders icon, tooltip "Advanced launch options", and the same rest state in both themes.

3. [major] Not-found state is a single sentence pinned to the top of the column (HOME-26, HOME-1). There is no heading, no icon and no "New Conversation" button. The title is a bare "…". The composer below still says "Reply to the Manager…", inviting a reply to a conversation that doesn't exist. Stories: `pages-home--conversation-not-found` 900/1600/1920 dark, 1600 light (`.../pages-home--conversation-not-found-1600-dark-wc-macos.png`). Level: local. Fix: a vertically centred empty state: 18 px/600 heading "This conversation no longer exists", one 14 px `--text-secondary` sentence, and a primary 32 px "New Conversation" button. Hide or disable the composer, and set the title to "Conversation not found".

4. [major] Server error: a raw API string, an invented empty state, and light-theme contrast failure (HOME-25, §8 anti-pattern, WUI-HF-4). The tree shows "GET /api/v1/manager/conversations: 500" as the only message, with no Retry, and "No conversations yet." directly under it. In light the error text is pink-on-pink at ~1.7:1. Stories: `pages-home--server-error` 900/1600/1920 dark, 1600 light (`.../pages-home--server-error-1600-light-wc-macos.png`). Level: local + token (error tint). Fix: "Conversations could not be loaded" (13 px `--text-primary`) + a `Retry` secondary button (28 px). Put the request in an 11 px mono `--text-secondary` details line. Suppress the group's empty line while in error. Use a `--status-error`-derived text tone (red-700 in light, red-300 in dark) on a 8–10 % error tint, with a 1 px error border.

5. [major] Mock banner and deployment note are illegible in light, and the note wraps (HOME-27, HOME-41, WUI-HF-4). Both are 11 px Tailwind `amber-300`/`sky-300` on pale tints (≈1.4–1.7:1 in light). They have no icon and no dismiss. The deployment note wraps to 2 lines at 900 and 1600 (~42 px tall). The note's copy is internal ("ux-ledger's demo daemon"). Stories: `pages-home--mock-banner` 900/1600/1920 dark, 1600 light; `pages-home--deployment-note` 900/1600/1920 dark, 1600 light (`.../pages-home--deployment-note-1600-light-wc-macos.png`). Level: token + local. Fix: a shared `InlineNotice` (warning/info variants). Use a 12 px label in `--status-warning-text` / `--status-info-text` (≥ 4.5:1 on their 8 % tint in both themes), a 14 px icon and a dismiss ✕ (24×24), height ≤ 28 px with `truncate` and a tooltip for the full text. Rephrase the copy in user terms.

6. [major] Turns waste vertical space and repeat headers per fork (HOME-13, HOME-14, HOME-16). Every turn has its own header row (avatar + bold speaker + 10 px mono `fork-a1`), so a two-line turn is ~85 px. The two consecutive Manager turns from different forks each get a header. There is no model mark: in the component story the model is a text label "GPT 5" at ~10 px, ~2:1 in dark. Stories: `pages-home--conversation` 1600/1920 dark, 1600 light; `home-conversation-turn--manager`, `--with-citations` 1280 dark/light (`.../home-conversation-turn--with-citations-1280-dark-wc-macos.png`). Level: shared component (`ConversationTurnCard`/`ActivityCard`). Fix: put the avatar in a 28 px gutter with speaker and text sharing the first line. Collapse consecutive same-speaker turns (no header). Move the fork id to a hover tooltip, and render the model as a 16 px avatar-mark top-right with the name in its tooltip. Target a ≤ 72 px two-line turn and 8–12 px gaps.

7. [major] Inline code in turns is heavy in dark and breaks mid-identifier. Inline code renders as near-black (#05070c-ish) blocks on the blue-black page, the loudest thing in the feed. `specs/Manager-Agent.md` and `ux-ledger` wrap at the hyphen across lines ("specs/Manager-⏎Agent.md", "ux-⏎ledger") at 900 and 1600. Stories: `pages-home--conversation` 900/1600 dark, `pages-home--no-changes-sidebar` 900/1600 dark (`.../pages-home--conversation-1600-dark-wc-macos.png`). Level: shared component (feed Markdown `code`). Fix: inline code `background: var(--surface-inset)` at a ≤ 1.2:1 step from the page (e.g. #1a2440 dark), `padding: 0 4px`, `rounded`, `font-size: .9em`. Add `overflow-wrap: anywhere` only for long tokens, and keep `white-space: nowrap` for code under ~24 ch.

8. [major] Prose measure is uncapped at 1920 (HOME-15, WUI-HF-1). The turn text runs the full ~790 px centre (~120 ch per line, e.g. "I keep telling agents … level-triggered ledger for AREQs." on one line). The alternating turn tint stops short and reads as a band. Stories: `pages-home--conversation` 1920 dark, `pages-home--no-changes-sidebar` 1920 dark, `pages-home--conversation-started-by-an-event` 1920 dark (`.../pages-home--conversation-1920-dark-wc-macos.png`). Level: shared component (feed column). Fix: `max-width: 72ch` on the turn text block, left-aligned to the avatar column. Keep the row tint ≤ 1.1:1 (HOME-40), or drop the tint and use a 2 px author rail.

9. [major] The event-started conversation lacks its event row and its waiting question (HOME-21, HOME-22). The page shows one Manager turn only. There is no system row naming "Release gate failed on macOS · 0.6.17" and no question rows at the top. Stories: `pages-home--conversation-started-by-an-event` 900/1600/1920 dark, 1600 light (`.../pages-home--conversation-started-by-an-event-1600-dark-wc-macos.png`). Level: local (VM + story fixture). Fix: add a system feed row (event glyph, 13 px `--text-secondary`, link to source) above the first turn, and render the FB-8 question rows.

10. [minor] Empty state guidance and story data (HOME-24, WUI-HF-4). "No conversations yet." / "No active branches." are ~11 px dark muted at ~2.6:1. They don't say how to fill the group. "HISTORY (3)" appears in a supposedly new workspace, and the changes sidebar still shows three proposals. Stories: `pages-home--empty` 900/1600/1920 dark, 1600 light (`.../pages-home--empty-1600-dark-wc-macos.png`). Level: token (`--text-muted` → #8190b6) + story fixture. Fix: 12–13 px `--text-secondary` "No conversations yet — start one above". Empty the history and changes fixtures.

11. [minor] Loading skeletons don't match the real rows and vanish in light (HOME-23). Skeletons are 12 px bars on a 20 px pitch, not 34 px rows. In light they are ~1.05:1 against white. No `/c/<id>` turn skeleton exists. Stories: `pages-home--loading` 900/1600/1920 dark, 1600 light (`.../pages-home--loading-1600-light-wc-macos.png`). Level: shared component (tree skeleton). Fix: skeleton rows at 34 px with a 12 px dot + bar. In light use a `--surface-hover` fill (#eef1f5, ≥ 1.2:1), and stop the shimmer after 3 cycles.

12. [minor] No-changes placeholder uses internal jargon (HOME-29). The text "(the changes sidebar, coming from the ux-changes track)" is under an 11 px uppercase "CHANGES" header that looks like a section label, not an empty state. Stories: `pages-home--no-changes-sidebar` 900/1600/1920 dark, 1600 light. Level: local. Fix: centred neutral empty state: "Nothing to review yet. requirements the Manager proposes will appear here." (13 px `--text-secondary`).

13. [minor] At 900 the new-conversation intro runs edge to edge of the 352 px centre column. The side padding is ~2–4 px, versus ≥ 16 px required (HOME-32). Stories: `pages-home--new-conversation`, `--empty`, `--loading`, `--server-error`, `--mock-banner`, `--deployment-note`, `--many-branches` 900 dark (`.../pages-home--new-conversation-900-dark-wc-macos.png`). Level: local. Fix: `px-4` on the intro container, `max-w-[60ch]`.

14. [minor] Avatars: the "You" avatar is orange "Y" on dark brown (~2:1) in dark and peach on peach in light. The Manager "M" is teal on dark teal. The letters are ~9 px. Author colour coding (HOME-12) is too faint to separate speakers at a glance. Stories: `home-conversation-turn--yours`, `--manager` 1280 dark/light; `pages-home--conversation` 1600 dark/light. Level: shared component (avatar). Fix: 20 px avatars with 11 px/600 letters. Use a solid author fill with `--text-inverse` letter (≥ 4.5:1), or a 1.5 px author-colour ring on `--surface-hover`.

15. [minor] Citation chip is under target and low contrast (HOME-17, WUI-HF-7). The chip is ~22 px high. The "1" index and the title "Level- vs edge-triggered" are ~10–11 px muted (~2.5:1 dark). It has no visible link affordance. Stories: `home-conversation-turn--with-citations` 1280 dark/light. Level: shared component. Fix: 24 px chip, 12 px label in `--text-secondary`, a 1 px `--border-interactive`, a hover `--surface-hover`, and an external/file icon.

16. [minor] Advanced Launch is titled "Advanced Launch Task" on the home page and offers task launch shortcuts (tab/split/focus variants) that don't apply to a Manager message. In dark, Apply has a cyan glow (style target: no glow) and the off toggle's track is invisible against the dialog. The "Enter Apply · Esc Cancel" hints are link-blue. Stories: `pages-home--advanced-launch-open` 900/1600/1920 dark, 1600 light (`.../pages-home--advanced-launch-open-1600-dark-wc-macos.png`). Level: shared component (dialog; judged fully in `popups`). Fix: title "Advanced launch options". Hide launch shortcuts when Send to ≠ Coding task. Remove the `shadow-[glow]` on primary, give the toggle off-track a 1 px `--border-interactive`, and use hint labels in `--text-secondary`.

17. [minor] (excluded area: top bar) The origin tag "STARTED BY THE MANAGER (EVENT)" is 10 px uppercase muted (HOME-4, HOME-38). `live: fork-b7` is 10 px mono with no label (HOME-5). Settle is plain text in dark but a bordered button in light (HOME-6). Share is absent (HOME-3). Stories: `pages-home--conversation-started-by-an-event` 1600 dark/light, `pages-home--conversation` 1600 dark/light.

18. [minor] (excluded area: activity feed) The turn rows inherit the feed's tinted-row treatment. The tints between "You" and "Manager" rows differ noticeably in dark (≈1.15:1), so turns look like stacked bands rather than one chat. Stories: `pages-home--conversation` 900/1600 dark.

19. [minor] Light theme: "New Conversation" in the left sidebar is pale blue text on pale blue (~2.3:1), and the "PROPOSED" chips are cyan on light cyan (~1.6:1). Both are owned by the sidebars, but they dominate every light capture here. Stories: all 1600 light page stories.

**Pass/fail:**

- WUI-HF-2: fail. Composer placeholder 11 px mono, fork ids and model label ~10 px, origin tag 10 px, banners 11 px, citation index ~10 px.
- WUI-HF-4: fail. Dark muted placeholder, empty guidance and fork ids (~2.6:1). Light banners (~1.5:1), error box (~1.7:1) and avatar letters.
- WUI-HF-5: fail. The composer has no ≥ 3:1 boundary in either theme. The light "≡" and Go have no boundary.
- WUI-HF-7: fail. Go ~26 px tall, citation chip ~22 px. The options trigger is 28 px but its glyph gives no affordance.
- WUI-HF-8: fail. The options/Go and Settle chrome differs by theme.
- WUI-HF-9: partial. The Advanced Launch trigger shows a cyan focus ring when the dialog is open. Other focus states aren't captured.
- Criterion 7: fail. Composer, Go, settings, citation chips and not-found actions aren't recognizable.
- Criterion 8: partial. The dialog has a clear edge and backdrop in both themes. Glow on Apply, invisible off-toggle in dark.
- HOME-1/7/8/9/13/14/15/21/22/24/25/26/27/29/32/37: fail. HOME-28 not verifiable: no "Show all (286)" is visible in viewport, and `plan-0`, `plan-1`… are listed inline. HOME-30: pass (top and status bar unchanged, centre hidden). HOME-31: pass by eye (same columns as the task page).
- Window controls safe area: pass on every page story. The lights are centred on the 32 px bar axis, and the first control starts at ~80 px with no collision. Component stories: capture artifact only.

**Top 3 fixes:**

1. Rebuild the composer as a real input and hero. Use `--surface-input` + 1 px `--border-interactive`, a 14 px sans placeholder and autofocus. Centre it under the intro on an empty conversation, then dock it. Go becomes a 32 px primary button and settings a 32 px sliders icon button.
2. Replace the page-state scaffolding with a shared `EmptyState` (heading + sentence + action) and a shared `InlineNotice` (warning/info/error variants using status-derived text tokens ≥ 4.5:1 in both themes, icon, dismiss, ≤ 28 px). Apply them to not-found, server-error (with Retry, no invented empty line), empty, no-changes, mock banner and deployment note.
3. Compact the turn: avatar gutter, speaker on the first line, consecutive same-speaker turns merged, fork id in a tooltip, model as a 16 px mark. Cap prose at `max-width: 72ch`, lighten inline code to `--surface-inset` with no mid-identifier breaks, and use ≥ 4.5:1 avatar letters.

**Cross-cutting notes:**

- Dark `--text-muted` (#475c85) still drives placeholders, empty-group text, fork ids and metadata on every surface. Raise it to ~#8190b6.
- Tailwind `amber-300`/`sky-300`/`red-300` used as text on light tints fails everywhere a banner or alert appears. Needs `--status-*-text` tokens per theme.
- The instruction card (composer) has no control boundary in either theme. This affects the task page too.
- Inline `code` in feed Markdown uses a near-black fill and breaks at hyphens. This is likely the same in the task-page feed.
- Primary button glow (`Apply`) is a neon-theme leftover. Check every dialog footer.
- Component stories render on a dark canvas in light and in a fallback font, so the Storybook decorator doesn't apply the theme or app font to `home-*` stories.

<details><summary>Captures reviewed (66)</summary>

| Story                                          | Width | Theme | SHA-256                                                            |
| ---------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `home-conversation-turn--manager`              | 1280  | dark  | `1b029bf9ec0726c17314658d126a1a67294457914c86b114f27a5c46c78ba8ae` |
| `home-conversation-turn--manager`              | 1280  | light | `cdfb1c7dbf2b0c0ba8723d480c0f049feb4315c6e6aa119c79d9f5df87ba3e49` |
| `home-conversation-turn--with-citations`       | 1280  | dark  | `39e5095925a954487675522066e29c997e11eea765335efe58e4b4e55ada4287` |
| `home-conversation-turn--with-citations`       | 1280  | light | `85f293f436cb4f9eeb8183af0ca04c252884162c67291eeefa132e90c2386130` |
| `home-conversation-turn--yours`                | 1280  | dark  | `fc2ce87d8aba4df2c7575c33a6e7887b0e06906d42a58518d2dbd93166b871c7` |
| `home-conversation-turn--yours`                | 1280  | light | `ddcbac36886a73ef290cedf6918baa730afe30644e0555c1d607a85009c221f9` |
| `pages-home--advanced-launch-open`             | 1600  | dark  | `bce8055316ac05831482ad769b6dfc567527d2e754dbcecc1d8ea00ed6006d51` |
| `pages-home--advanced-launch-open`             | 1600  | light | `d81026a69f9f9a8dcd872e3f39d499d9f2f1c1592645654b16a690fb431ea79b` |
| `pages-home--advanced-launch-open`             | 1920  | dark  | `9f14a5c4c40ac6fe4f44bb0d0768bc590dddcf741c27757315d9175c814722d5` |
| `pages-home--advanced-launch-open`             | 900   | dark  | `adbc0fefad142d1d90af101569347ef4c0362da7dc80b65b4cd0573e7208b5cb` |
| `pages-home--changes-sidebar-maximized`        | 1600  | dark  | `e5f3eb19e5fb23c510e6aca9424df879084dc7cbd88ebf72ac69398b6d3944be` |
| `pages-home--changes-sidebar-maximized`        | 1600  | light | `0049a75755f4c92f3fcef80993bdcba73a4fb465fe73c11c4590cbd9c5031841` |
| `pages-home--changes-sidebar-maximized`        | 1920  | dark  | `bef729d0672debde4917c134997528305b06a2634a82a7742bdc82378c691726` |
| `pages-home--changes-sidebar-maximized`        | 900   | dark  | `55fc8ae1b3a707facbb56e2b84d0f372a8ff7ee926fe77fb4b025736f3c0f1d5` |
| `pages-home--conversation`                     | 1600  | dark  | `37de895c2f6d5b8380a3413ad079dd0a052757bfe0ad06cb00ba705665b6ac87` |
| `pages-home--conversation`                     | 1600  | light | `79431e1039d7269cc3f763dfe29542e2b3845a9802018dfe60a9253da535df35` |
| `pages-home--conversation`                     | 1920  | dark  | `7e37e4bbe6c775282610c455856f425da17e86d962a1c9b8ffd2c21fd7c72e69` |
| `pages-home--conversation`                     | 900   | dark  | `9135a8f5a7dc654bd51bf0714a8ab7c1d5bd30f3bc28020a1d275a2bfa9249fd` |
| `pages-home--conversation-not-found`           | 1600  | dark  | `591e4a229f730fd587680426bceda27cb0e9e5fe178db7c5f764ce35d6157377` |
| `pages-home--conversation-not-found`           | 1600  | light | `f00bd6a6d4746d2f7c5e840dc72c68ccb4fbeaea28aa02050b374e7001dcb6eb` |
| `pages-home--conversation-not-found`           | 1920  | dark  | `7e3e13489ceb6ba0cdd98237dc69b23691aae70fce8bc33bdd05a53dbed2db11` |
| `pages-home--conversation-not-found`           | 900   | dark  | `2593dc4352fc18a069790512de370fa9c5e7e37ebefcde2a65b8008328237e89` |
| `pages-home--conversation-started-by-an-event` | 1600  | dark  | `5ce2d1905767786db07bdec5bb6edfe29a825caf89dd796b47039efa54d6ec7d` |
| `pages-home--conversation-started-by-an-event` | 1600  | light | `45c98fd403bce08ba8a68c24f9839be7ae9760f0d9b87b1e74d520dc99178257` |
| `pages-home--conversation-started-by-an-event` | 1920  | dark  | `bbeb11ab92a3e533cdfaa0e4c56bbd6a6fdaa5784d6adbc48a74abb6460fb3ae` |
| `pages-home--conversation-started-by-an-event` | 900   | dark  | `f2c364f6ec47008d1fea54e0d3aa0be0aa92381b4c803eebfa36ca44c51c5319` |
| `pages-home--deployment-note`                  | 1600  | dark  | `e30bb68c9b528b00de04e9b095ce5e5bbfbd293762617a66b1239355c6e13a56` |
| `pages-home--deployment-note`                  | 1600  | light | `58fda0c031ab613f3ab12b2e0bb2c45637542de288df6328a9633db9be3e0bc1` |
| `pages-home--deployment-note`                  | 1920  | dark  | `ba9a2c42c8405cb0a39800874af0837a4693bf3caf567dee83f8b525976aa1e0` |
| `pages-home--deployment-note`                  | 900   | dark  | `ebf9d5b6b3255200d5f07d31f327fc96a78cec54c5c772e3d405916af9068130` |
| `pages-home--empty`                            | 1600  | dark  | `b06ec0ffda3a9e4346d13a6b0a71509bfe92220afbb0fb4a9ff341f0a9ef949e` |
| `pages-home--empty`                            | 1600  | light | `0caf50043aebcb85a7d69e3f84af2df6e11d081750c6741ed149a40661c0b84c` |
| `pages-home--empty`                            | 1920  | dark  | `d1bc67070af53b58ee440f70d301790ffb9d9121eec8173dd51ebc0154609818` |
| `pages-home--empty`                            | 900   | dark  | `429820b06a3c3b3a84c9dc677117b1ebf9b28425f645033094a992f88cbc8ada` |
| `pages-home--left-sidebar-maximized`           | 1600  | dark  | `e607d4060f664fdad9114fb43ab47a40b2b32c88ff7e288653a9f04020f93a81` |
| `pages-home--left-sidebar-maximized`           | 1600  | light | `52a86809bf1508256ce6058691388a828f19ed9110550062f539666515d67e86` |
| `pages-home--left-sidebar-maximized`           | 1920  | dark  | `c4a4945bc1852d99c887b880c9a7fe6bf06e8d31de6c639cface158699aa7df6` |
| `pages-home--left-sidebar-maximized`           | 900   | dark  | `d8634b4c5b9485ec56610d4cac51b7cb352ec2bcf77588f219037e8bffba8ca0` |
| `pages-home--loading`                          | 1600  | dark  | `e0f5dd10a0d9c4b73b36c51da6dd4833f55f7bb4e72662eabcd4a1b093f62fd3` |
| `pages-home--loading`                          | 1600  | light | `c8cb31f37e8dc9f5b5f3e1bb52c7ca56a7391082a1274b42c893d704c264b33b` |
| `pages-home--loading`                          | 1920  | dark  | `c612f9d79550b07756b96f792066d9cb498776b1c603bda2b8f648a72e0f79c8` |
| `pages-home--loading`                          | 900   | dark  | `79f708b263befe5549805a801a9dc5ebac50ded5a3881d22f39b1618b3f6d61f` |
| `pages-home--many-branches`                    | 1600  | dark  | `86375e355915efaf1dca8fbed72bbd11d3b296cfe88a4769edbd6151590c47bc` |
| `pages-home--many-branches`                    | 1600  | light | `e2156e2eb0b4f0decaf947550ebd4585dd9adcf1035b5d9f5103c5f4cd993658` |
| `pages-home--many-branches`                    | 1920  | dark  | `d5fa9def4accb61fdc9443b68c80014ea33cf64f0de47dc0fab26598333122c5` |
| `pages-home--many-branches`                    | 900   | dark  | `0bd778b783b404df37e6c0d3d97832618738b61057353d5fd77ddb51b49b4e20` |
| `pages-home--mock-banner`                      | 1600  | dark  | `557bf5bd73e9a020b4c550e2b36782837991e2c12b8764f9275eefef16c54f59` |
| `pages-home--mock-banner`                      | 1600  | light | `06db4e1adf7b519f6fd2d86f5806f6092c46acf35299951142c0b0b6fb0a63e1` |
| `pages-home--mock-banner`                      | 1920  | dark  | `0bb901f04809e35167fc5eb3f665f7028a38068081a66674938585aaccee69b0` |
| `pages-home--mock-banner`                      | 900   | dark  | `4852286e1703d709301f1c3df1625e256c9f842e9f260272473294e289399244` |
| `pages-home--new-conversation`                 | 1600  | dark  | `69602178f6c2c13d6e72b04033c6fff99f5b8c98bd012f511421284458e643ac` |
| `pages-home--new-conversation`                 | 1600  | light | `2b93553e4e00f42125a986bec5db755bea37fd8be9a8006243252cc70dfdc538` |
| `pages-home--new-conversation`                 | 1920  | dark  | `abc088d8c6c7e78356ab15b76d9efc190f15fadb64f2d859f2f5bb59471799ac` |
| `pages-home--new-conversation`                 | 900   | dark  | `99a252986db5d80929d86d97614c34db38e38586cf1093ae72e191ba035a0eaa` |
| `pages-home--no-changes-sidebar`               | 1600  | dark  | `8bab30f6341fcbe3dd6f4bd20acfc90bbbc4570597c510cf1c5a8cffbd49cc89` |
| `pages-home--no-changes-sidebar`               | 1600  | light | `13128567e5bfdf2d2286e39f04e9046be10f120f475a5f1284bcf910b5d67ab9` |
| `pages-home--no-changes-sidebar`               | 1920  | dark  | `4bf3303c178dc0a1d487305bb5e14ae61d7534a16423e45b77cf6160caa38a5b` |
| `pages-home--no-changes-sidebar`               | 900   | dark  | `e6d506cb3c6955152783a52e1333d3fcaa96a59eb81b23442f1cc2ee3097eb1f` |
| `pages-home--server-error`                     | 1600  | dark  | `55aa6fc07a921404665fbe08389585f252dc1753e23f16b9ddb202de95a4f10e` |
| `pages-home--server-error`                     | 1600  | light | `053dc6280a5358090f830f361af738b096b9c1bc9bbad95d4c084aa9752715eb` |
| `pages-home--server-error`                     | 1920  | dark  | `30dc14eb6e22c05669f2d40ae942e2f429b35f085bf8aaa95fc48f307f22b45f` |
| `pages-home--server-error`                     | 900   | dark  | `df3bcada195d91e739b688b8670abd5be486bb4c058c670c97d3ca2b1d619c0d` |
| `pages-home--with-changes-sidebar`             | 1600  | dark  | `4e9e74578ffcea8f1077ba5bbf5105a880929f60c5207d2fc2ea4ddf452289a2` |
| `pages-home--with-changes-sidebar`             | 1600  | light | `79431e1039d7269cc3f763dfe29542e2b3845a9802018dfe60a9253da535df35` |
| `pages-home--with-changes-sidebar`             | 1920  | dark  | `7e37e4bbe6c775282610c455856f425da17e86d962a1c9b8ffd2c21fd7c72e69` |
| `pages-home--with-changes-sidebar`             | 900   | dark  | `197652625d08967f154ba3b9c483f203ea25762eb3031bacbd427c134eed47bc` |

</details>

## `states-dashboard`

Briefs: dashboard.md.

**Group rating:** 4/10

### states-dashboard

**Rating:** 4/10. Dark theme is a usable dense card grid that needs tuning. Light theme is broken: cards, progress tracks, action buttons and agent names fade into white, and the page itself has two different card designs and no top bar.

Known capture artifacts, listed here once and not counted as findings: on full-screen component stories (all `task-feed-taskcard--*`, `components-taskfeed-taskfeedheader--*`) the traffic lights are drawn over the story content instead of at the window corner. In `--grid-2-tasks` 1280 they land on the "Implementation" phase badge. Light-theme component stories are rendered on a dark Storybook canvas, so the lower part of each light PNG is navy.

**Findings** (most severe first):

1. [blocker] Light-theme card actions (Stop / Cancel) are almost invisible: about 1.3:1 grey text with no border and no fill. They read as missing. Fails DASH-19, WUI-HF-4, WUI-HF-5 and criterion 7. Stories: `pages-dashboard--default` 1600 light (`.../pages-dashboard--default-1600-light-wc-macos.png`), `task-feed-taskcard--all-states` 1600 light, `--compact-running` 1280 light, `--grid-6-tasks` 1600 light, `--hero-*` 1280 light, `--phase-comparison` 1600 light. Level: shared component (TaskCard action button, probably a `white/x` / `text-white/40` ghost style). Fix: use the shared secondary button: `border-[var(--border-interactive)]` (#7f8a9c light), `text-[var(--text-secondary)]`, 12 px label, 24–28 px tall, hover `--surface-hover`. Stop gets a red hover only.
2. [blocker] Light-theme cards in the normal state have no visible boundary (the card is white on white). Only the paused (amber) and feedback (cyan) cards show an edge. Fails DASH-54, DASH-66, DASH-69 and WUI-HF-5. Stories: `pages-dashboard--default` 1600 light (cards 1, 2, 4), `task-feed-taskcard--all-states` 1600 light (cards 1 and 4), `--grid-6-tasks` 1600 light, `--grid-2-tasks` 1280 light, `--grid-3-tasks` 1600 light, `--hero-research`/`--hero-implementation` 1280 light, `--compact-*` 1280 light. Level: token + shared component (TaskCard `bg-white/[0.05]` with `border-white/x`). Fix: card `bg-[var(--surface-card)]` (#f3f3f3 light), or keep white with `border-[var(--border-default)]` darkened to about #c9d1dc and a subtle `shadow-sm`. Dark: keep the current 1 px border.
3. [blocker] The empty-state heading "No tasks" is invisible in dark (dark navy on near-black, about 1.3:1). The empty state also has no primary action, and the page has no draft card, so there is nowhere to start. Fails DASH-27, DASH-70 and WUI-HF-4. Stories: `pages-dashboard--empty` 1600 dark (`.../pages-dashboard--empty-1600-dark-wc-macos.png`), 900 dark. The light version is fine. Level: local (`text-gray-900`). Fix: heading `text-[var(--text-primary)]` 14 px/600, body `--text-secondary`, and add a "New conversation (Ctrl+N)" secondary button, or keep the draft card on top as in the Default story.
4. [major] The light-theme progress-bar track is invisible. The fill floats alone and the `N/M` count is separated from it by a blank gap. A 0/N bar (research, planning, failed) shows only a count with empty space to its left. Fails DASH-13, DASH-56 and criterion 12. Stories: `task-feed-taskcard--all-states` 1600 light, `--grid-6-tasks` 1600 light, `--hero-research`/`--hero-planning` 1280 light, `--phase-comparison` 1600 light. Level: shared component (progress track `bg-white/x`). Fix: track `bg-[var(--surface-inset)]` (about #e2e8f0 light, #1e293b dark). Fill `--status-info`/blue-600 in light, so the fill reaches ≥ 3:1 against the track.
5. [major] Light theme reverses emphasis in the panels. The in-progress milestone ("Board System") and the active research threads are drawn faintest (about 1.5:1), while pending and done items are dark. The dark theme does the opposite, which is the correct direction. The light theme also drops the agent name ("Claude Opus 4.6") from the status line entirely: it renders as white text. Fails DASH-14, DASH-16, DASH-55 and criterion 12. Stories: `task-feed-taskcard--hero-implementation` 1280 light, `--hero-research` 1280 light, `--grid-1-task` 1920 light, `--grid-2-tasks` 1280 light, `--phase-comparison` 1600 light, `pages-dashboard--default` 1600 light (agent name and "Thoughts:" row missing or faint). Level: shared component (hard-coded `text-white`, `text-white/40`, `text-violet-300` / `text-blue-300`). Fix: active item `text-[var(--text-primary)]` + weight 500, pending `--text-secondary`, done `--text-muted` + line-through, agent name `--text-secondary`. Swap `-300` hues for `-700` in light.
6. [major] The dashboard page and the TaskCard stories show two different card designs. The page cards have Stop+Cancel, no progress bar, no phase badge or summary, a small grey ✓ for completed, and a ⏸ tile for paused. The component cards have progress, phase badge, summary, a timed activity list, a green ✓, and an amber dot for paused. The paused card also differs in actions: Stop+Cancel on the page, none in `--grid-6-tasks` / `--all-states`. Fails DASH-20 and DASH-71 (one family). Stories: `pages-dashboard--default` 1600 dark vs `task-feed-taskcard--grid-6-tasks` 1600 dark. Level: shared component (SessionCardView vs TaskCard). Fix: give SessionCardView TaskCard's frame, glyph set, pill and activity-row components, and use one action set rule (paused shows Resume/Cancel).
7. [major] Below WUI-HF-2 / DASH-50 minimums: card metadata, status pills, activity rows, phase badges and the Stop/Cancel labels are about 10 px. The filter controls are about 10–11 px mono. The research and milestone panel rows are about 10 px. Stories: all `task-feed-taskcard--*`, `pages-dashboard--default` (all widths), `components-taskfeed-taskfeedheader--*` 1280. Level: shared component (`text-[10px]`). Fix: pills and badges 11 px/500; metadata and activity rows 11 px with a fixed 16 px line; action and filter labels 12 px.
8. [major] The filter bar (All repos / All Sessions / Newest) has no boundary and no fill, so the three controls read as plain text. They are set in mono (WUI-HF-3). "Newest" has a roughly 40 px gap before its chevron. The repo mark is a roughly 16 px tile with a 6 px glyph. Fails DASH-4, DASH-6, DASH-78 and criterion 7. Stories: `components-taskfeed-taskfeedheader--default` 1280 dark/light, `pages-dashboard--default` 1600 dark, `pages-dashboard--empty` 1600 light. Level: shared component (FilterSelect). Fix: 28 px tall, `bg-[var(--surface-input)]`, `border-[var(--border-interactive)]`, `rounded-md`, Manrope 12 px, chevron 4 px after the label (`w-auto`), repo glyph ≥ 10 px.
9. [major] `--with-status-filter` renders byte-identical to `--default` (same sha256 in both themes), so the active-filter state (DASH-5) is neither shown nor verifiable. Stories: `components-taskfeed-taskfeedheader--with-status-filter` 1280 dark/light. Level: story + shared component. Fix: the story must set a non-default status. An active filter gets `bg-[var(--brand-primary)]/10` + `border-[var(--brand-primary)]` + value text.
10. [major] The dashboard page has no shared top bar. A blank band of about 60 px holds only the traffic lights, and the draft card starts at y≈70, so the reserved safe area looks like an accidental gap. Fails DASH-1 and the window-controls safe area. Stories: `pages-dashboard--default` 900/1600/1920 dark, 1600 light; `pages-dashboard--empty` 900/1600. Level: page layout. Fix: render the shared top bar (with its WUI-SH-9 inset) above the dashboard. Otherwise put the filter row or page title in that band, aligned after the traffic-light inset.
11. [minor] Phase colours collide with input-state colours. Planning and "Feature Catalog" use amber (= blocked); Review uses cyan (= feedback); the whole feedback card is tinted cyan. Fails DASH-12 and DASH-72. Stories: `task-feed-taskcard--phase-comparison` 1600 dark/light, `--grid-3-tasks` 1600, `--hero-planning` 1280. Level: shared component (phase badge map). Fix: Research violet, Planning indigo/slate, Implementation blue, Review teal-free (e.g. fuchsia or neutral with an icon). Keep the feedback tint to the chip only, not the card fill.
12. [minor] Pale-on-pale light status pills. "Running" and "Completed" (emerald-300 text on emerald-50) are about 1.8:1, "Paused" amber about 1.7:1, "Failed" about 2:1. The Needs input and Feedback chip preview text is similarly faint. Fails DASH-58 and WUI-HF-4. Stories: every light card story; `pages-dashboard--default` 1600 light. Level: token / shared component. Fix: in light use `-700` text on the `-50` fill with a `-200` border (e.g. emerald-700 #047857 on #ecfdf5 ≈ 5.6:1).
13. [minor] The phase badge sits in different places: above the title on hero and expanded cards, right-aligned on the progress line on compact cards. Light-theme phase badges also show stray yellow corner marks (a focus or outline artifact). Stories: `--compact-running` 1280 light, `--grid-6-tasks` 1600 light, `--hero-implementation` 1280 light, `--grid-2-tasks` 1280 light. Level: shared component. Fix: one position (the right of the status line in every tier) and remove the stray outline.
14. [minor] Activity blocks show uneven blank space. In `pages-dashboard--default` 1600 dark, card 2 has an empty row above "Thoughts", and card 3 has an empty band under "Needs input". The page-story cards in one row have uneven heights (431 vs 481 px). In `--hero-planning` 1280 the Feedback chip touches the feature list with no gap. Fails DASH-45 and DASH-74. Level: shared component. Fix: top-align rows inside the fixed 3×16 px block, use a 6 px gap between sections, and use `items-stretch` (or a fixed compact height) per grid row.
15. [minor] Grid density. At 1600 the page shows 4 columns but only 5 cards (DASH-44 can't be judged, so the story needs ≥ 8 cards). At 1920 the cards are 5-up, which is correct. `--grid-3-tasks` 1600 uses 3 fixed ~455 px columns with a 100 px left inset and leaves about 100 px empty on the right. Level: story / grid. Fix: Default story with ≥ 10 sessions; grid `repeat(auto-fill,minmax(320px,1fr))` with no extra left inset.

**Pass/fail:**

- WUI-HF-2: fail (10 px metadata, pills, actions, filters).
- WUI-HF-4: fail (light actions, agent name, pills, panel rows; dark empty heading).
- WUI-HF-5: fail (light card edges, filter controls, action buttons, light progress track).
- WUI-HF-7: borderline. Dark Stop/Cancel are about 22 px tall; filters are about 20 px (below the 28 px DASH-62 minimum).
- WUI-HF-8: n/a. No icon-button group here; action buttons look consistent across dark cards.
- WUI-HF-9: not captured (no focus/selected story).
- Criterion 7: fail (filters read as text; light actions invisible).
- Criterion 8: n/a (no open popups; the DASH-7 open-filter capture is missing).
- DASH-20/71: fail. DASH-27/70: fail (dark). DASH-12/72: fail.
- Window controls safe area: fail on the page stories (empty 60 px band, no top bar). Component-story overlap is the known capture artifact.

**Top 3 fixes:**

1. Light-theme card system on tokens. Card = `--surface-card` or white + darker `--border-default` (about #c9d1dc). Progress track = `--surface-inset`. All `text-white*` / `-300` hues become `--text-primary/secondary` / `-700` hues. Pills use -700 text on -50 fill.
2. One shared secondary/ghost button for card actions (12 px, 24–28 px, `--border-interactive` border) and a bordered FilterSelect (`--surface-input` fill, `--border-interactive`, 28 px, Manrope 12 px, brand-tinted when active).
3. Raise every 10 px card and filter role to 11–12 px. Unify SessionCardView with TaskCard (glyphs, actions, sections). Fix the empty state (`--text-primary` heading + primary action, keep the draft card).

**Cross-cutting notes:**

- Hard-coded `text-white/40`, `bg-white/[0.05]`, `-300` hues are leaking into light theme. This is probably app-wide wherever cards and chips were styled dark-first.
- Light `--border-default` is too faint (about 1.2:1) to serve as a card/control boundary anywhere.
- Ghost buttons with no border fail affordance in light theme; likely the same in dialogs and the right sidebar.
- 10 px text (`text-[10px]`) for pills/meta likely recurs in the sidebars and the status pills elsewhere.
- Phase/feedback colour collisions (amber/cyan) likely recur in the right sidebar's progress and feature views.
- The page stories have no top bar while other pages do, so check that the dashboard route gets the shell's top bar (WUI-SH-9).

<details><summary>Captures reviewed (34)</summary>

| Story                                                    | Width | Theme | SHA-256                                                            |
| -------------------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `components-taskfeed-taskfeedheader--default`            | 1280  | dark  | `e092eb7a61acb27097dbb57c52adc7b91f4fc6e83a27cbccee5f138a60e731e8` |
| `components-taskfeed-taskfeedheader--default`            | 1280  | light | `edb43d5e7e34a805c2ae0f09ee032ca50fb916e17abaaf6654d1ce485e33a11d` |
| `components-taskfeed-taskfeedheader--with-status-filter` | 1280  | dark  | `e092eb7a61acb27097dbb57c52adc7b91f4fc6e83a27cbccee5f138a60e731e8` |
| `components-taskfeed-taskfeedheader--with-status-filter` | 1280  | light | `edb43d5e7e34a805c2ae0f09ee032ca50fb916e17abaaf6654d1ce485e33a11d` |
| `pages-dashboard--default`                               | 1600  | dark  | `9965323b4c70656c0289c0d8cfd8bdbfc5fcaf5fe720b984f00ae13f15c521d1` |
| `pages-dashboard--default`                               | 1600  | light | `573320428a5f67068f33774d708042fcc918607b7938c332067fca66e05ea5b9` |
| `pages-dashboard--default`                               | 1920  | dark  | `7af065421608f61dcfdf1f138200e863c2e60185ca3274daea3a909b24003ad9` |
| `pages-dashboard--default`                               | 900   | dark  | `315de3f11482fa70e3e859e128d23672c9c5c0031b38e07fedcc32c4ee687664` |
| `pages-dashboard--empty`                                 | 1600  | dark  | `a089afc0abe154092200a510d1e80c7f43fb1b2694a3d3316b4e3042511b6a65` |
| `pages-dashboard--empty`                                 | 1600  | light | `376b272c8b2eb4002558844083fa910c9d5ba22786a54e141dd5f15109a140e5` |
| `pages-dashboard--empty`                                 | 900   | dark  | `8c2d9a9478671074348d1000308e5750655f08817c97afb900766a8aedd70bb7` |
| `task-feed-taskcard--all-states`                         | 1600  | dark  | `ce6be9b5faeb5d1263975ac02d0001cdae6c63e9a86540cd9d9de48076562c62` |
| `task-feed-taskcard--all-states`                         | 1600  | light | `e55afaa95e5db96eeddf4467cf84e73d987ec6437bff14fb7b2ae12ad2e2d30f` |
| `task-feed-taskcard--compact-completed`                  | 1280  | dark  | `63952ab00ebd5bc0e6699dbf006a7c2119301647cdea39d78ba7af58642c7929` |
| `task-feed-taskcard--compact-completed`                  | 1280  | light | `1fd4ec6f5e8551ccc5b5232cf2b101eb8b67a0c20973c2914125e5655165e1bf` |
| `task-feed-taskcard--compact-running`                    | 1280  | dark  | `b64c9a65e089a51e13dfed11d0d66de9d0f834474b40e3059f14b596a1bbcb2c` |
| `task-feed-taskcard--compact-running`                    | 1280  | light | `e388a2afd95d0495f63b335307f1b9cd1d993c797abc775d6a3c66f17348ec06` |
| `task-feed-taskcard--grid-1-task`                        | 1920  | dark  | `2518cfb09ceba174bc34eb08beaa7ffc4d715ad162b2437659934dd19bb4b7fb` |
| `task-feed-taskcard--grid-1-task`                        | 1920  | light | `fbd6596bcae13baa0d6c9666412d3e068765d13f89f130e79697ae36a417173f` |
| `task-feed-taskcard--grid-2-tasks`                       | 1280  | dark  | `3618c3f134104764a749b4f6c03d972c85db38ac86de79394d906fc28e515bb8` |
| `task-feed-taskcard--grid-2-tasks`                       | 1280  | light | `7a61e44d06c1f2857591d2343eed06129df6dbb7fed2753ff4fb25f5fc8e00e4` |
| `task-feed-taskcard--grid-3-tasks`                       | 1600  | dark  | `e7d84b52ab8b4c67e69648f53f6e33591c074033e6810289b4eb6adbfacdb534` |
| `task-feed-taskcard--grid-3-tasks`                       | 1600  | light | `d52cac2e9bc6ea27039a752e7fd4d9fae14695d54a382aa323ffeac2f3830b29` |
| `task-feed-taskcard--grid-6-tasks`                       | 1600  | dark  | `eb284d02b399a2e1164f92592213460734785091a13db7fc16b31e186beb673f` |
| `task-feed-taskcard--grid-6-tasks`                       | 1600  | light | `4a9563cbce0484b3b529bd26ff74f6204cfdfaca9005c378a10b6da9724eb0e7` |
| `task-feed-taskcard--grid-6-tasks`                       | 900   | dark  | `86a8ac6d1508f8c4fbfd28876fcb23d565b6ba7cd3fb67384204d12ba7fe37c2` |
| `task-feed-taskcard--hero-implementation`                | 1280  | dark  | `0576d4f64fc7e64ff7848d68cee4ece5bc8d8cf10b31db208b31363d501268cb` |
| `task-feed-taskcard--hero-implementation`                | 1280  | light | `1a5a4571eb0da33830b42fa3bc91eb841ded297e860e0b57cb35184b15b98f16` |
| `task-feed-taskcard--hero-planning`                      | 1280  | dark  | `8aaec52dc120736626cd5a7606bc85175029a8033008faf723dfe7b39b26bc46` |
| `task-feed-taskcard--hero-planning`                      | 1280  | light | `ad61af30bb160c9649c0bdd3f01d13ec43c807e96459e8141ad198dc6ea2b246` |
| `task-feed-taskcard--hero-research`                      | 1280  | dark  | `56834d30647b16b91a2326df3bda8c1c4666e0248be0b705ee165c9e85aa19a5` |
| `task-feed-taskcard--hero-research`                      | 1280  | light | `38dfea3eedfeb1958bf7d89a47cb8b60f9bba12697ac057c0c5181a64d992c6e` |
| `task-feed-taskcard--phase-comparison`                   | 1600  | dark  | `70ecee394a8ed389e3afe19b2e7eae7e840ad99429f475a12126a185ae7e1faf` |
| `task-feed-taskcard--phase-comparison`                   | 1600  | light | `4ff5df007ed7a8fb9a1f76d774d24b1f979aa8615008076add3283ebf2c914d2` |

</details>

## `states-workspace-index`

Briefs: workspace-index.md. **Excluded from fixes in this campaign** (being changed elsewhere; findings routed to the operator).

**Group rating:** 5/10

### states-workspace-index

**Rating:** 5/10. The page reuses the shell correctly and the cards are readable, but the default issues view is a wall of red `OPEN` pills, raw org markup and low-contrast mono metadata. Every non-happy state (loading, not-hosted) shows `0 of 0` and raw strings. The switcher counters are misaligned and cryptic, and the stale accordion stories contradict the 2026-11-24 amendment.

Capture artifacts (ignored below): light-theme component stories sit on a dark Storybook canvas, and Manrope does not load (fallback sans).

Base path for PNGs: `baseline/states-workspace-index/`, named `<story>-<width>-<theme>-wc-macos.png`.

**Findings** (most severe first):

1. [blocker] Issue status pills: every listed issue is a red-tone `OPEN` pill, so the default view reads as an alarm wall (WSI-26, hard gate). Stories: `pages-workspace-index--issues` 900/1600/1920 dark and 1600 light, `--issues-nothing-selected` 1600 both, `--issues-grid-accordion` 1600 both. Level: shared component (status pill tone map). Fix: map `open` to `--status-neutral` (or the brand tint) at 10–15 % fill with `--text-secondary` text. Keep error tone for nothing in the issue set. Use `--status-active` for `in_progress`, `--status-warning` (darkened text in light) for `provisional`, and a warning _outline_ for `nonconforming`.
2. [blocker] requirement stage tones: `APPROVED` and `PLANNED` share one orange tone, and `PROPOSED` amber is barely different in dark (WSI-26). Stories: `--areqs` 1600 both, `--areq-planned` 1600 both, `--areqs-grid-accordion` 900/1600/1920 dark. Level: shared component (status pill). Fix: proposed = `--status-warning`, approved = `--brand-primary` tint, planned = `--status-active` (blue/violet) tint, implemented = `--status-success`.
3. [blocker] Not-hosted state: the raw sentence "The index is not available for this workspace: workspace ws-client-projects is not hosted by this server" sits under live tabs, filter, Sort and `0 of 0`. It names the workspace by id while the crumb says `agent-harbor` (WSI-45, WSI-47, hard gate). The text is also muted, about 2.6:1 in dark (WUI-HF-4). Stories: `--not-hosted` 1600 dark/light. Level: local plus a shared empty-state style. Fix: use the centred empty-state component (icon, 14 px heading "Client Projects isn't hosted by this server", 13 px `--text-secondary` body). Disable filter and sort (`aria-disabled`, `--text-muted`), hide the count, and set the story's crumb to the page's workspace.
4. [major] Loading state: the count shows `0 of 0` (WSI-12/42). Skeletons are blank 80 px slabs, not card-shaped. The right sidebar shows the "Select an issue…" hint while the listing loads (WSI-35). Stories: `--loading` 1600 dark/light. Level: local. Fix: render no count while `loading`. Build the skeleton from a pill bar (40×16), two title lines (60 %/85 % × 12) and a meta line (70 % × 10) on `--surface-card`. Render the sidebar empty while the listing loads.
5. [major] Raw org markup on cards: area lines print `=crates/ah-voice/src/correction.rs=;`, `(=refuse_connectors_before_launch=)` and similar (WSI-16, hard gate). Stories: `--issues` all widths/themes, `--issues-nothing-selected`, `--issues-grid-accordion`. Level: shared (`org-to-markdown` / card text reducer). Fix: strip `=…=` and `~…~` markers to plain mono text in the area line.
6. [major] Centre toolbar geometry: it is one row with the filter box at New Conversation's y (≈80 px). Its bottom rule sits at ≈107 px, against the left header rule at ≈149 px. At 900 it wraps to three rows: the `Sort` label drops to its own line and the filter chip `!filed,…,in_progress` plus `45 of 60` are clipped (WSI-7, WSI-11, hard gate). Tabs are about 24 px tall (WSI-8). Stories: `--issues` 900/1600/1920 dark, `--areqs` 1600, all accordion stories. Level: local (toolbar layout). Fix: use two rows. Row 1 holds the tabs (h-8, ≥28 px) with count and sort aligned right, at the height of New Conversation's row. Row 2 holds `HistorySearch` full width with its top edge at the left filter's y. The chip wraps or truncates by whole token.
7. [major] Count and secondary mono metadata use `--text-muted`, about 2.6:1 in dark: `45 of 60`, `Sort`, the recorded dates `2026-11-21`, area lines, `specs/…:528`, milestone chips, the `File`/`Spec` keys and `[status:approved]` (WUI-HF-4, WSI-63, hard gate). The count also lacks its noun (`45 of 60 issues`, WSI-12). Stories: all page stories, dark. Level: token. Fix: dark `--text-muted` → `#8190b6`, or move these roles to `--text-secondary`.
8. [major] Selected card and deep link: `--areqs` opens with `WSIX-REQ1` selected but scrolled off-screen. The top card is also cut under the toolbar (WSI-28, hard gate). In light, the selected card's border is a pale blue, about 2:1 on the grey card fill, with almost no fill step versus rest. Stories: `--areqs` 1600 both, `--areq-planned` 1600 light, `--issues` 1600 light. Level: shared (list selection). Fix: on load call `scrollIntoView({block:'nearest'})` with toolbar `scroll-margin-top`. Selected = 2 px `--brand-primary` border (≥3:1 on white) plus a `--brand-primary`/8 % fill.
9. [major] Switcher counters: issue counters start at different x per row (`809` box ≈315 px vs `0` box ≈327 px) (WSI-49, hard gate). The two glyphs are about 9 px and look alike, with no caption, so a reader can't tell issues from requirements without hovering (WSI-50). Stories: `components-workspaceswitcher--with-index-counters` 1280 both, `shell-top-bar--workspace-switcher-open` 1280 both. Level: shared component (`WorkspaceIndexCounters`). Fix: put the counters in a fixed 2×44 px grid column right of a fixed check slot. Use 12 px glyphs with distinct silhouettes (circle-dot vs list-check), `tabular-nums`, and add a 10 px `Issues · AREQs` caption above the column.
10. [major] Counter skeletons and the unknown state: loading skeletons are empty bordered boxes that read as blank buttons, not a pulse skeleton (WSI-53). In `--with-index-counters` the `Open Source` row shows two empty bordered boxes instead of nothing, which is ambiguous between unknown and loading. Stories: `components-workspaceswitcher--index-counters-loading` 1280 both, `--with-index-counters` 1280 both. Level: shared component. Fix: skeleton = borderless `--surface-hover` fill with `animate-pulse` (off under reduced motion). An unknown row renders an empty spacer with no border.
11. [major] Right-sidebar contents. The drawer table has a generic `Property | Value` header row. At 900 its values are clipped at the sidebar edge and the file path breaks one word per line (WSI-32, WSI-31). The spec-section disclosure is open by default and repeats the card text verbatim (WSI-34). Section headings (`Requirements`, `WSIX-REQ1: …` with a boxed `[status:proposed]`) render at 16–18 px bold, as loud as the 16 px title (WSI-61). Milestone status is pushed to the far right edge and printed as `partially_completed` (WSI-33, WSI-21). Prose runs about 100 ch at 1600 and 130 ch at 1920 (WSI-37, WUI-HF-1). Stories: `--issues` 900/1600/1920 dark, `--areqs` 1600 both, `--areq-planned` 1600 both. Level: local (contents renderer). Fix: drop the thead; use `grid-template-columns: max-content 1fr` with `overflow-wrap:anywhere` on values and `word-break: break-all` only at `/` and `-` for paths. Make the `<details>` closed by default. Set inner headings to 14 px/600 and nested ones to 13 px/600. Cap the prose column at `max-width: 72ch`. Show milestones inline as `M5 Title · partially completed`.
12. [major] Withdrawn accordion stories are still captured (`--areqs-grid-accordion`, `--issues-grid-accordion`, `--areqs-accordion-with-sessions`). They show the inline panel that §2.8 (2026-11-24) withdrew, with prose spanning about 200 ch (WUI-HF-1). They also show ragged grid rows, with neighbouring cards differing by 18–40 px in height (WSI-24). Stories: all 7 accordion captures. Level: Storybook. Fix: replace them with `--issues-grid`, `--areqs-grid` and `--grid-click-opens-sidebar` per §9. Set the grid to `align-items: stretch`.
13. [minor] Sort control is a bare native `<select>` with the platform arrow. In dark, `Id`/`Newest` sit on a borderless box with no visible boundary (WSI-14, WUI-HF-5). Stories: all page stories. Level: shared (use the shared select/menu button). Fix: use the shared `MenuButton`, h-7, `--surface-input` fill with `--border-interactive` (≥3:1), and the label `Sort: Newest`.
14. [minor] The default-query chip renders as a text selection highlight (bright cyan/blue fill with underline). It reads like selected text rather than a token chip. Stories: all page stories. Level: shared (`HistorySearch` token styling). Fix: render it as a chip: `--brand-primary`/12 % fill, 4 px radius, 11 px mono, no underline, with a ≥24 px × clear control (WSI-11).
15. [minor] Switcher typography and frame. Workspace names in the popup are mono (WUI-HF-3: mono is not for menu labels). The `default` badge is about 9–10 px (WUI-HF-2). The light story frame is a 300 px white band with the popup hanging over the dark canvas (WSI-55). In `shell-top-bar--workspace-switcher-open` light, the crumb's focus ring is a heavy black plus cyan double ring, and the task title is cyan on white at about 1.8:1 (WUI-HF-4, WUI-HF-9). Stories: the switcher stories at 1280 in both themes, and `shell-top-bar--workspace-switcher-open` 1280 light. Level: shared. Fix: sans 13 px names; 11 px badge at 500 weight; frame `min-height: 420px` with `--surface-page`; a single 2 px `--border-active` ring; title in `--text-heading`.

**Pass/fail:**

- WUI-HF-2: fail (the `default` badge is about 9–10 px; contents headings use an inconsistent scale).
- WUI-HF-4: fail (dark `--text-muted` metadata, the not-hosted message and the sidebar hint are all about 2.6:1; the light top-bar title is cyan on white).
- WUI-HF-5: fail (the sort select in dark, the light selected card, and the counter skeleton boxes).
- WUI-HF-7: fail (tabs about 24 px; card targets and counters pass).
- WUI-HF-8: pass (the bar's icon buttons are consistent).
- WUI-HF-9: cannot judge for the list (no focus story; the brief records `focus:outline-none`). The crumb ring is visible but heavy in light.
- Criterion 7: partial (tabs, sort and filter chip are weakly recognizable).
- Criterion 8: partial (the switcher popup edge is visible, but counter alignment and skeletons fail).
- Hard gates: WSI-1 pass, WSI-4 pass, WSI-5 pass, WSI-7 fail, WSI-13 fail (`45 of 60` against `809`), WSI-16 fail, WSI-26 fail, WSI-28 fail, WSI-29 not captured, WSI-40 not captured, WSI-45 fail, WSI-49 fail, WSI-53 fail, WSI-63 fail.
- Window controls safe area: pass on all page stories. The traffic lights clear the left toggle by about 20 px, and the gap reads as intentional because the bar is continuous. In `shell-top-bar--workspace-switcher-open`, the progress strip's first dots run under the red light (minor).

**Top 3 fixes:**

1. Status-pill tone map: `open` → neutral or brand tint, and distinct proposed/approved/planned tones (warning / brand / active). Use darkened text variants in light so every pill is ≥4.5:1.
2. Dark `--text-muted` → `#8190b6` (or move count, dates, paths, chips and keys to `--text-secondary`). Strip org `=`/`~` markers in the card reducer.
3. Rebuild the toolbar and page states. The two-row toolbar aligns with the left header, with h-8 tabs, the shared select and a real token chip. Show no count while loading or failed. Add card-shaped skeletons and the shared empty-state component for not-hosted, with disabled controls.

**Cross-cutting notes:**

- Dark `--text-muted` at 2.6:1 is used for informative metadata on every surface: counts, dates, paths, hints.
- The native `<select>` sort is probably reused elsewhere (settings, filters) with no boundary in dark.
- Filter-language tokens render as a text-selection highlight in every `HistorySearch` (the left sidebar likely too).
- Contents/Markdown renderer: headings louder than their container title, with no `72ch` cap. This likely affects the right sidebar and spec views too.
- Light popup and selected-row cues rely on a grey fill with no brand indicator (WUI-HF-10), here and in other menus.
- Storybook popup frames are 300 px and do not fill the canvas in light, which affects every popup story.

<details><summary>Captures reviewed (28)</summary>

| Story                                                  | Width | Theme | SHA-256                                                            |
| ------------------------------------------------------ | ----- | ----- | ------------------------------------------------------------------ |
| `components-workspaceswitcher--index-counters-loading` | 1280  | dark  | `189ed8064602d1e5a27499f52fbb7a0f87d0d74d781f4001332e6ef5c7f49a77` |
| `components-workspaceswitcher--index-counters-loading` | 1280  | light | `2af8596e5d36cfe2a9f04e70d0df5a748e47ad0d04967ffa3b1627631f8d9afb` |
| `components-workspaceswitcher--with-index-counters`    | 1280  | dark  | `eb469e6726edb67576cd112612268540545a41a5c3968e67f0d1a223de10f76c` |
| `components-workspaceswitcher--with-index-counters`    | 1280  | light | `cdfe3c7c84c9bc04dd39dbe22d219f8c146fcf2eb74241f757664e9b0712b7da` |
| `pages-workspace-index--areq-planned`                  | 1600  | dark  | `10d7b7ba23138e18fddc1657a68603451d0402eb945c46055bc63a6f7e7422e1` |
| `pages-workspace-index--areq-planned`                  | 1600  | light | `8cda8c4a4311296b4d9cfb715965860588cae175ab4f0312dbefe1412c7d094a` |
| `pages-workspace-index--areqs`                         | 1600  | dark  | `c735f7b0966dab88f5c17fa5cf31925d3f73a58c1edf73f298d97d1db1af4620` |
| `pages-workspace-index--areqs`                         | 1600  | light | `3974529f9d74fae37cbc9d81a252fbcf8307c5b0eaa3d5869cc4c7d758f46627` |
| `pages-workspace-index--areqs-accordion-with-sessions` | 1600  | dark  | `55a52e98e7c9d4bdce3e440bfe3d43cae19790c86dfd93619540dc6d51cdecb1` |
| `pages-workspace-index--areqs-accordion-with-sessions` | 1600  | light | `0d76559ec8923cdcd7c1738aba5e7729e43c7700bf878c7480329b9b0c246604` |
| `pages-workspace-index--areqs-grid-accordion`          | 1600  | dark  | `38556ab144b6095764067806f2842241363e493504c3ad54d21f7ef8f965c306` |
| `pages-workspace-index--areqs-grid-accordion`          | 1600  | light | `e6e846656a7a98cb6bc53456ae775f872e1aae31e7100b68f6acc21e754f734f` |
| `pages-workspace-index--areqs-grid-accordion`          | 1920  | dark  | `0d071a864ddf7a2676030e49cb76496e75c67f9233415a957d076bca38ee8887` |
| `pages-workspace-index--areqs-grid-accordion`          | 900   | dark  | `3f4ad731d1f0646d723c0c2d8278f8e228e14812bd9e5d505336deaff6060074` |
| `pages-workspace-index--issues`                        | 1600  | dark  | `6dcf17922f06929c6905799a544d630b60c08fdf70ed79dddb2f4921784c2df4` |
| `pages-workspace-index--issues`                        | 1600  | light | `810bd5f18c9137e748ac027fb8d63c0231f6aaa04b668b6a32459df98b3b043c` |
| `pages-workspace-index--issues`                        | 1920  | dark  | `1bcc8facabff16e019fcc3c949e87967a7ed1a362b057fbb0775e9f21d18a383` |
| `pages-workspace-index--issues`                        | 900   | dark  | `03a1f97061bb3ce5b9597435a227cd0f0ed6caab41ed9a4531768f436feadc20` |
| `pages-workspace-index--issues-grid-accordion`         | 1600  | dark  | `82b7319b3a360a7fce4f2e3828fa66d109bfadc513688d77422fe1782b01b912` |
| `pages-workspace-index--issues-grid-accordion`         | 1600  | light | `22f2dbdf9ff3fc36df721b15f7fc4f0672e84f071cf7c08c383d2a89610d8f07` |
| `pages-workspace-index--issues-nothing-selected`       | 1600  | dark  | `54c978113372a14f3385f98ac3786e40cdc3b24a1f522c47f8fabc8073050d63` |
| `pages-workspace-index--issues-nothing-selected`       | 1600  | light | `95d7786ff139d5952670ccb6573c14e484dc9f231a2c45b2a0e345ca52d63dd1` |
| `pages-workspace-index--loading`                       | 1600  | dark  | `6c414603d38bcee25b01077fff17e2bb6609683d914dc375ce972f3871394090` |
| `pages-workspace-index--loading`                       | 1600  | light | `f08dd291469abcba65c576926ce26da6ff442c747de1ae48f92e034050f6ce4f` |
| `pages-workspace-index--not-hosted`                    | 1600  | dark  | `9cc4bf9aa76e9f707651470f8892251c64768e03df1e3dd04762ae1ace9cce41` |
| `pages-workspace-index--not-hosted`                    | 1600  | light | `27ae54c23c085c5c9006358ef907735b2a08029df23ef546c665df0c75caff75` |
| `shell-top-bar--workspace-switcher-open`               | 1280  | dark  | `743189f606a91d2419d0ecd914241280b3dbd5aa68f86d5cac65cedeed0cce00` |
| `shell-top-bar--workspace-switcher-open`               | 1280  | light | `20077914f443e04dfd33481e8de0b990079513cb1c6460fb95c0051ce91f2131` |

</details>

## `secondary-pages`

Briefs: settings.md auth.md arena-leaderboard.md portal-and-admin.md.

**Group rating:** 4/10

### secondary-pages

**Rating:** 4/10. The sign-in shell is close to shipping quality. Most of the rest of the family looks like several apps: three page frames, three shells, light-theme tinted chips and banners that cannot be read, and many stories that render the wrong state.

Capture artifacts, noted once and not counted as design findings: traffic lights are drawn on centred component stories (fleet dashboard, arena, leaderboard), where they are absent or float away from any window corner, and light-theme component stories sit on a dark Storybook canvas (fleet light, arena light, leaderboard light). The traffic-light collisions in finding 1 are on full-page stories, so they count as findings.

**Findings** (most severe first):

1. [blocker] Window-controls safe area in the portal/admin shell and the Org view: the traffic lights sit on top of the shell's brand word ("Admin" reads as "A●n●n", "Portal" as "●Pr●l") and on top of the "Org & Heartbeat" `h1`. WUI-SH-9 is not honoured: there is no top inset in the 256 px nav header or in the org view's page header. Stories: `pages--admin-audit-logs-page` 1600 dark (`…/pages--admin-audit-logs-page-1600-dark-wc-macos.png`), `pages--admin-dashboard-page` 1600 dark, `pages--admin-tenants-page` 1600 light, `pages--portal-dashboard-page` 1600 light, `pages--portal-docs-page` 1600 dark, `pages--portal-support-page` 1600 light, `pages-portal-api-keys--default` 1600 light, `views-orgchartview--escalation-highlighted` 1600 light, `views-orgchartview--load-error` 1600 light, `views-orgchartview--department-owner-live` 1600 dark. Level: shared component (portal/admin shell header; OrgChartView header). Fix: apply the same safe-area token the main top bar uses (`padding-left: var(--wc-safe-left, 80px)` plus a 28–32 px top inset for a header without a bar). Move the brand row right of the controls, or push it below them in the 256 px nav.

2. [blocker] Light-theme tinted chips and banners are unreadable. These are dark-only `*-400` tones on `*/20` fills that turn muddy on white. Tenants "active" (green on grey-green) and "suspended" (yellow on tan) measure roughly 1.5–2:1. The same goes for API Keys "Expired" and "Revoked", the Org chips ("All categories", "No spend authority", "$5,000/mo", "#2 in escalation") and the Org side panel "Granted request categories". The verify-email "Email verified" (green on grey-green) and "No verification token" (red on mauve) banners fail too, as do the voice-settings warning "Configured voice engines could not be loaded" (yellow, about 10 px, about 1.8:1) and the fleet task line "E2E auth tests" (cyan on #f3f3f3, about 1.7:1). WUI-HF-4. Stories: `pages--admin-tenants-page` 1600 light, `pages-portal-api-keys--default` 1600 light, `views-orgchartview--escalation-highlighted` 1600 light, `pages-auth-verifyemail--success` / `--missing-token` 1600 light, `pages-settings--voice-settings` 1600 light, `admin-fleetdashboard--partially-offline` / `--single-host` 1600 light. Level: token / shared component (status badge). Fix: one `StatusBadge` per tone with light text `--status-*-text` (e.g. green-700 #15803d, amber-700 #b45309, red-700 #b91c1c, cyan-700 #0e7490) on an 8–12 % tint with a 1 px tone border. Banners follow SET-8 (`--text-primary` text, tone only in the icon and border), as `SignInMessage` already does.

3. [major] Stories named for a state render a different state (AUTH §8 anti-pattern). Byte-identical captures: `pages-auth-inviteaccept--expired-invitation` = `--valid-invitation` (dark). `views-orgchartview--department-owner-live` = `--no-workspaces` = `--tripped-breaker` (all show "No workspaces yet"). `views-orgchartview--load-error` = `--zero-human-unobserved` (also "No workspaces yet"). Visually the same as their default: `pages-auth-deviceverification--expired` (light) shows the live Approve/Deny form, `pages-auth-deviceverification--approved` (dark) shows the form with a washed Approve button and no success message, `pages-auth-inviteaccept--invalid-link` (light) shows "You've been invited" with a disabled Accept, and `pages-auth-inviteaccept--loading` (light) shows the ready form. `sign-in-password--phone-width` at 1600 is pixel-equivalent to `--plain-http-warning` (and shows no phone layout). Level: local (story fixtures/decorators). Fix: give each story its own fixture/msw state and make the capture fail when two story ids hash the same.

4. [major] Three different page frames for one family. (a) The auth pages use `SignInShell` (mark + 18 px name, sans, 384 px card), but device, invite and verify still use the old frame: a mono brand-cyan "Agent Harbor" word, the task as a subtitle above the card, a 448 px card, mono buttons and links, and uppercase mono labels ("DEVICE CODE", "REQUESTING DEVICE"). AUTH-1/2/3. (b) The Settings stories use the stand-in "AH" tile header and a status-bar footer the app does not have (SET-1: the capture fails). (c) Arena and leaderboard are captured as a fixed-height card (700 px / 600 px) floating mid-canvas whose width shrink-wraps the content: 944, 548 and 400 px across `pages-arena--*` and `pages-leaderboard--empty-leaderboard`. ARENA §8 anti-pattern. Stories: `pages-auth-deviceverification--*`, `pages-auth-inviteaccept--*`, `pages-auth-verifyemail--*`, `pages-settings--*`, `pages-arena--*`, `pages-leaderboard--*`, all 1600. Level: shared component. Fix: migrate those three auth pages to `SignInShell`, and render the real `Navbar` and the `(app)` layout in Settings, Arena and Leaderboard stories with full-viewport height and `max-w` content.

5. [major] Primary buttons fail text contrast in their disabled and pending states. Dark device "Approve" (approved story) is white mono text on a pale cyan fill, about 1.3:1. Light "Accept invitation" (invalid-link) is white on #8ab8ff, about 2:1. Light "Signing in…" and the throttled "Sign in" are grey text on light blue, about 2.3:1. Light arena "Battle!" is white on pale blue, about 1.9:1. The rule is that disabled text stays ≥ 3:1 with a non-colour cue (WUI-HF-4 note), and the brief bans white text on the cyan (AUTH §8). Stories: `pages-auth-deviceverification--approved` dark, `pages-auth-inviteaccept--invalid-link` light, `sign-in-password--busy` / `--throttled` light, `pages-arena--after-vote` / `--battle-in-progress` light. Level: shared component (Button primary disabled/pending). Fix: for disabled, use a `--surface-hover` fill with `--text-muted` text (fixed token) and `cursor-not-allowed`. For pending, keep the full brand fill with `--on-brand` text plus a spinner, not reduced opacity.

6. [major] Dark inputs, selects and segmented controls have no visible boundary. The settings selects (`#1a2440` on a `#121a30` card), the "Activity Lines" number input, the admin audit-log filter inputs, the arena mode segmented control and the "Arena: Balanced" select, and the leaderboard "All Time" select all sit around 1.1–1.3:1 against their surface. WUI-HF-5 and criterion 7. Stories: `pages-settings--default` / `--agent-settings` 1600 dark, `pages--admin-audit-logs-page` dark, `pages-arena--empty-state` / `--deep-thinking-mode` dark, `pages-leaderboard--chat-leaderboard` dark. Level: token (`--border-interactive`). Fix: `--border-interactive` around #5a6f9c in dark (≥ 3:1) on every input, select and segmented container, as the sign-in password field already shows in its focus state.

7. [major] Page-title and section-heading sizes differ across the family. Portal "Dashboard" and "Contact Support" are 20 px regular, "API Documentation" and "API Keys" are 24 px bold, admin "Audit Logs" is 20 px regular followed immediately by a second "Audit Logs" `h2` at 18 px. Settings `h2` is 18 px bold, Arena and Leaderboard are 20 px bold, Org is 24 px bold, and the Org cards use mono uppercase headings ("EXECUTIVE", "MARKETING"). SET-2, WUI-HF-2 and PORT §8. Level: shared component (PageHeader). Fix: one `PageHeader` (20 px/600 `h1` plus 14 px `--text-secondary` description, 24 px gap), section headings 14–16 px/600 sans, and drop the duplicated audit-log heading.

8. [major] Arena answer cards show raw markdown (`**TCP**`, `**When to use TCP:**`), and the vote row marks both "A is better" and "B is better" with the selected-looking cyan fill, while "Tie" and "Both bad" each use a different neutral. Nothing shows what is selected and what is merely available. ARENA §8 and WUI-HF-10. Stories: `pages-arena--battle-complete` dark, `pages-arena--deep-thinking-mode` dark. Level: local. Fix: render the answers with the feed's markdown renderer. Make the four vote buttons one secondary style, with brand fill only on the chosen one after the vote.

9. [major] Emoji rank medals, and the table is clipped by the sticky footer: an eighth row's glyph fragments show at about y 760 under "1708 total battles". ARENA §8 and criterion 6. Stories: `pages-leaderboard--chat-leaderboard` dark, `--coding-leaderboard` light. Level: local. Fix: replace the medals with a 1–3 rank numeral in a tinted 20 px circle (gold/silver/bronze tokens plus the number), make the table area scroll inside the page instead of being cut off, or let the page grow.

10. [minor] Placeholder and dev copy is shipping. Admin dashboard says "Dashboard stats will load from the API. In production, this shows…" in about 12 px muted text (about 2.6:1). The verify-email error shows a bare "HTTP 400". The fleet header says "Idle (4 active tests)" and "(1 active tests)", which contradict each other and pluralise wrongly. Portal storage quota shows raw bytes ("536,870,912 / 5,368,709,120"). Criterion 6 and SET §8. Stories: `pages--admin-dashboard-page` dark, `pages-auth-verifyemail--error` dark, `admin-fleetdashboard--*`, `pages--portal-dashboard-page` light. Level: local. Fix: give the admin dashboard a real empty state per SET-6, map the 400 to "This link is invalid or has expired" with a next step, use `Intl.NumberFormat` for "512 MB / 5 GB", and fix the plural and Idle logic.

11. [minor] Settings Voice tab has its own visual dialect. Native `<select>`s sit beside the custom ones, 10–11 px bold card labels ("Single turn", "Held capture") fall below the 11 px metadata minimum, the "Transcript" / "Assistant findings" tabs have no active indicator (bold only), the disabled "Stop call" / "Stop screen" are pale grey at about 2:1, and the panel is 896 px wide while the other tabs are 672 px. WUI-HF-2, criterion 7 and SET-3. Story: `pages-settings--voice-settings` 1600 light. Level: local. Fix: use the shared Select and Tabs (2 px brand underline), raise the sublabels to 11–12 px `--text-secondary`, and use `max-w-2xl` like the other tabs.

12. [minor] Portal forms and lists stretch to the full 1296 px content width. The Support form inputs, the Subject field and the description textarea are 1246 px wide, which breaks the 640–720 px form column. The tenants and API-key tables are fine at full width. SET-3. Story: `pages--portal-support-page` 1600 light. Level: local. Fix: wrap the form in `max-w-2xl`.

13. [minor] Empty-state keycap: in light, the "Ctrl+N" `kbd` renders as dark text on a #1e293b chip, about 1.5:1. The status-bar hints at the bottom ("New task", "Navigate") are about 9–10 px at about 2:1, which fails WUI-HF-2 (12 px) and HF-4. Stories: `pages--empty-state-page` 1600 light, and `pages--new-task-page` / `pages-settings--*` 1600 dark. Level: shared component (Kbd, StatusBar). Fix: give `Kbd` a light-theme variant (`--surface-hover` fill, `--text-primary`, 1 px `--border-interactive`), and set the status bar to 12 px with `--text-secondary` labels.

14. [minor] Light fleet and portal cards are a #f3f4f6 grey fill on white with a #e5e7eb border, and the light sign-in card is grey on a white page. The card reads as recessed rather than raised, unlike the dark theme where the card is lighter than the page. The fleet "Leader" chip is cyan on pale cyan. Criterion 12. Stories: `admin-fleetdashboard--partially-offline` light, `sign-in-password--*` light. Level: token (`--surface-card` light). Fix: make the light card white with a 1 px `--border-subtle` and the dashboard shadow over a #f7f8fa page, or keep the grey page and put white cards on it.

**Pass/fail:** WUI-HF-2 fail (status-bar hints about 9 px, voice sublabels about 10 px, admin dashboard placeholder about 12 px muted). WUI-HF-4 fail (light chips and banners, disabled primaries, light kbd, dark muted metadata in the fleet cards). WUI-HF-5 fail (dark inputs, selects and segmented controls). WUI-HF-7 pass (chips and links ≥ 24 px; arena segmented items about 28 px). WUI-HF-8 n/a (no icon-button groups; the shell nav is consistent). WUI-HF-9 partial (the sign-in input shows a visible focus ring; nothing else is shown focused). Criterion 7 fail (dark inputs, settings Transcript tabs, arena vote state). Criterion 8 n/a (no popups captured). Window-controls safe area fail (portal, admin and org headers collide; sign-in, settings and the task shell pass).

**Top 3 fixes:**

1. Add the WUI-SH-9 safe-area inset to the portal/admin nav header and to page headers without a top bar (OrgChartView).
2. One `StatusBadge` / `Banner` component with light-theme `*-700` text tokens, replacing every `text-*-400 bg-*-400/20` chip and the verify-email banners.
3. Fix the story fixtures so every named state renders (invite, device, verify, org chart, phone-width), and move device, invite and verify into `SignInShell`. Together these remove most of the family's inconsistency.

**Cross-cutting notes:**

- Status chips built from dark-only `*-400` + `/20` tints are illegible in light. This probably affects task status pills, Org and Marketplace badges, and anything else using the same pattern.
- The dark `--border-interactive` (about 1.2:1) leaves every select and input boundary invisible app-wide.
- The disabled/pending primary button style (opacity on brand fill) fails contrast wherever it is used.
- The light `--surface-card` (grey on white) inverts elevation compared with dark.
- The status-bar hint size and colour (about 9 px, about 2:1) is shared by every page with the status bar.
- Pages without a top bar get no window-controls inset. Check other bare `h1` headers (marketplace, account limits).
- Storybook state stories that silently fall back to the default fixture: add a duplicate-hash check to the capture tooling.

<details><summary>Captures reviewed (56)</summary>

| Story                                           | Width | Theme | SHA-256                                                            |
| ----------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `admin-fleetdashboard--healthy-fleet`           | 1600  | dark  | `0bb4beb7abc0d2728dbf9dacb21c87123213c45cd8f9aa9d9bff7a672c6925e1` |
| `admin-fleetdashboard--partially-offline`       | 1600  | light | `450155cd686e90451ec38f771818f1d5a983a152138dfee9fd5f96480e311b91` |
| `admin-fleetdashboard--single-host`             | 1600  | light | `05187d1b18b401687b78b89404d45b92f1dfca1e5d312650d5bfdc8725d4d26c` |
| `admin-fleetdashboard--syncing`                 | 1600  | dark  | `c63788dedd06c4040c0b78e46ed9a2c677ccc9e15871276d959511383b1ed220` |
| `pages--admin-audit-logs-page`                  | 1600  | dark  | `8faff6459baef928fac68ef6f7b552d54417a88fcfda63c83599fad508f0808e` |
| `pages--admin-dashboard-page`                   | 1600  | dark  | `e6e4ddcd151e3de65f6ff8dec56023fea21b40802d55fb868c4dad2722c1047b` |
| `pages--admin-tenants-page`                     | 1600  | light | `3f55a3b748137810fc706e5b3bd1ee933df07141c9cbe9c541284823b25715e3` |
| `pages--empty-state-page`                       | 1600  | light | `42aaaa8847161a037f19d335a0813614ccb52185966f51e5cef19b86bbec347f` |
| `pages--new-task-page`                          | 1600  | dark  | `839214ef7b5beeabe56554fdfdf23b55b61e8a2f194fac8ba59b174b34754145` |
| `pages--portal-dashboard-page`                  | 1600  | light | `f6f8e299f47cdac0add2a9bf1d30b0943e3dc5902ad2bf910e804e0e464cf830` |
| `pages--portal-docs-page`                       | 1600  | dark  | `74363bc3a9ad7a5b69932f7be3eba13e457b7068382b18ded8e2ffbc9202d0cf` |
| `pages--portal-support-page`                    | 1600  | light | `7ecf3dd4df6c5008b658b8deac40828743660c0eeee19f93830d0c2db141f4be` |
| `pages-arena--after-vote`                       | 1600  | light | `bbf699334be4155748d9ade68889ec0ac4717d3376382bd2c962a083931e1c2d` |
| `pages-arena--battle-complete`                  | 1600  | dark  | `0c818e825de3dc64f5671496cf4e61b85b06339849be28059e1950bc212d25fa` |
| `pages-arena--battle-in-progress`               | 1600  | light | `b5b66109ebe6961f4c8ff4bc5582284f188c88a2f146d91414224ad9294ad15f` |
| `pages-arena--deep-thinking-mode`               | 1600  | dark  | `bd3b4a30d128a6addb4780b5af13c92d9a701fc0e3e6de76611492decebaa4ee` |
| `pages-arena--empty-state`                      | 1600  | dark  | `0f04ea5c6f67a80270015ec84605831b6d33693200e1fabc4cb487337d183cc3` |
| `pages-auth-deviceverification--approved`       | 1600  | dark  | `ab78055f1cc824e3d0a8dacaf5962cd9f6e08537722b0af8e208b7f67ee9bfc5` |
| `pages-auth-deviceverification--default`        | 1600  | light | `d9b76340630e8e53723adbaa7956480c690bf8ed501d10ba8b8737b1d80dd455` |
| `pages-auth-deviceverification--expired`        | 1600  | light | `19dafc1d9ff953196b4800b08f49947e4604dc340bd9afa32af01c526c868b66` |
| `pages-auth-inviteaccept--expired-invitation`   | 1600  | dark  | `98d040c1a74cca0381fa32279679397d9347f2e74f4e96ff9989651a0b2d7cc9` |
| `pages-auth-inviteaccept--invalid-link`         | 1600  | light | `f1f41bf6530ec80f4711a8be77c470bbffb43def1d900721f2fd8c4218bffe93` |
| `pages-auth-inviteaccept--loading`              | 1600  | light | `9e5c9e4a9728c0ed217f317df9126097283d59ea7f455ae9231d469a3f4705f1` |
| `pages-auth-inviteaccept--valid-invitation`     | 1600  | dark  | `98d040c1a74cca0381fa32279679397d9347f2e74f4e96ff9989651a0b2d7cc9` |
| `pages-auth-verifyemail--error`                 | 1600  | dark  | `f01dd9a8c6d1df3e271615d9af6b80b0e2b0bd64b3066b56592118115b75769d` |
| `pages-auth-verifyemail--loading`               | 1600  | dark  | `ec833c39f2e86b16b1280ace7ea88f9d5720e8373c0370d051dc2f32f95c3514` |
| `pages-auth-verifyemail--missing-token`         | 1600  | light | `4932796789b009d9bf249f13fc75238e0e02c7958dbb345290a52e451363d861` |
| `pages-auth-verifyemail--success`               | 1600  | light | `cbe069aa99482aff8b7304e7810deb919bf085b7cced245ba3eb663b757b74fc` |
| `pages-leaderboard--chat-leaderboard`           | 1600  | dark  | `2ff003aeff9f546c2a9390db1cbf1f451ce86af2471b87204a37a4eccedd8170` |
| `pages-leaderboard--coding-leaderboard`         | 1600  | light | `2a56ef08ba7fa3391bba899a214469d6119a4ebf1bac5d58621e46402530c523` |
| `pages-leaderboard--deep-thinking-leaderboard`  | 1600  | light | `6e00a5b0c8ca0e2aed601e6f2927e1a720123f6d403a554b44f0b251fa19b64d` |
| `pages-leaderboard--empty-leaderboard`          | 1600  | dark  | `90b66210978d4d630717ffa57d97d70c6a33a3522086a782f6d25ef0118289a8` |
| `pages-portal-api-keys--default`                | 1600  | light | `9b450ca8b8774934fbbc69edb1b4a353e52a414be28fb6ec1e1b9cdf780fabbc` |
| `pages-settings--agent-settings`                | 1600  | dark  | `4fd0083ef47d5c1cdd455dec55fe62480920f08a359163347e748553d93e96b8` |
| `pages-settings--default`                       | 1600  | dark  | `4bdc076dd2102215e47368e3a6fe1e04d8cea7a312733bb4441ff2859ffeeee9` |
| `pages-settings--voice-settings`                | 1600  | light | `993f6636feb97e4a349f3325bcd32f26941bb19b1167ac8e60a7221b68850142` |
| `sign-in-password--both-factors-passkey-prompt` | 1600  | dark  | `57ecaae64d6f92122737dc229812a52db895d5169e4b8ff093ba4fc426f0bdb0` |
| `sign-in-password--busy`                        | 1600  | light | `ccac414e0789484344c4cb704b9ef7b13b9b109806c53ade1fc60cb8de048afa` |
| `sign-in-password--default`                     | 1600  | dark  | `bdd6c50b101044e80f3d1a9cffdc93b090c75822d3845e02cf947c29ee672a2b` |
| `sign-in-password--no-password-set`             | 1600  | light | `0badd71996fcc2d9c85b131b82430434b81c0120b6a87caf0b5f0f47c03dd014` |
| `sign-in-password--passkey-insecure-origin`     | 1600  | light | `abfcfaee91b01edfc0c3ae9406f351a8edf133cb3481a26b77b1b6f8f004ab6d` |
| `sign-in-password--passkey-only-notice`         | 1600  | dark  | `3002ebfc81c4e01459beddc4327852c7f524d9eb167825c2c08c257a8c2afc41` |
| `sign-in-password--passkey-page`                | 1600  | dark  | `bed93055a993719a98d60585f824b1e335273d60db80aa77530cb20505c66cfc` |
| `sign-in-password--passkey-page-both-factors`   | 1600  | light | `d47cd65895a7f129513c3a4a82e61584bb10451b37f69b537f48cbf4e7736ebd` |
| `sign-in-password--phone-width`                 | 1600  | light | `4c4e5267f32c42ef080b91712210626431cafb86e56959bbe74acf745623f774` |
| `sign-in-password--plain-http-warning`          | 1600  | light | `46f9379c1f22106bff9b3595656c3c6593b5f08a3cffaa648a33d55aa596c499` |
| `sign-in-password--throttled`                   | 1600  | light | `2d5657e3c0715ffdc39e2f29162851a4a6d7ed2c7dd74ef47077bbc55572c31e` |
| `sign-in-password--throttled-long`              | 1600  | dark  | `0c20a2810d964e2453b96484d5414961c5ccc2b115bc17eb4c5880fecfc6c215` |
| `sign-in-password--unreachable`                 | 1600  | dark  | `af0750137658ed36f85ae20c0143dac32a1b01ff34fba2a411a2106dc8fc8612` |
| `sign-in-password--wrong-password`              | 1600  | dark  | `8d3ecf12c0b219e2b59ced96c678f7f42acdeec5df251c75126900d4202cbc22` |
| `views-orgchartview--department-owner-live`     | 1600  | dark  | `d5a38abd6fcf8cf3879189c1957125b83698d1b82680c48f0c37f22c368f32cc` |
| `views-orgchartview--escalation-highlighted`    | 1600  | light | `0720e7148e16d97b2839e544f7fba0353783705195d61792e15e0081c4521671` |
| `views-orgchartview--load-error`                | 1600  | light | `cf5f815c025136e0d48ea6b2e50ab29c55d1f15d8a177529b9da3ffd01a75659` |
| `views-orgchartview--no-workspaces`             | 1600  | dark  | `d5a38abd6fcf8cf3879189c1957125b83698d1b82680c48f0c37f22c368f32cc` |
| `views-orgchartview--tripped-breaker`           | 1600  | dark  | `d5a38abd6fcf8cf3879189c1957125b83698d1b82680c48f0c37f22c368f32cc` |
| `views-orgchartview--zero-human-unobserved`     | 1600  | light | `cf5f815c025136e0d48ea6b2e50ab29c55d1f15d8a177529b9da3ffd01a75659` |

</details>

## `states-settings`

Briefs: settings.md.

**Group rating:** 4/10

### states-settings

**Rating:** 4/10 — The Settings page itself is calm and nearly shippable. But the editors and portal components around it look like four products: native selects next to custom ones, a mono heading, dark-only status tones, and a switch whose off state disappears in light.

Capture notes (not design findings): on the fullscreen component stories (`components-settings-extrasdefaulteditors--*`) the traffic lights are drawn over the "Default editors" heading. Light stories render on the dark Storybook canvas (ChannelSettings, ConfigurationPanel). Manrope falls back to a generic sans. Coverage gaps: this input has no 900 px captures; the Pages/Settings stories are at 1600 rather than the brief's 900/1280; the brief's `task-details-voicepanel--*` and `components-layout-executorsummary--*` stories are missing; `portal-configurationpanel--filtered` is byte-identical to `--default` (same sha256), so the story does not filter. The Settings stories still use the stand-in "AH / Agent Harbor" header and a 9–10 px mono footer (SET-1: the capture fails, not the page).

**Findings** (most severe first):

1. [blocker] ChannelSettings enabled switch, off state: in light the track is missing and only a white 16 px knob on the light-grey row is visible, so the control is effectively invisible (SET-17, WUI-HF-5, SET-142). Stories: `components-portal-channelsettings--all-disconnected` 1280 light (`.../components-portal-channelsettings--all-disconnected-1280-light-wc-macos.png`), `--default` and `--test-success` 1280 light (PagerDuty row). In dark the off track is about 1.3:1 against the row. Level: shared component (switch). Fix: one `Switch` component. Off track `--surface-input` with a 1 px `--border-input` (#8a94a6 light / #56698f dark). Knob in `--text-secondary` when off and white when on.
2. [major] ChannelSettings status and test banner in light: "Connected" and the "Test successful…" banner text use dark-theme green (about green-400/500) on white or a mint fill, around 2:1. "Delete" in red-400 on #f3f3f3 is about 2.8:1 (SET-32, SET-8, WUI-HF-4). Stories: `components-portal-channelsettings--default`, `--test-success` 1280 light. Level: local, hard-coded Tailwind tones. Fix: `--status-success` / `--status-error` tokens, with light text tones darkened to at least 4.5:1 (e.g. #15803d, #b91c1c). Banner per SET-8: `--text-primary` text, check icon, 1 px tone border.
3. [major] Light primary button "Add Channel": black label on #2881ff (about 5:1, but SET-70 asks for `--text-inverse`). Separately, the light brand fill itself is 3.7:1 with white text, so the token needs fixing first (SET-20). Stories: all `components-portal-channelsettings--*` 1280 light. Level: token (`--brand-primary` light) plus shared button. Fix: darken the light brand fill to #2563eb and use `--text-inverse` (white) on it.
4. [major] Input and select boundaries in dark: General and Agent selects, Extras inputs and the Voice native selects are #1a2542-ish fills with no border, about 1.2:1 against the #111a2e row or the page (SET-11, WUI-HF-5, criterion 7). Stories: `pages-settings--default`, `--agent-settings`, `--voice-settings` 1600 dark; `components-settings-extrasdefaulteditors--default` 1280 dark. Level: token. Fix: add `--border-input` (#56698f dark / #8a94a6 light) as a 1 px border on every input and select, on the `--surface-input` fill.
5. [major] Three different select looks in one family: a custom select with a thin chevron (General, Agent), the native OS select with a heavy black chevron (Voice "Engine"/"Voice", Extras "Scope"), and ConfigurationPanel's value box with its chevron 260 px away at the row's right edge, detached from the field (SET-15, criterion 2). Stories: `pages-settings--voice-settings` 1600 both, `components-settings-extrasdefaulteditors--*` 1280 both, `portal-configurationpanel--default`/`--with-enum-values` 1280 both. Level: shared component (Select). Fix: one `Select` (36 px, 8 px radius, 14 px chevron inside 12 px right padding, `appearance:none`, `color-scheme`). ConfigurationPanel's enum field should span the value column with its chevron inside.
6. [major] Muted text below AA in dark: the ChannelSettings description, column headers, "Slack/Email" target lines and "Apr 16/Never" (about 2.6:1); the empty-state hint "Add a channel to receive agent notifications" (under 2:1, opacity on muted); ConfigurationPanel descriptions and "3 entries"; Voice "Idle" and "No transcript yet" (SET-121, SET-6, WUI-HF-4). Stories: `components-portal-channelsettings--default`, `--empty` 1280 dark; `portal-configurationpanel--default` 1280 dark; `pages-settings--voice-settings` 1600 dark. Level: token. Fix: `--text-muted` dark to #8190b6, light to #6b6b6b. Use `--text-secondary` for descriptions and table headers. Remove the `opacity-*` on the empty hint.
7. [major] The voice warning "Configured voice engines could not be loaded" is 11 px bold yellow-400. On white it is about 1.6:1 and illegible (WUI-HF-4, SET-13). Stories: `pages-settings--voice-settings` 1600 light (and dark, where it reads as a loud neon accent). Level: local. Fix: a SET-8 warning banner or SET-13 helper under the Engine select: 12 px `--text-primary` with a 14 px warning icon in a darkened `--status-warning` (#a16207 light).
8. [major] Extras disabled card: the remediation is a raw `<pre>`, so "## Figma Wireframing disabled" shows literal hashes and backticks in monospace (SET-63). The disabled-remediation story also omits the Effective (union) panel (SET-64). Stories: `components-settings-extrasdefaulteditors--disabled-remediation` 1280 both, `--default` 1280 both. Level: local. Fix: render with the shared markdown renderer inside a `--surface-inset` block, 13 px sans, at most 75 ch. Always render the union panel.
9. [major] ConfigurationPanel text sizes: source badges ("User", "System", "Environment"), descriptions and "N entries" use `text-[10px]`. Light "User" badges show a dashed yellow outline that looks like a debug stray. Badge right edges do not align across rows ("Default" ends at 953 px, "User" at 927 px) (WUI-HF-2, SET-35, criterion 6). Stories: `portal-configurationpanel--default`, `--with-enum-values` 1280 light/dark. Level: local (`ConfigurationPanel.tsx` lines 81, 147, 241, 330). Fix: 11 px 500 badges in a fixed-width badge column, with the lock in its own 16 px slot. Remove the dashed or outline class. Write "1 entry" (singular).
10. [major] Editable and read-only values look alike in ConfigurationPanel: "3600", "true" and "localhost" are bare mono text with no input chrome, the same as locked values apart from a slightly dimmer tone (SET-23, criterion 7). Stories: `portal-configurationpanel--default` vs `--read-only` 1280 both. Level: local. Fix: editable values sit in a `--surface-input` field with `--border-input`. Locked values stay plain text plus the lock icon, which needs an accessible name and tooltip.
11. [major] Button family is inconsistent. The translucent-brand "Enable" button reads as disabled even when it is enabled (#4d8c8f on #0f2228 in dark, light-blue on pale blue in light). "Remove" is a borderless text button in dark but bordered in light. "Test"/"Delete" are bare text of about 13×16 px (SET-20, SET-21, SET-130, WUI-HF-7, SET-142). Stories: `components-settings-extrasdefaulteditors--default` 1280 both; `components-portal-channelsettings--default` 1280 both. Level: shared component (Button). Fix: primary/secondary/danger/ghost variants only. Enable is primary (disabled at 50 % only while the input is empty). Remove/Test are secondary 32 px with a `--border-input` border. Delete is danger secondary.
12. [minor] Voice panel controls are smaller and denser than the rest of Settings. "Start call", "Stop call", "Allow" and "Stop screen" are 11–12 px bold on 24–30 px buttons. Light permission rows lose their fill, so the rows dissolve, while in dark they are filled (SET-10, SET-142, WUI-HF-2). The panel spans 896 px while the other tabs use 672 px (SET-3 inconsistency). Story: `pages-settings--voice-settings` 1600 both. Level: local (VoicePanel). Fix: 32–36 px buttons with 13–14 px labels, one `--surface-card` fill per row in both themes, and one content max-width per Settings tab (720 px, with the voice two-column grid inside it or below 720 by stacking).
13. [minor] ChannelSettings heading "Notification Channels" is set in JetBrains Mono, while the sans 18 px "General Settings" sits beside it in the same family. Table rows have no separators in dark but do in light (SET-70, SET-110, criterion 2). Story: all `components-portal-channelsettings--*` 1280. Level: local. Fix: sans 16 px 600 `--text-heading`; 1 px `--border-subtle` row separators in both themes.
14. [minor] Extras inputs rely on placeholders ("extra-name[@version]", "key=value, key2=value2") with no visible labels. The "Scope" label is 12 px muted (SET-12, SET-61). Story: `components-settings-extrasdefaulteditors--default` 1280 both. Level: local. Fix: 13 px 500 labels above the inputs, with an example helper under the overrides field.
15. [minor] Light General tab shows the Theme select value "Dark (Default)" while the page renders light, so the story data contradicts the state shown. No save model is visible on General or Agent (SET-22). Story: `pages-settings--default` 1600 light. Level: local or story. Fix: bind the select to the active theme. Add inline "Saved ✓" feedback beside auto-saved controls.

**Pass/fail:** WUI-HF-2 fail (10 px config badges and descriptions, 9–10 px stand-in footer, 11 px voice warning). WUI-HF-4 fail (muted text in dark, green-400 and yellow-400 text in light). WUI-HF-5 fail (dark inputs and selects about 1.2:1; light off switch invisible). WUI-HF-7 fail (Test/Delete text buttons and Voice Allow buttons under 24–28 px). WUI-HF-8 n/a (no icon-button group in scope). WUI-HF-9 not verifiable (no focus captures; source shows `focus:outline-none` with a 1 px cyan/30 ring). Criterion 7 fail (inputs, read-only vs editable, the Enable button and the off switch are not recognizable). Criterion 8 n/a (no add-menu-open story). SET-1 fail (stand-in header and footer). Window controls safe area: the Settings page header passes (traffic lights end at x≈69 and the AH tile starts at x≈80; that is tight but clear). The overlap on component stories is a known capture artifact.

**Top 3 fixes:**

1. Add a `--border-input` token (#56698f dark / #8a94a6 light) and build one shared Select, Input and Switch on `--surface-input` with it. This fixes invisible inputs, three select looks, and the invisible light off switch in one pass.
2. Fix the text tokens and remove hard-coded tones. Set `--text-muted` to #8190b6 dark and #6b6b6b light. Use `--text-secondary` for descriptions and table headers. Replace green-400, red-400 and yellow-400 with `--status-*` tokens and darken their light text tones to at least 4.5:1. Use the SET-8 banner for the test and voice-engine messages.
3. Consolidate buttons into four variants (drop translucent-brand), set the light `--brand-primary` fill to #2563eb with a `--text-inverse` label, and make row actions 32 px secondary or danger buttons.

**Cross-cutting notes:**

- `--border-input` and `--border-interactive` below 3:1 make inputs invisible in dark everywhere a filled input sits on a filled row.
- Dark `--text-muted` fails AA in every table header, timestamp and description; this is likely app-wide.
- The light brand fill #2881ff fails with white text, and call sites patch it with `text-black`, which looks off-brand.
- Hard-coded Tailwind green-400, red-400 and yellow-400 tones that look fine in dark become illegible in light, likely across the portal and admin components.
- Native `<select>` elements are mixed with custom selects; the native ones ignore the theme, which also likely affects the marketplace and admin pages.
- `text-[10px]` badges persist in portal components (ConfigurationPanel); grep the remaining components and fix them in a sweep.

<details><summary>Captures reviewed (28)</summary>

| Story                                                            | Width | Theme | SHA-256                                                            |
| ---------------------------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `components-portal-channelsettings--all-disconnected`            | 1280  | dark  | `4223e5849529eec4d65af12fd913c965e4de9d117606ad2e40c7381e550ab5e8` |
| `components-portal-channelsettings--all-disconnected`            | 1280  | light | `0c154d88df055ddac16305e615706ed4f61a2d7684e43941df7c97a8132bc5cb` |
| `components-portal-channelsettings--default`                     | 1280  | dark  | `757dafdf9518cee7a460a5c831cd2d7ac10b3b354af187df67ea832c4e39db64` |
| `components-portal-channelsettings--default`                     | 1280  | light | `c1ef4372c5f2154bb8330236565a4bbf0b33088a657cfda160ebc26900dd503f` |
| `components-portal-channelsettings--empty`                       | 1280  | dark  | `6047cb702cb15172f01935b15af57c4f1f5b71728b3d7e222f005a962f4ac034` |
| `components-portal-channelsettings--empty`                       | 1280  | light | `9ce915c87266478837ff36ab337a43c5b79e0d41ff9efe92c83086234e397752` |
| `components-portal-channelsettings--test-success`                | 1280  | dark  | `cf1846fa2b79cb5466c8b6b7de3bdb6255d6f44e49a007b1f28fcd0b0e4047d1` |
| `components-portal-channelsettings--test-success`                | 1280  | light | `4922faf787889098933f294f85bbaa5b317e71bcd495e34cfc60d5563d8cf636` |
| `components-settings-extrasdefaulteditors--default`              | 1280  | dark  | `9922ab65a261189e5d44c5236b3db8219bab9cf8b6dd50fadbf20b13573a2302` |
| `components-settings-extrasdefaulteditors--default`              | 1280  | light | `c96d13673f22c60b99f9acf72a5330f3450a667099e82a8767325a80829cc6a8` |
| `components-settings-extrasdefaulteditors--disabled-remediation` | 1280  | dark  | `4a15cb6483ede8a6776a2f19c6ec04618310a966dea3dab59e7f09100a66f28e` |
| `components-settings-extrasdefaulteditors--disabled-remediation` | 1280  | light | `03d83fc26b33e88909e665d2056ba7e47f2d8a3c276a93921b15d44d6cc0e949` |
| `components-settings-extrasdefaulteditors--empty`                | 1280  | dark  | `e8aac91015ab9969343159c2e8778cc10dc0bc3860cb172f482cda185a54633b` |
| `components-settings-extrasdefaulteditors--empty`                | 1280  | light | `134868272f9a8da3e9c50b7d1e8914b697bc6f05b45839e3e8462bda478ad845` |
| `pages-settings--agent-settings`                                 | 1600  | dark  | `4fd0083ef47d5c1cdd455dec55fe62480920f08a359163347e748553d93e96b8` |
| `pages-settings--agent-settings`                                 | 1600  | light | `9d190d29eaaa7536a29572d7f7a061e932ec703d37a7c334330c0cc860f097ca` |
| `pages-settings--default`                                        | 1600  | dark  | `4bdc076dd2102215e47368e3a6fe1e04d8cea7a312733bb4441ff2859ffeeee9` |
| `pages-settings--default`                                        | 1600  | light | `6aab4b6427210c4c649cce44cc4c099025a831f814a496249a069d493427b0d6` |
| `pages-settings--voice-settings`                                 | 1600  | dark  | `027026f34b67bb72c3c77539cb6d5c3b76383df84549da725bc72432dafa95a2` |
| `pages-settings--voice-settings`                                 | 1600  | light | `993f6636feb97e4a349f3325bcd32f26941bb19b1167ac8e60a7221b68850142` |
| `portal-configurationpanel--default`                             | 1280  | dark  | `febe9789a599c9d478c245db3578e0f9159d94088a25104eea00468b128c061e` |
| `portal-configurationpanel--default`                             | 1280  | light | `ecd6ab8331ef8e54ebff20cb8aedcfb57174b9d3b46975e39a0adef27b79496c` |
| `portal-configurationpanel--filtered`                            | 1280  | dark  | `febe9789a599c9d478c245db3578e0f9159d94088a25104eea00468b128c061e` |
| `portal-configurationpanel--filtered`                            | 1280  | light | `ecd6ab8331ef8e54ebff20cb8aedcfb57174b9d3b46975e39a0adef27b79496c` |
| `portal-configurationpanel--read-only`                           | 1280  | dark  | `93ee2adf98eda29c982d3a87c640416431b6a6d1d68f974b9bdeeb27c04bedb8` |
| `portal-configurationpanel--read-only`                           | 1280  | light | `461f38197f4b95316e387150edb7825e7611210d0c70cd631cfedfbc3895b48b` |
| `portal-configurationpanel--with-enum-values`                    | 1280  | dark  | `24a9f173190e7df90fefe42664f745eccd5f2e4d73198f5faf3db2cda2d40534` |
| `portal-configurationpanel--with-enum-values`                    | 1280  | light | `abcdf4bc15d3e18870cb2600bf2806893565e8862e5e046550027f09c60f643f` |

</details>

## `states-auth`

Briefs: auth.md.

**Group rating:** 5/10

### states-auth

**Rating:** 5/10. The password and passkey sign-in pages (`SignInShell`) look calm and close to shippable. The device, invite and verify-email pages still use the old 448 px frame with a mono cyan wordmark and mono buttons. Several stories render a state other than the one they are named for, and the light theme's input, focus and link contrast is weak throughout.

_Capture notes (not design findings):_ Manrope falls back to a generic sans in Storybook. Duplicate captures (same sha256): `deviceverification--approved` and `--expired` at 900 dark; `inviteaccept--valid-invitation`, `--loading` and `--expired-invitation` at 900 dark; `--valid-invitation` and `--expired-invitation` at 1280 light. Traffic lights sit at the top-left corner of the window. Every auth page is a centred card, so nothing collides with them and the reserved area reads as natural page margin.

**Findings** (most severe first):

1. [blocker] Device, invite and verify-email pages use a different frame from sign-in. They show a mono brand-coloured "Agent Harbor" wordmark instead of the mark, a 448 px card, the page name as a subtitle above the card ("Approve a Device", "You've been invited", "Email Verification") and no `h1` in the card. They also use mono uppercase labels ("DEVICE CODE", "REQUESTING DEVICE", "KEY FINGERPRINT") and mono buttons and links ("Deny", "Approve", "Accept invitation", "Sign in to a different account", "Back to Sign In"). This breaks AUTH-1/2/3/90 and all of the first four §8 anti-patterns. Stories: `pages-auth-deviceverification--default` 1280 dark (`baseline/states-auth/pages-auth-deviceverification--default-1280-dark-wc-macos.png`), `pages-auth-inviteaccept--valid-invitation` 1280 light (`…/pages-auth-inviteaccept--valid-invitation-1280-light-wc-macos.png`), `pages-auth-verifyemail--*` all. Level: shared component (`SignInShell` not adopted). Fix: wrap the three pages in `SignInShell`. Move the heading into the card as `h1` 20 px/600, labels to 13 px/500 sans sentence case, buttons and links to `font-sans`.
2. [blocker] The device page's Approve label is white on the brand fill: **1.26:1** in dark (white on #8ff5ff, effectively unreadable) and **3.7:1** in light (white on #2881ff). The invite page's Accept is also white on #2881ff in light (3.7:1). This breaks AUTH-33/101 and the "white text on the cyan primary" anti-pattern. Stories: `pages-auth-deviceverification--default` 1280/900 dark, `--approved` 1280 light (`…/pages-auth-deviceverification--approved-1280-light-wc-macos.png`), `pages-auth-inviteaccept--valid-invitation` 1280 light. Level: local. Fix: `text-[--text-inverse]`, as on the sign-in button (black on #8ff5ff 16.7:1, black on #2881ff 5.67:1), or reuse the sign-in primary button class.
3. [major] Stories render a different state from their name (§8 anti-pattern):
   - `deviceverification--approved` and `--expired` show the idle Default card (no outcome, no fingerprint).
   - `inviteaccept--valid-invitation`, `--loading` and `--expired-invitation` show the same generic card. Loading has no skeleton (AUTH-41), Expired has no error and still has an enabled Accept (AUTH-44).
   - `sign-in-password--phone-width` renders at full desktop width and is identical to `plain-http-warning` with the box checked, so AUTH-5 cannot be judged.

   Level: story. Fix: add the play functions and viewport listed in §9.

4. [major] The invite page names no organization, inviter, role or email (AUTH-40, "an invitation page that does not say who invited you to what"). `--invalid-link` shows no error message, only a dimmed Accept (AUTH-43: the button should be hidden and the message should explain). Stories: `pages-auth-inviteaccept--invalid-link` 1280 dark (`…/pages-auth-inviteaccept--invalid-link-1280-dark-wc-macos.png`), 900 dark. Level: local. Fix: an "X invited you to join **Org** as Role" line. On invalid or expired links, use an error `SignInMessage` and drop the button.
5. [major] Verify-email outcome messages look like buttons and the actual next step looks like plain text. "Email verified" and "HTTP 400" are centred inside full-width bordered boxes with no icon, while the next step ("Sign in to your account", "Back to Sign In") is a small mono link. The error box shows a raw "HTTP 400" with no cause and no "resend" action (AUTH-51/52, criterion 7, HF-6 no icon). The light error is red #dc2626 on pink #dcc7c7: 3.0:1, below 4.5 (HF-4). Stories: `pages-auth-verifyemail--success` 1280 dark (`…/pages-auth-verifyemail--success-1280-dark-wc-macos.png`), `--error` 1280 light (`…/pages-auth-verifyemail--error-1280-light-wc-macos.png`), `--missing-token` 1280 dark. Level: local, with tone colours hard-coded rather than from `--status-*` (AUTH-102). Fix: use `SignInMessage` (icon, left-aligned, `--text-primary` text on a tone tint), a primary "Continue" button, and a secondary "Resend verification email" button.
6. [major] Light input and focus boundaries are weak (HF-5, HF-9, AUTH-10/100):
   - The password input fill #f1f3f5 sits on the card #f3f3f3, so there is no tonal separation.
   - The focus outline #8dbafa is **1.8:1** against the card.
   - Disabled or busy inputs lose their edge entirely (1.07:1).
   - The eye icon (#7c7c7c) and the checkbox border reach only 3.75:1.

   Dark is better: focus border 5.15:1. But at rest the dark input has no outline (fill 1.12:1 vs card), and the eye icon and checkbox border are #475c85 at **2.26:1 / 2.83:1** (HF-5).

   Stories: `sign-in-password--default` 1280 light (`…/sign-in-password--default-1280-light-wc-macos.png`), `--both-factors-passkey-prompt` 1280 light, `--busy` 1280 dark (`…/sign-in-password--busy-1280-dark-wc-macos.png`), `--default` 900 dark. Level: token (`--border-interactive`, `--surface-input`, focus ring). Fix:
   - Light: a white input fill on the card, a 1 px #7f8a9c rest border and a 2 px #2563eb focus ring.
   - Dark: a #5a6f9c rest border, with the eye and checkbox glyphs on `--text-secondary`.

7. [major] The light card is inverted and nearly borderless. The card is #f3f3f3 grey on a white page with a #d1d5db border (1.47:1), so it reads as a disabled panel rather than the form surface. AUTH-103 asks for `border-bdr-interactive` with `shadow-md`. In dark, the card border #151c2c is 1.18:1 against the page, which is acceptable as a "quiet step". Stories: all 1280 light sign-in captures. Level: token (`--surface-card` light). Fix: a white card on `--surface-page` light (≈#f6f7f9) with a #c5cbd5 border and a visible shadow, or keep the page white and use a #7f8a9c-class border.
8. [major] Light links fail contrast and are not underlined. "Sign in with a passkey" is #2881ff on the notice tint: **3.54:1**. Invite's "Sign in to a different account" is 3.34:1, and the light wordmark is #2881ff at 3.7:1 (SET-124, AUTH-14). Stories: `sign-in-password--passkey-only-notice` 1280 light (`…/sign-in-password--passkey-only-notice-1280-light-wc-macos.png`), `pages-auth-inviteaccept--valid-invitation` 1280 light. Level: token (`--brand-primary` used as link text). Fix: a light link token of #1d5fd6 or darker (≥ 4.6:1 on white and on the card), with an underline on inline links.
9. [major] Dead-end or weak next steps. `passkey-only-notice` and `passkey-page-both-factors` offer only an inline link inside an info box, so the card has no button. `passkey-insecure-origin` removes the primary button instead of showing it disabled with the reason (AUTH-21), and drops the Keep-me-signed-in checkbox. Stories: `sign-in-password--passkey-insecure-origin` 1280 dark (`…/sign-in-password--passkey-insecure-origin-1280-dark-wc-macos.png`), `--passkey-page-both-factors` 1280 dark, `--passkey-only-notice` 1280 light and 900 dark. Level: local. Fix: render the primary "Sign in with a passkey" / "Sign in with your password" as a full-width button under the message. On an insecure origin, keep the button disabled with an `aria-describedby` reason.
10. [minor] Device page affordances:
    - Deny is a near-black box with a #151c2c edge (1.12:1), so it does not read as a button.
    - The device-code input edge is also 1.12:1.
    - The key fingerprint is 12 px mono crammed into two lines that break mid-hash, with no copy button (AUTH-32).
    - The intro paragraph is centred prose across 3 lines.

    Stories: `pages-auth-deviceverification--default` 1280/900 dark (`…/pages-auth-deviceverification--default-900-dark-wc-macos.png`), `--approved` 1280 light (Deny edge 1.11:1). Level: shared (button secondary). Fix: a secondary button with a `--border-interactive` (≥ 3:1) edge, a `surface-input` code field, the fingerprint grouped in 4-character blocks with a 32 px copy button, and the intro left-aligned.

11. [minor] Inline commands break mid-token. In `wrong-password`, "ah server / set-password" wraps inside the inline `code`. In `no-password-set`, the code blocks break at "--db- / path", "agent- / harbor" and "-- / server". The no-password-set notice is also nested three levels deep (card, then tinted message, then code block, then copy column), which eats width. Stories: `sign-in-password--wrong-password` 1280 light (`…/sign-in-password--wrong-password-1280-light-wc-macos.png`), `--no-password-set` 1280/900 dark (`…/sign-in-password--no-password-set-1280-dark-wc-macos.png`). Level: shared (`SignInMessage` code). Fix:
    - Inline: `white-space: nowrap` on inline `code`.
    - Blocks: `overflow-wrap: normal; word-break: keep-all` with horizontal scroll, or break only at spaces.
    - Layout: hang the code blocks at the message's full width, not indented under the icon.
12. [minor] The throttle copy reads "Try again in 300 s, until 14:05." AUTH-13 asks for the local end time for ≥ 60 s; the "300 s" should read "5 min". In the light disabled Sign-in button, #606060 on #79aefa is 2.77:1: exempt as disabled but faint, and the input stays focused while the button is blocked. Stories: `sign-in-password--throttled-long` 1280 light (`…/sign-in-password--throttled-long-1280-light-wc-macos.png`), 900 dark. Level: local. Fix: format durations ≥ 60 s as minutes, and use the disabled token pair at ≥ 3:1.
13. [minor] The wrong-password state does not mark the field. The input keeps its normal or focus border while the error sits below the button. Stories: `sign-in-password--wrong-password` 1280 light and 900 dark. Level: local. Fix: `aria-invalid` with a `--status-error` border on the input and the message linked via `aria-describedby`.
14. [minor] The verify-email loading state is a spinner with mono "Verifying your email..." text in an otherwise empty 448 px card (AUTH-50/90). Stories: `pages-auth-verifyemail--loading` 1280 light and 900 dark (`…/pages-auth-verifyemail--loading-900-dark-wc-macos.png`). Level: local. Fix: sans 14 px `--text-secondary` text, a "…" glyph, and `SignInShell` with an `h1` of "Verify your email".

**Pass/fail:**

- **WUI-HF-2:** pass on sign-in (hint 12 px, body 14 px, heading 20 px); device and verify use 11–12 px mono uppercase labels as field labels, which is the wrong role.
- **WUI-HF-4:** fail. Device Approve 1.26:1 dark and 3.7:1 light, invite Accept 3.7:1, light links 3.3–3.5:1, light verify error 3.0:1.
- **WUI-HF-5:** fail. Light input fill and focus 1.8:1, dark input rest 1.12:1, dark eye and checkbox 2.26–2.83:1, device Deny and code field 1.1:1.
- **WUI-HF-7:** pass for inputs and buttons (40 px). Links are text-height only (AUTH-112 asks for 24 px) and the eye toggle looks small; the hit area could not be checked from a still.
- **WUI-HF-8:** n/a.
- **WUI-HF-9:** partial. Dark focus is visible; light focus outline is 1.8:1, so it fails.
- **Criterion 7:** fail. Verify messages look like buttons while the actions look like text, Deny does not read as a button, and the light input does not read as an input.
- **Criterion 8:** n/a (no popups).
- **AUTH-1/2/3:** fail on device, invite and verify.
- **AUTH-40/43/44:** fail.
- **AUTH-21:** fail.
- **AUTH-80/82:** pass. The longest state, no-password-set, fits within 1000 px.
- **Window controls safe area:** pass.

**Top 3 fixes:**

1. Migrate DeviceVerification, InviteAccept and VerifyEmail to `SignInShell` with an in-card `h1`, sans labels, buttons and links, and the shared primary button (`--text-inverse` label). This removes findings 1, 2, 5 and 14 at once.
2. Fix the control-boundary tokens:
   - Light: `--border-interactive` → #7f8a9c, a white `--surface-input` on the card, and a 2 px focus ring in #2563eb (≥ 3:1).
   - Dark: `--border-interactive` → #5a6f9c for inputs, checkbox and secondary buttons; the eye glyph on `--text-secondary`.
3. Make every outcome a `SignInMessage` (icon, left-aligned, `--status-*` tint) plus a real next-step button. Add a light link token ≥ 4.5:1 with underline. Add the missing story plays (approved, expired, invite states) and the phone viewport.

**Cross-cutting notes:**

- Light `--brand-primary` #2881ff used as text (links, wordmark) fails AA everywhere it appears. A separate darker `--text-link` token is needed.
- Dark `--text-muted` #475c85 used for icon glyphs (eye, checkbox border) fails 3:1 on cards. The same likely applies to icon buttons in other surfaces.
- Light `--surface-card` #f3f3f3 combined with an input fill ≈ the card makes every light-theme input on a card invisible at rest (Settings forms likely too).
- Light focus ring (#8dbafa, ~1.8:1) is too pale everywhere it is used.
- Hard-coded tone boxes (`border-green-800 bg-green-900/20`-style, light pink #dcc7c7) instead of `--status-*` tints probably recur in other legacy pages.
- Buttons rendered in mono (legacy `font-mono` on page wrappers) may persist in portal and admin pages.

<details><summary>Captures reviewed (50)</summary>

| Story                                           | Width | Theme | SHA-256                                                            |
| ----------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `pages-auth-deviceverification--approved`       | 1280  | light | `e3afa8f7a7cc58fabfa7e06c47839d9e9ee42ddfea1c2ac199640b3df291c80f` |
| `pages-auth-deviceverification--approved`       | 900   | dark  | `4fc5e1dd5baf8eaba3337a9b83acba14816bc4042f7eb1c7898eeadee18b4274` |
| `pages-auth-deviceverification--default`        | 1280  | dark  | `0480445f8b03b1c9b5e412cc1a2c84c95c927eb0095f75cc295c32d305abcc2d` |
| `pages-auth-deviceverification--default`        | 900   | dark  | `5ad79bc79521afeab42d3f65bf737b2e6adeb72f9e24f55bb1b2965bc4322c73` |
| `pages-auth-deviceverification--expired`        | 1280  | dark  | `e016e740b64aa6a6d4fa9c52cd31fbf42cd644951ce478541b2833151f65d8d1` |
| `pages-auth-deviceverification--expired`        | 900   | dark  | `4fc5e1dd5baf8eaba3337a9b83acba14816bc4042f7eb1c7898eeadee18b4274` |
| `pages-auth-inviteaccept--expired-invitation`   | 1280  | light | `cfedb2df973aa6486a1d07f7870278d4331e820b8a32657b91dfcae38ab96142` |
| `pages-auth-inviteaccept--expired-invitation`   | 900   | dark  | `8199be59dd647ebebfa12a5a07b356af5271d8d883125bb36c230cc4ca707e66` |
| `pages-auth-inviteaccept--invalid-link`         | 1280  | dark  | `b77ca21a3598ccb3c664c039aaa9ecbf1b7b87f3c6484340a75dadd475a51f05` |
| `pages-auth-inviteaccept--invalid-link`         | 900   | dark  | `0a2a59377d8128592bafe561fafc73ba702a418bd3803f9e288d78e9cad40e0b` |
| `pages-auth-inviteaccept--loading`              | 1280  | dark  | `7a92958a7dfe02e5aad3411be67505df24df25eaf697603df0c5b6189c3ca8bd` |
| `pages-auth-inviteaccept--loading`              | 900   | dark  | `8199be59dd647ebebfa12a5a07b356af5271d8d883125bb36c230cc4ca707e66` |
| `pages-auth-inviteaccept--valid-invitation`     | 1280  | light | `cfedb2df973aa6486a1d07f7870278d4331e820b8a32657b91dfcae38ab96142` |
| `pages-auth-inviteaccept--valid-invitation`     | 900   | dark  | `8199be59dd647ebebfa12a5a07b356af5271d8d883125bb36c230cc4ca707e66` |
| `pages-auth-verifyemail--error`                 | 1280  | light | `c21467c510f7f7487fd6f3f4dfe1234ff753a7182ac6e69ccb5e09a42a4cb764` |
| `pages-auth-verifyemail--error`                 | 900   | dark  | `147c6f4c1392bfd5f817c261da0a527af6dcc234fa5605b9f932e2ffe74d7894` |
| `pages-auth-verifyemail--loading`               | 1280  | light | `6cdb7eeadcb67391a3315090561f0cb80bdeefde5175f80d68815a2dd9d5f312` |
| `pages-auth-verifyemail--loading`               | 900   | dark  | `bb1659b5be462fc647616bd72d2d2828a8bed189b44b6ac1857c8d5b2d3a26cf` |
| `pages-auth-verifyemail--missing-token`         | 1280  | dark  | `23cdbe55d25cb9fa5b859949022f4e838f2cc5599350b0876b12fddaa5a29d30` |
| `pages-auth-verifyemail--missing-token`         | 900   | dark  | `05d7c01d05dc1569330ca81a1ef046daf8cb88d547b4cae706f74e91243e3c37` |
| `pages-auth-verifyemail--success`               | 1280  | dark  | `d07b9c351ed9f011414bb114a4cf197da6b0a30da5ca1bccdc40545f1065fbd5` |
| `pages-auth-verifyemail--success`               | 900   | dark  | `baad77929aa70d33d21528c4d1af0d23afeacb782ca359a47dd9156e6bc19e23` |
| `sign-in-password--both-factors-passkey-prompt` | 1280  | light | `bc63ee46913ce796a940ec0fbb27014b226404f423b86d1810bc4737a6c502b2` |
| `sign-in-password--both-factors-passkey-prompt` | 900   | dark  | `58d585a1f85de87ae97cfbfba236b8feac2a9a0703529f9f8e59cc3ec653e450` |
| `sign-in-password--busy`                        | 1280  | dark  | `61409a58514ef98f4634b44ad8d00c0a73684d9f613e5a722e966497b0118276` |
| `sign-in-password--busy`                        | 900   | dark  | `c2890e06057e680879b05cfd325fc544e589b0922a68b8c008a9264a4ef0ef5d` |
| `sign-in-password--default`                     | 1280  | light | `39ecb6999f3d6b668d8ec84d602c94c10aa3d4da5f8eeae0fab5307ea6569caf` |
| `sign-in-password--default`                     | 900   | dark  | `bad9d868e62d35db43d3a53fc4f371a6f2e69f5070eec9b7b4d11f0215f2b7ee` |
| `sign-in-password--no-password-set`             | 1280  | dark  | `ef474033489550f21b71392bc50196d092bc4450c3467c5be82d7c222e67efef` |
| `sign-in-password--no-password-set`             | 900   | dark  | `4cbec022e38d676348e831a0ec6ff4c0795959bd128923946f17d43802cd2f11` |
| `sign-in-password--passkey-insecure-origin`     | 1280  | dark  | `52f54ab4e1446bb958398088b183c2cd2ca24e97415a48e0e34c644f9443b914` |
| `sign-in-password--passkey-insecure-origin`     | 900   | dark  | `676fca74d9554ebf825de2f5cb0471bf738136f909e3ce291301072adc4c6685` |
| `sign-in-password--passkey-only-notice`         | 1280  | light | `d723f2b88e4a412edefab55efcf8b5d7cff8cab1a195c93f1eccaa7688da5d6e` |
| `sign-in-password--passkey-only-notice`         | 900   | dark  | `9407f2e8f2107d65e2a38417f1868a3fd67e618880e0b8d9c567902081d35d37` |
| `sign-in-password--passkey-page`                | 1280  | light | `596ca44e1924b8093a445451b80996b41a82a21a9d360d9fa7fb0b34353d23d1` |
| `sign-in-password--passkey-page`                | 900   | dark  | `bebef8dbe2ccbc073871136ffec08eb24638fe2d1e7a4c71e8f64c7c404ce67a` |
| `sign-in-password--passkey-page-both-factors`   | 1280  | dark  | `3c6277efffb67ef23bc1742774f60773841bcc7dd21b628f49abe35fa96b6f29` |
| `sign-in-password--passkey-page-both-factors`   | 900   | dark  | `18d666c159264fa0a898427a0e1f8cd1da6ecac30cc32289e9ea8f669ac1f965` |
| `sign-in-password--phone-width`                 | 1280  | dark  | `25478a3f08caa723037d6ec8ddc14ec3792aa9f650c8de1c54b3ab96b351e3a1` |
| `sign-in-password--phone-width`                 | 900   | dark  | `bf66ace7bd55da05ac2b6b63e9adfe1c7c1e34b081887f1e30a99ff5020d18e2` |
| `sign-in-password--plain-http-warning`          | 1280  | dark  | `27207c7cfb6e7dad544d15befb44a850df1a72ab78d9a8268e7ed4364c2e612b` |
| `sign-in-password--plain-http-warning`          | 900   | dark  | `02742e007868ad8d2e3478f863669e0c774ab3514b991a7ddcc4a448825b3a2b` |
| `sign-in-password--throttled`                   | 1280  | dark  | `a659ea04078992ddfd5ca22922723050727761ddbe6641c8098ddc6dc41e1e9d` |
| `sign-in-password--throttled`                   | 900   | dark  | `204fc3dc3ce6fcd1934e548409169cc5fa0594a56658713abf0c02f61d16f462` |
| `sign-in-password--throttled-long`              | 1280  | light | `18391e8b40ec57e3eac802d73bb631c19dc498763d7c10a71de4d8efaa0dfb93` |
| `sign-in-password--throttled-long`              | 900   | dark  | `0a169d516b50f30d9e986222a7514e7daedab9702b8e9e3d2b6cb0ed6f327c26` |
| `sign-in-password--unreachable`                 | 1280  | light | `5f18964bf6e5017187128bc0b3e77eb7c2966db9208938dbbff5bda45c6d251a` |
| `sign-in-password--unreachable`                 | 900   | dark  | `fe23a034b67bb46700f5ca0fd86ef2ea868e9050c2f0e2fac34fdef6acda9dcc` |
| `sign-in-password--wrong-password`              | 1280  | light | `2a3088be5987e933f674006ae7da0e6c69e9f115da6ad78aaea96a4a46c1569a` |
| `sign-in-password--wrong-password`              | 900   | dark  | `984df6855b3ba2390fb1c12eab0a1e5c725600770fcae172c91de2e9c315d940` |

</details>

## `states-arena-leaderboard`

Briefs: arena-leaderboard.md.

**Group rating:** 4/10

### states-arena-leaderboard

**Rating:** 4/10 — the type, tabs and table read cleanly, but both pages are story-only copies in fixed boxes that size to their content. Answers show raw markdown in secondary grey. The light theme loses the disabled, skeleton and success tones. Emoji are used for ranks and picker icons.

Capture notes (not design findings): no macOS traffic lights appear in any of the 22 captures, so WUI-SH-9 cannot be judged for this group. The light-theme component stories render on a dark Storybook canvas. Manrope does not load, so the captures show a fallback sans. All `pages-arena--*` and `pages-leaderboard--*` captures are a **copy of the page** (`ArenaStoryView` / `LeaderboardStoryView`) with no shell (ARENA §9). Also, this group was captured only at 1600 (pages) and 1280 (components), so the 900/1280/1920 checks in §9 are not covered.

**Findings** (most severe first):

1. [blocker] Page frame: each story is a fixed-height box (Arena 700 px, Leaderboard 600 px) centred on the canvas, and its width follows its content. Arena is 548 px wide when empty or in progress and 944 px when complete or after the vote. Leaderboard is 652 px wide with data and 400 px when empty. Titles jump between y=180 (Arena) and y=230 (Leaderboard), and between x=550, 352, 498 and 624. In `battle-complete`, the panes and the vote row are clipped at y=850: the vote row never shows (ARENA-7, ARENA-53; §8 "700 px height inside a 1000 px viewport"). Stories: `pages-arena--empty-state` 1600 dark/light (`.../pages-arena--empty-state-1600-dark-wc-macos.png`), `pages-arena--battle-complete` 1600 dark/light (`.../pages-arena--battle-complete-1600-dark-wc-macos.png`), `pages-leaderboard--empty-leaderboard` 1600 dark/light (`.../pages-leaderboard--empty-leaderboard-1600-dark-wc-macos.png`). Level: shared component (secondary page frame, SET-1/2). Fix: extract `ArenaView`/`LeaderboardView`; render inside the Navbar shell with `w-full max-w-[1560px] mx-auto px-6 min-h-full`. Cap the leaderboard table at `max-w-[1200px]`. Drop the fixed `h-[700px]`/`h-[600px]`.

2. [blocker] Answer text (ARENA-5): markdown shows as raw text (`**TCP**`, `**When to use UDP:**`). The body text is `--text-secondary` grey, not `--text-primary`. Panes are about 400 px of text (≈ 55 ch at 14 px), below 60 ch at 1600. Stories: `pages-arena--battle-complete` 1600 dark/light (`.../pages-arena--battle-complete-1600-light-wc-macos.png`). Level: local. Fix: render with the feed's markdown renderer; use `text-[var(--text-primary)] text-sm leading-[1.6]`; give the panes the wider frame from finding 1.

3. [major] Light-theme disabled Battle! is white on a pale blue (~#8fbcff), about 1.9:1, and barely readable. Dark disabled Battle! (dark text on a desaturated teal) looks like a style variant rather than disabled. In `empty-state`, Battle! is fully enabled with an empty prompt (ARENA-3/82, SET-21). Stories: `pages-arena--battle-in-progress`, `battle-complete`, `after-vote`, `deep-thinking-mode` 1600 light (`.../pages-arena--battle-in-progress-1600-light-wc-macos.png`), `empty-state` 1600 dark. Level: shared component (primary button). Fix: use the shared disabled button state: `--surface-hover` fill, `--text-muted` label (raised value), `cursor-not-allowed`, a reason tooltip, and no opacity on brand. Disable Battle! when the prompt is empty.

4. [major] Light-theme selected segment and primary buttons: white on `#2881ff` is 3.7:1 (ARENA-3, ARENA-72, SET-20). This covers "Instant"/"Think"/"Deep Think" selected, Battle!, and "A is better"/"B is better". Stories: `pages-arena--empty-state`, `deep-thinking-mode` 1600 light (`.../pages-arena--deep-thinking-mode-1600-light-wc-macos.png`). Level: token. Fix: in light, make `--brand-primary` for fills ≈ #1d6fe0 (≥ 4.6:1 with white), or add `--brand-fill` and map `text-on-brand` to it.

5. [major] Light-theme skeletons are invisible: white bars on the #f3f3f3 card, about 1.1:1 (ARENA-6). Stories: `pages-arena--battle-in-progress` 1600 light (`.../pages-arena--battle-in-progress-1600-light-wc-macos.png`). Level: shared component (skeleton). Fix: give the skeleton a `--surface-hover`/`--border-default` tone (≈ #e2e5ea on light); use one skeleton token in both themes. The pane also lacks a "Writing…" status in its header.

6. [major] Muted text tokens fail WUI-HF-4 in dark. Leaderboard column headers (RANK…TREND), the footer ("2203 total battles", "Last updated…"), the picker section labels "ARENA MODES"/"MODELS" and "Selected badge:" are #475c85-like, about 2.5:1. The prompt placeholder "Enter your question..." is the same tone. In light, the headers and footer are #7c7c7c-like, about 3.7:1 on #f3f3f3. Stories: `pages-leaderboard--coding-leaderboard` 1600 dark (`.../pages-leaderboard--coding-leaderboard-1600-dark-wc-macos.png`), `components-arenamodepicker--default` 1280 dark (`.../components-arenamodepicker--default-1280-dark-wc-macos.png`). Level: token. Fix: dark `--text-muted` → #8190b6 and light → #6b6b6b (per WUI-HF-4). ARENA-40 asks for `--text-secondary` on picker section labels.

7. [major] Arena reveal (ARENA-8): the deltas are bare "-12"/"+12" with no arrow, at about 11 px. The light green "+12" is about 3.3:1 (ARENA-71). The winner pane has no outline. The answers collapse to a 2-line ellipsis, so the user can no longer read what they voted on. "Result: Model B Wins" is plain text beside a "New Battle" button that looks like an outline chip. Stories: `pages-arena--after-vote` 1600 dark/light (`.../pages-arena--after-vote-1600-light-wc-macos.png`). Level: local. Fix: use "▲ +12" / "▼ −12" (true minus) at 12 px 600 with `--status-success-text` (light ≈ #15803d) and `--status-error-text`; put `outline: 2px solid var(--status-success)` on the winning pane; keep the full answer; use the shared secondary button.

8. [major] Leaderboard rank and trend (ARENA-23, ARENA-26): ranks 1–3 are Unicode emoji medals, about 14 px, that replace the digit. Trends are "+23"/"-5" with no arrow. The light "+23" green is about 3.3:1. Stories: `pages-leaderboard--coding-leaderboard`, `chat-leaderboard`, `deep-thinking-leaderboard` 1600 dark/light (`.../pages-leaderboard--chat-leaderboard-1600-light-wc-macos.png`). Level: local and token (success text tone). Fix: use a 20 px SVG medal plus the digit with `aria-label="Rank 1"`, and "▲ 23"/"▼ 5" with the success/error text tokens.

9. [major] Arena picker icons are emoji (sparkles, scales, money bag, die, crossed swords on the badge), which fails ARENA-41/43 and the style target. The badge × is about 8 px with no visible hit area, failing WUI-HF-7 (24 px) and the "Exit arena mode" target. The selected check is about 8 px; ARENA-42 asks for 16 px. Stories: `components-arenamodepicker--balanced-selected` 1280 dark/light (`.../components-arenamodepicker--balanced-selected-1280-dark-wc-macos.png`). Level: shared component (ArenaModePicker/ArenaModeBadge). Fix: use 16 px lucide line icons (Sparkles, Scale, Coins, Dices, Swords), a 24×24 `icon-button` clear with a 14 px X, and a 16 px Check.

10. [major] Picker popup edge (criterion 8, WUI-HF-5): in dark, the popup border against the page is about 1.3:1 and the fill is almost the same as the canvas, so the popup edge is hard to see. The picker rows are about 52 px and the model rows about 36 px. The model rows are indented 8 px more (x=501) than the section label (x=493), and there is no icon column to explain the indent. The top padding above "ARENA MODES" (≈ 10 px) is less than the bottom padding. Stories: `components-arenamodepicker--default` 1280 dark/light, `--balanced-selected` 1280 dark/light. Level: shared component (`.popup-surface`). Fix: use `.popup-surface` (border ≈ #5a6f9c dark / #7f8a9c light plus `--shadow-popup`), `p-1` with 8 px row padding, and the section label at the row text's left edge; reserve a 16 px icon slot for models or drop the extra indent.

11. [minor] The controls row is at three heights: segmented control about 28 px, select about 30 px, Battle! 36 px (ARENA-3, §8). The select reads "Arena: Balanced" with no chevron, so it looks like a static chip rather than a select (criterion 7). Stories: every `pages-arena--*` 1600 dark/light. Level: shared component (SET-10/15). Fix: make all three `h-8` (32 px), add a chevron to the select, and use the leading label "Arena mode".

12. [minor] Input and segmented boundaries are faint. The textarea border is about 1.3:1 in dark and about 1.2:1 in light, and the segmented control's outer edge is barely visible in light, failing WUI-HF-5/SET-11. The leaderboard selects have the same problem. Stories: `pages-arena--empty-state` 1600 light, `pages-leaderboard--coding-leaderboard` 1600 light. Level: token (`--border-interactive`). Fix: dark #5a6f9c, light #7f8a9c (per WUI-HF-5).

13. [minor] Vote row (ARENA-7): "A is better" and "B is better" are filled with brand colour. They compete with Battle! (also brand, now disabled) and sit as a centred group, not under their panes. "Tie" uses primary-coloured text and "Both bad" uses muted text, so the two secondary buttons look different. No 1–4 key hints appear. Stories: `pages-arena--deep-thinking-mode` 1600 dark/light. Level: local. Fix: give both secondaries the shared secondary button style; add `kbd` hints in tooltips. Consider outlined brand buttons for A/B while Battle! stays the only solid primary.

14. [minor] Leaderboard table polish. The provider values start 14 px right of the "PROVIDER" header (the empty slot of the undefined `--color-provider-*` dot, ARENA-25). The rank header is left-aligned while the digits are centred. Row 8 is cut by the footer and leaves stray glyph fragments at y≈760. The filter selects are about 30 px with 12 px text and no labels (ARENA-21). Stories: `pages-leaderboard--coding-leaderboard`, `chat-leaderboard` 1600 dark/light. Level: local plus token. Fix: define the provider tokens or remove the dot span; align the header and cells; scroll inside the frame with a sticky header; use `h-8` selects with 13 px text and the leading labels "Language"/"Period".

15. [minor] Empty states. The leaderboard's "No battles yet" is in `--text-secondary` at about 18 px, with no "Start a battle" CTA (ARENA-28, SET-6). The arena empty state has no one-line explanation of the flow below the controls (ARENA-10). Stories: `pages-leaderboard--empty-leaderboard` 1600 dark/light, `pages-arena--empty-state` 1600 dark/light. Level: shared component (EmptyState). Fix: show the heading in `--text-heading` at 14–16 px 600, the description at 13 px, and a primary "Start a battle" button linking to `/arena`; add a one-line hint in the arena.

**Pass/fail:**

- WUI-HF-2: pass, marginally (filter selects and segment labels at 12 px; the deltas at ~11 px are borderline).
- WUI-HF-4: fail (dark muted headers, footer, section labels and placeholder at about 2.5:1; light disabled Battle! about 1.9:1; light white-on-brand 3.7:1; light success +N about 3.3:1).
- WUI-HF-5: fail (textarea, selects, segmented edge, popup edge).
- WUI-HF-7: fail (badge × about 8 px).
- WUI-HF-8: n/a (no icon-button group shown); the vote secondaries are inconsistent.
- WUI-HF-9: not shown (no focus state captured).
- Criterion 7: partial (tabs and selected segment are clear; the arena select reads as a chip, the disabled Battle! is ambiguous, and light inputs are faint).
- Criterion 8: fail (dark popup edge, not `.popup-surface`, emoji icons).
- Window-controls safe area: not judgeable; the traffic lights are not rendered in these captures.
- Surface-critical:
  - ARENA-5: fail.
  - ARENA-7/53: fail (vote row clipped or absent).
  - ARENA-23/25/26: fail.
  - ARENA-41/43: fail.
  - §8 "copy of the page": fail.

**Top 3 fixes:**

1. Extract `ArenaView`/`LeaderboardView`, render them in the real shell at full width and height with `max-w-[1560px]`/`max-w-[1200px] mx-auto px-6`, and make the vote row sticky.
2. Fix the tokens:
   - dark `--text-muted` #8190b6, light #6b6b6b;
   - `--border-interactive` #5a6f9c / #7f8a9c;
   - a light brand fill ≈ #1d6fe0 for white text;
   - success/error _text_ tones (light ≈ #15803d / #b91c1c);
   - one shared disabled-button state with no opacity on brand.
3. Render answers as markdown in `--text-primary` 14/1.6. Replace every emoji (medals, picker icons, swords) with SVG line icons plus digits. Add ▲/▼ to deltas and trends. Give the badge clear button a 24×24 hit area, and add the winner-pane outline.

**Cross-cutting notes:**

- Dark `--text-muted` (table headers, footers, popup section labels, placeholders) fails at about 2.5:1 everywhere it is used.
- The light theme has no usable disabled-primary state: brand plus opacity gives about 1.9:1. This likely affects Send/Go and dialog buttons too.
- Light `#2881ff` with white text (3.7:1) affects every selected segment and primary button app-wide.
- Light skeletons use a white bar on a near-white card, so they are invisible wherever the shared skeleton is used.
- The success/error tones are used as text without a darker text variant; this affects ELO, diff stats and status labels.
- Popups that do not use `.popup-surface` (this picker) lose the edge in dark.
- `--color-provider-*` tokens are undefined. Check other provider badges, such as the models dropdown and the agent picker.
- The `-wc-macos` captures did not render the traffic lights in this group. The capture tool should verify the overlay before other groups rely on it.

<details><summary>Captures reviewed (22)</summary>

| Story                                           | Width | Theme | SHA-256                                                            |
| ----------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `components-arenamodepicker--balanced-selected` | 1280  | dark  | `da3a2a589093e1041a3243b89e0f87b3755a0c703ccf78893d50f2fe5104eb67` |
| `components-arenamodepicker--balanced-selected` | 1280  | light | `3fa4440c03dcfaed494d9e2f8dfbdddd743a194914d65f2a2761feb4ca4b389f` |
| `components-arenamodepicker--default`           | 1280  | dark  | `cf0b30a2e56604882c7de8ccb5f8aa5d7af33e0089079497d35ddbba53abce0f` |
| `components-arenamodepicker--default`           | 1280  | light | `80e2a0cb339a26871b3320324a935695df84528e81832dbd620047757bb0e534` |
| `pages-arena--after-vote`                       | 1600  | dark  | `efab0d2b11560c8ace4ad5478a6e4b03f71eeca439326883e12cfcd35cd07949` |
| `pages-arena--after-vote`                       | 1600  | light | `bbf699334be4155748d9ade68889ec0ac4717d3376382bd2c962a083931e1c2d` |
| `pages-arena--battle-complete`                  | 1600  | dark  | `0c818e825de3dc64f5671496cf4e61b85b06339849be28059e1950bc212d25fa` |
| `pages-arena--battle-complete`                  | 1600  | light | `9058b59f83354b667061975689335b8d9e3d45beb6f7273411a3563b5965159f` |
| `pages-arena--battle-in-progress`               | 1600  | dark  | `4faee67b59a7001d4d76f68ae6c4eb912e4467703bf3735739b2ffff02c46901` |
| `pages-arena--battle-in-progress`               | 1600  | light | `b5b66109ebe6961f4c8ff4bc5582284f188c88a2f146d91414224ad9294ad15f` |
| `pages-arena--deep-thinking-mode`               | 1600  | dark  | `bd3b4a30d128a6addb4780b5af13c92d9a701fc0e3e6de76611492decebaa4ee` |
| `pages-arena--deep-thinking-mode`               | 1600  | light | `b57ff9b0cc15f9b858b4ce80e15475656aaf738bca4eac7de9ee75f871a7a4c7` |
| `pages-arena--empty-state`                      | 1600  | dark  | `0f04ea5c6f67a80270015ec84605831b6d33693200e1fabc4cb487337d183cc3` |
| `pages-arena--empty-state`                      | 1600  | light | `8431b7ff57ebe7ea8755f80f9d9c437555495edfc25968af81c36d839f6026b0` |
| `pages-leaderboard--chat-leaderboard`           | 1600  | dark  | `2ff003aeff9f546c2a9390db1cbf1f451ce86af2471b87204a37a4eccedd8170` |
| `pages-leaderboard--chat-leaderboard`           | 1600  | light | `9cb51f93b923f479ac4c03918c1717f813cff8ef940af9c3aef540112f12c092` |
| `pages-leaderboard--coding-leaderboard`         | 1600  | dark  | `58955a76fd306a22940a5f5e626a6ee0633e506d2c024e5755dd1354100299b4` |
| `pages-leaderboard--coding-leaderboard`         | 1600  | light | `2a56ef08ba7fa3391bba899a214469d6119a4ebf1bac5d58621e46402530c523` |
| `pages-leaderboard--deep-thinking-leaderboard`  | 1600  | dark  | `10a2551ba6be2396cd6611522ae68b6b1933fe3148c1011e331f43f2af3f6688` |
| `pages-leaderboard--deep-thinking-leaderboard`  | 1600  | light | `6e00a5b0c8ca0e2aed601e6f2927e1a720123f6d403a554b44f0b251fa19b64d` |
| `pages-leaderboard--empty-leaderboard`          | 1600  | dark  | `90b66210978d4d630717ffa57d97d70c6a33a3522086a782f6d25ef0118289a8` |
| `pages-leaderboard--empty-leaderboard`          | 1600  | light | `30180d733b4cda3402d8770837718b194dd67d091e945662a55013429843b90f` |

</details>

## `states-portal-admin`

Briefs: portal-and-admin.md.

**Group rating:** 5/10

### states-portal-admin (Portal, admin fleet, marketplace, hosted platform pages — 1600 px sample)

**Rating:** 5/10. The WebUI-side portal (API keys, credentials, fleet, marketplace) reads as one calm product. The hosted `platform-*` family looks like a different product: all-mono "terminal" styling, illegible light-theme badges, the traffic lights colliding with shell headers, and about a third of the stories never reaching their named state.

Capture artifacts (mentioned once, not scored): traffic lights drawn on fullscreen component stories away from the window corner; light-theme component stories (`admin-fleetdashboard--healthy-fleet`, `components-portal-*` light, `components-marketplace-departmentconnectors--*` light, `platform-upgradecta--managed-executors`, `platform-platformonly--platform-enabled`) rendered on a dark Storybook canvas; Manrope not loading (fallback sans).

**Findings** (most severe first):

1. [blocker] Stories that do not show the state they are named for. The captures are useless for review, and the platform stories render only an "available on Agent Harbor Cloud" gate card, which sits flush against the viewport top (y=0, top border clipped). Stories: `platform-admin-customerdetailpage--default` 1600 light (`.../platform-admin-customerdetailpage--default-1600-light-wc-macos.png`), `--many-members` dark, `platform-admin-customerspage--filtered-by-enterprise-plan` dark, `--filtered-by-team-plan` light, `--sorted-by-mrr` light (identical sha to team-plan), `platform-admin-executorfleetpage--filtered-by-running` dark, `--filtered-by-small` light, `platform-admin-revenuepage--high-growth` dark, `--mixed-revenue` light. Error states that show no error: `platform-auth-resetpasswordpage--confirm-with-error` dark, `--request-with-error` light, `platform-auth-signuppage--with-server-error` light. Settings states that show "You are not part of an organization yet.": `platform-portal-settingspage--delete-modal-ready` dark, `--save-success` light. Other stories missing their state: `platform-settings-orgconfigeditorpage--conflict` dark (no conflict banner), `platform-settings-orgsettingspage--deletion-completed` light (no completion state), and `components-portal-browserprofilemanager--add-profile-form` light (no form). Level: story fixtures and capture tooling. Fix: give the platform stories a platform-enabled decorator and seeded org/session context, and add play functions that submit the forms so the error and modal states render. Give the gate card `mt-16` (or centre it) so it does not hug the top edge.

2. [major] Window-controls safe area: the traffic lights overprint real UI. In the portal and admin shells they sit on top of the nav title, so "Portal" reads as "●P●rt●l" and "Admin" as "A●m●n". Stories: `pages--portal-dashboard-page` 1600 dark (`.../pages--portal-dashboard-page-1600-dark-wc-macos.png`), `pages-portal-api-keys--default` 1600 dark, `pages--admin-dashboard-page` 1600 light. They also cover the "NAME" table header in `platform-portal-team-memberstable--members-table-empty` 1600 light, touch the "Usage Statistics" `h1` in `platform-portal-usagepage--default` 1600 light, and sit on the "← All breakage groups" back link in `platform-admin-breakagegroupdetailpage--resolved` 1600 dark. Level: shared component (portal/admin shell header, platform page container). Fix: give the shell header `padding-left: var(--wc-safe-inset, 80px)` (WUI-SH-9), or put the title under a 28 px drag strip. Platform pages that have no shell need `pt-[var(--wc-safe-top)]` (≈ 40 px) on the page container.

3. [major] Hosted platform pages are set entirely in JetBrains Mono: headings, labels, buttons, body copy and table headers (PORT-100, WUI-HF-3, §8 anti-pattern "monospace headings"). The "Agent Harbor" wordmark on auth/onboarding is also cyan/blue mono. Stories: `platform-portal-billingpage--no-invoices` dark, `platform-portal-subscriptionpage--enterprise-plan` light, `platform-auth-loginpage--default` light, `platform-onboarding-onboardingwizard--step-1-with-validation` light, `platform-admin-breakagegroupdetailpage--resolved` dark, `platform-settings-orgsettingspage--deletion-completed` light, and every other `platform-*` page. The WebUI-side components repeat the problem in their section titles "Browser Profiles", "Notification Channels" and "Credentials & Sessions" (`components-portal-browserprofilemanager--empty` dark, `components-portal-channelsettings--empty` light, `components-portal-credentialsmanager--needs-attention` dark). Level: token (platform base `font-family`) plus local headings. Fix: set `body { font-family: var(--font-sans) }` in the platform stylesheet and keep `font-mono` only for IDs, keys, amounts in tables, hostnames and CLI. Replace the `font-mono` heading class with `text-lg font-semibold` sans.

4. [major] Light-theme badges are illegible: cyan text on a grey-teal pill, about 1.3–1.6:1 (PORT-111, WUI-HF-4). Affected: the "Enterprise" plan badge and the "Default" card badge in `platform-portal-subscriptionpage--enterprise-plan` 1600 light (`.../platform-portal-subscriptionpage--enterprise-plan-1600-light-wc-macos.png`), and the "Team" current-plan badge in `platform-settings-orgsettingspage--deletion-completed` 1600 light. Related light-theme status text that fails on white: "Provisioning" yellow (~2:1) and the green "Start" action in `platform-portal-executorspage--table-active` light; the "privileged" amber pill in `platform-portal-marketplacepage--nothing-entitled` light; the `write-gated` amber chips and the "Credential status unavailable" amber prose in `components-marketplace-departmentconnectors--loaded` light; the light-cyan "spend.approve"/"notified" chips in `--catalog-error` light; and the cyan current-task line on the fleet cards in `admin-fleetdashboard--healthy-fleet` light (~1.8:1). Level: token (the dark brand cyan is reused for light). Fix: in light, badge text uses `--brand-primary` dark tone (#0369a1 / sky-700) on `--brand-light` fill. Warning text uses yellow-700 (#a16207) and success text green-700 (#15803d), per the WUI-HF-4 table.

5. [major] Light-theme primary buttons: white 600-weight 13–14 px mono text on #2680ff measures ~3.7:1, which fails 4.5:1. Stories: `platform-auth-loginpage--default` "Sign In", `platform-onboarding-onboardingwizard--step-3-empty` "Finish", `platform-portal-marketplacepage--nothing-entitled` "Purchase", `platform-portal-subscriptionpage--add-card-modal-with-error` "Save Card", `components-portal-browserprofilemanager--add-profile-form` "Add Profile". The add-profile and channel "Add Channel" buttons even use black text on the blue (~5.6:1), so the blue button exists in two variants. Disabled buttons fade to illegible: "Save Changes" (white on #93c5fd, ~1.8:1) in `platform-settings-orgsettingspage--deletion-completed`; "Approve & Execute"/"Reject with Feedback" in `components-marketplace-departmentconnectors--catalog-error` and `--loaded` light; "Re-check" in `components-portal-configurecredentialswizard--needs-setup` light. Level: token / shared Button. Fix: light `--brand-primary` → #1d6ae5 (≥ 4.6:1 with white) and one `.btn-primary` foreground. Disabled keeps a ≥ 3:1 label with `--text-muted` on `--surface-hover` fill plus `cursor-not-allowed` instead of `opacity-50` on brand.

6. [major] Dark muted text below AA throughout: table body cells (Description/Created/Last used) in `pages-portal-api-keys--default` dark; Health/Expiry/Last refresh in `components-portal-credentialsmanager--needs-attention` dark; field labels ("Allowed egress hosts", "Read-only tools (1)", "none") and package-ID lines in `components-marketplace-departmentconnectors--credential-status-unavailable` dark; "5 seats × $15.00/seat", the date range and the "MACHINE CLASS" header in `platform-portal-billingpage--no-invoices` dark; the footnote in `platform-admin-breakagegroupdetailpage--resolved` dark; "Strength: Fair" in `platform-auth-signuppage--password-strength-fair` dark; empty-state copy in `components-portal-browserprofilemanager--empty` dark. All are the #475c85-family `--text-muted` (~2.4–2.6:1; WUI-HF-4). The disabled "Current Plan" label in `platform-portal-subscriptionpage--plan-comparison-from-free` is ~1.8:1. Level: token. Fix: dark `--text-muted` → #8190b6 as the brief proposes. In data tables, use `--text-secondary` for cell values; muted is for metadata only.

7. [major] Control boundaries invisible in dark (WUI-HF-5, criterion 7). Secondary buttons ("Cancel", "Back", "Skip", "Add Payment Method", "+ Add role", "Contact Sales", "Remove") have a ~1.2:1 outline, so they read as stray text: `platform-portal-executorspage--provision-modal-open`, `platform-onboarding-onboardingwizard--step-3-invite-team`, `platform-portal-billingpage--no-invoices`, `platform-settings-orgconfigeditorpage--conflict`. Inputs and selects are fill-only with no edge (`platform-auth-loginpage--with-email-only`, `platform-portal-teammanagementpage--empty`). In the light theme, the "Downgrade" ghost buttons in `platform-portal-subscriptionpage--enterprise-plan` have no visible edge, and the "Check Status / Launch Login / Delete" row actions in `components-portal-browserprofilemanager--add-profile-form` and "Verify / Refresh now / Rotate / Share" in `credentialsmanager--needs-attention` are bare text links. Level: token (`--border-interactive`) plus shared Button ghost variant. Fix: `--border-interactive` → #5a6f9c dark / #7f8a9c light. Secondary buttons get a 1 px border in that token. Row actions become `btn-ghost-sm` (28 px, hover fill, visible focus ring).

8. [major] Modals barely separate from the backdrop in dark (criterion 8, PORT-112). Examples: "Provision Executor" in `platform-portal-executorspage--provision-modal-open` dark and "Invite Member" in `platform-portal-team-memberstable--invite-modal-with-error` dark. The backdrop is near-black, and the modal border (~1.3:1) plus a fill only one step lighter give no readable edge. The close "×" in the provision modal is ~10 px, muted, under the 24 px target (WUI-HF-7). In light, `platform-portal-subscriptionpage--add-card-modal-with-error` uses a flat 60 % grey backdrop and the modal surface is grey #f3f3f3 rather than the popup white. Level: shared component (Modal) → `.popup-surface`. Fix: modals use `.popup-surface` (`--surface-popup`, `--border-popup` at ≥ 3:1, `--shadow-popup`), the backdrop `bg-black/50` becomes a token, and the close button is `barIconButtonClass` 28 px.

9. [minor] Portal shell inconsistency (PORT-1/2/5, PORT-6). The portal shell title is 18 px bold sans, the nav section has no heading, and the active item is a tint plus cyan text, which is good. The admin shell (`pages--admin-dashboard-page` light) shows a dev placeholder card, "Dashboard stats will load from the API. In production…" (criterion 6). Hosted platform pages (`platform-portal-billingpage--*`, `subscriptionpage`, `marketplacepage`, `usagepage`) render without the portal shell, at three different left edges (x=16, 304, 432). Level: story/shell. Fix: wrap the `Platform/Portal/*` stories in the real portal shell. Replace the admin placeholder with an empty state that names the action.

10. [minor] Form label/field rhythm and fieldset styling in `platform-settings-orgsettingspage--deletion-completed` light: "Logo URL" sits 10 px under the previous input while other labels get 20 px. The "Organization Defaults" legend straddles the fieldset border, the "Slug" and "Created on" rows crowd the Save button, and the "Danger Zone" uses a 2 px saturated red border that dominates the page. `platform-settings-orgconfigeditorpage--conflict` dark: role inputs ("founder", "\*") have no labels, sections abut with no gap, and "Save Organization" touches the last card. Level: local. Fix: one `space-y-5` field stack and a 1 px `--status-error` border at 40 % for the danger zone. Label every input (`Role name`, `Grants`), add `gap-4` between section cards, and put the save action in a right-aligned footer.

11. [minor] Onboarding stepper and role select. In `platform-onboarding-onboardingwizard--step-3-*` all three step circles are identical filled brand, so completed and current cannot be told apart (WUI-HF-10). The role `<select>` chevron overlaps the "Operator" text (left edge, x≈940) in both themes. Level: local. Fix: completed steps get a check glyph and an outline style, and the current step keeps the filled style with a bold label. The select gets `pr-8` with its chevron positioned right.

12. [minor] Marketplace (WebUI) and department connectors. In `components-marketplace-marketplaceframework--with-installed` dark, "Reload catalog" wraps onto two lines, "Enable at" wraps, and the header controls differ in height (32/40/54 px). The "installed" pill looks like a button beside the real "Install" button. In `components-marketplace-departmentconnectors--loaded` light, the department headings ("Finance & Billing", "Marketing & CRM", "Held write-gated tool calls") are dark text on the dark canvas (story artifact) but carry a mono badge glued to the heading. The cards stretch to 610 px, and a single card per row leaves a 600 px empty band at 1600 (PORT-92). The fleet dashboard (`admin-fleetdashboard--healthy-fleet` light) "Idle (4 active tests)" banner reads as a disabled button. Level: local. Fix: `whitespace-nowrap` and the 32 px control height for header actions; render "installed" as a status chip with a check glyph; use `grid-cols-[repeat(auto-fill,minmax(360px,1fr))]` for the connector grid; restyle the fleet status as a left-aligned status line with a glyph.

13. [minor] The fixtures contain what appears to be real personal account data: a personal e-mail in the browser-profiles story and a full personal name and handle in the org-config story. Level: story fixtures. Fix: replace them with `@example.com` / "Ada Example".

**Pass/fail:** WUI-HF-2 partial: mono 11 px tags and labels are acceptable, but the platform helper text is ~11 px mono prose and the breakage-page footnote is 11 px. WUI-HF-4 fail: dark muted text, light cyan/amber badges, white on #2680ff. WUI-HF-5 fail: dark secondary buttons, inputs and modal edges. WUI-HF-7 partial fail: the modal close "×" and the bare text row actions. WUI-HF-8 n/a: no icon-button groups in the sample. WUI-HF-9 not verifiable: no focus stories. Criterion 7 fail: ghost buttons and row actions read as text, the stepper is ambiguous, "installed" reads like a button. Criterion 8 fail in dark: modal edge and backdrop; the light modal surface is off-token. Window-controls safe area fail: the portal/admin shell titles, the members table header, the usage `h1` and the breakage back link collide. PORT-100 fail (mono headings). PORT-110/111 fail (hard-coded light palettes). PORT-5 fail (stand-in shell, platform pages without shell).

**Top 3 fixes:**

1. Tokens: dark `--text-muted` #475c85 → #8190b6. `--border-interactive` → #5a6f9c dark / #7f8a9c light, applied to every secondary button, input and select. In light, badge/status text uses -700 tones (sky-700 #0369a1, yellow-700 #a16207, green-700 #15803d), and light `--brand-primary` becomes #1d6ae5 so white button labels reach 4.5:1.
2. Typography: the platform stylesheet base font becomes `var(--font-sans)`, and `font-mono` is limited to identifiers, keys, amounts and CLI. Portal component headings ("Browser Profiles", "Credentials & Sessions", "Notification Channels") change from `font-mono` to sans 18 px/600.
3. Safe area and stories: add `--wc-safe-inset` (≈ 80 px left / 40 px top) to the portal/admin shell header and the platform page container. Fix the ~17 platform stories that render a gate card or the wrong state with a platform-enabled decorator, seeded org context and play functions. Route modals through `.popup-surface` with a tokenized backdrop.

**Cross-cutting notes:**

- Dark `--text-muted` below AA shows up on every table and helper line; it is the same token failure reported for the shell.
- `--border-interactive` near-invisible in dark makes every secondary/ghost button and input lose its affordance across surfaces.
- The light theme reuses the dark brand cyan (#67e8f9-ish) for badges and links, so expect illegible cyan chips wherever light badges appear.
- Modals do not use `.popup-surface` (own border, grey light fill, ad-hoc backdrop); check every dialog.
- Gated/platform-only stories render a gate placeholder unless a decorator enables the platform, so other groups' platform captures are likely empty too.
- Full-page stories without a shell (platform pages) put content at x=16, y=24, under the traffic lights. The safe area needs to live in a page container, not only in the app shell.

<details><summary>Captures reviewed (60)</summary>

| Story                                                                        | Width | Theme | SHA-256                                                            |
| ---------------------------------------------------------------------------- | ----- | ----- | ------------------------------------------------------------------ |
| `admin-fleetdashboard--healthy-fleet`                                        | 1600  | light | `08bdf528e26f3c56fd32714bbaeb7e9ed8a925b71217ae1b715f7b7c47013868` |
| `admin-fleetdashboard--single-host`                                          | 1600  | dark  | `d043034568f3b5455a83790e86a2e15873d5287d108a7771b781944f8097dd67` |
| `components-marketplace-departmentconnectors--catalog-error`                 | 1600  | light | `7c9fd73007d02d25a881ec254b38081175281b583f99b033174fd89b2330cf1b` |
| `components-marketplace-departmentconnectors--credential-status-unavailable` | 1600  | dark  | `36ea2b23603054482b55b48c9669af4ee335ae5a3a836d3c505e3e1d8d443994` |
| `components-marketplace-departmentconnectors--loaded`                        | 1600  | light | `02536d85270c6b4373b4d3f0f31b4cc00b1be8da6423cda3ed2035e3045e7766` |
| `components-marketplace-marketplaceframework--with-installed`                | 1600  | dark  | `a80388daf56a9b3ad13ccd62accc76c1cfefac0f627405280580235e69fab755` |
| `components-portal-browserprofilemanager--add-profile-form`                  | 1600  | light | `6eb630f34e4eeb998122b0fa09d9d2ddf93359c5fd14cfffbfaef17111050e08` |
| `components-portal-browserprofilemanager--empty`                             | 1600  | dark  | `3d4978c354833fcc6d1db4a6a3e06d3194cca1cbef47d7fb4b41fb57aa6cc984` |
| `components-portal-channelsettings--empty`                                   | 1600  | light | `bc3b440aac70024183e6cf9f4d448a861c2ebb9c3aa5b45b9a7948e73ebacbe0` |
| `components-portal-configurecredentialswizard--needs-setup`                  | 1600  | light | `03b75c971d54dc06805f5e113c6af2ac523641075b5b09346c3af5579c223829` |
| `components-portal-configurecredentialswizard--nothing-declared`             | 1600  | dark  | `9ab5c89f1e119169fd66edccfaa708c783bf9469cb36a79c98085b45081753d5` |
| `components-portal-credentialsmanager--needs-attention`                      | 1600  | dark  | `d87a84a7f90498a45ca1ea6542be78e75b4eb7ec690054bc23f6fa7e3a57ffdb` |
| `pages--admin-dashboard-page`                                                | 1600  | light | `13aeeefa8021d42442edc1462bd35c4ca5a7cbeccc311fda34199e616c1cc7c2` |
| `pages--portal-dashboard-page`                                               | 1600  | dark  | `47f173ea34636fd22a8c62f3e9d05fe4056adb995c4a07750bbad7de2ea6c1d4` |
| `pages-portal-api-keys--default`                                             | 1600  | dark  | `d5cc3922f76a882a646900faa33c7e98a151a13ad1af8e558f5f801ef9bd3d8d` |
| `platform-admin-breakagegroupdetailpage--resolved`                           | 1600  | dark  | `2541e9dd6dd9f407fac5b113780695fdb4e92f5c4053c4c379e0e597d1a3892a` |
| `platform-admin-customerdetailpage--default`                                 | 1600  | light | `48baf342048d3ae9fd923c083546344aed71350fab9e807e22a34f6a82c9b19a` |
| `platform-admin-customerdetailpage--many-members`                            | 1600  | dark  | `fe8e54754d34590ee873390e3334b0ef5a00a5008875185fb17f5c57cf126fa7` |
| `platform-admin-customerspage--filtered-by-enterprise-plan`                  | 1600  | dark  | `19b0d5609757082ea153540e8c15810f935bf6c13801017f4329efdbfdc1e73c` |
| `platform-admin-customerspage--filtered-by-team-plan`                        | 1600  | light | `7b96da90fec865d3fe05b8176a39d064e8b23c3dc010693cced5878367c5e90b` |
| `platform-admin-customerspage--sorted-by-mrr`                                | 1600  | light | `7b96da90fec865d3fe05b8176a39d064e8b23c3dc010693cced5878367c5e90b` |
| `platform-admin-executorfleetpage--filtered-by-running`                      | 1600  | dark  | `5a9a48d19f59d59f612cfdd2a206b18f58f0a5173e96dec6e237e0577d90732d` |
| `platform-admin-executorfleetpage--filtered-by-small`                        | 1600  | light | `cfc0fc788019e514f8dc283b61ac251ece538ff7c0b6de5495bc47928ff4e01a` |
| `platform-admin-revenuepage--high-growth`                                    | 1600  | dark  | `819afe124e9141eac7d58f2edaca997f1eb33d8fa01fe64a611b5094a2eb1e3e` |
| `platform-admin-revenuepage--mixed-revenue`                                  | 1600  | light | `5afe4d4e986b7115cf397ab0531513d8fc14500b6147e94b1e4f24524f7f5e1f` |
| `platform-auth-inviteacceptpage--accepting`                                  | 1600  | dark  | `b388389b81a7f12bedbaf97e6e34c343d30ec4a79709adb44e996353e18c7e7e` |
| `platform-auth-loginpage--default`                                           | 1600  | light | `821d63775b5eaf87d852807d934b8b74524b66745b4a459ce6530163f06d8ebd` |
| `platform-auth-loginpage--with-email-only`                                   | 1600  | dark  | `5f5ae23bd44b65d96e8f9aa19cc854e0e77794b9c0ab7a76287dce1df8a365fc` |
| `platform-auth-resetpasswordpage--confirm-with-error`                        | 1600  | dark  | `3c59fde7c2148e1bbc8dd12b0b0bfb88a35e0da9c14b910a7535024b20152d82` |
| `platform-auth-resetpasswordpage--request-with-error`                        | 1600  | light | `c1c01a3a271aefe079050fa827c36c9cb1d87fc9891051a218164c0d014048f7` |
| `platform-auth-signuppage--password-strength-fair`                           | 1600  | dark  | `9bc844cad15ffa8ab0926cde47274b952bf1fa96ef50e712080a7f713585c538` |
| `platform-auth-signuppage--success-state`                                    | 1600  | light | `b53a77649b73340e87c93e33b46f107c0a88f8a313384a7e07b8a75c17e04566` |
| `platform-auth-signuppage--with-server-error`                                | 1600  | light | `c60972c434bedde7f338a7e7c5a55cee861ef27895c435fb69f614911a18a622` |
| `platform-auth-verifyemailpage--error`                                       | 1600  | dark  | `599f8479ecd5f8b140e849acd874f08075c64d63eb85dde981b78e06d10bff5e` |
| `platform-onboarding-onboardingwizard--step-1-with-validation`               | 1600  | light | `d18bb7cbd54d39795fc43369087ba77d3969d80d84a375011ecf4bfd66dcd9b0` |
| `platform-onboarding-onboardingwizard--step-3-empty`                         | 1600  | light | `9925b5e9b4e4d9fb7c0bc6f47c0c1e3782ae2e57955e5009fe01ccaf68369832` |
| `platform-onboarding-onboardingwizard--step-3-invite-team`                   | 1600  | dark  | `a875279469dbed27f083ec0c54cb1b35acc221b99545f36b1e7d21ddf5cf95de` |
| `platform-platformonly--platform-enabled`                                    | 1600  | light | `003c8952c68e3b9c15bb28c9b7e17547fb7330a7324b1da0739aeb73b04ac07f` |
| `platform-portal-billingpage--cost-summary-seats-only`                       | 1600  | dark  | `da9a7e30c38d8979ecfbacef4ea2f2a9b77543ab7ef0cf7ed5688a784df2d1cd` |
| `platform-portal-billingpage--invoice-table-uncollectible`                   | 1600  | light | `3d3d17a5143c7afc396ce4426bb586ca6cdb01224abd15890fec32b8d93c9e04` |
| `platform-portal-billingpage--no-invoices`                                   | 1600  | dark  | `904aaddfa2125ebc64b08bc060f2cb545acb3204b9483188da2a10d7bcc9480b` |
| `platform-portal-executorspage--provision-modal-open`                        | 1600  | dark  | `c7e4fef4ac07b106fc85869ebae2168daf8296d69664dc9ac599727bdcab2aa5` |
| `platform-portal-executorspage--table-active`                                | 1600  | light | `441a259ad85d02da89ff95a1ce247531d5e08bea9fb6eeee12ca64b6675ee4a0` |
| `platform-portal-marketplacepage--load-error`                                | 1600  | dark  | `813aa211bad288256e9e2030a2e4b63dd53d81757c2547db37676fadaa24a6f7` |
| `platform-portal-marketplacepage--nothing-entitled`                          | 1600  | light | `112dc6069b9c30c36cacee1cf4cf55c050485dea5cb7b9fbc4bdba96eacc552e` |
| `platform-portal-settingspage--delete-modal-ready`                           | 1600  | dark  | `56c1225fe59f33d85b8335ad0a7eb44881cbc943028f8ea7facea688f95e4d7c` |
| `platform-portal-settingspage--save-success`                                 | 1600  | light | `bb9f5b4143acfc36a82aa56a53cd90497a3ec2fecac6ffe869c2913e67e11060` |
| `platform-portal-subscriptionpage--add-card-modal-with-error`                | 1600  | light | `65817159c4f5e2f8350ef326044085bb19b31ef1362308d9a6746e0b657b0547` |
| `platform-portal-subscriptionpage--enterprise-plan`                          | 1600  | light | `6782e5771504c5950bc419ec3fbd70159c0e6ffcbf23776859b5db77360752c5` |
| `platform-portal-subscriptionpage--plan-comparison-from-free`                | 1600  | dark  | `bea321e628715000ad96b44a3ac248dcb22d78bf39a091547892c9d6c52f44b7` |
| `platform-portal-team-memberstable--invite-modal-with-error`                 | 1600  | dark  | `ad7b265baba73e7ed70356dd6487d3c425c3ef3690ea45d85fcf8fd15c84ddcf` |
| `platform-portal-team-memberstable--members-table-empty`                     | 1600  | light | `d13380025d7a4d9ac4fc36ec772171410600097971a7730e39603cd0833acc33` |
| `platform-portal-teammanagementpage--empty`                                  | 1600  | dark  | `8dfb76c665d5405b55d5d1f884a199bc7677b604fe06b439abb47d2e2f271cc1` |
| `platform-portal-usagepage--default`                                         | 1600  | light | `0cf7c0741ba09c17668583bd48ba38b48b772c2567497aa736029292f070fa22` |
| `platform-portal-usagepage--empty-chart`                                     | 1600  | light | `59feb1a821bac908f93c207ab02dfdb83adb004b97a5c5cf30217adc0aa24ee7` |
| `platform-portal-usagepage--seat-line-chart`                                 | 1600  | dark  | `ea2779fcdad5085d070b3c900c1d79ee641deb4f2f1bdb7707653ee78d1eb878` |
| `platform-settings-orgconfigeditorpage--conflict`                            | 1600  | dark  | `c0ecb923db1c587f810540fa2155800f510c303c7630c1710cb2219f031eeb8c` |
| `platform-settings-orgsettingspage--deletion-completed`                      | 1600  | light | `8857d18e76340c7a2f7aa8000c3ea0e654979fe981fdc219b4ad38fffb5d2899` |
| `platform-upgradecta--billing`                                               | 1600  | dark  | `5eb00d7b44ffd844763f9c98bcc36560b48138d995d1135ffc4dbfae6bb1bf06` |
| `platform-upgradecta--managed-executors`                                     | 1600  | light | `b2a5549d9c63b10809f1d05791a7b4d6002a653038e6a72dfff90b8ee6687a78` |

</details>

## `cross-screen`

Briefs: (WebUI-Design-Brief.md only).

**Group rating:** 4/10

### cross-screen (all surfaces, 1600 px, dark + light)

**Rating:** 4/10. The shell surfaces (home, task details, workspace index) are consistent with each other. The standalone pages (dashboard, settings, portal, auth, arena, leaderboard) each use their own chrome, their own button and type scales and their own fonts. The light theme has several places where text or a selected state disappears.

Capture artifacts (not counted against the UI): light-theme component stories (arena, leaderboard, InstructionsCard) render on a dark Storybook canvas, and Manrope does not load, so the UI sans is a fallback face.

**Findings** (most severe first; severity = blocker | major | minor):

1. [blocker] Light-theme diff body: the added-lines block keeps the dark green fill (#1f3a2a-ish) and the light syntax palette, so most tokens (strings, punctuation, braces, comments) are invisible. Only `fn`/identifiers survive (WUI-HF-4, criterion 12). The "1 file changed +31 -0" summary bar is also solid black in light. Stories: `pages-taskdetails--recorded-claude-code-gui` 1600 light (`baseline/cross-screen/pages-taskdetails--recorded-claude-code-gui-1600-light-wc-macos.png`). Level: shared component (diff viewer / file summary bar). Fix: give the light theme its own diff tokens (`--diff-add-bg: #e6ffec`, `--diff-add-gutter: #ccffd8`) and switch the highlighter theme to a light palette under `[data-theme=light]`. The summary bar should use `--surface-card`, not a hard-coded dark fill.
2. [blocker] Light share popover: the selected segments ("Share the session", "View only") render white text on a pale cyan fill (≈1.3:1), so the labels vanish and the selected option can't be read (WUI-HF-4, HF-10, criterion 7). Stories: `pages-taskdetails--share-menu-open` 1600 light (`baseline/cross-screen/pages-taskdetails--share-menu-open-1600-light-wc-macos.png`). Level: shared component (segmented control). Fix: selected = `--brand-primary` fill with `--text-inverse`, or a `--brand-light` fill with `--brand-primary` text. Never `text-white` on `brand-light`.
3. [blocker] Portal: the traffic lights sit on top of the "Portal" wordmark in both themes (window-controls safe area / WUI-SH-9 is not applied to the portal layout). Stories: `pages-portal-api-keys--default` 1600 dark/light (`baseline/cross-screen/pages-portal-api-keys--default-1600-dark-wc-macos.png`, `...-light-wc-macos.png`). Level: local (portal layout). Fix: apply the shell's safe-area inset (e.g. `padding-left: var(--wc-safe-left, 80px)` on the logo row), or move the logo below a 52 px title-bar row as Settings does.
4. [major] Light theme: cyan brand-on-white text and tags fail contrast in many places. The task title in the top bar is cyan #22d3ee-ish on white (≈1.8:1). The "PROPOSED" tag is cyan on pale cyan. The "Question" tag is yellow on pale yellow. The InstructionsCard "52%" is cyan. Portal chips "Expired"/"Active" are low-contrast colour on a tinted pill. Light dashboard "Paused" and "Failed" chip text is pale on pale (WUI-HF-4). Stories: `shell-top-bar--task-page`, `pages-taskdetails--default`, `pages-taskdetails--review-areqs`, `pages-home--conversation`, `pages-portal-api-keys--default`, `pages-dashboard--default`, all 1600 light. Level: token. Fix: in light, map these to darker tones: `--brand-primary` text #1d6fe0 (already used for tabs), status text tokens at the 700 step (`--status-warning-text: #a16207`, `--status-success-text: #15803d`, `--status-error-text: #b91c1c`). Keep the 600 step only for fills.
5. [major] Light dashboard: the cards have no border or shadow. The Stop/Cancel buttons render at ≈1.5:1, as if disabled, and the "claude-code (x1)" metadata inside the Paused card is invisible. Dark shows full cards and button outlines, so the two themes disagree about what is a card (criterion 7, 12). The launch box also loses its outline in light. Stories: `pages-dashboard--default` 1600 light vs dark (`baseline/cross-screen/pages-dashboard--default-1600-light-wc-macos.png`). Level: shared component (task card / secondary button). Fix: card `border: 1px solid var(--border-default)` in both themes. Secondary button: `border-[--border-interactive]` (#7f8a9c light) with `--text-secondary`.
6. [major] Primary buttons differ on every surface. Cyan solid with dark text (Apply, Approve on auth, Create Key, Copy link). Muted teal with dark text (Battle!). Outlined cyan (Approve in the changes sidebar). Green-tinted outline (Go on dashboard/InstructionsCard). Grey ghost (Go in the home composer). In light, Create Key puts dark text on blue (≈4:1) and Battle! is washed out. Stories: `pages-home--advanced-launch-open`, `pages-auth-deviceverification--default`, `pages-portal-api-keys--default`, `pages-arena--battle-complete`, `task-details-instructionscard--full-featured-session`, `pages-home--conversation`, all 1600 both themes. Level: shared component (Button). Fix: one `.btn-primary` (fill `--brand-primary`, text `--text-inverse` white in light / near-black in dark, 32 px tall, radius 6) and one `.btn-secondary` (transparent, 1 px `--border-interactive`). Go/Send uses `.btn-primary` everywhere.
7. [major] Top-bar and status-bar chrome isn't the same component everywhere. Dashboard, auth, portal, arena and leaderboard have no top bar, so the traffic lights float in an empty 50 px band on dashboard and auth. Settings has its own "AH Agent Harbor" header and a different status bar: 9–10 px mono "Ctrl+N New task" in place of the 12 px shell status bar (WUI-HF-2). Stories: `pages-settings--default` 1600 dark/light, `pages-dashboard--default`, `pages-auth-deviceverification--default`, `pages-portal-api-keys--default`. Level: shared component (TopBar/StatusBar). Fix: render the shell TopBar (or at least its 52 px title row with a page title) on every full page. Replace the settings footer with the shared StatusBar at 12 px.
8. [major] Fonts and type sizes for the same role differ across surfaces (criterion 2, WUI-HF-2/3). Feed prose is ≈15–16 px in task details but ≈13–14 px in the home conversation. Dashboard card metadata and Stop/Cancel are ≈10–11 px sans. The dashboard filter chips and launch toolbar ("Repository", "Branch", "All repos", "ARENA") use mono for ordinary labels. Auth uses mono for the brand title, labels and buttons ("Deny", "Approve"). The InstructionsCard prompt is mono, while the home composer placeholder is mono and task-details prose is sans. Stories: `pages-taskdetails--default`, `pages-home--conversation`, `pages-dashboard--default`, `pages-auth-deviceverification--default`, `task-details-instructionscard--full-featured-session`. Level: token + shared component. Fix: set `--text-prose: 14px/1.5` for every feed/body surface. Use sans for button labels, filters and page titles. Keep mono for identifiers and code only.
9. [major] Feedback custom form: the embedded form card is unthemed. In dark it is a white card with black text inside a dark popup. In light the popup is dark navy, an inverse surface, inside a light page, and the comment field is a raw native input with a 1 px black border and "Send the policy" is a browser-default-looking button. Both themes clip the form at the popup bottom ("Legacy" cut off in dark) (criterion 8, 12). Stories: `pages-taskdetails--feedback-custom-form` 1600 dark/light (`baseline/cross-screen/pages-taskdetails--feedback-custom-form-1600-dark-wc-macos.png`, `...-light-wc-macos.png`). Level: local (feedback form host). Fix: the popup uses `.popup-surface` in both themes. Inject the app's tokens/stylesheet into the form iframe (or style it with `color-scheme` + `--surface-card`). Size the iframe to its content up to 70 vh, then scroll.
10. [minor] Selected and active states use three different patterns. Sidebar rows get a brand tint plus a 1 px brand border. Portal nav gets a brand tint with no border. Tabs get a 2 px brand underline (fine). Arena/Leaderboard tabs match the shell tabs, but the "Issues | requirements" segmented control in the workspace index uses a faint grey fill that barely differs from rest in dark (WUI-HF-10). Stories: `pages-workspace-index--areqs-grid-accordion` 1600 dark, `pages-portal-api-keys--default`, `components-workspacesidebar--in-page`. Level: shared component. Fix: segmented control selected = `--surface-elevated` fill + `--text-heading` + 1 px `--border-interactive`, the same as the share popover's segments.
11. [minor] Input and filter-box boundaries are inconsistent. In dark, the sidebar filter boxes and the top-bar search have a fill but no visible outline (<1.5:1). In light, they have a 1 px outline. The workspace index query box is outlined in both themes. The light InstructionsCard text area has neither fill nor border, so it reads as plain text (criterion 7, WUI-HF-5). Stories: `pages-home--conversation` dark, `task-details-instructionscard--full-featured-session` light. Level: token (`--border-interactive`). Fix: dark `--border-interactive: #5a6f9c`, light `#7f8a9c`, applied to every `surface-input` element.
12. [minor] Dark muted text is below AA across surfaces: the portal table's description/date columns (≈3:1), the leaderboard footer, the "The page's centre column" placeholder, dashboard timestamps (blue-grey on navy), and the status-bar "warm · 4 min left" (sans 11 px among 12 px mono labels) (WUI-HF-4, HF-2). Stories: `pages-portal-api-keys--default`, `pages-leaderboard--coding-leaderboard`, `shell-top-bar--status-bar-row`, all dark. Level: token. Fix: dark `--text-muted: #8190b6`. Put status-bar extras in the same 12 px role as the other labels.
13. [minor] Arena: Model B prose shows raw markdown (`**TCP**`, `**When to use UDP:**`). It's dev-quality polish (criterion 6). Story: `pages-arena--battle-complete` both themes. Level: local. Fix: render the answers through the shared markdown renderer.
14. [minor] Top bar: the light theme has a vertical divider before the share/code icons and around the search box, but dark has none. In dark, the "Settle" button has no border, while light has one (criterion 12, WUI-HF-8). Stories: `shell-top-bar--task-page`, `pages-home--conversation` 1600 dark vs light. Level: shared component (TopBar). Fix: use the same `--border-subtle` divider in both themes, and give "Settle" the `.btn-secondary` border in dark too.

**Pass/fail:** WUI-HF-2 fail (settings footer ≈9–10 px, dashboard metadata 10–11 px, the prose role has two sizes). WUI-HF-4 fail (light cyan/yellow tags and title, the light diff, dark muted). WUI-HF-5 fail (dark inputs, light dashboard buttons and cards, light InstructionsCard). WUI-HF-7 pass at a glance (shell controls ≥ 24 px; dashboard Stop/Cancel ≈22 px tall is borderline). WUI-HF-8 partial (top-bar icon set consistent, but divider and Settle-border differ by theme). WUI-HF-9 not assessable from stills; the share trigger shows a ring, ok. Criterion 7 fail (light dashboard, light share segments, input outlines). Criterion 8 fail (feedback form popup unthemed/inverted and clipped; the share and Advanced Launch popups are fine). Window-controls safe area: fail on portal (collision), pass on shell pages; dashboard and auth show an unexplained empty band.

**Top 3 fixes:**

1. Fix the light theme's tokens. Use 700-step text tones for status and brand text on white (`--brand-primary` text #1d6fe0, warning #a16207, and similar). Add light diff tokens and a light syntax theme. Ban `text-white` on `brand-light` fills in the segmented control.
2. Add one `.btn-primary` / `.btn-secondary` pair and one input boundary (`--border-interactive` #5a6f9c dark / #7f8a9c light), and use them on dashboard cards, auth, portal, arena, composer Go, share popover and Advanced Launch.
3. Put the shared TopBar (with the safe-area inset) and the shared 12 px StatusBar on every full page (dashboard, settings, portal, auth). Set one prose size (14 px sans) and stop using mono for ordinary labels and buttons (dashboard filters, auth).

**Cross-cutting notes:**

- Light status/brand text tokens are reused as text on white everywhere. One token change fixes about 10 surfaces.
- The light-theme override is missing for several dark-hard-coded fills (diff add bg, file-summary bar, feedback popup), so `bg-[#…]` or Tailwind palette fills likely bypass tokens.
- `--border-interactive` is too faint in dark, which affects every filter box, the search box and the composer.
- The secondary button style in the light dashboard looks like an `opacity`-disabled variant. Check other `Stop/Cancel` call sites.
- The standalone pages (portal, settings, auth, arena, leaderboard) use a separate layout family that doesn't share chrome, fonts or the safe-area inset.

<details><summary>Captures reviewed (36)</summary>

| Story                                                  | Width | Theme | SHA-256                                                            |
| ------------------------------------------------------ | ----- | ----- | ------------------------------------------------------------------ |
| `components-workspacesidebar--in-page`                 | 1600  | dark  | `fa774508e5e7409d4647a9607809e329af4993aceab2c5b88c6ff68e99ce74af` |
| `components-workspacesidebar--in-page`                 | 1600  | light | `1f7f7cc4d3c500f6522494bb492d9f57ded5b26c93a5c9e562fc4695e9ec342e` |
| `pages-arena--battle-complete`                         | 1600  | dark  | `0c818e825de3dc64f5671496cf4e61b85b06339849be28059e1950bc212d25fa` |
| `pages-arena--battle-complete`                         | 1600  | light | `9058b59f83354b667061975689335b8d9e3d45beb6f7273411a3563b5965159f` |
| `pages-auth-deviceverification--default`               | 1600  | dark  | `1f618226c1ad055cb324a67d8587a2616ace1a1513a9d29a3268c091cd3dffd2` |
| `pages-auth-deviceverification--default`               | 1600  | light | `d9b76340630e8e53723adbaa7956480c690bf8ed501d10ba8b8737b1d80dd455` |
| `pages-dashboard--default`                             | 1600  | dark  | `9965323b4c70656c0289c0d8cfd8bdbfc5fcaf5fe720b984f00ae13f15c521d1` |
| `pages-dashboard--default`                             | 1600  | light | `573320428a5f67068f33774d708042fcc918607b7938c332067fca66e05ea5b9` |
| `pages-home--advanced-launch-open`                     | 1600  | dark  | `bce8055316ac05831482ad769b6dfc567527d2e754dbcecc1d8ea00ed6006d51` |
| `pages-home--advanced-launch-open`                     | 1600  | light | `d81026a69f9f9a8dcd872e3f39d499d9f2f1c1592645654b16a690fb431ea79b` |
| `pages-home--conversation`                             | 1600  | dark  | `37de895c2f6d5b8380a3413ad079dd0a052757bfe0ad06cb00ba705665b6ac87` |
| `pages-home--conversation`                             | 1600  | light | `79431e1039d7269cc3f763dfe29542e2b3845a9802018dfe60a9253da535df35` |
| `pages-leaderboard--coding-leaderboard`                | 1600  | dark  | `58955a76fd306a22940a5f5e626a6ee0633e506d2c024e5755dd1354100299b4` |
| `pages-leaderboard--coding-leaderboard`                | 1600  | light | `2a56ef08ba7fa3391bba899a214469d6119a4ebf1bac5d58621e46402530c523` |
| `pages-portal-api-keys--default`                       | 1600  | dark  | `d5cc3922f76a882a646900faa33c7e98a151a13ad1af8e558f5f801ef9bd3d8d` |
| `pages-portal-api-keys--default`                       | 1600  | light | `9b450ca8b8774934fbbc69edb1b4a353e52a414be28fb6ec1e1b9cdf780fabbc` |
| `pages-settings--default`                              | 1600  | dark  | `4bdc076dd2102215e47368e3a6fe1e04d8cea7a312733bb4441ff2859ffeeee9` |
| `pages-settings--default`                              | 1600  | light | `6aab4b6427210c4c649cce44cc4c099025a831f814a496249a069d493427b0d6` |
| `pages-taskdetails--default`                           | 1600  | dark  | `b433cc3c614d3daeda141fb002747539daa00524a99addf3d160b7e1f02a2624` |
| `pages-taskdetails--default`                           | 1600  | light | `a5662f5b83ef8b54f63442a0d7d847cdbca60b5720af5d230019e77b3e8baa35` |
| `pages-taskdetails--feedback-custom-form`              | 1600  | dark  | `aad99c2ecd3a022574c440a6bab3c6e4f41813f51388a42c1c0f68cd44a96770` |
| `pages-taskdetails--feedback-custom-form`              | 1600  | light | `8da10a8e9ee9380dd00cbb678b57dfc0437e8ae5425c0d8eeee4607de8a35a3d` |
| `pages-taskdetails--recorded-claude-code-gui`          | 1600  | dark  | `fe2eb251a170295e0002a28b65c888329b245a5f6a9d8775dade3fcc7ba42c9a` |
| `pages-taskdetails--recorded-claude-code-gui`          | 1600  | light | `0e9459de066b22bc1a033c9678fbdc13d903ab965f5bd377f6d1269e2a139262` |
| `pages-taskdetails--review-areqs`                      | 1600  | dark  | `e3dd280c9a659d981397ae9eda2ce0f23fa694eef9cdf84db8b3b5d21968b6be` |
| `pages-taskdetails--review-areqs`                      | 1600  | light | `7c963843da5028ae331057dbde64794c689c256ed3ba6e58b6395877c0f085f7` |
| `pages-taskdetails--share-menu-open`                   | 1600  | dark  | `7ac929a74ae41cc40dba5a00c0c1df389dfc2cf60545689a3a9e208dac715498` |
| `pages-taskdetails--share-menu-open`                   | 1600  | light | `6ab87f7333a45f53930f4e97b8046fa80652ae72c0489f66e91afdb381e2f3f9` |
| `pages-workspace-index--areqs-grid-accordion`          | 1600  | dark  | `38556ab144b6095764067806f2842241363e493504c3ad54d21f7ef8f965c306` |
| `pages-workspace-index--areqs-grid-accordion`          | 1600  | light | `e6e846656a7a98cb6bc53456ae775f872e1aae31e7100b68f6acc21e754f734f` |
| `shell-top-bar--status-bar-row`                        | 1600  | dark  | `7a7712f96cf8e90616565d562da75bb40010472b5a8dbacfadc5a5155171baaf` |
| `shell-top-bar--status-bar-row`                        | 1600  | light | `e5d7e6cb7227f7efa33be1be8d4c47c22134e1861dc1bb54f3f1c3ae54b8f029` |
| `shell-top-bar--task-page`                             | 1600  | dark  | `c784ef74b571a9c988b817799b4be6792ae7d4f5c995b0a9a5a89dc6c9db7c0f` |
| `shell-top-bar--task-page`                             | 1600  | light | `f60f7eeafb87555a82ec3bfe0b99f4c05f8a597d3eaa79a9fce0c138b81c2229` |
| `task-details-instructionscard--full-featured-session` | 1600  | dark  | `70e444cc1f8f776c3a1e4c3e53870ac3750ca15ce53d89528004e2daf7e4dce1` |
| `task-details-instructionscard--full-featured-session` | 1600  | light | `94b53644dbb099dcb3f1e24a0cf25acfd5622c4074c72a8be254e13caac24070` |

</details>
