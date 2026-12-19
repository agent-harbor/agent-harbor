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

import { arrowsMoveFocusFrom, createKeyPressGuard, isBackKey, nearestInDirection } from '../keys';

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

describe('nearestInDirection (WCALL-AREQ10, "Focus")', () => {
  type Box = { left: number; top: number; width: number; height: number };
  const box = (left: number, top: number, width = 80, height = 30): Box => ({
    left,
    top,
    width,
    height,
  });
  // Confirm, Edit and Discard in a row; Hang up above Confirm; a far control below.
  const confirm = box(0, 100);
  const edit = box(100, 100);
  const discard = box(200, 100);
  const hangUp = box(0, 0);
  const below = box(300, 300);
  const all = [confirm, edit, discard, hangUp, below];

  it('moves to the nearest control in the direction of the arrow', () => {
    expect(nearestInDirection(confirm, all, 'right')).toBe(edit);
    expect(nearestInDirection(edit, all, 'left')).toBe(confirm);
    expect(nearestInDirection(confirm, all, 'up')).toBe(hangUp);
    expect(nearestInDirection(discard, all, 'down')).toBe(below);
  });

  it('stays when nothing lies that way', () => {
    expect(nearestInDirection(confirm, all, 'left')).toBeUndefined();
    expect(nearestInDirection(hangUp, all, 'up')).toBeUndefined();
  });

  it('prefers what is in line over what is nearer but off to the side', () => {
    const inLine = box(400, 100);
    const offSide = box(150, 230);
    expect(nearestInDirection(discard, [discard, inLine, offSide], 'right')).toBe(inLine);
  });
});

describe('arrowsMoveFocusFrom (WCALL-AREQ10: the arrows keep their role)', () => {
  it('a plain control lets the arrows move the focus', () => {
    expect(arrowsMoveFocusFrom(document.createElement('button'))).toBe(true);
    expect(arrowsMoveFocusFrom(document.createElement('a'))).toBe(true);
  });

  it('a text field, a select, a slider and a composite widget keep the arrows', () => {
    expect(arrowsMoveFocusFrom(document.createElement('textarea'))).toBe(false);
    expect(arrowsMoveFocusFrom(document.createElement('input'))).toBe(false);
    expect(arrowsMoveFocusFrom(document.createElement('select'))).toBe(false);
    const range = Object.assign(document.createElement('input'), { type: 'range' });
    expect(arrowsMoveFocusFrom(range)).toBe(false);
    for (const role of ['radio', 'listbox', 'option', 'grid', 'menuitem', 'slider', 'tab']) {
      const element = document.createElement('div');
      element.setAttribute('role', role);
      expect(arrowsMoveFocusFrom(element)).toBe(false);
    }
  });
});
