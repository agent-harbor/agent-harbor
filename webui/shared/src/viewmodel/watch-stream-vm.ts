/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session watch streams in the WebUI (REST-Service/API.md § Session watch streams,
 * approved 2026-11-17; WebUI-PRD.md WDASH-AREQ1 and WPAR-AREQ1; milestone M12a of
 * milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org).
 *
 * What lives here:
 * - {@link watchTransportFor}: the protocol decision. The page learns the protocol
 *   from the session list request's Resource Timing entry (`nextHopProtocol`, see
 *   {@link listNextHopProtocolOf}); `h2` means the per-card streams, anything else
 *   the HTTP/1.1 fallback, which is the dashboard's four live slots and the 30-second
 *   refresh.
 * - {@link WatchTransportGate}: holds that decision for the page. Until the list's
 *   entry exists it reads as the fallback, and no card opens a stream.
 * - {@link createWatchStreamLimiter}: the client's cap of 64 concurrent streams per
 *   page (the server's per-credential limit, below the 128 an HTTP/2 connection allows).
 * - {@link SessionCardWatchVM}: a card's `level=card` stream, open while the card is
 *   visible and closed when it is hidden or disposed. Each frame replaces the card
 *   object whole.
 * - {@link compactCostChip}: the card's compact cost figure, the figure the Show
 *   real cost choice selects, with the `~` mark where the summary says so.
 * - {@link detailWatchHandlers}: adapts a `level=detail` stream to the status row's
 *   usage-summary handlers (the snapshot's `summary` replaces the state; a change's
 *   `summary` fields replace each field they name).
 *
 * The figures are the server's: nothing here computes a dollar value.
 */

import type {
  Session,
  SessionListCost,
  SessionUsageSummary,
  SessionWatchCard,
  SessionWatchCardFrame,
  SessionWatchDetailFrame,
  SessionWatchHandlers,
  SessionWatchLevel,
} from '@agent-harbor/rest-client';

import { format, t } from '../l10n';
import { APPROXIMATE_MARK, formatMicroUsd, labelledFigure, selectedFigure } from './cost-figures';

/** The client's cap on concurrent watch streams per page (REST-Service/API.md § Limits). */
export const WATCH_MAX_STREAMS_PER_PAGE = 64;

/** How a page reaches the server's watch streams. */
export type WatchTransport = 'streams' | 'fallback';

/**
 * The protocol decision. `h2` is the only protocol that opens the per-card streams;
 * anything else, and a protocol that is not known (`undefined`, `null`, `''`), is the
 * HTTP/1.1 fallback. Pure, so the decision is tested as a table.
 */
export function watchTransportFor(nextHopProtocol: string | null | undefined): WatchTransport {
  return nextHopProtocol === 'h2' ? 'streams' : 'fallback';
}

/** A Resource Timing entry as far as the decision reads it. */
export interface TimingEntryLike {
  readonly name: string;
  readonly nextHopProtocol?: string;
}

/**
 * The `nextHopProtocol` of the most recent Resource Timing entry for the session list
 * request at `origin` (`GET /api/v1/sessions`, any query), or `undefined` when the
 * browser has no such entry yet. The list request completes before any card renders,
 * so its entry is there by then. A watch stream is never used for this: a browser adds
 * a stream's entry only when the stream completes, which a live stream never does.
 * An empty value (a cross-origin response without `Timing-Allow-Origin`) is returned as
 * `''`, which {@link watchTransportFor} reads as the fallback.
 */
export function listNextHopProtocolOf(
  entries: ReadonlyArray<TimingEntryLike>,
  origin: string,
): string | undefined {
  const listPath = `${origin}/api/v1/sessions`;
  for (let index = entries.length - 1; index >= 0; index -= 1) {
    const entry = entries[index]!;
    if (!entry.name.startsWith(listPath)) continue;
    const next = entry.name.charAt(listPath.length);
    if (next !== '' && next !== '?' && next !== '#') continue;
    return entry.nextHopProtocol ?? '';
  }
  return undefined;
}

/**
 * The page's transport decision. It is read from the session list request's entry (see
 * {@link listNextHopProtocolOf}) the first time a card asks, and kept. While the entry
 * does not exist the transport reads as the fallback and no card may open a stream.
 */
export class WatchTransportGate {
  private decided: WatchTransport | null = null;

  /** `readListNextHop()` reads the session list request's `nextHopProtocol`. */
  constructor(private readonly readListNextHop: () => string | undefined) {}

  /** The decision so far; `fallback` until it is known. */
  get transport(): WatchTransport {
    return this.decided ?? 'fallback';
  }

  /** Whether a card may open a stream now. Decides from the list entry once it exists. */
  mayOpen(): boolean {
    if (this.decided === null) {
      const next = this.readListNextHop();
      if (next === undefined) return false;
      this.decided = watchTransportFor(next);
    }
    return this.decided === 'streams';
  }
}

/** The page's cap on concurrent streams: `acquire` returns the release, or `null` at the cap. */
export interface WatchStreamLimiter {
  acquire(): (() => void) | null;
  active(): number;
}

export function createWatchStreamLimiter(
  max: number = WATCH_MAX_STREAMS_PER_PAGE,
): WatchStreamLimiter {
  let active = 0;
  return {
    acquire() {
      if (active >= max) return null;
      active += 1;
      let released = false;
      return () => {
        if (released) return;
        released = true;
        active -= 1;
      };
    },
    active: () => active,
  };
}

/** Where a card's stream is. */
export type CardWatchStatus =
  /** No stream is open: hidden, the fallback, or the cap is reached. */
  | 'idle'
  /** Opened; no frame yet. */
  | 'connecting'
  /** A frame arrived; the card object is the server's. */
  | 'live'
  /** The connection broke and the browser is reconnecting; the last card stays. */
  | 'reconnecting'
  /** The browser gave up (`401`, `404`, `429`, `503`); the list's figures are shown. */
  | 'closed';

export interface CardWatchState {
  /** The latest card object, whole; `null` before the snapshot. */
  card: SessionWatchCard | null;
  status: CardWatchStatus;
}

/** The services a card's stream needs; the page supplies the live ones. */
export interface CardWatchServices {
  /** Opens a watch stream of `sessionId` at `level`; the returned function closes it. */
  openWatch(
    sessionId: string,
    level: SessionWatchLevel,
    handlers: SessionWatchHandlers,
  ): () => void;
  /** The URL the stream is opened at, which the transport gate reads the timing of. */
  watchUrl(sessionId: string, level: SessionWatchLevel): string;
}

/** The card object of a `card` frame, without the frame's own `sessionId` and `level`. */
export function cardOf(frame: SessionWatchCardFrame): SessionWatchCard {
  const card: SessionWatchCard = { status: frame.status, awaitsInput: frame.awaitsInput };
  if (frame.cost !== undefined) card.cost = frame.cost;
  return card;
}

/**
 * A card's `level=card` stream, open only while the card is visible (the page calls
 * {@link SessionCardWatchVM.setVisible} from an IntersectionObserver or an equivalent
 * signal). Opening needs a slot from the page's limiter and the page's transport gate
 * to allow it; a card that cannot open stays `idle` and shows the list's figures.
 */
export class SessionCardWatchVM {
  private current: CardWatchState = { card: null, status: 'idle' };
  private readonly listeners = new Set<() => void>();
  private closeStream: (() => void) | null = null;
  private releaseSlot: (() => void) | null = null;
  private visible = false;
  private disposed = false;
  /** Bumps on every open and close, so a late frame of a closed stream is dropped. */
  private generation = 0;

  constructor(
    private readonly sessionId: string,
    private readonly services: CardWatchServices,
    private readonly gate: WatchTransportGate,
    private readonly limiter: WatchStreamLimiter,
  ) {}

  get state(): CardWatchState {
    return this.current;
  }

  /** Whether a stream of this card is open. */
  get open(): boolean {
    return this.closeStream !== null;
  }

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  /** Called when the card enters or leaves the viewport. */
  setVisible(visible: boolean): void {
    if (this.disposed) return;
    this.visible = visible;
    if (visible) this.ensureOpen();
    else this.close();
  }

  /** Closes the stream for good (the card is unmounted) and drops the subscribers. */
  dispose(): void {
    this.disposed = true;
    this.visible = false;
    this.close();
    this.listeners.clear();
  }

  private ensureOpen(): void {
    if (this.closeStream !== null || this.disposed || !this.visible) return;
    const release = this.limiter.acquire();
    if (release === null) return;
    if (!this.gate.mayOpen()) {
      release();
      return;
    }
    const generation = ++this.generation;
    this.releaseSlot = release;
    this.update({ status: 'connecting' });
    try {
      this.closeStream = this.services.openWatch(this.sessionId, 'card', {
        onSnapshot: frame => this.receive(generation, frame as SessionWatchCardFrame),
        onChange: frame => this.receive(generation, frame as SessionWatchCardFrame),
        onError: closed => {
          if (generation !== this.generation) return;
          if (closed) this.stopAfterRefusal();
          else this.update({ status: 'reconnecting' });
        },
      });
    } catch {
      this.closeStream = null;
      this.releaseSlot();
      this.releaseSlot = null;
      this.update({ status: 'closed' });
    }
  }

  private receive(generation: number, frame: SessionWatchCardFrame): void {
    if (generation !== this.generation) return;
    this.update({ card: cardOf(frame), status: 'live' });
  }

  private stopAfterRefusal(): void {
    this.closeStreamOnly();
    this.update({ status: 'closed' });
  }

  private closeStreamOnly(): void {
    this.generation += 1;
    const close = this.closeStream;
    this.closeStream = null;
    close?.();
    this.releaseSlot?.();
    this.releaseSlot = null;
  }

  /** Closes the stream and gives the slot back; the last card object stays. */
  private close(): void {
    this.closeStreamOnly();
    if (this.current.status !== 'idle') this.update({ status: 'idle' });
  }

  private update(patch: Partial<CardWatchState>): void {
    this.current = { ...this.current, ...patch };
    for (const listener of this.listeners) listener();
  }
}

/** The compact cost chip: the text and its accessible name. */
export interface CompactCostChip {
  text: string;
  ariaLabel: string;
  /** What an API-rate figure is (WUI-AREQ1), else none. */
  title?: string | undefined;
}

/**
 * The compact cost chip of a card or list row: the figure the Show real cost choice
 * selects, `$12.34`, with `~` where the real figure is approximate. `null` without a
 * cost (no usage source, or the caller may not read the usage records).
 */
export function compactCostChip(
  cost: SessionListCost | undefined,
  showRealCost: boolean,
): CompactCostChip | null {
  if (!cost) return null;
  const figure = selectedFigure(showRealCost);
  const approximate = figure === 'real' && cost.realApproximate;
  const micro = figure === 'real' ? cost.realMicroUsd : cost.apiEquivalentMicroUsd;
  // An API-rate figure carries its label and tooltip (WUI-AREQ1).
  const { text, title } = labelledFigure(
    `${approximate ? APPROXIMATE_MARK : ''}${formatMicroUsd(micro)}`,
    figure,
  );
  const ariaLabel =
    figure === 'api-equivalent'
      ? format(
          t({
            comment: 'Accessible name of a cost chip; text: the dollar figure the chip shows',
          })`Session cost ${text} (API-rate equivalent)`,
        )
      : format(
          t({
            comment: 'Accessible name of a cost chip; text: the dollar figure the chip shows',
          })`Session cost ${text}`,
        );
  return { text, title, ariaLabel };
}

/**
 * The cost a card shows. A live card stream is the authority while it is live (its
 * `cost` is absent when the session has no usage source); otherwise the list item's
 * `cost` is the figure (the fallback, and the first load before the snapshot).
 */
export function cardCostFigure(
  stream: CardWatchState,
  listed: Pick<Session, 'cost'> | { cost?: SessionListCost | undefined } | undefined,
): SessionListCost | undefined {
  if (stream.status === 'live' && stream.card) return stream.card.cost;
  return listed?.cost;
}

/**
 * What the status row's stream reports: the whole summary on the snapshot, then the
 * changed top-level fields of each change (REST-Service/API.md § Session watch
 * streams, `level=detail`). Each field a change names replaces that field whole.
 */
export interface UsageSummaryHandlers {
  onSnapshot: (summary: SessionUsageSummary) => void;
  onChange: (fields: Partial<SessionUsageSummary>) => void;
  /** The connection broke; `closed` when the browser gave up. */
  onError?: (closed: boolean) => void;
}

/**
 * Adapts a `level=detail` stream to the status row's usage-summary handlers. The
 * snapshot's `summary` is the whole state; a change's `summary` names the fields
 * that changed. Frames without a `summary` (a card-only change) are not the status
 * row's concern and are dropped.
 */
export function detailWatchHandlers(handlers: UsageSummaryHandlers): SessionWatchHandlers {
  return {
    onSnapshot: frame => {
      const summary = (frame as SessionWatchDetailFrame).summary;
      if (summary) handlers.onSnapshot(summary as SessionUsageSummary);
    },
    onChange: frame => {
      const fields = (frame as SessionWatchDetailFrame).summary;
      if (fields) handlers.onChange(fields);
    },
    ...(handlers.onError ? { onError: handlers.onError } : {}),
  };
}
