/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * VCP-M1f: "Inbox by voice" (lib/voice/calls/inbox-mode.ts; WebUI-PRD.md
 * WCALL-AREQ6, WebUI-Task-Details-Page.md TDP-AREQ21): turning the mode on
 * asks for the microphone first, then the hub, and hands the call it opened
 * to the shell; turning it off ends it; a refusal is shown, and opens nothing.
 *
 * Mocks: the services are a scripted fake, because the units under test are
 * the ViewModel's decisions (the order of the microphone and the start, what
 * is released, what the user is told). The hub's side is tested over real
 * HTTP in crates/ah-rest-server/tests/voice_inbox_mode.rs, and the client's
 * reading of its answers in js-libs/rest-client/src/voice-rings.test.ts.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it } from 'vitest';

import type { VoiceInboxModeStart } from '@agent-harbor/rest-client';

import { type InboxModeServices, createInboxModeVM } from '../inbox-mode';
import type { AnsweredCall, MicrophoneResult } from '../rings';

function fake(options: { start?: VoiceInboxModeStart; microphone?: 'granted' | 'denied' } = {}) {
  const calls: string[] = [];
  const started: AnsweredCall[] = [];
  const services: InboxModeServices = {
    surface: { id: 'tab-a', label: 'Firefox on Linux' },
    async requestMicrophone(): Promise<MicrophoneResult> {
      calls.push('microphone');
      return options.microphone === 'denied'
        ? { granted: false, reason: 'denied' }
        : { granted: true, release: () => calls.push('release') };
    },
    async start(surface) {
      calls.push(`start ${surface.id}`);
      return options.start ?? { on: true, callId: 'call-9' };
    },
    async stop() {
      calls.push('stop');
      return 'call-9';
    },
  };
  const vm = createRoot(() =>
    createInboxModeVM(services, { onStarted: call => started.push(call) }),
  );
  return { vm, calls, started };
}

describe('Inbox by voice (WCALL-AREQ6)', () => {
  it('asks for the microphone first, then turns the mode on and hands over its call', async () => {
    const { vm, calls, started } = fake();
    expect(vm.on()).toBe(false);
    await vm.toggle();
    expect(calls).toEqual(['microphone', 'start tab-a']);
    expect(vm.on()).toBe(true);
    expect(started).toHaveLength(1);
    expect(started[0]!.callId).toBe('call-9');
    expect(started[0]!.inbox).toBe(true);
    expect(vm.notice()).toBeUndefined();
  });

  it('turns it off from on, and is off at once', async () => {
    const { vm, calls } = fake();
    await vm.toggle();
    await vm.toggle();
    expect(calls).toEqual(['microphone', 'start tab-a', 'stop']);
    expect(vm.on()).toBe(false);
  });

  it('starts nothing without the microphone, and says why', async () => {
    const { vm, calls, started } = fake({ microphone: 'denied' });
    await vm.toggle();
    expect(calls).toEqual(['microphone']);
    expect(vm.on()).toBe(false);
    expect(started).toHaveLength(0);
    expect(vm.notice()).toEqual({ kind: 'microphone_blocked', reason: 'denied' });
  });

  it('releases the microphone when nothing waits, and says so', async () => {
    const { vm, calls, started } = fake({ start: { on: false, reason: 'nothing_waits' } });
    await vm.toggle();
    expect(calls).toEqual(['microphone', 'start tab-a', 'release']);
    expect(vm.on()).toBe(false);
    expect(started).toHaveLength(0);
    expect(vm.notice()).toEqual({ kind: 'nothing_waits' });
  });

  it('is off once its call ends however it ended (Hang up, an end phrase)', async () => {
    const { vm } = fake();
    await vm.toggle();
    vm.ended('call-9');
    expect(vm.on()).toBe(false);
  });

  it('ignores the end of another call', async () => {
    const { vm } = fake();
    await vm.toggle();
    vm.ended('call-other');
    expect(vm.on()).toBe(true);
  });
});
