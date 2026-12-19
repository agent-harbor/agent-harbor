<!-- cspell:words configuraton imlementation crete popupar swithing differen Shiki lightbox -->

# Themes

**Inherits**: [Design-System.md](Design-System.md)

The WebUI's colour themes. Every theme is one set of the semantic tokens of
[Design-System.md](Design-System.md); components never style a theme of their
own. The two original themes keep their own files,
[Theme-Dark-NeonCyan.md](Theme-Dark-NeonCyan.md) and
[Theme-Light-Figma.md](Theme-Light-Figma.md); the others are specified here.

> The operator, 2026-11-24: "If you are doing work on Themes, I think we can
> potentially crete few more themes inspired by popupar color schemes used in
> IDEs like VS Code and we can add support in StoryBook for swithing every
> view to a differen theme (this is done by modifying the StoryBook global
> toolbar, right?). A theme switched can be added to the hamburger menu in
> the top bar."

The operator, later the same day: "We don't have any dark/grayish themes
that are typically considered mainstream today". Graphite, Charcoal and Dusk
are the neutral grey dark themes of today's mainstream editors; every other
dark theme is tinted (navy, purple, blue-grey, teal).

## THM-1 The themes

| Id            | Name        | Base  | Inspired by                      | Licence    | Source                                                                    |
| ------------- | ----------- | ----- | -------------------------------- | ---------- | ------------------------------------------------------------------------- |
| `dark`        | Neon Cyan   | dark  | agent-harbor.com                 | —          | [Theme-Dark-NeonCyan.md](Theme-Dark-NeonCyan.md)                          |
| `light`       | Figma Clean | light | the Figma design                 | —          | [Theme-Light-Figma.md](Theme-Light-Figma.md)                              |
| `nocturne`    | Nocturne    | dark  | Dracula                          | MIT        | <https://github.com/dracula/dracula-theme>                                |
| `fjord`       | Fjord       | dark  | Nord                             | MIT        | <https://github.com/nordtheme/nord>                                       |
| `onyx`        | Onyx        | dark  | Atom One Dark                    | MIT        | <https://github.com/atom/atom/tree/master/packages/one-dark-ui>           |
| `solar-dark`  | Solar Dark  | dark  | Solarized (dark)                 | MIT        | <https://github.com/altercation/solarized>                                |
| `solar-light` | Solar Light | light | Solarized (light)                | MIT        | <https://github.com/altercation/solarized>                                |
| `daylight`    | Daylight    | light | GitHub Light (Primer primitives) | MIT        | <https://github.com/primer/primitives>                                    |
| `graphite`    | Graphite    | dark  | Visual Studio Code "Dark Modern" | MIT        | <https://github.com/microsoft/vscode/tree/main/extensions/theme-defaults> |
| `charcoal`    | Charcoal    | dark  | JetBrains New UI "Dark"          | Apache-2.0 | <https://github.com/JetBrains/intellij-community>                         |
| `dusk`        | Dusk        | dark  | GitHub "Dark Dimmed" (Primer)    | MIT        | <https://github.com/primer/primitives>                                    |

- **THM-2 Names.** A theme has a generic name of its own; the menus name its
  inspiration in brackets by the colour scheme alone, never a company or
  product ("Fjord (Nord-inspired)", "Daylight (Primer-inspired)", "Graphite
  (Dark Modern-inspired)"; the operator, 2026-11-25: "No company names").
  Companies and products are named only in THM-1's source and licence
  columns and the licence notes beside each theme's tokens. The schemes' names are
  their authors'; only their palettes (MIT, Apache-2.0 for Charcoal) are borrowed, and adjusted where
  the contrast rules (THM-6) need it, so no theme claims to be the original.
- **THM-3 Character.** Nocturne: Dracula's purple-grey background and pastel
  accents, its purple as the brand. Fjord: Nord's Polar Night surfaces, Snow
  Storm text, the Frost cyan as the brand and the Aurora hues as statuses.
  Onyx: One Dark's grey-blue editor and sidebar, its blue as the brand.
  Solar Dark / Solar Light: Solarized's base03-base02 / base3-base2 surfaces
  and its accents, lightened (dark) or darkened (light) where a word needs
  4.5:1, and in Solar Light green and red pulled apart from yellow and orange
  so that the statuses stay distinct (Solar Dark's success a clear green,
  away from the yellow of waiting). Daylight: Primer's light scheme —
  the white canvas with the top bar and the status bar on the subtle canvas
  (`#f6f8fa`), white boxes on Primer's `#d1d9e0` borders (the column
  dividers too), Primer's accent blue for links, focus and selection, and
  Primer's green for the one main action of a surface (`--action-primary`,
  `.btn-primary`: Go, Approve, Send, and a custom feedback form's submit);
  its foreground and functional colours (accent, success, attention,
  severe, danger, done), and Primer's syntax colours (red keywords, purple
  functions, navy strings, blue constants). It must not read as Figma Clean.
  Graphite: the Dark Modern scheme — neutral greys with no hue
  (`#181818` side bars and page, `#1f1f1f` editor and section, `#313131`
  inputs), its `#cccccc` text, its link blue as the brand and its blue
  button (`#0078d4`, white text) as `--action-primary`, its syntax hues
  (yellow functions, salmon strings, light-blue variables, pink keywords).
  Charcoal: the New UI Dark scheme — `#1e1f22` page and editor, `#2b2d30`
  tool windows (section and chrome), `#dfe1e5` text, its blue button
  (`#2e6ce6`) as `--action-primary`, a lighter blue as the link brand, its
  syntax hues (orange keywords, purple constants). Dusk: Primer's Dark
  Dimmed — the soft grey canvas (`#22272e`, `#2d333b` overlays, `#1c2128`
  inset and page), `#adbac7` text, Primer's dimmed accent blue for links,
  Primer's green for the main action (as Daylight), and Primer's
  functional colours lightened where a word needs 4.5:1.
- **THM-3a Statuses and the brand.** In every theme each status colour is
  apart from every other and from the brand (THM-6): running is never the
  brand's colour (Onyx running is One Dark's cyan, Daylight's the darker
  Primer blue, Solar Light's the lighter Solarized blue, Fjord's a clear sky
  blue apart from the Frost brand and from paused's neutral grey), and
  queued is never the brand (Nocturne queued is Dracula's pink, its manager
  accent the lighter lavender; Charcoal's queued a pink-violet apart from
  its blue brand). Graphite's, Charcoal's and Dusk's running is a teal or
  cyan, apart from their blue brands. The muted text is a grey, never a hue a
  link could have (Nocturne's is Dracula's comment grey, not periwinkle).
- **THM-3b Code.** Each theme's code colours are its editor's where the
  rules allow (Solar Dark / Solar Light: Solarized's green keywords and cyan
  strings; Nocturne: Dracula's pink keywords, yellow strings, purple
  constants, orange parameters), but a string is never the green of a
  succeeded command's name beside it (THM-6): One Dark's and Nord's strings
  are their cyan / teal, Neon Cyan's and Figma Clean's teal.

## THM-4 Mechanism

- The root element names the theme: `<html data-theme="<id>">`. A
  light-based theme also carries the `light` class, which sets the
  `color-scheme` and tells a separate document (a feedback form) the base.
  No component colour keys on `.light`: components derive their colours
  from the semantic tokens, so one definition serves every theme (the
  activity feed's author colours take their lightness from the theme's
  text, [activity-feed-gui.md FST-2](WebUI/activity-feed-gui.md)).
- `dark` is the `:root` block of `webui/app/src/app.css`, `light` the
  `:root.light` block; every other theme is ONE block
  `:root[data-theme='<id>']` after them that sets every token the dark block
  sets (layout tokens aside), so nothing leaks from its base. The lightbox's
  `--overlay-*` tokens stay dark in every theme (POP-28); the terminal stays
  a dark panel in the light-based themes (VIEW-4).
- A theme can also be scoped to a subtree (the theme picker's previews,
  [top-bar.md TOP-64](WebUI/top-bar.md)): each block's selector list also
  names the bare attribute (`:root, :where([data-theme])`,
  `:root.light, :where([data-theme].light)`,
  `:root[data-theme='<id>'], [data-theme='<id>']`), so the same values,
  never a copy, apply to an element with `data-theme` (and the `light`
  class); the base blocks are `:where()` there, so the theme's own block
  wins as on the root. Inside such a subtree only the raw tokens follow it
  (`var(--surface-card)`, the `.btn`, `.input` and `.chip` classes): the
  Tailwind colour utilities' `--color-*` are resolved on the root.
- The registry (id, name, base, inspiration) is
  `webui/shared/src/lib/themes.ts`; the app, Storybook and the capture script
  read it.
- A theme may set a few roles apart from the section and the brand:
  `--surface-chrome` (the top bar and the status bar; the section's colour
  unless set: Daylight's subtle canvas, Solar Light's base2-ish cream so the
  bars read as chrome on the base3 page), `--action-primary`, `-hover` and `-text` (the `.btn-primary`
  fill and label; the brand unless set) and `--modal-backdrop` (a tint of the
  theme's own darkest colour, so Solar Light's dimmed page stays in the
  Solarized family rather than turning khaki).
- **Code is coloured by the theme.** Shiki highlights with its CSS-variables
  theme (`webui/shared/src/lib/syntax-highlighter.ts`): each token is
  `var(--syntax-token-<kind>)`, and app.css derives those, once for every
  theme, from the command line's colours (`--cmd-*`: keyword `--cmd-op`,
  string `--cmd-string`, function `--cmd-path`, constant `--cmd-var`,
  parameter `--cmd-flag`; comments between the muted and the secondary text).
  A diff, a code block and a command line therefore share one palette per
  theme; a theme changes it through its `--cmd-*` tokens.
- **Every separate document follows the theme id, not only dark/light.** A
  custom feedback form (a sandboxed iframe) gets, in `ah.feedback.init`, the
  base (`theme`), the id (`themeId`) and the feedback kit's `--ah-*` tokens
  resolved in the theme (`tokens`, mapped from the WebUI's tokens by
  `FEEDBACK_KIT_TOKENS` in `webui/shared/src/lib/feedback-postmessage.ts`;
  the form's main button is `--ah-action*`, the theme's `--action-primary*`,
  so Daylight's submit is Primer green like its Go and Approve); the kit sets
  them on its root ([Agent-Feedback.md](../Agent-Feedback.md)).
  The lightbox draws dark in every theme from the theme's `--overlay-*`
  tokens (its accent the theme's). Not themed, on purpose: the Agent
  Harbor mark (the sign-in card's logo tile) is the brand asset, cyan on
  navy in every theme ([Brand-Style-Guide.md](../Brand-Style-Guide.md)), and
  the terminal stays dark (VIEW-4). Agent-authored HTML attachments are
  pages, not WebUI surfaces, and keep their own colours.

## THM-5 Choosing a theme

- **THM-5a The default is Graphite on a dark OS.** `system`, and so the
  theme of a user who has not chosen (a fresh device, an account with no
  theme, a first run before the theme step), shows **Graphite** when the OS
  prefers dark and **Figma Clean** when it prefers light. Neon Cyan stays a
  theme to choose (`dark`), no longer the default. The operator,
  2026-11-25: "System" in dark mode (and the default before a user picks,
  or when they skip the onboarding theme step) is Graphite, not Neon Cyan.
  The mapping is `SYSTEM_DARK_THEME` / `SYSTEM_LIGHT_THEME` in
  `webui/shared/src/lib/themes.ts`; `resolveTheme` and the head script
  (`themeBootScript`) both read it. The Desktop App's loading page, drawn
  before the WebUI, uses Graphite's page colour (`#181818`).

- The choice is the personal UI setting `ui.theme`: a theme id, or
  `system`, the default, "System (dark/light)", which follows
  `prefers-color-scheme` between Graphite and Figma Clean (THM-5a) and
  follows a change of it live. It is an **account preference** (THM-8): the account
  holds it, every surface of the account shows it, and each device keeps a
  copy (key `ah.ui.theme` in the browser's store, next to
  `ui.activity.verbosity` and `ui.timeline.scrub`) so that it paints before
  the account answers and holds when there is no account. `?theme=<id>`
  overrides it for one page. The old key `agent-harbor-theme` (dark or
  light) is read when `ui.theme` is unset.
- It is picked in the top bar's hamburger menu ([top-bar.md TOP-64](WebUI/top-bar.md):
  a submenu with a live preview of each theme), on the Settings page's
  General tab ([settings.md SET-51](WebUI/settings.md): the same list as a
  grid of preview cards) and in first-run onboarding (THM-9: the same grid).
  All are one component, `ThemeList`
  (`webui/app/src/components/common/ThemeList.tsx`, a `menu` and a `page`
  layout) reading and writing the one state (`useTheme`), so a choice in one
  is checked in the others at once; there is no second chooser and no select.
  They show the choice in effect: the saved one, unless the theme on screen is not the one
  it gives (the root was themed from outside the setting, e.g. `?theme=` or
  Storybook's toolbar), then the theme on screen, so a list never says
  "System" while another theme shows. "System (dark/light)" names the theme
  it shows now as its meta text ("→ Graphite", "→ Figma Clean"), and the
  hamburger menu's Theme row reads "System → Graphite".
- The document's head applies the device's copy before the first paint (an
  inline script, `themeBootScript`), so a page never flashes the default
  theme first. When the account's value differs (it was changed on another
  surface), the page changes to it once the account answers (THM-8b).
- Storybook: the toolbar's Theme item lists every theme and applies it to
  every story (the `theme` global, its values the ids; `dark` and `light`
  as before). The capture script takes the ids in `--themes`
  (`--themes fjord,daylight`, `both` = dark,light, `all` = every theme).

## THM-6 Contrast rules (every theme)

Checked for every theme by `webui/app/src/__tests__/theme-contrast.test.ts`
(WCAG 2 ratio, the tokens resolved as the cascade gives them):

- text (`--text-primary`, `-secondary`, `-muted`, `-heading`) >= 4.5:1 on the
  page, section, chrome, card, elevated, overlay, popup, hover and input surfaces; the
  brand as link text >= 4.5:1 on page, section, card and popup;
  `--text-inverse` on the brand fill and `--action-primary-text` on the main
  action's fill and its hover >= 4.5:1;
- status words (`--status-<state>-text`) >= 4.5:1 and status dots
  (`--status-<state>`) >= 3:1 on page, section, card, popup and hover;
- a status chip's word on its tint >= 4.5:1 over the page, section,
  chrome, card, elevated, popup and hover surfaces. The tint is the
  state's tone at `--status-tint` (9 %, one share for every theme and the
  UI kit's `--ah-tint`) over the surface, for both the `.chip-<state>`
  classes and the `bg-status-<state>-bg` utilities. The neutral chip
  (`.chip-neutral`) is its secondary text on its own 20 % tint of that text;
- status colours distinct (OKLab distance, L in 0–1): every pair of the six
  coloured states (active, queued, waiting, warning, error, success) and the
  two greys (paused, skipped) at least **0.08** apart — about where a 6 px
  dot or a chip's word still reads as a different colour beside the other;
  the brand against each of them, and success and waiting (which sit on the
  yellow-green axis that colour-vision deficiencies shorten), at least
  **0.10**. The two greys are not held apart from each other (their words
  and glyphs tell them apart);
- the muted text a grey: OKLab chroma at most **0.06**, so metadata never
  reads as a link;
- the command line's roles distinct: its argument colours (`--cmd-flag`,
  `-string`, `-path`, `-op`, `-var`, the redirection; the code's parameter, string,
  function, keyword and constant) at least **0.06** apart pairwise, and the
  string at least **0.08** from the command name's status colours
  (`--cmd-ok`, `-fail`, `-running`);
- UI boundaries (`--border-interactive`, `--border-popup`, the focus/brand
  ring `--brand-primary`) >= 3:1 on page, section, chrome, card, popup and
  input, and the control edge (`--border-interactive`) also on the hover
  fill (a control inside a hovered or selected row);
- the structural hairline (`--border-default`: cards, panels, tables,
  section rules; Design-System.md, "Borders") between 1.2:1 and 1.7:1 on the
  section and elevated fills: visible, and well under the control edge's
  3:1, so a container never reads as a control;
- a row divider (`--border-default`) >= 1.1:1 against the hover fill, so a
  hovered row keeps its rules;
- the diff rows (`--diff-add-bg`, `--diff-del-bg` over the section): every
  syntax colour and the primary and secondary text >= 4.5:1 on them, and
  each tint moves the section's colour at least **0.025** in the OKLab a/b
  plane, so an added row reads green, not grey or a neutral highlight;
- the question text >= 4.5:1 and its edge >= 3:1; the manager accent, the
  command line's and the code's syntax colours and the terminal's text
  > = 4.5:1 where they are drawn; the twelve lanes >= 3:1 on the section.

## THM-7 Token values

The key tokens of every theme (the full set: the theme's block in app.css).

| Token                    | `dark`        | `light`               | `nocturne`    | `fjord`       | `onyx`        | `solar-dark`  | `solar-light`        | `daylight`            | `graphite` | `charcoal` | `dusk`     |
| ------------------------ | ------------- | --------------------- | ------------- | ------------- | ------------- | ------------- | -------------------- | --------------------- | ---------- | ---------- | ---------- |
| `--surface-page`         | `#05070d`     | `#ffffff`             | `#1b1c24`     | `#242933`     | `#1b1e23`     | `#00212b`     | `#fdf6e3`            | `#ffffff`             | `#181818`  | `#1e1f22`  | `#1c2128`  |
| `--surface-section`      | `#111a2e`     | `#ffffff`             | `#282a36`     | `#2e3440`     | `#282c34`     | `#002b36`     | `#fdf6e3`            | `#ffffff`             | `#1f1f1f`  | `#2b2d30`  | `#22272e`  |
| `--surface-card`         | `#0a101f`     | `#f3f3f3`             | `#21222c`     | `#2a2f3a`     | `#21252b`     | `#002630`     | `#f6efdb`            | `#ffffff`             | `#1c1c1c`  | `#232427`  | `#22272e`  |
| `--surface-elevated`     | `#131b2e`     | `#f8fafc`             | `#2c2e3b`     | `#323845`     | `#2c313a`     | `#032f3b`     | `#fbf4e1`            | `#ffffff`             | `#252526`  | `#2f3134`  | `#2d333b`  |
| `--surface-popup`        | `#16213a`     | `#ffffff`             | `#2f3141`     | `#353c4a`     | `#2f343e`     | `#05333f`     | `#fffbf0`            | `#ffffff`             | `#262626`  | `#313337`  | `#2d333b`  |
| `--surface-hover`        | `#1a2542`     | `#f1f3f5`             | `#363949`     | `#3b4252`     | `#333842`     | `#073642`     | `#eee8d5`            | `#eef1f4`             | `#2a2d2e`  | `#393b40`  | `#333a43`  |
| `--surface-input`        | `#0e1628`     | `#ffffff`             | `#21222c`     | `#2a2f3a`     | `#21252b`     | `#002630`     | `#fffbf0`            | `#ffffff`             | `#313131`  | `#2b2d30`  | `#22272e`  |
| `--text-primary`         | `#f7f5fd`     | `#111827`             | `#f8f8f2`     | `#eceff4`     | `#d7dae0`     | `#eee8d5`     | `#073642`            | `#1f2328`             | `#cccccc`  | `#dfe1e5`  | `#adbac7`  |
| `--text-secondary`       | `#abaab1`     | `#4b5563`             | `#c8cad8`     | `#d8dee9`     | `#b4bac6`     | `#a9b7b7`     | `#3f5a62`            | `#424a53`             | `#b4b4b4`  | `#bcbec4`  | `#a3afbb`  |
| `--text-muted`           | `#8190b5`     | `#626b79`             | `#a4a8c0`     | `#a7b1c6`     | `#9ba2af`     | `#8fa1a3`     | `#53686f`            | `#59636e`             | `#9d9d9d`  | `#a4a7ae`  | `#9ca8b4`  |
| `--text-heading`         | `#f7f5fd`     | `#000000`             | `#ffffff`     | `#eceff4`     | `#e6e8ec`     | `#fdf6e3`     | `#002b36`            | `#1f2328`             | `#e7e7e7`  | `#f0f1f3`  | `#cdd9e5`  |
| `--text-inverse`         | `#05070d`     | `#ffffff`             | `#1b1c24`     | `#242933`     | `#1b1e23`     | `#002b36`     | `#fdf6e3`            | `#ffffff`             | `#141414`  | `#1e1f22`  | `#1c2128`  |
| `--border-default`       | `#243049`     | `#d9dfe8`             | `#44475a`     | `#434c5e`     | `#3a3f4b`     | `#0d4351`     | `#e4ddc8`            | `#d1d9e0`             | `#363636`  | `#43454a`  | `#3d444d`  |
| `--border-interactive`   | `#5f73a0`     | `#7f8a9c`             | `#7c87bb`     | `#8792ab`     | `#7a839b`     | `#5f7f87`     | `#74868a`            | `#818b98`             | `#808080`  | `#868a92`  | `#8492a0`  |
| `--border-popup`         | `#5a6e9a`     | `#7f8a9c`             | `#7f8ac0`     | `#8590a8`     | `#7a8396`     | `#6b8a91`     | `#74868a`            | `#818b98`             | `#8b8b8b`  | `#8c9099`  | `#8d9aa8`  |
| `--brand-primary`        | `#8ff5ff`     | `#1a66d9`             | `#bd93f9`     | `#88c0d0`     | `#61afef`     | `#6cb4ea`     | `#1b6aa6`            | `#0969da`             | `#4daafc`  | `#7aa7ff`  | `#6cb6ff`  |
| `--brand-hover`          | `#00deec`     | `#0044ff`             | `#ff79c6`     | `#8fbcbb`     | `#82c0f3`     | `#2aa198`     | `#155a8d`            | `#0550ae`             | `#73bcfd`  | `#99bbff`  | `#96d0ff`  |
| `--status-active`        | `#38bdf8`     | `#0891b2`             | `#8be9fd`     | `#58a3e6`     | `#47c6bf`     | `#268bd2`     | `#2888dd`            | `#054a9c`             | `#3cc6c0`  | `#3fc1c9`  | `#3fd0c6`  |
| `--status-queued`        | `#a78bfa`     | `#7c3aed`             | `#ff79c6`     | `#c895bf`     | `#c678dd`     | `#8d8adc`     | `#7a52b3`            | `#8250df`             | `#c586c0`  | `#c08af0`  | `#b083f0`  |
| `--status-waiting`       | `#fbbf24`     | `#b98000`             | `#f1fa8c`     | `#ebcb8b`     | `#e5c07b`     | `#b58900`     | `#977a00`            | `#9a6700`             | `#e2c08d`  | `#d6ae58`  | `#dbb02b`  |
| `--status-warning`       | `#fb923c`     | `#ea580c`             | `#ffb86c`     | `#e09868`     | `#d19a66`     | `#e7782f`     | `#b25a00`            | `#c55a00`             | `#f0883e`  | `#e08855`  | `#e0823d`  |
| `--status-error`         | `#ff716c`     | `#dc2626`             | `#ff5555`     | `#de6873`     | `#e06c75`     | `#e8504c`     | `#c8283a`            | `#d0213a`             | `#f14c4c`  | `#f75464`  | `#ef5f57`  |
| `--status-success`       | `#4ade80`     | `#15803d`             | `#50fa7b`     | `#a5bf84`     | `#98c379`     | `#5fa83c`     | `#3d7f2a`            | `#1a7f37`             | `#89d185`  | `#5fb865`  | `#57ab5a`  |
| `--status-paused`        | `#94a3b8`     | `#64748b`             | `#a2aacb`     | `#8a8f99`     | `#8b93a3`     | `#839496`     | `#6b7f86`            | `#6e7781`             | `#8f8f8f`  | `#90939a`  | `#8593a1`  |
| `--status-skipped`       | `#6b7280`     | `#7b8494`             | `#7c82a0`     | `#8792a8`     | `#7d8491`     | `#6c8188`     | `#7c878b`            | `#818b98`             | `#808080`  | `#8a8d95`  | `#7d8995`  |
| `--status-active-text`   | `#7dd3fc`     | `#075985`             | `#8be9fd`     | `#9ccbef`     | `#7fd3d6`     | `#6db5ec`     | `#175d91`            | `#054a9c`             | `#72d6d1`  | `#7ad3d8`  | `#6fdcd4`  |
| `--status-queued-text`   | `#c4b5fd`     | `#6d28d9`             | `#ff9fd5`     | `#dcb5d5`     | `#d7a0e8`     | `#a9adea`     | `#643f9c`            | `#6639ba`             | `#d7a6d3`  | `#d4b0f7`  | `#dcbdfb`  |
| `--status-waiting-text`  | `#fcd34d`     | `#855800`             | `#f1fa8c`     | `#ebcb8b`     | `#e5c07b`     | `#d9a92a`     | `#735d00`            | `#7d4e00`             | `#e2c08d`  | `#e0c07a`  | `#e3bd4a`  |
| `--status-warning-text`  | `#fdba74`     | `#a63c0c`             | `#ffc98f`     | `#e0a593`     | `#deb38b`     | `#f08d62`     | `#8f4700`            | `#953800`             | `#f5a56c`  | `#eaa47c`  | `#f69d50`  |
| `--status-error-text`    | `#fca5a5`     | `#b91c1c`             | `#ff8b8b`     | `#e6a0a6`     | `#ec9aa0`     | `#f58784`     | `#a81f30`            | `#a40e26`             | `#f48771`  | `#fa8a95`  | `#ff938a`  |
| `--status-success-text`  | `#86efac`     | `#166534`             | `#8bf9a5`     | `#bcd3a8`     | `#b4d59c`     | `#8ccf6a`     | `#2f6620`            | `#116329`             | `#a9dfa6`  | `#8ccf90`  | `#8ddb8c`  |
| `--status-paused-text`   | `#cbd5e1`     | `#475569`             | `#c8cde0`     | `#c6c9cf`     | `#bcc2cd`     | `#a9b7b7`     | `#4f6369`            | `#57606a`             | `#bdbdbd`  | `#bcbec4`  | `#adbac7`  |
| `--status-skipped-text`  | `#9ca3af`     | `#575f6c`             | `#a6abc4`     | `#a9b2c4`     | `#a4aab6`     | `#93a1a1`     | `#57696f`            | `#59636e`             | `#a8a8a8`  | `#a4a7ae`  | `#9ca8b4`  |
| `--question-fg`          | `#fcd34d`     | `#92400e`             | `#ffc98f`     | `#ebcb8b`     | `#e5c07b`     | `#d9a92a`     | `#6e5200`            | `#7d4e00`             | `#e2c08d`  | `#e0c07a`  | `#e3bd4a`  |
| `--manager-accent`       | `#c084fc`     | `#7e22ce`             | `#d6acff`     | `#c9a5c2`     | `#d293e5`     | `#ec7fa8`     | `#5c61b8`            | `#8250df`             | `#d7a6d3`  | `#c9adf8`  | `#dcbdfb`  |
| `--cmd-op`               | `#c084fc`     | `#7e22ce`             | `#ff79c6`     | `#deb9d7`     | `#db8cf3`     | `#94a717`     | `#576800`            | `#c9182b`             | `#c586c0`  | `#dc9fd3`  | `#ff938a`  |
| `--cmd-string`           | `#5eead4`     | `#116f75`             | `#f1fa8c`     | `#7cd3bd`     | `#56b6c2`     | `#35ada2`     | `#006e68`            | `#0a3069`             | `#ce9178`  | `#dba386`  | `#96d0ff`  |
| `--cmd-path`             | `#60a5fa`     | `#1d4ed8`             | `#8be9fd`     | `#95cddd`     | `#61afef`     | `#4aa3e3`     | `#1666a2`            | `#8041d6`             | `#9cdcfe`  | `#70b6f7`  | `#6cb6ff`  |
| `--surface-chrome`       | = section     | = section             | = section     | = section     | = section     | = section     | `#f6efdb`            | `#f6f8fa`             | = section  | = section  | = section  |
| `--action-primary`       | = brand       | = brand               | = brand       | = brand       | = brand       | = brand       | = brand              | `#1f883d`             | `#0078d4`  | `#2e6ce6`  | `#347d39`  |
| `--action-primary-hover` | = brand hover | = brand hover         | = brand hover | = brand hover | = brand hover | = brand hover | = brand hover        | `#1a7f37`             | `#026ec1`  | `#2862d9`  | `#2f7535`  |
| `--modal-backdrop`       | black 60 %    | `rgb(15 23 42 / 0.5)` | black 60 %    | black 60 %    | black 60 %    | black 60 %    | `rgb(0 43 54 / 0.5)` | `rgb(31 35 40 / 0.5)` | black 60 % | black 60 % | black 60 % |
| `--terminal-bg`          | `#0b1222`     | `#151a24`             | `#1e1f29`     | `#272c36`     | `#1e2127`     | `#002430`     | `#002b36`            | `#161b22`             | `#181818`  | `#1e1f22`  | `#1c2128`  |
| `--terminal-fg`          | `#e6e9f2`     | `#e6e9f2`             | `#f8f8f2`     | `#e5e9f0`     | `#d7dae0`     | `#e6e0cd`     | `#eee8d5`            | `#e6edf3`             | `#cccccc`  | `#dfe1e5`  | `#adbac7`  |

## THM-8 The theme is an account preference

> The operator, 2026-11-25: "I think we should ask the user to pick the
> theme during the onboarding experience (see the spec and the
> imlementation in Electron). The agent-harbor.com web-site can have a
> subset of the onboarding experience that includes the theme pick. A
> theme choice is one surface is remembered for the account and
> automatically chosen in the other surfaces."

The surfaces are the WebUI in a browser (a local hub, a self-hosted hub,
the hosted app at agent-harbor.com), the Desktop App (its main window is the
WebUI of the configured hub, [Agent-Harbor-GUI.md DAPP-AREQ3](../Agent-Harbor-GUI.md))
and the Desktop App's onboarding wizard
([User-Onboarding.md](../User-Onboarding.md) § GUI Onboarding).

- **THM-8a Storage.** The account's value is the `theme` field of the
  user's preferences, `GET`/`PUT /api/v1/user/preferences`
  ([REST-Service/API.md](../REST-Service/API.md#user-preferences), already
  built: per user on a multi-user hub, merge semantics on `PUT`). Its
  value is a `ui.theme` value: `system` or a theme id of THM-1. A client
  writes only `{ "theme": "<value>" }`, never the other fields. On a
  hosted or self-hosted multi-user hub that document is the account's. On a
  local single-user hub it is the machine's file
  (`~/.config/agent-harbor/preferences.json`) until the hub mirrors it to
  the signed-in account (☐ planned, [API.md § User Preferences](../REST-Service/API.md#user-preferences),
  "Account mirror of `theme`"); until then the value is shared by every
  surface of that machine (browser WebUI, Desktop App, wizard) and by the
  account's surfaces on the hub that holds the account.
- **THM-8b Precedence.** What a page shows, first match wins:
  1. `?theme=<id>` in the URL: for that page only, never saved, and the
     page does not sync while it is there (stories, captures, a shared
     link).
  2. A change this device made under the signed-in account that the
     account has not received yet (the pending mark, THM-8d): the device's
     copy, which is sent first. A mark made under another account is
     dropped unsent.
  3. The account's value, when the hub answers with a value this client
     knows. It wins over the device's copy, so signing in (which loads the
     app) or opening another surface shows the theme chosen elsewhere.
  4. The device's copy (`ah.ui.theme`): the account's last known value or
     a choice made with no account.
  5. `system`.
     A value the client does not know (a theme added by a newer release) is
     treated as unset for display, and is never overwritten except by the
     user's own new choice.
- **THM-8c When it syncs.** The app reads the account's value when it
  starts (every full load, so after a sign-in too) and again when the page
  becomes visible after at least 60 s since the last read (a choice made on
  another device shows when the user comes back). There is no polling and
  no push. The read is capped at 5 s; a read that has not answered by then
  counts as failed for that sync.
- **THM-8d Writes.** Every choice, in any `ThemeList` (menu, Settings,
  onboarding), applies at once, saves the device's copy, marks it pending
  (`ah.ui.theme.pending`, naming the account the choice was made under: the
  hub and the signed-in user's id, or the hub alone where it has no users)
  and writes the account's value. The answer
  decides the mark: a success clears it; "no account preferences here" (HTTP
  401, 403, 404, 405 or 501: not signed in, or a hub without the endpoint)
  clears it too and the page stops calling the endpoint until it is loaded
  again (local only); a failure without an answer (offline, a timeout,
  5xx) keeps it, and the next sync (THM-8c) sends the device's copy before
  reading. Writes are sent in order; the last choice is the one that stays.
- **THM-8e Seeding.** When the account has no value and the device holds a
  choice of its own (a saved `ah.ui.theme`, e.g. picked before this
  preference existed), the sync writes it to the account once. A device
  that never chose anything writes nothing: `system` is the default on
  both sides.
- **THM-8f No errors.** The theme is cosmetic. No failure of the read or
  the write is shown (no toast, no banner, no console error); the page
  keeps the device's copy. Where the endpoint does not exist yet (an older
  hub, the mock server), the theme behaves exactly as before this
  preference: local only.
- **THM-8g `system` is a value.** `system` is stored in the account like
  any id. Each device resolves it by its own `prefers-color-scheme`, so
  "follow each device's dark/light setting" is the way to have different
  themes on a dark laptop and a light desktop.
- **THM-8h No per-device override.** There is one value per account. A
  device does not keep a choice of its own apart from the account's (the
  operator asked for a choice to be "automatically chosen in the other
  surfaces"; a per-device override would make that false without the user
  noticing which device holds what). `system` (THM-8g) covers the common
  reason for one, and `?theme=` covers a single page.
- **THM-8i Signing out.** The device keeps its copy; nothing is cleared.
  The next account to sign in on the device wins (THM-8b, 3): a pending
  mark made under the previous account is never sent to it (THM-8b, 2).
- **THM-8j The TUI.** By default the TUI follows the account's `theme`
  ([TUI-Color-Theme.md → TCT-AREQ3](../TUI-Color-Theme.md#tct-areq3-the-tui-follows-the-accounts-theme-in-true-colour-by-default)):
  it paints the same theme as the GUI in true colour, the terminal's
  background included. The `[tui]` `theme` setting overrides it for the TUI
  only, with any of the TUI's named themes, `terminal` (the terminal's own
  palette) or a TOML file
  ([TCT-AREQ1](../TUI-Color-Theme.md#tct-areq1-themes-are-chosen-by-name-or-by-file)).
  The TUI reads the account's `theme` and never writes it; `ah onboard` (the
  TUI wizard) has no theme step.
- **THM-8k Implementation.** The rules above are not the theme's own: they
  are `webui/app/src/lib/account-preference-sync.ts`, generic over a `ui.*`
  setting (`createAccountPreferenceSync<T>`: a service that reads and writes
  the setting's account field, the device's copy and pending mark, a parser
  that knows the setting's values). `theme-account-sync.ts` is the theme's
  instance (field `theme`, values `system` and THM-1's ids); the live
  service calls the REST client, the stand-in
  (`webui/app/src/stand-ins/theme-preference.ts`) keeps the value in
  memory and can answer "unavailable" or fail. `ThemeProvider` starts the
  theme's sync when the app gives it a service (`app.tsx`); without one
  (Storybook, tests) the theme is local only, as before.
- **THM-8l Every `ui.*` account preference syncs the same way.** The
  operator, 2026-11-25: "The use of animations should be controlled by a
  configuraton value everywhere", which the design campaign makes the
  personal setting `ui.motion` (System/On/Off), with its speed knob
  `ui.motionSpeed` (Slow/Normal/Fast; operator, 2026-11-25: "We can also
  have a knob for animation speed I guess"). Both are account preferences
  by the same rules, THM-8a to THM-8i word for word with "motion" (or
  "motion speed") for "theme": their account fields are `motion` (`system`,
  `on`, `off`) and `motion_speed` (`slow`, `normal`, `fast`), kept by the
  server as opaque strings it checks only for shape, so a new value needs no
  server change ([API.md § User Preferences](../REST-Service/API.md#user-preferences));
  their device copies are `ah.ui.motion` and `ah.ui.motionSpeed`, their
  pending marks `ah.ui.motion.pending` and `ah.ui.motionSpeed.pending`;
  `?motion=` / `?motionSpeed=` pins that setting on a page; and `system`
  follows each device's `prefers-reduced-motion`. The list of such
  settings and their fields is one table, `ACCOUNT_UI_PREFERENCE_FIELDS`
  (`ui.theme` → `theme`, `ui.motion` → `motion`, `ui.motionSpeed` →
  `motion_speed`). `ThemeProvider` starts their sync
  (`webui/app/src/lib/motion-account-sync.ts`) as it does the theme's, with
  `createLiveAccountPreferenceService(client, 'ui.motion')` and
  `createLiveAccountPreferenceService(client, 'ui.motionSpeed')`; the
  account's value is shown through the motion helper's `setMotionSetting`
  / `setMotionSpeed` (`{ fromAccount: true }`: saved on the device, not
  written back), and each choice the user makes (`onMotionChoice`) is
  written to the account. Until a hub keeps these fields, they read as
  unset and the write is dropped by the server, so the settings are local
  only there (THM-8f), with no error. Another `ui.*` setting becomes an
  account preference by a row in that table, a field on the server and the
  same wiring; the per-device settings (`ui.sidebar.*`,
  `ui.activity.verbosity`, `ui.timeline.scrub`) stay on the device.

## THM-9 The theme step of first-run onboarding

The user picks the theme while onboarding, on every surface that has a
first-run flow:

- the Desktop App's wizard: the **Theme** step, after Connect Account and
  before Run Modes ([User-Onboarding.md § Step 3: Theme](../User-Onboarding.md#step-3-theme));
- the hosted app at agent-harbor.com: the subset of onboarding it has
  (sign-up, the organization wizard, then the theme step at `/welcome`,
  [Website-Design-Brief.md](Website-Design-Brief.md) § Onboarding subset);
- the local WebUI's first run: ☐ planned, `ah webui` opening `/welcome`
  after its first-run wizard ([User-Onboarding.md § Automatic Desktop App & WebUI Trigger](../User-Onboarding.md#automatic-desktop-app--webui-trigger)).

The step is one component, `OnboardingThemeStep`
(`webui/app/src/components/onboarding/OnboardingThemeStep.tsx`), on every
surface:

- **THM-9a Content.** A heading "Choose a theme" (`--text-heading`, 20 px
  / 600), one line of description, then `ThemeList` in its `page` layout
  (the grid of preview cards of [settings.md SET-51](WebUI/settings.md),
  named "Theme", test ids `onboarding-theme-<value>`), then one muted
  line saying where it can be changed later. The description says where
  the choice goes: "We'll use it everywhere you sign in to Agent Harbor."
  when the account holds it, "Saved on this computer." when there is no
  account (not signed in, or a hub without the endpoint). There is no
  second chooser, no select and no preview of its own: the page itself
  takes the theme at once, as in Settings, so the step is its own
  preview.
- **THM-9b Default selection.** The theme in effect (THM-8b): the
  account's value, or `system` on a fresh device, which shows Graphite on a
  dark OS (THM-5a). A user who leaves the step without choosing (closes the
  wizard, leaves `/welcome`) keeps `system`, so Graphite on a dark OS.
- **THM-9c Actions.** The host draws them: "Continue" (primary) and, in
  the wizard, "Back" (secondary). "Continue" writes the selection to the
  account even when it is the untouched default, so the step is not asked
  again on any surface (THM-9d). There is no "Skip": `system` is a choice
  like any other and costs one click.
- **THM-9d When it is asked.** Only when the account has no theme yet. If
  the account already has one (chosen on another surface), the step is
  skipped and that theme is in effect: the wizard leaves the step out of
  its plan ("Step X of Y" does not count it), and `/welcome` goes straight
  to its `next`. When the hub cannot say (no endpoint, no account), the
  step is asked.
- **THM-9e Layout.** The grid fills the column (190 px cards, 12 px gaps;
  three per row in a column of 594 px or more, two from 392 px, one below); in a narrow
  window (below 640 px) the buttons are full width and stack, the
  primary first. The whole step scrolls inside its host; the actions stay
  at the end of the content, not pinned.
- **THM-9f Stories.** The `/welcome` page in `Pages/Welcome`, its View over
  its ViewModel (WTA-AREQ10): `Hosted` (the account has no theme yet),
  `LocalOnly` (a hub that keeps no preferences) and `Narrow` (a phone
  viewport), each under every theme of the toolbar (dark and light
  captured). The step has no component stories of its own.
