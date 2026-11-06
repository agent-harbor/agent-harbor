/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Agent Harbor mark as the app icon draws it (`specs/Brand-Style-Guide.md`,
 * BSG-AREQ1, "brand cyan on navy"; its master is `scripts/app_icon/master.json`):
 * the logo's twelve-dot diamond in Brand Primary on a navy tile. The tile keeps
 * the cyan dots legible on the light theme's white page as on the dark one.
 *
 * The dot geometry is the one `webui/app/public/brand.svg` draws: dots of
 * radius 6 on a 16-unit grid, rows of 1, 3, 4, 3 and 1, the widest row with its
 * centre left empty, so the diamond spans 76 units centred on (66, 62).
 */

import type { JSX } from 'solid-js';
import { createUniqueId, For } from 'solid-js';

/** The dot centres, in reading order. */
const DOTS: ReadonlyArray<readonly [number, number]> = [
  [66, 30],
  [50, 46],
  [66, 46],
  [82, 46],
  [34, 62],
  [50, 62],
  [82, 62],
  [98, 62],
  [50, 78],
  [66, 78],
  [82, 78],
  [66, 94],
];

/** The app icon's colours (`scripts/app_icon/master.json`). */
const TILE_TOP = '#12304A';
const TILE_BOTTOM = '#0A121C';
const TILE_STROKE = '#2B4A66';
const DOT = '#8FF5FF';

/** The tile's side in the diamond's units: the mark fills 74 % of it, as the app icon's does. */
const TILE = 76 / 0.74;
const TILE_X = 66 - TILE / 2;
const TILE_Y = 62 - TILE / 2;

export interface AgentHarborMarkProps {
  /** Classes for the `<svg>`, which set its size. */
  class?: string;
}

/** The mark, decorative: the name beside it is the accessible text. */
export function AgentHarborMark(props: AgentHarborMarkProps): JSX.Element {
  const gradient = `ah-mark-tile-${createUniqueId()}`;
  return (
    <svg
      class={props.class}
      viewBox={`${TILE_X} ${TILE_Y} ${TILE} ${TILE}`}
      aria-hidden="true"
      xmlns="http://www.w3.org/2000/svg"
    >
      <defs>
        <linearGradient id={gradient} x1="0" y1="0" x2="0" y2="1">
          <stop offset="0" stop-color={TILE_TOP} />
          <stop offset="1" stop-color={TILE_BOTTOM} />
        </linearGradient>
      </defs>
      <rect
        x={TILE_X + 1}
        y={TILE_Y + 1}
        width={TILE - 2}
        height={TILE - 2}
        rx={TILE * 0.22}
        fill={`url(#${gradient})`}
        stroke={TILE_STROKE}
        stroke-width="2"
      />
      <For each={DOTS}>{([cx, cy]) => <circle cx={cx} cy={cy} r={6} fill={DOT} />}</For>
    </svg>
  );
}
