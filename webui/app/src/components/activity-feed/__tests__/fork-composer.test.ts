/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inline fork composer's edge from geometry (TDP-AREQ7, FST-B-57).
 */

import { describe, expect, it } from 'vitest';

import {
  forkComposerEdge,
  forkDirectionArrow,
  FORK_STICK_INSET_PX,
} from '@agent-harbor/webui-shared/lib/activity-feed/fork-composer';

// A 600 px scroller from y = 100 to y = 700; a 160 px card.
const view = { viewTop: 100, viewBottom: 700, cardHeight: 160 };

describe('forkComposerEdge', () => {
  it('is inline while the card fits in the viewport at its fork point', () => {
    expect(forkComposerEdge({ ...view, pointTop: 300 })).toBe('inline');
    // At the very edges (with the inset), still inline: nothing is stuck yet.
    expect(forkComposerEdge({ ...view, pointTop: 100 + FORK_STICK_INSET_PX })).toBe('inline');
    expect(forkComposerEdge({ ...view, pointTop: 700 - FORK_STICK_INSET_PX - 160 })).toBe('inline');
  });

  it('sticks to the top when the fork point has scrolled above the viewport', () => {
    expect(forkComposerEdge({ ...view, pointTop: 100 })).toBe('top');
    expect(forkComposerEdge({ ...view, pointTop: -2000 })).toBe('top');
  });

  it('sticks to the bottom when the card would fall below the viewport', () => {
    expect(forkComposerEdge({ ...view, pointTop: 600 })).toBe('bottom');
    expect(forkComposerEdge({ ...view, pointTop: 5000 })).toBe('bottom');
  });

  it('absorbs sub-pixel layout at the edges', () => {
    expect(forkComposerEdge({ ...view, pointTop: 107.8 })).toBe('inline');
    expect(forkComposerEdge({ ...view, pointTop: 532.3 })).toBe('inline');
  });

  it('a card taller than the viewport whose point is above sticks to the top', () => {
    expect(forkComposerEdge({ ...view, cardHeight: 900, pointTop: 50 })).toBe('top');
    expect(forkComposerEdge({ ...view, cardHeight: 900, pointTop: 200 })).toBe('bottom');
  });

  it('honours another inset', () => {
    expect(forkComposerEdge({ ...view, pointTop: 101, inset: 0 })).toBe('inline');
    expect(forkComposerEdge({ ...view, pointTop: 101, inset: 8 })).toBe('top');
  });

  it('the label is stable as it appears: growing the stuck card keeps it stuck', () => {
    // Stuck at the bottom with a 28 px label: still stuck, and once scrolled
    // so the labelled card fits, unstuck it fits without the label too.
    expect(forkComposerEdge({ ...view, cardHeight: 188, pointTop: 520 })).toBe('bottom');
    expect(forkComposerEdge({ ...view, cardHeight: 160, pointTop: 504 })).toBe('inline');
  });
});

describe('forkDirectionArrow', () => {
  it('points at the fork point', () => {
    expect(forkDirectionArrow('top')).toBe('↑');
    expect(forkDirectionArrow('bottom')).toBe('↓');
    expect(forkDirectionArrow('inline')).toBe('');
  });
});
