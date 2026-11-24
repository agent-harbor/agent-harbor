<!-- cspell:words appreaciate consisten billingpage browserprofilemanager configurationpanel credentialsmanager customerspage departmentconnectors executorfleetpage executorspage fleetdashboard marketplaceframework memberstable orgconfigeditorpage settingspage subscriptionpage uncopied usagepage -->

# Portal, admin fleet and marketplace (PORT)

Prefix `PORT`. Review groups: `secondary-pages`, `states-portal`,
`states-marketplace`, `popups` (the create/revoke modals), `themes`,
`components` (tables, badges). Inherits
[WebUI-Design-Brief.md](../WebUI-Design-Brief.md) and the shared controls of
[settings.md §2.1–§2.3](settings.md#21-the-secondary-page-frame-shared-by-every-secondary-brief)
(`SET-1` to `SET-35`). The account-limits page is in
[settings.md §2.8](settings.md#28-account-limits-dashboard-portalaccount-limits).

Surfaces (code checked 2026-11-21):

| Surface                       | Code                                            | Routed at                                   | Storybook title                                                                  |
| ----------------------------- | ----------------------------------------------- | ------------------------------------------- | -------------------------------------------------------------------------------- |
| Portal shell                  | `routes/portal.tsx`, `lib/nav-registry.ts`      | `/portal/*`                                 | `Pages/Portal API Keys`, `Pages` (`pages--portal-*`)                             |
| API keys                      | `PortalApiKeyManager`                           | `/portal/api-keys`                          | `Pages/Portal API Keys`                                                          |
| Credentials & sessions        | `CredentialsManager`                            | `/portal/credentials`                       | `Components/Portal/CredentialsManager`                                           |
| Browser profiles              | `BrowserProfileManager`                         | not routed                                  | `Components/Portal/BrowserProfileManager`                                        |
| Configuration panel           | `ConfigurationPanel`                            | not routed                                  | `Portal/ConfigurationPanel`                                                      |
| Fleet dashboard               | `components/admin/FleetDashboard`               | not routed                                  | `Admin/FleetDashboard`                                                           |
| Admin shell                   | `routes/admin.tsx` (hosted only)                | `/admin/*`                                  | `Pages` (`pages--admin-*`)                                                       |
| Marketplace (OSS framework)   | `MarketplaceFramework`                          | `/marketplace` (tab), `/portal/marketplace` | `Components/Marketplace/MarketplaceFramework`                                    |
| Department connectors         | `DepartmentConnectors`, `ConnectorProposalCard` | `/marketplace` (tab)                        | `Components/Marketplace/DepartmentConnectors`                                    |
| Hosted portal and admin pages | `platform/src/*`                                | hosted                                      | `Platform/Portal/*`, `Platform/Admin/*`, `Platform/Settings/*` (consistency set) |

**Electron/Tray Icon** (`Electron/Tray Icon`, 16 stories) is the desktop
tray/menu-bar glyph, not a WebUI page: out of scope for this brief and the
`secondary-pages` group (it belongs with the Electron app's brief).

Specs: [portal navigation](../../WebUI-PRD.md#portal-navigation-from-the-home-screen),
[Platform-Commercial §3.8 API keys](../../../platform/specs/Platform-Commercial.md#38-api-keys-portalapi-keys--existing-enhance),
[Credential-Automation → Credentials & Sessions page](../../Credential-Automation.md#credentials--sessions-page-webui--tui),
[Extensions-Marketplace-WebUI](../../Extensions-Marketplace-WebUI.md)
([browse](../../Extensions-Marketplace-WebUI.md#marketplace-browse--search),
[detail](../../Extensions-Marketplace-WebUI.md#extension-detail),
[install + enable](../../Extensions-Marketplace-WebUI.md#install--enable-flow),
[options form](../../Extensions-Marketplace-WebUI.md#per-extension-options-editor--the-schema-driven-form),
[OSS vs commercial](../../Extensions-Marketplace-WebUI.md#oss-vs-commercial-boundary)),
[Department-SaaS-Connectors → WebUI surface](../../Department-SaaS-Connectors.md#webui-surface).
No spec describes the configuration panel or the fleet dashboard (audit).

## 1. Purpose and top workflows

Users: the operator managing their own hub's credentials and keys; on a
hosted deployment, organization admins.

1. **Find a portal page** from the home screen or the portal nav, in one
   click, with the current page obvious.
2. **Create an API key, copy it once, revoke an old one**, never losing a key
   by accident.
3. **See which credentials need attention** (expiring, critical) per agent
   and executor, and act (Refresh, Verify, Rotate, Share, Delete, Use reset).
4. **Manage browser profiles** used for credential automation: add, check
   status, re-login, delete.
5. **Inspect and override configuration** values with their source.
6. **Browse and install Extras**, choose a scope; review department
   connectors and approve or reject held tool calls.
7. **Watch the multi-OS fleet** (leader/follower hosts, sync state).

## 2. Elements and states

### 2.1 Portal and admin shell

Decision (the operator, 2026-11-24): "I don't really appreaciate the fact the
the portal pages look quite different. I can live with it, but if there is a
way to make the design more consisten, I'm all for it." The Portal and Admin
areas therefore have no shell of their own: they render in the app's frame,
like Settings, Arena, Leaderboard and the dashboard. This replaces the
former 256 px left-nav shell (its brand header, teal mark, "Back to Agent
Harbor" link and mobile menu button are gone).

- **PORT-1 Frame.** `/portal/*` and `/admin/*` render in `AppShell`
  (`components/layout/AppShell.tsx`, the same shell `routes/(app).tsx`
  renders): the shell's one top bar (`Navbar` on `PageTopBar`) with the
  hamburger menu, the workspace crumb and the page's title, the status bar,
  and the window-controls safe area (WUI-SH-9). The admin area keeps its
  guards outside the frame (`HostedOnlyRoute`, `HostedAuthGate
requireAdmin`); the portal keeps `HostedAuthGate`.
- **PORT-2 Title.** The current section's name (the nav-registry entry: "API
  Keys", "Tenants") is the top bar's title and the page's one `h1`. A page's
  own heading in the content is an `h2` that says what the page is for
  ("Your API keys", "Tenant overview", "Security and admin events"), never
  the top bar's title again word for word.
- **PORT-3 Section tabs.** Below the top bar, the same header as Settings,
  Arena and Leaderboard (SET-1): the area's label ("Portal", "Admin") as the
  12 px uppercase `--text-secondary` `h2`, then a row of the app's underline
  tabs (`.tab`), one link per nav-registry item filtered by capability, the
  current one with `aria-current="page"` (brand underline, heading text). A
  titled section (Organization, Billing, Compute, Platform) follows a 1 px
  × 16 px `--border-interactive` divider with 12 px on both sides and its
  title as an eyebrow: 11 px semibold uppercase `--text-muted` with letter
  spacing, not selectable, never underlined, so it cannot read as a tab. No
  label repeats in the row: the invoices page is the Billing group's
  "Invoices" tab, and the org roster is "Members" next to "Teams". One component,
  `SectionTabsPage` (`components/layout/SectionTabsPage.tsx`), renders both
  areas; no icon per item, no area-specific accent colour.
- **PORT-4 Narrow.** The tab row scrolls horizontally when it does not fit;
  no drawer and no menu button (the app menu stays in the top bar).
- **PORT-5 Content.** The page scrolls below the tabs with `p-6`
  (`#portal-main` / `#admin-main`), its header per SET-2 with an `h2`. The
  width is SET-3's, for the whole secondary family (Settings, Arena, Portal,
  Admin, Org): left-aligned at the 24 px gutter, never centred; forms and
  notices (Support, Settings, a no-organization notice) in a `max-w-2xl`
  column, reading surfaces (Arena) at most `max-w-6xl`, and tables and
  dashboards at the full content width.
  Stories render the same pieces: `stories/portal-admin-layouts.tsx` is
  `AppPageFrame` around `SectionTabsPage` with the hosted nav-registry items
  (the route's `<A>` links; a story names its current section).
- **PORT-6 Alignment with the app.** Crossing from `/settings` to
  `/portal/credentials` changes only the content: the same top bar, header
  pattern, tabs, status bar, fonts and tokens (side-by-side check in
  `secondary-pages`). The Org & Heartbeat view (`/org-chart`) is in the same
  frame; its stories (`Pages/Org Chart`) render in `AppPageFrame`.

### 2.2 API keys (`Pages/Portal API Keys`)

- **PORT-10 Header row.** Section title "Your API keys" (16 px 600) with a
  one-line description (≤ 75 ch) and a primary "Create key" button right
  (SET-20; today `text-black` plus a cyan glow shadow: no glow, label
  `--text-inverse`).
- **PORT-11 Table.** Columns Key (prefix in mono code chip + description),
  Created, Last used, Expires, Status, actions; header per SET-30 (today
  `px-6` cells and `--text-muted` headers: tighten to SET-31 padding and
  `--text-secondary`); dates relative with absolute on hover; status per
  SET-32 (Active / Expiring / Revoked as dot + word; today
  `bg-green-900/30 text-green-400` pills fail in light).
- **PORT-12 Revoked rows.** Dimmed via `--text-secondary` and a "Revoked"
  status, not a different row background that reads as selection.
- **PORT-13 Row action.** "Revoke" as a danger ghost button visible at rest,
  24 px tall minimum, with the key's name in its accessible name.
- **PORT-14 Create modal.** Shared popup surface (WUI-AREQ2) at 448 px,
  modal backdrop 50–60 % with blur ≤ 4 px, `role="dialog"`, `aria-modal`,
  focus trapped and returned, Escape closes; title 18 px; labelled fields
  (Description optional, Expires in days with helper "Leave empty for a
  non-expiring key"); Cancel (secondary) and Create (primary, busy "Creating…")
  right-aligned at 36 px.
- **PORT-15 Key-created modal.** The full key in a read-only mono field with a
  Copy button (SET-24), a warning banner (SET-8 warning) "Copy this key now.
  You won't be able to see it again.", and a Done button. Closing without
  copying asks in an in-app confirm step (not `window.confirm`, which the
  component uses today).
- **PORT-16 Revoke modal.** Danger confirmation: title "Revoke API key",
  the key's prefix and description named, consequence in one sentence, Cancel
  and a danger "Revoke key" button (busy "Revoking…").
- **PORT-17 States.** Loading (skeleton rows), empty (SET-6: icon, "No API
  keys", "Create an API key to enable programmatic access.", primary action),
  error banner with dismiss (SET-8). The spec's per-key plan, rate limit and
  7-day usage columns are not built (audit only).

### 2.3 Credentials & sessions (`Components/Portal/CredentialsManager`)

- **PORT-20 Header.** Title "Credentials & sessions" (sans, per SET-2 level
  of a section) and description; the view tabs Credentials / 2FA Factors /
  Browser Sessions & Profiles as SET-34 tabs or a segmented control (SET-19),
  not 12 px pill buttons with `role="tab"` and no panel linkage.
- **PORT-21 Per-agent group.** A bordered group per agent (one level): header
  row 44 px with agent icon, agent name (14 px 500), account (13 px
  secondary), a plan chip (SET-35; today `text-[10px]` uppercase muted: fails
  the 11 px floor and contrast), the limits-summary badge linking to the
  Account limits row (AL7), and the group actions (Refresh now, Verify,
  Rotate, Share, Delete) as compact secondary/ghost buttons; Delete is danger
  and separated; more than four actions collapse into a "More" menu at
  < 1280 px.
- **PORT-22 Executor matrix.** A table per group: executor, urgency, expiry,
  last refresh (+ source), health; urgency per SET-32 (ok / warning /
  critical with words; the `bg-green-500/10 text-green-400` badges fail in
  light); expiry relative with absolute on hover.
- **PORT-23 Planner and resets.** The recommendation as an info banner
  (SET-8) and the available resets with a "Use reset" action.
- **PORT-24 2FA Factors.** Per account: factor rows (kind, label, health;
  never a seed or code), Remove (danger ghost), Enroll form (two labelled
  selects + button at one height), the autonomy-level control as a segmented
  control (HumanAlways / StoredFactors) with helper text. Empty: "No factors
  enrolled." per SET-6 compact.
- **PORT-25 Browser sessions.** Migratability verdict as a badge with a word
  (Migratable / Device-bound / Unknown), provenance, actions (Capture,
  Import, Sync, Re-login). Empty: "No browser session captured."
- **PORT-26 States.** Empty (SET-6; today `opacity-60` on `--text-muted`:
  < 2:1), needs-attention (critical rows first, a summary line "2 accounts need
  attention"), loading, sign-in-required notice (as Account limits SET-86).

### 2.4 Browser profiles (`Components/Portal/BrowserProfileManager`)

- **PORT-30 Header.** Title (sans), description, "Add profile" primary
  button.
- **PORT-31 Add form.** Inline panel (one bordered level) with labelled
  fields: agent type select, profile name (example "Work account"), login URL
  (example "https://…", `type="url"`, validation per SET-13), Add (primary)
  and Cancel (secondary) at one height; the form pushes the table down
  without overlap.
- **PORT-32 Table.** Grouped by agent type (group header row 32 px,
  `--text-secondary` 12 px 600); columns name, status (dot + word: Authenticated
  / Expired / Unknown; the `green-400` / `red-400` palette fails in light),
  last checked, actions (Check, Log in, Delete). Delete asks for an inline
  confirmation (the second click turns the button into a filled danger
  "Confirm delete"; today `bg-red-500/20 text-red-300`, which fails in
  light).
- **PORT-33 States.** Empty (SET-6 with Add), all authenticated, with
  expired (expired rows sorted first with a "Log in" primary action), add
  form open.

### 2.5 Configuration panel (`Portal/ConfigurationPanel`)

- **PORT-40 Search.** A search input (SET-10/11) with a leading 16 px icon
  and a clear button, full width of the panel, filtering live; a result count
  ("12 of 140 keys").
- **PORT-41 Sections.** Collapsible section headers (14 px 600, count chip)
  grouping keys.
- **PORT-42 Rows.** Key in mono 13 px `--text-primary` (≤ 280 px, truncated
  with tooltip), description 12 px `--text-secondary` (not `text-[10px]
text-muted`), value (mono 13 px) as a click-to-edit control that looks
  editable (dotted underline or a pencil on hover **and** focus), source
  badge (default / user / repo / admin-enforced as SET-35 chips with words;
  `text-[10px]` today), lock icon with "Admin-enforced" for read-only values
  (SET-23). Row 40–48 px.
- **PORT-43 Editing.** Inline input or select at SET-10 compact height on the
  shared input surface (not `bg-black/20 border-cyan-400/30`), Save and
  Cancel as 24 px icon buttons with names (today a green ✓ text and a muted
  ×), Enter saves, Escape cancels, an error under the field per SET-13 (12
  px, not 10 px).
- **PORT-44 Reset to default.** Visible at rest for overridden values (or on
  row focus as well as hover); today `opacity-0 group-hover:opacity-100`
  hides it from keyboard and touch users.
- **PORT-45 States.** Default, filtered (matches highlighted), read-only
  (every row locked, a banner saying why), enum values (select), no results
  ("No keys match "…"" per SET-6 compact).

### 2.6 Fleet dashboard (`Admin/FleetDashboard`)

- **PORT-50 Sync banner.** Full-width banner per SET-8 (synced: success;
  syncing: info with a spinner that stops under reduced motion; error: error),
  with the active-tests count.
- **PORT-51 Health summary.** "Fleet health" label and counts with dots and
  words (online / syncing / offline / error) in `--status-*` tokens (today
  `emerald-400`, `amber-400`, `red-400`: fail in light), text
  `--text-secondary`, not `--text-muted`.
- **PORT-52 Topology.** The leader host card on top, a 24 px connector line
  in `--border-default`, follower cards in a grid (1 column < 640 px, 2 at
  ≥ 640, 3 at ≥ 1280, 4 at ≥ 1600); cards equal height, 12–16 px padding.
- **PORT-53 Host card.** OS icon (20 px, ≥ 3:1, accessible name), hostname
  (14 px 500, truncate with tooltip), role badge (leader / follower), OS and
  version (12 px secondary), current task (12 px, brand tone ≥ 4.5:1, not
  `cyan-400/70`), last seen relative, status dot + word right-aligned. If the
  card is a button, it has hover, focus and an accessible name; if not, no
  hover change.
- **PORT-54 States.** Healthy, partially offline (offline cards dimmed with
  the word, not only opacity), syncing, single host (no connector, no empty
  grid).

### 2.7 Marketplace (`Components/Marketplace/*`)

- **PORT-60 Page header.** "Marketplace" `h1` (SET-2), the install-scope
  select and a "Reload catalog" secondary button in the header row at 32 px;
  the `/marketplace` tabs (Extras / Department connectors) per SET-34.
- **PORT-61 Catalog cards.** A responsive grid (1 col < 768, 2 at ≥ 768, 3 at
  ≥ 1280, 4 at ≥ 1600 px of content), cards equal height, 16 px padding: title
  (14–16 px 600), version (12 px mono secondary), description (13 px, 2–3
  lines clamped), tier badge and capability chips (SET-35: 11–12 px, ≥ 4.5:1;
  the `text-accent` chip must be a defined token), and the primary CTA at
  the card bottom (Install; "Installed" as a check + word, not a disabled
  primary button; a paid Extra's CTA is the purchase flow or an upgrade
  note).
- **PORT-62 Capability approval.** Installing shows the declared MCP servers,
  credential scopes and egress hosts in a modal (shared popup surface) before
  confirming (spec, install + enable); states loading / error fail-closed.
- **PORT-63 Effective defaults.** Chips per SET-35; "None" in
  `--text-secondary`.
- **PORT-64 States.** Loading (skeleton cards, not one "Loading catalog…"
  line), empty ("No Extras offered" per SET-6), error with Retry (SET-8),
  with installed.
- **PORT-65 Department connectors.** Grouped by department (group heading 14
  px 600 with count), connector cards: title, `--with <name>` in mono 12 px,
  credential health badge with a word (Healthy / Needs setup / Unavailable;
  `bg-red-400/15 text-red-400` fails in light), access-policy mode, egress
  hosts and tool tiers as chip lists (12 px; `text-[11px]` mono is the floor
  for mono chips only); preset cards; the proposal queue with a state filter
  select.
- **PORT-66 Proposal card.** Title, session, required authority badge, the API
  parameters as a two-column mono table (12 px, keys secondary, values
  primary, wrapping long values), spend envelope and approval route lists,
  decision area: "Approve & Execute" (primary) and "Reject with feedback"
  (danger secondary). Approve asks to confirm with an optional note; Reject
  requires feedback (labelled textarea, error if empty per SET-13); busy and
  error states; the receipt after execution (`pre` capped at 160 px with its
  own scroll). Amber warnings (`text-amber-400`) and cyan route chips
  (`text-cyan-300`) move to tokens with ≥ 4.5:1 in both themes; `text-[10px]`
  chips go to 11–12 px.
- **PORT-67 Connector states.** Loaded, empty, with problems, credential
  status unavailable, proposals unavailable, decision refused (error banner
  inside the card), catalog error, loading.

### 2.8 Hosted portal and admin pages (consistency set)

`Platform/Portal/*` (Billing, Executors, Marketplace, Settings, Subscription,
Team management, Members table, Usage), `Platform/Admin/*` (Customers,
Customer detail, Executor fleet, Revenue, Breakage groups) and
`Platform/Settings/*` follow
[Platform-Design-Brief.md](../Platform-Design-Brief.md) and live in the
platform repository. They render in the portal frame (§2.1) and should share
SET-1–SET-35.

- **PORT-80** A reviewer lists every divergence from SET-10–SET-35 (control
  heights, table header style, badge shape, status tones in light, modal
  surface) on the representative stories in §9; findings go to the platform
  owner.

## 3. Layout and density

- **PORT-90 900 px.** Nav visible (≥ 768 px), content 644 px − 48 px
  padding: tables collapse low-priority columns (API keys: Expires; matrix:
  last refresh source) or scroll in their frame (SET-33); card grids one
  column; header rows wrap their actions under the title.
- **PORT-91 1280 px.** Content ~1024 px: API keys table without scroll;
  credentials group actions on one line; marketplace grid 3 columns.
- **PORT-92 1600 / 1920 px.** Tables cap at ~1280 px content width unless
  they have ≥ 7 columns; card grids add columns rather than stretching cards
  beyond ~420 px; forms (add profile, create key) stay ≤ 720 px.
- **PORT-93 Vertical economy.** Table rows 40–44 px; credential group header
  ≤ 48 px; host cards ≤ 96 px; the API keys page shows 10 keys above the fold
  at 1000 px height.
- **PORT-94 Alignment.** Page title, section headings, table left edges and
  the first column share the content gutter; modal buttons right-aligned.

## 4. Typography

- **PORT-100** Sans for every heading, label, nav item and button; mono only
  for keys, key prefixes, config keys and values, hostnames, parameters,
  `--with` names (today the portal title, the component headings
  "Credentials & Sessions", "Browser Profiles", "Notification Channels" and
  the proposal titles are mono).
- **PORT-101** Sizes per SET-111; floor 11 px for mono chips only, 12 px for
  any prose, helper or error; table header 11–12 px.

## 5. Colour and contrast

- **PORT-110** Tokens only; the component files' hard-coded palettes
  (`green-400/500`, `red-300/400/500`, `yellow-400`, `amber-400`,
  `emerald-400`, `cyan-300/400`, `gray-*`, `white/[0.02]`, `bg-black/20`,
  `teal-600`) are each a finding.
- **PORT-111** Text ≥ 4.5:1 in both themes; status words never in light-tinted
  text on a tinted pill unless ≥ 4.5:1 (SET-32).
- **PORT-112** Control and table-frame boundaries ≥ 3:1 where they delimit a
  control (SET-122); modals separated from the backdrop by the popup border
  and shadow (WUI-AREQ2).

## 6. Interaction states

- **PORT-120** Targets: row actions ≥ 24 px, primary buttons 36 px, section
  tabs 32 px (`.tab`), modal buttons 36 px.
- **PORT-121** Keyboard: section tabs are links in a `nav` (Tab moves between
  them, `aria-current="page"` on the current one); in-page tabs per SET-34;
  modals trap focus, Escape closes and returns focus to the opener; inline
  edits per PORT-43; destructive confirmations default focus to Cancel.
- **PORT-122** Hover and focus-visible on every action (SET-21, SET-14); no
  action visible only on hover (PORT-44, SET-31).
- **PORT-123** Busy states on every network action (Create, Revoke, Refresh,
  Install, Approve), with the verb in progress and no double submit.
- **PORT-124** Motion: modal fade/scale ≤ 150 ms, none under reduced motion;
  sync spinner stops under reduced motion.

## 7. Themes

- **PORT-130 Dark.** No glow shadows on buttons; status pills legible.
- **PORT-131 Light.** Every status pill, banner and chip re-checked (the
  hard-coded dark palettes are the main light-theme risk); modal shadow and
  border visible on white.
- **PORT-132** Every story in §9 captured in both themes.

## 8. Anti-patterns that fail the review

- Monospace headings and nav titles.
- Hard-coded `*-400` status colours that vanish on white.
- `window.confirm` for an irreversible step (the uncopied API key).
- Reset or delete actions visible only on hover.
- 10 px text anywhere; 12 px pill tabs pretending to be tabs.
- A key, seed, token or code shown after its one-time reveal.
- A stand-in portal nav in a story that differs from the real nav.
- Empty states at opacity under 3:1.
- Card grids with ragged card heights or CTAs at different heights.

## 9. Review groups and captures

Sizes 900, 1280, 1600, 1920 (height 1000); themes dark and light.

### `states-portal`

| Story id                                                     | Sizes                 | Notes          |
| ------------------------------------------------------------ | --------------------- | -------------- |
| `pages-portal-api-keys--default`                             | 900, 1280, 1600, 1920 | stand-in shell |
| `components-portal-credentialsmanager--default`              | 900, 1280             |                |
| `components-portal-credentialsmanager--empty`                | 1280                  |                |
| `components-portal-credentialsmanager--needs-attention`      | 1280                  |                |
| `components-portal-browserprofilemanager--default`           | 900, 1280             |                |
| `components-portal-browserprofilemanager--empty`             | 1280                  |                |
| `components-portal-browserprofilemanager--with-expired`      | 1280                  |                |
| `components-portal-browserprofilemanager--all-authenticated` | 1280                  |                |
| `components-portal-browserprofilemanager--add-profile-form`  | 1280                  |                |
| `portal-configurationpanel--default`                         | 900, 1280             |                |
| `portal-configurationpanel--filtered`                        | 1280                  |                |
| `portal-configurationpanel--read-only`                       | 1280                  |                |
| `portal-configurationpanel--with-enum-values`                | 1280                  |                |
| `admin-fleetdashboard--healthy-fleet`                        | 900, 1280, 1920       |                |
| `admin-fleetdashboard--partially-offline`                    | 1280                  |                |
| `admin-fleetdashboard--syncing`                              | 1280                  |                |
| `admin-fleetdashboard--single-host`                          | 1280                  |                |

### `states-marketplace`

| Story id                                                                     | Sizes           |
| ---------------------------------------------------------------------------- | --------------- |
| `components-marketplace-marketplaceframework--default`                       | 900, 1280, 1600 |
| `components-marketplace-marketplaceframework--with-installed`                | 1280            |
| `components-marketplace-marketplaceframework--loading`                       | 1280            |
| `components-marketplace-marketplaceframework--empty`                         | 1280            |
| `components-marketplace-departmentconnectors--loaded`                        | 900, 1280       |
| `components-marketplace-departmentconnectors--empty`                         | 1280            |
| `components-marketplace-departmentconnectors--with-problems`                 | 1280            |
| `components-marketplace-departmentconnectors--credential-status-unavailable` | 1280            |
| `components-marketplace-departmentconnectors--proposals-unavailable`         | 1280            |
| `components-marketplace-departmentconnectors--decision-refused`              | 1280            |
| `components-marketplace-departmentconnectors--catalog-error`                 | 1280            |
| `components-marketplace-departmentconnectors--loading`                       | 1280            |

### Missing stories (capture-tooling agent)

- `pages-portal-api-keys--*` in the real portal shell (`routes/portal.tsx`
  layout with `nav-registry` items), plus `--empty`, `--loading`, `--error`;
- popup-open stories ("needs a popup-open story"), also in `popups`:
  `pages-portal-api-keys--create-modal-open` (play clicks "Create key"),
  `--key-created-modal` (stand-in create response), `--revoke-modal-open`
  (play clicks Revoke on the first active key);
- `components-portal-credentialsmanager--two-factor-tab` and
  `--browser-sessions-tab` (play clicks the tab), `--sign-in-required`;
- `portal-configurationpanel--editing` (play clicks a value),
  `--edit-error`, `--no-results`;
- `components-marketplace-marketplaceframework--catalog-error` and
  `--capability-approval-open` (once PORT-62 exists);
- a `Pages/Marketplace` story rendering `routes/(app)/marketplace.tsx` with
  both tabs in the app shell.

### `secondary-pages`

`pages-portal-api-keys--default`, `components-portal-credentialsmanager--needs-attention`,
`components-marketplace-marketplaceframework--with-installed` and
`admin-fleetdashboard--healthy-fleet` at 1280 and 1600, both themes, beside
`pages-settings--default`, the account-limits story and
`sign-in-password--default`.

### Hosted consistency set (`secondary-pages`, informational)

At 1280, both themes: `platform-portal-billingpage--default`,
`platform-portal-subscriptionpage--plan-comparison-from-free`,
`platform-portal-subscriptionpage--add-card-modal-open`,
`platform-portal-team-memberstable--invite-modal-open`,
`platform-portal-usagepage--default`, `platform-portal-executorspage--provision-modal-open`,
`platform-portal-settingspage--delete-modal-open`,
`platform-admin-customerspage--default`,
`platform-admin-executorfleetpage--default`,
`platform-settings-orgconfigeditorpage--conflict`. Findings go to the
platform owner (PORT-80).

### Target and stop criteria

- Target ≥ 8/10 for `states-portal` and `states-marketplace` with only minor
  notes.
- Stop when: no hard-coded palette remains in these components; every
  status reads in both themes; headings are sans; row actions are visible at
  rest; the API-key modals have stories and meet PORT-14–PORT-16; the portal
  shell story is real; and the family matches Settings and Account limits
  side by side.
- Escalate after 4 rounds below 8.
