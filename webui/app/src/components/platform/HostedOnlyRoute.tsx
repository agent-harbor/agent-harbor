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

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { usePlatform } from '~/contexts/PlatformContext';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';

export interface HostedOnlyRouteProps {
  /** What the route is, in a few words ("The admin dashboard"). */
  areaLabel: string;
  children: JSX.Element;
}

/** The explanation that a hosted-only area is missing from this deployment. */
function hostedOnlyText(area: string): string {
  return format(
    t({
      comment: 'area is what the route is, such as The admin dashboard',
    })`${area} is part of the hosted Agent Harbor Platform. This server runs the open-source edition, which does not include it.`,
  );
}

/** The page an open-source deployment renders for a hosted-only route. */
export function HostedRouteUnavailable(props: { areaLabel: string }) {
  return (
    <div class="flex min-h-screen items-center justify-center bg-surface-page p-6">
      <section
        class={`w-full max-w-md rounded-lg border ${SESSION_CARD_SURFACE} p-6 text-center`}
        data-testid="hosted-route-unavailable"
        role="alert"
      >
        <h1 class="text-xl font-semibold text-heading">
          {format(t`Not available on this server`)}
        </h1>
        <p class="mt-3 text-sm text-secondary">{hostedOnlyText(props.areaLabel)}</p>
        <A class="btn btn-primary mt-6" href="/">
          {format(t`Back to Agent Harbor`)}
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
