/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect, test, type Page, type Route } from '@playwright/test';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import nodePath from 'node:path';
import { crc32, deflateSync } from 'node:zlib';
import { getMockApiBaseUrl } from '../test-helpers/mock-server';

const MOCK_API_BASE_URL = getMockApiBaseUrl();

type FeedbackState = {
  taskId: string;
  sessionId: string;
  feedbackId: string;
  workspacePath: string;
};

type CreateTaskResponse = {
  id?: string;
  task_id?: string;
  taskId?: string;
  session_ids?: string[];
  sessionIds?: string[];
};

type CreateFeedbackResponse = {
  id: string;
  taskId: string;
  status: string;
  links: { self: string; respond: string; content?: string };
};

type FeedbackResponseItem = {
  id: string;
  taskId: string;
  sessionId?: string;
  type: string;
  question: string;
  attachments?: Array<{ type: string; src: string; width?: number; height?: number }>;
  context?: unknown;
  contentDir?: string;
  status: string;
  response?: unknown;
  links: { self: string; respond: string; content?: string };
};

async function requestApi<T>(
  method: string,
  path: string,
  body?: BodyInit | unknown,
  headers: Record<string, string> = {},
): Promise<T> {
  const isRawBody =
    body instanceof ArrayBuffer ||
    ArrayBuffer.isView(body) ||
    body instanceof Blob ||
    body instanceof FormData ||
    typeof body === 'string';
  const response = await fetch(`${MOCK_API_BASE_URL}/api/v1${path}`, {
    method,
    headers: {
      ...(isRawBody ? {} : { 'Content-Type': 'application/json' }),
      ...headers,
    },
    body: body == null ? undefined : isRawBody ? (body as BodyInit) : JSON.stringify(body),
  });

  if (!response.ok) {
    throw new Error(`${method} ${path} failed: ${response.status} ${await response.text()}`);
  }

  return response.json() as Promise<T>;
}

async function postApi<T>(path: string, body: unknown): Promise<T> {
  return requestApi<T>('POST', path, body);
}

function copyBufferToArrayBuffer(buffer: Buffer): ArrayBuffer {
  const copy = new Uint8Array(buffer.byteLength);
  copy.set(buffer);
  return copy.buffer;
}

function sessionBody(state: FeedbackState) {
  return {
    id: state.sessionId,
    status: 'running',
    createdAt: '2026-05-14T12:00:00Z',
    startedAt: '2026-05-14T12:00:00Z',
    prompt: 'Complete REST M17 custom form feedback',
    workspace: { snapshotProvider: 'agentharborfs', mountPath: state.workspacePath },
    vcs: { repo_url: 'https://github.com/acme/project', branch: 'rest-m17' },
    runtime: { type: 'local' },
    agent: { type: 'claude-code', version: 'latest' },
    parentSessionIds: [],
    links: {
      self: `/api/v1/sessions/${state.sessionId}`,
      events: `/api/v1/sessions/${state.sessionId}/events`,
      logs: `/api/v1/sessions/${state.sessionId}/logs`,
    },
    recent_events: [],
  };
}

async function proxyToRest(route: Route) {
  const request = route.request();
  const url = new URL(request.url());
  const requestBody = request.postDataBuffer();
  const response = await fetch(`${MOCK_API_BASE_URL}${url.pathname}${url.search}`, {
    method: request.method(),
    headers: {
      Accept: request.headers()['accept'] ?? '*/*',
      ...(request.headers()['content-type']
        ? { 'Content-Type': request.headers()['content-type'] }
        : {}),
    },
    body:
      ['GET', 'HEAD'].includes(request.method()) || requestBody == null
        ? undefined
        : copyBufferToArrayBuffer(requestBody),
  });
  const body = await response.arrayBuffer();
  await route.fulfill({
    status: response.status,
    headers: Object.fromEntries(response.headers.entries()),
    body: Buffer.from(body),
  });
}

async function installRoutes(page: Page, state: FeedbackState) {
  await page.route('**/api/v1/platform/capabilities**', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        mode: 'local',
        auth: false,
        billing: false,
        teams: false,
        managedExecutors: false,
        pdfExport: false,
      }),
    });
  });

  await page.route('**/api/v1/user/preferences', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ open_ide_preference: 'cursor' }),
    });
  });

  await page.route(`**/api/v1/tasks/${state.taskId}/sessions**`, async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        taskId: state.taskId,
        total: 1,
        sessions: [
          {
            id: state.sessionId,
            role: 'implementation',
            status: 'running',
            startedAt: '2026-05-14T12:00:00Z',
          },
        ],
      }),
    });
  });

  await page.route(`**/api/v1/tasks/${state.taskId}`, async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        id: state.taskId,
        taskId: state.taskId,
        prompt: 'Complete REST M17 custom form feedback',
        status: 'running',
        createdAt: '2026-05-14T12:00:00Z',
        updatedAt: '2026-05-14T12:00:00Z',
        workspacePath: state.workspacePath,
      }),
    });
  });

  await page.route(`**/api/v1/sessions/${state.sessionId}`, async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(sessionBody(state)),
    });
  });

  await page.route(`**/api/v1/sessions/${state.taskId}`, async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(sessionBody(state)),
    });
  });

  await page.route('**/api/v1/sessions/*/events', async route => {
    await route.fulfill({
      status: 200,
      headers: { 'Content-Type': 'text/event-stream' },
      body: '',
    });
  });

  await page.route('**/api/v1/sessions/*/branches', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ sessionId: state.sessionId, branches: [] }),
    });
  });

  await page.route('**/api/v1/branches?**', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ branches: [] }),
    });
  });

  await page.route('**/api/v1/sessions/*/timeline', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        sessionId: state.sessionId,
        durationSec: 0,
        currentTime: 0,
        moments: [],
        fsSnapshots: [],
      }),
    });
  });

  await page.route('**/api/v1/sessions/*/diff', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ sessionId: state.sessionId, diff: '', stat: '', files: [] }),
    });
  });

  await page.route('**/api/v1/sessions/*/files**', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ items: [], total: 0, page: 1, perPage: 100 }),
    });
  });

  await page.route(`**/api/v1/tasks/${state.taskId}/feedback**`, proxyToRest);
  await page.route('**/api/v1/feedback-client.js', proxyToRest);

  await page.route(`**/api/v1/tasks/${state.taskId}/milestones`, async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ taskId: state.taskId, milestones: [], files: [] }),
    });
  });

  await page.route('**/api/v1/semantic-search/status?**', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ exists: false }),
    });
  });
}

/**
 * Encode a real, decodable RGBA PNG of `width` x `height`: a light canvas with
 * a dark band across the middle row, so the fixture looks like a mockup and
 * its natural size is known exactly. See https://www.w3.org/TR/png-3/ for the
 * chunk layout (length, type, data, CRC-32 over type+data).
 */
function mockupPng(width: number, height: number): Buffer {
  const chunk = (type: string, data: Buffer) => {
    const length = Buffer.alloc(4);
    length.writeUInt32BE(data.length);
    const typeAndData = Buffer.concat([Buffer.from(type, 'ascii'), data]);
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(crc32(typeAndData));
    return Buffer.concat([length, typeAndData, crc]);
  };
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header.writeUInt8(8, 8); // bit depth
  header.writeUInt8(6, 9); // colour type: RGBA
  const rows: Buffer[] = [];
  for (let y = 0; y < height; y++) {
    const row = Buffer.alloc(1 + width * 4); // leading filter byte 0 (None)
    const shade = Math.abs(y - height / 2) < height / 10 ? 40 : 230;
    for (let x = 0; x < width; x++) {
      row.writeUInt32BE(((shade << 24) | (shade << 16) | (shade << 8) | 0xff) >>> 0, 1 + x * 4);
    }
    rows.push(row);
  }
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', header),
    chunk('IDAT', deflateSync(Buffer.concat(rows))),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

/** Create a real task through the REST API and return its task/session ids. */
async function createTask(workspaceRoot: string, prompt: string) {
  const createdTask = await postApi<CreateTaskResponse>('/tasks', {
    prompt,
    repo: { mode: 'none' },
    runtime: { type: 'local' },
    workspace_path: workspaceRoot,
    workspacePath: workspaceRoot,
    working_copy_mode: 'in_place',
    agents: [
      {
        agent: { software: 'Claude', version: 'latest' },
        model: 'sonnet',
        count: 1,
        settings: {},
        displayName: 'Claude Sonnet',
      },
    ],
    output: { format: 'text', flavor: 'native', nonInteractive: false },
  });
  const taskId =
    createdTask.task_id ?? createdTask.taskId ?? createdTask.session_ids?.[0] ?? createdTask.id;
  if (!taskId) {
    throw new Error(`POST /tasks did not return a task id: ${JSON.stringify(createdTask)}`);
  }
  const sessionId = createdTask.session_ids?.[0] ?? createdTask.sessionIds?.[0] ?? createdTask.id;
  if (!sessionId) {
    throw new Error(`POST /tasks did not return a session id: ${JSON.stringify(createdTask)}`);
  }
  return { taskId, sessionId };
}

/**
 * Open the task page and wait for Solid hydration. The SSR markup is visible
 * before its handlers are attached, so a gesture made earlier would hit inert
 * HTML; app.tsx flips `body[data-hydrated]` in `onMount` for exactly this
 * gate (the same one test-helpers/mock-server.ts uses).
 */
async function openTaskPage(page: Page, state: FeedbackState) {
  await page.goto(`/tasks/${state.taskId}`, { waitUntil: 'domcontentloaded' });
  await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true', undefined, {
    timeout: 30_000,
  });
}

/**
 * Open the pending request's row in the question strip. A request is one
 * collapsed row above the composer; a click on it grows its form in place
 * (WebUI-Task-Details-Page.md TDP-AREQ22, feedback.md FB-27/28).
 */
async function openQuestion(page: Page, state: FeedbackState) {
  const row = page.locator(`[data-testid="feedback-request-${state.feedbackId}"]:visible`);
  await expect(row).toBeVisible();
  if ((await row.getAttribute('aria-expanded')) !== 'true') await row.click();
  await expect(row).toHaveAttribute('aria-expanded', 'true');
  const body = page.locator(`[data-testid="feedback-request-body-${state.feedbackId}"]:visible`);
  await expect(body).toHaveAttribute('data-expanded', '');
  // The form grows from the row (a grid-rows transition): wait until its box
  // stops changing, so a click is not aimed at a form still moving (input to
  // the sandboxed, out-of-process form iframe is routed by the last drawn
  // frame; see submitThroughForm).
  let last = '';
  await expect
    .poll(async () => {
      const box = JSON.stringify(await body.boundingBox());
      const settled = box === last;
      last = box;
      return settled;
    })
    .toBe(true);
}

/**
 * Resolve once the page has rendered two more frames, so the compositor's
 * hit-test data reflects any scroll that just happened (see
 * `submitThroughForm` for why that matters for out-of-process iframes).
 */
async function renderedFrame(page: Page) {
  await page.evaluate(
    () =>
      new Promise<void>(done => requestAnimationFrame(() => requestAnimationFrame(() => done()))),
  );
}

/**
 * Press a button inside the agent-authored feedback form with one real pointer
 * click, and wait until the REST server has recorded an answer.
 *
 * A single click must be enough: a click that the form posts but the WebUI
 * loses is exactly the failure these tests exist to catch, so the gesture is
 * never retried.
 *
 * The form is brought into view, and one frame is allowed to render, BEFORE the
 * click. The form iframe is `sandbox="allow-scripts"`, which Chromium runs
 * out of process (sandboxed frames are site-isolated), and Chromium routes
 * input to an out-of-process frame through the compositor's hit-test data,
 * which is refreshed only when the embedding page draws its next frame. The
 * pending-feedback panel is a 40vh scroll container, so Playwright's own
 * click had to scroll it and then dispatched the click within the same frame:
 * the parent's DOM targeted the `<iframe>` element while the stale hit-test
 * data did not route the event into it, so the form never saw a click and
 * posted nothing. This was confirmed with capture-phase listeners in both
 * documents (the parent logged `pointerdown` on IFRAME, the form logged
 * nothing). A person cannot scroll and click inside one 16 ms frame, so the
 * WebUI is not at fault; the test synchronises on the rendered frame instead
 * of retrying or sleeping.
 */
async function submitThroughForm(page: Page, state: FeedbackState, buttonName: string) {
  const frameElement = page.locator(`iframe[title="Feedback form ${state.feedbackId}"]`);
  const button = page
    .frameLocator(`iframe[title="Feedback form ${state.feedbackId}"]`)
    .getByRole('button', { name: buttonName });
  await frameElement.scrollIntoViewIfNeeded();
  await renderedFrame(page);
  await button.click();
  await expect
    .poll(
      async () =>
        (
          await requestApi<{ status: string }>(
            'GET',
            `/tasks/${state.taskId}/feedback/${state.feedbackId}`,
          )
        ).status,
      { timeout: 15_000 },
    )
    .toBe('answered');
}

test.describe('Complete REST M17 custom form feedback', () => {
  test('e2e_complete_rest_m17_custom_form_feedback', async ({ page }) => {
    const workspaceRoot = await mkdtemp(nodePath.join(tmpdir(), 'ah-rest-m17-e2e-'));
    const { taskId, sessionId } = await createTask(
      workspaceRoot,
      'Complete REST M17 custom form feedback',
    );

    const feedback = await postApi<CreateFeedbackResponse>(`/tasks/${taskId}/feedback`, {
      type: 'custom_form',
      question: 'Provide deployment details',
      sessionId,
      attachments: [
        {
          type: 'image',
          src: 'assets/preview.png',
          width: 64,
          height: 64,
          caption: 'Deployment preview',
        },
      ],
      context: { release: 'm17', source: 'browser-e2e' },
      contentDir: 'custom-form',
      timeout: '30m',
      // In the future: the server refuses an answer to an expired request.
      expiresAt: new Date(Date.now() + 30 * 60_000).toISOString(),
    });
    const feedbackId = feedback.id;
    const contentBase = `/tasks/${taskId}/feedback/${feedbackId}/content`;
    const formHtml = `<!doctype html>
      <html>
        <body>
          <script src="/api/v1/feedback-client.js"></script>
          <p id="init">Waiting for init</p>
          <button id="submit">Submit deployment</button>
          <script>
            window.AhFeedback.onInit(function (init) {
              document.getElementById('init').textContent =
                init.feedbackId + ':' + init.context.release;
            });
            document.getElementById('submit').addEventListener('click', function () {
              window.AhFeedback.submit({
                environment: 'staging',
                release: 'm17',
                checks: ['database', 'cache']
              });
            });
            window.AhFeedback.resize({ height: 420 });
          </script>
        </body>
      </html>`;
    await requestApi('PUT', `${contentBase}/index.html`, formHtml, {
      'Content-Type': 'text/html',
    });
    await requestApi(
      'PUT',
      `${contentBase}/assets/preview.png`,
      Buffer.from(
        'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAFgwJ/lP0wYQAAAABJRU5ErkJggg==',
        'base64',
      ),
      { 'Content-Type': 'image/png' },
    );

    const state: FeedbackState = {
      taskId,
      sessionId,
      feedbackId,
      workspacePath: workspaceRoot,
    };

    try {
      await installRoutes(page, state);
      await openTaskPage(page, state);
      await expect(page.getByTestId('task-details')).toBeVisible();
      await openQuestion(page, state);

      const iframe = page.frameLocator(`iframe[title="Feedback form ${state.feedbackId}"]`);
      await expect(iframe.locator('#init')).toHaveText(`${state.feedbackId}:m17`, {
        timeout: 15_000,
      });
      await expect(iframe.getByRole('button', { name: 'Submit deployment' })).toBeVisible();
      await submitThroughForm(page, state, 'Submit deployment');

      await expect
        .poll(
          async () =>
            page.evaluate(async ({ taskId, feedbackId }) => {
              const response = await fetch(`/api/v1/tasks/${taskId}/feedback/${feedbackId}`);
              return response.json();
            }, state),
          // Submission crosses the iframe message bridge before the REST write.
          // Keep the same strict response assertion while allowing the loaded
          // full-suite workers the same readiness window as iframe startup.
          { timeout: 15_000 },
        )
        .toMatchObject({
          status: 'answered',
          response: {
            environment: 'staging',
            release: 'm17',
            checks: ['database', 'cache'],
          },
        });
      const storedFeedback = await page.evaluate(async ({ taskId, feedbackId }) => {
        const response = await fetch(`/api/v1/tasks/${taskId}/feedback/${feedbackId}`);
        return response.json();
      }, state);
      expect(storedFeedback).toMatchObject({
        id: state.feedbackId,
        taskId: state.taskId,
        sessionId: state.sessionId,
        type: 'custom_form',
        question: 'Provide deployment details',
        context: { release: 'm17', source: 'browser-e2e' },
        contentDir: 'custom-form',
        status: 'answered',
        links: {
          self: `/api/v1/tasks/${state.taskId}/feedback/${state.feedbackId}`,
          respond: `/api/v1/tasks/${state.taskId}/feedback/${state.feedbackId}/respond`,
          content: `/api/v1/tasks/${state.taskId}/feedback/${state.feedbackId}/content/`,
        },
      } satisfies Partial<FeedbackResponseItem>);
      expect(storedFeedback.attachments).toEqual([
        {
          type: 'image',
          src: 'assets/preview.png',
          width: 64,
          height: 64,
          caption: 'Deployment preview',
        },
      ]);
      expect(storedFeedback.response).toEqual({
        environment: 'staging',
        release: 'm17',
        checks: ['database', 'cache'],
      });

      const contentListing = await requestApi<{ total: number; items: Array<{ path: string }> }>(
        'GET',
        `${contentBase}`,
      );
      expect(contentListing.total).toBe(2);
      expect(contentListing.items.map(item => item.path)).toEqual([
        'assets/preview.png',
        'index.html',
      ]);
    } finally {
      await rm(workspaceRoot, { recursive: true, force: true });
    }
  });
  /**
   * A browser run draws on an attachment, submits, and the recorded response
   * carries enumerable marks.
   *
   * Everything below the browser is real: the task, the feedback request and
   * the fixture mockup go through the Rust REST server, the WebUI renders the
   * pending request, and the marks are made with real pointer drags and clicks
   * on the rendered image. The form's own submit button sends the answer
   * across the iframe bridge, and the test then reads the recorded response
   * the way an agent would and checks every mark landed where it was drawn,
   * in the attachment's coordinate space. Fails if annotation works in the
   * viewmodel and not through a real pointer in a real browser, which is the
   * only layer the user actually touches.
   *
   * @tag agent-question
   * @tag e2e
   * @spec specs/Agent-Feedback.md
   */
  test('test_a_user_can_mark_a_mockup_in_the_browser_and_the_agent_reads_the_marks', async ({
    page,
  }) => {
    const workspaceRoot = await mkdtemp(nodePath.join(tmpdir(), 'ah-design-first-m1-e2e-'));
    const { taskId, sessionId } = await createTask(
      workspaceRoot,
      'Design-first M1 annotated mockup feedback',
    );
    const feedback = await postApi<CreateFeedbackResponse>(`/tasks/${taskId}/feedback`, {
      type: 'custom_form',
      question: 'Is this the checkout you had in mind?',
      sessionId,
      attachments: [
        {
          id: 'checkout',
          type: 'image',
          src: 'assets/checkout.png',
          width: 400,
          height: 200,
          caption: 'Checkout mockup',
        },
      ],
      contentDir: 'design-first-m1',
    });
    const contentBase = `/tasks/${taskId}/feedback/${feedback.id}/content`;
    await requestApi(
      'PUT',
      `${contentBase}/index.html`,
      `<!doctype html>
      <html>
        <body>
          <script src="/api/v1/feedback-client.js"></script>
          <button id="submit">Send feedback</button>
          <script>
            document.getElementById('submit').addEventListener('click', function () {
              window.AhFeedback.submit({ verdict: 'close, with changes' });
            });
          </script>
        </body>
      </html>`,
      { 'Content-Type': 'text/html' },
    );
    await requestApi('PUT', `${contentBase}/assets/checkout.png`, mockupPng(400, 200), {
      'Content-Type': 'image/png',
    });
    const state: FeedbackState = {
      taskId,
      sessionId,
      feedbackId: feedback.id,
      workspacePath: workspaceRoot,
    };

    try {
      await installRoutes(page, state);
      await openTaskPage(page, state);
      await openQuestion(page, state);

      const annotatable = page.locator(
        '[data-testid="feedback-annotatable"][data-attachment-id="checkout"]',
      );
      const image = annotatable.locator('img');
      await expect(image).toBeVisible();
      // The fixture really loaded through the content endpoint.
      await expect
        .poll(() => image.evaluate(img => (img as HTMLImageElement).naturalWidth))
        .toBe(400);
      const surface = annotatable.getByTestId('feedback-annotation-surface');
      // The pending-feedback panel scrolls, and clicking a tool button can
      // scroll it, so the surface is measured afresh right before each
      // gesture. `at` maps a fraction of the mockup to viewport pixels.
      const measure = async () => {
        await surface.scrollIntoViewIfNeeded();
        await renderedFrame(page);
        const measured = await surface.boundingBox();
        if (!measured) throw new Error('annotation surface has no layout box');
        return measured;
      };
      const box = await measure();
      const atOn = (on: typeof box) => (fx: number, fy: number) => ({
        x: on.x + fx * on.width,
        y: on.y + fy * on.height,
      });

      // 1. Freehand: a real drag across the middle of the mockup.
      await page.getByTestId('feedback-annotation-tool-freehand').click();
      let at = atOn(await measure());
      const strokeStart = at(0.25, 0.5);
      const strokeEnd = at(0.75, 0.5);
      await page.mouse.move(strokeStart.x, strokeStart.y);
      await page.mouse.down();
      await page.mouse.move(strokeEnd.x, strokeEnd.y, { steps: 12 });
      await page.mouse.up();

      // 2. A box around the top-left region.
      await page.getByTestId('feedback-annotation-tool-rectangle').click();
      at = atOn(await measure());
      const boxFrom = at(0.1, 0.1);
      const boxTo = at(0.3, 0.4);
      await page.mouse.move(boxFrom.x, boxFrom.y);
      await page.mouse.down();
      await page.mouse.move(boxTo.x, boxTo.y, { steps: 6 });
      await page.mouse.up();

      // 3. An anchored comment: click to pin, then type the remark.
      await page.getByTestId('feedback-annotation-tool-pin').click();
      at = atOn(await measure());
      const pinAt = at(0.8, 0.2);
      await page.mouse.click(pinAt.x, pinAt.y);

      const items = page.getByTestId('feedback-annotation-item');
      await expect(items).toHaveCount(3);
      await items.nth(2).getByTestId('feedback-annotation-comment').fill('Make this button bigger');
      // The marks are drawn on the mockup, not just listed.
      await expect(annotatable.getByTestId('feedback-annotation-mark')).toHaveCount(2);
      await expect(annotatable.getByTestId('feedback-annotation-pin')).toHaveCount(1);

      // Submit through the agent's own form, across the iframe bridge.
      await submitThroughForm(page, state, 'Send feedback');

      // Read the recorded response the way the agent does.
      type Point = { x: number; y: number };
      type Mark =
        | { kind: 'pin'; at: Point }
        | { kind: 'freehand'; points: Point[] }
        | { kind: 'rectangle'; from: Point; to: Point };
      type Recorded = {
        status: string;
        response?: {
          verdict?: string;
          annotations?: Array<{
            attachmentId: string;
            mark: Mark;
            comment?: string;
            optionId?: string;
          }>;
        };
      };
      await expect
        .poll(
          async () =>
            (
              await requestApi<Recorded>(
                'GET',
                `/tasks/${state.taskId}/feedback/${state.feedbackId}`,
              )
            ).status,
          { timeout: 15_000 },
        )
        .toBe('answered');
      const recorded = await requestApi<Recorded>(
        'GET',
        `/tasks/${state.taskId}/feedback/${state.feedbackId}`,
      );
      expect(recorded.response?.verdict).toBe('close, with changes');
      const annotations = recorded.response?.annotations ?? [];
      expect(annotations.map(annotation => annotation.mark.kind)).toEqual([
        'freehand',
        'rectangle',
        'pin',
      ]);
      for (const annotation of annotations) {
        expect(annotation.attachmentId).toBe('checkout');
        expect(annotation).not.toHaveProperty('optionId');
      }

      // Each mark sits where the pointer drew it, as a fraction of the
      // mockup. A pointer is an integer CSS pixel, so allow one pixel of the
      // 400x200 render.
      const near = (point: Point, x: number, y: number) => {
        expect(Math.abs(point.x - x)).toBeLessThan(2 / box.width);
        expect(Math.abs(point.y - y)).toBeLessThan(2 / box.height);
      };
      const [stroke, rectangle, pin] = annotations;
      if (stroke?.mark.kind !== 'freehand') throw new Error('first mark is not freehand');
      expect(stroke.mark.points.length).toBeGreaterThanOrEqual(3);
      near(stroke.mark.points[0]!, 0.25, 0.5);
      near(stroke.mark.points[stroke.mark.points.length - 1]!, 0.75, 0.5);
      for (const point of stroke.mark.points) {
        expect(point.x).toBeGreaterThanOrEqual(0.24);
        expect(point.x).toBeLessThanOrEqual(0.76);
      }
      if (rectangle?.mark.kind !== 'rectangle') throw new Error('second mark is not a box');
      near(rectangle.mark.from, 0.1, 0.1);
      near(rectangle.mark.to, 0.3, 0.4);
      if (pin?.mark.kind !== 'pin') throw new Error('third mark is not a pin');
      near(pin.mark.at, 0.8, 0.2);
      expect(pin.comment).toBe('Make this button bigger');
    } finally {
      await rm(workspaceRoot, { recursive: true, force: true });
    }
  });
  /**
   * A browser run marks a rendered-HTML (`url`) attachment, answers, and the
   * recorded marks resolve to the page element the user pointed at.
   *
   * The page is agent-authored HTML served from the feedback content
   * endpoint. Its call-to-action is pushed to the right edge by a flex
   * layout, so its position depends on the viewport the page is laid out in.
   * specs/Agent-Feedback.md § "Coordinate contract" requires the renderer to
   * lay the page out at the attachment's reference frame and scale it; the
   * test proves the WebUI does (the iframe's viewport is the 1280 px frame
   * while it is displayed narrower) and that a pin placed over the button
   * with a real pointer comes back as a fraction that, resolved against the
   * same frame, hits that button. Fails if the WebUI offers no surface over
   * rendered HTML, or lays it out at the display width, where reflow moves
   * the button out from under the mark.
   *
   * @tag agent-question
   * @tag e2e
   * @spec specs/Agent-Feedback.md
   */
  test('test_a_user_can_mark_rendered_html_in_the_browser_and_the_agent_reads_the_marks', async ({
    page,
  }) => {
    const reference = { width: 1280, height: 720 };
    const workspaceRoot = await mkdtemp(nodePath.join(tmpdir(), 'ah-design-first-m1-html-e2e-'));
    const { taskId, sessionId } = await createTask(
      workspaceRoot,
      'Design-first M1 annotated rendered HTML feedback',
    );
    const feedback = await postApi<CreateFeedbackResponse>(`/tasks/${taskId}/feedback`, {
      type: 'confirmation',
      question: 'Ship this checkout page?',
      sessionId,
      attachments: [
        {
          id: 'checkout-page',
          type: 'url',
          src: 'previews/checkout/index.html',
          ...reference,
          caption: 'Checkout page',
        },
      ],
      contentDir: 'design-first-m1-html',
    });
    const contentBase = `/tasks/${taskId}/feedback/${feedback.id}/content`;
    await requestApi(
      'PUT',
      `${contentBase}/previews/checkout/index.html`,
      `<!doctype html>
      <html>
        <body style="margin:0;font-family:sans-serif">
          <header style="display:flex;align-items:center;height:96px;padding:0 32px;background:#eef">
            <h1 id="title" style="margin:0;font-size:28px">Checkout</h1>
            <button id="cta" style="margin-left:auto;width:200px;height:48px">Pay now</button>
          </header>
          <p id="legal" style="margin:200px 32px 0;font-size:18px">Terms and conditions apply.</p>
        </body>
      </html>`,
      { 'Content-Type': 'text/html' },
    );
    const state: FeedbackState = {
      taskId,
      sessionId,
      feedbackId: feedback.id,
      workspacePath: workspaceRoot,
    };

    try {
      await installRoutes(page, state);
      await openTaskPage(page, state);
      await openQuestion(page, state);

      const annotatable = page.locator(
        '[data-testid="feedback-annotatable"][data-attachment-id="checkout-page"]',
      );
      await expect(annotatable).toHaveAttribute('data-attachment-type', 'url');
      const frameElement = annotatable.locator('iframe[title="Rendered Checkout page"]');
      await expect(frameElement).toBeAttached();
      const frame = await (await frameElement.elementHandle())?.contentFrame();
      if (!frame) throw new Error('rendered HTML iframe has no frame');
      await expect(frame.locator('#cta')).toBeAttached();

      // Laid out at the reference frame, displayed narrower: the page sees a
      // 1280 px viewport whatever the panel width is.
      expect(await frame.evaluate(() => [window.innerWidth, window.innerHeight])).toEqual([
        reference.width,
        reference.height,
      ]);
      const surface = annotatable.getByTestId('feedback-annotation-surface');
      await surface.scrollIntoViewIfNeeded();
      const shown = await surface.boundingBox();
      if (!shown) throw new Error('annotation surface has no layout box');
      expect(shown.width).toBeLessThan(reference.width);
      expect(shown.height / shown.width).toBeCloseTo(reference.height / reference.width, 2);

      // Where the button and the legal line are, in the page's own pixels.
      const rectOf = (selector: string) =>
        frame.evaluate(sel => {
          const r = document.querySelector(sel)!.getBoundingClientRect();
          return { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
        }, selector);
      const cta = await rectOf('#cta');
      const legal = await rectOf('#legal');
      // The flex layout pins the button to the right edge of the frame.
      expect(cta.right).toBeCloseTo(reference.width - 32, 0);

      // The 720 px frame displays taller than the 40vh pending-feedback panel,
      // so align the surface's top edge with the panel's: every target below
      // (the header button, the legal line) then lies inside the visible part.
      const measure = async () => {
        await surface.evaluate(element => element.scrollIntoView({ block: 'start' }));
        await renderedFrame(page);
        const box = await surface.boundingBox();
        if (!box) throw new Error('annotation surface has no layout box');
        return (pageX: number, pageY: number) => ({
          x: box.x + (pageX / reference.width) * box.width,
          y: box.y + (pageY / reference.height) * box.height,
        });
      };

      // An anchored comment on the button.
      await page.getByTestId('feedback-annotation-tool-pin').click();
      let at = await measure();
      const overCta = at((cta.left + cta.right) / 2, (cta.top + cta.bottom) / 2);
      await page.mouse.click(overCta.x, overCta.y);
      // A strike through the legal line.
      await page.getByTestId('feedback-annotation-tool-strikethrough').click();
      at = await measure();
      const strikeY = (legal.top + legal.bottom) / 2;
      const strikeFrom = at(legal.left + 4, strikeY);
      const strikeTo = at(legal.left + 200, strikeY);
      await page.mouse.move(strikeFrom.x, strikeFrom.y);
      await page.mouse.down();
      await page.mouse.move(strikeTo.x, strikeTo.y, { steps: 6 });
      await page.mouse.up();

      const items = page.getByTestId('feedback-annotation-item');
      await expect(items).toHaveCount(2);
      await items.nth(0).getByTestId('feedback-annotation-comment').fill('Make this green');
      await expect(annotatable.getByTestId('feedback-annotation-pin')).toHaveCount(1);
      await expect(annotatable.getByTestId('feedback-annotation-mark')).toHaveCount(1);

      await page.getByRole('button', { name: 'Approve' }).click();

      type Point = { x: number; y: number };
      type Recorded = {
        status: string;
        response?: {
          confirmed?: boolean;
          annotations?: Array<{
            attachmentId: string;
            mark: { kind: string; at?: Point; from?: Point; to?: Point };
            comment?: string;
          }>;
        };
      };
      const read = () =>
        requestApi<Recorded>('GET', `/tasks/${state.taskId}/feedback/${state.feedbackId}`);
      await expect.poll(async () => (await read()).status, { timeout: 15_000 }).toBe('answered');
      const recorded = await read();
      expect(recorded.response?.confirmed).toBe(true);
      const annotations = recorded.response?.annotations ?? [];
      expect(annotations.map(a => [a.attachmentId, a.mark.kind])).toEqual([
        ['checkout-page', 'pin'],
        ['checkout-page', 'strikethrough'],
      ]);
      expect(annotations[0]?.comment).toBe('Make this green');

      // The agent resolves the pin against the reference frame and lands on
      // the button; the strike lies along the legal line. (The rectangles
      // were measured inside the frame before answering: once the request is
      // answered the WebUI removes the pending form and its frame with it.)
      const pin = annotations[0]!.mark.at!;
      const pinX = pin.x * reference.width;
      const pinY = pin.y * reference.height;
      expect(pinX).toBeGreaterThan(cta.left);
      expect(pinX).toBeLessThan(cta.right);
      expect(pinY).toBeGreaterThan(cta.top);
      expect(pinY).toBeLessThan(cta.bottom);
      const strike = annotations[1]!.mark;
      for (const point of [strike.from!, strike.to!]) {
        expect(point.y * reference.height).toBeGreaterThan(legal.top);
        expect(point.y * reference.height).toBeLessThan(legal.bottom);
      }
    } finally {
      await rm(workspaceRoot, { recursive: true, force: true });
    }
  });
  /**
   * A derived mockup rendered in a real browser shows the disclaimer, and its
   * text says both that this is a mockup and that differences are artifacts
   * rather than proposed changes.
   *
   * The request goes through the Rust REST server with three images: the
   * captured screen of the real product, a mockup of it explicitly marked
   * derived, and a second mockup that names its source capture and forgets
   * the marker (the server implies it). In the WebUI each mockup shows the
   * disclaimer as a visible note above the image, inside the same figure, in
   * both halves; the real capture shows none. Fails if the viewmodel carries
   * the text and the page does not show it.
   *
   * @tag agent-question
   * @tag e2e
   * @spec specs/Design-First-Product-Development.md
   * @spec specs/Agent-Feedback.md
   */
  test('test_the_browser_surface_shows_the_disclaimer_and_states_both_halves', async ({ page }) => {
    const MOCKUP_HALF = 'This is a visual mockup, not a rendering of your actual product.';
    const DIFFERENCES_HALF =
      'Differences from your real screens are artifacts of the mockup, not proposed changes.';
    const workspaceRoot = await mkdtemp(nodePath.join(tmpdir(), 'ah-design-first-m4-e2e-'));
    const { taskId, sessionId } = await createTask(
      workspaceRoot,
      'Design-first M4 derived mockup disclaimer',
    );
    const capture = { screen: 'fixture-settings', src: 'assets/captures/fixture-settings.png' };
    const feedback = await postApi<CreateFeedbackResponse>(`/tasks/${taskId}/feedback`, {
      type: 'question',
      question: 'Is this the change you want on the settings screen?',
      sessionId,
      attachments: [
        {
          id: 'capture-fixture-settings',
          type: 'image',
          src: capture.src,
          width: 400,
          height: 200,
          caption: 'Captured screen: Fixture Settings',
        },
        {
          id: 'mockup-marked',
          type: 'image',
          src: 'assets/mockup-marked.png',
          width: 400,
          height: 200,
          caption: 'Proposed settings',
          sourceCapture: capture,
          derived: { disclaimer: `${MOCKUP_HALF} ${DIFFERENCES_HALF}` },
        },
        {
          id: 'mockup-unmarked',
          type: 'image',
          src: 'assets/mockup-unmarked.png',
          width: 400,
          height: 200,
          caption: 'Alternative settings',
          sourceCapture: capture,
        },
      ],
    });
    const contentBase = `/tasks/${taskId}/feedback/${feedback.id}/content`;
    for (const src of [capture.src, 'assets/mockup-marked.png', 'assets/mockup-unmarked.png']) {
      await requestApi('PUT', `${contentBase}/${src}`, mockupPng(400, 200), {
        'Content-Type': 'image/png',
      });
    }
    const state: FeedbackState = {
      taskId,
      sessionId,
      feedbackId: feedback.id,
      workspacePath: workspaceRoot,
    };

    try {
      await installRoutes(page, state);
      await openTaskPage(page, state);
      await openQuestion(page, state);

      for (const id of ['mockup-marked', 'mockup-unmarked']) {
        const note = page.locator(`[data-testid="mockup-disclaimer"][data-attachment-id="${id}"]`);
        const figure = page.locator('figure', { has: note });
        const image = figure.locator(
          `[data-testid="feedback-annotatable"][data-attachment-id="${id}"] img`,
        );
        await image.scrollIntoViewIfNeeded();
        await expect(image).toBeVisible();
        // The fixture really loaded, so the note sits over a real mockup.
        await expect
          .poll(() => image.evaluate(img => (img as HTMLImageElement).naturalWidth))
          .toBe(400);
        await note.scrollIntoViewIfNeeded();
        await expect(note, `${id}: the disclaimer is shown`).toBeVisible();
        await expect(note).toHaveAttribute('role', 'note');
        // Both halves, as the user reads them.
        const shown = (await note.innerText()).replace(/\s+/g, ' ');
        expect(shown, id).toContain(MOCKUP_HALF);
        expect(shown, id).toContain(DIFFERENCES_HALF);
        // On the mockup, above it, and not hidden behind it.
        const noteBox = await note.boundingBox();
        const imageBox = await image.boundingBox();
        if (!noteBox || !imageBox) throw new Error(`${id}: no layout box`);
        expect(noteBox.height, id).toBeGreaterThan(0);
        expect(noteBox.y + noteBox.height, id).toBeLessThanOrEqual(imageBox.y + 1);
        expect(Math.abs(noteBox.x - imageBox.x), id).toBeLessThan(imageBox.width);
      }

      // The real screen is not a mockup and carries no disclaimer.
      await expect(
        page.locator(
          '[data-testid="mockup-disclaimer"][data-attachment-id="capture-fixture-settings"]',
        ),
      ).toHaveCount(0);
      await expect(page.getByTestId('mockup-disclaimer')).toHaveCount(2);
    } finally {
      await rm(workspaceRoot, { recursive: true, force: true });
    }
  });
});
