/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call surfaces' keys (specs/WebUI-PRD.md WCALL-AREQ10: every call
 * surface works by keyboard and D-pad).
 *
 * - **Back** is Escape, a remote's Back key, or the browser's back. TV
 *   browsers report a remote's Back in their own way: webOS as `keyCode` 461
 *   (https://webostv.developer.lge.com/develop/guides/magic-remote), others
 *   as the `GoBack` or `BrowserBack` key
 *   (https://developer.mozilla.org/docs/Web/API/UI_Events/Keyboard_event_key_values).
 * - **Where focus starts.** A ring takes the focus to Answer, and "a key
 *   press that began before the focus moved, or within 500 ms of the move,
 *   does not activate Answer". The guard below tracks the activation keys'
 *   presses against the move.
 */

/** Whether a key event is Back. */
export function isBackKey(event: {
  key?: string | undefined;
  keyCode?: number | undefined;
}): boolean {
  return (
    event.key === 'Escape' ||
    event.key === 'GoBack' ||
    event.key === 'BrowserBack' ||
    event.keyCode === 461
  );
}

/** The keys that activate a focused button (`KeyboardEvent.code`). */
const ACTIVATION_KEYS = new Set(['Enter', 'NumpadEnter', 'Space']);

/** How long after the focus moves a new press still does not activate. */
export const FOCUS_SETTLE_MS = 500;

/**
 * How long a released press still counts: Space activates a button on its
 * release, so the release comes just before the activation.
 */
const RELEASE_COUNTS_MS = 100;

export interface KeyPressGuard {
  /** An activation key went down (`repeat`: the event is an auto-repeat). */
  keyDown(code: string, repeat: boolean): void;
  /** It went up; returns whether that press is one the guard blocks. */
  keyUp(code: string): boolean;
  /** The focus moved to the guarded control now. */
  focusMoved(): void;
  /** Whether an activation now came from a press the guard blocks. */
  blocksActivation(): boolean;
}

/** A guard over `now` (milliseconds; `performance.now` in the page). */
export function createKeyPressGuard(now: () => number): KeyPressGuard {
  // Each activation key that is down, with when its press began. A key whose
  // first keydown the page sees is a repeat was down before the page knew of
  // it: it began before anything.
  const down = new Map<string, number>();
  let released: { began: number; at: number } | undefined;
  let movedAt: number | undefined;

  const early = (began: number) => movedAt !== undefined && began < movedAt + FOCUS_SETTLE_MS;

  return {
    keyDown(code, repeat) {
      if (!ACTIVATION_KEYS.has(code) || down.has(code)) return;
      down.set(code, repeat ? Number.NEGATIVE_INFINITY : now());
    },
    keyUp(code) {
      const began = down.get(code);
      down.delete(code);
      if (began === undefined) return false;
      released = { began, at: now() };
      return early(began);
    },
    focusMoved() {
      movedAt = now();
    },
    blocksActivation() {
      for (const began of down.values()) if (early(began)) return true;
      return (
        released !== undefined && now() - released.at < RELEASE_COUNTS_MS && early(released.began)
      );
    },
  };
}
