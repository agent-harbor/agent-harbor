/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E: the admin breakage triage page (specs/Breakage-Ingestion-API.md
 * § WebUI page; milestone BI6 of
 * milestones/2026-10-23-Breakage-Ingestion-API.milestones.org).
 *
 * `e2e_admin_breakage_triage_flow`: against groups seeded through the real
 * ingest route, opens /admin/breakage, filters by provider, opens a group,
 * sees its per-version chart and reporter counts, resolves it with a fixed-in
 * version and adds a note; the list reflects the change.
 *
 * Everything is real. start-servers.sh runs `ah-breakage-ingest serve-ingest`
 * and `serve-triage` over an ephemeral Postgres, seeds three groups through
 * the public ingest routes (seed-breakage-ingest.mjs: three registered
 * installations, seven reports), and serves the separate admin-plane artifact
 * (webui/admin) on its own origin, whose dev server routes
 * /operator/v1/breakage/* to serve-triage. The browser loads the real
 * AdminApp, the real pages and the real admin client; the operator tokens are
 * real HS256 operator JWTs minted here under the run's platform secret, in
 * the claim shape of `ah_auth::create_operator_token`, and stored where the
 * admin client reads them (sessionStorage `ah_operator_token`).
 *
 * # Mocks
 *
 * None: no `page.route` interception and no fixture server. The REST calls
 * this file makes directly (to put the target group back to `open` when a
 * retry finds it resolved, and to confirm the stored result) go to the real
 * triage process.
 *
 * All values are invented: registry ids, versions like `0.7.3`, operator
 * subjects of `example.test`.
 */

import { createHmac } from 'node:crypto';
import { test, expect, type APIRequestContext, type Page } from '@playwright/test';

/** Read a value start-servers.sh exports, failing loudly without it. */
function requireEnv(name: string): string {
  const value = process.env[name];
  if (!value) {
    throw new Error(
      `${name} is not set. The admin breakage spec needs the breakage triage stack; run it via ` +
        `webui/e2e-tests/start-servers.sh with the platform submodule checked out.`,
    );
  }
  return value;
}

const OPERATOR_AUDIENCE = 'agent-harbor-operator';

/**
 * A real operator access token (HS256), with the claims
 * `ah_auth::create_operator_token` writes: sub, email, aud, iss, mfa, exp, iat.
 */
function operatorToken(subject: string, mfa: boolean): string {
  const secret = requireEnv('AH_E2E_BREAKAGE_JWT_SECRET');
  const issuer = requireEnv('AH_E2E_BREAKAGE_JWT_ISSUER');
  const now = Math.floor(Date.now() / 1000);
  const encode = (value: unknown) => Buffer.from(JSON.stringify(value)).toString('base64url');
  const header = encode({ alg: 'HS256', typ: 'JWT' });
  const payload = encode({
    sub: subject,
    email: `${subject}@operators.example.test`,
    aud: OPERATOR_AUDIENCE,
    iss: issuer,
    mfa,
    exp: now + 900,
    iat: now,
  });
  const signature = createHmac('sha256', secret).update(`${header}.${payload}`).digest('base64url');
  return `${header}.${payload}.${signature}`;
}

interface GroupSummary {
  id: string;
  provider: string;
  status: string;
  fixed_in_version: string | null;
}

/** The one seeded group of `provider`, read from the real triage service. */
async function seededGroup(
  request: APIRequestContext,
  token: string,
  provider: string,
): Promise<GroupSummary> {
  const triage = requireEnv('AH_E2E_BREAKAGE_TRIAGE_URL');
  const response = await request.get(
    `${triage}/operator/v1/breakage/groups?provider=${encodeURIComponent(provider)}`,
    { headers: { Authorization: `Bearer ${token}` } },
  );
  expect(response.status()).toBe(200);
  const list = (await response.json()) as { items: GroupSummary[] };
  expect(list.items).toHaveLength(1);
  return list.items[0]!;
}

/** Make the admin client in `page` authenticate with `token`. */
async function signInAsOperator(page: Page, token: string): Promise<void> {
  await page.addInitScript(value => {
    try {
      window.sessionStorage.setItem('ah_operator_token', value);
    } catch {
      // about:blank and other opaque origins have no session storage.
    }
  }, token);
}

test.describe('Admin breakage triage', () => {
  test.describe.configure({ mode: 'serial' });
  // The admin artifact's dev server transforms the pages on first load.
  test.setTimeout(180_000);

  test('e2e_admin_breakage_triage_flow', async ({ page, request }, testInfo) => {
    const adminPlane = requireEnv('AH_E2E_ADMIN_PLANE_URL');
    const triage = requireEnv('AH_E2E_BREAKAGE_TRIAGE_URL');
    expect(requireEnv('AH_E2E_BREAKAGE_SEEDED_GROUPS')).toBe('3');
    const token = operatorToken('operator-e2e', true);

    // A retry finds the target already resolved by the previous attempt: put
    // it back to open through the real REST route first.
    let target = await seededGroup(request, token, 'anthropic');
    if (target.status !== 'open') {
      const reopened = await request.patch(`${triage}/operator/v1/breakage/groups/${target.id}`, {
        headers: { Authorization: `Bearer ${token}` },
        data: { status: 'open' },
      });
      expect(reopened.status()).toBe(200);
      target = await seededGroup(request, token, 'anthropic');
    }
    expect(target.status).toBe('open');

    // Observe (never intercept) the writes the page sends.
    const writes: { method: string; path: string; idempotencyKey: string | undefined }[] = [];
    page.on('request', req => {
      const url = new URL(req.url());
      if (url.pathname.startsWith('/operator/v1/breakage/') && req.method() !== 'GET') {
        writes.push({
          method: req.method(),
          path: url.pathname,
          idempotencyKey: req.headers()['idempotency-key'],
        });
      }
    });

    await signInAsOperator(page, token);
    await page.goto(`${adminPlane}/admin/breakage`);

    // The three seeded groups, their sums labelled "at least".
    const rows = page.getByTestId('breakage-row');
    await expect(rows).toHaveCount(3, { timeout: 60_000 });
    for (const occurrences of await page
      .getByTestId('breakage-row-occurrences')
      .allTextContents()) {
      expect(occurrences).toMatch(/^at least [\d,]+$/);
    }

    // Filter by provider.
    await page.getByTestId('breakage-filter-provider').fill('anthropic');
    await page.getByTestId('breakage-filter-apply').click();
    await expect(rows).toHaveCount(1);
    const row = rows.first();
    await expect(row).toHaveAttribute('data-provider', 'anthropic');
    await expect(row).toHaveAttribute('data-group-id', target.id);
    // 10 + 100 + 1 + 10 from three installations.
    await expect(row.getByTestId('breakage-row-occurrences')).toHaveText('at least 121');
    await expect(row.getByTestId('breakage-row-reporters')).toHaveText('3 (0 established)');

    // Open the group.
    await row.getByTestId('breakage-group-link').click();
    await expect(page).toHaveURL(`${adminPlane}/admin/breakage/${target.id}`);
    await expect(page.getByTestId('breakage-detail-title')).toContainText('anthropic', {
      timeout: 30_000,
    });
    await expect(page.getByTestId('breakage-occurrences')).toHaveText('at least 121');
    await expect(page.getByTestId('breakage-reports')).toHaveText('4');
    await expect(page.getByTestId('breakage-distinct-reporters')).toHaveText('3');
    await expect(page.getByTestId('breakage-established-reporters')).toHaveText('0');

    // The per-version daily chart: 0.7.2 two days ago, 0.7.3 since.
    const legend = page.getByTestId('breakage-chart-legend-item');
    await expect(legend).toHaveCount(2);
    expect(await legend.evaluateAll(items => items.map(item => item.dataset['version']))).toEqual([
      '0.7.2',
      '0.7.3',
    ]);
    const days = page.getByTestId('breakage-chart-day');
    await expect(days).toHaveCount(3);
    expect(await days.evaluateAll(items => items.map(item => item.dataset['total']))).toEqual([
      '10',
      '101',
      '10',
    ]);
    const segments = page.getByTestId('breakage-chart-segment');
    expect(
      await segments.evaluateAll(items =>
        items.map(item => `${item.dataset['version']}:${item.dataset['occurrences']}`),
      ),
    ).toEqual(['0.7.2:10', '0.7.3:101', '0.7.3:10']);

    // Resolve with a fixed-in version.
    await expect(page.getByTestId('breakage-controls-disabled-reason')).toHaveCount(0);
    await page.getByTestId('breakage-fixed-in-input').fill('0.7.4');
    await page.getByTestId('breakage-action-resolve').click();
    await expect(
      page.getByTestId('breakage-detail-status').locator('[data-status]'),
    ).toHaveAttribute('data-status', 'resolved');
    await expect(page.getByTestId('breakage-fixed-in')).toHaveText('0.7.4');
    await expect(page.getByTestId('breakage-action-reopen')).toBeEnabled();
    await expect(page.getByTestId('breakage-action-resolve')).toHaveCount(0);
    await expect(page.getByTestId('breakage-history-entry').last()).toContainText(
      'open → resolved by operator-e2e',
    );

    // Add a note.
    // Unique per attempt: a retry (or a repetition) finds the earlier notes.
    const noteText = `Parser fix shipped in 0.7.4 (attempt ${testInfo.retry}.${testInfo.repeatEachIndex}, ${Date.now()}).`;
    await page.getByTestId('breakage-note-input').fill(noteText);
    await page.getByTestId('breakage-note-submit').click();
    await expect(page.getByTestId('breakage-note-body').filter({ hasText: noteText })).toHaveCount(
      1,
    );
    await expect(page.getByTestId('breakage-note-input')).toHaveValue('');

    // Both writes carried an Idempotency-Key.
    expect(writes.map(write => `${write.method} ${write.path}`)).toEqual([
      `PATCH /operator/v1/breakage/groups/${target.id}`,
      `POST /operator/v1/breakage/groups/${target.id}/notes`,
    ]);
    for (const write of writes) {
      expect(write.idempotencyKey).toMatch(/^[0-9a-f-]{32,36}$/);
    }

    // The list reflects the change.
    await page.getByTestId('breakage-back-to-list').click();
    await expect(page).toHaveURL(`${adminPlane}/admin/breakage`);
    const listed = page.locator(`[data-testid="breakage-row"][data-group-id="${target.id}"]`);
    await expect(listed).toHaveAttribute('data-status', 'resolved', { timeout: 30_000 });
    await page.getByTestId('breakage-filter-status-resolved').check();
    await page.getByTestId('breakage-filter-apply').click();
    await expect(rows).toHaveCount(1);
    await expect(rows.first()).toHaveAttribute('data-group-id', target.id);
    await page.getByTestId('breakage-filter-status-resolved').uncheck();
    await page.getByTestId('breakage-filter-status-open').check();
    await page.getByTestId('breakage-filter-apply').click();
    await expect(rows).toHaveCount(2);
    await expect(listed).toHaveCount(0);

    // And so does the service.
    const stored = await request.get(`${triage}/operator/v1/breakage/groups/${target.id}`, {
      headers: { Authorization: `Bearer ${token}` },
    });
    expect(stored.status()).toBe(200);
    const detail = (await stored.json()) as {
      status: string;
      fixed_in_version: string | null;
      notes: { body: string; author: string }[];
    };
    expect(detail.status).toBe('resolved');
    expect(detail.fixed_in_version).toBe('0.7.4');
    expect(detail.notes.filter(note => note.body === noteText)).toEqual([
      expect.objectContaining({ author: 'operator-e2e' }),
    ]);
  });

  test('e2e_admin_breakage_controls_disabled_without_mfa', async ({ page, request }) => {
    const adminPlane = requireEnv('AH_E2E_ADMIN_PLANE_URL');
    const triage = requireEnv('AH_E2E_BREAKAGE_TRIAGE_URL');
    const token = operatorToken('operator-e2e-no-mfa', false);
    // Any operator token reads.
    const target = await seededGroup(request, token, 'openai-chatgpt');

    await signInAsOperator(page, token);
    await page.goto(`${adminPlane}/admin/breakage/${target.id}`);
    await expect(page.getByTestId('breakage-detail-title')).toContainText('openai-chatgpt', {
      timeout: 60_000,
    });

    const reason = page.getByTestId('breakage-controls-disabled-reason');
    await expect(reason).toContainText('breakage.triage');
    await expect(reason).toContainText('multi-factor authentication');
    for (const action of ['acknowledge', 'resolve', 'ignore']) {
      await expect(page.getByTestId(`breakage-action-${action}`)).toBeDisabled();
    }
    await expect(page.getByTestId('breakage-note-input')).toBeDisabled();
    await expect(page.getByTestId('breakage-note-submit')).toBeDisabled();
    // Without breakage.revoke the service sends no reporter hashes.
    await expect(page.getByTestId('breakage-reporters')).toHaveCount(0);

    // The service enforces the same rule the UI shows.
    const refused = await request.patch(`${triage}/operator/v1/breakage/groups/${target.id}`, {
      headers: { Authorization: `Bearer ${token}` },
      data: { status: 'acknowledged' },
    });
    expect(refused.status()).toBe(403);
    expect(((await refused.json()) as { type: string }).type).toBe('about:blank#permission_denied');
  });
});
