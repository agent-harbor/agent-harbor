/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * LLM Request ViewModel
 *
 * Pure presentation ViewModel for LLM request display. Encapsulates all state
 * logic: token formatting, model name extraction, request classification, and
 * response summary truncation.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no SolidJS or
 * framework dependencies. All calculations are synchronous and derive state
 * from LlmRequestEvent data. Can be tested entirely without a browser or DOM.
 */

import type { LlmRequestEvent } from '~/lib/api';

// =============================================================================
// Types
// =============================================================================

/** Classify an LLM request as session-tied or auxiliary */
export type RequestClassification = 'session_tied' | 'auxiliary';

/** Determine display mode based on classification */
export type DisplayMode = 'card' | 'inline';

// =============================================================================
// Pure helper functions
// =============================================================================

/** Format token counts for display: "1,234 in / 567 out" */
export function formatTokens(input: number, output: number): string {
  return `${input.toLocaleString('en-US')} in / ${output.toLocaleString('en-US')} out`;
}

/** Format total token count: "1,801 tokens" */
export function formatTotalTokens(input: number, output: number): string {
  const total = input + output;
  return `${total.toLocaleString('en-US')} tokens`;
}

/** Truncate response summary to maxLen characters with ellipsis */
export function truncateSummary(summary: string, maxLen: number = 80): string {
  if (summary.length <= maxLen) return summary;
  return summary.slice(0, maxLen) + '…';
}

/** Determine display mode based on whether the request is session-tied */
export function getDisplayMode(isSessionTied: boolean): DisplayMode {
  return isSessionTied ? 'card' : 'inline';
}

/**
 * Extract short model name from full model ID.
 *
 * Examples:
 * - "claude-opus-4-20250514" → "opus-4"
 * - "claude-3-5-sonnet-20241022" → "3-5-sonnet"
 * - "gpt-4o-2024-08-06" → "gpt-4o"
 * - "unknown-model" → "unknown-model"
 */
export function shortModelName(model: string): string {
  if (!model) return '';

  // Claude models: strip "claude-" prefix and date suffix
  const claudeMatch = model.match(/^claude-(.+?)(?:-\d{8})?$/);
  if (claudeMatch?.[1]) {
    return claudeMatch[1];
  }

  // GPT models: strip date suffix but keep "gpt-" prefix
  const gptMatch = model.match(/^(gpt-.+?)(?:-\d{4}-\d{2}-\d{2})?$/);
  if (gptMatch?.[1]) {
    return gptMatch[1];
  }

  // Other models with date suffix (YYYY-MM-DD or YYYYMMDD)
  const dateSuffixMatch = model.match(/^(.+?)(?:-\d{4}(?:-\d{2}-\d{2}|\d{4}))?$/);
  if (dateSuffixMatch?.[1] && dateSuffixMatch[1] !== model) {
    return dateSuffixMatch[1];
  }

  return model;
}

// =============================================================================
// ViewModel class
// =============================================================================

export class LlmRequestVM {
  private event: LlmRequestEvent;

  constructor(event: LlmRequestEvent) {
    this.event = event;
  }

  get model(): string {
    return this.event.model;
  }

  get shortModel(): string {
    return shortModelName(this.event.model);
  }

  get messageCount(): number {
    return this.event.messageCount;
  }

  get classification(): RequestClassification {
    return this.event.isSessionTied ? 'session_tied' : 'auxiliary';
  }

  get displayMode(): DisplayMode {
    return getDisplayMode(this.event.isSessionTied);
  }

  get tokenSummary(): string {
    return formatTokens(this.event.inputTokens, this.event.outputTokens);
  }

  get totalTokens(): string {
    return formatTotalTokens(this.event.inputTokens, this.event.outputTokens);
  }

  get responseSummary(): string {
    return truncateSummary(this.event.responseSummary);
  }

  get fullResponseSummary(): string {
    return this.event.responseSummary;
  }

  get hasToolCalls(): boolean {
    return this.event.hasToolCalls;
  }

  get inputTokens(): number {
    return this.event.inputTokens;
  }

  get outputTokens(): number {
    return this.event.outputTokens;
  }

  get isSessionTied(): boolean {
    return this.event.isSessionTied;
  }

  get isAuxiliary(): boolean {
    return !this.event.isSessionTied;
  }

  get timestamp(): Date {
    return new Date(this.event.timestamp);
  }

  /** Title for the card or inline display */
  get title(): string {
    if (this.isSessionTied) {
      return `LLM Request → ${this.shortModel}`;
    }
    return `${this.shortModel} · ${this.totalTokens}`;
  }

  /** Compact label for inline auxiliary display */
  get inlineLabel(): string {
    return `${this.shortModel} · ${this.totalTokens}`;
  }
}
