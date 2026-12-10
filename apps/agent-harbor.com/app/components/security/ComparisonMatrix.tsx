/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import * as React from 'react';
import AvailabilityBadge from './AvailabilityBadge';
import { withCode } from './InlineCode';
import {
  comparisonColumns,
  comparisonRows,
  highlightLabels,
  highlightOrder,
  type ComparisonCell,
  type Highlight,
  type Support,
} from './comparison-data';

type Filter = Highlight | 'all';

interface ComparisonMatrixProps {
  /** The capability group shown first; `all` shows every row. */
  initialHighlight?: Filter;
}

/** What a support level is called, for the legend and for screen readers. */
const supportLabels: Record<Support, string> = {
  yes: 'Yes',
  partial: 'Partly',
  no: 'No',
};

const supportMarks: Record<Support, { glyph: string; className: string }> = {
  yes: { glyph: '✓', className: 'text-primary' },
  partial: { glyph: '~', className: 'text-tertiary' },
  no: { glyph: '✕', className: 'text-error' },
};

function SupportMark({ support }: { support: Support }) {
  const mark = supportMarks[support];
  return (
    <>
      <span aria-hidden="true" className={`font-bold ${mark.className}`}>
        {mark.glyph}
      </span>
      <span className="sr-only">{supportLabels[support]}</span>
    </>
  );
}

function Cell({ cell, ours }: { cell: ComparisonCell; ours: boolean }) {
  return (
    <td
      data-support={cell.support}
      className={`align-top px-4 py-4 text-sm leading-relaxed ${
        ours ? 'bg-primary/5 text-on-surface' : 'text-on-surface-variant'
      }`}
    >
      <div className="flex items-start gap-2">
        <SupportMark support={cell.support} />
        <div className="flex flex-col items-start gap-1.5">
          <span>{withCode(cell.text)}</span>
          {cell.availability || cell.platforms ? (
            <span className="flex flex-wrap gap-1.5">
              {cell.availability ? <AvailabilityBadge availability={cell.availability} /> : null}
              {cell.platforms === 'linux' ? (
                <span
                  data-platforms="linux"
                  className="inline-block shrink-0 border border-outline px-1.5 py-0.5 font-label text-[10px] font-bold uppercase tracking-widest text-on-surface-variant"
                >
                  Linux only
                </span>
              ) : null}
            </span>
          ) : null}
        </div>
      </div>
    </td>
  );
}

/**
 * The head-to-head comparison matrix: four ways to run a coding agent,
 * capability by capability, filterable by capability group. Rendered on the
 * server with every row of the initial group, so it reads fully without
 * JavaScript; the filter buttons narrow it in the browser.
 */
export default function ComparisonMatrix({ initialHighlight = 'all' }: ComparisonMatrixProps) {
  const [active, setActive] = React.useState<Filter>(initialHighlight);
  const rows = comparisonRows.filter(row => active === 'all' || row.highlight === active);
  const filters: Filter[] = ['all', ...highlightOrder];

  return (
    <div data-comparison-matrix data-active-highlight={active} className="w-full">
      <div
        role="group"
        aria-label="Filter the comparison by capability"
        className="flex flex-wrap gap-2 mb-6"
      >
        {filters.map(filter => {
          const pressed = filter === active;
          return (
            <button
              key={filter}
              type="button"
              data-filter={filter}
              aria-pressed={pressed}
              onClick={() => setActive(filter)}
              className={`border px-4 py-2 font-label text-sm font-bold transition-colors duration-300 cursor-pointer ${
                pressed
                  ? 'border-primary bg-primary text-on-primary'
                  : 'border-outline-variant text-on-surface-variant hover:border-primary hover:text-primary'
              }`}
            >
              {filter === 'all' ? 'All capabilities' : highlightLabels[filter]}
            </button>
          );
        })}
      </div>

      <div className="relative overflow-x-auto border border-outline-variant/40">
        <table className="w-full min-w-[56rem] border-collapse text-left">
          <caption className="sr-only">
            Running a coding agent on the host, in Bubblewrap, in a Docker container and in Agent
            Harbor, compared capability by capability
          </caption>
          <thead className="bg-surface-container-high">
            <tr>
              <th
                scope="col"
                className="w-[22%] px-4 py-4 font-label text-xs uppercase tracking-widest text-on-surface-variant"
              >
                Capability
              </th>
              {comparisonColumns.map(column => (
                <th
                  key={column.id}
                  scope="col"
                  data-column={column.id}
                  className={`px-4 py-4 align-bottom ${
                    column.id === 'agent-harbor' ? 'bg-primary/10' : ''
                  }`}
                >
                  <span
                    className={`block font-headline text-base font-bold ${
                      column.id === 'agent-harbor' ? 'text-primary' : 'text-on-surface'
                    }`}
                  >
                    {column.label}
                  </span>
                  <span className="mt-1 block text-xs font-normal text-on-surface-variant">
                    {column.summary}
                  </span>
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map(row => (
              <tr
                key={row.id}
                data-row={row.id}
                data-highlight={row.highlight}
                className="border-t border-outline-variant/30"
              >
                <th
                  scope="row"
                  className="align-top px-4 py-4 font-headline text-sm font-bold text-on-surface"
                >
                  <span className="block font-label text-[10px] font-bold uppercase tracking-widest text-on-surface-variant mb-1">
                    {highlightLabels[row.highlight]}
                  </span>
                  {row.capability}
                </th>
                {comparisonColumns.map(column => (
                  <Cell
                    key={column.id}
                    cell={row.cells[column.id]}
                    ours={column.id === 'agent-harbor'}
                  />
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      <p className="mt-4 flex flex-wrap gap-x-6 gap-y-2 text-xs text-on-surface-variant">
        {(['yes', 'partial', 'no'] as const).map(support => (
          <span key={support} className="inline-flex items-center gap-1.5">
            <span aria-hidden="true" className={`font-bold ${supportMarks[support].className}`}>
              {supportMarks[support].glyph}
            </span>
            {supportLabels[support]}
          </span>
        ))}
        <span className="inline-flex items-center gap-1.5">
          <AvailabilityBadge availability="planned" /> In development, not in a release yet
        </span>
      </p>
    </div>
  );
}
