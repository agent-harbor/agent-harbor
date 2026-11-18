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
 * The two transcript observations need a transcript to look in. A page that
 * shows no message element of either side (`userTranscript`,
 * `assistantTranscript`) before the send or during the wait cannot show
 * either property, so they are reported as unknown (null, with
 * `transcript_unknown_reason`), never as false: chatgpt.com's voice mode
 * (2026-11-17) shows no transcript at all, and a reader must be able to tell
 * "the message did not join the conversation" from "there was no
 * conversation on the page to look in".
 *
 * Nothing is read from network traffic or storage, and no provider API is
 * called (the spec's non-goals).
 *
 * The page's text boxes are recorded as evidence (attributes, visibility and
 * geometry only, never their content; {@link describeTextBoxes}), so a run
 * that finds no composer says what the page did show.
 */

import type { Frame } from 'playwright';
import { firstAudibleWindow, readAudioTap } from './audio-tap.js';
import { AUDIBLE_RMS_INT16 } from './fake-microphone.js';
import { type VoiceModeControls, firstVisible, visibleMatch } from './web-voice-session.js';

/** One text box of the page: attributes, visibility and geometry, never its content. */
export interface TextBox {
  tag: string;
  role: string | null;
  ariaLabel: string | null;
  placeholder: string | null;
  testId: string | null;
  contentEditable: boolean;
  visible: boolean;
  /** The bounding box in CSS pixels, rounded. */
  rect: { x: number; y: number; width: number; height: number };
}

/**
 * The in-page half of {@link describeTextBoxes}, plain ES2020 in a string
 * (the transpilers' `__name` helpers do not exist in the page; see
 * provider-probe.ts `DESCRIBE_PAGE_SOURCE`).
 */
const TEXT_BOXES_SOURCE = `function () {
  function clip(s, n) {
    if (s === null || s === undefined) return null;
    var t = String(s).replace(/\\s+/g, ' ').trim().slice(0, n);
    return t || null;
  }
  var out = [];
  var els = document.querySelectorAll('textarea, [contenteditable="true"], [contenteditable=""], [role="textbox"], input[type="text"], input:not([type])');
  for (var i = 0; i < els.length && out.length < 10; i++) {
    var el = els[i];
    var r = el.getBoundingClientRect();
    var cs = getComputedStyle(el);
    out.push({ tag: el.tagName.toLowerCase(), role: el.getAttribute('role'),
      ariaLabel: clip(el.getAttribute('aria-label'), 80),
      placeholder: clip(el.getAttribute('placeholder') || el.getAttribute('data-placeholder'), 80),
      testId: clip(el.getAttribute('data-testid'), 80), contentEditable: el.isContentEditable === true,
      visible: r.width > 0 && r.height > 0 && cs.visibility !== 'hidden' && cs.display !== 'none',
      rect: { x: Math.round(r.x), y: Math.round(r.y), width: Math.round(r.width), height: Math.round(r.height) } });
  }
  return out;
}`;

/**
 * The page's text boxes (at most 10, document order): what a composer
 * search can match. Attributes only; no box's text is read.
 */
export async function describeTextBoxes(frame: Frame): Promise<TextBox[]> {
  return (await frame.evaluate(`(${TEXT_BOXES_SOURCE})()`)) as TextBox[];
}

/** What typing during a voice session did. */
export interface SideChannelResult {
  /** The text typed. */
  text: string;
  /** The composer candidate typed into, or null when none was visible. */
  composer: string | null;
  /** Epoch seconds the first character was typed, or null (nothing typed). */
  typing_started_at: number | null;
  /** Epoch seconds the message was submitted (Enter), or null. */
  sent_at: number | null;
  /** A stop control was visible just before typing (voice mode was on). */
  voice_active_before: boolean;
  /** A stop control was still visible at the end of the wait. */
  voice_active_after: boolean;
  /**
   * Some user message of the conversation contains the typed text; null when
   * the page showed no transcript to look in (`transcript_shown`).
   */
  in_conversation: boolean | null;
  /** The page played audible audio after the message was sent. */
  answered_audibly: boolean;
  /**
   * The last assistant message changed after the message was sent; null
   * when the page showed no transcript to look in (`transcript_shown`).
   */
  answered_in_text: boolean | null;
  /**
   * Whether the page showed any transcript message (user or assistant)
   * before the send or during the wait; null when nothing was typed.
   */
  transcript_shown: boolean | null;
  /** Why `in_conversation` and `answered_in_text` are null, or null. */
  transcript_unknown_reason: string | null;
  /** The last assistant message at the end of the wait (null: none shown). */
  assistant_after: string | null;
  /** Seconds waited after sending. */
  waited_s: number;
  /** The page's text boxes when the composer was looked for (null: not read). */
  text_boxes: TextBox[] | null;
  /**
   * The page's text boxes while the voice reply was playing, when the caller
   * read them (voice-browser.ts); null otherwise.
   */
  text_boxes_during_reply: TextBox[] | null;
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

/** Whether any of `candidates` has a visible match now. */
async function anyVisible(frame: Frame, candidates: string[]): Promise<boolean> {
  return (await firstVisible(frame, candidates)) !== null;
}

/**
 * Type `text` into the composer during a live voice session and observe the
 * page for `waitMs` (default 20000). A composer that is not shown yet is
 * waited for up to `composerWaitMs` (default 5000). Each character is typed
 * `typeDelayMs` after the one before (default 15, the pace of the
 * side-channel checks of 2026-11-03 and 2026-11-17).
 */
export async function typeDuringVoice(
  frame: Frame,
  controls: VoiceModeControls,
  text: string,
  options: {
    waitMs?: number;
    audibleRms?: number;
    composerWaitMs?: number;
    typeDelayMs?: number;
  } = {},
): Promise<SideChannelResult> {
  const waitMs = options.waitMs ?? 20_000;
  const audibleRms = options.audibleRms ?? AUDIBLE_RMS_INT16;
  const result: SideChannelResult = {
    text,
    composer: null,
    typing_started_at: null,
    sent_at: null,
    voice_active_before: await anyVisible(frame, controls.stop),
    voice_active_after: false,
    in_conversation: false,
    answered_audibly: false,
    answered_in_text: false,
    transcript_shown: null,
    transcript_unknown_reason: null,
    assistant_after: null,
    waited_s: 0,
    text_boxes: null,
    text_boxes_during_reply: null,
    problems: [],
  };
  const composers = controls.composer ?? [];
  const composerDeadline = Date.now() + (options.composerWaitMs ?? 5000);
  while (!result.composer) {
    // A candidate counts when any of its matches is shown (visibleMatch).
    result.composer = await firstVisible(frame, composers);
    if (result.composer || Date.now() > composerDeadline) break;
    await new Promise(r => setTimeout(r, 200));
  }
  try {
    result.text_boxes = await describeTextBoxes(frame);
  } catch (err) {
    result.problems.push(`text boxes: ${String((err as Error).message ?? err).split('\n')[0]}`);
  }
  if (!result.composer) {
    result.problems.push(
      `no composer visible during voice mode (tried ${composers.join(', ') || 'none'})`,
    );
    result.voice_active_after = await anyVisible(frame, controls.stop);
    return result;
  }
  const assistantsBefore = await allTexts(frame, controls.assistantTranscript);
  const assistantBefore = assistantsBefore.at(-1) ?? null;
  // Whether any transcript message was shown, before the send or since.
  let shown =
    assistantsBefore.length > 0 || (await allTexts(frame, controls.userTranscript)).length > 0;
  const input = visibleMatch(frame, result.composer);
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
  result.typing_started_at = Date.now() / 1000;
  await input.pressSequentially(text, { delay: options.typeDelayMs ?? 15 });
  await input.press('Enter');
  const sentAt = Date.now();
  result.sent_at = sentAt / 1000;
  const deadline = sentAt + waitMs;
  while (Date.now() < deadline) {
    await new Promise(r => setTimeout(r, 500));
    const users = await allTexts(frame, controls.userTranscript);
    const assistants = await allTexts(frame, controls.assistantTranscript);
    shown = shown || users.length > 0 || assistants.length > 0;
    result.in_conversation = users.some(u => u.includes(text));
    const last = assistants.at(-1) ?? null;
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
  const assistantsAfter = await allTexts(frame, controls.assistantTranscript);
  result.assistant_after = assistantsAfter.at(-1) ?? null;
  shown =
    shown ||
    assistantsAfter.length > 0 ||
    (await allTexts(frame, controls.userTranscript)).length > 0;
  result.transcript_shown = shown;
  if (!shown) {
    // Not observed, so not false (module documentation).
    result.in_conversation = null;
    result.answered_in_text = null;
    const selectors = [controls.userTranscript, controls.assistantTranscript].filter(Boolean);
    result.transcript_unknown_reason = selectors.length
      ? `the page showed no transcript message (${selectors.join(', ')}) before the send or ` +
        'during the wait, so whether the message joined the conversation and whether it was ' +
        'answered in text cannot be read from it'
      : 'no transcript selectors for this provider, so whether the message joined the ' +
        'conversation and whether it was answered in text cannot be read from the page';
  }
  return result;
}
