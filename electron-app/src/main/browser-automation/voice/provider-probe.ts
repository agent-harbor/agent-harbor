/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A read-only look at a provider's voice-mode page in the voice browser
 * (the same launch as a provider's voice turn: fake microphone, silent
 * output, the `end-user` posture of voice-browser.ts): whether it is signed in, whether it shows a bot
 * challenge, and which of its controls look like voice controls. It is how
 * the adapters' voice-mode selectors are verified (VMP-M7) and how a page
 * state is described as evidence without a screenshot.
 *
 * What it records is limited so no personal content leaves the page: the
 * URL's origin and path (no query), the login status without the account
 * name, and for each control only its tag, aria-label, data-testid, title
 * and up to 40 characters of its own text, and only for controls whose
 * attributes or text name a voice feature (VOICE_WORDS). Dialog text is cut
 * to 160 characters. No screenshot is taken.
 *
 * With `click`, and only when the login check says `authenticated` and the
 * page shows no bot challenge (the same refusal as a voice turn's,
 * voice-browser.ts `loginRefusal`), the first visible start control is
 * clicked once and the page
 * is described again after `settleMs`: whether the page opened the (fake,
 * silent) microphone, what the audio tap heard, the voice-like controls then
 * shown (the stop control's candidates), and the audio isolation check, as
 * for a voice turn. Then the first visible stop control, if any, is clicked.
 */

import { mkdtempSync, rmSync, writeFileSync } from 'fs';
import { tmpdir } from 'os';
import { join } from 'path';
import type { Frame } from 'playwright';
import {
  AudioDeviceMonitor,
  type AudioDeviceReport,
  browserRootOf,
  noRealAudioDevice,
} from './audio-device-monitor.js';
import { readAudioTap } from './audio-tap.js';
import { encodeWav } from './fake-microphone.js';
import {
  type VoiceLoginCheck,
  type VoiceLoginStatus,
  showsChallengePage,
} from './provider-login.js';
import {
  type VoiceBrowserWindow,
  isolationProblems,
  launchVoiceBrowser,
  loginRefusal,
} from './voice-browser.js';
import { type VoiceModeControls, dismissOverlays } from './web-voice-session.js';

/** Words that mark a control as a voice control (attributes or text). */
export const VOICE_WORDS = /voice|live|speak|speech|audio|micro|dictat|talk|listen|mute|end\b/i;

/** One voice-like control on the page. */
export interface ProbedControl {
  tag: string;
  ariaLabel: string | null;
  testId: string | null;
  title: string | null;
  /** The control's own text, at most 40 characters. */
  text: string | null;
  visible: boolean;
}

/** The page state the probe records. */
export interface PageState {
  /** Origin + path of the page's URL (no query or fragment). */
  location: string;
  /** Whether the page shows a known bot-challenge interstitial. */
  challenge: string | null;
  /**
   * `navigator.webdriver` as the page sees it: false under the `end-user`
   * posture every probe runs in (voice-browser.ts), so true means an
   * automation tell reached the page.
   */
  webdriver: boolean | null;
  /** Voice-like controls (VOICE_WORDS), in document order, at most 40. */
  controls: ProbedControl[];
  /** The `start` / `stop` candidates of the service's controls visible now. */
  startCandidatesVisible: string[];
  stopCandidatesVisible: string[];
  /** Visible dialogs' text, each cut to 160 characters. */
  dialogs: string[];
  /** The labels (≤ 40 characters) of the buttons in visible dialogs. */
  dialogButtons: string[];
  /** Text inputs (attributes only, never their content), at most 10. */
  textInputs: Array<{
    tag: string;
    role: string | null;
    ariaLabel: string | null;
    placeholder: string | null;
    testId: string | null;
    visible: boolean;
  }>;
}

/** The probe's report. */
export interface ProviderProbeReport {
  schema: 'agent-harbor.browser-voice-probe.v1';
  service: string;
  url: string;
  /** Always false: the probe runs the `end-user` posture, which is headed. */
  headless: boolean;
  /** The probe browser's window (voice-browser.ts `VoiceBrowserWindow`). */
  window: VoiceBrowserWindow;
  at: string;
  login: VoiceLoginStatus | null;
  before: PageState | null;
  /** The `dismiss` candidates clicked before the start control. */
  dismissed: string[];
  clicked: string | null;
  after: PageState | null;
  /** After the click: the microphones the page opened (labels) and whether it played audio. */
  microphoneLabels: string[];
  outputAudible: boolean | null;
  isolation: { problems: string[]; no_real_audio_device: boolean | null };
  errors: string[];
}

/**
 * The in-page half of {@link describePage}, plain ES2020 in a string: the
 * TypeScript transpilers wrap named functions in helpers (`__name`) that do
 * not exist in the page (the same reason audio-tap.ts is a string).
 */
const DESCRIBE_PAGE_SOURCE = `function (wordsSource) {
  var words = new RegExp(wordsSource, 'i');
  function clip(s, n) {
    if (s === null || s === undefined) return null;
    var t = String(s).replace(/\\s+/g, ' ').trim().slice(0, n);
    return t || null;
  }
  function visible(el) {
    var r = el.getBoundingClientRect();
    var cs = getComputedStyle(el);
    return r.width > 0 && r.height > 0 && cs.visibility !== 'hidden' && cs.display !== 'none';
  }
  var out = [];
  var els = document.querySelectorAll('button, [role="button"], a[aria-label], [data-testid]');
  for (var i = 0; i < els.length && out.length < 40; i++) {
    var el = els[i];
    var ariaLabel = el.getAttribute('aria-label');
    var testId = el.getAttribute('data-testid');
    var title = el.getAttribute('title');
    // Only the control's own short label, never a long text block.
    var ownText = el.innerText || '';
    var text = ownText.length <= 60 ? ownText : null;
    var hay = [ariaLabel, testId, title, text].filter(Boolean).join(' ');
    if (!words.test(hay)) continue;
    out.push({ tag: el.tagName.toLowerCase(), ariaLabel: clip(ariaLabel, 80), testId: clip(testId, 80),
      title: clip(title, 80), text: clip(text, 40), visible: visible(el) });
  }
  var dialogs = Array.prototype.slice.call(document.querySelectorAll('[role="dialog"], dialog[open]'))
    .filter(visible).map(function (d) { return clip(d.innerText || '', 160) || ''; }).filter(Boolean);
  // The buttons of visible dialogs and banners (consent notices, prompts),
  // which can cover the voice control: their short labels only.
  var dialogButtons = [];
  var hosts = document.querySelectorAll('[role="dialog"], dialog[open], [role="alertdialog"], [aria-modal="true"]');
  for (var h = 0; h < hosts.length; h++) {
    if (!visible(hosts[h])) continue;
    var bs = hosts[h].querySelectorAll('button, [role="button"], a');
    for (var b = 0; b < bs.length && dialogButtons.length < 30; b++) {
      var label = clip(bs[b].getAttribute('aria-label') || bs[b].innerText || '', 40);
      if (label && visible(bs[b])) dialogButtons.push(label);
    }
  }
  // Text inputs (a composer): attributes only, never their content.
  var textInputs = [];
  var tis = document.querySelectorAll('textarea, [contenteditable="true"], [role="textbox"], [role="combobox"], input[type="text"], input:not([type])');
  for (var t = 0; t < tis.length && textInputs.length < 10; t++) {
    var ti = tis[t];
    textInputs.push({ tag: ti.tagName.toLowerCase(), role: ti.getAttribute('role'),
      ariaLabel: clip(ti.getAttribute('aria-label'), 80), placeholder: clip(ti.getAttribute('placeholder') ||
      ti.getAttribute('data-placeholder'), 80), testId: clip(ti.getAttribute('data-testid'), 80), visible: visible(ti) });
  }
  var webdriver = null;
  try { webdriver = navigator.webdriver === true; } catch (e) { webdriver = null; }
  return { location: location.origin + location.pathname, webdriver: webdriver,
    controls: out, dialogs: dialogs, dialogButtons: dialogButtons, textInputs: textInputs };
}`;

/** Describe `frame` (see the module documentation for what is kept). */
export async function describePage(frame: Frame, controls: VoiceModeControls): Promise<PageState> {
  const pageState = (await frame.evaluate(
    `(${DESCRIBE_PAGE_SOURCE})(${JSON.stringify(VOICE_WORDS.source)})`,
  )) as Omit<PageState, 'challenge' | 'startCandidatesVisible' | 'stopCandidatesVisible'>;
  const challenge = (await showsChallengePage(frame)) ? 'bot challenge interstitial' : null;
  const visibleOf = async (cands: string[]) => {
    const found: string[] = [];
    for (const sel of cands) {
      try {
        if (await frame.locator(sel).first().isVisible()) found.push(sel);
      } catch {
        // An invalid selector for this engine is just not a match.
      }
    }
    return found;
  };
  return {
    ...pageState,
    challenge,
    startCandidatesVisible: await visibleOf(controls.start),
    stopCandidatesVisible: await visibleOf(controls.stop),
  };
}

/** Options for {@link probeProviderPage}. */
export interface ProviderProbeOptions {
  controls: VoiceModeControls;
  url?: string;
  loginCheck?: VoiceLoginCheck;
  /** Click the first visible start control and describe the page again. */
  click?: boolean;
  /** Wait after loading and after the click (ms, default 6000). */
  settleMs?: number;
  /** `offscreen` (default) or `visible`; the probe never runs headless. */
  window?: Exclude<VoiceBrowserWindow, 'headless'>;
  /** `chrome`: the installed Google Chrome (voice-browser.ts). */
  channel?: 'chrome';
  executablePath?: string;
  /** The profile (a copy; used in place). */
  userDataDir?: string;
}

/**
 * Probe one provider page (module documentation). Never throws for a page
 * that misbehaves: the report's `errors` say what went wrong.
 */
export async function probeProviderPage(
  options: ProviderProbeOptions,
): Promise<ProviderProbeReport> {
  const url = options.url ?? options.controls.url;
  const settleMs = options.settleMs ?? 6000;
  const window = options.window ?? 'offscreen';
  // The fake microphone plays 20 s of silence: the click probe may open it,
  // and it must hear nothing.
  const dir = mkdtempSync(join(tmpdir(), 'ah-voice-probe-'));
  const silence = join(dir, 'silence.wav');
  writeFileSync(silence, encodeWav(new Float32Array(16000 * 20), 16000));
  const report: ProviderProbeReport = {
    schema: 'agent-harbor.browser-voice-probe.v1',
    service: options.controls.serviceId,
    url,
    headless: false,
    window,
    at: new Date().toISOString(),
    login: null,
    before: null,
    dismissed: [],
    clicked: null,
    after: null,
    microphoneLabels: [],
    outputAudible: null,
    isolation: { problems: [], no_real_audio_device: null },
    errors: [],
  };
  const monitor = process.platform === 'darwin' ? new AudioDeviceMonitor() : null;
  await monitor?.start();
  let audio: AudioDeviceReport | null = null;
  let executable = '';
  try {
    const browser = await launchVoiceBrowser({
      wavPath: silence,
      posture: 'end-user',
      window,
      channel: options.channel,
      executablePath: options.executablePath,
      userDataDir: options.userDataDir,
    });
    executable = browser.executablePath;
    try {
      await browser.page.goto(url, { waitUntil: 'domcontentloaded' });
      await browser.page.waitForTimeout(settleMs);
      const frame = browser.page.mainFrame();
      if (options.loginCheck) report.login = await options.loginCheck(frame);
      report.before = await describePage(frame, options.controls);
      // The same refusal as a voice turn: a page that is not signed in, or
      // is held by a gate, is described but never driven.
      const refusal =
        report.login !== 'authenticated'
          ? loginRefusal(options.controls.serviceId, report.login, 'nothing was clicked')
          : report.before.challenge
            ? loginRefusal(options.controls.serviceId, 'challenge', 'nothing was clicked')
            : null;
      if (options.click && refusal) {
        report.errors.push(refusal);
      } else if (options.click) {
        const sel = report.before.startCandidatesVisible[0];
        if (!sel) {
          report.errors.push('no start candidate is visible; nothing clicked');
        } else {
          report.dismissed = await dismissOverlays(frame, options.controls.dismiss ?? []);
          await frame.locator(sel).first().click({ timeout: 10_000 });
          report.clicked = sel;
          await browser.page.waitForTimeout(settleMs);
          report.after = await describePage(frame, options.controls);
          try {
            const snap = await readAudioTap(browser.page);
            report.microphoneLabels = snap.microphones.flatMap(m => m.labels);
            report.outputAudible = snap.output.windowRms.some(r => r > 300);
          } catch (err) {
            report.errors.push(`audio tap: ${(err as Error).message}`);
          }
          const stop = report.after.stopCandidatesVisible[0];
          if (stop)
            await frame
              .locator(stop)
              .first()
              .click({ timeout: 10_000 })
              .catch(() => {});
        }
      }
    } catch (err) {
      report.errors.push(String((err as Error).message ?? err).split('\n')[0]);
    } finally {
      await browser.close();
    }
  } catch (err) {
    report.errors.push(`launch: ${String((err as Error).message ?? err).split('\n')[0]}`);
  } finally {
    audio = (await monitor?.stop()) ?? null;
    rmSync(dir, { recursive: true, force: true });
  }
  if (executable) {
    report.isolation.problems = isolationProblems(
      report.microphoneLabels,
      audio,
      browserRootOf(executable),
    );
    report.isolation.no_real_audio_device =
      audio !== null && noRealAudioDevice(audio, browserRootOf(executable));
  }
  return report;
}
