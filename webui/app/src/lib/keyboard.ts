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
 * focused field and its form's submit row stay visible. A live call's bar
 * stays (WCALL-AREQ4): `--keyboard-inset` on the document element is how
 * much of the layout viewport the keyboard covers, which Safari leaves full
 * height, and the bar is lifted by it onto the keyboard's top edge.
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

/**
 * How far the keyboard covers the bottom of the layout viewport: the layout
 * height below the visual viewport's bottom edge. Zero where the layout
 * shrinks with the keyboard (`interactive-widget=resizes-content`).
 */
export function keyboardInset(state: {
  layoutHeight: number;
  viewportHeight: number;
  viewportTop: number;
}): number {
  return Math.max(0, Math.round(state.layoutHeight - state.viewportHeight - state.viewportTop));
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
        readonly offsetTop: number;
        addEventListener(type: 'resize' | 'scroll', fn: () => void): void;
      }
    | undefined;
  /** The layout viewport's height (the document element's client height). */
  layoutHeight(): number;
  activeElement(): Focused | null;
  root: {
    setAttribute(name: string, value: string): void;
    removeAttribute(name: string): void;
    style: { setProperty(name: string, value: string): void; removeProperty(name: string): string };
  };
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
    if (open) {
      host.root.setAttribute('data-keyboard-open', '');
      const inset = keyboardInset({
        layoutHeight: host.layoutHeight(),
        viewportHeight: viewport.height,
        viewportTop: viewport.offsetTop,
      });
      host.root.style.setProperty('--keyboard-inset', `${inset}px`);
    } else {
      host.root.removeAttribute('data-keyboard-open');
      host.root.style.removeProperty('--keyboard-inset');
    }
  };
  viewport.addEventListener('resize', update);
  // Safari scrolls the visual viewport inside the layout one as the field
  // moves into view; the lift follows it.
  viewport.addEventListener('scroll', update);
  host.onFocusChange(update);
}

function browserHost(): KeyboardHost {
  return {
    visualViewport: globalThis.visualViewport ?? undefined,
    layoutHeight: () => document.documentElement.clientHeight,
    activeElement: () => document.activeElement as Focused | null,
    root: document.documentElement,
    onFocusChange: fn => {
      document.addEventListener('focusin', fn);
      document.addEventListener('focusout', () => setTimeout(fn, 0));
    },
  };
}
