/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The strip's no-truncation rule (specs/Fleet-Balance/Fleet-Summary.md § The
 * top row → Widths), as a check a browser test runs on rendered rows: no
 * text in the strip overflows its box, no cell runs past the strip, and the
 * strip and + New fit their row. Layout is needed, so it runs in a real
 * browser (the `StripFits` story's play function), not in jsdom.
 */

/** What overflows in `root`'s top rows, one line each; empty when everything fits. */
export function stripOverflows(root: ParentNode): string[] {
  const problems: string[] = [];
  const rows = root.querySelectorAll<HTMLElement>('[data-fit-row]');
  rows.forEach(row => {
    const name = row.dataset['fitRow'] ?? '?';
    const strip = row.querySelector<HTMLElement>('[data-testid="fleet-pulse-strip"]');
    if (!strip) return;
    if (row.scrollWidth > row.clientWidth + 0.5) {
      problems.push(`${name}: the row overflows (${row.scrollWidth} > ${row.clientWidth})`);
    }
    if (strip.scrollWidth > strip.clientWidth + 0.5) {
      problems.push(`${name}: the strip overflows (${strip.scrollWidth} > ${strip.clientWidth})`);
    }
    const right = strip.getBoundingClientRect().right + 0.5;
    strip.querySelectorAll<HTMLElement>('[data-cell]').forEach(cell => {
      if (getComputedStyle(cell).display === 'none') return;
      if (cell.getBoundingClientRect().right > right) {
        problems.push(`${name}: the ${cell.dataset['cell']} cell runs past the strip`);
      }
    });
    strip.querySelectorAll<HTMLElement>('span').forEach(el => {
      const style = getComputedStyle(el);
      if (style.display === 'none' || style.display === 'inline' || el.offsetParent === null)
        return;
      if (el.scrollWidth > el.clientWidth + 0.5) {
        problems.push(
          `${name}: "${(el.textContent ?? '').trim()}" overflows (${el.scrollWidth} > ${el.clientWidth})`,
        );
      }
    });
  });
  return problems;
}
