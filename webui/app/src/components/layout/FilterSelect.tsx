/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A compact filter pill with a native `<select>` inside (specs/WebUI-Task-
 * Details-Page.md has the operator's decision that the Storybook designs are
 * the reference; the dashboard's filters adopt the story's `FilterBar` look).
 *
 * The look is the story's: a small monospace pill with an indicator (a status
 * dot or a repository mark) before the chosen label and a chevron after it. The
 * control stays a native select on purpose: it is keyboard- and screen-reader-
 * operable without extra code, it is server-rendered (the dashboard's SSR route
 * hydrates it), and the e2e specs drive it with `selectOption`. The
 * indicator and chevron are decorative and ignore the pointer, so a click
 * always reaches the select.
 */

import { createEffect, type JSX } from 'solid-js';

export interface FilterSelectProps {
  /** The select's `id` (some specs address it by id). */
  id?: string;
  testId: string;
  ariaLabel: string;
  value: string;
  onChange: (value: string) => void;
  /** Decorative: a dot or a mark that says what is chosen at a glance. */
  indicator?: JSX.Element;
  /** The `<option>`s. */
  children: JSX.Element;
}

export function FilterSelect(props: FilterSelectProps) {
  return (
    <div
      class={`
        relative flex items-center gap-1.5 rounded-lg border border-transparent px-2.5 py-1.5
        font-mono text-[10px] text-secondary transition-colors
        focus-within:border-brand/50 focus-within:ring-1 focus-within:ring-brand/20
        hover:border-bdr hover:bg-surface-hover/50 hover:text-heading
      `}
    >
      <span class="pointer-events-none flex items-center" aria-hidden="true">
        {props.indicator}
      </span>
      <select
        {...(props.id ? { id: props.id } : {})}
        data-testid={props.testId}
        aria-label={props.ariaLabel}
        class={`
          cursor-pointer appearance-none bg-transparent pr-4 font-mono text-[10px] text-inherit
          focus:outline-none [&>option]:bg-surface-page [&>option]:text-primary
        `}
        value={props.value}
        // The chosen value is applied again once the options exist: a value set
        // before its option is rendered selects nothing, and the options of the
        // repository filter arrive after hydration.
        ref={element =>
          createEffect(() => {
            const wanted = props.value;
            element.value = wanted;
          })
        }
        onInput={event => props.onChange(event.currentTarget.value)}
      >
        {props.children}
      </select>
      <svg
        class="pointer-events-none absolute right-2 h-2.5 w-2.5 text-muted"
        fill="none"
        stroke="currentColor"
        viewBox="0 0 24 24"
        aria-hidden="true"
      >
        <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M19 9l-7 7-7-7" />
      </svg>
    </div>
  );
}
