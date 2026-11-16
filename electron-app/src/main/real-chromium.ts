/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Launching a REAL Chromium-family browser (Google Chrome, Chromium, Brave,
 * Edge) with Playwright's `launchPersistentContext`, shared by the `ah ask
 * --browser` engine (`AutomationRpcServer.launchRealChromium`) and the
 * forwarding-setup window (`setup-browser.ts`).
 *
 * Playwright controls the browser it launches over `--remote-debugging-pipe`
 * (a pair of inherited file descriptors no other process can open), never a
 * TCP debugging port: {@link launchRealChromiumContext} refuses arguments that
 * would add one (`specs/Email-Login-Link-Forwarding.md` § 4, "Launch and
 * transport").
 *
 * The automation-tell removal here (dropping `--enable-automation`,
 * {@link STEALTH_INIT_SCRIPT}, {@link PAGE_VISIBILITY_SPOOF_SCRIPT}) is also
 * what the browser voice backend applies to its provider runs
 * (`browser-automation/voice/voice-browser.ts`, the "end-user" posture of
 * `specs/Voice-Backend-System.md`), together with
 * {@link AUTOMATION_CONTROLLED_DISABLED_ARG} and the offscreen headed window
 * ({@link OFFSCREEN_WINDOW_ARGS}, {@link moveWindowOffscreen}).
 *
 * @see https://playwright.dev/docs/api/class-browsertype#browser-type-launch-persistent-context
 * @module real-chromium
 */

import { chromium, type BrowserContext, type Page } from 'playwright';

/**
 * Stealth / "look like an ordinary browser" init script, applied before any
 * page script runs (Playwright `addInitScript`). The automation browser is a
 * real Chromium, but a few residual tells make sites (notably Google's OAuth
 * "secure browsers" check, and chatgpt.com's edge) treat it as automation:
 *
 * - `navigator.webdriver === true` — set because the window is driven over CDP.
 * - **Broken/absent WebGL** — on headless/no-GPU hosts the browser previously ran
 *   with `--disable-gpu`, so `canvas.getContext('webgl')` returned `null`; a real
 *   desktop Chrome always has WebGL. The browser now runs software WebGL
 *   (SwiftShader), whose `UNMASKED_RENDERER` string ("SwiftShader"/"llvmpipe") is
 *   itself a software-rendering tell, so we present a plausible hardware GPU.
 * - Missing `window.chrome.runtime` and a duplicated `navigator.languages`
 *   entry are lesser tells.
 *
 * It deliberately does NOT touch Page Visibility: that override is
 * {@link PAGE_VISIBILITY_SPOOF_SCRIPT}, which only the offscreen `ah ask`
 * paths add. The forwarding-setup window must be able to prove that it is
 * visible, and with the override `document.visibilityState` would always read
 * `visible`.
 *
 * Kept as a single self-contained function so it serializes cleanly for
 * `addInitScript` (no external references).
 */
export const STEALTH_INIT_SCRIPT = (): void => {
  try {
    Object.defineProperty(navigator, 'webdriver', { configurable: true, get: () => false });
  } catch {
    /* ignore */
  }
  // A plausible desktop GPU so WebGL fingerprinting doesn't see SwiftShader/llvmpipe.
  try {
    const VENDOR = 0x9245; // UNMASKED_VENDOR_WEBGL
    const RENDERER = 0x9246; // UNMASKED_RENDERER_WEBGL
    const spoofVendor = 'Google Inc. (Intel)';
    const spoofRenderer =
      'ANGLE (Intel, Mesa Intel(R) UHD Graphics (CML GT2), OpenGL 4.6 (Core Profile))';
    const patch = (proto: { prototype: { getParameter: (p: number) => unknown } } | undefined) => {
      if (!proto || !proto.prototype || !proto.prototype.getParameter) return;
      const orig = proto.prototype.getParameter;
      proto.prototype.getParameter = function (param: number) {
        if (param === VENDOR) return spoofVendor;
        if (param === RENDERER) return spoofRenderer;
        return orig.call(this, param);
      };
    };
    patch((globalThis as any).WebGLRenderingContext);
    patch((globalThis as any).WebGL2RenderingContext);
  } catch {
    /* ignore */
  }
  // Real Chrome exposes window.chrome.runtime; automation builds often lack it.
  try {
    const w = window as any;
    w.chrome = w.chrome || {};
    if (!w.chrome.runtime) w.chrome.runtime = {};
  } catch {
    /* ignore */
  }
  // De-duplicate navigator.languages (["en-US","en","en"] → ["en-US","en"]).
  try {
    Object.defineProperty(navigator, 'languages', {
      configurable: true,
      get: () => ['en-US', 'en'],
    });
  } catch {
    /* ignore */
  }
};

/**
 * Page Visibility spoofed visible, for the `ah ask` automation windows, which
 * are offscreen or hidden: some sites pause work for backgrounded tabs
 * (https://html.spec.whatwg.org/multipage/interaction.html#page-visibility).
 * Never applied to a forwarding-setup window (see {@link STEALTH_INIT_SCRIPT}).
 */
export const PAGE_VISIBILITY_SPOOF_SCRIPT = (): void => {
  try {
    Object.defineProperty(document, 'visibilityState', {
      configurable: true,
      get: () => 'visible',
    });
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => false });
    (document as any).hasFocus = () => true;
  } catch {
    /* page may restrict redefinition */
  }
};

/**
 * Playwright default switches a real-Chromium launch drops
 * (`ignoreDefaultArgs`). `--enable-automation` turns on Blink's
 * `AutomationControlled` feature, which makes `navigator.webdriver` true, and
 * shows the "controlled by automated test software" infobar.
 *
 * @see https://playwright.dev/docs/api/class-browsertype#browser-type-launch-option-ignore-default-args
 * @see https://developer.mozilla.org/en-US/docs/Web/API/Navigator/webdriver
 */
export const REAL_CHROMIUM_DROPPED_DEFAULT_ARGS: readonly string[] = Object.freeze([
  '--enable-automation',
]);

/**
 * Turns Blink's `AutomationControlled` feature off, so `navigator.webdriver`
 * is false even though the browser is driven over Playwright's pipe. Chromium
 * keeps only the last `--disable-blink-features` switch of a command line, so
 * a caller must not pass a second one.
 *
 * @see https://chromium.googlesource.com/chromium/src/+/main/third_party/blink/renderer/platform/runtime_enabled_features.json5
 */
export const AUTOMATION_CONTROLLED_DISABLED_ARG = '--disable-blink-features=AutomationControlled';

/**
 * Add the init scripts that remove the in-page automation tells to every page
 * of `context`, before any page script runs: {@link STEALTH_INIT_SCRIPT}
 * always, and {@link PAGE_VISIBILITY_SPOOF_SCRIPT} only for a window the
 * operator does not see (`offscreen`), as the offscreen `ah ask` paths do.
 */
export async function addEndUserInitScripts(
  context: BrowserContext,
  options: { offscreen: boolean },
): Promise<void> {
  await context.addInitScript(STEALTH_INIT_SCRIPT);
  if (options.offscreen) await context.addInitScript(PAGE_VISIBILITY_SPOOF_SCRIPT);
}

/**
 * The window placement of an offscreen HEADED real Chromium: a window asked
 * for far off the screen, at a desktop size.
 *
 * A headed window (rather than a headless browser) is what keeps the browser
 * an ordinary one: headless Chromium has its own tells (`HeadlessChrome` in
 * the user agent, `navigator.webdriver` true). The position does not keep the
 * window off the screen everywhere, though. Measured on m4 (macOS, Chrome for
 * Testing 147, 2026-11-16): the first window of a persistent context opened
 * at 0,30 despite `--window-position=-32000,-32000`, and moving it there with
 * CDP left it clamped to the screen's left edge with 40 px showing. So
 * {@link moveWindowOffscreen} minimizes the window once the browser is up,
 * and the position only helps where the window system honours it. The size
 * keeps `window.outerWidth`/`outerHeight` consistent with Playwright's
 * default 1280×720 viewport, as an ordinary window's are; a window smaller
 * than the page's viewport is itself an automation tell.
 */
export const OFFSCREEN_WINDOW_ARGS: readonly string[] = Object.freeze([
  '--window-position=-32000,-32000',
  '--window-size=1280,800',
]);

/**
 * Take the window that shows `page` off the operator's screen: minimize it
 * (CDP `Browser.setWindowBounds`). The page keeps running as in a visible
 * window: timers and animation frames are not throttled, because Playwright's
 * default switches include `--disable-backgrounding-occluded-windows` and
 * `--disable-renderer-backgrounding`, and Web Audio, `getUserMedia` and input
 * events work (measured on m4, 2026-11-16). Resolves once the window reports
 * itself minimized, and throws if it does not within `timeoutMs`, so an
 * offscreen launch never silently leaves a window on the screen.
 *
 * @see https://chromedevtools.github.io/devtools-protocol/tot/Browser/#method-setWindowBounds
 */
export async function moveWindowOffscreen(page: Page, timeoutMs = 10_000): Promise<void> {
  const cdp = await page.context().newCDPSession(page);
  try {
    const { windowId } = await cdp.send('Browser.getWindowForTarget');
    await cdp.send('Browser.setWindowBounds', { windowId, bounds: { windowState: 'minimized' } });
    // The state changes asynchronously (the minimize animation on macOS).
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      const { bounds } = await cdp.send('Browser.getWindowBounds', { windowId });
      if (bounds.windowState === 'minimized') return;
      if (Date.now() > deadline) {
        throw new Error(
          `the browser window did not minimize within ${timeoutMs} ms (state ${bounds.windowState})`,
        );
      }
      await new Promise(resolve => setTimeout(resolve, 100));
    }
  } finally {
    await cdp.detach().catch(() => undefined);
  }
}

/** What {@link launchRealChromiumContext} launches. */
export interface RealChromiumLaunch {
  /** The browser executable. */
  executablePath: string;
  /** The `--user-data-dir`. */
  userDataDir: string;
  /** Headless or headed. The setup window passes the constant `false`. */
  headless: boolean;
  /** Launch timeout. */
  timeoutMs: number;
  /**
   * A fixed viewport, or `null` to let the page follow the window size (a
   * headed window the operator may resize).
   */
  viewport: { width: number; height: number } | null;
  /** The environment variables the decision about Wayland is made from. */
  env?: NodeJS.ProcessEnv;
}

/**
 * The browser arguments for a real-Chromium launch.
 *
 * `--password-store=basic` matches the login flow so Chromium does not block
 * on a system keyring; the next two suppress first-run/default-browser
 * interstitials. Headed on Wayland needs the Ozone platform explicitly,
 * otherwise Chromium tries X11 and aborts with "Missing X server".
 */
export function realChromiumArgs(
  headless: boolean,
  env: NodeJS.ProcessEnv = process.env,
): string[] {
  const args = ['--password-store=basic', '--no-first-run', '--no-default-browser-check'];
  if (!headless && process.platform === 'linux' && env.WAYLAND_DISPLAY) {
    args.push('--ozone-platform=wayland', '--enable-features=UseOzonePlatform');
  }
  return args;
}

/**
 * Throw when `args` would expose a TCP debugging port: any local process that
 * reaches such a port could drive every signed-in site of the profile.
 */
export function assertNoRemoteDebuggingPort(args: readonly string[]): void {
  for (const arg of args) {
    if (/^--remote-debugging-(port|address)(=|$)/.test(arg)) {
      throw new Error('a remote-debugging port is never opened for a real-Chromium launch');
    }
  }
}

/**
 * Launch a real Chromium with `launchPersistentContext` (module documentation).
 *
 * Playwright's `--enable-automation` is stripped: it flips
 * `navigator.webdriver` and other automation tells that bot detection keys on.
 * No cookies are imported here; a caller that wants cookie priming (only `ah
 * ask`) does it on the returned context.
 */
export async function launchRealChromiumContext(
  options: RealChromiumLaunch,
): Promise<BrowserContext> {
  const args = realChromiumArgs(options.headless, options.env);
  assertNoRemoteDebuggingPort(args);
  return chromium.launchPersistentContext(options.userDataDir, {
    executablePath: options.executablePath,
    headless: options.headless,
    timeout: options.timeoutMs,
    viewport: options.viewport,
    ignoreDefaultArgs: [...REAL_CHROMIUM_DROPPED_DEFAULT_ARGS],
    args,
  });
}
