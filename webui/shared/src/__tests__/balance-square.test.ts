/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The balance square's geometry (specs/Fleet-Balance/Fleet-Summary.md § The
 * balance square).
 */

import { describe, expect, it } from 'vitest';

import {
  EDGE,
  squareGeometry,
  squareDescription,
  type SquareInput,
} from '../lib/fleet-summary/balance-square';

const W = 150; // h = 30, centre 75
const input = (
  o: number | null,
  i: number,
  c: number,
  b: number,
  state: string,
  capped = false,
): SquareInput => ({
  supplies: { operator: o, inference: i, compute: c, backlog: b },
  state,
  capped: { operator: capped },
});
const corner = (g: ReturnType<typeof squareGeometry>, f: string) =>
  g.corners.find(c => c.factor === f)!;

describe('the balance square', () => {
  it('draws a balanced fleet on the dashed square', () => {
    const g = squareGeometry(input(9, 9, 9, 9, 'balanced'), W);
    expect(g.h).toBe(30);
    expect(g.corners.map(c => [c.factor, c.x, c.y])).toEqual([
      ['operator', 45, 45],
      ['inference', 105, 45],
      ['compute', 105, 105],
      ['backlog', 45, 105],
    ]);
    expect(g.corners.some(c => c.binding)).toBe(false);
  });

  it('pins the binding corner to the dashed square and reaches the others out by their slack', () => {
    const g = squareGeometry(input(16, 22, 14, 6, 'backlog'), W);
    const b = corner(g, 'backlog');
    expect(b).toMatchObject({ ratio: 1, binding: true, clipped: false });
    expect(corner(g, 'compute').ratio).toBeCloseTo(14 / 6);
    // 22 / 6 and 16 / 6 pass 2.5: on the edge with a chevron.
    expect(corner(g, 'inference')).toMatchObject({ ratio: EDGE, clipped: true, x: 150, y: 0 });
    expect(corner(g, 'operator')).toMatchObject({ ratio: EDGE, clipped: true, x: 0, y: 0 });
  });

  it('makes an operator-bound fleet a kite pinned at the top left', () => {
    const g = squareGeometry(input(4, 20, 14, 12, 'operator'), W);
    expect(corner(g, 'operator')).toMatchObject({ x: 45, y: 45, binding: true });
    expect(g.corners.filter(c => c.ratio > 1)).toHaveLength(3);
  });

  it('pins a side when two factors bind', () => {
    const g = squareGeometry(input(15, 18, 6, 6.2, 'backlog+compute'), W);
    expect(corner(g, 'compute').binding && corner(g, 'backlog').binding).toBe(true);
    expect(corner(g, 'backlog').ratio).toBeCloseTo(6.2 / 6);
  });

  it('draws an unknown factor hollow on the dashed square, the throughput from the known ones', () => {
    const g = squareGeometry(input(null, 22, 14, 6, 'unknown'), W);
    expect(g.throughput).toBe(6);
    expect(corner(g, 'operator')).toMatchObject({ unknown: true, ratio: 1, value: null });
    expect(squareDescription(g)).toContain('Operator: not known');
  });

  it('puts the limit at the centre and every supply at the edge when T = 0', () => {
    const g = squareGeometry(input(16, 22, 14, 0, 'backlog'), W);
    expect(g.zero).toBe(true);
    expect(corner(g, 'backlog')).toMatchObject({ x: 75, y: 75, ratio: 0 });
    expect(g.corners.filter(c => c.clipped)).toHaveLength(3);
    expect(squareDescription(g)).toContain('nothing can run');
  });

  it('draws a capped operator supply on the edge', () => {
    const g = squareGeometry(input(12, 22, 14, 6, 'backlog', true), W);
    expect(corner(g, 'operator')).toMatchObject({ ratio: EDGE, clipped: true });
  });
});
