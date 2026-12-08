/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox page, `/inbox` (specs/WebUI-PRD.md, WINBOX-AREQ1): the very View
 * and ViewModel the route renders, over the stand-in inbox (no network), with
 * the focus (`?item=`) kept inside the story. The left sidebar is the task
 * page's stand-in, as on the workspace index stories; its tree feeds the
 * global search. The right sidebar's changes are the mock changes API.
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, waitFor, within } from 'storybook/test';

import { createStandInWorkspaceSidebarServices } from '../../stand-ins/sidebar';
import { createFixtureHomeApi } from '../../stand-ins/home';
import { getAppMenuSections } from '../../lib/nav-registry';
import { createInboxPageVM } from '../../pages/inbox/inbox-page-vm';
import { InboxPageView } from '../../pages/inbox/InboxPageView';
import { standInServices } from '../../stand-ins';
import {
  createStandInInboxPageServices,
  managerActiveInboxItems,
  storyInboxPageItems,
  type StandInInboxPageOptions,
} from '../../stand-ins/inbox';
import { createFakeWorkspaceSwitcher } from '../../stand-ins/workspaces';
import { LOCAL_CAPABILITIES } from '../../stand-ins/capabilities';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';

const meta = {
  title: 'Pages/Inbox',
  component: InboxPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof InboxPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

interface PageOptions extends Partial<Omit<StandInInboxPageOptions, 'sidebar' | 'navigate'>> {
  item?: string;
  /** The sidebars shown at first; default both. */
  sidebars?: { left?: boolean; right?: boolean };
  /** A refresh period other than the page's minute (the held-refresh story). */
  refreshMs?: number;
  /** The cards start collapsed (the viewer's remembered Collapse all). */
  collapsed?: boolean;
}

/** A storage of the story's own, so a story's toggle does not reach another story. */
const storyStorage = (collapsed: boolean) => {
  const values = new Map<string, string>(collapsed ? [['ah.inbox.cards', 'collapsed']] : []);
  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => void values.set(key, value),
  };
};

/** The page over the stand-in inbox; focus changes stay in the story. */
function page(opts: PageOptions = {}) {
  const [item, setItem] = createSignal(opts.item);
  const navigate = (path: string) => {
    const url = new URL(path, 'http://story.local');
    if (url.pathname === '/inbox') setItem(url.searchParams.get('item') ?? undefined);
  };
  const { sidebars, refreshMs, collapsed, ...inbox } = opts;
  delete inbox.item;
  const services = createStandInInboxPageServices({
    storage: storyStorage(collapsed ?? false),
    ...inbox,
    navigate,
    sidebar: createStandInWorkspaceSidebarServices({
      tree: createFixtureHomeApi(),
      navigate,
      pollMs: 0,
    }),
  });
  const vm = createInboxPageVM(
    standInServices({
      ...services,
      menuSections: () => getAppMenuSections(LOCAL_CAPABILITIES),
      workspaceSwitcher: createFakeWorkspaceSwitcher(),
    }),
    { item, ...(sidebars ? { sidebars } : {}), ...(refreshMs ? { refreshMs } : {}) },
  );
  return (
    <StorybookProviders>
      <AppPageFrame navbar={false}>
        <InboxPageView vm={vm} />
      </AppPageFrame>
    </StorybookProviders>
  );
}

const ITEMS = storyInboxPageItems(24);
const LONG = storyInboxPageItems(200);

/** The focused card sits whole in the list's scroll area (a link's `?item=` is centred). */
const focusedCardInView = async ({ canvasElement }: { canvasElement: HTMLElement }) => {
  const list = await within(canvasElement).findByTestId('inbox-page-list');
  await waitFor(
    () => {
      const card = list.querySelector<HTMLElement>('[aria-selected="true"]');
      expect(card).not.toBeNull();
      const view = list.parentElement!.getBoundingClientRect();
      const box = card!.getBoundingClientRect();
      expect(box.top).toBeGreaterThanOrEqual(view.top);
      expect(box.bottom).toBeLessThanOrEqual(view.bottom);
    },
    { timeout: 10000 },
  );
};

/** Two dozen waiting items in the server's order, nothing focused. */
export const Populated: Story = {
  render: () => page({ items: ITEMS }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await waitFor(() => expect(canvas.getAllByTestId('inbox-page-card')).toHaveLength(24));
  },
};

/** A focused item: its question, Open session and its session's changes in the right sidebar. */
export const FocusedItem: Story = {
  render: () => page({ items: ITEMS, item: ITEMS[4]!.session!.id }),
  play: async (context: { canvasElement: HTMLElement }) => {
    await focusedCardInView(context);
    await within(context.canvasElement).findByTestId('inbox-page-item');
  },
};

/** Nothing waits. */
export const Empty: Story = {
  render: () => page({ items: [] }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await within(canvasElement).findByTestId('inbox-page-empty');
  },
};

/** The first read still in flight: card-shaped skeletons. */
export const Loading: Story = {
  render: () => page({ pending: true }),
};

/** The inbox could not be read: why, and Retry. */
export const Failed: Story = {
  render: () => page({ fail: 'The hub did not answer (502 Bad Gateway).' }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await within(canvasElement).findByTestId('inbox-page-error');
  },
};

/** Two hundred items, the 150th focused from a link: the list scrolls to it. */
export const LongList: Story = {
  render: () => page({ items: LONG, item: LONG[149]!.session!.id }),
  play: focusedCardInView,
};

/**
 * A refresh held back: the second read brings a new item first and another
 * order; the cards stay put and the quiet control at the top offers them.
 */
export const RefreshHeld: Story = {
  render: () =>
    page({
      reads: [ITEMS.slice(1, 12), [ITEMS[0]!, ...ITEMS.slice(1, 12).reverse()]],
      item: ITEMS[3]!.session!.id,
      refreshMs: 300,
    }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const apply = await within(canvasElement).findByTestId(
      'inbox-page-apply',
      {},
      {
        timeout: 5000,
      },
    );
    await expect(apply.textContent).toBe('1 new · order changed');
  },
};

/** Both sidebars hidden: the cards in as many columns as fit. */
export const Grid: Story = {
  render: () => page({ items: ITEMS, sidebars: { left: false, right: false } }),
};

// -----------------------------------------------------------------------------
// The Manager-active inbox (WINBOX-AREQ2/3): the design target
// -----------------------------------------------------------------------------

const MANAGER = managerActiveInboxItems();
const ofKind = (kind: string, nth = 0) => MANAGER.filter(item => item.kind === kind)[nth]!;

/**
 * The design target: under an active Manager nearly every item is a
 * (reframed) question or an approval, answered in its card, top to bottom.
 */
export const ManagerActive: Story = {
  render: () => page({ item: MANAGER[0]!.session!.id }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await waitFor(() =>
      expect(canvas.getAllByTestId('inbox-page-card')).toHaveLength(MANAGER.length),
    );
    await canvas.findAllByTestId('inbox-card-body');
  },
};

/** Collapse all: every card is the bell list's row; a click expands one. */
export const Collapsed: Story = {
  render: () => page({ collapsed: true }),
};

/** Collapsed, with two cards expanded on their own. */
export const Mixed: Story = {
  render: () => page({ collapsed: true }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const cards = await waitFor(() => {
      const found = canvas.getAllByTestId('inbox-page-card');
      expect(found.length).toBeGreaterThan(3);
      return found;
    });
    cards[1]!.click();
    cards[3]!.click();
    await waitFor(() => expect(canvas.getAllByTestId('inbox-card-body')).toHaveLength(2));
  },
};

/** A permission gate approved in its card: "Answered", its slot kept until the next read. */
export const AnsweredPendingRefresh: Story = {
  render: () =>
    page({
      items: [ofKind('permission_gate'), ofKind('ended_turn'), ofKind('areq_approval')],
    }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const approve = await canvas.findByTestId('agent-question-approve', {}, { timeout: 5000 });
    approve.click();
    await canvas.findByTestId('inbox-card-answered');
  },
};

/** A question the Manager reframed: the reframed form, the agent's original under it. */
export const KindReframedQuestion: Story = {
  render: () => page({ items: [MANAGER[0]!] }),
};

/** A reframed question with related options: the matrix. */
export const KindRelatedOptions: Story = {
  render: () => page({ items: [MANAGER[2]!] }),
};

/** A question the Manager passed on, with its note. */
export const KindPassedOnQuestion: Story = {
  render: () => page({ items: [MANAGER[4]!] }),
};

/** A blocked question with choices. */
export const KindBlockedQuestion: Story = {
  render: () => page({ items: [MANAGER[6]!] }),
};

/** A permission gate: Approve / Reject. */
export const KindPermissionGate: Story = {
  render: () => page({ items: [ofKind('permission_gate')] }),
};

/** An async feedback request: the feedback form. */
export const KindAsyncFeedback: Story = {
  render: () => page({ items: [MANAGER[11]!] }),
};

/** An ended turn: the agent's last message, bounded, and the reply composer. */
export const KindEndedTurn: Story = {
  render: () => page({ items: [ofKind('ended_turn')] }),
};

/** An AREQ the Manager proposed: the changes sidebar's AREQ card. */
export const KindAreqApproval: Story = {
  render: () => page({ items: [ofKind('areq_approval')] }),
};

/** An outward step waiting on approval. */
export const KindApprovalRequest: Story = {
  render: () => page({ items: [ofKind('approval_request')] }),
};

/** A sudo gate. */
export const KindSecuritySudo: Story = {
  render: () => page({ items: [ofKind('security_approval', 0)] }),
};

/** An egress gate. */
export const KindSecurityEgress: Story = {
  render: () => page({ items: [ofKind('security_approval', 1)] }),
};

/** A command waiting on its terminal, handed to a person (AAH-AREQ5). */
export const KindInteractiveCommand: Story = {
  render: () => page({ items: [ofKind('interactive_command')] }),
};

/** A budget pause. */
export const KindBudget: Story = {
  render: () => page({ items: [ofKind('budget_approval_required')] }),
};

/** A login request. */
export const KindLogin: Story = {
  render: () => page({ items: [ofKind('login_request')] }),
};

const openPeek =
  (index: number) =>
  async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const cards = await waitFor(() => {
      const found = canvas.getAllByTestId('inbox-page-card');
      expect(found.length).toBeGreaterThan(index);
      return found;
    });
    within(cards[index]!).getByTestId('inbox-card-peek-toggle').click();
    await canvas.findByTestId('inbox-card-peek');
  };

/** A question's card with its session's latest activity open under it. */
export const PeekQuestion: Story = {
  render: () => page({ items: [MANAGER[0]!, MANAGER[1]!] }),
  play: openPeek(0),
};

/** An interactive command's card with its peek open. */
export const PeekInteractiveCommand: Story = {
  render: () => page({ items: [ofKind('interactive_command'), MANAGER[1]!] }),
  play: openPeek(0),
};
