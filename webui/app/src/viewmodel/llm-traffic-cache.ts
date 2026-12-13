/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The provider's prompt cache, made visible (specs/LLM-Traffic-Visualizer.md
 * LTV-AREQ10): how an exchange's prompt splits into what the provider read
 * from its cache, what it wrote to it and what it billed uncached, at what
 * cost; what caching saved; and where in the conversation the cached prefix
 * stops (Anthropic `cache_control` breakpoints, else the leading
 * `cached_tokens` worth of the prompt).
 */

import type {
  LlmTrafficConversation,
  LlmTrafficExchangeCost,
  LlmTrafficExchangeDetail,
  LlmTrafficExchangeSummary,
  LlmTrafficMessage,
} from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { formatDecimal } from '~/lib/voice/number-format';

import { compactNumber, formatCost, promptTokens } from './llm-traffic-table';

/** One part of the prompt: its tokens and, when priced, their cost. */
export interface CachePart {
  tokens: number;
  usd: number | undefined;
}

/** A prompt's split by cache category. */
export interface CacheSplit {
  total: number;
  read: CachePart;
  write: CachePart;
  uncached: CachePart;
}

/** The prompt of an exchange split into cache read, cache write and uncached. */
export function cacheSplit(summary: LlmTrafficExchangeSummary): CacheSplit | undefined {
  const prompt = promptTokens(summary.usage, summary.api);
  if (!prompt) return undefined;
  const cost: LlmTrafficExchangeCost | undefined = summary.costBreakdown;
  const uncached = Math.max(0, prompt.total - prompt.cached - prompt.written);
  return {
    total: prompt.total,
    read: { tokens: prompt.cached, usd: cost?.cacheRead.usd },
    write: { tokens: prompt.written, usd: cost?.cacheWrite.usd },
    uncached: { tokens: uncached, usd: cost?.uncachedInput.usd },
  };
}

const share = (part: number, total: number) =>
  total > 0 ? `${Math.round((part / total) * 100)}%` : '0%';
// The cost after a part's words: a separator and an amount, no words.
const costOf = (usd: number | undefined) => (usd === undefined ? '' : ` · ${formatCost(usd)}`);

/** The prompt bar's tooltip: the tokens of each part, their share and cost. */
export function cacheTooltip(split: CacheSplit): string {
  const total = compactNumber(split.total);
  const readTokens = compactNumber(split.read.tokens);
  const readShare = share(split.read.tokens, split.total);
  const writeTokens = compactNumber(split.write.tokens);
  const writeShare = share(split.write.tokens, split.total);
  const uncachedTokens = compactNumber(split.uncached.tokens);
  const uncachedShare = share(split.uncached.tokens, split.total);
  return [
    format(
      t({ comment: 'Prompt bar tooltip: the prompt size, e.g. 12.3k' })`Prompt ${total} tokens`,
    ),
    format(
      t({
        comment:
          'Prompt bar tooltip: tokens read from the cache (e.g. 12.3k) and their share (e.g. 45%)',
      })`Cache read ${readTokens} (${readShare})`,
    ) + costOf(split.read.usd),
    format(
      t({
        comment:
          'Prompt bar tooltip: tokens written to the cache (e.g. 12.3k) and their share (e.g. 45%)',
      })`Cache write ${writeTokens} (${writeShare})`,
    ) + costOf(split.write.usd),
    format(
      t({
        comment:
          'Prompt bar tooltip: tokens billed uncached (e.g. 12.3k) and their share (e.g. 45%)',
      })`Uncached ${uncachedTokens} (${uncachedShare})`,
    ) + costOf(split.uncached.usd),
  ].join('\n');
}

/** What the provider's prompt cache saved over the given exchanges. */
export interface CacheSavings {
  /** The priced exchanges' cost. */
  cost: number;
  /** Their cost had nothing been cached. */
  withoutCache: number;
  saved: number;
}

export function cacheSavings(summaries: readonly LlmTrafficExchangeSummary[]): CacheSavings {
  let cost = 0;
  let withoutCache = 0;
  for (const summary of summaries) {
    const split = summary.costBreakdown;
    if (!split || summary.costUsd === undefined) continue;
    cost += summary.costUsd;
    withoutCache += split.withoutCacheUsd;
  }
  return { cost, withoutCache, saved: withoutCache - cost };
}

/** One line of the detail's Cost section. */
export interface CostRow {
  key: 'cacheRead' | 'cacheWrite' | 'uncachedInput' | 'output';
  label: string;
  tokens: number;
  usdPerMtok: number;
  usd: number;
}

/** The detail's Cost section: tokens × rate per category. */
export function costRows(cost: LlmTrafficExchangeCost): CostRow[] {
  const rows: CostRow[] = [
    { key: 'cacheRead', label: format(t`cache read`), ...cost.cacheRead },
    { key: 'cacheWrite', label: format(t`cache write`), ...cost.cacheWrite },
    { key: 'uncachedInput', label: format(t`uncached input`), ...cost.uncachedInput },
    {
      key: 'output',
      label: format(t({ comment: 'Output tokens, in the cost breakdown' })`output`),
      ...cost.output,
    },
  ];
  return rows.filter(row => row.tokens > 0 || row.key === 'uncachedInput' || row.key === 'output');
}

/** `$3.00/M`, `$0.30/M`, `$0.125/M`. */
export function formatRate(usdPerMtok: number): string {
  // Two decimals unless the third is significant ($0.125/M).
  const rate = formatDecimal(usdPerMtok, usdPerMtok.toFixed(3).endsWith('0') ? 2 : 3);
  return format(t({ comment: 'US dollars per million tokens: $3.00/M' })`$${rate}/M`);
}

// ---------------------------------------------------------------------------
// Where the cached prefix stops (the Conversation tab)
// ---------------------------------------------------------------------------

/** Where the provider's cache stopped matching, in the request's messages. */
export interface CachedPrefix {
  /** How many leading messages were read from the cache (0: only the system prompt and tools). */
  messages: number;
  /** The cache-read tokens. */
  tokens: number;
  /** Tokens written to the cache by this request. */
  written: number;
  /** At an Anthropic `cache_control` breakpoint; otherwise estimated from the sizes. */
  atBreakpoint: boolean;
}

const blockChars = (block: { text?: string; input?: string; raw?: string }) =>
  (block.text ?? block.input ?? block.raw ?? '').length;
const messageChars = (message: LlmTrafficMessage) =>
  message.blocks.reduce((n, block) => n + blockChars(block), 0);

/**
 * The prompt's size before each message, in tokens: the characters scaled so
 * the whole conversation is the reported prompt. `[i]` is the prefix before
 * message `i`; the last entry is the whole prompt.
 */
function prefixTokens(conversation: LlmTrafficConversation, prompt: number): number[] {
  const head =
    conversation.system.reduce((n, block) => n + blockChars(block), 0) +
    conversation.tools.reduce(
      (n, tool) => n + tool.name.length + (tool.description?.length ?? 0),
      0,
    );
  const sizes = conversation.messages.map(messageChars);
  const total = head + sizes.reduce((a, b) => a + b, 0);
  const scale = total > 0 ? prompt / total : 0;
  const out = [head * scale];
  let at = head;
  for (const size of sizes) {
    at += size;
    out.push(at * scale);
  }
  return out;
}

/**
 * The messages that carry an Anthropic `cache_control` marker, by index, and
 * `-1` for a marker in the system prompt or the tools; `undefined` when the
 * body is not an Anthropic request with markers.
 */
export function anthropicBreakpoints(body: string | undefined): number[] | undefined {
  if (!body || !body.includes('cache_control')) return undefined;
  let request: unknown;
  try {
    request = JSON.parse(body);
  } catch {
    return undefined;
  }
  if (!request || typeof request !== 'object') return undefined;
  const r = request as { system?: unknown; tools?: unknown; messages?: unknown };
  const marked = (value: unknown): boolean =>
    Array.isArray(value)
      ? value.some(item => !!item && typeof item === 'object' && 'cache_control' in item)
      : !!value && typeof value === 'object' && 'cache_control' in value;
  const out: number[] = [];
  if (marked(r.system) || marked(r.tools)) out.push(-1);
  if (Array.isArray(r.messages)) {
    r.messages.forEach((message: unknown, index) => {
      if (
        message &&
        typeof message === 'object' &&
        marked((message as { content?: unknown }).content)
      )
        out.push(index);
    });
  }
  return out.length ? out : undefined;
}

/**
 * Where the cached prefix of a request stops. Anthropic caches up to a
 * `cache_control` breakpoint: the one whose prefix best matches the cache
 * read. OpenAI caches the leading `cached_tokens` of the prompt: the messages
 * that fit in it. `undefined` when nothing was read from the cache or the
 * request was not parsed.
 */
export function cachedPrefix(detail: LlmTrafficExchangeDetail): CachedPrefix | undefined {
  const summary = detail.summary;
  const prompt = promptTokens(summary.usage, summary.api);
  const conversation = detail.conversation as LlmTrafficConversation | undefined;
  if (!prompt || prompt.cached <= 0 || !conversation || conversation.parseError) return undefined;
  const sizes = prefixTokens(conversation, prompt.total);
  const n = conversation.messages.length;
  const marks =
    summary.api === 'anthropic-messages' ? anthropicBreakpoints(detail.request?.body) : undefined;
  if (marks) {
    // A breakpoint after message `i` caches the prefix up to `sizes[i + 1]`.
    let best = marks[0]!;
    for (const mark of marks) {
      const at = Math.min(n, mark + 1);
      if (
        Math.abs(sizes[at]! - prompt.cached) <
        Math.abs(sizes[Math.min(n, best + 1)]! - prompt.cached)
      )
        best = mark;
    }
    return {
      messages: Math.min(n, best + 1),
      tokens: prompt.cached,
      written: prompt.written,
      atBreakpoint: true,
    };
  }
  // The leading cached tokens: the messages whose end fits in them (with 2%
  // slack for the estimate).
  let messages = 0;
  for (let i = 1; i <= n; i++) if (sizes[i]! <= prompt.cached * 1.02) messages = i;
  return { messages, tokens: prompt.cached, written: prompt.written, atBreakpoint: false };
}

/** The divider's words: `cached above (12.3k tokens)`. */
export function cachedPrefixLabel(prefix: CachedPrefix): string {
  const tokens = compactNumber(prefix.tokens);
  return prefix.atBreakpoint
    ? format(
        t({
          comment: 'Divider below the messages read from the prompt cache; tokens is e.g. 12.3k',
        })`cached above (${tokens} tokens)`,
      )
    : format(
        t({
          comment:
            'Divider below the messages estimated to be read from the prompt cache; tokens is e.g. 12.3k',
        })`cached above (≈ ${tokens} tokens)`,
      );
}

/** The Turn tab's rewrite note: the prompt tokens billed without the cache. */
export function rebilledTokens(summary: LlmTrafficExchangeSummary): number | undefined {
  const split = cacheSplit(summary);
  if (!split) return undefined;
  return split.uncached.tokens + split.write.tokens;
}
