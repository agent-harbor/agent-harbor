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

## Open items

- Pending decisions: the prose measure of a single full-width AREQ card
  (operator).
- Needs data or a server change, not craft: the Manager conversation's
  question strip (FB-8) and the event-started conversation's event row;
  deliverable counts on `GET /api/v1/active-branches` (proposed fields in
  API.md, Rust follow-up); POP-29's Account, Fleet and Scheduling sections
  (deferred).
- `platform/` (submodule) changes listed for its owners: page `<h1>` to `<h2>`
  without mono in the hosted pages, `withPageLayout` rendering the app's
  Portal/Admin layout.
- `platform/` light-theme regression after the remap deletion: palette
  classes in the hosted pages (status and plan badges about 1.3:1 in light).
  Migration to the semantic tokens, line by line, in
  `~/.cache/claude-tmp/design-campaign/platform-migration.md` (hue → role:
  red → error, yellow/orange → warning, amber → waiting, green → success,
  cyan/blue → active or brand, purple → queued; grays → text and surface
  tokens; badges → `.chip .chip-<tone>`). Waiting on the operator's
  permission to edit `platform/`. Files and line counts:
  - `platform/src/admin/BreakageGroupDetailPage.tsx` (4 lines)
  - `platform/src/admin/BreakageGroupsPage.tsx` (1 lines)
  - `platform/src/admin/BreakageStatusBadge.tsx` (4 lines)
  - `platform/src/admin/CustomerDetailPage.tsx` (8 lines)
  - `platform/src/admin/CustomersPage.tsx` (3 lines)
  - `platform/src/admin/FleetPage.tsx` (3 lines)
  - `platform/src/admin/RevenuePage.tsx` (1 lines)
  - `platform/src/auth/InviteAcceptPage.tsx` (2 lines)
  - `platform/src/auth/LoginPage.tsx` (1 lines)
  - `platform/src/auth/ResetPasswordPage.tsx` (3 lines)
  - `platform/src/auth/SignupPage.tsx` (5 lines)
  - `platform/src/auth/VerifyEmailPage.tsx` (2 lines)
  - `platform/src/billing/BillingPage.tsx` (4 lines)
  - `platform/src/billing/InvoiceTable.tsx` (3 lines)
  - `platform/src/executors/ExecutorTable.tsx` (5 lines)
  - `platform/src/executors/ExecutorsPage.tsx` (2 lines)
  - `platform/src/executors/ProvisionExecutorModal.tsx` (1 lines)
  - `platform/src/marketplace/MarketplacePage.tsx` (4 lines)
  - `platform/src/onboarding/OnboardingWizard.tsx` (1 lines)
  - `platform/src/settings/DangerZone.tsx` (7 lines)
  - `platform/src/settings/OrgConfigEditorPage.tsx` (4 lines)
  - `platform/src/settings/OrgSettingsPage.tsx` (4 lines)
  - `platform/src/stories/onboarding/OnboardingWizard.stories.tsx` (1 lines)
  - `platform/src/stories/portal/UsagePage.stories.tsx` (2 lines)
  - `platform/src/subscription/PaymentMethodForm.tsx` (1 lines)
  - `platform/src/subscription/PlanComparison.tsx` (2 lines)
  - `platform/src/subscription/SubscriptionPage.tsx` (6 lines)
  - `platform/src/team/ConfirmDialog.tsx` (2 lines)
  - `platform/src/team/InviteModal.tsx` (1 lines)
  - `platform/src/team/MembersTable.tsx` (4 lines)
  - `platform/src/team/TeamManagementPage.tsx` (5 lines)
  - `platform/src/team/TeamPage.tsx` (6 lines)
  - `platform/src/usage/EnhancedUsagePage.tsx` (3 lines)
- Verify later: the re-skipped e2e ModelsDropdown block in
  `tom-select-components.spec.ts` and the rewritten
  `model-selection-task-payload.spec.ts` (not yet run against mock_server).
- Minor notes per group remain in the last review of each group
  (`~/.cache/claude-tmp/design-campaign/reviews/`), e.g. dashboard grid row
  gaps, raw backticks in question rows, the switcher's truncated repository
  count, home text measure at 1920.
