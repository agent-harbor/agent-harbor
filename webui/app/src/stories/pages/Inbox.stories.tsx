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
}

/** The page over the stand-in inbox; focus changes stay in the story. */
function page(opts: PageOptions = {}) {
  const [item, setItem] = createSignal(opts.item);
  const navigate = (path: string) => {
    const url = new URL(path, 'http://story.local');
    if (url.pathname === '/inbox') setItem(url.searchParams.get('item') ?? undefined);
  };
  const { sidebars, refreshMs, ...inbox } = opts;
  delete inbox.item;
  const services = createStandInInboxPageServices({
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
  render: () => page({ items: ITEMS, item: ITEMS[4]!.session.id }),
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
  render: () => page({ items: LONG, item: LONG[149]!.session.id }),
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
      item: ITEMS[3]!.session.id,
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
