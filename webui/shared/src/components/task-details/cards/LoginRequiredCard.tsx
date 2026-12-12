/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * LoginRequiredCard — WebUI blocked-bucket "LOGIN REQUIRED" card for a durable
 * {@link LoginRequest} (Interactive-Login-Requests M3). The login analog of
 * {@link DomainApprovalCard} / {@link AgentQuestionCard}: it renders each
 * `pending` login request with the blocked (agent-stopped) amber treatment and
 * embeds the **live** login surface in the card body, rather than a static
 * `content_dir` iframe:
 *
 *   - `RemoteView`   → the request-scoped `/novnc/{request_id}/` iframe, reusing
 *                      {@link RemoteViewPanel} (the existing noVNC embed).
 *   - `LocalDesktop` → the top-level-window handoff affordance.
 *
 * The card shows the target provider, a short "sign in to `<provider>` to
 * continue" prompt, and a **Cancel** action that transitions the request to
 * `withdrawn` (tearing down the surface backend-side).
 *
 * On completion (`status === 'completed'`, after the automation-profile
 * re-verify succeeds — §Credential carry) the card renders an unmistakable
 * "✓ Signed in to `<provider>` — login complete" success state **in place** on
 * the very card the user drove, before it resolves and the modal advances. The
 * surface never simply collapses into a bare "no active remote-view session"
 * empty state (the 2026-07-15 regression). On carry failure the request stays
 * `pending` with the carry error surfaced inline and the surface kept.
 *
 * This View is a thin renderer over {@link LoginRequestVM}: it delegates every
 * decision to the VM and re-reads VM state after each mutation via a render tick
 * (the established WebUI VM-binding idiom).
 */

import { Present } from '../../common/Present';
import { For, Show, createSignal, type Accessor, type JSX } from 'solid-js';

import type { LoginRequest, RemoteViewStatusResponse } from '@agent-harbor/rest-client';

import { format, t } from '../../../l10n';
import {
  LoginRequestVM,
  isLocalDesktopSurface,
  loginSurfaceEmbedUrl,
} from '../../../viewmodel/login-request-vm.js';
import { RemoteViewPanel } from '../../remote-view/RemoteViewPanel.js';
import { cancelLabel } from './card-labels.js';

// =============================================================================
// View-layer presentation helpers (user-facing copy lives in the View)
// =============================================================================

/** The short sign-in prompt for a request (View-layer, i18n-translatable). */
export function loginPrompt(request: LoginRequest): string {
  const provider = request.provider;
  return format(
    t({
      comment: 'provider: the service to sign in to, e.g. GitHub',
    })`Sign in to ${provider} to continue.`,
  );
}

/** The explicit success confirmation shown in place on completion. */
export function loginSuccessMessage(request: LoginRequest): string {
  const provider = request.provider;
  return format(
    t({
      comment: 'provider: the service the person signed in to, e.g. GitHub',
    })`✓ Signed in to ${provider} — login complete`,
  );
}

// =============================================================================
// Props
// =============================================================================

export interface LoginRequiredCardProps {
  /** The view model driving the card(s). */
  vm: LoginRequestVM;
  /**
   * Optional callback fired after a request is cancelled (withdrawn), so the
   * host can refresh other surfaces. Receives the cancelled request id.
   */
  onCancelled?: (requestId: string) => void;
  /**
   * Optional callback fired when a completed request resolves (the user
   * acknowledges the ✓ success state), so the host can advance the modal to the
   * next input-required item.
   */
  onResolved?: (requestId: string) => void;
  /**
   * Optional reactive revision the card folds into its VM reads. The host hook
   * passes its poll-driven `requests` signal so that when the backend advances a
   * request (e.g. `pending → completed`), the card re-reads and renders the ✓
   * success state IN PLACE without a re-mount. Purely a re-render trigger; the
   * VM remains the source of truth.
   */
  revision?: Accessor<unknown>;
}

// =============================================================================
// Component
// =============================================================================

export function LoginRequiredCard(props: LoginRequiredCardProps): JSX.Element {
  // Render tick: bump after each VM mutation so the View re-reads VM getters.
  const [tick, setTick] = createSignal(0);
  const bump = (): void => {
    setTick(n => n + 1);
  };

  // A single reactive gate: any tick bump OR a host revision change re-reads the
  // VM. Reading both here (and in the per-item accessors below) keeps the card in
  // sync with poll-driven backend transitions AND its own mutations.
  const gate = (): void => {
    void tick();
    void props.revision?.();
  };

  const requests = (): LoginRequest[] => {
    gate();
    return props.vm.requests;
  };

  async function cancel(requestId: string): Promise<void> {
    await props.vm.cancel(requestId);
    bump();
    props.onCancelled?.(requestId);
  }

  function resolve(requestId: string): void {
    props.vm.dismiss(requestId);
    bump();
    props.onResolved?.(requestId);
  }

  return (
    <div data-testid="login-required-dialog">
      <Show
        when={requests().length > 0}
        fallback={
          <div class="text-muted py-2 text-xs" data-testid="login-required-empty">
            {format(t`No pending login requests.`)}
          </div>
        }
      >
        <For each={requests()}>
          {request => {
            const cancelling = (): boolean => {
              gate();
              return props.vm.isCancelling(request.id);
            };
            const completed = (): boolean => {
              gate();
              return props.vm.isCompleted(request.id);
            };
            const error = (): string | undefined => {
              gate();
              return props.vm.getError(request.id);
            };
            const canCancel = (): boolean => {
              gate();
              return props.vm.canCancel(request.id);
            };

            return (
              <div
                class="mb-3 rounded-lg border border-question-border bg-question-bg px-4 py-3"
                data-testid="login-required-item"
                data-request-id={request.id}
                data-status={request.status}
              >
                {/* Header — LOGIN REQUIRED, blocked amber treatment */}
                <div class="mb-2 flex items-center gap-2">
                  <span
                    class="h-2 w-2 flex-shrink-0 rounded-full bg-status-waiting"
                    classList={{ 'animate-pulse': !completed() }}
                    aria-hidden="true"
                  />
                  <span
                    class="text-xs font-bold tracking-wider text-question-fg uppercase"
                    data-testid="login-required-label"
                  >
                    {format(t`LOGIN REQUIRED`)}
                  </span>
                  <span
                    class="ms-1 rounded-full border border-bdr bg-surface-hover px-2 py-0.5 text-xs text-secondary"
                    data-testid="login-required-provider"
                  >
                    {request.provider}
                  </span>
                </div>

                {/* Completed → explicit ✓ success state IN PLACE (surface
                    replaced by the confirmation; never a bare empty state). */}
                <Show
                  when={completed()}
                  fallback={
                    <>
                      {/* Blocked banner — the agent is STOPPED, waiting on login */}
                      <div
                        class="mb-3 flex items-center gap-2 rounded-lg border border-status-waiting/30 bg-status-waiting/10 px-3 py-2"
                        data-testid="login-required-blocked-banner"
                      >
                        <span
                          class="h-2 w-2 animate-pulse rounded-full bg-status-waiting"
                          aria-hidden="true"
                        />
                        <span class="text-xs font-medium text-status-waiting-text">
                          {format(t`Agent has stopped and is waiting for you to sign in`)}
                        </span>
                      </div>

                      {/* Prompt */}
                      <p
                        class="mb-3 text-sm break-words whitespace-pre-wrap text-primary"
                        data-testid="login-required-prompt"
                      >
                        {loginPrompt(request)}
                      </p>

                      {/* Live surface embed */}
                      <div class="mb-3" data-testid="login-required-surface">
                        <Show
                          when={!isLocalDesktopSurface(request)}
                          fallback={<LocalDesktopHandoff request={request} />}
                        >
                          <div class="h-[480px]">
                            <RemoteViewPanel status={remoteViewStatusFor(request)} />
                          </div>
                        </Show>
                      </div>

                      {/* Inline carry / cancel error (kept Pending) */}
                      <Show when={error()}>
                        <p
                          class="mb-2 text-xs text-status-error"
                          data-testid="login-required-error"
                        >
                          {error()}
                        </p>
                      </Show>

                      {/* Cancel → withdraw */}
                      <div class="flex flex-wrap gap-2" data-testid="login-required-actions">
                        <button
                          type="button"
                          disabled={!canCancel()}
                          onClick={() => void cancel(request.id)}
                          class={`rounded-lg border px-3 py-1.5 text-sm font-medium transition-all duration-base focus-ring ${
                            canCancel()
                              ? 'cursor-pointer border-status-error/40 bg-status-error/20 text-status-error-text hover:bg-status-error/30'
                              : 'cursor-not-allowed border-bdr bg-surface-hover text-muted'
                          }`}
                          data-testid="login-required-cancel"
                        >
                          {cancelling() ? format(t`Cancelling…`) : cancelLabel()}
                        </button>
                      </div>
                    </>
                  }
                >
                  <div
                    class="rounded-lg border border-status-success/25 bg-status-success/5 px-4 py-4 text-center"
                    data-testid="login-required-success"
                  >
                    <p class="text-sm font-medium text-status-success">
                      {loginSuccessMessage(request)}
                    </p>
                    <button
                      type="button"
                      onClick={() => resolve(request.id)}
                      class="mt-3 cursor-pointer rounded-lg border border-status-success/40 bg-status-success/20 px-4 py-1.5 text-sm font-medium text-status-success-text transition-colors hover:bg-status-success/30"
                      data-testid="login-required-success-continue"
                    >
                      {format(t({ ctx: 'verb' })`Continue`)}
                    </button>
                  </div>
                </Show>
              </div>
            );
          }}
        </For>
      </Show>
    </div>
  );
}

// =============================================================================
// Sub-components / helpers
// =============================================================================

/**
 * Adapts a login request's RemoteView surface into the {@link RemoteViewPanel}
 * status shape, pointing the embedded noVNC iframe at the request-scoped
 * `/novnc/{request_id}/` proxy. `active` is true while the request is `pending`
 * (the surface is alive exactly then).
 */
function remoteViewStatusFor(request: LoginRequest): RemoteViewStatusResponse {
  const webClientUrl = loginSurfaceEmbedUrl(request);
  const active = request.status === 'pending' && !!webClientUrl;
  const status: RemoteViewStatusResponse = {
    active,
    viewerCount: 0,
    provider: request.provider,
  };
  if (webClientUrl) status.webClientUrl = webClientUrl;
  return status;
}

/** Top-level-window handoff affordance for a `LocalDesktop` login surface. */
function LocalDesktopHandoff(props: { request: LoginRequest }): JSX.Element {
  const href = (): string | undefined => loginSurfaceEmbedUrl(props.request);
  return (
    <div
      class="flex flex-col items-center justify-center gap-2 rounded-lg border border-bdr bg-surface-hover p-6 text-center"
      data-testid="login-required-local-desktop"
    >
      <span class="text-sm text-secondary">
        {format(t`A sign-in window has opened on this desktop.`)}
      </span>
      <Present when={href()}>
        {url => (
          <a
            href={url()}
            target="_blank"
            rel="noreferrer"
            class="text-xs text-brand hover:text-brand-hover"
            data-testid="login-required-local-desktop-link"
          >
            {format(t`Bring the login window to the front`)}{' '}
            <span class="inline-block rtl:-scale-x-100">→</span>
          </a>
        )}
      </Present>
    </div>
  );
}

export default LoginRequiredCard;
