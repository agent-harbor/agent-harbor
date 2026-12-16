/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The top bar keeps clear of the desktop app's window controls (TOP-57): its
 * edge strip by margins, its main row by paddings, both from the
 * `--window-controls-inset-start/end` variables, which are the window's
 * physical left and right edges (app.css, lib/window-controls.ts). Each
 * physical inset is written as its two logical halves (`window-inset:ltr:ms-…`
 * and `window-inset:rtl:me-…` for the left edge; specs/Localization.md
 * § Right-to-left layouts).
 *
 * Tailwind ignores a class with an unknown variant without a word, so a typo
 * in a prefix (a stray `None` once made eight of these classes inert) leaves
 * the build, the lint and the direction check green; this test reads the
 * rendered class lists instead.
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { PageTopBar } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';

afterEach(cleanup);

const START = 'var(--window-controls-inset-start)';
const END = 'var(--window-controls-inset-end)';

/** The class tokens of a rendered element. */
const classes = (testId: string): string[] =>
  (screen.getByTestId(testId).getAttribute('class') ?? '').split(/\s+/).filter(Boolean);

/** The variant chains a window-inset utility may carry. */
const KNOWN_PREFIX = /^(sm:)?window-inset:(ltr|rtl):/;

describe('the top bar clears the window controls in both writing directions', () => {
  it('the edge strip keeps clear by margins on the left and right edges', () => {
    render(() => <PageTopBar />);
    const edge = classes('page-top-bar-edge');
    expect(edge).toEqual(
      expect.arrayContaining([
        `window-inset:ltr:ms-[${START}]`,
        `window-inset:rtl:me-[${START}]`,
        `window-inset:ltr:me-[${END}]`,
        `window-inset:rtl:ms-[${END}]`,
      ]),
    );
  });

  it('the main row keeps clear by paddings, below and above the sm breakpoint', () => {
    render(() => <PageTopBar />);
    const main = classes('page-top-bar-main');
    const padding = (size: string) => [
      `ltr:ps-[max(${START},${size})]`,
      `rtl:pe-[max(${START},${size})]`,
      `ltr:pe-[max(${END},${size})]`,
      `rtl:ps-[max(${END},${size})]`,
    ];
    expect(main).toEqual(
      expect.arrayContaining([
        ...padding('0.5rem').map(c => `window-inset:${c}`),
        ...padding('0.75rem').map(c => `sm:window-inset:${c}`),
      ]),
    );
  });

  it('every window-inset utility carries only known variants', () => {
    render(() => <PageTopBar />);
    const insets = [...classes('page-top-bar-edge'), ...classes('page-top-bar-main')].filter(c =>
      c.includes('window-inset:'),
    );
    expect(insets).toHaveLength(12);
    expect(insets.filter(c => !KNOWN_PREFIX.test(c))).toEqual([]);
  });
});
