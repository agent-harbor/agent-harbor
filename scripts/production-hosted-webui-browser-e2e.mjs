// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import assert from 'node:assert/strict';
import { chromium } from 'playwright';

function required(name) {
  const value = process.env[name];
  assert(value, `${name} is required`);
  return value;
}

function requiredCount(name) {
  const value = Number.parseInt(required(name), 10);
  assert(Number.isSafeInteger(value) && value > 0, `${name} must be a positive integer`);
  return value;
}

const baseUrl = required('BASE_URL').replace(/\/$/, '');
const cookieName = required('SESSION_COOKIE_NAME');
const cookieValue = required('SESSION_COOKIE_VALUE');
const expectedUserId = required('EXPECTED_USER_ID');
const expectedEmail = required('EXPECTED_EMAIL');
const expectedOrgId = required('EXPECTED_ORG_ID');
const defaultTeam = {
  id: required('DEFAULT_TEAM_ID'),
  label: required('DEFAULT_TEAM_LABEL'),
  task: required('DEFAULT_TASK_ID'),
  session: required('DEFAULT_SESSION_ID'),
  executor: required('DEFAULT_EXECUTOR_ID'),
  executorCount: requiredCount('DEFAULT_EXECUTOR_COUNT'),
};
const secondTeam = {
  id: required('SECOND_TEAM_ID'),
  label: required('SECOND_TEAM_LABEL'),
  task: required('SECOND_TASK_ID'),
  session: required('SECOND_SESSION_ID'),
  executor: required('SECOND_EXECUTOR_ID'),
  executorCount: requiredCount('SECOND_EXECUTOR_COUNT'),
};
const crossTeam = {
  org: required('CROSS_ORG_ID'),
  id: required('CROSS_TEAM_ID'),
  task: required('CROSS_TASK_ID'),
  session: required('CROSS_SESSION_ID'),
  executor: required('CROSS_EXECUTOR_ID'),
  executorCount: requiredCount('CROSS_EXECUTOR_COUNT'),
};
const crossNativeEventMarker = required('CROSS_NATIVE_EVENT_MARKER');
const forbiddenOrgId = required('FORBIDDEN_ORG_ID');
const forbiddenTeamId = required('FORBIDDEN_TEAM_ID');
const forbiddenExecutorId = required('FORBIDDEN_EXECUTOR_ID');
const sameOrgForbiddenTeamId = required('SAME_ORG_FORBIDDEN_TEAM_ID');
const sameOrgForbiddenSessionId = required('SAME_ORG_FORBIDDEN_SESSION_ID');
const inactiveTeamId = required('INACTIVE_TEAM_ID');
const unknownTeamId = required('UNKNOWN_TEAM_ID');

const browser = await chromium.launch({ headless: true });
try {
  const unauthenticated = await browser.newContext();
  const denied = await unauthenticated.request.get(`${baseUrl}/api/v1/user/me`, {
    failOnStatusCode: false,
    headers: { accept: 'application/json' },
    maxRedirects: 0,
  });
  assert.equal(denied.status(), 401, 'unauthenticated current-user read must be denied');
  assert.equal(denied.headers()['location'], undefined, 'API auth denial must not redirect');
  const deniedNavigation = await unauthenticated.request.get(baseUrl, {
    failOnStatusCode: false,
    headers: { accept: 'text/html', host: 'agent-harbor.com' },
    maxRedirects: 0,
  });
  assert.equal(
    deniedNavigation.status(),
    302,
    'unauthenticated WebUI navigation must be denied by the production front door',
  );
  assert.match(
    deniedNavigation.headers()['location'] ?? '',
    /^https:\/\/get\.agent-harbor\.com\//,
    'unauthenticated WebUI navigation must go to the configured marketing boundary',
  );
  await unauthenticated.close();

  const context = await browser.newContext({ viewport: { width: 1440, height: 1000 } });
  const secureCookieUrl = new URL(baseUrl);
  secureCookieUrl.protocol = 'https:';
  await context.addCookies([
    {
      name: cookieName,
      value: cookieValue,
      // Chromium enforces the `__Host-` prefix at cookie registration time.
      // Register against the secure form of the same host; localhost remains a
      // trustworthy loopback origin when the fixture serves plain HTTP.
      url: secureCookieUrl.toString(),
      httpOnly: true,
      secure: true,
      sameSite: 'Lax',
    },
  ]);
  const storedCookies = await context.cookies();
  assert(
    storedCookies.some(cookie => cookie.name === cookieName && cookie.value === cookieValue),
    'Chromium must retain the real hosted session cookie',
  );

  const page = await context.newPage();
  const runtimeErrors = [];
  const teamRequests = [];
  const nativeRequests = [];
  const nativeResponses = [];
  page.on('pageerror', error => runtimeErrors.push(error.message));
  page.on('response', response => {
    if (response.status() >= 500) runtimeErrors.push(`${response.status()} ${response.url()}`);
    const url = new URL(response.url());
    if (url.pathname.endsWith(`/sessions/${crossTeam.session}/events`)) {
      nativeResponses.push({ url: response.url(), status: response.status() });
    }
  });
  page.on('request', request => {
    const url = new URL(request.url());
    if (
      url.pathname === '/api/v1/tasks' ||
      url.pathname === '/api/v1/sessions' ||
      url.pathname === '/api/v1/executors/summary'
    ) {
      teamRequests.push({ path: url.pathname, team: request.headers()['x-ah-team'] });
    }
    if (url.pathname.endsWith(`/sessions/${crossTeam.session}/events`)) {
      nativeRequests.push({
        url: request.url(),
        resourceType: request.resourceType(),
        teamHeader: request.headers()['x-ah-team'],
        selectedTeam: url.searchParams.get('__ah_selected_team'),
        from: url.searchParams.get('from'),
      });
    }
  });

  const navigation = await page.goto(baseUrl, {
    waitUntil: 'domcontentloaded',
    timeout: 30_000,
  });
  assert.equal(navigation?.status(), 200, 'authenticated hosted WebUI navigation must load CSR');

  await page.waitForFunction(() => document.body.dataset.hydrated === 'true', undefined, {
    timeout: 30_000,
  });
  const bootstrap = await page.evaluate(async () => {
    const read = async path => {
      const response = await fetch(path, { credentials: 'same-origin' });
      const text = await response.text();
      let body;
      try {
        body = JSON.parse(text);
      } catch {
        body = text;
      }
      return { status: response.status, body };
    };
    return {
      capabilities: await read('/api/v1/platform/capabilities'),
      currentUser: await read('/api/v1/user/me'),
    };
  });
  assert.equal(bootstrap.capabilities.status, 200);
  assert.equal(bootstrap.capabilities.body.mode, 'hosted');
  assert.equal(bootstrap.capabilities.body.auth, true);
  assert.equal(bootstrap.currentUser.status, 200);
  assert.equal(bootstrap.currentUser.body.id, expectedUserId);
  assert.equal(bootstrap.currentUser.body.email, expectedEmail);
  assert.equal(bootstrap.currentUser.body.orgId, expectedOrgId);
  assert.equal(bootstrap.currentUser.body.teams.length, 3);
  assert(
    bootstrap.currentUser.body.teams.some(team => team.team_id === defaultTeam.id),
    'default team must be in the live profile',
  );
  assert(
    bootstrap.currentUser.body.teams.some(
      team => team.team_id === crossTeam.id && team.org_id === crossTeam.org,
    ),
    'authorized cross-org team must be in the live profile',
  );
  assert(
    !bootstrap.currentUser.body.teams.some(
      team =>
        team.team_id === forbiddenTeamId ||
        team.team_id === sameOrgForbiddenTeamId ||
        team.org_id === forbiddenOrgId,
    ),
    'cross-org and same-org nonmember teams must not leak through the profile',
  );

  const teamSwitcher = page.getByTestId('team-switcher');
  try {
    await teamSwitcher.waitFor({ state: 'visible', timeout: 30_000 });
  } catch (error) {
    throw new Error(
      `${error.message}\nbootstrap=${JSON.stringify(bootstrap)}\nruntime=${runtimeErrors.join('; ')}\nbody=${await page.locator('body').innerText()}`,
    );
  }
  assert.equal(await page.getByTestId('team-option').count(), 3);
  assert.equal(await page.getByRole('button', { name: 'All teams', exact: true }).count(), 0);
  const defaultButton = page.getByRole('button', { name: defaultTeam.label, exact: true });
  const secondButton = page.getByRole('button', { name: secondTeam.label, exact: true });
  await defaultButton.waitFor({ state: 'visible', timeout: 30_000 });
  await secondButton.waitFor({ state: 'visible', timeout: 30_000 });
  assert.equal(await defaultButton.getAttribute('aria-pressed'), 'true');
  await page.waitForURL(url => url.searchParams.get('team') === defaultTeam.id);

  async function waitForTeamTraffic(teamId) {
    const deadline = Date.now() + 30_000;
    while (Date.now() < deadline) {
      if (
        ['/api/v1/tasks', '/api/v1/sessions', '/api/v1/executors/summary'].every(path =>
          teamRequests.some(entry => entry.path === path && entry.team === teamId),
        )
      ) {
        return;
      }
      await new Promise(resolve => setTimeout(resolve, 25));
    }
    throw new Error(`did not observe selected-team task/session/summary traffic for ${teamId}`);
  }

  async function snapshot(team) {
    return page.evaluate(
      async ({ team }) => {
        const read = async path => {
          const response = await fetch(path, {
            credentials: 'same-origin',
            headers: { 'X-AH-Team': team },
          });
          return { status: response.status, body: await response.json() };
        };
        return {
          tasks: await read('/api/v1/tasks'),
          sessions: await read('/api/v1/sessions'),
          executors: await read('/api/v1/executors'),
        };
      },
      { team: team.id },
    );
  }

  function assertSnapshot(actual, expected, label) {
    assert.equal(actual.tasks.status, 200, `${label} tasks status`);
    assert.deepEqual(
      actual.tasks.body.tasks.map(task => task.id),
      [expected.task],
      `${label} tasks`,
    );
    assert.equal(actual.sessions.status, 200, `${label} sessions status`);
    assert.deepEqual(
      actual.sessions.body.items.map(session => session.id),
      [expected.session],
      `${label} sessions`,
    );
    assert.equal(actual.executors.status, 200, `${label} executors status`);
    assert.equal(
      actual.executors.body.items.length,
      expected.executorCount,
      `${label} executor count`,
    );
    assert(
      actual.executors.body.items.some(executor => executor.id === expected.executor),
      `${label} primary durable executor must be visible`,
    );
    assert(!actual.executors.body.items.some(executor => executor.id === forbiddenExecutorId));
  }

  const fleetButton = page.getByRole('button', { name: /^Executor fleet:/ });
  async function assertVisibleFleetCount(team, label) {
    const expected = `${team.executorCount}/${team.executorCount} ${
      team.executorCount === 1 ? 'executor' : 'executors'
    }`;
    await fleetButton.waitFor({ state: 'visible', timeout: 30_000 });
    await page.waitForFunction(
      ({ expected }) =>
        document
          .querySelector('button[aria-label^="Executor fleet:"]')
          ?.getAttribute('aria-label')
          ?.includes(expected) === true,
      { expected },
      { timeout: 30_000 },
    );
    assert.equal(
      await fleetButton.getAttribute('aria-label'),
      `Executor fleet: ${expected}`,
      label,
    );
  }

  await waitForTeamTraffic(defaultTeam.id);
  assertSnapshot(await snapshot(defaultTeam), defaultTeam, 'default team');
  await assertVisibleFleetCount(defaultTeam, 'default team visible executor badge');

  await secondButton.click();
  await page.waitForURL(url => url.searchParams.get('team') === secondTeam.id);
  await waitForTeamTraffic(secondTeam.id);
  assert.equal(await secondButton.getAttribute('aria-pressed'), 'true');
  assertSnapshot(await snapshot(secondTeam), secondTeam, 'same-org non-default team');
  await assertVisibleFleetCount(secondTeam, 'same-org visible executor badge');

  const crossButton = page.locator(`[data-team-id="${crossTeam.id}"]`);
  await crossButton.click();
  await page.waitForURL(url => url.searchParams.get('team') === crossTeam.id);
  await waitForTeamTraffic(crossTeam.id);
  assert.equal(await crossButton.getAttribute('aria-pressed'), 'true');
  assertSnapshot(await snapshot(crossTeam), crossTeam, 'authorized cross-org team');
  await assertVisibleFleetCount(crossTeam, 'cross-org visible executor badge');

  // Exercise a chosen cross-org session beyond the dashboard lists. The detail
  // read and raw HTML resource use the ordinary selected-team header. Native
  // EventSource cannot attach it, so the reserved non-secret query hint must
  // survive alongside the normal SSE cursor and deliver the seeded PG event.
  const nativeSession = await page.evaluate(
    async ({ session, team, marker }) => {
      const selectedHeaders = { 'X-AH-Team': team };
      const detailResponse = await fetch(`/api/v1/sessions/${encodeURIComponent(session)}`, {
        credentials: 'same-origin',
        headers: selectedHeaders,
      });
      const detail = await detailResponse.json();
      const rawResponse = await fetch(
        `/api/v1/sessions/${encodeURIComponent(session)}/conversation?format=html`,
        { credentials: 'same-origin', headers: selectedHeaders },
      );
      const rawBody = await rawResponse.text();

      const event = await new Promise((resolve, reject) => {
        const url =
          `/api/v1/sessions/${encodeURIComponent(session)}/events?from=0` +
          `&__ah_selected_team=${encodeURIComponent(team)}`;
        const source = new EventSource(url);
        const timer = setTimeout(() => {
          source.close();
          reject(new Error(`timed out waiting for selected-team SSE event at ${url}`));
        }, 15_000);
        source.addEventListener('session', message => {
          const parsed = JSON.parse(message.data);
          if (!JSON.stringify(parsed).includes(marker)) return;
          clearTimeout(timer);
          source.close();
          resolve(parsed);
        });
        source.onerror = () => {
          clearTimeout(timer);
          source.close();
          reject(new Error(`selected-team EventSource failed at ${url}`));
        };
      });
      return {
        detailStatus: detailResponse.status,
        detail,
        rawStatus: rawResponse.status,
        rawContentType: rawResponse.headers.get('content-type'),
        rawBody,
        event,
      };
    },
    { session: crossTeam.session, team: crossTeam.id, marker: crossNativeEventMarker },
  );
  assert.equal(nativeSession.detailStatus, 200, 'cross-org selected session detail must resolve');
  assert.equal(nativeSession.detail.id, crossTeam.session);
  assert.equal(nativeSession.rawStatus, 200, 'cross-org raw session resource must resolve');
  assert.match(nativeSession.rawContentType ?? '', /^text\/html/);
  assert.match(nativeSession.rawBody, new RegExp(crossNativeEventMarker));
  assert.match(JSON.stringify(nativeSession.event), new RegExp(crossNativeEventMarker));
  assert(
    nativeRequests.some(
      request =>
        request.resourceType === 'eventsource' &&
        request.teamHeader === undefined &&
        request.selectedTeam === crossTeam.id &&
        request.from === '0',
    ),
    `real native SSE must carry only the reserved selected-team query hint: ${JSON.stringify(nativeRequests)}`,
  );
  assert(
    nativeResponses.some(response => response.status === 200),
    `real native SSE must receive a successful response: ${JSON.stringify(nativeResponses)}`,
  );

  const sameOrgBoundary = await page.evaluate(
    async ({ session, selectedTeam, forbiddenTeam }) => {
      const request = async (path, team, headers = {}) => {
        const response = await fetch(path, {
          credentials: 'same-origin',
          headers: { ...headers, 'X-AH-Team': team },
        });
        return { status: response.status, body: await response.text() };
      };
      return {
        detail: await request(`/api/v1/sessions/${encodeURIComponent(session)}`, selectedTeam),
        raw: await request(
          `/api/v1/sessions/${encodeURIComponent(session)}/conversation?format=html`,
          selectedTeam,
        ),
        native: await request(
          `/api/v1/sessions/${encodeURIComponent(session)}/events?from=0` +
            `&__ah_selected_team=${encodeURIComponent(selectedTeam)}`,
          selectedTeam,
        ),
        selectForbidden: await request('/api/v1/tasks', forbiddenTeam),
      };
    },
    {
      session: sameOrgForbiddenSessionId,
      selectedTeam: defaultTeam.id,
      forbiddenTeam: sameOrgForbiddenTeamId,
    },
  );
  assert.equal(sameOrgBoundary.detail.status, 404, 'same-org foreign detail must be hidden');
  assert.equal(sameOrgBoundary.raw.status, 404, 'same-org foreign raw resource must be hidden');
  assert.equal(sameOrgBoundary.native.status, 404, 'same-org foreign SSE must be hidden');
  assert.equal(
    sameOrgBoundary.selectForbidden.status,
    403,
    'same-org nonmember team selection must fail closed',
  );

  const rejected = await page.evaluate(
    async ({ hints }) =>
      Promise.all(
        hints.map(async hint => {
          const response = await fetch('/api/v1/tasks', {
            credentials: 'same-origin',
            headers: { 'X-AH-Team': hint },
          });
          return { hint, status: response.status, body: await response.json() };
        }),
      ),
    {
      hints: [
        '11111111111141118111111111111111',
        unknownTeamId,
        forbiddenTeamId,
        sameOrgForbiddenTeamId,
        inactiveTeamId,
      ],
    },
  );
  for (const denial of rejected) {
    assert.equal(denial.status, 403, `invalid hint ${denial.hint} must be denied`);
    assert.equal(denial.body.error, 'forbidden');
  }

  assert.deepEqual(runtimeErrors, [], `browser runtime errors: ${runtimeErrors.join('; ')}`);
  console.log(
    JSON.stringify({
      currentUser: expectedUserId,
      selectedTeams: [defaultTeam.id, secondTeam.id, crossTeam.id],
      observedTeamRequests: teamRequests,
      nativeRequests,
      nativeResponses,
      visibleExecutorCounts: [
        defaultTeam.executorCount,
        secondTeam.executorCount,
        crossTeam.executorCount,
      ],
    }),
  );
  await context.close();
} finally {
  await browser.close();
}
