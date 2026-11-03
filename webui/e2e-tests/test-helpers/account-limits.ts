/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E helpers for the account limits dashboard (Account-Limits-Dashboard AL5).
 *
 * They drive the mock REST server's account limits control routes
 * (`crates/ah-rest-server/src/mock_account_limits.rs`): seeding writes through
 * the real `AccountLimitStore` into the mock server's real database, so the
 * page reads the real `GET /api/v1/account-limits` handler and the real SSE
 * stream announces every later seed as `window_updated`. Signing in mints a
 * WebUI login code and redeems it through the real
 * `GET /api/v1/auth/ui-login`, which sets the `ah_ui_session` cookie the
 * data-endpoint gate accepts.
 *
 * The mock server holds a credential registry of its own, as a daemon does
 * (AL7): seeding adds accounts to it, and a reset empties it.
 *
 * Manual refresh (AL11b): a seed's `refresh` script installs the daemon's real
 * refresh scheduler in the mock, with one scripted collector in place of the
 * provider's usage API (`ScriptedUsageCollector`). The refresh routes, their
 * `202` / `409` decisions and the `refresh_started` / `refresh_finished`
 * events are the real ones; a reset removes the scheduler again.
 */

import type { BrowserContext } from '@playwright/test';

import { getMockApiBaseUrl } from './mock-server';

/** One window observation, in the store's wire spelling (`WindowValues`). */
export interface WindowSeed {
  account_id: string;
  agent: string;
  limit_provider: string;
  window_kind: string;
  scope?: string;
  label?: string | null;
  used_percent?: number | null;
  used?: number | null;
  limit_value?: number | null;
  unit?: string | null;
  status: 'ok' | 'warning' | 'limited' | 'unknown';
  reset_at_ms?: number | null;
  window_seconds?: number | null;
  observed_at_ms: number;
  source: string;
  source_detail?: string | null;
  device_id: string;
}

/** One device's credential facts (`CredentialFacts`). */
export interface CredentialFactsSeed {
  account_id: string;
  device_id: string;
  signed_in: 'signed_in' | 'signed_out' | 'invalid' | 'unknown';
  credential_kind?: string | null;
  access_expires_at_ms?: number | null;
  refresh_expires_at_ms?: number | null;
  issued_token_expires_at_ms?: number | null;
  session_expires_at_ms?: number | null;
  plan_tier?: string | null;
  last_verified_at_ms?: number | null;
  factors?: Array<{ kind: string; label: string; enrolled_at: number }>;
  observed_at_ms: number;
  source: string;
}

/** A credential registry account (the agent's CLI name and the account name). */
export interface RegistryAccountSeed {
  agent: string;
  name: string;
}

/** One collector's bookkeeping for an account. */
export interface CollectorSeed {
  account_id: string;
  /** `mock.usage_api` is the scripted collector ({@link SCRIPTED_COLLECTOR_ID}). */
  collector: string;
  next_due_at_ms?: number | null;
  last_attempt_at_ms?: number | null;
  last_success_at_ms?: number | null;
  consecutive_failures?: number;
  backoff_until_ms?: number | null;
  last_outcome?: string | null;
}

/** The scripted collector's id (`SCRIPTED_COLLECTOR_ID` in `mock_account_limits.rs`). */
export const SCRIPTED_COLLECTOR_ID = 'mock.usage_api';

/** One scripted answer of the mock's collector, by `outcome`. */
export type ScriptedAnswer =
  | {
      outcome: 'ok';
      windows: Array<{
        window_kind: string;
        scope?: string;
        used_percent: number;
        status?: 'ok' | 'warning' | 'limited' | 'unknown';
        reset_in_seconds: number;
      }>;
    }
  | { outcome: 'throttled'; retry_after_seconds?: number }
  | { outcome: 'signed_out' | 'invalid' | 'no_usage_scope' | 'drift' | 'error' };

/**
 * The mock's refresh script: per registry account id (Claude accounts only),
 * the collector's answers in order, the last one repeating. A registry
 * account that is not scripted has no stored credential, so a refresh of it
 * is refused as a daemon refuses one (`credential_unavailable`).
 */
export interface RefreshScriptSeed {
  answers: Record<string, ScriptedAnswer[]>;
  /** How long each call takes (at most 10 s), so the page sees it running. */
  call_delay_ms?: number;
}

export interface AccountLimitsSeed {
  windows?: WindowSeed[];
  credentials?: CredentialFactsSeed[];
  /**
   * Accounts to add to the mock daemon's credential registry. A daemon lists
   * only its registry's accounts, so every account a spec expects to see must
   * be here; rows of any other account are stored but not shown.
   */
  registry?: RegistryAccountSeed[];
  /** Collector bookkeeping (`account_limit_collector_state`), e.g. a backoff. */
  collectors?: CollectorSeed[];
  /** Script manual refresh (AL11b); see {@link RefreshScriptSeed}. */
  refresh?: RefreshScriptSeed;
}

async function check(response: Response, what: string): Promise<Response> {
  if (!response.ok) {
    throw new Error(`${what} failed: ${response.status} ${await response.text()}`);
  }
  return response;
}

/**
 * Remove every account limits row of the mock's default organization, and every
 * registry account. `baseUrl` names another mock server (AL41: the hub); the
 * page's mock daemon by default.
 */
export async function resetAccountLimits(baseUrl: string = getMockApiBaseUrl()): Promise<void> {
  await check(
    await fetch(`${baseUrl}/__mock__/account-limits`, { method: 'DELETE' }),
    'reset account limits',
  );
}

/**
 * Add registry accounts, then store observations and facts, as the proxy and
 * collectors would. `baseUrl` as for {@link resetAccountLimits}.
 */
export async function seedAccountLimits(
  seed: AccountLimitsSeed,
  baseUrl: string = getMockApiBaseUrl(),
): Promise<void> {
  const body = {
    windows: (seed.windows ?? []).map(window => ({ scope: '', ...window })),
    credentials: (seed.credentials ?? []).map(facts => ({ factors: [], ...facts })),
    registry: seed.registry ?? [],
    collectors: seed.collectors ?? [],
    ...(seed.refresh === undefined ? {} : { refresh: seed.refresh }),
  };
  await check(
    await fetch(`${baseUrl}/__mock__/account-limits`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    }),
    'seed account limits',
  );
}

/**
 * Sign the browser context in to the mock daemon the way `ah webui --open`
 * signs a browser in: redeem a one-time login code at
 * `/api/v1/auth/ui-login` through the WebUI's own origin, which stores the
 * `ah_ui_session` cookie in the context. The code is never logged.
 */
export async function signInWebUi(context: BrowserContext, baseURL: string): Promise<void> {
  const minted = await check(
    await fetch(`${getMockApiBaseUrl()}/__mock__/ui-login-code`, { method: 'POST' }),
    'mint a WebUI login code',
  );
  const { code } = (await minted.json()) as { code: string };
  const response = await context.request.get(
    `${baseURL}/api/v1/auth/ui-login?code=${encodeURIComponent(code)}`,
    { maxRedirects: 0 },
  );
  if (response.status() !== 303) {
    throw new Error(`the WebUI login exchange answered ${response.status()}, not 303`);
  }
  const cookies = await context.cookies(baseURL);
  if (!cookies.some(cookie => cookie.name === 'ah_ui_session')) {
    throw new Error('the WebUI login exchange set no ah_ui_session cookie');
  }
}
