/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The left sidebar on its own (specs/WebUI-PRD.md, WHOME-AREQ2), in the width
 * the pages give it: the production `WorkspaceSidebar` driven by the
 * production `createWorkspaceSidebarVM` over its stand-in services
 * (`stand-in.ts`, WTA-AREQ10), the same ones the home page's and the task
 * page's stories inject. A story is a selection, or what the services answer.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { StorybookProviders } from '../../stories/MockProviders';
import { createStandInWorkspaceSidebarServices } from './stand-in';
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

function sidebar(selection: SidebarSelection, tree?: WorkspaceTreeApi) {
  return (
    <StorybookProviders>
      <div class="@container flex h-screen w-72 flex-col border-r border-bdr-subtle bg-surface-overlay">
        <WorkspaceSidebar
          vm={createWorkspaceSidebarVM(
            createStandInWorkspaceSidebarServices(tree ? { tree } : {}),
            { selection: () => selection },
          )}
        />
      </div>
    </StorybookProviders>
  );
}

/** As the home page shows it: the open conversation highlighted. */
export const Default: Story = {
  render: () => sidebar({ kind: 'conversation', id: 'conv-areq-ledger' }),
};

/**
 * As the task page shows it, on a session nested in a campaign: the campaign
 * and its initiative show they hold it until its count pill opens the tree.
 */
export const NestedSessionSelected: Story = {
  render: () => sidebar({ kind: 'session', id: 'sess-ux-ledger-explore' }),
};

/** A new workspace: nothing yet. */
export const Empty: Story = {
  render: () =>
    sidebar(
      { kind: 'new' },
      {
        listConversations: async () => [],
        listInitiatives: async () => [],
        listSessions: async () => [],
      },
    ),
};
