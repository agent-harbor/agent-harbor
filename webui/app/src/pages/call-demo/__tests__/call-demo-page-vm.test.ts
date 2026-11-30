/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * VUC-D1.6: the staged call page's view-model. The client is a recording
 * double (its own behaviour is call-demo-client.test.ts's); what is under
 * test is how server events become what the page shows.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it, vi } from 'vitest';
import type { CallDemoClient, CallDemoEvent, CallDemoPhase } from '~/lib/voice/call-demo-client';
import { callDemoServerUrl, createCallDemoPageVM, labsEnabled } from '../call-demo-page-vm';

function setup() {
  let emit: (e: CallDemoEvent) => void = () => undefined;
  const client = {
    phase: vi.fn((): CallDemoPhase => 'idle'),
    ring: vi.fn(() => null),
    stage: vi.fn(),
    answer: vi.fn(async () => undefined),
    decline: vi.fn(async () => undefined),
    later: vi.fn(async () => undefined),
    textMe: vi.fn(async () => undefined),
    hangup: vi.fn(async () => undefined),
    close: vi.fn(),
  } satisfies CallDemoClient;
  const vm = createRoot(() =>
    createCallDemoPageVM(onEvent => {
      emit = onEvent;
      return client;
    }),
  );
  return { vm, client, emit: (e: CallDemoEvent) => emit(e) };
}

describe('createCallDemoPageVM', () => {
  it('offers the inbox call only when the server has several briefs, and stages it with the arm', () => {
    const { vm, client, emit } = setup();
    expect(vm.itemsAvailable()).toBe(0);
    emit({ type: 'hello', kinds: ['urgent', 'call_request'], items: 3, arms: ['reset', 'long'] });
    expect(vm.itemsAvailable()).toBe(3);
    expect(vm.arm()).toBe('reset');
    vm.setArm('long');
    vm.stage();
    expect(client.stage).toHaveBeenCalledWith({
      kind: 'urgent',
      delaySeconds: 0,
      // The cascade is the default (the operator after window 4b, 2026-11-28).
      talker: 'cascade',
      arm: 'long',
    });
  });

  it('shows which item of the inbox call is being discussed', () => {
    const { vm, emit } = setup();
    expect(vm.item()).toBeNull();
    emit({ type: 'item', n: 2, of: 3, title: 'Compiler ticks' });
    expect(vm.item()).toEqual({ n: 2, of: 3, title: 'Compiler ticks' });
  });

  it('stages with the chosen kind, delay and talker', () => {
    const { vm, client } = setup();
    vm.setKind('call_request');
    vm.setTalker('cascade');
    vm.setDelay(10);
    vm.stage();
    expect(client.stage).toHaveBeenCalledWith({
      kind: 'call_request',
      delaySeconds: 10,
      talker: 'cascade',
    });
  });

  it('collects the call: transcript, findings, timings, decisions, the brief and the end', () => {
    const { vm, emit } = setup();
    emit({ type: 'phase', phase: 'ringing' });
    emit({
      type: 'ring',
      call_id: 'c',
      kind: 'urgent',
      talker: 'minicpm',
      title: 'T',
      situation: 'S',
      why_now: 'W',
      questions: [],
      brief: '# Brief',
    });
    expect(vm.ring()?.title).toBe('T');
    emit({ type: 'phase', phase: 'in-call' });
    emit({ type: 'state', state: 'assistant-speaking' });
    emit({ type: 'transcript', role: 'assistant', turn: 0, text: 'Hello.' });
    emit({ type: 'finding', turn: 1, text: 'Found.' });
    emit({ type: 'timing', turn: 1, what: 'reply', secs: 1.25 });
    emit({ type: 'decision', turn: 2, text: 'A.' });
    expect(vm.brief()).toBe('# Brief');
    expect(vm.callState()).toBe('assistant-speaking');
    expect(vm.entries().map(e => e.text)).toEqual(['Hello.', 'Found.']);
    expect(vm.timings()).toEqual([{ turn: 1, what: 'reply', secs: 1.25 }]);
    expect(vm.decisions()).toEqual([{ turn: 2, text: 'A.' }]);
    emit({ type: 'ended', reason: 'user_requested' });
    expect(vm.callState()).toBe('ended');
    expect(vm.endedReason()).toBe('user_requested');
  });

  it("follows the thinking assistant's activity per turn: asked, then its outcome", () => {
    const { vm, emit } = setup();
    emit({ type: 'brain', turn: 2, state: 'asked', question: "What's this PR about?" });
    expect(vm.brain()).toEqual([{ turn: 2, state: 'asked', question: "What's this PR about?" }]);
    emit({
      type: 'brain',
      turn: 2,
      state: 'finding',
      text: 'It pins the talker image.',
      secs: 11.9,
    });
    emit({ type: 'brain', turn: 3, state: 'asked', question: 'Okay.' });
    emit({ type: 'brain', turn: 3, state: 'nothing', secs: 4.2 });
    expect(vm.brain()).toEqual([
      {
        turn: 2,
        state: 'finding',
        question: "What's this PR about?",
        text: 'It pins the talker image.',
        secs: 11.9,
      },
      { turn: 3, state: 'nothing', question: 'Okay.', secs: 4.2 },
    ]);
  });

  it('knows how many pages are open, so a second tab can say it rings too', () => {
    const { vm, emit } = setup();
    expect(vm.pagesOpen()).toBe(1);
    emit({ type: 'hello', kinds: ['urgent', 'call_request'], pages: 2 });
    expect(vm.pagesOpen()).toBe(2);
    emit({ type: 'pages', count: 1 });
    expect(vm.pagesOpen()).toBe(1);
  });

  it('shows the call being prepared, so an early answer is not a surprise', () => {
    const { vm, emit } = setup();
    expect(vm.warming()).toBeNull();
    emit({ type: 'warming', state: 'preparing', talker: 'cascade' });
    expect(vm.warming()).toEqual({ state: 'preparing', talker: 'cascade' });
    emit({ type: 'warming', state: 'ready', talker: 'cascade', secs: 26.4 });
    expect(vm.warming()).toEqual({ state: 'ready', talker: 'cascade', secs: 26.4 });
    // Question 17, A (approved 2026-11-28): the opening's own state, made while it rings.
    emit({
      type: 'warming',
      state: 'ready',
      talker: 'cascade',
      secs: 2.1,
      opening: 'ready',
      opening_secs: 5.4,
    });
    expect(vm.warming()?.opening).toBe('ready');
    expect(vm.warming()?.opening_secs).toBe(5.4);
  });

  it('offers the talkers the server is configured with, and labels the one in the call', () => {
    const { vm, emit } = setup();
    expect(vm.talkers().map(t => t.id)).toEqual(['cascade', 'minicpm']);
    expect(vm.talker()).toBe('cascade');
    emit({
      type: 'hello',
      kinds: ['urgent', 'call_request'],
      talkers: [
        { id: 'minicpm', label: 'MiniCPM-o speech-to-speech' },
        { id: 'cascade', label: 'Cascaded (Whisper → Qwen → Kokoro)' },
        { id: 'cascade-bg-piper', label: 'Cascade (bg, Piper)' },
      ],
    });
    expect(vm.talkers().map(t => t.label)).toContain('Cascade (bg, Piper)');
    vm.setTalker('cascade-bg-piper');
    expect(vm.talker()).toBe('cascade-bg-piper');
    emit({
      type: 'ring',
      call_id: 'b',
      kind: 'urgent',
      talker: 'cascade-bg-piper',
      talker_label: 'Cascade (bg, Piper)',
      title: 'T',
      situation: 'S',
      questions: [],
      brief: 'B',
    });
    expect(vm.talkerLabel()).toBe('Cascade (bg, Piper)');
  });

  it('a new ring starts a clean call view', () => {
    const { vm, emit } = setup();
    emit({ type: 'transcript', role: 'user', turn: 1, text: 'old' });
    emit({ type: 'ended', reason: 'client_closed' });
    emit({
      type: 'ring',
      call_id: 'd',
      kind: 'urgent',
      talker: 'cascade',
      title: 'T2',
      situation: 'S',
      questions: [],
      brief: 'B2',
    });
    expect(vm.entries()).toEqual([]);
    expect(vm.brain()).toEqual([]);
    expect(vm.endedReason()).toBeUndefined();
    expect(vm.talkerInCall()).toBe('cascade');
  });

  it('keeps the last errors for the page', () => {
    const { vm, emit } = setup();
    emit({ type: 'error', message: 'the talker is in use by another client' });
    expect(vm.errors()).toEqual(['the talker is in use by another client']);
  });
});

describe('callDemoServerUrl', () => {
  it('is the same origin by default, ws or wss as the page', () => {
    expect(callDemoServerUrl({ protocol: 'http:', host: 'localhost:8790', search: '' })).toBe(
      'ws://localhost:8790/call-demo/ws',
    );
    expect(callDemoServerUrl({ protocol: 'https:', host: 'h:1', search: '' })).toBe(
      'wss://h:1/call-demo/ws',
    );
  });

  it('takes ?server= only as a ws URL', () => {
    expect(
      callDemoServerUrl({
        protocol: 'http:',
        host: 'a',
        search: '?server=ws://127.0.0.1:9/call-demo/ws',
      }),
    ).toBe('ws://127.0.0.1:9/call-demo/ws');
    expect(
      callDemoServerUrl({ protocol: 'http:', host: 'a', search: '?server=javascript:alert(1)' }),
    ).toBe('ws://a/call-demo/ws');
  });
});

describe('labsEnabled', () => {
  it('is on in development, or when the labs build flag is set', () => {
    expect(labsEnabled({ DEV: true })).toBe(true);
    expect(labsEnabled({ DEV: false, VITE_AH_LABS: '1' })).toBe(true);
    expect(labsEnabled({ DEV: false })).toBe(false);
    expect(labsEnabled({ DEV: false, VITE_AH_LABS: '0' })).toBe(false);
  });
});
