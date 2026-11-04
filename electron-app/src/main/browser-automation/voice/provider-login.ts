/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The login check a provider voice run makes before it starts voice mode:
 * the adapters' own `verifyLogin` (the check `ah ask`'s `verifyLoginStatus`
 * RPC runs, electron-app/src/main/automation-rpc.ts), polled the same way
 * while the page still reports `unknown`, but read-only
 * (`VerifyLoginOptions.readOnly`): the voice path answers no login, terms,
 * consent or challenge control (specs/Voice-Backend-System.md, "Profile and
 * login"), so a page held by one is reported by its gate (`terms_gate`,
 * `consent_required`, `challenge`) and not driven further. A bot-challenge
 * interstitial is recognised here, before the adapter is asked, because it
 * is the same on every provider (CHALLENGE_PAGE_EXPRESSION).
 *
 * Only the status is kept: the account name an adapter may extract is
 * dropped here, so it never reaches a report, a log or an export.
 *
 * A separate module from providers.ts because the adapters import
 * providers.ts (their `voiceModeControls()`).
 */

import type { Frame } from 'playwright';
import { ChatGptAdapter } from '../adapters/chatgpt/index.js';
import { GeminiAdapter } from '../adapters/gemini/index.js';
import { GrokAdapter } from '../adapters/grok/index.js';
import type { LoginGate, LoginStatus, VerifyLoginOptions } from '../adapters/types.js';
import { type AutomationBrowserRuntime, parseBrowserVersion } from '../adapters/runtime.js';

/**
 * A login status without the account name; a gate (types.ts `LoginGate`)
 * when the page waits for an answer the voice path does not give.
 */
export type VoiceLoginStatus = 'authenticated' | 'not_authenticated' | 'unknown' | LoginGate;

/** The statuses that name a gate (the page asks for an answer). */
export const LOGIN_GATES: readonly LoginGate[] = ['terms_gate', 'consent_required', 'challenge'];

/**
 * In-page test for a bot-challenge interstitial (Cloudflare's "Just a
 * moment…" and similar pages, a challenge iframe or form). Plain ES2020 in a
 * string for the reason audio-tap.ts gives. Shared with provider-probe.ts.
 */
export const CHALLENGE_PAGE_EXPRESSION = `(function () {
  return /just a moment|attention required|verify you are human|unusual traffic/i.test(document.title || '') ||
    !!document.querySelector('iframe[src*="challenges.cloudflare.com"], #challenge-form, #cf-challenge-running');
})()`;

/** Whether `frame` shows a bot-challenge interstitial (false when it cannot tell). */
export async function showsChallengePage(frame: Frame): Promise<boolean> {
  return ((await frame.evaluate(CHALLENGE_PAGE_EXPRESSION).catch(() => false)) as boolean) === true;
}

/** Checks one page's login state. */
export type VoiceLoginCheck = (frame: Frame) => Promise<VoiceLoginStatus>;

type Verifier = { verifyLogin(frame: Frame, options?: VerifyLoginOptions): Promise<LoginStatus> };

const VERIFIERS: Record<string, (runtime: AutomationBrowserRuntime) => Verifier> = {
  chatgpt: runtime => new ChatGptAdapter(runtime),
  gemini: runtime => new GeminiAdapter(runtime),
  grok: runtime => new GrokAdapter(runtime),
};

/**
 * The runtime the adapter is told it runs in: the voice browser's own
 * Chromium, read from the page's user agent (`Chrome/<version>`), since the
 * adapters' default detection reads Electron's `process.versions.chrome`,
 * which a Node driver does not have.
 */
async function pageRuntime(frame: Frame): Promise<AutomationBrowserRuntime> {
  const ua = (await frame.evaluate('navigator.userAgent')) as string;
  const m = /(?:Headless)?Chrome\/(\d+\.\d+\.\d+(?:\.\d+)?)/.exec(ua);
  if (!m) throw new Error(`cannot read the Chromium version from the user agent`);
  return { browserFamily: 'chromium', chromium: parseBrowserVersion(m[1]) };
}

/**
 * The read-only login check of `service`: a bot-challenge page is
 * `challenge`; otherwise the adapter's `verifyLogin` with `readOnly`, every
 * 1.5 s while it reports `unknown` or the page shows a challenge, for at most
 * `timeoutMs` (default 25 s, the RPC's bound; a challenge that the browser
 * clears by itself is waited out, never answered). A terms or consent gate
 * ends the check at once: it does not clear without an answer. An adapter
 * error counts as `unknown`.
 *
 * @throws Error for a service without an adapter login check
 */
export function voiceLoginCheckFor(service: string, timeoutMs = 25_000): VoiceLoginCheck {
  const make = VERIFIERS[service];
  if (!make) throw new Error(`no login check for service "${service}"`);
  let adapter: Verifier | null = null;
  return async frame => {
    adapter ??= make(await pageRuntime(frame));
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      let status: VoiceLoginStatus;
      if (await showsChallengePage(frame)) {
        status = 'challenge';
      } else {
        const result: LoginStatus = await adapter!
          .verifyLogin(frame, { readOnly: true })
          .catch(() => ({ status: 'unknown' as const }));
        status = result.status === 'unknown' && result.gate ? result.gate : result.status;
      }
      if (status === 'terms_gate' || status === 'consent_required') return status;
      if ((status !== 'unknown' && status !== 'challenge') || Date.now() >= deadline) return status;
      await new Promise(r => setTimeout(r, 1500));
    }
  };
}
