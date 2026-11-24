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
