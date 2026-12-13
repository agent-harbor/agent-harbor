/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The application's error boundary.
 *
 * Without one, anything that throws during render — including a rejected
 * `createAsync` read, which is how every dashboard listing loads — escapes to
 * SolidStart's own boundary, whose entire output is the sentence "Error |
 * Uncaught Client Exception". That is what a signed-out visitor to
 * `https://agent-harbor.com/` was shown: four unauthenticated listings rejected
 * with HTTP 401 and the page became a crash screen with no way forward.
 *
 * This boundary is the last line of defense, not the first. The transport
 * already redirects a 401 to the sign-in route (see `~/lib/auth-redirect`) and
 * the hosted auth gate already withholds the dashboard from an unauthenticated
 * viewer; this catches whatever still gets through — a 401 raised after the gate
 * opened (an expired session mid-visit), a surface that reads the API outside the
 * gate — and turns it into the correct interim state.
 *
 * Genuine failures are NOT swallowed: an unclassified error is logged to the
 * console exactly as before and its message is shown verbatim, with a retry that
 * re-renders the subtree.
 */

import { ErrorBoundary, Show, createSignal, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { classifyAppError, describeAppError } from '~/lib/app-error-kinds';
import { getLoginRedirectPolicy, getLoginRoute, handleUnauthorized } from '~/lib/auth-redirect';

const PANEL_CLASS =
  'w-full max-w-md rounded-lg border border-bdr bg-surface-card p-6 text-center shadow-sm';
const SCREEN_CLASS = 'flex min-h-screen items-center justify-center bg-surface-page p-6';
const ACTION_CLASS = 'btn btn-primary mt-6 h-9 px-4 text-sm';

/**
 * Shown while the browser is on its way to the sign-in page.
 *
 * The link is not decoration: `window.location.replace` is asynchronous, and if
 * navigation is blocked (an embedded webview, a stubbed location) this is the
 * viewer's way out.
 */
function UnauthenticatedState() {
  return (
    <div class={SCREEN_CLASS}>
      <section class={PANEL_CLASS} data-testid="app-error-unauthenticated" role="status">
        <h1 class="text-xl font-semibold text-heading">{format(t`Sign in required`)}</h1>
        <p class="mt-3 text-sm text-secondary">
          {format(t`Your session is not signed in. Taking you to the sign-in page...`)}
        </p>
        <a class={ACTION_CLASS} href={getLoginRoute()}>
          {format(t`Sign in`)}
        </a>
      </section>
    </div>
  );
}

/**
 * Shown for a 401 while the web session is live (a single-user hub confirmed
 * it): the hub refused this one request, so telling the operator to sign in
 * would be wrong, and signing in again would not help. On a hub reached over
 * plain HTTP that is a change the browser sent without its own origin
 * (specs/Self-Hosted-Fleet.md § 3.9, "Plain-HTTP fallback").
 */
function RefusedState(props: { reset: () => void }) {
  return (
    <div class={SCREEN_CLASS}>
      <section class={PANEL_CLASS} data-testid="app-error-refused" role="alert">
        <h1 class="text-xl font-semibold text-heading">
          {format(t`The hub refused this request`)}
        </h1>
        <p class="mt-3 text-sm text-secondary">
          {format(
            t`You are still signed in, but the hub did not accept this request from this page.`,
          )}
        </p>
        <button class={ACTION_CLASS} type="button" onClick={() => props.reset()}>
          {format(t`Try again`)}
        </button>
      </section>
    </div>
  );
}

/** Shown when the loaded HTML shell references assets a newer deployment replaced. */
function StaleAssetsState() {
  return (
    <div class={SCREEN_CLASS}>
      <section class={PANEL_CLASS} data-testid="app-error-stale-assets" role="alert">
        <h1 class="text-xl font-semibold text-heading">
          {format(t`A newer version is available`)}
        </h1>
        <p class="mt-3 text-sm text-secondary">
          {format(
            t`This page was loaded from an older release and part of the application could not be downloaded. Reload to pick up the current version.`,
          )}
        </p>
        <button
          class={ACTION_CLASS}
          type="button"
          onClick={() => {
            if (typeof window !== 'undefined') {
              window.location.reload();
            }
          }}
        >
          {format(t({ ctx: 'verb' })`Reload`)}
        </button>
      </section>
    </div>
  );
}

/** Shown for an error the application cannot classify; reports it verbatim. */
function UnknownErrorState(props: { error: unknown; reset: () => void }) {
  return (
    <div class={SCREEN_CLASS}>
      <section class={PANEL_CLASS} data-testid="app-error-unknown" role="alert">
        <h1 class="text-xl font-semibold text-heading">{format(t`Something went wrong`)}</h1>
        <p class="mt-3 text-sm text-secondary" data-testid="app-error-message">
          {describeAppError(props.error)}
        </p>
        <button class={ACTION_CLASS} type="button" onClick={() => props.reset()}>
          {format(t`Try again`)}
        </button>
      </section>
    </div>
  );
}

/** Renders the interim state for an escaped error instead of a crash page. */
function AppErrorFallback(props: { error: unknown; reset: () => void }) {
  // A 401 means "go and sign in" only where there is a sign-in page: hosted auth,
  // or a single-user hub that requires sign-in (WSIGN-AREQ1), which must never
  // show "Something went wrong" for it. Elsewhere (a workstation, Electron) it
  // is reported like any other failure.
  const kind = () => {
    const classified = classifyAppError(props.error);
    return classified === 'unauthenticated' && getLoginRedirectPolicy() === 'disabled'
      ? 'unknown'
      : classified;
  };

  // Every escaped error is logged, whatever its kind: the boundary changes what
  // the viewer sees, not what the developer can see.
  console.error('[AppErrorBoundary] unhandled application error:', props.error);

  // On a single-user hub a 401 can refuse one request while the session is
  // live; then this is not a sign-in state (see `RefusedState`).
  const [sessionLive, setSessionLive] = createSignal(false);
  if (kind() === 'unauthenticated') {
    // The transport normally starts this navigation. Repeat it here (the call is
    // idempotent) so a 401 raised outside the API client still lands on sign-in;
    // on a single-user hub only once the session check finds it signed out.
    void handleUnauthorized().then(setSessionLive);
  }

  return (
    <Show
      when={kind() !== 'unauthenticated'}
      fallback={
        <Show when={sessionLive()} fallback={<UnauthenticatedState />}>
          <RefusedState reset={props.reset} />
        </Show>
      }
    >
      <Show when={kind() !== 'stale-assets'} fallback={<StaleAssetsState />}>
        <UnknownErrorState error={props.error} reset={props.reset} />
      </Show>
    </Show>
  );
}

/** Wraps the application in {@link AppErrorFallback}. */
export function AppErrorBoundary(props: { children: JSX.Element }): JSX.Element {
  return (
    <ErrorBoundary fallback={(error, reset) => <AppErrorFallback error={error} reset={reset} />}>
      {props.children}
    </ErrorBoundary>
  );
}
