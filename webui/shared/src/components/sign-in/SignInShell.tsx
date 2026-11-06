/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `SignInShell`: the one View every sign-in page of the WebUI is drawn in
 * (`specs/WebUI-PRD.md`, WSIGN-AREQ2). The hub's password and passkey pages use
 * it, and the hosted platform's `LoginPage` can.
 *
 * It is a page of its own, with no navigation, page title or placeholder of the
 * page that was asked for (WSIGN-AREQ1, PLCS-AREQ1): only the look of the app.
 * The page background and a centred card on the app's surface tokens, at most
 * 24 rem wide with a 16 px gutter on a phone; the Agent Harbor mark and name
 * above the heading and one line of context; then the page's own content.
 */

import type { JSX } from 'solid-js';
import { Show } from 'solid-js';

import { AgentHarborMark } from './AgentHarborMark.js';

export interface SignInShellProps {
  /** The card's heading, "Sign in". */
  heading: string;
  /** One line under the heading: "to the Agent Harbor hub", or the hub's name. */
  context?: string;
  /** The form and its messages. */
  children: JSX.Element;
  /** Below the card's content, under a rule: the other sign-in method. */
  footer?: JSX.Element;
  testId?: string;
}

export function SignInShell(props: SignInShellProps): JSX.Element {
  return (
    <main
      class="flex min-h-screen w-full items-start justify-center bg-surface-page px-4 py-10 sm:items-center sm:py-16"
      data-testid={props.testId ?? 'sign-in-shell'}
    >
      <div class="w-full max-w-sm">
        <div class="mb-6 flex items-center justify-center gap-2.5">
          <AgentHarborMark class="h-9 w-9" />
          <span class="font-headline text-lg font-semibold tracking-tight text-text-heading">
            Agent Harbor
          </span>
        </div>
        <section
          // The light theme's card (#f3f3f3) sits on a white page, where the
          // default border (#e2e8f0) barely shows, so there the edge takes the
          // interactive border and a deeper shadow. The dark theme keeps the
          // dashboard panels' look.
          class="rounded-lg border border-bdr bg-surface-card p-6 shadow-sm sm:p-8 [:root.light_&]:border-bdr-interactive [:root.light_&]:shadow-md"
          aria-labelledby="sign-in-heading"
        >
          <h1 id="sign-in-heading" class="text-xl font-semibold text-text-heading">
            {props.heading}
          </h1>
          <Show when={props.context}>
            {context => <p class="mt-1 text-sm text-text-secondary">{context()}</p>}
          </Show>
          <div class="mt-6 flex flex-col gap-4">{props.children}</div>
          <Show when={props.footer}>
            <div class="mt-6 border-t border-bdr pt-4 text-center text-sm text-text-secondary">
              {props.footer}
            </div>
          </Show>
        </section>
      </div>
    </main>
  );
}
