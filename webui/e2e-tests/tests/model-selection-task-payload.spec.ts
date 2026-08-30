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
  let releaseDraftRefresh: (() => void) | undefined;
  let draftRefreshIntercepted: Promise<void>;
  let draftRefreshCompleted: Promise<void>;
  let draftRefreshWasIntercepted = false;
  let browserDraftGetCount = 0;
  let taskRouteArmed = false;
  let taskResponseFulfilled = false;

  test.beforeEach(async ({ page }) => {
    draftId = undefined;
    draftPostCount = 0;
    draftRouteArmed = false;
    releaseDraftRefresh = undefined;
    draftRefreshWasIntercepted = false;
    browserDraftGetCount = 0;
    taskRouteArmed = false;
    taskResponseFulfilled = false;
    const expectedDraftCreate = {
      prompt: '',
      repo: { mode: 'none' },
      agents: [],
      runtime: { type: 'local' },
      delivery: { mode: 'patch' },
    };

    let resolveRefreshIntercepted!: () => void;
    let resolveRefreshCompleted!: () => void;
    let rejectRefreshCompleted!: (error: Error) => void;
    let resolveRefreshRelease!: () => void;
    let refreshWasIntercepted = false;
    draftRefreshIntercepted = new Promise(resolve => {
      resolveRefreshIntercepted = resolve;
    });
    draftRefreshCompleted = new Promise((resolve, reject) => {
      resolveRefreshCompleted = resolve;
      rejectRefreshCompleted = reject;
    });
    const refreshRelease = new Promise<void>(resolve => {
      resolveRefreshRelease = resolve;
    });
    releaseDraftRefresh = resolveRefreshRelease;

    // This E2E harness renders the SSR route, so Dashboard route data stays
    // server-side and the pre-store provider refresh is skipped; TaskFeed's
    // onMount reconciliation is browser GET #1. The successful public POST
    // then dispatches browser GET #2. Hold the first collection GET after that
    // exact POST so the barrier cannot drift to initialization. The deployed
    // CSR adds its browser route-data request before the same semantic
    // post-create reconciliation, making it browser GET #3 there. Both paths
    // exercise the identical LiveStore same-ID object replacement that
    // disposed the connected card.
    await page.route('**/api/v1/drafts*', async route => {
      const requestUrl = new URL(route.request().url());
      if (route.request().method() === 'POST' && requestUrl.pathname === '/api/v1/drafts') {
        draftPostCount += 1;
      }
      if (route.request().method() === 'GET' && requestUrl.pathname === '/api/v1/drafts') {
        browserDraftGetCount += 1;
      }

      if (
        !refreshWasIntercepted &&
        route.request().method() === 'GET' &&
        requestUrl.pathname === '/api/v1/drafts' &&
        draftPostCount === 1
      ) {
        refreshWasIntercepted = true;
        draftRefreshWasIntercepted = true;
        resolveRefreshIntercepted();
        await refreshRelease;
        try {
          const response = await route.fetch();
          await route.fulfill({ response });
          resolveRefreshCompleted();
        } catch (error) {
          const refreshError = error instanceof Error ? error : new Error(String(error));
          rejectRefreshCompleted(refreshError);
          throw refreshError;
        }
        return;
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

    const hydratedDraftCard = page.getByTestId('draft-task-card');
    await expect(hydratedDraftCard).toHaveCount(1, {
      timeout: 15_000,
    });
    await expect(hydratedDraftCard).toHaveAttribute('id', `draft-task-${draftId}`);
    await draftRefreshIntercepted;
  });

  test.afterEach(async ({ page, request }) => {
    // An assertion failure before the deliberate release must not leave the
    // real post-create collection request suspended during teardown.
    releaseDraftRefresh?.();
    if (draftRefreshWasIntercepted) {
      await draftRefreshCompleted.catch(() => undefined);
    }

    if (taskRouteArmed) {
      await page.unroute('**/api/v1/tasks*');
    }
    if (draftRouteArmed) {
      await page.unroute('**/api/v1/drafts*');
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

  test('e2e_model_dropdown_increment_reaches_exact_codex_task_post', async ({ page, request }) => {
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

    const codexOption = page
      .getByRole('option', {
        name: 'Codex latest Decrease Codex latest instances 0 Increment Codex latest instances',
        exact: true,
      })
      .filter({ visible: true });
    await expect(codexOption).toHaveCount(1);
    await expect(codexOption).toBeVisible();
    const increment = codexOption.getByRole('button', {
      name: 'Increment Codex latest instances',
      exact: true,
    });
    await expect(increment).toBeVisible();

    const originalCard = await draftCard.elementHandle();
    const originalSelector = await modelSelector.elementHandle();
    expect(originalCard).not.toBeNull();
    expect(originalSelector).not.toBeNull();

    // Publish a changed server-backed value before allowing the held refresh
    // to deserialize and replace the DraftTask object in LiveStore.
    const refreshedPrompt = `${submittedPrompt} after same-ID server refresh`;
    const replacementResponse = await request.put(`/api/v1/drafts/${draftId}`, {
      data: {
        prompt: refreshedPrompt,
        repo: { mode: 'none' },
        agents: [],
        runtime: { type: 'local' },
        delivery: { mode: 'patch' },
      },
    });
    expect(replacementResponse.status()).toBe(200);
    expect((await replacementResponse.json()) as Record<string, unknown>).toMatchObject({
      id: draftId,
      prompt: refreshedPrompt,
    });

    releaseDraftRefresh?.();
    await draftRefreshCompleted;
    expect(browserDraftGetCount).toBe(2);
    await expect(
      draftCard.getByRole('textbox', { name: 'Task description', exact: true }),
    ).toHaveValue(refreshedPrompt);
    expect(
      await draftCard.evaluate((current, original) => current === original, originalCard!),
    ).toBe(true);
    expect(
      await modelSelector.evaluate((current, original) => current === original, originalSelector!),
    ).toBe(true);
    await expect(modelInput).toBeFocused();
    await expect(modelInput).toHaveAttribute('aria-expanded', 'true');
    await expect(codexOption).toBeVisible();
    await expect(increment).toBeVisible();

    const expectedSelectionUpdate = {
      prompt: refreshedPrompt,
      repo: { mode: 'none' },
      agents: [{ type: 'codex', version: 'latest', instances: 1 }],
      runtime: { type: 'local' },
      delivery: { mode: 'patch' },
    };
    const selectionUpdates: unknown[] = [];
    const recordSelectionUpdate = (selectionRequest: import('@playwright/test').Request) => {
      const url = new URL(selectionRequest.url());
      if (selectionRequest.method() !== 'PUT' || url.pathname !== `/api/v1/drafts/${draftId}`) {
        return;
      }
      const body = selectionRequest.postDataJSON() as { agents?: unknown[] };
      if (body.agents?.length) selectionUpdates.push(body);
    };
    page.on('request', recordSelectionUpdate);
    const selectionSaveResponse = page.waitForResponse(response => {
      const url = new URL(response.url());
      if (response.request().method() !== 'PUT' || url.pathname !== `/api/v1/drafts/${draftId}`) {
        return false;
      }
      const body = response.request().postDataJSON() as { agents?: unknown[] };
      return body.agents?.length === 1;
    });
    await increment.click();

    await expect(
      modelSelector.getByRole('button', { name: 'Remove Codex latest', exact: true }),
    ).toBeVisible();
    await expect(modelSelector.getByText('×1', { exact: true })).toBeVisible();
    expect((await selectionSaveResponse).status()).toBe(200);
    expect(selectionUpdates).toEqual([expectedSelectionUpdate]);
    await modelInput.press('Escape');
    await expect(modelInput).toHaveAttribute('aria-expanded', 'false');

    // The enabled submit proves the connected DraftCardState received the same
    // selection; a visual badge alone is insufficient.
    const submit = draftCard.getByRole('button', { name: 'Create task', exact: true });
    await expect(submit).toBeEnabled();

    const expectedTaskBody = {
      prompt: refreshedPrompt,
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
    await expect(page.getByText(refreshedPrompt, { exact: true })).toHaveCount(0);
    await expect(page.getByRole('listbox').filter({ hasText: refreshedPrompt })).toHaveCount(0);
    expect(taskPostCount).toBe(1);
    expect(draftPostCount).toBe(1);
    expect(routeViolation).toBeUndefined();
    // Observe through task creation and durable-draft deletion so a delayed
    // duplicate selection save cannot escape the exact cardinality contract.
    expect(selectionUpdates).toEqual([expectedSelectionUpdate]);
    page.off('request', recordSelectionUpdate);
  });
});

test.describe('Draft prompt post-create refresh', () => {
  test('keeps the dirty prompt through its exact save and task payload', async ({
    page,
    request,
  }) => {
    const localPrompt = `O14 local prompt ${Date.now()}`;
    let createdDraftId: string | undefined;
    let createRequestBody: unknown;
    let refreshCaptured = false;
    let taskRouteArmed = false;
    let taskResponseFulfilled = false;
    let releaseRefresh!: () => void;
    let resolveRefreshCaptured!: () => void;
    let resolveRefreshCompleted!: () => void;
    let rejectRefreshCompleted!: (error: Error) => void;
    let recordDraftUpdate:
      | ((browserRequest: import('@playwright/test').Request) => void)
      | undefined;
    let testFailure: unknown;
    const cleanupFailures: unknown[] = [];
    const refreshRelease = new Promise<void>(resolve => {
      releaseRefresh = resolve;
    });
    const staleRefreshCaptured = new Promise<void>(resolve => {
      resolveRefreshCaptured = resolve;
    });
    const staleRefreshCompleted = new Promise<void>((resolve, reject) => {
      resolveRefreshCompleted = resolve;
      rejectRefreshCompleted = reject;
    });

    await page.goto('/', { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 15_000,
    });

    // Route only after hydration so the next draft GET is the refresh caused by
    // the public New task action. Capture its real server response immediately,
    // while the new durable draft still has an empty prompt, and publish that
    // stale response only after the user has edited the public textarea.
    await page.route('**/api/v1/drafts*', async route => {
      const browserRequest = route.request();
      const requestUrl = new URL(browserRequest.url());

      if (browserRequest.method() === 'POST' && requestUrl.pathname === '/api/v1/drafts') {
        createRequestBody = browserRequest.postDataJSON();
        const response = await route.fetch();
        const created = (await response.json()) as Record<string, unknown>;
        if (typeof created['id'] !== 'string' || created['id'].length === 0) {
          throw new Error('Public draft creation returned no non-empty draft id');
        }
        createdDraftId = created['id'];
        await route.fulfill({ response });
        return;
      }

      if (
        !refreshCaptured &&
        createdDraftId !== undefined &&
        browserRequest.method() === 'GET' &&
        requestUrl.pathname === '/api/v1/drafts'
      ) {
        refreshCaptured = true;
        try {
          // Fetch before the release barrier so the response body is the exact
          // post-create empty-prompt snapshot, regardless of later saves.
          const response = await route.fetch();
          resolveRefreshCaptured();
          await refreshRelease;
          await route.fulfill({ response });
          resolveRefreshCompleted();
        } catch (error) {
          const refreshError = error instanceof Error ? error : new Error(String(error));
          rejectRefreshCompleted(refreshError);
          throw refreshError;
        }
        return;
      }

      await route.continue();
    });

    try {
      await page.getByRole('button', { name: /^New draft task \(/ }).click();
      await staleRefreshCaptured;

      expect(createRequestBody).toEqual({
        prompt: '',
        repo: { mode: 'none' },
        agents: [],
        runtime: { type: 'local' },
        delivery: { mode: 'patch' },
      });

      const draftCard = page.locator(`#draft-task-${createdDraftId}`);
      const promptInput = draftCard.getByRole('textbox', {
        name: 'Task description',
        exact: true,
      });
      await expect(draftCard).toHaveCount(1);
      await expect(promptInput).toHaveValue('');

      const draftUpdates: unknown[] = [];
      recordDraftUpdate = (browserRequest: import('@playwright/test').Request) => {
        const requestUrl = new URL(browserRequest.url());
        if (
          browserRequest.method() === 'PUT' &&
          requestUrl.pathname === `/api/v1/drafts/${createdDraftId}`
        ) {
          draftUpdates.push(browserRequest.postDataJSON());
        }
      };
      page.on('request', recordDraftUpdate);

      const promptSaveResponse = page.waitForResponse(
        response => {
          const requestUrl = new URL(response.url());
          if (
            response.request().method() !== 'PUT' ||
            requestUrl.pathname !== `/api/v1/drafts/${createdDraftId}`
          ) {
            return false;
          }
          const body = response.request().postDataJSON() as { prompt?: unknown };
          return body.prompt === localPrompt;
        },
        { timeout: 10_000 },
      );

      await promptInput.fill(localPrompt);
      releaseRefresh();
      await staleRefreshCompleted;
      // Let the fetch continuation and Solid reconciliation run without an
      // arbitrary sleep; the 500 ms debounce must still be pending.
      await page.evaluate(
        () =>
          new Promise<void>(resolve => {
            requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
          }),
      );

      expect(draftUpdates).toEqual([]);
      await expect(promptInput).toHaveValue(localPrompt);
      await expect(
        draftCard.getByRole('status', { name: 'Save status: Unsaved', exact: true }),
      ).toBeVisible();

      expect((await promptSaveResponse).status()).toBe(200);
      const expectedPromptUpdate = {
        prompt: localPrompt,
        repo: { mode: 'none' },
        agents: [],
        runtime: { type: 'local' },
        delivery: { mode: 'patch' },
      };
      expect(draftUpdates).toEqual([expectedPromptUpdate]);
      await expect(
        draftCard.getByRole('status', { name: 'Save status: Saved', exact: true }),
      ).toBeVisible();
      await expect(promptInput).toHaveValue(localPrompt);

      const modelSelector = draftCard.locator('[data-testid="model-selector"]');
      const modelInput = modelSelector.getByRole('combobox', { name: 'Models', exact: true });
      await modelInput.fill('Codex latest');
      const codexOption = page
        .getByRole('option', {
          name: 'Codex latest Decrease Codex latest instances 0 Increment Codex latest instances',
          exact: true,
        })
        .filter({ visible: true });
      const increment = codexOption.getByRole('button', {
        name: 'Increment Codex latest instances',
        exact: true,
      });
      await expect(increment).toBeVisible();

      const expectedSelectionUpdate = {
        ...expectedPromptUpdate,
        agents: [{ type: 'codex', version: 'latest', instances: 1 }],
      };
      const selectionSaveResponse = page.waitForResponse(response => {
        const requestUrl = new URL(response.url());
        if (
          response.request().method() !== 'PUT' ||
          requestUrl.pathname !== `/api/v1/drafts/${createdDraftId}`
        ) {
          return false;
        }
        const body = response.request().postDataJSON() as { agents?: unknown[] };
        return body.agents?.length === 1;
      });
      await increment.click();
      expect((await selectionSaveResponse).status()).toBe(200);
      expect(draftUpdates).toEqual([expectedPromptUpdate, expectedSelectionUpdate]);
      await modelInput.press('Escape');

      const submit = draftCard.getByRole('button', { name: 'Create task', exact: true });
      await expect(submit).toBeEnabled();
      const expectedTaskBody = {
        prompt: localPrompt,
        repo: { mode: 'none' },
        runtime: { type: 'local' },
        agents: [{ type: 'codex', version: 'latest' }],
        output: { format: 'text', flavor: 'native' },
      };
      const taskResponseBody = {
        task_id: 'o14-dirty-refresh-task',
        session_ids: ['o14-dirty-refresh-session'],
        status: 'queued',
        links: {
          self: '/api/v1/tasks/o14-dirty-refresh-task',
          events: '/api/v1/tasks/o14-dirty-refresh-task/events',
          logs: '/api/v1/tasks/o14-dirty-refresh-task/logs',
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
          const browserRequest = route.request();
          expect(browserRequest.method()).toBe('POST');
          const requestUrl = new URL(browserRequest.url());
          expect(`${requestUrl.pathname}${requestUrl.search}`).toBe('/api/v1/tasks');
          expect(browserRequest.postDataJSON()).toEqual(expectedTaskBody);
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
        const requestUrl = new URL(response.url());
        return (
          response.request().method() === 'DELETE' &&
          requestUrl.pathname === `/api/v1/drafts/${createdDraftId}`
        );
      });
      await submit.click();
      await taskPost;
      expect((await draftDeleteResponse).status()).toBe(204);
      await expect(draftCard).toHaveCount(0);
      expect(taskPostCount).toBe(1);
      expect(routeViolation).toBeUndefined();
      expect(draftUpdates).toEqual([
        {
          prompt: localPrompt,
          repo: { mode: 'none' },
          agents: [],
          runtime: { type: 'local' },
          delivery: { mode: 'patch' },
        },
        expectedSelectionUpdate,
      ]);
      page.off('request', recordDraftUpdate);
      recordDraftUpdate = undefined;
    } catch (error) {
      testFailure = error;
    } finally {
      releaseRefresh();
      if (refreshCaptured) {
        try {
          await staleRefreshCompleted;
        } catch (error) {
          if (error !== testFailure) cleanupFailures.push(error);
        }
      }
      if (recordDraftUpdate) {
        page.off('request', recordDraftUpdate);
      }
      try {
        await page.unroute('**/api/v1/drafts*');
      } catch (error) {
        cleanupFailures.push(error);
      }
      if (taskRouteArmed) {
        try {
          await page.unroute('**/api/v1/tasks*');
        } catch (error) {
          cleanupFailures.push(error);
        }
      }

      if (createdDraftId) {
        try {
          const cleanupResponse = await request.delete(`/api/v1/drafts/${createdDraftId}`);
          if (
            cleanupResponse.status() !== 204 &&
            !(taskResponseFulfilled && cleanupResponse.status() === 404)
          ) {
            cleanupFailures.push(
              new Error(
                `Unexpected cleanup status ${cleanupResponse.status()} for durable draft ${createdDraftId}: ${await cleanupResponse.text()}`,
              ),
            );
          }
        } catch (error) {
          cleanupFailures.push(error);
        }
      }
    }

    const failures = [testFailure, ...cleanupFailures].filter(failure => failure !== undefined);
    if (failures.length > 0) {
      throw new AggregateError(failures, 'Draft prompt post-create refresh test failed');
    }
  });
});
