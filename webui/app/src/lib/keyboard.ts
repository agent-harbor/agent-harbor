/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The on-screen keyboard on a phone (specs/WebUI-PRD.md WUI-PHONE-AREQ1;
 * top-bar.md TOP-72). The viewport meta's `interactive-widget=resizes-content`
 * already shrinks the layout above the keyboard where the browser honours it;
 * Safari does not, so the page watches `visualViewport` too. While the
 * keyboard is up over a focused text field, the document element carries
 * `data-keyboard-open`, and the bottom band steps aside (app.css) so the
 * focused field and its form's submit row stay visible.
 *
 * Reference: https://developer.mozilla.org/en-US/docs/Web/API/VisualViewport
 */

/** The share of the tallest viewport the keyboard must take to count as up. */
const KEYBOARD_SHARE = 0.25;

/** Whether the keyboard is up, from what the page can observe. */
export function keyboardOpen(state: {
  textFocused: boolean;
  viewportHeight: number;
  tallest: number;
}): boolean {
  return state.textFocused && state.viewportHeight <= state.tallest * (1 - KEYBOARD_SHARE);
}

/** A focused element, as far as the watch reads it. */
interface Focused {
  tagName: string;
  isContentEditable?: boolean;
  type?: string;
}

/** Whether typing into `el` raises the keyboard. */
function takesText(el: Focused | null): boolean {
  if (!el) return false;
  if (el.isContentEditable) return true;
  if (el.tagName === 'TEXTAREA') return true;
  if (el.tagName !== 'INPUT') return false;
  const type = (el.type ?? 'text').toLowerCase();
  return !['button', 'checkbox', 'radio', 'range', 'color', 'file', 'submit', 'reset'].includes(
    type,
  );
}

/** What the watch needs from the window; injectable for tests. */
export interface KeyboardHost {
  visualViewport:
    | {
        readonly height: number;
        readonly width: number;
        addEventListener(type: 'resize', fn: () => void): void;
      }
    | undefined;
  activeElement(): Focused | null;
  root: { setAttribute(name: string, value: string): void; removeAttribute(name: string): void };
  /** Call `fn` when the focus moves (focusin and focusout). */
  onFocusChange(fn: () => void): void;
}

/** Watch for the keyboard and mark the document element while it is up. */
export function watchOnScreenKeyboard(host: KeyboardHost = browserHost()): void {
  const viewport = host.visualViewport;
  if (!viewport) return;
  // The tallest height seen at the current width: turning the phone changes
  // the width and starts again, so a landscape viewport is not a keyboard.
  let width = viewport.width;
  let tallest = viewport.height;
  const update = () => {
    if (viewport.width !== width) {
      width = viewport.width;
      tallest = viewport.height;
    }
    tallest = Math.max(tallest, viewport.height);
    const open = keyboardOpen({
      textFocused: takesText(host.activeElement()),
      viewportHeight: viewport.height,
      tallest,
    });
    if (open) host.root.setAttribute('data-keyboard-open', '');
    else host.root.removeAttribute('data-keyboard-open');
  };
  viewport.addEventListener('resize', update);
  host.onFocusChange(update);
}

function browserHost(): KeyboardHost {
  return {
    visualViewport: globalThis.visualViewport ?? undefined,
    activeElement: () => document.activeElement as Focused | null,
    root: document.documentElement,
    onFocusChange: fn => {
      document.addEventListener('focusin', fn);
      document.addEventListener('focusout', () => setTimeout(fn, 0));
    },
  };
}
