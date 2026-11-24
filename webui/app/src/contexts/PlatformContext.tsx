/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Platform Context
 *
 * Provides platform capability information to the WebUI.
 * Fetches from /api/v1/platform/capabilities and exposes a usePlatform() hook.
 * In case of fetch error (e.g., endpoint doesn't exist in local mode),
 * defaults to all-false capabilities.
 */

import { createContext, createSignal, onMount, useContext, type JSX } from 'solid-js';
import { apiClient } from '~/lib/api';
import {
  PASSKEY_SIGN_IN_ROUTE,
  PASSWORD_SIGN_IN_ROUTE,
  checkWebSession,
  enableSingleUserLoginRedirect,
  setHostedLoginRedirectEnabled,
} from '~/lib/auth-redirect';
import { fetchSignInMethods } from '~/lib/passkey-sign-in';
import type { WebSession } from '~/lib/webui-session';

const ACTIVE_TEAM_STORAGE_KEY = 'ah.active-team';

/**
 * Platform capabilities as returned by the server.
 */
export interface PlatformCapabilities {
  mode: 'local' | 'self_hosted' | 'hosted';
  auth: boolean;
  billing: boolean;
  teams: boolean;
  managedExecutors: boolean;
  /** Whether operator-supplied executor enrollment and placement is available. */
  byoExecutors?: boolean;
  /**
   * Whether the commercial org/people/grants configuration editor is available
   * (Configuration-System-Reform CFG5). Gates the org-fragment editor
   * (`<PlatformOnly feature="orgAccess">`) that reads/writes the org/team `org`
   * configuration fragment through the platform REST endpoints. Depends on the
   * database configuration source + admin plane that exist only in a platform
   * deployment, so the flag is absent — defaulting to `false` — in open-source
   * builds, where the editor route shows the upgrade stub.
   *
   * Optional so open-source capability payloads (which omit it) type-check; a
   * missing flag is treated exactly like `false` by every consumer.
   */
  orgAccess?: boolean;
  pdfExport: boolean;
  /**
   * Whether the commercial (platform-only) analytics views are available
   * (Platform-Analytics PM2): per-user token totals, equivalent API-rate cost
   * per subscription, per-user activity breakdowns and average concurrent
   * sessions per user. These depend on authenticated platform identity and
   * billing data that exist only in the commercial SaaS deployment, so the flag
   * (and its data endpoint) are absent — defaulting to `false` — in open-source
   * deployments, which keeps the commercial Analytics sections gated out.
   *
   * Optional so open-source capability payloads (which omit it) type-check; a
   * missing flag is treated exactly like `false` by every consumer.
   */
  commercialAnalytics?: boolean;
  /**
   * Whether the commercial per-user prompt feed is available
   * (Platform-Analytics PM3): a single user's authored messages (task prompts,
   * follow-up instructions, feedback responses) across their sessions, shown for
   * human review of prompting quality with agent output as de-emphasized
   * context and no automated scoring. Like {@link commercialAnalytics} it
   * depends on authenticated platform identity that exists only in the
   * commercial SaaS deployment, so the flag (and its data endpoint) are absent —
   * defaulting to `false` — in open-source deployments, keeping the prompt feed
   * gated out. Access is further restricted per viewer to authorized roles / the
   * per-org review policy (see `prompt-feed-view-vm`).
   *
   * Optional so open-source capability payloads (which omit it) type-check; a
   * missing flag is treated exactly like `false` by every consumer.
   */
  promptFeed?: boolean;
  /**
   * Whether the commercial session-sharing chrome is available
   * (Session-Sharing M11 — Hosted-Platform Layer). This gates the platform-only
   * affordances that sit alongside the open-source Share control: the **viewer
   * metering readout** (concurrent external viewers/drivers billed per tier) and
   * the tenant **`share_policy` editor** (the per-tenant scope ceiling / enforced
   * "Anyone with the link" opt-in). The share mechanism itself — the Share
   * control, Manage panel, permalink/token minting, viewer/co-driving/moderated
   * runtimes — ships in the open-source app and does NOT depend on this flag; only
   * the metering/policy chrome does. It depends on the hosted metering + tenant
   * policy backend that exists only in the commercial deployment, so the flag is
   * absent — defaulting to `false` — in open-source builds, degrading that chrome
   * to an upgrade CTA while the working Share control renders unchanged.
   *
   * Optional so open-source capability payloads (which omit it) type-check; a
   * missing flag is treated exactly like `false` by every consumer.
   */
  sessionSharingPolicy?: boolean;
  /**
   * Whether the third-party (BYOS) grant-management surface is available
   * (Third-Party-Web-Integration M10, deliverable 1). Gates the account panel
   * that lists the sites allowed to run agents on this user's subscription —
   * showing the six things each grant binds — and revokes any of them
   * **independently of the site**.
   *
   * A third-party grant exists only where a hosted platform issued one: the
   * `grants` / `grant_epochs` relations, the consent ceremony and the relay are
   * all commercial-deployment machinery. So the flag is absent — defaulting to
   * `false` — in open-source builds, and the panel degrades to an upgrade CTA
   * rather than rendering an empty list, which a user would correctly read as
   * "no site has access to my account" and which would be a *false reassurance*
   * in any deployment that did have grants.
   *
   * Optional so open-source capability payloads (which omit it) type-check; a
   * missing flag is treated exactly like `false` by every consumer.
   */
  thirdPartyGrants?: boolean;
  /**
   * Whether the EXPERIMENTAL Plugin Framework is enabled (`experimental.plugins`).
   * Gates the mini-LiveView plugin panel container on the Analytics screen
   * (Plugin-Framework X7a). Off by default in every deployment — when absent or
   * `false` no plugin runtime is loaded, no panel is mounted, and no plugin
   * frame stream is opened, so the default Analytics product is byte-for-byte
   * unchanged. Sourced from the host's merged config, surfaced through the
   * capabilities endpoint the same way the other feature flags are.
   *
   * Optional so payloads that omit it type-check; a missing flag is `false`.
   */
  experimentalPlugins?: boolean;
  /**
   * The origin-relative (or absolute) URL the plugin panel runtime subscribes to
   * for its multiplexed `panel/web/frame` SSE stream. Defaults to the
   * `ah-rest-server` route `/api/v1/plugin/frames` (proxied to the access-point
   * daemon in production). Overridable so a deployment — or an e2e harness whose
   * plugin host runs out-of-process — can point the browser at wherever the host
   * serves frames. Only consulted when {@link experimentalPlugins} is on.
   */
  pluginFramesUrl?: string;
  /**
   * The URL the plugin panel runtime POSTs `contribution/event`s to (the
   * LiveView round-trip). Defaults to `/api/v1/plugin/events`. Overridable
   * alongside {@link pluginFramesUrl}; only consulted when the flag is on.
   */
  pluginEventsUrl?: string;
  /**
   * The SSE URL the dashboard inbox subscribes to for host-ordered plugin
   * `inbox-item` card snapshots (Plugin-Framework X7b). Defaults to the
   * `ah-rest-server` route `/api/v1/plugin/inbox`. Overridable so an e2e harness
   * whose plugin host runs out-of-process can point the browser at it. Only
   * consulted when {@link experimentalPlugins} is on.
   */
  pluginInboxUrl?: string;
  /**
   * The SSE URL the per-user activity feed subscribes to for host-ordered,
   * host-sanitized plugin `activity-feed` card snapshots (Plugin-Framework X7b,
   * COMMERCIAL-tier). Defaults to `/api/v1/plugin/activity`. Only consulted when
   * {@link experimentalPlugins} is on AND the deployment is commercial
   * ({@link commercialAnalytics}); on OSS the payload is never fetched.
   */
  pluginActivityUrl?: string;
  /**
   * Stripe publishable key for the hosted billing UI (M7). Surfaced by the
   * access point so the subscription page can initialise Stripe.js / Elements
   * for the add-payment-method flow. Absent when Stripe is not configured, in
   * which case the UI hides the in-app add-card button and uses the Customer
   * Portal instead. A publishable key is safe to expose to the browser.
   */
  stripePublishableKey?: string | null;
  /**
   * The server-driven session-sharing scope policy (Session-Sharing WS9),
   * mirroring the operator's `sharing.default-scope` / `sharing.max-scope`. The
   * Share control sources its scope pre-selection and ceiling from this so the
   * menu is driven by server config rather than an app-supplied default. Scope
   * values are the `ShareScope` strings (`org_members` / `signed_in` /
   * `anyone_with_link`).
   *
   * Optional so older/local capability payloads (which omit it) type-check; a
   * missing value falls back to the conservative `org_members` default in the
   * Share control.
   */
  sharing?: SharingCapabilities;
}

/**
 * The session-sharing scope policy surfaced by the capabilities endpoint
 * (Session-Sharing WS9). Mirrors the server `SharingCapabilities` shape.
 */
export interface SharingCapabilities {
  /** The scope pre-selected in the Share menu (`sharing.default-scope`). */
  defaultScope: string;
  /** The broadest scope the operator permits; menu options cap here
   * (`sharing.max-scope`). */
  maxScope: string;
}

/**
 * Current user payload returned by /api/v1/user/me in hosted platform modes.
 *
 * The endpoint shape is intentionally small here because the WebUI only needs
 * the server-authored identity and explicit platform-admin role signals for
 * route gating.
 */
export interface PlatformUser {
  id?: string;
  email?: string;
  name?: string;
  isPlatformAdmin?: boolean;
  platformRole?: string;
  role?: string;
  roles?: string[];
  /**
   * The authenticated session's tenant id, as emitted by `/api/v1/user/me`
   * (`tenantId`). This is exactly the identifier the server binds the request to
   * via its injected `TenantContext` (and, per the platform schema, the same
   * value as {@link orgId} — `org_members.org_id` references `tenants(id)`), so
   * it is the correct key for tenant-scoped stream authorization (e.g. the plugin
   * SSE routes). Absent for single-tenant / unauthenticated viewers.
   */
  tenantId?: string;
  /**
   * The user's primary active organization id, as resolved by the backend from
   * `org_members` (the M1 identity model — never a token claim). Used by the M5
   * Team Management route shell to scope its API calls; absent for users who do
   * not yet belong to an org. Equal to {@link tenantId} (an org IS a tenant).
   */
  orgId?: string;
  /** The user's role within {@link orgId} (e.g. `owner`/`admin`/`viewer`). */
  orgRole?: string;
  /**
   * The org's plan seat entitlement (`tenants.plan_seats_limit`), or null for an
   * unlimited plan. Drives the M5 Team page's seat-limit header + invite gating.
   */
  orgSeatLimit?: number | null;
  /** Live team memberships returned by the hosted current-user endpoint. */
  teams?: Array<{
    org_id: string;
    team_id: string;
    name?: string;
    label?: string;
    role?: string;
  }>;
}

export type PlatformAuthStatus = 'disabled' | 'loading' | 'authenticated' | 'unauthenticated';

/**
 * Default capabilities (local/OSS mode — all features disabled).
 */
const DEFAULT_CAPABILITIES: PlatformCapabilities = {
  mode: 'local',
  auth: false,
  billing: false,
  teams: false,
  managedExecutors: false,
  byoExecutors: false,
  pdfExport: false,
  commercialAnalytics: false,
  promptFeed: false,
  sessionSharingPolicy: false,
  thirdPartyGrants: false,
  experimentalPlugins: false,
};

interface PlatformContextValue {
  capabilities: () => PlatformCapabilities;
  loading: () => boolean;
  user: () => PlatformUser | null;
  authStatus: () => PlatformAuthStatus;
  sessionLoading: () => boolean;
  authRequired: () => boolean;
  authenticated: () => boolean;
  isPlatformAdmin: () => boolean;
  /** The live-membership-validated team selected by this browser tab. */
  activeTeam: () => string | undefined;
  /** Select one of the current user's live teams. Returns false for unknown ids. */
  selectTeam: (teamId: string) => boolean;
  /**
   * Whether this server requires a sign-in before any page: hosted auth, or a
   * single-user hub that reports `required` (WSIGN-AREQ1). The gate uses this
   * pair; {@link authRequired} stays hosted-only.
   */
  accessRequired: () => boolean;
  /** Whether the browser holds the sign-in {@link accessRequired} asks for. */
  accessGranted: () => boolean;
  /** The browser's live session on a single-user hub that requires sign-in. */
  webSession: () => WebSession | null;
}

const DEFAULT_CONTEXT_VALUE: PlatformContextValue = {
  capabilities: () => DEFAULT_CAPABILITIES,
  loading: () => false,
  user: () => null,
  authStatus: () => 'disabled',
  sessionLoading: () => false,
  authRequired: () => false,
  authenticated: () => true,
  isPlatformAdmin: () => false,
  activeTeam: () => undefined,
  selectTeam: () => false,
  accessRequired: () => false,
  accessGranted: () => true,
  webSession: () => null,
};

const PlatformContext = createContext<PlatformContextValue>(DEFAULT_CONTEXT_VALUE);

/**
 * Capabilities assumed when the capabilities endpoint itself demands
 * authentication.
 *
 * A deployment that answers `401`/`403` here IS an authenticating deployment —
 * it just will not describe itself to an anonymous caller. Falling back to
 * {@link DEFAULT_CAPABILITIES} in that case would say `auth: false`, which opens
 * the hosted auth gate and mounts the whole dashboard for a signed-out viewer;
 * every listing then rejects with 401. Fail closed instead: require auth, and
 * let the gate send the viewer to sign-in.
 */
const AUTH_REQUIRED_CAPABILITIES: PlatformCapabilities = {
  ...DEFAULT_CAPABILITIES,
  mode: 'hosted',
  auth: true,
};

async function fetchCapabilities(): Promise<PlatformCapabilities> {
  try {
    const response = await fetch('/api/v1/platform/capabilities');
    if (response.status === 401 || response.status === 403) {
      return AUTH_REQUIRED_CAPABILITIES;
    }
    if (!response.ok) {
      return DEFAULT_CAPABILITIES;
    }
    const payload: unknown = await response.json();
    if (!isObjectRecord(payload)) {
      // A non-object body (most often an SPA shell or proxy page served in place
      // of the API) describes nothing, so no capability can be claimed from it.
      return DEFAULT_CAPABILITIES;
    }
    return {
      ...DEFAULT_CAPABILITIES,
      ...(payload as Partial<PlatformCapabilities>),
    };
  } catch {
    // Endpoint may not exist in older/local deployments
    return DEFAULT_CAPABILITIES;
  }
}

function isObjectRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

async function fetchCurrentUser(): Promise<PlatformUser | null> {
  try {
    const response = await fetch('/api/v1/user/me', { credentials: 'same-origin' });
    if (!response.ok) {
      return null;
    }

    const payload: unknown = await response.json();
    if (!isObjectRecord(payload)) {
      return null;
    }

    return payload as PlatformUser;
  } catch {
    return null;
  }
}

export function isHostedAuthEnabled(capabilities: PlatformCapabilities): boolean {
  return capabilities.auth === true && capabilities.mode !== 'local';
}

export function isPlatformAdminUser(user: PlatformUser | null): boolean {
  if (!user) {
    return false;
  }

  if (user.isPlatformAdmin === true) {
    return true;
  }

  if (user.platformRole === 'admin' || user.role === 'admin') {
    return true;
  }

  return user.roles?.some(role => role === 'admin' || role === 'platform_admin') === true;
}

export function PlatformProvider(props: { children: JSX.Element }) {
  const [capabilities, setCapabilities] = createSignal<PlatformCapabilities>(DEFAULT_CAPABILITIES);
  const [loading, setLoading] = createSignal(true);
  const [user, setUser] = createSignal<PlatformUser | null>(null);
  const [authStatus, setAuthStatus] = createSignal<PlatformAuthStatus>('disabled');
  const [sessionLoading, setSessionLoading] = createSignal(false);
  const [activeTeam, setActiveTeam] = createSignal<string | undefined>();
  // A single-user hub that requires sign-in (WSIGN-AREQ1), and this browser's
  // session there; `null` while unknown or when the server requires none.
  const [singleUserRequired, setSingleUserRequired] = createSignal(false);
  const [webSession, setWebSession] = createSignal<WebSession | null>(null);

  const persistActiveTeam = (teamId: string | undefined) => {
    setActiveTeam(teamId);
    apiClient.setActiveTeam(teamId);
    try {
      if (teamId) {
        sessionStorage.setItem(ACTIVE_TEAM_STORAGE_KEY, teamId);
      } else {
        sessionStorage.removeItem(ACTIVE_TEAM_STORAGE_KEY);
      }
    } catch {
      // Storage can be unavailable in hardened/private browser contexts. The
      // in-memory selection still persists across client-side navigation.
    }
  };

  const selectTeam = (teamId: string): boolean => {
    const membership = user()?.teams?.find(team => team.team_id === teamId);
    if (!membership) return false;
    persistActiveTeam(membership.team_id);
    return true;
  };

  const initializeActiveTeam = (currentUser: PlatformUser | null) => {
    const teams = [...(currentUser?.teams ?? [])].sort((a, b) =>
      `${a.org_id}\u0000${a.team_id}`.localeCompare(`${b.org_id}\u0000${b.team_id}`),
    );
    let stored: string | null = null;
    try {
      stored = sessionStorage.getItem(ACTIVE_TEAM_STORAGE_KEY);
    } catch {
      // See persistActiveTeam: deterministic first-team selection remains.
    }
    const selected = teams.find(team => team.team_id === stored)?.team_id ?? teams[0]?.team_id;
    persistActiveTeam(selected);
  };

  onMount(async () => {
    setLoading(true);
    setSessionLoading(false);
    setUser(null);
    setAuthStatus('disabled');
    setActiveTeam(undefined);
    apiClient.setActiveTeam(undefined);

    try {
      const nextCapabilities = await fetchCapabilities();
      // Before publishing capabilities, so a gate reacting to them can already
      // navigate. Hosted auth has its sign-in page; a single-user hub has one
      // when it says it requires sign-in, and then this browser's session is
      // checked before any page renders and reads the API.
      if (isHostedAuthEnabled(nextCapabilities)) {
        setHostedLoginRedirectEnabled(true);
      } else {
        await resolveSingleUserSignIn();
      }
      setCapabilities(nextCapabilities);

      if (isHostedAuthEnabled(nextCapabilities)) {
        setSessionLoading(true);
        setAuthStatus('loading');

        const currentUser = await fetchCurrentUser();
        initializeActiveTeam(currentUser);
        setUser(currentUser);
        setAuthStatus(currentUser ? 'authenticated' : 'unauthenticated');
      }
    } finally {
      setSessionLoading(false);
      setLoading(false);
    }
  });

  /**
   * WSIGN-AREQ1: ask a local server whether it requires sign-in, and if so,
   * whether this browser is signed in. A server that cannot say (an older hub, a
   * workstation whose sign-in route answers 401, a network error) requires
   * none, as before. A hub that requires sign-in but cannot be asked about the
   * session fails closed: the viewer goes to its sign-in page, which says
   * whether the hub can be reached.
   */
  const resolveSingleUserSignIn = async () => {
    const methods = await fetchSignInMethods().catch(() => null);
    if (!methods?.required) {
      setHostedLoginRedirectEnabled(false);
      return;
    }
    enableSingleUserLoginRedirect(
      methods.mode === 'passkey' ? PASSKEY_SIGN_IN_ROUTE : PASSWORD_SIGN_IN_ROUTE,
    );
    setSingleUserRequired(true);
    // The same request a 401 replayed by enabling the redirect makes, not a
    // second one (`checkWebSession` shares it).
    const status = await checkWebSession();
    setWebSession(status.kind === 'signed-in' ? status.session : null);
  };

  const value: PlatformContextValue = {
    capabilities,
    loading,
    user,
    authStatus,
    sessionLoading,
    authRequired: () => isHostedAuthEnabled(capabilities()),
    authenticated: () => !isHostedAuthEnabled(capabilities()) || authStatus() === 'authenticated',
    isPlatformAdmin: () => isPlatformAdminUser(user()),
    activeTeam,
    selectTeam,
    accessRequired: () => isHostedAuthEnabled(capabilities()) || singleUserRequired(),
    accessGranted: () =>
      isHostedAuthEnabled(capabilities())
        ? authStatus() === 'authenticated'
        : !singleUserRequired() || webSession() !== null,
    webSession,
  };

  return <PlatformContext.Provider value={value}>{props.children}</PlatformContext.Provider>;
}

/**
 * A platform context with fixed capabilities and no session reads: what a
 * page story or a component test renders a capability-gated page under (a
 * hosted deployment's auth pages, say) without a server answering
 * `/api/v1/platform/capabilities`.
 */
export function FixedPlatformProvider(props: {
  capabilities: PlatformCapabilities;
  children: JSX.Element;
}) {
  const value: PlatformContextValue = {
    ...DEFAULT_CONTEXT_VALUE,
    capabilities: () => props.capabilities,
  };
  return <PlatformContext.Provider value={value}>{props.children}</PlatformContext.Provider>;
}

/**
 * Hook to access platform capabilities.
 */
export function usePlatform(): PlatformContextValue {
  return useContext(PlatformContext);
}
