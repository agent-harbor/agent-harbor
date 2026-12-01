/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Marketplace ViewModel (PM2)
 *
 * Pure, framework-free logic for the in-product Marketplace feature-slot: the
 * per-Extra SKU catalog (PM1's `GET /api/v1/catalog/extras`), each paid Extra's
 * live entitlement state (PM1's `GET /api/v1/orgs/:org/entitlements/:sku`), the
 * derived "Entitled" / "Purchase" / "Contact Sales" call-to-action, the paid
 * purchase action (a Stripe Checkout redirect via
 * `POST /api/v1/orgs/:org/extensions/:sku/checkout`), and the published-registry
 * browse of free/community Extras (D10's `GET /api/v1/marketplace/extensions`).
 *
 * The SolidJS component (`platform/src/marketplace/MarketplacePage.tsx`) threads
 * these pure functions through signals; the VM unit tests
 * (`viewmodel/__tests__/marketplace-vm.test.ts`) drive the same functions with an
 * in-test fake API and no DOM. The rest-client surface is declared structurally
 * as {@link MarketplaceApi} so the VM stays decoupled from the concrete
 * `ApiClient` and is trivially mockable.
 *
 * This module is mirrored by the open-source contract stub at
 * `js-libs/platform-contract/src/viewmodel/marketplace-vm.ts`; keep the two in
 * sync so the `@agent-harbor/platform-contract/viewmodel/marketplace-vm` seam is
 * type-compatible in both the submodule-present and submodule-absent builds.
 */

// =============================================================================
// Wire types (mirror the platform REST surface, camelCase)
// =============================================================================

/**
 * A per-Extra SKU catalog entry — the price-book row a paid Extra entitles
 * against. Mirrors the Rust `ExtraSku` served by `GET /api/v1/catalog/extras`
 * (camelCase serde). `id` is the stable `extra-*` SKU carried in the entitlement
 * check URL and the checkout body.
 */
export interface ExtensionSku {
  /** The stable price-catalog SKU (e.g. `extra-figma-pro`). */
  id: string;
  /** Human-readable Extra name for the catalog UI. */
  name: string;
  /** A short description of what the paid Extra provides. */
  description: string;
  /** The billing unit for the price (e.g. `seat/month`, `org/month`). */
  unit: string;
  /** The recurring price in whole US cents per `unit` (always > 0 for a paid Extra). */
  priceCents: number;
  /** Whether a customer can self-serve subscribe (vs contact-sales). */
  selfServe: boolean;
}

/**
 * The per-SKU entitlement check response. Mirrors the Rust `EntitlementCheck`
 * returned by `GET /api/v1/orgs/:org/entitlements/:sku` (camelCase serde). The
 * decision is fail-safe: a stale, non-active, or absent entitlement ⇒
 * `entitled: false` carrying a `reason`.
 */
export interface EntitlementState {
  /** The queried SKU, echoed back. */
  sku: string;
  /** Whether the org is entitled to the Extra right now (fail-safe). */
  entitled: boolean;
  /** The underlying state string (`active`/`revoked`/`expired`/`suspended`/`none`/`unknown`). */
  state: string;
  /** A denial reason, present only when `entitled === false`. */
  reason?: string;
}

/** The Stripe Checkout session created for a paid-Extra purchase. */
export interface CheckoutSession {
  /** URL to redirect the browser to for checkout. */
  url: string;
  /** Stripe Checkout session id. */
  sessionId: string;
}

/**
 * A single published Extra from the registry browse — the free/community catalog
 * counterpart to the paid SKU catalog. A structural subset of the rest-client
 * `MarketplaceExtensionSummary` (only the display fields the marketplace card needs),
 * declared here so the VM never imports the rest-client type directly.
 */
export interface PublishedExtensionSummary {
  /** The Extra name. */
  name: string;
  /** The highest published version. */
  latestVersion: string;
  /** The publisher id recorded for the latest version (advisory display/audit). */
  publisherId: string;
  /** One-line human-readable description. */
  description: string;
  /** Whether the Extra is security-critical (obeys the monotonic policy floor). */
  privileged: boolean;
}

/** Response shape of the registry browse (structural subset of D10's response). */
export interface MarketplaceBrowseResult {
  /** The registry root that was enumerated. */
  registry: string;
  /** The published Extensions (already filtered by any `q` term). */
  extensions?: PublishedExtensionSummary[];
  /**
   * The same catalog under its old name, sent only until the agent-harbor.com
   * website build that reads `extensions` is deployed (REST-Service/API.md
   * § Marketplace), and the name the platform's mirror of this module still
   * uses. Read `extensions`.
   * @deprecated
   */
  extras?: PublishedExtensionSummary[];
}

// =============================================================================
// Rest-client surface (structural)
// =============================================================================

/**
 * Minimal slice of the rest-client the marketplace page needs — declared
 * structurally so the VM and component stay decoupled and trivially mockable.
 * The catalog read is unauthenticated; the entitlement/checkout calls go over
 * the cookie-session + CSRF transport in the real client. The `browseMarketplace`
 * method is the pre-existing D10 method (its shape is a superset of what we read).
 */
export interface MarketplaceApi {
  /** Lists the paid Extra SKU catalog (`GET /api/v1/catalog/extras`). */
  listExtraCatalog(): Promise<ExtensionSku[]>;
  /** Checks the org's entitlement for a SKU (`GET /api/v1/orgs/:org/entitlements/:sku`). */
  getEntitlement(orgId: string, sku: string): Promise<EntitlementState>;
  /** Creates a Stripe Checkout session for a paid Extra (`POST /api/v1/orgs/:org/extensions/:sku/checkout`). */
  createExtraCheckout(orgId: string, sku: string): Promise<CheckoutSession>;
  /** Browses the published registry catalog (`GET /api/v1/marketplace/extensions`, D10). */
  browseMarketplace(options?: { registry?: string; q?: string }): Promise<MarketplaceBrowseResult>;
}

// =============================================================================
// Formatting helpers
// =============================================================================

/**
 * Formats an integer minor-currency amount (cents) as USD.
 * @example formatPriceCents(1500) === "$15.00"
 */
export function formatPriceCents(cents: number): string {
  const sign = cents < 0 ? '-' : '';
  const abs = Math.abs(cents);
  return `${sign}$${(abs / 100).toFixed(2)}`;
}

/**
 * Formats a paid Extra's recurring price for a catalog card.
 * @example formatExtraPrice({ priceCents: 1500, unit: 'seat/month', ... }) === "$15.00 / seat/month"
 */
export function formatExtraPrice(sku: ExtensionSku): string {
  return `${formatPriceCents(sku.priceCents)} / ${sku.unit}`;
}

/**
 * The call-to-action a paid-Extra card renders, derived from the SKU + its live
 * entitlement:
 *   - `entitled`  — the org already holds an active entitlement (no purchase).
 *   - `contact`   — a non-self-serve SKU (enterprise add-on) → contact sales.
 *   - `purchase`  — a self-serve SKU the org is not (yet) entitled to → buy.
 */
export type ExtensionCta = 'entitled' | 'purchase' | 'contact';

/** Derive the card CTA for a paid Extra from its SKU + entitlement. */
export function extraCta(sku: ExtensionSku, entitlement: EntitlementState): ExtensionCta {
  if (entitlement.entitled) return 'entitled';
  if (!sku.selfServe) return 'contact';
  return 'purchase';
}

/**
 * A short, human-readable entitlement badge label for a paid Extra. `entitled`
 * always wins; otherwise the underlying state is spelled out so a lapsed/revoked
 * entitlement is honestly surfaced rather than shown as a plain "Purchase".
 */
export function entitlementLabel(entitlement: EntitlementState): string {
  if (entitlement.entitled) return 'Entitled';
  switch (entitlement.state) {
    case 'expired':
      return 'Expired';
    case 'revoked':
      return 'Revoked';
    case 'suspended':
      return 'Suspended';
    case 'none':
      return 'Not purchased';
    default:
      return 'Not entitled';
  }
}

/** Extract a user-facing message from an unknown thrown error. */
export function marketplaceErrorMessage(err: unknown, fallback: string): string {
  if (err instanceof Error && err.message) return err.message;
  if (typeof err === 'string' && err.length > 0) return err;
  return fallback;
}

// =============================================================================
// Page load state
// =============================================================================

/** Lifecycle of the initial marketplace load. */
export type MarketplaceLoadStatus = 'loading' | 'loaded' | 'error';

/** An immutable, render-ready view of a single paid Extra + its entitlement. */
export interface PaidExtraListing {
  /** The catalog SKU. */
  sku: ExtensionSku;
  /** The org's live entitlement for the SKU. */
  entitlement: EntitlementState;
  /** Pre-formatted "$X.XX / unit" price label. */
  priceLabel: string;
  /** Pre-formatted entitlement badge label. */
  entitlementLabel: string;
  /** The derived card CTA. */
  cta: ExtensionCta;
}

/** An immutable, render-ready view of a single free/community Extra. */
export interface FreeExtraListing {
  name: string;
  description: string;
  publisherId: string;
  latestVersion: string;
  privileged: boolean;
}

/** Immutable snapshot of the loaded marketplace page data. */
export interface MarketplaceData {
  status: MarketplaceLoadStatus;
  /** Paid Extras from the SKU catalog, each with its entitlement + CTA. */
  paidExtras: PaidExtraListing[];
  /** Free/community Extras from the published registry browse (best-effort). */
  freeExtras: FreeExtraListing[];
  /** Banner-level load/transport error (empty when none). */
  error: string;
}

/** The initial (loading) marketplace data state. */
export function initialMarketplaceData(): MarketplaceData {
  return { status: 'loading', paidExtras: [], freeExtras: [], error: '' };
}

/**
 * Build a render-ready paid listing from a SKU + its entitlement.
 */
function paidListing(sku: ExtensionSku, entitlement: EntitlementState): PaidExtraListing {
  return {
    sku,
    entitlement,
    priceLabel: formatExtraPrice(sku),
    entitlementLabel: entitlementLabel(entitlement),
    cta: extraCta(sku, entitlement),
  };
}

/**
 * Best-effort load of the free/community Extras from the published registry.
 * A browse failure is NON-fatal: the paid catalog (the marketplace's core value)
 * still renders, and the community section is simply empty. Returns `[]` on any
 * error so a registry hiccup never blanks the whole page.
 */
async function loadFreeExtras(api: MarketplaceApi): Promise<FreeExtraListing[]> {
  try {
    const res = await api.browseMarketplace();
    // The platform's mirror of this module still names the field `extras`
    // until it is renamed there, so the seam reads either name.
    return (res.extensions ?? res.extras ?? []).map(e => ({
      name: e.name,
      description: e.description,
      publisherId: e.publisherId,
      latestVersion: e.latestVersion,
      privileged: e.privileged,
    }));
  } catch {
    return [];
  }
}

/**
 * Load the full marketplace view for an org:
 *   1. Fetch the paid SKU catalog.
 *   2. Fetch every SKU's entitlement in parallel (fail-safe per PM1).
 *   3. Best-effort browse the published registry for free/community Extras.
 *
 * On a catalog/entitlement failure the status is `error` and the message is
 * surfaced for a banner. Pure with respect to the injected `api`.
 */
export async function loadMarketplace(
  api: MarketplaceApi,
  orgId: string,
): Promise<MarketplaceData> {
  try {
    const catalog = await api.listExtraCatalog();
    const entitlements = await Promise.all(catalog.map(sku => api.getEntitlement(orgId, sku.id)));
    const paidExtras = catalog.map((sku, i) => paidListing(sku, entitlements[i]!));
    const freeExtras = await loadFreeExtras(api);
    return { status: 'loaded', paidExtras, freeExtras, error: '' };
  } catch (err) {
    return {
      status: 'error',
      paidExtras: [],
      freeExtras: [],
      error: marketplaceErrorMessage(err, 'Failed to load the marketplace. Please try again.'),
    };
  }
}

// =============================================================================
// Purchase action
// =============================================================================

/**
 * Outcome of starting a paid-Extra purchase. On success `redirectUrl` is the
 * Stripe Checkout URL the caller must redirect the browser to; on failure the
 * `error` carries a user-facing message.
 */
export interface PurchaseResult {
  ok: boolean;
  /** Populated when the caller must redirect the browser to Stripe Checkout. */
  redirectUrl: string | null;
  /** Error message on failure (empty otherwise). */
  error: string;
}

/**
 * Start the checkout for a paid Extra. Only self-serve SKUs can be purchased
 * here — a non-self-serve (contact-sales) SKU is rejected without calling the
 * API so the contract is total and the UI never leaks a purchase attempt for an
 * enterprise add-on. Routes through `createExtraCheckout` and returns the Stripe
 * redirect URL. Pure with respect to the injected `api`.
 */
export async function startExtraPurchase(
  api: MarketplaceApi,
  orgId: string,
  sku: ExtensionSku,
): Promise<PurchaseResult> {
  if (!sku.selfServe) {
    return {
      ok: false,
      redirectUrl: null,
      error: `${sku.name} is not available for self-serve purchase. Contact sales.`,
    };
  }
  try {
    const { url } = await api.createExtraCheckout(orgId, sku.id);
    return { ok: true, redirectUrl: url, error: '' };
  } catch (err) {
    return {
      ok: false,
      redirectUrl: null,
      error: marketplaceErrorMessage(err, 'Failed to start checkout'),
    };
  }
}
