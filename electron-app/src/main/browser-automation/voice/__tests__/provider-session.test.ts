/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The provider side of the browser voice backend (VMP-M7): the managed
 * Agent Browser Profile a provider run uses (../managed-profile.ts), the
 * driver's provider options (../turn-cli.ts), the login check that keeps a
 * signed-out page from being driven (../voice-browser.ts `loginCheck`), the
 * overlays dismissed before voice starts (../web-voice-session.ts
 * `dismissOverlays`), the side-channel check that types during a live voice
 * session (../side-channel.ts) and the page probe's limits on what it
 * records (../provider-probe.ts `describePage`).
 *
 * What runs for real: the filesystem (profile trees under a temporary base
 * directory, symbolic links included), Chromium (Playwright's full build, in
 * the `end-user` posture of provider runs: headed, its window minimized,
 * without automation tells; ../voice-browser.ts) with the fake microphone and
 * the in-page audio tap, the local voice test page, the driver's `main()`.
 *
 * Stand-ins, and why: the provider pages are a small page served by
 * Playwright's router at an https origin (nothing leaves the machine). It
 * carries the controls observed on grok.com on 2026-11-03 (an overlay with
 * "No, thank you", "Enter voice mode", "Exit voice mode", the voice-mode text
 * box and `[data-message-role]` messages) and answers a typed message with a
 * text message and a short Web Audio tone, so each branch of the side-channel
 * check (voice kept or ended by typing, no composer, a text-only answer, no
 * transcript on the page as on chatgpt.com, a transcript without the typed
 * message) is
 * chosen by the test, which the real provider never allows. On request it
 * carries chatgpt.com's voice-mode text box instead (observed 2026-11-17: a
 * contenteditable `[role="textbox"][aria-label="Type"]`, with a hidden twin
 * ahead of the shown one), and a hidden twin of the stop control. The login check
 * is a function returning a fixed status where the property tested is the
 * backend's refusal to start voice mode (or the probe's refusal to click) on
 * anything but `authenticated`; the adapters' own `verifyLogin` has its tests
 * in adapters/__tests__.
 *
 * The read-only login check itself runs for real, the adapters' `verifyLogin`
 * included, against gate pages served by Playwright's router at the real
 * provider origins (grok.com's terms gate, gemini.google.com's consent modal,
 * consent.google.com, a bot-challenge interstitial): the adapters decide by
 * URL and page content, so the origin must be the provider's, and a real gate
 * cannot be summoned on demand. Every request of those browsers is answered
 * by the router (nothing leaves the machine), and each gate control reports a
 * click to the router, so a click is counted even across a navigation. The
 * same pages under `ah ask`'s check (no `readOnly`) are clicked, which shows
 * the counter would see one.
 *
 * The managed session store is real SQLite cookie databases (the sqlite3
 * command) in profile trees under a temporary directory. One stand-in: the
 * test of how the store copy finds sqlite3 plants a failing shell script
 * named `sqlite3` in its working directory, because the property it checks
 * (the copy runs the sqlite3 that findExecutable resolved, not one the
 * spawn's own PATH search picks) shows only when the two searches would
 * start different programs.
 */

import { test, expect } from '@playwright/test';
import { execFileSync } from 'child_process';
import { findExecutable } from '../executable-path.js';
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  realpathSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from 'fs';
import { tmpdir } from 'os';
import { delimiter, dirname, join } from 'path';
import type { BrowserContext } from 'playwright';
import {
  ManagedProfileNotAuthenticated,
  agentBrowserProfilesBaseDir,
  copyManagedSessionStore,
  isValidProfileName,
  resolveManagedProfile,
} from '../managed-profile.js';
import { chooseManagedSessionStore } from '../../managed-session-store.js';
import { profileRootOfManagedChromiumDir } from '../../site-modes.js';
import { main, parseArgs } from '../turn-cli.js';
import { launchVoiceBrowser, loginRefusal, runVoiceTurn } from '../voice-browser.js';
import { LOCAL_TEST_PAGE_CONTROLS, startVoiceTestPage } from '../local-test-page/server.js';
import {
  GATE_CONTROL_WORDS,
  PageVoiceSession,
  dismissOverlays,
  type VoiceModeControls,
} from '../web-voice-session.js';
import { typeDuringVoice } from '../side-channel.js';
import { describePage, probeProviderPage } from '../provider-probe.js';
import { voiceModeControlsFor } from '../providers.js';
import { type VoiceLoginStatus, voiceLoginCheckFor } from '../provider-login.js';
import { GrokAdapter } from '../../adapters/grok/index.js';
import { GeminiAdapter } from '../../adapters/gemini/index.js';
import { parseBrowserVersion } from '../../adapters/runtime.js';

let dir: string;
let sdir: string;

/** A managed profile under `base`: metadata with these login origins, and Chromium data unless `chromium` is false. */
function makeProfile(
  base: string,
  name: string,
  origins: string[],
  options: { chromium?: boolean; authenticatedOrigins?: string[] } = {},
): string {
  const root = join(base, name);
  mkdirSync(root, { recursive: true });
  if (options.chromium ?? true)
    mkdirSync(join(root, 'browsers', 'chromium', 'Default'), { recursive: true });
  const metadata: Record<string, unknown> = {
    schemaVersion: 2,
    profileName: name,
    loginExpectations: origins.map(o => ({ origins: [o], username: 'someone' })),
  };
  if (options.authenticatedOrigins) {
    metadata.authenticatedOrigins = Object.fromEntries(
      options.authenticatedOrigins.map(o => [o, { method: 'CookieSession' }]),
    );
  }
  writeFileSync(join(root, 'metadata.json'), JSON.stringify(metadata));
  return root;
}

/** Every path under `root` with its modification time (to show nothing was written). */
function tree(root: string): Record<string, number> {
  const out: Record<string, number> = {};
  const walk = (p: string) => {
    const st = statSync(p);
    out[p] = st.mtimeMs;
    if (st.isDirectory()) for (const e of readdirSync(p)) walk(join(p, e));
  };
  walk(root);
  return out;
}

test.describe('managed browser profile for a provider voice run', () => {
  test.beforeAll(() => {
    dir = mkdtempSync(join(tmpdir(), 'ah-voice-profiles-'));
  });
  test.afterAll(() => {
    if (dir) rmSync(dir, { recursive: true, force: true });
  });

  test('resolves the Chromium directory the product uses, read-only', () => {
    const base = join(dir, 'base1');
    const root = makeProfile(base, 'default', ['https://grok.com', 'https://chatgpt.com']);
    makeProfile(base, 'tokens', [], { authenticatedOrigins: ['https://gemini.google.com'] });
    const env = { AGENT_BROWSER_PROFILES_DIR: base, HOME: dir };
    const before = tree(base);
    const p = resolveManagedProfile('grok', 'default', env);
    expect(p).toEqual({
      name: 'default',
      root,
      chromiumUserDataDir: join(root, 'browsers', 'chromium'),
      service: 'grok',
    });
    // Without a name: AGENT_BROWSER_PROFILE, else "default" (resolve_profile_name).
    expect(resolveManagedProfile('chatgpt', undefined, env).name).toBe('default');
    expect(
      resolveManagedProfile('gemini', undefined, { ...env, AGENT_BROWSER_PROFILE: 'tokens' }).name,
    ).toBe('tokens');
    expect(tree(base)).toEqual(before);
  });

  test('a profile without the service is not authenticated, naming the product path', () => {
    const base = join(dir, 'base2');
    makeProfile(base, 'grok-only', ['https://grok.com']);
    makeProfile(base, 'empty', ['https://chatgpt.com'], { chromium: false });
    const env = { AGENT_BROWSER_PROFILES_DIR: base, HOME: dir };
    let err: unknown;
    try {
      resolveManagedProfile('chatgpt', 'grok-only', env);
    } catch (e) {
      err = e;
    }
    expect(err).toBeInstanceOf(ManagedProfileNotAuthenticated);
    expect(String((err as Error).message)).toMatch(
      /^not_authenticated: chatgpt in managed profile "grok-only": .*chatgpt\.com.*ah ask --service chatgpt --browser-profile grok-only/,
    );
    expect(() => resolveManagedProfile('chatgpt', 'empty', env)).toThrow(
      /not_authenticated: .*no Chromium data/,
    );
  });

  test('refuses bad names, missing profiles, links out and a relative base', () => {
    const base = join(dir, 'base3');
    makeProfile(base, 'real', ['https://grok.com']);
    const outside = makeProfile(join(dir, 'elsewhere'), 'other', ['https://grok.com']);
    symlinkSync(outside, join(base, 'linked'));
    const env = { AGENT_BROWSER_PROFILES_DIR: base, HOME: dir };
    expect(isValidProfileName('alice@example.test')).toBe(true);
    expect(isValidProfileName('a..b')).toBe(false);
    expect(() => resolveManagedProfile('grok', 'Bad Name', env)).toThrow(
      /invalid browser profile name/,
    );
    expect(() => resolveManagedProfile('grok', '../real', env)).toThrow(
      /invalid browser profile name/,
    );
    expect(() => resolveManagedProfile('grok', 'absent', env)).toThrow(
      /not found.*browser-profiles create/,
    );
    expect(() => resolveManagedProfile('grok', 'linked', env)).toThrow(/symbolic link/);
    expect(() => resolveManagedProfile('claude', 'real', env)).toThrow(/no managed-profile login/);
    expect(() =>
      agentBrowserProfilesBaseDir({ AGENT_BROWSER_PROFILES_DIR: 'relative/dir' }),
    ).toThrow(/absolute/);
    // The platform default, as resolve_base_dir has it.
    expect(agentBrowserProfilesBaseDir({ HOME: '/h' })).toBe(
      process.platform === 'darwin'
        ? '/h/Library/Application Support/agent-browser-profiles'
        : '/h/.local/share/agent-browser-profiles',
    );
  });

  test('the driver takes a managed profile, always on a copy', () => {
    const base = ['--report-json', 'r.json'];
    const run = ['--wav', 'q.wav', '--out-dir', 'o', ...base];
    const a = parseArgs(['--service', 'grok', '--browser-profile', 'default', ...run]);
    expect(a.browserProfile).toBe('default');
    expect(a.copyProfile).toBe(true);
    expect(() =>
      parseArgs([
        '--service',
        'grok',
        '--browser-profile',
        'default',
        '--profile-dir',
        '/p',
        ...run,
      ]),
    ).toThrow(/exclusive/);
    // A probe talks to nobody: no utterance, no output directory.
    const p = parseArgs(['--service', 'grok', '--browser-profile', 'default', '--probe', ...base]);
    expect(p.probe && !p.probeClick && p.wav === '').toBe(true);
    expect(
      parseArgs(['--service', 'grok', '--profile-dir', '/p', '--probe-click', ...base]).probeClick,
    ).toBe(true);
    expect(() => parseArgs(['--service', 'local-test', '--probe', ...base])).toThrow(
      /provider pages/,
    );
    expect(
      parseArgs([
        '--service',
        'grok',
        '--browser-profile',
        'd',
        '--side-channel-text',
        'hi',
        ...run,
      ]).sideChannelText,
    ).toBe('hi');
  });

  test('the driver stops before any browser when the managed profile lacks the service', async () => {
    const baseDir = join(dir, 'base4');
    makeProfile(baseDir, 'default', ['https://grok.com']);
    const saved = process.env.AGENT_BROWSER_PROFILES_DIR;
    process.env.AGENT_BROWSER_PROFILES_DIR = baseDir;
    try {
      const args = (svc: string, name: string) => [
        '--service',
        svc,
        '--browser-profile',
        name,
        '--wav',
        join(dir, 'none.wav'),
        '--report-json',
        join(dir, `r-${svc}-${name}.json`),
        '--out-dir',
        join(dir, 'o'),
      ];
      expect(await main(args('chatgpt', 'default'))).toBe(3); // not_authenticated
      expect(await main(args('grok', 'absent'))).toBe(2); // no such profile
    } finally {
      if (saved === undefined) delete process.env.AGENT_BROWSER_PROFILES_DIR;
      else process.env.AGENT_BROWSER_PROFILES_DIR = saved;
    }
  });

  // BRW-AREQ3: a voice turn is agent-driven, and the real Chromium it
  // launches cannot enforce site modes, so a profile that restricts any site
  // is refused before a browser starts, however its directory is named: by
  // --browser-profile, by --profile-dir, through a symbolic link to its
  // Chromium directory, or in another case on a case-insensitive file system.
  test('a profile that restricts a site is refused before any browser, however it is named', async () => {
    const baseDir = join(dir, 'base-site-modes');
    const root = makeProfile(baseDir, 'restricted', ['https://grok.com'], {
      authenticatedOrigins: ['https://grok.com'],
    });
    const metadataPath = join(root, 'metadata.json');
    const metadata = JSON.parse(readFileSync(metadataPath, 'utf8')) as Record<string, unknown>;
    metadata.siteModes = { sites: [{ site: 'grok.com', mode: 'operator-only' }] };
    writeFileSync(metadataPath, JSON.stringify(metadata));
    const env = { AGENT_BROWSER_PROFILES_DIR: baseDir, HOME: dir };
    expect(() => resolveManagedProfile('grok', 'restricted', env)).toThrow(/^SITE_MODE_REFUSED: /);

    const chromiumDir = join(root, 'browsers', 'chromium');
    const link = join(dir, 'restricted-chromium-link');
    symlinkSync(chromiumDir, link);
    const otherCase = join(root, 'Browsers', 'Chromium');
    const spellings = [chromiumDir, link, ...(existsSync(otherCase) ? [otherCase] : [])];
    const saved = process.env.AGENT_BROWSER_PROFILES_DIR;
    process.env.AGENT_BROWSER_PROFILES_DIR = baseDir;
    try {
      const common = (svc: string) => [
        '--service',
        svc,
        '--wav',
        join(dir, 'none.wav'),
        '--report-json',
        join(dir, `r-site-modes-${svc}.json`),
        '--out-dir',
        join(dir, 'o-site-modes'),
      ];
      // The exit status alone would not say why: the refusal is on stderr.
      const refusedRun = async (extra: string[]): Promise<string> => {
        const written: string[] = [];
        const original = process.stderr.write.bind(process.stderr);
        process.stderr.write = ((chunk: string | Uint8Array) => {
          written.push(String(chunk));
          return true;
        }) as typeof process.stderr.write;
        let status: number;
        try {
          status = await main([...common('grok'), ...extra]);
        } finally {
          process.stderr.write = original;
        }
        expect(status, `${extra.join(' ')}: ${written.join('')}`).toBe(2);
        return written.join('');
      };
      expect(await refusedRun(['--browser-profile', 'restricted'])).toContain(
        'SITE_MODE_REFUSED: ',
      );
      for (const spelling of spellings) {
        expect(await refusedRun(['--profile-dir', spelling]), spelling).toContain(
          'SITE_MODE_REFUSED: ',
        );
        // The host's real-Chromium launches and the setup window find the
        // profile the same way.
        const found = profileRootOfManagedChromiumDir(spelling);
        expect(found && realpathSync.native(found), spelling).toBe(realpathSync.native(root));
      }
    } finally {
      if (saved === undefined) delete process.env.AGENT_BROWSER_PROFILES_DIR;
      else process.env.AGENT_BROWSER_PROFILES_DIR = saved;
    }
  });
});

/** The provider stand-in page (module documentation); the query chooses its behaviour. */
const SIDE_PAGE = `<!doctype html><html><body>
<div id="overlay" role="dialog" aria-modal="true"
     style="position:fixed;inset:0;background:rgba(255,255,255,0.6);z-index:10">
  <p>Be the first to try new features</p><button id="no">No, thank you</button></div>
<button id="start" aria-label="Enter voice mode (⌘⇧O)">Voice</button>
<p>A long paragraph that mentions voice mode and someone@example.test and keeps going for much longer than any control label would.</p>
<button>Ask about the voice of a long conversation title that is far longer than sixty characters</button>
<div id="msgs"></div>
<script>
  var q = new URLSearchParams(location.search);
  document.getElementById('no').onclick = function () { document.getElementById('overlay').remove(); };
  // transcript=none: no message is shown (chatgpt.com's voice mode, 2026-11-17);
  // user=drop: the assistant's are shown, the typed one is not.
  function add(role, t) {
    if (q.get('transcript') === 'none' || (role === 'user' && q.get('user') === 'drop')) return;
    var d = document.createElement('div'); d.setAttribute('data-message-role', role); d.textContent = t;
    document.getElementById('msgs').appendChild(d);
  }
  function tone() {
    var ac = new AudioContext(), o = ac.createOscillator(), g = ac.createGain();
    g.gain.value = 0.3; o.connect(g); g.connect(ac.destination); o.start(); o.stop(ac.currentTime + 0.6);
  }
  document.getElementById('start').onclick = function () {
    navigator.mediaDevices.getUserMedia({ audio: true }).then(function (s) {
      window.__stream = s;
      var stop = document.createElement('button');
      stop.setAttribute('aria-label', 'Exit voice mode'); stop.textContent = 'x';
      // box=chatgpt: chatgpt.com's voice-mode box; twin=hidden: a hidden copy
      // of the box and of the stop control ahead of the shown ones.
      function box() {
        if (q.get('box') !== 'chatgpt') {
          var t = document.createElement('textarea'); t.setAttribute('aria-label', 'How can Grok help?'); return t;
        }
        var d = document.createElement('div'); d.setAttribute('role', 'textbox');
        d.setAttribute('aria-label', 'Type'); d.contentEditable = 'true'; d.style.minHeight = '20px'; return d;
      }
      function valueOf(b) { return b.tagName === 'TEXTAREA' ? b.value : b.textContent; }
      function clear(b) { if (b.tagName === 'TEXTAREA') b.value = ''; else b.textContent = ''; }
      var ta = box();
      var twins = [];
      if (q.get('twin') === 'hidden') {
        var tb = box(); tb.style.display = 'none';
        var ts = document.createElement('button'); ts.setAttribute('aria-label', 'Exit voice mode');
        ts.textContent = 'x'; ts.style.display = 'none';
        twins = [ts, tb];
        document.body.appendChild(ts); document.body.appendChild(tb);
      }
      function endVoice() { stop.remove(); ta.remove(); twins.forEach(function (t) { t.remove(); }); }
      stop.onclick = endVoice;
      document.body.appendChild(stop);
      if (q.get('composer') !== 'none') document.body.appendChild(ta);
      ta.addEventListener('keydown', function (e) {
        if (e.key !== 'Enter') return;
        e.preventDefault(); var t = valueOf(ta); clear(ta); add('user', t);
        if (q.get('typing') === 'ends-voice') { stop.remove(); twins.forEach(function (t) { t.remove(); }); }
        setTimeout(function () { add('assistant', 'Four.'); if (q.get('speak') !== 'no') tone(); }, 200);
      });
    });
  };
</script></body></html>`;

const SIDE_CONTROLS: VoiceModeControls = {
  serviceId: 'side-test',
  url: 'https://voice-side.invalid/',
  start: ['button[aria-label^="Enter voice mode"]'],
  stop: ['button[aria-label="Exit voice mode"]'],
  dismiss: ['button:has-text("No, thank you")'],
  composer: ['textarea[aria-label="How can Grok help?"]'],
  userTranscript: '[data-message-role="user"]',
  assistantTranscript: '[data-message-role="assistant"]',
  verification: { status: 'unverified', source: 'test page' },
};

test.describe('provider voice session steps', () => {
  test.skip(process.platform !== 'darwin', 'the fixtures use say -o');

  let wav: string;
  let replyWav: string;
  test.beforeAll(() => {
    sdir = mkdtempSync(join(tmpdir(), 'ah-voice-provider-'));
    wav = join(sdir, 'q.wav');
    replyWav = join(sdir, 'r.wav');
    for (const [p, t] of [
      [wav, 'What is two plus two?'],
      [replyWav, 'Four.'],
    ]) {
      execFileSync('/usr/bin/say', ['-v', 'Samantha', '-o', `${p}.aiff`, t]);
      execFileSync('/usr/bin/afconvert', [
        '-f',
        'WAVE',
        '-d',
        'LEI16@16000',
        '-c',
        '1',
        `${p}.aiff`,
        p,
      ]);
    }
  });
  test.afterAll(() => {
    if (sdir) rmSync(sdir, { recursive: true, force: true });
  });

  /** A voice browser on the stand-in page with `query`, voice mode started. */
  async function startedSession(query: string) {
    const browser = await launchVoiceBrowser({ wavPath: wav });
    await browser.context.route('https://voice-side.invalid/**', route =>
      route.fulfill({ contentType: 'text/html', body: SIDE_PAGE }),
    );
    await browser.page.goto(`https://voice-side.invalid/${query}`);
    const frame = browser.page.mainFrame();
    const session = await PageVoiceSession.start(frame, SIDE_CONTROLS, { startTimeoutMs: 5000 });
    await expect(browser.page.locator('#overlay')).toHaveCount(0);
    // Voice mode is on once the page has opened the microphone and shows its
    // stop control (the shown one: a hidden twin may come first).
    await browser.page.locator(SIDE_CONTROLS.stop[0]).filter({ visible: true }).waitFor();
    return { browser, frame, session };
  }

  // One test per login status: each is one provider-posture launch (headed,
  // minimized before use), 15-40 s on a loaded m4.
  for (const status of [
    'not_authenticated',
    'unknown',
    'challenge',
    'terms_gate',
    'consent_required',
  ] as const satisfies readonly VoiceLoginStatus[]) {
    test(`a signed-out page is never driven: no voice control clicked, no microphone (${status})`, async () => {
      test.setTimeout(90_000);
      const page = await startVoiceTestPage(replyWav);
      try {
        const report = await runVoiceTurn({
          controls: LOCAL_TEST_PAGE_CONTROLS,
          url: page.url({}),
          wavPath: wav,
          outDir: join(sdir, `login-${status}`),
          loginCheck: async () => status,
        });
        expect(report.ok).toBe(false);
        expect(report.login).toBe(status);
        // A gate is reported by its name, a signed-out or undecided page as not_authenticated.
        const head = status === 'unknown' ? 'not_authenticated' : status;
        expect(report.problems[0].startsWith(`${head}: local-test `)).toBe(true);
        expect(report.problems[0]).toBe(loginRefusal('local-test', status));
        expect(report.problems[0]).toMatch(/voice mode was not started$/);
        expect(report.stages.voice_control_clicked).toBeNull();
        expect(report.stages.mic_opened).toBeNull();
      } finally {
        await page.close();
      }
    });
  }

  test('overlays are dismissed once, only when shown', async () => {
    const browser = await launchVoiceBrowser({ wavPath: wav });
    await browser.context.route('https://voice-side.invalid/**', route =>
      route.fulfill({ contentType: 'text/html', body: SIDE_PAGE }),
    );
    try {
      await browser.page.goto('https://voice-side.invalid/');
      const frame = browser.page.mainFrame();
      expect(
        await dismissOverlays(frame, ['button:has-text("Reject All")', ...SIDE_CONTROLS.dismiss!]),
      ).toEqual(['button:has-text("No, thank you")']);
      await expect(browser.page.locator('#overlay')).toHaveCount(0);
      expect(await dismissOverlays(frame, SIDE_CONTROLS.dismiss!)).toEqual([]);
    } finally {
      await browser.close();
    }
  });

  test('typing during voice: kept on, in the conversation, answered aloud and in text', async () => {
    test.setTimeout(60_000);
    const { browser, frame, session } = await startedSession('');
    try {
      const r = await typeDuringVoice(frame, SIDE_CONTROLS, 'what is two plus two', {
        waitMs: 8000,
      });
      expect(r).toMatchObject({
        composer: SIDE_CONTROLS.composer![0],
        voice_active_before: true,
        voice_active_after: true,
        in_conversation: true,
        answered_audibly: true,
        answered_in_text: true,
        transcript_shown: true,
        transcript_unknown_reason: null,
        assistant_after: 'Four.',
        problems: [],
      });
      expect(r.sent_at).not.toBeNull();
      // The page's boxes are evidence: attributes and geometry, never content.
      expect(r.text_boxes).toContainEqual(
        expect.objectContaining({
          tag: 'textarea',
          ariaLabel: 'How can Grok help?',
          visible: true,
        }),
      );
      expect(JSON.stringify(r.text_boxes)).not.toContain('two plus two');
      await session.stop();
    } finally {
      await browser.close();
    }
  });

  test("chatgpt.com's voice-mode box is found and typed into behind a hidden twin", async () => {
    test.setTimeout(60_000);
    // The ChatGPT composer candidates as providers.ts has them; the page's
    // other controls are the stand-in's.
    const controls: VoiceModeControls = {
      ...SIDE_CONTROLS,
      composer: voiceModeControlsFor('chatgpt').composer,
    };
    const { browser, frame, session } = await startedSession('?box=chatgpt&twin=hidden');
    try {
      const r = await typeDuringVoice(frame, controls, 'what is two plus two', { waitMs: 8000 });
      expect(r).toMatchObject({
        composer: '[role="textbox"][aria-label="Type"]',
        voice_active_before: true,
        voice_active_after: true,
        in_conversation: true,
        answered_audibly: true,
        answered_in_text: true,
        assistant_after: 'Four.',
        problems: [],
      });
      // Both boxes are recorded, the hidden one first, as chatgpt.com showed them.
      const typeBoxes = (r.text_boxes ?? []).filter(b => b.ariaLabel === 'Type');
      expect(typeBoxes.map(b => b.visible)).toEqual([false, true]);
      expect(typeBoxes[1]).toMatchObject({ role: 'textbox', tag: 'div', contentEditable: true });
      expect(typeBoxes[1].rect.width).toBeGreaterThan(0);
      // Ending voice clicks the shown stop control, not its hidden twin.
      await session.stop();
      await expect(browser.page.locator(SIDE_CONTROLS.stop[0])).toHaveCount(0);
    } finally {
      await browser.close();
    }
  });

  test('no transcript on the page is unknown, not false; a transcript without the message is false', async () => {
    test.setTimeout(60_000);
    for (const [query, expected] of [
      [
        // chatgpt.com's voice mode on 2026-11-17: answered aloud, no message shown.
        '?transcript=none',
        {
          voice_active_after: true,
          answered_audibly: true,
          in_conversation: null,
          answered_in_text: null,
          transcript_shown: false,
          assistant_after: null,
        },
      ],
      [
        '?user=drop',
        {
          answered_audibly: true,
          in_conversation: false,
          answered_in_text: true,
          transcript_shown: true,
          transcript_unknown_reason: null,
        },
      ],
    ] as const) {
      const { browser, frame, session } = await startedSession(query);
      try {
        const r = await typeDuringVoice(frame, SIDE_CONTROLS, 'what is two plus two', {
          waitMs: 3000,
        });
        expect(r, query).toMatchObject(expected);
        if (query === '?transcript=none')
          expect(r.transcript_unknown_reason).toMatch(
            /no transcript message .*\[data-message-role="user"\].* cannot be read/,
          );
        await session.stop();
      } finally {
        await browser.close();
      }
    }
  });

  test('typing that ends voice, a text-only answer and a missing composer are told apart', async () => {
    test.setTimeout(90_000);
    for (const [query, expected] of [
      [
        '?typing=ends-voice',
        { voice_active_after: false, in_conversation: true, answered_in_text: true },
      ],
      ['?speak=no', { voice_active_after: true, answered_audibly: false, answered_in_text: true }],
      [
        '?composer=none',
        {
          composer: null,
          sent_at: null,
          in_conversation: false,
          transcript_shown: null,
          voice_active_after: true,
        },
      ],
    ] as const) {
      const { browser, frame } = await startedSession(query);
      try {
        const r = await typeDuringVoice(frame, SIDE_CONTROLS, 'what is two plus two', {
          waitMs: 3000,
          composerWaitMs: 1000,
        });
        expect(r, query).toMatchObject(expected);
        if (query === '?composer=none')
          expect(r.problems[0]).toMatch(/no composer visible during voice mode/);
      } finally {
        await browser.close();
      }
    }
  });

  test('the page probe records voice controls, never page text or typed content', async () => {
    const { browser, frame } = await startedSession('');
    try {
      await frame.locator(SIDE_CONTROLS.composer![0]).fill('a private draft');
      const state = await describePage(frame, SIDE_CONTROLS);
      expect(state.location).toBe('https://voice-side.invalid/');
      // The provider posture: the page cannot tell it is automated.
      expect(state.webdriver).toBe(false);
      expect(state.stopCandidatesVisible).toEqual(SIDE_CONTROLS.stop);
      expect(state.controls.map(c => c.ariaLabel)).toContain('Exit voice mode');
      expect(state.textInputs).toContainEqual(
        expect.objectContaining({
          tag: 'textarea',
          ariaLabel: 'How can Grok help?',
          visible: true,
        }),
      );
      const json = JSON.stringify(state);
      expect(json).not.toContain('private draft');
      expect(json).not.toContain('example.test');
      expect(json).not.toContain('long conversation title');
    } finally {
      await browser.close();
    }
  });
});

// The controls are plain data: these run on every platform, unlike the
// session steps above, whose fixtures need macOS's `say`.
test.describe('the observed provider voice-mode controls', () => {
  test('the ChatGPT controls carry the voice-mode controls observed on 2026-11-17', () => {
    const chatgpt = voiceModeControlsFor('chatgpt');
    // Observed 2026-11-17; the help-article candidates stay as fallbacks.
    expect(chatgpt.start[0]).toBe('button[aria-label="Start Voice"]');
    expect(chatgpt.start).toContain('button[data-testid="composer-speech-button"]');
    expect(chatgpt.stop[0]).toBe('button[aria-label="End Voice"]');
    expect(chatgpt.stop).toContain('button[aria-label="End voice mode"]');
    expect(chatgpt.composer?.[0]).toBe('[role="textbox"][aria-label="Type"]');
    // The composer outside voice mode stays a fallback.
    expect(chatgpt.composer).toContain('[role="textbox"][aria-label*="Chat with ChatGPT"]');
    // "Dictate" is speech-to-text, not voice mode: no candidate may match it.
    expect(chatgpt.start.some(s => /dictat/i.test(s))).toBe(false);
    // Seen, but still unverified as a whole: no transcript (see providers.ts).
    expect(chatgpt.verification).toMatchObject({ status: 'unverified', observedAt: '2026-11-17' });
  });

  test('the Grok controls carry the observed voice-mode composer and overlays', () => {
    const grok = voiceModeControlsFor('grok');
    // Observed 2026-11-15; the 2026-11-03 controls stay as fallbacks.
    expect(grok.start[0]).toBe('button[data-composer-action="voice"]');
    expect(grok.start).toContain('button[aria-label^="Enter voice mode"]');
    expect(grok.composer?.[0]).toBe('textarea[aria-label^="Ask, create images"]');
    expect(grok.composer).toContain('textarea[aria-label="How can Grok help?"]');
    // Driven again on 2026-11-17 (the m1-mini rerun and side channel).
    expect(grok.verification).toMatchObject({ status: 'verified', observedAt: '2026-11-17' });
    expect(grok.dismiss).toEqual([
      'button:has-text("Reject All")',
      'button:has-text("No, thank you")',
    ]);
    // The fallback must not match the stop control's label.
    expect(grok.start.some(s => /\*="voice mode"/.test(s))).toBe(false);
  });
});

/** A Chromium cookie database at `path` with `rows` rows (the table the store rule counts). */
function cookieDb(path: string, rows: number): void {
  mkdirSync(dirname(path), { recursive: true });
  const inserts = Array.from({ length: rows }, (_, i) => `INSERT INTO cookies VALUES ('h${i}');`);
  execFileSync(findExecutable('sqlite3') ?? 'sqlite3', [
    path,
    `CREATE TABLE cookies (host_key TEXT);${inserts.join('')}`,
  ]);
}

test.describe('the session store a provider voice run copies', () => {
  let base: string;
  test.beforeAll(() => {
    base = mkdtempSync(join(tmpdir(), 'ah-voice-store-'));
  });
  test.afterAll(() => {
    if (base) rmSync(base, { recursive: true, force: true });
  });

  test("the engine's rule: Default/ only when it alone has cookies", () => {
    expect(chooseManagedSessionStore(null, null)).toBe('root');
    expect(chooseManagedSessionStore(0, 5)).toBe('root');
    expect(chooseManagedSessionStore(3, 5)).toBe('root');
    expect(chooseManagedSessionStore(3, 0)).toBe('default');
    expect(chooseManagedSessionStore(3, null)).toBe('default');
  });

  test("copies the engine's store as the Default profile and only reads the original", () => {
    const profiles = join(base, 'profiles');
    // The Electron session store (cookies in the directory itself) next to an
    // older Default/ profile, as on m4.
    const root = makeProfile(profiles, 'default', ['https://grok.com']);
    const chromium = join(root, 'browsers', 'chromium');
    cookieDb(join(chromium, 'Cookies'), 2);
    writeFileSync(join(chromium, 'Local State'), '{}');
    mkdirSync(join(chromium, 'Local Storage', 'leveldb'), { recursive: true });
    writeFileSync(join(chromium, 'Local Storage', 'leveldb', 'root-marker'), 'r');
    mkdirSync(join(chromium, 'Code Cache'));
    writeFileSync(join(chromium, 'Code Cache', 'x'), 'c');
    writeFileSync(join(chromium, 'DevToolsActivePort'), '1');
    writeFileSync(join(chromium, 'SingletonCookie'), '');
    cookieDb(join(chromium, 'Default', 'Network', 'Cookies'), 3);
    writeFileSync(join(chromium, 'Default', 'default-marker'), 'd');
    // A profile whose only cookies are in Default/ (a standalone Chromium's).
    const legacy = makeProfile(profiles, 'legacy', ['https://grok.com']);
    cookieDb(join(legacy, 'browsers', 'chromium', 'Default', 'Cookies'), 1);
    writeFileSync(join(legacy, 'browsers', 'chromium', 'Default', 'default-marker'), 'd');

    const env = { AGENT_BROWSER_PROFILES_DIR: profiles, HOME: base };
    const before = tree(profiles);
    const copy = copyManagedSessionStore(resolveManagedProfile('grok', 'default', env));
    try {
      expect(copy.store).toBe('root');
      expect(copy.storeDir).toBe(chromium);
      const d = join(copy.userDataDir, 'Default');
      expect(existsSync(join(d, 'Cookies'))).toBe(true);
      expect(existsSync(join(d, 'Local Storage', 'leveldb', 'root-marker'))).toBe(true);
      // Not the other store, not the caches, not a running instance's files.
      for (const gone of ['Default', 'Code Cache', 'DevToolsActivePort', 'SingletonCookie'])
        expect(existsSync(join(d, gone)), gone).toBe(false);
      expect(existsSync(join(d, 'default-marker'))).toBe(false);
      expect(existsSync(join(copy.userDataDir, 'Local State'))).toBe(true);
      expect(existsSync(join(copy.userDataDir, '.store-probe'))).toBe(false);
    } finally {
      rmSync(copy.userDataDir, { recursive: true, force: true });
    }
    const old = copyManagedSessionStore(resolveManagedProfile('grok', 'legacy', env));
    try {
      expect(old.store).toBe('default');
      expect(old.storeDir).toBe(join(legacy, 'browsers', 'chromium', 'Default'));
      expect(existsSync(join(old.userDataDir, 'Default', 'default-marker'))).toBe(true);
      expect(existsSync(join(old.userDataDir, 'Default', 'Cookies'))).toBe(true);
    } finally {
      rmSync(old.userDataDir, { recursive: true, force: true });
    }
    expect(tree(profiles)).toEqual(before);
  });

  test('counts cookie rows with the sqlite3 findExecutable resolves, by its path', () => {
    test.skip(process.platform === 'win32', 'POSIX PATH search and a shell-script stand-in');
    // countCookieRows (../managed-profile.ts) resolves sqlite3 with
    // findExecutable and starts it by that path, so the spawn never searches
    // PATH itself: on macOS libuv's search costs one posix_spawn per PATH
    // entry on the calling thread, which in the dev shell on a loaded m4
    // outlasted the count's 5 s timeout (../executable-path.ts). That cost
    // cannot be produced reliably here, so the test uses the one input on
    // which the two searches choose differently: an empty PATH entry, which
    // the spawn's own search (libuv's on macOS, execvp(3) in the child on
    // Linux; https://github.com/libuv/libuv/blob/v1.x/src/unix/process.c)
    // reads as the working directory and findExecutable skips. The stand-in
    // `sqlite3` in the working directory records that it ran and fails, so it
    // runs only if the count spawns `sqlite3` by name.
    const real = findExecutable('sqlite3');
    expect(real, 'sqlite3 in PATH').not.toBeNull();
    const dir = join(base, 'sqlite3-lookup');
    const cwd = join(dir, 'cwd');
    mkdirSync(cwd, { recursive: true });
    const ran = join(dir, 'stand-in-ran');
    // Only shell builtins: the PATH below has nothing but sqlite3's directory.
    writeFileSync(join(cwd, 'sqlite3'), `#!/bin/sh\n: > '${ran}'\nexit 1\n`);
    chmodSync(join(cwd, 'sqlite3'), 0o755);
    // Cookies only in Default/: the store rule picks `default` only when both
    // counts were read (null, null would pick `root`).
    const profiles = join(dir, 'profiles');
    const root = makeProfile(profiles, 'default', ['https://grok.com']);
    const chromium = join(root, 'browsers', 'chromium');
    cookieDb(join(chromium, 'Cookies'), 0);
    cookieDb(join(chromium, 'Default', 'Cookies'), 2);
    const profile = resolveManagedProfile('grok', 'default', {
      AGENT_BROWSER_PROFILES_DIR: profiles,
      HOME: dir,
    });

    const savedPath = process.env.PATH;
    const savedCwd = process.cwd();
    let copy: ReturnType<typeof copyManagedSessionStore>;
    try {
      process.env.PATH = ['', dirname(real!)].join(delimiter);
      process.chdir(cwd);
      copy = copyManagedSessionStore(profile);
    } finally {
      process.chdir(savedCwd);
      process.env.PATH = savedPath;
    }
    try {
      expect(existsSync(ran), 'the working directory sqlite3 ran').toBe(false);
      expect(copy.store).toBe('default');
    } finally {
      rmSync(copy.userDataDir, { recursive: true, force: true });
    }
  });
});

/** The runtime the adapters are given in these tests (any Chromium in their supported range). */
const RUNTIME = {
  browserFamily: 'chromium' as const,
  chromium: parseBrowserVersion('140.0.7339.16'),
};

/** Markup for a gate control that reports its click to the router as `c`. */
const reports = (c: string) => `onclick="fetch('/__click?c=${c}')"`;

/**
 * Answer every request of `context` from `pages` (by URL prefix, else an
 * empty page) and record each reported click in `clicks` and each URL in
 * `requests`. Nothing leaves the machine.
 */
async function routeGatePages(
  context: BrowserContext,
  pages: Record<string, string>,
  clicks: string[],
  requests: string[] = [],
): Promise<void> {
  await context.route('**/*', route => {
    const url = route.request().url();
    requests.push(url);
    if (url.includes('/__click')) {
      clicks.push(new URL(url).searchParams.get('c') ?? '?');
      return route.fulfill({ body: '' });
    }
    const hit = Object.keys(pages).find(prefix => url.startsWith(prefix));
    return route.fulfill({
      contentType: 'text/html',
      body: hit ? pages[hit] : '<!doctype html><title>stub</title>',
    });
  });
}

const GROK_TOS_GATE = `<!doctype html><title>Grok</title><h1>We updated our terms</h1>
<button ${reports('got-it')}>Got it</button>`;
const GEMINI_CONSENT_MODAL = `<!doctype html><title>Gemini</title>
<div role="dialog" aria-modal="true"><p>Before you continue to Google</p>
<button ${reports('reject-all')}>Reject all</button>
<button ${reports('accept-all')}>Accept all</button>
<button ${reports('i-agree')}>I agree</button></div>`;
const GOOGLE_CONSENT_PAGE = `<!doctype html><title>Before you continue</title>
<button ${reports('consent-accept')}>Accept all</button>`;
const GEMINI_SIGNED_OUT = `<!doctype html><title>Gemini</title>
<a href="https://accounts.google.com/ServiceLogin?continue=x" ${reports('sign-in')}>Sign in</a>`;
const CHALLENGE_PAGE = `<!doctype html><title>Just a moment...</title>
<label><input type="checkbox" ${reports('verify')}> Verify you are human</label>`;

test.describe('the voice path answers no login, terms, consent or challenge control', () => {
  test.skip(process.platform !== 'darwin', 'the fixtures use say -o');
  let wav: string;
  let gdir: string;
  test.beforeAll(() => {
    gdir = mkdtempSync(join(tmpdir(), 'ah-voice-gates-'));
    wav = join(gdir, 'q.wav');
    execFileSync('/usr/bin/say', ['-v', 'Samantha', '-o', `${wav}.aiff`, 'Hello.']);
    execFileSync('/usr/bin/afconvert', [
      '-f',
      'WAVE',
      '-d',
      'LEI16@16000',
      '-c',
      '1',
      `${wav}.aiff`,
      wav,
    ]);
  });
  test.afterAll(() => {
    if (gdir) rmSync(gdir, { recursive: true, force: true });
  });

  /** A voice browser whose requests the gate pages answer. */
  async function gateBrowser(pages: Record<string, string>) {
    const browser = await launchVoiceBrowser({ wavPath: wav });
    const clicks: string[] = [];
    const requests: string[] = [];
    await routeGatePages(browser.context, pages, clicks, requests);
    return { browser, clicks, requests, frame: browser.page.mainFrame() };
  }

  test("Grok's terms gate is reported as terms_gate, never accepted", async () => {
    test.setTimeout(60_000);
    const { browser, clicks, frame } = await gateBrowser({
      'https://grok.com/tos-gate': GROK_TOS_GATE,
    });
    try {
      await browser.page.goto('https://grok.com/tos-gate');
      expect(await voiceLoginCheckFor('grok', 2000)(frame)).toBe('terms_gate');
      await browser.page.waitForTimeout(500);
      expect(clicks).toEqual([]);
      // ah ask's check (no readOnly) answers it, and the counter sees that.
      await new GrokAdapter(RUNTIME).verifyLogin(frame);
      await expect.poll(() => clicks).toEqual(['got-it']);
    } finally {
      await browser.close();
    }
  });

  test("Google's consent modal and consent page are consent_required, never answered", async () => {
    test.setTimeout(90_000);
    const { browser, clicks, frame } = await gateBrowser({
      'https://gemini.google.com/app': GEMINI_CONSENT_MODAL,
      'https://consent.google.com/': GOOGLE_CONSENT_PAGE,
    });
    try {
      await browser.page.goto('https://gemini.google.com/app');
      expect(await voiceLoginCheckFor('gemini', 2000)(frame)).toBe('consent_required');
      await browser.page.goto(
        'https://consent.google.com/ml?continue=https://gemini.google.com/app',
      );
      expect(await voiceLoginCheckFor('gemini', 2000)(frame)).toBe('consent_required');
      await browser.page.waitForTimeout(500);
      expect(clicks).toEqual([]);
      // ah ask's check accepts the modal.
      await browser.page.goto('https://gemini.google.com/app');
      await new GeminiAdapter(RUNTIME).verifyLogin(frame).catch(() => undefined);
      await expect.poll(() => clicks).toContain('accept-all');
    } finally {
      await browser.close();
    }
  });

  test('a signed-out Gemini page is not_authenticated without a trip through the sign-in flow', async () => {
    test.setTimeout(60_000);
    const { browser, clicks, requests, frame } = await gateBrowser({
      'https://gemini.google.com/app': GEMINI_SIGNED_OUT,
    });
    // A Google session cookie (a test value) is what makes ah ask's check
    // try the passive sign-in through accounts.google.com.
    await browser.context.addCookies([
      { name: 'SID', value: 'test-only', domain: '.google.com', path: '/', secure: true },
    ]);
    const accounts = () => requests.filter(u => u.startsWith('https://accounts.google.com'));
    try {
      await browser.page.goto('https://gemini.google.com/app');
      expect(await voiceLoginCheckFor('gemini', 2000)(frame)).toBe('not_authenticated');
      expect(clicks).toEqual([]);
      expect(accounts()).toEqual([]);
      expect(browser.page.url()).toBe('https://gemini.google.com/app');
      // ah ask's check does go through the sign-in flow on the same page.
      await new GeminiAdapter(RUNTIME).verifyLogin(frame).catch(() => undefined);
      expect(accounts().length).toBeGreaterThan(0);
    } finally {
      await browser.close();
    }
  });

  test('a bot-challenge page is challenge, never answered, on any provider', async () => {
    test.setTimeout(90_000);
    for (const [service, url] of [
      ['chatgpt', 'https://chatgpt.com/'],
      ['grok', 'https://grok.com/'],
      ['gemini', 'https://gemini.google.com/app'],
    ] as const) {
      const { browser, clicks, frame } = await gateBrowser({ [url]: CHALLENGE_PAGE });
      try {
        await browser.page.goto(url);
        expect(await voiceLoginCheckFor(service, 2000)(frame), service).toBe('challenge');
        await browser.page.waitForTimeout(300);
        expect(clicks, service).toEqual([]);
      } finally {
        await browser.close();
      }
    }
  });

  test('a voice turn on a challenge page reports challenge and starts nothing', async () => {
    test.setTimeout(60_000);
    const report = await runVoiceTurn({
      controls: LOCAL_TEST_PAGE_CONTROLS,
      url: `data:text/html,${encodeURIComponent(CHALLENGE_PAGE)}`,
      wavPath: wav,
      outDir: join(gdir, 'challenge-turn'),
      loginCheck: voiceLoginCheckFor('chatgpt', 1500),
    });
    expect(report.login).toBe('challenge');
    expect(report.problems[0]).toMatch(/^challenge: local-test shows a bot-challenge page; /);
    expect(report.problems.join('\n')).not.toMatch(/login check reported unknown/);
    expect(report.stages.voice_control_clicked).toBeNull();
    expect(report.stages.mic_opened).toBeNull();
  });

  // The probe clicks only on a signed-in page without a challenge: one test
  // per case, each one provider-posture probe launch (headed, minimized).
  const probeControls: VoiceModeControls = {
    ...SIDE_CONTROLS,
    start: ['button[aria-label^="Enter voice mode"]'],
  };
  const probePage = (title: string) =>
    `data:text/html,${encodeURIComponent(
      `<!doctype html><title>${title}</title><button aria-label="Enter voice mode">v</button>`,
    )}`;
  const refusedProbeCases: Array<[string, VoiceLoginStatus | undefined, RegExp]> = [
    [
      'Grok',
      'unknown',
      /^not_authenticated: side-test login check reported unknown; nothing was clicked$/,
    ],
    ['Grok', 'not_authenticated', /^not_authenticated: /],
    ['Grok', 'terms_gate', /^terms_gate: side-test .*nothing was clicked$/],
    ['Grok', 'consent_required', /^consent_required: /],
    ['Grok', undefined, /^not_authenticated: side-test login check reported nothing; /],
    [
      'Just a moment...',
      'authenticated',
      /^challenge: side-test shows a bot-challenge page; .*nothing was clicked$/,
    ],
  ];
  for (const [title, login, expected] of refusedProbeCases) {
    test(`the probe does not click: ${title} / ${login ?? 'no login check'}`, async () => {
      test.setTimeout(90_000);
      const r = await probeProviderPage({
        controls: probeControls,
        url: probePage(title),
        loginCheck: login === undefined ? undefined : async () => login,
        click: true,
        settleMs: 300,
      });
      // The control was there to click, and was not clicked.
      expect(r.before?.startCandidatesVisible).toEqual(probeControls.start);
      expect(r.clicked).toBeNull();
      expect(r.after).toBeNull();
      expect(r.errors[0]).toMatch(expected);
    });
  }

  test('the probe clicks on a signed-in page without a challenge', async () => {
    test.setTimeout(90_000);
    // The same control as the refused cases, which shows they could have clicked it.
    const ok = await probeProviderPage({
      controls: probeControls,
      url: probePage('Grok'),
      loginCheck: async () => 'authenticated',
      click: true,
      settleMs: 300,
    });
    expect(ok.clicked).toBe(probeControls.start[0]);
    // A probe is a provider run: headed, offscreen, the end-user posture.
    expect(ok.window).toBe('offscreen');
    expect(ok.headless).toBe(false);
  });

  test('overlays with gate wording are never dismissed, whatever the selector', async () => {
    const { browser, clicks, frame } = await gateBrowser({
      'https://voice-side.invalid/': `<!doctype html><button id="a" ${reports('accept')}>Accept all</button>
        <button id="t" aria-label="Accept the terms" ${reports('terms')}>OK</button>
        <button id="n" ${reports('no')}>No, thank you</button>`,
    });
    try {
      await browser.page.goto('https://voice-side.invalid/');
      expect(
        await dismissOverlays(frame, ['#a', '#t', 'button:has-text("I agree")', '#n']),
      ).toEqual(['#n']);
      await expect.poll(() => clicks).toEqual(['no']);
    } finally {
      await browser.close();
    }
  });
});

test('no provider dismiss list names a login, terms, consent or challenge control', () => {
  // Independent of the runtime guard's own pattern: the words the spec rules out.
  const gate = /log\s*-?\s*in|sign\s*-?\s*in|terms|accept|agree|consent|verify|challenge/i;
  for (const service of ['chatgpt', 'gemini', 'grok', 'local-test']) {
    for (const sel of voiceModeControlsFor(service).dismiss ?? []) {
      expect(sel, `${service}: ${sel}`).not.toMatch(gate);
      expect(GATE_CONTROL_WORDS.test(sel), `${service}: ${sel}`).toBe(false);
    }
  }
  // The runtime guard refuses each of those words.
  for (const w of [
    'Log in',
    'Sign in',
    'Sign-in',
    'Sign up',
    'Terms of Service',
    'Accept all',
    'I agree',
    'Manage consent',
    'Verify you are human',
    'Challenge',
    'Got it',
  ])
    expect(GATE_CONTROL_WORDS.test(w), w).toBe(true);
});
