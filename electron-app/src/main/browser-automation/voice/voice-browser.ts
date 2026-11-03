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
 * between runs. Without a profile the run uses an off-the-record context
 * (nothing persists); a given profile is used in place and never deleted
 * (the caller copies a profile it must not modify).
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
 */

import { chromium } from 'playwright';
import type { BrowserContext, Frame, Page } from 'playwright';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, writeFileSync } from 'fs';
import { homedir, tmpdir } from 'os';
import { join } from 'path';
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
import { type SideChannelResult, typeDuringVoice } from './side-channel.js';
import {
  PageVoiceSession,
  type VoiceModeControls,
  type WebVoiceEvent,
} from './web-voice-session.js';

/** Report schema identifier (bumped on incompatible changes). */
export const VOICE_TURN_SCHEMA = 'agent-harbor.browser-voice-turn.v1';

/**
 * The Chromium to drive: `PLAYWRIGHT_CHROMIUM_EXECUTABLE` when set (the Nix
 * dev shell sets it), else Playwright's own browser for this Playwright
 * version when installed, else the newest browser of the same kind in
 * Playwright's cache (a newer revision left by another Playwright version
 * works the same for this purpose). Null when none is found.
 *
 * @param headless prefer the headless shell (true) or the full browser
 */
export function resolveChromiumExecutable(headless: boolean): string | null {
  const fromEnv = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE;
  if (fromEnv) return fromEnv;
  try {
    const own = chromium.executablePath();
    if (own && existsSync(own) && (headless || !own.includes('headless'))) return own;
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

/** Options for {@link launchVoiceBrowser}. */
export interface VoiceBrowserOptions {
  /** The WAV the fake microphone plays (16-bit PCM). */
  wavPath: string;
  /**
   * Profile directory, used in place and never deleted (a logged-in
   * provider profile, or a copy of one). Without it the browser runs on an
   * off-the-record context of a temporary profile.
   */
  userDataDir?: string;
  /** Browser binary; {@link resolveChromiumExecutable} when omitted. */
  executablePath?: string;
  /** Headless (default true). Provider pages may need a headed browser. */
  headless?: boolean;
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
  /** The profile in use, or null for an off-the-record context. */
  userDataDir: string | null;
  /** Close the browser. */
  close(): Promise<void>;
}

/** The Chromium switches of a voice browser feeding `wavPath`. */
export function voiceBrowserArgs(wavPath: string, extraArgs: string[] = []): string[] {
  return [...fakeMicrophoneArgs(wavPath), ...SILENT_OUTPUT_ARGS, ...AUTOPLAY_ARGS, ...extraArgs];
}

/**
 * The Playwright launch options of a voice browser.
 *
 * Playwright's default switches stay in force, `--enable-automation` among
 * them, so `navigator.webdriver` is true and the page can tell it is driven
 * by automation: the backend never hides that (no `ignoreDefaultArgs`, no
 * `AutomationControlled` switch, no user-agent override), as
 * specs/Voice-Backend-System.md forbids anti-bot bypass. Playwright's
 * defaults include --mute-audio already; `args` repeats it so the evidence
 * does not depend on Playwright's defaults.
 */
export function voiceBrowserLaunchOptions(
  headless: boolean,
  executablePath: string,
  args: string[],
): { headless: boolean; executablePath: string; args: string[] } {
  return { headless, executablePath, args };
}

/**
 * Start a Chromium whose microphone is `wavPath` (played once from the moment
 * a page opens it) and whose audio never reaches an output device, with the
 * audio tap installed in every page.
 */
export async function launchVoiceBrowser(options: VoiceBrowserOptions): Promise<VoiceBrowser> {
  const headless = options.headless ?? true;
  const executablePath = options.executablePath ?? resolveChromiumExecutable(headless);
  if (!executablePath) {
    throw new Error(
      'no Chromium found: set PLAYWRIGHT_CHROMIUM_EXECUTABLE or install a Playwright Chromium',
    );
  }
  readWav(options.wavPath); // fail early on a file Chromium could not play
  const args = voiceBrowserArgs(options.wavPath, options.extraArgs);
  const launch = voiceBrowserLaunchOptions(headless, executablePath, args);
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
   * Called with the page after the turn, before the browser closes (a test
   * reads the local page's own record here). Its failure is a problem in the
   * report, not an exception.
   */
  beforeClose?: (page: Page) => Promise<void>;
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
  /** The provider login check's result (null: no check, the local page). */
  login: VoiceLoginStatus | null;
  evidence: {
    browser: string;
    headless: boolean;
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
  const headless = options.browser?.headless ?? true;
  const browser = await launchVoiceBrowser({ ...options.browser, wavPath: fedPath });
  const events: WebVoiceEvent[] = [];
  let snap: TapSnapshot | null = null;
  let transcript = { user: null as string | null, assistant: null as string | null };
  let clicked: number | null = null;
  let login: VoiceTurnReport['login'] = null;
  let sideChannel: SideChannelResult | null = null;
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
        }
        if (ev.type === 'degraded') problems.push(ev.reason);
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
  const replyEndIdx = output ? lastAudibleWindow(output, audibleRms) : -1;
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
    login,
    evidence: {
      browser: browser.executablePath,
      headless,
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
