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

export interface AccountLimitsSeed {
  windows?: WindowSeed[];
  credentials?: CredentialFactsSeed[];
  /**
   * Accounts to add to the mock daemon's credential registry. A daemon lists
   * only its registry's accounts, so every account a spec expects to see must
   * be here; rows of any other account are stored but not shown.
   */
  registry?: RegistryAccountSeed[];
}

async function check(response: Response, what: string): Promise<Response> {
  if (!response.ok) {
    throw new Error(`${what} failed: ${response.status} ${await response.text()}`);
  }
  return response;
}

/**
 * Remove every account limits row of the mock's default organization, and every
 * registry account.
 */
export async function resetAccountLimits(): Promise<void> {
  await check(
    await fetch(`${getMockApiBaseUrl()}/__mock__/account-limits`, { method: 'DELETE' }),
    'reset account limits',
  );
}

/** Add registry accounts, then store observations and facts, as the proxy and collectors would. */
export async function seedAccountLimits(seed: AccountLimitsSeed): Promise<void> {
  const body = {
    windows: (seed.windows ?? []).map(window => ({ scope: '', ...window })),
    credentials: (seed.credentials ?? []).map(facts => ({ factors: [], ...facts })),
    registry: seed.registry ?? [],
  };
  await check(
    await fetch(`${getMockApiBaseUrl()}/__mock__/account-limits`, {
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
