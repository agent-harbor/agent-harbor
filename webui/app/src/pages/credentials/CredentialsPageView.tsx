/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Credentials & Sessions page (Credential-Automation M13): the sign-in
 * notice when this window is not signed in to the daemon, the add-account
 * flow (provider picker, consent, the live login surface, the enrollment
 * step) and the CredentialsManager, rendered from its page ViewModel. The
 * live surface's fullscreen and keyboard capture are the browser's, here.
 */

import { For, Show, type JSX } from 'solid-js';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import { format, t, verbatim } from '@agent-harbor/webui-shared/l10n';

import { CredentialsManager } from '../../components/portal';
import { ApiKeyOnboardingForm } from '../../components/portal/ApiKeyOnboardingForm';
import { SIGN_IN_COMMAND } from '../../lib/chat-history-access';
import { onboardingForm } from '../../viewmodel/onboarding-vm';
import type { CredentialsPageVM } from './credentials-page-vm';

export function CredentialsPageView(props: { vm: CredentialsPageVM }): JSX.Element {
  const {
    METHOD_HINT,
    METHOD_LABEL,
    activeLogin,
    adding,
    cancelConsent,
    caps,
    capsLoading,
    closeLogin,
    commandCopied,
    confirmConsent,
    copyEnrollmentCommand,
    createAccount,
    credentials,
    dismissEnrollment,
    enrollmentModel,
    error,
    factors,
    keepSignedIn,
    method,
    mintToken,
    openConsent,
    providers,
    sessions,
    setKeepSignedIn,
    setMethod,
    setMintToken,
    setShowAdvanced,
    setShowDetails,
    setShowPicker,
    setUnattended,
    showAdvanced,
    showDetails,
    showPicker,
    signInRequired,
    unattended,
    actions,
  } = props.vm;

  // Element ref for the live surface (used for fullscreen + keyboard capture).
  let surfaceIframeRef: HTMLIFrameElement | undefined;

  // Fullscreen + keyboard capture for the live surface. Browser-reserved
  // shortcuts (Ctrl+W/T/N, Esc) are intercepted by the local browser unless the
  // page holds a keyboard lock, which the Keyboard Lock API grants only in
  // fullscreen. This routes those keys to the remote session instead of closing
  // the Agent Harbor tab. Chromium/Edge only; a no-op where unavailable.
  const enterFullscreenCapture = async () => {
    const el = surfaceIframeRef;
    if (!el) return;
    try {
      if (el.requestFullscreen) await el.requestFullscreen();
      const kb = (
        navigator as unknown as { keyboard?: { lock?: (keys?: string[]) => Promise<void> } }
      ).keyboard;
      if (kb?.lock) await kb.lock();
    } catch {
      /* fullscreen / keyboard-lock unavailable in this browser */
    }
  };

  return (
    <>
      <div class="space-y-6">
        <div class="flex items-start justify-between gap-4">
          <div>
            <h2 class="text-xl font-semibold text-heading">{format(t`Credentials & Sessions`)}</h2>
            <p class="mt-1 text-sm text-secondary">
              {format(
                t`Manage agent authentication: per-executor health, 2FA factors, and browser sessions.`,
              )}
            </p>
          </div>
          <button
            type="button"
            class="btn btn-primary shrink-0"
            data-testid="add-account-button"
            disabled={adding() || activeLogin() !== null}
            onClick={() => setShowPicker(v => !v)}
          >
            {format(t`+ Add account`)}
          </button>
        </div>

        <Show when={signInRequired()}>
          <div
            role="status"
            data-testid="credentials-sign-in-required"
            class={`rounded-lg border ${SESSION_CARD_SURFACE} px-4 py-3 text-sm text-secondary`}
          >
            <p class="font-medium text-primary">{format(t`Sign in to see your accounts`)}</p>
            <p class="mt-1">
              {format(
                t`This window is not signed in to the Agent Harbor daemon, so it cannot show your accounts.`,
              )}{' '}
              {format(t`To open a signed-in window, run this command in a terminal:`)}{' '}
              <code class="font-mono" dir="ltr">
                {SIGN_IN_COMMAND}
              </code>
            </p>
          </div>
        </Show>

        <Show when={error()}>
          <div
            class="rounded-lg border border-status-error/40 bg-status-error/10 px-4 py-2 text-xs text-primary"
            data-testid="credentials-error"
          >
            {error()}
          </div>
        </Show>

        {/* Provider picker: choose which agent account to add. */}
        <Show when={showPicker()}>
          <div
            class="rounded-lg border border-bdr bg-surface-elevated p-4"
            data-testid="add-account-picker"
          >
            <p class="mb-3 text-sm font-medium text-heading">
              {format(t`Choose a provider to sign into`)}
            </p>
            <div class="flex flex-wrap gap-3">
              {providers().map(p => (
                <button
                  type="button"
                  class="rounded-lg border border-bdr-interactive bg-surface-elevated px-4 py-3 text-start hover:border-brand-primary/60 hover:bg-brand-light disabled:opacity-50"
                  data-testid={`add-account-provider-${p.id}`}
                  disabled={adding()}
                  onClick={() => openConsent(p.id)}
                >
                  <div class="text-sm font-semibold text-heading">{p.label}</div>
                  <div class="text-xs text-secondary">{p.hint}</div>
                </button>
              ))}
            </div>
          </div>
        </Show>

        {/* Consent step: benefit headline + hard-credential grant checkboxes,
            rendered from the per-provider capability descriptor. */}
        <Show when={capsLoading()}>
          <div class="rounded-lg border border-bdr bg-surface-elevated p-4 text-sm text-secondary">
            {format(t`Loading options…`)}
          </div>
        </Show>
        <Show when={!activeLogin() && caps()}>
          {c => {
            // A key provider gets the key form; a method this version cannot
            // drive gets a pointer to the CLI; the rest keep the sign-in flow.
            const form = onboardingForm(c());
            if (form.kind === 'api_key') {
              return (
                <ApiKeyOnboardingForm
                  provider={c().provider}
                  displayName={c().displayName}
                  form={form}
                  onSubmit={request => createAccount(request)}
                  onCancel={cancelConsent}
                />
              );
            }
            if (form.kind === 'unsupported') {
              return (
                <div
                  class="rounded-lg border border-status-warning/40 bg-status-warning/10 p-4 text-sm text-primary"
                  data-testid="add-account-unsupported"
                >
                  {(() => {
                    const provider = c().displayName;
                    const method = form.label;
                    return format(
                      t({
                        comment:
                          'provider is a product name, method the name of its sign-in method; followed by a CLI command, shown as code',
                      })`${provider} is added with “${method}”, which this version of the page cannot do. Update Agent Harbor, or run this on the device:`,
                    );
                  })()}{' '}
                  <code dir="ltr">{format(verbatim(`ah accounts add ${c().provider}`))}</code>
                </div>
              );
            }
            return (
              <div
                class="space-y-4 rounded-lg border border-bdr bg-surface-elevated p-4"
                data-testid="add-account-consent"
              >
                <div>
                  <p class="text-base font-semibold text-heading">
                    {(() => {
                      const provider = c().displayName;
                      return format(
                        t({
                          comment: 'provider is a product name',
                        })`Connect your ${provider} account`,
                      );
                    })()}
                  </p>
                  <Show when={(c().benefits ?? []).length > 0}>
                    <p class="mt-1 text-sm text-secondary">
                      {(() => {
                        const benefits = (c().benefits ?? []).join(', ');
                        return format(
                          t({
                            comment: "benefits is the provider's comma-separated list of features",
                          })`Your agents will be able to use ${benefits}.`,
                        );
                      })()}
                    </p>
                  </Show>
                </div>

                {/* Keep signed in automatically */}
                <Show
                  when={c().keepSignedIn.available}
                  fallback={
                    <Show when={c().notice}>
                      <div
                        class="rounded-md border border-status-warning/40 bg-status-warning/10 px-3 py-2 text-xs text-primary"
                        data-testid="consent-notice"
                      >
                        {c().notice}
                      </div>
                    </Show>
                  }
                >
                  <label class="flex cursor-pointer items-start gap-3">
                    <input
                      type="checkbox"
                      class="mt-1"
                      data-testid="consent-keep-signed-in"
                      checked={keepSignedIn()}
                      onChange={e => setKeepSignedIn(e.currentTarget.checked)}
                    />
                    <span>
                      <span class="text-sm font-medium text-heading">
                        {format(t`Keep this account signed in automatically`)}
                      </span>
                      <span class="chip chip-brand ms-2">{format(t`recommended`)}</span>
                      <span class="block text-xs text-secondary">
                        {format(
                          t`Agent Harbor renews access on its own when your session expires — your agents won't stall waiting for you to log back in. You'll approve one quick extra step during sign-in.`,
                        )}
                      </span>
                    </span>
                  </label>

                  {/* Advanced: method picker */}
                  <Show when={keepSignedIn() && (c().keepSignedIn.methods ?? []).length > 1}>
                    <div class="ms-7">
                      <button
                        type="button"
                        class="text-xs text-brand hover:underline"
                        data-testid="consent-advanced-toggle"
                        onClick={() => setShowAdvanced(v => !v)}
                      >
                        {showAdvanced()
                          ? format(t`Hide method ▴`)
                          : format(t`Advanced: choose method ▾`)}
                      </button>
                      <Show when={showAdvanced()}>
                        <div class="mt-2 space-y-2">
                          <For each={c().keepSignedIn.methods ?? []}>
                            {m => (
                              <label class="flex cursor-pointer items-start gap-2">
                                <input
                                  type="radio"
                                  name="enroll-method"
                                  class="mt-1"
                                  data-testid={`consent-method-${m}`}
                                  checked={method() === m}
                                  onChange={() => setMethod(m)}
                                />
                                <span>
                                  <span class="text-xs font-medium text-heading">
                                    {format(METHOD_LABEL[m])}
                                  </span>
                                  <span class="block text-[11px] text-secondary">
                                    {format(METHOD_HINT[m])}
                                  </span>
                                </span>
                              </label>
                            )}
                          </For>
                        </div>
                      </Show>
                    </div>
                  </Show>

                  <label class="flex cursor-pointer items-start gap-3">
                    <input
                      type="checkbox"
                      class="mt-1"
                      data-testid="consent-unattended"
                      checked={unattended()}
                      disabled={!keepSignedIn()}
                      onChange={e => setUnattended(e.currentTarget.checked)}
                    />
                    <span>
                      <span class="text-sm font-medium text-heading">
                        {format(t`Allow unattended & scheduled runs`)}
                      </span>
                      <span class="block text-xs text-secondary">
                        {format(
                          t`Let agents use this account during overnight/scheduled runs when you're not around to approve prompts.`,
                        )}
                      </span>
                    </span>
                  </label>
                </Show>

                {/* Mint a long-lived token */}
                <Show when={c().issuedToken.available}>
                  <label class="flex cursor-pointer items-start gap-3">
                    <input
                      type="checkbox"
                      class="mt-1"
                      data-testid="consent-mint-token"
                      checked={mintToken()}
                      onChange={e => setMintToken(e.currentTarget.checked)}
                    />
                    <span>
                      <span class="text-sm font-medium text-heading">
                        {format(t`Create a long-lived access token`)}
                        <Show when={c().issuedToken.label}>
                          {' '}
                          <span class="text-xs font-normal text-secondary">
                            ({c().issuedToken.label}
                            <Show when={c().issuedToken.lifetime}>
                              , {c().issuedToken.lifetime}
                            </Show>
                            )
                          </span>
                        </Show>
                        <Show when={c().issuedToken.recommended}>
                          <span class="chip chip-success ms-2">{format(t`recommended`)}</span>
                        </Show>
                      </span>
                      <span class="block text-xs text-secondary">
                        {format(
                          t`Mint a token so headless agents run without storing your login at all.`,
                        )}
                      </span>
                    </span>
                  </label>
                </Show>

                {/* Transparency expander */}
                <div>
                  <button
                    type="button"
                    class="text-xs text-secondary hover:underline"
                    data-testid="consent-details-toggle"
                    onClick={() => setShowDetails(v => !v)}
                  >
                    {showDetails()
                      ? format(t`Hide details ▴`)
                      : format(t`What's stored & how to revoke ▾`)}
                  </button>
                  <Show when={showDetails()}>
                    <div class="mt-2 rounded-md border border-bdr bg-surface-inset p-3 text-xs text-secondary">
                      <p>
                        {(() => {
                          const provider = c().displayName;
                          return format(
                            t({
                              comment: 'provider is a product name',
                            })`Agent Harbor stores only what the selected method needs (a passkey it controls, your 2FA code generator, or a private forwarding address), sealed in your vault. It will re-sign-in to ${provider} when needed and never changes your account settings.`,
                          );
                        })()}
                      </p>
                      <p class="mt-2">
                        {format(
                          t`Revoke anytime by turning this off (which wipes the stored factor), or by removing the Agent Harbor passkey / forwarding address from your account.`,
                        )}
                      </p>
                    </div>
                  </Show>
                </div>

                <div class="flex items-center gap-3">
                  <button
                    type="button"
                    class="btn btn-primary"
                    data-testid="consent-continue"
                    disabled={adding()}
                    onClick={confirmConsent}
                  >
                    {format(t`Continue to sign in`)}{' '}
                    <span class="inline-block rtl:-scale-x-100" aria-hidden="true">
                      →
                    </span>
                  </button>
                  <button
                    type="button"
                    class="btn btn-secondary"
                    data-testid="consent-cancel"
                    onClick={cancelConsent}
                  >
                    {format(t`Cancel`)}
                  </button>
                </div>
              </div>
            );
          }}
        </Show>

        {/* Live login surface: the real browser the viewer signs into. */}
        <Show when={activeLogin()}>
          {login => (
            <div
              class="rounded-lg border border-brand-primary/30 bg-brand-primary/5 p-4"
              data-testid="login-surface-panel"
            >
              <div class="mb-3 flex items-center justify-between gap-4">
                <div>
                  <p class="text-sm font-semibold text-heading">
                    {(() => {
                      const provider = login().provider;
                      return format(
                        t({
                          comment: 'provider is a provider identifier',
                        })`Signing into ${provider}`,
                      );
                    })()}
                  </p>
                  <p class="text-xs text-secondary">
                    {(() => {
                      const id = login().id;
                      return format(
                        t({
                          comment: "id is the login request's identifier; followed by its status",
                        })`Request ${id} — status:`,
                      );
                    })()}{' '}
                    <span data-testid="login-surface-status" dir="ltr">
                      {login().status}
                    </span>
                  </p>
                </div>
                <div class="flex items-center gap-2">
                  <Show when={login().handle}>
                    <button
                      type="button"
                      class="btn btn-secondary btn-sm"
                      data-testid="login-surface-fullscreen"
                      title={format(
                        t`Fullscreen the remote browser and capture keyboard shortcuts (Ctrl+W, Ctrl+T…) so they go to the remote session instead of this tab.`,
                      )}
                      onClick={enterFullscreenCapture}
                    >
                      ⛶ {format(t`Fullscreen & capture keys`)}
                    </button>
                  </Show>
                  <button
                    type="button"
                    class="btn btn-secondary btn-sm"
                    data-testid="login-surface-close"
                    onClick={closeLogin}
                  >
                    {login().status === 'completed' ? format(t`Done`) : format(t`Cancel`)}
                  </button>
                </div>
              </div>
              <Show
                when={login().handle}
                fallback={
                  <div
                    class="flex h-64 items-center justify-center rounded-md border border-bdr bg-surface-inset text-sm text-secondary"
                    data-testid="login-surface-loading"
                  >
                    {format(t`Starting a secure browser session…`)}
                  </div>
                }
              >
                <p class="mb-2 text-[11px] text-secondary">
                  {(() => {
                    const button = format(t`Fullscreen & capture keys`);
                    return format(
                      t({
                        comment: 'button is the name of the Fullscreen & capture keys button',
                      })`Tip: click the remote view, then use “${button}” so shortcuts like Ctrl+W act inside the remote browser — not on this tab.`,
                    );
                  })()}
                </p>
                <iframe
                  ref={surfaceIframeRef}
                  src={login().handle}
                  title={(() => {
                    const provider = login().provider;
                    return format(
                      t({
                        comment: 'provider is a provider identifier',
                      })`Login surface for ${provider}`,
                    );
                  })()}
                  class="h-[70vh] w-full rounded-md border border-bdr bg-surface-inset"
                  data-testid="login-surface-iframe"
                  allow="clipboard-read; clipboard-write; fullscreen"
                />
              </Show>
            </div>
          )}
        </Show>

        {/* Enrollment step: after a sign-in completes with a pending hard-credential
            enrollment, show the exact command that sets the credentials up (it runs
            on the computer that holds the browser profile and vault, in a window you
            watch, never inside the server) and each credential's state, polled from
            GET /login-requests/{id}/enrollment. Metadata only. */}
        <Show when={enrollmentModel().state !== 'none'}>
          <div
            class="space-y-3 rounded-lg border border-brand-primary/30 bg-brand-primary/5 p-4"
            data-testid="enrollment-step"
            data-state={enrollmentModel().state}
          >
            <div class="flex items-start justify-between gap-4">
              <div>
                <p class="text-sm font-semibold text-heading" data-testid="enrollment-headline">
                  {enrollmentModel().headline}
                </p>
                <Show when={enrollmentModel().state === 'pending'}>
                  <p class="mt-1 text-xs text-secondary">
                    {format(
                      t`Run this on the computer that holds your Agent Harbor browser profile and vault, with you at the screen. A browser window opens there so you can see and approve each step.`,
                    )}
                  </p>
                </Show>
              </div>
              <button
                type="button"
                class="btn btn-secondary btn-sm shrink-0"
                data-testid="enrollment-dismiss"
                onClick={dismissEnrollment}
              >
                {enrollmentModel().state === 'complete' ? format(t`Done`) : format(t`Hide`)}
              </button>
            </div>
            <Show when={enrollmentModel().command}>
              {command => (
                <div class="flex items-center gap-2">
                  <code
                    class="flex-1 overflow-x-auto rounded-md border border-bdr bg-surface-inset px-3 py-2 font-mono text-xs text-primary"
                    data-testid="enrollment-command"
                    dir="ltr"
                  >
                    {command()}
                  </code>
                  <button
                    type="button"
                    class="btn btn-secondary btn-sm shrink-0"
                    data-testid="enrollment-copy"
                    onClick={() => void copyEnrollmentCommand(command())}
                  >
                    {commandCopied() ? format(t`Copied`) : format(t({ ctx: 'verb' })`Copy`)}
                  </button>
                </div>
              )}
            </Show>
            <Show when={enrollmentModel().flagHints.length > 0}>
              <ul class="list-disc space-y-1 ps-5 text-[11px] text-secondary">
                <For each={enrollmentModel().flagHints}>{hint => <li>{hint}</li>}</For>
              </ul>
            </Show>
            <ul class="space-y-1" data-testid="enrollment-factors">
              <For each={enrollmentModel().rows}>
                {row => (
                  <li
                    class="flex items-center justify-between rounded-md border border-bdr bg-surface-inset px-3 py-2 text-xs"
                    data-testid={`enrollment-factor-${row.factor}`}
                    data-status={row.status}
                  >
                    <span class="font-medium text-heading">{row.label}</span>
                    <span
                      class={
                        row.status === 'established'
                          ? 'text-status-success-text'
                          : row.status === 'failed'
                            ? 'text-status-error-text'
                            : 'text-secondary'
                      }
                    >
                      {row.statusLabel}
                    </span>
                  </li>
                )}
              </For>
            </ul>
          </div>
        </Show>
        <Show
          when={
            !signInRequired() &&
            (credentials.state === 'ready' || credentials.state === 'refreshing')
          }
        >
          <CredentialsManager
            credentials={credentials() ?? []}
            factorsByCredential={factors()}
            browserSessionsByCredential={sessions()}
            onRefresh={(c, executor) => actions.refresh(c, executor)}
            onVerify={c => actions.verify(c)}
            onRotate={c => actions.rotate(c)}
            onShare={() => {
              /* Sharing is a fleet-wide operation surfaced elsewhere (M8c). */
            }}
            onDelete={c => actions.remove(c)}
            onUseReset={c => actions.useReset(c)}
            onEnrollFactor={(c, kind, autonomy) => actions.enrollFactor(c, kind, autonomy)}
            onDeleteFactor={(c, factorId) => actions.deleteFactor(c, factorId)}
            onCaptureSession={c => actions.captureSession(c)}
            onMigrateSession={c => actions.migrateSession(c)}
            onReLoginSession={c => actions.reLoginSession(c)}
          />
        </Show>
      </div>
    </>
  );
}
