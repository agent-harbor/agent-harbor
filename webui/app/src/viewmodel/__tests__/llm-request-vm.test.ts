/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * LLM Request ViewModel Tests
 *
 * Comprehensive test suite for the LLM request ViewModel covering:
 * - Token formatting (input/output and total)
 * - Response summary truncation
 * - Short model name extraction
 * - Display mode determination
 * - VM class with session-tied and auxiliary data
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  LlmRequestVM,
  formatTokens,
  formatTotalTokens,
  truncateSummary,
  shortModelName,
  getDisplayMode,
} from '../llm-request-vm';
import type { LlmRequestEvent } from '~/lib/api';

// =============================================================================
// Test Fixtures
// =============================================================================

function createLlmRequestEvent(overrides?: Partial<LlmRequestEvent>): LlmRequestEvent {
  return {
    type: 'llm_request' as const,
    model: 'claude-opus-4-20250514',
    messageCount: 12,
    responseSummary: 'I will create the file as requested.',
    hasToolCalls: true,
    inputTokens: 1500,
    outputTokens: 300,
    isSessionTied: true,
    timestamp: 1714300000000,
    ...overrides,
  };
}

// =============================================================================
// formatTokens
// =============================================================================

describe('formatTokens', () => {
  it('formats normal token counts with commas', () => {
    expect(formatTokens(1500, 300)).toBe('1,500 in / 300 out');
  });

  it('formats zero tokens', () => {
    expect(formatTokens(0, 0)).toBe('0 in / 0 out');
  });

  it('formats large token counts with commas', () => {
    expect(formatTokens(1_234_567, 89_012)).toBe('1,234,567 in / 89,012 out');
  });
});

// =============================================================================
// formatTotalTokens
// =============================================================================

describe('formatTotalTokens', () => {
  it('sums and formats token counts', () => {
    expect(formatTotalTokens(1500, 300)).toBe('1,800 tokens');
  });

  it('formats zero total', () => {
    expect(formatTotalTokens(0, 0)).toBe('0 tokens');
  });

  it('formats large totals with commas', () => {
    expect(formatTotalTokens(100_000, 50_000)).toBe('150,000 tokens');
  });
});

// =============================================================================
// truncateSummary
// =============================================================================

describe('truncateSummary', () => {
  it('returns short strings unchanged', () => {
    expect(truncateSummary('Hello world')).toBe('Hello world');
  });

  it('truncates long strings with ellipsis', () => {
    const long = 'a'.repeat(100);
    const result = truncateSummary(long);
    expect(result).toHaveLength(81); // 80 chars + ellipsis character
    expect(result.endsWith('…')).toBe(true);
  });

  it('handles empty string', () => {
    expect(truncateSummary('')).toBe('');
  });

  it('does not truncate at exact boundary', () => {
    const exact = 'b'.repeat(80);
    expect(truncateSummary(exact)).toBe(exact);
  });

  it('truncates at boundary + 1', () => {
    const overBy1 = 'c'.repeat(81);
    const result = truncateSummary(overBy1);
    expect(result).toHaveLength(81);
    expect(result).toBe('c'.repeat(80) + '…');
  });

  it('respects custom maxLen', () => {
    const result = truncateSummary('Hello, world!', 5);
    expect(result).toBe('Hello…');
  });
});

// =============================================================================
// shortModelName
// =============================================================================

describe('shortModelName', () => {
  it('extracts short name from claude-opus-4-*', () => {
    expect(shortModelName('claude-opus-4-20250514')).toBe('opus-4');
  });

  it('extracts short name from claude-3-5-sonnet-*', () => {
    expect(shortModelName('claude-3-5-sonnet-20241022')).toBe('3-5-sonnet');
  });

  it('extracts short name from claude-sonnet-4-*', () => {
    expect(shortModelName('claude-sonnet-4-20250514')).toBe('sonnet-4');
  });

  it('strips date suffix from gpt-4o-*', () => {
    expect(shortModelName('gpt-4o-2024-08-06')).toBe('gpt-4o');
  });

  it('handles gpt model without date suffix', () => {
    expect(shortModelName('gpt-4o')).toBe('gpt-4o');
  });

  it('returns unknown model as-is', () => {
    expect(shortModelName('some-custom-model')).toBe('some-custom-model');
  });

  it('returns empty string for empty input', () => {
    expect(shortModelName('')).toBe('');
  });

  it('handles claude model without date suffix', () => {
    expect(shortModelName('claude-opus-4')).toBe('opus-4');
  });
});

// =============================================================================
// getDisplayMode
// =============================================================================

describe('getDisplayMode', () => {
  it('returns card for session-tied requests', () => {
    expect(getDisplayMode(true)).toBe('card');
  });

  it('returns inline for auxiliary requests', () => {
    expect(getDisplayMode(false)).toBe('inline');
  });
});

// =============================================================================
// LlmRequestVM
// =============================================================================

describe('LlmRequestVM', () => {
  it('constructs with valid data', () => {
    const vm = new LlmRequestVM(createLlmRequestEvent());
    expect(vm.model).toBe('claude-opus-4-20250514');
    expect(vm.shortModel).toBe('opus-4');
    expect(vm.messageCount).toBe(12);
    expect(vm.hasToolCalls).toBe(true);
    expect(vm.inputTokens).toBe(1500);
    expect(vm.outputTokens).toBe(300);
  });

  describe('classification', () => {
    it('returns session_tied for session-tied requests', () => {
      const vm = new LlmRequestVM(createLlmRequestEvent({ isSessionTied: true }));
      expect(vm.classification).toBe('session_tied');
      expect(vm.isSessionTied).toBe(true);
      expect(vm.isAuxiliary).toBe(false);
    });

    it('returns auxiliary for non-session-tied requests', () => {
      const vm = new LlmRequestVM(createLlmRequestEvent({ isSessionTied: false }));
      expect(vm.classification).toBe('auxiliary');
      expect(vm.isSessionTied).toBe(false);
      expect(vm.isAuxiliary).toBe(true);
    });
  });

  describe('displayMode', () => {
    it('returns card for session-tied requests', () => {
      const vm = new LlmRequestVM(createLlmRequestEvent({ isSessionTied: true }));
      expect(vm.displayMode).toBe('card');
    });

    it('returns inline for auxiliary requests', () => {
      const vm = new LlmRequestVM(createLlmRequestEvent({ isSessionTied: false }));
      expect(vm.displayMode).toBe('inline');
    });
  });

  describe('title', () => {
    it('includes LLM Request prefix for session-tied', () => {
      const vm = new LlmRequestVM(createLlmRequestEvent({ isSessionTied: true }));
      expect(vm.title).toBe('LLM Request → opus-4');
    });

    it('shows compact format for auxiliary', () => {
      const vm = new LlmRequestVM(createLlmRequestEvent({ isSessionTied: false }));
      expect(vm.title).toBe('opus-4 · 1,800 tokens');
    });
  });

  describe('inlineLabel', () => {
    it('returns compact format with short model and total tokens', () => {
      const vm = new LlmRequestVM(createLlmRequestEvent());
      expect(vm.inlineLabel).toBe('opus-4 · 1,800 tokens');
    });
  });

  describe('tokenSummary', () => {
    it('formats input and output tokens', () => {
      const vm = new LlmRequestVM(createLlmRequestEvent({ inputTokens: 1500, outputTokens: 300 }));
      expect(vm.tokenSummary).toBe('1,500 in / 300 out');
    });
  });

  describe('responseSummary', () => {
    it('returns short summary unchanged', () => {
      const vm = new LlmRequestVM(
        createLlmRequestEvent({ responseSummary: 'Short response.' }),
      );
      expect(vm.responseSummary).toBe('Short response.');
    });

    it('truncates long summary', () => {
      const longSummary = 'x'.repeat(200);
      const vm = new LlmRequestVM(createLlmRequestEvent({ responseSummary: longSummary }));
      expect(vm.responseSummary).toHaveLength(81);
      expect(vm.responseSummary.endsWith('…')).toBe(true);
    });
  });

  describe('fullResponseSummary', () => {
    it('returns the complete untruncated summary', () => {
      const longSummary = 'y'.repeat(200);
      const vm = new LlmRequestVM(createLlmRequestEvent({ responseSummary: longSummary }));
      expect(vm.fullResponseSummary).toBe(longSummary);
      expect(vm.fullResponseSummary).toHaveLength(200);
    });
  });

  describe('timestamp', () => {
    it('converts epoch milliseconds to Date', () => {
      const vm = new LlmRequestVM(createLlmRequestEvent({ timestamp: 1714300000000 }));
      const date = vm.timestamp;
      expect(date).toBeInstanceOf(Date);
      expect(date.getTime()).toBe(1714300000000);
    });
  });
});
