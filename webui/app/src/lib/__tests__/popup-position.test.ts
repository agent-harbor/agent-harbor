/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The anchored popup stays inside its trigger's `[data-popup-boundary]`
 * container (the instruction card) when it fits there (POP-11), so a popup of
 * the card's bottom row never overhangs the right sidebar.
 */

import { afterEach, describe, expect, it } from 'vitest';

import { anchoredPopupPosition } from '@agent-harbor/webui-shared/lib/popup-position';

function rect(left: number, top: number, width: number, height: number): DOMRect {
  return {
    left,
    top,
    width,
    height,
    right: left + width,
    bottom: top + height,
    x: left,
    y: top,
    toJSON: () => ({}),
  } as DOMRect;
}

afterEach(() => {
  document.body.innerHTML = '';
});

function chipIn(boundary: DOMRect | null, chip: DOMRect): HTMLElement {
  const container = document.createElement('div');
  if (boundary) {
    container.setAttribute('data-popup-boundary', '');
    container.getBoundingClientRect = () => boundary;
  }
  const anchor = document.createElement('button');
  anchor.getBoundingClientRect = () => chip;
  container.append(anchor);
  document.body.append(container);
  return anchor;
}

describe('anchoredPopupPosition', () => {
  it('keeps the popup inside its boundary container', () => {
    // The card spans 300..945; a 350 px popup from a chip at 704 would end at 1054.
    const anchor = chipIn(rect(300, 600, 645, 120), rect(704, 680, 60, 24));
    const at = anchoredPopupPosition(anchor, 350);
    expect(at.left).toBe(945 - 350);
  });

  it('falls back to the viewport when the popup is wider than the boundary', () => {
    const anchor = chipIn(rect(300, 600, 200, 120), rect(320, 680, 60, 24));
    expect(anchoredPopupPosition(anchor, 350).left).toBe(320);
  });

  it('only clamps to the viewport without a boundary', () => {
    // jsdom's viewport is 1024 px wide: 500 + 350 fits in it.
    const anchor = chipIn(null, rect(500, 680, 60, 24));
    expect(anchoredPopupPosition(anchor, 350).left).toBe(500);
  });
});
