/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Analytics screen — global entry (Session-Analytics M5).
 *
 * The destination of the top-bar navigation "Analytics" entry
 * (`specs/WebUI-PRD.md` §top-bar navigation). With no session/project in
 * context the screen opens at the installation-wide **global** tier; the
 * per-session and per-project tiers are reached from a session's deep-link
 * (`/analytics/sessions/:id`).
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { AnalyticsPageView } from '../../../pages/analytics/AnalyticsPageView';
import { createAnalyticsPageVM } from '../../../pages/analytics/analytics-page-vm';
import { useAnalyticsServices } from '../../../pages/analytics/services-context';

export default function AnalyticsGlobalPage() {
  const vm = createAnalyticsPageVM(useAnalyticsServices());
  return (
    <>
      <Title>{format(t`Analytics`)}</Title>
      <AnalyticsPageView vm={vm} />
    </>
  );
}
