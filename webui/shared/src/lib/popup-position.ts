/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Where an anchored popup sits (specs/Design-System/WebUI/modals-and-popups.md
 * POP-11, POP-12): 4 px from its trigger, aligned to the trigger's start edge
 * (or its end edge), below it — or above it when the trigger sits in the
 * bottom half of the viewport (the status bar, the instruction card's bottom
 * row) — and clamped 8 px inside the viewport. The popup is `position: fixed`
 * and rendered outside any container that would offset or clip it (a portal).
 */

/** The gap between a popup and its trigger. */
export const POPUP_GAP_PX = 4;
/** The gap kept between a popup and the viewport's edge. */
export const POPUP_EDGE_PX = 8;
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
}

/** The position of a `width`-wide popup anchored to `anchor`. */
export function anchoredPopupPosition(
  anchor: HTMLElement,
  width: number,
  options: AnchoredPopupOptions = {},
): AnchoredPopupPosition {
  const rect = anchor.getBoundingClientRect();
  const viewportWidth = typeof window === 'undefined' ? width : window.innerWidth;
  const viewportHeight = typeof window === 'undefined' ? 0 : window.innerHeight;
  const clampedWidth = Math.min(width, Math.max(0, viewportWidth - 2 * POPUP_EDGE_PX));
  const preferred = options.align === 'end' ? rect.right - clampedWidth : rect.left;
  const left = Math.max(
    POPUP_EDGE_PX,
    Math.min(preferred, viewportWidth - clampedWidth - POPUP_EDGE_PX),
  );
  // POP-8: at most 70 vh, and never squeezed below a few rows.
  const room = (space: number) =>
    Math.max(MIN_HEIGHT_PX, Math.min(Math.round(viewportHeight * 0.7), space));
  const above =
    options.side === 'above' ||
    (options.side === undefined && viewportHeight > 0 && rect.top > viewportHeight / 2);
  if (above) {
    return {
      bottom: viewportHeight - rect.top + POPUP_GAP_PX,
      left,
      width: clampedWidth,
      maxHeight: room(rect.top - POPUP_GAP_PX - POPUP_EDGE_PX),
    };
  }
  return {
    top: rect.bottom + POPUP_GAP_PX,
    left,
    width: clampedWidth,
    maxHeight: room(viewportHeight - rect.bottom - POPUP_GAP_PX - POPUP_EDGE_PX),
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
