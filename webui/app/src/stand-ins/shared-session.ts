/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stand-in services for the read-only shared-session page (WTA-AREQ10): the
 * task details fixture's session events replayed to each subscriber (the
 * same stream the task details stories replay), and a recording of a few
 * terminal moments the timeline scrubs between. Seeking a moment answers the
 * terminal's text up to it.
 */

import type {
  RecordingMoment,
  RecordingMomentIndex,
} from '@agent-harbor/webui-shared/lib/recording-api';

import type { SharedSessionPageServices } from '../pages/shared-session/services';
import {
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
  type TaskDetailsFixture,
} from './task-details';

const COLS = 100;
const ROWS = 24;

/** The terminal's text the recording replays, when the fixture carries none. */
const TERMINAL_LINES = [
  '$ cargo test -p auth',
  '   Compiling auth v0.4.0',
  '    Finished test [unoptimized + debuginfo] target(s) in 6.2s',
  '     Running unittests src/lib.rs',
  'test oauth2::tests::exchanges_the_code ... ok',
  'test oauth2::tests::refreshes_an_expired_token ... ok',
  'test result: ok. 2 passed; 0 failed',
];

export interface StandInSharedSessionOptions {
  /** The session whose events replay (default: the task details fixture). */
  fixture?: TaskDetailsFixture;
  /** When false, the session has no recording (its moments are empty). */
  recorded?: boolean;
}

export function createStandInSharedSessionServices(
  options: StandInSharedSessionOptions = {},
): SharedSessionPageServices {
  const fixture = options.fixture ?? defaultTaskDetailsFixture();
  const lines = fixture.terminalLines ?? TERMINAL_LINES;
  const marks = options.recorded === false ? [] : [2, Math.ceil(lines.length / 2), lines.length];
  const start = Date.parse('2026-11-24T10:00:00Z') * 1_000_000;
  const moments: RecordingMoment[] = marks.map((line, index) => ({
    id: `moment-${index + 1}`,
    index,
    label: index === marks.length - 1 ? 'tests pass' : `step ${index + 1}`,
    tsNs: start + index * 30_000_000_000,
    anchorByte: lines.slice(0, line).join('\n').length,
    terminalLine: line,
    column: 0,
  }));

  return {
    events: createMockTaskDetailsServices(fixture).events,
    recording: {
      fetchMoments: async (sessionId): Promise<RecordingMomentIndex> => ({
        sessionId,
        initialCols: COLS,
        initialRows: ROWS,
        totalBytes: lines.join('\n').length,
        moments,
      }),
      seek: async (sessionId, request) => {
        const moment =
          moments.find(m => m.id === request.momentId) ??
          moments[request.momentIndex ?? moments.length - 1];
        const upTo = moment?.terminalLine ?? lines.length;
        return {
          sessionId,
          ...(moment ? { moment } : {}),
          anchorByte: moment?.anchorByte ?? 0,
          cols: COLS,
          rows: ROWS,
          grid: lines.slice(0, upTo),
          firstLineIndex: 0,
        };
      },
    },
  };
}
