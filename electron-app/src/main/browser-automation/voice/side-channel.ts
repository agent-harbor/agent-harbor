/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The brain side channel's "typed findings in the same conversation" check
 * (specs/Voice-Backend-System.md; plan VMP-M7, "Side channel"): while a web
 * voice session is live, type a message into the page's composer the way a
 * user would and observe, from the page only:
 *
 * - whether voice mode is still on afterwards (a stop control is visible);
 * - whether the typed text appears in the conversation as a user message;
 * - how the provider answers it: audibly (the audio tap hears output after
 *   the message was sent), in text (the assistant transcript changes), both
 *   or neither, within the wait.
 *
 * Nothing is read from network traffic or storage, and no provider API is
 * called (the spec's non-goals).
 */

import type { Frame } from 'playwright';
import { firstAudibleWindow, readAudioTap } from './audio-tap.js';
import { AUDIBLE_RMS_INT16 } from './fake-microphone.js';
import type { VoiceModeControls } from './web-voice-session.js';

/** What typing during a voice session did. */
export interface SideChannelResult {
  /** The text typed. */
  text: string;
  /** The composer candidate typed into, or null when none was visible. */
  composer: string | null;
  /** Epoch seconds the message was submitted (Enter), or null. */
  sent_at: number | null;
  /** A stop control was visible just before typing (voice mode was on). */
  voice_active_before: boolean;
  /** A stop control was still visible at the end of the wait. */
  voice_active_after: boolean;
  /** Some user message of the conversation contains the typed text. */
  in_conversation: boolean;
  /** The page played audible audio after the message was sent. */
  answered_audibly: boolean;
  /** The last assistant message changed after the message was sent. */
  answered_in_text: boolean;
  /** The last assistant message at the end of the wait (null: none shown). */
  assistant_after: string | null;
  /** Seconds waited after sending. */
  waited_s: number;
  problems: string[];
}

/** Texts of every element matching `selector` (empty when none or invalid). */
async function allTexts(frame: Frame, selector: string | undefined): Promise<string[]> {
  if (!selector) return [];
  try {
    return (await frame.locator(selector).allTextContents()).map(t => t.trim());
  } catch {
    return [];
  }
}

/** Whether any of `candidates` is visible now. */
async function anyVisible(frame: Frame, candidates: string[]): Promise<boolean> {
  for (const sel of candidates) {
    try {
      if (await frame.locator(sel).first().isVisible()) return true;
    } catch {
      // An invalid selector is not a match.
    }
  }
  return false;
}

/**
 * Type `text` into the composer during a live voice session and observe the
 * page for `waitMs` (default 20000). A composer that is not shown yet is
 * waited for up to `composerWaitMs` (default 5000).
 */
export async function typeDuringVoice(
  frame: Frame,
  controls: VoiceModeControls,
  text: string,
  options: { waitMs?: number; audibleRms?: number; composerWaitMs?: number } = {},
): Promise<SideChannelResult> {
  const waitMs = options.waitMs ?? 20_000;
  const audibleRms = options.audibleRms ?? AUDIBLE_RMS_INT16;
  const result: SideChannelResult = {
    text,
    composer: null,
    sent_at: null,
    voice_active_before: await anyVisible(frame, controls.stop),
    voice_active_after: false,
    in_conversation: false,
    answered_audibly: false,
    answered_in_text: false,
    assistant_after: null,
    waited_s: 0,
    problems: [],
  };
  const composers = controls.composer ?? [];
  const composerDeadline = Date.now() + (options.composerWaitMs ?? 5000);
  while (!result.composer) {
    for (const sel of composers) {
      try {
        if (await frame.locator(sel).first().isVisible()) {
          result.composer = sel;
          break;
        }
      } catch {
        // Try the next candidate.
      }
    }
    if (result.composer || Date.now() > composerDeadline) break;
    await new Promise(r => setTimeout(r, 200));
  }
  if (!result.composer) {
    result.problems.push(
      `no composer visible during voice mode (tried ${composers.join(', ') || 'none'})`,
    );
    result.voice_active_after = await anyVisible(frame, controls.stop);
    return result;
  }
  const assistantBefore = (await allTexts(frame, controls.assistantTranscript)).at(-1) ?? null;
  const input = frame.locator(result.composer).first();
  try {
    await input.click({ timeout: 5000 });
  } catch (err) {
    // Recorded, then the box is focused as the keyboard would (Tab) do:
    // voice mode's own layer can sit over the text box.
    const msg = String((err as Error).message ?? err);
    const why = msg
      .split('\n')
      .find(l => /intercepts pointer events|not stable|not visible|disabled/.test(l));
    result.problems.push(
      `click on the composer failed${why ? `: ${why.trim()}` : ''}; focused instead`,
    );
    await input.focus();
  }
  await input.pressSequentially(text, { delay: 15 });
  await input.press('Enter');
  const sentAt = Date.now();
  result.sent_at = sentAt / 1000;
  const deadline = sentAt + waitMs;
  while (Date.now() < deadline) {
    await new Promise(r => setTimeout(r, 500));
    const users = await allTexts(frame, controls.userTranscript);
    result.in_conversation = users.some(u => u.includes(text));
    const last = (await allTexts(frame, controls.assistantTranscript)).at(-1) ?? null;
    result.assistant_after = last;
    result.answered_in_text = last !== null && last !== assistantBefore;
    try {
      const snap = await readAudioTap(frame);
      result.answered_audibly = firstAudibleWindow(snap.output, audibleRms, sentAt) >= 0;
    } catch (err) {
      result.problems.push(`audio tap: ${(err as Error).message}`);
      break;
    }
    // Stop early once the answer is complete in both forms seen so far.
    if (result.in_conversation && result.answered_in_text && result.answered_audibly) {
      await new Promise(r => setTimeout(r, 3000));
      break;
    }
  }
  result.waited_s = Math.round(Date.now() - sentAt) / 1000;
  result.voice_active_after = await anyVisible(frame, controls.stop);
  result.assistant_after = (await allTexts(frame, controls.assistantTranscript)).at(-1) ?? null;
  return result;
}
