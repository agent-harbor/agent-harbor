/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for LlmRequestDetailModal.
 *
 * These stories render LlmRequestDetailModal directly with hardcoded props,
 * requiring NO context providers. Each story exercises a specific visual
 * state of the LLM request detail modal.
 *
 * States covered:
 * - Session-tied request details
 * - Auxiliary request details (shows "Auxiliary" type badge)
 * - High token counts
 * - Long response summary (scrollable)
 * - No tool calls
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { LlmRequestDetailModal } from './LlmRequestDetailModal';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/LlmRequestDetailModal',
  component: LlmRequestDetailModal,

  parameters: {
    layout: 'fullscreen',
  },

  // The page canvas of the selected theme under the backdrop, so a light
  // dialog is seen over a light page (POP-20), as in the app.
  decorators: [
    (Story: () => any) => (
      <div class="relative h-screen w-full bg-surface-page">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof LlmRequestDetailModal>;

type Story = StoryObj<typeof LlmRequestDetailModal>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Session-tied request details.
 * Full card-mode request with model, tokens, tool calls, and response summary.
 */
export const SessionTiedRequest: Story = {
  args: {
    model: 'claude-opus-4-20250514',
    messageCount: 12,
    responseSummary:
      "I'll analyze the codebase structure and implement the authentication module. Let me start by reading the existing configuration files and understanding the project layout.",
    hasToolCalls: true,
    inputTokens: 8432,
    outputTokens: 1256,
    isSessionTied: true,
    timestamp: '10:23:15',
    onClose: () => console.log('Modal closed'),
  },
};

/**
 * Auxiliary request details.
 * Shows "Auxiliary" type label instead of "Session-tied".
 */
export const AuxiliaryRequest: Story = {
  args: {
    model: 'claude-haiku-3-20250514',
    messageCount: 2,
    responseSummary:
      'Summarized the file contents: This module exports a UserService class with CRUD operations for user management.',
    hasToolCalls: false,
    inputTokens: 1500,
    outputTokens: 320,
    isSessionTied: false,
    timestamp: '10:25:00',
    onClose: () => console.log('Modal closed'),
  },
};

/**
 * High token counts.
 * Large numbers testing locale formatting (e.g. 185,432 / 32,768).
 */
export const HighTokens: Story = {
  args: {
    model: 'claude-opus-4-20250514',
    messageCount: 48,
    responseSummary:
      'Completed full codebase analysis across 247 files. Generated comprehensive refactoring plan with dependency graph and migration steps for the database schema update.',
    hasToolCalls: true,
    inputTokens: 185_432,
    outputTokens: 32_768,
    isSessionTied: true,
    timestamp: '10:30:00',
    onClose: () => console.log('Modal closed'),
  },
};

/**
 * Long response summary.
 * Very long summary text that should be scrollable within the modal body.
 */
export const LongSummary: Story = {
  args: {
    model: 'claude-opus-4-20250514',
    messageCount: 22,
    responseSummary: `After thoroughly analyzing the entire repository structure, I identified several critical issues that need to be addressed across multiple subsystems.

First, the authentication module is missing proper token refresh logic which could lead to session expiration during long-running operations. The current implementation stores the JWT in localStorage without checking the expiration claim before making API calls.

Second, the database connection pool is configured with default settings that are too conservative for the expected load. The maximum pool size of 5 connections will bottleneck under concurrent usage. I recommend increasing to at least 20 connections with a 30-second idle timeout.

Third, there are multiple instances of duplicated validation logic across the API handlers that should be consolidated into shared middleware. Specifically, the email validation regex appears in 7 different files with slight variations.

Fourth, the error handling strategy is inconsistent between the REST endpoints and the WebSocket handlers, leading to different error response formats depending on the transport layer. The REST handlers return \`{ error: string }\` while WebSocket handlers emit \`{ code: number, message: string }\`.

Fifth, the test coverage for the payment processing module is critically low at 23%. The integration tests are missing entirely, and the unit tests only cover the happy path without any error scenarios.

I recommend addressing these issues in the following order of priority: authentication (security risk), error handling (developer experience), validation consolidation (maintainability), connection pool (performance), and test coverage (quality assurance).`,
    hasToolCalls: true,
    inputTokens: 45_000,
    outputTokens: 12_500,
    isSessionTied: true,
    timestamp: '10:35:00',
    onClose: () => console.log('Modal closed'),
  },
};

/**
 * Request without tool calls.
 * Shows "No" for tool calls field.
 */
export const NoToolCalls: Story = {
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
    onClose: () => console.log('Modal closed'),
  },
};
