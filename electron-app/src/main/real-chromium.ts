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
 * @see https://playwright.dev/docs/api/class-browsertype#browser-type-launch-persistent-context
 * @module real-chromium
 */

import { chromium, type BrowserContext } from 'playwright';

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
    ignoreDefaultArgs: ['--enable-automation'],
    args,
  });
}
