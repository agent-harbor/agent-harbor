/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Interactive Login Request ViewModel (Interactive-Login-Requests M3 — WebUI
 * blocked-bucket "LOGIN REQUIRED" card).
 *
 * The WebUI decider surface for a durable {@link LoginRequest}, the login analog
 * of {@link DomainApprovalVM}. It holds the current set of `pending` login
 * requests (each of which renders a LOGIN REQUIRED card whose body embeds the
 * request-scoped live login surface), and resolves each one either by observing
 * the backend advance it to a terminal state (`completed` / `expired` /
 * `withdrawn`) or by the user Cancelling — which transitions the request to
 * `withdrawn` via `POST /api/v1/login-requests/{id}/transition`.
 *
 * It mirrors the established pure-ViewModel pattern (see `domain-approval-vm.ts`
 * and `sudo-approval-vm.ts`): no framework imports, all state held privately and
 * surfaced via getters, async ops driven through injected service callbacks so
 * the VM is deterministically testable.
 *
 * Unlike the domain/sudo brokers, a login request is NOT dismissed the instant
 * the action fires. When the backend reports `completed` the card must render an
 * explicit "✓ Signed in" success state **in place** before resolving (the
 * regression fix for the 2026-07-15 empty-state-on-success observation), so the
 * VM keeps a completed request around (marked resolved) until the host removes
 * it, rather than dropping it immediately.
 *
 * The View layer maps the semantic status/error state to labels/colors/controls;
 * the VM stores only logical state.
 */

import type { LoginRequest, LoginStatus, TransitionLoginRequest } from '@agent-harbor/rest-client';

import { format, t } from '../l10n';

// =============================================================================
// Types
// =============================================================================

/** Whether a status is terminal (no further transition permitted). */
export function isTerminalLoginStatus(status: LoginStatus): boolean {
  return status === 'completed' || status === 'expired' || status === 'withdrawn';
}

/**
 * Per-request cancel-submission state machine.
 * - `idle`        Ready for input (surface live).
 * - `cancelling`  Withdraw transition POST in flight.
 * - `error`       Transition POST failed (card kept for retry).
 */
export type LoginCancelState = 'idle' | 'cancelling' | 'error';

/**
 * Async status refresher injected into the VM. Returns the current `pending`
 * (and just-`completed`, so the success state can render) login requests.
 */
export type LoginRequestFetcher = () => Promise<LoginRequest[]>;

/**
 * Async transition invoker injected into the VM. Returns the login request's new
 * status after the transition (the contract's `TransitionLoginResponse.status`).
 */
export type LoginRequestTransitioner = (
  requestId: string,
  request: TransitionLoginRequest,
) => Promise<LoginStatus>;

export interface LoginRequestVMConfig {
  /** Initial requests (the hook refreshes later via `setRequests`). */
  initialRequests?: LoginRequest[];
  /** Async fetcher for refreshing the request set. */
  fetchRequests?: LoginRequestFetcher;
  /** Async transitioner for Cancel (→ withdrawn). */
  transitionRequest?: LoginRequestTransitioner;
}

// =============================================================================
// Pure helpers (exported for unit testing / View reuse)
// =============================================================================

/**
 * Resolves the request-scoped noVNC web-client URL to embed for a `remoteView`
 * surface. Prefers an explicit `surface.webClientUrl` from the record; falls
 * back to the conventional same-origin `/novnc/{id}/` proxy path (M2). Returns
 * `undefined` for a `localDesktop` surface (which is a top-level-window
 * handoff, not an iframe).
 */
export function loginSurfaceEmbedUrl(request: LoginRequest): string | undefined {
  const surface = request.surface;
  if (surface && typeof surface === 'object') {
    if (surface.kind === 'localDesktop') return undefined;
    if (surface.webClientUrl) return surface.webClientUrl;
    // A remoteView surface without an explicit URL: use the request-scoped proxy.
    return defaultNovncPath(request.id);
  }
  // No structured surface descriptor (or opaque placeholder): the request-scoped
  // /novnc/ proxy is the canonical embed target for a RemoteView login.
  return defaultNovncPath(request.id);
}

/** The conventional request-scoped, same-origin noVNC proxy path (M2). */
export function defaultNovncPath(requestId: string): string {
  return `/novnc/${encodeURIComponent(requestId)}/vnc.html?autoconnect=1&resize=remote`;
}

/** Whether this request's surface is a local top-level-window handoff. */
export function isLocalDesktopSurface(request: LoginRequest): boolean {
  const surface = request.surface;
  return typeof surface === 'object' && surface?.kind === 'localDesktop';
}

// =============================================================================
// ViewModel
// =============================================================================

export class LoginRequestVM {
  private _requests: LoginRequest[];
  private readonly _fetcher: LoginRequestFetcher | undefined;
  private readonly _transitioner: LoginRequestTransitioner | undefined;

  /** Per-request cancel-submission state, keyed by request id. */
  private readonly _states = new Map<string, LoginCancelState>();
  /** Per-request last cancel error, keyed by request id. */
  private readonly _errors = new Map<string, string>();

  constructor(config: LoginRequestVMConfig = {}) {
    this._requests = config.initialRequests ? [...config.initialRequests] : [];
    this._fetcher = config.fetchRequests;
    this._transitioner = config.transitionRequest;
  }

  // ---------------------------------------------------------------------------
  // Request set
  // ---------------------------------------------------------------------------

  /**
   * All surfaced requests (a copy). Sorted with the still-`pending` requests
   * first, then completed/terminal ones (which render their success state until
   * the host removes them).
   */
  get requests(): LoginRequest[] {
    return [...this._requests].sort((a, b) => sortRank(a) - sortRank(b));
  }

  /** Count of requests still `pending` (surface alive, requester blocked). */
  get pendingCount(): number {
    return this._requests.filter(r => r.status === 'pending').length;
  }

  /** Whether there is at least one request to surface (pending or a card
   * still showing its terminal success/error state). */
  get hasPending(): boolean {
    return this._requests.length > 0;
  }

  /**
   * Replaces the surfaced set from a fresh fetch. Preserves in-flight cancel
   * state for requests that are still present. A request that transitioned to
   * `withdrawn` or `expired` and is no longer returned is dropped; a `completed`
   * one is retained if the fetcher keeps returning it (so the success state can
   * render) and dropped once the fetcher stops.
   */
  setRequests(requests: LoginRequest[]): void {
    this._requests = [...requests];
    const live = new Set(requests.map(r => r.id));
    for (const id of [...this._states.keys()]) {
      if (!live.has(id)) this._states.delete(id);
    }
    for (const id of [...this._errors.keys()]) {
      if (!live.has(id)) this._errors.delete(id);
    }
  }

  /**
   * Refreshes the request set from the injected fetcher. No-op when no fetcher
   * was configured. Returns the refreshed list.
   */
  async refresh(): Promise<LoginRequest[]> {
    if (!this._fetcher) return this.requests;
    const items = await this._fetcher();
    this.setRequests(items);
    return this.requests;
  }

  // ---------------------------------------------------------------------------
  // Per-request lookups
  // ---------------------------------------------------------------------------

  getRequest(requestId: string): LoginRequest | undefined {
    return this._requests.find(r => r.id === requestId);
  }

  getStatus(requestId: string): LoginStatus | undefined {
    return this.getRequest(requestId)?.status;
  }

  isCompleted(requestId: string): boolean {
    return this.getStatus(requestId) === 'completed';
  }

  isPending(requestId: string): boolean {
    return this.getStatus(requestId) === 'pending';
  }

  /**
   * The inline carry/verification error surfaced on a request while it stays
   * `pending` (login succeeded in the surface but the automation profile has not
   * confirmed), OR the last cancel-transition error. Absent when neither
   * occurred.
   */
  getError(requestId: string): string | undefined {
    return this._errors.get(requestId) ?? this.getRequest(requestId)?.error;
  }

  getCancelState(requestId: string): LoginCancelState {
    return this._states.get(requestId) ?? 'idle';
  }

  isCancelling(requestId: string): boolean {
    return this.getCancelState(requestId) === 'cancelling';
  }

  /**
   * Whether Cancel can currently be submitted: the request must be present, be
   * `pending`, and not already have a transition in flight.
   */
  canCancel(requestId: string): boolean {
    const request = this.getRequest(requestId);
    if (!request) return false;
    if (request.status !== 'pending') return false;
    if (this.isCancelling(requestId)) return false;
    return true;
  }

  // ---------------------------------------------------------------------------
  // Cancel (→ withdrawn)
  // ---------------------------------------------------------------------------

  /**
   * Cancels a pending login request, transitioning it to `withdrawn`, which
   * tears down the owned surface backend-side. On success the request is removed
   * from the surfaced set (the card is gone). On failure the state becomes
   * `error` and the card is kept for retry. Returns `true` when the backend
   * accepted the withdrawal.
   */
  async cancel(requestId: string): Promise<boolean> {
    const request = this.getRequest(requestId);
    if (!request) return false;
    if (!this.canCancel(requestId)) return false;
    if (!this._transitioner) {
      this._states.set(requestId, 'error');
      // Shown on the card as the cancel error, so it is localized.
      this._errors.set(requestId, format(t`No login-request transitioner configured`));
      return false;
    }

    this._states.set(requestId, 'cancelling');
    this._errors.delete(requestId);
    try {
      const status = await this._transitioner(requestId, { status: 'withdrawn' });
      // Withdrawn (or already-terminal): drop the card.
      this._requests = this._requests.filter(r => r.id !== requestId);
      this._states.delete(requestId);
      this._errors.delete(requestId);
      return status === 'withdrawn';
    } catch (err) {
      this._states.set(requestId, 'error');
      this._errors.set(requestId, err instanceof Error ? err.message : String(err));
      return false;
    }
  }

  /**
   * Removes a request from the surfaced set (e.g. after the success state has
   * been shown and the card resolves / the modal advances).
   */
  dismiss(requestId: string): void {
    this._requests = this._requests.filter(r => r.id !== requestId);
    this._states.delete(requestId);
    this._errors.delete(requestId);
  }
}

/** Sort rank: pending first (0), then non-pending terminal cards (1). */
function sortRank(request: LoginRequest): number {
  return request.status === 'pending' ? 0 : 1;
}
