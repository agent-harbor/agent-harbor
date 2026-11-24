/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The anchored popup stays inside its trigger's `[data-popup-boundary]`
 * container (the instruction card) when it fits there (POP-11), so a popup of
 * the card's bottom row never overhangs the right sidebar. A cascading
 * submenu sits beside its menu, or nowhere (in place) when it fits on
 * neither side (top-bar.md TOP-64). A popup edge never runs 1–7 px beside a
 * parallel bordered edge: it lands on that line or 8 px from it (POP-54).
 */

import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  anchoredPopupPosition,
  POPUP_BOUNDARY_INSET_PX,
  POPUP_EDGE_CLEARANCE_PX,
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

describe('anchoredPopupPosition: edges settle against the page (POP-54)', () => {
  /** A bordered element at `box` (all four sides, 1 px) that the page probe finds. */
  function framed(box: DOMRect, sides = ['left', 'right', 'top', 'bottom']): HTMLElement {
    const element = document.createElement('div');
    for (const side of sides) {
      element.style.setProperty(`border-${side}-width`, '1px');
      element.style.setProperty(`border-${side}-style`, 'solid');
      element.style.setProperty(`border-${side}-color`, 'rgb(90, 110, 154)');
    }
    element.getBoundingClientRect = () => box;
    document.body.append(element);
    return element;
  }
  function withProbe(elements: HTMLElement[], run: () => void) {
    const probe = vi.fn((x: number, y: number) =>
      elements.filter(element => {
        const r = element.getBoundingClientRect();
        return x >= r.left && x < r.right && y >= r.top && y < r.bottom;
      }),
    );
    const doc = document as Document & { elementsFromPoint?: unknown };
    const before = doc.elementsFromPoint;
    doc.elementsFromPoint = probe;
    try {
      run();
    } finally {
      doc.elementsFromPoint = before;
    }
  }

  it('moves a side edge onto a card edge 3 px beyond it (the share menu over the approval grid)', () => {
    // The popup would span 200..520; a card's right edge is drawn at x = 523.
    const card = framed(rect(150, 200, 374, 300), ['left', 'right']);
    const anchor = chipIn(null, rect(200, 100, 24, 24));
    withProbe([card], () => {
      const at = anchoredPopupPosition(anchor, 320);
      expect(at.left + at.width - 1).toBe(523);
    });
  });

  it('moves the top edge onto the bar rule under the trigger', () => {
    // The trigger ends at y = 46; the bar's bottom rule is drawn at y = 53.
    const bar = framed(rect(0, 0, 1024, 54), ['bottom']);
    const anchor = chipIn(null, rect(300, 18, 28, 28));
    withProbe([bar], () => {
      expect(anchoredPopupPosition(anchor, 320, { side: 'below' }).top).toBe(53);
    });
  });

  it('with its height, lands the free edge on a row 3 px under it', () => {
    // Top at 50, 80 px tall: the bottom edge at y = 129; a row's top at 132.
    const row = framed(rect(200, 132, 400, 30));
    const anchor = chipIn(null, rect(300, 10, 28, 36));
    withProbe([row], () => {
      const at = anchoredPopupPosition(anchor, 320, { side: 'below', height: 80 });
      expect(at.top).toBe(50);
      expect(at.minHeight).toBe(132 - 50 + 1);
    });
  });

  it('keeps 8 px when it cannot reach the line (the viewport margin)', () => {
    // A line at x = 1020 sits in the 8 px viewport margin of a popup ending at 1016.
    const rule = framed(rect(1020, 0, 4, 768), ['left']);
    const anchor = chipIn(null, rect(980, 100, 36, 24));
    withProbe([rule], () => {
      const at = anchoredPopupPosition(anchor, 320, { align: 'end' });
      expect(1020 - (at.left + at.width - 1)).toBe(POPUP_EDGE_CLEARANCE_PX);
    });
  });

  it('ignores edges it covers whole and the trigger itself', () => {
    const inside = framed(rect(210, 140, 100, 40));
    const anchor = chipIn(null, rect(200, 100, 24, 24));
    anchor.style.setProperty('border-bottom-width', '1px');
    anchor.style.setProperty('border-bottom-style', 'solid');
    anchor.style.setProperty('border-bottom-color', 'rgb(90, 110, 154)');
    withProbe([inside, anchor], () => {
      expect(anchoredPopupPosition(anchor, 320, { side: 'below' })).toMatchObject({
        top: 128,
        left: 200,
        width: 320,
      });
    });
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
