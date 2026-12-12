/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An incoming call (Voice-Channel.md, "WebUI And Desktop Voice Surfaces"):
 * an urgent call rings, showing its reason and "Why now" first, with Answer,
 * Decline, Later and Text me instead; a call request shows who asks and the
 * situation, with Accept, Later and Decline. While it rings, nothing is
 * captured; the card says so.
 */

import { Show } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

export interface IncomingCallProps {
  kind: 'urgent' | 'call_request';
  ring: {
    call_id: string;
    title: string;
    situation: string;
    why_now?: string | undefined;
    talker: string;
  };
  answer: () => void;
  decline: () => void;
  later: () => void;
  textMe: () => void;
}

function whyNowLine(reason: string) {
  return t({
    comment: 'reason is the agent-written reason the call is urgent',
  })`Why now: ${reason}`;
}

const button = 'rounded-md px-3 py-2 text-sm font-semibold focus:outline-none focus-ring';

export function IncomingCall(props: IncomingCallProps) {
  const urgent = () => props.kind === 'urgent';
  return (
    <section
      class="w-full max-w-xl space-y-3 rounded-lg border border-default bg-surface-overlay p-4 shadow-lg"
      data-testid="incoming-call"
      role="alertdialog"
      aria-label={urgent() ? format(t`Urgent call`) : format(t`Call request`)}
    >
      <div class="flex items-center gap-2 text-xs font-semibold uppercase tracking-wide text-secondary">
        <span
          class={urgent() ? 'animate-pulse text-status-error' : 'text-primary'}
          aria-hidden="true"
        >
          ●
        </span>
        {urgent()
          ? format(t`Urgent call from the Manager`)
          : format(t`The Manager asks for a call`)}
      </div>
      <h2 class="text-lg font-semibold text-primary" dir="auto">
        {props.ring.title}
      </h2>
      <Show when={urgent() && props.ring.why_now}>
        <p class="text-sm font-medium text-primary" data-testid="incoming-why-now">
          {format(whyNowLine(props.ring.why_now ?? ''))}
        </p>
      </Show>
      <p class="text-sm text-secondary" dir="auto">
        {props.ring.situation}
      </p>
      <p class="text-xs text-muted">{format(t`Nothing is captured until you answer.`)}</p>
      <div class="flex flex-wrap gap-2">
        <button
          type="button"
          class={`${button} bg-status-success text-white`}
          onClick={() => props.answer()}
        >
          {urgent() ? format(t({ ctx: 'call' })`Answer`) : format(t({ ctx: 'call' })`Accept`)}
        </button>
        <Show when={urgent()}>
          <button
            type="button"
            class={`${button} bg-status-error text-white`}
            onClick={() => props.decline()}
          >
            {format(t({ ctx: 'call' })`Decline`)}
          </button>
        </Show>
        <button
          type="button"
          class={`${button} border border-default text-primary`}
          onClick={() => props.later()}
        >
          {format(t({ ctx: 'call' })`Later`)}
        </button>
        <Show when={urgent()}>
          <button
            type="button"
            class={`${button} border border-default text-primary`}
            onClick={() => props.textMe()}
          >
            {format(t`Text me instead`)}
          </button>
        </Show>
        <Show when={!urgent()}>
          <button
            type="button"
            class={`${button} border border-default text-primary`}
            onClick={() => props.decline()}
          >
            {format(t({ ctx: 'call' })`Decline`)}
          </button>
        </Show>
      </div>
    </section>
  );
}
