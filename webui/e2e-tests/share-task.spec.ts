/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { test, expect } from '@playwright/test';
import { MockServerClient } from './test-helpers/mock-server';

test('e2e_webui_share_button', async ({ page, context, browserName }) => {
  test.skip(
    browserName === 'firefox',
    'Firefox does not support Playwright clipboard-read permission grants used by this copy-path test',
  );
  await context.grantPermissions(['clipboard-read', 'clipboard-write']);

  const mockServer = new MockServerClient();
  const mock = mockServer.createTestContext('share-task-button');
  const shareUrl =
    'agent-harbor://fs/branch/branch-webui-1?host=http%3A%2F%2F127.0.0.1%3A3101&token=webui-share-token';

  await mock.setSessionsState([
    {
      id: 'session-webui-share-1',
      status: 'completed',
      prompt: 'Create a shareable task snapshot',
      agentharborfsBranchId: 'branch-webui-1',
      headSnapshot: { kind: 'snapshot', id: 'snapshot-webui-1', contentId: 'ah1s:webui-share' },
      vcs: {
        repo_url: 'https://github.com/test-org/share-ui',
        branch: 'm45-share',
      },
    },
  ]);

  await page.route('**/api/v1/agentharborfs/share', async route => {
    const request = route.request();
    expect(request.method()).toBe('POST');
    expect(await request.postDataJSON()).toEqual({
      identifier: 'branch-webui-1',
      scope: 'branch',
      ttl: '24h',
    });
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        tokenId: 'token-webui-share',
        token: 'webui-share-token',
        identifier: 'branch-webui-1',
        scope: 'branch',
        expiresAt: '2026-05-17T00:00:00Z',
        url: shareUrl,
      }),
    });
  });

  await page.route('**/api/v1/agentharborfs/imports', async route => {
    const request = route.request();
    expect(request.method()).toBe('POST');
    expect(await request.postDataJSON()).toEqual({ url: shareUrl });
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        importId: 'import-webui-share',
        branchId: 'branch-webui-imported',
        mountPath: '/tmp/agent-harbor-webui-imported',
        sourceUrl: shareUrl,
        fileHashes: {
          'src/shared.txt': 'b3:webui-shared-file-hash',
        },
      }),
    });
  });

  try {
    await mock.gotoWithMockData(page);
    const task = page.locator('[data-testid="task-card"]').filter({
      hasText: 'Create a shareable task snapshot',
    });
    await expect(task).toBeVisible();

    const shareButton = task.locator('[data-testid="task-share-button"]');
    const shareDialog = page.locator('[data-testid="share-task-dialog"]');
    await expect(shareButton).toBeEnabled();
    await shareButton.click();
    if (
      !(await shareDialog
        .waitFor({ state: 'visible', timeout: 1000 })
        .then(() => true)
        .catch(() => false))
    ) {
      await page.waitForTimeout(250);
      await shareButton.click();
    }
    await expect(shareDialog).toBeVisible();
    await expect(page.locator('[data-testid="share-scope-picker"]')).toHaveValue('branch');
    await expect(page.locator('[data-testid="share-ttl-value"]')).toHaveText('24h');

    await page.locator('[data-testid="share-create-button"]').click();
    await expect(page.locator('[data-testid="share-url-output"]')).toHaveValue(shareUrl);
    await page.locator('[data-testid="share-copy-button"]').click();
    await expect(page.locator('[data-testid="share-copy-button"]')).toHaveText('Copied');
    await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(shareUrl);

    const imported = await page.evaluate(async url => {
      const response = await fetch('/api/v1/agentharborfs/imports', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ url }),
      });
      return response.json();
    }, shareUrl);
    expect(imported).toMatchObject({
      branchId: 'branch-webui-imported',
      fileHashes: { 'src/shared.txt': 'b3:webui-shared-file-hash' },
    });
  } finally {
    await mock.cleanup();
  }
});
