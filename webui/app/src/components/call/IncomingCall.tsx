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

const button =
  'rounded-md px-3 py-2 text-sm font-semibold focus:outline-none focus:ring-2 focus:ring-offset-1';

export function IncomingCall(props: IncomingCallProps) {
  const urgent = () => props.kind === 'urgent';
  return (
    <section
      class="w-full max-w-xl space-y-3 rounded-lg border border-default bg-surface-overlay p-4 shadow-lg"
      data-testid="incoming-call"
      role="alertdialog"
      aria-label={urgent() ? 'Urgent call' : 'Call request'}
    >
      <div class="flex items-center gap-2 text-xs font-semibold uppercase tracking-wide text-secondary">
        <span
          class={urgent() ? 'animate-pulse text-status-error' : 'text-primary'}
          aria-hidden="true"
        >
          ●
        </span>
        {urgent() ? 'Urgent call from the Manager' : 'The Manager asks for a call'}
      </div>
      <h2 class="text-lg font-semibold text-primary">{props.ring.title}</h2>
      <Show when={urgent() && props.ring.why_now}>
        <p class="text-sm font-medium text-primary" data-testid="incoming-why-now">
          Why now: {props.ring.why_now}
        </p>
      </Show>
      <p class="text-sm text-secondary">{props.ring.situation}</p>
      <p class="text-xs text-muted">Nothing is captured until you answer.</p>
      <div class="flex flex-wrap gap-2">
        <button
          type="button"
          class={`${button} bg-status-success text-white`}
          onClick={() => props.answer()}
        >
          {urgent() ? 'Answer' : 'Accept'}
        </button>
        <Show when={urgent()}>
          <button
            type="button"
            class={`${button} bg-status-error text-white`}
            onClick={() => props.decline()}
          >
            Decline
          </button>
        </Show>
        <button
          type="button"
          class={`${button} border border-default text-primary`}
          onClick={() => props.later()}
        >
          Later
        </button>
        <Show when={urgent()}>
          <button
            type="button"
            class={`${button} border border-default text-primary`}
            onClick={() => props.textMe()}
          >
            Text me instead
          </button>
        </Show>
        <Show when={!urgent()}>
          <button
            type="button"
            class={`${button} border border-default text-primary`}
            onClick={() => props.decline()}
          >
            Decline
          </button>
        </Show>
      </div>
    </section>
  );
}
