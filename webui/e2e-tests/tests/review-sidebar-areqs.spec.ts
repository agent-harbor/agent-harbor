/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FM16 / RS-AREQ9..RS-AREQ13: the changes sidebar's AREQs tab on `/changes`.
 * The sidebar runs on its in-memory ChangesApi mock until the ledger's REST
 * routes land (`?mock=1`), so this needs only the SSR/dev app.
 */

import { expect, test } from '@playwright/test';

const PROPOSED = 'proposal:sidebar-follows-page-scope';

test.describe('changes sidebar: AREQs', () => {
  test('a proposed AREQ shows on a page unrelated to its conversation, rewords, then approves with one click', async ({
    page,
  }) => {
    // Branch scope of a session that did not propose the AREQ (RS-AREQ9: proposals are global).
    await page.goto('/changes?scope=branch&session=ux-ledger&mock=1');
    const card = page.getByTestId(`areq-card-${PROPOSED}`);
    await expect(card).toBeVisible();
    await expect(page.getByRole('tab', { name: /AREQs/ })).toHaveAttribute('aria-selected', 'true');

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
    await page.goto('/changes?scope=manager&mock=1');
    await page.getByRole('tab', { name: /^Code/ }).click();
    await expect(page.locator('[data-testid^="scope-group-"]')).toHaveCount(3);
    await expect(page.getByTestId('scope-group-ux-ledger')).toContainText('landing');

    await page.goto('/changes?scope=branch&session=ux-changes&mock=1');
    await page.getByRole('tab', { name: /^Code/ }).click();
    await expect(page.getByTestId('scope-group-FM16')).toBeVisible();
    await page.getByTestId('changes-grouping').selectOption('commit');
    await expect(page.locator('[data-testid^="scope-group-"]')).toHaveCount(2);
  });
});
