/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One verdict and its review (specs/WebUI-PRD.md WCALL-AREQ5): its confidence
 * and the turns it cites, its state once decided, and its text, rendered from
 * the engine's Markdown with the headings under the heading the card sits
 * under. A verdict still to confirm offers Confirm, Edit and Discard where it
 * can be answered (`onAnswer`), and says "To confirm" where it cannot. The
 * call panel shows it after the call, and a call's page shows it in the
 * call's record (WCALL-AREQ7), so both review a verdict the same way.
 */

import { createSignal, Show, type JSX } from 'solid-js';

import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';
import { Markdown } from '@agent-harbor/webui-shared/components/markdown/Markdown';

import type { CallVerdict, CallVerdictAction } from '~/lib/voice/calls/call';
import { isBackKey } from '~/lib/voice/calls/keys';
import { demoteHeadings } from '~/lib/voice/calls/markdown-headings';

/** A decided verdict's state, in words. */
export const VERDICT_DECIDED: Record<string, Msg> = {
  confirmed: t({ ctx: 'verdict state' })`Confirmed`,
  discarded: t`Discarded: nothing was relayed`,
  delegated: t({ ctx: 'verdict state' })`Recorded as decided`,
};

/** The assistant's confidence levels, in words. */
const CONFIDENCE_LABEL: Record<string, Msg> = {
  high: t`High confidence`,
  medium: t`Medium confidence`,
  low: t`Low confidence`,
};

/**
 * The confidence line: its level and, when the hub cites them, the turns it
 * rests on ("Low confidence · turns 2, 4"). Shared with the large-screen card.
 */
export function confidenceText(level: string, cited: readonly number[] | undefined): string {
  const known = CONFIDENCE_LABEL[level];
  // An unknown level is shown as the hub names it, capitalised, as before.
  const named = `${level.charAt(0).toUpperCase()}${level.slice(1)}`;
  const confidence = known
    ? format(known)
    : format(
        t({ comment: 'named is the confidence level as the hub names it' })`${named} confidence`,
      );
  if (!cited?.length) return confidence;
  const turns = cited.join(', ');
  return format(
    t({
      comment: 'confidence is e.g. Low confidence; turns is a list of turn numbers such as 2, 4',
    })`${confidence} · turns ${turns}`,
  );
}

/** Low confidence first (WCALL-AREQ5: "A low confidence is shown first"). */
export function orderVerdicts(verdicts: readonly CallVerdict[]): CallVerdict[] {
  const rank = (verdict: CallVerdict) => (verdict.confidence === 'low' ? 0 : 1);
  return [...verdicts].sort((a, b) => rank(a) - rank(b));
}

export interface VerdictCardProps {
  verdict: CallVerdict;
  /** The call has more than one verdict: each names its item. */
  many: boolean;
  /** The level of the heading the card sits under (2 for an h2). */
  under: number;
  /** An answer is on its way: the buttons wait. */
  busy: boolean;
  /** Answers the verdict; absent where it cannot be answered. */
  onAnswer?: ((n: number, action: CallVerdictAction, text?: string) => Promise<void>) | undefined;
}

const button =
  'inline-flex h-8 items-center gap-1.5 rounded-md px-3 text-[13px] font-semibold focus-ring disabled:cursor-not-allowed disabled:opacity-50';

export function VerdictCard(props: VerdictCardProps): JSX.Element {
  const [editing, setEditing] = createSignal(false);
  const [draft, setDraft] = createSignal('');
  const n = () => props.verdict.n ?? 1;
  const answer = async (action: CallVerdictAction, text?: string) => {
    await props.onAnswer?.(n(), action, text);
    setEditing(false);
  };
  const stateWords = () => {
    const decided = VERDICT_DECIDED[props.verdict.state];
    if (decided) return format(decided);
    return props.verdict.state === 'to_confirm' && !props.onAnswer
      ? format(t({ ctx: 'verdict state' })`To confirm`)
      : undefined;
  };
  const itemLabel = () => {
    const item = n();
    return format(t({ comment: 'item is the inbox item number' })`Item ${item}`);
  };
  const failedText = () => {
    const error = props.verdict.error;
    return error
      ? format(
          t({ comment: 'error is the engine error' })`The verdict could not be written: ${error}`,
        )
      : format(t`The verdict could not be written.`);
  };
  return (
    <article
      class="space-y-2 rounded-md border border-default p-2 text-[13px]"
      data-testid="call-verdict"
      data-state={props.verdict.state}
    >
      <div class="flex flex-wrap items-center gap-2">
        <Show when={props.many}>
          <span class="text-xs font-semibold text-primary">{itemLabel()}</span>
        </Show>
        <Show when={props.verdict.confidence}>
          {confidence => (
            <span
              class={`text-xs font-semibold ${confidence() === 'low' ? 'text-status-error' : 'text-secondary'}`}
              data-testid="call-verdict-confidence"
            >
              {confidenceText(confidence(), props.verdict.confidenceTurns)}
            </span>
          )}
        </Show>
        <Show when={stateWords()}>
          {words => (
            <span class="text-xs text-secondary" data-testid="call-verdict-state">
              {words()}
            </span>
          )}
        </Show>
      </div>
      <Show
        when={props.verdict.state !== 'failed'}
        fallback={
          <p class="text-xs text-status-error" data-testid="call-verdict-failed">
            {failedText()}
          </p>
        }
      >
        <Show
          when={editing()}
          fallback={
            <Show when={props.verdict.text}>
              {text => (
                <Markdown
                  source={demoteHeadings(text(), props.under)}
                  class="text-primary"
                  testId="call-verdict-text"
                />
              )}
            </Show>
          }
        >
          <textarea
            class="input min-h-24 w-full"
            aria-label={format(t`The verdict's text`)}
            value={draft()}
            onInput={event => setDraft(event.currentTarget.value)}
            // Back closes the editor, one level, before the panel (WCALL-AREQ10).
            onKeyDown={event => {
              if (!isBackKey(event)) return;
              event.preventDefault();
              event.stopPropagation();
              setEditing(false);
            }}
            data-testid="call-verdict-editor"
          />
        </Show>
      </Show>
      <Show when={props.verdict.state === 'to_confirm' && props.onAnswer}>
        <div class="flex flex-wrap gap-2">
          <button
            type="button"
            class={`${button} bg-brand text-white`}
            disabled={props.busy}
            onClick={() => void answer('confirm', editing() ? draft() : undefined)}
            data-testid="call-verdict-confirm"
          >
            {format(t({ ctx: 'verdict' })`Confirm`)}
          </button>
          <Show when={!editing()}>
            <button
              type="button"
              class={`${button} border border-default text-primary`}
              disabled={props.busy}
              onClick={() => {
                setDraft(props.verdict.text ?? '');
                setEditing(true);
              }}
              data-testid="call-verdict-edit"
            >
              {format(t({ ctx: 'verdict' })`Edit`)}
            </button>
          </Show>
          <button
            type="button"
            class={`${button} border border-default text-primary`}
            disabled={props.busy}
            onClick={() => void answer('discard')}
            data-testid="call-verdict-discard"
          >
            {format(t({ ctx: 'verdict' })`Discard`)}
          </button>
        </div>
      </Show>
    </article>
  );
}
