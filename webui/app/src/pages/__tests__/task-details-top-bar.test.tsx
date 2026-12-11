/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task details page's top bar, view switch and status bar after the
 * redesign of 2026-11-18 (operator: "the header has gone overcrowded"), over
 * the fake services, as the Storybook page story renders it:
 *  - the breadcrumb has its workspace crumb, then the milestone ring that opens
 *    the progress viewer, the priority light and the title (operator,
 *    2026-11-19), the live agents, a divider and the share / IDE icons; the
 *    branch is in the status bar (the copy-branch button is gone);
 *  - the session's activity strip is the bar's top edge, above the row;
 *  - the informational chips are in the status bar, the health chips only when
 *    they have something to count;
 *  - the Terminal view downloads the terminal's text, built in the browser.
 */

import { richFeedbackRequests } from '../../stories/fixtures/feedback';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { Suspense, createSignal } from 'solid-js';
import type { SessionEvent } from '@agent-harbor/rest-client';
import { modelDisplayName } from '@agent-harbor/webui-shared/lib/model-display-name';
import { API_EQUIVALENT_TOOLTIP } from '@agent-harbor/webui-shared/viewmodel/status-chips-vm';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { StorybookProviders } from '../../stories/MockProviders';
import {
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
  type TaskDetailsFixture,
} from '../../stand-ins/task-details';
import {
  createTaskDetailsPageVM,
  terminalTranscriptText,
  type TaskDetailsPageVM,
} from '../task-details/task-details-page-vm';
import { TaskDetailsPageView } from '../task-details/TaskDetailsPageView';
import type { TaskDetailsServices } from '../task-details/services';
import { recordedTaskDetailsFixture } from '../../stand-ins/recorded-task-details';
import { CODEX_ALL_EVENTS } from '../../stories/fixtures/recorded';

beforeEach(() => {
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL) => {
      throw new Error(`the page reached the network: ${String(input)}`);
    }),
  );
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function renderPage(
  fixture: TaskDetailsFixture = defaultTaskDetailsFixture(),
  tweak: (services: TaskDetailsServices) => void = () => undefined,
) {
  const navigated: string[] = [];
  const services = createMockTaskDetailsServices(fixture, navigated);
  tweak(services);
  const history = createMemoryHistory();
  history.set({ value: `/tasks/${fixture.taskId}` });
  let vm: TaskDetailsPageVM | undefined;
  render(() => (
    <StorybookProviders>
      <MemoryRouter history={history}>
        <Route
          path="/tasks/:id"
          component={() => {
            vm = createTaskDetailsPageVM(services);
            return (
              <Suspense fallback={<p data-testid="loading">loading</p>}>
                <TaskDetailsPageView vm={vm} />
              </Suspense>
            );
          }}
        />
      </MemoryRouter>
    </StorybookProviders>
  ));
  return { navigated, history, vm: () => vm! };
}

// The page renders a recorded run (WTA-AREQ13), heavier in jsdom than the
// hand-written events it replaced.
vi.setConfig({ testTimeout: 30_000 });

describe('the task details top bar', () => {
  it('leads the crumbs with the workspace switcher, then the title, the milestone ring and the priority', async () => {
    renderPage();
    const header = await screen.findByTestId('task-details-header');
    const crumbs = within(header).getByTestId('task-details-header-crumbs');

    // The workspace switcher is the first crumb; it lists the services' workspaces and switches.
    const switcher = within(crumbs).getByTestId('workspace-switcher');
    expect(
      switcher.compareDocumentPosition(within(crumbs).getByTestId('session-breadcrumbs')) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    const trigger = within(switcher).getByTestId('workspace-switcher-trigger');
    expect(trigger.textContent).toContain('agent-harbor');
    fireEvent.click(trigger);
    // A dialog holding a list of workspace rows (each a button beside its index counters).
    const list = within(switcher).getByRole('dialog', { name: 'Select workspace' });
    const rows = within(list).getByRole('list', { name: 'Workspaces' });
    expect(within(rows).getAllByRole('listitem')).toHaveLength(3);
    fireEvent.click(within(list).getByText('Open Source'));
    expect(trigger.textContent).toContain('Open Source');
    // The services' template picker offers Create Workspace.
    fireEvent.click(trigger);
    expect(within(switcher).getByText('Create Workspace', { exact: false })).toBeTruthy();
    fireEvent.click(trigger);

    // No copy-branch button in the crumbs, and no branch in the status bar
    // (the operator, 2026-11-19): the branch is the pie popup's.
    expect(within(header).queryByTestId('copy-branch-button')).toBeNull();
    expect(screen.getByTestId('task-details-status-bar').textContent).not.toContain(
      'feature/oauth2',
    );

    // The pie in front of the task name (no progress bar) opens the milestones and sessions.
    const progress = await within(header).findByTestId('breadcrumb-progress');
    // The ring counts deliverables (9 of 17 checked), its tooltip and name
    // give both ratios (the operator, 2026-11-24; TOP-12).
    expect(progress.getAttribute('aria-label')).toBe(
      '9 of 17 deliverables · 2 of 5 milestones. Open the milestones and sessions',
    );
    expect(progress.getAttribute('title')).toMatch(
      /^9 of 17 deliverables · 2 of 5 milestones · now M2: Refresh tokens with rotation/,
    );
    expect(
      Number(within(progress).getByTestId('breadcrumb-progress-dot').getAttribute('data-fraction')),
    ).toBeCloseTo(9 / 17);
    expect(progress.textContent).not.toContain('2/5');
    const crumbName = within(header)
      .getByTestId('session-breadcrumbs')
      .querySelector('[data-testid^="breadcrumb-dropdown-"]')!;
    // Title › ring › priority (operator, 2026-11-24; TOP-63).
    const light = within(header).getByTestId('priority-light');
    expect(
      crumbName.compareDocumentPosition(progress) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(progress.compareDocumentPosition(light) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    // The title's ▾ lists the task's sessions.
    expect(crumbName.getAttribute('title')).toBe('Sessions of this task');
    expect(crumbName.getAttribute('aria-label')).toMatch(/: sessions of this task$/);
    expect(screen.queryByTestId('task-progress-viewer')).toBeNull();
    fireEvent.click(progress);
    const viewer = await screen.findByTestId('task-progress-viewer');
    expect(viewer.textContent).toContain('Refresh tokens with rotation');
  });

  it("shows the workspace's counts in its crumb, and the title before the ring and the priority (TOP-60, TOP-63)", async () => {
    renderPage();
    const header = await screen.findByTestId('task-details-header');
    const crumbs = within(header).getByTestId('task-details-header-crumbs');
    const switcher = within(crumbs).getByTestId('workspace-switcher');
    // The current workspace's live issues and outstanding AREQs, links to the browse pages.
    const counters = within(switcher).getByTestId('workspace-crumb-counters');
    const issues = await within(counters).findByRole('link', { name: /live issues$/ });
    expect(issues.getAttribute('href')).toBe('/workspaces/ws-agent-harbor/issues');
    expect(
      within(counters)
        .getByRole('link', { name: /outstanding AREQs$/ })
        .getAttribute('href'),
    ).toBe('/workspaces/ws-agent-harbor/areqs');
    expect(screen.queryByTestId('workspace-switcher-popup')).toBeNull();
    // Title › ring › priority, all after the workspace crumb.
    const title = within(crumbs).getByTestId('session-breadcrumbs');
    const progress = await within(header).findByTestId('breadcrumb-progress');
    const light = within(header).getByTestId('priority-light');
    const after = (a: Node, b: Node) =>
      Boolean(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING);
    expect(after(switcher, title)).toBe(true);
    expect(after(title, progress)).toBe(true);
    expect(after(progress, light)).toBe(true);
    // The live agents and the icons still follow.
    expect(after(light, within(header).getByTestId('breadcrumb-actions-divider'))).toBe(true);
  });

  it("opens the pie's popup under the pie, with the branch and a copy button, not the title", async () => {
    let copied: string[] = [];
    renderPage(defaultTaskDetailsFixture(), services => {
      copied = (services.clipboard as unknown as { copied: string[] }).copied;
    });
    const header = await screen.findByTestId('task-details-header');
    const progress = await within(header).findByTestId('breadcrumb-progress');
    fireEvent.click(progress);
    const viewer = await screen.findByTestId('task-progress-viewer');
    // The shared anchored popup: portalled, fixed under the pie by the
    // popup-position helper, no full-screen backdrop.
    expect(viewer.hasAttribute('data-anchored')).toBe(true);
    expect(viewer.className.split(/\s+/)).toContain('fixed');
    expect(viewer.className).not.toContain('inset-0');
    expect(viewer.style.top).not.toBe('');
    expect(viewer.style.left).not.toBe('');
    expect(viewer.parentElement).not.toBe(progress.parentElement);
    expect(header.contains(viewer)).toBe(false);
    expect(progress.getAttribute('aria-expanded')).toBe('true');
    // The top row: the switch and the branch, not the task's title.
    expect(within(viewer).getByTestId('task-progress-branch-name').textContent).toBe(
      'feature/oauth2',
    );
    expect(viewer.textContent).not.toContain('Implement OAuth2');
    // Its overall progress is the ring's, with both ratios.
    expect(within(viewer).getByTestId('progress-percent').textContent).toBe('53%');
    expect(within(viewer).getByTestId('progress-ratios').textContent).toBe(
      '9 of 17 deliverables · 2 of 5 milestones',
    );
    const copy = within(viewer).getByTestId('task-progress-branch-copy');
    fireEvent.click(copy);
    await waitFor(() => expect(copy.getAttribute('data-state')).toBe('copied'));
    expect(copied).toEqual(['feature/oauth2']);
    // Escape closes it; so does a click outside.
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByTestId('task-progress-viewer')).toBeNull();
    fireEvent.click(progress);
    await screen.findByTestId('task-progress-viewer');
    fireEvent.pointerDown(document.body);
    expect(screen.queryByTestId('task-progress-viewer')).toBeNull();
  });

  it('drops the search hits under the box, sessions and the workspace documents, no modal', async () => {
    renderPage();
    const header = await screen.findByTestId('task-details-header');
    const input = within(header).getByTestId('session-search-input') as HTMLInputElement;
    expect(input.placeholder).toMatch(/Type \? for help$/);
    input.focus();
    // "auth" is in a session title of the stand-in session index (OAuth2) and
    // in the fixture's files of the stand-in semantic index.
    fireEvent.input(input, { target: { value: 'auth' } });
    const list = await within(header).findByTestId('session-search-results', undefined, {
      timeout: 3000,
    });
    // The box waits for typing to pause (200 ms), then each source answers
    // (the stand-in hub after 120 ms) on a page that is heavy in jsdom: give
    // the hits the same 3 s as the list.
    await waitFor(
      () => expect(within(list).getAllByTestId('search-hit').length).toBeGreaterThan(0),
      { timeout: 3000 },
    );
    expect(
      within(list)
        .getAllByTestId('search-hit')
        .some(hit => hit.dataset['kind'] === 'session'),
    ).toBe(true);
    // The workspace's documents, which this box served before HSS4, are still found.
    await waitFor(() => {
      const documents = list.querySelector('[data-source="documents"]');
      expect(documents).not.toBeNull();
      expect(within(documents as HTMLElement).getAllByTestId('search-hit').length).toBeGreaterThan(
        0,
      );
    });
    expect(screen.queryByTestId('semantic-search-panel')).toBeNull();
  });

  it("says when the clipboard refuses the pie popup's copy", async () => {
    renderPage({ ...defaultTaskDetailsFixture(), clipboardRefuses: true });
    const header = await screen.findByTestId('task-details-header');
    fireEvent.click(await within(header).findByTestId('breadcrumb-progress'));
    const copy = await screen.findByTestId('task-progress-branch-copy');
    fireEvent.click(copy);
    await waitFor(() => expect(copy.textContent).toBe('Copy failed'));
  });

  it('puts the live agents right of the title, before the divider and the icons', async () => {
    const base = defaultTaskDetailsFixture();
    const session = (id: string, role: string) => ({
      id,
      role,
      status: 'running',
      started_at: '2026-01-26T10:22:00Z',
      prompt: base.session.prompt,
    });
    renderPage({
      ...base,
      sessions: {
        task_id: base.taskId,
        total: 3,
        sessions: [
          session('mgr-1', 'manager'),
          session(base.session.id, 'implementation'),
          session('rev-sec', 'reviewer'),
        ],
      } as TaskDetailsFixture['sessions'],
    });
    const header = await screen.findByTestId('task-details-header');
    const pill = await within(header).findByTestId('active-agents-row');
    expect(within(header).getByTestId('session-breadcrumbs').contains(pill)).toBe(false);
    const title = within(header)
      .getByTestId('session-breadcrumbs')
      .querySelector('[data-testid^="breadcrumb-dropdown-"]')!;
    expect(title.compareDocumentPosition(pill) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    const divider = within(header).getByTestId('breadcrumb-actions-divider');
    expect(pill.compareDocumentPosition(divider) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(
      divider.compareDocumentPosition(within(header).getByTestId('breadcrumb-actions')) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it('ends the crumbs with share and IDE; the priority follows the title and the ring; the search stays on the right', async () => {
    renderPage();
    const header = await screen.findByTestId('task-details-header');
    const controls = within(header).getByTestId('task-details-header-controls');
    expect(within(controls).getByTestId('session-search')).toBeTruthy();
    expect(within(controls).queryByTestId('share-button')).toBeNull();
    expect(within(controls).queryByTestId('open-ide-button')).toBeNull();
    expect(within(controls).queryByTestId('priority-light')).toBeNull();
    const actions = await within(header).findByTestId('breadcrumb-actions');
    // Outside the crumbs' nav, which clips sideways: their menus are never cut off.
    expect(within(header).getByTestId('session-breadcrumbs').contains(actions)).toBe(false);
    await waitFor(() => expect(within(actions).getByTestId('share-button')).toBeTruthy());
    const ide = within(actions).getByTestId('open-ide-button');
    expect(ide.getAttribute('aria-label')).toMatch(/^Open in IDE/);
    expect(within(actions).queryByTestId('priority-light')).toBeNull();
    const light = within(header).getByTestId('priority-light');
    const share = within(actions).getByTestId('share-button');
    // In order: priority, share, IDE; all 24 px.
    const order = [light, share, ide];
    for (let i = 0; i < order.length - 1; i++) {
      expect(
        order[i]!.compareDocumentPosition(order[i + 1]!) & Node.DOCUMENT_POSITION_FOLLOWING,
      ).toBeTruthy();
    }
    for (const control of order) expect(control.className).toContain('h-6');
    // The priority trigger is styled as the other crumb icons (the bar's icon
    // button): same box, hover, ring and pressed fill.
    for (const cls of ['rounded-md', 'text-secondary', 'hover:bg-surface-hover', 'focus-ring']) {
      expect(light.className.split(/\s+/)).toContain(cls);
    }
    // The editor stays reachable from the IDE icon's own caret.
    fireEvent.click(within(actions).getByTestId('open-ide-editor-toggle'));
    expect(within(actions).getByTestId('open-ide-editor-menu')).toBeTruthy();
    // The fixture's timeline draws the strip, with a marker per event.
    const strip = await within(header).findByTestId('task-details-activity-strip');
    await waitFor(() => expect(within(strip).getByTestId('activity-strip')).toBeTruthy());
    // Flush with the top of the page: the bar's first child, above the row.
    const edge = within(header).getByTestId('task-details-header-edge');
    expect(edge.getAttribute('data-placement')).toBe('top');
    expect(header.firstElementChild).toBe(edge);
    expect(
      edge.compareDocumentPosition(within(header).getByTestId('task-details-header-main')) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it("offers Sign out in the menu only while signed in to a hub, as the app's Navbar", async () => {
    const [signedIn, setSignedIn] = createSignal(false);
    const { vm } = renderPage(undefined, services => {
      services.platform = { ...services.platform, signedInToHub: signedIn };
    });
    await screen.findByTestId('task-details-header');
    const names = () =>
      vm()
        .menuSections()
        .flatMap(section => section.items.map(i => i.name));
    expect(names()).not.toContain('Sign out');
    setSignedIn(true);
    expect(names()).toContain('Sign out');
  });

  it('without a plan or a branch, the breadcrumb has no progress and the status bar no branch', async () => {
    const base = defaultTaskDetailsFixture();
    const { milestones: _plan, ...withoutPlan } = base;
    renderPage({ ...withoutPlan, session: { ...base.session, vcs: {} } });
    const header = await screen.findByTestId('task-details-header');
    await within(header).findByTestId('session-breadcrumbs');
    expect(within(header).queryByTestId('breadcrumb-progress')).toBeNull();
    expect(screen.queryByTestId('task-details-branch-name')).toBeNull();
  });
});

describe('the activity feed (activity-feed-gui.md)', () => {
  it("marks the agent's turns with its model by name, the full id in the tooltip", async () => {
    const fixture = defaultTaskDetailsFixture();
    renderPage({ ...fixture, centerView: 'activity' });
    // The sender is the recorded session's model, by its name ("GPT 5.1 Codex").
    const sessionModel = fixture.session.agent.settings?.['model'] as string;
    const sender = modelDisplayName(sessionModel);
    expect(sender).not.toBe('');
    const feed = await screen.findByTestId('activity-timeline-scroll-container');
    await waitFor(() => expect(feed.querySelectorAll('[data-feed-row]').length).toBeGreaterThan(3));
    const marks = [
      ...feed.querySelectorAll<HTMLElement>(
        '[data-author="agent"] [data-testid="activity-model-mark"]',
      ),
    ];
    expect(marks.map(mark => mark.getAttribute('aria-label'))).toContain(sender);
    const mark = marks.find(m => m.getAttribute('aria-label') === sender)!;
    expect(mark.getAttribute('title')).toContain(sessionModel);
  });

  it("shows a pipeline's per-stage colours and the bytes on each pipe from the stand-in's stages", async () => {
    // The recorded runs carry no per-stage byte counts (the command tracer is
    // off in a bare recording): the pipeline is this test's own event.
    const base = defaultTaskDetailsFixture();
    renderPage({
      ...base,
      centerView: 'activity',
      events: [
        {
          type: 'tool_execution',
          sessionId: base.session.id,
          tool_name: 'bash',
          tool_args: { command: "cat src/auth/oauth2.ts | grep -n 'async' | head -5" },
          tool_output: '4:export async function authenticate(config: AuthConfig) {',
          exit_code: 0,
          pipeline_stages: [
            { command: 'cat', exit_code: 0, output_bytes: 1240, skipped: false },
            { command: 'grep', exit_code: 0, output_bytes: 186, skipped: false },
            { command: 'head', exit_code: 0, output_bytes: 186, skipped: false },
          ],
          ts: '2026-01-26T10:24:10Z',
        } as SessionEvent,
      ],
    });
    const feed = await screen.findByTestId('activity-timeline-scroll-container');
    const pipeline = await waitFor(() => {
      const found = within(feed)
        .getAllByTestId('command-display')
        .find(display => display.textContent?.includes('grep'));
      expect(found).toBeTruthy();
      return found!;
    });
    // The byte counters on the pipes (inlay hints): 1,240 bytes out of cat,
    // 186 out of grep; the tooltip leads with the exact count.
    const pipeTitle = (i: number) =>
      pipeline.querySelector(`[data-pipe-bytes="${i}"]`)?.getAttribute('title') ?? '';
    expect(pipeTitle(0)).toMatch(/^1,240 bytes\b/);
    expect(pipeTitle(1)).toMatch(/^186 bytes\b/);
  });
});

describe("the instructions card's bottom row (operator, 2026-11-19)", () => {
  it('leads with the view switch, centres the usage group, ends with the composer buttons and Go', async () => {
    renderPage();
    const row = await screen.findByTestId('instructions-bottom-row');
    const tabs = within(row).getByTestId('center-view-tabs');
    await waitFor(() =>
      expect(
        within(tabs)
          .getAllByRole('tab')
          .map(tab => tab.textContent?.trim()),
      ).toEqual(['GUI', 'TUI', 'LLM']),
    );
    const center = within(row).getByTestId('instructions-center');
    // The TUI session viewer's order: model · spend · context · halts
    // prevented · changes recorded.
    const order = [
      tabs,
      within(center).getByTestId('usage-model'),
      await within(center).findByTestId('status-chip-cost'),
      await within(center).findByTestId('status-chip-rate'),
      await within(center).findByTestId('status-chip-context'),
      await within(center).findByTestId('usage-halts'),
      await within(center).findByTestId('usage-changes'),
      within(row).getByTestId('composer-attach'),
      within(row).getByTestId('composer-record'),
      within(row).getByTestId('submit-button'),
    ];
    for (let i = 0; i < order.length - 1; i++) {
      expect(
        order[i]!.compareDocumentPosition(order[i + 1]!) & Node.DOCUMENT_POSITION_FOLLOWING,
        `element ${i} precedes element ${i + 1}`,
      ).toBeTruthy();
    }
    // One rounded chip: model | spend | rate | context pie. The spend and its
    // rate apart, in the TUI's formats.
    const group = within(center).getByTestId('usage-chip-group');
    expect(group.className).toContain('rounded-full');
    expect(within(group).getByTestId('status-chip-cost').textContent).toMatch(/^~?\$[\d,]+\.\d\d$/);
    expect(within(group).getByTestId('status-chip-rate').textContent).toMatch(
      /^~?\$[\d,]+\.\d\d\/h$/,
    );
    // The context is a pie; its figure is the tooltip.
    const context = within(group).getByTestId('status-chip-context');
    expect(within(context).getByTestId('context-pie')).toBeTruthy();
    expect(context.getAttribute('title')).toMatch(/% ctx$/);
    expect(context.textContent).toBe('');
    // Squeezed, the changes recorded go first (below 960 px of card), then
    // the halts (740 px), the spending rate (600 px) and the whole group
    // (440 px, CARD-10: shown at 1280 with both sidebars, the model name
    // truncating): container queries, each where the group's next item no
    // longer fits beside the view switch and the composer's buttons.
    expect(center.className).toContain('hidden');
    expect(center.className).toContain('@min-[440px]:flex');
    expect(within(group).getByTestId('status-chip-rate').className.split(/\s+/)).toEqual(
      expect.arrayContaining(['hidden', '@min-[600px]:inline-flex']),
    );
    expect(row.className).toContain('flex-nowrap');
    const halts = await within(row).findByTestId('usage-halts');
    expect(halts.className.split(/\s+/)).toEqual(
      expect.arrayContaining(['hidden', '@min-[740px]:flex']),
    );
    const changes = await within(row).findByTestId('usage-changes');
    expect(changes.className.split(/\s+/)).toEqual(
      expect.arrayContaining(['hidden', '@min-[960px]:flex']),
    );
    // No symbol before either count (the operator, 2026-11-19), as the TUI.
    expect(halts.textContent!.trim()).toBe('2 halts prevented');
    expect(changes.textContent!.trim()).toBe('3 changes recorded · 144 MB');
    // The halts and the changes are the group's, not the status bar's.
    const status = screen.getByTestId('task-details-status-bar');
    expect(status.querySelector('[data-testid^="status-chip-"]')).toBeNull();
    expect(status.querySelector('[data-testid^="task-health-chip-"]')).toBeNull();
    expect(status.textContent).not.toContain('halts');
    expect(status.textContent).not.toContain('recorded');
  });

  it('shows the changes recorded as the TUI does: at 0 while the session takes snapshots, never when it takes none', async () => {
    renderPage(defaultTaskDetailsFixture({ recordedChanges: { snapshots: [] } }));
    const row = await screen.findByTestId('instructions-bottom-row');
    const changes = await within(row).findByTestId('usage-changes');
    expect(changes.textContent).toContain('0 snapshots recorded');
    cleanup();
    renderPage(
      defaultTaskDetailsFixture({ recordedChanges: { snapshots: [], snapshotsDisabled: true } }),
    );
    const off = await screen.findByTestId('instructions-bottom-row');
    await within(off).findByTestId('usage-halts');
    expect(within(off).queryByTestId('usage-changes')).toBeNull();
  });

  it("keeps the composer buttons' box in every view; Watch only takes it in the TUI view", async () => {
    // The pixel check (the group's box equal in the three views at 1280 px)
    // runs in a browser; here: the box is never removed, only hidden.
    for (const centerView of ['activity', 'terminal', 'raw-llm'] as const) {
      renderPage({ ...defaultTaskDetailsFixture(), centerView });
      const row = await screen.findByTestId('instructions-bottom-row');
      const slot = within(row).getByTestId('instructions-composer-slot');
      const buttons = within(slot).getByTestId('instructions-composer-buttons');
      // Attach, voice, launch options and Go: in the layout in every view.
      for (const id of ['composer-attach', 'composer-record', 'options-button', 'submit-button']) {
        expect(within(buttons).getByTestId(id), `${centerView}: ${id}`).toBeTruthy();
      }
      const hidden = centerView !== 'activity';
      expect(buttons.className.split(/\s+/).includes('invisible'), centerView).toBe(hidden);
      expect(buttons.getAttribute('aria-hidden'), centerView).toBe(hidden ? 'true' : null);
      const watch = within(row).queryByTestId('terminal-watch-only-toggle');
      if (centerView === 'terminal') {
        expect(watch).toBeTruthy();
        expect(within(slot).getByTestId('instructions-collapsed-controls').contains(watch)).toBe(
          true,
        );
        // Not beside the view switch any more.
        expect(within(row).getByTestId('center-view-switch').contains(watch)).toBe(false);
      } else {
        expect(watch).toBeNull();
      }
      cleanup();
    }
  });

  it('opens the spend popup from the spend, with the spend per model from the usage stream', async () => {
    const base = defaultTaskDetailsFixture();
    renderPage({ ...base, models: { multiModelSpend: true } });
    const card = await screen.findByTestId('instructions-card');
    await waitFor(() =>
      expect(within(card).getByTestId('status-chip-cost').textContent).not.toBe('$ —'),
    );
    fireEvent.click(within(card).getByTestId('status-chip-cost'));
    const popup = await screen.findByTestId('cost-popup');
    // One row per model of the recorded session's usage summary (the
    // status row's stream, session-models.ts spendByModelFromSummary), each
    // with its API-equivalent total.
    const rows = await within(popup).findAllByTestId('spend-by-model-row');
    expect(rows.map(row => row.textContent)).toEqual([
      expect.stringContaining('Haiku 4.5'),
      expect.stringContaining('Opus 5.5'),
      expect.stringContaining('Sonnet 5.5'),
    ]);
    for (const row of rows) expect(row.textContent).toMatch(/\$\d+\.\d{2}$/);
    // The per-model dollars are API-rate equivalents, labelled so with the cost
    // popup's wording and tooltip (WUI-AREQ1).
    const heading = within(within(popup).getByTestId('spend-by-model')).getByRole('heading');
    expect(heading.textContent).toBe('By model, with the sub-agents (API-equivalent)');
    expect(heading.getAttribute('title')).toBe(API_EQUIVALENT_TOOLTIP);
    // The session's cost above it: the subscription-equivalent figure first, the
    // API-rate equivalent labelled under it, and the savings labelled as savings.
    expect(within(popup).getByTestId('cost-popup-figure-real').textContent).toMatch(
      /^Real cost~\$0\.41/,
    );
    expect(within(popup).getByTestId('cost-popup-figure-api-equivalent').textContent).toMatch(
      /^API-equivalent cost\$/,
    );
    expect(within(popup).getByTestId('cost-popup-savings').textContent).toBe(
      'Saved vs API rates~$0.20',
    );
    // The summary does not split a model's cost between the main session and
    // the sub-agents, so no per-agent parts are made up.
    expect(popup.textContent).not.toContain('↳');
    // One per-model table: the summary's own "By model" section is not drawn too.
    expect(within(popup).getAllByText(/^By model/)).toHaveLength(1);
    // The choice of agents left the spend popup for the model dialog.
    expect(within(popup).queryByTestId('composer-agents')).toBeNull();
  });

  it('shows the model as plain text when the server does not list the models', async () => {
    renderPage({ ...defaultTaskDetailsFixture(), models: { unavailable: true } });
    const model = await screen.findByTestId('usage-model');
    expect(model.tagName).toBe('SPAN');
    expect(model.getAttribute('aria-haspopup')).toBeNull();
    fireEvent.click(model);
    expect(screen.queryByTestId('model-switch-dialog')).toBeNull();
  });

  it("switches the model from the model's dialog; another agent asks to stop and resume first", async () => {
    const holder: { switches?: string[] } = {};
    renderPage(defaultTaskDetailsFixture(), services => {
      holder.switches = (services.models as unknown as { switches: string[] }).switches;
    });
    // The recorded session's agent and model: Codex, gpt-5.1-codex.
    const model = await screen.findByTestId('usage-model');
    await waitFor(() => expect(model.textContent).toBe('GPT 5.1 Codex'));
    expect(model.getAttribute('title')).toContain('gpt-5.1-codex');
    fireEvent.click(model);
    const dialog = await screen.findByTestId('model-switch-dialog');
    // The session's agent software first, its models listed by name, the id beside.
    expect(
      within(dialog).getByTestId('model-switch-agent-codex').getAttribute('aria-checked'),
    ).toBe('true');
    expect(
      within(dialog)
        .getAllByTestId('model-switch-model-id')
        .map(id => id.textContent),
    ).toContain('gpt-5.1-codex');
    fireEvent.click(within(dialog).getByTestId('model-switch-model-gpt-5.2'));
    expect(within(dialog).getByTestId('model-switch-apply').textContent).toBe('Switch model');
    fireEvent.click(within(dialog).getByTestId('model-switch-apply'));
    await waitFor(() => expect(screen.queryByTestId('model-switch-dialog')).toBeNull(), {
      timeout: 3000,
    });
    expect(holder.switches).toEqual(['model:gpt-5.2']);
    await waitFor(() => expect(screen.getByTestId('usage-model').textContent).toBe('GPT 5.2'));

    // Another agent software: a confirmation, then the stop-and-resume.
    fireEvent.click(screen.getByTestId('usage-model'));
    const again = await screen.findByTestId('model-switch-dialog');
    fireEvent.click(within(again).getByTestId('model-switch-agent-claude-code'));
    expect(within(again).getByTestId('model-switch-agent-note')).toBeTruthy();
    fireEvent.click(within(again).getByTestId('model-switch-apply'));
    const confirm = await within(again).findByTestId('model-switch-confirm');
    expect(confirm.textContent).toContain('stopped');
    expect(confirm.textContent).toContain('resumed under Claude Code');
    expect(confirm.textContent).toContain('(Opus 4.7)');
    expect(confirm.textContent).toContain('fidelity');
    expect(holder.switches).toHaveLength(1);
    fireEvent.click(within(again).getByTestId('model-switch-apply'));
    await waitFor(() => expect(screen.queryByTestId('model-switch-dialog')).toBeNull(), {
      timeout: 3000,
    });
    expect(holder.switches).toEqual(['model:gpt-5.2', 'agent:claude-code/claude-opus-4-7']);
  });

  it('keeps the model dialog open and says why when the switch fails', async () => {
    renderPage({ ...defaultTaskDetailsFixture(), models: { switchFails: 'the agent refused' } });
    const model = await screen.findByTestId('usage-model');
    await waitFor(() => expect(model.textContent).toBe('GPT 5.1 Codex'));
    fireEvent.click(model);
    const dialog = await screen.findByTestId('model-switch-dialog');
    fireEvent.click(within(dialog).getByTestId('model-switch-model-gpt-5.2-codex'));
    fireEvent.click(within(dialog).getByTestId('model-switch-apply'));
    const alert = await within(dialog).findByTestId('model-switch-error', undefined, {
      timeout: 3000,
    });
    expect(alert.textContent).toContain('the agent refused');
    expect(screen.getByTestId('usage-model').textContent).toBe('GPT 5.1 Codex');
  });

  it('attaches picked files and recorded voice clips as chips, and sends them with the message', async () => {
    const { vm } = renderPage();
    const row = await screen.findByTestId('instructions-bottom-row');
    const input = screen.getByTestId('composer-file-input') as HTMLInputElement;
    const file = new File(['hello'], 'notes.txt', { type: 'text/plain' });
    fireEvent.change(input, { target: { files: [file] } });
    await waitFor(() => expect(screen.getAllByTestId('composer-attachment')).toHaveLength(1));
    expect(screen.getByTestId('composer-attachment').textContent).toContain('notes.txt');
    // Record, then stop: the clip is attached.
    fireEvent.click(within(row).getByTestId('composer-record'));
    await waitFor(() =>
      expect(within(row).getByTestId('composer-record').getAttribute('aria-pressed')).toBe('true'),
    );
    fireEvent.click(within(row).getByTestId('composer-record'));
    await waitFor(() => expect(screen.getAllByTestId('composer-attachment')).toHaveLength(2));
    const voice = screen
      .getAllByTestId('composer-attachment')
      .find(chip => chip.getAttribute('data-kind') === 'voice')!;
    expect(voice.textContent).toContain('voice-1.wav');
    // A chip can be removed.
    fireEvent.click(within(voice).getByTestId('composer-attachment-remove'));
    expect(screen.getAllByTestId('composer-attachment')).toHaveLength(1);
    expect(
      vm()
        .composer.attachments()
        .map(a => a.name),
    ).toEqual(['notes.txt']);
  });

  it('collapses to its bottom row in the Terminal view', async () => {
    renderPage({ ...defaultTaskDetailsFixture(), centerView: 'terminal' });
    const host = await screen.findByTestId('instructions-card-host');
    await waitFor(() => expect(host.hasAttribute('data-collapsed')).toBe(true));
    expect(within(host).queryByTestId('instructions-input')).toBeNull();
    // The composer's buttons keep their box, hidden (the group keeps its x).
    expect(within(host).getByTestId('instructions-composer-buttons').className).toContain(
      'invisible',
    );
    expect(within(host).getByTestId('center-view-tabs')).toBeTruthy();
    fireEvent.click(within(host).getByTestId('center-view-tab-activity'));
    await waitFor(() => expect(within(host).getByTestId('instructions-input')).toBeTruthy());
  });

  it('puts the downloads in the Share popup', async () => {
    renderPage();
    const header = await screen.findByTestId('task-details-header');
    fireEvent.click(await within(header).findByTestId('share-button'));
    const downloads = within(header).getByTestId('share-downloads');
    expect(within(downloads).getByTestId('export-markdown-button')).toBeTruthy();
    expect(within(downloads).getByTestId('export-html-button')).toBeTruthy();
  });
});

describe("the task page's feedback requests (operator, 2026-11-19)", () => {
  it('lists the open requests as rows at the top of the centre; a click grows the row into its form over the feed, an answer removes the row', async () => {
    renderPage();
    const rows = await screen.findByTestId('feedback-requests');
    const center = screen.getByTestId('task-details-activity-panel');
    // The very top of the centre column, before the feed.
    const feed = await screen.findByTestId('center-view-activity-host');
    expect(center.contains(rows)).toBe(true);
    expect(rows.compareDocumentPosition(feed) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    const question = within(rows).getByTestId('feedback-request-fb-rotation-window');
    expect(within(rows).getByTestId('feedback-request-fb-token-store')).toBeTruthy();
    expect(question.textContent).toContain('How long may a rotated refresh token');
    expect(question.getAttribute('aria-expanded')).toBe('false');
    fireEvent.click(question);
    expect(question.getAttribute('aria-expanded')).toBe('true');
    const form = screen.getByTestId('feedback-request-form-fb-rotation-window');
    // The row grows in place (FB-26): one element, the row as the header and
    // the form under it, not a separate panel.
    const row = screen.getByTestId('feedback-request-row-fb-rotation-window');
    expect(row.hasAttribute('data-open')).toBe(true);
    expect(row.contains(question)).toBe(true);
    expect(row.contains(form)).toBe(true);
    expect(question.compareDocumentPosition(form) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    // The strip grows over the feed: its slot in the column keeps the
    // collapsed height, so the feed below does not move.
    expect(screen.getByTestId('feedback-requests-slot').style.height).not.toBe('');
    fireEvent.input(within(form).getByTestId('feedback-response-textarea'), {
      target: { value: 'Ten seconds.' },
    });
    fireEvent.click(within(form).getByTestId('feedback-response-submit'));
    await waitFor(() =>
      expect(screen.queryByTestId('feedback-request-fb-rotation-window')).toBeNull(),
    );
    expect(screen.getByTestId('feedback-request-fb-token-store')).toBeTruthy();
  });

  it('names each row "Question" ("Notice" for information), who asks and the title; open, the row is the form\'s header', async () => {
    const base = defaultTaskDetailsFixture();
    const notice = {
      ...base.feedback![0]!,
      id: 'fb-notice',
      type: 'information',
      question: 'The staging database was reset.',
    } as NonNullable<typeof base.feedback>[number];
    renderPage({ ...base, feedback: [...base.feedback!, notice] });
    const rows = await screen.findByTestId('feedback-requests');
    expect(rows.getAttribute('aria-label')).toBe('Questions');
    expect(rows.textContent).not.toMatch(/feedback/i);
    const kind = (id: string) => screen.getByTestId(`feedback-request-kind-${id}`).textContent;
    expect(kind('fb-rotation-window')).toBe('Question');
    expect(kind('fb-token-store')).toBe('Question');
    expect(kind('fb-notice')).toBe('Notice');
    const asker = screen.getByTestId('feedback-request-asker-fb-rotation-window').textContent!;
    expect(asker.length).toBeGreaterThan(0);
    const row = screen.getByTestId('feedback-request-fb-rotation-window');
    // The kind, then who asks, then the title.
    expect(row.textContent!.indexOf('Question')).toBeLessThan(row.textContent!.indexOf(asker));
    expect(row.textContent!.indexOf(asker)).toBeLessThan(
      row.textContent!.indexOf('How long may a rotated refresh token'),
    );
    const title = screen.getByTestId('feedback-request-question-fb-rotation-window');
    expect(title.className).toContain('truncate');
    fireEvent.click(row);
    // Open, the row stays the header: the question wraps in full there, and
    // the form under it repeats neither the kind nor the question.
    expect(title.className).not.toContain('truncate');
    const form = screen.getByTestId('feedback-request-form-fb-rotation-window');
    expect(within(form).queryByTestId('feedback-response-kind')).toBeNull();
    expect(form.textContent).not.toContain('How long may a rotated refresh token');
  });

  it('keeps the form open and says why when the answer is not recorded', async () => {
    renderPage({ ...defaultTaskDetailsFixture(), feedbackRespondFails: 'the hub is unreachable' });
    fireEvent.click(await screen.findByTestId('feedback-request-fb-rotation-window'));
    const form = screen.getByTestId('feedback-request-form-fb-rotation-window');
    fireEvent.input(within(form).getByTestId('feedback-response-textarea'), {
      target: { value: 'Ten seconds.' },
    });
    fireEvent.click(within(form).getByTestId('feedback-response-submit'));
    const alert = await within(form).findByTestId('feedback-request-error');
    expect(alert.textContent).toContain('the hub is unreachable');
    expect(screen.getByTestId('feedback-request-fb-rotation-window')).toBeTruthy();
  });

  it('shows a failed answer on its row, and Retry sends it again', async () => {
    renderPage({
      ...defaultTaskDetailsFixture(),
      feedbackRespondFails: 'the hub is unreachable',
      feedbackRespondFailsTimes: 1,
    });
    fireEvent.click(await screen.findByTestId('feedback-request-fb-rotation-window'));
    const form = screen.getByTestId('feedback-request-form-fb-rotation-window');
    fireEvent.input(within(form).getByTestId('feedback-response-textarea'), {
      target: { value: 'Ten seconds.' },
    });
    fireEvent.click(within(form).getByTestId('feedback-response-submit'));
    const rowError = await screen.findByTestId('feedback-request-row-error-fb-rotation-window');
    expect(rowError.textContent).toContain('the hub is unreachable');
    // Closing the form keeps the error on the row.
    fireEvent.click(screen.getByTestId('feedback-request-fb-rotation-window'));
    expect(screen.getByTestId('feedback-request-row-error-fb-rotation-window')).toBeTruthy();
    fireEvent.click(screen.getByTestId('feedback-request-retry-fb-rotation-window'));
    await waitFor(() =>
      expect(screen.queryByTestId('feedback-request-fb-rotation-window')).toBeNull(),
    );
  });

  it("opens a request's mockups full screen: arrows move between them, Escape closes", async () => {
    const base = defaultTaskDetailsFixture();
    renderPage({ ...base, feedback: richFeedbackRequests(base.session.id) });
    fireEvent.click(await screen.findByTestId('feedback-request-fb-signin-mockup'));
    const form = screen.getByTestId('feedback-request-form-fb-signin-mockup');
    const buttons = within(form).getAllByTestId('feedback-attachment-fullscreen');
    expect(buttons).toHaveLength(2);
    fireEvent.click(buttons[1]!);
    const box = await screen.findByTestId('feedback-fullscreen');
    expect(within(box).getByTestId('feedback-fullscreen-position').textContent).toBe('2 / 2');
    fireEvent.keyDown(document, { key: 'ArrowRight' });
    expect(within(box).getByTestId('feedback-fullscreen-position').textContent).toBe('1 / 2');
    expect(within(box).getByTestId('feedback-fullscreen-caption').textContent).toBe(
      'Mockup A: passkey first',
    );
    expect(within(box).getByTestId('feedback-fullscreen-option').textContent).toBe('Passkey first');
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByTestId('feedback-fullscreen')).toBeNull();
    // The request's form stays open behind it.
    expect(screen.getByTestId('feedback-request-form-fb-signin-mockup')).toBeTruthy();
  });

  it("renders an agent's own HTML form in a sandboxed iframe", async () => {
    const base = defaultTaskDetailsFixture();
    renderPage({ ...base, feedback: richFeedbackRequests(base.session.id) });
    fireEvent.click(await screen.findByTestId('feedback-request-fb-rotation-policy'));
    const form = screen.getByTestId('feedback-request-form-fb-rotation-policy');
    const frame = form.querySelector('iframe')!;
    expect(frame.getAttribute('sandbox')).toBe('allow-scripts');
    expect(decodeURIComponent(frame.getAttribute('src')!)).toContain('<table>');
  });

  it('shows no rows without open requests', async () => {
    renderPage({ ...defaultTaskDetailsFixture(), feedback: [] });
    await screen.findByTestId('instructions-card-host');
    expect(screen.queryByTestId('feedback-requests')).toBeNull();
  });
});

describe("the task page's sidebars at the full width", () => {
  it("maximizes the left sidebar in place from its toggle's double click and restores it: no navigation, the URL stays", async () => {
    const { navigated, history } = renderPage();
    const toggle = await screen.findByTestId('task-details-left-sidebar-toggle');
    const shell = screen.getByTestId('task-details-shell');
    const before = history.get();
    expect(screen.queryByTestId('left-sidebar-fullscreen')).toBeNull();
    expect(shell.getAttribute('data-expanded')).toBeNull();
    fireEvent.dblClick(toggle);
    expect(shell.getAttribute('data-expanded')).toBe('left');
    // Widened, the sidebar shows the dashboard's cards.
    expect(screen.getByTestId('left-sidebar').hasAttribute('data-cards')).toBe(true);
    // Maximized, a (keyboard) click restores the normal width.
    fireEvent.click(toggle);
    expect(shell.getAttribute('data-expanded')).toBeNull();
    expect(screen.getByTestId('task-details-task-list-panel')).toBeTruthy();
    fireEvent.dblClick(toggle);
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(shell.getAttribute('data-expanded')).toBeNull();
    expect(navigated).toEqual([]);
    expect(history.get()).toBe(before);
  });

  it('maximizes the Files view from the right toggle (Shift+Enter), with no full-width button', async () => {
    renderPage();
    const toggle = await screen.findByTestId('task-details-right-sidebar-toggle');
    const shell = screen.getByTestId('task-details-shell');
    expect(screen.queryByTestId('task-details-files-fullscreen')).toBeNull();
    fireEvent.keyDown(toggle, { key: 'Enter', shiftKey: true });
    expect(shell.getAttribute('data-expanded')).toBe('right');
    // Maximized, Shift+Enter (the double click) hides it completely.
    fireEvent.keyDown(toggle, { key: 'Enter', shiftKey: true });
    expect(shell.getAttribute('data-expanded')).toBeNull();
    expect(screen.queryByTestId('task-details-files-panel')).toBeNull();
  });

  it('toggling the left sidebar while the Files view is maximized restores both', async () => {
    renderPage();
    const right = await screen.findByTestId('task-details-right-sidebar-toggle');
    const shell = screen.getByTestId('task-details-shell');
    fireEvent.keyDown(right, { key: 'Enter', shiftKey: true });
    expect(shell.getAttribute('data-expanded')).toBe('right');
    fireEvent.click(screen.getByTestId('task-details-left-sidebar-toggle'));
    expect(shell.getAttribute('data-expanded')).toBeNull();
    expect(screen.getByTestId('task-details-files-panel')).toBeTruthy();
    expect(screen.getByTestId('task-details-task-list-panel')).toBeTruthy();
  });
});

/** The fake API, counting calls of the named methods before they answer. */
function countReads(
  api: TaskDetailsServices['api'],
  counters: Record<string, () => void>,
): TaskDetailsServices['api'] {
  return new Proxy(api, {
    get(target, property, receiver) {
      const value = Reflect.get(target, property, receiver) as unknown;
      const count = typeof property === 'string' ? counters[property] : undefined;
      if (!count || typeof value !== 'function') return value;
      return (...args: unknown[]) => {
        count();
        return (value as (...a: unknown[]) => unknown)(...args);
      };
    },
  });
}

describe('the starting point (the operator, 2026-11-18: "The starting point is a timeline event")', () => {
  it('is the first event of the activity timeline, with its build and image, read once', async () => {
    let maintenanceReads = 0;
    let imageGcReads = 0;
    renderPage(defaultTaskDetailsFixture(), services => {
      services.api = countReads(services.api, {
        getStartingPointBranchMaintenanceStatus: () => maintenanceReads++,
        getStartingPointImageGcStatus: () => imageGcReads++,
      });
    });
    const event = await screen.findByTestId('starting-point-event');
    const feed = screen.getByTestId('activity-timeline-scroll-container');
    // At the top: before every session event.
    expect(
      feed.querySelector('[data-testid="activity-card"]')?.getAttribute('data-card-type'),
    ).toBe('started');
    expect(within(event).getByTestId('starting-point-name').textContent).toBe(
      'sp-oauth2-layer4-clean',
    );
    await waitFor(() =>
      expect(within(event).getByTestId('starting-point-headline').textContent).toContain(
        'build oauth2-build built',
      ),
    );
    expect(within(event).getByTestId('starting-point-headline').textContent).toContain('image');
    // The fixture's cleanup has an unfinished intent: raised as pending.
    expect(
      within(event).getByTestId('starting-point-alert-image-cleanup').getAttribute('data-tone'),
    ).toBe('pending');
    // The build is healthy: not raised.
    expect(within(event).queryByTestId('starting-point-alert-build')).toBeNull();
    // The details the old chips' tooltips carried, behind the expand control.
    fireEvent.click(within(event).getByTestId('card-expand-button'));
    expect(within(event).getByTestId('starting-point-details').textContent).toContain(
      'sha256:oauth2-layer4-selected',
    );
    // Read once for the session, not polled.
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(maintenanceReads).toBe(1);
    expect(imageGcReads).toBe(1);
  });

  it('does not wait on its build and image reads: the timeline and the event show while they are unanswered', async () => {
    renderPage(defaultTaskDetailsFixture(), services => {
      const never = () => new Promise<never>(() => undefined);
      services.api = new Proxy(services.api, {
        get(target, property, receiver) {
          if (
            property === 'getStartingPointBranchMaintenanceStatus' ||
            property === 'getStartingPointImageGcStatus'
          )
            return never;
          return Reflect.get(target, property, receiver) as unknown;
        },
      });
    });
    const event = await screen.findByTestId('starting-point-event');
    expect(screen.getByTestId('activity-timeline-scroll-container')).toBeTruthy();
    expect(screen.queryByTestId('loading')).toBeNull();
    expect(within(event).getByTestId('starting-point-name').textContent).toBe(
      'sp-oauth2-layer4-clean',
    );
    expect(within(event).getByTestId('starting-point-headline').textContent).not.toContain(
      'build oauth2-build',
    );
  });

  it('is absent, and nothing is read, for a session that did not start from one', async () => {
    const fixture = defaultTaskDetailsFixture();
    const {
      baseSnapshot: _base,
      startingPointSelection: _selection,
      startingPointFallbackReason: _fallback,
      ...plain
    } = fixture.session;
    let reads = 0;
    renderPage({ ...fixture, session: plain as typeof fixture.session }, services => {
      services.api = countReads(services.api, {
        getStartingPointBranchMaintenanceStatus: () => reads++,
        getStartingPointImageGcStatus: () => reads++,
      });
    });
    await screen.findByTestId('activity-timeline-scroll-container');
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(screen.queryByTestId('starting-point-event')).toBeNull();
    expect(reads).toBe(0);
  });
});

describe('the task details status bar', () => {
  it('is one line without the agent, priority, starting-point and editor chips; health only when counted', async () => {
    renderPage();
    const status = await screen.findByTestId('task-details-status-bar');
    const header = screen.getByTestId('task-details-header');
    await within(status).findByTestId('inbox-item-strip');
    // The agent is the chat's avatars, the priority the breadcrumb's light, the
    // editor the IDE icon's caret; the starting point is the timeline's first event.
    for (const id of [
      'task-details-agent-badge',
      'priority-control',
      'task-details-starting-point-summary',
      'open-ide-preference',
      'open-ide-editor-select',
    ]) {
      expect(within(status).queryByTestId(id)).toBeNull();
    }
    expect(within(header).queryByTestId('task-details-starting-point-summary')).toBeNull();
    expect(status.className).toContain('h-8');
    // The halts and the changes recorded are the instructions card's: neither chip here.
    expect(within(status).queryByTestId('task-health-chip-halts-prevented')).toBeNull();
    expect(within(status).queryByTestId('task-health-chip-changes-recorded')).toBeNull();
  });
});

describe('the Terminal view download', () => {
  it('downloads the terminal text built from the recording', async () => {
    const blobs: Blob[] = [];
    // jsdom has no object URLs; record the blob instead.
    Object.assign(URL, {
      createObjectURL: (blob: Blob) => {
        blobs.push(blob);
        return 'blob:mock';
      },
      revokeObjectURL: () => undefined,
    });
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {});
    const { vm } = renderPage();
    await screen.findByTestId('task-details-status-bar');
    await waitFor(() => expect(vm().focusedSessionId()).toBeTruthy());

    await vm().handleTerminalTextExport();
    expect(vm().exportError()).toBeNull();
    expect(click).toHaveBeenCalled();
    expect(blobs).toHaveLength(1);
    // jsdom's Blob has no text(); read it the way a browser page could.
    const text = await new Promise<string>(resolve => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result));
      reader.readAsText(blobs[0]!);
    });
    // The recorded run's terminal, as text (the default recording's lines).
    const lines = defaultTaskDetailsFixture().terminalLines ?? [];
    expect(lines.join('').trim()).not.toBe('');
    const last = [...lines].reverse().find(line => line.trim() !== '')!;
    expect(text).toContain(lines.find(line => line.trim() !== '')!);
    expect(text.trimEnd().endsWith(last.trimEnd())).toBe(true);
  });

  it('says so when the terminal recorded no text', async () => {
    const { vm } = renderPage({ ...defaultTaskDetailsFixture(), terminalLines: [] });
    await screen.findByTestId('task-details-status-bar');
    await waitFor(() => expect(vm().focusedSessionId()).toBeTruthy());
    await vm().handleTerminalTextExport();
    expect(vm().exportError()).toBe('The terminal recorded no text');
  });

  it('terminalTranscriptText trims trailing blanks and ends with one newline', () => {
    expect(terminalTranscriptText(['a  ', 'b', '', '   '])).toBe('a\nb\n');
    expect(terminalTranscriptText([])).toBe('\n');
  });
});

describe('the GUI style control on the GUI choice (activity-feed-gui.md FST-B-25)', () => {
  it('sits in the view switch beside GUI, cycles with Alt+V and leaves GUI switching views', async () => {
    renderPage(recordedTaskDetailsFixture(CODEX_ALL_EVENTS, 'terminal'));
    const tabs = await screen.findByTestId('center-view-tabs');
    const glyph = within(tabs).getByTestId('activity-verbosity');
    // No separate control after the switch.
    expect(screen.queryByTestId('activity-verbosity-select')).toBeNull();
    expect(screen.getAllByTestId('activity-verbosity')).toHaveLength(1);
    expect(glyph.textContent).toBe('C');
    // The box opens the menu without switching views.
    fireEvent.click(glyph);
    expect(screen.getByTestId('center-view-tab-terminal').getAttribute('aria-selected')).toBe(
      'true',
    );
    // Choosing a style from the TUI switches to GUI.
    fireEvent.click(
      screen
        .getByTestId('gui-style-menu')
        .querySelector<HTMLElement>('[data-gui-style-item="detailed"]')!,
    );
    await waitFor(() =>
      expect(screen.getByTestId('center-view-tab-activity').getAttribute('aria-selected')).toBe(
        'true',
      ),
    );
    expect(glyph.getAttribute('data-level')).toBe('2');
    expect(glyph.textContent).toBe('D');
    fireEvent.keyDown(document.body, { key: 'v', code: 'KeyV', altKey: true });
    await waitFor(() => expect(glyph.getAttribute('data-level')).toBe('3'));
    expect(glyph.textContent).toBe('F');
    // GUI itself switches views and opens no menu.
    fireEvent.click(screen.getByTestId('center-view-tab-terminal'));
    fireEvent.click(screen.getByTestId('center-view-tab-activity'));
    expect(screen.queryByTestId('gui-style-menu')).toBeNull();
  });
});

describe('the LLM view (TDP-AREQ24)', () => {
  it('shows the session traffic in the centre column and collapses the card', async () => {
    renderPage(recordedTaskDetailsFixture(CODEX_ALL_EVENTS, 'activity'));
    const tab = await screen.findByTestId('center-view-tab-raw-llm');
    await waitFor(() => expect(tab.getAttribute('role')).toBe('tab'));
    expect(screen.queryByTestId('center-view-raw-llm')).toBeNull();
    fireEvent.click(tab);
    const center = await screen.findByTestId('center-view-raw-llm');
    expect(tab.getAttribute('aria-selected')).toBe('true');
    // The recorded exchanges, listed by the shared traffic view.
    await waitFor(() =>
      expect(within(center).queryAllByTestId('llm-traffic-row').length).toBeGreaterThan(1),
    );
    expect(within(center).queryByTestId('llm-traffic-empty')).toBeNull();
    expect(screen.getByTestId('center-view-activity-host').hasAttribute('inert')).toBe(true);
    expect(screen.getByTestId('instructions-card-host').hasAttribute('data-collapsed')).toBe(true);
    // Back to GUI: the traffic stays mounted, hidden.
    fireEvent.click(screen.getByTestId('center-view-tab-activity'));
    await waitFor(() => expect(center.hasAttribute('inert')).toBe(true));
    expect(screen.getByTestId('instructions-card-host').hasAttribute('data-collapsed')).toBe(false);
  });
  it('selects a clicked row and steps with the detail header arrows (S2, S4)', async () => {
    // The selection lives in the page URL (`?x=`, LTV-AREQ7): a router that
    // keeps its query, as the live one does (the stand-in's drops writes).
    const [params, setParams] = createSignal<Record<string, string | undefined>>({});
    renderPage(recordedTaskDetailsFixture(CODEX_ALL_EVENTS, 'activity'), services => {
      services.router = {
        ...services.router,
        searchParams: () => params(),
        setSearchParams: next => setParams(current => ({ ...current, ...next })),
      };
    });
    const tab = await screen.findByTestId('center-view-tab-raw-llm');
    await waitFor(() => expect(tab.getAttribute('role')).toBe('tab'));
    fireEvent.click(tab);
    const center = await screen.findByTestId('center-view-raw-llm');
    await waitFor(() =>
      expect(within(center).queryAllByTestId('llm-traffic-row').length).toBeGreaterThan(2),
    );
    const selected = () =>
      within(center)
        .getAllByTestId('llm-traffic-row')
        .find(row => row.getAttribute('aria-selected') === 'true')
        ?.getAttribute('data-exchange-id');
    const rows = within(center).getAllByTestId('llm-traffic-row');
    // The newest is selected; a click on the first row's model cell selects
    // it (the page keeps the selection in its URL).
    const second = rows[0]!.getAttribute('data-exchange-id');
    expect(selected()).not.toBe(second);
    fireEvent.click(within(rows[0]!).getByTestId('llm-traffic-row-model'));
    await waitFor(() => expect(selected()).toBe(second));
    const header = await within(center).findByTestId('detail-header');
    await waitFor(() =>
      expect(header.textContent).toContain(`#${rows[0]!.textContent?.match(/^\d+/)?.[0]}`),
    );
    // The first exchange of its thread: ◀ disabled, ▶ steps on.
    const next = within(center).getByTestId('detail-next');
    expect(within(center).getByTestId('detail-previous').hasAttribute('disabled')).toBe(true);
    expect(next.hasAttribute('disabled')).toBe(false);
    fireEvent.click(next);
    await waitFor(() => expect(selected()).not.toBe(second));
    fireEvent.click(within(center).getByTestId('detail-previous'));
    await waitFor(() => expect(selected()).toBe(second));
  });
});
