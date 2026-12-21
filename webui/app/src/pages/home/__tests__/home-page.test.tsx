/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page (specs/WebUI-PRD.md § Home: the Conversation Page,
 * WHOME-AREQ1..WHOME-AREQ6; specs/WebUI-Task-Details-Page.md TDP-AREQ17) as a
 * View over its ViewModel over fake services (WTA-AREQ3/4). No network: the
 * services are the fixture API with polling off, and navigation is recorded.
 * The top bar search box's session search is the stand-in
 * (`stand-ins/session-search.ts`), which records what the box sends: the hub's
 * reading of the query is HSS2/HSS3 backend work that waits for SDS30
 * (specs/Hub-Synced-Session-Search.md), and the Playwright spec
 * `session-search-box.spec.ts` drives the same box on the real page.
 */

import { MetaProvider } from '@solidjs/meta';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { HomePageView } from '../HomePageView';
import { createHomePageVM, type HomePageVM } from '../home-page-vm';
import { createFixtureHomeApi } from '../../../stand-ins/home';
import type { HomeApi, HomeServices } from '../services';
import { HomeProblemError } from '../types';
import { createMockChangesApi } from '../../../stand-ins/changes';
import { createStandInWorkspaceSidebarServices } from '../../../stand-ins/sidebar';
import { createStandInSessionSearch } from '../../../stand-ins/session-search';
import type { SessionSearchParams } from '@agent-harbor/rest-client';

afterEach(() => cleanup());

function setup(
  opts: {
    conversationId?: string;
    api?: Partial<HomeApi>;
    changes?: HomeServices['changes'];
    notice?: string;
    search?: HomeServices['search'];
  } = {},
) {
  const api: HomeApi = { ...createFixtureHomeApi({ replyDelayMs: 0 }), ...opts.api };
  const navigate = vi.fn();
  const [conversationId, setConversationId] = createSignal(opts.conversationId);
  const services: HomeServices = {
    api,
    navigate,
    pollMs: 0,
    sidebar: createStandInWorkspaceSidebarServices({ tree: api, navigate }),
    models: () => ['claude-opus', 'gpt-5'],
    ...(opts.changes ? { changes: opts.changes } : {}),
    ...(opts.notice ? { notice: opts.notice } : {}),
    ...(opts.search ? { search: opts.search } : {}),
  };
  let vm!: HomePageVM;
  // Built inside `render`, under its owner, as a route builds it.
  render(() => {
    vm = createHomePageVM(services, { conversationId });
    return (
      <MetaProvider>
        <HomePageView vm={vm} />
      </MetaProvider>
    );
  });
  return { api, navigate, vm, setConversationId };
}

describe('the new-conversation page (WHOME-AREQ1)', () => {
  it('shows the tree, fleet heading with the normal composer, no initial fired list, and the fleet sidebar', async () => {
    setup();
    expect(await screen.findByTestId('left-sidebar')).toBeTruthy();
    const intro = screen.getByTestId('home-new-conversation');
    expect(intro.querySelector('h1')?.textContent).toBe('What should your fleet work on?');
    expect(screen.getByTestId('instructions-input')).toBeTruthy();
    // No inline "Send & stay" button on InstructionsCard (normal composer).
    expect(screen.queryByRole('button', { name: /send & stay/i })).toBeNull();
    // No empty "Sent from this page" section before any backgrounded task is fired.
    expect(screen.queryByTestId('home-fired')).toBeNull();
    // Right sidebar displays the live Fleet dashboard on the new-conversation page.
    expect(screen.getByTestId('home-fleet-sidebar')).toBeTruthy();
    expect(screen.queryByTestId('home-changes-sidebar')).toBeNull();
  });

  it('names no model or repository in the input (WHOME-AREQ4)', async () => {
    setup();
    await screen.findByTestId('instructions-input');
    expect(screen.queryByLabelText('Model selection')).toBeNull();
    expect(screen.queryByTestId('home-send-to-chip')).toBeNull();
  });

  it('lists conversations, then initiatives with per-campaign progress (WHOME-AREQ2)', async () => {
    setup();
    const tree = await screen.findByTestId('left-sidebar');
    await waitFor(() => expect(tree.querySelectorAll('[data-node="conversation"]').length).toBe(3));
    const groups = [...tree.querySelectorAll('[data-group]')].map(g =>
      g.getAttribute('data-group'),
    );
    expect(groups.slice(0, 2)).toEqual(['conversations', 'initiatives']);
    await waitFor(() =>
      expect(
        tree.querySelectorAll('[data-node="initiative"] [data-testid="initiative-progress-dot"]')
          .length,
      ).toBe(2),
    );
  });

  it('shows the first initiatives and the rest on request; a lone plan is not named twice', async () => {
    const many = Array.from({ length: 20 }, (_, n) => ({
      id: `agent-harbor:milestones/p${n}.milestones.org`,
      title: `Plan ${n}`,
      state: 'running' as const,
      undeliveredAreqs: 0,
      campaigns: [
        {
          id: `agent-harbor:milestones/p${n}.milestones.org`,
          title: `Plan ${n}`,
          repo: 'agent-harbor',
          planPath: `milestones/p${n}.milestones.org`,
          // Each on its own branch: plans on one branch share one row.
          branch: `plan-${n}`,
          state: 'running',
          milestonesCompleted: n,
          milestonesTotal: 20,
          currentMilestone: null,
          manager: null,
          sessionIds: [],
        },
      ],
    }));
    setup({ api: { listInitiatives: async () => many } });
    const tree = await screen.findByTestId('left-sidebar');
    await waitFor(() => expect(tree.querySelectorAll('[data-node="initiative"]').length).toBe(12));
    // A lone plan is one row: its title once, its progress as the row's pie dot.
    const first = tree.querySelector(
      '[data-node="initiative"][data-id="agent-harbor:milestones/p0.milestones.org"]',
    )!;
    expect(first.textContent!.split('plan-0').length - 1).toBe(1);
    expect(first.querySelectorAll('[data-testid="initiative-progress-dot"]')).toHaveLength(1);
    // The branch is the row's name (WHOME-AREQ2), the plan's title in the tooltip.
    expect(first.querySelector('[data-row-title]')!.textContent).toBe('plan-0');
    expect(first.querySelector('[data-row-title]')!.getAttribute('title')).toBe(
      'plan-0\nPlan: Plan 0',
    );
    expect(screen.getByTestId('home-tree-initiatives-all').textContent).toBe(
      'Show all 24 active branches',
    );
    fireEvent.click(screen.getByTestId('home-tree-initiatives-all'));
    // The 20 plans, and the fixture's plan-less branches (its sessions on `agents` among them) and directory.
    expect(tree.querySelectorAll('[data-node="initiative"]').length).toBe(24);
  });

  it("renders sessions as rows with the task page's TaskListItem spacing", async () => {
    setup();
    const tree = await screen.findByTestId('left-sidebar');
    const row = await waitFor(() => {
      const r = tree.querySelector('[data-node="session"][data-id="sess-typeahead"]');
      if (!r) throw new Error('no row yet');
      return r;
    });
    expect(row.className).toMatch(/\bpx-3\b/);
    // One 32 px row (LSB-38).
    expect(row.className).toMatch(/\bmin-h-8\b/);
    expect(row.className).toMatch(/\brounded-lg\b/);
  });

  it('draws progress as a pie in the status dot, with no fill or bar', async () => {
    setup();
    const tree = await screen.findByTestId('left-sidebar');
    const pct = (e: Element) => Math.round(Number(e.getAttribute('data-fraction')) * 100);
    const dot = await waitFor(() => {
      const d = tree.querySelector(
        '[data-block="initiative"][data-id="initiative:Manager UX"] [data-testid="initiative-progress-dot"]',
      );
      if (!d) throw new Error('no dot yet');
      return d;
    });
    // The pie counts deliverables (the operator, 2026-11-24): Manager UX has
    // 71/132 + 58/70 = 129/202 checked (9/19 + 12/16 = 21/35 milestones).
    expect(pct(dot)).toBe(64);
    expect(dot.querySelector('[data-testid="progress-dot-wedge"]')).not.toBeNull();
    expect(tree.querySelector('[data-testid="progress-fill"]')).toBeNull();
    expect(tree.querySelector('.milestone-progress-bar')).toBeNull();
    // The campaigns show under their initiative, with no chevron.
    const campaignDots = [
      ...tree.querySelectorAll(
        '[data-block="initiative"][data-id="initiative:Manager UX"] [data-testid="campaign-progress-dot"]',
      ),
    ];
    expect(campaignDots.map(pct)).toEqual([54, 83]);
    expect(campaignDots.map(d => d.getAttribute('data-tone'))).toEqual(['running', 'running']);
    expect(tree.querySelector('[data-testid="tree-toggle"]')).toBeNull();
  });

  it("maximizes the sidebar in place from its toggle's double click, and back, never navigating (WHOME-AREQ3)", async () => {
    const { navigate } = setup();
    const shell = await screen.findByTestId('home-page');
    const toggle = screen.getByTestId('task-details-left-sidebar-toggle');
    expect(shell.getAttribute('data-expanded')).toBeNull();
    expect(screen.queryByTestId('left-sidebar-fullscreen')).toBeNull();
    fireEvent.dblClick(toggle);
    expect(shell.getAttribute('data-expanded')).toBe('left');
    expect(toggle.hasAttribute('data-maximized')).toBe(true);
    // At the full width the rows are the dashboard's cards.
    await waitFor(() =>
      expect(
        screen.getByTestId('left-sidebar').querySelector('[data-testid="task-card"]'),
      ).toBeTruthy(),
    );
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(shell.getAttribute('data-expanded')).toBeNull();
    fireEvent.dblClick(toggle);
    // Maximized, a (keyboard) click restores the normal width.
    fireEvent.click(toggle);
    expect(shell.getAttribute('data-expanded')).toBeNull();
    expect(screen.getByTestId('task-details-task-list-panel')).toBeTruthy();
    expect(navigate).not.toHaveBeenCalled();
  });

  it('widens the sidebar from a double-click on its edge, without navigating', async () => {
    const { navigate } = setup();
    const shell = await screen.findByTestId('home-page');
    fireEvent.dblClick(screen.getByTestId('task-details-left-resize-handle'));
    expect(shell.getAttribute('data-expanded')).toBe('left');
    expect(navigate).not.toHaveBeenCalled();
  });

  it("maximizes the changes sidebar from its toggle's double click; then a click restores it, a double click hides it", async () => {
    setup();
    const shell = await screen.findByTestId('home-page');
    const toggle = screen.getByTestId('task-details-right-sidebar-toggle');
    expect(screen.queryByTestId('home-changes-fullscreen')).toBeNull();
    fireEvent.dblClick(toggle);
    expect(shell.getAttribute('data-expanded')).toBe('right');
    // A (keyboard) click, maximized, restores the normal width.
    fireEvent.click(toggle);
    expect(shell.getAttribute('data-expanded')).toBeNull();
    expect(screen.getByTestId('task-details-files-panel')).toBeTruthy();
    // A double click, maximized, hides it completely.
    fireEvent.dblClick(toggle);
    fireEvent.dblClick(toggle);
    expect(shell.getAttribute('data-expanded')).toBeNull();
    expect(screen.queryByTestId('task-details-files-panel')).toBeNull();
  });

  it('has resize handles between the columns', async () => {
    setup();
    expect(await screen.findByTestId('task-details-left-resize-handle')).toBeTruthy();
    expect(screen.getByTestId('task-details-right-resize-handle')).toBeTruthy();
  });

  it('starts a Manager conversation from the first message and opens it', async () => {
    const { navigate, api } = setup();
    const input = await screen.findByTestId('instructions-input');
    fireEvent.input(input, { target: { value: 'Plan the home page' } });
    fireEvent.click(screen.getByTestId('submit-button'));
    await waitFor(() => expect(navigate).toHaveBeenCalled());
    const path = navigate.mock.calls[0]![0] as string;
    expect(path).toMatch(/^\/c\//);
    const id = decodeURIComponent(path.slice(3));
    const detail = await api.getConversation(id);
    expect(detail.turns[0]).toMatchObject({ author: 'operator', text: 'Plan the home page' });
  });

  describe('rapid fire (WHOME-AREQ10)', () => {
    it('starts a conversation per Ctrl+Enter without leaving the page, each listed with a link', async () => {
      const { navigate, vm } = setup();
      const input = (await screen.findByTestId('instructions-input')) as HTMLTextAreaElement;
      for (const text of ['Fix the flaky test', 'Draft the release notes']) {
        fireEvent.input(input, { target: { value: text } });
        fireEvent.keyDown(input, { key: 'Enter', ctrlKey: true });
        expect(input.value).toBe('');
      }
      await waitFor(() => expect(screen.getAllByTestId('home-fired-link')).toHaveLength(2));
      expect(navigate).not.toHaveBeenCalled();
      const links = screen.getAllByTestId('home-fired-link') as HTMLAnchorElement[];
      expect(links[0]!.textContent).toBe('draft-the-release-notes');
      expect(links[0]!.getAttribute('title')).toBe('Draft the release notes');
      expect(links[0]!.getAttribute('href')).toMatch(/^\/c\//);
      fireEvent.click(links[1]!);
      expect(navigate).toHaveBeenCalledWith(links[1]!.getAttribute('href'));
      expect(vm.fired().every(f => f.state === 'started')).toBe(true);
    });

    it('sends and opens on plain Enter', async () => {
      const { navigate } = setup();
      const input = await screen.findByTestId('instructions-input');
      fireEvent.input(input, { target: { value: 'Open me' } });
      fireEvent.keyDown(input, { key: 'Enter' });
      await waitFor(() => expect(navigate).toHaveBeenCalled());
      expect(screen.queryByTestId('home-fired')).toBeNull();
    });

    it('shows a failure with its reason and retries it in place', async () => {
      let fail = true;
      const base = createFixtureHomeApi({ replyDelayMs: 0 });
      const { navigate } = setup({
        api: {
          startConversation: req =>
            fail
              ? Promise.reject(new Error('503 Service Unavailable'))
              : base.startConversation(req),
        },
      });
      const input = await screen.findByTestId('instructions-input');
      fireEvent.input(input, { target: { value: 'Will fail first' } });
      fireEvent.keyDown(input, { key: 'Enter', metaKey: true });
      const error = await screen.findByTestId('home-fired-error');
      expect(error.textContent).toContain('503 Service Unavailable');
      fail = false;
      fireEvent.click(screen.getByTestId('home-fired-retry'));
      await screen.findByTestId('home-fired-link');
      expect(navigate).not.toHaveBeenCalled();
    });

    // WHOME-AREQ10: a retry resends under its first attempt's Idempotency-Key, so
    // a first attempt that reached the server but lost its answer starts nothing
    // twice. Expected to fail until the rapid-fire path sends the key; the fix
    // flips it (issues/2026-11-30-a-rapid-fire-retry-resends-without-its-first-attempts-idempotency-key-or-options.org).
    it.fails("retries a failed message under its first attempt's idempotency key", async () => {
      let fail = true;
      const keys: (string | undefined)[] = [];
      const base = createFixtureHomeApi({ replyDelayMs: 0 });
      setup({
        api: {
          startConversation: req => {
            keys.push((req as { idempotencyKey?: string }).idempotencyKey);
            return fail
              ? Promise.reject(new Error('504 Gateway Timeout'))
              : base.startConversation(req);
          },
        },
      });
      const input = await screen.findByTestId('instructions-input');
      fireEvent.input(input, { target: { value: 'Sent once' } });
      fireEvent.keyDown(input, { key: 'Enter', metaKey: true });
      await screen.findByTestId('home-fired-error');
      fail = false;
      fireEvent.click(screen.getByTestId('home-fired-retry'));
      await screen.findByTestId('home-fired-link');
      expect(keys).toHaveLength(2);
      expect(keys[0], 'the first attempt carries an idempotency key').toBeTruthy();
      expect(keys[1]).toBe(keys[0]);
    });

    it('is a plain send in an open conversation', async () => {
      const { navigate } = setup({ conversationId: 'conv-areq-ledger' });
      const input = await screen.findByTestId('instructions-input');
      fireEvent.input(input, { target: { value: 'A reply' } });
      fireEvent.keyDown(input, { key: 'Enter', ctrlKey: true });
      await waitFor(() => expect(screen.getAllByText('A reply').length).toBeGreaterThan(0));
      expect(screen.queryByTestId('home-fired')).toBeNull();
      expect(navigate).not.toHaveBeenCalled();
    });
  });

  it('opens the Advanced Launch dialog with Send to from the settings icon', async () => {
    setup();
    fireEvent.click(await screen.findByTestId('options-button'));
    // One title on every entry point (the dashboard's cards, the task page).
    expect(await screen.findByRole('dialog', { name: 'Advanced Launch Options' })).toBeTruthy();
    const group = await screen.findByTestId('launch-send-to');
    expect(
      [...group.querySelectorAll('[role="radio"]')].map(o => o.getAttribute('data-testid')),
    ).toEqual([
      'launch-send-to-auto',
      'launch-send-to-manager',
      'launch-send-to-web-chat',
      'launch-send-to-coding-task',
    ]);
    fireEvent.click(screen.getByTestId('launch-send-to-manager'));
    expect(screen.getByTestId('launch-send-to-manager').getAttribute('aria-checked')).toBe('true');
    fireEvent.click(screen.getByTestId('launch-options-apply'));
    const chip = await screen.findByTestId('home-send-to-chip');
    expect(chip.textContent).toContain('Manager conversation');
    fireEvent.click(screen.getByTestId('home-send-to-clear'));
    expect(screen.queryByTestId('home-send-to-chip')).toBeNull();
  });

  it("shows the deployment's note (a demo ledger), and none by default", async () => {
    setup({ notice: 'Demo ledger: approvals write only local records.' });
    expect((await screen.findByTestId('home-deployment-note')).textContent).toContain(
      'Demo ledger',
    );
    cleanup();
    setup();
    await screen.findByTestId('left-sidebar');
    expect(screen.queryByTestId('home-deployment-note')).toBeNull();
  });

  it("is laid out in the task page's shell, whose toggles hide the tree and the changes", async () => {
    setup();
    expect(await screen.findByTestId('task-details-task-list-panel')).toBeTruthy();
    expect(screen.getByTestId('task-details-files-panel')).toBeTruthy();
    fireEvent.click(screen.getByTestId('task-details-left-sidebar-toggle'));
    expect(screen.queryByTestId('task-details-task-list-panel')).toBeNull();
    fireEvent.click(screen.getByTestId('task-details-right-sidebar-toggle'));
    expect(screen.queryByTestId('task-details-files-panel')).toBeNull();
    fireEvent.click(screen.getByTestId('task-details-left-sidebar-toggle'));
    expect(screen.getByTestId('task-details-task-list-panel')).toBeTruthy();
  });

  it('shows the tree loading until its reads settle, then says what is empty', async () => {
    let settle!: () => void;
    const gate = new Promise<void>(resolve => (settle = resolve));
    setup({
      api: {
        listConversations: async () => {
          await gate;
          return [];
        },
        listInitiatives: async () => [],
        listSessions: async () => [],
      },
    });
    expect((await screen.findAllByTestId('home-tree-loading')).length).toBe(2);
    settle();
    await waitFor(() => expect(screen.queryByTestId('home-tree-loading')).toBeNull());
    expect(screen.getByTestId('left-sidebar').textContent).toContain(
      'No conversations yet. Start one',
    );
  });

  it('stops showing the tree loading when the conversation list fails', async () => {
    setup({ api: { listConversations: () => Promise.reject(new Error('GET …: 500')) } });
    expect(await screen.findByRole('alert')).toBeTruthy();
    await waitFor(() => expect(screen.queryAllByTestId('home-tree-loading')).toHaveLength(0));
  });

  it('keeps the tree visible at every width, unlike the task page list', async () => {
    setup();
    const panel = await screen.findByTestId('task-details-task-list-panel');
    expect(panel.className).not.toMatch(/(^|\s)hidden(\s|$)/);
  });

  it('marks the right sidebar as Fleet on a new conversation and Changes inside a conversation', async () => {
    const { setConversationId } = setup();
    await screen.findByTestId('left-sidebar');
    expect(screen.getByRole('complementary', { name: 'Fleet' })).toBeTruthy();
    expect(
      screen.getByTestId('task-details-right-sidebar-toggle').getAttribute('aria-label'),
    ).toContain('Toggle the fleet sidebar');
    setConversationId('conv-areq-ledger');
    await waitFor(() =>
      expect(screen.getByRole('complementary', { name: 'Changes' })).toBeTruthy(),
    );
    expect(
      screen.getByTestId('task-details-right-sidebar-toggle').getAttribute('aria-label'),
    ).toContain('Toggle the changes sidebar');
  });
});

describe('a Manager conversation page (TDP-AREQ17)', () => {
  it('shows the turns as a chat and sends the next message to that conversation', async () => {
    const { api } = setup({ conversationId: 'conv-areq-ledger' });
    const chat = await screen.findByTestId('home-chat');
    await waitFor(() => expect(chat.querySelectorAll('[data-feed-row]').length).toBeGreaterThan(1));
    const before = (await api.getConversation('conv-areq-ledger')).turns.length;
    fireEvent.input(screen.getByTestId('instructions-input'), { target: { value: 'Approve it' } });
    fireEvent.click(screen.getByTestId('submit-button'));
    await waitFor(async () =>
      expect((await api.getConversation('conv-areq-ledger')).turns.length).toBeGreaterThan(before),
    );
    const server = await api.getConversation('conv-areq-ledger');
    expect(server.turns.some(t => t.author === 'operator' && t.text === 'Approve it')).toBe(true);
    // The server's turn replaces the pending one: the text is shown once.
    await waitFor(() =>
      expect(
        [...chat.querySelectorAll('[data-feed-row][data-author="self"]')].filter(e =>
          e.textContent?.includes('Approve it'),
        ),
      ).toHaveLength(1),
    );
  });

  it('links the live fork serving the current turn (TDP-AREQ17)', async () => {
    setup({ conversationId: 'conv-areq-ledger' });
    const link = await screen.findByTestId('home-live-fork');
    expect(link.getAttribute('href')).toBe('/tasks/fork-b7');
  });

  it('marks the open conversation selected in the tree', async () => {
    setup({ conversationId: 'conv-areq-ledger' });
    const tree = await screen.findByTestId('left-sidebar');
    await waitFor(() =>
      expect(
        tree
          .querySelector('[data-node="conversation"][data-id="conv-areq-ledger"] [data-row-title]')
          ?.getAttribute('aria-current'),
      ).toBe('page'),
    );
  });

  it('settles a conversation from its header, which sinks it below the active ones', async () => {
    setup({ conversationId: 'conv-release-0617' });
    fireEvent.click(await screen.findByTestId('home-conversation-settle'));
    const tree = screen.getByTestId('left-sidebar');
    await waitFor(() =>
      expect(
        tree
          .querySelector('[data-node="conversation"][data-id="conv-release-0617"]')
          ?.getAttribute('data-state'),
      ).toBe('settled'),
    );
    expect(await screen.findByTestId('home-conversation-reopen')).toBeTruthy();
  });

  it('says why a settle was refused while proposed AREQs wait (FM-AREQ46)', async () => {
    setup({ conversationId: 'conv-areq-ledger' });
    fireEvent.click(await screen.findByTestId('home-conversation-settle'));
    expect((await screen.findByRole('alert')).textContent).toContain('proposal:areq-ledger-in-tui');
    // The tree may still be loading when the refusal shows: wait for the row.
    await waitFor(() =>
      expect(
        screen
          .getByTestId('left-sidebar')
          .querySelector('[data-node="conversation"][data-id="conv-areq-ledger"]')
          ?.getAttribute('data-state'),
      ).toBe('active'),
    );
  });

  it('marks an unread conversation read when it is opened', async () => {
    const { api } = setup({ conversationId: 'conv-areq-ledger' });
    await waitFor(async () =>
      expect((await api.listConversations()).find(c => c.id === 'conv-areq-ledger')?.unread).toBe(
        false,
      ),
    );
  });
});

describe('robustness (review of increment 1)', () => {
  it('keeps the rows of the tree and the chat across a refresh', async () => {
    const { vm } = setup({ conversationId: 'conv-areq-ledger' });
    const tree = await screen.findByTestId('left-sidebar');
    const chat = screen.getByTestId('home-chat');
    await waitFor(() => expect(chat.querySelectorAll('[data-feed-row]').length).toBeGreaterThan(1));
    await waitFor(() =>
      expect(
        tree.querySelector('[data-node="conversation"][data-id="conv-areq-ledger"]'),
      ).toBeTruthy(),
    );
    const row = tree.querySelector('[data-node="conversation"][data-id="conv-areq-ledger"]');
    const turn = chat.querySelector('[data-feed-row][data-row-id="event:0"]');
    expect(row && turn).toBeTruthy();
    await vm.refresh();
    expect(tree.querySelector('[data-node="conversation"][data-id="conv-areq-ledger"]')).toBe(row);
    expect(chat.querySelector('[data-feed-row][data-row-id="event:0"]')).toBe(turn);
  });

  it('a failed send removes its pending turn and gives the text back', async () => {
    setup({
      conversationId: 'conv-areq-ledger',
      api: { postTurn: () => Promise.reject(new Error('POST failed: 500')) },
    });
    const chat = await screen.findByTestId('home-chat');
    await waitFor(() => expect(chat.querySelectorAll('[data-feed-row]').length).toBeGreaterThan(1));
    fireEvent.input(screen.getByTestId('instructions-input'), { target: { value: 'Lost?' } });
    fireEvent.click(screen.getByTestId('submit-button'));
    expect(await screen.findByRole('alert')).toHaveProperty('textContent', 'POST failed: 500');
    // No row of the feed says it (its polite announcer may still have read it out).
    expect(
      [...chat.querySelectorAll('[data-feed-row]')].some(row => row.textContent?.includes('Lost?')),
    ).toBe(false);
    expect(screen.queryByTestId('home-awaiting-reply')).toBeNull();
    await waitFor(() =>
      expect((screen.getByTestId('instructions-input') as HTMLTextAreaElement).value).toBe('Lost?'),
    );
  });

  it('a destination that is not wired yet keeps the typed text', async () => {
    const { navigate } = setup();
    fireEvent.click(await screen.findByTestId('options-button'));
    fireEvent.click(await screen.findByTestId('launch-send-to-web-chat'));
    fireEvent.click(screen.getByTestId('launch-options-apply'));
    fireEvent.input(screen.getByTestId('instructions-input'), { target: { value: 'Hello web' } });
    fireEvent.click(screen.getByTestId('submit-button'));
    expect((await screen.findByRole('status')).textContent).toContain('not wired yet');
    await waitFor(() =>
      expect((screen.getByTestId('instructions-input') as HTMLTextAreaElement).value).toBe(
        'Hello web',
      ),
    );
    expect(navigate).not.toHaveBeenCalled();
  });

  it('says an unknown conversation is not found', async () => {
    setup({ conversationId: 'conv-missing' });
    expect(await screen.findByTestId('home-conversation-missing')).toBeTruthy();
    expect(screen.queryByTestId('home-conversation-settle')).toBeNull();
    // Nothing to reply to: no composer; the way on is a new conversation.
    expect(screen.queryByTestId('home-instructions-host')).toBeNull();
    expect(screen.getByTestId('home-conversation-missing-new')).toBeTruthy();
  });

  it('switches to another conversation', async () => {
    const { setConversationId } = setup({ conversationId: 'conv-areq-ledger' });
    const chat = await screen.findByTestId('home-chat');
    await waitFor(() => expect(chat.textContent).toContain('level-triggered'));
    setConversationId('conv-release-0617');
    await waitFor(() => expect(chat.textContent).toContain('Keychain'));
    expect(chat.textContent).not.toContain('level-triggered');
  });

  it("shows the waiting AREQs of a server's 409 refusal", async () => {
    setup({
      conversationId: 'conv-release-0617',
      api: {
        settleConversation: () =>
          Promise.reject(
            new HomeProblemError('POST …/settle: 409', 409, {
              type: 'conversation-has-waiting',
              proposedAreqs: ['agent-harbor:FM-AREQ40'],
            }),
          ),
      },
    });
    fireEvent.click(await screen.findByTestId('home-conversation-settle'));
    expect((await screen.findByRole('alert')).textContent).toContain('agent-harbor:FM-AREQ40');
  });

  it('keeps a failed send out of the conversation switched to meanwhile', async () => {
    let fail!: (e: Error) => void;
    const { setConversationId } = setup({
      conversationId: 'conv-areq-ledger',
      api: { postTurn: () => new Promise((_, reject) => (fail = reject)) },
    });
    const chat = await screen.findByTestId('home-chat');
    await waitFor(() => expect(chat.querySelectorAll('[data-feed-row]').length).toBeGreaterThan(1));
    fireEvent.input(screen.getByTestId('instructions-input'), { target: { value: 'For A' } });
    fireEvent.click(screen.getByTestId('submit-button'));
    setConversationId('conv-release-0617');
    await waitFor(() => expect(chat.textContent).toContain('Keychain'));
    fail(new Error('POST failed: 500'));
    await new Promise(r => setTimeout(r, 0));
    expect(screen.queryByRole('alert')).toBeNull();
    expect((screen.getByTestId('instructions-input') as HTMLTextAreaElement).value).toBe('');
  });

  describe('the right sidebar (WHOME-AREQ6)', () => {
    it('shows the fleet sidebar on a new conversation and switches to the changes sidebar inside a conversation', async () => {
      const changes = createMockChangesApi();
      const managerChanges = vi.spyOn(changes, 'managerChanges');
      const { setConversationId } = setup({ changes });
      expect(await screen.findByTestId('home-fleet-sidebar')).toBeTruthy();
      expect(screen.queryByTestId('changes-sidebar')).toBeNull();
      setConversationId('conv-areq-ledger');
      const sidebar = await screen.findByTestId('changes-sidebar');
      expect(sidebar.getAttribute('data-scope')).toBe('manager');
      expect(screen.queryByTestId('home-fleet-sidebar')).toBeNull();
      expect(screen.queryByTestId('home-changes-placeholder')).toBeNull();
      await waitFor(() => expect(managerChanges).toHaveBeenCalledWith('conv-areq-ledger'));
    });
  });
});

describe('the shared shell (WHOME-AREQ7)', () => {
  it("has the task page's search box, whose hits open a conversation or a session", async () => {
    const sent: SessionSearchParams[] = [];
    const { navigate } = setup({
      conversationId: 'conv-areq-ledger',
      search: createStandInSessionSearch({ delayMs: 0, sent }),
    });
    const input = (await screen.findByTestId('session-search-input')) as HTMLInputElement;
    expect(input.placeholder).toBe('Search sessions, conversations… Type ? for help');
    input.focus();
    fireEvent.input(input, { target: { value: 'ledger' } });
    const results = await screen.findByTestId('session-search-results');
    // Free text reaches the hub's sessions and the tree's conversations.
    await waitFor(() => expect(sent).toEqual([{ q: 'ledger', limit: 20 }]));
    const conversation = await within(results).findByText(/ledger/i, {
      selector: '[data-kind="conversation"] [data-testid="search-hit-title"]',
    });
    expect(conversation.getAttribute('href')).toBe('/c/conv-areq-ledger');
    fireEvent.click(conversation);
    expect(navigate).toHaveBeenCalledWith('/c/conv-areq-ledger');
  });

  it('focuses its search box with Ctrl+K and with title: entered on Ctrl+Shift+K (HSS-AREQ9)', async () => {
    const sent: SessionSearchParams[] = [];
    setup({ search: createStandInSessionSearch({ delayMs: 0, sent }) });
    const input = (await screen.findByTestId('session-search-input')) as HTMLInputElement;
    fireEvent.keyDown(document.body, { key: 'k', ctrlKey: true });
    expect(document.activeElement).toBe(input);
    expect(input.value).toBe('');
    fireEvent.keyDown(document.body, { key: 'K', ctrlKey: true, shiftKey: true });
    expect(document.activeElement).toBe(input);
    expect(input.value).toBe('title:');
    // Not in the composer: its keys are its own.
    const composer = screen.getByTestId('instructions-input');
    composer.focus();
    fireEvent.keyDown(composer, { key: 'k', ctrlKey: true });
    expect(document.activeElement).toBe(composer);
    expect(sent).toEqual([]);
  });

  it('draws the turns with the agent activity feed and the input flush along the bottom', async () => {
    setup({ conversationId: 'conv-areq-ledger' });
    const chat = await screen.findByTestId('home-chat');
    await waitFor(() =>
      expect(chat.querySelectorAll('[data-activity-feed] [data-feed-row]').length).toBeGreaterThan(
        1,
      ),
    );
    // The operator's turns are the feed's own bubbles, the Manager's its agent prose.
    expect(chat.querySelector('[data-feed-row][data-author="self"]')).toBeTruthy();
    expect(chat.querySelector('[data-feed-row][data-author="agent"]')).toBeTruthy();
    // The fork that served a Manager turn is a chip under it, linking to the fork.
    const fork = chat.querySelector(
      '[data-feed-row][data-author="agent"] [data-testid="app-link-chip"]',
    );
    expect(fork?.getAttribute('href')).toMatch(/^\/tasks\//);
    expect(screen.getByTestId('home-instructions-host').className).toContain('border-t');
    // The top bar keeps the task page's top edge (the activity strip's room).
    expect(screen.getByTestId('home-top-bar-edge').getAttribute('data-placement')).toBe('top');
  });
});
