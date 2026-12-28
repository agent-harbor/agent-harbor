/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/calls/{id}`, one call's page (specs/WebUI-PRD.md WCALL-AREQ7), where
 * `{id}` is its ring's id. It follows the call:
 *
 * - while it rings here: the ring, from the shell's rings (`ringing`);
 * - once this tab answered it: the call, from the shell's ViewModel of it
 *   (`here`; large-screen mode with `?display=large`, WCALL-AREQ9);
 * - answered on another device: its record, read again every few seconds,
 *   which the hub rewrites on each turn; this device has no audio (`elsewhere`);
 * - afterwards: its record (`ended`), whose verdict to confirm is answered
 *   here through the call it names, as long as the hub keeps that call.
 *
 * Opened from a ring's system notification (`?answer=1`, WCALL-AREQ3), the
 * page counts as the Answer: the click is the user's action, so it answers the
 * ring once, through the shell's rings, which ask for the microphone first and
 * answer only once it is granted. A denied microphone leaves the ring ringing
 * with its blocked notice; a ring that no longer rings here is left as it is,
 * and the page says why ({@link AnswerOnOpenNote}).
 *
 * The page never opens a ring stream or a call's event stream of its own: it
 * reads the shell's ({@link ShellCalls}), so an answer from here is the
 * shell's answer, and the shell's call bar and panel take the call.
 */

import { createEffect, createSignal, onCleanup, type Accessor } from 'solid-js';

import type { VoiceCallRecord } from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { ShellCalls } from '../../components/calls/shell-calls';
import type { CallVerdictAction, CallVM } from '../../lib/voice/calls/call';
import { stillRinging, type LaterChoice, type ShownRing } from '../../lib/voice/calls/rings';

export interface CallPageServices {
  /** The shell's calls; `undefined` outside a shell with calls. */
  shell: ShellCalls | undefined;
  records: { list(): Promise<VoiceCallRecord[]> };
  /** Answers verdict `n` of call `callId` (API.md `POST /voice/calls/{callId}/verdicts/{n}`). */
  verdicts: {
    answer(callId: string, n: number, action: CallVerdictAction, text?: string): Promise<void>;
  };
  /** How often a call that is not over is read again, in ms. */
  pollMs: number;
}

export interface CallPageOptions {
  id: Accessor<string>;
  /** `?display=`: `large` shows the call in large-screen mode. */
  display: Accessor<string | undefined>;
  /** `?answer=1`: the page was opened to answer (WCALL-AREQ3). Default: no. */
  answerOnOpen?: Accessor<boolean> | undefined;
  /**
   * Called once the page has acted on `answerOnOpen`, answering or not, so
   * the route can drop `?answer=1` and a later visit does not answer again.
   */
  onAnswerOnOpenDone?: (() => void) | undefined;
}

/**
 * Why a page opened to answer did not: the call was answered on another
 * device, or it is over. (A ring that is missing shows the page's own notice.)
 */
export type AnswerOnOpenNote = 'answered_elsewhere' | 'ended';

export type CallPageState =
  | 'loading'
  | 'error'
  | 'missing'
  | 'ringing'
  | 'here'
  | 'elsewhere'
  | 'ended';

export function createCallPageVM(services: CallPageServices, opts: CallPageOptions) {
  const [record, setRecord] = createSignal<VoiceCallRecord | undefined>();
  const [loaded, setLoaded] = createSignal(false);
  const [failed, setFailed] = createSignal(false);

  const read = () =>
    services.records.list().then(
      list => {
        setRecord(list.find(r => r.recordId === opts.id()));
        setLoaded(true);
        setFailed(false);
      },
      () => setFailed(true),
    );
  void read();
  // A call that is not over changes: its record is read again until it ends.
  const timer = setInterval(() => {
    if (!record()?.endedAt) void read();
  }, services.pollMs);
  onCleanup(() => clearInterval(timer));

  const ringing = (): ShownRing | undefined =>
    services.shell?.rings
      .shown()
      .find(shown => shown.ring.ringId === opts.id() && stillRinging(shown));
  const here = (): CallVM | undefined =>
    services.shell?.answered()?.ring.ringId === opts.id() ? services.shell.call() : undefined;

  const state = (): CallPageState => {
    if (ringing()) return 'ringing';
    if (here()) return 'here';
    const current = record();
    if (current) return current.outcome === 'answered' && !current.endedAt ? 'elsewhere' : 'ended';
    if (failed() && !loaded()) return 'error';
    return loaded() ? 'missing' : 'loading';
  };

  // ?answer=1: answer once, as soon as the page knows whether the ring still
  // rings here. The rings come from the shell at once; the record needs a
  // read, so a ring that is gone is judged only once the record is loaded.
  const [answerNote, setAnswerNote] = createSignal<AnswerOnOpenNote | undefined>();
  let answerOnOpenDone = false;
  createEffect(() => {
    if (answerOnOpenDone || !opts.answerOnOpen?.()) return;
    const current = state();
    if (current === 'loading') return;
    answerOnOpenDone = true;
    if (current === 'ringing') void services.shell?.rings.answer(opts.id());
    else if (current === 'elsewhere') setAnswerNote('answered_elsewhere');
    else if (current === 'ended') setAnswerNote('ended');
    opts.onAnswerOnOpenDone?.();
  });

  const [verdictBusy, setVerdictBusy] = createSignal<number | undefined>();
  const [verdictError, setVerdictError] = createSignal<string | undefined>();
  /** Answers the record's verdict `n`, then reads the record again for its new state. */
  const answerVerdict = async (n: number, action: CallVerdictAction, text?: string) => {
    const callId = record()?.callId;
    if (!callId || verdictBusy() !== undefined) return;
    setVerdictBusy(n);
    setVerdictError(undefined);
    try {
      await services.verdicts.answer(callId, n, action, text);
      await read();
    } catch (error) {
      setVerdictError(error instanceof Error ? error.message : String(error));
    } finally {
      setVerdictBusy(undefined);
    }
  };

  const rings = () => services.shell?.rings;
  return {
    state,
    ringing,
    here,
    record,
    large: () => opts.display() === 'large',
    secureContext: () => rings()?.secureContext ?? false,
    title: () =>
      ringing()?.ring.title ?? here()?.title ?? record()?.title ?? format(t({ ctx: 'noun' })`Call`),
    answer: () => void rings()?.answer(opts.id()),
    decline: () => void rings()?.decline(opts.id()),
    later: (choice: LaterChoice) => void rings()?.later(opts.id(), choice),
    textMe: () => void rings()?.textMe(opts.id()),
    retry: () => void read(),
    answerNote,
    answerVerdict,
    verdictBusy,
    verdictError,
  };
}

export type CallPageVM = ReturnType<typeof createCallPageVM>;
