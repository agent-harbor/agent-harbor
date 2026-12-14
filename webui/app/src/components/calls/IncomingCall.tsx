/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An incoming call (specs/WebUI-PRD.md WCALL-AREQ1): an urgent call shows
 * its reason and Why now first, with Answer, Decline, Later and Text me
 * instead; a call request shows who asks and the situation with its first
 * question, with Accept, Later and Decline. Nothing is captured while it
 * rings, and the card says so.
 *
 * The product component of the labs page's `components/call/IncomingCall`:
 * its props are a superset of that component's (the same `kind`, `ring` and
 * four handlers), so the labs page and the phone's layouts can move onto it
 * (plan VCP-M1h; mobile-pwa's request of 2026-11-27). It draws no position
 * and no stack: the ring toast and `/calls/{id}` place it.
 */

import { For, Show } from 'solid-js';

import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

import type { LaterChoice, RingNotice } from '~/lib/voice/calls/rings';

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
  /** Later, without a choice (the labs page's button). */
  later: () => void;
  textMe: () => void;

  // The product's additions: all optional.

  /** Who asks, for a call request. */
  whoAsks?: string | undefined;
  /** The urgent call's reason, in plain words. */
  reason?: string | undefined;
  firstQuestion?: string | undefined;
  /** With it, Later is a menu of these choices (WCALL-AREQ1). */
  laterChoices?: { choice: LaterChoice; label: Msg }[] | undefined;
  onLaterChoice?: ((choice: LaterChoice) => void) | undefined;
  /** What the ring shows besides itself. */
  notice?: RingNotice | undefined;
  /** A response from here is in flight: the buttons wait. */
  busy?: boolean | undefined;
  /** Why Answer cannot be used here ("Calls need HTTPS on this address"). */
  answerDisabledReason?: string | undefined;
  /** The answer and decline shortcuts as the toast shows them. */
  shortcuts?: { answer: string; decline: string } | undefined;
  /** Where this browser explains allowing the microphone (WCALL-AREQ3). */
  microphoneHelpUrl?: string | undefined;
  /** The heading's id, for the toast's `aria-labelledby`. */
  titleId?: string | undefined;
  /** The description's id, for the toast's `aria-describedby`. */
  descriptionId?: string | undefined;
}

const button =
  'inline-flex h-8 items-center gap-1.5 rounded-md px-3 text-[13px] font-semibold focus-ring disabled:cursor-not-allowed disabled:opacity-50';

function fromWho(who: string): Msg {
  return t({ comment: 'who is the agent or person asking for the call' })`from ${who}`;
}

function whyNowLine(reason: string): Msg {
  return t({
    comment: 'reason is the agent-written reason the call is urgent',
  })`Why now: ${reason}`;
}

function Kbd(props: { keys: string }) {
  return (
    <kbd
      class="rounded border border-bdr-subtle bg-surface-input px-1 font-mono text-[11px] text-secondary"
      dir="ltr"
    >
      {props.keys}
    </kbd>
  );
}

/** The notice line: what happened to the ring, in plain words. */
export function noticeText(notice: RingNotice): string {
  switch (notice.kind) {
    case 'answered_elsewhere': {
      const by = notice.by;
      return format(t({ comment: 'by is the device that answered the call' })`Answered on ${by}.`);
    }
    case 'missed':
      return format(t`Missed call. It is in your inbox.`);
    case 'microphone_blocked':
      return notice.reason === 'denied'
        ? format(t`The microphone is blocked in this browser.`)
        : format(t`This device has no microphone.`);
    case 'failed': {
      const message = notice.message;
      return format(
        t({ comment: 'message is the server error' })`That did not go through: ${message}`,
      );
    }
  }
}

export function IncomingCall(props: IncomingCallProps) {
  const urgent = () => props.kind === 'urgent';
  // A ring that ended here keeps only its notice: nothing can be pressed.
  const ended = () =>
    props.notice?.kind === 'answered_elsewhere' || props.notice?.kind === 'missed';
  const blocked = () => props.notice?.kind === 'microphone_blocked';
  const answerDisabled = () => Boolean(props.answerDisabledReason) || blocked() || props.busy;

  return (
    <div class="space-y-2" data-testid="incoming-call">
      <div class="flex items-center gap-2 text-[11px] font-semibold uppercase tracking-wide text-secondary">
        <span class={urgent() ? 'text-status-error' : 'text-primary'} aria-hidden="true">
          ●
        </span>
        {urgent() ? format(t`Urgent call`) : format(t`Call request`)}
        <Show when={!urgent() && props.whoAsks}>
          {who => <span class="normal-case tracking-normal">{format(fromWho(who()))}</span>}
        </Show>
      </div>
      <h2 id={props.titleId} class="text-sm font-semibold text-primary" dir="auto">
        {props.ring.title}
      </h2>
      <div id={props.descriptionId} class="space-y-1 text-[13px]">
        <Show when={urgent() && props.reason}>
          <p class="font-medium text-primary" data-testid="incoming-reason" dir="auto">
            {props.reason}
          </p>
        </Show>
        <Show when={urgent() && props.ring.why_now}>
          <p class="font-medium text-primary" data-testid="incoming-why-now">
            {format(whyNowLine(props.ring.why_now ?? ''))}
          </p>
        </Show>
        <p class="text-secondary" dir="auto">
          {props.ring.situation}
        </p>
        <Show when={props.firstQuestion}>
          <p class="text-secondary" data-testid="incoming-first-question" dir="auto">
            {props.firstQuestion}
          </p>
        </Show>
      </div>
      <Show
        when={props.notice}
        fallback={
          <p class="text-xs text-muted">{format(t`Nothing is captured until you answer.`)}</p>
        }
      >
        {notice => (
          <p
            class={`text-xs ${notice().kind === 'failed' || notice().kind === 'microphone_blocked' ? 'text-status-error' : 'text-secondary'}`}
            data-testid="incoming-notice"
          >
            {noticeText(notice())}
            <Show when={notice().kind === 'microphone_blocked' && props.microphoneHelpUrl}>
              {href => (
                <>
                  {' '}
                  <a class="underline" href={href()} target="_blank" rel="noreferrer">
                    {format(t`How to allow the microphone`)}
                  </a>
                </>
              )}
            </Show>
          </p>
        )}
      </Show>
      <Show when={props.answerDisabledReason}>
        <p class="text-xs text-status-error" data-testid="incoming-answer-disabled">
          {props.answerDisabledReason}
        </p>
      </Show>
      <Show when={!ended()}>
        <div class="flex flex-wrap gap-2" aria-busy={props.busy ? 'true' : undefined}>
          <Show when={!blocked()}>
            <button
              type="button"
              class={`${button} bg-status-success text-white`}
              disabled={answerDisabled()}
              onClick={() => props.answer()}
            >
              {urgent() ? format(t({ ctx: 'call' })`Answer`) : format(t({ ctx: 'call' })`Accept`)}
              <Show when={props.shortcuts}>{keys => <Kbd keys={keys().answer} />}</Show>
            </button>
          </Show>
          <Show when={urgent() && !blocked()}>
            <button
              type="button"
              class={`${button} bg-status-error text-white`}
              disabled={props.busy}
              onClick={() => props.decline()}
            >
              {format(t({ ctx: 'call' })`Decline`)}
              <Show when={props.shortcuts}>{keys => <Kbd keys={keys().decline} />}</Show>
            </button>
          </Show>
          <Show
            when={props.laterChoices && props.onLaterChoice}
            fallback={
              <button
                type="button"
                class={`${button} border border-default text-primary`}
                disabled={props.busy}
                onClick={() => props.later()}
              >
                {format(t({ ctx: 'call' })`Later`)}
              </button>
            }
          >
            <details class="relative" data-testid="incoming-later">
              <summary
                class={`${button} list-none border border-default text-primary`}
                aria-disabled={props.busy ? 'true' : undefined}
              >
                {format(t({ ctx: 'call' })`Later`)}
              </summary>
              <div
                class="absolute z-10 mt-1 flex min-w-40 flex-col rounded-md border border-bdr-popup bg-surface-popup p-1 shadow-lg"
                role="menu"
              >
                <For each={props.laterChoices}>
                  {choice => (
                    <button
                      type="button"
                      role="menuitem"
                      class="rounded px-2 py-1.5 text-start text-[13px] text-primary hover:bg-surface-hover focus-visible:bg-surface-hover focus-visible:outline-none"
                      disabled={props.busy}
                      onClick={() => props.onLaterChoice?.(choice.choice)}
                    >
                      {format(choice.label)}
                    </button>
                  )}
                </For>
              </div>
            </details>
          </Show>
          <Show when={urgent()}>
            <button
              type="button"
              class={`${button} border border-default text-primary`}
              disabled={props.busy}
              onClick={() => props.textMe()}
            >
              {format(t`Text me instead`)}
            </button>
          </Show>
          <Show when={!urgent() && !blocked()}>
            <button
              type="button"
              class={`${button} border border-default text-primary`}
              disabled={props.busy}
              onClick={() => props.decline()}
            >
              {format(t({ ctx: 'call' })`Decline`)}
              <Show when={props.shortcuts}>{keys => <Kbd keys={keys().decline} />}</Show>
            </button>
          </Show>
        </div>
      </Show>
    </div>
  );
}
