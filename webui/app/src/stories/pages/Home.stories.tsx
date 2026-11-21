/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page (specs/WebUI-PRD.md § Home: the Conversation Page) over the
 * home fixture: the very View and ViewModel the `/home` and `/c/:id` routes
 * render (WTA-AREQ3/4), with navigation kept inside the story. One story per
 * state the operator reviews: a new and an open conversation, loading,
 * empty, a server error, a missing conversation, the mock banner, the
 * deployment note, a real workspace's number of active branches, and the changes
 * sidebar's placeholder. Every story injects the changes stand-in
 * (`changes-mock.ts`), a fake inbox (the top bar's ‹ Prev, bell and Next ›) and a fake
 * workspace switcher, as the /home demo shows them.
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';

import { AppFrame } from '../../components/layout/AppFrame';
import type { ChangesApi } from '../../components/changes-sidebar/changes-api';
import { createMockChangesApi } from '../../components/changes-sidebar/changes-mock';
import { createStandInWorkspaceSidebarServices } from '../../components/sidebar/stand-in';
import { createFixtureHomeApi } from '../../pages/home/fixture-api';
import { createHomePageVM } from '../../pages/home/home-page-vm';
import { HomePageView } from '../../pages/home/HomePageView';
import type { HomeApi } from '../../pages/home/services';
import type { Initiative } from '../../pages/home/types';
import { getAppMenuSections } from '../../lib/nav-registry';
import { StorybookProviders } from '../MockProviders';
import { FakeInboxProvider } from '../fixtures/inbox';
import { createFakeWorkspaceSwitcher } from '../fixtures/workspaces';
import { LOCAL_CAPABILITIES } from './task-details-mock-services';

const meta = {
  title: 'Pages/Home',
  component: HomePageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof HomePageView>;

export default meta;
type Story = StoryObj<typeof meta>;

interface PageOptions {
  conversationId?: string;
  api?: Partial<HomeApi>;
  mocked?: string[];
  notice?: string;
  /** `null`: no changes service (the placeholder); absent: the changes stand-in. */
  changes?: ChangesApi | null;
  /** The sidebar maximized at first; the toggles' double click maximizes and restores either one. */
  expanded?: 'left' | 'right';
}

/** The page over the fixture; following a conversation link stays in the story. */
function page(opts: PageOptions = {}) {
  const [conversationId, setConversationId] = createSignal(opts.conversationId);
  const navigate = (path: string) => {
    const match = /^\/c\/(.+)$/.exec(path);
    if (match) setConversationId(decodeURIComponent(match[1]!));
    else if (path === '/home' || path === '/') setConversationId(undefined);
  };
  // One fixture behind the page and its sidebar: a conversation started shows in the tree.
  const api = { ...createFixtureHomeApi(), ...opts.api };
  const vm = createHomePageVM(
    {
      api,
      mocked: () => opts.mocked ?? [],
      navigate,
      // The left sidebar's stand-in, the very one the task page's stories inject.
      sidebar: createStandInWorkspaceSidebarServices({
        tree: api,
        navigate,
        pollMs: 2_000,
        mocked: () => opts.mocked ?? [],
      }),
      pollMs: 2_000,
      models: () => ['claude-opus', 'gpt-5'],
      // The same menu the app's top bar shows, over the task page stories' capabilities.
      menuSections: () => getAppMenuSections(LOCAL_CAPABILITIES),
      ...(opts.notice ? { notice: opts.notice } : {}),
      // The right sidebar's stand-in: the Manager's branches, the ledger, their milestones.
      ...(opts.changes === null
        ? {}
        : { changes: opts.changes ?? createMockChangesApi({ latencyMs: 120 }) }),
      workspaceSwitcher: createFakeWorkspaceSwitcher(),
    },
    { conversationId, ...(opts.expanded ? { expanded: opts.expanded } : {}) },
  );
  return (
    <StorybookProviders>
      <FakeInboxProvider>
        <AppFrame>
          <HomePageView vm={vm} />
        </AppFrame>
      </FakeInboxProvider>
    </StorybookProviders>
  );
}

const never = <T,>() => new Promise<T>(() => {});
const failing = (status: number) => () =>
  Promise.reject(new Error(`GET /api/v1/manager/conversations: ${status}`));

/** `n` lone-plan initiatives, as a workspace whose plans name no `:initiative:` has. */
function manyInitiatives(n: number): Initiative[] {
  return Array.from({ length: n }, (_, i) => {
    const id = `agent-harbor:milestones/plan-${i}.milestones.org`;
    const total = 5 + (i % 15);
    return {
      id,
      title: `Plan ${i + 1}`,
      state: 'running',
      undeliveredAreqs: i % 4,
      campaigns: [
        {
          id,
          title: `Plan ${i + 1}`,
          repo: 'agent-harbor',
          planPath: `milestones/plan-${i}.milestones.org`,
          branch: `plan-${i}`,
          state: 'running',
          milestonesCompleted: i % total,
          milestonesTotal: total,
          currentMilestone: null,
          manager: null,
          sessionIds: [],
        },
      ],
    };
  });
}

/** The app's start page: a new conversation (WHOME-AREQ1). */
export const NewConversation: Story = { render: () => page() };

/**
 * The new conversation's Advanced Launch dialog, opened from the composer's
 * ≡ button (the design review's `popups` group).
 */
export const AdvancedLaunchOpen: Story = {
  render: () => page(),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await userEvent.click(await within(canvasElement).findByTestId('options-button'));
    await expect(
      await within(canvasElement.ownerDocument.body).findByTestId('launch-options-apply'),
    ).toBeVisible();
  },
};

/** A Manager conversation with turns from two forks (TDP-AREQ17). */
export const Conversation: Story = { render: () => page({ conversationId: 'conv-areq-ledger' }) };

/** A conversation the Manager started on an event, with a feedback request waiting. */
export const ConversationStartedByAnEvent: Story = {
  render: () => page({ conversationId: 'conv-release-0617' }),
};

/** Nothing read yet: every read is still pending. */
export const Loading: Story = {
  render: () =>
    page({
      api: {
        listConversations: never,
        listInitiatives: never,
        listSessions: never,
        getConversation: never,
      },
    }),
};

/** A new workspace: no conversations, branches or sessions. */
export const Empty: Story = {
  render: () =>
    page({
      api: {
        listConversations: async () => [],
        listInitiatives: async () => [],
        listSessions: async () => [],
      },
    }),
};

/** The server refuses the conversation list: the error shows, nothing is made up. */
export const ServerError: Story = {
  render: () => page({ api: { listConversations: failing(500) } }),
};

/** A link to a conversation that does not exist (any more). */
export const ConversationNotFound: Story = { render: () => page({ conversationId: 'conv-gone' }) };

/** Reads served by a fixture because the server lacks their route: the banner names them. */
export const MockBanner: Story = {
  render: () => page({ mocked: ['conversations', 'initiatives'] }),
};

/** A deployment's note, as the demo on ux-ledger's demo daemon shows it. */
export const DeploymentNote: Story = {
  render: () =>
    page({
      notice:
        "Demo ledger: ux-ledger's demo daemon. Approve, Reword and Reject write only that daemon's local records; nothing is pushed.",
    }),
};

/**
 * A real workspace's number of plans (286 on the demo daemon), each on its own
 * branch: 12 active branches show, then "Show all".
 */
export const ManyBranches: Story = {
  render: () => page({ api: { listInitiatives: async () => manyInitiatives(286) } }),
};

/** ux-changes' changes sidebar in the right column, over its own mock (WHOME-AREQ6). */
export const WithChangesSidebar: Story = {
  render: () => page({ conversationId: 'conv-areq-ledger' }),
};

/**
 * The left sidebar maximized, as a double click on its top-bar toggle leaves it:
 * a double click (or Shift+Enter) on the toggle restores it, a click hides it.
 */
export const LeftSidebarMaximized: Story = {
  render: () => page({ conversationId: 'conv-areq-ledger', expanded: 'left' }),
};

/** The changes sidebar maximized, from its toggle's double click. */
export const ChangesSidebarMaximized: Story = {
  render: () => page({ conversationId: 'conv-areq-ledger', expanded: 'right' }),
};

/** No changes sidebar supplied: the right column's placeholder. */
export const NoChangesSidebar: Story = {
  render: () => page({ conversationId: 'conv-areq-ledger', changes: null }),
};
