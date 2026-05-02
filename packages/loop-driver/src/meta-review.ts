/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Per-iteration / per-milestone Process Meta-Review (Enhancement 3).
 *
 * The loop driver computes objective metrics from an iteration's transcript
 * — time-to-first-edit, failed tool calls, repeated tool calls, etc. — and
 * appends them to `<workspace>/.ah/process-observations.md`. Future
 * enhancements (E3 v2) will additionally invoke an LLM critique as a
 * follow-up message on the same session (cache-friendly: the agent has the
 * transcript in its context), but the metrics layer alone is useful signal
 * and runs at zero LLM cost.
 *
 * The metrics extractor is intentionally tolerant of the underlying event
 * schema. Events in this codebase come from ACP via SSE and have a `type`
 * field; we match by substring against the type and any nested fields.
 * Iteration-by-iteration the resulting observations are aggregated by the
 * Synthesizer (Enhancement 2) into the cross-milestone learned-context, and
 * by the optional Prompt Distiller (Enhancement 4) into framework PR
 * suggestions.
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md (Process Meta-Reviewer)
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';

/** Default location relative to the workspace root. */
export const PROCESS_OBSERVATIONS_RELATIVE_PATH = '.ah/process-observations.md';

/**
 * A transcript event from a session. We do NOT pin a specific schema —
 * different agent runtimes (claude-code, opencode, codex, ...) emit
 * different ACP-compatible events. The metrics extractor uses substring
 * matching on the event's `type` and any obvious failure signals.
 */
export interface TranscriptEvent {
  /** Event type, e.g. "tool_call_start", "tool_call_end", "message_chunk". */
  type: string;
  /** Event timestamp; either an ISO string or epoch millis. */
  timestamp?: string | number;
  /** Optional nested name field (e.g. tool name). */
  name?: string;
  /** Optional success/error indicator. */
  ok?: boolean;
  error?: unknown;
  /** Catch-all for additional ACP fields the metrics extractor may sniff. */
  [key: string]: unknown;
}

export interface MetaReviewMetrics {
  /** Identifier of the iteration or milestone these metrics describe. */
  iterationId: string;
  /** ID of the session that produced these events (for cross-reference with logs). */
  sessionId: string;
  /** Total events captured. */
  totalEvents: number;
  /** Wall-clock duration in ms (last timestamp − first timestamp). */
  durationMs: number;
  /** Final session status (e.g. "completed", "failed"). */
  finalStatus: string;
  /** Counts of each event type seen. */
  eventCountsByType: Record<string, number>;
  /** Tool-call invocations, by tool name (best-effort). */
  toolCallsByName: Record<string, number>;
  /** Failed tool invocations, by tool name. */
  failedToolCallsByName: Record<string, number>;
  /** Wall-clock to first tool call in ms (undefined if none). */
  firstToolCallMs?: number | undefined;
  /** Wall-clock to first edit/write tool call in ms. */
  firstEditMs?: number | undefined;
  /** Wall-clock to first build/test command in ms. */
  firstBuildOrTestMs?: number | undefined;
}

/**
 * Heuristic patterns for classifying tool calls. The matcher checks both
 * `event.type` and `event.name` against the substrings; missing categories
 * just don't contribute to the corresponding metric.
 */
const TOOL_PATTERN = /tool|function_call|action/i;
const EDIT_PATTERN = /edit|write|file_create|patch|apply/i;
const BUILD_OR_TEST_PATTERN = /build|test|compile|cargo|tup|just|npm|yarn|make|pytest|vitest/i;
const ERROR_PATTERN = /error|fail|exception|stderr/i;

/**
 * Extracts metrics from a session's full event transcript.
 *
 * The function is forgiving:
 * - Non-numeric or missing timestamps fall back to event order.
 * - Unknown event types still get counted by their `type` string.
 * - First-occurrence times are relative to the first event in the list.
 */
export function computeMetrics(args: {
  iterationId: string;
  sessionId: string;
  finalStatus: string;
  events: TranscriptEvent[];
}): MetaReviewMetrics {
  const { iterationId, sessionId, finalStatus, events } = args;

  const toMs = (ts: TranscriptEvent['timestamp']): number | undefined => {
    if (ts == null) return undefined;
    if (typeof ts === 'number') return ts;
    const parsed = Date.parse(ts);
    return Number.isFinite(parsed) ? parsed : undefined;
  };

  const stamps = events.map(e => toMs(e.timestamp)).filter((n): n is number => n !== undefined);
  const t0 = stamps.length > 0 ? Math.min(...stamps) : 0;
  const tEnd = stamps.length > 0 ? Math.max(...stamps) : 0;
  const durationMs = stamps.length > 0 ? tEnd - t0 : 0;

  const eventCountsByType: Record<string, number> = {};
  const toolCallsByName: Record<string, number> = {};
  const failedToolCallsByName: Record<string, number> = {};
  let firstToolCallMs: number | undefined;
  let firstEditMs: number | undefined;
  let firstBuildOrTestMs: number | undefined;

  for (const event of events) {
    eventCountsByType[event.type] = (eventCountsByType[event.type] ?? 0) + 1;

    const eventTs = toMs(event.timestamp);
    const elapsedMs = eventTs !== undefined && t0 > 0 ? eventTs - t0 : undefined;

    const isToolEvent = TOOL_PATTERN.test(event.type) || typeof event.name === 'string';
    if (isToolEvent) {
      const toolName =
        typeof event.name === 'string' ? event.name : (extractToolName(event) ?? event.type);
      toolCallsByName[toolName] = (toolCallsByName[toolName] ?? 0) + 1;
      if (firstToolCallMs === undefined && elapsedMs !== undefined) firstToolCallMs = elapsedMs;

      if (EDIT_PATTERN.test(event.type) || EDIT_PATTERN.test(toolName)) {
        if (firstEditMs === undefined && elapsedMs !== undefined) firstEditMs = elapsedMs;
      }
      if (BUILD_OR_TEST_PATTERN.test(event.type) || BUILD_OR_TEST_PATTERN.test(toolName)) {
        if (firstBuildOrTestMs === undefined && elapsedMs !== undefined)
          firstBuildOrTestMs = elapsedMs;
      }

      const failed =
        event.ok === false ||
        event.error !== undefined ||
        ERROR_PATTERN.test(event.type) ||
        sniffNestedError(event);
      if (failed) {
        failedToolCallsByName[toolName] = (failedToolCallsByName[toolName] ?? 0) + 1;
      }
    }
  }

  return {
    iterationId,
    sessionId,
    totalEvents: events.length,
    durationMs,
    finalStatus,
    eventCountsByType,
    toolCallsByName,
    failedToolCallsByName,
    firstToolCallMs,
    firstEditMs,
    firstBuildOrTestMs,
  };
}

function extractToolName(event: TranscriptEvent): string | undefined {
  const candidates = ['tool_name', 'toolName', 'function', 'action'];
  for (const k of candidates) {
    const v = event[k];
    if (typeof v === 'string') return v;
  }
  return undefined;
}

function sniffNestedError(event: TranscriptEvent): boolean {
  for (const k of ['result', 'output', 'response']) {
    const v = event[k];
    if (typeof v === 'string' && ERROR_PATTERN.test(v)) return true;
    if (v && typeof v === 'object') {
      const obj = v as Record<string, unknown>;
      if (obj['error'] !== undefined) return true;
      const status = obj['status'];
      if (typeof status === 'string' && ERROR_PATTERN.test(status)) return true;
    }
  }
  return false;
}

/**
 * Renders a metrics block as a Markdown section for appending to
 * `.ah/process-observations.md`. The block is grep-able by iteration id
 * and small enough to fit in the next iteration's prompt budget unchanged.
 */
export function renderMetricsSection(metrics: MetaReviewMetrics): string {
  const lines: string[] = [];
  lines.push(`## ${metrics.iterationId}`);
  lines.push('');
  lines.push(`- Session: \`${metrics.sessionId}\``);
  lines.push(`- Final status: \`${metrics.finalStatus}\``);
  lines.push(`- Wall-clock: ${formatDuration(metrics.durationMs)}`);
  lines.push(`- Total events: ${metrics.totalEvents}`);
  if (metrics.firstToolCallMs !== undefined) {
    lines.push(`- Time to first tool call: ${formatDuration(metrics.firstToolCallMs)}`);
  }
  if (metrics.firstEditMs !== undefined) {
    lines.push(`- Time to first edit: ${formatDuration(metrics.firstEditMs)}`);
  }
  if (metrics.firstBuildOrTestMs !== undefined) {
    lines.push(`- Time to first build/test: ${formatDuration(metrics.firstBuildOrTestMs)}`);
  }

  const toolEntries = Object.entries(metrics.toolCallsByName).sort((a, b) => b[1] - a[1]);
  if (toolEntries.length > 0) {
    lines.push('');
    lines.push('### Tool calls (top 10)');
    for (const [name, count] of toolEntries.slice(0, 10)) {
      const failed = metrics.failedToolCallsByName[name] ?? 0;
      const failedNote = failed > 0 ? `, ${failed} failed` : '';
      lines.push(`- \`${name}\`: ${count}${failedNote}`);
    }
  }

  const failedEntries = Object.entries(metrics.failedToolCallsByName).sort((a, b) => b[1] - a[1]);
  if (failedEntries.length > 0) {
    lines.push('');
    lines.push('### Failed tool calls');
    for (const [name, count] of failedEntries) {
      lines.push(`- \`${name}\`: ${count}`);
    }
  }

  lines.push('');
  return lines.join('\n');
}

function formatDuration(ms: number): string {
  if (ms < 1000) return `${ms} ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)} s`;
  if (ms < 3_600_000) return `${(ms / 60_000).toFixed(1)} min`;
  return `${(ms / 3_600_000).toFixed(2)} h`;
}

/**
 * Appends a metrics section to `.ah/process-observations.md`, creating the
 * file (with a brief preamble) if it does not yet exist.
 */
export async function appendProcessObservation(
  workspace: string,
  metrics: MetaReviewMetrics,
): Promise<string> {
  const filePath = path.join(workspace, PROCESS_OBSERVATIONS_RELATIVE_PATH);
  await fs.mkdir(path.dirname(filePath), { recursive: true });

  const exists = await fs
    .access(filePath)
    .then(() => true)
    .catch(() => false);

  if (!exists) {
    const preamble = `# Process Observations

Auto-generated by the loop driver after each iteration / milestone.
Each section captures objective metrics extracted from the session
transcript: tool-call counts, time-to-first-edit, error rates, etc.

The Synthesizer (.ah/learned-context.md) and the optional end-of-task
Prompt Distiller consume this file to refine future prompts. It is safe
to manually annotate sections; the loop driver only appends.

`;
    await fs.writeFile(filePath, preamble, 'utf8');
  }

  const block = renderMetricsSection(metrics);
  await fs.appendFile(filePath, block + '\n', 'utf8');
  return filePath;
}
