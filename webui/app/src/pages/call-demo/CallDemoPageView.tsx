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

import { format, t, tn, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';
import { formatDecimal } from '~/lib/voice/number-format';
import { CallPanel } from '~/components/call/CallPanel';
import { IncomingCall } from '~/components/call/IncomingCall';
import type { CallDemoWarming } from '~/lib/voice/call-demo-client';
import type { CallDemoPageVM } from './call-demo-page-vm';

const select = 'rounded-md border border-default bg-surface-page px-2 py-1 text-sm';

function inboxCallLabel(count: number): Msg {
  return tn('Inbox call ({$count} items)', 'Inbox call ({$count} items)', { count });
}

function itemLine(n: number, total: number, title: string): Msg {
  return t({
    comment: 'n of total inbox items; title is the item title',
  })`Item ${n} of ${total}: ${title}`;
}

function pagesOpenText(count: number): Msg {
  return tn(
    'This page is open in {$count} tabs or windows, and every one rings. Answer in one; close the others.',
    'This page is open in {$count} tabs or windows, and every one rings. Answer in one; close the others.',
    { count },
  );
}

/** How the call's voice is warming up. */
function warmingText(warming: CallDemoWarming): Msg {
  if (warming.state === 'preparing') return t`Preparing the call: warming the voice…`;
  if (warming.state === 'ready') {
    const secs = formatDecimal(warming.secs ?? 0, 1);
    return t({ comment: 'secs: seconds it took' })`The call is ready (prepared in ${secs} s).`;
  }
  const error = warming.error ?? format(t`unknown error`);
  return t({ comment: 'error is the server error' })`Preparing the call failed: ${error}`;
}

/** The opening's preparation, a second sentence after the warming one (with its leading space). */
function openingText(warming: CallDemoWarming): string {
  if (warming.opening === 'preparing') return ` ${format(t`Making the opening…`)}`;
  if (warming.opening === 'ready') {
    const secs = formatDecimal(warming.opening_secs ?? 0, 1);
    return ` ${format(t({ comment: 'secs: seconds it took' })`Its opening is ready (made in ${secs} s).`)}`;
  }
  if (warming.opening === 'failed')
    return ` ${format(t`Its opening could not be made ahead; it opens live.`)}`;
  return '';
}

export function CallDemoPageView(vm: CallDemoPageVM) {
  const inCall = () =>
    vm.phase() === 'in-call' || vm.phase() === 'answering' || vm.phase() === 'ended';
  return (
    <main class="mx-auto max-w-6xl space-y-4 p-6" data-testid="call-demo-page">
      <header class="space-y-1">
        <p class="text-xs font-semibold uppercase tracking-wide text-status-warning">
          {format(t`Labs · staged call`)}
        </p>
        <h1 class="text-xl font-semibold text-primary">{format(t`Agent call demo`)}</h1>
        <p class="text-sm text-secondary">
          {format(
            t`Staged: what starts the call. Real: everything you say and hear. Use headphones.`,
          )}
        </p>
      </header>

      <section
        class="flex flex-wrap items-end gap-3 rounded-lg border border-default p-3"
        aria-label={format(t`Stage a call`)}
      >
        <label class="text-sm">
          {format(t({ ctx: 'call kind' })`Kind`)}{' '}
          <select
            class={select}
            value={vm.kind()}
            onChange={e => vm.setKind(e.currentTarget.value as 'urgent')}
          >
            <option value="urgent">{format(t`Urgent call (rings)`)}</option>
            <option value="call_request">{format(t`Call request`)}</option>
          </select>
        </label>
        <label class="text-sm">
          {format(t`Talker`)}{' '}
          <select
            class={select}
            value={vm.talker()}
            onChange={e => vm.setTalker(e.currentTarget.value)}
          >
            <For each={vm.talkers()}>
              {choice => <option value={choice.id}>{choice.label}</option>}
            </For>
          </select>
        </label>
        <label class="text-sm">
          {format(t`Ring in`)}{' '}
          <select
            class={select}
            value={String(vm.delay())}
            onChange={e => vm.setDelay(Number(e.currentTarget.value))}
          >
            <option value="0">{format(t({ ctx: 'ring delay' })`now`)}</option>
            <option value="10">{format(verbatim('10 s'))}</option>
            <option value="30">{format(verbatim('30 s'))}</option>
          </select>
        </label>
        <Show when={vm.itemsAvailable() > 0}>
          <label class="text-sm">
            {format(inboxCallLabel(vm.itemsAvailable()))}{' '}
            <select
              class={select}
              value={vm.arm()}
              onChange={e => vm.setArm(e.currentTarget.value as 'reset')}
              data-testid="call-demo-arm"
            >
              <option value="reset">{format(t`a fresh voice per item`)}</option>
              <option value="long">{format(t`one long call`)}</option>
            </select>
          </label>
        </Show>
        <button
          type="button"
          class="rounded-md bg-primary px-3 py-2 text-sm font-semibold text-white disabled:opacity-50"
          disabled={vm.phase() !== 'idle' && vm.phase() !== 'ended'}
          onClick={() => vm.stage()}
        >
          {format(t`Stage call`)}
        </button>
        <span class="text-xs text-muted" data-testid="call-demo-phase">
          {vm.phase()}
        </span>
      </section>

      <Show when={vm.warming()}>
        {w => (
          <p class="text-sm text-secondary" data-testid="call-demo-warming">
            {format(warmingText(w()))}
            {openingText(w())}
          </p>
        )}
      </Show>
      <Show when={vm.pagesOpen() > 1}>
        <p
          class="rounded-md border border-default p-2 text-sm text-secondary"
          data-testid="call-demo-pages"
        >
          {format(pagesOpenText(vm.pagesOpen()))}
        </p>
      </Show>
      <Show when={vm.errors().length > 0}>
        <ul
          class="rounded-lg border border-status-error p-3 text-sm text-status-error"
          data-testid="call-demo-errors"
        >
          <For each={vm.errors()}>{message => <li dir="auto">{message}</li>}</For>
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
          <p class="text-sm font-semibold text-primary" data-testid="call-demo-item" dir="auto">
            {format(itemLine(current().n, current().of, current().title))}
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
  return <p class="p-6">{format(t`Not available in this build.`)}</p>;
}
