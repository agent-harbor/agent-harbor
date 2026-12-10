/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The workspace index's browse page (specs/Workspace-Index.md, WSIX-AREQ4)
 * over this repository's own issues and AREQs, as
 * `scripts/generate-workspace-index-fixture.ts` computes them: the very View
 * and ViewModel the `/workspaces/:id/issues|areqs` route renders, with
 * navigation (tabs, selection) kept inside the story. The left sidebar is the
 * task page's stand-in, as on the home stories; its tree feeds the global search.
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';

import { createStandInWorkspaceSidebarServices } from '../../stand-ins/sidebar';
import { createFixtureHomeApi } from '../../stand-ins/home';
import { createStandInSessionSearch } from '../../stand-ins/session-search';
import { getAppMenuSections } from '../../lib/nav-registry';
import { createWorkspaceIndexPageVM } from '../../pages/workspace-index/workspace-index-page-vm';
import { WorkspaceIndexPageView } from '../../pages/workspace-index/WorkspaceIndexPageView';
import type { WorkspaceIndexApi } from '../../pages/workspace-index/services';
import { isWorkspaceIndexTab, type WorkspaceIndexTab } from '../../viewmodel/workspace-index-vm';
import { standInServices } from '../../stand-ins';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';
import { AGENT_HARBOR_INDEX, standInWorkspaceIndexApi } from '../../stand-ins/workspace-index';
import { STORY_WORKSPACES, createFakeWorkspaceSwitcher } from '../../stand-ins/workspaces';
import { LOCAL_CAPABILITIES } from '../../stand-ins/capabilities';

const meta = {
  title: 'Pages/Workspace Index',
  component: WorkspaceIndexPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof WorkspaceIndexPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

interface PageOptions {
  tab: WorkspaceIndexTab;
  item?: string;
  workspaceId?: string;
  api?: Partial<WorkspaceIndexApi>;
  /** The sidebars shown at first; default both. */
  sidebars?: { left?: boolean; right?: boolean };
}

/** The page over the generated data; tab and selection changes stay in the story. */
function page(opts: PageOptions) {
  const [tab, setTab] = createSignal<WorkspaceIndexTab>(opts.tab);
  const [item, setItem] = createSignal(opts.item);
  const navigate = (path: string) => {
    const url = new URL(path, 'http://story.local');
    const segment = url.pathname.split('/').pop();
    if (isWorkspaceIndexTab(segment)) setTab(segment);
    setItem(url.searchParams.get('item') ?? undefined);
  };
  const vm = createWorkspaceIndexPageVM(
    standInServices({
      api: { ...standInWorkspaceIndexApi(), ...opts.api },
      navigate,
      menuSections: () => getAppMenuSections(LOCAL_CAPABILITIES),
      // The selection stays agent-harbor on every story; the crumb names the
      // page's own workspace, so a story of another workspace's page shows the
      // two differing (WSI-47, WSIX-AREQ8).
      workspaceSwitcher: createFakeWorkspaceSwitcher({
        current: STORY_WORKSPACES.find(w => w.id === 'ws-agent-harbor')!,
      }),
      sidebar: createStandInWorkspaceSidebarServices({
        tree: createFixtureHomeApi(),
        navigate,
        pollMs: 0,
      }),
      // The top bar search box: the stand-in session index (HSS4).
      search: createStandInSessionSearch(),
    }),
    {
      workspaceId: () => opts.workspaceId ?? 'ws-agent-harbor',
      tab,
      item,
      ...(opts.sidebars ? { sidebars: opts.sidebars } : {}),
    },
  );
  return (
    <StorybookProviders>
      <AppPageFrame navbar={false}>
        <WorkspaceIndexPageView vm={vm} />
      </AppPageFrame>
    </StorybookProviders>
  );
}

const newestOpenIssue = AGENT_HARBOR_INDEX.issues.find(i => i.status === 'open')!.name;
const ownAreq =
  AGENT_HARBOR_INDEX.areqs.find(a => a.id === 'WSIX-AREQ1')?.id ?? AGENT_HARBOR_INDEX.areqs[0]!.id;
const plannedAreq = AGENT_HARBOR_INDEX.areqs.find(
  a => a.status === 'planned' && a.milestones.length > 0,
)?.id;

const never = <T,>() => new Promise<T>(() => {});

/**
 * A linked item (`?item=`) is brought into view once the list has loaded and
 * laid out (WSI-28): wait for the selected card to sit whole in the list's
 * scroll area.
 */
const selectedCardInView = async ({ canvasElement }: { canvasElement: HTMLElement }) => {
  const list = await within(canvasElement).findByTestId('workspace-index-list');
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

/** The issues tab, opened from the selector's issues counter: the open issue's file in the right sidebar. */
export const Issues: Story = {
  render: () => page({ tab: 'issues', item: newestOpenIssue }),
  play: selectedCardInView,
};

/** The issues tab with nothing selected. */
export const IssuesNothingSelected: Story = { render: () => page({ tab: 'issues' }) };

/** The AREQs tab, opened from the selector's AREQs counter: a card with its spec section. */
export const Areqs: Story = {
  render: () => page({ tab: 'areqs', item: ownAreq }),
  play: selectedCardInView,
};

/** A planned AREQ: the milestone that cites it. */
export const AreqPlanned: Story = {
  render: () => page({ tab: 'areqs', ...(plannedAreq ? { item: plannedAreq } : {}) }),
  play: selectedCardInView,
};

/** Both sidebars hidden: the cards in as many columns as fit, the selected one marked. */
export const IssuesGrid: Story = {
  render: () =>
    page({ tab: 'issues', item: newestOpenIssue, sidebars: { left: false, right: false } }),
};

/** Both sidebars hidden on the AREQs tab. */
export const AreqsGrid: Story = {
  render: () =>
    page({
      tab: 'areqs',
      ...(plannedAreq ? { item: plannedAreq } : {}),
      sidebars: { left: false, right: false },
    }),
};

/**
 * The grid with both sidebars hidden: a click on a card opens the right
 * sidebar with its contents (the operator, 2026-11-24: "I've changed my mind
 * regarding the behavior of clicking an issue or AREQ while the sidebar is
 * collapsed. This should just open the sidebar").
 */
export const GridClickOpensSidebar: Story = {
  render: () => page({ tab: 'issues', sidebars: { left: false, right: false } }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const cards = await canvas.findAllByTestId('workspace-index-row');
    expect(canvas.queryByTestId('workspace-index-detail')).toBeNull();
    await userEvent.click(cards[1]!);
    const sidebar = await canvas.findByTestId('workspace-index-detail');
    await waitFor(() =>
      expect(within(sidebar).getByTestId('workspace-index-issue-detail')).toBeVisible(),
    );
    expect(cards[1]!.getAttribute('aria-selected')).toBe('true');
  },
};

/**
 * The right sidebar hidden, the left one shown: Enter on the selected card
 * (here moved to with `j`) opens the sidebar with it, as a click does.
 */
export const AreqsEnterOpensSidebar: Story = {
  render: () => page({ tab: 'areqs', sidebars: { right: false } }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await canvas.findAllByTestId('workspace-index-row');
    expect(canvas.queryByTestId('workspace-index-detail')).toBeNull();
    canvas.getByTestId('workspace-index-list').focus();
    await userEvent.keyboard('j');
    await userEvent.keyboard('{Enter}');
    const sidebar = await canvas.findByTestId('workspace-index-detail');
    await waitFor(() =>
      expect(within(sidebar).getByTestId('workspace-index-areq-detail')).toBeVisible(),
    );
  },
};

/** The lists while they load. */
export const Loading: Story = {
  render: () => page({ tab: 'issues', api: { listIssues: never, listAreqs: never } }),
};

/** A workspace whose checkout the server does not host (409). */
export const NotHosted: Story = {
  render: () => page({ tab: 'areqs', workspaceId: 'ws-client-projects' }),
};

/** Replaces the page's filter (its default status terms) with `text`. */
function typeInFilter(text: string) {
  return async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await canvas.findByTestId('workspace-index-list');
    const input = await canvas.findByTestId('workspace-index-filter-input');
    await userEvent.clear(input);
    await userEvent.type(input, text);
  };
}

/** The workspace switcher opened on the index page itself, its rows with their counters (WSI-48, WSI-52). */
export const WorkspaceSwitcherOpen: Story = {
  render: () => page({ tab: 'issues' }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await userEvent.click(await within(canvasElement).findByTestId('workspace-switcher-trigger'));
    await within(canvasElement.ownerDocument.body).findByTestId('workspace-switcher-popup');
  },
};

/** `?` typed in the filter box: the keys this page serves (WSI-10). */
export const FilterKeyMenuOpen: Story = {
  render: () => page({ tab: 'issues' }),
  play: typeInFilter('?'),
};

/** A filter matching nothing, with Reset (WSI-43). */
export const NoMatch: Story = {
  render: () => page({ tab: 'issues' }),
  play: async (context: { canvasElement: HTMLElement }) => {
    await typeInFilter('zqxjvw')(context);
    await within(context.canvasElement).findByText(/No issue matches/);
  },
};

/** The issues tab filtered to `!nonconforming`: cards with their `:status:` text (WSI-17). */
export const Nonconforming: Story = {
  render: () => page({ tab: 'issues' }),
  play: typeInFilter('!nonconforming'),
};

/** A workspace with no issue files (WSI-44). */
export const EmptyWorkspace: Story = {
  render: () =>
    page({
      tab: 'issues',
      api: {
        listIssues: async id => ({
          ...(await standInWorkspaceIndexApi().listIssues(id)),
          items: [],
        }),
      },
    }),
};

/** A listing the server cut short: the truncated notice (WSI-13). */
export const Truncated: Story = {
  render: () =>
    page({
      tab: 'issues',
      api: {
        listIssues: async id => ({
          ...(await standInWorkspaceIndexApi().listIssues(id)),
          truncated: true,
        }),
      },
    }),
};

/** A selected item whose file could not be read (WSI-35). */
export const DetailError: Story = {
  render: () =>
    page({
      tab: 'issues',
      item: newestOpenIssue,
      api: {
        getIssue: async (_id, name) => {
          throw new Error(`${name} is not valid UTF-8`);
        },
      },
    }),
};

/** The keyboard: `/` to the filter, Escape back, `j` `j` and ↓ move the selection (WSI-29). */
export const KeyboardFocus: Story = {
  render: () => page({ tab: 'issues' }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await within(canvasElement).findByTestId('workspace-index-list');
    await userEvent.keyboard('/');
    await userEvent.keyboard('{Escape}');
    await userEvent.keyboard('jj{ArrowDown}');
  },
};

/** A 390 px phone: both sidebars hidden by default (WSI-30). */
export const NarrowPhone: Story = {
  render: () => page({ tab: 'issues' }),
  globals: { viewport: { value: 'mobile1', isRotated: false } },
};
