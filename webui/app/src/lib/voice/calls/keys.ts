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
 * - **Focus moves by the arrows** "to the nearest control in that direction"
 *   on the call panel, the call bar and the verdict review, except where the
 *   focused control uses the arrows itself (a text field, a select, a slider,
 *   a composite widget), which keeps them; Back or Tab leaves it.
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

/** A direction of the arrow keys. */
export type ArrowDirection = 'up' | 'down' | 'left' | 'right';

/** The arrow keys' directions (`KeyboardEvent.key`; webOS sends the same, as 37–40). */
export function arrowDirection(event: { key?: string | undefined }): ArrowDirection | undefined {
  switch (event.key) {
    case 'ArrowUp':
      return 'up';
    case 'ArrowDown':
      return 'down';
    case 'ArrowLeft':
      return 'left';
    case 'ArrowRight':
      return 'right';
    default:
      return undefined;
  }
}

/** A control's box, as `getBoundingClientRect` gives it. */
export interface ControlBox {
  left: number;
  top: number;
  width: number;
  height: number;
}

/**
 * The control nearest `from` in `direction`, among `candidates` (`from`
 * itself is skipped), or `undefined` when none lies that way. A control
 * lies that way when its centre is beyond `from`'s centre in that
 * direction; the nearest is the one with the smallest distance along the
 * direction plus twice the distance across it, so a control in line wins
 * over a nearer one off to the side.
 */
export function nearestInDirection<T extends ControlBox>(
  from: ControlBox,
  candidates: readonly T[],
  direction: ArrowDirection,
): T | undefined {
  const centre = (b: ControlBox) => ({ x: b.left + b.width / 2, y: b.top + b.height / 2 });
  const origin = centre(from);
  let best: { box: T; score: number } | undefined;
  for (const candidate of candidates) {
    if (candidate === from) continue;
    const c = centre(candidate);
    const dx = c.x - origin.x;
    const dy = c.y - origin.y;
    const along =
      direction === 'left' ? -dx : direction === 'right' ? dx : direction === 'up' ? -dy : dy;
    const across = direction === 'left' || direction === 'right' ? Math.abs(dy) : Math.abs(dx);
    if (along <= 0) continue;
    const score = along + 2 * across;
    if (!best || score < best.score) best = { box: candidate, score };
  }
  return best?.box;
}

/** Roles whose widgets use the arrow keys themselves (WAI-ARIA composite widgets). */
const ARROW_ROLES = new Set([
  'radio',
  'radiogroup',
  'listbox',
  'option',
  'grid',
  'gridcell',
  'menu',
  'menuitem',
  'menuitemradio',
  'menuitemcheckbox',
  'slider',
  'spinbutton',
  'tab',
  'tablist',
  'tree',
  'treeitem',
  'combobox',
]);

/**
 * Whether the arrows move the focus away from `element`: not in a text
 * field, a select, a slider or a composite widget, whose arrows keep their
 * role (Back, or Tab, leaves those).
 */
export function arrowsMoveFocusFrom(element: Element | null): boolean {
  if (!element) return false;
  const tag = element.tagName;
  if (tag === 'TEXTAREA' || tag === 'SELECT') return false;
  if (tag === 'INPUT') {
    const type = (element as HTMLInputElement).type;
    return type === 'button' || type === 'submit' || type === 'checkbox' || type === 'reset';
  }
  if ((element as HTMLElement).isContentEditable) return false;
  const role = element.getAttribute('role');
  return !(role && ARROW_ROLES.has(role));
}

/** The focusable controls of `container`, as Tab reaches them. */
function controlsOf(container: HTMLElement): HTMLElement[] {
  return Array.from(
    container.querySelectorAll<HTMLElement>(
      'button:not([disabled]), a[href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), summary, [tabindex]:not([tabindex="-1"])',
    ),
  ).filter(element => !element.closest('[hidden], [inert]'));
}

/**
 * A `keydown` handler for a call surface's container: an arrow key moves the
 * focus to the nearest control in its direction inside `container`, unless
 * the focused control keeps the arrows. Returns whether it moved the focus.
 */
export function moveFocusByArrow(event: KeyboardEvent, container: HTMLElement): boolean {
  const direction = arrowDirection(event);
  const from = event.target instanceof HTMLElement ? event.target : null;
  if (!direction || event.defaultPrevented || !from || !arrowsMoveFocusFrom(from)) return false;
  if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return false;
  const controls = controlsOf(container);
  const boxes = controls.map(element => ({ element, box: element.getBoundingClientRect() }));
  const origin = boxes.find(entry => entry.element === from)?.box;
  if (!origin) return false;
  const next = nearestInDirection(
    origin,
    boxes.map(entry => entry.box),
    direction,
  );
  const target = boxes.find(entry => entry.box === next)?.element;
  if (!target) return false;
  event.preventDefault();
  target.focus();
  return true;
}
