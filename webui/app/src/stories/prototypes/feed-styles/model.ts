/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The normalized model the feed-style prototypes render
 * (specs/Design-System/WebUI/feed-styles.md, §1): the production
 * presentation rows (`presentActivity`, AFP-AREQ1..6) joined back to their
 * source events, with what every style needs precomputed once: the author
 * (FST-1) and the operator colour index (FST-4), the model and its provider
 * (FST-7, FST-11), where the model mark goes (FST-9), relative paths
 * (FST-14), clamped output, diffs, exit codes, questions.
 *
 * Prototype-only: nothing here is used by production code. Every fact of a
 * row stays reachable: `row` is the production row itself, `children` its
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
} from '@agent-harbor/webui-shared/lib/activity-presentation';
import { modelDisplayName } from '@agent-harbor/webui-shared/lib/model-display-name';

// =============================================================================
// Types
// =============================================================================

/** What a style renders a row as (feed-styles.md §1.3). */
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
  /** The answer's text (that human input), when known. */
  answer?: string;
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
  /** `endMs - startMs`. */
  durationMs: number;
  startMs: number;
  endMs: number;
  /** Failed calls in the row (a group's members included). */
  failed: number;
  /** Nesting depth in the tree (0 top level). */
  depth: number;
  /** `62 B · 2 lines` for a call's output, minus what `detail` already says (AFP-AREQ3b); '' when none. */
  sizeLabel: string;
  /** `hidden`: whether the production feed shows its marker at this level. */
  marker?: boolean;
  /** `hidden`: how many events it holds. */
  hiddenCount?: number;
  /** `subagent`: the sub-agent's name (its description / task name). */
  subagentName?: string;
  /** Level 3: the source event types. */
  sources?: string[];
  /** The members (group, summary, hidden): expand on click. */
  children: FeedItem[];
  /** The production row (every fact of today). */
  row: ActivityRow;
}

export interface FeedOptions {
  /** The viewer: user inputs with this id or name are `self` (FST-1). */
  self?: { id?: string; name?: string };
  /** Strip this prefix from paths; detected from the events when absent. */
  workspaceRoot?: string;
  /** Present a finished session (no running rows). Default false (as the stories' sessions are). */
  live?: boolean;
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

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/**
 * `62 B · 2 lines` for a call's output, each fact once (AFP-AREQ3b): a part
 * the row's detail already states (`Read 8 lines`, `1.2 KB`) is left out.
 */
function sizeLabelOf(output: string, detail: string): string {
  const count = linesOf(output).length;
  const parts: string[] = [];
  if (!/\d(?:\.\d+)?\s?(?:B|KB|MB)\b/.test(detail)) {
    parts.push(formatSize(new TextEncoder().encode(output).length));
  }
  if (!/\d+ lines?\b/.test(detail)) parts.push(`${count} line${count === 1 ? '' : 's'}`);
  return parts.join(' · ');
}

/** A line that reads as an error or a warning (compilers, test runners, shells). */
const STDERR_LINE =
  /^\s*(?:error(?:\[\w+\])?:|warning:|fatal:|panicked|thread '.*' panicked|Error:|ERROR\b|FAILED\b|-->\s|\^+|Exit code [1-9]|.*: (?:command )?not found|.*No such file or directory)/;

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
}

const SYSTEM: FeedAuthor = { role: 'system', name: 'System', initials: 'S' };
const AGENT: FeedAuthor = { role: 'agent', name: 'Agent', initials: 'A' };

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
    return { role: 'self', name: 'You', initials: initialsOf(ctx.self.name ?? 'You') };
  }
  const id = userId || userName;
  return operatorAuthor(id, userName || userId, ctx);
}

function operatorAuthor(id: string, name: string, ctx: Context): FeedAuthor {
  let index = ctx.operatorIndex.get(id);
  if (index === undefined) {
    const taken = new Set(ctx.operatorIndex.values());
    index = fnv1a(id) % 8;
    // A second operator on a taken index takes the next free one (FEED-4).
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
    str(args['subagent_type']) || str(args['task_name']) || str(args['description']) || 'Sub-agent';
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
    case 'technical':
      return 'technical';
    default:
      return 'other';
  }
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
      question.answer = str(later['content']);
      break;
    }
    if (type === 'session_resumed' || (type === 'status' && str(later['status']) === 'completed')) {
      question.answered = true;
      const participant = str(later['participant_id']);
      if (participant) {
        question.answeredBy =
          participant === ctx.self.id
            ? { role: 'self', name: 'You', initials: initialsOf(ctx.self.name ?? 'You') }
            : operatorAuthor(participant, participant, ctx);
      }
      // Keep looking for the human input that carries the answer's text.
    }
  }
  return question;
}

function authorOf(row: ActivityRow, ctx: Context, children: FeedItem[]): FeedAuthor {
  if (row.kind === 'hidden' || row.kind === 'technical') return SYSTEM;
  if (row.kind === 'group' || row.kind === 'summary') {
    const roles = new Set(children.map(child => child.author.role));
    if (roles.size === 1 && roles.has('subagent')) return children[0]!.author;
    return AGENT;
  }
  const event = ctx.events[row.primary]!;
  if (row.category === 'user') return humanAuthor(event, ctx);
  if (row.category === 'subagent') return subagentAuthorOf(callIdOf(event), ctx);
  const call = subagentCallOf(event);
  if (call) return subagentAuthorOf(call, ctx);
  if (row.category === 'other' && str(event['type']) === 'orchestration') return SYSTEM;
  return AGENT;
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

function buildItem(row: ActivityRow, ctx: Context, depth: number): FeedItem {
  const children = row.members.map(member => buildItem(member, ctx, depth + 1));
  const author = authorOf(row, ctx, children);
  const events = row.events.map(i => ctx.events[i]!);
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
  if (kind === 'subagent') item.subagentName = parts.subject;
  if (row.kind === 'hidden') {
    item.marker = row.marker ?? false;
    item.hiddenCount = row.members.reduce((n, member) => n + member.events.length, 0);
  }
  return item;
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
 * The prototype's rows: `presentActivity(events, verbosity)` joined to the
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
  };
  const items = rows.map(row => buildItem(row, ctx, 0));
  markRuns(items);
  markCompletion(items);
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
