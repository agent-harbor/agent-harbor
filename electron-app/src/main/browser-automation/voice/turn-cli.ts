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
 *     --service chatgpt --browser-profile default \
 *     --wav question.wav --report-json out/report.json --out-dir out
 *   node_modules/.bin/tsx electron-app/scripts/browser-voice-turn.ts \
 *     --service grok --browser-profile default --probe --report-json out/probe.json
 *
 * Options:
 *   --service S          local-test | chatgpt | gemini | grok
 *   --wav PATH           the user's utterance (16-bit PCM WAV)
 *   --report-json PATH   where to write the turn's report (VoiceTurnReport)
 *   --out-dir DIR        the fed WAV and the captured reply WAV go here
 *   --lead-silence S     silence before the speech (default 1.5)
 *   --reply-timeout-ms N give up waiting for the reply (default 60000)
 *   --headed             a visible browser window (default: a provider run's
 *                        window is offscreen, the local page's browser headless)
 *   --chrome             the installed Google Chrome (voice-browser.ts
 *                        installedChromeExecutable); exclusive with --executable
 *   --executable PATH    the Chromium binary (default: resolveChromiumExecutable)
 *   A provider run's browser is an ordinary end-user browser (voice-browser.ts,
 *   the `end-user` posture: headed, offscreen unless --headed, no automation
 *   tells); the local test page's keeps Playwright's defaults.
 *   --url URL            open this page instead of the service's start page
 *   local-test only:
 *   --reply-wav PATH     the reply the test page plays
 *   --play MODE          webaudio | element | rtc | element-muted | none (default webaudio)
 *   --silence-ms N       the page's end-of-turn silence (default 600)
 *   --reply-delay-ms N   the page's delay before replying (default 300)
 *   --user-text T, --reply-text T   the page's captions
 *   providers only (one of --browser-profile and --profile-dir is required):
 *   --browser-profile N  the managed Agent Browser Profile N, the one `ah ask
 *                        --browser-profile N` uses (managed-profile.ts); always
 *                        run on a temporary copy of the session store `ah
 *                        ask`'s engine uses, never in place
 *   --profile-dir DIR    a logged-in Chromium profile directory
 *   --copy-profile       run on a temporary copy of it (deleted afterwards)
 *   --probe              do not talk: describe the page (login status, bot
 *                        challenge, voice-like controls; provider-probe.ts)
 *   --side-channel-text T  after the reply, type T into the composer while
 *                        voice mode is on and report it (side-channel.ts)
 *   --probe-click        --probe, then click the start control once and
 *                        describe the page again (the microphone is silent);
 *                        refused, like a turn, unless signed in and free of a
 *                        challenge
 *   Every provider run checks the login first (provider-login.ts, the
 *   adapters' verifyLogin, read-only) and never starts voice mode on a page
 *   that is not signed in (`not_authenticated:` in the report's problems) or
 *   is held by a gate it does not answer (`challenge:`, `terms_gate:`,
 *   `consent_required:`).
 *
 * Exit status: 0 the turn is clean (or the probe ran), 1 the report lists
 * problems, 2 usage or start-up error (no report), 3 the managed profile is
 * not signed in for the service (`not_authenticated:` on stderr, no browser
 * started).
 */

import { mkdirSync, rmSync, writeFileSync } from 'fs';
import { dirname, resolve } from 'path';
import { createIsolatedProfileCopy } from '../profile-copy.js';
import {
  ManagedProfileNotAuthenticated,
  copyManagedSessionStore,
  refuseRestrictedProfileForRealChromium,
  resolveManagedProfile,
} from './managed-profile.js';
import { profileRootOfManagedChromiumDir } from '../site-modes.js';
import { voiceLoginCheckFor } from './provider-login.js';
import { probeProviderPage } from './provider-probe.js';
import { type TestPagePlayMode, startVoiceTestPage } from './local-test-page/server.js';
import { VOICE_SERVICES, voiceModeControlsFor } from './providers.js';
import { type VoiceBrowserOptions, runVoiceTurn } from './voice-browser.js';

/** Parsed command line. */
interface Args {
  service: string;
  wav: string;
  reportJson: string;
  outDir: string;
  leadSilence?: number;
  replyTimeoutMs?: number;
  headed: boolean;
  chrome: boolean;
  executable?: string;
  url?: string;
  replyWav?: string;
  play: TestPagePlayMode;
  silenceMs?: number;
  replyDelayMs?: number;
  userText?: string;
  replyText?: string;
  profileDir?: string;
  browserProfile?: string;
  copyProfile: boolean;
  probe: boolean;
  probeClick: boolean;
  sideChannelText?: string;
}

const FLAGS = new Set(['--headed', '--chrome', '--copy-profile', '--probe', '--probe-click']);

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
  const probe = raw.has('--probe') || raw.has('--probe-click');
  const args: Args = {
    service,
    wav: probe ? '' : resolve(need('--wav')),
    reportJson: resolve(need('--report-json')),
    outDir: probe ? '' : resolve(need('--out-dir')),
    leadSilence: num('--lead-silence'),
    replyTimeoutMs: num('--reply-timeout-ms'),
    headed: raw.has('--headed'),
    chrome: raw.has('--chrome'),
    executable: raw.get('--executable'),
    url: raw.get('--url'),
    replyWav: raw.get('--reply-wav') ? resolve(raw.get('--reply-wav')!) : undefined,
    play,
    silenceMs: num('--silence-ms'),
    replyDelayMs: num('--reply-delay-ms'),
    userText: raw.get('--user-text'),
    replyText: raw.get('--reply-text'),
    profileDir: raw.get('--profile-dir') ? resolve(raw.get('--profile-dir')!) : undefined,
    browserProfile: raw.get('--browser-profile'),
    // A managed profile is never used in place.
    copyProfile: raw.has('--copy-profile') || raw.has('--browser-profile'),
    probe,
    probeClick: raw.has('--probe-click'),
    sideChannelText: raw.get('--side-channel-text'),
  };
  if (args.chrome && args.executable) {
    throw new Error('--chrome and --executable are exclusive');
  }
  if (args.profileDir && args.browserProfile) {
    throw new Error('--profile-dir and --browser-profile are exclusive');
  }
  if (probe && service === 'local-test') {
    throw new Error('--probe is for provider pages');
  }
  if (service === 'local-test' && !args.replyWav) {
    throw new Error('--reply-wav is required for the local test page');
  }
  if (service !== 'local-test' && !args.profileDir && !args.browserProfile) {
    // A provider run uses an account; which profile carries it is the
    // operator's decision, so there is no default.
    throw new Error(
      `--browser-profile or --profile-dir is required for ${service} (the operator's signed-in profile)`,
    );
  }
  return args;
}

/**
 * The profile a provider run used, as reports record it: a managed Agent
 * Browser Profile's session store (`root`: the Electron session store `ah
 * ask`'s engine uses; `default`: its `Default/`; managed-profile.ts), or a
 * `--profile-dir`.
 */
export type ProfileSource =
  | { kind: 'managed'; store: 'root' | 'default' }
  | { kind: 'profile-dir' };

/**
 * The voice browser's posture and window for a parsed command line: a
 * provider run is always `end-user` (offscreen, or visible with `--headed`);
 * the local test page keeps `playwright-defaults` (headless, or visible with
 * `--headed`), since nothing there judges the browser.
 */
export function voiceBrowserPostureFor(
  args: Pick<Args, 'service' | 'headed'>,
): Pick<VoiceBrowserOptions, 'posture' | 'window'> {
  if (args.service === 'local-test') {
    return { posture: 'playwright-defaults', window: args.headed ? 'visible' : 'headless' };
  }
  return { posture: 'end-user', window: args.headed ? 'visible' : 'offscreen' };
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
  const profileDir = args.profileDir;
  let profileCopy: string | null = null;
  // Where the browser's profile came from, for the report (never the
  // profile's name, which may be an account name).
  let profileSource: ProfileSource | null = profileDir ? { kind: 'profile-dir' } : null;
  if (args.browserProfile) {
    try {
      const profile = resolveManagedProfile(args.service, args.browserProfile);
      const copy = copyManagedSessionStore(profile);
      profileCopy = copy.userDataDir;
      profileSource = { kind: 'managed', store: copy.store };
      process.stderr.write(
        `browser-voice-turn: managed profile "${profile.name}": copied the ${copy.store} session store\n`,
      );
    } catch (err) {
      process.stderr.write(`browser-voice-turn: ${(err as Error).message}\n`);
      return err instanceof ManagedProfileNotAuthenticated ? 3 : 2;
    }
  } else if (profileDir) {
    // A `--profile-dir` inside an Agent Browser Profile is bound by its
    // site modes like a `--browser-profile` (managed-profile.ts).
    const profileRoot = profileRootOfManagedChromiumDir(profileDir);
    if (profileRoot !== null) {
      try {
        refuseRestrictedProfileForRealChromium(profileRoot);
      } catch (err) {
        process.stderr.write(`browser-voice-turn: ${(err as Error).message}\n`);
        return 2;
      }
    }
  }
  if (!args.browserProfile && profileDir && args.copyProfile) {
    profileCopy = createIsolatedProfileCopy(profileDir, 'ah-voice-profile-');
  }
  const loginCheck = args.service === 'local-test' ? undefined : voiceLoginCheckFor(args.service);
  const page = args.service === 'local-test' ? await startVoiceTestPage(args.replyWav!) : null;
  try {
    if (args.probe) {
      const probe = await probeProviderPage({
        controls,
        url: args.url,
        loginCheck,
        click: args.probeClick,
        window: args.headed ? 'visible' : 'offscreen',
        channel: args.chrome ? 'chrome' : undefined,
        executablePath: args.executable,
        userDataDir: profileCopy ?? profileDir,
      });
      mkdirSync(dirname(args.reportJson), { recursive: true });
      writeFileSync(
        args.reportJson,
        `${JSON.stringify({ ...probe, profile_source: profileSource }, null, 1)}\n`,
      );
      for (const e of probe.errors) process.stderr.write(`browser-voice-turn: probe: ${e}\n`);
      return probe.errors.length || probe.isolation.problems.length ? 1 : 0;
    }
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
      loginCheck,
      sideChannelText: args.sideChannelText,
      browser: {
        ...voiceBrowserPostureFor(args),
        channel: args.chrome ? 'chrome' : undefined,
        executablePath: args.executable,
        userDataDir: profileCopy ?? profileDir,
      },
    });
    mkdirSync(dirname(args.reportJson), { recursive: true });
    writeFileSync(
      args.reportJson,
      `${JSON.stringify({ ...report, profile_source: profileSource }, null, 1)}\n`,
    );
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
