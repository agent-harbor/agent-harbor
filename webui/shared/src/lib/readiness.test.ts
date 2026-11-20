// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  markFirst,
  markReady,
  parseReadinessMark,
  readinessReport,
  resetReadiness,
} from './readiness.js';

describe('readiness marks in a browser', () => {
  beforeEach(() => {
    vi.stubGlobal('window', globalThis);
    resetReadiness();
  });
  afterEach(() => {
    resetReadiness();
    vi.unstubAllGlobals();
  });

  it('wta_areq12_records_first_content_and_completion_once_per_page_load', () => {
    markFirst('changes');
    markFirst('changes');
    markReady('changes');
    markReady('changes');
    markReady('header');

    const report = readinessReport();
    expect(report.map(e => e.name)).toEqual(['changes:first', 'changes', 'header:first', 'header']);
    expect(report.map(e => e.phase)).toEqual(['first', 'complete', 'first', 'complete']);
    expect(report.every(e => typeof e.ms === 'number' && e.ms >= 0)).toBe(true);
    expect(performance.getEntriesByName('ready:changes:first', 'mark')).toHaveLength(1);
  });

  it('wta_areq12_report_is_time_ordered_and_ignores_other_marks', () => {
    performance.mark('unrelated');
    markFirst('list');
    const firstAt = readinessReport()[0]?.ms ?? -1;
    markReady('list');
    const report = readinessReport();
    expect(report.map(e => e.element)).toEqual(['list', 'list']);
    expect(report[0]?.ms).toBe(firstAt);
    expect(report[1]?.ms).toBeGreaterThanOrEqual(firstAt);
    performance.clearMarks('unrelated');
  });
});

describe('readiness marks outside a browser', () => {
  it('wta_areq12_is_a_no_op_without_window', () => {
    expect(typeof window).toBe('undefined');
    markReady('server-rendered');
    expect(performance.getEntriesByName('ready:server-rendered', 'mark')).toHaveLength(0);
    expect(readinessReport()).toEqual([]);
  });
});

describe('parseReadinessMark', () => {
  it('splits element and phase', () => {
    expect(parseReadinessMark('ready:a:b:first')).toEqual({
      name: 'a:b:first',
      element: 'a:b',
      phase: 'first',
    });
    expect(parseReadinessMark('ready:a:b')).toEqual({
      name: 'a:b',
      element: 'a:b',
      phase: 'complete',
    });
    expect(parseReadinessMark('other')).toBeUndefined();
  });
});
