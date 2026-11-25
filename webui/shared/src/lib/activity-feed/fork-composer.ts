/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inline fork composer's edge (TDP-AREQ7, FEED-40, FST-B-57): where the
 * Instructions Card stands while a fork is pending. It sits in the feed at
 * the fork point and, with `position: sticky` on both edges of the feed's
 * scroller, sticks to the top edge when the fork point has scrolled above
 * the viewport and to the bottom edge when the card would fall below it.
 * This decides which, from geometry, the way the browser's sticky does: the
 * card's label shows only while it is stuck.
 */

/** Where the card stands: at the fork point, or stuck to an edge of the feed. */
export type ForkComposerEdge = 'inline' | 'top' | 'bottom';

/** The gap the stuck card keeps from the scroller's edge (`.af-fork-slot`'s top and bottom). */
export const FORK_STICK_INSET_PX = 8;

export interface ForkComposerGeometry {
  /** The fork point's y: where the card's own place starts (client px). */
  pointTop: number;
  /** The card's height as drawn now (with its label when stuck). */
  cardHeight: number;
  /** The scroller's visible top and bottom (client px). */
  viewTop: number;
  viewBottom: number;
  /** The stuck card's gap from the edge; default `FORK_STICK_INSET_PX`. */
  inset?: number;
}

/**
 * `top` when the fork point is above the viewport (the card would leave by
 * the top edge), `bottom` when the card's own place reaches below it (it
 * would leave by the bottom edge), else `inline`. A card taller than the
 * viewport whose point is above sticks to the top, as `position: sticky`
 * with both `top` and `bottom` does. Half a pixel of slack absorbs
 * sub-pixel layout, so a card resting at the edge is not "stuck".
 */
export function forkComposerEdge(geometry: ForkComposerGeometry): ForkComposerEdge {
  const inset = geometry.inset ?? FORK_STICK_INSET_PX;
  const slack = 0.5;
  if (geometry.pointTop < geometry.viewTop + inset - slack) return 'top';
  if (geometry.pointTop + geometry.cardHeight > geometry.viewBottom - inset + slack)
    return 'bottom';
  return 'inline';
}

/** The direction cue of the stuck card's label: the fork point is above (↑) or below (↓). */
export function forkDirectionArrow(edge: ForkComposerEdge): '↑' | '↓' | '' {
  return edge === 'top' ? '↑' : edge === 'bottom' ? '↓' : '';
}
