/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The top bar's search box on the dashboard, task details, the home page and
 * the workspace index, in a real browser (specs/Hub-Synced-Session-Search.md,
 * HSS-AREQ5 to HSS-AREQ9; milestone HSS4, verification "WebUI session search
 * e2e (Playwright)"). The shortcuts are global (HSS-AREQ9), so every page with
 * the upper-right box runs the same tests.
 *
 * Covered, on every page: `?` opens the key menu of the HSS2 catalogue with
 * the scope keys first; picking `agent:` and then a value filters the seeded
 * hits; `?host:x` sends exactly what `host:x` sends; the placeholder ends with
 * "Type ? for help"; Ctrl+K focuses the box with no scope and Ctrl+Shift+K
 * with `title:` entered, and neither fires while typing in another field. On
 * task details, the two sidebars' filter boxes have equal top edges
 * (RS-AREQ19, WHOME-AREQ9); the dashboard has no right sidebar and so no
 * second filter box (its right toggle is disabled), which the test asserts
 * instead. On task details the keys do not fire while the terminal has the
 * focus.
 *
 * Why `GET /api/v1/search/sessions` is stubbed with `page.route`: the hub's
 * reading of the query operators is the HSS2/HSS3 backend work, which waits
 * for SDS30 (the plan's "Ordering with SDS30"); today's handler takes free
 * text and `agent=` only, so it cannot filter by `host:` or `agent:` written
 * in the query. These tests are about what the box does with the query (the
 * `?` menu, value completion, the canonical text it sends, the hits it
 * draws, the keys), so every test asserts the *exact* parameter set of the
 * search requests the box sent (`q` and `limit`). The stub's own filtering
 * (it reads `agent:` and `host:` out of `q`) stands in for the hub only so the
 * hit list visibly reacts. The value reads (`/api/v1/agents`,
 * `/api/v1/executors`, `/api/v1/repos`) are stubbed to give the completion
 * known values. The task routes follow `history-sidebar-filters.spec.ts`. All
 * ids, titles and host names are invented fixtures.
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname } from 'node:path';

import { expect, test, type Page, type Route } from '@playwright/test';

const TASK_ID = 'task-session-search';
const SESSION_ID = 'task-session-search-leaf';

/** The seeded hits the stubbed hub holds. */
const HITS = [
  {
    session_kind: 'agent_harbor',
    session_id: 'hit-codex-gpu',
    task_id: 'task-a',
    title: 'Fix the flaky login test',
    origin_node: 'exec-gpu',
    node_hostname: 'gpu-box',
    agent_type: 'codex',
    created_at: '2026-11-30T09:00:00Z',
    updated_at: '2026-11-30T10:00:00Z',
    matched_snippet: 'the flaky login test races the cookie',
    score: 0.8,
    has_filesystem_snapshots: true,
  },
  {
    session_kind: 'agent_harbor',
    session_id: 'hit-claude-home',
    title: 'Flaky release notes',
    origin_node: 'exec-home',
    node_hostname: 'home-pc',
    native_session_id: 'native-1',
    agent_type: 'claude-code',
    created_at: '2026-11-20T09:00:00Z',
    updated_at: '2026-11-21T10:00:00Z',
    matched_snippet: 'notes for the flaky fix',
    score: 0.5,
    has_filesystem_snapshots: false,
  },
];

/** Every `GET /api/v1/search/sessions` the page sent, as its parameters. */
let searches: URLSearchParams[] = [];

async function fulfillJson(route: Route, body: unknown) {
  await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(body) });
}

/** The value of `key:` in a query, as the stub reads it (one plain value). */
function filterValue(q: string, key: string): string | null {
  const match = new RegExp(`(?:^|\\s)${key}:(\\S+)`).exec(q);
  return match ? match[1]! : null;
}

async function installSearchRoutes(page: Page): Promise<void> {
  searches = [];
  await page.route('**/api/v1/search/sessions?**', route => {
    const params = new URL(route.request().url()).searchParams;
    searches.push(params);
    const q = params.get('q') ?? '';
    const agent = filterValue(q, 'agent');
    const host = filterValue(q, 'host');
    const hits = HITS.filter(
      hit => (!agent || hit.agent_type === agent) && (!host || hit.node_hostname === host),
    );
    return fulfillJson(route, { query: q, hits, total_hits: hits.length, elapsed_ms: 1 });
  });
  await page.route('**/api/v1/agents', route =>
    fulfillJson(route, {
      items: [
        { type: 'claude-code', versions: ['latest'] },
        { type: 'codex', versions: ['latest'] },
      ],
    }),
  );
  await page.route('**/api/v1/executors', route =>
    fulfillJson(route, {
      items: [
        { id: 'gpu-box', os: 'linux' },
        { id: 'home-pc', os: 'windows' },
      ],
      total: 2,
    }),
  );
  await page.route('**/api/v1/repos', route => fulfillJson(route, []));
}

/** The task page's routes, as `history-sidebar-filters.spec.ts` stubs them. */
async function installTaskRoutes(page: Page): Promise<void> {
  await page.route(`**/api/v1/tasks/${TASK_ID}/sessions`, route =>
    fulfillJson(route, {
      task_id: TASK_ID,
      total: 1,
      sessions: [
        {
          id: SESSION_ID,
          agent: 'codex',
          role: 'implementation',
          status: 'running',
          started_at: '2026-10-19T13:00:00Z',
        },
      ],
    }),
  );
  await page.route(`**/api/v1/sessions/${SESSION_ID}`, route =>
    fulfillJson(route, {
      id: SESSION_ID,
      status: 'running',
      prompt: 'Fix the flaky login test',
      createdAt: '2026-10-19T13:00:00Z',
      vcs: { repo_url: 'https://example.test/acme/project', branch: 'session-search' },
      runtime: { type: 'local' },
      agent: { type: 'codex', version: 'latest' },
      links: {
        self: `/api/v1/sessions/${SESSION_ID}`,
        events: `/api/v1/sessions/${SESSION_ID}/events`,
        logs: `/api/v1/sessions/${SESSION_ID}/logs`,
      },
      recent_events: [],
    }),
  );
  await page.route(`**/api/v1/sessions/${SESSION_ID}/events`, route =>
    route.fulfill({ status: 200, headers: { 'Content-Type': 'text/event-stream' }, body: '' }),
  );
  await page.route(`**/api/v1/branches?sessionId=${SESSION_ID}`, route =>
    fulfillJson(route, { branches: [] }),
  );
  await page.route(`**/api/v1/sessions/${SESSION_ID}/timeline`, route =>
    fulfillJson(route, { sessionId: SESSION_ID, moments: [], durationSec: 0 }),
  );
  await page.route(`**/api/v1/sessions/${SESSION_ID}/fs-snapshots`, route =>
    fulfillJson(route, { sessionId: SESSION_ID, snapshots: [], footprint: null }),
  );
  await page.route(`**/api/v1/sessions/${SESSION_ID}/diff`, route =>
    fulfillJson(route, { diff: '', stat: '', files: [] }),
  );
  await page.route(`**/api/v1/sessions/${SESSION_ID}/files**`, route =>
    fulfillJson(route, { items: [], page: 1, perPage: 100, total: 0 }),
  );
  await page.route(`**/api/v1/tasks/${TASK_ID}/milestones`, route =>
    fulfillJson(route, { files: [] }),
  );
  await page.route(`**/api/v1/tasks/${TASK_ID}/feedback?status=pending`, route =>
    fulfillJson(route, { items: [], total: 0 }),
  );
  await page.route(`**/api/v1/sessions/${SESSION_ID}/sudo-approvals`, route =>
    fulfillJson(route, { items: [], total: 0 }),
  );
}

/** The pages with the upper-right search box, and the path each opens on. */
const PAGES = {
  dashboard: '/dashboard',
  'task details': `/tasks/${TASK_ID}`,
  // The home page has its own top bar (the task page's), not the shell's.
  home: '/',
  // The workspace index's browse page has its own top bar too (WSIX-AREQ4).
  'workspace index': '/workspaces/ws-session-search/issues',
} as const;

type PageName = keyof typeof PAGES;

async function openPage(page: Page, which: PageName): Promise<void> {
  await installSearchRoutes(page);
  if (which === 'task details') await installTaskRoutes(page);
  const path = PAGES[which];
  await page.goto(path, { waitUntil: 'domcontentloaded' });
  await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true', {
    timeout: 45_000,
  });
  await expect(box(page)).toBeVisible({ timeout: 30_000 });
  if (which === 'task details') {
    // The running session's page opens its terminal view and focuses the
    // terminal once the session has loaded (TaskDetailsPageView's center-view
    // effect). Wait for that, so it does not take the focus from the box
    // half-way through a test.
    await page.waitForFunction(() => document.activeElement?.closest('.xterm') != null, null, {
      timeout: 30_000,
    });
  }
}

const box = (page: Page) => page.locator('[data-testid="session-search"]:visible');
const input = (page: Page) => box(page).getByTestId('session-search-input');
const menu = (page: Page) => box(page).getByTestId('history-completion-option');
const hits = (page: Page) => page.getByTestId('session-search-results').getByTestId('search-hit');

/** The search requests sent so far, each as its sorted parameter list. */
const sent = () =>
  searches.map(params =>
    JSON.stringify([...params.entries()].sort(([a], [b]) => (a < b ? -1 : 1))),
  );
const expected = (q: string) =>
  JSON.stringify([
    ['limit', '20'],
    ['q', q],
  ]);

for (const which of Object.keys(PAGES) as PageName[]) {
  test.describe(`Session search box on ${which} (HSS4)`, () => {
    test.describe.configure({ timeout: 90_000 });
    test.use({ viewport: { width: 1600, height: 900 } });

    // One log per test: the page URL and every search the box sent.
    test.afterEach(async ({ page }, testInfo) => {
      const logPath = testInfo.outputPath('session-search-box.log');
      mkdirSync(dirname(logPath), { recursive: true });
      writeFileSync(
        logPath,
        [`test=${testInfo.title}`, `url=${page.url()}`, ...searches.map(p => `search?${p}`)].join(
          '\n',
        ) + '\n',
      );
      if (testInfo.status !== testInfo.expectedStatus) {
        testInfo.annotations.push({ type: 'log', description: logPath });
      }
    });

    test('session_search_placeholder_ends_with_type_question_mark_for_help', async ({ page }) => {
      await openPage(page, which);
      const placeholder = await input(page).getAttribute('placeholder');
      expect(placeholder).toMatch(/Type \? for help$/);
    });

    test('session_search_question_mark_opens_key_menu_and_agent_value_filters_hits', async ({
      page,
    }) => {
      await openPage(page, which);
      await input(page).click();
      await input(page).pressSequentially('?');
      // The scope keys first (HSS-AREQ8), then the filters.
      await expect(menu(page).nth(0)).toHaveAttribute('data-value', 'title:');
      await expect(menu(page).nth(4)).toHaveAttribute('data-value', 'milestone:');
      await expect(menu(page).nth(5)).toHaveAttribute('data-value', 'agent:');
      expect(searches).toEqual([]);

      // Picking agent: inserts it without the `?`; its values follow.
      await menu(page).nth(5).click();
      await expect(input(page)).toHaveValue('agent:');
      await expect(menu(page)).toHaveText([/^claude-code/, /^codex/]);
      await menu(page).filter({ hasText: 'codex' }).click();
      await expect(input(page)).toHaveValue('agent:codex');

      await expect.poll(sent).toEqual([expected('agent:codex')]);
      await expect(hits(page)).toHaveCount(1);
      await expect(hits(page).first()).toHaveAttribute('data-key', 'session:hit-codex-gpu');
      const first = hits(page).first();
      await expect(first.getByTestId('search-hit-excerpt')).toContainText('races the cookie');
      await expect(first.locator('[data-badge="host"]')).toHaveText('gpu-box');
      await expect(first.locator('[data-badge="agent"]')).toHaveText('codex');
      await expect(first.getByTestId('search-hit-title')).toHaveAttribute(
        'href',
        '/tasks/hit-codex-gpu',
      );
      await expect(first.locator('[data-link="recording"]')).toHaveAttribute(
        'href',
        '/api/v1/sessions/hit-codex-gpu/recording',
      );
    });

    test('session_search_question_alias_equals_plain_key', async ({ page }) => {
      await openPage(page, which);
      await input(page).click();
      await input(page).pressSequentially('?host:home-pc');
      await expect.poll(sent).toEqual([expected('host:home-pc')]);
      // The menu offers the value written out; accepting it collapses the
      // alias to `host:home-pc`, the same query, so nothing new is sent.
      await expect(menu(page)).toHaveText([/^home-pc/]);
      await input(page).press('Enter');
      await expect(input(page)).toHaveValue('host:home-pc');
      await expect(hits(page)).toHaveCount(1);
      await expect(hits(page).first()).toHaveAttribute('data-key', 'session:hit-claude-home');
      expect(sent()).toEqual([expected('host:home-pc')]);

      // Typed afresh without the `?`, the request is the very same.
      await input(page).fill('');
      await input(page).pressSequentially('host:home-pc');
      await expect.poll(() => sent().length).toBe(2);
      expect(sent()).toEqual([expected('host:home-pc'), expected('host:home-pc')]);
      await expect(hits(page)).toHaveCount(1);
      // Leaving the box writes the alias out.
      await input(page).fill('?host:home-pc');
      await page.mouse.click(5, 300);
      await expect(input(page)).toHaveValue('host:home-pc');
    });

    test('session_search_ctrl_k_focuses_with_no_scope', async ({ page }) => {
      await openPage(page, which);
      await page.locator('body').click({ position: { x: 5, y: 300 } });
      await page.keyboard.press('Control+k');
      await expect(input(page)).toBeFocused();
      await expect(input(page)).toHaveValue('');
      expect(searches).toEqual([]);
    });

    test('session_search_ctrl_shift_k_focuses_with_title_scope', async ({ page }) => {
      await openPage(page, which);
      await page.locator('body').click({ position: { x: 5, y: 300 } });
      await page.keyboard.press('Control+Shift+K');
      await expect(input(page)).toBeFocused();
      await expect(input(page)).toHaveValue('title:');
      await input(page).pressSequentially('flaky');
      await expect.poll(sent).toEqual([expected('title:flaky')]);
    });

    test('session_search_shortcuts_do_not_fire_in_another_field', async ({ page }) => {
      await openPage(page, which);
      // The left sidebar's filter box: another text field.
      const other = page.locator('[data-testid="sidebar-session-search-input"]:visible').first();
      await other.click();
      await other.pressSequentially('abc');
      await page.keyboard.press('Control+k');
      await page.keyboard.press('Control+Shift+K');
      await expect(other).toBeFocused();
      await expect(input(page)).not.toBeFocused();
      await expect(input(page)).toHaveValue('');
    });

    if (which === 'task details') {
      test('session_search_shortcuts_do_not_fire_in_the_terminal', async ({ page }) => {
        // openPage waited for the terminal to take the focus.
        await openPage(page, which);
        await page.keyboard.press('Control+k');
        await page.keyboard.press('Control+Shift+K');
        await expect(input(page)).not.toBeFocused();
        await expect(input(page)).toHaveValue('');
        expect(await page.evaluate(() => document.activeElement?.closest('.xterm') != null)).toBe(
          true,
        );
        expect(searches).toEqual([]);
      });
    }

    // RS-AREQ19 is about the two sidebars' filter boxes of the pages HSS4
    // names (HSS-AREQ5): the dashboard and task details.
    if (which === 'dashboard' || which === 'task details') {
      test('session_search_filter_boxes_top_edges_align', async ({ page }) => {
        await openPage(page, which);
        const left = page.locator('[data-testid="sidebar-session-search-input"]:visible').first();
        await expect(left).toBeVisible();
        if (which === 'dashboard') {
          // No side panel on the dashboard: no right filter box to align with.
          await expect(page.getByTestId('changes-filter-input')).toHaveCount(0);
          return;
        }
        const right = page.locator('[data-testid="changes-filter-input"]:visible').first();
        if (!(await right.isVisible())) {
          await page.getByTestId('task-details-right-sidebar-toggle').click();
        }
        await expect(right).toBeVisible({ timeout: 15_000 });
        const leftBox = await left.boundingBox();
        const rightBox = await right.boundingBox();
        expect(leftBox && rightBox).toBeTruthy();
        expect(Math.abs(leftBox!.y - rightBox!.y)).toBeLessThanOrEqual(0.5);
      });
    }
  });
}
