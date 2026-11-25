/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ExecutorSummary: the production badge over the
 * stand-in executor-summary service (`stand-ins/executors.ts`) in various
 * states (empty, single OS, multi-OS, partial availability, all
 * unavailable), and its popup opened.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { userEvent, within } from 'storybook/test';

import type { ExecutorSummaryResponse } from '~/lib/api';
import { createStandInExecutorSummary } from '~/stand-ins/executors';
import { ExecutorSummary } from './ExecutorSummary';

/** The production badge over the stand-in executor-summary service answering `data`. */
const ExecutorSummaryStory = (props: { data: ExecutorSummaryResponse }) => (
  <ExecutorSummary read={createStandInExecutorSummary(props.data)} />
);

/** Opens the fleet popup, as clicking the badge does. */
const openPopup = async ({ canvasElement }: { canvasElement: HTMLElement }) => {
  const canvas = within(canvasElement);
  await userEvent.click(await canvas.findByRole('button', { name: /Executor fleet: \d/ }));
  await canvas.findByText('Executor Fleet');
};

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/Layout/ExecutorSummary',
  component: ExecutorSummaryStory,

  parameters: {
    layout: 'centered',
  },

  decorators: [
    (Story: () => any) => (
      <div class="bg-surface-page p-8 pb-64 pl-56 rounded-xl">
        <Story />
      </div>
    ),
  ],

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof ExecutorSummaryStory>;

type Story = StoryObj<typeof ExecutorSummaryStory>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Empty fleet -- no executors registered at all.
 */
export const Empty: Story = {
  args: {
    data: { total: 0, available: 0, byOs: {} },
  },
};

/**
 * A single OS (Linux only) with all executors available.
 */
export const SingleOs: Story = {
  args: {
    data: {
      total: 3,
      available: 3,
      byOs: {
        linux: { total: 3, available: 3 },
      },
    },
  },
};

/**
 * Multiple OS types with all executors available.
 */
export const MultiOs: Story = {
  args: {
    data: {
      total: 6,
      available: 6,
      byOs: {
        linux: { total: 3, available: 3 },
        macos: { total: 2, available: 2 },
        windows: { total: 1, available: 1 },
      },
    },
  },
};

/**
 * Mixed availability -- some executors unavailable.
 */
export const PartialAvailability: Story = {
  args: {
    data: {
      total: 5,
      available: 3,
      byOs: {
        linux: { total: 2, available: 2 },
        macos: { total: 2, available: 1 },
        windows: { total: 1, available: 0 },
      },
    },
  },
};

/**
 * All executors registered but none available.
 */
export const AllUnavailable: Story = {
  args: {
    data: {
      total: 4,
      available: 0,
      byOs: {
        linux: { total: 2, available: 0 },
        macos: { total: 1, available: 0 },
        windows: { total: 1, available: 0 },
      },
    },
  },
};

/** The multi-OS fleet with its popup open: a row per OS, then the total. */
export const MultiOsOpen: Story = { ...MultiOs, play: openPopup };

/** No executor available, popup open. */
export const AllUnavailableOpen: Story = { ...AllUnavailable, play: openPopup };
