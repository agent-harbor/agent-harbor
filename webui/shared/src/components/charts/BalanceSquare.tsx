/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * BalanceSquare -- the four capacities as one shape
 * (specs/Fleet-Balance/Fleet-Summary.md § The balance square): operator top
 * left, inference top right, compute bottom right, backlog bottom left, each
 * corner at its supply over the throughput; the dashed square is the
 * throughput, so a balanced fleet draws the dashed square itself and a
 * deficit pins its corner to it while the others reach out by their slack.
 *
 * Marks: the polygon in the brand colour over a faint fill; the limiting
 * corners a larger brand dot; an unknown corner hollow with "?" on the dashed
 * square, the two sides reaching it dashed; a supply past the box edge drawn
 * on the edge with an outward chevron and its value. A glance graphic: no
 * axes, ticks or grid. Tokens only. With `supplies === null` (the balance is
 * not reported) it draws the dashed square alone.
 *
 * Accessible: an `img` named by the square in words; with `onSelect`, each
 * corner is a button (Tab, Enter) that opens its factor's drill-down.
 */

import { For, Show, createMemo, type JSX } from 'solid-js';

import {
  EDGE,
  SQUARE_ORDER,
  chevronPath,
  squareDescription,
  squareGeometry,
  type SquareFactor,
  type SquareInput,
} from '../../lib/fleet-summary/balance-square.js';

export interface BalanceSquareProps {
  /** The supplies, state and caps; `null` while the balance is not reported. */
  input: SquareInput | null;
  /** The side in px: 96 in the tray popup, 152 in the WebUI dialog. */
  size: 96 | 152 | number;
  /** A corner's drill-down; without it the corners are not controls. */
  onSelect?: (factor: SquareFactor) => void;
  /** The accessible name when the balance is not reported. */
  unavailableLabel?: string;
  testId?: string;
}

const INITIAL: Record<SquareFactor, string> = {
  operator: 'O',
  inference: 'I',
  compute: 'C',
  backlog: 'B',
};
const NAME: Record<SquareFactor, string> = {
  operator: 'Operator',
  inference: 'Inference',
  compute: 'Compute',
  backlog: 'Backlog',
};

const fmt = (v: number) => (v >= 10 || Number.isInteger(v) ? String(Math.round(v)) : v.toFixed(1));

export function BalanceSquare(props: BalanceSquareProps): JSX.Element {
  const g = createMemo(() =>
    squareGeometry(
      props.input ?? {
        supplies: { operator: null, inference: null, compute: null, backlog: null },
      },
      props.size,
    ),
  );
  const ready = () => props.input !== null;
  const W = () => props.size;
  /** A margin around the box for the factor initials. */
  const m = () => (props.size >= 120 ? 12 : 9);
  const dotR = () => (props.size >= 120 ? 3 : 2.25);
  const label = () =>
    ready() ? squareDescription(g()) : (props.unavailableLabel ?? 'Balance square: not reported');
  const points = () =>
    g()
      .corners.map(c => `${c.x},${c.y}`)
      .join(' ');
  const sides = () =>
    g().corners.map((c, i) => {
      const next = g().corners[(i + 1) % 4]!;
      return { from: c, to: next, dashed: c.unknown || next.unknown };
    });
  const t = () => g().h;
  const cx = () => g().centre;
  // The factor initials sit outside the box, at its corners, along their diagonals.
  const initialPos = (f: SquareFactor) => {
    const left = f === 'operator' || f === 'backlog';
    const top = f === 'operator' || f === 'inference';
    return {
      x: left ? -m() / 2 : W() + m() / 2,
      y: top ? -m() / 2 + 3 : W() + m() / 2 + 3,
      anchor: 'middle' as const,
    };
  };
  const valuePos = (c: { x: number; y: number }) => {
    const left = c.x < cx();
    const top = c.y < cx();
    return {
      x: c.x + (left ? 7 : -7),
      y: c.y + (top ? 11 : -5),
      anchor: left ? ('start' as const) : ('end' as const),
    };
  };

  return (
    <svg
      role="img"
      aria-label={label()}
      width={W() + 2 * m()}
      height={W() + 2 * m()}
      viewBox={`${-m()} ${-m()} ${W() + 2 * m()} ${W() + 2 * m()}`}
      class="block flex-none"
      data-testid={props.testId}
      data-state={ready() ? (props.input?.state ?? '') : 'unavailable'}
    >
      <title>{label()}</title>
      {/* The box: where 2.5 T would reach. */}
      <rect
        x="0.5"
        y="0.5"
        width={W() - 1}
        height={W() - 1}
        rx="6"
        fill="none"
        stroke="var(--border-subtle)"
        stroke-width="1"
      />
      {/* The throughput square. */}
      <rect
        x={cx() - t()}
        y={cx() - t()}
        width={2 * t()}
        height={2 * t()}
        fill="none"
        stroke="var(--text-secondary)"
        stroke-width="1"
        stroke-dasharray="3 2"
        data-throughput=""
      />
      <For each={SQUARE_ORDER}>
        {f => {
          const p = initialPos(f);
          return (
            <text
              x={p.x}
              y={p.y}
              text-anchor={p.anchor}
              class="fill-[var(--text-secondary)] text-[9px] font-semibold"
              aria-hidden="true"
            >
              {INITIAL[f]}
            </text>
          );
        }}
      </For>
      <Show when={ready() && g().throughput !== null}>
        <polygon points={points()} class="fill-brand-primary" fill-opacity="0.14" stroke="none" />
        <For each={sides()}>
          {s => (
            <line
              x1={s.from.x}
              y1={s.from.y}
              x2={s.to.x}
              y2={s.to.y}
              stroke="var(--brand-primary)"
              stroke-width="1.75"
              stroke-linejoin="round"
              stroke-dasharray={s.dashed ? '3 2' : undefined}
              data-side={s.dashed ? 'dashed' : 'solid'}
            />
          )}
        </For>
        <For each={g().corners}>
          {c => {
            const v = valuePos(c);
            return (
              <g
                data-corner={c.factor}
                data-binding={c.binding ? '' : undefined}
                data-clipped={c.clipped ? '' : undefined}
                data-unknown={c.unknown ? '' : undefined}
                role={props.onSelect ? 'button' : undefined}
                tabindex={props.onSelect ? '0' : undefined}
                aria-label={
                  props.onSelect
                    ? `${NAME[c.factor]}: ${c.unknown ? 'not known' : `${fmt(c.value!)} sessions`}${c.binding ? ', limiting' : ''}. Show the ${NAME[c.factor].toLowerCase()} details`
                    : undefined
                }
                onClick={() => props.onSelect?.(c.factor)}
                onKeyDown={(e: KeyboardEvent) => {
                  if (props.onSelect && (e.key === 'Enter' || e.key === ' ')) {
                    e.preventDefault();
                    props.onSelect(c.factor);
                  }
                }}
                class={
                  props.onSelect
                    ? 'cursor-pointer focus-visible:outline-none [&:focus-visible>circle.hit]:stroke-[var(--border-active)]'
                    : undefined
                }
              >
                {/* A 24 px target around the corner, invisible until focused. */}
                <Show when={props.onSelect}>
                  <circle
                    cx={c.x}
                    cy={c.y}
                    r="12"
                    class="hit"
                    fill="transparent"
                    stroke="transparent"
                    stroke-width="2"
                  />
                </Show>
                <Show
                  when={!c.unknown}
                  fallback={
                    <>
                      <circle
                        cx={c.x}
                        cy={c.y}
                        r={dotR() + 2.5}
                        fill="var(--surface-popup)"
                        stroke="var(--text-secondary)"
                        stroke-width="1.25"
                      />
                      <text
                        x={c.x}
                        y={c.y + 3}
                        text-anchor="middle"
                        class="fill-[var(--text-secondary)] text-[8px] font-bold"
                      >
                        ?
                      </text>
                    </>
                  }
                >
                  <circle
                    cx={c.x}
                    cy={c.y}
                    r={c.binding ? dotR() + 1 : dotR() - 0.75}
                    fill={c.binding ? 'var(--brand-primary)' : 'var(--text-secondary)'}
                    stroke="var(--surface-popup)"
                    stroke-width={c.binding ? 1.5 : 0}
                  />
                </Show>
                <Show when={c.clipped}>
                  <path
                    d={chevronPath(c, cx(), props.size >= 120 ? 6 : 4)}
                    fill="none"
                    stroke="var(--brand-primary)"
                    stroke-width="2"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    data-chevron=""
                  />
                  <text
                    x={v.x}
                    y={v.y}
                    text-anchor={v.anchor}
                    class="fill-[var(--text-primary)] text-[9px] tabular-nums"
                  >
                    {fmt(c.value!)}
                  </text>
                </Show>
              </g>
            );
          }}
        </For>
      </Show>
      <Show when={ready() && g().zero}>
        <text
          x={cx()}
          y={cx() + t() + 11}
          text-anchor="middle"
          class="fill-[var(--status-error-text)] text-[9px] font-semibold"
          data-zero=""
        >
          T = 0
        </text>
      </Show>
    </svg>
  );
}

export { EDGE };
