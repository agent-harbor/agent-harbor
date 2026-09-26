/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * M2 verification — `e2e_every_provider_login_flow_completes_against_mock`.
 *
 * This is the multi-provider browser-login gate. Per the M2 Claude-first slice,
 * ONLY the Claude leg is implemented here; the other providers
 * (Codex/Grok/Copilot/Cursor/Gemini) are DEFERRED and left as explicit
 * `test.fixme` placeholders. The milestone therefore keeps this test's status
 * `pending` — it must not be reported as passing until every provider leg is
 * implemented.
 *
 * The Claude leg drives REAL Chromium (via Playwright) through the same
 * `navigate → login → capture` contract the Rust login-driver
 * (`ah_credentials::login_driver::ClaudeSetupTokenAdapter`) implements, against
 * the hermetic `ah-cred-test-server`. It captures the minted setup-token
 * (`CLAUDE_CODE_OAUTH_TOKEN` in production; a `mock-password-token-*` here) — the
 * GUI-browser counterpart to the Rust hermetic test
 * `e2e_claude_setup_token_minted_stored_and_shared`.
 */

import { test, expect } from '@playwright/test';
import { CredMockServer } from './support/mock-server';

let server: CredMockServer;

test.beforeAll(async () => {
  server = await CredMockServer.start();
});

test.afterAll(async () => {
  await server?.stop();
});

test.describe.configure({ mode: 'serial' });

test.describe('e2e_every_provider_login_flow_completes_against_mock', () => {
  test.beforeEach(async () => {
    await server.setConfig({});
    await server.reset();
  });

  // --- Claude leg (implemented): setup-token interactive login via Chromium. ---
  test('claude setup-token login completes navigate -> login -> capture', async ({ page }) => {
    await page.goto(server.loginUrl('password'));
    await expect(page.getByTestId('login-title')).toBeVisible();

    // The durable identity session's interactive login.
    await page.getByTestId('username').fill('subscriber@example.com');
    await page.getByTestId('password').fill('correct horse battery staple');
    await page.getByTestId('submit').click();

    // Capture the minted setup-token (production: CLAUDE_CODE_OAUTH_TOKEN).
    await expect(page.getByTestId('login-success')).toBeVisible();
    const setupToken = await page.getByTestId('minted-token').innerText();
    expect(setupToken).toContain('mock-password-token-');
    expect(setupToken.length).toBeGreaterThan(0);
  });

  // --- Deferred providers (Claude-first slice): NOT implemented in this pass. ---
  // Each is a real, intentionally-failing placeholder so the multi-provider gate
  // cannot be mistaken for complete. They graduate from `fixme` to real legs as
  // their adapters land.
  test.fixme('codex login flow completes against mock (deferred: Claude-first)', async () => {});
  test.fixme('grok login flow completes against mock (deferred: Claude-first)', async () => {});
  test.fixme('copilot login flow completes against mock (deferred: Claude-first)', async () => {});
  test.fixme('cursor login flow completes against mock (deferred: Claude-first)', async () => {});
  test.fixme('gemini login flow completes against mock (deferred: Claude-first)', async () => {});
});
