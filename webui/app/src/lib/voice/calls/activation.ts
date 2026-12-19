/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call's activation mode (specs/WebUI-PRD.md WCALL-AREQ4: "the activation
 * mode ..., chosen by the user and remembered"), with the modes as
 * Voice-Activation.md § Activation Modes defines them:
 *
 * - **Open microphone** (the default, calls only): the microphone's frames go
 *   up all call long, and the call's VAD ends each turn;
 * - **Click-to-talk**: a press starts the speech and a second press ends it
 *   (WCALL-AREQ4's "push-to-talk");
 * - **Hold-to-talk**: speech while the control is held.
 *
 * The mode decides only whether the media sends frames (media.ts's mute);
 * the microphone stays open, so starting to talk is immediate. It is kept in
 * the browser's storage as a per-viewer convenience; a storage that refuses
 * leaves the default for the page.
 */

import { createSignal, type Accessor } from 'solid-js';

import { t, type Msg } from '@agent-harbor/webui-shared/l10n';

export type CallActivationMode = 'open' | 'click' | 'hold';

/** The modes, in the order the panel offers them, with their words. */
export const CALL_ACTIVATION_MODES: { mode: CallActivationMode; label: Msg }[] = [
  { mode: 'open', label: t`Open microphone` },
  { mode: 'click', label: t`Click to talk` },
  { mode: 'hold', label: t`Hold to talk` },
];

/** The storage key of the remembered mode. */
export const ACTIVATION_KEY = 'ah.calls.activation';

/** The part of the call's media the mode drives. */
export interface ActivationMedia {
  mute(): void;
  unmute(): void;
}

export interface CallActivation {
  mode: Accessor<CallActivationMode>;
  /** Whether the user's speech goes up now. */
  talking: Accessor<boolean>;
  setMode(mode: CallActivationMode): void;
  /** Click-to-talk's press: starts or ends the speech. */
  press(): void;
  /** Hold-to-talk: the control is held, then released. */
  holdStart(): void;
  holdEnd(): void;
  /**
   * Mutes or unmutes in any mode, leaving the mode as chosen: the compact call
   * bar's microphone button on a phone with its keyboard up (WCALL-AREQ4).
   */
  toggle(): void;
}

function isMode(value: unknown): value is CallActivationMode {
  return value === 'open' || value === 'click' || value === 'hold';
}

function readMode(storage: Storage | undefined): CallActivationMode {
  try {
    const stored = storage?.getItem(ACTIVATION_KEY);
    return isMode(stored) ? stored : 'open';
  } catch {
    return 'open';
  }
}

export function createCallActivation(
  media: ActivationMedia,
  storage: Storage | undefined,
): CallActivation {
  const [mode, setModeSignal] = createSignal<CallActivationMode>(readMode(storage));
  const [talking, setTalkingSignal] = createSignal(mode() === 'open');

  const setTalking = (on: boolean) => {
    setTalkingSignal(on);
    if (on) media.unmute();
    else media.mute();
  };
  setTalking(mode() === 'open');

  return {
    mode,
    talking,
    setMode(next) {
      setModeSignal(next);
      try {
        storage?.setItem(ACTIVATION_KEY, next);
      } catch {
        // Kept for this page only.
      }
      setTalking(next === 'open');
    },
    press() {
      if (mode() === 'click') setTalking(!talking());
    },
    holdStart() {
      if (mode() === 'hold') setTalking(true);
    },
    holdEnd() {
      if (mode() === 'hold') setTalking(false);
    },
    toggle() {
      setTalking(!talking());
    },
  };
}
