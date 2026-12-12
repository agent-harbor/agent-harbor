/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ7 (specs/WebUI-Task-Details-Page.md): the activity strip's input,
 * built from what the REST timeline records. The recorded stream has no
 * explicit idle events yet, so the idle spans are derived (and marked
 * approximate) by `deriveIdleSpans`: an unanswered `agent_question` or
 * `session_awaiting_input` is a wait until `session_resumed`. Orchestration
 * moments are recognised by the kind their label carries
 * ("Orchestration <kind>", as `session-timeline-events.ts` reads it).
 */

import {
  deriveIdleSpans,
  type ActivityEvent,
  type IdleSpan,
  type Interval,
} from '@agent-harbor/webui-shared/viewmodel/activity-strip-vm';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { SessionTimelineResponse } from './api';

type SessionMoment = SessionTimelineResponse['moments'][number];

export interface ActivityStripInput {
  startMs: number;
  endMs: number;
  idleSpans: IdleSpan[];
  events: ActivityEvent[];
}

export interface ActivityStripInputSource {
  timeline: SessionTimelineResponse | null | undefined;
  /** When the session started (its record's creation time). */
  startMs: number;
  /** When it ended, or null while it runs (the strip then runs to `nowMs`). */
  endMs: number | null;
  nowMs: number;
}

/** A timestamp in epoch seconds or milliseconds, as the stream mixes them, in milliseconds. */
export function momentMs(moment: SessionMoment): number {
  const value =
    typeof moment.eventTimestamp === 'number' && Number.isFinite(moment.eventTimestamp)
      ? moment.eventTimestamp
      : moment.ts;
  return Math.abs(value) >= 1_000_000_000_000 ? value : value * 1000;
}

function orchestrationKind(moment: SessionMoment): string | null {
  return moment.label.match(/^Orchestration\s+(\S+)/i)?.[1]?.toLowerCase() ?? null;
}

/** A sub-agent's start, with the description the agent gave it when there is one. */
function subAgentLabel(description: string | null | undefined): string {
  if (!description) return format(t`Sub-agent started`);
  return format(
    t({
      comment: 'description: what the agent said the sub-agent does, verbatim',
    })`Sub-agent started: ${description}`,
  );
}

const WAIT_KINDS = new Set(['agent_question', 'session_awaiting_input']);

export function buildActivityStripInput(
  source: ActivityStripInputSource,
): ActivityStripInput | null {
  const moments = [...(source.timeline?.moments ?? [])].sort((a, b) => momentMs(a) - momentMs(b));
  const endMs = source.endMs ?? source.nowMs;
  if (moments.length === 0 && endMs - source.startMs <= 0) return null;

  const sessionId = source.timeline?.sessionId;
  const events: ActivityEvent[] = [
    {
      id: 'session-started',
      kind: 'session_started',
      tMs: source.startMs,
      label: format(t`Session started`),
      ...(sessionId ? { sessionId } : {}),
    },
  ];
  const feedbackIntervals: Interval[] = [];
  let open: Interval | null = null;

  for (const moment of moments) {
    const tMs = momentMs(moment);
    const kind = orchestrationKind(moment);
    const snapshotId = moment.fsSnapshotId ?? moment.snapshotId;

    if (kind && WAIT_KINDS.has(kind)) {
      if (!open) {
        open = { startMs: tMs, endMs: null };
        feedbackIntervals.push(open);
      }
      if (kind === 'agent_question') {
        events.push({
          id: moment.id,
          kind: 'question',
          tMs,
          label: moment.description ?? format(t`The agent asked a question`),
          questionId: moment.id,
        });
      }
    } else if (kind === 'session_resumed') {
      if (open) open.endMs = tMs;
      open = null;
    } else if (kind?.startsWith('compaction')) {
      events.push({
        id: moment.id,
        kind: 'compaction',
        tMs,
        label: format(t`Conversation compacted`),
        compactionId: moment.id,
      });
    } else if (kind?.startsWith('commit')) {
      events.push({
        id: moment.id,
        kind: 'commit',
        tMs,
        label: moment.description ?? format(t({ ctx: 'noun' })`Commit`),
      });
    } else if (kind?.startsWith('sub_agent')) {
      events.push({
        id: moment.id,
        kind: 'sub_agent_started',
        tMs,
        label: subAgentLabel(moment.description),
      });
    } else if (snapshotId) {
      events.push({
        id: moment.id,
        kind: 'moment',
        tMs,
        label: moment.label,
        momentId: moment.id,
        snapshotId,
      });
    }
  }

  if (source.endMs !== null) {
    events.push({
      id: 'session-ended',
      kind: 'session_ended',
      tMs: source.endMs,
      label: format(t`Session ended`),
    });
  }

  return {
    startMs: source.startMs,
    endMs,
    events,
    idleSpans: deriveIdleSpans({
      startMs: source.startMs,
      endMs: source.endMs,
      nowMs: source.nowMs,
      feedbackIntervals,
    }),
  };
}
