/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/changes`: the changes sidebar on its own page (RS-AREQ9..RS-AREQ14), for the
 * demo and for reviewing it without a session. `?scope=manager` (default) shows
 * the Manager-conversation scope; `?scope=branch&session=<id>` a branch session's.
 * Pages that embed the sidebar (the task-details page, the Manager
 * conversation page) use `ChangesSidebar` directly. The page is
 * `ChangesPageView` over `createChangesPageVM`; this route supplies the
 * changes API and the router's query and navigation.
 */

import { useNavigate, useSearchParams } from '@solidjs/router';
import type { JSX } from 'solid-js';

import { ChangesPageView } from '../../pages/changes/ChangesPageView';
import { createChangesPageVM } from '../../pages/changes/changes-page-vm';
import { useChangesPageApi } from '../../pages/changes/services-context';

export default function ChangesPage(): JSX.Element {
  const [params] = useSearchParams<{ scope?: string; session?: string }>();
  const navigate = useNavigate();
  const vm = createChangesPageVM({
    api: useChangesPageApi(),
    query: () => ({ scope: params.scope, session: params.session }),
    navigate: path => navigate(path),
  });
  return <ChangesPageView vm={vm} />;
}
