/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for LlmRequestCard.
 *
 * These stories render LlmRequestCard directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the LLM request card.
 *
 * States covered:
 * - Session-tied with tool calls (typical usage)
 * - Session-tied text only (no tool calls)
 * - Auxiliary inline display (compact row, not a full card)
 * - Auxiliary with tool calls
 * - High token count (>100k tokens)
 * - Long response summary (tests truncation in card mode)
 * - Empty summary
 * - Dimmed state (after fork point)
 * - Short model names (various formats)
 * - Compact card comparison (session-tied vs inline side-by-side)
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { LlmRequestCard } from './LlmRequestCard';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/Cards/LlmRequestCard',
  component: LlmRequestCard,

  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-4 bg-surface-page">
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
} satisfies Meta<typeof LlmRequestCard>;

type Story = StoryObj<typeof LlmRequestCard>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Session-tied request with tool calls.
 * Typical LLM request card with model badge, token counts, and tool-call indicator.
 */
export const SessionTiedWithToolCalls: Story = {
  args: {
    model: 'claude-opus-4-20250514',
    messageCount: 12,
    responseSummary:
      'I\'ll analyze the codebase structure and implement the authentication module. Let me start by reading the existing files.',
    hasToolCalls: true,
    inputTokens: 8432,
    outputTokens: 1256,
    isSessionTied: true,
    timestamp: '10:23:15',
  },
};

/**
 * Session-tied request without tool calls.
 * Text-only response with no tool invocations.
 */
export const SessionTiedTextOnly: Story = {
  args: {
    model: 'claude-sonnet-4-20250514',
    messageCount: 5,
    responseSummary:
      'The architecture looks solid. I recommend adding error boundaries around the API layer and implementing retry logic for transient failures.',
    hasToolCalls: false,
    inputTokens: 3200,
    outputTokens: 890,
    isSessionTied: true,
    timestamp: '10:24:30',
  },
};

/**
 * Auxiliary request showing compact inline display.
 * Renders as a minimal single-line row, NOT wrapped in ActivityCard.
 */
export const AuxiliaryInline: Story = {
  args: {
    model: 'claude-haiku-3-20250514',
    messageCount: 2,
    responseSummary: 'Summarized the file contents for context.',
    hasToolCalls: false,
    inputTokens: 1500,
    outputTokens: 320,
    isSessionTied: false,
    timestamp: '10:25:00',
  },
};

/**
 * Auxiliary request with tool calls.
 * Compact inline display showing the "tools" badge.
 */
export const AuxiliaryWithToolCalls: Story = {
  args: {
    model: 'claude-sonnet-4-20250514',
    messageCount: 4,
    responseSummary: 'Ran code analysis tool to check for type errors.',
    hasToolCalls: true,
    inputTokens: 2100,
    outputTokens: 580,
    isSessionTied: false,
    timestamp: '10:25:30',
  },
};

/**
 * High token count request.
 * Large token numbers (>100k) testing number formatting.
 */
export const HighTokenCount: Story = {
  args: {
    model: 'claude-opus-4-20250514',
    messageCount: 48,
    responseSummary:
      'Completed full codebase analysis across 247 files. Generated comprehensive refactoring plan with dependency graph.',
    hasToolCalls: true,
    inputTokens: 185_432,
    outputTokens: 32_768,
    isSessionTied: true,
    timestamp: '10:30:00',
  },
};

/**
 * Long response summary.
 * Tests line-clamp truncation in card mode.
 */
export const LongResponseSummary: Story = {
  args: {
    model: 'claude-opus-4-20250514',
    messageCount: 15,
    responseSummary:
      'After thoroughly analyzing the entire repository structure, I identified several critical issues that need to be addressed. First, the authentication module is missing proper token refresh logic which could lead to session expiration during long-running operations. Second, the database connection pool is configured with default settings that are too conservative for the expected load. Third, there are multiple instances of duplicated validation logic across the API handlers that should be consolidated into shared middleware. Fourth, the error handling strategy is inconsistent between the REST endpoints and the WebSocket handlers, leading to different error response formats depending on the transport layer.',
    hasToolCalls: false,
    inputTokens: 12_500,
    outputTokens: 4_200,
    isSessionTied: true,
    timestamp: '10:31:00',
  },
};

/**
 * Empty response summary.
 * No summary text provided.
 */
export const EmptySummary: Story = {
  args: {
    model: 'claude-sonnet-4-20250514',
    messageCount: 3,
    responseSummary: '',
    hasToolCalls: true,
    inputTokens: 2400,
    outputTokens: 150,
    isSessionTied: true,
    timestamp: '10:32:00',
  },
};

/**
 * Dimmed card state.
 * Reduced opacity for events after fork point.
 */
export const Dimmed: Story = {
  args: {
    model: 'claude-opus-4-20250514',
    messageCount: 8,
    responseSummary:
      'This request was made before the fork point and is now dimmed.',
    hasToolCalls: true,
    inputTokens: 5600,
    outputTokens: 1800,
    isSessionTied: true,
    timestamp: '10:00:00',
    isDimmed: true,
  },
};

/**
 * Various short model names.
 * Shows how different model name formats render in the badge.
 */
export const ShortModelNames: Story = {
  render: () => (
    <div class="space-y-3">
      <LlmRequestCard
        model="gpt-4o"
        messageCount={5}
        responseSummary="Response from GPT-4o model."
        hasToolCalls={false}
        inputTokens={2000}
        outputTokens={500}
        isSessionTied={true}
        timestamp="10:33:00"
      />
      <LlmRequestCard
        model="claude-sonnet-4-20250514"
        messageCount={5}
        responseSummary="Response from Claude Sonnet."
        hasToolCalls={true}
        inputTokens={3000}
        outputTokens={800}
        isSessionTied={true}
        timestamp="10:33:15"
      />
      <LlmRequestCard
        model="gemini-2.5-pro"
        messageCount={5}
        responseSummary="Response from Gemini Pro."
        hasToolCalls={false}
        inputTokens={1800}
        outputTokens={600}
        isSessionTied={true}
        timestamp="10:33:30"
      />
      <LlmRequestCard
        model="o3"
        messageCount={5}
        responseSummary="Response from o3 reasoning model."
        hasToolCalls={true}
        inputTokens={4500}
        outputTokens={2200}
        isSessionTied={true}
        timestamp="10:33:45"
      />
    </div>
  ),
};

/**
 * Compact card comparison — session-tied cards stacked with an inline auxiliary.
 * Demonstrates the density of the new 2-row card layout.
 */
export const CompactCardComparison: Story = {
  render: () => (
    <div class="space-y-2">
      <LlmRequestCard
        model="claude-opus-4-20250514"
        messageCount={12}
        responseSummary="Analyzing the codebase and implementing the auth module with OAuth2 support."
        hasToolCalls={true}
        inputTokens={8432}
        outputTokens={1256}
        isSessionTied={true}
        timestamp="10:23:15"
      />
      <LlmRequestCard
        model="claude-haiku-3-20250514"
        messageCount={2}
        responseSummary="Summarized file contents."
        hasToolCalls={false}
        inputTokens={1500}
        outputTokens={320}
        isSessionTied={false}
        timestamp="10:23:45"
      />
      <LlmRequestCard
        model="claude-sonnet-4-20250514"
        messageCount={8}
        responseSummary="Refactored the validation logic into shared middleware across all API handlers."
        hasToolCalls={true}
        inputTokens={5200}
        outputTokens={2100}
        isSessionTied={true}
        timestamp="10:24:30"
      />
      <LlmRequestCard
        model="claude-opus-4-20250514"
        messageCount={3}
        responseSummary=""
        hasToolCalls={false}
        inputTokens={2400}
        outputTokens={150}
        isSessionTied={true}
        timestamp="10:25:00"
      />
    </div>
  ),
};
