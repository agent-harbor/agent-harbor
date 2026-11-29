// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The host side of a Host→Core request answered by one Core→Host line: the
 * `sessions/query` → `sessions/result` round-trip (protocol 1.3) and the
 * `intent/run` → `intent/result` one (protocol 1.5, specs/Intents.md §
 * Capabilities, "Using").
 *
 * Each request gets a request id the core echoes; an answer is accepted only
 * for a pending request of the same tenant and plugin, so a line for another
 * tenant (or a replayed id) can never settle a worker's promise. A request the
 * core does not answer in time resolves with the timeout answer (a core of an
 * older minor drops the method as unknown).
 *
 * Pure bookkeeping plus one `emit` callback: no stdio of its own, so the
 * round-trip is tested without a child process.
 */

/** A pending request's identity: who asked, for whom. */
export interface RoundTripRequest {
  pluginId: string;
  tenant: string;
}

/** One inbound Core→Host line as the host reads it. */
export interface RoundTripLine {
  params?: Record<string, unknown>;
  tenant?: string;
}

/** What one kind of round-trip needs to know. */
export interface RoundTripSpec<Req extends RoundTripRequest, Ans> {
  /** The Host→Core method (`sessions/query`, `intent/run`). */
  requestMethod: string;
  /** The Core→Host method, for log lines (`sessions/result`, `intent/result`). */
  resultMethod: string;
  /** The request's params besides `requestId` and `plugin`. */
  params(request: Req): Record<string, unknown>;
  /** The answer a result line's params carry. */
  answerOf(params: Record<string, unknown>): Ans;
  /** The answer when the core does not reply within `timeoutMs`. */
  timeoutAnswer(timeoutMs: number): Ans;
}

/** Where a round-trip writes its request lines and its log. */
export interface RoundTripIo {
  emit(
    method: string,
    params: Record<string, unknown>,
    routing: { scope: 'tenant'; tenant: string },
  ): void;
  logErr(message: string): void;
}

/** One kind of Host→Core request and its pending answers. */
export class CoreRoundTrip<Req extends RoundTripRequest, Ans> {
  private seq = 0;
  private readonly pending = new Map<
    string,
    { tenant: string; plugin: string; resolve: (a: Ans) => void; timer: NodeJS.Timeout }
  >();

  constructor(
    private readonly spec: RoundTripSpec<Req, Ans>,
    private readonly io: RoundTripIo,
    private readonly timeoutMs: number,
  ) {}

  /** Ask the core (one line) and wait for its answer or the timeout. */
  ask(request: Req): Promise<Ans> {
    this.seq += 1;
    const requestId = `${request.pluginId}:${request.tenant}:${this.seq}`;
    return new Promise<Ans>(resolve => {
      const timer = setTimeout(() => {
        this.pending.delete(requestId);
        resolve(this.spec.timeoutAnswer(this.timeoutMs));
      }, this.timeoutMs);
      timer.unref();
      this.pending.set(requestId, {
        tenant: request.tenant,
        plugin: request.pluginId,
        resolve,
        timer,
      });
      this.io.emit(
        this.spec.requestMethod,
        { requestId, plugin: request.pluginId, ...this.spec.params(request) },
        { scope: 'tenant', tenant: request.tenant },
      );
    });
  }

  /** Apply an inbound result line. */
  answer(msg: RoundTripLine): void {
    const p = msg.params;
    const requestId = p && typeof p['requestId'] === 'string' ? p['requestId'] : undefined;
    const waiting = requestId !== undefined ? this.pending.get(requestId) : undefined;
    if (!p || !requestId || !waiting) {
      this.io.logErr(
        `${this.spec.resultMethod} for no pending request (${String(requestId)}); dropped`,
      );
      return;
    }
    const routed = typeof msg.tenant === 'string' ? msg.tenant : undefined;
    if ((routed !== undefined && routed !== waiting.tenant) || p['plugin'] !== waiting.plugin) {
      this.io.logErr(`${this.spec.resultMethod} ${requestId}: tenant or plugin mismatch; dropped`);
      return;
    }
    this.pending.delete(requestId);
    clearTimeout(waiting.timer);
    waiting.resolve(this.spec.answerOf(p));
  }

  /** How many requests wait for an answer (for tests). */
  get waiting(): number {
    return this.pending.size;
  }
}
