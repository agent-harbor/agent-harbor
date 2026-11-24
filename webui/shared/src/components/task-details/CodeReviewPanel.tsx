/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature 9: Code Review Panel Component
 *
 * Displays code review results from multiple reviewers with expandable
 * findings lists, severity badges, and on-demand review request capability.
 *
 * **Architecture Pattern**: Pure view component following MVVM. All business
 * logic lives in the ViewModel (code-review-vm.ts). The component only handles
 * rendering and user interaction.
 *
 * **Design Guidelines**:
 * - Colours: the semantic tokens of app.css (surfaces, text, borders, brand, status)
 * - Dark surface backgrounds
 * - Severity colors: red (critical), amber (warning), blue (info)
 */

import { createSignal, For, Show, type JSX } from 'solid-js';
import {
  getReviewStatusIcon,
  getReviewStatusColor,
  getReviewerLabel,
  getReviewerIcon,
  countBySeverity,
  sortFindings,
  getFindingSeverityColor,
  type CodeReviewResult,
  type CodeReviewFinding,
  type ReviewerType,
} from '../../viewmodel/code-review-vm.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the CodeReviewPanel component.
 */
export interface CodeReviewPanelProps {
  /** Array of review results from various reviewers */
  reviews: CodeReviewResult[];
  /** Callback when a review is requested */
  onRequestReview?: (reviewerType: ReviewerType) => void;
  /** Whether the panel is in a loading state */
  loading?: boolean;
}

// =============================================================================
// Color mapping helpers (View layer responsibility)
// =============================================================================

function statusColorClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'text-status-success';
    case 'error':
      return 'text-status-error';
    case 'warning':
      return 'text-status-waiting-text';
    case 'muted':
      return 'text-muted';
    default:
      return 'text-secondary';
  }
}

function statusBgClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'bg-status-success/10 border-status-success/20';
    case 'error':
      return 'bg-status-error/10 border-status-error/20';
    case 'warning':
      return 'bg-status-waiting/10 border-status-waiting/20';
    case 'muted':
      return 'bg-surface-hover border-bdr';
    default:
      return 'bg-surface-hover border-bdr';
  }
}

function severityColorClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'error':
      return 'text-status-error';
    case 'warning':
      return 'text-status-waiting-text';
    case 'info':
      return 'text-status-active-text';
    default:
      return 'text-secondary';
  }
}

function severityBadgeClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'error':
      return 'bg-status-error/10 text-status-error';
    case 'warning':
      return 'bg-status-waiting/10 text-status-waiting-text';
    case 'info':
      return 'bg-status-active/10 text-status-active-text';
    default:
      return 'bg-surface-hover text-secondary';
  }
}

// =============================================================================
// Sub-components
// =============================================================================

function ReviewerStatusIcon(props: { status: string }): JSX.Element {
  const iconName = () => getReviewStatusIcon(props.status as any);
  const color = () => statusColorClass(getReviewStatusColor(props.status as any));

  return (
    <span class={`${color()} flex-shrink-0`} aria-hidden="true" data-icon={iconName()}>
      <Show when={iconName() === 'check-circle'}>
        <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M9 12l2 2 4-4m6 2a9 9 0 11-18 0 9 9 0 0118 0z"
          />
        </svg>
      </Show>
      <Show when={iconName() === 'x-circle'}>
        <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M10 14l2-2m0 0l2-2m-2 2l-2-2m2 2l2 2m7-2a9 9 0 11-18 0 9 9 0 0118 0z"
          />
        </svg>
      </Show>
      <Show when={iconName() === 'alert-triangle'}>
        <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-3L13.732 4c-.77-1.333-2.694-1.333-3.464 0L3.34 16c-.77 1.333.192 3 1.732 3z"
          />
        </svg>
      </Show>
      <Show when={iconName() === 'clock'}>
        <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M12 8v4l3 3m6-3a9 9 0 11-18 0 9 9 0 0118 0z"
          />
        </svg>
      </Show>
    </span>
  );
}

function SeverityIcon(props: { severity: string }): JSX.Element {
  const color = () => severityColorClass(getFindingSeverityColor(props.severity as any));

  return (
    <span class={`${color()} flex-shrink-0`} aria-hidden="true">
      <Show when={props.severity === 'critical'}>
        <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-3L13.732 4c-.77-1.333-2.694-1.333-3.464 0L3.34 16c-.77 1.333.192 3 1.732 3z"
          />
        </svg>
      </Show>
      <Show when={props.severity === 'warning'}>
        <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M12 8v4m0 4h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z"
          />
        </svg>
      </Show>
      <Show when={props.severity === 'info'}>
        <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M13 16h-1v-4h-1m1-4h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z"
          />
        </svg>
      </Show>
    </span>
  );
}

function FindingRow(props: { finding: CodeReviewFinding }): JSX.Element {
  const [showSuggestion, setShowSuggestion] = createSignal(false);
  const severityColor = () => getFindingSeverityColor(props.finding.severity);

  return (
    <div class="py-2 px-3 border-b border-bdr/50 last:border-b-0" data-testid="finding-row">
      <div class="flex items-start gap-2">
        <SeverityIcon severity={props.finding.severity} />
        <div class="flex-1 min-w-0">
          {/* File location */}
          <div class="text-xs font-mono text-muted">
            {props.finding.file}
            <Show when={props.finding.line !== undefined}>
              <span class="text-brand/70">:{props.finding.line}</span>
            </Show>
          </div>
          {/* Message */}
          <div class="text-sm text-primary mt-0.5">{props.finding.message}</div>
          {/* Suggestion toggle */}
          <Show when={props.finding.suggestion}>
            <button
              onClick={() => setShowSuggestion(!showSuggestion())}
              class="text-xs text-brand hover:text-brand-hover mt-1 transition-colors"
            >
              {showSuggestion() ? 'Hide suggestion' : 'Show suggestion'}
            </button>
            <Show when={showSuggestion()}>
              <div
                class={`mt-1 p-2 rounded text-xs font-mono ${severityBadgeClass(severityColor())}`}
              >
                {props.finding.suggestion}
              </div>
            </Show>
          </Show>
        </div>
        {/* Severity badge */}
        <span
          class={`text-xs px-1.5 py-0.5 rounded-full flex-shrink-0 ${severityBadgeClass(severityColor())}`}
        >
          {props.finding.severity}
        </span>
      </div>
    </div>
  );
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * Code Review Panel.
 *
 * Displays code review results with:
 * - Summary card per reviewer (icon, name, status badge, finding counts)
 * - Expandable findings list per reviewer
 * - Each finding: severity icon, file:line, message, suggestion
 * - "Request Review" button for on-demand reviews
 * - Overall pass/fail indicator
 */
export function CodeReviewPanel(props: CodeReviewPanelProps): JSX.Element {
  const [expandedReviews, setExpandedReviews] = createSignal<Set<string>>(new Set());

  const toggleExpanded = (reviewId: string) => {
    const current = expandedReviews();
    const next = new Set(current);
    if (next.has(reviewId)) {
      next.delete(reviewId);
    } else {
      next.add(reviewId);
    }
    setExpandedReviews(next);
  };

  const overallStatus = (): string => {
    if (props.reviews.length === 0) return 'pending';
    if (props.reviews.some(r => r.status === 'failed')) return 'failed';
    if (props.reviews.some(r => r.status === 'warning')) return 'warning';
    if (props.reviews.some(r => r.status === 'pending')) return 'pending';
    return 'passed';
  };

  return (
    <div class="w-full" data-testid="code-review-panel">
      {/* Overall status header */}
      <div class="flex items-center justify-between mb-3 px-1">
        <div class="flex items-center gap-2">
          <span class="text-sm font-medium text-primary">Code Reviews</span>
          <span
            class={`text-xs px-2 py-0.5 rounded-full border ${statusBgClass(getReviewStatusColor(overallStatus() as any))}`}
          >
            <span class={statusColorClass(getReviewStatusColor(overallStatus() as any))}>
              {overallStatus() === 'passed'
                ? 'All Passed'
                : overallStatus() === 'failed'
                  ? 'Issues Found'
                  : overallStatus() === 'warning'
                    ? 'Warnings'
                    : 'Pending'}
            </span>
          </span>
        </div>
        <Show when={props.onRequestReview}>
          <button
            onClick={() => props.onRequestReview?.('general')}
            disabled={props.loading}
            class="text-xs text-brand hover:text-brand-hover transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
            data-testid="request-review-button"
          >
            Request Review
          </button>
        </Show>
      </div>

      {/* Reviewer cards */}
      <div class="space-y-2">
        <For each={props.reviews}>
          {review => {
            const isExpanded = () => expandedReviews().has(review.id);
            const counts = () => countBySeverity(review.findings);
            const sorted = () => sortFindings(review.findings);
            const statusColor = () => getReviewStatusColor(review.status);

            return (
              <div
                class={`rounded-lg border overflow-hidden transition-colors ${statusBgClass(statusColor())}`}
                data-testid={`review-card-${review.reviewerType}`}
              >
                {/* Summary row */}
                <button
                  onClick={() => review.findings.length > 0 && toggleExpanded(review.id)}
                  class={`
                    w-full flex items-center gap-3 p-3 text-left
                    transition-colors duration-200
                    ${review.findings.length > 0 ? 'cursor-pointer hover:bg-surface-hover' : 'cursor-default'}
                  `}
                  disabled={review.findings.length === 0}
                >
                  {/* Status icon */}
                  <ReviewerStatusIcon status={review.status} />

                  {/* Reviewer info */}
                  <div class="flex-1 min-w-0">
                    <div class="flex items-center gap-2">
                      <span
                        class="text-sm font-medium text-primary"
                        data-icon={getReviewerIcon(review.reviewerType)}
                      >
                        {getReviewerLabel(review.reviewerType)}
                      </span>
                    </div>
                    <div class="text-xs text-muted truncate mt-0.5">{review.summary}</div>
                  </div>

                  {/* Finding counts */}
                  <Show when={review.findings.length > 0}>
                    <div class="flex items-center gap-2 flex-shrink-0">
                      <Show when={counts().critical > 0}>
                        <span class="text-xs px-1.5 py-0.5 rounded-full bg-status-error/10 text-status-error">
                          {counts().critical}
                        </span>
                      </Show>
                      <Show when={counts().warning > 0}>
                        <span class="text-xs px-1.5 py-0.5 rounded-full bg-status-waiting/10 text-status-waiting-text">
                          {counts().warning}
                        </span>
                      </Show>
                      <Show when={counts().info > 0}>
                        <span class="text-xs px-1.5 py-0.5 rounded-full bg-status-active/10 text-status-active-text">
                          {counts().info}
                        </span>
                      </Show>
                    </div>
                  </Show>

                  {/* Expand chevron */}
                  <Show when={review.findings.length > 0}>
                    <svg
                      class={`w-4 h-4 text-muted transition-transform duration-200 ${isExpanded() ? 'rotate-180' : ''}`}
                      fill="none"
                      stroke="currentColor"
                      viewBox="0 0 24 24"
                    >
                      <path
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        stroke-width="2"
                        d="M19 9l-7 7-7-7"
                      />
                    </svg>
                  </Show>
                </button>

                {/* Expanded findings */}
                <Show when={isExpanded()}>
                  <div
                    class="border-t border-bdr/50 bg-surface-inset/50"
                    data-testid={`findings-list-${review.reviewerType}`}
                  >
                    <For each={sorted()}>{finding => <FindingRow finding={finding} />}</For>
                  </div>
                </Show>
              </div>
            );
          }}
        </For>
      </div>

      {/* Empty state */}
      <Show when={props.reviews.length === 0 && !props.loading}>
        <div class="text-center py-8 text-muted text-sm">
          No reviews yet. Click "Request Review" to start.
        </div>
      </Show>

      {/* Loading state */}
      <Show when={props.loading}>
        <div class="text-center py-8 text-muted text-sm animate-pulse">Running reviews...</div>
      </Show>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default CodeReviewPanel;
