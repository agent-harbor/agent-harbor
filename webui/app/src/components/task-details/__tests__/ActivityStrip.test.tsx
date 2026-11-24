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

import { ActivityStrip } from '@agent-harbor/webui-shared/components/task-details/ActivityStrip';
import type {
  ActivityEvent,
  IdleSpan,
} from '@agent-harbor/webui-shared/viewmodel/activity-strip-vm';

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

  it('tdp_areq7_create_branch_only_on_snapshot_moments_and_keyboard_contract: Fork here needs a snapshot', () => {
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

  it('tdp_areq7_a_click_on_an_event_dot_jumps_to_what_it_is_about', () => {
    const { onLink } = mount();
    fireEvent.click(screen.getByTestId('activity-strip-marker-moment-1'));
    expect(onLink).toHaveBeenCalledWith(
      { kind: 'seek', label: 'See the agent’s screen then', momentId: 'm1' },
      expect.objectContaining({ id: 'moment-1' }),
    );
    // A dot with nothing to open does nothing.
    onLink.mockClear();
    fireEvent.click(screen.getByTestId('activity-strip-marker-turn-1'));
    expect(onLink).not.toHaveBeenCalled();
  });

  it('tdp_areq7_enter_or_space_on_a_dot_jumps_and_focus_shows_its_tooltip', () => {
    const { onLink } = mount();
    const marker = screen.getByTestId('activity-strip-marker-commit-1');
    fireEvent.focus(marker);
    expect(screen.getByTestId('activity-strip-event-label').textContent).toBe('Commit abc');
    expect(screen.getByTestId('activity-strip-tick-commit-1').getAttribute('data-current')).toBe(
      'true',
    );
    fireEvent.keyDown(marker, { key: 'Enter' });
    expect(onLink).toHaveBeenCalledWith(
      expect.objectContaining({ kind: 'diff', commitId: 'abc' }),
      expect.objectContaining({ id: 'commit-1' }),
    );
    fireEvent.keyDown(marker, { key: ' ' });
    expect(onLink).toHaveBeenCalledTimes(2);
  });

  it('tdp_areq7_the_tooltip_of_a_branch_point_says_so', () => {
    mount();
    fireEvent.focus(screen.getByTestId('activity-strip-marker-moment-1'));
    expect(screen.getByTestId('activity-strip-branch-point')).toBeTruthy();
    fireEvent.focus(screen.getByTestId('activity-strip-marker-moment-2'));
    expect(screen.queryByTestId('activity-strip-branch-point')).toBeNull();
  });

  it('tdp_areq7_right_click_on_a_branch_point_offers_create_branch', () => {
    const { onCreateBranch } = mount();
    fireEvent.contextMenu(screen.getByTestId('activity-strip-marker-moment-1'));
    const menu = screen.getByTestId('activity-strip-context-menu');
    expect(menu).toBeTruthy();
    fireEvent.click(screen.getByTestId('activity-strip-context-create-branch'));
    expect(onCreateBranch).toHaveBeenCalledWith(expect.objectContaining({ id: 'moment-1' }));
    expect(screen.queryByTestId('activity-strip-context-menu')).toBeNull();
  });

  it('tdp_areq7_the_create_branch_menu_closes_on_escape_and_outside_press', () => {
    mount();
    fireEvent.contextMenu(screen.getByTestId('activity-strip-marker-moment-1'));
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByTestId('activity-strip-context-menu')).toBeNull();
    fireEvent.contextMenu(screen.getByTestId('activity-strip-marker-moment-1'));
    fireEvent.pointerDown(document.body);
    expect(screen.queryByTestId('activity-strip-context-menu')).toBeNull();
  });

  it('tdp_areq7_right_click_elsewhere_than_a_branch_point_offers_nothing', () => {
    mount();
    fireEvent.contextMenu(screen.getByTestId('activity-strip-marker-moment-2'));
    fireEvent.contextMenu(screen.getByTestId('activity-strip-marker-commit-1'));
    expect(screen.queryByTestId('activity-strip-context-menu')).toBeNull();
  });

  it('tdp_areq7_the_viewed_moment_and_a_live_session_are_marked', () => {
    mount({ viewingMs: START + 50 * MIN, live: true });
    expect(screen.getByTestId('activity-strip-viewing').style.left).toBe('50%');
    expect(screen.getByTestId('activity-strip-live')).toBeTruthy();
    cleanup();
    mount();
    expect(screen.queryByTestId('activity-strip-viewing')).toBeNull();
    expect(screen.queryByTestId('activity-strip-live')).toBeNull();
  });

  describe('tdp_areq7 the strip scrubs the views (ui.timeline.scrub)', () => {
    it('click mode: a click or a drag seeks; moving the pointer only shows the popup', () => {
      const onScrub = vi.fn();
      mount({ scrubMode: 'click', onScrub });
      hoverAt(0.4);
      expect(onScrub).not.toHaveBeenCalled();
      const strip = screen.getByTestId('activity-strip');
      fireEvent.pointerDown(strip, { clientX: 400, button: 0, buttons: 1 });
      expect(onScrub).toHaveBeenLastCalledWith(START + 40 * MIN, 'commit');
      // A drag keeps seeking.
      fireEvent.pointerMove(strip, { clientX: 600, buttons: 1 });
      expect(onScrub).toHaveBeenLastCalledWith(START + 60 * MIN, 'commit');
      fireEvent.pointerUp(strip);
      fireEvent.pointerMove(strip, { clientX: 700, buttons: 0 });
      expect(onScrub).toHaveBeenCalledTimes(2);
    });

    it('hover mode: the pointer previews, a click commits, leaving restores the view', () => {
      const onScrub = vi.fn();
      mount({ scrubMode: 'hover', onScrub });
      hoverAt(0.25);
      expect(onScrub).toHaveBeenLastCalledWith(START + 25 * MIN, 'preview');
      hoverAt(0.35);
      expect(onScrub).toHaveBeenLastCalledWith(START + 35 * MIN, 'preview');
      fireEvent.pointerLeave(screen.getByTestId('activity-strip'));
      expect(onScrub).toHaveBeenLastCalledWith(undefined, 'cancel');
      hoverAt(0.5);
      fireEvent.pointerDown(screen.getByTestId('activity-strip'), { clientX: 500, button: 0 });
      expect(onScrub).toHaveBeenLastCalledWith(START + 50 * MIN, 'commit');
      // A committed seek is not cancelled by leaving.
      fireEvent.pointerLeave(screen.getByTestId('activity-strip'));
      expect(onScrub).toHaveBeenLastCalledWith(START + 50 * MIN, 'commit');
    });

    it('the popup offers the switch between the two modes', () => {
      const onScrubModeChange = vi.fn();
      mount({ scrubMode: 'click', onScrub: vi.fn(), onScrubModeChange });
      hoverAt(0.4);
      expect(screen.getByTestId('activity-strip-scrub-click').getAttribute('aria-pressed')).toBe(
        'true',
      );
      fireEvent.click(screen.getByTestId('activity-strip-scrub-hover'));
      expect(onScrubModeChange).toHaveBeenCalledWith('hover');
    });
  });
});
