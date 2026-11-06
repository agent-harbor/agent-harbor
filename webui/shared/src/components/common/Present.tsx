/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `<Present when={x()}>{value => ...}</Present>`: a `<Show>` whose value accessor
 * cannot go stale.
 *
 * SolidJS's non-keyed `<Show>` hands its child an accessor that THROWS "Stale read
 * from <Show>." once the condition is false. The child is torn down when that
 * happens, but not before every computation already queued in the same update has
 * run, and under a router transition (every navigation) updates are held and
 * released in a different order. On the task details page, where Next swaps pages
 * and the data behind them comes and goes, a computation reading the accessor in
 * that window ended in the app's error boundary (operator report, 2026-11-06).
 *
 * `Present` renders exactly what `<Show>` renders, and its accessor returns the
 * last value that was present when the condition has just gone false, so a read in
 * that window gets the value the child was built for instead of an error. The
 * child is still disposed as soon as `<Show>` removes it. Use `keyed` `<Show>`
 * where the child should be rebuilt for a new value instead.
 */

import { Show, untrack, type Accessor, type JSX } from 'solid-js';

export function Present<T>(props: {
  when: T | null | undefined | false;
  fallback?: JSX.Element;
  children: (value: Accessor<NonNullable<T>>) => JSX.Element;
}): JSX.Element {
  return (
    <Show when={props.when} fallback={props.fallback}>
      {initial => {
        let last = untrack(initial);
        // Tracks the source while it is present; once it is not, answers the last value.
        const value = (): NonNullable<T> => {
          const current = props.when;
          if (current) last = current as NonNullable<T>;
          return last;
        };
        return props.children(value);
      }}
    </Show>
  );
}
