/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The page for an address that names no WebUI page (`specs/WebUI-PRD.md`,
 * "Addresses that name no page").
 *
 * The server answers every path outside the API with the application's
 * `index.html`, so the router, not the server, is the first to know that a
 * path names no page. Without this catch-all route the router rendered
 * nothing, and a hub's WebUI opened at a guessed address (`/webui/`) was an
 * empty shell (agent-harbor#664). The page leads to the home page (`/`, the
 * new-conversation page, WHOME-AREQ1), to the dashboard (`/dashboard`) and to
 * sign-in: the hosted platform's login, or, on a single-user daemon or hub,
 * the password form, which is otherwise reached only by its address.
 */

import { Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { A } from '@solidjs/router';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { usePlatform } from '~/contexts/PlatformContext';

export default function PageNotFoundRoute() {
  const platform = usePlatform();
  // Which sign-in applies is known only once the server has reported its
  // capabilities; until then the defaults read as local mode, which would
  // send a hosted user to the password form.
  const signInPath = () => (platform.authRequired() ? '/auth/login' : '/auth/password');
  return (
    <>
      <Title>
        {format(
          t({
            comment: 'The browser tab title of the page-not-found page.',
          })`Page not found - Agent Harbor`,
        )}
      </Title>
      <main data-testid="page-not-found" class="mx-auto flex max-w-sm flex-col gap-4 p-6">
        <h1 class="text-xl font-semibold">{format(t`Page not found`)}</h1>
        <p class="text-sm">{format(t`This address names no Agent Harbor page.`)}</p>
        <ul class="flex flex-col gap-2 text-sm">
          <li>
            <A href="/" class="underline">
              {format(t`Open Agent Harbor`)}
            </A>
          </li>
          <li>
            <A href="/dashboard" class="underline">
              {format(t`Open the dashboard`)}
            </A>
          </li>
          <Show when={!platform.loading()}>
            <li>
              <A href={signInPath()} class="underline">
                {format(t`Sign in`)}
              </A>
            </li>
          </Show>
        </ul>
      </main>
    </>
  );
}
