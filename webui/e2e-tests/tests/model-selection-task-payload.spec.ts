/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect, test } from '@playwright/test';

const submittedPrompt = 'Validate the selected Codex executor path';

test.describe('Model selection task payload', () => {
  let draftId: string | undefined;
  let seededPrompt = '';
  let taskRouteArmed = false;
  let taskResponseFulfilled = false;

  test.beforeEach(async ({ page, request }, testInfo) => {
    draftId = undefined;
    taskRouteArmed = false;
    taskResponseFulfilled = false;
    seededPrompt = `Seeded durable MV03 compatibility draft ${testInfo.workerIndex}-${testInfo.retry}-${Date.now()}`;
    const expectedDraftCreate = {
      prompt: seededPrompt,
      repo: { mode: 'none' },
      agents: [],
      runtime: { type: 'local' },
      delivery: { mode: 'patch' },
    };

    // Seed through the production draft contract and its real durable store.
    // The mock-control draft map is not connected to this endpoint.
    const createResponse = await request.post('/api/v1/drafts', {
      data: expectedDraftCreate,
    });
    expect(createResponse.status()).toBe(200);
    const created = (await createResponse.json()) as Record<string, unknown>;
    const createdId = created['id'];
    if (typeof createdId !== 'string' || createdId.length === 0) {
      throw new Error('Real draft POST returned no non-empty draft id');
    }
    draftId = createdId;
    expect(created).toEqual({
      id: expect.any(String),
      ...expectedDraftCreate,
      createdAt: expect.any(String),
      updatedAt: expect.any(String),
    });

    await page.goto('/', { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 15_000,
    });
    await expect(page.locator(`#draft-task-${draftId}`)).toBeVisible({
      timeout: 15_000,
    });
  });

  test.afterEach(async ({ page, request }) => {
    if (taskRouteArmed) {
      await page.unroute('**/api/v1/tasks*');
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
    ).toHaveValue(seededPrompt);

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
    expect(routeViolation).toBeUndefined();
  });
});
