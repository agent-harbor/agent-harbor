/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The global Analytics page's ViewModel (Session-Analytics M5): the
 * installation-wide rollup, and, behind their platform capabilities, the
 * commercial sections, the per-user prompt feed (for an authorized reviewer
 * only) and the experimental plugin activity and panels.
 */

import { createMemo, createResource, type Accessor } from 'solid-js';
import type { OrgRole } from '@agent-harbor/rest-client';

import type { PluginPanelTransport } from '../../components/plugins/LivePluginPanels';
import {
  buildAnalyticsView,
  type AnalyticsView,
} from '@agent-harbor/webui-shared/viewmodel/analytics-view-vm';
import {
  buildCommercialAnalyticsView,
  type CommercialAnalyticsView,
} from '@agent-harbor/webui-shared/viewmodel/commercial-analytics-view-vm';
import {
  buildPromptFeedView,
  canReviewPromptFeed,
  type PromptFeedView,
} from '@agent-harbor/webui-shared/viewmodel/prompt-feed-view-vm';
import type { AnalyticsServices } from './services';

export interface AnalyticsPageVM {
  view: Accessor<AnalyticsView | undefined>;
  commercialEnabled: () => boolean;
  commercialView: Accessor<CommercialAnalyticsView | undefined>;
  promptFeedEnabled: () => boolean;
  promptFeedView: Accessor<PromptFeedView | undefined>;
  pluginsEnabled: () => boolean;
  pluginActivityEnabled: () => boolean;
  pluginFramesUrl: () => string;
  pluginEventsUrl: () => string;
  pluginActivityUrl: () => string;
  pluginTenant: () => string | undefined;
  pluginPanels: PluginPanelTransport | undefined;
}

/** Read the viewing user's org roles from the platform user payload, tolerating
 * the several shapes the identity endpoint may use (`orgRole`/`role`/`roles`). */
function viewerRoles(user: { orgRole?: string; role?: string; roles?: string[] }): OrgRole[] {
  const raw = [user.orgRole, user.role, ...(user.roles ?? [])].filter(
    (r): r is string => typeof r === 'string' && r.length > 0,
  );
  return raw as OrgRole[];
}

export function createAnalyticsPageVM(services: AnalyticsServices): AnalyticsPageVM {
  const { capabilities, user } = services;
  // Gate the commercial analytics on the `commercialAnalytics` platform
  // capability. In open-source deployments the flag defaults to false, so the
  // commercial payload is never fetched and its sections are never rendered.
  const commercialEnabled = () => capabilities().commercialAnalytics === true;

  // Gate the per-user prompt feed on the `promptFeed` platform capability. In
  // open-source deployments the flag defaults to false, so the feed payload is
  // never fetched and the section is never rendered.
  const promptFeedEnabled = () => capabilities().promptFeed === true;

  // Gate the EXPERIMENTAL plugin panel container on `experimental.plugins`. Off
  // by default in every deployment: when the flag is off no plugin runtime is
  // loaded, no `panel/web/frame` stream is opened, and no panel is mounted, so
  // the default Analytics screen is byte-for-byte unchanged.
  const pluginsEnabled = () => capabilities().experimentalPlugins === true;
  const pluginFramesUrl = () => capabilities().pluginFramesUrl ?? '/api/v1/plugin/frames';
  const pluginEventsUrl = () => capabilities().pluginEventsUrl ?? '/api/v1/plugin/events';
  // The plugin `activity-feed` is COMMERCIAL-tier: mounted only when the plugin
  // flag is on AND the deployment is commercial. On OSS the activity payload is
  // never fetched (mirrors the `promptFeed`/`commercialAnalytics` gate).
  const pluginActivityEnabled = () => pluginsEnabled() && commercialEnabled();
  const pluginActivityUrl = () => capabilities().pluginActivityUrl ?? '/api/v1/plugin/activity';
  // The authenticated viewer's tenant, resolved by `/api/v1/user/me` — the exact
  // key the server authorizes the plugin streams against (its injected
  // `TenantContext`). Emitted as `tenantId`; `orgId` is the same identity
  // (`org_members.org_id` references `tenants(id)`) and kept as a fallback. Sent
  // so the server binds these streams to the viewer's tenant; absent
  // (single-tenant / unauthenticated) ⇒ default path unchanged.
  const pluginTenant = () => user()?.tenantId ?? user()?.orgId;

  const [rollup] = createResource(() => services.api.getAnalytics({ scope: 'global' }));

  // Only fetch the commercial payload when the capability is enabled; the source
  // signal is `false` in OSS mode, so `createResource` never runs the fetcher.
  const [platform] = createResource(commercialEnabled, enabled =>
    enabled ? services.api.getPlatformAnalytics() : Promise.resolve(undefined),
  );

  // The prevented-halt leaf names the halts tile labels its rows with; while
  // they are not in, or when they cannot be read, the rows show leaf keys.
  const [leafTable] = createResource(() =>
    services.api.getPreventedHaltLeaves().catch(() => undefined),
  );

  const view = createMemo<AnalyticsView | undefined>(() => {
    const r = rollup();
    return r ? buildAnalyticsView(r, undefined, leafTable.latest) : undefined;
  });

  const commercialView = createMemo<CommercialAnalyticsView | undefined>(() => {
    if (!commercialEnabled()) return undefined;
    const p = platform();
    return p ? buildCommercialAnalyticsView(p) : undefined;
  });

  // The prompt feed is reached by scoping the Analytics screen to a selected
  // user (the same user-scoping PM2 introduced): default to the top per-user
  // token user surfaced by the commercial view.
  const reviewedUserId = createMemo(() => commercialView()?.perUserTokens[0]?.userId);

  // Fetch the feed only when the capability is enabled AND a user is in scope;
  // the source signal is undefined otherwise, so `createResource` never runs the
  // fetcher (so the payload is never fetched in OSS mode).
  const [feed] = createResource(
    () => (promptFeedEnabled() ? reviewedUserId() : undefined),
    userId => services.api.getPromptFeed(userId),
  );

  const promptFeedView = createMemo<PromptFeedView | undefined>(() => {
    if (!promptFeedEnabled()) return undefined;
    const payload = feed();
    if (!payload) return undefined;
    // Per-viewer access control: the feed renders only for an authorized
    // reviewer (an org/team admin by role, or the reviewed user's manager by the
    // per-org review policy). Unauthorized viewers see nothing.
    const viewer = user();
    if (!viewer?.id) return undefined;
    if (
      !canReviewPromptFeed({ userId: viewer.id, roles: viewerRoles(viewer) }, payload.reviewPolicy)
    )
      return undefined;
    return buildPromptFeedView(payload);
  });

  return {
    view,
    commercialEnabled,
    commercialView,
    promptFeedEnabled,
    promptFeedView,
    pluginsEnabled,
    pluginActivityEnabled,
    pluginFramesUrl,
    pluginEventsUrl,
    pluginActivityUrl,
    pluginTenant,
    pluginPanels: services.pluginPanels,
  };
}
