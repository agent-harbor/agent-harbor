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
 * - afterwards: its record (`ended`).
 *
 * The page never opens a ring stream or a call's event stream of its own: it
 * reads the shell's ({@link ShellCalls}), so an answer from here is the
 * shell's answer, and the shell's call bar and panel take the call.
 */

import { createSignal, onCleanup, type Accessor } from 'solid-js';

import type { VoiceCallRecord } from '@agent-harbor/rest-client';

import type { ShellCalls } from '../../components/calls/shell-calls';
import type { CallVM } from '../../lib/voice/calls/call';
import { stillRinging, type LaterChoice, type ShownRing } from '../../lib/voice/calls/rings';

export interface CallPageServices {
  /** The shell's calls; `undefined` outside a shell with calls. */
  shell: ShellCalls | undefined;
  records: { list(): Promise<VoiceCallRecord[]> };
  /** How often a call that is not over is read again, in ms. */
  pollMs: number;
}

export interface CallPageOptions {
  id: Accessor<string>;
  /** `?display=`: `large` shows the call in large-screen mode. */
  display: Accessor<string | undefined>;
}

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

  const rings = () => services.shell?.rings;
  return {
    state,
    ringing,
    here,
    record,
    large: () => opts.display() === 'large',
    secureContext: () => rings()?.secureContext ?? false,
    title: () => ringing()?.ring.title ?? here()?.title ?? record()?.title ?? 'Call',
    answer: () => void rings()?.answer(opts.id()),
    decline: () => void rings()?.decline(opts.id()),
    later: (choice: LaterChoice) => void rings()?.later(opts.id(), choice),
    textMe: () => void rings()?.textMe(opts.id()),
    retry: () => void read(),
  };
}

export type CallPageVM = ReturnType<typeof createCallPageVM>;
