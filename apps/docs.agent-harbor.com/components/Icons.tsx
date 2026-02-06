/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { ReactNode } from 'react';

export const iconClassBase = 'h-10 w-10 shrink-0 text-brand';

const strokeSvgProps = {
  viewBox: '0 0 24 24' as const,
  fill: 'none' as const,
  stroke: 'currentColor' as const,
  strokeWidth: 2,
  strokeLinecap: 'round' as const,
  strokeLinejoin: 'round' as const,
  'aria-hidden': true,
};

export function createStrokeIcon(
  key: string,
  paths: ReactNode,
  className: string = iconClassBase,
): React.ReactElement {
  return (
    <svg key={key} className={className} {...strokeSvgProps}>
      {paths}
    </svg>
  );
}

export const featureBubblesIcons = [
  createStrokeIcon(
    'orchestration',
    <>
      <rect x="3" y="4" width="6" height="5" rx="1" />
      <rect x="15" y="4" width="6" height="5" rx="1" />
      <rect x="9" y="15" width="6" height="5" rx="1" />
      <path d="M9 6.5h6M12 9v6" />
      <path d="M6 9v2a2 2 0 002 2h8a2 2 0 002-2V9" />
    </>,
    'h-10 w-10 shrink-0 text-cyan-600 dark:text-cyan-400',
  ),
  createStrokeIcon(
    'anti-halting',
    <>
      <path d="M21 12a9 9 0 00-15.4-6.4" />
      <path d="M3 4v5h5" />
      <path d="M3 12a9 9 0 0015.4 6.4" />
      <path d="M21 20v-5h-5" />
      <path d="M10 9l5 3-5 3z" fill="currentColor" stroke="none" />
    </>,
    'h-10 w-10 shrink-0 text-emerald-600 dark:text-emerald-400',
  ),
  createStrokeIcon(
    'pipeline',
    <>
      <circle cx="5" cy="7" r="1.2" fill="currentColor" stroke="none" />
      <circle cx="5" cy="12" r="1.2" fill="currentColor" stroke="none" />
      <circle cx="5" cy="17" r="1.2" fill="currentColor" stroke="none" />
      <path d="M8 7h10M8 12h10M8 17h10" />
      <path d="M15.5 4.5L18 7l-2.5 2.5" />
      <path d="M15.5 9.5L18 12l-2.5 2.5" />
      <path d="M15.5 14.5L18 17l-2.5 2.5" />
    </>,
    'h-10 w-10 shrink-0 text-indigo-600 dark:text-indigo-400',
  ),
  createStrokeIcon(
    'time-fork',
    <>
      <circle cx="10" cy="10" r="6" />
      <path d="M10 7v3.5l2.5 1.5" />
      <path d="M10 16v2a2 2 0 002 2h4" />
      <circle cx="18" cy="20" r="2" />
    </>,
    'h-10 w-10 shrink-0 text-amber-600 dark:text-amber-400',
  ),
  createStrokeIcon(
    'record-replay',
    <>
      <rect x="3" y="6" width="18" height="12" rx="2" />
      <circle cx="8" cy="12" r="2.5" fill="currentColor" stroke="none" />
      <path d="M13 9.5l4 2.5-4 2.5z" fill="currentColor" stroke="none" />
    </>,
    'h-10 w-10 shrink-0 text-rose-600 dark:text-rose-400',
  ),
];
