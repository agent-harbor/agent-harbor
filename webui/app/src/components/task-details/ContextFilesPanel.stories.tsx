/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ContextFilesPanel.
 *
 * Shows the collapsible context files panel in various states:
 * empty, few files, many files, all reason types, agents_md only.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { ContextFilesPanel } from '@agent-harbor/webui-shared/components/task-details/ContextFilesPanel';
import type {
  ContextFilesGrouped,
  ContextFileInfo,
} from '@agent-harbor/webui-shared/viewmodel/context-files-vm';

function makeFile(path: string, reason: ContextFileInfo['reason']): ContextFileInfo {
  return { path, contentHash: `hash-${path}`, reason };
}

const emptyGrouped: ContextFilesGrouped = {
  agentsMd: [],
  referencedGuides: [],
  requested: [],
};

const fewFilesGrouped: ContextFilesGrouped = {
  agentsMd: [makeFile('AGENTS.md', 'agents_md')],
  referencedGuides: [],
  requested: [makeFile('specs/Auth.md', 'requested')],
};

const allReasonsGrouped: ContextFilesGrouped = {
  agentsMd: [makeFile('AGENTS.md', 'agents_md'), makeFile('CLAUDE.md', 'agents_md')],
  referencedGuides: [
    makeFile('docs/architecture.md', 'referenced_guide'),
    makeFile('docs/testing-guide.md', 'referenced_guide'),
  ],
  requested: [
    makeFile('specs/Auth.md', 'requested'),
    makeFile('specs/WebUI-PRD.md', 'requested'),
    makeFile('specs/Task-Executor-Integration.md', 'requested'),
  ],
};

const manyFilesGrouped: ContextFilesGrouped = {
  agentsMd: [
    makeFile('AGENTS.md', 'agents_md'),
    makeFile('CLAUDE.md', 'agents_md'),
    makeFile('.claude/MEMORY.md', 'agents_md'),
  ],
  referencedGuides: [
    makeFile('docs/architecture.md', 'referenced_guide'),
    makeFile('docs/testing-guide.md', 'referenced_guide'),
    makeFile('docs/deployment.md', 'referenced_guide'),
    makeFile('docs/contributors/how-to-add-webui-features.md', 'referenced_guide'),
    makeFile('docs/contributors/rest-api-patterns.md', 'referenced_guide'),
  ],
  requested: [
    makeFile('specs/Auth.md', 'requested'),
    makeFile('specs/WebUI-PRD.md', 'requested'),
    makeFile('specs/Task-Executor-Integration.md', 'requested'),
    makeFile('specs/Mock-Server-Design.md', 'requested'),
    makeFile('specs/Milestone-Files.md', 'requested'),
    makeFile('specs/Context-Files.md', 'requested'),
    makeFile('specs/Semantic-Search.md', 'requested'),
  ],
};

const agentsMdOnlyGrouped: ContextFilesGrouped = {
  agentsMd: [makeFile('AGENTS.md', 'agents_md'), makeFile('CLAUDE.md', 'agents_md')],
  referencedGuides: [],
  requested: [],
};

function totalOf(g: ContextFilesGrouped): number {
  return g.agentsMd.length + g.referencedGuides.length + g.requested.length;
}

export default {
  title: 'Components/TaskDetails/ContextFilesPanel',
  component: ContextFilesPanel,
  parameters: {
    layout: 'centered',
  },
  decorators: [
    (Story: () => any) => (
      <div class="w-[420px] bg-surface-page">
        <Story />
      </div>
    ),
  ],
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof ContextFilesPanel>;

type Story = StoryObj<typeof ContextFilesPanel>;

/** No context files loaded. */
export const Empty: Story = {
  args: {
    grouped: emptyGrouped,
    totalCount: 0,
    initialExpanded: true,
  },
};

/** A couple of files from different reasons. */
export const FewFiles: Story = {
  args: {
    grouped: fewFilesGrouped,
    totalCount: totalOf(fewFilesGrouped),
    initialExpanded: true,
  },
};

/** 15 files across all three reason groups. */
export const ManyFiles: Story = {
  args: {
    grouped: manyFilesGrouped,
    totalCount: totalOf(manyFilesGrouped),
    initialExpanded: true,
  },
};

/** Files from all three reason types. */
export const AllReasonTypes: Story = {
  args: {
    grouped: allReasonsGrouped,
    totalCount: totalOf(allReasonsGrouped),
    initialExpanded: true,
  },
};

/** Only agents_md files, no guides or requested. */
export const AgentsMdOnly: Story = {
  args: {
    grouped: agentsMdOnlyGrouped,
    totalCount: totalOf(agentsMdOnlyGrouped),
    initialExpanded: true,
  },
};
