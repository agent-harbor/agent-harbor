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

import { AgentQuestionLifecycle } from '../components/task-details/cards/agent-question-lifecycle.js';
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
  type WireThoughtEvent,
  type WireToolUseEvent,
  type WireToolResultEvent,
  isThinkingEvent,
  isWireThoughtEvent,
  isWireToolUseEvent,
  isWireToolResultEvent,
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
import { cleanCallOutput } from '../lib/activity-presentation.js';
import { format, t } from '../l10n';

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

  /**
   * Session that authoritatively owns `initialEvents`.
   *
   * Keep this reactive when the event resource is reactive. This provenance
   * prevents a resource for the previously focused session from hydrating a
   * replacement timeline before the new resource value arrives.
   */
  initialEventsOwnerSessionId?: string | undefined | Accessor<string | undefined>;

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
  // ingestion emits epoch milliseconds for several event families. The AHR
  // contract also permits micro/nanosecond timestamps, so normalize all four
  // units before comparing activity and source-map ordering metadata.
  const magnitude = Math.abs(value);
  const millis =
    magnitude >= 100_000_000_000_000_000
      ? value / 1_000_000
      : magnitude >= 100_000_000_000_000
        ? value / 1_000
        : magnitude >= 100_000_000_000
          ? value
          : value * 1000;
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

/** Nanoseconds in the timestamp units accepted by the session-event protocol. */
const TIMESTAMP_UNIT_NANOSECONDS = {
  seconds: 1_000_000_000,
  milliseconds: 1_000_000,
  microseconds: 1_000,
  nanoseconds: 1,
} as const;

/**
 * Parse a decimal timestamp without first coercing it through a JavaScript
 * number. Numeric strings are used by AHR readers specifically so epoch
 * nanoseconds survive JSON's IEEE-754 precision limit.
 */
function decimalTimestampToNanoseconds(value: string): bigint | null {
  const match = /^([+-]?)(\d+)(?:\.(\d*))?(?:[eE]([+-]?\d+))?$/.exec(value.trim());
  if (!match) return null;

  const whole = match[2]!;
  const fraction = match[3] ?? '';
  const exponent = Number(match[4] ?? '0');
  // Session timestamps need only modest decimal exponents. Bounding the shift
  // also prevents hostile input from requesting an enormous BigInt power.
  if (!Number.isSafeInteger(exponent) || Math.abs(exponent) > 100) return null;

  const unsignedDigits = `${whole}${fraction}`.replace(/^0+/, '') || '0';
  const decimalPlaces = fraction.length - exponent;
  const magnitudeExponent = unsignedDigits === '0' ? 0 : unsignedDigits.length - 1 - decimalPlaces;
  const unitScale =
    magnitudeExponent >= 17
      ? TIMESTAMP_UNIT_NANOSECONDS.nanoseconds
      : magnitudeExponent >= 14
        ? TIMESTAMP_UNIT_NANOSECONDS.microseconds
        : magnitudeExponent >= 11
          ? TIMESTAMP_UNIT_NANOSECONDS.milliseconds
          : TIMESTAMP_UNIT_NANOSECONDS.seconds;

  let coefficient = BigInt(unsignedDigits);
  if (match[1] === '-') coefficient = -coefficient;
  const decimalShift = Math.log10(unitScale) - decimalPlaces;
  if (!Number.isSafeInteger(decimalShift) || Math.abs(decimalShift) > 100) return null;

  const factor = 10n ** BigInt(Math.abs(decimalShift));
  return decimalShift >= 0 ? coefficient * factor : coefficient / factor;
}

function timestampOrderKey(value: unknown): bigint | null {
  if (value instanceof Date) {
    return validDate(value) ? BigInt(value.getTime()) * 1_000_000n : null;
  }

  if (typeof value === 'number') {
    return Number.isFinite(value) ? decimalTimestampToNanoseconds(String(value)) : null;
  }

  if (typeof value === 'string') {
    const trimmed = value.trim();
    if (!trimmed) return null;
    const numeric = decimalTimestampToNanoseconds(trimmed);
    if (numeric !== null) return numeric;
    const millis = Date.parse(trimmed);
    return Number.isFinite(millis) ? BigInt(millis) * 1_000_000n : null;
  }

  return null;
}

/**
 * Return a lossless ordering key for a raw event timestamp.
 *
 * Unix seconds, milliseconds, microseconds, and nanoseconds are normalized to
 * nanoseconds. Numeric strings retain their full precision; ISO timestamps
 * retain the precision supported by JavaScript's parser.
 */
export function sessionEventTimestampOrderKey(event: {
  ts?: unknown;
  timestamp?: unknown;
}): bigint | null {
  return timestampOrderKey(event.ts) ?? timestampOrderKey(event.timestamp);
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

function declaredEventSessionId(event: SessionEvent): string | null {
  const record = event as unknown as Record<string, unknown>;
  const direct = normalizedString(record['sessionId']) || normalizedString(record['session_id']);
  if (direct) return direct;

  // A sub-agent event is rendered in its parent session's timeline. Other
  // target IDs (for example orchestration.targetSessionId) describe what an
  // event acted on, not which session owns the event, so they are not used as
  // ownership metadata here.
  if (event.type === 'sub_agent') {
    const parent =
      normalizedString(record['parentSessionId']) || normalizedString(record['parent_session_id']);
    return parent || null;
  }

  return null;
}

/**
 * Scope an initial event batch to the focused session.
 *
 * A route can update its focused session before its REST resource publishes the
 * replacement event array. Explicit batch ownership rejects that stale value,
 * including wholly identifier-free batches such as durable projections and
 * `link_spans`. Per-event identity remains a defensive filter for malformed or
 * mixed-session batches.
 */
export function initialEventsForSession(
  events: readonly SessionEvent[],
  sessionId: string | undefined,
  ownerSessionId?: string | undefined,
): SessionEvent[] {
  // A deselected timeline never owns hydration data. In particular, keep the
  // old resource value out of the empty replacement VM while the route tears
  // down or resolves its next focus.
  if (!sessionId || events.length === 0) return [];

  // Batch provenance is authoritative. Per-event IDs below remain a second
  // line of defence against a malformed or accidentally combined response.
  if (ownerSessionId !== undefined && ownerSessionId !== sessionId) return [];

  const eventSessionIds = events.map(declaredEventSessionId);
  const identifiedSessionIds = new Set(eventSessionIds.filter((id): id is string => id !== null));
  if (identifiedSessionIds.size === 0) {
    // Identifier-free records (notably link_spans and some durable timeline
    // projections) are safe only when their batch carries explicit ownership.
    return ownerSessionId === sessionId ? [...events] : [];
  }
  if (identifiedSessionIds.size === 1) {
    return identifiedSessionIds.has(sessionId) ? [...events] : [];
  }

  return events.filter((_event, index) => eventSessionIds[index] === sessionId);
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
      // The wire's snake_case stages, as RanCard reads them: each stage's
      // command coloured by its own exit, the bytes on each pipe.
      ...(event.pipeline_stages
        ? {
            pipelineStages: event.pipeline_stages.map(stage => ({
              command: stage.command,
              exitCode: stage.exit_code,
              outputBytes: stage.output_bytes,
              skipped: stage.skipped,
            })),
          }
        : {}),
      outputMetrics: event.output_metrics,
    },
  };
}

/** "Read src/a.rs": a read call as its card describes it. */
function readFileText(path: string): string {
  return format(t({ comment: 'path: the file the agent read' })`Read ${path}`);
}

/** "Edit src/a.rs": an edit call as its card describes it. */
function editFileText(path: string): string {
  return format(t({ comment: 'path: the file the agent edited' })`Edit ${path}`);
}

/**
 * Builds a human-readable command description from tool execution event.
 */
function buildCommandDescription(
  event: Pick<ToolExecutionEvent, 'tool_name' | 'tool_args'>,
): string {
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
    lowerToolName === 'run_command' ||
    lowerToolName === 'exec_command'
  ) {
    const cmd = args['command'] || args['cmd'] || '';
    return typeof cmd === 'string' ? cmd : JSON.stringify(cmd);
  }

  if (toolName === 'read' || toolName === 'Read') {
    const path = String(args['file_path'] || args['path'] || '');
    return readFileText(path);
  }

  if (toolName === 'write' || toolName === 'Write') {
    const path = String(args['file_path'] || args['path'] || '');
    return format(t({ comment: 'path: the file the agent wrote' })`Write ${path}`);
  }

  if (toolName === 'edit' || toolName === 'Edit') {
    const path = String(args['file_path'] || args['path'] || '');
    return editFileText(path);
  }

  // Default: tool_name with simplified args
  const argStr = Object.keys(args).length > 0 ? ` (${Object.keys(args).join(', ')})` : '';
  return `${toolName}${argStr}`;
}

/**
 * Converts a FileEditEvent to ActivityCard content.
 */
function convertFileEditEvent(event: FileEditEvent): ActivityCard {
  if (isWholeFileRemoval(event)) {
    return {
      id: generateCardId(event),
      type: 'deleted',
      timestamp: eventDate(event),
      content: { files: [{ path: event.file_path }] },
    };
  }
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
 * Whether a file edit removes the whole file: its git diff says `deleted file
 * mode` or has `/dev/null` as its new side. Removing every line but keeping
 * the file is an edit.
 */
function isWholeFileRemoval(event: FileEditEvent): boolean {
  return /^deleted file mode |^\+\+\+ \/dev\/null$/m.test(event.diff_preview ?? '');
}

// -----------------------------------------------------------------------------
// The server's wire events (`GET /api/v1/sessions/{id}/events`)
// -----------------------------------------------------------------------------

/** `u32::MAX`: the agent reported no exit code. */
const NO_EXIT_CODE = 4294967295;

/** The card id shared by a `tool_use` and its `tool_result`, so they pair into one card. */
function toolCallCardId(toolExecutionId: string): string {
  return `tool-${toolExecutionId}`;
}

/** Whether a card is a tool call that a later `tool_result` completes. */
export function isToolCallCard(card: ActivityCard): boolean {
  return card.id.startsWith('tool-');
}

function workspaceRelative(path: string): string {
  // Wire paths are absolute inside the agent's workspace (`/workspace/<name>/…`);
  // the feed, like the changes sidebar, names files relative to it.
  const match = /^\/workspace\/[^/]+\/(.+)$/.exec(path);
  return match ? match[1]! : path;
}

function lineCount(text: unknown): number {
  if (typeof text !== 'string' || text.length === 0) return 0;
  const lines = text.split('\n');
  return text.endsWith('\n') ? lines.length - 1 : lines.length;
}

function toolArgPath(args: Record<string, unknown>): string {
  const path = args['file_path'] ?? args['path'] ?? '';
  return typeof path === 'string' ? workspaceRelative(path) : '';
}

function convertWireThoughtEvent(event: WireThoughtEvent): ActivityCard {
  return {
    id: generateCardId(event),
    type: 'thought',
    timestamp: eventDate(event),
    content: { text: event.thought },
  };
}

/**
 * A started tool call: a `read` card for a file read, an `edited` card for a
 * write or edit, and otherwise a running `ran` card (no exit code yet).
 */
function convertWireToolUseEvent(event: WireToolUseEvent): ActivityCard {
  const id = toolCallCardId(event.tool_execution_id);
  const timestamp = eventDate(event);
  const name = event.tool_name.toLowerCase();
  const args = event.tool_args ?? {};
  if (name === 'read') {
    return { id, type: 'read', timestamp, content: { files: [{ path: toolArgPath(args) }] } };
  }
  if (name === 'write' || name === 'edit' || name === 'multiedit') {
    const additions = name === 'write' ? lineCount(args['content']) : lineCount(args['new_string']);
    const deletions = name === 'write' ? 0 : lineCount(args['old_string']);
    return {
      id,
      type: 'edited',
      timestamp,
      content: { files: [{ path: toolArgPath(args), additions, deletions }] },
    };
  }
  return {
    id,
    type: 'ran',
    timestamp,
    content: {
      command: buildCommandDescription({ tool_name: event.tool_name, tool_args: args }),
      output: '',
      duration: 0,
    },
  };
}

/**
 * The exit code of a finished tool call: the reported one, else the one a
 * shell tool printed (`Process exited with code N`), else 0 for `completed`
 * and 1 for `failed`.
 */
function toolResultExitCode(event: WireToolResultEvent): number {
  const reported = event.exit_code;
  if (typeof reported === 'number' && reported !== NO_EXIT_CODE && reported >= 0) {
    return reported;
  }
  const printed = /Process exited with code (\d+)/.exec(event.tool_output ?? '');
  if (printed) return Number(printed[1]);
  return event.status === 'failed' ? 1 : 0;
}

/**
 * A finished tool call on its own: a `ran` card named after the tool. The feed
 * pairs it with the call's `tool_use` card ({@link pairToolCallCards}).
 */
function convertWireToolResultEvent(event: WireToolResultEvent): ActivityCard {
  return {
    id: toolCallCardId(event.tool_execution_id),
    type: 'ran',
    timestamp: eventDate(event),
    content: {
      command: event.tool_name,
      // Without the agent's wrapper (Codex's chunk header, `<tool_use_error>`).
      output: cleanCallOutput(event.tool_output ?? ''),
      exitCode: toolResultExitCode(event),
      duration: 0,
    },
  };
}

/**
 * Pairs a tool call's started card with its result card into one card, as a
 * `tool_execution` event is one card: the call's command (or file) with the
 * result's output and exit code. A file read or edit stays a `read` /
 * `edited` card when it succeeds; when it fails it becomes a failed `ran`
 * card so the error shows.
 */
export function pairToolCallCards(started: ActivityCard, result: ActivityCard): ActivityCard {
  if (result.type !== 'ran') return started;
  const resultContent = result.content as Record<string, unknown>;
  const exitCode = resultContent['exitCode'];
  if (started.type === 'ran') {
    const startedContent = started.content as Record<string, unknown>;
    // A started card that already has an exit code is a result itself.
    if (startedContent['exitCode'] !== undefined) return started;
    return {
      ...started,
      content: {
        ...startedContent,
        output: resultContent['output'] ?? '',
        exitCode,
        duration: Math.max(0, result.timestamp.getTime() - started.timestamp.getTime()),
      },
    };
  }
  if (exitCode === 0) return started;
  const files = ((started.content as Record<string, unknown>)['files'] ?? []) as Array<{
    path: string;
  }>;
  const path = files[0]?.path ?? '';
  return {
    ...started,
    type: 'ran',
    content: {
      command: (started.type === 'read' ? readFileText(path) : editFileText(path)).trim(),
      output: resultContent['output'] ?? '',
      exitCode,
      duration: Math.max(0, result.timestamp.getTime() - started.timestamp.getTime()),
    },
  };
}

/**
 * Completes a tool call's card already in the timeline with its result card
 * (same id). Returns whether the card changed.
 */
export function pairIntoExistingCard(timeline: ActivityTimelineVM, card: ActivityCard): boolean {
  if (!isToolCallCard(card)) return false;
  const existing = timeline.getCard(card.id);
  if (!existing) return false;
  const paired = pairToolCallCards(existing, card);
  if (paired === existing) return false;
  timeline.updateCard(paired);
  return true;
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

/** "Turn completed: end_turn" (the reason is the agent's own stop reason, as it reports it). */
function turnCompletedSummary(reason: string): string {
  return format(
    t({
      comment: "reason: the agent's stop reason, as the agent reports it (end_turn)",
    })`Turn completed: ${reason}`,
  );
}

/** "Input tokens: 1000" (the count as the event carries it, ungrouped). */
function inputTokensLine(tokens: string): string {
  return format(t({ comment: 'tokens: a token count' })`Input tokens: ${tokens}`);
}

/** "Output tokens: 1000". */
function outputTokensLine(tokens: string): string {
  return format(t({ comment: 'tokens: a token count' })`Output tokens: ${tokens}`);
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
      summary: turnCompletedSummary(String(event.stop_reason)),
      accomplishments: [
        inputTokensLine(String(event.input_tokens)),
        outputTokensLine(String(event.output_tokens)),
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
      // AQA-AREQ4: the rest of the one prompt shape, when the event carries it.
      ...(event.promptKind ? { promptKind: event.promptKind } : {}),
      ...(event.title ? { title: event.title } : {}),
      ...(event.detail ? { detail: event.detail } : {}),
      ...(event.command ? { command: event.command } : {}),
      ...(event.danger ? { danger: event.danger } : {}),
      ...(event.autoAnswer ? { autoAnswer: event.autoAnswer } : {}),
      ...(event.step ? { step: event.step } : {}),
    },
  };
}

/**
 * Converts an SSE SessionEvent to an ActivityCard.
 *
 * Returns null for events that don't map to activity cards (e.g., status, log, progress).
 */
export function convertSessionEventToCard(event: SessionEvent): ActivityCard | null {
  const card = convertSessionEventToCardContent(event);
  // The model that produced the event, when it names one: the row's sender.
  const model = (event as { model?: unknown }).model;
  if (card && typeof model === 'string' && model.trim() && card.model === undefined) {
    return { ...card, model: model.trim() };
  }
  return card;
}

function convertSessionEventToCardContent(event: SessionEvent): ActivityCard | null {
  if (isAgentQuestionEvent(event)) {
    return convertAgentQuestionEvent(event);
  }

  if (isLogEvent(event)) {
    return convertLogEvent(event);
  }

  if (isThinkingEvent(event)) {
    return convertThinkingEvent(event);
  }

  if (isWireThoughtEvent(event)) {
    return convertWireThoughtEvent(event);
  }

  if (isWireToolUseEvent(event)) {
    return convertWireToolUseEvent(event);
  }

  if (isWireToolResultEvent(event)) {
    return convertWireToolResultEvent(event);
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
  // converted to activity cards directly. Neither are the wire's `llm_usage`
  // (its tokens reach the spend popup; the `llm_request` card already shows
  // the call) and `session_activity_observation` (monitoring state, not
  // agent activity).
  return null;
}

/**
 * Card types that carry free-form activity text the executor's path resolver
 * can linkify (thought text, command output). A `link_spans` event applies to
 * the most recent such card (the resolver emits the spans immediately after the
 * text they annotate).
 */
const ACTIVITY_TEXT_CARD_TYPES = new Set<ActivityCard['type']>(['thought', 'ran']);

/**
 * Latest activity source map received before its REST-backed card.
 *
 * A source-map event always describes the most recent activity text and a new
 * batch replaces the previous batch on the normal live path. Retaining one
 * unresolved batch preserves that same protocol semantic without pretending
 * that identifier-free batches can be associated with multiple REST cards.
 */
export function createPendingActivityLinkSpansSlot() {
  let pending: LinkSpansEvent | null = null;

  return {
    retain(event: LinkSpansEvent): void {
      // Terminal source maps share the same event envelope, but are consumed
      // by xterm.js. Keeping one here would evict the valid activity batch
      // that REST hydration is still waiting to attach to its card.
      if (event.source !== SPAN_ACTIVITY) return;
      pending = event;
    },
    replay(apply: (event: LinkSpansEvent) => boolean): boolean {
      if (pending === null) return false;
      const event = pending;
      pending = null;
      return apply(event);
    },
    replayForActivityEvents(
      events: readonly SessionEvent[],
      apply: (event: LinkSpansEvent, targetCardId: string) => boolean,
    ): boolean {
      if (pending === null) return false;
      const targetEvent = activityEventForLinkSpans(events, pending);
      if (targetEvent === null) return false;
      const targetCard = convertSessionEventToCard(targetEvent);
      if (targetCard === null) return false;

      const event = pending;
      pending = null;
      const applied = apply(event, targetCard.id);
      // Callers normally retain on a missing VM card themselves. Preserve the
      // event here too so a future hydration pass remains safe if an alternate
      // callback rejects it without retaining it.
      if (!applied && pending === null) pending = event;
      return applied;
    },
    clear(): void {
      pending = null;
    },
    get hasPending(): boolean {
      return pending !== null;
    },
    get event(): LinkSpansEvent | null {
      return pending;
    },
  };
}

/** Whether a card carries linkable activity text (thought / command output). */
export function isActivityTextCard(card: ActivityCard): boolean {
  return ACTIVITY_TEXT_CARD_TYPES.has(card.type);
}

/**
 * Correlate an identifier-free activity source map to its preceding event.
 *
 * The executor persists each activity `link_spans` event immediately after the
 * activity it annotates. Their Unix timestamps therefore form the durable
 * correlation boundary even when REST hydration and SSE replay arrive in the
 * opposite order. Correlation uses raw events rather than rendered `Date`
 * values so two activities within one millisecond remain distinguishable.
 */
export function activityEventForLinkSpans(
  events: readonly SessionEvent[],
  event: LinkSpansEvent,
): SessionEvent | null {
  const eventTime = sessionEventTimestampOrderKey(event);
  if (event.source !== SPAN_ACTIVITY || eventTime === null) return null;
  let target: SessionEvent | null = null;
  let targetTime: bigint | null = null;

  for (const candidate of events) {
    const card = convertSessionEventToCard(candidate);
    if (!card || !isActivityTextCard(card)) continue;
    const candidateTime = sessionEventTimestampOrderKey(candidate);
    if (candidateTime === null || candidateTime > eventTime) continue;
    if (targetTime === null || candidateTime >= targetTime) {
      target = candidate;
      targetTime = candidateTime;
    }
  }

  return target;
}

/** A durable activity source map and the card selected by REST event order. */
export interface HydratedActivityLinkSpansAssignment {
  event: LinkSpansEvent;
  targetCardId: string;
}

/** Correlation data derived from one complete REST timeline batch. */
export interface ActivityLinkSpansHydrationPlan {
  activityEvents: SessionEvent[];
  assignments: HydratedActivityLinkSpansAssignment[];
  latestActivityCardId: string | null;
}

/**
 * Plan REST source-map application without mutating the live SSE pending slot.
 *
 * REST returns durable events in producer order, so each activity source map
 * belongs to the preceding linkable activity. Keeping these assignments
 * separate from the live slot prevents an older historical source map from
 * replacing or clearing a newer source map replayed by SSE while REST was in
 * flight. Timestamp correlation is retained as a defensive fallback for a
 * batch whose serialized order is incomplete.
 */
export function planActivityLinkSpansHydration(
  events: readonly SessionEvent[],
): ActivityLinkSpansHydrationPlan {
  const activityEvents: SessionEvent[] = [];
  const orderedAssignments: Array<HydratedActivityLinkSpansAssignment & { eventOrder: number }> =
    [];
  const unassigned: Array<{ event: LinkSpansEvent; eventOrder: number }> = [];
  let latestActivityCardId: string | null = null;

  for (const [eventOrder, event] of events.entries()) {
    if (isLinkSpansEvent(event)) {
      if (event.source !== SPAN_ACTIVITY) continue;
      if (latestActivityCardId === null) {
        unassigned.push({ event, eventOrder });
      } else {
        orderedAssignments.push({ event, targetCardId: latestActivityCardId, eventOrder });
      }
      continue;
    }

    const card = convertSessionEventToCard(event);
    if (!card || !isActivityTextCard(card)) continue;
    latestActivityCardId = card.id;
    activityEvents.push(event);
  }

  for (const { event, eventOrder } of unassigned) {
    const targetEvent = activityEventForLinkSpans(activityEvents, event);
    const targetCard = targetEvent === null ? null : convertSessionEventToCard(targetEvent);
    if (targetCard !== null) {
      orderedAssignments.push({ event, targetCardId: targetCard.id, eventOrder });
    }
  }

  // Fallback correlation is resolved after scanning the complete batch, but
  // source maps must still be applied in their serialized order. Otherwise an
  // older map that arrived before its card would be appended here and could
  // overwrite a newer map already assigned by position.
  orderedAssignments.sort((left, right) => left.eventOrder - right.eventOrder);
  const assignments = orderedAssignments.map(({ event, targetCardId }) => ({
    event,
    targetCardId,
  }));

  return { activityEvents, assignments, latestActivityCardId };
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
    if (isToolCallCard(card)) {
      const startedIndex = cards.findIndex(existing => existing.id === card.id);
      if (startedIndex >= 0) {
        cards[startedIndex] = pairToolCallCards(cards[startedIndex]!, card);
        continue;
      }
    }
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

  // The complete VM is session-scoped. Replacing it at a session boundary
  // resets navigation, selection, search, scroll, fork, and auto-follow state
  // in addition to the visible cards.
  function createTimelineVM(): ActivityTimelineVM {
    return new ActivityTimelineVM({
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
  }

  let timelineVM = createTimelineVM();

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
  let lastLiveActivityCardId: string | null = null;
  // Initial REST events and SSE replay are independent requests. A replayed
  // source map can therefore arrive before the REST response creates the card
  // it annotates. Retain the latest unresolved batch until hydration identifies
  // the corresponding most recent historical activity card.
  const pendingActivityLinkSpans = createPendingActivityLinkSpansSlot();
  const questionLifecycle = new AgentQuestionLifecycle(sessionEventTimestampOrderKey);
  let observedSessionId: string | undefined;

  function retainPendingActivityLinkSpans(event: LinkSpansEvent): void {
    pendingActivityLinkSpans.retain(event);
  }

  /**
   * Attach an activity `link_spans` event to the most recent activity-text
   * card, re-rendering it with the resolved links. Returns true if applied.
   */
  function applyLinkSpansEvent(
    event: LinkSpansEvent,
    targetCardId: string | null = lastActivityCardId,
  ): boolean {
    if (event.source !== SPAN_ACTIVITY) return false;
    if (targetCardId === null) {
      retainPendingActivityLinkSpans(event);
      return false;
    }
    const card = timelineVM.getCard(targetCardId);
    if (!card) {
      // The VM and pointer should move together, but retain the source map if a
      // card was reset independently so the next hydration can still apply it.
      if (targetCardId === lastActivityCardId) lastActivityCardId = null;
      retainPendingActivityLinkSpans(event);
      return false;
    }
    timelineVM.updateCard(applyActivitySpansToCard(card, event));
    return true;
  }

  /** Apply a REST source map without consuming or replacing live SSE state. */
  function applyHydratedLinkSpansEvent(event: LinkSpansEvent, targetCardId: string): boolean {
    if (event.source !== SPAN_ACTIVITY) return false;
    const card = timelineVM.getCard(targetCardId);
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

  function initialEventsOwnerSessionId(): string | undefined {
    const configured = options.initialEventsOwnerSessionId;
    return typeof configured === 'function' ? configured() : configured;
  }

  function eventKey(event: SessionEvent): string {
    return JSON.stringify(event);
  }

  function addCardIfNew(card: ActivityCard, source: 'hydration' | 'live'): boolean {
    if (source === 'live' && isActivityTextCard(card)) {
      // A live event can duplicate a card REST already hydrated. It still
      // advances the stream's source-map target even when no card is added.
      lastActivityCardId = card.id;
      lastLiveActivityCardId = card.id;
    }
    const key = activityCardDedupKey(card, sessionId());
    if (renderedCardKeys.has(key)) return pairIntoExistingCard(timelineVM, card);
    renderedCardKeys.add(key);
    timelineVM.addCard(card);
    return true;
  }

  function hydrateInitialEvents(events: SessionEvent[]) {
    const scopedEvents = initialEventsForSession(
      events,
      sessionId(),
      initialEventsOwnerSessionId(),
    );
    if (scopedEvents.length === 0) return;

    let changed = false;
    const hydrationPlan = planActivityLinkSpansHydration(scopedEvents);
    for (const event of scopedEvents) {
      questionLifecycle.observe(event);
      const key = eventKey(event);
      const alreadyHydrated = hydratedInitialEventKeys.has(key);

      if (isLinkSpansEvent(event)) {
        // Activity source maps are marked hydrated only after their planned
        // REST card exists. Terminal maps have no activity-timeline work.
        if (event.source !== SPAN_ACTIVITY && !alreadyHydrated) {
          hydratedInitialEventKeys.add(key);
        }
        continue;
      }

      if (!alreadyHydrated) hydratedInitialEventKeys.add(key);

      const card = convertSessionEventToCard(event);
      if (!alreadyHydrated && card && addCardIfNew(card, 'hydration')) {
        changed = true;
      }
    }

    for (const { event, targetCardId } of hydrationPlan.assignments) {
      const key = eventKey(event);
      if (hydratedInitialEventKeys.has(key)) continue;
      if (applyHydratedLinkSpansEvent(event, targetCardId)) {
        hydratedInitialEventKeys.add(key);
        changed = true;
      }
    }

    // The live SSE subscription is established independently of the session
    // details request. Correlate against producer timestamps only after the
    // complete REST batch is available, independent of which transport won.
    if (
      pendingActivityLinkSpans.replayForActivityEvents(
        hydrationPlan.activityEvents,
        applyLinkSpansEvent,
      )
    ) {
      changed = true;
    }
    lastActivityCardId =
      lastLiveActivityCardId !== null && timelineVM.getCard(lastLiveActivityCardId)
        ? lastLiveActivityCardId
        : hydrationPlan.latestActivityCardId;

    changed = questionLifecycle.apply(timelineVM) || changed;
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
  function handleSSEEvent(sourceSessionId: string, event: SessionEvent) {
    // Unsubscribing cannot recall a callback already queued by EventSource.
    // Never let an event from the previous session mutate the current VM.
    if (sourceSessionId !== sessionId()) return;

    // Update connection state to connected on first event
    if (connectionState() !== 'connected') {
      updateConnectionState('connected');
      setIsLoading(false);
    }

    if (questionLifecycle.observe(event) && questionLifecycle.apply(timelineVM)) triggerUpdate();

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
    if (card && addCardIfNew(card, 'live')) {
      if (card.type === 'agent-question') questionLifecycle.apply(timelineVM);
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

      unsubscribe = subscribeToSessionEvents(sid, event => handleSSEEvent(sid, event), {
        replayRecentEvents: true,
      });

      // Mark as connected after a brief delay if no events have arrived
      // (the connection is open but may not have events yet)
      setTimeout(() => {
        if (sid === sessionId() && connectionState() === 'connecting') {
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

  function resetForSession(sid: string | undefined) {
    if (sid === observedSessionId) return;

    cleanup();
    observedSessionId = sid;
    timelineVM = createTimelineVM();
    hydratedInitialEventKeys.clear();
    questionLifecycle.clear();
    renderedCardKeys.clear();
    subAgentVMs.clear();
    pendingActivityLinkSpans.clear();
    lastActivityCardId = null;
    lastLiveActivityCardId = null;
    setHasInitialEventData(false);
    setError(null);
    setIsLoading(sid !== undefined);
    triggerUpdate();
  }

  createEffect(() => {
    resetForSession(sessionId());
    hydrateInitialEvents(initialEvents());
  });

  // Effect to manage subscription based on sessionId changes
  createEffect(() => {
    const sid = sessionId();
    resetForSession(sid);

    if (sid && autoSubscribe) {
      subscribe(sid);
    } else {
      cleanup();
    }
  });

  // Cleanup on unmount
  onCleanup(() => {
    cleanup();
    pendingActivityLinkSpans.clear();
    lastActivityCardId = null;
    lastLiveActivityCardId = null;
    observedSessionId = undefined;
  });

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
