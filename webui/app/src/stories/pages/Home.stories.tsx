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

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';

import { HomePageView } from '../../pages/home/HomePageView';
import type { Initiative } from '../../pages/home/types';
import { createMockChangesApi } from '../../components/changes-sidebar/changes-mock';
import { page } from './home-page';

const meta = {
  title: 'Pages/Home',
  component: HomePageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof HomePageView>;

export default meta;
type Story = StoryObj<typeof meta>;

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
      history: [],
      changes: createMockChangesApi({ fixture: { areqs: [], branches: [], needsYou: [] } }),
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
        'Demo ledger: Approve, Reword and Reject write only local records; nothing is pushed.',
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
