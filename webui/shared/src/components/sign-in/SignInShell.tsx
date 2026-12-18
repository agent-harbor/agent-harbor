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
import { format, verbatim } from '../../l10n';
import { SESSION_CARD_SURFACE } from '../task-feed/session/SessionCardView.js';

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
            {format(verbatim('Agent Harbor'))}
          </span>
        </div>
        <section
          // The one card surface (the session cards'), its edge visible in
          // both themes, and in light a shadow: not the grey `--surface-card`
          // that read as an inverted layer on the white page. Its code and
          // device details are the inset sections in it.
          class={`rounded-lg border ${SESSION_CARD_SURFACE} p-6 shadow-sm sm:p-8 [:root.light_&]:shadow-md`}
          aria-labelledby="sign-in-heading"
        >
          <h1 id="sign-in-heading" class="text-xl font-semibold text-text-heading">
            {props.heading}
          </h1>
          <Show when={props.context}>
            {context => (
              <p class="mt-1 text-sm text-text-secondary" dir="auto">
                {context()}
              </p>
            )}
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
