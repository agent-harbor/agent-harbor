/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Browser-side counterpart of the Rust `ProviderLoginRunner`
 * (`ah_credentials::provider_login`): walks whatever sign-in page real Chromium
 * is on, by the same `data-testid` contract, until the caller's end condition.
 * Also the OAuth PKCE helpers the Codex/Grok/Gemini legs share.
 *
 * Invented identity only (the fixtures' own); no real account anywhere.
 */

import { createHash, randomBytes } from 'node:crypto';
import { expect, type Page } from '@playwright/test';

export const FIXTURE_EMAIL = 'subscriber@example.com';
export const FIXTURE_PASSWORD = 'correct horse battery staple';

export interface Pkce {
  verifier: string;
  challenge: string;
  state: string;
}

export function newPkce(): Pkce {
  const verifier = randomBytes(32).toString('base64url');
  return {
    verifier,
    challenge: createHash('sha256').update(verifier).digest('base64url'),
    state: randomBytes(16).toString('base64url'),
  };
}

export function authorizeUrl(
  endpoint: string,
  clientId: string,
  scope: string,
  pkce: Pkce,
  redirectUri: string,
): string {
  const url = new URL(endpoint);
  url.searchParams.set('response_type', 'code');
  url.searchParams.set('client_id', clientId);
  url.searchParams.set('redirect_uri', redirectUri);
  url.searchParams.set('scope', scope);
  url.searchParams.set('state', pkce.state);
  url.searchParams.set('code_challenge', pkce.challenge);
  url.searchParams.set('code_challenge_method', 'S256');
  return url.toString();
}

/** Redeem an authorization code at the fixture's token endpoint. */
export async function exchangeCode(
  tokenEndpoint: string,
  clientId: string,
  code: string,
  pkce: Pkce,
  redirectUri: string,
): Promise<Record<string, unknown>> {
  const resp = await fetch(tokenEndpoint, {
    method: 'POST',
    headers: { 'content-type': 'application/x-www-form-urlencoded' },
    body: new URLSearchParams({
      grant_type: 'authorization_code',
      code,
      redirect_uri: redirectUri,
      client_id: clientId,
      code_verifier: pkce.verifier,
    }),
  });
  expect(resp.status).toBe(200);
  return (await resp.json()) as Record<string, unknown>;
}

/** The code the redirect to the loopback listener carried, state checked. */
export function codeFromRedirect(url: string, pkce: Pkce): string {
  const parsed = new URL(url);
  expect(parsed.searchParams.get('error')).toBeNull();
  expect(parsed.searchParams.get('state')).toBe(pkce.state);
  const code = parsed.searchParams.get('code');
  expect(code).toBeTruthy();
  return code as string;
}

const STEPS = [
  'totp-title',
  'consent-title',
  'chooser-title',
  'signin-title',
  'password-title',
  'identifier-title',
] as const;
type Step = (typeof STEPS)[number];

async function currentStep(page: Page): Promise<Step | null> {
  for (const step of STEPS) {
    if (await page.getByTestId(step).isVisible()) return step;
  }
  return null;
}

export interface SignInOptions {
  /** True once the flow reached its end page. */
  until: (page: Page) => boolean | Promise<boolean>;
  /** The client the consent page must name; anything else is not approved. */
  expectedClient?: string;
  /** The second-factor code to enter, when a factor is available. */
  totp?: () => string;
  /** The account the chooser must select. */
  account?: string;
}

/**
 * Walk the sign-in pages from where `page` is to `until`. Fails on a rejected
 * submission, a flagged browser, an unknown page or too many steps; never
 * invents a second factor.
 */
export async function driveSignIn(page: Page, options: SignInOptions): Promise<void> {
  let previous: Step | null = null;
  for (let i = 0; i < 12; i++) {
    await page.waitForLoadState('domcontentloaded');
    if (await options.until(page)) return;
    if (await page.getByTestId('automation-flagged').isVisible()) {
      throw new Error('the provider flagged the browser as automated');
    }
    const step = await currentStep(page);
    if (!step) throw new Error(`not a sign-in step: ${page.url()}`);
    if (await page.getByTestId('login-error').isVisible()) {
      throw new Error(`the provider rejected the ${step} step`);
    }
    if (step === previous) throw new Error(`the ${step} step repeated without an error`);
    previous = step;
    switch (step) {
      case 'identifier-title':
        await page.getByTestId('email').fill(FIXTURE_EMAIL);
        await page.getByTestId('identifier-continue').click();
        break;
      case 'password-title':
        await page.getByTestId('password').fill(FIXTURE_PASSWORD);
        await page.getByTestId('password-continue').click();
        break;
      case 'signin-title':
        await page.getByTestId('email').fill(FIXTURE_EMAIL);
        await page.getByTestId('password').fill(FIXTURE_PASSWORD);
        await page.getByTestId('submit').click();
        break;
      case 'totp-title':
        if (!options.totp) throw new Error('a second factor was asked and none is available');
        await page.getByTestId('totp-code').fill(options.totp());
        await page.getByTestId('totp-submit').click();
        break;
      case 'chooser-title': {
        const accounts = await page.getByTestId('chooser-account').allInnerTexts();
        const wanted = options.account ?? FIXTURE_EMAIL;
        if (!accounts.includes(wanted)) throw new Error('the chooser does not list the account');
        await page.getByTestId('chooser-continue').click();
        break;
      }
      case 'consent-title': {
        if (options.expectedClient) {
          await expect(page.getByTestId('consent-client')).toHaveText(options.expectedClient);
        }
        await page.getByTestId('consent-allow').click();
        break;
      }
    }
  }
  throw new Error('the sign-in did not finish within 12 pages');
}

/** The fixture-hosted stand-in for the CLI's loopback listener (a loopback redirect URI). */
export const callbackUri = (baseUrl: string, provider: string): string =>
  `${baseUrl}/vendor/${provider}/oauth/callback`;

export const reachedRedirect =
  (redirectUri: string) =>
  (page: Page): boolean =>
    page.url().startsWith(redirectUri);
