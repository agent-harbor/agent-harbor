/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Health page's view model (M9, HLTH-AREQ3; `specs/Agent-Harbor-GUI.md` § "Health
 * Page"): the issue order, each row's fix state, the buttons and their accessible names,
 * and the one live-region message. It is plain TypeScript with no JSX and no DOM, so the
 * states are unit-tested (`__tests__/health-page.test.ts`). The Solid component
 * (`health-page.tsx`) only maps this model to elements.
 *
 * The types mirror `src/main/health/health-model.ts`, which is what the preload bridge
 * delivers. The renderer never sees a path, a token or a command.
 */

export type HealthSeverity = 'info' | 'warning' | 'error';

export type HealthFixAction =
  | 'fix-accessibility'
  | 'fix-screen-recording'
  | 'fix-proxy-trust'
  | 'fix-daemon';

/** An issue as the main process sends it. */
export interface RendererIssue {
  id: string;
  severity: HealthSeverity;
  summary: string;
  detail?: string;
  fix?: { action: HealthFixAction; interactive: boolean };
}

/** The state of one row's fix, as the page tracks it. */
export type FixStatus =
  | { kind: 'idle' }
  | { kind: 'running'; interactive: boolean }
  | { kind: 'succeeded' }
  | { kind: 'needs-user-action'; message: string; nextSteps: string[] }
  | { kind: 'failed'; message: string };

export type FixStates = Readonly<Record<string, FixStatus>>;

/** What the main process reports after a Fix click. */
export interface FixOutcome {
  state: 'succeeded' | 'needs-user-action' | 'failed';
  message: string;
  nextSteps: string[];
}

export interface HealthPageInput {
  status: 'ok' | 'cli-unavailable';
  issues: RendererIssue[];
  appVersion: string;
  fixStates: FixStates;
  /** True while a re-check runs: the Re-check button is disabled. */
  checking?: boolean;
  /** The one message the polite live region announces, if any. */
  announcement?: string;
}

/** The button label for each fix, named by the action, as the spec gives it. */
export const FIX_LABELS: Record<HealthFixAction, string> = {
  'fix-accessibility': 'Request Accessibility access',
  'fix-screen-recording': 'Request Screen Recording access',
  'fix-proxy-trust': 'Repair proxy trust',
  'fix-daemon': 'Restart the Agent Harbor daemon',
};

/** The fixes whose row offers Open System Settings once the user must act. */
const SETTINGS_ACTIONS: readonly HealthFixAction[] = ['fix-accessibility', 'fix-screen-recording'];

const SEVERITY_RANK: Record<HealthSeverity, number> = { error: 0, warning: 1, info: 2 };

const SEVERITY_LABELS: Record<HealthSeverity, string> = {
  error: 'Error',
  warning: 'Warning',
  info: 'Info',
};

/** A glyph for each severity. It is decorative: the word is what is read. */
const SEVERITY_GLYPHS: Record<HealthSeverity, string> = {
  error: '✖',
  warning: '▲',
  info: 'ℹ',
};

export const EMPTY_TEXT = 'No issues found on this computer.';

/** Issues ordered error, warning, info, then by id. */
export function orderIssues(issues: readonly RendererIssue[]): RendererIssue[] {
  return [...issues].sort((left, right) => {
    const rank = SEVERITY_RANK[left.severity] - SEVERITY_RANK[right.severity];
    if (rank !== 0) {
      return rank;
    }
    return left.id < right.id ? -1 : left.id > right.id ? 1 : 0;
  });
}

/** Whether a Fix button for `issue` may be pressed now. */
export function canStartFix(issue: RendererIssue, states: FixStates): boolean {
  if (!issue.fix) {
    return false;
  }
  if (states[issue.id]?.kind === 'running') {
    return false;
  }
  if (issue.fix.interactive) {
    // Interactive fixes raise an OS dialog or need the user at the screen: one at a time.
    for (const [id, status] of Object.entries(states)) {
      if (id !== issue.id && status.kind === 'running' && status.interactive) {
        return false;
      }
    }
  }
  return true;
}

/** Mark an issue's fix as running. */
export function startFix(states: FixStates, issueId: string, interactive: boolean): FixStates {
  return { ...states, [issueId]: { kind: 'running', interactive } };
}

/** Record what a Fix click came to. */
export function applyFixResult(states: FixStates, issueId: string, outcome: FixOutcome): FixStates {
  const status: FixStatus =
    outcome.state === 'succeeded'
      ? { kind: 'succeeded' }
      : outcome.state === 'needs-user-action'
        ? { kind: 'needs-user-action', message: outcome.message, nextSteps: outcome.nextSteps }
        : { kind: 'failed', message: outcome.message };
  return { ...states, [issueId]: status };
}

/** The Fix button of a row, or `null` when the row has none in its current state. */
export interface FixButton {
  /** The visible text. */
  text: string;
  /** The accessible name: the visible text and the issue summary. */
  accessibleName: string;
  disabled: boolean;
}

export interface RowModel {
  id: string;
  testId: string;
  /** The id of the row's status element, the focus target after a fix. */
  statusId: string;
  severity: HealthSeverity;
  severityLabel: string;
  severityGlyph: string;
  summary: string;
  /** The expandable detail, when the issue has one. */
  detail: string | null;
  /** The remedy text for an issue with no fix. */
  remedy: string | null;
  /** The `ah ...` command the remedy names, for a Copy command button; `null` if none. */
  copyCommand: string | null;
  fix: FixButton | null;
  status: { text: string };
  nextSteps: string[];
  openSettings: boolean;
  recheck: boolean;
}

export interface PageModel {
  heading: 'Health';
  recheck: { text: 'Re-check'; disabled: boolean };
  liveRegion: { role: 'status'; ariaLive: 'polite'; text: string };
  emptyText: string | null;
  footer: string;
  rows: RowModel[];
}

function fixButtonFor(
  issue: RendererIssue,
  status: FixStatus | undefined,
  states: FixStates,
): FixButton | null {
  if (!issue.fix) {
    return null;
  }
  const label = FIX_LABELS[issue.fix.action];
  if (status?.kind === 'running') {
    return {
      text: 'Working…',
      accessibleName: `Working…: ${issue.summary}`,
      disabled: true,
    };
  }
  if (status?.kind === 'needs-user-action' || status?.kind === 'succeeded') {
    return null;
  }
  const text = status?.kind === 'failed' ? 'Retry' : label;
  return {
    text,
    accessibleName: `${text}: ${issue.summary}`,
    disabled: !canStartFix(issue, states),
  };
}

/** The first `ah …` command a remedy quotes in backticks, if it quotes one. */
export function remedyCommand(remedy: string | null): string | null {
  const match = remedy?.match(/`(ah [^`]+)`/);
  return match?.[1] ?? null;
}

function rowFor(issue: RendererIssue, states: FixStates): RowModel {
  const status = states[issue.id];
  const needsUser = status?.kind === 'needs-user-action';
  const statusText =
    status?.kind === 'running'
      ? 'Working…'
      : status?.kind === 'needs-user-action' || status?.kind === 'failed'
        ? status.message
        : '';
  return {
    id: issue.id,
    testId: `health-issue-${issue.id}`,
    statusId: `health-status-${issue.id}`,
    severity: issue.severity,
    severityLabel: SEVERITY_LABELS[issue.severity],
    severityGlyph: SEVERITY_GLYPHS[issue.severity],
    summary: issue.summary,
    detail: issue.detail ?? null,
    remedy: issue.fix ? null : (issue.detail ?? null),
    copyCommand: issue.fix ? null : remedyCommand(issue.detail ?? null),
    fix: fixButtonFor(issue, status, states),
    status: { text: statusText },
    nextSteps: needsUser ? status.nextSteps : [],
    openSettings:
      needsUser && issue.fix !== undefined && SETTINGS_ACTIONS.includes(issue.fix.action),
    recheck: needsUser,
  };
}

/** The whole page, as the component draws it. */
export function buildPageModel(input: HealthPageInput): PageModel {
  const issues = orderIssues(input.issues);
  return {
    heading: 'Health',
    recheck: { text: 'Re-check', disabled: input.checking === true },
    liveRegion: { role: 'status', ariaLive: 'polite', text: input.announcement ?? '' },
    emptyText: input.status === 'ok' && issues.length === 0 ? EMPTY_TEXT : null,
    footer: `Agent Harbor ${input.appVersion}`,
    rows: issues.map(issue => rowFor(issue, input.fixStates)),
  };
}
