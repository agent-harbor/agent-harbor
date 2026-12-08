/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The left sidebar on its own (specs/WebUI-PRD.md, WHOME-AREQ2), in the width
 * the pages give it: the production `WorkspaceSidebar` driven by the
 * production `createWorkspaceSidebarVM` over its stand-in services
 * (`stand-ins/sidebar.ts`, WTA-AREQ10), the same ones the home page's and the task
 * page's stories inject. A story is a selection, a width, or what the
 * services answer.
 *
 * The widths show the progressive reflow (the operator's design, 2026-11-18):
 * rows at 320 px; the dashboard's session cards (and the same card frame for
 * conversations, branches and history) in two columns at 640, three at 960
 * and four at 1280. `InPage` and `FullScreen` put it in the pages' resizable
 * shell under a top bar with the sidebar toggle: drag its edge, double-click the
 * edge, or double-click the toggle (or Shift+Enter on it) to maximize it in
 * place. Maximized, Escape or the toggle's click restores its normal width,
 * and the toggle's double click hides it completely.
 *
 * `LiveLifecycle` plays session-lifecycle frames (OBS-M16) through the
 * stand-in feed, with no network: a session appears, runs and ends.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';

import type { SessionPriority } from '@agent-harbor/rest-client';

import { StorybookProviders } from '../../stories/MockProviders';
import { page as homePage } from '../../stories/pages/home-page';
import { createFixtureHomeApi } from '../../stand-ins/home';
import {
  createStandInLifecycle,
  createStandInWorkspaceSidebarServices,
  type StandInLifecycle,
} from '../../stand-ins/sidebar';
import { WorkspaceSidebar } from './WorkspaceSidebar';
import { createWorkspaceSidebarVM, type SidebarSelection } from './workspace-sidebar-vm';
import type { WorkspaceTreeApi } from './workspace-sidebar-services';

const meta = {
  title: 'Components/WorkspaceSidebar',
  component: WorkspaceSidebar,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof WorkspaceSidebar>;

export default meta;
type Story = StoryObj<typeof meta>;

/**
 * The one stand-in setup: the sidebar over the stand-in services, `width` px
 * wide (as a page's column), widened from the start when `expanded`. In a
 * page's resizable shell, the sidebar is the home page's (`homePage`).
 */
function sidebar(
  selection: SidebarSelection,
  options: {
    tree?: WorkspaceTreeApi;
    width?: number;
    expanded?: boolean;
    /** The inbox's effective priority of waiting sessions (orders Active branches). */
    inboxPriorities?: Record<string, SessionPriority>;
    /** Rows whose sub-tree starts collapsed. */
    collapsed?: string[];
    /** The History group starts open. */
    historyOpen?: boolean;
    /** The clock the rows read (the History rows' relative dates). */
    now?: number;
    /** The session-lifecycle feed's stand-in, which a story's play drives. */
    lifecycle?: StandInLifecycle;
  } = {},
) {
  const expanded = () => (options.expanded ? 'left' : null);
  const vm = createWorkspaceSidebarVM(
    createStandInWorkspaceSidebarServices({
      ...(options.tree ? { tree: options.tree } : {}),
      ...(options.inboxPriorities ? { inboxPriorities: options.inboxPriorities } : {}),
      ...(options.now !== undefined ? { now: () => options.now! } : {}),
      ...(options.lifecycle ? { lifecycle: options.lifecycle } : {}),
    }),
    {
      selection: () => selection,
      fullWidth: () => expanded() === 'left',
      ...(options.collapsed ? { initialCollapsed: options.collapsed } : {}),
    },
  );
  if (options.historyOpen) vm.toggleHistory();
  const width = options.width ?? 288;
  return (
    <StorybookProviders>
      <div
        class="@container flex h-screen flex-col border-r border-bdr-subtle bg-surface-overlay"
        style={{ width: `${width}px` }}
      >
        <WorkspaceSidebar vm={vm} />
      </div>
    </StorybookProviders>
  );
}

/** As the home page shows it: the open conversation highlighted. */
export const Default: Story = {
  render: () => sidebar({ kind: 'conversation', id: 'conv-areq-ledger' }),
};

/**
 * As the task page shows it, on a session nested in a campaign: every row is
 * its pie, its title and the number of its sub-sessions; a click on the
 * number collapses (or expands) the row's whole sub-tree.
 */
export const NestedSessionSelected: Story = {
  render: () => sidebar({ kind: 'session', id: 'sess-ux-ledger-explore' }),
};

/**
 * Active branches follow the inbox (the operator, 2026-11-19): `hub-https`
 * waits at urgent and `oauth2-refresh` at high, so they lead; then the
 * branches whose sessions wait at normal; then the rest by name. The order is
 * calm: it re-sorts at most once a minute, or when a priority class changes.
 */
export const InboxOrder: Story = {
  render: () =>
    sidebar(
      { kind: 'session', id: 'sess-hub-https' },
      { inboxPriorities: { 'sess-hub-https': 'urgent', 'session-detail': 'high' } },
    ),
};

/**
 * The Fleet and Campaign Manager campaign collapsed with its sub-tree, while
 * a session inside it is selected: the collapsed row is outlined as the
 * holder of the selection. Its count expands it again.
 */
export const CollapsedSubTree: Story = {
  render: () =>
    sidebar(
      { kind: 'session', id: 'sess-ux-ledger-explore' },
      {
        collapsed: [
          'initiative:Manager UX/agent-harbor:milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org',
        ],
      },
    ),
};

/**
 * The History group open (the operator, 2026-11-21): each row is the usual
 * pie, title and sub-session count, and ends with its last activity as a
 * short relative date (`3d`, `2w`); the full time is its tooltip. The clock
 * is pinned to 2026-11-21 12:00 UTC.
 */
export const History: Story = {
  render: () =>
    sidebar(
      { kind: 'new' },
      { historyOpen: true, now: Date.parse('2026-11-21T12:00:00Z'), width: 320 },
    ),
};

/** A new workspace: nothing yet. */
export const Empty: Story = {
  render: () =>
    sidebar(
      { kind: 'new' },
      {
        tree: {
          listConversations: async () => [],
          listInitiatives: async () => [],
          listSessions: async () => [],
        },
      },
    ),
};

/** 320 px: the rows. */
export const Width320: Story = {
  render: () => sidebar({ kind: 'session', id: 'sess-inbox' }, { width: 320 }),
};

/** 560 px: just under the card breakpoint, still rows (LSB-30). */
export const Width560: Story = {
  render: () => sidebar({ kind: 'session', id: 'sess-inbox' }, { width: 560 }),
};

/** 600 px: at the card breakpoint, the cards (LSB-30). */
export const Width600: Story = {
  render: () => sidebar({ kind: 'session', id: 'sess-inbox' }, { width: 600 }),
};

/** 640 px: the dashboard's session cards, two columns. */
export const Width640: Story = {
  render: () => sidebar({ kind: 'session', id: 'sess-inbox' }, { width: 640 }),
};

/** 960 px: three columns of cards. */
export const Width960: Story = {
  render: () => sidebar({ kind: 'session', id: 'sess-inbox' }, { width: 960 }),
};

/** 1280 px: four columns of cards. */
export const Width1280: Story = {
  render: () => sidebar({ kind: 'session', id: 'sess-inbox' }, { width: 1280 }),
};

/**
 * In the pages' resizable shell: drag the sidebar's edge to widen it (its rows
 * reflow into cards), double-click the edge, or double-click the top bar's toggle.
 */
export const InPage: Story = {
  render: () => homePage({ conversationId: 'conv-areq-ledger' }),
};

/** Maximized in place (Escape, or the toggle's double click, restores it). */
export const FullScreen: Story = {
  render: () => homePage({ conversationId: 'conv-areq-ledger', expanded: 'left' }),
};

/** A row's progress pie pressed: the progress popup (milestones) opens beside it. */
export const PiePopupOpen: Story = {
  ...Default,
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const [pie] = await canvas.findAllByRole('button', { name: / milestones$/ });
    await userEvent.click(pie!);
    await expect(
      await within(canvasElement.ownerDocument.body).findByTestId('task-progress-viewer'),
    ).toBeVisible();
  },
};

/** `?` typed in the history filter: the keys it understands (LSB-5). */
export const FilterKeyMenuOpen: Story = {
  render: () => sidebar({ kind: 'session', id: 'sess-inbox' }, { historyOpen: true }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.type(await canvas.findByTestId('sidebar-session-search-input'), '?');
    await expect(
      await within(canvasElement.ownerDocument.body).findByTestId('history-completion-popup'),
    ).toBeVisible();
  },
};

let live: StandInLifecycle | undefined;

/**
 * The sessions follow the session-lifecycle feed (OBS-M16): the play starts a
 * session on a new branch (its row appears once that one session is read),
 * moves it to running in place, and ends it, when it leaves Active Branches
 * for History. The stand-in feed answers with no network.
 */
export const LiveLifecycle: Story = {
  render: () => {
    live = createStandInLifecycle(createFixtureHomeApi());
    return sidebar({ kind: 'new' }, { lifecycle: live, historyOpen: true, width: 320 });
  },
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const feed = live!;
    const status = () =>
      canvasElement
        .querySelector('[data-node="session"][data-id="sess-live-sse"]')
        ?.getAttribute('data-status');
    await within(canvasElement).findAllByText('agents');
    feed.start({
      id: 'sess-live-sse',
      title: 'Follow the lifecycle feed',
      status: 'queued',
      inbox: 0,
      branch: 'sidebar-sse',
      repo: 'https://github.com/agent-harbor/agent-harbor.git',
    });
    await waitFor(() => expect(status()).toBe('queued'));
    feed.setStatus('sess-live-sse', 'running');
    await waitFor(() => expect(status()).toBe('running'));
    feed.setStatus('sess-live-sse', 'completed');
    await waitFor(() => expect(status()).toBe('completed'));
  },
};
