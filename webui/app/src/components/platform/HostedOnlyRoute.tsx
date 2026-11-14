/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * HostedOnlyRoute Guard (Self-Hosted-Fleet M14)
 *
 * Some WebUI routes belong to the hosted Agent Harbor Platform only: the
 * operator's admin plane and the tenant portal's hosted pages. They call
 * endpoints an open-source server (the workstation daemon, an
 * `ah server start` hub) does not serve. In such a deployment the route renders
 * a page that says the area is not available in this edition, with a way back
 * — never the hosted page, which would fail on its first request.
 *
 * Unlike {@link PlatformOnly}, which gates one *feature* within a page on its
 * capability flag and offers an upgrade, this gates a whole *route tree* on the
 * deployment mode (`capabilities().mode === 'hosted'`).
 */

import { A } from '@solidjs/router';
import { Show, type JSX } from 'solid-js';

import { usePlatform } from '~/contexts/PlatformContext';

export interface HostedOnlyRouteProps {
  /** What the route is, in a few words ("The admin dashboard"). */
  areaLabel: string;
  children: JSX.Element;
}

/** The page an open-source deployment renders for a hosted-only route. */
export function HostedRouteUnavailable(props: { areaLabel: string }) {
  return (
    <div class="flex min-h-screen items-center justify-center bg-surface-page p-6">
      <section
        class="w-full max-w-md rounded-lg border border-bdr bg-surface-card p-6 text-center shadow-sm"
        data-testid="hosted-route-unavailable"
        role="alert"
      >
        <h1 class="text-xl font-semibold text-heading">Not available on this server</h1>
        <p class="mt-3 text-sm text-secondary">
          {props.areaLabel} is part of the hosted Agent Harbor Platform. This server runs the
          open-source edition, which does not include it.
        </p>
        <A
          class="mt-6 inline-flex items-center rounded-md bg-brand px-4 py-2 text-sm font-medium text-black hover:bg-brand-hover"
          href="/"
        >
          Back to Agent Harbor
        </A>
      </section>
    </div>
  );
}

export function HostedOnlyRoute(props: HostedOnlyRouteProps) {
  const platform = usePlatform();
  const isHosted = () => platform.capabilities().mode === 'hosted';
  return (
    <Show when={!(platform.loading?.() ?? false)} fallback={null}>
      <Show when={isHosted()} fallback={<HostedRouteUnavailable areaLabel={props.areaLabel} />}>
        {props.children}
      </Show>
    </Show>
  );
}
