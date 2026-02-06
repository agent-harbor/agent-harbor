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

// =============================================================================
// Mock Child Content
// =============================================================================

/**
 * Simple mock content to render inside the HeroCard.
 * In real usage, this would be an ActivityCard component.
 */
const MockCardContent = (props: { title: string; description: string }) => (
  <div class="bg-gray-900 rounded-lg p-4 border border-gray-800">
    <h3 class="text-white font-medium mb-2">{props.title}</h3>
    <p class="text-gray-400 text-sm">{props.description}</p>
  </div>
);

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/HeroCard',
  component: HeroCard,
  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-4 bg-gray-950 min-h-[300px]">
        <Story />
      </div>
    ),
  ],
  parameters: {
    layout: 'centered',
    backgrounds: {
      default: 'dark',
      values: [{ name: 'dark', value: '#030712' }],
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
  render: (args) => (
    <HeroCard {...args}>
      <MockCardContent
        title="Running: cargo build --release"
        description="Building the project in release mode..."
      />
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
  render: (args) => (
    <HeroCard {...args}>
      <MockCardContent
        title="Running: npm run test:integration"
        description="Executing integration test suite across all modules..."
      />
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
  render: (args) => (
    <HeroCard {...args}>
      <MockCardContent
        title="Completed: git push origin main"
        description="Successfully pushed 3 commits to remote repository."
      />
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
  render: (args) => (
    <HeroCard {...args}>
      <MockCardContent
        title="Running: pnpm install"
        description="Installing project dependencies..."
      />
    </HeroCard>
  ),
  parameters: {
    // Note: In actual Storybook, the docked state would position fixed
    // This story demonstrates the visual styling
    docs: {
      description: {
        story: 'When the hero card is scrolled out of view, it docks to the bottom of the viewport.',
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
  render: (args) => (
    <HeroCard {...args}>
      <MockCardContent
        title="Completed: docker build -t app:latest ."
        description="Docker image built successfully."
      />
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
  render: (args) => (
    <HeroCard {...args}>
      <MockCardContent
        title="Running: eslint --fix ."
        description="Starting lint and auto-fix process..."
      />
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
  render: (args) => (
    <HeroCard {...args}>
      <MockCardContent
        title="Running: cargo test --all-features"
        description="Running comprehensive test suite with all feature flags enabled..."
      />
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
  render: (args) => (
    <HeroCard {...args}>
      <MockCardContent
        title="Processing: Analyzing codebase"
        description="This operation cannot be interrupted."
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
  render: (args) => (
    <HeroCard {...args}>
      <MockCardContent
        title="Starting: Initialize project"
        description="Preparing to initialize..."
      />
    </HeroCard>
  ),
};
