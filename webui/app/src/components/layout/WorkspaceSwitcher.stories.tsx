/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for WorkspaceSwitcher.
 *
 * These stories render WorkspaceSwitcher directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the workspace switcher.
 *
 * States covered:
 * - Default: single workspace (no dropdown needed)
 * - MultipleWorkspaces: 3 workspaces with one current
 * - CreateNew: with create workspace option visible
 * - WithTemplatePicker: "Create Workspace" opens the template picker modal
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { Workspace } from '@agent-harbor/rest-client';
import { templateCatalog } from '~/test/fixtures/org-chart';
import { WorkspaceSwitcher } from './WorkspaceSwitcher';

// =============================================================================
// Fixtures
// =============================================================================

const agentHarbor: Workspace = {
  id: 'ws-1',
  name: 'Agent Harbor',
  slug: 'agent-harbor',
  repoCount: 5,
  createdAt: '2026-01-15T09:00:00Z',
  isDefault: true,
};

const clientProjects: Workspace = {
  id: 'ws-2',
  name: 'Client Projects',
  slug: 'client-projects',
  repoCount: 3,
  createdAt: '2026-02-20T14:30:00Z',
  isDefault: false,
};

const openSource: Workspace = {
  id: 'ws-3',
  name: 'Open Source',
  slug: 'open-source',
  repoCount: 8,
  createdAt: '2026-03-05T11:00:00Z',
  isDefault: false,
};

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/WorkspaceSwitcher',
  component: WorkspaceSwitcher,

  decorators: [
    (Story: () => any) => (
      <div class="p-4 bg-surface-page min-h-[300px]">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'padded',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: '#030712' },
      },
    },
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof WorkspaceSwitcher>;

type Story = StoryObj<typeof WorkspaceSwitcher>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Single workspace -- no dropdown needed.
 * Shows workspace name with initials avatar but no chevron.
 */
export const Default: Story = {
  args: {
    workspaces: [agentHarbor],
    currentWorkspace: agentHarbor,
  },
};

/**
 * Multiple workspaces with one currently selected.
 * Dropdown shows all workspaces sorted: default first, then alphabetical.
 */
export const MultipleWorkspaces: Story = {
  args: {
    workspaces: [agentHarbor, clientProjects, openSource],
    currentWorkspace: agentHarbor,
    onSwitch: workspace => console.log('Switch to:', workspace.name),
  },
};

/**
 * Multiple workspaces with the create workspace action available.
 * Shows "Create Workspace" option at the bottom of the dropdown.
 */
export const CreateNew: Story = {
  args: {
    workspaces: [agentHarbor, clientProjects, openSource],
    currentWorkspace: agentHarbor,
    onSwitch: workspace => console.log('Switch to:', workspace.name),
    onCreate: () => console.log('Create workspace clicked'),
  },
};

/**
 * Dropdown open state showing all workspaces.
 * Uses a play function to programmatically click the trigger after mount.
 */
export const DropdownOpen: Story = {
  args: {
    workspaces: [agentHarbor, clientProjects, openSource],
    currentWorkspace: agentHarbor,
    onSwitch: workspace => console.log('Switch to:', workspace.name),
    onCreate: () => console.log('Create workspace clicked'),
  },
  decorators: [
    (Story: () => any) => {
      setTimeout(() => {
        const trigger = document.querySelector<HTMLButtonElement>('[aria-haspopup="listbox"]');
        trigger?.click();
      }, 100);
      return <Story />;
    },
  ],
};

/**
 * With the Workspace Template Picker wired in: "Create Workspace" opens the
 * New Workspace modal (Department-Owner and Zero-Human template cards, a
 * Dry-run preview tab) instead of calling `onCreate`.
 */
export const WithTemplatePicker: Story = {
  args: {
    workspaces: [agentHarbor, clientProjects],
    currentWorkspace: agentHarbor,
    templatePicker: {
      loadTemplates: async () => templateCatalog(),
      onSubmit: async request => ({
        workspaceId: 'ws_01JNEW',
        notice: `Workspace "${request.name}" was created.`,
      }),
    },
  },
};
