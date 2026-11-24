/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Portal Credentials & Sessions page (Credential-Automation M13).
 *
 * Mounts the CredentialsManager against the M12 local-credentials REST API:
 * per-executor health/urgency/expiry (never plaintext), Refresh-now / Verify /
 * Rotate / Share / Delete / Use-reset, 2FA factor enrollment, and browser
 * session capture/migrate/re-login.
 *
 * The read routes of `/api/v1/credentials` are SDS5 data endpoints of the
 * `account-limits` source (`specs/Sensitive-Data-Sources.md`), because they
 * serve the registry's account names, expiry and limit summaries
 * (Account-Limits-Dashboard AL7). A `401 data-auth-required` therefore shows
 * the sign-in notice naming `ah webui --open`, as the Account limits page
 * does, never an empty list that reads as "no accounts".
 */

import { Title } from '@solidjs/meta';
import {
  createEffect,
  createResource,
  createSignal,
  For,
  onCleanup,
  onMount,
  Show,
} from 'solid-js';
import type {
  CredentialHealthView,
  CredentialFactorView,
  CredentialBrowserSessionView,
  LoginCapabilitiesResponse,
  LoginEnrollmentStatusResponse,
  EnrollFactor,
  LoginAutonomy,
  LoginPurpose,
} from '@agent-harbor/rest-client';

import { CredentialsManager } from '~/components/portal';
import { ApiKeyOnboardingForm } from '~/components/portal/ApiKeyOnboardingForm';
import {
  FALLBACK_PROVIDERS,
  onboardingForm,
  pickerProviders,
  type PickerProvider,
} from '~/viewmodel/onboarding-vm';
import { apiClient } from '~/lib/api';
import { SIGN_IN_COMMAND, isSignInRequiredError } from '~/lib/chat-history-access';
import {
  ENROLLMENT_POLL_INTERVAL_MS,
  shouldPollEnrollment,
  toEnrollmentRenderModel,
} from '~/viewmodel/enrollment-vm';

export default function PortalCredentialsPage() {
  // Whether the daemon refused the list for want of a data credential (this
  // window has not signed in): the page then says how to sign in.
  const [signInRequired, setSignInRequired] = createSignal(false);
  const [credentials, { refetch }] = createResource<CredentialHealthView[]>(async () => {
    try {
      const list = await apiClient.listCredentialHealth();
      setSignInRequired(false);
      return list;
    } catch (caught) {
      setSignInRequired(isSignInRequiredError(caught));
      return [];
    }
  });

  const [factors, setFactors] = createSignal<Record<string, CredentialFactorView[]>>({});
  const [sessions, setSessions] = createSignal<Record<string, CredentialBrowserSessionView | null>>(
    {},
  );
  const [error, setError] = createSignal<string | undefined>(undefined);

  // ---- Add-account (new-login) flow -------------------------------------
  // The accounts area lets a viewer add a new agent account: pick a provider,
  // choose (benefit-led) whether Agent Harbor should set up hard credentials for
  // unattended re-auth, then sign in through a real system Chromium embedded as a
  // RemoteView (noVNC) <iframe>. The consent step is rendered from the per-provider
  // capability descriptor (GET /login-capabilities/{provider}) so copy + options
  // are data, not hardcoded. See specs/Hard-Credential-Enrollment-and-Transfer.md.
  // The picker is the server's provider listing (GET /login-capabilities,
  // specs/Account-Onboarding.md OB6), so Kimi, Z.ai and MiniMax appear without
  // a WebUI change; an older server without the listing gets the built-ins.
  const [providers, setProviders] = createSignal<PickerProvider[]>(FALLBACK_PROVIDERS);
  const loadProviders = async () => {
    try {
      setProviders(pickerProviders(await apiClient.getLoginProviders()));
    } catch {
      setProviders(FALLBACK_PROVIDERS);
    }
  };

  const METHOD_LABEL: Record<EnrollFactor, string> = {
    passkey: 'Register an Agent Harbor passkey',
    totp: 'Save your authenticator (2FA) code',
    email_channel: 'Receive sign-in links by email',
  };
  const METHOD_HINT: Record<EnrollFactor, string> = {
    passkey: 'One approval now; unattended forever. Revoke by removing it from your account.',
    totp: "You'll scan a new code or paste your setup key during sign-in.",
    email_channel: 'A private, revocable forwarding address — sign-in emails only.',
  };

  type ActiveLogin = {
    id: string;
    provider: string;
    status: string;
    handle?: string;
  };
  const [showPicker, setShowPicker] = createSignal(false);
  const [adding, setAdding] = createSignal(false);
  const [activeLogin, setActiveLogin] = createSignal<ActiveLogin | null>(null);

  // Element refs for the live surface (used for fullscreen + keyboard capture).
  let surfaceIframeRef: HTMLIFrameElement | undefined;

  // Consent step state (between provider pick and sign-in).
  const [caps, setCaps] = createSignal<LoginCapabilitiesResponse | null>(null);
  const [capsLoading, setCapsLoading] = createSignal(false);
  const [keepSignedIn, setKeepSignedIn] = createSignal(false);
  const [unattended, setUnattended] = createSignal(false);
  const [mintToken, setMintToken] = createSignal(false);
  const [method, setMethod] = createSignal<EnrollFactor | undefined>(undefined);
  const [showAdvanced, setShowAdvanced] = createSignal(false);
  const [showDetails, setShowDetails] = createSignal(false);

  const openConsent = (provider: string) =>
    run(async () => {
      setShowPicker(false);
      setCaps(null);
      setCapsLoading(true);
      try {
        const c = await apiClient.getLoginCapabilities(provider);
        setCaps(c);
        // Sensible defaults: recommend keeping signed in where possible; pick the
        // most-autonomous method; pre-check the token mint when it's recommended.
        setKeepSignedIn(c.keepSignedIn.available);
        setUnattended(c.keepSignedIn.available);
        setMintToken(c.issuedToken.available && !!c.issuedToken.recommended);
        setMethod(c.keepSignedIn.default ?? c.keepSignedIn.methods?.[0]);
        setShowAdvanced(false);
        setShowDetails(false);
      } finally {
        setCapsLoading(false);
      }
    });

  const confirmConsent = () => {
    const c = caps();
    if (!c) return;
    const keep = keepSignedIn() && c.keepSignedIn.available;
    const enroll: EnrollFactor[] = keep && method() ? [method() as EnrollFactor] : [];
    const purpose =
      mintToken() && c.issuedToken.available
        ? 'mint_issued_token'
        : keep
          ? 'persistent_account'
          : 'session_only';
    const autonomy = keep ? (unattended() ? c.defaultAutonomy : 'stored_factors') : 'human_always';
    void startAdd(c.provider, { purpose, autonomy, enroll });
  };

  const cancelConsent = () => {
    setCaps(null);
    setShowPicker(false);
  };

  // ---- Enrollment step (M13/M17) ------------------------------------------
  // The hard-credential ceremonies run on the host that holds the account's
  // browser profile and vault, in a window the developer watches, never inside
  // the server (which may be remote). The page therefore shows the exact command
  // and live-polls the enrollment status route. Metadata only; see
  // webui/shared/src/viewmodel/enrollment-vm.ts and
  // specs/Hard-Credential-Enrollment-and-Transfer.md section 1.5.2.
  const [enrollment, setEnrollment] = createSignal<LoginEnrollmentStatusResponse | undefined>(
    undefined,
  );
  const [commandCopied, setCommandCopied] = createSignal(false);
  const enrollmentModel = () => toEnrollmentRenderModel(enrollment());
  let enrollmentPollToken = 0;
  onCleanup(() => {
    enrollmentPollToken++;
  });

  const pollEnrollment = async (requestId: string) => {
    const token = ++enrollmentPollToken;
    for (let i = 0; i < 1800 && token === enrollmentPollToken; i++) {
      try {
        const status = await apiClient.getLoginEnrollment(requestId);
        if (token !== enrollmentPollToken) return;
        setEnrollment(status);
        if (!shouldPollEnrollment(status)) {
          // Established credentials change the account's factor list.
          if (status.state === 'complete') await refetch();
          return;
        }
      } catch {
        /* transient; keep polling */
      }
      await new Promise(r => setTimeout(r, ENROLLMENT_POLL_INTERVAL_MS));
    }
  };

  const dismissEnrollment = () => {
    enrollmentPollToken++;
    setEnrollment(undefined);
  };

  const copyEnrollmentCommand = async (command: string) => {
    try {
      await navigator.clipboard.writeText(command);
      setCommandCopied(true);
      setTimeout(() => setCommandCopied(false), 2000);
    } catch {
      /* clipboard unavailable: the command is selectable on the page */
    }
  };

  // Resume-on-refresh for the enrollment step too: the most recent completed
  // login of the last day whose enrollment is still pending is shown again.
  const resumePendingEnrollment = async () => {
    try {
      const resp = await apiClient.listLoginRequests('completed');
      const DAY_MS = 24 * 60 * 60 * 1000;
      const latest = [...(resp?.items ?? [])]
        .filter(r => r.createdAt && Date.now() - Date.parse(r.createdAt) < DAY_MS)
        .sort((a, b) => (a.createdAt || '').localeCompare(b.createdAt || ''))
        .at(-1);
      if (!latest) return;
      const status = await apiClient.getLoginEnrollment(latest.id);
      if (status.state === 'pending') {
        setEnrollment(status);
        void pollEnrollment(latest.id);
      }
    } catch {
      /* nothing to resume */
    }
  };
  let pollCancelled = false;

  const pollSurfaceAndStatus = async (requestId: string) => {
    pollCancelled = false;
    // Resolve the viewer-reachable surface (remote_view → /novnc/{id}/ handle).
    for (let i = 0; i < 40 && !pollCancelled; i++) {
      try {
        const surface = await apiClient.getLoginSurface(requestId, {
          onAhHost: false,
          hasLocalDisplay: false,
        });
        // Bind the handle first: narrowing `surface.handle` does not carry into
        // the updater closure, and `ActiveLogin.handle` cannot hold `undefined`.
        const handle = surface.handle;
        if (handle) {
          setActiveLogin(prev => (prev && prev.id === requestId ? { ...prev, handle } : prev));
          break;
        }
      } catch {
        /* surface not ready yet; keep polling */
      }
      await new Promise(r => setTimeout(r, 750));
    }
    // Watch the request advance to a terminal state, then refresh credentials.
    for (let i = 0; i < 600 && !pollCancelled; i++) {
      await new Promise(r => setTimeout(r, 1500));
      if (pollCancelled) break;
      try {
        const req = await apiClient.getLoginRequest(requestId);
        setActiveLogin(prev =>
          prev && prev.id === requestId ? { ...prev, status: req.status } : prev,
        );
        if (req.status === 'completed') {
          await refetch();
          void pollEnrollment(requestId);
          break;
        }
        if (req.status === 'expired' || req.status === 'withdrawn') {
          break;
        }
      } catch {
        /* transient; keep polling */
      }
    }
  };

  const startAdd = (
    provider: string,
    opts?: { purpose?: LoginPurpose; autonomy?: LoginAutonomy; enroll?: EnrollFactor[] },
  ) =>
    run(async () => {
      setAdding(true);
      try {
        // Omit unset options rather than sending explicit `undefined`s: the
        // request type's optional fields are absent-or-valued, and an absent
        // field is what selects the server-side default.
        const resp = await apiClient.createLoginRequest({
          provider,
          profilePath: `~/.local/share/agent-browser-profiles/${provider}`,
          ...(opts?.purpose !== undefined && { purpose: opts.purpose }),
          ...(opts?.autonomy !== undefined && { autonomy: opts.autonomy }),
          ...(opts?.enroll !== undefined && { enroll: opts.enroll }),
        });
        setActiveLogin({ id: resp.id, provider, status: resp.status });
        setCaps(null);
        setShowPicker(false);
        void pollSurfaceAndStatus(resp.id);
      } finally {
        setAdding(false);
      }
    });

  const closeLogin = () =>
    run(async () => {
      pollCancelled = true;
      const active = activeLogin();
      setActiveLogin(null);
      if (active && active.status === 'pending') {
        try {
          await apiClient.transitionLoginRequest(active.id, { status: 'withdrawn' });
        } catch {
          /* best-effort teardown */
        }
      }
      await refetch();
    });

  // Resume-on-refresh: a login request is a durable resource (no leaks), so a
  // page reload must re-attach to an in-flight sign-in rather than abandon it.
  // On mount, if a pending login request exists, re-open its surface panel and
  // resume polling. Picks the most recently created pending request.
  const resumePendingLogin = async () => {
    if (activeLogin()) return;
    try {
      const resp = await apiClient.listLoginRequests('pending');
      const items = resp?.items ?? [];
      const latest = [...items]
        .sort((a, b) => (a.createdAt || '').localeCompare(b.createdAt || ''))
        .at(-1);
      if (!latest) return;
      // Staleness guard (M24): never auto-resume an expired or long-abandoned
      // request. The backend expiry sweeper is authoritative; this just avoids
      // reviving a row it hasn't reaped yet (e.g. a day-old pending request).
      const STALE_MS = 30 * 60 * 1000; // 30 min
      const now = Date.now();
      const expired = latest.expiresAt && Date.parse(latest.expiresAt) <= now;
      const tooOld = latest.createdAt && now - Date.parse(latest.createdAt) > STALE_MS;
      if (expired || tooOld) {
        // Best-effort: withdraw the stale row so it leaves the pending list.
        try {
          await apiClient.transitionLoginRequest(latest.id, { status: 'withdrawn' });
        } catch {
          /* server-side expiry remains authoritative */
        }
        return;
      }
      setActiveLogin({ id: latest.id, provider: latest.provider, status: latest.status });
      void pollSurfaceAndStatus(latest.id);
    } catch {
      /* nothing to resume */
    }
  };
  onMount(() => {
    void resumePendingLogin();
    void resumePendingEnrollment();
    void loadProviders();
  });

  // Viewer-liveness heartbeat: while a login surface is active, ping the backend
  // every ~10s so the idle reaper keeps it alive; stop on close/unmount so an
  // abandoned surface is reaped after the grace window. See
  // specs/Login-Surface-Lifecycle.md.
  createEffect(() => {
    const active = activeLogin();
    if (!active) return;
    const ping = () => void apiClient.heartbeatLoginSurface(active.id).catch(() => {});
    ping();
    const timer = setInterval(ping, 10000);
    onCleanup(() => clearInterval(timer));
  });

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

  const loadFactors = async (id: string) => {
    try {
      const list = await apiClient.listCredentialFactors(id);
      setFactors(prev => ({ ...prev, [id]: list }));
    } catch {
      /* metadata-only surface; ignore fetch errors */
    }
  };

  const loadSession = async (id: string) => {
    try {
      const session = await apiClient.getCredentialBrowserSession(id);
      setSessions(prev => ({ ...prev, [id]: session }));
    } catch {
      /* ignore */
    }
  };

  // Hydrate factors + sessions whenever the credential list resolves.
  createEffect(() => {
    for (const c of credentials() ?? []) {
      void loadFactors(c.id);
      void loadSession(c.id);
    }
  });

  const run = async (fn: () => Promise<unknown>) => {
    setError(undefined);
    try {
      await fn();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <>
      <Title>Credentials - Agent Harbor Portal</Title>
      <div class="space-y-6">
        <div class="flex items-start justify-between gap-4">
          <div>
            <h1 class="text-xl font-semibold text-heading">Credentials &amp; Sessions</h1>
            <p class="mt-1 text-sm text-secondary">
              Manage agent authentication: per-executor health, 2FA factors, and browser sessions.
            </p>
          </div>
          <button
            type="button"
            class="shrink-0 rounded-lg bg-blue-600 px-4 py-2 text-sm font-semibold text-white hover:bg-blue-500 disabled:opacity-50"
            data-testid="add-account-button"
            disabled={adding() || activeLogin() !== null}
            onClick={() => setShowPicker(v => !v)}
          >
            + Add account
          </button>
        </div>

        <Show when={signInRequired()}>
          <div
            role="status"
            data-testid="credentials-sign-in-required"
            class="rounded-lg border border-bdr bg-surface-card px-4 py-3 text-sm text-secondary"
          >
            <p class="font-medium text-primary">Sign in to see your accounts</p>
            <p class="mt-1">
              This window is not signed in to the Agent Harbor daemon, so it cannot show your
              accounts. Run <code class="font-mono">{SIGN_IN_COMMAND}</code> in a terminal to open a
              signed-in window.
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
            class="rounded-lg border border-white/10 bg-white/5 p-4"
            data-testid="add-account-picker"
          >
            <p class="mb-3 text-sm font-medium text-heading">Choose a provider to sign into</p>
            <div class="flex flex-wrap gap-3">
              {providers().map(p => (
                <button
                  type="button"
                  class="rounded-lg border border-white/15 bg-white/5 px-4 py-3 text-left hover:border-blue-500/60 hover:bg-blue-500/10 disabled:opacity-50"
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
          <div class="rounded-lg border border-white/10 bg-white/5 p-4 text-sm text-secondary">
            Loading options…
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
                  onSubmit={request => apiClient.createAccount(request)}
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
                  {c().displayName} is added with “{form.label}”, which this version of the page
                  cannot do. Run <code>ah accounts add {c().provider}</code> on the device, or
                  update Agent Harbor.
                </div>
              );
            }
            return (
              <div
                class="space-y-4 rounded-lg border border-white/10 bg-white/5 p-4"
                data-testid="add-account-consent"
              >
                <div>
                  <p class="text-base font-semibold text-heading">
                    Connect your {c().displayName} account
                  </p>
                  <Show when={(c().benefits ?? []).length > 0}>
                    <p class="mt-1 text-sm text-secondary">
                      Your agents will be able to use {(c().benefits ?? []).join(', ')}.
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
                        Keep this account signed in automatically
                      </span>
                      <span class="ml-2 rounded bg-blue-500/20 px-1.5 py-0.5 text-[10px] font-semibold text-blue-300">
                        recommended
                      </span>
                      <span class="block text-xs text-secondary">
                        Agent Harbor renews access on its own when your session expires — your
                        agents won't stall waiting for you to log back in. You'll approve one quick
                        extra step during sign-in.
                      </span>
                    </span>
                  </label>

                  {/* Advanced: method picker */}
                  <Show when={keepSignedIn() && (c().keepSignedIn.methods ?? []).length > 1}>
                    <div class="ml-7">
                      <button
                        type="button"
                        class="text-xs text-blue-300 hover:underline"
                        data-testid="consent-advanced-toggle"
                        onClick={() => setShowAdvanced(v => !v)}
                      >
                        {showAdvanced() ? 'Hide method ▴' : 'Advanced: choose method ▾'}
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
                                    {METHOD_LABEL[m]}
                                  </span>
                                  <span class="block text-[11px] text-secondary">
                                    {METHOD_HINT[m]}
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
                        Allow unattended &amp; scheduled runs
                      </span>
                      <span class="block text-xs text-secondary">
                        Let agents use this account during overnight/scheduled runs when you're not
                        around to approve prompts.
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
                        Create a long-lived access token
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
                          <span class="ml-2 rounded bg-status-success/10 px-1.5 py-0.5 text-[10px] font-semibold text-primary">
                            recommended
                          </span>
                        </Show>
                      </span>
                      <span class="block text-xs text-secondary">
                        Mint a token so headless agents run without storing your login at all.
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
                    {showDetails() ? 'Hide details ▴' : "What's stored & how to revoke ▾"}
                  </button>
                  <Show when={showDetails()}>
                    <div class="mt-2 rounded-md border border-white/10 bg-black/20 p-3 text-xs text-secondary">
                      <p>
                        Agent Harbor stores only what the selected method needs (a passkey it
                        controls, your 2FA code generator, or a private forwarding address), sealed
                        in your vault. It will re-sign-in to {c().displayName} when needed and never
                        changes your account settings.
                      </p>
                      <p class="mt-2">
                        Revoke anytime by turning this off (which wipes the stored factor), or by
                        removing the Agent Harbor passkey / forwarding address from your account.
                      </p>
                    </div>
                  </Show>
                </div>

                <div class="flex items-center gap-3">
                  <button
                    type="button"
                    class="rounded-lg bg-blue-600 px-4 py-2 text-sm font-semibold text-white hover:bg-blue-500 disabled:opacity-50"
                    data-testid="consent-continue"
                    disabled={adding()}
                    onClick={confirmConsent}
                  >
                    Continue to sign in →
                  </button>
                  <button
                    type="button"
                    class="rounded-lg border border-white/15 px-3 py-2 text-xs font-medium text-secondary hover:bg-white/10"
                    data-testid="consent-cancel"
                    onClick={cancelConsent}
                  >
                    Cancel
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
              class="rounded-lg border border-blue-500/30 bg-blue-500/5 p-4"
              data-testid="login-surface-panel"
            >
              <div class="mb-3 flex items-center justify-between gap-4">
                <div>
                  <p class="text-sm font-semibold text-heading">Signing into {login().provider}</p>
                  <p class="text-xs text-secondary">
                    Request {login().id} — status:{' '}
                    <span data-testid="login-surface-status">{login().status}</span>
                  </p>
                </div>
                <div class="flex items-center gap-2">
                  <Show when={login().handle}>
                    <button
                      type="button"
                      class="rounded-lg border border-white/15 px-3 py-1.5 text-xs font-medium text-secondary hover:bg-white/10"
                      data-testid="login-surface-fullscreen"
                      title="Fullscreen the remote browser and capture keyboard shortcuts (Ctrl+W, Ctrl+T…) so they go to the remote session instead of this tab."
                      onClick={enterFullscreenCapture}
                    >
                      ⛶ Fullscreen &amp; capture keys
                    </button>
                  </Show>
                  <button
                    type="button"
                    class="rounded-lg border border-white/15 px-3 py-1.5 text-xs font-medium text-secondary hover:bg-white/10"
                    data-testid="login-surface-close"
                    onClick={closeLogin}
                  >
                    {login().status === 'completed' ? 'Done' : 'Cancel'}
                  </button>
                </div>
              </div>
              <Show
                when={login().handle}
                fallback={
                  <div
                    class="flex h-64 items-center justify-center rounded-md border border-white/10 bg-black/20 text-sm text-secondary"
                    data-testid="login-surface-loading"
                  >
                    Starting a secure browser session…
                  </div>
                }
              >
                <p class="mb-2 text-[11px] text-secondary">
                  Tip: click the remote view, then use{' '}
                  <strong>Fullscreen &amp; capture keys</strong> so shortcuts like Ctrl+W act inside
                  the remote browser — not on this tab.
                </p>
                <iframe
                  ref={surfaceIframeRef}
                  src={login().handle}
                  title={`Login surface for ${login().provider}`}
                  class="h-[70vh] w-full rounded-md border border-white/10 bg-black"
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
            class="space-y-3 rounded-lg border border-blue-500/30 bg-blue-500/5 p-4"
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
                    Run this on the computer that holds your Agent Harbor browser profile and vault,
                    with you at the screen. A browser window opens there so you can see and approve
                    each step.
                  </p>
                </Show>
              </div>
              <button
                type="button"
                class="shrink-0 rounded-lg border border-white/15 px-3 py-1.5 text-xs font-medium text-secondary hover:bg-white/10"
                data-testid="enrollment-dismiss"
                onClick={dismissEnrollment}
              >
                {enrollmentModel().state === 'complete' ? 'Done' : 'Hide'}
              </button>
            </div>
            <Show when={enrollmentModel().command}>
              {command => (
                <div class="flex items-center gap-2">
                  <code
                    class="flex-1 overflow-x-auto rounded-md border border-white/10 bg-black/30 px-3 py-2 font-mono text-xs text-primary"
                    data-testid="enrollment-command"
                  >
                    {command()}
                  </code>
                  <button
                    type="button"
                    class="shrink-0 rounded-lg border border-white/15 px-3 py-1.5 text-xs font-medium text-secondary hover:bg-white/10"
                    data-testid="enrollment-copy"
                    onClick={() => void copyEnrollmentCommand(command())}
                  >
                    {commandCopied() ? 'Copied' : 'Copy'}
                  </button>
                </div>
              )}
            </Show>
            <Show when={enrollmentModel().flagHints.length > 0}>
              <ul class="list-disc space-y-1 pl-5 text-[11px] text-secondary">
                <For each={enrollmentModel().flagHints}>{hint => <li>{hint}</li>}</For>
              </ul>
            </Show>
            <ul class="space-y-1" data-testid="enrollment-factors">
              <For each={enrollmentModel().rows}>
                {row => (
                  <li
                    class="flex items-center justify-between rounded-md border border-white/10 bg-black/20 px-3 py-2 text-xs"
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
            onRefresh={(c, executor) =>
              run(async () => {
                await apiClient.refreshCredential(c.id, executor);
                await refetch();
              })
            }
            onVerify={c =>
              run(async () => {
                await apiClient.verifyCredential(c.id);
                await refetch();
              })
            }
            onRotate={c =>
              run(async () => {
                await apiClient.refreshCredential(c.id);
                await refetch();
              })
            }
            onShare={() => {
              /* Sharing is a fleet-wide operation surfaced elsewhere (M8c). */
            }}
            onDelete={c =>
              run(async () => {
                await apiClient.deleteCredentialHealth(c.id);
                await refetch();
              })
            }
            onUseReset={c =>
              run(async () => {
                await apiClient.resetCredential(c.id);
                await refetch();
              })
            }
            onEnrollFactor={(c, kind, autonomy) =>
              run(async () => {
                await apiClient.addCredentialFactor(c.id, { kind, autonomy });
                await loadFactors(c.id);
              })
            }
            onDeleteFactor={(c, factorId) =>
              run(async () => {
                await apiClient.deleteCredentialFactor(c.id, factorId);
                await loadFactors(c.id);
              })
            }
            onCaptureSession={c =>
              run(async () => {
                await apiClient.setCredentialBrowserSession(c.id, {});
                await loadSession(c.id);
              })
            }
            onMigrateSession={c =>
              run(async () => {
                await apiClient.setCredentialBrowserSession(c.id, {});
                await loadSession(c.id);
              })
            }
            onReLoginSession={c =>
              run(async () => {
                await apiClient.refreshCredential(c.id);
                await refetch();
              })
            }
          />
        </Show>
      </div>
    </>
  );
}
