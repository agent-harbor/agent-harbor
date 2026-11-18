/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Serves the local voice test page (voice-test-page.html), its reply WAV and
 * the WAV it answers a typed message with, on 127.0.0.1, so the browser
 * voice backend can be tested end to end, and the latency bench can run
 * against it, without any provider login.
 */

import { createServer, type Server } from 'http';
import type { AddressInfo } from 'net';
import { readFileSync } from 'fs';
import { dirname, join } from 'path';
import { fileURLToPath } from 'url';
import type { VoiceModeControls } from '../web-voice-session.js';

const PAGE_PATH = join(dirname(fileURLToPath(import.meta.url)), 'voice-test-page.html');

/** How the test page plays its reply (see the page's header comment). */
export type TestPagePlayMode = 'webaudio' | 'element' | 'rtc' | 'element-muted' | 'none';

/** Query parameters of the test page. */
export interface TestPageParams {
  play?: TestPagePlayMode;
  /** Quiet this long ends the user's turn (ms, default 600). */
  silenceMs?: number;
  /** Wait this long after the turn ends before replying (ms, default 300). */
  replyDelayMs?: number;
  /** VAD threshold, RMS on the float scale (default 0.02). */
  vadRms?: number;
  /** Text the page shows as the user's transcript (it has no ASR). */
  userText?: string;
  /** Text the page shows as the assistant's transcript. */
  replyText?: string;
  /** Wait this long after a typed message before answering it aloud (ms, default 300). */
  noteReplyDelayMs?: number;
  /** Text the page shows as its answer to a typed message. */
  noteReplyText?: string;
}

/** A running test page server. */
export interface VoiceTestPageServer {
  origin: string;
  /** The page URL with these parameters. */
  url(params?: TestPageParams): string;
  close(): Promise<void>;
}

/** The controls of the test page, for PageVoiceSession / runVoiceTurn. */
export const LOCAL_TEST_PAGE_CONTROLS: VoiceModeControls = Object.freeze({
  serviceId: 'local-test',
  url: 'http://127.0.0.1/',
  start: ['button[aria-label="Start voice mode"]'],
  stop: ['button[aria-label="End voice mode"]'],
  composer: ['textarea[aria-label="Type a message"]'],
  userTranscript: '[data-role="user-transcript"]',
  assistantTranscript: '[data-role="assistant-transcript"]',
  verification: {
    status: 'verified',
    source: 'electron-app/src/main/browser-automation/voice/local-test-page/voice-test-page.html',
  },
}) as VoiceModeControls;

/** Options of the test page server. */
export interface VoiceTestPageOptions {
  /**
   * A Content-Security-Policy header for the page, to test the audio tap on a
   * page that, like some providers', refuses `blob:` scripts (and with them the
   * tap's AudioWorklet module).
   */
  contentSecurityPolicy?: string;
  /**
   * The WAV the page answers a typed message with (default: the reply WAV).
   */
  noteReplyWavPath?: string;
}

/**
 * Serve the test page with `replyWavPath` as its reply (and
 * `options.noteReplyWavPath` as its answer to a typed message), on an
 * ephemeral port of 127.0.0.1 (never another interface).
 */
export async function startVoiceTestPage(
  replyWavPath: string,
  options: VoiceTestPageOptions = {},
): Promise<VoiceTestPageServer> {
  const page = readFileSync(PAGE_PATH);
  const reply = readFileSync(replyWavPath);
  const noteReply = options.noteReplyWavPath ? readFileSync(options.noteReplyWavPath) : reply;
  const server: Server = createServer((req, res) => {
    const path = new URL(req.url ?? '/', 'http://127.0.0.1').pathname;
    if (path === '/') {
      res.writeHead(200, {
        'content-type': 'text/html; charset=utf-8',
        'cache-control': 'no-store',
        ...(options.contentSecurityPolicy
          ? { 'content-security-policy': options.contentSecurityPolicy }
          : {}),
      });
      res.end(page);
    } else if (path === '/reply.wav') {
      res.writeHead(200, { 'content-type': 'audio/wav', 'cache-control': 'no-store' });
      res.end(reply);
    } else if (path === '/note-reply.wav') {
      res.writeHead(200, { 'content-type': 'audio/wav', 'cache-control': 'no-store' });
      res.end(noteReply);
    } else {
      res.writeHead(404, { 'content-type': 'text/plain' });
      res.end('not found');
    }
  });
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => resolve());
  });
  const origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  return {
    origin,
    url(params: TestPageParams = {}) {
      const q = new URLSearchParams();
      if (params.play) q.set('play', params.play);
      if (params.silenceMs !== undefined) q.set('silence_ms', String(params.silenceMs));
      if (params.replyDelayMs !== undefined) q.set('reply_delay_ms', String(params.replyDelayMs));
      if (params.vadRms !== undefined) q.set('vad_rms', String(params.vadRms));
      if (params.userText) q.set('user_text', params.userText);
      if (params.replyText) q.set('reply_text', params.replyText);
      if (params.noteReplyDelayMs !== undefined) {
        q.set('note_reply_delay_ms', String(params.noteReplyDelayMs));
      }
      if (params.noteReplyText) q.set('note_reply_text', params.noteReplyText);
      const s = q.toString();
      return `${origin}/${s ? `?${s}` : ''}`;
    },
    close() {
      return new Promise<void>(resolve => {
        server.closeAllConnections?.();
        server.close(() => resolve());
      });
    },
  };
}
