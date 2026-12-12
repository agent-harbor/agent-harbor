/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Org & Heartbeat route (`/org-chart`, Workspace-Templates M6).
 *
 * MVVM shell: builds the {@link OrgChartVM} over the page's services (live:
 * the REST client's `GET /api/v1/workspaces/{id}/org-chart` and the
 * scheduled-tasks client's "Run Now"; `pages/org-chart/services-context.tsx`)
 * and hands it to the presentational {@link OrgChartPageView}. The
 * workspace opens from `?workspace=<ws_id>`, else the first workspace of the
 * team's catalog.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useSearchParams } from '@solidjs/router';
import { Show, createMemo } from 'solid-js';

import { OrgChartPageView } from '~/components/org-chart/OrgChartPageView';
import { useOrgChartPageServices } from '~/pages/org-chart/services-context';
import { OrgChartVM } from '~/viewmodel/org-chart-vm';

export default function OrgChartPage() {
  const [params] = useSearchParams();
  const services = useOrgChartPageServices();
  const vm = createMemo(() => {
    const requested = params['workspace'];
    return new OrgChartVM({
      api: services.api,
      scheduler: services.scheduler(),
      ...(typeof requested === 'string' && requested !== ''
        ? { initialWorkspaceId: requested }
        : {}),
    });
  });

  return (
    <>
      <Title>{format(t`Org & Heartbeat - Agent Harbor`)}</Title>
      {/* Keyed: a new `?workspace=` builds a new view-model and remounts the view. */}
      <Show when={vm()} keyed>
        {current => <OrgChartPageView vm={current} />}
      </Show>
    </>
  );
}
