/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M5: Token Usage Context
 *
 * Provides token usage state from the currently viewed session to layout
 * components (primarily the Footer). The context acts as a bridge between
 * the task details page (which subscribes to SSE events) and the Footer
 * (which displays token usage but lives in the persistent layout).
 *
 * **Architecture Pattern**: The context stores a reactive signal of the
 * current token usage snapshot. The task details page populates this via
 * the `useTokenUsage` hook, and the Footer reads it via `useTokenUsageContext`.
 * When no session is being viewed, the context holds null.
 *
 * **Lifecycle**: The context is provided at the app root level. Child routes
 * set/clear the token usage data as sessions are entered/exited.
 */

import { createContext, useContext, createSignal, type Component, type JSX } from 'solid-js';
import type { TokenUsageLevel } from '@agent-harbor/webui-shared/viewmodel/token-usage-vm';

// =============================================================================
// Types
// =============================================================================

/**
 * Snapshot of token usage data exposed to the Footer.
 *
 * This is a plain data object (not the full VM) to keep the context
 * lightweight and avoid exposing mutation methods to the Footer.
 */
export interface TokenUsageSnapshot {
  /** Total input tokens accumulated across all turns */
  totalInputTokens: number;
  /** Total output tokens accumulated across all turns */
  totalOutputTokens: number;
  /** Total tokens (input + output) */
  totalTokens: number;
  /** Percentage of context window used (0-100) */
  percentage: number;
  /** Semantic usage level for color coding */
  usageLevel: TokenUsageLevel;
  /** Display text for the footer (e.g., "Context: 45%") */
  displayText: string;
  /** Multi-line tooltip content with detailed breakdown */
  tooltipContent: string;
}

/**
 * Value provided by the TokenUsageContext.
 */
interface TokenUsageContextValue {
  /** Current token usage snapshot, or null when no session is viewed */
  tokenUsage: () => TokenUsageSnapshot | null;
  /** Set the token usage snapshot (called by useTokenUsage hook) */
  setTokenUsage: (snapshot: TokenUsageSnapshot | null) => void;
}

// =============================================================================
// Context
// =============================================================================

export const TokenUsageContext = createContext<TokenUsageContextValue>();

// =============================================================================
// Provider
// =============================================================================

interface TokenUsageProviderProps {
  children: JSX.Element;
}

/**
 * Provides token usage state to the component tree.
 *
 * Must be placed above both the Footer and the route components in the
 * provider hierarchy (typically at the app root alongside other providers).
 */
export const TokenUsageProvider: Component<TokenUsageProviderProps> = props => {
  const [tokenUsage, setTokenUsage] = createSignal<TokenUsageSnapshot | null>(null);

  const value: TokenUsageContextValue = {
    tokenUsage,
    setTokenUsage,
  };

  return <TokenUsageContext.Provider value={value}>{props.children}</TokenUsageContext.Provider>;
};

// =============================================================================
// Hook
// =============================================================================

/**
 * Accesses the token usage context.
 *
 * Used by the Footer to read token usage state, and by the useTokenUsage
 * hook to write token usage state.
 *
 * @throws Error if used outside of a TokenUsageProvider
 * @returns Token usage context value with getter and setter
 */
export const useTokenUsageContext = (): TokenUsageContextValue => {
  const context = useContext(TokenUsageContext);
  if (!context) {
    throw new Error('useTokenUsageContext must be used within a TokenUsageProvider');
  }
  return context;
};
