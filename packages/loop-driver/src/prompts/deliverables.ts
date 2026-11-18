/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * How the agent prompts list a milestone's deliverable rows.
 *
 * A ticked row is addressed. It is implemented unless it carries an
 * `addressed:` line, which records a named human's decision that the row was
 * addressed another way (`finding`, `not-applicable`;
 * ah-lib/specs/Milestones-Files.md "Deliverable Rows"). Such a row is listed
 * as `[x] (<status>)` so an implementing agent neither redoes nor "fixes" it.
 */

import type { Milestone } from '../types.js';

/** The rule every prompt that asks an agent to tick rows states. */
export const ADDRESSED_LINE_RULE =
  'Never add or change an `addressed:` line under a deliverable: only a named human decides that a row is addressed without being implemented. Leave rows shown as `[x] (finding)` or `[x] (not-applicable)` as they are.';

/** One numbered line per deliverable row: `1. [x] (finding) <description>`. */
export function formatDeliverableLines(milestone: Milestone): string {
  return milestone.deliverables
    .map((deliverable, index) => {
      const status = deliverable.addressed?.split(/\s/)[0]?.replace(/[,;:]+$/, '');
      const mark = deliverable.completed ? (status ? `x] (${status})` : 'x]') : ' ]';
      return `${index + 1}. [${mark} ${deliverable.description}`;
    })
    .join('\n');
}
