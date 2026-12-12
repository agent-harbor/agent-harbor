/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM view's detail (specs/LLM-Traffic-Visualizer.md LTV-AREQ4):
 * what a turn added to the prompt (`turnDelta`), a structural diff of two
 * requests (`messageDiff`, with a line diff inside a changed block), and a
 * streamed response's events (`sseEvents`, with runs of deltas collapsed).
 * Pure.
 */

import type {
  LlmTrafficBlock,
  LlmTrafficConversation,
  LlmTrafficExchangeDetail,
  LlmTrafficMessage,
} from '@agent-harbor/rest-client';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';

// ---------------------------------------------------------------------------
// Turn: what was added since the previous request of the thread
// ---------------------------------------------------------------------------

/** One message of the request, with its index. */
export interface IndexedMessage {
  index: number;
  message: LlmTrafficMessage;
}

export interface TurnDelta {
  /** The previous exchange of the thread; undefined for its first request. */
  previousId: string | undefined;
  /** The messages the request added (the whole history for a thread's first request). */
  added: IndexedMessage[];
  /** How many earlier messages the request carries before the added ones. */
  carried: number;
  /** The prompt was rewritten rather than grown. */
  rewritten: boolean;
  /** What changed in the prefix: `system`, `tools`, `messages`. */
  changed: string[];
  /** How many of the previous request's messages are gone. */
  removed: number;
}

const blockKey = (block: LlmTrafficBlock) =>
  JSON.stringify([
    block.kind,
    block.text ?? '',
    block.toolId ?? '',
    block.toolName ?? '',
    block.input ?? '',
    block.isError ?? false,
    block.raw ?? '',
  ]);
const messageKey = (message: LlmTrafficMessage) =>
  `${message.role}\u0000${message.blocks.map(blockKey).join('\u0001')}`;
const systemKey = (conversation: LlmTrafficConversation) =>
  conversation.system.map(blockKey).join('\u0001');
const toolsKey = (conversation: LlmTrafficConversation) =>
  JSON.stringify(conversation.tools.map(tool => [tool.name, tool.description ?? '']));

/**
 * What the request added to the prompt since the previous request of its
 * thread. The server's `promptDelta` is used when the summary carries one;
 * otherwise it is computed here by prefix match against `previous` (the
 * previous exchange's detail). A grown history's first new message is the
 * echo of the previous response, which the previous exchange already shows,
 * so the added messages start after it.
 */
export function turnDelta(
  previous: LlmTrafficExchangeDetail | undefined,
  detail: LlmTrafficExchangeDetail,
): TurnDelta {
  const messages = detail.conversation?.messages ?? [];
  const indexed = (from: number) =>
    messages.slice(from).map((message, offset) => ({ index: from + offset, message }));
  const server = detail.summary.promptDelta;
  if (server) {
    return {
      previousId: server.previousId,
      added: indexed(server.addedFromMessage),
      carried: Math.min(server.addedFromMessage, messages.length),
      rewritten: server.changedPrefix,
      changed: server.changed ?? [],
      removed: server.removedMessages ?? 0,
    };
  }
  const before = previous?.conversation;
  if (!previous || !before || !detail.conversation) {
    return {
      previousId: previous?.summary.id,
      added: indexed(0),
      carried: 0,
      rewritten: false,
      changed: [],
      removed: 0,
    };
  }
  const old = before.messages.map(messageKey);
  let common = 0;
  while (
    common < old.length &&
    common < messages.length &&
    old[common] === messageKey(messages[common]!)
  )
    common++;
  const changed: string[] = [];
  if (systemKey(before) !== systemKey(detail.conversation)) changed.push('system');
  if (toolsKey(before) !== toolsKey(detail.conversation)) changed.push('tools');
  const grown = common === old.length;
  if (!grown) changed.push('messages');
  let from = common;
  if (grown && messages[from]?.role === 'assistant' && messages.length > from + 1) from++;
  return {
    previousId: previous.summary.id,
    added: indexed(from),
    carried: from,
    rewritten: changed.length > 0,
    changed,
    removed: old.length - common,
  };
}

/** The rewritten banner's words: `system prompt changed, 14 messages removed`. */
export function rewriteReason(delta: TurnDelta): string {
  const parts: string[] = [];
  if (delta.changed.includes('system')) parts.push(format(t`system prompt changed`));
  if (delta.changed.includes('tools')) parts.push(format(t`tools changed`));
  // A message that changed and one that was dropped both end the shared prefix.
  if (delta.removed > 0) {
    const count = delta.removed;
    parts.push(
      format(
        tn(
          '{$count} earlier message changed or removed',
          '{$count} earlier messages changed or removed',
          {
            count,
          },
        ),
      ),
    );
  } else if (delta.changed.includes('messages')) parts.push(format(t`an earlier message changed`));
  return parts.join(', ');
}

/** Where each tool call of `detail`'s response is answered, and where each result's call is. */
export interface ToolLinks {
  /** A call id of this response → the exchange carrying its result. */
  resultIn: Map<string, string>;
  /** A result's call id → the exchange that made the call. */
  callIn: Map<string, string>;
}

/** Tool links from the related exchanges' ids (the next and previous of the thread). */
export function toolLinks(
  detail: LlmTrafficExchangeDetail,
  nextId: string | undefined,
  previousId: string | undefined,
): ToolLinks {
  const resultIn = new Map<string, string>();
  const callIn = new Map<string, string>();
  for (const block of detail.responseContent?.blocks ?? [])
    if (block.kind === 'tool_use' && block.toolId && nextId) resultIn.set(block.toolId, nextId);
  for (const message of detail.conversation?.messages ?? [])
    for (const block of message.blocks)
      if (block.kind === 'tool_result' && block.toolId && previousId)
        callIn.set(block.toolId, previousId);
  return { resultIn, callIn };
}

// ---------------------------------------------------------------------------
// Diff: two requests, message by message
// ---------------------------------------------------------------------------

export type DiffEntry =
  | { kind: 'same'; a: number; b: number; message: LlmTrafficMessage }
  | { kind: 'added'; b: number; message: LlmTrafficMessage }
  | { kind: 'removed'; a: number; message: LlmTrafficMessage }
  | { kind: 'changed'; a: number; b: number; before: LlmTrafficMessage; after: LlmTrafficMessage };

export interface MessageDiff {
  entries: DiffEntry[];
  systemChanged: boolean;
  toolsChanged: boolean;
  added: number;
  removed: number;
  changed: number;
}

/**
 * A structural diff of two requests' messages: an LCS over whole messages,
 * then a removed message followed by an added one of the same role is one
 * changed message (its text is diffed by `lineDiff`).
 */
export function messageDiff(
  a: LlmTrafficConversation | undefined,
  b: LlmTrafficConversation | undefined,
): MessageDiff {
  const left = a?.messages ?? [];
  const right = b?.messages ?? [];
  const ka = left.map(messageKey);
  const kb = right.map(messageKey);
  // Common prefix and suffix first: agent histories mostly grow at the end.
  let head = 0;
  while (head < ka.length && head < kb.length && ka[head] === kb[head]) head++;
  let tail = 0;
  while (
    tail < ka.length - head &&
    tail < kb.length - head &&
    ka[ka.length - 1 - tail] === kb[kb.length - 1 - tail]
  )
    tail++;
  const midA = ka.slice(head, ka.length - tail);
  const midB = kb.slice(head, kb.length - tail);
  const raw: DiffEntry[] = [];
  for (let i = 0; i < head; i++) raw.push({ kind: 'same', a: i, b: i, message: right[i]! });
  for (const step of lcsSteps(midA, midB)) {
    const ai = head + step.a;
    const bi = head + step.b;
    if (step.op === 'same') raw.push({ kind: 'same', a: ai, b: bi, message: right[bi]! });
    else if (step.op === 'del') raw.push({ kind: 'removed', a: ai, message: left[ai]! });
    else raw.push({ kind: 'added', b: bi, message: right[bi]! });
  }
  for (let i = tail; i > 0; i--)
    raw.push({ kind: 'same', a: ka.length - i, b: kb.length - i, message: right[kb.length - i]! });
  // Pair a removal with the next addition of the same role: one changed message.
  const entries: DiffEntry[] = [];
  for (let i = 0; i < raw.length; i++) {
    const entry = raw[i]!;
    const next = raw[i + 1];
    if (
      entry.kind === 'removed' &&
      next?.kind === 'added' &&
      next.message.role === entry.message.role
    ) {
      entries.push({
        kind: 'changed',
        a: entry.a,
        b: next.b,
        before: entry.message,
        after: next.message,
      });
      i++;
    } else entries.push(entry);
  }
  return {
    entries,
    systemChanged: !!a && !!b && systemKey(a) !== systemKey(b),
    toolsChanged: !!a && !!b && toolsKey(a) !== toolsKey(b),
    added: entries.filter(e => e.kind === 'added').length,
    removed: entries.filter(e => e.kind === 'removed').length,
    changed: entries.filter(e => e.kind === 'changed').length,
  };
}

type Step = { op: 'same' | 'del' | 'add'; a: number; b: number };

/** The edit steps between two key lists (LCS; capped, beyond which it is all-removed, all-added). */
function lcsSteps(a: readonly string[], b: readonly string[]): Step[] {
  const n = a.length;
  const m = b.length;
  if (n * m > 4_000_000) {
    return [
      ...a.map((_, i) => ({ op: 'del' as const, a: i, b: 0 })),
      ...b.map((_, j) => ({ op: 'add' as const, a: 0, b: j })),
    ];
  }
  const table: number[][] = Array.from({ length: n + 1 }, () => new Array<number>(m + 1).fill(0));
  for (let i = n - 1; i >= 0; i--)
    for (let j = m - 1; j >= 0; j--)
      table[i]![j] =
        a[i] === b[j] ? table[i + 1]![j + 1]! + 1 : Math.max(table[i + 1]![j]!, table[i]![j + 1]!);
  const steps: Step[] = [];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (a[i] === b[j]) {
      steps.push({ op: 'same', a: i++, b: j++ });
    } else if (table[i + 1]![j]! >= table[i]![j + 1]!) {
      steps.push({ op: 'del', a: i++, b: j });
    } else {
      steps.push({ op: 'add', a: i, b: j++ });
    }
  }
  while (i < n) steps.push({ op: 'del', a: i++, b: j });
  while (j < m) steps.push({ op: 'add', a: i, b: j++ });
  return steps;
}

export interface DiffLine {
  op: 'same' | 'del' | 'add';
  text: string;
}

/** A line diff of two texts (inside a changed block). */
export function lineDiff(before: string, after: string): DiffLine[] {
  const a = before.split('\n');
  const b = after.split('\n');
  return lcsSteps(a, b).map(step =>
    step.op === 'add' ? { op: 'add', text: b[step.b]! } : { op: step.op, text: a[step.a]! },
  );
}

/** A block's text, for a diff. */
export function blockText(block: LlmTrafficBlock): string {
  switch (block.kind) {
    case 'tool_use':
      return `${block.toolName ?? 'tool'}(${block.input ?? ''})`;
    case 'other':
      return block.raw ?? '';
    default:
      return block.text ?? '';
  }
}

export const messageText = (message: LlmTrafficMessage) =>
  message.blocks.map(blockText).join('\n\n');

/** The diff's summary line: `+3 messages, 1 changed, system unchanged, tools unchanged`. */
export function diffSummary(diff: MessageDiff): string {
  const parts: string[] = [];
  if (diff.added) {
    const count = diff.added;
    parts.push(
      format(
        tn('+{$count} message', '+{$count} messages', { count }, { comment: 'Messages added' }),
      ),
    );
  }
  if (diff.removed) {
    const count = diff.removed;
    parts.push(
      format(
        tn('−{$count} message', '−{$count} messages', { count }, { comment: 'Messages removed' }),
      ),
    );
  }
  if (diff.changed) {
    const count = diff.changed;
    parts.push(
      format(
        tn('{$count} changed', '{$count} changed', { count }, { comment: 'Messages changed' }),
      ),
    );
  }
  if (parts.length === 0) parts.push(format(t`messages unchanged`));
  parts.push(diff.systemChanged ? format(t`system changed`) : format(t`system unchanged`));
  parts.push(diff.toolsChanged ? format(t`tools changed`) : format(t`tools unchanged`));
  return parts.join(', ');
}

// ---------------------------------------------------------------------------
// Events: a streamed response's SSE
// ---------------------------------------------------------------------------

export interface SseEvent {
  /** 1-based position in the stream. */
  n: number;
  /** The `event:` name, else the data's `type`, else `message`. */
  type: string;
  /** The content block index, when the data names one. */
  index: number | undefined;
  /** The data, as sent. */
  data: string;
  /** The character offset of the event in the body. */
  offset: number;
  /** How many events this row stands for (a collapsed run of deltas). */
  count: number;
  /** The concatenated text of a collapsed run of deltas. */
  text?: string;
}

function deltaText(json: unknown): string | undefined {
  if (!json || typeof json !== 'object') return undefined;
  const value = json as Record<string, unknown>;
  const delta = value['delta'];
  if (typeof delta === 'string') return delta;
  if (delta && typeof delta === 'object') {
    const d = delta as Record<string, unknown>;
    for (const field of ['text', 'thinking', 'partial_json'])
      if (typeof d[field] === 'string') return d[field] as string;
  }
  const choices = value['choices'];
  if (Array.isArray(choices)) {
    const content = (choices[0] as { delta?: { content?: unknown } } | undefined)?.delta?.content;
    if (typeof content === 'string') return content;
  }
  return undefined;
}

/** The events of an SSE body (`event:`/`data:` blocks), in order; empty when it is not one. */
export function sseEvents(body: string): SseEvent[] {
  const events: SseEvent[] = [];
  const re = /\r?\n\r?\n/g;
  let start = 0;
  const blocks: { text: string; offset: number }[] = [];
  for (let match = re.exec(body); match; match = re.exec(body)) {
    blocks.push({ text: body.slice(start, match.index), offset: start });
    start = match.index + match[0].length;
  }
  if (start < body.length) blocks.push({ text: body.slice(start), offset: start });
  for (const block of blocks) {
    let name: string | undefined;
    const data: string[] = [];
    for (const line of block.text.split(/\r?\n/)) {
      if (line.startsWith('event:')) name = line.slice(6).trim();
      else if (line.startsWith('data:')) data.push(line.slice(5).replace(/^ /, ''));
    }
    if (name === undefined && data.length === 0) continue;
    const text = data.join('\n');
    let json: unknown;
    try {
      json = JSON.parse(text);
    } catch {
      json = undefined;
    }
    const obj = json && typeof json === 'object' ? (json as Record<string, unknown>) : undefined;
    const type = name ?? (typeof obj?.['type'] === 'string' ? (obj['type'] as string) : 'message');
    const index =
      typeof obj?.['index'] === 'number'
        ? (obj['index'] as number)
        : typeof obj?.['output_index'] === 'number'
          ? (obj['output_index'] as number)
          : undefined;
    const event: SseEvent = {
      n: events.length + 1,
      type,
      index,
      data: text,
      offset: block.offset,
      count: 1,
    };
    const delta = deltaText(json);
    if (delta !== undefined) event.text = delta;
    events.push(event);
  }
  return events;
}

/**
 * The events table's rows: runs of the same delta event on the same block
 * collapse into one row with their text joined; `ping` is left out unless
 * asked for.
 */
export function collapseSseEvents(events: readonly SseEvent[], showPing = false): SseEvent[] {
  const out: SseEvent[] = [];
  for (const event of events) {
    if (!showPing && event.type === 'ping') continue;
    const last = out[out.length - 1];
    const isDelta = event.text !== undefined && /delta/.test(event.type + event.data.slice(0, 80));
    if (
      last &&
      isDelta &&
      last.text !== undefined &&
      last.type === event.type &&
      last.index === event.index
    ) {
      out[out.length - 1] = { ...last, count: last.count + 1, text: last.text + event.text };
      continue;
    }
    out.push({ ...event });
  }
  return out;
}

/** Whether a response body is an SSE stream. */
export function isSse(body: string): boolean {
  return /^(?:event|data):/m.test(body.slice(0, 2000));
}
