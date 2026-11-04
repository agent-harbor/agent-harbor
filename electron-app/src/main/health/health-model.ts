/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Electron Health page's main-process model (M9, HLTH-AREQ3;
 * `specs/Agent-Harbor-GUI.md` § "Health Page", data-source decision).
 *
 * The main process runs `ah health --checks all --json` and the `ah health fix-*`
 * actions through an injected command runner, validates the reply against the
 * `schemaVersion: 1` contract the GA8 registry prints (`specs/CLI/repo.md` § "Check
 * registry and issues"), and sends the renderer only the allow-listed fields of each
 * issue. The renderer names an issue id, never a command: the argv of a fix comes from
 * this process's own last validated reply and is refused unless it is exactly
 * `ah health <allow-listed action>`.
 *
 * This module has no `electron` import, so the contract is unit-tested directly
 * (`src/main/__tests__/health.test.ts`). The window and IPC wiring live in
 * `health-window.ts`.
 */

/** The `schemaVersion` of the registry reply this page understands. */
export const HEALTH_SCHEMA_VERSION = 1;

/** A fix, or a refresh, is killed after this long (the spec's 120 s). */
export const HEALTH_COMMAND_TIMEOUT_MS = 120_000;

/**
 * The fix actions the renderer may name. `fix-proxy-trust` and `fix-daemon` are
 * allowed here, as the spec's list says, and each must be a subcommand of GA8's CLI.
 */
export const HEALTH_FIX_ACTIONS = [
  'fix-accessibility',
  'fix-screen-recording',
  'fix-proxy-trust',
  'fix-daemon',
] as const;

export type HealthFixAction = (typeof HEALTH_FIX_ACTIONS)[number];

/** The id of the one issue shown when `ah` cannot be run or its output is not a reply. */
export const HEALTH_CLI_UNAVAILABLE_ID = 'health.cli-unavailable';

/** Maximum issues read from one reply; a longer list is cut here. */
const MAX_ISSUES = 200;
/** Caps on the text that reaches the renderer (characters). */
const MAX_ID_LENGTH = 128;
const MAX_SUMMARY_LENGTH = 300;
const MAX_DETAIL_LENGTH = 1000;
const MAX_NEXT_STEPS = 5;

const ID_PATTERN = /^[a-z0-9][a-z0-9._-]{0,127}$/i;
const SEVERITIES = new Set(['info', 'warning', 'error']);
const CHECK_IDS = new Set(['desktop', 'daemon', 'proxy-trust']);

/** The Accessibility and Screen Recording panes the Open System Settings button opens. */
const SETTINGS_URLS: Partial<Record<HealthFixAction, string>> = {
  'fix-accessibility':
    'x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility',
  'fix-screen-recording':
    'x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture',
};

export type HealthSeverity = 'info' | 'warning' | 'error';

/** An issue as the renderer receives it: the allow-listed fields only. */
export interface RendererIssue {
  id: string;
  severity: HealthSeverity;
  summary: string;
  detail?: string;
  fix?: { action: HealthFixAction; interactive: boolean };
}

/** An issue as this process keeps it: the renderer's fields, and the argv the reply named. */
export interface ValidatedIssue extends RendererIssue {
  /** Set only when the reply named a fix that passed the allow-list and the argv check. */
  fixArgv?: readonly string[];
}

export type ParsedReply = { ok: true; issues: ValidatedIssue[] } | { ok: false; reason: string };

/** What a command produced: the exit status and stdout, or that it never started. */
export type CommandResult =
  | { kind: 'exited'; code: number | null; stdout: string }
  | { kind: 'spawn-failed'; reason: string };

/** A started command: its result, and a way to kill it. */
export interface RunningCommand {
  done: Promise<CommandResult>;
  kill(): void;
}

/** Starts `program` with `args`. Injected so tests run a scripted fake, never a real `ah`. */
export type CommandStart = (program: string, args: readonly string[]) => RunningCommand;

// Redactions applied to every string that reaches the renderer, in order. They are a
// last line of defence behind the allow-list: the registry should not print a secret,
// but a hostile or buggy reply must not reach the page with one.
const REDACTIONS: readonly [RegExp, string][] = [
  [/[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/g, '[redacted]'],
  [/(^|[\s`'"(=])(?:~|\/|[A-Za-z]:\\)[^\s`'")]*/g, '$1[path]'],
  [/AhUiToken\s+\S+/g, '[redacted]'],
  [/Bearer\s+\S+/gi, '[redacted]'],
  [/\b(?:sk|pk|ghp|gho|xox[abp])[-_][A-Za-z0-9_-]{8,}/g, '[redacted]'],
  [/[A-Za-z0-9+/_=-]{24,}/g, '[redacted]'],
];

/**
 * Make a reply string safe to show: remove control characters, redact secret-shaped
 * values and paths, collapse whitespace and cap the length. Returns `undefined` when the
 * value is not a string or is empty after cleaning.
 */
export function cleanText(value: unknown, maxLength: number): string | undefined {
  if (typeof value !== 'string') {
    return undefined;
  }
  // Control characters (C0 and C1) become spaces; a loop keeps the lint rule quiet about
  // control characters in a regular expression.
  let text = Array.from(value, character => {
    const code = character.codePointAt(0) ?? 0;
    return code < 0x20 || (code >= 0x7f && code <= 0x9f) ? ' ' : character;
  }).join('');
  for (const [pattern, replacement] of REDACTIONS) {
    text = text.replace(pattern, replacement);
  }
  text = text.replace(/\s+/g, ' ').trim();
  if (text.length === 0) {
    return undefined;
  }
  return text.length > maxLength ? `${text.slice(0, maxLength - 1)}…` : text;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isFixAction(value: unknown): value is HealthFixAction {
  return typeof value === 'string' && (HEALTH_FIX_ACTIONS as readonly string[]).includes(value);
}

/**
 * Validate one issue of a reply. Returns `null` for an issue that is not usable (no
 * plain id, an unknown severity, no summary). A fix that is not allow-listed, or whose
 * argv is not `ah health <action>`, is dropped and the issue stays as remedy text only.
 */
function validateIssue(entry: unknown): ValidatedIssue | null {
  if (!isRecord(entry) || typeof entry.id !== 'string' || entry.id.length > MAX_ID_LENGTH) {
    return null;
  }
  if (!ID_PATTERN.test(entry.id)) {
    return null;
  }
  if (typeof entry.severity !== 'string' || !SEVERITIES.has(entry.severity)) {
    return null;
  }
  const summary = cleanText(entry.summary, MAX_SUMMARY_LENGTH);
  if (summary === undefined) {
    return null;
  }
  const issue: ValidatedIssue = {
    id: entry.id,
    severity: entry.severity as HealthSeverity,
    summary,
  };
  const detail = cleanText(entry.detail, MAX_DETAIL_LENGTH);
  if (detail !== undefined) {
    issue.detail = detail;
  }
  if (isRecord(entry.fix) && isFixAction(entry.fix.action)) {
    const action = entry.fix.action;
    const argv = entry.fix.argv;
    const named =
      Array.isArray(argv) &&
      argv.length === 3 &&
      argv[0] === 'ah' &&
      argv[1] === 'health' &&
      argv[2] === action;
    if (named) {
      issue.fix = { action, interactive: entry.fix.interactive === true };
      issue.fixArgv = ['ah', 'health', action];
    }
  }
  return issue;
}

/**
 * Read a `schemaVersion: 1` reply. Anything else, including output that is not JSON, is
 * `{ ok: false }` with the reason, and the caller shows the synthetic issue instead.
 */
export function parseHealthReply(stdout: string): ParsedReply {
  let raw: unknown;
  try {
    raw = JSON.parse(stdout);
  } catch {
    return { ok: false, reason: 'the output is not JSON' };
  }
  if (!isRecord(raw)) {
    return { ok: false, reason: 'the output is not an object' };
  }
  if (raw.schemaVersion !== HEALTH_SCHEMA_VERSION) {
    return { ok: false, reason: 'the reply has an unsupported schemaVersion' };
  }
  if (!Array.isArray(raw.issues)) {
    return { ok: false, reason: 'the reply has no issues list' };
  }
  const seen = new Set<string>();
  const issues: ValidatedIssue[] = [];
  for (const entry of raw.issues.slice(0, MAX_ISSUES)) {
    const issue = validateIssue(entry);
    if (issue && !seen.has(issue.id)) {
      seen.add(issue.id);
      issues.push(issue);
    }
  }
  return { ok: true, issues };
}

/** The renderer's view of an issue: the allow-listed fields and nothing else. */
export function toRendererIssue(issue: ValidatedIssue): RendererIssue {
  const rendered: RendererIssue = {
    id: issue.id,
    severity: issue.severity,
    summary: issue.summary,
  };
  if (issue.detail !== undefined) {
    rendered.detail = issue.detail;
  }
  if (issue.fix) {
    rendered.fix = { action: issue.fix.action, interactive: issue.fix.interactive };
  }
  return rendered;
}

/** The registry check an issue belongs to, from its id (`desktop.x` → `desktop`). */
export function checkOf(issueId: string): string {
  return issueId.split('.')[0] ?? '';
}

/** The Open System Settings pane for a fix, or `null` when the fix has none. */
export function settingsUrlFor(action: HealthFixAction): string | null {
  return SETTINGS_URLS[action] ?? null;
}

/** The synthetic issue shown when `ah` cannot be run or its reply is not valid. */
function unavailableIssue(reason: string): RendererIssue {
  const detail = cleanText(reason, MAX_DETAIL_LENGTH);
  const issue: RendererIssue = {
    id: HEALTH_CLI_UNAVAILABLE_ID,
    severity: 'error',
    summary: "Agent Harbor's command-line tool could not be run",
  };
  if (detail !== undefined) {
    issue.detail = detail;
  }
  return issue;
}

/** What the page shows: the issues, and whether `ah` answered. */
export interface HealthSnapshot {
  status: 'ok' | 'cli-unavailable';
  appVersion: string;
  issues: RendererIssue[];
}

/** Why a fix did not succeed. The renderer maps these to its own wording. */
export type FixFailureReason =
  | 'unknown-issue'
  | 'already-running'
  | 'another-fix-running'
  | 'timed-out'
  | 'cannot-run'
  | 'unparsable-output'
  | 'exit-status'
  | 'change-failed'
  | 'still-reported'
  | 'recheck-failed';

/** The result of a Fix click, as the renderer receives it. */
export interface FixResult {
  issueId: string;
  state: 'succeeded' | 'needs-user-action' | 'failed';
  message: string;
  nextSteps: string[];
  reason?: FixFailureReason;
  /** The issues after the fix: the renderer replaces its list with these. */
  issues: RendererIssue[];
}

/** The text of each failure, in the page's voice. Never the raw output of a command. */
const FAILURE_MESSAGES: Record<FixFailureReason, string> = {
  'unknown-issue': 'That issue is no longer listed, so it cannot be fixed from here.',
  'already-running': 'This fix is already running.',
  'another-fix-running': 'Another fix that needs the screen is running. Wait for it to finish.',
  'timed-out': 'The fix did not finish within 2 minutes and was stopped.',
  'cannot-run': "Agent Harbor's command-line tool could not be run.",
  'unparsable-output': 'The fix finished, but its result could not be read.',
  'exit-status': 'The fix did not complete.',
  'change-failed': 'A change the fix makes did not happen.',
  'still-reported': 'The fix ran, but the check still reports the problem.',
  'recheck-failed': 'The fix ran, but its check could not be run again.',
};

type RunOutcome =
  | { kind: 'exited'; code: number | null; stdout: string }
  | { kind: 'spawn-failed'; reason: string }
  | { kind: 'timed-out' };

type Classified =
  | { kind: 'done' }
  | { kind: 'needs-user-action'; message: string; nextSteps: string[] }
  | { kind: 'failed'; reason: FixFailureReason; nextSteps: string[] };

const NEEDS_USER_ACTION_MESSAGES: Partial<Record<HealthFixAction, string>> = {
  'fix-accessibility':
    'Agent Harbor asked macOS for the permission. Finish the step below to continue.',
  'fix-screen-recording':
    'Agent Harbor asked macOS for the permission. Finish the step below to continue.',
  'fix-daemon': 'The daemon needs your action. Finish the step below to restart it.',
  'fix-proxy-trust': 'This change needs you at this Mac. Finish the step below to continue.',
};

const DONE_OUTCOMES: Partial<Record<HealthFixAction, readonly string[]>> = {
  'fix-accessibility': ['granted', 'already-granted', 'not-applicable'],
  'fix-screen-recording': ['granted', 'already-granted', 'not-applicable'],
  'fix-daemon': ['already-current', 'restarted', 'started', 'not-applicable'],
};

function nextStepsOf(report: Record<string, unknown>): string[] {
  const steps = Array.isArray(report.next_steps) ? report.next_steps : [];
  return steps
    .slice(0, MAX_NEXT_STEPS)
    .map(step => cleanText(step, MAX_DETAIL_LENGTH))
    .filter((step): step is string => step !== undefined);
}

function changesOf(report: Record<string, unknown>): Record<string, unknown>[] {
  return Array.isArray(report.changes) ? report.changes.filter(isRecord) : [];
}

/**
 * Map one fix's exit status and JSON to what the page shows. A fix is `done` only on exit
 * `0` with an outcome the action allows; the JSON outcome and exit status are otherwise
 * read as the spec's `needs-user-action` (exit `1`, the user must act) or `failed`.
 */
export function classifyFix(
  action: HealthFixAction,
  code: number | null,
  stdout: string,
): Classified {
  let parsed: unknown;
  try {
    parsed = JSON.parse(stdout);
  } catch {
    return { kind: 'failed', reason: 'unparsable-output', nextSteps: [] };
  }
  if (!isRecord(parsed)) {
    return { kind: 'failed', reason: 'unparsable-output', nextSteps: [] };
  }
  const changes = changesOf(parsed);
  const changeFailed = changes.some(
    change => change.outcome === 'failed' || change.outcome === 'declined',
  );

  if (action === 'fix-proxy-trust') {
    if (code === 0) {
      return { kind: 'done' };
    }
    const needsConsole = changes.some(change => change.reason === 'needs-console-user');
    if (needsConsole) {
      const steps = changes
        .map(change => cleanText(change.detail, MAX_DETAIL_LENGTH))
        .filter((step): step is string => step !== undefined)
        .slice(0, MAX_NEXT_STEPS);
      return {
        kind: 'needs-user-action',
        message: NEEDS_USER_ACTION_MESSAGES[action]!,
        nextSteps: steps,
      };
    }
    return {
      kind: 'failed',
      reason: changeFailed ? 'change-failed' : 'exit-status',
      nextSteps: [],
    };
  }

  const outcome = typeof parsed.outcome === 'string' ? parsed.outcome : '';
  if (outcome === 'needs-user-action') {
    return {
      kind: 'needs-user-action',
      message: NEEDS_USER_ACTION_MESSAGES[action]!,
      nextSteps: nextStepsOf(parsed),
    };
  }
  if (code === 0 && (DONE_OUTCOMES[action] ?? []).includes(outcome)) {
    return { kind: 'done' };
  }
  return {
    kind: 'failed',
    reason: changeFailed ? 'change-failed' : 'exit-status',
    nextSteps: nextStepsOf(parsed),
  };
}

/** Reads a check's reply from a finished run, or says why it cannot. */
function readReply(outcome: RunOutcome): ParsedReply {
  if (outcome.kind === 'timed-out') {
    return { ok: false, reason: 'the check did not finish within 2 minutes' };
  }
  if (outcome.kind === 'spawn-failed') {
    return { ok: false, reason: outcome.reason };
  }
  return parseHealthReply(outcome.stdout);
}

function describe(error: unknown): string {
  return error instanceof Error ? error.message : 'unknown error';
}

/**
 * The main process's health state: the last validated reply, the fixes in flight, and
 * the single entry point the window's IPC handlers call.
 */
export class HealthController {
  private readonly ahBinary: string;
  private readonly appVersion: string;
  private readonly start: CommandStart;
  private readonly timeoutMs: number;

  /** The issues of the last validated reply, with the argv each fix was named with. */
  private issues: ValidatedIssue[] = [];
  /** The fix running for each issue id: at most one per issue. */
  private readonly running = new Map<string, Promise<FixResult>>();
  /** The issue whose interactive fix is running, if any: interactive fixes run one at a time. */
  private interactiveIssue: string | null = null;

  constructor(options: {
    ahBinary: string;
    appVersion: string;
    start: CommandStart;
    timeoutMs?: number;
  }) {
    this.ahBinary = options.ahBinary;
    this.appVersion = options.appVersion;
    this.start = options.start;
    this.timeoutMs = options.timeoutMs ?? HEALTH_COMMAND_TIMEOUT_MS;
  }

  /** Run `ah health --checks all --json` and return what the page shows. */
  async snapshot(): Promise<HealthSnapshot> {
    const parsed = readReply(await this.run(['health', '--checks', 'all', '--json']));
    if (!parsed.ok) {
      this.issues = [];
      return {
        status: 'cli-unavailable',
        appVersion: this.appVersion,
        issues: [unavailableIssue(parsed.reason)],
      };
    }
    this.issues = parsed.issues;
    return {
      status: 'ok',
      appVersion: this.appVersion,
      issues: this.rendererIssues(),
    };
  }

  /**
   * Run the fix of one listed issue: `ah health <action> --json --yes` (the click is the
   * confirmation, `specs/Agent-Harbor-GUI.md` § "Health Page"). A successful fix re-runs
   * the issue's check and succeeds only when the issue is gone from it.
   */
  fix(issueId: string): Promise<FixResult> {
    const issue = this.issues.find(candidate => candidate.id === issueId);
    if (!issue?.fix || !issue.fixArgv) {
      return Promise.resolve(this.failure(issueId, 'unknown-issue'));
    }
    if (this.running.has(issueId)) {
      return Promise.resolve(this.failure(issueId, 'already-running'));
    }
    const interactive = issue.fix.interactive;
    if (interactive && this.interactiveIssue !== null) {
      return Promise.resolve(this.failure(issueId, 'another-fix-running'));
    }
    if (interactive) {
      this.interactiveIssue = issueId;
    }
    const work = this.execute(issueId, issue.fix.action).finally(() => {
      this.running.delete(issueId);
      if (this.interactiveIssue === issueId) {
        this.interactiveIssue = null;
      }
    });
    this.running.set(issueId, work);
    return work;
  }

  /** The Open System Settings pane for a listed issue's fix, or `null`. */
  settingsUrl(issueId: string): string | null {
    const issue = this.issues.find(candidate => candidate.id === issueId);
    return issue?.fix ? settingsUrlFor(issue.fix.action) : null;
  }

  private async execute(issueId: string, action: HealthFixAction): Promise<FixResult> {
    const outcome = await this.run(['health', action, '--json', '--yes']);
    if (outcome.kind === 'timed-out') {
      return this.failure(issueId, 'timed-out');
    }
    if (outcome.kind === 'spawn-failed') {
      return this.failure(issueId, 'cannot-run');
    }
    const classified = classifyFix(action, outcome.code, outcome.stdout);
    if (classified.kind === 'needs-user-action') {
      return {
        issueId,
        state: 'needs-user-action',
        message: classified.message,
        nextSteps: classified.nextSteps,
        issues: this.rendererIssues(),
      };
    }
    if (classified.kind === 'failed') {
      return this.failure(issueId, classified.reason, classified.nextSteps);
    }
    return this.recheck(issueId);
  }

  /** Re-run only the issue's check, and report success only when the issue is gone. */
  private async recheck(issueId: string): Promise<FixResult> {
    const check = checkOf(issueId);
    const scoped = CHECK_IDS.has(check);
    const args = scoped
      ? ['health', '--checks', check, '--json']
      : ['health', '--checks', 'all', '--json'];
    const parsed = readReply(await this.run(args));
    if (!parsed.ok) {
      return this.failure(issueId, 'recheck-failed');
    }
    this.issues = scoped
      ? [...this.issues.filter(issue => checkOf(issue.id) !== check), ...parsed.issues]
      : parsed.issues;
    if (this.issues.some(issue => issue.id === issueId)) {
      return this.failure(issueId, 'still-reported');
    }
    return {
      issueId,
      state: 'succeeded',
      message: 'Fixed. It is no longer listed.',
      nextSteps: [],
      issues: this.rendererIssues(),
    };
  }

  private failure(issueId: string, reason: FixFailureReason, nextSteps: string[] = []): FixResult {
    return {
      issueId,
      state: 'failed',
      message: FAILURE_MESSAGES[reason],
      nextSteps,
      reason,
      issues: this.rendererIssues(),
    };
  }

  private rendererIssues(): RendererIssue[] {
    return this.issues.map(toRendererIssue);
  }

  /**
   * Run `ah` with `args`, killing it after the timeout. The result is what the process
   * printed, never a rejection, so every caller maps a failure to a page state.
   */
  private async run(args: readonly string[]): Promise<RunOutcome> {
    let command: RunningCommand;
    try {
      command = this.start(this.ahBinary, args);
    } catch (error) {
      return { kind: 'spawn-failed', reason: describe(error) };
    }
    let timer: ReturnType<typeof setTimeout> | undefined;
    const timedOut = new Promise<RunOutcome>(resolve => {
      timer = setTimeout(() => {
        command.kill();
        resolve({ kind: 'timed-out' });
      }, this.timeoutMs);
    });
    const finished = command.done.then(
      (result): RunOutcome =>
        result.kind === 'exited'
          ? { kind: 'exited', code: result.code, stdout: result.stdout }
          : { kind: 'spawn-failed', reason: result.reason },
      (error: unknown): RunOutcome => ({ kind: 'spawn-failed', reason: describe(error) }),
    );
    try {
      return await Promise.race([finished, timedOut]);
    } finally {
      clearTimeout(timer);
    }
  }
}
