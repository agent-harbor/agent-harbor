/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * One turn of the browser voice-dialogue backend, as a command: the latency
 * bench's browser driver (PoC/voice-mode/latency/browser_bench.py), run by
 * electron-app/scripts/browser-voice-turn.ts. A library module so tests and
 * other callers can parse and run it without a subprocess.
 *
 * Usage (from the repository root):
 *   node_modules/.bin/tsx electron-app/scripts/browser-voice-turn.ts \
 *     --service local-test --wav question.wav --reply-wav reply.wav \
 *     --report-json out/report.json --out-dir out
 *   node_modules/.bin/tsx electron-app/scripts/browser-voice-turn.ts \
 *     --service chatgpt --profile-dir <logged-in profile> --copy-profile --headed \
 *     --wav question.wav --report-json out/report.json --out-dir out
 *
 * Options:
 *   --service S          local-test | chatgpt | gemini | grok
 *   --wav PATH           the user's utterance (16-bit PCM WAV)
 *   --report-json PATH   where to write the turn's report (VoiceTurnReport)
 *   --out-dir DIR        the fed WAV and the captured reply WAV go here
 *   --lead-silence S     silence before the speech (default 1.5)
 *   --reply-timeout-ms N give up waiting for the reply (default 60000)
 *   --headed             a visible browser (provider pages may need one)
 *   --executable PATH    the Chromium binary (default: resolveChromiumExecutable)
 *   --url URL            open this page instead of the service's start page
 *   local-test only:
 *   --reply-wav PATH     the reply the test page plays
 *   --play MODE          webaudio | element | rtc | element-muted | none (default webaudio)
 *   --silence-ms N       the page's end-of-turn silence (default 600)
 *   --reply-delay-ms N   the page's delay before replying (default 300)
 *   --user-text T, --reply-text T   the page's captions
 *   providers only:
 *   --profile-dir DIR    a logged-in Chromium profile (required; never a default)
 *   --copy-profile       run on a temporary copy of it (deleted afterwards)
 *
 * Exit status: 0 the turn is clean, 1 the report lists problems, 2 usage or
 * start-up error (no report).
 */

import { mkdirSync, rmSync, writeFileSync } from 'fs';
import { dirname, resolve } from 'path';
import { createIsolatedProfileCopy } from '../profile-copy.js';
import { type TestPagePlayMode, startVoiceTestPage } from './local-test-page/server.js';
import { VOICE_SERVICES, voiceModeControlsFor } from './providers.js';
import { runVoiceTurn } from './voice-browser.js';

/** Parsed command line. */
interface Args {
  service: string;
  wav: string;
  reportJson: string;
  outDir: string;
  leadSilence?: number;
  replyTimeoutMs?: number;
  headed: boolean;
  executable?: string;
  url?: string;
  replyWav?: string;
  play: TestPagePlayMode;
  silenceMs?: number;
  replyDelayMs?: number;
  userText?: string;
  replyText?: string;
  profileDir?: string;
  copyProfile: boolean;
}

const FLAGS = new Set(['--headed', '--copy-profile']);

/** Parse `argv` (without node and the script). Throws on a usage error. */
export function parseArgs(argv: string[]): Args {
  const raw = new Map<string, string>();
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (!a.startsWith('--')) throw new Error(`unexpected argument ${a}`);
    if (FLAGS.has(a)) {
      raw.set(a, 'true');
    } else {
      const v = argv[++i];
      if (v === undefined) throw new Error(`${a} needs a value`);
      raw.set(a, v);
    }
  }
  const num = (k: string) => {
    const v = raw.get(k);
    if (v === undefined) return undefined;
    const n = Number(v);
    if (!Number.isFinite(n) || n < 0) throw new Error(`${k} must be a non-negative number`);
    return n;
  };
  const need = (k: string) => {
    const v = raw.get(k);
    if (!v) throw new Error(`${k} is required`);
    return v;
  };
  const service = need('--service');
  if (!(VOICE_SERVICES as readonly string[]).includes(service)) {
    throw new Error(`--service must be one of ${VOICE_SERVICES.join(', ')}`);
  }
  const play = (raw.get('--play') ?? 'webaudio') as TestPagePlayMode;
  if (!['webaudio', 'element', 'rtc', 'element-muted', 'none'].includes(play)) {
    throw new Error('--play must be webaudio, element, rtc, element-muted or none');
  }
  const args: Args = {
    service,
    wav: resolve(need('--wav')),
    reportJson: resolve(need('--report-json')),
    outDir: resolve(need('--out-dir')),
    leadSilence: num('--lead-silence'),
    replyTimeoutMs: num('--reply-timeout-ms'),
    headed: raw.has('--headed'),
    executable: raw.get('--executable'),
    url: raw.get('--url'),
    replyWav: raw.get('--reply-wav') ? resolve(raw.get('--reply-wav')!) : undefined,
    play,
    silenceMs: num('--silence-ms'),
    replyDelayMs: num('--reply-delay-ms'),
    userText: raw.get('--user-text'),
    replyText: raw.get('--reply-text'),
    profileDir: raw.get('--profile-dir') ? resolve(raw.get('--profile-dir')!) : undefined,
    copyProfile: raw.has('--copy-profile'),
  };
  if (service === 'local-test' && !args.replyWav) {
    throw new Error('--reply-wav is required for the local test page');
  }
  if (service !== 'local-test' && !args.profileDir) {
    // A provider run uses an account; which profile carries it is the
    // operator's decision, so there is no default.
    throw new Error(`--profile-dir is required for ${service} (a profile the operator logged in)`);
  }
  return args;
}

/** Run one turn as the command line says; returns the exit status. */
export async function main(argv: string[]): Promise<number> {
  let args: Args;
  try {
    args = parseArgs(argv);
  } catch (err) {
    process.stderr.write(`browser-voice-turn: ${(err as Error).message}\n`);
    return 2;
  }
  const controls = voiceModeControlsFor(args.service);
  const page = args.service === 'local-test' ? await startVoiceTestPage(args.replyWav!) : null;
  const profileCopy =
    args.profileDir && args.copyProfile
      ? createIsolatedProfileCopy(args.profileDir, 'ah-voice-profile-')
      : null;
  try {
    const url =
      args.url ??
      page?.url({
        play: args.play,
        silenceMs: args.silenceMs,
        replyDelayMs: args.replyDelayMs,
        userText: args.userText,
        replyText: args.replyText,
      });
    const report = await runVoiceTurn({
      controls,
      url,
      wavPath: args.wav,
      outDir: args.outDir,
      leadSilenceS: args.leadSilence,
      replyTimeoutMs: args.replyTimeoutMs,
      // The local page plays a known reply, so the capture can be checked.
      referenceReplyWav: args.service === 'local-test' ? args.replyWav : undefined,
      browser: {
        headless: !args.headed,
        executablePath: args.executable,
        userDataDir: profileCopy ?? args.profileDir,
      },
    });
    mkdirSync(dirname(args.reportJson), { recursive: true });
    writeFileSync(args.reportJson, `${JSON.stringify(report, null, 1)}\n`);
    for (const p of report.problems) process.stderr.write(`browser-voice-turn: ${p}\n`);
    return report.ok ? 0 : 1;
  } catch (err) {
    process.stderr.write(`browser-voice-turn: ${(err as Error).stack ?? err}\n`);
    return 2;
  } finally {
    await page?.close();
    if (profileCopy) rmSync(profileCopy, { recursive: true, force: true });
  }
}
