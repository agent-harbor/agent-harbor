/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The strip's no-truncation rule (specs/Fleet-Balance/Fleet-Summary.md § The
 * top row → Widths), as a check a browser test runs on rendered rows: no
 * text in the strip overflows its box, no tile runs past the strip, the
 * shown tiles are equal within 1 px and evenly spaced up to + New, and the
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
    const widths: Array<[string, number]> = [];
    strip.querySelectorAll<HTMLElement>('[data-cell]').forEach(cell => {
      if (getComputedStyle(cell).display === 'none') return;
      const box = cell.getBoundingClientRect();
      widths.push([cell.dataset['cell'] ?? '?', box.width]);
      if (box.right > right) {
        problems.push(`${name}: the ${cell.dataset['cell']} cell runs past the strip`);
      }
    });
    // The tiles and + New are evenly spaced: the gaps between the shown
    // tiles and the last tile's gap to + New are within 1 px of each other.
    const boxes = [...strip.querySelectorAll<HTMLElement>('[data-cell]')]
      .filter(cell => getComputedStyle(cell).display !== 'none')
      .map(cell => cell.getBoundingClientRect());
    const newButton = row.querySelector<HTMLElement>('[data-testid="sidebar-new-conversation"]');
    if (newButton) boxes.push(newButton.getBoundingClientRect());
    const gaps = boxes.slice(1).map((box, i) => box.left - boxes[i]!.right);
    if (gaps.length > 1 && Math.max(...gaps) - Math.min(...gaps) > 1) {
      problems.push(`${name}: the gaps are not even (${gaps.map(g => g.toFixed(1)).join(', ')})`);
    }
    // The shown tiles are equal thirds (or halves): within 1 px of each other.
    if (widths.length > 1) {
      const min = Math.min(...widths.map(([, w]) => w));
      const max = Math.max(...widths.map(([, w]) => w));
      if (max - min > 1) {
        problems.push(
          `${name}: the cells are not equal (${widths.map(([c, w]) => `${c} ${w.toFixed(1)}`).join(', ')})`,
        );
      }
    }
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
