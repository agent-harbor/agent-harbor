/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The verdict card of large-screen mode (specs/WebUI-PRD.md WCALL-AREQ9),
 * readable across a room:
 *
 * - In this order: a low confidence, as a line above the decision; the
 *   decision, largest; the conditions and follow-ups, with who acts; the
 *   open items. Below them **Confirm**, **Change** and **Discard**, three
 *   buttons in a row.
 * - The focus starts on Confirm, so a remote's OK confirms (WCALL-AREQ10).
 * - A confirm or a discard shows "Done", with **Undo**, for 10 s, and is sent
 *   to the hub only when that time is up: the hub relays a confirmed verdict
 *   at once, so the card holds the answer instead. With motion off
 *   (`ui.motion`), the countdown is text, not a shrinking bar.
 * - **Change** opens the verdict's text; Confirm then confirms the changed
 *   text, and Back (Escape, or a remote's Back) closes it, sending nothing
 *   (WCALL-AREQ10: Back closes an open editor first).
 *
 * Type is scaled with the viewport: 32 px body and 56 px decision on a
 * 1920 × 1080 CSS px viewport (1.667vw and 2.917vw). Text is drawn only in
 * `--text-primary` on `--surface-page`, at 7:1 in every theme
 * (`__tests__/large-screen-tokens.test.ts`), and a status carries a word as
 * well as its icon. Confirm, the primary action, is not a coloured fill
 * (white on the brand is 1.26:1 in the dark theme): it carries a check and a
 * `--brand-primary` edge, at least 3:1 on the page. The focus ring stands
 * off from that edge, so the two never read as one.
 */

import { Match, Show, Switch, createSignal, onCleanup, onMount, type JSX } from 'solid-js';

import { format, t, tn, type Msg } from '@agent-harbor/webui-shared/l10n';
import { motionEnabled } from '@agent-harbor/webui-shared/lib/motion';

import type { CallVerdict, CallVerdictAction } from '~/lib/voice/calls/call';
import { isBackKey } from '~/lib/voice/calls/keys';
import { verdictSections } from '~/lib/voice/calls/verdict-sections';

import { confidenceText } from '../VerdictCard';

/** How long "Done" offers Undo before the answer is sent. */
export const UNDO_SECS = 10;

export interface LargeVerdictCardProps {
  verdict: CallVerdict;
  /** Sends the answer to the hub; called once Undo's time is up. */
  onAnswer: (action: CallVerdictAction, text?: string) => void;
  /** An answer is on its way to the hub. */
  busy?: boolean | undefined;
  /** Whether motion is on; default: the `ui.motion` setting. */
  motion?: boolean | undefined;
  /** Undo's time, in seconds; default UNDO_SECS. */
  undoSecs?: number | undefined;
}

type Phase =
  | { kind: 'review' }
  | { kind: 'changing'; draft: string }
  | { kind: 'done'; action: CallVerdictAction; text?: string | undefined; left: number };

const button =
  'inline-flex min-h-[3.75vw] items-center justify-center gap-[0.5vw] rounded-lg bg-surface-page px-[1.5vw] text-[1.667vw] font-semibold text-primary focus-ring focus-visible:ring-offset-4 focus-visible:ring-offset-surface-page disabled:opacity-50';

/** Confirm, the primary action: a thick brand edge and a check, never a fill. */
const primary = `${button} border-[0.3vw] border-brand`;

/** Every other action: the control edge (`--border-interactive`, 3:1 on the page). */
const secondary = `${button} border-[0.2vw] border-border-interactive`;

const DECIDED: Record<string, Msg> = {
  confirmed: t({ ctx: 'verdict state' })`Confirmed`,
  discarded: t({ ctx: 'verdict state' })`Discarded`,
  delegated: t({ ctx: 'verdict state' })`Recorded as decided`,
};

function stillOpenText(open: string): string {
  return format(t({ comment: 'open is the verdict items still open' })`Still open: ${open}`);
}

function countdownText(count: number): string {
  return format(tn('{$count} s left to undo', '{$count} s left to undo', { count }));
}

export function LargeVerdictCard(props: LargeVerdictCardProps): JSX.Element {
  const [phase, setPhase] = createSignal<Phase>({ kind: 'review' });
  const sections = () => verdictSections(props.verdict.text ?? '');
  const motion = () => props.motion ?? motionEnabled();
  const undoSecs = () => props.undoSecs ?? UNDO_SECS;
  let confirmButton: HTMLButtonElement | undefined;
  let undoButton: HTMLButtonElement | undefined;
  let timer: ReturnType<typeof setInterval> | undefined;

  const stopTimer = () => {
    if (timer !== undefined) clearInterval(timer);
    timer = undefined;
  };
  onCleanup(stopTimer);

  onMount(() => confirmButton?.focus());

  const finish = (action: CallVerdictAction, text?: string) => {
    setPhase({ kind: 'done', action, text, left: undoSecs() });
    queueMicrotask(() => undoButton?.focus());
    stopTimer();
    timer = setInterval(() => {
      const current = phase();
      if (current.kind !== 'done') return stopTimer();
      if (current.left > 1) {
        setPhase({ ...current, left: current.left - 1 });
        return;
      }
      stopTimer();
      props.onAnswer(current.action, current.text);
    }, 1000);
  };

  const undo = () => {
    stopTimer();
    setPhase({ kind: 'review' });
    queueMicrotask(() => confirmButton?.focus());
  };

  return (
    <article
      class="mx-auto w-full max-w-[40ch] space-y-[1.2vw] text-[1.667vw] leading-snug text-primary"
      data-testid="large-verdict"
      data-state={props.verdict.state}
    >
      <Show when={props.verdict.state === 'to_confirm' && props.verdict.confidence === 'low'}>
        <p class="font-semibold text-primary" data-testid="large-verdict-confidence">
          <span aria-hidden="true">⚠ </span>
          {confidenceText('low', props.verdict.confidenceTurns)}
        </p>
      </Show>
      <p
        class="text-[2.917vw] font-bold leading-tight"
        data-testid="large-verdict-decision"
        dir="auto"
      >
        {sections().decision ?? props.verdict.text}
      </p>
      <Show when={sections().conditions}>
        {conditions => (
          <p class="whitespace-pre-wrap" data-testid="large-verdict-conditions" dir="auto">
            {conditions()}
          </p>
        )}
      </Show>
      <Show when={sections().open}>
        {open => (
          <p class="whitespace-pre-wrap" data-testid="large-verdict-open" dir="auto">
            {stillOpenText(open())}
          </p>
        )}
      </Show>

      <Switch>
        <Match when={props.verdict.state !== 'to_confirm'}>
          <p class="font-semibold" data-testid="large-verdict-status">
            <span aria-hidden="true">✓ </span>
            {DECIDED[props.verdict.state]
              ? format(DECIDED[props.verdict.state]!)
              : props.verdict.state}
          </p>
        </Match>
        <Match when={phase().kind === 'done' && phase()}>
          {done => {
            const current = () => done() as Extract<Phase, { kind: 'done' }>;
            return (
              <div class="space-y-[0.8vw]" data-testid="large-verdict-done">
                <p class="font-semibold" role="status">
                  <span aria-hidden="true">✓ </span>
                  {current().action === 'confirm'
                    ? format(t`Done: confirmed`)
                    : format(t`Done: discarded`)}
                </p>
                <div class="flex items-center gap-[1vw]">
                  <button
                    ref={undoButton}
                    type="button"
                    class={secondary}
                    onClick={undo}
                    data-testid="large-verdict-undo"
                  >
                    {format(t`Undo`)}
                  </button>
                  <Show
                    when={motion()}
                    fallback={
                      <span data-testid="large-verdict-countdown-text">
                        {countdownText(current().left)}
                      </span>
                    }
                  >
                    <span
                      class="h-[0.5vw] flex-1 overflow-hidden rounded bg-surface-hover"
                      data-testid="large-verdict-countdown-bar"
                    >
                      <span
                        class="block h-full bg-brand transition-[width] duration-1000 ease-linear"
                        style={{ width: `${(current().left / undoSecs()) * 100}%` }}
                      />
                    </span>
                  </Show>
                </div>
              </div>
            );
          }}
        </Match>
        <Match when={phase().kind === 'changing' && phase()}>
          {changing => (
            <div
              class="space-y-[0.8vw]"
              onKeyDown={event => {
                if (!isBackKey(event)) return;
                event.preventDefault();
                event.stopPropagation();
                undo();
              }}
            >
              <textarea
                class="input min-h-[12vw] w-full text-[1.667vw]"
                aria-label={format(t`The verdict's text`)}
                value={(changing() as Extract<Phase, { kind: 'changing' }>).draft}
                onInput={event => setPhase({ kind: 'changing', draft: event.currentTarget.value })}
                data-testid="large-verdict-editor"
              />
              <div class="flex gap-[1vw]">
                <button
                  ref={confirmButton}
                  type="button"
                  class={primary}
                  disabled={props.busy}
                  onClick={() =>
                    finish('confirm', (changing() as Extract<Phase, { kind: 'changing' }>).draft)
                  }
                  data-testid="large-verdict-confirm"
                >
                  <span aria-hidden="true">✓</span>
                  {format(t({ ctx: 'verdict' })`Confirm`)}
                </button>
                <button
                  type="button"
                  class={secondary}
                  onClick={undo}
                  data-testid="large-verdict-cancel-change"
                >
                  {format(t`Cancel`)}
                </button>
              </div>
            </div>
          )}
        </Match>
        <Match when={phase().kind === 'review'}>
          <div class="flex gap-[1vw]" data-testid="large-verdict-actions">
            <button
              ref={confirmButton}
              type="button"
              class={primary}
              disabled={props.busy}
              onClick={() => finish('confirm')}
              data-testid="large-verdict-confirm"
            >
              <span aria-hidden="true">✓</span>
              {format(t({ ctx: 'verdict' })`Confirm`)}
            </button>
            <button
              type="button"
              class={secondary}
              disabled={props.busy}
              onClick={() => setPhase({ kind: 'changing', draft: props.verdict.text ?? '' })}
              data-testid="large-verdict-change"
            >
              {format(t({ ctx: 'verdict' })`Change`)}
            </button>
            <button
              type="button"
              class={secondary}
              disabled={props.busy}
              onClick={() => finish('discard')}
              data-testid="large-verdict-discard"
            >
              {format(t({ ctx: 'verdict' })`Discard`)}
            </button>
          </div>
        </Match>
      </Switch>
    </article>
  );
}
