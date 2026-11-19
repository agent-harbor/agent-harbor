/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The services the LLM traffic view model reads (specs/WebUI-Testing-
 * Architecture.md WTA-AREQ3): the session's traffic list and availability,
 * one exchange's detail, the export links, the live stream and the terminal at
 * a moment. Production serves them from the REST client
 * (`createApiLlmTrafficServices`); Storybook from a recorded run.
 */

import {
  LLM_TRAFFIC_SSE_EVENTS,
  type LlmTrafficAvailability,
  type LlmTrafficCapNotice,
  type LlmTrafficExchangeDetail,
  type LlmTrafficExchangeSummary,
  type LlmTrafficExportFormat,
  type LlmTrafficFilter,
  type LlmTrafficList,
  type LlmTrafficThread,
  type TerminalAtMoment,
} from '@agent-harbor/rest-client';

/** What the live traffic stream delivers (`GET …/llm-traffic/stream`). */
export interface LlmTrafficStreamHandlers {
  /** The stream is connected (`true`) or dropped (`false`). */
  onLive(live: boolean): void;
  /** A fresh snapshot: replaces everything. */
  onSnapshot(list: LlmTrafficList): void;
  /** One exchange added or updated. */
  onExchange(summary: LlmTrafficExchangeSummary): void;
  onThreads(threads: LlmTrafficThread[]): void;
  onCapReached(notice: LlmTrafficCapNotice): void;
  /** The session ended: the stream is over. */
  onEnd(): void;
}

export interface LlmTrafficServices {
  getLlmTrafficAvailability(sessionId: string): Promise<LlmTrafficAvailability>;
  getLlmTraffic(sessionId: string, filter?: LlmTrafficFilter): Promise<LlmTrafficList>;
  getLlmTrafficExchange(sessionId: string, exchangeId: string): Promise<LlmTrafficExchangeDetail>;
  /** The export's download link. */
  exportUrl(sessionId: string, format: LlmTrafficExportFormat): string;
  /** The live stream; returns its close. Absent: no live updates. */
  openStream?(sessionId: string, handlers: LlmTrafficStreamHandlers): () => void;
  /** The terminal at a moment (the detail's Terminal tab). Absent: that tab is empty. */
  getTerminalAt?(sessionId: string, atMs: number): Promise<TerminalAtMoment>;
}

/** The REST client's methods the production services use. */
export interface LlmTrafficApi {
  getLlmTrafficAvailability(sessionId: string): Promise<LlmTrafficAvailability>;
  getLlmTraffic(sessionId: string, filter?: LlmTrafficFilter): Promise<LlmTrafficList>;
  getLlmTrafficExchange(sessionId: string, exchangeId: string): Promise<LlmTrafficExchangeDetail>;
  getTerminalAt(sessionId: string, atMs: number): Promise<TerminalAtMoment>;
  llmTrafficExportUrl(sessionId: string, format: LlmTrafficExportFormat): string;
  llmTrafficStreamUrl(sessionId: string): string;
}

function parse<T>(event: Event): T {
  return JSON.parse((event as MessageEvent<string>).data) as T;
}

/**
 * The production services: the REST routes of specs/LLM-Traffic-Visualizer.md,
 * and the live stream over the browser's `EventSource` (none where there is
 * no `EventSource`, as on the server).
 */
export function createApiLlmTrafficServices(api: LlmTrafficApi): LlmTrafficServices {
  return {
    getLlmTrafficAvailability: sessionId => api.getLlmTrafficAvailability(sessionId),
    getLlmTraffic: (sessionId, filter) => api.getLlmTraffic(sessionId, filter),
    getLlmTrafficExchange: (sessionId, exchangeId) =>
      api.getLlmTrafficExchange(sessionId, exchangeId),
    exportUrl: (sessionId, format) => api.llmTrafficExportUrl(sessionId, format),
    getTerminalAt: (sessionId, atMs) => api.getTerminalAt(sessionId, atMs),
    openStream: (sessionId, handlers) => {
      if (typeof EventSource === 'undefined') return () => undefined;
      const source = new EventSource(api.llmTrafficStreamUrl(sessionId));
      source.onopen = () => handlers.onLive(true);
      source.onerror = () => handlers.onLive(false);
      source.addEventListener(LLM_TRAFFIC_SSE_EVENTS.snapshot, event =>
        handlers.onSnapshot(parse<LlmTrafficList>(event)),
      );
      source.addEventListener(LLM_TRAFFIC_SSE_EVENTS.exchange, event =>
        handlers.onExchange(parse<LlmTrafficExchangeSummary>(event)),
      );
      source.addEventListener(LLM_TRAFFIC_SSE_EVENTS.threads, event =>
        handlers.onThreads(parse<LlmTrafficThread[]>(event)),
      );
      source.addEventListener(LLM_TRAFFIC_SSE_EVENTS.capReached, event =>
        handlers.onCapReached(parse<LlmTrafficCapNotice>(event)),
      );
      // The session ended: stop, rather than let EventSource reconnect.
      source.addEventListener(LLM_TRAFFIC_SSE_EVENTS.end, () => {
        source.close();
        handlers.onEnd();
      });
      return () => source.close();
    },
  };
}
