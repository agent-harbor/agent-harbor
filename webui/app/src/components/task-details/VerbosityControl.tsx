/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The activity feed's level key (specs/Activity-Feed-Presentation.md,
 * AFP-AREQ4): the GUI style control (GuiStyleControl.tsx, activity-feed-gui.md
 * FST-B-25) sets the level a style maps to; `Alt+V` (`⌥V`) cycles it. A
 * change holds for this session's view; "Save as default" makes it the
 * user's `ui.activity.verbosity`.
 */

import {
  nextVerbosity,
  type Verbosity,
} from '@agent-harbor/webui-shared/lib/activity-presentation';

/** Whether the browser runs on macOS (its keys read ⌥, not Alt). */
const onMac = () =>
  typeof navigator !== 'undefined' && /mac/i.test(navigator.platform || navigator.userAgent);

/** The knob's key as the bar and the help show it. */
export const verbosityKeyLabel = (): string => `${onMac() ? '⌥' : 'Alt+'}V`;

/** Whether a keydown is the knob's key (by its code: ⌥V types `√` on macOS). */
export const isVerbosityKey = (event: KeyboardEvent): boolean =>
  event.altKey && !event.ctrlKey && !event.metaKey && event.code === 'KeyV';

export { nextVerbosity };

/** The GUI style control's props (the page's level, its saved default, the view). */
export interface VerbosityMenuButtonProps {
  level: Verbosity;
  /** The user's saved level (`ui.activity.verbosity`). */
  saved: Verbosity;
  onChange: (level: Verbosity) => void;
  onSave: () => void;
  /** Whether GUI is the view shown (choosing a level otherwise switches to it). */
  guiShown: boolean;
  onShowGui: () => void;
  /** The look of the switch's segment, as selected or not. */
  class?: string;
}
