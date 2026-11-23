/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The chat style's GUI styles (feed-styles.md §R4.5, FST-B-18/19, FST-B-25)
 * over the items `toFeedItems` built at Default:
 *
 *  - `compact`: consecutive work entries of one author between two prose
 *    entries coalesce into ONE cross-type group ("Read 3 files, ran 5
 *    commands, edited 2 files"; `groupKindsOf` → `data-group-kinds`). A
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

import { walkItems, type FeedItem } from './model';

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

const PHRASES: Record<WorkKind, [verb: string, one: string, many: string]> = {
  read: ['read', 'file', 'files'],
  search: ['searched', 'pattern', 'patterns'],
  command: ['ran', 'command', 'commands'],
  edit: ['edited', 'file', 'files'],
  tool: ['used', 'tool', 'tools'],
};

/** "Read 3 files, ran 5 commands, edited 2 files" (FST-B-18). */
export function groupTitle(members: readonly FeedItem[]): { title: string; kinds: WorkKind[] } {
  const counts = new Map<WorkKind, number>();
  for (const member of members) {
    const kind = workKindOf(member);
    if (kind) counts.set(kind, (counts.get(kind) ?? 0) + 1);
  }
  const kinds = [...counts.keys()];
  const parts = kinds.map(kind => {
    const n = counts.get(kind)!;
    const [verb, one, many] = PHRASES[kind];
    return `${verb} ${n} ${n === 1 ? one : many}`;
  });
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

/** A synthetic cross-type group over calls (in order). */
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
 * Compact (FST-B-18): runs of work rows of one author coalesce into one
 * cross-type group when the run holds two calls or more of more than one
 * kind; a run of one kind stays as production groups it.
 */
export function coalesceCompact(items: readonly FeedItem[]): FeedItem[] {
  const out: FeedItem[] = [];
  let run: FeedItem[] = [];
  const flush = () => {
    if (run.length === 0) return;
    const calls = run.flatMap(row => callsOf(row)!);
    const kinds = new Set(calls.map(workKindOf));
    if (calls.length > 1 && kinds.size > 1) out.push(crossGroup(calls));
    else out.push(...run);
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
const isProse = (item: FeedItem) => item.kind === 'message' || item.kind === 'completed';

function firstSentence(text: string, max = 180): string {
  const plain = text
    .replace(/`([^`]*)`/g, '$1')
    .replace(/\*\*?([^*]+)\*\*?/g, '$1')
    .replace(/^\s*(done|summary)\s*:\s*/i, '')
    .replace(/^\s*[-*]\s+/gm, '')
    .replace(/\s+/g, ' ')
    .trim();
  const m = /^(.+?[.!?])(\s|$)/.exec(plain);
  const s = m ? m[1]! : plain;
  return s.length > max ? `${s.slice(0, max - 1).trimEnd()}…` : s;
}

const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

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

function summarize(entries: readonly FeedItem[]): string {
  const calls: FeedItem[] = [];
  walkItems(entries, item => {
    if (workKindOf(item)) calls.push(item);
  });
  const prose = entries.filter(isProse);
  const edited = [
    ...new Set(
      calls
        .filter(c => workKindOf(c) === 'edit')
        .map(c => c.diff?.path || c.subject)
        .filter(Boolean),
    ),
  ];
  const read = calls.filter(c => workKindOf(c) === 'read').length;
  const searched = calls.filter(c => workKindOf(c) === 'search').length;
  const commands = calls.filter(c => workKindOf(c) === 'command');
  const failed = calls.filter(callFailed);
  const subagents = entries.filter(e => e.kind === 'subagent');
  const added = calls.reduce((n, c) => n + (c.diff?.added ?? 0), 0);
  const removed = calls.reduce((n, c) => n + (c.diff?.removed ?? 0), 0);

  const lastCall = calls[calls.length - 1];
  const heading =
    edited.length > 0
      ? `Changed ${edited.length === 1 ? edited[0] : plural(edited.length, 'file')}`
      : lastCall && callFailed(lastCall)
        ? `Stopped on a failing ${workKindOf(lastCall) === 'command' ? 'command' : 'step'}`
        : read + searched > 0
          ? `Explored ${read > 0 ? plural(read, 'file') : 'the code'}${commands.length > 0 ? ` and ran ${plural(commands.length, 'command')}` : ''}`
          : commands.length > 0
            ? `Ran ${plural(commands.length, 'command')}`
            : subagents.length > 0
              ? 'Delegated a search'
              : prose.length > 0
                ? 'Answered'
                : 'Worked';

  const did: string[] = [];
  if (read) did.push(`read ${plural(read, 'file')}`);
  if (searched) did.push(`searched ${plural(searched, 'pattern')}`);
  if (commands.length) did.push(`ran ${plural(commands.length, 'command')}`);
  if (edited.length) did.push(`edited ${plural(edited.length, 'file')} (+${added} −${removed})`);
  if (subagents.length) did.push(`asked ${plural(subagents.length, 'sub-agent')} for help`);
  const last = prose.length > 0 ? firstSentence(prose[prose.length - 1]!.text) : '';
  const lastFailed = failed.length > 0 && callFailed(calls[calls.length - 1]!);
  const outcome =
    failed.length === 0
      ? 'Everything it ran succeeded.'
      : lastFailed
        ? `${plural(failed.length, 'step')} failed, the last one included — this needs a look.`
        : `${plural(failed.length, 'step')} failed on the way and ${failed.length === 1 ? 'was' : 'were'} fixed.`;
  const paragraph = [
    did.length > 0 ? `The agent ${did.join(', ').replace(/, ([^,]*)$/, ' and $1')}.` : '',
    outcome,
    last ? `In its words: “${last}”` : '',
  ]
    .filter(Boolean)
    .join(' ');

  const lines = [`### ${heading}`, '', paragraph, ''];
  const checks = commands.slice(-4);
  if (checks.length > 0) {
    lines.push('| Command | Result | Time |', '| --- | --- | --: |');
    for (const c of checks) {
      const cmd = commandOf(c).replace(/\|/g, '\\|');
      const result = callFailed(c) ? '✕ failed' : '✓ ok';
      const short = cmd.length > 56 ? `${cmd.slice(0, 55)}…` : cmd;
      lines.push(`| \`${short}\` | ${result} | ${seconds(c.durationMs)} |`);
    }
    lines.push('');
  }
  if (edited.length > 0) {
    lines.push(...edited.slice(0, 5).map(path => `- [\`${path}\`](#${encodeURIComponent(path)})`));
    if (edited.length > 5) lines.push(`- and ${edited.length - 5} more`);
    lines.push('');
  } else if (subagents.length > 0) {
    lines.push(
      ...subagents.map(
        s => `- ${s.author.name}: ${firstSentence(s.outputLines.join(' ') || s.subject, 120)}`,
      ),
      '',
    );
  }
  lines.push('[Open the turn in RAW LLM](#raw-llm)');
  return lines.join('\n');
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
 * run of agent rows between human messages and questions (which stay in
 * view); the last turn of a live session (a running row) stays as it is.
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
    const row: FeedItem = {
      ...last,
      id: `exec:${turn[0]!.id}`,
      kind: 'message',
      category: 'message',
      author: agentRows.find(r => r.author.role === 'agent')?.author ?? last.author,
      title: 'Turn summary',
      rawTitle: 'Turn summary',
      verb: 'Turn summary',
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
      rawEvents: turn.flatMap(t => t.rawEvents),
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
    if (isHuman(item) || item.kind === 'question') {
      flush(true);
      out.push(item);
      continue;
    }
    if (item.answerOf !== undefined) {
      out.push(item);
      continue;
    }
    turn.push(item);
  }
  const live = turn.some(i => i.state === 'running');
  flush(!live);
  return out;
}

/** The rows a GUI style shows (undefined: Compact, the chat stories' default). */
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
  const t = e['timestamp'] ?? e['ts'];
  if (typeof t === 'number') return t;
  if (typeof t === 'string') return Date.parse(t) || 0;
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
