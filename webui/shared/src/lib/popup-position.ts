/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Where an anchored popup sits (specs/Design-System/WebUI/modals-and-popups.md
 * POP-11, POP-12): 4 px from its trigger, aligned to the trigger's start edge
 * (or its end edge), below it — or above it when the trigger sits in the
 * bottom half of the viewport (the status bar, the instruction card's bottom
 * row) — and clamped 8 px inside the viewport; a trigger inside a
 * `[data-popup-boundary]` container (the instruction card, which spans the
 * centre column) also keeps the popup inside that container's content
 * edges (its 12 px gutter) when it fits there, so it never overhangs the
 * column's gutter or a sidebar. The popup is `position: fixed`
 * and rendered outside any container that would offset or clip it (a portal).
 *
 * Then its edges settle against the page under it (POP-54, Design-System.md
 * "Borders", point 5): a popup edge never runs 1–7 px beside a parallel
 * bordered edge it does not cover (a card's side, a column's rule, the top
 * bar's bottom rule). Each such edge moves onto that line (the two edges
 * coincide), or, when it cannot (the viewport margin, the trigger), 8 px
 * away from it.
 */

/** The gap between a popup and its trigger. */
export const POPUP_GAP_PX = 4;
/** The gap kept between a popup and the viewport's edge. */
export const POPUP_EDGE_PX = 8;
/** The gutter a `[data-popup-boundary]` container keeps its content in (the card's px-3). */
export const POPUP_BOUNDARY_INSET_PX = 12;
/** The least height a popup keeps, even with little room beside its trigger. */
const MIN_HEIGHT_PX = 120;
/**
 * Two parallel edges this close or closer (and not on the same line) read as
 * a doubled edge: a popup edge is on another edge's line or at least this far
 * from it.
 */
export const POPUP_EDGE_CLEARANCE_PX = 8;

export interface AnchoredPopupPosition {
  /** From the viewport's top, when the popup opens below its trigger. */
  top?: number;
  /** From the viewport's bottom, when the popup opens above its trigger. */
  bottom?: number;
  left: number;
  width: number;
  /** The room on the popup's side of the trigger, at most 70 % of the viewport (POP-8). */
  maxHeight: number;
  /** A few px more than the popup's height, so its free edge lands on a line under it. */
  minHeight?: number;
}

export interface AnchoredPopupOptions {
  /** Which trigger edge the popup lines up with (default: start). */
  align?: 'start' | 'end';
  /** Force a side; by default the side with the trigger's far half of the viewport. */
  side?: 'below' | 'above';
  /** The bar the trigger sits in (the status bar): the popup clears it, not only the trigger. */
  bar?: HTMLElement | undefined;
  /**
   * Centre the popup on this viewport x instead of lining it up with an edge
   * (a point on a wide trigger: the activity strip's moment under the pointer).
   */
  centerX?: number;
  /**
   * The popup's own (natural) height, once it is rendered: its free edge (the
   * bottom one below the trigger) then settles too. `followAnchor` with the
   * popup element measures it.
   */
  height?: number;
}

/** The position of a `width`-wide popup anchored to `anchor`. */
export function anchoredPopupPosition(
  anchor: HTMLElement,
  width: number,
  options: AnchoredPopupOptions = {},
): AnchoredPopupPosition {
  const rect = anchor.getBoundingClientRect();
  const barRect = options.bar?.getBoundingClientRect();
  const top = barRect ? Math.min(rect.top, barRect.top) : rect.top;
  const bottom = barRect ? Math.max(rect.bottom, barRect.bottom) : rect.bottom;
  const viewportWidth = typeof window === 'undefined' ? width : window.innerWidth;
  const viewportHeight = typeof window === 'undefined' ? 0 : window.innerHeight;
  const clampedWidth = Math.min(width, Math.max(0, viewportWidth - 2 * POPUP_EDGE_PX));
  const preferred =
    options.centerX !== undefined
      ? options.centerX - clampedWidth / 2
      : options.align === 'end'
        ? rect.right - clampedWidth
        : rect.left;
  const boundary = anchor.closest?.('[data-popup-boundary]')?.getBoundingClientRect();
  // Inside the boundary's content edges when the popup fits there, else
  // inside the boundary itself, else only inside the viewport.
  const inset =
    boundary === undefined
      ? 0
      : boundary.width >= clampedWidth + 2 * POPUP_BOUNDARY_INSET_PX
        ? POPUP_BOUNDARY_INSET_PX
        : 0;
  const fitsBoundary = boundary !== undefined && boundary.width >= clampedWidth;
  const minLeft = fitsBoundary ? Math.max(POPUP_EDGE_PX, boundary.left + inset) : POPUP_EDGE_PX;
  const maxLeft = fitsBoundary
    ? Math.min(viewportWidth - POPUP_EDGE_PX, boundary.right - inset) - clampedWidth
    : viewportWidth - clampedWidth - POPUP_EDGE_PX;
  const left = Math.max(minLeft, Math.min(preferred, maxLeft));
  // POP-8: at most 70 vh, and never squeezed below a few rows.
  const room = (space: number) =>
    Math.max(MIN_HEIGHT_PX, Math.min(Math.round(viewportHeight * 0.7), space));
  const above =
    options.side === 'above' ||
    (options.side === undefined && viewportHeight > 0 && top > viewportHeight / 2);
  const position: AnchoredPopupPosition = above
    ? {
        bottom: viewportHeight - top + POPUP_GAP_PX,
        left,
        width: clampedWidth,
        maxHeight: room(top - POPUP_GAP_PX - POPUP_EDGE_PX),
      }
    : {
        top: bottom + POPUP_GAP_PX,
        left,
        width: clampedWidth,
        maxHeight: room(viewportHeight - bottom - POPUP_GAP_PX - POPUP_EDGE_PX),
      };
  return settleEdges(position, anchor, rect, options.height);
}

// -----------------------------------------------------------------------------
// Edge settling: no popup edge 1–7 px beside a parallel edge (POP-54)
// -----------------------------------------------------------------------------

type Side = 'left' | 'right' | 'top' | 'bottom';

/** A popup's box in viewport px; `right` and `bottom` exclusive, as a DOMRect's. */
interface Box {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

/** A drawn 1 px line: vertical at `at` (x) spanning `from..to` (y), or horizontal. */
interface Line {
  vertical: boolean;
  at: number;
  from: number;
  to: number;
}

const isVertical = (side: Side) => side === 'left' || side === 'right';

/** The pixel column (or row) a box's border on `side` is drawn on. */
const edgeLine = (box: Box, side: Side) =>
  side === 'left'
    ? box.left
    : side === 'right'
      ? box.right - 1
      : side === 'top'
        ? box.top
        : box.bottom - 1;

/** Whether `element`'s border on `side` is drawn (a width, a style and a colour with some alpha). */
function drawsBorder(style: CSSStyleDeclaration, side: Side): boolean {
  const width = parseFloat(style.getPropertyValue(`border-${side}-width`) || '0');
  const kind = style.getPropertyValue(`border-${side}-style`);
  const color = style.getPropertyValue(`border-${side}-color`).replace(/\s/g, '');
  return (
    width > 0 &&
    kind !== 'none' &&
    kind !== 'hidden' &&
    color !== 'transparent' &&
    !/^rgba\([^)]*,0(\.0*)?\)$/.test(color)
  );
}

/**
 * The bordered lines near the popup's edges: what the page draws at sample
 * points just inside and outside each edge, without the trigger, other popups
 * and anything the popup covers whole.
 */
function linesNear(box: Box, anchor: HTMLElement): Line[] {
  const probe = (document as Document & { elementsFromPoint?: Document['elementsFromPoint'] })
    .elementsFromPoint;
  if (typeof probe !== 'function' || typeof getComputedStyle !== 'function') return [];
  const near = new Set<Element>();
  const offsets = [-(POPUP_EDGE_CLEARANCE_PX - 1), -1, 1, POPUP_EDGE_CLEARANCE_PX - 1];
  const steps = (from: number, to: number) => {
    const out: number[] = [];
    for (let v = from + 2; v < to - 1; v += 16) out.push(v);
    out.push(to - 2);
    return out;
  };
  for (const side of ['left', 'right', 'top', 'bottom'] as const) {
    const at = edgeLine(box, side);
    const along = isVertical(side) ? steps(box.top, box.bottom) : steps(box.left, box.right);
    for (const offset of offsets) {
      for (const v of along) {
        const [x, y] = isVertical(side) ? [at + offset, v] : [v, at + offset];
        for (const element of probe.call(document, x, y)) near.add(element);
      }
    }
  }
  const lines: Line[] = [];
  for (const element of near) {
    if (
      element === document.documentElement ||
      element === document.body ||
      element === anchor ||
      anchor.contains(element) ||
      element.closest('.popup-surface')
    ) {
      continue;
    }
    const r = element.getBoundingClientRect();
    if (r.width === 0 || r.height === 0) continue;
    const covered =
      r.left >= box.left && r.right <= box.right && r.top >= box.top && r.bottom <= box.bottom;
    if (covered) continue;
    const style = getComputedStyle(element);
    const own: Box = { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
    for (const side of ['left', 'right', 'top', 'bottom'] as const) {
      if (!drawsBorder(style, side)) continue;
      const vertical = isVertical(side);
      lines.push({
        vertical,
        at: Math.round(edgeLine(own, side)),
        from: vertical ? r.top : r.left,
        to: vertical ? r.bottom : r.right,
      });
    }
  }
  return lines;
}

/** Whether `line` shows beside the popup's `side` (outside it, or running out from under it). */
function visibleBeside(line: Line, box: Box): boolean {
  const [lo, hi] = line.vertical ? [box.top, box.bottom] : [box.left, box.right];
  const [min, max] = line.vertical ? [box.left, box.right - 1] : [box.top, box.bottom - 1];
  const overlaps = line.from < hi && line.to > lo;
  if (!overlaps) return false;
  const inside = line.at >= min && line.at <= max;
  return !inside || line.from < lo || line.to > hi;
}

function settleEdges(
  position: AnchoredPopupPosition,
  anchor: HTMLElement,
  anchorRect: DOMRect,
  height: number | undefined,
): AnchoredPopupPosition {
  if (typeof window === 'undefined' || typeof document === 'undefined') return position;
  const viewportWidth = window.innerWidth;
  const viewportHeight = window.innerHeight;
  const below = position.top !== undefined;
  const natural = Math.min(height ?? MIN_HEIGHT_PX, position.maxHeight);
  const box: Box = {
    left: position.left,
    right: position.left + position.width,
    top: below ? position.top! : viewportHeight - position.bottom! - natural,
    bottom: below ? position.top! + natural : viewportHeight - position.bottom!,
  };
  // The edges that may move: both sides; the edge facing the trigger; the free
  // edge only with the popup's measured height.
  const facing: Side = below ? 'top' : 'bottom';
  const free: Side = below ? 'bottom' : 'top';
  const sides: Side[] = ['left', 'right', facing, ...(height !== undefined ? [free] : [])];
  const allowed = (side: Side, at: number): boolean => {
    switch (side) {
      case 'left':
        return (
          at >= POPUP_EDGE_PX && box.right - at >= position.width - 2 * POPUP_EDGE_CLEARANCE_PX
        );
      case 'right':
        return (
          at <= viewportWidth - POPUP_EDGE_PX &&
          at - box.left >= position.width - 2 * POPUP_EDGE_CLEARANCE_PX
        );
      case 'top':
        return below ? at >= anchorRect.bottom : at >= POPUP_EDGE_PX;
      case 'bottom':
        return below ? at <= viewportHeight - POPUP_EDGE_PX : at <= anchorRect.top;
    }
  };
  for (let pass = 0; pass < 2; pass++) {
    const lines = linesNear(box, anchor);
    if (lines.length === 0) break;
    let moved = false;
    for (const side of sides) {
      const at = edgeLine(box, side);
      let nearest: Line | undefined;
      for (const line of lines) {
        if (line.vertical !== isVertical(side)) continue;
        const gap = Math.abs(line.at - at);
        if (gap === 0 || gap >= POPUP_EDGE_CLEARANCE_PX || !visibleBeside(line, box)) continue;
        if (!nearest || gap < Math.abs(nearest.at - at)) nearest = line;
      }
      if (!nearest) continue;
      // Onto the line, else the clearance away from it.
      const away = nearest.at + (at > nearest.at ? 1 : -1) * POPUP_EDGE_CLEARANCE_PX;
      const bound = (line: number) => (side === 'right' || side === 'bottom' ? line + 1 : line);
      const target = [nearest.at, away].map(bound).find(value => allowed(side, value));
      if (target === undefined) continue;
      box[side] = target;
      moved = true;
    }
    if (!moved) break;
  }
  const settled: AnchoredPopupPosition = {
    ...position,
    left: box.left,
    width: box.right - box.left,
  };
  if (below) settled.top = box.top;
  else settled.bottom = viewportHeight - box.bottom;
  if (height !== undefined) {
    const span = box.bottom - box.top;
    if (span > natural) settled.minHeight = span;
    else if (span < natural) settled.maxHeight = Math.max(MIN_HEIGHT_PX, span);
  }
  return settled;
}

/** The popup's inline style for a position (`fixed` comes from its class). */
export function anchoredPopupStyle(position: AnchoredPopupPosition): Record<string, string> {
  const style: Record<string, string> = {
    left: `${position.left}px`,
    width: `${position.width}px`,
  };
  if (position.top !== undefined) style['top'] = `${position.top}px`;
  if (position.bottom !== undefined) style['bottom'] = `${position.bottom}px`;
  style['max-height'] = `${position.maxHeight}px`;
  if (position.minHeight !== undefined) style['min-height'] = `${position.minHeight}px`;
  return style;
}

/**
 * Calls `place` whenever `anchor` moves or the viewport changes, while the
 * popup is open (the trigger's row re-flows as its data arrives, a sidebar
 * opens, the window resizes): a per-frame check of the anchor's rect, which
 * re-places only on a change. Given the `popup` element, it measures the
 * popup's height once it is first rendered (before any `minHeight` applies)
 * and passes it to `place`, for `AnchoredPopupOptions.height`. Returns the
 * stop function.
 */
export function followAnchor(
  anchor: () => HTMLElement | undefined,
  place: (height?: number) => void,
  popup?: () => HTMLElement | undefined,
): () => void {
  if (typeof window === 'undefined' || typeof window.requestAnimationFrame !== 'function') {
    return () => undefined;
  }
  let last = '';
  let frame = 0;
  let height: number | undefined;
  const check = () => {
    const element = anchor();
    if (element) {
      const rect = element.getBoundingClientRect();
      const key = `${rect.left},${rect.top},${rect.right},${rect.bottom},${window.innerWidth},${window.innerHeight}`;
      const measured = popup?.()?.offsetHeight;
      const firstHeight = height === undefined && measured !== undefined && measured > 0;
      if (firstHeight) height = measured;
      if (key !== last || firstHeight) {
        last = key;
        place(height);
      }
    }
    frame = window.requestAnimationFrame(check);
  };
  check();
  return () => window.cancelAnimationFrame(frame);
}

export interface SubmenuPosition {
  /** Which side of the parent menu the submenu opens on. */
  side: 'right' | 'left';
  /** From the viewport's left edge. */
  left: number;
  /** From the viewport's top edge. */
  top: number;
  /** The room below `top`, at most 70 % of the viewport (POP-8). */
  maxHeight: number;
}

/**
 * Where a cascading submenu sits (a menu's "Theme ▸"): beside its parent
 * `menu`, `POPUP_GAP_PX` from its edge, on the right when it fits there, else
 * on the left, with its first row level with the parent `item` (`inset` above
 * it: the list's own padding) and moved up as far as needed to keep a
 * `height`-tall submenu inside the viewport. `undefined` when the submenu fits
 * on neither side: a narrow screen, where the caller shows it in place instead.
 */
export function submenuPosition(
  item: HTMLElement,
  menu: HTMLElement,
  width: number,
  options: { height?: number; inset?: number } = {},
): SubmenuPosition | undefined {
  if (typeof window === 'undefined') return undefined;
  const menuRect = menu.getBoundingClientRect();
  const itemRect = item.getBoundingClientRect();
  const viewportWidth = window.innerWidth;
  const viewportHeight = window.innerHeight;
  const right = menuRect.right + POPUP_GAP_PX;
  const left = menuRect.left - POPUP_GAP_PX - width;
  let side: SubmenuPosition['side'];
  if (right + width <= viewportWidth - POPUP_EDGE_PX) side = 'right';
  else if (left >= POPUP_EDGE_PX) side = 'left';
  else return undefined;
  const maxHeight = Math.max(
    MIN_HEIGHT_PX,
    Math.min(Math.round(viewportHeight * 0.7), viewportHeight - 2 * POPUP_EDGE_PX),
  );
  const height = Math.min(options.height ?? 0, maxHeight);
  const preferredTop = itemRect.top - (options.inset ?? 0);
  const top = Math.max(
    POPUP_EDGE_PX,
    Math.min(preferredTop, viewportHeight - POPUP_EDGE_PX - height),
  );
  return {
    side,
    left: side === 'right' ? right : left,
    top,
    maxHeight: Math.min(maxHeight, Math.max(MIN_HEIGHT_PX, viewportHeight - POPUP_EDGE_PX - top)),
  };
}
