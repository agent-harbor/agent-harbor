/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Voice-mode controls of the services whose web UI has a spoken conversation
 * (specs/Voice-Backend-System.md, "Web Interface Grounding": ChatGPT, Gemini,
 * Grok). The selectors live with each adapter's other selectors
 * (adapters/<service>/selectors.ts); this module turns them into
 * {@link VoiceModeControls}. Each says in `verification` whether it was
 * observed on a signed-in UI: Grok's were (2026-11-03); ChatGPT's were seen
 * and driven on 2026-11-17 but stay unverified as a whole (no transcript);
 * Gemini's were not, because the operator's managed profile was not signed in
 * to it in the voice browser. A run against an unverified service starts with
 * the live probe (provider-probe.ts).
 */

import type { Selector } from '../adapters/selector.js';
import { chatGptSelectors, chatGptVoiceModeSelectors } from '../adapters/chatgpt/selectors.js';
import { geminiSelectors, geminiVoiceModeSelectors } from '../adapters/gemini/selectors.js';
import { grokSelectors, grokVoiceModeSelectors } from '../adapters/grok/selectors.js';
import { LOCAL_TEST_PAGE_CONTROLS } from './local-test-page/server.js';
import type { VoiceModeControls } from './web-voice-session.js';

/** A selector chain as one CSS selector list (any of them). */
function anyOf(sel: Selector): string {
  return [sel.primary, ...sel.fallbacks].join(', ');
}

/** A selector chain as its candidates, in order. */
function candidates(sel: Selector): string[] {
  return [sel.primary, ...sel.fallbacks];
}

/** Services with voice-mode controls. */
export const VOICE_SERVICES = ['local-test', 'chatgpt', 'gemini', 'grok'] as const;
export type VoiceServiceId = (typeof VOICE_SERVICES)[number];

const PROVIDERS: Record<Exclude<VoiceServiceId, 'local-test'>, VoiceModeControls> = {
  chatgpt: {
    serviceId: 'chatgpt',
    url: 'https://chatgpt.com/',
    start: chatGptVoiceModeSelectors.start,
    stop: chatGptVoiceModeSelectors.stop,
    composer: [...chatGptVoiceModeSelectors.composer, ...candidates(chatGptSelectors.input)],
    userTranscript: anyOf(chatGptSelectors.userMessage),
    assistantTranscript: anyOf(chatGptSelectors.assistantMessage),
    verification: {
      status: 'unverified',
      source:
        'adapters/chatgpt/selectors.ts chatGptVoiceModeSelectors (public help documentation; ' +
        'not observed: the managed profile was not signed in, 2026-11-03; on 2026-11-15 ' +
        '(m1-mini, headless) chatgpt.com showed the voice browser a bot challenge). ' +
        'On 2026-11-17 (m1-mini, installed Chrome, end-user posture) the start and stop ' +
        'controls were observed and drove 9 voice turns, and the side channel was verified: a ' +
        'question typed into the voice-mode "Type" box during voice mode was answered aloud with ' +
        'voice mode still on. Still unverified as a whole: the page shows no transcript during ' +
        'voice mode, so neither side of the conversation can be read from it',
      observedAt: '2026-11-17',
    },
  },
  gemini: {
    serviceId: 'gemini',
    url: 'https://gemini.google.com/app',
    start: geminiVoiceModeSelectors.start,
    stop: geminiVoiceModeSelectors.stop,
    composer: candidates(geminiSelectors.input),
    userTranscript: anyOf(geminiSelectors.userMessage),
    assistantTranscript: anyOf(geminiSelectors.assistantMessage),
    verification: {
      status: 'unverified',
      source:
        'adapters/gemini/selectors.ts geminiVoiceModeSelectors (public help documentation; ' +
        'not observed: the managed profile was not signed in, 2026-11-03; on 2026-11-15 ' +
        "(m1-mini) still signed out once Google's consent was answered)",
    },
  },
  grok: {
    serviceId: 'grok',
    url: 'https://grok.com/',
    start: grokVoiceModeSelectors.start,
    stop: grokVoiceModeSelectors.stop,
    dismiss: grokVoiceModeSelectors.dismiss,
    composer: [...grokVoiceModeSelectors.composer, ...candidates(grokSelectors.input)],
    userTranscript: anyOf(grokSelectors.userMessage),
    assistantTranscript: anyOf(grokSelectors.assistantMessage),
    verification: {
      status: 'verified',
      source:
        'adapters/grok/selectors.ts grokVoiceModeSelectors: driven on a signed-in grok.com ' +
        '(VMP-M7 probe, voice turns and side-channel check; 2026-11-03 on m4, re-observed ' +
        'and fixed 2026-11-15 on m1-mini, driven again 2026-11-17 on m1-mini: 9 voice turns ' +
        'and the side-channel check, installed Chrome, end-user posture)',
      observedAt: '2026-11-17',
    },
  },
};

/**
 * The voice-mode controls of `serviceId` (a copy; callers may adjust it).
 *
 * @throws Error for a service without voice-mode controls
 */
export function voiceModeControlsFor(serviceId: string): VoiceModeControls {
  if (serviceId === 'local-test') return structuredClone(LOCAL_TEST_PAGE_CONTROLS);
  const controls = (PROVIDERS as Record<string, VoiceModeControls | undefined>)[serviceId];
  if (!controls) {
    throw new Error(
      `no voice-mode controls for "${serviceId}" (known: ${VOICE_SERVICES.join(', ')})`,
    );
  }
  return structuredClone(controls);
}
