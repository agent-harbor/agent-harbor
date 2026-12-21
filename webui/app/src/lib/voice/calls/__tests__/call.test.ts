/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An answered call's ViewModel and its event reader (lib/voice/calls/call.ts;
 * specs/WebUI-PRD.md WCALL-AREQ4, specs/REST-Service/API.md's call events).
 *
 * Mocks: the call's services are the stand-in (stand-ins/calls.ts), a
 * scripted event stream with a clock the test advances, because the unit
 * under test is the folding of the hub's events, not the network; the REST
 * route itself is the hub's own test (crates/ah-rest-server/tests/
 * voice_engine_bridge.rs).
 */

import { createRoot } from 'solid-js';
import { describe, expect, it, vi } from 'vitest';

import {
  CALL_EVENT_NAMES,
  callItemLabel,
  callStateLabel,
  createCallVM,
  endedReasonText,
  formatElapsed,
  parseCallEvent,
  type CallState,
} from '../call';
import { STORY_ANSWERED_AT, createStandInCall } from '~/stand-ins/calls';

function vmOver(
  options: Parameters<typeof createStandInCall>[0] = {},
  onEnded?: (r: string) => void,
) {
  const call = createStandInCall(options);
  let dispose = () => {};
  const vm = createRoot(d => {
    dispose = d;
    return createCallVM(call.services, {
      callId: 'call-1',
      title: 'A call',
      answeredAt: STORY_ANSWERED_AT,
      ...(onEnded ? { onEnded } : {}),
    });
  });
  return { call, vm, dispose };
}

describe('parseCallEvent', () => {
  it('reads each event the panel shows, as the hub sends it', () => {
    expect(parseCallEvent('state', '{"state":"user_speaking"}')).toEqual({
      event: 'state',
      state: 'user_speaking',
    });
    expect(
      parseCallEvent('transcript', '{"role":"assistant","turn":2,"text":"Hi","interrupted":true}'),
    ).toEqual({ event: 'transcript', role: 'assistant', turn: 2, text: 'Hi', interrupted: true });
    expect(
      parseCallEvent('assistant', '{"turn":1,"state":"reported","text":"x","secs":2}'),
    ).toEqual({
      event: 'assistant',
      turn: 1,
      state: 'reported',
      question: undefined,
      text: 'x',
      secs: 2,
    });
    expect(parseCallEvent('timing', '{"what":"first_audio","secs":0.4,"prepared":false}')).toEqual({
      event: 'timing',
      turn: 0,
      what: 'first_audio',
      secs: 0.4,
      prepared: false,
    });
    expect(parseCallEvent('decision', '{"turn":3,"text":"Hold it","source":"readback"}')).toEqual({
      event: 'decision',
      turn: 3,
      text: 'Hold it',
      source: 'readback',
    });
    expect(parseCallEvent('verdict', '{"n":null,"state":"written","text":"v"}')).toMatchObject({
      event: 'verdict',
      n: null,
      state: 'written',
    });
    expect(parseCallEvent('ended', '{"reason":"client_closed"}')).toEqual({
      event: 'ended',
      reason: 'client_closed',
    });
  });

  it('reads the state names of the call engine (the conductor), as the hub relays them', () => {
    // PoC/voice-mode/conductor/call_mode.py's states, seen against the real engine
    // (crates/ah-rest-server/tests/voice_engine_conductor.rs, 2026-12-02).
    const state = (name: string) => parseCallEvent('state', JSON.stringify({ state: name }));
    expect(state('connected')).toEqual({ event: 'state', state: 'listening' });
    expect(state('user-speaking')).toEqual({ event: 'state', state: 'user_speaking' });
    expect(state('assistant-speaking')).toEqual({ event: 'state', state: 'speaking' });
    for (const same of ['listening', 'thinking', 'interrupted', 'ended']) {
      expect(state(same)).toEqual({ event: 'state', state: same });
    }
  });

  it('drops what is not a call event, rather than show it half-understood', () => {
    expect(parseCallEvent('state', '{"state":"dancing"}')).toBeNull();
    expect(parseCallEvent('transcript', '{"role":"robot","turn":1,"text":"x"}')).toBeNull();
    expect(parseCallEvent('transcript', '{"role":"user","text":"no turn"}')).toBeNull();
    expect(parseCallEvent('assistant', '{"turn":1,"state":"guessing"}')).toBeNull();
    expect(parseCallEvent('timing', '{"what":"reply"}')).toBeNull();
    expect(parseCallEvent('ended', '{}')).toBeNull();
    expect(parseCallEvent('state', 'not json')).toBeNull();
    expect(parseCallEvent('item', '{"n":1}')).toBeNull();
    expect(CALL_EVENT_NAMES).toContain('assistant');
  });
});

describe('createCallVM', () => {
  it('vcp_1d_keeps_the_transcript_apart_from_the_assistant_rows', () => {
    const { vm, dispose } = vmOver();
    expect(vm.transcript().map(line => line.role)).toEqual(['assistant', 'user', 'assistant']);
    // One row per turn: the finding replaced "asked" and kept the question.
    expect(vm.assistant()).toEqual([
      {
        turn: 1,
        state: 'finding',
        question: 'Which test failed on both landings, and does it fail on dev?',
        text: 'upload_dialog.spec.ts timed out on both landings; it passed on dev three times today.',
        secs: 6.8,
      },
    ]);
    expect(vm.transcript().some(line => line.text.includes('upload_dialog'))).toBe(false);
    dispose();
  });

  it('vcp_1d_keeps_the_read_back_the_decisions_and_the_timings', () => {
    const { vm, dispose } = vmOver();
    expect(vm.readbacks()).toHaveLength(1);
    expect(vm.decisions()).toEqual([
      {
        turn: 2,
        text: 'Hold the branch until upload_dialog.spec.ts is fixed.',
        source: 'readback',
      },
    ]);
    expect(vm.timings().find(t => t.what === 'first_audio')?.prepared).toBe(true);
    expect(vm.state()).toBe('listening');
    dispose();
  });

  it('counts the time since the answer, and stops when the call ends', () => {
    const { call, vm, dispose } = vmOver({ elapsedSecs: 59 });
    expect(vm.elapsedSecs()).toBe(59);
    call.advance(2);
    expect(vm.elapsedSecs()).toBe(61);
    call.emit({ event: 'ended', reason: 'client_closed' });
    call.advance(30);
    expect(vm.elapsedSecs()).toBe(61);
    dispose();
  });

  it('vcp_1d_ends_once_on_every_end_reason_so_the_microphone_is_released', () => {
    for (const reason of [
      'user_requested',
      'client_closed',
      'engine_unavailable',
      'declined',
      'x',
    ]) {
      const onEnded = vi.fn();
      const { call, vm, dispose } = vmOver({ events: [] }, onEnded);
      call.emit({ event: 'ended', reason });
      call.emit({ event: 'ended', reason: 'again' });
      call.emit({ event: 'state', state: 'speaking' });
      expect(onEnded).toHaveBeenCalledTimes(1);
      expect(onEnded).toHaveBeenCalledWith(reason);
      expect(vm.state()).toBe('ended');
      expect(vm.endedReason()).toBe(reason);
      dispose();
    }
  });

  it('hangs up once, and ends the call even if the stream has gone', async () => {
    const onEnded = vi.fn();
    const { call, vm, dispose } = vmOver({}, onEnded);
    await Promise.all([vm.hangUp(), vm.hangUp()]);
    expect(call.log.filter(entry => entry.startsWith('hangup'))).toEqual(['hangup call-1']);
    expect(onEnded).toHaveBeenCalledWith('user_requested');
    expect(vm.hangingUp()).toBe(false);
    await vm.hangUp();
    expect(call.log.filter(entry => entry.startsWith('hangup'))).toHaveLength(1);
    dispose();
  });

  it('keeps the call going when the hang-up fails, and says why', async () => {
    const onEnded = vi.fn();
    const { vm, dispose } = vmOver({ hangUpFails: true }, onEnded);
    await vm.hangUp();
    expect(vm.hangUpError()).toBe('The hub did not answer.');
    expect(vm.endedReason()).toBeUndefined();
    expect(onEnded).not.toHaveBeenCalled();
    dispose();
  });

  it("reads a verdict's confidence as the engine sends it: its level and its turns", () => {
    expect(
      parseCallEvent(
        'verdict',
        '{"n":1,"state":"to_confirm","text":"v","confidence":{"level":"medium","turns":[1,3]}}',
      ),
    ).toMatchObject({ event: 'verdict', confidence: 'medium', confidenceTurns: [1, 3] });
  });

  it('a later verdict for the same item replaces the earlier one', () => {
    const { call, vm, dispose } = vmOver({ events: [] });
    call.emit({ event: 'verdict', n: null, state: 'written', text: 'first' });
    call.emit({ event: 'verdict', n: null, state: 'confirmed', text: 'first' });
    call.emit({ event: 'verdict', n: 2, state: 'written' });
    expect(vm.verdicts().map(v => `${v.n}:${v.state}`)).toEqual(['null:confirmed', '2:written']);
    dispose();
  });

  it('vcp_1e_answers_a_verdict_and_keeps_the_hubs_answer', async () => {
    const { call, vm, dispose } = vmOver({ events: [] });
    call.emit({ event: 'verdict', n: 1, state: 'to_confirm', text: 'Hold the branch.' });
    await vm.answerVerdict(1, 'confirm');
    expect(call.log).toContain('verdict call-1 1 confirm');
    expect(vm.verdicts()).toEqual([{ n: 1, state: 'confirmed', text: 'Hold the branch.' }]);
    expect(vm.verdictBusy()).toBeUndefined();
    dispose();
  });

  it('vcp_1e_an_edited_verdict_is_sent_with_its_text', async () => {
    const { call, vm, dispose } = vmOver({ events: [] });
    call.emit({ event: 'verdict', n: 1, state: 'to_confirm', text: 'Hold.' });
    await vm.answerVerdict(1, 'confirm', 'Hold until Monday.');
    expect(call.log).toContain('verdict call-1 1 confirm edited');
    expect(vm.verdicts()[0]).toEqual({ n: 1, state: 'confirmed', text: 'Hold until Monday.' });
    dispose();
  });

  it('vcp_1f_a_confirm_names_the_revision_the_user_was_shown', async () => {
    expect(
      parseCallEvent('verdict', '{"n":1,"state":"to_confirm","text":"Hold.","revision":2}'),
    ).toEqual({ event: 'verdict', n: 1, state: 'to_confirm', text: 'Hold.', revision: 2 });
    const { call, vm, dispose } = vmOver({ events: [] });
    call.emit({ event: 'verdict', n: 1, state: 'to_confirm', text: 'Hold.', revision: 2 });
    await vm.answerVerdict(1, 'confirm');
    expect(call.log).toContain('verdict call-1 1 confirm@2');
    dispose();
  });

  it('vcp_1f_a_rewritten_verdict_is_shown_again_to_confirm_as_it_is_now', async () => {
    const { call, vm, dispose } = vmOver({
      events: [],
      verdictRewrittenTo: { n: 1, state: 'to_confirm', text: 'Revised.', revision: 2 },
    });
    call.emit({ event: 'verdict', n: 1, state: 'to_confirm', text: 'Hold.', revision: 1 });
    await vm.answerVerdict(1, 'confirm');
    expect(call.log).toContain('verdict call-1 1 confirm@1');
    expect(vm.verdicts()).toEqual([{ n: 1, state: 'to_confirm', text: 'Revised.', revision: 2 }]);
    expect(vm.verdictError()).toBe(
      'The verdict changed after you read it. Read it again, then confirm.',
    );
    dispose();
  });

  it('a refused answer leaves the verdict as it was, and says why', async () => {
    const { call, vm, dispose } = vmOver({ events: [], verdictAnswerFails: true });
    call.emit({ event: 'verdict', n: 1, state: 'to_confirm', text: 'Hold.' });
    await vm.answerVerdict(1, 'discard');
    expect(vm.verdicts()[0]?.state).toBe('to_confirm');
    expect(vm.verdictError()).toBe('The hub did not answer.');
    dispose();
  });

  it('stops following the call on dispose', () => {
    const { call, vm, dispose } = vmOver({ events: [] });
    dispose();
    call.emit({ event: 'state', state: 'speaking' });
    expect(vm.state()).toBe('connecting');
  });
});

describe('the words', () => {
  it('vcp_1d_every_call_state_has_its_label', () => {
    const states: CallState[] = [
      'connecting',
      'listening',
      'user_speaking',
      'thinking',
      'speaking',
      'interrupted',
      'reconnecting',
      'ended',
      'error',
    ];
    const labels = states.map(callStateLabel);
    expect(new Set(labels).size).toBe(states.length);
    expect(callStateLabel('user_speaking')).toBe("You're speaking");
  });

  it('says why a call ended, and how long it has lasted', () => {
    expect(endedReasonText('user_requested')).toBe('You hung up.');
    expect(endedReasonText('something')).toContain('something');
    expect(formatElapsed(0)).toBe('0:00');
    expect(formatElapsed(247)).toBe('4:07');
    expect(formatElapsed(3725)).toBe('62:05');
  });
});

describe('the inbox voice mode\'s items (VCP-M1f; WCALL-AREQ6: "Item 1 of N")', () => {
  it('reads an item as the engine announces it, and nothing that is not one', () => {
    expect(
      parseCallEvent('item', '{"n":2,"of":3,"title":"Rename the config key","brief":"# B"}'),
    ).toEqual({ event: 'item', n: 2, of: 3, title: 'Rename the config key' });
    expect(parseCallEvent('item', '{"n":0,"of":3,"title":"x"}')).toBeNull();
    expect(parseCallEvent('item', '{"n":4,"of":3,"title":"x"}')).toBeNull();
    expect(parseCallEvent('item', '{"n":1,"of":3}')).toBeNull();
    expect(CALL_EVENT_NAMES).toContain('item');
  });

  it('holds the current item, the latest the engine announced', () => {
    const { call, vm } = vmOver();
    expect(vm.item()).toBeUndefined();
    call.emit({ event: 'item', n: 1, of: 3, title: 'Fix the flaky upload test' });
    call.emit({ event: 'item', n: 2, of: 3, title: 'Rename the config key' });
    expect(vm.item()).toEqual({ n: 2, of: 3, title: 'Rename the config key' });
  });

  it('labels it as the spec words it', () => {
    expect(callItemLabel({ n: 1, of: 3, title: 'Fix the flaky upload test' })).toBe(
      'Item 1 of 3: Fix the flaky upload test',
    );
  });
});
