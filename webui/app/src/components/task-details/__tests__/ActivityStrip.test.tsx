/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ7 (specs/WebUI-Task-Details-Page.md): the activity strip's popup,
 * its links and its keyboard contract. The component is a pure view with no
 * service behind it, so nothing here is mocked except the pointer geometry
 * jsdom cannot compute: the bar is given a width, as a browser would lay it out.
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import { ActivityStrip } from '../ActivityStrip';
import type { ActivityEvent, IdleSpan } from '~/viewmodel/activity-strip-vm';

const START = Date.parse('2026-01-01T10:00:00Z');
const MIN = 60_000;
const END = START + 100 * MIN;

const events: ActivityEvent[] = [
  { id: 'started', kind: 'session_started', tMs: START, label: 'Session started', sessionId: 's1' },
  { id: 'commit-1', kind: 'commit', tMs: START + 20 * MIN, label: 'Commit abc', commitId: 'abc' },
  {
    id: 'moment-1',
    kind: 'moment',
    tMs: START + 50 * MIN,
    label: 'Named point',
    momentId: 'm1',
    snapshotId: 'snap-1',
  },
  {
    id: 'moment-2',
    kind: 'moment',
    tMs: START + 70 * MIN,
    label: 'Unnamed point',
    momentId: 'm2',
  },
  { id: 'turn-1', kind: 'turn_end', tMs: START + 90 * MIN, label: 'Turn ended' },
];
const idle: IdleSpan[] = [
  {
    startMs: START + 30 * MIN,
    endMs: START + 45 * MIN,
    reason: 'feedback',
    label: 'waiting for your answer',
    approximate: true,
  },
];

function mount(extra: Partial<Parameters<typeof ActivityStrip>[0]> = {}) {
  const onLink = vi.fn();
  const onCreateBranch = vi.fn();
  render(() => (
    <ActivityStrip
      startMs={START}
      endMs={END}
      idleSpans={idle}
      events={events}
      nowMs={END + 5 * MIN}
      onLink={onLink}
      onCreateBranch={onCreateBranch}
      {...extra}
    />
  ));
  const bar = screen.queryByTestId('activity-strip-bar') as HTMLElement;
  // jsdom has no layout: give the bar the width a browser would (1000 px).
  if (bar) {
    bar.getBoundingClientRect = () =>
      ({ left: 0, right: 1000, width: 1000, top: 0, bottom: 6, height: 6, x: 0, y: 0 }) as DOMRect;
  }
  return { bar, onLink, onCreateBranch };
}

/** Moves the pointer to a fraction of the strip's width. */
const hoverAt = (fraction: number) =>
  fireEvent.pointerMove(screen.getByTestId('activity-strip'), { clientX: fraction * 1000 });

describe('ActivityStrip', () => {
  afterEach(() => cleanup());

  it('tdp_areq7_event_links_open_the_item: the popup names the nearest event and offers its link', () => {
    const { onLink } = mount();
    hoverAt(0.2);
    expect(screen.getByTestId('activity-strip-event-label').textContent).toBe('Commit abc');
    fireEvent.click(screen.getByTestId('activity-strip-link-diff'));
    expect(onLink).toHaveBeenCalledWith(
      { kind: 'diff', label: 'View diff', commitId: 'abc' },
      expect.objectContaining({ id: 'commit-1' }),
    );
  });

  it('tdp_areq7_event_links_open_the_item: a moment links to the seek and a turn end has no link', () => {
    mount();
    hoverAt(0.5);
    expect(screen.getByTestId('activity-strip-link-seek')).toBeTruthy();
    hoverAt(0.9);
    expect(screen.getByTestId('activity-strip-event-label').textContent).toBe('Turn ended');
    expect(screen.queryByTestId('activity-strip-link-seek')).toBeNull();
  });

  it('tdp_areq7_event_links_open_the_item: far from every event the popup only gives the state', () => {
    mount();
    hoverAt(0.36);
    expect(screen.queryByTestId('activity-strip-event-label')).toBeNull();
    expect(screen.getByTestId('activity-strip-state').textContent).toContain(
      'Idle for 15 min: waiting for your answer (approximate)',
    );
  });

  it('tdp_areq7_create_branch_only_on_snapshot_moments_and_keyboard_contract: Create Branch needs a snapshot', () => {
    const { onCreateBranch } = mount();
    hoverAt(0.5);
    fireEvent.click(screen.getByTestId('activity-strip-create-branch'));
    expect(onCreateBranch).toHaveBeenCalledWith(expect.objectContaining({ id: 'moment-1' }));
    hoverAt(0.7);
    expect(screen.getByTestId('activity-strip-event-label').textContent).toBe('Unnamed point');
    expect(screen.queryByTestId('activity-strip-create-branch')).toBeNull();
    hoverAt(0.2);
    expect(screen.queryByTestId('activity-strip-create-branch')).toBeNull();
  });

  it('tdp_areq7_create_branch_only_on_snapshot_moments_and_keyboard_contract: arrows step, Enter follows, Escape closes', () => {
    const { bar, onLink } = mount();
    fireEvent.focus(bar);
    fireEvent.keyDown(bar, { key: 'ArrowRight' });
    expect(screen.getByTestId('activity-strip-event-label').textContent).toBe('Session started');
    fireEvent.keyDown(bar, { key: 'ArrowRight' });
    expect(screen.getByTestId('activity-strip-event-label').textContent).toBe('Commit abc');
    fireEvent.keyDown(bar, { key: 'ArrowLeft' });
    expect(screen.getByTestId('activity-strip-event-label').textContent).toBe('Session started');
    // Enter opens the first link of the event in view (the session start links to its session).
    fireEvent.keyDown(bar, { key: 'ArrowRight' });
    fireEvent.keyDown(bar, { key: 'Enter' });
    expect(onLink).toHaveBeenCalledWith(
      expect.objectContaining({ kind: 'diff' }),
      expect.objectContaining({ id: 'commit-1' }),
    );
    fireEvent.keyDown(bar, { key: 'Escape' });
    expect(screen.queryByTestId('activity-strip-popup')).toBeNull();
  });

  it('tdp_areq7_the_bar_draws_idle_hatched_in_proportion_and_marks_derived_spans', () => {
    mount();
    const idleBars = screen.getAllByTestId('activity-strip-idle');
    expect(idleBars).toHaveLength(1);
    expect(idleBars[0]!.getAttribute('data-approximate')).toBe('true');
    expect(idleBars[0]!.style.left).toBe('30%');
    expect(idleBars[0]!.style.width).toBe('15%');
  });

  it('tdp_areq7_a_new_task_shows_no_empty_bar', () => {
    mount({ startMs: START, endMs: START, events: [], idleSpans: [] });
    expect(screen.queryByTestId('activity-strip')).toBeNull();
  });

  it('tdp_areq7_the_popup_stays_while_the_pointer_is_inside_it', () => {
    mount();
    hoverAt(0.2);
    // The popup is a child of the strip: leaving the bar into the popup does not leave the strip.
    fireEvent.pointerLeave(screen.getByTestId('activity-strip'));
    expect(screen.queryByTestId('activity-strip-popup')).toBeNull();
    hoverAt(0.2);
    expect(screen.getByTestId('activity-strip-popup')).toBeTruthy();
  });
});
