/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ExecutorSummary.
 *
 * Demonstrates the executor fleet status badge in various states:
 * empty, single OS, multi-OS, partial availability, all unavailable.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { For, Show } from 'solid-js';

import type { ExecutorSummaryResponse } from '~/lib/api';
import { ExecutorSummaryVM } from '~/viewmodel/executor-summary-vm';

// =============================================================================
// Standalone story component (does not call the real API)
// =============================================================================

/**
 * A self-contained rendering of the ExecutorSummary badge + dropdown,
 * driven by a static data prop instead of a live API call.
 */
const ExecutorSummaryStory = (props: { data: ExecutorSummaryResponse | null }) => {
  const vm = () => new ExecutorSummaryVM(props.data);

  return (
    <div class="flex flex-col items-start gap-4">
      {/* Badge */}
      <div class="flex items-center gap-2 rounded-lg bg-gray-950/80 px-3 py-1.5 font-mono text-sm">
        <span class={`text-base ${vm().statusColor}`} aria-hidden="true">
          {vm().isEmpty ? '\u25CB' : '\u25CF'}
        </span>
        <span class="text-gray-300">{vm().hasData ? vm().countText : 'Loading...'}</span>
      </div>

      {/* Dropdown (always visible in stories) */}
      <div class="min-w-[200px] rounded-lg border border-white/10 bg-gray-900 p-3 shadow-xl">
        <h3 class="mb-2 font-mono text-xs font-semibold uppercase tracking-wider text-gray-400">
          Executor Fleet
        </h3>

        <Show
          when={vm().hasData && !vm().isEmpty}
          fallback={<p class="py-2 text-center font-mono text-sm text-gray-500">No executors</p>}
        >
          <div class="space-y-1.5">
            <For each={vm().osBadges}>
              {badge => (
                <div class="flex items-center justify-between rounded px-2 py-1 hover:bg-gray-800/50">
                  <span class="font-mono text-sm text-gray-300">{badge.label}</span>
                  <span class={`font-mono text-sm font-medium ${badge.color}`}>
                    {badge.countText}
                  </span>
                </div>
              )}
            </For>

            <div class="mt-2 border-t border-white/10 pt-2">
              <div class="flex items-center justify-between px-2">
                <span class="font-mono text-sm font-semibold text-gray-300">Total</span>
                <span class={`font-mono text-sm font-bold ${vm().statusColor}`}>
                  {vm().countText}
                </span>
              </div>
            </div>
          </div>
        </Show>
      </div>
    </div>
  );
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
      <div class="bg-gray-950 p-8 rounded-xl">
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
