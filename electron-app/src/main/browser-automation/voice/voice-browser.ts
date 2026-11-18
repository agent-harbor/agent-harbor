/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The browser voice-dialogue backend's runner: start a Chromium whose
 * microphone is a WAV and whose speakers are muted, open a voice-mode page,
 * talk to it once, and report when each stage happened
 * (specs/Voice-Backend-System.md, virtual microphone mode + output capture).
 *
 * One run is one browser launch, because Chromium's fake capture file is
 * fixed on the command line: the profile (`userDataDir`) carries the login
 * between runs. A given profile is used in place and never deleted (the
 * caller copies a profile it must not modify). Without one the browser runs
 * on a profile nothing keeps (module documentation of {@link launchVoiceBrowser}).
 *
 * Launch posture (specs/Voice-Backend-System.md, "macOS Prototype: Fake
 * Capture Device and In-Page Output Tap", "The browser is an ordinary
 * end-user browser"; decided 2026-11-16 by Zahary Karadjov): a provider run's
 * browser is indistinguishable from a regular end-user browser, so a
 * provider has no basis to block it. The `end-user` posture (the default) is
 * a full Chromium-family build (Playwright's Chromium, the installed Google
 * Chrome, or a given executable; never the headless shell), headed, offscreen
 * unless asked to be visible, without `--enable-automation`, with Blink's
 * `AutomationControlled` off, and with the in-page tell removal `ah ask` uses
 * (`real-chromium.ts`). The `playwright-defaults` posture keeps Playwright's
 * defaults, headless shell included; it is for the local voice-mode test
 * page only, where nothing judges the browser.
 *
 * Stages, as wall-clock epoch seconds and as seconds from the true end of
 * speech (the latency bench's reference point, PoC/voice-mode/latency):
 *
 * - `mic_opened`: the page's getUserMedia resolved (the fake device starts
 *   playing the WAV now).
 * - `input_onset`: the first audible 20 ms window of the microphone audio the
 *   page received.
 * - `true_speech_end`: `input_onset` plus the speech's length in the file
 *   (the file's last audible window minus its first), i.e. when the last of
 *   the speech reached the page. File mode knows it exactly, as the
 *   conductor's file mode does.
 * - `input_last_audible`: the end of the last audible microphone window seen
 *   (a cross-check on `true_speech_end`).
 * - `reply_first_audible`: the first audible window the page played at or
 *   after `input_onset` (audio before it, such as a "listening" chime, is
 *   `pre_speech_audible`).
 * - `reply_last_audible`: the end of the reply's last audible window.
 *
 * "Audible" is the conductor's rule (20 ms windows, RMS > 300 on the int16
 * scale). The output is timed where the page renders it, before the output
 * device's own latency, as the conductor's "first audible" is timed where its
 * playback receives the audio.
 *
 * With a thinking assistant's note (`brainNote`; the latency bench's
 * `brain_bench.py --browser`, VMP-M11), the page plays the conductor's role
 * for the note (PoC/voice-mode/conductor, `NoteScheduler`): the note is typed
 * into the same voice conversation through the side channel
 * (side-channel.ts) once it has arrived, the page's reply to the speech has
 * started, and the page's output has been quiet for the grace period (the
 * conductor's `--note-grace`, 0.6 s), so it never lands on top of the reply
 * (specs/Voice-Channel.md, "Manager Thinking Assistant Contract": the
 * finding follows a holding reply, and nothing is cut off). Its stages:
 *
 * - `note_injected`: the delivery decision, when the note is handed to the
 *   side channel (the conductor's `note_injected`, when it hands the note to
 *   its talker); the side channel then finds the composer and types (its
 *   `typing_started_at`), so `note_sent` − `note_injected` is the cost of
 *   delivering the note through the page;
 * - `note_sent`: the typed message sent (Enter);
 * - `note_first_audible`: the first audible window the page played at or
 *   after `note_sent` (the conductor's `note_audible`);
 * - `note_last_audible`: the end of the last audible window.
 *
 * The reply's own stages then end before `note_injected`.
 */

import { chromium } from 'playwright';
import type { BrowserContext, Frame, Page } from 'playwright';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from 'fs';
import { homedir, tmpdir } from 'os';
import { join } from 'path';
import {
  AUTOMATION_CONTROLLED_DISABLED_ARG,
  OFFSCREEN_WINDOW_ARGS,
  REAL_CHROMIUM_DROPPED_DEFAULT_ARGS,
  addEndUserInitScripts,
  assertNoRemoteDebuggingPort,
  moveWindowOffscreen,
  realChromiumArgs,
} from '../../real-chromium.js';
import {
  AudioDeviceMonitor,
  type AudioDeviceReport,
  browserAudioProcesses,
  browserRootOf,
  noRealAudioDevice,
} from './audio-device-monitor.js';
import { compareReply, type ReplyMatch } from './audio-compare.js';
import {
  type TapSnapshot,
  firstAudibleWindow,
  installAudioTap,
  lastAudibleWindow,
  readAudioTap,
  trackSamples,
  windowTime,
} from './audio-tap.js';
import {
  AUDIBLE_RMS_INT16,
  AUDIBLE_WINDOW_S,
  AUTOPLAY_ARGS,
  SILENT_OUTPUT_ARGS,
  encodeWav,
  fakeMicrophoneArgs,
  padWithSilence,
  readWav,
  speechBounds,
} from './fake-microphone.js';
import type { VoiceLoginStatus } from './provider-login.js';
import {
  type SideChannelResult,
  type TextBox,
  describeTextBoxes,
  typeDuringVoice,
} from './side-channel.js';
import {
  PageVoiceSession,
  type VoiceModeControls,
  type WebVoiceEvent,
} from './web-voice-session.js';

/** Report schema identifier (bumped on incompatible changes). */
export const VOICE_TURN_SCHEMA = 'agent-harbor.browser-voice-turn.v1';

/** Whether `executablePath` is Chromium's headless shell (`chrome-headless-shell`, `headless_shell`). */
export function isHeadlessShell(executablePath: string): boolean {
  return /headless[-_]shell/i.test(executablePath);
}

/**
 * The installed Google Chrome (stable channel), at the places Playwright's
 * `channel: 'chrome'` looks for it (playwright-core
 * `server/registry/index.js`, `_createChromiumChannel("chrome", …)`); null
 * when it is not installed. The executable path, not the channel, is what a
 * voice run passes on, because the audio isolation check finds the browser's
 * processes by it (`browserRootOf`).
 *
 * @see https://playwright.dev/docs/browsers#google-chrome--microsoft-edge
 */
export function installedChromeExecutable(
  platform: NodeJS.Platform = process.platform,
  env: NodeJS.ProcessEnv = process.env,
  exists: (path: string) => boolean = existsSync,
): string | null {
  let candidates: string[];
  if (platform === 'darwin') {
    candidates = ['/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'];
  } else if (platform === 'linux') {
    candidates = ['/opt/google/chrome/chrome'];
  } else if (platform === 'win32') {
    candidates = [env.LOCALAPPDATA, env.PROGRAMFILES, env['PROGRAMFILES(X86)']]
      .filter((prefix): prefix is string => Boolean(prefix))
      .map(prefix => `${prefix}\\Google\\Chrome\\Application\\chrome.exe`);
  } else {
    candidates = [];
  }
  return candidates.find(path => exists(path)) ?? null;
}

/**
 * The Chromium to drive: `PLAYWRIGHT_CHROMIUM_EXECUTABLE` when set and of the
 * kind asked for (a headless shell there is skipped when the full browser is
 * wanted), else Playwright's own browser for this Playwright version when
 * installed, else the newest browser of the same kind in Playwright's cache
 * (a newer revision left by another Playwright version works the same for
 * this purpose). Null when none is found.
 *
 * @param headless prefer the headless shell (true) or the full browser
 */
export function resolveChromiumExecutable(headless: boolean): string | null {
  const fromEnv = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE;
  if (fromEnv && (headless || !isHeadlessShell(fromEnv))) return fromEnv;
  try {
    const own = chromium.executablePath();
    if (own && existsSync(own) && (headless || !isHeadlessShell(own))) return own;
  } catch {
    // Playwright throws when its browser registry has no entry; fall through.
  }
  const cache =
    process.env.PLAYWRIGHT_BROWSERS_PATH ||
    (process.platform === 'darwin'
      ? join(homedir(), 'Library', 'Caches', 'ms-playwright')
      : join(homedir(), '.cache', 'ms-playwright'));
  if (!existsSync(cache)) return null;
  const prefix = headless ? 'chromium_headless_shell-' : 'chromium-';
  const revisions = readdirSync(cache)
    .filter(d => d.startsWith(prefix) && /^\d+$/.test(d.slice(prefix.length)))
    .sort((a, b) => Number(b.slice(prefix.length)) - Number(a.slice(prefix.length)));
  for (const dir of revisions) {
    const candidates =
      process.platform === 'darwin'
        ? headless
          ? [
              'chrome-headless-shell-mac-arm64/chrome-headless-shell',
              'chrome-headless-shell-mac-x64/chrome-headless-shell',
            ]
          : [
              'chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing',
              'chrome-mac/Chromium.app/Contents/MacOS/Chromium',
            ]
        : headless
          ? ['chrome-headless-shell-linux64/chrome-headless-shell', 'chrome-linux/headless_shell']
          : ['chrome-linux64/chrome', 'chrome-linux/chrome'];
    for (const rel of candidates) {
      const p = join(cache, dir, rel);
      if (existsSync(p)) return p;
    }
  }
  return null;
}

/**
 * How the voice browser presents itself (module documentation):
 * `end-user` for every provider run, `playwright-defaults` only for the
 * local voice-mode test page.
 */
export type VoiceBrowserPosture = 'end-user' | 'playwright-defaults';

/**
 * Where the browser's window is: `offscreen` (headed, minimized at once:
 * `real-chromium.ts` `moveWindowOffscreen`), `visible` (headed, on the
 * screen) or `headless` (`playwright-defaults` only).
 */
export type VoiceBrowserWindow = 'offscreen' | 'visible' | 'headless';

/** Options for {@link launchVoiceBrowser}. */
export interface VoiceBrowserOptions {
  /** The WAV the fake microphone plays (16-bit PCM). */
  wavPath: string;
  /**
   * Profile directory, used in place and never deleted (a logged-in
   * provider profile, or a copy of one). Without it the browser runs on a
   * profile nothing keeps (see {@link launchVoiceBrowser}).
   */
  userDataDir?: string;
  /** The launch posture (default `end-user`). */
  posture?: VoiceBrowserPosture;
  /**
   * The window (default `offscreen` for `end-user`, `headless` for
   * `playwright-defaults`). `end-user` refuses `headless`.
   */
  window?: VoiceBrowserWindow;
  /**
   * `chrome`: the installed Google Chrome ({@link installedChromeExecutable}).
   * Exclusive with `executablePath`.
   */
  channel?: 'chrome';
  /**
   * Browser binary; when omitted (and no `channel`),
   * {@link resolveChromiumExecutable}: the full browser for a headed window,
   * the headless shell for `headless`.
   */
  executablePath?: string;
  /** Extra Chromium switches (for example a test page's WebRTC needs). */
  extraArgs?: string[];
}

/** A running voice browser. */
export interface VoiceBrowser {
  context: BrowserContext;
  page: Page;
  /** The switches it was started with (evidence for the report). */
  args: string[];
  executablePath: string;
  posture: VoiceBrowserPosture;
  window: VoiceBrowserWindow;
  /** The profile in use, or null when the caller gave none. */
  userDataDir: string | null;
  /** Close the browser. */
  close(): Promise<void>;
}

/** The Chromium switches of a voice browser feeding `wavPath`. */
export function voiceBrowserArgs(wavPath: string, extraArgs: string[] = []): string[] {
  return [...fakeMicrophoneArgs(wavPath), ...SILENT_OUTPUT_ARGS, ...AUTOPLAY_ARGS, ...extraArgs];
}

/**
 * The macOS Keychain stand-in: Chromium encrypts the profile's cookies with a
 * fixed mock key instead of asking the login Keychain for "Chrome Safe
 * Storage", so a run never raises a Keychain prompt. A Playwright default; the
 * `end-user` posture names it so the evidence does not depend on those
 * defaults.
 */
export const MOCK_KEYCHAIN_ARG = '--use-mock-keychain';

/**
 * Switches a caller's `extraArgs` may not carry under the `end-user`
 * posture: each would bring an automation tell back (`--enable-automation`,
 * a headless mode), override {@link AUTOMATION_CONTROLLED_DISABLED_ARG}
 * (Chromium keeps the last `--disable-blink-features`), or move the window.
 */
const END_USER_REFUSED_EXTRA_ARGS =
  /^--(enable-automation|headless|disable-blink-features|enable-blink-features|window-position|window-size)(=|$)/;

/** The Playwright launch options {@link voiceBrowserLaunchOptions} returns. */
export interface VoiceBrowserLaunchOptions {
  headless: boolean;
  executablePath: string;
  /** Every switch passed (Playwright adds its defaults, less `ignoreDefaultArgs`). */
  args: string[];
  ignoreDefaultArgs?: string[];
}

/**
 * The Playwright launch options of a voice browser feeding `voiceArgs`
 * ({@link voiceBrowserArgs}).
 *
 * `end-user` (module documentation): a headed full browser (the headless
 * shell and `headless` are refused), Playwright's `--enable-automation`
 * dropped and `AutomationControlled` disabled (so `navigator.webdriver` is
 * false), the real-Chromium switches `ah ask` uses (`realChromiumArgs`:
 * `--password-store=basic`, no first-run or default-browser prompt), the mock
 * Keychain, the offscreen window placement when `offscreen`, and never a
 * remote-debugging port. `playwright-defaults`: Playwright's defaults,
 * `--enable-automation` included, headless or visible.
 *
 * Both keep Playwright's `--no-sandbox` (not visible to page scripts), as
 * `ah ask`'s real-Chromium launch does: under Chromium's sandbox the fake
 * capture device reads nothing from `--use-file-for-fake-audio-capture`, so
 * the page's microphone is silent (measured on m4, Chrome for Testing 147,
 * 2026-11-16: no audible sample with `chromiumSandbox: true`, the file's
 * speech 2 s after `getUserMedia` without it). That is a security
 * trade-off, accepted for now: provider pages render in unsandboxed
 * renderers running as the operator, with the copied session store in
 * reach (specs/Voice-Backend-System.md; the fix is
 * issues/2026-11-16-the-voice-browser-runs-provider-pages-without-chromiums-sandbox-because-its-fake-microphone-reads-nothing-inside-it.org).
 *
 * Playwright's defaults include --mute-audio already; `voiceArgs` repeats it
 * so the evidence does not depend on Playwright's defaults.
 */
export function voiceBrowserLaunchOptions(
  posture: VoiceBrowserPosture,
  window: VoiceBrowserWindow,
  executablePath: string,
  voiceArgs: string[],
): VoiceBrowserLaunchOptions {
  if (posture === 'playwright-defaults') {
    if (window === 'offscreen') {
      throw new Error('an offscreen window is an end-user posture; use headless or visible');
    }
    return { headless: window === 'headless', executablePath, args: voiceArgs };
  }
  if (window === 'headless') {
    throw new Error('an end-user voice browser is headed (offscreen or visible), never headless');
  }
  if (isHeadlessShell(executablePath)) {
    throw new Error(
      `an end-user voice browser is a full browser, not the headless shell (${executablePath})`,
    );
  }
  const refused = voiceArgs.filter(a => END_USER_REFUSED_EXTRA_ARGS.test(a));
  if (refused.length) {
    throw new Error(`switches an end-user voice browser does not take: ${refused.join(' ')}`);
  }
  const args = [
    ...realChromiumArgs(false),
    MOCK_KEYCHAIN_ARG,
    AUTOMATION_CONTROLLED_DISABLED_ARG,
    ...(window === 'offscreen' ? OFFSCREEN_WINDOW_ARGS : []),
    ...voiceArgs,
  ];
  assertNoRemoteDebuggingPort(args);
  return {
    headless: false,
    executablePath,
    args,
    ignoreDefaultArgs: [...REAL_CHROMIUM_DROPPED_DEFAULT_ARGS],
  };
}

/**
 * The executable of a voice browser: `executablePath`, the installed Google
 * Chrome for `channel: 'chrome'`, else {@link resolveChromiumExecutable} of
 * the kind the window needs. Throws when none is found.
 */
export function resolveVoiceBrowserExecutable(
  options: Pick<VoiceBrowserOptions, 'channel' | 'executablePath'>,
  window: VoiceBrowserWindow,
): string {
  if (options.channel && options.executablePath) {
    throw new Error('give a channel or an executable path, not both');
  }
  if (options.executablePath) return options.executablePath;
  if (options.channel === 'chrome') {
    const chrome = installedChromeExecutable();
    if (!chrome) throw new Error('Google Chrome is not installed where Playwright looks for it');
    return chrome;
  }
  const found = resolveChromiumExecutable(window === 'headless');
  if (!found) {
    throw new Error(
      'no Chromium found: set PLAYWRIGHT_CHROMIUM_EXECUTABLE or install a Playwright Chromium',
    );
  }
  return found;
}

/**
 * Start a Chromium whose microphone is `wavPath` (played once from the moment
 * a page opens it) and whose audio never reaches an output device, with the
 * audio tap installed in every page, in the posture and window the options
 * ask for (module documentation; defaults: `end-user`, `offscreen`).
 *
 * `end-user` always runs a persistent context, as a user's browser does: on
 * `userDataDir`, or on a temporary profile directory removed at `close()`.
 * Its offscreen window is minimized before `launchVoiceBrowser` returns, so
 * no page is shown on the operator's screen. `playwright-defaults` without a
 * profile runs an off-the-record context, which writes nothing a run must
 * clean up.
 */
export async function launchVoiceBrowser(options: VoiceBrowserOptions): Promise<VoiceBrowser> {
  const posture = options.posture ?? 'end-user';
  const window = options.window ?? (posture === 'end-user' ? 'offscreen' : 'headless');
  const executablePath = resolveVoiceBrowserExecutable(options, window);
  readWav(options.wavPath); // fail early on a file Chromium could not play
  const launch = voiceBrowserLaunchOptions(
    posture,
    window,
    executablePath,
    voiceBrowserArgs(options.wavPath, options.extraArgs),
  );
  const args = launch.args;
  if (posture === 'end-user') {
    const ownDir = options.userDataDir
      ? null
      : mkdtempSync(join(tmpdir(), 'ah-voice-browser-profile-'));
    const removeOwnDir = () => {
      if (ownDir) rmSync(ownDir, { recursive: true, force: true });
    };
    let context: BrowserContext;
    try {
      context = await chromium.launchPersistentContext(options.userDataDir ?? ownDir!, launch);
    } catch (err) {
      removeOwnDir();
      throw err;
    }
    const close = async () => {
      try {
        await context.close();
      } finally {
        removeOwnDir();
      }
    };
    try {
      await addEndUserInitScripts(context, { offscreen: window === 'offscreen' });
      await installAudioTap(context);
      const page = context.pages()[0] ?? (await context.newPage());
      if (window === 'offscreen') await moveWindowOffscreen(page);
      return {
        context,
        page,
        args,
        executablePath,
        posture,
        window,
        userDataDir: options.userDataDir ?? null,
        close,
      };
    } catch (err) {
      await close();
      throw err;
    }
  }
  if (!options.userDataDir) {
    // No profile: Chromium's own temporary profile and an off-the-record
    // context, which writes nothing a run must clean up. (A persistent
    // context on a fresh directory took 10-30 s to close on a loaded m4.)
    const browser = await chromium.launch(launch);
    try {
      const context = await browser.newContext();
      await installAudioTap(context);
      const page = await context.newPage();
      return {
        context,
        page,
        args,
        executablePath,
        posture,
        window,
        userDataDir: null,
        async close() {
          await browser.close();
        },
      };
    } catch (err) {
      await browser.close();
      throw err;
    }
  }
  const context = await chromium.launchPersistentContext(options.userDataDir, launch);
  try {
    await installAudioTap(context);
    const page = context.pages()[0] ?? (await context.newPage());
    return {
      context,
      page,
      args,
      executablePath,
      posture,
      window,
      userDataDir: options.userDataDir,
      async close() {
        await context.close();
      },
    };
  } catch (err) {
    await context.close();
    throw err;
  }
}

/**
 * The problem a provider run reports when its login check is not
 * `authenticated`; its first word is the status class (`not_authenticated`
 * for a signed-out or undecided page, else the gate: `challenge`,
 * `terms_gate`, `consent_required`), so a bench and a reader can tell a
 * challenge page from a signed-out one. Shared with the probe (`outcome`:
 * what was not done).
 */
export function loginRefusal(
  serviceId: string,
  login: VoiceLoginStatus | null,
  outcome = 'voice mode was not started',
): string {
  switch (login) {
    case 'challenge':
      return `challenge: ${serviceId} shows a bot-challenge page; it was not answered and ${outcome}`;
    case 'terms_gate':
      return `terms_gate: ${serviceId} asks to accept updated terms; they were not answered and ${outcome}`;
    case 'consent_required':
      return `consent_required: ${serviceId} asks for cookie or data-use consent; it was not answered and ${outcome}`;
    default:
      return `not_authenticated: ${serviceId} login check reported ${login ?? 'nothing'}; ${outcome}`;
  }
}

/**
 * Why a run was not isolated from the host's audio hardware: a microphone
 * that is not Chromium's fake device, or the browser running a CoreAudio
 * stream on a real device (audio-device-monitor.ts). With the per-process
 * source, only the browser's own processes (those under `browserRoot`) count;
 * without it, any busy device does, since pmset cannot name the process.
 */
export function isolationProblems(
  microphoneLabels: string[],
  audioDevices: AudioDeviceReport | null,
  browserRoot: string,
): string[] {
  const out: string[] = [];
  const real = microphoneLabels.filter(l => !l.startsWith('Fake'));
  if (real.length) out.push(`a non-fake microphone was opened: ${real.join(', ')}`);
  if (!audioDevices) return out;
  if (audioDevices.processes.available) {
    for (const p of browserAudioProcesses(audioDevices, browserRoot)) {
      const dir = [p.output ? 'output' : '', p.input ? 'input' : ''].filter(Boolean).join(' and ');
      out.push(`the browser ran CoreAudio ${dir} (pid ${p.pid}, ${p.command})`);
    }
  } else if (audioDevices.seen.out.length || audioDevices.seen.in.length) {
    out.push(
      `a real audio device ran during the run (out: ${audioDevices.seen.out.join(', ') || '-'}; ` +
        `in: ${audioDevices.seen.in.join(', ') || '-'}; per-process attribution unavailable: ` +
        `${audioDevices.processes.error})`,
    );
  }
  return out;
}

/** Options for one voice turn. */
export interface VoiceTurnOptions {
  /** The voice-mode page and its controls. */
  controls: VoiceModeControls;
  /** Overrides `controls.url` (the local test page's server URL, a chat URL). */
  url?: string;
  /** The user's utterance (16-bit PCM WAV). */
  wavPath: string;
  /** Silence before the speech, so the page is listening when it starts (s, default 1.5). */
  leadSilenceS?: number;
  /** Silence after the speech, for the page's end-of-turn detection (s, default 3). */
  tailSilenceS?: number;
  /** Where to write the fed WAV and the captured reply WAV (a temporary directory when omitted). */
  outDir?: string;
  /** Give up waiting for the reply after this long from the true end of speech (ms, default 60000). */
  replyTimeoutMs?: number;
  /** Output quiet this long ends the reply (ms, default 2000). */
  replySilenceMs?: number;
  /** "Audible" RMS threshold, int16 scale (default 300). */
  audibleRms?: number;
  /** Sample the audio-device assertions during the run (default true on macOS). */
  monitorAudioDevices?: boolean;
  browser?: Omit<VoiceBrowserOptions, 'wavPath'>;
  /**
   * The reply the page is known to play (the local test page's): the report
   * then says how well the captured reply matches it (`reply.match`).
   */
  referenceReplyWav?: string;
  /**
   * A provider's login check (provider-login.ts), run on the page before
   * voice mode is started. Anything but `authenticated` ends the turn and no
   * voice session is started: a signed-out page is never driven (and never
   * shown a login form), and a page held by a gate is reported by it
   * (`challenge:`, `terms_gate:`, `consent_required:`), not answered.
   */
  loginCheck?: (frame: Frame) => Promise<VoiceLoginStatus>;
  /**
   * After the reply, type this into the page's composer while voice mode is
   * still on, and report what happened (side-channel.ts). The turn's stages
   * are taken before it, so it does not change them.
   */
  sideChannelText?: string;
  /**
   * A thinking assistant's note to type into the same voice conversation
   * (module documentation). Exclusive with `sideChannelText`.
   */
  brainNote?: BrainNoteOptions;
  /**
   * Called as things happen, before the report exists: the latency bench
   * asks the brain at the true end of speech, which is known once the
   * speech's onset reached the page.
   */
  onEvent?: (event: VoiceTurnLiveEvent) => void;
  /**
   * Called with the page after the turn, before the browser closes (a test
   * reads the local page's own record here). Its failure is a problem in the
   * report, not an exception.
   */
  beforeClose?: (page: Page) => Promise<void>;
}

/** A thinking assistant's note for {@link runVoiceTurn} (module documentation). */
export interface BrainNoteOptions {
  /**
   * Resolves with the text to type, or with null when there is none (the
   * assistant had nothing to add, or its turn failed). A rejection counts as
   * null, with the reason in the record.
   */
  note: Promise<string | null>;
  /** The page's output quiet this long before the note is typed (ms, default 600). */
  graceMs?: number;
  /** Stop waiting for the note this long after the reply started (ms, default 120000). */
  waitMs?: number;
  /** Watch the page this long after sending the note (ms, default 30000). */
  replyWaitMs?: number;
}

/** A live event of {@link runVoiceTurn} (`onEvent`). Times are epoch seconds. */
export interface VoiceTurnLiveEvent {
  event: 'true_speech_end';
  /** When the last of the speech reaches the page: `input_onset` + the speech's length. */
  at: number;
  input_onset: number;
}

/** What became of a thinking assistant's note (the report's `brain_note`). Times are epoch seconds. */
export interface BrainNoteRecord {
  /** The text typed, or null when nothing was typed. */
  text: string | null;
  grace_ms: number;
  /** When the note reached the driver (null: none, or not within the wait). */
  ready_at: number | null;
  /** The first audible output at or after the true end of speech: the reply the note waits behind. */
  reply_started_at: number | null;
  /** The end of the last audible output before the note was typed. */
  quiet_since: number | null;
  /** The delivery decision: the note handed to the side channel. */
  injected_at: number | null;
  /** The message sent (Enter). */
  sent_at: number | null;
  /** The first audible window at or after `sent_at`: the page answering the note. */
  first_audible: number | null;
  /** The end of the last audible window after `sent_at`. */
  last_audible: number | null;
  /**
   * The page played audible audio between `injected_at` and `sent_at`: its
   * reply had resumed, so the note's answer cannot be told from it (null:
   * nothing typed).
   */
  audible_while_typing: boolean | null;
  /** Why nothing was typed, when nothing was (no note, none in time, no reply). */
  not_typed: string | null;
  /** The side channel's own record of the typing (null: nothing typed). */
  side_channel: SideChannelResult | null;
}

/** Seconds, rounded to the millisecond. */
function secs(ms: number | null): number | null {
  return ms === null ? null : Math.round(ms) / 1000;
}

/** One turn's report (JSON). Times are epoch seconds; `from_true_end` in seconds. */
export interface VoiceTurnReport {
  schema: typeof VOICE_TURN_SCHEMA;
  service: string;
  url: string;
  controls_verification: VoiceModeControls['verification'];
  ok: boolean;
  /** Why the turn failed or is degraded (empty when it is clean). */
  problems: string[];
  input: {
    wav: string;
    fed_wav: string;
    lead_silence_s: number;
    speech_onset_in_file_s: number;
    speech_end_in_file_s: number;
    speech_s: number;
  };
  stages: {
    started: number;
    voice_control_clicked: number | null;
    mic_opened: number | null;
    input_onset: number | null;
    true_speech_end: number | null;
    input_last_audible: number | null;
    pre_speech_audible: number | null;
    reply_first_audible: number | null;
    reply_last_audible: number | null;
    finished: number;
  };
  from_true_end: {
    input_last_audible: number | null;
    reply_first_audible: number | null;
    reply_last_audible: number | null;
    /** The note's stages (module documentation); null without a note. */
    note_injected: number | null;
    note_sent: number | null;
    note_first_audible: number | null;
    note_last_audible: number | null;
  };
  reply: {
    captured_wav: string | null;
    audible_s: number | null;
    sample_rate: number;
    sources: TapSnapshot['sources'];
    /** Against `referenceReplyWav`, when given and a reply was captured. */
    match: (ReplyMatch & { reference: string }) | null;
  };
  transcript: { user: string | null; assistant: string | null };
  /** The side-channel check's result (null: not asked for). */
  side_channel: SideChannelResult | null;
  /** The thinking assistant's note (null: no `brainNote`). */
  brain_note: BrainNoteRecord | null;
  /** The provider login check's result (null: no check, the local page). */
  login: VoiceLoginStatus | null;
  evidence: {
    browser: string;
    headless: boolean;
    /** The launch posture and window (voice-browser.ts module documentation). */
    posture: VoiceBrowserPosture;
    window: VoiceBrowserWindow;
    args: string[];
    microphone_labels: string[];
    devices: string[];
    recorder: TapSnapshot['recorder'];
    clock_jitter_ms: { input: number | null; output: number | null };
    audio_devices: AudioDeviceReport | null;
    /**
     * The run is shown not to have touched a real audio device
     * (`noRealAudioDevice`): false when it did, or when it could not be shown.
     */
    no_real_audio_device: boolean;
  };
  events: WebVoiceEvent[];
  tap_errors: string[];
}

/** Wall-clock ms of the end of the last audible window of `track`, or null. */
function lastAudibleEnd(track: TapSnapshot['output'], audibleRms: number): number | null {
  const i = lastAudibleWindow(track, audibleRms);
  return i < 0 ? null : windowTime(track, i) + AUDIBLE_WINDOW_S * 1000;
}

/**
 * Deliver a thinking assistant's note (module documentation): wait for the
 * page's reply to start after the true end of speech (until `replyDeadline`),
 * then for the note and for `graceMs` of quiet output, and type it through
 * the side channel. Times are wall-clock ms in, epoch seconds in the record.
 */
async function deliverBrainNote(
  frame: Frame,
  controls: VoiceModeControls,
  options: BrainNoteOptions,
  trueEnd: number,
  replyDeadline: number,
  audibleRms: number,
): Promise<BrainNoteRecord> {
  const graceMs = options.graceMs ?? 600;
  const rec: BrainNoteRecord = {
    text: null,
    grace_ms: graceMs,
    ready_at: null,
    reply_started_at: null,
    quiet_since: null,
    injected_at: null,
    sent_at: null,
    first_audible: null,
    last_audible: null,
    audible_while_typing: null,
    not_typed: null,
    side_channel: null,
  };
  // `note` undefined: not arrived yet; null: there is none (an object, so
  // the callbacks' assignments are seen by the loops below).
  const got: { note?: string | null; failed?: string } = {};
  options.note.then(
    text => {
      got.note = text && text.trim() ? text : null;
      rec.ready_at = Date.now() / 1000;
    },
    err => {
      got.note = null;
      got.failed = String((err as Error)?.message ?? err);
      rec.ready_at = Date.now() / 1000;
    },
  );
  const sleep = (ms: number) => new Promise(r => setTimeout(r, ms));
  // The reply to the speech: audible output at or after its true end.
  while (rec.reply_started_at === null) {
    const snap = await readAudioTap(frame);
    const i = firstAudibleWindow(snap.output, audibleRms, trueEnd);
    if (i >= 0) {
      rec.reply_started_at = windowTime(snap.output, i) / 1000;
    } else if (Date.now() > replyDeadline) {
      rec.not_typed = `no audible reply after the end of speech within ${replyDeadline - trueEnd} ms`;
      return rec;
    } else {
      await sleep(50);
    }
  }
  // The note, once the reply has been quiet for the grace period.
  const waitMs = options.waitMs ?? 120_000;
  const noteDeadline = Date.now() + waitMs;
  let note: string;
  for (;;) {
    if (got.note === null) {
      rec.not_typed = got.failed ? `the note failed: ${got.failed}` : 'no note';
      return rec;
    }
    const snap = await readAudioTap(frame);
    const quiet = lastAudibleEnd(snap.output, audibleRms);
    if (got.note !== undefined && quiet !== null && Date.now() - quiet >= graceMs) {
      rec.quiet_since = quiet / 1000;
      note = got.note;
      break;
    }
    if (Date.now() > noteDeadline) {
      rec.not_typed =
        got.note === undefined
          ? `no note within ${waitMs} ms of the reply's start`
          : `the page's output was not quiet for ${graceMs} ms within the wait`;
      return rec;
    }
    await sleep(20);
  }
  rec.text = note;
  rec.injected_at = Date.now() / 1000;
  rec.side_channel = await typeDuringVoice(frame, controls, note, {
    waitMs: options.replyWaitMs ?? 30_000,
    audibleRms,
  });
  rec.sent_at = rec.side_channel.sent_at;
  return rec;
}

/**
 * Talk to a voice-mode page once: start a voice browser fed with the
 * utterance (padded with silence), open the page, start voice mode, wait for
 * the reply to be audible and then quiet (or for the timeout), and report the
 * stages, the transcripts the page shows, and the captured reply.
 *
 * Never throws for a provider that misbehaves: the report says what went
 * wrong (`ok: false`, `problems`). Throws only when the browser cannot start.
 */
export async function runVoiceTurn(options: VoiceTurnOptions): Promise<VoiceTurnReport> {
  const started = Date.now();
  const audibleRms = options.audibleRms ?? AUDIBLE_RMS_INT16;
  const lead = options.leadSilenceS ?? 1.5;
  const tail = options.tailSilenceS ?? 3;
  const replyTimeoutMs = options.replyTimeoutMs ?? 60_000;
  const outDir = options.outDir ?? mkdtempSync(join(tmpdir(), 'ah-voice-turn-'));
  mkdirSync(outDir, { recursive: true });
  const url = options.url ?? options.controls.url;
  const problems: string[] = [];
  if (options.brainNote && options.sideChannelText) {
    throw new Error('a brain note and the side-channel check are exclusive');
  }

  const source = readWav(options.wavPath);
  const bounds = speechBounds(source, audibleRms);
  if (!bounds) throw new Error(`${options.wavPath}: no audible speech in the file`);
  const fedPath = join(outDir, 'fed.wav');
  writeFileSync(fedPath, encodeWav(padWithSilence(source, lead, tail), source.sampleRate));

  const monitor =
    (options.monitorAudioDevices ?? process.platform === 'darwin')
      ? new AudioDeviceMonitor()
      : null;
  await monitor?.start();
  const browser = await launchVoiceBrowser({ ...options.browser, wavPath: fedPath });
  const events: WebVoiceEvent[] = [];
  let snap: TapSnapshot | null = null;
  let transcript = { user: null as string | null, assistant: null as string | null };
  let clicked: number | null = null;
  let login: VoiceTurnReport['login'] = null;
  let sideChannel: SideChannelResult | null = null;
  let brainNote: BrainNoteRecord | null = null;
  let trueEndLive: number | null = null;
  // For the side channel: the page's text boxes while the reply plays (a
  // composer may be shown only then, or only after it).
  let textBoxesDuringReply: TextBox[] | null = null;
  try {
    await browser.page.goto(url, { waitUntil: 'domcontentloaded' });
    if (options.loginCheck) {
      login = await options.loginCheck(browser.page.mainFrame());
      if (login !== 'authenticated')
        throw new Error(loginRefusal(options.controls.serviceId, login));
    }
    const session = await PageVoiceSession.start(browser.page.mainFrame(), options.controls, {
      audibleRms,
      replySilenceMs: options.replySilenceMs,
    });
    clicked = session.startedAt;
    // The speech has reached the page `speech_s` after its onset; the reply
    // must start within the timeout after that. Unknown onset: from the click.
    const speechMs = (bounds.end - bounds.onset) * 1000;
    let onsetAt: number | null = null;
    let deadline = clicked + (lead + tail) * 1000 + speechMs + replyTimeoutMs;
    const timeout = new AbortController();
    const watchdog = setInterval(() => {
      if (Date.now() > deadline) timeout.abort();
    }, 100);
    try {
      for await (const ev of session.events(timeout.signal)) {
        events.push(ev);
        if (ev.type === 'user_speech_started' && onsetAt === null) {
          onsetAt = ev.at;
          deadline = onsetAt + speechMs + replyTimeoutMs;
          trueEndLive = onsetAt + speechMs;
          try {
            options.onEvent?.({
              event: 'true_speech_end',
              at: trueEndLive / 1000,
              input_onset: onsetAt / 1000,
            });
          } catch (err) {
            problems.push(`onEvent: ${String((err as Error).message ?? err)}`);
          }
          // With a note, the reply and the note are followed from the tap
          // (deliverBrainNote), so that a page sound during the speech is not
          // taken for the reply the note waits behind.
          if (options.brainNote) break;
        }
        if (ev.type === 'degraded') problems.push(ev.reason);
        if (ev.type === 'assistant_audio_started' && options.sideChannelText) {
          textBoxesDuringReply = await describeTextBoxes(browser.page.mainFrame()).catch(
            () => null,
          );
        }
        if (ev.type === 'assistant_audio_ended') break;
      }
    } finally {
      clearInterval(watchdog);
    }
    if (timeout.signal.aborted) {
      problems.push(
        onsetAt === null
          ? 'the page never received audible microphone audio'
          : `no complete reply within ${replyTimeoutMs} ms of the end of speech`,
      );
    }
    if (options.brainNote && trueEndLive !== null && !timeout.signal.aborted) {
      brainNote = await deliverBrainNote(
        browser.page.mainFrame(),
        options.controls,
        options.brainNote,
        trueEndLive,
        trueEndLive + replyTimeoutMs,
        audibleRms,
      );
      if (brainNote.not_typed?.startsWith('no audible reply')) problems.push(brainNote.not_typed);
    }
    transcript = await session.transcripts();
    snap = await session.snapshot(true);
    if (options.sideChannelText) {
      try {
        sideChannel = await typeDuringVoice(
          browser.page.mainFrame(),
          options.controls,
          options.sideChannelText,
          { audibleRms },
        );
        sideChannel.text_boxes_during_reply = textBoxesDuringReply;
      } catch (err) {
        problems.push(`side channel: ${String((err as Error).message ?? err).split('\n')[0]}`);
      }
    }
    await session.stop();
  } catch (err) {
    problems.push(String((err as Error).message ?? err));
    try {
      snap = await readAudioTap(browser.page, true);
    } catch {
      // The page is gone; report what is known.
    }
  } finally {
    if (options.beforeClose) {
      await options.beforeClose(browser.page).catch(err => {
        problems.push(`beforeClose: ${String((err as Error).message ?? err)}`);
      });
    }
    await browser.close();
  }
  const audioDevices = (await monitor?.stop()) ?? null;

  // Stages from the tap's windows.
  const input = snap?.input;
  const output = snap?.output;
  const onsetIdx = input ? firstAudibleWindow(input, audibleRms) : -1;
  const inputOnset = input && onsetIdx >= 0 ? windowTime(input, onsetIdx) : null;
  const lastIdx = input ? lastAudibleWindow(input, audibleRms) : -1;
  const inputLast =
    input && lastIdx >= 0 ? windowTime(input, lastIdx) + AUDIBLE_WINDOW_S * 1000 : null;
  const trueEnd = inputOnset === null ? null : inputOnset + (bounds.end - bounds.onset) * 1000;
  const preIdx = output ? firstAudibleWindow(output, audibleRms) : -1;
  const preAt = output && preIdx >= 0 ? windowTime(output, preIdx) : null;
  const replyIdx =
    output && inputOnset !== null ? firstAudibleWindow(output, audibleRms, inputOnset) : -1;
  const replyFirst = output && replyIdx >= 0 ? windowTime(output, replyIdx) : null;
  // With a note typed, the reply ends before it (module documentation).
  const injectedMs = brainNote?.injected_at != null ? brainNote.injected_at * 1000 : undefined;
  const replyEndIdx = output ? lastAudibleWindow(output, audibleRms, injectedMs) : -1;
  if (brainNote && output && brainNote.injected_at !== null && brainNote.sent_at !== null) {
    const sentMs = brainNote.sent_at * 1000;
    const whileIdx = firstAudibleWindow(output, audibleRms, injectedMs);
    brainNote.audible_while_typing = whileIdx >= 0 && windowTime(output, whileIdx) < sentMs;
    const noteIdx = firstAudibleWindow(output, audibleRms, sentMs);
    const noteEndIdx = lastAudibleWindow(output, audibleRms);
    if (noteIdx >= 0) {
      brainNote.first_audible = secs(windowTime(output, noteIdx));
      brainNote.last_audible = secs(windowTime(output, noteEndIdx) + AUDIBLE_WINDOW_S * 1000);
    }
  }
  const replyLast =
    output && replyIdx >= 0 && replyEndIdx >= replyIdx
      ? windowTime(output, replyEndIdx) + AUDIBLE_WINDOW_S * 1000
      : null;

  if (!snap?.microphones.length) problems.push('the page did not open the microphone');
  if (inputOnset === null) problems.push('no audible microphone audio reached the page');
  if (replyFirst === null) problems.push('no audible reply was captured');
  const labels = snap?.microphones.flatMap(m => m.labels) ?? [];
  problems.push(...isolationProblems(labels, audioDevices, browserRootOf(browser.executablePath)));

  // The reply as a WAV: the captured output from its first audible window.
  let capturedWav: string | null = null;
  if (output && replyIdx >= 0) {
    const all = trackSamples(output);
    const from = Math.round(replyIdx * AUDIBLE_WINDOW_S * output.sampleRate);
    const to =
      replyEndIdx >= replyIdx
        ? Math.min(all.length, Math.round((replyEndIdx + 1) * AUDIBLE_WINDOW_S * output.sampleRate))
        : all.length;
    capturedWav = join(outDir, 'reply.wav');
    writeFileSync(capturedWav, encodeWav(all.subarray(from, to), output.sampleRate));
  }

  let match: (ReplyMatch & { reference: string }) | null = null;
  if (capturedWav && options.referenceReplyWav) {
    try {
      match = {
        ...compareReply(readWav(capturedWav), readWav(options.referenceReplyWav)),
        reference: options.referenceReplyWav,
      };
    } catch (err) {
      problems.push(`reply comparison: ${String((err as Error).message ?? err)}`);
    }
  }

  const rel = (t: number | null) => (t === null || trueEnd === null ? null : secs(t - trueEnd));
  const relS = (t: number | null | undefined) => rel(t == null ? null : t * 1000);
  return {
    schema: VOICE_TURN_SCHEMA,
    service: options.controls.serviceId,
    url,
    controls_verification: options.controls.verification,
    ok: problems.length === 0,
    problems,
    input: {
      wav: options.wavPath,
      fed_wav: fedPath,
      lead_silence_s: lead,
      speech_onset_in_file_s: bounds.onset,
      speech_end_in_file_s: bounds.end,
      speech_s: Math.round((bounds.end - bounds.onset) * 1000) / 1000,
    },
    stages: {
      started: secs(started)!,
      voice_control_clicked: secs(clicked),
      mic_opened: secs(snap?.microphones[0]?.openedAt ?? null),
      input_onset: secs(inputOnset),
      true_speech_end: secs(trueEnd),
      input_last_audible: secs(inputLast),
      pre_speech_audible:
        preAt !== null && inputOnset !== null && preAt < inputOnset ? secs(preAt) : null,
      reply_first_audible: secs(replyFirst),
      reply_last_audible: secs(replyLast),
      finished: secs(Date.now())!,
    },
    from_true_end: {
      input_last_audible: rel(inputLast),
      reply_first_audible: rel(replyFirst),
      reply_last_audible: rel(replyLast),
      note_injected: relS(brainNote?.injected_at),
      note_sent: relS(brainNote?.sent_at),
      note_first_audible: relS(brainNote?.first_audible),
      note_last_audible: relS(brainNote?.last_audible),
    },
    reply: {
      captured_wav: capturedWav,
      audible_s: replyFirst !== null && replyLast !== null ? secs(replyLast - replyFirst) : null,
      sample_rate: output?.sampleRate ?? 0,
      sources: snap?.sources ?? [],
      match,
    },
    transcript,
    side_channel: sideChannel,
    brain_note: brainNote,
    login,
    evidence: {
      browser: browser.executablePath,
      headless: browser.window === 'headless',
      posture: browser.posture,
      window: browser.window,
      args: browser.args,
      microphone_labels: labels,
      devices: snap?.devices ?? [],
      recorder: snap?.recorder ?? null,
      clock_jitter_ms: {
        input: input?.clockJitterMs ?? null,
        output: output?.clockJitterMs ?? null,
      },
      audio_devices: audioDevices,
      no_real_audio_device:
        audioDevices !== null &&
        noRealAudioDevice(audioDevices, browserRootOf(browser.executablePath)),
    },
    events,
    tap_errors: snap?.errors ?? [],
  };
}
