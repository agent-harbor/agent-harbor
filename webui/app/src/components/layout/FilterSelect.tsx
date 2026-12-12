/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The dashboard's filter control: a native `<select>` in the one select look
 * (app.css "Native form controls": the input fill, the >= 3:1 interactive
 * boundary, its one themed chevron, the brand edge on focus) at the draft
 * card's selector height (28 px, DASH-4/6, WUI-HF-7), sans 12 px, with an
 * indicator (a status dot or a repository mark) inside its start edge.
 *
 * The control stays a native select on purpose: it is keyboard- and screen-
 * reader-operable without extra code, it is server-rendered (the dashboard's
 * SSR route hydrates it), and the e2e specs drive it with `selectOption`. The
 * indicator is decorative and ignores the pointer, so a click always reaches
 * the select.
 */

import { Show, createEffect, type JSX } from 'solid-js';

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
  /** Shown as chosen away from its default: a brand edge and tint (DASH-5). */
  active?: boolean;
}

export function FilterSelect(props: FilterSelectProps) {
  return (
    <div class="relative flex items-center">
      <Show when={props.indicator}>
        <span
          class="pointer-events-none absolute start-2 flex items-center"
          aria-hidden="true"
          data-testid={`${props.testId}-indicator`}
        >
          {props.indicator}
        </span>
      </Show>
      <select
        {...(props.id ? { id: props.id } : {})}
        data-testid={props.testId}
        data-active={props.active ? 'true' : undefined}
        aria-label={props.ariaLabel}
        class={`h-7 cursor-pointer text-xs font-medium text-primary ${props.indicator ? 'ps-7' : 'ps-2.5'}`}
        // Inline: the select look is unlayered CSS that utilities cannot override.
        style={
          props.active
            ? {
                'border-color': 'var(--brand-primary)',
                'background-color':
                  'color-mix(in oklab, var(--brand-primary) 10%, var(--surface-input))',
              }
            : {}
        }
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
    </div>
  );
}
