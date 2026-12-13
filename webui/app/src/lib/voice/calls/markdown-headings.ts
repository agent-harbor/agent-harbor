/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Markdown the call engine writes (a verdict, a call's brief) starts at `#`,
 * but a page shows it under its own headings, so its headings move down
 * (WebUI-PRD.md WCALL-AREQ7; ux-home's review of Calls/Record, 2026-12-11).
 *
 * Only ATX headings move (CommonMark § 4.2,
 * https://spec.commonmark.org/0.31.2/#atx-headings): the engine writes no
 * setext headings. A fenced code block (§ 4.5) is left as written.
 */

const ATX = /^( {0,3})(#{1,6})(?=[ \t]|$)/;
const FENCE = /^ {0,3}(`{3,}|~{3,})/;

/** `source` with each heading `by` levels lower, never past h6. */
export function demoteHeadings(source: string, by: number): string {
  let fence: string | undefined;
  return source
    .split('\n')
    .map(line => {
      const opened = FENCE.exec(line);
      if (opened) {
        const marks = opened[1]!;
        if (fence === undefined) fence = marks;
        // A fence closes with at least as many of the same marks.
        else if (marks[0] === fence[0] && marks.length >= fence.length) fence = undefined;
        return line;
      }
      if (fence !== undefined) return line;
      return line.replace(
        ATX,
        (_, indent: string, marks: string) =>
          `${indent}${'#'.repeat(Math.min(6, marks.length + by))}`,
      );
    })
    .join('\n');
}
