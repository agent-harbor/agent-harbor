/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Declarative Camera & Time-Warp Choreography DSL (`choreography.json` / `.yaml`,
 * schema v1) matching `specs/Infinite-Canvas-Session-Replay.md` §6.2 and
 * `ICSR-AREQ8`:
 *   - Strict JSON & YAML parser + validator with field/line diagnostics
 *   - Exact analytic monotonic time-warp speed integral (`videoTimeS ↔ replayMs`
 *     and `videoTimeMs ↔ globalTimeMs` bijective lookup)
 *   - Exact `time_anchors[]` segment-scaling lock (`< 1 ms` precision, typically `< 1e-9 ms`)
 *   - Keyframed semantic camera targets (`fit_all`, `fit_active`, `fit_milestone`,
 *     `focus_cluster`, `focus_session`, explicit `(x, y, zoom)`) interpolated via
 *     van Wijk & Nuij optimal logarithmic zoom-pan paths
 *   - Lower-third milestone captions & HUD directives
 */

import type { ReplayManifest } from '../codec/manifest';
import {
  DEFAULT_VAN_WIJK_RHO,
  clampZoom,
  computeVanWijkNuijPath,
  evaluateVanWijkNuijPath,
  type CameraPose,
  type WorldRect,
} from '../engine/camera';
import type { EndedMode } from '../engine/lifecycle';
import type { CanvasReplayScene } from '../engine/scene';
import { YamlSyntaxError, parseYamlSubset } from './yaml';

export type TimeWarpEasing = 'linear' | 'smoothstep' | 'ease_in_out_cubic' | 'ease_in_out_expo';

export type ChoreographyLayoutMode =
  | 'milestone_cluster'
  | 'host_grid'
  | 'hierarchy_tree'
  | 'timeline_spiral';

export const VALID_TIME_WARP_EASINGS = new Set<string>([
  'linear',
  'smoothstep',
  'ease_in_out_cubic',
  'ease_in_out_expo',
]);

export const VALID_LAYOUT_MODES = new Set<string>([
  'milestone_cluster',
  'host_grid',
  'hierarchy_tree',
  'timeline_spiral',
]);

export const MAX_ANCHOR_SCALE_FACTOR = 5000;
export const DEFAULT_CHOREOGRAPHY_FPS = 60;
export const DEFAULT_CAPTION_FADE_S = 0.25;

export interface TimeWarpKeyframe {
  readonly at_s: number;
  readonly speed: number;
  readonly ease: TimeWarpEasing;
}

export interface TimeAnchor {
  readonly at_s: number;
  readonly replay_ms: number;
  readonly label?: string;
}

export type CameraTarget =
  | { readonly kind: 'fit_all'; readonly padding?: number }
  | { readonly kind: 'fit_active'; readonly padding?: number }
  | { readonly kind: 'fit_milestone'; readonly milestone: string; readonly padding?: number }
  | { readonly kind: 'focus_cluster'; readonly cluster: string; readonly padding?: number }
  | {
      readonly kind: 'focus_session';
      readonly session_id: string;
      readonly zoom?: number;
      readonly padding?: number;
    }
  | { readonly kind: 'pose'; readonly x: number; readonly y: number; readonly zoom: number };

export interface CameraKeyframe {
  readonly at_s: number;
  readonly target: CameraTarget;
  readonly ease: TimeWarpEasing;
  readonly spotlight_dim: number;
  readonly rho?: number;
}

export interface CaptionMarker {
  readonly start_s: number;
  readonly end_s: number;
  readonly title: string;
  readonly subtitle?: string;
  readonly badge?: string;
  readonly milestone?: string;
}

export interface HudConfig {
  readonly show_clock: boolean;
  readonly show_speed_badge: boolean;
  readonly show_fleet_counters: boolean;
  readonly show_scrubber: boolean;
}

export interface ChoreographyDocument {
  readonly schema_version: 1;
  readonly title: string;
  readonly duration_s: number;
  readonly fps: number;
  readonly initial_layout?: ChoreographyLayoutMode;
  readonly ended_mode?: EndedMode;
  readonly linger_presentation_s?: number;
  readonly start_replay_ms?: number;
  readonly time_warp: readonly TimeWarpKeyframe[];
  readonly time_anchors: readonly TimeAnchor[];
  readonly camera: readonly CameraKeyframe[];
  readonly captions: readonly CaptionMarker[];
  readonly hud: HudConfig;
}

export interface ChoreographyDiagnostic {
  readonly path: string;
  readonly message: string;
  readonly line?: number;
}

export class ChoreographyValidationError extends Error {
  readonly diagnostics: readonly ChoreographyDiagnostic[];

  constructor(diagnostics: readonly ChoreographyDiagnostic[]) {
    const summary = diagnostics
      .map(d => `${d.line !== undefined ? `line ${d.line} ` : ''}${d.path}: ${d.message}`)
      .join('; ');
    super(`Invalid choreography: ${summary}`);
    this.name = 'ChoreographyValidationError';
    this.diagnostics = diagnostics;
  }
}

export interface ActiveCaptionState {
  readonly marker: CaptionMarker;
  /** Deterministic opacity in `[0, 1]` with smoothstep fade-in/fade-out. */
  readonly opacity: number;
  /** Normalized progress within `[start_s, end_s]`. */
  readonly progress: number;
}

export interface CameraTargetResolver {
  readonly viewportWidth: number;
  resolveTarget(target: CameraTarget, globalTimeMs: number): CameraPose;
}

export interface ChoreographyFrameDirective {
  readonly videoTimeS: number;
  readonly videoTimeMs: number;
  readonly globalTimeMs: number;
  readonly replayMs: number;
  readonly speed: number;
  readonly cameraPose: CameraPose | null;
  readonly spotlightDim: number;
  readonly focusedSessionId: string | null;
  readonly activeCaptions: readonly ActiveCaptionState[];
  readonly hud: HudConfig;
}

// ---------------------------------------------------------------------------
// Exact Easing Functions & Closed-Form Analytical Antiderivatives
// ---------------------------------------------------------------------------

const POW2_NEG10 = 1 / 1024;
const EXPO_NORM = 1 / (1 - POW2_NEG10); // 1024 / 1023 so E(0)=0, E(0+)=0, E(1-)=1, E(1)=1
const INV_20_LN2 = 1 / (20 * Math.LN2);
const EXPO_HALF_INTEGRAL = 0.5 * EXPO_NORM * ((1 - POW2_NEG10) * INV_20_LN2 - 0.5 * POW2_NEG10);

/** Evaluate easing `E(u) ∈ [0, 1]` for normalized progress `u ∈ [0, 1]`. */
export function evaluateEasing(ease: TimeWarpEasing, u: number): number {
  const c = Math.min(1, Math.max(0, u));
  if (c <= 0) return 0;
  if (c >= 1) return 1;

  switch (ease) {
    case 'linear':
      return c;
    case 'smoothstep':
      return c * c * (3 - 2 * c);
    case 'ease_in_out_cubic':
      return c < 0.5 ? 4 * c * c * c : 1 - 4 * Math.pow(1 - c, 3);
    case 'ease_in_out_expo':
      return c < 0.5
        ? 0.5 * EXPO_NORM * (Math.pow(2, 20 * c - 10) - POW2_NEG10)
        : 1 - 0.5 * EXPO_NORM * (Math.pow(2, 10 - 20 * c) - POW2_NEG10);
  }
}

/**
 * Exact closed-form analytical antiderivative `F_E(u) = ∫_0^u E(v) dv` for
 * every supported easing (`F_E(0) = 0`, `F_E(1) = 0.5`, exact to IEEE-754
 * double precision).
 */
export function integrateEasing(ease: TimeWarpEasing, u: number): number {
  const c = Math.min(1, Math.max(0, u));
  if (c <= 0) return 0;
  if (c >= 1) return 0.5;

  switch (ease) {
    case 'linear':
      return 0.5 * c * c;
    case 'smoothstep': {
      const c3 = c * c * c;
      return c3 - 0.5 * c3 * c;
    }
    case 'ease_in_out_cubic':
      if (c < 0.5) {
        const c2 = c * c;
        return c2 * c2;
      } else {
        const omt = 1 - c;
        const omt2 = omt * omt;
        return c - 0.5 + omt2 * omt2;
      }
    case 'ease_in_out_expo':
      if (c < 0.5) {
        return (
          0.5 * EXPO_NORM * ((Math.pow(2, 20 * c - 10) - POW2_NEG10) * INV_20_LN2 - POW2_NEG10 * c)
        );
      } else {
        const dt = c - 0.5;
        return (
          EXPO_HALF_INTEGRAL +
          dt +
          0.5 * EXPO_NORM * ((Math.pow(2, 10 - 20 * c) - 1) * INV_20_LN2 + POW2_NEG10 * dt)
        );
      }
  }
}

// ---------------------------------------------------------------------------
// Parser & Validator (`choreography.json` / `.yaml`, Schema v1)
// ---------------------------------------------------------------------------

function isRecord(val: unknown): val is Record<string, unknown> {
  return typeof val === 'object' && val !== null && !Array.isArray(val);
}

function readFiniteNumber(
  obj: Record<string, unknown>,
  key: string,
  path: string,
  diags: ChoreographyDiagnostic[],
): number | null {
  const raw = obj[key];
  if (typeof raw !== 'number' || !Number.isFinite(raw)) {
    diags.push({ path: `${path}.${key}`, message: 'expected finite number' });
    return null;
  }
  return raw;
}

function readOptionalFiniteNumber(
  obj: Record<string, unknown>,
  key: string,
  path: string,
  diags: ChoreographyDiagnostic[],
): number | undefined {
  const raw = obj[key];
  if (raw === undefined || raw === null) return undefined;
  if (typeof raw !== 'number' || !Number.isFinite(raw)) {
    diags.push({ path: `${path}.${key}`, message: 'expected finite number' });
    return undefined;
  }
  return raw;
}

function readOptionalString(
  obj: Record<string, unknown>,
  key: string,
  path: string,
  diags: ChoreographyDiagnostic[],
): string | undefined {
  const raw = obj[key];
  if (raw === undefined || raw === null) return undefined;
  if (typeof raw !== 'string') {
    diags.push({ path: `${path}.${key}`, message: 'expected string' });
    return undefined;
  }
  return raw;
}

function readOptionalBoolean(
  obj: Record<string, unknown>,
  key: string,
  path: string,
  diags: ChoreographyDiagnostic[],
  defaultVal: boolean,
): boolean {
  const raw = obj[key];
  if (raw === undefined || raw === null) return defaultVal;
  if (typeof raw !== 'boolean') {
    diags.push({ path: `${path}.${key}`, message: 'expected boolean' });
    return defaultVal;
  }
  return raw;
}

function parseEasingField(
  raw: unknown,
  path: string,
  diags: ChoreographyDiagnostic[],
  defaultEase: TimeWarpEasing,
): TimeWarpEasing {
  if (raw === undefined || raw === null) return defaultEase;
  if (typeof raw !== 'string' || !VALID_TIME_WARP_EASINGS.has(raw)) {
    diags.push({
      path,
      message: `invalid easing '${String(raw)}'; expected one of ${Array.from(VALID_TIME_WARP_EASINGS).join(', ')}`,
    });
    return defaultEase;
  }
  return raw as TimeWarpEasing;
}

function parseCameraTarget(
  raw: unknown,
  path: string,
  diags: ChoreographyDiagnostic[],
): CameraTarget | null {
  if (!isRecord(raw)) {
    diags.push({ path, message: 'expected camera target object' });
    return null;
  }

  // Allow shorthand semantic forms from ICSR-AREQ8 (`{ fit_all: true }`, `{ focus_session: "id" }`,
  // `{ fit_milestone: "M1" }`, `{ focus_cluster: "M1" }`, `{ fit_active: true }`, `{ x, y, zoom }`)
  // as well as canonical `{ kind: "...", ... }` from §6.2.
  let kindRaw = raw['kind'];
  if (kindRaw === undefined) {
    if (raw['fit_all'] === true) {
      kindRaw = 'fit_all';
    } else if (raw['fit_active'] === true) {
      kindRaw = 'fit_active';
    } else if (typeof raw['fit_milestone'] === 'string') {
      kindRaw = 'fit_milestone';
    } else if (typeof raw['focus_cluster'] === 'string') {
      kindRaw = 'focus_cluster';
    } else if (typeof raw['focus_session'] === 'string') {
      kindRaw = 'focus_session';
    } else if (
      typeof raw['x'] === 'number' &&
      typeof raw['y'] === 'number' &&
      typeof raw['zoom'] === 'number'
    ) {
      kindRaw = 'pose';
    }
  }

  if (typeof kindRaw !== 'string') {
    diags.push({ path: `${path}.kind`, message: 'missing or invalid camera target kind' });
    return null;
  }

  const padding = readOptionalFiniteNumber(raw, 'padding', path, diags);
  if (padding !== undefined && padding < 0) {
    diags.push({ path: `${path}.padding`, message: 'must be >= 0' });
  }

  switch (kindRaw) {
    case 'fit_all':
      return { kind: 'fit_all', ...(padding !== undefined ? { padding } : {}) };
    case 'fit_active':
      return { kind: 'fit_active', ...(padding !== undefined ? { padding } : {}) };
    case 'fit_milestone': {
      const milestone =
        typeof raw['milestone'] === 'string'
          ? raw['milestone']
          : typeof raw['fit_milestone'] === 'string'
            ? raw['fit_milestone']
            : null;
      if (!milestone || milestone.length === 0) {
        diags.push({ path: `${path}.milestone`, message: 'expected non-empty milestone string' });
        return null;
      }
      return {
        kind: 'fit_milestone',
        milestone,
        ...(padding !== undefined ? { padding } : {}),
      };
    }
    case 'focus_cluster': {
      const cluster =
        typeof raw['cluster'] === 'string'
          ? raw['cluster']
          : typeof raw['focus_cluster'] === 'string'
            ? raw['focus_cluster']
            : typeof raw['milestone'] === 'string'
              ? raw['milestone']
              : null;
      if (!cluster || cluster.length === 0) {
        diags.push({ path: `${path}.cluster`, message: 'expected non-empty cluster string' });
        return null;
      }
      return {
        kind: 'focus_cluster',
        cluster,
        ...(padding !== undefined ? { padding } : {}),
      };
    }
    case 'focus_session': {
      const sessionId =
        typeof raw['session_id'] === 'string'
          ? raw['session_id']
          : typeof raw['focus_session'] === 'string'
            ? raw['focus_session']
            : null;
      if (!sessionId || sessionId.length === 0) {
        diags.push({ path: `${path}.session_id`, message: 'expected non-empty session_id string' });
        return null;
      }
      const zoom = readOptionalFiniteNumber(raw, 'zoom', path, diags);
      if (zoom !== undefined && zoom <= 0) {
        diags.push({ path: `${path}.zoom`, message: 'must be > 0' });
      }
      return {
        kind: 'focus_session',
        session_id: sessionId,
        ...(zoom !== undefined ? { zoom } : {}),
        ...(padding !== undefined ? { padding } : {}),
      };
    }
    case 'pose':
    case 'explicit': {
      const x = readFiniteNumber(raw, 'x', path, diags);
      const y = readFiniteNumber(raw, 'y', path, diags);
      const zoom = readFiniteNumber(raw, 'zoom', path, diags);
      if (zoom !== null && zoom <= 0) {
        diags.push({ path: `${path}.zoom`, message: 'must be > 0' });
      }
      if (x === null || y === null || zoom === null) return null;
      return { kind: 'pose', x, y, zoom };
    }
    default:
      diags.push({
        path: `${path}.kind`,
        message: `unsupported camera target kind '${kindRaw}'`,
      });
      return null;
  }
}

export interface ParseChoreographyOptions {
  /** Optional manifest for cross-validating `session_id` and `milestone` references. */
  manifest?: ReplayManifest;
  /** Force `'json'` or `'yaml'`; defaults to auto-detect. */
  format?: 'json' | 'yaml';
}

/**
 * Parse and strictly validate a `choreography.json` or `choreography.yaml`
 * (schema v1) document. Throws `ChoreographyValidationError` with structured
 * field/line diagnostics on any schema or semantic violation.
 */
export function parseChoreography(
  input: string | unknown,
  options: ParseChoreographyOptions = {},
): ChoreographyDocument {
  let raw: unknown;
  if (typeof input === 'string') {
    const trimmed = input.trim();
    if (trimmed.length === 0) {
      throw new ChoreographyValidationError([{ path: '$', line: 1, message: 'empty document' }]);
    }
    if (options.format === 'json' || (options.format !== 'yaml' && trimmed.startsWith('{'))) {
      try {
        raw = JSON.parse(trimmed) as unknown;
      } catch (err) {
        if (options.format === 'json') {
          throw new ChoreographyValidationError([
            {
              path: '$',
              message: `invalid JSON: ${err instanceof Error ? err.message : String(err)}`,
            },
          ]);
        }
        try {
          raw = parseYamlSubset(trimmed);
        } catch (yamlErr) {
          throw new ChoreographyValidationError([
            {
              path: '$',
              ...(yamlErr instanceof YamlSyntaxError ? { line: yamlErr.line } : {}),
              message: yamlErr instanceof Error ? yamlErr.message : String(yamlErr),
            },
          ]);
        }
      }
    } else {
      try {
        raw = parseYamlSubset(trimmed);
      } catch (yamlErr) {
        throw new ChoreographyValidationError([
          {
            path: '$',
            ...(yamlErr instanceof YamlSyntaxError ? { line: yamlErr.line } : {}),
            message: yamlErr instanceof Error ? yamlErr.message : String(yamlErr),
          },
        ]);
      }
    }
  } else {
    raw = input;
  }

  return validateChoreography(raw, options.manifest);
}

/**
 * Strictly validate an already-parsed choreography object and optionally
 * cross-check session / milestone references against a `ReplayManifest`.
 */
export function validateChoreography(
  raw: unknown,
  manifest?: ReplayManifest,
): ChoreographyDocument {
  const diags: ChoreographyDiagnostic[] = [];

  if (!isRecord(raw)) {
    throw new ChoreographyValidationError([{ path: '$', message: 'expected root object' }]);
  }

  const schemaVersion = readFiniteNumber(raw, 'schema_version', '$', diags);
  if (schemaVersion !== null && schemaVersion !== 1) {
    diags.push({
      path: '$.schema_version',
      message: `unsupported schema_version ${schemaVersion}; expected 1`,
    });
  }

  const title = readOptionalString(raw, 'title', '$', diags) ?? '';
  const duration_s = readFiniteNumber(raw, 'duration_s', '$', diags);
  if (duration_s !== null && duration_s <= 0) {
    diags.push({ path: '$.duration_s', message: 'must be > 0' });
  }

  const fps = readOptionalFiniteNumber(raw, 'fps', '$', diags) ?? DEFAULT_CHOREOGRAPHY_FPS;
  if (fps <= 0) {
    diags.push({ path: '$.fps', message: 'must be > 0' });
  }

  const initialLayoutRaw = readOptionalString(raw, 'initial_layout', '$', diags);
  let initial_layout: ChoreographyLayoutMode | undefined;
  if (initialLayoutRaw !== undefined) {
    if (!VALID_LAYOUT_MODES.has(initialLayoutRaw)) {
      diags.push({
        path: '$.initial_layout',
        message: `invalid layout '${initialLayoutRaw}'; expected one of ${Array.from(VALID_LAYOUT_MODES).join(', ')}`,
      });
    } else {
      initial_layout = initialLayoutRaw as ChoreographyLayoutMode;
    }
  }

  const endedModeRaw = readOptionalString(raw, 'ended_mode', '$', diags);
  let ended_mode: EndedMode | undefined;
  if (endedModeRaw !== undefined) {
    if (endedModeRaw !== 'fade' && endedModeRaw !== 'tombstone') {
      diags.push({
        path: '$.ended_mode',
        message: `invalid ended_mode '${endedModeRaw}'; expected 'fade' or 'tombstone'`,
      });
    } else {
      ended_mode = endedModeRaw;
    }
  }

  const linger_presentation_s = readOptionalFiniteNumber(raw, 'linger_presentation_s', '$', diags);
  if (linger_presentation_s !== undefined && linger_presentation_s < 0) {
    diags.push({ path: '$.linger_presentation_s', message: 'must be >= 0' });
  }

  const start_replay_ms = readOptionalFiniteNumber(raw, 'start_replay_ms', '$', diags);

  // time_warp[]
  const timeWarpRaw = raw['time_warp'];
  const time_warp: TimeWarpKeyframe[] = [];
  if (!Array.isArray(timeWarpRaw) || timeWarpRaw.length === 0) {
    diags.push({ path: '$.time_warp', message: 'expected non-empty array of speed keyframes' });
  } else {
    let prevAtS = -Infinity;
    for (let i = 0; i < timeWarpRaw.length; i++) {
      const p = `$.time_warp[${i}]`;
      const item = timeWarpRaw[i];
      if (!isRecord(item)) {
        diags.push({ path: p, message: 'expected object' });
        continue;
      }
      const at_s = readFiniteNumber(item, 'at_s', p, diags);
      const speed = readFiniteNumber(item, 'speed', p, diags);
      const ease = parseEasingField(item['ease'], `${p}.ease`, diags, 'linear');

      if (at_s !== null) {
        if (at_s < 0) {
          diags.push({ path: `${p}.at_s`, message: 'must be >= 0' });
        }
        if (duration_s !== null && at_s > duration_s + 1e-9) {
          diags.push({
            path: `${p}.at_s`,
            message: `at_s (${at_s}) exceeds duration_s (${duration_s})`,
          });
        }
        if (at_s <= prevAtS) {
          diags.push({
            path: `${p}.at_s`,
            message: `must be strictly increasing (got ${at_s} <= ${prevAtS})`,
          });
        }
        prevAtS = at_s;
      }
      if (speed !== null && speed <= 0) {
        diags.push({ path: `${p}.speed`, message: 'must be strictly > 0' });
      }
      if (at_s !== null && speed !== null && speed > 0) {
        time_warp.push({ at_s, speed, ease });
      }
    }
  }

  // time_anchors[]
  const anchorsRaw = raw['time_anchors'];
  const time_anchors: TimeAnchor[] = [];
  if (anchorsRaw !== undefined && anchorsRaw !== null) {
    if (!Array.isArray(anchorsRaw)) {
      diags.push({ path: '$.time_anchors', message: 'expected array' });
    } else {
      let prevAtS = -Infinity;
      let prevReplayMs = start_replay_ms ?? -Infinity;
      for (let i = 0; i < anchorsRaw.length; i++) {
        const p = `$.time_anchors[${i}]`;
        const item = anchorsRaw[i];
        if (!isRecord(item)) {
          diags.push({ path: p, message: 'expected object' });
          continue;
        }
        const at_s = readFiniteNumber(item, 'at_s', p, diags);
        const replay_ms = readFiniteNumber(item, 'replay_ms', p, diags);
        const label = readOptionalString(item, 'label', p, diags);

        if (at_s !== null) {
          if (at_s < 0) {
            diags.push({ path: `${p}.at_s`, message: 'must be >= 0' });
          }
          if (duration_s !== null && at_s > duration_s + 1e-9) {
            diags.push({
              path: `${p}.at_s`,
              message: `at_s (${at_s}) exceeds duration_s (${duration_s})`,
            });
          }
          if (at_s <= prevAtS) {
            diags.push({
              path: `${p}.at_s`,
              message: `time_anchors at_s must be strictly increasing (got ${at_s} <= ${prevAtS})`,
            });
          }
          prevAtS = at_s;
        }
        if (replay_ms !== null) {
          if (at_s !== null && at_s === 0) {
            if (start_replay_ms !== undefined && Math.abs(replay_ms - start_replay_ms) > 1e-6) {
              diags.push({
                path: `${p}.replay_ms`,
                message: `anchor at at_s=0 (${replay_ms}) conflicts with start_replay_ms (${start_replay_ms})`,
              });
            }
          } else if (replay_ms <= prevReplayMs) {
            diags.push({
              path: `${p}.replay_ms`,
              message: `time_anchors replay_ms must be strictly increasing (got ${replay_ms} <= ${prevReplayMs})`,
            });
          }
          prevReplayMs = replay_ms;
        }

        if (at_s !== null && replay_ms !== null) {
          time_anchors.push({
            at_s,
            replay_ms,
            ...(label !== undefined ? { label } : {}),
          });
        }
      }
    }
  }

  // camera[]
  const cameraRaw = raw['camera'];
  const camera: CameraKeyframe[] = [];
  if (cameraRaw !== undefined && cameraRaw !== null) {
    if (!Array.isArray(cameraRaw)) {
      diags.push({ path: '$.camera', message: 'expected array' });
    } else {
      let prevAtS = -Infinity;
      for (let i = 0; i < cameraRaw.length; i++) {
        const p = `$.camera[${i}]`;
        const item = cameraRaw[i];
        if (!isRecord(item)) {
          diags.push({ path: p, message: 'expected object' });
          continue;
        }
        const at_s = readFiniteNumber(item, 'at_s', p, diags);
        const target = parseCameraTarget(item['target'], `${p}.target`, diags);
        const ease = parseEasingField(item['ease'], `${p}.ease`, diags, 'ease_in_out_cubic');
        const spotlight_dim = readOptionalFiniteNumber(item, 'spotlight_dim', p, diags) ?? 1.0;
        const rho = readOptionalFiniteNumber(item, 'rho', p, diags);

        if (at_s !== null) {
          if (at_s < 0) {
            diags.push({ path: `${p}.at_s`, message: 'must be >= 0' });
          }
          if (duration_s !== null && at_s > duration_s + 1e-9) {
            diags.push({
              path: `${p}.at_s`,
              message: `at_s (${at_s}) exceeds duration_s (${duration_s})`,
            });
          }
          if (at_s <= prevAtS) {
            diags.push({
              path: `${p}.at_s`,
              message: `camera keyframes at_s must be strictly increasing (got ${at_s} <= ${prevAtS})`,
            });
          }
          prevAtS = at_s;
        }
        if (spotlight_dim < 0 || spotlight_dim > 1) {
          diags.push({ path: `${p}.spotlight_dim`, message: 'must be within [0, 1]' });
        }
        if (rho !== undefined && rho <= 0) {
          diags.push({ path: `${p}.rho`, message: 'must be > 0' });
        }

        if (at_s !== null && target !== null) {
          camera.push({
            at_s,
            target,
            ease,
            spotlight_dim,
            ...(rho !== undefined ? { rho } : {}),
          });
        }
      }
    }
  }

  // captions[]
  const captionsRaw = raw['captions'];
  const captions: CaptionMarker[] = [];
  if (captionsRaw !== undefined && captionsRaw !== null) {
    if (!Array.isArray(captionsRaw)) {
      diags.push({ path: '$.captions', message: 'expected array' });
    } else {
      for (let i = 0; i < captionsRaw.length; i++) {
        const p = `$.captions[${i}]`;
        const item = captionsRaw[i];
        if (!isRecord(item)) {
          diags.push({ path: p, message: 'expected object' });
          continue;
        }
        const start_s = readFiniteNumber(item, 'start_s', p, diags);
        const end_s = readFiniteNumber(item, 'end_s', p, diags);
        const captionTitle = readOptionalString(item, 'title', p, diags);
        const subtitle = readOptionalString(item, 'subtitle', p, diags);
        const badge = readOptionalString(item, 'badge', p, diags);
        const milestone = readOptionalString(item, 'milestone', p, diags);

        if (start_s !== null && start_s < 0) {
          diags.push({ path: `${p}.start_s`, message: 'must be >= 0' });
        }
        if (start_s !== null && end_s !== null && end_s <= start_s) {
          diags.push({ path: `${p}.end_s`, message: 'end_s must be > start_s' });
        }
        if (!captionTitle || captionTitle.trim().length === 0) {
          diags.push({ path: `${p}.title`, message: 'expected non-empty title string' });
        }

        if (start_s !== null && end_s !== null && captionTitle) {
          captions.push({
            start_s,
            end_s,
            title: captionTitle,
            ...(subtitle !== undefined ? { subtitle } : {}),
            ...(badge !== undefined ? { badge } : {}),
            ...(milestone !== undefined ? { milestone } : {}),
          });
        }
      }
    }
  }

  // hud
  const hudRaw = raw['hud'];
  let hud: HudConfig = {
    show_clock: true,
    show_speed_badge: true,
    show_fleet_counters: true,
    show_scrubber: false,
  };
  if (hudRaw !== undefined && hudRaw !== null) {
    if (!isRecord(hudRaw)) {
      diags.push({ path: '$.hud', message: 'expected object' });
    } else {
      hud = {
        show_clock: readOptionalBoolean(hudRaw, 'show_clock', '$.hud', diags, true),
        show_speed_badge: readOptionalBoolean(hudRaw, 'show_speed_badge', '$.hud', diags, true),
        show_fleet_counters: readOptionalBoolean(
          hudRaw,
          'show_fleet_counters',
          '$.hud',
          diags,
          true,
        ),
        show_scrubber: readOptionalBoolean(hudRaw, 'show_scrubber', '$.hud', diags, false),
      };
    }
  }

  // Optional cross-validation against ReplayManifest
  if (manifest) {
    const sessionIds = new Set(manifest.sessions.map(s => s.session_id));
    const milestoneIds = new Set(manifest.milestones.map(m => m.id));
    const hostIds = new Set(manifest.hosts.map(h => h.id));
    for (const s of manifest.sessions) {
      milestoneIds.add(s.milestone);
      hostIds.add(s.host);
    }

    for (let i = 0; i < camera.length; i++) {
      const kf = camera[i]!;
      const t = kf.target;
      if (t.kind === 'focus_session' && !sessionIds.has(t.session_id)) {
        diags.push({
          path: `$.camera[${i}].target.session_id`,
          message: `unknown session_id '${t.session_id}' not found in manifest`,
        });
      } else if (t.kind === 'fit_milestone' && !milestoneIds.has(t.milestone)) {
        diags.push({
          path: `$.camera[${i}].target.milestone`,
          message: `unknown milestone '${t.milestone}' not found in manifest`,
        });
      } else if (
        t.kind === 'focus_cluster' &&
        !milestoneIds.has(t.cluster) &&
        !hostIds.has(t.cluster)
      ) {
        diags.push({
          path: `$.camera[${i}].target.cluster`,
          message: `unknown cluster '${t.cluster}' (not found in manifest milestones or hosts)`,
        });
      }
    }
  }

  if (diags.length > 0 || duration_s === null) {
    throw new ChoreographyValidationError(diags);
  }

  return {
    schema_version: 1,
    title,
    duration_s,
    fps,
    ...(initial_layout !== undefined ? { initial_layout } : {}),
    ...(ended_mode !== undefined ? { ended_mode } : {}),
    ...(linger_presentation_s !== undefined ? { linger_presentation_s } : {}),
    ...(start_replay_ms !== undefined ? { start_replay_ms } : {}),
    time_warp,
    time_anchors,
    camera,
    captions,
    hud,
  };
}

// ---------------------------------------------------------------------------
// Compiled Monotonic Time-Warp Engine & Choreography Evaluator
// ---------------------------------------------------------------------------

export interface CompiledSpeedSegment {
  readonly startS: number;
  readonly endS: number;
  readonly origStartS: number;
  readonly origEndS: number;
  readonly s0: number;
  readonly s1: number;
  readonly ease: TimeWarpEasing;
  readonly scaleAlpha: number;
  readonly startReplayMs: number;
  readonly endReplayMs: number;
}

function integrateRawSegmentSeconds(
  origStartS: number,
  origEndS: number,
  s0: number,
  s1: number,
  ease: TimeWarpEasing,
  tA: number,
  tB: number,
): number {
  if (tB <= tA) return 0;
  const origDur = origEndS - origStartS;
  if (origDur <= 0) return 0;
  const uA = Math.min(1, Math.max(0, (tA - origStartS) / origDur));
  const uB = Math.min(1, Math.max(0, (tB - origStartS) / origDur));
  const fA = integrateEasing(ease, uA);
  const fB = integrateEasing(ease, uB);
  return origDur * (s0 * (uB - uA) + (s1 - s0) * (fB - fA));
}

function evaluateRawSegmentSpeed(
  origStartS: number,
  origEndS: number,
  s0: number,
  s1: number,
  ease: TimeWarpEasing,
  t: number,
): number {
  const origDur = origEndS - origStartS;
  if (origDur <= 0) return s0;
  const u = Math.min(1, Math.max(0, (t - origStartS) / origDur));
  return s0 + (s1 - s0) * evaluateEasing(ease, u);
}

interface UnscaledSubSegment {
  startS: number;
  endS: number;
  origStartS: number;
  origEndS: number;
  s0: number;
  s1: number;
  ease: TimeWarpEasing;
  scaleAlpha: number;
}

function buildCompiledSegments(
  doc: ChoreographyDocument,
  defaultStartReplayMs: number,
): { startReplayMs: number; endReplayMs: number; segments: CompiledSpeedSegment[] } {
  const durationS = doc.duration_s;
  const kfs = doc.time_warp;

  // 1. Construct contiguous base speed segments covering [0, durationS].
  const baseSegments: UnscaledSubSegment[] = [];
  const firstKf = kfs[0]!;
  if (firstKf.at_s > 0) {
    baseSegments.push({
      startS: 0,
      endS: firstKf.at_s,
      origStartS: 0,
      origEndS: firstKf.at_s,
      s0: firstKf.speed,
      s1: firstKf.speed,
      ease: 'linear',
      scaleAlpha: 1,
    });
  }

  for (let i = 0; i + 1 < kfs.length; i++) {
    const a = kfs[i]!;
    const b = kfs[i + 1]!;
    baseSegments.push({
      startS: a.at_s,
      endS: b.at_s,
      origStartS: a.at_s,
      origEndS: b.at_s,
      s0: a.speed,
      s1: b.speed,
      ease: b.ease,
      scaleAlpha: 1,
    });
  }

  const lastKf = kfs[kfs.length - 1]!;
  if (lastKf.at_s < durationS) {
    baseSegments.push({
      startS: lastKf.at_s,
      endS: durationS,
      origStartS: lastKf.at_s,
      origEndS: durationS,
      s0: lastKf.speed,
      s1: lastKf.speed,
      ease: 'linear',
      scaleAlpha: 1,
    });
  }

  // 2. Split segments at all time_anchors[] boundaries so anchor scaling is exact.
  const splitPoints = doc.time_anchors
    .map(a => a.at_s)
    .filter(t => t > 0 && t < durationS)
    .sort((a, b) => a - b);

  const subSegments: UnscaledSubSegment[] = [];
  for (const seg of baseSegments) {
    let cursor = seg.startS;
    for (const sp of splitPoints) {
      if (sp > cursor + 1e-12 && sp < seg.endS - 1e-12) {
        subSegments.push({
          ...seg,
          startS: cursor,
          endS: sp,
        });
        cursor = sp;
      }
    }
    subSegments.push({
      ...seg,
      startS: cursor,
      endS: seg.endS,
    });
  }

  // 3. Resolve startReplayMs and compute per-anchor-interval scale factor `alpha`.
  let startReplayMs = doc.start_replay_ms ?? defaultStartReplayMs;
  const anchorAtZero = doc.time_anchors.find(a => Math.abs(a.at_s) <= 1e-12);
  if (anchorAtZero) {
    startReplayMs = anchorAtZero.replay_ms;
  }

  const positiveAnchors = doc.time_anchors.filter(a => a.at_s > 1e-12);
  const anchorReplayByTime = new Map<number, number>();
  let prevAnchorS = 0;
  let prevReplayMs = startReplayMs;

  for (let aIdx = 0; aIdx < positiveAnchors.length; aIdx++) {
    const anchor = positiveAnchors[aIdx]!;
    const targetDeltaMs = anchor.replay_ms - prevReplayMs;
    if (targetDeltaMs <= 0) {
      throw new ChoreographyValidationError([
        {
          path: `$.time_anchors[${aIdx}].replay_ms`,
          message: `anchor replay_ms (${anchor.replay_ms}) must be strictly greater than previous replay_ms (${prevReplayMs})`,
        },
      ]);
    }

    let rawIntegralMs = 0;
    const intervalSegs: UnscaledSubSegment[] = [];
    for (const sub of subSegments) {
      if (sub.startS >= prevAnchorS - 1e-12 && sub.endS <= anchor.at_s + 1e-12) {
        rawIntegralMs +=
          integrateRawSegmentSeconds(
            sub.origStartS,
            sub.origEndS,
            sub.s0,
            sub.s1,
            sub.ease,
            sub.startS,
            sub.endS,
          ) * 1000;
        intervalSegs.push(sub);
      }
    }

    if (rawIntegralMs <= 0 || intervalSegs.length === 0) {
      throw new ChoreographyValidationError([
        {
          path: `$.time_anchors[${aIdx}]`,
          message: `zero-duration interval [${prevAnchorS}, ${anchor.at_s}] cannot satisfy anchor`,
        },
      ]);
    }

    const alpha = targetDeltaMs / rawIntegralMs;
    if (!Number.isFinite(alpha) || alpha <= 0 || alpha > MAX_ANCHOR_SCALE_FACTOR) {
      throw new ChoreographyValidationError([
        {
          path: `$.time_anchors[${aIdx}]`,
          message: `anchor requires speed scale factor ${alpha.toFixed(4)}× which exceeds allowed range (0, ${MAX_ANCHOR_SCALE_FACTOR}×]`,
        },
      ]);
    }

    for (const sub of intervalSegs) {
      sub.scaleAlpha = alpha;
    }

    anchorReplayByTime.set(anchor.at_s, anchor.replay_ms);
    prevAnchorS = anchor.at_s;
    prevReplayMs = anchor.replay_ms;
  }

  // 4. Pre-tabulate exact cumulative replayMs at every sub-segment boundary.
  const compiled: CompiledSpeedSegment[] = [];
  let accumMs = startReplayMs;

  for (const sub of subSegments) {
    const segStartMs = accumMs;
    const deltaMs =
      integrateRawSegmentSeconds(
        sub.origStartS,
        sub.origEndS,
        sub.s0,
        sub.s1,
        sub.ease,
        sub.startS,
        sub.endS,
      ) *
      sub.scaleAlpha *
      1000;
    let segEndMs = segStartMs + deltaMs;

    // Eliminate sub-picosecond floating-point rounding residue at exact anchor boundaries.
    for (const [anchorS, anchorReplayMs] of anchorReplayByTime) {
      if (Math.abs(sub.endS - anchorS) <= 1e-12 && Math.abs(segEndMs - anchorReplayMs) < 1e-5) {
        segEndMs = anchorReplayMs;
        break;
      }
    }

    compiled.push({
      startS: sub.startS,
      endS: sub.endS,
      origStartS: sub.origStartS,
      origEndS: sub.origEndS,
      s0: sub.s0,
      s1: sub.s1,
      ease: sub.ease,
      scaleAlpha: sub.scaleAlpha,
      startReplayMs: segStartMs,
      endReplayMs: segEndMs,
    });
    accumMs = segEndMs;
  }

  return {
    startReplayMs,
    endReplayMs: accumMs,
    segments: compiled,
  };
}

export class ChoreographyEngine {
  readonly document: ChoreographyDocument;
  readonly durationS: number;
  readonly durationMs: number;
  readonly startReplayMs: number;
  readonly endReplayMs: number;
  readonly segments: readonly CompiledSpeedSegment[];

  constructor(document: ChoreographyDocument, defaultStartReplayMs = 0) {
    this.document = document;
    this.durationS = document.duration_s;
    this.durationMs = document.duration_s * 1000;
    const built = buildCompiledSegments(document, defaultStartReplayMs);
    this.startReplayMs = built.startReplayMs;
    this.endReplayMs = built.endReplayMs;
    this.segments = built.segments;
  }

  /** Parse, validate, and compile a choreography JSON/YAML document in one step. */
  static parse(
    input: string | unknown,
    options: ParseChoreographyOptions & { defaultStartReplayMs?: number } = {},
  ): ChoreographyEngine {
    const doc = parseChoreography(input, options);
    const defaultStart = options.defaultStartReplayMs ?? options.manifest?.time_range.start_ms ?? 0;
    return new ChoreographyEngine(doc, defaultStart);
  }

  private findSegmentByVideoTimeS(videoTimeS: number): CompiledSpeedSegment {
    const segs = this.segments;
    let lo = 0;
    let hi = segs.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >>> 1;
      if (segs[mid]!.startS <= videoTimeS) {
        lo = mid;
      } else {
        hi = mid - 1;
      }
    }
    return segs[lo]!;
  }

  private findSegmentByReplayMs(replayMs: number): CompiledSpeedSegment {
    const segs = this.segments;
    let lo = 0;
    let hi = segs.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >>> 1;
      if (segs[mid]!.startReplayMs <= replayMs) {
        lo = mid;
      } else {
        hi = mid - 1;
      }
    }
    return segs[lo]!;
  }

  /**
   * Forward analytic lookup: presentation seconds `videoTimeS ∈ [0, durationS]`
   * → synchronized replay timestamp `replayMs`. `O(log M)` and strictly monotonic.
   */
  videoTimeSToReplayMs(videoTimeS: number): number {
    if (videoTimeS <= 0) return this.startReplayMs;
    if (videoTimeS >= this.durationS) return this.endReplayMs;
    const seg = this.findSegmentByVideoTimeS(videoTimeS);
    if (videoTimeS >= seg.endS) return seg.endReplayMs;
    const deltaMs =
      integrateRawSegmentSeconds(
        seg.origStartS,
        seg.origEndS,
        seg.s0,
        seg.s1,
        seg.ease,
        seg.startS,
        videoTimeS,
      ) *
      seg.scaleAlpha *
      1000;
    return seg.startReplayMs + deltaMs;
  }

  /** Forward analytic lookup in milliseconds: `videoTimeMs → globalTimeMs`. */
  videoTimeMsToGlobalTimeMs(videoTimeMs: number): number {
    return this.videoTimeSToReplayMs(videoTimeMs / 1000);
  }

  /**
   * Inverse bijective lookup: synchronized replay timestamp `replayMs` →
   * presentation seconds `videoTimeS ∈ [0, durationS]`. Solved via `O(log M)`
   * segment search + safeguarded Newton-Raphson to `< 1e-12 s`.
   */
  replayMsToVideoTimeS(replayMs: number): number {
    if (replayMs <= this.startReplayMs) return 0;
    if (replayMs >= this.endReplayMs) return this.durationS;

    const seg = this.findSegmentByReplayMs(replayMs);
    const spanMs = seg.endReplayMs - seg.startReplayMs;
    if (spanMs <= 0) return seg.startS;
    if (replayMs <= seg.startReplayMs) return seg.startS;
    if (replayMs >= seg.endReplayMs) return seg.endS;

    const targetDeltaMs = replayMs - seg.startReplayMs;
    let lo = seg.startS;
    let hi = seg.endS;
    let t = lo + (targetDeltaMs / spanMs) * (hi - lo);

    for (let iter = 0; iter < 48; iter++) {
      const currentDeltaMs =
        integrateRawSegmentSeconds(
          seg.origStartS,
          seg.origEndS,
          seg.s0,
          seg.s1,
          seg.ease,
          seg.startS,
          t,
        ) *
        seg.scaleAlpha *
        1000;
      const err = currentDeltaMs - targetDeltaMs;
      if (Math.abs(err) <= 1e-11 || hi - lo <= 1e-14) {
        return t;
      }
      if (err < 0) {
        lo = t;
      } else {
        hi = t;
      }
      const deriv =
        evaluateRawSegmentSpeed(seg.origStartS, seg.origEndS, seg.s0, seg.s1, seg.ease, t) *
        seg.scaleAlpha *
        1000;
      const candidate = deriv > 0 ? t - err / deriv : NaN;
      t = candidate > lo && candidate < hi ? candidate : 0.5 * (lo + hi);
    }

    return t;
  }

  /** Inverse bijective lookup in milliseconds: `globalTimeMs → videoTimeMs`. */
  globalTimeMsToVideoTimeMs(globalTimeMs: number): number {
    return this.replayMsToVideoTimeS(globalTimeMs) * 1000;
  }

  /** Instantaneous effective playback speed multiplier at `videoTimeS`. */
  evaluateSpeed(videoTimeS: number): number {
    const clamped = Math.min(this.durationS, Math.max(0, videoTimeS));
    const seg = this.findSegmentByVideoTimeS(clamped);
    return (
      evaluateRawSegmentSpeed(seg.origStartS, seg.origEndS, seg.s0, seg.s1, seg.ease, clamped) *
      seg.scaleAlpha
    );
  }

  /** Evaluate lower-third captions active at `videoTimeS` with smooth deterministic opacity. */
  evaluateCaptions(
    videoTimeS: number,
    fadeDurationS = DEFAULT_CAPTION_FADE_S,
  ): ActiveCaptionState[] {
    const active: ActiveCaptionState[] = [];
    for (const marker of this.document.captions) {
      if (videoTimeS < marker.start_s || videoTimeS > marker.end_s) continue;
      const span = marker.end_s - marker.start_s;
      const progress = span > 0 ? (videoTimeS - marker.start_s) / span : 1;
      const fade = Math.min(Math.max(0, fadeDurationS), span * 0.5);
      let opacity = 1;
      if (fade > 0) {
        const into = (videoTimeS - marker.start_s) / fade;
        const outOf = (marker.end_s - videoTimeS) / fade;
        const raw = Math.min(1, into, outOf);
        opacity = raw * raw * (3 - 2 * raw);
      }
      active.push({ marker, opacity, progress });
    }
    return active;
  }

  /**
   * Evaluate camera pose, spotlight dimming, and focused session ID at
   * `videoTimeS` using van Wijk & Nuij logarithmic zoom-pan interpolation.
   */
  evaluateCamera(
    videoTimeS: number,
    globalTimeMs: number,
    resolver: CameraTargetResolver,
  ): { cameraPose: CameraPose | null; spotlightDim: number; focusedSessionId: string | null } {
    const camKfs = this.document.camera;
    if (camKfs.length === 0) {
      return { cameraPose: null, spotlightDim: 1.0, focusedSessionId: null };
    }

    const first = camKfs[0]!;
    if (videoTimeS <= first.at_s || camKfs.length === 1) {
      return {
        cameraPose: resolver.resolveTarget(first.target, globalTimeMs),
        spotlightDim: first.spotlight_dim,
        focusedSessionId: first.target.kind === 'focus_session' ? first.target.session_id : null,
      };
    }

    const last = camKfs[camKfs.length - 1]!;
    if (videoTimeS >= last.at_s) {
      return {
        cameraPose: resolver.resolveTarget(last.target, globalTimeMs),
        spotlightDim: last.spotlight_dim,
        focusedSessionId: last.target.kind === 'focus_session' ? last.target.session_id : null,
      };
    }

    // Binary search for surrounding camera keyframes [prev, next].
    let lo = 0;
    let hi = camKfs.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >>> 1;
      if (camKfs[mid]!.at_s <= videoTimeS) {
        lo = mid;
      } else {
        hi = mid - 1;
      }
    }
    const prev = camKfs[lo]!;
    const next = camKfs[lo + 1]!;
    const segDur = next.at_s - prev.at_s;
    const rawU = segDur > 0 ? (videoTimeS - prev.at_s) / segDur : 1;
    const easedU = evaluateEasing(next.ease, rawU);

    const prevGlobalMs = this.videoTimeSToReplayMs(prev.at_s);
    const nextGlobalMs = this.videoTimeSToReplayMs(next.at_s);
    const poseA = resolver.resolveTarget(prev.target, prevGlobalMs);
    const poseB = resolver.resolveTarget(next.target, nextGlobalMs);

    const path = computeVanWijkNuijPath(
      poseA,
      poseB,
      resolver.viewportWidth,
      next.rho ?? DEFAULT_VAN_WIJK_RHO,
    );
    const cameraPose = evaluateVanWijkNuijPath(path, easedU);
    const spotlightDim = prev.spotlight_dim + (next.spotlight_dim - prev.spotlight_dim) * easedU;

    const focusedSessionId =
      next.target.kind === 'focus_session'
        ? next.target.session_id
        : prev.target.kind === 'focus_session' && easedU < 0.5
          ? prev.target.session_id
          : null;

    return { cameraPose, spotlightDim, focusedSessionId };
  }

  /**
   * Evaluate all deterministic choreography directives for presentation time
   * `videoTimeS` (order-independent: random vs sequential calls yield identical results).
   */
  evaluateFrame(videoTimeS: number, resolver?: CameraTargetResolver): ChoreographyFrameDirective {
    const clampedS = Math.min(this.durationS, Math.max(0, videoTimeS));
    const globalTimeMs = this.videoTimeSToReplayMs(clampedS);
    const speed = this.evaluateSpeed(clampedS);
    const activeCaptions = this.evaluateCaptions(clampedS);

    const cam = resolver
      ? this.evaluateCamera(clampedS, globalTimeMs, resolver)
      : { cameraPose: null, spotlightDim: 1.0, focusedSessionId: null };

    return {
      videoTimeS: clampedS,
      videoTimeMs: clampedS * 1000,
      globalTimeMs,
      replayMs: globalTimeMs,
      speed,
      cameraPose: cam.cameraPose,
      spotlightDim: cam.spotlightDim,
      focusedSessionId: cam.focusedSessionId,
      activeCaptions,
      hud: this.document.hud,
    };
  }
}

/** Compute the tight axis-aligned bounding box enclosing a list of rects. */
export function unionWorldRects(rects: readonly WorldRect[]): WorldRect | null {
  if (rects.length === 0) return null;
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const r of rects) {
    if (r.x < minX) minX = r.x;
    if (r.y < minY) minY = r.y;
    if (r.x + r.width > maxX) maxX = r.x + r.width;
    if (r.y + r.height > maxY) maxY = r.y + r.height;
  }
  return {
    x: minX,
    y: minY,
    width: Math.max(1, maxX - minX),
    height: Math.max(1, maxY - minY),
  };
}

/**
 * Create a `CameraTargetResolver` wired to a live `CanvasReplayScene` so
 * choreography semantic targets (`fit_all`, `fit_active`, `fit_milestone`,
 * `focus_cluster`, `focus_session`, explicit `pose`) resolve deterministically.
 */
export function createSceneCameraTargetResolver(scene: CanvasReplayScene): CameraTargetResolver {
  return {
    get viewportWidth(): number {
      return scene.camera.viewportWidth;
    },
    resolveTarget(target: CameraTarget, globalTimeMs: number): CameraPose {
      const fullBounds = scene.getLayoutBounds();
      switch (target.kind) {
        case 'pose':
          return { cx: target.x, cy: target.y, zoom: clampZoom(target.zoom) };
        case 'fit_all':
          return scene.camera.computeFitPose(fullBounds, target.padding ?? 120);
        case 'fit_active': {
          const activeRects: WorldRect[] = [];
          for (const s of scene.manifest.sessions) {
            if (globalTimeMs >= s.started_at_ms && globalTimeMs <= s.ended_at_ms) {
              const rect = scene.getPaneRect(s.session_id);
              if (rect) activeRects.push(rect);
            }
          }
          const bounds = unionWorldRects(activeRects) ?? fullBounds;
          return scene.camera.computeFitPose(bounds, target.padding ?? 100);
        }
        case 'fit_milestone': {
          const rects: WorldRect[] = [];
          for (const s of scene.manifest.sessions) {
            if (s.milestone === target.milestone) {
              const rect = scene.getPaneRect(s.session_id);
              if (rect) rects.push(rect);
            }
          }
          const bounds = unionWorldRects(rects) ?? fullBounds;
          return scene.camera.computeFitPose(bounds, target.padding ?? 80);
        }
        case 'focus_cluster': {
          // Match milestone ID first, then host ID.
          const milestoneRects: WorldRect[] = [];
          const hostRects: WorldRect[] = [];
          for (const s of scene.manifest.sessions) {
            const rect = scene.getPaneRect(s.session_id);
            if (!rect) continue;
            if (s.milestone === target.cluster) milestoneRects.push(rect);
            if (s.host === target.cluster) hostRects.push(rect);
          }
          const bounds =
            unionWorldRects(milestoneRects) ?? unionWorldRects(hostRects) ?? fullBounds;
          return scene.camera.computeFitPose(bounds, target.padding ?? 80);
        }
        case 'focus_session': {
          const rect = scene.getPaneRect(target.session_id);
          if (!rect) {
            return scene.camera.computeFitPose(fullBounds, target.padding ?? 80);
          }
          if (target.zoom !== undefined) {
            return {
              cx: rect.x + rect.width / 2,
              cy: rect.y + rect.height / 2,
              zoom: clampZoom(target.zoom),
            };
          }
          return scene.camera.computeFitPose(rect, target.padding ?? 60);
        }
      }
    },
  };
}
