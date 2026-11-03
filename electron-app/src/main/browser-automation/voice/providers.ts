/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Voice-mode controls of the services whose web UI has a spoken conversation
 * (specs/Voice-Backend-System.md, "Web Interface Grounding": ChatGPT, Gemini,
 * Grok). The selectors live with each adapter's other selectors
 * (adapters/<service>/selectors.ts); this module turns them into
 * {@link VoiceModeControls}. None of the provider controls is verified on a
 * logged-in UI yet: each says so in `verification`, and a run against one
 * starts with the live probe.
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

/** Services with voice-mode controls. */
export const VOICE_SERVICES = ['local-test', 'chatgpt', 'gemini', 'grok'] as const;
export type VoiceServiceId = (typeof VOICE_SERVICES)[number];

const PROVIDERS: Record<Exclude<VoiceServiceId, 'local-test'>, VoiceModeControls> = {
  chatgpt: {
    serviceId: 'chatgpt',
    url: 'https://chatgpt.com/',
    start: chatGptVoiceModeSelectors.start,
    stop: chatGptVoiceModeSelectors.stop,
    userTranscript: anyOf(chatGptSelectors.userMessage),
    assistantTranscript: anyOf(chatGptSelectors.assistantMessage),
    verification: {
      status: 'unverified',
      source: 'adapters/chatgpt/selectors.ts chatGptVoiceModeSelectors (public help documentation)',
    },
  },
  gemini: {
    serviceId: 'gemini',
    url: 'https://gemini.google.com/app',
    start: geminiVoiceModeSelectors.start,
    stop: geminiVoiceModeSelectors.stop,
    userTranscript: anyOf(geminiSelectors.userMessage),
    assistantTranscript: anyOf(geminiSelectors.assistantMessage),
    verification: {
      status: 'unverified',
      source: 'adapters/gemini/selectors.ts geminiVoiceModeSelectors (public help documentation)',
    },
  },
  grok: {
    serviceId: 'grok',
    url: 'https://grok.com/',
    start: grokVoiceModeSelectors.start,
    stop: grokVoiceModeSelectors.stop,
    userTranscript: anyOf(grokSelectors.userMessage),
    assistantTranscript: anyOf(grokSelectors.assistantMessage),
    verification: {
      status: 'unverified',
      source: 'adapters/grok/selectors.ts grokVoiceModeSelectors (adapter UI survey, never driven)',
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
