/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AgentActivity -- Connected wrapper component.
 *
 * This component integrates with SSE events via the useActivityTimeline hook
 * to display real-time agent activity. Falls back to mock data when no
 * sessionId is provided or when running in mock mode.
 *
 * **M0.5 Implementation**: Bridges SSE events to ViewModels for live updates.
 *
 * Consumers can import `AgentActivity` with optional props:
 * - No props: Uses mock data (backwards compatible)
 * - sessionId: Subscribes to SSE events for the session
 */

import { createMemo, createSignal, Show, type Accessor } from 'solid-js';
import { useParams } from '@solidjs/router';

import { mockAgentEvents } from './mock-data';
import { AgentActivityView } from './AgentActivityView';
import { AgentActivityVM } from '../../viewmodel/agent-activity-vm';
import type { AgentEvent } from '../../viewmodel/agent-activity-vm';
import {
  useActivityTimeline,
  type SSEConnectionState,
} from '../../hooks/useActivityTimeline';
import type { ActivityCard } from '../../viewmodel/activity-timeline-vm';

/**
 * Props for the AgentActivity component.
 */
export interface AgentActivityProps {
  /**
   * Session ID to subscribe to for SSE events.
   * If undefined, uses mock data.
   */
  sessionId?: string;

  /**
   * Whether to use mock data instead of SSE subscription.
   * Defaults to true when sessionId is not provided.
   */
  useMockData?: boolean;
}

/**
 * Converts an ActivityCard from the timeline ViewModel to an AgentEvent
 * for the activity view.
 *
 * This bridges the two ViewModel formats during the M0.5 transition period.
 */
function activityCardToAgentEvent(card: ActivityCard): AgentEvent | null {
  // Format timestamp as HH:MM:SS
  const timestamp = card.timestamp.toLocaleTimeString('en-US', {
    hour12: false,
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
  });

  // Map ActivityCardType to AgentEvent type
  switch (card.type) {
    case 'thought': {
      const content = card.content as { text?: string };
      return {
        timestamp,
        type: 'thinking',
        content: content.text ?? 'Thinking...',
      };
    }
    case 'ran': {
      const content = card.content as {
        command?: string;
        output?: string;
        exitCode?: number;
      };
      const lastLine = content.output?.split('\n').slice(-1)[0];
      return {
        timestamp,
        type: 'tool',
        content: content.command ?? 'Running command...',
        ...(lastLine !== undefined && { lastLine }),
      };
    }
    case 'edited': {
      const content = card.content as { files?: Array<{ path: string; additions: number; deletions: number }> };
      const fileInfo = content.files?.[0];
      if (fileInfo) {
        return {
          timestamp,
          type: 'file_edit',
          content: `Modified ${fileInfo.path} (+${fileInfo.additions} -${fileInfo.deletions})`,
        };
      }
      return {
        timestamp,
        type: 'file_edit',
        content: 'Modified file',
      };
    }
    case 'read': {
      const content = card.content as { files?: Array<{ path: string }> };
      const fileInfo = content.files?.[0];
      return {
        timestamp,
        type: 'tool',
        content: fileInfo ? `Read ${fileInfo.path}` : 'Read file',
      };
    }
    case 'user': {
      const content = card.content as { message?: string };
      return {
        timestamp,
        type: 'thinking', // User input shown as a "thinking" style for now
        content: `User: ${content.message ?? ''}`,
      };
    }
    case 'completed':
    case 'deleted':
      // These types don't map directly to the current AgentEvent types
      // Skip them for now
      return null;
    default:
      return null;
  }
}

/**
 * Connected AgentActivity wrapper.
 *
 * Integrates with SSE events via useActivityTimeline hook when a sessionId
 * is provided. Falls back to mock data for backwards compatibility.
 */
export const AgentActivity = (props: AgentActivityProps = {}) => {
  // Get session ID from route params if not provided via props
  const params = useParams();
  const sessionIdFromRoute = () => params['id'];

  // Determine the effective session ID
  const effectiveSessionId = createMemo(() => {
    // Explicit prop takes precedence
    if (props.sessionId !== undefined) {
      return props.sessionId;
    }
    // Fall back to route param
    return sessionIdFromRoute();
  });

  // Determine if we should use mock data
  const shouldUseMock = createMemo(() => {
    // Explicit mock mode
    if (props.useMockData === true) {
      return true;
    }
    // If useMockData is false, never use mock
    if (props.useMockData === false) {
      return false;
    }
    // Default: use mock if no sessionId
    return !effectiveSessionId();
  });

  // Use the SSE hook when not in mock mode
  const {
    timeline,
    isLoading,
    error,
    connectionState,
    updateTrigger,
  } = useActivityTimeline(
    // Only pass sessionId when not using mock data
    () => (shouldUseMock() ? undefined : effectiveSessionId()),
    {
      autoSubscribe: true,
      onError: (err) => {
        console.error('[AgentActivity] SSE error:', err);
      },
      onConnectionStateChange: (state) => {
        console.log('[AgentActivity] Connection state:', state);
      },
    },
  );

  // Compute view props based on mode (mock vs SSE)
  const viewProps = createMemo(() => {
    if (shouldUseMock()) {
      // Use mock data (backwards compatible behavior)
      const events = mockAgentEvents as AgentEvent[];
      const vm = new AgentActivityVM({ events });
      return vm.viewProps;
    }

    // Use SSE data via the timeline ViewModel
    // Access updateTrigger to establish reactive dependency
    updateTrigger();

    const timelineVM = timeline();
    const cards = timelineVM.cards;

    // Convert ActivityCards to AgentEvents for the existing view
    const events: AgentEvent[] = cards
      .map(activityCardToAgentEvent)
      .filter((e): e is AgentEvent => e !== null);

    const vm = new AgentActivityVM({ events });
    return vm.viewProps;
  });

  // Connection status indicator for debugging/development
  const showConnectionStatus = () => {
    // Show status only in development or when there's an error
    const state = connectionState();
    return state === 'error' || state === 'reconnecting';
  };

  return (
    <div class="relative">
      <Show when={showConnectionStatus()}>
        <ConnectionStatusBadge state={connectionState()} />
      </Show>
      <Show when={isLoading() && !shouldUseMock()}>
        <LoadingIndicator />
      </Show>
      <AgentActivityView {...viewProps()} />
    </div>
  );
};

/**
 * Connection status badge component.
 */
function ConnectionStatusBadge(props: { state: SSEConnectionState }) {
  const stateColors: Record<SSEConnectionState, string> = {
    disconnected: 'bg-gray-500',
    connecting: 'bg-yellow-500',
    connected: 'bg-green-500',
    reconnecting: 'bg-orange-500',
    error: 'bg-red-500',
  };

  const stateLabels: Record<SSEConnectionState, string> = {
    disconnected: 'Disconnected',
    connecting: 'Connecting...',
    connected: 'Connected',
    reconnecting: 'Reconnecting...',
    error: 'Connection Error',
  };

  return (
    <div
      class={`absolute right-2 top-2 z-10 flex items-center gap-1 rounded px-2 py-1 text-xs text-white ${stateColors[props.state]}`}
    >
      <span class="h-2 w-2 rounded-full bg-white opacity-75" />
      {stateLabels[props.state]}
    </div>
  );
}

/**
 * Loading indicator component.
 */
function LoadingIndicator() {
  return (
    <div class="absolute inset-0 z-10 flex items-center justify-center bg-white/50">
      <div class="h-6 w-6 animate-spin rounded-full border-2 border-blue-500 border-t-transparent" />
    </div>
  );
}
