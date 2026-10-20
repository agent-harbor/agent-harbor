/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect, test } from '@playwright/test';

const submittedPrompt = 'Validate the selected Codex executor path';

test.describe('Model selection task payload', () => {
  let draftId: string | undefined;
  let seededPrompt = '';
  let releaseInitialDraftRefresh: (() => void) | undefined;
  let initialDraftRefreshIntercepted: Promise<void>;
  let initialDraftRefreshCompleted: Promise<void>;
  let initialDraftRefreshWasIntercepted = false;
  let browserDraftGetCount = 0;
  let taskRouteArmed = false;
  let taskResponseFulfilled = false;

  test.beforeEach(async ({ page, request }, testInfo) => {
    draftId = undefined;
    taskRouteArmed = false;
    taskResponseFulfilled = false;
    browserDraftGetCount = 0;
    initialDraftRefreshWasIntercepted = false;
    seededPrompt = `Seeded durable MV03 draft ${testInfo.workerIndex}-${testInfo.retry}-${Date.now()}`;

    let resolveRefreshIntercepted!: () => void;
    let resolveRefreshCompleted!: () => void;
    let rejectRefreshCompleted!: (error: Error) => void;
    let resolveRefreshRelease!: () => void;
    let refreshWasIntercepted = false;
    initialDraftRefreshIntercepted = new Promise(resolve => {
      resolveRefreshIntercepted = resolve;
    });
    initialDraftRefreshCompleted = new Promise((resolve, reject) => {
      resolveRefreshCompleted = resolve;
      rejectRefreshCompleted = reject;
    });
    const refreshRelease = new Promise<void>(resolve => {
      resolveRefreshRelease = resolve;
    });
    releaseInitialDraftRefresh = resolveRefreshRelease;

    // TaskFeed requests a fresh durable collection on mount. Hold that exact
    // browser-side GET so the test can release a newly deserialized same-ID
    // DraftTask while the public model combobox is actively open. The route
    // does not alter the response and never touches the model control itself.
    await page.route('**/api/v1/drafts*', async route => {
      const requestUrl = new URL(route.request().url());
      if (route.request().method() === 'GET' && requestUrl.pathname === '/api/v1/drafts') {
        browserDraftGetCount += 1;
      }

      // DraftProvider's initial effect issues GET #1 before TaskFeed exists.
      // Dashboard route data issues GET #2 and gates rendering. TaskFeed's
      // onMount reconciliation is GET #3 and is the production race under
      // test. Let the first two complete, then hold exactly the refresh that
      // would replace the hydrated DraftTask after its card has mounted.
      if (
        !refreshWasIntercepted &&
        route.request().method() === 'GET' &&
        requestUrl.pathname === '/api/v1/drafts' &&
        browserDraftGetCount === 3
      ) {
        refreshWasIntercepted = true;
        initialDraftRefreshWasIntercepted = true;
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

    const expectedDraftCreate = {
      prompt: seededPrompt,
      repo: { mode: 'none' },
      agents: [],
      runtime: { type: 'local' },
      delivery: { mode: 'patch' },
    };

    // Seed through the production draft contract and its real durable store.
    // The mock-control draft map is no longer connected to this endpoint.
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
    const hydratedDraftCard = page.getByTestId('draft-task-card');
    await expect(hydratedDraftCard).toHaveCount(1, {
      timeout: 15_000,
    });
    await expect(hydratedDraftCard).toHaveAttribute('id', `draft-task-${draftId}`);
    await initialDraftRefreshIntercepted;
  });

  test.afterEach(async ({ page, request }) => {
    // A failed assertion before the deliberate release must not leave the
    // browser's real on-mount collection request suspended during teardown.
    releaseInitialDraftRefresh?.();
    if (initialDraftRefreshWasIntercepted) {
      await initialDraftRefreshCompleted.catch(() => undefined);
    }
    await page.unroute('**/api/v1/drafts*');

    if (taskRouteArmed) {
      await page.unroute('**/api/v1/tasks*');
    }

    if (draftId) {
      const cleanupResponse = await request.delete(`/api/v1/drafts/${draftId}`);
      if (
        cleanupResponse.status() !== 204 &&
        !(taskResponseFulfilled && cleanupResponse.status() === 404)
      ) {
        throw new Error(
          `Unexpected cleanup status ${cleanupResponse.status()} for durable draft ${draftId}: ${await cleanupResponse.text()}`,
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
    await expect(draftCard.locator('[data-testid="repo-selector"]')).toHaveAttribute(
      'aria-label',
      'Repository: No repository',
    );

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

    releaseInitialDraftRefresh?.();
    await initialDraftRefreshCompleted;
    expect(browserDraftGetCount).toBe(3);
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
    const recordSelectionUpdate = (request: import('@playwright/test').Request) => {
      const url = new URL(request.url());
      if (request.method() !== 'PUT' || url.pathname !== `/api/v1/drafts/${draftId}`) return;
      const body = request.postDataJSON() as { agents?: unknown[] };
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

    // A badge is not sufficient proof: submission is enabled only after the
    // connected DraftCardState has received the same selection.
    const submit = draftCard.getByRole('button', { name: 'Create task', exact: true });
    await expect(submit).toBeEnabled();

    const expectedTaskBody = {
      prompt: refreshedPrompt,
      repo: { mode: 'none' },
      runtime: { type: 'local' },
      agents: [{ type: 'codex', version: 'latest' }],
      output: { format: 'text', flavor: 'native' },
      // A task started here arrived on the WebUI channel, so the store stamps
      // that channel onto the create request (`live-store.ts`:
      // `origin: taskData.origin ?? { channel: 'webui' }`, per
      // specs/Communication-Channels.md "Channel Symmetry"). The body is
      // asserted with `toEqual`, so the field has to be named here too, or the
      // exact-payload check fails on the extra key.
      origin: { channel: 'webui' },
    };
    const taskResponseBody = {
      task_id: 'mv03-intercepted-task',
      session_ids: ['mv03-intercepted-session'],
      status: 'queued',
      links: {
        self: '/api/v1/tasks/mv03-intercepted-task',
        events: '/api/v1/tasks/mv03-intercepted-task/events',
        logs: '/api/v1/tasks/mv03-intercepted-task/logs',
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
    expect(routeViolation).toBeUndefined();
    // Keep observing through task creation and durable-draft deletion so a
    // delayed duplicate model-selection save cannot escape the cardinality
    // contract merely by arriving after the first matching response.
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
        // See the note on the other exact-payload assertion in this file: the
        // store stamps the originating channel onto every create request.
        origin: { channel: 'webui' },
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
