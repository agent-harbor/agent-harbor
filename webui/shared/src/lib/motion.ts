/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The one switch for motion in the WebUI (specs/Design-System/Design-System.md,
 * "Motion"). The operator (2026-11-25): "The use of animations should be
 * controlled by a configuraton value everywhere".
 *
 * CSS motion reads app.css's motion tokens, which follow the root's
 * `data-motion` and `--motion-scale` (lib/motion-setting.ts). Motion driven
 * from script goes through this module instead:
 *
 *   el.scrollIntoView({ behavior: scrollBehavior() })   smooth only when on
 *   setTimeout(done, motionDuration(120))              0 when off, scaled by the speed
 *   if (motionEnabled()) startTween()                  a requestAnimationFrame tween
 *
 * Every accessor is a Solid signal read, so it is reactive inside a tracking
 * scope (JSX, createEffect) and a plain value outside one. The state is the
 * user's `ui.motion` and `ui.motionSpeed` (lib/ui-settings.ts) and the OS's
 * `prefers-reduced-motion`, which `startMotion` follows.
 */

import { createSignal } from 'solid-js';

import {
  applyMotion,
  motionFactor,
  prefersReducedMotion,
  REDUCED_MOTION_QUERY,
  resolveMotion,
  type Motion,
  type MotionSetting,
  type MotionSpeed,
} from './motion-setting.js';
import {
  readMotionSetting,
  readMotionSpeedSetting,
  saveMotionSetting,
  saveMotionSpeedSetting,
} from './ui-settings.js';

export type { Motion, MotionSetting, MotionSpeed } from './motion-setting.js';

const [setting, setSettingSignal] = createSignal<MotionSetting>(readMotionSetting());
const [speed, setSpeedSignal] = createSignal<MotionSpeed>(readMotionSpeedSetting());
const [osReduced, setOsReduced] = createSignal(prefersReducedMotion());

/** The user's `ui.motion` choice. */
export function motionSetting(): MotionSetting {
  return setting();
}

/** The user's `ui.motionSpeed` choice. */
export function motionSpeed(): MotionSpeed {
  return speed();
}

/** The motion on screen: the setting, with `system` resolved against the OS. */
export function motion(): Motion {
  return resolveMotion(setting(), osReduced());
}

/** Whether anything may move. */
export function motionEnabled(): boolean {
  return motion() === 'on';
}

/** The factor durations are multiplied by: the speed's, or 0 when motion is off. */
export function motionScale(): number {
  return motionEnabled() ? motionFactor(speed()) : 0;
}

/** A duration in ms for script-driven motion: scaled by the speed, 0 when off. */
export function motionDuration(ms: number): number {
  return ms * motionScale();
}

/** The `behavior` of a script scroll: `smooth` when motion is on, else `auto`. */
export function scrollBehavior(): ScrollBehavior {
  return motionEnabled() ? 'smooth' : 'auto';
}

function show(): void {
  applyMotion(motion(), speed());
}

/** Saves and applies the user's `ui.motion`. */
export function setMotionSetting(next: MotionSetting): void {
  setSettingSignal(next);
  saveMotionSetting(next);
  show();
}

/** Saves and applies the user's `ui.motionSpeed`. */
export function setMotionSpeed(next: MotionSpeed): void {
  setSpeedSignal(next);
  saveMotionSpeedSetting(next);
  show();
}

/**
 * Applies the motion to the root and follows the OS's reduced-motion
 * preference (for `system`) until the returned function is called. The
 * app's entry and Storybook's preview call it where they apply the theme.
 */
export function startMotion(): () => void {
  setOsReduced(prefersReducedMotion());
  show();
  let query: MediaQueryList | undefined;
  try {
    query = globalThis.matchMedia?.(REDUCED_MOTION_QUERY);
  } catch {
    query = undefined;
  }
  if (!query?.addEventListener) return () => {};
  const onChange = () => {
    setOsReduced(query!.matches);
    show();
  };
  query.addEventListener('change', onChange);
  return () => query!.removeEventListener('change', onChange);
}
