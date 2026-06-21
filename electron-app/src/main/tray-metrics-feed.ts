/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Main-process consumer for the daemon tray activity feed.
 *
 * The AH daemon exposes `GET /api/v1/metrics/tokens` as a Server-Sent Events
 * stream. Each `data:` frame is the camelCase `TrayActivity` object consumed by
 * the tray renderer. Keeping this transport code outside `tray.ts` leaves the
 * renderer display-server-testable and makes the REST contract easy to test.
 */

import type { TrayActivity } from './tray-activity';

type FetchImpl = typeof fetch;
type SetTimeoutImpl = typeof setTimeout;
type ClearTimeoutImpl = typeof clearTimeout;

export type TrayActivitySink = (activity: TrayActivity | null) => void;

export interface TrayMetricsFeedOptions {
  fetchImpl?: FetchImpl;
  setTimeoutImpl?: SetTimeoutImpl;
  clearTimeoutImpl?: ClearTimeoutImpl;
  reconnectDelayMs?: number;
  logger?: Pick<Console, 'log' | 'warn' | 'error'>;
}

const DEFAULT_RECONNECT_DELAY_MS = 2_000;

export class TrayMetricsFeed {
  private readonly onActivity: TrayActivitySink;
  private readonly fetchImpl: FetchImpl;
  private readonly setTimeoutImpl: SetTimeoutImpl;
  private readonly clearTimeoutImpl: ClearTimeoutImpl;
  private readonly reconnectDelayMs: number;
  private readonly logger: Pick<Console, 'log' | 'warn' | 'error'>;

  private controller: AbortController | null = null;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private baseUrl: string | null = null;
  private stopped = true;

  constructor(onActivity: TrayActivitySink, options: TrayMetricsFeedOptions = {}) {
    this.onActivity = onActivity;
    this.fetchImpl = options.fetchImpl ?? fetch;
    this.setTimeoutImpl = options.setTimeoutImpl ?? setTimeout;
    this.clearTimeoutImpl = options.clearTimeoutImpl ?? clearTimeout;
    this.reconnectDelayMs = options.reconnectDelayMs ?? DEFAULT_RECONNECT_DELAY_MS;
    this.logger = options.logger ?? console;
  }

  start(baseUrl: string): void {
    const normalized = normalizeBaseUrl(baseUrl);
    if (!normalized) {
      this.logger.warn('[tray-metrics] Refusing to subscribe without a valid WebUI URL');
      this.stop();
      return;
    }

    if (!this.stopped && this.baseUrl === normalized) {
      return;
    }

    this.stop({ clearActivity: false });
    this.baseUrl = normalized;
    this.stopped = false;
    this.connect();
  }

  stop(opts: { clearActivity?: boolean } = {}): void {
    const clearActivity = opts.clearActivity ?? true;
    this.stopped = true;
    this.baseUrl = null;

    if (this.reconnectTimer !== null) {
      this.clearTimeoutImpl(this.reconnectTimer);
      this.reconnectTimer = null;
    }

    if (this.controller !== null) {
      this.controller.abort();
      this.controller = null;
    }

    if (clearActivity) {
      this.onActivity(null);
    }
  }

  private connect(): void {
    const baseUrl = this.baseUrl;
    if (this.stopped || !baseUrl) return;

    const controller = new AbortController();
    this.controller = controller;
    const metricsUrl = trayMetricsUrl(baseUrl);

    void this.runConnection(metricsUrl, controller).catch(error => {
      if (controller.signal.aborted || this.stopped) {
        return;
      }
      this.logger.warn('[tray-metrics] Activity feed disconnected:', error);
      this.scheduleReconnect();
    });
  }

  private async runConnection(metricsUrl: string, controller: AbortController): Promise<void> {
    const response = await this.fetchImpl(metricsUrl, {
      headers: { accept: 'text/event-stream' },
      signal: controller.signal,
    });

    if (!response.ok) {
      throw new Error(`GET ${metricsUrl} failed with ${response.status}`);
    }

    await consumeTrayMetricsSse(response, activity => {
      if (!controller.signal.aborted && !this.stopped) {
        this.onActivity(activity);
      }
    });

    if (!controller.signal.aborted && !this.stopped) {
      this.scheduleReconnect();
    }
  }

  private scheduleReconnect(): void {
    if (this.stopped || this.reconnectTimer !== null) {
      return;
    }

    this.reconnectTimer = this.setTimeoutImpl(() => {
      this.reconnectTimer = null;
      this.connect();
    }, this.reconnectDelayMs);
  }
}

export function createTrayMetricsFeed(
  onActivity: TrayActivitySink,
  options?: TrayMetricsFeedOptions,
): TrayMetricsFeed {
  return new TrayMetricsFeed(onActivity, options);
}

export function trayMetricsUrl(baseUrl: string): string {
  return `${normalizeBaseUrl(baseUrl)}/api/v1/metrics/tokens`;
}

export async function consumeTrayMetricsSse(
  response: Response,
  onActivity: (activity: TrayActivity) => void,
): Promise<void> {
  if (!response.body) {
    throw new Error('tray metrics SSE response has no body');
  }

  const decoder = new TextDecoder();
  const reader = response.body.getReader();
  let buffer = '';

  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    buffer += decoder.decode(value, { stream: true });
    buffer = drainSseFrames(buffer, onActivity);
  }

  buffer += decoder.decode();
  drainSseFrames(buffer, onActivity, true);
}

export function parseTrayActivityPayload(payload: string): TrayActivity {
  const parsed: unknown = JSON.parse(payload);
  if (!isObject(parsed)) {
    throw new Error('tray activity frame must be a JSON object');
  }

  const activeAgents = requireFiniteNumber(parsed.activeAgents, 'activeAgents');
  const tokensPerSec = requireFiniteNumber(parsed.tokensPerSec, 'tokensPerSec');
  const targetTokensPerSec = requireFiniteNumber(parsed.targetTokensPerSec, 'targetTokensPerSec');

  const activity: TrayActivity = {
    activeAgents,
    tokensPerSec,
    targetTokensPerSec,
  };

  if ('idleSinceMs' in parsed) {
    if (parsed.idleSinceMs !== null && !Number.isFinite(parsed.idleSinceMs)) {
      throw new Error('idleSinceMs must be a finite number or null when present');
    }
    activity.idleSinceMs = parsed.idleSinceMs as number | null;
  }

  if ('rateHistory' in parsed) {
    if (!Array.isArray(parsed.rateHistory)) {
      throw new Error('rateHistory must be an array when present');
    }
    activity.rateHistory = parsed.rateHistory.map((value, index) =>
      requireFiniteNumber(value, `rateHistory[${index}]`),
    );
  }

  return activity;
}

function drainSseFrames(
  input: string,
  onActivity: (activity: TrayActivity) => void,
  flush = false,
): string {
  let buffer = input.replace(/\r\n/g, '\n');

  while (true) {
    const idx = buffer.indexOf('\n\n');
    if (idx === -1) break;
    const rawFrame = buffer.slice(0, idx);
    buffer = buffer.slice(idx + 2);
    emitFrame(rawFrame, onActivity);
  }

  if (flush && buffer.trim().length > 0) {
    emitFrame(buffer, onActivity);
    return '';
  }

  return buffer;
}

function emitFrame(rawFrame: string, onActivity: (activity: TrayActivity) => void): void {
  const dataLines: string[] = [];
  for (const line of rawFrame.split('\n')) {
    if (line.startsWith('data:')) {
      dataLines.push(line.slice('data:'.length).trimStart());
    }
  }

  if (dataLines.length === 0) {
    return;
  }

  onActivity(parseTrayActivityPayload(dataLines.join('\n')));
}

function normalizeBaseUrl(baseUrl: string): string {
  const trimmed = baseUrl.trim();
  if (!trimmed) return '';
  return trimmed.replace(/\/+$/, '');
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function requireFiniteNumber(value: unknown, field: string): number {
  if (typeof value !== 'number' || !Number.isFinite(value)) {
    throw new Error(`${field} must be a finite number`);
  }
  return value;
}
