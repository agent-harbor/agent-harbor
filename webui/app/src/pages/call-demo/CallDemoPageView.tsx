/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The staged agent-call page (VUC-D1.6). Labs: the event that starts the call
 * and the call-request policy are staged here; everything said and heard in
 * the call goes through the real voice pipeline (the call server on this
 * host, PoC/voice-mode/conductor/call_server.py).
 */

import { For, Show } from 'solid-js';
import { CallPanel } from '~/components/call/CallPanel';
import { IncomingCall } from '~/components/call/IncomingCall';
import type { CallDemoPageVM } from './call-demo-page-vm';

const select = 'rounded-md border border-default bg-surface-page px-2 py-1 text-sm';

export function CallDemoPageView(vm: CallDemoPageVM) {
  const inCall = () =>
    vm.phase() === 'in-call' || vm.phase() === 'answering' || vm.phase() === 'ended';
  return (
    <main class="mx-auto max-w-6xl space-y-4 p-6" data-testid="call-demo-page">
      <header class="space-y-1">
        <p class="text-xs font-semibold uppercase tracking-wide text-status-warning">
          Labs · staged call
        </p>
        <h1 class="text-xl font-semibold text-primary">Agent call demo</h1>
        <p class="text-sm text-secondary">
          Staged: what starts the call. Real: everything you say and hear. Use headphones.
        </p>
      </header>

      <section
        class="flex flex-wrap items-end gap-3 rounded-lg border border-default p-3"
        aria-label="Stage a call"
      >
        <label class="text-sm">
          Kind{' '}
          <select
            class={select}
            value={vm.kind()}
            onChange={e => vm.setKind(e.currentTarget.value as 'urgent')}
          >
            <option value="urgent">Urgent call (rings)</option>
            <option value="call_request">Call request</option>
          </select>
        </label>
        <label class="text-sm">
          Talker{' '}
          <select
            class={select}
            value={vm.talker()}
            onChange={e => vm.setTalker(e.currentTarget.value)}
          >
            <For each={vm.talkers()}>{t => <option value={t.id}>{t.label}</option>}</For>
          </select>
        </label>
        <label class="text-sm">
          Ring in{' '}
          <select
            class={select}
            value={String(vm.delay())}
            onChange={e => vm.setDelay(Number(e.currentTarget.value))}
          >
            <option value="0">now</option>
            <option value="10">10 s</option>
            <option value="30">30 s</option>
          </select>
        </label>
        <Show when={vm.itemsAvailable() > 0}>
          <label class="text-sm">
            Inbox call ({vm.itemsAvailable()} items){' '}
            <select
              class={select}
              value={vm.arm()}
              onChange={e => vm.setArm(e.currentTarget.value as 'reset')}
              data-testid="call-demo-arm"
            >
              <option value="reset">a fresh voice per item</option>
              <option value="long">one long call</option>
            </select>
          </label>
        </Show>
        <button
          type="button"
          class="rounded-md bg-primary px-3 py-2 text-sm font-semibold text-white disabled:opacity-50"
          disabled={vm.phase() !== 'idle' && vm.phase() !== 'ended'}
          onClick={() => vm.stage()}
        >
          Stage call
        </button>
        <span class="text-xs text-muted" data-testid="call-demo-phase">
          {vm.phase()}
        </span>
      </section>

      <Show when={vm.warming()}>
        {w => (
          <p class="text-sm text-secondary" data-testid="call-demo-warming">
            {w().state === 'preparing'
              ? 'Preparing the call: warming the voice…'
              : w().state === 'ready'
                ? `The call is ready (prepared in ${(w().secs ?? 0).toFixed(1)} s).`
                : `Preparing the call failed: ${w().error ?? 'unknown error'}`}
            {w().opening === 'preparing'
              ? ' Making the opening…'
              : w().opening === 'ready'
                ? ` Its opening is ready (made in ${(w().opening_secs ?? 0).toFixed(1)} s).`
                : w().opening === 'failed'
                  ? ' Its opening could not be made ahead; it opens live.'
                  : ''}
          </p>
        )}
      </Show>
      <Show when={vm.pagesOpen() > 1}>
        <p
          class="rounded-md border border-default p-2 text-sm text-secondary"
          data-testid="call-demo-pages"
        >
          This page is open in {vm.pagesOpen()} tabs or windows, and every one rings. Answer in one;
          close the others.
        </p>
      </Show>
      <Show when={vm.errors().length > 0}>
        <ul
          class="rounded-lg border border-status-error p-3 text-sm text-status-error"
          data-testid="call-demo-errors"
        >
          <For each={vm.errors()}>{message => <li>{message}</li>}</For>
        </ul>
      </Show>

      <Show when={vm.phase() === 'ringing' && vm.ring()}>
        {ring => (
          <IncomingCall
            kind={ring().kind}
            ring={ring()}
            answer={() => void vm.answer()}
            decline={() => void vm.decline()}
            later={() => void vm.later()}
            textMe={() => void vm.textMe()}
          />
        )}
      </Show>

      <Show when={inCall() && vm.item()}>
        {current => (
          <p class="text-sm font-semibold text-primary" data-testid="call-demo-item">
            Item {current().n} of {current().of}: {current().title}
          </p>
        )}
      </Show>
      <Show when={inCall()}>
        <CallPanel
          state={vm.callState()}
          endedReason={vm.endedReason()}
          talker={vm.talkerInCall()}
          talkerLabel={vm.talkerLabel()}
          entries={vm.entries()}
          brain={vm.brain()}
          timings={vm.timings()}
          decisions={vm.decisions()}
          brief={vm.brief()}
          onHangup={() => void vm.hangup()}
        />
      </Show>
    </main>
  );
}

/** The page in a build without labs (labsEnabled false). */
export function CallDemoUnavailablePageView() {
  return <p class="p-6">Not available in this build.</p>;
}
