/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * "Inbox by voice" (specs/WebUI-PRD.md WCALL-AREQ6;
 * specs/WebUI-Task-Details-Page.md TDP-AREQ21): the toggle that turns the
 * inbox voice mode on and off (specs/Voice-Channel.md § The Inbox Voice Mode).
 *
 * - Turning it on is the answer: the microphone is asked for first
 *   (WCALL-AREQ3), then the hub opens one call over the waiting items, bound
 *   to this tab's surface (`POST /api/v1/voice/inbox-mode`). The call is
 *   handed to the shell as an answered call, so its bar, panel and media are
 *   the ones a ring's answer opens.
 * - Turning it off ends the call at once (`DELETE`), mid-item included.
 * - It is off again once its call ends any other way: Hang up, an end phrase
 *   (the shell reports it, {@link InboxModeVM.ended}).
 * - A refusal opens nothing and releases the microphone: nothing waits, the
 *   mode is already on elsewhere, or the microphone is blocked.
 */

import { createSignal, type Accessor } from 'solid-js';

import type { VoiceInboxModeStart } from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { AnsweredCall, MicrophoneResult, Surface } from './rings';

/** What the toggle needs: this tab's surface, its microphone, the hub's routes. */
export interface InboxModeServices {
  surface: Surface;
  requestMicrophone(): Promise<MicrophoneResult>;
  start(surface: Surface): Promise<VoiceInboxModeStart>;
  /** Resolves to the ended call's id, or `undefined` when the mode was off. */
  stop(): Promise<string | undefined>;
}

/** Why turning the mode on opened nothing. */
export type InboxModeNotice =
  | { kind: 'microphone_blocked'; reason: 'denied' | 'unavailable' }
  | { kind: 'nothing_waits' }
  | { kind: 'already_on' }
  | { kind: 'failed'; message: string };

export interface InboxModeVM {
  /** The mode is on: its call is this tab's. */
  on: Accessor<boolean>;
  /** A start or stop is in flight. */
  busy: Accessor<boolean>;
  /** Why the last start opened nothing. */
  notice: Accessor<InboxModeNotice | undefined>;
  /** Turns the mode on, or off when it is on. */
  toggle(): Promise<void>;
  /** The call `callId` ended: if it is the mode's, the mode is off. */
  ended(callId: string): void;
}

export interface InboxModeVMOptions {
  /** The mode's call, answered: the shell holds it as it holds a ring's. */
  onStarted?: (call: AnsweredCall) => void;
}

export function createInboxModeVM(
  services: InboxModeServices,
  options: InboxModeVMOptions = {},
): InboxModeVM {
  const [callId, setCallId] = createSignal<string | undefined>();
  const [busy, setBusy] = createSignal(false);
  const [notice, setNotice] = createSignal<InboxModeNotice | undefined>();

  const turnOn = async () => {
    // The microphone first: the mode is turned on only once it is granted.
    const microphone = await services.requestMicrophone();
    if (!microphone.granted) {
      setNotice({ kind: 'microphone_blocked', reason: microphone.reason });
      return;
    }
    let started: VoiceInboxModeStart;
    try {
      started = await services.start(services.surface);
    } catch (error) {
      microphone.release();
      setNotice({
        kind: 'failed',
        message: error instanceof Error ? error.message : String(error),
      });
      return;
    }
    if (!started.on) {
      microphone.release();
      setNotice({ kind: started.reason });
      return;
    }
    setCallId(started.callId);
    options.onStarted?.({
      ring: {
        // The call never rang: its own id stands for the ring's.
        ringId: started.callId,
        kind: 'call_request',
        title: format(t`Inbox by voice`),
        situation: '',
        ringEndsAt: new Date().toISOString(),
        engineReady: true,
        openingReady: false,
      },
      callId: started.callId,
      releaseMicrophone: microphone.release,
      ...(microphone.stream ? { microphone: microphone.stream } : {}),
      inbox: true,
    });
  };

  const turnOff = async () => {
    try {
      await services.stop();
      setCallId(undefined);
    } catch (error) {
      setNotice({
        kind: 'failed',
        message: error instanceof Error ? error.message : String(error),
      });
    }
  };

  return {
    on: () => callId() !== undefined,
    busy,
    notice,
    async toggle() {
      if (busy()) return;
      setBusy(true);
      setNotice(undefined);
      try {
        if (callId() !== undefined) await turnOff();
        else await turnOn();
      } finally {
        setBusy(false);
      }
    },
    ended(id) {
      if (callId() === id) setCallId(undefined);
    },
  };
}
