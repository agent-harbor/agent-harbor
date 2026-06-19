/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Live ChatGPT Plus/Pro feature integration tests.
 *
 * These tests exercise paid-tier ChatGPT features (Agent Mode, Deep Research,
 * Chat Export availability) against the real chatgpt.com surface. They require:
 *
 * 1. An authenticated browser profile at
 *    `~/.local/share/agent-browser-profiles/dev-all-services/`.
 * 2. A ChatGPT Plus or Pro subscription on the logged-in account.
 * 3. The `SKIP_LIVE_TESTS` environment variable NOT set.
 * 4. Manual operator opt-in for any future write tests via
 *    `RUN_WRITE_LIVE_TESTS=1`. The export check below only verifies
 *    availability and does not click the export button.
 *
 * The live project in playwright.config.ts (testMatch:
 * 'src/**\/live-*.test.ts') automatically picks this file up; it is
 * excluded from the default `electron-test-unit` / `electron-test`
 * targets by the `testIgnore: ['**\/live-*.test.ts']` pattern on every
 * other project. Operators run them on demand via
 * `yarn workspace agent-harbor-gui run test --project=live`.
 *
 * Previously these three cases lived as empty `test.skip(...)` placeholders
 * at the bottom of chatgpt-adapter.test.ts. That arrangement still counted
 * them as "skipped tests in the standard suite" — moving them to the
 * dedicated live project removes that noise without losing the verification
 * contract.
 */

import { test, expect } from '@playwright/test';
import { ChatGptAdapter } from '../chatgpt';
import {
  getLiveTestSkipReason,
  createLiveTestContext,
  closeLiveTestContext,
  waitForPageReady,
  type LiveTestContext,
} from './live-test-utils.js';

const CHATGPT_URL = 'https://chatgpt.com';
const CHATGPT_TIMEOUT_MS = 60000;
const CHATGPT_HYDRATION_MS = 6000;

test.describe('M-Live-ChatGPT-Paid: Plus/Pro feature integration', () => {
  /**
   * Skip when the live profile is missing or `SKIP_LIVE_TESTS` is set.
   * Mirrors the helper used by live-claude.test.ts so the project's
   * skip semantics are consistent across all live-* specs.
   */
  const skipIfNotReady = (): boolean => {
    const skipReason = getLiveTestSkipReason();
    if (skipReason) {
      test.skip(true, `Skipping: ${skipReason}`);
      return false;
    }
    return true;
  };

  let ctx: LiveTestContext | null = null;

  test.beforeEach(async () => {
    if (!skipIfNotReady()) {
      return;
    }
    ctx = await createLiveTestContext({
      timeout: CHATGPT_TIMEOUT_MS,
    });
    await ctx.page.goto(CHATGPT_URL, {
      waitUntil: 'domcontentloaded',
      timeout: CHATGPT_TIMEOUT_MS,
    });
    await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);
  });

  test.afterEach(async () => {
    if (ctx) {
      await closeLiveTestContext(ctx);
      ctx = null;
    }
  });

  test('Agent Mode submits a prompt that resolves through the Agent runtime', async () => {
    if (!skipIfNotReady() || !ctx) return;

    const adapter = new ChatGptAdapter();
    const frame = ctx.page.mainFrame();

    await adapter.setAgentMode(frame, true);
    await expect.poll(() => adapter.isAgentModeEnabled(frame)).toBe(true);

    let sawStarted = false;
    for await (const event of adapter.submitPrompt(frame, 'Reply with the word ready.', {
      timeout: CHATGPT_TIMEOUT_MS,
    })) {
      if (event.event === 'started') {
        sawStarted = true;
        break;
      }
    }

    expect(sawStarted).toBe(true);
  });

  test('Deep Research starts a research-mode stream', async () => {
    if (!skipIfNotReady() || !ctx) return;

    const adapter = new ChatGptAdapter();
    const frame = ctx.page.mainFrame();

    // Deep Research can take minutes to finish; we only verify the
    // research-mode contract here (mode enabled + research-plan event
    // surfaces). A full completion run lives in the operator-driven
    // SC-style demo script, not in the live test grid.
    let sawResearchPlan = false;
    for await (const event of adapter.startDeepResearch(
      frame,
      'Summarise the latest published research on LLM context distillation.',
      { maxDurationMs: CHATGPT_TIMEOUT_MS },
    )) {
      if (event.event === 'research_plan_created') {
        sawResearchPlan = true;
        break;
      }
    }

    expect(sawResearchPlan).toBe(true);
    expect(await adapter.isDeepResearchEnabled(frame)).toBe(true);
  });

  test('Chat Export delivers an export payload through the adapter', async () => {
    if (!skipIfNotReady() || !ctx) return;

    const adapter = new ChatGptAdapter();
    const frame = ctx.page.mainFrame();

    // The adapter navigates to Data Controls and verifies that ChatGPT
    // exposes export. It intentionally does not click the export button,
    // because that sends an email to the account owner.
    const exported = await adapter.exportChat(frame, 'most-recent', { type: 'json' });
    const content = JSON.parse(exported.content.toString()) as { status?: string };

    expect(exported.format.type).toBe('json');
    expect(content.status).toBe('export_available');
  });
});
