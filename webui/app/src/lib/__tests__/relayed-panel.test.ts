/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PLB-AREQ7: a relayed panel reports its own state and never suspends. The fetchers
 * here are deferred promises the test settles by hand, so a read can be held open
 * for as long as the case needs.
 */

import { createEffect, createRoot, createSignal } from 'solid-js';
import { describe, expect, it } from 'vitest';

import { createRelayedPanel, relayedPanelErrorText } from '../relayed-panel';

/** A promise the test settles itself. */
function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
}

/** Lets queued promise callbacks and Solid effects run. */
const flush = () => new Promise(resolve => setTimeout(resolve, 0));

const describeError = (error: unknown) => (error instanceof Error ? error.message : 'failed');

describe('relayed panel', () => {
  it('plb_areq7_a_read_that_never_answers_leaves_the_panel_loading_and_nothing_else_waits', async () => {
    const never = deferred<string>();
    const panel = createRoot(() => {
      const [key] = createSignal<string | undefined>('session-a');
      return createRelayedPanel(key, () => never.promise, describeError);
    });
    await flush();
    expect(panel.loading).toBe(true);
    expect(panel.latest).toBeNull();
    expect(panel.error).toBeNull();
  });

  it('plb_areq7_an_answer_fills_the_panel', async () => {
    const answer = deferred<string>();
    const panel = createRoot(() => {
      const [key] = createSignal<string | undefined>('session-a');
      return createRelayedPanel(key, () => answer.promise, describeError);
    });
    answer.resolve('three files');
    await flush();
    expect(panel.loading).toBe(false);
    expect(panel.latest).toBe('three files');
  });

  it('plb_areq7_a_failed_read_reports_its_text_and_keeps_no_stale_answer', async () => {
    const failure = deferred<string>();
    const panel = createRoot(() => {
      const [key] = createSignal<string | undefined>('session-a');
      return createRelayedPanel(key, () => failure.promise, describeError);
    });
    failure.reject(new Error('the machine running this session did not answer'));
    await flush();
    expect(panel.loading).toBe(false);
    expect(panel.latest).toBeNull();
    expect(panel.error).toBe('the machine running this session did not answer');
  });

  it('plb_areq7_an_answer_for_a_key_the_panel_left_is_dropped', async () => {
    const first = deferred<string>();
    const second = deferred<string>();
    const reads: string[] = [];
    const panel = createRoot(() => {
      const [key, setKey] = createSignal<string | undefined>('session-a');
      const panel = createRelayedPanel(
        key,
        target => {
          reads.push(target);
          return target === 'session-a' ? first.promise : second.promise;
        },
        describeError,
      );
      // A pending read of the first key is superseded when the key changes.
      createEffect(() => {
        if (key() === 'session-a') setKey('session-b');
      });
      return panel;
    });
    await flush();
    second.resolve('session-b files');
    await flush();
    first.resolve('stale session-a files');
    await flush();
    expect(panel.latest).toBe('session-b files');
    expect(reads).toEqual(['session-a', 'session-b']);
  });

  it('plb_areq7_an_undefined_key_clears_the_panel_and_reads_nothing', async () => {
    const reads: string[] = [];
    let clearKey!: () => void;
    const panel = createRoot(() => {
      const [key, setKey] = createSignal<string | undefined>('session-a');
      clearKey = () => setKey(undefined);
      return createRelayedPanel(
        key,
        target => {
          reads.push(target);
          return Promise.resolve('files');
        },
        describeError,
      );
    });
    await flush();
    expect(panel.latest).toBe('files');

    clearKey();
    await flush();
    expect(panel.latest).toBeNull();
    expect(panel.loading).toBe(false);
    expect(reads).toEqual(['session-a']);
  });

  it('plb_areq7_a_synchronous_throw_is_a_failed_read', async () => {
    const panel = createRoot(() => {
      const [key] = createSignal<string | undefined>('session-a');
      return createRelayedPanel(
        key,
        () => {
          throw new Error('boom');
        },
        describeError,
      );
    });
    await flush();
    expect(panel.error).toBe('boom');
    expect(panel.loading).toBe(false);
  });

  it('plb_areq7_refetch_reads_the_current_key_again', async () => {
    let calls = 0;
    const panel = createRoot(() => {
      const [key] = createSignal<string | undefined>('session-a');
      return createRelayedPanel(
        key,
        () => {
          calls += 1;
          return Promise.resolve(`answer ${calls}`);
        },
        describeError,
      );
    });
    await flush();
    panel.refetch();
    await flush();
    expect(calls).toBe(2);
    expect(panel.latest).toBe('answer 2');
  });

  it('plb_areq7_a_503_says_the_machine_is_not_answering_and_to_retry', () => {
    expect(relayedPanelErrorText(503, 'server detail')).toBe(
      'The machine running this session is not answering. Retry.',
    );
    expect(relayedPanelErrorText(500, 'server detail')).toBe('server detail');
    expect(relayedPanelErrorText(undefined, 'server detail')).toBe('server detail');
  });
});
