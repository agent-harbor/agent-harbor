/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for HeroCard.
 *
 * These stories render HeroCard directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the hero/active action card.
 *
 * States covered:
 * - Running state with elapsed timer
 * - Completed state
 * - Docked state (fixed to bottom)
 * - Various elapsed times
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { HeroCard } from './HeroCard';
import { RanCard } from './cards/RanCard';
import { ThoughtCard } from './cards/ThoughtCard';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/HeroCard',
  component: HeroCard,

  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-4 bg-surface-page min-h-[300px]">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'centered',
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
} satisfies Meta<typeof HeroCard>;

type Story = StoryObj<typeof HeroCard>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Running state.
 * Shows pulsing cyan border and elapsed time updating.
 */
export const Running: Story = {
  args: {
    elapsedMs: 45000, // 00:45
    isRunning: true,
    onStop: () => console.log('Stop clicked'),
  },
  render: args => (
    <HeroCard {...args}>
      <RanCard command="cargo build --release" exitCode={-1} timestamp="10:23:00" />
    </HeroCard>
  ),
};

/**
 * Running state - long duration.
 * Shows elapsed time in minutes:seconds format.
 */
export const RunningLongDuration: Story = {
  args: {
    elapsedMs: 183000, // 03:03
    isRunning: true,
    onStop: () => console.log('Stop clicked'),
  },
  render: args => (
    <HeroCard {...args}>
      <RanCard command="npm run test:integration" exitCode={-1} timestamp="10:20:00" />
    </HeroCard>
  ),
};

/**
 * Completed state.
 * Shows green indicator and static timestamp.
 */
export const Completed: Story = {
  args: {
    elapsedMs: 12500, // 00:12
    isRunning: false,
  },
  render: args => (
    <HeroCard {...args}>
      <RanCard command="git push origin main" exitCode={0} timestamp="10:15:00" />
    </HeroCard>
  ),
};

/**
 * Docked state - running.
 * Fixed to bottom of viewport with backdrop.
 */
export const DockedRunning: Story = {
  args: {
    elapsedMs: 67000, // 01:07
    isRunning: true,
    isDocked: true,
    onStop: () => console.log('Stop clicked'),
    onUndock: () => console.log('Undock clicked'),
  },
  render: args => (
    <HeroCard {...args}>
      <RanCard command="pnpm install" exitCode={-1} timestamp="10:22:00" />
    </HeroCard>
  ),
  parameters: {
    // Note: In actual Storybook, the docked state would position fixed
    // This story demonstrates the visual styling
    docs: {
      description: {
        story:
          'When the hero card is scrolled out of view, it docks to the bottom of the viewport.',
      },
    },
  },
};

/**
 * Docked state - completed.
 * Shows jump button to return to position in timeline.
 */
export const DockedCompleted: Story = {
  args: {
    elapsedMs: 23000, // 00:23
    isRunning: false,
    isDocked: true,
    onUndock: () => console.log('Undock clicked'),
  },
  render: args => (
    <HeroCard {...args}>
      <RanCard command="docker build -t app:latest ." exitCode={0} timestamp="10:18:00" />
    </HeroCard>
  ),
};

/**
 * Just started.
 * Very short elapsed time showing 00:00 initially.
 */
export const JustStarted: Story = {
  args: {
    elapsedMs: 500, // 00:00
    isRunning: true,
    onStop: () => console.log('Stop clicked'),
  },
  render: args => (
    <HeroCard {...args}>
      <RanCard command="eslint --fix ." exitCode={-1} timestamp="10:24:00" />
    </HeroCard>
  ),
};

/**
 * Long elapsed time.
 * Extended execution showing double-digit minutes.
 */
export const LongElapsedTime: Story = {
  args: {
    elapsedMs: 754000, // 12:34
    isRunning: true,
    onStop: () => console.log('Stop clicked'),
  },
  render: args => (
    <HeroCard {...args}>
      <RanCard command="cargo test --all-features" exitCode={-1} timestamp="10:10:00" />
    </HeroCard>
  ),
};

/**
 * Without stop callback.
 * Running state but no stop button (not stoppable).
 */
export const WithoutStopButton: Story = {
  args: {
    elapsedMs: 15000,
    isRunning: true,
    // Note: no onStop provided, so no stop button appears
  },
  render: args => (
    <HeroCard {...args}>
      <ThoughtCard
        thought="Analyzing codebase structure and dependencies..."
        timestamp="10:25:00"
      />
    </HeroCard>
  ),
};

/**
 * Zero elapsed time edge case.
 * Ensures proper display for 0ms.
 */
export const ZeroElapsedTime: Story = {
  args: {
    elapsedMs: 0,
    isRunning: true,
    onStop: () => console.log('Stop clicked'),
  },
  render: args => (
    <HeroCard {...args}>
      <RanCard command="cargo init --name project" exitCode={-1} timestamp="10:30:00" />
    </HeroCard>
  ),
};
