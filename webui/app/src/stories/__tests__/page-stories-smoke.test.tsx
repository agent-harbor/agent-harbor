/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The page stories of the pages moved onto page ViewModels after the first
 * unification pass render over their stand-ins (WTA-AREQ5, WTA-AREQ10): each
 * mounts with every network request (fetch, EventSource, WebSocket) refused
 * and recorded, shows its page, runs its play function, and fails if it made
 * any request.
 */

import { cleanup, render } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { MetaProvider } from '@solidjs/meta';
import type { JSX } from 'solid-js';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';

import * as accountLimits from '../pages/AccountLimits.stories';
import * as admin from '../pages/Admin.stories';
import * as login from '../auth/LoginPage.stories';
import * as resetPassword from '../auth/ResetPasswordPage.stories';
import * as signup from '../auth/SignupPage.stories';
import * as credentials from '../pages/Credentials.stories';
import * as inbox from '../pages/Inbox.stories';
import * as dataSourceAudit from '../pages/DataSourceAudit.stories';
import * as marketplace from '../pages/Marketplace.stories';
import * as onboarding from '../pages/Onboarding.stories';
import * as plan from '../pages/Plan.stories';
import * as scheduledTasks from '../pages/ScheduledTasks.stories';
import * as sessionAnalytics from '../pages/SessionAnalytics.stories';
import * as signIn from '../pages/SignIn.stories';
import * as portal from '../pages/Portal.stories';
import * as sharedSession from '../pages/SharedSession.stories';
import * as chatHistory from '../pages/TaskDetailsChatHistory.stories';
import * as taskDetailsQuestions from '../pages/TaskDetailsQuestions.stories';

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

// xterm (a question's embedded terminal) asks for the device pixel ratio's
// media query, which jsdom lacks; as in task-details-stories-views.test.tsx.
beforeAll(() => {
  if (!window.matchMedia) {
    window.matchMedia = ((query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      dispatchEvent: () => false,
    })) as unknown as typeof window.matchMedia;
  }
});

interface StoryLike {
  render?: (args: Record<string, unknown>, context: unknown) => JSX.Element;
  play?: (context: { canvasElement: HTMLElement }) => Promise<void>;
}

/** Each story file and a test id its page always draws. */
const files: [string, Record<string, unknown>, string][] = [
  ['account limits', accountLimits, '[data-testid="account-limits-page"]'],
  ['credentials', credentials, '[data-testid="add-account-button"]'],
  // The admin layout's section tabs frame every admin page.
  ['admin', admin, '[data-testid="app-shell-page"] h1, [data-testid="app-shell-page"] h2'],
  [
    'data-source audit',
    dataSourceAudit,
    '[data-testid="data-source-audit-chain"], [data-testid="data-source-audit-unavailable"]',
  ],
  ['login', login, 'h1, h2, [data-testid="platform-feature-unavailable"]'],
  ['signup', signup, 'h1, h2, [data-testid="platform-feature-unavailable"]'],
  ['reset password', resetPassword, 'h1, h2, [data-testid="platform-feature-unavailable"]'],
  // The inbox page (WINBOX-AREQ1): its list, or its loading, empty or error state.
  [
    'inbox',
    inbox,
    '[data-testid="inbox-page-list"], [data-testid="inbox-page-loading"], [data-testid="inbox-page-empty"], [data-testid="inbox-page-error"]',
  ],
  ['marketplace', marketplace, '[role="tablist"]'],
  // The wizard (the platform's, or the contract's notice) or the upgrade card.
  ['onboarding', onboarding, 'h1, h2, [data-testid="platform-feature-unavailable"]'],
  ['plan', plan, '[data-testid="plan-page"]'],
  [
    'scheduled tasks',
    scheduledTasks,
    '[data-testid="scheduled-tasks-list"], [data-testid="scheduled-task-detail"]',
  ],
  ['portal', portal, '[data-testid="app-shell-page"] h1, [data-testid="app-shell-page"] h2'],
  [
    'session analytics',
    sessionAnalytics,
    '[data-testid="analytics-screen"], [data-testid="session-analytics-loading"]',
  ],
  ['sign in', signIn, 'form, [data-testid="sign-in-passkey-alternative"], h1'],
  [
    'shared session',
    sharedSession,
    '[data-testid="shared-session-view"], [data-testid="shared-session-missing"]',
  ],
  ['chat history', chatHistory, '[data-testid="chat-conversation-history-view"]'],
  // The task page's questions, the Manager's included (TDP-AREQ22, TDP-AREQ26).
  ['task details questions', taskDetailsQuestions, '[data-testid="feedback-requests"]'],
];

describe('page stories run over their stand-ins', () => {
  for (const [file, stories, landmark] of files) {
    for (const [name, story] of Object.entries(stories as Record<string, StoryLike>)) {
      if (name === 'default' || typeof story.render !== 'function') continue;
      it(`${file} ${name}`, async () => {
        // Any request a story makes is a stand-in the page is missing: the
        // test records each and fails on the first (the page itself may
        // swallow the rejection).
        const requests: string[] = [];
        const refuse = (what: string) => {
          requests.push(what);
          return new Error(`a story reached the network: ${what}`);
        };
        vi.stubGlobal(
          'fetch',
          vi.fn(async (input: RequestInfo | URL) => {
            throw refuse(`fetch ${String(input instanceof Request ? input.url : input)}`);
          }),
        );
        // Constructors that refuse: `new EventSource(url)` throws.
        vi.stubGlobal(
          'EventSource',
          vi.fn(function (url: string | URL) {
            throw refuse(`EventSource ${String(url)}`);
          }),
        );
        vi.stubGlobal(
          'WebSocket',
          vi.fn(function (url: string | URL) {
            throw refuse(`WebSocket ${String(url)}`);
          }),
        );
        const history = createMemoryHistory();
        history.set({ value: '/' });
        const { container } = render(() => (
          <MetaProvider>
            <MemoryRouter history={history}>
              <Route path="*" component={() => story.render!({}, {})} />
            </MemoryRouter>
          </MetaProvider>
        ));
        await vi.waitFor(() => expect(container.querySelector(landmark)).not.toBeNull());
        if (story.play) await story.play({ canvasElement: container as HTMLElement });
        // Let the effects the page started settle before judging.
        await new Promise(resolve => setTimeout(resolve, 50));
        expect(requests).toEqual([]);
      });
    }
  }
});
