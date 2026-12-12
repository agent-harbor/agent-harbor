/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A verdict's or brief's headings demoted under the page's own heading
 * (WebUI-PRD.md WCALL-AREQ7, ux-home's review of Calls/Record, 2026-12-11):
 * ATX headings move down, never past h6, and a fenced code block is left as
 * written. No mocks: the unit is a pure function.
 */

import { describe, expect, it } from 'vitest';

import { demoteHeadings } from '../markdown-headings';

describe('demoteHeadings', () => {
  it('moves each heading below the level it sits under', () => {
    expect(demoteHeadings('# Verdict\n\nHold it.\n\n## Reasoning\nWhy.', 2)).toBe(
      '### Verdict\n\nHold it.\n\n#### Reasoning\nWhy.',
    );
  });

  it('never goes past h6, and keeps up to three spaces of indent', () => {
    expect(demoteHeadings('##### Deep\n   # Indented', 3)).toBe('###### Deep\n   #### Indented');
  });

  it('leaves fenced code, a hashtag and an empty source alone', () => {
    const fenced = '```sh\n# a comment\n```\n~~~\n# also\n~~~\n#hashtag';
    expect(demoteHeadings(fenced, 2)).toBe(fenced);
    expect(demoteHeadings('', 2)).toBe('');
  });

  it('keeps an empty heading a heading', () => {
    expect(demoteHeadings('#\ntext', 1)).toBe('##\ntext');
  });
});
