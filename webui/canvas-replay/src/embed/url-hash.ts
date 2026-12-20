/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Bidirectional URL-hash deep-link parser & serializer for standalone static
 * embeds and Agent Harbor WebUI `/replay/canvas` (`ICSR-AREQ10`):
 *   `#t=<ms>&session=<id>&layout=<mode>&zoom=<z>&x=<x>&y=<y>`
 */

import type { TimeRange } from '../codec/manifest';
import { clampZoom } from '../engine/camera';
import { ALL_LAYOUT_MODES, type LayoutMode } from '../layout/index';

export interface ReplayHashState {
  /** Replay timestamp in ms (elapsed ms from `start_ms`, or absolute epoch ms when within range). */
  t?: number;
  /** Focused / inspected session ID. */
  session?: string;
  /** Spatial layout mode (`milestone_cluster` | `host_grid` | `hierarchy_tree` | `timeline_spiral`). */
  layout?: LayoutMode;
  /** Camera zoom in `[0.05, 4.0]`. */
  zoom?: number;
  /** Camera world center X. */
  x?: number;
  /** Camera world center Y. */
  y?: number;
}

const VALID_LAYOUT_SET = new Set<string>(ALL_LAYOUT_MODES);

function parseFiniteNumber(raw: string | null): number | undefined {
  if (raw === null || raw.trim() === '') return undefined;
  const num = Number(raw);
  return Number.isFinite(num) ? num : undefined;
}

/**
 * Parse a URL hash string (with or without leading `#`) into a validated
 * `ReplayHashState`. Unknown or malformed parameters are ignored safely.
 */
export function parseReplayHash(hash: string): ReplayHashState {
  const cleaned = hash.startsWith('#') ? hash.slice(1) : hash;
  if (cleaned.trim().length === 0) return {};

  const params = new URLSearchParams(cleaned);
  const state: ReplayHashState = {};

  const t = parseFiniteNumber(params.get('t'));
  if (t !== undefined && t >= 0) {
    state.t = t;
  }

  const session = params.get('session')?.trim();
  if (session && session.length > 0) {
    state.session = session;
  }

  const layout = params.get('layout')?.trim();
  if (layout && VALID_LAYOUT_SET.has(layout)) {
    state.layout = layout as LayoutMode;
  }

  const zoom = parseFiniteNumber(params.get('zoom'));
  if (zoom !== undefined && zoom > 0) {
    state.zoom = clampZoom(zoom);
  }

  const x = parseFiniteNumber(params.get('x'));
  if (x !== undefined) {
    state.x = x;
  }

  const y = parseFiniteNumber(params.get('y'));
  if (y !== undefined) {
    state.y = y;
  }

  return state;
}

function formatCompactFloat(value: number, decimals: number): string {
  const fixed = value.toFixed(decimals);
  return fixed.replace(/\.?0+$/, '') || '0';
}

/**
 * Serialize a `ReplayHashState` into a canonical `#t=...&session=...&layout=...&zoom=...&x=...&y=...`
 * hash string (empty string if no fields are set).
 */
export function serializeReplayHash(state: ReplayHashState): string {
  const params = new URLSearchParams();

  if (state.t !== undefined && Number.isFinite(state.t)) {
    params.set('t', String(Math.max(0, Math.round(state.t))));
  }
  if (state.session && state.session.trim().length > 0) {
    params.set('session', state.session.trim());
  }
  if (state.layout && VALID_LAYOUT_SET.has(state.layout)) {
    params.set('layout', state.layout);
  }
  if (state.zoom !== undefined && Number.isFinite(state.zoom)) {
    params.set('zoom', formatCompactFloat(clampZoom(state.zoom), 3));
  }
  if (state.x !== undefined && Number.isFinite(state.x)) {
    params.set('x', formatCompactFloat(state.x, 1));
  }
  if (state.y !== undefined && Number.isFinite(state.y)) {
    params.set('y', formatCompactFloat(state.y, 1));
  }

  const encoded = params.toString();
  return encoded.length > 0 ? `#${encoded}` : '';
}

/**
 * Resolve a hash `t` value against `timeRange`.
 * Accepts both elapsed ms from `start_ms` (e.g. `#t=142500`) and absolute
 * epoch ms (e.g. `#t=1797300142500`).
 */
export function resolveHashTimeMs(t: number, timeRange: TimeRange): number {
  if (!Number.isFinite(t)) return timeRange.start_ms;
  if (t >= timeRange.start_ms && t <= timeRange.end_ms) {
    return t;
  }
  if (t >= 0 && t <= timeRange.duration_ms) {
    return timeRange.start_ms + t;
  }
  if (t > timeRange.end_ms) {
    return timeRange.end_ms;
  }
  return timeRange.start_ms;
}

/**
 * Convert a global epoch timestamp to the canonical elapsed-ms `t` stored in
 * URL hashes.
 */
export function globalTimeToHashT(globalTimeMs: number, timeRange: TimeRange): number {
  return Math.max(0, Math.round(globalTimeMs - timeRange.start_ms));
}

export interface StaticQueryParams {
  manifestUrl?: string;
  ahrcUrl?: string;
  choreographyUrl?: string;
  layout?: LayoutMode;
  autoplay?: boolean;
  loop?: boolean;
  renderer?: 'webgl2' | 'canvas2d';
  allowDownloadAhr?: boolean;
}

/**
 * Parse static embed URL query parameters (`?manifest=...&ahrc=...&choreography=...`).
 */
export function parseStaticQueryParams(search: string): StaticQueryParams {
  const params = new URLSearchParams(search.startsWith('?') ? search.slice(1) : search);
  const out: StaticQueryParams = {};

  const bundleParam = params.get('bundle')?.trim();
  const manifestParam = params.get('manifest')?.trim();
  const ahrcParam = params.get('ahrc')?.trim();

  if (ahrcParam) {
    out.ahrcUrl = ahrcParam;
  } else if (manifestParam) {
    if (manifestParam.split(/[?#]/, 1)[0]?.toLowerCase().endsWith('.ahrc')) {
      out.ahrcUrl = manifestParam;
    } else {
      out.manifestUrl = manifestParam;
    }
  } else if (bundleParam) {
    if (bundleParam.split(/[?#]/, 1)[0]?.toLowerCase().endsWith('.ahrc')) {
      out.ahrcUrl = bundleParam;
    } else {
      out.manifestUrl = bundleParam;
    }
  }

  const choreography = params.get('choreography')?.trim();
  if (choreography) {
    out.choreographyUrl = choreography;
  }

  const layout = params.get('layout')?.trim();
  if (layout && VALID_LAYOUT_SET.has(layout)) {
    out.layout = layout as LayoutMode;
  }

  const autoplay = params.get('autoplay');
  if (autoplay === '1' || autoplay === 'true') out.autoplay = true;
  else if (autoplay === '0' || autoplay === 'false') out.autoplay = false;

  const loop = params.get('loop');
  if (loop === '1' || loop === 'true') out.loop = true;
  else if (loop === '0' || loop === 'false') out.loop = false;

  const renderer = params.get('renderer')?.trim();
  if (renderer === 'canvas2d' || renderer === 'webgl2') {
    out.renderer = renderer;
  }

  const allowDownload = params.get('allowDownloadAhr');
  if (allowDownload === '1' || allowDownload === 'true') out.allowDownloadAhr = true;
  else if (allowDownload === '0' || allowDownload === 'false') out.allowDownloadAhr = false;

  return out;
}
