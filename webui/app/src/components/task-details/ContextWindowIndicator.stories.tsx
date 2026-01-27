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
 * Color thresholds (from the ViewModel):
 * - Green: 0-59% usage
 * - Yellow: 60-79% usage
 * - Red: 80-100% usage
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { ContextWindowIndicator } from './ContextWindowIndicator';

export default {
  title: 'Components/TaskDetails/ContextWindowIndicator',
  component: ContextWindowIndicator,
  parameters: {
    layout: 'centered',
  },
  decorators: [
    (Story: () => any) => (
      <div class="p-8 bg-white">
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
 * Green state: low token usage (<60%).
 *
 * 30% usage: 50,000 input + 10,000 output = 60,000 / 200,000.
 * The circular progress ring and percentage text should appear in green.
 */
export const GreenLowUsage: Story = {
  args: {
    maxTokens: MAX_TOKENS,
    inputTokens: 50_000,
    outputTokens: 10_000,
    inputCostPerToken: INPUT_COST_PER_TOKEN,
    outputCostPerToken: OUTPUT_COST_PER_TOKEN,
  },
};

/**
 * Yellow state: medium token usage (60-79%).
 *
 * 70% usage: 120,000 input + 20,000 output = 140,000 / 200,000.
 * The circular progress ring and percentage text should appear in yellow.
 */
export const YellowMediumUsage: Story = {
  args: {
    maxTokens: MAX_TOKENS,
    inputTokens: 120_000,
    outputTokens: 20_000,
    inputCostPerToken: INPUT_COST_PER_TOKEN,
    outputCostPerToken: OUTPUT_COST_PER_TOKEN,
  },
};

/**
 * Red state: high token usage (>=80%).
 *
 * 90% usage: 160,000 input + 20,000 output = 180,000 / 200,000.
 * The circular progress ring and percentage text should appear in red.
 */
export const RedHighUsage: Story = {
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
 * Should display 0% with green color.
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
 * Should display 100% with red color.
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
