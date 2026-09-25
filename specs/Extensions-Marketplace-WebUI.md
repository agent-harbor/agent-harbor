<!-- SPDX-License-Identifier: Apache-2.0 -->

# Extensions Marketplace — WebUI

> **Status:** Design draft, 2026-07-22 (updated 2026-09-25). Plans the WebUI surface
> over the unified [Extensions](Extensions.md) model; the implementation plan is
> tracked in [2026-09-25-Extensions.milestones.org](../milestones/2026-09-25-Extensions.milestones.org).

## Summary

This document is the **definitive source for the WebUI implementer** of the
Extensions Marketplace. It describes every WebUI surface of the unified Extensions
model, the exact REST endpoints each surface calls (per
[API.md](REST-Service/API.md)), the schema-driven forms the `[[options]]`
model renders into, the MVVM/state architecture the surfaces follow, and —
the load-bearing decision — the **OSS/commercial gating boundary** that
splits the free framework from the paid-purchase and multi-tenant-admin
flows. Field, table, endpoint, and flag names here match
[Extensions.md](Extensions.md) and [API.md](REST-Service/API.md) exactly; where a
name is introduced only for the commercial edition it is called out in
[Reconciliation notes](#reconciliation-notes).

## OSS vs Commercial Boundary

The decision this document encodes: **the marketplace FRAMEWORK is
OSS-available in the WebUI; only the paid-Extension purchase/entitlement flow and
per-org multi-tenant admin are commercial-gated.** The OSS edition — the
single-tenant tenant-zero deployment keyed on the nil-UUID
`DEFAULT_TENANT_ID` — renders the real browse/install/manage marketplace for
free and OSS Extensions. The commercial edition additionally unlocks buying paid
Extensions and administering orgs other than the local one.

Commercial surfaces are wrapped in the existing
[`PlatformOnly`](../../webui/app/src/components/platform/PlatformOnly.tsx)
guard (`<PlatformOnly feature="…" featureLabel="…">`), which renders its
children when the named [`PlatformContext`](../../webui/app/src/contexts/PlatformContext.tsx)
capability flag is `true` and an `UpgradeCTA` otherwise. In the OSS/local
capability payload every commercial flag defaults to `false`, so the guard
degrades the commercial surface to an upgrade CTA while the OSS framework
around it renders unchanged.

| Surface                                                             | OSS \| Commercial | Gate (commercial only)                              |
| ------------------------------------------------------------------- | ----------------- | --------------------------------------------------- |
| Marketplace browse & search (catalog cards)                         | OSS               | —                                                   |
| Extension detail (readme, options schema, capability audit)         | OSS               | —                                                   |
| Install + enable/disable FREE & OSS extensions                      | OSS               | —                                                   |
| Bundled OSS UI-plugin surfaces (`panel` / `inbox-item` / `slot`)    | OSS               | —                                                   |
| Per-extension options editor (the schema-driven form)               | OSS               | —                                                   |
| Per-workspace / per-repo default editors + scope picker             | OSS               | —                                                   |
| Per-task / per-role Extensions toggle in the launch dialog          | OSS               | —                                                   |
| Disabled-extension card (renders `remediation` / `remediationFile`) | OSS               | —                                                   |
| Self-hosted-admin catalog management + `POST /api/v1/config/reload` | OSS               | —                                                   |
| **Paid-Extension purchase / entitlement flow (Stripe)**             | Commercial        | `PlatformOnly feature="billing"`                    |
| **Commercial-tier plugin surface (`activity-feed`)**                | Commercial        | `experimentalPlugins` **and** `commercialAnalytics` |
| **Multi-tenant admin (orgs ≠ local; per-org offered catalogs)**     | Commercial        | `PlatformOnly feature="billing"`                    |

The exact `PlatformContext` capability flags are `billing` (the
paid-purchase/entitlement and multi-tenant-admin gate), `commercialAnalytics`
(paired with `experimentalPlugins` to unlock the `activity-feed` commercial
plugin surface), `experimentalPlugins` (the experimental Plugin Framework
runtime that hosts bundled `[[ui_plugins]]`), and `promptFeed` (unrelated to
Extensions, listed only to disambiguate). A surface is commercial **iff** it
touches money movement, an `extension_entitlements` (or `extra_entitlements`)
entitlement record, a commercial-tier plugin surface, or an org other than the local
tenant-zero.

### Migration: re-gating `portal/marketplace.tsx`

Today
[`portal/marketplace.tsx`](../../webui/app/src/routes/portal/marketplace.tsx)
wraps the **whole** marketplace route in `<PlatformOnly feature="billing">`,
so the OSS edition shows only an `UpgradeCTA` for the entire marketplace and
the real `MarketplacePage` (catalog load, entitlement state, Stripe
purchase routing) renders only in commercial mode. Under the unified model
this **re-gates**: the OSS in-app marketplace renders the real
browse/install/manage UI for free and OSS Extensions, and **only** the
purchase/entitlement flow and the multi-tenant-admin scoping stay inside
`PlatformOnly`. This migration is a required deliverable — the OSS framework
component is the default, and the commercial `MarketplacePage` component +
viewmodel plug in behind `PlatformOnly` for the purchase and multi-tenant
bits (see [State & Architecture](#state--architecture)).

## Surfaces / Screens

Each surface below lists what the user does, the exact REST endpoint(s) it
calls, the data shown, its OSS-vs-commercial status, and its
empty/error/loading/disabled states. All response and request field names
match [API.md → Extensions / Marketplace / Config Reload](REST-Service/API.md).

### Marketplace Browse & Search

- **User action.** Browse and search the offered catalog; filter by tier,
  capability, or `affects_sessions`; open an Extension's detail.
- **REST.** `GET /api/v1/marketplace/extensions` (the offered catalog: signed registry + admin-managed offered set, each entry surfacing declared capabilities and credential scopes — the audit surface).
- **Data shown.** One card per Extension: `title`, `description`, version, a
  **tier badge** (free / OSS / paid, and the plugin-surface tier where the
  Extension bundles `[[ui_plugins]]`), the declared **capabilities** (which MCP
  servers, which credential scopes, which network-egress hosts), and the
  `affects_sessions` classification.
- **Status.** OSS. The whole browse surface is OSS-available; a paid Extension's
  card still renders in OSS but its primary CTA is the commercial purchase
  flow (below).
- **States.** _Loading:_ skeleton cards while the catalog resolves. _Empty:_
  a "no Extensions offered" placeholder when the offered set is empty. _Error:_ a
  retry/re-fetch affordance when `GET /api/v1/marketplace/extensions` fails.
  _Disabled:_ an Extension removed from the offered set does not appear in browse;
  its already-enabled instances surface as disabled cards in the settings
  surfaces, not here.

### Extension Detail

- **User action.** Read the long-form `readme`, review the options schema and
  the capability/credential-scope audit, then install/enable (OSS) or
  purchase (commercial, for a paid Extension).
- **REST.** `GET /api/v1/extensions/{name}` → the full
  manifest projection: `title`, `readme`, `skills`, `mcpServers`, `plugins`, `uiPlugins`,
  required `credentials` (with scopes), the `[[options]]` schema, declared
  capabilities, `affectsSessions`, `supersededBy`, and — when disabled —
  `remediation` / `remediationFile`.
- **Data shown.** Rendered `readme` markdown; a **preview** of the
  `[[options]]` schema (the form is editable only from the options editor);
  the capability/credential-scope **audit** panel; the tier badge; and the
  primary CTA (Install/Enable for free/OSS, Purchase for paid).
- **Status.** OSS for readme/options-preview/audit and the install-or-enable
  CTA on free/OSS Extensions; the **purchase CTA** on a paid Extension is commercial
  (`PlatformOnly feature="billing"`), degrading to an upgrade CTA in OSS.
- **States.** _Loading:_ the readme and audit panels stream in independently.
  _Error:_ an inline error if `GET /api/v1/extensions/{name}` fails. _Disabled:_
  when the projection carries `state = disabled`, the detail renders the
  disabled banner with the remediation (`remediationFile` markdown when set, else
  the inline `remediation` string) and the
  `supersededBy` pointer in place of the enable CTA.

### Install + Enable Flow

- **User action.** Install an Extension (landing both its agent pieces and its
  `[[ui_plugins]]` under the one install path), approve the capabilities it
  declares, choose the enablement scope, and toggle enable/disable.
- **REST.** `POST /api/v1/extensions` (add-from-file / install —
  the in-product install reduces to the same fetch → verify → add-from-file primitive the
  CLI uses); `PUT /api/v1/extensions/defaults` to add or remove the Extension from a
  scope's default set (which is how enablement is recorded — see
  [Default editors](#per-workspace--per-repository-default-editors)).
- **Data shown.** A **capability-approval** prompt listing the Extension's
  declared MCP servers, credential scopes, and network-egress hosts (the
  audit surface the user consents to); a **scope selector**
  (`org` / `workspace` / `repo`); and enable/disable toggles.
- **Status.** OSS for free and OSS Extensions (including the bundled OSS UI
  plugins `panel` / `inbox-item` / `slot`). Installing an Extension that bundles a
  commercial-tier `activity-feed` surface installs the Extension in OSS, but that
  one surface stays gated behind `experimentalPlugins` + `commercialAnalytics`
  and renders an upgrade CTA in its place in OSS.
- **States.** _Loading:_ a progress state during the install POST. _Error:_ a
  fail-closed message if verification or add-from-file fails — no partial
  install. _Empty:_ n/a. _Disabled:_ an installed-then-disabled Extension shows
  the disabled card.

### Per-Extension Options Editor — the Schema-Driven Form

The `[[options]]` schema drives the **first schema-driven form in the
product**. The editor fetches the schema from `GET /api/v1/extensions/{name}` and
renders one control per `[[options]]` entry:

| `type`       | Rendered control                                                               |
| ------------ | ------------------------------------------------------------------------------ |
| `string`     | Single-line text input (`label` + `description` as helper text)                |
| `bool`       | Toggle / checkbox                                                              |
| `int`        | Numeric input with integer validation                                          |
| `enum`       | Select / segmented control populated from the `enum` list                      |
| `secret-ref` | A **vault credential picker** — names a sealed secret, never a plaintext value |

- Each entry carries `key`, `type`, `label`, `description`, `default`, `enum`
  (for the `enum` type), and `required`. `required` fields block save until
  filled; `enum` values are constrained to the declared list; `int` rejects
  non-integers. `default` seeds the control when no stored value exists.
- A `secret-ref` control links to the vault
  ([Credentials-Management](Credentials-Management.md)): it lets the user
  pick an existing sealed credential (or launch the add-credential flow) and
  stores the **reference**, so an option can name a secret without the secret
  ever entering configuration (secrets are excluded from the reform's virtual
  files — the vault is the only source).
- **Scope picker.** An `org` / `team` / `workspace` / `repo` selector chooses
  which stored option set is edited. Saving writes
  `PUT /api/v1/extensions/{name}/options?scope=<org|team|workspace|repo>` with an
  `{ "options": { … } }` body, which the config-fragment projection writes as the
  `extensions.{name}.options.<key>` keys of the `extensions`
  [fragment](Configuration.md#named-fragments) at that scope.
- **REST.** `GET /api/v1/extensions/{name}` (schema + current values);
  `PUT /api/v1/extensions/{name}/options?scope=…` (save).
- **Status.** OSS. The schema-driven form and its scope picker are the OSS
  framework. Editing option values for an **org other than the local
  tenant-zero** is the commercial multi-tenant-admin scoping.
- **States.** _Loading:_ the form renders disabled while the schema and stored
  values resolve. _Error:_ a per-field validation error for a rejected value;
  a form-level error if the PUT fails. _Empty:_ an Extension with no `[[options]]`
  shows a "no options" note. _Disabled:_ a disabled Extension's editor is
  read-only and shows the remediation card.

### Per-Workspace / Per-Repository Default Editors

- **User action.** Toggle Extensions into or out of a scope's **enabled set** and
  edit their per-scope option overrides. A **scope picker**
  (`org` / `team` / `workspace` / `repo`) selects the target; the editor also
  shows the **org-wide default**, and surfaces the computed **effective** set.
- **REST.** `GET /api/v1/extensions/defaults?scope=<org|team|workspace|repo>[&workspaceId=…|&repoId=…]`
  (read a scope's enabled set) and `PUT /api/v1/extensions/defaults` (add/remove
  with optional option overrides, e.g.
  `{ "scope": "repo", "repoId": 42, "add": [{ "name": "figma-wireframing" }], "remove": ["legacy-linter"] }`).
  Writes go through the config-fragment projection, setting/clearing the
  `extensions.<name>.enabled` keys (and any `extensions.<name>.options.<key>` overrides)
  of the `extensions` fragment at that scope.
- **Data shown.** Per scope: the enabled set and each Extension's option
  overrides; and the **effective default** presented to the user as the UNION of
  the `org` / `team` / `workspace` / `repo` enabled Extensions — the scopes
  contribute additively (a union by construction of the per-extension keys), and
  repo-scope enablement propagates to every workspace that includes the repo.
- **Status.** OSS for the local tenant-zero, its workspaces, and its repos.
  Editing defaults for **another org** (or curating per-org offered
  catalogs) is commercial multi-tenant admin.
- **States.** _Loading:_ the scope's rows resolve behind a spinner. _Empty:_
  "no defaults at this scope" with the effective-union still shown. _Error:_
  an inline error on read/write failure. _Disabled:_ a disabled Extension in the
  set renders its disabled card inside the editor with its remediation
  (`remediationFile` markdown when set, else the inline `remediation` string).

### Launch-Dialog Integration

- **User action.** In the task-launch dialog, toggle the **session-affecting**
  Extensions for this one task, expand a selected Extension to override its options for
  the task, and optionally attach Extensions **per role / sub-agent** (a
  session-loop role or a review role).
- **REST.** The selection maps to `CreateTaskRequest.extensions` — an
  `ExtensionsRequest` carrying `with` / `without` (removals winning) with each
  `with` entry a structured `{ name, version?, options? }`, plus
  `roles.<role>` for per-role `{ with, without }`. Only
  `affects_sessions = true` Extensions are eligible per-task and per-role; a
  `[[ui_plugins]]`-only Extension has no task to attach to and is not listed here.
- **Data shown.** A checklist of the in-scope session-affecting Extensions
  (seeded from the resolved `UNION(org, workspace, repo)` default set);
  each selected Extension expands its schema-driven options form for per-task
  overrides; and a per-role selector. The CLI equivalent of a per-task option
  override is `--with name:key=value`; the dialog produces the same structured
  `with` entry.
- **Status.** OSS.
- **States.** _Loading:_ the eligible list resolves from the effective set.
  _Empty:_ "no session-affecting Extensions enabled." _Error:_ an inline error if
  the effective set cannot be resolved. _Disabled:_ a disabled Extension is not
  offered as a toggle; if it was previously selected it is dropped with a
  remediation note.

### Disabled-Extension Card

- **User action.** See what to do when an enabled Extension has been removed from
  the offered catalog — never a silently broken surface.
- **REST.** Populated from the `state = disabled` entries of
  `GET /api/v1/extensions` (and `GET /api/v1/extensions/{name}`), which carry
  `disabledReason` plus the remediation pair `remediation` (inline message string)
  and `remediationFile` (file reference). `state` is a projection of the merged
  `extensions` config fragment — the `extensions.<name>.disabled` /
  `extensions.<name>.disabled-reason` / `extensions.<name>.remediation` /
  `extensions.<name>.remediation-file` keys (set and
  pinned by an admin removal); the resolver reads them from the merged
  configuration like any other key.
- **Data shown.** The Extension rendered as a **disabled card** displaying the
  admin-supplied remediation — the `remediationFile` markdown when set, else the
  inline `remediation` message string — and the `disabled_reason`.
  A session-affecting disabled Extension is shown greyed and is **never injected**
  (the resolver excludes it); a `[[ui_plugins]]` disabled Extension renders the
  card **in place of its live surface** so the user sees remediation rather
  than a broken panel.
- **Status.** OSS. The fail-safe disabled-card rendering is part of the OSS
  framework.
- **States.** This surface _is_ the disabled state. A re-added Extension restores
  `disabled → enabled` and the live surface returns.

### Admin Catalog Management

- **User action.** A self-hosted admin curates the **offered set** (the subset
  of the signed registry surfaced to users), triggers a live catalog reload,
  and reviews the added/removed diff and the disabled transitions it drives.
- **REST.** `POST /api/v1/config/reload` (admin-gated) with an optional
  `{ "subsystems": ["marketplace"] }` body; the `marketplace` subsystem
  re-scans the signed registry and offered set and returns the new `catalog`
  plus a `diff` (`added` / `removed`) and the `disabled` transitions. The CLI
  equivalent is `ah config reload [--subsystem marketplace]`. Browse reflects
  the new catalog via `GET /api/v1/marketplace/extensions`.
- **Data shown.** The offered-set editor, a **Reload** action, and the reload
  result: the refreshed catalog, the `added` / `removed` diff, and the list of
  Extensions a `removed` entry drove to `extensions.<name>.disabled = true` (pinned) in
  the org/team `extensions` fragment (with their `remediation` / `remediationFile`).
- **Status.** OSS for the **self-hosted admin managing the local
  tenant-zero** — the offered-set curation and the config reload are OSS.
  Managing **per-org offered catalogs** for orgs other than the local
  one is commercial platform admin (`PlatformOnly feature="billing"`).
- **States.** _Loading:_ the reload action shows progress. _Empty:_ an empty
  diff ("no changes") after a no-op reload. _Error:_ a non-admin or failed
  reload is refused and surfaced (mirroring the audit-logged `POST` gate).
  _Disabled:_ the `disabled` transitions are enumerated so the admin sees
  exactly which in-use Extensions were disabled by a `removed` entry.

### Paid-Extension Purchase Flow (COMMERCIAL)

- **User action.** Purchase a paid Extension, then enable it once entitled.
- **REST.** The commercial `MarketplacePage` component owns catalog load,
  entitlement state, and purchase routing; the purchase is a plain **Stripe
  Checkout redirect** (the returned checkout URL, no `@stripe/stripe-js` loader
  in the route shell). Post-purchase, enablement uses the same
  `PUT /api/v1/extensions/defaults` / `POST /api/v1/extensions` OSS endpoints, now
  unblocked by the entitlement.
- **Data shown.** The purchase CTA, the Stripe Checkout redirect, the
  post-purchase **entitlement state** (backed by `extension_entitlements` or `extra_entitlements` in the
  commercial edition — see [Reconciliation notes](#reconciliation-notes)), and
  the now-available enable control.
- **Status.** Commercial only — wrapped in `PlatformOnly feature="billing"`;
  in OSS the paid Extension's purchase CTA degrades to an upgrade CTA while the
  rest of the detail page (readme, audit, options preview) renders normally.
- **States.** _Loading:_ the entitlement check and checkout-URL mint. _Empty:_
  "not entitled" state offering the purchase CTA. _Error:_ a failed checkout
  or entitlement lookup surfaces an inline error; a not-entitled paid Extension is
  excluded from a session's effective set with `reason: not-entitled`.
  _Disabled:_ an expired/revoked entitlement returns the Extension to the
  not-entitled state.

## State & Architecture

The surfaces follow the WebUI's MVVM conventions and the existing platform
gating primitives:

- **Viewmodels + the shared REST client.** Each surface is a thin route/view
  shell over a viewmodel that calls the shared REST client (the
  `js-libs/rest-client` methods extended with the unified
  extensions/options/scope/marketplace-reload calls, and the Effect `ApiClient` in
  `webui/shared`). The shell owns layout and platform injection; the viewmodel
  owns catalog load, schema-driven form state, scope selection, and default-set
  edits. No surface embeds fetch logic inline.
- **PlatformContext capability gating.** Commercial surfaces read
  [`PlatformContext`](../../webui/app/src/contexts/PlatformContext.tsx) via
  `usePlatform()` and gate on the exact flags named in the boundary table
  (`billing`, `commercialAnalytics` + `experimentalPlugins`). In the OSS/local
  payload these default to `false`.
- **`PlatformOnly` boundary.** Commercial surfaces are wrapped in
  [`PlatformOnly`](../../webui/app/src/components/platform/PlatformOnly.tsx),
  which renders the commercial child when the capability is `true` and an
  `UpgradeCTA` otherwise.
- **OSS framework vs commercial component.** The **OSS framework component +
  viewmodel** render browse/detail/install/manage/options/defaults/launch/
  disabled-card for free and OSS Extensions and are the default route content. The
  **commercial `MarketplacePage` component + viewmodel** (the
  `@agent-harbor/platform-contract/marketplace` seam) plug in **behind
  `PlatformOnly`** for exactly the paid-purchase / entitlement flow, the
  commercial `activity-feed` surface, and the multi-tenant-admin scoping. This
  is the re-gate of today's whole-route `PlatformOnly` in
  [`portal/marketplace.tsx`](../../webui/app/src/routes/portal/marketplace.tsx):
  the OSS framework becomes the always-rendered default, and only the
  commercial bits stay gated.

## REST Surface Used

| Surface                             | Endpoint(s)                                                                      | OSS \| Commercial                  |
| ----------------------------------- | -------------------------------------------------------------------------------- | ---------------------------------- |
| Browse & search                     | `GET /api/v1/marketplace/extensions`                                             | OSS                                |
| Extension detail                    | `GET /api/v1/extensions/{name}`                                                  | OSS                                |
| Enablement list / disabled cards    | `GET /api/v1/extensions`                                                         | OSS                                |
| Install (add-from-file) + publish   | `POST /api/v1/extensions`, `POST /api/v1/extensions/publish`                     | OSS                                |
| Options editor (schema-driven form) | `GET /api/v1/extensions/{name}`, `PUT /api/v1/extensions/{name}/options?scope=…` | OSS (other-org: commercial)        |
| Default editors + scope picker      | `GET /api/v1/extensions/defaults?scope=…`, `PUT /api/v1/extensions/defaults`     | OSS (other-org: commercial)        |
| Launch dialog (per-task / per-role) | `CreateTaskRequest.extensions` on `POST /api/v1/tasks`                           | OSS                                |
| Admin catalog management            | `POST /api/v1/config/reload` (`{ "subsystems": ["marketplace"] }`)               | OSS (per-org catalogs: commercial) |
| Paid-Extension purchase/entitlement | Stripe Checkout redirect + `extension_entitlements` (commercial edition)         | Commercial (`billing`)             |

## Reconciliation Notes

- **`extension_entitlements`** is not defined in [Extensions.md](Extensions.md) or
  [API.md](REST-Service/API.md); those specs model the paid-Extension gate as a
  client-side `EntitlementSource` and defer the server-side SKU catalog +
  per-SKU entitlement to the cross-repo `platform/`.
  `extension_entitlements` (historically `extra_entitlements`) is named here only as the
  **commercial-edition** entitlement record the purchase flow reads; it lives in the
  platform, not in the OSS schema, and is intentionally out of scope for the OSS framework.
- **Enablement via defaults.** The Extensions REST surface has no dedicated
  enable/disable verb; enablement is recorded by adding/removing an Extension from
  a scope's enabled set (`PUT /api/v1/extensions/defaults`), which sets/clears the
  `extensions.<name>.enabled` key in the `extensions` config fragment, consistent with
  Extensions.md's fragment-backed enablement. The install POST lands the artifacts;
  the default-set PUT writes the enablement key.
- **`affects_sessions` vs `affectsSessions`.** The manifest field is
  `affects_sessions` (Extensions.md); its REST projection is `affectsSessions`
  (API.md). Both spellings are used above in their respective contexts and are
  the same classification.

## Cross-References

- [Extensions.md](Extensions.md) — the unified Extension model (superset `extension.toml`,
  the `extensions` config fragment for enablement/options, union-by-construction
  resolution, disabled + remediation).
- [Plugin-Framework.md](Plugin-Framework.md) — the UI plugins bundled via
  `[[ui_plugins]]` (`panel` / `inbox-item` / `slot` OSS; `activity-feed`
  commercial).
- [REST-Service/API.md](REST-Service/API.md) — the Extensions, Marketplace, and
  Config Reload endpoints this surface calls.
- [Feature-Catalog-WebUI.md](Feature-Catalog-WebUI.md) — the WebUI feature
  framing; its "Extensions & Marketplace (WebUI)" section points here as the
  definitive UI source.
- [Configuration.md](Configuration.md) — the config layering, the `extensions`
  fragment, and the universal pins the enablement is governed by.
