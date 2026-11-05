/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ9 (specs/WebUI-Task-Details-Page.md): no header control paints over
 * the breadcrumb text or over another control, at any width from 360 px up.
 * The operator reported the overlap in the Storybook `Pages` task-details
 * story ("the top bar's status chips overlap the breadcrumb text").
 *
 * What is measured: every visible leaf of the header (an element with no
 * element children that carries text, or a button, input, svg or image), by its
 * bounding box. Two leaves overlap when their boxes intersect by more than one
 * pixel in both axes. Leaves cannot contain each other, so an intersection is
 * always one thing painted over another. Nothing is mocked: the page and the
 * story render in the real browser; the story is served by Storybook
 * (`STORYBOOK_URL`, default http://localhost:6006).
 */

import { expect, test, type Page } from '@playwright/test';

const STORYBOOK_URL = process.env['STORYBOOK_URL'] ?? 'http://localhost:6006';
const WIDTHS = [360, 768, 1280, 1920] as const;

interface Box {
  label: string;
  x: number;
  y: number;
  w: number;
  h: number;
}

/** The boxes of the visible leaves of `headerSelector`. */
async function headerLeaves(page: Page, headerSelector: string): Promise<Box[]> {
  return page.evaluate(selector => {
    const header = document.querySelector(selector);
    if (!header) throw new Error(`header not found: ${selector}`);
    const boxes: Box[] = [];
    const interesting = (el: Element) =>
      el.children.length === 0
        ? (el.textContent ?? '').trim().length > 0 || el.matches('input, svg, img')
        : el.matches('button, input');
    for (const el of Array.from(header.querySelectorAll('*'))) {
      if (!interesting(el)) continue;
      // A button's own leaves (its icon and label) are measured through the button.
      if (el.parentElement?.closest('button') && !el.matches('button')) continue;
      const style = getComputedStyle(el);
      if (style.visibility === 'hidden' || style.display === 'none') continue;
      const r = el.getBoundingClientRect();
      if (r.width < 1 || r.height < 1) continue;
      boxes.push({
        label: `${el.tagName.toLowerCase()}:${(el.textContent ?? '').trim().slice(0, 24)}`,
        x: r.x,
        y: r.y,
        w: r.width,
        h: r.height,
      });
    }
    return boxes;
  }, headerSelector) as Promise<Box[]>;
}

/** Pairs of boxes that intersect by more than one pixel in both axes. */
export function overlappingPairs(boxes: Box[]): string[] {
  const pairs: string[] = [];
  for (let i = 0; i < boxes.length; i++) {
    for (let j = i + 1; j < boxes.length; j++) {
      const a = boxes[i]!;
      const b = boxes[j]!;
      const dx = Math.min(a.x + a.w, b.x + b.w) - Math.max(a.x, b.x);
      const dy = Math.min(a.y + a.h, b.y + b.h) - Math.max(a.y, b.y);
      if (dx > 1 && dy > 1) pairs.push(`${a.label} x ${b.label}`);
    }
  }
  return pairs;
}

test.describe('TDP-AREQ9 header controls never overlap', () => {
  for (const width of WIDTHS) {
    test(`tdp_areq9_header_children_do_not_overlap_in_the_story_at_${width}px`, async ({
      page,
    }) => {
      await page.setViewportSize({ width, height: 900 });
      await page.goto(`${STORYBOOK_URL}/iframe.html?id=pages-taskdetails--default&viewMode=story`);
      await page.locator('header').first().waitFor();
      // Let fonts and the breadcrumb settle before measuring.
      await page.waitForTimeout(500);
      const boxes = await headerLeaves(page, 'header');
      expect(boxes.length, 'the header must have measurable leaves').toBeGreaterThan(3);
      expect(overlappingPairs(boxes)).toEqual([]);
    });
  }
});
