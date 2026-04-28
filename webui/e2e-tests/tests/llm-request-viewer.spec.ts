/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * E2E tests for LLM request viewer and sub-agent navigation features
 * in the TaskDetails page.
 *
 * These tests verify that:
 * - Session-tied LLM request events render as full activity cards
 * - Auxiliary LLM request events render as compact inline elements
 * - Clicking an auxiliary request opens a detail modal
 * - Sub-agent events render with drill-down navigation
 */

import { test, expect } from '@playwright/test';
import { MockServerClient } from '../test-helpers/mock-server';

test.describe('LLM Request Viewer and Sub-Agent Navigation', () => {
  test.describe.configure({ mode: 'serial' });
  test.setTimeout(60000);

  test('LLM request cards appear in activity feed', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('llm-request-cards');

    await context.setSessionsState([
      {
        id: 'llm-session-1',
        status: 'running',
        prompt: 'Implement authentication module',
        recent_events: [
          {
            type: 'thought',
            thought: 'Analyzing the codebase...',
            timestamp: Date.now() - 5000,
          },
          {
            type: 'llm_request',
            model: 'claude-opus-4-20250514',
            messageCount: 12,
            responseSummary: 'I will create the file as requested.',
            hasToolCalls: true,
            inputTokens: 1500,
            outputTokens: 300,
            isSessionTied: true,
            timestamp: Date.now() - 4000,
          },
          {
            type: 'llm_request',
            model: 'claude-sonnet-4-20250514',
            messageCount: 2,
            responseSummary: 'Summary of conversation context...',
            hasToolCalls: false,
            inputTokens: 500,
            outputTokens: 100,
            isSessionTied: false,
            timestamp: Date.now() - 3000,
          },
        ],
      },
    ]);

    await context.gotoWithMockData(
      page,
      '/tasks/llm-session-1',
      '[data-testid="task-details"]',
    );

    // The session-tied LLM request should render as a full card
    const llmRequestCard = page.locator('[data-testid="llm-request-card"]');
    await expect(llmRequestCard).toBeVisible({ timeout: 10000 });

    // The auxiliary (non-session-tied) request should render as a compact inline element
    const llmRequestInline = page.locator('[data-testid="llm-request-inline"]');
    await expect(llmRequestInline).toBeVisible({ timeout: 10000 });

    await context.cleanup();
  });

  test('Clicking auxiliary request opens detail modal', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('llm-request-modal');

    await context.setSessionsState([
      {
        id: 'llm-modal-session-1',
        status: 'running',
        prompt: 'Implement authentication module',
        recent_events: [
          {
            type: 'llm_request',
            model: 'claude-sonnet-4-20250514',
            messageCount: 2,
            responseSummary: 'Summary of conversation context...',
            hasToolCalls: false,
            inputTokens: 500,
            outputTokens: 100,
            isSessionTied: false,
            timestamp: Date.now() - 3000,
          },
        ],
      },
    ]);

    await context.gotoWithMockData(
      page,
      '/tasks/llm-modal-session-1',
      '[data-testid="task-details"]',
    );

    // Click the auxiliary inline element to open the detail modal
    const llmRequestInline = page.locator('[data-testid="llm-request-inline"]');
    await expect(llmRequestInline).toBeVisible({ timeout: 10000 });
    await llmRequestInline.click();

    // Verify the detail modal appears
    const modalOverlay = page.locator('[data-testid="llm-request-detail-overlay"]');
    await expect(modalOverlay).toBeVisible({ timeout: 5000 });

    const modal = page.locator('[data-testid="llm-request-detail-modal"]');
    await expect(modal).toBeVisible({ timeout: 5000 });

    // Verify modal content: model name, token counts, Auxiliary classification
    await expect(modal).toContainText('claude-sonnet-4-20250514');
    await expect(modal).toContainText('Auxiliary');
    await expect(modal).toContainText('500');
    await expect(modal).toContainText('100');

    // Close modal with Escape key
    await page.keyboard.press('Escape');
    await expect(modalOverlay).not.toBeVisible({ timeout: 5000 });

    await context.cleanup();
  });

  test('Sub-agent card shows drill-down button', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('sub-agent-card');

    await context.setSessionsState([
      {
        id: 'sub-agent-session-1',
        status: 'running',
        prompt: 'Implement feature with sub-agents',
        recent_events: [
          {
            type: 'sub_agent',
            subAgentId: 'sub-1',
            parentSessionId: 'sub-agent-session-1',
            innerEvent: {
              type: 'thought',
              thought: 'Sub-agent analyzing...',
              timestamp: Date.now() - 2000,
            },
            timestamp: Date.now() - 2000,
          },
        ],
      },
    ]);

    await context.gotoWithMockData(
      page,
      '/tasks/sub-agent-session-1',
      '[data-testid="task-details"]',
    );

    // The sub-agent card should appear in the activity timeline
    const subAgentCard = page.locator('[data-testid="sub-agent-card"]');
    await expect(subAgentCard).toBeVisible({ timeout: 10000 });

    // The drill-down button should be visible
    const drillDown = page.locator('[data-testid="sub-agent-drill-down"]');
    await expect(drillDown).toBeVisible({ timeout: 5000 });
    await expect(drillDown).toContainText('View sub-agent activity');

    await context.cleanup();
  });
});
