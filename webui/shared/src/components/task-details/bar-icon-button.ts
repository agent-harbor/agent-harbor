/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The one look of the icon actions of the top bar and the status bar (the
 * operator, 2026-11-19: "Why is the share icon using a different color in its
 * dimmed non-mouse over state"): share, open in IDE, the sidebar toggles, the
 * menu, the inbox's bell, Prev and Next. One colour at rest, one hover, one
 * pressed (on) state and one focus ring.
 */

/**
 * Colour, hover, press and focus ring, without a size (for buttons sized by
 * their content). An open trigger shows its pressed fill alone: the ring is
 * not drawn on top of it (it would read as a second, focus-like state).
 */
export const BAR_ICON_TONE_CLASS =
  'transition-colors duration-fast focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand/60 aria-expanded:focus-visible:ring-0 disabled:cursor-not-allowed disabled:text-muted disabled:hover:bg-transparent';

/** At rest (off). */
const REST =
  'text-secondary hover:bg-surface-hover hover:text-heading active:bg-surface-hover active:text-heading';
/**
 * The pressed fill: a brand tint, visible on the chrome in both themes (the
 * hover fill is ~1.1:1 on the dark bar), so pressed never reads as the focus
 * ring (modals-and-popups.md POP-13, WUI-HF-8). For a trigger that keeps its
 * own text colour while pressed (the bell keeps its urgency tone).
 */
export const BAR_ICON_ON_FILL_CLASS = 'bg-brand/15 hover:bg-brand/20';

/** Pressed: a toggled panel, an open menu, an active share. */
const ON = `${BAR_ICON_ON_FILL_CLASS} text-heading`;

const SIZE = {
  /** 28 px, the bar's control height. */
  md: 'h-7 w-7',
  /** 24 px, the breadcrumb's small actions. */
  sm: 'h-6 w-6',
  /** The status bar's 20 px row. */
  xs: 'h-5 min-w-5',
  /** Sized by the caller. */
  none: '',
} as const;

export type BarIconButtonSize = keyof typeof SIZE;

/** The class of a bar icon button: `size` and whether it is on (pressed). */
export function barIconButtonClass(
  options: { size?: BarIconButtonSize; on?: boolean } = {},
): string {
  const size = SIZE[options.size ?? 'md'];
  return `inline-flex flex-none items-center justify-center rounded-md ${size} ${BAR_ICON_TONE_CLASS} ${options.on ? ON : REST}`;
}

/** Only the colours (rest or on), for a button whose shape is its own. */
export function barIconToneClass(on = false): string {
  return `${BAR_ICON_TONE_CLASS} ${on ? ON : REST}`;
}
