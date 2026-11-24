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
 */

/** The gap between a popup and its trigger. */
export const POPUP_GAP_PX = 4;
/** The gap kept between a popup and the viewport's edge. */
export const POPUP_EDGE_PX = 8;
/** The gutter a `[data-popup-boundary]` container keeps its content in (the card's px-3). */
export const POPUP_BOUNDARY_INSET_PX = 12;
/** The least height a popup keeps, even with little room beside its trigger. */
const MIN_HEIGHT_PX = 120;

export interface AnchoredPopupPosition {
  /** From the viewport's top, when the popup opens below its trigger. */
  top?: number;
  /** From the viewport's bottom, when the popup opens above its trigger. */
  bottom?: number;
  left: number;
  width: number;
  /** The room on the popup's side of the trigger, at most 70 % of the viewport (POP-8). */
  maxHeight: number;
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
  if (above) {
    return {
      bottom: viewportHeight - top + POPUP_GAP_PX,
      left,
      width: clampedWidth,
      maxHeight: room(top - POPUP_GAP_PX - POPUP_EDGE_PX),
    };
  }
  return {
    top: bottom + POPUP_GAP_PX,
    left,
    width: clampedWidth,
    maxHeight: room(viewportHeight - bottom - POPUP_GAP_PX - POPUP_EDGE_PX),
  };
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
  return style;
}

/**
 * Calls `place` whenever `anchor` moves or the viewport changes, while the
 * popup is open (the trigger's row re-flows as its data arrives, a sidebar
 * opens, the window resizes): a per-frame check of the anchor's rect, which
 * re-places only on a change. Returns the stop function.
 */
export function followAnchor(anchor: () => HTMLElement | undefined, place: () => void): () => void {
  if (typeof window === 'undefined' || typeof window.requestAnimationFrame !== 'function') {
    return () => undefined;
  }
  let last = '';
  let frame = 0;
  const check = () => {
    const element = anchor();
    if (element) {
      const rect = element.getBoundingClientRect();
      const key = `${rect.left},${rect.top},${rect.right},${rect.bottom},${window.innerWidth},${window.innerHeight}`;
      if (key !== last) {
        last = key;
        place();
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
