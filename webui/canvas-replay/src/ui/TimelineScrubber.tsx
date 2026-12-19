/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Interactive SolidJS timeline scrubber HUD featuring:
 *   - Fleet concurrency sparkline (SVG area chart)
 *   - Milestone phase bands & dead-air compression overlays
 *   - Clickable semantic event pins (Inbox amber, Anti-Halting crimson/emerald, milestones, errors)
 *   - Play/pause, frame step, preset speed pills (0.25×..300×), continuous logarithmic speed slider
 *   - Auto-compress dead air toggle, layout switcher (1–4), and fit/reset camera buttons
 */

import { For, Show, createMemo, createSignal, type JSX } from 'solid-js';

import type { ReplayManifest } from '../codec/manifest';
import {
  SPEED_PRESETS,
  logSliderToSpeed,
  speedToLogSlider,
  type ClockSnapshot,
} from '../playback/clock';
import type { LayoutMode } from '../layout/types';
import { LAYOUT_MODE_LABELS } from './controls';
import {
  buildSparklineSvgPath,
  computeConcurrencySparkline,
  computeMilestoneBands,
  extractDeadAirBands,
  extractTimelinePins,
  formatReplayTimestamp,
  formatSpeedLabel,
  fractionToGlobalTimeMs,
  type TimelineEventPin,
} from './scrubber-model';

export interface TimelineScrubberProps {
  manifest: ReplayManifest;
  clock: ClockSnapshot;
  layoutMode: LayoutMode;
  onTogglePlay: () => void;
  onSeek: (globalTimeMs: number) => void;
  onSetSpeed: (speed: number) => void;
  onToggleDeadAir: () => void;
  onStepFrame: (direction: -1 | 1) => void;
  onSelectLayout: (layout: LayoutMode) => void;
  onFitActive: () => void;
  onResetView: () => void;
  onSelectPin?: (pin: TimelineEventPin) => void;
}

const LAYOUT_ORDER: readonly LayoutMode[] = [
  'milestone_cluster',
  'host_grid',
  'hierarchy_tree',
  'timeline_spiral',
];

const SPARKLINE_VIEW_W = 1000;
const SPARKLINE_VIEW_H = 36;

export function TimelineScrubber(props: TimelineScrubberProps): JSX.Element {
  let trackRef: HTMLDivElement | undefined;
  const [dragging, setDragging] = createSignal(false);
  const [hoveredPin, setHoveredPin] = createSignal<TimelineEventPin | null>(null);

  const sparkline = createMemo(() => computeConcurrencySparkline(props.manifest, 160));
  const sparklinePath = createMemo(() =>
    buildSparklineSvgPath(sparkline(), SPARKLINE_VIEW_W, SPARKLINE_VIEW_H),
  );
  const milestoneBands = createMemo(() => computeMilestoneBands(props.manifest));
  const deadAirBands = createMemo(() => extractDeadAirBands(props.manifest));
  const pins = createMemo(() => extractTimelinePins(props.manifest));

  const seekFromClientX = (clientX: number): void => {
    if (!trackRef) return;
    const rect = trackRef.getBoundingClientRect();
    if (rect.width <= 0) return;
    const frac = Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
    props.onSeek(fractionToGlobalTimeMs(frac, props.manifest.time_range));
  };

  const handleTrackPointerDown: JSX.EventHandler<HTMLDivElement, PointerEvent> = ev => {
    setDragging(true);
    ev.currentTarget.setPointerCapture?.(ev.pointerId);
    seekFromClientX(ev.clientX);
  };

  const handleTrackPointerMove: JSX.EventHandler<HTMLDivElement, PointerEvent> = ev => {
    if (!dragging()) return;
    seekFromClientX(ev.clientX);
  };

  const handleTrackPointerUp: JSX.EventHandler<HTMLDivElement, PointerEvent> = () => {
    setDragging(false);
  };

  const sliderPos = createMemo(() => speedToLogSlider(props.clock.userSpeed));

  return (
    <div
      data-testid="ah-timeline-scrubber"
      style={{
        position: 'fixed',
        left: '16px',
        right: '16px',
        bottom: '16px',
        background: 'rgba(15, 23, 42, 0.94)',
        'backdrop-filter': 'blur(12px)',
        border: '1px solid #334155',
        'border-radius': '12px',
        padding: '10px 14px',
        color: '#E2E8F0',
        'font-family': '"JetBrains Mono", "Geist Mono", ui-monospace, monospace',
        'font-size': '12px',
        'box-shadow': '0 12px 32px rgba(2, 6, 23, 0.65)',
        'z-index': '30',
        'user-select': 'none',
      }}
    >
      {/* Track area: milestone bands + dead-air overlays + concurrency sparkline + event pins */}
      <div
        ref={trackRef}
        data-testid="ah-scrubber-track"
        role="slider"
        aria-label="Global replay timeline"
        aria-valuemin={props.clock.startMs}
        aria-valuemax={props.clock.endMs}
        aria-valuenow={Math.round(props.clock.globalTimeMs)}
        tabIndex={0}
        onPointerDown={handleTrackPointerDown}
        onPointerMove={handleTrackPointerMove}
        onPointerUp={handleTrackPointerUp}
        onPointerCancel={handleTrackPointerUp}
        style={{
          position: 'relative',
          height: '44px',
          background: '#090D16',
          border: '1px solid #1E293B',
          'border-radius': '8px',
          overflow: 'visible',
          cursor: dragging() ? 'grabbing' : 'pointer',
          'margin-bottom': '10px',
        }}
      >
        {/* Milestone phase bands */}
        <For each={milestoneBands()}>
          {band => (
            <div
              title={`${band.id}: ${band.title}`}
              style={{
                position: 'absolute',
                top: '0',
                bottom: '0',
                left: `${(band.startFrac * 100).toFixed(3)}%`,
                width: `${Math.max(0.2, (band.endFrac - band.startFrac) * 100).toFixed(3)}%`,
                background: band.color,
                opacity: '0.12',
                'pointer-events': 'none',
                'border-top': `2px solid ${band.color}`,
              }}
            />
          )}
        </For>

        {/* Dead-air span bands */}
        <For each={deadAirBands()}>
          {span => (
            <div
              title={`Quiet interval (${formatSpeedLabel(span.suggestedSpeed)} suggested)`}
              style={{
                position: 'absolute',
                top: '0',
                bottom: '0',
                left: `${(span.startFrac * 100).toFixed(3)}%`,
                width: `${Math.max(0.2, (span.endFrac - span.startFrac) * 100).toFixed(3)}%`,
                background:
                  'repeating-linear-gradient(45deg, rgba(148,163,184,0.08), rgba(148,163,184,0.08) 4px, transparent 4px, transparent 8px)',
                'pointer-events': 'none',
              }}
            />
          )}
        </For>

        {/* Concurrency sparkline */}
        <svg
          viewBox={`0 0 ${SPARKLINE_VIEW_W} ${SPARKLINE_VIEW_H}`}
          preserveAspectRatio="none"
          style={{
            position: 'absolute',
            inset: '4px 0 0 0',
            width: '100%',
            height: 'calc(100% - 4px)',
            'pointer-events': 'none',
          }}
        >
          <path
            d={sparklinePath()}
            fill="rgba(59, 130, 246, 0.28)"
            stroke="#3B82F6"
            stroke-width="1.5"
          />
        </svg>

        {/* Event pins */}
        <For each={pins()}>
          {pin => (
            <button
              type="button"
              data-testid={`ah-event-pin-${pin.category}`}
              title={`${pin.label} (${pin.sessionId})`}
              onPointerDown={ev => ev.stopPropagation()}
              onClick={ev => {
                ev.stopPropagation();
                props.onSeek(pin.tsMs);
                props.onSelectPin?.(pin);
              }}
              onMouseEnter={() => setHoveredPin(pin)}
              onMouseLeave={() => setHoveredPin(prev => (prev?.id === pin.id ? null : prev))}
              style={{
                position: 'absolute',
                top: '4px',
                left: `${(pin.fraction * 100).toFixed(3)}%`,
                transform: 'translateX(-50%)',
                width: '9px',
                height: '9px',
                padding: '0',
                border: '1.5px solid #090D16',
                'border-radius': pin.category === 'milestone' ? '2px' : '9999px',
                background: pin.secondaryColor
                  ? `linear-gradient(135deg, ${pin.color} 50%, ${pin.secondaryColor} 50%)`
                  : pin.color,
                cursor: 'pointer',
                'z-index': '4',
              }}
            />
          )}
        </For>

        {/* Playhead cursor */}
        <div
          style={{
            position: 'absolute',
            top: '-2px',
            bottom: '-2px',
            left: `${(props.clock.progress * 100).toFixed(4)}%`,
            width: '2px',
            background: '#F8FAFC',
            'box-shadow': '0 0 8px rgba(248, 250, 252, 0.7)',
            'pointer-events': 'none',
            'z-index': '5',
          }}
        />

        {/* Hovered event tooltip */}
        <Show when={hoveredPin()}>
          {pin => (
            <div
              style={{
                position: 'absolute',
                bottom: '48px',
                left: `${Math.min(92, Math.max(8, pin().fraction * 100)).toFixed(2)}%`,
                transform: 'translateX(-50%)',
                background: '#0F172A',
                border: `1px solid ${pin().color}`,
                'border-radius': '6px',
                padding: '4px 8px',
                'white-space': 'nowrap',
                'font-size': '11px',
                color: '#F8FAFC',
                'pointer-events': 'none',
                'z-index': '10',
              }}
            >
              <span style={{ color: pin().color, 'font-weight': '700', 'margin-right': '6px' }}>
                [{pin().kind}]
              </span>
              {pin().label}
            </div>
          )}
        </Show>
      </div>

      {/* Controls row */}
      <div
        style={{
          display: 'flex',
          'flex-wrap': 'wrap',
          'align-items': 'center',
          gap: '8px',
          'justify-content': 'space-between',
        }}
      >
        {/* Transport + timecode */}
        <div style={{ display: 'flex', 'align-items': 'center', gap: '6px' }}>
          <button
            type="button"
            data-testid="ah-play-toggle"
            onClick={() => props.onTogglePlay()}
            title="Play / Pause (Space)"
            style={{
              background: props.clock.playing ? '#2563EB' : '#1E293B',
              color: '#F8FAFC',
              border: '1px solid #334155',
              'border-radius': '6px',
              padding: '4px 10px',
              cursor: 'pointer',
              'font-weight': '600',
              'font-family': 'inherit',
            }}
          >
            {props.clock.playing ? 'Pause' : 'Play'}
          </button>

          <button
            type="button"
            onClick={() => props.onStepFrame(-1)}
            title="Step back 1 frame (,)"
            style={iconBtnStyle}
          >
            &lt;
          </button>
          <button
            type="button"
            onClick={() => props.onStepFrame(1)}
            title="Step forward 1 frame (.)"
            style={iconBtnStyle}
          >
            &gt;
          </button>

          <span style={{ color: '#CBD5E1', 'margin-left': '4px' }}>
            {formatReplayTimestamp(props.clock.globalTimeMs, props.clock.startMs)}
            <span style={{ color: '#64748B' }}>
              {' / '}
              {formatReplayTimestamp(props.clock.endMs, props.clock.startMs)}
            </span>
          </span>
        </div>

        {/* Speed presets + log slider + dead-air compression */}
        <div style={{ display: 'flex', 'align-items': 'center', gap: '4px' }}>
          <For each={SPEED_PRESETS}>
            {preset => {
              const active = () => Math.abs(props.clock.userSpeed - preset) < 0.01;
              return (
                <button
                  type="button"
                  onClick={() => props.onSetSpeed(preset)}
                  style={{
                    background: active() ? '#1D4ED8' : '#1E293B',
                    color: active() ? '#FFFFFF' : '#CBD5E1',
                    border: `1px solid ${active() ? '#3B82F6' : '#334155'}`,
                    'border-radius': '5px',
                    padding: '3px 6px',
                    cursor: 'pointer',
                    'font-family': 'inherit',
                    'font-size': '11px',
                  }}
                >
                  {formatSpeedLabel(preset)}
                </button>
              );
            }}
          </For>

          <input
            type="range"
            aria-label="Continuous playback speed"
            min="0"
            max="1"
            step="0.005"
            value={sliderPos()}
            onInput={ev => props.onSetSpeed(logSliderToSpeed(Number(ev.currentTarget.value)))}
            style={{ width: '78px', 'accent-color': '#3B82F6', margin: '0 4px' }}
          />

          <button
            type="button"
            data-testid="ah-dead-air-toggle"
            onClick={() => props.onToggleDeadAir()}
            title="Automatically accelerate across quiet fleet intervals"
            style={{
              background: props.clock.compressDeadAir ? '#0F766E' : '#1E293B',
              color: props.clock.compressDeadAir ? '#F0FDFA' : '#94A3B8',
              border: `1px solid ${props.clock.compressDeadAir ? '#14B8A6' : '#334155'}`,
              'border-radius': '5px',
              padding: '3px 8px',
              cursor: 'pointer',
              'font-family': 'inherit',
              'font-size': '11px',
            }}
          >
            {props.clock.inDeadAir && props.clock.compressDeadAir
              ? `Skip Dead Air (${formatSpeedLabel(props.clock.effectiveSpeed)})`
              : 'Skip Dead Air'}
          </button>
        </div>

        {/* Layout switch (1-4) + camera fit/reset */}
        <div style={{ display: 'flex', 'align-items': 'center', gap: '4px' }}>
          <For each={LAYOUT_ORDER}>
            {(mode, idx) => {
              const active = () => props.layoutMode === mode;
              return (
                <button
                  type="button"
                  onClick={() => props.onSelectLayout(mode)}
                  title={`${LAYOUT_MODE_LABELS[mode]} (${idx() + 1})`}
                  style={{
                    background: active() ? '#334155' : '#1E293B',
                    color: active() ? '#F8FAFC' : '#94A3B8',
                    border: `1px solid ${active() ? '#64748B' : '#334155'}`,
                    'border-radius': '5px',
                    padding: '3px 7px',
                    cursor: 'pointer',
                    'font-family': 'inherit',
                    'font-size': '11px',
                  }}
                >
                  {idx() + 1}
                </button>
              );
            }}
          </For>

          <button
            type="button"
            onClick={() => props.onFitActive()}
            title="Fit active panes (f)"
            style={iconBtnStyle}
          >
            Fit
          </button>
          <button
            type="button"
            onClick={() => props.onResetView()}
            title="Reset overview (0)"
            style={iconBtnStyle}
          >
            Reset
          </button>
        </div>
      </div>
    </div>
  );
}

const iconBtnStyle: JSX.CSSProperties = {
  background: '#1E293B',
  color: '#CBD5E1',
  border: '1px solid #334155',
  'border-radius': '5px',
  padding: '3px 7px',
  cursor: 'pointer',
  'font-family': 'inherit',
  'font-size': '11px',
};
