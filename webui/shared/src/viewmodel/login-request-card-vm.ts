/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Login-Request Card ViewModel
 *
 * Pure presentation model for the "LOGIN REQUIRED" blocked-bucket card in the
 * Input-Required inbox (Interactive-Login-Requests M3). A card is derived from a
 * `login_required` session event (raised when a durable `LoginRequest` enters
 * `Pending`) and:
 *
 * - buckets into `blocked`, sorted **ahead of** async feedback / agent
 *   questions (a missing login blocks the requester harder than a feedback ask);
 * - embeds the request-scoped live surface — a same-origin `/novnc/<id>/`
 *   iframe for a `RemoteView` surface, or a top-level window handoff for a
 *   `LocalDesktop` surface;
 * - carries a blocked visual treatment (pulsing amber/red);
 * - exposes a Cancel action that withdraws the request
 *   (`POST /api/v1/login-requests/<id>/withdraw`).
 *
 * The card resolves when the request completes (or is withdrawn/expired), at
 * which point the modal advances and the surface is torn down server-side.
 */

import type { SessionEvent } from '../api.js';

/** Where the login surface is presented for a request. */
export type LoginSurfaceKind = 'remote_view' | 'local_desktop';

/** Terminal outcomes that resolve (dismiss) a login card. */
export type LoginRequestResolution = 'completed' | 'withdrawn' | 'expired';

/** The blocked-bucket visual treatment for a login card. */
export interface LoginCardVisualTreatment {
  /** Login cards always pulse to draw attention. */
  pulsing: true;
  /** Amber while fresh; escalates to red once it has been blocking a while. */
  color: 'amber' | 'red';
}

/** A rendered LOGIN REQUIRED card. */
export interface LoginRequiredCard {
  kind: 'login_required';
  /** The owning `LoginRequest` id (registry + REST key). */
  requestId: string;
  /** Provider/service (e.g. `chatgpt`). */
  provider: string;
  /** Card title, e.g. `LOGIN REQUIRED — chatgpt`. */
  title: string;
  /** Always the blocked bucket. */
  bucket: 'blocked';
  /** Where the surface is presented. */
  surfaceKind: LoginSurfaceKind;
  /**
   * Same-origin, request-scoped embed URL for a `RemoteView` surface — the
   * `/novnc/<id>/` proxied noVNC client. `undefined` for `LocalDesktop`
   * (handed off to a top-level window instead).
   */
  embedUrl?: string;
  /** True for a `LocalDesktop` surface: the viewer opens a top-level window. */
  windowHandoff: boolean;
  /** Blocked visual treatment. */
  visualTreatment: LoginCardVisualTreatment;
  /** Whether the card has been resolved (request reached a terminal state). */
  resolved: boolean;
}

/** A REST call descriptor (method + path) the host issues. */
export interface RestCallDescriptor {
  method: 'POST';
  path: string;
}

/**
 * Blocked-bucket sub-priority: lower sorts first. A `login_required` card sorts
 * ahead of an `agent_question`, which sorts ahead of async `feedback_request`.
 */
export function blockedCardPriority(eventType: string): number {
  switch (eventType) {
    case 'login_required':
      return 0;
    case 'agent_question':
    case 'permission_request':
      return 1;
    case 'feedback_request':
    case 'input_required':
      return 2;
    default:
      return 3;
  }
}

/** Whether a session event is a login-required event. */
export function isLoginRequiredEvent(event: SessionEvent): boolean {
  return (event as unknown as Record<string, unknown>)['type'] === 'login_required';
}

function readField(event: SessionEvent, ...keys: string[]): string | undefined {
  const record = event as unknown as Record<string, unknown>;
  for (const key of keys) {
    const value = record[key];
    if (typeof value === 'string' && value.length > 0) {
      return value;
    }
  }
  return undefined;
}

/**
 * The same-origin, request-scoped noVNC embed URL for a login surface.
 *
 * Scoping the proxy path by request id (`/novnc/<id>/…`) is what lets the
 * server authorize each surface to its owning request (M5) rather than exposing
 * one global remote view. The VNC WebSocket path is likewise scoped so the
 * proxy can route it to the right per-request upstream.
 */
export function loginSurfaceEmbedUrl(requestId: string): string {
  const id = encodeURIComponent(requestId);
  return `/novnc/${id}/vnc.html?path=novnc/${id}/websockify&autoconnect=1&resize=remote`;
}

/**
 * Build a LOGIN REQUIRED card from a `login_required` session event.
 *
 * Returns `undefined` when the event is not a login-required event or lacks a
 * request id.
 */
export function buildLoginRequiredCard(event: SessionEvent): LoginRequiredCard | undefined {
  if (!isLoginRequiredEvent(event)) {
    return undefined;
  }
  const requestId = readField(event, 'requestId', 'request_id', 'request');
  if (!requestId) {
    return undefined;
  }
  const provider = readField(event, 'provider') ?? 'unknown';
  const surfaceRaw = readField(event, 'surface', 'surfaceKind', 'surface_kind');
  const surfaceKind: LoginSurfaceKind =
    surfaceRaw === 'local_desktop' || surfaceRaw === 'localDesktop'
      ? 'local_desktop'
      : 'remote_view';

  const windowHandoff = surfaceKind === 'local_desktop';
  return {
    kind: 'login_required',
    requestId,
    provider,
    title: `LOGIN REQUIRED — ${provider}`,
    bucket: 'blocked',
    surfaceKind,
    embedUrl: windowHandoff ? undefined : loginSurfaceEmbedUrl(requestId),
    windowHandoff,
    visualTreatment: { pulsing: true, color: 'amber' },
    resolved: false,
  };
}

/**
 * The REST call that Cancel issues: withdraw the request, which transitions it
 * `Pending → Withdrawn` and tears down the surface server-side.
 */
export function loginCardCancelAction(card: LoginRequiredCard): RestCallDescriptor {
  return {
    method: 'POST',
    path: `/api/v1/login-requests/${encodeURIComponent(card.requestId)}/withdraw`,
  };
}

/**
 * Resolve a card in response to a terminal transition (completion, withdrawal,
 * or expiry). Returns a new resolved card; the caller drops resolved cards from
 * the blocked bucket so the inbox modal advances.
 */
export function resolveLoginCard(
  card: LoginRequiredCard,
  _resolution: LoginRequestResolution,
): LoginRequiredCard {
  return { ...card, resolved: true };
}
