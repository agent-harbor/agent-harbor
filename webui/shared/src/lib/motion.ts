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
 *   animateHeightChanges(panel, content)               a box follows its content's height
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

/**
 * The base durations of app.css's `--motion-duration-*` tokens, in ms, for
 * script-driven motion (`motionDuration(MOTION_MS.base)`); the motion token
 * test keeps them equal to the CSS.
 */
export const MOTION_MS = { fast: 120, base: 200, slow: 300 } as const;

/** app.css's `--motion-ease-out`, for script-driven motion (the motion token test keeps it equal). */
export const MOTION_EASE_OUT = 'cubic-bezier(0, 0, 0.2, 1)';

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

/** A box whose height `animateHeightChanges` animates. */
interface SizeState {
  running: Animation | undefined;
  waiters: (() => void)[];
}

const sizing = new WeakMap<Element, SizeState>();

function heightOf(el: HTMLElement): number {
  return el.getBoundingClientRect().height;
}

export interface HeightChangeOptions {
  /**
   * The scroll container between `target` and `content` (a dialog's body):
   * its vertical overflow is hidden while the box grows, so no scrollbar
   * comes and goes mid-way and the content does not reflow.
   */
  clip?: HTMLElement | undefined;
  /**
   * Called whenever the box shows a size it may animate away from: when a
   * change has settled, and mid-way just before a change interrupts it. A
   * layout that pins one edge re-pins it here, where it is on screen, so
   * the next change moves only the other edge.
   */
  holdEdge?: (() => void) | undefined;
}

/**
 * Animates `target`'s height whenever `content` (inside it) changes size, so
 * a box that follows its content (a dialog whose details open and close)
 * resizes smoothly instead of jumping (Design-System.md, "Motion" → Size
 * changes). A FLIP-style measure: a ResizeObserver hears the content's new
 * size after layout and before paint; the box's height animates from the
 * height it showed to its new natural height (its own max-height
 * included), over the base token at the ease-out curve. The content is laid
 * out at its final size from the first frame: only the box's edge moves.
 *
 * Interruptible: a change mid-way starts from the height on screen, so a
 * second click reverses without a jump. Instant when motion is off
 * (`ui.motion`, the OS's reduced motion) or where there is no Web Animations
 * API or ResizeObserver. Which edge stays put is the layout's business (a
 * box pinned at its top grows downward). Returns the function that stops it.
 */
export function animateHeightChanges(
  target: HTMLElement,
  content: HTMLElement,
  options: HeightChangeOptions = {},
): () => void {
  if (typeof ResizeObserver === 'undefined') return () => {};
  const state: SizeState = { running: undefined, waiters: [] };
  sizing.set(target, state);
  let shown = heightOf(target);
  let clipped: string | undefined;
  const unclip = () => {
    if (clipped === undefined || !options.clip) return;
    options.clip.style.overflowY = clipped;
    clipped = undefined;
  };
  const settle = () => {
    state.running = undefined;
    unclip();
    options.holdEdge?.();
    shown = heightOf(target);
    const waiters = state.waiters.splice(0);
    for (const fn of waiters) fn();
  };
  // The observer's first report is the sizes it starts from, not a change.
  let primed = false;
  const onResize = (entries: ResizeObserverEntry[]) => {
    if (!primed) {
      primed = true;
      if (!state.running) shown = heightOf(target);
      return;
    }
    if (!entries.some(entry => entry.target === content)) {
      // The box alone changed (the viewport, its max-height): follow it.
      if (!state.running) shown = heightOf(target);
      return;
    }
    const from = state.running ? heightOf(target) : shown;
    const previous = state.running;
    state.running = undefined;
    if (previous) {
      options.holdEdge?.();
      previous.onfinish = null;
      previous.cancel();
    }
    const to = heightOf(target);
    if (!motionEnabled() || typeof target.animate !== 'function' || Math.abs(to - from) < 1) {
      settle();
      return;
    }
    if (options.clip && to > from && clipped === undefined) {
      clipped = options.clip.style.overflowY;
      options.clip.style.overflowY = 'hidden';
    } else if (to <= from) unclip();
    const animation = target.animate([{ height: `${from}px` }, { height: `${to}px` }], {
      duration: motionDuration(MOTION_MS.base),
      easing: MOTION_EASE_OUT,
    });
    state.running = animation;
    animation.onfinish = () => {
      if (state.running === animation) settle();
    };
  };
  const observer = new ResizeObserver(onResize);
  observer.observe(content);
  observer.observe(target);
  return () => {
    observer.disconnect();
    state.running?.cancel();
    state.running = undefined;
    unclip();
    sizing.delete(target);
    const waiters = state.waiters.splice(0);
    for (const fn of waiters) fn();
  };
}

/**
 * Runs `fn` once the box around `el` has settled after a change made just
 * now: two frames later (the change is laid out and its size animation, if
 * any, has started), or when that animation ends. For what reads the final
 * geometry: a scroll that brings an opened area into view.
 */
export function afterSizeSettles(el: Element | null | undefined, fn: () => void): void {
  const run = () => {
    for (let p = el; p; p = p.parentElement) {
      const state = sizing.get(p);
      if (state?.running) {
        state.waiters.push(fn);
        return;
      }
    }
    fn();
  };
  const frame = globalThis.requestAnimationFrame;
  if (typeof frame !== 'function') {
    queueMicrotask(run);
    return;
  }
  frame(() => frame(run));
}
