/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session Analytics — the Analytics screen (Session-Analytics M5).
 *
 * This route is the destination of the Task Details header "N halts prevented"
 * chip's deep-link (Session-Analytics M4) and mirrors the TUI
 * `SessionViewerNavIntent::OpenAnalyticsForSession` seam. It supplies the
 * page's services and the session id; the page is
 * pages/session-analytics/SessionAnalyticsPageView, which opens at session
 * scope and switches to the containing project or the global tier.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useParams } from '@solidjs/router';

import { SessionAnalyticsPageView } from '~/pages/session-analytics/SessionAnalyticsPageView';
import { createSessionAnalyticsPageVM } from '~/pages/session-analytics/session-analytics-page-vm';
import { useSessionAnalyticsPageServices } from '~/pages/session-analytics/services-context';

export default function AnalyticsSessionPage() {
  const params = useParams();
  const vm = createSessionAnalyticsPageVM(useSessionAnalyticsPageServices(), {
    sessionId: () => params['id'] ?? '',
  });
  return (
    <>
      <Title>{format(t`Session Analytics`)}</Title>
      <SessionAnalyticsPageView vm={vm} />
    </>
  );
}
