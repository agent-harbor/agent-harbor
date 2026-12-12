/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI's motion settings (specs/Design-System/Design-System.md,
 * "Motion"; specs/Design-System/WebUI/settings.md): what the personal UI
 * settings `ui.motion` and `ui.motionSpeed` may hold, and how they mark the
 * root element:
 *
 *   <html data-motion="on" style="--motion-scale: 1.5">
 *
 * `data-motion` is the resolved choice (`on` or `off`); app.css's motion
 * tokens (`--motion-duration-*`) multiply by `--motion-scale` and are 0 under
 * `[data-motion='off']`, where every animation, transition and smooth scroll
 * is also switched off. Script-driven motion reads the same state through
 * `lib/motion.ts`.
 */

import { format, t } from '../l10n';

/** The user's choice: `system` follows `prefers-reduced-motion`. */
export type MotionSetting = 'system' | 'on' | 'off';

/** What the root shows: motion on or off. */
export type Motion = 'on' | 'off';

/** The choices; each `label` is a getter, read in the current locale. */
export const MOTION_SETTINGS = [
  {
    id: 'system',
    get label() {
      return format(t({ ctx: 'motion setting: follow the system' })`System`);
    },
  },
  {
    id: 'on',
    get label() {
      return format(t({ ctx: 'motion setting' })`On`);
    },
  },
  {
    id: 'off',
    get label() {
      return format(t({ ctx: 'motion setting' })`Off`);
    },
  },
] as const satisfies readonly { id: MotionSetting; label: string }[];

export const DEFAULT_MOTION_SETTING: MotionSetting = 'system';

/** The speed steps and the factor each multiplies every motion duration by. */
export const MOTION_SPEEDS = [
  {
    id: 'slow',
    get label() {
      return format(t({ ctx: 'motion speed' })`Slow`);
    },
    factor: 1.5,
  },
  {
    id: 'normal',
    get label() {
      return format(t({ ctx: 'motion speed' })`Normal`);
    },
    factor: 1,
  },
  {
    id: 'fast',
    get label() {
      return format(t({ ctx: 'motion speed' })`Fast`);
    },
    factor: 0.6,
  },
] as const;

export type MotionSpeed = (typeof MOTION_SPEEDS)[number]['id'];

export const DEFAULT_MOTION_SPEED: MotionSpeed = 'normal';

/** The root attribute that says whether motion is on. */
export const MOTION_ATTRIBUTE = 'data-motion';

/** The root custom property every motion duration is multiplied by. */
export const MOTION_SCALE_PROPERTY = '--motion-scale';

/** The media query `system` follows. */
export const REDUCED_MOTION_QUERY = '(prefers-reduced-motion: reduce)';

export function parseMotionSetting(value: string | null | undefined): MotionSetting {
  return value === 'system' || value === 'on' || value === 'off' ? value : DEFAULT_MOTION_SETTING;
}

export function parseMotionSpeed(value: string | null | undefined): MotionSpeed {
  return MOTION_SPEEDS.find(speed => speed.id === value)?.id ?? DEFAULT_MOTION_SPEED;
}

/** The factor a speed multiplies durations by (Normal is 1). */
export function motionFactor(speed: MotionSpeed): number {
  return MOTION_SPEEDS.find(step => step.id === speed)!.factor;
}

/** Whether the OS asks for reduced motion. */
export function prefersReducedMotion(): boolean {
  try {
    return globalThis.matchMedia?.(REDUCED_MOTION_QUERY).matches ?? false;
  } catch {
    return false;
  }
}

/** The motion a setting shows: `system` is off when the OS asks for reduced motion. */
export function resolveMotion(
  setting: MotionSetting,
  osPrefersReduced = prefersReducedMotion(),
): Motion {
  if (setting !== 'system') return setting;
  return osPrefersReduced ? 'off' : 'on';
}

/** Marks the root element: `data-motion`, and `--motion-scale` for the speed. */
export function applyMotion(
  motion: Motion,
  speed: MotionSpeed,
  root: HTMLElement | undefined = globalThis.document?.documentElement,
): void {
  if (!root) return;
  root.setAttribute(MOTION_ATTRIBUTE, motion);
  root.style?.setProperty(MOTION_SCALE_PROPERTY, String(motionFactor(speed)));
}
