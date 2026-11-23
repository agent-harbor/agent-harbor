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

import { AppFrame } from '../../components/layout/AppFrame';
import { createStandInWorkspaceSidebarServices } from '../../components/sidebar/stand-in';
import { createFixtureHomeApi } from '../../pages/home/fixture-api';
import { getAppMenuSections } from '../../lib/nav-registry';
import { createWorkspaceIndexPageVM } from '../../pages/workspace-index/workspace-index-page-vm';
import { WorkspaceIndexPageView } from '../../pages/workspace-index/WorkspaceIndexPageView';
import type { WorkspaceIndexApi } from '../../pages/workspace-index/services';
import { isWorkspaceIndexTab, type WorkspaceIndexTab } from '../../viewmodel/workspace-index-vm';
import { StorybookProviders } from '../MockProviders';
import { FakeInboxProvider } from '../fixtures/inbox';
import { AGENT_HARBOR_INDEX, standInWorkspaceIndexApi } from '../fixtures/workspace-index';
import { createFakeWorkspaceSwitcher } from '../fixtures/workspaces';
import { LOCAL_CAPABILITIES } from './task-details-mock-services';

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
    {
      api: { ...standInWorkspaceIndexApi(), ...opts.api },
      navigate,
      menuSections: () => getAppMenuSections(LOCAL_CAPABILITIES),
      workspaceSwitcher: createFakeWorkspaceSwitcher(),
      sidebar: createStandInWorkspaceSidebarServices({
        tree: createFixtureHomeApi(),
        navigate,
        pollMs: 0,
      }),
    },
    {
      workspaceId: () => opts.workspaceId ?? 'ws-agent-harbor',
      tab,
      item,
      ...(opts.sidebars ? { sidebars: opts.sidebars } : {}),
    },
  );
  return (
    <StorybookProviders>
      <FakeInboxProvider>
        <AppFrame>
          <WorkspaceIndexPageView vm={vm} />
        </AppFrame>
      </FakeInboxProvider>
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

/** The issues tab, opened from the selector's issues counter: the open issue's file in the right sidebar. */
export const Issues: Story = { render: () => page({ tab: 'issues', item: newestOpenIssue }) };

/** The issues tab with nothing selected. */
export const IssuesNothingSelected: Story = { render: () => page({ tab: 'issues' }) };

/** The AREQs tab, opened from the selector's AREQs counter: a card with its spec section. */
export const Areqs: Story = { render: () => page({ tab: 'areqs', item: ownAreq }) };

/** A planned AREQ: the milestone that cites it. */
export const AreqPlanned: Story = {
  render: () => page({ tab: 'areqs', ...(plannedAreq ? { item: plannedAreq } : {}) }),
};

/** Both sidebars hidden: the cards in columns, the selected one's contents open under its row. */
export const IssuesGridAccordion: Story = {
  render: () =>
    page({ tab: 'issues', item: newestOpenIssue, sidebars: { left: false, right: false } }),
};

/** Both sidebars hidden on the AREQs tab. */
export const AreqsGridAccordion: Story = {
  render: () =>
    page({
      tab: 'areqs',
      ...(plannedAreq ? { item: plannedAreq } : {}),
      sidebars: { left: false, right: false },
    }),
};

/** The right sidebar hidden, the left one shown: one column, the accordion under the card. */
export const AreqsAccordionWithSessions: Story = {
  render: () => page({ tab: 'areqs', item: ownAreq, sidebars: { right: false } }),
};

/** The lists while they load. */
export const Loading: Story = {
  render: () => page({ tab: 'issues', api: { listIssues: never, listAreqs: never } }),
};

/** A workspace whose checkout the server does not host (409). */
export const NotHosted: Story = {
  render: () => page({ tab: 'areqs', workspaceId: 'ws-client-projects' }),
};
