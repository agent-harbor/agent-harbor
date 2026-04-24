/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for TaskPhaseIndicator.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { TaskPhaseIndicator } from './TaskPhaseIndicator';

export default {
  title: 'Common/TaskPhaseIndicator',
  component: TaskPhaseIndicator,

  decorators: [
    (Story: () => any) => (
      <div class="p-8 bg-surface-page">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'centered',
    backgrounds: { options: { dark: { name: 'dark', value: '#030712' } } },
  },

  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof TaskPhaseIndicator>;

type Story = StoryObj<typeof TaskPhaseIndicator>;

export const Research: Story = { args: { currentPhase: 'research' } };
export const Planning: Story = { args: { currentPhase: 'planning' } };
export const Implementation: Story = { args: { currentPhase: 'implementation' } };
export const Review: Story = { args: { currentPhase: 'review' } };
export const Complete: Story = { args: { currentPhase: 'complete' } };
export const Simple: Story = { args: { currentPhase: 'implementation', isSimple: true } };

/** All phases side by side for comparison. */
export const AllPhases: Story = {
  render: () => (
    <div class="space-y-4">
      {(['research', 'planning', 'implementation', 'review', 'complete'] as const).map(phase => (
        <div class="flex items-center gap-4">
          <span class="text-[10px] text-muted font-mono w-24">{phase}</span>
          <TaskPhaseIndicator currentPhase={phase} />
        </div>
      ))}
    </div>
  ),
};
