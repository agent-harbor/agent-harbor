/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Wire types of the LLM traffic visualizer's routes
 * (`specs/LLM-Traffic-Visualizer.md` § "Data model", § "REST API").
 *
 * They mirror the Rust `ah-llm-traffic` crate's `model.rs`, which the server
 * serializes; field names are camelCase and optional fields are omitted when
 * unknown.
 */

/** The resolution of an exchange's times. */
export type LlmTrafficTimingPrecision = 'ms' | 's';

/** How an exchange ended. */
export type LlmTrafficState = 'complete' | 'incomplete' | 'error' | 'partial';

/** The provider API an exchange spoke. */
export type LlmTrafficApi =
  | 'anthropic-messages'
  | 'openai-responses'
  | 'openai-chat'
  | 'gemini'
  | 'other';

/** Whether an exchange's bodies are in the recording. */
export type LlmTrafficBodies = 'captured' | 'omitted' | 'absent';

/** Token usage of one exchange, normalized across providers. */
export interface LlmTrafficUsage {
  inputTokens?: number;
  outputTokens?: number;
  cacheReadTokens?: number;
  cacheWriteTokens?: number;
  reasoningTokens?: number;
}

/** A tool call a response made. */
export interface LlmTrafficToolCall {
  id: string;
  name: string;
}

/** One exchange, as lists and live updates carry it. */
export interface LlmTrafficExchangeSummary {
  id: string;
  seq: number;
  eventCursor: number;
  startedAtMs?: number;
  respondedAtMs?: number;
  endedAtMs?: number;
  durationMs?: number;
  timingPrecision: LlmTrafficTimingPrecision;
  transport: string;
  method: string;
  host: string;
  path: string;
  status?: number;
  state: LlmTrafficState;
  inference: boolean;
  api: LlmTrafficApi;
  model?: string;
  stream: boolean;
  usage?: LlmTrafficUsage;
  account?: string;
  route: string;
  threadId: string;
  messageCount: number;
  toolCalls?: LlmTrafficToolCall[];
  toolResults: number;
  stopReason?: string;
  preview: string;
  requestBytes: number;
  responseBytes: number;
  redactions: number;
  bodies: LlmTrafficBodies;
  /** Where the record came from; `remote-proxy` records carry no bodies. */
  origin?: LlmTrafficOrigin;
  /**
   * What the request added since the previous request of its thread; absent
   * for a thread's first request and without a parsed body.
   */
  promptDelta?: LlmTrafficPromptDelta;
  /** The API-equivalent cost (USD) of the exchange's usage; absent when unpriced. */
  costUsd?: number;
  /**
   * `costUsd` by token category at the price table's rates, and the cost
   * without the provider's prompt cache (LTV-AREQ10); absent when unpriced.
   */
  costBreakdown?: LlmTrafficExchangeCost;
}

/** One token category of an exchange's cost: tokens × rate (USD per million tokens). */
export interface LlmTrafficCostLine {
  tokens: number;
  usdPerMtok: number;
  usd: number;
}

/** An exchange's cost by category (`ah-llm-traffic`'s `ExchangeCost`). */
export interface LlmTrafficExchangeCost {
  uncachedInput: LlmTrafficCostLine;
  cacheRead: LlmTrafficCostLine;
  cacheWrite: LlmTrafficCostLine;
  output: LlmTrafficCostLine;
  /** Every prompt token at the uncached input rate, plus the output. */
  withoutCacheUsd: number;
}

/**
 * What a request added to the prompt since the previous request of its
 * thread (the RAW LLM view's Turn tab): the messages from `addedFromMessage`
 * on. `changedPrefix`: the prompt was rewritten rather than grown (`changed`
 * names what: `system`, `tools`, `messages`), the cache-miss explanation.
 */
export interface LlmTrafficPromptDelta {
  previousId: string;
  addedFromMessage: number;
  changedPrefix: boolean;
  changed?: string[];
  removedMessages?: number;
}

/** Where an exchange's record came from (`specs/LLM-Traffic-Sources.md`). */
export type LlmTrafficOrigin = 'session' | 'remote-proxy';

/** A source of a session's traffic. */
export type LlmTrafficSourceKind = 'session-events' | 'proxy-capture' | 'relay-tunnels';

/** What one source held. */
export type LlmTrafficSourceState =
  | 'read'
  | 'empty'
  | 'off'
  | 'unreachable'
  | 'pending'
  | 'not-applicable';

/**
 * The overall availability. `none` is the only state in which a surface may
 * say there is no traffic (LTS-AREQ1).
 */
export type LlmTrafficAvailabilityState = 'bodies' | 'metadata' | 'none' | 'unknown';

/** One source's report. */
export interface LlmTrafficSourceReport {
  kind: LlmTrafficSourceKind;
  state: LlmTrafficSourceState;
  records: number;
  reason?: string;
  detail?: string;
}

/** `GET /api/v1/sessions/{id}/llm-traffic/availability`, and the list's `availability`. */
export interface LlmTrafficAvailability {
  state: LlmTrafficAvailabilityState;
  /** A stable code (`recording_off`, `source_unreachable`, …). */
  reason: string;
  /** One sentence for a person. */
  detail: string;
  sources: LlmTrafficSourceReport[];
}

/** One tunnel record of the device relay. */
export interface LlmTrafficTunnel {
  seq: number;
  atMs?: number;
  method: string;
  target: string;
  route: string;
  refused: boolean;
  status: number;
  code?: string;
  cause?: string;
  detail?: string;
}

/** What kind of conversation a thread is. */
export type LlmTrafficThreadKind = 'main' | 'subagent' | 'auxiliary' | 'other';

/** One conversation thread and its lane. */
export interface LlmTrafficThread {
  id: string;
  label: string;
  kind: LlmTrafficThreadKind;
  lane: number;
  firstSeq: number;
  lastSeq: number;
  exchangeCount: number;
  forkFrom?: string;
  joinAt?: string;
  forkExact: boolean;
}

/** The capture stopped at `monitoring.llm-traffic-max-bytes`. */
export interface LlmTrafficCapNotice {
  capturedBytes: number;
  maxBytes: number;
  droppedExchangeId: string;
}

/** Where the session's other views are. */
export interface LlmTrafficLinks {
  web?: string;
  timeline?: string;
}

/** `GET /api/v1/sessions/{id}/llm-traffic`, and the stream's `snapshot`. */
export interface LlmTrafficList {
  sessionId: string;
  captured: boolean;
  capReached?: LlmTrafficCapNotice;
  exchanges: LlmTrafficExchangeSummary[];
  threads: LlmTrafficThread[];
  links: LlmTrafficLinks;
  /** Absent from servers older than the traffic-sources report. */
  availability?: LlmTrafficAvailability;
  tunnels?: LlmTrafficTunnel[];
}

/** The kind of a content block. */
export type LlmTrafficBlockKind =
  | 'text'
  | 'thinking'
  | 'tool_use'
  | 'tool_result'
  | 'image'
  | 'other';

/** One content block of a message or a response. */
export interface LlmTrafficBlock {
  kind: LlmTrafficBlockKind;
  text?: string;
  toolId?: string;
  toolName?: string;
  input?: string;
  isError?: boolean;
  raw?: string;
}

/** One message of a request. */
export interface LlmTrafficMessage {
  role: string;
  blocks: LlmTrafficBlock[];
}

/** A request body, parsed. */
export interface LlmTrafficConversation {
  system: LlmTrafficBlock[];
  tools: { name: string; description?: string }[];
  messages: LlmTrafficMessage[];
  params: unknown;
  parseError?: string;
}

/** A response body, parsed. */
export interface LlmTrafficParsedResponse {
  blocks: LlmTrafficBlock[];
  stopReason?: string;
  usage?: LlmTrafficUsage;
  error?: string;
  responseId?: string;
  model?: string;
  eventCount: number;
  parseError?: string;
}

/** One part (request or response) of an exchange, as stored. */
export interface LlmTrafficPart {
  /** `[name, value]` pairs, values redacted. */
  headers: [string, string][];
  body: string;
  bodyOmitted?: boolean;
  incomplete?: boolean;
  missingChunks?: number[];
}

/** `GET /api/v1/sessions/{id}/llm-traffic/exchanges/{exchangeId}`. */
export interface LlmTrafficExchangeDetail {
  summary: LlmTrafficExchangeSummary;
  request?: LlmTrafficPart;
  response?: LlmTrafficPart;
  conversation?: LlmTrafficConversation;
  responseContent?: LlmTrafficParsedResponse;
}

/** The list route's filter (`specs/LLM-Traffic-Visualizer.md` § "Search and filters"). */
export interface LlmTrafficFilter {
  q?: string;
  model?: string;
  thread?: string;
  state?: LlmTrafficState;
  tool?: string;
  /** Only inference exchanges; the server's default is `true`. */
  inference?: boolean;
  errors?: boolean;
}

/** The export formats. */
export type LlmTrafficExportFormat = 'har' | 'jsonl';

/** The SSE event names of `GET …/llm-traffic/stream`. */
export const LLM_TRAFFIC_SSE_EVENTS = {
  snapshot: 'snapshot',
  exchange: 'exchange',
  threads: 'threads',
  capReached: 'cap_reached',
  end: 'end',
} as const;

/** The query string of a filter (without the leading `?`). */
export function llmTrafficFilterQuery(filter: LlmTrafficFilter): string {
  const params = new URLSearchParams();
  for (const key of ['q', 'model', 'thread', 'state', 'tool'] as const) {
    const value = filter[key];
    if (value !== undefined && value !== '') params.set(key, value);
  }
  if (filter.inference !== undefined) params.set('inference', String(filter.inference));
  if (filter.errors) params.set('errors', 'true');
  return params.toString();
}

/**
 * The terminal as it was at a moment: the part of
 * `POST /api/v1/sessions/{id}/recording/seek` (`RecordingSeekResponse`) the
 * traffic views show beside an exchange.
 */
export interface TerminalAtMoment {
  /** PTY byte offset the terminal was replayed up to. */
  anchorByte: number;
  cols: number;
  rows: number;
  /** Plain-text lines, scrollback then screen. */
  grid?: string[];
}
