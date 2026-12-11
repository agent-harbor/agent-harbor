/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ5 and WTA-AREQ8 (specs/WebUI-Testing-Architecture.md): the
 * production `TaskDetailsPageView` renders through fake services alone.
 * "StoryBook is supposed to mock only services used by the ViewModels"
 * (operator, 2026-11-05): this renders the page the way a Storybook story
 * does and shows that the one mock, the services, is enough.
 *
 * What is real: the View, the ViewModel, every child component, the router
 * (a memory router), the hooks and the context providers Storybook supplies.
 * What is fake: `TaskDetailsServices` (fixtures), and `fetch`, replaced by a
 * function that fails the test if anything reaches the network, because the
 * point is that nothing needs it.
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { Suspense } from 'solid-js';
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';

import { StorybookProviders } from '../../stories/MockProviders';
import {
  BINARY_FIXTURE_PATH,
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
} from '../task-details';
import { createTaskDetailsPageVM } from '../../pages/task-details/task-details-page-vm';
import { TaskDetailsPageView } from '../../pages/task-details/TaskDetailsPageView';
import type { TaskDetailsFixture } from '../task-details';
import type { SessionEvent } from '~/lib/api';

const networkCalls: string[] = [];

beforeEach(() => {
  networkCalls.length = 0;
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL) => {
      networkCalls.push(String(input));
      throw new Error(`the page reached the network: ${String(input)}`);
    }),
  );
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

function renderPage(fixture: TaskDetailsFixture = defaultTaskDetailsFixture()) {
  const navigated: string[] = [];
  const services = createMockTaskDetailsServices(fixture, navigated);
  const history = createMemoryHistory();
  history.set({ value: `/tasks/${fixture.taskId}` });
  render(() => (
    <StorybookProviders>
      <MemoryRouter history={history}>
        <Route
          path="/tasks/:id"
          component={() => (
            <Suspense fallback={<p data-testid="loading">loading</p>}>
              <TaskDetailsPageView vm={createTaskDetailsPageVM(services)} />
            </Suspense>
          )}
        />
      </MemoryRouter>
    </StorybookProviders>
  ));
  return { navigated };
}

// The page renders a recorded run (WTA-AREQ13), heavier in jsdom than the
// hand-written events it replaced.
vi.setConfig({ testTimeout: 30_000 });

/**
 * The default fixture with this test's own edits of the sidebar's files: the
 * Code category lists a file the session's events edited, and the recorded run
 * the stories serve edits other files than the OAuth2 branch's.
 */
function withFileEdits() {
  const base = defaultTaskDetailsFixture();
  const edit = (file_path: string) =>
    ({
      type: 'file_edit',
      sessionId: base.session.id,
      file_path,
      lines_added: 1,
      lines_removed: 0,
      ts: '2026-01-26T10:24:03Z',
    }) as SessionEvent;
  return { ...base, events: [edit('src/config.ts'), edit(BINARY_FIXTURE_PATH)] };
}

describe('TaskDetailsPageView over fake services', () => {
  it('wta_areq8_the_production_view_renders_from_fake_services_alone', async () => {
    renderPage();
    await screen.findByTestId('task-details');

    // The one header, with the hamburger menu and the single breadcrumb.
    const header = screen.getByTestId('task-details-header');
    expect(within(header).getByRole('button', { name: 'Menu' })).toBeTruthy();
    expect(within(header).getAllByTestId('session-breadcrumbs')).toHaveLength(1);

    // The task list, the centre and the files panel are the shell's three regions.
    expect(screen.getByTestId('task-details-task-list-panel')).toBeTruthy();
    expect(screen.getByTestId('task-details-activity-panel')).toBeTruthy();
    expect(screen.getByTestId('task-details-files-panel')).toBeTruthy();
  });

  it('wta_areq8_the_fixture_events_reach_the_activity_feed_and_the_sidebar_shows_the_fixture', async () => {
    renderPage();
    // An event the fixture replays (the recorded run's prompt) shows as a card.
    await waitFor(() =>
      expect(screen.getByTestId('task-details-activity-panel').textContent).toContain(
        'data validation module',
      ),
    );
    // The left sidebar lists the stand-in's workspace tree, the home page's own.
    await waitFor(() =>
      expect(screen.getByTestId('task-details-task-list-panel').textContent).toContain(
        'webui-typeahead: terminal typeahead',
      ),
    );
  });

  it('wsid_areq1_the_header_shows_the_handle_the_server_sent_and_none_without_one', async () => {
    const base = defaultTaskDetailsFixture();
    renderPage({
      ...base,
      session: {
        ...base.session,
        handle: {
          scope: 'host',
          qualifier: 'nixos-ci-bare-001',
          name: 'webui-taskpage',
          display: 'nixos-ci-bare-001:webui-taskpage',
        },
      },
    });
    const header = await screen.findByTestId('task-details-header');
    const status = await screen.findByTestId('task-details-status-bar');
    await waitFor(() =>
      expect(within(status).getByTestId('task-details-handle').textContent).toBe(
        'nixos-ci-bare-001:webui-taskpage',
      ),
    );
    // The chip sits in the status bar, beside the agent label, not in the top bar.
    expect(
      within(screen.getByTestId('task-details-status-bar')).getByTestId('task-details-handle'),
    ).toBeTruthy();
    // SH-AREQ6 (operator, 2026-11-30): the left sidebar's row is titled by the
    // name part of the tree record's handle (the stand-in's), never truncated,
    // with the full handle and the old title in its tooltip.
    await waitFor(() => {
      const title = within(screen.getByTestId('task-details-task-list-panel'))
        .getByTestId(`sidebar-row-${base.session.id}`)
        .querySelector('[data-row-title]')!;
      expect(title.textContent).toBe('oauth2');
      expect(title.className).not.toContain('truncate');
      expect(title.getAttribute('title')).toContain('nixos-ci-bare-001:oauth2');
      expect(title.getAttribute('title')).toContain('Implement OAuth2 authentication');
      // The tooltip's host and old title are the title's accessible description
      // too, for keyboard, touch and screen-reader users.
      const describedBy = title.getAttribute('aria-describedby');
      expect(describedBy).toBeTruthy();
      const description = document.getElementById(describedBy!)!.textContent;
      expect(description).toContain('nixos-ci-bare-001:oauth2');
      expect(description).toContain('Implement OAuth2 authentication');
    });
    // The header's title is the full handle.
    expect(within(header).getByTestId('session-breadcrumbs').textContent).toContain(
      'nixos-ci-bare-001:webui-taskpage',
    );
  });

  it('wsid_areq1_a_session_without_a_handle_shows_no_chip_and_not_its_id', async () => {
    renderPage();
    const status = await screen.findByTestId('task-details-status-bar');
    await within(status).findByTestId('inbox-item-strip');
    expect(within(status).queryByTestId('task-details-handle')).toBeNull();
    // Without a handle the header keeps the prompt's title, never the id.
    const header = screen.getByTestId('task-details-header');
    expect(within(header).getByTestId('session-breadcrumbs').textContent).not.toContain(
      'nixos-ci-bare',
    );
  });

  it('wta_areq5_nothing_reaches_the_network_and_no_unprovided_call_is_made', async () => {
    const errors = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    renderPage();
    await screen.findByTestId('task-details');
    await waitFor(() =>
      expect(screen.getByTestId('task-details-activity-panel').textContent).toContain(
        'data validation module',
      ),
    );
    // Let the page's reads settle.
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(networkCalls).toEqual([]);
    // A call the fixture does not answer rejects with a message naming it.
    const unanswered = errors.mock.calls
      .flat()
      .map(String)
      .filter(text => text.includes('is not provided by this fixture'));
    expect(unanswered).toEqual([]);
    errors.mockRestore();
  });

  // Live Upgrades § Display: the session page shows the upgrade state the
  // session list shows, as a badge in its status bar.
  it('the_header_shows_a_running_sessions_upgrade_state', async () => {
    const fixture = defaultTaskDetailsFixture();
    renderPage({
      ...fixture,
      session: {
        ...fixture.session,
        status: 'running',
        agent: { ...fixture.session.agent, version: '2.1.312' },
        agent_upgrade_pending: true,
        reconnecting: true,
      },
    });
    await screen.findByTestId('task-details');

    const status = screen.getByTestId('task-details-status-bar');
    await waitFor(() =>
      expect(within(status).getByTestId('session-upgrade-state').textContent).toBe(
        'pending agent 2.1.312→?',
      ),
    );
    expect(within(status).getByTestId('session-reconnecting')).toBeTruthy();
  });

  // On a task's route, and on a session's own route (a session with no task,
  // such as one another machine's daemon registered), whose first read the
  // page reuses.
  it.each(['task', 'standalone session'])(
    'the_header_drops_reconnecting_once_the_recorder_is_back (%s route)',
    async route => {
      const base = defaultTaskDetailsFixture();
      const fixture: TaskDetailsFixture =
        route === 'task'
          ? base
          : {
              ...base,
              taskId: base.session.id,
              sessions: { ...base.sessions, total: 0, sessions: [] },
            };
      await dropsReconnectingOnceTheRecorderIsBack(fixture);
    },
    15_000,
  );

  async function dropsReconnectingOnceTheRecorderIsBack(fixture: TaskDetailsFixture) {
    fixture.session = { ...fixture.session, status: 'running', reconnecting: true };
    renderPage(fixture);
    await screen.findByTestId('task-details');
    const status = screen.getByTestId('task-details-status-bar');
    await waitFor(() => expect(within(status).getByTestId('session-reconnecting')).toBeTruthy());

    // The recorder reconnected: the next read of the session says so.
    fixture.session = { ...fixture.session, reconnecting: false };
    await waitFor(() => expect(within(status).queryByTestId('session-reconnecting')).toBeNull(), {
      timeout: 10_000,
    });
  }

  it('the_header_drops_the_upgrade_state_once_the_session_ends', async () => {
    const fixture = defaultTaskDetailsFixture();
    const marked = { ...fixture.session, status: 'running' as const, runner_behind: true };

    // Still running: the badge shows.
    renderPage({ ...fixture, session: marked });
    await screen.findByTestId('task-details');
    await waitFor(() =>
      expect(
        within(screen.getByTestId('task-details-status-bar')).getByTestId('session-upgrade-state')
          .textContent,
      ).toBe('runner behind'),
    );
    cleanup();

    // The same session, whose stream then reports its end.
    renderPage({
      ...fixture,
      session: marked,
      events: [
        ...fixture.events,
        {
          type: 'status',
          sessionId: fixture.session.id,
          status: 'completed',
          ts: new Date().toISOString(),
        } as SessionEvent,
      ],
    });
    await screen.findByTestId('task-details');
    await waitFor(() =>
      expect(
        within(screen.getByTestId('task-details-status-bar')).queryByTestId(
          'session-upgrade-state',
        ),
      ).toBeNull(),
    );
  });

  it('the_header_shows_no_upgrade_state_for_an_unmarked_session', async () => {
    renderPage();
    await screen.findByTestId('task-details');
    expect(screen.queryByTestId('session-upgrade-state')).toBeNull();
    expect(screen.queryByTestId('session-reconnecting')).toBeNull();
  });

  it(
    'the_files_view_load_full_file_shows_the_files_text_from_the_stand_in',
    { timeout: 20_000 },
    async () => {
      // jsdom's Blob has no text(); a browser's does (the page reads the file with it).
      const polyfilled = typeof Blob.prototype.text !== 'function';
      if (polyfilled) {
        Object.defineProperty(Blob.prototype, 'text', {
          configurable: true,
          value(this: Blob) {
            return new Promise<string>((resolve, reject) => {
              const reader = new FileReader();
              reader.onload = () => resolve(String(reader.result));
              reader.onerror = () => reject(reader.error);
              reader.readAsText(this);
            });
          },
        });
      }
      onTestFinished(() => {
        if (polyfilled) delete (Blob.prototype as { text?: unknown }).text;
      });
      renderPage(withFileEdits());
      // The session's diff is the right sidebar's Code category (RS-AREQ9).
      fireEvent.click(await screen.findByTestId('changes-tab-code', {}, { timeout: 15_000 }));
      const button = await screen.findByTestId(
        'load-full-file-src-config-ts',
        {},
        { timeout: 15_000 },
      );
      fireEvent.click(button);
      const text = await screen.findByTestId('file-preview-text', {}, { timeout: 15_000 });
      // The head's text, rebuilt from the diff: the added lines, not the removed one.
      expect(text.textContent).toContain('export interface AuthConfig {');
      expect(text.textContent).toContain('storePath: string;');
      const preview = screen.getByTestId('file-preview-src-config-ts');
      expect(within(preview).getByTestId('file-preview-kind').textContent).toBe('text');
      expect(within(preview).getByTestId('file-preview-content-type').textContent).toBe(
        'text/typescript',
      );
    },
  );

  it('the_files_view_load_full_file_of_a_binary_file_shows_the_binary_preview', async () => {
    renderPage(withFileEdits());
    fireEvent.click(await screen.findByTestId('changes-tab-code', {}, { timeout: 15_000 }));
    const button = await screen.findByTestId(
      'load-full-file-docs-oauth2-flow-png',
      {},
      { timeout: 15_000 },
    );
    fireEvent.click(button);
    const binary = await screen.findByTestId('file-preview-binary', {}, { timeout: 15_000 });
    expect(binary.textContent).toContain('snap-head');
    const preview = screen.getByTestId('file-preview-docs-oauth2-flow-png');
    expect(within(preview).getByTestId('file-preview-content-type').textContent).toBe('image/png');
    expect(within(preview).queryByTestId('file-preview-text')).toBeNull();
  });
});
