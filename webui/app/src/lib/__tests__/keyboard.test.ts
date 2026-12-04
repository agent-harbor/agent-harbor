/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the on-screen keyboard watch (specs/WebUI-PRD.md
 * WUI-PHONE-AREQ1, top-bar.md TOP-72).
 *
 * Mock justification: the window is a hand-written double of `visualViewport`,
 * the focused element and the document element, because no desktop or jsdom
 * browser raises an on-screen keyboard.
 */

import { describe, expect, it } from 'vitest';

import { keyboardInset, keyboardOpen, watchOnScreenKeyboard, type KeyboardHost } from '../keyboard';

describe('keyboardOpen', () => {
  it('is open when a text field has focus and the viewport lost a quarter or more', () => {
    expect(keyboardOpen({ textFocused: true, viewportHeight: 400, tallest: 800 })).toBe(true);
    expect(keyboardOpen({ textFocused: true, viewportHeight: 700, tallest: 800 })).toBe(false);
    expect(keyboardOpen({ textFocused: false, viewportHeight: 400, tallest: 800 })).toBe(false);
  });
});

describe('keyboardInset', () => {
  it('is the layout viewport hidden below the visual one, never negative', () => {
    // Safari: the layout stays 800 tall, the visual viewport shrinks to 450.
    expect(keyboardInset({ layoutHeight: 800, viewportHeight: 450, viewportTop: 0 })).toBe(350);
    // Scrolled: the visual viewport sits 100 px down the layout one.
    expect(keyboardInset({ layoutHeight: 800, viewportHeight: 450, viewportTop: 100 })).toBe(250);
    // Chrome with resizes-content: the layout shrank with it.
    expect(keyboardInset({ layoutHeight: 450, viewportHeight: 450, viewportTop: 0 })).toBe(0);
    expect(keyboardInset({ layoutHeight: 440, viewportHeight: 450, viewportTop: 0 })).toBe(0);
  });
});

/**
 * A window double. `layout` is the layout viewport's height, which stays put
 * on Safari when the keyboard rises (the default here) and shrinks with the
 * visual viewport on Chrome with `interactive-widget=resizes-content`.
 */
function host(width = 412, height = 800, options: { layoutFollows?: boolean } = {}) {
  const listeners: (() => void)[] = [];
  const attrs = new Map<string, string>();
  const props = new Map<string, string>();
  const layout = height;
  let focused: { tagName: string; isContentEditable?: boolean; type?: string } | null = null;
  const value: KeyboardHost = {
    visualViewport: {
      get height() {
        return height;
      },
      get width() {
        return width;
      },
      offsetTop: 0,
      addEventListener: (_type, fn) => void listeners.push(fn),
    },
    layoutHeight: () => (options.layoutFollows ? height : layout),
    activeElement: () => focused,
    root: {
      setAttribute: (name, v) => void attrs.set(name, v),
      removeAttribute: name => void attrs.delete(name),
      style: {
        setProperty: (name, v) => void props.set(name, v),
        removeProperty: name => (props.delete(name), ''),
      },
    },
    onFocusChange: fn => void listeners.push(fn),
  };
  return {
    value,
    attrs,
    props,
    focus: (el: typeof focused) => {
      focused = el;
      listeners.forEach(l => l());
    },
    resize: (h: number, w = width) => {
      height = h;
      width = w;
      listeners.forEach(l => l());
    },
  };
}

describe('watchOnScreenKeyboard', () => {
  it('marks the page while the keyboard is up over a focused text field', () => {
    const h = host();
    watchOnScreenKeyboard(h.value);
    h.focus({ tagName: 'TEXTAREA' });
    h.resize(450);
    expect(h.attrs.has('data-keyboard-open')).toBe(true);
    h.resize(800);
    expect(h.attrs.has('data-keyboard-open')).toBe(false);
  });

  it('ignores a button with focus, and a smaller viewport from turning the phone', () => {
    const h = host();
    watchOnScreenKeyboard(h.value);
    h.focus({ tagName: 'BUTTON' });
    h.resize(450);
    expect(h.attrs.has('data-keyboard-open')).toBe(false);
    // Turned sideways: a new width starts a new tallest height.
    h.focus({ tagName: 'INPUT', type: 'text' });
    h.resize(380, 900);
    expect(h.attrs.has('data-keyboard-open')).toBe(false);
  });

  it("sets the keyboard's height while it is up on Safari, and clears it after", () => {
    const h = host();
    watchOnScreenKeyboard(h.value);
    h.focus({ tagName: 'TEXTAREA' });
    h.resize(450);
    expect(h.props.get('--keyboard-inset')).toBe('350px');
    h.resize(800);
    expect(h.props.has('--keyboard-inset')).toBe(false);
  });

  it('sets no lift where the layout shrinks with the keyboard (Chrome)', () => {
    const h = host(412, 800, { layoutFollows: true });
    watchOnScreenKeyboard(h.value);
    h.focus({ tagName: 'INPUT', type: 'search' });
    h.resize(450);
    expect(h.attrs.has('data-keyboard-open')).toBe(true);
    expect(h.props.get('--keyboard-inset')).toBe('0px');
  });

  it('does nothing where the browser has no visualViewport', () => {
    const h = host();
    expect(() => watchOnScreenKeyboard({ ...h.value, visualViewport: undefined })).not.toThrow();
  });
});
