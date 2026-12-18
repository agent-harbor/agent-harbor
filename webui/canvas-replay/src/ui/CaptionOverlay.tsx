/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Lower-third milestone caption overlay and live fleet HUD counter bar driven
 * by deterministic choreography directives (`ICSR-AREQ8`).
 */

import { For, Show, type JSX } from 'solid-js';

import type { ReplayManifest } from '../codec/manifest';
import type { ActiveCaptionState, HudConfig } from '../playback/choreography';
import { formatReplayTimestamp, formatSpeedLabel } from './scrubber-model';

export interface FleetHudMetrics {
  readonly activeSessions: number;
  readonly completedSessions: number;
  readonly totalSessions: number;
  readonly commitsLanded: number;
  readonly antiHaltingSaves: number;
  readonly elapsedMs: number;
}

/**
 * Pure deterministic fleet-wide counter snapshot at `globalTimeMs` for the
 * choreography HUD overlay (`ICSR-AREQ8`).
 */
export function computeFleetHudMetrics(
  manifest: ReplayManifest,
  globalTimeMs: number,
): FleetHudMetrics {
  let activeSessions = 0;
  let completedSessions = 0;
  let commitsLanded = 0;
  let antiHaltingSaves = 0;

  for (const s of manifest.sessions) {
    if (globalTimeMs >= s.started_at_ms && globalTimeMs <= s.ended_at_ms) {
      activeSessions++;
    } else if (globalTimeMs > s.ended_at_ms) {
      completedSessions++;
    }
    for (const c of s.commits) {
      if (c.ts_ms <= globalTimeMs) commitsLanded++;
    }
    for (const ev of s.events) {
      if (ev.kind === 'anti_halting_recovery' && ev.ts_ms <= globalTimeMs) {
        antiHaltingSaves++;
      }
    }
  }

  return {
    activeSessions,
    completedSessions,
    totalSessions: manifest.sessions.length,
    commitsLanded,
    antiHaltingSaves,
    elapsedMs: Math.max(0, globalTimeMs - manifest.time_range.start_ms),
  };
}

export interface CaptionOverlayProps {
  manifest: ReplayManifest;
  globalTimeMs: number;
  speed: number;
  activeCaptions: readonly ActiveCaptionState[];
  hud: HudConfig;
  /** Offset bottom position (px) to sit cleanly above the scrubber when visible. */
  bottomOffsetPx?: number;
}

export function CaptionOverlay(props: CaptionOverlayProps): JSX.Element {
  const metrics = () => computeFleetHudMetrics(props.manifest, props.globalTimeMs);

  return (
    <>
      {/* Top-left fleet HUD bar */}
      <Show
        when={props.hud.show_clock || props.hud.show_speed_badge || props.hud.show_fleet_counters}
      >
        <div
          data-testid="ah-fleet-hud"
          style={{
            position: 'fixed',
            top: '16px',
            left: '16px',
            display: 'flex',
            'align-items': 'center',
            gap: '10px',
            background: 'rgba(15, 23, 42, 0.88)',
            'backdrop-filter': 'blur(10px)',
            border: '1px solid #334155',
            'border-radius': '10px',
            padding: '7px 12px',
            color: '#E2E8F0',
            'font-family': '"JetBrains Mono", "Geist Mono", ui-monospace, monospace',
            'font-size': '12px',
            'pointer-events': 'none',
            'z-index': '25',
          }}
        >
          <Show when={props.hud.show_clock}>
            <span style={{ color: '#F8FAFC', 'font-weight': '700' }}>
              {formatReplayTimestamp(props.globalTimeMs, props.manifest.time_range.start_ms)}
            </span>
          </Show>

          <Show when={props.hud.show_speed_badge}>
            <span
              style={{
                background: '#1E293B',
                border: '1px solid #3B82F6',
                color: '#93C5FD',
                'border-radius': '6px',
                padding: '1px 7px',
                'font-weight': '700',
              }}
            >
              {formatSpeedLabel(props.speed)}
            </span>
          </Show>

          <Show when={props.hud.show_fleet_counters}>
            <span style={{ color: '#94A3B8' }}>
              active <strong style={{ color: '#38BDF8' }}>{metrics().activeSessions}</strong>/
              {metrics().totalSessions}
            </span>
            <span style={{ color: '#94A3B8' }}>
              commits <strong style={{ color: '#C084FC' }}>{metrics().commitsLanded}</strong>
            </span>
            <Show when={metrics().antiHaltingSaves > 0}>
              <span style={{ color: '#94A3B8' }}>
                anti-halting{' '}
                <strong style={{ color: '#34D399' }}>{metrics().antiHaltingSaves}</strong>
              </span>
            </Show>
          </Show>
        </div>
      </Show>

      {/* Lower-third milestone caption stack */}
      <Show when={props.activeCaptions.length > 0}>
        <div
          data-testid="ah-caption-overlay"
          style={{
            position: 'fixed',
            left: '24px',
            bottom: `${props.bottomOffsetPx ?? (props.hud.show_scrubber ? 118 : 28)}px`,
            display: 'flex',
            'flex-direction': 'column',
            gap: '8px',
            'max-width': '560px',
            'pointer-events': 'none',
            'z-index': '26',
          }}
        >
          <For each={props.activeCaptions}>
            {cap => (
              <div
                style={{
                  opacity: cap.opacity,
                  transform: `translateY(${((1 - cap.opacity) * 8).toFixed(2)}px)`,
                  background: 'rgba(15, 23, 42, 0.92)',
                  'backdrop-filter': 'blur(12px)',
                  border: '1px solid #334155',
                  'border-left': '4px solid #3B82F6',
                  'border-radius': '10px',
                  padding: '10px 14px',
                  color: '#F8FAFC',
                  'box-shadow': '0 10px 28px rgba(2, 6, 23, 0.6)',
                }}
              >
                <Show when={cap.marker.badge}>
                  <div
                    style={{
                      display: 'inline-block',
                      'font-family': '"JetBrains Mono", ui-monospace, monospace',
                      'font-size': '10px',
                      'font-weight': '700',
                      'letter-spacing': '0.08em',
                      color: '#93C5FD',
                      'margin-bottom': '4px',
                    }}
                  >
                    {cap.marker.badge}
                  </div>
                </Show>
                <div style={{ 'font-size': '16px', 'font-weight': '700', 'line-height': '1.25' }}>
                  {cap.marker.title}
                </div>
                <Show when={cap.marker.subtitle}>
                  <div
                    style={{
                      'font-size': '12px',
                      color: '#94A3B8',
                      'margin-top': '3px',
                      'font-family': '"JetBrains Mono", ui-monospace, monospace',
                    }}
                  >
                    {cap.marker.subtitle}
                  </div>
                </Show>
              </div>
            )}
          </For>
        </div>
      </Show>
    </>
  );
}
