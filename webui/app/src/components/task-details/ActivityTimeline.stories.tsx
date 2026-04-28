/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ActivityTimeline.
 *
 * These stories render individual card components in a vertical timeline
 * layout with hardcoded props, requiring NO context providers, SSE hooks,
 * or ViewModel instances. The goal is to demonstrate how different card
 * types compose together in a realistic activity feed.
 *
 * Stories covered:
 * - CompleteActivityFeed: Full timeline with user input, thought, LLM requests
 *   (session-tied and auxiliary inline), ran card, sub-agent, and edited card.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { UserCard } from './cards/UserCard';
import { ThoughtCard } from './cards/ThoughtCard';
import { LlmRequestCard } from './cards/LlmRequestCard';
import { RanCard } from './cards/RanCard';
import { EditedCard } from './cards/EditedCard';
import { SubAgentActivityCard } from './HarnessActivityCards';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/ActivityTimeline',

  decorators: [
    (Story: () => any) => (
      <div class="w-[700px] p-6 bg-surface-page min-h-screen">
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
} satisfies Meta;

// =============================================================================
// Stories
// =============================================================================

/**
 * Complete activity feed demonstrating how all card types compose together.
 *
 * This timeline shows a realistic sequence of events:
 * 1. User input card
 * 2. Thought card (agent reasoning)
 * 3. Session-tied LLM request card
 * 4. Ran card (tool execution)
 * 5. Auxiliary LLM request (inline, compact)
 * 6. Auxiliary LLM request (inline, compact)
 * 7. Sub-agent card with drill-down button
 * 8. Session-tied LLM request card
 * 9. Edited card
 *
 * Note how auxiliary requests appear as minimal inline rows between
 * the full-sized cards, reducing visual noise for background requests.
 */
export const CompleteActivityFeed: StoryObj = {
  render: () => (
    <div class="space-y-3">
      {/* 1. User input */}
      <UserCard
        content="Implement the authentication module with OAuth2 support and add comprehensive tests."
        inputType="text"
        timestamp="10:20:00"
      />

      {/* 2. Thought card */}
      <ThoughtCard
        thought="I need to implement OAuth2 authentication. Let me first analyze the existing codebase to understand the project structure and identify where the auth module should be placed."
        timestamp="10:20:05"
      />

      {/* 3. Session-tied LLM request */}
      <LlmRequestCard
        model="claude-opus-4-20250514"
        messageCount={8}
        responseSummary="I'll start by reading the project configuration and existing auth-related files to understand the current setup."
        hasToolCalls={true}
        inputTokens={6200}
        outputTokens={1450}
        isSessionTied={true}
        timestamp="10:20:10"
      />

      {/* 4. Ran card (tool execution) */}
      <RanCard
        command="find src -name '*.ts' | grep -i auth | head -20"
        exitCode={0}
        timestamp="10:20:25"
        output="src/middleware/auth.ts\nsrc/types/auth.ts\nsrc/config/oauth.ts"
      />

      {/* 5. Auxiliary LLM request (inline) */}
      <LlmRequestCard
        model="claude-haiku-3-20250514"
        messageCount={2}
        responseSummary="Analyzed auth middleware structure."
        hasToolCalls={false}
        inputTokens={1200}
        outputTokens={280}
        isSessionTied={false}
        timestamp="10:20:30"
      />

      {/* 6. Auxiliary LLM request (inline) */}
      <LlmRequestCard
        model="claude-haiku-3-20250514"
        messageCount={2}
        responseSummary="Checked OAuth2 config format."
        hasToolCalls={true}
        inputTokens={900}
        outputTokens={210}
        isSessionTied={false}
        timestamp="10:20:32"
      />

      {/* 7. Sub-agent card with drill-down */}
      <SubAgentActivityCard
        subAgentId="sess-test-001"
        parentSessionId="sess-main-000"
        innerEventType="spawned"
        innerEventSummary="Write integration tests for OAuth2 flow"
        timestamp="10:21:00"
        onDrillDown={(id) => console.log('Navigate to sub-agent:', id)}
      />

      {/* 8. Session-tied LLM request */}
      <LlmRequestCard
        model="claude-opus-4-20250514"
        messageCount={14}
        responseSummary="Implementation complete. Created the OAuth2 provider with token refresh, PKCE support, and state validation. Now writing the auth middleware."
        hasToolCalls={true}
        inputTokens={12800}
        outputTokens={3200}
        isSessionTied={true}
        timestamp="10:22:00"
      />

      {/* 9. Edited card */}
      <EditedCard
        files={[
          { path: 'src/auth/oauth2-provider.ts', linesAdded: 142, linesRemoved: 0 },
          { path: 'src/auth/middleware.ts', linesAdded: 68, linesRemoved: 12 },
          { path: 'src/types/auth.ts', linesAdded: 35, linesRemoved: 5 },
        ]}
        timestamp="10:22:15"
      />
    </div>
  ),
};
