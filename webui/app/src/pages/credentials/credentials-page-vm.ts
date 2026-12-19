/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Credentials & Sessions page's ViewModel (Credential-Automation M13;
 * WTA-AREQ4): it reaches the daemon only through its services
 * (`services.ts`).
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

import { createEffect, createResource, createSignal, onCleanup, onMount } from 'solid-js';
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
import { t, type Msg } from '@agent-harbor/webui-shared/l10n';

import {
  FALLBACK_PROVIDERS,
  pickerProviders,
  type PickerProvider,
} from '../../viewmodel/onboarding-vm';
import { isSignInRequiredError } from '../../lib/chat-history-access';
import {
  ENROLLMENT_POLL_INTERVAL_MS,
  shouldPollEnrollment,
  toEnrollmentRenderModel,
} from '@agent-harbor/webui-shared/viewmodel/enrollment-vm';
import type {
  CredentialFactorAutonomy,
  CredentialFactorKind,
  CredentialsApi,
  CredentialsPageServices,
} from './services';

export function createCredentialsPageVM(services: CredentialsPageServices) {
  const { api } = services;
  // Whether the daemon refused the list for want of a data credential (this
  // window has not signed in): the page then says how to sign in.
  const [signInRequired, setSignInRequired] = createSignal(false);
  const [credentials, { refetch }] = createResource<CredentialHealthView[]>(async () => {
    try {
      const list = await api.listCredentialHealth();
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
      setProviders(pickerProviders(await api.getLoginProviders()));
    } catch {
      setProviders(FALLBACK_PROVIDERS);
    }
  };

  // Messages, formatted by the View where they are shown.
  const METHOD_LABEL: Record<EnrollFactor, Msg> = {
    passkey: t`Register an Agent Harbor passkey`,
    totp: t`Save your authenticator (2FA) code`,
    email_channel: t`Receive sign-in links by email`,
  };
  const METHOD_HINT: Record<EnrollFactor, Msg> = {
    passkey: t`One approval now; unattended forever. Revoke by removing it from your account.`,
    totp: t`You'll scan a new code or paste your setup key during sign-in.`,
    email_channel: t`A private, revocable forwarding address — sign-in emails only.`,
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
        const c = await api.getLoginCapabilities(provider);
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
        const status = await api.getLoginEnrollment(requestId);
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
      await services.clipboard.writeText(command);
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
      const resp = await api.listLoginRequests('completed');
      const DAY_MS = 24 * 60 * 60 * 1000;
      const latest = [...(resp?.items ?? [])]
        .filter(r => r.createdAt && Date.now() - Date.parse(r.createdAt) < DAY_MS)
        .sort((a, b) => (a.createdAt || '').localeCompare(b.createdAt || ''))
        .at(-1);
      if (!latest) return;
      const status = await api.getLoginEnrollment(latest.id);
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
        const surface = await api.getLoginSurface(requestId, {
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
        const req = await api.getLoginRequest(requestId);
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
        const resp = await api.createLoginRequest({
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
          await api.transitionLoginRequest(active.id, { status: 'withdrawn' });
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
      const resp = await api.listLoginRequests('pending');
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
          await api.transitionLoginRequest(latest.id, { status: 'withdrawn' });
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
    const ping = () => void api.heartbeatLoginSurface(active.id).catch(() => {});
    ping();
    const timer = setInterval(ping, 10000);
    onCleanup(() => clearInterval(timer));
  });

  const loadFactors = async (id: string) => {
    try {
      const list = await api.listCredentialFactors(id);
      setFactors(prev => ({ ...prev, [id]: list }));
    } catch {
      /* metadata-only surface; ignore fetch errors */
    }
  };

  const loadSession = async (id: string) => {
    try {
      const session = await api.getCredentialBrowserSession(id);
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

  /** Run `call`, then re-read what it changed; a failure shows in the error banner. */
  const act = (call: () => Promise<unknown>, after: () => unknown) =>
    run(async () => {
      await call();
      await after();
    });
  const actions = {
    refresh: (c: CredentialHealthView, executor?: string) =>
      act(() => api.refreshCredential(c.id, executor), refetch),
    verify: (c: CredentialHealthView) => act(() => api.verifyCredential(c.id), refetch),
    rotate: (c: CredentialHealthView) => act(() => api.refreshCredential(c.id), refetch),
    remove: (c: CredentialHealthView) => act(() => api.deleteCredentialHealth(c.id), refetch),
    useReset: (c: CredentialHealthView) => act(() => api.resetCredential(c.id), refetch),
    enrollFactor: (
      c: CredentialHealthView,
      kind: CredentialFactorKind,
      autonomy: CredentialFactorAutonomy,
    ) =>
      act(
        () => api.addCredentialFactor(c.id, { kind, autonomy }),
        () => loadFactors(c.id),
      ),
    deleteFactor: (c: CredentialHealthView, factorId: string) =>
      act(
        () => api.deleteCredentialFactor(c.id, factorId),
        () => loadFactors(c.id),
      ),
    captureSession: (c: CredentialHealthView) =>
      act(
        () => api.setCredentialBrowserSession(c.id, {}),
        () => loadSession(c.id),
      ),
    migrateSession: (c: CredentialHealthView) =>
      act(
        () => api.setCredentialBrowserSession(c.id, {}),
        () => loadSession(c.id),
      ),
    reLoginSession: (c: CredentialHealthView) => act(() => api.refreshCredential(c.id), refetch),
  };

  return {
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
    createAccount: (request: Parameters<CredentialsApi['createAccount']>[0]) =>
      api.createAccount(request),
    credentials,
    dismissEnrollment,
    enrollment,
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
  };
}

export type CredentialsPageVM = ReturnType<typeof createCredentialsPageVM>;
