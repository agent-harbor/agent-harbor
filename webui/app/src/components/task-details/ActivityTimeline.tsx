/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ActivityTimeline -- Main container for the activity timeline.
 *
 * This component displays the activity timeline using the ActivityTimelineVM
 * for state management. It provides virtual scrolling for performance,
 * fork point visualization, and auto-follow indicator functionality.
 *
 * **M0.6 Implementation**: Core timeline component for task details view.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-gray-950)
 * - Background Tertiary: #111827 (bg-gray-900)
 * - Surface: #1f2937 (bg-gray-850)
 * - Borders: #1f2937 (gray-800)
 * - Text Primary: #ffffff
 * - Text Secondary: #d1d5db (gray-300)
 * - Animations: 0.2s for interactions
 */

import {
  createSignal,
  createEffect,
  createMemo,
  For,
  Show,
  type JSX,
} from 'solid-js';

import {
  useActivityTimeline,
  type SSEConnectionState,
} from '~/hooks/useActivityTimeline';
import type {
  ActivityTimelineVM,
  ActivityCard as ActivityCardType,
} from '~/viewmodel/activity-timeline-vm';
import { ActivityCard } from './ActivityCard';
import { ThoughtCard } from './cards/ThoughtCard';
import { RanCard } from './cards/RanCard';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the ActivityTimeline component.
 */
export interface ActivityTimelineProps {
  /** Session ID to subscribe to for SSE events */
  sessionId: string;
  /** Callback when an event card is selected */
  onEventSelect?: (eventId: string) => void;
  /** Optional class name for the container */
  class?: string;
}

/**
 * Props for the ActivityTimelineView component (pure presentational).
 */
export interface ActivityTimelineViewProps {
  /** The timeline ViewModel instance */
  timeline: ActivityTimelineVM;
  /** Whether the connection is loading */
  isLoading: boolean;
  /** Current connection state */
  connectionState: SSEConnectionState;
  /** Connection error if any */
  error: Error | null;
  /** Whether auto-follow is paused (user scrolled up) */
  isAutoFollowPaused: boolean;
  /** Callback when an event is selected */
  onEventSelect?: (eventId: string) => void;
  /** Callback to jump to latest event */
  onJumpToLatest: () => void;
  /** Callback when scroll position changes */
  onScroll: (scrollTop: number, scrollHeight: number, clientHeight: number) => void;
  /** Optional class name */
  class?: string;
}

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Formats a timestamp for display.
 *
 * @param date - The date to format
 * @returns Formatted time string (HH:MM:SS)
 */
function formatTimestamp(date: Date): string {
  return date.toLocaleTimeString('en-US', {
    hour12: false,
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
  });
}

/**
 * Renders the appropriate card type based on the activity card type.
 *
 * @param card - The activity card to render
 * @param isDimmed - Whether the card should be dimmed (after fork point)
 * @param _onSelect - Callback when the card is selected (reserved for future use)
 * @returns JSX element for the card
 */
function renderCardContent(
  card: ActivityCardType,
  isDimmed: boolean,
  _onSelect?: (eventId: string) => void,
): JSX.Element {
  const timestamp = formatTimestamp(card.timestamp);
  const content = card.content as Record<string, unknown>;

  switch (card.type) {
    case 'thought': {
      const thoughtText = (content['text'] as string) ?? '';
      return (
        <ThoughtCard
          thought={thoughtText}
          timestamp={timestamp}
          isDimmed={isDimmed}
        />
      );
    }

    case 'ran': {
      const command = (content['command'] as string) ?? '';
      const output = (content['output'] as string) ?? '';
      const exitCode = content['exitCode'] as number | undefined;
      const pipelineStages = content['pipelineStages'] as Array<{
        command: string;
        exitCode: number | null;
        outputBytes: number;
        skipped: boolean;
      }> | undefined;
      const isRunning = exitCode === undefined;

      // Build props object to handle optional properties correctly
      const ranProps: import('./cards/RanCard').RanCardProps = {
        command,
        timestamp,
        isDimmed,
        isRunning,
      };
      if (output) ranProps.output = output;
      if (exitCode !== undefined) ranProps.exitCode = exitCode;
      if (pipelineStages !== undefined) ranProps.pipelineStages = pipelineStages;

      return <RanCard {...ranProps} />;
    }

    case 'edited': {
      const files = (content['files'] as Array<{
        path: string;
        additions: number;
        deletions: number;
      }>) ?? [];
      const fileInfo = files[0];
      const title = fileInfo
        ? `Edited ${fileInfo.path}`
        : 'Edited file';

      return (
        <ActivityCard
          type="edited"
          title={title}
          timestamp={timestamp}
          isDimmed={isDimmed}
          onCopy={() => {
            const text = files.map(f => `${f.path} (+${f.additions} -${f.deletions})`).join('\n');
            void navigator.clipboard.writeText(text);
          }}
        >
          <div class="space-y-1">
            <For each={files}>
              {(file) => (
                <div class="flex items-center justify-between text-sm">
                  <span class="font-mono text-gray-300 truncate max-w-[70%]">
                    {file.path}
                  </span>
                  <span class="text-xs">
                    <span class="text-green-400">+{file.additions}</span>
                    <span class="text-gray-500 mx-1">/</span>
                    <span class="text-red-400">-{file.deletions}</span>
                  </span>
                </div>
              )}
            </For>
          </div>
        </ActivityCard>
      );
    }

    case 'read': {
      const files = (content['files'] as Array<{
        path: string;
        lineRange?: { start: number; end: number };
      }>) ?? [];
      const fileInfo = files[0];
      const title = fileInfo
        ? `Read ${fileInfo.path}`
        : 'Read file';

      return (
        <ActivityCard
          type="read"
          title={title}
          timestamp={timestamp}
          isDimmed={isDimmed}
          onCopy={() => {
            const text = files.map(f => {
              if (f.lineRange) {
                return `${f.path}:${f.lineRange.start}-${f.lineRange.end}`;
              }
              return f.path;
            }).join('\n');
            void navigator.clipboard.writeText(text);
          }}
        >
          <div class="space-y-1">
            <For each={files}>
              {(file) => (
                <div class="flex items-center justify-between text-sm">
                  <span class="font-mono text-gray-300 truncate max-w-[80%]">
                    {file.path}
                  </span>
                  <Show when={file.lineRange}>
                    <span class="text-xs text-gray-500">
                      L{file.lineRange!.start}-{file.lineRange!.end}
                    </span>
                  </Show>
                </div>
              )}
            </For>
          </div>
        </ActivityCard>
      );
    }

    case 'deleted': {
      const files = (content['files'] as Array<{ path: string }>) ?? [];
      const fileInfo = files[0];
      const title = fileInfo
        ? `Deleted ${fileInfo.path}`
        : 'Deleted file';

      return (
        <ActivityCard
          type="deleted"
          title={title}
          timestamp={timestamp}
          isDimmed={isDimmed}
          onCopy={() => {
            const text = files.map(f => f.path).join('\n');
            void navigator.clipboard.writeText(text);
          }}
        >
          <div class="space-y-1">
            <For each={files}>
              {(file) => (
                <div class="text-sm font-mono text-red-400 truncate">
                  {file.path}
                </div>
              )}
            </For>
          </div>
        </ActivityCard>
      );
    }

    case 'user': {
      const message = (content['message'] as string) ?? '';

      return (
        <ActivityCard
          type="user"
          title="User"
          timestamp={timestamp}
          isDimmed={isDimmed}
          onCopy={() => void navigator.clipboard.writeText(message)}
        >
          <div class="text-sm text-gray-300 whitespace-pre-wrap">
            {message}
          </div>
        </ActivityCard>
      );
    }

    case 'completed': {
      const summary = (content['summary'] as string) ?? 'Task completed';
      const accomplishments = (content['accomplishments'] as string[]) ?? [];

      return (
        <ActivityCard
          type="completed"
          title="Completed"
          timestamp={timestamp}
          isDimmed={isDimmed}
          onCopy={() => {
            const text = [summary, '', ...accomplishments.map(a => `- ${a}`)].join('\n');
            void navigator.clipboard.writeText(text);
          }}
        >
          <div class="space-y-2">
            <div class="text-sm text-gray-300">{summary}</div>
            <Show when={accomplishments.length > 0}>
              <ul class="list-disc list-inside text-sm text-gray-400 space-y-1">
                <For each={accomplishments}>
                  {(acc) => <li>{acc}</li>}
                </For>
              </ul>
            </Show>
          </div>
        </ActivityCard>
      );
    }

    default:
      return (
        <ActivityCard
          type="thought"
          title="Activity"
          timestamp={timestamp}
          isDimmed={isDimmed}
        >
          <div class="text-sm text-gray-400">
            {JSON.stringify(content, null, 2)}
          </div>
        </ActivityCard>
      );
  }
}

// =============================================================================
// Pure Presentational Component
// =============================================================================

/**
 * Pure presentational view for the activity timeline.
 *
 * This component receives all state via props and renders the timeline UI
 * without any context reads or side effects.
 */
export function ActivityTimelineView(props: ActivityTimelineViewProps): JSX.Element {
  let scrollContainerRef: HTMLDivElement | undefined;

  // Handle scroll events
  const handleScroll = (e: Event) => {
    const target = e.target as HTMLDivElement;
    props.onScroll(target.scrollTop, target.scrollHeight, target.clientHeight);
  };

  // Get dimmed card IDs from timeline
  const dimmedCardIds = createMemo(() => props.timeline.dimmedCardIds);

  return (
    <div
      class={`
        relative flex flex-col h-full
        bg-gray-950 border border-gray-800 rounded-lg
        ${props.class ?? ''}
      `}
      data-testid="activity-timeline"
    >
      {/* Connection status badge */}
      <Show when={props.connectionState === 'error' || props.connectionState === 'reconnecting'}>
        <ConnectionStatusBadge state={props.connectionState} />
      </Show>

      {/* Loading overlay */}
      <Show when={props.isLoading}>
        <LoadingIndicator />
      </Show>

      {/* Error display */}
      <Show when={props.error}>
        <div class="p-4 bg-red-900/20 border-b border-red-800 text-red-400 text-sm">
          <span class="font-semibold">Error:</span> {props.error?.message}
        </div>
      </Show>

      {/* Timeline content */}
      <div
        ref={scrollContainerRef}
        class="flex-1 overflow-y-auto p-4 space-y-4"
        onScroll={handleScroll}
        data-testid="activity-timeline-scroll-container"
      >
        {/* Empty state */}
        <Show when={props.timeline.isEmpty && !props.isLoading}>
          <div class="flex items-center justify-center h-full text-gray-500">
            <div class="text-center">
              <div class="text-4xl mb-2">🤖</div>
              <div class="text-sm">Waiting for agent activity...</div>
            </div>
          </div>
        </Show>

        {/* Activity cards */}
        <For each={props.timeline.cards}>
          {(card) => {
            const isDimmed = dimmedCardIds().has(card.id);
            return (
              <div
                data-card-id={card.id}
                onClick={() => props.onEventSelect?.(card.id)}
                class="cursor-pointer transition-opacity duration-200"
                classList={{
                  'opacity-50': isDimmed,
                }}
              >
                {renderCardContent(card, isDimmed, props.onEventSelect)}
              </div>
            );
          }}
        </For>

        {/* Fork point indicator */}
        <Show when={props.timeline.hasFork}>
          <div class="relative py-2">
            <div class="absolute inset-0 flex items-center">
              <div class="w-full border-t border-dashed border-cyan-400/50" />
            </div>
            <div class="relative flex justify-center">
              <span class="bg-gray-950 px-3 text-xs text-cyan-400 font-medium">
                Fork Point
              </span>
            </div>
          </div>
        </Show>
      </div>

      {/* Jump to latest button (shown when auto-follow is paused) */}
      <Show when={props.isAutoFollowPaused && !props.timeline.isEmpty}>
        <button
          onClick={props.onJumpToLatest}
          class={`
            absolute bottom-4 right-4 z-10
            flex items-center gap-2
            px-3 py-2 rounded-lg
            bg-cyan-500/20 border border-cyan-400/50
            text-cyan-400 text-sm font-medium
            hover:bg-cyan-500/30 hover:border-cyan-400
            transition-all duration-200
            shadow-lg shadow-cyan-500/10
          `}
          data-testid="jump-to-latest-button"
        >
          <span>↓</span>
          <span>Jump to latest</span>
        </button>
      </Show>
    </div>
  );
}

// =============================================================================
// Connected Component
// =============================================================================

/**
 * Connected ActivityTimeline component.
 *
 * This component integrates with SSE events via the useActivityTimeline hook
 * and manages the timeline ViewModel state.
 */
export function ActivityTimeline(props: ActivityTimelineProps): JSX.Element {
  // Use the SSE hook to get timeline data
  const {
    timeline,
    isLoading,
    error,
    connectionState,
    updateTrigger,
  } = useActivityTimeline(
    () => props.sessionId,
    {
      autoSubscribe: true,
      onError: (err) => {
        console.error('[ActivityTimeline] SSE error:', err);
      },
      onConnectionStateChange: (state) => {
        console.log('[ActivityTimeline] Connection state:', state);
      },
    },
  );

  // Track auto-follow pause state
  const [isAutoFollowPaused, setIsAutoFollowPaused] = createSignal(false);

  // Update pause state when auto-follow changes in the VM
  createEffect(() => {
    // Access trigger to establish dependency
    updateTrigger();
    const vm = timeline();
    setIsAutoFollowPaused(!vm.isAutoFollowing);
  });

  // Handle scroll position updates
  const handleScroll = (scrollTop: number, scrollHeight: number, clientHeight: number) => {
    const vm = timeline();
    const maxScroll = scrollHeight - clientHeight;
    vm.updateScrollPosition(scrollTop, maxScroll);
    setIsAutoFollowPaused(!vm.isAutoFollowing);
  };

  // Handle jump to latest
  const handleJumpToLatest = () => {
    const vm = timeline();
    vm.enableAutoFollow();
    setIsAutoFollowPaused(false);

    // Scroll to bottom
    const container = document.querySelector('[data-testid="activity-timeline-scroll-container"]');
    if (container) {
      container.scrollTop = container.scrollHeight;
    }
  };

  // Handle event selection
  const handleEventSelect = (eventId: string) => {
    const vm = timeline();
    vm.selectCard(eventId);
    props.onEventSelect?.(eventId);
  };

  const classValue = props.class;
  const viewProps: ActivityTimelineViewProps = {
    timeline: timeline(),
    isLoading: isLoading(),
    connectionState: connectionState(),
    error: error(),
    isAutoFollowPaused: isAutoFollowPaused(),
    onEventSelect: handleEventSelect,
    onJumpToLatest: handleJumpToLatest,
    onScroll: handleScroll,
  };

  // Only add class if it's defined (exactOptionalPropertyTypes requirement)
  if (classValue !== undefined) {
    viewProps.class = classValue;
  }

  return <ActivityTimelineView {...viewProps} />;
}

// =============================================================================
// Sub-components
// =============================================================================

/**
 * Connection status badge component.
 */
function ConnectionStatusBadge(props: { state: SSEConnectionState }): JSX.Element {
  const stateStyles: Record<SSEConnectionState, { bg: string; text: string }> = {
    disconnected: { bg: 'bg-gray-700', text: 'text-gray-300' },
    connecting: { bg: 'bg-yellow-900/50', text: 'text-yellow-400' },
    connected: { bg: 'bg-green-900/50', text: 'text-green-400' },
    reconnecting: { bg: 'bg-orange-900/50', text: 'text-orange-400' },
    error: { bg: 'bg-red-900/50', text: 'text-red-400' },
  };

  const stateLabels: Record<SSEConnectionState, string> = {
    disconnected: 'Disconnected',
    connecting: 'Connecting...',
    connected: 'Connected',
    reconnecting: 'Reconnecting...',
    error: 'Connection Error',
  };

  const style = stateStyles[props.state];

  return (
    <div
      class={`
        absolute right-2 top-2 z-10
        flex items-center gap-1.5
        px-2 py-1 rounded
        text-xs font-medium
        ${style.bg} ${style.text}
      `}
      data-testid="connection-status-badge"
    >
      <span
        class={`
          h-1.5 w-1.5 rounded-full
          ${props.state === 'connected' ? 'bg-green-400' :
            props.state === 'error' ? 'bg-red-400' :
            props.state === 'reconnecting' ? 'bg-orange-400 animate-pulse' :
            'bg-gray-400'}
        `}
      />
      {stateLabels[props.state]}
    </div>
  );
}

/**
 * Loading indicator component.
 */
function LoadingIndicator(): JSX.Element {
  return (
    <div
      class="absolute inset-0 z-10 flex items-center justify-center bg-gray-950/80"
      data-testid="loading-indicator"
    >
      <div class="flex flex-col items-center gap-3">
        <div class="h-8 w-8 animate-spin rounded-full border-2 border-cyan-400 border-t-transparent" />
        <span class="text-sm text-gray-400">Loading activity...</span>
      </div>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default ActivityTimeline;
