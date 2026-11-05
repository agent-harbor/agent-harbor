/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Gemini login check: tell a signed-in Gemini page from a signed-out one.
 *
 * Gemini serves a usable page to signed-out visitors, with an empty sidebar
 * and a "Sign in" control in the One Google bar, so "the page loaded" or "the
 * page has a Google bar" says nothing about the session. A page is signed in
 * only when it carries the account control, whose `aria-label` names the
 * account (`Google Account: <name> (<email>)`, on an `<a>` in the current UI),
 * and no sign-in control. Signed-out markers are checked first: a page that
 * shows both (a Google session whose Gemini cookies were rotated away) is
 * signed out.
 *
 * Specified in `specs/Encrypted-Chat-History-Database.md` §6.5.
 */

/** What the page shows about the Google session. */
export type GeminiLoginPageState =
  | { state: 'signed-in'; account: string }
  | { state: 'signed-out'; marker: string }
  | { state: 'indeterminate' };

/** Where a frame is, as far as the Gemini session is concerned. */
export type GeminiLoginHost =
  /** `accounts.google.com`: the sign-in flow, so signed out. */
  | 'sign-in-flow'
  /** Another Google host (a consent interstitial, `www.google.com`): no verdict. */
  | 'other-google'
  /** `gemini.google.com`, or any non-Google host (a fixture, a proxy): read the page. */
  | 'inspect-page';

/** Google's own hosts: `google.com` and its country domains, with any subdomain. */
const GOOGLE_HOST = /(^|\.)google\.(com|[a-z]{2,3})(\.[a-z]{2})?$/;

/**
 * Classify the frame's URL host.
 *
 * Only the sign-in flow on `accounts.google.com` decides the session from the
 * URL alone. Every other Google host is a detour (consent, a redirect) that
 * proves nothing, and the Gemini host, like a non-Google host serving the page
 * (a test fixture on 127.0.0.1, a local proxy), is decided by its content.
 */
export function classifyGeminiLoginHost(url: string): GeminiLoginHost {
  let host = '';
  try {
    host = new URL(url).hostname.toLowerCase();
  } catch {
    return 'inspect-page';
  }
  if (host === 'accounts.google.com') return 'sign-in-flow';
  if (host === 'gemini.google.com') return 'inspect-page';
  return GOOGLE_HOST.test(host) ? 'other-google' : 'inspect-page';
}

/**
 * Whether `url` is Google's cookie and data-use consent page
 * (`consent.google.com`, "Before you continue to Google"), the interstitial a
 * Google host redirects to until the visitor answers it.
 */
export function isGoogleConsentHost(url: string): boolean {
  try {
    return new URL(url).hostname.toLowerCase() === 'consent.google.com';
  } catch {
    return false;
  }
}

/**
 * In-page: classify the document as signed in, signed out, or neither.
 *
 * Self-contained, because Playwright serializes it into the page
 * (`frame.evaluate(classifyGeminiLoginPage)`); it must not reference anything
 * outside its own body.
 */
export function classifyGeminiLoginPage(): GeminiLoginPageState {
  const norm = (s: string | null | undefined): string => (s ?? '').replace(/\s+/g, ' ').trim();
  // Rendered elements only: a hidden template is not what the visitor sees.
  const rendered = (el: Element): boolean => el.getClientRects().length > 0;

  // --- Signed-out markers first.
  for (const el of Array.from(
    document.querySelectorAll('[data-testid="sign-in-button"], [data-test-id="sign-in-button"]'),
  )) {
    if (rendered(el)) return { state: 'signed-out', marker: 'sign-in-button' };
  }
  for (const anchor of Array.from(document.querySelectorAll('a[href]'))) {
    if (!rendered(anchor)) continue;
    const href = anchor.getAttribute('href') ?? '';
    // The sign-in entry points (`ServiceLogin`, the `/v3/signin/` and
    // `/signin/v2/` flows). The signed-in account control links to
    // `SignOutOptions`, which neither pattern matches.
    if (/ServiceLogin|\/v3\/signin\/|\/signin\/v2\//i.test(href)) {
      return { state: 'signed-out', marker: `link:${href.slice(0, 80)}` };
    }
  }
  for (const el of Array.from(document.querySelectorAll('a, button, [role="button"]'))) {
    if (!rendered(el)) continue;
    const label = (norm(el.getAttribute('aria-label')) || norm(el.textContent)).toLowerCase();
    if (label === 'sign in') return { state: 'signed-out', marker: 'sign-in-control' };
  }

  // --- The account control names the signed-in account.
  for (const el of Array.from(document.querySelectorAll('[aria-label]'))) {
    if (!rendered(el)) continue;
    const match = norm(el.getAttribute('aria-label')).match(/^Google Account:\s*(.+)$/i);
    if (match && match[1].trim()) return { state: 'signed-in', account: match[1].trim() };
  }
  return { state: 'indeterminate' };
}
