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
 *
 * While the call lasts, **Show on…** (WCALL-AREQ9) lists the user's other open
 * screens, read when it opens, and sends the call to the one chosen; Back
 * closes the list without collapsing the panel.
 */

import { For, Show, createSignal, type JSX } from 'solid-js';

import { format, t, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';
import { formatDecimal } from '~/lib/voice/number-format';

import {
  callItemLabel,
  callStateLabel,
  endedReasonText,
  formatElapsed,
  type CallAssistantRow,
  type CallTiming,
  type CallVM,
} from '../../lib/voice/calls/call';
import {
  CALL_ACTIVATION_MODES,
  type CallActivation,
  type CallActivationMode,
} from '../../lib/voice/calls/activation';
import { isBackKey, moveFocusByArrow } from '~/lib/voice/calls/keys';
import type { ShowOnTarget } from '~/lib/voice/calls/show-on';

import { VerdictCard, orderVerdicts } from './VerdictCard';

/** The microphone as the call panel shows it: always visible (WCALL-AREQ4). */
export type CallMicrophoneState = 'live' | 'muted' | 'unavailable';

export const MICROPHONE_LABEL: Record<CallMicrophoneState, Msg> = {
  live: t`Microphone on`,
  muted: t`Microphone muted`,
  unavailable: t`No microphone`,
};

const button =
  'inline-flex h-8 items-center gap-1.5 rounded-md px-3 text-[13px] font-semibold focus-ring disabled:cursor-not-allowed disabled:opacity-50';

/** What the assistant's row says about its outcome. */
function assistantOutcome(row: CallAssistantRow): Msg {
  // The time the assistant took, in seconds with one decimal, when the hub sent it.
  const secs = row.secs === undefined ? undefined : formatDecimal(row.secs, 1);
  switch (row.state) {
    case 'asked':
      return t`Looking…`;
    case 'finding':
      return secs === undefined
        ? t({ ctx: 'call assistant outcome' })`Found`
        : t({ comment: 'secs: seconds the lookup took' })`Found (${secs} s)`;
    case 'reported':
      return secs === undefined
        ? t`Told the call`
        : t({ comment: 'secs: seconds the lookup took' })`Told the call (${secs} s)`;
    case 'nothing':
      return secs === undefined
        ? t`Nothing found`
        : t({ comment: 'secs: seconds the lookup took' })`Nothing found (${secs} s)`;
    case 'dropped':
      return secs === undefined
        ? t`Dropped: the conversation moved on`
        : t({
            comment: 'secs: seconds the lookup took',
          })`Dropped: the conversation moved on (${secs} s)`;
    case 'failed':
      return secs === undefined
        ? t({ ctx: 'call assistant outcome' })`Failed`
        : t({ comment: 'secs: seconds the lookup took' })`Failed (${secs} s)`;
  }
}

/** One timing row: the turn, the hub's measure name (data), the seconds, and whether prepared. */
function timingLine(timing: CallTiming): Msg {
  const turn = timing.turn;
  // The hub's measure identifier (`first_audio`), shown as data.
  const what = timing.what.replace('_', ' ');
  const secs = formatDecimal(timing.secs, 2);
  if (timing.prepared === undefined)
    return t({
      comment: 'what is the hub measure name, e.g. first audio',
    })`Turn ${turn}, ${what}: ${secs} s`;
  return timing.prepared
    ? t({
        comment: 'what is the hub measure name, e.g. first audio',
      })`Turn ${turn}, ${what}: ${secs} s (prepared)`
    : t({
        comment: 'what is the hub measure name, e.g. first audio',
      })`Turn ${turn}, ${what}: ${secs} s (not prepared)`;
}

/** The accessible name of the panel and the bar: the call's title. */
function callRegionLabel(vm: CallVM): string {
  const title = vm.title;
  return format(t({ comment: 'title is the call title the agent wrote' })`Call: ${title}`);
}

function couldNotAnswerVerdict(message: string): Msg {
  return t({ comment: 'message is the server error' })`Could not answer the verdict: ${message}`;
}

function couldNotHangUp(message: string): Msg {
  return t({ comment: 'message is the server error' })`Could not hang up: ${message}`;
}

function showingOn(label: string): Msg {
  return t({ comment: 'label is the name of the screen the call is sent to' })`Showing on ${label}`;
}

function sendingTo(label: string): Msg {
  return t({
    comment: 'label is the name of the screen the call is being sent to',
  })`Showing on ${label}…`;
}

function couldNotShowOn(label: string, message: string): Msg {
  return t({
    comment: 'label is the screen the call was sent to; message is the server error',
  })`Could not show it on ${label}: ${message}`;
}

function couldNotListScreens(message: string): Msg {
  return t({ comment: 'message is the server error' })`Could not list your screens: ${message}`;
}

function readBackLine(text: string): Msg {
  return t({ comment: 'text is what the talker read back to the user' })`Read back: ${text}`;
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
      {format(t`Hang up`)}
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
      {format(MICROPHONE_LABEL[props.state])}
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
  /** Show on… for this call (WCALL-AREQ9); absent: none (the call is over, or no hub). */
  showOn?: CallShowOn | undefined;
}

/** Show on… for one call: the surfaces to offer, and sending the call to one. */
export interface CallShowOn {
  /** The user's other open screens, read each time Show on… opens. */
  targets: () => Promise<ShowOnTarget[]>;
  /** Shows the call on surface `surfaceId`; rejects when the hub refuses. */
  show: (surfaceId: string) => Promise<void>;
}

/** The activation mode's choice, and in click- or hold-to-talk the Talk control (WCALL-AREQ4). */
function ActivationControls(props: { activation: CallActivation }): JSX.Element {
  const a = () => props.activation;
  return (
    <div class="flex flex-wrap items-center gap-2" data-testid="call-activation">
      <label class="text-xs text-secondary">
        {format(t({ ctx: 'activation mode label' })`Microphone:`)}{' '}
        <select
          class="rounded-md border border-default bg-surface-page px-1 text-xs text-primary"
          value={a().mode()}
          onChange={event => a().setMode(event.currentTarget.value as CallActivationMode)}
          data-testid="call-activation-mode"
        >
          <For each={CALL_ACTIVATION_MODES}>
            {choice => <option value={choice.mode}>{format(choice.label)}</option>}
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
          {a().mode() === 'hold'
            ? format(t`Hold to talk`)
            : a().talking()
              ? format(t`Stop talking`)
              : format(t({ ctx: 'verb' })`Talk`)}
        </button>
      </Show>
    </div>
  );
}

/** An error's message, as the server or the browser gave it. */
function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * Show on… (WCALL-AREQ9): a button that opens the list of the user's other
 * open screens, read from the hub as it opens, and the call sent to the one
 * chosen. "No other screen is open" when there is none. Back closes the list
 * and returns the focus to the button; it does not collapse the panel.
 */
function ShowOnControl(props: { showOn: CallShowOn }): JSX.Element {
  type Listing =
    | { state: 'reading' }
    | { state: 'read'; targets: ShowOnTarget[] }
    | { state: 'failed'; error: string };
  const [listing, setListing] = createSignal<Listing | undefined>(undefined);
  const [status, setStatus] = createSignal<{ text: Msg; failed: boolean } | undefined>();
  let opener: HTMLButtonElement | undefined;
  // Each opening reads the list again; a reply to an earlier one is ignored.
  let reading = 0;
  const open = () => {
    const mine = ++reading;
    setListing({ state: 'reading' });
    props.showOn.targets().then(
      targets => mine === reading && setListing({ state: 'read', targets }),
      (error: unknown) =>
        mine === reading && setListing({ state: 'failed', error: errorText(error) }),
    );
  };
  const targets = () => {
    const current = listing();
    return current?.state === 'read' ? current.targets : undefined;
  };
  const failure = () => {
    const current = listing();
    return current?.state === 'failed' ? current.error : undefined;
  };
  const close = () => {
    reading++;
    setListing(undefined);
  };
  const choose = (target: ShowOnTarget) => {
    close();
    opener?.focus();
    setStatus({ text: sendingTo(target.label), failed: false });
    props.showOn.show(target.id).then(
      () => setStatus({ text: showingOn(target.label), failed: false }),
      (error: unknown) =>
        setStatus({ text: couldNotShowOn(target.label, errorText(error)), failed: true }),
    );
  };
  return (
    <div class="space-y-1" data-testid="call-show-on-control">
      <button
        type="button"
        ref={el => (opener = el)}
        class={`${button} border border-default text-primary`}
        aria-expanded={listing() !== undefined}
        onClick={() => (listing() ? close() : open())}
        data-testid="call-show-on"
      >
        {format(t`Show on…`)}
      </button>
      <Show when={listing()}>
        <div
          role="group"
          aria-label={format(t({ ctx: 'group of screens to show the call on' })`Show on`)}
          class="flex flex-wrap gap-2"
          data-testid="call-show-on-list"
          onKeyDown={event => {
            if (!isBackKey(event)) return;
            event.preventDefault();
            close();
            opener?.focus();
          }}
        >
          <Show when={listing()?.state === 'reading'}>
            <p class="text-xs text-secondary" aria-live="polite">
              {format(t`Looking for your screens…`)}
            </p>
          </Show>
          <Show when={failure()}>
            {error => (
              <p class="text-xs text-status-error" role="alert" data-testid="call-show-on-error">
                {format(couldNotListScreens(error()))}
              </p>
            )}
          </Show>
          <Show when={targets()}>
            {read => (
              <Show
                when={read().length > 0}
                fallback={
                  <p class="text-xs text-secondary" data-testid="call-show-on-empty">
                    {format(t`No other screen is open`)}
                  </p>
                }
              >
                <For each={read()}>
                  {target => (
                    <button
                      type="button"
                      class={`${button} border border-default text-primary`}
                      onClick={() => choose(target)}
                      data-testid="call-show-on-target"
                      dir="auto"
                    >
                      {target.label}
                    </button>
                  )}
                </For>
              </Show>
            )}
          </Show>
        </div>
      </Show>
      <Show when={status()}>
        {current => (
          <p
            class={`text-xs ${current().failed ? 'text-status-error' : 'text-secondary'}`}
            role={current().failed ? 'alert' : 'status'}
            data-testid="call-show-on-status"
          >
            {format(current().text)}
          </p>
        )}
      </Show>
    </div>
  );
}

/** The call panel (WCALL-AREQ4). */
/** A verdict's words for its state, once it is decided (WCALL-AREQ5). */
/**
 * After the call: "Writing the verdict…", then each verdict with Confirm,
 * Edit and Discard while it waits (specs/WebUI-PRD.md WCALL-AREQ5), in the
 * card a call's page shows too. Confirm hands the decision to the Manager,
 * Edit confirms an edited text, Discard keeps the record and relays nothing;
 * a delegated decision shows as recorded, without Confirm.
 */
function VerdictReview(props: { vm: CallVM }): JSX.Element {
  return (
    <section class="space-y-2" data-testid="call-verdicts">
      <h3 class="text-[11px] font-semibold uppercase tracking-wide text-secondary">
        {format(t({ ctx: 'call heading' })`Verdict`)}
      </h3>
      <Show
        when={props.vm.verdicts().length > 0}
        fallback={
          <p class="text-xs text-secondary" aria-live="polite" data-testid="call-verdict-writing">
            {format(t`Writing the verdict…`)}
          </p>
        }
      >
        <For each={orderVerdicts(props.vm.verdicts())}>
          {verdict => (
            <VerdictCard
              verdict={verdict}
              many={props.vm.verdicts().length > 1}
              under={3}
              busy={props.vm.verdictBusy() !== undefined}
              onAnswer={(n, action, text) => props.vm.answerVerdict(n, action, text)}
            />
          )}
        </For>
      </Show>
      <Show when={props.vm.verdictError()}>
        {message => (
          <p class="text-xs text-status-error" role="alert" data-testid="call-verdict-error">
            {format(couldNotAnswerVerdict(message()))}
          </p>
        )}
      </Show>
    </section>
  );
}

export function CallPanel(props: CallPanelProps): JSX.Element {
  const microphone = () => props.microphone ?? 'live';
  return (
    <section
      class="flex h-full min-h-0 flex-col gap-3 overflow-y-auto bg-surface-page p-3"
      aria-label={callRegionLabel(props.vm)}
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
          <h2 class="truncate text-sm font-semibold text-primary" dir="auto">
            {props.vm.title}
          </h2>
          {/* An inbox voice mode call names the item it is on (WCALL-AREQ6). */}
          <Show when={props.vm.item()}>
            {item => (
              <p class="truncate text-xs text-primary" dir="auto" data-testid="call-item">
                {callItemLabel(item())}
              </p>
            )}
          </Show>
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
              {format(t`Collapse`)}
            </button>
          )}
        </Show>
        <HangUpButton vm={props.vm} />
      </header>

      <Show when={props.activation}>
        {activation => <ActivationControls activation={activation()} />}
      </Show>
      <Show when={props.showOn}>{showOn => <ShowOnControl showOn={showOn()} />}</Show>

      <Show when={props.vm.hangUpError()}>
        {message => (
          <p class="text-xs text-status-error" role="alert" data-testid="call-hang-up-error">
            {format(couldNotHangUp(message()))}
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
            <h3 class="text-[11px] font-semibold uppercase tracking-wide text-secondary">
              {format(t({ ctx: 'call heading' })`Brief`)}
            </h3>
            <p class="whitespace-pre-line text-[13px] text-primary" dir="auto">
              {brief()}
            </p>
            <Show when={(props.facts ?? []).length > 0}>
              <details class="mt-1 text-[13px]" data-testid="call-facts">
                <summary class="cursor-pointer text-secondary">{format(t`Facts`)}</summary>
                <ul class="list-disc ps-5 text-primary">
                  <For each={props.facts}>{fact => <li dir="auto">{fact}</li>}</For>
                </ul>
              </details>
            </Show>
          </section>
        )}
      </Show>

      <section data-testid="call-transcript">
        <h3 class="text-[11px] font-semibold uppercase tracking-wide text-secondary">
          {format(t({ ctx: 'call heading' })`Conversation`)}
        </h3>
        <ol class="space-y-1 text-[13px]">
          <For each={props.vm.transcript()}>
            {line => (
              <li data-role={line.role} data-testid="call-transcript-line">
                <span class="font-medium text-secondary">
                  {line.role === 'user'
                    ? format(t({ ctx: 'transcript speaker' })`You:`)
                    : `${format(verbatim('Agent Harbor'))}:`}{' '}
                </span>
                <span class="text-primary" dir="auto">
                  {line.text}
                </span>
                <Show when={line.interrupted}>
                  <span class="text-xs text-muted"> {format(t`(interrupted)`)}</span>
                </Show>
              </li>
            )}
          </For>
        </ol>
      </section>

      <Show when={props.vm.assistant().length > 0}>
        <section data-testid="call-assistant">
          <h3 class="text-[11px] font-semibold uppercase tracking-wide text-secondary">
            {format(t`Looked up during the call`)}
          </h3>
          <ol class="space-y-2 text-[13px]">
            <For each={props.vm.assistant()}>
              {row => (
                <li data-state={row.state} data-testid="call-assistant-row">
                  <Show when={row.question}>
                    <p class="text-secondary" dir="auto">
                      {row.question}
                    </p>
                  </Show>
                  <p class="text-xs text-muted">{format(assistantOutcome(row))}</p>
                  <Show when={row.text}>
                    <p class="text-primary" dir="auto">
                      {row.text}
                    </p>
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
            {format(t({ ctx: 'call heading' })`Decisions`)}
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
                <li class="text-secondary" data-testid="call-readback" dir="auto">
                  {format(readBackLine(readback.text))}
                </li>
              )}
            </For>
            <For each={props.vm.decisions()}>
              {decision => (
                <li class="text-primary" data-testid="call-decision" dir="auto">
                  ✓ {decision.text}
                </li>
              )}
            </For>
          </ul>
        </section>
      </Show>

      <Show when={props.showTimings && props.vm.timings().length > 0}>
        <section data-testid="call-timings">
          <h3 class="text-[11px] font-semibold uppercase tracking-wide text-secondary">
            {format(t({ ctx: 'call heading' })`Timings`)}
          </h3>
          <ul class="text-xs text-muted">
            <For each={props.vm.timings()}>{timing => <li>{format(timingLine(timing))}</li>}</For>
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
      aria-label={callRegionLabel(props.vm)}
      // The arrows move the focus between the bar's controls (WCALL-AREQ10).
      onKeyDown={event => void moveFocusByArrow(event, event.currentTarget)}
      data-testid="call-bar"
      data-call-live={props.vm.endedReason() === undefined ? '' : undefined}
    >
      <span class="min-w-0 flex-1 truncate font-medium text-primary" dir="auto" data-call-bar-full>
        {props.vm.title}
        <Show when={props.vm.item()}>
          {item => (
            <span class="ms-2 font-normal text-secondary" data-testid="call-bar-item">
              {callItemLabel(item())}
            </span>
          )}
        </Show>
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
            aria-label={format(t`Mute the microphone`)}
            aria-pressed={microphone() === 'muted'}
            onClick={() => toggle()()}
            data-testid="call-bar-mute"
            data-call-bar-compact
          >
            {microphone() === 'muted' ? format(t`Muted`) : format(t`Mic on`)}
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
        {format(t`Open call`)}
      </button>
      <HangUpButton vm={props.vm} />
    </div>
  );
}
