/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Org & Heartbeat route (`/org-chart`, Workspace-Templates M6).
 *
 * MVVM shell: builds the {@link OrgChartVM} over the WebUI's REST client
 * (`GET /api/v1/workspaces/{id}/org-chart`) and the scheduled-tasks client
 * ("Run Now"), and hands it to the presentational {@link OrgChartPageView}. The
 * workspace opens from `?workspace=<ws_id>`, else the first workspace of the
 * team's catalog.
 */

import { Title } from '@solidjs/meta';
import { useSearchParams } from '@solidjs/router';
import { Show, createMemo } from 'solid-js';

import { OrgChartPageView } from '~/components/org-chart/OrgChartPageView';
import { apiClient } from '~/lib/api';
import { API_BASE_URL } from '~/lib/scheduled-tasks-base-url';
import { ScheduledTasksClient } from '~/services/scheduled-tasks-client';
import { OrgChartVM } from '~/viewmodel/org-chart-vm';

export default function OrgChartPage() {
  const [params] = useSearchParams();
  const vm = createMemo(() => {
    const requested = params['workspace'];
    const scheduler = new ScheduledTasksClient({ baseUrl: API_BASE_URL });
    return new OrgChartVM({
      api: apiClient,
      scheduler,
      ...(typeof requested === 'string' && requested !== ''
        ? { initialWorkspaceId: requested }
        : {}),
    });
  });

  return (
    <>
      <Title>Org &amp; Heartbeat - Agent Harbor</Title>
      {/* Keyed: a new `?workspace=` builds a new view-model and remounts the view. */}
      <Show when={vm()} keyed>
        {current => <OrgChartPageView vm={current} />}
      </Show>
    </>
  );
}
