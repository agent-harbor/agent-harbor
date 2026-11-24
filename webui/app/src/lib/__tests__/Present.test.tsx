/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `Present` is a `<Show>` whose accessor never throws a stale read. The first test
 * shows the failure it prevents with a plain `<Show>`; the others pin `Present`.
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { Show, createEffect, createMemo, createSignal, onCleanup } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';

import { Present } from '@agent-harbor/webui-shared/components/common/Present';

afterEach(() => cleanup());

describe('Present', () => {
  it('present_accessor_never_goes_stale: a plain non-keyed Show throws when its accessor is read after the condition went false', () => {
    const [value, setValue] = createSignal<string | null>('a');
    let read: (() => string) | undefined;
    render(() => <Show when={value()}>{v => ((read = v), (<span>{v()}</span>))}</Show>);
    setValue(null);
    expect(() => read!()).toThrow(/stale/i);
  });

  it('present_accessor_never_goes_stale: the accessor answers the last present value instead of throwing', () => {
    const [value, setValue] = createSignal<string | null>('a');
    let read: (() => string) | undefined;
    render(() => <Present when={value()}>{v => ((read = v), (<span>{v()}</span>))}</Present>);
    expect(screen.getByText('a')).toBeTruthy();
    setValue(null);
    expect(read!()).toBe('a');
    // ...and the child is gone, as with Show.
    expect(screen.queryByText('a')).toBeNull();
    setValue('b');
    expect(screen.getByText('b')).toBeTruthy();
  });

  it('follows the source while it is present', () => {
    const [value, setValue] = createSignal<string | null>('a');
    render(() => <Present when={value()}>{v => <span>{v()}</span>}</Present>);
    setValue('b');
    expect(screen.getByText('b')).toBeTruthy();
    expect(screen.queryByText('a')).toBeNull();
  });

  it('a computation reading the accessor in the same update that clears the source does not throw', () => {
    const [value, setValue] = createSignal<string | null>('a');
    const seen: string[] = [];
    render(() => (
      <Present when={value()}>
        {v => {
          // A memo and an effect of the child that read the accessor when the source changes.
          const doubled = createMemo(() => v() + v());
          createEffect(() => seen.push(doubled()));
          onCleanup(() => seen.push('disposed'));
          return <span>{doubled()}</span>;
        }}
      </Present>
    ));
    expect(() => setValue(null)).not.toThrow();
    expect(seen).toContain('disposed');
  });

  it('renders the fallback while the value is absent', () => {
    render(() => (
      <Present when={null as string | null} fallback={<i>none</i>}>
        {v => <span>{v()}</span>}
      </Present>
    ));
    expect(screen.getByText('none')).toBeTruthy();
  });
});
