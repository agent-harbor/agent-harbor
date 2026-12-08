/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A fake layout for the composers' jsdom tests (ds-composer-grow): jsdom lays
 * nothing out, so a textarea here is `BOX_WIDTH_PX` wide, a character is
 * `CHAR_PX` wide and a line is the box's computed line height (16 px when it
 * has none). Its text wraps by characters, every typed newline starts a line,
 * and a box sits docked with its bottom at `DOCK_BOTTOM_PX`.
 *
 * The geometry in a real browser (the bottom edge stays, the feed above gives
 * way) is the Storybook play tests' (`stories/composers/ComposerGrow.stories`).
 */

export const BOX_WIDTH_PX = 400;
export const CHAR_PX = 8;
export const DOCK_BOTTOM_PX = 700;
/** Characters one line holds: a line three times the box's width is three of these. */
export const CHARS_PER_LINE = BOX_WIDTH_PX / CHAR_PX;

const px = (value: string) => Number.parseFloat(value) || 0;

/** A line's height, as `fitComposer` reads it. */
export function lineHeightOf(el: Element): number {
  const style = getComputedStyle(el);
  return px(style.lineHeight) || px(style.fontSize) * 1.2 || 16;
}

function wrappedLines(el: HTMLTextAreaElement, width: number): number {
  const style = getComputedStyle(el);
  const inner = width - px(style.paddingLeft) - px(style.paddingRight);
  const perLine = Math.max(1, Math.floor(inner / CHAR_PX));
  return el.value
    .split('\n')
    .reduce((sum, line) => sum + Math.max(1, Math.ceil(line.length / perLine)), 0);
}

/** A line of words `lines` box widths long, with no newline. */
export function longLine(lines = 3): string {
  const words: string[] = [];
  let length = 0;
  for (let i = 0; length < lines * CHARS_PER_LINE - 8; i++) {
    const word = `word${i}`;
    words.push(word);
    length += word.length + 1;
  }
  return words.join(' ');
}

/** Installs the fake layout; returns its removal. */
export function installComposerLayout(options: { viewportHeight?: number } = {}): () => void {
  const proto = HTMLTextAreaElement.prototype;
  const innerHeight = window.innerHeight;
  if (options.viewportHeight !== undefined)
    Object.defineProperty(window, 'innerHeight', {
      configurable: true,
      value: options.viewportHeight,
    });

  Object.defineProperty(proto, 'getBoundingClientRect', {
    configurable: true,
    value(this: HTMLTextAreaElement) {
      const width =
        this.dataset['composerProbe'] !== undefined ? px(this.style.width) : BOX_WIDTH_PX;
      const height = px(this.style.height) || lineHeightOf(this);
      const bottom = DOCK_BOTTOM_PX;
      const top = bottom - height;
      return {
        x: 0,
        y: top,
        left: 0,
        top,
        right: width,
        bottom,
        width,
        height,
        toJSON: () => ({}),
      };
    },
  });
  Object.defineProperty(proto, 'scrollHeight', {
    configurable: true,
    get(this: HTMLTextAreaElement) {
      const style = getComputedStyle(this);
      const width =
        this.dataset['composerProbe'] !== undefined ? px(this.style.width) : BOX_WIDTH_PX;
      return (
        wrappedLines(this, width) * lineHeightOf(this) +
        px(style.paddingTop) +
        px(style.paddingBottom)
      );
    },
  });

  return () => {
    delete (proto as unknown as Record<string, unknown>)['getBoundingClientRect'];
    delete (proto as unknown as Record<string, unknown>)['scrollHeight'];
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: innerHeight });
  };
}

/** The box's height in whole lines, as the composer sized it. */
export function heightInLines(el: HTMLTextAreaElement): number {
  const style = getComputedStyle(el);
  const chrome =
    px(style.paddingTop) +
    px(style.paddingBottom) +
    px(style.borderTopWidth) +
    px(style.borderBottomWidth);
  return (px(el.style.height) - chrome) / lineHeightOf(el);
}
