/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature 8: Session Timeline Scrubber Component
 *
 * Horizontal timeline bar showing session progress with clickable moment markers.
 * Supports hover preview, branch creation, and duration display.
 *
 * **Architecture Pattern**: Pure view component following MVVM. All business
 * logic lives in the ViewModel (timeline-vm.ts). The component only handles
 * rendering and user interaction.
 *
 * **Design Guidelines**:
 * - Colours: the semantic tokens of app.css (surfaces, text, borders, brand, status)
 * - Dark surface backgrounds
 * - Animations: 0.2s for interactions, 0.3s for fades
 */

import { createSignal, For, Show, type JSX } from 'solid-js';
import {
  formatDuration,
  getMomentPosition,
  getMomentIcon,
  formatMomentTime,
  type SessionTimeline,
} from '../../viewmodel/timeline-vm.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the SessionTimelineScrubber component.
 */
export interface SessionTimelineScrubberProps {
  /** The full session timeline data */
  timeline: SessionTimeline;
  /** Callback when a moment is clicked */
  onMomentClick?: (momentId: string) => void;
  /** Callback when "Fork here" is requested for a moment */
  onCreateBranch?: (momentId: string) => void;
  /** Whether interactions are disabled */
  disabled?: boolean;
}

// =============================================================================
// Component
// =============================================================================

type EdgeAlignment = 'start' | 'center' | 'end';

function edgeAlignment(position: number): EdgeAlignment {
  if (position <= 4) return 'start';
  if (position >= 96) return 'end';
  return 'center';
}

function markerTranslateClass(alignment: EdgeAlignment): string {
  switch (alignment) {
    case 'start':
      return 'translate-x-0';
    case 'end':
      return '-translate-x-full';
    case 'center':
      return '-translate-x-1/2';
  }
}

function timestampLabelClass(alignment: EdgeAlignment): string {
  switch (alignment) {
    case 'start':
      return 'left-0 translate-x-0 text-left';
    case 'end':
      return 'right-0 translate-x-0 text-right';
    case 'center':
      return 'left-1/2 -translate-x-1/2 text-center';
  }
}

/**
 * Session Timeline Scrubber.
 *
 * Displays a horizontal progress bar with moment markers for navigating
 * through a session's timeline. Supports:
 * - Moment markers as dots on the bar (clickable)
 * - Current position indicator
 * - Hover preview with moment label and timestamp
 * - "Fork here" on right-click / long-press
 * - Total duration display
 */
export function SessionTimelineScrubber(props: SessionTimelineScrubberProps): JSX.Element {
  const [hoveredMomentId, setHoveredMomentId] = createSignal<string | null>(null);
  const [contextMomentId, setContextMomentId] = createSignal<string | null>(null);

  const startTime = () =>
    props.timeline.moments.length > 0 ? props.timeline.moments[0]!.timestamp : '';

  const currentMomentPosition = () => {
    const current = props.timeline.moments.find(m => m.id === props.timeline.currentMomentId);
    if (!current) return 100;
    return getMomentPosition(current, props.timeline);
  };

  const handleMomentClick = (momentId: string) => {
    if (props.disabled) return;
    props.onMomentClick?.(momentId);
  };

  const handleContextMenu = (e: MouseEvent, momentId: string) => {
    if (props.disabled) return;
    e.preventDefault();
    setContextMomentId(momentId);
  };

  const handleCreateBranch = (momentId: string) => {
    setContextMomentId(null);
    props.onCreateBranch?.(momentId);
  };

  const handleKeyDown = (e: KeyboardEvent, momentId: string) => {
    if (props.disabled) return;
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      handleMomentClick(momentId);
    }
  };

  return (
    <div class="relative w-full" data-testid="session-timeline-scrubber">
      {/* Header: duration display */}
      <div class="flex items-center justify-between mb-2 px-1">
        <span class="text-xs font-medium text-secondary" role="heading" aria-level="2">
          Session Timeline
        </span>
        <span class="text-xs text-muted tabular-nums">
          {formatDuration(props.timeline.totalDuration)}
        </span>
      </div>

      {/* Timeline bar */}
      <div class="relative h-14 flex items-center">
        {/* Background track */}
        <div class="absolute inset-x-0 h-1 rounded-full bg-surface-hover" />

        {/* Progress fill */}
        <div
          class="absolute left-0 h-1 rounded-full bg-gradient-to-r from-brand-primary/60 to-brand-primary/80 transition-all duration-slow"
          style={{ width: `${currentMomentPosition()}%` }}
        />

        {/* Moment markers */}
        <For each={props.timeline.moments}>
          {(moment, momentIdx) => {
            const position = () => getMomentPosition(moment, props.timeline);
            const alignment = () => edgeAlignment(position());
            const isCurrent = () => moment.id === props.timeline.currentMomentId;
            const isHovered = () => hoveredMomentId() === moment.id;
            const icon = () => getMomentIcon(moment);
            const isFirst = () => momentIdx() === 0;
            const isLast = () => momentIdx() === props.timeline.moments.length - 1;
            const showLabel = () => isFirst() || isCurrent() || isLast();

            return (
              <div
                class={`absolute top-1/2 -translate-y-1/2 ${markerTranslateClass(alignment())} ${
                  contextMomentId() === moment.id ? 'z-30' : 'z-10'
                }`}
                style={{ left: `${position()}%` }}
              >
                {/* Clickable dot */}
                <button
                  onClick={() => handleMomentClick(moment.id)}
                  onContextMenu={e => handleContextMenu(e, moment.id)}
                  onMouseEnter={() => setHoveredMomentId(moment.id)}
                  onMouseLeave={() => setHoveredMomentId(null)}
                  onKeyDown={e => handleKeyDown(e, moment.id)}
                  disabled={props.disabled}
                  class={`
                    relative flex items-center justify-center
                    rounded-full transition-all duration-base
                    focus:outline-none focus-visible:ring-2 focus-visible:ring-brand-primary focus-visible:ring-offset-2 focus-visible:ring-offset-surface-page
                    ${props.disabled ? 'cursor-not-allowed opacity-50' : 'cursor-pointer'}
                    ${
                      isCurrent()
                        ? 'w-4 h-4 bg-brand-primary shadow-lg shadow-brand-primary/30'
                        : moment.isBranchPoint
                          ? 'w-3 h-3 bg-brand-primary/70 hover:bg-brand-primary hover:scale-125'
                          : 'w-2.5 h-2.5 bg-surface-card border border-bdr hover:bg-brand-primary/50 hover:scale-125'
                    }
                  `}
                  aria-label={`${moment.label} at ${formatMomentTime(moment.timestamp, startTime())}`}
                  data-testid={`moment-marker-${moment.id}`}
                  data-moment-icon={icon()}
                >
                  {/* Current moment pulse */}
                  <Show when={isCurrent()}>
                    <div class="absolute inset-0 rounded-full bg-brand-primary/40 animate-ping" />
                  </Show>
                </button>

                {/* Persistent timestamp label for first, current, and last moments */}
                <Show when={showLabel()}>
                  <div
                    class={`absolute top-full mt-1 max-w-[7rem] truncate whitespace-nowrap text-[10px] text-muted tabular-nums pointer-events-none ${timestampLabelClass(alignment())}`}
                    aria-hidden="true"
                    data-testid={`moment-time-label-${moment.id}`}
                  >
                    {formatMomentTime(moment.timestamp, startTime())}
                  </div>
                </Show>

                {/* Hover preview tooltip */}
                <Show when={isHovered() && !props.disabled}>
                  <div
                    class={`
                      absolute bottom-full mb-2 left-1/2 -translate-x-1/2
                      px-3 py-2 rounded-lg
                      bg-surface-overlay/95 border border-bdr
                      backdrop-blur-sm shadow-xl shadow-black/30
                      whitespace-nowrap
                      transition-opacity duration-base
                      z-20
                    `}
                    data-testid={`moment-tooltip-${moment.id}`}
                  >
                    <div class="text-xs font-medium text-primary">{moment.label}</div>
                    <div class="text-xs text-muted mt-0.5 tabular-nums">
                      {formatMomentTime(moment.timestamp, startTime())}
                    </div>
                    <Show when={moment.isBranchPoint}>
                      <div class="mt-1 text-xs text-brand">Fork point</div>
                    </Show>
                    {/* Tooltip arrow */}
                    <div
                      class="absolute top-full left-1/2 -translate-x-1/2 w-2 h-2 rotate-45 bg-surface-overlay/95 border-r border-b border-bdr -mt-1"
                      aria-hidden="true"
                    />
                  </div>
                </Show>

                {/* Context menu for branching */}
                <Show when={contextMomentId() === moment.id && moment.isBranchPoint}>
                  <div
                    class={`
                      absolute top-full mt-2 left-1/2 -translate-x-1/2
                      px-3 py-2 rounded-lg
                      bg-surface-overlay/95 border border-bdr
                      backdrop-blur-sm shadow-xl shadow-black/30
                      z-30
                    `}
                  >
                    <button
                      onClick={() => handleCreateBranch(moment.id)}
                      class="text-xs font-medium text-brand hover:text-brand-hover whitespace-nowrap transition-colors"
                    >
                      Fork here
                    </button>
                  </div>
                </Show>
              </div>
            );
          }}
        </For>
      </div>

      {/* Click-away handler for context menu */}
      <Show when={contextMomentId() !== null}>
        <div
          class="fixed inset-0 z-20"
          onClick={() => setContextMomentId(null)}
          aria-hidden="true"
        />
      </Show>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default SessionTimelineScrubber;
