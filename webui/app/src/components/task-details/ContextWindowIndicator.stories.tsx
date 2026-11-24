/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ContextWindowIndicator.
 *
 * This component follows MVVM and accepts pure props (maxTokens, inputTokens,
 * outputTokens, inputCostPerToken, outputCostPerToken). The ViewModel is
 * created internally from these props. No context providers are needed.
 *
 * Usage level thresholds (from ViewModel) mapped to colors by View:
 * - low (0-59%): Green color
 * - medium (60-79%): Yellow color
 * - high (80-100%): Red color
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { fireEvent, waitFor } from 'storybook/test';
import { ContextWindowIndicator } from './ContextWindowIndicator';

export default {
  title: 'Components/TaskDetails/ContextWindowIndicator',
  component: ContextWindowIndicator,
  parameters: {
    layout: 'centered',
  },
  decorators: [
    (Story: () => any) => (
      <div class="flex w-[30rem] justify-end bg-surface-page p-8">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof ContextWindowIndicator>;

type Story = StoryObj<typeof ContextWindowIndicator>;

// Cost per token values based on typical Claude pricing
const INPUT_COST_PER_TOKEN = 0.000003;
const OUTPUT_COST_PER_TOKEN = 0.000015;
const MAX_TOKENS = 200_000;

/**
 * Low usage state (<60%) - displays in green.
 *
 * 30% usage: 50,000 input + 10,000 output = 60,000 / 200,000.
 * ViewModel usageLevel: 'low' → View maps to green color.
 */
export const LowUsage: Story = {
  args: {
    maxTokens: MAX_TOKENS,
    inputTokens: 50_000,
    outputTokens: 10_000,
    inputCostPerToken: INPUT_COST_PER_TOKEN,
    outputCostPerToken: OUTPUT_COST_PER_TOKEN,
  },
};

/**
 * Medium usage state (60-79%) - displays in yellow.
 *
 * 70% usage: 120,000 input + 20,000 output = 140,000 / 200,000.
 * ViewModel usageLevel: 'medium' → View maps to yellow color.
 */
export const MediumUsage: Story = {
  args: {
    maxTokens: MAX_TOKENS,
    inputTokens: 120_000,
    outputTokens: 20_000,
    inputCostPerToken: INPUT_COST_PER_TOKEN,
    outputCostPerToken: OUTPUT_COST_PER_TOKEN,
  },
};

/**
 * High usage state (>=80%) - displays in red.
 *
 * 90% usage: 160,000 input + 20,000 output = 180,000 / 200,000.
 * ViewModel usageLevel: 'high' → View maps to red color.
 */
export const HighUsage: Story = {
  args: {
    maxTokens: MAX_TOKENS,
    inputTokens: 160_000,
    outputTokens: 20_000,
    inputCostPerToken: INPUT_COST_PER_TOKEN,
    outputCostPerToken: OUTPUT_COST_PER_TOKEN,
  },
};

/**
 * Tooltip expanded via mouse hover.
 *
 * The tooltip appears on mouseenter and shows detailed token breakdown
 * including input/output tokens, costs, and remaining capacity.
 *
 * NOTE: Since the tooltip is triggered by hover (onMouseEnter), it won't
 * be visible in the static story render. Use Storybook's interaction
 * panel or hover the indicator manually to see the tooltip. This story
 * uses the same props as GreenLowUsage as a baseline for interactive testing.
 */
export const ExpandedTooltip: Story = {
  // Shows the breakdown, as a pointer resting on the indicator does.
  play: async ({ canvasElement }) => {
    fireEvent.mouseEnter(canvasElement.querySelector('[data-testid="context-window-indicator"]')!);
    await waitFor(() => {
      if (!canvasElement.querySelector('[data-testid="context-window-tooltip"]')) {
        throw new Error('no tooltip');
      }
    });
  },
  args: {
    maxTokens: MAX_TOKENS,
    inputTokens: 50_000,
    outputTokens: 10_000,
    inputCostPerToken: INPUT_COST_PER_TOKEN,
    outputCostPerToken: OUTPUT_COST_PER_TOKEN,
  },
};

/**
 * Edge case: zero tokens used.
 * Should display 0% with usageLevel 'low' (green color).
 */
export const ZeroUsage: Story = {
  args: {
    maxTokens: MAX_TOKENS,
    inputTokens: 0,
    outputTokens: 0,
    inputCostPerToken: INPUT_COST_PER_TOKEN,
    outputCostPerToken: OUTPUT_COST_PER_TOKEN,
  },
};

/**
 * Edge case: 100% usage (completely full context window).
 * Should display 100% with usageLevel 'high' (red color).
 */
export const FullUsage: Story = {
  args: {
    maxTokens: MAX_TOKENS,
    inputTokens: 180_000,
    outputTokens: 20_000,
    inputCostPerToken: INPUT_COST_PER_TOKEN,
    outputCostPerToken: OUTPUT_COST_PER_TOKEN,
  },
};
