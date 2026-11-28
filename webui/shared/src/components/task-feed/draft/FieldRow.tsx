/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The form row of the Advanced Launch dialog (POP-29) and its Scheduling
 * section: a fixed label column (one line, never wrapping, the full text in
 * its tooltip when cut) and a control column, so every control of the dialog
 * starts at one left edge and has one width.
 */

import type { JSX } from 'solid-js';

/** The one section label of the dialog (POP-22, POP-29): 11 px 600 uppercase. */
export const SECTION_LABEL = 'text-[11px] font-semibold uppercase tracking-[0.04em] text-secondary';

/** A text field or a field-like button: the input fill inside the >= 3:1 edge. */
export const INPUT_BASE =
  'rounded-md border border-bdr-interactive bg-surface-input px-3 py-1.5 text-sm text-primary placeholder-muted focus:border-brand-primary focus:ring-1 focus:ring-brand-primary/40 focus:outline-none';

/** A text field in a FieldRow: the column's width. */
export const TEXT_INPUT = `w-full ${INPUT_BASE}`;

/** A select (app.css draws it), the column's width. */
export const SELECT = 'w-full py-1.5 pl-3 text-sm';

export function FieldRow(props: { label: string; children: JSX.Element }): JSX.Element {
  return (
    <div class="grid grid-cols-[9.5rem_minmax(0,1fr)] items-center gap-3">
      <span class="truncate whitespace-nowrap text-sm text-primary" title={props.label}>
        {props.label}
      </span>
      <div class="flex min-w-0 items-center">{props.children}</div>
    </div>
  );
}
