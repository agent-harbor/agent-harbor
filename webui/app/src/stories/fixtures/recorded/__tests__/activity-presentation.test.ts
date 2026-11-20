/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AFP-AREQ6: the presentation rules over the recorded sessions the stand-ins
 * replay. For each recording and each level, a snapshot of the rows; and
 * AFP-AREQ1's completeness: expanding everything reaches every event.
 *
 * The snapshot leaves out what changes between two recordings of one
 * scenario (times, event indices, the number of the recorder's own
 * observations): it is the rows as a reader sees them.
 */

import { describe, expect, it } from 'vitest';

import {
  expandableRowIds,
  flattenRows,
  presentActivity,
  rowEvents,
  type ActivityRow,
  type Verbosity,
} from '@agent-harbor/webui-shared/lib/activity-presentation';

import { RECORDED_FIXTURES, recordedEventsWithFileEdits } from '../index';

const LEVELS: Verbosity[] = [0, 1, 2, 3];

function describeRows(rows: readonly ActivityRow[], depth = 0): string[] {
  const lines: string[] = [];
  rows.forEach((row, index) => {
    const pad = '  '.repeat(depth);
    // Where the recorder's own events fall varies between two recordings of
    // one scenario: a run of technical rows is one line, and of the hidden
    // runs only the session's first (the initial metadata) is listed.
    if (row.kind === 'technical') {
      if (rows[index - 1]?.kind !== 'technical') lines.push(`${pad}· technical rows ·`);
      return;
    }
    if (row.kind === 'hidden') {
      if (depth === 0 && index === 0) lines.push(`${pad}· hidden ·`);
      return;
    }
    let line: string;
    if (row.kind === 'summary') line = `${pad}summary   Worked · ${row.detail}`;
    else {
      const state = row.state === 'ok' ? '' : ` [${row.state}]`;
      const title = row.title.split('\n')[0]!.slice(0, 90);
      const detail = row.detail ? ` · ${row.detail.slice(0, 70)}` : '';
      line = `${pad}${row.kind.padEnd(10)}${row.category.padEnd(9)}${title}${detail}${state}`;
    }
    lines.push(line, ...describeRows(row.members, depth + 1));
  });
  return lines;
}

describe('afp_areq6 the presentation of the recorded sessions', () => {
  for (const recording of RECORDED_FIXTURES) {
    const events = recordedEventsWithFileEdits(recording);
    for (const level of LEVELS) {
      it(`${recording.meta.name} at level ${level}`, () => {
        const rows = presentActivity(events, level, { live: false });
        expect(describeRows(rows).join('\n')).toMatchSnapshot();

        // AFP-AREQ1: every event in exactly one row, reachable by expanding.
        const covered = rows.flatMap(rowEvents).sort((a, b) => a - b);
        expect(covered).toEqual(events.map((_, index) => index));
        const flat = flattenRows(rows, expandableRowIds(rows));
        const shown = flat.flatMap(({ row }) => row.events).sort((a, b) => a - b);
        expect(shown).toEqual(events.map((_, index) => index));
      });
    }

    it(`${recording.meta.name}: the default level hides its technical events`, () => {
      const rows = presentActivity(events, 1, { live: false });
      expect(rows.some(row => row.kind === 'technical')).toBe(false);
      expect(rows.length).toBeLessThan(presentActivity(events, 3, { live: false }).length);
    });
  }
});
