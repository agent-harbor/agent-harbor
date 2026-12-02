/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Marketplace ViewModel (PM2)
 *
 * Pure, framework-free logic for the in-product Marketplace feature-slot: the
 * per-Extension SKU catalog (PM1's `GET /api/v1/catalog/extras`), each paid Extension's
 * live entitlement state (PM1's `GET /api/v1/orgs/:org/entitlements/:sku`), the
 * derived "Entitled" / "Purchase" / "Contact Sales" call-to-action, the paid
 * purchase action (a Stripe Checkout redirect via
 * `POST /api/v1/orgs/:org/extras/:sku/checkout`), and the published-registry
 * browse of free/community Extensions (D10's `GET /api/v1/marketplace/extensions`).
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
 * A per-Extension SKU catalog entry — the price-book row a paid Extension entitles
 * against. Mirrors the Rust `ExtraSku` served by `GET /api/v1/catalog/extras`
 * (camelCase serde). `id` is the stable `extra-*` SKU carried in the entitlement
 * check URL and the checkout body.
 */
export interface ExtensionSku {
  /** The stable price-catalog SKU (e.g. `extra-figma-pro`). */
  id: string;
  /** Human-readable Extension name for the catalog UI. */
  name: string;
  /** A short description of what the paid Extension provides. */
  description: string;
  /** The billing unit for the price (e.g. `seat/month`, `org/month`). */
  unit: string;
  /** The recurring price in whole US cents per `unit` (always > 0 for a paid Extension). */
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
  /** Whether the org is entitled to the Extension right now (fail-safe). */
  entitled: boolean;
  /** The underlying state string (`active`/`revoked`/`expired`/`suspended`/`none`/`unknown`). */
  state: string;
  /** A denial reason, present only when `entitled === false`. */
  reason?: string;
}

/** The Stripe Checkout session created for a paid-Extension purchase. */
export interface CheckoutSession {
  /** URL to redirect the browser to for checkout. */
  url: string;
  /** Stripe Checkout session id. */
  sessionId: string;
}

/**
 * A single published Extension from the registry browse — the free/community catalog
 * counterpart to the paid SKU catalog. A structural subset of the rest-client
 * `MarketplaceExtensionSummary` (only the display fields the marketplace card needs),
 * declared here so the VM never imports the rest-client type directly.
 */
export interface PublishedExtensionSummary {
  /** The Extension name. */
  name: string;
  /** The highest published version. */
  latestVersion: string;
  /** The publisher id recorded for the latest version (advisory display/audit). */
  publisherId: string;
  /** One-line human-readable description. */
  description: string;
  /** Whether the Extension is security-critical (obeys the monotonic policy floor). */
  privileged: boolean;
}

/** Response shape of the registry browse (structural subset of D10's response). */
export interface MarketplaceBrowseResult {
  /** The registry root that was enumerated. */
  registry: string;
  /** The published Extensions (already filtered by any `q` term). */
  extensions?: PublishedExtensionSummary[];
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
  /** Lists the paid Extension SKU catalog (`GET /api/v1/catalog/extras`). */
  listExtensionCatalog(): Promise<ExtensionSku[]>;
  /** Checks the org's entitlement for a SKU (`GET /api/v1/orgs/:org/entitlements/:sku`). */
  getEntitlement(orgId: string, sku: string): Promise<EntitlementState>;
  /** Creates a Stripe Checkout session for a paid Extension (`POST /api/v1/orgs/:org/extras/:sku/checkout`). */
  createExtensionCheckout(orgId: string, sku: string): Promise<CheckoutSession>;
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
 * Formats a paid Extension's recurring price for a catalog card.
 * @example formatExtensionPrice({ priceCents: 1500, unit: 'seat/month', ... }) === "$15.00 / seat/month"
 */
export function formatExtensionPrice(sku: ExtensionSku): string {
  return `${formatPriceCents(sku.priceCents)} / ${sku.unit}`;
}

/**
 * The call-to-action a paid-Extension card renders, derived from the SKU + its live
 * entitlement:
 *   - `entitled`  — the org already holds an active entitlement (no purchase).
 *   - `contact`   — a non-self-serve SKU (enterprise add-on) → contact sales.
 *   - `purchase`  — a self-serve SKU the org is not (yet) entitled to → buy.
 */
export type ExtensionCta = 'entitled' | 'purchase' | 'contact';

/** Derive the card CTA for a paid Extension from its SKU + entitlement. */
export function extensionCta(sku: ExtensionSku, entitlement: EntitlementState): ExtensionCta {
  if (entitlement.entitled) return 'entitled';
  if (!sku.selfServe) return 'contact';
  return 'purchase';
}

/**
 * A short, human-readable entitlement badge label for a paid Extension. `entitled`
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

/** An immutable, render-ready view of a single paid Extension + its entitlement. */
export interface PaidExtensionListing {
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

/** An immutable, render-ready view of a single free/community Extension. */
export interface FreeExtensionListing {
  name: string;
  description: string;
  publisherId: string;
  latestVersion: string;
  privileged: boolean;
}

/** Immutable snapshot of the loaded marketplace page data. */
export interface MarketplaceData {
  status: MarketplaceLoadStatus;
  /** Paid Extensions from the SKU catalog, each with its entitlement + CTA. */
  paidExtensions: PaidExtensionListing[];
  /** Free/community Extensions from the published registry browse (best-effort). */
  freeExtensions: FreeExtensionListing[];
  /** Banner-level load/transport error (empty when none). */
  error: string;
}

/** The initial (loading) marketplace data state. */
export function initialMarketplaceData(): MarketplaceData {
  return { status: 'loading', paidExtensions: [], freeExtensions: [], error: '' };
}

/**
 * Build a render-ready paid listing from a SKU + its entitlement.
 */
function paidListing(sku: ExtensionSku, entitlement: EntitlementState): PaidExtensionListing {
  return {
    sku,
    entitlement,
    priceLabel: formatExtensionPrice(sku),
    entitlementLabel: entitlementLabel(entitlement),
    cta: extensionCta(sku, entitlement),
  };
}

/**
 * Best-effort load of the free/community Extensions from the published registry.
 * A browse failure is NON-fatal: the paid catalog (the marketplace's core value)
 * still renders, and the community section is simply empty. Returns `[]` on any
 * error so a registry hiccup never blanks the whole page.
 */
async function loadFreeExtensions(api: MarketplaceApi): Promise<FreeExtensionListing[]> {
  try {
    const res = await api.browseMarketplace();
    return (res.extensions ?? []).map(e => ({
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
 *   3. Best-effort browse the published registry for free/community Extensions.
 *
 * On a catalog/entitlement failure the status is `error` and the message is
 * surfaced for a banner. Pure with respect to the injected `api`.
 */
export async function loadMarketplace(
  api: MarketplaceApi,
  orgId: string,
): Promise<MarketplaceData> {
  try {
    const catalog = await api.listExtensionCatalog();
    const entitlements = await Promise.all(catalog.map(sku => api.getEntitlement(orgId, sku.id)));
    const paidExtensions = catalog.map((sku, i) => paidListing(sku, entitlements[i]!));
    const freeExtensions = await loadFreeExtensions(api);
    return { status: 'loaded', paidExtensions, freeExtensions, error: '' };
  } catch (err) {
    return {
      status: 'error',
      paidExtensions: [],
      freeExtensions: [],
      error: marketplaceErrorMessage(err, 'Failed to load the marketplace. Please try again.'),
    };
  }
}

// =============================================================================
// Purchase action
// =============================================================================

/**
 * Outcome of starting a paid-Extension purchase. On success `redirectUrl` is the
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
 * Start the checkout for a paid Extension. Only self-serve SKUs can be purchased
 * here — a non-self-serve (contact-sales) SKU is rejected without calling the
 * API so the contract is total and the UI never leaks a purchase attempt for an
 * enterprise add-on. Routes through `createExtensionCheckout` and returns the Stripe
 * redirect URL. Pure with respect to the injected `api`.
 */
export async function startExtensionPurchase(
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
    const { url } = await api.createExtensionCheckout(orgId, sku.id);
    return { ok: true, redirectUrl: url, error: '' };
  } catch (err) {
    return {
      ok: false,
      redirectUrl: null,
      error: marketplaceErrorMessage(err, 'Failed to start checkout'),
    };
  }
}
