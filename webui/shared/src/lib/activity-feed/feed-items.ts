/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The normalized model the activity feed renders
 * (specs/Design-System/WebUI/activity-feed-gui.md, §1): the production
 * presentation rows (`presentActivity`, AFP-AREQ1..6) joined back to their
 * source events, with what every style needs precomputed once: the author
 * (FST-1) and the operator colour index (FST-4), the model and its provider
 * (FST-7, FST-11), where the model mark goes (FST-9), relative paths
 * (FST-14), clamped output, diffs, exit codes, questions.
 *
 * Every fact of a row stays reachable: `row` is the production row itself, `children` its
 * members (groups, turn summaries, hidden runs), `allLines` the unclamped
 * output.
 */

import {
  cleanCallOutput,
  presentActivity,
  type ActivityCategory,
  type ActivityRow,
  type ActivityRowState,
  type Verbosity,
} from '../activity-presentation.js';
import { format, t, tn } from '../../l10n';
import { modelDisplayName } from '../model-display-name.js';
import { exactBytes, formatBytes, lineCountLabel } from '../pipe-bytes.js';

// =============================================================================
// Types
// =============================================================================

/** What a style renders a row as (activity-feed-gui.md §1.3). */
export type FeedKind =
  /** The agent's (or a sub-agent's) prose. */
  | 'message'
  /** A thought (reasoning), clamped per verbosity. */
  | 'thought'
  /** A human's message: `self` or another `operator`. */
  | 'user'
  /** A tool call: read, search, any other tool. */
  | 'tool'
  /** A shell command (category `command`). */
  | 'command'
  /** A file edit, with its diff when the events carry one. */
  | 'edit'
  /** A coalesced run of tool calls (expandable: `children`). */
  | 'group'
  /** Level 0: one turn's work folded (expandable: `children`). */
  | 'summary'
  /** A sub-agent: its call, prompt, completion and report merged. */
  | 'subagent'
  /** A question or approval the agent is blocked on (or was). */
  | 'question'
  /** A run of technical events left out (`· N hidden ·`, expandable). */
  | 'hidden'
  /** A technical event shown (Everything, or a revealed hidden run's member). */
  | 'technical'
  /** The completion summary: the agent's last message of the session. */
  | 'completed'
  /** An anti-halting diagnostic, recovery, or interactive PTY intervention. */
  | 'anti-halting'
  | 'other';

export type AuthorRole = 'self' | 'operator' | 'agent' | 'subagent' | 'system';

export interface FeedAuthor {
  role: AuthorRole;
  /** "You", "Alice Moreau", "Agent", "Explore", "System". */
  name: string;
  /** The identity the colour index hashes (account id, else display name); humans and sub-agents. */
  id?: string;
  /** `operator` only: 0..7, the `--author-operator-N` token (FST-4). */
  operatorIndex?: number;
  /** One or two letters for the person mark (FST-10); a role letter for the others. */
  initials: string;
}

export type ModelProvider = 'anthropic' | 'openai' | 'google' | 'xai' | 'unknown';

export interface FeedModel {
  /** The raw model id, as the events named it. */
  id: string;
  /** `modelDisplayName(id)` ("Sonnet 4.5"), else the id. */
  friendly: string;
  provider: ModelProvider;
}

export interface FeedDiffLine {
  type: '+' | '-' | ' ';
  text: string;
}

export interface FeedDiff {
  /** Workspace-relative path. */
  path: string;
  added: number;
  removed: number;
  /** The diff's body lines (no `---`/`+++`/`@@` headers), when the events carry the text. */
  lines?: FeedDiffLine[];
  /** `new file` / `deleted file` when the unified diff says so; absent for a whole-file write over an existing file (removed lines unknown). */
  change?: 'added' | 'deleted' | 'modified';
}

export interface FeedQuestionChoice {
  id?: string;
  label: string;
  description?: string;
  recommended?: boolean;
}

export interface FeedQuestion {
  prompt: string;
  /** `single_choice`, `multi_choice`, `confirmation`, `free_form`. */
  questionKind: string;
  choices: FeedQuestionChoice[];
  /** A later resume or human input released it. */
  answered: boolean;
  /** Who answered: the author of the first human input after it, else the resuming participant. */
  answeredBy?: FeedAuthor;
  /** The answer's text (that human input), when known. Same as `answerText` (kept for round-2 renderers). */
  answer?: string;
  /** The answer's text, when known (the human input that released the question). */
  answerText?: string;
  /**
   * The id of the user item that carries the answer (its text equals
   * `answerText`); that item has `answerOf` = this question's id. A renderer
   * shows the answer once: in the question (and skips or folds the user
   * item), or as the user item (and the question only says "answered").
   */
  answerItemId?: string;
  /** The index in `choices` the answer picks (its label or id starts the answer), when one does. */
  answerChoice?: number;
}

/** One fact of an entry's details panel (level 2, FST-25). */
export interface FeedFact {
  label: string;
  value: string;
  /** Show the value in the mono face (commands, ids, JSON). */
  mono?: boolean;
  /** The exact value behind a formatted one (`1,234 bytes` behind `~1.2 KB`): the value's tooltip. */
  title?: string;
}

/** How a pipeline stage ended (FST-27); `unknown` when the agent did not report it (FST-28). */
export type FeedStageStatus = 'success' | 'failure' | 'skipped' | 'running' | 'unknown';

export interface FeedPipelineStage {
  /** The stage's command text. */
  command: string;
  /** The operator BEFORE this stage (`null` for the first). */
  op: '|' | '&&' | '||' | ';' | null;
  exitCode: number | null;
  /** Bytes this stage wrote (on the pipe after it); null when unreported. */
  outputBytes: number | null;
  skipped: boolean;
  status: FeedStageStatus;
  /**
   * Round 4 (FST-B-21/22), when the agent captured them: what the stage
   * wrote to stdout (the bytes on the pipe after it, binary or text), its
   * stderr text and size, and how long it ran.
   */
  stdout?: Uint8Array;
  stderr?: string;
  stderrBytes?: number;
  durationMs?: number;
}

/** Structured evidence carried by an anti-halting feed item. */
export interface FeedAntiHaltingEvidence {
  stdoutTail?: string[];
  blockedState?: string;
  processTree?: string[];
  levels?: string[];
  bundlePath?: string;
  diagnosisId?: string;
  stalledForSecs?: number;
  extensionCount?: number;
  degraded?: boolean;
  signal?: number;
  repetitionCount?: number;
  linesDropped?: number;
  totalBytes?: number;
  redirectPath?: string;
}

/** Semantic severity tone for an anti-halting row. */
export type FeedAntiHaltingSeverity = 'info' | 'warning' | 'danger' | 'success';

/** Structured metadata for an `anti-halting` feed item. */
export interface FeedAntiHalting {
  eventKind: string;
  classification: string;
  confidencePct?: number;
  diagnosticLevel?: string;
  command?: string;
  commandId?: string;
  pid?: number;
  summary: string;
  recoveryAction?: string;
  feedback?: string;
  evidence?: FeedAntiHaltingEvidence;
  /** True when a live interactive subprocess PTY is attachable (not yet returned/ended). */
  ptyAttachable: boolean;
  /** Non-empty when a matching `command_returned` closed this command's interactive wait. */
  returnedOutcome?: 'handed_back' | 'exited' | 'killed';
  /** Exit status when returned with outcome `exited`. */
  returnedExitStatus?: number;
  /** Semantic status tone for the View layer. */
  severity: FeedAntiHaltingSeverity;
}

/** A shell pipeline or command chain (FST-27/28). */
export interface FeedPipeline {
  stages: FeedPipelineStage[];
  /** `wire`: the event's own `pipeline_stages`; `parsed`: split from the command, statuses unreported. */
  source: 'wire' | 'parsed';
}

export interface FeedItem {
  /** The production row's id (`event:12`, `group:3`, `hidden:0`): stable across levels. */
  id: string;
  kind: FeedKind;
  /** The production row's category (`read`, `search`, `command`…). */
  category: ActivityCategory;
  author: FeedAuthor;
  /** The model behind the row (agent and sub-agent rows only; FST-11). */
  model?: FeedModel;
  /**
   * FST-9: show the mark on this row: the first of a run of the same author
   * and model, or a model change. Never for `system`.
   */
  showMark: boolean;
  /** A new run starts here: author or model differs from the previous non-system sibling. */
  runStart: boolean;
  /** The author (role + identity) differs from the previous non-system sibling. */
  authorChange: boolean;
  state: ActivityRowState;
  /** The row's title with workspace paths made relative (`Read(src/lib.rs)`, `Ran 3 commands`). */
  title: string;
  /** The production title, unchanged. */
  rawTitle: string;
  /** The result line / subjects / summary parts (`Read 8 lines`, `+13 −1`, `Done (4 tool uses · 2s)`). */
  detail: string;
  /** `Read`, `Bash`, `Edit`, `Agent`…; a group's or summary's whole title. */
  verb: string;
  /** What the verb acts on: a relative path, the command, the pattern; a group's detail. */
  subject: string;
  /** The absolute path, for the tooltip (FST-14). */
  fullPath?: string;
  /** The tool's name as the agent called it. */
  tool?: string;
  /** The shell command a call ran. */
  command?: string;
  /** A non-zero (or zero) exit code the call reported; absent when it reported none. */
  exitCode?: number;
  /** The row's text clamped per the level (`row.clampLines`): output, thought, report, message. */
  outputLines: string[];
  /** `allLines.length - outputLines.length`: what `… +N lines` says (FST-12). */
  moreLines: number;
  /** Every line of the row's text (shown when the `+N lines` toggle is on). */
  allLines: string[];
  /** Parallel to `allLines`: a line that reads as an error (heuristic: no stream split in the events). */
  stderrLines: boolean[];
  /** Any stderr-looking line, or the call failed with output. */
  hasStderr: boolean;
  diff?: FeedDiff;
  /** The full prose (markdown) of a message, thought, user input, question, report, or a call's output. */
  text: string;
  question?: FeedQuestion;
  /** Structured anti-halting metadata for `anti-halting` feed rows. */
  antiHalting?: FeedAntiHalting;
  /** `endMs - startMs`. */
  durationMs: number;
  startMs: number;
  endMs: number;
  /** Failed calls in the row (a group's members included). */
  failed: number;
  /** Nesting depth in the tree (0 top level). */
  depth: number;
  /** `62B · 2 lines` for a call's output, minus what `detail` already says (AFP-AREQ3b); '' when none. */
  sizeLabel: string;
  /** `hidden`: whether the production feed shows its marker at this level. */
  marker?: boolean;
  /** `hidden`: how many events it holds. */
  hiddenCount?: number;
  /** `subagent`: the sub-agent's name (its description / task name). */
  subagentName?: string;
  /** `subagent`: the prompt it was started with (FST-B-44: shown with its response when open). */
  subagentPrompt?: string;
  /** Level 3: the source event types. */
  sources?: string[];
  /** The members (group, summary, hidden): expand on click. */
  children: FeedItem[];
  /** The production row (every fact of today). */
  row: ActivityRow;
  /** `HH:MM:SS` (24 h, the production feed's `formatTimestamp`) of `startMs`; '' when unknown (FST-21). */
  timeLabel: string;
  /** The full local date and time of `startMs`, plus the duration when > 0; '' when unknown. */
  timeTitle: string;
  /** The source wire event(s), exactly as received: a call and its result, a group's members' (FST-24 step 4). */
  rawEvents: unknown[];
  /** The details panel's facts, in order (FST-25). */
  facts: FeedFact[];
  /** A shell pipeline or chain (≥ 2 stages) (FST-27). */
  pipeline?: FeedPipeline;
  /** A call's full output as the event carried it (the output inspector's text); '' when none. */
  output: string;
  /**
   * A user item that answers a question: the question item's id (its
   * `question.answerItemId` is this item's id, `question.answerText` this
   * item's text). Lets a renderer show the answer once.
   */
  answerOf?: string;
  /** A message's or user input's raw `citations` (a conversation turn's sources); `CitationChips` validates them. */
  citations?: unknown;
  /** A message's or user input's links into the app (`{ href, label, title }`: the fork that served a turn). */
  links?: FeedLink[];
}

/** A link into the app an event carries (drawn with the citations, `CitationChips`). */
export interface FeedLink {
  href: string;
  label: string;
  title?: string;
}

export interface FeedOptions {
  /** The viewer: user inputs with this id or name are `self` (FST-1). */
  self?: { id?: string; name?: string };
  /** Strip this prefix from paths; detected from the events when absent. */
  workspaceRoot?: string;
  /** Present a finished session (no running rows). Default false (as the stories' sessions are). */
  live?: boolean;
  /**
   * The agent's last message is the completion summary (FEED-34). Default
   * true; false for a conversation, whose last reply completes nothing.
   */
  completion?: boolean;
}

// =============================================================================
// Event helpers
// =============================================================================

type AnyEvent = Record<string, unknown>;

const str = (value: unknown): string => (typeof value === 'string' ? value : '');
const NO_EXIT_CODE = 4294967295;

/** The user names the recorders give the session's own operator. */
const SELF_NAMES = new Set(['', 'you', 'native-session']);

function toolArgs(event: AnyEvent): Record<string, unknown> {
  const args = event['tool_args'] ?? event['args'];
  if (args && typeof args === 'object') return args as Record<string, unknown>;
  if (typeof args === 'string') {
    try {
      const parsed = JSON.parse(args) as unknown;
      if (parsed && typeof parsed === 'object') return parsed as Record<string, unknown>;
    } catch {
      /* not JSON */
    }
  }
  return {};
}

const callIdOf = (event: AnyEvent): string =>
  str(event['tool_execution_id']) || str(event['tool_call_id']) || str(event['toolCallId']);

/**
 * The sub-agent call an event belongs to, when the event says so: Claude
 * Code's `parent_tool_use_id` (its stream-json field for a sub-agent's
 * messages), the normalized feed's `subAgentId`. The recordings' wire events
 * interleave sub-agent work without such a field, so there it is the merged
 * sub-agent row only.
 */
const subagentCallOf = (event: AnyEvent): string =>
  str(event['parent_tool_use_id']) || str(event['subAgentId']);

function namedModel(event: AnyEvent): string {
  const real = (value: unknown) => {
    const text = str(value).trim();
    return text && !/^(?:unknown|default)$/i.test(text) ? text : '';
  };
  const own = real(event['model']);
  if (own) return own;
  if (str(event['type']) === 'orchestration' && str(event['kind']) === 'model_selected') {
    const payload = event['payload'];
    if (payload && typeof payload === 'object') {
      return real((payload as Record<string, unknown>)['model']);
    }
  }
  return '';
}

/** The provider a model id belongs to (FST-7). */
export function providerOf(model: string): ModelProvider {
  const id = model.toLowerCase();
  if (/anthropic|claude|opus|sonnet|haiku|fable/.test(id)) return 'anthropic';
  if (/openai|gpt|codex|(^|\/)o\d/.test(id)) return 'openai';
  if (/google|gemini|gemma/.test(id)) return 'google';
  if (/xai|grok/.test(id)) return 'xai';
  return 'unknown';
}

export function feedModel(id: string): FeedModel {
  return { id, friendly: modelDisplayName(id) || id, provider: providerOf(id) };
}

/** FNV-1a, 32-bit (FST-4). */
export function fnv1a(text: string): number {
  let hash = 0x811c9dc5;
  for (const byte of new TextEncoder().encode(text)) {
    hash ^= byte;
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash >>> 0;
}

export function initialsOf(name: string): string {
  const words = name
    .trim()
    .split(/[\s._-]+/)
    .filter(Boolean);
  if (words.length === 0) return '?';
  if (words.length === 1) return words[0]!.charAt(0).toUpperCase();
  return (words[0]!.charAt(0) + words[words.length - 1]!.charAt(0)).toUpperCase();
}

function linesOf(text: string): string[] {
  if (!text) return [];
  return text.replace(/\n+$/, '').split('\n');
}

/**
 * `62 B · 2 lines` for a call's output, each fact once (AFP-AREQ3b): a part
 * the row's detail already states (`Read 8 lines`, `1.2 KB`) is left out.
 */
function sizeLabelOf(output: string, detail: string): string {
  const count = linesOf(output).length;
  const parts: string[] = [];
  if (!/\d(?:\.\d+)?\s?(?:B|KB|MB)\b/.test(detail)) {
    parts.push(formatBytes(new TextEncoder().encode(output).length));
  }
  if (!/\d+ lines?\b/.test(detail)) parts.push(lineCountLabel(count));
  return parts.join(' · ');
}

/** A line that reads as an error or a warning (compilers, test runners, shells). */
const STDERR_LINE =
  /^\s*(?:error(?:\[\w+\])?:|warning:|fatal:|panicked|thread '.*' panicked|Error:|ERROR\b|FAILED\b|-->\s|\^+|Exit code [1-9]|.*: (?:command )?not found|.*No such file or directory)/;

/** Whether an output line reads as stderr (the heuristic of `stderrLines`; the events carry no stream split). */
export function isStderrLine(line: string): boolean {
  return STDERR_LINE.test(line);
}

/** The exit code a call reported: its own field, else what its output says. */
function exitCodeOf(events: AnyEvent[]): number | undefined {
  for (const event of events) {
    const code = event['exit_code'];
    if (typeof code === 'number' && code !== NO_EXIT_CODE) return code;
  }
  for (const event of events) {
    const output = str(event['tool_output']) || str(event['output']);
    const found =
      /^Process exited with code (-?\d+)/m.exec(output)?.[1] ??
      /^\s*Exit code (\d+)/.exec(output)?.[1];
    if (found !== undefined) return Number(found);
  }
  return undefined;
}

// =============================================================================
// Paths
// =============================================================================

function detectWorkspaceRoot(events: readonly AnyEvent[]): string {
  for (const event of events) {
    const cwd = /\bcwd=(\S+)/.exec(str(event['message']))?.[1];
    if (cwd) return cwd.endsWith('/') ? cwd : `${cwd}/`;
  }
  for (const event of events) {
    const args = toolArgs(event);
    const path = str(event['file_path']) || str(args['file_path']) || str(args['path']);
    const root = /^(\/workspace\/[^/]+\/)/.exec(path)?.[1];
    if (root) return root;
  }
  return '';
}

function relative(path: string, root: string): string {
  if (root && path.startsWith(root)) return path.slice(root.length);
  return path;
}

// =============================================================================
// Diffs
// =============================================================================

function parseUnifiedDiff(text: string): Pick<FeedDiff, 'lines' | 'change'> {
  const lines: FeedDiffLine[] = [];
  let change: FeedDiff['change'] = 'modified';
  let inHunk = false;
  for (const line of text.split('\n')) {
    if (line.startsWith('new file mode')) change = 'added';
    else if (line.startsWith('deleted file mode')) change = 'deleted';
    if (line.startsWith('@@')) {
      inHunk = true;
      continue;
    }
    if (!inHunk) continue;
    if (line.startsWith('+')) lines.push({ type: '+', text: line.slice(1) });
    else if (line.startsWith('-')) lines.push({ type: '-', text: line.slice(1) });
    else if (line.startsWith(' ')) lines.push({ type: ' ', text: line.slice(1) });
    else if (line.startsWith('diff --git')) inHunk = false;
  }
  return { lines, change };
}

function diffOf(events: AnyEvent[], path: string, root: string): FeedDiff | undefined {
  let added: number | undefined;
  let removed = 0;
  let parsed: Pick<FeedDiff, 'lines' | 'change'> | undefined;
  for (const event of events) {
    const type = str(event['type']);
    if (type === 'file_edit') {
      if (typeof event['lines_added'] === 'number') {
        added = (added ?? 0) + event['lines_added'];
        removed += typeof event['lines_removed'] === 'number' ? event['lines_removed'] : 0;
      }
      const preview = str(event['diff_preview']);
      if (preview && !parsed) parsed = parseUnifiedDiff(preview);
    } else if (type === 'diff' && !parsed) {
      const oldLines = linesOf(str(event['old_text']));
      const newLines = linesOf(str(event['new_text']));
      parsed = {
        lines: [
          ...oldLines.map(text => ({ type: '-' as const, text })),
          ...newLines.map(text => ({ type: '+' as const, text })),
        ],
        change: oldLines.length === 0 ? 'added' : newLines.length === 0 ? 'deleted' : 'modified',
      };
    }
  }
  if (added === undefined && !parsed) {
    // A whole-file write (Claude Code's Write: `content`, no diff event): its lines are
    // all added; a new file when the result says so, else a replacement (removed unknown).
    for (const event of events) {
      const content = str(toolArgs(event)['content']);
      if (str(event['type']) !== 'tool_use' || !content) continue;
      const output = events.map(e => str(e['tool_output']) || str(e['output'])).join('\n');
      parsed = { lines: linesOf(content).map(text => ({ type: '+' as const, text })) };
      if (/\bcreated\b/i.test(output)) parsed.change = 'added';
      break;
    }
  }
  if (added === undefined && !parsed) return undefined;
  const lines = parsed?.lines;
  const diff: FeedDiff = {
    path: relative(path, root),
    added: added ?? lines?.filter(l => l.type === '+').length ?? 0,
    removed: added !== undefined ? removed : (lines?.filter(l => l.type === '-').length ?? 0),
  };
  if (lines && lines.length) diff.lines = lines;
  if (parsed?.change) diff.change = parsed.change;
  return diff;
}

// =============================================================================
// Times (FST-21/22)
// =============================================================================

/** The feed's time format: 24 h `HH:MM:SS`. */
const TIME_FORMAT = new Intl.DateTimeFormat('en-US', {
  hour12: false,
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
});

const DATE_TIME_FORMAT = new Intl.DateTimeFormat('en-US', {
  weekday: 'short',
  year: 'numeric',
  month: 'short',
  day: 'numeric',
  hour12: false,
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
});

/** `HH:MM:SS`, or '' for an unknown time (0). */
export function timeLabelOf(ms: number): string {
  return ms > 0 ? TIME_FORMAT.format(new Date(ms)) : '';
}

/** The full local date and time, with milliseconds: `Sun, Nov 22, 2026, 14:13:20.512`. */
export function fullTimeOf(ms: number): string {
  if (!(ms > 0)) return '';
  return `${DATE_TIME_FORMAT.format(new Date(ms))}.${String(Math.floor(ms) % 1000).padStart(3, '0')}`;
}

/** A duration at millisecond precision: `840 ms`, `2.400 s`, `2 m 05.120 s`. */
export function formatMs(ms: number): string {
  const n = Math.max(0, Math.round(ms));
  if (n < 1000) return `${n} ms`;
  if (n < 60_000) return `${(n / 1000).toFixed(3)} s`;
  const minutes = Math.floor(n / 60_000);
  return `${minutes} m ${((n % 60_000) / 1000).toFixed(3).padStart(6, '0')} s`;
}

function timeTitleOf(startMs: number, durationMs: number): string {
  if (!(startMs > 0)) return '';
  const when = DATE_TIME_FORMAT.format(new Date(startMs));
  if (!(durationMs > 0)) return when;
  const duration = formatMs(durationMs);
  return format(
    t({
      comment: 'when: the full date and time; duration: how long it took (2.400 s)',
    })`${when} · took ${duration}`,
  );
}

/**
 * The newest entry (FST-21): the id of the last top-level item that has a
 * time and is not a system row or a hidden run. Its time is always visible;
 * every other entry's shows on hover and focus. '' when none.
 */
export function newestItemId(items: readonly FeedItem[]): string {
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i]!;
    if (item.startMs > 0 && item.author.role !== 'system' && item.kind !== 'hidden') return item.id;
  }
  return '';
}

// =============================================================================
// Pipelines and chains (FST-27/28)
// =============================================================================

type StageOp = FeedPipelineStage['op'];

/**
 * A shell command split on its top-level `|`, `&&`, `||`, `;` (and line
 * breaks, as `;`), respecting quotes, escapes, `$(…)`, `(…)`, `{…}` and
 * backquotes; `|&` is a pipe, `>|` and `;;` are not operators. A here-doc
 * (`<<`) is not split. One element when the command is not a pipeline.
 */
export function splitCommand(command: string): { command: string; op: StageOp }[] {
  if (/<</.test(command)) return [{ command: command.trim(), op: null }];
  const out: { command: string; op: StageOp }[] = [];
  let current = '';
  let op: StageOp = null;
  let quote: string | null = null;
  let depth = 0;
  const push = (next: StageOp) => {
    const text = current.trim();
    if (text) {
      out.push({ command: text, op: out.length ? op : null });
      op = next;
    } else if (next && next !== ';') {
      op = next;
    }
    current = '';
  };
  for (let i = 0; i < command.length; i++) {
    const c = command[i]!;
    if (quote) {
      current += c;
      if (c === '\\' && quote !== "'" && i + 1 < command.length) current += command[++i];
      else if (c === quote) quote = null;
      continue;
    }
    if (c === '\\' && i + 1 < command.length) {
      current += c + command[++i];
      continue;
    }
    if (c === '"' || c === "'" || c === '`') {
      quote = c;
      current += c;
      continue;
    }
    if (c === '(' || c === '{') depth++;
    else if ((c === ')' || c === '}') && depth > 0) depth--;
    else if (depth === 0) {
      const two = command.slice(i, i + 2);
      if (two === '&&' || two === '||') {
        push(two);
        i++;
        continue;
      }
      if (c === '|' && command[i - 1] !== '>') {
        push('|');
        if (command[i + 1] === '&') i++;
        continue;
      }
      if (c === ';') {
        if (command[i + 1] === ';') {
          current += ';;';
          i++;
          continue;
        }
        push(';');
        continue;
      }
      if (c === '\n') {
        push(';');
        continue;
      }
    }
    current += c;
  }
  push(null);
  return out.length ? out : [{ command: command.trim(), op: null }];
}

/** A stage's status as text, so status is never colour only (FEED-1): `ok`, `exit 1`, `skipped`, `running`, `—`. */
export function stageStatusLabel(stage: Pick<FeedPipelineStage, 'status' | 'exitCode'>): string {
  switch (stage.status) {
    case 'success':
      return format(t({ ctx: 'pipeline stage status' })`ok`);
    case 'failure': {
      const code = String(stage.exitCode ?? '?');
      return format(
        t({
          ctx: 'pipeline stage status',
          comment: 'code: the exit code, or ? when unknown',
        })`exit ${code}`,
      );
    }
    case 'skipped':
      return format(t({ ctx: 'pipeline stage status' })`skipped`);
    case 'running':
      return format(t({ ctx: 'pipeline stage status' })`running`);
    default:
      return '—';
  }
}

function wireStagesOf(events: AnyEvent[]): AnyEvent[] | undefined {
  for (const event of events) {
    const stages = event['pipeline_stages'];
    if (Array.isArray(stages) && stages.length) return stages as AnyEvent[];
  }
  return undefined;
}

/**
 * A wire stage's captured streams (round 4, FST-B-21/22): `stdout` (text) or
 * `stdout_base64` (bytes), `stderr`, `stderr_bytes`, `duration_ms`. Absent
 * from the recordings: nothing is invented for them (FST-28).
 */
function capturedStageOf(
  stage: AnyEvent,
): Pick<FeedPipelineStage, 'stdout' | 'stderr' | 'stderrBytes' | 'durationMs'> {
  const out: Pick<FeedPipelineStage, 'stdout' | 'stderr' | 'stderrBytes' | 'durationMs'> = {};
  if (typeof stage['stdout'] === 'string') out.stdout = new TextEncoder().encode(stage['stdout']);
  else if (typeof stage['stdout_base64'] === 'string') {
    const raw = atob(stage['stdout_base64']);
    out.stdout = Uint8Array.from(raw, c => c.charCodeAt(0));
  }
  if (typeof stage['stderr'] === 'string' && stage['stderr']) out.stderr = stage['stderr'];
  if (typeof stage['stderr_bytes'] === 'number') out.stderrBytes = stage['stderr_bytes'];
  else if (out.stderr) out.stderrBytes = new TextEncoder().encode(out.stderr).length;
  if (typeof stage['duration_ms'] === 'number') out.durationMs = stage['duration_ms'];
  return out;
}

function pipelineOf(
  command: string,
  events: AnyEvent[],
  exitCode: number | undefined,
  state: ActivityRowState,
): FeedPipeline | undefined {
  const parsed = splitCommand(command);
  const wire = wireStagesOf(events);
  if (wire) {
    const aligned = parsed.length === wire.length;
    const stages = wire.map((stage, i): FeedPipelineStage => {
      const code = typeof stage['exit_code'] === 'number' ? stage['exit_code'] : null;
      const skipped = stage['skipped'] === true;
      const bytes = typeof stage['output_bytes'] === 'number' ? stage['output_bytes'] : null;
      const captured = capturedStageOf(stage);
      return {
        ...captured,
        command: aligned ? parsed[i]!.command : str(stage['command']),
        op: aligned ? parsed[i]!.op : i === 0 ? null : '|',
        exitCode: code,
        outputBytes: bytes,
        skipped,
        status: skipped
          ? 'skipped'
          : code === null
            ? state === 'running'
              ? 'running'
              : 'unknown'
            : code === 0
              ? 'success'
              : 'failure',
      };
    });
    return stages.length > 1 ? { stages, source: 'wire' } : undefined;
  }
  if (parsed.length < 2) return undefined;
  const last = parsed.length - 1;
  const stages = parsed.map((stage, i): FeedPipelineStage => {
    // Only the overall exit is known; it belongs to the last stage (FST-28).
    const code = i === last && exitCode !== undefined ? exitCode : null;
    return {
      command: stage.command,
      op: stage.op,
      exitCode: code,
      outputBytes: null,
      skipped: false,
      status:
        code !== null
          ? code === 0
            ? 'success'
            : 'failure'
          : i === last && state === 'running'
            ? 'running'
            : 'unknown',
    };
  });
  return { stages, source: 'parsed' };
}

// =============================================================================
// Facts (FST-25)
// =============================================================================

/** Every source event of a row: its own, and its members' (recursively), in order. */
function eventIndicesOf(row: ActivityRow): number[] {
  const all = new Set<number>(row.events);
  const walk = (rows: readonly ActivityRow[]) => {
    for (const member of rows) {
      for (const index of member.events) all.add(index);
      walk(member.members);
    }
  };
  walk(row.members);
  return [...all].sort((a, b) => a - b);
}

const json = (value: unknown): string => {
  try {
    return JSON.stringify(value, null, 2) ?? '';
  } catch {
    return String(value);
  }
};

const byteLength = (text: string) => new TextEncoder().encode(text).length;

/** `3 events`: a count of source events (the Hidden and Source events facts). */
const eventCountLabel = (count: number) =>
  format(tn('{$count :number} event', '{$count :number} events', { count }));

function cwdOf(events: AnyEvent[]): string {
  for (const event of events) {
    const args = toolArgs(event);
    const cwd =
      str(event['cwd']) ||
      str(event['workdir']) ||
      str(args['cwd']) ||
      str(args['workdir']) ||
      str(args['working_directory']);
    if (cwd) return cwd;
  }
  return '';
}

/** The usage and request facts of LLM events (technical rows): model, tokens, cost. */
function llmFacts(events: AnyEvent[], add: (label: string, value: string, mono?: boolean) => void) {
  for (const event of events) {
    const type = str(event['type']);
    if (!/^(?:llm_|turn_complete|usage)/.test(type)) continue;
    const parts: string[] = [];
    const model = str(event['model']);
    if (model) parts.push(`model ${model}`);
    for (const [key, value] of Object.entries(event)) {
      if (typeof value !== 'number' && typeof value !== 'boolean') continue;
      if (/token|cost|count|price|usd|estimated|has/i.test(key))
        parts.push(`${key} ${String(value)}`);
    }
    for (const key of ['role', 'source', 'stop_reason', 'responseSummary']) {
      const value = str(event[key]);
      if (value) parts.push(`${key} ${value}`);
    }
    if (parts.length) add(type, parts.join(' · '), true);
  }
}

/** "Exit code": a fact two cases add. */
const exitCodeLabel = () => format(t({ ctx: 'activity row fact' })`Exit code`);

/**
 * Every fact of an item, for its details panel: each label (`ctx` "activity
 * row fact") and the words of each value in the current locale; machine
 * values (kinds, states, roles, ids, event types, paths) as they are.
 */
function factsOf(item: FeedItem, raw: AnyEvent[], own: AnyEvent[]): FeedFact[] {
  const facts: FeedFact[] = [];
  const add = (label: string, value: string, mono = false, title = '') => {
    if (!value) return;
    const fact: FeedFact = { label, value };
    if (mono) fact.mono = true;
    if (title) fact.title = title;
    facts.push(fact);
  };
  const { row, author } = item;
  add(
    format(t({ ctx: 'activity row fact' })`Entry`),
    [
      item.kind,
      item.category !== item.kind && item.category,
      item.pipeline && pipelineKindOf(item.pipeline),
      row.kind !== 'event' && row.kind,
    ]
      .filter(Boolean)
      .join(' · '),
  );
  add(format(t({ ctx: 'activity row fact' })`Row id`), item.id, true);
  if (item.failed) {
    const count = item.failed;
    add(
      format(t({ ctx: 'activity row fact' })`Status`),
      `${item.state} · ${format(tn('{$count :number} failed call', '{$count :number} failed calls', { count }))}`,
    );
  } else add(format(t({ ctx: 'activity row fact' })`Status`), item.state);
  if (author.role === 'subagent') {
    add(
      format(t({ ctx: 'activity row fact' })`Sub-agent`),
      `${author.name}${author.id ? ` · ${author.id}` : ''}`,
    );
    if (item.subagentName && item.subagentName !== author.name)
      add(format(t({ ctx: 'activity row fact' })`Task`), item.subagentName);
  } else {
    add(
      format(t({ ctx: 'activity row fact' })`Author`),
      `${author.name}${author.id ? ` · ${author.id}` : ''} (${author.role})`,
    );
  }
  if (item.model) {
    add(
      format(t({ ctx: 'activity row fact' })`Model`),
      item.model.friendly !== item.model.id
        ? `${item.model.friendly} · ${item.model.id}`
        : item.model.id,
    );
  }
  if (row.model && row.model !== item.model?.id)
    add(format(t({ ctx: 'activity row fact' })`Row model`), row.model, true);
  add(format(t({ ctx: 'activity row fact' })`Tool`), item.tool ?? '', true);
  add(format(t({ ctx: 'activity row fact' })`Command`), item.command ?? '', true);
  add(format(t({ ctx: 'activity row fact' })`Working directory`), cwdOf(own), true);
  add(format(t({ ctx: 'activity row fact' })`Path`), item.fullPath ?? '', true);
  if (item.exitCode !== undefined) add(exitCodeLabel(), String(item.exitCode), true);
  else if (own.some(e => e['exit_code'] === NO_EXIT_CODE)) {
    add(exitCodeLabel(), format(t({ ctx: 'an exit code' })`not reported`));
  }
  add(format(t({ ctx: 'activity row fact' })`Started`), fullTimeOf(item.startMs));
  if (item.endMs > item.startMs)
    add(format(t({ ctx: 'activity row fact' })`Ended`), fullTimeOf(item.endMs));
  if (item.durationMs > 0)
    add(format(t({ ctx: 'activity row fact' })`Duration`), formatMs(item.durationMs));
  if (item.output) {
    const lines = linesOf(item.output).length;
    const n = byteLength(item.output);
    add(
      format(t({ ctx: 'activity row fact' })`Output`),
      `${formatBytes(n)} · ${lineCountLabel(lines)}`,
      false,
      exactBytes(n),
    );
  }
  const stderr = item.stderrLines.filter(Boolean).length;
  if (stderr) {
    const count = stderr;
    add(
      format(t({ ctx: 'activity row fact' })`Stderr`),
      format(
        tn(
          '{$count :number} line (marked: the events carry no stream split)',
          '{$count :number} lines (marked: the events carry no stream split)',
          { count },
        ),
      ),
    );
  }
  for (const event of own) {
    const metrics = event['output_metrics'];
    if (metrics && typeof metrics === 'object') {
      const m = metrics as Record<string, unknown>;
      const keys = ['bytes', 'lines', 'tokens', 'stderr_bytes'].filter(
        key => typeof m[key] === 'number',
      );
      // The metrics by their wire names (`lines 42`, `stderr 1.2 KB`).
      add(
        format(t({ ctx: 'activity row fact' })`Output metrics`),
        keys
          .map(key => {
            const n = m[key] as number;
            return key === 'bytes'
              ? formatBytes(n)
              : key === 'stderr_bytes'
                ? `stderr ${formatBytes(n)}`
                : `${key} ${n.toLocaleString('en-US')}`;
          })
          .join(' · '),
        false,
        keys
          .filter(key => /bytes/.test(key))
          .map(key => `${key.replace('_', ' ')}: ${exactBytes(m[key] as number)}`)
          .join('\n'),
      );
    }
  }
  if (item.pipeline) {
    const count = item.pipeline.stages.length;
    const stages = format(tn('{$count :number} stage', '{$count :number} stages', { count }));
    const source =
      item.pipeline.source === 'wire'
        ? format(t`stage results reported by the agent`)
        : format(t`parsed from the command; stage results not reported`);
    add(
      pipelineKindOf(item.pipeline) === 'pipeline'
        ? format(t({ ctx: 'activity row fact' })`Pipeline`)
        : format(t({ ctx: 'activity row fact' })`Chain`),
      `${stages} · ${source}`,
    );
  }
  if (item.diff) {
    const change = item.diff.change ? ` · ${item.diff.change}` : '';
    add(
      format(t({ ctx: 'activity row fact' })`Diff`),
      `${item.diff.path} · +${item.diff.added} −${item.diff.removed}${change}`,
      true,
    );
  }
  if (item.question) {
    const q = item.question;
    const count = q.choices.length;
    add(
      format(t({ ctx: 'activity row fact' })`Question`),
      `${q.questionKind} · ${format(tn('{$count :number} choice', '{$count :number} choices', { count }))}`,
    );
    add(format(t({ ctx: 'activity row fact' })`Request`), str(own[0]?.['request']), true);
    add(format(t({ ctx: 'activity row fact' })`Answered`), answeredFact(q));
  }
  if (item.kind === 'user' || item.kind === 'message' || item.kind === 'thought') {
    const count = item.text.length;
    add(
      format(t({ ctx: 'activity row fact' })`Text`),
      `${lineCountLabel(item.allLines.length)} · ${format(tn('{$count :number} character', '{$count :number} characters', { count }))}`,
    );
  }
  for (const event of own) {
    if (str(event['type']) !== 'user_input') continue;
    add(format(t({ ctx: 'activity row fact' })`Input type`), str(event['input_type']));
    add(format(t({ ctx: 'activity row fact' })`User id`), str(event['user_id']), true);
    add(format(t({ ctx: 'activity row fact' })`User name`), str(event['user_name']));
  }
  for (const event of own) {
    if (str(event['type']) !== 'orchestration') continue;
    add(
      format(t({ ctx: 'activity row fact' })`Orchestration`),
      [str(event['kind']), str(event['description'])].filter(Boolean).join(' · '),
    );
    if (event['payload'] !== undefined)
      add(format(t({ ctx: 'activity row fact' })`Payload`), json(event['payload']), true);
  }
  if (item.children.length) {
    const count = item.children.length;
    add(
      format(t({ ctx: 'activity row fact' })`Members`),
      format(tn('{$count :number} row', '{$count :number} rows', { count })),
    );
  }
  if (item.kind === 'hidden')
    add(format(t({ ctx: 'activity row fact' })`Hidden`), eventCountLabel(item.hiddenCount ?? 0));
  llmFacts(item.kind === 'technical' ? raw : own, add);
  const types = raw.map(event => str(event['type']) || '?');
  add(
    format(t({ ctx: 'activity row fact' })`Source events`),
    `${(item.sources ?? [...new Set(types)]).join(', ')} · ${eventCountLabel(raw.length)}`,
    true,
  );
  const call =
    own.find(event => str(event['type']) === 'tool_use') ?? own.find(e => e['tool_args']);
  if (call) {
    const args = call['tool_args'] ?? call['args'];
    if (args !== undefined)
      add(
        format(t({ ctx: 'activity row fact' })`Tool input`),
        typeof args === 'string' ? args : json(args),
        true,
      );
  }
  return facts;
}

/** The Answered fact: by whom and what (`by Ann “Yes”`), `yes`, or `no (open)`. */
function answeredFact(q: FeedQuestion): string {
  if (!q.answered) return format(t({ ctx: 'a question is answered' })`no (open)`);
  const parts: string[] = [];
  if (q.answeredBy) {
    const name = q.answeredBy.name;
    parts.push(format(t({ comment: 'name: who answered the question' })`by ${name}`));
  }
  if (q.answerText) {
    const answer = q.answerText;
    parts.push(format(t({ comment: 'answer: the answer, as written' })`“${answer}”`));
  }
  return parts.join(' ') || format(t({ ctx: 'a question is answered' })`yes`);
}

// =============================================================================
// Building
// =============================================================================

const TOOL_CATEGORIES = new Set<ActivityCategory>(['read', 'search', 'tool']);

interface Context {
  events: AnyEvent[];
  root: string;
  self: { id?: string; name?: string };
  /** Session model at each event, sub-agent events left out. */
  models: string[];
  /** Operator identity → colour index (FST-4), filled in transcript order. */
  operatorIndex: Map<string, number>;
  /** Sub-agent call id → the model its events name. */
  subagentModels: Map<string, string>;
  /** An answered question → the index of the user input carrying its answer (linked after building). */
  answerEvents: Map<FeedQuestion, number>;
}

/** The system as an author, named in the current locale. */
function systemAuthor(): FeedAuthor {
  const name = format(t({ ctx: 'an activity author' })`System`);
  return { role: 'system', name, initials: initialsOf(name) };
}
/** Events the system writes: orchestration, a conversation's system note (`conversation_note`). */
const SYSTEM_TYPES = new Set(['orchestration', 'conversation_note']);
/** The session's agent as an author, named in the current locale. */
function agentAuthor(): FeedAuthor {
  const name = format(t({ ctx: 'an activity author' })`Agent`);
  return { role: 'agent', name, initials: initialsOf(name) };
}
/** The viewer as an author: "You", with the initials of their own name when known. */
function selfAuthor(ctx: Context): FeedAuthor {
  const name = format(t({ ctx: 'an activity author: the viewer' })`You`);
  return { role: 'self', name, initials: initialsOf(ctx.self.name ?? name) };
}

function sessionModels(events: readonly AnyEvent[]): string[] {
  const out: string[] = [];
  let current = '';
  for (const event of events) {
    if (!subagentCallOf(event)) current = namedModel(event) || current;
    out.push(current);
  }
  const first = out.find(Boolean) ?? '';
  return out.map(model => model || first);
}

function subagentModels(events: readonly AnyEvent[]): Map<string, string> {
  const out = new Map<string, string>();
  for (const event of events) {
    const call = subagentCallOf(event);
    const model = namedModel(event);
    if (call && model && !out.has(call)) out.set(call, model);
    // A spawn call that names its model (Claude Code's Task `model` argument).
    const id = callIdOf(event);
    const arg = str(toolArgs(event)['model']);
    if (str(event['type']) === 'tool_use' && id && arg && !out.has(id)) out.set(id, arg);
  }
  return out;
}

function humanAuthor(event: AnyEvent, ctx: Context): FeedAuthor {
  const userId = str(event['user_id']).trim();
  const userName = str(event['user_name']).trim();
  const isSelf =
    (ctx.self.id !== undefined && userId === ctx.self.id) ||
    (ctx.self.name !== undefined && userName === ctx.self.name) ||
    (!userId && SELF_NAMES.has(userName.toLowerCase()));
  if (isSelf) {
    return selfAuthor(ctx);
  }
  const id = userId || userName;
  return operatorAuthor(id, userName || userId, ctx);
}

function operatorAuthor(id: string, name: string, ctx: Context): FeedAuthor {
  let index = ctx.operatorIndex.get(id);
  if (index === undefined) {
    const taken = new Set(ctx.operatorIndex.values());
    // The first tier (0..3, tokens.css) by hash; a second operator on a taken
    // index takes the next free one (FEED-4), and only a fifth operator and up
    // reaches the second tier (4..7).
    index = fnv1a(id) % 4;
    for (let step = 0; step < 8 && taken.has(index); step++) index = (index + 1) % 8;
    ctx.operatorIndex.set(id, index);
  }
  return { role: 'operator', name, id, operatorIndex: index, initials: initialsOf(name) };
}

/** A sub-agent by its spawn call: named by its type ("Explore"), else its task name or description. */
function subagentAuthorOf(callId: string, ctx: Context): FeedAuthor {
  const spawn = ctx.events.find(e => str(e['type']) === 'tool_use' && callIdOf(e) === callId);
  const args = spawn ? toolArgs(spawn) : {};
  const name =
    str(args['subagent_type']) ||
    str(args['task_name']) ||
    str(args['description']) ||
    format(t({ ctx: 'an activity author: an unnamed sub-agent' })`Sub-agent`);
  return { role: 'subagent', name, id: callId, initials: initialsOf(name) };
}

/** `Verb(subject)` → parts; otherwise the whole title is the verb. */
function splitTitle(title: string): { verb: string; subject: string } {
  const m = /^([^(]+)\(([\s\S]*)\)$/.exec(title);
  return m ? { verb: m[1]!.trim(), subject: m[2]! } : { verb: title, subject: '' };
}

function kindOf(row: ActivityRow): FeedKind {
  switch (row.kind) {
    case 'group':
      return 'group';
    case 'summary':
      return 'summary';
    case 'hidden':
      return 'hidden';
    case 'technical':
      return 'technical';
    default:
      break;
  }
  if (TOOL_CATEGORIES.has(row.category)) return 'tool';
  switch (row.category) {
    case 'command':
      return 'command';
    case 'edit':
      return 'edit';
    case 'user':
      return 'user';
    case 'message':
      return 'message';
    case 'thought':
      return 'thought';
    case 'question':
      return 'question';
    case 'subagent':
      return 'subagent';
    case 'anti_halting':
      return 'anti-halting';
    case 'technical':
      return 'technical';
    default:
      return 'other';
  }
}

/** The choice an answer picks: its label or id starts the answer (case-insensitive); -1 when none. */
function choiceOf(choices: readonly FeedQuestionChoice[], answer: string): number {
  const text = answer.trim().toLowerCase();
  return choices.findIndex(choice =>
    [choice.label, choice.id ?? ''].some(key => {
      const k = key.trim().toLowerCase();
      return (
        k !== '' && (text === k || (text.startsWith(k) && !/[\w]/.test(text.charAt(k.length))))
      );
    }),
  );
}

function questionOf(row: ActivityRow, ctx: Context): FeedQuestion {
  const event = ctx.events[row.primary]!;
  const options = Array.isArray(event['options']) ? (event['options'] as AnyEvent[]) : [];
  const question: FeedQuestion = {
    prompt: str(event['prompt']),
    questionKind: str(event['kind']) || 'free_form',
    choices: options.map(option => {
      const choice: FeedQuestionChoice = { label: str(option['label']) };
      if (str(option['id'])) choice.id = str(option['id']);
      if (str(option['description'])) choice.description = str(option['description']);
      if (option['recommended'] === true) choice.recommended = true;
      return choice;
    }),
    answered: event['answered'] === true,
  };
  // What released it: the next resume, human input or final status (agent-question-lifecycle).
  for (let i = row.primary + 1; i < ctx.events.length; i++) {
    const later = ctx.events[i]!;
    const type = str(later['type']);
    if (type === 'agent_question') break;
    if (type === 'user_input' && !subagentCallOf(later)) {
      question.answered = true;
      question.answeredBy = humanAuthor(later, ctx);
      const text = str(later['content']);
      if (text) {
        question.answer = text;
        question.answerText = text;
        const choice = choiceOf(question.choices, text);
        if (choice >= 0) question.answerChoice = choice;
        ctx.answerEvents.set(question, i);
      }
      break;
    }
    if (type === 'session_resumed' || (type === 'status' && str(later['status']) === 'completed')) {
      question.answered = true;
      const participant = str(later['participant_id']);
      if (participant) {
        question.answeredBy =
          participant === ctx.self.id
            ? selfAuthor(ctx)
            : operatorAuthor(participant, participant, ctx);
      }
      // Keep looking for the human input that carries the answer's text.
    }
  }
  return question;
}

function authorOf(row: ActivityRow, ctx: Context, children: FeedItem[]): FeedAuthor {
  if (row.kind === 'hidden' || row.kind === 'technical') return systemAuthor();
  if (row.kind === 'group' || row.kind === 'summary') {
    const roles = new Set(children.map(child => child.author.role));
    if (roles.size === 1 && roles.has('subagent')) return children[0]!.author;
    return agentAuthor();
  }
  const event = ctx.events[row.primary]!;
  if (row.category === 'user') return humanAuthor(event, ctx);
  if (row.category === 'subagent') return subagentAuthorOf(callIdOf(event), ctx);
  const call = subagentCallOf(event);
  if (call) return subagentAuthorOf(call, ctx);
  if (row.category === 'other' && SYSTEM_TYPES.has(str(event['type']))) return systemAuthor();
  return agentAuthor();
}

function modelOf(row: ActivityRow, author: FeedAuthor, ctx: Context): FeedModel | undefined {
  if (author.role === 'subagent') {
    const own = author.id ? ctx.subagentModels.get(author.id) : undefined;
    const id = own || ctx.models[row.primary] || '';
    return id ? feedModel(id) : undefined;
  }
  if (author.role !== 'agent') return undefined;
  const id = ctx.models[row.primary] || '';
  return id ? feedModel(id) : undefined;
}

function parseAntiHaltingEvidence(raw: unknown): FeedAntiHaltingEvidence | undefined {
  let obj: Record<string, unknown> | null = null;
  if (raw && typeof raw === 'object' && !Array.isArray(raw)) {
    obj = raw as Record<string, unknown>;
  } else if (typeof raw === 'string' && raw.trim().startsWith('{')) {
    try {
      const parsed = JSON.parse(raw) as unknown;
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        obj = parsed as Record<string, unknown>;
      }
    } catch {
      return undefined;
    }
  }
  if (!obj) return undefined;
  const ev: FeedAntiHaltingEvidence = {};
  if (Array.isArray(obj['stdoutTail'])) {
    const tail = (obj['stdoutTail'] as unknown[]).map(String).filter(line => line.length > 0);
    if (tail.length > 0) ev.stdoutTail = tail;
  }
  if (typeof obj['blockedState'] === 'string' && obj['blockedState'].trim()) {
    ev.blockedState = obj['blockedState'].trim();
  }
  if (Array.isArray(obj['processTree'])) {
    const tree = (obj['processTree'] as unknown[]).map(String).filter(line => line.length > 0);
    if (tree.length > 0) ev.processTree = tree;
  }
  if (Array.isArray(obj['levels'])) {
    const levels = (obj['levels'] as unknown[]).map(String).filter(line => line.length > 0);
    if (levels.length > 0) ev.levels = levels;
  }
  if (typeof obj['bundlePath'] === 'string' && obj['bundlePath']) ev.bundlePath = obj['bundlePath'];
  if (typeof obj['diagnosisId'] === 'string' && obj['diagnosisId']) {
    ev.diagnosisId = obj['diagnosisId'];
  }
  if (typeof obj['stalledForSecs'] === 'number') ev.stalledForSecs = obj['stalledForSecs'];
  if (typeof obj['extensionCount'] === 'number') ev.extensionCount = obj['extensionCount'];
  if (typeof obj['degraded'] === 'boolean') ev.degraded = obj['degraded'];
  if (typeof obj['signal'] === 'number') ev.signal = obj['signal'];
  if (typeof obj['repetitionCount'] === 'number') ev.repetitionCount = obj['repetitionCount'];
  if (typeof obj['linesDropped'] === 'number') ev.linesDropped = obj['linesDropped'];
  if (typeof obj['totalBytes'] === 'number') ev.totalBytes = obj['totalBytes'];
  if (typeof obj['redirectPath'] === 'string' && obj['redirectPath']) {
    ev.redirectPath = obj['redirectPath'];
  }
  return Object.keys(ev).length > 0 ? ev : undefined;
}

function antiHaltingSeverity(
  eventKind: string,
  classification: string,
  recoveryAction: string,
  ptyAttachable: boolean,
  returnedOutcome?: string,
  returnedExitStatus?: number,
): FeedAntiHaltingSeverity {
  if (
    eventKind === 'resume_confirmed' ||
    eventKind === 'loop_cleared' ||
    eventKind === 'stall_cleared'
  ) {
    return 'success';
  }
  if (returnedOutcome) {
    if (returnedOutcome === 'killed') return 'danger';
    if (
      returnedOutcome === 'exited' &&
      returnedExitStatus !== undefined &&
      returnedExitStatus !== 0
    ) {
      return 'danger';
    }
    return 'success';
  }
  if (
    eventKind === 'process_terminated' ||
    recoveryAction === 'process_terminated' ||
    classification === 'deadlock' ||
    classification === 'busy_loop'
  ) {
    return 'danger';
  }
  if (eventKind === 'timeout_extended' || classification === 'legitimate_progress') return 'info';
  if (
    ptyAttachable ||
    eventKind === 'command_handed_to_person' ||
    eventKind === 'interactive_backgrounded' ||
    eventKind === 'stall_concluded' ||
    eventKind === 'stall_reminded' ||
    eventKind === 'loop_detected' ||
    eventKind === 'stall_detected'
  ) {
    return 'warning';
  }
  return 'info';
}

function antiHaltingOf(row: ActivityRow, ctx: Context): FeedAntiHalting {
  const event = ctx.events[row.primary]!;
  const type = str(event['type']);

  let commandId = '';
  let pid: number | undefined;
  let command = '';
  let eventKind = type;
  let classification = '';
  let confidencePct: number | undefined;
  let diagnosticLevel = '';
  let summary = '';
  let recoveryAction = '';
  let feedback = '';
  let evidence: FeedAntiHaltingEvidence | undefined;
  let ptyAttachable = false;
  let returnedOutcome: 'handed_back' | 'exited' | 'killed' | undefined;
  let returnedExitStatus: number | undefined;

  if (type === 'anti_halting_resume_confirmed') {
    eventKind = 'resume_confirmed';
    commandId = str(event['commandId'] ?? event['interventionId']);
    command = str(event['command']);
    classification = str(event['stallType'] ?? event['stall_type'] ?? event['classification']);
    recoveryAction = 'resume_confirmed';
    summary = classification
      ? `Agent resumed cleanly after ${classification} recovery`
      : 'Agent resumed execution cleanly';
  } else if (type === 'command_handed_to_person') {
    const cmd = (event['command'] ?? {}) as Record<string, unknown>;
    commandId = str(cmd['id']);
    command = str(cmd['commandLine']);
    classification = str(cmd['classification']) || 'interactive';
    summary = str(cmd['reason']) || format(t`Handed to operator for interactive input`);
    recoveryAction = 'backgrounded_interactive_pty';
    ptyAttachable = Boolean(commandId);
    const lastOutput = Array.isArray(cmd['lastOutput'])
      ? (cmd['lastOutput'] as unknown[]).map(String).filter(Boolean)
      : [];
    if (lastOutput.length > 0) evidence = { stdoutTail: lastOutput };
  } else if (type === 'command_returned') {
    commandId = str(event['commandId']);
    const out = str(event['outcome']);
    if (out === 'handed_back' || out === 'exited' || out === 'killed') returnedOutcome = out;
    if (typeof event['exitStatus'] === 'number') returnedExitStatus = event['exitStatus'];
    classification = 'interactive';
    recoveryAction = out || 'returned';
    summary = row.detail;
    const lastOutput = Array.isArray(event['lastOutput'])
      ? (event['lastOutput'] as unknown[]).map(String).filter(Boolean)
      : [];
    if (lastOutput.length > 0) evidence = { stdoutTail: lastOutput };
  } else {
    eventKind = str(event['kind']) || 'anti_halting';
    commandId = str(event['commandId']);
    if (typeof event['pid'] === 'number' && event['pid'] > 0) pid = event['pid'];
    command = str(event['command']);
    classification = str(event['classification']);
    if (typeof event['confidenceBps'] === 'number' && event['confidenceBps'] > 0) {
      confidencePct = Math.round(event['confidenceBps'] / 100);
    }
    diagnosticLevel = str(event['diagnosticLevel']);
    summary = str(event['summary']) || row.detail;
    recoveryAction = str(event['recoveryAction']);
    feedback = str(event['feedback']);
    ptyAttachable = event['ptyAttachable'] === true && Boolean(commandId);
    evidence = parseAntiHaltingEvidence(event['evidenceJson']);
  }

  // If this interactive subprocess later returned/ended, reflect its outcome
  // and mark the live PTY as no longer attachable.
  if (ptyAttachable && commandId) {
    for (let i = row.primary + 1; i < ctx.events.length; i++) {
      const later = ctx.events[i]!;
      const laterType = str(later['type']);
      if (laterType === 'command_returned' && str(later['commandId']) === commandId) {
        const out = str(later['outcome']);
        if (out === 'handed_back' || out === 'exited' || out === 'killed') {
          returnedOutcome = out;
        }
        if (typeof later['exitStatus'] === 'number') returnedExitStatus = later['exitStatus'];
        ptyAttachable = false;
        break;
      }
      if (
        laterType === 'anti_halting' &&
        str(later['commandId']) === commandId &&
        (str(later['kind']) === 'process_terminated' || str(later['kind']) === 'resume_confirmed')
      ) {
        ptyAttachable = false;
        break;
      }
    }
  }

  const info: FeedAntiHalting = {
    eventKind,
    classification,
    summary,
    ptyAttachable,
    severity: antiHaltingSeverity(
      eventKind,
      classification,
      recoveryAction,
      ptyAttachable,
      returnedOutcome,
      returnedExitStatus,
    ),
  };
  if (confidencePct !== undefined) info.confidencePct = confidencePct;
  if (diagnosticLevel) info.diagnosticLevel = diagnosticLevel;
  if (command) info.command = command;
  if (commandId) info.commandId = commandId;
  if (pid !== undefined) info.pid = pid;
  if (recoveryAction) info.recoveryAction = recoveryAction;
  if (feedback) info.feedback = feedback;
  if (evidence) info.evidence = evidence;
  if (returnedOutcome) info.returnedOutcome = returnedOutcome;
  if (returnedExitStatus !== undefined) info.returnedExitStatus = returnedExitStatus;
  return info;
}

function buildItem(row: ActivityRow, ctx: Context, depth: number): FeedItem {
  const children = row.members.map(member => buildItem(member, ctx, depth + 1));
  const author = authorOf(row, ctx, children);
  const events = row.events.map(i => ctx.events[i]!);
  const raw = eventIndicesOf(row).map(i => ctx.events[i]!);
  const kind = kindOf(row);
  const title = row.path ? row.title.split(row.path).join(relative(row.path, ctx.root)) : row.title;
  const isAggregate = row.kind === 'group' || row.kind === 'summary' || row.kind === 'hidden';
  const parts = isAggregate ? { verb: title, subject: row.detail } : splitTitle(title);
  const text = row.text ?? '';
  const allLines = linesOf(text);
  const shown = row.clampLines === null ? allLines : allLines.slice(0, row.clampLines);
  const stderrLines = allLines.map(line => STDERR_LINE.test(line));
  const isCall = row.kind === 'event' && (row.tool !== undefined || row.command !== undefined);
  const rawOutput = events
    .map(e => cleanCallOutput(str(e['tool_output']) || str(e['output'])))
    .find(Boolean);
  const item: FeedItem = {
    id: row.id,
    kind,
    category: row.category,
    author,
    showMark: false,
    runStart: false,
    authorChange: false,
    state: row.state,
    title,
    rawTitle: row.title,
    detail: row.path ? row.detail.split(row.path).join(relative(row.path, ctx.root)) : row.detail,
    verb: parts.verb,
    subject: parts.subject,
    outputLines: shown,
    moreLines: allLines.length - shown.length,
    allLines,
    stderrLines,
    hasStderr: stderrLines.some(Boolean) || (row.state === 'failed' && allLines.length > 0),
    text,
    durationMs: Math.max(0, row.endMs - row.startMs),
    startMs: row.startMs,
    endMs: row.endMs,
    failed: row.failed,
    depth,
    sizeLabel: isCall && rawOutput ? sizeLabelOf(rawOutput, row.detail) : '',
    children,
    row,
    timeLabel: timeLabelOf(row.startMs),
    timeTitle: timeTitleOf(row.startMs, Math.max(0, row.endMs - row.startMs)),
    rawEvents: raw,
    facts: [],
    output: isCall
      ? (events.map(e => str(e['tool_output']) || str(e['output'])).find(Boolean) ?? '')
      : '',
  };
  const model = modelOf(row, author, ctx);
  if (model) item.model = model;
  if (row.path) item.fullPath = row.path;
  if (row.tool !== undefined) item.tool = row.tool;
  if (row.command !== undefined) item.command = row.command;
  if (row.sources) item.sources = row.sources;
  if (isCall || kind === 'command') {
    const code = exitCodeOf(events);
    if (code !== undefined) item.exitCode = code;
  }
  if (kind === 'edit' || (row.kind === 'event' && row.category === 'edit')) {
    const diff = diffOf(events, row.path ?? '', ctx.root);
    if (diff) item.diff = diff;
  }
  if (kind === 'question') item.question = questionOf(row, ctx);
  if (kind === 'anti-halting') item.antiHalting = antiHaltingOf(row, ctx);
  if ((kind === 'message' || kind === 'user') && events[0]?.['citations'] != null) {
    item.citations = events[0]['citations'];
  }
  if ((kind === 'message' || kind === 'user') && Array.isArray(events[0]?.['links'])) {
    const links = (events[0]['links'] as unknown[]).filter(
      (link): link is FeedLink =>
        !!link &&
        typeof (link as FeedLink).href === 'string' &&
        typeof (link as FeedLink).label === 'string',
    );
    if (links.length > 0) item.links = links;
  }
  if (kind === 'subagent') {
    item.subagentName = parts.subject;
    if (row.prompt) item.subagentPrompt = row.prompt;
  }
  if (row.kind === 'hidden') {
    item.marker = row.marker ?? false;
    item.hiddenCount = row.members.reduce((n, member) => n + member.events.length, 0);
  }
  if (item.command && row.kind === 'event') {
    const pipeline = pipelineOf(item.command, events, item.exitCode, row.state);
    if (pipeline) {
      item.pipeline = pipeline;
      // A pipeline or chain is a command entry, whatever its first stage is
      // (production files `rg … | sort` under `search`, `cat … | wc` under `read`).
      item.kind = 'command';
      item.category = 'command';
    }
  }
  item.facts = factsOf(item, raw, events);
  return item;
}

/**
 * The answer shown once: a question answered by a human input points at the
 * user item carrying it (`question.answerItemId`), and that item back at the
 * question (`answerOf`), when the item's text is the answer.
 */
function linkAnswers(items: FeedItem[], ctx: Context): void {
  if (ctx.answerEvents.size === 0) return;
  const users = new Map<number, FeedItem>();
  const questions: FeedItem[] = [];
  walkItems(items, item => {
    if (item.kind === 'user' && item.row.kind === 'event') users.set(item.row.primary, item);
    if (item.question) questions.push(item);
  });
  for (const item of questions) {
    const q = item.question!;
    const index = ctx.answerEvents.get(q);
    const user = index === undefined ? undefined : users.get(index);
    if (!user || user.text.trim() !== (q.answerText ?? '').trim()) continue;
    q.answerItemId = user.id;
    user.answerOf = item.id;
    user.facts.push({
      label: format(t({ ctx: 'activity row fact' })`Answers`),
      value: item.question!.prompt || item.id,
    });
  }
}

/** `pipeline` when every operator is `|`, else `chain` (`&&`, `||`, `;`). */
export function pipelineKindOf(pipeline: FeedPipeline): 'pipeline' | 'chain' {
  return pipeline.stages.every(stage => stage.op === null || stage.op === '|')
    ? 'pipeline'
    : 'chain';
}

/** The key of a run (FST-9): who and on which model. */
const authorKey = (item: FeedItem) => `${item.author.role}:${item.author.id ?? item.author.name}`;
const modelKey = (item: FeedItem) => item.model?.id ?? '';

/**
 * Marks and runs (FST-9) over siblings: a run is the same author and model;
 * system rows neither start nor break one. Children are judged against their
 * parent first, so a group's first member shows no mark its header shows.
 */
function markRuns(items: FeedItem[], parent?: FeedItem): void {
  let previous: FeedItem | undefined = parent;
  for (const item of items) {
    if (item.author.role === 'system') {
      item.runStart = false;
      item.showMark = false;
    } else {
      item.authorChange = !previous || authorKey(previous) !== authorKey(item);
      item.runStart = item.authorChange || modelKey(previous!) !== modelKey(item);
      item.showMark = item.runStart;
      previous = item;
    }
    markRuns(item.children, item.author.role === 'system' ? undefined : item);
  }
}

/**
 * The completion summary: the agent's last top-level message, when only
 * system rows and questions (a follow-up the agent waits on) follow it.
 */
function markCompletion(items: FeedItem[]): void {
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i]!;
    if (item.author.role === 'system' || item.kind === 'question') continue;
    if (item.kind === 'message' && item.author.role === 'agent') item.kind = 'completed';
    return;
  }
}

/**
 * The feed's rows: `presentActivity(events, verbosity)` joined to the
 * events, as a tree (`children`). Pure: the same events, level and options
 * give the same items.
 */
export function toFeedItems(
  events: readonly unknown[],
  verbosity: Verbosity,
  opts: FeedOptions = {},
): FeedItem[] {
  const list = events as AnyEvent[];
  const rows = presentActivity(list, verbosity, { live: opts.live ?? false });
  const ctx: Context = {
    events: list,
    root: opts.workspaceRoot ?? detectWorkspaceRoot(list),
    self: opts.self ?? {},
    models: sessionModels(list),
    operatorIndex: new Map(),
    subagentModels: subagentModels(list),
    answerEvents: new Map(),
  };
  const items = rows.map(row => buildItem(row, ctx, 0));
  linkAnswers(items, ctx);
  markRuns(items);
  if (opts.completion !== false) markCompletion(items);
  return items;
}

/** Depth-first walk over items and their children. */
export function walkItems(items: readonly FeedItem[], visit: (item: FeedItem) => void): void {
  for (const item of items) {
    visit(item);
    walkItems(item.children, visit);
  }
}

/** The tooltip of an item's model mark (FST-8): friendly name, then the raw id; a sub-agent prefixed. */
export function modelTooltip(item: Pick<FeedItem, 'author' | 'model'>): string {
  if (!item.model) return '';
  const friendly =
    item.author.role === 'subagent'
      ? `${item.author.name} · ${item.model.friendly}`
      : item.model.friendly;
  return item.model.id && item.model.id !== item.model.friendly
    ? `${friendly}\n${item.model.id}`
    : friendly;
}
