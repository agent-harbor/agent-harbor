/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for Tooltip component (M14).
 *
 * These stories render Tooltip directly with hardcoded props.
 * Each story exercises a specific visual state of the tooltip.
 *
 * States covered:
 * - Default tooltip (top position)
 * - Position variants (top, bottom, left, right)
 * - Custom content (JSX)
 * - Disabled state
 * - Long content
 * - Interactive element
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { fireEvent, waitFor } from 'storybook/test';
import { barIconButtonClass } from '@agent-harbor/webui-shared/components/task-details/bar-icon-button';
import { Tooltip } from './Tooltip';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Common/Tooltip',
  component: Tooltip,

  decorators: [
    (Story: () => any) => (
      <div class="flex items-center justify-center min-h-[200px] p-8 bg-surface-page">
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
} satisfies Meta<typeof Tooltip>;

type Story = StoryObj<typeof Tooltip>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Default tooltip with simple text content.
 */
export const Default: Story = {
  render: () => (
    <Tooltip content="This is a tooltip" delay={0}>
      <button class="btn btn-secondary">Hover me</button>
    </Tooltip>
  ),
};

/**
 * Tooltip positioned at the top (default).
 */
export const PositionTop: Story = {
  render: () => (
    <Tooltip content="Tooltip above the element" position="top" delay={0}>
      <button class="btn btn-secondary">Position: Top</button>
    </Tooltip>
  ),
};

/**
 * Tooltip positioned at the bottom.
 */
export const PositionBottom: Story = {
  render: () => (
    <Tooltip content="Tooltip below the element" position="bottom" delay={0}>
      <button class="btn btn-secondary">Position: Bottom</button>
    </Tooltip>
  ),
};

/**
 * Tooltip positioned at the left.
 */
export const PositionLeft: Story = {
  render: () => (
    <Tooltip content="Tooltip on the left" position="left" delay={0}>
      <button class="btn btn-secondary">Position: Left</button>
    </Tooltip>
  ),
};

/**
 * Tooltip positioned at the right.
 */
export const PositionRight: Story = {
  render: () => (
    <Tooltip content="Tooltip on the right" position="right" delay={0}>
      <button class="btn btn-secondary">Position: Right</button>
    </Tooltip>
  ),
};

/**
 * Auto-positioned tooltip.
 */
export const PositionAuto: Story = {
  render: () => (
    <Tooltip content="Auto-positioned based on available space" position="auto" delay={0}>
      <button class="btn btn-secondary">Position: Auto</button>
    </Tooltip>
  ),
};

/**
 * Tooltip with custom JSX content.
 */
export const CustomContent: Story = {
  render: () => (
    <Tooltip
      content={
        <div class="space-y-1">
          <div class="font-medium text-heading">Output Details</div>
          <div class="flex justify-between gap-4 text-xs">
            <span class="text-secondary">Bytes:</span>
            <span class="text-primary">1,234</span>
          </div>
          <div class="flex justify-between gap-4 text-xs">
            <span class="text-secondary">Lines:</span>
            <span class="text-primary">42</span>
          </div>
          <div class="flex justify-between gap-4 text-xs">
            <span class="text-secondary">Tokens:</span>
            <span class="text-primary">~308</span>
          </div>
        </div>
      }
      delay={0}
    >
      <span class="text-secondary hover:text-primary cursor-help text-sm">1.2KB - 42 lines</span>
    </Tooltip>
  ),
};

/**
 * Tooltip in disabled state.
 */
export const Disabled: Story = {
  render: () => (
    <Tooltip content="This tooltip is disabled" disabled delay={0}>
      <button class="btn btn-secondary">Disabled tooltip</button>
    </Tooltip>
  ),
};

/**
 * Tooltip with long content that wraps.
 */
export const LongContent: Story = {
  render: () => (
    <Tooltip
      content="This is a very long tooltip message that should wrap to multiple lines. It provides detailed information about the element being hovered."
      maxWidth="200px"
      delay={0}
    >
      <button class="btn btn-secondary">Long content</button>
    </Tooltip>
  ),
};

/**
 * Tooltip with narrow max width.
 */
export const NarrowWidth: Story = {
  render: () => (
    <Tooltip
      content="Narrow tooltip with limited width for compact spaces"
      maxWidth="120px"
      delay={0}
    >
      <button class="btn btn-secondary">Narrow</button>
    </Tooltip>
  ),
};

/**
 * Tooltip with standard delay.
 */
export const WithDelay: Story = {
  render: () => (
    <Tooltip content="This appears after 200ms delay" delay={200}>
      <button class="btn btn-secondary">Standard delay (200ms)</button>
    </Tooltip>
  ),
};

/**
 * Tooltip on an icon button.
 */
export const OnIconButton: Story = {
  // Shows the bubble, as a pointer resting on the button does.
  play: async ({ canvasElement }) => {
    fireEvent.mouseEnter(canvasElement.querySelector('[data-testid="tooltip-trigger"]')!);
    await waitFor(() => {
      if (!document.querySelector('[data-testid="tooltip-popup"]')) throw new Error('no tooltip');
    });
  },
  render: () => (
    <Tooltip content="Copy to clipboard" delay={0}>
      <button class={barIconButtonClass()} aria-label="Copy to clipboard">
        <svg class="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z"
          />
        </svg>
      </button>
    </Tooltip>
  ),
};

/**
 * Multiple tooltips in a group.
 */
export const MultipleTooltips: Story = {
  render: () => (
    <div class="flex gap-4">
      <Tooltip content="First action" delay={0}>
        <button class={barIconButtonClass()} aria-label="First action">
          <svg class="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M5 13l4 4L19 7"
            />
          </svg>
        </button>
      </Tooltip>
      <Tooltip content="Second action" delay={0}>
        <button class={barIconButtonClass()} aria-label="Second action">
          <svg class="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M6 18L18 6M6 6l12 12"
            />
          </svg>
        </button>
      </Tooltip>
      <Tooltip content="Third action" delay={0}>
        <button class={barIconButtonClass()} aria-label="Third action">
          <svg class="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M4 4v5h.582m15.356 2A8.001 8.001 0 004.582 9m0 0H9m11 11v-5h-.581m0 0a8.003 8.003 0 01-15.357-2m15.357 2H15"
            />
          </svg>
        </button>
      </Tooltip>
    </div>
  ),
};
