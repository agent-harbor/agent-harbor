/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The anchored popup stays inside its trigger's `[data-popup-boundary]`
 * container (the instruction card) when it fits there (POP-11), so a popup of
 * the card's bottom row never overhangs the right sidebar. A cascading
 * submenu sits beside its menu, or nowhere (in place) when it fits on
 * neither side (top-bar.md TOP-64).
 */

import { afterEach, describe, expect, it } from 'vitest';

import {
  anchoredPopupPosition,
  POPUP_BOUNDARY_INSET_PX,
  submenuPosition,
} from '@agent-harbor/webui-shared/lib/popup-position';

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
    // The card spans 300..945; a 350 px popup from a chip at 704 would end at
    // 1054: it ends at the card's content edge, inside its 12 px gutter.
    const anchor = chipIn(rect(300, 600, 645, 120), rect(704, 680, 60, 24));
    const at = anchoredPopupPosition(anchor, 350);
    expect(at.left).toBe(945 - POPUP_BOUNDARY_INSET_PX - 350);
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

describe('submenuPosition', () => {
  function menuWithItem(menu: DOMRect, item: DOMRect) {
    const menuEl = document.createElement('div');
    menuEl.getBoundingClientRect = () => menu;
    const itemEl = document.createElement('button');
    itemEl.getBoundingClientRect = () => item;
    menuEl.append(itemEl);
    document.body.append(menuEl);
    return { menuEl, itemEl };
  }

  it('opens on the right of the menu, level with the item', () => {
    const { menuEl, itemEl } = menuWithItem(rect(8, 40, 256, 400), rect(12, 300, 248, 28));
    expect(submenuPosition(itemEl, menuEl, 390, { inset: 4 })).toMatchObject({
      side: 'right',
      left: 264 + 4,
      top: 296,
    });
  });

  it('opens on the left when the right has no room, and moves up to stay in view', () => {
    // jsdom's viewport is 1024 x 768.
    const { menuEl, itemEl } = menuWithItem(rect(700, 40, 256, 700), rect(704, 600, 248, 28));
    const at = submenuPosition(itemEl, menuEl, 390, { height: 500 })!;
    expect(at.side).toBe('left');
    expect(at.left).toBe(700 - 4 - 390);
    expect(at.top).toBe(768 - 8 - 500);
  });

  it('is undefined when it fits on neither side (a narrow screen)', () => {
    const { menuEl, itemEl } = menuWithItem(rect(8, 40, 256, 400), rect(12, 300, 248, 28));
    const width = window.innerWidth;
    window.innerWidth = 390;
    try {
      expect(submenuPosition(itemEl, menuEl, 390)).toBeUndefined();
    } finally {
      window.innerWidth = width;
    }
  });
});
