/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The left sidebar (specs/WebUI-PRD.md, WHOME-AREQ2/3), the one the home page
 * and the task page both render: its ViewModel over the stand-in services
 * (WTA-AREQ3/4), and its View. Navigation is recorded; no network.
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { HistoryReadRefused } from '../../../pages/task-details/history-types';
import { buildHomeTree } from '../../../pages/home/home-tree';
import { createFixtureHomeApi } from '../../../stand-ins/home';
import {
  CARD_GRID,
  SESSION_CARD_FRAME,
} from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import {
  createStandInCardServices,
  createStandInLifecycle,
  createStandInWorkspaceSidebarServices,
  type StandInSidebarOptions,
} from '../../../stand-ins/sidebar';
import { WorkspaceSidebar } from '../WorkspaceSidebar';
import {
  CARD_MIN_WIDTH,
  createWorkspaceSidebarVM,
  type SidebarSelection,
  type WorkspaceSidebarVM,
} from '../workspace-sidebar-vm';
import { activeSessions, forestHas, initiativePlan, planFromCounts } from '../workspace-tree';

afterEach(() => cleanup());

function setup(selection: SidebarSelection = { kind: 'new' }, options: StandInSidebarOptions = {}) {
  const navigate = vi.fn();
  const services = createStandInWorkspaceSidebarServices({ navigate, ...options });
  const [selected, setSelected] = createSignal<SidebarSelection>(selection);
  let vm!: WorkspaceSidebarVM;
  render(() => {
    vm = createWorkspaceSidebarVM(services, {
      selection: selected,
      fullWidth: () => false,
    });
    return <WorkspaceSidebar vm={vm} />;
  });
  const sidebar = screen.getByTestId('left-sidebar');
  const row = (id: string, node = '') =>
    sidebar.querySelector<HTMLElement>(`[data-node${node ? `="${node}"` : ''}][data-id="${id}"]`);
  const loaded = () => waitFor(() => expect(row('conv-areq-ledger')).toBeTruthy());
  return { vm, navigate, services, sidebar, row, loaded, setSelected };
}

const FCM = 'agent-harbor:milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org';
const INBOX = 'agent-harbor:milestones/2026-10-14-Inbox-Prioritization.milestones.org';
const CAPACITY = 'agent-harbor:milestones/2026-11-02-Fleet-Capacity.milestones.org';

describe('the workspace tree reads', () => {
  it('counts the sessions under a row that are not finished, at every depth', async () => {
    const api = createFixtureHomeApi();
    const tree = buildHomeTree({
      conversations: await api.listConversations(),
      initiatives: await api.listInitiatives(),
      sessions: await api.listSessions(),
    });
    const fcm = tree.initiatives[0]!.campaigns[0]!;
    // fm-mgr and its ux-home, ux-changes, ux-ledger, the observed explorer and the fork;
    // the finished review is not counted.
    expect(activeSessions(fcm.sessions).map(s => s.id)).toEqual([
      'sess-fm-mgr',
      'sess-ux-home',
      'sess-ux-changes',
      'sess-ux-ledger',
      'sess-ux-ledger-explore',
      'sess-ux-ledger-fork',
    ]);
    expect(forestHas(fcm.sessions, 'sess-ux-ledger-review')).toBe(true);
    expect(forestHas(fcm.sessions, 'sess-typeahead')).toBe(false);
  });

  it('draws a plan known by its counts, naming the milestone under way', () => {
    const plan = planFromCounts({ completed: 2, total: 4, running: true, current: 'M3: Routing' });
    expect(plan.milestones.map(m => [m.title, m.status])).toEqual([
      ['Milestone 1', 'completed'],
      ['Milestone 2', 'completed'],
      ['M3: Routing', 'in_progress'],
      ['Milestone 4', 'planned'],
    ]);
    expect(plan.currentMilestone).toBe('m3');
  });

  it("draws an initiative's plan as one milestone per campaign", () => {
    const plan = initiativePlan({
      id: 'i',
      title: 'I',
      state: 'running',
      undeliveredAreqs: 0,
      inbox: 0,
      campaigns: [
        {
          id: 'a',
          title: 'A',
          planPath: 'a',
          state: 'completed',
          completed: 3,
          total: 3,
          sessions: [],
        },
        {
          id: 'b',
          title: 'B',
          planPath: 'b',
          state: 'running',
          completed: 1,
          total: 4,
          deliverables: { done: 5, total: 20 },
          currentMilestone: 'M2: Routing',
          sessions: [],
        },
      ],
    });
    // A campaign's milestones are counted, not listed as its deliverables.
    expect(plan.milestones.map(m => [m.title, m.status, m.deliverables.length])).toEqual([
      ['A', 'completed', 0],
      ['B', 'in_progress', 0],
    ]);
    expect(plan.milestones[0]!.progress).toEqual({ milestones: { done: 3, total: 3 } });
    expect(plan.milestones[0]!.current).toBeUndefined();
    expect(plan.milestones[1]!.progress).toEqual({
      milestones: { done: 1, total: 4 },
      deliverables: { done: 5, total: 20 },
    });
    expect(plan.milestones[1]!.current).toBe('M2: Routing');
    expect(plan.currentMilestone).toBe('b');
  });
});

describe('the left sidebar', () => {
  it('has New Conversation, the history search and the groups, and no header row', async () => {
    const { sidebar, loaded } = setup();
    await loaded();
    expect(
      [...sidebar.querySelectorAll('[data-group]')].map(g => g.getAttribute('data-group')),
    ).toEqual(['conversations', 'initiatives', 'history']);
    expect(sidebar.querySelector('input')).toBeTruthy();
    // Maximizing is the top bar's toggle's double click (operator, 2026-11-18).
    expect(screen.queryByTestId('left-sidebar-fullscreen')).toBeNull();
    expect(sidebar.textContent).not.toContain('Agent Harbor');
  });

  it("gives every row kind the task list's spacing and size", async () => {
    const { row, loaded } = setup();
    await loaded();
    for (const id of ['conv-areq-ledger', 'initiative:Manager UX', FCM, 'sess-typeahead']) {
      const el = row(id)!;
      expect(el, id).toBeTruthy();
      expect(el.className, id).toMatch(/\bpx-3\b/);
      // One 32 px row height for every kind (LSB-38).
      expect(el.className, id).toMatch(/\bmin-h-8\b/);
      expect(el.className, id).toMatch(/\bpy-1\.5\b/);
      expect(el.className, id).toMatch(/\brounded-lg\b/);
      expect(el.querySelector('[data-row-title]')!.className, id).toMatch(/\btext-xs\b/);
    }
    expect(row('sess-typeahead')!.querySelector('[data-row-title]')!.className).toMatch(
      /\bfont-mono\b/,
    );
  });

  it('ends a row with the number of its sub-sessions, which collapses and expands the whole sub-tree', async () => {
    const { row, loaded } = setup();
    await loaded();
    const campaign = row(FCM, 'campaign')!;
    const pill = campaign.querySelector<HTMLButtonElement>(
      '[data-testid="sidebar-subsession-count"]',
    )!;
    expect(pill.textContent).toBe('7');
    expect(pill.getAttribute('aria-label')).toBe('7 sub-sessions');
    expect(pill.getAttribute('aria-expanded')).toBe('true');
    // The pill ends the row; the pie leads it.
    expect(pill.parentElement!.lastElementChild).toBe(pill);
    expect(pill.parentElement!.firstElementChild!.getAttribute('aria-label')).toBe(
      '71 of 132 deliverables · 9 of 19 milestones',
    );
    // The whole tree, finished sessions included, indented by depth.
    for (const id of [
      'sess-fm-mgr',
      'sess-ux-ledger',
      'sess-ux-ledger-explore',
      'sess-ux-ledger-fork',
      'sess-ux-ledger-review',
    ])
      expect(row(id), id).toBeTruthy();
    const indent = (id: string) => row(id)!.style.paddingLeft;
    expect(indent('sess-fm-mgr')).toContain('28px');
    expect(indent('sess-ux-ledger')).toContain('42px');
    expect(indent('sess-ux-ledger-explore')).toContain('56px');
    expect(row('sess-ux-ledger-explore')!.getAttribute('data-kind')).toBe('observed');
    expect(row('sess-ux-ledger-fork')!.getAttribute('data-kind')).toBe('fork');

    fireEvent.click(pill);
    expect(pill.getAttribute('aria-expanded')).toBe('false');
    for (const id of ['sess-fm-mgr', 'sess-ux-ledger', 'sess-ux-ledger-explore'])
      expect(row(id), id).toBeNull();
    fireEvent.click(pill);
    expect(row('sess-ux-ledger-explore')).toBeTruthy();
  });

  it('collapses a branch row with its campaigns and sessions', async () => {
    const { row, loaded } = setup();
    await loaded();
    const branch = row('initiative:Manager UX', 'initiative')!;
    const pill = branch.querySelector<HTMLButtonElement>(
      '[data-testid="sidebar-subsession-count"]',
    )!;
    fireEvent.click(pill);
    expect(row(FCM, 'campaign')).toBeNull();
    expect(row(INBOX, 'campaign')).toBeNull();
    expect(row('sess-typeahead')).toBeNull();
    fireEvent.click(pill);
    expect(row(FCM, 'campaign')).toBeTruthy();
    expect(row('sess-typeahead')).toBeTruthy();
  });

  it('groups every live session under its branch: Active branches, no Other sessions', async () => {
    const { sidebar, row, loaded } = setup();
    await loaded();
    const group = sidebar.querySelector<HTMLElement>('[data-group="initiatives"]')!;
    expect(group.querySelector('h3')!.textContent).toBe('Active Branches');
    expect(sidebar.textContent).not.toContain('Other sessions');
    expect(sidebar.textContent).not.toContain('Initiatives');
    const rows = [...group.querySelectorAll<HTMLElement>('[data-node="initiative"]')];
    // By the inbox priority waiting in them, then how many wait, then by name;
    // every top-level row titled by its branch (WHOME-AREQ2).
    expect(
      rows.map(r => [
        r.getAttribute('data-kind'),
        r.querySelector('[data-row-title]')!.textContent,
      ]),
    ).toEqual([
      ['plan', 'agents'],
      ['plan', 'fleet-capacity'],
      ['branch', 'hub-https'],
      ['branch', 'oauth2-refresh'],
      ['workdir', '~/ah (no branch)'],
    ]);
    // A plan's row: only its pie, its branch and its count; the plan is in the tooltip.
    const planRow = row('initiative:Manager UX', 'initiative')!;
    const title = planRow.querySelector('[data-row-title]')!;
    expect(title.getAttribute('title')).toBe('agents\nPlan: Manager UX');
    expect(planRow.querySelector('[data-testid="initiative-plan-title"]')).toBeNull();
    expect(planRow.textContent).not.toMatch(/\d+\/\d+|undelivered/);
    // The session on the plan's branch is in the plan's row, not a row of its own.
    expect(
      group.querySelector(
        '[data-block="initiative"][data-id="initiative:Manager UX"] [data-id="sess-typeahead"]',
      ),
    ).toBeTruthy();
    // A plan-less branch has no pie unless a session reports progress.
    expect(
      row('branch:agent-harbor:hub-https', 'initiative')!.querySelector(
        '[data-testid="initiative-progress-dot"]',
      ),
    ).toBeNull();
    expect(row('sess-ah-claude')).toBeTruthy();
  });

  it('shows a count only where more than one session is under the row, and no other figures or tags', async () => {
    const { row, loaded } = setup();
    await loaded();
    const own = row('session-detail')!.querySelector('[data-testid="sidebar-subsession-count"]')!;
    expect(own.getAttribute('aria-label')).toMatch(/^\d+ sub-sessions$/);
    expect(Number(own.textContent)).toBeGreaterThan(1);
    // One session under it (WHOME-AREQ8): no count, and the session is always shown.
    expect(
      row(CAPACITY, 'campaign')!.querySelector('[data-testid="sidebar-subsession-count"]'),
    ).toBeNull();
    expect(row('sess-capacity')).toBeTruthy();
    const typeahead = row('sess-typeahead')!;
    expect(typeahead.querySelector('[data-testid="sidebar-subsession-count"]')).toBeNull();
    // No agent tag, no inbox badge, no handle line: the handle is in the tooltip.
    expect(typeahead.querySelector('[data-testid="tree-badge"]')).toBeNull();
    expect(typeahead.textContent!.trim()).toBe(
      typeahead.querySelector('[data-row-title]')!.textContent!.trim(),
    );
    expect(
      row(FCM, 'campaign')!.textContent!.replace(
        row(FCM, 'campaign')!.querySelector('[data-row-title]')!.textContent!,
        '',
      ),
    ).toMatch(/^\d+$/);
  });

  it('draws a conversation row as a session row: the pie and the title, no badge or tag', async () => {
    const { row, loaded } = setup();
    await loaded();
    for (const id of ['conv-areq-ledger', 'conv-release-0617', 'conv-credentials']) {
      const conversation = row(id, 'conversation')!;
      // The title and nothing else in text: no waiting count, no EVENT/SCHEDULE tag.
      expect(conversation.textContent!.trim(), id).toBe(
        conversation.querySelector('[data-row-title]')!.textContent!.trim(),
      );
      expect(conversation.querySelector('[data-testid="progress-dot"]'), id).toBeTruthy();
      expect(conversation.querySelector('.text-status-waiting-text'), id).toBeNull();
    }
    // What waits on the operator is the pie's tone, said in its tooltip.
    const waiting = row('conv-areq-ledger', 'conversation')!;
    expect(waiting.querySelector('[data-testid="progress-dot"]')!.getAttribute('title')).toMatch(
      /waiting on you$/,
    );
  });

  it('highlights the selection, and the collapsed rows that hold it', async () => {
    const { row, loaded, setSelected } = setup({ kind: 'session', id: 'sess-ux-ledger-explore' });
    await loaded();
    expect(row('initiative:Manager UX')!.hasAttribute('data-holds-selection')).toBe(false);
    const pill = () =>
      row(FCM, 'campaign')!.querySelector<HTMLElement>('[data-testid="sidebar-subsession-count"]')!;
    fireEvent.click(pill());
    expect(row(FCM, 'campaign')!.hasAttribute('data-holds-selection')).toBe(true);
    expect(row(INBOX, 'campaign')!.hasAttribute('data-holds-selection')).toBe(false);
    fireEvent.click(pill());
    expect(row(FCM, 'campaign')!.hasAttribute('data-holds-selection')).toBe(false);
    const selected = row('sess-ux-ledger-explore')!;
    expect(selected.hasAttribute('data-selected')).toBe(true);
    expect(selected.querySelector('[aria-current="page"]')).toBeTruthy();

    setSelected({ kind: 'conversation', id: 'conv-areq-ledger' });
    expect(row('sess-ux-ledger-explore')!.hasAttribute('data-selected')).toBe(false);
    expect(row('conv-areq-ledger')!.hasAttribute('data-selected')).toBe(true);
  });

  it('opens conversations, sessions and a new conversation by navigating', async () => {
    const { row, loaded, navigate } = setup();
    await loaded();
    fireEvent.click(row('conv-release-0617')!.querySelector('[data-row-title]')!);
    expect(navigate).toHaveBeenLastCalledWith('/c/conv-release-0617');
    fireEvent.click(row('sess-typeahead')!.querySelector('[data-row-title]')!);
    expect(navigate).toHaveBeenLastCalledWith('/tasks/sess-typeahead');
    fireEvent.click(screen.getByTestId('sidebar-new-conversation'));
    expect(navigate).toHaveBeenLastCalledWith('/');
  });

  it('opens the progress popup from a pie, with the plan of that row', async () => {
    const { row, loaded } = setup();
    await loaded();
    const initiativePie = row('initiative:Manager UX')!.querySelector('button[aria-label]')!;
    // The pie counts deliverables and names both ratios (the operator, 2026-11-24).
    expect(initiativePie.getAttribute('aria-label')).toBe(
      '129 of 202 deliverables · 21 of 35 milestones',
    );
    expect(
      Number(
        initiativePie
          .querySelector('[data-testid="initiative-progress-dot"]')!
          .getAttribute('data-fraction'),
      ),
    ).toBeCloseTo(129 / 202);
    fireEvent.click(initiativePie);
    const viewer = await screen.findByTestId('task-progress-viewer');
    await waitFor(() => expect(viewer.textContent).toContain('Inbox Prioritization'));
    // Its overall progress is the pie's: the deliverables, with both ratios.
    expect(within(viewer).getByTestId('progress-percent').textContent).toBe('64%');
    expect(within(viewer).getByTestId('progress-ratios').textContent).toBe(
      '129 of 202 deliverables · 21 of 35 milestones',
    );
    // Each campaign's card words its counts as the summary does.
    expect(
      within(viewer)
        .getAllByTestId('milestone-progress')
        .map(el => el.textContent),
    ).toContain('71 of 132 deliverables · 9 of 19 milestones · now FM18: WebUI Home');
    // An anchored popup, not a modal: a click inside keeps it, one outside closes it.
    fireEvent.pointerDown(viewer);
    fireEvent.click(viewer);
    expect(screen.getByTestId('task-progress-viewer')).toBe(viewer);
    fireEvent.pointerDown(document.body);
    expect(screen.queryByTestId('task-progress-viewer')).toBeNull();

    const sessionPie = row('sess-inbox')!.querySelector('button[aria-label]')!;
    // A session whose deliverables are not known: its milestones.
    expect(sessionPie.getAttribute('aria-label')).toBe('2 of 5 milestones');
    fireEvent.click(sessionPie);
    await waitFor(() =>
      expect(screen.getByTestId('task-progress-viewer').textContent).toContain('M11: priorities'),
    );
    expect(screen.getByTestId('progress-percent').textContent).toBe('40%');
    expect(screen.getByTestId('progress-ratios').textContent).toBe('2 of 5 milestones');
  });

  it('lists finished sessions and history entries in History, which the search filters', async () => {
    const { vm, row, loaded } = setup();
    await loaded();
    expect(row('sess-done')).toBeNull();
    fireEvent.click(screen.getByTestId('sidebar-history-toggle'));
    await waitFor(() => expect(row('chat-inbox-triage')).toBeTruthy());
    for (const id of ['sess-done', 'sess-flaky-ci', 'sess-docs-tour', 'chat-keychain'])
      expect(row(id), id).toBeTruthy();
    // A running session is not history, even when the history index lists it.
    expect(vm.historyRows().every(r => r.kind !== 'session' || r.node.status !== 'running')).toBe(
      true,
    );

    vm.setQuery('flaky');
    await waitFor(() =>
      expect(vm.historyRows().map(r => (r.kind === 'session' ? r.node.id : r.item.id))).toEqual([
        'sess-flaky-ci',
      ]),
    );
    expect(row('chat-inbox-triage')).toBeNull();
  });

  it('ends each History row with its last activity as a short relative date', async () => {
    const now = Date.parse('2026-11-21T12:00:00Z');
    const { row, loaded } = setup({ kind: 'new' }, { now: () => now });
    await loaded();
    fireEvent.click(screen.getByTestId('sidebar-history-toggle'));
    await waitFor(() => expect(row('sess-archived-rename')).toBeTruthy());
    const age = (id: string) =>
      row(id)?.querySelector('[data-testid="sidebar-row-age"]')?.textContent ?? null;
    // Finished sessions of the tree: the pie and the title, then the date.
    expect(age('sess-done')).toBe('3d');
    expect(age('sess-flaky-ci')).toBe('2w');
    expect(age('sess-docs-tour')).toBe('1mo');
    // History entries the search found: a chat and an indexed coding session.
    expect(age('chat-keychain')).toBe('5d');
    expect(age('sess-archived-rename')).toBe('2w');
    // The full time is the tooltip.
    expect(row('chat-keychain')?.querySelector('time')?.getAttribute('datetime')).toBe(
      '2026-11-16T09:12:00Z',
    );
    // Rows outside History carry no date.
    expect(row('sess-ux-home')?.querySelector('[data-testid="sidebar-row-age"]')).toBeNull();
  });

  it('mirrors the search in ?q=: opens with it, writes it once typing pauses, follows outside changes', async () => {
    const [q, setQ] = createSignal('flaky');
    const write = vi.fn((value: string) => setQ(value));
    const { vm, row, loaded, navigate } = setup({ kind: 'new' }, { urlQuery: { read: q, write } });
    await loaded();
    // A bookmarked filtered view opens filtered, with History open.
    expect(vm.query()).toBe('flaky');
    expect(vm.historyOpen()).toBe(true);
    await waitFor(() =>
      expect(vm.historyRows().map(r => (r.kind === 'session' ? r.node.id : r.item.id))).toEqual([
        'sess-flaky-ci',
      ]),
    );
    expect(write).not.toHaveBeenCalled();

    vm.setQuery('keychain');
    await waitFor(() => expect(write).toHaveBeenLastCalledWith('keychain'));
    await waitFor(() => expect(row('chat-keychain')).toBeTruthy());

    // Back/forward: the address changes, the box and the list follow, nothing is written back.
    write.mockClear();
    setQ('inbox');
    expect(vm.query()).toBe('inbox');
    await waitFor(() => expect(row('chat-inbox-triage')).toBeTruthy());
    await new Promise(resolve => setTimeout(resolve, 300));
    expect(write).not.toHaveBeenCalled();

    // A row opened from the filtered view keeps the query.
    vm.openSession('sess-done');
    expect(navigate).toHaveBeenLastCalledWith('/tasks/sess-done?q=inbox');
  });

  it("adds a history entry's provider and account tags to the search", async () => {
    const items = [
      {
        id: 'chat-bo',
        sessionKind: 'chat' as const,
        provider: 'ChatGPT',
        externalId: 'chat-bo',
        title: 'Notes with Bo',
        createdAt: '2026-11-16T09:12:00Z',
        updatedAt: '2026-11-16T09:12:00Z',
        turnCount: 3,
        encryptedAtRest: true,
        accountEmail: 'bo@example.test',
      },
    ];
    const { vm, loaded, navigate } = setup(
      { kind: 'new' },
      { readHistory: async () => ({ ok: true, items }) },
    );
    await loaded();
    fireEvent.click(screen.getByTestId('sidebar-history-toggle'));
    fireEvent.click(await screen.findByTestId('chat-history-sidebar-provider-chat-bo'));
    expect(vm.query()).toBe('provider:chatgpt');
    fireEvent.click(screen.getByTestId('chat-history-sidebar-account-chat-bo'));
    expect(vm.query()).toBe('provider:chatgpt account:bo@example.test');
    // A second click adds nothing, and a tag does not open the row.
    fireEvent.click(screen.getByTestId('chat-history-sidebar-account-chat-bo'));
    expect(vm.query()).toBe('provider:chatgpt account:bo@example.test');
    expect(navigate).not.toHaveBeenCalled();
  });

  it('says in History when the daemon wants a sign-in', async () => {
    const { loaded } = setup(
      { kind: 'new' },
      { readHistory: async () => ({ ok: false, error: new HistoryReadRefused(401, true, null) }) },
    );
    await loaded();
    fireEvent.click(screen.getByTestId('sidebar-history-toggle'));
    expect(await screen.findByTestId('history-sign-in-required')).toBeTruthy();
  });

  it('shows the tree error and stops loading when a read fails', async () => {
    setup(
      { kind: 'new' },
      {
        tree: {
          ...createFixtureHomeApi(),
          listConversations: () => Promise.reject(new Error('500')),
        },
      },
    );
    const error = await screen.findByTestId('sidebar-error');
    // It names the list that failed and the status in words (LSB-26).
    expect(error.textContent).toContain("Couldn't load conversations");
    expect(screen.getByTestId('sidebar-error-summary').textContent).toBe('Server error 500');
    await waitFor(() => expect(screen.queryAllByTestId('home-tree-loading')).toHaveLength(0));
  });
});

describe('the sessions on the lifecycle feed (OBS-M16)', () => {
  it('shows a session appear, change status and end as the frames arrive, then go when removed', async () => {
    const lifecycle = createStandInLifecycle(createFixtureHomeApi());
    const { sidebar, row, loaded } = setup({ kind: 'new' }, { lifecycle });
    await loaded();
    const active = () => sidebar.querySelector<HTMLElement>('[data-group="initiatives"]')!;

    lifecycle.start({
      id: 'sess-live-sse',
      title: 'Follow the lifecycle feed',
      status: 'queued',
      inbox: 0,
      branch: 'sidebar-sse',
      repo: 'https://github.com/agent-harbor/agent-harbor.git',
    });
    // Its row appears once the session is read (the frame has no parent or plan).
    await waitFor(() =>
      expect(active().querySelector('[data-id="sess-live-sse"]')?.getAttribute('data-status')).toBe(
        'queued',
      ),
    );
    const live = row('sess-live-sse', 'session')!;

    lifecycle.setStatus('sess-live-sse', 'running');
    await waitFor(() => expect(live.getAttribute('data-status')).toBe('running'));
    // The same row, updated in place.
    expect(row('sess-live-sse', 'session')).toBe(live);

    lifecycle.setStatus('sess-live-sse', 'completed');
    await waitFor(() => expect(active().querySelector('[data-id="sess-live-sse"]')).toBeNull());
    fireEvent.click(screen.getByTestId('sidebar-history-toggle'));
    await waitFor(() =>
      expect(row('sess-live-sse', 'session')?.getAttribute('data-status')).toBe('completed'),
    );

    lifecycle.remove('sess-live-sse');
    await waitFor(() => expect(row('sess-live-sse', 'session')).toBeNull());
  });

  // SH-AREQ8, WSID-AREQ1 (ux-home and agent-upgrades, 2026-12-03): a rename is
  // a frame with the status unchanged and the new handle; the row takes its
  // name from the frame, without reading the session again, and a frame
  // without a handle keeps the one the row has.
  it('sh_areq8_renames_a_row_from_the_frame_without_a_read', async () => {
    const lifecycle = createStandInLifecycle(createFixtureHomeApi());
    const { sidebar, row, loaded } = setup({ kind: 'new' }, { lifecycle });
    await loaded();
    const title = () =>
      sidebar.querySelector<HTMLElement>('[data-id="sess-named"] [data-row-title]')?.textContent;

    lifecycle.start({
      id: 'sess-named',
      title: 'Fix the parser',
      status: 'running',
      inbox: 0,
      handle: {
        text: 'build-07:fix-parser@mgr',
        name: 'fix-parser@mgr',
        qualifier: 'build-07',
        superseded: false,
      },
    });
    await waitFor(() => expect(title()).toBe('fix-parser@mgr'));
    const named = row('sess-named', 'session')!;

    lifecycle.rename('sess-named', 'build-07:fix-lexer@mgr');
    await waitFor(() => expect(title()).toBe('fix-lexer@mgr'));
    expect(named.getAttribute('data-handle')).toBe('build-07:fix-lexer@mgr');
    // The same row, updated in place.
    expect(row('sess-named', 'session')).toBe(named);

    // A status frame carries no handle here: the row keeps the new name.
    lifecycle.setStatus('sess-named', 'paused');
    await waitFor(() => expect(named.getAttribute('data-status')).toBe('paused'));
    expect(title()).toBe('fix-lexer@mgr');
  });
});

describe('the widened sidebar (the operator, 2026-11-18)', () => {
  it('shows rows while narrow, and the dashboard cards from the card width up', async () => {
    const { vm, sidebar, loaded } = setup();
    await loaded();
    vm.setWidth(320);
    expect(sidebar.hasAttribute('data-cards')).toBe(false);
    expect(sidebar.querySelector('[data-testid="task-card"]')).toBeNull();
    expect(sidebar.querySelector('[data-node="session"][data-id="sess-typeahead"]')).toBeTruthy();

    vm.setWidth(CARD_MIN_WIDTH);
    expect(sidebar.hasAttribute('data-cards')).toBe(true);
    // The other sessions are the dashboard's session cards...
    const card = await waitFor(() => {
      const el = sidebar.querySelector<HTMLElement>(
        '[data-card="session"][data-id="sess-typeahead"] [data-testid="task-card"]',
      );
      expect(el).toBeTruthy();
      return el!;
    });
    expect(card.querySelector('[data-testid="session-card-status-line"]')).toBeTruthy();
    expect(card.querySelector('[data-testid="session-activity-rows"]')).toBeTruthy();
    // ...and conversations and initiatives sit in the same card frame.
    for (const kind of ['conversation', 'initiative']) {
      const frame = sidebar.querySelector<HTMLElement>(
        `[data-testid="sidebar-card"][data-card="${kind}"]`,
      );
      expect(frame, kind).toBeTruthy();
      for (const cls of SESSION_CARD_FRAME.split(' '))
        expect(frame!.classList, kind).toContain(cls);
    }
  });

  it('lays the cards out on the dashboard masonry grid (20 rem columns, 8 px apart) only as cards', async () => {
    const { vm, sidebar, loaded } = setup();
    await loaded();
    const grid = () => sidebar.querySelector('[data-group="conversations"] > div')!;
    vm.setWidth(CARD_MIN_WIDTH);
    expect(CARD_GRID.split(' ')).toEqual(
      expect.arrayContaining(['columns-[20rem]', 'gap-2', '*:mb-2', '*:break-inside-avoid']),
    );
    for (const cls of CARD_GRID.split(' ')) expect(grid().classList).toContain(cls);
    vm.setWidth(320);
    expect(grid().classList).not.toContain('columns-[20rem]');
  });

  it('shows cards at the full width whatever was measured', async () => {
    const navigate = vi.fn();
    const services = createStandInWorkspaceSidebarServices({ navigate });
    render(() => (
      <WorkspaceSidebar
        vm={createWorkspaceSidebarVM(services, {
          selection: () => null,
          fullWidth: () => true,
        })}
      />
    ));
    await waitFor(() => expect(screen.getAllByTestId('task-card').length).toBeGreaterThan(0));
    expect(navigate).not.toHaveBeenCalled();
  });

  it("a card opens its session; its Stop and Share reach the sidebar's services", async () => {
    const cards = createStandInCardServices();
    const { vm, sidebar, loaded, navigate } = setup({ kind: 'new' }, { cards });
    await loaded();
    vm.setWidth(1280);
    const card = await waitFor(() => {
      const el = sidebar.querySelector<HTMLElement>(
        '[data-card="session"][data-id="sess-typeahead"] [data-testid="task-card"]',
      );
      expect(el).toBeTruthy();
      return el!;
    });
    fireEvent.click(card.querySelector('[data-testid="task-title-link"]')!);
    expect(navigate).toHaveBeenCalledTimes(1);
    expect(navigate).toHaveBeenCalledWith('/tasks/sess-typeahead');

    fireEvent.click(within(card).getByRole('button', { name: 'Stop session' }));
    await waitFor(() =>
      expect(cards.actions).toContainEqual({ kind: 'stop', id: 'sess-typeahead' }),
    );
    // The stand-in's event stream answers with the new status, as the server's does.
    await waitFor(() => expect(within(card).getByText('Stopped')).toBeTruthy());

    fireEvent.click(within(card).getByTestId('task-share-button'));
    fireEvent.click(await screen.findByTestId('share-create-button'));
    await waitFor(() =>
      expect((screen.getByTestId('share-url-output') as HTMLTextAreaElement).value).toContain(
        'ahfs-typeahead',
      ),
    );
  });
});
