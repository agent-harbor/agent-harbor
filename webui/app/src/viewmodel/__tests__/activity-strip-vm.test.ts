/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ7 (specs/WebUI-Task-Details-Page.md): the pure logic of the discreet
 * activity strip. Idle and active follow Session-Analytics.md § Session Activity
 * Model: a session is idle when it waits for the user (a question, or a turn
 * that ended), and a Manager continuation is never idle. The recorded stream has
 * no explicit idle events yet, so until the server sends `idleSpans` the spans
 * are derived and marked approximate; the server's spans win when present.
 *
 * Mocks: none. Every function is pure; time is an argument.
 */

import { describe, expect, it } from 'vitest';

import {
  canCreateBranch,
  deriveIdleSpans,
  describeState,
  eventLinks,
  nearestEvent,
  stateAt,
  stripSegments,
  type ActivityEvent,
} from '@agent-harbor/webui-shared/viewmodel/activity-strip-vm';

const MIN = 60_000;
const T0 = Date.parse('2026-11-05T10:00:00Z');
/** Minutes after the session started, in milliseconds since the epoch. */
const at = (minutes: number) => T0 + minutes * MIN;

const ended = { startMs: T0, endMs: at(60), nowMs: at(120) };

describe('deriveIdleSpans', () => {
  it('tdp_areq7_idle_spans_from_fixture_data_an_answered_feedback_request_is_idle_until_answered', () => {
    const spans = deriveIdleSpans({
      ...ended,
      feedbackIntervals: [{ startMs: at(10), endMs: at(22) }],
    });
    expect(spans).toEqual([
      {
        startMs: at(10),
        endMs: at(22),
        reason: 'feedback',
        label: 'waiting for your answer',
        approximate: true,
      },
    ]);
  });

  it('tdp_areq7_idle_spans_from_fixture_data_an_open_request_of_a_running_session_runs_to_now', () => {
    const spans = deriveIdleSpans({
      startMs: T0,
      endMs: null,
      nowMs: at(40),
      feedbackIntervals: [{ startMs: at(30), endMs: null }],
    });
    expect(spans).toHaveLength(1);
    expect(spans[0]).toMatchObject({ startMs: at(30), endMs: at(40), reason: 'feedback' });
  });

  it('tdp_areq7_idle_spans_from_fixture_data_a_turn_end_is_idle_until_the_next_prompt', () => {
    const spans = deriveIdleSpans({
      ...ended,
      turns: [
        { endedAtMs: at(5), nextPromptAtMs: at(9) },
        { endedAtMs: at(30), nextPromptAtMs: at(31) },
      ],
    });
    expect(spans.map(s => [s.startMs, s.endMs, s.reason])).toEqual([
      [at(5), at(9), 'turn_end'],
      [at(30), at(31), 'turn_end'],
    ]);
    expect(spans[0]!.label).toBe('waiting for your next prompt');
  });

  it('tdp_areq7_idle_spans_from_fixture_data_a_last_turn_nobody_followed_is_idle_to_the_end_of_the_session', () => {
    const spans = deriveIdleSpans({
      ...ended,
      turns: [{ endedAtMs: at(50), nextPromptAtMs: null }],
    });
    expect(spans).toMatchObject([{ startMs: at(50), endMs: at(60), reason: 'turn_end' }]);
  });

  it('tdp_areq7_idle_spans_from_fixture_data_overlapping_waits_are_one_span', () => {
    // A question asked inside a turn gap: one stretch of waiting, not two.
    const spans = deriveIdleSpans({
      ...ended,
      turns: [{ endedAtMs: at(10), nextPromptAtMs: at(25) }],
      feedbackIntervals: [{ startMs: at(12), endMs: at(20) }],
    });
    expect(spans).toHaveLength(1);
    expect(spans[0]).toMatchObject({ startMs: at(10), endMs: at(25) });
  });

  it('tdp_areq7_idle_spans_from_fixture_data_a_manager_continuation_is_never_idle', () => {
    const spans = deriveIdleSpans({
      ...ended,
      turns: [{ endedAtMs: at(10), nextPromptAtMs: at(40) }],
      managerContinuations: [{ startMs: at(20), endMs: at(30) }],
    });
    expect(spans.map(s => [s.startMs, s.endMs])).toEqual([
      [at(10), at(20)],
      [at(30), at(40)],
    ]);
  });

  it('tdp_areq7_idle_spans_from_fixture_data_spans_are_clamped_to_the_session', () => {
    const spans = deriveIdleSpans({
      ...ended,
      feedbackIntervals: [
        { startMs: T0 - 5 * MIN, endMs: at(3) },
        { startMs: at(58), endMs: at(90) },
      ],
    });
    expect(spans.map(s => [s.startMs, s.endMs])).toEqual([
      [T0, at(3)],
      [at(58), at(60)],
    ]);
  });

  it('tdp_areq7_idle_spans_from_fixture_data_server_idle_spans_win_and_are_not_approximate', () => {
    const spans = deriveIdleSpans({
      ...ended,
      turns: [{ endedAtMs: at(5), nextPromptAtMs: at(9) }],
      serverIdleSpans: [
        { startMs: at(15), endMs: at(18), reason: 'server', label: 'waiting', approximate: false },
      ],
    });
    expect(spans).toEqual([
      { startMs: at(15), endMs: at(18), reason: 'server', label: 'waiting', approximate: false },
    ]);
  });

  it('tdp_areq7_idle_spans_from_fixture_data_overlapping_server_spans_are_one_span_and_the_bar_never_overlaps', () => {
    const server = (startMin: number, endMin: number) => ({
      startMs: at(startMin),
      endMs: at(endMin),
      reason: 'server' as const,
      label: 'waiting',
      approximate: false,
    });
    const spans = deriveIdleSpans({
      ...ended,
      serverIdleSpans: [server(10, 50), server(20, 30), server(45, 60)],
    });
    expect(spans).toHaveLength(1);
    expect(spans[0]).toMatchObject({ startMs: at(10), endMs: at(60) });
    const segments = stripSegments({ startMs: ended.startMs, endMs: ended.endMs!, spans });
    // Segments tile the bar: each starts where the previous one ends.
    for (let index = 1; index < segments.length; index += 1) {
      const before = segments[index - 1]!;
      expect(segments[index]!.startPct).toBeCloseTo(before.startPct + before.widthPct, 6);
    }
  });

  it('tdp_areq7_idle_spans_from_fixture_data_an_empty_server_answer_means_no_idle_time', () => {
    const spans = deriveIdleSpans({
      ...ended,
      turns: [{ endedAtMs: at(5), nextPromptAtMs: at(9) }],
      serverIdleSpans: [],
    });
    expect(spans).toEqual([]);
  });

  it('tdp_areq7_idle_spans_from_fixture_data_no_data_is_no_idle_time', () => {
    expect(deriveIdleSpans(ended)).toEqual([]);
  });
});

const event = (id: string, minutes: number, extra: Partial<ActivityEvent> = {}): ActivityEvent => ({
  id,
  kind: 'turn_end',
  tMs: at(minutes),
  label: id,
  ...extra,
});

describe('nearestEvent', () => {
  const events = [event('a', 10), event('b', 20), event('c', 30)];

  it('tdp_areq7_nearest_event_lookup_is_the_closest_event_to_the_pointer', () => {
    expect(nearestEvent(events, at(12), 5 * MIN)?.id).toBe('a');
    expect(nearestEvent(events, at(27), 5 * MIN)?.id).toBe('c');
  });

  it('tdp_areq7_nearest_event_lookup_ties_go_to_the_earlier_event', () => {
    expect(nearestEvent(events, at(15), 10 * MIN)?.id).toBe('a');
  });

  it('tdp_areq7_nearest_event_lookup_is_none_beyond_reach_and_none_when_empty', () => {
    expect(nearestEvent(events, at(50), 5 * MIN)).toBeNull();
    expect(nearestEvent([], at(10), 5 * MIN)).toBeNull();
  });

  it('tdp_areq7_nearest_event_lookup_does_not_depend_on_the_order_of_the_events', () => {
    expect(nearestEvent([events[2]!, events[0]!, events[1]!], at(19), 5 * MIN)?.id).toBe('b');
  });
});

describe('eventLinks', () => {
  it('tdp_areq7_event_links_open_the_item_each_kind_links_to_what_it_is_about', () => {
    expect(eventLinks(event('c', 1, { kind: 'commit', commitId: 'abc123' }))).toEqual([
      { kind: 'diff', label: 'View diff', commitId: 'abc123' },
    ]);
    expect(eventLinks(event('m', 1, { kind: 'moment', momentId: 'event-4' }))).toEqual([
      { kind: 'seek', label: 'See the agent’s screen then', momentId: 'event-4' },
    ]);
    expect(eventLinks(event('k', 1, { kind: 'compaction', compactionId: 'compact-2' }))).toEqual([
      { kind: 'summary', label: 'Read the summary', compactionId: 'compact-2' },
    ]);
    expect(eventLinks(event('s', 1, { kind: 'sub_agent_started', sessionId: 'child-1' }))).toEqual([
      { kind: 'session', label: 'Open the session', sessionId: 'child-1' },
    ]);
    expect(eventLinks(event('q', 1, { kind: 'question', questionId: 'q-7' }))).toEqual([
      { kind: 'question', label: 'Open the question', questionId: 'q-7' },
    ]);
  });

  it('tdp_areq7_event_links_open_the_item_a_turn_end_and_an_ended_session_have_none', () => {
    expect(eventLinks(event('t', 1, { kind: 'turn_end' }))).toEqual([]);
    expect(eventLinks(event('e', 1, { kind: 'session_ended' }))).toEqual([]);
  });

  it('tdp_areq7_event_links_open_the_item_a_link_needs_its_target', () => {
    // A commit with no id has nothing to open.
    expect(eventLinks(event('c', 1, { kind: 'commit' }))).toEqual([]);
  });

  it('tdp_areq7_create_branch_only_on_snapshot_moments', () => {
    expect(
      canCreateBranch(event('m', 1, { kind: 'moment', momentId: 'x', snapshotId: 'snap-1' })),
    ).toBe(true);
    expect(canCreateBranch(event('m', 1, { kind: 'moment', momentId: 'x' }))).toBe(false);
    expect(
      canCreateBranch(event('c', 1, { kind: 'commit', commitId: 'abc', snapshotId: 'snap-1' })),
    ).toBe(false);
  });
});

describe('stateAt and describeState', () => {
  const spans = deriveIdleSpans({
    ...ended,
    feedbackIntervals: [{ startMs: at(10), endMs: at(22) }],
  });

  it('tdp_areq7_the_state_at_an_instant_is_idle_inside_a_span_and_active_outside', () => {
    expect(stateAt(spans, at(15))).toMatchObject({ state: 'idle', span: { reason: 'feedback' } });
    expect(stateAt(spans, at(5))).toEqual({ state: 'active' });
    expect(stateAt(spans, at(22))).toEqual({ state: 'active' });
  });

  it('tdp_areq7_the_popup_says_how_long_the_task_was_idle_and_why_and_marks_a_derived_span_approximate', () => {
    expect(describeState(stateAt(spans, at(15)))).toBe(
      'Idle for 12 min: waiting for your answer (approximate)',
    );
    expect(describeState({ state: 'active' })).toBe('Active');
    const server = deriveIdleSpans({
      ...ended,
      serverIdleSpans: [
        {
          startMs: at(10),
          endMs: at(40),
          reason: 'server',
          label: 'waiting for your answer',
          approximate: false,
        },
      ],
    });
    expect(describeState(stateAt(server, at(30)))).toBe('Idle for 30 min: waiting for your answer');
  });
});

describe('stripSegments', () => {
  it('tdp_areq7_the_bar_is_active_time_idle_time_in_proportion', () => {
    const spans = deriveIdleSpans({
      startMs: T0,
      endMs: at(100),
      nowMs: at(120),
      feedbackIntervals: [{ startMs: at(20), endMs: at(60) }],
    });
    const segments = stripSegments({ startMs: T0, endMs: at(100), spans });
    expect(segments.map(s => [s.kind, Math.round(s.startPct), Math.round(s.widthPct)])).toEqual([
      ['active', 0, 20],
      ['idle', 20, 40],
      ['active', 60, 40],
    ]);
    // The widths add up to the whole bar.
    expect(segments.reduce((sum, s) => sum + s.widthPct, 0)).toBeCloseTo(100);
  });

  it('tdp_areq7_a_session_with_no_span_has_no_bar', () => {
    expect(stripSegments({ startMs: T0, endMs: T0, spans: [] })).toEqual([]);
  });
});
