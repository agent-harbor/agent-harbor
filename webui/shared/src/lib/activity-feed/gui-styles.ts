/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The activity feed's GUI styles (activity-feed-gui.md §3.4, FST-B-18/19, FST-B-25)
 * over the items `toFeedItems` built at Default:
 *
 *  - `compact`: consecutive work entries of one author between two prose
 *    entries coalesce into ONE group row (`groupKindsOf` → `data-group-kinds`)
 *    — every run, a run of one kind and a run of ONE call included, so a
 *    lone read looks exactly like three (FST-B-39). Its visible title is
 *    the most detailed of `groupTitleLadder` (group-title.ts) that fits
 *    ("Read utils.rs" … "Read 3 files", FST-B-48); `title` keeps the counts. A
 *    production group is flattened into its members first, so the new
 *    group's members are the calls themselves, in order.
 *  - `detailed`: one row per call (production's per-kind groups flattened).
 *  - `full`: detailed, plus the technical rows of hidden runs inline.
 *  - `executive`: every finished agent turn folded behind one placeholder
 *    summary (`executiveOf`), its entries (in the Compact form) behind
 *    "Show everything in this turn (N events)".
 *
 * Pure: the same items give the same rows (new objects for synthetic rows
 * only; the model's items are never mutated). Also the exchange an entry
 * came from (`exchangeIdOf`, FST-B-12).
 */

import { format, t, tn } from '../../l10n';
import { runTitle, workCountPhrase } from '../activity-presentation.js';
import { walkItems, type FeedItem } from './feed-items.js';

export type GuiStyle = 'executive' | 'compact' | 'detailed' | 'full';

/** The work kinds a cross-type group counts. */
export type WorkKind = 'read' | 'search' | 'command' | 'edit' | 'tool';

const SHELL_TOOL = /^(bash|shell|sh|exec|exec_command|local_shell|run_shell_command)$/i;

/** A call's work kind, or undefined for anything that is not a single call. */
export function workKindOf(item: FeedItem): WorkKind | undefined {
  if (item.kind === 'command') return 'command';
  if (item.kind === 'edit') return 'edit';
  if (item.kind !== 'tool') return undefined;
  if (item.command !== undefined && SHELL_TOOL.test(item.verb)) return 'command';
  if (item.category === 'read') return 'read';
  if (item.category === 'search') return 'search';
  if (item.category === 'edit') return 'edit';
  if (item.category === 'command') return 'command';
  return 'tool';
}

/** Whether a call failed (overall: a chain that recovered is not a failure). */
export function callFailed(item: FeedItem): boolean {
  if (item.state === 'failed') return true;
  const code = item.exitCode;
  if (code !== undefined && code !== 0 && code !== 4294967295) return true;
  return /^\s*Exit code [1-9]\d*\s*$/.test(item.allLines[0] ?? '');
}

const groupKinds = new WeakMap<FeedItem, WorkKind[]>();

/** The kinds of a cross-type group, in order of first appearance (`data-group-kinds`). */
export function groupKindsOf(item: FeedItem): WorkKind[] | undefined {
  return groupKinds.get(item);
}

/**
 * The one call of a group of one (FST-B-39a): opening such a group shows
 * that call's own content (its output, diff, command) at once, not a list
 * of one row that would need a second open. Undefined for a group of N ≥ 2
 * (it opens to its rows) and for anything that is not a group.
 */
export function soleCallOf(item: FeedItem): FeedItem | undefined {
  if (item.kind !== 'group' || item.children.length !== 1) return undefined;
  const only = item.children[0]!;
  return workKindOf(only) ? only : undefined;
}

/** A kind's work, lower case: `read 3 files`, `searched 2 patterns`. */
function workPhrase(kind: WorkKind, count: number): string {
  if (kind === 'search') {
    return format(tn('searched {$count} pattern', 'searched {$count} patterns', { count }));
  }
  return workCountPhrase(kind, count);
}

/** "Read 3 files, ran 5 commands, edited 2 files" (FST-B-18). */
export function groupTitle(members: readonly FeedItem[]): { title: string; kinds: WorkKind[] } {
  const counts = new Map<WorkKind, number>();
  for (const member of members) {
    const kind = workKindOf(member);
    if (kind) counts.set(kind, (counts.get(kind) ?? 0) + 1);
  }
  const kinds = [...counts.keys()];
  const parts = kinds.map(kind => workPhrase(kind, counts.get(kind)!));
  const title = parts.join(', ');
  return { title: title.charAt(0).toUpperCase() + title.slice(1), kinds };
}

/** The calls a row stands for: a production group's members, or the row itself. */
function callsOf(item: FeedItem): FeedItem[] | undefined {
  if (workKindOf(item)) return [item];
  if (item.kind !== 'group') return undefined;
  // A hidden technical member (a checkpoint between two calls) is not a call.
  const calls = item.children.filter(c => c.kind !== 'hidden' && c.kind !== 'technical');
  return calls.length > 0 && calls.every(c => workKindOf(c)) ? calls : undefined;
}

const authorKey = (item: FeedItem) => `${item.author.role}:${item.author.id ?? item.author.name}`;

const baseName = (path: string) => path.split('/').pop() || path;

/** A synthetic group over calls (in order): a run's one collapsed row (FST-B-18/39). */
function crossGroup(members: FeedItem[]): FeedItem {
  const first = members[0]!;
  const last = members[members.length - 1]!;
  const { title, kinds } = groupTitle(members);
  const failed = members.filter(callFailed).length;
  const running = members.some(m => m.state === 'running');
  const durationMs = members.reduce((sum, m) => sum + m.durationMs, 0);
  const item: FeedItem = {
    ...first,
    id: `xgroup:${first.id}`,
    kind: 'group',
    category: first.category,
    state: running ? 'running' : failed > 0 ? 'failed' : 'ok',
    title,
    rawTitle: title,
    verb: title,
    // The visible title is the width-fitted ladder (group-title.ts, FST-B-48); `title` the counts.
    subject: '',
    detail: '',
    outputLines: [],
    moreLines: 0,
    allLines: [],
    stderrLines: [],
    hasStderr: false,
    text: '',
    durationMs,
    startMs: first.startMs,
    endMs: last.endMs,
    failed,
    sizeLabel: '',
    children: members.map(m => ({ ...m, depth: first.depth + 1, showMark: false })),
    rawEvents: members.flatMap(m => m.rawEvents),
    facts: [],
    output: '',
    timeTitle: `${first.timeTitle}`,
  };
  delete item.command;
  delete item.exitCode;
  delete item.diff;
  delete item.pipeline;
  delete item.fullPath;
  delete item.tool;
  groupKinds.set(item, kinds);
  return item;
}

/**
 * Compact (FST-B-18, FST-B-39): every run of work rows of one author
 * between two prose rows becomes one collapsed group row — a run of
 * several kinds, a run of one kind and a run of a single call alike — so a
 * lone read ("Read 1 file") looks exactly like three ("Read 3 files").
 */
export function coalesceCompact(items: readonly FeedItem[]): FeedItem[] {
  const out: FeedItem[] = [];
  let run: FeedItem[] = [];
  const flush = () => {
    if (run.length === 0) return;
    out.push(crossGroup(run.flatMap(row => callsOf(row)!)));
    run = [];
  };
  for (const item of items) {
    const calls = callsOf(item);
    if (calls && item.author.role !== 'system') {
      if (run.length > 0 && authorKey(run[0]!) !== authorKey(item)) flush();
      run.push(item);
      continue;
    }
    // Invisible hidden runs (production drops them at this level) do not break a run.
    if (item.kind === 'hidden' && !item.marker) {
      if (run.length === 0) out.push(item);
      continue;
    }
    flush();
    out.push(item);
  }
  flush();
  return out;
}

/** Detailed: one row per call (production's per-kind groups flattened); Full adds hidden runs' rows. */
export function flattenDetailed(items: readonly FeedItem[], full: boolean): FeedItem[] {
  const out: FeedItem[] = [];
  for (const item of items) {
    if (item.kind === 'group' && item.children.length > 0) {
      const first = item.children[0]!;
      out.push({ ...first, showMark: item.showMark || first.showMark }, ...item.children.slice(1));
    } else if (full && item.kind === 'hidden' && item.children.length > 0) {
      out.push(...item.children);
    } else out.push(item);
  }
  return out;
}

// =============================================================================
// Executive (FST-B-19)
// =============================================================================

export interface ExecutiveTurn {
  /** The turn's rows in the Compact form (what "Show everything" reveals). */
  entries: FeedItem[];
  /** The number of the turn's entries (calls counted one by one). */
  count: number;
  /** The placeholder summary, as markdown (heading, paragraph, list / table, link). */
  markdown: string;
}

const executive = new WeakMap<FeedItem, ExecutiveTurn>();

/** The executive turn a placeholder row stands for. */
export function executiveOf(item: FeedItem): ExecutiveTurn | undefined {
  return executive.get(item);
}

const isHuman = (item: FeedItem) => item.kind === 'user' && item.answerOf === undefined;

/** `0.2 s`, `2.4 s`, `1m 5s` (the table's time column). */
function seconds(ms: number): string {
  if (!(ms > 0)) return '—';
  if (ms < 100) return '< 0.1 s';
  if (ms < 60000) return `${(ms / 1000).toFixed(ms < 10000 ? 1 : 0)} s`;
  const m = Math.floor(ms / 60000);
  return `${m}m ${Math.round((ms - m * 60000) / 1000)}s`;
}

/** The command a call ran (one line). */
const commandOf = (item: FeedItem) =>
  (item.command ?? item.subject ?? item.title).split('\n')[0]!.trim();

/** `head and last`: the last item of a list joined to the rest. */
const joinAnd = (head: string, last: string) =>
  format(
    t({
      comment: 'head: the first items of a list, comma-separated; last: the last item',
    })`${head} and ${last}`,
  );

/** `a`, `a and b`, `a, b and c`. */
const listOf = (names: string[]) =>
  names.length <= 1
    ? (names[0] ?? '')
    : joinAnd(names.slice(0, -1).join(', '), names[names.length - 1]!);

/** A command or step as the summary's markdown quotes it: in backticks. */
const code = (text: string) => `\`${text}\``;

/** `cmd` shortened for a table cell or a sentence. */
const shortCommand = (item: FeedItem, max = 48) => {
  const cmd = commandOf(item);
  return cmd.length > max ? `${cmd.slice(0, max - 1)}…` : cmd;
};

/**
 * A step as the summary names it: a command by its command line, any other
 * call by its row title (`Searched … in src/`), never a bare path stub.
 */
const shortStep = (item: FeedItem, max = 48) => {
  if (workKindOf(item) === 'command') return shortCommand(item, max);
  const step = (item.title || commandOf(item)).split('\n')[0]!.trim();
  return step.length > max ? `${step.slice(0, max - 1)}…` : step;
};

/** The summary's heading: what the turn changed, else what failed, delegated, ran or read. */
function summaryHeading(turn: {
  names: string[];
  lastFailed: FeedItem | undefined;
  subagent: FeedItem | undefined;
  commands: number;
  failedCommands: number;
  reads: string[];
}): string {
  const { names, reads } = turn;
  if (names.length > 0) {
    if (names.length > 2) {
      const count = names.length;
      return format(tn('Updated {$count} file', 'Updated {$count} files', { count }));
    }
    const files = listOf(names);
    return format(
      t({ comment: 'files: one or two file names ("a.rs and b.rs")' })`Updated ${files}`,
    );
  }
  if (turn.lastFailed) {
    const command = code(shortCommand(turn.lastFailed, 32));
    return format(
      t({
        comment: 'command: the command line that failed, in markdown backticks',
      })`${command} failed`,
    );
  }
  if (turn.subagent) {
    const task =
      turn.subagent.subagentName ||
      turn.subagent.subject ||
      format(t({ ctx: 'what a sub-agent was delegated, when it has no name' })`a search`);
    return format(t({ comment: 'task: what was delegated to a sub-agent' })`Delegated: ${task}`);
  }
  if (turn.commands > 0) {
    if (turn.failedCommands === 0) return runTitle('command', turn.commands);
    const count = turn.commands;
    const failed = turn.failedCommands;
    return format(
      tn(
        'Ran {$count} command, {$failed} failed',
        'Ran {$count} commands, {$failed} failed',
        { count, failed },
        { comment: 'failed: how many of them failed' },
      ),
    );
  }
  if (reads.length > 0) {
    if (reads.length > 2) {
      const count = reads.length;
      return format(tn('Looked into {$count} file', 'Looked into {$count} files', { count }));
    }
    const files = listOf(reads);
    return format(
      t({ comment: 'files: one or two file names ("a.rs and b.rs")' })`Looked into ${files}`,
    );
  }
  return format(t({ ctx: "a turn summary's heading: the agent only answered" })`Replied`);
}

/** The summary's outcome sentence: the last command failed, steps failed, or the commands passed. */
function summaryOutcome(turn: {
  lastFailed: FeedItem | undefined;
  failed: FeedItem[];
  commands: number;
}): string {
  if (turn.lastFailed) {
    const command = code(shortCommand(turn.lastFailed, 40));
    return format(
      t({
        comment: 'command: the command line that failed, in markdown backticks',
      })`The last command, ${command}, failed — it needs a look.`,
    );
  }
  if (turn.failed.length > 0) {
    const step = code(shortStep(turn.failed[0]!));
    const count = turn.failed.length;
    if (count === 1) {
      return turn.commands > 0
        ? format(
            t({
              comment: 'step: the failed step, in markdown backticks',
            })`One step failed on the way (${step}); the last command passed.`,
          )
        : format(
            t({
              comment: 'step: the failed step, in markdown backticks',
            })`One step failed on the way (${step}).`,
          );
    }
    return turn.commands > 0
      ? format(
          tn(
            '{$count} step failed on the way ({$step}); the last command passed.',
            '{$count} steps failed on the way ({$step}); the last command passed.',
            { count, step },
            { comment: 'step: the first failed step, in markdown backticks' },
          ),
        )
      : format(
          tn(
            '{$count} step failed on the way ({$step}).',
            '{$count} steps failed on the way ({$step}).',
            { count, step },
            { comment: 'step: the first failed step, in markdown backticks' },
          ),
        );
  }
  if (turn.commands === 0) return '';
  if (turn.commands === 1) return format(t`The command passed.`);
  const count = turn.commands;
  return format(
    tn(
      'All {$count} commands passed.',
      'All {$count} commands passed.',
      { count },
      {
        comment: 'count: always two or more',
      },
    ),
  );
}

/**
 * The placeholder summary (FST-B-19): a short heading, one or two sentences
 * of outcome, a compact table of what changed and what ran (two rows or
 * more). LLM is in the entry's context menu (FST-B-27). Facts only — it never quotes
 * the agent's own prose.
 */
function summarize(entries: readonly FeedItem[]): string {
  const calls: FeedItem[] = [];
  walkItems(entries, item => {
    if (workKindOf(item)) calls.push(item);
  });
  const edits = calls.filter(c => workKindOf(c) === 'edit');
  const files = new Map<string, { added: number; removed: number }>();
  for (const e of edits) {
    const path = e.diff?.path || e.subject;
    if (!path) continue;
    const f = files.get(path) ?? { added: 0, removed: 0 };
    f.added += e.diff?.added ?? 0;
    f.removed += e.diff?.removed ?? 0;
    files.set(path, f);
  }
  const reads = [
    ...new Set(
      calls.filter(c => workKindOf(c) === 'read').map(c => baseName(c.fullPath ?? c.subject)),
    ),
  ].filter(Boolean);
  const searched = calls.filter(c => workKindOf(c) === 'search').length;
  const commands = calls.filter(c => workKindOf(c) === 'command');
  const failed = calls.filter(callFailed);
  const subagents = entries.filter(e => e.kind === 'subagent');
  const questions = entries.filter(e => e.kind === 'question' && e.question?.answered);
  const lastCommand = commands[commands.length - 1];
  const lastFailed = lastCommand !== undefined && callFailed(lastCommand);
  const names = [...files.keys()].map(baseName);

  const failedCommands = commands.filter(callFailed).length;
  // The table lists commands, so commands head the summary before reads.
  const heading = summaryHeading({
    names,
    lastFailed: lastFailed ? lastCommand : undefined,
    subagent: subagents[0],
    commands: commands.length,
    failedCommands,
    reads,
  });

  const did: string[] = [];
  if (files.size > 0) {
    const count = files.size;
    const added = String([...files.values()].reduce((n, f) => n + f.added, 0));
    const removed = String([...files.values()].reduce((n, f) => n + f.removed, 0));
    did.push(
      format(
        tn(
          'edited {$count} file (+{$added} −{$removed})',
          'edited {$count} files (+{$added} −{$removed})',
          { count, added, removed },
          { comment: 'added, removed: the lines added and removed' },
        ),
      ),
    );
  }
  if (reads.length > 0) did.push(workCountPhrase('read', reads.length));
  if (searched > 0) {
    const count = searched;
    did.push(format(tn('ran {$count} search', 'ran {$count} searches', { count })));
  }
  if (commands.length > 0) did.push(workCountPhrase('command', commands.length));
  if (subagents.length > 0) {
    const agents = listOf(subagents.map(s => s.author.name));
    did.push(
      format(
        t({
          comment: 'agents: the sub-agents\' names ("Explore and Plan")',
        })`delegated to ${agents}`,
      ),
    );
  }
  if (questions.length > 0) {
    const count = questions.length;
    did.push(format(tn('asked {$count} question', 'asked {$count} questions', { count })));
  }
  // "read 2 files, ran 3 commands and asked 1 question.": the last part joined by "and".
  const joined = did.join(', ');
  const cut = /, ([^,]*)$/.exec(joined);
  const done = cut ? joinAnd(joined.slice(0, cut.index), cut[1]!) : joined;
  const first =
    did.length > 0
      ? format(
          t({ comment: 'done: what the turn did ("read 2 files and ran 3 commands")' })`${done}.`,
        )
      : '';
  const outcome = summaryOutcome({
    lastFailed: lastFailed ? lastCommand : undefined,
    failed,
    commands: commands.length,
  });
  const paragraph = [first.charAt(0).toUpperCase() + first.slice(1), outcome]
    .filter(Boolean)
    .join(' ');

  // The table, at most six rows: every failed step first (the outcome
  // names them), then the edited files (the heading names them), then the
  // last commands that passed; files first, steps in call order. A failure
  // is bold, which the feed draws in the error tone (activity-feed.css).
  const MAX_ROWS = 6;
  const failedRows = failed.slice(0, MAX_ROWS);
  const fileEntries = [...files].slice(0, MAX_ROWS - failedRows.length);
  const room = Math.min(3, MAX_ROWS - failedRows.length - fileEntries.length);
  const passedRows = room > 0 ? commands.filter(c => !callFailed(c)).slice(-room) : [];
  const stepRows = calls
    .filter(c => failedRows.includes(c) || passedRows.includes(c))
    .map(c => {
      const step = shortStep(c).replace(/\|/g, '\\|');
      const result = callFailed(c)
        ? `**✕ ${format(t({ ctx: "a step's result" })`failed`)}**`
        : `✓ ${format(t({ ctx: "a step's result" })`passed`)}`;
      const time = workKindOf(c) === 'command' ? ` · ${seconds(c.durationMs)}` : '';
      return `| \`${step}\` | ${result}${time} |`;
    });
  const fileRows = fileEntries.map(([path, f]) => `| \`${path}\` | +${f.added} −${f.removed} |`);
  const rows = [...fileRows, ...stepRows];
  const lines = [`### ${heading}`, '', paragraph, ''];
  if (rows.length >= 2)
    lines.push(
      stepRows.length > 0
        ? `| ${format(t({ ctx: 'table column' })`Step`)} | ${format(t({ ctx: 'table column' })`Result`)} |`
        : `| ${format(t({ ctx: 'table column' })`File`)} | ${format(t({ ctx: 'table column' })`Change`)} |`,
      '| --- | --: |',
      ...rows,
    );
  // FST-B-27: LLM is in the entry's context menu, not a link in the summary.
  return lines.join('\n').trimEnd();
}

/** The number of the turn's entries: rows, with each call of a group counted. */
function countEntries(entries: readonly FeedItem[]): number {
  return entries.reduce(
    (n, e) => n + (e.kind === 'group' && e.children.length > 0 ? e.children.length : 1),
    0,
  );
}

/**
 * Executive: the items with every finished agent turn replaced by one
 * placeholder summary row (`executiveOf(row)` holds the turn). A turn is a
 * run of agent rows between human messages and open questions (which stay
 * in view; an answered question folds into its turn); the last turn of a live session (a running row) stays as it is.
 */
export function executiveRows(items: readonly FeedItem[]): FeedItem[] {
  const out: FeedItem[] = [];
  let turn: FeedItem[] = [];
  const flush = (finished: boolean) => {
    const agentRows = turn.filter(i => i.author.role === 'agent' || i.author.role === 'subagent');
    if (agentRows.length === 0 || !finished) {
      out.push(...turn);
      turn = [];
      return;
    }
    const entries = coalesceCompact(turn);
    const visible = entries.filter(e => !(e.kind === 'hidden' && !e.marker));
    const last = agentRows[agentRows.length - 1]!;
    const markdown = summarize(visible);
    const turnSummaryTitle = format(t`Turn summary`);
    const row: FeedItem = {
      ...last,
      id: `exec:${turn[0]!.id}`,
      kind: 'message',
      category: 'message',
      author: agentRows.find(r => r.author.role === 'agent')?.author ?? last.author,
      title: turnSummaryTitle,
      rawTitle: turnSummaryTitle,
      verb: turnSummaryTitle,
      subject: '',
      detail: '',
      text: markdown,
      outputLines: markdown.split('\n'),
      allLines: markdown.split('\n'),
      moreLines: 0,
      stderrLines: [],
      hasStderr: false,
      children: [],
      showMark: true,
      startMs: last.endMs || last.startMs,
      timeLabel: last.timeLabel,
      timeTitle: last.timeTitle,
      rawEvents: turn.flatMap(entry => entry.rawEvents),
      facts: [],
    };
    delete row.diff;
    delete row.pipeline;
    delete row.command;
    delete row.question;
    const model = [...agentRows].reverse().find(r => r.model)?.model;
    if (model) row.model = model;
    executive.set(row, { entries: visible, count: countEntries(visible), markdown });
    out.push(row);
    turn = [];
  };
  for (const item of items) {
    // Human messages and OPEN questions stay in view; an answered question
    // (and the answer folded into it) belongs to its turn.
    if (isHuman(item) || (item.kind === 'question' && !item.question?.answered)) {
      flush(true);
      out.push(item);
      continue;
    }
    turn.push(item);
  }
  const live = turn.some(i => i.state === 'running');
  flush(!live);
  return out;
}

/** The rows a GUI style shows (undefined: Compact, the feed stories' default). */
export function rowsFor(items: readonly FeedItem[], style: GuiStyle | undefined): FeedItem[] {
  switch (style) {
    case 'detailed':
      return flattenDetailed(items, false);
    case 'full':
      return flattenDetailed(items, true);
    case 'executive':
      return executiveRows(items);
    default:
      return coalesceCompact(items);
  }
}

// =============================================================================
// The exchange an entry came from (FST-B-12)
// =============================================================================

/** Whether an entry came from an LLM exchange (the agent's or a sub-agent's). */
export function fromExchange(item: FeedItem): boolean {
  if (item.author.role !== 'agent' && item.author.role !== 'subagent') return false;
  return item.kind !== 'hidden' && item.kind !== 'technical' && item.kind !== 'other';
}

type AnyEvent = Record<string, unknown>;

const timeOf = (e: AnyEvent): number => {
  const time = e['timestamp'] ?? e['ts'];
  if (typeof time === 'number') return time;
  if (typeof time === 'string') return Date.parse(time) || 0;
  return 0;
};

/** The `llm_request` events of a session, by time (for `exchangeIdOf`). */
export function exchangeIndex(
  events: readonly unknown[],
): { at: number; id: string; sub: string }[] {
  const out: { at: number; id: string; sub: string }[] = [];
  let n = 0;
  for (const raw of events) {
    const e = raw as AnyEvent;
    if (e?.['type'] !== 'llm_request') continue;
    n++;
    const own = e['exchange_id'] ?? e['exchangeId'] ?? e['request_id'] ?? e['id'];
    out.push({
      at: timeOf(e),
      id: typeof own === 'string' && own ? own : `ex-${String(n).padStart(3, '0')}`,
      sub: typeof e['parent_tool_use_id'] === 'string' ? (e['parent_tool_use_id'] as string) : '',
    });
  }
  return out.sort((a, b) => a.at - b.at);
}

/**
 * The exchange that produced an entry: the last `llm_request` at or before
 * it (of the same sub-agent, when a sub-agent wrote it); else a synthetic id
 * from the entry's first event (a recording without request events).
 */
export function exchangeIdOf(
  item: FeedItem,
  index: readonly { at: number; id: string; sub: string }[],
): string {
  const sub = item.author.role === 'subagent' ? (item.author.id ?? '') : '';
  let found: string | undefined;
  for (const ex of index) {
    if (ex.at > item.startMs + 1) break;
    if (ex.sub === sub || (!sub && !ex.sub)) found = ex.id;
  }
  if (found) return found;
  const first = (item.kind === 'group' ? item.children[0] : item) ?? item;
  return `ex-${first.id.replace(/[^a-z0-9]+/gi, '-').replace(/^-|-$/g, '')}`;
}
