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

import { keyboardOpen, watchOnScreenKeyboard, type KeyboardHost } from '../keyboard';

describe('keyboardOpen', () => {
  it('is open when a text field has focus and the viewport lost a quarter or more', () => {
    expect(keyboardOpen({ textFocused: true, viewportHeight: 400, tallest: 800 })).toBe(true);
    expect(keyboardOpen({ textFocused: true, viewportHeight: 700, tallest: 800 })).toBe(false);
    expect(keyboardOpen({ textFocused: false, viewportHeight: 400, tallest: 800 })).toBe(false);
  });
});

function host(width = 412, height = 800) {
  const listeners: (() => void)[] = [];
  const attrs = new Map<string, string>();
  let focused: { tagName: string; isContentEditable?: boolean; type?: string } | null = null;
  const value: KeyboardHost = {
    visualViewport: {
      get height() {
        return height;
      },
      get width() {
        return width;
      },
      addEventListener: (_type, fn) => void listeners.push(fn),
    },
    activeElement: () => focused,
    root: {
      setAttribute: (name, v) => void attrs.set(name, v),
      removeAttribute: name => void attrs.delete(name),
    },
    onFocusChange: fn => void listeners.push(fn),
  };
  return {
    value,
    attrs,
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

  it('does nothing where the browser has no visualViewport', () => {
    const h = host();
    expect(() => watchOnScreenKeyboard({ ...h.value, visualViewport: undefined })).not.toThrow();
  });
});
