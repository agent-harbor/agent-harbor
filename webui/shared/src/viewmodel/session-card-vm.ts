/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionCard ViewModel
 *
 * Pure presentation ViewModel for the SessionCard component. Encapsulates all
 * state logic: prompt truncation, repo name extraction, branch display, date
 * formatting, activity row computation, and action button visibility.
 *
 * **Architecture Note**: ViewModels store state as ENUMS, not presentation values.
 * The View layer (SessionCardView) maps `sessionStatus` to icons/colors via a
 * View-layer status ring (ProgressDot, progressDotTone). This enables i18n and theme flexibility.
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
 * vm.sessionStatus;    // 'running' (enum - View maps to icon/color)
 * vm.truncatedPrompt;  // 'Implement new auth...'
 * vm.showActivity;     // true
 * ```
 */

import { format, t } from '../l10n';
import type {
  Session,
  SessionCacheWarmth,
  SessionOrigin,
  SessionPriority,
  SessionStatus,
  MilestoneProgressResponse,
} from '../api.js';
import { sessionOrigin } from '../api.js';
import { sessionHandleDisplay, type SessionHandleDisplay } from '../lib/session-handle.js';

/** The closed vocabulary of a report's `outcome:` line (specs/Sub-Session-Reporting.md). */
import type { SessionAccountAffinity } from './session-account-affinity-vm.js';
import { sessionUpgradeState, type SessionUpgradeState } from './session-upgrade-state-vm.js';

export type ReportedOutcome = 'done' | 'partial' | 'blocked' | 'failed';

const REPORTED_OUTCOMES: readonly ReportedOutcome[] = ['done', 'partial', 'blocked', 'failed'];

/** `value` when it is one of the four outcome words, else undefined. */
export function reportedOutcome(value: string | undefined): ReportedOutcome | undefined {
  return REPORTED_OUTCOMES.find(outcome => outcome === value);
}

// =============================================================================
// Pure helper functions
// =============================================================================

// NOTE: Status → display mapping (icons, colors, CSS classes) belongs in the View layer.
// The ViewModel exposes only the enum value `sessionStatus: SessionStatus`.
// See: components/task-details/ProgressDot.tsx (progressDotTone) for the View-layer mapping.

/** Maximum number of characters shown in the prompt before truncation. */
const PROMPT_TRUNCATION_LENGTH = 60;

/**
 * Truncates a prompt string to a maximum length, appending ellipsis if needed.
 * Missing prompts are treated as empty text so partially populated REST/mock
 * session rows cannot crash the task feed while data is still loading.
 *
 * @param prompt - The full prompt text
 * @param maxLength - Maximum character length before truncation (default: 60)
 * @returns The possibly-truncated prompt string
 */
export const truncatePrompt = (
  prompt: string | null | undefined,
  maxLength = PROMPT_TRUNCATION_LENGTH,
): string => {
  const promptText = prompt ?? '';
  if (promptText.length > maxLength) {
    return `${promptText.slice(0, maxLength)}...`;
  }
  return promptText;
};

/**
 * Derives a compact prompt title from the first meaningful content line.
 *
 * Review prompts and generated task prompts often start with Markdown/YAML
 * front matter. Displaying the `---` delimiter as the task title makes the
 * Task Details breadcrumb useless, so this helper skips front matter and blank
 * lines before truncating.
 */
export const promptDisplayTitle = (
  prompt: string | null | undefined,
  fallback: string,
  maxLength = 90,
): string => {
  const lines = (prompt ?? '').split(/\r?\n/);
  let inFrontMatter = false;
  let sawContentBeforeFrontMatter = false;

  for (const rawLine of lines) {
    const line = rawLine.trim();
    if (!line) continue;

    if (!sawContentBeforeFrontMatter && line === '---') {
      inFrontMatter = !inFrontMatter;
      continue;
    }
    if (inFrontMatter) continue;

    sawContentBeforeFrontMatter = true;
    return truncatePrompt(line, maxLength);
  }

  return fallback;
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
    // An absent or unparsable date is shown as it came, not as "NaN/NaN".
    if (Number.isNaN(date.getTime())) return dateString;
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
 * Extracts a human-readable repository name from a Git URL or local workspace path.
 *
 * Handles URLs ending in `.git` (e.g. 'https://github.com/org/repo.git' -> 'repo')
 * and falls back to the last path segment. Local sessions may not have a VCS URL,
 * so the workspace mount path is used as a second source before returning 'Unknown'.
 *
 * @param url - Git repository URL, or undefined
 * @param workspaceMountPath - Local workspace mount path, or undefined
 * @returns Repository display name
 */
/** The repository name shown when neither the URL nor the mount path names one. */
const unknownRepoLabel = (): string => format(t({ ctx: 'repository name' })`Unknown`);

export const getRepoName = (url?: string, workspaceMountPath?: string): string => {
  const basenameFromPath = (value?: string): string | undefined => {
    const trimmed = value?.replace(/[/\\]+$/, '');
    const segment = trimmed?.split(/[/\\]+/).pop();
    return segment || undefined;
  };

  if (!url) return basenameFromPath(workspaceMountPath) ?? unknownRepoLabel();
  try {
    const match = url.match(/\/([^/]+)\.git$/);
    const segment = match?.[1] ?? url.split('/').pop();
    return segment || basenameFromPath(workspaceMountPath) || unknownRepoLabel();
  } catch {
    return basenameFromPath(workspaceMountPath) ?? unknownRepoLabel();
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
  /**
   * The handle the server sent on the session record, shown as sent (WSID-AREQ1).
   * Absent when the session has none; the card then shows no handle.
   */
  handle?: SessionHandleDisplay | undefined;
  /**
   * The session's account affinity and any live rate-limit wait (`RAR6`).
   * Absent for a session on ambient credentials, which then renders as before.
   */
  accountAffinity?: SessionAccountAffinity | undefined;

  /** Full prompt text (used for title attribute / tooltip) */
  prompt: string;

  /** Truncated prompt text for display */
  truncatedPrompt: string;

  /**
   * The session's name, which titles the card instead of the prompt: its full
   * handle, `host:name` (SH-AREQ6; operator, 2026-11-30). Absent for a session
   * without a handle, or whose handle moved on, which keeps today's title.
   */
  nameTitle?: string | undefined;

  /** Link href for navigating to the session detail page */
  detailHref: string;

  /**
   * Where the session runs when it is a fleet session the local daemon lists
   * (Self-Hosted-Fleet M15): the connected server and the executor. Absent
   * for a session of this machine.
   */
  origin?: SessionOrigin | undefined;

  /**
   * The machine the session runs on, when the server knows it (a direct
   * session another machine registered names its host).
   */
  host?: string | undefined;

  // -- Status display --

  /** Current session status (enum). View layer maps this to icons/colors. */
  sessionStatus: string;
  awaitingInput?: boolean | undefined;
  awaitingInputSource?: string | undefined;
  /**
   * The upgrade state and `reconnecting` of a running session, shown beside
   * its status; `null` when there is nothing to show.
   */
  upgradeState?: SessionUpgradeState | null | undefined;
  /** The session's priority; the card shows a chip for every level but normal. */
  priority?: SessionPriority | undefined;
  /** The prompt-cache estimate; the card shows it while the agent is stopped. */
  cacheWarmth?: SessionCacheWarmth | undefined;
  failureReason?: string | undefined;
  /**
   * The agent's own `outcome:` word from its report (done | partial | blocked
   * | failed), for triage without opening the report. Undefined when the
   * report states none, or states a word outside that vocabulary.
   */
  reportedOutcome?: ReportedOutcome | undefined;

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

  /** Whether the Share button should be visible */
  canShare?: boolean;

  // -- Change summary --

  /**
   * Pre-formatted change summary for completed/terminal sessions.
   * Example: '3 files (+42 -18)'. Undefined if no change data is available.
   */
  changeSummary?: string | undefined;

  // -- Milestone progress --

  /**
   * Optional milestone progress data for running/completed sessions.
   * When provided, a compact progress bar is shown below the metadata row.
   */
  milestoneProgress?: MilestoneProgressResponse | null;

  // -- Feedback --

  /** Number of pending feedback requests for this session (0 = no badge shown) */
  pendingFeedbackCount?: number;

  /** Called when the feedback badge is clicked */
  onFeedbackClick?: () => void;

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

  /** Called when the Share button or context-menu share action is requested */
  onShare?: () => void;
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

  /** Whether this session has a branch or snapshot that can be shared */
  canShare?: boolean;

  /**
   * Pre-formatted change summary string (e.g. '3 files (+42 -18)').
   * Only meaningful for terminal session states.
   */
  changeSummary?: string | undefined;

  /** Callback when the card is selected */
  onSelect: () => void;

  /** Callback when the stop button is clicked */
  onStop: () => void;

  /** Callback when the cancel button is clicked */
  onCancel: () => void;

  /** Callback when share is requested */
  onShare?: () => void;

  /**
   * Optional milestone progress data for running/completed sessions.
   * When provided, a compact progress bar is shown below the metadata row.
   */
  milestoneProgress?: MilestoneProgressResponse | null;

  /** Number of pending feedback requests for this session */
  pendingFeedbackCount?: number;

  /** Called when the feedback badge is clicked */
  onFeedbackClick?: () => void;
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
    return this.config.session.prompt ?? '';
  }

  /**
   * Prompt text truncated for card display. A session whose prompt this
   * server does not know is titled instead: by the operator's description of
   * the launch; a fleet session listed from the daemon's lifecycle index by
   * where it runs; a direct session another machine registered (it carries
   * its agent and host, never its prompt) by its agent and host.
   */
  get truncatedPrompt(): string {
    if (this.config.session.prompt) {
      return truncatePrompt(this.config.session.prompt);
    }
    const description = this.config.session.description?.trim();
    if (description) {
      return truncatePrompt(description);
    }
    const origin = this.origin;
    if (origin) {
      const server = origin.server;
      return format(
        t({
          comment: 'A session card title. server: the fleet server the session runs on',
        })`Session on ${server}`,
      );
    }
    const host = this.host;
    const agent = this.agentType;
    return host
      ? format(
          t({
            comment:
              'A session card title. agent: the agent type, e.g. claude-code; host: the machine it runs on',
          })`${agent} on ${host}`,
        )
      : format(
          t({
            comment: 'A session card title. agent: the agent type, e.g. claude-code',
          })`${agent} session`,
        );
  }

  /** The machine the session runs on, when the server knows it. */
  /** The session's handle as the server sent it, or undefined (WSID-AREQ1). */
  get handle(): SessionHandleDisplay | undefined {
    return sessionHandleDisplay(this.config.session);
  }

  /**
   * The full handle the card is titled with (SH-AREQ6), or undefined when the
   * session holds none and keeps its prompt or description as its title.
   */
  get nameTitle(): string | undefined {
    const handle = this.handle;
    return handle && !handle.superseded ? handle.text : undefined;
  }

  get host(): string | undefined {
    return this.config.session.workspace?.host?.trim() || undefined;
  }

  /** Where the session runs, for a fleet session (see {@link sessionOrigin}). */
  get origin(): SessionOrigin | undefined {
    return sessionOrigin(this.config.session);
  }

  /** Navigation href to the session detail page. */
  get detailHref(): string {
    return `/tasks/${this.config.session.id}`;
  }

  /** Current session status (enum). View layer maps this to icons/colors. */
  get sessionStatus(): string {
    return this.config.sessionStatus;
  }

  /** Repository display name extracted from the VCS URL. */
  get repoName(): string {
    return getRepoName(this.config.session.vcs.repo_url, this.config.session.workspace?.mountPath);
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

  /** Whether the share action is visible. */
  get canShare(): boolean {
    return this.config.canShare ?? false;
  }

  /** Pre-formatted change summary for terminal sessions. */
  get changeSummary(): string | undefined {
    return this.config.changeSummary;
  }

  /** Optional milestone progress data. */
  get milestoneProgress(): MilestoneProgressResponse | null | undefined {
    return this.config.milestoneProgress;
  }

  /** Number of pending feedback requests. */
  get pendingFeedbackCount(): number | undefined {
    return this.config.pendingFeedbackCount;
  }

  /** Feedback badge click handler. */
  get onFeedbackClick(): (() => void) | undefined {
    return this.config.onFeedbackClick;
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

  /** Share action handler. */
  get onShare(): (() => void) | undefined {
    return this.config.onShare;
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
      ...(this.origin ? { origin: this.origin } : {}),
      ...(this.host ? { host: this.host } : {}),
      ...(this.handle ? { handle: this.handle } : {}),
      ...(this.nameTitle ? { nameTitle: this.nameTitle } : {}),
      sessionStatus: this.sessionStatus,
      awaitingInput: this.config.session.awaiting_input,
      awaitingInputSource: this.config.session.awaiting_input_source,
      upgradeState: sessionUpgradeState({
        ...this.config.session,
        status: this.sessionStatus,
      }),
      priority: this.config.session.priority,
      cacheWarmth: this.config.session.cacheWarmth,
      failureReason: this.config.session.failure_reason,
      reportedOutcome: reportedOutcome(this.config.session.reported_outcome),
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
      canShare: this.canShare,
      changeSummary: this.changeSummary,
      milestoneProgress: this.milestoneProgress ?? null,
      ...(this.pendingFeedbackCount != null
        ? { pendingFeedbackCount: this.pendingFeedbackCount }
        : {}),
      ...(this.onFeedbackClick != null ? { onFeedbackClick: this.onFeedbackClick } : {}),
      isSelected: this.isSelected,
      onSelect: this.onSelect,
      onStop: this.onStop,
      onCancel: this.onCancel,
      ...(this.onShare != null ? { onShare: this.onShare } : {}),
    };
  }
}
