/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * WebUI tests of the history search's filter language, in a real browser:
 * "Search box", "Advanced search panel" and "Tests" of
 * `specs/Encrypted-Chat-History-Database.md`, section "Filter language and
 * advanced search in the history sidebar". The search box heads the left
 * sidebar (the one the home page and the task page share) and searches its
 * History group, where the chats it finds are listed.
 *
 * Covered: keyboard completion of keys and values, the panel and the text
 * staying in sync both ways, tag clicks adding a filter, the `?q=` URL
 * round-trip, the sign-in and step-up notices in the History group, and the
 * removed All/Coding/Chat toggle.
 *
 * Why the REST endpoints are stubbed with `page.route`: these tests are about
 * what the sidebar does with the query text (completion, rewriting, the URL,
 * the parameters it sends), not about filtering itself. The server's
 * filtering and facets are tested against a real store by the HSF2 REST
 * tests (`crates/ah-rest-server/src/handlers/chat_history/filters.rs`). The
 * harness's `mock_server` does route `/api/v1/chat-history/*` to the real
 * handlers, but it is built with an unconfigured history key source (every
 * history endpoint answers 503) and has no way to seed a store, so serving
 * fixtures from it would need a mock-only key source and a seeding endpoint
 * in the server. Instead every test asserts the *exact* parameter set of the
 * last `GET /api/v1/chat-history/sessions` (`expectLastSessionsQuery`),
 * spelled as the HSF2 tests spell the parameters the server accepts. The
 * stub's own narrowing (a `provider` or `account` filter that excludes the
 * fixture chat hides it) only stands in for the server so the list visibly
 * reacts; completion narrowing and the panel are the WebUI's real logic. The task
 * routes follow `complete-rest-m1-task-details.spec.ts`. All values
 * (accounts on example.test, ids, titles) are invented fixtures.
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname } from 'node:path';

import { expect, test, type Page } from '@playwright/test';

const TASK_ID = 'task-history-filters';
const SESSION_ID = 'task-history-filters-leaf';

const FACETS = {
  providers: [
    { value: 'claude', count: 12 },
    { value: 'chatgpt', count: 7 },
    { value: 'grok', count: 2 },
  ],
  accounts: [
    { value: 'ada@example.test', provider: 'claude', count: 9 },
    { value: 'bo@example.test', provider: 'chatgpt', count: 7 },
  ],
  profiles: [{ value: 'Profile 3', provider: 'claude', count: 4 }],
  models: [{ value: 'gpt-9', count: 5 }],
};

const CHAT_ITEM = {
  id: 'chat-fixture-1',
  sessionKind: 'chat',
  provider: 'chatgpt',
  accountEmail: 'bo@example.test',
  profileName: null,
  externalId: 'ext-1',
  title: 'Plan the release notes',
  model: 'gpt-9',
  createdAt: '2026-10-18T09:00:00Z',
  updatedAt: '2026-10-19T09:00:00Z',
  turnCount: 4,
  encryptedAtRest: true,
  snippet: null,
};

/** The query parameters of every `GET /api/v1/chat-history/sessions` the page sent. */
type SessionRequests = URLSearchParams[];

async function fulfillJson(route: import('@playwright/test').Route, body: unknown) {
  await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(body) });
}

/** The requests of the running test, written to its log afterwards. */
let currentRequests: SessionRequests = [];

async function installRoutes(page: Page): Promise<SessionRequests> {
  const sessionRequests: SessionRequests = [];
  currentRequests = sessionRequests;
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
      vcs: { repo_url: 'https://example.test/acme/project', branch: 'history-filters' },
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
  await page.route('**/api/v1/chat-history/facets', route => fulfillJson(route, FACETS));
  await page.route('**/api/v1/chat-history/sessions?**', route => {
    const params = new URL(route.request().url()).searchParams;
    sessionRequests.push(params);
    // A provider or account filter that excludes the fixture chat hides it,
    // as the server would.
    const excludes = (name: string, value: string) => {
      const filter = params.get(name);
      return filter !== null && !filter.split(',').includes(value);
    };
    const hidden =
      excludes('provider', CHAT_ITEM.provider) || excludes('account', CHAT_ITEM.accountEmail);
    const items = hidden ? [] : [CHAT_ITEM];
    return fulfillJson(route, { items, total: items.length });
  });
  return sessionRequests;
}

/**
 * Waits until the last sessions request carries exactly `expected`: every
 * parameter, nothing more, as the debounced query settles. `limit=100` is
 * always sent.
 */
async function expectLastSessionsQuery(
  requests: SessionRequests,
  expected: Record<string, string>,
): Promise<void> {
  const canonical = (entries: [string, string][]) =>
    JSON.stringify(entries.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)));
  const want = canonical(Object.entries({ ...expected, limit: '100' }));
  await expect
    .poll(
      () => {
        const last = requests.at(-1);
        return last ? canonical([...last.entries()]) : null;
      },
      { timeout: 10_000 },
    )
    .toBe(want);
}

/** Opens the task page (with `?q=query` when given) and the left sidebar's History group. */
async function openTask(page: Page, query?: string): Promise<void> {
  const search = query === undefined ? '' : `?${new URLSearchParams({ q: query }).toString()}`;
  await page.goto(`/tasks/${TASK_ID}${search}`, { waitUntil: 'domcontentloaded' });
  await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true', {
    timeout: 45_000,
  });
  await expect(page.getByTestId('task-details')).toBeVisible({ timeout: 30_000 });
  await expect(page.getByTestId('history-search')).toBeVisible();
  // A query in the URL opens History by itself.
  if (!query) await page.locator('[data-testid="sidebar-history-toggle"]:visible').click();
}

/** A row of the History group (a chat the history search found). */
const historyRow = (page: Page, id: string) =>
  page.locator(`[data-testid="left-sidebar"] [data-node="history"][data-id="${id}"]:visible`);

const searchInput = (page: Page) => page.getByTestId('sidebar-session-search-input');
const options = (page: Page) => page.getByTestId('history-completion-option');

/** Types at the end of the search box, as a user would. */
async function typeAtEnd(page: Page, text: string): Promise<void> {
  const input = searchInput(page);
  await input.focus();
  await input.press('End');
  await input.pressSequentially(text);
}

test.describe('History sidebar filters (HSF3)', () => {
  test.describe.configure({ timeout: 90_000 });
  // Dates resolve in the viewer's zone. A zone off UTC makes the `after`
  // instant differ from the UTC midnight a zone bug would produce.
  test.use({ timezoneId: 'America/New_York' });

  // One log per test with the page URL and every sessions request, so a
  // failure can be read without rerunning it.
  test.afterEach(async ({ page }, testInfo) => {
    const logPath = testInfo.outputPath('history-sidebar-filters.log');
    mkdirSync(dirname(logPath), { recursive: true });
    writeFileSync(
      logPath,
      [
        `test=${testInfo.title}`,
        `url=${page.url()}`,
        ...currentRequests.map(r => `sessions?${r.toString()}`),
      ].join('\n') + '\n',
    );
    currentRequests = [];
    if (testInfo.status !== testInfo.expectedStatus) {
      testInfo.annotations.push({ type: 'log', description: logPath });
    }
  });

  test('history_sidebar_has_no_kind_toggle', async ({ page }) => {
    const requests = await installRoutes(page);
    await openTask(page);
    await expect(page.getByTestId('sidebar-session-kind-toggle')).toHaveCount(0);
    await expect(historyRow(page, CHAT_ITEM.id)).toBeVisible();
    // No query lists both kinds: no kind (nor any other filter) is sent.
    await expectLastSessionsQuery(requests, {});
  });

  // SDS5: a WebUI opened without the one-time login link gets `401
  // data-auth-required` from the history endpoints. The sidebar says how to
  // sign in instead of showing an empty history that reads as "no history".
  // The refusal is the daemon's (`crates/ah-rest-server/src/data_auth.rs`;
  // its HTTP behaviour is tested in `tests/data_endpoint_auth.rs`).
  test('history_sidebar_asks_to_sign_in_when_the_daemon_refuses', async ({ page }) => {
    const requests = await installRoutes(page);
    const refuse = (route: import('@playwright/test').Route) =>
      route.fulfill({
        status: 401,
        contentType: 'application/problem+json',
        headers: { 'WWW-Authenticate': 'AhSessionToken, AhUiToken' },
        body: JSON.stringify({
          type: 'https://docs.example.com/errors/data-auth-required',
          title: 'Data Endpoint Authentication Required',
          status: 401,
        }),
      });
    // Registered after `installRoutes`, so these take precedence.
    await page.route('**/api/v1/chat-history/facets', refuse);
    await page.route('**/api/v1/chat-history/sessions?**', route => {
      requests.push(new URL(route.request().url()).searchParams);
      return refuse(route);
    });
    await openTask(page);

    const notice = page.getByTestId('history-sign-in-required');
    await expect(notice).toBeVisible();
    await expect(notice).toContainText('ah webui --open');
    await expect(historyRow(page, CHAT_ITEM.id)).toHaveCount(0);
  });

  test('history_sidebar_shows_no_sign_in_notice_when_signed_in', async ({ page }) => {
    await installRoutes(page);
    await openTask(page);
    await expect(historyRow(page, CHAT_ITEM.id)).toBeVisible();
    await expect(page.getByTestId('history-sign-in-required')).toHaveCount(0);
  });

  // SDS6: when the read budget is spent (or the history needs a step-up for
  // every read) the daemon answers `403 step-up-required` with the usable
  // methods. The page prompts, posts the proof to `/api/v1/auth/step-up`, and
  // reads again. The daemon's side is tested over real HTTP in
  // `crates/ah-rest-server/tests/data_access_step_up.rs`.
  const stepUpRefusal = (route: import('@playwright/test').Route) =>
    route.fulfill({
      status: 403,
      contentType: 'application/problem+json',
      body: JSON.stringify({
        type: 'https://docs.example.com/errors/step-up-required',
        title: 'Step-Up Required',
        status: 403,
        detail:
          'the snippets-per-hour read budget is exhausted (1000 of 1000 used in the last hour)',
        errors: { stepUpMethods: ['history-passphrase'] },
      }),
    });

  test('history_step_up_prompt_confirms_and_reads_again', async ({ page }) => {
    const requests = await installRoutes(page);
    let granted = false;
    const stepUps: unknown[] = [];
    await page.route('**/api/v1/chat-history/sessions?**', route => {
      requests.push(new URL(route.request().url()).searchParams);
      if (!granted) return stepUpRefusal(route);
      return fulfillJson(route, { items: [CHAT_ITEM], total: 1 });
    });
    await page.route('**/api/v1/auth/step-up', route => {
      stepUps.push(JSON.parse(route.request().postData() ?? 'null'));
      granted = true;
      return fulfillJson(route, {
        grant: { method: 'history-passphrase', expiresAt: '2026-10-21T10:15:00+00:00' },
      });
    });
    await openTask(page);

    const prompt = page.getByTestId('step-up-prompt');
    await expect(prompt).toBeVisible();
    await expect(page.getByTestId('step-up-detail')).toContainText('read budget is exhausted');
    await expect(historyRow(page, CHAT_ITEM.id)).toHaveCount(0);
    await page.getByTestId('step-up-passphrase-input').fill('invented-passphrase');
    await page.getByTestId('step-up-submit').click();

    await expect(prompt).toHaveCount(0);
    await expect(historyRow(page, CHAT_ITEM.id)).toBeVisible();
    expect(stepUps).toEqual([{ method: 'history-passphrase', passphrase: 'invented-passphrase' }]);
  });

  test('history_step_up_prompt_reports_a_wrong_passphrase', async ({ page }) => {
    await installRoutes(page);
    await page.route('**/api/v1/chat-history/sessions?**', stepUpRefusal);
    await page.route('**/api/v1/auth/step-up', route =>
      route.fulfill({
        status: 403,
        contentType: 'application/problem+json',
        body: JSON.stringify({
          type: 'https://docs.example.com/errors/step-up-failed',
          title: 'Step-Up Failed',
          status: 403,
          detail: 'the history-passphrase step-up failed: the passphrase is wrong',
        }),
      }),
    );
    await openTask(page);
    await page.getByTestId('step-up-passphrase-input').fill('not-the-passphrase');
    await page.getByTestId('step-up-submit').click();
    await expect(page.getByTestId('step-up-error')).toContainText('the passphrase is wrong');
    await expect(page.getByTestId('step-up-prompt')).toBeVisible();
    await page.getByTestId('step-up-dismiss').click();
    await expect(page.getByTestId('step-up-prompt')).toHaveCount(0);
  });

  test('data_source_audit_page_lists_reads_and_the_chain', async ({ page }) => {
    await page.route('**/api/v1/audit/data-sources?**', route =>
      fulfillJson(route, {
        records: [
          {
            seq: 4,
            decidedAt: '2026-10-21T10:00:02+00:00',
            verb: 'data-source.read',
            decision: 'allow',
            reason: 'step-up-grant',
            resource: 'chat-history/sessions/chat-fixture-1',
            detail: {
              principal: { kind: 'human-ui', credential: '0a1b2c3d4e5f6071' },
              itemCount: 1,
              bytes: 2048,
              masked: 0,
              maskingLifted: true,
            },
          },
          {
            seq: 3,
            decidedAt: '2026-10-21T10:00:01+00:00',
            verb: 'data-source.read',
            decision: 'deny',
            reason: 'read-budget-exhausted',
            resource: 'chat-history/sessions/chat-fixture-1',
            detail: { principal: { kind: 'agent-session', sessionId: 'ses-fixture' } },
          },
        ],
        chain: { verified: true },
      }),
    );
    await page.goto('/audit/data-sources', { waitUntil: 'domcontentloaded' });
    await expect(page.getByTestId('data-source-audit')).toBeVisible({ timeout: 30_000 });
    await expect(page.getByTestId('data-source-audit-chain')).toHaveText('Audit chain: verified.');
    const rows = page.getByTestId('data-source-audit-record');
    await expect(rows).toHaveCount(2);
    await expect(rows.nth(0)).toContainText('human-ui:0a1b2c3d4e5f6071');
    await expect(rows.nth(0)).toContainText('unmasked');
    await expect(rows.nth(1)).toContainText('deny (read-budget-exhausted)');
    await expect(rows.nth(1)).toContainText('agent-session:ses-fixture');
  });

  test('history_search_completion_keyboard', async ({ page }) => {
    const requests = await installRoutes(page);
    await openTask(page);

    await typeAtEnd(page, 'pro');
    await expect(options(page)).toHaveText([/^provider:/, /^profile:/]);
    await expect(options(page).nth(0)).toHaveAttribute('aria-selected', 'true');
    await searchInput(page).press('ArrowDown');
    await expect(options(page).nth(1)).toHaveAttribute('aria-selected', 'true');
    await searchInput(page).press('ArrowUp');
    await searchInput(page).press('Enter');
    await expect(searchInput(page)).toHaveValue('provider:');

    // Values follow the key, by count.
    await expect(options(page).first()).toHaveAttribute('data-value', 'claude');
    await expect(options(page).nth(1)).toHaveAttribute('data-value', 'chatgpt');
    await searchInput(page).pressSequentially('ch');
    await expect(options(page)).toHaveCount(1);
    await searchInput(page).press('Tab');
    await expect(searchInput(page)).toHaveValue('provider:chatgpt');
    await expect(page.getByTestId('history-completion-popup')).toBeHidden();
    await expect(page.locator('[data-history-chip][data-key="provider"]')).toHaveCount(1);

    // Accounts are narrowed by the provider filter and show their provider.
    await typeAtEnd(page, ' account:');
    await expect(options(page)).toHaveCount(1);
    await expect(options(page).first()).toHaveAttribute('data-value', 'bo@example.test');
    await expect(options(page).first()).toContainText('chatgpt');

    // Esc closes the popup without touching the text.
    await searchInput(page).press('Escape');
    await expect(page.getByTestId('history-completion-popup')).toBeHidden();
    // ... and does not trigger the page's own Esc shortcut (back to the dashboard).
    await expect(page).toHaveURL(new RegExp(`/tasks/${TASK_ID}`));
    await expect(searchInput(page)).toHaveValue('provider:chatgpt account:');

    // Accepting never submits: the request follows the settled text only.
    for (const _ of ' account:') await searchInput(page).press('Backspace');
    await expect(searchInput(page)).toHaveValue('provider:chatgpt');
    await expectLastSessionsQuery(requests, { provider: 'chatgpt' });

    // An invalid term is underlined and its error shown.
    const sentBeforeTypo = requests.length;
    await typeAtEnd(page, ' kind:robot');
    await expect(page.locator('[data-history-invalid="true"]')).toHaveCount(1);
    await expect(page.getByTestId('history-completion-error')).toContainText('robot');
    // ... and it is never sent, so a typo narrows nothing. Wait past the
    // debounce so a request for the settled text would have gone out.
    await page.waitForTimeout(800);
    expect(requests.slice(sentBeforeTypo).map(r => r.get('kind'))).not.toContain('robot');
    await expectLastSessionsQuery(requests, { provider: 'chatgpt' });
    // Still on the task page: no Esc above reached the page's own shortcut.
    await expect(page).toHaveURL(new RegExp(`/tasks/${TASK_ID}`));
  });

  test('history_advanced_panel_two_way_sync', async ({ page }) => {
    const requests = await installRoutes(page);
    await openTask(page);
    await typeAtEnd(page, 'flaky');
    await page.getByTestId('history-advanced-toggle').click();
    await expect(page.getByTestId('history-advanced-panel')).toBeVisible();

    // Panel -> text.
    await page.getByTestId('history-panel-kind-chat').click();
    await expect(searchInput(page)).toHaveValue('kind:chat flaky');
    await page.getByTestId('history-panel-provider-include-claude').click();
    await page.getByTestId('history-panel-provider-include-chatgpt').click();
    await page.getByTestId('history-panel-provider-exclude-grok').click();
    // Two included providers are comma alternatives of one term.
    await expect(searchInput(page)).toHaveValue(
      'kind:chat provider:claude,chatgpt -provider:grok flaky',
    );
    await page.getByTestId('history-panel-account-ada@example.test').check();
    await expect(searchInput(page)).toHaveValue(
      'kind:chat provider:claude,chatgpt -provider:grok account:ada@example.test flaky',
    );

    // Text -> panel.
    await typeAtEnd(page, ' has:citations');
    await expect(page.getByTestId('history-panel-has-citations')).toBeChecked();
    await expect(page.getByTestId('history-panel-kind-chat')).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    // Typed alternatives and negation show in the controls.
    await typeAtEnd(page, ' model:gpt-9');
    await expect(page.getByTestId('history-panel-model-gpt-9')).toBeChecked();
    await expect(page.getByTestId('history-panel-provider-grok')).toHaveAttribute(
      'data-state',
      'exclude',
    );
    await expect(page.getByTestId('history-panel-provider-chatgpt')).toHaveAttribute(
      'data-state',
      'include',
    );
    // Dropping an alternative from the typed comma list turns its control off.
    await searchInput(page).fill(
      'kind:chat provider:claude -provider:grok account:ada@example.test flaky has:citations model:gpt-9',
    );
    await expect(page.getByTestId('history-panel-provider-chatgpt')).toHaveAttribute(
      'data-state',
      'none',
    );
    await expect(page.getByTestId('history-panel-provider-claude')).toHaveAttribute(
      'data-state',
      'include',
    );

    // The date control writes a local day, which is sent as the first
    // instant of that day in the viewer's zone (America/New_York, EDT). A
    // new key's term goes after the last filter term.
    await page.getByTestId('history-panel-after').fill('2026-10-01');
    await expect(searchInput(page)).toHaveValue(
      'kind:chat provider:claude -provider:grok account:ada@example.test flaky has:citations model:gpt-9 after:2026-10-01',
    );

    // Every key reaches the server as the structured parameter HSF2 accepts:
    // negation as not_provider, the free text as q.
    await expectLastSessionsQuery(requests, {
      kind: 'chat',
      provider: 'claude',
      not_provider: 'grok',
      account: 'ada@example.test',
      model: 'gpt-9',
      after: '2026-10-01T04:00:00Z',
      has: 'citations',
      q: 'flaky',
    });

    // Clear keeps the free text.
    await page.getByTestId('history-panel-clear').click();
    await expect(searchInput(page)).toHaveValue('flaky');
    await expectLastSessionsQuery(requests, { q: 'flaky' });
    await expect(page.getByTestId('history-panel-kind-any')).toHaveAttribute(
      'aria-pressed',
      'true',
    );
  });

  test('history_tag_click_adds_filter', async ({ page }) => {
    const requests = await installRoutes(page);
    await openTask(page);
    await page.getByTestId(`chat-history-sidebar-provider-${CHAT_ITEM.id}`).click();
    await expect(searchInput(page)).toHaveValue('provider:chatgpt');
    await page.getByTestId(`chat-history-sidebar-account-${CHAT_ITEM.id}`).click();
    await expect(searchInput(page)).toHaveValue('provider:chatgpt account:bo@example.test');
    // The list narrows to that account: the request carries it, and the
    // account's chat is still listed.
    await expectLastSessionsQuery(requests, {
      provider: 'chatgpt',
      account: 'bo@example.test',
    });
    await expect(historyRow(page, CHAT_ITEM.id)).toBeVisible();
    // A second click adds nothing.
    await page.getByTestId(`chat-history-sidebar-account-${CHAT_ITEM.id}`).click();
    await expect(searchInput(page)).toHaveValue('provider:chatgpt account:bo@example.test');
  });

  // Typing on while `?q=` writes happen keeps every keystroke, and the URL
  // ends on the final text.
  test('history_query_url_follows_continued_typing', async ({ page }) => {
    await installRoutes(page);
    await openTask(page);
    let expected = '';
    for (let i = 0; i < 8; i++) {
      const word = `${i === 0 ? '' : ' '}w${i}`;
      expected += word;
      await typeAtEnd(page, word);
      // Around the debounce, so writes are in flight while typing goes on.
      await page.waitForTimeout(150 + 20 * i);
    }
    await expect(searchInput(page)).toHaveValue(expected);
    await expect
      .poll(() => new URL(page.url()).searchParams.get('q'), { timeout: 10_000 })
      .toBe(expected);
    await expect(searchInput(page)).toHaveValue(expected);
  });

  test('history_query_url_round_trip', async ({ page }) => {
    const requests = await installRoutes(page);
    await openTask(page);
    await typeAtEnd(page, 'provider:claude notes');
    await expect(page).toHaveURL(/[?&]q=provider%3Aclaude(\+|%20)notes/, { timeout: 10_000 });

    await page.reload({ waitUntil: 'domcontentloaded' });
    await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true', {
      timeout: 45_000,
    });
    await expect(searchInput(page)).toHaveValue('provider:claude notes');
    await expectLastSessionsQuery(requests, { provider: 'claude', q: 'notes' });

    // A bookmarked filtered view opens as such.
    await openTask(page, 'kind:chat');
    await expect(searchInput(page)).toHaveValue('kind:chat');
    await expectLastSessionsQuery(requests, { kind: 'chat' });
    await expect(historyRow(page, CHAT_ITEM.id)).toBeVisible();
  });
});
