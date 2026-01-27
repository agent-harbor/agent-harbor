/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionCard ViewModel
 *
 * Pure presentation ViewModel for the SessionCard component. Encapsulates all
 * display logic: status icon/color mapping, prompt truncation, repo name
 * extraction, branch display, date formatting, activity row computation, and
 * action button visibility.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no SolidJS or
 * framework dependencies. All calculations are synchronous and derive state
 * from session data plus external focus/selection state. Can be tested
 * entirely without a browser or DOM.
 *
 * **Usage**:
 * ```typescript
 * const vm = new SessionCardVM({
 *   session: mySession,
 *   isSelected: false,
 *   sessionStatus: 'running',
 *   activityLines: ['Thoughts: analyzing code', 'Tool usage: grep', ''],
 *   canStop: true,
 *   canCancel: true,
 * });
 *
 * vm.statusIcon;       // '●'
 * vm.statusColor;      // 'text-green-600'
 * vm.truncatedPrompt;  // 'Implement new auth...'
 * vm.showActivity;     // true
 * ```
 */

import type { Session, SessionStatus } from '~/lib/api';

// =============================================================================
// Status display configuration
// =============================================================================

/** Visual properties for a session status indicator. */
export interface StatusDisplayInfo {
  /** Unicode icon character for the status */
  icon: string;
  /** Tailwind CSS text color class for the icon */
  color: string;
  /** Tailwind CSS background color class for the status badge */
  bg: string;
}

/**
 * Maps a session status to its visual representation (icon, color, background).
 *
 * The mapping follows these conventions:
 * - Green dot: actively running
 * - Yellow dot: queued/waiting
 * - Blue dot: provisioning or resuming
 * - Orange pause: paused/pausing
 * - Red stop: stopping
 * - Gray check: completed/stopped
 * - Red cross: failed/cancelled
 *
 * @param status - The session status to map
 * @returns Visual properties for the status indicator
 */
export const getStatusDisplayInfo = (status: SessionStatus | string): StatusDisplayInfo => {
  switch (status) {
    case 'running':
      return { icon: '●', color: 'text-green-600', bg: 'bg-green-50' };
    case 'queued':
      return { icon: '●', color: 'text-yellow-600', bg: 'bg-yellow-50' };
    case 'provisioning':
      return { icon: '●', color: 'text-blue-600', bg: 'bg-blue-50' };
    case 'pausing':
    case 'paused':
      return { icon: '⏸', color: 'text-orange-600', bg: 'bg-orange-50' };
    case 'resuming':
      return { icon: '●', color: 'text-blue-600', bg: 'bg-blue-50' };
    case 'stopping':
      return { icon: '⏹', color: 'text-red-600', bg: 'bg-red-50' };
    case 'stopped':
    case 'completed':
      return { icon: '✓', color: 'text-gray-600', bg: 'bg-gray-50' };
    case 'failed':
    case 'cancelled':
      return { icon: '✗', color: 'text-red-600', bg: 'bg-red-50' };
    default:
      return { icon: '?', color: 'text-gray-600', bg: 'bg-gray-50' };
  }
};

// =============================================================================
// Pure helper functions
// =============================================================================

/** Maximum number of characters shown in the prompt before truncation. */
const PROMPT_TRUNCATION_LENGTH = 60;

/**
 * Truncates a prompt string to a maximum length, appending ellipsis if needed.
 *
 * @param prompt - The full prompt text
 * @param maxLength - Maximum character length before truncation (default: 60)
 * @returns The possibly-truncated prompt string
 */
export const truncatePrompt = (prompt: string, maxLength = PROMPT_TRUNCATION_LENGTH): string => {
  if (prompt.length > maxLength) {
    return `${prompt.slice(0, maxLength)}...`;
  }
  return prompt;
};

/**
 * Formats an ISO 8601 date string into a compact MM/DD/YYYY HH:MM display format.
 *
 * Falls back to returning the original string if parsing fails.
 *
 * @param dateString - ISO 8601 date string (e.g. '2026-01-26T10:00:00Z')
 * @returns Formatted date string (e.g. '01/26/2026 10:00')
 */
export const formatSessionDate = (dateString: string): string => {
  try {
    const date = new Date(dateString);
    const month = String(date.getMonth() + 1).padStart(2, '0');
    const day = String(date.getDate()).padStart(2, '0');
    const year = date.getFullYear();
    const hours = String(date.getHours()).padStart(2, '0');
    const minutes = String(date.getMinutes()).padStart(2, '0');

    return `${month}/${day}/${year} ${hours}:${minutes}`;
  } catch {
    return dateString;
  }
};

/**
 * Extracts a human-readable repository name from a Git URL.
 *
 * Handles URLs ending in `.git` (e.g. 'https://github.com/org/repo.git' -> 'repo')
 * and falls back to the last path segment. Returns 'Unknown' for missing/invalid URLs.
 *
 * @param url - Git repository URL, or undefined
 * @returns Repository display name
 */
export const getRepoName = (url?: string): string => {
  if (!url) return 'Unknown';
  try {
    const match = url.match(/\/([^/]+)\.git$/);
    const segment = match?.[1] ?? url.split('/').pop();
    return segment || 'Unknown';
  } catch {
    return 'Unknown';
  }
};

/**
 * Session statuses that indicate an active (in-progress) session.
 * Activity rows are only displayed for sessions in these states.
 */
const ACTIVE_STATUSES: ReadonlySet<string> = new Set([
  'running',
  'queued',
  'provisioning',
  'paused',
  'resuming',
  'stopping',
]);

/**
 * Determines whether activity rows should be displayed for a given status.
 *
 * Activity is shown for sessions that are actively running or in a transitional
 * state (queued, provisioning, paused, resuming, stopping). Terminal states
 * (completed, failed, cancelled, stopped) do not show activity.
 *
 * @param status - The current session status
 * @returns true if activity rows should be rendered
 */
export const shouldShowActivity = (status: string): boolean => {
  return ACTIVE_STATUSES.has(status);
};

// =============================================================================
// ViewModel Props Interface (output to View)
// =============================================================================

/**
 * Props interface for the SessionCardView component.
 *
 * This is the contract between the ViewModel and the View. Every value the View
 * needs to render is explicitly listed here -- no raw Session object, no context
 * reads, no side effects. The View is a pure function of these props.
 */
export interface SessionCardViewProps {
  /** Session unique identifier */
  sessionId: string;

  /** Full prompt text (used for title attribute / tooltip) */
  prompt: string;

  /** Truncated prompt text for display */
  truncatedPrompt: string;

  /** Link href for navigating to the session detail page */
  detailHref: string;

  // -- Status display --

  /** Current session status string (e.g. 'running', 'completed') */
  sessionStatus: string;

  /** Status indicator icon character */
  statusIcon: string;

  /** Tailwind CSS text color class for the status icon */
  statusColor: string;

  // -- Metadata row --

  /** Repository display name extracted from the VCS URL */
  repoName: string;

  /** Branch name, or undefined if not set */
  branch: string | undefined;

  /** Agent type string (e.g. 'claude-code') */
  agentType: string;

  /** Agent version string (e.g. 'v1.0.0') */
  agentVersion: string;

  /** ISO 8601 timestamp for the <time> element's datetime attribute */
  createdAtIso: string;

  /** Formatted date string for display (e.g. '01/26/2026 10:00') */
  createdAtFormatted: string;

  // -- Activity --

  /** Whether to show the activity rows section */
  showActivity: boolean;

  /**
   * Exactly 3 activity line strings (possibly empty strings for blank rows).
   * The third line (index 2) is highlighted in blue if non-empty.
   */
  activityLines: string[];

  // -- Actions --

  /** Whether the Stop button should be visible */
  canStop: boolean;

  /** Whether the Cancel button should be visible */
  canCancel: boolean;

  // -- Selection / Focus --

  /** Whether this card is currently selected (keyboard or click) */
  isSelected: boolean;

  // -- Callbacks --

  /** Called when the card body is clicked (selects the card) */
  onSelect: () => void;

  /** Called when the Stop button is clicked */
  onStop: () => void;

  /** Called when the Cancel button is clicked */
  onCancel: () => void;
}

// =============================================================================
// ViewModel Configuration (input)
// =============================================================================

/**
 * Configuration for constructing a SessionCardVM.
 *
 * These are the external inputs from the Connected wrapper: session data
 * plus live state from contexts and SSE subscriptions.
 */
export interface SessionCardVMConfig {
  /** The session data from the API */
  session: Session;

  /** Whether this card is currently selected (from context + keyboard state) */
  isSelected: boolean;

  /**
   * Current session status, possibly overridden by live SSE updates.
   * This may differ from `session.status` when SSE has delivered a status change.
   */
  sessionStatus: SessionStatus | string;

  /**
   * Formatted activity lines from the useSessionLiveActivity hook.
   * Array of exactly 3 strings (blank strings for empty rows).
   */
  activityLines: string[];

  /** Whether the session can be stopped (derived from live status) */
  canStop: boolean;

  /** Whether the session can be cancelled (derived from live status) */
  canCancel: boolean;

  /** Callback when the card is selected */
  onSelect: () => void;

  /** Callback when the stop button is clicked */
  onStop: () => void;

  /** Callback when the cancel button is clicked */
  onCancel: () => void;
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the SessionCard component.
 *
 * Encapsulates all display logic for a session card: status icon mapping,
 * prompt truncation, repo name extraction, date formatting, and activity
 * visibility. Produces a `SessionCardViewProps` that the View can render
 * without any business logic.
 *
 * This class is framework-agnostic and can be tested as a plain TypeScript
 * class without any DOM, SolidJS, or browser APIs.
 */
export class SessionCardVM {
  private config: SessionCardVMConfig;

  /**
   * Creates a new SessionCardVM.
   *
   * @param config - External state needed to compute view props
   */
  constructor(config: SessionCardVMConfig) {
    this.config = config;
  }

  /**
   * Updates the VM configuration (e.g. when reactive state changes).
   *
   * @param updates - Partial configuration updates
   */
  update(updates: Partial<SessionCardVMConfig>): void {
    this.config = { ...this.config, ...updates };
  }

  // -- Derived getters --

  /** Session unique identifier. */
  get sessionId(): string {
    return this.config.session.id;
  }

  /** Full prompt text. */
  get prompt(): string {
    return this.config.session.prompt;
  }

  /** Prompt text truncated for card display. */
  get truncatedPrompt(): string {
    return truncatePrompt(this.config.session.prompt);
  }

  /** Navigation href to the session detail page. */
  get detailHref(): string {
    return `/tasks/${this.config.session.id}`;
  }

  /** Current session status (live, may differ from initial). */
  get sessionStatus(): string {
    return this.config.sessionStatus;
  }

  /** Status indicator icon character. */
  get statusIcon(): string {
    return getStatusDisplayInfo(this.config.sessionStatus).icon;
  }

  /** Tailwind text color class for the status icon. */
  get statusColor(): string {
    return getStatusDisplayInfo(this.config.sessionStatus).color;
  }

  /** Status display info (icon, color, bg). */
  get statusDisplayInfo(): StatusDisplayInfo {
    return getStatusDisplayInfo(this.config.sessionStatus);
  }

  /** Repository display name extracted from the VCS URL. */
  get repoName(): string {
    return getRepoName(this.config.session.vcs.repo_url);
  }

  /** Branch name from VCS config, or undefined. */
  get branch(): string | undefined {
    return this.config.session.vcs.branch;
  }

  /** Agent type string. */
  get agentType(): string {
    return this.config.session.agent.type;
  }

  /** Agent version string. */
  get agentVersion(): string {
    return this.config.session.agent.version;
  }

  /** ISO 8601 creation timestamp for the <time> element. */
  get createdAtIso(): string {
    return this.config.session.createdAt;
  }

  /** Formatted creation date for display. */
  get createdAtFormatted(): string {
    return formatSessionDate(this.config.session.createdAt);
  }

  /** Whether activity rows should be displayed. */
  get showActivity(): boolean {
    return shouldShowActivity(this.config.sessionStatus);
  }

  /** The 3 activity lines (possibly blank). */
  get activityLines(): string[] {
    return this.config.activityLines;
  }

  /** Whether the stop button is visible. */
  get canStop(): boolean {
    return this.config.canStop;
  }

  /** Whether the cancel button is visible. */
  get canCancel(): boolean {
    return this.config.canCancel;
  }

  /** Whether this card is currently selected. */
  get isSelected(): boolean {
    return this.config.isSelected;
  }

  /** Card selection handler. */
  get onSelect(): () => void {
    return this.config.onSelect;
  }

  /** Stop button handler. */
  get onStop(): () => void {
    return this.config.onStop;
  }

  /** Cancel button handler. */
  get onCancel(): () => void {
    return this.config.onCancel;
  }

  // -- Convenience: produce the full props object --

  /**
   * Produces the complete SessionCardViewProps for the View component.
   *
   * This is a convenience method that assembles all getters into a single
   * plain object. Useful for passing to the View in the Connected wrapper.
   */
  get viewProps(): SessionCardViewProps {
    return {
      sessionId: this.sessionId,
      prompt: this.prompt,
      truncatedPrompt: this.truncatedPrompt,
      detailHref: this.detailHref,
      sessionStatus: this.sessionStatus,
      statusIcon: this.statusIcon,
      statusColor: this.statusColor,
      repoName: this.repoName,
      branch: this.branch,
      agentType: this.agentType,
      agentVersion: this.agentVersion,
      createdAtIso: this.createdAtIso,
      createdAtFormatted: this.createdAtFormatted,
      showActivity: this.showActivity,
      activityLines: this.activityLines,
      canStop: this.canStop,
      canCancel: this.canCancel,
      isSelected: this.isSelected,
      onSelect: this.onSelect,
      onStop: this.onStop,
      onCancel: this.onCancel,
    };
  }
}
