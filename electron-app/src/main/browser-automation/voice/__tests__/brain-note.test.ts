/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The thinking assistant's note in a browser voice conversation
 * (../voice-browser.ts `brainNote`; the latency bench's `brain_bench.py
 * --browser`, VMP-M11): the note is typed into the same voice conversation
 * through the side channel once it has arrived and the page's reply has been
 * quiet for the grace period, and the turn reports when the page answered it
 * aloud (`note_first_audible`, the conductor's `note_audible`).
 *
 * What runs for real: Chromium (Playwright's headless shell, the local page's
 * `playwright-defaults` posture) with its fake capture device playing a
 * `say -o` WAV, the page's getUserMedia and Web Audio, the in-page audio tap,
 * the side channel's typing, the local test page's HTTP server, the audio
 * device monitor, and the driver's command-line parsing and stdin reader.
 *
 * Stand-ins, and why each is justified:
 * - The local voice test page (../local-test-page/) replaces Grok and
 *   ChatGPT: provider pages need the operator's signed-in profile and an
 *   approved run on m1-mini (VMP-M7), and they answer at times nobody knows.
 *   The page accepts a message typed during voice mode and answers it aloud
 *   after a set delay, as grok.com's and chatgpt.com's voice modes were
 *   observed to (2026-11-03, 2026-11-17), and records its own ground truth
 *   (`window.__voiceTestPage.events`: when the message was typed and when
 *   the page started its answer) that the backend never reads. So the
 *   measured stages are checked against an independent record.
 * - The brain is a promise that resolves with a fixed note after a set delay
 *   from the true end of speech: what is under test is when the note is
 *   delivered and how its answer is timed, not the agent (the brain's own
 *   path, brain.py over ACP, is exercised end to end by the latency bench's
 *   tests/test_brain_browser.py).
 *
 * Isolation as in browser-voice-backend.test.ts: the page's microphone is
 * Chromium's fake device, and nothing is played aloud (--mute-audio,
 * --disable-audio-output). macOS only: the fixtures come from `say -o`.
 */

import { test, expect } from '@playwright/test';
import type { Page } from 'playwright';
import { execFileSync } from 'child_process';
import { mkdtempSync, rmSync } from 'fs';
import { tmpdir } from 'os';
import { join } from 'path';
import { PassThrough } from 'stream';
import { readWav, speechBounds } from '../fake-microphone.js';
import { LOCAL_TEST_PAGE_CONTROLS, startVoiceTestPage } from '../local-test-page/server.js';
import {
  type VoiceTurnLiveEvent,
  type VoiceTurnReport,
  resolveVoiceBrowserExecutable,
  runVoiceTurn,
} from '../voice-browser.js';
import { noteFromLines, parseArgs } from '../turn-cli.js';

const QUESTION = 'Which branch is the platform repo on?';
const REPLY = 'Let me check.';
const NOTE = '[from the agent] The platform repo is on the dev branch.';
const NOTE_REPLY = 'The platform repository is on the dev branch.';
const SILENCE_MS = 600;
const REPLY_DELAY_MS = 300;
const NOTE_REPLY_DELAY_MS = 400;
const GRACE_MS = 600;

let dir: string;
let questionWav: string;
let replyWav: string;
let noteReplyWav: string;

function sayWav(path: string, text: string): void {
  const aiff = `${path}.aiff`;
  execFileSync('/usr/bin/say', ['-v', 'Samantha', '-o', aiff, text]);
  execFileSync('/usr/bin/afconvert', ['-f', 'WAVE', '-d', 'LEI16@16000', '-c', '1', aiff, path]);
  rmSync(aiff);
}

interface PageRecord {
  events: Array<{ name: string; at: number; text?: string }>;
  errors: string[];
}

/**
 * One turn with a note that resolves `noteDelayS` after the true end of
 * speech (null: resolves with no note), against the test page.
 */
async function noteTurn(
  noteDelayS: number,
  note: string | null = NOTE,
): Promise<{ report: VoiceTurnReport; page: PageRecord; live: VoiceTurnLiveEvent[] }> {
  const server = await startVoiceTestPage(replyWav, { noteReplyWavPath: noteReplyWav });
  const live: VoiceTurnLiveEvent[] = [];
  let resolveNote!: (text: string | null) => void;
  const notePromise = new Promise<string | null>(r => {
    resolveNote = r;
  });
  let page: PageRecord = { events: [], errors: [] };
  try {
    const report = await runVoiceTurn({
      controls: LOCAL_TEST_PAGE_CONTROLS,
      url: server.url({
        play: 'webaudio',
        silenceMs: SILENCE_MS,
        replyDelayMs: REPLY_DELAY_MS,
        userText: QUESTION,
        replyText: REPLY,
        noteReplyDelayMs: NOTE_REPLY_DELAY_MS,
        noteReplyText: NOTE_REPLY,
      }),
      wavPath: questionWav,
      outDir: join(dir, `out-${Date.now()}`),
      replyTimeoutMs: 15_000,
      browser: {
        posture: 'playwright-defaults',
        window: 'headless',
        executablePath: resolveVoiceBrowserExecutable({}, 'headless'),
      },
      brainNote: { note: notePromise, graceMs: GRACE_MS, waitMs: 30_000, replyWaitMs: 8000 },
      onEvent: ev => {
        live.push(ev);
        // The stand-in brain: its note, a set delay after the true end of speech.
        const wait = Math.max(0, ev.at * 1000 + noteDelayS * 1000 - Date.now());
        setTimeout(() => resolveNote(note), wait);
      },
      beforeClose: async (p: Page) => {
        page = await p.evaluate(
          () => (window as unknown as { __voiceTestPage: PageRecord }).__voiceTestPage,
        );
      },
    });
    return { report, page, live };
  } finally {
    await server.close();
  }
}

const at = (page: PageRecord, name: string) => page.events.find(e => e.name === name);

test.describe('a thinking assistant note in a browser voice conversation', () => {
  test.skip(process.platform !== 'darwin', 'fixtures use say -o and the device check pmset(1)');

  test.beforeAll(() => {
    dir = mkdtempSync(join(tmpdir(), 'ah-voice-note-'));
    questionWav = join(dir, 'question.wav');
    replyWav = join(dir, 'reply.wav');
    noteReplyWav = join(dir, 'note-reply.wav');
    sayWav(questionWav, QUESTION);
    sayWav(replyWav, REPLY);
    sayWav(noteReplyWav, NOTE_REPLY);
  });

  test.afterAll(() => {
    if (dir) rmSync(dir, { recursive: true, force: true });
  });

  test('a note ready during the reply waits for it and the grace; its answer is timed from the page', async () => {
    test.setTimeout(90_000);
    // Ready 1.2 s after the end of speech: the page's reply (0.9 s after the
    // end of speech, about 0.8 s long) is still playing.
    const { report, page, live } = await noteTurn(1.2);
    expect(report.problems).toEqual([]);
    expect(page.errors).toEqual([]);
    const s = report.stages;
    const n = report.brain_note!;
    expect(n.not_typed).toBeNull();
    expect(n.text).toBe(NOTE);
    // The live true end is the report's (the bench asks the brain at it).
    expect(live).toHaveLength(1);
    expect(Math.abs(live[0].at - s.true_speech_end!)).toBeLessThan(0.002);
    expect(Math.abs(live[0].input_onset - s.input_onset!)).toBeLessThan(0.002);

    // Delivered once the reply had been quiet for the grace, not before.
    const replyEnded = at(page, 'reply_ended')!.at / 1000;
    expect(n.ready_at!).toBeLessThan(replyEnded);
    expect(n.quiet_since!).toBeGreaterThan(replyEnded - 0.4);
    expect(n.injected_at! - n.quiet_since!).toBeGreaterThanOrEqual(GRACE_MS / 1000);
    expect(n.injected_at! - n.quiet_since!).toBeLessThan(GRACE_MS / 1000 + 0.3);
    expect(Math.abs(s.reply_last_audible! - n.quiet_since!)).toBeLessThan(0.002);
    expect(n.audible_while_typing).toBe(false);

    // The page got the note as a typed message in the same voice
    // conversation, once, and answered it aloud.
    const typed = page.events.filter(e => e.name === 'typed_message');
    expect(typed.map(e => e.text)).toEqual([NOTE]);
    expect(typed[0].at / 1000).toBeGreaterThan(n.injected_at!);
    expect(typed[0].at / 1000).toBeLessThanOrEqual(n.sent_at! + 0.01);
    const sc = n.side_channel!;
    expect(sc).toMatchObject({
      composer: LOCAL_TEST_PAGE_CONTROLS.composer![0],
      voice_active_before: true,
      voice_active_after: true,
      in_conversation: true,
      answered_audibly: true,
      answered_in_text: true,
      assistant_after: NOTE_REPLY,
    });

    // note_first_audible is the page's answer to the note (its start plus the
    // file's leading silence), not the reply: within the tap's 20 ms windows
    // and the audio clock.
    const notePlay = at(page, 'note_reply_play')!.at / 1000;
    const onset = speechBounds(readWav(noteReplyWav))!.onset;
    expect(n.first_audible!).toBeGreaterThan(notePlay + onset - 0.03);
    expect(n.first_audible!).toBeLessThan(notePlay + onset + 0.2);
    expect(n.first_audible! - n.sent_at!).toBeGreaterThan(NOTE_REPLY_DELAY_MS / 1000 - 0.05);
    const fe = report.from_true_end;
    expect(fe.note_first_audible).toBeCloseTo(n.first_audible! - s.true_speech_end!, 2);
    expect(fe.reply_first_audible!).toBeLessThan(fe.reply_last_audible!);
    expect(fe.reply_last_audible!).toBeLessThan(fe.note_injected!);
    expect(fe.note_injected!).toBeLessThan(fe.note_sent!);
    expect(fe.note_sent!).toBeLessThan(fe.note_first_audible!);
    expect(fe.note_first_audible!).toBeLessThan(fe.note_last_audible!);
    // The reply's own stages end before the note (the reply's audible length
    // is the reply file's, not the reply and the note's answer together).
    const replyS = speechBounds(readWav(replyWav))!;
    expect(Math.abs(report.reply.audible_s! - (replyS.end - replyS.onset))).toBeLessThan(0.1);
  });

  test('a note ready after the reply is typed as it arrives', async () => {
    test.setTimeout(90_000);
    const { report, page } = await noteTurn(4.0);
    expect(report.problems).toEqual([]);
    const n = report.brain_note!;
    const replyEnded = at(page, 'reply_ended')!.at / 1000;
    expect(n.ready_at!).toBeGreaterThan(replyEnded + GRACE_MS / 1000);
    // No further wait: the grace had passed when the note came.
    expect(n.injected_at! - n.ready_at!).toBeLessThan(0.25);
    expect(page.events.filter(e => e.name === 'typed_message').map(e => e.text)).toEqual([NOTE]);
    expect(n.first_audible!).toBeGreaterThan(n.sent_at!);
  });

  test('no note: nothing is typed and the reply is measured as without one', async () => {
    test.setTimeout(90_000);
    const { report, page } = await noteTurn(0.5, null);
    expect(report.problems).toEqual([]);
    const n = report.brain_note!;
    expect(n).toMatchObject({ text: null, not_typed: 'no note', injected_at: null, sent_at: null });
    expect(n.side_channel).toBeNull();
    expect(page.events.filter(e => e.name === 'typed_message')).toEqual([]);
    expect(report.from_true_end).toMatchObject({
      note_injected: null,
      note_sent: null,
      note_first_audible: null,
    });
    expect(report.stages.reply_last_audible).not.toBeNull();
  });

  test('the driver reads the note from one JSON line, and takes the note options', async () => {
    const line = async (text: string | null, end = false) => {
      const input = new PassThrough();
      const got = noteFromLines(input);
      if (text !== null) input.write(text);
      if (end) input.end();
      return got;
    };
    expect(await line('{"note": "the dev branch"}\n')).toBe('the dev branch');
    // Split across chunks: only a whole line counts.
    const input = new PassThrough();
    const got = noteFromLines(input);
    input.write('{"note": "the d');
    input.write('ev branch"}\n{"note": "ignored"}\n');
    expect(await got).toBe('the dev branch');
    for (const none of ['{"note": null}\n', '{"note": "  "}\n', 'not json\n', '{"other": 1}\n']) {
      expect(await line(none), none).toBeNull();
    }
    expect(await line(null, true)).toBeNull();

    const base = ['--service', 'local-test', '--wav', 'q.wav', '--reply-wav', 'r.wav'];
    const out = ['--report-json', 'r.json', '--out-dir', 'o'];
    const a = parseArgs([
      ...base,
      ...out,
      '--brain-note-stdin',
      '--events-stdout',
      '--note-grace-ms',
      '600',
      '--note-wait-ms',
      '90000',
      '--note-reply-wav',
      'n.wav',
      '--note-reply-delay-ms',
      '250',
    ]);
    expect(a).toMatchObject({
      brainNoteStdin: true,
      eventsStdout: true,
      noteGraceMs: 600,
      noteWaitMs: 90000,
      noteReplyDelayMs: 250,
    });
    expect(a.noteReplyWav).toMatch(/\/n\.wav$/);
    expect(() =>
      parseArgs([...base, ...out, '--brain-note-stdin', '--side-channel-text', 'x']),
    ).toThrow(/exclusive/);
    expect(() =>
      parseArgs([
        '--service',
        'grok',
        '--browser-profile',
        'p',
        '--wav',
        'q.wav',
        ...out,
        '--note-reply-wav',
        'n.wav',
      ]),
    ).toThrow(/local test page/);
  });
});
