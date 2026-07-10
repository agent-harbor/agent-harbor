/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Durable session timeline to activity-event projection.
 *
 * The REST timeline endpoint stores compact moments rather than full SSE
 * payloads. Task Details uses these moments to seed the activity feed so a
 * freshly opened page can show already-recorded lifecycle activity before the
 * live SSE stream emits anything new.
 */

import type { SessionEvent, SessionTimelineResponse } from './api';

type SessionMoment = SessionTimelineResponse['moments'][number];

function eventTimestampValue(moment: SessionMoment): number {
  if (typeof moment.eventTimestamp === 'number' && Number.isFinite(moment.eventTimestamp)) {
    return moment.eventTimestamp;
  }
  if (typeof moment.ts === 'number' && Number.isFinite(moment.ts)) {
    return moment.ts;
  }
  return Math.floor(Date.now() / 1000);
}

function eventTimestampMillis(moment: SessionMoment): number {
  const value = eventTimestampValue(moment);
  return Math.abs(value) >= 1_000_000_000_000 ? value : value * 1000;
}

function statusFromMoment(moment: SessionMoment): string {
  const match = moment.label.match(/^Status:\s*(\S+)/i);
  if (match?.[1]) return match[1];
  if (moment.description) return moment.description;
  return moment.label || 'unknown';
}

function orchestrationKindFromMoment(moment: SessionMoment): string {
  if (moment.type === 'tool_use') return 'tool_started';
  if (moment.type === 'tool_result') return 'tool_finished';
  const match = moment.label.match(/^Orchestration\s+(\S+)/i);
  if (match?.[1]) return match[1];
  if (moment.type && moment.type !== 'event') return moment.type;
  if (moment.kind && moment.kind !== 'event') return moment.kind;
  return 'session_event';
}

/**
 * Projects durable REST timeline moments into session events the activity
 * timeline already knows how to render.
 */
export function timelineMomentsToSessionEvents(
  timeline: SessionTimelineResponse | null | undefined,
): SessionEvent[] {
  if (!timeline) return [];

  return timeline.moments
    .filter(
      moment =>
        moment.type === 'status' ||
        moment.type === 'orchestration' ||
        moment.type === 'log' ||
        moment.type === 'tool_use' ||
        moment.type === 'tool_result',
    )
    .map((moment): SessionEvent => {
      const timestampValue = eventTimestampValue(moment);
      if (moment.type === 'status') {
        return {
          type: 'status',
          sessionId: timeline.sessionId,
          status: statusFromMoment(moment),
          ts: new Date(eventTimestampMillis(moment)).toISOString(),
        };
      }

      if (moment.type === 'log') {
        return {
          type: 'orchestration',
          kind: 'session_log_info',
          targetSessionId: timeline.sessionId,
          description: moment.description ?? moment.label,
          timestamp: timestampValue,
        };
      }

      return {
        type: 'orchestration',
        kind: orchestrationKindFromMoment(moment),
        targetSessionId: timeline.sessionId,
        description: moment.description ?? moment.label,
        timestamp: timestampValue,
      } as SessionEvent;
    });
}
