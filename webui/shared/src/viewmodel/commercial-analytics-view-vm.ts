/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Commercial (platform-only) Analytics-view ViewModel (Platform-Analytics PM2).
 *
 * Derives the *commercial* metric sections of the global Analytics screen —
 * per-user token totals, equivalent API-rate cost per subscription (with its
 * per-model token table + aggregates), per-user session-activity breakdowns and
 * average concurrent sessions per user — from the platform-analytics payload
 * served alongside the open-source `AnalyticsRollup`.
 *
 * These metrics depend on authenticated platform identity and billing data that
 * exist only in the commercial SaaS deployment, so both the data and these views
 * are gated behind the `commercialAnalytics` platform capability (see
 * `PlatformContext`/`PlatformOnly`). This ViewModel is the WebUI mirror of the
 * Rust `ah_platform_analytics` derivations consumed by PM0/PM1:
 *
 *   - per-user token rollup           → `ah_platform_analytics::roll_up_tokens_by_user`
 *   - equivalent cost per subscription → `ah_platform_analytics::cost::EquivalentCostReport`
 *   - per-user activity breakdowns     → PM0 activity model
 *   - average concurrent sessions      → `ah_platform_analytics::concurrency`
 *
 * per `platform/specs/Platform-Analytics.md`.
 *
 * **Key Principle** (matching the OSS `analytics-view-vm`): this ViewModel
 * exposes semantic state (totals, per-model tables, averages) with no
 * framework/presentation dependencies. Formatting and styling belong in the View
 * layer, and *no fetching happens here* — the platform payload is injected so the
 * derivation stays pure and unit-testable, including the gating decision.
 */

import type {
  ModelRate,
  PlatformAnalyticsPayload,
  UserActivityBreakdown,
  UserConcurrency,
} from '@agent-harbor/rest-client';

export type {
  PlatformAnalyticsPayload,
  UserTokenTotal,
  ServedTokenFact,
  ModelRate,
  UserActivityBreakdown,
  UserConcurrency,
  TokenDirection,
} from '@agent-harbor/rest-client';

/** Key under which served tokens with no attributed serving account are grouped.
 * Mirrors the Rust `ah_platform_analytics::cost::UNATTRIBUTED_ACCOUNT`. */
export const UNATTRIBUTED_ACCOUNT = '(unattributed)';

// ---------------------------------------------------------------------------
// Derived views (semantic state consumed by the View layer).
// ---------------------------------------------------------------------------

/** A per-user token total with its computed grand total. */
export interface UserTokenTotalView {
  userId: string;
  displayName: string;
  input: number;
  output: number;
  cached: number;
  total: number;
}

/** Per-class token counts for one model, RETAINED alongside any cost. Mirrors
 * the Rust `ModelTokenBreakdown`. */
export interface ModelTokenBreakdown {
  input: number;
  output: number;
  cached: number;
  total: number;
}

/** One per-model cost line within a subscription: the retained token table and
 * the equivalent API-rate cost in micro-USD, or null when unpriced. */
export interface ModelCostView {
  model: string;
  tokens: ModelTokenBreakdown;
  /** Equivalent API-rate cost in micro-USD, or null when the model is unpriced
   * (absent from the rate table) — reported tokens-only, never guessed. */
  costMicrosUsd: number | null;
}

/** The equivalent-cost breakdown for one credentials account (subscription). */
export interface SubscriptionCostView {
  /** The credentials account, or the {@link UNATTRIBUTED_ACCOUNT} sentinel. */
  account: string;
  /** Per-model cost lines, sorted by model name. */
  models: ModelCostView[];
  /** Sum of the priced models' costs (unpriced contribute nothing). */
  totalCostMicrosUsd: number;
  /** Total tokens across all models (priced and unpriced). */
  totalTokens: number;
}

/** The fully-derived equivalent-cost report with its aggregates. */
export interface EquivalentCostView {
  /** Per-subscription (credentials account) breakdowns, sorted by account. */
  perSubscription: SubscriptionCostView[];
  /** Cost aggregated per provider (micro-USD), sorted by provider. */
  perProviderCostMicrosUsd: LabeledMicros[];
  /** The global equivalent-cost total across every priced model (micro-USD). */
  globalCostMicrosUsd: number;
  /** Global token total across all models (priced and unpriced). */
  globalTokens: number;
  /** `(account, model)` pairs reported tokens-only (unpriced). */
  unpriced: UnpricedModel[];
}

export interface LabeledMicros {
  label: string;
  micros: number;
}

export interface UnpricedModel {
  account: string;
  model: string;
}

/** The complete commercial Analytics view derived from the platform payload. */
export interface CommercialAnalyticsView {
  perUserTokens: UserTokenTotalView[];
  equivalentCost: EquivalentCostView;
  perUserActivity: UserActivityBreakdown[];
  perUserConcurrency: UserConcurrency[];
}

function displayName(userId: string, name?: string): string {
  return name && name.length > 0 ? name : userId;
}

/** Derive the per-user token totals, sorted by descending grand total then id. */
function derivePerUserTokens(payload: PlatformAnalyticsPayload): UserTokenTotalView[] {
  return payload.perUserTokens
    .map(u => ({
      userId: u.userId,
      displayName: displayName(u.userId, u.displayName),
      input: u.input,
      output: u.output,
      cached: u.cached,
      total: u.input + u.output + u.cached,
    }))
    .sort((a, b) => b.total - a.total || (a.userId < b.userId ? -1 : a.userId > b.userId ? 1 : 0));
}

/**
 * Provider inferred from a model name — mirrors the Rust
 * `ah_platform_analytics::cost::provider_of`: a coarse prefix classification so
 * costs aggregate per provider without a lookup table.
 */
export function providerOf(model: string): string {
  const m = model.toLowerCase();
  if (m.startsWith('claude') || m.includes('anthropic')) return 'anthropic';
  if (m.startsWith('gpt') || m.startsWith('o1') || m.startsWith('o3') || m.includes('openai'))
    return 'openai';
  if (m.startsWith('gemini') || m.includes('google')) return 'google';
  return 'other';
}

/** Equivalent cost in micro-USD for one class: `tokens × rate / 1e6`, rounded
 * half-up. Mirrors the Rust `cost_micros_for_class`; null when unpriced. */
export function costMicrosForClass(
  tokens: number,
  rateMicrosPerMtok: number | null | undefined,
): number | null {
  if (rateMicrosPerMtok === null || rateMicrosPerMtok === undefined) return null;
  // tokens × micro-USD-per-million / 1e6, rounded to nearest micro-USD so tiny
  // per-token costs do not systematically round down to zero.
  return Math.round((tokens * rateMicrosPerMtok) / 1_000_000);
}

/**
 * Derive the equivalent-API-cost view from the served-token facts and rate
 * table. Groups facts by `(account, model)`, sums each class into the retained
 * token table, prices each class against the rate table, and aggregates the cost
 * per subscription, per provider, and globally. Unpriced models (no rate entry)
 * are reported tokens-only. This is the WebUI twin of
 * `EquivalentCostReport::build`.
 */
function deriveEquivalentCost(payload: PlatformAnalyticsPayload): EquivalentCostView {
  const rates = new Map<string, ModelRate>();
  for (const r of payload.rateTable) rates.set(r.model, r);

  // account → model → breakdown
  const grouped = new Map<string, Map<string, ModelTokenBreakdown>>();
  for (const f of payload.servedTokens) {
    if (f.tokens === 0) continue;
    const accountKey = f.account ?? UNATTRIBUTED_ACCOUNT;
    let models = grouped.get(accountKey);
    if (!models) {
      models = new Map();
      grouped.set(accountKey, models);
    }
    let bd = models.get(f.model);
    if (!bd) {
      bd = { input: 0, output: 0, cached: 0, total: 0 };
      models.set(f.model, bd);
    }
    bd[f.direction] += f.tokens;
    bd.total += f.tokens;
  }

  const perProvider = new Map<string, number>();
  const unpriced: UnpricedModel[] = [];
  let globalCost = 0;
  let globalTokens = 0;

  const perSubscription: SubscriptionCostView[] = [...grouped.entries()]
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
    .map(([account, modelsMap]) => {
      const models: ModelCostView[] = [...modelsMap.entries()]
        .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
        .map(([model, tokens]) => {
          const rate = rates.get(model);
          // A model priced for at least one class gets a Some cost (summed over
          // its priced classes); a model with NO rate entry is left unpriced.
          const inputCost = costMicrosForClass(tokens.input, rate?.inputMicrosPerMtok);
          const outputCost = costMicrosForClass(tokens.output, rate?.outputMicrosPerMtok);
          const cachedCost = costMicrosForClass(tokens.cached, rate?.cachedMicrosPerMtok);
          const priced = inputCost !== null || outputCost !== null || cachedCost !== null;
          const costMicrosUsd = priced
            ? (inputCost ?? 0) + (outputCost ?? 0) + (cachedCost ?? 0)
            : null;

          if (costMicrosUsd !== null) {
            globalCost += costMicrosUsd;
            const provider = providerOf(model);
            perProvider.set(provider, (perProvider.get(provider) ?? 0) + costMicrosUsd);
          } else {
            unpriced.push({ account, model });
          }
          globalTokens += tokens.total;

          return { model, tokens, costMicrosUsd };
        });

      const totalCostMicrosUsd = models.reduce((acc, m) => acc + (m.costMicrosUsd ?? 0), 0);
      const totalTokens = models.reduce((acc, m) => acc + m.tokens.total, 0);
      return { account, models, totalCostMicrosUsd, totalTokens };
    });

  const perProviderCostMicrosUsd: LabeledMicros[] = [...perProvider.entries()]
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
    .map(([label, micros]) => ({ label, micros }));

  return {
    perSubscription,
    perProviderCostMicrosUsd,
    globalCostMicrosUsd: globalCost,
    globalTokens,
    unpriced,
  };
}

/** Per-user activity, sorted by user id (stable presentation order). */
function derivePerUserActivity(payload: PlatformAnalyticsPayload): UserActivityBreakdown[] {
  return payload.perUserActivity
    .map(a => ({ ...a, displayName: displayName(a.userId, a.displayName) }))
    .sort((x, y) => (x.userId < y.userId ? -1 : x.userId > y.userId ? 1 : 0));
}

/** Average concurrent sessions per user, sorted by descending concurrency. */
function derivePerUserConcurrency(payload: PlatformAnalyticsPayload): UserConcurrency[] {
  return payload.perUserConcurrency
    .map(c => ({ ...c, displayName: displayName(c.userId, c.displayName) }))
    .sort(
      (a, b) =>
        b.avgConcurrentSessions - a.avgConcurrentSessions ||
        (a.userId < b.userId ? -1 : a.userId > b.userId ? 1 : 0),
    );
}

/**
 * Build the commercial Analytics view from the platform-analytics payload.
 *
 * Pure — no fetching, no framework deps. Callers gate the *invocation* on the
 * `commercialAnalytics` platform capability so the whole derivation is absent in
 * open-source deployments.
 */
export function buildCommercialAnalyticsView(
  payload: PlatformAnalyticsPayload,
): CommercialAnalyticsView {
  return {
    perUserTokens: derivePerUserTokens(payload),
    equivalentCost: deriveEquivalentCost(payload),
    perUserActivity: derivePerUserActivity(payload),
    perUserConcurrency: derivePerUserConcurrency(payload),
  };
}

/** Select one user's token total from the derived view (scoping the per-user
 * token panel to a chosen user). Returns undefined when the user is absent. */
export function userTokenTotal(
  view: CommercialAnalyticsView,
  userId: string,
): UserTokenTotalView | undefined {
  return view.perUserTokens.find(u => u.userId === userId);
}
