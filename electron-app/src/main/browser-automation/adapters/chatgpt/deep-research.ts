/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The finished ChatGPT Deep research report, from the text of the page's
 * frames.
 *
 * Observed 2026-12-03: Deep research is an app ("$deep-research" mention).
 * Its UI is a cross-origin iframe titled "Deep research"
 * (`*.web-sandbox.oaiusercontent.com`) that, when the run is done, shows
 * "Research completed in <1m · 9 citations · 72 searches" above a report
 * card (title, then the Markdown-rendered report). While the run is in
 * progress it shows progress instead, with animated digit tickers.
 */

// `innerText` can break the line at the separators ("Research completed in
// <1m\n·\n9 citations …"), so the match spans line breaks.
const COMPLETED = /Research completed in[\s\S]{0,200}?searches/;

/**
 * Given the visible text of each subframe, return the report once a frame
 * says the research completed, else ''. The report is the text after the
 * completion line in that frame, or, when the report is in a nested frame,
 * the longest other frame text.
 */
export function cleanDeepResearchReport(frameTexts: string[]): string {
  return dropRepeatedTitle(findReport(frameTexts));
}

/**
 * The report card shows its title and then the report, whose first heading is
 * the same title (observed 2026-12-03): keep it once.
 */
function dropRepeatedTitle(report: string): string {
  const lines = report.split('\n');
  if (lines.length > 1 && lines[0].trim() && lines[0].trim() === lines[1].trim()) {
    return lines.slice(1).join('\n');
  }
  return report;
}

function findReport(frameTexts: string[]): string {
  const tidy = (text: string) =>
    text
      .replace(/(\d\s*\n\s*){5,}/g, '')
      .replace(/\n{3,}/g, '\n\n')
      .trim();
  // The header's counters are animated digit tickers ("<1m · 0\n1\n2 … 9
  // citations"), which sit inside the completion line: drop them first.
  const texts = frameTexts.map(tidy);
  const done = texts.find(t => COMPLETED.test(t));
  if (!done) return '';
  const after = tidy(done.slice(done.search(COMPLETED)).replace(COMPLETED, ''));
  if (after.length >= 200) return after;
  const others = texts
    .filter(t => t !== done && !COMPLETED.test(t))
    .sort((a, b) => b.length - a.length);
  return others[0] && others[0].length > after.length ? others[0] : after;
}
