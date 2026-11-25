# Platform Commercial — Visual Review Brief

**Inherits**: Read [Design-System.md](Design-System.md) first.

## What You're Reviewing

The Agent Harbor Platform layer — commercial features including authentication, team management, billing, subscription management, executor rental, and admin dashboards. These pages extend the core dashboard and must feel like the same product.

## Product-Specific Patterns

- Auth pages: centered card on dark page background, logo above
- Portal and admin navigation: the app's frame and underline section tabs, no area accent colour ([WebUI/portal-and-admin.md §2.1](WebUI/portal-and-admin.md#21-portal-and-admin-shell), the operator's decision of 2026-11-24)
- Data tables: gray-800 borders, hover states, sortable headers
- Plan cards: 3-column grid, highlighted "recommended" card with brand border
- Billing: currency in green, status badges (green=paid, yellow=open, red=failed)
- Modals: backdrop-blur overlay, rounded-xl card, close button
- Danger zone: red-bordered card, confirmation input

## Evaluation Priorities

1. Visual continuity with dashboard — same surfaces, borders, typography
2. Form UX — clear labels, validation states, disabled states
3. Table readability — aligned columns, adequate row spacing
4. Modal behavior — centered, proper overlay, escape-dismissible
5. Empty states — helpful messaging, not blank voids

## How to Report

Under 200 words. Rating 1-10.

**Consistency rule**: Do not evaluate against a different palette or spacing system than Design-System.md defines.

## Dual Theme Evaluation

Both themes (Dark Neon Cyan and Light Figma Clean) must pass the same evaluation criteria. When reviewing, check that all elements render correctly in both themes. Report any elements that look correct in one theme but broken in the other.

## See Also

- [Platform-Commercial.md](../Platform-Commercial.md) — full product requirements for the platform
- [How to Add WebUI Features](../../docs/contributors/how-to-add-webui-features.md) — implementation process
- [How to Iterate on Visual Designs](../../docs/contributors/how-to-iterate-on-visual-designs.md) — visual review methodology
