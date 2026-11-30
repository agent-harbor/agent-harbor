/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A page's open or closed sidebar as the user's setting (`ui.sidebar.left` /
 * `ui.sidebar.right`, ui-settings.ts): a signal that starts from the saved
 * choice and saves every change, so the choice made on one page holds on the
 * next one (specs/Design-System/WebUI/top-bar.md, TOP-66).
 */

import { createSignal, type Accessor, type Setter } from 'solid-js';

import { readSidebarSetting, saveSidebarSetting, type SidebarSide } from './ui-settings.js';

/**
 * The sidebar's visibility. `initial` (a story's or a phone's start) replaces
 * the saved choice for this page without saving it; a toggle saves.
 */
export function createSidebarPreference(
  side: SidebarSide,
  initial?: boolean,
): [Accessor<boolean>, Setter<boolean>] {
  const [open, setOpen] = createSignal(initial ?? readSidebarSetting(side));
  const set = ((next: boolean | ((previous: boolean) => boolean)) => {
    const value = setOpen(next as boolean);
    saveSidebarSetting(side, value);
    return value;
  }) as Setter<boolean>;
  return [open, set];
}

/** A sidebar as a page shows it: the user's choice, unless the width hid it. */
export interface ShownSidebar {
  /** Whether the sidebar shows (the toggle's pressed state). */
  shown: Accessor<boolean>;
  /**
   * The user's choice (a toggle): shows or hides the sidebar and saves the
   * choice; a function gets what shows now, so a toggle of a sidebar the width
   * hid shows it.
   */
  set: (next: boolean | ((shown: boolean) => boolean)) => void;
}

/**
 * The page's two sidebars over the user's choices (WUI-SH-12, TOP-66). The
 * shell hides a sidebar for the width (`onSidebarHide(side, 'layout')`: only
 * one fits, or none beside the centre) without touching the choice, and
 * `onSidebarsFit` (the window wide enough again) shows what the width hid. A
 * page that opens too narrow for both sidebars (`startHidden`) starts with
 * both hidden the same way, so widening it shows the user's sidebars.
 *
 * `left` and `right` are the choices as the page keeps them: a getter, and a
 * setter that saves (`createSidebarPreference`, or a per-session store).
 */
export function createShownSidebars(
  left: readonly [Accessor<boolean>, (value: boolean) => void],
  right: readonly [Accessor<boolean>, (value: boolean) => void],
  startHidden = false,
): {
  left: ShownSidebar;
  right: ShownSidebar;
  onSidebarHide: (side: SidebarSide, cause?: 'layout' | 'user') => void;
  onSidebarsFit: () => void;
} {
  const one = ([want, setWant]: readonly [Accessor<boolean>, (value: boolean) => void]) => {
    const [hidden, setHidden] = createSignal(startHidden);
    const shown = () => want() && !hidden();
    return {
      shown,
      set: (next: boolean | ((shown: boolean) => boolean)) => {
        const value = typeof next === 'function' ? next(shown()) : next;
        setHidden(false);
        setWant(value);
      },
      hide: () => setHidden(true),
      restore: () => setHidden(false),
    };
  };
  const sides = { left: one(left), right: one(right) };
  return {
    left: { shown: sides.left.shown, set: sides.left.set },
    right: { shown: sides.right.shown, set: sides.right.set },
    onSidebarHide: (side, cause = 'layout') =>
      cause === 'layout' ? sides[side].hide() : sides[side].set(false),
    onSidebarsFit: () => {
      sides.left.restore();
      sides.right.restore();
    },
  };
}
