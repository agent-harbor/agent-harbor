/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The observations of ds-composer-grow in a real layout, shared by the
 * ComposerGrow stories' plays: the box wraps, never sideways; its bottom
 * edge stays while its top rises (or, inline, the reverse); a send returns
 * it to one line. Each edge movement is kept on `window.__COMPOSER_GROW__`.
 */

import { expect, userEvent, waitFor } from 'storybook/test';

export interface Box {
  top: number;
  bottom: number;
  height: number;
}
export const box = (el: Element): Box => {
  const r = el.getBoundingClientRect();
  return { top: r.top, bottom: r.bottom, height: r.height };
};
export const lineOf = (el: HTMLTextAreaElement) => {
  const s = getComputedStyle(el);
  return Number.parseFloat(s.lineHeight) || Number.parseFloat(s.fontSize) * 1.2;
};
export const atBottom = (el: HTMLElement) => el.scrollHeight - el.scrollTop - el.clientHeight <= 1;

/**
 * Each observation's edge movement, in px (negative is up), kept on the
 * preview window for a runner to read: `window.__COMPOSER_GROW__`.
 */
export function record(stage: string, el: Element, before: Box) {
  const now = box(el);
  const log = ((window as unknown as { __COMPOSER_GROW__?: unknown[] }).__COMPOSER_GROW__ ??= []);
  log.push({
    stage,
    bottomMoved: Math.round((now.bottom - before.bottom) * 10) / 10,
    topMoved: Math.round((now.top - before.top) * 10) / 10,
    height: Math.round(now.height * 10) / 10,
    heightBefore: Math.round(before.height * 10) / 10,
  });
}

/** A line of words `times` the box's width, measured in the box's own font. */
export function lineWider(el: HTMLTextAreaElement, times = 3): string {
  const ctx = document.createElement('canvas').getContext('2d')!;
  const s = getComputedStyle(el);
  ctx.font = `${s.fontStyle} ${s.fontWeight} ${s.fontSize} ${s.fontFamily}`;
  const words: string[] = [];
  for (let i = 0; ctx.measureText(words.join(' ')).width < times * el.clientWidth; i++)
    words.push(`word${i}`);
  return words.join(' ');
}

/** Types the long line into the box (as one paste: the caret ends at its end). */
export async function typeLongLine(el: HTMLTextAreaElement): Promise<string> {
  const text = lineWider(el);
  await userEvent.click(el);
  await userEvent.paste(text);
  return text;
}

/**
 * The box wrapped `text`: it is three lines or more, never wider than itself,
 * and holds no newline the user did not type. `bottomStays`: its bottom edge
 * did not move and its top rose; otherwise (the inline draft card) its top
 * stayed and it grew downwards.
 */
export async function expectWrapped(
  el: HTMLTextAreaElement,
  before: Box,
  text: string,
  bottomStays = true,
): Promise<Box> {
  const line = lineOf(el);
  try {
    await waitFor(() =>
      expect(box(el).height).toBeGreaterThanOrEqual(before.height + 2 * line - 1),
    );
  } finally {
    record('grown', el, before);
  }
  const after = box(el);
  await expect(el.value).toBe(text);
  await expect(el.scrollWidth).toBeLessThanOrEqual(el.clientWidth);
  // Whole lines: the growth is a multiple of the line height.
  const grown = (after.height - before.height) / line;
  await expect(Math.abs(grown - Math.round(grown))).toBeLessThan(0.05);
  if (bottomStays) {
    await expect(Math.abs(after.bottom - before.bottom)).toBeLessThanOrEqual(1);
    await expect(before.top - after.top).toBeGreaterThanOrEqual(2 * line - 1);
  } else {
    await expect(Math.abs(after.top - before.top)).toBeLessThanOrEqual(1);
  }
  return after;
}

/** The box is back to its one line, its bottom where it was. */
export async function expectBackToOneLine(
  el: HTMLTextAreaElement,
  before: Box,
  bottomStays = true,
) {
  try {
    await waitFor(() => expect(Math.abs(box(el).height - before.height)).toBeLessThanOrEqual(1));
  } finally {
    record('sent', el, before);
  }
  if (bottomStays) await expect(Math.abs(box(el).bottom - before.bottom)).toBeLessThanOrEqual(1);
}
