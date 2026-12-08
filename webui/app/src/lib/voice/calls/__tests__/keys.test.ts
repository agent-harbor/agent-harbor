/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call surfaces' keys (specs/WebUI-PRD.md WCALL-AREQ10): which keys are
 * Back, and the guard that keeps a key press that began before a ring took
 * the focus, or within 500 ms of it, from activating Answer.
 *
 * No mocks: the guard takes its clock as a function, so the tests set the
 * time instead of waiting for it.
 */

import { describe, expect, it } from 'vitest';

import { createKeyPressGuard, isBackKey } from '../keys';

describe('isBackKey (WCALL-AREQ10)', () => {
  it('is Escape, and a remote Back key as TV browsers report it', () => {
    expect(isBackKey({ key: 'Escape' })).toBe(true);
    // webOS reports a remote's Back as keyCode 461 (LG, Magic Remote).
    expect(isBackKey({ key: 'Unidentified', keyCode: 461 })).toBe(true);
    expect(isBackKey({ key: 'GoBack' })).toBe(true);
    expect(isBackKey({ key: 'BrowserBack' })).toBe(true);
    expect(isBackKey({ key: 'Backspace' })).toBe(false);
    expect(isBackKey({ key: 'Enter', keyCode: 13 })).toBe(false);
  });
});

describe('createKeyPressGuard (WCALL-AREQ10, "Where focus starts")', () => {
  function guard() {
    let t = 0;
    const g = createKeyPressGuard(() => t);
    return { g, at: (ms: number) => (t = ms) };
  }

  it('blocks nothing before the focus has moved, and nothing with no key down', () => {
    const { g, at } = guard();
    g.keyDown('Enter', false);
    expect(g.blocksActivation()).toBe(false);
    g.keyUp('Enter');
    at(1000);
    g.focusMoved();
    at(1100);
    expect(g.blocksActivation()).toBe(false);
  });

  it('blocks a press that began before the focus moved', () => {
    const { g, at } = guard();
    at(900);
    g.keyDown('Enter', false);
    at(1000);
    g.focusMoved();
    at(3000);
    g.keyDown('Enter', true);
    expect(g.blocksActivation()).toBe(true);
  });

  it('blocks a held key the page never saw go down (its first keydown is a repeat)', () => {
    const { g, at } = guard();
    at(1000);
    g.focusMoved();
    at(4000);
    g.keyDown('Space', true);
    expect(g.blocksActivation()).toBe(true);
  });

  it('blocks a press within 500 ms of the move, and not one after', () => {
    const { g, at } = guard();
    at(1000);
    g.focusMoved();
    at(1499);
    g.keyDown('Enter', false);
    expect(g.blocksActivation()).toBe(true);
    g.keyUp('Enter');
    at(1700);
    g.keyDown('NumpadEnter', false);
    expect(g.blocksActivation()).toBe(false);
  });

  it('a Space released just now still counts, since Space activates on its release', () => {
    const { g, at } = guard();
    at(1000);
    g.focusMoved();
    at(1200);
    g.keyDown('Space', false);
    at(1300);
    expect(g.keyUp('Space')).toBe(true);
    expect(g.blocksActivation()).toBe(true);
    at(1500);
    expect(g.blocksActivation()).toBe(false);
  });

  it('only the activation keys count', () => {
    const { g, at } = guard();
    at(1000);
    g.focusMoved();
    at(1100);
    g.keyDown('KeyA', false);
    expect(g.blocksActivation()).toBe(false);
  });
});
