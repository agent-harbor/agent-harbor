/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Analytics screen — global entry (Session-Analytics M5).
 *
 * The destination of the top-bar navigation "Analytics" entry
 * (`specs/Public/WebUI-PRD.md` §top-bar navigation). With no session/project in
 * context the screen opens at the installation-wide **global** tier; the
 * per-session and per-project tiers are reached from a session's deep-link
 * (`/analytics/sessions/:id`).
 */

import { createMemo, createResource, Show } from 'solid-js';
import { Title } from '@solidjs/meta';

import { apiClient } from '~/lib/api';
import { buildAnalyticsView, type AnalyticsView } from '~/viewmodel/analytics-view-vm';
import {
  buildCommercialAnalyticsView,
  type CommercialAnalyticsView,
} from '~/viewmodel/commercial-analytics-view-vm';
import {
  buildPromptFeedView,
  canReviewPromptFeed,
  type PromptFeedView,
} from '~/viewmodel/prompt-feed-view-vm';
import type { OrgRole } from '@agent-harbor/rest-client';
import { AnalyticsScreen } from '@agent-harbor/webui-shared/components/analytics/AnalyticsScreen';
import { CommercialAnalyticsSections } from '@agent-harbor/webui-shared/components/analytics/CommercialAnalyticsSections';
import { PromptFeedSection } from '@agent-harbor/webui-shared/components/analytics/PromptFeedSection';
import LivePluginPanels from '~/components/plugins/LivePluginPanels';
import LivePluginActivity from '~/components/plugins/LivePluginActivity';
import { usePlatform } from '~/contexts/PlatformContext';

/** Read the viewing user's org roles from the platform user payload, tolerating
 * the several shapes the identity endpoint may use (`orgRole`/`role`/`roles`). */
function viewerRoles(user: { orgRole?: string; role?: string; roles?: string[] }): OrgRole[] {
  const raw = [user.orgRole, user.role, ...(user.roles ?? [])].filter(
    (r): r is string => typeof r === 'string' && r.length > 0,
  );
  return raw as OrgRole[];
}

export default function AnalyticsGlobalPage() {
  const { capabilities, user } = usePlatform();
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

  const [rollup] = createResource(() => apiClient.getAnalytics({ scope: 'global' }));

  // Only fetch the commercial payload when the capability is enabled; the source
  // signal is `false` in OSS mode, so `createResource` never runs the fetcher.
  const [platform] = createResource(commercialEnabled, enabled =>
    enabled ? apiClient.getPlatformAnalytics() : Promise.resolve(undefined),
  );

  const view = createMemo<AnalyticsView | undefined>(() => {
    const r = rollup();
    return r ? buildAnalyticsView(r) : undefined;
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
    userId => apiClient.getPromptFeed(userId),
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

  return (
    <>
      <Title>Analytics</Title>
      <Show
        when={view()}
        fallback={
          <div class="flex h-full items-center justify-center bg-surface-page text-sm text-muted">
            Loading analytics…
          </div>
        }
      >
        <div class="flex h-full flex-col overflow-auto bg-surface-page">
          <AnalyticsScreen
            view={view()!}
            scopes={[{ tier: 'global', label: 'Global' }]}
            onSelectScope={() => undefined}
          />
          <Show when={commercialEnabled() && commercialView()}>
            <div class="px-6 pb-6">
              <CommercialAnalyticsSections view={commercialView()!} />
            </div>
          </Show>
          <Show when={promptFeedEnabled() && promptFeedView()}>
            <div class="px-6 pb-6">
              <PromptFeedSection view={promptFeedView()!} />
            </div>
          </Show>
          <Show when={pluginActivityEnabled()}>
            <div class="px-6 pb-6">
              <LivePluginActivity activityUrl={pluginActivityUrl()} tenant={pluginTenant()} />
            </div>
          </Show>
          <Show when={pluginsEnabled()}>
            <LivePluginPanels
              framesUrl={pluginFramesUrl()}
              eventsUrl={pluginEventsUrl()}
              scopes={[{ tier: 'global', label: 'Global' }]}
              tenant={pluginTenant()}
            />
          </Show>
        </div>
      </Show>
    </>
  );
}
