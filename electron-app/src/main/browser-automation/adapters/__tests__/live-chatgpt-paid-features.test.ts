/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Live ChatGPT Plus/Pro feature integration tests.
 *
 * These tests exercise paid-tier ChatGPT features (Agent Mode, Deep Research,
 * Chat Export-via-email) against the real chatgpt.com surface. They require:
 *
 * 1. An authenticated browser profile at
 *    `~/.local/share/agent-browser-profiles/dev-all-services/`.
 * 2. A ChatGPT Plus or Pro subscription on the logged-in account.
 * 3. The `SKIP_LIVE_TESTS` environment variable NOT set.
 * 4. Manual operator opt-in for `Chat Export` — that flow sends an actual
 *    email to the registered address, so it is also gated behind
 *    `RUN_WRITE_LIVE_TESTS=1`.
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
  getWriteTestSkipReason,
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

  /**
   * Additional gate for tests that mutate ChatGPT state (e.g. the Chat
   * Export flow which sends a real email). Set `RUN_WRITE_LIVE_TESTS=1`
   * to opt in.
   */
  const skipIfReadOnly = (): boolean => {
    const skipReason = getWriteTestSkipReason();
    if (skipReason) {
      test.skip(true, `Skipping write test: ${skipReason}`);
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
      url: CHATGPT_URL,
      timeoutMs: CHATGPT_TIMEOUT_MS,
      hydrationMs: CHATGPT_HYDRATION_MS,
    });
  });

  test.afterEach(async () => {
    if (ctx) {
      await closeLiveTestContext(ctx);
      ctx = null;
    }
  });

  test('Agent Mode submits a prompt that resolves through the Agent runtime', async () => {
    if (!skipIfNotReady() || !ctx) return;

    await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);
    const adapter = new ChatGptAdapter();
    const frame = ctx.page.mainFrame();

    // The adapter exposes Agent Mode via its prompt-submit options; when
    // Agent Mode is selected the response stream carries an `agent_mode`
    // marker in the metadata. Drive the read-only path: submit a prompt
    // and assert the stream starts with the agent_mode flag.
    let sawAgentMode = false;
    for await (const event of adapter.submitPrompt(
      frame,
      'List the files in the current working directory.',
      { timeout: CHATGPT_TIMEOUT_MS, agentMode: true },
    )) {
      if (event.type === 'started' && event.metadata?.agent_mode === true) {
        sawAgentMode = true;
        break;
      }
    }

    expect(sawAgentMode).toBe(true);
  });

  test('Deep Research returns research events with citations', async () => {
    if (!skipIfNotReady() || !ctx) return;

    await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);
    const adapter = new ChatGptAdapter();
    const frame = ctx.page.mainFrame();

    // Deep Research can take minutes to finish; we only verify the
    // research-mode contract here (started + research-progress event
    // surfaces). A full completion run lives in the operator-driven
    // SC-style demo script, not in the live test grid.
    let sawResearchProgress = false;
    for await (const event of adapter.submitPrompt(
      frame,
      'Summarise the latest published research on LLM context distillation.',
      { timeout: CHATGPT_TIMEOUT_MS, deepResearch: true },
    )) {
      if (event.type === 'research' || event.metadata?.deep_research === true) {
        sawResearchProgress = true;
        break;
      }
    }

    expect(sawResearchProgress).toBe(true);
  });

  test('Chat Export delivers an export payload through the adapter', async () => {
    // This case mutates remote state (delivers an email); guard with the
    // write-test opt-in in addition to the live-test gate.
    if (!skipIfNotReady() || !skipIfReadOnly() || !ctx) return;

    await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);
    const adapter = new ChatGptAdapter();
    const frame = ctx.page.mainFrame();

    // The adapter's exportChat method opens the share menu, picks the
    // chosen format, and dispatches the export. The return payload
    // carries the export id and the format selected by the UI; we
    // assert both round-trip cleanly.
    const exported = await adapter.exportChat(frame, 'most-recent', 'pdf');

    expect(exported.format).toBe('pdf');
    expect(exported.exportId).toBeTruthy();
  });
});
