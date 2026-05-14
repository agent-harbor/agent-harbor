/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M12: Context Window Indicator Component
 *
 * Pure presentation component for displaying token usage in the chat interface.
 * Uses ContextWindowIndicatorVM for all state and logic.
 *
 * **Architecture Pattern**: This component is a pure view following MVVM.
 * All business logic lives in the ViewModel. The component only handles:
 * - Rendering based on ViewModel state
 * - User interactions (hover, click)
 * - Passing events to ViewModel
 *
 * **Usage**:
 * ```tsx
 * <ContextWindowIndicator
 *   maxTokens={200000}
 *   inputTokens={50000}
 *   outputTokens={10000}
 *   inputCostPerToken={0.000003}
 *   outputCostPerToken={0.000015}
 * />
 * ```
 */

import { createSignal, createMemo, Show } from 'solid-js';
import {
  ContextWindowIndicatorVM,
  type ContextWindowConfig,
} from '../../viewmodel/context-window-indicator-vm.js';

/**
 * Props for ContextWindowIndicator component.
 */
export interface ContextWindowIndicatorProps {
  /** Maximum context window size in tokens */
  maxTokens: number;
  /** Current input tokens used */
  inputTokens: number;
  /** Current output tokens used */
  outputTokens: number;
  /** Cost per input token in USD */
  inputCostPerToken: number;
  /** Cost per output token in USD */
  outputCostPerToken: number;
}

/**
 * Context Window Indicator Component.
 *
 * Displays token usage with visual feedback:
 * - Circular progress indicator with percentage
 * - Color coding (green/yellow/red)
 * - Detailed tooltip on hover
 * - Cost tracking
 *
 * Pure presentation component - all logic in ViewModel.
 */
export function ContextWindowIndicator(props: ContextWindowIndicatorProps) {
  // Create ViewModel instance (memoized to avoid recreation)
  const viewModel = createMemo(() => {
    const config: ContextWindowConfig = {
      maxTokens: props.maxTokens,
      inputTokens: props.inputTokens,
      outputTokens: props.outputTokens,
      inputCostPerToken: props.inputCostPerToken,
      outputCostPerToken: props.outputCostPerToken,
    };
    return new ContextWindowIndicatorVM(config);
  });

  // Track expanded state for tooltip
  const [isExpanded, setIsExpanded] = createSignal(false);

  // Handlers for hover interactions
  const handleMouseEnter = () => {
    setIsExpanded(true);
    viewModel().setExpanded(true);
  };

  const handleMouseLeave = () => {
    setIsExpanded(false);
    viewModel().setExpanded(false);
  };

  // Map usageLevel (from ViewModel) to CSS color classes (View-layer responsibility)
  const colorClass = createMemo(() => {
    const level = viewModel().usageLevel;
    switch (level) {
      case 'low':
        return 'text-green-500 border-green-500';
      case 'medium':
        return 'text-yellow-500 border-yellow-500';
      case 'high':
        return 'text-red-500 border-red-500';
    }
  });

  return (
    <div
      class="relative inline-flex items-center justify-center"
      onMouseEnter={handleMouseEnter}
      onMouseLeave={handleMouseLeave}
      data-testid="context-window-indicator"
    >
      {/* Circular progress indicator */}
      <div class="relative w-12 h-12">
        {/* Background circle */}
        <svg class="w-12 h-12 transform -rotate-90" viewBox="0 0 36 36">
          <circle
            cx="18"
            cy="18"
            r="16"
            fill="none"
            class="stroke-current text-primary dark:text-muted"
            stroke-width="2"
          />
          {/* Progress circle */}
          <circle
            cx="18"
            cy="18"
            r="16"
            fill="none"
            class={`stroke-current ${colorClass()}`}
            stroke-width="2"
            stroke-dasharray={`${viewModel().percentage} 100`}
            stroke-linecap="round"
          />
        </svg>
        {/* Percentage text */}
        <div class="absolute inset-0 flex items-center justify-center">
          <span
            class={`text-xs font-semibold ${colorClass()}`}
            data-testid="context-window-percentage"
          >
            {viewModel().displayText}
          </span>
        </div>
      </div>

      {/* Tooltip (expanded state) */}
      <Show when={isExpanded()}>
        <div
          class="absolute z-10 px-3 py-2 text-sm text-heading bg-surface-overlay rounded-lg shadow-lg -top-2 right-14 w-80"
          data-testid="context-window-tooltip"
        >
          {/* Arrow pointing to indicator */}
          <div class="absolute w-2 h-2 bg-surface-overlay transform rotate-45 -right-1 top-4" />

          {/* Tooltip content */}
          <div class="space-y-1 font-mono text-xs whitespace-pre-line">
            {viewModel().tooltipContent}
          </div>
        </div>
      </Show>
    </div>
  );
}
