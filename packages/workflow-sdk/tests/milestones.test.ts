/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import {
  expandMilestoneSelector,
  isMilestoneComplete,
  selectMilestones,
} from '../src/milestones.js';

const PLAN = [
  { id: 'M1', status: 'completed' },
  { id: 'M2', status: 'in_progress' },
  { id: 'M3', status: 'planned' },
  { id: 'M4', status: 'planned' },
  { id: 'M5', status: 'done' },
];

describe('isMilestoneComplete', () => {
  it('accepts both spellings of complete', () => {
    expect(isMilestoneComplete('completed')).toBe(true);
    expect(isMilestoneComplete('done')).toBe(true);
    expect(isMilestoneComplete('DONE')).toBe(true);
  });

  it('treats everything else, including absent, as incomplete', () => {
    expect(isMilestoneComplete('in_progress')).toBe(false);
    expect(isMilestoneComplete(undefined)).toBe(false);
    expect(isMilestoneComplete('')).toBe(false);
  });
});

describe('expandMilestoneSelector', () => {
  it('returns undefined for an empty selector', () => {
    expect(expandMilestoneSelector(undefined)).toBeUndefined();
    expect(expandMilestoneSelector('   ')).toBeUndefined();
  });

  it('expands a single id', () => {
    expect([...expandMilestoneSelector('M2')!]).toEqual(['m2']);
  });

  it('expands an inclusive range', () => {
    expect([...expandMilestoneSelector('M3-M5')!]).toEqual(['m3', 'm4', 'm5']);
  });

  it('tolerates a reversed range', () => {
    expect([...expandMilestoneSelector('M5-M3')!]).toEqual(['m3', 'm4', 'm5']);
  });

  it('mixes ids and ranges across a comma-separated list', () => {
    expect([...expandMilestoneSelector('M1, M3-M4')!].sort()).toEqual(['m1', 'm3', 'm4']);
  });
});

describe('selectMilestones', () => {
  it('selects every incomplete milestone when no selector is given', () => {
    expect(selectMilestones(PLAN, undefined).map(m => m.id)).toEqual(['M2', 'M3', 'M4']);
  });

  it('selects exactly the named milestones, in plan order', () => {
    expect(selectMilestones(PLAN, 'M4,M2').map(m => m.id)).toEqual(['M2', 'M4']);
  });

  it('honours an explicit request for an already-complete milestone', () => {
    expect(selectMilestones(PLAN, 'M1').map(m => m.id)).toEqual(['M1']);
  });

  it('is case-insensitive', () => {
    expect(selectMilestones(PLAN, 'm3').map(m => m.id)).toEqual(['M3']);
  });

  it('rejects a typo instead of silently selecting nothing', () => {
    expect(() => selectMilestones(PLAN, 'M9')).toThrow(/No such milestone\(s\).*m9/);
  });

  it('reports every unknown id at once', () => {
    expect(() => selectMilestones(PLAN, 'M8,M9')).toThrow(/m8, m9/);
  });

  it('returns nothing when every milestone is already complete', () => {
    expect(selectMilestones([{ id: 'M1', status: 'done' }], undefined)).toEqual([]);
  });
});
