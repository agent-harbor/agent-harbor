/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call panel and the call bar (specs/WebUI-PRD.md § Incoming Calls,
 * WCALL-AREQ4), over an answered call's ViewModel (lib/voice/calls/call.ts).
 *
 * The panel shows the call state and Hang up; the microphone state, always;
 * the brief, plain words first, with its identifiers under Facts; the spoken
 * transcript, kept apart from the thinking assistant's activity (each thing
 * it was asked, then its finding, "nothing found" or "failed", with times);
 * the read-backs and the decisions confirmed so far; and the per-turn
 * timings, only when the user turned them on (Settings → Calls → Show call
 * timings). The call bar is the panel collapsed into one row of the shell's
 * bottom band, when the user moves to another page: the call's title, its
 * state, the microphone state, the time since the answer, Hang up, and a
 * control that reopens the panel.
 */

import { createSignal, For, Show, type JSX } from 'solid-js';

import {
  callStateLabel,
  endedReasonText,
  formatElapsed,
  type CallAssistantRow,
  type CallVerdict,
  type CallVM,
} from '../../lib/voice/calls/call';
import {
  CALL_ACTIVATION_MODES,
  type CallActivation,
  type CallActivationMode,
} from '../../lib/voice/calls/activation';
import { isBackKey, moveFocusByArrow } from '~/lib/voice/calls/keys';

/** The microphone as the call panel shows it: always visible (WCALL-AREQ4). */
export type CallMicrophoneState = 'live' | 'muted' | 'unavailable';

export const MICROPHONE_LABEL: Record<CallMicrophoneState, string> = {
  live: 'Microphone on',
  muted: 'Microphone muted',
  unavailable: 'No microphone',
};

const button =
  'inline-flex h-8 items-center gap-1.5 rounded-md px-3 text-[13px] font-semibold focus-ring disabled:cursor-not-allowed disabled:opacity-50';

/** What the assistant's row says about its outcome. */
function assistantOutcome(row: CallAssistantRow): string {
  const secs = row.secs === undefined ? '' : ` (${row.secs.toFixed(1)} s)`;
  switch (row.state) {
    case 'asked':
      return 'Looking…';
    case 'finding':
      return `Found${secs}`;
    case 'reported':
      return `Told the call${secs}`;
    case 'nothing':
      return `Nothing found${secs}`;
    case 'dropped':
      return `Dropped: the conversation moved on${secs}`;
    case 'failed':
      return `Failed${secs}`;
  }
}

function HangUpButton(props: { vm: CallVM }): JSX.Element {
  return (
    <button
      type="button"
      class={`${button} bg-status-error text-white`}
      disabled={props.vm.hangingUp() || props.vm.endedReason() !== undefined}
      onClick={() => void props.vm.hangUp()}
      data-testid="call-hang-up"
    >
      Hang up
    </button>
  );
}

function MicrophoneState(props: { state: CallMicrophoneState }): JSX.Element {
  return (
    <span
      class={`text-xs font-medium ${props.state === 'live' ? 'text-status-success' : 'text-secondary'}`}
      data-testid="call-microphone"
      data-microphone={props.state}
    >
      {MICROPHONE_LABEL[props.state]}
    </span>
  );
}

export interface CallPanelProps {
  vm: CallVM;
  /** The call's brief, plain words first. */
  brief?: string | undefined;
  /** The brief's identifiers, under Facts. */
  facts?: string[] | undefined;
  /** The microphone's state; default: on. */
  microphone?: CallMicrophoneState | undefined;
  /** Settings → Calls → Show call timings. Default: off. */
  showTimings?: boolean | undefined;
  /** Collapses the panel into the call bar; absent: no Collapse control. */
  onCollapse?: (() => void) | undefined;
  /** The activation mode and its Talk control; absent: no choice (no media here). */
  activation?: CallActivation | undefined;
}

/** The activation mode's choice, and in click- or hold-to-talk the Talk control (WCALL-AREQ4). */
function ActivationControls(props: { activation: CallActivation }): JSX.Element {
  const a = () => props.activation;
  return (
    <div class="flex flex-wrap items-center gap-2" data-testid="call-activation">
      <label class="text-xs text-secondary">
        Microphone:{' '}
        <select
          class="rounded-md border border-default bg-surface-page px-1 text-xs text-primary"
          value={a().mode()}
          onChange={event => a().setMode(event.currentTarget.value as CallActivationMode)}
          data-testid="call-activation-mode"
        >
          <For each={CALL_ACTIVATION_MODES}>
            {choice => <option value={choice.mode}>{choice.label}</option>}
          </For>
        </select>
      </label>
      <Show when={a().mode() !== 'open'}>
        <button
          type="button"
          class={`${button} border ${a().talking() ? 'border-status-success text-status-success' : 'border-default text-primary'}`}
          aria-pressed={a().talking()}
          onClick={() => a().press()}
          onPointerDown={() => a().holdStart()}
          onPointerUp={() => a().holdEnd()}
          onPointerLeave={() => a().holdEnd()}
          onKeyDown={event => {
            if (event.key === ' ' && !event.repeat) a().holdStart();
          }}
          onKeyUp={event => {
            if (event.key === ' ') a().holdEnd();
          }}
          data-testid="call-talk"
        >
          {a().mode() === 'hold' ? 'Hold to talk' : a().talking() ? 'Stop talking' : 'Talk'}
        </button>
      </Show>
    </div>
  );
}

/** The call panel (WCALL-AREQ4). */
/** A verdict's words for its state, once it is decided (WCALL-AREQ5). */
const VERDICT_DECIDED: Record<string, string> = {
  confirmed: 'Confirmed',
  discarded: 'Discarded: nothing was relayed',
  delegated: 'Recorded as decided',
};

/** Low confidence first (WCALL-AREQ5: "A low confidence is shown first"). */
function confidenceRank(verdict: CallVerdict): number {
  return verdict.confidence === 'low' ? 0 : 1;
}

/**
 * After the call: "Writing the verdict…", then each verdict with Confirm,
 * Edit and Discard while it waits (specs/WebUI-PRD.md WCALL-AREQ5). Confirm
 * hands the decision to the Manager, Edit confirms an edited text, Discard
 * keeps the record and relays nothing; a delegated decision shows as recorded,
 * without Confirm.
 */
function VerdictReview(props: { vm: CallVM }): JSX.Element {
  const ordered = () =>
    [...props.vm.verdicts()].sort((a, b) => confidenceRank(a) - confidenceRank(b));
  return (
    <section class="space-y-2" data-testid="call-verdicts">
      <h3 class="text-[11px] font-semibold uppercase tracking-wide text-secondary">Verdict</h3>
      <Show
        when={props.vm.verdicts().length > 0}
        fallback={
          <p class="text-xs text-secondary" aria-live="polite" data-testid="call-verdict-writing">
            Writing the verdict…
          </p>
        }
      >
        <For each={ordered()}>
          {verdict => (
            <VerdictCard vm={props.vm} verdict={verdict} many={props.vm.verdicts().length > 1} />
          )}
        </For>
      </Show>
      <Show when={props.vm.verdictError()}>
        {message => (
          <p class="text-xs text-status-error" role="alert" data-testid="call-verdict-error">
            Could not answer the verdict: {message()}
          </p>
        )}
      </Show>
    </section>
  );
}

function VerdictCard(props: { vm: CallVM; verdict: CallVerdict; many: boolean }): JSX.Element {
  const [editing, setEditing] = createSignal(false);
  const [draft, setDraft] = createSignal('');
  const n = () => props.verdict.n ?? 1;
  const busy = () => props.vm.verdictBusy() !== undefined;
  const answer = async (action: 'confirm' | 'discard', text?: string) => {
    await props.vm.answerVerdict(n(), action, text);
    setEditing(false);
  };
  return (
    <article
      class="space-y-2 rounded-md border border-default p-2 text-[13px]"
      data-testid="call-verdict"
      data-state={props.verdict.state}
    >
      <div class="flex flex-wrap items-center gap-2">
        <Show when={props.many}>
          <span class="text-xs font-semibold text-primary">Item {n()}</span>
        </Show>
        <Show when={props.verdict.confidence}>
          {confidence => (
            <span
              class={`text-xs font-semibold ${confidence() === 'low' ? 'text-status-error' : 'text-secondary'}`}
              data-testid="call-verdict-confidence"
            >
              {confidence().charAt(0).toUpperCase() + confidence().slice(1)} confidence
              {props.verdict.confidenceTurns?.length
                ? ` · turns ${props.verdict.confidenceTurns.join(', ')}`
                : ''}
            </span>
          )}
        </Show>
        <Show when={VERDICT_DECIDED[props.verdict.state]}>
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
            The verdict could not be written{props.verdict.error ? `: ${props.verdict.error}` : '.'}
          </p>
        }
      >
        <Show
          when={editing()}
          fallback={
            <p class="whitespace-pre-wrap text-primary" data-testid="call-verdict-text">
              {props.verdict.text}
            </p>
          }
        >
          <textarea
            class="input min-h-24 w-full"
            aria-label="The verdict's text"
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
      <Show when={props.verdict.state === 'to_confirm'}>
        <div class="flex flex-wrap gap-2">
          <button
            type="button"
            class={`${button} bg-brand text-white`}
            disabled={busy()}
            onClick={() => void answer('confirm', editing() ? draft() : undefined)}
            data-testid="call-verdict-confirm"
          >
            Confirm
          </button>
          <Show when={!editing()}>
            <button
              type="button"
              class={`${button} border border-default text-primary`}
              disabled={busy()}
              onClick={() => {
                setDraft(props.verdict.text ?? '');
                setEditing(true);
              }}
              data-testid="call-verdict-edit"
            >
              Edit
            </button>
          </Show>
          <button
            type="button"
            class={`${button} border border-default text-primary`}
            disabled={busy()}
            onClick={() => void answer('discard')}
            data-testid="call-verdict-discard"
          >
            Discard
          </button>
        </div>
      </Show>
    </article>
  );
}

export function CallPanel(props: CallPanelProps): JSX.Element {
  const microphone = () => props.microphone ?? 'live';
  return (
    <section
      class="flex h-full min-h-0 flex-col gap-3 overflow-y-auto bg-surface-page p-3"
      aria-label={`Call: ${props.vm.title}`}
      data-testid="call-panel"
      // Back collapses the panel into the call bar; it never hangs up and
      // never confirms (WCALL-AREQ10).
      onKeyDown={event => {
        // The arrows move the focus between the panel's controls.
        if (moveFocusByArrow(event, event.currentTarget)) return;
        if (event.defaultPrevented || !isBackKey(event) || !props.onCollapse) return;
        event.preventDefault();
        props.onCollapse();
      }}
    >
      <header class="flex flex-wrap items-center gap-2">
        <div class="min-w-0 flex-1">
          <h2 class="truncate text-sm font-semibold text-primary">{props.vm.title}</h2>
          <p class="text-xs text-secondary" aria-live="polite" data-testid="call-state">
            {callStateLabel(props.vm.state())} · {formatElapsed(props.vm.elapsedSecs())}
          </p>
        </div>
        <MicrophoneState state={microphone()} />
        <Show when={props.onCollapse}>
          {collapse => (
            <button
              type="button"
              class={`${button} border border-default text-primary`}
              onClick={() => collapse()()}
              data-testid="call-collapse"
            >
              Collapse
            </button>
          )}
        </Show>
        <HangUpButton vm={props.vm} />
      </header>

      <Show when={props.activation}>
        {activation => <ActivationControls activation={activation()} />}
      </Show>

      <Show when={props.vm.hangUpError()}>
        {message => (
          <p class="text-xs text-status-error" role="alert" data-testid="call-hang-up-error">
            Could not hang up: {message()}
          </p>
        )}
      </Show>
      <Show when={props.vm.endedReason()}>
        {reason => (
          <p class="text-xs text-secondary" data-testid="call-ended">
            {endedReasonText(reason())}
          </p>
        )}
      </Show>
      <Show when={props.vm.endedReason() !== undefined}>
        <VerdictReview vm={props.vm} />
      </Show>

      <Show when={props.brief}>
        {brief => (
          <section data-testid="call-brief">
            <h3 class="text-[11px] font-semibold uppercase tracking-wide text-secondary">Brief</h3>
            <p class="whitespace-pre-line text-[13px] text-primary">{brief()}</p>
            <Show when={(props.facts ?? []).length > 0}>
              <details class="mt-1 text-[13px]" data-testid="call-facts">
                <summary class="cursor-pointer text-secondary">Facts</summary>
                <ul class="list-disc pl-5 text-primary">
                  <For each={props.facts}>{fact => <li>{fact}</li>}</For>
                </ul>
              </details>
            </Show>
          </section>
        )}
      </Show>

      <section data-testid="call-transcript">
        <h3 class="text-[11px] font-semibold uppercase tracking-wide text-secondary">
          Conversation
        </h3>
        <ol class="space-y-1 text-[13px]">
          <For each={props.vm.transcript()}>
            {line => (
              <li data-role={line.role} data-testid="call-transcript-line">
                <span class="font-medium text-secondary">
                  {line.role === 'user' ? 'You' : 'Agent Harbor'}:{' '}
                </span>
                <span class="text-primary">{line.text}</span>
                <Show when={line.interrupted}>
                  <span class="text-xs text-muted"> (interrupted)</span>
                </Show>
              </li>
            )}
          </For>
        </ol>
      </section>

      <Show when={props.vm.assistant().length > 0}>
        <section data-testid="call-assistant">
          <h3 class="text-[11px] font-semibold uppercase tracking-wide text-secondary">
            Looked up during the call
          </h3>
          <ol class="space-y-2 text-[13px]">
            <For each={props.vm.assistant()}>
              {row => (
                <li data-state={row.state} data-testid="call-assistant-row">
                  <Show when={row.question}>
                    <p class="text-secondary">{row.question}</p>
                  </Show>
                  <p class="text-xs text-muted">{assistantOutcome(row)}</p>
                  <Show when={row.text}>
                    <p class="text-primary">{row.text}</p>
                  </Show>
                </li>
              )}
            </For>
          </ol>
        </section>
      </Show>

      <Show when={props.vm.readbacks().length > 0 || props.vm.decisions().length > 0}>
        <section data-testid="call-decisions">
          <h3 class="text-[11px] font-semibold uppercase tracking-wide text-secondary">
            Decisions
          </h3>
          <ul class="space-y-1 text-[13px]">
            <For
              each={props.vm
                .readbacks()
                .filter(
                  readback =>
                    !props.vm
                      .decisions()
                      .some(d => d.turn === readback.turn && d.text === readback.text),
                )}
            >
              {readback => (
                <li class="text-secondary" data-testid="call-readback">
                  Read back: {readback.text}
                </li>
              )}
            </For>
            <For each={props.vm.decisions()}>
              {decision => (
                <li class="text-primary" data-testid="call-decision">
                  ✓ {decision.text}
                </li>
              )}
            </For>
          </ul>
        </section>
      </Show>

      <Show when={props.showTimings && props.vm.timings().length > 0}>
        <section data-testid="call-timings">
          <h3 class="text-[11px] font-semibold uppercase tracking-wide text-secondary">Timings</h3>
          <ul class="text-xs text-muted">
            <For each={props.vm.timings()}>
              {timing => (
                <li>
                  Turn {timing.turn}, {timing.what.replace('_', ' ')}: {timing.secs.toFixed(2)} s
                  {timing.prepared === undefined
                    ? ''
                    : timing.prepared
                      ? ' (prepared)'
                      : ' (not prepared)'}
                </li>
              )}
            </For>
          </ul>
        </section>
      </Show>
    </section>
  );
}

export interface CallBarProps {
  vm: CallVM;
  microphone?: CallMicrophoneState | undefined;
  /** Reopens the call panel. */
  onOpen: () => void;
  /**
   * Mutes or unmutes: the compact bar's microphone button. Absent (no media
   * here): the compact bar shows no button.
   */
  onToggleMute?: (() => void) | undefined;
}

/**
 * The call bar: the panel collapsed into one row of the shell's bottom band
 * (WCALL-AREQ4). It has two forms, marked for the band to choose between:
 * `data-call-bar-full` parts (the title, the microphone indicator, the time)
 * show in the full bar, and the `data-call-bar-compact` microphone button,
 * hidden by default, replaces the indicator in the compact form the phone's
 * band shows above the on-screen keyboard (WUI-PHONE-AREQ1): the state, the
 * microphone as a mute toggle, Open call, and Hang up last. `data-call-live`
 * marks a call that hasn't ended, which is the only bar the keyboard spares.
 */
export function CallBar(props: CallBarProps): JSX.Element {
  const microphone = (): CallMicrophoneState => props.microphone ?? 'live';
  return (
    <div
      class="flex h-9 items-center gap-3 border-t border-default bg-surface-popup px-3 text-[13px]"
      role="region"
      aria-label={`Call: ${props.vm.title}`}
      // The arrows move the focus between the bar's controls (WCALL-AREQ10).
      onKeyDown={event => void moveFocusByArrow(event, event.currentTarget)}
      data-testid="call-bar"
      data-call-live={props.vm.endedReason() === undefined ? '' : undefined}
    >
      <span class="min-w-0 flex-1 truncate font-medium text-primary" data-call-bar-full>
        {props.vm.title}
      </span>
      <span class="text-xs text-secondary" data-testid="call-bar-state">
        {callStateLabel(props.vm.state())}
      </span>
      <span class="contents" data-call-bar-full>
        <MicrophoneState state={microphone()} />
      </span>
      <Show when={props.onToggleMute}>
        {toggle => (
          <button
            type="button"
            class={`${button} hidden h-7 border border-default text-primary`}
            aria-label="Mute the microphone"
            aria-pressed={microphone() === 'muted'}
            onClick={() => toggle()()}
            data-testid="call-bar-mute"
            data-call-bar-compact
          >
            {microphone() === 'muted' ? 'Muted' : 'Mic on'}
          </button>
        )}
      </Show>
      <span
        class="text-xs tabular-nums text-secondary"
        data-testid="call-bar-elapsed"
        data-call-bar-full
      >
        {formatElapsed(props.vm.elapsedSecs())}
      </span>
      <button
        type="button"
        class={`${button} h-7 border border-default text-primary`}
        onClick={() => props.onOpen()}
        data-testid="call-bar-open"
      >
        Open call
      </button>
      <HangUpButton vm={props.vm} />
    </div>
  );
}
