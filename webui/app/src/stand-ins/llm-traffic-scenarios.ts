/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM view's stand-in scenarios: a recorded run's traffic (served by
 * `createStandInLlmTraffic`) with the states a mock-LLM recording does not
 * produce (specs/LLM-Traffic-Visualizer.md, "Observed by"): an overloaded
 * call and its retry, a call whose response lost a chunk, a 500 KB request
 * body, and a live session whose exchanges arrive one by one. Each is derived
 * from the recording, never hand-written, and says what it changed.
 */

import type {
  LlmTrafficExchangeDetail,
  LlmTrafficExchangeSummary,
  LlmTrafficList,
} from '@agent-harbor/rest-client';

import type { LlmTrafficServices } from '../components/llm-traffic/llm-traffic-services';

export interface TrafficScenario {
  list: LlmTrafficList;
  exchanges: Record<string, LlmTrafficExchangeDetail>;
}

const clone = <T>(value: T): T => JSON.parse(JSON.stringify(value)) as T;

/** The main thread's exchanges, in time order. */
function mainExchanges(traffic: TrafficScenario): LlmTrafficExchangeSummary[] {
  const main = traffic.list.threads.find(thread => thread.kind === 'main')?.id;
  return traffic.list.exchanges
    .filter(summary => summary.threadId === main && summary.inference)
    .sort((a, b) => (a.startedAtMs ?? 0) - (b.startedAtMs ?? 0));
}

/** Renumbers `seq` in time order after an insertion. */
function renumber(list: LlmTrafficList): LlmTrafficList {
  const sorted = [...list.exchanges].sort(
    (a, b) => (a.startedAtMs ?? 0) - (b.startedAtMs ?? 0) || a.seq - b.seq,
  );
  return { ...list, exchanges: sorted.map((summary, index) => ({ ...summary, seq: index + 1 })) };
}

function withSummary(traffic: TrafficScenario, list: LlmTrafficList): TrafficScenario {
  const exchanges: Record<string, LlmTrafficExchangeDetail> = {};
  for (const summary of list.exchanges) {
    const detail = traffic.exchanges[summary.id];
    exchanges[summary.id] = { ...(detail ?? {}), summary };
  }
  return { list, exchanges };
}

/**
 * An overloaded call (`529 overloaded_error`) just before the middle main
 * exchange, which then reads as its retry.
 */
export function withOverloadedCall(traffic: TrafficScenario): TrafficScenario {
  const main = mainExchanges(traffic);
  const target = main[Math.floor(main.length / 2)];
  if (!target || target.startedAtMs === undefined) return traffic;
  const id = `${target.id}-overloaded`;
  // Just before its retry, after the exchange before it.
  const started = target.startedAtMs - 60;
  const summary: LlmTrafficExchangeSummary = {
    ...clone(target),
    id,
    startedAtMs: started,
    respondedAtMs: started + 40,
    endedAtMs: started + 50,
    durationMs: 50,
    status: 529,
    state: 'error',
    usage: {},
    toolCalls: [],
    preview: 'overloaded_error: Overloaded',
    responseBytes: 74,
  };
  delete summary.stopReason;
  delete summary.costUsd;
  delete summary.promptDelta;
  const body = '{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}';
  const list = renumber({ ...traffic.list, exchanges: [...traffic.list.exchanges, summary] });
  const scenario = withSummary(traffic, list);
  const base = traffic.exchanges[target.id];
  scenario.exchanges[id] = {
    ...(base ? clone(base) : {}),
    summary: list.exchanges.find(s => s.id === id)!,
    response: { headers: [['content-type', 'application/json']], body },
    responseContent: { blocks: [], error: 'overloaded_error: Overloaded', eventCount: 0 },
  };
  return scenario;
}

/** A call whose response lost its third chunk: a partial exchange. */
export function withPartialCall(traffic: TrafficScenario): TrafficScenario {
  const main = mainExchanges(traffic);
  const target = main[main.length - 2];
  if (!target) return traffic;
  const list = {
    ...traffic.list,
    exchanges: traffic.list.exchanges.map(summary =>
      summary.id === target.id ? { ...summary, state: 'partial' as const } : summary,
    ),
  };
  const scenario = withSummary(traffic, list);
  const detail = scenario.exchanges[target.id];
  if (detail?.response)
    detail.response = { ...detail.response, missingChunks: [2], incomplete: true };
  return scenario;
}

/** The newest main request's body grown to about 500 KB (a long tool result). */
export function withLargeBody(traffic: TrafficScenario, bytes = 500 * 1024): TrafficScenario {
  const main = mainExchanges(traffic);
  const target = main[main.length - 1];
  if (!target) return traffic;
  const scenario = withSummary(traffic, clone(traffic.list));
  const detail = clone(scenario.exchanges[target.id]);
  if (!detail?.request) return traffic;
  const line = 'test parser::tests::case_000 ... ok (a long test log, repeated)\n';
  const log = line.repeat(Math.ceil(bytes / line.length));
  try {
    const body = JSON.parse(detail.request.body) as {
      messages?: { role: string; content: unknown }[];
    };
    body.messages?.push({
      role: 'user',
      content: [{ type: 'tool_result', tool_use_id: 'toolu_log', content: log }],
    });
    detail.request = { ...detail.request, body: JSON.stringify(body) };
  } catch {
    detail.request = { ...detail.request, body: detail.request.body + log };
  }
  detail.conversation?.messages.push({
    role: 'user',
    blocks: [{ kind: 'tool_result', toolId: 'toolu_log', text: log }],
  });
  detail.summary = { ...detail.summary, requestBytes: detail.request.body.length };
  scenario.exchanges[target.id] = detail;
  scenario.list.exchanges = scenario.list.exchanges.map(summary =>
    summary.id === target.id ? detail.summary : summary,
  );
  return scenario;
}

/**
 * A live session: the stream opens with the first exchanges, then one more
 * arrives every `everyMs`; the last one stays in flight.
 */
export function liveTrafficServices(
  base: LlmTrafficServices,
  traffic: TrafficScenario,
  options: { first?: number; everyMs?: number } = {},
): LlmTrafficServices {
  const sorted = [...traffic.list.exchanges].sort((a, b) => a.seq - b.seq);
  const first = options.first ?? Math.max(1, sorted.length - 4);
  const every = options.everyMs ?? 1500;
  const inFlight = (summary: LlmTrafficExchangeSummary): LlmTrafficExchangeSummary => {
    const running = { ...summary, state: 'incomplete' as const };
    delete running.endedAtMs;
    delete running.durationMs;
    delete running.status;
    return running;
  };
  return {
    ...base,
    getLlmTraffic: async (sessionId, filter) => {
      if (filter?.q) return base.getLlmTraffic(sessionId, filter);
      return { ...traffic.list, exchanges: sorted.slice(0, first) };
    },
    openStream: (_sessionId, handlers) => {
      const timers: ReturnType<typeof setTimeout>[] = [];
      handlers.onLive(true);
      sorted.slice(first).forEach((summary, index, rest) => {
        timers.push(
          setTimeout(
            () => handlers.onExchange(index === rest.length - 1 ? inFlight(summary) : summary),
            every * (index + 1),
          ),
        );
      });
      return () => timers.forEach(timer => clearTimeout(timer));
    },
  };
}

/** Published list prices (USD per million tokens) the cache stories use. */
const CACHE_RATES = {
  anthropic: { input: 3, cacheRead: 0.3, cacheWrite: 3.75, output: 15 },
  openai: { input: 1.25, cacheRead: 0.125, cacheWrite: 1.25, output: 10 },
} as const;

/** Marks the last block of the system prompt and of the last two messages with `cache_control`. */
function withCacheControl(body: string): string {
  try {
    const request = JSON.parse(body) as {
      system?: unknown;
      messages?: { content?: unknown }[];
    };
    const mark = (content: unknown): unknown => {
      if (typeof content === 'string')
        return [{ type: 'text', text: content, cache_control: { type: 'ephemeral' } }];
      if (Array.isArray(content) && content.length > 0) {
        const last = content[content.length - 1] as Record<string, unknown>;
        return [...content.slice(0, -1), { ...last, cache_control: { type: 'ephemeral' } }];
      }
      return content;
    };
    if (request.system !== undefined) request.system = mark(request.system);
    const messages = request.messages ?? [];
    for (const message of messages.slice(-2)) message.content = mark(message.content);
    return JSON.stringify(request);
  } catch {
    return body;
  }
}

/**
 * The provider's prompt cache at work (LTV-AREQ10): a mock-LLM recording
 * reports no cached tokens, so this gives each inference exchange the usage
 * a real provider reports for a growing conversation, and its cost at
 * published list prices. Anthropic writes each turn's new tail to the cache
 * and reads the rest (`cache_control` breakpoints on the system prompt and
 * the last two messages); OpenAI reads the previous prompt's leading tokens,
 * in 128-token steps. The middle main-thread exchange rewrote its system
 * prompt: only the tools were reused, the rest billed again.
 */
export function withProviderCache(traffic: TrafficScenario): TrafficScenario {
  const main = mainExchanges(traffic);
  const rewritten = main[Math.floor(main.length / 2)]?.id;
  const list = clone(traffic.list);
  const exchanges = clone(traffic.exchanges);
  const byThread = new Map<string, number>();
  const ordered = [...list.exchanges].sort((a, b) => (a.startedAtMs ?? 0) - (b.startedAtMs ?? 0));
  for (const summary of ordered) {
    if (!summary.inference || summary.state === 'error') continue;
    const turn = byThread.get(summary.threadId) ?? 0;
    byThread.set(summary.threadId, turn + 1);
    const sub = summary.threadId !== list.threads.find(t => t.kind === 'main')?.id;
    const base = sub ? 9_400 : 18_200;
    const prompt = base + turn * 1_650 + ((summary.seq * 37) % 300);
    const previous = turn === 0 ? 0 : base + (turn - 1) * 1_650;
    const output = 180 + ((summary.seq * 53) % 420);
    const anthropic = summary.api === 'anthropic-messages';
    const rates = anthropic ? CACHE_RATES.anthropic : CACHE_RATES.openai;
    let read: number;
    let write: number;
    if (summary.id === rewritten) {
      read = anthropic ? 4_100 : Math.floor(4_100 / 128) * 128;
      write = anthropic ? prompt - read - 24 : 0;
    } else if (anthropic) {
      read = previous;
      write = prompt - previous - 24;
    } else {
      read = Math.floor(previous / 128) * 128;
      write = 0;
    }
    const uncached = prompt - read - write;
    summary.usage = anthropic
      ? {
          inputTokens: uncached,
          cacheReadTokens: read,
          cacheWriteTokens: write,
          outputTokens: output,
        }
      : { inputTokens: prompt, cacheReadTokens: read, outputTokens: output };
    const line = (tokens: number, rate: number) => ({
      tokens,
      usdPerMtok: rate,
      usd: (tokens * rate) / 1e6,
    });
    const cost = {
      uncachedInput: line(uncached, rates.input),
      cacheRead: line(read, rates.cacheRead),
      cacheWrite: line(write, rates.cacheWrite),
      output: line(output, rates.output),
      withoutCacheUsd: (prompt * rates.input + output * rates.output) / 1e6,
    };
    summary.costBreakdown = cost;
    summary.costUsd =
      cost.uncachedInput.usd + cost.cacheRead.usd + cost.cacheWrite.usd + cost.output.usd;
    if (summary.id === rewritten && summary.promptDelta)
      summary.promptDelta = { ...summary.promptDelta, changedPrefix: true, changed: ['system'] };
    const detail = exchanges[summary.id];
    if (anthropic && detail?.request?.body)
      detail.request = { ...detail.request, body: withCacheControl(detail.request.body) };
  }
  return withSummary({ list, exchanges }, list);
}
