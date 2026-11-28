/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ModelsDropdown — model/agent selector with
 * instance counters and arena modes.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';
import { ModelsDropdown } from '@agent-harbor/webui-shared/components/common/ModelsDropdown';
import { mockAvailableModels } from '../../stories/fixtures/task-details';

export default {
  title: 'Common/ModelsDropdown',
  component: ModelsDropdown,
  decorators: [
    (Story: () => any) => (
      <div class="w-[500px] p-8 bg-surface-page min-h-[400px]">
        <Story />
      </div>
    ),
  ],
  parameters: { layout: 'centered' },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof ModelsDropdown>;

type Story = StoryObj<typeof ModelsDropdown>;

/** Default — no models selected. */
export const Default: Story = {
  args: {
    availableModels: mockAvailableModels,
    onSelectionChange: models => console.log('Selection:', models),
  },
  // Open: the list under the trigger (the design review's popups group).
  play: async ({ canvasElement }) => {
    const toggle = await within(canvasElement).findByRole('button', { name: 'Open model list' });
    await userEvent.click(toggle);
    await expect(await within(canvasElement).findByRole('listbox')).toBeVisible();
  },
};

/** Single model selected. */
export const SingleModel: Story = {
  args: {
    availableModels: mockAvailableModels,
    selectedModels: [{ model: 'Claude Opus 4.6', count: 1 }],
    onSelectionChange: models => console.log('Selection:', models),
  },
};

/** Multiple models with instance counts. */
export const MultipleModels: Story = {
  args: {
    availableModels: mockAvailableModels,
    selectedModels: [
      { model: 'Claude Opus 4.6', count: 2 },
      { model: 'GPT-4o', count: 1 },
    ],
    onSelectionChange: models => console.log('Selection:', models),
  },
};

/** Arena mode selected (mutually exclusive with models). */
export const ArenaMode: Story = {
  args: {
    availableModels: mockAvailableModels,
    selectedModels: [{ model: '⚔ Arena: Balanced', count: 2 }],
    onSelectionChange: models => console.log('Selection:', models),
  },
  // Open, so the arena entries of the list show (arena-leaderboard.md).
  play: async ({ canvasElement }) => {
    const toggle = await within(canvasElement).findByRole('button', { name: 'Open model list' });
    await userEvent.click(toggle);
    await expect(await within(canvasElement).findByRole('listbox')).toBeVisible();
  },
};

/** Compact mode (for InstructionsCard action bar). */
export const Compact: Story = {
  decorators: [
    (Story: () => any) => (
      <div class="w-[300px] p-8 bg-surface-page min-h-[400px]">
        <Story />
      </div>
    ),
  ],
  args: {
    availableModels: mockAvailableModels,
    selectedModels: [{ model: 'Claude Opus 4.6', count: 1 }],
    onSelectionChange: models => console.log('Selection:', models),
    compact: true,
  },
};

/** Compact with arena mode. */
export const CompactArena: Story = {
  decorators: [
    (Story: () => any) => (
      <div class="w-[300px] p-8 bg-surface-page min-h-[400px]">
        <Story />
      </div>
    ),
  ],
  args: {
    availableModels: mockAvailableModels,
    selectedModels: [{ model: '⚔ Arena: High Effort', count: 2 }],
    onSelectionChange: models => console.log('Selection:', models),
    compact: true,
  },
};

/** Empty — no models available. */
export const Empty: Story = {
  args: {
    availableModels: [],
    onSelectionChange: models => console.log('Selection:', models),
  },
};
