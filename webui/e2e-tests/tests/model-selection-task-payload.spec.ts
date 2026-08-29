/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect, test } from '@playwright/test';

const submittedPrompt = 'Validate the selected Codex executor path';

test.describe('Model selection task payload', () => {
  let draftId: string | undefined;
  let draftPostCount = 0;
  let draftRouteArmed = false;
  let taskRouteArmed = false;
  let taskResponseFulfilled = false;

  test.beforeEach(async ({ page }) => {
    draftId = undefined;
    draftPostCount = 0;
    draftRouteArmed = false;
    taskRouteArmed = false;
    taskResponseFulfilled = false;
    const expectedDraftCreate = {
      prompt: '',
      repo: { mode: 'none' },
      agents: [],
      runtime: { type: 'local' },
      delivery: { mode: 'patch' },
    };

    await page.route('**/api/v1/drafts', async route => {
      if (route.request().method() === 'POST') {
        draftPostCount += 1;
      }
      await route.continue();
    });
    draftRouteArmed = true;

    await page.goto('/', { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 15_000,
    });

    // Exercise the public interaction that production uses instead of seeding
    // through Playwright's API client. The response and request are captured
    // together so a server success cannot mask a stale browser payload.
    const draftCreateResponse = page.waitForResponse(response => {
      const url = new URL(response.url());
      return response.request().method() === 'POST' && url.pathname === '/api/v1/drafts';
    });
    await page.getByRole('button', { name: /^New draft task \(.+\+N\)$/ }).click();
    const createResponse = await draftCreateResponse;
    expect(createResponse.status()).toBe(200);
    expect(draftPostCount).toBe(1);
    expect(createResponse.request().postDataJSON()).toEqual(expectedDraftCreate);
    const created = (await createResponse.json()) as Record<string, unknown>;
    const createdId = created['id'];
    if (typeof createdId !== 'string' || createdId.length === 0) {
      throw new Error('New draft interaction returned no non-empty durable draft id');
    }
    draftId = createdId;
    expect(created).toEqual({
      id: expect.any(String),
      ...expectedDraftCreate,
      createdAt: expect.any(String),
      updatedAt: expect.any(String),
    });

    await expect(page.locator(`#draft-task-${draftId}`)).toBeVisible({
      timeout: 15_000,
    });
  });

  test.afterEach(async ({ page, request }) => {
    if (taskRouteArmed) {
      await page.unroute('**/api/v1/tasks*');
    }
    if (draftRouteArmed) {
      await page.unroute('**/api/v1/drafts');
    }

    if (draftId) {
      const cleanupResponse = await request.delete(`/api/v1/drafts/${draftId}`);
      const expectedCleanupStatus = taskResponseFulfilled ? 404 : 204;
      if (cleanupResponse.status() !== expectedCleanupStatus) {
        throw new Error(
          `Expected cleanup status ${expectedCleanupStatus}, received ${cleanupResponse.status()} for durable draft ${draftId}: ${await cleanupResponse.text()}`,
        );
      }
    }
  });

  test('e2e_model_dropdown_increment_reaches_exact_codex_task_post', async ({ page }) => {
    const browserErrors: string[] = [];
    page.on('console', message => {
      if (message.type() === 'error') browserErrors.push(message.text());
    });
    page.on('pageerror', error => browserErrors.push(error.message));

    const draftCard = page.locator(`#draft-task-${draftId}`);
    const modelSelector = draftCard.locator('[data-testid="model-selector"]');

    await expect(draftCard).toHaveCount(1);
    await expect(
      draftCard.getByRole('textbox', { name: 'Task description', exact: true }),
    ).toHaveValue('');

    const promptSaveResponse = page.waitForResponse(
      response => {
        const url = new URL(response.url());
        return (
          response.request().method() === 'PUT' && url.pathname === `/api/v1/drafts/${draftId}`
        );
      },
      { timeout: 10_000 },
    );
    await draftCard
      .getByRole('textbox', { name: 'Task description', exact: true })
      .fill(submittedPrompt);
    await expect(draftCard.getByText('Prompt is required', { exact: true })).toHaveCount(0);
    expect((await promptSaveResponse).status()).toBe(200);
    await expect(
      draftCard.getByRole('status', { name: 'Save status: Saved', exact: true }),
    ).toBeVisible();

    const repositorySelector = draftCard.locator('[data-testid="repo-selector"]');
    const repositoryToggle = repositorySelector.getByRole('button', {
      name: 'Toggle Repository options',
      exact: true,
    });
    await expect(repositoryToggle).toHaveAttribute('aria-expanded', 'false');
    await repositoryToggle.click();
    await expect(repositoryToggle).toHaveAttribute('aria-expanded', 'true');
    const noRepositoryOption = page
      .getByRole('option', { name: 'No repository', exact: true })
      .filter({ visible: true });
    await expect(noRepositoryOption).toBeVisible();
    await noRepositoryOption.click();
    await expect(repositorySelector).toHaveAttribute('aria-label', 'Repository: No repository');

    const modelInput = modelSelector.getByRole('combobox', { name: 'Models', exact: true });
    await expect(modelInput).toBeVisible();
    await modelInput.fill('Codex latest');

    const increment = page.getByRole('button', {
      name: 'Increment Codex latest instances',
      exact: true,
    });
    await expect(increment).toBeVisible();
    await increment.click();

    await expect(
      modelSelector.getByRole('button', { name: 'Remove Codex latest', exact: true }),
    ).toBeVisible();
    await expect(modelSelector.getByText('×1', { exact: true })).toBeVisible();
    await modelInput.press('Escape');
    await expect(modelInput).toHaveAttribute('aria-expanded', 'false');

    // The enabled submit proves the connected DraftCardState received the same
    // selection; a visual badge alone is insufficient.
    const submit = draftCard.getByRole('button', { name: 'Create task', exact: true });
    await expect(submit).toBeEnabled();

    const expectedTaskBody = {
      prompt: submittedPrompt,
      repo: { mode: 'none' },
      runtime: { type: 'local' },
      agents: [{ type: 'codex', version: 'latest' }],
      output: { format: 'text', flavor: 'native' },
    };
    const taskResponseBody = {
      task_id: 'mv03-compatibility-intercepted-task',
      session_ids: ['mv03-compatibility-intercepted-session'],
      status: 'queued',
      links: {
        self: '/api/v1/tasks/mv03-compatibility-intercepted-task',
        events: '/api/v1/tasks/mv03-compatibility-intercepted-task/events',
        logs: '/api/v1/tasks/mv03-compatibility-intercepted-task/logs',
      },
    };
    let taskPostCount = 0;
    let routeViolation: Error | undefined;
    let resolveTaskPost!: () => void;
    let rejectTaskPost!: (error: Error) => void;
    const taskPost = new Promise<void>((resolve, reject) => {
      resolveTaskPost = resolve;
      rejectTaskPost = reject;
    });

    await page.route('**/api/v1/tasks*', async route => {
      taskPostCount += 1;
      try {
        expect(taskPostCount).toBe(1);
        const request = route.request();
        expect(request.method()).toBe('POST');
        const requestUrl = new URL(request.url());
        expect(`${requestUrl.pathname}${requestUrl.search}`).toBe('/api/v1/tasks');
        expect(request.postDataJSON()).toEqual(expectedTaskBody);

        await route.fulfill({
          status: 201,
          contentType: 'application/json',
          body: JSON.stringify(taskResponseBody),
        });
        taskResponseFulfilled = true;
        resolveTaskPost();
      } catch (error) {
        routeViolation = error instanceof Error ? error : new Error(String(error));
        rejectTaskPost(routeViolation);
        await route.abort();
      }
    });
    taskRouteArmed = true;

    const draftDeleteResponse = page.waitForResponse(response => {
      const url = new URL(response.url());
      return (
        response.request().method() === 'DELETE' && url.pathname === `/api/v1/drafts/${draftId}`
      );
    });
    await submit.click();

    await taskPost.catch(error => {
      throw new Error(
        `${error instanceof Error ? error.message : String(error)}; browser errors: ${browserErrors.join(' | ') || 'none'}`,
      );
    });
    expect((await draftDeleteResponse).status()).toBe(204);
    await expect(draftCard).toHaveCount(0);
    await expect(page.getByText(submittedPrompt, { exact: true })).toHaveCount(0);
    await expect(page.getByRole('listbox').filter({ hasText: submittedPrompt })).toHaveCount(0);
    expect(taskPostCount).toBe(1);
    expect(draftPostCount).toBe(1);
    expect(routeViolation).toBeUndefined();
  });
});
