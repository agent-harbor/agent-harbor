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
 * Opened from a ring's system notification (WCALL-AREQ3; the route reads the
 * mark from the history state, never the URL: lib/voice/calls/answer-on-open.ts),
 * the page counts as the Answer: the click is the user's action, so it answers
 * the ring once, through the shell's rings, which ask for the microphone first
 * and answer only once it is granted. A denied microphone leaves the ring
 * ringing with its blocked notice. A ring that no longer rings here is left as
 * it is, and so is one another device answers while this answer is on its way;
 * either way the page says why ({@link AnswerOnOpenNote}).
 *
 * The route keeps one page as `{id}` changes, so everything the page knows
 * about a call (its record, whether the answer-on-open was acted on, its note and
 * a verdict's error) belongs to that id: it starts over when the id changes,
 * and a read that returns for an earlier id is dropped.
 *
 * The page never opens a ring stream or a call's event stream of its own: it
 * reads the shell's ({@link ShellCalls}), so an answer from here is the
 * shell's answer, and the shell's call bar and panel take the call.
 */

import { createComputed, createEffect, createSignal, on, onCleanup, type Accessor } from 'solid-js';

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
  /** The page was opened to answer (WCALL-AREQ3). Default: no. */
  answerOnOpen?: Accessor<boolean> | undefined;
  /**
   * Called once the page has acted on `answerOnOpen`, answering or not, so
   * the route can clear the mark and a later visit does not answer again.
   */
  onAnswerOnOpenDone?: (() => void) | undefined;
}

/**
 * Why a page opened to answer did not: the call was answered on another
 * device (before the page opened, or while its answer was on its way), or it
 * is over. (A ring that is missing shows the page's own notice.)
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
  const [answerNote, setAnswerNote] = createSignal<AnswerOnOpenNote | undefined>();
  const [verdictBusy, setVerdictBusy] = createSignal<number | undefined>();
  const [verdictError, setVerdictError] = createSignal<string | undefined>();
  /** The id whose answer-on-open the page has acted on, until its mark is cleared. */
  let answerOnOpenFor: string | undefined;

  /** Reads the records for the current id; a result for an earlier id is dropped. */
  const read = () => {
    const id = opts.id();
    return services.records.list().then(
      list => {
        if (id !== opts.id()) return;
        setRecord(list.find(r => r.recordId === id));
        setLoaded(true);
        setFailed(false);
      },
      () => {
        if (id === opts.id()) setFailed(true);
      },
    );
  };
  // Per-call state starts over for each id, before anything renders it, and
  // the new call's record is read. This also makes the first read.
  createComputed(
    on(opts.id, () => {
      setRecord(undefined);
      setLoaded(false);
      setFailed(false);
      setAnswerNote(undefined);
      setVerdictBusy(undefined);
      setVerdictError(undefined);
      answerOnOpenFor = undefined;
      void read();
    }),
  );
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

  // Answer-on-open: answer once per mark, as soon as the page knows whether the
  // ring still rings here. The rings come from the shell at once; the record
  // needs a read, so a ring that is gone is judged only once the record is
  // loaded. Acting on it, answered or not, consumes it: the route clears the mark.
  createEffect(() => {
    const id = opts.id();
    if (!opts.answerOnOpen?.()) {
      // The mark is cleared: a later one, from another click, is acted on again.
      answerOnOpenFor = undefined;
      return;
    }
    if (answerOnOpenFor === id) return;
    const current = state();
    if (current === 'loading') return;
    answerOnOpenFor = id;
    if (current === 'ringing') void answerOnOpen(id);
    else if (current === 'elsewhere') setAnswerNote('answered_elsewhere');
    else if (current === 'ended') setAnswerNote('ended');
    opts.onAnswerOnOpenDone?.();
  });

  /**
   * Answers ring `id` for the answer-on-open. When another device wins the
   * race, the shell's rings leave the ring with its notice (rings.ts
   * `settle`), which the page names too, as for a ring gone before it opened.
   * The ring no longer rings here then, so the page shows the call's record:
   * it reads it again at once rather than at the next poll, since the one it
   * read on opening was written while the ring still rang (no outcome yet).
   */
  const answerOnOpen = async (id: string) => {
    const rings = services.shell?.rings;
    if (!rings) return;
    await rings.answer(id);
    if (id !== opts.id()) return;
    const left = rings.shown().find(shown => shown.ring.ringId === id);
    const notice = left?.notice;
    if (notice?.kind === 'answered_elsewhere') setAnswerNote('answered_elsewhere');
    else if (notice?.kind === 'missed') setAnswerNote('ended');
    // Gone with no notice: declined on another device, which the record says.
    if (notice || !left) await read();
  };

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
