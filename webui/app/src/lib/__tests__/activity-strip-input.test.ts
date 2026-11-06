/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ7: the activity strip's input built from the session's recorded
 * timeline (specs/WebUI-Task-Details-Page.md). Pure data in, data out: the
 * fixtures are timeline responses shaped like the REST endpoint's, no mock.
 */

import { describe, expect, it } from 'vitest';

import type { SessionTimelineResponse } from '../api';
import { buildActivityStripInput } from '../activity-strip-input';

const T0 = 1_767_261_600; // epoch seconds
const MIN = 60;

type Moment = SessionTimelineResponse['moments'][number];
const moment = (id: string, atMin: number, label: string, extra: Partial<Moment> = {}): Moment =>
  ({
    id,
    ts: atMin * MIN,
    eventTimestamp: T0 + atMin * MIN,
    label,
    kind: 'event',
    type: 'orchestration',
    eventIndex: 0,
    ...extra,
  }) as Moment;

const timeline = (moments: Moment[]): SessionTimelineResponse =>
  ({ sessionId: 's1', durationSec: 100 * MIN, currentTime: 0, moments, fsSnapshots: [] }) as never;

const ms = (atMin: number) => (T0 + atMin * MIN) * 1000;

describe('buildActivityStripInput', () => {
  it('tdp_areq7_strip_input_awaiting_input_to_resumed_is_one_idle_span', () => {
    const input = buildActivityStripInput({
      timeline: timeline([
        moment('a', 0, 'Status: running', { type: 'status' }),
        moment('b', 10, 'Orchestration session_awaiting_input'),
        moment('c', 25, 'Orchestration session_resumed'),
        moment('d', 60, 'Status: completed', { type: 'status' }),
      ]),
      startMs: ms(0),
      endMs: ms(60),
      nowMs: ms(70),
    })!;
    expect(input.idleSpans).toHaveLength(1);
    expect(input.idleSpans[0]).toMatchObject({ startMs: ms(10), endMs: ms(25), approximate: true });
  });

  it('tdp_areq7_strip_input_an_unanswered_wait_of_a_running_session_runs_to_now', () => {
    const input = buildActivityStripInput({
      timeline: timeline([moment('b', 10, 'Orchestration agent_question')]),
      startMs: ms(0),
      endMs: null,
      nowMs: ms(40),
    })!;
    expect(input.endMs).toBe(ms(40));
    expect(input.idleSpans[0]).toMatchObject({ startMs: ms(10), endMs: ms(40) });
    expect(input.events.some(event => event.kind === 'question')).toBe(true);
  });

  it('tdp_areq7_strip_input_events_carry_what_their_links_need', () => {
    const input = buildActivityStripInput({
      timeline: timeline([
        moment('snap', 5, 'Before the refactor', { fsSnapshotId: 'fs-1', type: 'snapshot' }),
        moment('cmp', 15, 'Orchestration compaction_completed'),
        moment('com', 20, 'Orchestration commit_created'),
        moment('sub', 30, 'Orchestration sub_agent_started', { description: 'tests' }),
      ]),
      startMs: ms(0),
      endMs: ms(60),
      nowMs: ms(70),
    })!;
    const byKind = Object.fromEntries(input.events.map(event => [event.kind, event]));
    expect(byKind['session_started']).toMatchObject({ tMs: ms(0), sessionId: 's1' });
    expect(byKind['moment']).toMatchObject({ momentId: 'snap', snapshotId: 'fs-1' });
    expect(byKind['compaction']).toMatchObject({ compactionId: 'cmp' });
    expect(byKind['commit']).toMatchObject({ tMs: ms(20) });
    expect(byKind['sub_agent_started']).toBeTruthy();
    expect(byKind['session_ended']).toMatchObject({ tMs: ms(60) });
  });

  it('tdp_areq7_strip_input_a_session_with_nothing_recorded_and_no_span_has_no_strip', () => {
    expect(
      buildActivityStripInput({
        timeline: timeline([]),
        startMs: ms(0),
        endMs: ms(0),
        nowMs: ms(0),
      }),
    ).toBeNull();
    expect(
      buildActivityStripInput({ timeline: null, startMs: ms(0), endMs: ms(0), nowMs: ms(0) }),
    ).toBeNull();
  });

  it('tdp_areq7_strip_input_millisecond_timestamps_are_read_as_such', () => {
    const input = buildActivityStripInput({
      timeline: timeline([
        moment('b', 10, 'Orchestration agent_question', { eventTimestamp: ms(10) }),
      ]),
      startMs: ms(0),
      endMs: ms(60),
      nowMs: ms(70),
    })!;
    expect(input.events.find(event => event.kind === 'question')!.tMs).toBe(ms(10));
  });
});
