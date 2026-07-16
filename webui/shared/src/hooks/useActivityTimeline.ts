/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SSE-to-ViewModel Adapter Hook: useActivityTimeline
 *
 * This hook bridges SSE events to the ActivityTimelineVM, providing reactive
 * state management for the agent activity timeline component.
 *
 * **Architecture Pattern**: The hook subscribes to SSE events for a session,
 * converts them to the format expected by ActivityTimelineVM, and maintains
 * reactive SolidJS signals for the View layer to consume.
 *
 * **Key Responsibilities**:
 * - Subscribe to SSE events for a session
 * - Convert SSE events (ThinkingEvent, ToolExecutionEvent, FileEditEvent, etc.)
 *   to ActivityCard format
 * - Manage ActivityTimelineVM lifecycle
 * - Handle connection errors and reconnection
 * - Provide loading and error states
 *
 * **Usage**:
 * ```typescript
 * const { timeline, isLoading, error, connectionState } = useActivityTimeline(sessionId);
 *
 * // Access timeline state
 * const cards = timeline().cards;
 * const isAutoFollowing = timeline().isAutoFollowing;
 * ```
 */

import { createSignal, createEffect, onCleanup, createMemo, type Accessor } from 'solid-js';
import type { SessionEventSubscriber } from '../lib/sse-manager.js';
import {
  type SessionEvent,
  type LogEvent,
  type ThinkingEvent,
  type ToolExecutionEvent,
  type FileEditEvent,
  type SessionFileReadEvent,
  type SessionUserInputEvent,
  type SessionTurnCompleteEvent,
  type LlmRequestEvent,
  type DelegationEvent,
  type OrchestrationEvent,
  type SessionAgentQuestionEvent,
  isThinkingEvent,
  isToolExecutionEvent,
  isFileEditEvent,
  isFileReadEvent,
  isUserInputEvent,
  isTurnCompleteEvent,
  isStatusEvent,
  isLlmRequestEvent,
  isSubAgentEvent,
  isDelegationEvent,
  isOrchestrationEvent,
  isAgentQuestionEvent,
  isLogEvent,
  isLinkSpansEvent,
  type LinkSpansEvent,
} from '../api.js';
import { ActivityTimelineVM, type ActivityCard } from '../viewmodel/activity-timeline-vm.js';
import { SubAgentCardVM } from '../viewmodel/sub-agent-card-vm.js';
import { SPAN_ACTIVITY } from '../lib/hit-test.js';
import { normalizeLinkSpans } from '../lib/linkify.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Connection state for SSE subscription.
 *
 * - 'disconnected': Not connected to SSE
 * - 'connecting': Attempting to connect
 * - 'connected': Actively receiving events
 * - 'reconnecting': Lost connection, attempting to reconnect
 * - 'error': Connection failed with error
 */
export type SSEConnectionState =
  | 'disconnected'
  | 'connecting'
  | 'connected'
  | 'reconnecting'
  | 'error';

/**
 * Return type for the useActivityTimeline hook.
 */
export interface UseActivityTimelineResult {
  /** Accessor to the ActivityTimelineVM instance */
  timeline: Accessor<ActivityTimelineVM>;

  /** Whether the hook is in initial loading state */
  isLoading: Accessor<boolean>;

  /** Current connection error (null if no error) */
  error: Accessor<Error | null>;

  /** Current SSE connection state */
  connectionState: Accessor<SSEConnectionState>;

  /** Trigger for reactive updates (incremented on each event) */
  updateTrigger: Accessor<number>;

  /** Manually trigger reconnection */
  reconnect: () => void;
}

/**
 * Options for the useActivityTimeline hook.
 */
export interface UseActivityTimelineOptions {
  /** Initial events to populate the timeline (e.g., from SSR pre-population) */
  initialEvents?: SessionEvent[] | Accessor<SessionEvent[]>;

  /** Whether to auto-subscribe on mount (default: true) */
  autoSubscribe?: boolean;

  /** Callback when connection state changes */
  onConnectionStateChange?: (state: SSEConnectionState) => void;

  /** Callback when an error occurs */
  onError?: (error: Error) => void;

  /** Host-provided SSE subscription bridge. */
  subscribeToSessionEvents?: SessionEventSubscriber | undefined;
}

// =============================================================================
// Event Conversion Utilities
// =============================================================================

/**
 * Generates a unique ID for an activity card based on event data.
 *
 * Uses timestamp, event type, and a deterministic event hash.
 */
function hashString(value: string): string {
  let hash = 2166136261;
  for (let i = 0; i < value.length; i += 1) {
    hash ^= value.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return (hash >>> 0).toString(36);
}

function generateCardId(event: SessionEvent): string {
  const ts = eventTimestampKey(event);
  return `card-${event.type}-${ts}-${hashString(JSON.stringify(event))}`;
}

function validDate(date: Date): Date | null {
  return Number.isFinite(date.getTime()) ? date : null;
}

function dateFromEpochNumber(value: number): Date | null {
  if (!Number.isFinite(value)) return null;

  // Historical REST events used epoch seconds, while current live session
  // ingestion emits epoch milliseconds for several event families. Accept both
  // so durable recordings and live SSE produce valid activity cards.
  const millis = Math.abs(value) >= 1_000_000_000_000 ? value : value * 1000;
  return validDate(new Date(millis));
}

function dateFromTimestampValue(value: unknown): Date | null {
  if (value instanceof Date) {
    return validDate(value);
  }

  if (typeof value === 'number') {
    return dateFromEpochNumber(value);
  }

  if (typeof value === 'string') {
    const trimmed = value.trim();
    if (!trimmed) return null;

    if (/^-?\d+(?:\.\d+)?$/.test(trimmed)) {
      return dateFromEpochNumber(Number(trimmed));
    }

    return validDate(new Date(trimmed));
  }

  return null;
}

function eventDate(event: { ts?: unknown; timestamp?: unknown }): Date {
  return dateFromTimestampValue(event.ts) ?? dateFromTimestampValue(event.timestamp) ?? new Date();
}

function eventTimestampKey(event: SessionEvent): string {
  return eventDate(event).toISOString();
}

function eventTimestamp(event: DelegationEvent | OrchestrationEvent): Date {
  return eventDate(event);
}

function isObjectRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null;
}

function normalizedString(value: unknown): string {
  return typeof value === 'string' ? value.trim() : '';
}

function normalizedOrchestrationKind(value: unknown): string {
  const kind = normalizedString(value) || 'session_event';
  return kind.startsWith('session_log_') ? 'session_log' : kind;
}

/**
 * Returns a stable key for activity records that can arrive through more than
 * one route. Durable REST timeline hydration and live SSE replay use different
 * event envelopes for the same log records, so card IDs alone are not enough.
 */
export function activityCardDedupKey(
  card: ActivityCard,
  fallbackSessionId?: string | undefined,
): string {
  if (card.type !== 'orchestration' || !isObjectRecord(card.content)) {
    return `id:${card.id}`;
  }

  const content = card.content;
  const kind = normalizedOrchestrationKind(content['kind']);
  const targetSessionId = normalizedString(content['targetSessionId']) || fallbackSessionId || '';
  const description = normalizedString(content['description']);
  return ['orchestration', kind, card.timestamp.toISOString(), targetSessionId, description].join(
    '\u0001',
  );
}

/**
 * Converts a ThinkingEvent to ActivityCard content.
 */
function convertThinkingEvent(event: ThinkingEvent): ActivityCard {
  return {
    id: generateCardId(event),
    type: 'thought',
    timestamp: eventDate(event),
    content: { text: event.thought },
  };
}

/**
 * Converts a ToolExecutionEvent to ActivityCard content.
 *
 * Handles tool execution with optional output metrics and pipeline stages.
 */
function convertToolExecutionEvent(event: ToolExecutionEvent): ActivityCard {
  // Build command description from tool name and args
  const command = buildCommandDescription(event);

  return {
    id: generateCardId(event),
    type: 'ran',
    timestamp: eventDate(event),
    content: {
      command,
      output: event.tool_output ?? event.last_line ?? '',
      ...(event.exit_code !== undefined ? { exitCode: event.exit_code } : {}),
      duration: 0, // Duration not provided in SSE events; could be calculated from timestamps
      // Extended properties from M0.3 event types
      pipelineStages: event.pipeline_stages,
      outputMetrics: event.output_metrics,
    },
  };
}

/**
 * Builds a human-readable command description from tool execution event.
 */
function buildCommandDescription(event: ToolExecutionEvent): string {
  const toolName = event.tool_name;
  const args = event.tool_args;

  // Shell/bash-like tools: show the ACTUAL command line the tool ran (e.g.
  // `echo "hello" > out.txt`) instead of the tool name. Agent frameworks vary
  // in casing and naming (Claude Code's `Bash`, Codex's shell call, etc.), so
  // the match is case-insensitive and covers the same tool set as the TUI's
  // `is_bash_like_tool` — keeping the RAN card consistent across both surfaces.
  const lowerToolName = toolName.toLowerCase();
  if (
    lowerToolName === 'bash' ||
    lowerToolName === 'shell' ||
    lowerToolName === 'execute' ||
    lowerToolName === 'terminal' ||
    lowerToolName === 'run_command'
  ) {
    const cmd = args['command'] || args['cmd'] || '';
    return typeof cmd === 'string' ? cmd : JSON.stringify(cmd);
  }

  if (toolName === 'read' || toolName === 'Read') {
    const path = args['file_path'] || args['path'] || '';
    return `Read ${path}`;
  }

  if (toolName === 'write' || toolName === 'Write') {
    const path = args['file_path'] || args['path'] || '';
    return `Write ${path}`;
  }

  if (toolName === 'edit' || toolName === 'Edit') {
    const path = args['file_path'] || args['path'] || '';
    return `Edit ${path}`;
  }

  // Default: tool_name with simplified args
  const argStr = Object.keys(args).length > 0 ? ` (${Object.keys(args).join(', ')})` : '';
  return `${toolName}${argStr}`;
}

/**
 * Converts a FileEditEvent to ActivityCard content.
 */
function convertFileEditEvent(event: FileEditEvent): ActivityCard {
  return {
    id: generateCardId(event),
    type: 'edited',
    timestamp: eventDate(event),
    content: {
      files: [
        {
          path: event.file_path,
          additions: event.lines_added ?? 0,
          deletions: event.lines_removed ?? 0,
        },
      ],
    },
  };
}

/**
 * Converts a SessionFileReadEvent to ActivityCard content.
 */
function convertFileReadEvent(event: SessionFileReadEvent): ActivityCard {
  return {
    id: generateCardId(event),
    type: 'read',
    timestamp: eventDate(event),
    content: {
      files: [
        {
          path: event.file_path,
          lineRange:
            event.start_line && event.end_line
              ? { start: event.start_line, end: event.end_line }
              : undefined,
        },
      ],
    },
  };
}

/**
 * Converts a SessionUserInputEvent to ActivityCard content.
 */
function convertUserInputEvent(event: SessionUserInputEvent): ActivityCard {
  return {
    id: generateCardId(event),
    type: 'user',
    timestamp: eventDate(event),
    content: {
      message: event.content,
      isConfirmed: true, // User input events from SSE are already confirmed
    },
  };
}

/**
 * Converts a SessionTurnCompleteEvent to ActivityCard content.
 */
function convertTurnCompleteEvent(event: SessionTurnCompleteEvent): ActivityCard {
  return {
    id: generateCardId(event),
    type: 'completed',
    timestamp: eventDate(event),
    content: {
      summary: `Turn completed: ${event.stop_reason}`,
      accomplishments: [
        `Input tokens: ${event.input_tokens}`,
        `Output tokens: ${event.output_tokens}`,
      ],
    },
  };
}

/**
 * Converts a LlmRequestEvent to ActivityCard content.
 */
function convertLlmRequestEvent(event: LlmRequestEvent): ActivityCard {
  return {
    id: `llm-request-${eventTimestampKey(event)}`,
    type: 'llm-request',
    timestamp: eventDate(event),
    content: {
      model: event.model,
      messageCount: event.messageCount,
      responseSummary: event.responseSummary,
      hasToolCalls: event.hasToolCalls,
      inputTokens: event.inputTokens,
      outputTokens: event.outputTokens,
      isSessionTied: event.isSessionTied,
      rawTimestamp: event.timestamp,
    },
  };
}

function convertDelegationEvent(event: DelegationEvent): ActivityCard {
  return {
    id: generateCardId(event),
    type: 'delegation',
    timestamp: eventTimestamp(event),
    content: {
      kind: event.kind,
      description: event.description ?? '',
      activeSubAgents: event.activeSubAgents,
      totalSubAgents: event.totalSubAgents,
    },
  };
}

function convertOrchestrationEvent(event: OrchestrationEvent): ActivityCard {
  return {
    id: generateCardId(event),
    type: 'orchestration',
    timestamp: eventTimestamp(event),
    content: {
      kind: event.kind,
      targetSessionId: event.targetSessionId,
      description: event.description ?? event.kind,
    },
  };
}

function convertLogEvent(event: LogEvent): ActivityCard {
  const level = event.level?.trim() || 'info';
  return {
    id: generateCardId(event),
    type: 'orchestration',
    timestamp: eventDate(event),
    content: {
      kind: `session_log_${level}`,
      targetSessionId: event.sessionId,
      description: event.message,
    },
  };
}

/**
 * Converts a SessionAgentQuestionEvent to ActivityCard content.
 *
 * The card is keyed by the originating request id so it is stable across
 * re-renders and correlates with the answer-submission target. The agent is
 * STOPPED on this question, so the card carries the blocked treatment and the
 * per-kind controls (radio / checkboxes / free-text / approve-reject).
 */
function convertAgentQuestionEvent(event: SessionAgentQuestionEvent): ActivityCard {
  return {
    id: `agent-question-${event.request}`,
    type: 'agent-question',
    timestamp: eventDate(event),
    content: {
      request: event.request,
      kind: event.kind,
      prompt: event.prompt,
      options: event.options ?? [],
    },
  };
}

/**
 * Converts an SSE SessionEvent to an ActivityCard.
 *
 * Returns null for events that don't map to activity cards (e.g., status, log, progress).
 */
export function convertSessionEventToCard(event: SessionEvent): ActivityCard | null {
  if (isAgentQuestionEvent(event)) {
    return convertAgentQuestionEvent(event);
  }

  if (isLogEvent(event)) {
    return convertLogEvent(event);
  }

  if (isThinkingEvent(event)) {
    return convertThinkingEvent(event);
  }

  if (isToolExecutionEvent(event)) {
    return convertToolExecutionEvent(event);
  }

  if (isFileEditEvent(event)) {
    return convertFileEditEvent(event);
  }

  if (isFileReadEvent(event)) {
    return convertFileReadEvent(event);
  }

  if (isUserInputEvent(event)) {
    return convertUserInputEvent(event);
  }

  if (isTurnCompleteEvent(event)) {
    return convertTurnCompleteEvent(event);
  }

  if (isLlmRequestEvent(event)) {
    return convertLlmRequestEvent(event);
  }

  if (isDelegationEvent(event)) {
    return convertDelegationEvent(event);
  }

  if (isOrchestrationEvent(event)) {
    return convertOrchestrationEvent(event);
  }

  // Plan events, diff events, status events, and progress events are not
  // converted to activity cards directly.
  return null;
}

/**
 * Card types that carry free-form activity text the executor's path resolver
 * can linkify (thought text, command output). A `link_spans` event applies to
 * the most recent such card (the resolver emits the spans immediately after the
 * text they annotate).
 */
const ACTIVITY_TEXT_CARD_TYPES = new Set<ActivityCard['type']>(['thought', 'ran']);

/** Whether a card carries linkable activity text (thought / command output). */
export function isActivityTextCard(card: ActivityCard): boolean {
  return ACTIVITY_TEXT_CARD_TYPES.has(card.type);
}

/**
 * Merge an activity `link_spans` event onto a card's content, returning a new
 * card with a normalized `linkSpans` array. Only `SPAN_ACTIVITY` batches apply
 * to activity cards; terminal spans (xterm.js, M8) are ignored here.
 */
export function applyActivitySpansToCard(card: ActivityCard, event: LinkSpansEvent): ActivityCard {
  const spans = normalizeLinkSpans(event.spans);
  const content = { ...(card.content as Record<string, unknown>), linkSpans: spans };
  return { ...card, content };
}

/**
 * Build activity cards from an ordered event list, attaching each activity
 * `link_spans` event to the most recently produced activity-text card. Used for
 * batch hydration (initial REST events / catch-up) and the test utilities so
 * the linkification is identical to the live SSE path.
 */
export function buildCardsWithLinkSpans(events: SessionEvent[]): ActivityCard[] {
  const cards: ActivityCard[] = [];
  let lastActivityIndex = -1;
  for (const event of events) {
    if (isLinkSpansEvent(event)) {
      if (event.source === SPAN_ACTIVITY && lastActivityIndex >= 0) {
        cards[lastActivityIndex] = applyActivitySpansToCard(cards[lastActivityIndex]!, event);
      }
      continue;
    }
    const card = convertSessionEventToCard(event);
    if (!card) continue;
    cards.push(card);
    if (isActivityTextCard(card)) {
      lastActivityIndex = cards.length - 1;
    }
  }
  return cards;
}

// =============================================================================
// Hook Implementation
// =============================================================================

/**
 * React-style hook for SolidJS that manages SSE-to-ViewModel integration.
 *
 * Subscribes to SSE events for a session and maintains an ActivityTimelineVM
 * that the View layer can use for rendering.
 *
 * @param sessionId - The session ID to subscribe to (or undefined to skip subscription)
 * @param options - Configuration options
 * @returns Object containing timeline, loading state, error state, and connection state
 */
export function useActivityTimeline(
  sessionId: Accessor<string | undefined>,
  options: UseActivityTimelineOptions = {},
): UseActivityTimelineResult {
  const {
    autoSubscribe = true,
    onConnectionStateChange,
    onError,
    subscribeToSessionEvents,
  } = options;

  // Create the ActivityTimelineVM instance
  // We use a mutable reference since the VM is stateful
  const timelineVM = new ActivityTimelineVM({
    onCardSelect: _cardId => {
      // Trigger reactive update when selection changes
      triggerUpdate();
    },
    onScrollRequest: _cardId => {
      // View layer handles actual scrolling
      triggerUpdate();
    },
    onAutoFollowChange: _isFollowing => {
      triggerUpdate();
    },
    onForkChange: _position => {
      triggerUpdate();
    },
    onSearchChange: _state => {
      triggerUpdate();
    },
  });

  // Sub-agent VM map: accumulates inner events per sub-agent
  const subAgentVMs = new Map<string, SubAgentCardVM>();

  // Reactive signals
  const [isLoading, setIsLoading] = createSignal(true);
  const [error, setError] = createSignal<Error | null>(null);
  const [connectionState, setConnectionState] = createSignal<SSEConnectionState>('disconnected');
  const [updateTrigger, setUpdateTrigger] = createSignal(0);
  const [hasInitialEventData, setHasInitialEventData] = createSignal(false);

  // Unsubscribe function ref
  let unsubscribe: (() => void) | null = null;

  let connectionCheckTimeout: ReturnType<typeof setTimeout> | null = null;
  const hydratedInitialEventKeys = new Set<string>();
  const renderedCardKeys = new Set<string>();

  // The id of the most recent activity-text card (thought / command output).
  // A `link_spans` event applies to this card (the resolver emits spans right
  // after the text they annotate).
  let lastActivityCardId: string | null = null;

  /**
   * Attach an activity `link_spans` event to the most recent activity-text
   * card, re-rendering it with the resolved links. Returns true if applied.
   */
  function applyLinkSpansEvent(event: LinkSpansEvent): boolean {
    if (event.source !== SPAN_ACTIVITY || lastActivityCardId === null) return false;
    const card = timelineVM.getCard(lastActivityCardId);
    if (!card) return false;
    timelineVM.updateCard(applyActivitySpansToCard(card, event));
    return true;
  }

  /**
   * Trigger a reactive update.
   */
  function triggerUpdate() {
    setUpdateTrigger(n => n + 1);
  }

  function initialEvents(): SessionEvent[] {
    const configured = options.initialEvents;
    return typeof configured === 'function' ? configured() : (configured ?? []);
  }

  function eventKey(event: SessionEvent): string {
    return JSON.stringify(event);
  }

  function addCardIfNew(card: ActivityCard): boolean {
    const key = activityCardDedupKey(card, sessionId());
    if (renderedCardKeys.has(key)) return false;
    renderedCardKeys.add(key);
    timelineVM.addCard(card);
    if (isActivityTextCard(card)) {
      lastActivityCardId = card.id;
    }
    return true;
  }

  function hydrateInitialEvents(events: SessionEvent[]) {
    if (events.length === 0) return;

    let changed = false;
    for (const event of events) {
      const key = eventKey(event);
      if (hydratedInitialEventKeys.has(key)) continue;
      hydratedInitialEventKeys.add(key);

      if (isLinkSpansEvent(event)) {
        if (applyLinkSpansEvent(event)) changed = true;
        continue;
      }

      const card = convertSessionEventToCard(event);
      if (card && addCardIfNew(card)) {
        changed = true;
      }
    }

    setHasInitialEventData(true);
    setIsLoading(false);
    if (changed) {
      triggerUpdate();
    }
  }

  /**
   * Update connection state and notify callback.
   */
  function updateConnectionState(state: SSEConnectionState) {
    setConnectionState(state);
    onConnectionStateChange?.(state);
  }

  /**
   * Handle an SSE event by converting it and adding to the timeline.
   */
  function handleSSEEvent(event: SessionEvent) {
    // Update connection state to connected on first event
    if (connectionState() !== 'connected') {
      updateConnectionState('connected');
      setIsLoading(false);
    }

    // Handle status events separately (they don't create cards)
    if (isStatusEvent(event)) {
      // Status events might indicate session completion/failure
      // which could be used to update UI state
      triggerUpdate();
      return;
    }

    // Click-to-open source map: attach the resolved link spans to the most
    // recent activity-text card so its detected paths render as links.
    if (isLinkSpansEvent(event)) {
      if (applyLinkSpansEvent(event)) {
        triggerUpdate();
      }
      resetConnectionCheck();
      return;
    }

    // Handle sub-agent events: accumulate inner events per sub-agent,
    // then create/update a single card per sub-agent ID.
    if (isSubAgentEvent(event)) {
      let vm = subAgentVMs.get(event.subAgentId);
      if (!vm) {
        vm = new SubAgentCardVM(event.subAgentId, event.parentSessionId);
        subAgentVMs.set(event.subAgentId, vm);
      }
      vm.addEvent(event.innerEvent);

      const subAgentCard: ActivityCard = {
        id: `sub-agent-${event.subAgentId}`,
        type: 'sub-agent',
        timestamp: eventDate(event),
        content: {
          subAgentId: vm.subAgentId,
          parentSessionId: vm.parentSessionId,
          latestActivity: vm.latestActivity,
          activityLines: vm.activityLines,
          status: vm.status,
          eventCount: vm.eventCount,
          isActive: vm.isActive,
        },
      };

      // Update in-place if already exists, otherwise add new
      if (!timelineVM.updateCard(subAgentCard)) {
        timelineVM.addCard(subAgentCard);
      }
      triggerUpdate();
      resetConnectionCheck();
      return;
    }

    // Convert event to activity card
    const card = convertSessionEventToCard(event);
    if (card && addCardIfNew(card)) {
      triggerUpdate();
    }

    // Reset connection check timer
    resetConnectionCheck();
  }

  /**
   * Handle SSE connection error.
   */
  function handleSSEError(err: Error) {
    setError(err);
    updateConnectionState('error');
    setIsLoading(false);
    onError?.(err);
  }

  /**
   * Reset the connection check timer.
   *
   * If no events are received within a timeout period, we consider
   * the connection potentially stale.
   */
  function resetConnectionCheck() {
    if (connectionCheckTimeout) {
      clearTimeout(connectionCheckTimeout);
    }

    // After 30 seconds of no events, consider connection potentially stale
    // (but don't disconnect - the session might just be idle)
    connectionCheckTimeout = setTimeout(() => {
      // Only warn if we were connected and haven't received events
      if (connectionState() === 'connected') {
        console.log('[useActivityTimeline] No events received for 30s - connection may be stale');
      }
    }, 30000);
  }

  /**
   * Subscribe to SSE events for the session.
   */
  function subscribe(sid: string) {
    // Clean up any existing subscription
    if (unsubscribe) {
      unsubscribe();
      unsubscribe = null;
    }

    setIsLoading(!(timelineVM.hasCards || hasInitialEventData()));
    setError(null);
    updateConnectionState('connecting');

    try {
      if (!subscribeToSessionEvents) {
        setIsLoading(false);
        updateConnectionState('disconnected');
        return;
      }

      unsubscribe = subscribeToSessionEvents(sid, handleSSEEvent);

      // Mark as connected after a brief delay if no events have arrived
      // (the connection is open but may not have events yet)
      setTimeout(() => {
        if (connectionState() === 'connecting') {
          updateConnectionState('connected');
          setIsLoading(false);
        }
      }, 1000);
    } catch (err) {
      handleSSEError(err instanceof Error ? err : new Error(String(err)));
    }
  }

  /**
   * Manually trigger reconnection.
   */
  function reconnect() {
    const sid = sessionId();
    if (sid) {
      updateConnectionState('reconnecting');
      subscribe(sid);
    }
  }

  /**
   * Clean up resources.
   */
  function cleanup() {
    if (unsubscribe) {
      unsubscribe();
      unsubscribe = null;
    }
    if (connectionCheckTimeout) {
      clearTimeout(connectionCheckTimeout);
      connectionCheckTimeout = null;
    }
    updateConnectionState('disconnected');
  }

  createEffect(() => {
    hydrateInitialEvents(initialEvents());
  });

  // Effect to manage subscription based on sessionId changes
  createEffect(() => {
    const sid = sessionId();

    if (sid && autoSubscribe) {
      subscribe(sid);
    } else {
      cleanup();
    }
  });

  // Cleanup on unmount
  onCleanup(cleanup);

  // Return a memo that always returns the same VM instance
  // but triggers updates when the trigger signal changes
  const timeline = createMemo(() => {
    // Access trigger to establish dependency
    updateTrigger();
    return timelineVM;
  });

  return {
    timeline,
    isLoading,
    error,
    connectionState,
    updateTrigger,
    reconnect,
  };
}

// =============================================================================
// Utility Exports
// =============================================================================

/**
 * Creates an ActivityTimelineVM pre-populated with events.
 *
 * Useful for testing or static rendering without SSE subscription.
 */
export function createTimelineFromEvents(events: SessionEvent[]): ActivityTimelineVM {
  const vm = new ActivityTimelineVM({});

  for (const card of buildCardsWithLinkSpans(events)) {
    vm.addCard(card);
  }

  return vm;
}

/**
 * Batch converts multiple SSE events to ActivityCards.
 *
 * Filters out events that don't map to cards.
 */
export function convertEventsToCards(events: SessionEvent[]): ActivityCard[] {
  return buildCardsWithLinkSpans(events);
}
