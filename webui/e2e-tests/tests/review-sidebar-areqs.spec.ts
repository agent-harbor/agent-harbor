/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FM16 / RS-AREQ9..RS-AREQ13: the changes sidebar's AREQs tab on `/changes`.
 * The page reads the real REST routes (`/api/v1/areqs`, `/api/v1/manager/changes`,
 * `/api/v1/sessions/{id}/changes`); this spec answers them from the changes
 * stand-in (`changes-mock.ts`, stateful), so it needs only the SSR/dev app.
 */

import { expect, test, type Page } from '@playwright/test';

import { createMockChangesApi } from '../../app/src/components/changes-sidebar/changes-mock';

/** Serves the changes routes from one stateful stand-in for the whole test. */
async function serveChanges(page: Page): Promise<void> {
  const api = createMockChangesApi();
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const url = new URL(request.url());
    const path = url.pathname.replace(/^\/api\/v1/, '');
    const body = request.postData() ? JSON.parse(request.postData()!) : {};
    const areq = /^\/areqs\/([^/]+)(?:\/(approve|reject))?$/.exec(path);
    const session = /^\/sessions\/([^/]+)\/changes$/.exec(path);
    let answer: unknown;
    if (path === '/areqs') answer = await api.listAreqs();
    else if (areq && areq[2] === 'approve')
      answer = await api.approveAreq(decodeURIComponent(areq[1]!), body);
    else if (areq && areq[2] === 'reject')
      answer = await api.rejectAreq(decodeURIComponent(areq[1]!), body.reason);
    else if (areq && request.method() === 'PATCH')
      answer = await api.rewordAreq(decodeURIComponent(areq[1]!), body);
    else if (path === '/manager/changes') answer = { branches: await api.managerChanges() };
    else if (session) answer = await api.sessionChanges(decodeURIComponent(session[1]!));
    else if (path === '/changes/needs-you')
      answer = { items: await api.needsYou({ kind: 'manager' }) };
    else return route.continue();
    await route.fulfill({ json: answer });
  });
}

const PROPOSED = 'proposal:sidebar-follows-page-scope';

test.describe('changes sidebar: AREQs', () => {
  test('a proposed AREQ shows on a page unrelated to its conversation, rewords, then approves with one click', async ({
    page,
  }) => {
    await serveChanges(page);
    // Branch scope of a session that did not propose the AREQ (RS-AREQ9: proposals are global).
    await page.goto('/changes?scope=branch&session=ux-ledger');
    const card = page.getByTestId(`areq-card-${PROPOSED}`);
    await expect(card).toBeVisible();
    await expect(page.getByRole('tab', { name: /Requirements/ })).toHaveAttribute(
      'aria-selected',
      'true',
    );

    await page.getByTestId(`areq-reword-${PROPOSED}`).click();
    await page.getByTestId(`areq-editor-${PROPOSED}`).fill('Reworded by the operator.');
    await page.getByTestId(`areq-save-${PROPOSED}`).click();
    await expect(card).toContainText('Reworded by the operator.');

    await page.getByTestId(`areq-approve-${PROPOSED}`).click();
    await expect(page.getByTestId('areqs-needs-approval')).not.toContainText(
      'Reworded by the operator.',
    );

    await page.getByTestId('areqs-undelivered-toggle').click();
    await expect(page.getByTestId('areqs-undelivered')).toContainText(
      'The changes sidebar follows the page scope',
    );
  });

  test('the Manager scope groups changes by every active branch; a branch session by milestone then commit', async ({
    page,
  }) => {
    await serveChanges(page);
    await page.goto('/changes?scope=manager');
    await page.getByRole('tab', { name: /^Code/ }).click();
    await expect(page.locator('[data-testid^="scope-group-"]')).toHaveCount(3);
    await expect(page.getByTestId('scope-group-ux-ledger')).toContainText('landing');

    await page.goto('/changes?scope=branch&session=ux-changes');
    await page.getByRole('tab', { name: /^Code/ }).click();
    await expect(page.getByTestId('scope-group-FM16')).toBeVisible();
    await page.getByTestId('changes-filter-advanced-toggle').click();
    await page.getByTestId('changes-grouping').selectOption('commit');
    await expect(page.locator('[data-testid^="scope-group-"]')).toHaveCount(2);
  });
});
