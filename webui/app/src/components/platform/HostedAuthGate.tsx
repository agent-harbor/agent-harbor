/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { A } from '@solidjs/router';
import { createEffect, Show, type JSX } from 'solid-js';

import { usePlatform } from '~/contexts/PlatformContext';
import { getLoginRoute, redirectToLogin } from '~/lib/auth-redirect';

interface HostedAuthGateProps {
  children: JSX.Element;
  requireAdmin?: boolean;
}

function AccessCheckLoading() {
  return (
    <div
      class="flex min-h-screen items-center justify-center bg-surface-page p-6"
      data-testid="hosted-auth-loading"
      role="status"
    >
      <div class="flex items-center text-sm text-secondary">
        <div class="mr-3 h-5 w-5 animate-spin rounded-full border-2 border-brand border-t-transparent" />
        Checking access...
      </div>
    </div>
  );
}

function HostedAuthDenied(props: { authenticated: boolean; requireAdmin: boolean }) {
  const title = () =>
    props.authenticated && props.requireAdmin
      ? 'Administrator access required'
      : 'Authentication required';
  const description = () =>
    props.authenticated && props.requireAdmin
      ? 'Your current account does not have permission to view the admin area.'
      : 'Sign in with an authorized account to continue.';
  const linkHref = () => (props.authenticated ? '/' : getLoginRoute());
  const linkText = () => (props.authenticated ? 'Back to Agent Harbor' : 'Sign in');

  return (
    <div class="flex min-h-screen items-center justify-center bg-surface-page p-6">
      <section
        class="w-full max-w-md rounded-lg border border-bdr bg-surface-card p-6 text-center shadow-sm"
        data-testid="hosted-auth-denied"
        role="alert"
      >
        <h1 class="text-xl font-semibold text-heading">{title()}</h1>
        <p class="mt-3 text-sm text-secondary">{description()}</p>
        <A
          class="mt-6 inline-flex items-center rounded-md bg-brand px-4 py-2 text-sm font-medium text-black hover:bg-brand-hover"
          href={linkHref()}
        >
          {linkText()}
        </A>
      </section>
    </div>
  );
}

export function HostedAuthGate(props: HostedAuthGateProps) {
  const platform = usePlatform();

  // `accessRequired` covers hosted auth and a single-user hub that requires
  // sign-in (WSIGN-AREQ1); the hub's session is resolved while `loading`, so no
  // page behind the gate is constructed before it is known.
  const checkingAccess = () =>
    platform.loading() || (platform.authRequired() && platform.sessionLoading());
  const hasAuthenticatedAccess = () => !platform.accessRequired() || platform.accessGranted();
  const hasRequiredRole = () =>
    !platform.authRequired() || !props.requireAdmin || platform.isPlatformAdmin();
  const canRender = () => hasAuthenticatedAccess() && hasRequiredRole();

  // A viewer who is not signed in belongs on the sign-in page, not on a panel
  // that merely links to it. This is the deterministic path: it fires from the
  // resolved session state, so it happens even when nothing has issued an API
  // request whose 401 the transport would have redirected on.
  //
  // Only the unauthenticated case navigates. A signed-in viewer who lacks the
  // admin role stays on the explanatory panel — sending them to sign in would be
  // a loop, since they already are.
  createEffect(() => {
    if (!checkingAccess() && !hasAuthenticatedAccess()) {
      redirectToLogin();
    }
  });

  return (
    <Show when={!checkingAccess()} fallback={<AccessCheckLoading />}>
      <Show
        when={canRender()}
        fallback={
          <HostedAuthDenied
            authenticated={platform.accessRequired() && platform.accessGranted()}
            requireAdmin={props.requireAdmin === true}
          />
        }
      >
        {props.children}
      </Show>
    </Show>
  );
}
