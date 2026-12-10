/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The shell's widths and breakpoints, in one place (the WebUI Design Brief,
 * WUI-SH-5 and WUI-SH-12; left-sidebar.md, right-sidebar.md, top-bar.md): the
 * three columns' minimums and the two breakpoints they give.
 *
 * - From {@link SIDEBARS_SIDE_BY_SIDE_MIN_PX} (808 px) both sidebars sit
 *   beside the centre at their minimum widths.
 * - Below it the sidebars start hidden (the page alone) and show one at a
 *   time: opening one hides the other.
 * - Below {@link SIDEBAR_OVERLAY_BELOW_PX} (584 px) not even one sidebar fits
 *   beside the centre: a sidebar's toggle opens it as a full-screen overlay
 *   over the content (its own close button, Escape closes it, the focus kept
 *   in it, the page behind it inert).
 */

/** A sidebar's least width beside the centre (WUI-SH-5). */
export const SIDEBAR_MIN_WIDTH_PX = 220;
/** The centre column's least width (WUI-SH-5). */
export const CENTER_MIN_WIDTH_PX = 360;
/** The width of a resize handle between two columns (its `w-1`). */
export const RESIZE_HANDLE_PX = 4;

/** From this shell width both sidebars and the centre fit side by side. */
export const SIDEBARS_SIDE_BY_SIDE_MIN_PX =
  2 * SIDEBAR_MIN_WIDTH_PX + 2 * RESIZE_HANDLE_PX + CENTER_MIN_WIDTH_PX;

/** Below this shell width a sidebar no longer fits beside the centre: it opens as an overlay. */
export const SIDEBAR_OVERLAY_BELOW_PX =
  SIDEBAR_MIN_WIDTH_PX + RESIZE_HANDLE_PX + CENTER_MIN_WIDTH_PX;

/**
 * The room the centre and an open right sidebar share in a shell `width` px
 * wide beside a left sidebar `left` px wide (0: hidden): the shell less the
 * left sidebar and both resize handles.
 */
export function centreAndRightRoom(width: number, left: number): number {
  return width - (left > 0 ? left + RESIZE_HANDLE_PX : 0) - RESIZE_HANDLE_PX;
}

/**
 * Whether the right sidebar opens collapsed (task-details.md § 3.1, TDP-18):
 * the even split of {@link centreAndRightRoom} would leave the centre under
 * {@link CENTER_MIN_WIDTH_PX} (at 900 px beside a 288 px left sidebar).
 */
export function rightSidebarStartsCollapsed(width: number, left: number): boolean {
  return Math.floor(centreAndRightRoom(width, left) / 2) < CENTER_MIN_WIDTH_PX;
}

/**
 * Whether an open right sidebar overlays the centre (TDP-18): what the centre
 * leaves above {@link CENTER_MIN_WIDTH_PX} is under the sidebar's own
 * {@link SIDEBAR_MIN_WIDTH_PX}, so it does not fit beside the centre.
 */
export function rightSidebarOverlaysCentre(width: number, left: number): boolean {
  return centreAndRightRoom(width, left) - CENTER_MIN_WIDTH_PX < SIDEBAR_MIN_WIDTH_PX;
}

/** How the shell presents its sidebars at a width. */
export type SidebarPresentation = 'side-by-side' | 'one-at-a-time' | 'overlay';

/** The presentation at a shell `width`. */
export function sidebarPresentation(width: number): SidebarPresentation {
  if (width < SIDEBAR_OVERLAY_BELOW_PX) return 'overlay';
  if (width < SIDEBARS_SIDE_BY_SIDE_MIN_PX) return 'one-at-a-time';
  return 'side-by-side';
}

/**
 * Whether a page opening in this window starts with its sidebars hidden (the
 * page alone): a window narrower than {@link SIDEBARS_SIDE_BY_SIDE_MIN_PX}.
 * The user's saved choice is not changed (`createShownSidebars`): a toggle
 * shows a sidebar, and widening the window shows the user's sidebars.
 */
export function sidebarsStartHidden(): boolean {
  return (
    typeof window !== 'undefined' &&
    !!window.matchMedia?.(`(max-width: ${SIDEBARS_SIDE_BY_SIDE_MIN_PX - 1}px)`).matches
  );
}
