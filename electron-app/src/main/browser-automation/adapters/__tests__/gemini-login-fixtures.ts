/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Gemini page fixtures for the login-check and backfill-outcome tests
 * (`specs/Encrypted-Chat-History-Database.md` §6.5).
 *
 * The markup follows the structure of the live gemini.google.com pages,
 * reduced to what the login check and the listing read: the One Google bar
 * (`header[role=banner]`, the account control linking to `SignOutOptions`
 * with its `Google Account: <name> (<email>)` label, or the "Sign in" link to
 * `accounts.google.com`), the Angular chat shell (`chat-app`, `bard-sidenav`,
 * the `div.ql-editor` composer) and the `WIZ_global_data` bootstrap object
 * whose `SNlM0e` XSRF token the listing RPC sends. Signed-out visitors get a
 * usable shell with an empty sidebar, which is why an empty listing proves
 * nothing. Identities and tokens are invented. The pages are served from the
 * real origins by request routing, so the host rules of `verifyLogin` run as
 * they do in production.
 */

import type { BrowserContext, Route } from 'playwright';
import { batchExecuteBody } from './chat-history-fixtures.js';

export const GEMINI_APP_URL = 'https://gemini.google.com/app';

/** The account label as the One Google bar renders it (name, line break, email). */
export const SIGNED_IN_ACCOUNT_LABEL =
  'Google Account: Alex Example  \n(alex.example@example.test)';
/** What `verifyLogin` reports for {@link SIGNED_IN_ACCOUNT_LABEL}. */
export const SIGNED_IN_USERNAME = 'Alex Example (alex.example@example.test)';

const TRANSPARENT_GIF = 'data:image/gif;base64,R0lGODlhAQABAAAAACw=';

const WIZ_BOOTSTRAP = `<script>window.WIZ_global_data = {"SNlM0e":"xsrf-fixture-token","cfb2h":"boq_assistant-bard-web-server_fixture","FdrFJe":"-1234567890"};</script>`;

/** The Gemini chat shell with an empty Recents sidebar, as both states render it. */
function chatShell(extra = ''): string {
  return `<chat-app id="app-root">
  <mat-sidenav-container class="mat-drawer-container">
    <bard-sidenav class="sidenav-with-history-container">
      <side-navigation-content>
        <a class="mat-mdc-list-item" href="/app" aria-label="New chat"><span>New chat</span></a>
        <div class="conversations-container"><span class="title">Recent</span></div>
      </side-navigation-content>
    </bard-sidenav>
    <main class="chat-container">
      ${extra}
      <rich-textarea><div class="ql-editor textarea" contenteditable="true" role="textbox" aria-label="Enter a prompt here"><p><br></p></div></rich-textarea>
    </main>
  </mat-sidenav-container>
</chat-app>`;
}

function page(header: string, body: string): string {
  return `<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Google Gemini</title>${WIZ_BOOTSTRAP}</head>
<body>
<div class="boqOnegoogleliteOgbOneGoogleBar">
  <header class="gb_O" role="banner">
    <div class="gb_Ld"><a class="gb_B" aria-label="Google apps" href="https://www.google.com/intl/en/about/products" role="button">apps</a></div>
    ${header}
  </header>
</div>
${body}
</body></html>`;
}

/** The account control of a signed-in One Google bar. */
const ACCOUNT_CONTROL = `<div class="gb_z gb_ed gb_Hf gb_0">
  <a class="gb_B gb_Za gb_0" aria-label="${SIGNED_IN_ACCOUNT_LABEL}" href="https://accounts.google.com/SignOutOptions?hl=en&amp;continue=https://gemini.google.com/app" role="button" tabindex="0"><img class="gb_P gbii" src="${TRANSPARENT_GIF}" alt="" aria-hidden="true" width="32" height="32"></a>
</div>`;

/** A signed-in Gemini page whose account has no conversations yet. */
export const SIGNED_IN_EMPTY_PAGE = page(ACCOUNT_CONTROL, chatShell());

/**
 * The signed-out Gemini landing: the bar's "Sign in" link starts the `v3`
 * sign-in flow, and the page invites the visitor to sign in to their Google
 * Account to keep chats. The invitation carries the words "Google Account" in
 * its label, which a check that only looks for "Google Account" (and only for
 * `ServiceLogin` links or a `<button>` reading "Sign in") takes for the
 * account control.
 */
export const SIGNED_OUT_LANDING_PAGE = page(
  `<div class="gb_Pe"><a class="gb_A gb_Ua gb_8d" aria-label="Sign in" href="https://accounts.google.com/v3/signin/identifier?continue=https%3A%2F%2Fgemini.google.com%2Fapp&amp;flowName=GlifWebSignIn&amp;ec=GAZAkgU" target="_top"><span class="gb_Gd">Sign in</span></a></div>`,
  chatShell(
    `<div class="signed-out-promo"><h2>Meet Gemini, your personal AI assistant</h2>
      <a class="promo-sign-in" aria-label="Sign in to your Google Account to save your chats" href="https://accounts.google.com/v3/signin/identifier?continue=https%3A%2F%2Fgemini.google.com%2Fapp&amp;flowName=GlifWebSignIn">Save your chats</a>
    </div>`,
  ),
);

/**
 * A Gemini page whose Google session is valid but whose Gemini session is
 * not (the copied cookies were rotated away): the bar still shows the account
 * control, and Gemini itself shows a "Sign in" button.
 */
export const STALE_SESSION_PAGE = page(
  ACCOUNT_CONTROL,
  chatShell(
    `<div class="sign-in-banner"><span>Sign in to continue</span><button class="mdc-button sign-in-button" type="button">Sign in</button></div>`,
  ),
);

/** Google's sign-in flow, where a signed-out Gemini visit can be redirected. */
export const ACCOUNTS_SIGN_IN_PAGE = `<!doctype html><html><head><title>Sign in - Google Accounts</title></head>
<body><form><h1>Sign in</h1><input type="email" aria-label="Email or phone"><button type="button">Next</button></form></body></html>`;

/** Google's cookie-consent interstitial, which says nothing about the session. */
export const CONSENT_PAGE = `<!doctype html><html><head><title>Before you continue to Google</title></head>
<body><h1>Before you continue to Google</h1><button type="button">Reject all</button><button type="button">Accept all</button></body></html>`;

/** How the fixture answers the `MaZiqc` listing RPC. */
export type ListingAnswer =
  /** A decoded payload with no rows: the account has no conversations. */
  | 'no-rows'
  /** HTTP 500: the request got no answer. */
  | 'http-error';

/**
 * Serve `pages` (by `host + pathname`) from their real origins in `context`,
 * answer the `batchexecute` listing RPC as `listing` says, and refuse every
 * other request, so nothing reaches the network.
 */
export async function serveGemini(
  context: BrowserContext,
  pages: Record<string, string>,
  listing: ListingAnswer = 'no-rows',
): Promise<void> {
  await context.route('**/*', async (route: Route) => {
    const url = new URL(route.request().url());
    if (url.host === 'gemini.google.com' && url.pathname.endsWith('/data/batchexecute')) {
      if (listing === 'http-error') {
        await route.fulfill({ status: 500, contentType: 'text/plain', body: 'error' });
        return;
      }
      const rpcIds = url.searchParams.get('rpcids') ?? '';
      await route.fulfill({
        status: 200,
        contentType: 'application/json; charset=utf-8',
        body: batchExecuteBody(rpcIds, rpcIds === 'MaZiqc' ? [null, null, []] : []),
      });
      return;
    }
    const body = pages[`${url.host}${url.pathname}`];
    if (body === undefined) {
      await route.abort();
      return;
    }
    await route.fulfill({ status: 200, contentType: 'text/html; charset=utf-8', body });
  });
}
