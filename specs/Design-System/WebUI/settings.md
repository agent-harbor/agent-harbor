<!-- cspell:words channelsettings executorsummary extrasdefaulteditors scroller voicepanel configuraton -->

# Settings, account limits and the shared secondary-page controls (SET)

Prefix `SET`. Review group: `secondary-pages` (plus `components`,
`states-settings`, `states-account-limits`, `themes`, `popups` for the
executor-summary popup). Inherits
[WebUI-Design-Brief.md](../WebUI-Design-Brief.md) (style target, shell,
human-factors rules, evaluation criteria, how to report),
[Design-System.md](../Design-System.md) and the two themes.

This brief has two jobs:

1. It judges the **Settings page** (`/settings`: `pages/settings/SettingsPageView.tsx`
   over `createSettingsPageVM`, eight tabs; its stories run over the stand-in
   services of `stand-ins/settings.ts`), the **account-limits dashboard** (`/portal/account-limits`),
   and the settings-like components (Extensions default editors, notification
   channel settings, the executor summary).
2. It owns the **shared secondary-page controls**: the page frame, inputs,
   selects, toggles, checkboxes, segmented controls, buttons, validation and
   save states, tables, tabs, banners and empty states (§2.1–§2.3, `SET-1` to
   `SET-49`). [auth.md](auth.md), [arena-leaderboard.md](arena-leaderboard.md)
   and [portal-and-admin.md](portal-and-admin.md) cite these ids, so a finding
   about a control is fixed once, here, at the token or component level.

## 1. Purpose and top workflows

Users: the single operator of a local hub (power user, keyboard-first) and,
on a hosted deployment, a team member configuring personal preferences.
Settings is visited rarely, but it must read as the same product as the task
page: same tokens, same control affordances, no prototype look.

Top workflows the surfaces must make fast:

1. **Change a preference and know it stuck**: pick a theme, default IDE,
   default agent, sandbox mode; see an unmistakable saved state (or an
   explicit Save) within 1 s.
2. **Look up a shortcut**: open Keyboard Shortcuts, scan a two-column table,
   read the key caps.
3. **Turn agents and Extensions on or off**: scan a list of rows, flip a switch,
   add or remove an Extension by name, see installed/clamped/disabled badges.
4. **Diagnose telemetry and publish a badge**: read exporter health, run a
   test export, configure and save the public badge, copy the embed snippet.
5. **Check account limits at a glance**: which agent accounts are usable now,
   how close each is to its 5-hour and weekly limit, when they reset, whether
   a credential is about to expire; refresh one or all.
6. **Check the executor fleet** from the top bar's executor summary popup.

## 2. Elements and states

### 2.1 The secondary-page frame (shared by every secondary brief)

- **SET-1 Shell.** `/settings`, `/arena`, `/leaderboard` and `/marketplace`
  render under the app's global `Navbar` (`routes/(app).tsx`; the task, home
  and conversation pages have their own top bar). `/portal/*` and `/admin/*`
  render in the same frame (`AppShell`), with their sections as a tab row
  ([portal-and-admin.md PORT-1–PORT-6](portal-and-admin.md#21-portal-and-admin-shell);
  the operator, 2026-11-24). A story that renders a page must render the real
  shell component or a faithful one; the current `Pages/Settings` stories use
  an inline stand-in header ("AH" tile + "Agent Harbor") and a 9 px footer
  that the app does not have: the review fails the capture, not the page,
  until the stand-in is replaced.
- **SET-2 Page header.** One `h1`/`h2` page title (20–24 px, 600–700,
  `--text-heading`), an optional one-line description (14 px,
  `--text-secondary`, ≤ 75 ch), 4–8 px between them, 24 px to the first
  section. The same title size on every secondary page (Settings tab panels
  use 18 px `h2` today while Account limits uses 24 px `h1`: pick one per
  level and use it everywhere).
- **SET-3 Content width.** Form content is left-aligned in a column of
  640–720 px (`max-w-2xl`); data pages (tables, dashboards) use the full
  content width minus 24 px gutters. At 1920 px no form row stretches wider
  than 720 px, and no table cell's prose exceeds 75 ch. The rule holds for
  the whole secondary family (Arena, Portal, Admin, Org; PORT-5): content
  starts at the 24 px gutter, never centred.
- **SET-4 Section rhythm.** Sections 24 px apart, a section heading 14–16 px
  600 with 8–12 px to its content; rows inside a section 8–12 px apart. No
  section is a card inside a card inside a card: at most one bordered
  container level per section.
- **SET-5a Grouped list.** A tab's setting rows are one grouped list: one
  card (the structural hairline card surface) with hairline dividers between
  rows, not a card per row, so each row's select or input is the only strong
  edge in it (Design-System.md, "Borders").
- **SET-5 Setting row.** Label (14 px, 500, `--text-heading`) and description
  (12–13 px, `--text-secondary`, never `--text-muted`) on the left, the
  control right-aligned and vertically centred; row min-height 56 px; label
  column wraps rather than truncates; the control column never shrinks below
  its content. The label is the control's accessible name (`<label for>` or
  `aria-labelledby`); today the `SettingRow` label is a `<p>` that names
  nothing.
- **SET-6 Empty state.** Centred in its container, 32–48 px vertical padding:
  an optional 32–40 px line icon at ≥ 3:1, a one-line title (14 px, 500,
  `--text-primary`), one line saying what to do next (13 px,
  `--text-secondary`), and the primary action when one exists. Never text
  dimmed with `opacity-30/60` on top of `--text-muted` (ChannelSettings does
  this today: the hint is under 2:1).
- **SET-7 Loading.** Skeleton rows of the final layout's height (no layout
  shift > 8 px when data arrives) or one inline "Loading …" line in
  `--text-secondary`; a spinner only for actions. Skeleton pulse stops with
  motion off (Design-System.md § Motion).
- **SET-8 Banners.** Error, warning, info and success banners share one
  shape: 8 px radius, 1 px border in the tone at ≥ 3:1 against the page,
  tinted background (tone at 8–12 %), a 16 px tone icon (triangle for error/
  warning, circle-i for info, check for success), text in `--text-primary`
  with the tone in the icon and border (not light-tinted text on tinted
  background), `role="alert"` for errors and `role="status"` for the rest. The
  sign-in parts (`SignInMessage`) already follow this; every secondary page
  uses the same component or classes.

### 2.2 Form controls (shared)

- **SET-10 Height and radius.** Text inputs, selects, number inputs and
  secondary buttons share one height per density: 36 px default (forms), 32
  px compact (toolbars, table rows), 40 px on the auth pages (WSIGN-AREQ2).
  One radius for all of them (8 px, `rounded-lg`); buttons and inputs in the
  same row share height and radius exactly (±0 px).
- **SET-11 Input surface and boundary.** Inputs sit on `--surface-input`
  (dark `#0e1628`, light `#f8fafc`), not `--surface-hover`. Their border is
  ≥ 3:1 against the surface around them (WCAG 1.4.11): today's dark
  `--border-default` `#151c2c` is 1.2:1 on the page and the input background
  `#1a2542` is 1.15:1 against the `#111a2e` row, so the inputs are nearly
  invisible; light `#e2e8f0` is 1.2:1 on white. Target: dark border around
  `#56698f` (3.2:1 on `#111a2e`), light around `#8a94a6` (3:1 on white), via
  one `--border-input` token.
- **SET-12 Label.** Every control has a visible label (above for stacked
  forms, left for setting rows), 13–14 px, 500. Placeholder text is an
  example, never the label (the Extensions "Extension name to add" input relies on placeholder + `aria-label`
  only).
  Placeholder colour ≥ 4.5:1 is not required, but ≥ 3:1 is, and it must look
  different from a value.
- **SET-13 Helper and error text.** Helper text 12 px `--text-secondary`
  directly under the control (4 px). A validation error replaces the helper:
  12 px, `--status-error` at ≥ 4.5:1 on its background, with a 14 px error
  icon, linked by `aria-describedby`, and the control's border turns
  `--status-error` (≥ 3:1). Never 10 px error text.
- **SET-14 Focus.** Every control shows a 2 px focus ring at ≥ 3:1 against
  both the control and the page (`--border-active` dark is 50 % cyan: verify
  ≥ 3:1 on `#111a2e`, else use solid `--brand-primary`), offset 1–2 px, on
  `:focus-visible` only. No control removes the outline without a ring
  (`focus:outline-none` with `focus:ring-1 ring-brand/30` is a 1 px, ~1.5:1
  ring today on every Settings select: fails).
- **SET-15 Select.** The one shared chevron (two strokes in
  `--text-secondary`, a theme token, ≥ 4.5:1 in every theme; app.css)
  inside the right padding, value text 14 px `--text-primary`, min-width fits the longest
  option; the native option list follows the theme (`color-scheme`). Selects
  that open a custom listbox use the shared popup surface
  ([WUI-AREQ2](../../WebUI-PRD.md#wui-areq2-popups-stand-out-from-the-page)).
- **SET-16 Number input.** Right-aligned or centred tabular digits, width for
  the max value plus steppers, `min`/`max` enforced with an error (SET-13),
  not silently clamped.
- **SET-17 Switch.** A real `<button role="switch" aria-checked>` (the Active
  Agents toggles are `<div>`s: not focusable, not announced: fails). Track
  36×20 px, knob 16 px; hit target ≥ 24×24 px (padding or the whole row).
  Off: track boundary ≥ 3:1 against its background (today off is
  `--surface-hover` on `--surface-overlay`, 1.15:1: invisible); on:
  `--brand-primary` fill with a knob ≥ 3:1 against it. The state is also said
  in words or by position plus an accessible name ("Enable Codex"). One
  switch component everywhere (Settings, ChannelSettings, Badge panel).
- **SET-18 Checkbox.** 16 px box, boundary ≥ 3:1, checked fill
  `--brand-primary` with a `--text-inverse` check ≥ 4.5:1; label clickable;
  24 px row target. The sign-in `KeepSignedInCheckbox` is the reference.
- **SET-19 Segmented control / radio pills.** `role="radiogroup"` with
  `role="radio"` items; arrow keys move the selection; the selected segment
  is filled `--brand-primary` with `--text-inverse` (≥ 4.5:1) or outlined with
  a ≥ 3:1 border plus weight 600; unselected text `--text-secondary`; item
  height = SET-10 compact height; item min target 24×24 px.
- **SET-20 Buttons.** Four kinds, each one look everywhere:
  - primary: `--brand-primary` fill, label `--text-inverse` at ≥ 4.5:1 in
    both themes (dark: `#05070d` on `#8ff5ff` 16:1 passes; light: white on
    `#2881ff` is 3.7:1 and fails, so the light brand fill darkens to ≥ 4.5:1,
    for example `#2563eb` 5.2:1, or the label goes black). Never
    `text-white` on the dark cyan (1.26:1);
  - secondary: transparent or `--surface-input`, 1 px boundary ≥ 3:1,
    `--text-primary` label;
  - danger: `--status-error` fill with a label ≥ 4.5:1, or a secondary button
    whose label and border are `--status-error` at ≥ 4.5:1 / 3:1;
  - ghost/link: no boundary, `--brand-primary` text ≥ 4.5:1 (light
    `#2881ff` on white is 3.7:1: fails at 14 px), underline on hover.
    The "translucent brand" button (`border-brand/50 bg-brand/20 text-brand`)
    used by Extensions and Marketplace is a fifth look: replace with primary or
    secondary. No glow shadows on buttons (`shadow-[0_0_15px_…]`).
- **SET-21 Button states.** Hover changes fill or border visibly (ΔL ≥ 5 %);
  active darkens further; disabled is 50 % opacity **and** `cursor:
not-allowed` **and** the reason is available (tooltip or helper text) when
  it is not obvious; busy shows a 14 px spinner before the label and a verb
  in progress ("Saving…"), keeps the button's width, and blocks a second
  press. Icon-only buttons: 32×32 px (24×24 minimum), accessible name,
  tooltip on hover/focus.
- **SET-22 Save model.** Each form declares one model, visibly:
  - **auto-save** (switches, selects that apply immediately): within 1 s of
    the change an inline "Saved" with a check (12 px `--status-success`
    ≥ 4.5:1, `role="status"`) appears beside the control or the section
    header for 2 s; a failure reverts the control and shows SET-13 text;
  - **explicit save** (multi-field forms such as the Public Badge): one
    primary Save per form at its end, disabled until the form is dirty,
    "Saving…" while in flight, "Saved" after, an error banner (SET-8) on
    failure that keeps the edits; leaving a dirty form asks first.
    Today the General and Agent Settings tabs persist nothing and show nothing:
    a reviewer marks every control without a save model as failing.
- **SET-23 Read-only and disabled values.** A read-only value is plain text
  (no input chrome) or an input with `--surface-inset` and no hover; a
  disabled control is 50 % opacity with its label still ≥ 3:1. Neither looks
  like an editable field.
- **SET-24 Copyable values.** Keys, commands and snippets sit in a
  `--surface-inset` code block (JetBrains Mono 12–13 px) with a 32 px copy
  icon button; "Copied" confirmation for 2 s; a clipboard failure says how to
  copy by hand (the Badge panel and `CommandBlock` already do).

### 2.3 Tables, tabs and lists (shared)

- **SET-30 Table header.** 11–12 px, 500–600, uppercase with 0.04–0.06 em
  tracking or sentence case (one choice for the whole family),
  `--text-secondary` (not `--text-muted`, which fails AA), on
  `--surface-inset` or no fill; 32–36 px tall; sortable headers are buttons
  with `aria-sort` and a 12 px sort glyph.
- **SET-31 Table rows.** 40–44 px (comfortable) or 32–36 px (dense data such
  as account limits); 12–16 px horizontal cell padding (not `px-6`, which
  wastes 48 px per column); numbers right-aligned in tabular figures; one row
  separator style (1 px `--border-subtle`) and hover `--surface-hover`. Row
  actions are visible at rest (not `opacity-0 group-hover`), keyboard
  reachable, right-aligned.
- **SET-32 Status in tables.** A status is a dot or icon **plus** a word;
  dots 8 px; tone text ≥ 4.5:1 on its background in both themes. Hard-coded
  Tailwind tones (`text-green-400`, `text-red-400`, `text-yellow-400`,
  `bg-green-900/30`) fail in light (green-400 on white is 1.7:1, yellow-400
  1.5:1): use the `--status-*` tokens, and darken light `--status-success`
  (`#16a34a` is 3.3:1) and `--status-warning` (`#ca8a04` is 2.9:1) to ≥ 4.5:1
  for text, or keep them for dots/fills and put the word in
  `--text-primary`.
- **SET-33 Narrow tables.** Below the table's natural width it scrolls
  horizontally inside its own frame with a visible edge fade; the page never
  scrolls sideways; the first column stays readable (≥ 120 px).
- **SET-34 Tabs.** A `role="tablist"` container, `role="tab"` items with
  `aria-selected` and `aria-controls`, roving tabindex with arrow keys. Tab
  height 40 px, label 13–14 px 500; selected: `--text-primary` or brand text
  ≥ 4.5:1 plus a 2 px indicator; unselected `--text-secondary`; hover shows a
  1 px indicator in `--border-default` ≥ 3:1 (`hover:border-muted` today).
  Tabs that do not fit scroll horizontally with fade edges or collapse into a
  "More" menu; they never wrap onto a second line.
- **SET-35 Badges and chips.** One badge shape: 20 px tall, 6–8 px padding,
  full or 4 px radius (one choice), 11–12 px 500; text ≥ 4.5:1 on its fill.
  No `text-[10px]`.

### 2.4 Settings page (`/settings`)

Spec: there is no Settings section in WebUI-PRD (see the audit); the tabs
implement [Voice-Channel.md → WebUI and desktop voice surfaces](../../Voice-Channel.md#webui-and-desktop-voice-surfaces),
[OpenTelemetry → REST and WebUI diagnostic surface](../../OpenTelemetry-Observability-Export.md#rest-and-webui-diagnostic-surface),
[Public-Telemetry-Badges → WebUI badge settings](../../Public-Telemetry-Badges.md#webui-badge-settings)
and [Extensions-Marketplace-WebUI → default editors](../../Extensions-Marketplace-WebUI.md#per-workspace--per-repository-default-editors).

- **SET-50 Tab bar.** Nine tabs: General, Voice, Calls
  ([WebUI-PRD.md → WCALL-AREQ8](../../WebUI-PRD.md#wcall-areq8-calls-settings-statusproposed);
  ☐ proposed, call-surfaces question 1), Keyboard Shortcuts, Agent
  Settings, Active Agents, Extensions, Telemetry, Public Badge, per SET-34. At
  900 px all nine fit or scroll without wrapping (eight needed ~900 px at 16 px
  padding, so nine need 12 px padding or a scroller). The selected tab is also in the
  URL (`?tab=voice`) so a deep link and the story `initialTab` agree (audit).
- **SET-51 General.** Rows: Theme, Motion, Motion speed, Default IDE (VS
  Code / Cursor / Windsurf), Activity Lines (number 1–10). Each row per SET-5, each control
  per SET-10–SET-16, each with a save model (SET-22).
  - **Theme** is a full-width card: the label "Theme", a one-line
    description, and below them the same theme list as the hamburger menu's
    Theme submenu ([top-bar.md TOP-64](top-bar.md), the one `ThemeList`
    component in its `page` layout), laid out as a grid of preview cards (190
    px columns, 12 px gaps; three per row in the tab's `max-w-2xl` column):
    "System (dark/light)" first (its meta text the theme it shows now,
    "→ Graphite"), then every theme of
    [Themes.md](../Themes.md), each card the theme's name, the editor scheme
    it is modelled on as muted meta text, a leading brand check on the chosen
    one, and the live `ThemePreview` of the UI in that theme. The card is
    the one frame (the border rule, [Design-System.md](../Design-System.md#borders)):
    8 px rounded with the structural hairline (`--border-default`), the name
    row on the card's 6 px inset, and the preview full bleed under it,
    clipped by the card's corners, with no frame of its own and none around
    its sample card (the page, card, button, input and chips are fills of
    that theme). The chosen card is the card's own edge and fill: a 2 px
    `--brand-primary` border and a 12 % brand tint, with the leading check
    (not colour alone); hover fills `--surface-hover`; focus shows the 2 px
    focus ring. (Until 2026-11-24 the card had the control edge and the
    preview its own hairline frame 7 px inside it, four frames deep.)
  - Semantics as SET-19: a `role="radiogroup"` named "Theme" of `radio`s
    (`aria-checked`), one tab stop (the chosen card, roving tabindex); every
    arrow key moves to the previous or next card (wrapping) and chooses it,
    Home/End the first and last, Space or a click chooses the focused card.
  - A choice applies the theme at once to the whole page and saves the
    personal setting `ui.theme` (auto-save, SET-22), which is an account
    preference ([Themes.md THM-8](../Themes.md#thm-8-the-theme-is-an-account-preference)):
    it is written to the account's `theme` (`PUT /api/v1/user/preferences`)
    and every other surface of the account shows it. No saved/failed
    feedback is shown for that write (THM-8f): the theme on screen is the
    confirmation, and a write that could not reach the hub is sent again by
    the next sync. The same grid is
    the theme step of first-run onboarding (THM-9). The menu and the page
    share one state (`useTheme`), so a theme chosen here is the checked item
    of the menu's submenu and the "Theme" row's trailing name, and the other
    way round. There is no native select for the theme. Coordinator,
    2026-11-24: "Settings must not have a second, different theme chooser.
    Make Settings use the same theme list component with the same
    ThemePreview items (as a radio group laid out for a page, e.g. a grid of
    preview cards), sharing the VM/state with the menu so a choice in one
    shows in the other. Delete the native select."
  - **Motion** and **Motion speed** (the operator, 2026-11-25: "The use of
    animations should be controlled by a configuraton value everywhere";
    "We can also have a knob for animation speed I guess") are SET-5 rows
    under Theme, each a shared `.segmented` control that is a
    `role="radiogroup"` of `radio`s: Motion is System / On / Off, the
    personal setting `ui.motion` (System, the default, follows the OS's
    reduced-motion preference); Motion speed is Slow / Normal / Fast
    (×1.5 / ×1 / ×0.6, the default Normal), `ui.motionSpeed`, each segment's
    tooltip its factor. A choice applies at once (the root's `data-motion`
    and `--motion-scale`) and is saved (auto-save, SET-22); both are `ui.*`
    settings like `ui.theme`, in the same store. While motion is off the
    speed segments are disabled (`aria-disabled`, the segmented control's
    disabled look) and a click changes nothing: the speed has no effect then.
    What the settings do is [Design-System.md → Motion](../Design-System.md#motion).
- **SET-51a Activity feed (☐ planned, not built yet).** The personal GUI
  style settings of
  [Executive-Turn-Summary.md](../../Executive-Turn-Summary.md) ETS-AREQ14..16
  (operator, 2026-11-23: "the user should be able to specify rules such as
  \"I want to use the executive summary UI if the screen size is smaller than
  X\"", and each style's collapsing behaviour, with its spacing, FST-B-52)
  get a section here when they are built; today the default style is saved
  from the feed's `[[E] GUI]` control (ETS-AREQ3) and nothing else is
  configurable.
- **SET-52 Voice.** The `VoicePanel` (audio mode, microphone and screen
  context permissions, TTS engine/voice with preview, leader and wake
  phrases, call state, transcript) inside a `max-w-4xl` column. Its controls
  meet §2.2; its permission prompts are buttons, not links; the preview
  loading and error states are visible (spinner on the Preview button, SET-13
  error under it). Free-text phrases save on blur with SET-22 feedback.
- **SET-53 Keyboard Shortcuts.** A two-column table (Action, Shortcut) per
  SET-30/31: action 14 px `--text-primary`; key caps as `<kbd>`: JetBrains
  Mono 12 px, 20–22 px tall, 1 px boundary ≥ 3:1, `--surface-input`, one cap
  per key with "+" between ("Ctrl" "N", not one cap "Ctrl+N"); platform
  glyphs (⌘ on macOS, Ctrl elsewhere) consistent within the table (today
  "⌘+," sits next to "Ctrl+N"). The description promises "customize": either
  rows have an Edit affordance or the copy says "View".
- **SET-54 Agent Settings.** Default Agent, Sandbox Mode (Docker
  (Recommended) / Copy-on-Write / None), Working Copy Mode. "Recommended" is
  helper text or a badge, not part of the option label. Selecting "None"
  sandbox shows a warning helper (SET-13 warning tone).
- **SET-55 Active Agents.** One row per agent: name (14 px 500), model (12–13
  px `--text-secondary`), a switch (SET-17). No hover glow
  (`hover:shadow-[0_0_15px_var(--brand-glow)]`) on a non-interactive row; if
  the row is clickable, the whole row toggles and shows a hover fill.
- **SET-56 Extensions.** Heading, description, the add form (input + Add button,
  same height, SET-10), a list of default Extensions: name, `installed` badge
  (brand tone), `clamped` badge (error tone, with a tooltip saying what
  clamped means), and a Remove button (secondary, turns danger on hover).
  States: loading line, empty ("No default Extensions configured." per SET-6), an
  error banner (SET-8), a disabled Add button while the input is empty. Below
  it, separated by 40 px, the Default editors (SET-60).
- **SET-57 Telemetry.** `TelemetryHealthPanel`: configured export (preset,
  protocol, endpoint in mono, source), per-exporter queue depth and counters
  in a table with tabular numbers, alerts for dropped items (warning/error
  banners per SET-8, the signal and reason named), a "Run test export" button
  with busy and result states (success summary, failed check named). States:
  loading, status error (403 "requires an administrator", 404 "not
  available", retryable), healthy, alerts present, test running, test passed,
  test failed.
- **SET-58 Public Badge.** `TelemetryBadgePanel`: enabled checkbox, handle,
  default window and theme selects, forge-verified-only, one switch per
  category (all off by default), explicit Save (SET-22), the live preview
  (dark and light renderings side by side at their native size, or the note
  that the preview appears once enabled and saved), the embed snippet with
  copy (SET-24), the included-organizations list (included / hidden / opted
  out, with a button; opted-out disabled with its reason). States: loading,
  load error, disabled (no preview), enabled, dirty, saving, saved, save
  error (400/409 reason shown), copied, copy failed.

### 2.5 Extensions default editors (`Components/Settings/ExtensionsDefaultEditors`)

Spec: [default editors](../../Extensions-Marketplace-WebUI.md#per-workspace--per-repository-default-editors),
[disabled-Extension card](../../Extensions-Marketplace-WebUI.md#disabled-extension-card).

- **SET-60** Scope picker (label + select: org / team / workspace / repo) at
  SET-10 height, on one line with its label.
- **SET-61** Add form: Extension name and option overrides (`key=value, …`) inputs
  with visible labels and an example under the overrides field; an Enable
  button. A malformed override is a field error (SET-13), not a banner.
- **SET-62** Enabled-set rows: name, tier badge, an options chip (`k=v` in mono
  11–12 px, truncated with a tooltip), a Disable button.
- **SET-63** Disabled Extension card: error-toned border (≥ 3:1), title,
  "disabled" badge, the reason (13 px `--text-secondary`), the remediation
  markdown rendered as markdown (headings, lists, code) in a `--surface-inset`
  block at 45–75 ch, not a raw `<pre>`.
- **SET-64** Effective (union) panel: chips per SET-35, a one-line explanation
  that scopes add up. Empty scope: "No defaults at this scope." with the
  effective union still shown (spec).

### 2.6 Notification channel settings (`Components/Portal/ChannelSettings`)

Spec: [Communication-Channels.md](../../Communication-Channels.md#webui-channel)
(the component is exported but not routed today; see §9).

- **SET-70** Header: title (14–16 px 600, sans, not mono for a heading),
  description, and an "Add channel" primary button whose label is
  `--text-inverse` (not `text-black`, which inverts wrongly in light).
- **SET-71** Add menu: the shared popup surface (WUI-AREQ2), 176–224 px wide,
  items 32 px with a 16 px icon, arrow-key navigation, Escape closes and
  returns focus to the button, click-outside closes.
- **SET-72** Table: channel (icon + name + target in 12 px secondary), status
  (dot + word per SET-32), enabled switch (SET-17, with an accessible name
  "Enable <channel>"), last used (relative time, absolute on hover), actions
  (Test, Delete) visible at rest. The Delete action is danger per SET-20.
- **SET-73** Test result banner per SET-8 (success and failure), dismissible,
  placed directly above the table, not shifting the header.
- **SET-74** Empty state per SET-6 with the Add action.

### 2.7 Executor summary (`Components/Layout/ExecutorSummary`)

In the global `Navbar`. Spec: [Self-Hosted-Fleet.md](../../Self-Hosted-Fleet.md)
(the fleet as executors). It reads the shell's executor-summary service
(`services/executor-summary.ts`), the one the sidebar's fleet pulse counts
executors from, so the two never disagree; its stories render the
production badge over the stand-in service (`stand-ins/executors.ts`), and
`--multi-os-open` and `--all-unavailable-open` open its popup.

- **SET-75** Trigger: 32 px tall button, mono count text ("3/4"), a status dot
  or glyph whose colour is paired with the count; `aria-expanded`; hover per
  SET-21. The status glyph is not the only signal of "all unavailable".
- **SET-76** Popup: shared popup surface; heading 11–12 px uppercase
  `--text-secondary` (not `text-gray-400`); one row per OS (label + count
  "available/total" in tabular mono), a Total row, then per-server rows; row
  height 28–32 px. Uses tokens only (today `text-gray-300`, `bg-gray-800/50`,
  `border-white/10` break in light). Empty: "No executors" per SET-6 in
  compact form. Escape and click-outside close it.

### 2.8 Account-limits dashboard (`/portal/account-limits`)

Spec: [Account-Limits-Dashboard.md → WebUI dashboard](../../Account-Limits-Dashboard.md#webui-dashboard)
([AL-AREQ1](../../Account-Limits-Dashboard.md#al-areq1-every-accounts-limit-state-and-reset-time-in-one-view),
[AL-AREQ2](../../Account-Limits-Dashboard.md#al-areq2-every-accounts-credential-expiry-in-the-same-view),
[AL-AREQ6](../../Account-Limits-Dashboard.md#al-areq6-no-secret-on-any-surface),
[AL-AREQ14](../../Account-Limits-Dashboard.md#al-areq14-opening-the-dashboard-refreshes-what-is-stale-without-waiting-for-it),
[AL-AREQ15](../../Account-Limits-Dashboard.md#al-areq15-usage-is-shown-as-a-number-coloured-by-severity),
[AL-AREQ16](../../Account-Limits-Dashboard.md#al-areq16-dead-accounts-do-not-clutter-the-listing);
the planned [numeric severity cells (AL54)](../../Account-Limits-Dashboard.md#numeric-usage-coloured-by-severity-al54-planned)).
Route `routes/portal/account-limits.tsx`, page View
`pages/account-limits/AccountLimitsPageView.tsx` over
`createAccountLimitsPageVM`, component
`components/portal/AccountLimitsDashboard.tsx`. Stories: `Pages/Account
Limits`, in the portal frame over the stand-in daemon
(`stand-ins/account-limits.ts`): the states listed in §9.

- **SET-80 Header.** "Account limits" `h1` + description (SET-2), then the
  view line (`role="status"`): "Fleet view from hub hub-a · live" as a quiet
  12–13 px line; `local_fallback` as a warning banner (SET-8), never a quiet
  line.
- **SET-81 Toolbar.** Sort select, provider and state filters, "Refresh all"
  (secondary button with a refresh icon), all on one 32 px row at ≥ 1280 px,
  wrapping to two rows at 900 px without overlapping; the Refresh-all summary
  line (started N, skipped M) appears under the toolbar as a polite live
  region.
- **SET-82 Dense table.** One row per account, 36–44 px: Account (provider
  monogram badge 20 px `role="img"` with the provider label, name 13–14 px
  500, agent badge and plan 12 px), 5h limit, Weekly limit, Resets in
  (`2h14m`, tabular), Resets (banked count), Data (freshness dot + word +
  age + source). Columns right-align numbers; headers per SET-30; the
  sortable headers (Account, 5h limit, Resets in) carry `aria-sort`.
- **SET-83 Limit cells.** Today: 6 px rounded tracks of one width with a 1 px
  ideal-burn marker, green under / amber over / red full, `role="meter"` with
  value text; the ETA phrase under the bar (11–12 px, amber for "limit in
  ~1h40m", red for "limited"). With AL54: the number ("42%") in tabular
  figures coloured by severity (ok green, high amber, near/limited red,
  unknown none) plus the pace word, no bar. Either way the colour is paired
  with words, and every tone meets SET-32 in both themes.
- **SET-84 Freshness.** Dot + word: green "fresh", amber "stale", red "held",
  grey "reset since"; "Refreshing…" with a pulsing dot (pulse off under
  reduced motion, then a static ring). Raw timestamps never appear: relative
  times, absolute on hover ("Thu 15:00").
- **SET-85 Row detail.** The account name is a button (`aria-expanded`); one
  detail open at a time, on `--surface-inset`, sections in two columns from
  `md` up: window meters with status flag and absolute reset, raw numbers
  (`36 / 50 messages`), pace, availability, banked resets, provenance and
  refresh record, collector notes, the per-account Refresh button
  (`aria-disabled` with its reason while backing off; outcome line as a polite
  live region), credential expiry with severity, factor list, soft/hard line.
  The open row is visibly attached to its detail (same left edge, no gap).
- **SET-86 Placeholders and gates.** Loading: the table frame with its header
  and a placeholder body row (one adaptive layout: no different page). Error:
  error banner above the table "Could not read the account limits: …" per
  SET-8 at 13–14 px (today 12 px `text-xs`). Sign-in required: the notice
  replaces the dashboard, names `ah webui --open` in a code span, and offers
  copy (SET-24). Empty registry: SET-6 with the command to add an account.
  "No limit source" is a neutral note, not an error.
- **SET-87 Focus target.** A `#<account_id>` fragment scrolls the row into the
  centre, opens it, and shows a 2 px brand outline on the row for ≥ 2 s.
- **SET-88 Guidance rows.** Guidance rows (`account-limits-guidance-*`) span
  the table, use the info banner style inside the table, show the command in a
  code span with copy, and have a 24 px dismiss button named "Dismiss: …".
- **SET-89 No secrets.** No token, key fragment, seed or code appears in any
  cell, tooltip or detail (AL-AREQ6); account names and plan only.

## 3. Layout and density

- **SET-100 900 px.** Settings: tab bar fits or scrolls (SET-50), content
  column fills the width minus 24 px gutters; setting rows keep label left /
  control right down to 600 px of content, then stack (label above control).
  Account limits: the Data column drops its source (`lg` rule), the table
  stays inside its frame; the portal nav is hidden below `md` (768 px), so at
  900 px it is visible and the content is 900 − 256 = 644 px: the table must
  fit 644 px with the responsive collapse, or scroll inside its frame
  (SET-33).
- **SET-101 1280 px.** Settings column 640–720 px, left-aligned with 24 px
  gutter; no wasted right half filled by stretched rows. Account limits shows
  all six columns without horizontal scroll in 1024 px of content.
- **SET-102 1600 / 1920 px.** Forms stay at their max width; the empty right
  side is calm page background (acceptable). Tables may grow, but the
  Account column caps at ~320 px and limit cells at ~160 px so numbers stay
  near their labels; no row wider than 1440 px of content without a reason.
- **SET-103 Vertical economy.** Settings tab bar ≤ 44 px; page header block
  ≤ 72 px; setting rows 56–64 px; Active Agents rows ≤ 64 px; account-limits
  rows ≤ 44 px collapsed (12 accounts fit above the fold at 1000 px height
  with the header and toolbar). Settings' outer padding 24 px (`p-6`), no
  double padding from nested containers.
- **SET-104 Alignment.** Page title, tab labels' first character, section
  headings, and row left edges share one left edge (the 24 px gutter). The
  control column right edges align across rows within a section.

## 4. Typography

- **SET-110** Manrope for UI; JetBrains Mono only for code, key caps,
  commands, ids, endpoints, numbers in dense tables. Headings and labels are
  not mono (the ChannelSettings title is `font-mono`: fails consistency with
  the Settings headings).
- **SET-111 Sizes.** Page title 20–24 px / 1.3; section heading 14–16 px 600;
  label 14 px 500; body and values 14 px / 1.45; descriptions and helper
  12–13 px; table header 11–12 px; badges 11–12 px; minimum anywhere 11 px,
  and 11 px only for badge or mono metadata, never for prose or errors.
- **SET-112 Measure.** Descriptions, banners and remediation text ≤ 75 ch
  (≈ 560 px at 14 px); setting-row descriptions wrap at the label column's
  width.
- **SET-113 Numbers.** `font-variant-numeric: tabular-nums` in tables,
  counters, countdowns and percentages.

## 5. Colour and contrast

- **SET-120** Token roles only (`--surface-*`, `--text-*`, `--border-*`,
  `--brand-*`, `--status-*`, `--surface-input`, `--surface-popup`); no
  `gray-*`, `white/…`, `red-400`, `green-400`, `cyan-400`, `teal-600`, raw
  hex. The portal logo's `text-teal-600` is a stray hue.
- **SET-121 Text.** Body and values ≥ 4.5:1; `--text-secondary` passes (dark
  7.5:1 on `#111a2e`); `--text-muted` fails in dark (`#475c85` is 3.0:1 on
  the page, 2.6:1 on `#111a2e`) and in light (`#7c7c7c` is 4.2:1 on white,
  3.8:1 on `#f3f3f3`). Until the token is fixed (dark around `#7d8fb3`, light
  around `#666666`), muted text that conveys information fails the review:
  table headers, timestamps, "last used", empty-state hints, helper text.
- **SET-122 Boundaries.** Inputs, selects, switches (off), checkboxes,
  secondary buttons and table frames that delimit a control ≥ 3:1 against
  the adjacent colour (SET-11, SET-17). Decorative section borders may stay
  subtle (TDP-AREQ23 direction) because they are not controls.
- **SET-123 Status.** Status colours are never the only signal (SET-32): a
  word, icon or shape accompanies each. Severity colours of the account
  limits (green/amber/red) carry the words "ok/high/near limit/limit reached".
- **SET-124 Brand text.** Brand-coloured text (selected tab, links, badges)
  ≥ 4.5:1: dark `#8ff5ff` passes (16:1); light `#2881ff` fails (3.7:1) for
  14 px text.

## 6. Interaction states

- **SET-130 Targets.** Primary controls ≥ 32 px tall; every control ≥ 24×24
  px; table row actions ≥ 24 px; switches meet 24×24 through padding.
- **SET-131 Keyboard.** Tab order follows reading order: tab bar, then each
  row's control top to bottom. Tabs use arrow keys (SET-34); switches toggle
  with Space; Enter submits the add forms; Escape closes popups and dirty-form
  prompts. No keyboard trap in the Voice panel.
- **SET-132 Hover.** Rows that are not interactive do not change on hover;
  interactive rows and buttons do (SET-21). Tables hover with
  `--surface-hover`.
- **SET-133 Focus-visible.** SET-14 on every control, tab, row button,
  sortable header and popup item; focus never lands on an invisible element.
- **SET-134 Live regions.** Saved, Copied, refresh outcomes and the view line
  are polite live regions; errors are alerts.
- **SET-135 Motion.** Tab switch is instant (no slide); switch knob moves in
  ≤ 150 ms; skeleton pulse and "Refreshing…" pulse stop with
  motion off (Design-System.md § Motion); no infinite animation except an in-flight spinner.

## 7. Themes

- **SET-140 Dark.** Inputs read as inputs on the dark blue (SET-11); no neon
  glow on rows or buttons; the brand cyan is reserved for the selected tab,
  primary buttons, switches on, and links.
- **SET-141 Light.** No dark-only hard-coded tones (SET-32): status pills,
  test-result banners, the executor popup and channel table must be checked
  in light specifically; primary-button labels ≥ 4.5:1 (SET-20); card
  `#f3f3f3` vs page white is a visible but quiet step.
- **SET-142 Parity.** The same story in both themes shows the same hierarchy:
  nothing visible in one theme disappears in the other (switch tracks,
  borders, dots, disabled text).

## 8. Anti-patterns that fail the review

- A control without a visible label, or labelled only by its placeholder.
- A switch that is a `<div>`; a switch whose off state is invisible.
- Inputs whose boundary is under 3:1 (the dark inputs today).
- A preference that changes with no saved feedback and no Save button.
- 1 px, ~1.5:1 focus rings; `outline:none` without a replacement.
- White text on the dark cyan, or on the light blue at 14 px.
- Dark-only Tailwind tones (`text-green-400`, `bg-red-900/20`) in light.
- Empty-state text dimmed with opacity below 3:1.
- Row actions hidden until hover.
- `font-mono` headings beside sans headings of the same level.
- Two different heading sizes for the same level across secondary pages.
- Settings stories framed by a fake header/footer that the app does not have.
- Tab labels wrapping to two lines, or a tab bar wider than the viewport
  without a scroller.
- Raw timestamps or tokens on the account-limits page.
- Percentages coloured by one rule in one surface and another rule elsewhere
  (pace vs severity) without the words.
- Native `window.confirm` for a destructive or irreversible step.

## 9. Review groups and captures

Sizes 900, 1280, 1600, 1920 (height 1000); themes dark and light; all
captures in both themes unless noted.

### `secondary-pages` (shared with auth, arena-leaderboard, portal-and-admin)

The family side by side at 1280 and 1600:

| Story id                                            | Sizes                 | Notes       |
| --------------------------------------------------- | --------------------- | ----------- |
| `pages-settings--default`                           | 900, 1280, 1600, 1920 | General tab |
| `pages-settings--agent-settings`                    | 1280                  |             |
| `pages-settings--voice-settings`                    | 1280, 1600            |             |
| `components-settings-extrasdefaulteditors--default` | 1280                  |             |
| `components-portal-channelsettings--default`        | 1280                  |             |

plus the representative stories named in the other three briefs.

### `states-settings`

| Story id                                                         | Sizes     |
| ---------------------------------------------------------------- | --------- |
| `pages-settings--default`                                        | 900, 1280 |
| `pages-settings--agent-settings`                                 | 900, 1280 |
| `pages-settings--voice-settings`                                 | 900, 1280 |
| `task-details-voicepanel--idle`                                  | 1280      |
| `task-details-voicepanel--listening`                             | 1280      |
| `task-details-voicepanel--thinking`                              | 1280      |
| `task-details-voicepanel--with-transcript`                       | 1280      |
| `components-settings-extrasdefaulteditors--default`              | 900, 1280 |
| `components-settings-extrasdefaulteditors--empty`                | 1280      |
| `components-settings-extrasdefaulteditors--disabled-remediation` | 900, 1280 |
| `components-portal-channelsettings--default`                     | 900, 1280 |
| `components-portal-channelsettings--all-disconnected`            | 1280      |
| `components-portal-channelsettings--empty`                       | 1280      |
| `components-portal-channelsettings--test-success`                | 1280      |
| `components-layout-executorsummary--empty`                       | 1280      |
| `components-layout-executorsummary--single-os`                   | 1280      |
| `components-layout-executorsummary--multi-os`                    | 1280      |
| `components-layout-executorsummary--partial-availability`        | 1280      |
| `components-layout-executorsummary--all-unavailable`             | 1280      |
| `components-layout-executorsummary--multi-os-open`               | 1280      |
| `components-layout-executorsummary--all-unavailable-open`        | 1280      |

Missing stories (the capture-tooling agent adds them; stand-in data, no
production hard-coding):

- (Done 2026-11-26, over the stand-in settings services'
  options, `stand-ins/settings.ts`: `pages-settings--keyboard-shortcuts`,
  `--active-agents`, `--extras` (installed, and one clamped out of the
  default set), `--extras-error` (the list's read refused: the reason and
  Retry in place of the list, SET-8; until 2026-11-26 the tab threw); `--telemetry` (every process reporting),
  `--telemetry-loading`, `--telemetry-forbidden`, `--telemetry-dropped-items`,
  `--telemetry-test-running`, `--telemetry-test-failed`; `--public-badge`,
  `--public-badge-disabled`, `--public-badge-dirty`, `--public-badge-saved`,
  `--public-badge-save-error`, `--public-badge-copy-failed`. The Telemetry
  and Public Badge tabs' clients and the snippet's clipboard are page
  services (`SettingsServices.telemetryHealth`, `telemetryBadge`,
  `clipboard`), so the stories need no prop of their own. Every
  `Pages/Settings` story renders in the shell's frame, `AppPageFrame`. The
  `popups` group lists `components-layout-executorsummary--multi-os-open`
  and `--all-unavailable-open`.)
- `components-portal-channelsettings--add-menu-open` and `--test-failed`:
  deferred. `ChannelSettings` is rendered by no route today; its stories
  are hand-written props (on the WTA-AREQ10 rule-6 allowlist), and a state
  is added once a page renders it over stand-in services;
- `components-forms--gallery`: one story showing input, select, number,
  switch, checkbox, segmented control and the four button kinds in rest,
  hover (forced), focus-visible (forced), error, disabled and busy, for the
  `components` group.

### `states-account-limits`

`Pages/Account Limits` renders the production page View in the portal frame
over the stand-in daemon (`stand-ins/account-limits.ts`; `standInAccounts(n)`
builds `n` accounts across Claude, Codex and Gemini with mixed severities):
`pages-account-limits--live` (two accounts), `--populated` (ten accounts),
`--loading`, `--unreadable` (the error banner), `--sign-in-required`,
`--empty`, `--local-fallback` (the warning view line), `--refreshing` (two
rows "Refreshing…", then Refresh all and its summary), `--row-expanded`
(detail open, a credential expiring within the hour), `--by-provider` (the
saved provider order), `--filtered` (limited accounts), `--guidance-row` (a
refused credential's re-authenticate row), `--many-accounts` (30 rows,
scroll), `--polling` and `--focused-account`. Capture `--populated` and
`--row-expanded` at all four sizes; the rest at 1280; both themes.

### `components` and `themes`

`components-forms--gallery` (once added) at 1280 in both themes; every
`states-settings` story at 1280 in both themes for the `themes` group.

### Target and stop criteria

- Target rating ≥ 8/10 for each group, with only minor or subjective notes.
- Stop when: every control in the gallery and on the Settings tabs passes
  SET-10–SET-24 in both themes; no text conveying information is under 4.5:1
  and no control boundary under 3:1; every Settings tab has a story in the
  real shell; the account-limits stories exist and pass SET-80–SET-89 at 900
  and 1280; and the family reads as one product next to the task page in the
  `cross-screen` group.
- Escalate to the operator after 4 rounds without reaching 8, with the
  screenshots.
