/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A server with no source of ready work reports the backlog and
 * `fleet.work.ready` as `null` (Balance-Model.md § Backlog supply `B`,
 * decided 2026-11-27). The fleet summary reads that snapshot, the shared
 * contract fixture `fixtures/fleet-balance/snapshots/backlog-unknown.json`,
 * through the functions its dialog reads a snapshot with, and says the ready
 * work is not known: never 0 or "null", and never left out. The refined
 * rendering is the summary owner's
 * (issues/2026-11-27-the-fleet-popup-renders-unknown-backlog-and-ready-work.org).
 *
 * No test doubles: the fixture is the real file.
 */

import fs from 'node:fs';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

import {
  balanceHeadline,
  bottleneckSentence,
  poolAny,
  readyWorkProxy,
  type BalanceSnapshot,
} from '../lib/fleet-summary/model';

const fixture = fileURLToPath(
  new URL('../../../../fixtures/fleet-balance/snapshots/backlog-unknown.json', import.meta.url),
);
const snapshot = JSON.parse(fs.readFileSync(fixture, 'utf8')) as BalanceSnapshot;

describe('an unknown backlog', () => {
  it('is read as null, not as 0', () => {
    const any = poolAny(snapshot);
    expect(any?.backlog).toBeNull();
    expect(snapshot.total.backlog).toBeNull();
    expect(snapshot.fleet.work.ready).toBeNull();
  });

  it('is named as not known in the headline and the bottleneck sentence', () => {
    const any = poolAny(snapshot)!;
    expect(balanceHeadline(any)).toBe(
      'Balance unknown: ready work not known, 1 account not checked, 1 machine not reporting',
    );
    expect(bottleneckSentence(any)).toBe(
      'The current bottleneck is not known: ready work not known, 1 account not checked, 1 machine not reporting.',
    );
  });

  it('shows the ready work as not known where its supply is not measured', () => {
    expect(readyWorkProxy(snapshot.fleet.work.ready)).toBe('ready work not known');
    expect(readyWorkProxy(3)).toBe('3 ready to start');
  });
});
