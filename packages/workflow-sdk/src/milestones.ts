/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Milestone-selector parsing for the implementation loops. The surface is the
 * one `ah implement` documents: `M1`, a range like `M3-M5`, a comma-separated
 * mix of both, or nothing at all for "every pending milestone".
 */

/** A milestone status is complete when it is `completed` or `done`. */
export function isMilestoneComplete(status: string | undefined): boolean {
  const normalized = String(status ?? '').toLowerCase();
  return normalized === 'completed' || normalized === 'done';
}

/**
 * Expand a milestone selector into the concrete ids it names.
 *
 * Ranges expand inclusively and tolerate a reversed pair (`M5-M3` is the same
 * as `M3-M5`). Ids are matched case-insensitively. Returns `undefined` for an
 * empty selector, which callers read as "every pending milestone".
 */
export function expandMilestoneSelector(selector: string | undefined): Set<string> | undefined {
  if (!selector || selector.trim().length === 0) return undefined;

  const wanted = new Set<string>();
  for (const part of selector
    .split(',')
    .map(entry => entry.trim())
    .filter(entry => entry.length > 0)) {
    const range = /^([A-Za-z]*)(\d+)\s*-\s*([A-Za-z]*)(\d+)$/.exec(part);
    if (range) {
      const prefix = range[1] || range[3];
      const from = Number(range[2]);
      const to = Number(range[4]);
      for (let n = Math.min(from, to); n <= Math.max(from, to); n++) {
        wanted.add(`${prefix}${n}`.toLowerCase());
      }
    } else {
      wanted.add(part.toLowerCase());
    }
  }
  return wanted;
}

/**
 * Select milestones for a run.
 *
 * With no selector, every incomplete milestone is selected, in plan order.
 * With a selector, exactly the named milestones are selected — including ones
 * already marked complete, because naming a milestone explicitly is a request
 * to work on it. An id that does not exist in the plan is an error rather than
 * a silent no-op: a typo'd selector must not look like "nothing to do".
 */
export function selectMilestones<T extends { id: string; status?: string }>(
  milestones: T[],
  selector: string | undefined,
): T[] {
  const wanted = expandMilestoneSelector(selector);
  if (!wanted) {
    return milestones.filter(milestone => !isMilestoneComplete(milestone.status));
  }

  const known = new Set(milestones.map(milestone => milestone.id.toLowerCase()));
  const unknown = [...wanted].filter(id => !known.has(id));
  if (unknown.length > 0) {
    throw new Error(`No such milestone(s) in the plan: ${unknown.sort().join(', ')}`);
  }

  return milestones.filter(milestone => wanted.has(milestone.id.toLowerCase()));
}
