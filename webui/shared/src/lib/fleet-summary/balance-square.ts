/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The balance square's geometry (specs/Fleet-Balance/Fleet-Summary.md § The
 * balance square): the four capacities on the four diagonals of a square box
 * of side `W` (operator top left, inference top right, compute bottom right,
 * backlog bottom left), each corner at `x_f = h × min(s_f / T, 2.5)` from the
 * centre with `h = W / 5` and `T` the smallest supply, the dashed throughput
 * square at `x = h`, a chevron where a supply passes the box edge.
 *
 * Pure.
 */

/** The four capacities, in the polygon's order (top left, top right, bottom right, bottom left). */
export type SquareFactor = 'operator' | 'inference' | 'compute' | 'backlog';
export const SQUARE_ORDER: readonly SquareFactor[] = [
  'operator',
  'inference',
  'compute',
  'backlog',
];

/** Each factor's diagonal: the sign of its corner's x and y (SVG y grows downward). */
const DIRECTION: Record<SquareFactor, [number, number]> = {
  operator: [-1, -1],
  inference: [1, -1],
  compute: [1, 1],
  backlog: [-1, 1],
};

/** The box edge, in throughputs. */
export const EDGE = 2.5;

export interface SquareInput {
  /** Each factor's supply in sustainable sessions; `null` unknown. */
  supplies: Record<SquareFactor, number | null>;
  /** The balance state (`balanced`, `backlog+compute`, `unknown`, …): which corners are the limit. */
  state?: string;
  /** Factors whose supply is reported capped (the operator's `max-sessions`): drawn at the edge. */
  capped?: Partial<Record<SquareFactor, boolean>>;
}

export interface SquareCorner {
  factor: SquareFactor;
  /** The corner in the box (px from its top left). */
  x: number;
  y: number;
  /** `x_f / h`: the supply in throughputs, clipped to the edge. */
  ratio: number;
  value: number | null;
  /** Past the box edge (or capped): drawn on the edge with an outward chevron. */
  clipped: boolean;
  unknown: boolean;
  /** The limit: on the dashed square, the accent colour and a dot. */
  binding: boolean;
}

export interface SquareGeometry {
  size: number;
  h: number;
  centre: number;
  /** The throughput: the smallest known supply; `null` when none is known. */
  throughput: number | null;
  /** `T = 0`: nothing can run. */
  zero: boolean;
  corners: SquareCorner[];
}

export function squareGeometry(input: SquareInput, size: number): SquareGeometry {
  const h = size / 5;
  const c = size / 2;
  const known = SQUARE_ORDER.map(f => input.supplies[f]).filter(
    (v): v is number => v !== null && Number.isFinite(v),
  );
  const T = known.length > 0 ? Math.max(0, Math.min(...known)) : null;
  const zero = T === 0;
  const named = (input.state ?? '').split('+');
  const corners = SQUARE_ORDER.map(factor => {
    const value = input.supplies[factor];
    const unknown = value === null || !Number.isFinite(value);
    let ratio: number;
    let clipped = false;
    if (unknown || T === null) ratio = 1;
    else if (zero) {
      ratio = value! > 0 ? EDGE : 0;
      clipped = value! > 0;
    } else {
      const raw = value! / T;
      clipped = raw > EDGE || input.capped?.[factor] === true;
      ratio = clipped ? EDGE : raw;
    }
    const binding = !unknown && named.includes(factor);
    const [dx, dy] = DIRECTION[factor];
    return {
      factor,
      x: c + dx * ratio * h,
      y: c + dy * ratio * h,
      ratio,
      value: unknown ? null : value!,
      clipped,
      unknown,
      binding,
    };
  });
  return { size, h, centre: c, throughput: T, zero, corners };
}

/**
 * The outward chevron at a clipped corner: an "L" whose point is the corner
 * itself, pointing out along the diagonal (the supply goes on past the edge).
 */
export function chevronPath(corner: SquareCorner, centre: number, length = 4): string {
  const dx = Math.sign(corner.x - centre) || 1;
  const dy = Math.sign(corner.y - centre) || 1;
  return `M${corner.x - dx * length},${corner.y}L${corner.x},${corner.y}L${corner.x},${corner.y - dy * length}`;
}

const NAME: Record<SquareFactor, string> = {
  operator: 'Operator',
  inference: 'Inference',
  compute: 'Compute',
  backlog: 'Backlog',
};

/** The square in words: its text alternative. */
export function squareDescription(g: SquareGeometry): string {
  const parts = g.corners.map(c => {
    if (c.unknown) return `${NAME[c.factor]}: not known`;
    const v =
      c.value! >= 10 || Number.isInteger(c.value!) ? Math.round(c.value!) : c.value!.toFixed(1);
    return `${NAME[c.factor]}: ${v} sessions${c.binding ? ', limiting' : ''}${c.clipped ? ', beyond the edge' : ''}`;
  });
  const t =
    g.throughput === null
      ? 'throughput unknown'
      : g.zero
        ? 'nothing can run'
        : `throughput ${Math.round(g.throughput * 10) / 10} sessions`;
  return `Balance square, ${t}. ${parts.join('; ')}.`;
}
