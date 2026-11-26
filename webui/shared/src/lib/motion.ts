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
 *   scrollIntoView(el, { block: 'start' })             smooth only when on
 *   setTimeout(done, motionDuration(120))              0 when off, scaled by the speed
 *   if (motionEnabled()) startTween()                  a requestAnimationFrame tween
 *
 * Every accessor is a Solid signal read, so it is reactive inside a tracking
 * scope (JSX, createEffect) and a plain value outside one. The state is the
 * user's `ui.motion` and `ui.motionSpeed` (lib/ui-settings.ts) and the OS's
 * `prefers-reduced-motion`, which `startMotion` follows. Both settings are
 * account preferences (Themes.md THM-8l): the app's sync
 * (webui/app/src/lib/motion-account-sync.ts) hears the user's choices through
 * `onMotionChoice` and shows the account's with `{ fromAccount: true }`.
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

/**
 * Scrolls `element` into view with the motion's behaviour (`scrollBehavior()`).
 * A no-op when the element is missing or the environment has no
 * `Element.scrollIntoView` (jsdom, some embedded views), so a scroll queued
 * from an effect or a microtask cannot throw where nothing is laid out.
 */
export function scrollIntoView(
  element: Element | null | undefined,
  options: Omit<ScrollIntoViewOptions, 'behavior'> = {},
): void {
  if (!element || typeof element.scrollIntoView !== 'function') return;
  element.scrollIntoView({ ...options, behavior: scrollBehavior() });
}

function show(): void {
  applyMotion(motion(), speed());
}

/** A user's choice of one of the two settings, as the account sync hears it. */
export type MotionChoice =
  | { name: 'ui.motion'; value: MotionSetting }
  | { name: 'ui.motionSpeed'; value: MotionSpeed };

const choiceListeners = new Set<(choice: MotionChoice) => void>();

/**
 * Calls `listener` with every choice the user makes (not one the account
 * gave): the app's account sync writes it to the account (Themes.md THM-8l).
 * Returns the unsubscribe function.
 */
export function onMotionChoice(listener: (choice: MotionChoice) => void): () => void {
  choiceListeners.add(listener);
  return () => choiceListeners.delete(listener);
}

/** How a value arrives: the user's choice (the default) or the account's (THM-8b). */
export interface MotionSetOptions {
  /** The account gave it: the device's copy is already saved and nothing is written back. */
  fromAccount?: boolean;
}

/** Saves and applies the user's `ui.motion` (or shows the account's). */
export function setMotionSetting(next: MotionSetting, options: MotionSetOptions = {}): void {
  setSettingSignal(next);
  show();
  if (options.fromAccount) return;
  saveMotionSetting(next);
  for (const listener of choiceListeners) listener({ name: 'ui.motion', value: next });
}

/** Saves and applies the user's `ui.motionSpeed` (or shows the account's). */
export function setMotionSpeed(next: MotionSpeed, options: MotionSetOptions = {}): void {
  setSpeedSignal(next);
  show();
  if (options.fromAccount) return;
  saveMotionSpeedSetting(next);
  for (const listener of choiceListeners) listener({ name: 'ui.motionSpeed', value: next });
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
