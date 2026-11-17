/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A voice session in a provider's web UI, driven only the way a user drives
 * it: click the voice-mode control, speak into the (fake) microphone, listen
 * to the reply, read what the page shows (specs/Voice-Backend-System.md,
 * "Browser Adapter Extension": `WebVoiceSessionAdapter`, `WebVoiceSession`).
 *
 * The session needs the audio tap (audio-tap.ts) installed in the browser
 * context before the page loaded, and the browser started with the fake
 * microphone (fake-microphone.ts). Its events are what the tap and the DOM
 * show: when the microphone opened, when the fed speech reached the page,
 * when the reply became audible and when it went quiet, and the transcripts
 * if the page displays them. No provider-internal API is called and nothing
 * is read from cookies, storage or network traffic (the spec's non-goals).
 */

import type { Frame, Locator } from 'playwright';
import type { ChatCapabilities } from '../adapters/types.js';
import {
  type TapSnapshot,
  type TapTrack,
  firstAudibleWindow,
  readAudioTap,
  windowTime,
} from './audio-tap.js';
import { AUDIBLE_RMS_INT16, AUDIBLE_WINDOW_S } from './fake-microphone.js';

/**
 * How to drive one service's voice mode through its page. Selectors are
 * lists of candidates tried in order, because provider UIs change and a
 * service may label the same control differently per plan or rollout.
 */
export interface VoiceModeControls {
  /** Service identifier (an adapter's `serviceId`, or `local-test`). */
  serviceId: string;
  /** Page on which voice mode is started. */
  url: string;
  /** Candidates for the control that starts voice mode. */
  start: string[];
  /** Candidates for the control that ends it. */
  stop: string[];
  /**
   * Controls a user would click away first because they cover the page (a
   * cookie notice's "Reject All", a promotional prompt's "No, thank you"):
   * each one visible when voice mode is about to start is clicked once, in
   * order. Never a login, consent-to-terms or challenge control.
   */
  dismiss?: string[];
  /** Candidates for the page's text composer (the side-channel check types there). */
  composer?: string[];
  /** Elements whose text is the user's side of the transcript (the last one counts). */
  userTranscript?: string;
  /** Elements whose text is the assistant's side of the transcript (the last one counts). */
  assistantTranscript?: string;
  /**
   * Whether these selectors were observed on the live, logged-in UI. Only
   * `verified` controls may be trusted without a live probe; `unverified`
   * ones come from public documentation or older adapter observations.
   */
  verification: { status: 'verified' | 'unverified'; source: string; observedAt?: string };
}

/** Options for a voice session. */
export interface WebVoiceSessionOptions {
  /** How long to wait for a start control to appear (ms, default 15000). */
  startTimeoutMs?: number;
  /** Polling period of the event stream (ms, default 50). */
  pollMs?: number;
  /** "Audible" threshold, RMS on the int16 scale (default 300, the conductor's). */
  audibleRms?: number;
  /** Input quiet this long after speech ends the user's speech (ms, default 300). */
  userSilenceMs?: number;
  /** Output quiet this long after audible audio ends the reply (ms, default 2000). */
  replySilenceMs?: number;
}

/**
 * Events of a web voice session, named after the spec's `DialogueEvent`.
 * Times are wall-clock epoch milliseconds from the page's clock (the same
 * host's clock as Node's `Date.now()`).
 */
export type WebVoiceEvent =
  | { type: 'session_started'; at: number; control: string }
  | { type: 'microphone_opened'; at: number; labels: string[] }
  | { type: 'user_speech_started'; at: number }
  | { type: 'user_speech_ended'; at: number }
  | { type: 'assistant_audio_started'; at: number }
  | { type: 'assistant_audio_ended'; at: number }
  | { type: 'user_transcript'; at: number; text: string }
  | { type: 'assistant_transcript'; at: number; text: string }
  | { type: 'degraded'; at: number; reason: string }
  | { type: 'session_ended'; at: number };

/** The spec's `WebVoiceSession`. */
export interface WebVoiceSession {
  events(signal?: AbortSignal): AsyncGenerator<WebVoiceEvent, void, unknown>;
  sendAudio?(audio: Float32Array): Promise<void>;
  endUserTurn?(): Promise<void>;
  interrupt?(): Promise<void>;
  stop(): Promise<void>;
}

/** The spec's `WebVoiceSessionAdapter`: a chat adapter whose web UI has voice. */
export interface WebVoiceSessionAdapter extends ChatCapabilities {
  voiceModeControls(): VoiceModeControls;
  startVoiceSession(frame: Frame, options?: WebVoiceSessionOptions): Promise<PageVoiceSession>;
}

/** Result of a live capability probe of a voice-mode page. */
export interface VoiceModeProbe {
  /** The first start control found visible, or null. */
  startControl: string | null;
  /** Whether the audio tap is installed in the page (output capture possible). */
  tapInstalled: boolean;
}

/**
 * The first element matching `selector` that is visible, as a locator.
 *
 * Not `locator(selector).first()`: a provider page can keep a hidden twin of
 * a control ahead of the one shown. On 2026-11-17 chatgpt.com's voice mode
 * had two `[role="textbox"][aria-label="Type"]` boxes, the first hidden
 * (VMP-M7 probe-click report), so `.first().isVisible()` said "no composer"
 * while the box was on screen. Playwright's `filter({ visible: true })`
 * (https://playwright.dev/docs/api/class-locator#locator-filter) keeps only
 * the shown matches.
 */
export function visibleMatch(frame: Frame, selector: string): Locator {
  return frame.locator(selector).filter({ visible: true }).first();
}

/** The first of `candidates` with a visible match in `frame` now, or null. */
export async function firstVisible(frame: Frame, candidates: string[]): Promise<string | null> {
  for (const sel of candidates) {
    try {
      if (await visibleMatch(frame, sel).isVisible()) return sel;
    } catch {
      // An invalid selector for this engine is just not a match.
    }
  }
  return null;
}

/**
 * Check, without starting anything, whether the page offers a voice-mode
 * control and has the audio tap (the spec's live capability probe).
 */
export async function probeVoiceMode(
  frame: Frame,
  controls: VoiceModeControls,
): Promise<VoiceModeProbe> {
  const startControl = await firstVisible(frame, controls.start);
  let tapInstalled = true;
  try {
    await readAudioTap(frame);
  } catch {
    tapInstalled = false;
  }
  return { startControl, tapInstalled };
}

/**
 * Wording of a control the voice path must never answer: a login, a terms or
 * consent question, or a challenge (specs/Voice-Backend-System.md,
 * "Overlays"). A `dismiss` candidate whose selector or matched element says
 * any of it is not clicked.
 */
export const GATE_CONTROL_WORDS =
  /log\s*-?\s*in|sign\s*-?\s*(in|up)|terms|accept|agree|consent|verify|challenge|captcha|human|got it|continue with/i;

/**
 * Click each of `candidates` that is visible now, once, in order (the
 * controls' `dismiss` list). A candidate that is gone or not clickable is
 * skipped: an overlay that is not shown is not an error. A candidate whose
 * selector, or the matched element's label or text, has gate wording
 * ({@link GATE_CONTROL_WORDS}) is never clicked.
 *
 * @returns the candidates clicked
 */
export async function dismissOverlays(frame: Frame, candidates: string[]): Promise<string[]> {
  const clicked: string[] = [];
  for (const sel of candidates) {
    if (GATE_CONTROL_WORDS.test(sel)) continue;
    try {
      const loc = visibleMatch(frame, sel);
      if (await loc.isVisible()) {
        const label = `${(await loc.getAttribute('aria-label')) ?? ''} ${(await loc.innerText()) ?? ''}`;
        if (GATE_CONTROL_WORDS.test(label)) continue;
        await loc.click({ timeout: 3000 });
        clicked.push(sel);
      }
    } catch {
      // Not shown, or gone between the check and the click.
    }
  }
  return clicked;
}

/** Text of the last element matching `selector`, trimmed, or null. */
async function lastText(frame: Frame, selector: string | undefined): Promise<string | null> {
  if (!selector) return null;
  try {
    const loc = frame.locator(selector);
    const n = await loc.count();
    if (n === 0) return null;
    const text = (await loc.nth(n - 1).textContent()) ?? '';
    return text.trim() || null;
  } catch {
    return null;
  }
}

/** Wall-clock ms of the end of window `index`. */
function windowEnd(track: TapTrack, index: number): number {
  return windowTime(track, index) + AUDIBLE_WINDOW_S * 1000;
}

/**
 * Where an audible stretch of `track` starts and whether it has ended:
 * the first audible window at or after `fromMs`, then the first run of
 * `silenceMs` without one.
 */
export function audibleStretch(
  track: TapTrack,
  thresholdRms: number,
  silenceMs: number,
  fromMs?: number,
): { start: number; end: number | null } | null {
  const first = firstAudibleWindow(track, thresholdRms, fromMs);
  if (first < 0) return null;
  const quietWindows = Math.max(1, Math.ceil(silenceMs / (AUDIBLE_WINDOW_S * 1000)));
  let last = first;
  for (let i = first + 1; i < track.windowRms.length; i++) {
    if (track.windowRms[i] > thresholdRms) {
      last = i;
    } else if (i - last >= quietWindows) {
      return { start: windowTime(track, first), end: windowEnd(track, last) };
    }
  }
  return { start: windowTime(track, first), end: null };
}

/** A voice session on a page, driven through its controls. */
export class PageVoiceSession implements WebVoiceSession {
  readonly frame: Frame;
  readonly controls: VoiceModeControls;
  readonly startedAt: number;
  readonly startControl: string;
  private readonly options: Required<WebVoiceSessionOptions>;
  private stopped = false;

  private constructor(
    frame: Frame,
    controls: VoiceModeControls,
    startControl: string,
    startedAt: number,
    options: Required<WebVoiceSessionOptions>,
  ) {
    this.frame = frame;
    this.controls = controls;
    this.startControl = startControl;
    this.startedAt = startedAt;
    this.options = options;
  }

  /**
   * Start voice mode: wait for a start control, click it.
   *
   * @throws Error naming the candidates when none appears in time, or when the
   *   page has no audio tap
   */
  static async start(
    frame: Frame,
    controls: VoiceModeControls,
    options: WebVoiceSessionOptions = {},
  ): Promise<PageVoiceSession> {
    const opts: Required<WebVoiceSessionOptions> = {
      startTimeoutMs: options.startTimeoutMs ?? 15_000,
      pollMs: options.pollMs ?? 50,
      audibleRms: options.audibleRms ?? AUDIBLE_RMS_INT16,
      userSilenceMs: options.userSilenceMs ?? 300,
      replySilenceMs: options.replySilenceMs ?? 2000,
    };
    await readAudioTap(frame); // throws when the tap is missing
    await dismissOverlays(frame, controls.dismiss ?? []);
    const deadline = Date.now() + opts.startTimeoutMs;
    let control: string | null = null;
    while (!(control = await firstVisible(frame, controls.start))) {
      if (Date.now() > deadline) {
        throw new Error(
          `${controls.serviceId}: no voice-mode control appeared within ${opts.startTimeoutMs} ms ` +
            `(tried ${controls.start.join(', ')}; selectors ${controls.verification.status})`,
        );
      }
      await new Promise(r => setTimeout(r, 100));
    }
    await visibleMatch(frame, control).click();
    return new PageVoiceSession(frame, controls, control, Date.now(), opts);
  }

  /** What the tap has recorded so far (with the samples when `withPcm`). */
  snapshot(withPcm = false): Promise<TapSnapshot> {
    return readAudioTap(this.frame, withPcm);
  }

  /** The transcripts the page shows now (null where it shows none). */
  async transcripts(): Promise<{ user: string | null; assistant: string | null }> {
    return {
      user: await lastText(this.frame, this.controls.userTranscript),
      assistant: await lastText(this.frame, this.controls.assistantTranscript),
    };
  }

  /**
   * The session's events, from the tap and the DOM, until `stop()` or the
   * page goes away. One turn: user speech, then the reply; a second stretch of
   * speech or reply audio starts another turn's events.
   *
   * @param signal ends the stream (after the current poll) when aborted, so a
   *   caller can stop waiting for a page that never answers
   */
  async *events(signal?: AbortSignal): AsyncGenerator<WebVoiceEvent, void, unknown> {
    const o = this.options;
    yield { type: 'session_started', at: this.startedAt, control: this.startControl };
    let micSeen = 0;
    let userFrom: number | undefined;
    let userStarted = false;
    let replyFrom: number | undefined;
    let replyStarted = false;
    let lastUser: string | null = null;
    let lastAssistant: string | null = null;
    let errorsSeen = 0;
    while (!this.stopped && !signal?.aborted) {
      let snap: TapSnapshot;
      try {
        snap = await this.snapshot();
      } catch (err) {
        if (this.stopped) break;
        yield { type: 'degraded', at: Date.now(), reason: `audio tap unreadable: ${String(err)}` };
        break;
      }
      for (; micSeen < snap.microphones.length; micSeen++) {
        const m = snap.microphones[micSeen];
        yield { type: 'microphone_opened', at: m.openedAt, labels: m.labels };
      }
      const speech = audibleStretch(snap.input, o.audibleRms, o.userSilenceMs, userFrom);
      if (speech) {
        if (!userStarted) {
          userStarted = true;
          // The reply to this turn is the first audible output after the
          // speech starts; audio before it (a "listening" chime) is not one.
          if (!replyStarted && (replyFrom === undefined || speech.start > replyFrom)) {
            replyFrom = speech.start;
          }
          yield { type: 'user_speech_started', at: speech.start };
        }
        if (speech.end !== null) {
          yield { type: 'user_speech_ended', at: speech.end };
          userFrom = speech.end;
          userStarted = false;
        }
      }
      const reply: { start: number; end: number | null } | null =
        replyFrom === undefined
          ? null
          : audibleStretch(snap.output, o.audibleRms, o.replySilenceMs, replyFrom);
      if (reply) {
        if (!replyStarted) {
          replyStarted = true;
          yield { type: 'assistant_audio_started', at: reply.start };
        }
        if (reply.end !== null) {
          yield { type: 'assistant_audio_ended', at: reply.end };
          replyFrom = reply.end;
          replyStarted = false;
        }
      }
      const t = await this.transcripts();
      if (t.user && t.user !== lastUser) {
        lastUser = t.user;
        yield { type: 'user_transcript', at: Date.now(), text: t.user };
      }
      if (t.assistant && t.assistant !== lastAssistant) {
        lastAssistant = t.assistant;
        yield { type: 'assistant_transcript', at: Date.now(), text: t.assistant };
      }
      for (; errorsSeen < snap.errors.length; errorsSeen++) {
        const err = snap.errors[errorsSeen];
        // A refused worklet is a fallback (the tap says so in `recorder`), not a failure.
        if (!err.startsWith('worklet refused')) {
          yield { type: 'degraded', at: Date.now(), reason: `audio tap: ${err}` };
        }
      }
      await new Promise(r => setTimeout(r, o.pollMs));
    }
    yield { type: 'session_ended', at: Date.now() };
  }

  /** End voice mode: click a stop control if one is visible, stop the events. */
  async stop(): Promise<void> {
    if (this.stopped) return;
    this.stopped = true;
    try {
      const control = await firstVisible(this.frame, this.controls.stop);
      if (control) await visibleMatch(this.frame, control).click({ timeout: 2000 });
    } catch {
      // The page may already be closing; the browser is closed after this.
    }
  }
}
