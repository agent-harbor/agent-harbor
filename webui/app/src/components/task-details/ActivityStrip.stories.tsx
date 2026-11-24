/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the activity strip (TDP-AREQ7): the thin bar along the
 * top edge of the task header. Hover it, or focus it and use the arrow keys,
 * to see the popup; click a dot to jump to it, right-click the ringed dot (a
 * fork point) for Fork here. The clock is pinned so the relative times do not drift.
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import {
  ActivityStrip,
  type ActivityStripProps,
} from '@agent-harbor/webui-shared/components/task-details/ActivityStrip';
import type {
  ActivityEvent,
  IdleSpan,
} from '@agent-harbor/webui-shared/viewmodel/activity-strip-vm';

const MIN = 60_000;
const START = Date.parse('2026-01-01T10:00:00Z');

const span = (fromMin: number, toMin: number, label: string): IdleSpan => ({
  startMs: START + fromMin * MIN,
  endMs: START + toMin * MIN,
  reason: 'feedback',
  label,
  approximate: true,
});

const event = (
  id: string,
  atMin: number,
  kind: ActivityEvent['kind'],
  label: string,
  extra: Partial<ActivityEvent> = {},
): ActivityEvent => ({ id, kind, tMs: START + atMin * MIN, label, ...extra });

const events: ActivityEvent[] = [
  event('started', 0, 'session_started', 'Session started', { sessionId: 'session-1' }),
  event('commit-1', 12, 'commit', 'Commit 3f9a2c1: add the parser', { commitId: '3f9a2c1' }),
  event('question', 35, 'question', 'The agent asked which database to use', {
    questionId: 'q-1',
  }),
  event('moment-1', 52, 'moment', 'Before the refactor', {
    momentId: 'moment-1',
    snapshotId: 'snapshot-1',
  }),
  event('compaction', 70, 'compaction', 'Conversation compacted', { compactionId: 'c-1' }),
  event('sub-agent', 80, 'sub_agent_started', 'Sub-agent started: tests', {
    sessionId: 'session-2',
  }),
  event('turn', 95, 'turn_end', 'Turn ended'),
];

const base = {
  startMs: START,
  endMs: START + 100 * MIN,
  nowMs: START + 130 * MIN,
  idleSpans: [] as IdleSpan[],
  events,
} satisfies ActivityStripProps;

function Framed(props: ActivityStripProps) {
  const [last, setLast] = createSignal('Nothing followed yet.');
  return (
    <div class="w-[56rem] bg-surface-page pb-48">
      <div class="flex h-10 items-center bg-surface-card px-3 text-xs text-muted">task top bar</div>
      <ActivityStrip
        {...props}
        onLink={(link, e) => setLast(`Followed “${link.label}” of “${e.label}”`)}
        onCreateBranch={e => setLast(`Fork here from “${e.label}”`)}
      />
      <p class="mt-3 px-3 text-xs text-muted" data-testid="story-last-action">
        {last()}
      </p>
    </div>
  );
}

export default {
  title: 'Components/TaskDetails/ActivityStrip',
  component: Framed,
} satisfies Meta<typeof Framed>;

type Story = StoryObj<typeof Framed>;

/** A finished session with a few events and no idle time. */
export const Default: Story = { args: base };

/** Idle stretches between the active ones. */
export const IdleSpans: Story = {
  args: {
    ...base,
    idleSpans: [
      span(20, 34, 'waiting for your answer'),
      span(60, 68, 'waiting for your next prompt'),
    ],
  },
};

/** The operator is viewing the branch point (click-to-seek): the bright marker with a knob. */
export const Viewing: Story = {
  args: {
    ...base,
    idleSpans: [span(20, 34, 'waiting for your answer')],
    viewingMs: START + 52 * MIN,
  },
};

export const MostlyIdle: Story = {
  args: {
    ...base,
    idleSpans: [
      span(8, 34, 'waiting for your answer'),
      span(36, 60, 'waiting for your answer'),
      span(64, 94, 'waiting for your next prompt'),
    ],
  },
};

export const MostlyActive: Story = {
  args: { ...base, idleSpans: [span(34, 40, 'waiting for your answer')] },
};

export const Empty: Story = {
  args: { ...base, startMs: START, endMs: START, events: [], idleSpans: [] },
};

/** A running session ends at "now": the bar grows, and the last stretch is still open. */
export const Running: Story = {
  args: {
    ...base,
    endMs: base.nowMs,
    nowMs: base.nowMs,
    events: events.slice(0, 5),
    idleSpans: [span(36, 55, 'waiting for your answer'), span(100, 130, 'waiting for your answer')],
    viewingMs: START + 52 * MIN,
    live: true,
  },
};
