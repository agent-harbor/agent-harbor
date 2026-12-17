/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * How a session's events become the rows of the activity feed
 * (specs/Activity-Feed-Presentation.md): technical events hidden (AFP-AREQ2),
 * one fact shown once (AREQ3b), runs coalesced (AFP-AREQ3), and the verbosity
 * knob (AFP-AREQ4), with everything reachable by expanding (AFP-AREQ1).
 *
 * The rules are data: assets/activity-presentation.json (its `$comment` states
 * the algorithm), the table the TUI's Agent Activity view reads too. This file
 * is a pure function over it: events and a level in, rows out.
 *
 * The table's display texts (`levels[].name`, `runs.titles`, `runs.summary`,
 * `subagents.done` and `subagents.parts`) are English, the TUI's source. The
 * WebUI shows each through a message of the same English text
 * (`levelName`, `runTitle`, `summaryPart`, …), so a locale can translate it;
 * a category or part the messages do not know falls back to the table's text.
 * Tool-call titles (`Read(src/a.rs)`, `Bash(cargo test)`, `Agent(…)`) name
 * tools as the agents do and stay as they are.
 */

import tableText from '../../../../assets/activity-presentation.json?raw';

import { format, t, tn } from '../l10n';

// =============================================================================
// The table
// =============================================================================

export type Verbosity = 0 | 1 | 2 | 3;

export type ActivityCategory =
  | 'user'
  | 'message'
  | 'thought'
  | 'question'
  | 'read'
  | 'search'
  | 'edit'
  | 'command'
  | 'tool'
  | 'subagent'
  | 'anti_halting'
  | 'technical'
  | 'other';

interface LevelRule {
  level: Verbosity;
  name: string;
  outputLines: number | null;
  thoughtLines: number | null;
}

interface PresentationTable {
  defaultVerbosity: Verbosity;
  levels: LevelRule[];
  markersFrom: Verbosity;
  technical: string[];
  technicalOutputs?: string[];
  technicalInputs?: string[];
  types: Record<string, ActivityCategory>;
  tools: Record<'read' | 'search' | 'edit' | 'shell' | 'subagent', string[]>;
  commands: Array<{ category: ActivityCategory; match: string }>;
  merge: Array<{ rule: string; by: string; windowMs?: number }>;
  subagents?: SubagentRules;
  commandPaths: Array<{ match: string; decode?: 'base64' }>;
  /** The verb a shell call is titled by, by its category (Claude Code's tool names). */
  verbs?: Partial<Record<ActivityCategory, string>>;
  outputPreamble: string[];
  outputWrappers?: string[];
  failure: { statuses: string[]; noExitCode: number; outputPatterns: string[] };
  runs: {
    gapMs: number;
    breakOn: ActivityCategory[];
    titles: Record<string, string>;
    summary: { title: string; parts: Record<string, string> };
  };
}

/** How a sub-agent's events are told and merged into its call (AREQ3b). */
interface SubagentRules {
  idFromOutput: string[];
  nameArgs: string[];
  promptArgs: string[];
  windowMs: number;
  completions: Array<{
    type: string;
    match: string;
    by: 'agentId' | 'callId';
    id?: string;
    result?: string;
    status?: string;
    toolUses?: string;
    tokens?: string;
    durationMs?: string;
  }>;
  control: string[];
  controlTargetArgs: string[];
  done: string;
  parts: { toolUses: string; tokens: string; duration: string };
}

const table = JSON.parse(tableText) as PresentationTable;
const technicalTypes = new Set(table.technical);
const technicalOutputs = (table.technicalOutputs ?? []).map(source => new RegExp(source, 'm'));
const technicalInputs = (table.technicalInputs ?? []).map(source => new RegExp(source));
const toolCategory = new Map<string, ActivityCategory | 'shell'>();
for (const [category, names] of Object.entries(table.tools)) {
  for (const name of names) toolCategory.set(name, category as ActivityCategory | 'shell');
}
const commandRules = table.commands.map(rule => ({ ...rule, re: new RegExp(rule.match) }));
const commandPaths = table.commandPaths.map(rule => ({ ...rule, re: new RegExp(rule.match) }));
const preambles = table.outputPreamble.map(source => new RegExp(source));
const wrappers = (table.outputWrappers ?? []).map(source => new RegExp(source));

/**
 * A call's output without what the agent wraps around it: Codex's
 * `Chunk ID: … Wall time: … Output:` preamble, Claude Code's
 * `<tool_use_error>` tags. Every view of a call's output shows it so.
 */
export function cleanCallOutput(output: string): string {
  let text = output;
  for (const preamble of preambles) text = text.replace(preamble, '');
  for (const wrapper of wrappers) text = text.replace(wrapper, '$1');
  return text;
}
const failurePatterns = table.failure.outputPatterns.map(source => new RegExp(source, 'm'));
const breakOn = new Set(table.runs.breakOn);
const mergeRules = new Map(table.merge.map(rule => [rule.rule, rule]));

/** A level's name in the current locale; the table's own for a level the messages do not know. */
function levelName(level: number, tableName: string): string {
  switch (level) {
    case 0:
      return format(t({ ctx: 'activity verbosity level' })`Summary`);
    case 1:
      return format(t({ ctx: 'activity verbosity level' })`Default`);
    case 2:
      return format(t({ ctx: 'activity verbosity level' })`Detailed`);
    case 3:
      return format(t({ ctx: 'activity verbosity level' })`Everything`);
    default:
      return tableName;
  }
}

/** The verbosity levels, from the table: 0 Summary … 3 Everything (`name` read in the current locale). */
export const VERBOSITY_LEVELS: ReadonlyArray<{ level: Verbosity; name: string }> = table.levels.map(
  ({ level, name }) => ({
    level,
    get name() {
      return levelName(level, name);
    },
  }),
);
/** The default level (AFP-AREQ4). */
export const DEFAULT_VERBOSITY: Verbosity = table.defaultVerbosity;

/** The next level, wrapping (the knob's `Alt+V`). */
export function nextVerbosity(level: Verbosity): Verbosity {
  return ((level + 1) % VERBOSITY_LEVELS.length) as Verbosity;
}

/** A level's name, in the current locale. */
export function verbosityName(level: Verbosity): string {
  return VERBOSITY_LEVELS[level]?.name ?? String(level);
}

/** A value read from settings or a URL as a level; the default when it is not one. */
export function parseVerbosity(value: unknown): Verbosity {
  const n = typeof value === 'string' ? Number(value.trim()) : value;
  return typeof n === 'number' && Number.isInteger(n) && n >= 0 && n <= 3
    ? (n as Verbosity)
    : DEFAULT_VERBOSITY;
}

// =============================================================================
// The rows
// =============================================================================

export type ActivityRowKind =
  /** One fact: a message, a thought, a tool call with its result, an edit… */
  | 'event'
  /** A coalesced run (AFP-AREQ3); its members are the run's rows. */
  | 'group'
  /** Level 0: one turn's work (AFP-AREQ4); its members are its level-1 rows. */
  | 'summary'
  /** A run of technical events left out (AFP-AREQ2); its members are their quiet rows. */
  | 'hidden'
  /** A technical event shown (level 3, or a revealed `hidden` row's member). */
  | 'technical';

export type ActivityRowState = 'running' | 'ok' | 'failed';

export interface ActivityRow {
  /** Stable across levels for the same first event: `<kind>:<first event index>`. */
  id: string;
  kind: ActivityRowKind;
  category: ActivityCategory;
  /** The events this row shows itself (the merged facts, AREQ3b), in order. */
  events: number[];
  /** The rows it expands into (group, summary, hidden). */
  members: ActivityRow[];
  /** The row's main event (its card in the GUI); the first of `events`, or of the first member. */
  primary: number;
  /** `Read(src/a.rs)`, `Read 4 files`, `Worked 2m`, the message's first line… */
  title: string;
  /** The subjects (`auth.rs, session.rs, +2`), the result line, a summary's parts. */
  detail: string;
  /** The tool's name, for a tool call. */
  tool?: string;
  /** The command a shell call ran. */
  command?: string;
  /** The file a read or an edit touched. */
  path?: string;
  /** The full text: a message, a thought, a call's output. */
  text?: string;
  /** How many lines of `text` the level shows (null: all; 0: none). */
  clampLines: number | null;
  state: ActivityRowState;
  /** Failed calls in the row (a group's members included). */
  failed: number;
  startMs: number;
  endMs: number;
  /** For `hidden`: whether the `· N hidden ·` marker is shown. */
  marker?: boolean;
  /** Level 3: the types of the source events (AREQ3b). */
  sources?: string[];
  /**
   * For the agent's messages and thoughts: the model that was serving the
   * session then (the latest the events named), so the row's sender is the
   * model by its name (AFP-AREQ5), as in the agent rows of the transcript.
   */
  model?: string;
  /**
   * For a sub-agent: the prompt it was started with (its call's `prompt`
   * argument), shown with its report when the row is opened (FST-B-44).
   */
  prompt?: string;
}

export interface PresentOptions {
  /** Treat the last tool call without a result as running (a live session). Default true. */
  live?: boolean;
}

// =============================================================================
// Reading the events
// =============================================================================

type AnyEvent = { type?: unknown } & Record<string, unknown>;

const str = (value: unknown): string => (typeof value === 'string' ? value : '');

function eventMs(event: AnyEvent): number {
  const { timestamp, ts } = event;
  if (typeof timestamp === 'number' && Number.isFinite(timestamp)) {
    // Nanoseconds and microseconds to milliseconds.
    if (timestamp > 1e17) return Math.floor(timestamp / 1e6);
    if (timestamp > 1e14) return Math.floor(timestamp / 1e3);
    return timestamp;
  }
  const text = str(timestamp) || str(ts);
  const parsed = text ? Date.parse(text) : NaN;
  return Number.isFinite(parsed) ? parsed : 0;
}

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

const toolName = (event: AnyEvent): string => str(event['tool_name']) || str(event['name']);
const toolCallId = (event: AnyEvent): string =>
  str(event['tool_execution_id']) || str(event['tool_call_id']) || str(event['toolCallId']);

function commandOf(event: AnyEvent): string {
  const args = toolArgs(event);
  const command = args['cmd'] ?? args['command'];
  if (Array.isArray(command)) return command.map(String).join(' ');
  return str(command).trim();
}

function decodeBase64(text: string): string {
  try {
    const bytes = Uint8Array.from(atob(text), c => c.charCodeAt(0));
    return new TextDecoder().decode(bytes);
  } catch {
    return '';
  }
}

/** The file a shell command writes or reads, when a `commandPaths` rule names it. */
function commandPath(command: string): string {
  for (const rule of commandPaths) {
    const found = rule.re.exec(command)?.[1];
    if (found) return rule.decode === 'base64' ? decodeBase64(found) : found;
  }
  return '';
}

function pathOf(event: AnyEvent): string {
  const args = toolArgs(event);
  return (
    str(event['file_path']) ||
    str(event['path']) ||
    str(args['file_path']) ||
    str(args['path']) ||
    str(args['filePath']) ||
    str(args['notebook_path']) ||
    commandPath(commandOf(event))
  );
}

function patternOf(event: AnyEvent): string {
  const args = toolArgs(event);
  return str(args['pattern']) || str(args['query']) || str(args['regex']);
}

const isToolEvent = (type: string) =>
  type === 'tool_use' || type === 'tool_result' || type === 'tool_execution';

/** An event's category (step 1 of the table's algorithm). */
export function classifyEvent(event: AnyEvent): ActivityCategory {
  const type = str(event.type);
  if (technicalTypes.has(type)) return 'technical';
  if (type === 'user_input') {
    // A nudge the agent's harness sends as the user is not the user's message.
    const text = str(event['content']);
    return technicalInputs.some(re => re.test(text)) ? 'technical' : 'user';
  }
  if (type === 'agent_question') return 'question';
  if (type === 'thought' || type === 'thinking') {
    return type === 'thinking' || str(event['reasoning']) ? 'thought' : 'message';
  }
  if (isToolEvent(type)) {
    const category = toolCategory.get(toolName(event).toLowerCase());
    if (category === 'shell') {
      const command = commandOf(event);
      return commandRules.find(rule => rule.re.test(command))?.category ?? 'command';
    }
    return category ?? 'tool';
  }
  return table.types[type] ?? 'other';
}

function eventFailed(event: AnyEvent): boolean {
  const status = str(event['status']).toLowerCase();
  if (table.failure.statuses.includes(status)) return true;
  const code = event['exit_code'];
  if (typeof code === 'number' && code !== 0 && code !== table.failure.noExitCode) return true;
  const output = str(event['tool_output']) || str(event['output']);
  return output !== '' && failurePatterns.some(re => re.test(output));
}

/** A model id an event names, when it names a real one (not `unknown`/`default`). */
function namedModel(event: AnyEvent): string {
  const real = (value: unknown) => {
    const text = str(value).trim();
    return text && !/^(?:unknown|default)$/i.test(text) ? text : '';
  };
  const own = real(event['model']);
  if (own) return own;
  if (str(event.type) === 'orchestration' && str(event['kind']) === 'model_selected') {
    const payload = event['payload'];
    if (payload && typeof payload === 'object') {
      return real((payload as Record<string, unknown>)['model']);
    }
  }
  return '';
}

/**
 * The model serving the session at each event: the latest one an event named
 * (an LLM request, a usage record, the agent's own report), else the first
 * one the session names at all.
 */
function modelsAt(events: readonly AnyEvent[]): string[] {
  const out: string[] = [];
  let current = '';
  for (const event of events) {
    current = namedModel(event) || current;
    out.push(current);
  }
  const first = out.find(Boolean) ?? '';
  return out.map(model => model || first);
}

// =============================================================================
// Step 2: the facts (merged events)
// =============================================================================

interface Fact {
  events: number[];
  category: ActivityCategory;
  start: number;
  end: number;
  callId?: string;
  command?: string;
  path?: string;
  tool?: string;
  /** A sub-agent's call: what its own and its reports' events tell (AREQ3b). */
  subagent?: SubagentFacts;
}

interface SubagentFacts {
  name: string;
  agentId: string;
  /** The prompt, whitespace-normalized (matched against the sub-agent's first input). */
  prompt: string;
  /** The prompt as the call gave it (its line breaks and markdown kept). */
  promptText: string;
  promptTaken?: boolean;
  /** The sub-agent's final report, once a completion named it. */
  result?: string;
  status?: string;
  toolUses?: number;
  tokens?: number;
  durationMs?: number;
  /** When the completion arrived. */
  doneAt?: number;
}

const sameFile = (a: string, b: string) =>
  a !== '' && b !== '' && (a === b || a.endsWith(`/${b}`) || b.endsWith(`/${a}`));

function window(rule: string): number {
  return mergeRules.get(rule)?.windowMs ?? 0;
}

function buildFacts(events: readonly AnyEvent[]): Fact[] {
  const facts: Fact[] = [];
  const byCall = new Map<string, Fact>();
  const add = (fact: Fact, index: number, at: number) => {
    fact.events.push(index);
    fact.end = Math.max(fact.end, at);
  };
  // The latest fact back to `limit` ms before `at` that `match` accepts.
  const recent = (at: number, limit: number, match: (fact: Fact) => boolean): Fact | undefined => {
    for (let i = facts.length - 1; i >= 0; i--) {
      const fact = facts[i]!;
      if (at - fact.end > limit) {
        // Facts are in arrival order; an older one may still end later (a long call).
        if (at - fact.start > limit) continue;
      }
      if (match(fact)) return fact;
    }
    return undefined;
  };

  events.forEach((event, index) => {
    const type = str(event.type);
    const at = eventMs(event);
    const category = classifyEvent(event);

    if (isToolEvent(type)) {
      const id = toolCallId(event);
      const command = commandOf(event);
      // One call id is one fact (rule tool-call).
      const known = id && mergeRules.has('tool-call') ? byCall.get(id) : undefined;
      if (known) {
        add(known, index, at);
        if (!known.command && command) known.command = command;
        return;
      }
      // The recorder's own observation of a command a call already ran.
      if (type === 'tool_execution' && command && mergeRules.has('recorder-observation')) {
        const observed = recent(
          at,
          window('recorder-observation'),
          fact => fact.command === command && fact.events.some(i => events[i]?.type === 'tool_use'),
        );
        if (observed) {
          add(observed, index, at);
          return;
        }
      }
      const fact: Fact = {
        events: [index],
        category,
        start: at,
        end: at,
        tool: toolName(event),
      };
      if (id) fact.callId = id;
      if (command) fact.command = command;
      const path = pathOf(event);
      if (path) fact.path = path;
      if (id) byCall.set(id, fact);
      facts.push(fact);
      return;
    }

    if ((type === 'file_edit' || type === 'diff') && mergeRules.has('file-edit-diff')) {
      const path = pathOf(event);
      const into = recent(
        at,
        window('file-edit-diff'),
        fact => fact.category === 'edit' && sameFile(fact.path ?? '', path),
      );
      if (into) {
        add(into, index, at);
        return;
      }
    }

    const fact: Fact = { events: [index], category, start: at, end: at };
    const path = pathOf(event);
    if (path) fact.path = path;
    facts.push(fact);
  });

  // A call whose output says the agent's harness refused it is noise, not
  // work (AFP-AREQ2): technical, hidden with the other technical events.
  if (technicalOutputs.length) {
    for (const fact of facts) {
      if (!fact.callId || fact.category === 'technical') continue;
      const output = outputOf(fact, events);
      if (output && technicalOutputs.some(re => re.test(output))) fact.category = 'technical';
    }
  }

  // A file_edit or diff no earlier call took: the edit call of its path just
  // after it (the feed's record can precede the call's), else the nearest edit
  // call that names no path (a script that writes the file).
  if (mergeRules.has('file-edit-diff')) {
    const limit = window('file-edit-diff');
    const isRecord = (fact: Fact) =>
      fact.events.every(i => events[i]?.type === 'file_edit' || events[i]?.type === 'diff');
    for (let i = 0; i < facts.length; i++) {
      const fact = facts[i]!;
      if (!isRecord(fact)) continue;
      const near = (other: Fact) => Math.abs(other.start - fact.start) <= limit;
      const calls = facts.filter(
        other =>
          other !== fact && other.callId !== undefined && other.category === 'edit' && near(other),
      );
      const distance = (other: Fact) => Math.abs(other.start - fact.start);
      const byDistance = (a: Fact, b: Fact) => distance(a) - distance(b);
      const target =
        calls.filter(other => sameFile(other.path ?? '', fact.path ?? '')).sort(byDistance)[0] ??
        calls
          .filter(other => !other.path && !other.events.some(e => events[e]?.type === 'file_edit'))
          .sort(byDistance)[0];
      if (!target) continue;
      target.events = [...target.events, ...fact.events].sort((a, b) => a - b);
      target.start = Math.min(target.start, fact.start);
      target.end = Math.max(target.end, fact.end);
      if (!target.path && fact.path) target.path = fact.path;
      facts.splice(i, 1);
      i--;
    }
  }

  // An agent message that only repeats the command beside it (rule echoed-command).
  if (mergeRules.has('echoed-command')) {
    const limit = window('echoed-command');
    for (let i = 0; i < facts.length; i++) {
      const fact = facts[i]!;
      if (fact.category !== 'message' || fact.events.length !== 1) continue;
      const text = str(events[fact.events[0]!]?.['thought']).trim();
      if (!text) continue;
      const echoes = (other: Fact | undefined) =>
        other?.command !== undefined &&
        (other.command === text || `$ ${other.command}` === text) &&
        Math.abs(other.start - fact.start) <= limit;
      const target = echoes(facts[i + 1])
        ? facts[i + 1]
        : echoes(facts[i - 1])
          ? facts[i - 1]
          : null;
      if (target) {
        target.events = [...target.events, ...fact.events].sort((a, b) => a - b);
        target.start = Math.min(target.start, fact.start);
        facts.splice(i, 1);
        i--;
      }
    }
  }
  if (table.subagents) mergeSubagents(facts, events, table.subagents);
  return facts;
}

const compiledSubagents = table.subagents
  ? {
      ids: table.subagents.idFromOutput.map(source => new RegExp(source)),
      completions: table.subagents.completions.map(rule => ({
        ...rule,
        re: new RegExp(rule.match),
        idRe: rule.id ? new RegExp(rule.id) : undefined,
        resultRe: rule.result ? new RegExp(rule.result) : undefined,
        statusRe: rule.status ? new RegExp(rule.status) : undefined,
        toolUsesRe: rule.toolUses ? new RegExp(rule.toolUses) : undefined,
        tokensRe: rule.tokens ? new RegExp(rule.tokens) : undefined,
        durationRe: rule.durationMs ? new RegExp(rule.durationMs) : undefined,
      })),
      control: new Set(table.subagents.control.map(name => name.toLowerCase())),
    }
  : undefined;

const normText = (text: string) => text.replace(/\s+/g, ' ').trim();

/** The text of a message or a user's input. */
function textOf(event: AnyEvent): string {
  return str(event['thought']) || str(event['text']) || str(event['content']);
}

/**
 * A sub-agent is one row (AREQ3b): its call, the prompt the sub-agent was
 * started with (the agent's session records it as the sub-agent's user
 * input), the completion the parent was told (`Sub-agent <id> completed: …`,
 * a `<task-notification>`), the sub-agent's own final message when it says
 * the same, and the calls that wait for, message or stop it.
 */
function mergeSubagents(facts: Fact[], events: readonly AnyEvent[], rules: SubagentRules): void {
  const compiled = compiledSubagents!;
  const spawns: Fact[] = [];
  for (const fact of facts) {
    if (fact.category !== 'subagent' || !fact.callId) continue;
    const use = fact.events.map(i => events[i]!).find(e => str(e.type) === 'tool_use');
    const args = use ? toolArgs(use) : {};
    const pick = (names: string[]) =>
      names.map(name => args[name]).find((v): v is string => typeof v === 'string' && !!v.trim());
    let agentId = '';
    for (const index of fact.events) {
      const output = str(events[index]!['tool_output']) || str(events[index]!['output']);
      for (const re of compiled.ids) {
        agentId = re.exec(output)?.[1] ?? '';
        if (agentId) break;
      }
      if (agentId) break;
    }
    fact.subagent = {
      name: (pick(rules.nameArgs) ?? '').trim(),
      agentId,
      prompt: normText(pick(rules.promptArgs) ?? ''),
      promptText: (pick(rules.promptArgs) ?? '').trim(),
    };
    spawns.push(fact);
  }
  if (spawns.length === 0) return;

  const absorb = (into: Fact, fact: Fact) => {
    into.events = [...into.events, ...fact.events].sort((a, b) => a - b);
    into.end = Math.max(into.end, fact.end);
  };
  const byId = (by: 'agentId' | 'callId', id: string) =>
    spawns.find(spawn => (by === 'callId' ? spawn.callId : spawn.subagent!.agentId) === id);
  const number = (re: RegExp | undefined, text: string) => {
    const found = re?.exec(text)?.[1];
    return found === undefined ? undefined : Number(found);
  };

  for (let i = 0; i < facts.length; i++) {
    const fact = facts[i]!;
    if (fact.subagent) continue;
    const first = events[fact.events[0]!]!;
    const type = str(first.type);
    let target: Fact | undefined;

    if ((fact.category === 'user' || fact.category === 'message') && fact.events.length === 1) {
      const text = textOf(first);
      // A completion the parent was told.
      for (const rule of compiled.completions) {
        if (rule.type !== type) continue;
        const match = rule.re.exec(text);
        if (!match) continue;
        const id = (rule.idRe ? rule.idRe.exec(text)?.[1] : match[1]) ?? '';
        target = id ? byId(rule.by, id.trim()) : undefined;
        if (!target) continue;
        const sub = target.subagent!;
        const result = rule.resultRe
          ? (rule.resultRe.exec(text)?.[1] ?? '')
          : text.slice(match[0].length);
        sub.result = result.trim();
        const status = rule.statusRe?.exec(text)?.[1];
        if (status) sub.status = status.trim();
        const toolUses = number(rule.toolUsesRe, text);
        if (toolUses !== undefined) sub.toolUses = toolUses;
        const tokens = number(rule.tokensRe, text);
        if (tokens !== undefined) sub.tokens = tokens;
        const durationMs = number(rule.durationRe, text);
        if (durationMs !== undefined) sub.durationMs = durationMs;
        sub.doneAt = fact.start;
        break;
      }
      // The prompt the sub-agent was started with, as its first input.
      if (!target && fact.category === 'user') {
        const said = normText(text);
        target = [...spawns]
          .reverse()
          .find(
            spawn =>
              !spawn.subagent!.promptTaken &&
              spawn.subagent!.prompt !== '' &&
              spawn.subagent!.prompt === said &&
              fact.start >= spawn.start &&
              fact.start - spawn.start <= rules.windowMs,
          );
        if (target) target.subagent!.promptTaken = true;
      }
    } else if (
      fact.callId &&
      fact.category !== 'technical' &&
      compiled.control.has((fact.tool ?? '').toLowerCase())
    ) {
      // A call that waits for, messages or stops a sub-agent: the one it names, else the latest.
      const use = fact.events.map(e => events[e]!).find(e => str(e.type) === 'tool_use') ?? first;
      const args = toolArgs(use);
      const named = rules.controlTargetArgs
        .map(name => args[name])
        .find((v): v is string => typeof v === 'string' && v !== '');
      target =
        (named ? byId('agentId', named) : undefined) ??
        [...spawns].reverse().find(spawn => spawn.start <= fact.start);
    }
    if (target) {
      absorb(target, fact);
      facts.splice(i, 1);
      i--;
    }
  }

  // The sub-agent's own final message (or the parent's repeat of it): the report, once.
  for (let i = 0; i < facts.length; i++) {
    const fact = facts[i]!;
    if (fact.category !== 'message' || fact.events.length !== 1) continue;
    const said = normText(textOf(events[fact.events[0]!]!));
    if (!said) continue;
    const target = spawns.find(
      spawn =>
        spawn.subagent!.result !== undefined &&
        normText(spawn.subagent!.result) === said &&
        fact.start >= spawn.start,
    );
    if (!target) continue;
    absorb(target, fact);
    facts.splice(i, 1);
    i--;
  }
}

// =============================================================================
// Rows
// =============================================================================

const TOOL_CATEGORIES = new Set<ActivityCategory>(['read', 'search', 'edit', 'command', 'tool']);

function firstLine(text: string): string {
  return (
    text
      .split('\n')
      .map(line => line.trim())
      .find(Boolean) ?? ''
  );
}

const baseName = (path: string) => path.split('/').filter(Boolean).pop() ?? path;

/** A table template's English text for `n`: `{n}` the count, `{s}` an `s` unless n is 1. */
function plural(template: string, n: number): string {
  return template.replace(/\{n\}/g, String(n)).replace(/\{s\}/g, n === 1 ? '' : 's');
}

/**
 * A run's title (`runs.titles`): `Read 3 files`, `Used 2 tools`. The
 * activity feed's own summaries reuse it (`Ran 3 commands`).
 */
export function runTitle(category: string, count: number): string {
  switch (category) {
    case 'read':
      return format(tn('Read {$count} file', 'Read {$count} files', { count }));
    case 'search':
      return format(tn('Searched {$count} time', 'Searched {$count} times', { count }));
    case 'edit':
      return format(tn('Edited {$count} file', 'Edited {$count} files', { count }));
    case 'command':
      return format(tn('Ran {$count} command', 'Ran {$count} commands', { count }));
    case 'tool':
    case 'mixed':
      return format(tn('Used {$count} tool', 'Used {$count} tools', { count }));
    default:
      return plural(table.runs.titles[category] ?? table.runs.titles['mixed']!, count);
  }
}

/**
 * Work done, lower case, as a part of a longer line: `read 3 files`,
 * `edited 1 file`, `ran 2 commands`, `used 4 tools` (the turn summary's
 * parts here; the activity feed's titles and summaries).
 */
export function workCountPhrase(kind: 'read' | 'edit' | 'command' | 'tool', count: number): string {
  switch (kind) {
    case 'read':
      return format(tn('read {$count} file', 'read {$count} files', { count }));
    case 'edit':
      return format(tn('edited {$count} file', 'edited {$count} files', { count }));
    case 'command':
      return format(tn('ran {$count} command', 'ran {$count} commands', { count }));
    case 'tool':
      return format(tn('used {$count} tool', 'used {$count} tools', { count }));
  }
}

/** A part of a turn summary's detail (`runs.summary.parts`): `read 3 files`, `2 messages`. */
function summaryPart(category: string, template: string, count: number): string {
  switch (category) {
    case 'read':
    case 'command':
    case 'edit':
    case 'tool':
      return workCountPhrase(category as 'read' | 'command' | 'edit' | 'tool', count);
    case 'search':
      return format(tn('searched {$count} time', 'searched {$count} times', { count }));
    case 'subagent':
      return format(tn('{$count} sub-agent', '{$count} sub-agents', { count }));
    case 'message':
      return format(tn('{$count} message', '{$count} messages', { count }));
    case 'thought':
      return format(tn('{$count} thought', '{$count} thoughts', { count }));
    default:
      return plural(template, count);
  }
}

/** "Running…": a call or sub-agent still at work. */
const runningText = () => format(t`Running…`);

/** `Error: <first line>`, or `Error: failed` when the output says nothing. */
function errorDetail(line: string): string {
  if (!line) return format(t`Error: failed`);
  return format(t({ comment: "line: the first line of the failed call's output" })`Error: ${line}`);
}

/** `12s`, `2m 5s`, `1h 4m`. */
export function formatWorkDuration(ms: number): string {
  const seconds = Math.max(0, Math.round(ms / 1000));
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return seconds % 60 ? `${minutes}m ${seconds % 60}s` : `${minutes}m`;
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
}

/** The output text of a call: its result's output, else the observation's. */
function outputOf(fact: Fact, events: readonly AnyEvent[]): string {
  for (const index of fact.events) {
    const event = events[index]!;
    const output = cleanCallOutput(str(event['tool_output']) || str(event['output']));
    if (output) return output;
  }
  return '';
}

function lineCountOf(text: string): number {
  return text ? text.replace(/\n$/, '').split('\n').length : 0;
}

/** The verb a shell call is titled by, by what it does (the table's `verbs`). */
const CATEGORY_NAMES: Partial<Record<ActivityCategory, string>> = table.verbs ?? {};

/** A tool call's header (`Read(src/a.rs)`) and result line (`Read 8 lines`). */
function describeCall(fact: Fact, events: readonly AnyEvent[], failed: boolean, running: boolean) {
  const first = events[fact.events[0]!]!;
  const tool = fact.tool || toolName(first) || str(first.type);
  const path = fact.path ?? pathOf(first);
  const subject =
    fact.command ||
    (path ? path : '') ||
    patternOf(first) ||
    str(toolArgs(first)['description']) ||
    str(toolArgs(first)['task_name']) ||
    '';
  // A script that writes a named file reads as the edit it is: `Edit(src/a.rs)`.
  const scripted = fact.command ? commandPath(fact.command) : '';
  // A shell tool (Codex's `exec_command`) is named as Claude Code names its
  // own, `Bash(…)`, or by the file it reads or writes (`Read(Cargo.toml)`),
  // never by its raw name.
  const shown =
    toolCategory.get(tool.toLowerCase()) === 'shell' ? (CATEGORY_NAMES.command ?? tool) : tool;
  const title = scripted
    ? `${CATEGORY_NAMES[fact.category] ?? tool}(${scripted})`
    : subject
      ? `${shown}(${subject})`
      : shown;
  const output = outputOf(fact, events);
  let detail: string;
  if (running) detail = runningText();
  else if (failed) {
    // The agent's own `Error:` prefix is removed, so the line reads once.
    detail = errorDetail(firstLine(output).replace(/^Error:\s*/, ''));
  } else if (fact.category === 'read') {
    const count = lineCountOf(output);
    // English says "lines" for one too (`Read 1 lines`), as the TUI does.
    detail = format(
      tn('Read {$count} lines', 'Read {$count} lines', { count }, { ctx: "a read call's result" }),
    );
  } else if (fact.category === 'edit') {
    const counts = editCounts(fact, events);
    const file = baseName(path);
    detail = counts
      ? `+${counts.added} −${counts.removed}`
      : format(t({ comment: 'file: the name of the file the call wrote' })`Updated ${file}`);
  } else detail = firstLine(output) || format(t`(no output)`);
  return { title, detail, output, tool, path };
}

function editCounts(fact: Fact, events: readonly AnyEvent[]) {
  let added = 0;
  let removed = 0;
  let any = false;
  for (const index of fact.events) {
    const event = events[index]!;
    if (typeof event['lines_added'] === 'number') {
      added += event['lines_added'];
      removed += typeof event['lines_removed'] === 'number' ? event['lines_removed'] : 0;
      any = true;
    }
  }
  return any ? { added, removed } : null;
}

function factRow(
  fact: Fact,
  events: readonly AnyEvent[],
  level: LevelRule,
  runningCall: boolean,
  kind: ActivityRowKind,
  models: readonly string[] = [],
  live = false,
): ActivityRow {
  const first = events[fact.events[0]!]!;
  // A sub-agent fails by its own call or its reported status, not by the
  // calls merged into it that wait for or message it.
  const ownEvents = fact.subagent
    ? fact.events.filter(i => toolCallId(events[i]!) === fact.callId)
    : fact.events;
  const failed =
    TOOL_CATEGORIES.has(fact.category) || fact.category === 'subagent'
      ? ownEvents.some(i => eventFailed(events[i]!)) ||
        (fact.subagent?.status !== undefined &&
          table.failure.statuses.concat(['killed', 'cancelled']).includes(fact.subagent.status))
      : false;
  const row: ActivityRow = {
    id: `${kind}:${fact.events[0]}`,
    kind,
    category: fact.category,
    events: fact.events,
    members: [],
    primary: fact.events[0]!,
    title: '',
    detail: '',
    clampLines: null,
    state: failed ? 'failed' : runningCall ? 'running' : 'ok',
    failed: failed ? 1 : 0,
    startMs: fact.start,
    endMs: fact.end,
  };
  if (level.level === 3) row.sources = fact.events.map(i => str(events[i]!.type));
  const type = str(first.type);
  if (fact.subagent) {
    describeSubagent(row, fact, events, level, failed, live);
    return row;
  }
  if (
    fact.category !== 'technical' &&
    (isToolEvent(type) || (TOOL_CATEGORIES.has(fact.category) && fact.callId))
  ) {
    const call = describeCall(fact, events, failed, runningCall);
    row.title = call.title;
    row.detail = call.detail;
    row.tool = call.tool;
    if (fact.command) row.command = fact.command;
    if (call.path) row.path = call.path;
    if (call.output) row.text = call.output;
    row.clampLines = level.outputLines;
    return row;
  }
  switch (fact.category) {
    case 'user':
      row.text = str(first['content']);
      row.title = firstLine(row.text);
      break;
    case 'message':
    case 'thought':
      row.text = str(first['thought']) || str(first['text']) || str(first['content']);
      row.title =
        fact.category === 'thought'
          ? format(t({ ctx: "an activity row: the agent's reasoning" })`Thinking`)
          : firstLine(row.text);
      row.detail = fact.category === 'thought' ? firstLine(row.text) : '';
      row.clampLines = fact.category === 'thought' ? level.thoughtLines : null;
      if (models[row.primary]) row.model = models[row.primary]!;
      break;
    case 'question':
      row.text = str(first['prompt']);
      row.title =
        firstLine(row.text) || format(t({ ctx: 'an activity row: the agent asks' })`Question`);
      break;
    case 'read':
      row.path = pathOf(first);
      row.title = `Read(${row.path})`;
      break;
    case 'edit': {
      row.path = fact.path ?? pathOf(first);
      row.title = `Edit(${row.path})`;
      const counts = editCounts(fact, events);
      row.detail = counts ? `+${counts.added} −${counts.removed}` : '';
      break;
    }
    case 'subagent':
      row.title = `Agent(${str(first['subAgentId']) || str(first['description']) || type})`;
      break;
    case 'anti_halting': {
      describeAntiHalting(row, first);
      break;
    }
    case 'technical':
      row.title = technicalTitle(first, fact, events);
      row.clampLines = level.outputLines;
      break;
    default:
      // An event that carries its own sentence (a conversation's system note) says it.
      row.text = str(first['message']);
      row.title = firstLine(row.text) || type;
  }
  return row;
}

/**
 * Format an anti-halting event (`anti_halting`, `command_handed_to_person`,
 * `command_returned`) into a natural work-strip row in the session feed.
 */
function describeAntiHalting(row: ActivityRow, event: AnyEvent): void {
  const type = str(event.type);
  if (type === 'anti_halting_resume_confirmed') {
    const command = str(event['command']);
    const stallType = str(event['stallType'] ?? event['stall_type'] ?? event['classification']);
    row.title = command ? `Anti-Halt(${command})` : 'Anti-Halt(Resumed)';
    row.detail = stallType
      ? format(t`Agent resumed after ${stallType} recovery`)
      : format(t`Agent resumed cleanly`);
    if (command) row.command = command;
    row.state = 'ok';
    return;
  }
  if (type === 'command_handed_to_person') {
    const cmd = (event['command'] ?? {}) as Record<string, unknown>;
    const commandLine = str(cmd['commandLine']);
    const reason = str(cmd['reason']);
    const lastOutput = Array.isArray(cmd['lastOutput'])
      ? (cmd['lastOutput'] as unknown[]).map(String)
      : [];
    row.title = commandLine ? `Anti-Halt(${commandLine})` : 'Anti-Halt(Interactive PTY)';
    row.detail = reason || format(t`Handed to operator for interactive input`);
    if (commandLine) row.command = commandLine;
    if (lastOutput.length > 0) row.text = lastOutput.join('\n');
    row.state = 'running';
    return;
  }
  if (type === 'command_returned') {
    const commandId = str(event['commandId']);
    const outcome = str(event['outcome']);
    const exitStatus = event['exitStatus'];
    const lastOutput = Array.isArray(event['lastOutput'])
      ? (event['lastOutput'] as unknown[]).map(String)
      : [];
    row.title = commandId ? `Anti-Halt(${commandId})` : 'Anti-Halt(Returned)';
    if (outcome === 'killed') {
      row.detail = format(t`Terminated by operator`);
      row.state = 'failed';
      row.failed = 1;
    } else if (outcome === 'exited') {
      if (typeof exitStatus === 'number') {
        const code = String(exitStatus);
        row.detail = format(t`Exited with status ${code}`);
      } else {
        row.detail = format(t`Interactive command exited`);
      }
      row.state = typeof exitStatus === 'number' && exitStatus !== 0 ? 'failed' : 'ok';
      if (row.state === 'failed') row.failed = 1;
    } else {
      row.detail = format(t`Handed back to agent`);
      row.state = 'ok';
    }
    if (lastOutput.length > 0) row.text = lastOutput.join('\n');
    return;
  }
  // Structured `anti_halting` timeline event.
  const kind = str(event['kind']);
  const command = str(event['command']);
  const summary = str(event['summary']);
  const feedback = str(event['feedback']);
  const classification = str(event['classification']);
  const ptyAttachable = event['ptyAttachable'] === true;
  row.title = command
    ? `Anti-Halt(${command})`
    : classification
      ? `Anti-Halt(${classification})`
      : `Anti-Halt(${kind || 'monitor'})`;
  row.detail = summary || classification || kind;
  if (command) row.command = command;
  if (feedback) row.text = feedback;
  if (kind === 'process_terminated') {
    row.state = 'failed';
    row.failed = 1;
  } else if (
    ptyAttachable ||
    kind === 'interactive_backgrounded' ||
    kind === 'diagnostic_started' ||
    kind === 'stall_reminded'
  ) {
    row.state = 'running';
  } else {
    row.state = 'ok';
  }
}

/** `12k`, `666`. */
function formatTokens(n: number): string {
  if (n >= 1000) return `${Math.round(n / 100) / 10}k`.replace('.0k', 'k');
  return String(n);
}

/**
 * A sub-agent's row: `Agent(<what it was asked>)`, then `Done (4 tool uses ·
 * 2k tokens · 2s)` (AFP-AREQ5, the adopted pattern) and its report.
 */
function describeSubagent(
  row: ActivityRow,
  fact: Fact,
  events: readonly AnyEvent[],
  level: LevelRule,
  failed: boolean,
  live: boolean,
): void {
  const sub = fact.subagent!;
  row.tool = fact.tool ?? '';
  row.title = `Agent(${sub.name || row.tool || format(t({ ctx: 'an unnamed sub-agent' })`sub-agent`)})`;
  if (sub.promptText) row.prompt = sub.promptText;
  if (sub.result !== undefined) row.text = sub.result;
  row.clampLines = level.outputLines;
  if (failed) {
    const error = firstLine(outputOf(fact, events));
    const status = sub.status;
    row.detail =
      status && !error
        ? format(
            t({
              comment: "status: the sub-agent's reported status, as the agent reports it (killed)",
            })`Failed (${status})`,
          )
        : errorDetail(error);
    return;
  }
  if (sub.doneAt === undefined) {
    // No report yet: still at work in a live session; else it never reported.
    row.detail = live
      ? runningText()
      : format(t({ ctx: 'a sub-agent that never reported' })`Launched`);
    if (live) row.state = 'running';
    return;
  }
  // The table's `parts` and `done` (`{n} tool use{s}`, `{k} tokens`,
  // `{duration}`, `Done ({parts})`), as messages.
  const parts: string[] = [];
  if (sub.toolUses !== undefined) {
    const count = sub.toolUses;
    parts.push(format(tn('{$count} tool use', '{$count} tool uses', { count })));
  }
  if (sub.tokens !== undefined) {
    const tokens = formatTokens(sub.tokens);
    parts.push(format(t({ comment: 'tokens: a rounded token count (2k, 666)' })`${tokens} tokens`));
  }
  parts.push(formatWorkDuration(sub.durationMs ?? sub.doneAt - fact.start));
  const summary = parts.join(' · ');
  row.detail = format(
    t({
      comment: 'summary: what the sub-agent used, joined by " · " (4 tool uses · 2k tokens · 2s)',
    })`Done (${summary})`,
  );
}

function technicalTitle(event: AnyEvent, fact?: Fact, events?: readonly AnyEvent[]): string {
  const type = str(event.type);
  // A refused call: `send_message · unsupported call: send_message`.
  if (fact?.callId && events && isToolEvent(type)) {
    const output = firstLine(outputOf(fact, events));
    const tool = fact.tool || toolName(event) || type;
    return output ? `${tool} · ${output}` : tool;
  }
  const label =
    str(event['kind']) ||
    str(event['name']) ||
    str(event['model']) ||
    firstLine(str(event['message'])) ||
    firstLine(str(event['content'])) ||
    str(event['status']);
  return label ? `${type} · ${label}` : type;
}

/** `3 hidden`: a run of technical events folded into one row. */
function hiddenCountTitle(count: number): string {
  return format(
    tn(
      '{$count} hidden',
      '{$count} hidden',
      { count },
      { comment: 'count: technical events not shown' },
    ),
  );
}

function hiddenRow(members: ActivityRow[], marker: boolean): ActivityRow {
  const events = members.flatMap(member => member.events);
  return {
    id: `hidden:${members[0]!.primary}`,
    kind: 'hidden',
    category: 'technical',
    events: [],
    members,
    primary: members[0]!.primary,
    title: hiddenCountTitle(events.length),
    detail: '',
    clampLines: null,
    state: 'ok',
    failed: 0,
    startMs: members[0]!.startMs,
    endMs: members[members.length - 1]!.endMs,
    marker,
  };
}

/** The tool rows among a list of rows (a group's or a summary's members, recursively). */
function toolRowsOf(rows: readonly ActivityRow[]): ActivityRow[] {
  return rows.flatMap(row =>
    row.kind === 'group' || row.kind === 'summary'
      ? toolRowsOf(row.members)
      : row.kind === 'event' && (TOOL_CATEGORIES.has(row.category) || row.category === 'subagent')
        ? [row]
        : [],
  );
}

function aggregate(
  kind: 'group' | 'summary',
  members: ActivityRow[],
  title: string,
  detail: string,
): ActivityRow {
  const tools = toolRowsOf(members);
  const last = tools[tools.length - 1];
  const failed = tools.reduce((n, row) => n + row.failed, 0);
  const first = members[0]!;
  return {
    id: `${kind}:${first.primary}`,
    kind,
    category: kind === 'group' ? (tools[0]?.category ?? 'tool') : 'other',
    events: [],
    members,
    primary: first.primary,
    title,
    detail,
    clampLines: null,
    state: last?.state === 'running' ? 'running' : failed > 0 ? 'failed' : 'ok',
    failed,
    startMs: Math.min(...members.map(row => row.startMs)),
    endMs: Math.max(...members.map(row => row.endMs)),
  };
}

function subjects(names: string[], shown = 2): string {
  const unique = [...new Set(names.filter(Boolean))];
  const head = unique.slice(0, shown).join(', ');
  return unique.length > shown ? `${head}, +${unique.length - shown}` : head;
}

/** A tool's name in a run's list: a shell call by what its command does (`Read`, `Bash`). */
function displayToolName(row: ActivityRow): string {
  const tool = row.tool ?? '';
  if (toolCategory.get(tool.toLowerCase()) === 'shell' || !tool) {
    return CATEGORY_NAMES[row.category] ?? (tool || row.category);
  }
  return tool;
}

function groupRow(members: ActivityRow[]): ActivityRow {
  const tools = toolRowsOf(members);
  const categories = new Set(tools.map(row => row.category));
  const category = categories.size === 1 ? [...categories][0]! : 'mixed';
  const title = runTitle(category, tools.length);
  let detail: string;
  switch (category) {
    case 'read':
      detail = subjects(tools.map(row => baseName(row.path ?? '')));
      break;
    case 'search':
      detail = subjects(tools.map(row => row.command ?? row.title));
      break;
    case 'edit': {
      let added = 0;
      let removed = 0;
      for (const row of tools) {
        const m = /^\+(\d+) −(\d+)$/.exec(row.detail);
        if (m) {
          added += Number(m[1]);
          removed += Number(m[2]);
        }
      }
      const names = subjects(tools.map(row => baseName(row.path ?? '')));
      detail = added || removed ? `+${added} −${removed} · ${names}` : names;
      break;
    }
    case 'command': {
      const firstCommand = tools[0]!.command ?? tools[0]!.title;
      detail = tools.length > 1 ? `${firstCommand}, +${tools.length - 1}` : firstCommand;
      break;
    }
    default: {
      // `Read ×2, Grep, Edit, Bash`: the tools in order, repeats counted.
      const parts: Array<{ name: string; n: number }> = [];
      for (const row of tools) {
        const name = displayToolName(row);
        const lastPart = parts[parts.length - 1];
        if (lastPart?.name === name) lastPart.n++;
        else parts.push({ name, n: 1 });
      }
      detail = parts.map(({ name, n }) => (n > 1 ? `${name} ×${n}` : name)).join(', ');
    }
  }
  const group = aggregate('group', members, title, detail);
  if (categories.size === 1) group.category = [...categories][0]!;
  return group;
}

function summaryRow(members: ActivityRow[]): ActivityRow {
  const counts = new Map<string, number>();
  const count = (row: ActivityRow) => {
    if (row.kind === 'group' || row.kind === 'summary') row.members.forEach(count);
    else if (row.kind === 'event') counts.set(row.category, (counts.get(row.category) ?? 0) + 1);
  };
  members.forEach(count);
  const parts = Object.entries(table.runs.summary.parts)
    .filter(([category]) => (counts.get(category) ?? 0) > 0)
    .map(([category, template]) => summaryPart(category, template, counts.get(category)!));
  const tools = toolRowsOf(members);
  const failed = tools.reduce((n, row) => n + row.failed, 0);
  if (failed) {
    const count = failed;
    parts.push(
      format(
        tn(
          '{$count} failed',
          '{$count} failed',
          { count },
          { comment: 'count: tool calls that failed' },
        ),
      ),
    );
  }
  const start = Math.min(...members.map(row => row.startMs));
  const end = Math.max(...members.map(row => row.endMs));
  // The table's `runs.summary.title`, `Worked {duration}`.
  const duration = formatWorkDuration(end - start);
  const title = format(
    t({ comment: 'duration: how long the turn worked (12s, 2m 5s, 1h 4m)' })`Worked ${duration}`,
  );
  return aggregate('summary', members, title, parts.join(' · '));
}

/** Rows of one fact each, with runs of technical facts as hidden rows (levels 1–2) or shown (3). */
function factRows(
  facts: readonly Fact[],
  events: readonly AnyEvent[],
  level: LevelRule,
  live: boolean,
): ActivityRow[] {
  const models = modelsAt(events);
  // A call is running when it has no result yet: its events include no tool_result
  // and no completed tool_execution. Only the session's last calls can be (live).
  const running = (fact: Fact) =>
    live &&
    fact.events.some(i => events[i]!.type === 'tool_use') &&
    !fact.events.some(i => {
      const event = events[i]!;
      return (
        event.type === 'tool_result' ||
        (event.type === 'tool_execution' && str(event['status']) !== 'started')
      );
    });
  const rows: ActivityRow[] = [];
  let hidden: ActivityRow[] = [];
  const flush = () => {
    if (hidden.length === 0) return;
    const atStart = rows.length === 0;
    rows.push(hiddenRow(hidden, atStart || level.level >= table.markersFrom));
    hidden = [];
  };
  for (const fact of facts) {
    if (fact.category === 'technical') {
      const row = factRow(fact, events, level, false, 'technical');
      if (level.level >= 3) rows.push(row);
      else hidden.push(row);
      continue;
    }
    flush();
    rows.push(factRow(fact, events, level, running(fact), 'event', models, live));
  }
  flush();
  return rows;
}

/** Level 1: runs of tool rows coalesced (AFP-AREQ3). */
function coalesce(rows: readonly ActivityRow[]): ActivityRow[] {
  const out: ActivityRow[] = [];
  let run: ActivityRow[] = [];
  let pending: ActivityRow[] = [];
  const close = () => {
    const tools = run.filter(row => row.kind === 'event');
    if (tools.length >= 2) out.push(groupRow(run));
    else out.push(...run);
    out.push(...pending);
    run = [];
    pending = [];
  };
  for (const row of rows) {
    const isTool = row.kind === 'event' && TOOL_CATEGORIES.has(row.category);
    if (isTool && row.state !== 'failed') {
      const lastEnd = run.length ? run[run.length - 1]!.endMs : 0;
      if (run.length && row.startMs - lastEnd <= table.runs.gapMs) {
        run.push(...pending, row);
        pending = [];
        continue;
      }
      close();
      run = [row];
      continue;
    }
    const folds = row.kind === 'hidden' || (row.kind === 'event' && row.category === 'thought');
    if (run.length && folds && !breakOn.has(row.category)) {
      pending.push(row);
      continue;
    }
    close();
    out.push(row);
  }
  close();
  return out;
}

/**
 * Level 0: messages only. Each turn (from the user's message to the next) is
 * its tool work folded into one summary row, then the agent's last message of
 * the turn; the agent's messages along the way are in the summary.
 */
function summarize(rows: readonly ActivityRow[]): ActivityRow[] {
  const out: ActivityRow[] = [];
  let work: ActivityRow[] = [];
  const isTurnStart = (row: ActivityRow) =>
    row.kind === 'event' && (row.category === 'user' || row.category === 'question');
  const close = () => {
    // The marker of the session's initial metadata stays on its own.
    while (out.length === 0 && work[0]?.kind === 'hidden') out.push(work.shift()!);
    let lastMessage = -1;
    for (let i = work.length - 1; i >= 0; i--) {
      const row = work[i]!;
      if (row.kind === 'event' && row.category === 'message') {
        lastMessage = i;
        break;
      }
    }
    const final = lastMessage >= 0 ? work.splice(lastMessage) : [];
    if (work.some(row => row.kind !== 'hidden')) out.push(summaryRow(work));
    else out.push(...work);
    out.push(...final);
    work = [];
  };
  for (const row of rows) {
    if (isTurnStart(row)) {
      close();
      out.push(row);
    } else work.push(row);
  }
  close();
  return out;
}

/**
 * The rows of an activity feed: the session's events at a verbosity
 * (AFP-AREQ1..4). Pure: the same events and level give the same rows. Every
 * event is in exactly one row's `events`, at any depth of `members`.
 */
export function presentActivity(
  events: readonly unknown[],
  verbosity: Verbosity = DEFAULT_VERBOSITY,
  options: PresentOptions = {},
): ActivityRow[] {
  const list = events as readonly AnyEvent[];
  const level = table.levels[verbosity] ?? table.levels[DEFAULT_VERBOSITY]!;
  const facts = buildFacts(list);
  const live = options.live ?? true;
  // A summary (level 0) expands into the level-1 rows of its stretch.
  if (level.level === 0) return summarize(coalesce(factRows(facts, list, table.levels[1]!, live)));
  const rows = factRows(facts, list, level, live);
  return level.level === 1 ? coalesce(rows) : rows;
}

/** Every event index a row covers, its members' included (AFP-AREQ1). */
export function rowEvents(row: ActivityRow): number[] {
  return [...row.events, ...row.members.flatMap(rowEvents)];
}

/**
 * The hidden events between the row at `index` and the next shown row: what a
 * row's "Show hidden events here (N)" reveals (AFP-AREQ2).
 */
export function hiddenAfter(rows: readonly ActivityRow[], index: number): ActivityRow | undefined {
  const next = rows[index + 1];
  return next?.kind === 'hidden' ? next : undefined;
}

/** The rows a list shows once the given rows are expanded: each with its depth. */
export function flattenRows(
  rows: readonly ActivityRow[],
  expanded: ReadonlySet<string>,
  depth = 0,
): Array<{ row: ActivityRow; depth: number }> {
  const out: Array<{ row: ActivityRow; depth: number }> = [];
  for (const row of rows) {
    out.push({ row, depth });
    if (row.members.length && expanded.has(row.id)) {
      out.push(...flattenRows(row.members, expanded, depth + 1));
    }
  }
  return out;
}

/** The ids of every expandable row, at any depth: expanding them all shows every event. */
export function expandableRowIds(rows: readonly ActivityRow[]): Set<string> {
  const ids = new Set<string>();
  const walk = (list: readonly ActivityRow[]) => {
    for (const row of list) {
      if (row.members.length) {
        ids.add(row.id);
        walk(row.members);
      }
    }
  };
  walk(rows);
  return ids;
}

/** The index of the last flat row starting at or before `ms` (the time→row index). */
export function rowIndexAtTime(
  flat: ReadonlyArray<{ row: ActivityRow }>,
  ms: number,
): number | undefined {
  let lo = 0;
  let hi = flat.length - 1;
  let found: number | undefined;
  // Row start times are non-decreasing in feed order, save clock skew; binary search
  // finds the last row at or before the moment.
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (flat[mid]!.row.startMs <= ms) {
      found = mid;
      lo = mid + 1;
    } else hi = mid - 1;
  }
  return found ?? (flat.length ? 0 : undefined);
}

/**
 * The index of the first flat row starting at or after `ms`: where a seek to
 * the moment lands (TDP-AREQ7), the last row when every row is earlier.
 */
export function rowIndexAtOrAfter(
  flat: ReadonlyArray<{ row: ActivityRow }>,
  ms: number,
): number | undefined {
  if (flat.length === 0) return undefined;
  let lo = 0;
  let hi = flat.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (flat[mid]!.row.startMs < ms) lo = mid + 1;
    else hi = mid;
  }
  return Math.min(lo, flat.length - 1);
}
