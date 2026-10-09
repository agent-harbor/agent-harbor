/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Main-process consumer of the daemon's feedback feeds for this app's own
 * channels: the tray, and the launcher.
 *
 * A feedback request from a task that arrived on the tray is delivered back
 * to the tray, and one from a task the launcher submitted is delivered back
 * to the launcher, which this app serves in full
 * (specs/Communication-Channels.md § "Channel Symmetry"). The daemon lists
 * those deliveries at `GET /api/v1/feedback-deliveries?channel=<id>`; this
 * module polls one channel's feed and hands the app the entries to show plus
 * what changed since the last poll (new requests to notify about,
 * retractions to remove). Parsing and rendering live in `tray-activity.ts`,
 * which is pure and tested without Electron.
 */

import {
  diffTrayFeedback,
  parseTrayFeedbackFeed,
  trayFeedbackEntries,
  TRAY_CHANNEL,
  type TrayFeedbackChange,
  type TrayFeedbackEntry,
  type TrayFeedbackItem,
} from './tray-activity';

type FetchImpl = typeof fetch;
type SetTimeoutImpl = typeof setTimeout;
type ClearTimeoutImpl = typeof clearTimeout;

/** Receives the full set of entries and the change since the previous poll. */
export type TrayFeedbackSink = (entries: TrayFeedbackEntry[], change: TrayFeedbackChange) => void;

export interface TrayFeedbackFeedOptions {
  /** The channel whose feed is polled (default: the tray). */
  channel?: string;
  /**
   * How feed items become entries (default: `trayFeedbackEntries`, which
   * shows every delivery as an announcement; the launcher uses
   * `appFeedbackEntries`).
   */
  toEntries?: (items: TrayFeedbackItem[]) => TrayFeedbackEntry[];
  fetchImpl?: FetchImpl;
  setTimeoutImpl?: SetTimeoutImpl;
  clearTimeoutImpl?: ClearTimeoutImpl;
  pollIntervalMs?: number;
  logger?: Pick<Console, 'log' | 'warn' | 'error'>;
}

const DEFAULT_POLL_INTERVAL_MS = 5_000;

/** The feedback feed URL of `channel` (default: the tray) for a daemon/WebUI base URL. */
export function trayFeedbackUrl(baseUrl: string, channel: string = TRAY_CHANNEL): string {
  return `${baseUrl.replace(/\/+$/, '')}/api/v1/feedback-deliveries?channel=${encodeURIComponent(channel)}`;
}

export class TrayFeedbackFeed {
  private readonly sink: TrayFeedbackSink;
  private readonly channel: string;
  private readonly toEntries: (items: TrayFeedbackItem[]) => TrayFeedbackEntry[];
  private readonly fetchImpl: FetchImpl;
  private readonly setTimeoutImpl: SetTimeoutImpl;
  private readonly clearTimeoutImpl: ClearTimeoutImpl;
  private readonly pollIntervalMs: number;
  private readonly logger: Pick<Console, 'log' | 'warn' | 'error'>;

  private baseUrl: string | null = null;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private controller: AbortController | null = null;
  private entries: TrayFeedbackEntry[] = [];
  private generation = 0;

  constructor(sink: TrayFeedbackSink, options: TrayFeedbackFeedOptions = {}) {
    this.sink = sink;
    this.channel = options.channel ?? TRAY_CHANNEL;
    this.toEntries = options.toEntries ?? trayFeedbackEntries;
    this.fetchImpl = options.fetchImpl ?? fetch;
    this.setTimeoutImpl = options.setTimeoutImpl ?? setTimeout;
    this.clearTimeoutImpl = options.clearTimeoutImpl ?? clearTimeout;
    this.pollIntervalMs = options.pollIntervalMs ?? DEFAULT_POLL_INTERVAL_MS;
    this.logger = options.logger ?? console;
  }

  /** Start polling `baseUrl`'s tray feed (restarting if the URL changed). */
  start(baseUrl: string): void {
    if (this.baseUrl === baseUrl && this.timer !== null) return;
    this.stop();
    this.baseUrl = baseUrl;
    void this.poll(this.generation);
  }

  /** Stop polling and clear the tray's feedback entries. */
  stop(): void {
    this.generation += 1;
    this.baseUrl = null;
    if (this.timer !== null) {
      this.clearTimeoutImpl(this.timer);
      this.timer = null;
    }
    this.controller?.abort();
    this.controller = null;
    if (this.entries.length > 0) {
      const change = diffTrayFeedback(this.entries, []);
      this.entries = [];
      this.sink([], change);
    }
  }

  /**
   * Fetch the feed once and publish it. Exposed so a caller (or test) can
   * refresh immediately, e.g. when the tray menu opens.
   */
  async poll(generation = this.generation): Promise<void> {
    const baseUrl = this.baseUrl;
    if (baseUrl === null || generation !== this.generation) return;
    const controller = new AbortController();
    this.controller = controller;
    try {
      const response = await this.fetchImpl(trayFeedbackUrl(baseUrl, this.channel), {
        headers: { accept: 'application/json' },
        signal: controller.signal,
      });
      if (!response.ok) throw new Error(`tray feed answered ${response.status}`);
      const items = parseTrayFeedbackFeed(await response.json(), this.channel);
      if (generation !== this.generation) return;
      const next = this.toEntries(items);
      const change = diffTrayFeedback(this.entries, next);
      this.entries = next;
      this.sink(next, change);
    } catch (error) {
      // Keep showing the last good feed; a transient daemon restart must not
      // make live requests disappear from the tray.
      if (!controller.signal.aborted) {
        this.logger.warn(`[tray-feedback] ${this.channel} feed poll failed:`, error);
      }
    } finally {
      if (this.controller === controller) this.controller = null;
      if (generation === this.generation && this.baseUrl !== null) {
        // One poll loop at a time, even when `poll` was also called directly.
        if (this.timer !== null) this.clearTimeoutImpl(this.timer);
        this.timer = this.setTimeoutImpl(() => {
          this.timer = null;
          void this.poll(generation);
        }, this.pollIntervalMs);
      }
    }
  }

  /** The entries currently shown. */
  current(): TrayFeedbackEntry[] {
    return this.entries;
  }
}

export function createTrayFeedbackFeed(
  sink: TrayFeedbackSink,
  options?: TrayFeedbackFeedOptions,
): TrayFeedbackFeed {
  return new TrayFeedbackFeed(sink, options);
}
