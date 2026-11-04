/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * End-to-end tests of the browser voice-dialogue backend (../voice-browser.ts)
 * against the local voice test page (../local-test-page/), plus unit tests of
 * its WAV, assertion-parsing and isolation helpers.
 *
 * What runs for real: Chromium (Playwright's cached build, headless), its fake
 * capture device playing a `say -o` WAV, the page's getUserMedia, Web Audio,
 * media elements and a local WebRTC loopback, the in-page audio tap, the HTTP
 * server, and `pmset -g assertions` sampling of the host's audio devices.
 *
 * Stand-in (justified): the local test page replaces ChatGPT, Gemini and Grok.
 * The provider pages need a logged-in account (the operator's step, VMP-M7)
 * and change without notice; the test page exercises the same browser
 * surfaces a provider's voice mode uses (microphone through getUserMedia, a
 * reply played through Web Audio, a media element, or a WebRTC remote stream)
 * and records its own ground truth (`window.__voiceTestPage.events`) that the
 * backend never reads, so the backend's measurements are checked against an
 * independent record. specs/Voice-Backend-System.md "Test Strategy" asks for
 * mocked provider pages in CI adapter tests.
 *
 * Isolation, asserted in every end-to-end test: the microphone the page
 * opened is Chromium's fake device (track label "Fake Default Audio Input",
 * every enumerated device fake), and no process of the browser ran CoreAudio
 * input or output during the run (CoreAudio's per-process objects, sampled by
 * ../coreaudio-io-monitor.py; pmset(1)'s device assertions are recorded too,
 * but another program's audio does not count). Nothing is played aloud: the
 * browser runs with --mute-audio and --disable-audio-output. Automation is
 * not hidden either: the page sees `navigator.webdriver === true` and the
 * browser's command line (CDP, returned only under it) has
 * `--enable-automation` and no AutomationControlled or user-agent switch.
 *
 * macOS only: the fixtures come from `say -o`, and the device check reads
 * CoreAudio's process objects and pmset(1).
 */

import { test, expect } from '@playwright/test';
import type { Page } from 'playwright';
import { execFileSync } from 'child_process';
import { mkdtempSync, rmSync } from 'fs';
import { tmpdir } from 'os';
import { join } from 'path';
import {
  type AudioDeviceReport,
  browserRootOf,
  noRealAudioDevice,
  parseAudioAssertions,
} from '../audio-device-monitor.js';
import { compareReply } from '../audio-compare.js';
import {
  encodeWav,
  fakeMicrophoneArgs,
  padWithSilence,
  parseWav,
  readWav,
  speechBounds,
  SILENT_OUTPUT_ARGS,
} from '../fake-microphone.js';
import {
  LOCAL_TEST_PAGE_CONTROLS,
  type TestPagePlayMode,
  type VoiceTestPageOptions,
  startVoiceTestPage,
} from '../local-test-page/server.js';
import {
  isolationProblems,
  launchVoiceBrowser,
  runVoiceTurn,
  voiceBrowserArgs,
  voiceBrowserLaunchOptions,
  type VoiceTurnReport,
} from '../voice-browser.js';
import { probeVoiceMode } from '../web-voice-session.js';
import { voiceModeControlsFor } from '../providers.js';
import { ChatGptAdapter } from '../../adapters/chatgpt/index.js';
import { GeminiAdapter } from '../../adapters/gemini/index.js';
import { GrokAdapter } from '../../adapters/grok/index.js';
import { parseArgs } from '../turn-cli.js';

const QUESTION = 'What is the capital of France?';
const REPLY = 'The capital of France is Paris.';
const SILENCE_MS = 600;
const REPLY_DELAY_MS = 300;

let dir: string;
let questionWav: string;
let replyWav: string;

/** say -o (never plays anything), then a 16 kHz PCM16 WAV, as the latency bench makes them. */
function sayWav(path: string, text: string): void {
  const aiff = `${path}.aiff`;
  execFileSync('say', ['-v', 'Samantha', '-o', aiff, text]);
  execFileSync('afconvert', ['-f', 'WAVE', '-d', 'LEI16@16000', '-c', '1', aiff, path]);
  rmSync(aiff);
}

test.describe('browser voice backend', () => {
  test.skip(process.platform !== 'darwin', 'fixtures use say -o and the device check pmset(1)');

  test.beforeAll(() => {
    dir = mkdtempSync(join(tmpdir(), 'ah-voice-test-'));
    questionWav = join(dir, 'question.wav');
    replyWav = join(dir, 'reply.wav');
    sayWav(questionWav, QUESTION);
    sayWav(replyWav, REPLY);
  });

  test.afterAll(() => {
    if (dir) rmSync(dir, { recursive: true, force: true });
  });

  test('parses a say WAV, finds its speech, and keeps it through padding and encoding', () => {
    const q = readWav(questionWav);
    expect(q.sampleRate).toBe(16000);
    expect(q.duration).toBeGreaterThan(1);
    const b = speechBounds(q)!;
    expect(b).not.toBeNull();
    expect(b.end - b.onset).toBeGreaterThan(1);
    const padded = parseWav(encodeWav(padWithSilence(q, 1.5, 2), q.sampleRate));
    expect(padded.duration).toBeCloseTo(q.duration + 3.5, 2);
    const pb = speechBounds(padded)!;
    expect(pb.onset).toBeCloseTo(b.onset + 1.5, 2);
    expect(pb.end).toBeCloseTo(b.end + 1.5, 2);
    // Silence alone has no speech, and a non-PCM16 file is refused.
    expect(speechBounds({ samples: new Float32Array(16000), sampleRate: 16000 })).toBeNull();
    const float = encodeWav(q.samples, q.sampleRate);
    float.writeUInt16LE(3, 20); // IEEE float
    expect(() => parseWav(float)).toThrow(/not 16-bit integer PCM/);
    expect(() => fakeMicrophoneArgs('/tmp/a%b.wav')).toThrow(/must not contain/);
    expect(fakeMicrophoneArgs('/tmp/q.wav')).toContain(
      '--use-file-for-fake-audio-capture=/tmp/q.wav%noloop',
    );
    expect(SILENT_OUTPUT_ARGS).toEqual(['--mute-audio', '--disable-audio-output']);
  });

  test('reads audio-out and audio-in resources from pmset assertions', () => {
    // A line as pmset printed it on m4 while a muted Chromium had the speakers open.
    const busy =
      '   pid 450(coreaudiod): [0x000177cf00019bad] 00:00:02 PreventUserIdleSystemSleep named: ' +
      '"com.apple.audio.BuiltInSpeakerDevice.context.preventuseridlesleep"  \n' +
      '\tResources: audio-out BuiltInSpeakerDevice\n' +
      '\tResources: audio-in BuiltInMicrophoneDevice audio-out External\n' +
      '   pid 70699(chrome-headless-shell): [0x1] 00:00:00 NoIdleSleepAssertion named: "Playing audio"\n';
    expect(parseAudioAssertions(busy)).toEqual({
      out: ['BuiltInSpeakerDevice', 'External'],
      in: ['BuiltInMicrophoneDevice'],
    });
    expect(parseAudioAssertions('Assertion status system-wide:\n   UserIsActive 1\n')).toEqual({
      out: [],
      in: [],
    });
  });

  test('flags a real microphone or the browser running audio IO as not isolated', () => {
    const root = '/b/Chrome for Testing.app';
    const quiet: AudioDeviceReport = {
      available: true,
      samples: 3,
      baseline: { out: [], in: [] },
      seen: { out: [], in: [] },
      busy: [],
      processes: { available: true, samples: 10, running: [] },
      errors: [],
    };
    expect(browserRootOf(`${root}/Contents/MacOS/Google Chrome for Testing`)).toBe(root);
    expect(browserRootOf('/c/chrome-headless-shell-mac-arm64/chrome-headless-shell')).toBe(
      '/c/chrome-headless-shell-mac-arm64',
    );
    expect(isolationProblems(['Fake Default Audio Input'], quiet, root)).toEqual([]);
    expect(noRealAudioDevice(quiet, root)).toBe(true);
    expect(isolationProblems(['MacBook Pro Microphone'], quiet, root)[0]).toMatch(
      /non-fake microphone/,
    );
    // The browser's audio service running output: not isolated, whatever pmset says.
    const helper = `${root}/Contents/Frameworks/X.framework/Helpers/Google Chrome for Testing Helper`;
    const ours = {
      ...quiet,
      processes: {
        available: true,
        samples: 10,
        running: [{ pid: 7, command: helper, input: false, output: true, firstAt: 1, lastAt: 2 }],
      },
    };
    expect(isolationProblems(['Fake Default Audio Input'], ours, root)[0]).toMatch(
      /the browser ran CoreAudio output \(pid 7/,
    );
    expect(noRealAudioDevice(ours, root)).toBe(false);
    // Another program on the host playing a sound (speaker busy in pmset) is not the run's.
    const other = {
      ...quiet,
      seen: { out: ['BuiltInSpeakerDevice'], in: [] },
      processes: {
        available: true,
        samples: 10,
        running: [
          { pid: 9, command: '/usr/bin/afplay', input: false, output: true, firstAt: 1, lastAt: 2 },
        ],
      },
    };
    expect(isolationProblems(['Fake Default Audio Input'], other, root)).toEqual([]);
    expect(noRealAudioDevice(other, root)).toBe(true);
    // Without the per-process source, a busy device cannot be attributed and counts.
    const unattributed = {
      ...other,
      processes: { available: false, error: 'not sampled', samples: 0, running: [] },
    };
    expect(isolationProblems(['Fake Default Audio Input'], unattributed, root)[0]).toMatch(
      /real audio device ran.*BuiltInSpeakerDevice/,
    );
    expect(noRealAudioDevice(unattributed, root)).toBe(false);
    expect(noRealAudioDevice({ ...quiet, available: false }, root)).toBe(false);
  });

  test('the voice browser does not hide automation', () => {
    // specs/Voice-Backend-System.md: no anti-bot bypass. Playwright's default
    // switches (--enable-automation, so navigator.webdriver is true) must stay
    // in force, and none of ours may hide automation or spoof the browser.
    const args = voiceBrowserArgs('/tmp/q.wav', ['--extra']);
    const launch = voiceBrowserLaunchOptions(true, '/bin/chrome', args);
    expect(launch).toEqual({ headless: true, executablePath: '/bin/chrome', args });
    expect(launch).not.toHaveProperty('ignoreDefaultArgs');
    for (const arg of args) {
      expect(arg).not.toMatch(/AutomationControlled|enable-automation|user-agent|webdriver/i);
    }
  });

  test('the driver refuses a provider run without an operator-chosen profile', () => {
    const base = ['--wav', 'q.wav', '--report-json', 'r.json', '--out-dir', 'o'];
    expect(() => parseArgs(['--service', 'chatgpt', ...base])).toThrow(
      /--browser-profile or --profile-dir is required/,
    );
    expect(() => parseArgs(['--service', 'local-test', ...base])).toThrow(/--reply-wav/);
    expect(() => parseArgs(['--service', 'claude', ...base])).toThrow(/--service must be/);
    expect(parseArgs(['--service', 'gemini', '--profile-dir', '/p', ...base]).profileDir).toBe(
      '/p',
    );
  });

  test('each provider adapter starts voice mode through its own controls', async () => {
    test.setTimeout(60_000);
    // Wiring only: a blank page carrying each adapter's first start candidate.
    // Whether the real provider page has that control is the live probe's job:
    // Grok's were observed on the signed-in page (2026-11-03), ChatGPT's and
    // Gemini's were not (the controls say "unverified").
    const browser = await launchVoiceBrowser({ wavPath: questionWav });
    // An https document (init scripts, and so the tap, do not reach data: URLs;
    // a secure context, as provider pages are), served by Playwright's router:
    // nothing leaves the machine.
    await browser.context.route('https://voice-wiring.invalid/**', route =>
      route.fulfill({ contentType: 'text/html', body: '<p>page</p>' }),
    );
    try {
      for (const adapter of [new ChatGptAdapter(), new GeminiAdapter(), new GrokAdapter()]) {
        const controls = adapter.voiceModeControls();
        expect(controls).toEqual(voiceModeControlsFor(adapter.serviceId));
        expect(controls.verification.status).toBe(
          adapter.serviceId === 'grok' ? 'verified' : 'unverified',
        );
        await browser.page.goto('https://voice-wiring.invalid/none');
        expect(await browser.page.evaluate(() => navigator.webdriver)).toBe(true);
        expect(await probeVoiceMode(browser.page.mainFrame(), controls)).toEqual({
          startControl: null,
          tapInstalled: true,
        });
        await expect(
          adapter.startVoiceSession(browser.page.mainFrame(), { startTimeoutMs: 300 }),
        ).rejects.toThrow(
          new RegExp(`no voice-mode control appeared.*${controls.verification.status}`),
        );
        await browser.page.goto('https://voice-wiring.invalid/voice');
        await browser.page.evaluate((sel: string) => {
          const b = document.createElement('button');
          for (const [, k, v] of sel.matchAll(/\[([\w-]+)[*^]?="([^"]+)"/g)) b.setAttribute(k, v);
          b.textContent = 'voice';
          b.onclick = () => document.body.setAttribute('data-clicked', '1');
          document.body.appendChild(b);
        }, controls.start[0]);
        expect((await probeVoiceMode(browser.page.mainFrame(), controls)).startControl).toBe(
          controls.start[0],
        );
        const session = await adapter.startVoiceSession(browser.page.mainFrame());
        expect(session.startControl).toBe(controls.start[0]);
        expect(await browser.page.getAttribute('body', 'data-clicked')).toBe('1');
        await session.stop();
      }
    } finally {
      await browser.close();
    }
  });

  /** Page-side ground truth (window.__voiceTestPage). */
  interface PageRecord {
    events: Array<{ name: string; at: number; speech_ms?: number; label?: string }>;
    errors: string[];
    /** `navigator.webdriver` as the page saw it (added by the test, not the page). */
    webdriver?: boolean;
    /**
     * The browser's command line (CDP Browser.getBrowserCommandLine, added by
     * the test), or the error: Chromium returns it only under
     * --enable-automation, so the error alone means automation was hidden.
     */
    commandLine?: string[] | string;
  }

  /** One turn against the test page, with its own record. */
  async function turn(
    play: TestPagePlayMode,
    opts: { server?: VoiceTestPageOptions; replyTimeoutMs?: number } = {},
  ): Promise<{ report: VoiceTurnReport; page: PageRecord }> {
    const server = await startVoiceTestPage(replyWav, opts.server);
    let page: PageRecord = { events: [], errors: [] };
    try {
      const report = await runVoiceTurn({
        controls: LOCAL_TEST_PAGE_CONTROLS,
        url: server.url({
          play,
          silenceMs: SILENCE_MS,
          replyDelayMs: REPLY_DELAY_MS,
          userText: QUESTION,
          replyText: REPLY,
        }),
        wavPath: questionWav,
        outDir: join(dir, `out-${play}-${Date.now()}`),
        replyTimeoutMs: opts.replyTimeoutMs ?? 15_000,
        beforeClose: async (p: Page) => {
          page = await p.evaluate(() => ({
            ...(window as unknown as { __voiceTestPage: PageRecord }).__voiceTestPage,
            webdriver: navigator.webdriver,
          }));
          page.commandLine = await browserCommandLine(p);
        },
      });
      return { report, page };
    } finally {
      await server.close();
    }
  }

  /** The browser's command line, or why Chromium would not return it. */
  async function browserCommandLine(p: Page): Promise<string[] | string> {
    const browser = p.context().browser();
    if (!browser) return 'no Browser object (persistent context)';
    const cdp = await browser.newBrowserCDPSession();
    try {
      const { arguments: argv } = await cdp.send('Browser.getBrowserCommandLine');
      return argv;
    } catch (err) {
      return String(err);
    } finally {
      await cdp.detach();
    }
  }

  const at = (page: PageRecord, name: string) => page.events.find(e => e.name === name);

  /**
   * Every end-to-end run: fake microphone only, no real audio device busy, and
   * automation not hidden from the page (navigator.webdriver true).
   */
  function expectIsolated(report: VoiceTurnReport, page: PageRecord): void {
    // Headless Chromium reports webdriver true even without --enable-automation,
    // so the command line is the check that bites; webdriver is what a page sees.
    expect(page.webdriver).toBe(true);
    expect(page.commandLine).toEqual(expect.arrayContaining(['--enable-automation']));
    for (const arg of page.commandLine as string[]) {
      expect(arg).not.toMatch(/AutomationControlled|user-agent/i);
    }
    expect(report.evidence.microphone_labels.length).toBeGreaterThan(0);
    for (const label of report.evidence.microphone_labels) expect(label).toMatch(/^Fake /);
    const devices = report.evidence.devices.filter(d => d.startsWith('audio'));
    expect(devices.length).toBeGreaterThan(0);
    for (const d of devices) expect(d).toMatch(/^audio(input|output):Fake /);
    // No process of this browser ran CoreAudio input or output (sampled
    // every 200 ms per process, and pmset's device assertions every 250 ms).
    const monitor = report.evidence.audio_devices!;
    expect(monitor.available).toBe(true);
    expect(monitor.samples).toBeGreaterThan(5);
    expect(monitor.processes.available).toBe(true);
    expect(monitor.processes.samples).toBeGreaterThan(5);
    const root = browserRootOf(report.evidence.browser);
    expect(monitor.processes.running.filter(p => p.command?.startsWith(root))).toEqual([]);
    expect(report.evidence.no_real_audio_device).toBe(true);
    if (monitor.processes.running.length || monitor.seen.out.length || monitor.seen.in.length) {
      test.info().annotations.push({
        type: 'host audio activity (other processes)',
        description: JSON.stringify({ seen: monitor.seen, processes: monitor.processes.running }),
      });
    }
    expect(report.evidence.args).toEqual(expect.arrayContaining([...SILENT_OUTPUT_ARGS]));
  }

  /**
   * The full check of a turn that should have a reply: the WAV was fed, the
   * page heard it, the captured reply is the reply file, the stages are sane.
   */
  function expectGoodTurn(
    report: VoiceTurnReport,
    page: PageRecord,
    clockToleranceS: number,
  ): void {
    expect(report.problems).toEqual([]);
    expect(report.ok).toBe(true);
    expectIsolated(report, page);
    expect(page.errors).toEqual([]);

    // The WAV was fed: the microphone audio began lead + onset after the page
    // opened the device, and lasted as long as the file's speech.
    const s = report.stages;
    const feedDelay = s.input_onset! - s.mic_opened!;
    expect(feedDelay).toBeGreaterThan(
      report.input.lead_silence_s + report.input.speech_onset_in_file_s - 0.05,
    );
    expect(feedDelay).toBeLessThan(
      report.input.lead_silence_s + report.input.speech_onset_in_file_s + 0.25,
    );
    // The last audible microphone window is near the true end, not exactly at
    // it: Chromium's capture processing (automatic gain control, noise
    // suppression, on by default as on provider pages) lifts or trims the
    // speech's quiet tail around the threshold (0.02-0.14 s observed on m4).
    expect(Math.abs(report.from_true_end.input_last_audible!)).toBeLessThanOrEqual(
      0.2 + clockToleranceS,
    );

    // The page heard it: its own VAD found speech of the file's length,
    // starting where the backend saw the microphone audio start.
    const speechStart = at(page, 'speech_start')!;
    const speechEnd = at(page, 'speech_end')!;
    expect(speechStart).toBeDefined();
    expect(speechEnd).toBeDefined();
    expect(Math.abs(speechEnd.speech_ms! / 1000 - report.input.speech_s)).toBeLessThan(0.15);
    expect(Math.abs(speechStart.at / 1000 - s.input_onset!)).toBeLessThan(0.08 + clockToleranceS);
    expect(Math.abs(speechEnd.at / 1000 - s.true_speech_end!)).toBeLessThan(0.08 + clockToleranceS);
    expect(report.transcript).toEqual({ user: QUESTION, assistant: REPLY });

    // The reply was captured, and it is the reply file.
    const reference = readWav(replyWav);
    const refBounds = speechBounds(reference)!;
    const captured = readWav(report.reply.captured_wav!);
    const match = compareReply(captured, reference);
    // Negative control: the same capture against the question.
    const control = compareReply(captured, readWav(questionWav));
    test.info().annotations.push({
      type: 'reply match',
      description:
        `reply ${match.correlation.toFixed(3)} (lag ${match.lagS} s), question ${control.correlation.toFixed(3)}; ` +
        `audible ${match.capturedS.toFixed(3)} s vs ${match.referenceS.toFixed(3)} s; ` +
        `end of speech -> first audible ${report.from_true_end.reply_first_audible} s`,
    });
    // Spectrogram correlation (audio-compare.ts): the same sentence scores
    // near 1 (WebRTC's Opus re-encoding costs a little), another sentence in
    // the same voice near 0.
    expect(match.correlation).toBeGreaterThan(0.8);
    expect(control.correlation).toBeLessThan(0.4);
    expect(Math.abs(match.capturedS - match.referenceS)).toBeLessThan(0.1);
    expect(Math.abs(report.reply.audible_s! - (refBounds.end - refBounds.onset))).toBeLessThan(0.1);

    // The stages are in order and agree with what the page did.
    expect(s.started).toBeLessThan(s.voice_control_clicked!);
    expect(s.voice_control_clicked!).toBeLessThanOrEqual(s.mic_opened! + 0.01);
    expect(s.mic_opened!).toBeLessThan(s.input_onset!);
    expect(s.input_onset!).toBeLessThan(s.true_speech_end!);
    expect(s.true_speech_end!).toBeLessThan(s.reply_first_audible!);
    expect(s.reply_first_audible!).toBeLessThan(s.reply_last_audible!);
    expect(s.reply_last_audible!).toBeLessThanOrEqual(s.finished);
    expect(s.pre_speech_audible).toBeNull();
    const replyPlay = at(page, 'reply_play')!.at / 1000;
    // First audible = when the page started the reply + the file's leading
    // silence, within the transport (WebRTC adds a jitter buffer) and clock.
    const expected = replyPlay + refBounds.onset;
    expect(s.reply_first_audible!).toBeGreaterThan(expected - 0.03 - clockToleranceS);
    expect(s.reply_first_audible!).toBeLessThan(expected + 0.2 + clockToleranceS);
    // From the true end: at least the page's end-of-turn silence and reply delay.
    expect(report.from_true_end.reply_first_audible!).toBeGreaterThan(
      (SILENCE_MS + REPLY_DELAY_MS) / 1000 - 0.05,
    );
    expect(report.from_true_end.reply_first_audible!).toBeLessThan(
      (SILENCE_MS + REPLY_DELAY_MS) / 1000 + refBounds.onset + 0.35 + clockToleranceS,
    );

    // The event stream saw the turn in order.
    const kinds = report.events.map(e => e.type);
    const order = [
      'session_started',
      'microphone_opened',
      'user_speech_started',
      'user_speech_ended',
      'assistant_audio_started',
      'assistant_audio_ended',
    ];
    const idx = order.map(k => kinds.indexOf(k as (typeof kinds)[number]));
    expect(idx.every(i => i >= 0)).toBe(true);
    expect([...idx].sort((a, b) => a - b)).toEqual(idx);
  }

  test('feeds the WAV and captures a Web Audio reply with sane stages', async () => {
    test.setTimeout(60_000);
    const { report, page } = await turn('webaudio');
    expectGoodTurn(report, page, 0);
    expect(report.reply.sources.map(src => src.kind)).toEqual(['webaudio']);
    expect(report.evidence.recorder).toBe('worklet');
  });

  test('feeds the WAV and captures a media element reply with sane stages', async () => {
    test.setTimeout(60_000);
    const { report, page } = await turn('element');
    expectGoodTurn(report, page, 0);
    expect(report.reply.sources.map(src => src.kind)).toEqual(['media-element']);
  });

  test('feeds the WAV and captures a WebRTC reply with sane stages', async () => {
    test.setTimeout(60_000);
    const { report, page } = await turn('rtc');
    expectGoodTurn(report, page, 0);
    expect(report.reply.sources.map(src => src.kind)).toEqual(['media-element-stream']);
  });

  test('falls back to a ScriptProcessor recorder when the page CSP refuses the worklet', async () => {
    test.setTimeout(60_000);
    const { report, page } = await turn('webaudio', {
      server: { contentSecurityPolicy: "script-src 'self' 'unsafe-inline'" },
    });
    expect(report.evidence.recorder).toBe('script-processor');
    // One 2048-frame buffer at 48 kHz (43 ms) of timestamp uncertainty.
    expectGoodTurn(report, page, 0.05);
  });

  test('a page that never replies is reported without a reply', async () => {
    test.setTimeout(60_000);
    const { report, page } = await turn('none', { replyTimeoutMs: 3000 });
    expect(report.ok).toBe(false);
    expect(report.problems).toEqual(
      expect.arrayContaining([
        'no complete reply within 3000 ms of the end of speech',
        'no audible reply was captured',
      ]),
    );
    expect(report.stages.reply_first_audible).toBeNull();
    expect(report.reply.captured_wav).toBeNull();
    // It still heard the user, through the fake microphone only.
    expect(at(page, 'speech_end')).toBeDefined();
    expect(report.stages.input_onset).not.toBeNull();
    expectIsolated(report, page);
  });

  test('a reply the page mutes is not captured', async () => {
    test.setTimeout(60_000);
    const { report, page } = await turn('element-muted', { replyTimeoutMs: 4000 });
    expect(at(page, 'reply_play')).toBeDefined();
    expect(report.stages.reply_first_audible).toBeNull();
    expect(report.reply.sources).toEqual([
      expect.objectContaining({ kind: 'media-element', skipped: 'muted by the page' }),
    ]);
    expectIsolated(report, page);
  });
});
